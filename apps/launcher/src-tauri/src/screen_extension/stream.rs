//! Device and offer are fixed by the native receiver. Only sanitized
//! geometry, a local input epoch and picture tickets reach the WebView.
mod control;
use crate::local_rpc::{self, LocalMessage};
use crate::runtime::MutexExt;
use control::{Buttons, Grant};
pub(super) use control::{Mode, Pointer};
use paneferry_platform::ipc::LocalStream;
#[cfg(test)]
mod tests;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncBufRead, AsyncWrite, BufReader, ReadHalf, WriteHalf},
    sync::{mpsc, watch, Mutex as AsyncMutex},
    time::{sleep, sleep_until, timeout, timeout_at, Instant},
};

pub(super) struct Receiver {
    pub peer: String,
    pub offer: String,
    pub label: String,
    grant: Mutex<Option<Grant>>,
    pointers: mpsc::Sender<Pointer>,
    phase: Mutex<&'static str>,
    frames: AsyncMutex<mpsc::Receiver<Vec<u8>>>,
    painted: watch::Sender<u64>,
    stop: watch::Sender<Option<bool>>,
}

pub(super) struct Driver {
    display: Arc<Receiver>,
    pub requested: Mode,
    epoch: u64,
    pointers: mpsc::Receiver<Pointer>,
    route: PathBuf,
    frames: mpsc::Sender<Vec<u8>>,
    painted: watch::Receiver<u64>,
    stop: watch::Receiver<Option<bool>>,
    ticket: u64,
    receiver_id: uuid::Uuid,
    attempt: u64,
    attached: bool,
}

#[derive(Default)]
pub(super) struct Stopped {
    pub failed: bool,
    pub release: Option<Release>,
}

// Only keep the addressing information while retrying. The decoder, media
// connection, frame queue and fullscreen window can all go away immediately.
pub(super) struct Release {
    route: PathBuf,
    offer: String,
    receiver_id: Option<uuid::Uuid>,
}

impl Receiver {
    pub fn new(peer: String, offer: String, route: PathBuf) -> (Arc<Self>, Driver) {
        let (frames, queue) = mpsc::channel(2);
        let (pointers, commands) = mpsc::channel(32);
        let (paint, painted) = watch::channel(0);
        let (cancel, stop) = watch::channel(None);
        let display = Arc::new(Self {
            peer,
            offer,
            label: format!("display-{}", uuid::Uuid::new_v4()),
            grant: Mutex::new(None),
            pointers,
            phase: Mutex::new("connecting"),
            frames: AsyncMutex::new(queue),
            painted: paint,
            stop: cancel,
        });
        let driver = Driver {
            display: display.clone(),
            requested: Mode::monitor(1920, 1080, 1.),
            epoch: 0,
            pointers: commands,
            route,
            frames,
            painted,
            stop,
            ticket: 0,
            receiver_id: uuid::Uuid::new_v4(),
            attempt: 0,
            attached: false,
        };
        (display, driver)
    }

    pub fn phase(&self) -> &'static str {
        *self.phase.lock_recover()
    }

    pub fn closing(&self) -> bool {
        self.stop.borrow().is_some()
    }

    pub async fn next(&self) -> Vec<u8> {
        // An empty IPC body is reserved for end of stream.
        self.frames.lock().await.recv().await.unwrap_or_default()
    }

    pub fn painted(&self, ticket: u64) {
        // The newest painted frame also retires earlier ones. Delayed callbacks
        // cannot acknowledge another attachment: tickets never restart.
        self.painted.send_if_modified(|last| {
            if ticket <= *last {
                return false;
            }
            *last = ticket;
            true
        });
    }

    fn allows(&self, pointer: &Pointer) -> bool {
        !self.closing()
            && self
                .grant
                .lock_recover()
                .as_ref()
                .is_some_and(|g| g.allows(pointer))
    }

    pub async fn pointer(&self, pointer: Pointer) -> std::result::Result<(), String> {
        if !self.allows(&pointer) {
            return Err("副屏触控未授权或坐标无效。".into());
        }
        self.pointers
            .send(pointer)
            .await
            .map_err(|_| "副屏已关闭。".into())
    }

    pub fn close(&self, failed: bool) {
        self.stop.send_if_modified(|value| {
            if value.is_some() {
                return false;
            }
            *value = Some(failed);
            true
        });
    }
}

