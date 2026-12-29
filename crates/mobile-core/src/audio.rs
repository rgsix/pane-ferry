//! A device subscription has its own authenticated RWP stream and playout
//! clock. Neither Opus nor a Java callback runs on a video/QUIC worker.
use crate::{wire, MobileClient};
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use paneferry_audio::{Decoder, MAX_PACKET, RATE, SAMPLES};
use paneferry_network::{framing::LocalMessage, service::Service};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use tokio::{
    sync::oneshot,
    time::{sleep, sleep_until, timeout, timeout_at, Instant},
};

const FRAME: Duration = Duration::from_millis(10);
const PREROLL: Duration = Duration::from_millis(20);
const MAX_DELAY: Duration = Duration::from_millis(80);
const QUEUE_LIMIT: usize = 6;
const IDLE: Duration = Duration::from_secs(5);
type Pcm = [u8; SAMPLES * 2 * 2];

pub trait AudioCallback: Send + Sync + 'static {
    fn on_event(&self, event: &Value);
    /// One interleaved 10 ms stereo frame, signed PCM16 little-endian.
    fn on_audio_frame(&self, pcm: &[u8]);
}

struct Worker {
    stop: oneshot::Sender<()>,
    thread: thread::JoinHandle<()>,
}

pub struct AudioSession(Mutex<Option<Worker>>);

impl AudioSession {
    pub fn close(&self) {
        let worker = self.0.lock().unwrap().take();
        if let Some(worker) = worker {
            let _ = worker.stop.send(());
            if worker.thread.thread().id() != thread::current().id() {
                let _ = worker.thread.join();
            }
        }
    }
}

impl Drop for AudioSession {
    fn drop(&mut self) {
        self.close();
    }
}

impl MobileClient {
    /// Return a cancellable handle immediately, even if the first dial stalls.
    pub fn open_audio(
        &self,
        peer: String,
        callbacks: Arc<dyn AudioCallback>,
    ) -> Result<Arc<AudioSession>> {
        crate::check_peer(&peer)?;
        let runtime = self.runtime.clone();
        let service = self.service.clone();
        let (stop, stopped) = oneshot::channel();
        let thread = thread::Builder::new()
            .name("paneferry-audio".into())
            .spawn(move || {
                runtime.0.as_ref().expect("live runtime").block_on(async {
                    let code = tokio::select! {
                        biased;
                        _ = stopped => None,
                        code = drive(&service, &peer, &*callbacks) => Some(code),
                    };
                    callbacks
                        .on_event(&json!({"type":"mobile.audio","state":"stopped","code":code}));
                });
            })
            .context("audio_unavailable")?;
        Ok(Arc::new(AudioSession(Mutex::new(Some(Worker {
            stop,
            thread,
        })))))
    }
}

async fn subscribe(service: &Arc<Service>, peer: &str) -> Result<wire::Link> {
    let link = wire::Link::hello(service, peer).await?;
    ensure!(link.caps.system_audio(), "unsupported_capability");
    let format = link
        .rpc(json!({"type":"audio.subscribe"}), "audio.format")
        .await?;
    validate_format(&format)?;
    Ok(link)
}

fn validate_format(format: &Value) -> Result<()> {
    ensure!(
        format["codec"] == "opus"
            && format["sample_rate"] == RATE
            && format["channels"] == 2
            && format["frame_samples"] == SAMPLES,
        "invalid_audio"
    );
    Ok(())
}

