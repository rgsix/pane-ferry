#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use paneferry_transport::{self as transport, AppCatalog};
use serde::Serialize;
use std::sync::Arc;
mod runtime;
use runtime::{blocking, resolve_target};
#[cfg(not(windows))]
use std::{path::PathBuf, process::Command};
use tauri::Manager;
mod audio;
mod display_auto_accept;
mod display_settings;
mod lan;
mod legacy_settings;
#[cfg(any(target_os = "linux", all(test, target_os = "macos")))]
mod linux;
#[cfg_attr(windows, path = "windows/local_node.rs")]
#[cfg_attr(target_os = "linux", path = "linux/local_node.rs")]
mod local_node;
#[cfg_attr(windows, path = "windows/network.rs")]
mod network;
mod screen_extension;
mod settings;
mod updater;
use network::Device;
mod auto_connect;
#[cfg(not(windows))]
mod host_group;
#[cfg(any(windows, test))]
mod receiver;
#[cfg(target_os = "macos")]
mod window_host;
#[cfg(windows)]
use receiver as host_group;
#[cfg(any(windows, test))]
#[path = "windows/rpc.rs"]
mod local_rpc;
#[tauri::command]
async fn local_node_info(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    blocking(move || local_node::info(&app)).await
}
#[tauri::command]
async fn reclaim_audio(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    blocking(move || {
        let reply = local_node::reclaim_audio(&app)?;
        confirmed_audio_reclaim(reply, || local_node::info(&app))
    })
    .await
}
fn confirmed_audio_reclaim(
    reply: serde_json::Value,
    refresh: impl FnOnce() -> Result<serde_json::Value, String>,
) -> Result<serde_json::Value, String> {
    let info = if reply["type"] == "audio.reclaimed" && reply["active"] == false {
        // Linux acknowledges the operation separately from the node snapshot.
        refresh()?
    } else {
        reply
    };
    if info["type"] != "node.info" || info["audio_takeover_active"] != false {
        return Err("本机尚未确认恢复外放，请重试。".into());
    }
    Ok(info)
}
#[tauri::command]
async fn set_local_sharing(
    app: tauri::AppHandle,
    enabled: bool,
) -> Result<serde_json::Value, String> {
    blocking(move || local_node::sharing(&app, enabled)).await
}
#[tauri::command]
async fn set_concurrent_isolation(
    app: tauri::AppHandle,
    enabled: bool,
) -> Result<serde_json::Value, String> {
    #[cfg(any(windows, target_os = "macos"))]
    return blocking(move || local_node::set_concurrent_isolation(&app, enabled)).await;
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = (app, enabled);
        Err("双人并发隔离屏仅支持 Mac 或 Windows 发布端。".into())
    }
}
#[tauri::command]
async fn reclaim_isolated_windows(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    #[cfg(any(windows, target_os = "macos"))]
    return blocking(move || local_node::reclaim_isolated_windows(&app)).await;
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = app;
        Err("收回隔离窗口仅支持 Mac 或 Windows 发布端。".into())
    }
}
#[tauri::command]
async fn request_local_permissions(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    blocking(move || local_node::permissions(&app)).await
}
#[tauri::command]
async fn refresh_local_permissions(app: tauri::AppHandle) -> Result<serde_json::Value, String> {
    #[cfg(target_os = "macos")]
    return blocking(move || local_node::refresh_permissions(&app)).await;
    #[cfg(not(target_os = "macos"))]
    blocking(move || local_node::info(&app)).await
}
#[tauri::command]
async fn reveal_local_component(app: tauri::AppHandle) -> Result<(), String> {
    blocking(move || local_node::reveal_component(&app)).await
}
fn checked_network_request(body: serde_json::Value) -> Result<serde_json::Value, String> {
    match body["op"].as_str() {
        Some("status" | "invite" | "discover" | "pair" | "revoke" | "address") => Ok(body),
        _ => Err("操作无效。".into()),
    }
}
#[tauri::command]
async fn network_action(
    app: tauri::AppHandle,
    body: serde_json::Value,
) -> Result<serde_json::Value, String> {
    let body = checked_network_request(body)?;
    blocking(move || {
        let revoked = (body["op"] == "revoke")
            .then(|| body["device_id"].as_str().unwrap_or_default().to_string());
        let result = network::manage(&app, body)?;
        if let Some(peer) = revoked {
            app.state::<display_auto_accept::Service>().forget(&peer);
            app.state::<auto_connect::Service>().forget(&peer);
            app.state::<audio::Service>().forget(&peer);
            screen_extension::forget(&app, &peer);
        }
        Ok(result)
    })
    .await
}
#[cfg(test)]
mod network_action_tests {
    use super::checked_network_request;
    use serde_json::json;

