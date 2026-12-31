use super::*;
use tokio::{net::UdpSocket, time::timeout};

const TEST_WAIT: Duration = Duration::from_secs(4);

fn announce(client: &Service, id: &str, address: SocketAddr, fingerprint: &str) {
    let message = json!({
        "magic": discovery::MAGIC, "kind": "announce", "device_id": id,
        "name": "Untrusted name", "port": address.port(), "fingerprint": fingerprint,
    });
    let source = SocketAddr::new(address.ip(), discovery::PORT);
    client
        .discovery
        .receive(client.id(), source, message.to_string().as_bytes());
}

fn persisted(service: &Service, id: &str) -> Result<Peer> {
    let mut peers: HashMap<String, Peer> =
        identity::read(&service.config.state.join("peers.json"))?;
    peers.remove(id).context("missing peer")
}

#[tokio::test]
async fn wildcard_invite_keeps_the_strict_v2_schema_and_uses_the_preferred_ip() -> Result<()> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct OldInvitation {
        version: u32,
        peer: Peer,
        token: String,
        expires: u64,
    }
    let (_root, local) = test_service();
    let mut config = local.config.clone();
    config.state = config.state.with_file_name("wildcard");
    config.listen = "0.0.0.0:0".parse()?;
    let server = Service::new(config)?;
    let bytes = URL_SAFE_NO_PAD.decode(server.invite().await?)?;
    let old: OldInvitation = serde_json::from_slice(&bytes)?;
    let preferred = lan::interfaces()
        .first()
        .map(|link| SocketAddr::from((link.ip, server.address().port())))
        .unwrap_or(server.address());
    assert_eq!(old.version, 2);
    assert_eq!(old.peer.device_id, server.id());
    assert_eq!(old.peer.address, preferred.to_string());
    assert!(old.expires >= now() && !old.token.is_empty());
    let mut value: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(value["peer"].as_object().unwrap().len(), 4);
    value["addresses"] = json!([]);
    assert!(serde_json::from_value::<Invitation>(value).is_err());
    Ok(())
}

#[tokio::test]
async fn empty_address_pairs_and_old_wildcard_invites_can_use_matched_discovery() -> Result<()> {
    let (root, server) = test_service();
    let mut tasks = JoinSet::new();
    tasks.spawn(server.clone().run());
    let client = Service::new_client_only(root.path().join("phone"), "phone".into(), None)?;
    let paired = timeout(TEST_WAIT, client.pair(&server.invite().await?, "")).await??;
    assert_eq!(paired.address, server.address().to_string());
    assert_eq!(persisted(&client, server.id())?.address, paired.address);

    let (_other, desktop) = test_service();
    let mut legacy: Invitation =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(server.invite().await?)?)?;
    legacy.peer.address = "0.0.0.0:42424".into();
    let invitation = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&legacy)?);
    let fp = discovery::short_fingerprint(&server.identity.certificate)?;
    announce(&desktop, server.id(), server.address(), &fp);
    let marked_paired = || {
        desktop.status()["discovered"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["device_id"] == server.id())
            .unwrap()["paired"]
            .as_bool()
            .unwrap()
    };
    assert!(!marked_paired());
    let paired = timeout(TEST_WAIT, desktop.pair_candidates(&invitation, None, &[])).await??;
    assert_eq!(paired.address, server.address().to_string());
    assert_eq!(paired.name, server.config.name);
    assert!(marked_paired());
    desktop.revoke(server.id()).await?;
    assert!(!marked_paired());
    Ok(())
}