async fn drive(service: &Arc<Service>, peer: &str, sink: &dyn AudioCallback) -> String {
    let mut retrying = false;
    let mut delay = Duration::from_millis(300);
    loop {
        let result = match timeout(IDLE, subscribe(service, peer)).await {
            Ok(Ok(link)) => {
                let state = if retrying { "reconnected" } else { "connected" };
                sink.on_event(&json!({"type":"mobile.audio","state":state}));
                retrying = false;
                delay = Duration::from_millis(300);
                receive(link, sink).await
            }
            Ok(Err(error)) => Err(error),
            Err(_) => Err(anyhow::anyhow!("connection_failed")),
        };
        if let Err(error) = result {
            let code = error.to_string();
            if wire::terminal(&code) || code == "invalid_audio" {
                return code;
            }
        }
        if !retrying {
            sink.on_event(&json!({"type":"mobile.audio","state":"reconnecting"}));
            retrying = true;
        }
        sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(3));
    }
}

async fn receive(link: wire::Link, sink: &dyn AudioCallback) -> Result<()> {
    let mut stream = Playout::new()?;
    let mut deadline = Instant::now() + IDLE;
    loop {
        let message = tokio::select! {
            biased;
            _ = sleep_until(stream.next), if !stream.queue.is_empty() => {
                if let Some(pcm) = stream.pop(Instant::now()) {
                    sink.on_audio_frame(&pcm);
                }
                continue;
            }
            result = timeout_at(deadline, link.channel.recv()) => result??,
        };
        let LocalMessage::Json(value) = message else {
            bail!("invalid_protocol")
        };
        deadline = Instant::now() + IDLE;
        ensure!(value["version"] == 1, "invalid_protocol");
        match value["type"].as_str() {
            Some("audio.heartbeat") => continue,
            Some("error") => bail!("{}", wire::code(&value)),
            Some("audio.frame") => {
                let sequence = stream.push(&value, Instant::now())?;
                // Return credit even for late frames. Never wait for playback.
                let ack = json!({"version":1,"type":"audio.ack","sequence":sequence});
                timeout(Duration::from_millis(500), link.channel.send(&ack)).await??;
            }
            _ => bail!("invalid_protocol"),
        }
    }
}

struct Playout {
    decoder: Decoder,
    decoded: Vec<f32>,
    last: u64,
    start: Instant,
    offset: Option<i64>,
    next: Instant,
    queue: VecDeque<Pcm>,
}

impl Playout {
    fn new() -> Result<Self> {
        let start = Instant::now();
        Ok(Self {
            decoder: Decoder::new().context("invalid_audio")?,
            decoded: Vec::with_capacity(4 * SAMPLES * 2),
            last: 0,
            start,
            offset: None,
            next: start,
            queue: VecDeque::with_capacity(QUEUE_LIMIT),
        })
    }

    fn push(&mut self, frame: &Value, now: Instant) -> Result<u64> {
        let sequence = frame["sequence"]
            .as_u64()
            .filter(|s| *s > self.last)
            .context("invalid_audio")?;
        let stamp = frame["timestamp_ms"]
            .as_i64()
            .filter(|s| *s >= 0)
            .context("invalid_audio")?;
        let data = frame["data"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= MAX_PACKET * 4 / 3)
            .context("invalid_audio")?;
        let packet = STANDARD.decode(data).ok().context("invalid_audio")?;
        self.last = sequence;

        // Minimum arrival offset measures reliable-stream backlog without
        // comparing wall clocks. Allow 1 ms/s of monotonic clock drift.
        let elapsed = now.duration_since(self.start);
        let offset = elapsed.as_millis() as i64 - stamp - elapsed.as_secs() as i64;
        let baseline = self.offset.get_or_insert(offset);
        *baseline = (*baseline).min(offset);
        if offset.saturating_sub(*baseline) > MAX_DELAY.as_millis() as i64 {
            return Ok(sequence);
        }

        // Only conceal short holes while there's still useful buffered audio.
        // Once drained, advance decoder state without replaying missed time.
        let buffered = !self.queue.is_empty() && now <= self.next + FRAME;
        self.decoder
            .decode(sequence, &packet, buffered, &mut self.decoded)
            .context("invalid_audio")?;
        if self.queue.is_empty() && now >= self.next {
            self.next = now + PREROLL;
        }
        for samples in self.decoded.chunks_exact(SAMPLES * 2) {
            let mut pcm = [0; SAMPLES * 4];
            for (bytes, sample) in pcm.chunks_exact_mut(2).zip(samples) {
                bytes.copy_from_slice(&((*sample * 32768.0).round() as i16).to_le_bytes());
            }
            if self.queue.len() == QUEUE_LIMIT {
                self.queue.pop_front();
            }
            self.queue.push_back(pcm);
        }
        Ok(sequence)
    }

