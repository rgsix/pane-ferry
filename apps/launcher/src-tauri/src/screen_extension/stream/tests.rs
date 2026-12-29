use super::*;
use crate::screen_extension::slot::Slot;
use base64::{engine::general_purpose::STANDARD, Engine};
use paneferry_platform::ipc::{self, LocalListener};
use paneferry_protocol::{local_frame, LOCAL_BINARY_FRAME_CAPABILITY};
use tokio::io::AsyncWriteExt;

const OFFER: &str = "dc6459dc-b889-4f24-90e6-7f5c78d4ab74";
const SOURCE: &str = "display.extension.source.v1";
const CAPS: &[&str] = &[
    SOURCE,
    "display.extension.resume.v1",
    "video.qos",
    "display.extension.feedback.v1",
];

fn snapshot() -> Value {
    json!({"version":1,"type":"session.snapshot","session_id":OFFER,"mode":"extension",
        "windows":[{"window_id":1,"role":"desktop","geometry_revision":3,"width":640,"height":480}]})
}

fn frame(stream: u64) -> Value {
    json!({"version":1,"type":"frame","session_id":OFFER,"window_id":1,"geometry_revision":3,
        "width":640,"height":480,"encoded_width":640,"encoded_height":480,"stream_id":stream,
        "codec":"h264","key_frame":true,"frame_id":u64::MAX,"data":"AA=="})
}

