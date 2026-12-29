use super::{
    slot::Slot,
    stream::{Mode, Pointer, Receiver},
    Service,
};
use serde::Deserialize;
use std::{path::PathBuf, sync::MutexGuard};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};

impl Service {
    pub(crate) fn shutdown(&self) {
        if let Ok(slot) = self.slot() {
            slot.shutdown();
        }
    }

    pub(super) fn slot(&self) -> Result<MutexGuard<'_, Slot>, String> {
        self.windows.lock().map_err(|_| "副屏状态读取失败。".into())
    }

    pub(super) fn receiving(&self, peer: &str) -> Result<Option<(String, &'static str)>, String> {
        self.slot()?.status(peer)
    }

    pub(super) fn detach(&self, peer: &str, offer: &str) -> Result<(), String> {
        self.slot()?.detach(peer, offer)
    }

    pub(super) fn accept(
        &self,
        app: &AppHandle,
        peer: &str,
        offer: &str,
        route: PathBuf,
    ) -> Result<(), String> {
        let Some((display, mut driver)) = self.slot()?.reserve(peer, offer, route)? else {
            return Ok(());
        };
        let window = match create_window(app, &display) {
            Ok(w) => w,
            Err(e) => {
                self.slot()?.finish(&display.label, Default::default());
                return Err(e);
            }
        };
        if let Some(monitor) = window
            .current_monitor()
            .ok()
            .flatten()
            .or_else(|| window.primary_monitor().ok().flatten())
        {
            let size = monitor.size();
            driver.requested = Mode::monitor(size.width, size.height, monitor.scale_factor());
        }
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let stopped = driver.run().await;
            let _ = window.hide();
            let cleanup = app
                .state::<Service>()
                .slot()
                .ok()
                .and_then(|mut slot| slot.finish(&display.label, stopped));
            if let Some(cleanup) = cleanup {
                // Give the first request a chance even if this is the last
                // window. Further retries must not keep the application alive.
                let _ = tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    tauri::async_runtime::spawn(cleanup),
                )
                .await;
            }
            let _ = window.destroy();
        });
        Ok(())
    }
}

fn create_window(
    app: &AppHandle,
    display: &std::sync::Arc<Receiver>,
) -> Result<WebviewWindow, String> {
    let window =
        WebviewWindowBuilder::new(app, &display.label, WebviewUrl::App("display.html".into()))
            .title("屏幕扩展 · 窗渡 PaneFerry")
            .background_color(tauri::window::Color(0, 0, 0, 255))
            .decorations(false)
            .fullscreen(true)
            .visible(false)
            .focused(false)
            .build()
            .map_err(|_| "无法创建副屏窗口。")?;
    // Mark the hidden HWND before showing it, just like remote app windows.
    if !crate::receiver::mark_received(&window) {
        let _ = window.destroy();
        return Err("无法标记副屏窗口。".into());
    }
    let session = display.clone();
    window.on_window_event(move |event| match event {
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            session.close(false);
        }
        WindowEvent::Destroyed => session.close(false),
        _ => (),
    });
    // WebView2 creation may have overlapped shutdown. Serialize the final
    // check, show and focus with the workbench's Destroyed event.
    let visible = window.clone();
    let session = display.clone();
    if window
        .run_on_main_thread(move || {
            if session.closing() {
                return;
            }
            if visible.show().is_err() {
                session.close(true);
                return;
            }
            let _ = visible.set_focus();
        })
        .is_err()
    {
        let _ = window.destroy();
        return Err("无法显示副屏窗口。".into());
    }
    Ok(window)
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Notice {
    Painted { ticket: u64 },
    Failed,
    Exit,
}

#[tauri::command]
pub(crate) async fn display_next(
    window: WebviewWindow,
    service: tauri::State<'_, Service>,
) -> Result<tauri::ipc::Response, String> {
    let display = service.slot()?.window(window.label())?;
    Ok(tauri::ipc::Response::new(display.next().await))
}

#[tauri::command]
pub(crate) fn display_notice(
    window: WebviewWindow,
    service: tauri::State<'_, Service>,
    notice: Notice,
) -> Result<(), String> {
    let display = service.slot()?.window(window.label())?;
    match notice {
        Notice::Painted { ticket } => display.painted(ticket),
        Notice::Failed => display.close(true),
        Notice::Exit => display.close(false),
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn display_pointer(
    window: WebviewWindow,
    service: tauri::State<'_, Service>,
    pointer: Pointer,
) -> Result<(), String> {
    let display = service.slot()?.window(window.label())?;
    display.pointer(pointer).await
}
