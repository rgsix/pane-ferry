use crate::network::{self, Device};
use paneferry_transport as transport;
use serde::Deserialize;
use serde_json::{json, Value};
use tauri::AppHandle;

#[cfg(any(windows, test))]
mod slot;
#[cfg(any(windows, test))]
mod stream;
#[cfg(windows)]
pub(crate) mod windows;

#[cfg(any(target_os = "linux", all(test, target_os = "macos")))]
use std::{
    io::Read,
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::Path,
    process::{Child, Command, Stdio},
    sync::Mutex,
};
#[derive(Default)]
pub struct Service {
    #[cfg(windows)]
    windows: std::sync::Mutex<slot::Slot>,
    #[cfg(any(target_os = "linux", all(test, target_os = "macos")))]
    receiver: Mutex<Option<Receiver>>,
}
#[cfg(any(target_os = "linux", all(test, target_os = "macos")))]
struct Receiver {
    peer: String,
    offer: String,
    process: Child,
    status: UnixStream,
    phase: &'static str,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Offer,
    Stop,
    Accept,
    Detach,
}

fn offer_id(value: Option<&str>) -> Result<&str, String> {
    value
        .filter(|id| uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == *id))
        .ok_or_else(|| "屏幕扩展邀请已失效，请刷新。".into())
}

#[cfg(any(target_os = "linux", all(test, target_os = "macos")))]
impl Service {
    fn current(
        &self,
        check_exit_for: Option<&str>,
    ) -> Result<std::sync::MutexGuard<'_, Option<Receiver>>, String> {
        let mut current = self.receiver.lock().map_err(|_| "副屏状态读取失败。")?;
        // Reaping a failed child reports its error only once. A background
        // query for a different peer must not consume that notification.
        if let Some(r) = current
            .as_mut()
            .filter(|r| check_exit_for.is_none_or(|peer| r.peer == peer))
        {
            if let Some(exit) = r.process.try_wait().map_err(|_| "副屏状态读取失败。")? {
                *current = None;
                if !exit.success() {
                    return Err(
                        "副屏连接失败，请检查图形桌面、视频解码器和源设备的录屏权限。".into(),
                    );
                }
            }
        }
        Ok(current)
    }
    fn receiving(&self, peer: &str) -> Result<Option<(String, &'static str)>, String> {
        let mut current = self.current(Some(peer))?;
        let Some(r) = current.as_mut().filter(|r| r.peer == peer) else {
            return Ok(None);
        };
        // Read only transitions from our own child. Process exit, not a
        // missing status update, determines when ownership ends.
        let mut bytes = [0; 256];
        if let Ok(n) = r.status.read(&mut bytes) {
            for byte in &bytes[..n] {
                match byte {
                    b'A' => r.phase = "active",
                    b'R' => r.phase = "reconnecting",
                    _ => (),
                }
            }
        }
        Ok(Some((r.offer.clone(), r.phase)))
    }
    fn accept(&self, script: &Path, peer: &str, offer: &str) -> Result<(), String> {
        let mut current = self.current(None)?;
        if let Some(r) = current.as_ref() {
            return if r.peer == peer && r.offer == offer {
                Ok(())
            } else {
                Err("本机屏幕正在显示另一条扩展连接。".into())
            };
        }
        let (status, output) = UnixStream::pair()
            .and_then(|(status, output)| {
                status.set_nonblocking(true)?;
                output.set_nonblocking(true)?;
                Ok((status, output))
            })
            .map_err(|_| "副屏状态通道创建失败。")?;
        let process = Command::new("/usr/bin/python3")
            .arg("-I")
            .arg(script)
            .args([peer, offer])
            .env("GDK_BACKEND", "x11")
            .env("PANEFERRY_DISPLAY_STATUS", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::from(OwnedFd::from(output)))
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "副屏接收器未能启动。")?;
        *current = Some(Receiver {
            peer: peer.into(),
            offer: offer.into(),
            process,
            status,
            phase: "connecting",
        });
        Ok(())
    }
    fn detach(&self, peer: &str, offer: &str) -> Result<(), String> {
        let mut current = self.current(Some(peer))?;
        if let Some(r) = current.as_mut() {
            if r.peer != peer || r.offer != offer {
                return Err("当前设备已切换，请刷新。".into());
            }
            drop(r.process.stdin.take());
        }
        Ok(())
    }
    fn forget(&self, peer: &str) {
        if let Ok(mut current) = self.current(Some(peer)) {
            if let Some(r) = current.as_mut().filter(|r| r.peer == peer) {
                drop(r.process.stdin.take());
            }
        }
    }
}