struct Source {
    input: BufReader<ReadHalf<LocalStream>>,
    output: WriteHalf<LocalStream>,
}
impl Source {
    async fn accept(listener: &LocalListener, capabilities: &[&str]) -> Self {
        let (socket, _) = timeout(Duration::from_secs(4), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let (input, output) = tokio::io::split(socket);
        let mut source = Self {
            input: BufReader::new(input),
            output,
        };
        assert_eq!(source.read().await, json!({"version":1,"type":"hello"}));
        // No platform, product name, native display ID or fixed resolution.
        source
            .write(
                json!({"version":1,"type":"hello","capabilities":capabilities,"video_max_fps":30}),
            )
            .await;
        source
    }
    async fn read(&mut self) -> Value {
        timeout(Duration::from_secs(3), local_rpc::read(&mut self.input))
            .await
            .unwrap()
            .unwrap()
    }
    async fn write(&mut self, msg: Value) {
        local_rpc::write(&mut self.output, &msg).await.unwrap();
    }
    async fn attach(&mut self, feedback: bool) -> Value {
        let mut expected = json!({"version":1,"type":"video.enable","codec":"h264","max_fps":30});
        if feedback {
            expected["feedback"] = json!(true);
        }
        assert_eq!(self.read().await, expected);
        self.write(json!({"version":1,"type":"video.ready","codec":"h264"}))
            .await;
        let attach = self.read().await;
        assert_eq!(attach["type"], "display.extension.attach");
        assert_eq!(attach["offer"], OFFER);
        attach
    }
}

fn setup() -> (tempfile::TempDir, LocalListener, Arc<Receiver>, Driver) {
    let dir = tempfile::tempdir().unwrap();
    paneferry_platform::storage::private_directory(dir.path()).unwrap();
    let path = dir.path().join("s");
    let listener = ipc::bind(&path).unwrap();
    let (display, driver) = Receiver::new("peer".into(), OFFER.into(), path);
    (dir, listener, display, driver)
}

async fn run(driver: Driver) -> bool {
    let stopped = driver.run().await;
    if let Some(release) = stopped.release {
        release.run().await;
    }
    stopped.failed
}

async fn next(display: &Receiver, expected: &[u8]) -> Value {
    let bytes = timeout(Duration::from_secs(3), display.next())
        .await
        .unwrap();
    let (event, payload) = local_rpc::unpack_ipc(&bytes);
    assert!(event.get("data").is_none());
    assert_eq!(payload, expected);
    event
}

#[tokio::test]
async fn anonymous_platform_reconnects_after_lost_snapshot_and_picture_then_releases() {
    let (_dir, listener, display, driver) = setup();
    let task = tokio::spawn(run(driver));
    let mut first = Source::accept(&listener, CAPS).await;
    let attach = first.attach(true).await;
    let identity = attach["receiver_id"].as_str().unwrap();
    assert!(uuid::Uuid::parse_str(identity).is_ok());
    assert_eq!(attach["attempt"], 1);
    drop(first);
    assert_eq!(next(&display, &[]).await, json!({"type":"reconnecting"}));
    assert_eq!(display.phase(), "reconnecting");

    for attempt in [2, 3] {
        let mut source = Source::accept(&listener, CAPS).await;
        let again = source.attach(true).await;
        assert_eq!(again["receiver_id"], identity);
        assert_eq!(again["attempt"], attempt);
        source.write(snapshot()).await;
        let actual = next(&display, &[]).await;
        assert_eq!(actual["type"], "display.surface");
        assert_eq!(actual["scale"], 1);
        assert_eq!(actual["input_enabled"], false);
        source.write(frame(u64::MAX)).await;
        let first = next(&display, &[0]).await;
        let ticket = first["ticket"].as_u64().unwrap();
        assert!(first.get("session_id").is_none() && first.get("frame_id").is_none());
        assert_eq!(display.phase(), "reconnecting");
        // No feedback before the first paint, or for a retired ticket.
        display.painted(ticket - 1);
        assert!(timeout(
            Duration::from_millis(30),
            local_rpc::read(&mut source.input)
        )
        .await
        .is_err());
        display.painted(ticket);
        assert_eq!(
            source.read().await,
            json!({"version":1,"type":"video.feedback","frame_id":u64::MAX})
        );
        assert_eq!(display.phase(), "active");
        source.write(frame(u64::MAX - 1)).await;
        let changed = next(&display, &[0]).await;
        assert_ne!(first["stream_id"], changed["stream_id"]);
        if attempt == 2 {
            drop(source);
            assert_eq!(next(&display, &[]).await["type"], "reconnecting");
        } else {
            display.close(false);
            let mut control = Source::accept(&listener, CAPS).await;
            assert_eq!(
                control.read().await,
                json!({"version":1,"type":"display.extension.release","offer":OFFER,"receiver_id":identity})
            );
            control
                .write(json!({"version":1,"type":"display.extension.status","offer":null}))
                .await;
        }
    }
    assert!(!task.await.unwrap());
    assert!(display.next().await.is_empty());
}

#[tokio::test]
async fn consecutive_h264_frames_keep_one_stream_and_ack_the_original_frame_ids() {
    let fixture: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../tests/fixtures/native-video.json"
    )))
    .unwrap();
    let frames = fixture["frames"].as_array().unwrap();
    assert!(frames.len() >= 3);
    let (_dir, listener, display, driver) = setup();
    let task = tokio::spawn(run(driver));
    let mut caps = CAPS.to_vec();
    caps.push(LOCAL_BINARY_FRAME_CAPABILITY);
    let mut source = Source::accept(&listener, &caps).await;
    assert_eq!(
        source.read().await,
        json!({"version":1,"type":"local.binary_frame.enable"})
    );
    source
        .write(json!({"version":1,"type":"local.binary_frame.ready"}))
        .await;
    source.attach(true).await;
    source.write(snapshot()).await;
    let actual = next(&display, &[]).await;
    assert_eq!(actual["type"], "display.surface");
    assert_eq!(actual["scale"], 1);
    assert_eq!(actual["input_enabled"], false);

    // Push a whole GOP without waiting for the renderer between writes.
    let first_id = u64::MAX - (frames.len() - 1) as u64;
    for (i, data) in frames.iter().enumerate() {
        let mut msg = frame(u64::MAX);
        msg["frame_id"] = json!(first_id + i as u64);
        msg["key_frame"] = json!(i == 0);
        msg.as_object_mut().unwrap().remove("data");
        let payload = STANDARD.decode(data.as_str().unwrap()).unwrap();
        let mut wire = Vec::new();
        local_frame::write_local_binary_frame(&mut wire, &msg, &payload).unwrap();
        source.output.write_all(&wire).await.unwrap();
    }
    for (i, data) in frames.iter().enumerate() {
        let payload = STANDARD.decode(data.as_str().unwrap()).unwrap();
        let picture = next(&display, &payload).await;
        let ticket = i as u64 + 1;
        assert_eq!(picture["ticket"], ticket);
        assert_eq!(picture["stream_id"], 1);
        assert_eq!(picture["key_frame"], i == 0);
        assert!(picture.get("session_id").is_none() && picture.get("frame_id").is_none());
    }
    // Drain the bounded IPC queue before waiting synchronously for feedback.
    for i in 0..frames.len() {
        display.painted(i as u64 + 1);
        assert_eq!(
            source.read().await,
            json!({"version":1,"type":"video.feedback","frame_id":first_id + i as u64})
        );
    }
    source
        .write(json!({"version":1,"type":"session.exited","session_id":OFFER}))
        .await;
    assert!(!task.await.unwrap());
    assert!(display.next().await.is_empty());
}

