//! Existing GNOME/Wayland windows. The compositor owns window identity and
//! geometry; PipeWire supplies original pixels and the shared portal supplies input.
use crate::{
    backend::WindowBackend,
    process_identity,
    video::{FrameWake, PipeWireCapture},
    ProcessIdentity,
};
use anyhow::{bail, Context, Result};
use paneferry_backend_x11::{Backend as X11, CopiedText, DesktopInput};
use paneferry_protocol::{read_line_limit, Window};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    cell::RefCell,
    collections::HashMap,
    io::{BufReader, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::{Child, Command, Stdio},
    sync::{atomic::Ordering, Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Deserialize)]
pub struct Info {
    #[serde(default)]
    pub bridge_version: u32,
    #[serde(default)]
    pub window_kind: String,
    #[serde(default)]
    pub stack_order: u32,
    pub id: String,
    pub window_id: u32,
    pub pid: u32,
    pub app_id: String,
    pub name: String,
    pub title: String,
    pub native: bool,
    #[serde(default)]
    pub xwindow: Option<u32>,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub buffer_x: i32,
    pub buffer_y: i32,
    pub buffer_width: u32,
    pub buffer_height: u32,
    #[serde(default)]
    pub capture_size: Option<[u32; 2]>,
    pub max_width: u32,
    pub max_height: u32,
    pub parent_id: Option<u32>,
    pub minimized: bool,
    #[serde(default)]
    pub focused: bool,
    pub scale: f64,
}
impl Info {
    fn is_popup(&self) -> bool {
        matches!(
            self.window_kind.as_str(),
            "tooltip" | "passive" | "menu" | "popup"
        )
    }
    fn presentation(&self) -> Option<paneferry_protocol::WindowPresentation> {
        Some(paneferry_protocol::WindowPresentation {
            x: f64::from(self.x),
            y: f64::from(self.y),
            width: f64::from(self.width),
            height: f64::from(self.height),
            kind: if self.window_kind.is_empty() {
                if self.parent_id.is_some() {
                    "dialog"
                } else {
                    "window"
                }
                .into()
            } else {
                self.window_kind.clone()
            },
            order: self.stack_order,
        })
    }
    fn capture_window(
        &self,
        root: u32,
        width: u32,
        height: u32,
        previous: Option<&Window>,
    ) -> Window {
        Window {
            window_id: self.window_id,
            parent_id: self.parent_id.filter(|_| self.window_id != root),
            title: self.title.clone(),
            role: if self.window_id == root {
                "toplevel"
            } else if self.is_popup() {
                "popup"
            } else {
                "dialog"
            }
            .into(),
            presentation: self.presentation(),
            x: self.x,
            y: self.y,
            width,
            height,
            scale_factor: if self.scale >= 1.5 { 2 } else { 1 },
            geometry_revision: previous.map_or(1, |old| {
                old.geometry_revision + u64::from(old.width != width || old.height != height)
            }),
            visible: !self.minimized,
        }
    }
    fn validate(&self) -> Result<()> {
        if self.id.parse::<u64>().is_err()
            || self.window_id == 0
            || self.pid == 0
            || self.app_id.len() > 1024
            || self.name.len() > 1024
            || self.title.len() > 2048
            || !self.scale.is_finite()
            || !(1.0..=4.0).contains(&self.scale)
            || (self.bridge_version >= 3
                && !matches!(
                    self.window_kind.as_str(),
                    "window" | "dialog" | "tooltip" | "passive" | "menu" | "popup"
                ))
        {
            bail!("wayland_bridge_failed")
        }
        paneferry_protocol::dimensions(self.width, self.height)?;
        if self.buffer_width > 8192
            || self.buffer_height > 8192
            || self.buffer_width < self.width
            || self.buffer_height < self.height
            || self.x < self.buffer_x
            || self.y < self.buffer_y
            || i64::from(self.x) - i64::from(self.buffer_x) + i64::from(self.width)
                > i64::from(self.buffer_width)
            || i64::from(self.y) - i64::from(self.buffer_y) + i64::from(self.height)
                > i64::from(self.buffer_height)
            || i64::from(self.x) + i64::from(self.width) > i64::from(i32::MAX)
            || i64::from(self.y) + i64::from(self.height) > i64::from(i32::MAX)
        {
            bail!("wayland_bridge_failed")
        }
        Ok(())
    }
}
#[derive(Clone)]
pub struct Target {
    pub info: Info,
    pub identity: ProcessIdentity,
    pub catalog_id: Option<String>,
    pub icon: Option<String>,
}
impl Target {
    fn acquire_request(&self, scale: u8, scene: Option<paneferry_protocol::SceneSize>) -> Value {
        let mut request = json!({"op":"acquire", "id":self.info.id, "pid":self.identity.pid,
            "scale":scale,"scene":scene});
        if self.info.bridge_version >= 10 {
            request["in_place"] = json!(true);
        }
        if self.info.bridge_version >= 14 && self.info.native && scale == 1 && scene.is_none() {
            request["defer_capture"] = json!(true);
        }
        request
    }

