//! Per-controller pacing. Cumulative feedback includes transport, receiver
//! queueing and decode, even for pictures superseded before presentation.
use paneferry_protocol::{VideoActivity, DEFAULT_VIDEO_FPS};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

const MIN_FPS: u8 = 15;
const MIN_BITRATE_PERCENT: u8 = 50;
const MAX_IN_FLIGHT: usize = 3;
const HISTORY: usize = 24;
const MAX_PENDING: usize = 128;

// Both encoder workers share the same budget. Keep a slot until the writer
// records the sent ID, or return it on deduplication, failure or retirement.
pub struct EncodePermit(Arc<AtomicUsize>);
impl Drop for EncodePermit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

pub struct VideoQos {
    cap: u8,
    target: u8,
    bitrate_percent: u8,
    feedback: bool,
    next_id: u64,
    pending: VecDeque<(u64, Instant)>,
    encoding: Arc<AtomicUsize>,
    delays: VecDeque<Duration>,
    good: u8,
    bad: u8,
    last_change: Instant,
    last_feedback: Instant,
    activity: VideoActivity,
}

impl VideoQos {
    pub fn new(now: Instant) -> Self {
        Self {
            cap: DEFAULT_VIDEO_FPS,
            target: DEFAULT_VIDEO_FPS,
            bitrate_percent: 100,
            feedback: false,
            next_id: 1,
            pending: VecDeque::new(),
            encoding: Arc::default(),
            delays: VecDeque::new(),
            good: 0,
            bad: 0,
            last_change: now,
            last_feedback: now,
            activity: VideoActivity::Foreground,
        }
    }

    pub fn configure(&mut self, cap: u8, feedback: bool, now: Instant) {
        self.cap = cap;
        self.target = cap;
        self.bitrate_percent = 100;
        self.feedback = feedback;
        self.pending.clear();
        self.delays.clear();
        self.good = 0;
        self.bad = 0;
        self.last_change = now;
        self.last_feedback = now;
    }

    pub fn cap(&self) -> u8 {
        self.cap
    }
    pub fn feedback_enabled(&self) -> bool {
        self.feedback
    }
    #[cfg(test)]
    pub fn target(&self) -> u8 {
        self.target
    }
    pub fn bitrate_percent(&self) -> u8 {
        self.bitrate_percent
    }
    pub fn can_encode(&self) -> bool {
        !self.feedback || self.pending.len() + self.encoding.load(Ordering::Relaxed) < MAX_IN_FLIGHT
    }
    pub fn reserve_encode(&mut self) -> Option<EncodePermit> {
        if !self.can_encode() {
            return None;
        }
        self.encoding.fetch_add(1, Ordering::Relaxed);
        Some(EncodePermit(self.encoding.clone()))
    }
    pub fn can_refine(&self, now: Instant) -> bool {
        self.activity == VideoActivity::Foreground
            && (!self.feedback
                || (self.pending.is_empty()
                    && self.encoding.load(Ordering::Relaxed) == 0
                    && now.saturating_duration_since(self.last_feedback) < Duration::from_secs(1)))
    }
    pub fn set_activity(&mut self, activity: VideoActivity, now: Instant) {
        // A deliberately paused/slow receiver is not a congested connection.
        self.configure(self.cap, self.feedback, now);
        self.activity = activity;
    }
    pub fn suspended(&self) -> bool {
        self.activity == VideoActivity::Suspended
    }
    pub fn interval(&mut self, now: Instant) -> Duration {
        self.check_stall(now);
        match self.activity {
            VideoActivity::Suspended => Duration::MAX,
            VideoActivity::Background => {
                Duration::from_micros(1_000_000 / u64::from(self.target.min(5)))
            }
            VideoActivity::Foreground => Duration::from_micros(1_000_000 / u64::from(self.target)),
        }
    }

    pub fn sent(&mut self, now: Instant) -> Option<u64> {
        if !self.feedback {
            return None;
        }
        self.check_stall(now);
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        if self.pending.len() == MAX_PENDING {
            self.pending.pop_front();
        }
        self.pending.push_back((id, now));
        Some(id)
    }

