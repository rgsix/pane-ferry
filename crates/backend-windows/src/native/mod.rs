mod adaptive;
mod applications;
mod blend;
mod capture;
mod composition;
mod extension_display;
mod gpu;
mod icons;
mod isolation;
mod monitor;
mod parsec_vdd;
mod scene;
mod video;
mod worker;
use crate::{Geometry, Input, Target, VideoFrame, WindowSystem};
use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashSet, VecDeque},
    marker::PhantomData,
    mem::size_of,
    rc::Rc,
};
use windows::{
    core::{BOOL, PWSTR},
    Win32::{
        Foundation::*,
        Graphics::Dwm::*,
        Media::MediaFoundation::*,
        System::{
            RemoteDesktop::ProcessIdToSessionId, StationsAndDesktops::*, Threading::*, WinRT::*,
        },
        UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
};
pub use worker::PublishingDesktop;

// Scoped to active sharing. Pair every successful request with timeEndPeriod;
// discovery-only connections and disconnected clients do not change timer precision.
struct VideoTimer;
impl VideoTimer {
    fn new() -> Result<Self> {
        ensure!(
            unsafe { windows::Win32::Media::timeBeginPeriod(1) } == 0,
            "video timer unavailable"
        );
        Ok(Self)
    }
}
impl Drop for VideoTimer {
    fn drop(&mut self) {
        unsafe {
            windows::Win32::Media::timeEndPeriod(1);
        }
    }
}

pub struct Desktop {
    scene: Option<scene::Scene>,
    input_scene: Option<scene::InputScene>,
    timer: Option<VideoTimer>,
    encoder: Option<video::Encoder>,
    nv12: Vec<u8>,
    hardware_failed: bool,
    quality: u32,
    color: crate::color::ColorMode,
    pending: VecDeque<VideoFrame>,
    keys: HashSet<u16>,
    buttons: HashSet<u8>,
    fps: u32,
    stream: u64,
    // Dropped after all capture/encoder COM objects, on their owning thread.
    _runtime: CaptureRuntime,
}

#[cfg(test)]
mod direct_encoding_tests {
    use super::*;
    #[test]
    #[ignore = "requires windows-video.ps1 fixture and a D3D11 hardware encoder"]
    fn hardware_failure_restarts_with_software_keyframe() -> Result<()> {
        let _runtime = crate::CaptureRuntime::new()?;
        let pid: u32 = std::env::var("PANEFERRY_VIDEO_FIXTURE_PID")?.parse()?;
        let mut desktop = Desktop::new()?;
        let target = desktop
            .windows()?
            .into_iter()
            .find(|w| w.pid == pid && w.name == "PaneFerry dynamic video verification")
            .context("video fixture missing")?;
        desktop.set_video_color(crate::color::ColorMode::FullAligned)?;
        desktop.attach(&target, 60)?;
        fn next(desktop: &mut Desktop, target: &Target) -> Result<VideoFrame> {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                if let Some(frame) = desktop.frame(target)? {
                    return Ok(frame);
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            anyhow::bail!("no video frame")
        }
        let initial = next(&mut desktop, &target)?;
        let encoder = desktop.encoder.as_mut().unwrap();
        ensure!(
            encoder.texture_input(),
            "hardware encoder required for this test"
        );
        encoder.fail_next_texture = true;
        let recovered = next(&mut desktop, &target)?;
        ensure!(
            recovered.key_frame && recovered.stream_id > initial.stream_id,
            "fallback must start a new IDR stream"
        );
        ensure!(
            recovered.width == initial.width && recovered.height == initial.height,
            "fallback must preserve source dimensions"
        );
        ensure!(
            !desktop.encoder.as_ref().unwrap().hardware && desktop.hardware_failed,
            "fallback must stay on software"
        );
        let continued = next(&mut desktop, &target)?;
        ensure!(
            continued.stream_id == recovered.stream_id,
            "fallback stream must keep running"
        );
        Ok(())
    }
}

/// Keep one on the publisher's main thread for its full service lifetime.
/// Short-lived discovery connections must not tear down the last MTA while
/// GraphicsCapture's internal threads are still completing asynchronous work.
pub struct CaptureRuntime {
    _thread_bound: PhantomData<Rc<()>>,
}
impl CaptureRuntime {
    pub fn new() -> Result<Self> {
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED)?;
            if let Err(error) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
                RoUninitialize();
                return Err(error.into());
            }
        }
        Ok(Self {
            _thread_bound: PhantomData,
        })
    }
}
impl Drop for CaptureRuntime {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            RoUninitialize();
        }
    }
}
const WINDOW_IDENTITY: windows::core::PCWSTR = windows::core::w!("PaneFerry.WindowIdentity.1");
fn hwnd(target: &Target) -> HWND {
    HWND(target.handle as *mut _)
}
fn started(pid: u32) -> Result<u64> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
        let mut start = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let result = GetProcessTimes(process, &mut start, &mut exit, &mut kernel, &mut user);
        let _ = CloseHandle(process);
        result?;
        Ok(((start.dwHighDateTime as u64) << 32) | start.dwLowDateTime as u64)
    }
}
fn desktop_ready() -> Result<()> {
    unsafe {
        let desktop = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS)?;
        let mut buffer = [0u16; 128];
        let mut needed = 0;
        let result = GetUserObjectInformationW(
            HANDLE(desktop.0),
            UOI_NAME,
            Some(buffer.as_mut_ptr().cast()),
            size_of::<[u16; 128]>() as u32,
            Some(&mut needed),
        );
        let _ = CloseDesktop(desktop);
        result?;
        let name = String::from_utf16_lossy(
            &buffer[..buffer.iter().position(|v| *v == 0).unwrap_or(buffer.len())],
        );
        ensure!(name.eq_ignore_ascii_case("default"), "desktop_locked");
        Ok(())
    }
}
fn validate(target: &Target) -> Result<()> {
    desktop_ready().map_err(|_| anyhow::anyhow!("desktop_locked"))?;
    if target.monitor.is_some() {
        monitor::bounds(target)?;
        return Ok(());
    }
    unsafe {
        ensure!(IsWindow(Some(hwnd(target))).as_bool(), "session_exited");
        ensure!(
            GetPropW(hwnd(target), WINDOW_IDENTITY).0 as usize == target.generation,
            "session_exited"
        );
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd(target), Some(&mut pid));
        ensure!(
            pid == target.pid && started(pid).ok() == Some(target.started),
            "session_exited"
        );
        ensure!(
            paneferry_platform::process_is_current_user(pid),
            "input_unavailable"
        );
        let mut session = 0;
        let mut own_session = 0;
        ProcessIdToSessionId(pid, &mut session)?;
        ProcessIdToSessionId(GetCurrentProcessId(), &mut own_session)?;
        ensure!(session == own_session, "input_unavailable");
        if target.application_key.starts_with("appx-") {
            // A shared application host can retain its HWND while changing the
            // packaged application it represents. Keep the approved identity.
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
            let key = applications::packaged_window_key(hwnd(target), process);
            let _ = CloseHandle(process);
            ensure!(
                key.as_deref() == Some(target.application_key.as_str()),
                "session_exited"
            );
        }
        Ok(())
    }
}
impl From<RECT> for crate::Rect {
    fn from(r: RECT) -> Self {
        Self {
            x: r.left,
            y: r.top,
            width: r.right.abs_diff(r.left),
            height: r.bottom.abs_diff(r.top),
        }
    }
}
fn bounds(target: &Target) -> Result<RECT> {
    if target.monitor.is_some() {
        return monitor::bounds(target);
    }
    unsafe {
        let mut rect = RECT::default();
        DwmGetWindowAttribute(
            hwnd(target),
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut rect as *mut RECT).cast(),
            size_of::<RECT>() as u32,
        )?;
        ensure!(
            rect.right > rect.left && rect.bottom > rect.top,
            "window_unavailable"
        );
        Ok(rect)
    }
}
fn title(window: HWND) -> String {
    let mut buffer = [0u16; 513];
    let length = unsafe { GetWindowTextW(window, &mut buffer) }.max(0) as usize;
    String::from_utf16_lossy(&buffer[..length])
        .chars()
        .filter(|c| !c.is_control())
        .take(256)
        .collect()
}

