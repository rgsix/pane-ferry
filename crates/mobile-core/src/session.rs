use crate::{
    control::{Controls, SessionHandle},
    display::{self, DisplayRequest},
    video,
    wire::{self, Link},
    LaunchMode, MobileClient,
};
use anyhow::{bail, ensure, Context, Result};
use paneferry_network::{framing::LocalMessage, service::Service};
use paneferry_protocol::identifier;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::{sleep, timeout, Instant};
use uuid::Uuid;

/// Callbacks run in delivery order. Hand frames to the decoder promptly. Never
/// wait here for a synchronous RPC or a callback for a subsequent frame.
pub trait SessionCallback: Send + Sync + 'static {
    fn on_event(&self, event: &Value);
    fn on_video_frame(&self, meta: &Value, payload: &[u8]);
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenWindowRequest {
    pub peer_id: String,
    #[serde(default = "default_fps")]
    pub max_fps: u8,
    pub target: WindowTarget,
}

fn default_fps() -> u8 {
    60
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum WindowTarget {
    LaunchApp {
        app_id: String,
        #[serde(default)]
        launch_mode: LaunchMode,
    },
    #[serde(alias = "window", alias = "attach", alias = "window.attach")]
    AttachWindow {
        id: String,
        #[serde(default)]
        isolated: bool,
    },
    LaunchDesktop {
        monitor_id: String,
    },
    ResumeSession {
        session_id: String,
    },
}

enum Target {
    Window(WindowTarget),
    Display {
        display: DisplayRequest,
        receiver_id: String,
        attempt: u64,
    },
}

// If the publisher started an app but its answer was lost, the next
// explicit attempt must reuse the request ID. Never issue a blind relaunch.
#[derive(Default)]
pub(crate) struct Launches(Mutex<HashMap<(String, String), String>>);

impl Launches {
    pub fn forget(&self, peer: &str) {
        self.0.lock().unwrap().retain(|(id, _), _| id != peer);
    }

    fn begin(&self, key: &(String, String)) -> Result<String> {
        let mut pending = self.0.lock().unwrap();
        ensure!(
            pending.len() < 128 || pending.contains_key(key),
            "launch_limit"
        );
        Ok(pending
            .entry(key.clone())
            .or_insert_with(|| Uuid::new_v4().to_string())
            .clone())
    }

    fn complete(&self, key: &(String, String), id: &str) {
        let mut pending = self.0.lock().unwrap();
        if pending.get(key).is_some_and(|v| v == id) {
            pending.remove(key);
        }
    }
}

#[derive(Debug)]
struct SnapshotInterrupted;

impl std::fmt::Display for SnapshotInterrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("snapshot_interrupted")
    }
}

pub(crate) struct Plan {
    peer: String,
    fps: u8,
    target: Target,
    launch_mode: Option<LaunchMode>,
}

fn valid_id(id: &str) -> bool {
    identifier(id) && !id.starts_with('-')
}

impl Plan {
    pub fn window(request: OpenWindowRequest) -> Result<Self> {
        ensure!(matches!(request.max_fps, 30 | 60), "invalid_fps");
        let id = match &request.target {
            WindowTarget::LaunchApp { app_id, .. } => app_id,
            WindowTarget::AttachWindow { id, .. } => id,
            WindowTarget::LaunchDesktop { monitor_id } => monitor_id,
            WindowTarget::ResumeSession { session_id } => session_id,
        };
        ensure!(valid_id(id), "invalid_identifier");
        Ok(Self {
            peer: request.peer_id,
            fps: request.max_fps,
            target: Target::Window(request.target),
            launch_mode: None,
        })
    }

    pub fn display(peer: String, offer: String) -> Result<Self> {
        let display = DisplayRequest::parse(offer)?;
        ensure!(valid_id(&display.offer), "invalid_offer");
        Ok(Self {
            peer,
            fps: 60,
            launch_mode: None,
            target: Target::Display {
                display,
                receiver_id: Uuid::new_v4().to_string(),
                attempt: 0,
            },
        })
    }

    fn is_display(&self) -> bool {
        matches!(self.target, Target::Display { .. })
    }