#[derive(Debug, PartialEq)]
enum Failure {
    Retry,
    Invalid,
    Rejected,
}
type Result<T> = std::result::Result<T, Failure>;

async fn send(out: &mut (impl AsyncWrite + Unpin), body: Value) -> Result<()> {
    local_rpc::write(out, &body)
        .await
        .map_err(|_| Failure::Retry)
}

async fn receive(input: &mut (impl AsyncBufRead + Unpin)) -> Result<Value> {
    let msg = local_rpc::read(input).await.map_err(|_| Failure::Retry)?;
    check_response(&msg)?;
    Ok(msg)
}

fn check_response(msg: &Value) -> Result<()> {
    if msg["version"] != 1 {
        return Err(Failure::Invalid);
    }
    if msg["type"] == "error" {
        return Err(if msg["code"] == "session_controlled" {
            Failure::Retry
        } else {
            Failure::Rejected
        });
    }
    Ok(())
}

async fn hello(
    input: &mut (impl AsyncBufRead + Unpin),
    out: &mut (impl AsyncWrite + Unpin),
) -> Result<Value> {
    send(out, json!({"type":"hello","version":1})).await?;
    let hello = receive(input).await?;
    if hello["type"] != "hello" || !supports(&hello, "display.extension.source.v1") {
        return Err(Failure::Rejected);
    }
    Ok(hello)
}

fn supports(hello: &Value, capability: &str) -> bool {
    hello["capabilities"]
        .as_array()
        .is_some_and(|items| items.iter().any(|v| v == capability))
}

struct Surface {
    id: u64,
    revision: u64,
    width: u64,
    height: u64,
    scale: u64,
    touch: bool,
    enabled: bool,
    seq: u64,
}

struct Attachment {
    input: BufReader<ReadHalf<LocalStream>>,
    out: WriteHalf<LocalStream>,
    surface: Surface,
    feedback: bool,
    binary_frames: bool,
    buttons: Buttons,
}

impl Surface {
    fn parse(msg: &Value, offer: &str, touch: bool) -> Result<Self> {
        let windows = msg["windows"].as_array().ok_or(Failure::Invalid)?;
        if msg["session_id"] != offer
            || msg["type"] != "session.snapshot"
            || msg["mode"] != "extension"
            || windows.len() != 1
            || windows[0]["role"] != "desktop"
        {
            return Err(Failure::Invalid);
        }
        let w = &windows[0];
        let number = |key: &str, max| {
            w[key]
                .as_u64()
                .filter(|n| (1..=max).contains(n))
                .ok_or(Failure::Invalid)
        };
        let width = number("width", 4096)?;
        let height = number("height", 4096)?;
        let scale = w
            .get("scale")
            .unwrap_or(&json!(1))
            .as_u64()
            .filter(|n| matches!(n, 1 | 2))
            .ok_or(Failure::Invalid)?;
        let enabled = w
            .get("input_enabled")
            .unwrap_or(&Value::Bool(false))
            .as_bool()
            .ok_or(Failure::Invalid)?;
        for (key, size) in [("logical_width", width), ("logical_height", height)] {
            if !size.is_multiple_of(scale)
                || w.get(key).is_some_and(|n| n.as_u64() != Some(size / scale))
            {
                return Err(Failure::Invalid);
            }
        }
        // Legacy passive streams used the source's display ID. Never
        // authorize a pointer for a surface other than the v1 virtual ID.
        let id = number("window_id", u32::MAX as u64)?;
        if width * height > 8_000_000 || (touch && id != 1) {
            return Err(Failure::Invalid);
        }
        Ok(Self {
            id,
            scale,
            touch,
            enabled: touch && enabled,
            seq: msg
                .get("seq")
                .unwrap_or(&json!(0))
                .as_u64()
                .ok_or(Failure::Invalid)?,
            revision: number("geometry_revision", u32::MAX as u64)?,
            width,
            height,
        })
    }

