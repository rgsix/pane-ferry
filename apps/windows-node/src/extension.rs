//! One local grant, one authenticated peer, one output outside the normal
//! session catalogue. The network service injects peer_id on the publisher pipe.
use super::*;
use anyhow::Context;
use paneferry_backend_windows::{
    extension::{select, Backend, Display, Mode, Output},
    Input,
};
use serde::Deserialize;
use std::collections::HashSet;
use uuid::Uuid;

const UNAVAILABLE: &str = "display_extension_unavailable";
const EXPIRED: &str = "session_expired";
pub(super) fn unavailable_hint(outputs: &[Output]) -> &'static str {
    if select(outputs, |_| true).is_some() {
        "虚拟屏正在使用中。请先结束该屏幕上的桌面共享、屏幕扩展或并发隔离。"
    } else if outputs.iter().any(|d| d.backend == Backend::Virtual) {
        "请将虚拟显示器设为非主屏，并在 Windows 显示设置中选择「扩展这些显示器」。"
    } else {
        "未检测到虚拟显示器驱动。请安装 Parsec Virtual Display Driver（微软签名、免重启，不占用现有显示器），安装后即可创建独立虚拟副屏和双人并发隔离屏。"
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
pub(super) enum Command {
    #[serde(rename = "display.extension.local", alias = "display.extension.status")]
    Local { peer_id: Option<String> },
    #[serde(rename = "display.extension.shutdown")]
    Shutdown {},
    #[serde(rename = "display.extension.offer")]
    Offer {
        peer_id: String,
        #[serde(default)]
        allow_input: bool,
    },
    #[serde(rename = "display.extension.input")]
    Input {
        peer_id: String,
        offer: String,
        allow_input: bool,
    },
    #[serde(rename = "display.extension.stop")]
    Stop {
        peer_id: Option<String>,
        offer: Option<String>,
    },
    #[serde(rename = "display.extension.query")]
    Query { peer_id: String },
    #[serde(rename = "display.extension.attach")]
    Attach {
        peer_id: String,
        offer: String,
        receiver_id: Option<String>,
        attempt: Option<u64>,
        width: Option<u64>,
        height: Option<u64>,
        scale: Option<u32>,
    },
    #[serde(rename = "display.extension.release")]
    Release {
        peer_id: String,
        offer: String,
        receiver_id: Option<String>,
    },
}

fn uuid(id: &str) -> Result<Uuid> {
    Uuid::parse_str(id)
        .ok()
        .filter(|v| v.to_string() == id)
        .context("invalid_request")
}

#[derive(Debug, Clone, Copy)]
struct Receiver {
    id: Uuid,
    attempt: u64,
}

impl Receiver {
    fn parse(id: Option<&str>, attempt: Option<u64>) -> Result<Option<Self>> {
        match (id, attempt) {
            (None, None) => Ok(None),
            (Some(id), Some(n)) if n > 0 => Ok(Some(Self {
                id: uuid(id)?,
                attempt: n,
            })),
            _ => bail!("invalid_request"),
        }
    }
}

struct Owner {
    client: Uuid,
    notices: watch::Sender<Notice>,
    modern: bool,
    ready: bool,
}

pub(super) struct Offer {
    id: String,
    peer: Uuid,
    // Static virtual outputs are reserved at offer time. Dynamic offers own
    // no monitor until an authenticated receiver actually attaches.
    selected: Option<Output>,
    display: Option<Display>,
    mode: Option<Mode>,
    receiver: Option<Receiver>,
    owner: Option<Owner>,
    deadline: Option<Instant>,
    allow_input: bool,
    held: [bool; 3],
}

fn add_mode(value: &mut Value, output: &Output) {
    let mode = output.mode();
    value["width"] = json!(mode.width);
    value["height"] = json!(mode.height);
    value["scale"] = json!(mode.scale);
    value["logical_width"] = json!(mode.width / mode.scale);
    value["logical_height"] = json!(mode.height / mode.scale);
    value["dpi"] = json!(output.dpi);
}

impl Offer {
    fn matches(&self, peer: Uuid, id: &str) -> bool {
        self.peer == peer && self.id == id
    }
    fn owns(&self, client: Uuid) -> bool {
        self.owner.as_ref().is_some_and(|o| o.client == client)
    }
    fn output(&self) -> Option<&Output> {
        self.display
            .as_ref()
            .map(|d| &d.output)
            .or(self.selected.as_ref())
    }
    fn release_buttons(&mut self, system: &mut dyn WindowSystem) {
        let held = std::mem::take(&mut self.held);
        let Some(output) = self.output() else { return };
        for (index, held) in held.into_iter().enumerate() {
            if held {
                let _ = system.extension_pointer(
                    output,
                    Input::Pointer {
                        x: 0,
                        y: 0,
                        button: index as u8 + 1,
                        pressed: false,
                    },
                );
            }
        }
    }
    fn grant(&mut self, system: &mut dyn WindowSystem, allow: bool) -> Result<()> {
        if allow == self.allow_input {
            return Ok(());
        }
        if allow {
            if let Some(output) = self.output() {
                system.check_output(output)?;
            }
        } else {
            self.release_buttons(system);
        }
        self.allow_input = allow;
        if let Some(owner) = self.owner.as_ref().filter(|o| o.modern && o.ready) {
            owner.notices.send_replace(Notice::Input(allow));
        }
        Ok(())
    }
    fn pointer(
        &mut self,
        system: &mut dyn WindowSystem,
        client: Uuid,
        request: Request,
    ) -> Result<()> {
        ensure!(
            self.allow_input && self.owns(client) && self.owner.as_ref().is_some_and(|o| o.ready),
            "input_unsupported"
        );
        let (window, input) = request.input()?;
        ensure!(window == 1, "invalid_request");
        let Input::Pointer {
            x,
            y,
            button,
            pressed,
        } = input
        else {
            bail!("input_unsupported")
        };
        if (1..=3).contains(&button) && !pressed && !self.held[button as usize - 1] {
            return Ok(());
        }
        let output = self.output().context(UNAVAILABLE)?;
        system.check_output(output)?;
        system.extension_pointer(
            output,
            Input::Pointer {
                x: x.clamp(0, output.bounds.width as i32 - 1),
                y: y.clamp(0, output.bounds.height as i32 - 1),
                button,
                pressed,
            },
        )?;
        if (1..=3).contains(&button) {
            self.held[button as usize - 1] = pressed;
        }
        Ok(())
    }

    fn claim(
        &mut self,
        system: &mut dyn WindowSystem,
        owner: Owner,
        receiver: Option<Receiver>,
        mode: Mode,
        excluded: &HashSet<String>,
    ) -> Result<Option<watch::Sender<Notice>>> {
        if let Some(last) = self.receiver {
            ensure!(
                receiver.is_some_and(|r| r.id == last.id && r.attempt > last.attempt),
                "session_controlled"
            );
        } else {
            ensure!(self.owner.is_none(), "session_controlled");
        }
        if self.display.is_none() {
            let mode = self.mode.unwrap_or(mode);
            let display = match &self.selected {
                Some(output) => system.activate_extension(output, mode)?,
                None => system.plug_virtual_display(Some(mode), excluded)?,
            };
            let output = &display.output;
            ensure!(
                output.backend == Backend::Virtual
                    && !output.primary
                    && self.selected.as_ref().map_or_else(
                        || !excluded.contains(&output.target.id),
                        |selected| output.same_device(selected),
                    )
                    && Mode::supported(output.bounds.width, output.bounds.height),
                UNAVAILABLE
            );
            self.mode = Some(mode);
            self.display = Some(display);
        }
        system.check_output(self.output().context(UNAVAILABLE)?)?;
        self.release_buttons(system);
        self.receiver = receiver;
        self.deadline = Some(Instant::now() + Duration::from_secs(10));
        Ok(self.owner.replace(owner).map(|previous| {
            previous.notices.send_replace(Notice::Replaced);
            previous.notices
        }))
    }
}

impl State {
    fn reserved_outputs(&self) -> impl Iterator<Item = &Output> {
        self.isolation
            .output()
            .into_iter()
            .chain(self.extension.as_ref().and_then(Offer::output))
    }
    pub(super) fn reserved(&self, monitor: &str) -> bool {
        self.reserved_outputs().any(|d| d.target.id == monitor)
    }
    pub(super) fn excluded_ids(&self) -> HashSet<String> {
        self.reserved_outputs()
            .map(|d| d.target.id.clone())
            .chain(
                self.sessions
                    .values()
                    .filter(|s| s.controller.is_some())
                    .filter_map(|s| s.target.monitor.clone()),
            )
            .collect()
    }
    pub(super) fn spare<'a>(&self, outputs: &'a [Output]) -> Option<&'a Output> {
        let excluded = self.excluded_ids();
        select(outputs, |d| !excluded.contains(&d.target.id))
    }
    pub(super) fn stop_extension(&mut self, system: &mut dyn WindowSystem) {
        if let Some(mut offer) = self.extension.take() {
            offer.release_buttons(system);
            if let Some(owner) = offer.owner.take() {
                owner.notices.send_replace(Notice::Exit);
            }
            // Drop the display once, including when the last client was offline.
        }
    }
    pub(super) fn maintain_extension(
        &mut self,
        system: &mut dyn WindowSystem,
        now: Instant,
        check: bool,
    ) {
        if let Some(offer) = &self.extension {
            let expired = offer.deadline.is_some_and(|t| t <= now);
            // Even a pending dynamic offer must be revoked on desktop lock.
            let invalid = check
                && !system.outputs().is_ok_and(|outputs| {
                    offer.output().is_none_or(|output| {
                        select(&outputs, |d| {
                            d.same_device(output)
                                && d.bounds == output.bounds
                                && d.target.handle == output.target.handle
                                && d.dpi == output.dpi
                        })
                        .is_some()
                    })
                });
            if expired || invalid {
                self.stop_extension(system);
            }
        }
    }
    fn status(&self, peer: Option<Uuid>, local: bool, now: Instant) -> Value {
        let mut value = json!({"type":"display.extension.status","offer":null,"allow_input":false});
        if local {
            value["state"] = json!("idle");
            value["peer_id"] = json!(peer.map(|p| p.to_string()));
            value["display_backend"] = Value::Null;
        }
        let Some(o) = &self.extension else {
            return value;
        };
        if peer.is_some_and(|id| id != o.peer) {
            if local {
                value["state"] = json!("busy");
            }
            return value;
        }
        value["offer"] = json!(o.id);
        value["allow_input"] = json!(o.allow_input);
        if let Some(display) = &o.display {
            add_mode(&mut value, &display.output);
        }
        let phase = if let Some(owner) = &o.owner {
            if owner.ready {
                "active"
            } else {
                "connecting"
            }
        } else if o.mode.is_some() {
            "reconnecting"
        } else {
            let left = o.deadline.unwrap().saturating_duration_since(now);
            value["pending_ms"] = json!(left.as_nanos().div_ceil(1_000_000).min(120_000) as u32);
            "pending"
        };
        if local {
            value["peer_id"] = json!(o.peer.to_string());
            value["state"] = json!(phase);
            value["display_backend"] = json!(Backend::Virtual);
            if let Some(output) = o.output() {
                value["display_name"] = json!(output.target.name);
            }
        }
        value
    }

    fn command(
        &mut self,
        system: &mut dyn WindowSystem,
        cmd: Command,
        local: bool,
        client: Option<Uuid>,
    ) -> Result<Value> {
        let remote = matches!(
            cmd,
            Command::Query { .. } | Command::Release { .. } | Command::Attach { .. }
        );
        ensure!(local != remote, "invalid_request");
        let now = Instant::now();
        self.maintain_extension(system, now, false);
        let offered = matches!(cmd, Command::Offer { .. });
        let peer = match cmd {
            Command::Local { peer_id } => peer_id.as_deref().map(uuid).transpose()?,
            Command::Query { peer_id } => Some(uuid(&peer_id)?),
            Command::Offer {
                peer_id,
                allow_input,
            } => {
                let peer = uuid(&peer_id)?;
                if let Some(o) = &self.extension {
                    ensure!(o.peer == peer, "session_controlled");
                } else {
                    let outputs = system.outputs()?;
                    let selected = if system.dynamic_virtual_display_available() {
                        None
                    } else {
                        let output = self.spare(&outputs).context(UNAVAILABLE)?;
                        system.check_output(output)?;
                        Some(output.clone())
                    };
                    self.extension = Some(Offer {
                        id: Uuid::new_v4().to_string(),
                        peer,
                        selected,
                        display: None,
                        mode: None,
                        receiver: None,
                        owner: None,
                        allow_input,
                        deadline: Some(now + Duration::from_secs(120)),
                        held: [false; 3],
                    });
                }
                Some(peer)
            }
            Command::Input {
                peer_id,
                offer,
                allow_input,
            } => {
                let peer = uuid(&peer_id)?;
                self.extension
                    .as_mut()
                    .filter(|o| o.matches(peer, &offer))
                    .context(EXPIRED)?
                    .grant(system, allow_input)?;
                Some(peer)
            }
            Command::Stop { peer_id, offer } => {
                let peer = peer_id.as_deref().map(uuid).transpose()?;
                ensure!(peer.is_some() == offer.is_some(), "invalid_request");
                if let (Some(peer), Some(offer), Some(o)) = (peer, offer, &self.extension) {
                    ensure!(o.matches(peer, &offer), EXPIRED);
                }
                self.stop_extension(system);
                peer
            }
            Command::Release {
                peer_id,
                offer,
                receiver_id,
            } => {
                let peer = uuid(&peer_id)?;
                let receiver = receiver_id.as_deref().map(uuid).transpose()?;
                let o = self.extension.as_ref().context(EXPIRED)?;
                ensure!(
                    o.matches(peer, &offer)
                        && o.receiver.map(|r| r.id) == receiver
                        && client.is_none_or(|c| o.owns(c)),
                    EXPIRED
                );
                self.stop_extension(system);
                Some(peer)
            }
            Command::Shutdown {} => {
                self.stop_extension(system);
                return Ok(json!({"type":"display.extension.stopped"}));
            }
            Command::Attach { .. } => bail!("invalid_request"),
        };
        let mut value = self.status(peer, local, now);
        if offered {
            value["type"] = json!("display.extension.offered");
        }
        if local && self.extension.is_none() {
            let outputs = system.outputs().unwrap_or_default();
            if system.dynamic_virtual_display_available() {
                value["display_backend"] = json!(Backend::Virtual);
            } else if let Some(spare) = self.spare(&outputs) {
                value["display_backend"] = json!(spare.backend);
                value["display_name"] = json!(spare.target.name);
            } else {
                value["unavailable_reason"] = json!(UNAVAILABLE);
                value["display_extension_hint"] = json!(unavailable_hint(&outputs));
            }
        }
        Ok(value)
    }
}