    pub fn id(&self) -> String {
        format!(
            "wayland-{}-{}-{}",
            self.identity.pid, self.identity.started, self.info.window_id
        )
    }
    pub fn public(&self, controlled: bool, session: Option<String>) -> Value {
        json!({"id":self.id(), "app_id":self.catalog_id, "window_id":self.info.window_id,
            "name":self.info.name,"title":self.info.title,"icon_png":self.icon,
            "minimized":self.info.minimized,"controlled":controlled,"session_id":session,
            "focused":self.info.focused && !self.info.minimized,
            "application_scene":self.info.bridge_version >= 4,
            "auto_connectable":!self.info.is_popup(),
            "application_key":crate::discovery::application_key(self.catalog_id.as_deref(), &self.identity.executable)})
    }
}
struct Rpc {
    child: Child,
    wire: BufReader<UnixStream>,
}
fn bridge_error(code: &str) -> &'static str {
    match code {
        "invalid_request" => "invalid request",
        "desktop_application_unavailable" => "desktop application unavailable",
        "window_unavailable" => "unknown window",
        "session_controlled" => "session already controlled",
        "session_limit" => "active session limit reached",
        "desktop_locked" => "desktop_locked",
        "unsupported_fullscreen" => "unsupported_fullscreen",
        "local_input_active" => "local_input_active",
        "capture_pending" => "capture_pending",
        "resolution_limited" => "resolution_limited",
        "wayland_bridge_unavailable" => "wayland_bridge_unavailable",
        "wayland_capture_unavailable" => "wayland_capture_unavailable",
        "wayland_text_unavailable" => "wayland_text_unavailable",
        _ => "wayland_bridge_failed",
    }
}
impl Rpc {
    fn new() -> Result<Self> {
        let (parent, child) = UnixStream::pair()?;
        parent.set_read_timeout(Some(Duration::from_secs(15)))?;
        parent.set_write_timeout(Some(Duration::from_secs(2)))?;
        let input: OwnedFd = child.try_clone()?.into();
        let output: OwnedFd = child.into();
        let child = Command::new("/usr/bin/python3")
            .args(["-I", "-u", "-c", include_str!("wayland_helper.py")])
            .stdin(Stdio::from(input))
            .stdout(Stdio::from(output))
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Self {
            child,
            wire: BufReader::new(parent),
        })
    }
    fn call(&mut self, value: Value) -> Result<Value> {
        serde_json::to_writer(self.wire.get_mut(), &value)?;
        self.wire.get_mut().write_all(b"\n")?;
        let line =
            read_line_limit(&mut self.wire, 512 * 1024)?.context("wayland_bridge_unavailable")?;
        let answer: Value = serde_json::from_slice(&line)?;
        if let Some(code) = answer["error"].as_str() {
            bail!("{}", bridge_error(code))
        }
        Ok(answer["result"].clone())
    }
    fn list(&mut self) -> Result<Vec<Info>> {
        let windows: Vec<Info> = serde_json::from_value(self.call(json!({"op":"list"}))?)?;
        if windows.len() > 128 {
            bail!("wayland_bridge_failed")
        }
        Ok(windows)
    }
}
impl Drop for Rpc {
    fn drop(&mut self) {
        let _ = self.wire.get_mut().shutdown(std::net::Shutdown::Both);
        // D-Bus unique-name loss also releases compositor leases and streams.
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}
// Scope one helper to one launch attempt, including the initial lookup,
// activation and all subsequent window probes. X11 discovery can still
// succeed if the Wayland helper cannot be started.
#[derive(Default)]
pub(super) struct ApplicationDiscovery {
    rpc: Option<Rpc>,
}
impl ApplicationDiscovery {
    fn rpc(&mut self) -> Result<&mut Rpc> {
        if self.rpc.is_none() {
            self.rpc = Some(Rpc::new()?);
        }
        Ok(self.rpc.as_mut().unwrap())
    }
    pub fn activate_application(&mut self, desktop_id: &str) -> Result<()> {
        match self
            .rpc()?
            .call(json!({"op":"activate_app","desktop_id":desktop_id}))
        {
            Ok(_) => Ok(()),
            Err(error) if error.to_string() == "invalid request" => {
                bail!("wayland_bridge_outdated")
            }
            Err(error) if error.to_string() == "wayland_bridge_unavailable" => {
                bail!("desktop launch unavailable")
            }
            Err(error) => Err(error),
        }
    }
    pub fn inventory(&mut self, apps: &[crate::discovery::DesktopApp]) -> Result<Vec<Target>> {
        Ok(list_targets(self.rpc()?.list()?, apps, false)
            .into_iter()
            .filter(|target| target.info.native)
            .collect())
    }
}

// Only list requests may share a D-Bus name. Launches and compositor leases
// each keep their own Rpc, with lifetimes independent of this helper.
static LIST_RPC: Mutex<Option<Rpc>> = Mutex::new(None);

pub fn stop_inventory() {
    // Statics are not dropped at exit. Close the socket and reap the helper.
    LIST_RPC.lock().unwrap().take();
}

fn cached_list(cache: &mut Option<Rpc>, spawn: impl FnOnce() -> Result<Rpc>) -> Result<Vec<Info>> {
    if let Some(rpc) = cache {
        if let Ok(windows) = rpc.list() {
            return Ok(windows);
        }
        // Never reuse a possibly desynchronized socket, even if respawn fails.
        *cache = None;
    }
    let mut rpc = spawn()?;
    let windows = rpc.list()?;
    *cache = Some(rpc);
    Ok(windows)
}

pub fn compositor_inventory(
    apps: &[crate::discovery::DesktopApp],
    include_icons: bool,
) -> Result<Vec<Target>> {
    let windows = {
        let mut cache = LIST_RPC.lock().unwrap();
        if crate::STOP.load(Ordering::SeqCst) {
            bail!("agent stopping")
        }
        cached_list(&mut cache, Rpc::new)?
    };
    Ok(list_targets(windows, apps, include_icons))
}

fn list_targets(
    windows: Vec<Info>,
    apps: &[crate::discovery::DesktopApp],
    include_icons: bool,
) -> Vec<Target> {
    let windows = windows.into_iter().filter(|info| info.validate().is_ok());
    let mut result = Vec::new();
    for (mut info, identity, app) in
        crate::discovery::attribute_windows(apps, windows, |w| (w.pid, &w.app_id))
    {
        if let Some(app) = app {
            info.name.clone_from(&app.name);
        }
        result.push(Target {
            info,
            identity,
            catalog_id: app.map(|a| a.id.clone()),
            icon: app
                .filter(|_| include_icons)
                .and_then(|a| a.icon_png.clone()),
        });
    }
    result
}
/// A compositor XID alone is insufficient: pair it with the OS-pinned X11
/// process and the current graphical display before granting scene capture.
pub fn x11_scene_target(
    source: &crate::discovery::RunningWindow,
    desktop: &crate::discovery::Desktop,
    apps: &[crate::discovery::DesktopApp],
) -> Result<Target> {
    if &source.desktop != desktop
        || process_identity(source.identity.pid).ok().as_ref() != Some(&source.identity)
    {
        bail!("approved existing process unavailable")
    }
    let x11 = X11::connect_existing(desktop.display, &desktop.authority, source.identity.pid)?;
    if !x11.is_xwayland()? {
        bail!("application_scene_unavailable")
    }
    compositor_inventory(apps, false)?
        .into_iter()
        .find(|target| {
            !target.info.native
                && target.info.bridge_version >= 7
                && target.info.xwindow == Some(source.window_id)
                && target.identity == source.identity
        })
        .context("application_scene_unavailable")
}
#[path = "wayland_click.rs"]
mod click;
#[path = "wayland_keyboard.rs"]
mod keyboard;
#[path = "wayland_rpc.rs"]
mod metadata_rpc;
use metadata_rpc::AsyncRpc;

struct Stream {
    capture: PipeWireCapture,
    image: Option<Arc<crate::video::Frame>>,
    dirty: bool,
    started: Instant,
}
pub struct Backend {
    rpc: RefCell<AsyncRpc>,
    root_alive: bool,
    target: Target,
    input: Arc<crate::desktop_input::Lease>,
    typing: Option<keyboard::Delivery>,
    keymap: X11,
    windows: HashMap<u32, Window>,
    infos: HashMap<u32, Info>,
    streams: RefCell<HashMap<u32, Stream>>,
    frame_wake: Arc<FrameWake>,
    pending_pull: bool,
    waiting_for_output: bool,
    copied: Option<(u32, String, Instant)>,
    clicks: RefCell<click::Clicks>,
    scene: Option<paneferry_protocol::SceneSize>,
    scene_node: Option<u32>,
    scene_members: std::collections::HashSet<u32>,
    scale: u8,
    color: paneferry_protocol::ColorMode,
}
impl Backend {
    pub fn connect(
        target: Target,
        input: Arc<crate::desktop_input::Lease>,
        desktop: &crate::discovery::Desktop,
        scale: u8,
        scene: Option<paneferry_protocol::SceneSize>,
    ) -> Result<Self> {
        // GNOME caches loaded extension modules until the next login. An
        // upgraded Agent must not silently use the old text/capture contract.
        if !target.info.native && scene.is_none() {
            bail!("application_scene_unavailable")
        }
        let minimum = if !target.info.native {
            7
        } else if scene.is_some() {
            4
        } else {
            2
        };
        if target.info.bridge_version < minimum {
            bail!("wayland_bridge_outdated")
        }
        if process_identity(target.identity.pid).ok().as_ref() != Some(&target.identity) {
            bail!("approved existing process unavailable")
        }
        // Ordinary windows and composed scenes use the negotiated density.
        // Forcing 2 here makes a normal 1x attachment render/encode four times
        // as many pixels, then advertises that forced density back to clients.
        let mut rpc = Rpc::new()?;
        let lease = rpc.call(target.acquire_request(scale, scene))?;
        if lease["on_desktop"] != true || target.info.minimized {
            if let Err(error) = rpc.call(json!({"op":"focus", "window_id":target.info.window_id})) {
                if error.to_string() != "local_input_active" {
                    return Err(error);
                }
            }
        }
        let keymap =
            X11::connect_existing(desktop.display, &desktop.authority, target.identity.pid)?;
        let cancel = rpc.wire.get_ref().try_clone()?;
        let frame_wake = Arc::new(FrameWake::new()?);
        let notify = frame_wake.clone();
        let rpc = AsyncRpc::new(
            move |value| rpc.call(value),
            cancel,
            move || notify.notify(),
        )?;
        let mut windows = HashMap::new();
        let mut infos = HashMap::new();
        if target.info.bridge_version >= 14 && lease["on_desktop"] == true {
            // Launch can advertise the acquired root before a controller starts
            // polling. This also keeps a slow or locally busy first attach from
            // moving a window inside wait_for_window after its caller has left.
            let root: Info = serde_json::from_value(lease["window"].clone())?;
            root.validate()?;
            if root.id != target.info.id
                || root.window_id != target.info.window_id
                || root.pid != target.identity.pid
            {
                bail!("unknown window")
            }
            let pixels = |n: u32| (f64::from(n) * root.scale).round() as u32;
            let (width, height) = (pixels(root.width), pixels(root.height));
            paneferry_protocol::dimensions(width, height)
                .map_err(|_| anyhow::anyhow!("resolution_limited"))?;
            windows.insert(
                root.window_id,
                root.capture_window(root.window_id, width, height, None),
            );
            infos.insert(root.window_id, root);
        }
        Ok(Self {
            rpc: RefCell::new(rpc),
            root_alive: true,
            target,
            input,
            keymap,
            typing: None,
            windows,
            infos,
            streams: RefCell::new(HashMap::new()),
            frame_wake,
            pending_pull: false,
            waiting_for_output: false,
            copied: None,
            clicks: Default::default(),
            scene,
            scene_node: None,
            scene_members: Default::default(),
            scale,
            color: Default::default(),
        })
    }
    fn call(&self, op: &str, id: u32) -> Result<Value> {
        self.rpc.borrow_mut().call(json!({"op":op,"window_id":id}))
    }
    fn known(&self, id: u32) -> Result<&Info> {
        self.infos.get(&id).context("unknown window")
    }
    fn pull_frames(&mut self) -> Result<()> {
        if self.waiting_for_output {
            return Ok(());
        }
        let mut streams = self.streams.borrow_mut();
        for (id, info) in &self.infos {
            let Some(stream) = streams.get_mut(id) else {
                continue;
            };
            let result = if self.scene.is_some() {
                stream.capture.pull_monitor()
            } else {
                stream.capture.pull(
                    [
                        (info.x - info.buffer_x) as u32,
                        (info.y - info.buffer_y) as u32,
                        info.width,
                        info.height,
                    ],
                    (info.buffer_width, info.buffer_height),
                    info.scale,
                )
            };
            // Transients can disappear between discovery and a PipeWire pull.
            // Their lifetime must never tear down the root's controller.
            let image = match result {
                Ok(image) => image,
                Err(_) if *id != self.target.info.window_id => continue,
                Err(error) => return Err(error),
            };
            if let Some(image) = image {
                if self
                    .scene
                    .is_some_and(|size| size.width != image.width || size.height != image.height)
                {
                    bail!("resolution_limited")
                }
                if let Some(window) = self.windows.get_mut(id) {
                    if window.width != image.width || window.height != image.height {
                        window.width = image.width;
                        window.height = image.height;
                        window.geometry_revision += 1;
                    }
                }
                stream.image = Some(Arc::new(image));
                stream.dirty = true;
            }
            if *id == self.target.info.window_id
                && stream.image.is_none()
                && stream.started.elapsed() > Duration::from_secs(8)
            {
                bail!("wayland_capture_unavailable")
            }
        }
        Ok(())
    }
    fn scan_scene(&mut self, discovered: Vec<Info>, scene: Value) -> Result<Vec<Window>> {
        let id = self.target.info.window_id;
        if discovered.len() > 16 {
            bail!("wayland_bridge_failed")
        }
        self.scene_members = discovered
            .iter()
            .filter(|info| info.validate().is_ok() && process_identity(info.pid).is_ok())
            .map(|info| info.window_id)
            .collect();
        let visible = discovered.iter().any(|info| !info.minimized);
        let info = discovered
            .into_iter()
            .find(|w| w.window_id == id && w.id == self.target.info.id)
            .context("unknown window")?;
        info.validate()?;
        let canvas = self.scene.context("application_scene_unavailable")?;
        // Refuse monitor renegotiation outside the agreed canvas, rather than
        // sending coordinates from one layout against another.
        if scene["width"].as_u64() != Some(u64::from(canvas.width / u32::from(self.scale)))
            || scene["height"].as_u64() != Some(u64::from(canvas.height / u32::from(self.scale)))
            || scene["scale"].as_f64() != Some(f64::from(self.scale))
        {
            bail!("resolution_limited")
        }
        let Some(node) = scene["node"].as_u64() else {
            // A replacement stream can be pending while GNOME publishes its
            // node. Keep the existing window identity; only its pixels wait.
            return Ok(self.windows.values().cloned().collect());
        };
        let node = u32::try_from(node)?;
        if self.scene_node != Some(node) {
            self.streams.borrow_mut().clear();
            self.scene_node = Some(node);
        }
        if !self.streams.borrow().contains_key(&id) {
            let capture = PipeWireCapture::new_colored(node, self.frame_wake.clone(), self.color)?;
            self.streams.borrow_mut().insert(
                id,
                Stream {
                    capture,
                    image: None,
                    dirty: true,
                    started: Instant::now(),
                },
            );
        }
        let window = Window {
            window_id: id,
            parent_id: None,
            title: info.title.clone(),
            role: "session".into(),
            presentation: None,
            x: 0,
            y: 0,
            width: canvas.width,
            height: canvas.height,
            scale_factor: self.scale,
            geometry_revision: 1,
            visible,
        };
        self.windows.insert(id, window.clone());
        self.infos.insert(id, info);
        if self
            .streams
            .borrow()
            .get(&id)
            .is_some_and(|s| s.image.is_none())
        {
            self.pull_frames()?;
        }
        Ok(vec![window])
    }
    fn ready(&self) -> Result<()> {
        match self.input.status() {
            "ready" => Ok(()),
            "pending" => bail!("desktop_authorization_pending"),
            "denied" => bail!("desktop_authorization_denied"),
            "paused" => bail!("desktop_input_paused"),
            _ => bail!("desktop_input_unavailable"),
        }
    }
    fn shortcut(&self, id: u32, key: u32) -> Result<()> {
        self.ready()?;
        self.focus(id)?;
        let control = self.keymap.keycode(0xffe3)?;
        let code = self.keymap.keycode(key)?;
        self.input.key(control, true)?;
        std::thread::sleep(Duration::from_millis(12));
        let result = self
            .focus(id)
            .and_then(|_| self.input.key(code, true))
            .and_then(|_| {
                std::thread::sleep(Duration::from_millis(12));
                self.input.key(code, false)
            });
        std::thread::sleep(Duration::from_millis(12));
        let released = self.input.key(control, false);
        if result.is_err() || released.is_err() {
            self.input.release_all();
        }
        result.and(released)
    }
}
fn placement_request(
    id: u32,
    owner: &crate::adaptive::Owner,
    frame: crate::adaptive::Frame,
    restore: bool,
) -> Value {
    json!({"op":"adaptive_place","window_id":id,"id":owner.compositor_id,"pid":owner.process.pid,
        "x":frame.x,"y":frame.y,"width":frame.width,"height":frame.height,"restore":restore})
}

pub fn restore_existing(
    id: u32,
    owner: &crate::adaptive::Owner,
    frame: crate::adaptive::Frame,
) -> Result<()> {
    let mut rpc = Rpc::new()?;
    let list = rpc.call(json!({"op":"list"}))?;
    let Some(window) = list
        .as_array()
        .context("wayland_bridge_failed")?
        .iter()
        .find(|w| {
            w["window_id"] == id
                && w["pid"] == owner.process.pid
                && w["native"] == true
                && w["id"]
                    .as_str()
                    .is_some_and(|s| Some(s) == owner.compositor_id.as_deref())
        })
    else {
        return Ok(());
    };
    anyhow::ensure!(
        window["bridge_version"].as_u64().unwrap_or(0) >= 18,
        "wayland_bridge_outdated"
    );
    // A deferred, in-place lease must not start capture, activate the window
    // or allocate an output just to recover a previous logical frame.
    let acquired = rpc.call(
        json!({"op":"acquire", "id":owner.compositor_id,"pid":owner.process.pid,
        "in_place":true,"scale":1,"defer_capture":true}),
    )?;
    if acquired["window"]["window_id"] == id
        && process_identity(owner.process.pid)? == owner.process
    {
        rpc.call(placement_request(id, owner, frame, true))?;
        frame.confirm(|| {
            let value = rpc.call(json!({"op":"adaptive_geometry","id":owner.compositor_id,
                "pid":owner.process.pid,"window_id":id}))?;
            anyhow::ensure!(value["fullscreen"] == false, "window_resize_failed");
            serde_json::from_value(value).context("wayland_bridge_failed")
        })?;
    }
    Ok(())
}

impl crate::adaptive::Geometry for Backend {
    fn geometry(&self, id: u32) -> Result<crate::adaptive::Live> {
        let info = self.known(id)?;
        anyhow::ensure!(
            self.scene.is_none() && !info.is_popup() && info.native,
            "input_unsupported"
        );
        anyhow::ensure!(info.bridge_version >= 18, "wayland_bridge_outdated");
        let value = self.rpc.borrow_mut().call(json!({
            "op":"adaptive_geometry","window_id":id,"pid":info.pid,"id":info.id
        }))?;
        Ok(crate::adaptive::Live {
            owner: crate::adaptive::Owner {
                process: process_identity(info.pid)?,
                compositor_id: Some(info.id.clone()),
            },
            fullscreen: value["fullscreen"]
                .as_bool()
                .context("wayland_bridge_failed")?,
            frame: serde_json::from_value(value).context("wayland_bridge_failed")?,
        })
    }
    fn target_size(&self, id: u32, width: u32, height: u32) -> Result<(u32, u32)> {
        let scale = self.known(id)?.scale;
        let logical = |pixels| (f64::from(pixels) / scale).round().max(1.0) as u32;
        Ok((logical(width), logical(height)))
    }
    fn place_frame(
        &self,
        id: u32,
        owner: &crate::adaptive::Owner,
        frame: crate::adaptive::Frame,
        restore: bool,
    ) -> Result<()> {
        anyhow::ensure!(
            process_identity(owner.process.pid)? == owner.process,
            "unknown window"
        );
        let mut rpc = self.rpc.borrow_mut();
        rpc.call(placement_request(id, owner, frame, restore))?;
        rpc.invalidate_snapshot();
        Ok(())
    }
}

impl WindowBackend for Backend {
    fn set_video_color(&mut self, color: paneferry_protocol::ColorMode) -> Result<()> {
        if self.color != color {
            if self.scene.is_none() {
                for id in self.streams.borrow().keys() {
                    self.call("stop_capture", *id)?;
                }
            }
            self.streams.get_mut().clear();
            self.scene_node = None;
            self.color = color;
            self.rpc.get_mut().invalidate_snapshot();
        }
        Ok(())
    }
    fn windows(&self) -> &HashMap<u32, Window> {
        &self.windows
    }
    fn prepare_input(&self) {
        self.input.prepare();
    }
    fn input_status(&self) -> Option<&'static str> {
        Some(self.input.status())
    }
    fn resume_capture(&mut self) {
        self.rpc.get_mut().invalidate_snapshot();
        if self.scene.is_some() {
            // GNOME retires an idle output after detach. PipeWire may assign
            // the replacement the SAME numeric node ID. Never reuse a cached
            // pipeline/image (or an old metadata reply) across controllers.
            self.streams.get_mut().clear();
            self.scene_node = None;
            self.pending_pull = false;
        } else {
            self.refresh_capture();
        }
    }
    fn refresh_capture(&self) {
        for stream in self.streams.borrow_mut().values_mut() {
            stream.dirty = true;
        }
    }
    fn refresh_video(&mut self) {
        for stream in self.streams.borrow_mut().values_mut() {
            if stream.capture.refresh_prepared() {
                stream.image = None;
            }
            stream.dirty = true;
            stream.started = Instant::now();
        }
        self.pending_pull = true;
        self.frame_wake.notify();
    }
    fn refresh_window(&self, id: u32) {
        if let Some(stream) = self.streams.borrow_mut().get_mut(&id) {
            stream.dirty = true;
        }
    }
    fn event_fd(&self) -> std::os::fd::RawFd {
        self.frame_wake.event_fd()
    }
    fn existing_window_exists(&self, id: u32) -> bool {
        if process_identity(self.target.identity.pid).ok().as_ref() != Some(&self.target.identity) {
            return false;
        }
        // Scope snapshots (and their recovery on "unknown window") update root
        // liveness. A periodic liveness check must not synchronously enumerate
        // GNOME while the capture/input owner holds the session lock.
        id == self.target.info.window_id && self.root_alive
    }
    fn includes_window(&self, id: u32) -> bool {
        self.windows.contains_key(&id) || self.scene.is_some() && self.scene_members.contains(&id)
    }
    fn inspect_windows(&self) -> Result<Vec<Window>> {
        // `scope` belongs to the live capture path: older bridges prepare a
        // private output before answering it. Global `list` never acquires or
        // revives outputs, and is compatible with those installed bridges.
        let infos: Vec<Info> =
            serde_json::from_value(self.call("list", self.target.info.window_id)?)?;
        let root = self.target.info.window_id;
        if !infos.iter().any(|i| {
            i.window_id == root && i.id == self.target.info.id && i.pid == self.target.identity.pid
        }) {
            return Ok(vec![]);
        }
        let mut selected = std::collections::HashSet::from([root]);
        for _ in 0..16 {
            let before = selected.len();
            for info in &infos {
                if info.parent_id.is_some_and(|id| selected.contains(&id)) {
                    selected.insert(info.window_id);
                }
            }
            if before == selected.len() {
                break;
            }
        }
        let visible = infos
            .iter()
            .any(|i| selected.contains(&i.window_id) && !i.minimized);
        let mut windows = Vec::new();
        for info in infos
            .into_iter()
            .filter(|i| selected.contains(&i.window_id))
        {
            if self.scene.is_some() && info.window_id != root {
                continue;
            }
            if let Err(error) = info.validate() {
                if info.window_id == root {
                    return Err(error);
                }
                continue;
            }
            windows.push(Window {
                window_id: info.window_id,
                parent_id: info.parent_id,
                title: info.title.clone(),
                role: if self.scene.is_some() {
                    "session"
                } else if info.is_popup() {
                    "popup"
                } else if info.window_id == root {
                    "toplevel"
                } else {
                    "dialog"
                }
                .into(),
                presentation: info.presentation(),
                x: info.x,
                y: info.y,
                width: info.width,
                height: info.height,
                scale_factor: if info.scale >= 1.5 { 2 } else { 1 },
                geometry_revision: self
                    .windows
                    .get(&info.window_id)
                    .map_or(1, |w| w.geometry_revision),
                visible: if self.scene.is_some() {
                    visible
                } else {
                    !info.minimized
                },
            });
        }
        Ok(windows)
    }
    fn metadata_ready(&self) -> bool {
        self.rpc.borrow().metadata_ready()
    }
    fn scan(&mut self) -> Result<Vec<Window>> {
        // Both ordinary windows and scenes read completed metadata snapshots.
        // No steady-state compositor query may block PipeWire/publication while
        // this owner holds the session lock. Foreground commands remain ordered.
        let snapshot = if self.scene.is_some() {
            match self.rpc.borrow_mut().poll_snapshot()? {
                Some(result) => Some(result.map_err(anyhow::Error::msg)),
                None => return Ok(self.windows.values().cloned().collect()),
            }
        } else {
            None
        };
        let scope = if let Some(result) = snapshot.as_ref() {
            match result {
                Ok(value) => Ok(value["scope"].clone()),
                Err(error) => Err(anyhow::anyhow!(error.to_string())),
            }
        } else {
            let scope = self.rpc.borrow_mut().poll_scope()?;
            match scope {
                Some(scope) => scope.map_err(anyhow::Error::msg),
                None => return Ok(self.windows.values().cloned().collect()),
            }
        };
        let scope = match scope {
            Err(error)
                if matches!(
                    error.to_string().as_str(),
                    "local_input_active" | "capture_pending"
                ) =>
            {
                // Keep the last complete geometry and frame while the output is
                // being prepared or local input has priority over placement.
                self.waiting_for_output = true;
                return Ok(self.windows.values().cloned().collect());
            }
            Err(error) if error.to_string() == "unknown window" => {
                // Distinguish a destroyed root from an extension lease lost
                // while locked. This recovery query is never on the steady
                // frame path and must not resurrect a different window.
                let live: Vec<Info> =
                    serde_json::from_value(self.call("list", self.target.info.window_id)?)?;
                if !live.iter().any(|w| {
                    w.window_id == self.target.info.window_id && w.id == self.target.info.id
                }) {
                    self.root_alive = false;
                    self.windows.clear();
                    self.infos.clear();
                    self.streams.get_mut().clear();
                    return Ok(vec![]);
                }
                // GNOME disables user extensions while locked. Reacquire only
                // this compositor ID and original process after unlock.
                let mut rpc = Rpc::new()?;
                rpc.call(self.target.acquire_request(self.scale, self.scene))?;
                self.streams.get_mut().clear();
                let cancel = rpc.wire.get_ref().try_clone()?;
                let notify = self.frame_wake.clone();
                self.rpc.replace(AsyncRpc::new(
                    move |value| rpc.call(value),
                    cancel,
                    move || notify.notify(),
                )?);
                // Reacquisition changed the lease/output. Wait for fresh metadata.
                return Ok(vec![]);
            }
            result => result?,
        };
        if std::mem::take(&mut self.waiting_for_output) {
            // The first-frame deadline applies to a usable capture envelope.
            for stream in self
                .streams
                .get_mut()
                .values_mut()
                .filter(|s| s.image.is_none())
            {
                stream.started = Instant::now();
            }
        }
        let discovered: Vec<Info> = serde_json::from_value(scope)?;
        if let Some(snapshot) = snapshot {
            let snapshot = snapshot?;
            let windows: Vec<Info> = serde_json::from_value(snapshot["list"].clone())?;
            self.root_alive = windows
                .iter()
                .any(|w| w.window_id == self.target.info.window_id && w.id == self.target.info.id);
            if !self.root_alive {
                return Ok(vec![]);
            }
            return self.scan_scene(discovered, snapshot["scene"].clone());
        }
        if discovered.len() > 16 {
            bail!("wayland_bridge_failed")
        }
        self.root_alive = discovered
            .iter()
            .any(|w| w.window_id == self.target.info.window_id && w.id == self.target.info.id);
        let mut infos = Vec::new();
        for info in discovered {
            match info.validate() {
                Ok(()) => infos.push(info),
                Err(error) if info.window_id == self.target.info.window_id => return Err(error),
                Err(_) => {
                    // xdg_popup exists before its initial configure/buffer and
                    // can briefly have a zero-sized frame during unmapping.
                    // Retain a known identity hidden; never publish invalid
                    // geometry or end the owner's controller for this race.
                    if let Some(previous) = self.infos.get(&info.window_id) {
                        let mut hidden = previous.clone();
                        hidden.minimized = true;
                        infos.push(hidden);
                    }
                }
            }
        }
        let mut pixels_total = 0u64;
        for info in &infos {
            let width = (f64::from(info.width) * info.scale).round() as u32;
            let height = (f64::from(info.height) * info.scale).round() as u32;
            paneferry_protocol::dimensions(width, height)
                .map_err(|_| anyhow::anyhow!("resolution_limited"))?;
            pixels_total += u64::from(width) * u64::from(height);
        }
        if pixels_total > 16_000_000 {
            bail!("resolution_limited")
        }
        let mut windows = HashMap::new();
        let mut current = HashMap::new();
        let mut streams = self.streams.borrow_mut();
        for info in infos {
            info.validate()?;
            // Native transients can belong to a helper process, but never another UID.
            let id = info.window_id;
            match process_identity(info.pid) {
                Ok(_) => {}
                Err(_) if id != self.target.info.window_id => continue,
                Err(error) => return Err(error),
            }
            // Mutter fixes RecordWindow's buffer size at creation. A move
            // to a larger output (including a resize-induced promotion)
            // cannot reuse the previous node's capture geometry.
            if self.infos.get(&id).is_some_and(|old| {
                info.capture_size.is_some()
                    && (old.capture_size != info.capture_size || old.scale != info.scale)
            }) && streams.remove(&id).is_some()
            {
                self.call("stop_capture", id)?;
            }
            if let std::collections::hash_map::Entry::Vacant(entry) = streams.entry(id) {
                let reply = match self.call("capture", id) {
                    Ok(reply) => reply,
                    Err(error) if error.to_string() == "capture_pending" => json!({"pending":true}),
                    Err(_) if id != self.target.info.window_id => continue,
                    Err(error) => return Err(error),
                };
                if reply["pending"] == true {
                    if let Some(previous) = self.windows.get(&id) {
                        // Keep the receiver associated with the same window
                        // while the replacement PipeWire node is pending.
                        let mut window = previous.clone();
                        window.visible = !info.minimized;
                        windows.insert(id, window);
                        current.insert(id, info);
                    }
                    continue;
                }
                let node = u32::try_from(
                    reply["node"]
                        .as_u64()
                        .context("wayland_capture_unavailable")?,
                )?;
                let capture =
                    match PipeWireCapture::new_colored(node, self.frame_wake.clone(), self.color) {
                        Ok(capture) => capture,
                        Err(_) if id != self.target.info.window_id => continue,
                        Err(error) => return Err(error),
                    };
                entry.insert(Stream {
                    capture,
                    image: None,
                    dirty: true,
                    started: Instant::now(),
                });
            }
            let stream = streams.get_mut(&id).unwrap();
            if info.width > info.max_width || info.height > info.max_height {
                bail!("resolution_limited")
            }
            let pixels = |value: u32| (f64::from(value) * info.scale).round() as u32;
            let (width, height) = stream
                .image
                .as_ref()
                .map(|i| (i.width, i.height))
                .unwrap_or((pixels(info.width), pixels(info.height)));
            let window = info.capture_window(
                self.target.info.window_id,
                width,
                height,
                self.windows.get(&id),
            );
            windows.insert(id, window);
            current.insert(id, info);
        }
        for id in streams
            .keys()
            .filter(|id| !windows.contains_key(id))
            .copied()
            .collect::<Vec<_>>()
        {
            streams.remove(&id);
            let _ = self.call("stop_capture", id);
        }
        self.infos = current;
        self.windows = windows;
        let needs_frame = streams
            .values()
            .any(|stream| stream.image.is_none() || stream.capture.has_pending_geometry());
        drop(streams);
        if needs_frame {
            // A static resize can produce its single PipeWire frame before
            // scope metadata. Retry that retained sample with the new geometry.
            self.pull_frames()?;
        }
        Ok(self.windows.values().cloned().collect())
    }
    fn pump_capture_events(&mut self, prepare_pixels: bool) -> Result<()> {
        self.pending_pull |= self.frame_wake.drain();
        if prepare_pixels && self.pending_pull {
            self.pending_pull = false;
            self.pull_frames()?;
        }
        Ok(())
    }
    fn capture_pending(&self) -> bool {
        self.pending_pull
            || self
                .streams
                .borrow()
                .values()
                .any(|stream| stream.dirty && stream.image.is_some())
    }
    fn capture_needed(&self, id: u32) -> bool {
        self.pending_pull
            || self
                .streams
                .borrow()
                .get(&id)
                .is_some_and(|s| s.dirty && s.image.is_some())
    }
    fn capture(&self, window: &Window) -> Result<Arc<crate::video::Frame>> {
        let mut streams = self.streams.borrow_mut();
        let stream = streams
            .get_mut(&window.window_id)
            .context("unknown window")?;
        let image = stream.image.as_ref().context("frame pending")?;
        if image.width != window.width || image.height != window.height {
            bail!("frame pending")
        }
        stream.dirty = false;
        Ok(Arc::clone(image))
    }
    fn configure(&self, id: u32, width: u32, height: u32) -> Result<()> {
        if self.scene.is_some() {
            bail!("resolution_limited")
        }
        let info = self.known(id)?;
        if info.is_popup() {
            bail!("window_unavailable")
        }
        paneferry_protocol::dimensions(width, height)?;
        // Frame pixels and compositor coordinates are different at HiDPI.
        let scale = info.scale;
        self.rpc.borrow_mut().call(json!({"op":"resize","window_id":id,
            "width":(f64::from(width)/scale).round().max(1.0) as u32,"height":(f64::from(height)/scale).round().max(1.0) as u32}))?;
        // A scope requested before this configure cannot describe the new
        // geometry. Consume only a fresh snapshot before releasing resized pixels.
        self.rpc.borrow_mut().invalidate_snapshot();
        Ok(())
    }
    fn focus(&self, id: u32) -> Result<()> {
        if self.known(id)?.is_popup() && self.target.info.bridge_version < 10 {
            return Ok(());
        }
        self.call("focus", id)?;
        Ok(())
    }
    fn close(&self, id: u32) -> Result<()> {
        self.known(id)?;
        self.call("close", id)?;
        Ok(())
    }
    fn supports_click_copy(&self) -> bool {
        self.target.info.native && self.target.info.bridge_version >= 16
    }
    fn click_copy_delay(&self) -> Option<Duration> {
        self.clicks.borrow().delay()
    }
    fn pump_click_copy(&mut self) -> Option<crate::backend::ClickResult> {
        self.clicks.get_mut().take(Instant::now(), |window, id| {
            self.rpc
                .get_mut()
                .call(json!({"op":"take_click_copy","window_id":window,"copy_request_id":id}))
        })
    }
    fn pointer(
        &self,
        id: u32,
        x: i32,
        y: i32,
        button: u8,
        pressed: bool,
        copy_request_id: Option<String>,
    ) -> Result<()> {
        let copy_id = self
            .clicks
            .borrow_mut()
            .before(id, x, y, button, pressed, copy_request_id);
        let info = self.known(id)?;
        let window = &self.windows[&id];
        if x < 0 || y < 0 || x >= window.width as i32 || y >= window.height as i32 {
            if button > 0 && !pressed {
                self.input.release_all();
                return Ok(());
            }
            bail!("invalid pointer coordinates")
        }
        self.ready()?;
        let guarded = self.target.info.bridge_version >= 9;
        let scene = self.scene.is_some();
        let focus = pressed && button > 0 && !info.is_popup();
        let position = if guarded {
            // Reuse the geometry round trip for priority and focus so a
            // blocked click cannot focus the remote window.
            self.rpc
                .borrow_mut()
                .call(json!({"op":"pointer_target", "window_id":id,
                "x":x,"y":y,"width":window.width,"height":window.height,"button":button,"focus":focus,
                "click_press":pressed && button == 1 && self.supports_click_copy(),
                "copy_request_id":copy_id}))
        } else {
            if focus {
                self.focus(id)?;
            }
            if scene {
                self.rpc
                    .borrow_mut()
                    .call(json!({"op":"scene_point", "x":x,"y":y,
                    "width":window.width,"height":window.height}))
            } else {
                self.call("scope", id)
            }
        };
        let position = match position {
            Ok(position) => position,
            Err(error) if error.to_string() == "local_input_active" => {
                if (1..=3).contains(&button) && !pressed {
                    self.input.release_button(button);
                }
                return Ok(());
            }
            Err(_) if (scene || guarded) && button > 0 && !pressed => {
                self.input.release_all();
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        if guarded && position["blocked"] == true {
            // Release an existing drag at its current position. The broker
            // ignores the release of a press that was never delivered.
            if (1..=3).contains(&button) && !pressed {
                self.input.release_button(button);
            }
            return Ok(());
        }
        let armed = position["click_armed"] == true;
        let deliver = |px, py| {
            self.input.pointer(px, py, button, pressed)?;
            if button == 1 && pressed && self.supports_click_copy() {
                self.clicks.borrow_mut().pressed(id, x, y);
            } else if let Some(request) = copy_id.filter(|_| armed) {
                self.clicks.borrow_mut().armed(id, request);
            }
            Ok(())
        };
        if let Some(point) = position.get("point").or(scene.then_some(&position)) {
            let x = i32::try_from(point["x"].as_i64().context("wayland_bridge_failed")?)?;
            let y = i32::try_from(point["y"].as_i64().context("wayland_bridge_failed")?)?;
            return deliver(x, y);
        }
        // Use geometry from the compositor immediately before injecting input.
        let actual: Info = if guarded {
            serde_json::from_value(position)?
        } else {
            serde_json::from_value::<Vec<Info>>(position)?
                .into_iter()
                .find(|w| w.id == info.id)
                .context("unknown window")?
        };
        anyhow::ensure!(actual.id == info.id, "unknown window");
        actual.validate()?;
        let pixels = |n: u32| (f64::from(n) * actual.scale).round() as u32;
        if pixels(actual.width) != window.width || pixels(actual.height) != window.height {
            // A configure can precede its captured frame. Do not click a new
            // layout using old pixels; still release held input during a resize.
            if button > 0 && !pressed {
                self.input.release_all();
                return Ok(());
            }
            bail!("unknown window")
        }
        deliver(
            actual.x + (f64::from(x) * f64::from(actual.width) / f64::from(window.width)) as i32,
            actual.y + (f64::from(y) * f64::from(actual.height) / f64::from(window.height)) as i32,
        )
    }
    fn key(&self, id: u32, keysym: u32, pressed: bool) -> Result<()> {
        self.known(id)?;
        if pressed {
            self.ready()?;
            self.focus(id)?;
        }
        self.input.key(self.keymap.keycode(keysym)?, pressed)
    }
    fn release_all(&self) {
        self.clicks.replace(Default::default());
        self.input.release_all();
    }
    fn text_pending(&self) -> bool {
        self.copied.is_some() || self.typing.is_some()
    }
    fn cancel_text(&mut self) {
        self.copied = None;
        self.typing = None;
        *self.clicks.get_mut() = Default::default();
    }
    fn pump_text(&mut self) -> Result<()> {
        if let Some(mut delivery) = self.typing.take() {
            let (id, pid, serial) = (delivery.window, delivery.pid, delivery.focus_serial);
            let more = delivery.pump(&self.input, || {
                let target = self.rpc.borrow_mut().call(json!({
                    "op":"keyboard_target","window_id":id,"pid":pid,"focus_serial":serial
                }))?;
                anyhow::ensure!(target["ready"] == true, "window_unavailable");
                Ok(())
            })?;
            if more {
                self.typing = Some(delivery);
            }
        }
        Ok(())
    }
    fn commit_text(&mut self, window: u32, text: String) -> Result<()> {
        paneferry_protocol::validate_text(&text)?;
        self.known(window)?;
        self.ready()?;
        // EIS and compositor text use different channels. Wait for earlier
        // keys/clicks (e.g. Ctrl+L/Ctrl+A) before committing on the Wayland socket.
        self.input.sync()?;
        self.focus(window)?;
        let response = self.rpc.borrow_mut().call(json!({
            "op":"commit_text","window_id":window,"text":text,"allow_keyboard":true
        }))?;
        // Never convert a failed or ambiguous commit into a second attempt.
        if response["method"] == "keyboard" {
            let pid = response["pid"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&n| n != 0)
                .context("window_unavailable")?;
            let id = response["window_id"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&n| n != 0)
                .context("window_unavailable")?;
            if self.scene.is_none() && (id != window || self.known(window)?.pid != pid) {
                bail!("window_unavailable")
            }
            let serial = response["focus_serial"].as_u64();
            if self.target.info.bridge_version >= 17 && serial.is_none() {
                bail!("window_unavailable")
            }
            self.typing = Some(keyboard::Delivery::new(
                &self.input,
                id,
                pid,
                serial,
                &text,
            )?);
            self.pump_text()?;
        }
        Ok(())
    }
    fn paste_text(&mut self, window: u32, text: String) -> Result<()> {
        *self.clicks.get_mut() = Default::default();
        paneferry_protocol::validate_text(&text)?;
        self.known(window)?;
        self.ready()?;
        self.rpc
            .borrow_mut()
            .call(json!({"op":"set_text","window_id":window,"text":text}))?;
        std::thread::sleep(Duration::from_millis(16));
        self.shortcut(window, u32::from(b'v'))
    }
    fn copy_text(&mut self, window: u32, id: String) -> Result<()> {
        self.copy_bundle(window, id, false)
    }
    fn cut_text(&mut self, window: u32, id: String) -> Result<()> {
        self.copy_bundle(window, id, true)
    }
    fn copy_bundle(&mut self, window: u32, id: String, cut: bool) -> Result<()> {
        *self.clicks.get_mut() = Default::default();
        self.known(window)?;
        // A native cut needs an owner-verified, bounded copy before deletion.
        // GNOME's text bridge cannot yet provide that guarantee. Reject before
        // changing the clipboard or sending Ctrl+X, including oversized text.
        if cut {
            bail!("wayland_cut_unavailable")
        }
        self.ready()?;
        self.rpc
            .borrow_mut()
            .call(json!({"op":"set_text","window_id":window,"text":""}))?;
        self.shortcut(window, u32::from(b'c'))?;
        self.copied = Some((window, id, Instant::now()));
        Ok(())
    }
    fn cut_pending(&self) -> bool {
        false
    }
    fn pump_copy(&mut self) -> Result<Option<CopiedText>> {
        let Some((window, id, started)) = self.copied.take() else {
            return Ok(None);
        };
        if started.elapsed() < Duration::from_millis(100) {
            self.copied = Some((window, id, started));
            return Ok(None);
        }
        let value = self.call("get_text", window)?;
        let text = value["text"].as_str().context("clipboard_copy_failed")?;
        if text.is_empty() && started.elapsed() < Duration::from_secs(3) {
            self.copied = Some((window, id, started));
            return Ok(None);
        }
        paneferry_protocol::validate_text(text).map(|_| {
            Some(CopiedText {
                window_id: window,
                request_id: id,
                text: text.into(),
                bundle: None,
            })
        })
    }
    fn paste_bundle(&mut self, _window: u32, _transfer: &str) -> Result<()> {
        bail!("wayland_binary_clipboard_unavailable")
    }
}
impl Drop for Backend {
    fn drop(&mut self) {
        self.input.release_all();
        self.streams.get_mut().clear();
    }
}

/// Do not silently forward a known native instance to another display when the
/// compositor bridge is missing. No profile files, histories or tabs are read.
pub fn native_process_running(app: &crate::discovery::DesktopApp) -> bool {
    use std::{fs, io::Read, path::Path};
    let Some(name) = Path::new(&app.executable).file_name() else {
        return false;
    };
    let Ok(processes) = fs::read_dir("/proc") else {
        return false;
    };
    processes.flatten().any(|p| {
        let Some(pid) = p.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
            return false;
        };
        let Ok(identity) = process_identity(pid) else {
            return false;
        };
        if identity.executable.file_name() != Some(name) {
            return false;
        }
        let Ok(file) = fs::File::open(p.path().join("environ")) else {
            return false;
        };
        let mut env = Vec::new();
        if file.take(128 * 1024).read_to_end(&mut env).is_err() {
            return false;
        }
        env.split(|b| *b == 0)
            .any(|s| s == b"GDK_BACKEND=wayland" || s == b"MOZ_ENABLE_WAYLAND=1")
    })
}

/// Xwayland keeps XComposite capture and clipboard. Geometry and input targets
/// use compositor objects bound to the approved XID/PID/start-time identity.
pub struct X11Geometry {
    rpc: RefCell<Rpc>,
    identity: ProcessIdentity,
    root_xid: u32,
    input_targets: RefCell<HashMap<u32, u32>>,
    input_priority: bool,
}
impl X11Geometry {
    fn compositor_id(windows: &Value, pid: u32, xid: u32) -> Option<&str> {
        windows.as_array()?.iter().find_map(|window| {
            (window["xwindow"] == xid && window["pid"] == pid)
                .then(|| window["id"].as_str())
                .flatten()
                .filter(|id| id.parse::<u64>().is_ok())
        })
    }

