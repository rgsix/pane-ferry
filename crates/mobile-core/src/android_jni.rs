//! JNI contract for io.lanremoteapp.android.nativebridge.NativeBridge.
//! See ../README.md for Kotlin declarations, operation schemas and lifetimes.
//! No Java-visible raw pointers. Lookups clone the handle and release the table
//! lock before any I/O, waiting, Java calls, or shutdown.
use crate::{
    AudioCallback, AudioSession, DisplayExtensionSession, MobileClient, SessionCallback,
    WindowSession,
};
use anyhow::{ensure, Context, Result};
use jni::{
    objects::{GlobalRef, JObject, JString, JValue},
    sys::{jlong, jstring},
    JNIEnv, JavaVM,
};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{Arc, LazyLock, Mutex},
};

#[derive(Clone)]
enum Resource {
    Client(Arc<MobileClient>),
    Audio(Arc<AudioSession>),
    Window(Arc<WindowSession>),
    Display(Arc<DisplayExtensionSession>),
}

#[derive(Default)]
struct Registry {
    next: jlong,
    entries: HashMap<jlong, Resource>,
}

static HANDLES: LazyLock<Mutex<Registry>> = LazyLock::new(Mutex::default);

fn register(value: Resource) -> Result<jlong> {
    let mut table = HANDLES.lock().unwrap();
    let key = table.next.checked_add(1).context("handle_limit")?;
    table.next = key;
    table.entries.insert(key, value);
    Ok(key)
}

fn resource(key: jlong) -> Result<Resource> {
    HANDLES
        .lock()
        .unwrap()
        .entries
        .get(&key)
        .cloned()
        .context("invalid_handle")
}

fn client(key: jlong) -> Result<Arc<MobileClient>> {
    match resource(key)? {
        Resource::Client(c) => Ok(c),
        _ => anyhow::bail!("invalid_handle"),
    }
}

// Never stringify a serde error (it may quote the input), a Java exception
// or a remote error message into Logcat. Only stable codes cross the boundary.
fn invoke<'a, T: Default>(mut env: JNIEnv<'a>, f: impl FnOnce(&mut JNIEnv<'a>) -> Result<T>) -> T {
    let error = match catch_unwind(AssertUnwindSafe(|| f(&mut env))) {
        Ok(Ok(value)) => return value,
        Ok(Err(e)) => e.to_string(),
        Err(_) => "native_failure".to_owned(),
    };
    let code = if error.len() <= 64 && error.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
        error.as_str()
    } else {
        "operation_failed"
    };
    if !env.exception_check().unwrap_or(true) {
        let _ = env.throw_new("java/lang/IllegalStateException", code);
    }
    T::default()
}

fn string(env: &mut JNIEnv, input: &JString) -> Result<String> {
    let text: String = env.get_string(input)?.into();
    ensure!(text.len() <= 65536, "invalid_request");
    Ok(text)
}

fn parse<T: DeserializeOwned>(env: &mut JNIEnv, input: &JString) -> Result<T> {
    serde_json::from_str(&string(env, input)?)
        .ok()
        .context("invalid_request")
}

fn output(env: &JNIEnv, value: Value) -> Result<jstring> {
    Ok(env.new_string(value.to_string())?.into_raw())
}

struct Callbacks {
    vm: JavaVM,
    target: GlobalRef,
}

const VIDEO: (&str, &str) = ("onVideoFrame", "(Ljava/lang/String;[B)V");
const AUDIO: (&str, &str) = ("onAudioFrame", "([B)V");

impl Callbacks {
    fn create(env: &mut JNIEnv, target: JObject, frame: (&str, &str)) -> Result<Arc<Self>> {
        let class = env.get_object_class(&target)?;
        env.get_method_id(&class, "onEvent", "(Ljava/lang/String;)V")?;
        env.get_method_id(&class, frame.0, frame.1)?;
        Ok(Arc::new(Self {
            vm: env.get_java_vm()?,
            target: env.new_global_ref(target)?,
        }))
    }

    fn deliver(&self, call: impl FnOnce(&mut JNIEnv) -> jni::errors::Result<()>) {
        let Ok(mut env) = self.vm.attach_current_thread_as_daemon() else {
            return;
        };
        // Workers live across frames. Limit JNI locals to this call, including
        // the byte[] and temporary class refs used by call_method.
        if env.with_local_frame(8, call).is_err() {
            // Do not describe exceptions (which prints their contents).
            let _ = env.exception_clear();
        }
    }

    fn event(&self, value: &Value) {
        self.deliver(|env| {
            let meta = env.new_string(value.to_string())?;
            env.call_method(
                self.target.as_obj(),
                "onEvent",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&meta)],
            )?;
            Ok(())
        });
    }
}