    async fn check_catalog(&self, service: &Arc<Service>) -> Result<()> {
        match &self.target {
            Target::Window(WindowTarget::LaunchApp { app_id, .. }) => {
                ensure!(
                    wire::list(service, &self.peer, "app.list")
                        .await?
                        .contains(app_id)
                        || wire::list(service, &self.peer, "window.list")
                            .await?
                            .contains(app_id),
                    "app_not_approved"
                );
            }
            Target::Window(WindowTarget::AttachWindow { id, isolated }) => {
                let windows = wire::list(service, &self.peer, "window.list").await?;
                ensure!(
                    !isolated || windows.concurrent_window,
                    "unsupported_capability"
                );
                ensure!(windows.contains(id), "window_unavailable");
            }
            Target::Window(WindowTarget::LaunchDesktop { monitor_id }) => {
                ensure!(
                    wire::list(service, &self.peer, "desktop.list")
                        .await?
                        .contains(monitor_id),
                    "desktop_monitor_unavailable"
                );
            }
            _ => {}
        }
        Ok(())
    }

    async fn connect(
        &mut self,
        service: &Arc<Service>,
        launches: Option<&Launches>,
    ) -> Result<Attachment> {
        let display = self.is_display();
        let mut link = Link::hello(service, &self.peer).await?;
        link.video(self.fps, display).await?;
        let (id, request) = match &mut self.target {
            Target::Display {
                display,
                receiver_id,
                attempt,
            } => {
                let mut request = display.attach(&link.caps);
                if link.caps.has("display.extension.resume.v1") {
                    *attempt = attempt.checked_add(1).context("invalid_protocol")?;
                    request["receiver_id"] = json!(receiver_id);
                    request["attempt"] = json!(attempt);
                } else {
                    ensure!(*attempt == 0, "unsupported_capability");
                }
                (display.offer.clone(), request)
            }
            Target::Window(target) => {
                ensure!(link.caps.has("session.resume"), "unsupported_capability");
                // The real publishers stream window.created for direct app
                // attachment. Prepare once, then acquire a full snapshot on
                // this same channel. Redials never repeat a launch.
                if !matches!(target, WindowTarget::ResumeSession { .. }) {
                    let launches = launches.context("invalid_protocol")?;
                    let (session_id, mode) =
                        start_session(&link, &self.peer, target, launches).await?;
                    self.launch_mode = mode;
                    *target = WindowTarget::ResumeSession { session_id };
                }
                let WindowTarget::ResumeSession { session_id } = target else {
                    unreachable!()
                };
                (
                    session_id.clone(),
                    json!({"type":"session.resume","session_id":session_id}),
                )
            }
        };
        // The source can acquire a lease or create the virtual display before
        // the first snapshot reaches us. Only transport loss is retryable here.
        let message = link.exchange(request).await.context(SnapshotInterrupted)?;
        let mut snapshot = Link::reply(message, "session.snapshot")?;
        ensure!(snapshot["session_id"] == id, "invalid_protocol");
        let windows = video::windows(&snapshot, display)?;
        link.caps.scope_windows(&snapshot);
        if display {
            display::normalize_window(&mut snapshot["windows"][0], &link.caps)?;
        } else if !link.caps.fixed_surface {
            self.launch_mode = wire::launch_mode(&snapshot).or(self.launch_mode);
            // Current Linux publishers only report this in session.list. A
            // missing/slow optional catalog must not prevent video playback.
            if self.launch_mode.is_none()
                && !link.caps.concurrent_window()
                && link.caps.has("app.launch_mode")
                && link.caps.has("session.list")
            {
                if let Ok(Ok(sessions)) = timeout(
                    Duration::from_secs(1),
                    wire::list(service, &self.peer, "session.list"),
                )
                .await
                {
                    self.launch_mode = sessions
                        .items
                        .iter()
                        .find(|s| s["session_id"] == id)
                        .and_then(wire::launch_mode);
                }
            }
            snapshot["launch_mode"] = json!(self.launch_mode.unwrap_or(LaunchMode::Desktop));
        }
        Ok(Attachment {
            link,
            snapshot,
            windows,
        })
    }