    pub fn connect(
        pid: u32,
        xid: u32,
    ) -> Result<Option<Box<dyn paneferry_backend_x11::DesktopGeometry>>> {
        let mut rpc = Rpc::new()?;
        let values = match rpc.call(json!({"op":"list"})) {
            Ok(value) => value,
            Err(_) => return Ok(None), // Other desktops retain their EWMH path.
        };
        let Some(compositor_id) = Self::compositor_id(&values, pid, xid) else {
            return Ok(None);
        };
        let identity = process_identity(pid)?;
        let lease = rpc.call(json!({"op":"acquire","id":compositor_id,"pid":pid}))?;
        Ok(Some(Box::new(Self {
            rpc: RefCell::new(rpc),
            identity,
            root_xid: xid,
            input_targets: RefCell::new(HashMap::new()),
            input_priority: lease["window"]["bridge_version"].as_u64().unwrap_or(0) >= 12,
        })))
    }
    fn scope(&self, xid: u32) -> Result<Value> {
        if process_identity(self.identity.pid).ok().as_ref() != Some(&self.identity) {
            bail!("approved existing process unavailable")
        }
        let mut result = self.rpc.borrow_mut().call(json!({"op":"scope"}));
        if result
            .as_ref()
            .is_err_and(|e| e.to_string() == "unknown window")
        {
            let mut rpc = Rpc::new()?;
            // Mutter replaces its window ID when an Xwayland window is
            // unmapped and shown again, even when its XID and process survive.
            // A released lease cannot be reacquired using the original ID.
            let windows = rpc.call(json!({"op":"list"}))?;
            let compositor_id =
                Self::compositor_id(&windows, self.identity.pid, xid).context("unknown window")?;
            rpc.call(json!({"op":"acquire","id":compositor_id,"pid":self.identity.pid}))?;
            result = rpc.call(json!({"op":"scope"}));
            if process_identity(self.identity.pid).ok().as_ref() != Some(&self.identity) {
                bail!("approved existing process unavailable")
            }
            self.rpc.replace(rpc);
        }
        result
    }
    fn scoped(&self, xid: u32) -> Result<bool> {
        Ok(self
            .scope(xid)?
            .as_array()
            .is_some_and(|scope| scope.iter().any(|w| w["xwindow"] == xid)))
    }
    fn check_input(&self, motion: bool) -> Result<()> {
        if self.input_priority {
            self.rpc
                .borrow_mut()
                .call(json!({"op":"check_input","motion":motion}))?;
        }
        Ok(())
    }
}
impl paneferry_backend_x11::DesktopGeometry for X11Geometry {
    fn input_target(&self, window: u32, focus: bool) -> Result<bool> {
        let Some(id) = self.input_targets.borrow().get(&window).copied() else {
            if focus {
                self.check_input(false)?;
            }
            return Ok(false);
        };
        if process_identity(self.identity.pid).ok().as_ref() != Some(&self.identity) {
            bail!("approved existing process unavailable")
        }
        // The lease and stable compositor object are checked by the bridge.
        // Do not reacquire/rebind here: a reused XID must fail until a trusted
        // XRES-backed metadata scan approves the replacement.
        if focus {
            self.rpc
                .borrow_mut()
                .call(json!({"op":"focus","window_id":id}))?;
        } else {
            let scope = self.rpc.borrow_mut().call(json!({"op":"scope"}))?;
            anyhow::ensure!(
                scope.as_array().is_some_and(|s| s
                    .iter()
                    .any(|w| w["xwindow"] == window && w["window_id"] == id)),
                "unknown window"
            );
        }
        Ok(true)
    }
    fn logical_layout(
        &self,
        owners: &HashMap<u32, u32>,
    ) -> Result<HashMap<u32, paneferry_backend_x11::LogicalLayout>> {
        let values = self.scope(self.root_xid)?;
        let mut result = HashMap::new();
        let mut targets = HashMap::new();
        for window in values.as_array().context("wayland_bridge_failed")? {
            let Some(xid) = window["xwindow"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
            else {
                continue;
            };
            // Older bridges that omit client geometry retain their raw path.
            let Some(width) = window["client_width"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
            else {
                continue;
            };
            let Some(height) = window["client_height"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
            else {
                continue;
            };
            paneferry_protocol::dimensions(width, height)?;
            let x = i32::try_from(
                window["client_x"]
                    .as_i64()
                    .context("wayland_bridge_failed")?,
            )?;
            let y = i32::try_from(
                window["client_y"]
                    .as_i64()
                    .context("wayland_bridge_failed")?,
            )?;
            result.insert(
                xid,
                paneferry_backend_x11::LogicalLayout {
                    x,
                    y,
                    width,
                    height,
                },
            );
            if let Some(id) = window["window_id"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|_| owners.get(&xid).is_some_and(|pid| window["pid"] == *pid))
            {
                targets.insert(xid, id);
            }
        }
        self.input_targets.replace(targets);
        Ok(result)
    }
    fn resize(&self, window: u32, width: u32, height: u32) -> Result<bool> {
        if !self.scoped(window)? {
            return Ok(false);
        }
        self.rpc
            .borrow_mut()
            .call(json!({"op":"resize_x11","xwindow":window,"width":width,"height":height}))?;
        Ok(true)
    }
    fn pointer(
        &self,
        window: u32,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        button: u8,
    ) -> Result<Option<(i32, i32)>> {
        let id = self.input_targets.borrow().get(&window).copied();
        if process_identity(self.identity.pid).ok().as_ref() != Some(&self.identity) {
            bail!("approved existing process unavailable")
        }
        let mut request =
            json!({"op":"locate_x11","x":x,"y":y,"width":width,"height":height,"button":button});
        if let Some(id) = id {
            request["window_id"] = json!(id);
        } else {
            // The backend retains fresh XRES checks on this legacy path. Keep
            // compositor coordinate conversion/panning even without a binding.
            if !self.scoped(window)? {
                self.check_input(button == 0)?;
                return Ok(None);
            }
            request["xwindow"] = json!(window);
        }
        let point = self.rpc.borrow_mut().call(request)?;
        let x = i32::try_from(point["x"].as_i64().context("wayland_bridge_failed")?)?;
        let y = i32::try_from(point["y"].as_i64().context("wayland_bridge_failed")?)?;
        Ok(Some((x, y)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list_fixture(
        answers: &'static [&str],
    ) -> Result<(Rpc, std::thread::JoinHandle<Result<()>>)> {
        let (client, server) = UnixStream::pair()?;
        client.set_read_timeout(Some(Duration::from_secs(2)))?;
        server.set_read_timeout(Some(Duration::from_secs(2)))?;
        let fixture = std::thread::spawn(move || -> Result<()> {
            let mut wire = BufReader::new(server);
            for answer in answers {
                let line = read_line_limit(&mut wire, 4096)?.context("missing request")?;
                assert_eq!(
                    serde_json::from_slice::<Value>(&line)?,
                    json!({"op":"list"})
                );
                if answer.is_empty() {
                    wire.get_mut().shutdown(std::net::Shutdown::Write)?;
                } else {
                    writeln!(wire.get_mut(), "{answer}")?;
                }
            }
            assert!(read_line_limit(&mut wire, 4096)?.is_none());
            Ok(())
        });
        Ok((
            Rpc {
                child: Command::new("sleep").arg("3").spawn()?,
                wire: BufReader::new(client),
            },
            fixture,
        ))
    }

    #[test]
    fn list_helper_reuses_only_healthy_connections_and_retries_cached_failure_once() -> Result<()> {
        const OK: &str = r#"{"result":[]}"#;
        const ERROR: &str = r#"{"error":"wayland_bridge_unavailable"}"#;
        let mut cache = None;
        let (first, first_wire) = list_fixture(&[OK, OK, ""])?;
        cached_list(&mut cache, || Ok(first))?;
        cached_list(&mut cache, || panic!("unnecessary respawn"))?;
        let (second, second_wire) = list_fixture(&[OK, ERROR])?;
        cached_list(&mut cache, || Ok(second))?;
        first_wire.join().unwrap()?;

        let (failed, failed_wire) = list_fixture(&[ERROR])?;
        let result = cached_list(&mut cache, || Ok(failed));
        assert_eq!(
            result.err().unwrap().to_string(),
            "wayland_bridge_unavailable"
        );
        assert!(cache.is_none());
        second_wire.join().unwrap()?;
        failed_wire.join().unwrap()?;
        let (last, last_wire) = list_fixture(&[OK])?;
        cached_list(&mut cache, || Ok(last))?;
        drop(cache);
        last_wire.join().unwrap()
    }

    #[test]
    fn launch_and_repeated_inventory_share_the_same_helper() -> Result<()> {
        let (client, server) = UnixStream::pair()?;
        client.set_read_timeout(Some(Duration::from_secs(2)))?;
        server.set_read_timeout(Some(Duration::from_secs(2)))?;
        let fixture = std::thread::spawn(move || -> Result<()> {
            let mut wire = BufReader::new(server);
            for op in ["list", "activate_app", "list", "list"] {
                let line = read_line_limit(&mut wire, 4096)?.context("missing request")?;
                let request: Value = serde_json::from_slice(&line)?;
                assert_eq!(request["op"], op);
                wire.get_mut().write_all(b"{\"result\":[]}\n")?;
            }
            Ok(())
        });
        let mut discovery = ApplicationDiscovery {
            rpc: Some(Rpc {
                child: Command::new("sleep").arg("3").spawn()?,
                wire: BufReader::new(client),
            }),
        };
        assert!(discovery.inventory(&[])?.is_empty());
        discovery.activate_application("fixture.desktop")?;
        for _ in 0..2 {
            assert!(discovery.inventory(&[])?.is_empty());
        }
        fixture.join().unwrap()
    }
    #[test]
    fn bridge_resource_errors_keep_the_public_retry_code() {
        for code in ["session_limit", "session_controlled", "window_unavailable"] {
            assert_eq!(crate::request_error::code(bridge_error(code)), code);
        }
        assert_eq!(
            bridge_error("private diagnostic contents"),
            "wayland_bridge_failed"
        );
    }
    #[test]
    #[cfg(target_os = "linux")]
    fn x11_input_uses_pinned_compositor_objects_and_rejects_xid_reuse() -> Result<()> {
        use paneferry_backend_x11::DesktopGeometry;
        let (client, server) = UnixStream::pair()?;
        client.set_read_timeout(Some(Duration::from_secs(2)))?;
        let fixture = std::thread::spawn(move || -> Result<Vec<Value>> {
            let mut wire = BufReader::new(server);
            let mut requests = vec![];
            for answer in [
                json!({"result":{}}),
                json!({"result":{"x":12,"y":34}}),
                // Same XID, different compositor object: never rebind on input.
                json!({"result":[{"xwindow":42,"window_id":88}]}),
                json!({"error":"window_unavailable"}),
                json!({"error":"local_input_active"}),
                json!({"result":[{"xwindow":42,"window_id":77}]}),
                json!({"result":{"x":12,"y":34}}),
            ] {
                let line = read_line_limit(&mut wire, 4096)?.context("missing request")?;
                requests.push(serde_json::from_slice(&line)?);
                serde_json::to_writer(wire.get_mut(), &answer)?;
                wire.get_mut().write_all(b"\n")?;
            }
            Ok(requests)
        });
        let geometry = X11Geometry {
            rpc: RefCell::new(Rpc {
                child: Command::new("sleep").arg("3").spawn()?,
                wire: BufReader::new(client),
            }),
            identity: process_identity(std::process::id())?,
            root_xid: 42,
            input_targets: RefCell::new(HashMap::from([(42, 77)])),
            input_priority: true,
        };
        assert!(geometry.input_target(42, true)?);
        assert_eq!(geometry.pointer(42, 1, 2, 100, 100, 0)?, Some((12, 34)));
        assert_eq!(
            geometry.input_target(42, false).unwrap_err().to_string(),
            "unknown window"
        );
        assert_eq!(
            geometry.input_target(42, true).unwrap_err().to_string(),
            "unknown window"
        );
        assert_eq!(
            geometry.input_target(43, true).unwrap_err().to_string(),
            "local_input_active",
            "fallback focus must respect local input"
        );
        geometry.input_targets.borrow_mut().clear();
        assert_eq!(geometry.pointer(42, 1, 2, 100, 100, 1)?, Some((12, 34)));
        let requests = fixture.join().unwrap()?;
        assert_eq!(requests[0], json!({"op":"focus","window_id":77}));
        assert_eq!(requests[1]["op"], "locate_x11");
        assert_eq!(requests[1]["window_id"], 77);
        assert!(requests[..4].iter().all(|r| r.get("xwindow").is_none()));
        assert_eq!(requests[2]["op"], "scope");
        assert_eq!(
            requests[3], requests[0],
            "no list/acquire fallback during input"
        );
        assert_eq!(requests[4], json!({"op":"check_input","motion":false}));
        assert_eq!(requests[5]["op"], "scope");
        assert_eq!(requests[6]["xwindow"], 42);
        assert_eq!(requests[6]["button"], 1);
        assert!(requests[5].get("window_id").is_none());
        Ok(())
    }
    #[test]
    fn reacquire_uses_current_compositor_id_for_the_same_process_and_xid() {
        let windows = json!([
            {"id":"987", "pid":123, "xwindow":42},
            {"id":"654", "pid":124, "xwindow":43}
        ]);
        assert_eq!(X11Geometry::compositor_id(&windows, 123, 42), Some("987"));
        assert_eq!(X11Geometry::compositor_id(&windows, 124, 42), None);
        assert_eq!(X11Geometry::compositor_id(&windows, 123, 43), None);
        assert_eq!(
            X11Geometry::compositor_id(&json!([{"id":"bad", "pid":123, "xwindow":42}]), 123, 42),
            None
        );
    }
    fn window_info() -> Value {
        json!({
            "id":"42", "window_id":1, "pid":123, "app_id":"fixture.desktop", "name":"Fixture", "title":"Fixture",
            "native":true, "x":10, "y":20, "width":700, "height":450,
            "buffer_x":-16, "buffer_y":-6, "buffer_width":752, "buffer_height":502,
            "max_width":1548, "max_height":848, "parent_id":null, "minimized":false, "scale":2.0
        })
    }
    #[test]
    fn inventory_focus_is_optional_and_never_set_for_minimized_windows() {
        let mut value = window_info();
        value["window_kind"] = json!("window");
        for version in [17, 18] {
            value["bridge_version"] = json!(version);
            let legacy: Info = serde_json::from_value(value.clone()).unwrap();
            assert!(!legacy.focused);
        }
        value["focused"] = json!(true);
        let mut target = Target {
            info: serde_json::from_value(value).unwrap(),
            identity: ProcessIdentity {
                pid: 123,
                started: 1,
                executable: "/bin/fixture".into(),
            },
            catalog_id: None,
            icon: None,
        };
        assert_eq!(target.public(false, None)["focused"], true);
        target.info.minimized = true;
        assert_eq!(target.public(false, None)["focused"], false);
    }
    #[test]
    fn validates_frame_offsets_without_overflow_or_clipping() {
        let info: Info = serde_json::from_value(window_info()).unwrap();
        assert!(info.validate().is_ok());
        let mut popup = info.clone();
        popup.bridge_version = 3;
        popup.window_kind = "tooltip".into();
        popup.parent_id = Some(42);
        popup.scale = 1.5;
        popup.stack_order = 7;
        assert!(popup.validate().is_ok());
        assert!(popup.is_popup());
        let placement = popup.presentation().unwrap();
        assert_eq!(
            (placement.x, placement.y, placement.width, placement.height),
            (10.0, 20.0, 700.0, 450.0)
        );
        assert_eq!(placement.order, 7);
        popup.window_kind = "guessed_by_application_name".into();
        assert!(popup.validate().is_err());
        assert_eq!(info.presentation().unwrap().kind, "window");
        let mut legacy = info.clone();
        legacy.parent_id = Some(42);
        assert_eq!(legacy.presentation().unwrap().kind, "dialog");
        let mut bad = info.clone();
        bad.buffer_x = i32::MIN;
        assert!(bad.validate().is_err());
        bad = info.clone();
        bad.buffer_height = 451;
        assert!(bad.validate().is_err());
        bad = info.clone();
        bad.x = i32::MAX;
        bad.buffer_x = i32::MAX - 26;
        assert!(bad.validate().is_err());
        bad = info.clone();
        bad.scale = f64::NAN;
        assert!(bad.validate().is_err());
    }
}
