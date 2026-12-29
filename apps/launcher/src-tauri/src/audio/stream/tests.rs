use super::*;
use tokio::io::{duplex, split, BufReader, DuplexStream, ReadHalf, WriteHalf};
use tokio::sync::oneshot;

type Client = Subscription<BufReader<ReadHalf<DuplexStream>>, WriteHalf<DuplexStream>>;

fn format() -> Value {
    json!({"version":1,"type":"audio.format","codec":"opus","sample_rate":48000,"channels":2,"frame_samples":480})
}

async fn connect(
    capable: bool,
    requested: AudioMode,
    granted: AudioMode,
) -> (Client, BufReader<DuplexStream>, mpsc::Sender<Change>) {
    let (client, host) = duplex(8192);
    let (read_half, mut writer) = split(client);
    let mut reader = BufReader::new(read_half);
    let mut host = BufReader::new(host);
    let mut caps = vec![paneferry_audio::CAPABILITY];
    let mut format = format();
    let mut request = json!({"version":1,"type":"audio.subscribe"});
    if capable {
        caps.push(paneferry_audio::TAKEOVER_CAPABILITY);
        request["mode"] = json!(requested);
        format["mode"] = json!(granted);
        format["takeover_supported"] = json!(true);
    }
    send(
        host.get_mut(),
        json!({"version":1,"type":"hello","capabilities":caps}),
    )
    .await
    .unwrap();
    let negotiated = hello(&mut reader, &mut writer).await.unwrap();
    assert_eq!(negotiated, capable);
    assert_eq!(
        read(&mut host).await.unwrap(),
        json!({"version":1,"type":"hello"})
    );
    send(host.get_mut(), format).await.unwrap();
    let (changes, requests) = mpsc::channel(1);
    let client = Subscription::open(reader, writer, negotiated, requested, requests)
        .await
        .unwrap();
    assert_eq!(read(&mut host).await.unwrap(), request);
    (client, host, changes)
}

#[tokio::test]
async fn legacy_peers_get_bare_subscriptions_and_never_receive_mode_requests() {
    for requested in [AudioMode::Listen, AudioMode::Takeover] {
        let (mut client, mut host, changes) = connect(false, requested, AudioMode::Listen).await;
        assert!(client.status.active && !client.status.takeover_supported);
        assert_eq!(client.status.mode, AudioMode::Listen);
        assert_eq!(
            client.status.notice.is_some(),
            requested == AudioMode::Takeover
        );
        let (reply, confirmed) = oneshot::channel();
        changes
            .try_send(Change {
                mode: AudioMode::Takeover,
                reply,
            })
            .unwrap();
        let peer = async {
            assert!(confirmed.await.is_err());
            send(
                host.get_mut(),
                json!({"type":"audio.heartbeat","version":1}),
            )
            .await
            .unwrap();
        };
        let (received, ()) = tokio::join!(client.next(&|_| panic!("unexpected update")), peer);
        assert_eq!(received.unwrap()["type"], "audio.heartbeat");
        drop(client);
        let mut extra = String::new();
        assert_eq!(host.read_line(&mut extra).await.unwrap(), 0);
    }
}

#[tokio::test]
async fn a_host_cannot_promote_a_listener_without_a_request() {
    let (mut client, mut host, _changes) =
        connect(true, AudioMode::Listen, AudioMode::Listen).await;
    send(
        host.get_mut(),
        json!({"type":"audio.state","version":1,"mode":"takeover","reason":null}),
    )
    .await
    .unwrap();
    assert!(client
        .next(&|_| panic!("unexpected takeover"))
        .await
        .is_err());
    assert_eq!(client.status.mode, AudioMode::Listen);
}

