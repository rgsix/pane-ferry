//! A device subscription has its own authenticated RWP stream and playout
//! clock. Neither Opus nor a Java callback runs on a video/QUIC worker.
use crate::{wire, AudioMode, MobileClient};
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use paneferry_audio::{Decoder, LOW_LATENCY_SAMPLES, MAX_PACKET, RATE, SAMPLES};
use paneferry_network::{framing::LocalMessage, service::Service};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};
use tokio::{
    sync::{oneshot, watch},
    time::{sleep, sleep_until, timeout, timeout_at, Instant},
};

const PREROLL: Duration = Duration::from_millis(10);
const MAX_DELAY: Duration = Duration::from_millis(80);
const QUEUE_LIMIT: usize = 4;
const IDLE: Duration = Duration::from_secs(5);
type Pcm = [u8; SAMPLES * 2 * 2];

pub trait AudioCallback: Send + Sync + 'static {
    fn on_event(&self, event: &Value);
    /// One interleaved 5 or 10 ms stereo frame, signed PCM16 little-endian.
    fn on_audio_frame(&self, pcm: &[u8]);
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum AudioOutput {
    AAudio,
    Callback,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenAudio {
    peer_id: String,
    mode: AudioMode,
    output: Option<AudioOutput>,
}

impl OpenAudio {
    fn parse(input: String) -> Result<Self> {
        let request = if input.trim_start().starts_with('{') {
            serde_json::from_str(&input)
                .ok()
                .context("invalid_request")?
        } else {
            Self {
                peer_id: input,
                mode: AudioMode::Listen,
                output: None,
            }
        };
        crate::check_peer(&request.peer_id)?;
        Ok(request)
    }
}

struct Worker {
    mode: watch::Sender<AudioMode>,
    pause: watch::Sender<bool>,
    stop: oneshot::Sender<()>,
    thread: thread::JoinHandle<()>,
}

pub struct AudioSession(Mutex<Option<Worker>>);

impl AudioSession {
    /// Enqueue the latest intent. The host, via mobile.audio, decides the actual mode.
    pub fn set_audio_mode(&self, mode: AudioMode) -> Result<()> {
        let worker = self.0.lock().unwrap();
        worker
            .as_ref()
            .context("session_inactive")?
            .mode
            .send(mode)
            .map_err(|_| anyhow::anyhow!("session_inactive"))
    }

    /// Local audio focus only. Keep receiving and acknowledging while muted.
    pub fn set_paused(&self, paused: bool) -> Result<()> {
        self.0
            .lock()
            .unwrap()
            .as_ref()
            .context("session_inactive")?
            .pause
            .send(paused)
            .map_err(|_| anyhow::anyhow!("session_inactive"))
    }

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
        let request = OpenAudio::parse(peer)?;
        let (mode, changes) = watch::channel(request.mode);
        let (pause, paused) = watch::channel(false);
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
                        code = drive(&service, &request, &*callbacks, changes, paused) => Some(code),
                    };
                    callbacks
                        .on_event(&json!({"type":"mobile.audio","state":"stopped","code":code}));
                });
            })
            .context("audio_unavailable")?;
        Ok(Arc::new(AudioSession(Mutex::new(Some(Worker {
            stop,
            pause,
            mode,
            thread,
        })))))
    }
}

struct Subscription {
    link: wire::Link,
    frame_samples: usize,
    mode: AudioMode,
    supported: bool,
}

fn mode_field(value: &Value) -> Result<AudioMode> {
    serde_json::from_value(value.clone())
        .ok()
        .context("invalid_audio")
}

