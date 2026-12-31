//! Unauthenticated LAN hints only. The wire format is deliberately independent
//! of Invitation, Peer and the local management/status schemas.
use crate::{identity, lan};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, SockRef, Socket, Type};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io,
    net::{Ipv4Addr, SocketAddr},
    sync::Mutex,
    time::Duration,
};
use tokio::{net::UdpSocket, sync::watch, time::Instant};

pub const MAGIC: &str = "paneferry.discover.v1";
pub const PORT: u16 = 42425;
pub const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 70, 70);
pub const MAX_PACKET: usize = 512;
const FINGERPRINT_LEN: usize = 16;
const MAX_ENTRIES: usize = 64;
const TTL: Duration = Duration::from_secs(20);
const PROBE_INTERVAL: Duration = Duration::from_millis(350);

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct DiscoveredPeer {
    pub device_id: String,
    pub name: String,
    pub address: SocketAddr,
    pub fingerprint: String,
    /// A match with a local pin is a display hint, never authentication.
    pub paired: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Message {
    Probe {
        magic: String,
    },
    Announce {
        magic: String,
        device_id: String,
        name: String,
        port: u16,
        fingerprint: String,
    },
}

impl Message {
    fn valid(&self) -> bool {
        match self {
            Self::Probe { magic } => magic == MAGIC,
            Self::Announce {
                magic,
                device_id,
                name,
                port,
                fingerprint,
            } => {
                magic == MAGIC
                    && uuid::Uuid::parse_str(device_id).is_ok_and(|id| id.to_string() == *device_id)
                    && !name.trim().is_empty()
                    && name.chars().count() <= 64
                    && !name.chars().any(char::is_control)
                    && *port != 0
                    && fingerprint.len() == FINGERPRINT_LEN
                    && fingerprint.bytes().all(|b| b.is_ascii_hexdigit())
            }
        }
    }

    fn encode(&self) -> Result<Vec<u8>> {
        ensure!(self.valid(), "invalid discovery message");
        let bytes = serde_json::to_vec(self)?;
        ensure!(bytes.len() <= MAX_PACKET, "oversized discovery message");
        Ok(bytes)
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > MAX_PACKET {
            return None;
        }
        let message: Self = serde_json::from_slice(bytes).ok()?;
        message.valid().then_some(message)
    }
}

pub(crate) fn short_fingerprint(certificate: &str) -> Result<String> {
    let mut fingerprint = identity::fingerprint(certificate)?;
    fingerprint.truncate(FINGERPRINT_LEN);
    Ok(fingerprint)
}

#[derive(Default)]
pub(crate) struct Cache {
    entries: Mutex<VecDeque<(Instant, DiscoveredPeer)>>,
    changed: watch::Sender<()>,
}

impl Cache {
    pub(crate) fn subscribe(&self) -> watch::Receiver<()> {
        self.changed.subscribe()
    }

    // Only a valid probe warrants a reply. An announce can add a hint, never
    // change a paired address. Keep distinct NICs even for the same device.
    pub(crate) fn receive(&self, local: &str, source: SocketAddr, bytes: &[u8]) -> bool {
        if !source.is_ipv4() || !lan::unicast(source.ip()) || source.port() == 0 {
            return false;
        }
        match Message::decode(bytes) {
            Some(Message::Probe { .. }) => return true,
            Some(Message::Announce {
                device_id,
                name,
                port,
                fingerprint,
                ..
            }) if device_id != local => {
                let address = SocketAddr::new(source.ip(), port);
                let fingerprint = fingerprint.to_ascii_lowercase();
                let mut entries = self.entries.lock().unwrap();
                entries.retain(|(_, e)| {
                    e.device_id != device_id || e.address != address || e.fingerprint != fingerprint
                });
                entries.push_front((
                    Instant::now(),
                    DiscoveredPeer {
                        device_id,
                        name,
                        address,
                        fingerprint,
                        paired: false,
                    },
                ));
                entries.truncate(MAX_ENTRIES);
                drop(entries);
                let _ = self.changed.send(());
            }
            _ => {}
        }
        false
    }

    fn recent(&self) -> Vec<DiscoveredPeer> {
        let mut entries = self.entries.lock().unwrap();
        entries.retain(|(seen, _)| seen.elapsed() < TTL);
        entries.iter().map(|(_, e)| e.clone()).collect()
    }

    pub(crate) fn devices(&self, peers: &HashMap<String, identity::Peer>) -> Vec<DiscoveredPeer> {
        self.devices_with_links(peers, &lan::local_links())
    }

    fn devices_with_links(
        &self,
        peers: &HashMap<String, identity::Peer>,
        links: &[lan::LocalLink],
    ) -> Vec<DiscoveredPeer> {
        let mut devices = self.recent();
        for entry in &mut devices {
            entry.paired = peers
                .get(&entry.device_id)
                .and_then(|peer| short_fingerprint(&peer.certificate).ok())
                .is_some_and(|fp| fp == entry.fingerprint);
        }
        // Stable sorts keep the newest hint first within each tier.
        devices.sort_by_key(|entry| {
            (
                !entry.paired,
                lan::address_tier_with_links(entry.address.ip(), links),
            )
        });
        let mut seen = HashSet::new();
        devices.retain(|entry| seen.insert(entry.device_id.clone()));
        devices
    }

    pub(crate) fn addresses(&self, peer: &identity::Peer) -> Result<Vec<SocketAddr>> {
        self.addresses_with_links(peer, &lan::local_links())
    }

    pub(crate) fn addresses_with_links(
        &self,
        peer: &identity::Peer,
        links: &[lan::LocalLink],
    ) -> Result<Vec<SocketAddr>> {
        let fingerprint = short_fingerprint(&peer.certificate)?;
        let mut addresses: Vec<_> = self
            .recent()
            .into_iter()
            .filter(|entry| entry.device_id == peer.device_id && entry.fingerprint == fingerprint)
            .map(|entry| entry.address)
            .collect();
        addresses.sort_by_key(|address| lan::address_tier_with_links(address.ip(), links));
        Ok(addresses)
    }
}

fn socket(port: u16) -> io::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    if port != 0 {
        socket.set_reuse_address(true)?;
        #[cfg(unix)]
        socket.set_reuse_port(true)?;
    }
    socket.set_nonblocking(true)?;
    socket.set_broadcast(true)?;
    socket.set_multicast_ttl_v4(1)?;
    socket.set_ttl_v4(1)?;
    socket.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)).into())?;
    UdpSocket::from_std(socket.into())
}