#[tokio::test]
async fn mode_change_during_a_partial_frame_preserves_the_line_and_ack_stream() {
    let (mut client, mut host, changes) = connect(true, AudioMode::Listen, AudioMode::Listen).await;
    for (index, mode) in [AudioMode::Takeover, AudioMode::Listen]
        .into_iter()
        .enumerate()
    {
        let seq = index + 1;
        let (reply, mut confirmed) = oneshot::channel();
        let peer = async {
            host.get_mut()
                .write_all(br#"{"version":1,"type":"audio.fr"#)
                .await
                .unwrap();
            tokio::task::yield_now().await;
            changes.try_send(Change { mode, reply }).unwrap();
            assert_eq!(
                read(&mut host).await.unwrap(),
                json!({"version":1,"type":"audio.mode","mode":mode})
            );
            host.get_mut()
                .write_all(format!("ame\",\"sequence\":{seq}}}\n").as_bytes())
                .await
                .unwrap();
        };
        let (received, ()) = tokio::join!(client.next(&|_| panic!("premature confirmation")), peer);
        assert_eq!(
            received.unwrap(),
            json!({"type":"audio.frame","version":1,"sequence":seq})
        );
        assert!(matches!(
            confirmed.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        let ack = json!({"type":"audio.ack","version":1,"sequence":seq});
        client.ack(ack.clone()).await.unwrap();
        assert_eq!(read(&mut host).await.unwrap(), ack);
        send(
            host.get_mut(),
            json!({"version":1,"type":"audio.state","mode":mode,"reason":null}),
        )
        .await
        .unwrap();
        send(
            host.get_mut(),
            json!({"version":1,"type":"audio.heartbeat"}),
        )
        .await
        .unwrap();
        let heartbeat = client
            .next(&|s| {
                assert_eq!(s.mode, mode);
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(heartbeat["type"], "audio.heartbeat");
        let actual = confirmed.await.unwrap();
        assert_eq!(actual.mode, mode);
        assert!(actual.active && actual.takeover_supported && actual.notice.is_none());
    }
}

#[tokio::test]
async fn voluntary_and_forced_yields_keep_the_subscription_playing() {
    for (reason, text) in [
        ("busy", "其他设备"),
        ("local_override", "恢复本机外放"),
        ("reclaimed", "收回扬声器"),
        ("unsupported", "不支持静音接管"),
    ] {
        let granted = if matches!(reason, "busy" | "unsupported") {
            AudioMode::Listen
        } else {
            AudioMode::Takeover
        };
        let (mut client, mut host, _changes) = connect(true, AudioMode::Takeover, granted).await;
        assert_eq!(client.status.mode, granted);
        send(
            host.get_mut(),
            json!({"type":"audio.state","version":1,"mode":"listen","reason":reason}),
        )
        .await
        .unwrap();
        send(
            host.get_mut(),
            json!({"type":"audio.frame","version":1,"sequence":7}),
        )
        .await
        .unwrap();
        assert_eq!(client.next(&|_| Ok(())).await.unwrap()["sequence"], 7);
        assert_eq!(client.status.mode, AudioMode::Listen);
        assert_eq!(client.status.takeover_supported, reason != "unsupported");
        assert!(client.status.active && client.status.notice.as_ref().unwrap().contains(text));
    }
}

#[test]
fn malformed_or_unrequested_modes_cannot_report_takeover() {
    let mut frame = format();
    frame["mode"] = json!("takeover");
    frame["takeover_supported"] = json!(true);
    assert!(Status::from_format(&frame, false, AudioMode::Takeover).is_err());
    assert!(Status::from_format(&frame, true, AudioMode::Listen).is_err());
    frame["mode"] = json!("bogus");
    assert!(Status::from_format(&frame, true, AudioMode::Listen).is_err());
    let mut status = Status::from_format(&format(), false, AudioMode::Listen).unwrap();
    assert!(status
        .apply_state(&json!({"mode":"listen","reason":"bogus"}))
        .is_err());
    assert!(status
        .apply_state(&json!({"mode":"takeover","reason":null}))
        .is_err());
    assert_eq!(status.mode, AudioMode::Listen);
}
