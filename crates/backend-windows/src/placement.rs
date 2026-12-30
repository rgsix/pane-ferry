//! Physical desktop coordinates. GetWindowRect and SetWindowPos include
//! invisible resize borders, unlike the pixels published by DWM.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    // WINDOWPLACEMENT uses the monitor's workspace, retaining its virtual
    // desktop origin. A taskbar on the left/top shifts screen coordinates
    // right/down. A taskbar on the right/bottom has no effect on the origin.
    #[cfg(any(windows, test))]
    pub(crate) fn workspace_to_screen(self, monitor: Self, work: Self) -> Self {
        Self {
            x: self.x.saturating_add(work.x.saturating_sub(monitor.x)),
            y: self.y.saturating_add(work.y.saturating_sub(monitor.y)),
            ..self
        }
    }

    #[cfg(any(windows, test))]
    pub(crate) fn screen_to_workspace(self, monitor: Self, work: Self) -> Self {
        Self {
            x: self.x.saturating_sub(work.x.saturating_sub(monitor.x)),
            y: self.y.saturating_sub(work.y.saturating_sub(monitor.y)),
            ..self
        }
    }

    pub fn near(self, other: Self, tolerance: u32) -> bool {
        self.x.abs_diff(other.x) <= tolerance
            && self.y.abs_diff(other.y) <= tolerance
            && self.width.abs_diff(other.width) <= tolerance
            && self.height.abs_diff(other.height) <= tolerance
    }

    pub fn bounded(self, area: Self) -> Self {
        let width = self.width.min(area.width);
        let height = self.height.min(area.height);
        Self {
            x: self
                .x
                .clamp(area.x, area.x.saturating_add_unsigned(area.width - width)),
            y: self
                .y
                .clamp(area.y, area.y.saturating_add_unsigned(area.height - height)),
            width,
            height,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Placement {
    /// The normal (restored) screen rectangle when minimized.
    pub outer: Rect,
    pub work: Rect,
    pub monitor: Rect,
    pub scale: f64,
    pub border: (u32, u32),
    pub fullscreen: bool,
    pub minimized: bool,
    pub restore_maximized: bool,
}

/// Cross-monitor transitions must never activate the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveMode {
    MoveOnly,
    RestoreNoActivate,
    MinimizeNoActivate { restore_maximized: bool },
}

impl Placement {
    pub fn fit(self, width: u32, height: u32) -> Rect {
        // The wire and this per-monitor-aware thread both use physical pixels.
        // Only the minimum usable size (in DIPs) needs scaling.
        let minimum = |dip: f64| (dip * self.scale).round() as u32;
        Rect {
            width: width.max(minimum(320.)).saturating_add(self.border.0),
            height: height.max(minimum(240.)).saturating_add(self.border.1),
            ..self.outer
        }
        .bounded(self.work)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_offsets_are_per_monitor_and_reversible() {
        for (x, y, left, top) in [
            (0, 0, 0, 48),
            (0, 0, 60, 0),
            (-1920, -320, 52, 36),
            (2560, -1080, 0, 32),
            (-1920, 240, 0, 0),
        ] {
            let monitor = Rect {
                x,
                y,
                width: 1920,
                height: 1080,
            };
            let work = Rect {
                x: x + left,
                y: y + top,
                width: 1920 - left as u32,
                height: 1040 - top as u32,
            };
            let normal = Rect {
                x: x + 80,
                y: y + 90,
                width: 960,
                height: 620,
            };
            let screen = Rect {
                x: x + left + 80,
                y: y + top + 90,
                ..normal
            };
            assert_eq!(normal.workspace_to_screen(monitor, work), screen);
            assert_eq!(screen.screen_to_workspace(monitor, work), normal);
            assert_eq!(
                work.screen_to_workspace(monitor, work),
                Rect { x, y, ..work }
            );
        }
    }
}