    #[test]
    fn sharing_disabled_keeps_its_code_across_ipc() {
        let rejection = super::transport::Error::Remote("sharing_disabled".into());
        let value = json!(super::RequestFailure::from(rejection));
        assert_eq!(value["kind"], "remote");
        assert_eq!(value["code"], "sharing_disabled");
        let offline = json!(super::RequestFailure::from(
            super::transport::Error::Connection
        ));
        assert_eq!(offline["kind"], "connection");
        assert!(offline.get("code").is_none());
    }

    #[test]
    fn forwards_discovery_and_optional_pairing_routes_unchanged() {
        for request in [
            json!({"op":"discover"}),
            json!({"op":"pair","invitation":"fixture"}),
            json!({"op":"pair","invitation":"fixture","address":""}),
            json!({"op":"pair","invitation":"fixture","addresses":["192.0.2.3:42424"]}),
            json!({"op":"pair","invitation":"fixture","address":"pc.local","addresses":["192.0.2.4"]}),
        ] {
            assert_eq!(checked_network_request(request.clone()).unwrap(), request);
        }
    }

    #[test]
    fn reclaim_requires_a_confirmed_idle_snapshot_on_both_platforms() {
        let info = json!({"type":"node.info","audio_takeover_active":false,"audio_takeover_supported":true});
        assert_eq!(
            super::confirmed_audio_reclaim(info.clone(), || unreachable!()).unwrap(),
            info
        );
        let ack = json!({"type":"audio.reclaimed","version":1,"active":false});
        assert_eq!(
            super::confirmed_audio_reclaim(ack.clone(), || Ok(info.clone())).unwrap(),
            info
        );
        for invalid in [
            json!({"type":"node.info"}),
            json!({"type":"node.info","audio_takeover_active":true}),
            json!({"type":"audio.reclaimed","active":true}),
        ] {
            assert!(super::confirmed_audio_reclaim(invalid.clone(), || unreachable!()).is_err());
            assert!(super::confirmed_audio_reclaim(ack.clone(), || Ok(invalid)).is_err());
        }
    }

