mod policy;
use crate::runtime::{blocking, resolve_target, MutexExt};
use crate::{network::Device, LaunchResult};
use paneferry_transport::{self as transport, DesktopWindowInfo};
pub use policy::{Mode, Rule};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tauri::Manager;

const ACTIVE_POLL: Duration = Duration::from_millis(250);
const IDLE_POLL: Duration = Duration::from_secs(1);
const MIN_POLL_PAUSE: Duration = Duration::from_millis(50);

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Preference {
    pub peer_id: String,
    pub application_key: String,
    pub name: String,
    pub rule: Rule,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DevicePreference {
    peer_id: String,
    enabled: bool,
    video_fps: u8,
}
impl DevicePreference {
    fn validate(&self) -> Result<(), String> {
        Device {
            peer_id: self.peer_id.clone(),
        }
        .validate()
        .map_err(|e| e.to_string())?;
        crate::requested_video_fps(Some(self.video_fps)).map_err(|e| e.to_string())?;
        Ok(())
    }
}
fn default_true() -> bool {
    true
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Settings {
    #[serde(default = "default_true")]
    follow_same_app: bool,
    rules: Vec<Preference>,
    devices: Vec<DevicePreference>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            follow_same_app: default_true(),
            rules: vec![],
            devices: vec![],
        }
    }
}
impl Settings {
    fn takeover(&self, peer_id: &str) -> Option<&DevicePreference> {
        self.devices
            .iter()
            .find(|d| d.peer_id == peer_id && d.enabled)
    }
    fn effective_rule(&self, peer_id: &str, key: &str) -> Option<Rule> {
        let saved = self
            .rules
            .iter()
            .find(|p| p.peer_id == peer_id && p.application_key == key);
        match saved.map(|p| &p.rule) {
            Some(rule) if rule.mode == Mode::Off => None,
            Some(rule) if rule.mode == Mode::SameApp => Some(Rule::same_app(key)),
            Some(rule) => Some(rule.clone()),
            None => self.follow_same_app.then(|| Rule::same_app(key)),
        }
    }
}
#[derive(Deserialize)]
#[serde(untagged)]
enum StoredSettings {
    Legacy(Vec<Preference>),
    Current(Settings),
}
impl Preference {
    fn validate(&self) -> Result<(), String> {
        Device {
            peer_id: self.peer_id.clone(),
        }
        .validate()
        .map_err(|e| e.to_string())?;
        transport::validate_id(&self.application_key).map_err(|e| e.to_string())?;
        if self.name.is_empty() || self.name.len() > 1024 {
            return Err("应用名称无效。".into());
        }
        self.rule.validate()
    }
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub follow_same_app: bool,
    pub rules: Vec<Preference>,
    pub connected_applications: Vec<String>,
    pub warning: String,
    pub takeover_enabled: bool,
    pub managed_windows: usize,
}
#[derive(Clone)]
pub struct Source {
    pub application_key: String,
    pub target_id: String,
}
#[derive(Clone)]
struct Host {
    source: Source,
    pid: u32,
    registration: u64,
    fps: u8,
    stop: Option<std::sync::mpsc::Sender<()>>,
}
#[derive(Default)]
struct Data {
    planner: policy::Planner,
    hosts: HashMap<String, Host>,
    windows: Vec<DesktopWindowInfo>,
    manual: HashMap<String, String>,
    waiting: usize,
    revision: u64,
    connected: HashSet<String>,
    had_connection: bool,
    warning: String,
    connection_failures: BTreeMap<String, String>,
    disconnecting: bool,
}
impl Data {
    fn fill_window_icon(&self, window: &mut DesktopWindowInfo) {
        // Legacy inventories can contain a sibling's icon. A lite inventory
        // can pass None: attaching to a running application reuses its Dock icon.
        if let (None, Some(key)) = (&window.icon_png, &window.application_key) {
            window.icon_png = self
                .windows
                .iter()
                .filter(|w| w.application_key.as_ref() == Some(key))
                .find_map(|w| w.icon_png.clone());
        }
    }
    fn refresh_connection_failures(&mut self, windows: &[DesktopWindowInfo]) {
        self.connection_failures
            .retain(|id, _| windows.iter().any(|w| &w.id == id && !w.controlled));
    }
}
pub struct Peer {
    pub gate: tokio::sync::Mutex<()>,
    data: Mutex<Data>,
    clock: Instant,
    wake: tokio::sync::Notify,
    forgotten: tokio::sync::watch::Sender<bool>,
}
impl Peer {
    fn new() -> Self {
        Self {
            gate: tokio::sync::Mutex::new(()),
            data: Mutex::new(Data::default()),
            clock: Instant::now(),
            wake: tokio::sync::Notify::new(),
            forgotten: tokio::sync::watch::Sender::default(),
        }
    }
    pub fn check_active(&self) -> Result<(), transport::Error> {
        if *self.forgotten.borrow() {
            Err(transport::Error::PairingRequired)
        } else {
            Ok(())
        }
    }
    async fn poll<F: std::future::Future<Output = ()>>(
        &self,
        service: &Service,
        peer_id: &str,
        mut tick: impl FnMut(u64) -> F,
    ) {
        let mut cancelled = self.forgotten.subscribe();
        // Cancel both the sleep and any in-flight inventory/launch future.
        tokio::select! {
            biased;
            _ = cancelled.wait_for(|v| *v) => (),
            _ = async {
                loop {
                    // Subscribe before inspecting the rules so a change cannot
                    // get lost between the decision and the sleep.
                    let changed = self.wake.notified();
                    let revision = service.poll_revision(peer_id, &mut self.data.lock_recover());
                    let delay = if let Some(revision) = revision {
                        let started = tokio::time::Instant::now();
                        tick(revision).await;
                        // Count the inventory RTT toward the period. Never
                        // overlap requests or catch up missed ticks in a burst.
                        ACTIVE_POLL.saturating_sub(started.elapsed()).max(MIN_POLL_PAUSE)
                    } else {
                        IDLE_POLL
                    };
                    tokio::select! {
                        _ = changed => (),
                        _ = tokio::time::sleep(delay) => (),
                    }
                }
            } => (),
        }
    }
    fn now(&self) -> u64 {
        self.clock.elapsed().as_millis() as u64
    }
    pub fn manual(self: &Arc<Self>, request: &str, target: &str) -> Manual {
        let mut data = self.data.lock_recover();
        data.waiting += 1;
        data.revision += 1;
        data.manual.insert(request.into(), target.into());
        Manual {
            peer: self.clone(),
            request: request.into(),
        }
    }
    pub fn existing(&self, target: &str, session: Option<&str>) -> Option<LaunchResult> {
        let data = self.data.lock_recover();
        let mut matches = data.hosts.iter().filter(|(id, host)| {
            session.map_or_else(
                || {
                    host.source.target_id == target
                        || data
                            .windows
                            .iter()
                            .any(|w| w.id == target && w.session_id.as_deref() == Some(id.as_str()))
                        || !target.starts_with("window-")
                            && !target.starts_with("wayland-")
                            && host.source.application_key == target
                },
                |session| session == id.as_str(),
            )
        });
        let (id, host) = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        Some(LaunchResult {
            session_id: Some(id.clone()),
            display: None,
            pid: host.pid,
            message: "该窗口已连接，继续使用现有接收窗口。".into(),
        })
    }
    pub fn register(&self, session: &str, source: Source, pid: u32, fps: u8) -> u64 {
        let mut data = self.data.lock_recover();
        data.revision += 1;
        let registration = data.revision;
        data.hosts.insert(
            session.into(),
            Host {
                source,
                pid,
                registration,
                fps,
                stop: None,
            },
        );
        if data.waiting == 0 {
            self.wake.notify_waiters();
        }
        registration
    }
    pub fn set_stop(&self, session: &str, registration: u64, stop: std::sync::mpsc::Sender<()>) {
        let mut data = self.data.lock_recover();
        // A spawn_blocking already in progress can finish after cancellation.
        if *self.forgotten.borrow() {
            let _ = stop.send(());
            return;
        }
        if let Some(host) = data
            .hosts
            .get_mut(session)
            .filter(|h| h.registration == registration)
        {
            host.stop = Some(stop);
        }
    }
    fn disconnect_all(&self) {
        let mut data = self.data.lock_recover();
        data.disconnecting = !data.hosts.is_empty();
        data.revision += 1;
        for host in data.hosts.values() {
            if let Some(stop) = &host.stop {
                let _ = stop.send(());
            }
        }
    }
    pub fn closed(&self, session: &str, pid: u32, registration: u64) {
        let mut data = self.data.lock_recover();
        if !data
            .hosts
            .get(session)
            .is_some_and(|h| h.pid == pid && h.registration == registration)
        {
            return;
        }
        let host = data.hosts.remove(session).unwrap();
        data.revision += 1;
        data.connected.remove(session);
        let mut ids: Vec<_> = data
            .windows
            .iter()
            .filter(|w| w.session_id.as_deref() == Some(session))
            .map(|w| w.id.clone())
            .collect();
        ids.push(host.source.target_id);
        data.planner.dismiss(&ids, session, self.now());
    }
}
pub struct Manual {
    peer: Arc<Peer>,
    request: String,
}
impl Manual {
    pub fn resolve(&self) {
        self.peer.data.lock_recover().manual.remove(&self.request);
    }
}
impl Drop for Manual {
    fn drop(&mut self) {
        // An interrupted/unknown launch keeps its target reserved until the
        // same idempotent request is resolved. It cannot be stolen by a scan.
        let mut data = self.peer.data.lock_recover();
        data.waiting -= 1;
        // Registration can precede release of the manual launch reservation.
        if data.waiting == 0 {
            self.peer.wake.notify_waiters();
        }
    }
}

