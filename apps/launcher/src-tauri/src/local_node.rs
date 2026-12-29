use crate::runtime::MutexExt;
use serde_json::{json, Value};
use std::{
    ffi::{CStr, OsStr},
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
            net::UnixStream,
        },
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    time::{Duration, Instant},
};
use tauri::Manager;

struct Lifecycle {
    synced: bool,
    exiting: bool,
}

static LIFECYCLE: Mutex<Lifecycle> = Mutex::new(Lifecycle {
    synced: false,
    exiting: false,
});

fn same_bundle(actual: &Path, expected: &Path) -> bool {
    actual == expected
        || matches!((actual.canonicalize(), expected.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

fn idle(info: &Value) -> bool {
    info["session_count"].as_u64().unwrap_or(0) == 0
        && info["audio_takeover_active"] != true
        && info
            .get("isolated_window_count")
            .is_none_or(|count| count.as_u64() == Some(0))
        && info
            .get("isolated_windows")
            .is_none_or(|windows| windows.as_array().is_some_and(Vec::is_empty))
}

fn has_screen_recording(info: &Value) -> bool {
    info["permissions"]["screen_recording"].as_bool() == Some(true)
}

fn should_restart_on_startup(info: &Value, expected_bundle: &Path) -> bool {
    idle(info)
        && (!has_screen_recording(info)
            || !info["bundle_path"]
                .as_str()
                .is_some_and(|path| same_bundle(Path::new(path), expected_bundle)))
}

fn should_restart_for_permission_refresh(info: &Value) -> bool {
    idle(info) && !has_screen_recording(info)
}

fn should_shutdown_on_exit(info: &Value) -> bool {
    idle(info) && (info["sharing_enabled"].as_bool() != Some(true) || !has_screen_recording(info))
}

fn sanitize_public_info(mut info: Value) -> Value {
    if let Some(object) = info.as_object_mut() {
        object.remove("bundle_path");
        object.remove("pid");
    }
    info
}

fn directory(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    Ok(app
        .path()
        .app_data_dir()
        .map_err(|_| "无法定位本机服务。")?
        .join("Node"))
}
fn component(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    app.path()
        .resolve("PaneFerryNode.app", tauri::path::BaseDirectory::Resource)
        .map_err(|_| "缺少本机共享组件。".into())
}
pub fn reveal_component(app: &tauri::AppHandle) -> Result<(), String> {
    // Reveal the exact bundled copy used by ensure, never a development copy
    // found by display name or LaunchServices' duplicate bundle registration.
    let status = Command::new("/usr/bin/open")
        .arg("-R")
        .arg(component(app)?)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| "未能显示本机共享组件。")?;
    if status.success() {
        Ok(())
    } else {
        Err("未能显示本机共享组件。".into())
    }
}
fn request(reader: &mut BufReader<UnixStream>, mut body: Value) -> Result<Value, String> {
    body["version"] = json!(1);
    let mut data = serde_json::to_vec(&body).map_err(|_| "请求无效。")?;
    data.push(b'\n');
    reader
        .get_mut()
        .write_all(&data)
        .map_err(|_| "本机服务连接失败。")?;
    let mut line = String::new();
    // Local node.info can include 16 escaped UTF-8 window and application names.
    reader
        .take(128 * 1024)
        .read_line(&mut line)
        .map_err(|_| "本机服务响应失败。")?;
    if !line.ends_with('\n') {
        return Err("本机服务响应无效。".into());
    }
    serde_json::from_str(&line).map_err(|_| "本机服务响应无效。".into())
}

fn connect(path: &Path) -> Result<BufReader<UnixStream>, String> {
    let socket = UnixStream::connect(path).map_err(|_| "本机服务尚未就绪。")?;
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|_| "本机服务连接失败。")?;
    socket
        .set_write_timeout(Some(Duration::from_secs(5)))
        .map_err(|_| "本机服务连接失败。")?;
    let mut reader = BufReader::new(socket);
    if request(&mut reader, json!({"type":"hello"}))?["type"] != "hello" {
        return Err("本机服务协议不兼容。".into());
    }
    Ok(reader)
}

fn exchange(path: &Path, body: Value) -> Result<Value, String> {
    let kind = body["type"].as_str().unwrap_or_default();
    let isolation = matches!(kind, "isolation.set" | "isolation.reclaim");
    let display = matches!(
        kind,
        "display.extension.local"
            | "display.extension.offer"
            | "display.extension.input"
            | "display.extension.stop"
            | "display.extension.shutdown"
    );
    if !isolation
        && !display
        && !matches!(
            kind,
            "node.info" | "sharing.set" | "permissions.request" | "audio.reclaim"
        )
    {
        return Err("本机管理请求无效。".into());
    }
    let reclaim_audio = kind == "audio.reclaim";
    let result = request(&mut connect(path)?, body)?;
    if result["type"] == "error" {
        if reclaim_audio {
            return Err("未能恢复本机外放，请检查本机共享组件和音频输出。".into());
        }
        if isolation {
            return Err(match result["code"].as_str() {
                Some("display_extension_unavailable") => "这台 Mac 暂不支持并发隔离屏。",
                Some("invalid_request") => "请更新 Mac 本机共享组件后再使用并发隔离屏。",
                _ => "并发隔离屏操作失败，请检查辅助功能权限后重试。",
            }
            .into());
        }
        if display {
            if result["code"] == "accessibility_required" {
                return Err("开启副屏触控需要辅助功能权限。请在 Mac「系统设置 → 隐私与安全性 → 辅助功能」中允许窗渡的本机共享组件，或关闭触控仅显示画面。".into());
            }
            return Err(paneferry_transport::remote_error_message(
                result["code"].as_str().unwrap_or("capture_failed"),
            ));
        }
        return Err("本机共享操作失败，请检查系统权限。".into());
    }
    if isolation
        && (result["type"] != "node.info"
            || !result["isolation_enabled"].is_boolean()
            || !result["isolated_window_count"].is_u64())
    {
        return Err("本机共享组件未确认并发隔离屏状态。".into());
    }
    Ok(result)
}

fn node_info(socket: &Path) -> Result<Value, String> {
    let info = exchange(socket, json!({"type":"node.info"}))?;
    if info["type"] != "node.info" {
        return Err("本机服务响应无效。".into());
    }
    Ok(info)
}

fn peer_pid(stream: &UnixStream) -> Result<libc::pid_t, String> {
    let fd = stream.as_raw_fd();
    let (mut uid, mut gid) = (0, 0);
    let mut pid: libc::pid_t = 0;
    let mut size = size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: stream owns fd for both calls and the output buffers match the socket options.
    let verified = unsafe {
        libc::getpeereid(fd, &mut uid, &mut gid) == 0
            && uid == libc::geteuid()
            && libc::getsockopt(
                fd,
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&mut pid as *mut libc::pid_t).cast(),
                &mut size,
            ) == 0
    };
    if !verified || size as usize != size_of::<libc::pid_t>() || pid <= 1 {
        return Err("无法确认本机共享组件的进程。".into());
    }
    Ok(pid)
}

