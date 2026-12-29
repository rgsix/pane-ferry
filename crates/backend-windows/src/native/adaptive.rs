use super::*;
use crate::{Placement, Rect};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};

fn rect(r: RECT) -> Result<Rect> {
    ensure!(r.right > r.left && r.bottom > r.top, "window_unavailable");
    Ok(Rect {
        x: r.left,
        y: r.top,
        width: r.right.abs_diff(r.left),
        height: r.bottom.abs_diff(r.top),
    })
}

pub(super) fn placement(target: &Target) -> Result<Placement> {
    ensure!(target.monitor.is_none(), "input_unsupported");
    validate(target)?;
    let window = hwnd(target);
    unsafe {
        ensure!(!IsIconic(window).as_bool(), "window_unavailable");
        let mut outer = RECT::default();
        GetWindowRect(window, &mut outer)?;
        let monitor = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        ensure!(
            GetMonitorInfoW(monitor, &mut info).as_bool(),
            "window_unavailable"
        );
        let style = GetWindowLongW(window, GWL_STYLE) as u32;
        let covers = outer.left <= info.rcMonitor.left
            && outer.top <= info.rcMonitor.top
            && outer.right >= info.rcMonitor.right
            && outer.bottom >= info.rcMonitor.bottom;
        // Do not restore a maximized window implicitly or change its z-order.
        let fullscreen =
            IsZoomed(window).as_bool() || (covers && style & (WS_CAPTION.0 | WS_THICKFRAME.0) == 0);
        let dpi = GetDpiForWindow(window);
        let outer = rect(outer)?;
        let visible = rect(bounds(target)?)?;
        Ok(Placement {
            outer,
            work: rect(info.rcWork)?,
            monitor: rect(info.rcMonitor)?,
            scale: if dpi == 0 { 1. } else { f64::from(dpi) / 96. },
            border: (
                outer.width.saturating_sub(visible.width),
                outer.height.saturating_sub(visible.height),
            ),
            fullscreen,
        })
    }
}

pub(super) fn place(target: &Target, rect: Rect) -> Result<()> {
    let live = placement(target)?;
    ensure!(!live.fullscreen, "unsupported_fullscreen");
    ensure!(rect.width > 0 && rect.height > 0, "window_resize_failed");
    let rect = rect.bounded(live.work);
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