pub struct Service {
    path: PathBuf,
    settings: Mutex<Settings>,
    writes: Mutex<()>,
    peers: Mutex<HashMap<String, Arc<Peer>>>,
    settings_warning: Mutex<String>,
}
impl Service {
    pub fn start(&self, app: &tauri::AppHandle) {
        let devices = self.settings.lock_recover().devices.clone();
        for device in devices.into_iter().filter(|d| d.enabled) {
            self.peer(
                app,
                &Device {
                    peer_id: device.peer_id,
                },
            );
        }
    }
    fn takeover(&self, peer_id: &str) -> Option<DevicePreference> {
        self.settings.lock_recover().takeover(peer_id).cloned()
    }
    pub fn configured_for(&self, peer_id: &str, application_key: &str) -> bool {
        let settings = self.settings.lock_recover();
        settings.takeover(peer_id).is_some()
            || settings.effective_rule(peer_id, application_key).is_some()
    }
    pub async fn prepare_baseline(&self, app: &tauri::AppHandle, endpoint: &Device, peer: &Peer) {
        {
            let mut data = peer.data.lock_recover();
            if self.takeover(&endpoint.peer_id).is_some() && data.planner.armed {
                return;
            }
            if self.active_rules(&endpoint.peer_id, &data).is_empty() {
                data.planner.disarm();
                data.had_connection = false;
            }
        }
        let Ok(target) = resolve_target(app, endpoint).await else {
            return;
        };
        let Ok(snapshot) = transport::desktop_windows_lite(&target).await else {
            return;
        };
        self.record_launch_inventory(&endpoint.peer_id, peer, snapshot);
    }
    fn record_launch_inventory(
        &self,
        peer_id: &str,
        peer: &Peer,
        snapshot: transport::DesktopWindows,
    ) {
        if snapshot.unavailable_reason.is_none() {
            let mut data = peer.data.lock_recover();
            // Record existing windows and focus before the new app joins.
            // Only already connected apps can contribute pending work here.
            let current = self.rules_for(peer_id, &data, true);
            data.planner
                .observe(&snapshot.windows, &current, peer.now());
            data.windows = snapshot.windows;
        }
    }
    pub fn open(path: PathBuf) -> Self {
        Self::load(path.clone()).unwrap_or_else(|error| Self {
            path,
            writes: Mutex::new(()),
            // A damaged file may contain explicit opt-outs. Keep automatic
            // connections disabled until the user saves new settings.
            settings: Mutex::new(Settings {
                follow_same_app: false,
                ..Settings::default()
            }),
            peers: Mutex::new(HashMap::new()),
            settings_warning: Mutex::new(format!("{error} 自动接入已停用，请重新保存设置。")),
        })
    }
    pub fn load(path: PathBuf) -> Result<Self, String> {
        let stored = match crate::settings::read::<StoredSettings>(&path) {
            Ok(stored) => stored,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                StoredSettings::Current(Settings::default())
            }
            Err(_) => return Err("自动接入设置无法读取。".into()),
        };
        let settings = match stored {
            StoredSettings::Legacy(rules) => Settings {
                rules,
                ..Settings::default()
            },
            StoredSettings::Current(settings) => settings,
        };
        if settings.rules.len() > 256 || settings.devices.len() > 64 {
            return Err("自动接入设置数量超限。".into());
        }
        let mut identities = HashSet::new();
        for rule in &settings.rules {
            rule.validate()?;
            if !identities.insert((&rule.peer_id, &rule.application_key)) {
                return Err("自动接入应用设置重复。".into());
            }
        }
        let mut devices = HashSet::new();
        for device in &settings.devices {
            device.validate()?;
            if !devices.insert(&device.peer_id) {
                return Err("全窗口接管设置重复。".into());
            }
        }
        Ok(Self {
            path,
            writes: Mutex::new(()),
            settings: Mutex::new(settings),
            peers: Mutex::new(HashMap::new()),
            settings_warning: Mutex::new(String::new()),
        })
    }
    pub fn peer(&self, app: &tauri::AppHandle, endpoint: &Device) -> Arc<Peer> {
        let mut peers = self.peers.lock_recover();
        if let Some(peer) = peers.get(&endpoint.peer_id) {
            return peer.clone();
        }
        let peer = Arc::new(Peer::new());
        peers.insert(endpoint.peer_id.clone(), peer.clone());
        let (handle, device, worker) = (app.clone(), endpoint.clone(), peer.clone());
        tauri::async_runtime::spawn(async move {
            worker
                .poll(&handle.state::<Service>(), &device.peer_id, |revision| {
                    tick(&handle, &device, &worker, revision)
                })
                .await;
        });
        peer
    }
    pub fn forget(&self, peer_id: &str) {
        let peer = self.peers.lock_recover().remove(peer_id);
        if let Some(peer) = peer {
            peer.forgotten.send_replace(true);
            peer.disconnect_all();
        }
        // Never re-arm takeover on the next launcher start. Even a failed
        // persistence operation must leave the revoked device inactive now.
        let _write = self.writes.lock_recover();
        let next = {
            let mut settings = self.settings.lock_recover();
            let before = (settings.devices.len(), settings.rules.len());
            settings.devices.retain(|d| d.peer_id != peer_id);
            settings.rules.retain(|p| p.peer_id != peer_id);
            if before == (settings.devices.len(), settings.rules.len()) {
                return;
            }
            settings.clone()
        };
        if self.persist(&next).is_err() {
            eprintln!("撤销配对后清理自动接入设置失败。");
        }
    }
    fn active_rules(&self, peer_id: &str, data: &Data) -> Vec<Rule> {
        self.rules_for(peer_id, data, false)
    }
    fn poll_revision(&self, peer_id: &str, data: &mut Data) -> Option<u64> {
        data.planner.set_takeover(self.takeover(peer_id).is_some());
        if data.disconnecting && data.hosts.is_empty() {
            data.disconnecting = false;
        }
        // A manual launch may already have armed the baseline but not yet
        // registered the first host. Keep that boundary until it completes.
        if data.waiting > 0 {
            return None;
        }
        if self.active_rules(peer_id, data).is_empty() {
            data.planner.disarm();
            data.had_connection = false;
            data.warning.clear();
            data.connection_failures.clear();
            return None;
        }
        Some(data.revision)
    }
    fn rules_for(&self, peer_id: &str, data: &Data, connected_only: bool) -> Vec<Rule> {
        if data.disconnecting {
            return vec![];
        }
        let settings = self.settings.lock_recover();
        if settings.takeover(peer_id).is_some() {
            return vec![Rule {
                mode: Mode::All,
                applications: vec![],
            }];
        }
        let mut seen = HashSet::new();
        data.hosts
            .iter()
            .filter(|(id, _)| !connected_only || data.connected.contains(*id))
            .map(|(_, h)| h.source.application_key.as_str())
            .filter(|key| seen.insert(*key))
            .filter_map(|key| settings.effective_rule(peer_id, key))
            .collect()
    }
    pub fn status(&self, peer_id: &str) -> Status {
        let settings = self.settings.lock_recover();
        let follow_same_app = settings.follow_same_app;
        let takeover_enabled = settings.takeover(peer_id).is_some();
        let rules = settings
            .rules
            .iter()
            .filter(|p| p.peer_id == peer_id)
            .cloned()
            .collect();
        drop(settings);
        let peers = self.peers.lock_recover();
        let Some(peer) = peers.get(peer_id) else {
            return Status {
                follow_same_app,
                rules,
                connected_applications: vec![],
                warning: self.settings_warning.lock_recover().clone(),
                takeover_enabled,
                managed_windows: 0,
            };
        };
        let data = peer.data.lock_recover();
        let mut connected: Vec<_> = data
            .hosts
            .iter()
            .filter(|(id, _)| data.connected.contains(*id))
            .map(|(_, h)| h.source.application_key.clone())
            .collect();
        connected.sort();
        connected.dedup();
        Status {
            follow_same_app,
            rules,
            takeover_enabled,
            managed_windows: data.hosts.len(),
            connected_applications: connected,
            warning: if !data.warning.is_empty() {
                data.warning.clone()
            } else if let Some(message) = data.connection_failures.values().next() {
                message.clone()
            } else {
                self.settings_warning.lock_recover().clone()
            },
        }
    }
    fn save(&self, peer: &Peer, preference: Preference) -> Result<(), String> {
        preference.validate()?;
        self.update(Some(peer), |next| {
            next.rules.retain(|p| {
                p.peer_id != preference.peer_id || p.application_key != preference.application_key
            });
            next.rules.push(preference);
        })
    }
    fn save_device(&self, peer: &Peer, device: DevicePreference) -> Result<(), String> {
        device.validate()?;
        self.update(Some(peer), |next| {
            next.devices.retain(|d| d.peer_id != device.peer_id);
            next.devices.push(device);
        })
    }
    fn save_follow_same_app(&self, enabled: bool) -> Result<(), String> {
        self.update(None, |next| next.follow_same_app = enabled)?;
        // Invalidate inventories started with the old default on every device.
        // If the last rule was disabled, a quick re-enable needs a new baseline.
        for (id, peer) in self.peers.lock_recover().iter() {
            let mut data = peer.data.lock_recover();
            data.revision += 1;
            if self.active_rules(id, &data).is_empty() {
                data.planner.disarm();
                data.had_connection = false;
            }
            peer.wake.notify_waiters();
        }
        Ok(())
    }
    fn update(
        &self,
        peer: Option<&Peer>,
        update: impl FnOnce(&mut Settings),
    ) -> Result<(), String> {
        let _write = self.writes.lock_recover();
        if let Some(peer) = peer {
            peer.check_active().map_err(|e| e.to_string())?;
        }
        let mut next = self.settings.lock_recover().clone();
        update(&mut next);
        if next.rules.len() > 256 || next.devices.len() > 64 {
            return Err("自动接入设置已达到上限。".into());
        }
        self.persist(&next)?;
        *self.settings.lock_recover() = next;
        self.settings_warning.lock_recover().clear();
        Ok(())
    }
    fn persist(&self, next: &Settings) -> Result<(), String> {
        crate::settings::save(&self.path, next).map_err(|_| "自动接入设置保存失败。".into())
    }
}

