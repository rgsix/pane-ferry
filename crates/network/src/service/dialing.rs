//! Race only authenticated QUIC connections. Discovery can nominate an
//! address, but cannot provide any identity, credential or persistent state.
use super::*;
use lan::AddressTier::DirectPhysicalLan;
use std::{collections::HashSet, future::Future, net::IpAddr};

const MAX_CANDIDATES: usize = 8;
const STAGGER: Duration = Duration::from_millis(150);
const PROBE_WAIT: Duration = Duration::from_millis(600);

fn literal(input: &str) -> Option<SocketAddr> {
    input.parse().ok().or_else(|| {
        input
            .parse::<IpAddr>()
            .ok()
            .map(|ip| (ip, lan::DEFAULT_PORT).into())
    })
}

fn candidates(
    primary: Option<SocketAddr>,
    discovered: Vec<SocketAddr>,
    extras: &[String],
    invitation: Option<SocketAddr>,
) -> Vec<SocketAddr> {
    let mut addresses = Vec::new();
    let options = primary
        .into_iter()
        .chain(discovered)
        .chain(extras.iter().filter_map(|s| literal(s)));
    for addr in options {
        if addr.port() != 0 && lan::unicast(addr.ip()) && !addresses.contains(&addr) {
            addresses.push(addr);
            if addresses.len() == MAX_CANDIDATES {
                return addresses;
            }
        }
    }
    if let Some(addr) = invitation {
        if addr.port() != 0
            && lan::unicast(addr.ip())
            && !addresses.contains(&addr)
            && (!addr.ip().to_canonical().is_loopback() || addresses.is_empty())
        {
            addresses.push(addr);
        }
    }
    addresses
}

struct DialPlan<'a> {
    peer: &'a Peer,
    primary: Option<SocketAddr>,
    extras: &'a [String],
    invitation: Option<SocketAddr>,
    // Only reconnects to a non-LAN address give direct links a head start.
    prefer_lan: Option<Vec<lan::LocalLink>>,
}

impl DialPlan<'_> {
    async fn race<T, F>(
        self,
        cache: &discovery::Cache,
        deadline: Instant,
        probe: impl Future<Output = ()>,
        dial: impl Fn(SocketAddr) -> F,
    ) -> Result<T>
    where
        T: Send + 'static,
        F: Future<Output = Result<T>> + Send + 'static,
    {
        let mut attempts = JoinSet::new();
        let mut attempted = HashSet::new();
        let mut start = |attempts: &mut JoinSet<_>, addr, delay: bool| {
            if attempted.len() == MAX_CANDIDATES || !attempted.insert(addr) {
                return;
            }
            let attempt = dial(addr);
            attempts.spawn(async move {
                if delay {
                    tokio::time::sleep(STAGGER).await;
                }
                attempt.await
            });
        };
        if let Some(addr) = self.primary {
            // Reserve a slot even when discovery fills the budget before t+150ms.
            start(&mut attempts, addr, self.prefer_lan.is_some());
        }
        let lookup = async {
            if self.primary.is_some() && self.prefer_lan.is_none() {
                tokio::time::sleep(STAGGER).await;
            }
            probe.await;
        };
        tokio::pin!(lookup);
        // Probe collects for longer than STAGGER. Subscribe before reading
        // the cache so both existing and newly announced LAN hints can win.
        let mut changes = cache.subscribe();
        changes.mark_changed();
        let mut searching = true;
        let mut error = None;
        while searching || !attempts.is_empty() {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => bail!("peer dial timed out"),
                result = attempts.join_next(), if !attempts.is_empty() => {
                    match result.context("missing dial")?? {
                        // Dropping JoinSet aborts all other attempts.
                        Ok(pending) => return Ok(pending),
                        Err(err) => error = Some(err),
                    }
                }
                _ = changes.changed(), if searching && self.prefer_lan.is_some() => {
                    let links = self.prefer_lan.as_deref().unwrap();
                    for addr in cache.addresses_with_links(self.peer, links)? {
                        if lan::address_tier_with_links(addr.ip(), links) != DirectPhysicalLan {
                            break;
                        }
                        start(&mut attempts, addr, false);
                    }
                }
                _ = &mut lookup, if searching => {
                    searching = false;
                    let addresses = candidates(self.primary, cache.addresses(self.peer)?, self.extras, self.invitation);
                    for (i, addr) in addresses.into_iter().enumerate() {
                        start(&mut attempts, addr, self.primary.is_none() && i > 0);
                    }
                }
            }
        }
        Err(error.unwrap_or_else(|| anyhow::anyhow!("no usable peer address")))
    }
}