    async fn reconnect(
        &mut self,
        service: &Arc<Service>,
        callbacks: &dyn SessionCallback,
    ) -> Result<Attachment> {
        // Cover even the 30s QUIC idle deadline of a legacy exclusive source.
        let deadline = Instant::now() + Duration::from_secs(35);
        let mut delay = Duration::from_millis(200);
        callbacks.on_event(&json!({"type":"mobile.state","state":"reconnecting"}));
        tokio::time::timeout_at(deadline, async {
            loop {
                sleep(delay).await;
                match self.connect(service, None).await {
                    Ok(resumed) => return Ok(resumed),
                    Err(error) if wire::terminal(&error.to_string()) => return Err(error),
                    Err(_) => delay = (delay * 2).min(Duration::from_secs(3)),
                }
            }
        })
        .await?
    }

    fn close_request(&self) -> Value {
        match &self.target {
            Target::Window(_) => json!({"version":1,"type":"session.detach"}),
            Target::Display {
                display,
                receiver_id,
                attempt,
            } => {
                let mut release =
                    json!({"version":1,"type":"display.extension.release","offer":display.offer});
                if *attempt > 0 {
                    release["receiver_id"] = json!(receiver_id);
                }
                release
            }
        }
    }

    async fn release_disconnected(&self, service: &Arc<Service>) -> Result<()> {
        if self.is_display() {
            let link = Link::hello(service, &self.peer).await?;
            ensure!(
                link.caps.has("display.extension.source.v1"),
                "unsupported_capability"
            );
            link.channel.send(&self.close_request()).await?;
        }
        Ok(())
    }
}

fn launch_request(caps: &wire::Capabilities, target: &WindowTarget) -> Result<Value> {
    let (app_id, launch_mode) = match target {
        WindowTarget::LaunchApp {
            app_id,
            launch_mode,
        } => (app_id, *launch_mode),
        WindowTarget::AttachWindow { id, isolated } => {
            if caps.concurrent_window() {
                let mut request = json!({"type":"window.attach","id":id,"attach":false});
                if *isolated {
                    request["isolated"] = json!(true);
                }
                return Ok(request);
            }
            ensure!(!isolated, "unsupported_capability");
            (id, LaunchMode::Auto)
        }
        WindowTarget::LaunchDesktop { monitor_id } => {
            ensure!(
                caps.has("desktop.monitor")
                    || caps.has("desktop.start")
                    || caps.has("desktop.list"),
                "unsupported_capability"
            );
            return Ok(json!({"type":"desktop.start","monitor_id":monitor_id}));
        }
        WindowTarget::ResumeSession { .. } => bail!("invalid_protocol"),
    };
    let mut request =
        json!({"type":"app.launch","app_id":app_id,"backend":"native","attach":false});
    // On modern GNOME omission can create an isolated instance. On legacy
    // publishers the field itself is unknown, so Auto preserves their schema.
    if caps.has("app.launch_mode") {
        request["launch_mode"] = json!(match launch_mode {
            LaunchMode::Auto | LaunchMode::Desktop => LaunchMode::Desktop,
            LaunchMode::Isolated => LaunchMode::Isolated,
        });
    } else {
        ensure!(launch_mode == LaunchMode::Auto, "unsupported_capability");
    }
    Ok(request)
}

async fn start_session(
    link: &Link,
    peer: &str,
    target: &WindowTarget,
    launches: &Launches,
) -> Result<(String, Option<LaunchMode>)> {
    let mut request = launch_request(&link.caps, target)?;
    let key = (peer.to_owned(), request.to_string());
    let request_id = launches.begin(&key)?;
    request["request_id"] = json!(request_id);
    let result = link.rpc(request, "session.started").await.and_then(|v| {
        v["session_id"]
            .as_str()
            .filter(|id| valid_id(id))
            .map(|id| (id.to_owned(), wire::launch_mode(&v)))
            .context("invalid_protocol")
    });
    if !result.as_ref().is_err_and(|error| {
        paneferry_transport::Error::Remote(error.to_string()).retry_same_request()
    }) {
        launches.complete(&key, &request_id);
    }
    result
}

struct Attachment {
    link: Link,
    snapshot: Value,
    windows: HashMap<u32, video::Geometry>,
}

impl Attachment {
    fn activate(&mut self, controls: &Controls) {
        controls.activate(
            self.link.caps.clone(),
            std::mem::take(&mut self.windows),
            self.snapshot["mode"] == "extension"
                && self.snapshot["windows"][0]["input_enabled"] == true,
        );
    }