fn window_placement(window: HWND) -> Result<WINDOWPLACEMENT> {
    let mut placement = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    unsafe { GetWindowPlacement(window, &mut placement) }.context("window_unavailable")?;
    let r = placement.rcNormalPosition;
    ensure!(
        r.right > r.left && r.bottom > r.top && (r.left, r.top) != (-32000, -32000),
        "window_unavailable"
    );
    Ok(placement)
}

// DWM can report the taskbar icon's rectangle while a window is minimized.
// Only dimensions are needed here, so the workspace origin doesn't matter.
fn window_dimensions(target: &Target) -> Result<(u32, u32, bool)> {
    let iconic = unsafe { IsIconic(hwnd(target)).as_bool() };
    let rect = if iconic {
        window_placement(hwnd(target))?.rcNormalPosition
    } else {
        bounds(target)?
    };
    let width = rect.right.abs_diff(rect.left);
    let height = rect.bottom.abs_diff(rect.top);
    paneferry_protocol::dimensions(width, height)?;
    Ok((width, height, iconic))
}

fn window_focused(target: &Target, visible: bool) -> bool {
    visible && target.monitor.is_none() && unsafe { GetForegroundWindow() == hwnd(target) }
}

fn window_geometry(target: &Target) -> Result<Geometry> {
    validate(target)?;
    if target.monitor.is_some() {
        let (width, height) = monitor::canvas(bounds(target)?);
        return Ok(Geometry {
            content_revision: 0,
            title: target.name.clone(),
            width,
            height,
            visible: true,
            minimized: false,
            focused: false,
        });
    }
    let (width, height, iconic) = window_dimensions(target)?;
    let shown = unsafe { IsWindowVisible(hwnd(target)).as_bool() };
    let visible = shown && !iconic;
    let current = title(hwnd(target));
    Ok(Geometry {
        content_revision: 0,
        title: if current.is_empty() {
            target.name.clone()
        } else {
            current
        },
        width,
        height,
        visible,
        minimized: shown && iconic,
        focused: window_focused(target, visible),
    })
}

