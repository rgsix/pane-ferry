//! Bounded, generation-local input. The reader, writer and calling threads
//! never hold the same lock across I/O or a callback.
use crate::{
    video::{self, Geometry, Stream},
    wire::{Capabilities, Link},
};
use anyhow::{ensure, Context, Result};
use paneferry_protocol::{dimensions, validate_text};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, VecDeque},
    sync::{mpsc, Arc, Condvar, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    runtime::Handle,
    sync::{watch, Notify},
};
use uuid::Uuid;

const COPY_TIMEOUT: Duration = Duration::from_secs(3);
const FEEDBACK_INTERVAL: Duration = Duration::from_millis(16);
const QUEUE_LIMIT: usize = 128;

struct CopyRequest {
    id: String,
    deadline: Instant,
    reply: mpsc::SyncSender<String>,
}

#[derive(Default)]
struct State {
    active: bool,
    input_paused: bool,
    display_input: bool,
    adaptive_requested: bool,
    display_buttons: u8,
    finished: Option<bool>,
    caps: Capabilities,
    windows: HashMap<u32, Geometry>,
    streams: HashMap<u32, Stream>,
    refresh: HashMap<u32, Instant>,
    requests: VecDeque<Value>,
    copies: HashMap<u32, CopyRequest>,
    drawn: Option<u64>,
    delivered: VecDeque<(u64, u32)>,
}

fn movement(request: &Value) -> bool {
    request["type"] == "input.pointer" && request["button"] == 0
}

impl State {
    fn pointer(&mut self, window_id: u32, x: i32, y: i32, button: u8, pressed: bool) -> Result<()> {
        let w = self
            .windows
            .get(&window_id)
            .filter(|w| w.visible)
            .context("window_unavailable")?;
        ensure!(
            button <= 7 && (0..w.width as i32).contains(&x) && (0..w.height as i32).contains(&y),
            "invalid_pointer"
        );
        self.push(json!({"type":"input.pointer","window_id":window_id,"x":x,"y":y,"button":button,"pressed":pressed}))
    }

    fn display_pointer(
        &mut self,
        window_id: u32,
        x: i32,
        y: i32,
        button: u8,
        pressed: bool,
    ) -> Result<()> {
        ensure!(
            self.display_input && self.caps.has("display.extension.touch.v1"),
            "read_only"
        );
        ensure!(window_id == 1, "invalid_pointer");
        let mut buttons = self.display_buttons;
        if (1..=3).contains(&button) {
            let mask = 1 << button;
            if pressed {
                buttons |= mask;
            } else if buttons & mask == 0 {
                // An up from a gesture cancelled by a previous grant.
                return Ok(());
            } else {
                buttons &= !mask;
            }
        }
        // Leave room to release every held button under backpressure.
        ensure!(
            self.requests.len() + (buttons.count_ones() as usize) < QUEUE_LIMIT,
            "input_queue_full"
        );
        self.pointer(window_id, x, y, button, pressed)?;
        self.display_buttons = buttons;
        Ok(())
    }

    fn push(&mut self, mut request: Value) -> Result<()> {
        request["version"] = json!(1);
        if movement(&request) {
            if let Some(last) = self
                .requests
                .back_mut()
                .filter(|last| movement(last) && last["window_id"] == request["window_id"])
            {
                *last = request;
                return Ok(());
            }
        }
        ensure!(self.requests.len() < QUEUE_LIMIT, "input_queue_full");
        self.requests.push_back(request);
        Ok(())
    }

    fn invalidate(&mut self, window: u32, metadata_only: bool) {
        self.streams.remove(&window);
        self.refresh.remove(&window);
        // A preceding resize can change the layout while a later restore is
        // queued. Geometry commands do not use coordinates from the old frame.
        self.requests.retain(|r| {
            r["window_id"] != window
                || (metadata_only
                    && matches!(
                        r["type"].as_str(),
                        Some("window.configure" | "window.restore")
                    ))
        });
        self.copies.remove(&window);
        self.delivered.retain(|(_, id)| *id != window);
    }