#[tokio::test]
async fn legacy_source_has_no_resume_or_extension_feedback_fields_and_can_end_the_session() {
    let (_dir, listener, display, driver) = setup();
    let task = tokio::spawn(run(driver));
    let mut source = Source::accept(&listener, &[SOURCE, "video.qos"]).await;
    assert_eq!(
        source.attach(false).await,
        json!({"version":1,"type":"display.extension.attach","offer":OFFER})
    );
    source.write(snapshot()).await;
    let actual = next(&display, &[]).await;
    assert_eq!(actual["type"], "display.surface");
    assert_eq!(actual["scale"], 1);
    assert_eq!(actual["input_enabled"], false);
    source.write(frame(7)).await;
    display.painted(next(&display, &[0]).await["ticket"].as_u64().unwrap());
    assert!(timeout(
        Duration::from_millis(60),
        local_rpc::read(&mut source.input)
    )
    .await
    .is_err());
    assert_eq!(display.phase(), "active");
    source
        .write(json!({"version":1,"type":"session.exited","session_id":OFFER}))
        .await;
    assert!(!timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap());
}

#[tokio::test]
async fn missing_source_capability_fails_without_cancelling_a_pending_offer() {
    let (_dir, listener, _display, driver) = setup();
    let task = tokio::spawn(run(driver));
    let _source = Source::accept(
        &listener,
        &["platform.macos", "native.h264", "desktop.start"],
    )
    .await;
    assert!(timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap());
}

#[tokio::test]
async fn explicit_exit_cancels_pending_offer_before_hello_or_video_ready() {
    for stage in ["before_start", "hello", "video_ready"] {
        let (_dir, listener, display, driver) = setup();
        if stage == "before_start" {
            display.close(false);
        }
        let task = tokio::spawn(driver.run());
        // Keep the original connection silent until the cancellation completes.
        let _hello = if stage == "hello" {
            Some(
                timeout(Duration::from_secs(3), listener.accept())
                    .await
                    .unwrap()
                    .unwrap(),
            )
        } else {
            None
        };
        let _video = if stage == "video_ready" {
            let mut source = Source::accept(&listener, CAPS).await;
            assert_eq!(source.read().await["type"], "video.enable");
            Some(source)
        } else {
            None
        };
        display.close(false);
        let stopped = timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap();
        assert!(!stopped.failed);
        let release = tokio::spawn(stopped.release.expect(stage).run());
        let mut control = Source::accept(&listener, CAPS).await;
        assert_eq!(
            control.read().await,
            json!({"version":1,"type":"display.extension.release","offer":OFFER}),
            "{stage}"
        );
        control
            .write(json!({"version":1,"type":"display.extension.status","offer":null}))
            .await;
        timeout(Duration::from_secs(1), release)
            .await
            .unwrap()
            .unwrap();
    }
}

