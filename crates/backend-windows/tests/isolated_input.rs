//! Run separately from the foreground activation fixture. Both tests need
//! the same input box to start in the background.
#![cfg(windows)]
use anyhow::{ensure, Context, Result};
use paneferry_backend_windows::{CaptureRuntime, Input, PublishingDesktop, WindowSystem};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS},
    UI::WindowsAndMessaging::{
        GetCursorPos, GetForegroundWindow, GetWindow, GetWindowRect, GW_CHILD,
    },
};

#[test]
#[ignore = "run windows-input.ps1 in the background with PANEFERRY_INPUT_FIXTURE_PID and PANEFERRY_INPUT_FIXTURE_RESULT"]
fn isolated_input_preserves_foreground_and_cursor() -> Result<()> {
    let pid: u32 = std::env::var("PANEFERRY_INPUT_FIXTURE_PID")?.parse()?;
    let result_path = std::env::var("PANEFERRY_INPUT_FIXTURE_RESULT")?;
    let _runtime = CaptureRuntime::new()?;
    let mut desktop = PublishingDesktop::new()?;
    let target = desktop
        .windows()?
        .into_iter()
        .find(|w| w.pid == pid && w.name == "PaneFerry input verification")
        .context("dedicated fixture missing")?;
    desktop.attach(&target, 30)?;
    let window = HWND(target.handle as *mut _);
    let mut before = POINT::default();
    let mut child = RECT::default();
    let mut frame = RECT::default();
    let foreground = unsafe {
        GetCursorPos(&mut before)?;
        GetWindowRect(GetWindow(window, GW_CHILD)?, &mut child)?;
        DwmGetWindowAttribute(
            window,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut frame as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        )?;
        GetForegroundWindow()
    };
    ensure!(foreground != window, "fixture must be in background");
    desktop.isolated_input(&target, Input::Focus, false)?;
    for pressed in [true, false] {
        desktop.isolated_input(
            &target,
            Input::Pointer {
                x: (child.left + child.right) / 2 - frame.left,
                y: (child.top + child.bottom) / 2 - frame.top,
                button: 1,
                pressed,
            },
            false,
        )?;
    }
    let text = format!(
        "隔离输入{}",
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis()
    );
    desktop.isolated_input(&target, Input::Text(text.clone()), false)?;
    let deadline = Instant::now() + Duration::from_secs(3);
    while !std::fs::read_to_string(&result_path)
        .unwrap_or_default()
        .contains(&text)
    {
        ensure!(
            Instant::now() < deadline,
            "background text was not delivered"
        );
        std::thread::sleep(Duration::from_millis(30));
    }
    let mut after = POINT::default();
    unsafe {
        GetCursorPos(&mut after)?;
        ensure!(
            GetForegroundWindow() == foreground && after == before,
            "background input disturbed local user"
        );
    }
    desktop.detach();
    Ok(())
}

#[test]
#[ignore = "requires a minimized PANEFERRY_RESIZE_FIXTURE_PID window and a spare virtual display"]
fn minimized_restore_and_return_keep_foreground_and_normal_bounds() -> Result<()> {
    use paneferry_backend_windows::{extension::select, MoveMode};

    let pid: u32 = std::env::var("PANEFERRY_RESIZE_FIXTURE_PID")?.parse()?;
    let _runtime = CaptureRuntime::new()?;
    let mut desktop = PublishingDesktop::new()?;
    let target = desktop
        .windows()?
        .into_iter()
        .find(|w| w.pid == pid && w.auto_connectable)
        .context("missing fixture")?;
    let before = desktop.placement(&target)?;
    ensure!(before.minimized, "minimize the fixture first");
    let outputs = desktop.outputs()?;
    let home = outputs
        .iter()
        .find(|d| d.bounds == before.monitor)
        .context("missing home")?;
    let vdd =
        select(&outputs, |d| d.bounds != before.monitor).context("missing virtual display")?;
    let foreground = unsafe { GetForegroundWindow() };
    let result = (|| -> Result<()> {
        desktop.move_to(
            &target,
            vdd,
            before.outer.bounded(vdd.work),
            MoveMode::RestoreNoActivate,
        )?;
        let live = desktop.placement(&target)?;
        ensure!(
            !live.minimized && live.monitor == vdd.bounds,
            "wrong restore monitor"
        );
        ensure!(
            unsafe { GetForegroundWindow() } == foreground,
            "restore stole foreground"
        );
        Ok(())
    })();
    let goal = before.outer.bounded(home.work);
    desktop.move_to(
        &target,
        home,
        goal,
        MoveMode::MinimizeNoActivate {
            restore_maximized: before.restore_maximized,
        },
    )?;
    result?;
    let after = desktop.placement(&target)?;
    ensure!(
        after.minimized && after.monitor == home.bounds && after.outer.near(goal, 12),
        "incorrect minimized placement"
    );
    ensure!(
        !before.restore_maximized || after.restore_maximized,
        "lost maximized restore flag"
    );
    ensure!(
        unsafe { GetForegroundWindow() } == foreground,
        "return stole foreground"
    );
    Ok(())
}
