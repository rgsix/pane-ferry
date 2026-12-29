//! One player per paired device, owned by the launcher rather than WindowHosts.
use crate::network::Device;
use crate::runtime::{blocking, resolve_target, MutexExt};
use paneferry_protocol::AudioMode;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tauri::Manager;
use tokio::sync::{mpsc, oneshot, Notify};

mod stream;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Status {
    enabled: bool,
    state: String,
    message: String,
    active: bool,
    mode: AudioMode,
    takeover_supported: bool,
    notice: Option<String>,
}
impl Status {
    fn initial(enabled: bool) -> Self {
        Self {
            enabled,
            state: if enabled { "connecting" } else { "off" }.into(),
            ..Self::default()
        }
    }
}
struct Change {
    mode: AudioMode,
    reply: oneshot::Sender<Status>,
}
struct Task {
    worker: tauri::async_runtime::JoinHandle<()>,
    changes: mpsc::Sender<Change>,
}
#[derive(Default)]
struct Inner {
    enabled: BTreeSet<String>,
    // Only the on/off preference is durable. A fresh subscription is passive
    // unless this particular enable action explicitly requested takeover.
    start_modes: BTreeMap<String, AudioMode>,
    statuses: BTreeMap<String, Status>,
    tasks: BTreeMap<String, Task>,
    generations: BTreeMap<String, u64>,
}
pub struct Service {
    path: PathBuf,
    writes: Mutex<()>,
    inner: Arc<Mutex<Inner>>,
    wake: Arc<Notify>,
}
impl Service {
    pub fn open(path: PathBuf) -> Self {
        let enabled: BTreeSet<String> = crate::settings::load(&path);
        let enabled = enabled
            .into_iter()
            .filter(|id| uuid::Uuid::parse_str(id).is_ok_and(|u| u.to_string() == *id))
            .collect();
        Self {
            path,
            writes: Mutex::new(()),
            inner: Arc::new(Mutex::new(Inner {
                enabled,
                ..Default::default()
            })),
            wake: Arc::new(Notify::new()),
        }
    }
    fn set(&self, id: String, enabled: bool, mode: AudioMode) -> Result<Status, String> {
        let _write = self.writes.lock_recover();
        let mut settings = self.inner.lock_recover().enabled.clone();
        if enabled {
            settings.insert(id.clone());
        } else {
            settings.remove(&id);
        }
        crate::settings::save(&self.path, &settings).map_err(|_| "声音设置保存失败，请重试。")?;
        let mut inner = self.inner.lock_recover();
        inner.enabled = settings;
        *inner.generations.entry(id.clone()).or_default() += 1;
        // Cancelling drops the IPC subscription and the playback stop guard.
        if let Some(task) = inner.tasks.remove(&id) {
            task.worker.abort();
        }
        if enabled {
            inner.start_modes.insert(id.clone(), mode);
        } else {
            inner.start_modes.remove(&id);
        }
        let status = Status::initial(enabled);
        inner.statuses.insert(id, status.clone());
        self.wake.notify_one();
        Ok(status)
    }
    fn change_mode(
        &self,
        peer: &str,
        mode: AudioMode,
    ) -> Result<oneshot::Receiver<Status>, String> {
        let inner = self.inner.lock_recover();
        let task = inner
            .tasks
            .get(peer)
            .ok_or("请先开启这台设备的系统声音。")?;
        if !inner
            .statuses
            .get(peer)
            .is_some_and(|s| s.active && s.takeover_supported)
        {
            return Err("当前声音连接暂不支持接管。".into());
        }
        let (reply, confirmed) = oneshot::channel();
        task.changes
            .try_send(Change { mode, reply })
            .map_err(|_| "声音模式切换中，请稍后重试。")?;
        Ok(confirmed)
    }
    pub fn stop(&self) {
        for (_, task) in std::mem::take(&mut self.inner.lock_recover().tasks) {
            task.worker.abort();
        }
    }
    pub fn forget(&self, peer: &str) {
        if self.set(peer.into(), false, AudioMode::Listen).is_err() {
            eprintln!("撤销配对后清理声音设置失败。");
            let mut inner = self.inner.lock_recover();
            inner.enabled.remove(peer);
            inner.start_modes.remove(peer);
            inner.statuses.remove(peer);
            if let Some(task) = inner.tasks.remove(peer) {
                task.worker.abort();
            }
        }
    }
    pub fn start(&self, app: &tauri::AppHandle) {
        let app = app.clone();
        let inner = self.inner.clone();
        let wake = self.wake.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                let ids: Vec<_> = inner.lock_recover().enabled.iter().cloned().collect();
                for id in ids {
                    let mut state = inner.lock_recover();
                    if !state.enabled.contains(&id) {
                        continue;
                    }
                    // Tasks remove themselves only through the manager below;
                    // completion is recorded in state, avoiding duplicate players.
                    if state.tasks.contains_key(&id)
                        && state
                            .statuses
                            .get(&id)
                            .is_some_and(|s| s.state != "unavailable" && s.state != "unsupported")
                    {
                        continue;
                    }
                    if let Some(task) = state.tasks.remove(&id) {
                        task.worker.abort();
                    }
                    state.statuses.insert(id.clone(), Status::initial(true));
                    let mode = state.start_modes.get(&id).copied().unwrap_or_default();
                    let (changes, requests) = mpsc::channel(1);
                    let generation = *state.generations.entry(id.clone()).or_default();
                    let app = app.clone();
                    let shared = inner.clone();
                    let peer = id.clone();
                    let worker = tauri::async_runtime::spawn(async move {
                        let result =
                            receive(&app, &peer, &shared, generation, mode, requests).await;
                        let mut state = shared.lock_recover();
                        if state.enabled.contains(&peer)
                            && state.generations.get(&peer) == Some(&generation)
                        {
                            let message = result
                                .err()
                                .unwrap_or_else(|| "声音连接已结束，将自动重试。".into());
                            let unsupported = message == "发布端尚不支持系统声音，请更新发布端。";
                            state.statuses.insert(
                                peer,
                                Status {
                                    enabled: true,
                                    state: if unsupported {
                                        "unsupported"
                                    } else {
                                        "unavailable"
                                    }
                                    .into(),
                                    message,
                                    ..Status::default()
                                },
                            );
                        }
                    });
                    state.tasks.insert(id, Task { worker, changes });
                }
                tokio::select! { _ = wake.notified() => {}, _ = tokio::time::sleep(Duration::from_secs(3)) => {} }
            }
        });
    }
}
#[tauri::command]
pub fn device_audio_status(app: tauri::AppHandle) -> BTreeMap<String, Status> {
    let service = app.state::<Service>();
    let inner = service.inner.lock_recover();
    let mut statuses = inner.statuses.clone();
    for id in &inner.enabled {
        statuses
            .entry(id.clone())
            .or_insert_with(|| Status::initial(true));
    }
    statuses
}
#[tauri::command]
pub async fn set_device_audio(
    app: tauri::AppHandle,
    endpoint: Device,
    enabled: bool,
    mode: Option<AudioMode>,
) -> Result<Status, String> {
    endpoint
        .validate()
        .map_err(|_| "设备身份无效。".to_string())?;
    if enabled {
        resolve_target(&app, &endpoint)
            .await
            .map_err(|_| "请先配对这台设备。".to_string())?;
    }
    blocking(move || {
        app.state::<Service>()
            .set(endpoint.peer_id, enabled, mode.unwrap_or_default())
    })
    .await
}

