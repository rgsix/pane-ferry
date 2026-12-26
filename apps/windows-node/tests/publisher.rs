//! Actual QUIC and RWP state machine, with a synthetic desktop (no OS capture claim).
use anyhow::{ensure, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use paneferry_backend_windows::{Application, Geometry, Input, Target, VideoFrame, WindowSystem};
use paneferry_network::{
    framing,
    service::{Config, Service},
};
use paneferry_platform::ipc::{self, LocalStream};
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    sync::Semaphore,
};

#[derive(Default)]
struct Observed {
    input: Vec<Input>,
    attached: usize,
    detached: usize,
    dead: bool,
    fps: u32,
    launches: Vec<bool>,
    pending_once: bool,
    frame_gate: Option<Arc<tokio::sync::Notify>>,
    frame_requested: bool,
}
static OBSERVED: OnceLock<Mutex<Observed>> = OnceLock::new();
fn observed() -> &'static Mutex<Observed> {
    OBSERVED.get_or_init(Default::default)
}
struct Fixture {
    attached: bool,
    next: usize,
    frames: Vec<Vec<u8>>,
}
fn target() -> Target {
    Target {
        monitor: None,
        id: "win-fixture".into(),
        handle: 1,
        pid: 123,
        started: 42,
        generation: 7,
        name: "Windows fixture".into(),
        application_key: "exe-fixture".into(),
        auto_connectable: true,
    }
}
impl WindowSystem for Fixture {
    fn monitors(&mut self) -> Result<Vec<paneferry_backend_windows::Monitor>> {
        Ok(vec![paneferry_backend_windows::Monitor {
            id: "monitor-fixture".into(),
            name: "Fixture display".into(),
            width: 640,
            height: 480,
            primary: true,
        }])
    }
    fn monitor_target(&mut self, id: &str) -> Result<Target> {
        ensure!(id == "monitor-fixture", "desktop_monitor_unavailable");
        let mut t = target();
        t.id = id.into();
        t.monitor = Some(id.into());
        t.auto_connectable = false;
        Ok(t)
    }
    fn applications(&mut self) -> Result<Vec<Application>> {
        Ok(vec![Application {
            id: "exe-fixture".into(),
            name: "Installed fixture".into(),
            description: "Fixture".into(),
            unavailable_reason: None,
        }])
    }
    fn launch_application(&mut self, id: &str, start: bool) -> Result<Target> {
        ensure!(id == "exe-fixture", "app_not_approved");
        let mut observed = observed().lock().unwrap();
        observed.launches.push(start);
        if observed.pending_once {
            observed.pending_once = false;
            anyhow::bail!("application_window_pending");
        }
        Ok(target())
    }
    fn windows(&mut self) -> Result<Vec<Target>> {
        let mut utility = target();
        utility.id = "win-utility".into();
        utility.auto_connectable = false;
        Ok(vec![target(), utility])
    }
    fn geometry(&mut self, t: &Target) -> Result<Geometry> {
        ensure!(
            !observed().lock().unwrap().dead && t.started == 42,
            "session_exited"
        );
        Ok(Geometry {
            content_revision: 0,
            title: "Windows fixture".into(),
            width: 640,
            height: 480,
            visible: true,
        })
    }
    fn attach(&mut self, t: &Target, fps: u32) -> Result<()> {
        self.geometry(t)?;
        self.attached = true;
        self.next = 0;
        observed().lock().unwrap().attached += 1;
        observed().lock().unwrap().fps = fps;
        Ok(())
    }
    fn set_video_fps(&mut self, fps: u32) -> Result<()> {
        observed().lock().unwrap().fps = fps;
        Ok(())
    }
    fn keyframe(&mut self, _target: &Target) -> Result<()> {
        Ok(())
    }
    fn frame(&mut self, _: &Target) -> Result<Option<VideoFrame>> {
        if !self.attached || self.next >= self.frames.len() {
            return Ok(None);
        }
        let n = self.next;
        self.next += 1;
        Ok(Some(VideoFrame {
            content_revision: 0,
            data: self.frames[n].clone(),
            width: 640,
            height: 480,
            stream_id: 1,
            key_frame: n == 0,
        }))
    }
    fn begin_frame(&mut self, target: &Target) -> Result<paneferry_backend_windows::FrameTask> {
        let result = self.frame(target);
        let gate = {
            let mut o = observed().lock().unwrap();
            o.frame_requested = true;
            o.frame_gate.clone()
        };
        Ok(Box::pin(async move {
            if let Some(gate) = gate {
                gate.notified().await;
            }
            result
        }))
    }
    fn input(&mut self, t: &Target, input: Input) -> Result<()> {
        self.geometry(t)?;
        if t.monitor.is_some() {
            ensure!(!matches!(input, Input::Close), "desktop_close_unavailable");
            ensure!(
                !matches!(input, Input::Resize { .. }),
                "desktop_geometry_fixed"
            );
        }
        observed().lock().unwrap().input.push(input);
        Ok(())
    }
    fn detach(&mut self) {
        if self.attached {
            observed().lock().unwrap().detached += 1;
            self.attached = false;
        }
    }
}
fn fixture() -> Result<Box<dyn WindowSystem>> {
    let video: Value =
        serde_json::from_str(include_str!("../../../tests/fixtures/native-video.json"))?;
    Ok(Box::new(Fixture {
        attached: false,
        next: 0,
        frames: video["frames"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| STANDARD.decode(v.as_str().unwrap()).unwrap())
            .collect(),
    }))
}
async fn send<W: AsyncWrite + Unpin>(write: &mut W, mut value: Value) {
    value["version"] = json!(1);
    framing::json(write, &value).await.unwrap();
}
async fn read<R: AsyncRead + Unpin>(read: &mut BufReader<R>, kind: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let value = framing::line(read)
                .await
                .unwrap_or_else(|e| panic!("waiting for {kind}: {e}"));
            if value["type"] == kind {
                return value;
            }
        }
    })
    .await
    .unwrap()
}
async fn connect(path: &std::path::Path) -> LocalStream {
    for _ in 0..100 {
        if let Ok(socket) = LocalStream::connect(path).await {
            return socket;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("route did not become available")
}
async fn handshake(
    socket: LocalStream,
) -> (BufReader<impl AsyncRead + Unpin>, impl AsyncWrite + Unpin) {
    let (read, mut write) = socket.into_split();
    let mut read = BufReader::new(read);
    send(&mut write, json!({"type":"hello"})).await;
    let hello = read_value(&mut read).await;
    assert_eq!(hello["type"], "hello");
    assert!(hello["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!("input.key.logical")));
    (read, write)
}
async fn read_value<R: AsyncRead + Unpin>(read: &mut BufReader<R>) -> Value {
    tokio::time::timeout(Duration::from_secs(5), framing::line(read))
        .await
        .unwrap()
        .unwrap()
}
async fn wait_for(mut predicate: impl FnMut() -> bool) {
    for _ in 0..100 {
        if predicate() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(predicate());
}
fn config(root: &std::path::Path, name: &str, publisher: std::path::PathBuf) -> Config {
    Config {
        state: root.join(name),
        publisher,
        listen: "127.0.0.1:0".parse().unwrap(),
        name: name.into(),
        device_id: None,
        bulk_agent: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paired_receivers_single_window_input_disconnect_and_same_session_resume() {
    // Short paths keep Unix sockets within the macOS sockaddr_un limit.
    let root = tempfile::Builder::new()
        .prefix("pfw")
        .tempdir_in(if cfg!(unix) {
            std::path::PathBuf::from("/tmp")
        } else {
            std::env::temp_dir()
        })
        .unwrap();
    let publisher = root.path().join("p.sock");
    let listener = ipc::bind(&publisher).unwrap();
    let source = Service::new(config(root.path(), "source", publisher.clone())).unwrap();
    let state = paneferry_windows::State::new(source.id().into(), true);
    let slots = Arc::new(Semaphore::new(16));
    let worker = tokio::spawn(paneferry_windows::serve(
        listener,
        state.clone(),
        false,
        fixture,
        slots.clone(),
    ));
    let source_task = tokio::spawn(source.clone().run());
    let receiver = Service::new(config(
        root.path(),
        "receiver",
        root.path().join("unused.sock"),
    ))
    .unwrap();
    let receiver_task = tokio::spawn(receiver.clone().run());
    receiver
        .pair(
            &source.invite().await.unwrap(),
            &source.address().to_string(),
        )
        .await
        .unwrap();
    let route = root
        .path()
        .join("receiver")
        .join(format!("r-{}.sock", source.id()));
    let (mut info_in, mut info_out) = handshake(connect(&route).await).await;
    send(&mut info_out, json!({"type":"node.info"})).await;
    let info = read_value(&mut info_in).await;
    assert_eq!(info["display_extension_receive"], true);
    assert_ne!(info["display_extension_source"], true);
    drop((info_in, info_out));
    let display = paneferry_transport::display_extension_peer(&paneferry_transport::Target {
        socket: route.clone(),
    })
    .await
    .unwrap();
    assert!(display.receive && !display.source && display.offer.is_none());
    let (mut rd, mut wr) = handshake(connect(&route).await).await;
    send(&mut wr, json!({"type":"sharing.set","enabled":false})).await;
    // QUIC rejects local management and closes this connection.
    assert!(
        tokio::time::timeout(Duration::from_secs(5), framing::line(&mut rd))
            .await
            .unwrap()
            .is_err()
    );
    drop((rd, wr));
    let (mut rd, mut wr) = handshake(connect(&route).await).await;
    send(&mut wr, json!({"type":"window.list"})).await;
    let list = read(&mut rd, "window.list").await;
    assert_eq!(list["windows"][0]["id"], "win-fixture");
    // Exercise the same transport decoder used by the Mac takeover planner.
    let windows = paneferry_transport::desktop_windows(&paneferry_transport::Target {
        socket: route.clone(),
    })
    .await
    .unwrap();
    assert_eq!(
        windows.windows[0].application_key.as_deref(),
        Some("exe-fixture")
    );
    assert!(windows.windows[0].auto_connectable);
    assert_eq!(
        windows.windows[1].application_key,
        windows.windows[0].application_key
    );
    assert!(!windows.windows[1].auto_connectable);
    send(&mut wr,json!({"type":"app.launch","app_id":"not-approved","request_id":"bad","backend":"native","attach":false})).await;
    assert_eq!(read(&mut rd, "error").await["code"], "app_not_approved");
    let catalog = paneferry_transport::catalog(&paneferry_transport::Target {
        socket: route.clone(),
    })
    .await
    .unwrap();
    assert_eq!(catalog.apps[0].id, "exe-fixture");
    assert_eq!(catalog.apps[0].source, "desktop");
    assert!(catalog.discovery_error.is_none());
    observed().lock().unwrap().pending_once = true;
    let app_launch = json!({"type":"app.launch","app_id":"exe-fixture","request_id":"installed-request","backend":"native","attach":false});
    send(&mut wr, app_launch.clone()).await;
    assert_eq!(
        read(&mut rd, "error").await["code"],
        "application_window_pending"
    );
    send(&mut wr, json!({"type":"app.launch","app_id":"win-fixture","request_id":"installed-request","backend":"native","attach":false})).await;
    assert_eq!(read(&mut rd, "error").await["code"], "request_id_conflict");
    send(&mut wr, app_launch.clone()).await;
    let app_session = read(&mut rd, "session.started").await["session_id"].clone();
    send(&mut wr, app_launch).await;
    assert_eq!(
        read(&mut rd, "session.started").await["session_id"],
        app_session
    );
    assert_eq!(observed().lock().unwrap().launches, [true, false]);
    let launch = json!({"type":"app.launch","app_id":"win-fixture","request_id":"request-1","backend":"native","attach":false});
    send(&mut wr, launch.clone()).await;
    let started = read(&mut rd, "session.started").await;
    let session = started["session_id"].as_str().unwrap().to_owned();
    send(&mut wr, launch).await;
    assert_eq!(
        read(&mut rd, "session.started").await["session_id"],
        session
    );
    send(
        &mut wr,
        json!({"type":"video.enable","codec":"h264","max_fps":60,"feedback":true}),
    )
    .await;
    assert_eq!(read(&mut rd, "video.ready").await["max_fps"], 60);
    send(
        &mut wr,
        json!({"type":"session.resume","session_id":session}),
    )
    .await;
    let snapshot = read(&mut rd, "session.snapshot").await;
    assert_eq!(snapshot["windows"][0]["window_id"], 1);
    assert_eq!(observed().lock().unwrap().fps, 60);
    let frame = read(&mut rd, "frame").await;
    assert_eq!(frame["key_frame"], true);
    assert!(frame["frame_id"].as_u64().unwrap() > 0);
    send(
        &mut wr,
        json!({"type":"video.feedback","frame_id":frame["frame_id"],"timing":{"queue_us":0,"decode_us":0,"present_us":0,"feedback_wait_us":0}}),
    )
    .await;
    assert_eq!(
        frame["geometry_revision"],
        snapshot["windows"][0]["geometry_revision"]
    );
    let pframe = read(&mut rd, "frame").await;
    assert_eq!(pframe["key_frame"], false);
    assert!(pframe["seq"].as_u64() > frame["seq"].as_u64());
    // Hold capture indefinitely: input must complete before we release it.
    let gate = Arc::new(tokio::sync::Notify::new());
    {
        let mut o = observed().lock().unwrap();
        o.frame_gate = Some(gate.clone());
        o.frame_requested = false;
    }
    wait_for(|| observed().lock().unwrap().frame_requested).await;
    // Cross several fairness bursts while capture is blocked indefinitely.
    // A single event missed the old deadlock after the eighth request.
    for x in 0..32 {
        send(
            &mut wr,
            json!({"type":"input.pointer","window_id":1,"x":x,"y":10,"button":0,"pressed":false}),
        )
        .await;
    }
    send(
        &mut wr,
        json!({"type":"input.text.commit","window_id":1,"text":"capture-is-busy"}),
    )
    .await;
    let input_result = tokio::time::timeout(Duration::from_millis(500), async {
        loop {
            if observed().lock().unwrap().input.last()
                == Some(&Input::Text("capture-is-busy".into()))
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
    {
        let mut o = observed().lock().unwrap();
        o.frame_gate = None;
        o.input.clear();
    }
    gate.notify_one();
    input_result.expect("input waited for capture");
    send(&mut wr, json!({"type":"video.configure","max_fps":30})).await;
    wait_for(|| observed().lock().unwrap().fps == 30).await;
    send(&mut wr, json!({"type":"video.configure","max_fps":60})).await;
    wait_for(|| observed().lock().unwrap().fps == 60).await;
    let (mut second_read, mut second_write) = handshake(connect(&route).await).await;
    send(
        &mut second_write,
        json!({"type":"video.enable","codec":"h264"}),
    )
    .await;
    read(&mut second_read, "video.ready").await;
    send(
        &mut second_write,
        json!({"type":"session.resume","session_id":session}),
    )
    .await;
    assert_eq!(
        read(&mut second_read, "error").await["code"],
        "session_controlled"
    );
    // Both receiver dialects, plus committed Chinese and a supplementary character.
    send(
        &mut wr,
        json!({"type":"input.key","window_id":1,"keysym":65507,"pressed":true}),
    )
    .await;
    send(
        &mut wr,
        json!({"type":"input.key.logical","window_id":1,"key":"Control_L","pressed":false}),
    )
    .await;
    send(
        &mut wr,
        json!({"type":"input.text.commit","window_id":1,"text":"中文输入🙂"}),
    )
    .await;
    send(
        &mut wr,
        json!({"type":"input.pointer","window_id":1,"x":12,"y":34,"button":1,"pressed":true}),
    )
    .await;
    send(
        &mut wr,
        json!({"type":"input.key","window_id":99,"keysym":65,"pressed":true}),
    )
    .await;
    assert_eq!(read(&mut rd, "error").await["code"], "window_unavailable");
    send(
        &mut wr,
        json!({"type":"input.text.commit","window_id":1,"text":"bad","command":"cmd.exe"}),
    )
    .await;
    assert_eq!(read(&mut rd, "error").await["code"], "invalid_request");
    wait_for(|| observed().lock().unwrap().input.len() == 4).await;
    assert!(observed()
        .lock()
        .unwrap()
        .input
        .contains(&Input::Text("中文输入🙂".into())));
    assert_eq!(
        observed().lock().unwrap().input[0],
        Input::Key {
            virtual_key: 0xa2,
            pressed: true
        }
    );
    // Abrupt socket loss releases the controller without ending the source application.
    wr.shutdown().await.unwrap();
    drop((rd, wr));
    wait_for(|| observed().lock().unwrap().detached == 1).await;
    send(
        &mut second_write,
        json!({"type":"session.resume","session_id":session}),
    )
    .await;
    assert_eq!(
        read(&mut second_read, "session.snapshot").await["session_id"],
        session
    );
    assert_eq!(read(&mut second_read, "frame").await["key_frame"], true);
    assert_eq!(observed().lock().unwrap().input.len(), 4); // No replay after reconnect.
    let endpoint = paneferry_transport::Target {
        socket: route.clone(),
    };
    let monitors = paneferry_transport::desktop_monitors(&endpoint)
        .await
        .unwrap();
    assert_eq!(monitors.monitors[0].id, "monitor-fixture");
    let desktop =
        paneferry_transport::start_desktop(&endpoint, "monitor-fixture", "desktop-request")
            .await
            .unwrap();
    let retry = paneferry_transport::start_desktop(&endpoint, "monitor-fixture", "desktop-request")
        .await
        .unwrap();
    assert_eq!(desktop.session_id, retry.session_id);
    assert!(
        paneferry_transport::start_desktop(&endpoint, "win-fixture", "bad-monitor")
            .await
            .is_err()
    );
    let (mut desktop_read, mut desktop_write) = handshake(connect(&route).await).await;
    send(&mut desktop_write, json!({"type":"app.launch","app_id":"win-fixture","request_id":"desktop-request","backend":"native","attach":false})).await;
    assert_eq!(
        read(&mut desktop_read, "error").await["code"],
        "request_id_conflict"
    );
    send(
        &mut desktop_write,
        json!({"type":"video.enable","codec":"h264"}),
    )
    .await;
    read(&mut desktop_read, "video.ready").await;
    send(
        &mut desktop_write,
        json!({"type":"session.resume","session_id":desktop.session_id}),
    )
    .await;
    let snapshot = read(&mut desktop_read, "session.snapshot").await;
    assert_eq!(snapshot["windows"][0]["surface_type"], "desktop");
    assert_eq!(snapshot["windows"][0]["role"], "desktop");
    send(
        &mut desktop_write,
        json!({"type":"window.close.request","window_id":1}),
    )
    .await;
    assert_eq!(
        read(&mut desktop_read, "error").await["code"],
        "desktop_close_unavailable"
    );
    send(
        &mut desktop_write,
        json!({"type":"window.configure","window_id":1,"width":800,"height":600}),
    )
    .await;
    assert_eq!(
        read(&mut desktop_read, "error").await["code"],
        "desktop_geometry_fixed"
    );
    send(&mut desktop_write, json!({"type":"session.list"})).await;
    let sessions = read(&mut desktop_read, "session.list").await;
    let screen = sessions["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["session_id"] == desktop.session_id)
        .unwrap();
    assert_eq!(screen["mode"], "desktop");
    assert_eq!(screen["monitor_id"], "monitor-fixture");
    send(&mut desktop_write, json!({"type":"session.detach"})).await;
    drop((desktop_read, desktop_write));
    let resumed =
        paneferry_transport::start_desktop(&endpoint, "monitor-fixture", "desktop-request-next")
            .await
            .unwrap();
    assert_eq!(desktop.session_id, resumed.session_id);
    observed().lock().unwrap().dead = true;
    assert_eq!(
        read(&mut second_read, "session.exited").await["session_id"],
        session
    );
    drop((second_read, second_write));
    // Neither an idle, handshaken client nor a peer waiting for its first
    // hello has a capture deadline to notice shutdown.
    let idle = handshake(connect(&publisher).await).await;
    let silent = connect(&publisher).await;
    wait_for(|| slots.available_permits() <= 14).await;
    state.lock().unwrap().stop();
    let _ = tokio::time::timeout(Duration::from_secs(2), slots.acquire_many_owned(16))
        .await
        .unwrap();
    drop((idle, silent));
    worker.abort();
    source_task.abort();
    receiver_task.abort();
}
