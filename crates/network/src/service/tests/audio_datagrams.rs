use super::*;
use base64::engine::general_purpose::STANDARD;
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(5);

fn format(samples: usize) -> Value {
    json!({"version":1,"type":"audio.format","codec":"opus","sample_rate":48000,
        "channels":2,"frame_samples":samples})
}

fn frame(sequence: u64) -> Value {
    json!({"version":1,"type":"audio.frame","sequence":sequence,
        "timestamp_ms":sequence * 5,"data":"AP8K"})
}

// Real mutually pinned TLS/QUIC. Keep both Connection handles for raw frames
// and DATAGRAM stats (UDP packet counters also include streams and ACKs).
async fn connect(
    source: &Arc<Service>,
    receiver: &Arc<Service>,
    client_transport: Option<quinn::TransportConfig>,
) -> Result<(Connection, Connection)> {
    source.persist_peer(receiver.local_peer()).await?;
    receiver.persist_peer(source.local_peer()).await?;
    let mut config = receiver.identity.client(&source.identity.certificate)?;
    if let Some(transport) = client_transport {
        config.transport_config(Arc::new(transport));
    }
    let dial = receiver
        .endpoint
        .connect_with(config, source.address(), "lan-remoteapp")?;
    let (client, server) = tokio::join!(dial, async {
        source.endpoint.accept().await.unwrap().await
    });
    let (client, server) = (client?, server?);
    receiver.register(source.id(), &client)?;
    source.register(receiver.id(), &server)?;
    Ok((client, server))
}

fn run(
    source: &Arc<Service>,
    receiver: &Arc<Service>,
    client: &Connection,
    server: &Connection,
) -> JoinSet<()> {
    let mut tasks = JoinSet::new();
    tasks.spawn(
        source
            .clone()
            .connected(server.clone(), receiver.id().into()),
    );
    tasks.spawn(
        receiver
            .clone()
            .connected(client.clone(), source.id().into()),
    );
    tasks
}