async fn subscribe(
    service: &Arc<Service>,
    peer: &str,
    requested: AudioMode,
) -> Result<Subscription> {
    let link = wire::Link::hello(service, peer).await?;
    ensure!(link.caps.system_audio(), "unsupported_capability");
    let mut request = json!({"type":"audio.subscribe"});
    // Legacy publishers reject unknown fields, including an explicit listen.
    if link.caps.audio_takeover() {
        request["mode"] = json!(requested);
    }
    if link.caps.audio_low_latency() {
        request["frame_samples"] = json!(LOW_LATENCY_SAMPLES);
    }
    let format = link.rpc(request, "audio.format").await?;
    let frame_samples = validate_format(&format)?;
    let mode = format
        .get("mode")
        .map(mode_field)
        .transpose()?
        .unwrap_or_default();
    let supported = match format.get("takeover_supported") {
        Some(value) => value.as_bool().context("invalid_audio")? && link.caps.audio_takeover(),
        None => false,
    };
    ensure!(
        mode == AudioMode::Listen || (supported && requested == mode),
        "invalid_audio"
    );
    Ok(Subscription {
        link,
        frame_samples,
        mode,
        supported,
    })
}

fn notify(
    sink: &dyn AudioCallback,
    state: &str,
    mode: AudioMode,
    supported: bool,
    reason: Option<&str>,
    stream: Option<&Playout>,
) {
    let mut event = json!({"type":"mobile.audio","state":state,"mode":mode,
                          "takeover_supported":supported,"reason":reason});
    if let Some(stream) = stream {
        event["frame_samples"] = json!(stream.decoder.frame_samples());
        stream.output.diagnostics(&mut event);
    }
    sink.on_event(&event);
}

fn parse_state(value: &Value) -> Result<(AudioMode, Option<&str>)> {
    let mode = mode_field(&value["mode"])?;
    let reason = match value.get("reason") {
        Some(Value::Null) => None,
        Some(Value::String(s))
            if mode == AudioMode::Listen
                && matches!(
                    s.as_str(),
                    "busy" | "unsupported" | "local_override" | "reclaimed"
                ) =>
        {
            Some(s.as_str())
        }
        _ => bail!("invalid_audio"),
    };
    Ok((mode, reason))
}