#[test]
fn reject_application_snapshots_other_sessions_invalid_sizes_and_unrelated_frames() {
    let mut two = snapshot();
    two["windows"]
        .as_array_mut()
        .unwrap()
        .push(snapshot()["windows"][0].clone());
    assert!(Surface::parse(&two, OFFER, false).is_err());
    for (path, change) in [
        ("/mode", json!("desktop")),
        ("/session_id", json!("other")),
        ("/windows/0/role", json!("root")),
        ("/windows/0/geometry_revision", json!(0)),
        ("/windows/0/width", json!(5000)),
        ("/windows/0/window_id", json!(false)),
    ] {
        let mut msg = snapshot();
        *msg.pointer_mut(path).unwrap() = change;
        assert!(Surface::parse(&msg, OFFER, false).is_err(), "{path}");
    }
    let surface = Surface::parse(&snapshot(), OFFER, false).unwrap();
    for (key, change) in [
        ("window_id", json!(2)),
        ("geometry_revision", json!(4)),
        ("width", json!(641)),
        ("type", json!("window.created")),
        ("codec", json!("png")),
        ("stream_id", json!(0)),
        ("key_frame", json!(1)),
    ] {
        let mut msg = frame(7);
        msg[key] = change;
        assert!(surface.validate(&msg).is_err(), "{key}");
    }
}

#[tokio::test]
async fn device_offer_and_window_ownership_survive_cancellation_until_finish() {
    let mut slot = Slot::default();
    let (display, driver) = slot.reserve("a", OFFER, "unused".into()).unwrap().unwrap();
    assert!(slot.reserve("a", OFFER, "other".into()).unwrap().is_none());
    assert!(slot.reserve("b", OFFER, "unused".into()).is_err());
    assert!(slot.window("main").is_err());
    assert!(slot.window(&display.label).is_ok());
    assert!(slot.detach("b", OFFER).is_err());
    assert!(slot.detach("a", "another").is_err());
    slot.forget("b");
    assert!(slot.finish("stale", Stopped::default()).is_none());
    assert!(slot.status("b").unwrap().is_none());
    assert_eq!(slot.status("a").unwrap().unwrap().1, "connecting");
    display.close(true);
    let stopped = driver.run().await;
    assert!(stopped.failed);
    assert!(slot.reserve("b", OFFER, "unused".into()).is_err());
    assert!(slot.finish(&display.label, stopped).is_none());
    assert!(slot.status("b").unwrap().is_none());
    assert!(slot.status("a").is_err());
    assert!(slot.status("a").unwrap().is_none());
    let (_, replacement) = slot.reserve("b", OFFER, "unused".into()).unwrap().unwrap();
    slot.shutdown();
    assert!(!replacement.run().await.failed);
}

#[tokio::test]
async fn shutdown_cancels_a_pending_probe_and_prevents_a_late_window() {
    let mut slot = Slot::default();
    let (respond, response) = tokio::sync::oneshot::channel::<()>();
    let probe = slot.while_open(async move { response.await.map_err(|e| e.to_string()) });
    tokio::pin!(probe);
    // Poll once, then close the workbench while the peer is still silent.
    tokio::select! {
        biased;
        _ = &mut probe => panic!("query completed before a reply"),
        _ = std::future::ready(()) => (),
    }
    slot.shutdown();
    assert!(timeout(Duration::from_secs(1), &mut probe)
        .await
        .unwrap()
        .is_err());
    assert!(respond.send(()).is_err());
    assert!(slot.while_open(async { Ok(()) }).await.is_err());
    assert!(slot.reserve("a", OFFER, "unused".into()).is_err());
    assert!(slot.status("a").unwrap().is_none());

    // A valid reply that won the race must not bypass the guard at reserve.
    let mut slot = Slot::default();
    let offer = slot.while_open(async { Ok(OFFER) }).await.unwrap();
    slot.shutdown();
    assert!(slot.reserve("a", offer, "unused".into()).is_err());
}