#[tauri::command]
pub async fn set_audio_mode(
    app: tauri::AppHandle,
    peer_id: String,
    mode: AudioMode,
) -> Result<Status, String> {
    // A mode command can only target an already active, paired subscription.
    let confirmed = app.state::<Service>().change_mode(&peer_id, mode)?;
    tokio::time::timeout(Duration::from_secs(3), confirmed)
        .await
        .map_err(|_| "对方尚未确认声音模式，请稍后重试。")?
        .map_err(|_| "声音连接已变化，请稍后重试。".into())
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
async fn receive(
    _: &tauri::AppHandle,
    _: &str,
    _: &Arc<Mutex<Inner>>,
    _: u64,
    _: AudioMode,
    _: mpsc::Receiver<Change>,
) -> Result<(), String> {
    Err("本机暂不支持接收系统声音。".into())
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
async fn receive(
    app: &tauri::AppHandle,
    peer: &str,
    shared: &Arc<Mutex<Inner>>,
    generation: u64,
    mode: AudioMode,
    requests: mpsc::Receiver<Change>,
) -> Result<(), String> {
    use base64::Engine;
    use serde_json::json;
    use std::time::Instant;
    use tokio::io::BufReader;
    let target = resolve_target(
        app,
        &Device {
            peer_id: peer.into(),
        },
    )
    .await
    .map_err(|_| "设备离线或配对已撤销。")?;
    let socket = tokio::time::timeout(
        Duration::from_secs(5),
        paneferry_platform::ipc::LocalStream::connect(&target.socket),
    )
    .await
    .map_err(|_| "声音连接超时。")?
    .map_err(|_| "设备声音连接失败，将自动重试。")?;
    let (read_half, mut write) = socket.into_split();
    let mut reader = BufReader::new(read_half);
    let capable = stream::hello(&mut reader, &mut write).await?;
    let player = tauri::async_runtime::spawn_blocking(paneferry_audio::Player::start)
        .await
        .map_err(|_| "声音播放器启动失败。")?
        .map_err(|_| "本机播放设备不可用，请检查音频输出。")?;
    let mut subscription =
        stream::Subscription::open(reader, write, capable, mode, requests).await?;
    let publish = |status: &Status| {
        let mut inner = shared.lock_recover();
        if !inner.enabled.contains(peer) || inner.generations.get(peer) != Some(&generation) {
            return Err("声音连接已结束。".to_string());
        }
        inner.start_modes.remove(peer);
        inner.statuses.insert(peer.into(), status.clone());
        Ok(())
    };
    publish(&subscription.status)?;
    // Compare source elapsed time to local elapsed time, without assuming clocks
    // are synchronized. A minimum arrival offset detects queued reliable packets.
    let clock = Instant::now();
    let mut timing = Timing::default();
    let mut last = 0;
    let mut report = Instant::now();
    let mut last_arrival = Instant::now();
    let mut arrival_max_ms = 0;
    let mut stale_packets = 0;
    loop {
        let value = subscription.next(&publish).await?;
        if !player.healthy() {
            return Err("本机播放设备已变化，正在重新连接。".into());
        }
        match value["type"].as_str() {
            Some("audio.heartbeat") => {}
            Some("audio.frame") => {
                arrival_max_ms = arrival_max_ms.max(last_arrival.elapsed().as_millis() as u64);
                last_arrival = Instant::now();
                let sequence = value["sequence"].as_u64().ok_or("声音数据无效。")?;
                let stamp = value["timestamp_ms"]
                    .as_u64()
                    .filter(|v| *v < i64::MAX as u64)
                    .ok_or("声音数据无效。")?;
                if sequence <= last {
                    return Err("声音序列无效。".into());
                }
                last = sequence;
                let data = value["data"]
                    .as_str()
                    .filter(|s| s.len() <= 1700)
                    .ok_or("声音数据无效。")?;
                let data = base64::engine::general_purpose::STANDARD
                    .decode(data)
                    .map_err(|_| "声音数据无效。")?;
                if timing.fresh(clock.elapsed().as_millis() as i64, stamp as i64) {
                    player
                        .push(paneferry_audio::Packet {
                            sequence,
                            created: Instant::now(),
                            data,
                        })
                        .map_err(|_| "声音播放暂时中断，正在恢复。")?;
                } else {
                    stale_packets += 1;
                }
                let mut ack = json!({"version":1,"type":"audio.ack","sequence":sequence});
                if report.elapsed() >= Duration::from_secs(5) {
                    let stats = player.stats();
                    ack["playback"] = json!({"underruns":stats.underruns,"packet_drops":stats.packet_drops,"missing":stats.missing,"concealed":stats.concealed,"pcm_drops":stats.pcm_drops,"queued_ms":stats.queued_ms,"callback_max":stats.callback_max,"sample_rate":stats.sample_rate,"prebuffer_ms":stats.prebuffer_ms,"stale_packets":stale_packets,"arrival_max_ms":arrival_max_ms});
                    report = Instant::now();
                    arrival_max_ms = 0;
                    stale_packets = 0;
                }
                subscription.ack(ack).await?;
            }
            Some("error") => return Err("远端声音暂时中断，正在恢复。".into()),
            _ => return Err("声音数据无效。".into()),
        }
    }
}

#[derive(Default)]
struct Timing {
    offset: Option<i64>,
    adjusted_at: i64,
}
impl Timing {
    fn fresh(&mut self, arrival: i64, source: i64) -> bool {
        let delta = arrival - source;
        let baseline = self.offset.get_or_insert(delta);
        // Accommodate independent hardware/monotonic clock drift on long sessions
        // without treating a burst of queued packets as a new latency baseline.
        let drift = arrival.saturating_sub(self.adjusted_at) / 1000;
        if drift > 0 {
            *baseline = baseline.saturating_add(drift);
            self.adjusted_at = arrival;
        }
        *baseline = (*baseline).min(delta);
        delta.saturating_sub(*baseline) <= 80
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn default_off_and_per_device_persistence() {
        let dir = tempfile::tempdir().unwrap();
        paneferry_platform::storage::private_directory(dir.path()).unwrap();
        let path = dir.path().join("audio.json");
        let service = Service::open(path.clone());
        assert!(service.inner.lock().unwrap().enabled.is_empty());
        let first = uuid::Uuid::new_v4().to_string();
        let second = uuid::Uuid::new_v4().to_string();
        service
            .set(first.clone(), true, AudioMode::Takeover)
            .unwrap();
        service
            .set(second.clone(), true, AudioMode::Takeover)
            .unwrap();
        service
            .set(first.clone(), false, AudioMode::Listen)
            .unwrap();
        let loaded = Service::open(path);
        assert!(loaded.inner.lock().unwrap().start_modes.is_empty());
        assert!(service.change_mode(&first, AudioMode::Takeover).is_err());
        assert!(service.change_mode(&second, AudioMode::Takeover).is_err());
        assert_eq!(
            loaded.inner.lock().unwrap().enabled,
            BTreeSet::from([second])
        );
        assert_eq!(service.inner.lock().unwrap().statuses[&first].state, "off");
    }
    #[test]
    fn failed_save_preserves_enabled_devices_but_revoke_still_stops_playback() {
        let dir = tempfile::tempdir().unwrap();
        paneferry_platform::storage::private_directory(dir.path()).unwrap();
        let path = dir.path().join("audio.json");
        let service = Service::open(path.clone());
        let id = uuid::Uuid::new_v4().to_string();
        service.set(id.clone(), true, AudioMode::Listen).unwrap();
        paneferry_platform::storage::check_private_file(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(service.set(id.clone(), false, AudioMode::Listen).is_err());
        assert!(service.inner.lock().unwrap().enabled.contains(&id));
        service.forget(&id);
        assert!(service.inner.lock().unwrap().enabled.is_empty());
    }

    #[test]
    fn delayed_audio_is_dropped_without_requiring_synchronized_clocks() {
        let mut timing = Timing::default();
        assert!(timing.fresh(100, 5000));
        assert!(timing.fresh(115, 5010));
        assert!(!timing.fresh(400, 5020));
        assert!(timing.fresh(410, 5310));
    }
}