    fn pop(&mut self, now: Instant) -> Option<Pcm> {
        // Skip missed ticks after a scheduler stall instead of replaying a burst.
        while now >= self.next + FRAME && !self.queue.is_empty() {
            self.queue.pop_front();
            self.next += FRAME;
        }
        let pcm = self.queue.pop_front()?;
        self.next += FRAME;
        Some(pcm)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_wrong_or_missing_format_fields() {
        let valid = json!({"codec":"opus","sample_rate":48000,"channels":2,"frame_samples":480});
        validate_format(&valid).unwrap();
        for (field, wrong) in [
            ("codec", json!("Opus")),
            ("sample_rate", json!(44100)),
            ("channels", json!(1)),
            ("channels", json!("2")),
            ("frame_samples", json!(960)),
            ("frame_samples", json!(480.0)),
        ] {
            let mut bad = valid.clone();
            bad[field] = wrong;
            assert!(validate_format(&bad).is_err());
            bad.as_object_mut().unwrap().remove(field);
            assert!(validate_format(&bad).is_err());
        }
    }

    #[test]
    fn jitter_buffer_conceals_only_short_gaps_and_drops_old_pcm() -> Result<()> {
        let mut stream = Playout::new()?;
        let now = stream.start;
        let mut encoder = paneferry_audio::encoder()?;
        let mut data = [0; MAX_PACKET];
        let mut push = |stream: &mut Playout, sequence: u64, at: Instant| {
            let size = encoder
                .encode(&[sequence as i16 * 300; SAMPLES * 2], &mut data)
                .unwrap();
            let frame = json!({
                "sequence":sequence, "timestamp_ms":5000 + sequence*10,
                "data":STANDARD.encode(&data[..size]),
            });
            stream.push(&frame, at)
        };
        push(&mut stream, 1, now)?;
        assert_eq!(stream.next, now + PREROLL);
        push(&mut stream, 3, now + PREROLL)?;
        assert_eq!(stream.queue.len(), 3); // packet 2 concealed
        push(&mut stream, 12, now + PREROLL)?;
        assert_eq!(stream.queue.len(), 4); // long gap skipped
        let first = stream.queue[0];
        for sequence in 13..40 {
            push(&mut stream, sequence, now + PREROLL)?;
        }
        assert_eq!(stream.queue.len(), QUEUE_LIMIT);
        assert_ne!(stream.queue[0], first);
        assert!(stream.pop(now + Duration::from_millis(120)).is_none());
        assert!(stream.queue.is_empty());
        assert_eq!(push(&mut stream, 40, now + Duration::from_millis(150))?, 40);
        assert!(stream.queue.is_empty()); // too late, but still acknowledged
        push(&mut stream, 42, now + Duration::from_millis(150))?;
        assert!(stream.queue.is_empty());
        push(&mut stream, 45, now + Duration::from_millis(150))?;
        assert_eq!(stream.queue.len(), 1); // no concealment after an underrun
        Ok(())
    }

    #[test]
    fn malformed_frames_do_not_reach_the_decoder_as_plc() -> Result<()> {
        for data in ["", "!", "Aw==", &"A".repeat(1704)] {
            let mut stream = Playout::new()?;
            assert!(stream
                .push(
                    &json!({"sequence":1,"timestamp_ms":0,"data":data}),
                    stream.start
                )
                .is_err());
            assert!(stream.queue.is_empty());
        }
        Ok(())
    }
}