async fn broadcast(socket: &UdpSocket, links: &[if_addrs::Ifv4Addr], bytes: &[u8]) {
    let mut destinations = HashSet::from([Ipv4Addr::BROADCAST]);
    destinations.extend(links.iter().filter_map(|link| link.broadcast));
    for ip in destinations {
        let _ = socket.send_to(bytes, (ip, PORT)).await;
    }
    // The system's default multicast route may point to a VPN or bridge.
    let options = SockRef::from(socket);
    if links.is_empty() {
        let _ = options.set_multicast_if_v4(&Ipv4Addr::UNSPECIFIED);
        let _ = socket.send_to(bytes, (GROUP, PORT)).await;
    } else {
        for link in links {
            let _ = options.set_multicast_if_v4(&link.ip);
            let _ = socket.send_to(bytes, (GROUP, PORT)).await;
        }
    }
}

// The extra byte distinguishes a truncated, oversized datagram from one whose
// first 512 bytes are valid JSON. Winsock reports WSAEMSGSIZE instead.
async fn receive(socket: &UdpSocket, cache: &Cache, local: &str) -> io::Result<Option<SocketAddr>> {
    let mut buf = [0; MAX_PACKET + 1];
    match socket.recv_from(&mut buf).await {
        Ok((size, source)) => Ok(cache.receive(local, source, &buf[..size]).then_some(source)),
        #[cfg(windows)]
        Err(error) if error.raw_os_error() == Some(10040) => Ok(None),
        Err(error) => Err(error),
    }
}

// Replies are rate-limited per source address and port for a second. Give
// each burst a fresh port and keep earlier sockets open for late replies.
async fn probe_bursts<F>(exchange: impl Fn(UdpSocket) -> F) -> Result<()>
where
    F: std::future::Future<Output = Result<()>>,
{
    let burst = async |delay: Duration| {
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        exchange(socket(0)?).await
    };
    tokio::select! {
        result = burst(Duration::ZERO) => result,
        result = burst(PROBE_INTERVAL) => result,
        result = burst(PROBE_INTERVAL * 2) => result,
    }
}