fn validate_format(format: &Value) -> Result<usize> {
    let samples = format["frame_samples"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .context("invalid_audio")?;
    ensure!(
        format["codec"] == "opus"
            && format["sample_rate"] == RATE
            && format["channels"] == 2
            && matches!(samples, LOW_LATENCY_SAMPLES | SAMPLES),
        "invalid_audio"
    );
    Ok(samples)
}

async fn drive(
    service: &Arc<Service>,
    request: &OpenAudio,
    sink: &dyn AudioCallback,
    mut changes: watch::Receiver<AudioMode>,
    mut paused: watch::Receiver<bool>,
) -> String {
    let mut desired = *changes.borrow_and_update();
    let mut retrying = false;
    let mut delay = Duration::from_millis(300);
    loop {
        if changes.has_changed().unwrap_or(false) {
            desired = *changes.borrow_and_update();
        }
        let result = match timeout(IDLE, subscribe(service, &request.peer_id, desired)).await {
            Ok(Ok(subscription)) => {
                let state = if retrying { "reconnected" } else { "connected" };
                let legacy_denied =
                    desired == AudioMode::Takeover && !subscription.link.caps.audio_takeover();
                desired = subscription.mode;
                let Ok(stream) = Playout::new(
                    subscription.frame_samples,
                    request.output,
                    *paused.borrow_and_update(),
                ) else {
                    return "invalid_audio".into();
                };
                notify(
                    sink,
                    state,
                    desired,
                    subscription.supported,
                    legacy_denied.then_some("unsupported"),
                    Some(&stream),
                );
                retrying = false;
                delay = Duration::from_millis(300);
                let (credit, pending) = watch::channel(0);
                tokio::select! {
                    biased;
                    _ = acknowledge(&subscription.link, pending) => Ok(()),
                    result = receive(&subscription, stream, sink, &mut changes,
                                     &mut paused, &mut desired, &credit) => result,
                }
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

// Keep one cumulative credit pending under backpressure. Never cancel a
// partial reliable write between packets, or hold up rendering / focus changes.
async fn acknowledge(link: &wire::Link, mut pending: watch::Receiver<u64>) {
    while pending.changed().await.is_ok() {
        let sequence = *pending.borrow_and_update();
        let ack = json!({"version":1,"type":"audio.ack","sequence":sequence});
        // The receive side observes a broken connection and owns reconnects.
        let _ = link.channel.send(&ack).await;
    }
}

async fn receive(
    subscription: &Subscription,
    mut stream: Playout,
    sink: &dyn AudioCallback,
    changes: &mut watch::Receiver<AudioMode>,
    paused: &mut watch::Receiver<bool>,
    desired: &mut AudioMode,
    credit: &watch::Sender<u64>,
) -> Result<()> {
    let link = &subscription.link;
    let mut supported = subscription.supported;
    let mut mode = subscription.mode;
    let mut deadline = Instant::now() + IDLE;
    loop {
        let message = tokio::select! {
            biased;
            changed = paused.changed() => {
                changed.context("session_inactive")?;
                stream.set_paused(*paused.borrow_and_update());
                continue;
            }
            _ = stream.output.ready() => {
                if stream.render(sink) {
                    notify(sink, "reconnected", mode, supported, None, Some(&stream));
                }
                continue;
            }
            changed = changes.changed() => {
                changed.context("session_inactive")?;
                let requested = *changes.borrow_and_update();
                if link.caps.audio_takeover() {
                    *desired = requested;
                    let command = json!({"version":1, "type":"audio.mode", "mode":requested});
                    timeout(Duration::from_millis(500), link.channel.send(&command)).await??;
                } else {
                    *desired = AudioMode::Listen;
                    notify(sink, "mode_changed", *desired, false,
                           (requested == AudioMode::Takeover).then_some("unsupported"), None);
                }
                continue;
            }
            result = timeout_at(deadline, link.channel.recv()) => result??,
        };
        deadline = Instant::now() + IDLE;
        let sequence = match message {
            LocalMessage::BinaryAudio {
                sequence,
                timestamp_ms,
                payload,
            } => stream.push(sequence, timestamp_ms, &payload, Instant::now())?,
            LocalMessage::Json(value) => {
                ensure!(value["version"] == 1, "invalid_protocol");
                match value["type"].as_str() {
                    Some("audio.heartbeat") => continue,
                    Some("error") => bail!("{}", wire::code(&value)),
                    Some("audio.state") if link.caps.audio_takeover() => {
                        let (actual, reason) = parse_state(&value)?;
                        mode = actual;
                        // A successful response may belong to an earlier tap.
                        if reason.is_some() {
                            *desired = AudioMode::Listen;
                        }
                        if mode == AudioMode::Takeover {
                            supported = true;
                        } else if reason == Some("unsupported") {
                            supported = false;
                        }
                        notify(sink, "mode_changed", mode, supported, reason, None);
                        continue;
                    }
                    Some("audio.frame") => stream.push_json(&value, Instant::now())?,
                    _ => bail!("invalid_protocol"),
                }
            }
            LocalMessage::BinaryFrame { .. } => bail!("invalid_protocol"),
        };
        if let Some(sequence) = sequence {
            credit.send_replace(sequence);
        }
    }
}

struct Playout {
    decoder: Decoder,
    decoded: Vec<f32>,
    last: u64,
    start: Instant,
    offset: Option<i128>,
    paused: bool,
    output: Output,
}

impl Playout {
    fn new(frame_samples: usize, output: Option<AudioOutput>, paused: bool) -> Result<Self> {
        Ok(Self {
            decoder: Decoder::with_frame_samples(frame_samples).context("invalid_audio")?,
            decoded: Vec::with_capacity(4 * frame_samples * 2),
            last: 0,
            offset: None,
            paused,
            output: Output::open(output, frame_samples, paused),
            start: Instant::now(),
        })
    }

    fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        self.output.set_paused(paused);
    }

    fn push_json(&mut self, frame: &Value, now: Instant) -> Result<Option<u64>> {
        let sequence = frame["sequence"].as_u64().context("invalid_audio")?;
        if sequence <= self.last {
            return Ok(None);
        }
        let stamp = frame["timestamp_ms"].as_u64().context("invalid_audio")?;
        let data = frame["data"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= MAX_PACKET.div_ceil(3) * 4)
            .context("invalid_audio")?;
        let packet = STANDARD.decode(data).ok().context("invalid_audio")?;
        self.push(sequence, stamp, &packet, now)
    }

    fn push(
        &mut self,
        sequence: u64,
        stamp: u64,
        packet: &[u8],
        now: Instant,
    ) -> Result<Option<u64>> {
        if sequence <= self.last {
            return Ok(None);
        }
        ensure!((1..=MAX_PACKET).contains(&packet.len()), "invalid_audio");
        self.last = sequence;
        // Minimum arrival offset measures reliable-stream backlog without
        // comparing wall clocks. Allow 1 ms/s of monotonic clock drift.
        let elapsed = now.duration_since(self.start);
        let offset =
            elapsed.as_millis() as i128 - i128::from(stamp) - i128::from(elapsed.as_secs());
        let baseline = self.offset.get_or_insert(offset);
        *baseline = (*baseline).min(offset);
        if offset - *baseline > MAX_DELAY.as_millis() as i128 {
            return Ok(Some(sequence)); // Late frames still return credit.
        }
        self.decoder
            .decode(
                sequence,
                packet,
                !self.paused && self.output.buffered(now),
                &mut self.decoded,
            )
            .context("invalid_audio")?;
        if !self.paused {
            for samples in self.decoded.chunks_exact(self.decoder.frame_samples() * 2) {
                self.output.push(samples, now);
            }
        }
        Ok(Some(sequence))
    }

    // True when the native device changed. Never resubscribe just to reroute.
    fn render(&mut self, sink: &dyn AudioCallback) -> bool {
        match &mut self.output {
            Output::Callback(queue) => {
                if let Some(pcm) = queue.pop(Instant::now()) {
                    sink.on_audio_frame(&pcm[..self.decoder.frame_samples() * 4]);
                }
                false
            }
            #[cfg(target_os = "android")]
            Output::AAudio(_) => {
                self.output = Output::callback(self.decoder.frame_samples());
                if let Ok(device) = crate::aaudio::AAudioOutput::open(self.paused) {
                    self.output = Output::AAudio(device);
                }
                true
            }
        }
    }
}

// Only callback clients need a software clock. AAudio takes decoded samples
// directly into its own ring and clocks playback on the device callback.
enum Output {
    Callback(CallbackQueue),
    #[cfg(target_os = "android")]
    AAudio(crate::aaudio::AAudioOutput),
}

impl Output {
    fn open(request: Option<AudioOutput>, samples: usize, paused: bool) -> Self {
        #[cfg(target_os = "android")]
        if !matches!(request, Some(AudioOutput::Callback)) {
            if let Ok(device) = crate::aaudio::AAudioOutput::open(paused) {
                return Self::AAudio(device);
            }
        }
        #[cfg(not(target_os = "android"))]
        let _ = (request, paused);
        Self::callback(samples)
    }

    fn callback(samples: usize) -> Self {
        Self::Callback(CallbackQueue {
            frame: Duration::from_millis((samples * 1000 / RATE as usize) as u64),
            next: Instant::now(),
            queue: VecDeque::with_capacity(QUEUE_LIMIT),
        })
    }

    fn diagnostics(&self, event: &mut Value) {
        match self {
            Self::Callback(_) => event["backend"] = json!("callback"),
            #[cfg(target_os = "android")]
            Self::AAudio(device) => device.diagnostics(event),
        }
    }

    fn set_paused(&mut self, paused: bool) {
        match self {
            Self::Callback(queue) => {
                queue.queue.clear();
                queue.next = Instant::now();
            }
            #[cfg(target_os = "android")]
            Self::AAudio(device) => device.ring().set_paused(paused),
        }
        #[cfg(not(target_os = "android"))]
        let _ = paused;
    }

    async fn ready(&self) {
        match self {
            Self::Callback(q) if q.queue.is_empty() => std::future::pending().await,
            Self::Callback(q) => sleep_until(q.next).await,
            #[cfg(target_os = "android")]
            Self::AAudio(device) => device.disconnected().await,
        }
    }

    fn buffered(&self, now: Instant) -> bool {
        match self {
            Self::Callback(q) => !q.queue.is_empty() && now <= q.next + q.frame,
            #[cfg(target_os = "android")]
            Self::AAudio(device) => device.ring().buffered(),
        }
    }

    fn push(&mut self, samples: &[f32], now: Instant) {
        let pcm = samples.iter().map(|s| (s * 32768.0).round() as i16);
        match self {
            Self::Callback(q) => {
                let mut block = [0; SAMPLES * 4];
                for (bytes, sample) in block.as_chunks_mut::<2>().0.iter_mut().zip(pcm) {
                    *bytes = sample.to_le_bytes();
                }
                if q.queue.is_empty() && now >= q.next {
                    q.next = now + PREROLL;
                }
                if q.queue.len() == QUEUE_LIMIT {
                    q.queue.pop_front();
                }
                q.queue.push_back(block);
            }
            #[cfg(target_os = "android")]
            Self::AAudio(device) => {
                let mut block = [0; SAMPLES * 2];
                for (dst, value) in block.iter_mut().zip(pcm) {
                    *dst = value;
                }
                device.ring().push(&block[..samples.len()]);
            }
        }
    }
}

struct CallbackQueue {
    frame: Duration,
    next: Instant,
    queue: VecDeque<Pcm>,
}

impl CallbackQueue {
    fn pop(&mut self, now: Instant) -> Option<Pcm> {
        // Skip missed ticks after a scheduler stall instead of replaying a burst.
        while now >= self.next + self.frame && !self.queue.is_empty() {
            self.queue.pop_front();
            self.next += self.frame;
        }
        let pcm = self.queue.pop_front()?;
        self.next += self.frame;
        Some(pcm)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn callback(stream: &mut Playout) -> &mut CallbackQueue {
        match &mut stream.output {
            Output::Callback(queue) => queue,
            #[cfg(target_os = "android")]
            _ => panic!("expected callback output"),
        }
    }

    #[test]
    fn reject_wrong_or_missing_format_fields() {
        let valid = json!({"codec":"opus","sample_rate":48000,"channels":2,"frame_samples":480});
        assert_eq!(validate_format(&valid).unwrap(), SAMPLES);
        let mut fast = valid.clone();
        fast["frame_samples"] = json!(240);
        assert_eq!(validate_format(&fast).unwrap(), LOW_LATENCY_SAMPLES);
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
        let mut stream = Playout::new(SAMPLES, Some(AudioOutput::Callback), false)?;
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
            stream.push_json(&frame, at)
        };
        push(&mut stream, 1, now)?;
        assert_eq!(callback(&mut stream).next, now + PREROLL);
        push(&mut stream, 3, now + PREROLL)?;
        assert_eq!(callback(&mut stream).queue.len(), 3); // packet 2 concealed
        push(&mut stream, 12, now + PREROLL)?;
        assert_eq!(callback(&mut stream).queue.len(), 4); // long gap skipped
        let first = callback(&mut stream).queue[0];
        for sequence in 13..40 {
            push(&mut stream, sequence, now + PREROLL)?;
        }
        assert_eq!(callback(&mut stream).queue.len(), QUEUE_LIMIT);
        assert_ne!(callback(&mut stream).queue[0], first);
        assert!(callback(&mut stream)
            .pop(now + Duration::from_millis(120))
            .is_none());
        assert!(callback(&mut stream).queue.is_empty());
        assert_eq!(
            push(&mut stream, 40, now + Duration::from_millis(150))?,
            Some(40)
        );
        assert!(callback(&mut stream).queue.is_empty()); // too late, but still acknowledged
        push(&mut stream, 42, now + Duration::from_millis(150))?;
        assert!(callback(&mut stream).queue.is_empty());
        push(&mut stream, 45, now + Duration::from_millis(150))?;
        assert_eq!(callback(&mut stream).queue.len(), 1); // no concealment after an underrun
        Ok(())
    }

    #[test]
    fn raw_five_ms_packets_and_json_share_credit_decoder_and_pause_state() -> Result<()> {
        let mut stream = Playout::new(LOW_LATENCY_SAMPLES, Some(AudioOutput::Callback), false)?;
        let now = stream.start;
        let mut encoder = paneferry_audio::encoder()?;
        let mut packet = [0; MAX_PACKET];
        let size = encoder.encode(&[1234; LOW_LATENCY_SAMPLES * 2], &mut packet)?;
        let raw = &packet[..size];
        assert_eq!(stream.push(4, 0, raw, now)?, Some(4));
        // Duplicates are dropped before any payload or timestamp processing.
        assert_eq!(stream.push(4, u64::MAX, &[], now)?, None);
        assert_eq!(stream.push_json(&json!({"sequence":3}), now)?, None);
        assert_eq!(stream.last, 4);
        let reliable = json!({"sequence":8,"timestamp_ms":20,"data":STANDARD.encode(raw)});
        assert_eq!(stream.push_json(&reliable, now)?, Some(8));
        assert_eq!(stream.decoded.len(), 4 * LOW_LATENCY_SAMPLES * 2);
        assert_eq!(callback(&mut stream).frame, Duration::from_millis(5));
        stream.set_paused(true);
        assert_eq!(stream.push(9, 25, raw, now)?, Some(9));
        assert!(callback(&mut stream).queue.is_empty());
        stream.set_paused(false);
        assert_eq!(stream.push(11, 35, raw, now)?, Some(11));
        assert_eq!(callback(&mut stream).queue.len(), 1);
        assert!(stream.push(12, 40, &[], now).is_err());
        assert!(stream.push(12, 40, &[0; MAX_PACKET + 1], now).is_err());
        Ok(())
    }

    #[test]
    fn paused_and_expired_frames_advance_the_decoder_without_playback() -> Result<()> {
        for samples in [LOW_LATENCY_SAMPLES, SAMPLES] {
            let mut stream = Playout::new(samples, Some(AudioOutput::Callback), false)?;
            let mut encoder = paneferry_audio::encoder()?;
            let mut decoder = Decoder::with_frame_samples(samples)?;
            let mut reference = Vec::new();
            let mut bytes = [0; MAX_PACKET];
            for sequence in 1..=4 {
                // Miss the first tick, play the second, mute the third and resume.
                if sequence == 3 || sequence == 4 {
                    stream.set_paused(sequence == 3);
                }
                let stamp = sequence * 25;
                let at = stream.start + Duration::from_millis(stamp);
                let size =
                    encoder.encode(&vec![sequence as i16 * 1000; samples * 2], &mut bytes)?;
                let packet = &bytes[..size];
                assert_eq!(stream.push(sequence, stamp, packet, at)?, Some(sequence));
                assert_eq!(stream.push(sequence, stamp + 1, packet, at)?, None);
                assert_eq!(stream.push(sequence - 1, stamp, packet, at)?, None);
                decoder.decode(sequence, packet, false, &mut reference)?;

                let queue = callback(&mut stream);
                if sequence == 1 {
                    assert!(queue.pop(at + PREROLL + queue.frame).is_none());
                } else if sequence == 3 {
                    assert!(queue.pop(at + PREROLL).is_none());
                } else {
                    let pcm = queue.pop(at + PREROLL).expect("on-time PCM");
                    let expected: Vec<_> = reference
                        .iter()
                        .flat_map(|s| ((s * 32768.0).round() as i16).to_le_bytes())
                        .collect();
                    assert_eq!(&pcm[..samples * 4], expected);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn malformed_frames_do_not_reach_the_decoder_as_plc() -> Result<()> {
        for data in ["", "!", "Aw==", &"A".repeat(1704)] {
            let mut stream = Playout::new(SAMPLES, Some(AudioOutput::Callback), false)?;
            assert!(stream
                .push_json(
                    &json!({"sequence":1,"timestamp_ms":0,"data":data}),
                    stream.start
                )
                .is_err());
            assert!(callback(&mut stream).queue.is_empty());
        }
        Ok(())
    }
}
