//! Two paired loopback services with independently negotiated local IPC ends.
use anyhow::Result;
use base64::{engine::general_purpose::STANDARD, Engine};
use paneferry_network::{
    framing::{self, LocalMessage},
    service::{Config, Service},
};
use paneferry_platform::ipc::{bind, LocalStream};
use paneferry_protocol::{
    LOCAL_BINARY_FRAME_CAPABILITY as CAPABILITY, LOCAL_BINARY_FRAME_ENABLE as ENABLE,
    LOCAL_BINARY_FRAME_READY as READY,
};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    task::JoinSet,
    time::timeout,
};

const LIMIT: Duration = Duration::from_secs(10);
const PAYLOAD: &[u8] = b"\0\0\0\x01\x65\xff\n\0PFB{}";

struct Route {
    publisher: BufReader<LocalStream>,
    viewer: BufReader<LocalStream>,
    _tasks: JoinSet<Result<()>>,
    _root: tempfile::TempDir,
}

impl Route {
    async fn open() -> Result<Self> {
        #[cfg(unix)]
        let root = tempfile::tempdir_in("/tmp")?;
        #[cfg(not(unix))]
        let root = tempfile::tempdir()?;
        let node = |name: &str| {
            Service::new(Config {
                state: root.path().join(name),
                publisher: root.path().join(format!("{name}.sock")),
                listen: "127.0.0.1:0".parse().unwrap(),
                name: name.into(),
                device_id: None,
                bulk_agent: None,
            })
        };
        let source = node("source")?;
        let receiver = node("receiver")?;
        let publisher = bind(&root.path().join("source.sock"))?;
        let mut tasks = JoinSet::new();
        tasks.spawn(source.clone().run());
        tasks.spawn(receiver.clone().run());
        receiver
            .pair(&source.invite().await?, &source.address().to_string())
            .await?;

        let path = root.path().join("local.sock");
        let listener = bind(&path)?;
        let (viewer, local) = tokio::join!(LocalStream::connect(&path), listener.accept());
        let (local, _) = local?;
        let peer = source.id().to_owned();
        tasks.spawn(async move { receiver.receive(&peer, local).await });
        let (publisher, _) = publisher.accept().await?;
        Ok(Self {
            publisher: BufReader::new(publisher),
            viewer: BufReader::new(viewer?),
            _tasks: tasks,
            _root: root,
        })
    }

    async fn hello(&mut self, binary_publisher: bool) -> Result<()> {
        let hello = json!({"version":1,"type":"hello"});
        framing::json(self.viewer.get_mut(), &hello).await?;
        assert_eq!(framing::line(&mut self.publisher).await?, hello);
        let mut hello = json!({"version":1,"type":"hello","capabilities":["native.h264"]});
        if binary_publisher {
            hello["capabilities"] = json!(["native.h264", CAPABILITY]);
        }
        framing::json(self.publisher.get_mut(), &hello).await?;
        if binary_publisher {
            assert_eq!(
                framing::line(&mut self.publisher).await?,
                json!({"version":1,"type":ENABLE})
            );
        }
        hello["capabilities"] = json!(["native.h264", CAPABILITY]);
        assert_eq!(framing::line(&mut self.viewer).await?, hello);
        Ok(())
    }

    async fn ready(&mut self) -> Result<()> {
        framing::json(self.publisher.get_mut(), &json!({"version":1,"type":READY})).await
    }

    async fn enable(&mut self) -> Result<()> {
        framing::json(self.viewer.get_mut(), &json!({"version":1,"type":ENABLE})).await
    }

    async fn expect_ready(&mut self) -> Result<()> {
        assert_eq!(
            framing::line(&mut self.viewer).await?,
            json!({"version":1,"type":READY})
        );
        Ok(())
    }

    async fn publish(&mut self, mut meta: Value, bytes: &[u8], binary: bool) -> Result<()> {
        if binary {
            framing::write_local_binary_frame(self.publisher.get_mut(), &meta, bytes).await
        } else {
            meta["data"] = json!(STANDARD.encode(bytes));
            framing::json(self.publisher.get_mut(), &meta).await
        }
    }

    async fn expect_frame(
        &mut self,
        mut expected: Value,
        bytes: &[u8],
        binary: bool,
    ) -> Result<()> {
        if binary {
            let LocalMessage::BinaryFrame { meta, payload } =
                framing::read_local(&mut self.viewer, true).await?
            else {
                panic!("expected binary video")
            };
            assert_eq!(meta, expected);
            assert_eq!(payload, bytes);
        } else {
            expected["data"] = json!(STANDARD.encode(bytes));
            assert_eq!(framing::line(&mut self.viewer).await?, expected);
        }
        Ok(())
    }
}

