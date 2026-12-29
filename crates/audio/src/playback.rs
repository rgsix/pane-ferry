//! Preserve useful PCM across isolated packet gaps; never reset the playback
//! queue just because the transport discarded one late packet.
use crate::{LOW_LATENCY_SAMPLES, RATE, SAMPLES};
use anyhow::{ensure, Result};

pub struct Decoder {
    codec: opus::Decoder,
    sequence: Option<u64>,
    frame_samples: usize,
    pcm: [f32; SAMPLES * 2],
}
impl Decoder {
    pub fn new() -> Result<Self> {
        Self::with_frame_samples(SAMPLES)
    }
    pub fn with_frame_samples(frame_samples: usize) -> Result<Self> {
        ensure!(
            matches!(frame_samples, LOW_LATENCY_SAMPLES | SAMPLES),
            "unsupported Opus frame size"
        );
        Ok(Self {
            codec: opus::Decoder::new(RATE, opus::Channels::Stereo)?,
            sequence: None,
            frame_samples,
            pcm: [0.0; SAMPLES * 2],
        })
    }
    pub fn frame_samples(&self) -> usize {
        self.frame_samples
    }
    pub fn decode(
        &mut self,
        sequence: u64,
        packet: &[u8],
        conceal: bool,
        output: &mut Vec<f32>,
    ) -> Result<(u64, u64)> {
        let missing = if let Some(last) = self.sequence {
            ensure!(sequence > last, "audio sequence went backwards");
            sequence - last - 1
        } else {
            0
        };
        output.clear();
        let pcm = &mut self.pcm[..self.frame_samples * 2];
        let mut concealed = 0;
        if missing <= 3 {
            for _ in 0..missing {
                self.codec.decode_float(&[], pcm, false)?;
                // If the device already ran dry, those samples' playback time
                // has passed. Advance codec state without replaying the gap.
                if conceal {
                    output.extend_from_slice(pcm);
                    concealed += 1;
                }
            }
        } else {
            self.codec.reset_state()?;
        }
        let count = self.codec.decode_float(packet, pcm, false)?;
        ensure!(count == self.frame_samples, "invalid audio duration");
        output.extend_from_slice(pcm);
        self.sequence = Some(sequence);
        Ok((missing, concealed))
    }
}