fn is_node_executable(pid: libc::pid_t) -> bool {
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: proc_pidpath receives the full size of the writable buffer.
    let len = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    len > 0
        && CStr::from_bytes_until_nul(&path).is_ok_and(|name| {
            Path::new(OsStr::from_bytes(name.to_bytes()))
                .ends_with("PaneFerryNode.app/Contents/MacOS/PaneFerryNode")
        })
}

fn clean_stale_sockets(socket: &Path) -> io::Result<()> {
    // Hold the same flock as Node.swift so a replacement cannot bind during cleanup.
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(socket.with_file_name(".service.lock"))?;
    paneferry_platform::storage::try_lock_exclusive(&lock)?;
    for path in [socket, &socket.with_file_name("node.sock")] {
        match UnixStream::connect(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {}
            Err(e) => return Err(e),
            Ok(_) => return Err(io::ErrorKind::AddrInUse.into()),
        }
        let meta = fs::symlink_metadata(path)?;
        if !meta.file_type().is_socket() || meta.uid() != unsafe { libc::geteuid() } {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        fs::remove_file(path)?;
    }
    Ok(())
}

// None means the peer became busy after our first observation. Keep serving
// through the existing socket instead of retrying the shutdown on every poll.
fn request_shutdown(socket: &Path) -> Result<Option<libc::pid_t>, String> {
    let mut connection = connect(socket)?;
    // Only the kernel's peer identity on this connection may identify a signal target.
    let pid = peer_pid(connection.get_ref())?;
    let reply = request(&mut connection, json!({"type":"node.shutdown"}))?;
    if reply["type"] == "error" && reply["code"] == "session_controlled" {
        return Ok(None);
    }
    if reply["type"] == "error" && reply["code"] == "invalid_request" {
        // Old nodes don't implement shutdown. Recheck idleness on the very same
        // connection and never escalate a busy response or a transport failure.
        let info = request(&mut connection, json!({"type":"node.info"}))?;
        if info["type"] != "node.info" || info.get("bundle_path").is_some() {
            return Err("未能安全停止旧版本的本机共享组件。".into());
        }
        if !idle(&info) {
            return Ok(None);
        }
        // Legacy session_count excludes display extensions. A query for an
        // unrelated peer reports "busy" while a display belongs to anyone else.
        if info["display_extension_source"] == true {
            let display = request(
                &mut connection,
                json!({"type":"display.extension.local", "peer_id":uuid::Uuid::nil().to_string()}),
            )?;
            if display["type"] != "display.extension.status" || display["state"] != "idle" {
                return Ok(None);
            }
        }
        if !is_node_executable(pid) || unsafe { libc::kill(pid, libc::SIGTERM) } != 0 {
            return Err("旧版本的本机共享组件未能退出。".into());
        }
    } else if reply["type"] != "node.stopping" {
        return Err("本机共享组件正在使用中。".into());
    }
    Ok(Some(pid))
}

fn stop_running(socket: &Path) -> Result<bool, String> {
    let Some(pid) = request_shutdown(socket)? else {
        return Ok(false);
    };
    let deadline = Instant::now() + Duration::from_millis(2500);
    while Instant::now() < deadline {
        // A graceful node unlinks its listeners before closing the instance lock.
        // A legacy node leaves both socket files behind when it exits.
        if unsafe { libc::kill(pid, 0) } == -1
            && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            && clean_stale_sockets(socket).is_ok()
        {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err("等待本机共享组件退出超时。".into())
}

fn launch(bundle: &Path, socket: &Path) -> Result<(), String> {
    // LaunchServices gives the accessory app its own TCC responsibility.
    // Directly spawning its executable attributes permission checks to this
    // Rust launcher, so a user's grant to the helper cannot take effect.
    let status = Command::new("/usr/bin/open")
        .args(["-g", "-n", "-a"])
        .arg(bundle)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|_| "本机服务启动失败。")?;
    if !status.success() {
        return Err("本机服务启动失败。".into());
    }
    for _ in 0..50 {
        if UnixStream::connect(socket).is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err("本机服务启动超时。".into())
}

impl Lifecycle {
    fn ensure(
        &mut self,
        app: &tauri::AppHandle,
        refresh_permissions: bool,
    ) -> Result<PathBuf, String> {
        if self.exiting {
            return Err("启动器正在退出。".into());
        }
        let socket = directory(app)?.join("management.sock");
        let running = match UnixStream::connect(&socket) {
            Ok(_) => true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => false,
            Err(_) => return Err("本机服务连接失败。".into()),
        };
        if running && self.synced && !refresh_permissions {
            return Ok(socket);
        }
        let bundle = component(app)?;
        if running {
            let info = node_info(&socket)?;
            // Startup already covers a permission refresh. Never launch twice
            // when the first request is a refresh and TCC is still denied.
            let restart = if !self.synced {
                should_restart_on_startup(&info, &bundle)
            } else {
                should_restart_for_permission_refresh(&info)
            };
            if !restart {
                self.synced = true;
                return Ok(socket);
            }
        }
        if !bundle.join("Contents/MacOS/PaneFerryNode").is_file() {
            return Err("缺少本机共享组件。".into());
        }
        if !running || stop_running(&socket)? {
            launch(&bundle, &socket)?;
        }
        self.synced = true;
        Ok(socket)
    }
}

fn local_request(app: &tauri::AppHandle, body: Value) -> Result<Value, String> {
    let mut state = LIFECYCLE.lock_recover();
    let socket = state.ensure(app, false)?;
    exchange(&socket, body).map(sanitize_public_info)
}

pub fn info(app: &tauri::AppHandle) -> Result<Value, String> {
    local_request(app, json!({"type":"node.info"}))
}

pub fn refresh_permissions(app: &tauri::AppHandle) -> Result<Value, String> {
    let mut state = LIFECYCLE.lock_recover();
    let socket = state.ensure(app, true)?;
    node_info(&socket).map(sanitize_public_info)
}

pub fn screen_extension(app: &tauri::AppHandle, body: Value) -> Result<Value, String> {
    local_request(app, body)
}

fn stop_screen_extension(app: &tauri::AppHandle) {
    if let Ok(directory) = directory(app) {
        let _ = exchange(
            &directory.join("management.sock"),
            json!({"type":"display.extension.shutdown"}),
        );
    }
}

pub fn on_launcher_exit(app: &tauri::AppHandle) {
    let mut state = LIFECYCLE.lock_recover();
    // Prevent queued polls from relaunching a node while Tauri is exiting.
    state.exiting = true;
    stop_screen_extension(app);
    if let Ok(directory) = directory(app) {
        let socket = directory.join("management.sock");
        if node_info(&socket).is_ok_and(|info| should_shutdown_on_exit(&info)) {
            let _ = stop_running(&socket);
        }
    }
}

pub fn publisher(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let socket = LIFECYCLE.lock_recover().ensure(app, false)?;
    Ok(socket.with_file_name("node.sock"))
}

pub fn sharing(app: &tauri::AppHandle, enabled: bool) -> Result<Value, String> {
    local_request(app, json!({"type":"sharing.set","enabled":enabled}))
}

pub fn set_concurrent_isolation(app: &tauri::AppHandle, enabled: bool) -> Result<Value, String> {
    local_request(app, json!({"type":"isolation.set","enabled":enabled}))
}

pub fn reclaim_isolated_windows(app: &tauri::AppHandle) -> Result<Value, String> {
    local_request(app, json!({"type":"isolation.reclaim"}))
}

pub fn reclaim_audio(app: &tauri::AppHandle) -> Result<Value, String> {
    local_request(app, json!({"type":"audio.reclaim"}))
}

pub fn permissions(app: &tauri::AppHandle) -> Result<Value, String> {
    local_request(app, json!({"type":"permissions.request"}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::{fs::symlink, net::UnixListener};

    fn status(sessions: u64, recording: bool, sharing: bool) -> Value {
        json!({
            "type": "node.info", "session_count": sessions, "sharing_enabled": sharing,
            "permissions": {"screen_recording": recording, "accessibility": false},
            "bundle_path": "/current/PaneFerryNode.app", "pid": 123
        })
    }

    #[test]
    fn startup_aligns_idle_nodes_and_never_replaces_a_busy_node() {
        let expected = Path::new("/current/PaneFerryNode.app");
        for sessions in [0, 1] {
            for recording in [false, true] {
                let mut info = status(sessions, recording, true);
                assert_eq!(
                    should_restart_on_startup(&info, expected),
                    sessions == 0 && !recording
                );
                info["bundle_path"] = json!("/old/PaneFerryNode.app");
                assert_eq!(should_restart_on_startup(&info, expected), sessions == 0);
                info.as_object_mut().unwrap().remove("bundle_path");
                assert_eq!(should_restart_on_startup(&info, expected), sessions == 0);
            }
        }
    }

    #[test]
    fn bundle_identity_resolves_aliases_but_not_two_missing_paths() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("PaneFerryNode.app");
        let alias = dir.path().join("alias.app");
        let other = dir.path().join("other.app");
        assert!(!same_bundle(&bundle, &other));
        fs::create_dir(&bundle).unwrap();
        fs::create_dir(&other).unwrap();
        symlink(&bundle, &alias).unwrap();
        assert!(same_bundle(&bundle, &alias));
        assert!(same_bundle(&alias, &bundle));
        assert!(!same_bundle(&bundle, &other));
        let mut info = status(0, true, false);
        info["bundle_path"] = json!(alias);
        assert!(!should_restart_on_startup(&info, &bundle));
    }

    #[test]
    fn permission_refresh_and_exit_preserve_active_sessions_and_background_sharing() {
        for sessions in [0, 2] {
            for recording in [false, true] {
                for sharing in [false, true] {
                    let info = status(sessions, recording, sharing);
                    assert_eq!(
                        should_restart_for_permission_refresh(&info),
                        sessions == 0 && !recording
                    );
                    assert_eq!(
                        should_shutdown_on_exit(&info),
                        sessions == 0 && (!recording || !sharing)
                    );
                }
            }
        }
        let missing = json!({"sharing_enabled":true, "bundle_path":"current"});
        assert!(should_restart_on_startup(&missing, Path::new("current")));
        assert!(should_restart_for_permission_refresh(&missing));
        assert!(should_shutdown_on_exit(&missing));
        let missing_sharing = json!({"permissions":{"screen_recording":true}});
        assert!(!should_restart_for_permission_refresh(&missing_sharing));
        assert!(should_shutdown_on_exit(&missing_sharing));
    }

    #[test]
    fn isolated_windows_protect_the_publisher_even_with_a_stale_session_count() {
        let mut info = status(0, false, false);
        info["isolated_window_count"] = json!(1);
        info["isolated_windows"] = json!([{"window_id":17,"title":"Book","app_name":"Editor"}]);
        assert!(!should_restart_on_startup(
            &info,
            Path::new("/new/PaneFerryNode.app")
        ));
        assert!(!should_restart_for_permission_refresh(&info));
        assert!(!should_shutdown_on_exit(&info));
        info["isolated_window_count"] = json!(0);
        assert!(!idle(&info));
        info["isolated_windows"] = json!([]);
        assert!(should_shutdown_on_exit(&info));
        info["isolated_window_count"] = json!(1);
        assert!(!idle(&info));
    }

    #[test]
    fn audio_reclaim_only_uses_the_local_management_socket_and_retains_audio_flags() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("management.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let mut info = status(0, true, true);
        info["audio_takeover_active"] = json!(true);
        info["audio_takeover_supported"] = json!(true);
        assert!(!idle(&info));
        assert_eq!(
            sanitize_public_info(info.clone())["audio_takeover_active"],
            true
        );
        info["audio_takeover_active"] = json!(false);
        let server = std::thread::spawn(move || {
            let mut stream = BufReader::new(listener.accept().unwrap().0);
            for (kind, reply) in [("hello", json!({"type":"hello"})), ("audio.reclaim", info)] {
                let mut line = String::new();
                stream.read_line(&mut line).unwrap();
                assert_eq!(
                    serde_json::from_str::<Value>(&line).unwrap(),
                    json!({"type":kind,"version":1})
                );
                writeln!(stream.get_mut(), "{reply}").unwrap();
            }
        });
        let returned =
            sanitize_public_info(exchange(&socket, json!({"type":"audio.reclaim"})).unwrap());
        server.join().unwrap();
        assert_eq!(returned["audio_takeover_active"], false);
        assert_eq!(returned["audio_takeover_supported"], true);
        assert!(returned.get("pid").is_none() && returned.get("bundle_path").is_none());
        assert_eq!(
            exchange(&socket, json!({"type":"audio.mode","mode":"takeover"})).unwrap_err(),
            "本机管理请求无效。"
        );
    }

    #[test]
    fn isolation_management_expects_confirmed_local_status_and_preserves_the_window_list() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("management.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let set = json!({"type":"isolation.set","enabled":true});
        let reclaim = json!({"type":"isolation.reclaim"});
        let mut active = status(16, true, true);
        active["isolation_available"] = json!(true);
        active["isolation_enabled"] = json!(true);
        active["isolated_window_count"] = json!(16);
        active["isolated_windows"] = Value::Array(
            (1..=16)
                .map(|id| {
                    json!({
                        "window_id":id, "title":"\n".repeat(512), "app_name":"Editor"
                    })
                })
                .collect(),
        );
        let mut returned = active.clone();
        returned["isolated_window_count"] = json!(0);
        returned["isolated_windows"] = json!([]);
        let cases = [
            (set.clone(), active.clone()),
            (reclaim.clone(), returned.clone()),
            (reclaim.clone(), json!({"type":"node.info"})),
            (
                set.clone(),
                json!({"type":"error","code":"display_extension_unavailable"}),
            ),
        ];
        let server = std::thread::spawn(move || {
            for (mut command, reply) in cases {
                let mut stream = BufReader::new(listener.accept().unwrap().0);
                command["version"] = json!(1);
                for (expected, response) in [
                    (json!({"type":"hello","version":1}), json!({"type":"hello"})),
                    (command, reply),
                ] {
                    let mut line = String::new();
                    stream.read_line(&mut line).unwrap();
                    assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), expected);
                    writeln!(stream.get_mut(), "{response}").unwrap();
                }
            }
        });
        let result = sanitize_public_info(exchange(&socket, set.clone()).unwrap());
        assert_eq!(result["isolated_windows"], active["isolated_windows"]);
        assert!(result.get("pid").is_none() && result.get("bundle_path").is_none());
        assert_eq!(exchange(&socket, reclaim.clone()).unwrap(), returned);
        assert!(exchange(&socket, reclaim).is_err());
        assert!(exchange(&socket, set).unwrap_err().contains("暂不支持"));
        server.join().unwrap();
    }

    #[test]
    fn public_info_excludes_only_management_identity() {
        let public = sanitize_public_info(status(2, true, false));
        assert_eq!(
            public,
            json!({
                "type": "node.info", "session_count": 2, "sharing_enabled": false,
                "permissions": {"screen_recording": true, "accessibility": false}
            })
        );
        assert_eq!(sanitize_public_info(public.clone()), public);
    }

    #[test]
    fn peer_identity_comes_from_the_socket_and_rejects_an_unrelated_executable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("management.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let client = UnixStream::connect(&path).unwrap();
        let _server = listener.accept().unwrap();
        let pid = peer_pid(&client).unwrap();
        assert_eq!(pid as u32, std::process::id());
        assert!(!is_node_executable(pid));
    }

    #[test]
    fn touch_permission_error_explains_how_to_keep_viewing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("management.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let mut stream = BufReader::new(listener.accept().unwrap().0);
            for reply in [
                json!({"type":"hello"}),
                json!({"type":"error","code":"accessibility_required"}),
            ] {
                let mut line = String::new();
                stream.read_line(&mut line).unwrap();
                writeln!(stream.get_mut(), "{reply}").unwrap();
            }
        });
        let error = exchange(
            &path,
            json!({"type":"display.extension.input","allow_input":true}),
        )
        .unwrap_err();
        server.join().unwrap();
        assert!(error.contains("辅助功能") && error.contains("仅显示画面"));
    }

    #[test]
    fn shutdown_accepts_only_an_ack_or_a_verified_idle_legacy_peer() {
        let legacy = || json!({"type":"error","code":"invalid_request"});
        for (reply, legacy_sessions, display) in [
            (json!({"type":"node.stopping"}), None, None),
            (
                json!({"type":"error","code":"session_controlled"}),
                None,
                None,
            ),
            (legacy(), Some(1), None),
            (legacy(), Some(0), None),
            (legacy(), Some(0), Some("busy")),
            (legacy(), Some(0), Some("idle")),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("management.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            let acknowledged = reply["type"] == "node.stopping";
            let busy = reply["code"] == "session_controlled"
                || legacy_sessions == Some(1)
                || display == Some("busy");
            let server = std::thread::spawn(move || {
                let mut stream = BufReader::new(listener.accept().unwrap().0);
                let mut responses =
                    vec![("hello", json!({"type":"hello"})), ("node.shutdown", reply)];
                if let Some(count) = legacy_sessions {
                    responses.push((
                        "node.info",
                        json!({"type":"node.info","session_count":count, "display_extension_source":display.is_some()}),
                    ));
                }
                if let Some(state) = display {
                    responses.push((
                        "display.extension.local",
                        json!({"type":"display.extension.status","state":state}),
                    ));
                }
                for (kind, response) in responses {
                    let mut line = String::new();
                    stream.read_line(&mut line).unwrap();
                    let mut expected = json!({"type":kind,"version":1});
                    if kind == "display.extension.local" {
                        expected["peer_id"] = json!(uuid::Uuid::nil().to_string());
                    }
                    assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), expected);
                    writeln!(stream.get_mut(), "{response}").unwrap();
                }
                assert_eq!(stream.read(&mut [0]).unwrap(), 0);
            });
            // This fixture is the test executable. Even when it claims to be
            // an idle legacy node it must never be sent SIGTERM.
            let result = request_shutdown(&socket);
            server.join().unwrap();
            assert_eq!(matches!(result, Ok(Some(_))), acknowledged);
            assert_eq!(matches!(result, Ok(None)), busy);
        }
    }

    #[test]
    fn cleanup_requires_the_instance_lock_and_only_unlinks_stale_sockets() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("management.sock");
        let publisher = dir.path().join("node.sock");
        let lock = fs::File::create(dir.path().join(".service.lock")).unwrap();
        paneferry_platform::storage::try_lock_exclusive(&lock).unwrap();
        let listener = UnixListener::bind(&socket).unwrap();
        drop(UnixListener::bind(&publisher).unwrap());
        assert_eq!(
            clean_stale_sockets(&socket).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(lock);
        assert_eq!(
            clean_stale_sockets(&socket).unwrap_err().kind(),
            io::ErrorKind::AddrInUse
        );
        drop(listener);
        clean_stale_sockets(&socket).unwrap();
        assert!(!socket.exists() && !publisher.exists());
        fs::write(&socket, b"keep").unwrap();
        assert!(clean_stale_sockets(&socket).is_err());
        assert_eq!(fs::read(&socket).unwrap(), b"keep");
    }
}