fn frame(id: u64) -> Value {
    json!({"version":1,"type":"frame","session_id":"s","seq":100+id,
        "codec":"h264","window_id":3,"geometry_revision":1,"stream_id":7,
        "key_frame":id == 1,"width":32,"height":24,"encoded_width":32,"encoded_height":24,
        "color":"compatible","frame_id":id})
}

fn created() -> Value {
    json!({"version":1,"type":"window.created","session_id":"s","seq":75,
        "window_id":3,"geometry_revision":1,"visible":true})
}

async fn round_trip(binary_publisher: bool, binary_viewer: bool) -> Result<()> {
    let mut route = Route::open().await?;
    route.hello(binary_publisher).await?;
    if binary_publisher {
        route.ready().await?;
    }
    if binary_viewer {
        route.enable().await?;
        route.expect_ready().await?;
    }
    // No local handshake may leak into the other hop or consume a sequence.
    let video = json!({"version":1,"type":"video.enable","codec":"h264"});
    framing::json(route.viewer.get_mut(), &video).await?;
    assert_eq!(framing::line(&mut route.publisher).await?, video);
    let mut window = created();
    framing::json(route.publisher.get_mut(), &window).await?;
    for id in 1..=2 {
        let mut meta = frame(id);
        route
            .publish(meta.clone(), PAYLOAD, binary_publisher)
            .await?;
        if id == 1 {
            window["seq"] = json!(1);
            assert_eq!(framing::line(&mut route.viewer).await?, window);
        }
        meta["seq"] = json!(id + 1);
        route.expect_frame(meta, PAYLOAD, binary_viewer).await?;
    }
    // A new geometry must precede the matching IDR and invalidate late frames.
    window["type"] = json!("window.metadata");
    window["geometry_revision"] = json!(2);
    window["seq"] = json!(107);
    framing::json(route.publisher.get_mut(), &window).await?;
    route.publish(frame(3), b"stale", binary_publisher).await?;
    let mut current = frame(4);
    current["key_frame"] = json!(true);
    current["stream_id"] = json!(8);
    current["geometry_revision"] = json!(2);
    route
        .publish(current.clone(), PAYLOAD, binary_publisher)
        .await?;
    window["seq"] = json!(4);
    assert_eq!(framing::line(&mut route.viewer).await?, window);
    current["seq"] = json!(5);
    route.expect_frame(current, PAYLOAD, binary_viewer).await
}

#[tokio::test]
async fn binary_to_binary_preserves_control_watermarks_and_codec_order() -> Result<()> {
    timeout(LIMIT, round_trip(true, true)).await?
}

#[tokio::test]
async fn legacy_base64_publisher_to_binary_viewer() -> Result<()> {
    timeout(LIMIT, round_trip(false, true)).await?
}

#[tokio::test]
async fn binary_publisher_to_legacy_base64_viewer() -> Result<()> {
    timeout(LIMIT, round_trip(true, false)).await?
}

#[tokio::test]
async fn publisher_can_finish_legacy_frames_before_its_ready_line() -> Result<()> {
    timeout(LIMIT, async {
        let mut route = Route::open().await?;
        route.hello(true).await?;
        route.enable().await?;
        route.expect_ready().await?;
        framing::json(route.publisher.get_mut(), &created()).await?;
        route.publish(frame(1), PAYLOAD, false).await?;
        assert_eq!(framing::line(&mut route.viewer).await?["seq"], 1);
        let mut first = frame(1);
        first["seq"] = json!(2);
        route.expect_frame(first, PAYLOAD, true).await?;

        route.ready().await?;
        route.publish(frame(2), PAYLOAD, true).await?;
        let mut next = frame(2);
        next["seq"] = json!(3);
        route.expect_frame(next, PAYLOAD, true).await
    })
    .await?
}

#[tokio::test]
async fn enabling_mid_write_finishes_the_json_frame_before_ready() -> Result<()> {
    timeout(LIMIT, async {
        let mut route = Route::open().await?;
        route.hello(true).await?;
        route.ready().await?;
        framing::json(route.publisher.get_mut(), &created()).await?;
        assert_eq!(framing::line(&mut route.viewer).await?["seq"], 1);
        let large = vec![0x7f; 512 * 1024];
        route.publish(frame(1), &large, true).await?;
        assert_eq!(route.viewer.fill_buf().await?.first(), Some(&b'{'));
        route.enable().await?;
        let mut first = frame(1);
        first["seq"] = json!(2);
        route.expect_frame(first, &large, false).await?;
        route.expect_ready().await?;
        route.enable().await?;
        route.expect_ready().await?;
        let mut next = frame(2);
        route.publish(next.clone(), PAYLOAD, true).await?;
        next["seq"] = json!(3);
        route.expect_frame(next, PAYLOAD, true).await
    })
    .await?
}

