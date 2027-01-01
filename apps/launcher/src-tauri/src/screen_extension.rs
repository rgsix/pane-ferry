use crate::{
    network::Device,
    runtime::{blocking, resolve_target},
};
use paneferry_transport as transport;
use serde::Deserialize;
use serde_json::{json, Value};
use tauri::AppHandle;
#[cfg(any(windows, target_os = "linux"))]
use tauri::Manager;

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
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};
#[derive(Default)]
pub struct Service {
    #[cfg(windows)]
    windows: std::sync::Mutex<slot::Slot>,
    #[cfg(any(target_os = "linux", all(test, target_os = "macos")))]
    receiver: Mutex<Option<Receiver>>,
    #[cfg(any(target_os = "linux", all(test, target_os = "macos")))]
    closed: AtomicBool,
}
#[cfg(any(target_os = "linux", all(test, target_os = "macos")))]
struct Receiver {
    peer: String,
    offer: String,
    process: Child,
    status: UnixStream,
    phase: &'static str,
}

#[cfg(any(target_os = "linux", all(test, target_os = "macos")))]
impl Drop for Receiver {
    fn drop(&mut self) {
        // Give the receiver time to release the remote display after EOF.
        drop(self.process.stdin.take());
        let until = Instant::now() + Duration::from_millis(400);
        loop {
            match self.process.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(10)),
                _ => break,
            }
        }
        if self.process.kill().is_err() {
            eprintln!("副屏接收器未能终止。");
        }
        if self.process.wait().is_err() {
            eprintln!("副屏接收器进程回收失败。");
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Offer,
    SetInput,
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
        if self.closed.load(Ordering::Acquire) {
            return Err("工作台已关闭。".into());
        }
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
    fn remove_receiver(mut current: std::sync::MutexGuard<'_, Option<Receiver>>) {
        // Receiver::drop waits for the child to exit. Keep status queries live.
        let removed = current.take();
        drop(current);
        drop(removed);
    }
    fn detach(&self, peer: &str, offer: &str) -> Result<(), String> {
        let current = self.current(Some(peer))?;
        if current
            .as_ref()
            .is_some_and(|r| r.peer != peer || r.offer != offer)
        {
            return Err("当前设备已切换，请刷新。".into());
        }
        Self::remove_receiver(current);
        Ok(())
    }
    fn forget(&self, peer: &str) {
        use crate::runtime::MutexExt;
        let current = self.receiver.lock_recover();
        if current.as_ref().is_some_and(|r| r.peer == peer) {
            Self::remove_receiver(current);
        }
    }
    pub fn shutdown(&self) {
        use crate::runtime::MutexExt;
        self.closed.store(true, Ordering::Release);
        Self::remove_receiver(self.receiver.lock_recover());
    }
}