#[tokio::test]
async fn shutdown_during_hidden_window_creation_prevents_show_and_attachment() {
    let mut slot = Slot::default();
    let (display, driver) = slot.reserve("a", OFFER, "unused".into()).unwrap().unwrap();
    assert!(!display.closing());
    slot.shutdown();
    assert!(display.closing());
    let stopped = driver.run().await;
    assert!(!stopped.failed);
    let release = stopped.release.unwrap();
    assert_eq!(release.offer, OFFER);
    assert_eq!(release.receiver_id, None);
}

#[tokio::test]
async fn exit_while_retrying_releases_even_when_no_snapshot_arrived() {
    let (_dir, listener, display, driver) = setup();
    let task = tokio::spawn(run(driver));
    let mut source = Source::accept(&listener, CAPS).await;
    let attach = source.attach(true).await;
    drop(source);
    assert_eq!(next(&display, &[]).await["type"], "reconnecting");
    display.close(false);
    let mut control = Source::accept(&listener, CAPS).await;
    assert_eq!(
        control.read().await,
        json!({"version":1,"type":"display.extension.release",
        "offer":OFFER,"receiver_id":attach["receiver_id"]})
    );
    control
        .write(json!({"version":1,"type":"display.extension.status","offer":null}))
        .await;
    assert!(!task.await.unwrap());
}

#[tokio::test]
async fn offline_exit_frees_window_but_retries_the_same_attachment_and_filters_old_offers() {
    let dir = tempfile::tempdir().unwrap();
    paneferry_platform::storage::private_directory(dir.path()).unwrap();
    let route = dir.path().join("s");
    let listener = ipc::bind(&route).unwrap();
    let mut slot = Slot::default();
    let (display, driver) = slot.reserve("a", OFFER, route.clone()).unwrap().unwrap();
    let task = tokio::spawn(driver.run());
    let mut source = Source::accept(&listener, CAPS).await;
    let attach = source.attach(true).await;
    source.write(snapshot()).await;
    let actual = next(&display, &[]).await;
    assert_eq!(actual["type"], "display.surface");
    assert_eq!(actual["scale"], 1);
    assert_eq!(actual["input_enabled"], false);
    source.write(frame(1)).await;
    display.painted(next(&display, &[0]).await["ticket"].as_u64().unwrap());
    assert_eq!(source.read().await["type"], "video.feedback");
    drop(source);
    assert_eq!(next(&display, &[]).await["type"], "reconnecting");
    slot.detach("a", OFFER).unwrap();
    let stopped = timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap();
    assert!(!stopped.failed);
    let cleanup = tokio::spawn(slot.finish(&display.label, stopped).unwrap());
    assert!(slot.status("a").unwrap().is_none());
    assert!(slot.window(&display.label).is_err());

    let mut remote = paneferry_transport::DisplayExtensionPeer {
        receive: true,
        source: true,
        offer: Some(OFFER.into()),
        pending_ms: Some(8000),
        allow_input: Some(true),
    };
    slot.filter_offer("b", &mut remote);
    assert_eq!(remote.offer.as_deref(), Some(OFFER));
    slot.filter_offer("a", &mut remote);
    assert!(remote.offer.is_none() && remote.pending_ms.is_none() && remote.allow_input.is_none());
    assert!(remote.source && remote.receive);
    assert!(slot.reserve("a", OFFER, route.clone()).is_err());
    let (other, _) = slot.reserve("b", OFFER, route.clone()).unwrap().unwrap();
    assert!(slot.finish(&other.label, Stopped::default()).is_none());

    let expected = json!({"type":"display.extension.release","version":1,
        "offer":OFFER,"receiver_id":attach["receiver_id"]});
    for reply in [
        None, // Link dropped during release.
        Some(json!({"version":1,"type":"display.extension.status","offer":OFFER})),
        Some(json!({"version":1,"type":"unrelated","offer":null})),
        Some(json!({"version":1,"type":"display.extension.status","offer":null})),
    ] {
        let mut control = Source::accept(&listener, CAPS).await;
        assert_eq!(control.read().await, expected);
        if let Some(reply) = reply {
            control.write(reply).await;
        }
    }
    timeout(Duration::from_secs(1), cleanup)
        .await
        .unwrap()
        .unwrap();
    let new_offer = uuid::Uuid::new_v4().to_string();
    remote.offer = Some(new_offer.clone());
    slot.filter_offer("a", &mut remote);
    assert_eq!(remote.offer.as_deref(), Some(new_offer.as_str()));
    assert!(slot.reserve("a", &new_offer, route).unwrap().is_some());
}