async fn ready(client: &Connection, server: &Connection) {
    // Quinn starts at a 1200 byte UDP payload and probes the path after TLS.
    while !AudioDatagram::supported(client) || !AudioDatagram::supported(server) {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

#[tokio::test]
async fn binary_audio_preserves_control_credit_and_falls_back_above_mtu() -> Result<()> {
    timeout(WAIT, async {
        let (_a, source) = test_service();
        let (_b, receiver) = test_service();
        let listener = bind(&source.config.publisher)?;
        let mut transport = quinn::TransportConfig::default();
        transport.datagram_receive_buffer_size(Some(1280));
        let (client, server) = connect(&source, &receiver, Some(transport)).await?;
        ready(&client, &server).await;
        let _tasks = run(&source, &receiver, &client, &server);
        let channel = receiver.open_in_process_channel(source.id()).await?;
        let mut local = BufReader::new(listener.accept().await?.0);
        let request = json!({"version":1,"type":"audio.subscribe","frame_samples":240});
        channel.send(&request).await?;
        assert_eq!(framing::line(&mut local).await?, request);
        framing::json(local.get_mut(), &format(240)).await?;
        framing::json(local.get_mut(), &frame(1)).await?;
        assert!(matches!(channel.recv().await?, LocalMessage::Json(v) if v == format(240)));
        assert!(matches!(channel.recv().await?, LocalMessage::BinaryAudio {
            sequence:1, timestamp_ms:5, payload
        } if payload == [0, 255, 10]));
        assert_eq!(channel.reader.lock().await.merge.barrier, 1);
        let ack = json!({"version":1,"type":"audio.ack","sequence":1});
        channel.send(&ack).await?;
        assert_eq!(framing::line(&mut local).await?, ack);

        let mut large = frame(2);
        large["data"] = json!(STANDARD.encode([7; 1275]));
        assert!(server.max_datagram_size().unwrap() < 33 + 1275);
        for value in [
            json!({"version":1,"type":"audio.state","mode":"listen","reason":null}),
            large,
            json!({"version":1,"type":"audio.heartbeat"}),
            json!({"version":1,"type":"error","code":"invalid_request"}),
        ] {
            framing::json(local.get_mut(), &value).await?;
            assert!(matches!(channel.recv().await?, LocalMessage::Json(v) if v == value));
        }
        assert_eq!(channel.reader.lock().await.merge.barrier, 5);
        assert_eq!(server.stats().frame_tx.datagram, 1);
        assert_eq!(client.stats().frame_rx.datagram, 1);
        assert_eq!(client.stats().frame_tx.datagram, 0);
        assert_eq!(server.stats().frame_rx.datagram, 0);
        drop(channel);
        assert!(receiver.state.lock().unwrap().audio_datagrams.is_empty());
        Ok(())
    })
    .await?
}

#[cfg(unix)]
#[tokio::test]
async fn desktop_delivers_json_over_unmodified_local_socket() -> Result<()> {
    timeout(WAIT, async {
        let (_a, source) = test_service();
        let (_b, receiver) = test_service();
        let listener = bind(&source.config.publisher)?;
        let (client, server) = connect(&source, &receiver, None).await?;
        ready(&client, &server).await;
        let mut tasks = run(&source, &receiver, &client, &server);
        let (socket, app) = UnixStream::pair()?;
        let mut app = BufReader::new(app);
        let peer = source.id().to_owned();
        tasks.spawn(async move {
            let _ = receiver.receive(&peer, socket).await;
        });
        let mut publisher = BufReader::new(listener.accept().await?.0);
        let subscribe = json!({"version":1,"type":"audio.subscribe"});
        framing::json(app.get_mut(), &subscribe).await?;
        assert_eq!(framing::line(&mut publisher).await?, subscribe);
        framing::json(publisher.get_mut(), &format(480)).await?;
        framing::json(publisher.get_mut(), &frame(7)).await?;
        assert_eq!(framing::line(&mut app).await?, format(480));
        assert_eq!(framing::line(&mut app).await?, frame(7));
        assert_eq!(server.stats().frame_tx.datagram, 1);
        assert_eq!(client.stats().frame_rx.datagram, 1);
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn peer_without_datagrams_keeps_reliable_audio_and_omits_opt_in() -> Result<()> {
    timeout(WAIT, async {
        let (_a, source) = test_service();
        let (_b, receiver) = test_service();
        let listener = bind(&source.config.publisher)?;
        let mut config = source.identity.server()?;
        let mut transport = quinn::TransportConfig::default();
        transport.datagram_receive_buffer_size(None);
        config.transport_config(Arc::new(transport));
        source.endpoint.set_server_config(Some(config));
        let (client, server) = connect(&source, &receiver, None).await?;
        assert_eq!(client.max_datagram_size(), None);
        assert!(timeout(Duration::from_millis(20), client.read_datagram())
            .await
            .is_err());
        let probe = receiver.open_in_process_channel(source.id()).await?;
        let (_send, mut recv) = server.accept_bi().await?;
        let head = Packet::read_header(&mut recv).await?.into_value();
        assert_eq!(head["op"], "rwp");
        assert!(head.get("audio_datagram").is_none());
        assert!(receiver.state.lock().unwrap().audio_datagrams.is_empty());
        drop(probe);

        let _tasks = run(&source, &receiver, &client, &server);
        let channel = receiver.open_in_process_channel(source.id()).await?;
        let mut local = BufReader::new(listener.accept().await?.0);
        for value in [format(480), frame(1), frame(2)] {
            framing::json(local.get_mut(), &value).await?;
            assert!(matches!(channel.recv().await?, LocalMessage::Json(v) if v == value));
        }
        let ack = json!({"version":1,"type":"audio.ack","sequence":2});
        channel.send(&ack).await?;
        assert_eq!(framing::line(&mut local).await?, ack);
        assert_eq!(server.stats().frame_tx.datagram, 0);
        assert_eq!(channel.reader.lock().await.merge.barrier, 3);
        assert!(client.close_reason().is_none());
        client.close(0u32.into(), b"done");
        assert!(matches!(
            client.read_datagram().await,
            Err(quinn::ConnectionError::LocallyClosed)
        ));
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn malformed_unknown_and_late_datagrams_do_not_disrupt_audio_or_control() -> Result<()> {
    timeout(WAIT, async {
        let (_a, source) = test_service();
        let (_b, receiver) = test_service();
        let listener = bind(&source.config.publisher)?;
        let (client, server) = connect(&source, &receiver, None).await?;
        ready(&client, &server).await;
        let _tasks = run(&source, &receiver, &client, &server);
        let channel = receiver.open_in_process_channel(source.id()).await?;
        let mut local = listener.accept().await?.0;
        let key = channel.reader.lock().await.key;
        let packet = |sequence: u64| {
            let mut bytes = vec![1];
            bytes.extend_from_slice(&key.1);
            bytes.extend_from_slice(&sequence.to_be_bytes());
            bytes.extend_from_slice(&(sequence * 5).to_be_bytes());
            bytes.push(42);
            bytes
        };
        let mut version = packet(101);
        version[0] = 2;
        let mut unknown = packet(102);
        unknown[1] ^= 1;
        for bytes in [vec![], vec![1], version, packet(0), unknown, packet(2)] {
            server.send_datagram(bytes.into())?;
        }
        // Force the format to lose the race. Only the valid frame may queue.
        while receiver.state.lock().unwrap().audio_datagrams[&key].capacity() == 16 {
            tokio::task::yield_now().await;
        }
        assert!(timeout(Duration::from_millis(20), channel.recv())
            .await
            .is_err());
        framing::json(&mut local, &format(240)).await?;
        assert!(matches!(channel.recv().await?, LocalMessage::Json(v) if v == format(240)));
        assert!(matches!(
            channel.recv().await?,
            LocalMessage::BinaryAudio { sequence: 2, .. }
        ));
        for sequence in [1, 2, 3] {
            server.send_datagram(packet(sequence).into())?;
        }
        assert!(matches!(
            channel.recv().await?,
            LocalMessage::BinaryAudio { sequence: 3, .. }
        ));
        let state = json!({"version":1,"type":"audio.state","mode":"listen","reason":null});
        framing::json(&mut local, &state).await?;
        assert!(matches!(channel.recv().await?, LocalMessage::Json(v) if v == state));
        framing::json(&mut local, &frame(4)).await?;
        assert!(matches!(
            channel.recv().await?,
            LocalMessage::BinaryAudio { sequence: 4, .. }
        ));
        assert!(client.close_reason().is_none());

        // A full route must not stall the connection's accept_bi loop.
        for sequence in 5..=24 {
            server.send_datagram(packet(sequence).into())?;
        }
        while receiver.state.lock().unwrap().audio_datagrams[&key].capacity() != 0 {
            tokio::task::yield_now().await;
        }
        let other = receiver.open_in_process_channel(source.id()).await?;
        let mut other_local = listener.accept().await?.0;
        framing::json(&mut other_local, &format(480)).await?;
        framing::json(&mut other_local, &frame(1)).await?;
        assert!(matches!(other.recv().await?, LocalMessage::Json(v) if v == format(480)));
        assert!(matches!(
            other.recv().await?,
            LocalMessage::BinaryAudio { sequence: 1, .. }
        ));
        drop(other);
        assert_eq!(receiver.state.lock().unwrap().audio_datagrams.len(), 1);
        client.close(0u32.into(), b"done");
        while !receiver.state.lock().unwrap().audio_datagrams.is_empty() {
            tokio::task::yield_now().await;
        }
        Ok(())
    })
    .await?
}