    pub fn acknowledge(&mut self, id: u64, now: Instant) {
        if !self.feedback {
            return;
        }
        let Some(position) = self.pending.iter().position(|(sent, _)| *sent == id) else {
            return;
        };
        self.last_feedback = now;
        let full = self.pending.len() >= MAX_IN_FLIGHT;
        let delay = now.saturating_duration_since(self.pending[position].1);
        for _ in 0..=position {
            self.pending.pop_front();
        }
        self.delays.push_back(delay);
        if self.delays.len() > HISTORY {
            self.delays.pop_front();
        }
        let baseline = *self.delays.iter().min().unwrap_or(&delay);
        let excess = delay.saturating_sub(baseline);
        // A full flight is normal on a steady 30–60 Hz software stream.
        // Require consecutive increases above this connection's latency floor.
        if excess > Duration::from_millis(120) || (full && excess > Duration::from_millis(80)) {
            self.good = 0;
            self.bad = self.bad.saturating_add(1);
            if self.bad >= 2
                && now.saturating_duration_since(self.last_change) >= Duration::from_millis(500)
            {
                if self.bitrate_percent > MIN_BITRATE_PERCENT {
                    self.bitrate_percent = (u16::from(self.bitrate_percent) * 3 / 4)
                        .max(u16::from(MIN_BITRATE_PERCENT))
                        as u8;
                } else {
                    self.target = ((u16::from(self.target) * 3) / 4)
                        .max(u16::from(MIN_FPS.min(self.cap)))
                        as u8;
                }
                self.last_change = now;
                self.bad = 0;
            }
        } else if excess < Duration::from_millis(45) {
            self.bad = 0;
            self.good = self.good.saturating_add(1);
            if self.good >= 3
                && (self.bitrate_percent < 100 || self.target < self.cap)
                && now.saturating_duration_since(self.last_change) >= Duration::from_millis(300)
            {
                self.bitrate_percent = self.bitrate_percent.saturating_add(20).min(100);
                self.target = self.target.saturating_add(10).min(self.cap);
                self.last_change = now;
                self.good = 0;
            }
        } else {
            self.good = 0;
            self.bad = 0;
        }
    }