fn wait_for_restore(target: &Target) -> Result<()> {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_millis(300);
    loop {
        validate(target)?;
        let window = hwnd(target);
        if unsafe { IsWindowVisible(window).as_bool() && !IsIconic(window).as_bool() }
            && bounds(target).is_ok_and(|r| (r.left, r.top) != (-32000, -32000))
        {
            return Ok(());
        }
        ensure!(Instant::now() < deadline, "window_unavailable");
        std::thread::sleep(Duration::from_millis(12));
    }
}

impl Desktop {
    fn input_foreground(&self, target: &Target) -> bool {
        if target.monitor.is_some() {
            return true;
        }
        if let Some(scene) = &self.input_scene {
            return scene.foreground_for(target);
        }
        self.scene.as_ref().map_or_else(
            || unsafe { GetForegroundWindow() == hwnd(target) },
            |s| s.foreground_for(target),
        )
    }
    fn application_target(&mut self, id: &str, start: bool, isolated: bool) -> Result<Target> {
        ensure!(self.application_approved(id)?, "app_not_approved");
        if let Some(target) = self.application_window(id)? {
            return Ok(target);
        }
        if start {
            applications::launch(id, isolated)?;
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while std::time::Instant::now() < deadline {
            if let Some(target) = self.application_window(id)? {
                return Ok(target);
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        bail!("application_window_pending")
    }
    fn application_window(&mut self, id: &str) -> Result<Option<Target>> {
        let mut windows = window_catalog()?
            .into_iter()
            .map(|(target, _)| target)
            .filter(|w| w.application_key == id);
        let first = windows.next();
        ensure!(windows.next().is_none(), "application_multiple_windows");
        Ok(first)
    }
    pub fn new() -> Result<Self> {
        let runtime = CaptureRuntime::new()?;
        unsafe {
            // This worker uses physical capture pixels, including on mixed-DPI monitors.
            let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        Ok(Self {
            scene: None,
            input_scene: None,
            timer: None,
            encoder: None,
            nv12: Vec::new(),
            hardware_failed: false,
            quality: 1000,
            color: crate::color::ColorMode::Compatible,
            pending: VecDeque::new(),
            keys: HashSet::new(),
            buttons: HashSet::new(),
            fps: 30,
            stream: 0,
            _runtime: runtime,
        })
    }
    fn release(&mut self) {
        let keys: Vec<_> = self.keys.drain().collect();
        for key in keys {
            let _ = key_event(key, false);
        }
        let buttons: Vec<_> = self.buttons.drain().collect();
        for button in buttons {
            let _ = mouse_button(button, false);
        }
    }
    fn prepare_focus(&self, target: &Target) -> Result<()> {
        validate(target)?;
        if target.monitor.is_some() {
            return Ok(());
        }
        unsafe {
            // A modal dialog may have disabled its owner. Do not repeatedly
            // activate that owner or deliver input to an unseen owned surface.
            if !IsWindowEnabled(hwnd(target)).as_bool() {
                return Err(anyhow::anyhow!("input_focus_required")
                    .context("target disabled by modal window"));
            }
            if self.input_foreground(target) {
                return Ok(());
            }
            if IsIconic(hwnd(target)).as_bool() {
                let _ = ShowWindow(hwnd(target), SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd(target));
            if GetForegroundWindow() != hwnd(target) {
                // Activation across input queues is asynchronous. Wait for its
                // notification without joining another application's input queue
                // (which could hang this worker when that application hangs).
                let _ = SendMessageTimeoutW(
                    hwnd(target),
                    WM_NULL,
                    WPARAM(0),
                    LPARAM(0),
                    SMTO_ABORTIFHUNG | SMTO_BLOCK,
                    200,
                    None,
                );
            }
            if GetForegroundWindow() != hwnd(target) {
                // The remote focus/click arrived over the network, not through
                // the Windows input queue. Submit a zero-distance mouse event
                // for this active operation before requesting foreground again.
                // It changes no pointer position, presses no keys/buttons and
                // never runs for passive hover. Z-order changes alone also need
                // foreground permission and cannot solve this case.
                send(&[INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 {
                        mi: MOUSEINPUT {
                            dwFlags: MOUSEEVENTF_MOVE,
                            ..Default::default()
                        },
                    },
                }])?;
                let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
                while GetForegroundWindow() != hwnd(target) && std::time::Instant::now() < deadline
                {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    let _ = SetForegroundWindow(hwnd(target));
                }
            }
        }
        Ok(())
    }
    fn focus(&self, target: &Target) -> Result<()> {
        self.prepare_focus(target)?;
        if !self.input_foreground(target) {
            return Err(
                anyhow::anyhow!("input_focus_required").context("foreground activation denied")
            );
        }
        Ok(())
    }
    fn pointer_motion(&mut self, target: &Target, x: i32, y: i32) -> Result<()> {
        if target.monitor.is_some() {
            let r = bounds(target)?;
            ensure!(
                x >= 0 && y >= 0 && x < r.right - r.left && y < r.bottom - r.top,
                "invalid_request"
            );
            unsafe {
                SetCursorPos(r.left + x, r.top + y)?;
            }
            return Ok(());
        }
        unsafe {
            // Hover is not a focus request. Receivers send it at pointer rate;
            // ignoring a background/covered window avoids focus fights and an
            // error/beep for every mouse movement. Release any interrupted drag.
            if !self.input_foreground(target)
                || !IsWindowEnabled(hwnd(target)).as_bool()
                || !window_geometry(target)?.visible
            {
                self.release();
                return Ok(());
            }
            let rect = bounds(target)?;
            if x < 0 || y < 0 || x >= rect.right - rect.left || y >= rect.bottom - rect.top {
                return Ok(());
            }
            let point = POINT {
                x: rect.left + x,
                y: rect.top + y,
            };
            if GetAncestor(WindowFromPoint(point), GA_ROOT) != hwnd(target) {
                self.release();
                return Ok(());
            }
            SetCursorPos(point.x, point.y)?;
        }
        Ok(())
    }
}
// Minimized roots remain catalog entries. Scene composition separately
// requires each surface to be visible and non-iconic.
unsafe fn catalog_surface(window: HWND) -> bool {
    if !IsWindowVisible(window).as_bool()
        || window == GetShellWindow()
        || GetWindowLongPtrW(window, GWL_STYLE) as u32 & WS_CHILD.0 != 0
        || GetWindowLongPtrW(window, GWL_EXSTYLE) as u32 & WS_EX_NOACTIVATE.0 != 0
        || !GetPropW(window, windows::core::w!("PaneFerry.RemoteWindow.1"))
            .0
            .is_null()
    {
        return false;
    }
    let mut cloaked = 0u32;
    if DwmGetWindowAttribute(window, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), 4).is_err()
        || cloaked != 0
    {
        return false;
    }
    true
}

unsafe fn application_owner(window: HWND) -> Option<HWND> {
    let mut root = window;
    for _ in 0..16 {
        if !catalog_surface(root) {
            return None;
        }
        let owner = GetWindow(root, GW_OWNER).unwrap_or_default();
        if owner.0.is_null() {
            return (GetWindowLongPtrW(root, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 == 0
                && !title(root).is_empty())
            .then_some(root);
        }
        root = owner;
    }
    None
}

// Keep paths local to discovery. Neither the wire Target nor a capture
// snapshot needs an executable path for icon fallback.
fn window_catalog() -> Result<Vec<(Target, String)>> {
    desktop_ready().map_err(|_| anyhow::anyhow!("desktop_locked"))?;
    let mut result = Vec::new();
    unsafe {
        EnumWindows(
            Some(collect),
            LPARAM((&mut result as *mut Vec<(Target, String)>) as isize),
        )?;
    }
    Ok(result)
}

unsafe extern "system" fn collect(window: HWND, data: LPARAM) -> BOOL {
    let targets = &mut *(data.0 as *mut Vec<(Target, String)>);
    if targets.len() >= 128 {
        return BOOL(1);
    }
    let Some(owner) = application_owner(window) else {
        return BOOL(1);
    };
    // The catalog offers session entry points. Owned dialogs and surfaces
    // already included in a running scene remain in source-side composition,
    // but must not appear as redundant independent connection buttons.
    if owner != window || scene::claimed_as_secondary(window) {
        return BOOL(1);
    }
    let name = title(window);
    if name.is_empty() {
        return BOOL(1);
    }
    if let Some(target) = describe_with_path(window, name) {
        targets.push(target);
    }
    BOOL(1)
}

unsafe fn describe_window(window: HWND, name: String) -> Option<Target> {
    describe_with_path(window, name).map(|(target, _)| target)
}

unsafe fn describe_with_path(window: HWND, name: String) -> Option<(Target, String)> {
    let mut pid = 0;
    GetWindowThreadProcessId(window, Some(&mut pid));
    if pid == GetCurrentProcessId() || !paneferry_platform::process_is_current_user(pid) {
        return None;
    }
    let Ok(start) = started(pid) else {
        return None;
    };
    // Exclude this product's helpers by process image, never by window title.
    let (application_key, path) =
        if let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            let mut path = [0u16; 32768];
            let mut length = path.len() as u32;
            let result = QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                PWSTR(path.as_mut_ptr()),
                &mut length,
            );
            let packaged_key = applications::packaged_window_key(window, process);
            let _ = CloseHandle(process);
            if result.is_err() {
                return None;
            }
            let path = String::from_utf16_lossy(&path[..length as usize]);
            let filename = path.rsplit('\\').next().unwrap_or("").to_ascii_lowercase();
            if filename.starts_with("paneferry") || filename == "lan-remoteapp-launcher.exe" {
                return None;
            }
            (
                packaged_key.unwrap_or_else(|| crate::application_key(&path)),
                path,
            )
        } else {
            return None;
        };
    // Normal application windows and their activatable owned dialogs are
    // eligible for the existing controller's new-window discovery policy.
    let auto_connectable = !scene::claimed_as_secondary(window);
    // Window properties disappear on destruction, unlike a recycled HWND/PID.
    // SetProp also rejects elevated windows that this standard-user publisher cannot control.
    let mut generation = GetPropW(window, WINDOW_IDENTITY).0 as usize;
    if generation == 0 {
        generation = (uuid::Uuid::new_v4().as_u128() as usize).max(1);
        if SetPropW(window, WINDOW_IDENTITY, Some(HANDLE(generation as *mut _))).is_err() {
            return None;
        }
    }
    let id = format!(
        "win-{:x}",
        Sha256::digest(format!("{}:{pid}:{start}:{generation}", window.0 as usize).as_bytes())
    );
    let target = Target {
        monitor: None,
        id,
        handle: window.0 as usize,
        pid,
        started: start,
        generation,
        name,
        application_key,
        auto_connectable,
        icon_png: None,
    };
    validate(&target).ok()?;
    window_dimensions(&target).ok()?;
    Some((target, path))
}

impl WindowSystem for Desktop {
    fn monitors(&mut self) -> Result<Vec<crate::Monitor>> {
        Ok(monitor::list()?.into_iter().map(|v| v.0).collect())
    }
    fn monitor_target(&mut self, id: &str) -> Result<Target> {
        monitor::list()?
            .into_iter()
            .find(|v| v.0.id == id)
            .map(|v| v.1)
            .context("desktop_monitor_unavailable")
    }
    fn applications(&mut self) -> Result<Vec<crate::Application>> {
        desktop_ready()?;
        applications::list()
    }
    fn application_approved(&mut self, id: &str) -> Result<bool> {
        desktop_ready()?;
        applications::approved(id)
    }
    fn launch_application(&mut self, id: &str, start: bool) -> Result<Target> {
        self.application_target(id, start, false)
    }
    fn launch_isolated_application(&mut self, id: &str, start: bool) -> Result<Target> {
        self.application_target(id, start, true)
    }
    fn windows(&mut self) -> Result<Vec<Target>> {
        let mut entries = window_catalog()?;
        icons::populate(entries.iter_mut().map(|(target, path)| {
            (
                format!("window:{}", target.application_key),
                icons::Source::Window(target.clone(), std::mem::take(path)),
                &mut target.icon_png,
            )
        }));
        Ok(entries.into_iter().map(|(target, _)| target).collect())
    }
    fn window_metadata(&mut self) -> Result<Vec<Target>> {
        Ok(window_catalog()?
            .into_iter()
            .map(|(target, _)| target)
            .collect())
    }
    fn geometry(&mut self, target: &Target) -> Result<Geometry> {
        let _timing = crate::metrics::span("scene.geometry");
        if let Some(scene) = self.scene.as_mut().filter(|s| s.anchor.id == target.id) {
            return scene.geometry();
        }
        window_geometry(target)
    }
    fn restore_for_attach(&mut self, target: &Target) -> Result<()> {
        ensure!(target.monitor.is_none(), "input_unsupported");
        validate(target)?;
        let window = hwnd(target);
        unsafe {
            if IsIconic(window).as_bool() {
                ensure!(
                    application_owner(window) == Some(window)
                        && !scene::claimed_as_secondary(window),
                    "window_unavailable"
                );
                let _ = ShowWindow(window, SW_RESTORE);
            }
        }
        wait_for_restore(target)
    }
    fn placement(&mut self, target: &Target) -> Result<crate::Placement> {
        adaptive::placement(target)
    }
    fn place(&mut self, target: &Target, rect: crate::Rect) -> Result<()> {
        adaptive::place(target, rect)
    }
    fn attach(&mut self, target: &Target, fps: u32) -> Result<()> {
        validate(target)?;
        ensure!(
            target.monitor.is_some() || !unsafe { IsIconic(hwnd(target)).as_bool() },
            "window_unavailable"
        );
        self.detach();
        self.hardware_failed = false;
        self.quality = 1000;
        self.fps = fps.clamp(1, paneferry_protocol::MAX_VIDEO_FPS as u32);
        self.scene = Some(scene::Scene::new(target)?);
        self.scene.as_mut().unwrap().enable_gpu();
        self.timer = Some(VideoTimer::new()?);
        Ok(())
    }
    fn set_video_color(&mut self, mode: crate::color::ColorMode) -> Result<()> {
        ensure!(self.scene.is_none(), "invalid_request");
        ensure!(
            mode != crate::color::ColorMode::FullLuma,
            "color_mode_unavailable"
        );
        self.color = mode;
        Ok(())
    }
    fn set_video_fps(&mut self, fps: u32) -> Result<()> {
        let fps = fps.clamp(1, paneferry_protocol::MAX_VIDEO_FPS as u32);
        if self.fps != fps {
            eprintln!("PF_ENCODER invalidate=fps previous={} next={fps}", self.fps);
            self.fps = fps;
            if let Some(scene) = &mut self.scene {
                scene.force_frame();
            }
            self.encoder = None;
            self.pending.clear();
        }
        Ok(())
    }
    fn set_video_quality(&mut self, quality: u32) -> Result<()> {
        self.quality = quality.clamp(250, 1000);
        if let Some(encoder) = &mut self.encoder {
            encoder.set_quality(self.quality, self.fps)?;
        }
        Ok(())
    }
    fn keyframe(&mut self, target: &Target) -> Result<()> {
        validate(target)?;
        if let Some(scene) = &mut self.scene {
            scene.force_frame();
        }
        self.pending.clear();
        if let Some(encoder) = &mut self.encoder {
            let stream = self.stream.checked_add(1).context("stream exhausted")?;
            match encoder.restart(stream) {
                Ok(()) => {
                    self.stream = stream;
                    eprintln!("PF_ENCODER keyframe=in_place stream={stream}");
                    return Ok(());
                }
                Err(error) => eprintln!("PF_ENCODER keyframe=recreate reason={error:#}"),
            }
        }
        self.encoder = None;
        Ok(())
    }
    fn frame(&mut self, target: &Target) -> Result<Option<VideoFrame>> {
        let _timing = crate::metrics::span("video.total");
        validate(target)?;
        let geometry = self.geometry(target)?;
        if !geometry.visible {
            self.release();
            self.encoder = None;
            self.pending.clear();
            return Ok(None);
        }
        if let Some(frame) = self.pending.pop_front() {
            if frame.width == geometry.width
                && frame.height == geometry.height
                && frame.content_revision == geometry.content_revision
            {
                return Ok(Some(frame));
            }
            self.pending.clear();
            eprintln!("PF_VIDEO keyframe_reason=pending_geometry");
            self.keyframe(target)?;
        }
        let (w, h) = self.color.dimensions(geometry.width, geometry.height)?;
        let device = self.scene.as_ref().context("capture_failed")?.gpu_device();
        if self.encoder.as_ref().is_none_or(|e| {
            e.width != w || e.height != h || (e.texture_input() && device.is_none())
        }) {
            self.stream = self
                .stream
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("stream exhausted"))?;
            eprintln!(
                "PF_ENCODER initialize width={w} height={h} fps={} stream={}",
                self.fps, self.stream
            );
            self.encoder = Some(
                (if self.hardware_failed {
                    video::Encoder::software(w, h, self.fps, self.stream)
                } else if let Some(device) = &device {
                    video::Encoder::on_device(w, h, self.fps, self.stream, device)
                } else {
                    video::Encoder::new(w, h, self.fps, self.stream)
                })
                .with_context(|| format!("initialize H.264 encoder {w}x{h}"))?,
            );
            let encoder = self.encoder.as_mut().unwrap();
            if !encoder.hardware {
                self.hardware_failed = true;
            }
            let _ = encoder.set_quality(self.quality, self.fps);
        }
        let Some((width, height, texture)) = self
            .scene
            .as_mut()
            .context("capture_failed")?
            .encoded_input(
                self.color,
                &mut self.nv12,
                self.encoder.as_ref().unwrap().texture_input(),
            )?
        else {
            return Ok(None);
        };
        let content_revision = self.scene.as_ref().unwrap().revision;
        if width != geometry.width
            || height != geometry.height
            || content_revision != geometry.content_revision
        {
            eprintln!("PF_VIDEO keyframe_reason=capture_geometry");
            self.keyframe(target)?;
            return Ok(None);
        }
        let was_texture = texture.is_some();
        let encoder = self.encoder.as_mut().unwrap();
        let encoded = if let Some(texture) = texture {
            encoder.encode_texture(texture)
        } else if encoder.texture_input() {
            Err(anyhow::anyhow!("GPU texture input unavailable"))
        } else {
            encoder.encode(&self.nv12)
        };
        let packets = match encoded {
            Ok(packets) => packets,
            Err(error) if self.encoder.as_ref().unwrap().hardware => {
                eprintln!("PF_ENCODER fallback=software reason={error:#}");
                self.hardware_failed = true;
                self.stream = self.stream.checked_add(1).context("stream exhausted")?;
                self.pending.clear();
                self.encoder = Some(video::Encoder::software(w, h, self.fps, self.stream)?);
                let encoder = self.encoder.as_mut().unwrap();
                let _ = encoder.set_quality(self.quality, self.fps);
                if was_texture {
                    self.scene
                        .as_mut()
                        .unwrap()
                        .readback_current(self.color, &mut self.nv12)?;
                }
                encoder.encode(&self.nv12)?
            }
            Err(error) => return Err(error),
        };
        let encoder = self.encoder.as_ref().unwrap();
        for (data, key_frame) in packets {
            self.pending.push_back(VideoFrame {
                content_revision,
                data,
                key_frame,
                width,
                height,
                stream_id: encoder.stream,
            });
        }
        Ok(self.pending.pop_front())
    }
    fn input(&mut self, target: &Target, input: Input) -> Result<()> {
        let _timing = crate::metrics::span("input.execute");
        validate(target)?;
        // Releases are independent of a surface that may have just closed.
        match input {
            Input::Key {
                virtual_key,
                pressed: false,
            } => {
                if self.keys.remove(&virtual_key) {
                    key_event(virtual_key, false)?;
                }
                return Ok(());
            }
            Input::Pointer {
                button: 1..=3,
                pressed: false,
                ..
            } => {
                if let Input::Pointer { button, .. } = input {
                    if self.buttons.remove(&button) {
                        mouse_button(button, false)?;
                    }
                }
                return Ok(());
            }
            _ => {}
        }
        let snapshot = self
            .input_scene
            .clone()
            .or_else(|| self.scene.as_ref().map(|s| s.input_snapshot()));
        let routed = if let Some(scene) = snapshot.as_ref().filter(|s| s.anchor.id == target.id) {
            if matches!(input, Input::Resize { .. }) && scene.multiple() {
                return Ok(());
            }
            let passive = matches!(input, Input::Pointer { button: 0, .. });
            match scene.route(input) {
                Ok(routed) => routed,
                Err(_) if passive => {
                    self.release();
                    return Ok(());
                }
                Err(error) => return Err(error),
            }
        } else {
            (target.clone(), input)
        };
        self.input_one(&routed.0, routed.1, true)
    }
    fn detach(&mut self) {
        self.timer = None;
        self.scene = None;
        self.input_scene = None;
        self.release();
        self.encoder = None;
        self.pending.clear();
    }
}
impl Drop for Desktop {
    fn drop(&mut self) {
        self.detach();
    }
}
fn send(events: &[INPUT]) -> Result<()> {
    ensure!(
        unsafe { SendInput(events, size_of::<INPUT>() as i32) } == events.len() as u32,
        "input_unavailable"
    );
    Ok(())
}
fn key_event(key: u16, pressed: bool) -> Result<()> {
    let extended = matches!(key, 0x21..=0x28 | 0x2d | 0x2e | 0xa3 | 0xa5 | 0x5b | 0x5c);
    send(&[INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(key),
                dwFlags: if pressed {
                    KEYBD_EVENT_FLAGS(0)
                } else {
                    KEYEVENTF_KEYUP
                } | if extended {
                    KEYEVENTF_EXTENDEDKEY
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                ..Default::default()
            },
        },
    }])
}
fn mouse_button(button: u8, pressed: bool) -> Result<()> {
    let (flags, data) = match (button, pressed) {
        (1, true) => (MOUSEEVENTF_LEFTDOWN, 0),
        (1, false) => (MOUSEEVENTF_LEFTUP, 0),
        (2, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (2, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        (3, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
        (3, false) => (MOUSEEVENTF_RIGHTUP, 0),
        (4, true) => (MOUSEEVENTF_WHEEL, 120),
        (5, true) => (MOUSEEVENTF_WHEEL, (-120i32) as u32),
        (6, true) => (MOUSEEVENTF_HWHEEL, (-120i32) as u32),
        (7, true) => (MOUSEEVENTF_HWHEEL, 120),
        (4..=7, false) => return Ok(()),
        _ => bail!("invalid_request"),
    };
    send(&[INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dwFlags: flags,
                mouseData: data,
                ..Default::default()
            },
        },
    }])
}