    fn input_update(&mut self, msg: &Value) -> Result<()> {
        let seq = msg["seq"]
            .as_u64()
            .filter(|n| *n > self.seq)
            .ok_or(Failure::Invalid)?;
        if !self.touch {
            return Err(Failure::Invalid);
        }
        self.enabled = msg["allow_input"].as_bool().ok_or(Failure::Invalid)?;
        self.seq = seq;
        Ok(())
    }

    fn validate(&self, frame: &Value) -> Result<()> {
        if frame["type"] != "frame"
            || frame["codec"] != "h264"
            || frame["window_id"] != self.id
            || frame["geometry_revision"] != self.revision
            || frame["width"] != self.width
            || frame["height"] != self.height
            || !frame["key_frame"].is_boolean()
            || !frame["stream_id"].as_u64().is_some_and(|n| n > 0)
            || frame.get("png").is_some()
        {
            return Err(Failure::Invalid);
        }
        Ok(())
    }
}

impl Release {
    async fn once(&self) -> Result<()> {
        // Confirm release on a separate connection. Closing the media pipe
        // immediately after writing can drop the request in the local router.
        let stream = LocalStream::connect(&self.route)
            .await
            .map_err(|_| Failure::Retry)?;
        let (input, mut out) = tokio::io::split(stream);
        let mut input = BufReader::new(input);
        hello(&mut input, &mut out).await?;
        let mut body = json!({"type":"display.extension.release","version":1,"offer":self.offer});
        if let Some(id) = self.receiver_id {
            body["receiver_id"] = json!(id.to_string());
        }
        send(&mut out, body).await?;
        let reply = receive(&mut input).await?;
        if reply["type"] == "display.extension.status" {
            match reply.get("offer") {
                Some(Value::Null) => return Ok(()),
                Some(Value::String(id))
                    if id != &self.offer && super::offer_id(Some(id)).is_ok() =>
                {
                    return Ok(());
                }
                _ => (),
            }
        }
        Err(Failure::Retry)
    }

    pub async fn run(self) {
        // A short outage may outlast the first control connection. Bound both
        // a silent request and the total work, including backoff.
        let until = Instant::now() + Duration::from_secs(20);
        let mut delay = Duration::from_millis(250);
        loop {
            let attempt = until.min(Instant::now() + Duration::from_secs(2));
            match timeout_at(attempt, self.once()).await {
                Ok(Err(Failure::Retry)) | Err(_) => (),
                // A rejected/expired release must never be retried with a
                // different identity or against a different invitation.
                _ => return,
            }
            if Instant::now() + delay >= until {
                eprintln!("副屏释放请求未获确认，已停止重试。");
                return;
            }
            sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(2));
        }
    }
}

impl Driver {
    async fn deliver(&self, event: LocalMessage) -> Result<()> {
        let bytes = local_rpc::encode_ipc_message(event).map_err(|_| Failure::Invalid)?;
        timeout(Duration::from_secs(4), self.frames.send(bytes))
            .await
            .map_err(|_| Failure::Invalid)?
            .map_err(|_| Failure::Invalid)
    }

    async fn negotiate(&mut self) -> Result<Attachment> {
        let stream = LocalStream::connect(&self.route)
            .await
            .map_err(|_| Failure::Retry)?;
        let (input, mut out) = tokio::io::split(stream);
        let mut input = BufReader::new(input);
        let greeting = hello(&mut input, &mut out).await?;
        let binary_frames = local_rpc::negotiate_binary_frames(&mut input, &mut out, &greeting)
            .await
            .map_err(|_| Failure::Retry)?;
        let feedback = supports(&greeting, "video.qos")
            && supports(&greeting, "display.extension.feedback.v1");
        let fps = greeting["video_max_fps"]
            .as_u64()
            .filter(|v| *v > 0)
            .unwrap_or(60)
            .min(60);
        let mut enable = json!({"version":1,"type":"video.enable","codec":"h264","max_fps":fps});
        if feedback {
            enable["feedback"] = json!(true);
        }
        send(&mut out, enable).await?;
        let ready = receive(&mut input).await?;
        if ready["type"] != "video.ready" || ready["codec"] != "h264" {
            return Err(Failure::Invalid);
        }
        let mut attach =
            json!({"type":"display.extension.attach","version":1,"offer":self.display.offer});
        if supports(&greeting, "display.extension.mode.v1") {
            attach["width"] = json!(self.requested.width);
            attach["height"] = json!(self.requested.height);
            attach["scale"] = json!(self.requested.scale);
        }
        if supports(&greeting, "display.extension.resume.v1") {
            self.attempt += 1;
            attach["receiver_id"] = json!(self.receiver_id.to_string());
            attach["attempt"] = json!(self.attempt);
        } else if self.attempt != 0 {
            return Err(Failure::Rejected);
        }
        send(&mut out, attach).await?;
        let snapshot = receive(&mut input).await?;
        self.attached = true;
        let surface = Surface::parse(
            &snapshot,
            &self.display.offer,
            supports(&greeting, "display.extension.touch.v1"),
        )?;
        Ok(Attachment {
            buttons: Buttons::default(),
            input,
            out,
            surface,
            feedback,
            binary_frames,
        })
    }

