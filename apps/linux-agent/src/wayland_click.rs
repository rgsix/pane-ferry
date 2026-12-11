//! One-shot result of a click in a leased native window. No clipboard query
//! here: only the GNOME bridge's result for this particular release is valid.
use crate::backend::ClickResult;
use anyhow::Result;
use serde_json::Value;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Clicks {
    down: Option<(u32, i32, i32, Instant)>,
    pending: Option<Pending>,
}

struct Pending {
    window: u32,
    id: String,
    started: Instant,
    next: Instant,
}

impl Clicks {
    pub fn before(
        &mut self,
        window: u32,
        x: i32,
        y: i32,
        button: u8,
        pressed: bool,
        id: Option<String>,
    ) -> Option<String> {
        let (target, sx, sy, start) = self.down.take()?;
        if window != target
            || x.abs_diff(sx) > 6
            || y.abs_diff(sy) > 6
            || start.elapsed() > Duration::from_secs(2)
        {
            return None;
        }
        if button == 0 {
            self.down = Some((target, sx, sy, start));
        } else if button == 1 && !pressed {
            return id;
        }
        None
    }

    pub fn pressed(&mut self, window: u32, x: i32, y: i32) {
        self.down = Some((window, x, y, Instant::now()));
        // Collect any completed offer before the next release can replace it.
        if let Some(p) = &mut self.pending {
            p.next = Instant::now();
        }
    }

    pub fn armed(&mut self, window: u32, id: String) {
        let started = Instant::now();
        self.pending = Some(Pending {
            window,
            id,
            started,
            next: started + Duration::from_millis(20),
        });
    }

    pub fn delay(&self) -> Option<Duration> {
        self.pending
            .as_ref()
            .map(|p| p.next.saturating_duration_since(Instant::now()))
    }

    pub fn take(
        &mut self,
        now: Instant,
        fetch: impl FnOnce(u32, &str) -> Result<Value>,
    ) -> Option<ClickResult> {
        let p = self.pending.as_mut()?;
        if now < p.next {
            return None;
        }
        let mut p = self.pending.take()?;
        let elapsed = now.saturating_duration_since(p.started);
        if elapsed >= Duration::from_millis(750) {
            return None;
        }
        // Never enter the blocking copy/cut input queue. Only a confirmed
        // unchanged result can safely release a fast paste of the old board.
        let reply = fetch(p.window, &p.id).ok()?;
        if reply["pending"] == true {
            let interval = if elapsed < Duration::from_millis(100) {
                30
            } else {
                70
            };
            p.next = now + Duration::from_millis(interval);
            self.pending = Some(p);
            return None;
        }
        let text = if reply["unchanged"] == true {
            None
        } else {
            let text = reply["text"].as_str()?;
            paneferry_protocol::validate_text(text).ok()?;
            Some(text.to_owned())
        };
        Some(ClickResult {
            window_id: p.window,
            request_id: p.id,
            text,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_matching_delivered_press_can_arm_one_release() {
        let mut c = Clicks::default();
        let release = |c: &mut Clicks| c.before(4, 1, 1, 1, false, Some("click".into()));
        assert!(release(&mut c).is_none());
        c.pressed(5, 1, 1);
        assert!(release(&mut c).is_none());
        c.pressed(4, 1, 1);
        c.before(4, 100, 1, 0, false, None);
        assert!(release(&mut c).is_none());
        c.pressed(4, 2, 1);
        assert_eq!(release(&mut c).as_deref(), Some("click"));
        assert!(release(&mut c).is_none());
    }

    #[test]
    fn only_ready_fresh_bounded_results_reach_the_controller() {
        let mut c = Clicks::default();
        c.armed(7, "click".into());
        let start = c.pending.as_ref().unwrap().started;
        assert!(c.take(start, |_, _| panic!()).is_none());
        assert!(c
            .take(start + Duration::from_millis(25), |_, _| Ok(
                json!({"pending":true})
            ))
            .is_none());
        let reply = c
            .take(start + Duration::from_millis(60), |window, id| {
                assert_eq!((window, id), (7, "click"));
                Ok(json!({"text":"https://example.org"}))
            })
            .unwrap();
        assert_eq!(reply.text.as_deref(), Some("https://example.org"));
        c.armed(7, "ordinary".into());
        let unchanged = c
            .take(Instant::now() + Duration::from_millis(320), |_, _| {
                Ok(json!({"unchanged":true}))
            })
            .unwrap();
        assert!(unchanged.text.is_none());
        c.armed(7, "unknown".into());
        assert!(c
            .take(Instant::now() + Duration::from_millis(40), |_, _| Ok(
                json!({})
            ))
            .is_none());
        assert!(c.delay().is_none());
        for text in [String::new(), "x".repeat(8193), "a\0b".into()] {
            c.armed(4, "invalid".into());
            assert!(c
                .take(Instant::now() + Duration::from_millis(40), |_, _| Ok(
                    json!({"text":text})
                ))
                .is_none());
            assert!(c.delay().is_none());
        }
        c.armed(7, "late".into());
        assert!(c
            .take(Instant::now() + Duration::from_secs(1), |_, _| panic!())
            .is_none());
        assert!(c.delay().is_none());
    }
}
