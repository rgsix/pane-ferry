use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use paneferry_network::{
    framing::LocalMessage,
    service::{InProcessChannel, ReceiverQuery, Service},
};
use paneferry_protocol::{identifier, LaunchMode};
use serde::Serialize;
use serde_json::{json, Value};
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio::time::timeout;

pub(crate) const TIMEOUT: Duration = Duration::from_secs(15);

pub(crate) fn receiver_reply(query: ReceiverQuery, id: &str, name: &str) -> Value {
    match query {
        ReceiverQuery::Hello => json!({
            "version":1, "type":"hello",
            "capabilities":["platform.android", "display.extension.receive.v1"]
        }),
        ReceiverQuery::NodeInfo => json!({
            "version":1, "type":"node.info", "device_id":id, "name":name, "platform":"android",
            "publishing_supported":false, "receiving_supported":true, "sharing_enabled":false,
            "audio_takeover_active":false, "audio_takeover_supported":false,
            "display_extension_source":false, "display_extension_receive":true, "session_count":0
        }),
        ReceiverQuery::DisplayExtension => json!({
            "version":1, "type":"display.extension.status", "state":"idle", "offer":null
        }),
    }
}

#[derive(Default, Serialize)]
pub struct RemoteOverview {
    pub apps: Vec<Value>,
    pub system_audio: bool,
    pub audio_takeover: bool,
    pub windows: Vec<Value>,
    pub concurrent_window: bool,
    pub desktops: Vec<Value>,
    pub sessions: Vec<Value>,
    pub extension: Option<ExtensionStatus>,
}

#[derive(Serialize)]
pub struct ExtensionStatus {
    pub offer: Option<String>,
    pub pending_ms: Option<u64>,
    pub allow_input: bool,
}

#[derive(Clone, Default)]
pub(crate) struct Capabilities {
    pub names: HashSet<String>,
    pub feedback: bool,
    pub fixed_surface: bool,
    max_fps: u64,
}

impl Capabilities {
    pub fn has(&self, name: &str) -> bool {
        self.names.contains(name)
    }

    pub fn scope_windows(&mut self, snapshot: &Value) {
        self.fixed_surface = !matches!(snapshot["mode"].as_str(), None | Some("app"))
            || snapshot["windows"].as_array().is_some_and(|windows| {
                windows.iter().any(|w| {
                    ["role", "surface_type"]
                        .iter()
                        .any(|key| matches!(w[*key].as_str(), Some("desktop" | "session")))
                })
            });
    }

    pub fn adaptive_window(&self) -> bool {
        !self.fixed_surface && self.has(paneferry_protocol::ADAPTIVE_WINDOW)
    }

    pub fn concurrent_window(&self) -> bool {
        self.has("window.concurrent.v1")
    }

    pub fn system_audio(&self) -> bool {
        self.has(paneferry_audio::CAPABILITY)
    }

    pub fn audio_low_latency(&self) -> bool {
        self.system_audio() && self.has(paneferry_audio::LOW_LATENCY_CAPABILITY)
    }

    pub fn audio_takeover(&self) -> bool {
        self.system_audio() && self.has(paneferry_audio::TAKEOVER_CAPABILITY)
    }

    fn supports(&self, request: &str) -> bool {
        match request {
            "app.list" => true, // Base RWP/1 operation, including empty Windows catalogs.
            "desktop.list" => self.has("desktop.monitor") || self.has("desktop.list"),
            "display.extension.query" => self.has("display.extension.source.v1"),
            other => self.has(other),
        }
    }
}

// Auto is a client preference, never the actual mode of a published session.
pub(crate) fn launch_mode(event: &Value) -> Option<LaunchMode> {
    match event["launch_mode"].as_str()? {
        "desktop" => Some(LaunchMode::Desktop),
        "isolated" => Some(LaunchMode::Isolated),
        _ => None,
    }
}

// Never use a remote message or arbitrary control content in a diagnostic.
pub(crate) fn code(event: &Value) -> &str {
    event["code"]
        .as_str()
        .filter(|s| identifier(s))
        .unwrap_or("request_failed")
}

