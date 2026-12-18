use super::*;
use crate::screen_extension::slot::Slot;
use paneferry_platform::ipc::{self, LocalListener};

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
        "windows":[{"window_id":42,"role":"desktop","geometry_revision":3,"width":640,"height":480}]})
}

fn frame(stream: u64) -> Value {
    json!({"version":1,"type":"frame","session_id":OFFER,"window_id":42,"geometry_revision":3,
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
    let path = dir.path().join("s");
    let listener = ipc::bind(&path).unwrap();
    let (display, driver) = Receiver::new("peer".into(), OFFER.into(), path);
    (dir, listener, display, driver)
}

async fn next(display: &Receiver) -> Value {
    timeout(Duration::from_secs(3), display.next())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn anonymous_platform_reconnects_after_lost_snapshot_and_picture_then_releases() {
    let (_dir, listener, display, driver) = setup();
    let task = tokio::spawn(driver.run());
    let mut first = Source::accept(&listener, CAPS).await;
    let attach = first.attach(true).await;
    let identity = attach["receiver_id"].as_str().unwrap();
    assert!(uuid::Uuid::parse_str(identity).is_ok());
    assert_eq!(attach["attempt"], 1);
    drop(first);
    assert_eq!(next(&display).await["type"], "reconnecting");
    assert_eq!(display.phase(), "reconnecting");

    for attempt in [2, 3] {
        let mut source = Source::accept(&listener, CAPS).await;
        let again = source.attach(true).await;
        assert_eq!(again["receiver_id"], identity);
        assert_eq!(again["attempt"], attempt);
        source.write(snapshot()).await;
        source.write(frame(u64::MAX)).await;
        let first = next(&display).await;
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
        let changed = next(&display).await;
        assert_ne!(first["stream_id"], changed["stream_id"]);
        if attempt == 2 {
            drop(source);
            assert_eq!(next(&display).await["type"], "reconnecting");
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
    assert!(display.next().await.is_none());
}

#[tokio::test]
async fn legacy_source_has_no_resume_or_extension_feedback_fields_and_can_end_the_session() {
    let (_dir, listener, display, driver) = setup();
    let task = tokio::spawn(driver.run());
    let mut source = Source::accept(&listener, &[SOURCE, "video.qos"]).await;
    assert_eq!(
        source.attach(false).await,
        json!({"version":1,"type":"display.extension.attach","offer":OFFER})
    );
    source.write(snapshot()).await;
    source.write(frame(7)).await;
    display.painted(next(&display).await["ticket"].as_u64().unwrap());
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
async fn source_capability_required_and_cancel_interrupts_a_silent_handshake() {
    let (_dir, listener, _display, driver) = setup();
    let task = tokio::spawn(driver.run());
    let _source = Source::accept(
        &listener,
        &["platform.macos", "native.h264", "desktop.start"],
    )
    .await;
    assert!(timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap());

    let (_dir, listener, display, driver) = setup();
    let task = tokio::spawn(driver.run());
    let _socket = listener.accept().await.unwrap();
    display.close(false);
    assert!(!timeout(Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap());
}

#[test]
fn reject_application_snapshots_other_sessions_invalid_sizes_and_unrelated_frames() {
    let mut two = snapshot();
    two["windows"]
        .as_array_mut()
        .unwrap()
        .push(snapshot()["windows"][0].clone());
    assert!(Surface::parse(&two, OFFER).is_err());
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
        assert!(Surface::parse(&msg, OFFER).is_err(), "{path}");
    }
    let surface = Surface::parse(&snapshot(), OFFER).unwrap();
    for (key, change) in [
        ("window_id", json!(1)),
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
    slot.finish("stale", true);
    assert!(slot.status("b").unwrap().is_none());
    assert_eq!(slot.status("a").unwrap().unwrap().1, "connecting");
    slot.forget("a");
    assert!(!driver.run().await);
    assert!(slot.reserve("b", OFFER, "unused".into()).is_err());
    slot.finish(&display.label, true);
    assert!(slot.status("b").unwrap().is_none());
    assert!(slot.status("a").is_err());
    assert!(slot.status("a").unwrap().is_none());
    let (_, replacement) = slot.reserve("b", OFFER, "unused".into()).unwrap().unwrap();
    slot.shutdown();
    assert!(!replacement.run().await);
}

#[tokio::test]
async fn exit_while_retrying_releases_even_when_no_snapshot_arrived() {
    let (_dir, listener, display, driver) = setup();
    let task = tokio::spawn(driver.run());
    let mut source = Source::accept(&listener, CAPS).await;
    let attach = source.attach(true).await;
    drop(source);
    assert_eq!(next(&display).await["type"], "reconnecting");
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