    #[test]
    fn discovery_does_not_expose_other_management_operations() {
        for request in [
            json!({}),
            json!({"op":"bulk-upload"}),
            json!({"op":"discover_lan"}),
            json!({"op":"isolation.set","enabled":true}),
            json!({"op":"isolation.reclaim"}),
            json!({"op":"audio.reclaim"}),
        ] {
            assert!(checked_network_request(request).is_err());
        }
    }
}
#[derive(Serialize)]
struct LaunchResult {
    session_id: Option<String>,
    display: Option<String>,
    pid: u32,
    message: String,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LaunchFailure {
    kind: &'static str,
    message: String,
    retry_same_request: bool,
    code: Option<String>,
}
impl LaunchFailure {
    fn local(message: String, retry_same_request: bool) -> Self {
        Self {
            kind: "client",
            message,
            retry_same_request,
            code: None,
        }
    }
}
impl From<transport::Error> for LaunchFailure {
    fn from(error: transport::Error) -> Self {
        Self {
            kind: error.kind(),
            message: error.to_string(),
            retry_same_request: error.retry_same_request(),
            code: error.remote_code().map(str::to_owned),
        }
    }
}
#[derive(Serialize)]
struct RequestFailure {
    kind: &'static str,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
}
impl From<transport::Error> for RequestFailure {
    fn from(error: transport::Error) -> Self {
        Self {
            kind: error.kind(),
            message: error.to_string(),
            code: error.remote_code().map(str::to_owned),
        }
    }
}
impl RequestFailure {
    fn local(message: impl Into<String>) -> Self {
        Self {
            kind: "client",
            message: message.into(),
            code: None,
        }
    }
}
#[tauri::command]
async fn list_apps(app: tauri::AppHandle, endpoint: Device) -> Result<AppCatalog, RequestFailure> {
    transport::catalog(&resolve_target(&app, &endpoint).await?)
        .await
        .map_err(RequestFailure::from)
}
#[tauri::command]
async fn list_desktop_windows(
    app: tauri::AppHandle,
    endpoint: Device,
) -> Result<transport::DesktopWindows, RequestFailure> {
    transport::desktop_windows(&resolve_target(&app, &endpoint).await?)
        .await
        .map_err(RequestFailure::from)
}
#[tauri::command]
async fn list_desktop_monitors(
    app: tauri::AppHandle,
    endpoint: Device,
) -> Result<transport::DesktopMonitors, RequestFailure> {
    transport::desktop_monitors(&resolve_target(&app, &endpoint).await?)
        .await
        .map_err(RequestFailure::from)
}
#[tauri::command]
async fn list_sessions(
    app: tauri::AppHandle,
    endpoint: Device,
) -> Result<Vec<transport::SessionInfo>, RequestFailure> {
    transport::sessions(&resolve_target(&app, &endpoint).await?)
        .await
        .map_err(RequestFailure::from)
}
#[cfg(target_os = "macos")]
fn native_host(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    if !cfg!(target_os = "macos") {
        return Err("原生 WindowHost 目前只支持 macOS。".into());
    }
    let path = app
        .path()
        .resolve(
            "PaneFerryWindowHost.app/Contents/MacOS/PaneFerryWindowHost",
            tauri::path::BaseDirectory::Resource,
        )
        .map_err(|_| "无法定位 WindowHost。")?;
    if !path.is_file() {
        return Err("请先运行 scripts/build-macos.sh 打包 WindowHost。".into());
    }
    Ok(path)
}
struct NativeHost {
    #[cfg(not(windows))]
    executable: PathBuf,
    group: String,
    #[cfg(target_os = "linux")]
    name: String,
}
#[cfg(windows)]
fn named_native_host(
    _app: &tauri::AppHandle,
    endpoint: &Device,
    app_id: &str,
    _name: Option<&str>,
) -> Result<NativeHost, String> {
    use sha2::{Digest, Sha256};
    let identity =
        serde_json::to_vec(&(1, endpoint.identity(), app_id)).map_err(|_| "应用身份无效。")?;
    Ok(NativeHost {
        group: format!("{:x}", Sha256::digest(identity)),
    })
}
#[cfg(target_os = "macos")]
fn named_native_host(
    app: &tauri::AppHandle,
    endpoint: &Device,
    app_id: &str,
    app_name: Option<&str>,
) -> Result<NativeHost, String> {
    let directory = app
        .path()
        .app_data_dir()
        .map_err(|_| "无法定位本机应用目录。")?
        .join("WindowHosts");
    let executable = window_host::prepare(
        &directory,
        &native_host(app)?,
        &endpoint.identity(),
        app_id,
        app_name,
    )?;
    Ok(NativeHost {
        executable,
        group: window_host::application_identity(&endpoint.identity(), app_id)
            .map_err(|_| "无法准备应用入口。")?,
    })
}
#[cfg(target_os = "linux")]
fn named_native_host(
    app: &tauri::AppHandle,
    endpoint: &Device,
    app_id: &str,
    app_name: Option<&str>,
) -> Result<NativeHost, String> {
    use sha2::{Digest, Sha256};
    let identity =
        serde_json::to_vec(&(1, endpoint.identity(), app_id)).map_err(|_| "应用身份无效。")?;
    Ok(NativeHost {
        executable: linux::runtime::installation(app)?.receiver,
        group: format!("{:x}", Sha256::digest(identity)),
        name: app_name
            .unwrap_or("远端应用")
            .chars()
            .filter(|c| !c.is_control())
            .take(128)
            .collect(),
    })
}
// Retain the exact peer that owns the operation gate. A late blocking
// completion must never recreate a revoked peer in the service.
struct PreparedHost {
    app: tauri::AppHandle,
    endpoint: Device,
    peer: Arc<auto_connect::Peer>,
    path: NativeHost,
}
impl PreparedHost {
    async fn prepare(
        app: &tauri::AppHandle,
        endpoint: &Device,
        peer: &Arc<auto_connect::Peer>,
        key: String,
        name: Option<String>,
    ) -> Result<Self, String> {
        let (app, endpoint, peer) = (app.clone(), endpoint.clone(), peer.clone());
        blocking(move || {
            let path = named_native_host(&app, &endpoint, &key, name.as_deref())?;
            Ok(Self {
                app,
                endpoint,
                peer,
                path,
            })
        })
        .await
    }
    async fn lookup(
        &self,
        session: Option<&str>,
        target: Option<&str>,
    ) -> Result<Option<String>, String> {
        let group = self.path.group.clone();
        let session = session.map(str::to_owned);
        let target = target.map(str::to_owned);
        blocking(move || host_group::lookup(&group, session.as_deref(), target.as_deref())).await
    }
    async fn attach(
        self,
        session: &str,
        icon: Option<String>,
        fps: u8,
        source: Option<auto_connect::Source>,
        background: bool,
    ) -> Result<u32, String> {
        let session = session.to_owned();
        blocking(move || {
            self.peer.check_active().map_err(|e| e.to_string())?;
            spawn_host(self, &session, icon, fps, source, background)
        })
        .await
    }
}
#[cfg(not(windows))]
fn spawn_host(
    host: PreparedHost,
    session_id: &str,
    icon_png: Option<String>,
    video_fps: u8,
    source: Option<auto_connect::Source>,
    background: bool,
) -> Result<u32, String> {
    let PreparedHost {
        app,
        endpoint,
        peer,
        path,
    } = host;
    if let Some(existing) = peer.existing("", Some(session_id)) {
        return Ok(existing.pid);
    }
    // Icons are already in the launcher catalog/window cache. Deliver once over
    // stdin, without command-line image data, temporary files or another scan.
    let icon = icon_png.filter(|value| !value.is_empty() && value.len() <= 24 * 1024);
    let picture_mode = app.state::<display_settings::Service>().mode();
    let video_color = app.state::<display_settings::Service>().color();
    #[cfg(target_os = "macos")]
    let mut command = Command::new(path.executable);
    #[cfg(target_os = "linux")]
    let mut command = {
        let mut value = Command::new("/usr/bin/python3");
        // Popup positioning in the existing GTK receiver uses X11 coordinates;
        // keep that backend independent of the management window's WebView.
        value.env("GDK_BACKEND", "x11");
        value
            .arg("-I")
            .arg(path.executable)
            .arg("--name")
            .arg(path.name);
        value
    };
    command
        .arg("--native-peer")
        .arg(&endpoint.peer_id)
        .arg("--native-state")
        .arg(network::directory(&app)?)
        .arg("--native-helper")
        .arg(network::binary(&app)?)
        .arg("--session")
        .arg(session_id)
        .arg("--fps")
        .arg(video_fps.to_string())
        .arg("--picture-mode")
        .arg(picture_mode.as_str())
        .arg("--video-color")
        .arg(video_color.as_str());
    if background {
        command.arg("--background-start");
    }
    let attached = host_group::attach_or_start(
        &path.group,
        &mut command,
        host_group::AttachRequest {
            session: session_id,
            target: source.as_ref().map(|s| s.target_id.as_str()),
            fps: video_fps,
            background,
            icon: icon.as_deref(),
            picture_mode,
            video_color,
        },
    )?;
    let pid = attached.pid;
    let (stop, stop_requests) = std::sync::mpsc::channel();
    let registration = source.map(|source| {
        let registration = peer.register(session_id, source, pid, video_fps);
        peer.set_stop(session_id, registration, stop);
        registration
    });
    let session_id = session_id.to_owned();
    attached.watch(stop_requests, move || {
        if let Some(registration) = registration {
            peer.closed(&session_id, pid, registration);
        }
    });
    Ok(pid)
}
#[cfg(windows)]
fn spawn_host(
    host: PreparedHost,
    session_id: &str,
    _icon: Option<String>,
    video_fps: u8,
    source: Option<auto_connect::Source>,
    background: bool,
) -> Result<u32, String> {
    receiver::spawn(
        &host.app,
        host.path.group,
        &host.endpoint,
        host.peer,
        session_id,
        video_fps,
        source,
        background,
    )
}
fn requested_video_fps(value: Option<u8>) -> Result<u8, transport::Error> {
    match value.unwrap_or(60) {
        fps @ (30 | 60) => Ok(fps),
        _ => Err(transport::Error::Invalid("请选择 30 或 60 帧/秒。")),
    }
}
#[cfg(test)]
mod frame_rate_tests {
    use super::*;
    #[test]
    fn default_and_explicit_choices_are_bounded_before_any_remote_operation() {
        assert_eq!(requested_video_fps(None).unwrap(), 60);
        for fps in [30, 60] {
            assert_eq!(requested_video_fps(Some(fps)).unwrap(), fps);
        }
        for fps in [0, 1, 24, 31, 59, 61, 90, 255] {
            assert!(matches!(
                requested_video_fps(Some(fps)),
                Err(transport::Error::Invalid(_))
            ));
        }
    }
}
#[tauri::command]
async fn resume_session(
    app: tauri::AppHandle,
    endpoint: Device,
    session_id: String,
    icon_png: Option<String>,
    app_name: Option<String>,
    video_fps: Option<u8>,
    application_key: Option<String>,
) -> Result<LaunchResult, RequestFailure> {
    endpoint.validate()?;
    let video_fps = requested_video_fps(video_fps)?;
    transport::validate_id(&session_id)?;
    if let Some(key) = &application_key {
        transport::validate_id(key)?;
    }
    let peer = app.state::<auto_connect::Service>().peer(&app, &endpoint);
    let intent = peer.manual(&format!("resume-{session_id}"), &session_id);
    let _gate = peer.gate.lock().await;
    peer.check_active()?;
    if let Some(result) = peer.existing("", Some(&session_id)) {
        intent.resolve();
        return Ok(result);
    }
    let session = transport::sessions(&resolve_target(&app, &endpoint).await?)
        .await
        .map_err(RequestFailure::from)?
        .into_iter()
        .find(|s| s.session_id == session_id)
        .ok_or_else(|| RequestFailure::local("远端会话已退出，请刷新列表。"))?;
    let key = application_key.unwrap_or_else(|| session.app_id.clone());
    let host = PreparedHost::prepare(&app, &endpoint, &peer, key.clone(), app_name)
        .await
        .map_err(RequestFailure::local)?;
    if session.controlled
        && host
            .lookup(Some(&session_id), None)
            .await
            .map_err(RequestFailure::local)?
            .is_none()
    {
        return Err(RequestFailure::local(
            "该会话已连接，请先在原宿主中断开，再重新连接。",
        ));
    }
    let source = (session.mode.as_deref() != Some("desktop")).then(|| auto_connect::Source {
        application_key: key,
        target_id: launch_target_id(&session.app_id, session.launch_mode),
    });
    if source.as_ref().is_some_and(|source| {
        app.state::<auto_connect::Service>()
            .configured_for(&endpoint.peer_id, &source.application_key)
    }) {
        app.state::<auto_connect::Service>()
            .prepare_baseline(&app, &endpoint, &peer)
            .await;
    }
    let pid = host
        .attach(&session_id, icon_png, video_fps, source, false)
        .await
        .map_err(RequestFailure::local)?;
    intent.resolve();
    Ok(LaunchResult {
        session_id: Some(session_id),
        display: Some(session.display.to_string()),
        pid,
        message: "原生窗口客户端已启动，请以实际窗口确认连接结果。".into(),
    })
}
#[tauri::command]
#[allow(
    clippy::too_many_arguments,
    reason = "Keep the flat launch_app invoke arguments"
)]
async fn launch_app(
    app: tauri::AppHandle,
    endpoint: Device,
    app_id: String,
    request_id: String,
    render_scale: Option<u8>,
    scene: Option<transport::SceneSize>,
    icon_png: Option<String>,
    app_name: Option<String>,
    video_fps: Option<u8>,
    application_key: Option<String>,
    launch_mode: Option<transport::LaunchMode>,
    isolated_window: Option<bool>,
) -> Result<LaunchResult, LaunchFailure> {
    endpoint.validate()?;
    requested_video_fps(video_fps)?;
    let isolated_window = isolated_window.unwrap_or(false);
    if isolated_window && (launch_mode != Some(transport::LaunchMode::Isolated) || scene.is_some())
    {
        return Err(transport::Error::Invalid("并发隔离需要已列出的应用窗口。").into());
    }
    transport::validate_id(&app_id)?;
    transport::validate_id(&request_id)?;
    if let Some(key) = &application_key {
        transport::validate_id(key)?;
    }
    let peer = app.state::<auto_connect::Service>().peer(&app, &endpoint);
    let intent = peer.manual(&request_id, &app_id);
    let _gate = peer.gate.lock().await;
    peer.check_active()?;
    if let Some(result) = peer.existing(&launch_target_id(&app_id, launch_mode), None) {
        intent.resolve();
        return Ok(result);
    }
    if app.state::<auto_connect::Service>().configured_for(
        &endpoint.peer_id,
        application_key.as_deref().unwrap_or(&app_id),
    ) {
        app.state::<auto_connect::Service>()
            .prepare_baseline(&app, &endpoint, &peer)
            .await;
    }
    let result = launch_connected(
        &peer,
        &app,
        &endpoint,
        LaunchRequest {
            app_id,
            request_id,
            render_scale,
            scene,
            icon_png,
            app_name,
            video_fps,
            application_key,
            launch_mode,
            isolated_window,
            background: false,
        },
    )
    .await;
    if result
        .as_ref()
        .err()
        .is_none_or(|error| !error.retry_same_request)
    {
        intent.resolve();
    }
    result
}
fn launch_target_id(app_id: &str, mode: Option<transport::LaunchMode>) -> String {
    match mode {
        Some(transport::LaunchMode::Desktop) => format!("{app_id}.desktop"),
        Some(transport::LaunchMode::Isolated) => format!("{app_id}.isolated"),
        _ => app_id.to_owned(),
    }
}
struct LaunchRequest {
    app_id: String,
    request_id: String,
    render_scale: Option<u8>,
    scene: Option<transport::SceneSize>,
    icon_png: Option<String>,
    app_name: Option<String>,
    video_fps: Option<u8>,
    application_key: Option<String>,
    launch_mode: Option<transport::LaunchMode>,
    isolated_window: bool,
    background: bool,
}
async fn launch_connected(
    peer: &Arc<auto_connect::Peer>,
    app: &tauri::AppHandle,
    endpoint: &Device,
    request: LaunchRequest,
) -> Result<LaunchResult, LaunchFailure> {
    endpoint.validate()?;
    // A local-sized scene canvas would resize the source even when the receiver
    // never sends window.configure. Source mode uses native window geometry.
    let scene = if app.state::<display_settings::Service>().mode()
        == display_settings::PictureMode::Source
    {
        None
    } else {
        request.scene
    };
    let video_fps = requested_video_fps(request.video_fps)?;
    transport::validate_id(&request.app_id)?;
    transport::validate_id(&request.request_id)?;
    let key = request
        .application_key
        .unwrap_or_else(|| request.app_id.clone());
    let host = PreparedHost::prepare(app, endpoint, peer, key.clone(), request.app_name)
        .await
        .map_err(|message| LaunchFailure::local(message, false))?;
    let target_id = launch_target_id(&request.app_id, request.launch_mode);
    let existing = host
        .lookup(None, Some(&target_id))
        .await
        .map_err(|message| LaunchFailure::local(message, true))?;
    let (session_id, display, message) = if let Some(session_id) = existing {
        (session_id, None, "该窗口已连接，继续使用现有接收窗口。")
    } else {
        // Startup uses ordinary resolution. Existing sessions retain source scale.
        let target = resolve_target(app, endpoint).await?;
        peer.check_active()?;
        let session = if request.isolated_window {
            transport::attach_isolated_window(&target, &request.app_id, &request.request_id).await?
        } else {
            transport::launch_native(
                &target,
                &request.app_id,
                &request.request_id,
                request.render_scale.unwrap_or(1),
                scene,
                request.launch_mode,
            )
            .await?
        };
        let message = if request.isolated_window {
            "已请求并发隔离，关闭接收窗口后归还原窗口。"
        } else if request.app_id.starts_with("window-") {
            "现有窗口客户端已启动，原应用的内容和登录状态保留。"
        } else {
            "已连接应用窗口；已有窗口保留原缩放。实际接收像素与放大比例见窗口标题。"
        };
        (session.session_id, Some(session.display), message)
    };
    let source = auto_connect::Source {
        application_key: key,
        target_id,
    };
    let pid = host
        .attach(
            &session_id,
            request.icon_png,
            video_fps,
            Some(source),
            request.background,
        )
        .await
        .map_err(|message| LaunchFailure::local(message, true))?;
    Ok(LaunchResult {
        session_id: Some(session_id),
        display,
        pid,
        message: message.into(),
    })
}
#[tauri::command]
async fn start_desktop(
    app: tauri::AppHandle,
    endpoint: Device,
    monitor_id: String,
    monitor_name: String,
    request_id: String,
    video_fps: Option<u8>,
) -> Result<LaunchResult, LaunchFailure> {
    endpoint.validate()?;
    let video_fps = requested_video_fps(video_fps)?;
    transport::validate_id(&monitor_id)?;
    transport::validate_id(&request_id)?;
    let name = format!(
        "远端桌面 · {}",
        monitor_name.chars().take(80).collect::<String>()
    );
    let peer = app.state::<auto_connect::Service>().peer(&app, &endpoint);
    let _gate = peer.gate.lock().await;
    peer.check_active()?;
    let host = PreparedHost::prepare(
        &app,
        &endpoint,
        &peer,
        format!("screen-{monitor_id}"),
        Some(name),
    )
    .await
    .map_err(|message| LaunchFailure::local(message, false))?;
    let target = resolve_target(&app, &endpoint).await?;
    peer.check_active()?;
    let session = transport::start_desktop(&target, &monitor_id, &request_id).await?;
    let pid = host
        .attach(&session.session_id, None, video_fps, None, false)
        .await
        .map_err(|message| LaunchFailure::local(message, true))?;
    Ok(LaunchResult {
        session_id: Some(session.session_id),
        display: Some(session.display),
        pid,
        message: "已连接当前登录的桌面；关闭本机窗口只会断开连接。".into(),
    })
}
fn main() {
    tauri::Builder::default()
        .setup(|app| {
            app.manage(updater::Service::new(app.path().app_cache_dir().ok()));
            app.manage(screen_extension::Service::default());
            app.manage(display_auto_accept::Service::open(
                app.path()
                    .app_data_dir()?
                    .join("display-extension-auto-accept.json"),
            ));
            #[cfg(target_os = "linux")]
            if let Ok(home) = app.path().home_dir() {
                if linux::migration::migrate(
                    &home.join(".local/state/lan-remoteapp/linux-preferences.json"),
                    &app.path().app_data_dir()?,
                )
                .is_err()
                {
                    eprintln!("旧版 Linux 显示偏好未能迁移，原配置保留。");
                }
            }
            app.manage(audio::Service::open(
                app.path().app_data_dir()?.join("device-audio.json"),
            ));
            app.state::<audio::Service>().start(app.handle());
            app.manage(display_settings::Service::open(
                app.path().app_data_dir()?.join("display-picture-mode.json"),
            ));
            let settings = app.path().app_data_dir()?.join("automatic-windows.json");
            app.manage(auto_connect::Service::open(settings));
            app.state::<auto_connect::Service>().start(app.handle());
            if let Ok(directory) = app.path().app_data_dir() {
                if legacy_settings::retire(&directory).is_err() {
                    eprintln!("旧连接配置清理失败；当前仅支持设备配对连接。");
                }
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            #[cfg(any(target_os = "linux", windows))]
            if window.label() == "main" && matches!(event, tauri::WindowEvent::Destroyed) {
                window.state::<screen_extension::Service>().shutdown();
            }
            #[cfg(windows)]
            if window.label().starts_with("receiver-")
                && matches!(event, tauri::WindowEvent::Destroyed)
            {
                receiver::remove(window.label());
            }
            #[cfg(target_os = "macos")]
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(|invoke| {
            if matches!(
                invoke.message.command(),
                "reclaim_audio"
                    | "display_extension_auto_accept_peers"
                    | "set_display_extension_auto_accept"
                    | "set_device_audio"
                    | "set_audio_mode"
                    | "app_version"
                    | "check_for_updates"
                    | "download_update"
                    | "update_download_status"
                    | "cancel_update_download"
                    | "open_downloaded_update"
                    | "open_release_page"
            ) && invoke.message.webview_ref().label() != "main"
            {
                return false;
            }
            // Only the local workbench may manage private displays.
            #[cfg(any(windows, target_os = "macos"))]
            if matches!(
                invoke.message.command(),
                "display_extension_action"
                    | "set_concurrent_isolation"
                    | "reclaim_isolated_windows"
            ) && invoke.message.webview_ref().label() != "main"
            {
                return false;
            }
            #[cfg(windows)]
            if matches!(
                invoke.message.command(),
                "display_extension_status" | "local_node_info" | "set_local_sharing"
            ) && invoke.message.webview_ref().label() != "main"
            {
                return false;
            }
            // Display windows have no application, keyboard, clipboard,
            // network management or invitation commands.
            #[cfg(windows)]
            if invoke.message.webview_ref().label().starts_with("display-") {
                let display: fn(tauri::ipc::Invoke) -> bool = tauri::generate_handler![
                    screen_extension::windows::display_next,
                    screen_extension::windows::display_notice,
                    screen_extension::windows::display_pointer
                ];
                return display(invoke);
            }
            let launcher: fn(tauri::ipc::Invoke) -> bool = tauri::generate_handler![
                updater::app_version,
                updater::check_for_updates,
                updater::download_update,
                updater::update_download_status,
                updater::cancel_update_download,
                updater::open_downloaded_update,
                updater::open_release_page,
                screen_extension::display_extension_status,
                screen_extension::display_extension_action,
                display_auto_accept::display_extension_auto_accept_peers,
                display_auto_accept::set_display_extension_auto_accept,
                audio::device_audio_status,
                audio::set_device_audio,
                audio::set_audio_mode,
                display_settings::picture_mode,
                display_settings::set_picture_mode,
                display_settings::video_color,
                display_settings::set_video_color,
                list_apps,
                list_desktop_windows,
                list_desktop_monitors,
                list_sessions,
                launch_app,
                start_desktop,
                resume_session,
                auto_connect::automatic_window_status,
                auto_connect::set_follow_same_app,
                auto_connect::set_automatic_window_rule,
                auto_connect::set_device_window_takeover,
                auto_connect::disconnect_device_windows,
                local_node_info,
                reclaim_audio,
                lan::local_lan_addresses,
                set_local_sharing,
                set_concurrent_isolation,
                reclaim_isolated_windows,
                request_local_permissions,
                refresh_local_permissions,
                reveal_local_component,
                network_action,
                receiver_open,
                receiver_next,
                receiver_send,
                receiver_disconnect
            ];
            launcher(invoke)
        })
        .build(tauri::generate_context!())
        .expect("launcher startup failed")
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                tauri::async_runtime::block_on(app.state::<updater::Service>().cancel());
                app.state::<audio::Service>().stop();
                #[cfg(any(target_os = "linux", windows))]
                app.state::<screen_extension::Service>().shutdown();
                #[cfg(any(windows, target_os = "macos"))]
                local_node::on_launcher_exit(app);
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (app, event);
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = event {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.show();
                    let _ = window.set_focus();
                }
            }
        });
}