#[tauri::command]
pub fn automatic_window_status(app: tauri::AppHandle, endpoint: Device) -> Result<Status, String> {
    endpoint.validate().map_err(|e| e.to_string())?;
    Ok(app.state::<Service>().status(&endpoint.peer_id))
}

#[tauri::command]
pub async fn set_follow_same_app(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
    blocking(move || app.state::<Service>().save_follow_same_app(enabled)).await
}

async fn save_device(
    app: &tauri::AppHandle,
    peer: &Arc<Peer>,
    setting: DevicePreference,
) -> Result<(), String> {
    let (app, peer) = (app.clone(), peer.clone());
    blocking(move || app.state::<Service>().save_device(&peer, setting)).await
}

#[tauri::command]
pub async fn set_device_window_takeover(
    app: tauri::AppHandle,
    endpoint: Device,
    enabled: bool,
    video_fps: u8,
) -> Result<Status, String> {
    endpoint.validate().map_err(|e| e.to_string())?;
    let service = app.state::<Service>();
    let peer = service.peer(&app, &endpoint);
    let _gate = peer.gate.lock().await;
    let setting = DevicePreference {
        peer_id: endpoint.peer_id.clone(),
        enabled,
        video_fps,
    };
    save_device(&app, &peer, setting).await?;
    {
        let mut data = peer.data.lock_recover();
        data.planner.set_takeover(enabled);
        data.revision += 1;
    }
    peer.wake.notify_waiters();
    Ok(service.status(&endpoint.peer_id))
}

