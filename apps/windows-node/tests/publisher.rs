//! Actual QUIC and RWP state machine, with a synthetic desktop (no OS capture claim).
use anyhow::{ensure, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
#[path = "publisher/displays.rs"]
mod displays;
#[path = "publisher/dynamic.rs"]
mod dynamic;
#[path = "publisher/isolation.rs"]
mod isolation;
#[path = "publisher/minimized.rs"]
mod minimized;
use paneferry_backend_windows::extension::{Backend, Display, Mode, Output};
use paneferry_backend_windows::{
    Application, Geometry, Input, MoveMode, Placement, Rect, Target, VideoFrame, WindowSystem,
};
use paneferry_network::{
    framing,
    service::{Config, Service},
};
use paneferry_platform::ipc::{self, LocalStream};
use paneferry_protocol::{
    LOCAL_BINARY_FRAME_CAPABILITY, LOCAL_BINARY_FRAME_ENABLE, LOCAL_BINARY_FRAME_READY,
};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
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
    spare: bool,
    dual_physical: bool,
    desktop_locked: bool,
    dynamic_vdd: bool,
    plugged: HashMap<&'static str, Option<Mode>>,
    unplugged: Vec<&'static str>,
    utility_rect: Option<Rect>,
    isolated: Vec<(Input, bool)>,
    isolated_launches: usize,
    dpi_resize_once: bool,
    modes: Vec<Mode>,
    restored: usize,
    detached: usize,
    dead: bool,
    minimized: bool,
    restore_maximized: bool,
    moves: Vec<(String, Rect, MoveMode)>,
    skip_home_move_once: bool,
    placement_at_unplug: Option<(Rect, bool)>,
    hide_utility: bool,
    desktop_restores: usize,
    rect: Option<Rect>,
    fullscreen: bool,
    fps: u32,
    launches: Vec<bool>,
    pending_once: bool,
    frame_gate: Option<Arc<tokio::sync::Notify>>,
    frame_requested: bool,
}
static OBSERVED: OnceLock<Arc<Mutex<Observed>>> = OnceLock::new();
fn observed() -> &'static Arc<Mutex<Observed>> {
    OBSERVED.get_or_init(Default::default)
}
struct Fixture {
    observed: Arc<Mutex<Observed>>,
    attached: bool,
    next: usize,
    frames: Vec<Vec<u8>>,
}
// Distinct one-pixel PNGs exercise both catalogs through actual RWP/QUIC.
const APP_ICON: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";
const WINDOW_ICON: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGNgYPj/HwADAgH/5ncLrgAAAABJRU5ErkJggg==";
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
        icon_png: None,
    }
}
impl WindowSystem for Fixture {
    fn dynamic_virtual_display_available(&mut self) -> bool {
        self.observed.lock().unwrap().dynamic_vdd
    }
    fn plug_virtual_display(
        &mut self,
        requested: Option<Mode>,
        excluded: &HashSet<String>,
    ) -> Result<Display> {
        let id = if requested.is_some() {
            "dynamic-extension"
        } else {
            "dynamic-isolation"
        };
        {
            let mut host = self.observed.lock().unwrap();
            ensure!(
                host.dynamic_vdd && !host.plugged.contains_key(id),
                "display_extension_unavailable"
            );
            ensure!(
                host.plugged.keys().all(|id| excluded.contains(*id)),
                "missing exclusion"
            );
            host.plugged.insert(id, requested);
        }
        let output = self
            .outputs()?
            .into_iter()
            .find(|d| d.target.id == id)
            .unwrap();
        let observed = self.observed.clone();
        Ok(Display::new(
            output,
            Some(Box::new(move || {
                let mut host = observed.lock().unwrap();
                if id == "dynamic-isolation" {
                    host.placement_at_unplug = host.rect.map(|r| (r, host.minimized));
                }
                host.plugged.remove(id);
                host.unplugged.push(id);
            })),
        ))
    }
    fn monitors(&mut self) -> Result<Vec<paneferry_backend_windows::Monitor>> {
        let mut list = vec![paneferry_backend_windows::Monitor {
            id: "monitor-fixture".into(),
            name: "Fixture display".into(),
            width: 640,
            height: 480,
            primary: true,
        }];
        let host = self.observed.lock().unwrap();
        if host.dual_physical {
            list.push(paneferry_backend_windows::Monitor {
                id: "physical-secondary".into(),
                name: "Dell".into(),
                width: 640,
                height: 480,
                primary: false,
            });
        }
        if host.spare {
            list.push(paneferry_backend_windows::Monitor {
                id: "monitor-vdd".into(),
                name: "VDD".into(),
                width: 640,
                height: 480,
                primary: false,
            });
        }
        for id in host.plugged.keys() {
            list.push(paneferry_backend_windows::Monitor {
                id: id.to_string(),
                name: "Parsec VDD".into(),
                width: 640,
                height: 480,
                primary: false,
            });
        }
        Ok(list)
    }
    fn outputs(&mut self) -> Result<Vec<Output>> {
        ensure!(
            !self.observed.lock().unwrap().desktop_locked,
            "desktop_locked"
        );
        self.monitors()?
            .into_iter()
            .map(|m| {
                let bounds = Rect {
                    x: match m.id.as_str() {
                        "monitor-fixture" => 0,
                        "physical-secondary" => 1920,
                        "dynamic-extension" => 2560,
                        _ => -640,
                    },
                    y: 0,
                    width: if m.primary { 1920 } else { m.width },
                    height: if m.primary { 1080 } else { m.height },
                };
                Ok(Output {
                    identity: m.id.clone(),
                    target: self.monitor_target(&m.id)?,
                    primary: m.primary,
                    backend: if m.primary || m.id == "physical-secondary" {
                        Backend::Extended
                    } else {
                        Backend::Virtual
                    },
                    bounds,
                    work: bounds,
                    dpi: 192,
                })
            })
            .collect()
    }
    fn activate_extension(&mut self, output: &Output, mode: Mode) -> Result<Display> {
        ensure!(!output.primary, "primary selected");
        self.observed.lock().unwrap().modes.push(mode);
        let observed = self.observed.clone();
        Ok(Display::new(
            output.clone(),
            Some(Box::new(move || observed.lock().unwrap().restored += 1)),
        ))
    }
    fn extension_pointer(&mut self, output: &Output, input: Input) -> Result<()> {
        self.check_output(output)?;
        self.observed.lock().unwrap().input.push(input);
        Ok(())
    }
    fn monitor_target(&mut self, id: &str) -> Result<Target> {
        ensure!(
            self.monitors()?.iter().any(|m| m.id == id),
            "desktop_monitor_unavailable"
        );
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
            icon_png: Some(APP_ICON.into()),
            unavailable_reason: None,
        }])
    }
    fn launch_application(&mut self, id: &str, start: bool) -> Result<Target> {
        ensure!(id == "exe-fixture", "app_not_approved");
        let mut observed = self.observed.lock().unwrap();
        observed.launches.push(start);
        if observed.pending_once {
            observed.pending_once = false;
            anyhow::bail!("application_window_pending");
        }
        Ok(target())
    }
    fn launch_isolated_application(&mut self, id: &str, start: bool) -> Result<Target> {
        self.observed.lock().unwrap().isolated_launches += 1;
        self.launch_application(id, start)
    }
    fn windows(&mut self) -> Result<Vec<Target>> {
        let mut utility = target();
        utility.id = "win-utility".into();
        utility.auto_connectable = false;
        let mut window = target();
        window.icon_png = Some(WINDOW_ICON.into());
        Ok(vec![window, utility])
    }
    fn geometry(&mut self, t: &Target) -> Result<Geometry> {
        let host = self.observed.lock().unwrap();
        ensure!(!host.dead && t.started == 42, "session_exited");
        let minimized = t.id == "win-fixture" && host.minimized;
        let hidden = t.id == "win-utility" && host.hide_utility;
        Ok(Geometry {
            content_revision: 0,
            title: "Windows fixture".into(),
            width: if minimized {
                host.rect.map_or(1000, |r| r.width)
            } else {
                640
            },
            height: if minimized {
                host.rect.map_or(760, |r| r.height)
            } else {
                480
            },
            visible: !minimized && !hidden,
            minimized,
            focused: t.id == "win-fixture" && !minimized,
        })
    }
    fn restore_for_attach(&mut self, t: &Target) -> Result<()> {
        ensure!(self.geometry(t)?.minimized, "unexpected desktop restore");
        let mut host = self.observed.lock().unwrap();
        host.minimized = false;
        host.desktop_restores += 1;
        Ok(())
    }
    fn placement(&mut self, t: &Target) -> Result<Placement> {
        let geometry = self.geometry(t)?;
        let observed = self.observed.lock().unwrap();
        let rect = if t.id == "win-utility" {
            observed.utility_rect
        } else {
            observed.rect
        };
        if let Some(outer) = rect.filter(|r| {
            r.x < 0 && (observed.spare || observed.plugged.contains_key("dynamic-isolation"))
        }) {
            let work = Rect {
                x: -640,
                y: 0,
                width: 640,
                height: 480,
            };
            return Ok(Placement {
                outer,
                monitor: work,
                work,
                scale: 1.,
                border: (0, 0),
                fullscreen: observed.fullscreen,
                minimized: geometry.minimized,
                restore_maximized: geometry.minimized && observed.restore_maximized,
            });
        }
        let work = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1040,
        };
        Ok(Placement {
            outer: rect.unwrap_or(Rect {
                x: 40,
                y: 60,
                width: 1000,
                height: 760,
            }),
            work,
            monitor: Rect {
                height: 1080,
                ..work
            },
            scale: 1.,
            border: (0, 0),
            fullscreen: observed.fullscreen,
            minimized: geometry.minimized,
            restore_maximized: geometry.minimized && observed.restore_maximized,
        })
    }
    fn move_to(&mut self, t: &Target, output: &Output, rect: Rect, mode: MoveMode) -> Result<()> {
        let rect = rect.bounded(output.work);
        let live = self.placement(t)?;
        {
            let mut host = self.observed.lock().unwrap();
            host.moves.push((output.target.id.clone(), rect, mode));
            match mode {
                MoveMode::MoveOnly => ensure!(!live.minimized, "moving an icon"),
                MoveMode::RestoreNoActivate => {
                    ensure!(
                        live.minimized && output.backend == Backend::Virtual && !output.primary,
                        "unsafe restore"
                    );
                    host.minimized = false;
                    host.restore_maximized = false;
                }
                MoveMode::MinimizeNoActivate { restore_maximized } => {
                    host.minimized = true;
                    host.restore_maximized = restore_maximized;
                    if !std::mem::take(&mut host.skip_home_move_once) {
                        host.rect = Some(rect);
                    }
                    return Ok(());
                }
            }
        }
        self.place(t, rect)
    }
    fn place(&mut self, t: &Target, mut rect: Rect) -> Result<()> {
        ensure!(!self.geometry(t)?.minimized, "moving an icon");
        let mut observed = self.observed.lock().unwrap();
        if std::mem::take(&mut observed.dpi_resize_once) {
            rect.width += 120;
        }
        if t.id == "win-utility" {
            observed.utility_rect = Some(rect);
        } else {
            observed.rect = Some(rect);
        }
        Ok(())
    }
    fn attach(&mut self, t: &Target, fps: u32) -> Result<()> {
        ensure!(self.geometry(t)?.visible, "capture before restore");
        self.attached = true;
        self.next = 0;
        let mut observed = self.observed.lock().unwrap();
        observed.attached += 1;
        observed.fps = fps;
        Ok(())
    }
    fn set_video_fps(&mut self, fps: u32) -> Result<()> {
        self.observed.lock().unwrap().fps = fps;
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
            let mut o = self.observed.lock().unwrap();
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
    fn isolated_input(&mut self, t: &Target, input: Input, activate: bool) -> Result<()> {
        ensure!(self.placement(t)?.outer.x < 0, "escaped isolation display");
        self.observed
            .lock()
            .unwrap()
            .isolated
            .push((input, activate));
        Ok(())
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
        self.observed.lock().unwrap().input.push(input);
        Ok(())
    }
    fn detach(&mut self) {
        if self.attached {
            self.observed.lock().unwrap().detached += 1;
            self.attached = false;
        }
    }
}
fn video_frames() -> Vec<Vec<u8>> {
    let video: Value =
        serde_json::from_str(include_str!("../../../tests/fixtures/native-video.json")).unwrap();
    video["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| STANDARD.decode(v.as_str().unwrap()).unwrap())
        .collect()
}
fn fixture() -> Result<Box<dyn WindowSystem>> {
    Ok(Box::new(Fixture {
        observed: observed().clone(),
        attached: false,
        next: 0,
        frames: video_frames(),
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
    assert_eq!(hello["version"], 1);
    assert_eq!(hello["seq"], 1);
    let caps = hello["capabilities"].as_array().unwrap();
    assert!(caps.contains(&json!("input.key.logical")));
    assert!(caps.contains(&json!("window.adaptive.v1")));
    assert_eq!(
        caps.iter()
            .filter(|cap| **cap == LOCAL_BINARY_FRAME_CAPABILITY)
            .count(),
        1
    );
    (read, write)
}
async fn enable_binary<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    read: &mut BufReader<R>,
    write: &mut W,
) {
    send(write, json!({"type":LOCAL_BINARY_FRAME_ENABLE})).await;
    assert_eq!(
        read_value(read).await,
        json!({"version":1,"type":LOCAL_BINARY_FRAME_READY})
    );
}
async fn binary_frame<R: AsyncRead + Unpin>(read: &mut BufReader<R>, expected: &[u8]) -> Value {
    let message = tokio::time::timeout(Duration::from_secs(5), framing::read_local(read, true))
        .await
        .unwrap()
        .unwrap();
    let framing::LocalMessage::BinaryFrame { meta, payload } = message else {
        panic!("expected a local binary frame");
    };
    assert!(meta.get("data").is_none() && meta.get("png").is_none());
    assert_eq!(payload, expected);
    meta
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

#[tokio::test]
async fn publisher_negotiates_per_connection_and_preserves_h264_and_rwp_sequence() {
    let root = tempfile::tempdir().unwrap();
    paneferry_platform::storage::private_directory(root.path()).unwrap();
    let path = root.path().join("publisher.sock");
    let listener = ipc::bind(&path).unwrap();
    let state = paneferry_windows::State::new("fixture".into(), true);
    let frames = video_frames();
    // Reopen the same session without enabling binary on the second pipe.
    for binary in [true, false] {
        let (viewer, publisher) = tokio::join!(LocalStream::connect(&path), listener.accept());
        let system = Box::new(Fixture {
            observed: Arc::default(),
            attached: false,
            next: 0,
            frames: frames.clone(),
        });
        let publish = paneferry_windows::client(publisher.unwrap().0, state.clone(), false, system);
        let receive = async {
            let (mut rd, mut wr) = handshake(viewer.unwrap()).await;
            if binary {
                enable_binary(&mut rd, &mut wr).await;
                enable_binary(&mut rd, &mut wr).await;
            }
            send(&mut wr, json!({"type":"window.list"})).await;
            let list = read_value(&mut rd).await;
            assert_eq!(list["type"], "window.list");
            assert_eq!(list["seq"], 2);
            send(
                &mut wr,
                json!({"type":"video.enable","codec":"h264","feedback":true}),
            )
            .await;
            let ready = read_value(&mut rd).await;
            assert_eq!(ready["type"], "video.ready");
            assert_eq!(ready["seq"], 3);
            send(
                &mut wr,
                json!({"type":"app.launch","app_id":list["windows"][0]["id"],
                "request_id":"local-fixture","backend":"native"}),
            )
            .await;
            let started = read_value(&mut rd).await;
            assert_eq!(started["type"], "session.started");
            assert_eq!(started["seq"], 4);
            let created = read_value(&mut rd).await;
            assert_eq!(created["type"], "window.created");
            assert_eq!(created["seq"], 5);
            for (index, data) in frames.iter().take(2).enumerate() {
                let meta = if binary {
                    binary_frame(&mut rd, data).await
                } else {
                    let mut legacy = read_value(&mut rd).await;
                    assert_eq!(
                        legacy.as_object_mut().unwrap().remove("data"),
                        Some(json!(STANDARD.encode(data)))
                    );
                    legacy
                };
                assert_eq!(
                    meta,
                    json!({
                        "version":1,"type":"frame","session_id":started["session_id"],"seq":index+6,
                        "window_id":1,"geometry_revision":1,"codec":"h264","color":"420",
                        "width":640,"height":480,"encoded_width":640,"encoded_height":480,
                        "stream_id":1,"key_frame":index == 0,"frame_id":index+1
                    })
                );
            }
            send(&mut wr, json!({"type":"session.detach"})).await;
            // Keep the pipe alive until the publisher has consumed detach.
            (rd, wr)
        };
        let (result, _pipe) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(publish, receive)
        })
        .await
        .unwrap();
        result.unwrap();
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
    paneferry_platform::storage::private_directory(root.path()).unwrap();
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
    assert_eq!(info["display_extension_source"], true);
    assert!(info.get("isolation_enabled").is_none());
    drop((info_in, info_out));
    let display = paneferry_transport::display_extension_peer(&paneferry_transport::Target {
        socket: route.clone(),
    })
    .await
    .unwrap();
    assert!(display.receive && display.source && display.offer.is_none());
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
    assert_eq!(list["windows"][0]["icon_png"], WINDOW_ICON);
    assert_eq!(list["windows"][0]["focused"], true);
    assert_eq!(list["windows"][1]["focused"], false);
    assert_eq!(list["windows"][1].get("icon_png"), Some(&Value::Null));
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
    assert_eq!(windows.windows[0].icon_png.as_deref(), Some(WINDOW_ICON));
    assert_eq!(windows.windows[1].icon_png, None);
    assert!(windows.windows[0].auto_connectable);
    assert!(windows.windows[0].focused);
    assert!(!windows.windows[1].focused);
    assert_eq!(
        windows.windows[1].application_key,
        windows.windows[0].application_key
    );
    assert!(!windows.windows[1].auto_connectable);
    let lite = paneferry_transport::desktop_windows_lite(&paneferry_transport::Target {
        socket: route.clone(),
    })
    .await
    .unwrap();
    let mut expected = serde_json::to_value(&windows).unwrap();
    expected["windows"][0]["icon_png"] = Value::Null;
    assert_eq!(serde_json::to_value(&lite).unwrap(), expected);
    send(&mut wr,json!({"type":"app.launch","app_id":"not-approved","request_id":"bad","backend":"native","attach":false})).await;
    assert_eq!(read(&mut rd, "error").await["code"], "app_not_approved");
    let catalog = paneferry_transport::catalog(&paneferry_transport::Target {
        socket: route.clone(),
    })
    .await
    .unwrap();
    assert_eq!(catalog.apps[0].id, "exe-fixture");
    assert_eq!(catalog.apps[0].source, "desktop");
    assert_eq!(catalog.apps[0].icon_png.as_deref(), Some(APP_ICON));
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
    assert_eq!(frame["data"], STANDARD.encode(&video_frames()[0]));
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
    enable_binary(&mut second_read, &mut second_write).await;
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
    let resumed = read(&mut second_read, "session.snapshot").await;
    assert_eq!(resumed["session_id"], session);
    // The paired QUIC services independently upgrade both local hops. Check
    // every IDR and dependent frame byte-for-byte before the final control.
    for (index, data) in video_frames().iter().enumerate() {
        let frame = binary_frame(&mut second_read, data).await;
        assert_eq!(frame["session_id"], session);
        assert_eq!(frame["key_frame"], index == 0);
        assert_eq!(
            frame["seq"],
            resumed["seq"].as_u64().unwrap() + index as u64 + 1
        );
    }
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
        "input_unsupported"
    );
    send(&mut desktop_write, json!({"type":"window.restore"})).await;
    assert_eq!(
        read(&mut desktop_read, "error").await["code"],
        "input_unsupported"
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

#[tokio::test]
async fn adaptive_notifications_are_opt_in_per_pipe_and_restore_is_session_scoped() {
    let root = tempfile::tempdir().unwrap();
    paneferry_platform::storage::private_directory(root.path()).unwrap();
    let path = root.path().join("adaptive.sock");
    let listener = ipc::bind(&path).unwrap();
    let state = paneferry_windows::State::new("fixture".into(), true);
    let observed = Arc::new(Mutex::new(Observed::default()));
    let mut session = Value::Null;
    for first in [true, false] {
        let (viewer, publisher) = tokio::join!(LocalStream::connect(&path), listener.accept());
        let system = Box::new(Fixture {
            observed: observed.clone(),
            attached: false,
            next: 0,
            frames: vec![],
        });
        let publish = paneferry_windows::client(publisher.unwrap().0, state.clone(), false, system);
        let receive = async {
            let (mut rd, mut wr) = handshake(viewer.unwrap()).await;
            send(&mut wr, json!({"type":"video.enable","codec":"h264"})).await;
            read(&mut rd, "video.ready").await;
            if first {
                send(&mut wr, json!({"type":"window.list"})).await;
                let id = read(&mut rd, "window.list").await["windows"][0]["id"].clone();
                send(&mut wr,json!({"type":"app.launch","app_id":id,"request_id":"adaptive-test","backend":"native"})).await;
                session = read(&mut rd, "session.started").await["session_id"].clone();
                read(&mut rd, "window.created").await;
            } else {
                send(
                    &mut wr,
                    json!({"type":"session.resume","session_id":session}),
                )
                .await;
                read(&mut rd, "session.snapshot").await;
                // This connection never opted in. The first reply must be
                // ordinary metadata even if the old controller was subscribed.
                send(&mut wr, json!({"type":"window.restore"})).await;
                assert_eq!(read_value(&mut rd).await["type"], "window.metadata");
                send(
                    &mut wr,
                    json!({"type":"window.configure","window_id":1,"width":600,"height":800}),
                )
                .await;
                send(&mut wr, json!({"type":"window.restore"})).await;
                send(&mut wr, json!({"type":"session.list"})).await;
                assert_eq!(read_value(&mut rd).await["type"], "session.list");
                send(&mut wr, json!({"type":"session.detach"})).await;
                return Some((rd, wr));
            }
            let mut configure = json!({"type":"window.configure","window_id":1,"width":600,"height":800,"adaptive":true});
            observed.lock().unwrap().fullscreen = true;
            send(&mut wr, configure.clone()).await;
            assert_eq!(read_value(&mut rd).await["state"], "unsupported_fullscreen");
            observed.lock().unwrap().fullscreen = false;
            send(&mut wr, configure.clone()).await;
            let active = read_value(&mut rd).await;
            assert_eq!(active["type"], "window.adaptive.state");
            assert_eq!(active["session_id"], session);
            assert_eq!(active["window_id"], 1);
            assert_eq!(active["state"], "active");
            observed.lock().unwrap().rect.as_mut().unwrap().x += 60;
            let paused = read_value(&mut rd).await;
            assert_eq!(paused["state"], "paused_local");
            assert!(paused["seq"].as_u64() > active["seq"].as_u64());
            send(&mut wr, configure.clone()).await;
            assert_eq!(read_value(&mut rd).await["state"], "paused_local");
            configure["force"] = json!(true);
            send(&mut wr, configure.clone()).await;
            assert_eq!(read_value(&mut rd).await["state"], "active");
            for request in [
                json!({"type":"window.restore","window_id":1}),
                json!({"type":"window.restore"}),
            ] {
                send(&mut wr, request).await;
                assert_eq!(read_value(&mut rd).await["state"], "restored");
                assert_eq!(read_value(&mut rd).await["type"], "window.metadata");
                assert_eq!(observed.lock().unwrap().rect.unwrap().width, 1000);
                send(&mut wr, configure.clone()).await;
                assert_eq!(read_value(&mut rd).await["state"], "active");
            }
            None // abrupt disconnect leaves the geometry in place for resume
        };
        let (result, _viewer) = timeout_pair(publish, receive).await;
        assert_eq!(result.is_err(), first);
        assert_eq!(
            observed.lock().unwrap().rect.unwrap().width,
            if first { 600 } else { 1000 }
        );
    }
}

async fn timeout_pair<A: std::future::Future, B: std::future::Future>(
    a: A,
    b: B,
) -> (A::Output, B::Output) {
    tokio::time::timeout(Duration::from_secs(8), async { tokio::join!(a, b) })
        .await
        .unwrap()
}
