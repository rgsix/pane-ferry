//! Only the publisher IPC endpoint is a fixture. Both endpoints run the
//! production QUIC/TLS, invitation, control watermark and media stack.
use anyhow::{ensure, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use paneferry_audio::{LOW_LATENCY_SAMPLES, MAX_PACKET, RATE, SAMPLES};
use paneferry_mobile::{
    AudioCallback, AudioMode, LaunchMode, MobileClient, OpenWindowRequest, SessionCallback,
    WindowTarget,
};
use paneferry_network::{
    framing::{self, LocalMessage},
    service::{Config, Service},
};
use paneferry_platform::ipc::{bind, LocalStream};
use paneferry_protocol::{
    LOCAL_BINARY_FRAME_CAPABILITY, LOCAL_BINARY_FRAME_ENABLE, LOCAL_BINARY_FRAME_READY,
};
use serde_json::{json, Value};
use std::{
    sync::{mpsc, Arc},
    time::Duration,
};
use tokio::{
    io::BufReader,
    runtime::{Builder, Runtime},
    sync::mpsc as asynchronous,
};

const WAIT: Duration = Duration::from_secs(6);
// Two 32x24 black frames produced by x264, baseline, without encoder SEI.
const IDR: &[u8] = &[
    0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x0a, 0xd9, 0x09, 0x7e, 0x5c, 0x04, 0x40, 0, 0, 3, 0, 0x40, 0, 0,
    0x0f, 3, 0xc4, 0x89, 0x92, 0, 0, 0, 1, 0x68, 0xcb, 0x83, 0xcb, 0x20, 0, 0, 1, 0x65, 0x88, 0x84,
    0x0a, 0xf2, 0x62, 0x80, 0, 0xa7, 0xbc, 0x9d, 0x75, 0xe0,
];
const P: &[u8] = &[0, 0, 0, 1, 0x41, 0x9a, 0x38, 0x13, 0xe5, 0x80];
const FULL: &[&str] = &[
    "audio.system.opus.v1",
    "audio.takeover.v1",
    "audio.low_latency.v1",
    "native.h264",
    "app.launch_mode",
    "session.resume",
    "session.list",
    "window.list",
    "window.adaptive.v1",
    "window.concurrent.v1",
    "desktop.monitor",
    "video.qos",
    "video.keyframe",
    "input.text.commit",
    "input.key.logical",
    "display.extension.source.v1",
    "display.extension.resume.v1",
    "display.extension.feedback.v1",
    "display.extension.mode.v1",
    "display.extension.touch.v1",
];

struct Publisher {
    enable: Value,
    launch: Option<Value>,
    attach: Value,
    events: asynchronous::UnboundedSender<LocalMessage>,
    requests: mpsc::Receiver<Value>,
    session_id: String,
}

impl Publisher {
    fn audio(&self, mut value: Value) {
        value["version"] = json!(1);
        self.events.send(LocalMessage::Json(value)).unwrap();
    }
    fn audio_ready(&self) {
        self.audio_format("listen", "listen");
    }
    fn audio_format(&self, requested: &str, granted: &str) {
        // A modern host can still grant a 10 ms stream.
        self.audio_format_samples(requested, granted, SAMPLES);
    }
    fn audio_format_samples(&self, requested: &str, granted: &str, samples: usize) {
        assert_eq!(
            self.attach,
            json!({"type":"audio.subscribe","version":1,"mode":requested,"frame_samples":240})
        );
        self.audio(json!({"type":"audio.format","codec":"opus","sample_rate":48000,"channels":2,"frame_samples":samples,
            "mode":granted,"takeover_supported":true}));
        self.audio(json!({"type":"audio.heartbeat"}));
    }
    fn audio_mode(&self, mode: &str) {
        assert_eq!(
            self.expect("audio.mode"),
            json!({"type":"audio.mode","version":1,"mode":mode})
        );
    }
    fn audio_state(&self, mode: &str, reason: Option<&str>) {
        self.audio(json!({"type":"audio.state","mode":mode,"reason":reason}));
    }
    fn legacy_audio_ready(&self) {
        assert_eq!(self.attach, json!({"type":"audio.subscribe","version":1}));
        self.audio(json!({"type":"audio.format","codec":"opus","sample_rate":48000,"channels":2,"frame_samples":480}));
        self.audio(json!({"type":"audio.heartbeat"}));
    }
    fn audio_packet(&self, sequence: u64, packet: &[u8]) {
        self.audio_packet_at(sequence, sequence * 10, packet)
    }
    fn audio_packet_at(&self, sequence: u64, timestamp: u64, packet: &[u8]) {
        self.audio(json!({"type":"audio.frame","sequence":sequence,"timestamp_ms":timestamp,"data":STANDARD.encode(packet)}));
        assert_eq!(
            self.expect("audio.ack"),
            json!({"version":1,"type":"audio.ack","sequence":sequence})
        );
    }
    fn disconnected(&self) {
        assert!(matches!(
            self.requests.recv_timeout(WAIT),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
    }
    fn grant(&self, seq: u64, enabled: bool) {
        self.events
            .send(LocalMessage::Json(json!({
                "version":1, "type":"display.extension.input", "session_id":self.session_id,
                "seq":seq, "allow_input":enabled
            })))
            .unwrap();
    }
    fn expect(&self, kind: &str) -> Value {
        let value = self.requests.recv_timeout(WAIT).expect("publisher request");
        assert_eq!(value["type"], kind);
        assert_eq!(value["version"], 1);
        value
    }
    fn event(&self, mut event: Value) {
        event["session_id"] = json!(self.session_id);
        event["version"] = json!(1);
        event["seq"] = json!(123);
        self.events.send(LocalMessage::Json(event)).unwrap();
    }
    fn frame(&self, id: u64, stream: u64, key: bool, payload: &[u8]) {
        let meta = json!({"version":1,"type":"frame","codec":"h264","window_id":1,
            "session_id":self.session_id,"geometry_revision":1,"width":32,"height":24,
            "encoded_width":32,"encoded_height":24,"stream_id":stream,"seq":321,
            "frame_id":id,"key_frame":key});
        self.events
            .send(LocalMessage::BinaryFrame {
                meta,
                payload: payload.to_vec(),
            })
            .unwrap();
    }
}

async fn serve(socket: LocalStream, caps: &[&str], tx: mpsc::Sender<Publisher>) -> Result<()> {
    let (read, mut write) = socket.into_split();
    let mut read = BufReader::new(read);
    ensure!(framing::line(&mut read).await? == json!({"type":"hello","version":1}));
    let mut caps = caps.to_vec();
    caps.push(LOCAL_BINARY_FRAME_CAPABILITY);
    framing::json(
        &mut write,
        &json!({"version":1,"type":"hello","capabilities":caps,"video_max_fps":48}),
    )
    .await?;
    ensure!(framing::line(&mut read).await?["type"] == LOCAL_BINARY_FRAME_ENABLE);
    framing::json(
        &mut write,
        &json!({"version":1,"type":LOCAL_BINARY_FRAME_READY}),
    )
    .await?;
    let mut enable = Value::Null;
    let mut launch = None;
    loop {
        let request = framing::line(&mut read).await?;
        let mut answer = match request["type"].as_str() {
            Some("app.list") if caps.contains(&"display-only") => {
                json!({"type":"error","code":"sharing_disabled"})
            }
            Some("app.list") => {
                json!({"type":"app.list","apps":[{"id":"editor","name":"Editor","launch_modes":["desktop","isolated"],"argv":["unused"],"icon_png":"invalid"},{"id":"../bad"}]})
            }
            Some("window.list") => {
                json!({"type":"window.list","windows":[{"id":"window-42-100-1","window_id":1}]})
            }
            Some("desktop.list") => json!({"type":"desktop.list","monitors":[{"id":"HDMI-1"}]}),
            Some("session.list") if caps.contains(&"legacy") => {
                json!({"type":"error","code":"unsupported_request"})
            }
            Some("session.list") => {
                json!({"type":"session.list","sessions":[
                    {"session_id":"existing","launch_mode":"isolated","concurrent_window":!caps.contains(&"window.concurrent.v1")},
                    {"session_id":"legacy"}]})
            }
            Some("display.extension.query") => {
                ensure!(request["peer_id"].is_string());
                let mut status = json!({"type":"display.extension.status","offer":"display-1","pending_ms":51000});
                if caps.contains(&"display.extension.touch.v1") {
                    status["allow_input"] = json!(true);
                }
                status
            }
            Some("video.enable") => {
                enable = request;
                json!({"type":"video.ready","codec":"h264"})
            }
            Some("app.launch" | "desktop.start" | "window.attach") => {
                let mut started = json!({"type":"session.started","session_id":"started"});
                if request["type"] == "window.attach" {
                    ensure!(caps.contains(&"window.concurrent.v1"));
                    started["launch_mode"] = json!(if request["isolated"] == true {
                        "isolated"
                    } else {
                        "desktop"
                    });
                } else if let Some(mode) = request.get("launch_mode") {
                    started["launch_mode"] = mode.clone();
                }
                launch = Some(request);
                started
            }
            Some("session.resume" | "display.extension.attach" | "audio.subscribe") => {
                let audio = request["type"] == "audio.subscribe";
                let display = request["type"] == "display.extension.attach";
                let session_id = if audio {
                    String::new()
                } else {
                    request[if display { "offer" } else { "session_id" }]
                        .as_str()
                        .unwrap()
                        .to_owned()
                };
                let mut snapshot = json!({"version":1,"type":"session.snapshot","session_id":session_id,"seq":12,
                    "mode":if display {"extension"} else {"app"},
                    "windows":[{"window_id":1,"width":32,"height":24,"geometry_revision":1,"visible":true,
                    "role":if display {"desktop"} else {"toplevel"}}]});
                if session_id == "existing" && caps.contains(&"window.concurrent.v1") {
                    snapshot["launch_mode"] = json!("isolated");
                }
                if caps.contains(&"bad-extension") {
                    snapshot["mode"] = json!("desktop");
                }
                if display && request["scale"] == 2 {
                    // The publisher chose a different physical resolution. A grant
                    // withdrawn between connections must not survive the redial.
                    let window = &mut snapshot["windows"][0];
                    window["width"] = json!(2400);
                    window["height"] = json!(1440);
                    window["scale"] = json!(2);
                    window["logical_width"] = json!(1200);
                    window["logical_height"] = json!(720);
                    window["input_enabled"] = json!(request["attempt"] != 2);
                }
                let lost = caps.contains(&"lost-snapshot") && request["attempt"] == 1;
                if !lost && !audio {
                    framing::json(&mut write, &snapshot).await?;
                }
                let (events, mut outgoing) = asynchronous::unbounded_channel();
                let (input, requests) = mpsc::channel();
                tx.send(Publisher {
                    enable,
                    launch,
                    attach: request,
                    events,
                    requests,
                    session_id,
                })
                .ok()
                .unwrap();
                if lost {
                    return Ok(());
                }
                let input_loop = async {
                    while let Ok(value) = framing::line(&mut read).await {
                        if input.send(value).is_err() {
                            break;
                        }
                    }
                    Ok(())
                };
                let output_loop = async {
                    while let Some(value) = outgoing.recv().await {
                        match value {
                            LocalMessage::BinaryAudio { .. } => {
                                anyhow::bail!("unexpected binary audio on IPC")
                            }
                            LocalMessage::Json(v) => framing::json(&mut write, &v).await?,
                            LocalMessage::BinaryFrame { meta, payload } => {
                                framing::write_local_binary_frame(&mut write, &meta, &payload)
                                    .await?
                            }
                        }
                    }
                    Ok(())
                };
                return tokio::select! { result = input_loop => result, result = output_loop => result };
            }
            _ => anyhow::bail!("unexpected request"),
        };
        answer["version"] = json!(1);
        framing::json(&mut write, &answer).await?;
    }
}

struct Fixture {
    client: MobileClient,
    source: Arc<Service>,
    publisher: mpsc::Receiver<Publisher>,
    _runtime: Runtime,
    root: tempfile::TempDir,
}

impl Fixture {
    fn new(caps: &'static [&'static str]) -> Result<Self> {
        #[cfg(unix)]
        let root = tempfile::tempdir_in("/tmp")?;
        #[cfg(not(unix))]
        let root = tempfile::tempdir()?;
        let runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let (tx, publisher) = mpsc::channel();
        let source = runtime.block_on(async {
            let path = root.path().join("publisher");
            let listener = bind(&path)?;
            let service = Service::new(Config {
                state: root.path().join("source"),
                publisher: path,
                listen: "127.0.0.1:0".parse()?,
                name: "publisher".into(),
                device_id: None,
                bulk_agent: None,
            })?;
            tokio::spawn(service.clone().run());
            tokio::spawn(async move {
                while let Ok((socket, _)) = listener.accept().await {
                    tokio::spawn(serve(socket, caps, tx.clone()));
                }
            });
            Ok::<_, anyhow::Error>(service)
        })?;
        let client = MobileClient::new(root.path().join("client"), "phone".into())?;
        let paired = client.pair(
            source.address().to_string(),
            runtime.block_on(source.invite())?,
        )?;
        assert_eq!(paired.device_id, source.id());
        assert!(paired.connected);
        Ok(Self {
            client,
            source,
            publisher,
            _runtime: runtime,
            root,
        })
    }
    fn peer(&self) -> String {
        self.source.id().to_owned()
    }
    fn attach(&self) -> Publisher {
        self.publisher.recv_timeout(WAIT).expect("attached")
    }
    fn request(&self, target: WindowTarget) -> OpenWindowRequest {
        OpenWindowRequest {
            peer_id: self.peer(),
            max_fps: 60,
            target,
        }
    }
}

struct Sink(mpsc::Sender<LocalMessage>);
struct Output(mpsc::Receiver<LocalMessage>);

fn callbacks() -> (Arc<Sink>, Output) {
    let (tx, rx) = mpsc::channel();
    (Arc::new(Sink(tx)), Output(rx))
}
impl SessionCallback for Sink {
    fn on_event(&self, event: &Value) {
        let _ = self.0.send(LocalMessage::Json(event.clone()));
    }
    fn on_video_frame(&self, meta: &Value, payload: &[u8]) {
        let _ = self.0.send(LocalMessage::BinaryFrame {
            meta: meta.clone(),
            payload: payload.to_owned(),
        });
    }
}
impl Output {
    fn event(&self, kind: &str) -> Value {
        let LocalMessage::Json(event) = self.0.recv_timeout(WAIT).expect("callback") else {
            panic!("unexpected frame")
        };
        assert_eq!(event["type"], kind);
        event
    }
    fn status(&self, state: &str) -> Value {
        let event = self.event("mobile.state");
        assert_eq!(event["state"], state);
        event
    }
    fn connected(&self, state: &str) -> Value {
        self.event("session.snapshot");
        self.status(state)
    }
    fn frame(&self, id: u64, expected: &[u8]) {
        let LocalMessage::BinaryFrame { meta, payload } =
            self.0.recv_timeout(WAIT).expect("video callback")
        else {
            panic!("expected frame")
        };
        assert_eq!(meta["frame_id"], id);
        assert!(meta.get("data").is_none() && meta.get("png").is_none());
        assert!(payload == expected);
    }
}

#[test]
fn desktop_queries_receive_only_phone_over_the_paired_quic_connection() -> Result<()> {
    use paneferry_transport as transport;
    let f = Fixture::new(FULL)?;
    let phone = f.client.status();
    let id = &phone.device_id;
    let path = f.source.status()["peers"][0]["socket"]
        .as_str()
        .unwrap()
        .into();
    let target = transport::Target { socket: path };
    f._runtime.block_on(async {
        tokio::time::timeout(WAIT, async {
            // Exercise RWN/2 directly first, before the desktop IPC route
            // decorates hello with its local binary framing capability.
            let channel = f.source.open_in_process_channel(id).await?;
            for (kind, expected) in [
                (
                    "hello",
                    json!({"version":1,"type":"hello","capabilities":[
                    "platform.android","display.extension.receive.v1"]}),
                ),
                (
                    "node.info",
                    json!({"version":1,"type":"node.info","device_id":id,"name":phone.name,
                    "platform":"android","publishing_supported":false,"receiving_supported":true,
                    "sharing_enabled":false,"display_extension_source":false,
                    "audio_takeover_active":false,"audio_takeover_supported":false,
                    "display_extension_receive":true,"session_count":0}),
                ),
                (
                    "app.list",
                    json!({"version":1,"type":"error","code":"sharing_disabled"}),
                ),
                (
                    "input.pointer",
                    json!({"version":1,"type":"error","code":"invalid_request"}),
                ),
                (
                    "display.extension.query",
                    json!({"version":1,"type":"display.extension.status",
                    "state":"idle","offer":null}),
                ),
            ] {
                channel.send(&json!({"version":1,"type":kind})).await?;
                let LocalMessage::Json(reply) = channel.recv().await? else {
                    panic!("binary reply")
                };
                assert_eq!(reply, expected);
            }
            // Use the launcher's actual local route, including requests that
            // an in-process sender would reject before writing to the wire.
            let socket = loop {
                if let Ok(socket) = LocalStream::connect(&target.socket).await {
                    break socket;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            };
            let (read, mut write) = socket.into_split();
            let mut read = BufReader::new(read);
            framing::json(&mut write, &json!({"type":"hello","version":1})).await?;
            assert_eq!(framing::line(&mut read).await?["type"], "hello");
            for request in [
                json!({"type":"app.launch","version":1,"app_id":"editor"}),
                json!({"type":"sharing.set","version":1,"enabled":true}),
                json!({"type":"display.extension.query","version":1,"peer_id":id}),
                json!({"type":"display.extension.attach","version":1}),
                json!({"type":"node.info","version":2}),
                json!({"type":"unknown","version":1}),
            ] {
                framing::json(&mut write, &request).await?;
                assert_eq!(
                    framing::line(&mut read).await?,
                    json!({"version":1,"type":"error","code":"invalid_request"})
                );
            }
            framing::json(&mut write, &json!({"type":"node.info","version":1})).await?;
            assert_eq!(framing::line(&mut read).await?["device_id"], *id);
            let peer = transport::display_extension_peer(&target).await?;
            assert!(peer.receive && !peer.source && peer.offer.is_none());
            for error in [
                transport::catalog(&target).await.unwrap_err(),
                transport::desktop_windows(&target).await.unwrap_err(),
                transport::desktop_monitors(&target).await.unwrap_err(),
                transport::sessions(&target).await.unwrap_err(),
            ] {
                assert!(
                    matches!(error, transport::Error::Remote(code) if code == "sharing_disabled")
                );
            }
            Ok::<_, anyhow::Error>(())
        })
        .await?
    })?;
    assert!(f.client.status().peers[0].connected);
    assert!(f.client.list_remote_overview(f.peer())?.concurrent_window);
    Ok(())
}

#[test]
fn display_invitation_poll_needs_a_paired_source_but_no_app_catalog() -> Result<()> {
    let f = Fixture::new(&["display-only", "display.extension.source.v1"])?;
    assert!(f.client.list_remote_overview(f.peer()).is_err());
    let invite = f.client.display_extension_status(&f.peer())?.unwrap();
    assert_eq!(invite.offer.as_deref(), Some("display-1"));
    assert_eq!(invite.pending_ms, Some(51000));
    assert!(!invite.allow_input);
    f.client.revoke_peer(f.peer())?;
    assert!(f.client.display_extension_status(&f.peer()).is_err());
    let legacy = Fixture::new(&["legacy"])?;
    assert!(legacy
        .client
        .display_extension_status(&legacy.peer())?
        .is_none());
    Ok(())
}

#[test]
fn private_identity_pair_update_discovery_restart_and_revoke() -> Result<()> {
    let f = Fixture::new(FULL)?;
    let path = f.root.path().join("client");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o700);
        assert_eq!(
            path.join("identity.json").metadata()?.permissions().mode() & 0o777,
            0o600
        );
    }
    assert!(!path.join("control.sock").exists());
    let status = f.client.status();
    assert_eq!(status.name, "phone");
    assert_eq!(status.peers.len(), 1);
    assert_eq!(
        status.peers[0].fingerprint,
        f.source.status()["fingerprint"]
    );
    let overview = f.client.list_remote_overview(f.peer())?;
    assert_eq!(
        overview.apps,
        vec![json!({"id":"editor","name":"Editor","launch_modes":["desktop","isolated"]})]
    );
    assert_eq!(overview.windows[0]["id"], "window-42-100-1");
    assert_eq!(overview.desktops[0]["id"], "HDMI-1");
    assert_eq!(overview.sessions[0]["session_id"], "existing");
    assert!(overview.concurrent_window);
    assert_eq!(overview.sessions[0]["concurrent_window"], true);
    assert_eq!(overview.sessions[0]["launch_mode"], "isolated");
    assert_eq!(overview.sessions[1]["launch_mode"], "desktop");
    let ext = overview.extension.unwrap();
    assert_eq!(ext.offer.as_deref(), Some("display-1"));
    assert_eq!(ext.pending_ms, Some(51000));
    assert!(ext.allow_input);
    assert!(f.publisher.try_recv().is_err());
    f.client.update_peer_address(f.peer(), "127.0.0.1".into())?;
    let id = f.peer();
    drop(f.client);
    let client = MobileClient::new(path, "renamed".into())?;
    let after = client.status();
    assert_eq!(after.device_id, status.device_id);
    assert_eq!(after.fingerprint, status.fingerprint);
    assert!(!after.peers[0].connected);
    assert_eq!(after.peers[0].address, "127.0.0.1:42424");
    client.update_peer_address(id.clone(), f.source.address().to_string())?;
    assert_eq!(client.list_remote_overview(id.clone())?.apps.len(), 1);
    client.revoke_peer(id.clone())?;
    assert!(client.status().peers.is_empty());
    assert!(client.list_remote_overview(id.clone()).is_err());
    assert!(client.update_peer_address(id, "127.0.0.1".into()).is_err());
    Ok(())
}

#[test]
fn missing_capabilities_degrade_and_unlisted_launch_is_rejected() -> Result<()> {
    let f = Fixture::new(&["legacy", "session.list"])?;
    let overview = f.client.list_remote_overview(f.peer())?;
    assert_eq!(overview.apps.len(), 1);
    assert!(!overview.concurrent_window);
    assert!(!overview.system_audio && !overview.audio_takeover);
    assert!(overview.apps[0].get("launch_modes").is_none());
    assert!(
        overview.sessions.is_empty()
            && overview.windows.is_empty()
            && overview.desktops.is_empty()
            && overview.extension.is_none()
    );
    for target in [
        WindowTarget::LaunchApp {
            app_id: "arbitrary".into(),
            launch_mode: LaunchMode::Auto,
        },
        WindowTarget::LaunchApp {
            app_id: "../bin".into(),
            launch_mode: LaunchMode::Auto,
        },
        WindowTarget::ResumeSession {
            session_id: "existing".into(),
        },
    ] {
        assert!(f
            .client
            .open_window_session(f.request(target), callbacks().0)
            .is_err());
    }
    assert!(f
        .client
        .open_display_extension(f.peer(), "display-1".into(), callbacks().0)
        .is_err());
    assert!(f.publisher.try_recv().is_err());
    Ok(())
}

#[test]
fn concurrent_attach_resumes_once_and_host_reclaim_ends_input_over_quic() -> Result<()> {
    let f = Fixture::new(FULL)?;
    let attach = |id: &str| {
        f.request(WindowTarget::AttachWindow {
            id: id.into(),
            isolated: true,
        })
    };
    // Neither a listed app nor the numeric window identifier is a window catalog ID.
    for bad in ["editor", "1"] {
        let error = f
            .client
            .open_window_session(attach(bad), callbacks().0)
            .err()
            .unwrap();
        assert_eq!(error.to_string(), "window_unavailable");
    }
    let (sink, output) = callbacks();
    let session = f
        .client
        .open_window_session(attach("window-42-100-1"), sink)?;
    let first = f.attach();
    let request = first.launch.as_ref().unwrap();
    uuid::Uuid::parse_str(request["request_id"].as_str().unwrap())?;
    assert_eq!(
        request,
        &json!({"type":"window.attach","version":1,"id":"window-42-100-1",
        "request_id":request["request_id"],"attach":false,"isolated":true})
    );
    assert_eq!(first.attach["type"], "session.resume");
    assert_eq!(output.event("session.snapshot")["launch_mode"], "isolated");
    let state = output.status("connected");
    assert_eq!(state["concurrent_window"], true);
    assert_eq!(state["launch_mode"], "isolated");
    session.focus_window(1)?;
    assert!(first.expect("window.focus").get("activate").is_none());
    session.focus(1, true)?;
    assert_eq!(first.expect("window.focus")["activate"], true);
    drop(first);
    output.status("reconnecting");
    let resumed = f.attach();
    assert!(resumed.launch.is_none());
    assert_eq!(resumed.attach["session_id"], "started");
    let state = output.connected("reconnected");
    assert_eq!(state["concurrent_window"], true);
    assert_eq!(state["launch_mode"], "isolated");
    session.focus_window(1)?;
    assert!(resumed.expect("window.focus").get("activate").is_none());

    // The Mac's local isolation.reclaim sends only session.exited to the controller.
    let copying = session.clone();
    let copy = std::thread::spawn(move || copying.copy_clipboard(1));
    resumed.expect("clipboard.copy");
    resumed.event(json!({"type":"session.exited"}));
    assert_eq!(output.status("stopped")["code"], "session_exited");
    assert!(copy.join().unwrap().is_err());
    assert_eq!(
        session.focus(1, true).unwrap_err().to_string(),
        "session_inactive"
    );
    session.detach()?;
    assert!(output.0.recv_timeout(WAIT).is_err());
    assert!(f.publisher.try_recv().is_err());
    Ok(())
}

#[test]
fn linux_catalog_mode_does_not_grant_concurrent_attachment_or_activation() -> Result<()> {
    let f = Fixture::new(&[
        "native.h264",
        "app.launch_mode",
        "window.list",
        "session.list",
        "session.resume",
    ])?;
    let overview = f.client.list_remote_overview(f.peer())?;
    assert!(!overview.concurrent_window);
    assert_eq!(overview.sessions[0]["concurrent_window"], false);
    let request = f.request(WindowTarget::AttachWindow {
        id: "window-42-100-1".into(),
        isolated: true,
    });
    let error = f
        .client
        .open_window_session(request, callbacks().0)
        .err()
        .unwrap();
    assert_eq!(error.to_string(), "unsupported_capability");
    assert!(f.publisher.try_recv().is_err());

    let (sink, output) = callbacks();
    let session = f.client.open_window_session(
        f.request(WindowTarget::ResumeSession {
            session_id: "existing".into(),
        }),
        sink,
    )?;
    let source = f.attach();
    let state = output.connected("connected");
    assert_eq!(state["launch_mode"], "isolated");
    assert_eq!(state["concurrent_window"], false);
    session.focus(1, true)?;
    assert_eq!(
        source.expect("window.focus"),
        json!({"version":1,"type":"window.focus","window_id":1})
    );
    session.detach()?;
    source.expect("session.detach");
    Ok(())
}

#[test]
fn adaptive_resize_restore_and_legacy_fallback_over_quic() -> Result<()> {
    for (caps, supported) in [
        (FULL, true),
        (&["native.h264", "session.resume"][..], false),
    ] {
        let f = Fixture::new(caps)?;
        let (sink, output) = callbacks();
        let session = f.client.open_window_session(
            f.request(WindowTarget::ResumeSession {
                session_id: "existing".into(),
            }),
            sink,
        )?;
        let source = f.attach();
        assert_eq!(output.connected("connected")["adaptive_window"], supported);
        assert!(session.resize(1, 900, 1440, false, true).is_err());
        session.resize(1, 900, 1440, true, false)?;
        let request = source.expect("window.configure");
        if supported {
            assert_eq!(request["adaptive"], true);
            assert_eq!(request["force"], false);
            for state in [
                "active",
                "paused_local",
                "unsupported_fullscreen",
                "restored",
            ] {
                match state {
                    "unsupported_fullscreen" => {
                        session.resize(1, 900, 1440, true, true)?;
                        assert_eq!(source.expect("window.configure")["force"], true);
                    }
                    "restored" => {
                        session.restore_window(Some(1))?;
                        assert_eq!(source.expect("window.restore")["window_id"], 1);
                    }
                    _ => (),
                }
                source.event(json!({"type":"window.adaptive.state","state":state,"window_id":1}));
                let change = output.event("window.adaptive.state");
                assert_eq!(change["window_id"], 1);
                assert_eq!(change["state"], state);
                assert_eq!(change["session_id"], "existing");
            }
            session.restore_window(None)?;
            assert!(source.expect("window.restore").get("window_id").is_none());
        } else {
            assert_eq!(
                request,
                json!({"version":1,"type":"window.configure","window_id":1,"width":900,"height":1440})
            );
            assert_eq!(
                session.restore_window(None).unwrap_err().to_string(),
                "unsupported_capability"
            );
        }
        session.detach()?;
        source.expect("session.detach");
    }
    Ok(())
}

#[test]
fn launch_decode_input_copy_reconnect_and_detach_preserve_session() -> Result<()> {
    let f = Fixture::new(FULL)?;
    let (sink, output) = callbacks();
    let request = f.request(WindowTarget::LaunchApp {
        app_id: "editor".into(),
        launch_mode: LaunchMode::Desktop,
    });
    let session = f.client.open_window_session(request, sink)?;
    let publisher = f.attach();
    assert_eq!(
        output.connected("connected")["clipboard_remote_only"],
        false
    );
    assert_eq!(
        publisher.enable,
        json!({"version":1,"type":"video.enable","codec":"h264","max_fps":48,"feedback":true})
    );
    let launch = publisher.launch.as_ref().unwrap();
    assert_eq!(launch["app_id"], "editor");
    assert_eq!(launch["launch_mode"], "desktop");
    assert_eq!(launch["attach"], false);
    assert_eq!(publisher.attach["session_id"], "started");

    // Key flag alone does not make a slice independently decodable.
    publisher.frame(1, 7, true, &IDR[35..]);
    publisher.expect("video.keyframe");
    publisher.frame(2, 7, true, IDR);
    output.frame(2, IDR);
    session.ack_frame(999)?;
    session.ack_frame(2)?;
    session.ack_frame(2)?;
    assert_eq!(publisher.expect("video.feedback")["frame_id"], 2);
    publisher.frame(3, 7, false, P);
    output.frame(3, P);
    publisher.frame(4, 8, false, P);
    publisher.expect("video.keyframe");
    publisher.frame(5, 8, true, IDR);
    output.frame(5, IDR);
    session.request_keyframe(1)?;
    publisher.expect("video.keyframe");

    assert!(session.commit_text(1, "").is_err());
    assert!(session.commit_text(1, "a\0b").is_err());
    assert!(session.paste_clipboard(1, &"字".repeat(2731)).is_err());
    assert!(session.configure_window(1, 4096, 2048).is_err());
    assert!(session.configure_window(1, 4097, 1).is_err());
    assert!(session.send_pointer(1, 0, 0, 8, true).is_err());
    assert!(session.focus_window(2).is_err());
    session.send_pointer(1, 4, 3, 1, true)?;
    session.send_key(1, 0xff0d, "Return", true)?;
    session.commit_text(1, "文本")?;
    session.configure_window(1, 640, 480)?;
    session.focus_window(1)?;
    session.paste_clipboard(1, "sample")?;
    assert_eq!(publisher.expect("input.pointer")["x"], 4);
    assert!(publisher.expect("input.key.logical")["key"] == "Return");
    assert!(publisher.expect("input.text.commit")["text"] == "文本");
    assert_eq!(publisher.expect("window.configure")["width"], 640);
    publisher.expect("window.focus");
    assert!(publisher.expect("clipboard.paste")["text"] == "sample");
    let copying = session.clone();
    let copy = std::thread::spawn(move || copying.copy_clipboard(1));
    let request = publisher.expect("clipboard.copy");
    for (id, window, text) in [
        (json!("wrong"), 1, "ignored"),
        (request["request_id"].clone(), 2, "ignored"),
        (request["request_id"].clone(), 1, "selected"),
    ] {
        publisher
            .event(json!({"type":"clipboard.data","window_id":window,"request_id":id,"text":text}));
    }
    assert!(copy.join().unwrap()? == "selected");

    // An unfinished copy must fail on disconnect instead of being replayed.
    let copying = session.clone();
    let copy = std::thread::spawn(move || copying.copy_clipboard(1));
    publisher.expect("clipboard.copy");
    drop(publisher);
    output.status("reconnecting");
    assert!(copy.join().unwrap().is_err());
    let resumed = f.attach();
    assert_eq!(
        output.connected("reconnected")["clipboard_remote_only"],
        false
    );
    assert!(resumed.launch.is_none());
    assert_eq!(resumed.attach["session_id"], "started");
    resumed.frame(1, 7, true, IDR);
    output.frame(1, IDR);

    resumed.event(json!({"type":"window.destroyed","window_id":1}));
    output.event("window.destroyed");
    assert!(session.focus_window(1).is_err());
    session.detach()?;
    resumed.expect("session.detach");
    output.status("stopped");
    assert!(resumed.requests.recv_timeout(WAIT).is_err());
    assert!(session.send_key(1, 0xff0d, "Return", false).is_err());
    Ok(())
}

#[test]
fn desktop_resume_uses_legacy_key_and_respects_remote_only_clipboard() -> Result<()> {
    let f = Fixture::new(&[
        "native.h264",
        "session.resume",
        "desktop.list",
        "desktop.start",
        "clipboard.remote-only",
    ])?;
    for target in [
        WindowTarget::LaunchDesktop {
            monitor_id: "HDMI-1".into(),
        },
        WindowTarget::ResumeSession {
            session_id: "existing".into(),
        },
    ] {
        let mut request = f.request(target);
        request.max_fps = 30;
        let (sink, output) = callbacks();
        let session = f.client.open_window_session(request, sink)?;
        assert_eq!(output.connected("connected")["clipboard_remote_only"], true);
        let publisher = f.attach();
        assert_eq!(publisher.enable["max_fps"], 30);
        assert!(publisher.enable.get("feedback").is_none());
        if let Some(launch) = &publisher.launch {
            assert_eq!(launch["type"], "desktop.start");
            assert_eq!(launch["monitor_id"], "HDMI-1");
            assert_eq!(publisher.attach["session_id"], "started");
        } else {
            assert_eq!(publisher.attach["session_id"], "existing");
        }
        assert!(session.copy_clipboard(1).is_err());
        assert!(session.paste_clipboard(1, "private").is_err());
        session.send_key(1, 0xff0d, "Return", false)?;
        assert!(publisher.expect("input.key")["keysym"] == 0xff0d);
        publisher.event(json!({"type":"error","code":"desktop_locked","message":"unused"}));
        assert_eq!(output.status("stopped")["code"], "desktop_locked");
        assert!(session.focus_window(1).is_err());
    }
    Ok(())
}

#[test]
fn extension_uses_an_authenticated_receiver_and_new_attempt_then_releases() -> Result<()> {
    let f = Fixture::new(FULL)?;
    let (sink, output) = callbacks();
    let offer = f
        .client
        .list_remote_overview(f.peer())?
        .extension
        .unwrap()
        .offer
        .unwrap();
    let session = f.client.open_display_extension(f.peer(), offer, sink)?;
    let first = f.attach();
    output.connected("connected");
    assert_eq!(first.attach["type"], "display.extension.attach");
    assert_eq!(first.attach["offer"], "display-1");
    assert_eq!(first.attach["peer_id"], f.client.status().device_id);
    assert_eq!(first.attach["attempt"], 1);
    assert_eq!(first.attach["width"], 1920);
    assert_eq!(first.attach["height"], 1080);
    assert_eq!(first.attach["scale"], 1);
    assert_eq!(
        session
            .send_pointer(1, 0, 0, 1, true)
            .unwrap_err()
            .to_string(),
        "read_only"
    );
    let receiver = first.attach["receiver_id"].as_str().unwrap().to_owned();
    uuid::Uuid::parse_str(&receiver)?;
    assert_eq!(first.enable["feedback"], true);
    first.frame(42, 1, true, IDR);
    output.frame(42, IDR);
    session.ack_frame(42)?;
    assert_eq!(first.expect("video.feedback")["frame_id"], 42);
    drop(first);
    output.status("reconnecting");
    let second = f.attach();
    output.connected("reconnected");
    assert_eq!(second.attach["receiver_id"], receiver);
    assert_eq!(second.attach["attempt"], 2);
    session.ack_frame(42)?;
    second.frame(1, 1, true, IDR);
    output.frame(1, IDR);
    session.ack_frame(1)?;
    assert_eq!(second.expect("video.feedback")["frame_id"], 1);
    session.release()?;
    let release = second.expect("display.extension.release");
    assert_eq!(release["receiver_id"], receiver);
    assert_eq!(release["offer"], "display-1");
    assert_eq!(release["peer_id"], f.client.status().device_id);
    assert!(release.get("attempt").is_none());
    output.status("stopped");
    Ok(())
}

#[test]
fn extension_legacy_source_omits_resume_and_feedback_and_rejects_wrong_mode() -> Result<()> {
    let f = Fixture::new(&["native.h264", "display.extension.source.v1", "video.qos"])?;
    assert!(
        !f.client
            .list_remote_overview(f.peer())?
            .extension
            .unwrap()
            .allow_input
    );
    let (sink, output) = callbacks();
    let session = f
        .client
        .open_display_extension(f.peer(), DISPLAY_REQUEST.into(), sink)?;
    let publisher = f.attach();
    let window = &output.event("session.snapshot")["windows"][0];
    assert_eq!(window["scale"], 1);
    assert_eq!(window["logical_width"], 32);
    assert_eq!(window["logical_height"], 24);
    assert_eq!(window["input_enabled"], false);
    output.status("connected");
    for key in ["width", "height", "scale"] {
        assert!(publisher.attach.get(key).is_none());
    }
    assert!(session.send_pointer(1, 10, 10, 1, true).is_err());
    assert!(publisher.attach.get("receiver_id").is_none());
    assert!(publisher.attach.get("attempt").is_none());
    assert!(publisher.enable.get("feedback").is_none());
    publisher.frame(1, 1, true, IDR);
    output.frame(1, IDR);
    session.ack_frame(1)?;
    session.release()?;
    assert!(publisher
        .expect("display.extension.release")
        .get("receiver_id")
        .is_none());
    let f = Fixture::new(&[
        "native.h264",
        "display.extension.source.v1",
        "bad-extension",
    ])?;
    assert!(f
        .client
        .open_display_extension(f.peer(), "display-1".into(), callbacks().0)
        .is_err());
    Ok(())
}

const DISPLAY_REQUEST: &str = r#"{"offer":"display-1","width":2560,"height":1600,"scale":2}"#;

#[test]
fn extension_negotiates_physical_pixels_tracks_live_grants_and_resets_on_redial() -> Result<()> {
    let f = Fixture::new(FULL)?;
    let (sink, output) = callbacks();
    let session = f
        .client
        .open_display_extension(f.peer(), DISPLAY_REQUEST.into(), sink)?;
    let first = f.attach();
    let window = &output.event("session.snapshot")["windows"][0];
    assert_eq!(window["width"], 2400);
    assert_eq!(window["height"], 1440);
    assert_eq!(window["scale"], 2);
    assert_eq!(window["logical_width"], 1200);
    assert_eq!(window["logical_height"], 720);
    assert_eq!(window["input_enabled"], true);
    output.status("connected");
    assert_eq!(first.attach["width"], 2560);
    assert_eq!(first.attach["height"], 1600);
    assert_eq!(first.attach["scale"], 2);
    assert!(first.attach.get("allow_input").is_none());
    for (id, x, y, button) in [
        (2, 1, 1, 1),
        (1, -1, 0, 1),
        (1, 2400, 0, 1),
        (1, 0, 1440, 1),
        (1, 0, 0, 8),
    ] {
        assert!(session.send_pointer(id, x, y, button, true).is_err());
    }
    session.send_pointer(1, 2399, 1439, 1, true)?;
    assert_eq!(
        first.expect("input.pointer"),
        json!({"version":1,"type":"input.pointer",
        "window_id":1,"x":2399,"y":1439,"button":1,"pressed":true})
    );
    first.grant(20, false);
    let revoked = output.event("display.extension.input");
    assert_eq!(revoked["allow_input"], false);
    assert!(session.send_pointer(1, 10, 10, 1, false).is_err());
    first.grant(21, true);
    let enabled = output.event("display.extension.input");
    assert_eq!(enabled["allow_input"], true);
    assert!(enabled["seq"].as_u64().unwrap() > revoked["seq"].as_u64().unwrap());
    session.send_pointer(1, 10, 10, 1, false)?; // stale up, not sent
    session.send_pointer(1, 42, 23, 7, true)?;
    assert_eq!(first.expect("input.pointer")["button"], 7);
    drop(first);
    output.status("reconnecting");
    assert!(session.send_pointer(1, 42, 23, 0, false).is_err());
    let second = f.attach();
    assert_eq!(second.attach["attempt"], 2);
    assert_eq!(second.attach["width"], 2560);
    assert_eq!(second.attach["height"], 1600);
    assert_eq!(second.attach["scale"], 2);
    assert_eq!(
        output.event("session.snapshot")["windows"][0]["input_enabled"],
        false
    );
    output.status("reconnected");
    assert!(session.send_pointer(1, 42, 23, 1, true).is_err());
    second.grant(13, true);
    assert_eq!(output.event("display.extension.input")["allow_input"], true);
    session.send_pointer(1, 42, 23, 0, false)?;
    assert_eq!(second.expect("input.pointer")["button"], 0);
    session.release()?;
    second.expect("display.extension.release");
    Ok(())
}

#[test]
fn extension_does_not_trust_a_snapshot_or_event_without_touch_capability() -> Result<()> {
    let f = Fixture::new(&[
        "native.h264",
        "display.extension.source.v1",
        "display.extension.mode.v1",
    ])?;
    let (sink, output) = callbacks();
    let session = f
        .client
        .open_display_extension(f.peer(), DISPLAY_REQUEST.into(), sink)?;
    let publisher = f.attach();
    assert_eq!(
        output.event("session.snapshot")["windows"][0]["input_enabled"],
        false
    );
    output.status("connected");
    publisher.grant(14, true);
    publisher.event(json!({"type":"error","code":"input_unsupported"}));
    output.event("error");
    assert!(session.send_pointer(1, 1, 1, 1, true).is_err());
    session.release()?;
    publisher.expect("display.extension.release");
    Ok(())
}

#[test]
fn extension_rejects_repeated_or_foreign_grants_before_they_can_enable_input() -> Result<()> {
    let f = Fixture::new(FULL)?;
    for (id, seq) in [("display-1", 15), ("other-session", 16)] {
        let (sink, output) = callbacks();
        let session = f
            .client
            .open_display_extension(f.peer(), "display-1".into(), sink)?;
        let publisher = f.attach();
        output.connected("connected");
        publisher.grant(15, false);
        assert_eq!(
            output.event("display.extension.input")["allow_input"],
            false
        );
        publisher
            .events
            .send(LocalMessage::Json(
                json!({"version":1,"type":"display.extension.input",
            "session_id":id,"seq":seq,"allow_input":true}),
            ))
            .unwrap();
        assert_eq!(output.status("stopped")["code"], "invalid_protocol");
        assert!(session.send_pointer(1, 1, 1, 1, true).is_err());
    }
    Ok(())
}

#[test]
fn unsolicited_and_late_clipboard_responses_never_reach_callbacks() -> Result<()> {
    let f = Fixture::new(FULL)?;
    let (sink, output) = callbacks();
    let request = f.request(WindowTarget::ResumeSession {
        session_id: "existing".into(),
    });
    let session = f.client.open_window_session(request, sink)?;
    let publisher = f.attach();
    output.connected("connected");
    let error = session.copy_clipboard(1).unwrap_err();
    assert_eq!(error.to_string(), "clipboard_timeout");
    let copy = publisher.expect("clipboard.copy");
    publisher.event(json!({"type":"clipboard.data","window_id":1,"request_id":copy["request_id"],"text":"late"}));
    publisher.event(json!({"type":"session.exited"}));
    assert_eq!(output.status("stopped")["code"], "session_exited");
    Ok(())
}

#[test]
fn revoked_peer_terminates_active_channel_without_relaunch() -> Result<()> {
    let f = Fixture::new(FULL)?;
    let (sink, output) = callbacks();
    let request = f.request(WindowTarget::ResumeSession {
        session_id: "existing".into(),
    });
    let _session = f.client.open_window_session(request, sink)?;
    let _publisher = f.attach();
    output.connected("connected");
    f.client.revoke_peer(f.peer())?;
    output.status("reconnecting");
    assert_eq!(output.status("stopped")["code"], "unpaired_device");
    Ok(())
}

struct AudioSink {
    events: mpsc::Sender<Value>,
    pcm: mpsc::Sender<Vec<u8>>,
}
impl AudioCallback for AudioSink {
    fn on_event(&self, event: &Value) {
        let _ = self.events.send(event.clone());
    }
    fn on_audio_frame(&self, pcm: &[u8]) {
        let _ = self.pcm.send(pcm.to_vec());
    }
}

fn audio_sink() -> (
    Arc<AudioSink>,
    mpsc::Receiver<Value>,
    mpsc::Receiver<Vec<u8>>,
) {
    let (events, states) = mpsc::channel();
    let (pcm, frames) = mpsc::channel();
    (Arc::new(AudioSink { events, pcm }), states, frames)
}

fn tone() -> Result<Vec<Vec<u8>>> {
    tone_frames(SAMPLES, 4)
}

fn tone_frames(samples: usize, count: usize) -> Result<Vec<Vec<u8>>> {
    let mut encoder = paneferry_audio::encoder()?;
    (0..count)
        .map(|frame| {
            let samples: Vec<_> = (frame * samples..(frame + 1) * samples)
                .flat_map(|i| {
                    let phase = i as f32 * 440.0 * std::f32::consts::TAU / RATE as f32;
                    [phase.sin() * 0.25, phase.cos() * 0.35]
                })
                .collect();
            let mut packet = [0; MAX_PACKET];
            let size = encoder.encode_float(&samples, &mut packet)?;
            Ok(packet[..size].to_vec())
        })
        .collect()
}

// The callback clock deliberately drops expired PCM. Keep feeding fresh,
// individually acknowledged packets until we observe a rendered frame.
// Advance the reference decoder even for muted or skipped playout ticks.
struct ToneStream {
    start: std::time::Instant,
    sequence: u64,
    packets: std::vec::IntoIter<Vec<u8>>,
    decoder: paneferry_audio::Decoder,
}

impl ToneStream {
    const PACKETS_PER_CALLBACK: usize = 4;

    fn new(samples: usize, first: u64) -> Result<Self> {
        Ok(Self {
            start: std::time::Instant::now(),
            sequence: first - 1,
            packets: tone_frames(samples, 4 * Self::PACKETS_PER_CALLBACK)?.into_iter(),
            decoder: paneferry_audio::Decoder::with_frame_samples(samples)?,
        })
    }

    fn send(&mut self, source: &Publisher) -> Result<Vec<i16>> {
        let packet = self.packets.next().expect("tone exhausted");
        self.sequence += 1;
        source.audio_packet_at(
            self.sequence,
            self.start.elapsed().as_millis() as u64,
            &packet,
        );
        let mut decoded = Vec::new();
        self.decoder
            .decode(self.sequence, &packet, false, &mut decoded)?;
        assert!(decoded.iter().any(|s| s.abs() > 0.1));
        Ok(decoded
            .iter()
            .map(|s| (s * 32768.0).round() as i16)
            .collect())
    }

    fn expect_frame(&mut self, source: &Publisher, frames: &mpsc::Receiver<Vec<u8>>) -> Result<()> {
        for _ in 0..Self::PACKETS_PER_CALLBACK {
            let expected = self.send(source)?;
            let pcm = match frames.recv_timeout(Duration::from_millis(100)) {
                Ok(pcm) => pcm,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(error) => return Err(error.into()),
            };
            assert_eq!(pcm.len(), self.decoder.frame_samples() * 4);
            for (sample, bytes) in expected.iter().zip(pcm.as_chunks::<2>().0) {
                assert_eq!(
                    i16::from_le_bytes(*bytes),
                    *sample,
                    "audio frame {}",
                    self.sequence
                );
            }
            return Ok(());
        }
        anyhow::bail!(
            "no PCM after four acknowledged packets ending at {}",
            self.sequence
        )
    }
}

#[test]
fn five_ms_audio_without_takeover_ignores_old_packets_and_acks_while_paused() -> Result<()> {
    let f = Fixture::new(&["audio.system.opus.v1", "audio.low_latency.v1"])?;
    let (sink, states, frames) = audio_sink();
    let request = json!({"peer_id":f.peer(), "mode":"listen", "output":"callback"});
    let handle = f.client.open_audio(request.to_string(), sink)?;
    let source = f.attach();
    assert_eq!(
        source.attach,
        json!({"type":"audio.subscribe","version":1,"frame_samples":240})
    );
    source.audio(json!({"type":"audio.format","codec":"opus","sample_rate":48000,"channels":2,"frame_samples":240}));
    let connected = states.recv_timeout(WAIT)?;
    assert_eq!(connected["state"], "connected");
    assert_eq!(connected["backend"], "callback");
    assert_eq!(connected["frame_samples"], 240);
    assert!(connected.get("buffer_frames").is_none());
    let mut audio = ToneStream::new(LOW_LATENCY_SAMPLES, 7)?;
    audio.expect_frame(&source, &frames)?;
    handle.set_paused(true)?;
    // Same sequence with a different timestamp reaches the mobile decoder.
    // Neither this nor a reordered packet may release credit a second time.
    let duplicate = STANDARD.encode(&tone_frames(LOW_LATENCY_SAMPLES, 1)?[0]);
    for sequence in [audio.sequence, audio.sequence - 1] {
        source.audio(
            json!({"type":"audio.frame","sequence":sequence,"timestamp_ms":8,"data":duplicate}),
        );
    }
    audio.send(&source)?;
    assert!(matches!(
        frames.recv_timeout(Duration::from_millis(30)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    handle.set_paused(false)?;
    audio.expect_frame(&source, &frames)?;
    handle.close();
    assert!(handle.set_paused(true).is_err());
    source.disconnected();
    Ok(())
}

#[test]
fn system_audio_is_opt_in_and_reconnects_on_an_independent_quic_stream() -> Result<()> {
    let f = Fixture::new(FULL)?;
    let overview = f.client.list_remote_overview(f.peer())?;
    assert!(overview.system_audio && overview.audio_takeover);
    assert!(f.publisher.try_recv().is_err());
    let (video, out) = callbacks();
    let window = f.client.open_window_session(
        f.request(WindowTarget::ResumeSession {
            session_id: "existing".into(),
        }),
        video,
    )?;
    let view = f.attach();
    let connected = out.connected("connected");
    assert_eq!(connected["system_audio"], true);
    assert_eq!(connected["audio_takeover"], true);

    let (sink, states, frames) = audio_sink();
    let handle = f.client.open_audio(f.peer(), sink)?;
    let source = f.attach();
    source.audio_ready();
    assert_eq!(states.recv_timeout(WAIT)?["state"], "connected");
    let mut audio = ToneStream::new(SAMPLES, 1)?;
    for _ in 0..4 {
        audio.expect_frame(&source, &frames)?;
    }
    // The source may restart its encoder and sequence after changing outputs.
    drop(source);
    assert_eq!(states.recv_timeout(WAIT)?["state"], "reconnecting");
    let source = f.attach();
    source.audio_ready();
    assert_eq!(states.recv_timeout(WAIT)?["state"], "reconnected");
    ToneStream::new(SAMPLES, 1)?.expect_frame(&source, &frames)?;
    handle.close();
    handle.close();
    assert_eq!(states.recv_timeout(WAIT)?["state"], "stopped");
    source.disconnected();
    assert!(matches!(
        frames.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    view.frame(1, 1, true, IDR);
    out.frame(1, IDR);
    window.detach()?;
    view.expect("session.detach");
    Ok(())
}

#[test]
fn takeover_switches_on_one_quic_stream_and_yields_across_reconnect() -> Result<()> {
    let f = Fixture::new(FULL)?;
    let (sink, states, frames) = audio_sink();
    let request = json!({"peer_id":f.peer(), "mode":"takeover"});
    let handle = f.client.open_audio(request.to_string(), sink)?;
    let source = f.attach();
    source.audio_format("takeover", "takeover");
    let event = |state: &str, mode: &str, reason: Option<&str>| -> Result<()> {
        let mut expected = json!({"type":"mobile.audio","state":state,
            "mode":mode,"takeover_supported":reason != Some("unsupported"),"reason":reason});
        if matches!(state, "connected" | "reconnected") {
            expected["backend"] = json!("callback");
            expected["frame_samples"] = json!(480);
        }
        assert_eq!(states.recv_timeout(WAIT)?, expected);
        Ok(())
    };
    event("connected", "takeover", None)?;
    // Observe playout in every mode with one continuous reference decoder.
    let mut audio = ToneStream::new(SAMPLES, 1)?;
    audio.expect_frame(&source, &frames)?;
    handle.set_audio_mode(AudioMode::Listen)?;
    source.audio_mode("listen");
    source.audio_state("listen", None);
    event("mode_changed", "listen", None)?;
    audio.expect_frame(&source, &frames)?;
    handle.set_audio_mode(AudioMode::Takeover)?;
    source.audio_mode("takeover");
    source.audio_state("takeover", None);
    event("mode_changed", "takeover", None)?;
    audio.expect_frame(&source, &frames)?;
    // A late confirmation of the first tap must not overwrite the second
    // intent if the connection then drops.
    handle.set_audio_mode(AudioMode::Listen)?;
    source.audio_mode("listen");
    handle.set_audio_mode(AudioMode::Takeover)?;
    source.audio_mode("takeover");
    source.audio_state("listen", None);
    source.audio_state("takeover", None);
    event("mode_changed", "listen", None)?;
    event("mode_changed", "takeover", None)?;
    drop(source);
    assert_eq!(states.recv_timeout(WAIT)?["state"], "reconnecting");
    let source = f.attach();
    source.audio_format("takeover", "takeover");
    event("reconnected", "takeover", None)?;
    source.audio_state("listen", Some("local_override"));
    event("mode_changed", "listen", Some("local_override"))?;
    drop(source);
    assert_eq!(states.recv_timeout(WAIT)?["state"], "reconnecting");
    let source = f.attach();
    source.audio_ready();
    event("reconnected", "listen", None)?;
    for reason in ["busy", "reclaimed", "unsupported"] {
        handle.set_audio_mode(AudioMode::Takeover)?;
        source.audio_mode("takeover");
        if reason == "reclaimed" {
            source.audio_state("takeover", None);
            event("mode_changed", "takeover", None)?;
        }
        source.audio_state("listen", Some(reason));
        event("mode_changed", "listen", Some(reason))?;
    }
    ToneStream::new(SAMPLES, 1)?.expect_frame(&source, &frames)?;
    handle.close();
    source.disconnected();
    assert!(handle.set_audio_mode(AudioMode::Listen).is_err());
    Ok(())
}

#[test]
fn legacy_audio_never_receives_mode_fields_or_commands() -> Result<()> {
    let f = Fixture::new(&["audio.system.opus.v1"])?;
    let overview = f.client.list_remote_overview(f.peer())?;
    assert!(overview.system_audio && !overview.audio_takeover);
    for legacy in [true, false] {
        let (sink, states, frames) = audio_sink();
        let request = if legacy {
            f.peer()
        } else {
            json!({"peer_id":f.peer(), "mode":"takeover"}).to_string()
        };
        let handle = f.client.open_audio(request, sink)?;
        let source = f.attach();
        source.legacy_audio_ready();
        let event = states.recv_timeout(WAIT)?;
        assert_eq!(event["mode"], "listen");
        assert_eq!(event["takeover_supported"], false);
        assert_eq!(
            event["reason"],
            if legacy {
                Value::Null
            } else {
                json!("unsupported")
            }
        );
        handle.set_audio_mode(AudioMode::Takeover)?;
        let denied = states.recv_timeout(WAIT)?;
        assert_eq!(denied["state"], "mode_changed");
        assert_eq!(denied["reason"], "unsupported");
        assert_eq!(denied["mode"], "listen");
        ToneStream::new(SAMPLES, 1)?.expect_frame(&source, &frames)?;
        handle.close();
        source.disconnected();
    }
    Ok(())
}

#[test]
fn denied_subscribe_keeps_playing_and_malformed_state_fails_closed() -> Result<()> {
    let f = Fixture::new(FULL)?;
    let (sink, states, frames) = audio_sink();
    for invalid in [
        json!({"peer_id":f.peer(),"mode":"unknown"}),
        json!({"peer_id":f.peer(),"mode":"listen","output":"bogus"}),
        json!({"peer_id":f.peer(),"mode":null}),
        json!({"peer_id":f.peer(),"mode":"listen","extra":true}),
    ] {
        assert!(f
            .client
            .open_audio(invalid.to_string(), sink.clone())
            .is_err());
    }
    let handle = f.client.open_audio(
        json!({"peer_id":f.peer(),"mode":"takeover"}).to_string(),
        sink,
    )?;
    let source = f.attach();
    source.audio_format("takeover", "listen");
    source.audio_state("listen", Some("busy"));
    assert_eq!(states.recv_timeout(WAIT)?["mode"], "listen");
    assert_eq!(states.recv_timeout(WAIT)?["reason"], "busy");
    ToneStream::new(SAMPLES, 1)?.expect_frame(&source, &frames)?;
    source.audio_state("listen", Some("untrusted host message"));
    let stopped = states.recv_timeout(WAIT)?;
    assert_eq!(stopped["code"], "invalid_audio");
    assert!(stopped.get("reason").is_none());
    handle.close();
    source.disconnected();
    Ok(())
}

#[test]
fn audio_bad_format_no_capability_and_cancel_during_handshake() -> Result<()> {
    let legacy = Fixture::new(&[])?;
    let (sink, states, _) = audio_sink();
    let _legacy_handle = legacy.client.open_audio(legacy.peer(), sink)?;
    assert_eq!(states.recv_timeout(WAIT)?["code"], "unsupported_capability");
    assert!(legacy.publisher.try_recv().is_err());

    let f = Fixture::new(FULL)?;
    let (sink, states, frames) = audio_sink();
    let handle = f.client.open_audio(f.peer(), sink)?;
    let source = f.attach();
    source.audio(json!({"type":"audio.format","codec":"opus","sample_rate":48000,"channels":1,"frame_samples":480}));
    assert_eq!(states.recv_timeout(WAIT)?["code"], "invalid_audio");
    source.disconnected();
    handle.close();
    assert!(frames.try_recv().is_err());

    let (sink, states, _) = audio_sink();
    let handle = f.client.open_audio(f.peer(), sink)?;
    let waiting = f.attach();
    drop(handle);
    assert_eq!(states.recv_timeout(WAIT)?["state"], "stopped");
    waiting.disconnected();
    Ok(())
}

#[test]
fn audio_protocol_failure_and_revoke_stop_receiving() -> Result<()> {
    let f = Fixture::new(FULL)?;
    let (sink, states, _) = audio_sink();
    let handle = f.client.open_audio(f.peer(), sink)?;
    let source = f.attach();
    source.audio_ready();
    assert_eq!(states.recv_timeout(WAIT)?["state"], "connected");
    let packets = tone()?;
    source.audio_packet(5, &packets[0]);
    source.audio(json!({"type":"audio.frame","sequence":5,"timestamp_ms":60,"data":STANDARD.encode(&packets[1])}));
    source.audio_packet(6, &packets[1]);
    // A genuinely malformed advancing Opus packet is still fatal.
    source.audio(json!({"type":"audio.frame","sequence":7,"timestamp_ms":70,"data":"Aw=="}));
    assert_eq!(states.recv_timeout(WAIT)?["code"], "invalid_audio");
    source.disconnected();
    handle.close();

    let (sink, states, _) = audio_sink();
    let _handle = f.client.open_audio(f.peer(), sink)?;
    let source = f.attach();
    source.audio_ready();
    assert_eq!(states.recv_timeout(WAIT)?["state"], "connected");
    f.client.revoke_peer(f.peer())?;
    assert_eq!(states.recv_timeout(WAIT)?["state"], "reconnecting");
    assert_eq!(states.recv_timeout(WAIT)?["code"], "unpaired_device");
    source.disconnected();
    Ok(())
}

#[cfg(feature = "host-jni")]
fn host_jni_library() -> Result<std::path::PathBuf> {
    use std::{env, fs, path::PathBuf, time::SystemTime};

    let name = format!(
        "{}paneferry_mobile{}",
        env::consts::DLL_PREFIX,
        env::consts::DLL_SUFFIX
    );
    let exe = env::current_exe()?;
    let mut candidates: Vec<PathBuf> = vec![exe.with_file_name(&name)];
    for var in [
        "LD_LIBRARY_PATH",
        "DYLD_FALLBACK_LIBRARY_PATH",
        "DYLD_LIBRARY_PATH",
    ] {
        if let Some(paths) = env::var_os(var) {
            for dir in env::split_paths(&paths) {
                candidates.push(dir.join(&name));
            }
        }
    }
    // Cargo's per-unit build-dir layout places integration tests at
    // `<profile>/build/<pkg>/<hash>/out/<test>` while the cdylib lives in a
    // sibling unit directory or uplifted under `<profile>/`.
    if let Some(pkg_build_dir) = exe
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
    {
        if let Ok(entries) = fs::read_dir(pkg_build_dir) {
            for entry in entries.flatten() {
                candidates.push(entry.path().join("out").join(&name));
            }
        }
    }
    for ancestor in exe.ancestors().skip(1).take(5) {
        candidates.push(ancestor.join(&name));
        candidates.push(ancestor.join("deps").join(&name));
    }
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for path in candidates {
        if let Ok(meta) = fs::metadata(&path) {
            if meta.is_file() {
                let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                if best.as_ref().is_none_or(|(prev, _)| mtime > *prev) {
                    best = Some((mtime, path));
                }
            }
        }
    }
    best.map(|(_, path)| path).ok_or_else(|| {
        anyhow::anyhow!(
            "missing host-jni library {name} near {}; run `cargo build -p paneferry-mobile-core --lib --features host-jni`",
            exe.display()
        )
    })
}

// A host JVM exercises the real symbol lookup, GlobalRef, local frames,
// callbacks into Java and reentrant acknowledgements back into Rust.
#[cfg(feature = "host-jni")]
#[test]
fn jvm_calls_every_export_over_quic() -> Result<()> {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let f = Fixture::new(FULL)?;
    let legacy = Fixture::new(&[
        "native.h264",
        "window.list",
        "session.resume",
        "audio.system.opus.v1",
    ])?;
    let lib = host_jni_library()?;
    let mut java = Command::new("java")
        .arg("-Xcheck:jni")
        .arg("tests/NativeBridge.java")
        .arg(lib)
        .arg(f.root.path().join("jvm"))
        .arg(f.peer())
        .arg(legacy.peer())
        .stdin(Stdio::piped())
        .spawn()?;
    let mut input = java.stdin.take().unwrap();
    for server in [&f, &legacy] {
        let pair =
            json!({"op":"pair","invitation":server._runtime.block_on(server.source.invite())?});
        writeln!(input, "{pair}")?;
    }
    drop(input);
    let packets = tone()?;
    let old_audio = legacy.attach();
    old_audio.legacy_audio_ready();
    old_audio.audio_packet(1, &packets[0]);
    old_audio.disconnected();
    let audio = f.attach();
    let packets = tone_frames(LOW_LATENCY_SAMPLES, 4)?;
    audio.audio_format_samples("takeover", "takeover", LOW_LATENCY_SAMPLES);
    audio.audio_packet_at(10, 5, &packets[0]);
    audio.audio_mode("listen");
    for sequence in [10, 9] {
        audio.audio(json!({"type":"audio.frame","sequence":sequence,"timestamp_ms":7,"data":STANDARD.encode(&packets[0])}));
    }
    // Java paused before sending listen. Credit must still arrive.
    audio.audio_packet_at(11, 10, &packets[1]);
    audio.audio_state("listen", None);
    audio.audio_mode("takeover");
    audio.audio_state("takeover", None);
    audio.audio_packet_at(12, 60, &packets[2]);
    audio.audio_state("listen", Some("local_override"));
    audio.audio_mode("takeover");
    audio.audio_state("listen", Some("busy"));
    audio.audio_mode("takeover");
    audio.audio_state("takeover", None);
    audio.audio_state("listen", Some("reclaimed"));
    let publisher = f.attach();
    audio.audio(json!({"type":"error","code":"audio_unavailable"}));
    audio.disconnected();
    let restarted = f.attach();
    restarted.audio_ready();
    restarted.disconnected();
    assert!(publisher.expect("window.focus").get("activate").is_none());
    let resize = publisher.expect("window.configure");
    assert_eq!(resize["adaptive"], true);
    assert_eq!(resize["force"], true);
    publisher.event(json!({"type":"window.adaptive.state","window_id":1,"state":"paused_local"}));
    assert_eq!(publisher.expect("window.restore")["window_id"], 1);
    assert!(publisher
        .expect("window.restore")
        .get("window_id")
        .is_none());
    for id in 1..=64 {
        publisher.frame(id, 1, true, IDR);
        assert_eq!(publisher.expect("video.feedback")["frame_id"], id);
    }
    publisher.expect("session.detach");
    let display = f.attach();
    assert_eq!(display.attach["scale"], 1);
    display.expect("display.extension.release");
    let touch = f.attach();
    assert_eq!(touch.attach["scale"], 2);
    assert_eq!(touch.attach["width"], 2560);
    assert_eq!(touch.attach["height"], 1600);
    assert_eq!(
        touch.expect("input.pointer"),
        json!({"version":1,"type":"input.pointer",
        "window_id":1,"x":2000,"y":800,"button":1,"pressed":true})
    );
    touch.grant(20, false);
    touch.expect("display.extension.release");
    let isolated = f.attach();
    let request = isolated.launch.as_ref().unwrap();
    assert_eq!(request["type"], "window.attach");
    assert_eq!(request["id"], "window-42-100-1");
    assert_eq!(request["isolated"], true);
    assert_eq!(isolated.expect("window.focus")["activate"], true);
    isolated.event(json!({"type":"session.exited"}));
    let old = legacy.attach();
    let request = old.launch.as_ref().unwrap();
    assert_eq!(request["type"], "app.launch");
    assert_eq!(request["app_id"], "window-42-100-1");
    assert!(request.get("isolated").is_none() && request.get("launch_mode").is_none());
    assert!(old.expect("window.focus").get("activate").is_none());
    old.expect("session.detach");
    assert!(java.wait()?.success());
    Ok(())
}

#[test]
fn extension_recovers_a_lost_first_snapshot_under_the_original_receiver_id() -> Result<()> {
    let f = Fixture::new(&[
        "native.h264",
        "display.extension.source.v1",
        "display.extension.resume.v1",
        "lost-snapshot",
    ])?;
    let (sink, output) = callbacks();
    let session = f
        .client
        .open_display_extension(f.peer(), "display-1".into(), sink)?;
    let first = f.attach();
    let next = f.attach();
    output.status("reconnecting");
    output.connected("connected");
    assert_eq!(first.attach["receiver_id"], next.attach["receiver_id"]);
    assert_eq!(next.attach["attempt"], 2);
    session.release()?;
    assert_eq!(
        next.expect("display.extension.release")["receiver_id"],
        first.attach["receiver_id"]
    );
    Ok(())
}

#[test]
fn launch_mode_defaults_to_the_original_desktop_and_isolation_is_explicit() -> Result<()> {
    let f = Fixture::new(FULL)?;
    for (launch_mode, expected) in [
        (LaunchMode::Auto, "desktop"),
        (LaunchMode::Isolated, "isolated"),
    ] {
        let request = f.request(WindowTarget::LaunchApp {
            app_id: "editor".into(),
            launch_mode,
        });
        let (sink, output) = callbacks();
        let session = f.client.open_window_session(request, sink)?;
        let source = f.attach();
        assert_eq!(source.launch.as_ref().unwrap()["launch_mode"], expected);
        assert_eq!(output.connected("connected")["launch_mode"], expected);
        session.detach()?;
        source.expect("session.detach");
    }
    let legacy = Fixture::new(&["native.h264", "session.resume"])?;
    let request = legacy.request(WindowTarget::LaunchApp {
        app_id: "window-42-100-1".into(),
        launch_mode: LaunchMode::Auto,
    });
    assert!(legacy
        .client
        .open_window_session(request, callbacks().0)
        .is_err());
    let request = legacy.request(WindowTarget::LaunchApp {
        app_id: "editor".into(),
        launch_mode: LaunchMode::Auto,
    });
    let session = legacy.client.open_window_session(request, callbacks().0)?;
    let source = legacy.attach();
    assert!(source.launch.as_ref().unwrap().get("launch_mode").is_none());
    session.detach()?;
    source.expect("session.detach");
    Ok(())
}

#[test]
fn mobile_pair_without_address_and_bounded_extra_candidates() -> Result<()> {
    let f = Fixture::new(FULL)?;
    let phone = MobileClient::new(f.root.path().join("another-phone"), "phone".into())?;
    let invite = f._runtime.block_on(f.source.invite())?;
    let too_many = vec![f.source.address().to_string(); 9];
    assert!(phone.pair_candidates(&invite, None, &too_many).is_err());
    assert!(phone.status().peers.is_empty());

    let paired = phone.pair_candidates(&invite, None, &[])?;
    assert_eq!(paired.device_id, f.peer());
    assert_eq!(paired.address, f.source.address().to_string());
    assert!(paired.connected);
    let before = std::fs::read(f.root.path().join("another-phone/peers.json"))?;
    let devices = phone.discover_lan()?;
    assert!(devices.len() <= 64);
    for device in devices {
        assert_ne!(device.device_id, phone.status().device_id);
        assert_eq!(device.fingerprint.len(), 16);
        let value = serde_json::to_value(device)?;
        assert_eq!(value.as_object().unwrap().len(), 5);
        for key in ["device_id", "name", "address", "fingerprint", "paired"] {
            assert!(value.get(key).is_some());
        }
    }
    assert_eq!(
        std::fs::read(f.root.path().join("another-phone/peers.json"))?,
        before
    );
    Ok(())
}