pub struct Prebuffer {
    pub milliseconds: u32,
    stable_frames: usize,
    rate: u32,
    minimum_ms: u32,
    maximum_ms: u32,
    step_ms: u32,
    decay_frames: usize,
}
impl Prebuffer {
    pub fn new(rate: u32) -> Self {
        Self::with_limits(rate, 40, 80, 10, 10)
    }
    pub fn low_latency(rate: u32) -> Self {
        Self::with_limits(rate, 15, 50, 5, 5)
    }
    fn with_limits(
        rate: u32,
        minimum_ms: u32,
        maximum_ms: u32,
        step_ms: u32,
        seconds: usize,
    ) -> Self {
        Self {
            milliseconds: minimum_ms,
            stable_frames: 0,
            rate,
            minimum_ms,
            maximum_ms,
            step_ms,
            decay_frames: rate as usize * seconds,
        }
    }
    pub fn frames(&self, callback_frames: usize) -> usize {
        (self.rate as usize * self.milliseconds as usize / 1000).max(callback_frames)
    }
    pub fn underrun(&mut self) {
        self.milliseconds = (self.milliseconds + self.step_ms).min(self.maximum_ms);
        self.stable_frames = 0;
    }
    pub fn played(&mut self, frames: usize) {
        self.stable_frames += frames;
        if self.stable_frames >= self.decay_frames {
            self.milliseconds = self
                .milliseconds
                .saturating_sub(self.step_ms)
                .max(self.minimum_ms);
            self.stable_frames = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn negotiated_duration_applies_to_decoding_and_concealment() {
        assert_eq!(Decoder::new().unwrap().frame_samples(), SAMPLES);
        for samples in [0, 120, 241, 960] {
            assert!(Decoder::with_frame_samples(samples).is_err());
        }
        for samples in [LOW_LATENCY_SAMPLES, SAMPLES] {
            let mut decoder = Decoder::with_frame_samples(samples).unwrap();
            assert_eq!(decoder.frame_samples(), samples);
            let mut encoder = crate::encoder().unwrap();
            let mut packet = [0; crate::MAX_PACKET];
            let size = encoder
                .encode_float(&vec![0.; samples * 2], &mut packet)
                .unwrap();
            let mut output = Vec::new();
            decoder
                .decode(1, &packet[..size], true, &mut output)
                .unwrap();
            assert_eq!(output.len(), 2 * samples);
            assert_eq!(
                decoder
                    .decode(3, &packet[..size], true, &mut output)
                    .unwrap(),
                (1, 1)
            );
            assert_eq!(output.len(), 4 * samples);
            let other = if samples == SAMPLES {
                LOW_LATENCY_SAMPLES
            } else {
                SAMPLES
            };
            let mut wrong = Decoder::with_frame_samples(other).unwrap();
            assert!(wrong.decode(1, &packet[..size], true, &mut output).is_err());
        }
    }

    #[test]
    fn low_latency_prebuffer_tracks_five_second_stable_intervals() {
        let mut target = Prebuffer::low_latency(RATE);
        assert_eq!(target.frames(240), 720);
        assert_eq!(target.frames(1024), 1024);
        target.underrun();
        assert_eq!(target.milliseconds, 20);
        target.played(5 * RATE as usize - 1);
        assert_eq!(target.milliseconds, 20);
        target.played(1);
        assert_eq!(target.milliseconds, 15);
        for _ in 0..20 {
            target.underrun();
        }
        assert_eq!(target.milliseconds, 50);
        target.played(4 * RATE as usize);
        target.underrun();
        target.played(RATE as usize);
        assert_eq!(target.milliseconds, 50);
        for expected in [45, 40, 35, 30, 25, 20, 15, 15] {
            target.played(5 * RATE as usize);
            assert_eq!(target.milliseconds, expected);
        }
    }
    #[test]
    fn small_loss_is_concealed_but_long_gaps_cannot_build_latency() {
        let mut encoder = crate::encoder().unwrap();
        let mut encoded = [0; crate::MAX_PACKET];
        let mut decoder = Decoder::new().unwrap();
        let mut output = Vec::new();
        for sequence in 1..=30 {
            let pcm: Vec<f32> = (0..SAMPLES)
                .flat_map(|i| {
                    let v = (((sequence - 1) * SAMPLES as u64 + i as u64) as f32
                        * 440.0
                        * std::f32::consts::TAU
                        / RATE as f32)
                        .sin()
                        * 0.2;
                    [v; 2]
                })
                .collect();
            let size = encoder.encode_float(&pcm, &mut encoded).unwrap();
            if ![1, 3, 5, 30].contains(&sequence) {
                continue;
            }
            let (lost, concealed) = decoder
                .decode(sequence, &encoded[..size], sequence != 5, &mut output)
                .unwrap();
            if sequence == 3 {
                assert_eq!((lost, concealed, output.len()), (1, 1, SAMPLES * 4));
            }
            if sequence == 5 {
                assert_eq!((lost, concealed, output.len()), (1, 0, SAMPLES * 2));
            }
            if sequence == 30 {
                assert_eq!((lost, concealed, output.len()), (24, 0, SAMPLES * 2));
            }
            assert!(output.iter().all(|v| v.is_finite()));
        }
    }
    #[test]
    fn thirty_ms_delivery_jitter_no_longer_drains_playback() {
        fn simulate(initial_ms: u32) -> usize {
            let mut target = Prebuffer::new(RATE);
            target.milliseconds = initial_ms;
            let mut arrivals = Vec::new();
            let mut previous = 0;
            for packet in 0..200 {
                // An ordered transport holds later packets behind a delayed one.
                previous = previous.max(packet * 10 + if packet % 40 == 20 { 30 } else { 0 });
                arrivals.push(previous);
            }
            let (mut next, mut queued, mut underruns) = (0, 0usize, 0);
            let mut primed = false;
            for time in (0..1950).step_by(10) {
                while next < arrivals.len() && arrivals[next] <= time {
                    queued += SAMPLES;
                    next += 1;
                }
                if !primed && queued >= target.frames(SAMPLES) {
                    primed = true;
                }
                if primed {
                    if queued >= SAMPLES {
                        queued -= SAMPLES;
                        target.played(SAMPLES);
                    } else {
                        underruns += 1;
                        primed = false;
                        target.underrun();
                    }
                }
            }
            underruns
        }
        assert!(simulate(20) > 0);
        assert_eq!(simulate(40), 0);
    }
    #[test]
    fn jitter_target_is_bounded_and_recovers_after_stable_playback() {
        let mut jitter = Prebuffer::new(48_000);
        assert_eq!(jitter.frames(480), 1920);
        assert_eq!(jitter.frames(4096), 4096);
        for _ in 0..20 {
            jitter.underrun();
        }
        assert_eq!(jitter.milliseconds, 80);
        for _ in 0..50 {
            jitter.played(48_000);
        }
        assert_eq!(jitter.milliseconds, 40);
    }
}