async fn collect_replies(socket: UdpSocket, cache: &Cache, local: &str) -> Result<()> {
    loop {
        receive(&socket, cache, local).await?;
    }
}

/// Cancellation drops all temporary sockets, including on a short scan.
pub(crate) async fn probe(cache: &Cache, local: &str, wait: Duration) -> Result<()> {
    let probe = Message::Probe {
        magic: MAGIC.into(),
    }
    .encode()?;
    let scan = async {
        let links = tokio::task::spawn_blocking(lan::interfaces).await?;
        probe_bursts(async |socket| {
            broadcast(&socket, &links, &probe).await;
            collect_replies(socket, cache, local).await
        })
        .await
    };
    tokio::time::timeout(wait, scan).await.unwrap_or(Ok(()))
}

struct Replies {
    since: Instant,
    sources: HashSet<SocketAddr>,
}

impl Replies {
    fn allow(&mut self, source: SocketAddr) -> bool {
        if self.since.elapsed() >= Duration::from_secs(1) {
            self.since = Instant::now();
            self.sources.clear();
        }
        self.sources.len() < 16 && self.sources.insert(source)
    }
}

pub(crate) async fn listen(
    cache: &Cache,
    id: &str,
    name: &str,
    port: u16,
    fingerprint: String,
) -> Result<()> {
    let announcement = Message::Announce {
        magic: MAGIC.into(),
        device_id: id.into(),
        name: name.chars().take(64).collect(),
        port,
        fingerprint,
    }
    .encode()?;
    let socket = socket(PORT)?;
    let mut replies = Replies {
        since: Instant::now(),
        sources: HashSet::new(),
    };
    let mut joined = HashSet::new();
    let mut interval = tokio::time::interval(Duration::from_secs(5));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = interval.tick() => {
                let links = tokio::task::spawn_blocking(lan::interfaces).await?;
                let mut ips: HashSet<_> = links.iter().map(|link| link.ip).collect();
                if ips.is_empty() {
                    ips.insert(Ipv4Addr::UNSPECIFIED);
                }
                joined.retain(|&ip| {
                    if ips.contains(&ip) { return true; }
                    let _ = socket.leave_multicast_v4(GROUP, ip);
                    false
                });
                for ip in ips {
                    if !joined.contains(&ip) && socket.join_multicast_v4(GROUP, ip).is_ok() {
                        joined.insert(ip);
                    }
                }
                broadcast(&socket, &links, &announcement).await;
            }
            received = receive(&socket, cache, id) => {
                if let Some(source) = received? {
                    if replies.allow(source) {
                        let _ = socket.send_to(&announcement, source).await;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::{json, Value};

    const REMOTE: &str = "ac9c9def-e26d-4ecc-88c8-b5c88a84b801";

    fn announce() -> Message {
        Message::Announce {
            magic: MAGIC.into(),
            device_id: REMOTE.into(),
            name: "窗渡".into(),
            port: 42424,
            fingerprint: "0123456789abcdef".into(),
        }
    }

    pub(crate) fn test_peer() -> identity::Peer {
        identity::Peer {
            device_id: REMOTE.into(),
            name: "desktop".into(),
            address: "192.168.8.66:42424".into(),
            certificate: "AQID".into(),
        }
    }

    pub(crate) fn announce_at(cache: &Cache, peer: &identity::Peer, addr: SocketAddr) {
        let bytes = Message::Announce {
            magic: MAGIC.into(),
            device_id: peer.device_id.clone(),
            name: peer.name.clone(),
            port: addr.port(),
            fingerprint: short_fingerprint(&peer.certificate).unwrap(),
        }
        .encode()
        .unwrap();
        cache.receive("local", addr, &bytes);
    }

    #[tokio::test(start_paused = true)]
    async fn later_tunnel_reply_does_not_hide_a_direct_link() -> Result<()> {
        let cache = Cache::default();
        let links = lan::tests::test_links();
        let peer = test_peer();
        let peers = HashMap::from([(peer.device_id.clone(), peer.clone())]);
        let [older, direct, routed, vpn, local] = [
            "192.168.1.10",
            "192.168.1.254",
            "10.10.10.1",
            "192.168.8.66",
            "127.0.0.1",
        ]
        .map(|ip| SocketAddr::from((ip.parse::<Ipv4Addr>().unwrap(), 42424)));
        for addr in [older, direct, routed, vpn, local] {
            announce_at(&cache, &peer, addr);
            tokio::time::advance(Duration::from_millis(20)).await;
        }
        assert_eq!(
            cache.addresses_with_links(&peer, &links)?,
            [direct, older, routed, vpn, local]
        );
        for pins in [&HashMap::new(), &peers] {
            let devices = cache.devices_with_links(pins, &links);
            assert_eq!(devices.len(), 1);
            assert_eq!(devices[0].address, direct);
            assert_eq!(devices[0].paired, !pins.is_empty());
        }
        Ok(())
    }

    #[test]
    fn matching_pin_outranks_an_untrusted_direct_link() {
        let cache = Cache::default();
        let peer = test_peer();
        let vpn = peer.address.parse().unwrap();
        announce_at(&cache, &peer, vpn);
        cache.receive(
            "local",
            "192.168.1.254:42425".parse().unwrap(),
            &announce().encode().unwrap(),
        );
        let peers = HashMap::from([(peer.device_id.clone(), peer)]);
        let devices = cache.devices_with_links(&peers, &lan::tests::test_links());
        assert_eq!(devices.len(), 1);
        assert!(devices[0].paired);
        assert_eq!(devices[0].address, vpn);
    }

    #[test]
    fn strict_public_wire_schema_and_limits() {
        let probe = Message::Probe {
            magic: MAGIC.into(),
        }
        .encode()
        .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&probe).unwrap(),
            json!({"magic":MAGIC,"kind":"probe"})
        );
        assert!(matches!(
            Message::decode(&probe),
            Some(Message::Probe { .. })
        ));
        let bytes = announce().encode().unwrap();
        let valid = serde_json::from_slice::<Value>(&bytes).unwrap();
        assert_eq!(
            valid,
            json!({"magic":MAGIC,"kind":"announce","device_id":REMOTE,
            "name":"窗渡","port":42424,"fingerprint":"0123456789abcdef"})
        );
        assert!(matches!(
            Message::decode(&bytes),
            Some(Message::Announce { .. })
        ));
        for (field, bad) in [
            ("magic", json!("other")),
            ("kind", json!("probe")),
            ("kind", json!("other")),
            ("device_id", json!("invalid")),
            ("device_id", json!(REMOTE.to_uppercase())),
            ("name", json!(" ")),
            ("name", json!("line\nbreak")),
            ("name", json!("窗".repeat(65))),
            ("port", json!(0)),
            ("port", json!(65536)),
            ("port", json!("42424")),
            ("fingerprint", json!("0123")),
            ("fingerprint", json!("g123456789abcdef")),
            ("ip", json!("192.0.2.1")),
            ("address", json!("192.0.2.10:99")),
            ("token", json!("forbidden")),
            ("apps", json!([])),
        ] {
            let mut invalid = valid.clone();
            invalid[field] = bad;
            assert!(
                Message::decode(&serde_json::to_vec(&invalid).unwrap()).is_none(),
                "{field}"
            );
        }
        assert!(
            Message::decode(br#"{"magic":"paneferry.discover.v1","kind":"probe","port":1}"#)
                .is_none()
        );
        assert!(Message::decode(b"{}").is_none());
        assert!(Message::decode(&[0xff]).is_none());
        let mut padded = bytes;
        padded.resize(MAX_PACKET, b' ');
        assert!(Message::decode(&padded).is_some());
        padded.push(b' ');
        assert!(Message::decode(&padded).is_none());
    }

    #[tokio::test]
    async fn udp_uses_source_ip_and_advertised_port_and_rejects_truncated_packets() -> Result<()> {
        let server = UdpSocket::bind("127.0.0.1:0").await?;
        let client = UdpSocket::bind("127.0.0.1:0").await?;
        let cache = Cache::default();
        let probe = Message::Probe {
            magic: MAGIC.into(),
        }
        .encode()?;
        let announcement = announce().encode()?;
        tokio::time::timeout(Duration::from_secs(2), async {
            client.send_to(&probe, server.local_addr()?).await?;
            let target = receive(&server, &cache, REMOTE).await?.unwrap();
            assert_eq!(target, client.local_addr()?);
            let mut oversized = announcement.clone();
            oversized.resize(MAX_PACKET * 2, b' ');
            server.send_to(&oversized, target).await?;
            assert!(receive(&client, &cache, "local").await?.is_none());
            assert!(cache.recent().is_empty());
            server.send_to(&announcement, target).await?;
            assert!(receive(&client, &cache, "local").await?.is_none());
            assert_eq!(cache.recent()[0].address, "127.0.0.1:42424".parse()?);
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn probe_bursts_are_staggered_bounded_and_use_distinct_ports() {
        let cache = Cache::default();
        for (wait, expected) in [(600, vec![0, 350]), (1500, vec![0, 350, 700])] {
            let start = Instant::now();
            let sent = std::cell::RefCell::new(Vec::new());
            let scan = probe_bursts(|socket| {
                let port = socket.local_addr().unwrap().port();
                sent.borrow_mut().push((start.elapsed().as_millis(), port));
                collect_replies(socket, &cache, "local")
            });
            assert!(tokio::time::timeout(Duration::from_millis(wait), scan)
                .await
                .is_err());
            let sent = sent.into_inner();
            assert_eq!(sent.iter().map(|&(ms, _)| ms).collect::<Vec<_>>(), expected);
            let ports: HashSet<_> = sent.iter().map(|&(_, port)| port).collect();
            assert_eq!(ports.len(), sent.len());
        }
    }

    #[tokio::test]
    async fn earlier_probe_still_receives_replies_after_retry() -> Result<()> {
        let cache = Cache::default();
        let first = std::cell::OnceCell::new();
        let reply = announce().encode()?;
        let scan = probe_bursts(async |socket: UdpSocket| {
            let port = socket.local_addr()?.port();
            let target = *first.get_or_init(|| port);
            if port != target {
                socket
                    .send_to(&reply, (Ipv4Addr::LOCALHOST, target))
                    .await?;
            }
            collect_replies(socket, &cache, "local").await
        });
        assert!(tokio::time::timeout(Duration::from_millis(1500), scan)
            .await
            .is_err());
        assert_eq!(cache.recent()[0].device_id, REMOTE);
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn cache_ignores_self_deduplicates_bounds_and_expires() {
        let cache = Cache::default();
        let source = "192.0.2.7:55555".parse().unwrap();
        let bytes = announce().encode().unwrap();
        cache.receive(REMOTE, source, &bytes);
        cache.receive("local", "0.0.0.0:42425".parse().unwrap(), &bytes);
        assert!(cache.recent().is_empty());
        for _ in 0..2 {
            cache.receive("local", source, &bytes);
        }
        assert_eq!(cache.recent().len(), 1);
        cache.receive("local", "192.0.2.8:1234".parse().unwrap(), &bytes);
        assert_eq!(cache.recent().len(), 2);
        assert_eq!(cache.devices(&HashMap::new()).len(), 1);
        let mut wire = serde_json::to_value(announce()).unwrap();
        for _ in 0..MAX_ENTRIES {
            wire["device_id"] = json!(uuid::Uuid::new_v4().to_string());
            cache.receive("local", source, &serde_json::to_vec(&wire).unwrap());
        }
        assert_eq!(cache.recent().len(), MAX_ENTRIES);
        assert!(cache.recent().iter().all(|entry| entry.device_id != REMOTE));
        tokio::time::advance(TTL).await;
        assert!(cache.recent().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn probes_are_rate_limited_per_source_and_globally() {
        let mut replies = Replies {
            since: Instant::now(),
            sources: HashSet::new(),
        };
        for port in 1..=16 {
            let source = (Ipv4Addr::LOCALHOST, port).into();
            assert!(replies.allow(source));
            assert!(!replies.allow(source));
        }
        assert!(!replies.allow((Ipv4Addr::LOCALHOST, 17).into()));
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(replies.allow((Ipv4Addr::LOCALHOST, 1).into()));
    }
}
