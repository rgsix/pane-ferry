//! One producer (Opus worker) and one consumer (AAudio data callback).
//! All positions and thresholds count stereo frames, not individual samples.
use paneferry_audio::{LOW_LATENCY_SAMPLES as STEP, RATE};
use std::sync::atomic::{
    AtomicBool, AtomicI16, AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};

const CAPACITY: usize = 8192;
const SAMPLE_MASK: usize = CAPACITY * 2 - 1;
const MIN_TARGET: usize = 2 * STEP;
const MAX_TARGET: usize = 6 * STEP;
const CLEAN_INTERVAL: usize = 5 * RATE as usize;

pub(crate) struct PcmRing {
    samples: Box<[AtomicI16]>,
    read: AtomicUsize,
    write: AtomicUsize,
    paused: AtomicBool,
    flush: AtomicBool,
    flush_before: AtomicUsize,
    primed: AtomicBool,
    underruns: AtomicU64,
    target_preroll_frames: AtomicUsize,
    clean_frames: AtomicUsize,
}

impl PcmRing {
    pub(crate) fn new(paused: bool) -> Self {
        Self {
            samples: (0..CAPACITY * 2).map(|_| AtomicI16::new(0)).collect(),
            read: AtomicUsize::new(0),
            write: AtomicUsize::new(0),
            paused: AtomicBool::new(paused),
            flush: AtomicBool::new(false),
            flush_before: AtomicUsize::new(0),
            primed: AtomicBool::new(false),
            underruns: AtomicU64::new(0),
            target_preroll_frames: AtomicUsize::new(MIN_TARGET),
            clean_frames: AtomicUsize::new(0),
        }
    }

    // Producer only. Even a full ring must never overwrite frames while the
    // device is reading them. Drop the whole incoming block on a stalled device.
    pub(crate) fn push(&self, pcm: &[i16]) -> bool {
        if self.paused.load(Relaxed) || !pcm.len().is_multiple_of(2) {
            return false;
        }
        let frames = pcm.len() / 2;
        let write = self.write.load(Relaxed);
        let used = write.wrapping_sub(self.read.load(Acquire));
        if frames > CAPACITY.saturating_sub(used) {
            return false;
        }
        let start = write.wrapping_mul(2);
        for (i, &sample) in pcm.iter().enumerate() {
            self.samples[start.wrapping_add(i) & SAMPLE_MASK].store(sample, Relaxed);
        }
        self.write.store(write.wrapping_add(frames), Release);
        true
    }

    pub(crate) fn buffered(&self) -> bool {
        let write = self.write.load(Relaxed);
        let read = self.read.load(Acquire);
        write != read && (!self.flush.load(Acquire) || write != self.flush_before.load(Relaxed))
    }

    // Producer only. Record the boundary, never change read here. A rapid
    // pause/resume may happen entirely between two device callbacks.
    pub(crate) fn set_paused(&self, paused: bool) {
        self.flush_before.store(self.write.load(Relaxed), Relaxed);
        self.flush.store(true, Release);
        self.paused.store(paused, Release);
    }