impl Client {
    pub(super) fn extension_disconnect(&mut self) {
        // Release before joining the WGC worker. Keep the owner until detach
        // finishes so the next capture still waits for its exclusive lease.
        {
            let mut state = self.state.lock().unwrap();
            if let Some(o) = state.extension.as_mut().filter(|o| o.owns(self.id)) {
                o.release_buttons(self.system.as_mut());
            }
        }
        self.system.detach();
        let mut state = self.state.lock().unwrap();
        if let Some(o) = state.extension.as_mut().filter(|o| o.owns(self.id)) {
            o.owner = None;
            // Retain the grant for authenticated retries. A newer attempt
            // re-creates a dynamic monitor with the original mode.
            if o.selected.is_none() {
                o.display = None;
            }
            o.deadline = Some(Instant::now() + Duration::from_secs(20));
        }
    }
    pub(super) fn extension_input(&mut self, request: Request) -> Result<()> {
        self.state
            .lock()
            .unwrap()
            .extension
            .as_mut()
            .context(EXPIRED)?
            .pointer(self.system.as_mut(), self.id, request)
    }
    pub(super) fn extension_live(&mut self) -> Result<bool> {
        let mut state = self.state.lock().unwrap();
        let Some(o) = state.extension.as_ref().filter(|o| o.owns(self.id)) else {
            return Ok(false);
        };
        if self
            .system
            .check_output(o.output().context(UNAVAILABLE)?)
            .is_err()
        {
            state.stop_extension(self.system.as_mut());
            return Ok(false);
        }
        Ok(true)
    }
    pub(super) async fn display_command<W: AsyncWrite + Unpin>(
        &mut self,
        write: &mut W,
        cmd: Command,
        local: bool,
    ) -> Result<()> {
        let Command::Attach {
            peer_id,
            offer,
            receiver_id,
            attempt,
            width,
            height,
            scale,
        } = cmd
        else {
            let status = self.state.lock().unwrap().command(
                self.system.as_mut(),
                cmd,
                local,
                self.extension.then_some(self.id),
            )?;
            if !self.extension {
                self.send(write, status).await?;
            }
            return Ok(());
        };
        ensure!(
            !local && self.session.is_none() && self.video,
            "invalid_request"
        );
        let peer = uuid(&peer_id)?;
        let receiver = Receiver::parse(receiver_id.as_deref(), attempt)?;
        let modern = width.is_some() || height.is_some() || scale.is_some();
        let mode = Mode::requested(
            width.unwrap_or(1920),
            height.unwrap_or(1080),
            scale.unwrap_or(1),
        )
        .context("invalid_request")?;
        let (tx, rx) = watch::channel(Notice::Input(false));
        let (previous, target) = {
            let mut state = self.state.lock().unwrap();
            state.maintain_extension(self.system.as_mut(), Instant::now(), false);
            let excluded = state.excluded_ids();
            let o = state
                .extension
                .as_mut()
                .filter(|o| o.matches(peer, &offer))
                .context(EXPIRED)?;
            let owner = Owner {
                client: self.id,
                notices: tx,
                modern,
                ready: false,
            };
            match o.claim(self.system.as_mut(), owner, receiver, mode, &excluded) {
                Ok(previous) => (previous, o.output().context(UNAVAILABLE)?.target.clone()),
                Err(e) => {
                    if public_error(&e) != "session_controlled" {
                        state.stop_extension(self.system.as_mut());
                    }
                    return Err(e);
                }
            }
        };
        // Native capture leases are exclusive. Wait for the previous Client's
        // Drop to join its WGC worker, without holding the publisher mutex.
        self.notices = Some(rx);
        self.extension = true;
        let result = async {
            if let Some(previous) = previous {
                tokio::time::timeout(Duration::from_secs(6),previous.closed()).await?;
            }
            ensure!(self.extension_live()?,EXPIRED);
            self.system.attach(&target,self.fps)?;
            let geometry = self.system.geometry(&target)?;
            let mut window = json!({"window_id":1,"title":"屏幕扩展","role":"desktop","surface_type":"desktop",
                "geometry_revision":1,"visible":true,"parent_id":null});
            {
                let mut state = self.state.lock().unwrap();
                let o = state.extension.as_mut().filter(|o|o.owns(self.id)).context(EXPIRED)?;
                let output = o.output().context(UNAVAILABLE)?;
                self.system.check_output(output)?;
                ensure!(geometry.visible && geometry.width == output.bounds.width && geometry.height == output.bounds.height,UNAVAILABLE);
                add_mode(&mut window,output);
                window["input_enabled"]=json!(o.allow_input);
                o.owner.as_mut().unwrap().ready = true;
                o.deadline = None;
            }
            self.session = Some((offer,target));
            self.geometry = Some(geometry);
            self.revision = 1;
            self.send(write,json!({"type":"session.snapshot","mode":"extension","windows":[window]})).await
        }.await;
        if result.is_err() {
            self.system.detach();
            self.notices = None;
            self.extension = false;
            self.session = None;
            let mut state = self.state.lock().unwrap();
            if state.extension.as_ref().is_some_and(|o| o.owns(self.id)) {
                state.stop_extension(self.system.as_mut());
            }
        }
        result
    }
}
