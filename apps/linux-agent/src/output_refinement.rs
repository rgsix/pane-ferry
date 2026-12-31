//! Finite repair after motion; never a periodic still-frame publisher.
use std::time::{Duration, Instant};

const QUIET: Duration = Duration::from_millis(300);
const COOLDOWN: Duration = Duration::from_secs(2);
const LIFETIME: Duration = Duration::from_secs(5);
const FRAMES: u8 = 16;

struct Plan {
    next: Instant,
    expires: Instant,
    spacing: Duration,
    remaining: u8,
}
#[derive(Default)]
pub(super) struct Refinement {
    changed: Option<Instant>,
    burst: u8,
    refreshed: Option<Instant>,
    plan: Option<Plan>,
}
impl Refinement {
    pub fn changed(&mut self, now: Instant, degraded: bool, fps: u8) {
        self.burst = if self
            .changed
            .is_some_and(|last| now.saturating_duration_since(last) < QUIET)
        {
            self.burst.saturating_add(1)
        } else {
            1
        };
        self.changed = Some(now);
        let previous = self.plan.take();
        if self.burst < 3 {
            if let Some(mut plan) = previous {
                // A cursor blink updates the retained snapshot, but must not
                // cancel or endlessly re-arm a repair already in progress.
                let delay = if plan.remaining == FRAMES {
                    QUIET.max(plan.spacing)
                } else {
                    plan.spacing
                };
                plan.next = plan.next.max(now + delay);
                self.plan = Some(plan);
                return;
            }
        }
        // Isolated cursor blinks must not repeatedly repaint the whole window.
        if self.burst < 3 && !degraded {
            return;
        }
        let spacing = Duration::from_millis(120)
            .max(Duration::from_micros(1_000_000 / u64::from(fps.max(1))));
        self.plan = Some(Plan {
            next: (now + QUIET.max(spacing))
                .max(self.refreshed.map_or(now, |last| last + COOLDOWN)),
            expires: now + LIFETIME,
            spacing,
            remaining: FRAMES,
        });
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.plan.as_ref().map(|p| p.next)
    }
    pub fn take(&mut self, now: Instant) -> bool {
        let Some(plan) = self.plan.as_mut() else {
            return false;
        };
        if now >= plan.expires {
            self.plan = None;
            return false;
        }
        if now < plan.next {
            return false;
        }
        if plan.remaining == FRAMES {
            self.refreshed = Some(now);
        }
        plan.remaining -= 1;
        plan.next = now + plan.spacing;
        if plan.remaining == 0 {
            self.plan = None;
        }
        true
    }
    pub fn defer(&mut self, now: Instant) {
        if let Some(plan) = &mut self.plan {
            if now >= plan.expires {
                self.plan = None;
            } else {
                plan.next = now + Duration::from_millis(100);
            }
        }
    }
    pub fn cancel(&mut self) {
        self.plan = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_single_degraded_still_repairs_after_quiet_and_feedback() {
        let start = Instant::now();
        let mut qos = crate::video_qos::VideoQos::new(start);
        qos.configure(60, true, start);
        qos.sent(start);
        let resumed = start + Duration::from_secs(1);
        qos.interval(resumed);
        assert_eq!(qos.bitrate_percent(), 50);
        let mut repair = Refinement::default();
        repair.changed(resumed, qos.bitrate_percent() < 100, qos.cap());
        let frame = qos.sent(resumed).unwrap();
        let due = resumed + Duration::from_millis(300);
        assert_eq!(repair.deadline(), Some(due));
        assert!(!qos.can_refine(due));
        repair.defer(due);
        qos.acknowledge(frame, due + Duration::from_millis(10));
        let retry = due + Duration::from_millis(100);
        assert!(qos.can_refine(retry) && repair.take(retry));
        let permit = qos.reserve_encode().unwrap();
        assert!(!qos.can_refine(retry));
        drop(permit);
        assert_eq!(repair.deadline(), Some(retry + Duration::from_millis(120)));
    }

    #[test]
    fn motion_repairs_once_but_cursor_blinks_stay_idle() {
        let start = Instant::now();
        let mut state = Refinement::default();
        for i in 0..10 {
            state.changed(start + Duration::from_millis(i * 500), false, 60);
            assert!(state.deadline().is_none());
        }
        for i in 0..3 {
            state.changed(
                start + Duration::from_secs(6) + Duration::from_millis(i * 20),
                false,
                60,
            );
        }
        let first = state.deadline().unwrap();
        assert!(!state.take(first - Duration::from_nanos(1)));
        for _ in 0..FRAMES {
            assert!(state.take(state.deadline().unwrap()));
        }
        assert!(state.deadline().is_none());
        assert!(!state.take(first + Duration::from_secs(10)));
    }
    #[test]
    fn newer_pixels_defer_repair_and_unacknowledged_clients_expire() {
        let start = Instant::now();
        let mut state = Refinement::default();
        state.changed(start, true, 30);
        let original = state.deadline().unwrap();
        state.changed(start + Duration::from_millis(100), true, 30);
        assert!(!state.take(original));
        assert!(state.take(state.deadline().unwrap()));
        for ms in [450, 470, 490] {
            state.changed(start + Duration::from_millis(ms), true, 30);
        }
        assert!(state.deadline().unwrap() >= start + Duration::from_millis(2400));
        state.defer(start + Duration::from_secs(6));
        assert!(state.deadline().is_none());
    }
    #[test]
    fn cursor_updates_keep_latest_pixels_but_do_not_restart_the_finite_budget() {
        let start = Instant::now();
        let mut state = Refinement::default();
        for ms in [0, 20, 40] {
            state.changed(start + Duration::from_millis(ms), false, 60);
        }
        let first = state.deadline().unwrap();
        assert!(state.take(first));
        state.changed(first + Duration::from_millis(500), false, 60);
        assert_eq!(state.deadline(), Some(first + Duration::from_millis(620)));
        for _ in 1..FRAMES {
            assert!(state.take(state.deadline().unwrap()));
        }
        assert!(state.deadline().is_none());
    }
    #[test]
    fn respects_even_a_one_fps_cap() {
        let start = Instant::now();
        let mut state = Refinement::default();
        state.changed(start, true, 1);
        assert_eq!(state.deadline(), Some(start + Duration::from_secs(1)));
        state.take(state.deadline().unwrap());
        assert_eq!(state.deadline(), Some(start + Duration::from_secs(2)));
        state.cancel();
        assert!(state.deadline().is_none());
    }
}