    async fn publish_grant(&mut self, surface: &Surface) -> Result<()> {
        self.epoch += 1;
        *self.display.grant.lock_recover() = surface.enabled.then_some(Grant {
            epoch: self.epoch,
            width: surface.width,
            height: surface.height,
        });
        self.deliver(LocalMessage::Json(json!({
            "type":"display.surface", "width":surface.width, "height":surface.height,
            "scale":surface.scale,"logical_width":surface.width / surface.scale,
            "logical_height":surface.height / surface.scale,
            "input_enabled":surface.enabled, "epoch":self.epoch
        })))
        .await
    }

    async fn attach(&mut self, until: Instant) -> Result<()> {
        let mut stop = self.stop.clone();
        let mut connection = tokio::select! {
            biased;
            _ = stop.wait_for(Option::is_some) => return Ok(()),
            value = timeout_at(until.min(Instant::now() + Duration::from_secs(8)), self.negotiate()) =>
                value.map_err(|_| Failure::Retry)??,
        };
        let result = tokio::select! {
            biased;
            _ = stop.wait_for(Option::is_some) => Ok(()),
            result = self.stream(until, &mut connection) => result,
        };
        *self.display.grant.lock_recover() = None;
        // An explicit close can still release on this attachment. For broken
        // transports the source also releases on disconnect/replacement.
        if connection.surface.enabled {
            let _ = timeout(
                Duration::from_millis(250),
                connection.buttons.release(&mut connection.out),
            )
            .await;
        }
        result
    }