#[tauri::command]
pub async fn disconnect_device_windows(
    app: tauri::AppHandle,
    endpoint: Device,
) -> Result<Status, String> {
    endpoint.validate().map_err(|e| e.to_string())?;
    let service = app.state::<Service>();
    let peer = service.peer(&app, &endpoint);
    let _gate = peer.gate.lock().await;
    let setting = DevicePreference {
        peer_id: endpoint.peer_id.clone(),
        enabled: false,
        video_fps: 30,
    };
    save_device(&app, &peer, setting).await?;
    peer.disconnect_all();
    Ok(service.status(&endpoint.peer_id))
}
#[tauri::command]
pub async fn set_automatic_window_rule(
    app: tauri::AppHandle,
    preference: Preference,
) -> Result<Status, String> {
    preference.validate()?;
    let endpoint = Device {
        peer_id: preference.peer_id.clone(),
    };
    let peer = app.state::<Service>().peer(&app, &endpoint);
    let _gate = peer.gate.lock().await;
    // Establish the old-window boundary before turning the first rule on.
    if preference.rule.mode != Mode::Off {
        app.state::<Service>()
            .prepare_baseline(&app, &endpoint, &peer)
            .await;
    }
    let (handle, owner) = (app.clone(), peer.clone());
    blocking(move || handle.state::<Service>().save(&owner, preference)).await?;
    peer.data.lock_recover().revision += 1;
    peer.wake.notify_waiters();
    Ok(app.state::<Service>().status(&endpoint.peer_id))
}

async fn tick(app: &tauri::AppHandle, endpoint: &Device, peer: &Arc<Peer>, revision: u64) {
    let service = app.state::<Service>();
    let target = match resolve_target(app, endpoint).await {
        Ok(target) => target,
        Err(error) => {
            peer.data.lock_recover().warning = error.to_string();
            return;
        }
    };
    let (snapshot, sessions) = tokio::join!(
        transport::desktop_windows_lite(&target),
        transport::sessions(&target)
    );
    let (snapshot, sessions) = match (snapshot, sessions) {
        (Ok(w), Ok(s)) if w.unavailable_reason.is_none() => (w, s),
        _ => {
            peer.data.lock_recover().warning = "自动接入暂时无法读取远端窗口，正在重试。".into();
            return;
        }
    };
    // A slow inventory must not hold up an explicit Open action. Discard a
    // snapshot if a manual launch or host lifecycle change raced with it.
    let Ok(_gate) = peer.gate.try_lock() else {
        return;
    };
    let candidate = {
        let mut data = peer.data.lock_recover();
        if data.waiting > 0 || data.revision != revision {
            return;
        }
        data.refresh_connection_failures(&snapshot.windows);
        data.windows = snapshot.windows;
        data.connected = sessions
            .iter()
            .filter(|s| s.controlled && data.hosts.contains_key(&s.session_id))
            .map(|s| s.session_id.clone())
            .collect();
        let rules = service.rules_for(&endpoint.peer_id, &data, true);
        if rules.is_empty() {
            data.connection_failures.clear();
            if data.had_connection {
                data.planner.disarm();
            }
            return;
        }
        data.had_connection = true;
        let Data {
            planner, windows, ..
        } = &mut *data;
        planner.observe(windows, &rules, peer.now());
        if data.hosts.len() >= 16 {
            data.warning = "已达到接收窗口资源上限，待接入窗口会在关闭部分窗口后继续连接。".into();
            return;
        }
        if !data.windows.is_empty() && data.windows.iter().all(|w| w.application_key.is_none()) {
            data.warning = "远端版本尚不支持新窗口自动接入，请更新发布端。".into();
            return;
        }
        data.warning.clear();
        let candidate = data.planner.candidate(
            &data.windows,
            &rules,
            data.manual.values().cloned(),
            peer.now(),
        );
        candidate.map(|(mut window, request)| {
            data.fill_window_icon(&mut window);
            // Follow an active application's selected frame-rate cap; do not
            // silently promote a 30-fps connection to 60 fps.
            let fps = service
                .takeover(&endpoint.peer_id)
                .map(|d| d.video_fps)
                .unwrap_or_else(|| data.hosts.values().map(|h| h.fps).min().unwrap_or(30));
            let background = data.planner.background(&window.id);
            (window, request, fps, background)
        })
    };
    let Some((window, request, fps, background)) = candidate else {
        return;
    };
    let key = window
        .application_key
        .clone()
        .or_else(|| window.app_id.clone())
        .unwrap_or_else(|| window.id.clone());
    // The operation gate covers selection, preparation and host registration.
    // A manual request arriving now reuses this exact session after the gate.
    let result = crate::launch_connected(
        peer,
        app,
        endpoint,
        crate::LaunchRequest {
            app_id: window.id.clone(),
            request_id: request,
            render_scale: Some(1),
            scene: None,
            icon_png: window.icon_png,
            app_name: Some(window.name),
            video_fps: Some(fps),
            application_key: Some(key),
            launch_mode: None,
            isolated_window: false,
            background,
        },
    )
    .await;
    let mut data = peer.data.lock_recover();
    match result {
        Ok(_) => {
            data.planner.finish(&window.id, false, peer.now());
            data.connection_failures.remove(&window.id);
        }
        Err(error) => {
            data.planner
                .finish(&window.id, retry_failure(&error), peer.now());
            data.connection_failures
                .insert(window.id, format!("新窗口暂未接入：{}", error.message));
        }
    }
}