    async fn read(
        &self,
        controls: &Controls,
        callbacks: &dyn SessionCallback,
        display: bool,
    ) -> Result<()> {
        let session = &self.snapshot["session_id"];
        let mut last_input_seq = self.snapshot["seq"].as_u64().unwrap_or(0);
        loop {
            match self.link.channel.recv().await? {
                LocalMessage::BinaryAudio { .. } => bail!("invalid_protocol"),
                LocalMessage::BinaryFrame { meta, payload } => {
                    ensure!(&meta["session_id"] == session, "invalid_protocol");
                    if controls.frame(&meta, &payload)? {
                        callbacks.on_video_frame(&meta, &payload);
                    }
                }
                LocalMessage::Json(event) => {
                    ensure!(event["version"] == 1, "invalid_protocol");
                    if event["type"] == "error" {
                        ensure!(
                            &event["session_id"] == session
                                || event["session_id"] == ""
                                || event["session_id"].is_null(),
                            "invalid_protocol"
                        );
                        let code = wire::code(&event);
                        if code.starts_with("clipboard_") || code == "window_unavailable" {
                            controls.copy_result(&event);
                        }
                        if wire::terminal(code) {
                            bail!("{code}");
                        }
                        callbacks.on_event(
                            &json!({"type":"error","code":code,"window_id":event["window_id"]}),
                        );
                        continue;
                    }
                    ensure!(&event["session_id"] == session, "invalid_protocol");
                    match event["type"].as_str() {
                        Some("session.exited") => bail!("session_exited"),
                        Some("display.extension.input")
                            if display && self.link.caps.has("display.extension.touch.v1") =>
                        {
                            let enabled = display::input_change(&event, &mut last_input_seq)?;
                            controls.display_input(enabled);
                            callbacks.on_event(&json!({
                                "type":"display.extension.input", "session_id":session,
                                "seq":last_input_seq, "allow_input":enabled
                            }));
                        }
                        Some("window.created" | "window.metadata" | "window.destroyed") => {
                            ensure!(
                                !display
                                    || (event["type"] == "window.metadata"
                                        && event["window_id"]
                                            == self.snapshot["windows"][0]["window_id"]),
                                "invalid_protocol"
                            );
                            if controls.window(&event)? {
                                callbacks.on_event(&event);
                            }
                        }
                        Some("window.adaptive.state") if !display => {
                            if let Some(change) =
                                controls.adaptive_event(&event, &mut last_input_seq)?
                            {
                                callbacks.on_event(&change);
                            }
                        }
                        Some("clipboard.data") if !display => controls.copy_result(&event),
                        Some("input.authorization") if !display => {
                            controls.authorization(&event["state"]);
                            callbacks.on_event(&event);
                        }
                        Some("session.snapshot") => bail!("invalid_protocol"),
                        _ => {} // Never forward unsolicited clipboard or unknown messages.
                    }
                }
            }
        }
    }
}

pub(crate) async fn open(
    client: &MobileClient,
    mut plan: Plan,
    callbacks: Arc<dyn SessionCallback>,
) -> Result<SessionHandle> {
    plan.check_catalog(&client.service).await?;
    let mut first = match plan.connect(&client.service, Some(&client.launches)).await {
        Err(error) if error.is::<SnapshotInterrupted>() => {
            plan.reconnect(&client.service, &*callbacks).await?
        }
        result => result?,
    };
    let controls = Arc::new(Controls::default());
    first.activate(&controls);
    let handle = SessionHandle {
        controls: controls.clone(),
        _runtime: client.runtime.clone(),
    };
    let service = client.service.clone();
    tokio::spawn(async move {
        let result = drive(&service, &mut plan, first, &controls, &*callbacks).await;
        controls.disconnect();
        let closed = result.is_ok() || !controls.stop_requested();
        let code = result.err().map(|e| e.to_string()).map(|s| {
            if wire::terminal(&s) {
                s
            } else {
                "connection_failed".to_owned()
            }
        });
        callbacks.on_event(&json!({"type":"mobile.state","state":"stopped","code":code}));
        drop(callbacks);
        controls.finish(closed);
    });
    Ok(handle)
}

