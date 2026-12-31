use crate::{
    diagnostics::Diagnostics,
    discovery,
    framing::{self, LocalMessage, Packet},
    identity::{self, Identity, Peer},
    lan,
    media_queue::MediaQueue,
};
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use paneferry_platform::ipc::{bind, same_user, LocalStream as UnixStream};
use paneferry_protocol::{
    LOCAL_BINARY_FRAME_CAPABILITY, LOCAL_BINARY_FRAME_ENABLE, LOCAL_BINARY_FRAME_READY,
};
use quinn::{Connection, RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, BufReader},
    sync::{mpsc, oneshot, Notify, Semaphore},
    task::JoinSet,
    time::Instant,
};

mod audio_datagram;
mod dialing;
pub use crate::discovery::DiscoveredPeer;
use audio_datagram::AudioDatagram;

const TIMEOUT: Duration = Duration::from_secs(15);
const PEER_LIMIT: usize = 32;
// RWN/2 stream roles, not fixed QUIC stream IDs. Configure each local send
// half before its first write: Quinn schedules higher values first. Input and
// window.configure stay ordered on CONTROL; video never enters that stream.
const CONTROL_PRIORITY: i32 = 10;
const MEDIA_PRIORITY: i32 = 0;
const BULK_PRIORITY: i32 = -10;

async fn within<T, E: Into<anyhow::Error>>(
    deadline: Instant,
    stage: &'static str,
    future: impl std::future::Future<Output = std::result::Result<T, E>>,
) -> Result<T> {
    tokio::time::timeout_at(deadline, future)
        .await
        .with_context(|| format!("{stage} timed out"))?
        .map_err(Into::into)
        .with_context(|| stage)
}

// A cancelled/failed authentication must not leave an unregistered connection
// alive. Registered connections are shared by independent window streams.
struct PendingConnection {
    connection: Connection,
    registered: bool,
}
impl Drop for PendingConnection {
    fn drop(&mut self) {
        if !self.registered {
            self.connection
                .close(1u32.into(), b"connection setup cancelled or failed");
        }
    }
}
#[derive(Clone)]
pub struct Config {
    pub state: PathBuf,
    pub publisher: PathBuf,
    pub listen: SocketAddr,
    pub name: String,
    pub device_id: Option<String>,
    pub bulk_agent: Option<PathBuf>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Invitation {
    version: u32,
    pub peer: Peer,
    token: String,
    expires: u64,
}
#[derive(Clone, Serialize, Deserialize)]
struct Pending {
    claimed: Option<(String, String)>,
    token: String,
    expires: u64,
}
struct DeviceQuota {
    media: Arc<Semaphore>,
    control: Arc<Semaphore>,
    bulk: Arc<Semaphore>,
}
impl Default for DeviceQuota {
    fn default() -> Self {
        Self {
            media: Arc::new(Semaphore::new(64 * 1024 * 1024)),
            control: Arc::new(Semaphore::new(16 * 1024 * 1024)),
            bulk: Arc::new(Semaphore::new(2)),
        }
    }
}
type RouteKey = (usize, [u8; 16]);

struct State {
    peers: HashMap<String, Peer>,
    pending: Option<Pending>,
    quotas: HashMap<String, Arc<DeviceQuota>>,
    connections: HashMap<String, Vec<Connection>>,
    dialers: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
    media: HashMap<RouteKey, mpsc::Sender<Packet>>,
    audio_datagrams: HashMap<RouteKey, mpsc::Sender<AudioDatagram>>,
}
/// The in-process responder can only describe the receiver. It never sees
/// untrusted command arguments, a publisher socket or a media stream.
pub enum ReceiverQuery {
    Hello,
    NodeInfo,
    DisplayExtension,
}
pub type ReceiverResponder = fn(ReceiverQuery, &str, &str) -> Value;

#[derive(Clone, Copy)]
enum EndpointRole {
    Desktop,
    Client(Option<ReceiverResponder>),
}

pub struct Service {
    config: Config,
    role: EndpointRole,
    identity: Identity,
    endpoint: quinn::Endpoint,
    state: Mutex<State>,
    persistence: Arc<tokio::sync::Mutex<()>>,
    routes_changed: Notify,
    slots: Arc<Semaphore>,
    handshake_slots: Arc<Semaphore>,
    management_slots: Arc<Semaphore>,
    bulk_slots: Arc<Semaphore>,
    diagnostics: Diagnostics,
    discovery: discovery::Cache,
    _lock: fs::File,
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn route_path(state: &Path, id: &str) -> PathBuf {
    state.join(format!("r-{id}.sock"))
}
impl Service {
    pub fn new(config: Config) -> Result<Arc<Self>> {
        Self::create(config, EndpointRole::Desktop)
    }

    /// An outbound-only endpoint. Pair and authenticated redials both start
    /// connected() to accept the publisher's reverse RWN/2 media streams.
    /// No run(), local IPC, publisher or incoming TLS listener is needed.
    pub fn new_client_only(
        state: PathBuf,
        name: String,
        device_id: Option<String>,
    ) -> Result<Arc<Self>> {
        Self::new_client_with_responder(state, name, device_id, None)
    }

    /// Only paired peers on a connection dialed by this client can query it.
    pub fn new_client_with_responder(
        state: PathBuf,
        name: String,
        device_id: Option<String>,
        responder: Option<ReceiverResponder>,
    ) -> Result<Arc<Self>> {
        Self::create(
            Config {
                state,
                name,
                device_id,
                listen: "0.0.0.0:0".parse()?,
                publisher: PathBuf::new(),
                bulk_agent: None,
            },
            EndpointRole::Client(responder),
        )
    }