fn retry_failure(error: &crate::LaunchFailure) -> bool {
    // A parent scope can temporarily overlap a dialog acquired earlier in the
    // same inventory. Retry after the next inventory/lease release, without
    // stealing ownership or manufacturing a second launch request.
    error.retry_same_request
        || matches!(
            error.code.as_deref(),
            Some("session_limit" | "session_controlled")
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn temporary_scope_and_resource_failures_retry_but_do_not_hide_terminal_failures() {
        for (code, retry) in [
            ("session_limit", true),
            ("session_controlled", true),
            ("window_unavailable", false),
            ("desktop_authorization_denied", false),
        ] {
            let error = crate::LaunchFailure {
                kind: "remote",
                message: code.into(),
                retry_same_request: false,
                code: Some(code.into()),
            };
            assert_eq!(retry_failure(&error), retry, "{code}");
        }
    }
    #[test]
    fn successful_inventory_does_not_hide_a_failed_connection() {
        let service = Service::open(std::env::temp_dir().join(uuid::Uuid::new_v4().to_string()));
        let p = peer();
        service
            .peers
            .lock()
            .unwrap()
            .insert("device".into(), p.clone());
        let mut window: DesktopWindowInfo = serde_json::from_value(serde_json::json!({
            "id":"chooser","window_id":1,"name":"Files","title":"Select",
            "icon_png":null,"minimized":false,"controlled":false
        }))
        .unwrap();
        {
            let mut data = p.data.lock().unwrap();
            data.connection_failures
                .insert("chooser".into(), "connection failed".into());
            data.warning = "inventory failed".into();
        }
        assert_eq!(service.status("device").warning, "inventory failed");
        {
            let mut data = p.data.lock().unwrap();
            data.warning.clear();
            data.refresh_connection_failures(&[window.clone()]);
        }
        assert_eq!(service.status("device").warning, "connection failed");
        window.controlled = true;
        p.data
            .lock()
            .unwrap()
            .refresh_connection_failures(&[window]);
        assert!(service.status("device").warning.is_empty());
        {
            let mut data = p.data.lock().unwrap();
            data.connection_failures
                .insert("closed".into(), "closed failure".into());
            data.refresh_connection_failures(&[]);
        }
        assert!(service.status("device").warning.is_empty());
    }
    fn peer() -> Arc<Peer> {
        Arc::new(Peer::new())
    }
    fn register_application(p: &Peer, session: &str, key: &str) -> u64 {
        p.register(
            session,
            Source {
                application_key: key.into(),
                target_id: session.into(),
            },
            42,
            30,
        )
    }
    fn preference(peer_id: &str, key: &str, mode: Mode) -> Preference {
        Preference {
            peer_id: peer_id.into(),
            application_key: key.into(),
            name: key.into(),
            rule: Rule {
                mode,
                applications: vec![],
            },
        }
    }
    fn window(id: &str, key: &str) -> DesktopWindowInfo {
        serde_json::from_value(serde_json::json!({
            "id": id, "window_id": 1, "application_key": key, "auto_connectable": true,
            "name": key, "title": "test", "minimized": false, "controlled": false
        }))
        .unwrap()
    }
    #[test]
    fn automatic_launch_reuses_only_an_icon_from_the_same_application() {
        let mut other = window("window-1", "browser");
        other.icon_png = Some("browser-icon".into());
        let mut data = Data {
            windows: vec![other],
            ..Default::default()
        };
        let mut candidate = window("window-2", "editor");
        data.fill_window_icon(&mut candidate);
        assert!(candidate.icon_png.is_none());
        let mut editor = window("window-3", "editor");
        editor.icon_png = Some("editor-icon".into());
        data.windows.push(editor);
        data.fill_window_icon(&mut candidate);
        assert_eq!(candidate.icon_png.as_deref(), Some("editor-icon"));
        candidate.icon_png = Some("own-icon".into());
        data.fill_window_icon(&mut candidate);
        assert_eq!(candidate.icon_png.as_deref(), Some("own-icon"));
    }
    #[test]
    fn manual_launch_records_existing_focus_before_adding_the_new_app_rule() {
        let dir = tempfile::tempdir().unwrap();
        let service = Service::load(dir.path().join("settings.json")).unwrap();
        let id = "device";
        for already_armed in [false, true] {
            let p = peer();
            let mut preview = window("preview", "feishu");
            if already_armed {
                register_application(&p, "browser", "browser");
                let mut data = p.data.lock().unwrap();
                data.connected.insert("browser".into());
                data.planner.baseline(std::slice::from_ref(&preview));
            }
            let intent = p.manual("request", "feishu");
            preview.focused = true;
            let mut windows = vec![preview, window("browser-new", "browser")];
            service.record_launch_inventory(
                id,
                &p,
                transport::DesktopWindows {
                    windows: windows.clone(),
                    concurrent_window: false,
                    unavailable_reason: None,
                },
            );
            // A failed read must not look like loss of focus or an unmap.
            service.record_launch_inventory(
                id,
                &p,
                transport::DesktopWindows {
                    windows: vec![],
                    concurrent_window: false,
                    unavailable_reason: Some("desktop_unavailable".into()),
                },
            );
            register_application(&p, "main", "feishu");
            intent.resolve();
            drop(intent);
            let mut data = p.data.lock().unwrap();
            data.connected.insert("main".into());
            let rules = service.rules_for(id, &data, true);
            let planner = &mut data.planner;
            let now = p.now();
            planner.observe(&windows, &rules, now);
            if already_armed {
                let (w, _) = planner
                    .candidate(&windows, &rules, std::iter::empty(), now)
                    .unwrap();
                assert_eq!(w.id, "browser-new");
                planner.finish(&w.id, false, now);
            }
            assert!(planner
                .candidate(&windows, &rules, std::iter::empty(), now)
                .is_none());
            windows[0].focused = false;
            planner.observe(&windows, &rules, now + 1);
            windows[0].focused = true;
            planner.observe(&windows, &rules, now + 2);
            let (w, _) = planner
                .candidate(&windows, &rules, std::iter::empty(), now + 2)
                .unwrap();
            assert_eq!(w.id, "preview");
        }
    }
    #[test]
    fn default_only_polls_with_a_host_and_follows_new_windows_of_connected_apps_once() {
        let dir = tempfile::tempdir().unwrap();
        let service = Service::load(dir.path().join("settings.json")).unwrap();
        let id = "device";
        let p = peer();
        assert!(service.status(id).follow_same_app);
        assert!(service.configured_for(id, "feishu"));
        let mut windows = [
            window("old", "feishu"),
            window("other", "browser"),
            window("preview", "feishu"),
        ];
        {
            let mut data = p.data.lock().unwrap();
            assert!(service.active_rules(id, &data).is_empty());
            assert!(service.poll_revision(id, &mut data).is_none());
        }
        let intent = p.manual("request", "feishu");
        {
            let mut data = p.data.lock().unwrap();
            data.planner.baseline(&windows[..1]);
            assert!(service.poll_revision(id, &mut data).is_none());
            assert!(data.planner.armed, "manual launch still in progress");
        }
        let main = register_application(&p, "main", "feishu");
        intent.resolve();
        drop(intent);
        windows[2].focused = true;
        {
            let mut data = p.data.lock().unwrap();
            assert!(service.poll_revision(id, &mut data).is_some());
            assert!(service.rules_for(id, &data, true).is_empty());
            data.connected.insert("main".into());
            let rules = service.rules_for(id, &data, true);
            assert_eq!(rules, [Rule::same_app("feishu")]);
            data.planner.observe(&windows, &rules, 0);
            let (candidate, _) = data
                .planner
                .candidate(&windows, &rules, std::iter::empty(), 0)
                .unwrap();
            assert_eq!(candidate.id, "preview");
        }
        let preview = register_application(&p, "preview", "feishu");
        assert_eq!(service.active_rules(id, &p.data.lock().unwrap()).len(), 1);
        p.closed("preview", 42, preview);
        {
            let mut data = p.data.lock().unwrap();
            let rules = service.rules_for(id, &data, true);
            // Even if polling paused until the cooldown expired, the same
            // focused preview must stay closed until it loses and regains focus.
            let now = p.now() + policy::CLOSE_COOLDOWN_MS;
            data.planner.observe(&windows, &rules, now);
            assert!(data
                .planner
                .candidate(&windows, &rules, std::iter::empty(), now)
                .is_none());
            windows[2].focused = false;
            data.planner.observe(&windows, &rules, now + 1);
            windows[2].focused = true;
            data.planner.observe(&windows, &rules, now + 2);
            let (candidate, _) = data
                .planner
                .candidate(&windows, &rules, std::iter::empty(), now + 2)
                .unwrap();
            assert_eq!(candidate.id, "preview");
        }
        p.closed("main", 42, main);
        assert!(service
            .poll_revision(id, &mut p.data.lock().unwrap())
            .is_none());
        assert!(service.status(id).rules.is_empty());
    }

    #[test]
    fn legacy_and_current_files_default_on_but_an_explicit_off_survives() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let id = uuid::Uuid::new_v4().to_string();
        let legacy = serde_json::json!([{
            "peerId": id, "applicationKey": "editor", "name": "Editor", "rule": {"mode": "off"}
        }]);
        let current = serde_json::json!({"rules": legacy, "devices": []});
        for value in [legacy, current] {
            fs::write(&path, value.to_string()).unwrap();
            let service = Service::load(path.clone()).unwrap();
            let status = serde_json::to_value(service.status(&id)).unwrap();
            assert_eq!(status["followSameApp"], true);
            assert!(service.configured_for(&id, "browser"));
            assert!(service.configured_for("other", "editor"));
            assert!(!service.configured_for(&id, "editor"));
            let p = peer();
            register_application(&p, "session", "editor");
            assert!(service
                .active_rules(&id, &p.data.lock().unwrap())
                .is_empty());
            service
                .save_device(
                    &p,
                    DevicePreference {
                        peer_id: id.clone(),
                        enabled: true,
                        video_fps: 30,
                    },
                )
                .unwrap();
            assert!(service.configured_for(&id, "editor"));
            assert_eq!(
                service.active_rules(&id, &Data::default())[0].mode,
                Mode::All
            );
        }
    }

    #[test]
    fn global_toggle_persists_invalidates_all_peers_and_preserves_explicit_rules() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let service = Service::load(path.clone()).unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let other = uuid::Uuid::new_v4().to_string();
        let first = peer();
        let second = peer();
        for (device, p) in [(&id, &first), (&other, &second)] {
            service
                .peers
                .lock()
                .unwrap()
                .insert(device.clone(), p.clone());
            register_application(p, "session", "editor");
            p.data.lock().unwrap().planner.baseline(&[]);
        }
        service
            .save(&first, preference(&id, "editor", Mode::SameApp))
            .unwrap();
        service
            .save(&second, preference(&other, "browser", Mode::Off))
            .unwrap();
        service.save_follow_same_app(false).unwrap();
        for p in [&first, &second] {
            assert_eq!(p.data.lock().unwrap().revision, 2);
        }
        assert!(first.data.lock().unwrap().planner.armed);
        assert!(!second.data.lock().unwrap().planner.armed);
        let json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(json["followSameApp"], false);
        assert_eq!(
            json["rules"][0]["rule"],
            serde_json::json!({"mode":"same_app", "applications":[]})
        );
        let loaded = Service::load(path).unwrap();
        assert!(!loaded.status(&id).follow_same_app);
        assert!(loaded.configured_for(&id, "editor"));
        assert!(!loaded.configured_for(&other, "editor"));
        assert_eq!(
            loaded.active_rules(&id, &first.data.lock().unwrap()),
            [Rule::same_app("editor")]
        );
        assert!(loaded
            .active_rules(&other, &second.data.lock().unwrap())
            .is_empty());
        loaded.save_follow_same_app(true).unwrap();
        assert!(loaded.configured_for(&other, "editor"));
        assert!(!loaded.configured_for(&other, "browser"));
    }

    async fn check_poll(
        peer: &Peer,
        service: &Service,
        check: impl AsyncFnOnce(tokio::sync::mpsc::UnboundedReceiver<u64>),
    ) {
        let (send, ticks) = tokio::sync::mpsc::unbounded_channel();
        let poll = peer.poll(service, "device", |revision| {
            send.send(revision).unwrap();
            std::future::ready(())
        });
        tokio::select! {
            biased;
            _ = poll => panic!("unexpected cancellation"),
            result = tokio::time::timeout(Duration::from_secs(5), check(ticks)) => result.unwrap(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn idle_poll_stays_local_and_registration_wakes_it_immediately() {
        let dir = tempfile::tempdir().unwrap();
        let service = Service::load(dir.path().join("settings.json")).unwrap();
        let p = peer();
        check_poll(&p, &service, async |mut ticks| {
            // poll_revision clears stale warnings on the idle housekeeping
            // tick, without ever calling the network callback.
            p.data.lock().unwrap().warning = "stale".into();
            tokio::time::sleep(Duration::from_millis(999)).await;
            assert_eq!(p.data.lock().unwrap().warning, "stale");
            tokio::time::sleep(Duration::from_millis(2)).await;
            assert!(p.data.lock().unwrap().warning.is_empty());
            assert!(ticks.try_recv().is_err());

            let now = tokio::time::Instant::now();
            let registration = register_application(&p, "main", "editor");
            assert_eq!(ticks.recv().await, Some(registration));
            assert_eq!(now.elapsed(), Duration::ZERO);
            assert_eq!(ticks.recv().await, Some(registration));
            assert_eq!(now.elapsed(), Duration::from_millis(250));
            p.closed("main", 42, registration);
            tokio::time::sleep(Duration::from_secs(2)).await;
            assert!(ticks.try_recv().is_err());
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn manual_registration_waits_for_release_and_enabling_follow_wakes_idle_hosts() {
        let dir = tempfile::tempdir().unwrap();
        let service = Service::load(dir.path().join("settings.json")).unwrap();
        let p = peer();
        service
            .peers
            .lock()
            .unwrap()
            .insert("device".into(), p.clone());
        check_poll(&p, &service, async |mut ticks| {
            let intent = p.manual("request", "editor");
            let registration = register_application(&p, "main", "editor");
            tokio::time::sleep(Duration::from_millis(1_050)).await;
            assert!(ticks.try_recv().is_err());
            let now = tokio::time::Instant::now();
            intent.resolve();
            drop(intent);
            assert_eq!(ticks.recv().await, Some(registration));
            assert_eq!(now.elapsed(), Duration::ZERO);

            service.save_follow_same_app(false).unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(ticks.try_recv().is_err());
            let now = tokio::time::Instant::now();
            service.save_follow_same_app(true).unwrap();
            assert!(ticks.recv().await.is_some());
            assert_eq!(now.elapsed(), Duration::ZERO);
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn takeover_counts_response_time_and_leaves_a_pause_after_slow_scans() {
        let dir = tempfile::tempdir().unwrap();
        let service = Service::load(dir.path().join("settings.json")).unwrap();
        let p = peer();
        let id = uuid::Uuid::new_v4().to_string();
        service
            .save_device(
                &p,
                DevicePreference {
                    peer_id: id.clone(),
                    enabled: true,
                    video_fps: 30,
                },
            )
            .unwrap();
        let started = tokio::time::Instant::now();
        let mut starts = vec![];
        let poll = p.poll(&service, &id, |_| {
            starts.push(started.elapsed().as_millis());
            let latency = if starts.len() == 1 { 80 } else { 400 };
            tokio::time::sleep(Duration::from_millis(latency))
        });
        tokio::select! {
            _ = poll => panic!("unexpected cancellation"),
            _ = tokio::time::sleep(Duration::from_millis(725)) => (),
        }
        assert_eq!(starts, [0, 250, 700]);
    }

    #[tokio::test]
    async fn forget_cancels_inflight_poll_and_retires_only_the_revoked_device() {
        let dir = tempfile::tempdir().unwrap();
        paneferry_platform::storage::private_directory(dir.path()).unwrap();
        let path = dir.path().join("rules.json");
        let service = Arc::new(Service::open(path.clone()));
        let id = uuid::Uuid::new_v4().to_string();
        let other = uuid::Uuid::new_v4().to_string();
        let revoked = peer();
        let kept = peer();
        for (id, peer) in [(&id, &revoked), (&other, &kept)] {
            service
                .peers
                .lock()
                .unwrap()
                .insert(id.clone(), peer.clone());
            service
                .save_device(
                    peer,
                    DevicePreference {
                        peer_id: id.clone(),
                        enabled: true,
                        video_fps: 30,
                    },
                )
                .unwrap();
        }
        let worker = revoked.clone();
        let poll_service = service.clone();
        let poll_id = id.clone();
        let started = Arc::new(tokio::sync::Notify::new());
        let ready = started.clone();
        let task = tokio::spawn(async move {
            worker
                .poll(&poll_service, &poll_id, |_| {
                    ready.notify_one();
                    std::future::pending()
                })
                .await;
        });
        tokio::time::timeout(Duration::from_secs(3), started.notified())
            .await
            .unwrap();
        service.forget(&id);
        service.forget(&id);
        tokio::time::timeout(Duration::from_millis(500), task)
            .await
            .unwrap()
            .unwrap();
        assert!(!service.peers.lock().unwrap().contains_key(&id));
        assert!(kept.check_active().is_ok());
        assert!(revoked.check_active().is_err());
        let loaded = Service::load(path).unwrap();
        assert!(loaded.takeover(&id).is_none());
        assert!(loaded.takeover(&other).is_some());
        let (stop, stopped) = std::sync::mpsc::channel();
        let registration = revoked.register(
            "late",
            Source {
                application_key: "app".into(),
                target_id: "window".into(),
            },
            12,
            30,
        );
        revoked.set_stop("late", registration, stop);
        stopped.try_recv().unwrap();
    }

    #[tokio::test]
    async fn already_forgotten_peer_never_starts_polling() {
        let dir = tempfile::tempdir().unwrap();
        let service = Service::load(dir.path().join("settings.json")).unwrap();
        let p = peer();
        register_application(&p, "main", "editor");
        p.forgotten.send_replace(true);
        tokio::time::timeout(
            Duration::from_millis(500),
            p.poll(&service, "device", |_| async { panic!("unexpected tick") }),
        )
        .await
        .unwrap();
    }

    #[test]
    fn host_reuse_is_session_scoped_and_closing_one_host_preserves_the_other() {
        let p = peer();
        let first = p.register(
            "one",
            Source {
                application_key: "gpt".into(),
                target_id: "window-one".into(),
            },
            11,
            30,
        );
        p.register(
            "two",
            Source {
                application_key: "idea".into(),
                target_id: "window-two".into(),
            },
            22,
            60,
        );
        assert_eq!(p.existing("window-one", None).unwrap().pid, 11);
        assert_eq!(p.existing("gpt", None).unwrap().pid, 11);
        assert_eq!(p.existing("", Some("two")).unwrap().pid, 22);
        p.closed("one", 999, first);
        assert!(p.existing("gpt", None).is_some());
        p.closed("one", 11, first);
        assert!(p.existing("gpt", None).is_none());
        assert_eq!(p.existing("idea", None).unwrap().pid, 22);
    }
    #[test]
    fn late_close_from_an_old_registration_cannot_remove_a_reopened_session_in_the_same_process() {
        let p = peer();
        let source = Source {
            application_key: "editor".into(),
            target_id: "window-one".into(),
        };
        let old = p.register("one", source.clone(), 42, 30);
        let current = p.register("one", source, 42, 60);
        p.closed("one", 42, old);
        assert_eq!(p.existing("window-one", None).unwrap().pid, 42);
        p.closed("one", 42, current);
        assert!(p.existing("window-one", None).is_none());
    }
    #[test]
    fn manual_intent_precedes_async_work_and_unknown_outcome_stays_reserved() {
        let p = peer();
        {
            let _intent = p.manual("request", "gpt");
            assert_eq!(p.data.lock().unwrap().waiting, 1);
        }
        assert_eq!(p.data.lock().unwrap().waiting, 0);
        assert_eq!(p.data.lock().unwrap().manual.get("request").unwrap(), "gpt");
        let intent = p.manual("request", "gpt");
        intent.resolve();
        drop(intent);
        assert!(p.data.lock().unwrap().manual.is_empty());
    }
    #[test]
    fn persisted_rules_are_per_application_and_device_and_do_not_enable_disconnected_hosts() {
        let dir = std::env::temp_dir().join(format!("auto-connect-{}", uuid::Uuid::new_v4()));
        let path = dir.join("rules.json");
        let service = Service::load(path.clone()).unwrap();
        service.save_follow_same_app(false).unwrap();
        let peer_id = uuid::Uuid::new_v4().to_string();
        for key in ["gpt", "idea"] {
            service
                .save(
                    &peer(),
                    Preference {
                        peer_id: peer_id.clone(),
                        application_key: key.into(),
                        name: key.into(),
                        rule: Rule {
                            mode: Mode::All,
                            applications: vec![],
                        },
                    },
                )
                .unwrap();
        }
        let loaded = Service::load(path).unwrap();
        assert!(loaded.configured_for(&peer_id, "gpt"));
        assert!(loaded.configured_for(&peer_id, "idea"));
        assert!(!loaded.configured_for(&peer_id, "unconfigured"));
        assert!(!loaded.configured_for("other-device", "gpt"));
        let p = peer();
        assert!(loaded
            .active_rules(&peer_id, &p.data.lock().unwrap())
            .is_empty());
        p.register(
            "g",
            Source {
                application_key: "gpt".into(),
                target_id: "w-g".into(),
            },
            1,
            30,
        );
        p.register(
            "i",
            Source {
                application_key: "idea".into(),
                target_id: "w-i".into(),
            },
            2,
            30,
        );
        assert_eq!(
            loaded.active_rules(&peer_id, &p.data.lock().unwrap()).len(),
            2
        );
        assert!(loaded
            .active_rules("other-device", &p.data.lock().unwrap())
            .is_empty());
        p.data.lock().unwrap().connected.insert("i".into());
        assert_eq!(
            loaded
                .rules_for(&peer_id, &p.data.lock().unwrap(), true)
                .len(),
            1
        );
        let registration = p.data.lock().unwrap().hosts["g"].registration;
        p.closed("g", 1, registration);
        assert_eq!(
            loaded.active_rules(&peer_id, &p.data.lock().unwrap()).len(),
            1
        );
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn damaged_settings_disable_only_automatic_connections_and_preserve_the_file() {
        let dir =
            std::env::temp_dir().join(format!("auto-connect-invalid-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        fs::write(&path, b"broken settings").unwrap();
        let service = Service::open(path.clone());
        assert!(service.settings.lock().unwrap().rules.is_empty());
        assert!(!service.configured_for("device", "editor"));
        assert!(!service.status("device").follow_same_app);
        assert!(!service.status("device").warning.is_empty());
        assert_eq!(fs::read(path).unwrap(), b"broken settings");
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn device_mode_migrates_legacy_rules_and_is_independent_of_connected_applications() {
        let dir = std::env::temp_dir().join(format!("takeover-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let id = uuid::Uuid::new_v4().to_string();
        let legacy = vec![Preference {
            peer_id: id.clone(),
            application_key: "editor".into(),
            name: "Editor".into(),
            rule: Rule {
                mode: Mode::Selected,
                applications: vec!["chooser".into()],
            },
        }];
        fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let service = Service::load(path.clone()).unwrap();
        service
            .save_device(
                &peer(),
                DevicePreference {
                    peer_id: id.clone(),
                    enabled: true,
                    video_fps: 30,
                },
            )
            .unwrap();
        let loaded = Service::load(path.clone()).unwrap();
        let data = Data::default();
        assert_eq!(loaded.rules_for(&id, &data, true)[0].mode, Mode::All);
        assert!(loaded
            .rules_for(&uuid::Uuid::new_v4().to_string(), &data, false)
            .is_empty());
        assert!(loaded.status(&id).takeover_enabled);
        assert_eq!(loaded.takeover(&id).unwrap().video_fps, 30);
        loaded
            .save_device(
                &peer(),
                DevicePreference {
                    peer_id: id.clone(),
                    enabled: false,
                    video_fps: 30,
                },
            )
            .unwrap();
        assert!(!loaded.status(&id).takeover_enabled);
        assert_eq!(loaded.status(&id).rules[0].rule, legacy[0].rule);
        let before = fs::read(&path).unwrap();
        assert!(loaded
            .save_device(
                &peer(),
                DevicePreference {
                    peer_id: id.clone(),
                    enabled: true,
                    video_fps: 90
                }
            )
            .is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn disconnect_all_targets_only_this_peers_owned_hosts_and_stops_automatic_following() {
        let p = peer();
        let other = peer();
        let (stop, stopped) = std::sync::mpsc::channel();
        let (other_stop, other_stopped) = std::sync::mpsc::channel();
        for (peer, sender) in [(&p, stop), (&other, other_stop)] {
            let registration = peer.register(
                "s",
                Source {
                    application_key: "editor".into(),
                    target_id: "window-editor".into(),
                },
                42,
                30,
            );
            peer.set_stop("s", registration, sender);
        }
        p.disconnect_all();
        stopped.try_recv().unwrap();
        assert!(other_stopped.try_recv().is_err());
        assert!(p.data.lock().unwrap().disconnecting);
        assert!(!other.data.lock().unwrap().disconnecting);
        assert_eq!(
            p.data.lock().unwrap().hosts.len(),
            1,
            "retain ownership until the process exits"
        );
    }
    #[tokio::test]
    async fn manual_open_waiting_for_automatic_preparation_reuses_the_registered_receiver() {
        let p = peer();
        let automatic = p.gate.lock().await;
        let intent = p.manual("manual-request", "window-chooser");
        let manual_peer = p.clone();
        let manual = tokio::spawn(async move {
            let _gate = manual_peer.gate.lock().await;
            let result = manual_peer.existing("window-chooser", None).unwrap();
            intent.resolve();
            result.pid
        });
        p.register(
            "chooser-session",
            Source {
                application_key: "chooser".into(),
                target_id: "window-chooser".into(),
            },
            42,
            30,
        );
        drop(automatic);
        assert_eq!(manual.await.unwrap(), 42);
        assert_eq!(p.data.lock().unwrap().hosts.len(), 1);
        assert_eq!(p.data.lock().unwrap().waiting, 0);
    }
}