async fn drive(
    service: &Arc<Service>,
    plan: &mut Plan,
    mut current: Attachment,
    controls: &Controls,
    callbacks: &dyn SessionCallback,
) -> Result<()> {
    let mut stop = controls.stop.subscribe();
    let mut connected = "connected";
    loop {
        callbacks.on_event(&current.snapshot);
        // The UI needs this before it can even read the local clipboard.
        // Use the negotiated capability, never a field from the snapshot.
        callbacks.on_event(&json!({
            "type":"mobile.state",
            "state":connected,
            "clipboard_remote_only":current.link.caps.has("clipboard.remote-only"),
            "adaptive_window":current.link.caps.adaptive_window(),
            "system_audio":current.link.caps.system_audio(),
            "audio_takeover":current.link.caps.audio_takeover(),
            "concurrent_window":current.link.caps.concurrent_window(),
            "launch_mode":if current.link.caps.fixed_surface { LaunchMode::Desktop }
                else { plan.launch_mode.unwrap_or(LaunchMode::Desktop) },
        }));
        let result = tokio::select! {
            result = current.read(controls, callbacks, plan.is_display()) => result,
            result = controls.write(&current.link) => result,
        };
        controls.disconnect();
        if controls.stop_requested() {
            if result.is_ok()
                && current
                    .link
                    .channel
                    .send(&plan.close_request())
                    .await
                    .is_ok()
            {
                return Ok(());
            }
            return plan.release_disconnected(service).await;
        }
        drop(current);
        if let Err(error) = result {
            if wire::terminal(&error.to_string()) {
                return Err(error);
            }
        }
        let resumed = tokio::select! {
            biased;
            _ = stop.wait_for(|closing| *closing) => None,
            result = plan.reconnect(service, callbacks) => Some(result?),
        };
        let Some(mut resumed) = resumed else {
            return timeout(wire::TIMEOUT, plan.release_disconnected(service)).await?;
        };
        resumed.activate(controls);
        current = resumed;
        connected = "reconnected";
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uncertain_launch_keeps_its_id_per_device_and_late_completion_cannot_erase_a_retry(
    ) -> Result<()> {
        let pending = Launches::default();
        let key = ("peer".to_owned(), "editor".to_owned());
        let other = ("other".to_owned(), key.1.clone());
        let id = pending.begin(&key)?;
        assert_eq!(pending.begin(&key)?, id);
        assert_ne!(pending.begin(&other)?, id);
        pending.complete(&key, &id);
        let next = pending.begin(&key)?;
        assert_ne!(id, next);
        pending.complete(&key, &id);
        assert_eq!(pending.begin(&key)?, next);
        pending.forget(&key.0);
        assert_ne!(pending.begin(&key)?, next);
        Ok(())
    }

    #[test]
    fn launch_schema_rejects_untrusted_executable_fields() {
        assert!(serde_json::from_value::<WindowTarget>(
            json!({"type":"launch_app","app_id":"editor","argv":["extra"]})
        )
        .is_err());
    }

    #[test]
    fn attach_is_strict_and_checks_the_current_connection() -> Result<()> {
        let mut caps = wire::Capabilities::default();
        caps.names.insert("app.launch_mode".into());
        let mut raw = json!({"type":"attach_window","id":"window-42-100-1"});
        let plain = serde_json::from_value(raw.clone())?;
        assert_eq!(
            launch_request(&caps, &plain)?,
            json!({"type":"app.launch","app_id":"window-42-100-1","backend":"native","launch_mode":"desktop","attach":false})
        );
        raw["isolated"] = json!(true);
        let isolated = serde_json::from_value(raw.clone())?;
        assert_eq!(
            launch_request(&caps, &isolated).unwrap_err().to_string(),
            "unsupported_capability"
        );
        caps.names.insert("window.concurrent.v1".into());
        assert_eq!(
            launch_request(&caps, &plain)?,
            json!({"type":"window.attach","id":"window-42-100-1","attach":false})
        );
        assert_eq!(launch_request(&caps, &isolated)?["isolated"], true);
        for bad in [Value::Null, json!(1), json!("true")] {
            raw["isolated"] = bad;
            assert!(serde_json::from_value::<WindowTarget>(raw.clone()).is_err());
        }
        for bad in [
            json!({"type":"attach_window","id":42}),
            json!({"type":"attach_window","id":"window-42","pid":42}),
            json!({"type":"attach_window","id":"window-42","argv":[]}),
        ] {
            assert!(serde_json::from_value::<WindowTarget>(bad).is_err());
        }
        Ok(())
    }
}
