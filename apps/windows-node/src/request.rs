use anyhow::{ensure, Context, Result};
use paneferry_backend_windows::{input, Input};
use serde::Deserialize;
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LaunchMode {
    #[default]
    Desktop,
    Isolated,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Launch {
    pub app_id: String,
    pub request_id: String,
    pub backend: String,
    #[serde(default = "yes")]
    pub attach: bool,
    #[serde(default = "scale")]
    pub scale_factor: u8,
    #[serde(default)]
    pub launch_mode: LaunchMode,
    #[serde(skip)]
    pub window_only: bool,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
pub enum Request {
    #[serde(skip)]
    Display(crate::extension::Command),
    #[serde(rename = "local.binary_frame.enable")]
    LocalBinaryFrameEnable,
    #[serde(rename = "audio.subscribe")]
    Audio,
    #[serde(rename = "node.info")]
    Info,
    #[serde(rename = "isolation.set")]
    Isolation { enabled: bool },
    #[serde(rename = "isolation.reclaim")]
    Reclaim {},
    #[serde(rename = "sharing.set")]
    Sharing { enabled: bool },
    #[serde(rename = "app.list")]
    Apps,
    #[serde(rename = "window.list")]
    Windows {
        #[serde(default = "yes")]
        include_icons: bool,
    },
    #[serde(rename = "desktop.list")]
    Desktops,
    #[serde(rename = "desktop.start")]
    StartDesktop {
        monitor_id: String,
        request_id: String,
    },
    #[serde(rename = "session.list")]
    Sessions,
    #[serde(rename = "video.enable")]
    Video {
        codec: String,
        #[serde(default)]
        color: paneferry_backend_windows::color::ColorMode,
        #[serde(default = "fps")]
        max_fps: u32,
        #[serde(default)]
        feedback: bool,
    },
    #[serde(rename = "video.configure")]
    VideoConfigure { max_fps: u32 },
    #[serde(rename = "video.feedback")]
    VideoFeedback {
        frame_id: u64,
        #[serde(default)]
        timing: Option<crate::video_flow::FeedbackTiming>,
    },
    #[serde(rename = "video.keyframe")]
    KeyFrame { window_id: u32 },
    #[serde(rename = "app.launch")]
    Launch(Launch),
    #[serde(rename = "window.attach")]
    AttachWindow {
        id: String,
        request_id: String,
        #[serde(default)]
        isolated: bool,
        #[serde(default = "yes")]
        attach: bool,
    },
    #[serde(rename = "session.resume")]
    Resume { session_id: String },
    #[serde(rename = "session.detach")]
    Detach,
    #[serde(rename = "window.focus")]
    Focus {
        window_id: u32,
        #[serde(default)]
        activate: bool,
    },
    #[serde(rename = "window.close.request")]
    Close { window_id: u32 },
    #[serde(rename = "window.configure")]
    Resize {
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
    #[serde(rename = "input.pointer")]
    Pointer {
        window_id: u32,
        x: i32,
        y: i32,
        button: u8,
        pressed: bool,
    },
    #[serde(rename = "input.key")]
    Key {
        window_id: u32,
        keysym: u32,
        pressed: bool,
    },
    #[serde(rename = "input.key.logical")]
    Logical {
        window_id: u32,
        key: String,
        pressed: bool,
    },
    #[serde(rename = "input.text.commit")]
    Text { window_id: u32, text: String },
}
fn present_window<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<u32>, D::Error> {
    u32::deserialize(de).map(Some)
}

fn fps() -> u32 {
    30
}
fn yes() -> bool {
    true
}
fn scale() -> u8 {
    1
}

// Video only flows out of the publisher. Even on an upgraded connection the
// request side remains bounded JSON Lines, including the initial hello.
pub async fn read(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<Value> {
    let first = *reader
        .fill_buf()
        .await?
        .first()
        .context("connection closed")?;
    ensure!(first != 0, "unexpected binary request");
    tokio::time::timeout(
        std::time::Duration::from_secs(15),
        paneferry_network::framing::line_limit(reader, 64 * 1024),
    )
    .await?
}

pub fn parse(mut value: Value) -> Result<Request> {
    ensure!(value["version"] == 1, "invalid_request");
    let fields = value.as_object_mut().context("invalid_request")?;
    fields.remove("version");
    if fields
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| t.starts_with("display.extension."))
    {
        ensure!(!fields.values().any(Value::is_null), "invalid_request");
        return serde_json::from_value(value)
            .map(Request::Display)
            .map_err(|_| anyhow::anyhow!("invalid_request"));
    }
    // Serde's internally tagged unit variants otherwise ignore extra fields.
    if fields.get("type").and_then(Value::as_str)
        == Some(paneferry_protocol::LOCAL_BINARY_FRAME_ENABLE)
    {
        ensure!(fields.len() == 1, "invalid_request");
    }
    let request = serde_json::from_value(value).map_err(|_| anyhow::anyhow!("invalid_request"))?;
    if let Request::AttachWindow {
        id,
        request_id,
        isolated,
        attach,
    } = request
    {
        return Ok(Request::Launch(Launch {
            app_id: id,
            request_id,
            backend: "native".into(),
            attach,
            scale_factor: 1,
            launch_mode: if isolated {
                LaunchMode::Isolated
            } else {
                LaunchMode::Desktop
            },
            window_only: true,
        }));
    }
    if let Request::Resize {
        width,
        height,
        adaptive,
        force,
        ..
    } = &request
    {
        ensure!(!force || *adaptive, "invalid_request");
        paneferry_protocol::dimensions(*width, *height)
            .map_err(|_| anyhow::anyhow!("invalid_request"))?;
    }
    // The native GPU atlas shader currently publishes v1/v2 only. Do not
    // accept a newly parsed protocol enum without the corresponding shader.
    if let Request::Video { color, .. } = &request {
        ensure!(
            *color != paneferry_backend_windows::color::ColorMode::FullLuma,
            "color_mode_unavailable"
        );
    }
    if let Request::VideoFeedback {
        timing: Some(timing),
        ..
    } = &request
    {
        ensure!(timing.valid(), "invalid_request");
    }
    Ok(request)
}
impl Request {
    pub fn input(self) -> Result<(u32, Input)> {
        Ok(match self {
            Self::Focus { window_id, .. } => (window_id, Input::Focus),
            Self::Close { window_id } => (window_id, Input::Close),
            Self::Pointer {
                window_id,
                x,
                y,
                button,
                pressed,
            } => {
                ensure!(button <= 7, "invalid_request");
                (
                    window_id,
                    Input::Pointer {
                        x,
                        y,
                        button,
                        pressed,
                    },
                )
            }
            Self::Key {
                window_id,
                keysym,
                pressed,
            } => (
                window_id,
                Input::Key {
                    virtual_key: input::keysym(keysym)
                        .ok_or_else(|| anyhow::anyhow!("input_unsupported"))?,
                    pressed,
                },
            ),
            Self::Logical {
                window_id,
                key,
                pressed,
            } => (
                window_id,
                Input::Key {
                    virtual_key: input::logical(&key)
                        .ok_or_else(|| anyhow::anyhow!("input_unsupported"))?,
                    pressed,
                },
            ),
            Self::Text { window_id, text } => {
                paneferry_protocol::validate_text(&text)
                    .map_err(|_| anyhow::anyhow!("invalid_request"))?;
                (window_id, Input::Text(text))
            }
            _ => anyhow::bail!("invalid_request"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use paneferry_backend_windows::color::ColorMode;
    #[test]
    fn window_list_icons_are_optional_and_strict() {
        use serde_json::json;
        assert!(matches!(
            parse(json!({"version":1,"type":"window.list"})).unwrap(),
            Request::Windows {
                include_icons: true
            }
        ));
        for bad in [json!(null), json!(0), json!("false")] {
            assert!(parse(json!({"version":1,"type":"window.list","include_icons":bad})).is_err());
        }
        assert!(parse(json!({"version":1,"type":"window.list","extra":1})).is_err());
    }
    #[test]
    fn isolation_controls_and_mode_are_strict() {
        use serde_json::json;
        for value in [
            json!({"type":"window.attach","id":"win","request_id":"r","isolated":null}),
            json!({"type":"window.attach","id":"win","request_id":"r","attach":0}),
            json!({"type":"window.attach","id":"win","request_id":"r","pid":17}),
            json!({"type":"app.launch","app_id":"win","request_id":"r","backend":"native","launch_mode":"auto"}),
            json!({"type":"app.launch","app_id":"win","request_id":"r","backend":"native","window_only":true}),
            json!({"type":"window.focus","window_id":1,"activate":1}),
            json!({"type":"isolation.reclaim","target":"all"}),
        ] {
            let mut bad = value;
            bad["version"] = json!(1);
            assert!(parse(bad.clone()).is_err(), "{bad}");
        }
    }
    #[test]
    fn adaptive_extensions_are_strict_and_do_not_broaden_null_to_all() {
        use serde_json::json;
        let resize =
            json!({"type":"window.configure","version":1,"window_id":1,"width":640,"height":480});
        assert!(matches!(
            parse(resize.clone()).unwrap(),
            Request::Resize {
                adaptive: false,
                force: false,
                ..
            }
        ));
        for key in ["adaptive", "force", "other"] {
            for value in [json!(1), json!("true"), Value::Null] {
                let mut bad = resize.clone();
                bad[key] = value;
                assert!(parse(bad).is_err());
            }
        }
        let mut bad = resize;
        bad["force"] = json!(true);
        assert!(parse(bad).is_err());
        for value in [
            Value::Null,
            json!(-1),
            json!(1.0),
            json!(true),
            json!(4294967296_u64),
        ] {
            assert!(parse(json!({"version":1,"type":"window.restore","window_id":value})).is_err());
        }
        assert!(parse(json!({"version":1,"type":"window.restore","extra":true})).is_err());
    }
    #[test]
    fn binary_enable_requires_the_exact_local_handshake() {
        let enable = serde_json::json!({"version":1,"type":"local.binary_frame.enable"});
        assert!(matches!(
            parse(enable.clone()).unwrap(),
            Request::LocalBinaryFrameEnable
        ));
        for (key, value) in [
            ("version", serde_json::json!(2)),
            ("type", serde_json::json!("local.binary_frame.ready")),
            ("seq", serde_json::json!(1)),
            ("session_id", serde_json::json!("")),
            ("data", Value::Null),
        ] {
            let mut bad = enable.clone();
            bad[key] = value;
            assert!(parse(bad).is_err(), "{key}");
        }
    }

    #[tokio::test]
    async fn binary_requests_fail_on_the_first_byte_and_controls_keep_their_limit() {
        use tokio::io::AsyncWriteExt;
        let (mut writer, reader) = tokio::io::duplex(8);
        writer.write_all(&[0]).await.unwrap();
        let mut input = tokio::io::BufReader::new(reader);
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), read(&mut input))
                .await
                .unwrap()
                .is_err()
        );
        let oversized = format!("{{}}{}\n", " ".repeat(64 * 1024 - 2));
        assert!(read(&mut oversized.as_bytes()).await.is_err());
    }

    #[test]
    fn feedback_timing_is_optional_bounded_and_strict() {
        let legacy = serde_json::json!({"version":1,"type":"video.feedback","frame_id":7});
        assert!(parse(legacy.clone()).is_ok());
        let mut timed = legacy;
        timed["timing"] = serde_json::json!({"queue_us":1000,"decode_us":2000,"present_us":3000,"feedback_wait_us":4000});
        assert!(parse(timed.clone()).is_ok());
        for invalid in [
            serde_json::json!(-1),
            serde_json::json!(5_000_001),
            serde_json::json!(true),
            serde_json::json!(1.5),
        ] {
            let mut bad = timed.clone();
            bad["timing"]["decode_us"] = invalid;
            assert!(parse(bad).is_err());
        }
        timed["timing"]["unexpected"] = serde_json::json!(1);
        assert!(parse(timed).is_err());
    }
    #[test]
    fn color_requires_explicit_supported_negotiation() {
        assert!(parse(serde_json::json!({"version":1,"type":"video.enable","codec":"h264","color":"444-atlas-v3"})).is_err(),
            "the Windows shader must not accept an unadvertised atlas layout");
        for (color, expected) in [
            (None, ColorMode::Compatible),
            (Some("420"), ColorMode::Compatible),
            (Some("444-atlas-v1"), ColorMode::Full),
            (Some("444-atlas-v2"), ColorMode::FullAligned),
        ] {
            let mut value = serde_json::json!({"type":"video.enable","codec":"h264"});
            if let Some(color) = color {
                value["color"] = color.into();
            }
            assert!(
                matches!(serde_json::from_value::<Request>(value).unwrap(),Request::Video {color,..} if color==expected)
            );
        }
        for color in [
            serde_json::json!("444"),
            serde_json::json!(true),
            serde_json::json!(null),
        ] {
            assert!(serde_json::from_value::<Request>(
                serde_json::json!({"type":"video.enable","codec":"h264","color":color})
            )
            .is_err());
        }
    }
}
