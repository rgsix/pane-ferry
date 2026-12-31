//! Encoders are owned by two fixed workers, never by the control/socket writer.
//! A window stays on one worker so H.264 references remain ordered.
use super::{Pending, Shared};
#[path = "video_choice.rs"]
mod choice;
#[path = "output_refinement.rs"]
mod refinement;
use anyhow::{bail, Result};
use paneferry_protocol::Window;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Condvar, Mutex,
    },
    thread,
    time::Instant,
};

pub(super) struct Job {
    pub window: Window,
    pub image: Arc<crate::video::Frame>,
    pub session: String,
    pub generation: u64,
    pub fps: u8,
    pub color: paneferry_protocol::ColorMode,
    pub bitrate_percent: u8,
}
pub(super) struct Encoded {
    pub window: u32,
    pub generation: u64,
    pub value: Value,
    pub payload: Vec<u8>,
    pub session: String,
}
pub(super) trait Codec {
    fn encode(&mut self, job: &Job) -> Result<Option<(Value, Vec<u8>)>>;
    fn forget(&mut self, id: u32);
    fn reset(&mut self);
    fn keyframe(&mut self, id: u32) {
        self.forget(id);
    }
    fn refinement_deadline(&self) -> Option<Instant> {
        None
    }
    fn defer_refinement(&mut self, _now: Instant) {}
    fn refine(&mut self, _now: Instant) -> Result<Option<Encoded>> {
        Ok(None)
    }
}
pub(super) type Factory = Arc<dyn Fn() -> Box<dyn Codec> + Send + Sync>;
struct Cached {
    generation: u64,
    encoder: crate::video::Encoder,
    image: Option<Arc<crate::video::Frame>>,
    choice: choice::Choice,
    refinement: refinement::Refinement,
    context: Option<(Window, String)>,
}
struct RuntimeCodec {
    streams: Arc<AtomicU64>,
    windows: HashMap<u32, Cached>,
    gpu_failed: bool,
    proven_gpu: Option<(f64, f64)>,
}
impl RuntimeCodec {
    fn new(streams: Arc<AtomicU64>) -> Self {
        Self {
            streams,
            windows: HashMap::new(),
            gpu_failed: false,
            proven_gpu: None,
        }
    }
    fn window_choice(&self, auto_gpu: bool) -> choice::Choice {
        match (auto_gpu && !self.gpu_failed, self.proven_gpu) {
            (true, Some((baseline, service))) => choice::Choice::from_proven_gpu(baseline, service),
            (probe, _) => choice::Choice::new(probe),
        }
    }
}

fn observe_choice(
    choice: &mut choice::Choice,
    proven_gpu: &mut Option<(f64, f64)>,
    elapsed: f64,
    service: f64,
    gpu: bool,
) -> Option<bool> {
    let was_proven = choice.proven_gpu_baseline().is_some();
    let restart = choice.observe(elapsed, service, gpu);
    if restart == Some(false) {
        *proven_gpu = None;
    } else if !was_proven {
        // Only a fresh comparison can restore a baseline invalidated by
        // another window. A window already on GPU cannot reassert it.
        if let Some(baseline) = choice.proven_gpu_baseline() {
            *proven_gpu = Some(baseline);
        }
    }
    restart
}