pub fn forget(app: &AppHandle, peer: &str) {
    #[cfg(target_os = "macos")]
    if let Ok(status) = source(app, "local", peer, None) {
        if let Some(id) = status["offer"].as_str() {
            let _ = source(app, "stop", peer, Some(id));
        }
    }
    #[cfg(target_os = "linux")]
    {
        use tauri::Manager;
        app.state::<Service>().forget(peer);
    }
    #[cfg(windows)]
    {
        use tauri::Manager;
        if let Ok(mut slot) = app.state::<Service>().windows.lock() {
            slot.forget(peer);
        }
    }
}

#[cfg(target_os = "macos")]
fn source(app: &AppHandle, action: &str, peer: &str, offer: Option<&str>) -> Result<Value, String> {
    let mut body = json!({"type":format!("display.extension.{action}"),"peer_id":peer});
    if let Some(offer) = offer {
        body["offer"] = json!(offer);
    }
    crate::local_node::screen_extension(app, body)
}

async fn peer_status(
    app: &AppHandle,
    endpoint: &Device,
) -> Result<transport::DisplayExtensionPeer, String> {
    let target = network::target(app, endpoint).map_err(|e| e.to_string())?;
    transport::display_extension_peer(&target)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn display_extension_status(
    app: AppHandle,
    endpoint: Device,
    service: tauri::State<'_, Service>,
) -> Result<Value, String> {
    endpoint.validate().map_err(|e| e.to_string())?;
    #[cfg(target_os = "macos")]
    let local = source(&app, "local", &endpoint.peer_id, None).unwrap_or(Value::Null);
    #[cfg(not(target_os = "macos"))]
    let local = Value::Null;
    #[cfg(any(target_os = "linux", windows))]
    if let Some((offer, phase)) = service.receiving(&endpoint.peer_id)? {
        // A failed network probe must not delay the local retry or exit UI.
        return Ok(
            json!({"local":local, "remote":null, "receiving":offer, "receiver_state":phase}),
        );
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    let _ = &service;
    let remote = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        peer_status(&app, &endpoint),
    )
    .await
    .ok()
    .and_then(Result::ok);
    #[cfg(windows)]
    let remote = if let Some(mut remote) = remote {
        service.slot()?.filter_offer(&endpoint.peer_id, &mut remote);
        Some(remote)
    } else {
        None
    };
    Ok(json!({"local":local, "remote":remote, "receiving":null}))
}

#[tauri::command]
pub async fn display_extension_action(
    app: AppHandle,
    endpoint: Device,
    action: Action,
    offer: Option<String>,
    service: tauri::State<'_, Service>,
) -> Result<(), String> {
    endpoint.validate().map_err(|e| e.to_string())?;
    let _ = (&app, &offer, &service);
    match action {
        #[cfg(target_os = "macos")]
        Action::Offer => {
            if !peer_status(&app, &endpoint).await?.receive {
                return Err("所选设备暂不支持接收扩展画面。".into());
            }
            source(&app, "offer", &endpoint.peer_id, None)?;
            Ok(())
        }
        #[cfg(target_os = "macos")]
        Action::Stop => {
            source(
                &app,
                "stop",
                &endpoint.peer_id,
                Some(offer_id(offer.as_deref())?),
            )?;
            Ok(())
        }
        #[cfg(any(target_os = "linux", windows))]
        Action::Accept => {
            let id = offer_id(offer.as_deref())?;
            let target = network::target(&app, &endpoint).map_err(|e| e.to_string())?;
            let query = async {
                transport::display_extension_peer(&target)
                    .await
                    .map_err(|e| e.to_string())
            };
            #[cfg(windows)]
            let query = service.slot()?.while_open(query);
            let remote = query.await?;
            if !remote.source || remote.offer.as_deref() != Some(id) {
                return Err("对方已结束这次扩展邀请。".into());
            }
            #[cfg(windows)]
            {
                service.accept(&app, &endpoint.peer_id, id, target.socket)
            }
            #[cfg(target_os = "linux")]
            {
                let installation = crate::linux::runtime::installation(&app)?;
                let script = installation.receiver.with_file_name("screen_extension.py");
                if !script.is_file() || std::env::var_os("DISPLAY").is_none() {
                    return Err("接收副屏需要本机图形桌面和 X11 或 XWayland。".into());
                }
                service.accept(&script, &endpoint.peer_id, id)
            }
        }
        #[cfg(any(target_os = "linux", windows))]
        Action::Detach => service.detach(&endpoint.peer_id, offer_id(offer.as_deref())?),
        _ => Err("本机暂不支持此屏幕扩展操作。".into()),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[test]
    fn receiver_reports_transitions_only_to_its_owner_and_keeps_stdin_for_detach() {
        use std::io::Write;
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fixture.py");
        std::fs::write(&script, "import os\nassert os.environ['PANEFERRY_DISPLAY_STATUS']=='1'\nwhile data := os.read(0, 1):\n    os.write(1, data)\n").unwrap();
        let service = Service::default();
        service.accept(&script, "a", "one").unwrap();
        assert_eq!(
            service.receiving("a").unwrap(),
            Some(("one".into(), "connecting"))
        );
        for (byte, phase) in [(b'A', "active"), (b'R', "reconnecting"), (b'A', "active")] {
            service
                .current(None)
                .unwrap()
                .as_mut()
                .unwrap()
                .process
                .stdin
                .as_mut()
                .unwrap()
                .write_all(&[byte])
                .unwrap();
            let until = Instant::now() + Duration::from_secs(3);
            assert!(service.receiving("b").unwrap().is_none());
            while service.receiving("a").unwrap() != Some(("one".into(), phase)) {
                assert!(Instant::now() < until, "missing {phase}");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        service.detach("a", "one").unwrap();
        assert!(service
            .receiver
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .process
            .wait()
            .unwrap()
            .success());
        assert!(service.receiving("a").unwrap().is_none());
    }

    #[test]
    fn another_peer_cannot_consume_a_receiver_failure() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fixture.py");
        std::fs::write(&script, "raise SystemExit(1)\n").unwrap();
        let service = Service::default();
        service.accept(&script, "a", "one").unwrap();
        {
            let mut slot = service.receiver.lock().unwrap();
            assert!(!slot.as_mut().unwrap().process.wait().unwrap().success());
        }
        assert_eq!(service.receiving("b").unwrap(), None);
        service.forget("b");
        assert!(service.receiving("a").unwrap_err().contains("副屏连接失败"));
        assert_eq!(service.receiving("a").unwrap(), None);
    }

    #[test]
    fn receiver_is_owned_by_one_peer_and_offer_until_it_exits() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fixture.py");
        std::fs::write(&script, "import sys\nsys.stdin.buffer.read()\n").unwrap();
        let service = Service::default();
        service.accept(&script, "a", "one").unwrap();
        let pid = || {
            service
                .current(None)
                .unwrap()
                .as_ref()
                .unwrap()
                .process
                .id()
        };
        let first = pid();
        service.accept(&script, "a", "one").unwrap();
        assert_eq!(pid(), first);
        assert!(service.accept(&script, "b", "one").is_err());
        assert!(service.detach("a", "two").is_err());
        service.forget("b");
        assert!(service
            .current(None)
            .unwrap()
            .as_ref()
            .unwrap()
            .process
            .stdin
            .is_some());
        service.detach("a", "one").unwrap();
        service
            .current(None)
            .unwrap()
            .as_mut()
            .map(|r| r.process.wait().unwrap());
        assert!(service.current(None).unwrap().is_none());
    }
}