    fn create(config: Config, role: EndpointRole) -> Result<Arc<Self>> {
        paneferry_core::node::private_directory(&config.state)?;
        let lock_path = config.state.join("service.lock");
        ensure!(!lock_path.is_symlink(), "invalid service lock");
        let lock = paneferry_platform::storage::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        if let Err(error) = paneferry_platform::storage::try_lock_exclusive(&lock) {
            let context = if error.kind() == std::io::ErrorKind::WouldBlock {
                "network service already running"
            } else {
                "failed to lock network service"
            };
            return Err(error).context(context);
        }
        let identity = Identity::load(&config.state, config.device_id.as_deref())?;
        let peers: HashMap<String, Peer> = if config.state.join("peers.json").exists() {
            identity::read(&config.state.join("peers.json"))?
        } else {
            HashMap::new()
        };
        ensure!(peers.len() <= PEER_LIMIT, "too many peers");
        for (id, peer) in &peers {
            peer.validate()?;
            ensure!(id == &peer.device_id && id != &identity.id, "invalid peer");
        }
        let pending: Option<Pending> = if config.state.join("invitation.json").exists() {
            identity::read::<Option<Pending>>(&config.state.join("invitation.json"))?
                .filter(|p| p.expires >= now() && p.expires <= now() + 600)
        } else {
            None
        };
        let endpoint = match role {
            EndpointRole::Client(_) => quinn::Endpoint::client(config.listen)?,
            EndpointRole::Desktop => quinn::Endpoint::server(identity.server()?, config.listen)?,
        };
        let diagnostics = Diagnostics::new(&config.state);
        Ok(Arc::new(Self {
            config,
            role,
            identity,
            endpoint,
            state: Mutex::new(State {
                peers,
                pending,
                quotas: HashMap::new(),
                connections: HashMap::new(),
                dialers: HashMap::new(),
                media: HashMap::new(),
                audio_datagrams: HashMap::new(),
            }),
            persistence: Arc::new(tokio::sync::Mutex::new(())),
            routes_changed: Notify::new(),
            slots: Arc::new(Semaphore::new(64)),
            handshake_slots: Arc::new(Semaphore::new(16)),
            management_slots: Arc::new(Semaphore::new(16)),
            bulk_slots: Arc::new(Semaphore::new(8)),
            diagnostics,
            discovery: discovery::Cache::default(),
            _lock: lock,
        }))
    }
    pub fn address(&self) -> SocketAddr {
        self.endpoint.local_addr().unwrap()
    }
    pub fn id(&self) -> &str {
        &self.identity.id
    }
    fn local_peer(&self) -> Peer {
        Peer {
            device_id: self.identity.id.clone(),
            name: self.config.name.clone(),
            certificate: self.identity.certificate.clone(),
            address: self.address().to_string(),
        }
    }
    // Serialize the entire read/modify/save/publish operation. The blocking
    // job owns the guard so even a cancelled handshake cannot let a later
    // writer race a pending fsync or leave memory behind the committed file.
    async fn persist<T: Send + 'static>(
        self: &Arc<Self>,
        operation: impl FnOnce(&Service) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let guard = self.persistence.clone().lock_owned().await;
        let service = self.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            operation(&service)
        })
        .await?
    }
    fn save_pending(&self, pending: Option<Pending>) -> Result<()> {
        identity::save(&self.config.state.join("invitation.json"), &pending)?;
        self.state.lock().unwrap().pending = pending;
        Ok(())
    }
    fn save_peers(
        &self,
        peers: HashMap<String, Peer>,
        updated_address: Option<(&str, SocketAddr)>,
    ) -> Result<()> {
        identity::save(&self.config.state.join("peers.json"), &peers)?;
        let mut stale = Vec::new();
        {
            // Publish the new route and stop reusing old connections together.
            // Failed writes must leave both the pin and live streams intact.
            let mut state = self.state.lock().unwrap();
            state.peers = peers;
            if let Some((id, address)) = updated_address {
                if let Some(list) = state.connections.get_mut(id) {
                    stale.extend(list.extract_if(.., |c| c.remote_address() != address));
                    if list.is_empty() {
                        state.connections.remove(id);
                    }
                }
            }
        }
        for connection in stale {
            connection.close(0u32.into(), b"address updated");
        }
        self.routes_changed.notify_one();
        Ok(())
    }
    pub async fn invite(self: &Arc<Self>) -> Result<String> {
        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let expires = now() + 300;
        let pending = Some(Pending {
            token: token.clone(),
            expires,
            claimed: None,
        });
        let peer = self
            .persist(move |service| {
                let mut peer = service.local_peer();
                peer.address = lan::invitation_address(service.address()).to_string();
                service.save_pending(pending)?;
                Ok(peer)
            })
            .await?;
        Ok(URL_SAFE_NO_PAD.encode(serde_json::to_vec(&Invitation {
            version: 2,
            peer,
            token,
            expires,
        })?))
    }
    fn trusted(&self, peer: &str, certificate: &str) -> bool {
        self.state
            .lock()
            .unwrap()
            .peers
            .get(peer)
            .is_some_and(|p| p.certificate == certificate)
    }
    async fn persist_peer(self: &Arc<Self>, peer: Peer) -> Result<()> {
        self.persist(move |service| service.save_peer(peer, None))
            .await
    }
    async fn accept_pair(self: &Arc<Self>, peer: Peer, token: &str) -> Result<String> {
        let token = token.to_owned();
        let id = peer.device_id.clone();
        self.persist(move |service| service.save_peer(peer, Some(&token)))
            .await?;
        Ok(id)
    }
    fn save_peer(&self, peer: Peer, token: Option<&str>) -> Result<()> {
        peer.validate()?;
        ensure!(peer.device_id != self.id(), "cannot pair with self");
        let (mut peers, pending) = {
            let state = self.state.lock().unwrap();
            (state.peers.clone(), state.pending.clone())
        };
        if let Some(old) = peers.get(&peer.device_id) {
            ensure!(
                old.certificate == peer.certificate,
                "device identity changed; revoke before pairing again"
            );
        }
        ensure!(
            peers.contains_key(&peer.device_id) || peers.len() < PEER_LIMIT,
            "too many peers"
        );
        if let Some(token) = token {
            let mut pending = pending.context("pairing disabled")?;
            ensure!(
                pending.expires >= now() && pending.token == token,
                "invalid invitation"
            );
            let claim = (peer.device_id.clone(), peer.certificate.clone());
            ensure!(
                pending
                    .claimed
                    .as_ref()
                    .is_none_or(|previous| previous == &claim),
                "invitation already claimed"
            );
            // Preserve retry for this certificate alone even if the second save fails.
            pending.claimed = Some(claim);
            self.save_pending(Some(pending))?;
        }
        peers.insert(peer.device_id.clone(), peer);
        self.save_peers(peers, None)
    }
    pub async fn update_address(self: &Arc<Self>, id: &str, address: SocketAddr) -> Result<()> {
        self.set_address(id, address, None).await
    }
    async fn set_address(
        self: &Arc<Self>,
        id: &str,
        address: SocketAddr,
        expected: Option<Peer>,
    ) -> Result<()> {
        ensure!(
            address.port() != 0 && lan::unicast(address.ip()),
            "invalid_address"
        );
        let id = id.to_owned();
        self.persist(move |service| {
            // Never undo a concurrent revoke, re-pair or manual edit while an
            // authenticated recovery was in flight.
            let mut peers = service.state.lock().unwrap().peers.clone();
            let peer = peers.get_mut(&id).context("unknown device")?;
            if let Some(old) = expected {
                ensure!(
                    old.certificate == peer.certificate && old.address == peer.address,
                    "device changed"
                );
            }
            peer.address = address.to_string();
            service.save_peers(peers, Some((&id, address)))
        })
        .await
    }
    fn register(&self, id: &str, connection: &Connection) -> Result<()> {
        let certificate = identity::remote_certificate(connection)?;
        let mut state = self.state.lock().unwrap();
        let peer = state.peers.get(id).context("untrusted device")?;
        ensure!(peer.certificate == certificate, "untrusted device");
        // An edit can race outbound authentication, before this connection
        // is in the list to be closed. Incoming peers may use a different port.
        if connection.side() == quinn::Side::Client {
            ensure!(
                peer.address.parse::<SocketAddr>()? == connection.remote_address(),
                "device changed"
            );
        }
        let list = state.connections.entry(id.into()).or_default();
        list.retain(|c| c.close_reason().is_none());
        ensure!(list.len() < 4, "device connection limit");
        list.push(connection.clone());
        Ok(())
    }
    pub async fn revoke(self: &Arc<Self>, id: &str) -> Result<()> {
        let id = id.to_owned();
        self.persist(move |service| {
            let (mut peers, claimed) = {
                let state = service.state.lock().unwrap();
                let claimed = state
                    .pending
                    .as_ref()
                    .and_then(|p| p.claimed.as_ref())
                    .is_some_and(|(peer, _)| peer == &id);
                (state.peers.clone(), claimed)
            };
            if claimed {
                // Clear recovery before revoking trust: a crash cannot resurrect it.
                service.save_pending(None)?;
            }
            peers.remove(&id);
            service.save_peers(peers, None)?;
            let connections = {
                let mut state = service.state.lock().unwrap();
                state.quotas.remove(&id);
                state.dialers.remove(&id);
                state.connections.remove(&id)
            };
            if let Some(list) = connections {
                for c in list {
                    c.close(1u32.into(), b"device revoked");
                }
            }
            Ok(())
        })
        .await
    }
    async fn probe(&self, wait: Duration) {
        if let Err(error) = discovery::probe(&self.discovery, self.id(), wait).await {
            self.diagnostics
                .record("discovery_probe_failed", None, Some(&error.to_string()));
        }
    }
    pub async fn discover(self: &Arc<Self>, wait: Duration) -> Vec<DiscoveredPeer> {
        self.probe(wait).await;
        self.discovery.devices(&self.state.lock().unwrap().peers)
    }
    pub fn status(&self) -> Value {
        let state = self.state.lock().unwrap();
        let mut peers: Vec<_> = state.peers.values().map(|p| {
            // Match connection()'s preference without dialing, opening a stream
            // or touching the publisher. An absent connection has no RTT sample.
            let connection = state.connections.get(&p.device_id)
                .and_then(|list| list.iter().rev().find(|c| c.close_reason().is_none()));
            json!({"device_id":p.device_id,"name":p.name,"address":p.address,"fingerprint":identity::fingerprint(&p.certificate).unwrap_or_default(),"socket":route_path(&self.config.state,&p.device_id),"transport":"quic","generation":p.device_id,"connected":connection.is_some(),"rtt_ms":connection.map(|c| c.rtt().as_secs_f64() * 1000.0)})
        }).collect();
        peers.sort_by(|a, b| a["device_id"].as_str().cmp(&b["device_id"].as_str()));
        json!({
            "version": 2, "device_id": self.id(), "name": self.config.name, "listen": self.address(),
            "fingerprint": identity::fingerprint(&self.identity.certificate).unwrap_or_default(),
            "peers": peers, "discovered": self.discovery.devices(&state.peers)
        })
    }
    pub async fn run(self: Arc<Self>) -> Result<()> {
        ensure!(
            matches!(self.role, EndpointRole::Desktop),
            "client-only service"
        );
        let listener = bind(&self.config.state.join("control.sock"))?;
        self.diagnostics.record("service_started", None, None);
        // Optional tasks are cancelled with run(), but a port conflict or a
        // disabled multicast stack must never take down QUIC or local IPC.
        let mut optional = JoinSet::new();
        let listen = self.address();
        // Never advertise an isolated loopback listener on the LAN.
        if listen.is_ipv4() && !listen.ip().is_loopback() {
            let service = self.clone();
            optional.spawn(async move {
                let result = async {
                    let fingerprint = discovery::short_fingerprint(&service.identity.certificate)?;
                    discovery::listen(
                        &service.discovery,
                        service.id(),
                        &service.config.name,
                        listen.port(),
                        fingerprint,
                    )
                    .await
                }
                .await;
                if let Err(error) = result {
                    service.diagnostics.record(
                        "discovery_unavailable",
                        None,
                        Some(&error.to_string()),
                    );
                }
            });
        }
        let mut listeners = JoinSet::new();
        let service = self.clone();
        listeners.spawn(async move {
            service.routes().await;
            "routes"
        });
        let service = self.clone();
        listeners.spawn(async move {
            while let Some(incoming) = service.endpoint.accept().await {
                let Ok(permit) = service.handshake_slots.clone().try_acquire_owned() else {
                    incoming.refuse();
                    continue;
                };
                let service = service.clone();
                tokio::spawn(async move {
                    match within(Instant::now() + TIMEOUT, "incoming TLS handshake", async {
                        incoming.await
                    })
                    .await
                    {
                        Ok(connection) => service.accept(connection, Some(permit)).await,
                        Err(error) => service.diagnostics.record(
                            "handshake_failed",
                            None,
                            Some(&format!("{error:#}")),
                        ),
                    }
                });
            }
            "incoming"
        });
        loop {
            let (socket, _) = tokio::select! {
                stopped = listeners.join_next() => {
                    let name = stopped.context("network listeners gone")?.context("network listener failed")?;
                    bail!("network listener stopped: {name}");
                }
                accepted = listener.accept() => accepted?,
            };
            if !same_user(&socket) {
                continue;
            }
            let Ok(permit) = self.management_slots.clone().try_acquire_owned() else {
                continue;
            };
            let service = self.clone();
            tokio::spawn(async move {
                let _permit = permit;
                let _ = service.management(socket).await;
            });
        }
    }
    async fn accept(
        self: Arc<Self>,
        connection: Connection,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) {
        let mut registered = None;
        let result = tokio::time::timeout(TIMEOUT, async {
            let (mut send, mut recv) = connection.accept_bi().await?;
            let request = Packet::read_header(&mut recv).await?.into_value();
            let cert = identity::remote_certificate(&connection)?;
            let id = match request["op"].as_str() {
                Some("auth") => {
                    let id = request["device_id"].as_str().context("missing device")?;
                    ensure!(self.trusted(id, &cert), "untrusted device");
                    id.to_owned()
                }
                Some("pair") => {
                    let mut peer: Peer = serde_json::from_value(request["peer"].clone())?;
                    ensure!(peer.certificate == cert, "certificate mismatch");
                    peer.validate()?;
                    // Use the authenticated connection's observed address for reverse dialing.
                    peer.address = connection.remote_address().to_string();
                    self.accept_pair(
                        peer,
                        request["token"].as_str().context("missing invitation")?,
                    )
                    .await?
                }
                _ => bail!("unauthorized operation"),
            };
            let slot = self
                .slots
                .clone()
                .try_acquire_owned()
                .context("trusted connection limit")?;
            self.register(&id, &connection)?;
            registered = Some(id);
            Packet::new(json!({"ok":true}), 0)?.write(&mut send).await?;
            send.finish()?;
            Ok::<_, anyhow::Error>(slot)
        })
        .await
        .map_err(anyhow::Error::from)
        .and_then(|r| r);
        drop(permit);
        match result {
            Ok(_slot) => self.connected(connection, registered.unwrap()).await,
            Err(error) => {
                if let Some(id) = registered {
                    self.unregister(&id, &connection);
                }
                self.diagnostics
                    .record("authentication_failed", None, Some(&format!("{error:#}")));
                connection.close(1u32.into(), b"authentication rejected");
            }
        }
    }
    async fn connection(self: &Arc<Self>, id: &str) -> Result<Connection> {
        // One budget includes queueing, TLS, stream credit and authentication.
        // Concurrent callers must not each wait for all earlier 15s attempts.
        let deadline = Instant::now() + TIMEOUT;
        let dialer = {
            let mut state = self.state.lock().unwrap();
            ensure!(state.peers.contains_key(id), "unpaired device");
            if let Some(connection) = state
                .connections
                .get(id)
                .and_then(|list| list.iter().rev().find(|c| c.close_reason().is_none()))
            {
                return Ok(connection.clone());
            }
            state
                .dialers
                .entry(id.to_owned())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let _dial = within(deadline, "wait for peer dial", async {
            Ok::<_, anyhow::Error>(dialer.lock().await)
        })
        .await?;
        let peer = {
            let state = self.state.lock().unwrap();
            let peer = state.peers.get(id).context("unpaired device")?.clone();
            if let Some(connection) = state
                .connections
                .get(id)
                .and_then(|list| list.iter().rev().find(|c| c.close_reason().is_none()))
            {
                return Ok(connection.clone());
            }
            peer
        };
        let old = peer.address.parse()?;
        let pending = self
            .dial_candidates(&peer, None, Some(old), &[], deadline)
            .await?;
        let address = pending.connection.remote_address();
        if address != old {
            // The new route proved the exact pinned certificate AND accepted auth.
            self.set_address(id, address, Some(peer)).await?;
        }
        self.activate(id, pending)
    }
    fn activate(self: &Arc<Self>, id: &str, mut pending: PendingConnection) -> Result<Connection> {
        let connection = pending.connection.clone();
        self.register(id, &connection)?;
        pending.registered = true;
        let service = self.clone();
        let remote = id.to_owned();
        let clone = connection.clone();
        tokio::spawn(async move {
            service.connected(clone, remote).await;
        });
        Ok(connection)
    }
    async fn connected(self: Arc<Self>, connection: Connection, id: String) {
        self.diagnostics.record(
            "connection_opened",
            Some(&id),
            Some(&connection.remote_address().to_string()),
        );
        let mut tasks = JoinSet::new();
        let timing_enabled = std::env::var("PANEFERRY_VIDEO_TIMING").as_deref() == Ok("1");
        let mut sampled_at = Instant::now();
        let mut previous_stats = connection.stats();
        let datagrams_enabled = connection.max_datagram_size().is_some();
        let mut sample_timer =
            tokio::time::interval_at(sampled_at + Duration::from_secs(2), Duration::from_secs(2));
        sample_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let reason = loop {
            tokio::select! {
                result = connection.read_datagram(), if datagrams_enabled => {
                    let bytes = match result {
                        Ok(bytes) => bytes,
                        Err(error) => break error.to_string(),
                    };
                    if let Some((channel, audio)) = AudioDatagram::decode(&bytes) {
                        let state = self.state.lock().unwrap();
                        if let Some(tx) = state.audio_datagrams.get(&(connection.stable_id(), channel)) {
                            // No stream credit or waiting on a slow audio consumer.
                            let _ = tx.try_send(audio);
                        }
                    }
                }
                result = connection.accept_bi() => {
                    let (send,recv) = match result { Ok(streams) => streams, Err(error) => break error.to_string() };
                    if tasks.len() >= 128 || !self.trusted(&id,&identity::remote_certificate(&connection).unwrap_or_default()) { connection.close(1u32.into(),b"device limit or revoked"); break "device limit or revoked".into(); }
                    let service = self.clone(); let conn = connection.clone();
                    let peer = id.clone();
                    let quota = self.state.lock().unwrap().quotas.entry(id.clone()).or_default().clone();
                    tasks.spawn(async move {
                        if let Err(error) = service.clone().stream(conn,send,recv,quota,&peer).await {
                            service.diagnostics.record("stream_ended", Some(&peer), Some(&format!("{error:#}")));
                        }
                    });
                }
                _ = tasks.join_next(), if !tasks.is_empty() => {}
                _ = sample_timer.tick(), if timing_enabled => {
                    let now = Instant::now();
                    let current = connection.stats();
                    self.diagnostics.quic_sample(&id, &previous_stats, &current, now - sampled_at);
                    previous_stats = current;
                    sampled_at = now;
                }
            }
        };
        self.diagnostics
            .record("connection_closed", Some(&id), Some(&reason));
        tasks.abort_all();
        self.unregister(&id, &connection);
    }
    fn unregister(&self, id: &str, connection: &Connection) {
        let closed = connection.stable_id();
        let mut state = self.state.lock().unwrap();
        state.media.retain(|(cid, _), _| *cid != closed);
        state.audio_datagrams.retain(|(cid, _), _| *cid != closed);
        if let Some(list) = state.connections.get_mut(id) {
            list.retain(|c| c.stable_id() != closed);
            if list.is_empty() {
                state.connections.remove(id);
            }
        }
    }
    async fn stream(
        self: Arc<Self>,
        connection: Connection,
        mut send: SendStream,
        mut recv: RecvStream,
        quota: Arc<DeviceQuota>,
        peer: &str,
    ) -> Result<()> {
        let head = tokio::time::timeout(TIMEOUT, Packet::read_header(&mut recv))
            .await??
            .into_value();
        match head["op"].as_str() {
            Some("rwp") => {
                let channel = head["channel"].as_str().context("missing channel")?;
                let channel_uuid = uuid::Uuid::parse_str(channel)?;
                if let EndpointRole::Client(responder) = self.role {
                    let responder = responder.context("client-only service")?;
                    return self.answer_queries(responder, send, recv, &quota).await;
                }
                let socket = UnixStream::connect(&self.config.publisher).await?;
                let audio_datagram =
                    head["audio_datagram"] == true && AudioDatagram::supported(&connection);
                PublishChannel {
                    connection,
                    channel: channel.to_owned(),
                    audio_channel: audio_datagram.then_some(channel_uuid.into_bytes()),
                    quota,
                    peer,
                }
                .publish(send, recv, socket)
                .await
            }
            Some("media") => {
                let channel = head["channel"].as_str().context("missing channel")?;
                let channel = uuid::Uuid::parse_str(channel)?.into_bytes();
                let sender = self
                    .state
                    .lock()
                    .unwrap()
                    .media
                    .get(&(connection.stable_id(), channel))
                    .context("unknown channel")?
                    .clone();
                send.finish()?;
                let media_stream = recv.id().index();
                let result = async {
                    loop {
                        // An idle window must not keep a dropped channel alive.
                        let packet = tokio::select! {
                            _ = sender.closed() => return Ok(()),
                            packet = Packet::read_media(&mut recv, &quota.media) => packet?,
                        };
                        let Some(mut packet) = packet else {
                            return Ok(());
                        };
                        ensure!(
                            packet.value()["type"] == "frame"
                                && packet.value()["window_id"] == head["window_id"],
                            "invalid media"
                        );
                        packet.media_stream = Some(media_stream);
                        tokio::time::timeout(TIMEOUT, sender.send(packet)).await??;
                    }
                    #[allow(unreachable_code)]
                    Ok::<(), anyhow::Error>(())
                }
                .await;
                if result.is_err() {
                    let _ = sender.try_send(Packet::new(
                        json!({"type":"media.failed","window_id":head["window_id"]}),
                        0,
                    )?);
                }
                result
            }
            Some("bulk-upload" | "bulk-download") if matches!(self.role, EndpointRole::Desktop) => {
                let _device = quota
                    .bulk
                    .clone()
                    .try_acquire_owned()
                    .context("device bulk limit")?;
                let _global = self
                    .bulk_slots
                    .clone()
                    .try_acquire_owned()
                    .context("bulk limit")?;
                self.bulk_server(send, recv, &head).await
            }
            _ => bail!("unknown operation"),
        }
    }
    async fn answer_queries(
        &self,
        responder: ReceiverResponder,
        mut send: SendStream,
        mut recv: RecvStream,
        quota: &DeviceQuota,
    ) -> Result<()> {
        send.set_priority(CONTROL_PRIORITY)?;
        let mut barrier = 0u64;
        let mut greeted = false;
        while let Some(packet) =
            tokio::time::timeout(TIMEOUT, Packet::read_query(&mut recv, &quota.control)).await??
        {
            let request = packet.value();
            let kind = request["type"].as_str().filter(|_| {
                request["version"] == 1 && request.as_object().is_some_and(|o| o.len() == 2)
            });
            let reply = |query| responder(query, self.id(), &self.config.name);
            let value = match kind {
                Some("hello") => {
                    greeted = true;
                    reply(ReceiverQuery::Hello)
                }
                Some("node.info") if greeted => reply(ReceiverQuery::NodeInfo),
                Some("display.extension.query") if greeted => {
                    reply(ReceiverQuery::DisplayExtension)
                }
                Some("app.list" | "window.list" | "desktop.list" | "session.list") if greeted => {
                    json!({"version":1,"type":"error","code":"sharing_disabled"})
                }
                _ => json!({"version":1,"type":"error","code":"invalid_request"}),
            };
            // Even rejections advance RWN/2's control watermark exactly once.
            barrier = barrier.checked_add(1).context("sequence overflow")?;
            tokio::time::timeout(TIMEOUT, Packet::new(value, barrier)?.write(&mut send)).await??;
        }
        send.finish()?;
        Ok(())
    }
    async fn routes(self: Arc<Self>) {
        let mut tasks = JoinSet::new();
        let mut listeners: HashMap<String, tokio::task::AbortHandle> = HashMap::new();
        loop {
            while tasks.try_join_next().is_some() {}
            let ids: Vec<_> = self.state.lock().unwrap().peers.keys().cloned().collect();
            let has_peers = !ids.is_empty();
            listeners.retain(|id, task| {
                if ids.contains(id) && !task.is_finished() {
                    true
                } else {
                    task.abort();
                    let _ = fs::remove_file(route_path(&self.config.state, id));
                    false
                }
            });
            for id in ids {
                if listeners.contains_key(&id) {
                    continue;
                }
                let Ok(listener) = bind(&route_path(&self.config.state, &id)) else {
                    continue;
                };
                let service = self.clone();
                let peer = id.clone();
                listeners.insert(
                    id,
                    tasks.spawn(async move {
                        while let Ok((socket, _)) = listener.accept().await {
                            if !same_user(&socket) {
                                continue;
                            }
                            let service = service.clone();
                            let peer = peer.clone();
                            let Ok(permit) = service.slots.clone().try_acquire_owned() else {
                                continue;
                            };
                            tokio::spawn(async move {
                                let _permit = permit;
                                let _ = service.receive(&peer, socket).await;
                            });
                        }
                    }),
                );
            }
            // Notify retains a permit if peers changed during reconciliation.
            // Retry failed binds and replace stopped listeners even without a change.
            tokio::select! {
                _ = self.routes_changed.notified() => {}
                _ = tokio::time::sleep(Duration::from_secs(5)), if has_peers => {}
            }
        }
    }
    async fn management(self: Arc<Self>, socket: UnixStream) -> Result<()> {
        let (read, mut write) = socket.into_split();
        let mut read = BufReader::new(read);
        let request = tokio::time::timeout(TIMEOUT, framing::line(&mut read)).await??;
        let result: Result<Value> = async {
            match request["op"].as_str() {
                Some("status") => Ok(self.status()),
                Some("invite") => Ok(json!({"invitation":self.invite().await?,"expires_in":300})),
                Some("discover") => {
                    Ok(json!({"discovered":self.discover(Duration::from_millis(800)).await}))
                }
                Some("pair") => {
                    #[derive(Deserialize)]
                    struct PairRequest {
                        invitation: String,
                        address: Option<String>,
                        #[serde(default)]
                        addresses: Vec<String>,
                    }
                    let pair: PairRequest = serde_json::from_value(request.clone())
                        .ok()
                        .context("invalid pairing request")?;
                    let peer = self
                        .pair_candidates(&pair.invitation, pair.address.as_deref(), &pair.addresses)
                        .await?;
                    Ok(json!({"device_id":peer.device_id}))
                }
                Some("revoke") => {
                    self.revoke(request["device_id"].as_str().context("device required")?)
                        .await?;
                    Ok(json!({"ok":true}))
                }
                Some("address") => {
                    let id = request["device_id"].as_str().context("device required")?;
                    let address = request["address"]
                        .as_str()
                        .context("address required")?
                        .parse::<SocketAddr>()?;
                    self.update_address(id, address).await?;
                    Ok(json!({"ok":true}))
                }
                Some("bulk-upload" | "bulk-download") => {
                    self.bulk_client(&request, &mut read, &mut write).await?;
                    Ok(Value::Null)
                }
                _ => bail!("unknown management operation"),
            }
        }
        .await;
        if let Err(error) = &result {
            self.diagnostics
                .record("management_failed", None, Some(&format!("{error:#}")));
        }
        if request["op"] == "bulk-upload" || request["op"] == "bulk-download" {
            return result.map(|_| ());
        }
        framing::json(
            &mut write,
            &result.unwrap_or_else(|_| json!({"error":"network_operation_failed"})),
        )
        .await
    }
}
fn local_handshake(kind: &str) -> Value {
    json!({"version":1,"type":kind})
}

