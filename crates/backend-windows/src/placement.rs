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
    pub outer: Rect,
    pub work: Rect,
    pub monitor: Rect,
    pub scale: f64,
    pub border: (u32, u32),
    pub fullscreen: bool,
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