pub fn forget(app: &AppHandle, peer: &str) {
    #[cfg(any(windows, target_os = "macos"))]
    if let Ok(status) = source_status(app, peer) {
        if let Some(id) = status["offer"].as_str() {
            if source_change(peer, Action::Stop, Some(id), None)
                .and_then(|body| crate::local_node::screen_extension(app, body))
                .is_err()
            {
                eprintln!("撤销配对后停止屏幕扩展失败。");
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        app.state::<Service>().forget(peer);
    }
    #[cfg(windows)]
    {
        if let Ok(mut slot) = app.state::<Service>().windows.lock() {
            slot.forget(peer);
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn source_status(app: &AppHandle, peer: &str) -> Result<Value, String> {
    crate::local_node::screen_extension(
        app,
        json!({"type":"display.extension.local","peer_id":peer}),
    )
}

#[cfg(any(windows, target_os = "macos"))]
fn source_change(
    peer: &str,
    action: Action,
    offer: Option<&str>,
    allow_input: Option<bool>,
) -> Result<Value, String> {
    match action {
        Action::Offer if offer.is_none() => {
            let mut body = json!({"type":"display.extension.offer","peer_id":peer});
            // Older nodes reject unknown fields. Their default is view-only.
            if allow_input == Some(true) {
                body["allow_input"] = json!(true);
            }
            Ok(body)
        }
        Action::SetInput => {
            let id = offer_id(offer)?;
            let allow = allow_input.ok_or("请选择是否允许副屏触控。")?;
            Ok(
                json!({"type":"display.extension.input","peer_id":peer,"offer":id,"allow_input":allow}),
            )
        }
        Action::Stop if allow_input.is_none() => {
            let id = offer_id(offer)?;
            Ok(json!({"type":"display.extension.stop","peer_id":peer,"offer":id}))
        }
        _ => Err("屏幕扩展操作无效。".into()),
    }
}

async fn peer_status(
    app: &AppHandle,
    endpoint: &Device,
) -> Result<transport::DisplayExtensionPeer, String> {
    let target = resolve_target(app, endpoint)
        .await
        .map_err(|e| e.to_string())?;
    transport::display_extension_peer(&target)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn display_extension_status(app: AppHandle, endpoint: Device) -> Result<Value, String> {
    endpoint.validate().map_err(|e| e.to_string())?;
    #[cfg(any(windows, target_os = "macos"))]
    let local = {
        let (app, peer) = (app.clone(), endpoint.peer_id.clone());
        blocking(move || source_status(&app, &peer))
            .await
            .unwrap_or(Value::Null)
    };
    #[cfg(not(any(windows, target_os = "macos")))]
    let local = Value::Null;
    #[cfg(any(target_os = "linux", windows))]
    let receiving = {
        let (app, peer) = (app.clone(), endpoint.peer_id.clone());
        blocking(move || app.state::<Service>().receiving(&peer)).await?
    };
    #[cfg(any(target_os = "linux", windows))]
    if let Some((offer, phase)) = receiving {
        // A failed network probe must not delay the local retry or exit UI.
        return Ok(
            json!({"local":local, "remote":null, "receiving":offer, "receiver_state":phase}),
        );
    }
    let remote = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        peer_status(&app, &endpoint),
    )
    .await
    .ok()
    .and_then(Result::ok);
    Ok(json!({"local":local, "remote":remote, "receiving":null}))
}

#[tauri::command]
pub async fn display_extension_action(
    app: AppHandle,
    endpoint: Device,
    action: Action,
    offer: Option<String>,
    allow_input: Option<bool>,
    automatic: Option<bool>,
) -> Result<(), String> {
    endpoint.validate().map_err(|e| e.to_string())?;
    if automatic == Some(true) && !matches!(action, Action::Accept) {
        return Err("只有接收扩展屏可自动执行。".into());
    }
    if allow_input.is_some() && !matches!(action, Action::Offer | Action::SetInput) {
        return Err("此操作不能更改副屏触控权限。".into());
    }
    match action {
        #[cfg(any(windows, target_os = "macos"))]
        Action::Offer | Action::Stop | Action::SetInput => {
            if matches!(action, Action::Offer) && !peer_status(&app, &endpoint).await?.receive {
                return Err("所选设备暂不支持接收扩展画面。".into());
            }
            let body = source_change(&endpoint.peer_id, action, offer.as_deref(), allow_input)?;
            blocking(move || crate::local_node::screen_extension(&app, body)).await?;
            Ok(())
        }
        #[cfg(any(target_os = "linux", windows))]
        Action::Accept => {
            let id = offer_id(offer.as_deref())?.to_owned();
            app.state::<crate::display_auto_accept::Service>().claim(
                &endpoint.peer_id,
                &id,
                automatic == Some(true),
            )?;
            let target = resolve_target(&app, &endpoint)
                .await
                .map_err(|e| e.to_string())?;
            let query = async {
                transport::display_extension_peer(&target)
                    .await
                    .map_err(|e| e.to_string())
            };
            #[cfg(windows)]
            let query = app.state::<Service>().slot()?.while_open(query);
            let remote = query.await?;
            if !remote.source
                || remote.offer.as_deref() != Some(id.as_str())
                || remote
                    .pending_ms
                    .is_some_and(|ms| !(1..=120_000).contains(&ms))
            {
                return Err("对方已结束这次扩展邀请。".into());
            }
            return blocking(move || {
                if automatic == Some(true) {
                    let status = crate::network::manage(&app, json!({"op":"status"}))?;
                    app.state::<crate::display_auto_accept::Service>()
                        .check_enabled(&endpoint.peer_id, &status)?;
                }
                #[cfg(windows)]
                return app
                    .state::<Service>()
                    .accept(&app, &endpoint.peer_id, &id, target.socket);
                #[cfg(target_os = "linux")]
                {
                    let installation = crate::linux::runtime::installation(&app)?;
                    let script = installation.receiver.with_file_name("screen_extension.py");
                    if !script.is_file() || std::env::var_os("DISPLAY").is_none() {
                        return Err("接收副屏需要本机图形桌面和 X11 或 XWayland。".into());
                    }
                    app.state::<Service>()
                        .accept(&script, &endpoint.peer_id, &id)
                }
            })
            .await;
        }
        #[cfg(any(target_os = "linux", windows))]
        Action::Detach => {
            let id = offer_id(offer.as_deref())?.to_owned();
            blocking(move || app.state::<Service>().detach(&endpoint.peer_id, &id)).await
        }
        #[cfg(not(windows))]
        _ => Err("本机暂不支持此屏幕扩展操作。".into()),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    #[test]
    fn extension_touch_is_local_explicit_and_bound_to_the_offer() {
        let id = uuid::Uuid::new_v4().to_string();
        for allow in [None, Some(false)] {
            assert_eq!(
                source_change("peer", Action::Offer, None, allow).unwrap(),
                json!({"type":"display.extension.offer","peer_id":"peer"})
            );
        }
        assert_eq!(
            source_change("peer", Action::Offer, None, Some(true)).unwrap()["allow_input"],
            true
        );
        for allow in [false, true] {
            let action: Action = serde_json::from_str(r#""set_input""#).unwrap();
            assert_eq!(
                source_change("peer", action, Some(&id), Some(allow)).unwrap(),
                json!({"type":"display.extension.input","peer_id":"peer","offer":id,"allow_input":allow})
            );
        }
        assert!(source_change("peer", Action::SetInput, None, Some(true)).is_err());
        assert!(source_change("peer", Action::SetInput, Some("bad"), Some(true)).is_err());
        assert!(source_change("peer", Action::SetInput, Some(&id), None).is_err());
        for action in [Action::Accept, Action::Detach, Action::Stop] {
            assert!(source_change("peer", action, Some(&id), Some(true)).is_err());
        }
    }

    #[test]
    fn receiver_slot_is_unlocked_while_detach_waits_for_exit() {
        let dir = tempfile::tempdir().unwrap();
        paneferry_platform::storage::private_directory(dir.path()).unwrap();
        let script = dir.path().join("delayed_exit.py");
        std::fs::write(
            &script,
            "import os, sys, time\nos.write(1, b'A')\nsys.stdin.buffer.read()\nos.write(1, b'E')\ntime.sleep(30)\n",
        ).unwrap();
        let service = Service::default();
        service.accept(&script, "a", "one").unwrap();
        let mut status = service
            .current(None)
            .unwrap()
            .as_ref()
            .unwrap()
            .status
            .try_clone()
            .unwrap();
        status.set_nonblocking(false).unwrap();
        status
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut marker = [0];
        status.read_exact(&mut marker).unwrap();
        assert_eq!(&marker, b"A");
        std::thread::scope(|scope| {
            scope.spawn(|| service.detach("a", "one").unwrap());
            // EOF on the child's stdin signals that Receiver::drop has begun.
            status.read_exact(&mut marker).unwrap();
            assert_eq!(&marker, b"E");
            assert!(service.receiver.try_lock().unwrap().is_none());
        });
    }

    #[test]
    fn unresponsive_receiver_is_reaped_on_detach_forget_shutdown_and_drop() {
        let dir = tempfile::tempdir().unwrap();
        paneferry_platform::storage::private_directory(dir.path()).unwrap();
        let script = dir.path().join("slow.py");
        std::fs::write(&script, "import time\ntime.sleep(30)\n").unwrap();
        for cleanup in ["detach", "forget", "shutdown", "drop"] {
            let service = Service::default();
            service.accept(&script, "a", "one").unwrap();
            let pid = service
                .current(None)
                .unwrap()
                .as_ref()
                .unwrap()
                .process
                .id();
            let start = Instant::now();
            match cleanup {
                "detach" => service.detach("a", "one").unwrap(),
                "forget" => service.forget("a"),
                "shutdown" => {
                    service.shutdown();
                    service.shutdown();
                    assert!(service.accept(&script, "a", "one").is_err());
                }
                _ => drop(service),
            }
            assert!(start.elapsed() < Duration::from_secs(3));
            assert_eq!(
                unsafe { libc::waitpid(pid as libc::pid_t, std::ptr::null_mut(), libc::WNOHANG) },
                -1
            );
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ECHILD)
            );
        }
    }

    #[test]
    fn receiver_reports_transitions_only_to_its_owner_and_keeps_stdin_for_detach() {
        use std::io::Write;
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        paneferry_platform::storage::private_directory(dir.path()).unwrap();
        let script = dir.path().join("fixture.py");
        std::fs::write(&script, "import os\nassert os.environ['PANEFERRY_DISPLAY_STATUS']=='1'\nwhile data := os.read(0, 1):\n    os.write(1, data)\nopen(__file__+'.exited', 'w').close()\n").unwrap();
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
        assert!(
            dir.path().join("fixture.py.exited").exists(),
            "receiver should exit cleanly on stdin EOF"
        );
        assert!(service.receiving("a").unwrap().is_none());
    }

    #[test]
    fn another_peer_cannot_consume_a_receiver_failure() {
        let dir = tempfile::tempdir().unwrap();
        paneferry_platform::storage::private_directory(dir.path()).unwrap();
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
        paneferry_platform::storage::private_directory(dir.path()).unwrap();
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
        assert!(service.current(None).unwrap().is_none());
    }
}
