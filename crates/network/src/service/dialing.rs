//! Race only authenticated QUIC connections. Discovery can nominate an
//! address, but cannot provide any identity, credential or persistent state.
use super::*;
use std::net::IpAddr;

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
        let mut attempts = JoinSet::new();
        let start = |addr, delay| {
            let service = self.clone();
            let peer = peer.clone();
            let token = token.map(str::to_owned);
            async move {
                if delay {
                    tokio::time::sleep(STAGGER).await;
                }
                service.dial(&peer, addr, token.as_deref(), deadline).await
            }
        };
        if let Some(addr) = primary {
            attempts.spawn(start(addr, false));
        }
        // A good explicit/saved address needs no LAN round trip. An old IP
        // silently dropping UDP must not consume the whole setup deadline.
        let lookup = async {
            if primary.is_some() {
                tokio::time::sleep(STAGGER).await;
            }
            self.probe(PROBE_WAIT).await;
        };
        tokio::pin!(lookup);
        let mut searching = true;
        let mut error = None;
        while searching || !attempts.is_empty() {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => bail!("peer dial timed out"),
                result = attempts.join_next(), if !attempts.is_empty() => {
                    match result.context("missing dial")?? {
                        // Dropping JoinSet aborts the other attempts. Only the
                        // returned connection can be persisted or registered.
                        Ok(pending) => return Ok(pending),
                        Err(err) => error = Some(err),
                    }
                }
                _ = &mut lookup, if searching => {
                    searching = false;
                    let addresses = candidates(primary, self.discovery.addresses(peer)?, extras,
                        token.and_then(|_| literal(&peer.address)));
                    for (i, addr) in addresses.into_iter().enumerate() {
                        if Some(addr) != primary {
                            attempts.spawn(start(addr, primary.is_none() && i > 0));
                        }
                    }
                }
            }
        }
        Err(error.unwrap_or_else(|| anyhow::anyhow!("no usable peer address")))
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