    async fn stream(&mut self, until: Instant, connection: &mut Attachment) -> Result<()> {
        let Attachment {
            input,
            out,
            surface,
            feedback,
            binary_frames,
            buttons,
        } = connection;
        self.publish_grant(surface).await?;
        let mut pending: VecDeque<(u64, Option<u64>)> = VecDeque::new();
        let mut active = false;
        let mut previous_stream = None;
        let mut stream_tag = 0;
        loop {
            // Do not cancel a partial record when an acknowledgement arrives.
            let read = local_rpc::read_message(input, *binary_frames);
            tokio::pin!(read);
            let mut message = loop {
                tokio::select! {
                    value = &mut read => break value.map_err(|_| Failure::Retry)?,
                    _ = sleep_until(until), if !active => return Err(Failure::Retry),
                    Some(pointer) = self.pointers.recv() => {
                        // Recheck after queueing. A reconnect or a revoke and
                        // re-grant invalidates even identical pixel coordinates.
                        if self.display.allows(&pointer) { buttons.forward(out, pointer).await?; }
                    }
                    _ = self.painted.changed() => {
                        let ticket = *self.painted.borrow_and_update();
                        let Some(index) = pending.iter().position(|(n, _)| *n == ticket) else { continue; };
                        let (_, id) = pending.drain(..=index).next_back().unwrap();
                        active = true;
                        *self.display.phase.lock_recover() = "active";
                        if let Some(id) = id {
                            send(out,json!({"version":1,"type":"video.feedback","frame_id":id})).await?;
                        }
                    }
                }
            };
            let msg = message.meta_mut();
            if msg["type"] == "error"
                && msg["version"] == 1
                && msg["session_id"] == self.display.offer
                && matches!(
                    msg["code"].as_str(),
                    Some("input_unsupported" | "accessibility_required" | "desktop_locked")
                )
            {
                // An in-flight click can lose a race with local revocation.
                surface.seq = surface.seq.max(msg["seq"].as_u64().unwrap_or(0));
                surface.enabled = false;
                *buttons = Buttons::default();
                self.publish_grant(surface).await?;
                continue;
            }
            check_response(msg)?;
            if msg["session_id"] != self.display.offer {
                return Err(Failure::Invalid);
            }
            if msg["type"] == "session.exited" {
                return Ok(());
            }
            if msg["type"] == "display.extension.input" {
                let previous = surface.enabled;
                surface.input_update(msg)?;
                if surface.enabled == previous {
                    continue;
                }
                // The Mac releases before broadcasting allow_input=false.
                // Clear local held buttons without sending unauthorized ups.
                if !surface.enabled {
                    *buttons = Buttons::default();
                }
                self.publish_grant(surface).await?;
                continue;
            }
            surface.validate(msg)?;
            surface.seq = surface.seq.max(msg["seq"].as_u64().unwrap_or(0));
            if pending.len() >= 64 {
                return Err(Failure::Invalid);
            }
            self.ticket += 1;
            let id = msg["frame_id"].as_u64().filter(|id| *feedback && *id > 0);
            pending.push_back((self.ticket, id));
            // RWP stream and frame IDs are u64. Never round them through a
            // JavaScript number, including when two IDs differ by just one.
            let stream = msg["stream_id"].as_u64();
            if previous_stream != stream {
                previous_stream = stream;
                stream_tag = self.ticket;
            }
            msg.as_object_mut().unwrap().retain(|key, _| {
                matches!(
                    key.as_str(),
                    "type"
                        | "codec"
                        | "data"
                        | "key_frame"
                        | "window_id"
                        | "geometry_revision"
                        | "width"
                        | "height"
                        | "encoded_width"
                        | "encoded_height"
                )
            });
            msg["stream_id"] = json!(stream_tag);
            msg["ticket"] = json!(self.ticket);
            self.deliver(message).await?;
        }
    }

    async fn receive_until_closed(&mut self) -> Result<()> {
        let mut until = Instant::now() + Duration::from_secs(18);
        let mut delay = Duration::from_millis(250);
        loop {
            let before = self.ticket;
            match self.attach(until).await {
                Err(Failure::Retry) => (),
                other => return other,
            }
            if self.display.phase() == "active" {
                until =
                    Instant::now() + Duration::from_secs(if self.attempt == 0 { 35 } else { 18 });
                delay = Duration::from_millis(250);
            }
            if Instant::now() + delay >= until {
                return Err(Failure::Retry);
            }
            // A retry can fail after queuing a picture but before its paint
            // acknowledgement. Retire that decoder even if the phase did not change.
            if self.ticket != before || self.display.phase() != "reconnecting" {
                *self.display.phase.lock_recover() = "reconnecting";
                self.deliver(LocalMessage::Json(json!({"type":"reconnecting"})))
                    .await?;
            }
            tokio::select! {
                _ = self.stop.wait_for(Option::is_some) => return Ok(()),
                _ = sleep(delay) => (),
            }
            delay = (delay * 2).min(Duration::from_secs(1));
        }
    }

    pub async fn run(mut self) -> Stopped {
        let result = self.receive_until_closed().await;
        let result = (*self.stop.borrow()).or_else(|| result.err().map(|_| true));
        let release = match result {
            // The source ended the session itself.
            None => false,
            // Explicit exit also cancels a pending invitation. Until the
            // first attach the source has no receiver_id bound to the offer.
            Some(false) => true,
            // An unsuccessful handshake alone must not consume an invitation.
            Some(true) => self.attached || self.attempt != 0,
        };
        Stopped {
            failed: result.unwrap_or(false),
            release: release.then(|| Release {
                route: self.route,
                offer: self.display.offer.clone(),
                receiver_id: (self.attempt != 0).then_some(self.receiver_id),
            }),
        }
    }
}