fn strip_local_capability(value: &mut Value) -> bool {
    let Some(caps) = value.get_mut("capabilities").and_then(Value::as_array_mut) else {
        return false;
    };
    let before = caps.len();
    caps.retain(|cap| cap != LOCAL_BINARY_FRAME_CAPABILITY);
    caps.len() != before
}

fn advertise_local_frames(hello: &mut Value) -> Result<()> {
    strip_local_capability(hello);
    if hello.get("capabilities").is_none() {
        hello["capabilities"] = json!([]);
    }
    hello["capabilities"]
        .as_array_mut()
        .context("invalid hello capabilities")?
        .push(json!(LOCAL_BINARY_FRAME_CAPABILITY));
    Ok(())
}

#[derive(PartialEq)]
enum PublisherFraming {
    Json,
    AwaitingReady,
    Binary,
}

enum PublisherRequest {
    Keyframe(u64),
    EnableBinary(oneshot::Sender<()>),
}

struct PublishChannel<'a> {
    connection: Connection,
    channel: String,
    audio_channel: Option<[u8; 16]>,
    quota: Arc<DeviceQuota>,
    peer: &'a str,
}
impl PublishChannel<'_> {
    async fn publish(
        self,
        mut send: SendStream,
        mut recv: RecvStream,
        socket: UnixStream,
    ) -> Result<()> {
        let Self {
            connection,
            channel,
            audio_channel,
            quota,
            peer,
        } = self;
        send.set_priority(CONTROL_PRIORITY)?;
        let (read, mut write) = socket.into_split();
        let mut read = BufReader::new(read);
        let mut media: HashMap<u64, MediaQueue> = HashMap::new();
        let mut serial = 0u64;
        let mut workers = JoinSet::new();
        let mut barrier = 0u64;
        let (local_tx, mut local_rx) = mpsc::channel(64);
        let input = async {
            loop {
                // Keep the partially read packet alive while servicing refreshes.
                let packet = Packet::read_control(&mut recv, &quota.control);
                tokio::pin!(packet);
                loop {
                    tokio::select! {
                        packet = &mut packet => {
                            let mut packet = packet?;
                            ensure!(packet.payload().is_empty() && allowed_request(packet.value()), "request not allowed");
                            bind_display_peer(packet.value_mut(), peer)?;
                            tokio::time::timeout(TIMEOUT, framing::json(&mut write, packet.value())).await??;
                            break;
                        }
                        Some(request) = local_rx.recv() => {
                            let (value, sent) = match request {
                                PublisherRequest::Keyframe(id) => (json!({"version":1,"type":"video.keyframe","window_id":id}), None),
                                PublisherRequest::EnableBinary(sent) => (local_handshake(LOCAL_BINARY_FRAME_ENABLE), Some(sent)),
                            };
                            tokio::time::timeout(TIMEOUT, framing::json(&mut write, &value)).await??;
                            if let Some(sent) = sent {
                                let _ = sent.send(());
                            }
                        }
                    }
                }
            }
            #[allow(unreachable_code)]
            Ok::<(), anyhow::Error>(())
        };
        let mut refresh = tokio::time::interval(Duration::from_millis(500));
        let mut supports_refresh = false;
        let output = async {
            let mut mode = PublisherFraming::Json;
            loop {
                // Keep the same partial message and its deadline across ticks.
                let next = framing::read_local(&mut read, mode == PublisherFraming::Binary);
                tokio::pin!(next);
                let message = loop {
                    tokio::select! {
                        message = &mut next => break message?,
                        _ = refresh.tick() => {
                            if supports_refresh {
                                for (&id, slot) in &media {
                                    if slot.needs_keyframe() { let _ = local_tx.try_send(PublisherRequest::Keyframe(id)); }
                                }
                            }
                        }
                        worker = workers.join_next(), if !workers.is_empty() => {
                            match worker.context("media worker ended")? {
                                Ok((window, generation, _result)) => {
                                    if let Some(slot) = media.get_mut(&window).filter(|s| s.serial == generation) { slot.failed(); }
                                },
                                Err(error) if error.is_cancelled() => {},
                                Err(error) => return Err(error.into()),
                            }
                        }
                    }
                };
                let (mut value, payload) = match message {
                    LocalMessage::Json(value) => (value, None),
                    LocalMessage::BinaryFrame { meta, payload } => (meta, Some(payload)),
                    LocalMessage::BinaryAudio { .. } => bail!("unexpected binary audio on IPC"),
                };
                if value["type"] == "audio.frame" {
                    if let Some(channel) = audio_channel {
                        if AudioDatagram::send(&connection, channel, &value)? {
                            // DATAGRAM has no reliable control watermark.
                            continue;
                        }
                    }
                }
                if value["type"] == "frame" {
                    let window = value["window_id"].as_u64().context("missing window")?;
                    ensure!(
                        media.contains_key(&window) || media.len() < 64,
                        "too many active windows"
                    );
                    let slot = media.entry(window).or_default();
                    let packet = match payload {
                        Some(bytes) => slot.prepare_binary(value, bytes, barrier)?,
                        None => slot.prepare(value, barrier)?,
                    };
                    let Some(packet) = packet else { continue };
                    if slot.sender.is_none() {
                        serial = serial.checked_add(1).context("media generation overflow")?;
                        slot.serial = serial;
                        let generation = serial;
                        let (tx, mut rx) = mpsc::channel::<Packet>(8);
                        slot.sender = Some(tx);
                        let connection = connection.clone();
                        let channel = channel.clone();
                        slot.worker = Some(workers.spawn(async move {
                            let result = async {
                                let (mut send, _recv) = within(
                                    Instant::now() + TIMEOUT,
                                    "open media",
                                    connection.open_bi(),
                                )
                                .await?;
                                send.set_priority(MEDIA_PRIORITY)?;
                                let header = Packet::new(
                                    json!({"op":"media","channel":channel,"window_id":window}),
                                    0,
                                )?;
                                within(
                                    Instant::now() + TIMEOUT,
                                    "media header",
                                    header.write(&mut send),
                                )
                                .await?;
                                while let Some(packet) = rx.recv().await {
                                    tokio::time::timeout(TIMEOUT, packet.write(&mut send))
                                        .await??;
                                }
                                send.finish()?;
                                Ok::<_, anyhow::Error>(())
                            }
                            .await;
                            (window, generation, result)
                        }));
                    }
                    // Never wait on an individual window here. Lost P frames
                    // trigger keyframe gating, not broken GOPs.
                    let was_waiting = slot.needs_keyframe();
                    slot.enqueue(packet, &quota.media);
                    if !was_waiting && slot.needs_keyframe() && supports_refresh {
                        let _ = local_tx.try_send(PublisherRequest::Keyframe(window));
                    }
                    ensure!(
                        supports_refresh || !slot.needs_keyframe(),
                        "publisher upgrade required for media recovery"
                    );
                    continue;
                }
                let supports_binary = strip_local_capability(&mut value);
                match value["type"].as_str() {
                    Some("hello") => {
                        supports_refresh = value["capabilities"]
                            .as_array()
                            .is_some_and(|caps| caps.iter().any(|c| c == "video.keyframe"));
                        if supports_binary && mode == PublisherFraming::Json {
                            // The input loop owns the only writer. Wait for its
                            // flush before accepting a ready or forwarding hello.
                            let (sent, flushed) = oneshot::channel();
                            local_tx.send(PublisherRequest::EnableBinary(sent)).await?;
                            flushed.await?;
                            mode = PublisherFraming::AwaitingReady;
                        }
                    }
                    Some(LOCAL_BINARY_FRAME_READY) => {
                        ensure!(
                            mode == PublisherFraming::AwaitingReady
                                && value == local_handshake(LOCAL_BINARY_FRAME_READY),
                            "unexpected local binary ready"
                        );
                        mode = PublisherFraming::Binary;
                        continue;
                    }
                    Some(LOCAL_BINARY_FRAME_ENABLE) => bail!("unexpected local binary enable"),
                    Some("window.destroyed") => {
                        if let Some(id) = value["window_id"].as_u64() {
                            media.remove(&id);
                        }
                    }
                    Some("session.exited" | "session.snapshot") => media.clear(),
                    _ => {}
                }
                barrier = barrier.checked_add(1).context("sequence overflow")?;
                tokio::time::timeout(TIMEOUT, Packet::new(value, barrier)?.write(&mut send))
                    .await??;
            }
            #[allow(unreachable_code)]
            Ok::<(), anyhow::Error>(())
        };
        let result = tokio::select! { r = input => r, r = output => r };
        workers.abort_all();
        result
    }
}