#[tokio::test]
async fn forgetting_or_replacing_a_peer_cancels_outstanding_release() {
    for forget in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        paneferry_platform::storage::private_directory(dir.path()).unwrap();
        let route = dir.path().join("s");
        let listener = ipc::bind(&route).unwrap();
        let mut slot = Slot::default();
        let (display, mut driver) = slot.reserve("a", OFFER, route.clone()).unwrap().unwrap();
        driver.attempt = 1;
        display.close(false);
        let cleanup = tokio::spawn(slot.finish(&display.label, driver.run().await).unwrap());
        let mut control = Source::accept(&listener, CAPS).await;
        assert_eq!(control.read().await["type"], "display.extension.release");
        if forget {
            slot.forget("a");
        } else {
            assert!(slot.reserve("a", "new", route).unwrap().is_some());
        }
        timeout(Duration::from_secs(1), cleanup)
            .await
            .unwrap()
            .unwrap();
    }
}

const TOUCH: &str = "display.extension.touch.v1";
const MODE: &str = "display.extension.mode.v1";

#[test]
fn requested_mode_fits_source_budget_and_preserves_monitor_aspect() {
    for (width, height, density, expected) in [
        (1920, 1080, 1., (1920, 1080, 1)),
        (2561, 1601, 2., (2560, 1600, 2)),
        (1080, 2400, 2., (972, 2160, 2)),
        (7680, 4320, 2., (3770, 2120, 2)),
        (5760, 1440, 1.25, (3840, 960, 1)),
        (540, 960, 2., (720, 1280, 2)),
    ] {
        let m = Mode::monitor(width, height, density);
        assert_eq!((m.width, m.height, m.scale), expected);
        assert!(m.width * m.height <= 8_000_000);
    }
}

#[test]
fn snapshot_grant_requires_touch_and_consistent_physical_and_logical_dimensions() {
    let mut msg = snapshot();
    msg["windows"][0]["input_enabled"] = json!(true);
    assert!(!Surface::parse(&msg, OFFER, false).unwrap().enabled);
    let mut legacy = msg.clone();
    legacy["windows"][0]["window_id"] = json!(42);
    let passive = Surface::parse(&legacy, OFFER, false).unwrap();
    assert_eq!(passive.id, 42);
    assert!(!passive.enabled);
    for (key, bad) in [
        ("window_id", json!(2)),
        ("scale", json!(3)),
        ("scale", json!(1.5)),
        ("logical_width", json!(1)),
        ("logical_height", Value::Null),
        ("input_enabled", json!(1)),
    ] {
        let mut invalid = msg.clone();
        invalid["windows"][0][key] = bad;
        assert!(Surface::parse(&invalid, OFFER, true).is_err(), "{key}");
    }
    let mut surface = Surface::parse(&msg, OFFER, true).unwrap();
    surface.seq = 12;
    for bad in [
        json!({"seq":12,"allow_input":false}),
        json!({"seq":13,"allow_input":1}),
        json!({"allow_input":false}),
        json!({"seq":11,"allow_input":true}),
    ] {
        assert_eq!(surface.input_update(&bad), Err(Failure::Invalid));
    }
}

