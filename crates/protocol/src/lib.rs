use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::io::BufRead;
pub mod clipboard;
pub mod local_frame;
pub mod video_color;
pub use local_frame::{
    LOCAL_BINARY_FRAME_CAPABILITY, LOCAL_BINARY_FRAME_ENABLE, LOCAL_BINARY_FRAME_HEADER_LEN,
    LOCAL_BINARY_FRAME_MAGIC, LOCAL_BINARY_FRAME_MAX_META, LOCAL_BINARY_FRAME_MAX_PAYLOAD,
    LOCAL_BINARY_FRAME_READY,
};
pub use video_color::ColorMode;
pub const ADAPTIVE_WINDOW: &str = "window.adaptive.v1";
pub const WINDOW_LIST_LITE: &str = "window.list.lite.v1";
pub const MAX_LINE: usize = 16 * 1024 * 1024;
pub const MAX_PIXELS: u64 = 8_000_000;
pub const MAX_TEXT_BYTES: usize = 8 * 1024;
pub const DEFAULT_VIDEO_FPS: u8 = 60;
pub const MAX_VIDEO_FPS: u8 = 90;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioMode {
    #[default]
    Listen,
    Takeover,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoActivity {
    #[default]
    Foreground,
    Background,
    Suspended,
}
/// Optional fixed pixel canvas, composed on the source. Absence keeps the
/// existing per-window contract; unsupported publishers must reject it.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SceneSize {
    pub width: u32,
    pub height: u32,
}
impl SceneSize {
    pub fn validate(self, scale: u8) -> Result<()> {
        validate_scale(scale)?;
        dimensions(self.width, self.height)?;
        if self.width < 640
            || self.height < 480
            || !self.width.is_multiple_of(u32::from(scale))
            || !self.height.is_multiple_of(u32::from(scale))
        {
            bail!("invalid scene dimensions")
        }
        Ok(())
    }
}
#[derive(Debug, Deserialize)]
pub enum LaunchBackend {
    #[serde(rename = "native")]
    Native,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchMode {
    #[default]
    Auto,
    Desktop,
    Isolated,
}
#[derive(Debug, Deserialize)]
pub enum VideoCodec {
    #[serde(rename = "h264")]
    H264,
}
#[derive(Debug, Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
pub enum Request {
    #[serde(rename = "node.info")]
    NodeInfo {},
    #[serde(rename = "audio.subscribe")]
    AudioSubscribe {
        #[serde(default)]
        mode: AudioMode,
        /// Omitted by legacy clients (480 samples per channel).
        #[serde(default, deserialize_with = "present_frame_samples")]
        frame_samples: Option<u32>,
    },
    #[serde(rename = "audio.mode")]
    AudioMode { mode: AudioMode },
    #[serde(rename = "audio.reclaim")]
    AudioReclaim {},
    // Local reader sentinel, never accepted as a wire type.
    #[serde(skip)]
    InvalidAudio,
    #[serde(rename = "audio.ack")]
    AudioAck {
        sequence: u64,
        #[serde(default)]
        playback: Option<serde_json::Value>,
    },
    #[serde(rename = "sharing.set")]
    Sharing { enabled: bool },
    #[serde(rename = "hello")]
    Hello { version: u32 },
    #[serde(rename = "local.binary_frame.enable")]
    LocalBinaryFrameEnable,
    #[serde(rename = "video.enable")]
    EnableVideo {
        codec: VideoCodec,
        #[serde(default = "default_video_fps")]
        max_fps: u8,
        #[serde(default)]
        feedback: bool,
        #[serde(default)]
        color: ColorMode,
    },
    #[serde(rename = "video.configure")]
    ConfigureVideo { max_fps: u8 },
    #[serde(rename = "video.activity")]
    VideoActivity { state: VideoActivity },
    #[serde(rename = "video.keyframe")]
    KeyFrame { window_id: u32 },
    #[serde(rename = "video.feedback")]
    VideoFeedback { frame_id: u64 },
    #[serde(rename = "app.list")]
    List {},
    #[serde(rename = "window.list")]
    Windows {
        #[serde(default = "default_true")]
        include_icons: bool,
    },
    #[serde(rename = "desktop.list")]
    Desktops {},
    #[serde(rename = "desktop.start")]
    StartDesktop {
        monitor_id: String,
        request_id: String,
    },
    #[serde(rename = "app.launch")]
    Launch {
        app_id: String,
        request_id: String,
        backend: LaunchBackend,
        #[serde(default = "default_true")]
        attach: bool,
        #[serde(default = "default_scale")]
        scale_factor: u8,
        #[serde(default)]
        scene: Option<SceneSize>,
        #[serde(default)]
        launch_mode: LaunchMode,
    },
    #[serde(rename = "session.resume")]
    Resume { session_id: String },
    #[serde(rename = "session.list")]
    Sessions {},
    #[serde(rename = "session.detach")]
    Detach {},
    #[serde(rename = "window.configure")]
    Configure {
        window_id: u32,
        width: u32,
        height: u32,
        #[serde(default)]
        adaptive: bool,
        #[serde(default)]
        force: bool,
    },
    #[serde(rename = "window.restore")]
    Restore {
        #[serde(default, deserialize_with = "present_window")]
        window_id: Option<u32>,
    },
    #[serde(rename = "window.focus")]
    Focus { window_id: u32 },
    #[serde(rename = "window.close.request")]
    Close { window_id: u32 },
    #[serde(rename = "input.pointer")]
    Pointer {
        window_id: u32,
        x: i32,
        y: i32,
        button: u8,
        pressed: bool,
        #[serde(default)]
        copy_request_id: Option<String>,
    },
    #[serde(rename = "input.key")]
    Key {
        window_id: u32,
        keysym: u32,
        pressed: bool,
    },
    #[serde(rename = "input.text.commit")]
    Text { window_id: u32, text: String },
    #[serde(rename = "clipboard.paste")]
    Paste { window_id: u32, text: String },
    #[serde(rename = "clipboard.copy")]
    Copy { window_id: u32, request_id: String },
    #[serde(rename = "clipboard.paste.bundle")]
    PasteBundle { window_id: u32, transfer_id: String },
    #[serde(rename = "clipboard.copy.bundle")]
    CopyBundle {
        window_id: u32,
        request_id: String,
        #[serde(default)]
        cut: bool,
    },
    #[serde(rename = "clipboard.cut")]
    Cut { window_id: u32, request_id: String },
}
// A malformed explicit ID (including null) must never broaden a restore to all windows.
fn present_window<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<u32>, D::Error> {
    u32::deserialize(de).map(Some)
}
fn present_frame_samples<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<u32>, D::Error> {
    match u32::deserialize(de)? {
        samples @ (240 | 480) => Ok(Some(samples)),
        _ => Err(serde::de::Error::custom("frame_samples must be 240 or 480")),
    }
}
fn default_true() -> bool {
    true
}
fn default_video_fps() -> u8 {
    DEFAULT_VIDEO_FPS
}
pub fn default_scale() -> u8 {
    1
}
pub fn validate_scale(scale: u8) -> Result<()> {
    if !matches!(scale, 1 | 2) {
        bail!("scale_factor must be 1 or 2")
    }
    Ok(())
}
pub fn parse_request(data: &[u8]) -> Result<Request> {
    let mut v: serde_json::Value = serde_json::from_slice(data)?;
    if v["type"] == LOCAL_BINARY_FRAME_ENABLE {
        // Internally tagged unit variants ignore extra fields. Check the
        // original bytes here so duplicate keys cannot hide in a Value either.
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Enable {
            version: u32,
            #[serde(rename = "type")]
            kind: String,
        }
        let enable: Enable = serde_json::from_slice(data)?;
        if enable.version != 1 || enable.kind != LOCAL_BINARY_FRAME_ENABLE {
            bail!("invalid local binary frame enable")
        }
        return Ok(Request::LocalBinaryFrameEnable);
    }
    if v.get("version").and_then(|v| v.as_u64()) != Some(1) {
        bail!("protocol version 1 required")
    }
    if v.get("type").and_then(|v| v.as_str()) != Some("hello") {
        v.as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("object required"))?
            .remove("version");
    }
    let request = serde_json::from_value(v)?;
    if let Request::Launch {
        scale_factor,
        scene,
        launch_mode,
        ..
    } = &request
    {
        validate_scale(*scale_factor)?;
        if let Some(scene) = scene {
            scene.validate(*scale_factor)?;
            if *launch_mode == LaunchMode::Isolated {
                bail!("isolated launches do not accept a desktop scene")
            }
        }
    }
    if let Request::StartDesktop {
        monitor_id,
        request_id,
    } = &request
    {
        if !identifier(monitor_id) || !identifier(request_id) {
            bail!("invalid desktop request")
        }
    }
    match &request {
        Request::EnableVideo { max_fps, .. } | Request::ConfigureVideo { max_fps } => {
            if !(1..=MAX_VIDEO_FPS).contains(max_fps) {
                bail!("max_fps must be between 1 and 90")
            }
        }
        Request::Configure {
            adaptive: false,
            force: true,
            ..
        } => bail!("force requires adaptive"),
        Request::KeyFrame { window_id: 0 } => bail!("invalid window_id"),
        Request::VideoFeedback { frame_id } if *frame_id == 0 => bail!("invalid frame_id"),
        _ => {}
    }
    if let Request::Text { text, .. } | Request::Paste { text, .. } = &request {
        validate_text(text)?;
    }
    if let Request::Pointer {
        window_id,
        button,
        pressed,
        copy_request_id: Some(id),
        ..
    } = &request
    {
        if *window_id == 0 || *button != 1 || *pressed || !identifier(id) {
            bail!("invalid click copy request")
        }
    }
    if let Request::Copy { request_id, .. }
    | Request::Cut { request_id, .. }
    | Request::CopyBundle { request_id, .. } = &request
    {
        if !identifier(request_id) {
            bail!("invalid clipboard request id")
        }
    }
    if let Request::PasteBundle { transfer_id, .. } = &request {
        if !identifier(transfer_id) {
            bail!("invalid clipboard transfer id")
        }
    }
    Ok(request)
}
pub fn validate_text(text: &str) -> Result<()> {
    if text.is_empty() || text.len() > MAX_TEXT_BYTES || text.contains('\0') {
        bail!("invalid or oversized controller text")
    }
    Ok(())
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WindowPresentation {
    /// Shared source coordinate space; independent of each window's pixel density.
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub kind: String,
    pub order: u32,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Window {
    pub window_id: u32,
    pub parent_id: Option<u32>,
    pub title: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<WindowPresentation>,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    #[serde(default = "default_scale")]
    pub scale_factor: u8,
    pub geometry_revision: u64,
    #[serde(default = "default_true")]
    pub visible: bool,
}
pub fn dimensions(w: u32, h: u32) -> Result<()> {
    if w == 0 || h == 0 || w > 4096 || h > 4096 || u64::from(w) * u64::from(h) > MAX_PIXELS {
        bail!("invalid dimensions")
    };
    Ok(())
}
pub fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}
/// Bounded line decoder: never allows an untrusted peer to grow an unbounded Vec.
pub fn read_line<R: BufRead>(reader: &mut R) -> Result<Option<Vec<u8>>> {
    read_line_limit(reader, MAX_LINE)
}
pub fn read_line_limit<R: BufRead>(reader: &mut R, max: usize) -> Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    loop {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            if line.is_empty() {
                return Ok(None);
            } else {
                bail!("truncated message")
            }
        }
        let take = buf
            .iter()
            .position(|b| *b == b'\n')
            .map(|p| p + 1)
            .unwrap_or(buf.len());
        if line.len() + take > max {
            bail!("message too large")
        }
        let done = buf[take - 1] == b'\n';
        line.extend_from_slice(&buf[..take]);
        reader.consume(take);
        if done {
            return Ok(Some(line));
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_modes_are_strict_and_only_subscribe_defaults_to_listen() {
        assert!(matches!(
            parse_request(br#"{"type":"audio.subscribe","version":1}"#).unwrap(),
            Request::AudioSubscribe {
                mode: AudioMode::Listen,
                frame_samples: None
            }
        ));
        assert!(matches!(
            parse_request(br#"{"type":"audio.mode","mode":"takeover","version":1}"#).unwrap(),
            Request::AudioMode {
                mode: AudioMode::Takeover
            }
        ));
        for invalid in [
            r#"{"type":"audio.subscribe","mode":null,"version":1}"#,
            r#"{"type":"audio.subscribe","mode":"bad","version":1}"#,
            r#"{"type":"audio.mode","version":1}"#,
            r#"{"type":"audio.mode","mode":true,"version":1}"#,
            r#"{"type":"audio.reclaim","local":true,"version":1}"#,
        ] {
            assert!(parse_request(invalid.as_bytes()).is_err(), "{invalid}");
        }
    }

    #[test]
    fn audio_subscribe_accepts_only_explicit_integer_packet_sizes() {
        for samples in [240, 480] {
            for mode in [None, Some(AudioMode::Listen), Some(AudioMode::Takeover)] {
                let mut request = serde_json::json!({
                    "version":1,"type":"audio.subscribe","frame_samples":samples
                });
                if let Some(mode) = mode {
                    request["mode"] = serde_json::json!(mode);
                }
                assert!(matches!(
                    parse_request(request.to_string().as_bytes()).unwrap(),
                    Request::AudioSubscribe { mode: parsed, frame_samples: Some(n) }
                        if n == samples && parsed == mode.unwrap_or_default()
                ));
            }
        }
        for value in [
            "null", "0", "-240", "120", "960", "240.0", "4.8e2", r#""240""#, "true", "false",
        ] {
            let request =
                format!(r#"{{"version":1,"type":"audio.subscribe","frame_samples":{value}}}"#);
            assert!(parse_request(request.as_bytes()).is_err(), "{request}");
        }
    }

    #[test]
    fn local_binary_enable_requires_exact_version_and_fields() {
        assert!(matches!(
            parse_request(br#"{"type":"local.binary_frame.enable","version":1}"#).unwrap(),
            Request::LocalBinaryFrameEnable
        ));
        for invalid in [
            r#"{"type":"local.binary_frame.enable"}"#,
            r#"{"type":"local.binary_frame.enable","version":true}"#,
            r#"{"type":"local.binary_frame.enable","version":1.0}"#,
            r#"{"type":"local.binary_frame.enable","version":2}"#,
            r#"{"type":"local.binary_frame.enable","version":2,"version":1}"#,
            r#"{"type":"local.binary_frame.enable","version":1,"seq":0}"#,
            r#"{"type":"local.binary_frame.enable","version":1,"session_id":null}"#,
            r#"{"type":"local.binary_frame.ready","version":1}"#,
        ] {
            assert!(parse_request(invalid.as_bytes()).is_err(), "{invalid}");
        }
    }

    #[test]
    fn only_primary_release_can_request_a_click_copy() {
        let mut msg = serde_json::json!({"type":"input.pointer","version":1,"window_id":4,"button":1,
            "x":3,"y":4,"pressed":false});
        let parse = |msg: &serde_json::Value| parse_request(msg.to_string().as_bytes());
        assert!(parse(&msg).is_ok());
        msg["copy_request_id"] = "click-1".into();
        assert!(matches!(
            parse(&msg).unwrap(),
            Request::Pointer {
                copy_request_id: Some(_),
                ..
            }
        ));
        for (key, value) in [
            ("pressed", true.into()),
            ("button", 0.into()),
            ("button", 3.into()),
            ("window_id", 0.into()),
            ("copy_request_id", "!".into()),
        ] {
            let mut invalid = msg.clone();
            invalid[key] = value;
            assert!(parse(&invalid).is_err());
        }
    }
    #[test]
    fn video_activity_is_explicit_and_rejects_unknown_states_or_fields() {
        for state in ["foreground", "background", "suspended"] {
            assert!(matches!(
                parse_request(
                    format!(r#"{{"type":"video.activity","version":1,"state":"{state}"}}"#)
                        .as_bytes()
                )
                .unwrap(),
                Request::VideoActivity { .. }
            ));
        }
        for invalid in [
            br#"{"type":"video.activity","version":1,"state":"paused"}"#.as_slice(),
            br#"{"type":"video.activity","version":1,"state":true}"#,
            br#"{"type":"video.activity","version":1,"state":"foreground","window_id":1}"#,
        ] {
            assert!(parse_request(invalid).is_err());
        }
    }
    #[test]
    fn bounds() {
        assert!(dimensions(0, 2).is_err());
        assert!(dimensions(4096, 4096).is_err());
        assert!(dimensions(1920, 1080).is_ok());
    }
    #[test]
    fn ids() {
        for x in ["", "a;id", "-a\n", "a/b"] {
            assert!(!identifier(x))
        }
        assert!(identifier("mousepad-1"));
    }
    #[test]
    fn bounded() {
        let mut c = std::io::Cursor::new(b"{}\n");
        assert_eq!(read_line(&mut c).unwrap().unwrap(), b"{}\n");
        assert!(read_line(&mut c).unwrap().is_none());
    }
    #[test]
    fn versions() {
        assert!(parse_request(br#"{"type":"app.list","version":1}"#).is_ok());
        assert!(parse_request(br#"{"type":"app.list","version":2}"#).is_err());
        assert!(parse_request(br#"{"type":"app.list"}"#).is_err());
    }
    #[test]
    fn video_codec_is_explicit_and_bounded() {
        assert!(matches!(
            parse_request(br#"{"type":"video.enable","version":1,"codec":"h264"}"#).unwrap(),
            Request::EnableVideo {
                codec: VideoCodec::H264,
                max_fps: DEFAULT_VIDEO_FPS,
                feedback: false,
                color: ColorMode::Compatible,
            }
        ));
        assert!(matches!(
            parse_request(br#"{"type":"video.enable","version":1,"codec":"h264","max_fps":90,"feedback":true}"#).unwrap(),
            Request::EnableVideo { max_fps: 90, feedback: true, .. }
        ));
        assert!(parse_request(br#"{"type":"video.configure","version":1,"max_fps":91}"#).is_err());
        assert!(parse_request(br#"{"type":"video.feedback","version":1,"frame_id":0}"#).is_err());
        for request in [
            r#"{"type":"video.enable","version":1,"codec":"x264;id"}"#,
            r#"{"type":"video.enable","version":1,"codec":"h264","command":"id"}"#,
            r#"{"type":"video.enable","version":1,"codec":"h264","refine_static":true}"#,
        ] {
            assert!(parse_request(request.as_bytes()).is_err());
        }
    }
    #[test]
    fn rejects_fields() {
        assert!(serde_json::from_str::<Request>(r#"{"type":"app.list","command":"id"}"#).is_err());
    }
    #[test]
    fn rejects_oversized_and_truncated_lines() {
        let mut over = std::io::Cursor::new(b"12345\n");
        assert!(read_line_limit(&mut over, 5).is_err());
        let mut exact = std::io::Cursor::new(b"1234\n");
        assert_eq!(read_line_limit(&mut exact, 5).unwrap().unwrap(), b"1234\n");
        let mut partial = std::io::Cursor::new(b"{}");
        assert!(read_line_limit(&mut partial, 100).is_err());
    }
    #[test]
    fn rejects_unknown_messages_and_extra_envelope() {
        for data in [
            r#"{"type":"shell.execute","version":1}"#,
            r#"{"type":"input.key","version":1,"window_id":1,"keysym":65,"pressed":true,"session_id":"extra"}"#,
            r#"{"type":"hello","version":true}"#,
            r#"{"type":"hello","version":1,"command":"id"}"#,
        ] {
            assert!(parse_request(data.as_bytes()).is_err());
        }
    }
    #[test]
    fn window_icons_default_on_and_accept_only_an_explicit_boolean() {
        for (suffix, expected) in [
            ("", true),
            (r#","include_icons":true"#, true),
            (r#","include_icons":false"#, false),
        ] {
            let request = format!(r#"{{"version":1,"type":"window.list"{suffix}}}"#);
            assert!(matches!(
                parse_request(request.as_bytes()).unwrap(),
                Request::Windows { include_icons } if include_icons == expected
            ));
        }
        for invalid in [
            r#"{"version":1,"type":"window.list","include_icons":null}"#,
            r#"{"version":1,"type":"window.list","include_icons":0}"#,
            r#"{"version":1,"type":"window.list","include_icons":"false"}"#,
            r#"{"version":1,"type":"window.list","include_icons":false,"extra":true}"#,
        ] {
            assert!(parse_request(invalid.as_bytes()).is_err());
        }
    }
    #[test]
    fn accepts_native_input_contract() {
        for data in [
            r#"{"type":"window.list","version":1}"#,
            r#"{"type":"input.key","version":1,"window_id":1,"keysym":65,"pressed":true}"#,
            r#"{"type":"input.pointer","version":1,"window_id":1,"x":10,"y":20,"button":1,"pressed":false}"#,
            r#"{"type":"window.configure","version":1,"window_id":1,"width":960,"height":640}"#,
            r#"{"type":"session.resume","version":1,"session_id":"abc123"}"#,
        ] {
            assert!(parse_request(data.as_bytes()).is_ok());
        }
    }
    #[test]
    fn adaptive_requests_are_optional_and_strict() {
        let mut r = serde_json::json!({"version":1,"type":"window.configure","window_id":2,"width":960,"height":640});
        let parse = |r: &serde_json::Value| parse_request(r.to_string().as_bytes());
        assert!(matches!(
            parse(&r).unwrap(),
            Request::Configure {
                adaptive: false,
                force: false,
                ..
            }
        ));
        r["force"] = true.into();
        assert!(parse(&r).is_err());
        r["adaptive"] = true.into();
        assert!(matches!(
            parse(&r).unwrap(),
            Request::Configure {
                adaptive: true,
                force: true,
                ..
            }
        ));
        for key in ["adaptive", "force", "extra"] {
            for bad in [serde_json::Value::Null, 1.into(), "true".into()] {
                let mut invalid = r.clone();
                invalid[key] = bad;
                assert!(parse(&invalid).is_err());
            }
        }
        let mut restore = serde_json::json!({"version":1,"type":"window.restore"});
        assert!(matches!(
            parse(&restore).unwrap(),
            Request::Restore { window_id: None }
        ));
        restore["window_id"] = 2.into();
        assert!(matches!(
            parse(&restore).unwrap(),
            Request::Restore { window_id: Some(2) }
        ));
        for bad in [
            serde_json::Value::Null,
            true.into(),
            (-1).into(),
            "2".into(),
            u64::MAX.into(),
        ] {
            restore["window_id"] = bad;
            assert!(parse(&restore).is_err());
        }
        assert!(
            parse(&serde_json::json!({"version":1,"type":"window.restore","force":true})).is_err()
        );
    }
    #[test]
    fn desktop_requests_are_scoped_and_bounded() {
        assert!(matches!(
            parse_request(br#"{"type":"desktop.list","version":1}"#).unwrap(),
            Request::Desktops {}
        ));
        assert!(matches!(parse_request(br#"{"type":"desktop.start","version":1,"monitor_id":"HDMI-A-1","request_id":"r1"}"#).unwrap(), Request::StartDesktop { .. }));
        for data in [
            r#"{"type":"desktop.start","version":1,"monitor_id":"../other","request_id":"r1"}"#,
            r#"{"type":"desktop.start","version":1,"monitor_id":"HDMI-A-1","request_id":"!"}"#,
            r#"{"type":"desktop.start","version":1,"monitor_id":"HDMI-A-1","request_id":"r1","command":"run"}"#,
        ] {
            assert!(parse_request(data.as_bytes()).is_err());
        }
    }
    #[test]
    fn retired_page_scale_request_is_rejected() {
        let request = br#"{"type":"window.page-scale","version":1,"window_id":7,"scale":2}"#;
        assert!(parse_request(request).is_err());
    }
    #[test]
    fn launch_can_prepare_without_attaching_and_keeps_old_default() {
        let old = parse_request(br#"{"type":"app.launch","version":1,"app_id":"a","request_id":"r","backend":"native"}"#).unwrap();
        assert!(matches!(
            old,
            Request::Launch {
                attach: true,
                launch_mode: LaunchMode::Auto,
                ..
            }
        ));
        let prepared = parse_request(br#"{"type":"app.launch","version":1,"app_id":"a","request_id":"r","backend":"native","attach":false}"#).unwrap();
        assert!(matches!(prepared, Request::Launch { attach: false, .. }));
    }
    #[test]
    fn scene_canvas_is_explicit_bounded_and_density_aligned() {
        let message = |scene| {
            serde_json::json!({"type":"app.launch","version":1,"app_id":"a","request_id":"r",
            "backend":"native","scale_factor":2,"scene":scene})
        };
        assert!(matches!(
            parse_request(
                &serde_json::to_vec(&message(serde_json::json!({"width":2940,"height":1618})))
                    .unwrap()
            )
            .unwrap(),
            Request::Launch {
                scene: Some(SceneSize {
                    width: 2940,
                    height: 1618
                }),
                ..
            }
        ));
        for scene in [
            serde_json::json!({"width":1,"height":1}),
            serde_json::json!({"width":4096,"height":4096}),
            serde_json::json!({"width":2941,"height":1618}),
            serde_json::json!({"width":1600,"height":900,"monitor":"HDMI-1"}),
        ] {
            assert!(parse_request(&serde_json::to_vec(&message(scene)).unwrap()).is_err());
        }
    }
    #[test]
    fn launch_scale_is_optional_and_bounded() {
        let message = |scale| serde_json::json!({"type":"app.launch","version":1,"app_id":"a","request_id":"r","backend":"native","scale_factor":scale});
        for scale in [1, 2] {
            assert!(parse_request(&serde_json::to_vec(&message(scale)).unwrap()).is_ok());
        }
        for scale in [0, 3, 255] {
            assert!(parse_request(&serde_json::to_vec(&message(scale)).unwrap()).is_err());
        }
        let old = parse_request(br#"{"type":"app.launch","version":1,"app_id":"a","request_id":"r","backend":"native"}"#).unwrap();
        assert!(matches!(
            old,
            Request::Launch {
                scale_factor: 1,
                ..
            }
        ));
    }
    #[test]
    fn rejects_non_native_launch_backend() {
        let request = serde_json::json!({"type":"app.launch","version":1,"app_id":"a","request_id":"r","backend":"external"});
        assert!(parse_request(&serde_json::to_vec(&request).unwrap()).is_err());
    }
    #[test]
    fn rich_clipboard_references_are_scoped_identifiers() {
        assert!(parse_request(
            br#"{"type":"clipboard.paste.bundle","version":1,"window_id":1,"transfer_id":"a1b2"}"#
        )
        .is_ok());
        assert!(parse_request(br#"{"type":"clipboard.copy.bundle","version":1,"window_id":1,"request_id":"copy-1","cut":true}"#).is_ok());
        for id in ["../file", "a;id", "", "/absolute"] {
            let message = serde_json::json!({"type":"clipboard.paste.bundle","version":1,"window_id":1,"transfer_id":id});
            assert!(parse_request(&serde_json::to_vec(&message).unwrap()).is_err());
        }
    }
    #[test]
    fn controller_text_and_explicit_copy_are_bounded() {
        for kind in ["input.text.commit", "clipboard.paste"] {
            let message = serde_json::json!({"type":kind,"version":1,"window_id":1,"text":"中文🙂\ncontroller"});
            assert!(parse_request(&serde_json::to_vec(&message).unwrap()).is_ok());
            for text in [String::new(), "a\0b".into(), "x".repeat(MAX_TEXT_BYTES + 1)] {
                let message =
                    serde_json::json!({"type":kind,"version":1,"window_id":1,"text":text});
                assert!(parse_request(&serde_json::to_vec(&message).unwrap()).is_err());
            }
        }
        for kind in ["clipboard.copy", "clipboard.cut"] {
            let message = serde_json::json!({"type":kind,"version":1,"window_id":1,"request_id":"clipboard-1"});
            assert!(parse_request(&serde_json::to_vec(&message).unwrap()).is_ok());
            for id in [String::new(), "a/b".into(), "x".repeat(129)] {
                let message =
                    serde_json::json!({"type":kind,"version":1,"window_id":1,"request_id":id});
                assert!(parse_request(&serde_json::to_vec(&message).unwrap()).is_err());
            }
        }
        assert!(parse_request(br#"{"type":"clipboard.read","version":1}"#).is_err());
    }
}
