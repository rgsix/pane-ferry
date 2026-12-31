//! Capture COM objects never leave their owning thread. Control only shares a
//! small validated layout snapshot; it never locks across capture or encoding.
use super::*;
use crate::FrameTask;
use std::sync::{mpsc, Arc, Mutex};
use tokio::sync::oneshot;

type Snapshot = Arc<Mutex<(Geometry, scene::InputScene)>>;
enum Work {
    Frame(oneshot::Sender<Result<Option<VideoFrame>>>),
    Fps(u32),
    Quality(u32),
    Keyframe,
}
struct Worker {
    target: Target,
    tx: Option<mpsc::SyncSender<Work>>,
    snapshot: Snapshot,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        // Close commands and wait for COM destruction/lease release before a new
        // attach can claim the same application. At most one frame is in flight.
        self.tx.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
impl Worker {
    fn send(&self, work: Work) -> Result<()> {
        self.tx
            .as_ref()
            .context("capture_failed")?
            .try_send(work)
            .map_err(|_| anyhow::anyhow!("capture_failed"))
    }
    fn new(target: &Target, fps: u32, color: crate::color::ColorMode) -> Result<Self> {
        let (tx, rx) = mpsc::sync_channel(8);
        let (ready, initialized) = mpsc::sync_channel::<Result<Snapshot>>(1);
        let captured_target = target.clone();
        let thread = std::thread::Builder::new()
            .name("paneferry.capture".into())
            .spawn(move || {
                let initialize = || -> Result<(Desktop, Snapshot)> {
                    let mut desktop = Desktop::new()?;
                    desktop.set_video_color(color)?;
                    desktop.attach(&captured_target, fps)?;
                    let geometry = desktop.geometry(&captured_target)?;
                    let snapshot = Arc::new(Mutex::new((
                        geometry,
                        desktop.scene.as_ref().unwrap().input_snapshot(),
                    )));
                    Ok((desktop, snapshot))
                };
                let (mut desktop, snapshot) = match initialize() {
                    Ok(value) => value,
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                if ready.send(Ok(snapshot.clone())).is_err() {
                    return;
                }
                let mut fault: Option<anyhow::Error> = None;
                while let Ok(work) = rx.recv() {
                    match work {
                        Work::Fps(fps) => {
                            if let Err(error) = desktop.set_video_fps(fps) {
                                fault = Some(error);
                            }
                        }
                        Work::Quality(quality) => {
                            if let Err(error) = desktop.set_video_quality(quality) {
                                eprintln!("PF_ENCODER quality_update_failed={error:#}");
                            }
                        }
                        Work::Keyframe => {
                            if let Err(error) = desktop.keyframe(&captured_target) {
                                fault = Some(error);
                            }
                        }
                        Work::Frame(reply) => {
                            if reply.is_closed() {
                                continue;
                            }
                            let result = if let Some(error) = fault.take() {
                                Err(error)
                            } else {
                                let signal = desktop.scene.as_ref().unwrap().signal.clone();
                                let deadline = std::time::Instant::now()
                                    + std::time::Duration::from_secs_f64(
                                        1.0 / desktop.fps.max(30) as f64,
                                    );
                                loop {
                                    let generation = signal.generation();
                                    let result = desktop.frame(&captured_target);
                                    let scene = desktop.scene.as_ref().unwrap();
                                    *snapshot.lock().unwrap() =
                                        (scene.current_geometry(), scene.input_snapshot());
                                    if !matches!(&result, Ok(None)) || reply.is_closed() {
                                        break result;
                                    }
                                    let now = std::time::Instant::now();
                                    if now >= deadline {
                                        break result;
                                    }
                                    signal.wait(generation, deadline - now);
                                }
                            };
                            let _ = reply.send(result);
                        }
                    }
                }
            })?;
        let snapshot = initialized.recv().context("capture_failed")??;
        Ok(Self {
            target: target.clone(),
            tx: Some(tx),
            snapshot,
            thread: Some(thread),
        })
    }
}

pub struct PublishingDesktop {
    control: Desktop,
    isolation: isolation::InputState,
    worker: Option<Worker>,
    color: crate::color::ColorMode,
}
impl PublishingDesktop {
    pub fn new() -> Result<Self> {
        Ok(Self {
            control: Desktop::new()?,
            isolation: Default::default(),
            worker: None,
            color: crate::color::ColorMode::Compatible,
        })
    }
}
impl WindowSystem for PublishingDesktop {
    fn dynamic_virtual_display_available(&mut self) -> bool {
        parsec_vdd::is_available()
    }
    fn plug_virtual_display(
        &mut self,
        requested: Option<crate::extension::Mode>,
        excluded_ids: &HashSet<String>,
    ) -> Result<crate::extension::Display> {
        parsec_vdd::plug_display(requested, excluded_ids).map_err(|error| {
            if error.root_cause().to_string() == "desktop_locked" {
                return error;
            }
            eprintln!("PaneFerry Windows: VDD setup failed: {error:#}");
            anyhow::anyhow!("display_extension_unavailable")
        })
    }
    fn outputs(&mut self) -> Result<Vec<crate::extension::Output>> {
        extension_display::outputs()
    }
    fn check_output(&mut self, output: &crate::extension::Output) -> Result<()> {
        extension_display::check(output)
    }
    fn activate_extension(
        &mut self,
        output: &crate::extension::Output,
        mode: crate::extension::Mode,
    ) -> Result<crate::extension::Display> {
        extension_display::activate(output, mode)
    }
    fn extension_pointer(&mut self, output: &crate::extension::Output, input: Input) -> Result<()> {
        extension_display::pointer(output, input)
    }
    fn monitors(&mut self) -> Result<Vec<crate::Monitor>> {
        self.control.monitors()
    }
    fn monitor_target(&mut self, id: &str) -> Result<Target> {
        self.control.monitor_target(id)
    }
    fn applications(&mut self) -> Result<Vec<crate::Application>> {
        self.control.applications()
    }
    fn application_approved(&mut self, id: &str) -> Result<bool> {
        self.control.application_approved(id)
    }
    fn launch_application(&mut self, id: &str, start: bool) -> Result<Target> {
        self.control.launch_application(id, start)
    }
    fn launch_isolated_application(&mut self, id: &str, start: bool) -> Result<Target> {
        self.control.launch_isolated_application(id, start)
    }
    fn windows(&mut self) -> Result<Vec<Target>> {
        self.control.windows()
    }
    fn window_metadata(&mut self) -> Result<Vec<Target>> {
        self.control.window_metadata()
    }
    fn geometry(&mut self, target: &Target) -> Result<Geometry> {
        if let Some(worker) = self.worker.as_ref().filter(|w| w.target.id == target.id) {
            // The window may have been minimized after the last frame was queued.
            if target.monitor.is_none() && unsafe { IsIconic(hwnd(target)).as_bool() } {
                return window_geometry(target);
            }
            validate(target)?;
            return Ok(worker.snapshot.lock().unwrap().0.clone());
        }
        self.control.geometry(target)
    }
    fn restore_for_attach(&mut self, target: &Target) -> Result<()> {
        self.control.restore_for_attach(target)
    }
    fn placement(&mut self, target: &Target) -> Result<crate::Placement> {
        self.control.placement(target)
    }
    fn place(&mut self, target: &Target, rect: crate::Rect) -> Result<()> {
        self.control.place(target, rect)
    }
    fn move_to(
        &mut self,
        target: &Target,
        output: &crate::extension::Output,
        rect: crate::Rect,
        mode: crate::MoveMode,
    ) -> Result<()> {
        adaptive::move_to(target, output, rect, mode)
    }
    fn isolated_input(&mut self, target: &Target, input: Input, activate: bool) -> Result<()> {
        let worker = self
            .worker
            .as_ref()
            .filter(|w| w.target.id == target.id)
            .context("session_exited")?;
        let scene = worker.snapshot.lock().unwrap().1.clone();
        self.isolation
            .dispatch(&mut self.control, &scene, input, activate)
    }
    fn yield_if_unfocused(&mut self) {
        self.isolation.yield_if_unfocused(&mut self.control);
    }
    fn attach(&mut self, target: &Target, fps: u32) -> Result<()> {
        self.detach();
        self.worker = Some(Worker::new(target, fps, self.color)?);
        Ok(())
    }
    fn set_video_color(&mut self, mode: crate::color::ColorMode) -> Result<()> {
        ensure!(self.worker.is_none(), "invalid_request");
        self.color = mode;
        Ok(())
    }
    fn set_video_fps(&mut self, fps: u32) -> Result<()> {
        if let Some(worker) = &self.worker {
            worker.send(Work::Fps(fps))?;
        }
        Ok(())
    }
    fn set_video_quality(&mut self, quality: u32) -> Result<()> {
        if let Some(worker) = &self.worker {
            worker.send(Work::Quality(quality))?;
        }
        Ok(())
    }
    fn keyframe(&mut self, target: &Target) -> Result<()> {
        let worker = self
            .worker
            .as_ref()
            .filter(|w| w.target.id == target.id)
            .context("session_exited")?;
        worker.send(Work::Keyframe)
    }
    fn begin_frame(&mut self, target: &Target) -> Result<FrameTask> {
        let worker = self
            .worker
            .as_ref()
            .filter(|w| w.target.id == target.id)
            .context("session_exited")?;
        let (tx, rx) = oneshot::channel();
        worker.send(Work::Frame(tx))?;
        Ok(Box::pin(async move { rx.await.context("capture_failed")? }))
    }
    fn frame(&mut self, target: &Target) -> Result<Option<VideoFrame>> {
        let worker = self
            .worker
            .as_ref()
            .filter(|w| w.target.id == target.id)
            .context("session_exited")?;
        let (tx, rx) = oneshot::channel();
        worker.send(Work::Frame(tx))?;
        rx.blocking_recv().context("capture_failed")?
    }
    fn input(&mut self, target: &Target, input: Input) -> Result<()> {
        let worker = self
            .worker
            .as_ref()
            .filter(|w| w.target.id == target.id)
            .context("session_exited")?;
        self.control.input_scene = Some(worker.snapshot.lock().unwrap().1.clone());
        self.control.input(target, input)
    }
    fn detach(&mut self) {
        self.isolation.reset();
        self.control.detach();
        self.worker.take();
    }
}
impl Drop for PublishingDesktop {
    fn drop(&mut self) {
        self.detach();
    }
}