pub(super) fn factory() -> Factory {
    let streams = Arc::new(AtomicU64::new(1));
    Arc::new(move || Box::new(RuntimeCodec::new(streams.clone())))
}
impl Codec for RuntimeCodec {
    fn encode(&mut self, job: &Job) -> Result<Option<(Value, Vec<u8>)>> {
        let id = job.window.window_id;
        if self.windows.get(&id).is_some_and(|old| {
            old.generation != job.generation
                || old.encoder.width != job.image.width
                || old.encoder.height != job.image.height
                || old.encoder.format != job.image.format()
                || old.encoder.color != job.color
        }) {
            self.windows.remove(&id);
        }
        if !self.windows.contains_key(&id) {
            if self.windows.len() >= 64 {
                bail!("encoder window limit")
            }
            let choice = self.window_choice(
                job.image.is_gpu()
                    && !job.color.is_full()
                    && std::env::var("PANEFERRY_VIDEO_GPU").as_deref() != Ok("1"),
            );
            let software = self.gpu_failed || choice.starts_software();
            self.windows.insert(
                id,
                Cached {
                    generation: job.generation,
                    encoder: (if software {
                        crate::video::Encoder::software_colored
                    } else {
                        crate::video::Encoder::for_color
                    })(
                        job.image.width,
                        job.image.height,
                        self.streams.fetch_add(1, Ordering::Relaxed),
                        job.fps,
                        job.image.format(),
                        job.color,
                    )?,
                    image: None,
                    choice,
                    refinement: Default::default(),
                    context: None,
                },
            );
        }
        let encode_started = std::time::Instant::now();
        let dedup = if job.image.is_gpu() {
            if self.windows[&id].encoder.uses_gpu() {
                None
            } else {
                job.image.software_dedup_frame()?.map(Arc::new)
            }
        } else {
            Some(job.image.clone())
        };
        if self.windows[&id]
            .image
            .as_ref()
            .is_some_and(|old| dedup.as_ref().is_some_and(|image| old.same_pixels(image)))
        {
            return Ok(None);
        }
        // At most 8 MP of deduplication images per worker, independent of the
        // pending/in-flight frame budgets. Dropping cache does not drop H.264.
        if self
            .windows
            .iter()
            .filter(|(key, _)| **key != id)
            .map(|(_, value)| value)
            .filter_map(|w| w.image.as_ref())
            .map(|i| i.pixels())
            .sum::<usize>()
            + job.image.pixels()
            > 8_000_000
        {
            for window in self.windows.values_mut() {
                window.image = None;
                window.context = None;
                window.refinement.cancel();
            }
        }
        let state = self.windows.get_mut(&id).unwrap();
        state.encoder.set_bitrate_percent(job.bitrate_percent);
        let packet = match state.encoder.encode_frame(&job.image) {
            Ok(packet) => packet,
            Err(_) if state.encoder.uses_gpu() => {
                eprintln!("PF_VIDEO gpu_encode_failed fallback=software");
                // A failed GPU stream restarts software with a fresh IDR and
                // stream ID. Never append a new codec's references to its GOP.
                state.encoder = crate::video::Encoder::software(
                    job.image.width,
                    job.image.height,
                    self.streams.fetch_add(1, Ordering::Relaxed),
                    state.encoder.fps(),
                    job.image.format(),
                )?;
                state.encoder.encode_frame(&job.image)?
            }
            Err(error) => return Err(error),
        };
        let packet_stream = state.encoder.stream;
        self.gpu_failed |= !job.color.is_full()
            && job.image.is_gpu()
            && state.choice.attempted_gpu()
            && !state.encoder.uses_gpu();
        let restart = job.image.capture_elapsed_ms().and_then(|ms| {
            observe_choice(
                &mut state.choice,
                &mut self.proven_gpu,
                ms,
                job.image
                    .capture_ms()
                    .unwrap_or(0.0)
                    .max(encode_started.elapsed().as_secs_f64() * 1000.0),
                state.encoder.uses_gpu(),
            )
        });
        if self.gpu_failed {
            self.proven_gpu = None;
        }
        if let Some(gpu) = restart {
            let create = if gpu && !self.gpu_failed {
                crate::video::Encoder::for_format
            } else {
                crate::video::Encoder::software
            };
            state.encoder = create(
                job.image.width,
                job.image.height,
                self.streams.fetch_add(1, Ordering::Relaxed),
                job.fps,
                job.image.format(),
            )?;
        }
        if job.color.is_full() || self.gpu_failed || state.choice.software_selected() {
            job.image.prefer_software();
        }
        // Software snapshots retain owned CPU bytes, never a target BO. GPU
        // encoding stays damage-gated without forcing a CPU comparison.
        state.image = dedup;
        // Reuse only the already bounded, owned CPU snapshot. Never retain a
        // capture BO or add an unbounded second cache for idle repair.
        if !job.image.is_gpu() && state.image.is_some() {
            state.context = Some((job.window.clone(), job.session.clone()));
            state
                .refinement
                .changed(Instant::now(), job.bitrate_percent < 100, job.fps);
        } else {
            state.context = None;
            state.refinement.cancel();
        }
        Ok(Some(frame_parts(
            &job.window,
            &job.image,
            job.color,
            packet_stream,
            packet,
        )?))
    }
    fn forget(&mut self, id: u32) {
        self.windows.remove(&id);
    }
    fn reset(&mut self) {
        self.windows.clear();
    }
    fn keyframe(&mut self, id: u32) {
        if let Some(state) = self.windows.get_mut(&id) {
            state.image = None;
            state.context = None;
            state.refinement.cancel();
            if !state.encoder.request_keyframe() {
                self.windows.remove(&id);
            }
        }
    }
    fn refinement_deadline(&self) -> Option<Instant> {
        self.windows
            .values()
            .filter_map(|s| s.refinement.deadline())
            .min()
    }
    fn defer_refinement(&mut self, now: Instant) {
        for state in self.windows.values_mut() {
            if state.refinement.deadline().is_some_and(|due| due <= now) {
                state.refinement.defer(now);
            }
        }
    }
    fn refine(&mut self, now: Instant) -> Result<Option<Encoded>> {
        let Some(id) = self
            .windows
            .iter()
            .filter_map(|(&id, s)| s.refinement.deadline().map(|due| (id, due)))
            .filter(|(_, due)| *due <= now)
            .min_by_key(|(_, due)| *due)
            .map(|(id, _)| id)
        else {
            return Ok(None);
        };
        let state = self.windows.get_mut(&id).unwrap();
        if !state.refinement.take(now) {
            return Ok(None);
        }
        let (Some(image), Some((window, session))) = (state.image.as_ref(), state.context.as_ref())
        else {
            state.refinement.cancel();
            return Ok(None);
        };
        // Allowed only after prior frames have been acknowledged. A few slow
        // P-frames may use the ordinary budget again; no IDR/burst/unlimited QP.
        state.encoder.set_bitrate_percent(100);
        let packet = match state.encoder.encode_frame(image) {
            Ok(packet) => packet,
            Err(_) => {
                // A failed optional encode may have consumed a reference.
                // Restart on the next real frame instead of sending a broken GOP.
                eprintln!("PF_VIDEO refinement_encode_failed restart=next_frame");
                self.windows.remove(&id);
                return Ok(None);
            }
        };
        let (value, payload) = frame_parts(
            window,
            image,
            state.encoder.color,
            state.encoder.stream,
            packet,
        )?;
        Ok(Some(Encoded {
            window: id,
            generation: state.generation,
            session: session.clone(),
            value,
            payload,
        }))
    }
}
fn frame_parts(
    window: &Window,
    image: &crate::video::Frame,
    color: paneferry_protocol::ColorMode,
    stream: u64,
    packet: crate::video::Packet,
) -> Result<(Value, Vec<u8>)> {
    let encoded = color.dimensions(image.width, image.height)?;
    Ok((
        json!({"type":"frame", "window_id":window.window_id,"geometry_revision":window.geometry_revision,
        "width":window.width,"height":window.height,"codec":"h264",
        "stream_id":stream,"key_frame":packet.keyframe,"color":color,
        "encoded_width":encoded.0,"encoded_height":encoded.1}),
        packet.bytes,
    ))
}
enum Work {
    Frame(Job),
    Forget(u32),
    Reset,
    KeyFrame(u32),
    Refine,
}
impl Work {
    fn pixels(&self) -> usize {
        match self {
            Self::Frame(j) => j.image.pixels(),
            _ => 0,
        }
    }
}
#[derive(Default)]
struct Queue {
    events: VecDeque<Work>,
    pixels: usize,
    closed: bool,
}
impl Queue {
    fn remove(&mut self, index: usize) -> Work {
        let work = self.events.remove(index).unwrap();
        self.pixels -= work.pixels();
        work
    }
    fn push(&mut self, work: Work) -> Result<bool> {
        if self.closed {
            bail!("encoder closed")
        }
        if let Work::Frame(job) = &work {
            if let Some(at) = self.events.iter().position(
                |old| matches!(old, Work::Frame(j) if j.window.window_id == job.window.window_id),
            ) {
                self.remove(at);
            }
            if work.pixels() > 8_000_000 {
                bail!("encoder pixel budget")
            }
            if self.pixels + work.pixels() > 8_000_000 {
                return Ok(false);
            }
        }
        if self.events.len() >= 128 {
            bail!("encoder queue full")
        }
        self.pixels += work.pixels();
        self.events.push_back(work);
        Ok(true)
    }
}
type WorkerQueue = Arc<(Mutex<Queue>, Condvar)>;
pub(super) struct Pool {
    queues: Vec<WorkerQueue>,
    output: Shared,
}
impl Pool {
    pub fn new(
        output: Shared,
        factory: Factory,
        qos: Arc<Mutex<crate::video_qos::VideoQos>>,
    ) -> Self {
        let queues: Vec<WorkerQueue> = (0..2)
            .map(|_| Arc::new((Mutex::new(Queue::default()), Condvar::new())))
            .collect();
        for shared in &queues {
            let shared = shared.clone();
            let output = output.clone();
            let factory = factory.clone();
            let qos = qos.clone();
            thread::spawn(move || {
                // Native GStreamer pointers never cross threads: create, use
                // and destroy every encoder exclusively inside this worker.
                let mut codec = factory();
                loop {
                    let work = {
                        let mut q = shared.0.lock().unwrap();
                        while q.events.is_empty() && !q.closed {
                            if let Some(due) = codec.refinement_deadline() {
                                let delay = due.saturating_duration_since(Instant::now());
                                if delay.is_zero() {
                                    break;
                                }
                                q = shared.1.wait_timeout(q, delay).unwrap().0;
                            } else {
                                q = shared.1.wait(q).unwrap();
                            }
                        }
                        if q.closed {
                            break;
                        }
                        if q.events.is_empty() {
                            Work::Refine
                        } else {
                            q.remove(0)
                        }
                    };
                    let event = match work {
                        Work::Reset => {
                            codec.reset();
                            continue;
                        }
                        Work::Forget(id) => {
                            codec.forget(id);
                            continue;
                        }
                        Work::KeyFrame(id) => {
                            codec.keyframe(id);
                            continue;
                        }
                        Work::Refine => {
                            let now = Instant::now();
                            let permit = {
                                let mut state = qos.lock().unwrap();
                                if state.can_refine(now) {
                                    state.reserve_encode()
                                } else {
                                    None
                                }
                            };
                            let Some(permit) = permit else {
                                codec.defer_refinement(now);
                                continue;
                            };
                            match codec.refine(now) {
                                Ok(Some(encoded)) => Pending::Encoded(encoded, permit),
                                Ok(None) => continue,
                                Err(_) => {
                                    eprintln!("PF_VIDEO refinement_failed");
                                    continue;
                                }
                            }
                        }
                        Work::Frame(mut job) => {
                            let permit = {
                                let mut state = qos.lock().unwrap();
                                job.bitrate_percent = state.bitrate_percent();
                                state.reserve_encode()
                            };
                            let Some(permit) = permit else {
                                let _ = output
                                    .0
                                    .lock()
                                    .unwrap()
                                    .request_refresh(job.window.window_id);
                                continue;
                            };
                            let result = codec.encode(&job);
                            match result {
                                Ok(Some((value, payload))) => Pending::Encoded(
                                    Encoded {
                                        window: job.window.window_id,
                                        generation: job.generation,
                                        value,
                                        payload,
                                        session: job.session,
                                    },
                                    permit,
                                ),
                                Ok(None) => continue,
                                Err(_) => {
                                    // Backend errors may contain paths or application data.
                                    eprintln!("PF_VIDEO frame_encode_failed");
                                    Pending::EncoderFailed {
                                        window: job.window.window_id,
                                        generation: job.generation,
                                    }
                                }
                            }
                        }
                    };
                    let mut q = output.0.lock().unwrap();
                    if q.closed {
                        break;
                    }
                    if q.push(event).is_err() {
                        q.closed = true;
                    }
                    output.1.notify_one();
                }
            });
        }
        Self { queues, output }
    }
    fn push(&self, index: usize, work: Work) -> Result<()> {
        let id = match &work {
            Work::Frame(job) => Some(job.window.window_id),
            _ => None,
        };
        let q = &self.queues[index];
        if !q.0.lock().unwrap().push(work)? {
            // A dropped raw snapshot needs a fresh capture, not a keyframe
            // request from a client that may never have received any image.
            if let Some(id) = id {
                self.output.0.lock().unwrap().request_refresh(id)?;
            }
        }
        q.1.notify_one();
        Ok(())
    }
    pub fn frame(&self, job: Job) -> Result<()> {
        self.push(
            job.window.window_id as usize % self.queues.len(),
            Work::Frame(job),
        )
    }
    pub fn forget(&self, id: u32) -> Result<()> {
        self.push(id as usize % self.queues.len(), Work::Forget(id))
    }
    pub fn keyframe(&self, id: u32) -> Result<()> {
        self.push(id as usize % self.queues.len(), Work::KeyFrame(id))
    }
    pub fn reset(&self) -> Result<()> {
        for index in 0..self.queues.len() {
            self.push(index, Work::Reset)?;
        }
        Ok(())
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        for q in &self.queues {
            let mut state = q.0.lock().unwrap();
            state.closed = true;
            state.events.clear();
            state.pixels = 0;
            q.1.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_share_a_proven_gpu_until_one_falls_back() {
        let mut codec = RuntimeCodec::new(Arc::new(AtomicU64::new(1)));
        let mut first = codec.window_choice(true);
        assert!(first.starts_software());
        for _ in 0..16 {
            observe_choice(&mut first, &mut codec.proven_gpu, 40.0, 25.0, false);
        }
        assert_eq!(codec.proven_gpu, None);
        for _ in 0..16 {
            observe_choice(&mut first, &mut codec.proven_gpu, 30.0, 20.0, true);
        }
        assert_eq!(codec.proven_gpu, Some((40.0, 25.0)));
        let mut next = codec.window_choice(true);
        assert!(next.attempted_gpu());
        assert!(!next.starts_software());
        assert_eq!(next.proven_gpu_baseline(), codec.proven_gpu);
        assert_eq!(codec.window_choice(false).proven_gpu_baseline(), None);

        for _ in 0..12 {
            observe_choice(&mut next, &mut codec.proven_gpu, 50.0, 30.0, true);
        }
        assert!(next.software_selected());
        assert_eq!(codec.proven_gpu, None);
        for _ in 0..12 {
            observe_choice(&mut first, &mut codec.proven_gpu, 30.0, 20.0, true);
        }
        assert!(codec.window_choice(true).starts_software());
        codec.proven_gpu = first.proven_gpu_baseline();
        codec.gpu_failed = true;
        assert_eq!(codec.window_choice(true).proven_gpu_baseline(), None);
    }

    #[test]
    fn frame_metadata_leaves_annex_b_bytes_in_the_original_buffer() {
        let job = job(7);
        let bytes = b"\0\0\0\x01\x65\n\xff".to_vec();
        let address = bytes.as_ptr();
        let (meta, payload) = frame_parts(
            &job.window,
            &job.image,
            job.color,
            9,
            crate::video::Packet {
                bytes,
                keyframe: true,
            },
        )
        .unwrap();
        assert_eq!(payload.as_ptr(), address);
        assert_eq!(payload, b"\0\0\0\x01\x65\n\xff");
        assert!(meta.get("data").is_none() && meta.get("png").is_none());
        assert_eq!(meta["window_id"], 7);
        assert_eq!(meta["stream_id"], 9);
        assert_eq!(meta["key_frame"], true);
    }

    #[test]
    #[ignore = "requires Linux GStreamer x264/OpenH264"]
    fn gpu_failure_after_publication_restarts_software_with_new_stream_and_idr() {
        let mut job = job(1);
        job.window.width = 128;
        job.window.height = 64;
        job.image = Arc::new(crate::video::Frame::from(
            paneferry_backend_x11::CapturedImage {
                width: 128,
                height: 64,
                data: vec![96; 128 * 64 * 4],
                bpp: 32,
                pad: 32,
                little: true,
                masks: (0xff0000, 0xff00, 0xff),
            },
        ));
        let mut codec = RuntimeCodec::new(Arc::new(AtomicU64::new(1)));
        let (first, _) = codec.encode(&job).unwrap().unwrap();
        let state = codec.windows.get_mut(&1).unwrap();
        state.image = None;
        state.encoder.reject_gpu_input_for_test();
        let (next, _) = codec.encode(&job).unwrap().unwrap();
        assert_ne!(first["stream_id"], next["stream_id"]);
        assert_eq!(next["key_frame"], true);
        assert!(!codec.windows[&1].encoder.uses_gpu());
    }
    use paneferry_backend_x11::CapturedImage;

    fn job(id: u32) -> Job {
        Job {
            window: Window {
                window_id: id,
                parent_id: None,
                title: String::new(),
                presentation: None,
                role: "toplevel".into(),
                x: 0,
                y: 0,
                width: 3000,
                height: 2000,
                scale_factor: 1,
                geometry_revision: 1,
                visible: true,
            },
            // Queue accounting does not inspect pixels or call an encoder.
            image: Arc::new(crate::video::Frame::from(CapturedImage {
                width: 3000,
                height: 2000,
                data: vec![],
                bpp: 32,
                pad: 32,
                little: true,
                masks: (0xff0000, 0xff00, 0xff),
            })),
            session: "test".into(),
            generation: 1,
            fps: 60,
            color: Default::default(),
            bitrate_percent: 100,
        }
    }

    #[test]
    fn pixel_pressure_preserves_older_windows_and_requests_static_recapture() {
        let output = Arc::new((Mutex::new(super::super::Queue::default()), Condvar::new()));
        let pool = Pool {
            queues: vec![Arc::new((Mutex::new(Queue::default()), Condvar::new()))],
            output: output.clone(),
        };
        pool.frame(job(1)).unwrap();
        pool.frame(job(2)).unwrap();
        assert_eq!(pool.queues[0].0.lock().unwrap().pixels, 6_000_000);
        assert!(
            matches!(pool.queues[0].0.lock().unwrap().remove(0), Work::Frame(j) if j.window.window_id == 1)
        );
        assert_eq!(
            output.0.lock().unwrap().refresh.drain().collect::<Vec<_>>(),
            vec![2]
        );
        // The recaptured static window obtains its turn when capacity is free.
        pool.frame(job(2)).unwrap();
        assert!(
            matches!(pool.queues[0].0.lock().unwrap().remove(0), Work::Frame(j) if j.window.window_id == 2)
        );
        assert!(output.0.lock().unwrap().refresh.is_empty());
    }
}