enum RouteOutput {
    Control(Result<Packet>),
    EnableBinary,
}

enum RouteEvent {
    Packet(Packet),
    Audio(AudioDatagram),
    EnableBinary,
}

/// A full-duplex RWP channel. Reads are cancellation-safe: the separate
/// control reader owns partially read packets, including their deadlines.
pub struct InProcessChannel {
    send: tokio::sync::Mutex<Option<SendStream>>,
    reader: tokio::sync::Mutex<RouteReader>,
    _slot: tokio::sync::OwnedSemaphorePermit,
}

impl InProcessChannel {
    pub async fn send(&self, request: &Value) -> Result<()> {
        ensure!(allowed_request(request), "request not allowed");
        let packet = Packet::new(request.clone(), 0)?;
        ensure!(packet.bytes() < 64 * 1024, "request too large");
        let mut slot = self.send.lock().await;
        // Never reuse a partially written stream after cancellation or timeout.
        let mut send = slot.take().context("control stream closed")?;
        within(
            Instant::now() + TIMEOUT,
            "write control request",
            packet.write(&mut send),
        )
        .await?;
        *slot = Some(send);
        Ok(())
    }

    pub async fn recv(&self) -> Result<LocalMessage> {
        let mut reader = self.reader.lock().await;
        match reader.next().await? {
            RouteEvent::Packet(mut packet) => {
                reader.merge.assign_sequence(&mut packet)?;
                packet.into_local()
            }
            RouteEvent::Audio(audio) => Ok(audio.into_local()),
            RouteEvent::EnableBinary => bail!("unexpected local handshake"),
        }
    }
}

struct RouteReader {
    service: Arc<Service>,
    key: RouteKey,
    control: mpsc::Receiver<RouteOutput>,
    task: tokio::task::JoinHandle<()>,
    media: mpsc::Receiver<Packet>,
    audio_datagram_rx: Option<mpsc::Receiver<AudioDatagram>>,
    last_audio: Option<(u64, u64)>,
    pending: Vec<Packet>,
    merge: Merge,
}

impl Drop for RouteReader {
    fn drop(&mut self) {
        self.task.abort();
        let mut state = self.service.state.lock().unwrap();
        state.media.remove(&self.key);
        state.audio_datagrams.remove(&self.key);
    }
}

impl RouteReader {
    // Do not let reordering across transports break a strict JSON receiver.
    // A reused sequence with a *different* timestamp is a publisher protocol
    // error, not a duplicate datagram. Leave that visible to the consumer.
    fn accept_audio(&mut self, sequence: u64, timestamp_ms: u64) -> bool {
        let Some(last) = &mut self.last_audio else {
            return true;
        };
        if sequence < last.0 || (sequence, timestamp_ms) == *last {
            return false;
        }
        *last = (sequence, timestamp_ms);
        true
    }

    async fn next(&mut self) -> Result<RouteEvent> {
        loop {
            while let Some(i) = self
                .pending
                .iter()
                .position(|p| p.barrier() <= self.merge.barrier)
            {
                let packet = self.pending.remove(i);
                if self.merge.current(&packet) {
                    return Ok(RouteEvent::Packet(packet));
                }
            }
            tokio::select! {
                biased;
                event = self.control.recv() => match event.context("control ended")? {
                    RouteOutput::EnableBinary => return Ok(RouteEvent::EnableBinary),
                    RouteOutput::Control(packet) => {
                        let packet = packet?;
                        self.merge.accept_control(&packet)?;
                        let value = packet.value();
                        if value["type"] == "audio.format" {
                            self.last_audio = Some((0, 0));
                        } else if value["type"] == "audio.frame" {
                            // A reliable MTU fallback can arrive behind a newer datagram.
                            if let (Some(sequence), Some(stamp)) = (value["sequence"].as_u64(), value["timestamp_ms"].as_u64()) {
                                if !self.accept_audio(sequence, stamp) { continue; }
                            }
                        }
                        return Ok(RouteEvent::Packet(packet));
                    }
                },
                // A datagram can beat the format on the independent control stream.
                // Hold it in the bounded queue until that format has been delivered.
                Some(audio) = async { self.audio_datagram_rx.as_mut()?.recv().await }, if self.last_audio.is_some() => {
                    if self.accept_audio(audio.sequence, audio.timestamp_ms) {
                        return Ok(RouteEvent::Audio(audio));
                    }
                }
                Some(packet) = self.media.recv(), if self.pending.len() < 8 => {
                    // An independent media reset restarts at an IDR. Never
                    // terminate the control stream or other windows for it.
                    if packet.value()["type"] != "media.failed" {
                        ensure!(packet.value()["type"] == "frame", "invalid media");
                        self.pending.push(packet);
                    }
                }
            }
        }
    }
}

impl Service {
    pub async fn open_in_process_channel(self: &Arc<Self>, peer: &str) -> Result<InProcessChannel> {
        let slot = self
            .slots
            .clone()
            .try_acquire_owned()
            .context("channel limit")?;
        let (tx, rx) = mpsc::channel(8);
        let (send, reader) = self.open_route(peer, tx, rx).await?;
        Ok(InProcessChannel {
            send: tokio::sync::Mutex::new(Some(send)),
            reader: tokio::sync::Mutex::new(reader),
            _slot: slot,
        })
    }

    async fn open_route(
        self: &Arc<Self>,
        peer: &str,
        control_tx: mpsc::Sender<RouteOutput>,
        control: mpsc::Receiver<RouteOutput>,
    ) -> Result<(SendStream, RouteReader)> {
        let channel = uuid::Uuid::new_v4();
        let deadline = Instant::now() + TIMEOUT;
        let connection = self.connection(peer).await?;
        let (mut send, mut recv) =
            within(deadline, "open control stream", connection.open_bi()).await?;
        send.set_priority(CONTROL_PRIORITY)?;
        let key = (connection.stable_id(), channel.into_bytes());
        let supports_datagram = AudioDatagram::supported(&connection);
        let mut header = json!({"op":"rwp","channel":channel.to_string()});
        let (tx, media) = mpsc::channel(8);
        let (quota, audio_datagram_rx) = {
            let mut state = self.state.lock().unwrap();
            ensure!(state.peers.contains_key(peer), "unpaired device");
            state.media.insert(key, tx);
            let audio_datagram_rx = supports_datagram.then(|| {
                header["audio_datagram"] = json!(true);
                let (tx, rx) = mpsc::channel::<AudioDatagram>(16);
                state.audio_datagrams.insert(key, tx);
                rx
            });
            (
                state.quotas.entry(peer.to_owned()).or_default().clone(),
                audio_datagram_rx,
            )
        };
        let task = tokio::spawn(async move {
            loop {
                let packet = Packet::read_control(&mut recv, &quota.control).await;
                let ended = packet.is_err();
                // Deliver EOF after the final control, especially session.exited.
                if control_tx.send(RouteOutput::Control(packet)).await.is_err() || ended {
                    break;
                }
            }
        });
        // Register before exposing the channel to the peer. The guard also
        // covers failed header writes and cancellation during setup.
        let reader = RouteReader {
            service: self.clone(),
            key,
            task,
            control,
            media,
            audio_datagram_rx,
            last_audio: None,
            pending: Vec::new(),
            merge: Merge::default(),
        };
        within(
            deadline,
            "write control header",
            Packet::new(header, 0)?.write(&mut send),
        )
        .await?;
        Ok((send, reader))
    }