    fn keyframe(&mut self, id: u32) -> Result<()> {
        ensure!(self.caps.has("video.keyframe"), "unsupported_capability");
        self.streams.remove(&id);
        if !self
            .refresh
            .get(&id)
            .is_some_and(|t| t.elapsed() < Duration::from_millis(500))
        {
            self.push(json!({"type":"video.keyframe","window_id":id}))?;
            self.refresh.insert(id, Instant::now());
        }
        Ok(())
    }

    fn next(&mut self) -> Option<Value> {
        while let Some(request) = self.requests.pop_front() {
            if request["type"] == "clipboard.copy" {
                let id = request["window_id"].as_u64()? as u32;
                if !self
                    .copies
                    .get(&id)
                    .is_some_and(|p| request["request_id"] == p.id && Instant::now() < p.deadline)
                {
                    continue;
                }
            }
            if request["type"] == "window.configure" && request["adaptive"] == true {
                self.adaptive_requested = true;
            }
            return Some(request);
        }
        None
    }
}

#[derive(Default)]
pub(crate) struct Controls {
    state: Mutex<State>,
    wake: Notify,
    pub stop: watch::Sender<bool>,
    done: Condvar,
}

impl Controls {
    pub fn activate(
        &self,
        caps: Capabilities,
        windows: HashMap<u32, Geometry>,
        display_input: bool,
    ) {
        *self.state.lock().unwrap() = State {
            active: true,
            caps,
            windows,
            display_input,
            ..State::default()
        };
    }

    pub fn display_input(&self, enabled: bool) {
        let mut state = self.state.lock().unwrap();
        state.display_input = enabled;
        if !enabled {
            // The source already lifted all buttons when it revoked access.
            state.display_buttons = 0;
            state.requests.retain(|r| r["type"] != "input.pointer");
        }
    }

    pub fn disconnect(&self) {
        // Never replay input, confirmations or clipboard requests on a redial.
        *self.state.lock().unwrap() = State::default();
    }

    pub fn finish(&self, ok: bool) {
        self.state.lock().unwrap().finished = Some(ok);
        self.done.notify_all();
    }