    pub(crate) fn consumer_read(&self, out: &mut [i16]) {
        let mut write = self.write.load(Acquire);
        if self.paused.load(Acquire) {
            self.read.store(write, Release);
            self.primed.store(false, Relaxed);
            self.clean_frames.store(0, Relaxed);
            out.fill(0);
            return;
        }
        let mut read = self.read.load(Relaxed);
        if self.flush.load(Acquire) && self.flush.swap(false, Acquire) {
            let boundary = self.flush_before.load(Relaxed);
            write = self.write.load(Acquire);
            // A second focus change can overlap this reset. Never rewind a
            // cursor if we already consumed past the same boundary.
            if boundary.wrapping_sub(read) <= write.wrapping_sub(read) {
                read = boundary;
            }
            self.primed.store(false, Relaxed);
            self.clean_frames.store(0, Relaxed);
        }
        let mut available = write.wrapping_sub(read);
        let target = self.target_preroll_frames.load(Relaxed);
        if !self.primed.load(Relaxed) {
            if available < target {
                self.read.store(read, Release);
                out.fill(0);
                return;
            }
            self.primed.store(true, Relaxed);
        }
        // Only this consumer advances read. Trim to target + 5 ms once the
        // backlog exceeds target + 15 ms, including after a stalled callback.
        if available > target + 3 * STEP {
            available = target + STEP;
            read = write.wrapping_sub(available);
        }
        let requested = out.len() / 2;
        let frames = available.min(requested);
        let start = read.wrapping_mul(2);
        for (i, dst) in out[..frames * 2].iter_mut().enumerate() {
            *dst = self.samples[start.wrapping_add(i) & SAMPLE_MASK].load(Relaxed);
        }
        out[frames * 2..].fill(0);
        self.read.store(read.wrapping_add(frames), Release);

        if frames < requested {
            self.primed.store(false, Relaxed);
            self.underruns.fetch_add(1, Relaxed);
            self.clean_frames.store(0, Relaxed);
            self.target_preroll_frames
                .store((target + STEP).min(MAX_TARGET), Relaxed);
        } else if target > MIN_TARGET {
            let clean = self.clean_frames.load(Relaxed) + frames;
            if clean >= CLEAN_INTERVAL {
                self.target_preroll_frames.store(target - STEP, Relaxed);
            }
            self.clean_frames.store(clean % CLEAN_INTERVAL, Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stereo(start: usize, count: usize) -> Vec<i16> {
        (start..start + count)
            .flat_map(|n| [n as i16, !(n as i16)])
            .collect()
    }

    #[test]
    fn wraparound_preserves_both_channels_and_never_overwrites_a_full_ring() {
        let ring = PcmRing::new(false);
        let start = usize::MAX - 99;
        ring.read.store(start, Relaxed);
        ring.write.store(start, Relaxed);
        let block = stereo(10, 480);
        assert!(ring.push(&block));
        let mut out = [0; 960];
        ring.consumer_read(&mut out);
        assert_eq!(out.as_slice(), block);
        assert!(!ring.buffered());
        assert!(!ring.push(&[1]));
        assert!(ring.push(&stereo(0, CAPACITY)));
        assert!(!ring.push(&[7, 8]));
        ring.consumer_read(&mut out);
        assert_eq!(out.as_slice(), stereo(CAPACITY - 720, 480));
    }

    #[test]
    fn primes_at_ten_ms_and_only_counts_underruns_after_start() {
        let ring = PcmRing::new(false);
        let mut out = [7; 384];
        assert!(ring.push(&stereo(0, 240)));
        ring.consumer_read(&mut out);
        assert_eq!(out, [0; 384]);
        assert_eq!(ring.underruns.load(Relaxed), 0);
        assert!(ring.push(&stereo(240, 240)));
        ring.consumer_read(&mut out);
        assert_eq!(out.as_slice(), stereo(0, 192));
        ring.consumer_read(&mut out);
        ring.consumer_read(&mut out);
        assert_eq!(&out[..192], stereo(384, 96));
        assert_eq!(&out[192..], &[0; 192]);
        assert_eq!(ring.underruns.load(Relaxed), 1);
        assert!(!ring.primed.load(Relaxed));
        assert_eq!(ring.target_preroll_frames.load(Relaxed), 720);
        assert!(ring.push(&stereo(480, 480)));
        ring.consumer_read(&mut out);
        assert_eq!(out, [0; 384]);
        assert_eq!(ring.underruns.load(Relaxed), 1);
    }

    #[test]
    fn only_the_consumer_trims_backlog_above_the_ceiling() {
        for frames in [1200, 1201, 3000] {
            let ring = PcmRing::new(false);
            assert!(ring.push(&stereo(0, frames)));
            assert_eq!(ring.read.load(Relaxed), 0);
            let mut out = [0; 384];
            ring.consumer_read(&mut out);
            let first = if frames > 1200 { frames - 720 } else { 0 };
            assert_eq!(out.as_slice(), stereo(first, 192));
            assert_eq!(ring.read.load(Relaxed), first + 192);
        }
    }

    #[test]
    fn target_is_bounded_and_decays_one_step_per_five_clean_seconds() {
        let ring = PcmRing::new(false);
        let mut out = [0; 480];
        for target in [480, 720, 960, 1200, 1440, 1440] {
            assert_eq!(ring.target_preroll_frames.load(Relaxed), target);
            assert!(ring.push(&vec![1; target * 2]));
            for _ in 0..=target / STEP {
                ring.consumer_read(&mut out);
            }
        }
        assert_eq!(ring.underruns.load(Relaxed), 6);
        assert!(ring.push(&[1; MAX_TARGET * 2]));
        for target in [1440, 1200, 960, 720, 480] {
            for _ in 0..CLEAN_INTERVAL / STEP {
                assert_eq!(ring.target_preroll_frames.load(Relaxed), target);
                ring.consumer_read(&mut out);
                assert_eq!(out, [1; 480]);
                assert!(ring.push(&[1; 480]));
            }
        }
        assert_eq!(ring.target_preroll_frames.load(Relaxed), MIN_TARGET);
        assert_eq!(ring.underruns.load(Relaxed), 6);
    }

    #[test]
    fn pause_flushes_even_if_the_device_never_observed_the_pause() {
        for callback_during_pause in [true, false] {
            let ring = PcmRing::new(false);
            let mut out = [0; 480];
            assert!(ring.push(&[1; 960]));
            ring.consumer_read(&mut out);
            assert!(ring.primed.load(Relaxed));
            ring.set_paused(true);
            assert!(!ring.push(&[2; 960]));
            assert!(!ring.buffered());
            if callback_during_pause {
                ring.consumer_read(&mut out);
                assert_eq!(out, [0; 480]);
                assert!(!ring.primed.load(Relaxed));
            }
            ring.set_paused(false);
            assert!(ring.push(&[3; 480]));
            ring.consumer_read(&mut out);
            assert_eq!(out, [0; 480]);
            assert!(ring.push(&[4; 480]));
            ring.consumer_read(&mut out);
            assert_eq!(out, [3; 480]);
            assert_eq!(ring.underruns.load(Relaxed), 0);
        }
    }

    #[test]
    fn threaded_producer_consumer_stress_preserves_frame_order() {
        use std::{
            thread,
            time::{Duration, Instant},
        };
        let ring = PcmRing::new(false);
        let deadline = Instant::now() + Duration::from_secs(10);
        const TOTAL: usize = 480_000;
        // Stay below the trim threshold so every stereo pair can be checked.
        thread::scope(|scope| {
            scope.spawn(|| {
                for start in (0..TOTAL).step_by(240) {
                    while start - ring.read.load(Acquire) > 960 {
                        assert!(Instant::now() < deadline);
                        thread::yield_now();
                    }
                    assert!(ring.push(&stereo(start, 240)));
                }
            });
            let mut out = [0; 384];
            for start in (0..TOTAL).step_by(192) {
                while ring.write.load(Acquire) < (start + 192).max(480) {
                    assert!(Instant::now() < deadline);
                    thread::yield_now();
                }
                ring.consumer_read(&mut out);
                assert_eq!(out.as_slice(), stereo(start, 192));
            }
        });
        assert!(!ring.buffered());
        assert_eq!(ring.underruns.load(Relaxed), 0);
    }
}