    pub async fn receive(self: &Arc<Self>, peer: &str, socket: UnixStream) -> Result<()> {
        let result = self.receive_route(peer, socket).await;
        if let Err(error) = &result {
            self.diagnostics
                .record("route_ended", Some(peer), Some(&format!("{error:#}")));
        }
        result
    }
    async fn receive_route(self: &Arc<Self>, peer: &str, socket: UnixStream) -> Result<()> {
        let (read, mut write) = socket.into_split();
        let mut read = BufReader::new(read);
        let (requests_tx, mut requests) = mpsc::channel(1);
        let (control_tx, control_rx) = mpsc::channel(8);
        let advertised = AtomicBool::new(false);
        // Watch the local caller while dialing as well as while streaming.
        // A closed window/expired RPC cancels its queued attempt immediately.
        // Buffer a bounded number of requests without replaying any of them.
        let local_input = async {
            loop {
                let LocalMessage::Json(mut value) = framing::read_local(&mut read, false).await?
                else {
                    bail!("unexpected local frame request");
                };
                match value["type"].as_str() {
                    Some(LOCAL_BINARY_FRAME_ENABLE) => {
                        ensure!(
                            advertised.load(Ordering::Acquire)
                                && value == local_handshake(LOCAL_BINARY_FRAME_ENABLE),
                            "unexpected local binary enable"
                        );
                        // Queue the switch at the same ordered output point as
                        // controls. Only that task can write to this socket.
                        control_tx.send(RouteOutput::EnableBinary).await?;
                        continue;
                    }
                    Some(LOCAL_BINARY_FRAME_READY) => bail!("unexpected local binary ready"),
                    _ => {}
                }
                strip_local_capability(&mut value);
                requests_tx.send(value).await?;
            }
            #[allow(unreachable_code)]
            Ok::<(), anyhow::Error>(())
        };
        tokio::pin!(local_input);
        let (mut send, mut reader) = tokio::select! {
            result = &mut local_input => return result,
            result = self.open_route(peer, control_tx.clone(), control_rx) => result?,
        };
        let input = async {
            loop {
                let value = requests.recv().await.context("local input ended")?;
                within(
                    Instant::now() + TIMEOUT,
                    "write control request",
                    Packet::new(value, 0)?.write(&mut send),
                )
                .await?;
            }
            #[allow(unreachable_code)]
            Ok::<(), anyhow::Error>(())
        };
        let output = async {
            let mut local_binary = false;
            loop {
                let mut packet = match reader.next().await? {
                    RouteEvent::Packet(packet) => packet,
                    RouteEvent::Audio(audio) => {
                        let value = audio
                            .into_local()
                            .into_audio_json()
                            .context("expected audio")?;
                        tokio::time::timeout(TIMEOUT, framing::json(&mut write, &value)).await??;
                        continue;
                    }
                    RouteEvent::EnableBinary => {
                        let ready = local_handshake(LOCAL_BINARY_FRAME_READY);
                        tokio::time::timeout(TIMEOUT, framing::json(&mut write, &ready)).await??;
                        local_binary = true;
                        continue;
                    }
                };
                let hello = packet.value()["type"] == "hello";
                if hello {
                    advertise_local_frames(packet.value_mut())?;
                }
                reader
                    .merge
                    .deliver(&mut write, packet, local_binary)
                    .await?;
                if hello {
                    advertised.store(true, Ordering::Release);
                }
            }
            #[allow(unreachable_code)]
            Ok::<(), anyhow::Error>(())
        };
        tokio::select! { r = &mut local_input => r, r = input => r, r = output => r }
    }
    async fn bulk_server(
        &self,
        mut send: SendStream,
        mut recv: RecvStream,
        head: &Value,
    ) -> Result<()> {
        let agent = self
            .config
            .bulk_agent
            .as_ref()
            .context("bulk unsupported")?;
        // Bulk is subject to the same publisher sharing switch.
        let socket = UnixStream::connect(&self.config.publisher).await?;
        let (read, mut write) = socket.into_split();
        let mut read = BufReader::new(read);
        tokio::time::timeout(Duration::from_secs(1), async {
            framing::json(&mut write, &json!({"version":1,"type":"hello"})).await?;
            framing::line(&mut read).await?;
            check_sharing(&mut read, &mut write).await
        })
        .await??;
        let mut command = tokio::process::Command::new(agent);
        if head["op"] == "bulk-upload" {
            command.arg("clipboard-upload");
        } else {
            let id = head["transfer_id"].as_str().context("missing transfer")?;
            ensure!(
                !id.is_empty()
                    && id.len() <= 100
                    && id
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c)),
                "invalid transfer"
            );
            command.args(["clipboard-download", id]);
        }
        let mut child = command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let mut input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        send.set_priority(BULK_PRIORITY)?;
        let transfer = tokio::time::timeout(Duration::from_secs(300), async {
            let upload = async {
                tokio::io::copy(&mut recv, &mut input).await?;
                input.shutdown().await?;
                drop(input);
                Ok::<_, anyhow::Error>(())
            };
            let download = async {
                let mut bytes = vec![0; 64 * 1024];
                loop {
                    let n = output.read(&mut bytes).await?;
                    if n == 0 {
                        break;
                    }
                    send.write_u32(n as u32).await?;
                    send.write_all(&bytes[..n]).await?;
                }
                Ok::<_, anyhow::Error>(())
            };
            tokio::try_join!(upload, download)?;
            ensure!(child.wait().await?.success(), "bulk failed");
            send.write_u32(0).await?;
            send.finish()?;
            Ok::<_, anyhow::Error>(())
        });
        let result = tokio::select! {
            result = transfer => result.map_err(anyhow::Error::from).and_then(|r| r),
            result = watch_sharing(&mut read, &mut write) => result,
        };
        if result.is_err() {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        }
        result
    }
    async fn open_bulk(
        self: &Arc<Self>,
        request: &Value,
        deadline: Instant,
    ) -> Result<(SendStream, RecvStream)> {
        // Stream credit and header writes can stall even on an authenticated,
        // live connection. Bound all setup stages, not just the later body copy,
        // so a stalled peer cannot retain local management slots indefinitely.
        let connection = within(
            deadline,
            "connect bulk peer",
            self.connection(request["device_id"].as_str().context("device required")?),
        )
        .await?;
        let (mut send, recv) = within(deadline, "open bulk stream", connection.open_bi()).await?;
        send.set_priority(BULK_PRIORITY)?;
        within(
            deadline,
            "write bulk header",
            Packet::new(request.clone(), 0)?.write(&mut send),
        )
        .await?;
        Ok((send, recv))
    }
    async fn bulk_client<R: tokio::io::AsyncRead + Unpin, W: tokio::io::AsyncWrite + Unpin>(
        self: &Arc<Self>,
        request: &Value,
        read: &mut R,
        write: &mut W,
    ) -> Result<()> {
        let (mut send, mut recv) = self.open_bulk(request, Instant::now() + TIMEOUT).await?;
        tokio::time::timeout(Duration::from_secs(300), async {
            let input = async {
                tokio::io::copy(read, &mut send).await?;
                send.finish()?;
                Ok::<_, anyhow::Error>(())
            };
            let output = async {
                receive_bulk(&mut recv, write, true).await?;
                write.shutdown().await?;
                Ok::<_, anyhow::Error>(())
            };
            tokio::try_join!(input, output)?;
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        Ok(())
    }
}
/// The compatibility edge assigns delivery sequence numbers after stream merge.
/// Frames retain their source control watermark and cannot precede metadata or
/// revive a destroyed/hidden/resized window. Each media stream preserves codec order.
#[derive(Default)]
struct Merge {
    barrier: u64,
    sequence: u64,
    source_high_water: u64,
    reset: u64,
    windows: HashMap<u64, (u64, u64, bool)>,
    media_streams: HashMap<u64, u64>,
}
impl Merge {
    fn accept_control(&mut self, packet: &Packet) -> Result<()> {
        ensure!(
            !matches!(
                packet.value()["type"].as_str(),
                Some(LOCAL_BINARY_FRAME_ENABLE | LOCAL_BINARY_FRAME_READY)
            ),
            "local handshake on QUIC"
        );
        ensure!(
            packet.value()["type"] != "frame"
                && self.barrier.checked_add(1) == Some(packet.barrier()),
            "control ordering"
        );
        self.barrier = packet.barrier();
        self.observe(packet.value())
    }

    fn observe(&mut self, value: &Value) -> Result<()> {
        match value["type"].as_str() {
            Some("session.snapshot" | "session.exited") => {
                self.windows.clear();
                self.media_streams.clear();
                self.reset = self.barrier;
                if let Some(windows) = value["windows"].as_array() {
                    for window in windows {
                        ensure!(window.is_object(), "invalid snapshot window");
                        let mut window = window.clone();
                        window["type"] = json!("window.created");
                        self.observe(&window)?;
                    }
                }
            }
            Some("window.created" | "window.metadata" | "window.destroyed") => {
                if let Some(id) = value["window_id"].as_u64() {
                    if value["type"] == "window.destroyed" {
                        self.windows.remove(&id);
                        self.media_streams.remove(&id);
                        return Ok(());
                    }
                    if value["type"] == "window.metadata" && !self.windows.contains_key(&id) {
                        return Ok(());
                    }
                    ensure!(
                        self.windows.contains_key(&id) || self.windows.len() < 128,
                        "active window limit"
                    );
                    let previous =
                        self.windows
                            .get(&id)
                            .copied()
                            .unwrap_or((self.barrier, 0, true));
                    let destroyed =
                        value["type"] == "window.destroyed" || value["visible"] == false;
                    let revision = value["geometry_revision"].as_u64().unwrap_or(previous.1);
                    let generation = if value["type"] == "window.created" || destroyed || previous.2
                    {
                        self.barrier
                    } else {
                        previous.0
                    };
                    self.windows.insert(id, (generation, revision, destroyed));
                }
            }
            _ => {}
        }
        Ok(())
    }
    fn current(&mut self, packet: &Packet) -> bool {
        let Some(id) = packet.value()["window_id"].as_u64() else {
            return false;
        };
        if packet.barrier() < self.reset
            || !self
                .windows
                .get(&id)
                .is_some_and(|(born, revision, hidden)| {
                    !hidden
                        && packet.barrier() >= *born
                        && packet.value()["geometry_revision"].as_u64() == Some(*revision)
                })
        {
            return false;
        }
        if let Some(stream) = packet.media_stream {
            // A restarted media stream begins at an IDR, but QUIC only orders
            // within each stream. Once its new frames are delivered, late old
            // stream P frames must never be spliced into the replacement GOP.
            let latest = self.media_streams.entry(id).or_insert(stream);
            if stream < *latest {
                return false;
            }
            *latest = stream;
        }
        true
    }
    fn assign_sequence(&mut self, packet: &mut Packet) -> Result<()> {
        // A new control watermark cannot have been overtaken by newer media.
        // Check touch grants before renumbering can disguise a stale grant.
        // Older media can still arrive late on a different stream.
        let source = packet.value()["seq"].as_u64().unwrap_or(0);
        if packet.value()["type"] == "display.extension.input" {
            ensure!(source > self.source_high_water, "invalid_protocol");
        }
        self.source_high_water = self.source_high_water.max(source);
        if packet.value().get("seq").is_some() {
            self.sequence += 1;
            packet.value_mut()["seq"] = json!(self.sequence);
        }
        Ok(())
    }
    async fn deliver<W: tokio::io::AsyncWrite + Unpin>(
        &mut self,
        write: &mut W,
        mut packet: Packet,
        local_binary: bool,
    ) -> Result<()> {
        self.assign_sequence(&mut packet)?;
        if local_binary && packet.value()["type"] == "frame" {
            tokio::time::timeout(
                TIMEOUT,
                framing::write_local_binary_frame(write, packet.value(), packet.payload()),
            )
            .await?
        } else {
            tokio::time::timeout(TIMEOUT, framing::json(write, &packet.restore())).await?
        }
    }
}
// The publisher socket is shared by paired devices. Only the network service
// knows which authenticated connection owns a display offer.
fn bind_display_peer(request: &mut Value, peer: &str) -> Result<()> {
    if matches!(
        request["type"].as_str(),
        Some("display.extension.query" | "display.extension.attach" | "display.extension.release")
    ) {
        ensure!(request.get("peer_id").is_none(), "unexpected peer identity");
        request["peer_id"] = json!(peer);
    }
    Ok(())
}

fn allowed_request(value: &Value) -> bool {
    value["version"] == 1
        // Isolation policy and reclaim belong exclusively to management.sock.
        && !value["type"]
            .as_str()
            .is_some_and(|kind| kind.starts_with("isolation."))
        && !value["capabilities"]
            .as_array()
            .is_some_and(|caps| caps.iter().any(|cap| cap == LOCAL_BINARY_FRAME_CAPABILITY))
        && matches!(
            value["type"].as_str(),
            Some(
                "hello"
                    | "display.extension.query"
                    | "display.extension.attach"
                    | "display.extension.release"
                    | "audio.subscribe"
                    | "audio.mode"
                    | "audio.ack"
                    | "node.info"
                    | "app.list"
                    | "window.list"
                    | "desktop.list"
                    | "session.list"
                    | "video.enable"
                    | "video.configure"
                    | "video.activity"
                    | "video.feedback"
                    | "video.keyframe"
                    | "app.launch"
                    | "window.attach"
                    | "desktop.start"
                    | "session.resume"
                    | "session.detach"
                    | "window.focus"
                    | "window.close"
                    | "window.close.request"
                    | "window.configure"
                    | "window.restore"
                    | "input.pointer"
                    | "input.key"
                    | "input.key.logical"
                    | "input.text.commit"
                    | "clipboard.paste"
                    | "clipboard.copy"
                    | "clipboard.cut"
                    | "clipboard.paste.bundle"
                    | "clipboard.copy.bundle"
                    | "clipboard.inline.paste"
                    | "clipboard.inline.copy"
            )
        )
}

async fn check_sharing<R: tokio::io::AsyncBufRead + Unpin, W: tokio::io::AsyncWrite + Unpin>(
    read: &mut R,
    write: &mut W,
) -> Result<()> {
    framing::json(write, &json!({"version":1,"type":"node.info"})).await?;
    ensure!(
        framing::line(read).await?["sharing_enabled"] == true,
        "sharing disabled"
    );
    Ok(())
}
async fn watch_sharing<R: tokio::io::AsyncBufRead + Unpin, W: tokio::io::AsyncWrite + Unpin>(
    read: &mut R,
    write: &mut W,
) -> Result<()> {
    loop {
        tokio::time::sleep(Duration::from_millis(250)).await;
        tokio::time::timeout(Duration::from_secs(1), check_sharing(read, write)).await??;
    }
}

/// A success terminator prevents truncated/failed bulk commands from looking
/// like successful EOF to the existing clipboard implementation.
pub async fn receive_bulk<R: tokio::io::AsyncRead + Unpin, W: tokio::io::AsyncWrite + Unpin>(
    read: &mut R,
    write: &mut W,
    framed: bool,
) -> Result<()> {
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let size = read.read_u32().await?;
        ensure!(size as usize <= buffer.len(), "bulk chunk too large");
        if framed {
            write.write_u32(size).await?;
        }
        if size == 0 {
            write.flush().await?;
            return Ok(());
        }
        let bytes = &mut buffer[..size as usize];
        read.read_exact(bytes).await?;
        write.write_all(bytes).await?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    mod audio_datagrams;
    mod lan_pairing;

    #[test]
    fn stale_display_input_cannot_gain_a_fresh_sequence_during_merge() -> Result<()> {
        let mut merge = Merge::default();
        let mut deliver = |value| {
            let mut packet = Packet::new(value, 1)?;
            merge.assign_sequence(&mut packet)?;
            Ok::<_, anyhow::Error>(packet.value()["seq"].clone())
        };
        assert_eq!(deliver(json!({"type":"session.snapshot","seq":12}))?, 1);
        let input = |seq| json!({"type":"display.extension.input","seq":seq,"allow_input":true});
        assert_eq!(deliver(input(json!(20)))?, 2);
        assert_eq!(
            deliver(json!({"type":"frame","codec":"h264","data":"YQ==","seq":17}))?,
            3
        );
        for seq in [json!(20), json!(19), json!(null), json!("21"), json!(21.0)] {
            assert!(deliver(input(seq)).is_err());
        }
        assert!(deliver(json!({"type":"display.extension.input"})).is_err());
        assert_eq!(deliver(input(json!(21)))?, 4);
        Ok(())
    }

    #[test]
    fn concurrent_window_control_never_grants_host_management() {
        for kind in ["app.launch", "window.attach", "window.focus"] {
            assert!(allowed_request(&json!({"version":1,"type":kind})));
        }
        for kind in [
            "isolation.set",
            "isolation.reclaim",
            "isolation.status",
            "sharing.set",
        ] {
            assert!(!allowed_request(
                &json!({"version":1,"type":kind,"enabled":true})
            ));
        }
    }

    #[test]
    fn adaptive_state_is_publisher_only() {
        assert!(allowed_request(
            &json!({"version":1,"type":"window.restore"})
        ));
        assert!(!allowed_request(
            &json!({"version":1,"type":"window.adaptive.state"})
        ));
    }

    #[test]
    fn display_extensions_bind_the_authenticated_peer_and_keep_offers_local() {
        for kind in [
            "display.extension.query",
            "display.extension.attach",
            "display.extension.release",
        ] {
            let mut request = json!({"version":1,"type":kind});
            assert!(allowed_request(&request));
            bind_display_peer(&mut request, "authenticated").unwrap();
            assert_eq!(request["peer_id"], "authenticated");
            assert!(bind_display_peer(&mut request, "another").is_err());
        }
        for kind in [
            "display.extension.offer",
            "display.extension.input",
            "display.extension.stop",
            "display.extension.shutdown",
            "display.extension.local",
        ] {
            assert!(!allowed_request(&json!({"version":1,"type":kind})));
        }
    }

    #[test]
    fn binary_negotiation_is_local_and_hello_advertises_it_once() {
        let mut merge = Merge::default();
        for kind in [LOCAL_BINARY_FRAME_ENABLE, LOCAL_BINARY_FRAME_READY] {
            assert!(!allowed_request(&local_handshake(kind)));
            let forged = Packet::new(local_handshake(kind), 1).unwrap();
            assert!(merge.accept_control(&forged).is_err());
            assert_eq!(merge.barrier, 0);
        }
        let mut hello = json!({"type":"hello","version":1,
            "capabilities":[LOCAL_BINARY_FRAME_CAPABILITY, "native.h264", LOCAL_BINARY_FRAME_CAPABILITY]});
        assert!(!allowed_request(&hello));
        advertise_local_frames(&mut hello).unwrap();
        assert_eq!(
            hello["capabilities"],
            json!(["native.h264", LOCAL_BINARY_FRAME_CAPABILITY])
        );
        assert!(strip_local_capability(&mut hello));
        assert_eq!(hello["capabilities"], json!(["native.h264"]));
        assert!(allowed_request(&hello));
        let mut legacy = json!({"type":"hello","version":1});
        advertise_local_frames(&mut legacy).unwrap();
        assert_eq!(
            legacy["capabilities"],
            json!([LOCAL_BINARY_FRAME_CAPABILITY])
        );
    }

    #[test]
    fn retired_page_scale_is_not_forwarded() {
        assert!(!allowed_request(&json!({
            "version": 1, "type": "window.page-scale", "window_id": 7, "scale": 2
        })));
    }

    fn test_service() -> (tempfile::TempDir, Arc<Service>) {
        // macOS Unix socket paths must stay short; Windows has no /tmp.
        #[cfg(unix)]
        let root = tempfile::tempdir_in("/tmp").unwrap();
        #[cfg(not(unix))]
        let root = tempfile::tempdir().unwrap();
        let service = Service::new(Config {
            state: root.path().join("n"),
            publisher: root.path().join("p.sock"),
            listen: "127.0.0.1:0".parse().unwrap(),
            name: "test".into(),
            device_id: None,
            bulk_agent: None,
        })
        .unwrap();
        (root, service)
    }

    #[tokio::test]
    async fn client_redial_registers_media_and_drop_removes_only_its_route() -> Result<()> {
        let (root, source) = test_service();
        let listener = bind(&source.config.publisher)?;
        let mut tasks = JoinSet::new();
        tasks.spawn(source.clone().run());
        let client = Service::new_client_only(root.path().join("client"), "phone".into(), None)?;
        client
            .pair(&source.invite().await?, &source.address().to_string())
            .await?;
        let old = client.connection(source.id()).await?;
        old.close(0u32.into(), b"test redial");
        tokio::time::timeout(Duration::from_secs(5), async {
            let first = client.open_in_process_channel(source.id()).await?;
            let (mut publisher, _) = listener.accept().await?;
            let second = client.open_in_process_channel(source.id()).await?;
            assert_eq!(client.state.lock().unwrap().media.len(), 2);
            drop(second);
            assert_eq!(client.state.lock().unwrap().media.len(), 1);
            framing::json(&mut publisher, &json!({"version":1,"type":"window.created",
                "window_id":1,"geometry_revision":1})).await?;
            framing::json(&mut publisher, &json!({"version":1,"type":"frame","window_id":1,
                "geometry_revision":1,"key_frame":true,"codec":"h264","data":"YQ=="})).await?;
            assert!(matches!(first.recv().await?, LocalMessage::Json(_)));
            assert!(matches!(first.recv().await?, LocalMessage::BinaryFrame {payload,..} if payload==b"a"));
            let task = first.reader.lock().await.task.abort_handle();
            drop(first);
            assert!(client.state.lock().unwrap().media.is_empty());
            assert_eq!(client.slots.available_permits(), 64);
            while !task.is_finished() { tokio::task::yield_now().await; }
            Ok(())
        }).await?
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_local_output_times_out_for_control_and_media() {
        for (value, binary) in [
            (json!({"type":"hello"}), false),
            (json!({"type":"frame","codec":"h264","data":"YQ=="}), false),
            (
                json!({"version":1,"type":"frame","codec":"h264","data":"YQ=="}),
                true,
            ),
        ] {
            let (mut write, _reader) = tokio::io::duplex(1);
            let packet = Packet::new(value, 1).unwrap();
            let error = Merge::default()
                .deliver(&mut write, packet, binary)
                .await
                .unwrap_err();
            assert!(error.is::<tokio::time::error::Elapsed>());
        }
    }

    #[tokio::test]
    async fn closed_endpoint_stops_service_without_a_management_request() {
        let (_root, service) = test_service();
        let task = tokio::spawn(service.clone().run());
        service.endpoint.close(0u32.into(), b"test complete");
        let error = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(error.to_string().contains("incoming"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn peer_changes_wake_idle_routes_and_revoke_removes_dialer() {
        let (_root, service) = test_service();
        let (_other, remote) = test_service();
        let path = route_path(&service.config.state, remote.id());
        let routes = tokio::spawn(service.clone().routes());
        tokio::task::yield_now().await;
        service.persist_peer(remote.local_peer()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while !path.exists() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        service
            .state
            .lock()
            .unwrap()
            .dialers
            .insert(remote.id().into(), Arc::default());
        service.revoke(remote.id()).await.unwrap();
        assert!(!service
            .state
            .lock()
            .unwrap()
            .dialers
            .contains_key(remote.id()));
        tokio::time::timeout(Duration::from_secs(2), async {
            while path.exists() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        routes.abort();
    }

    #[tokio::test]
    async fn cancelled_persistence_keeps_its_turn_until_disk_and_memory_agree() {
        let (_root, service) = test_service();
        let (_a, first) = test_service();
        let (_b, second) = test_service();
        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let writer = service.clone();
        let peer = first.local_peer();
        let task = tokio::spawn(async move {
            writer
                .persist(move |service| {
                    started.send(()).unwrap();
                    wait.recv_timeout(Duration::from_secs(5))?;
                    service.save_peer(peer, None)
                })
                .await
        });
        ready.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert!(service.persistence.try_lock().is_err());
        assert!(service.status()["peers"].as_array().unwrap().is_empty());
        release.send(()).unwrap();
        service.persist_peer(second.local_peer()).await.unwrap();
        let path = service.config.state.join("peers.json");
        let peers: HashMap<String, Peer> = identity::read(&path).unwrap();
        assert!(peers.contains_key(first.id()) && peers.contains_key(second.id()));
        assert_eq!(service.state.lock().unwrap().peers.len(), 2);
        service.revoke(first.id()).await.unwrap();
        assert!(service
            .update_address(first.id(), second.address())
            .await
            .is_err());
        let peers: HashMap<String, Peer> = identity::read(&path).unwrap();
        assert!(!peers.contains_key(first.id()));
    }

    #[tokio::test]
    async fn connection_exit_only_removes_its_own_generation() {
        let (_root, service) = test_service();
        let (_other, remote) = test_service();
        service.persist_peer(remote.local_peer()).await.unwrap();
        let connect = || async {
            let dialing = service
                .endpoint
                .connect_with(
                    service
                        .identity
                        .client(&remote.identity.certificate)
                        .unwrap(),
                    remote.address(),
                    "lan-remoteapp",
                )
                .unwrap();
            let (client, server) = tokio::join!(dialing, async {
                remote.endpoint.accept().await.unwrap().await.unwrap()
            });
            let client = client.unwrap();
            service.register(remote.id(), &client).unwrap();
            (client, server)
        };
        let (old, _old_server) = connect().await;
        let (new, _new_server) = connect().await;
        old.close(0u32.into(), b"old");
        service.clone().connected(old, remote.id().into()).await;
        {
            let state = service.state.lock().unwrap();
            let live = &state.connections[remote.id()];
            assert_eq!(live.len(), 1);
            assert_eq!(live[0].stable_id(), new.stable_id());
        }
        new.close(0u32.into(), b"new");
        service.clone().connected(new, remote.id().into()).await;
        assert!(!service
            .state
            .lock()
            .unwrap()
            .connections
            .contains_key(remote.id()));
    }

    // Keep the receiving end of QUIC raw so tests can inspect RWN/2 without
    // the route injecting its own local capabilities or rewriting sequences.
    struct PublisherFixture {
        client: Connection,
        requests: SendStream,
        responses: RecvStream,
        fixture: UnixStream,
        publishing: tokio::task::JoinHandle<Result<()>>,
    }
    async fn publisher_fixture(source: &Service, remote: &Service) -> PublisherFixture {
        let dialing = remote
            .endpoint
            .connect_with(
                remote
                    .identity
                    .client(&source.identity.certificate)
                    .unwrap(),
                source.address(),
                "lan-remoteapp",
            )
            .unwrap();
        let (client, server) = tokio::join!(dialing, async {
            source.endpoint.accept().await.unwrap().await.unwrap()
        });
        let client = client.unwrap();
        let (mut requests, responses) = client.open_bi().await.unwrap();
        Packet::new(json!({"version":1,"type":"hello"}), 0)
            .unwrap()
            .write(&mut requests)
            .await
            .unwrap();
        let (send, recv) = server.accept_bi().await.unwrap();
        let path = &source.config.publisher;
        let listener = bind(path).unwrap();
        let (fixture, publisher) = tokio::join!(UnixStream::connect(path), listener.accept());
        let fixture = fixture.unwrap();
        let (publisher, _) = publisher.unwrap();
        let channel = PublishChannel {
            connection: server,
            channel: "test".into(),
            audio_channel: None,
            quota: Arc::new(DeviceQuota::default()),
            peer: "test-peer",
        };
        let publishing = tokio::spawn(channel.publish(send, recv, publisher));
        PublisherFixture {
            client,
            requests,
            responses,
            fixture,
            publishing,
        }
    }

    #[tokio::test]
    async fn local_handshake_stays_off_quic_and_keeps_exact_control_watermarks() -> Result<()> {
        let (_root, source) = test_service();
        let (_remote_root, remote) = test_service();
        tokio::time::timeout(Duration::from_secs(5), async {
            let PublisherFixture { client, mut requests, mut responses, fixture, publishing } =
                publisher_fixture(&source, &remote).await;
            let mut local = BufReader::new(fixture);
            assert_eq!(framing::line(&mut local).await?["type"], "hello");
            let hello = json!({"type":"hello","version":1,"capabilities":[
                "native.h264",LOCAL_BINARY_FRAME_CAPABILITY,"video.keyframe",LOCAL_BINARY_FRAME_CAPABILITY]});
            framing::json(local.get_mut(), &hello).await?;
            assert_eq!(framing::line(&mut local).await?, local_handshake(LOCAL_BINARY_FRAME_ENABLE));
            let hello = Packet::read(&mut responses).await?;
            assert_eq!(hello.barrier(), 1);
            assert_eq!(hello.value(), &json!({"type":"hello","version":1,
                "capabilities":["native.h264","video.keyframe"]}));
            framing::json(local.get_mut(), &local_handshake(LOCAL_BINARY_FRAME_READY)).await?;
            let created = json!({"version":1,"type":"window.created","window_id":4,"geometry_revision":1});
            framing::json(local.get_mut(), &created).await?;
            let meta = json!({"version":1,"type":"frame","window_id":4,"geometry_revision":1,
                "key_frame":true,"codec":"h264","stream_id":7,"seq":42,"width":32,"height":24,
                "encoded_width":32,"encoded_height":24});
            let bytes = b"\0\xff\n\0PFB";
            framing::write_local_binary_frame(local.get_mut(), &meta, bytes).await?;
            let control = Packet::read(&mut responses).await?;
            assert_eq!(control.value(), &created);
            assert_eq!(control.barrier(), 2);
            let (_send, mut media) = client.accept_bi().await?;
            let header = Packet::read_header(&mut media).await?;
            assert_eq!(header.value()["op"], "media");
            assert_eq!(header.value()["window_id"], 4);
            let frame = Packet::read(&mut media).await?;
            assert_eq!(frame.value(), &meta);
            assert_eq!(frame.payload(), bytes);
            assert_eq!(frame.barrier(), 2);

            // A peer bypassing receive_route still cannot negotiate with the publisher.
            Packet::new(local_handshake(LOCAL_BINARY_FRAME_ENABLE), 0)?.write(&mut requests).await?;
            assert_eq!(publishing.await?.unwrap_err().to_string(), "request not allowed");
            assert!(framing::line(&mut local).await.is_err());
            Ok(())
        }).await?
    }

    #[tokio::test]
    async fn audio_mode_is_forwarded_but_reclaim_never_reaches_the_publisher() -> Result<()> {
        let (_root, source) = test_service();
        let (_remote_root, remote) = test_service();
        tokio::time::timeout(Duration::from_secs(5), async {
            let PublisherFixture {
                client: _client,
                mut requests,
                mut responses,
                fixture,
                publishing,
            } = publisher_fixture(&source, &remote).await;
            let mut local = BufReader::new(fixture);
            assert_eq!(framing::line(&mut local).await?["type"], "hello");
            let hello = json!({"version":1,"type":"hello","capabilities":["audio.system.opus.v1","audio.takeover.v1"]});
            framing::json(local.get_mut(), &hello).await?;
            assert_eq!(Packet::read(&mut responses).await?.value(), &hello);
            for kind in ["audio.subscribe", "audio.mode"] {
                let message = json!({"version":1,"type":kind,"mode":"takeover"});
                Packet::new(message.clone(), 0)?.write(&mut requests).await?;
                assert_eq!(framing::line(&mut local).await?, message);
            }
            Packet::new(json!({"version":1,"type":"audio.reclaim"}), 0)?
                .write(&mut requests)
                .await?;
            assert_eq!(publishing.await?.unwrap_err().to_string(), "request not allowed");
            assert!(framing::line(&mut local).await.is_err());
            Ok(())
        }).await?
    }

    #[tokio::test]
    async fn audio_subscription_uses_an_independent_ordered_quic_stream() {
        let (_root, source) = test_service();
        let (_remote_root, remote) = test_service();
        let PublisherFixture {
            client: _client,
            mut requests,
            mut responses,
            fixture,
            publishing,
        } = publisher_fixture(&source, &remote).await;
        let fixture = tokio::spawn(async move {
            let (read, mut write) = fixture.into_split();
            let mut read = BufReader::new(read);
            assert_eq!(framing::line(&mut read).await.unwrap()["type"], "hello");
            framing::json(
                &mut write,
                &json!({"type":"hello","capabilities":["audio.system.opus.v1"]}),
            )
            .await
            .unwrap();
            assert_eq!(
                framing::line(&mut read).await.unwrap()["type"],
                "audio.subscribe"
            );
            framing::json(&mut write, &json!({"type":"audio.format","codec":"opus","sample_rate":48000,"channels":2,"frame_samples":480})).await.unwrap();
            for sequence in 1..=3 {
                framing::json(&mut write, &json!({"type":"audio.frame","sequence":sequence,"timestamp_ms":sequence*10,"data":"AQID"})).await.unwrap();
                let ack = framing::line(&mut read).await.unwrap();
                assert_eq!(ack["type"], "audio.ack");
                assert_eq!(ack["sequence"], sequence);
            }
        });
        assert_eq!(
            Packet::read(&mut responses).await.unwrap().value()["type"],
            "hello"
        );
        Packet::new(json!({"version":1,"type":"audio.subscribe"}), 0)
            .unwrap()
            .write(&mut requests)
            .await
            .unwrap();
        assert_eq!(
            Packet::read(&mut responses).await.unwrap().value()["type"],
            "audio.format"
        );
        for sequence in 1..=3 {
            let packet = Packet::read(&mut responses).await.unwrap();
            assert_eq!(packet.barrier(), sequence + 2);
            assert!(packet.payload().is_empty());
            assert_eq!(packet.restore()["data"], "AQID");
            Packet::new(
                json!({"version":1,"type":"audio.ack","sequence":sequence}),
                0,
            )
            .unwrap()
            .write(&mut requests)
            .await
            .unwrap();
        }
        tokio::time::timeout(Duration::from_secs(5), fixture)
            .await
            .unwrap()
            .unwrap();
        publishing.abort();
    }

    #[tokio::test]
    async fn stalled_video_keeps_ordered_input_resize_and_control_live_then_recovers() {
        use base64::engine::general_purpose::STANDARD;
        let (root, service) = test_service();
        let (_remote_root, remote) = test_service();
        let mut client_config = remote
            .identity
            .client(&service.identity.certificate)
            .unwrap();
        let mut transport = quinn::TransportConfig::default();
        // The 1 MiB frame cannot complete while the media receiver is stalled.
        // Leave connection credit for the independent control/other-window streams.
        transport
            .stream_receive_window((32u32 * 1024).into())
            .receive_window((256u32 * 1024).into());
        client_config.transport_config(Arc::new(transport));
        let dialing = remote
            .endpoint
            .connect_with(client_config, service.address(), "lan-remoteapp")
            .unwrap();
        let accepting = async { service.endpoint.accept().await.unwrap().await.unwrap() };
        let (client, server) = tokio::join!(dialing, accepting);
        let client = client.unwrap();
        let (mut requests, mut controls) = client.open_bi().await.unwrap();
        requests.set_priority(CONTROL_PRIORITY).unwrap();
        let inputs = vec![
            json!({"version":1,"type":"input.pointer","window_id":1,"x":20,"y":30,"button":1,"pressed":true}),
            json!({"version":1,"type":"input.pointer","window_id":1,"x":20,"y":30,"button":1,"pressed":false}),
            json!({"version":1,"type":"input.key","window_id":1,"keysym":0xff51,"pressed":true}),
            json!({"version":1,"type":"input.key","window_id":1,"keysym":0xff51,"pressed":false}),
            json!({"version":1,"type":"window.configure","window_id":1,"width":800,"height":600}),
        ];
        let expected_inputs = inputs.clone();
        Packet::new(json!({"type":"hello","version":1}), 0)
            .unwrap()
            .write(&mut requests)
            .await
            .unwrap();
        let (send, recv) = server.accept_bi().await.unwrap();
        let fixture_path = root.path().join("fixture.sock");
        let listener = bind(&fixture_path).unwrap();
        let (fixture, publisher) =
            tokio::join!(UnixStream::connect(&fixture_path), listener.accept());
        let fixture = fixture.unwrap();
        let (publisher, _) = publisher.unwrap();
        let quota = Arc::new(DeviceQuota::default());
        let channel = PublishChannel {
            connection: server,
            channel: "test".into(),
            audio_channel: None,
            quota: quota.clone(),
            peer: "test-peer",
        };
        let publishing = tokio::spawn(channel.publish(send, recv, publisher));
        let (refreshed, refresh_seen) = tokio::sync::oneshot::channel();
        let fixture = tokio::spawn(async move {
            let (read, mut write) = fixture.into_split();
            let mut read = BufReader::new(read);
            framing::line(&mut read).await.unwrap();
            framing::json(
                &mut write,
                &json!({"type":"hello","capabilities":["video.keyframe"]}),
            )
            .await
            .unwrap();
            for id in [1, 2] {
                framing::json(
                    &mut write,
                    &json!({"type":"window.created","window_id":id,"geometry_revision":1}),
                )
                .await
                .unwrap();
            }
            let data = STANDARD.encode(vec![0; 1024 * 1024]);
            for n in 0..12 {
                framing::json(&mut write,&json!({"type":"frame","window_id":1,"codec":"h264","data":data,"key_frame":n==0,"number":n})).await.unwrap();
            }
            framing::json(&mut write,&json!({"type":"frame","window_id":2,"codec":"h264","data":"YQ==","key_frame":true})).await.unwrap();
            framing::json(
                &mut write,
                &json!({"type":"clipboard.data","text":"control-live"}),
            )
            .await
            .unwrap();
            let mut refreshed = Some(refreshed);
            let mut received_inputs = Vec::new();
            while let Ok(value) = framing::line(&mut read).await {
                if value["type"] == "video.keyframe" && value["window_id"] == 1 {
                    if let Some(notice) = refreshed.take() {
                        let _ = notice.send(());
                    }
                    framing::json(&mut write,&json!({"type":"frame","window_id":1,"codec":"h264","data":"YQ==","key_frame":true,"recovery":true})).await.unwrap();
                } else {
                    received_inputs.push(value);
                    if received_inputs.len() == expected_inputs.len() {
                        assert_eq!(
                            received_inputs, expected_inputs,
                            "input/resize order changed"
                        );
                        framing::json(
                            &mut write,
                            &json!({"type":"clipboard.data","text":"ordered-input-seen"}),
                        )
                        .await
                        .unwrap();
                    }
                }
            }
        });
        let mut stalled = None;
        tokio::time::timeout(Duration::from_secs(8), async {
            let mut other = false;
            for _ in 0..2 {
                let (send, mut read) = client.accept_bi().await.unwrap();
                let header = Packet::read_header(&mut read).await.unwrap();
                assert_eq!(header.value()["op"], "media");
                assert_ne!(read.id(), controls.id(), "video entered the control stream");
                if header.value()["window_id"] == 1 {
                    // Consume one byte to prove a video packet is in flight,
                    // then put it back for the later recovery read. No complete
                    // frame can fit in the negotiated 32 KiB receive window.
                    let mut prefix = [0];
                    read.read_exact(&mut prefix).await.unwrap();
                    assert_eq!(prefix[0], 0); // bounded metadata's length prefix
                    let read = std::io::Cursor::new(prefix).chain(read);
                    stalled = Some((send, read));
                } else {
                    assert_eq!(
                        Packet::read(&mut read).await.unwrap().value()["window_id"],
                        2
                    );
                    other = true;
                }
            }
            assert!(other);
            for value in inputs {
                Packet::new(value, 0)
                    .unwrap()
                    .write(&mut requests)
                    .await
                    .unwrap();
            }
            let mut control_live = false;
            loop {
                let packet = Packet::read(&mut controls).await.unwrap();
                if packet.value()["text"] == "control-live" {
                    control_live = true;
                }
                if packet.value()["text"] == "ordered-input-seen" {
                    assert!(control_live);
                    break;
                }
            }
            refresh_seen.await.unwrap();
        })
        .await
        .expect(
            "ordered keys, pointer, resize and control replies must progress with video stalled",
        );
        let (_, mut stalled) = stalled.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let packet = Packet::read(&mut stalled).await.unwrap();
                if packet.value()["recovery"] == true {
                    assert_eq!(packet.value()["key_frame"], true);
                    break;
                }
            }
        })
        .await
        .expect("a static picture must recover through an explicit IDR request");
        publishing.abort();
        let _ = publishing.await;
        fixture.abort();
        let _ = fixture.await;
        tokio::time::timeout(Duration::from_secs(1), async {
            while quota.media.available_permits() != 64 * 1024 * 1024 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("cancelled media workers must release quota");
        client.close(0u32.into(), b"test complete");
    }

    #[tokio::test]
    async fn bulk_setup_deadline_covers_exhausted_stream_credit() {
        let (_root, service) = test_service();
        let (_remote_root, remote) = test_service();
        let peer = remote.local_peer();
        let mut config = remote.identity.server().unwrap();
        let mut transport = quinn::TransportConfig::default();
        transport.max_concurrent_bidi_streams(0u32.into());
        config.transport_config(Arc::new(transport));
        remote.endpoint.set_server_config(Some(config));
        service.persist_peer(peer.clone()).await.unwrap();
        let dialing = service
            .endpoint
            .connect_with(
                service.identity.client(&peer.certificate).unwrap(),
                remote.address(),
                "lan-remoteapp",
            )
            .unwrap();
        let accepting = async { remote.endpoint.accept().await.unwrap().await.unwrap() };
        let (client, server) = tokio::join!(dialing, accepting);
        let client = client.unwrap();
        // Authentication is already complete for this fixture: isolate the
        // subsequent bulk stream-credit wait from the handshake deadline.
        service.register(&peer.device_id, &client).unwrap();
        let request = json!({"op":"bulk-download","device_id":peer.device_id,"transfer_id":"copy"});
        let error = tokio::time::timeout(
            Duration::from_secs(2),
            service.open_bulk(&request, Instant::now() + Duration::from_millis(100)),
        )
        .await
        .expect("bulk setup must not wait forever")
        .unwrap_err();
        assert!(error.to_string().contains("open bulk stream timed out"));
        assert!(
            client.close_reason().is_none(),
            "a stalled operation must not close the shared peer connection"
        );
        client.close(0u32.into(), b"test complete");
        server.close(0u32.into(), b"test complete");
    }

    #[tokio::test]
    async fn lost_pair_ack_can_retry_same_identity_but_not_after_revoke() {
        let (root, service) = test_service();
        let (_other_root, other) = test_service();
        let invitation: Invitation = serde_json::from_slice(
            &URL_SAFE_NO_PAD
                .decode(service.invite().await.unwrap())
                .unwrap(),
        )
        .unwrap();
        let peer = other.local_peer();
        service
            .accept_pair(peer.clone(), &invitation.token)
            .await
            .unwrap();
        service
            .accept_pair(peer.clone(), &invitation.token)
            .await
            .unwrap();
        let persisted: Option<Pending> =
            identity::read(&root.path().join("n/invitation.json")).unwrap();
        assert_eq!(persisted.unwrap().claimed.unwrap().0, peer.device_id);
        let (_third_root, third) = test_service();
        assert!(service
            .accept_pair(third.local_peer(), &invitation.token)
            .await
            .is_err());
        service.revoke(&peer.device_id).await.unwrap();
        assert!(service.accept_pair(peer, &invitation.token).await.is_err());
    }
    #[tokio::test(start_paused = true)]
    async fn queued_dials_share_one_deadline_instead_of_serial_timeouts() {
        let (_root, service) = test_service();
        let (_remote_root, remote) = test_service();
        let peer = remote.local_peer();
        let gate = Arc::new(tokio::sync::Mutex::new(()));
        let held = gate.lock().await;
        {
            let mut state = service.state.lock().unwrap();
            state.peers.insert(peer.device_id.clone(), peer.clone());
            state.dialers.insert(peer.device_id.clone(), gate.clone());
        }
        let mut tasks = JoinSet::new();
        for _ in 0..20 {
            let service = service.clone();
            let id = peer.device_id.clone();
            tasks.spawn(async move { service.connection(&id).await });
        }
        tokio::task::yield_now().await;
        tokio::time::advance(TIMEOUT + Duration::from_millis(1)).await;
        while let Some(result) = tasks.join_next().await {
            let error = result.unwrap().unwrap_err();
            assert!(error.to_string().contains("wait for peer dial timed out"));
        }
        drop(held);
        assert!(
            gate.try_lock().is_ok(),
            "expired waiters must release the gate"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn saturated_remote_admission_cannot_starve_local_management() {
        let (root, service) = test_service();
        let _untrusted = service
            .handshake_slots
            .clone()
            .acquire_many_owned(16)
            .await
            .unwrap();
        let _trusted = service.slots.clone().acquire_many_owned(64).await.unwrap();
        let running = service.clone();
        let task = tokio::spawn(async move { running.run().await });
        let socket = root.path().join("n/control.sock");
        tokio::time::timeout(Duration::from_secs(2), async {
            while !socket.exists() {
                tokio::task::yield_now().await;
            }
            let stream = UnixStream::connect(&socket).await.unwrap();
            let (read, mut write) = stream.into_split();
            framing::json(&mut write, &json!({"op":"status"}))
                .await
                .unwrap();
            let response = framing::line(&mut BufReader::new(read)).await.unwrap();
            assert_eq!(response["device_id"], service.id());
        })
        .await
        .expect("local status must remain usable under remote saturation");
        task.abort();
        service.endpoint.close(0u32.into(), b"test complete");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn closed_local_callers_cancel_queued_dials_without_waiting_for_timeout() {
        let (_root, service) = test_service();
        let (_remote_root, remote) = test_service();
        let peer = remote.local_peer();
        let gate = Arc::new(tokio::sync::Mutex::new(()));
        let _held = gate.lock().await;
        {
            let mut state = service.state.lock().unwrap();
            state.peers.insert(peer.device_id.clone(), peer.clone());
            state.dialers.insert(peer.device_id.clone(), gate.clone());
        }
        let mut tasks = JoinSet::new();
        for _ in 0..20 {
            let (socket, mut caller) = UnixStream::pair().unwrap();
            let service = service.clone();
            let id = peer.device_id.clone();
            tasks.spawn(async move { service.receive(&id, socket).await });
            framing::json(&mut caller, &json!({"version":1,"type":"hello"}))
                .await
                .unwrap();
            drop(caller);
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(result) = tasks.join_next().await {
                assert!(result.unwrap().is_err());
            }
        })
        .await
        .expect("closed clients must not remain queued behind the dial gate");
        assert!(service.state.lock().unwrap().media.is_empty());
    }

    #[tokio::test]
    async fn stalled_auth_stream_is_closed_and_the_next_dial_recovers() {
        let (_root, service) = test_service();
        let (_remote_root, remote) = test_service();
        let peer = remote.local_peer();
        let mut config = remote.identity.server().unwrap();
        let mut transport = quinn::TransportConfig::default();
        transport.max_concurrent_bidi_streams(0u32.into());
        config.transport_config(Arc::new(transport));
        remote.endpoint.set_server_config(Some(config));
        service.persist_peer(peer.clone()).await.unwrap();
        let endpoint = remote.endpoint.clone();
        let stalled = tokio::spawn(async move {
            let connection = endpoint.accept().await.unwrap().await.unwrap();
            connection.closed().await
        });
        let result = service
            .dial(
                &peer,
                remote.address(),
                None,
                Instant::now() + Duration::from_secs(1),
            )
            .await;
        assert!(
            matches!(result, Err(e) if e.to_string().contains("open authentication stream timed out"))
        );
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), stalled)
                .await
                .unwrap()
                .unwrap(),
            quinn::ConnectionError::ApplicationClosed(_)
        ));
        assert!(!service.status()["peers"][0]["connected"].as_bool().unwrap());
        assert!(service.status()["peers"][0]["rtt_ms"].is_null());

        remote
            .endpoint
            .set_server_config(Some(remote.identity.server().unwrap()));
        remote.persist_peer(service.local_peer()).await.unwrap();
        let accepting = remote.clone();
        let server = tokio::spawn(async move {
            let connection = accepting.endpoint.accept().await.unwrap().await.unwrap();
            accepting.accept(connection, None).await;
        });
        let recovered =
            tokio::time::timeout(Duration::from_secs(3), service.connection(&peer.device_id))
                .await
                .unwrap()
                .unwrap();
        assert!(recovered.close_reason().is_none());
        assert!(service.status()["peers"][0]["connected"].as_bool().unwrap());
        let connections_before = service.state.lock().unwrap().connections[&peer.device_id].len();
        for _ in 0..3 {
            let status = service.status();
            let rtt = status["peers"][0]["rtt_ms"].as_f64().unwrap();
            assert!(rtt.is_finite() && (0.0..1000.0).contains(&rtt));
        }
        assert_eq!(
            service.state.lock().unwrap().connections[&peer.device_id].len(),
            connections_before,
            "reading latency must not establish additional connections"
        );
        recovered.close(0u32.into(), b"test complete");
        assert!(
            service.status()["peers"][0]["rtt_ms"].is_null(),
            "closed connections have no live latency sample"
        );
        tokio::time::timeout(Duration::from_secs(2), server)
            .await
            .unwrap()
            .unwrap();
    }

    #[test]
    fn retired_windows_do_not_consume_live_window_quota() {
        let mut merge = Merge::default();
        for id in 1..=512 {
            merge.barrier += 1;
            merge
                .observe(&json!({"type":"window.created","window_id":id,"geometry_revision":1}))
                .unwrap();
            merge.barrier += 1;
            merge
                .observe(&json!({"type":"window.destroyed","window_id":id}))
                .unwrap();
            assert!(merge.windows.is_empty());
        }
    }
    #[test]
    fn late_frames_cannot_revive_windows_or_cross_geometry_changes() {
        let mut merge = Merge {
            barrier: 1,
            ..Default::default()
        };
        merge.observe(&json!({"type":"session.snapshot","windows":[{"type":"window.created","window_id":7,"geometry_revision":4}]})).unwrap();
        let frame = |barrier, revision| {
            Packet::new(json!({"type":"frame","window_id":7,"geometry_revision":revision,"codec":"h264","data":"YQ=="}),barrier).unwrap()
        };
        assert!(merge.current(&frame(1, 4)));
        merge.barrier = 2;
        merge
            .observe(&json!({"type":"window.metadata","window_id":7,"geometry_revision":5}))
            .unwrap();
        assert!(!merge.current(&frame(1, 4)));
        assert!(merge.current(&frame(2, 5)));
        merge.barrier = 3;
        merge
            .observe(&json!({"type":"window.destroyed","window_id":7}))
            .unwrap();
        assert!(!merge.current(&frame(2, 5)));
        merge.barrier = 4;
        merge
            .observe(&json!({"type":"window.created","window_id":7,"geometry_revision":5}))
            .unwrap();
        assert!(!merge.current(&frame(2, 5)));
        assert!(merge.current(&frame(4, 5)));
    }
    #[test]
    fn replacement_media_stream_rejects_late_frames_from_older_streams() {
        let mut merge = Merge {
            barrier: 1,
            ..Default::default()
        };
        merge
            .observe(&json!({"type":"window.created","window_id":7,"geometry_revision":1}))
            .unwrap();
        let frame = |stream, key| {
            let mut packet = Packet::new(
                json!({"type":"frame","window_id":7,"geometry_revision":1,
                "codec":"h264","data":"YQ==","key_frame":key}),
                1,
            )
            .unwrap();
            packet.media_stream = Some(stream);
            packet
        };
        assert!(merge.current(&frame(1, true)));
        assert!(merge.current(&frame(1, false)));
        assert!(merge.current(&frame(5, true)));
        assert!(
            !merge.current(&frame(1, false)),
            "old P frames corrupt the new GOP"
        );
        assert!(
            !merge.current(&frame(1, true)),
            "old keyframes cannot roll back recovery"
        );
        assert!(merge.current(&frame(5, false)));
        let mut obsolete_geometry = frame(9, true);
        obsolete_geometry.value_mut()["geometry_revision"] = json!(0);
        assert!(!merge.current(&obsolete_geometry));
        assert!(
            merge.current(&frame(5, false)),
            "invalid frames cannot advance the stream generation"
        );
        merge
            .observe(&json!({"type":"window.created","window_id":8,"geometry_revision":1}))
            .unwrap();
        let mut other = frame(1, true);
        other.value_mut()["window_id"] = json!(8);
        assert!(
            merge.current(&other),
            "stream generations are scoped to a window"
        );
        merge.barrier = 2;
        merge
            .observe(&json!({"type":"window.destroyed","window_id":7}))
            .unwrap();
        assert!(
            !merge.media_streams.contains_key(&7),
            "retired windows must release tracking state"
        );
        merge.observe(&json!({"type":"session.exited"})).unwrap();
        assert!(merge.media_streams.is_empty());
    }

    #[tokio::test]
    async fn bulk_guard_observes_stop_sharing_without_waiting_for_transfer_eof() {
        let mut replies =
            BufReader::new(&b"{\"sharing_enabled\":true}\n{\"sharing_enabled\":false}\n"[..]);
        let mut requests = Vec::new();
        let start = Instant::now();
        let error = tokio::time::timeout(
            Duration::from_secs(2),
            watch_sharing(&mut replies, &mut requests),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert!(error.to_string().contains("sharing disabled"));
        assert!(start.elapsed() < Duration::from_secs(2));
        assert_eq!(requests.iter().filter(|&&b| b == b'\n').count(), 2);
    }
    #[tokio::test]
    async fn bulk_reuses_only_the_declared_part_of_each_chunk() {
        let mut input = Vec::new();
        input.extend(65536u32.to_be_bytes());
        input.extend([7u8; 65536]);
        input.extend([0, 0, 0, 1, 42, 0, 0, 0, 0]);
        let mut output = Vec::new();
        receive_bulk(&mut input.as_slice(), &mut output, true)
            .await
            .unwrap();
        assert_eq!(output, input);
        output.clear();
        receive_bulk(&mut input.as_slice(), &mut output, false)
            .await
            .unwrap();
        assert_eq!(output.len(), 65537);
        assert_eq!(output[65536], 42);
        assert!(
            receive_bulk(&mut 65537u32.to_be_bytes().as_slice(), &mut output, false)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn truncated_bulk_has_no_success_terminator() {
        let mut bytes: &[u8] = &[0, 0, 0, 3, b'a', b'b', b'c'];
        let mut output = Vec::new();
        assert!(receive_bulk(&mut bytes, &mut output, false).await.is_err());
        let mut complete: &[u8] = &[0, 0, 0, 3, b'a', b'b', b'c', 0, 0, 0, 0];
        output.clear();
        receive_bulk(&mut complete, &mut output, false)
            .await
            .unwrap();
        assert_eq!(output, b"abc");
    }
}