impl Service {
    pub async fn pair(self: &Arc<Self>, invitation: &str, address: &str) -> Result<Peer> {
        self.pair_candidates(invitation, Some(address), &[]).await
    }

    pub async fn pair_candidates(
        self: &Arc<Self>,
        invitation: &str,
        address: Option<&str>,
        extra_addresses: &[String],
    ) -> Result<Peer> {
        let deadline = Instant::now() + TIMEOUT;
        ensure!(
            extra_addresses.len() <= MAX_CANDIDATES,
            "too many addresses"
        );
        ensure!(invitation.len() < 16384, "invalid invitation");
        let invite: Invitation = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(invitation)?)
            .ok()
            .context("invalid invitation")?;
        ensure!(
            invite.version == 2 && invite.expires >= now() && invite.expires <= now() + 600,
            "invitation expired"
        );
        let mut peer = invite.peer;
        peer.validate()?;
        self.check_pairing_pin(&peer)?;
        let primary = match address.filter(|value| !value.is_empty()) {
            Some(value) => {
                let addr = match literal(value) {
                    Some(addr) => addr,
                    None => lan::resolve_ipv4(value).await?,
                };
                ensure!(
                    addr.port() != 0 && lan::unicast(addr.ip()),
                    "invalid_address"
                );
                Some(addr)
            }
            None => None,
        };
        let pending = self
            .dial_candidates(
                &peer,
                Some(&invite.token),
                primary,
                extra_addresses,
                deadline,
            )
            .await?;
        peer.address = pending.connection.remote_address().to_string();
        self.persist_peer(peer.clone()).await?;
        self.activate(&peer.device_id, pending)?;
        Ok(peer)
    }

    fn check_pairing_pin(&self, peer: &Peer) -> Result<()> {
        ensure!(peer.device_id != self.id(), "cannot pair with self");
        let state = self.state.lock().unwrap();
        if let Some(old) = state.peers.get(&peer.device_id) {
            ensure!(
                old.certificate == peer.certificate,
                "device identity changed"
            );
        } else {
            ensure!(state.peers.len() < PEER_LIMIT, "too many peers");
        }
        Ok(())
    }

    pub(super) async fn dial_candidates(
        self: &Arc<Self>,
        peer: &Peer,
        token: Option<&str>,
        primary: Option<SocketAddr>,
        extras: &[String],
        deadline: Instant,
    ) -> Result<PendingConnection> {
        let primary = primary.filter(|addr| addr.port() != 0 && lan::unicast(addr.ip()));
        let prefer_lan = token.is_none()
            && primary.is_some_and(|addr| lan::address_tier(addr.ip()) != DirectPhysicalLan);
        let plan = DialPlan {
            peer,
            primary,
            extras,
            invitation: token.and_then(|_| literal(&peer.address)),
            prefer_lan: prefer_lan.then(lan::local_links),
        };
        plan.race(&self.discovery, deadline, self.probe(PROBE_WAIT), |addr| {
            let service = self.clone();
            let peer = peer.clone();
            let token = token.map(str::to_owned);
            async move { service.dial(&peer, addr, token.as_deref(), deadline).await }
        })
        .await
    }

    pub(super) async fn dial(
        &self,
        peer: &Peer,
        address: SocketAddr,
        token: Option<&str>,
        deadline: Instant,
    ) -> Result<PendingConnection> {
        let connection = within(
            deadline,
            "TLS handshake",
            self.endpoint.connect_with(
                self.identity.client(&peer.certificate)?,
                address,
                "lan-remoteapp",
            )?,
        )
        .await?;
        let pending = PendingConnection {
            connection,
            registered: false,
        };
        let connection = &pending.connection;
        ensure!(
            identity::remote_certificate(connection)? == peer.certificate,
            "certificate mismatch"
        );
        let (mut send, mut recv) =
            within(deadline, "open authentication stream", connection.open_bi()).await?;
        // Check the current pin again after waiting for TLS and stream credit.
        // No token is put into a packet until the exact leaf has been verified.
        let request = if let Some(token) = token {
            self.check_pairing_pin(peer)?;
            json!({"op":"pair","token":token,"peer":self.local_peer()})
        } else {
            ensure!(
                self.trusted(&peer.device_id, &peer.certificate),
                "untrusted device"
            );
            json!({"op":"auth","device_id":self.id()})
        };
        within(
            deadline,
            "write authentication",
            Packet::new(request, 0)?.write(&mut send),
        )
        .await?;
        ensure!(
            within(
                deadline,
                "read authentication",
                Packet::read_header(&mut recv)
            )
            .await?
            .value()["ok"]
                == true,
            "authentication rejected"
        );
        send.finish()?;
        Ok(pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use discovery::tests::{announce_at, test_peer};

    fn reconnect(peer: &Peer) -> DialPlan<'_> {
        DialPlan {
            peer,
            primary: Some(peer.address.parse().unwrap()),
            extras: &[],
            invitation: None,
            prefer_lan: Some(lan::tests::test_links()),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cached_and_fresh_lan_hints_both_beat_a_working_vpn() -> Result<()> {
        let peer = test_peer();
        let vpn = peer.address.parse()?;
        let direct = literal("192.168.1.254").unwrap();
        for cached in [true, false] {
            let cache = discovery::Cache::default();
            if cached {
                announce_at(&cache, &peer, direct);
            }
            announce_at(&cache, &peer, vpn);
            let started = Instant::now();
            let probe = async {
                tokio::time::sleep(Duration::from_millis(20)).await;
                announce_at(&cache, &peer, direct);
                tokio::time::sleep(PROBE_WAIT).await;
            };
            let winner = reconnect(&peer)
                .race(&cache, started + TIMEOUT, probe, |addr| async move {
                    Ok((addr, started.elapsed()))
                })
                .await?;
            let expected = if cached {
                Duration::ZERO
            } else {
                Duration::from_millis(20)
            };
            assert_eq!(winner, (direct, expected));
        }
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn silent_lan_does_not_delay_saved_vpn_past_the_stagger() -> Result<()> {
        let cache = discovery::Cache::default();
        let peer = test_peer();
        let vpn = peer.address.parse()?;
        announce_at(&cache, &peer, literal("192.168.1.254").unwrap());
        let started = Instant::now();
        let probe = tokio::time::sleep(PROBE_WAIT);
        let winner = reconnect(&peer)
            .race(&cache, started + TIMEOUT, probe, |addr| async move {
                if addr != vpn {
                    std::future::pending::<()>().await;
                }
                Ok((addr, started.elapsed()))
            })
            .await?;
        assert_eq!(winner, (vpn, STAGGER));
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn repeated_hints_and_probe_completion_never_redial_an_address() -> Result<()> {
        let cache = discovery::Cache::default();
        let peer = test_peer();
        let vpn = peer.address.parse()?;
        let direct = literal("192.168.1.254").unwrap();
        announce_at(&cache, &peer, direct);
        let started = Instant::now();
        let probe = async {
            for addr in [vpn, direct, direct, vpn] {
                tokio::time::sleep(Duration::from_millis(50)).await;
                announce_at(&cache, &peer, addr);
            }
        };
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let result: Result<()> = reconnect(&peer)
            .race(&cache, started + TIMEOUT, probe, |addr| {
                let attempts = attempts.clone();
                async move {
                    attempts.lock().unwrap().push((addr, started.elapsed()));
                    bail!("unreachable")
                }
            })
            .await;
        assert!(result.is_err());
        assert_eq!(
            *attempts.lock().unwrap(),
            [(direct, Duration::ZERO), (vpn, STAGGER)]
        );
        Ok(())
    }

    #[test]
    fn ordered_unique_unicast_endpoints_only_with_loopback_as_last_resort() {
        let primary = literal("10.0.0.1");
        let invite = literal("10.0.0.4:4242");
        let extras = [
            "0.0.0.0",
            "10.0.0.3",
            "10.0.0.2:42424",
            "10.0.0.9:0",
            "255.255.255.255",
            "224.0.0.1",
            "[::]:1",
            "bogus",
        ]
        .map(String::from);
        let discovered = vec![primary.unwrap(), literal("10.0.0.2").unwrap()];
        let ordered = candidates(primary, discovered, &extras, invite);
        assert_eq!(
            ordered,
            [
                "10.0.0.1:42424",
                "10.0.0.2:42424",
                "10.0.0.3:42424",
                "10.0.0.4:4242"
            ]
            .map(|s| s.parse::<SocketAddr>().unwrap())
        );
        let local = literal("127.0.0.1:42");
        assert_eq!(candidates(None, vec![], &[], local), [local.unwrap()]);
        assert_eq!(candidates(primary, vec![], &[], local), [primary.unwrap()]);
        let many = (1..=10)
            .map(|p| literal(&format!("10.0.0.5:{p}")).unwrap())
            .collect();
        let bounded = candidates(primary, many, &extras, invite);
        assert_eq!(bounded.len(), 8);
        assert_eq!(bounded[7].port(), 7);
    }
}
