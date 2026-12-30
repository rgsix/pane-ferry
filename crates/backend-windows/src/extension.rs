//! Selection is host-only. A receiver can request a mode, never an output.
use crate::{Rect, Target};
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Backend {
    Virtual,
    Extended,
}

impl Backend {
    pub fn detect(description: &str) -> Self {
        let lower = description.to_ascii_lowercase();
        if [
            "virtual display",
            "virtual monitor",
            "virtualdisplay",
            "indirect display",
            "iddsample",
            "mikethetech",
        ]
        .iter()
        .any(|s| lower.contains(s))
            || lower
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|s| matches!(s, "idd" | "vdd" | "parsec"))
        {
            Self::Virtual
        } else {
            Self::Extended
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Output {
    pub target: Target,
    /// Local adapter + device fingerprint. A recycled DISPLAYn is not a lease.
    pub identity: String,
    pub backend: Backend,
    pub primary: bool,
    pub bounds: Rect,
    pub work: Rect,
    pub dpi: u32,
}

impl Output {
    pub fn same_device(&self, other: &Self) -> bool {
        self.target.id == other.target.id && self.identity == other.identity
    }

    pub fn mode(&self) -> Mode {
        Mode {
            width: self.bounds.width,
            height: self.bounds.height,
            // RWP has no fractional scale. Keep a 1:1 mapping in that case.
            scale: if self.dpi == 192 { 2 } else { 1 },
        }
    }
}

fn overlaps(a: Rect, b: Rect) -> bool {
    a.x < b.x.saturating_add_unsigned(b.width)
        && b.x < a.x.saturating_add_unsigned(a.width)
        && a.y < b.y.saturating_add_unsigned(b.height)
        && b.y < a.y.saturating_add_unsigned(a.height)
}

/// Extension and isolation may only use independent, non-primary virtual outputs.
pub fn select(outputs: &[Output], available: impl Fn(&Output) -> bool) -> Option<&Output> {
    if outputs.iter().filter(|d| d.primary).count() != 1 {
        return None;
    }
    outputs
        .iter()
        .filter(|d| {
            d.backend == Backend::Virtual
                && !d.primary
                && d.work.width > 0
                && d.work.height > 0
                && d.target.monitor.as_deref() == Some(d.target.id.as_str())
                && !outputs
                    .iter()
                    .any(|o| o.target.id != d.target.id && overlaps(o.bounds, d.bounds))
                && available(d)
        })
        .min_by_key(|d| &d.target.id)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub scale: u32,
}

impl Mode {
    pub fn requested(width: u64, height: u64, scale: u32) -> Option<Self> {
        if width == 0 || height == 0 || !matches!(scale, 1 | 2) {
            return None;
        }
        let (w, h) = (width as f64, height as f64);
        let (min_w, min_h) = match (scale, width < height) {
            (2, true) => (720, 1280),
            (2, false) => (1280, 720),
            _ => (640, 360),
        };
        let lower = (min_w as f64 / w).max(min_h as f64 / h);
        let upper = (3840. / w)
            .min(2160. / h)
            .min((8_000_000. / (w * h)).sqrt());
        let factor = upper.min(1_f64.max(lower));
        Some(Self {
            width: ((w * factor) as u32 & !1).max(min_w),
            height: ((h * factor) as u32 & !1).max(min_h),
            scale,
        })
    }

    pub fn supported(width: u32, height: u32) -> bool {
        (640..=3840).contains(&width)
            && (360..=2160).contains(&height)
            && (width | height) & 1 == 0
            && width * height <= 8_000_000
    }

    pub fn closest(self, modes: impl IntoIterator<Item = (u32, u32)>) -> Option<(u32, u32)> {
        modes
            .into_iter()
            .filter(|&(w, h)| Self::supported(w, h))
            .min_by_key(|&(w, h)| {
                let too_small = self.scale == 2 && (w.min(h) < 720 || w.max(h) < 1280);
                (
                    too_small,
                    w.abs_diff(self.width).pow(2) + h.abs_diff(self.height).pow(2),
                )
            })
    }
}

/// Owned by the offer, independent of the capture thread/connection lifetime.
/// Even failed setup must roll back a temporary mode switch.
pub struct Display {
    pub output: Output,
    restore: Option<Box<dyn FnOnce() + Send>>,
}
impl Display {
    pub fn new(output: Output, restore: Option<Box<dyn FnOnce() + Send>>) -> Self {
        Self { output, restore }
    }
}
impl Drop for Display {
    fn drop(&mut self) {
        if let Some(restore) = self.restore.take() {
            restore();
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    pub(crate) fn output(id: &str, x: i32, primary: bool, description: &str) -> Output {
        let bounds = Rect {
            x,
            y: 0,
            width: 1920,
            height: 1080,
        };
        Output {
            identity: id.into(),
            primary,
            bounds,
            work: bounds,
            dpi: 192,
            backend: Backend::detect(description),
            target: Target {
                monitor: Some(id.into()),
                id: id.into(),
                handle: 1,
                pid: 0,
                started: 0,
                generation: 0,
                name: String::new(),
                application_key: String::new(),
                auto_connectable: false,
                icon_png: None,
            },
        }
    }
    #[test]
    fn physical_secondary_is_never_a_spare_even_when_virtual_outputs_are_busy() {
        let mut displays = vec![
            output("primary", 0, true, "Intel UHD Graphics"),
            output("spare", -1920, false, "Dell"),
        ];
        assert!(select(&displays, |_| true).is_none());
        assert_eq!(Backend::detect("NVDDM Adapter"), Backend::Extended);
        for name in [
            "IddSampleDriver",
            "Parsec VDD",
            "Parsec Virtual Display Adapter",
            "MTT VDD",
            "MikeTheTech",
            "Indirect Display Adapter",
            "Virtual Display Driver",
        ] {
            displays.push(output("virtual", 1920, false, name));
            assert_eq!(select(&displays, |_| true).unwrap().target.id, "virtual");
            assert!(select(&displays, |d| d.target.id != "virtual").is_none());
            displays.pop();
        }
    }
    #[test]
    fn virtual_primary_clones_and_ambiguous_topologies_are_unavailable() {
        let mut displays = vec![output("primary", 0, true, "Virtual Display")];
        assert!(select(&displays, |_| true).is_none());
        displays.push(output("clone", 0, false, "IDD"));
        assert!(select(&displays, |_| true).is_none());
        displays[1] = output("virtual", 1920, false, "IDD");
        displays[0].primary = false;
        assert!(select(&displays, |_| true).is_none());
        displays[0].primary = true;
        displays.push(output("duplicate", -1920, true, "Intel"));
        assert!(select(&displays, |_| true).is_none());
    }
    #[test]
    fn mode_limits_and_available_resolutions() {
        for (w, h) in [
            (1, 1),
            (1, u64::MAX),
            (u64::MAX, 1),
            (3840, 2160),
            (2561, 1601),
            (720, 1280),
        ] {
            for scale in [1, 2] {
                let mode = Mode::requested(w, h, scale).unwrap();
                assert!(Mode::supported(mode.width, mode.height));
            }
        }
        assert!(Mode::requested(0, 1, 1).is_none());
        assert!(Mode::requested(1, 1, 3).is_none());
        let mode = Mode::requested(2561, 1601, 2).unwrap();
        assert_eq!(
            mode.closest([(3840, 2160), (2561, 1601), (1920, 1080), (2560, 1440)]),
            Some((2560, 1440))
        );
        assert_eq!(mode.closest([(3840, 2160), (2561, 1601), (320, 240)]), None);
        assert_eq!(Mode::requested(100, 200, 2).unwrap().height, 1440);
        let mut d = output("d", -1920, false, "VDD");
        assert_eq!(d.mode().scale, 2);
        d.dpi = 144;
        assert_eq!(d.mode().scale, 1);
    }
}