pub(crate) fn terminal(error: &str) -> bool {
    matches!(
        error,
        "session_exited"
            | "session_expired"
            | "existing_process_unavailable"
            | "sharing_disabled"
            | "desktop_locked"
            | "screen_recording_required"
            | "display_extension_unavailable"
            | "wayland_bridge_unavailable"
            | "wayland_bridge_failed"
            | "wayland_capture_unavailable"
            | "unpaired_device"
            | "invalid_video"
            | "invalid_protocol"
            | "unsupported_capability"
            | "invalid_request"
    )
}

pub(crate) struct Link {
    pub channel: InProcessChannel,
    pub caps: Capabilities,
}

impl Link {
    pub async fn hello(service: &Arc<Service>, peer: &str) -> Result<Self> {
        if !service.status()["peers"]
            .as_array()
            .is_some_and(|peers| peers.iter().any(|p| p["device_id"] == peer))
        {
            anyhow::bail!("unpaired_device");
        }
        let channel = service.open_in_process_channel(peer).await?;
        let mut link = Self {
            channel,
            caps: Capabilities::default(),
        };
        let hello = link.rpc(json!({"type":"hello"}), "hello").await?;
        let caps = hello["capabilities"]
            .as_array()
            .context("invalid_protocol")?;
        ensure!(caps.len() <= 256, "invalid_protocol");
        for cap in caps {
            let cap = cap
                .as_str()
                .filter(|s| s.len() <= 128)
                .context("invalid_protocol")?;
            link.caps.names.insert(cap.to_owned());
        }
        link.caps.max_fps = hello["video_max_fps"]
            .as_u64()
            .filter(|v| (1..=90).contains(v))
            .unwrap_or(90);
        Ok(link)
    }

    pub async fn exchange(&self, mut request: Value) -> Result<LocalMessage> {
        request["version"] = json!(1);
        self.channel.send(&request).await?;
        timeout(TIMEOUT, self.channel.recv()).await?
    }

    pub async fn rpc(&self, request: Value, expected: &str) -> Result<Value> {
        Self::reply(self.exchange(request).await?, expected)
    }

    pub fn reply(message: LocalMessage, expected: &str) -> Result<Value> {
        let LocalMessage::Json(event) = message else {
            anyhow::bail!("invalid_protocol")
        };
        ensure!(event["version"] == 1, "invalid_protocol");
        match event["type"].as_str() {
            Some("error") => anyhow::bail!("{}", code(&event)),
            Some("session.exited") => anyhow::bail!("session_exited"),
            Some(kind) if kind == expected => Ok(event),
            _ => anyhow::bail!("invalid_protocol"),
        }
    }

    pub async fn video(&mut self, fps: u8, display: bool) -> Result<()> {
        ensure!(
            self.caps.has("native.h264")
                && (!display || self.caps.has("display.extension.source.v1")),
            "unsupported_capability"
        );
        self.caps.feedback = self.caps.has("video.qos")
            && (!display || self.caps.has("display.extension.feedback.v1"));
        // Omit 'color': the default is 420, and older strict publishers
        // reject the field unless a full-color mode was negotiated.
        let mut enable = json!({"type":"video.enable","codec":"h264","max_fps":self.caps.max_fps.min(fps.into())});
        if self.caps.feedback {
            enable["feedback"] = json!(true);
        }
        let ready = self.rpc(enable, "video.ready").await?;
        ensure!(
            ready["codec"] == "h264" && ready.get("color").is_none_or(|v| v == "420"),
            "invalid_video"
        );
        Ok(())
    }
}

