//! Local monitor preference and the sole input allowed on a display stream.
use super::{send, Failure, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::AsyncWrite;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::screen_extension) struct Mode {
    pub width: u32,
    pub height: u32,
    pub scale: u8,
}

impl Mode {
    pub fn monitor(width: u32, height: u32, density: f64) -> Self {
        let scale = if density >= 1.5 { 2 } else { 1 };
        let (w, h) = (f64::from(width.max(1)), f64::from(height.max(1)));
        let (min_w, min_h) = match (scale, w < h) {
            (1, _) => (640., 360.),
            (_, true) => (720., 1280.),
            _ => (1280., 720.),
        };
        // Same ordering as the source's ExtensionMode, including portrait
        // HiDPI and the short-edge floor for extreme aspect ratios.
        let lower = (min_w / w).max(min_h / h);
        let upper = (3840. / w)
            .min(2160. / h)
            .min((8_000_000. / (w * h)).sqrt());
        let factor = lower.max(1.).min(upper);
        Self {
            width: (w * factor).max(min_w) as u32 & !1,
            height: (h * factor).max(min_h) as u32 & !1,
            scale,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pointer {
    pub epoch: u64,
    pub x: u32,
    pub y: u32,
    pub button: u8,
    pub pressed: bool,
}

impl Pointer {
    fn request(self) -> Value {
        json!({"version":1,"type":"input.pointer","window_id":1,
            "x":self.x,"y":self.y,"button":self.button,"pressed":self.pressed})
    }
}

pub(super) struct Grant {
    pub epoch: u64,
    pub width: u64,
    pub height: u64,
}

impl Grant {
    pub fn allows(&self, p: &Pointer) -> bool {
        self.epoch == p.epoch
            && p.button <= 7
            && u64::from(p.x) < self.width
            && u64::from(p.y) < self.height
    }
}

#[derive(Default)]
pub(super) struct Buttons {
    held: u8,
    last: Option<Pointer>,
}

impl Buttons {
    pub async fn forward(&mut self, out: &mut (impl AsyncWrite + Unpin), p: Pointer) -> Result<()> {
        if p.button > 7 {
            return Err(Failure::Invalid);
        }
        if p.button >= 4 && !p.pressed {
            return Ok(());
        }
        send(out, p.request()).await?;
        self.last = Some(p);
        if (1..=3).contains(&p.button) {
            if p.pressed {
                self.held |= 1 << p.button;
            } else {
                self.held &= !(1 << p.button);
            }
        }
        Ok(())
    }

    pub async fn release(&mut self, out: &mut (impl AsyncWrite + Unpin)) -> Result<()> {
        if let Some(last) = self.last.take() {
            for button in 1..=3 {
                if self.held & (1 << button) != 0 {
                    send(
                        out,
                        Pointer {
                            button,
                            pressed: false,
                            ..last
                        }
                        .request(),
                    )
                    .await?;
                }
            }
        }
        self.held = 0;
        Ok(())
    }
}