#[tokio::test]
async fn silent_first_candidate_cannot_block_a_working_qr_address() -> Result<()> {
    let (_root, server) = test_service();
    let (_other, client) = test_service();
    let mut tasks = JoinSet::new();
    tasks.spawn(server.clone().run());
    let silent = UdpSocket::bind("127.0.0.1:0").await?;
    let extras = [
        silent.local_addr()?.to_string(),
        server.address().to_string(),
    ];
    let invitation = server.invite().await?;
    let paired = timeout(
        TEST_WAIT,
        client.pair_candidates(&invitation, None, &extras),
    )
    .await??;
    assert!(
        timeout(TEST_WAIT, silent.recv_from(&mut [0; 2048]))
            .await??
            .0
            > 0
    );
    assert_eq!(paired.address, server.address().to_string());
    assert_eq!(persisted(&client, server.id())?.address, paired.address);
    assert_eq!(
        client.state.lock().unwrap().connections[server.id()].len(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn changed_pin_or_wrong_tls_target_cannot_receive_the_token() -> Result<()> {
    let (_a, server) = test_service();
    let (_b, client) = test_service();
    let (_c, stranger) = test_service();
    let mut tasks = JoinSet::new();
    tasks.spawn(server.clone().run());
    let invitation = server.invite().await?;
    let mut old = server.local_peer();
    old.certificate = stranger.identity.certificate.clone();
    client.persist_peer(old).await?;
    let address = server.address().to_string();
    assert!(client.pair(&invitation, &address).await.is_err());
    assert!(server
        .state
        .lock()
        .unwrap()
        .pending
        .as_ref()
        .unwrap()
        .claimed
        .is_none());
    client.revoke(server.id()).await?;

    let wrong = stranger.address().to_string();
    let tls = tokio::spawn(async move { stranger.endpoint.accept().await.unwrap().await });
    let peer = timeout(
        TEST_WAIT,
        client.pair_candidates(&invitation, Some(&wrong), &[address]),
    )
    .await??;
    assert!(
        timeout(TEST_WAIT, tls).await??.is_err(),
        "wrong leaf must fail during TLS"
    );
    assert_eq!(peer.address, server.address().to_string());
    Ok(())
}

#[tokio::test]
async fn forged_announces_and_failed_auth_never_change_disk_or_memory() -> Result<()> {
    let (_a, client) = test_service();
    let (_b, server) = test_service();
    let (_c, old_endpoint) = test_service();
    let (_d, impostor) = test_service();
    let mut known = server.local_peer();
    known.address = old_endpoint.address().to_string();
    client.persist_peer(known.clone()).await?;
    let path = client.config.state.join("peers.json");
    let original = fs::read(&path)?;
    let mut tasks = JoinSet::new();
    tasks.spawn(old_endpoint.run());
    tasks.spawn(impostor.clone().run());
    tasks.spawn(server.clone().run());
    let fp = discovery::short_fingerprint(&known.certificate)?;
    let wrong = discovery::short_fingerprint(&impostor.identity.certificate)?;
    // The real endpoint has the wrong hint. A stranger copies both public
    // identifiers. Neither can replace the old address or the certificate.
    announce(&client, server.id(), server.address(), &wrong);
    assert!(client.discovery.addresses(&known)?.is_empty());
    assert_eq!(client.status()["discovered"][0]["paired"], false);
    announce(&client, server.id(), impostor.address(), &fp);
    assert_eq!(client.discovery.addresses(&known)?, [impostor.address()]);
    assert_eq!(fs::read(&path)?, original);
    assert!(timeout(TEST_WAIT, client.connection(server.id()))
        .await?
        .is_err());
    assert_eq!(fs::read(&path)?, original);
    // Even the true certificate is insufficient if the publisher rejects auth.
    announce(&client, server.id(), server.address(), &fp);
    assert!(timeout(TEST_WAIT, client.connection(server.id()))
        .await?
        .is_err());
    assert_eq!(fs::read(&path)?, original);
    assert_eq!(client.status()["peers"][0]["address"], known.address);
    assert_eq!(client.status()["peers"][0]["connected"], false);

    server.persist_peer(client.local_peer()).await?;
    let conn = timeout(TEST_WAIT, client.connection(server.id())).await??;
    assert_eq!(conn.remote_address(), server.address());
    assert_eq!(identity::remote_certificate(&conn)?, known.certificate);
    let saved = persisted(&client, server.id())?;
    assert_eq!(saved.address, server.address().to_string());
    assert_eq!(saved.name, known.name);
    assert_eq!(saved.certificate, known.certificate);
    assert_eq!(client.status()["peers"][0]["connected"], true);
    Ok(())
}

#[tokio::test]
async fn address_edits_keep_matching_connections_and_redial_the_new_endpoint() -> Result<()> {
    let (_a, server) = test_service();
    let (_b, client) = test_service();
    let mut tasks = JoinSet::new();
    tasks.spawn(server.clone().run());
    let peer = client
        .pair(&server.invite().await?, &server.address().to_string())
        .await?;
    let old = client.connection(server.id()).await?;
    let remote = server.connection(client.id()).await?;
    client.update_address(server.id(), server.address()).await?;
    assert!(old.close_reason().is_none());
    assert_eq!(
        client.connection(server.id()).await?.stable_id(),
        old.stable_id()
    );

    // The same pinned server listens on another port, with the old one
    // still reachable. Also hold back a completed dial during the edit.
    let alternate = quinn::Endpoint::server(server.identity.server()?, "127.0.0.1:0".parse()?)?;
    let address = alternate.local_addr()?;
    let responder = server.clone();
    tasks.spawn(async move {
        let incoming = alternate.accept().await.context("endpoint closed")?;
        responder.accept(incoming.await?, None).await;
        Ok(())
    });
    let late = client
        .dial(&peer, server.address(), None, Instant::now() + TEST_WAIT)
        .await?;
    client.update_address(server.id(), address).await?;
    assert_eq!(
        persisted(&client, server.id())?.address,
        address.to_string()
    );
    assert!(!client
        .state
        .lock()
        .unwrap()
        .connections
        .contains_key(server.id()));
    assert!(client.activate(server.id(), late).is_err());
    assert!(matches!(
        old.close_reason(),
        Some(quinn::ConnectionError::LocallyClosed)
    ));
    let quinn::ConnectionError::ApplicationClosed(close) =
        timeout(TEST_WAIT, remote.closed()).await?
    else {
        bail!("remote did not receive the address update close");
    };
    assert_eq!(close.error_code, 0u32.into());
    assert_eq!(close.reason.as_ref(), b"address updated");

    let current = timeout(TEST_WAIT, client.connection(server.id())).await??;
    assert_ne!(current.stable_id(), old.stable_id());
    assert_eq!(current.remote_address(), address);
    assert_eq!(identity::remote_certificate(&current)?, peer.certificate);
    assert!(current.close_reason().is_none());
    Ok(())
}

#[tokio::test]
async fn client_recovers_a_silent_port_and_respects_manual_edits() -> Result<()> {
    let (root, server) = test_service();
    let client = Service::new_client_only(root.path().join("phone"), "phone".into(), None)?;
    let mut tasks = JoinSet::new();
    tasks.spawn(server.clone().run());
    let peer = client
        .pair(&server.invite().await?, &server.address().to_string())
        .await?;
    let conn = client.connection(server.id()).await?;
    conn.close(0u32.into(), b"port changed");
    let silent = UdpSocket::bind("127.0.0.1:0").await?;
    client
        .update_address(server.id(), silent.local_addr()?)
        .await?;
    assert!(client
        .set_address(server.id(), server.address(), Some(peer.clone()))
        .await
        .is_err());
    let fp = discovery::short_fingerprint(&peer.certificate)?;
    announce(&client, server.id(), server.address(), &fp);
    assert_eq!(
        persisted(&client, server.id())?.address,
        silent.local_addr()?.to_string()
    );
    let restored = timeout(TEST_WAIT, client.connection(server.id())).await??;
    assert_ne!(restored.stable_id(), conn.stable_id());
    assert_eq!(restored.remote_address(), server.address());
    assert_eq!(persisted(&client, server.id())?.address, peer.address);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn management_accepts_optional_address_and_bounds_extra_addresses() -> Result<()> {
    async fn manage(node: &Arc<Service>, body: Value) -> Result<Value> {
        let (mut local, remote) = UnixStream::pair()?;
        framing::json(&mut local, &body).await?;
        node.clone().management(remote).await?;
        framing::line(&mut BufReader::new(local)).await
    }
    let (_a, server) = test_service();
    let (_b, client) = test_service();
    let mut tasks = JoinSet::new();
    tasks.spawn(server.clone().run());
    let invite = server.invite().await?;
    let invalid = json!({"op":"pair","invitation":invite,"addresses":vec!["127.0.0.1"; 9]});
    assert!(manage(&client, invalid).await?["error"].is_string());
    let request = json!({"op":"pair","invitation":invite,"addresses":[server.address()]});
    assert_eq!(manage(&client, request).await?["device_id"], server.id());
    assert!(manage(&client, json!({"op":"discover"})).await?["discovered"].is_array());
    Ok(())
}