// Keep command registration identical across platforms; receiver windows are
// created only on Windows. Other platforms retain their native hosts.
#[tauri::command]
async fn receiver_open(
    window: tauri::WebviewWindow,
    fps: Option<u8>,
) -> Result<serde_json::Value, String> {
    #[cfg(windows)]
    {
        receiver::open(window.label(), fps).await
    }
    #[cfg(not(windows))]
    {
        let _ = (window, fps);
        Err("仅支持 Windows。".into())
    }
}
#[tauri::command]
async fn receiver_next(
    window: tauri::WebviewWindow,
    epoch: u64,
) -> Result<tauri::ipc::Response, String> {
    #[cfg(windows)]
    {
        receiver::next(window.label(), epoch)
            .await
            .map(tauri::ipc::Response::new)
    }
    #[cfg(not(windows))]
    {
        let _ = (window, epoch);
        Err("仅支持 Windows。".into())
    }
}
#[tauri::command]
async fn receiver_send(
    window: tauri::WebviewWindow,
    epoch: u64,
    body: serde_json::Value,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        receiver::send(window.label(), epoch, body).await
    }
    #[cfg(not(windows))]
    {
        let _ = (window, epoch, body);
        Err("仅支持 Windows。".into())
    }
}
#[tauri::command]
async fn receiver_disconnect(
    window: tauri::WebviewWindow,
    detach: Option<bool>,
) -> Result<(), String> {
    #[cfg(windows)]
    if detach == Some(true) {
        receiver::detach(window.label()).await;
    } else {
        receiver::disconnect(window.label());
    }
    let _ = (window, detach);
    Ok(())
}