    fn check_stall(&mut self, now: Instant) {
        if !self.feedback
            || self.pending.front().is_none_or(|(_, sent)| {
                now.saturating_duration_since(*sent) < Duration::from_secs(1)
            })
            || now.saturating_duration_since(self.last_feedback) < Duration::from_secs(1)
            || now.saturating_duration_since(self.last_change) < Duration::from_secs(1)
        {
            return;
        }
        self.target = (self.target / 2).max(MIN_FPS.min(self.cap));
        self.bitrate_percent = (self.bitrate_percent / 2).max(MIN_BITRATE_PERCENT);
        self.last_change = now;
        self.good = 0;
        self.bad = 0;
        self.pending.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn three_slots_cover_workers_and_sent_frames_until_cumulative_feedback() {
        let start = Instant::now();
        let mut qos = VideoQos::new(start);
        qos.configure(60, true, start);
        let first = qos.sent(start).unwrap();
        let second = qos.sent(start).unwrap();
        let encoding = qos.reserve_encode().unwrap();
        assert!(!qos.can_encode());
        assert!(qos.reserve_encode().is_none());
        drop(encoding);
        assert!(qos.can_encode(), "dedup or retirement releases the slot");
        let third = qos.sent(start).unwrap();
        assert!(!qos.can_encode());
        qos.acknowledge(third + 1, start);
        assert!(!qos.can_encode(), "unknown credits do not open the gate");
        qos.acknowledge(second, start + Duration::from_millis(40));
        qos.acknowledge(first, start + Duration::from_millis(41));
        assert_eq!(qos.pending.len(), 1);
        assert!(qos.can_encode());
        qos.configure(60, false, start);
        let legacy: Vec<_> = (0..6).map(|_| qos.reserve_encode().unwrap()).collect();
        assert!(qos.can_encode());
        drop(legacy);
    }

    #[test]
    fn full_flight_needs_sustained_excess_delay_before_backoff() {
        let start = Instant::now();
        let mut qos = VideoQos::new(start);
        qos.configure(60, true, start);
        for (i, delay) in [45, 90, 125, 130, 60, 130, 130].into_iter().enumerate() {
            let sent = start + Duration::from_millis(i as u64 * 200);
            qos.sent(sent);
            qos.sent(sent);
            let id = qos.sent(sent).unwrap();
            qos.acknowledge(id, sent + Duration::from_millis(delay));
            assert_eq!(qos.bitrate_percent(), if i < 6 { 100 } else { 75 });
            assert_eq!(qos.target(), 60);
        }
    }

    #[test]
    fn stalled_stream_restores_sharpness_and_cadence_in_three_clean_intervals() {
        let start = Instant::now();
        let mut qos = VideoQos::new(start);
        qos.configure(60, true, start);
        for _ in 0..3 {
            qos.sent(start);
        }
        let resumed = start + Duration::from_secs(1);
        qos.interval(resumed);
        assert!(qos.can_encode());
        assert_eq!((qos.bitrate_percent(), qos.target()), (50, 30));
        for i in 1..=9 {
            let now = resumed + Duration::from_millis(i * 100);
            let id = qos.sent(now - Duration::from_millis(30)).unwrap();
            qos.acknowledge(id, now);
            let steps = (i / 3) as u8;
            assert_eq!(qos.bitrate_percent(), (50 + 20 * steps).min(100));
            assert_eq!(qos.target(), 30 + 10 * steps);
        }
    }

    #[test]
    fn idle_repair_requires_foreground_acknowledged_and_recent_progress() {
        let now = Instant::now();
        let mut state = VideoQos::new(now);
        state.configure(30, true, now);
        let id = state.sent(now).unwrap();
        assert!(!state.can_refine(now + Duration::from_millis(300)));
        state.acknowledge(id, now + Duration::from_millis(350));
        assert!(state.can_refine(now + Duration::from_millis(400)));
        assert!(!state.can_refine(now + Duration::from_secs(2)));
        state.set_activity(VideoActivity::Background, now);
        assert!(!state.can_refine(now));
        state.set_activity(VideoActivity::Suspended, now);
        assert!(!state.can_refine(now));
    }
    #[test]
    fn activity_preserves_user_cap_and_does_not_count_intentional_idle_as_congestion() {
        let start = Instant::now();
        let mut qos = VideoQos::new(start);
        qos.configure(30, true, start);
        qos.sent(start);
        qos.set_activity(VideoActivity::Background, start);
        assert_eq!(qos.interval(start), Duration::from_millis(200));
        assert_eq!(qos.cap(), 30);
        qos.set_activity(VideoActivity::Suspended, start);
        assert!(qos.suspended());
        assert_eq!(qos.interval(start + Duration::from_secs(60)), Duration::MAX);
        qos.configure(60, true, start);
        assert!(
            qos.suspended(),
            "changing the cap must not unpause a hidden receiver"
        );
        qos.set_activity(VideoActivity::Foreground, start + Duration::from_secs(60));
        assert_eq!(
            qos.interval(start + Duration::from_secs(60)),
            Duration::from_micros(16_666)
        );
    }
    #[test]
    fn congestion_backs_off_and_clean_feedback_recovers_without_exceeding_cap() {
        let start = Instant::now();
        let mut qos = VideoQos::new(start);
        qos.configure(90, true, start);
        for i in 0..2 {
            let sent = start + Duration::from_millis(600 + i * 600);
            let id = qos.sent(sent).unwrap();
            qos.acknowledge(
                id,
                sent + Duration::from_millis(if i == 0 { 20 } else { 180 }),
            );
        }
        let sent = start + Duration::from_millis(1800);
        let id = qos.sent(sent).unwrap();
        qos.acknowledge(id, sent + Duration::from_millis(180));
        assert!(qos.bitrate_percent() < 100);
        assert_eq!(qos.target(), 90, "reduce bitrate before frame rate");
        for i in 0..32 {
            let sent = start + Duration::from_millis(2500 + i * 300);
            let id = qos.sent(sent).unwrap();
            qos.acknowledge(id, sent + Duration::from_millis(20));
        }
        assert_eq!(qos.target(), 90);
        assert_eq!(qos.bitrate_percent(), 100);
        qos.configure(60, true, start + Duration::from_secs(20));
        assert_eq!(qos.target(), 60);
    }
    #[test]
    fn missing_feedback_cuts_rate_without_stalling_legacy_clients() {
        let start = Instant::now();
        let mut qos = VideoQos::new(start);
        assert_eq!(
            qos.interval(start + Duration::from_secs(2)),
            Duration::from_micros(16_666)
        );
        qos.configure(60, true, start);
        qos.sent(start);
        qos.interval(start + Duration::from_secs(2));
        assert_eq!(qos.target(), 30);
        qos.sent(start + Duration::from_secs(2));
        qos.interval(start + Duration::from_secs(4));
        assert_eq!(qos.target(), MIN_FPS);
        assert_eq!(qos.bitrate_percent(), 50);
        assert!(qos.can_encode());
    }

    #[test]
    fn first_frame_after_idle_gets_a_full_feedback_deadline() {
        let start = Instant::now();
        let mut qos = VideoQos::new(start);
        qos.configure(60, true, start);
        let first = qos.sent(start).unwrap();
        qos.acknowledge(first, start + Duration::from_millis(20));
        let resumed = start + Duration::from_secs(30);
        let id = qos.sent(resumed).unwrap();
        qos.interval(resumed + Duration::from_millis(20));
        assert_eq!(qos.target(), 60, "idle time is not presentation latency");
        qos.acknowledge(id, resumed + Duration::from_millis(30));
        assert_eq!(qos.target(), 60);
        qos.sent(resumed + Duration::from_secs(1));
        qos.interval(resumed + Duration::from_secs(2));
        assert_eq!(
            qos.target(),
            30,
            "a genuinely unacknowledged frame still backs off"
        );
    }

    #[test]
    fn rolling_pending_limit_does_not_hide_a_stalled_client() {
        let start = Instant::now();
        let mut qos = VideoQos::new(start);
        qos.configure(90, true, start);
        for index in 0..200 {
            qos.sent(start + Duration::from_millis(index * 5));
        }
        qos.interval(start + Duration::from_secs(2));
        assert_eq!(qos.target(), 45);
    }
}