async fn query(link: &Link, request: &str) -> Result<Option<Value>> {
    if !link.caps.supports(request) {
        return Ok(None);
    }
    let expected = if request == "display.extension.query" {
        "display.extension.status"
    } else {
        request
    };
    match link.rpc(json!({"type": request}), expected).await {
        Ok(event) => Ok(Some(event)),
        Err(error)
            if matches!(
                error.to_string().as_str(),
                "unsupported"
                    | "unsupported_request"
                    | "not_supported"
                    | "unknown_request"
                    | "invalid_request"
                    | "unsupported_capability"
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

pub(crate) struct Listing {
    pub items: Vec<Value>,
    pub concurrent_window: bool,
    pub system_audio: bool,
    pub audio_takeover: bool,
}

impl Listing {
    pub fn contains(&self, id: &str) -> bool {
        self.items.iter().any(|item| item["id"] == id)
    }
}

pub(crate) async fn list(service: &Arc<Service>, peer: &str, request: &str) -> Result<Listing> {
    let link = Link::hello(service, peer).await?;
    let Some(reply) = query(&link, request).await? else {
        return Ok(Listing {
            items: Vec::new(),
            concurrent_window: link.caps.concurrent_window(),
            system_audio: link.caps.system_audio(),
            audio_takeover: link.caps.audio_takeover(),
        });
    };
    sanitize_list(reply, request, &link.caps)
}

const MAX_ICON_BYTES: usize = 64 * 1024;
const LIST_ICON_BUDGET: usize = 6 * 1024 * 1024;

// Bound the JNI payload before copying any icons into the overview. Android
// checks the decoder's own bounds before allocating pixels.
fn accept_icon(value: &Value, remaining: &mut usize) -> bool {
    let Some(encoded) = value.as_str().filter(|s| s.len() <= 90_000) else {
        return false;
    };
    if *remaining < 33 {
        return false;
    }
    let Ok(bytes) = STANDARD.decode(encoded) else {
        return false;
    };
    // Signature, chunk length/type and a complete IHDR (including CRC).
    if !(33..=MAX_ICON_BYTES.min(*remaining)).contains(&bytes.len())
        || !bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR")
    {
        return false;
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
    let height = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
    if !(1..=256).contains(&width) || !(1..=256).contains(&height) {
        return false;
    }
    *remaining -= bytes.len();
    true
}

fn sanitize_list(mut reply: Value, request: &str, caps: &Capabilities) -> Result<Listing> {
    let concurrent_window = caps.concurrent_window();
    let system_audio = caps.system_audio();
    let mut icon_budget = LIST_ICON_BUDGET;
    let (key, id, limit) = match request {
        "app.list" => ("apps", "id", 768),
        "window.list" => ("windows", "id", 128),
        "desktop.list" => ("monitors", "id", 128),
        "session.list" => ("sessions", "session_id", 1024),
        _ => anyhow::bail!("invalid_request"),
    };
    let items = reply[key].as_array_mut().context("invalid_protocol")?;
    ensure!(items.len() <= limit, "invalid_protocol");
    items.retain_mut(|item| {
        if !item[id].as_str().is_some_and(identifier) {
            return false;
        }
        // Never forward executable paths or arbitrary arguments across JNI.
        item.as_object_mut()
            .unwrap()
            .retain(|k, v| match k.as_str() {
                "icon_png" => {
                    matches!(request, "app.list" | "window.list")
                        && accept_icon(v, &mut icon_budget)
                }
                "launch_modes" => {
                    caps.has("app.launch_mode")
                        && v.as_array().is_some_and(|a| {
                            a.len() <= 2
                                && a.iter().all(|mode| mode == "desktop" || mode == "isolated")
                        })
                }
                "launch_mode" => v == "isolated" || v == "desktop",
                "id" | "name" | "title" | "description" | "app_id" | "session_id" | "source"
                | "backend" | "mode" | "unavailable_reason" | "display" | "window_count"
                | "width" | "height" | "primary" | "controlled" | "window_id" | "minimized" => {
                    v.is_null()
                        || v.is_boolean()
                        || v.is_number()
                        || v.as_str().is_some_and(|s| s.len() <= 4096)
                }
                _ => false,
            });
        if request == "session.list" {
            item["concurrent_window"] = json!(concurrent_window);
            item["launch_mode"] = json!(launch_mode(item).unwrap_or(LaunchMode::Desktop));
        }
        true
    });
    Ok(Listing {
        items: std::mem::take(items),
        concurrent_window,
        system_audio,
        audio_takeover: caps.audio_takeover(),
    })
}

pub(crate) async fn extension(
    service: &Arc<Service>,
    peer: &str,
) -> Result<Option<ExtensionStatus>> {
    let status = query(
        &Link::hello(service, peer).await?,
        "display.extension.query",
    )
    .await?;
    Ok(status.map(|s| {
        let offer = s["offer"]
            .as_str()
            .filter(|id| identifier(id))
            .map(str::to_owned);
        ExtensionStatus {
            allow_input: offer.is_some() && s["allow_input"] == true,
            offer,
            pending_ms: s["pending_ms"].as_u64().filter(|n| *n <= 120_000),
        }
    }))
}

pub(crate) async fn overview(service: &Arc<Service>, peer: &str) -> Result<RemoteOverview> {
    let (apps, windows, desktops, sessions, extension) = tokio::try_join!(
        list(service, peer, "app.list"),
        list(service, peer, "window.list"),
        list(service, peer, "desktop.list"),
        list(service, peer, "session.list"),
        extension(service, peer)
    )?;
    Ok(RemoteOverview {
        apps: apps.items,
        system_audio: apps.system_audio,
        audio_takeover: apps.audio_takeover,
        windows: windows.items,
        concurrent_window: windows.concurrent_window,
        desktops: desktops.items,
        sessions: sessions.items,
        extension,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

    #[test]
    fn only_apps_and_windows_forward_icons() {
        for (request, key, allowed) in [
            ("app.list", "apps", true),
            ("window.list", "windows", true),
            ("desktop.list", "monitors", false),
            ("session.list", "sessions", false),
        ] {
            let reply =
                json!({key: [{"id":"editor", "session_id":"s", "icon_png":PNG, "argv":["bad"]}]});
            let list = sanitize_list(reply, request, &Capabilities::default()).unwrap();
            assert_eq!(list.items[0]["icon_png"].as_str(), allowed.then_some(PNG));
            assert!(!list.items[0].as_object().unwrap().contains_key("argv"));
        }
    }

    #[test]
    fn bad_icons_are_stripped_without_losing_catalog_items() {
        let png = STANDARD.decode(PNG).unwrap();
        let mut oversized = png.clone();
        oversized.resize(MAX_ICON_BYTES + 1, 0);
        let mut bad = vec![
            json!(null),
            json!(1),
            json!("invalid"),
            json!("A".repeat(90_001)),
            json!(STANDARD.encode(b"not a PNG")),
            json!(STANDARD.encode(&png[..32])),
            json!(STANDARD.encode(oversized)),
        ];
        for (offset, value) in [
            (0, 0),
            (7, 0),
            (11, 12),
            (12, b'X'),
            (19, 0),
            (23, 0),
            (18, 1),
            (22, 1),
        ] {
            let mut bytes = png.clone();
            bytes[offset] = value;
            bad.push(json!(STANDARD.encode(bytes)));
        }
        let mut apps: Vec<_> = bad
            .into_iter()
            .map(|icon| json!({"id":"editor", "icon_png":icon}))
            .collect();
        let count = apps.len();
        apps.push(json!({"id":"valid","icon_png":PNG}));
        let list =
            sanitize_list(json!({"apps":apps}), "app.list", &Capabilities::default()).unwrap();
        assert_eq!(list.items.len(), count + 1);
        assert!(list.items[..count]
            .iter()
            .all(|item| item.get("icon_png").is_none()));
        assert_eq!(list.items[count]["icon_png"], PNG);
    }

    #[test]
    fn icon_budget_is_per_reply_and_counts_decoded_bytes() {
        let mut png = STANDARD.decode(PNG).unwrap();
        png.resize(MAX_ICON_BYTES, 0);
        let count = LIST_ICON_BUDGET / MAX_ICON_BYTES;
        let mut windows = vec![json!({"id":"editor","icon_png":STANDARD.encode(png)}); count];
        windows.push(json!({"id":"last","icon_png":PNG}));
        let list = sanitize_list(
            json!({"windows":windows}),
            "window.list",
            &Capabilities::default(),
        )
        .unwrap();
        assert_eq!(list.items.len(), count + 1);
        assert!(list.items[..count]
            .iter()
            .all(|item| item.get("icon_png").is_some()));
        assert!(list.items[count].get("icon_png").is_none());
        assert_eq!(list.items[count]["id"], "last");
    }

    #[test]
    fn window_capability_is_scoped_to_real_application_windows() {
        let mut caps = Capabilities::default();
        assert!(!caps.adaptive_window());
        caps.names
            .insert(paneferry_protocol::ADAPTIVE_WINDOW.into());
        for fixed in [
            json!({"mode":"desktop"}),
            json!({"mode":"scene"}),
            json!({"mode":"extension"}),
            json!({"windows":[{"surface_type":"desktop"}]}),
            json!({"windows":[{"role":"session"}]}),
        ] {
            caps.scope_windows(&fixed);
            assert!(!caps.adaptive_window());
        }
        caps.scope_windows(&json!({"windows":[{"role":"toplevel"}]}));
        assert!(caps.adaptive_window());
    }
}
