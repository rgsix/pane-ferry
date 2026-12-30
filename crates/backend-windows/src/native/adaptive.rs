use super::*;
use crate::{extension::Output, MoveMode, Placement, Rect};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromRect, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};

fn rect(r: RECT) -> Result<Rect> {
    ensure!(r.right > r.left && r.bottom > r.top, "window_unavailable");
    Ok(r.into())
}

pub(super) fn placement(target: &Target) -> Result<Placement> {
    ensure!(target.monitor.is_none(), "input_unsupported");
    validate(target)?;
    let window = hwnd(target);
    unsafe {
        // Never use GetWindowRect or DWM's iconic bounds to select a monitor.
        let normal = if IsIconic(window).as_bool() {
            Some(window_placement(window)?)
        } else {
            None
        };
        let monitor = if let Some(wp) = &normal {
            MonitorFromRect(&wp.rcNormalPosition, MONITOR_DEFAULTTONEAREST)
        } else {
            MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST)
        };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        ensure!(
            GetMonitorInfoW(monitor, &mut info).as_bool(),
            "window_unavailable"
        );
        let monitor = rect(info.rcMonitor)?;
        let work = rect(info.rcWork)?;
        let (outer, border, fullscreen) = if let Some(wp) = &normal {
            (
                rect(wp.rcNormalPosition)?.workspace_to_screen(monitor, work),
                (0, 0),
                false,
            )
        } else {
            let mut outer = RECT::default();
            GetWindowRect(window, &mut outer)?;
            ensure!(!IsIconic(window).as_bool(), "window_unavailable");
            let style = GetWindowLongW(window, GWL_STYLE) as u32;
            let covers = outer.left <= info.rcMonitor.left
                && outer.top <= info.rcMonitor.top
                && outer.right >= info.rcMonitor.right
                && outer.bottom >= info.rcMonitor.bottom;
            let fullscreen = IsZoomed(window).as_bool()
                || (covers && style & (WS_CAPTION.0 | WS_THICKFRAME.0) == 0);
            let outer = rect(outer)?;
            let visible = rect(bounds(target)?)?;
            let border = (
                outer.width.saturating_sub(visible.width),
                outer.height.saturating_sub(visible.height),
            );
            (outer, border, fullscreen)
        };
        let dpi = GetDpiForWindow(window);
        Ok(Placement {
            outer,
            work,
            monitor,
            scale: if dpi == 0 { 1. } else { f64::from(dpi) / 96. },
            border,
            fullscreen,
            minimized: normal.is_some(),
            restore_maximized: normal.is_some_and(|wp| wp.flags.contains(WPF_RESTORETOMAXIMIZED)),
        })
    }
}

pub(super) fn place(target: &Target, rect: Rect) -> Result<()> {
    let live = placement(target)?;
    ensure!(!live.minimized, "window_unavailable");
    ensure!(!live.fullscreen, "unsupported_fullscreen");
    apply(target, rect.bounded(live.work))
}

pub(super) fn move_to(target: &Target, output: &Output, rect: Rect, mode: MoveMode) -> Result<()> {
    let current = extension_display::outputs()?
        .into_iter()
        .find(|d| d.same_device(output) && d.bounds == output.bounds && d.primary == output.primary)
        .context("window_unavailable")?;
    let live = placement(target)?;
    let wanted = rect.bounded(current.work);
    ensure!(
        wanted.width > 0 && wanted.height > 0,
        "window_resize_failed"
    );
    let window = hwnd(target);
    match mode {
        MoveMode::MoveOnly => {
            ensure!(!live.minimized, "window_unavailable");
            ensure!(!live.fullscreen, "unsupported_fullscreen");
            apply(target, wanted)
        }
        MoveMode::RestoreNoActivate => {
            extension_display::check(&current)?;
            ensure!(
                live.minimized
                    && unsafe { application_owner(window) == Some(window) }
                    && !scene::claimed_as_secondary(window),
                "window_unavailable"
            );
            // One transition: never show the window on the physical desktop.
            set_normal_position(target, &current, wanted, SW_SHOWNOACTIVATE, false)?;
            wait_for_restore(target)?;
            let after = placement(target)?;
            if after.monitor != current.bounds {
                // Some WM_DPICHANGED handlers replace the proposed position.
                extension_display::check(&current)?;
                ensure!(
                    !after.minimized && !after.fullscreen,
                    "window_resize_failed"
                );
                apply(target, wanted)?;
            }
            Ok(())
        }
        MoveMode::MinimizeNoActivate { restore_maximized } => {
            if !live.minimized {
                // Hide on the VDD before rewriting the restore rectangle, so
                // even an application that repaints on move stays off home.
                unsafe {
                    let _ = ShowWindow(window, SW_SHOWMINNOACTIVE);
                }
                ensure!(
                    unsafe { IsIconic(window).as_bool() },
                    "window_resize_failed"
                );
            }
            set_normal_position(
                target,
                &current,
                wanted,
                SW_SHOWMINNOACTIVE,
                restore_maximized,
            )
        }
    }
}

fn set_normal_position(
    target: &Target,
    output: &Output,
    wanted: Rect,
    show: SHOW_WINDOW_CMD,
    restore_maximized: bool,
) -> Result<()> {
    validate(target)?;
    let window = hwnd(target);
    let mut wp = window_placement(window)?;
    ensure!(unsafe { IsIconic(window).as_bool() }, "window_unavailable");
    let normal = wanted.screen_to_workspace(output.bounds, output.work);
    wp.rcNormalPosition = RECT {
        left: normal.x,
        top: normal.y,
        right: normal
            .x
            .checked_add_unsigned(normal.width)
            .context("window_resize_failed")?,
        bottom: normal
            .y
            .checked_add_unsigned(normal.height)
            .context("window_resize_failed")?,
    };
    wp.showCmd = show.0 as u32;
    wp.flags = if restore_maximized {
        WPF_RESTORETOMAXIMIZED
    } else {
        WINDOWPLACEMENT_FLAGS(0)
    };
    unsafe {
        SetWindowPlacement(window, &wp)?;
    }
    Ok(())
}

fn apply(target: &Target, rect: Rect) -> Result<()> {
    ensure!(rect.width > 0 && rect.height > 0, "window_resize_failed");
    validate(target)?;
    unsafe {
        SetWindowPos(
            hwnd(target),
            None,
            rect.x,
            rect.y,
            rect.width.try_into()?,
            rect.height.try_into()?,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )?;
    }
    Ok(())
}