impl SessionCallback for Callbacks {
    fn on_event(&self, event: &Value) {
        self.event(event);
    }
    fn on_video_frame(&self, meta: &Value, payload: &[u8]) {
        self.deliver(|env| {
            let text = env.new_string(meta.to_string())?;
            let bytes = env.byte_array_from_slice(payload)?;
            env.call_method(
                self.target.as_obj(),
                VIDEO.0,
                VIDEO.1,
                &[JValue::Object(&text), JValue::Object(&bytes)],
            )?;
            Ok(())
        });
    }
}

impl AudioCallback for Callbacks {
    fn on_event(&self, event: &Value) {
        self.event(event);
    }
    fn on_audio_frame(&self, pcm: &[u8]) {
        self.deliver(|env| {
            let bytes = env.byte_array_from_slice(pcm)?;
            env.call_method(
                self.target.as_obj(),
                AUDIO.0,
                AUDIO.1,
                &[JValue::Object(&bytes)],
            )?;
            Ok(())
        });
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum ClientRequest {
    Status {},
    DiscoverLan {},
    Pair {
        invitation: String,
        #[serde(default)]
        address: Option<String>,
        #[serde(default)]
        addresses: Vec<String>,
    },
    UpdatePeerAddress {
        peer_id: String,
        address: String,
    },
    RevokePeer {
        peer_id: String,
    },
    #[serde(alias = "list_remote")]
    ListRemoteOverview {
        peer_id: String,
    },
    DisplayExtensionStatus {
        peer_id: String,
    },
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    SetAudioMode {
        mode: crate::AudioMode,
    },
    SetAudioPaused {
        paused: bool,
    },
    SendPointer {
        window_id: u32,
        x: i32,
        y: i32,
        button: u8,
        pressed: bool,
    },
    SendKey {
        window_id: u32,
        keysym: u32,
        logical_key: String,
        pressed: bool,
    },
    CommitText {
        window_id: u32,
        text: String,
    },
    #[serde(alias = "resize")]
    ConfigureWindow {
        window_id: u32,
        width: u32,
        height: u32,
        #[serde(default)]
        adaptive: bool,
        #[serde(default)]
        force: bool,
    },
    RestoreWindow {
        #[serde(default, deserialize_with = "explicit_window_id")]
        window_id: Option<u32>,
    },
    #[serde(alias = "focus")]
    FocusWindow {
        window_id: u32,
        #[serde(default)]
        activate: bool,
    },
    AckFrame {
        frame_id: u64,
    },
    RequestKeyframe {
        window_id: u32,
    },
    CopyClipboard {
        window_id: u32,
    },
    PasteClipboard {
        window_id: u32,
        text: String,
    },
}

fn explicit_window_id<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<u32>, D::Error> {
    u32::deserialize(de).map(Some)
}

fn command(key: jlong, request: Command) -> Result<Value> {
    use Command::*;
    let session = resource(key)?;
    if let Resource::Audio(audio) = session {
        match request {
            SetAudioMode { mode } => audio.set_audio_mode(mode)?,
            SetAudioPaused { paused } => audio.set_paused(paused)?,
            _ => anyhow::bail!("invalid_handle"),
        }
        return Ok(json!({}));
    }
    if let Resource::Display(display) = session {
        match request {
            AckFrame { frame_id } => display.ack_frame(frame_id)?,
            SendPointer {
                window_id,
                x,
                y,
                button,
                pressed,
            } => display.send_pointer(window_id, x, y, button, pressed)?,
            _ => anyhow::bail!("read_only"),
        }
        return Ok(json!({}));
    }
    let Resource::Window(window) = session else {
        anyhow::bail!("invalid_handle")
    };
    match request {
        SetAudioMode { .. } | SetAudioPaused { .. } => anyhow::bail!("invalid_handle"),
        SendPointer {
            window_id,
            x,
            y,
            button,
            pressed,
        } => window.send_pointer(window_id, x, y, button, pressed)?,
        SendKey {
            window_id,
            keysym,
            logical_key,
            pressed,
        } => window.send_key(window_id, keysym, &logical_key, pressed)?,
        CommitText { window_id, text } => window.commit_text(window_id, &text)?,
        ConfigureWindow {
            window_id,
            width,
            height,
            adaptive,
            force,
        } => window.resize(window_id, width, height, adaptive, force)?,
        RestoreWindow { window_id } => window.restore_window(window_id)?,
        FocusWindow {
            window_id,
            activate,
        } => window.focus(window_id, activate)?,
        AckFrame { frame_id } => window.ack_frame(frame_id)?,
        RequestKeyframe { window_id } => window.request_keyframe(window_id)?,
        CopyClipboard { window_id } => {
            return Ok(json!({"text":window.copy_clipboard(window_id)?}))
        }
        PasteClipboard { window_id, text } => window.paste_clipboard(window_id, &text)?,
    }
    Ok(json!({}))
}

#[no_mangle]
pub extern "system" fn Java_io_lanremoteapp_android_nativebridge_NativeBridge_nativeCreate(
    env: JNIEnv,
    _: JObject,
    dir: JString,
    name: JString,
) -> jlong {
    invoke(env, |env| {
        let client = MobileClient::new(string(env, &dir)?.into(), string(env, &name)?)?;
        register(Resource::Client(Arc::new(client)))
    })
}

#[no_mangle]
pub extern "system" fn Java_io_lanremoteapp_android_nativebridge_NativeBridge_nativeClient(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    request: JString,
) -> jstring {
    use ClientRequest::*;
    invoke(env, |env| {
        let client = client(handle)?;
        let result = match parse(env, &request)? {
            Status {} => json!(client.status()),
            DiscoverLan {} => json!({"devices": client.discover_lan()?}),
            Pair {
                invitation,
                address,
                addresses,
            } => json!(client.pair_candidates(&invitation, address.as_deref(), &addresses)?),
            UpdatePeerAddress { peer_id, address } => {
                client.update_peer_address(peer_id, address)?;
                json!({})
            }
            RevokePeer { peer_id } => {
                client.revoke_peer(peer_id)?;
                json!({})
            }
            ListRemoteOverview { peer_id } => json!(client.list_remote_overview(peer_id)?),
            DisplayExtensionStatus { peer_id } => {
                json!({"extension":client.display_extension_status(&peer_id)?})
            }
        };
        output(env, result)
    })
}

#[no_mangle]
pub extern "system" fn Java_io_lanremoteapp_android_nativebridge_NativeBridge_nativeOpenWindow(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    request: JString,
    callback: JObject,
) -> jlong {
    invoke(env, |env| {
        let session = client(handle)?.open_window_session(
            parse(env, &request)?,
            Callbacks::create(env, callback, VIDEO)?,
        )?;
        register(Resource::Window(session))
    })
}

#[no_mangle]
pub extern "system" fn Java_io_lanremoteapp_android_nativebridge_NativeBridge_nativeOpenDisplay(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    peer: JString,
    offer: JString,
    callback: JObject,
) -> jlong {
    invoke(env, |env| {
        let session = client(handle)?.open_display_extension(
            string(env, &peer)?,
            string(env, &offer)?,
            Callbacks::create(env, callback, VIDEO)?,
        )?;
        register(Resource::Display(session))
    })
}

#[no_mangle]
pub extern "system" fn Java_io_lanremoteapp_android_nativebridge_NativeBridge_nativeOpenAudio(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    peer: JString,
    callback: JObject,
) -> jlong {
    invoke(env, |env| {
        let session = client(handle)?.open_audio(
            string(env, &peer)?,
            Callbacks::create(env, callback, AUDIO)?,
        )?;
        register(Resource::Audio(session))
    })
}

#[no_mangle]
pub extern "system" fn Java_io_lanremoteapp_android_nativebridge_NativeBridge_nativeCommand(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
    request: JString,
) -> jstring {
    invoke(env, |env| {
        let value = command(handle, parse(env, &request)?)?;
        output(env, value)
    })
}

#[no_mangle]
pub extern "system" fn Java_io_lanremoteapp_android_nativebridge_NativeBridge_nativeClose(
    env: JNIEnv,
    _: JObject,
    handle: jlong,
) {
    invoke(env, |_| {
        ensure!(
            tokio::runtime::Handle::try_current().is_err(),
            "io_thread_required"
        );
        let entry = HANDLES.lock().unwrap().entries.remove(&handle);
        match entry {
            Some(Resource::Audio(audio)) => {
                audio.close();
                Ok(())
            }
            Some(Resource::Window(w)) => w.detach(),
            Some(Resource::Display(d)) => d.release(),
            Some(Resource::Client(_)) | None => Ok(()),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_accepts_legacy_and_address_free_requests_and_discovery_is_strict() {
        for (fields, expected, count) in [
            (json!({}), None, 0),
            (json!({"address":"host.local"}), Some("host.local"), 0),
            (
                json!({"address":null,"addresses":["192.0.2.4","192.0.2.5:5555"]}),
                None,
                2,
            ),
            (json!({"address":""}), Some(""), 0),
        ] {
            let mut request = fields;
            request["op"] = json!("pair");
            request["invitation"] = json!("placeholder");
            let ClientRequest::Pair {
                address, addresses, ..
            } = serde_json::from_value(request).unwrap()
            else {
                panic!("expected pair")
            };
            assert_eq!(address.as_deref(), expected);
            assert_eq!(addresses.len(), count);
        }
        assert!(matches!(
            serde_json::from_value(json!({"op":"discover_lan"})),
            Ok(ClientRequest::DiscoverLan {})
        ));
        for invalid in [
            json!({"op":"discover_lan","address":"192.0.2.3"}),
            json!({"op":"pair","addresses":[]}),
            json!({"op":"pair","invitation":"placeholder","addresses":[1]}),
            json!({"op":"pair","invitation":"placeholder","unknown":true}),
        ] {
            assert!(serde_json::from_value::<ClientRequest>(invalid).is_err());
        }
    }
}