#[tokio::test]
async fn touch_tracks_actual_snapshot_revoke_regrant_and_local_exit() {
    let (_dir, listener, display, mut driver) = setup();
    driver.requested = Mode::monitor(2560, 1440, 2.);
    let task = tokio::spawn(driver.run());
    let mut source = Source::accept(&listener, &[SOURCE, MODE, TOUCH]).await;
    assert_eq!(
        source.attach(false).await,
        json!({"version":1,"type":"display.extension.attach",
        "offer":OFFER,"width":2560,"height":1440,"scale":2})
    );
    let mut msg = snapshot();
    msg["seq"] = json!(4);
    msg["windows"][0]["scale"] = json!(2);
    msg["windows"][0]["logical_width"] = json!(320);
    msg["windows"][0]["logical_height"] = json!(240);
    source.write(msg).await;
    let actual = next(&display, &[]).await;
    assert_eq!(
        actual,
        json!({"type":"display.surface","epoch":1,"width":640,"height":480,
        "logical_width":320,"logical_height":240,"scale":2,"input_enabled":false})
    );
    let mut down = Pointer {
        epoch: 1,
        x: 639,
        y: 479,
        button: 3,
        pressed: true,
    };
    assert!(display.pointer(down).await.is_err());
    let change = |seq, enabled| {
        json!({"version":1,"type":"display.extension.input","session_id":OFFER,
        "seq":seq,"allow_input":enabled})
    };
    source.write(change(5, true)).await;
    assert_eq!(next(&display, &[]).await["input_enabled"], true);
    down.epoch = 2;
    for invalid in [
        Pointer { x: 640, ..down },
        Pointer { y: 480, ..down },
        Pointer { button: 8, ..down },
        Pointer { epoch: 1, ..down },
    ] {
        assert!(display.pointer(invalid).await.is_err());
    }
    display.pointer(down).await.unwrap();
    let packet = json!({"version":1,"type":"input.pointer","window_id":1,"x":639,"y":479,"button":3,"pressed":true});
    assert_eq!(source.read().await, packet);
    source.write(change(6, false)).await;
    assert_eq!(next(&display, &[]).await["input_enabled"], false);
    assert!(display.pointer(down).await.is_err());
    // Revocation already lifted button 3 at the source. Never replay it on
    // reauthorization or send an up to a different connection.
    source.write(change(7, true)).await;
    let grant = next(&display, &[]).await;
    assert!(display.pointer(down).await.is_err());
    down.epoch = grant["epoch"].as_u64().unwrap();
    down.button = 1;
    display.pointer(down).await.unwrap();
    let mut expected = packet;
    expected["button"] = json!(1);
    assert_eq!(source.read().await, expected);
    display.close(false);
    expected["pressed"] = json!(false);
    assert_eq!(source.read().await, expected);
    assert!(!task.await.unwrap().failed);
    assert!(display.pointer(down).await.is_err());
}

#[tokio::test]
async fn standard_mode_is_explicit_and_invalid_live_grant_fails_closed() {
    for (id, seq) in [(OFFER, 6), ("other", 8)] {
        let (_dir, listener, display, driver) = setup();
        let task = tokio::spawn(driver.run());
        let mut source = Source::accept(&listener, &[SOURCE, MODE, TOUCH]).await;
        assert_eq!(
            source.attach(false).await,
            json!({"type":"display.extension.attach","version":1,
            "offer":OFFER,"width":1920,"height":1080,"scale":1})
        );
        source.write(snapshot()).await;
        next(&display, &[]).await;
        let mut f = frame(1);
        f["seq"] = json!(6);
        source.write(f).await;
        next(&display, &[0]).await;
        source.write(json!({"version":1,"type":"display.extension.input","session_id":id,"seq":seq,"allow_input":true})).await;
        assert!(task.await.unwrap().failed);
        assert!(display.grant.lock_recover().is_none());
    }
}