impl Desktop {
    fn input_one(&mut self, target: &Target, input: Input, may_activate: bool) -> Result<()> {
        validate(target)?;
        if target.monitor.is_some() {
            ensure!(!matches!(input, Input::Close), "desktop_close_unavailable");
            ensure!(
                !matches!(input, Input::Resize { .. }),
                "desktop_geometry_fixed"
            );
        }
        if let Input::Pointer {
            x, y, button: 0, ..
        } = input
        {
            return self.pointer_motion(target, x, y);
        }
        if matches!(input, Input::Focus) {
            // Focusing the receiver prepares its source for a subsequent click.
            // A denied programmatic activation is not a failed user click/key.
            return if may_activate {
                self.prepare_focus(target)
            } else {
                Ok(())
            };
        }
        // Key/button release must not steal focus; all new input must target this window.
        let releasing = matches!(
            input,
            Input::Key { pressed: false, .. }
                | Input::Pointer {
                    pressed: false,
                    button: 1..=3,
                    ..
                }
        );
        if !releasing && !matches!(input, Input::Resize { .. } | Input::Close) {
            ensure!(window_geometry(target)?.visible, "window_unavailable");
            if !may_activate {
                ensure!(self.input_foreground(target), "input_focus_required");
            } else if matches!(
                input,
                Input::Pointer {
                    button: 1..=3,
                    pressed: true,
                    ..
                }
            ) {
                self.prepare_focus(target)?;
            } else {
                self.focus(target)?;
            }
        }
        match input {
            Input::Focus => {}
            Input::Key {
                virtual_key,
                pressed,
            } => {
                if !pressed && !self.keys.contains(&virtual_key) {
                    return Ok(());
                }
                key_event(virtual_key, pressed)?;
                if pressed {
                    self.keys.insert(virtual_key);
                } else {
                    self.keys.remove(&virtual_key);
                }
            }
            Input::Text(text) => {
                paneferry_protocol::validate_text(&text)?;
                self.release();
                // UTF-16 code units preserve surrogate pairs for emoji and supplementary CJK.
                let units: Vec<_> = text.encode_utf16().collect();
                let mut offset = 0;
                while offset < units.len() {
                    let mut end = (offset + 64).min(units.len());
                    if end < units.len() && (0xd800..=0xdbff).contains(&units[end - 1]) {
                        end -= 1;
                    }
                    let chunk = &units[offset..end];
                    offset = end;
                    ensure!(self.input_foreground(target), "input_focus_required");
                    let mut events = Vec::new();
                    for unit in chunk {
                        for up in [false, true] {
                            events.push(INPUT {
                                r#type: INPUT_KEYBOARD,
                                Anonymous: INPUT_0 {
                                    ki: KEYBDINPUT {
                                        wVk: VIRTUAL_KEY(0),
                                        wScan: *unit,
                                        dwFlags: KEYEVENTF_UNICODE
                                            | if up {
                                                KEYEVENTF_KEYUP
                                            } else {
                                                KEYBD_EVENT_FLAGS(0)
                                            },
                                        ..Default::default()
                                    },
                                },
                            });
                        }
                    }
                    send(&events)?;
                }
            }
            Input::Pointer {
                x,
                y,
                button,
                pressed,
            } => {
                if releasing {
                    if self.buttons.remove(&button) {
                        mouse_button(button, false)?;
                    }
                    return Ok(());
                }
                let rect = bounds(target)?;
                ensure!(
                    x >= 0 && y >= 0 && x < rect.right - rect.left && y < rect.bottom - rect.top,
                    "invalid_request"
                );
                unsafe {
                    if target.monitor.is_none() {
                        ensure!(
                            IsWindowEnabled(hwnd(target)).as_bool(),
                            "input_focus_required"
                        );
                        let point = POINT {
                            x: rect.left + x,
                            y: rect.top + y,
                        };
                        // Foreground ownership may change before the other UI
                        // thread finishes raising its window. Wait for the actual
                        // hit-test result, not just a WM_NULL acknowledgement.
                        let deadline =
                            std::time::Instant::now() + std::time::Duration::from_millis(250);
                        let mut under = WindowFromPoint(point);
                        while GetAncestor(under, GA_ROOT) != hwnd(target)
                            && self.input_foreground(target)
                            && std::time::Instant::now() < deadline
                        {
                            std::thread::sleep(std::time::Duration::from_millis(10));
                            under = WindowFromPoint(point);
                        }
                        validate(target)?;
                        ensure!(bounds(target)? == rect, "window_unavailable");
                        if GetAncestor(under, GA_ROOT) != hwnd(target) {
                            let hit = GetAncestor(under, GA_ROOT);
                            return Err(anyhow::anyhow!("input_focus_required").context(format!(
                            "pointer target occluded: target={:?} foreground={:?} hit={hit:?} hit_topmost={}",
                            hwnd(target), GetForegroundWindow(),
                            GetWindowLongPtrW(hit, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0
                        )));
                        }
                    }
                    ensure!(
                        may_activate || self.input_foreground(target),
                        "input_focus_required"
                    );
                    SetCursorPos(rect.left + x, rect.top + y)?;
                }
                if button != 0 {
                    mouse_button(button, pressed)?;
                    if button <= 3 && pressed {
                        self.buttons.insert(button);
                    }
                }
            }
            Input::Resize { width, height } => {
                paneferry_protocol::dimensions(width, height)?;
                unsafe {
                    let frame = bounds(target)?;
                    let mut outer = RECT::default();
                    GetWindowRect(hwnd(target), &mut outer)?;
                    SetWindowPos(
                        hwnd(target),
                        None,
                        0,
                        0,
                        width as i32 + (outer.right - outer.left) - (frame.right - frame.left),
                        height as i32 + (outer.bottom - outer.top) - (frame.bottom - frame.top),
                        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                    )?;
                }
                self.encoder = None;
                self.pending.clear();
            }
            Input::Close => unsafe {
                PostMessageW(Some(hwnd(target)), WM_CLOSE, WPARAM(0), LPARAM(0))?;
            },
        }
        Ok(())
    }
}