#[tokio::test]
async fn rejects_early_enable_unsolicited_ready_and_binary_before_ready() -> Result<()> {
    timeout(LIMIT, async {
        let mut early = Route::open().await?;
        early.enable().await?;
        assert!(framing::line(&mut early.viewer).await.is_err());
        let mut unsolicited = Route::open().await?;
        unsolicited.hello(false).await?;
        unsolicited.ready().await?;
        assert!(framing::line(&mut unsolicited.viewer).await.is_err());
        let mut malformed = Route::open().await?;
        malformed.hello(true).await?;
        framing::json(
            malformed.publisher.get_mut(),
            &json!({"version":1,"type":READY,"seq":1}),
        )
        .await?;
        assert!(framing::line(&mut malformed.viewer).await.is_err());
        let mut invalid = Route::open().await?;
        invalid.hello(false).await?;
        framing::json(
            invalid.viewer.get_mut(),
            &json!({"version":2,"type":ENABLE}),
        )
        .await?;
        assert!(framing::line(&mut invalid.viewer).await.is_err());
        for advertised in [false, true] {
            let mut route = Route::open().await?;
            route.hello(advertised).await?;
            route.publish(frame(1), PAYLOAD, true).await?;
            assert!(framing::line(&mut route.viewer).await.is_err());
        }
        Ok(())
    })
    .await?
}

#[tokio::test]
async fn in_process_client_uses_only_quic_and_receives_ordered_raw_frames() -> Result<()> {
    timeout(LIMIT, async {
        #[cfg(unix)]
        let root = tempfile::tempdir_in("/tmp")?;
        #[cfg(not(unix))]
        let root = tempfile::tempdir()?;
        let publisher = root.path().join("source.sock");
        let listener = bind(&publisher)?;
        let source = Service::new(Config {
            state: root.path().join("source"),
            publisher,
            listen: "127.0.0.1:0".parse()?,
            name: "source".into(),
            device_id: None,
            bulk_agent: None,
        })?;
        let mut tasks = JoinSet::new();
        tasks.spawn(source.clone().run());
        let state = root.path().join("client");
        let client = Service::new_client_only(state.clone(), "phone".into(), None)?;
        client
            .pair(&source.invite().await?, &source.address().to_string())
            .await?;
        let channel = client.open_in_process_channel(source.id()).await?;
        let (socket, _) = listener.accept().await?;
        let mut publisher = BufReader::new(socket);
        let hello = json!({"version":1,"type":"hello"});
        channel.send(&hello).await?;
        assert_eq!(framing::line(&mut publisher).await?, hello);
        framing::json(
            publisher.get_mut(),
            &json!({"version":1,"type":"hello",
            "capabilities":["native.h264",CAPABILITY]}),
        )
        .await?;
        assert_eq!(framing::line(&mut publisher).await?["type"], ENABLE);
        framing::json(publisher.get_mut(), &json!({"version":1,"type":READY})).await?;
        assert!(matches!(channel.recv().await?, LocalMessage::Json(v)
            if v["capabilities"] == json!(["native.h264"])));
        assert!(channel
            .send(&json!({"version":1,"type":ENABLE}))
            .await
            .is_err());
        framing::json(publisher.get_mut(), &created()).await?;
        framing::write_local_binary_frame(publisher.get_mut(), &frame(1), PAYLOAD).await?;
        assert!(matches!(channel.recv().await?, LocalMessage::Json(v)
            if v["type"]=="window.created" && v["seq"]==1));
        assert!(
            matches!(channel.recv().await?, LocalMessage::BinaryFrame {meta,payload}
            if meta.get("data").is_none() && meta["seq"]==2 && payload==PAYLOAD)
        );

        let mut changed = created();
        changed["type"] = json!("window.metadata");
        changed["geometry_revision"] = json!(2);
        framing::json(publisher.get_mut(), &changed).await?;
        framing::write_local_binary_frame(publisher.get_mut(), &frame(2), b"stale").await?;
        let mut current = frame(3);
        current["geometry_revision"] = json!(2);
        current["key_frame"] = json!(true);
        framing::write_local_binary_frame(publisher.get_mut(), &current, PAYLOAD).await?;
        assert!(matches!(channel.recv().await?, LocalMessage::Json(v)
            if v["type"]=="window.metadata" && v["seq"]==3));
        assert!(
            matches!(channel.recv().await?, LocalMessage::BinaryFrame {meta,payload}
            if meta["seq"]==4 && meta["frame_id"]==3 && payload==PAYLOAD)
        );
        drop(channel);
        assert!(publisher.fill_buf().await?.is_empty());
        assert!(client.status()["peers"][0]["connected"] == true);
        assert!(!state.join("control.sock").exists());
        assert!(!state.join(format!("r-{}.sock", source.id())).exists());
        Ok(())
    })
    .await?
}
