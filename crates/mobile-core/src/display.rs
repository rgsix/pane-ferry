//! Keep the requested mode for redials, but only expose the actual snapshot
//! geometry and the current connection's negotiated input grant to the UI.
use crate::wire::Capabilities;
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct DisplayRequest {
    pub offer: String,
    width: u32,
    height: u32,
    scale: u8,
}

impl Default for DisplayRequest {
    fn default() -> Self {
        Self {
            offer: String::new(),
            width: 1920,
            height: 1080,
            scale: 1,
        }
    }
}

impl DisplayRequest {
    pub fn parse(value: String) -> Result<Self> {
        // Older callers pass the bare offer in the same JNI string slot.
        let request = if value.trim_start().starts_with('{') {
            serde_json::from_str::<Self>(&value)
                .ok()
                .context("invalid_request")?
        } else {
            Self {
                offer: value,
                ..Self::default()
            }
        };
        ensure!(
            request.width > 0 && request.height > 0 && matches!(request.scale, 1 | 2),
            "invalid_request"
        );
        Ok(request)
    }

    pub fn attach(&self, caps: &Capabilities) -> Value {
        let mut request = json!({"type":"display.extension.attach","offer":self.offer});
        // Even scale=1 signals that we can consume live grant changes.
        if caps.has("display.extension.mode.v1") {
            request["width"] = json!(self.width);
            request["height"] = json!(self.height);
            request["scale"] = json!(self.scale);
        }
        request
    }
}

/// Called after validating the single desktop window and its pixel budget.
pub(crate) fn normalize_window(window: &mut Value, caps: &Capabilities) -> Result<()> {
    let scale = window
        .get("scale")
        .unwrap_or(&Value::from(1))
        .as_u64()
        .filter(|s| matches!(s, 1 | 2))
        .context("invalid_protocol")?;
    for (physical, logical) in [("width", "logical_width"), ("height", "logical_height")] {
        let size = window[physical].as_u64().context("invalid_protocol")?;
        ensure!(size.is_multiple_of(scale), "invalid_protocol");
        let expected = size / scale;
        ensure!(
            window
                .get(logical)
                .is_none_or(|n| n.as_u64() == Some(expected)),
            "invalid_protocol"
        );
        window[logical] = json!(expected);
    }
    window["scale"] = json!(scale);
    let granted = window
        .get("input_enabled")
        .unwrap_or(&Value::Bool(false))
        .as_bool()
        .context("invalid_protocol")?;
    window["input_enabled"] = json!(granted && caps.has("display.extension.touch.v1"));
    Ok(())
}

pub(crate) fn input_change(event: &Value, last_seq: &mut u64) -> Result<bool> {
    let seq = event["seq"]
        .as_u64()
        .filter(|seq| seq > last_seq)
        .context("invalid_protocol")?;
    let granted = event["allow_input"].as_bool().context("invalid_protocol")?;
    *last_seq = seq;
    Ok(granted)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn modern() -> Capabilities {
        let mut caps = Capabilities::default();
        caps.names.insert("display.extension.mode.v1".into());
        caps.names.insert("display.extension.touch.v1".into());
        caps
    }

    #[test]
    fn legacy_and_partial_requests_negotiate_defaults_only_with_modern_sources() -> Result<()> {
        let default = DisplayRequest::parse("screen".into())?;
        assert_eq!(
            default.attach(&modern()),
            json!({"type":"display.extension.attach",
            "offer":"screen","width":1920,"height":1080,"scale":1})
        );
        let partial =
            DisplayRequest::parse(r#"{"offer":"screen","height":1200,"scale":2}"#.into())?;
        assert_eq!(
            partial.attach(&modern()),
            json!({"type":"display.extension.attach",
            "offer":"screen","width":1920,"height":1200,"scale":2})
        );
        assert_eq!(
            partial.attach(&Capabilities::default()),
            json!({"type":"display.extension.attach","offer":"screen"})
        );
        Ok(())
    }

    #[test]
    fn reject_invalid_mode_even_before_dialing_legacy_sources() {
        for key in ["width", "height", "scale"] {
            for value in [
                json!(0),
                json!(-1),
                json!(true),
                json!(null),
                json!(1.0),
                json!("1"),
                json!(u64::MAX),
            ] {
                let mut request = json!({"offer":"screen"});
                request[key] = value;
                assert!(DisplayRequest::parse(request.to_string()).is_err());
            }
        }
        for input in [
            r#"{"offer":"screen","scale":3}"#,
            r#"{"offer":"screen","width":2,"width":4}"#,
            r#"{"offer":"screen","allow_input":true}"#,
            r#"{"offer":"screen","height":}"#,
        ] {
            assert!(DisplayRequest::parse(input.into()).is_err());
        }
    }

    #[test]
    fn snapshot_defaults_and_grants_are_connection_local() -> Result<()> {
        let mut old = json!({"width":1920,"height":1080});
        normalize_window(&mut old, &modern())?;
        assert_eq!(
            old,
            json!({"width":1920,"height":1080,"scale":1,
            "logical_width":1920,"logical_height":1080,"input_enabled":false})
        );
        let mut actual = json!({"width":2560,"height":1600,"scale":2,"logical_width":1280,
            "logical_height":800,"input_enabled":true});
        let original = actual.clone();
        normalize_window(&mut actual, &modern())?;
        assert_eq!(actual, original);
        normalize_window(&mut actual, &Capabilities::default())?;
        assert_eq!(actual["input_enabled"], false);
        for (key, value) in [
            ("scale", json!(3)),
            ("scale", json!(2.0)),
            ("width", json!(2559)),
            ("logical_width", json!(2560)),
            ("logical_height", json!("800")),
            ("input_enabled", json!("true")),
        ] {
            let mut bad = original.clone();
            bad[key] = value;
            assert!(normalize_window(&mut bad, &modern()).is_err());
        }
        Ok(())
    }

    #[test]
    fn grants_require_a_boolean_and_an_increasing_sequence() -> Result<()> {
        let mut seq = 12;
        let update = json!({"seq":15,"allow_input":true});
        assert!(input_change(&update, &mut seq)?);
        for bad in [
            update,
            json!({"seq":14,"allow_input":true}),
            json!({"allow_input":false}),
            json!({"seq":16,"allow_input":1}),
            json!({"seq":16.0,"allow_input":true}),
        ] {
            assert!(input_change(&bad, &mut seq).is_err());
        }
        assert!(!input_change(
            &json!({"seq":16,"allow_input":false}),
            &mut seq
        )?);
        Ok(())
    }
}
