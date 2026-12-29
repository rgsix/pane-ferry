use serde_json::{json, Value};
use std::os::windows::process::CommandExt;
use std::{
    path::PathBuf,
    process::{Command, Stdio},
    sync::Mutex,
    time::Duration,
};
use tauri::Manager;

static START: Mutex<()> = Mutex::new(());
pub fn root() -> Result<PathBuf, String> {
    Ok(
        PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("无法定位本机数据目录。")?)
            .join("PaneFerry"),
    )
}
fn component(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    app.path()
        .resolve(
            "paneferry-windows.exe",
            tauri::path::BaseDirectory::Resource,
        )
        .map_err(|_| "缺少 Windows 共享组件。".into())
}
pub fn ensure(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    let _guard = START.lock().map_err(|_| "本机服务启动失败。")?;
    let socket = root()?.join("node/management.sock");
    let probe =
        || crate::local_rpc::exchange(&socket, json!({"type":"node.info","version":1}), true);
    if probe().is_ok() {
        return Ok(socket);
    }
    let mut child = Command::new(component(app)?)
        .args(["serve", "--state"])
        .arg(root()?)
        .creation_flags(0x08000000) // CREATE_NO_WINDOW; sharing starts disabled.
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "共享组件启动失败，请重新构建 Windows 应用。")?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    for _ in 0..60 {
        if probe().is_ok() {
            return Ok(socket);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("本机服务启动超时，请检查 UDP 42424 端口。".into())
}
pub fn info(app: &tauri::AppHandle) -> Result<Value, String> {
    crate::local_rpc::exchange(&ensure(app)?, json!({"type":"node.info","version":1}), true)
}
pub fn sharing(app: &tauri::AppHandle, enabled: bool) -> Result<Value, String> {
    crate::local_rpc::exchange(
        &ensure(app)?,
        json!({"type":"sharing.set","version":1,"enabled":enabled}),
        true,
    )?;
    info(app)
}
pub fn permissions(app: &tauri::AppHandle) -> Result<Value, String> {
    info(app)
}
pub fn reveal_component(app: &tauri::AppHandle) -> Result<(), String> {
    Command::new("explorer.exe")
        .arg(format!("/select,{}", component(app)?.display()))
        .spawn()
        .map_err(|_| "无法显示共享组件。")?;
    Ok(())
}

// Serialize pending source operations with exit so a late offer cannot
// outlive the workbench. Do not restart the service just to stop an offer.
static EXITING: Mutex<bool> = Mutex::new(false);
fn management(app: &tauri::AppHandle, mut body: Value) -> Result<Value, String> {
    body["version"] = json!(1);
    let result = crate::local_rpc::exchange(&ensure(app)?, body.clone(), true)?;
    crate::local_rpc::confirmed_management(&body, result)
}

pub fn screen_extension(app: &tauri::AppHandle, body: Value) -> Result<Value, String> {
    let exiting = EXITING.lock().map_err(|_| "本机屏幕扩展状态不可用。")?;
    if *exiting {
        return Err("启动器正在退出。".into());
    }
    management(app, body)
}

pub fn set_concurrent_isolation(app: &tauri::AppHandle, enabled: bool) -> Result<Value, String> {
    management(app, json!({"type":"isolation.set","enabled":enabled}))
}

pub fn reclaim_isolated_windows(app: &tauri::AppHandle) -> Result<Value, String> {
    management(app, json!({"type":"isolation.reclaim"}))
}

pub fn reclaim_audio(_: &tauri::AppHandle) -> Result<Value, String> {
    Err("Windows 本机共享暂不支持声音接管。".into())
}

pub fn on_launcher_exit(_: &tauri::AppHandle) {
    if let Ok(mut exiting) = EXITING.lock() {
        *exiting = true;
        if let Ok(directory) = root() {
            let _ = crate::local_rpc::exchange(
                &directory.join("node/management.sock"),
                json!({"version":1,"type":"display.extension.shutdown"}),
                true,
            );
        }
    }
}