    pub fn window(&self, event: &Value) -> Result<bool> {
        let mut state = self.state.lock().unwrap();
        let id = event["window_id"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .context("invalid_protocol")?;
        if event["type"] == "window.destroyed" {
            state.invalidate(id, false);
            return Ok(state.windows.remove(&id).is_some());
        }
        let next = Geometry::parse(event)?;
        if event["type"] == "window.metadata" {
            let Some(old) = state.windows.get(&id) else {
                return Ok(false);
            };
            if next.geometry_revision < old.geometry_revision {
                return Ok(false);
            }
            if *old == next {
                return Ok(true);
            }
        }
        ensure!(
            state.windows.contains_key(&id) || state.windows.len() < 128,
            "invalid_protocol"
        );
        state.invalidate(id, event["type"] == "window.metadata");
        state.windows.insert(id, next);
        Ok(true)
    }

    pub fn adaptive_event(&self, event: &Value, last_seq: &mut u64) -> Result<Option<Value>> {
        let state = self.state.lock().unwrap();
        if !state.adaptive_requested || !state.caps.adaptive_window() {
            return Ok(None);
        }
        let id = event["window_id"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .context("invalid_protocol")?;
        let seq = event["seq"]
            .as_u64()
            .filter(|s| s > last_seq)
            .context("invalid_protocol")?;
        ensure!(
            matches!(
                event["state"].as_str(),
                Some("active" | "restored" | "paused_local" | "unsupported_fullscreen")
            ),
            "invalid_protocol"
        );
        *last_seq = seq;
        Ok(state.windows.contains_key(&id).then(|| {
            json!({
                "type":"window.adaptive.state","window_id":id,"state":event["state"],
                "session_id":event["session_id"],"seq":seq
            })
        }))
    }

    pub fn frame(&self, meta: &Value, payload: &[u8]) -> Result<bool> {
        let id = meta["window_id"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .context("invalid_video")?;
        let (window, prior) = {
            let state = self.state.lock().unwrap();
            let Some(window) = state.windows.get(&id) else {
                return Ok(false);
            };
            (*window, state.streams.get(&id).copied())
        };
        let result = video::validate(meta, payload, window, prior);
        let mut state = self.state.lock().unwrap();
        if self.stop_requested() || (prior.is_some() && !state.streams.contains_key(&id)) {
            return Ok(false);
        }
        let Ok(stream) = result else {
            // A broken GOP invalidates only this window. An old publisher
            // without refresh support cannot safely continue the session.
            state
                .keyframe(id)
                .map_err(|_| anyhow::anyhow!("invalid_video"))?;
            self.wake.notify_one();
            return Ok(false);
        };
        state.streams.insert(id, stream);
        state.refresh.remove(&id);
        if let Some(frame) = meta["frame_id"].as_u64().filter(|_| state.caps.feedback) {
            if state.delivered.len() == 128 {
                state.delivered.pop_front();
            }
            state.delivered.push_back((frame, id));
        }
        Ok(true)
    }

    pub fn authorization(&self, status: &Value) {
        let mut state = self.state.lock().unwrap();
        state.input_paused = status != "ready";
        if state.input_paused {
            state.requests.retain(|r| {
                matches!(
                    r["type"].as_str(),
                    Some("video.keyframe" | "window.restore")
                )
            });
            state.copies.clear();
        }
    }

    pub fn copy_result(&self, event: &Value) {
        let mut state = self.state.lock().unwrap();
        let id = event["window_id"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok());
        if event["type"] == "error" {
            if let Some(id) = id {
                state.copies.remove(&id);
            } else {
                state.copies.clear();
            }
            return;
        }
        let Some(id) = id else {
            return;
        };
        if !state
            .copies
            .get(&id)
            .is_some_and(|p| event["request_id"] == p.id)
        {
            return;
        }
        if let Some(p) = state.copies.remove(&id) {
            if let Some(text) = event["text"]
                .as_str()
                .filter(|s| Instant::now() < p.deadline && validate_text(s).is_ok())
            {
                let _ = p.reply.send(text.to_owned());
            }
        }
    }

    pub fn stop_requested(&self) -> bool {
        *self.stop.borrow()
    }

    async fn next(&self, feedback_at: Instant) -> Option<Value> {
        loop {
            let delay = {
                let mut state = self.state.lock().unwrap();
                if state.drawn.is_some() && Instant::now() >= feedback_at {
                    return Some(
                        json!({"version":1,"type":"video.feedback","frame_id":state.drawn.take()}),
                    );
                }
                if let Some(request) = state.next() {
                    return Some(request);
                }
                if self.stop_requested() && state.drawn.is_none() {
                    return None;
                }
                state.drawn.is_some()
            };
            tokio::select! {
                _ = self.wake.notified() => {},
                _ = tokio::time::sleep_until(feedback_at.into()), if delay => {},
            }
        }
    }

    pub async fn write(&self, link: &Link) -> Result<()> {
        let mut feedback_at = Instant::now();
        while let Some(request) = self.next(feedback_at).await {
            link.channel.send(&request).await?;
            if request["type"] == "video.feedback" {
                feedback_at = Instant::now() + FEEDBACK_INTERVAL;
            }
        }
        Ok(())
    }
}

pub(crate) struct SessionHandle {
    pub controls: Arc<Controls>,
    // Keep the executor alive if a caller drops the client before its sessions.
    pub _runtime: Arc<crate::Executor>,
}

impl SessionHandle {
    fn update<T>(&self, op: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
        let mut state = self.controls.state.lock().unwrap();
        ensure!(
            state.active && !self.controls.stop_requested(),
            "session_inactive"
        );
        let result = op(&mut state)?;
        self.controls.wake.notify_one();
        Ok(result)
    }

    fn ack(&self, frame: u64) -> Result<()> {
        ensure!(frame > 0, "invalid_frame");
        self.update(|s| {
            if let Some(index) = s.delivered.iter().position(|(f, _)| *f == frame) {
                s.delivered.drain(..=index);
                s.drawn = Some(frame);
            }
            Ok(())
        })
    }

    fn stop(&self) {
        self.controls.stop.send_replace(true);
        self.controls.wake.notify_one();
    }

    fn close(&self) -> Result<()> {
        self.stop();
        // A reentrant callback cannot wait on the task delivering that callback.
        if Handle::try_current().is_ok() {
            return Ok(());
        }
        let state = self.controls.state.lock().unwrap();
        let (state, _) = self
            .controls
            .done
            .wait_timeout_while(state, Duration::from_secs(16), |s| s.finished.is_none())
            .unwrap();
        ensure!(state.finished == Some(true), "close_failed");
        Ok(())
    }
}

impl Drop for SessionHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct WindowSession(pub(crate) SessionHandle);
pub struct DisplayExtensionSession(pub(crate) SessionHandle);

impl DisplayExtensionSession {
    pub fn send_pointer(
        &self,
        window_id: u32,
        x: i32,
        y: i32,
        button: u8,
        pressed: bool,
    ) -> Result<()> {
        self.0
            .update(|s| s.display_pointer(window_id, x, y, button, pressed))
    }

    pub fn ack_frame(&self, frame_id: u64) -> Result<()> {
        self.0.ack(frame_id)
    }
    pub fn release(&self) -> Result<()> {
        self.0.close()
    }
}

impl WindowSession {
    fn input<T>(
        &self,
        id: u32,
        visible: bool,
        op: impl FnOnce(&mut State) -> Result<T>,
    ) -> Result<T> {
        self.0.update(|s| {
            ensure!(
                s.windows.get(&id).is_some_and(|w| !visible || w.visible),
                "window_unavailable"
            );
            ensure!(!s.input_paused, "input_unavailable");
            op(s)
        })
    }

    pub fn send_pointer(
        &self,
        window_id: u32,
        x: i32,
        y: i32,
        button: u8,
        pressed: bool,
    ) -> Result<()> {
        self.input(window_id, true, |s| {
            s.pointer(window_id, x, y, button, pressed)
        })
    }

    pub fn send_key(
        &self,
        window_id: u32,
        keysym: u32,
        logical_key: &str,
        pressed: bool,
    ) -> Result<()> {
        self.input(window_id, true, |s| {
            if s.caps.has("input.key.logical") {
                ensure!(logical_key.len() <= 32 && paneferry_protocol::identifier(logical_key), "invalid_key");
                s.push(json!({"type":"input.key.logical","window_id":window_id,"key":logical_key,"pressed":pressed}))
            } else {
                ensure!(keysym != 0, "invalid_key");
                s.push(json!({"type":"input.key","window_id":window_id,"keysym":keysym,"pressed":pressed}))
            }
        })
    }

    pub fn commit_text(&self, window_id: u32, text: &str) -> Result<()> {
        validate_text(text)?;
        self.input(window_id, true, |s| {
            ensure!(s.caps.has("input.text.commit"), "unsupported_capability");
            s.push(json!({"type":"input.text.commit","window_id":window_id,"text":text}))
        })
    }

    pub fn configure_window(&self, window_id: u32, width: u32, height: u32) -> Result<()> {
        self.resize(window_id, width, height, false, false)
    }

    pub fn resize(
        &self,
        window_id: u32,
        width: u32,
        height: u32,
        adaptive: bool,
        force: bool,
    ) -> Result<()> {
        dimensions(width, height)?;
        ensure!(!force || adaptive, "invalid_request");
        self.input(window_id, true, |s| {
            ensure!(!adaptive || !s.caps.fixed_surface, "input_unsupported");
            let mut request = json!({"type":"window.configure","window_id":window_id,"width":width,"height":height});
            if adaptive && s.caps.adaptive_window() {
                request["adaptive"] = json!(true);
                request["force"] = json!(force);
            }
            s.push(request)
        })
    }

    pub fn restore_window(&self, window_id: Option<u32>) -> Result<()> {
        self.0.update(|s| {
            ensure!(s.caps.adaptive_window(), "unsupported_capability");
            let mut request = json!({"type":"window.restore"});
            if let Some(id) = window_id {
                ensure!(s.windows.contains_key(&id), "window_unavailable");
                request["window_id"] = json!(id);
            }
            s.push(request)
        })
    }

    pub fn focus_window(&self, window_id: u32) -> Result<()> {
        self.focus(window_id, false)
    }

    pub fn focus(&self, window_id: u32, activate: bool) -> Result<()> {
        self.input(window_id, false, |s| {
            let mut request = json!({"type":"window.focus","window_id":window_id});
            if activate && s.caps.concurrent_window() {
                request["activate"] = json!(true);
            }
            s.push(request)
        })
    }

    pub fn ack_frame(&self, frame_id: u64) -> Result<()> {
        self.0.ack(frame_id)
    }

    pub fn request_keyframe(&self, window_id: u32) -> Result<()> {
        self.0.update(|s| {
            ensure!(
                s.windows.get(&window_id).is_some_and(|w| w.visible),
                "window_unavailable"
            );
            s.keyframe(window_id)
        })
    }

    pub fn copy_clipboard(&self, window_id: u32) -> Result<String> {
        ensure!(Handle::try_current().is_err(), "io_thread_required");
        let (reply, receiver) = mpsc::sync_channel(1);
        let id = Uuid::new_v4().to_string();
        let deadline = Instant::now() + COPY_TIMEOUT;
        self.input(window_id, true, |s| {
            ensure!(
                !s.caps.has("clipboard.remote-only"),
                "clipboard_remote_only"
            );
            ensure!(!s.copies.contains_key(&window_id), "copy_pending");
            s.push(json!({"type":"clipboard.copy","window_id":window_id,"request_id":id}))?;
            s.copies.insert(
                window_id,
                CopyRequest {
                    id: id.clone(),
                    deadline,
                    reply,
                },
            );
            Ok(())
        })?;
        let result = receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()));
        let mut state = self.0.controls.state.lock().unwrap();
        if state.copies.get(&window_id).is_some_and(|c| c.id == id) {
            state.copies.remove(&window_id);
        }
        result.map_err(|e| match e {
            mpsc::RecvTimeoutError::Timeout => anyhow::anyhow!("clipboard_timeout"),
            mpsc::RecvTimeoutError::Disconnected => anyhow::anyhow!("clipboard_copy_failed"),
        })
    }

    pub fn paste_clipboard(&self, window_id: u32, text: &str) -> Result<()> {
        validate_text(text)?;
        self.input(window_id, true, |s| {
            ensure!(
                !s.caps.has("clipboard.remote-only"),
                "clipboard_remote_only"
            );
            s.push(json!({"type":"clipboard.paste","window_id":window_id,"text":text}))
        })
    }

    pub fn detach(&self) -> Result<()> {
        self.0.close()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_revocation_clears_held_and_queued_buttons_and_keeps_feedback() -> Result<()> {
        let controls = Controls::default();
        let mut caps = Capabilities::default();
        caps.names.insert("display.extension.touch.v1".into());
        let window = Geometry::parse(
            &json!({"window_id":1,"geometry_revision":1,"width":800,"height":600}),
        )?;
        controls.activate(caps, HashMap::from([(1, window)]), true);
        {
            let mut s = controls.state.lock().unwrap();
            s.drawn = Some(12);
            s.display_pointer(1, 20, 20, 1, true)?;
            s.display_pointer(1, 21, 21, 0, false)?;
        }
        controls.display_input(false);
        controls.display_input(true);
        let mut state = controls.state.lock().unwrap();
        state.display_pointer(1, 21, 21, 1, false)?;
        assert!(state.next().is_none());
        assert_eq!(state.drawn, Some(12));
        state.display_pointer(1, 1, 1, 1, true)?;
        for _ in 2..QUEUE_LIMIT {
            state.display_pointer(1, 1, 1, 4, true)?;
        }
        assert!(state.display_pointer(1, 1, 1, 4, true).is_err());
        state.display_pointer(1, 1, 1, 1, false)?;
        assert_eq!(state.requests.len(), QUEUE_LIMIT);
        Ok(())
    }

    #[test]
    fn adaptive_events_require_opt_in_current_window_and_increasing_sequence() -> Result<()> {
        let controls = Controls::default();
        let mut seq = 1;
        let mut event =
            json!({"window_id":4,"state":"paused_local","seq":2,"unexpected":"private"});
        let mut state = controls.state.lock().unwrap();
        state
            .caps
            .names
            .insert(paneferry_protocol::ADAPTIVE_WINDOW.into());
        state.push(json!({"type":"window.configure","window_id":4,"adaptive":true}))?;
        state.push(json!({"type":"window.restore","window_id":4}))?;
        drop(state);
        assert!(controls.adaptive_event(&event, &mut seq)?.is_none());
        let window = json!({"type":"window.created","window_id":4,"geometry_revision":1,"width":1280,"height":960});
        controls
            .state
            .lock()
            .unwrap()
            .windows
            .insert(4, Geometry::parse(&window)?);
        controls.state.lock().unwrap().next();
        let filtered = controls.adaptive_event(&event, &mut seq)?.unwrap();
        assert!(filtered.get("unexpected").is_none());
        assert!(controls.adaptive_event(&event, &mut seq).is_err());
        event["seq"] = json!(3);
        event["state"] = json!("invalid");
        assert!(controls.adaptive_event(&event, &mut seq).is_err());
        controls.window(&json!({"type":"window.metadata","window_id":4,"geometry_revision":2,"width":640,"height":480}))?;
        assert_eq!(
            controls.state.lock().unwrap().next().unwrap()["type"],
            "window.restore"
        );
        controls.window(&json!({"type":"window.destroyed","window_id":4}))?;
        event["state"] = json!("active");
        assert!(controls.adaptive_event(&event, &mut seq)?.is_none());
        Ok(())
    }

    #[test]
    fn motion_merges_only_across_consecutive_unsent_moves_on_one_window() -> Result<()> {
        let mut state = State::default();
        for (window_id, x, button) in [
            (1, 1, 0),
            (1, 2, 0),
            (1, 3, 1),
            (1, 4, 0),
            (2, 5, 0),
            (2, 6, 0),
            (2, 7, 4),
            (2, 8, 0),
        ] {
            state.push(
                json!({"type":"input.pointer","button":button,"window_id":window_id,"x":x}),
            )?;
        }
        let xs: Vec<_> = state
            .requests
            .iter()
            .map(|v| v["x"].as_u64().unwrap())
            .collect();
        assert_eq!(xs, [2, 3, 4, 6, 7, 8]);
        for _ in state.requests.len()..QUEUE_LIMIT {
            state.push(json!({"type":"window.focus","window_id":1}))?;
        }
        assert!(state
            .push(json!({"type":"window.focus","window_id":2}))
            .is_err());
        Ok(())
    }

    #[test]
    fn input_permission_pause_and_disconnect_discard_queued_actions() -> Result<()> {
        let controls = Controls::default();
        let mut state = controls.state.lock().unwrap();
        state.push(json!({"type":"input.key"}))?;
        state.push(json!({"type":"video.keyframe","window_id":1}))?;
        drop(state);
        controls.authorization(&json!("paused"));
        controls.authorization(&json!("ready"));
        let mut state = controls.state.lock().unwrap();
        assert_eq!(state.next().unwrap()["type"], "video.keyframe");
        assert!(state.next().is_none());
        state.push(json!({"type":"window.focus","window_id":1}))?;
        drop(state);
        controls.disconnect();
        assert!(controls.state.lock().unwrap().next().is_none());
        Ok(())
    }
}
