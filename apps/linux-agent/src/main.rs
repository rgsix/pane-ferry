#[cfg(not(unix))]
compile_error!("Linux agent requires Unix");
use anyhow::{bail, Context, Result};
use paneferry_backend_x11::Backend;
use paneferry_core::{load_catalog, App, SessionBus};
use paneferry_protocol::{
    identifier, read_line_limit, LaunchMode, Request, VideoActivity, Window,
    LOCAL_BINARY_FRAME_CAPABILITY,
};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    os::fd::AsRawFd,
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
static STOP: AtomicBool = AtomicBool::new(false);
static CLIENTS: AtomicUsize = AtomicUsize::new(0);
const ACTIVE_SCAN_INTERVAL: Duration = Duration::from_micros(16_667);
const IDLE_SCAN_INTERVAL: Duration = Duration::from_millis(100);

// Publisher policy is advertised to clients and enforced on every rate request.
// The protocol ceiling stays independent of an installation's chosen cap.
fn video_fps_limit(value: Option<&str>) -> Result<u8> {
    let Some(value) = value else {
        return Ok(paneferry_protocol::MAX_VIDEO_FPS);
    };
    let cap = value
        .parse::<u8>()
        .ok()
        .filter(|n| (1..=paneferry_protocol::MAX_VIDEO_FPS).contains(n));
    cap.context("PANEFERRY_VIDEO_MAX_FPS must be an integer between 1 and 90")
}

fn configured_video_fps_limit() -> Result<u8> {
    let value = std::env::var("PANEFERRY_VIDEO_MAX_FPS");
    match value {
        Ok(value) => video_fps_limit(Some(&value)),
        Err(std::env::VarError::NotPresent) => video_fps_limit(None),
        Err(error) => Err(error.into()),
    }
}

fn scan_interval(
    attached: bool,
    has_windows: bool,
    recent_window_action: bool,
    event_driven_metadata: bool,
) -> Duration {
    // Composed scenes place popups before paint. X11 structural notifications
    // independently wake discovery. Keep fast polling for other backends and
    // initial discovery, plus a bounded periodic liveness/metadata fallback.
    if !attached {
        Duration::from_secs(1)
    } else if !has_windows || (recent_window_action && !event_driven_metadata) {
        ACTIVE_SCAN_INTERVAL
    } else {
        IDLE_SCAN_INTERVAL
    }
}

fn triggers_fast_scan(request: &Request) -> bool {
    matches!(
        request,
        Request::Configure { .. }
            | Request::Restore { .. }
            | Request::Focus { .. }
            | Request::Close { .. }
            | Request::Pointer {
                button: 1..=u8::MAX,
                pressed: true,
                ..
            }
            | Request::Key { pressed: true, .. }
    )
}

fn configure_window(
    backend: &dyn backend::WindowBackend,
    pending: &mut VecDeque<(u32, u32, u32)>,
    window_id: u32,
    width: u32,
    height: u32,
) -> Result<()> {
    pending.retain(|(id, _, _)| *id != window_id);
    match backend.configure(window_id, width, height) {
        Err(error)
            if matches!(
                error.to_string().as_str(),
                "capture_pending" | "local_input_active"
            ) =>
        {
            pending.push_back((window_id, width, height));
            Ok(())
        }
        result => result,
    }
}

fn prioritize_recaptures(windows: &mut [Window], retries: &HashSet<u32>) {
    windows.sort_by_key(|window| !retries.contains(&window.window_id));
}

fn publication_delay(paced: bool, since: Duration, interval: Duration) -> Duration {
    if paced {
        Duration::ZERO
    } else {
        interval.saturating_sub(since)
    }
}
fn visible_capture_pending(backend: &dyn backend::WindowBackend) -> bool {
    backend.capture_pending()
        && backend
            .windows()
            .values()
            .any(|window| window.visible && backend.capture_needed(window.window_id))
}
mod adaptive;
mod audio;
mod backend;
mod desktop;
mod desktop_input;
mod discovery;
mod input_queue;
mod launch_policy;
mod output;
mod request_error;
mod session_bus;
mod session_lifecycle;
mod video;
mod video_qos;
mod wayland;
struct Session {
    adaptive: Option<adaptive::Windows>,
    scene: Option<paneferry_protocol::SceneSize>,
    id: String,
    app_id: String,
    display: u16,
    scale_factor: u8,
    backend: Option<Box<dyn backend::WindowBackend>>,
    children: Vec<Child>,
    controller: bool,
    exited: bool,
    existing: Option<ProcessIdentity>,
    root_window: Option<u32>,
    last_existing_window_check: Option<Instant>,
    private_authority: Option<PathBuf>,
    secrets_bus: Option<session_bus::SecretsBus>,
    wayland: bool,
    desktop_monitor: Option<String>,
    window_lifetime: session_lifecycle::WindowLifetime,
}
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
struct ProcessIdentity {
    pid: u32,
    started: u64,
    executable: PathBuf,
}
fn process_parent_and_start(stat: &str) -> Result<(u32, u64)> {
    // comm may contain spaces and closing parentheses. Fields after its last
    // closing parenthesis start with field 3 (state); ppid is 4, starttime 22.
    let mut fields = stat
        .rsplit_once(')')
        .context("invalid process stat")?
        .1
        .split_whitespace();
    let parent = fields.nth(1).context("missing process parent")?.parse()?;
    let started = fields
        .nth(17)
        .context("missing process start time")?
        .parse()?;
    Ok((parent, started))
}
fn process_identity(pid: u32) -> Result<ProcessIdentity> {
    Ok(process_with_parent(pid)?.0)
}
fn process_with_parent(pid: u32) -> Result<(ProcessIdentity, u32)> {
    read_process(std::path::Path::new("/proc"), pid, unsafe {
        libc::geteuid()
    })
}
fn read_process(proc: &std::path::Path, pid: u32, uid: u32) -> Result<(ProcessIdentity, u32)> {
    let root = proc.join(pid.to_string());
    if fs::metadata(&root)?.uid() != uid {
        bail!("existing process belongs to another user")
    }
    let (parent, started) = process_parent_and_start(&fs::read_to_string(root.join("stat"))?)?;
    let identity = ProcessIdentity {
        pid,
        started,
        executable: fs::read_link(root.join("exe"))?,
    };
    Ok((identity, parent))
}
fn existing_unavailable_reason(app: &App) -> Option<&'static str> {
    let existing = app.existing.as_ref()?;
    let Ok(identity) = process_identity(existing.process_id) else {
        return Some("existing_process_unavailable");
    };
    if fs::canonicalize(&app.executable).ok().as_ref() != Some(&identity.executable) {
        return Some("existing_process_mismatch");
    }
    None
}
impl Session {
    fn restore_windows(&mut self) {
        if let (Some(windows), Some(backend)) = (&mut self.adaptive, &self.backend) {
            windows.release(backend.as_ref());
        }
    }
    fn scan_windows(&mut self) -> Result<Vec<Window>> {
        let Some(backend) = self.backend.as_mut() else {
            return Ok(vec![]);
        };
        let now = Instant::now();
        let windows = match backend.scan() {
            Ok(windows) => windows,
            Err(error) => {
                self.window_lifetime.scan_failed(now);
                return Err(error);
            }
        };
        if self.existing.is_none() && self.desktop_monitor.is_none() {
            self.exited |= self
                .window_lifetime
                .observe(&windows, now, |id| backend.existing_window_exists(id));
        }
        Ok(windows)
    }
    /// Metadata-only discovery. Do not call has_exited()/scan_windows() here:
    /// those control-path methods may prepare capture or retire processes.
    fn listed(&mut self) -> Result<Option<Value>> {
        if self.exited {
            return Ok(None);
        }
        let process_exited = if let Some(existing) = &self.existing {
            process_identity(existing.pid).ok().as_ref() != Some(existing)
        } else {
            self.children
                .last_mut()
                .map(|c| c.try_wait())
                .transpose()?
                .flatten()
                .is_some()
        };
        if process_exited {
            self.exited = true;
            return Ok(None);
        }
        let (window_count, unavailable_reason) = match self.backend.as_ref() {
            Some(backend) if self.controller => (
                Some(backend.windows().values().filter(|w| w.visible).count()),
                None,
            ),
            Some(backend) => match backend.inspect_windows() {
                Ok(windows) => {
                    let root_gone = self
                        .root_window
                        .is_some_and(|id| !windows.iter().any(|w| w.window_id == id));
                    let private_closed = self.existing.is_none()
                        && self.desktop_monitor.is_none()
                        && self
                            .window_lifetime
                            .observe(&windows, Instant::now(), |id| {
                                backend.existing_window_exists(id)
                            });
                    if root_gone || private_closed {
                        self.exited = true;
                        return Ok(None);
                    }
                    (Some(windows.iter().filter(|w| w.visible).count()), None)
                }
                Err(error) => (None, Some(request_error::code(&error.to_string()))),
            },
            None => (Some(0), None),
        };
        Ok(Some(
            json!({"session_id":self.id,"app_id":self.app_id,"backend":"native","display":self.display,
            "controlled":self.controller,"window_count":window_count,"unavailable_reason":unavailable_reason,
            "mode":if self.desktop_monitor.is_some() {"desktop"} else if self.scene.is_some() {"scene"} else {"app"},
            "launch_mode":if self.desktop_monitor.is_some() { None } else if self.existing.is_some() { Some(LaunchMode::Desktop) } else { Some(LaunchMode::Isolated) },
            "monitor_id":self.desktop_monitor}),
        ))
    }
    fn has_exited(&mut self) -> Result<bool> {
        if let Some(existing) = &self.existing {
            self.exited |= process_identity(existing.pid).ok().as_ref() != Some(existing);
            // Input backends still validate the target/geometry for every event.
            // Full compositor inventory is only a liveness check: do not put
            // several synchronous list RPCs in front of every wheel/key event.
            // An active private readback must not make this health query wait
            // on the X server in the controller thread. Retry when it completes.
            if let Some(window) = self.root_window.filter(|_| {
                self.backend.as_ref().is_none_or(|b| b.maintenance_ready())
                    && self
                        .last_existing_window_check
                        .is_none_or(|last| last.elapsed() >= IDLE_SCAN_INTERVAL)
            }) {
                self.last_existing_window_check = Some(Instant::now());
                self.exited |= self
                    .backend
                    .as_ref()
                    .is_none_or(|backend| !backend.existing_window_exists(window));
            }
        } else {
            self.exited |= self
                .children
                .last_mut()
                .map(|c| c.try_wait())
                .transpose()?
                .flatten()
                .is_some();
        }
        if !self.exited
            && !self.controller
            && self.existing.is_none()
            && self.desktop_monitor.is_none()
            && self.window_lifetime.scan_due(Instant::now())
        {
            // Detached sessions must also disappear from discovery after their
            // last window closes. A failed scan is not evidence of exit.
            if let Some(backend) = &self.backend {
                let now = Instant::now();
                match backend.inspect_windows() {
                    Ok(windows) => {
                        self.exited |= self
                            .window_lifetime
                            .observe(&windows, now, |id| backend.existing_window_exists(id))
                    }
                    Err(_) => self.window_lifetime.scan_failed(now),
                }
            }
        }
        if self.exited {
            if let Some(backend) = self.backend.take() {
                backend.release_all();
            }
            for mut child in self.children.drain(..).rev() {
                stop_child(&mut child);
            }
        }
        Ok(self.exited)
    }
}
// Do not signal a process group after its leader has been reaped: its numeric
// ID may have been reused by an unrelated process. A live owned leader pins its PID.
fn stop_child(child: &mut Child) {
    if matches!(child.try_wait(), Ok(None)) {
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
        let _ = child.kill();
    }
    let _ = child.wait();
}
impl Drop for Session {
    fn drop(&mut self) {
        self.restore_windows();
        if let Some(backend) = &self.backend {
            backend.release_all();
        }
        for mut c in self.children.drain(..).rev() {
            stop_child(&mut c);
        }
        if let Some(path) = &self.private_authority {
            let _ = fs::remove_file(path);
        }
    }
}
#[derive(Clone)]
struct LaunchRequest {
    scene: Option<paneferry_protocol::SceneSize>,
    session_id: Option<String>,
    app_id: String,
    scale_factor: u8,
    mode: LaunchMode,
}
#[derive(Default)]
struct WindowInventory {
    x11: HashMap<String, discovery::RunningWindow>,
    wayland: HashMap<String, wayland::Target>,
}

#[derive(Clone)]
struct State {
    operations: Arc<Mutex<()>>,
    device_id: String,
    sharing: bool,
    takeover: paneferry_audio::linux::Takeover,
    sessions: HashMap<String, Arc<Mutex<Session>>>,
    requests: HashMap<String, LaunchRequest>,
    desktop_requests: HashMap<String, (String, String)>,
    apps: Arc<Vec<App>>,
    desktop_apps: Arc<Vec<discovery::DesktopApp>>,
    desktop_catalog_initialized: bool,
    desktop: Option<discovery::Desktop>,
    inventory: Arc<WindowInventory>,
    runtime: PathBuf,
    desktop_input: desktop_input::Manager,
}
impl State {
    fn remember_launch(
        &mut self,
        request: &str,
        app: &str,
        scale: u8,
        scene: Option<paneferry_protocol::SceneSize>,
        mode: LaunchMode,
        session: Option<&str>,
    ) {
        self.requests.insert(
            request.into(),
            LaunchRequest {
                scene,
                session_id: session.map(str::to_owned),
                app_id: app.into(),
                scale_factor: scale,
                mode,
            },
        );
    }
}
// Serialize launch/idempotency mutations without holding the shared catalog
// lock during process startup, desktop discovery or backend connection.
fn catalog_operation<T>(
    state: &Arc<Mutex<State>>,
    operation: impl FnOnce(&mut State) -> Result<T>,
) -> Result<T> {
    let gate = state.lock().unwrap().operations.clone();
    let _exclusive = gate.lock().unwrap();
    let mut work = state.lock().unwrap().clone();
    if !work.sharing {
        bail!("sharing disabled")
    }
    // Discovery publishes immutable snapshots. Retain their identities, not
    // copies of all icon data, while the launch runs without the state lock.
    let original_apps = work.desktop_apps.clone();
    let original_windows = work.inventory.clone();
    let result = operation(&mut work);
    let mut current = state.lock().unwrap();
    if STOP.load(Ordering::SeqCst) {
        bail!("agent stopping")
    }
    let retired = std::mem::replace(&mut current.sessions, work.sessions);
    current.requests = work.requests;
    current.desktop_requests = work.desktop_requests;
    // Only launches mutate sessions and request bindings under the gate.
    // List/Windows can publish fresher catalogs while a launch is waiting.
    if Arc::ptr_eq(&current.desktop_apps, &original_apps) {
        if !Arc::ptr_eq(&work.desktop_apps, &original_apps) {
            current.desktop_apps = work.desktop_apps;
            current.desktop_catalog_initialized = work.desktop_catalog_initialized;
        }
        if Arc::ptr_eq(&current.inventory, &original_windows)
            && !Arc::ptr_eq(&work.inventory, &original_windows)
        {
            current.inventory = work.inventory;
        }
    }
    let sharing = current.sharing;
    drop(current);
    // Last-owner Session drops may wait for child processes. Keep those waits
    // outside the catalog lock too.
    drop(retired);
    if !sharing {
        bail!("sharing disabled")
    }
    result
}

fn home() -> Result<PathBuf> {
    Ok(PathBuf::from(
        std::env::var("HOME").context("HOME required")?,
    ))
}
fn runtime() -> Result<PathBuf> {
    let p = home()?.join(".local/state/lan-remoteapp");
    fs::create_dir_all(&p)?;
    fs::set_permissions(&p, fs::Permissions::from_mode(0o700))?;
    Ok(p)
}
fn catalog() -> Result<Vec<App>> {
    let path = home()?.join(".config/lan-remoteapp/apps.json");
    if path.exists() {
        load_catalog(&path)
    } else {
        Ok(vec![])
    }
}
fn main() {
    if let Err(e) = run() {
        eprintln!("paneferry-agent: {e:#}");
        std::process::exit(1)
    }
}
fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("audio-play") => audio::play(),
        Some("clipboard-upload") => {
            let store = paneferry_backend_x11::clipboard_store::ClipboardStore::open()?;
            let id = store.receive(&mut std::io::BufReader::new(std::io::stdin().lock()))?;
            println!("{id}");
            Ok(())
        }
        Some("clipboard-download") => {
            let id = args.get(2).context("clipboard transfer id required")?;
            paneferry_backend_x11::clipboard_store::ClipboardStore::open()?
                .send(id, &mut std::io::stdout().lock())
        }
        Some("serve") => serve(),
        Some("bridge") => bridge(),
        Some("check") => {
            let apps = catalog()?;
            println!("custom app entries: {}", apps.len());
            match discovery::applications() {
                Ok(installed) => println!(
                    "installed applications: {} (icons: {})",
                    installed.len(),
                    installed
                        .iter()
                        .filter(|app| app.icon_png.is_some())
                        .count()
                ),
                Err(_) => println!(
                    "installed applications: unavailable (requires Python GI, GIO and GTK3)"
                ),
            }
            for cmd in [
                "Xvfb",
                "openbox",
                "xauth",
                "dbus-run-session",
                "xdg-dbus-proxy",
            ] {
                let ok = Command::new("/usr/bin/env")
                    .args(["which", cmd])
                    .status()?
                    .success();
                println!("{cmd}: {ok}");
            }
            Ok(())
        }
        _ => {
            bail!("usage: paneferry-agent serve | bridge | check")
        }
    }
}
fn bridge() -> Result<()> {
    let mut socket = UnixStream::connect(runtime()?.join("agent.sock"))
        .context("agent unavailable; start user service")?;
    let mut writer = socket.try_clone()?;
    let t = thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin(), &mut writer);
        let _ = writer.shutdown(std::net::Shutdown::Write);
    });
    std::io::copy(&mut socket, &mut std::io::stdout())?;
    let _ = socket.shutdown(std::net::Shutdown::Both);
    drop(t);
    Ok(())
}
fn wait_for_connection(listener: &UnixListener, stop: &UnixStream) -> std::io::Result<bool> {
    let mut fds = [listener.as_raw_fd(), stop.as_raw_fd()].map(|fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    });
    loop {
        // Both descriptors remain borrowed for the entire blocking call.
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, -1) } < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        if fds[1].revents != 0 {
            return Ok(false);
        }
        if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return Err(std::io::Error::other("agent listener unavailable"));
        }
        if fds[0].revents & libc::POLLIN != 0 {
            return Ok(true);
        }
    }
}

fn serve() -> Result<()> {
    configured_video_fps_limit()?;
    let desktop = discovery::environment();
    let dir = runtime()?;
    let sock = dir.join("agent.sock");
    if sock.exists() {
        if UnixStream::connect(&sock).is_ok() {
            bail!("agent already running")
        }
        fs::remove_file(&sock)?;
    }
    let auth = dir.join("Xauthority");
    OpenOptions::new().create(true).append(true).open(&auth)?;
    fs::set_permissions(&auth, fs::Permissions::from_mode(0o600))?;
    std::env::set_var("XAUTHORITY", &auth);
    let apps = catalog()?;
    let listener = UnixListener::bind(&sock)?;
    fs::set_permissions(&sock, fs::Permissions::from_mode(0o600))?;
    adaptive::recover(&dir, &desktop, &apps)?;
    let (stop, wake) = UnixStream::pair()?;
    signal_hook::low_level::pipe::register(signal_hook::consts::SIGINT, wake.try_clone()?)?;
    signal_hook::low_level::pipe::register(signal_hook::consts::SIGTERM, wake)?;
    listener.set_nonblocking(true)?;
    let sharing = fs::read(dir.join("sharing-enabled")).map_or(true, |bytes| bytes == b"1");
    let takeover = paneferry_audio::linux::Takeover::new(&dir, sharing);
    let state = Arc::new(Mutex::new(State {
        operations: Arc::new(Mutex::new(())),
        device_id: paneferry_core::node::device_id(&dir)?,
        sharing,
        takeover: takeover.clone(),
        sessions: HashMap::new(),
        requests: HashMap::new(),
        desktop_requests: HashMap::new(),
        apps: Arc::new(apps),
        desktop_apps: Arc::default(),
        desktop_catalog_initialized: false,
        desktop,
        inventory: Arc::default(),
        desktop_input: desktop_input::Manager::new(dir.clone()),
        runtime: dir,
    }));
    eprintln!("paneferry-agent listening on private user socket");
    let result = accept_clients(&listener, &stop, &state);
    STOP.store(true, Ordering::SeqCst);
    wayland::stop_inventory();
    result?;
    takeover.set_sharing(false);
    {
        let mut st = state.lock().unwrap();
        for session in st.sessions.values() {
            let mut s = session.lock().unwrap();
            s.restore_windows();
            for mut c in s.children.drain(..).rev() {
                stop_child(&mut c);
            }
        }
        st.sessions.clear();
    }
    fs::remove_file(sock)?;
    Ok(())
}

fn accept_clients(
    listener: &UnixListener,
    stop: &UnixStream,
    state: &Arc<Mutex<State>>,
) -> Result<()> {
    while wait_for_connection(listener, stop)? {
        match listener.accept() {
            Ok((s, _)) => {
                // Leave discovery/control slots available when all 16 video
                // controllers are attached; otherwise the inventory starves.
                if CLIENTS.fetch_add(1, Ordering::SeqCst) >= 24 {
                    CLIENTS.fetch_sub(1, Ordering::SeqCst);
                    continue;
                }
                let st = state.clone();
                thread::spawn(move || {
                    struct Count;
                    impl Drop for Count {
                        fn drop(&mut self) {
                            CLIENTS.fetch_sub(1, Ordering::SeqCst);
                        }
                    }
                    let _count = Count;
                    if let Err(_e) = client(s, st) {
                        eprintln!("client disconnected or protocol rejected");
                    }
                });
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) =>
            {
                continue
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn random_id() -> Result<String> {
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b.iter().map(|v| format!("{v:02x}")).collect())
}
// Both application and desktop launches share the same live-session budget.
// Keep request history, so retries of retired sessions receive a terminal error.
fn retire_exited_sessions(st: &mut State) -> Result<()> {
    for session in st.sessions.values() {
        session.lock().unwrap().has_exited()?;
    }
    st.sessions
        .retain(|_, session| !session.lock().unwrap().exited);
    Ok(())
}
fn start_desktop(st: &mut State, monitor_id: &str, req: &str) -> Result<Arc<Mutex<Session>>> {
    if !identifier(monitor_id) || !identifier(req) {
        bail!("invalid desktop request")
    }
    if st.requests.contains_key(req) {
        bail!("request id conflict")
    }
    if let Some((remembered_monitor, id)) = st.desktop_requests.get(req) {
        if remembered_monitor != monitor_id {
            bail!("request id conflict")
        }
        let session = st.sessions.get(id).cloned().context("session expired")?;
        {
            let mut current = session.lock().unwrap();
            if current.has_exited()? {
                bail!("session exited; use a new request id to start again")
            }
            if current.controller {
                bail!("session already controlled")
            }
        }
        return Ok(session);
    }
    if st.desktop_requests.len() >= 4096 {
        bail!("request history limit reached; restart after saving work")
    }
    retire_exited_sessions(st)?;
    let mut previous = None;
    for session in st.sessions.values() {
        let mut current = session.lock().unwrap();
        if !current.has_exited()? && current.desktop_monitor.as_deref() == Some(monitor_id) {
            previous = Some(session.clone());
            break;
        }
    }
    if let Some(session) = previous {
        let current = session.lock().unwrap();
        if current.controller {
            bail!("session already controlled")
        }
        st.desktop_requests
            .insert(req.into(), (monitor_id.into(), current.id.clone()));
        drop(current);
        return Ok(session);
    }
    if st.sessions.len() >= 16 {
        bail!("active session limit reached")
    }
    let monitor = desktop::monitors()?
        .into_iter()
        .find(|m| m.id == monitor_id)
        .context("desktop_monitor_unavailable")?;
    let desktop = discovery::desktops(&st.desktop, &[])
        .into_iter()
        .next()
        .context("desktop_input_unavailable")?;
    let backend = desktop::Backend::connect(monitor, st.desktop_input.lease(), &desktop)?;
    let id = random_id()?;
    let session = Arc::new(Mutex::new(Session {
        adaptive: None,
        scene: None,
        window_lifetime: Default::default(),
        last_existing_window_check: None,
        id: id.clone(),
        app_id: format!("screen-{monitor_id}"),
        display: 0,
        scale_factor: 1,
        backend: Some(Box::new(backend)),
        children: vec![],
        controller: false,
        exited: false,
        existing: None,
        root_window: None,
        private_authority: None,
        secrets_bus: None,
        wayland: false,
        desktop_monitor: Some(monitor_id.into()),
    }));
    st.desktop_requests
        .insert(req.into(), (monitor_id.into(), id.clone()));
    st.sessions.insert(id, session.clone());
    Ok(session)
}
fn running_application(
    st: &mut State,
    app_id: &str,
    discovery: &mut wayland::ApplicationDiscovery,
) -> Result<(Option<String>, Option<String>)> {
    let sources = discovery::desktops(&st.desktop, &st.apps);
    let excluded = st
        .sessions
        .values()
        .filter_map(|session| {
            let s = session.lock().unwrap();
            (s.existing.is_none() && s.desktop_monitor.is_none()).then_some(s.display)
        })
        .collect::<Vec<_>>();
    let x11 = discovery::running(
        &sources,
        &st.desktop_apps,
        &excluded,
        &st.inventory.x11,
        false,
    )?
    .0;
    let native_inventory = discovery.inventory(&st.desktop_apps);
    let native_error = native_inventory.as_ref().err().map(ToString::to_string);
    let wayland = native_inventory
        .unwrap_or_default()
        .into_iter()
        .map(|target| (target.id(), target))
        .collect();
    st.inventory = Arc::new(WindowInventory { x11, wayland });
    let candidate = launch_policy::unique(
        st.inventory
            .x11
            .values()
            .filter(|target| target.app_id.as_deref() == Some(app_id))
            .map(|target| target.id.clone())
            .chain(
                st.inventory
                    .wayland
                    .values()
                    .filter(|t| t.catalog_id.as_deref() == Some(app_id))
                    .map(|t| t.id()),
            ),
    )?;
    Ok((candidate, native_error))
}

fn launch(
    st: &mut State,
    app_id: &str,
    req: &str,
    scale_factor: u8,
    scene: Option<paneferry_protocol::SceneSize>,
    mode: LaunchMode,
) -> Result<Arc<Mutex<Session>>> {
    paneferry_protocol::validate_scale(scale_factor)?;
    if let Some(scene) = scene {
        scene.validate(scale_factor)?;
    }
    if !identifier(app_id) || !identifier(req) {
        bail!("invalid launch request")
    }
    if st.desktop_requests.contains_key(req) {
        bail!("request id conflict")
    }
    if let Some(request) = st.requests.get(req) {
        if request.app_id != app_id
            || request.scale_factor != scale_factor
            || request.scene != scene
            || request.mode != mode
        {
            bail!("request id conflict")
        }
        if let Some(id) = &request.session_id {
            let s = st.sessions.get(id).context("session expired")?.clone();
            {
                let mut s = s.lock().unwrap();
                if s.has_exited()? {
                    bail!("session exited; use a new request id to start again")
                }
            }
            return Ok(s);
        }
    }
    retire_exited_sessions(st)?;
    if st.requests.len() >= 4096 && !st.requests.contains_key(req) {
        bail!("request history limit reached; restart after saving work")
    }
    // App tiles continue existing work, including detached independent sessions.
    // Requests are scoped to this publisher; no name-based cross-device matching.
    if let Some(session) = launch_policy::unique(
        st.sessions
            .values()
            .filter(|session| {
                let session = session.lock().unwrap();
                session.desktop_monitor.is_none()
                    && session.app_id == app_id
                    && match mode {
                        LaunchMode::Auto => true,
                        LaunchMode::Desktop => session.existing.is_some(),
                        LaunchMode::Isolated => session.existing.is_none(),
                    }
            })
            .cloned(),
    )? {
        let mut s = session.lock().unwrap();
        if s.controller {
            bail!("session already controlled")
        }
        if s.scene == scene && (scene.is_none() || s.scale_factor == scale_factor) {
            st.remember_launch(req, app_id, scale_factor, scene, mode, Some(&s.id));
            drop(s);
            return Ok(session);
        }
        if s.existing.is_none() || s.root_window.is_none() {
            bail!("session_mode_conflict")
        }
        if !s.wayland {
            // Do not retire a detached raw-X11 session until the requested
            // compositor presentation has passed its read-only capability check.
            let source = st
                .inventory
                .x11
                .get(app_id)
                .context("application_scene_unavailable")?;
            let desktop = discovery::desktops(&st.desktop, &[])
                .into_iter()
                .next()
                .context("desktop_input_unavailable")?;
            wayland::x11_scene_target(source, &desktop, &st.desktop_apps)?;
        }
        let old_id = s.id.clone();
        s.exited = true; // Concurrent resume must not acquire the retiring lease.
        let retired_backend = s.backend.take();
        drop(s);
        st.sessions.remove(&old_id);
        // Drop the old compositor lease before acquiring the new presentation.
        // This session owns no application process; the source keeps running.
        drop(retired_backend);
    }
    if app_id.starts_with("desktop-") && !st.desktop_apps.iter().any(|a| a.id == app_id) {
        st.desktop_apps = Arc::new(discovery::applications()?);
        st.desktop_catalog_initialized = true;
    }
    let discovered = st
        .desktop_apps
        .iter()
        .find(|a| a.id == app_id)
        .map(|app| app.resolve(mode))
        .transpose()?;
    let target_id = if mode == LaunchMode::Isolated {
        None
    } else if let Some(app) = &discovered {
        let mut discovery = wayland::ApplicationDiscovery::default();
        let (mut candidate, native_error) = running_application(st, app_id, &mut discovery)?;
        if mode == LaunchMode::Desktop && candidate.is_none() {
            if st.sessions.len() >= 16 {
                bail!("active session limit reached")
            }
            if !st.requests.contains_key(req) {
                discovery.activate_application(&app.desktop_id)?;
                st.remember_launch(req, app_id, scale_factor, scene, mode, None);
            }
            let deadline = Instant::now() + Duration::from_secs(6);
            while candidate.is_none() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(150));
                candidate = running_application(st, app_id, &mut discovery)?.0;
            }
            if candidate.is_none() {
                bail!("application window pending")
            }
        }
        if candidate.is_none() && wayland::native_process_running(app) {
            bail!(
                "{}",
                native_error
                    .as_deref()
                    .unwrap_or("no X11 windows belong to the approved process")
            )
        }
        candidate
    } else {
        Some(app_id.to_owned())
    };
    let native_target = target_id
        .as_ref()
        .and_then(|id| st.inventory.wayland.get(id))
        .cloned();
    let scene_source = if scene.is_some() && native_target.is_none() {
        target_id
            .as_ref()
            .and_then(|id| st.inventory.x11.get(id))
            .cloned()
    } else {
        None
    };
    let scene_target = if let Some(source) = &scene_source {
        let desktop = discovery::desktops(&st.desktop, &[])
            .into_iter()
            .next()
            .context("desktop_input_unavailable")?;
        Some(wayland::x11_scene_target(
            source,
            &desktop,
            &st.desktop_apps,
        )?)
    } else {
        None
    };
    if let Some(target) = native_target.or(scene_target) {
        for session in st.sessions.values().cloned().collect::<Vec<_>>() {
            let mut s = session.lock().unwrap();
            if s.desktop_monitor.is_some() {
                continue;
            }
            if scene_source.as_ref().is_some_and(|source| {
                !s.wayland
                    && s.display == source.desktop.display
                    && (s
                        .backend
                        .as_ref()
                        .is_some_and(|backend| backend.includes_window(source.window_id))
                        || s.existing.as_ref() == Some(&source.identity) && s.root_window.is_none())
            }) {
                bail!("session already controlled")
            }
            if s.wayland
                && s.existing.as_ref() == Some(&target.identity)
                && s.root_window == Some(target.info.window_id)
            {
                if s.controller {
                    bail!("session already controlled")
                }
                if s.scene == scene && (scene.is_none() || s.scale_factor == scale_factor) {
                    st.remember_launch(req, app_id, scale_factor, scene, mode, Some(&s.id));
                    return Ok(session.clone());
                }
                let old_id = s.id.clone();
                s.exited = true;
                let retired_backend = s.backend.take();
                drop(s);
                st.sessions.remove(&old_id);
                drop(retired_backend);
            }
        }
        if st.sessions.len() >= 16 {
            bail!("active session limit reached")
        }
        let desktop = discovery::desktops(&st.desktop, &[])
            .into_iter()
            .next()
            .context("desktop_input_unavailable")?;
        let backend = wayland::Backend::connect(
            target.clone(),
            st.desktop_input.lease(),
            &desktop,
            scale_factor,
            scene,
        )?;
        let id = random_id()?;
        let session = Arc::new(Mutex::new(Session {
            adaptive: scene
                .is_none()
                .then(|| adaptive::Windows::new(&st.runtime, adaptive::Source::Wayland)),
            scene,
            window_lifetime: Default::default(),
            last_existing_window_check: None,
            id: id.clone(),
            app_id: app_id.into(),
            display: 0,
            scale_factor: if scene.is_some() { scale_factor } else { 1 },
            backend: Some(Box::new(backend)),
            children: vec![],
            controller: false,
            exited: false,
            existing: Some(target.identity),
            root_window: Some(target.info.window_id),
            private_authority: None,
            secrets_bus: None,
            wayland: true,
            desktop_monitor: None,
        }));
        st.remember_launch(req, app_id, scale_factor, scene, mode, Some(&id));
        st.sessions.insert(id, session.clone());
        return Ok(session);
    }
    if scene.is_some() {
        bail!("application_scene_unavailable")
    }
    let target = target_id.as_ref().and_then(|id| st.inventory.x11.get(id));
    let root_window = target.map(|target| target.window_id);
    let app = if let Some(target) = target {
        if process_identity(target.identity.pid).ok().as_ref() != Some(&target.identity) {
            bail!("approved existing process unavailable")
        }
        target.app()
    } else if let Some(desktop) = &discovered {
        desktop.app()
    } else {
        st.apps
            .iter()
            .find(|a| a.id == app_id)
            .cloned()
            .context("app not approved")?
    };
    if let Some(existing) = &app.existing {
        if mode == LaunchMode::Isolated {
            bail!("launch mode unavailable")
        }
        let identity = process_identity(existing.process_id)
            .context("approved existing process unavailable")?;
        if root_window.is_none() && identity.executable != fs::canonicalize(&app.executable)? {
            bail!("existing process does not match approved executable")
        }
        for session in st.sessions.values().cloned().collect::<Vec<_>>() {
            let s = session.lock().unwrap();
            if s.wayland {
                continue;
            }
            if s.display == existing.display
                && s.root_window != root_window
                && root_window.is_some_and(|window| {
                    s.backend
                        .as_ref()
                        .is_some_and(|backend| backend.includes_window(window))
                })
            {
                bail!("session already controlled")
            }
            if s.existing.as_ref() == Some(&identity)
                && s.display == existing.display
                && (s.root_window == root_window
                    || s.root_window.is_none()
                    || root_window.is_none())
            {
                if s.root_window != root_window {
                    bail!("session already controlled")
                }
                if s.controller {
                    bail!("session already controlled")
                }
                if s.scene != scene {
                    bail!("session_mode_conflict")
                }
                st.remember_launch(req, app_id, scale_factor, scene, mode, Some(&s.id));
                return Ok(session.clone());
            }
        }
        if st.sessions.len() >= 16 {
            bail!("active session limit reached")
        }
        let mut backend = Backend::connect_existing(
            existing.display,
            std::path::Path::new(&existing.xauthority),
            existing.process_id,
        )?;
        if backend.is_xwayland()? {
            // The user's portal controls the graphical login, not an arbitrary
            // nested compositor from a custom entry. Never send its coordinates
            // to a different desktop merely because both servers use Xwayland.
            if !discovery::desktops(&st.desktop, &[])
                .iter()
                .any(|desktop| desktop.display == existing.display)
            {
                bail!("desktop_input_unavailable")
            }
            backend.set_desktop_input(st.desktop_input.lease());
            if let Some(window) = root_window {
                if let Some(geometry) = wayland::X11Geometry::connect(existing.process_id, window)?
                {
                    backend.set_desktop_geometry(geometry);
                }
            }
        }
        backend.set_scale_factor(existing.scale_factor)?;
        if let Some(window) = root_window {
            backend.restrict_to_window(window)?;
        }
        if backend.scan()?.is_empty() {
            bail!("no X11 windows belong to the approved process")
        }
        let backend = backend::LogicalX11::new(backend)?;
        let id = random_id()?;
        let session = Arc::new(Mutex::new(Session {
            adaptive: Some(adaptive::Windows::new(
                &st.runtime,
                adaptive::Source::Desktop(existing.display),
            )),
            scene: None,
            window_lifetime: Default::default(),
            last_existing_window_check: None,
            id: id.clone(),
            app_id: app_id.into(),
            display: existing.display,
            scale_factor: existing.scale_factor,
            backend: Some(Box::new(backend)),
            children: vec![],
            controller: false,
            exited: false,
            existing: Some(identity),
            root_window,
            private_authority: None,
            secrets_bus: None,
            wayland: false,
            desktop_monitor: None,
        }));
        st.remember_launch(req, app_id, scale_factor, scene, mode, Some(&id));
        st.sessions.insert(id, session.clone());
        return Ok(session);
    }
    if mode == LaunchMode::Desktop {
        bail!("launch mode unavailable")
    }
    if st.sessions.len() >= 16 {
        bail!("active session limit reached")
    }
    let display = (100..1000)
        .find(|d| {
            !std::path::Path::new(&format!("/tmp/.X11-unix/X{d}")).exists()
                && !st
                    .sessions
                    .values()
                    .any(|s| s.lock().unwrap().display == *d)
        })
        .context("no display available")?;
    let id = random_id()?;
    let mut s = Session {
        adaptive: Some(adaptive::Windows::new(
            &st.runtime,
            adaptive::Source::Isolated(display),
        )),
        scene: None,
        window_lifetime: Default::default(),
        last_existing_window_check: None,
        id: id.clone(),
        app_id: app_id.into(),
        display,
        scale_factor,
        backend: None,
        children: vec![],
        controller: false,
        exited: false,
        existing: None,
        root_window: None,
        private_authority: None,
        secrets_bus: None,
        wayland: false,
        desktop_monitor: None,
    };
    let disp = format!(":{display}");
    let dpi = (u16::from(scale_factor) * 96).to_string();
    let auth = st.runtime.join("Xauthority");
    let cookie = random_id()?;
    if !Command::new("xauth")
        .arg("-f")
        .arg(&auth)
        .args(["add", &disp, "MIT-MAGIC-COOKIE-1", &cookie])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?
        .success()
    {
        bail!("xauth failed")
    }
    s.children.push(
        Command::new("Xvfb")
            .args([
                &disp,
                "-screen",
                "0",
                // Tall/portrait clients may have a minimum height above 2160.
                // The backing desktop accommodates either frame dimension;
                // each published frame still has the independent 8 MP budget.
                "4096x4096x24",
                "-dpi",
                &dpi,
                "-nolisten",
                "tcp",
                "-auth",
            ])
            .arg(&auth)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("Xvfb not installed")?,
    );
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(mut b) = Backend::connect(&disp) {
            b.set_private_display_dpi(scale_factor)?;
            b.set_scale_factor(scale_factor)?;
            b.enable_video_capture(video::gpu_available())?;
            s.backend = Some(Box::new(b));
            break;
        }
        if Instant::now() > until {
            bail!("Xvfb readiness timeout")
        };
        thread::sleep(Duration::from_millis(50));
    }
    s.children.push(
        Command::new("openbox")
            .env("DISPLAY", &disp)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("openbox not installed")?,
    );
    thread::sleep(Duration::from_millis(250));
    let mut application_args = Vec::new();
    if fs::canonicalize(&app.executable).ok().is_some_and(|path| {
        [
            std::path::Path::new("/usr/bin/xterm"),
            std::path::Path::new("/usr/bin/uxterm"),
        ]
        .contains(&path.as_path())
    }) {
        // Per-instance Xt resources, not ~/.Xresources or the desktop resource DB.
        // Bare xterm has no Ctrl+Shift+C/V bindings and Ctrl+V quotes the next key.
        application_args.extend(["-xrm", r"*VT100*translations: #override \n Ctrl Shift <Key>C: copy-selection(CLIPBOARD) \n Ctrl Shift <Key>V: insert-selection(CLIPBOARD)"]);
    }
    application_args.extend(app.argv.iter().map(String::as_str));
    let scale_argument = discovered
        .as_ref()
        .and_then(|app| app.scale_argument(scale_factor));
    if let Some(argument) = &scale_argument {
        application_args.push(argument);
    }
    let mut command = Command::new("dbus-run-session");
    command.arg("--");
    if let Some(snap) = discovered.as_ref().and_then(|app| app.snap.as_ref()) {
        use std::os::unix::fs::PermissionsExt;
        let directory = home()?.join("snap").join(snap).join("common/lan-remoteapp");
        fs::create_dir_all(&directory)?;
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
        let authority = directory.join(format!("Xauthority-{}", s.id));
        s.private_authority = Some(authority.clone());
        if !Command::new("/usr/bin/xauth")
            .arg("-f")
            .arg(&auth)
            .arg("extract")
            .arg(&authority)
            .arg(&disp)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?
            .success()
        {
            bail!("xauth failed")
        }
        fs::set_permissions(&authority, fs::Permissions::from_mode(0o600))?;
        command = Command::new("/usr/bin/systemd-run");
        command
            .args(["--user", "--scope", "--collect", "--quiet"])
            .arg(&app.executable)
            .args(&application_args)
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path=/run/user/{}/bus", unsafe { libc::geteuid() }),
            )
            .env("XAUTHORITY", authority);
    } else if app.session_bus == SessionBus::DesktopSecrets {
        let bus = session_bus::SecretsBus::start(&st.runtime, &s.id)
            .map_err(|_| anyhow::anyhow!("desktop_secrets_unavailable"))?;
        command = Command::new(&app.executable);
        command
            .args(&application_args)
            .env("DBUS_SESSION_BUS_ADDRESS", bus.address());
        s.secrets_bus = Some(bus);
    } else {
        command.arg(&app.executable).args(&application_args);
    }
    if let Some(cwd) = discovered.as_ref().and_then(|app| app.cwd.as_ref()) {
        command.current_dir(cwd);
    }
    s.children.push(
        command
            .env("DISPLAY", &disp)
            .env_remove("WAYLAND_DISPLAY")
            .env("GDK_BACKEND", "x11")
            .env("QT_QPA_PLATFORM", "xcb")
            // Composition belongs to the controller, not a desktop IM daemon.
            .env("GTK_IM_MODULE", "gtk-im-context-simple")
            .env("QT_IM_MODULE", "compose")
            .env("XMODIFIERS", "@im=none")
            .env("DISABLE_WAYLAND", "1")
            .env("MOZ_ENABLE_WAYLAND", "0")
            .env("GDK_SCALE", scale_factor.to_string())
            // Xft.dpi already carries the logical DPI. GTK's pixel scaling
            // needs the inverse text adjustment; Qt 5 needs high-DPI enabled,
            // but Qt must not multiply it by an additional forced factor.
            .env("GDK_DPI_SCALE", if scale_factor == 2 { "0.5" } else { "1" })
            .env("QT_ENABLE_HIGHDPI_SCALING", "1")
            .env_remove("QT_SCALE_FACTOR")
            .env_remove("QT_FONT_DPI")
            .env_remove("QT_SCREEN_SCALE_FACTORS")
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("application start failed")?,
    );
    let session = Arc::new(Mutex::new(s));
    st.remember_launch(req, app_id, scale_factor, scene, mode, Some(&id));
    st.sessions.insert(id, session.clone());
    Ok(session)
}

fn wait_for_window(session: &Arc<Mutex<Session>>) -> Result<()> {
    {
        let mut s = session.lock().unwrap();
        if s.controller {
            bail!("session already controlled")
        }
        if let Some(backend) = &mut s.backend {
            backend.retry_window_adjustments();
        }
    }
    let started = Instant::now();
    loop {
        {
            let mut s = session.lock().unwrap();
            if s.controller {
                bail!("session already controlled")
            }
            if s.has_exited()? {
                bail!("application exited before creating a window")
            }
            if s.scan_windows()?.iter().any(|window| window.visible) {
                return Ok(());
            }
        }
        // Preserve the session and request key: a slow application may still
        // finish starting. Retrying must not spawn or kill another process.
        if started.elapsed() >= Duration::from_secs(10) {
            bail!("application window pending")
        }
        thread::sleep(Duration::from_millis(50));
    }
}
struct Lease(Arc<Mutex<Session>>);
impl Drop for Lease {
    fn drop(&mut self) {
        if let Ok(mut s) = self.0.lock() {
            s.controller = false;
            s.restore_windows();
            if let Some(b) = &mut s.backend {
                b.cancel_text();
            }
            if let Some(b) = &s.backend {
                b.release_all();
            }
        }
    }
}
fn acquire(session: Arc<Mutex<Session>>, color: paneferry_protocol::ColorMode) -> Result<Lease> {
    let mut s = session.lock().unwrap();
    if s.has_exited()? {
        bail!("session exited")
    }
    if s.controller {
        bail!("session already controlled")
    };
    if let Some(backend) = &mut s.backend {
        backend.set_video_color(color)?;
        backend.retry_window_adjustments();
        backend.prepare_input();
        backend.resume_capture();
    }
    s.controller = true;
    drop(s);
    Ok(Lease(session))
}
fn send(out: &mut output::Output, value: Value, session: &str) -> Result<()> {
    out.message(value, session)
}
fn win_value(w: &Window, kind: &str, existing: bool, desktop: bool) -> Value {
    let mut v = serde_json::to_value(w).unwrap();
    v["type"] = json!(kind);
    // Scale is a launch preference, not a measurement of GTK/Qt/Chromium UI.
    v["scale_mode"] = json!(if desktop || existing {
        "source"
    } else {
        "requested"
    });
    if w.role == "session" {
        v["surface_type"] = json!("session");
    }
    if desktop {
        v["surface_type"] = json!("desktop");
    }
    v
}
/// Leave idle reads unbounded. Only a fragmented request needs a socket
/// timeout, recomputed against its original deadline on each buffer refill.
struct RequestStream {
    socket: UnixStream,
    deadline: Option<Instant>,
}
impl Read for RequestStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let Some(deadline) = self.deadline else {
            return self.socket.read(buf);
        };
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or(std::io::ErrorKind::TimedOut)?;
        self.socket.set_read_timeout(Some(remaining))?;
        let result = self.socket.read(buf);
        self.socket.set_read_timeout(None)?;
        result
    }
}

/// Presentation acknowledgements describe the client/network, not time spent
/// behind capture or window maintenance. Apply them on arrival; input and all
/// other control requests retain their original bounded FIFO and wake socket.
fn read_requests(
    input: UnixStream,
    tx: mpsc::SyncSender<Request>,
    mut notify: UnixStream,
    mut acknowledge: impl FnMut(u64),
) {
    let mut input = BufReader::new(RequestStream {
        socket: input,
        deadline: None,
    });
    let mut first = true;
    loop {
        // Binary frames only travel to the receiver. Reject a NUL request
        // immediately, even if the peer never sends the rest of a header.
        input.get_mut().deadline = None;
        if !matches!(input.fill_buf(), Ok([first_byte, ..]) if *first_byte != 0) {
            break;
        }
        input.get_mut().deadline = Some(Instant::now() + Duration::from_secs(15));
        match read_line_limit(&mut input, 65536) {
            Ok(Some(line)) if line.len() <= 65536 => {
                let request = paneferry_protocol::parse_request(&line).or_else(|error| {
                    // Reply in writer order without mapping malformed input to a valid mode.
                    let value: Value = serde_json::from_slice(&line)?;
                    if value["version"] == 1
                        && matches!(
                            value["type"].as_str(),
                            Some("audio.mode" | "audio.subscribe")
                        )
                    {
                        Ok(Request::InvalidAudio)
                    } else {
                        Err(error)
                    }
                });
                match request {
                    Ok(req) => {
                        // The first message still reaches the hello validator.
                        if !first {
                            if let Request::VideoFeedback { frame_id } = req {
                                acknowledge(frame_id);
                                continue;
                            }
                        }
                        first = false;
                        if tx.send(req).is_err() {
                            break;
                        }
                        let _ = notify.write(&[1]);
                    }
                    Err(_) => break,
                }
            }
            _ => break,
        }
    }
}
fn client(out: UnixStream, state: Arc<Mutex<State>>) -> Result<()> {
    let video_fps_limit = configured_video_fps_limit()?;
    struct Shutdown(UnixStream);
    impl Drop for Shutdown {
        fn drop(&mut self) {
            let _ = self.0.shutdown(std::net::Shutdown::Both);
        }
    }
    let _shutdown = Shutdown(out.try_clone()?);
    // Darwin inherits O_NONBLOCK from the listener. The dedicated reader
    // must wait for the next request rather than treating EAGAIN as EOF.
    out.set_nonblocking(false)?;
    out.set_write_timeout(Some(Duration::from_secs(3)))?;
    let input = out.try_clone()?;
    let (tx, rx) = mpsc::sync_channel(16);
    let (mut wake, notify) = UnixStream::pair()?;
    wake.set_nonblocking(true)?;
    notify.set_nonblocking(true)?;
    let mut out = output::Output::new(out)?;
    let feedback = out.feedback_handle();
    let reader =
        thread::spawn(move || read_requests(input, tx, notify, |id| feedback.acknowledge(id)));
    match rx.recv_timeout(Duration::from_secs(10))? {
        Request::Hello { version: 1 } => {}
        _ => bail!("hello version 1 required"),
    }
    let mut capabilities = vec![
        LOCAL_BINARY_FRAME_CAPABILITY,
        paneferry_protocol::ADAPTIVE_WINDOW,
        "application.scene",
        "catalog",
        "app.launch_mode",
        "display.scale",
        "input.pointer",
        "input.key",
        "input.authorization",
        "input.text.commit",
        "clipboard.paste",
        "clipboard.copy",
        "clipboard.cut",
        "clipboard.bundle",
        "session.resume",
        "session.list",
        "app.discovery",
        "window.list",
        paneferry_protocol::WINDOW_LIST_LITE,
        "desktop.monitor",
        "node.info",
        "peer.reverse",
    ];
    #[cfg(target_os = "linux")]
    capabilities.push("display.extension.receive.v1");
    if video::available() {
        capabilities.push("native.h264");
        capabilities.push("video.qos");
        capabilities.push("video.activity");
        capabilities.push("video.keyframe");
        capabilities.push("video.color.444-atlas-v1");
        capabilities.push("video.color.444-atlas-v2");
        capabilities.push("video.color.444-atlas-v3");
    }
    if audio::available() {
        capabilities.extend([
            paneferry_audio::CAPABILITY,
            paneferry_audio::TAKEOVER_CAPABILITY,
        ]);
    }
    send(
        &mut out,
        json!({"type":"hello","capabilities":capabilities,
               "video_max_fps": if video::available() { Some(video_fps_limit) } else { None }}),
        "",
    )?;
    let mut last_capture = Instant::now() - Duration::from_secs(1);
    let mut last_scan = last_capture;
    let mut last_window_action = last_capture;
    let mut lease: Option<Lease> = None;
    let mut input_status = None;
    let mut exit_notified = false;
    let mut known: HashMap<u32, Window> = HashMap::new();
    let mut retry_windows = HashSet::new();
    // A dropped controller must also drop its uncommitted resizes. Only the
    // latest size per window can be retried on a subsequent live scan.
    let mut pending_sizes = VecDeque::new();
    let mut adaptive_requested = false;
    let mut restored_metadata = HashSet::new();
    let mut pending_request = None;
    let mut video_activity = VideoActivity::Foreground;
    let mut video_color = paneferry_protocol::ColorMode::Compatible;
    let mut video_enabled = false;
    while !STOP.load(Ordering::SeqCst) {
        if lease.is_some() && !state.lock().unwrap().sharing {
            send(
                &mut out,
                json!({"type":"error","code":"sharing_disabled"}),
                "",
            )?;
            break;
        }
        let mut text_pending = false;
        let mut click_copy_delay = None;
        let mut capture_fd = None;
        let mut capture_completion_fd = None;
        let mut capture_prepare_delay = None;
        let mut capture_is_paced = false;
        let mut maintenance_ready = true;
        let mut capture_events_pending = false;
        let mut capture_pending = false;
        let mut metadata_ready = false;
        let mut event_driven_metadata = false;
        if let Some(l) = &lease {
            let mut s = l.0.lock().unwrap();
            let sid = s.id.clone();
            event_driven_metadata = s.scene.is_some();
            if !s.has_exited()? {
                if let Some(b) = &mut s.backend {
                    event_driven_metadata |= b.metadata_events();
                    for id in out.take_refreshes() {
                        if b.windows().contains_key(&id) {
                            retry_windows.insert(id);
                            b.refresh_window(id);
                        }
                    }
                    if b.text_pending()
                        && (reader.is_finished()
                            || matches!(pending_request, Some(Request::Detach {})))
                    {
                        break;
                    }
                    if let Err(error) = b.pump_text() {
                        eprintln!("controller text delivery failed: {error}");
                        send(
                            &mut out,
                            json!({"type":"error","code":"controller_text_failed","message":"application did not accept controller text"}),
                            &sid,
                        )?;
                    }
                    let cutting = b.cut_pending();
                    match b.pump_copy() {
                        Ok(Some(copy)) => {
                            let value = if let Some(id) = copy.bundle {
                                json!({"type":"clipboard.bundle","window_id":copy.window_id,"request_id":copy.request_id,"transfer_id":id})
                            } else {
                                json!({"type":"clipboard.data","window_id":copy.window_id,"request_id":copy.request_id,"text":copy.text})
                            };
                            send(&mut out, value, &sid)?;
                        }
                        Err(_) => send(
                            &mut out,
                            json!({"type":"error","code":if cutting {"clipboard_cut_failed"} else {"clipboard_copy_failed"},"message":"application did not provide selected text"}),
                            &sid,
                        )?,
                        Ok(None) => {}
                    }
                    text_pending = b.text_pending();
                    if let Some(click) = b.pump_click_copy() {
                        send(
                            &mut out,
                            json!({"type":"clipboard.click.result","window_id":click.window_id,
                            "request_id":click.request_id,"text":click.text}),
                            &sid,
                        )?;
                    }
                    click_copy_delay = b.click_copy_delay();
                    // Drain readiness without copying pixels. Requests already
                    // queued (or waking poll) must run before preparing pixels.
                    b.pump_capture_events(false)?;
                    capture_fd = Some(b.event_fd());
                    capture_completion_fd = b.capture_completion_fd();
                    capture_is_paced = b.capture_is_paced();
                    capture_prepare_delay = if video_activity == VideoActivity::Suspended {
                        None
                    } else {
                        b.capture_delay(out.frame_interval())
                    };
                    maintenance_ready = b.maintenance_ready();
                    capture_events_pending = b.events_pending()?;
                    capture_pending = visible_capture_pending(b.as_ref());
                    metadata_ready = b.metadata_ready();
                }
            }
        }
        // Preserve ordering: later keys/clicks cannot overtake a text paste.
        let req = if text_pending {
            // Wake as soon as selection data arrives; retain a bounded timeout
            // for deadlines and shutdown instead of sleeping between each round trip.
            if let Some(fd) = capture_fd {
                let mut events = [
                    libc::pollfd {
                        fd,
                        events: libc::POLLIN,
                        revents: 0,
                    },
                    libc::pollfd {
                        fd: capture_completion_fd.unwrap_or(-1),
                        events: libc::POLLIN,
                        revents: 0,
                    },
                ];
                unsafe {
                    libc::poll(
                        events.as_mut_ptr(),
                        2,
                        if capture_events_pending { 0 } else { 5 },
                    );
                }
            }
            None
        } else if pending_request.is_some() {
            pending_request.take()
        } else {
            let frame_interval = out.frame_interval();
            let scan_delay = if !maintenance_ready {
                // Completion normally wakes this immediately. Keep a bounded
                // health/shutdown check if an X server stops replying.
                IDLE_SCAN_INTERVAL
            } else if metadata_ready {
                Duration::ZERO
            } else {
                scan_interval(
                    lease.is_some(),
                    !known.is_empty(),
                    last_window_action.elapsed() < Duration::from_millis(500),
                    event_driven_metadata,
                )
                .saturating_sub(last_scan.elapsed())
            };
            let frame_delay = if capture_pending && video_activity != VideoActivity::Suspended {
                publication_delay(capture_is_paced, last_capture.elapsed(), frame_interval)
            } else {
                Duration::MAX
            };
            let timeout = if capture_events_pending {
                Duration::ZERO
            } else {
                scan_delay
                    .min(click_copy_delay.unwrap_or(Duration::MAX))
                    .min(frame_delay)
                    .min(capture_prepare_delay.unwrap_or(Duration::MAX))
            };
            match input_queue::receive(&rx, &mut wake, capture_fd, capture_completion_fd, timeout) {
                Ok(r) => Some(r),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(_) => break,
            }
        };
        if let Some(req) = req {
            if let Request::AudioSubscribe {
                mode,
                frame_samples: None | Some(480),
            } = req
            {
                if lease.is_none() && !video_enabled {
                    return audio::serve(&state, &rx, &mut out, mode);
                }
            }
            let req = input_queue::coalesce(req, &rx, &mut pending_request);
            if triggers_fast_scan(&req) {
                last_window_action = Instant::now();
            }
            let request_window = match &req {
                Request::Restore { window_id } => *window_id,
                Request::KeyFrame { window_id }
                | Request::Configure { window_id, .. }
                | Request::Text { window_id, .. } => Some(*window_id),
                _ => None,
            };
            let clipboard_failure = match &req {
                Request::Copy { .. } | Request::CopyBundle { cut: false, .. } => {
                    Some("clipboard_copy_failed")
                }
                Request::Cut { .. } | Request::CopyBundle { cut: true, .. } => {
                    Some("clipboard_cut_failed")
                }
                Request::Paste { .. } | Request::PasteBundle { .. } => {
                    Some("controller_text_failed")
                }
                _ => None,
            };
            let result: Result<()> = (|| {
                match req {
                    Request::LocalBinaryFrameEnable => out.enable_binary_frames()?,
                    Request::AudioSubscribe {
                        frame_samples: None | Some(480),
                        ..
                    } => {
                        bail!("audio requires a dedicated stream");
                    }
                    Request::AudioAck { .. } => bail!("no audio subscription"),
                    // Linux only advertises the default 480-sample format.
                    Request::AudioSubscribe { .. }
                    | Request::InvalidAudio
                    | Request::AudioMode { .. } => {
                        send(
                            &mut out,
                            json!({"type":"error","code":"invalid_request"}),
                            "",
                        )?;
                    }
                    Request::AudioReclaim {} => {
                        // Like sharing.set, only private agent.sock accepts this. The
                        // paired QUIC bridge rejects it before publisher dispatch.
                        let takeover = state.lock().unwrap().takeover.clone();
                        takeover.reclaim();
                        send(
                            &mut out,
                            json!({"type":"audio.reclaimed","active":false}),
                            "",
                        )?;
                    }
                    Request::NodeInfo {} => {
                        let st = state.lock().unwrap();
                        send(
                            &mut out,
                            json!({"type":"node.info","device_id":st.device_id,"platform":"linux",
                            "name":std::env::var("HOSTNAME").unwrap_or_else(|_|"Ubuntu".into()),
                            "publishing_supported":true,"receiving_supported":true,"sharing_enabled":st.sharing,
                            "audio_takeover_supported":audio::available(),"audio_takeover_active":st.takeover.active(),
                            "display_extension_receive":cfg!(target_os = "linux")}),
                            "",
                        )?;
                    }
                    Request::Sharing { enabled } => {
                        let mut st = state.lock().unwrap();
                        fs::write(
                            st.runtime.join("sharing-enabled"),
                            if enabled { b"1" } else { b"0" },
                        )?;
                        st.sharing = enabled;
                        st.takeover.set_sharing(enabled);
                        send(
                            &mut out,
                            json!({"type":"sharing.changed","enabled":enabled}),
                            "",
                        )?;
                    }
                    Request::EnableVideo {
                        codec: _,
                        max_fps,
                        feedback,
                        color,
                    } => {
                        video_enabled = true;
                        if lease.is_some() {
                            bail!("configure video before attaching")
                        }
                        if !video::available() {
                            bail!("video encoder unavailable")
                        }
                        let max_fps = max_fps.min(video_fps_limit);
                        out.enable_video_color(max_fps, feedback, color)?;
                        video_color = color;
                        send(
                            &mut out,
                            json!({"type":"video.ready", "codec":"h264", "max_fps":max_fps,"color":color}),
                            "",
                        )?;
                    }
                    Request::ConfigureVideo { max_fps } => {
                        out.configure_video(max_fps.min(video_fps_limit))?
                    }
                    Request::VideoActivity { state: activity } => {
                        out.activity(activity)?;
                        let previous = video_activity;
                        video_activity = activity;
                        if previous != activity && activity != VideoActivity::Suspended {
                            // Refresh even a static window, discard old capture
                            // candidates and admit the resumed frame immediately.
                            if let Some(l) = &lease {
                                if let Some(b) = l.0.lock().unwrap().backend.as_mut() {
                                    b.refresh_video();
                                }
                            }
                            last_capture = Instant::now() - Duration::from_secs(1);
                        }
                    }
                    Request::VideoFeedback { frame_id } => out.video_feedback(frame_id),
                    Request::Sessions {} => {
                        let active = state.lock().unwrap().sessions.clone();
                        let mut sessions = Vec::new();
                        for session in active.values() {
                            let mut s = session.lock().unwrap();
                            if let Some(summary) = s.listed()? {
                                sessions.push(summary);
                            }
                        }
                        sessions.sort_by(|a, b| {
                            a["session_id"].as_str().cmp(&b["session_id"].as_str())
                        });
                        send(
                            &mut out,
                            json!({"type":"session.list","sessions":sessions}),
                            "",
                        )?;
                    }
                    Request::List {} => {
                        if !state.lock().unwrap().sharing {
                            bail!("sharing disabled")
                        }
                        let result = discovery::applications();
                        let warning = result
                            .as_ref()
                            .err()
                            .map(|_| "application_discovery_unavailable");
                        let desktop_apps = Arc::new(result.unwrap_or_default());
                        let configured = {
                            let mut current = state.lock().unwrap();
                            current.desktop_apps = desktop_apps.clone();
                            current.desktop_catalog_initialized = true;
                            current.apps.clone()
                        };
                        let mut apps: Vec<_> =
                            desktop_apps.iter().map(|app| app.public()).collect();
                        apps.extend(configured.iter().map(|a| {
                            let launch_modes = if a.existing.is_none() { vec![LaunchMode::Isolated] } else { vec![] };
                            json!({"id":a.id,"name":a.name,"description":a.description,
                            "source":"custom","unavailable_reason":existing_unavailable_reason(a),"launch_modes":launch_modes})
                        }));
                        send(
                            &mut out,
                            json!({"type":"app.list","apps":apps,"discovery_supported":true,"discovery_error":warning}),
                            "",
                        )?;
                    }
                    Request::Desktops {} => {
                        if !state.lock().unwrap().sharing {
                            bail!("sharing disabled")
                        }
                        let found = desktop::monitors();
                        let monitors: Vec<_> = found
                            .as_ref()
                            .map(|list| list.iter().map(desktop::Monitor::public).collect())
                            .unwrap_or_default();
                        let unavailable_reason = found.err().map(|_| "desktop_monitor_unavailable");
                        send(
                            &mut out,
                            json!({"type":"desktop.list","monitors":monitors,
                            "unavailable_reason":unavailable_reason}),
                            "",
                        )?;
                    }
                    Request::Windows { include_icons } => {
                        let (desktop, configured, sessions, catalog, previous) = {
                            let st = state.lock().unwrap();
                            if !st.sharing {
                                bail!("sharing disabled")
                            }
                            (
                                st.desktop.clone(),
                                st.apps.clone(),
                                st.sessions.clone(),
                                st.desktop_catalog_initialized
                                    .then(|| st.desktop_apps.clone()),
                                st.inventory.clone(),
                            )
                        };
                        let desktop_apps = catalog.unwrap_or_else(|| {
                            // A restored controller may skip app.list. Prefer any
                            // catalog published while this slow discovery ran.
                            let apps = Arc::new(discovery::applications().unwrap_or_default());
                            let mut current = state.lock().unwrap();
                            if !current.desktop_catalog_initialized {
                                current.desktop_apps = apps;
                                current.desktop_catalog_initialized = true;
                            }
                            current.desktop_apps.clone()
                        });
                        let (sources, graphical) =
                            discovery::inventory_desktops(&desktop, &configured);
                        let excluded: Vec<_> = sessions
                            .values()
                            .filter_map(|session| {
                                let session = session.lock().unwrap();
                                (session.existing.is_none() && session.desktop_monitor.is_none())
                                    .then_some(session.display)
                            })
                            .collect();
                        let (running, connected) = discovery::running(
                            &sources,
                            &desktop_apps,
                            &excluded,
                            &previous.x11,
                            include_icons,
                        )?;
                        let native = wayland::compositor_inventory(&desktop_apps, include_icons);
                        let native_connected = native.is_ok();
                        let all_compositor = native.unwrap_or_default();
                        let x11_scenes: HashMap<_, _> = all_compositor
                            .iter()
                            .filter(|t| !t.info.native)
                            .filter_map(|t| t.info.xwindow.map(|xid| (xid, t)))
                            .collect();
                        let mut windows: Vec<_> = running
                            .values()
                            .map(|target| {
                                let compositor = x11_scenes.get(&target.window_id).filter(|t| {
                                    t.identity == target.identity
                                        && graphical.as_ref() == Some(&target.desktop)
                                });
                                let existing_session = sessions.values().find_map(|session| {
                                    let session = session.lock().unwrap();
                                    (session.desktop_monitor.is_none()
                                        && (if session.wayland {
                                            compositor.is_some_and(|t| {
                                                session.backend.as_ref().is_some_and(|b| {
                                                    b.includes_window(t.info.window_id)
                                                })
                                            })
                                        } else {
                                            session.display == target.desktop.display
                                                && (session.backend.as_ref().is_some_and(
                                                    |backend| {
                                                        backend.includes_window(target.window_id)
                                                    },
                                                ) || session.existing.as_ref()
                                                    == Some(&target.identity)
                                                    && (session.root_window.is_none()
                                                        || session.root_window
                                                            == Some(target.window_id)))
                                        }))
                                    .then_some((session.id.clone(), session.controller))
                                });
                                let mut value = target.public(
                                    existing_session
                                        .as_ref()
                                        .is_some_and(|(_, controlled)| *controlled),
                                    existing_session.map(|(id, _)| id),
                                    include_icons,
                                );
                                value["application_scene"] =
                                    json!(compositor.is_some_and(|t| t.info.bridge_version >= 7));
                                value
                            })
                            .collect();
                        let wayland: HashMap<_, _> = all_compositor
                            .into_iter()
                            .filter(|t| t.info.native)
                            .map(|t| (t.id(), t))
                            .collect();
                        windows.extend(wayland.values().map(|target| {
                            let session = sessions.values().find_map(|session| {
                                let s = session.lock().unwrap();
                                // The backend's acquired compositor scope also
                                // includes dialogs owned by a different process.
                                (s.wayland
                                    && s.backend
                                        .as_ref()
                                        .is_some_and(|b| b.includes_window(target.info.window_id)))
                                .then_some((s.id.clone(), s.controller))
                            });
                            target.public(
                                session.as_ref().is_some_and(|(_, controlled)| *controlled),
                                session.map(|(id, _)| id),
                            )
                        }));
                        windows.sort_by(|a, b| {
                            a["name"]
                                .as_str()
                                .cmp(&b["name"].as_str())
                                .then(a["title"].as_str().cmp(&b["title"].as_str()))
                        });
                        windows.truncate(128);
                        state.lock().unwrap().inventory = Arc::new(WindowInventory {
                            x11: running,
                            wayland,
                        });
                        send(
                            &mut out,
                            json!({"type":"window.list","windows":windows,
                            "unavailable_reason":if connected || native_connected {None} else {Some("desktop_unavailable")}}),
                            "",
                        )?;
                    }
                    Request::Launch {
                        app_id,
                        request_id,
                        backend: _,
                        attach,
                        scale_factor,
                        scene,
                        launch_mode,
                    } => {
                        if !state.lock().unwrap().sharing {
                            bail!("sharing disabled")
                        }
                        if lease.is_some() {
                            bail!("detach before launching another session")
                        };
                        let session = catalog_operation(&state, |st| {
                            launch(st, &app_id, &request_id, scale_factor, scene, launch_mode)
                        })?;
                        wait_for_window(&session)?;
                        // A launcher only prepares a session. It must not race the
                        // WindowHost for the exclusive controller lease.
                        let new = if attach {
                            Some(acquire(session.clone(), video_color)?)
                        } else {
                            None
                        };
                        {
                            let s = session.lock().unwrap();
                            send(
                                &mut out,
                                json!({"type":"session.started","backend":"native","display":s.display,"scale_factor":s.scale_factor,
                                    "clipboard_click":s.backend.as_ref().is_some_and(|b| b.supports_click_copy())}),
                                &s.id,
                            )?;
                        }
                        lease = new;
                    }
                    Request::StartDesktop {
                        monitor_id,
                        request_id,
                    } => {
                        if !state.lock().unwrap().sharing {
                            bail!("sharing disabled")
                        }
                        if lease.is_some() {
                            bail!("detach before starting another session")
                        }
                        let session = catalog_operation(&state, |st| {
                            start_desktop(st, &monitor_id, &request_id)
                        })?;
                        let s = session.lock().unwrap();
                        send(
                            &mut out,
                            json!({"type":"session.started","backend":"native",
                            "display":s.display,"scale_factor":1,"mode":"desktop"}),
                            &s.id,
                        )?;
                    }
                    Request::Resume { session_id } => {
                        if !state.lock().unwrap().sharing {
                            bail!("sharing disabled")
                        }
                        if lease.is_some() {
                            bail!("already attached")
                        };
                        let session = state
                            .lock()
                            .unwrap()
                            .sessions
                            .get(&session_id)
                            .cloned()
                            .context("unknown session")?;
                        let new = acquire(session, video_color)?;
                        {
                            let mut s = new.0.lock().unwrap();
                            let windows = s.scan_windows()?;
                            known = windows.iter().cloned().map(|w| (w.window_id, w)).collect();
                            let values: Vec<_> = windows
                                .iter()
                                .map(|w| {
                                    win_value(
                                        w,
                                        "window.created",
                                        s.existing.is_some(),
                                        s.desktop_monitor.is_some(),
                                    )
                                })
                                .collect();
                            send(
                                &mut out,
                                json!({"type":"session.snapshot","windows":values,
                                    "clipboard_click":s.backend.as_ref().is_some_and(|b| b.supports_click_copy()),
                                    "mode":if s.desktop_monitor.is_some() {"desktop"} else if s.scene.is_some() {"scene"} else {"app"}}),
                                &s.id,
                            )?;
                        }
                        lease = Some(new);
                    }
                    Request::Detach {} => {
                        bail!("detach")
                    }
                    Request::Hello { .. } => bail!("duplicate hello"),
                    request => {
                        let l = lease.as_ref().context("no session attached")?;
                        let mut s = l.0.lock().unwrap();
                        if s.has_exited()? {
                            bail!("session exited")
                        }
                        let Session {
                            id: sid,
                            backend,
                            adaptive,
                            ..
                        } = &mut *s;
                        let b = backend.as_mut().context("native backend unavailable")?;
                        match request {
                            Request::Configure {
                                adaptive: true,
                                window_id,
                                width,
                                height,
                                force,
                            } => {
                                let windows = adaptive.as_mut().context("input_unsupported")?;
                                anyhow::ensure!(
                                    b.windows().get(&window_id).is_some_and(|w| w.visible),
                                    "unknown window"
                                );
                                adaptive_requested = true;
                                pending_sizes.retain(|(id, _, _)| *id != window_id);
                                let state =
                                    windows.resize(b.as_ref(), window_id, width, height, force)?;
                                send(&mut out, state.event(window_id), sid)?;
                            }
                            Request::Restore { window_id } => {
                                let windows = adaptive.as_mut().context("input_unsupported")?;
                                let ids = window_id
                                    .map(|id| vec![id])
                                    .unwrap_or_else(|| windows.ids());
                                let mut failure = None;
                                for id in ids {
                                    pending_sizes.retain(|(pending, _, _)| *pending != id);
                                    match windows.restore(b.as_ref(), id) {
                                        Ok(Some(state)) => {
                                            if state == adaptive::State::Restored {
                                                restored_metadata.insert(id);
                                                b.refresh_window(id);
                                            }
                                            if adaptive_requested {
                                                send(&mut out, state.event(id), sid)?;
                                            }
                                        }
                                        Ok(None) => (),
                                        Err(error) => failure = Some(error),
                                    }
                                }
                                if let Some(error) = failure {
                                    return Err(error);
                                }
                            }
                            Request::Configure {
                                adaptive: false,
                                force: _,
                                window_id,
                                width,
                                height,
                            } => configure_window(
                                b.as_ref(),
                                &mut pending_sizes,
                                window_id,
                                width,
                                height,
                            )?,
                            Request::KeyFrame { window_id } => {
                                if !b.windows().get(&window_id).is_some_and(|w| w.visible) {
                                    bail!("window unavailable");
                                }
                                out.keyframe(window_id)?;
                                b.refresh_capture();
                            }
                            Request::Focus { window_id } => b.focus(window_id)?,
                            Request::Close { window_id } => b.close(window_id)?,
                            Request::Pointer {
                                window_id,
                                x,
                                y,
                                button,
                                pressed,
                                copy_request_id,
                            } => b.pointer(window_id, x, y, button, pressed, copy_request_id)?,
                            Request::Key {
                                window_id,
                                keysym,
                                pressed,
                            } => b.key(window_id, keysym, pressed)?,
                            Request::Text { window_id, text } => b.commit_text(window_id, text)?,
                            Request::Paste { window_id, text } => b.paste_text(window_id, text)?,
                            Request::Copy {
                                window_id,
                                request_id,
                            } => b.copy_text(window_id, request_id)?,
                            Request::Cut {
                                window_id,
                                request_id,
                            } => b.cut_text(window_id, request_id)?,
                            Request::CopyBundle {
                                window_id,
                                request_id,
                                cut,
                            } => b.copy_bundle(window_id, request_id, cut)?,
                            Request::PasteBundle {
                                window_id,
                                transfer_id,
                            } => b.paste_bundle(window_id, &transfer_id)?,
                            _ => unreachable!(),
                        }
                    }
                }
                Ok(())
            })();
            if let Err(e) = result {
                let message = e.to_string();
                let code = match message.as_str() {
                    "detach" => break,
                    // Like skipped pointer motion, contending input is dropped.
                    // Clipboard requests still need to complete the client's job.
                    "local_input_active" => clipboard_failure,
                    _ => Some(request_error::code(&message)),
                };
                if let Some(code) = code {
                    let sid = lease
                        .as_ref()
                        .map(|l| l.0.lock().unwrap().id.clone())
                        .unwrap_or_default();
                    send(
                        &mut out,
                        json!({"type":"error","code":code,"message":message,"window_id":request_window}),
                        &sid,
                    )?;
                }
            }
        }
        // Preparing capture pixels is asynchronous and nonblocking. Feed raw
        // samples and collect converted samples as they arrive, after input.
        // Gating both steps on the video deadline makes each pipeline stage
        // wait another frame interval and retains producer buffers meanwhile.
        // Only encoding/publication below is limited by the negotiated FPS.
        if let Some(l) = &lease {
            let mut s = l.0.lock().unwrap();
            if let Some(b) = s.backend.as_mut() {
                b.pump_capture_events(false)?;
                metadata_ready = b.metadata_ready();
                let maintenance_due = metadata_ready
                    || last_scan.elapsed()
                        >= scan_interval(
                            lease.is_some(),
                            !known.is_empty(),
                            last_window_action.elapsed() < Duration::from_millis(500),
                            event_driven_metadata,
                        );
                if video_activity != VideoActivity::Suspended
                    && (video_activity == VideoActivity::Foreground
                        || last_capture.elapsed() >= out.frame_interval())
                    && (!maintenance_due || b.capture_completion_fd().is_none())
                {
                    b.prepare_capture(out.frame_interval())?;
                }
                maintenance_ready = b.maintenance_ready();
                capture_is_paced = b.capture_is_paced();
                capture_pending = visible_capture_pending(b.as_ref());
            }
        }
        // The current input has already run. Do not make continuous input
        // postpone visual feedback beyond the negotiated frame deadline.
        let frame_interval = out.frame_interval();
        let frame_due = video_activity != VideoActivity::Suspended
            && capture_pending
            && publication_delay(capture_is_paced, last_capture.elapsed(), frame_interval)
                .is_zero();
        if input_queue::defer_maintenance(&rx, &mut pending_request, last_scan.elapsed(), frame_due)
        {
            continue;
        }
        let scan_due = maintenance_ready
            && (metadata_ready
                || last_scan.elapsed()
                    >= scan_interval(
                        lease.is_some(),
                        !known.is_empty(),
                        last_window_action.elapsed() < Duration::from_millis(500),
                        event_driven_metadata,
                    ));
        let capture_due = video_activity != VideoActivity::Suspended
            && capture_pending
            && publication_delay(capture_is_paced, last_capture.elapsed(), frame_interval)
                .is_zero();
        if !scan_due && !capture_due {
            continue;
        }
        if scan_due {
            last_scan = Instant::now();
        }
        if let Some(l) = &lease {
            let mut s = l.0.lock().unwrap();
            let sid = s.id.clone();
            let mut windows = if !s.has_exited()? && scan_due {
                match s.scan_windows() {
                    Ok(windows) => windows,
                    Err(error) => {
                        let code = request_error::code(&error.to_string());
                        send(&mut out, json!({"type":"error","code":code}), &sid)?;
                        // Capture/bridge failures only detach this controller.
                        break;
                    }
                }
            } else {
                s.backend
                    .as_ref()
                    .map(|b| b.windows().values().cloned().collect())
                    .unwrap_or_default()
            };
            if s.has_exited()? {
                if !exit_notified {
                    s.restore_windows();
                    for mut c in s.children.drain(..).rev() {
                        stop_child(&mut c);
                    }
                    send(&mut out, json!({"type":"session.exited"}), &sid)?;
                    exit_notified = true;
                }
                continue;
            }
            let existing = s.existing.is_some();
            let desktop_mode = s.desktop_monitor.is_some();
            let Session {
                backend, adaptive, ..
            } = &mut *s;
            if let Some(b) = backend.as_mut() {
                if scan_due {
                    if let Some(adaptive) = adaptive {
                        for (id, state) in adaptive.maintain(b.as_ref()) {
                            if adaptive_requested {
                                send(&mut out, state.event(id), &sid)?;
                            }
                        }
                    }
                    if let Some((id, width, height)) = pending_sizes.pop_front() {
                        if let Err(error) =
                            configure_window(b.as_ref(), &mut pending_sizes, id, width, height)
                        {
                            let code = request_error::code(&error.to_string());
                            send(
                                &mut out,
                                json!({"type":"error","code":code,"window_id":id}),
                                &sid,
                            )?;
                        }
                    }
                }
                let status = b.input_status();
                if status != input_status {
                    input_status = status;
                    if let Some(status) = status {
                        send(
                            &mut out,
                            json!({"type":"input.authorization","state":status}),
                            &sid,
                        )?;
                    }
                }
                // Metadata/input-status queries can outlive the frame deadline
                // or a conversion completion. Select again after this work,
                // immediately before publication, without waiting for conversion.
                // Pair any new pixels with their updated geometry before sending
                // metadata, including destroy events drained by X11 here.
                let due_after_maintenance = video_activity != VideoActivity::Suspended
                    && (b.capture_is_paced() || last_capture.elapsed() >= out.frame_interval());
                if due_after_maintenance {
                    b.prepare_capture(out.frame_interval())?;
                    windows = b.windows().values().cloned().collect();
                }
                retry_windows.retain(|id| {
                    windows
                        .iter()
                        .any(|window| window.window_id == *id && window.visible)
                });
                // A continuously repainting large window must not always get the
                // first admission attempt ahead of a previously skipped snapshot.
                prioritize_recaptures(&mut windows, &retry_windows);
                for id in known.keys().filter(|id| !b.windows().contains_key(id)) {
                    restored_metadata.remove(id);
                    if let Some(ref mut adjustments) = adaptive {
                        adjustments.forget(*id)?;
                    }
                    send(
                        &mut out,
                        json!({"type":"window.destroyed","window_id":id}),
                        &sid,
                    )?;
                }
                let mut attempted_capture = false;
                for w in &windows {
                    let old = known.get(&w.window_id);
                    if (scan_due && restored_metadata.remove(&w.window_id)) || old != Some(w) {
                        send(
                            &mut out,
                            win_value(
                                w,
                                if old.is_some() {
                                    "window.metadata"
                                } else {
                                    "window.created"
                                },
                                existing,
                                desktop_mode,
                            ),
                            &sid,
                        )?;
                    }
                    if !due_after_maintenance || !w.visible || !b.capture_needed(w.window_id) {
                        continue;
                    }
                    if pending_request.is_none() {
                        pending_request = rx.try_recv().ok();
                    }
                    // Admit one due capture before returning to queued input.
                    // Other dirty windows keep their turn for the next frame.
                    if attempted_capture && pending_request.is_some() {
                        retry_windows.insert(w.window_id);
                        continue;
                    }
                    attempted_capture = true;
                    // Metadata-only scans must not postpone the first repaint
                    // after idle. Failed attempts still retain the adaptive cap.
                    last_capture = Instant::now();
                    if let Ok(image) = b.capture(w) {
                        retry_windows.remove(&w.window_id);
                        out.frame(w, image, &sid)?;
                    }
                }
                known = windows.into_iter().map(|w| (w.window_id, w)).collect();
            }
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paced_readbacks_publish_when_complete_without_charging_another_frame_period() {
        let interval = Duration::from_micros(33_333);
        let mut last_published = Duration::ZERO;
        for started in [0, 33_333, 66_666, 99_999] {
            let ready = Duration::from_micros(started + 25_000);
            let published = ready + publication_delay(true, ready - last_published, interval);
            assert_eq!(published, ready, "readback already admitted at 30 FPS");
            last_published = published;
        }
        assert_eq!(
            publication_delay(false, Duration::from_micros(25_000), interval),
            Duration::from_micros(8_333),
            "an unpaced producer still needs the output FPS gate"
        );
    }
    #[test]
    fn request_reader_applies_feedback_without_waiting_for_control_dispatch() {
        let (input, mut controller) = UnixStream::pair().unwrap();
        let (notify, _wake) = UnixStream::pair().unwrap();
        let (tx, rx) = mpsc::sync_channel(16);
        let (feedback, applied) = mpsc::channel();
        let task = thread::spawn(move || {
            read_requests(input, tx, notify, |id| feedback.send(id).unwrap())
        });
        controller.write_all(concat!(
            "{\"version\":1,\"type\":\"hello\"}\n",
            "{\"version\":1,\"type\":\"input.key\",\"window_id\":42,\"keysym\":97,\"pressed\":true}\n",
            "{\"version\":1,\"type\":\"video.feedback\",\"frame_id\":7}\n",
            "{\"version\":1,\"type\":\"input.key\",\"window_id\":42,\"keysym\":97,\"pressed\":false}\n",
        ).as_bytes()).unwrap();
        // The controller/capture owner has not consumed even hello yet.
        assert_eq!(applied.recv_timeout(Duration::from_secs(1)).unwrap(), 7);
        assert!(matches!(rx.recv().unwrap(), Request::Hello { version: 1 }));
        assert!(matches!(
            rx.recv().unwrap(),
            Request::Key { pressed: true, .. }
        ));
        assert!(matches!(
            rx.recv().unwrap(),
            Request::Key { pressed: false, .. }
        ));
        drop(controller);
        task.join().unwrap();
    }
    #[test]
    fn feedback_cannot_bypass_the_initial_hello_validation() {
        let (input, mut controller) = UnixStream::pair().unwrap();
        let (notify, _wake) = UnixStream::pair().unwrap();
        let (tx, rx) = mpsc::sync_channel(16);
        let task = thread::spawn(move || {
            read_requests(input, tx, notify, |_| {
                panic!("first request bypassed hello")
            })
        });
        controller
            .write_all(b"{\"version\":1,\"type\":\"video.feedback\",\"frame_id\":7}\n")
            .unwrap();
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            Request::VideoFeedback { frame_id: 7 }
        ));
        drop(controller);
        task.join().unwrap();
    }
    #[test]
    fn publisher_video_limit_preserves_default_and_rejects_invalid_configuration() {
        assert_eq!(
            video_fps_limit(None).unwrap(),
            paneferry_protocol::MAX_VIDEO_FPS
        );
        for cap in ["1", "15", "30", "60", "90"] {
            assert_eq!(
                video_fps_limit(Some(cap)).unwrap(),
                cap.parse::<u8>().unwrap()
            );
        }
        for invalid in ["", "0", "91", "256", "-1", "30.0", "auto"] {
            assert!(video_fps_limit(Some(invalid)).is_err(), "{invalid}");
        }
    }

    #[test]
    fn skipped_static_windows_precede_continuously_repainting_windows() {
        let make = |id| Window {
            window_id: id,
            parent_id: None,
            title: String::new(),
            presentation: None,
            role: "toplevel".into(),
            x: 0,
            y: 0,
            width: 3000,
            height: 2000,
            scale_factor: 1,
            geometry_revision: 1,
            visible: true,
        };
        let mut windows = vec![make(1), make(2), make(3)];
        prioritize_recaptures(&mut windows, &HashSet::from([2, 3]));
        assert_eq!(
            windows.iter().map(|w| w.window_id).collect::<Vec<_>>(),
            vec![2, 3, 1]
        );
        // If only the first retry fits, the next scan gives the remaining one
        // first choice rather than putting the continuously dirty window first.
        prioritize_recaptures(&mut windows, &HashSet::from([3, 1]));
        assert_eq!(
            windows.iter().map(|w| w.window_id).collect::<Vec<_>>(),
            vec![3, 1, 2]
        );
    }

    #[test]
    fn metadata_scans_keep_fast_discovery_without_polling_composed_popups() {
        assert_eq!(
            scan_interval(false, false, false, false),
            Duration::from_secs(1)
        );
        assert_eq!(
            scan_interval(true, false, false, false),
            ACTIVE_SCAN_INTERVAL
        );
        assert_eq!(scan_interval(true, true, true, false), ACTIVE_SCAN_INTERVAL);
        assert_eq!(scan_interval(true, true, false, false), IDLE_SCAN_INTERVAL);
        // Popups inside a composed canvas arrive with PipeWire frames, not
        // newly discovered streams. Still discover the first canvas promptly.
        assert_eq!(scan_interval(true, false, true, true), ACTIVE_SCAN_INTERVAL);
        assert_eq!(scan_interval(true, true, true, true), IDLE_SCAN_INTERVAL);
        assert_eq!(scan_interval(true, true, false, true), IDLE_SCAN_INTERVAL);
        assert!(triggers_fast_scan(&Request::Pointer {
            window_id: 1,
            x: 10,
            y: 10,
            button: 1,
            pressed: true,
            copy_request_id: None,
        }));
        assert!(!triggers_fast_scan(&Request::Pointer {
            window_id: 1,
            x: 10,
            y: 10,
            button: 0,
            pressed: false,
            copy_request_id: None,
        }));
    }
    fn test_catalog() -> State {
        State {
            operations: Arc::new(Mutex::new(())),
            device_id: "test-device".into(),
            sharing: true,
            takeover: paneferry_audio::linux::Takeover::new(std::path::Path::new("/unused"), true),
            sessions: HashMap::new(),
            requests: HashMap::new(),
            desktop_requests: HashMap::new(),
            apps: Arc::default(),
            desktop_apps: Arc::default(),
            desktop_catalog_initialized: false,
            desktop: None,
            inventory: Arc::default(),
            runtime: PathBuf::from("/unused"),
            desktop_input: desktop_input::Manager::new(PathBuf::from("/unused")),
        }
    }

    #[test]
    fn launch_keeps_concurrent_list_and_windows_snapshots() {
        for refresh_apps in [false, true] {
            let state = Arc::new(Mutex::new(test_catalog()));
            let new_apps = Arc::new(Vec::new());
            let new_windows = Arc::new(WindowInventory::default());
            catalog_operation(&state, |work| {
                // The launch itself rescanned both catalogs. Publish competing
                // results while it is outside the lock, before its commit.
                assert!(Arc::ptr_eq(
                    &work.desktop_apps,
                    &state.lock().unwrap().desktop_apps
                ));
                work.desktop_apps = Arc::new(Vec::new());
                work.desktop_catalog_initialized = true;
                work.inventory = Arc::new(WindowInventory::default());
                work.remember_launch("attempt", "test-app", 1, None, LaunchMode::Desktop, None);
                let mut current = state.try_lock().unwrap();
                if refresh_apps {
                    current.desktop_apps = new_apps.clone();
                    current.desktop_catalog_initialized = true;
                }
                current.inventory = new_windows.clone();
                Ok(())
            })
            .unwrap();
            let current = state.lock().unwrap();
            assert!(current.requests.contains_key("attempt"));
            assert!(current.desktop_catalog_initialized);
            if refresh_apps {
                assert!(Arc::ptr_eq(&current.desktop_apps, &new_apps));
            }
            assert!(Arc::ptr_eq(&current.inventory, &new_windows));
        }
    }

    #[test]
    fn local_frame_upgrade_is_connection_scoped_and_request_side_stays_json() -> Result<()> {
        use paneferry_protocol::{LOCAL_BINARY_FRAME_ENABLE, LOCAL_BINARY_FRAME_READY};
        let (server, controller) = UnixStream::pair()?;
        controller.set_read_timeout(Some(Duration::from_secs(3)))?;
        let mut controller = BufReader::new(controller);
        let state = Arc::new(Mutex::new(test_catalog()));
        let worker = thread::spawn(move || client(server, state));
        let mut request = |kind: &str| -> Result<Value> {
            writeln!(controller.get_mut(), "{}", json!({"type":kind,"version":1}))?;
            let line = read_line_limit(&mut controller, 65536)?.context("missing agent reply")?;
            Ok(serde_json::from_slice(&line)?)
        };
        let hello = request("hello")?;
        assert_eq!(hello["seq"], 1);
        assert!(hello["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!(paneferry_protocol::ADAPTIVE_WINDOW)));
        assert!(hello["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!(paneferry_protocol::WINDOW_LIST_LITE)));
        assert!(hello["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!(LOCAL_BINARY_FRAME_CAPABILITY)));
        for _ in 0..2 {
            assert_eq!(
                request(LOCAL_BINARY_FRAME_ENABLE)?,
                json!({"version":1,"type":LOCAL_BINARY_FRAME_READY})
            );
        }
        assert_eq!(request("session.list")?["seq"], 2);
        controller.get_mut().write_all(&[0])?;
        assert!(read_line_limit(&mut controller, 65536)?.is_none());
        worker.join().unwrap()
    }

    #[test]
    fn audio_management_stays_local_and_rejects_unknown_modes() -> Result<()> {
        let (server, controller) = UnixStream::pair()?;
        controller.set_read_timeout(Some(Duration::from_secs(3)))?;
        let mut controller = BufReader::new(controller);
        let state = Arc::new(Mutex::new(test_catalog()));
        let worker = thread::spawn(move || client(server, state));
        let mut request = |mut message: Value| -> Result<Value> {
            message["version"] = json!(1);
            writeln!(controller.get_mut(), "{message}")?;
            let line = read_line_limit(&mut controller, 65536)?.context("missing reply")?;
            Ok(serde_json::from_slice(&line)?)
        };
        request(json!({"type":"hello"}))?;
        let info = request(json!({"type":"node.info"}))?;
        assert_eq!(info["audio_takeover_active"], false);
        assert!(info["audio_takeover_supported"].is_boolean());
        for mode in [json!(null), json!("unknown"), json!(false)] {
            assert_eq!(
                request(json!({"type":"audio.subscribe","mode":mode}))?["code"],
                "invalid_request"
            );
        }
        for samples in [json!(null), json!(120), json!(240)] {
            assert_eq!(
                request(json!({"type":"audio.subscribe","frame_samples":samples}))?["code"],
                "invalid_request"
            );
        }
        assert_eq!(
            request(json!({"type":"audio.mode","mode":"listen"}))?["code"],
            "invalid_request"
        );
        assert_eq!(
            request(json!({"type":"audio.reclaim"}))?,
            json!({"version":1,"type":"audio.reclaimed","active":false})
        );
        drop(controller);
        worker.join().unwrap()
    }

    #[test]
    fn nonblocking_accepted_socket_waits_for_followup_requests() -> Result<()> {
        let (server, controller) = UnixStream::pair()?;
        server.set_nonblocking(true)?;
        controller.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut controller = BufReader::new(controller);
        let state = Arc::new(Mutex::new(test_catalog()));
        let worker = thread::spawn(move || client(server, state));
        // Send the next request only after the preceding response. An
        // inherited nonblocking flag would end the reader between messages.
        for kind in ["hello", "session.list"] {
            let request = json!({"version": 1, "type": kind});
            writeln!(controller.get_mut(), "{request}")?;
            let line = read_line_limit(&mut controller, 65536)?.context("missing agent reply")?;
            let reply: Value = serde_json::from_slice(&line)?;
            assert_eq!(reply["type"], kind);
        }
        drop(controller);
        worker.join().unwrap()
    }

    #[test]
    fn listener_wakes_for_clients_and_prioritizes_stop() -> Result<()> {
        let path = PathBuf::from(format!("/tmp/pf-agent-{}.sock", random_id()?));
        let listener = UnixListener::bind(&path)?;
        let _client = UnixStream::connect(&path)?;
        fs::remove_file(path)?;
        let (stop, mut wake) = UnixStream::pair()?;
        assert!(wait_for_connection(&listener, &stop)?);
        wake.write_all(&[1])?;
        assert!(!wait_for_connection(&listener, &stop)?);
        let _accepted = listener.accept()?;
        assert!(!wait_for_connection(&listener, &stop)?);
        Ok(())
    }

    #[test]
    fn app_reuses_detached_session_and_remembers_original_request_parameters() {
        let child = Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let session = Arc::new(Mutex::new(Session {
            adaptive: None,
            scene: None,
            window_lifetime: Default::default(),
            last_existing_window_check: None,
            id: "existing-session".into(),
            app_id: "test-app".into(),
            display: 101,
            scale_factor: 1,
            backend: None,
            children: vec![child],
            controller: false,
            exited: false,
            existing: None,
            root_window: None,
            private_authority: None,
            secrets_bus: None,
            wayland: false,
            desktop_monitor: None,
        }));
        let mut st = test_catalog();
        st.sessions
            .insert("existing-session".into(), session.clone());
        assert!(Arc::ptr_eq(
            &launch(&mut st, "test-app", "request", 2, None, LaunchMode::Auto).unwrap(),
            &session
        ));
        assert!(Arc::ptr_eq(
            &launch(&mut st, "test-app", "request", 2, None, LaunchMode::Auto).unwrap(),
            &session
        ));
        assert_eq!(
            session.lock().unwrap().scale_factor,
            1,
            "reuse must not change application scale"
        );
        assert!(launch(&mut st, "other-app", "request", 2, None, LaunchMode::Auto).is_err());
        assert!(launch(&mut st, "test-app", "request", 1, None, LaunchMode::Auto).is_err());
        assert!(launch(
            &mut st,
            "test-app",
            "request",
            2,
            None,
            LaunchMode::Isolated
        )
        .is_err());
        assert!(launch(
            &mut st,
            "test-app",
            "desktop-attempt",
            2,
            None,
            LaunchMode::Desktop
        )
        .is_err());
        assert!(Arc::ptr_eq(
            &launch(
                &mut st,
                "test-app",
                "isolated-attempt",
                2,
                None,
                LaunchMode::Isolated
            )
            .unwrap(),
            &session
        ));
        let canvas = Some(paneferry_protocol::SceneSize {
            width: 1600,
            height: 900,
        });
        assert!(
            launch(&mut st, "test-app", "request", 2, canvas, LaunchMode::Auto)
                .err()
                .unwrap()
                .to_string()
                .contains("request id conflict")
        );
        assert!(launch(
            &mut st,
            "test-app",
            "scene-request",
            2,
            canvas,
            LaunchMode::Auto
        )
        .err()
        .unwrap()
        .to_string()
        .contains("session_mode_conflict"));
        session.lock().unwrap().controller = true;
        assert!(launch(
            &mut st,
            "test-app",
            "another-request",
            2,
            None,
            LaunchMode::Auto
        )
        .is_err());
        assert_eq!(st.sessions.len(), 1);
        // A cached desktop request must not announce a retired session as started.
        session.lock().unwrap().controller = false;
        session.lock().unwrap().exited = true;
        st.desktop_requests.insert(
            "desktop-request".into(),
            ("monitor".into(), "existing-session".into()),
        );
        assert_eq!(
            start_desktop(&mut st, "monitor", "desktop-request")
                .err()
                .unwrap()
                .to_string(),
            "session exited; use a new request id to start again"
        );
        retire_exited_sessions(&mut st).unwrap();
        assert!(st.sessions.is_empty());
        assert!(st.requests.contains_key("request"));
        assert!(st.desktop_requests.contains_key("desktop-request"));
        assert_eq!(
            start_desktop(&mut st, "monitor", "desktop-request")
                .err()
                .unwrap()
                .to_string(),
            "session expired"
        );
        let shared = Arc::new(Mutex::new(st));
        let worker = shared.clone();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let task = thread::spawn(move || {
            catalog_operation(&worker, |_| {
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Ok(())
            })
        });
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        // A stalled launch/discovery cannot block an attached loop or stop-sharing.
        shared
            .try_lock()
            .expect("global lock held during slow operation")
            .sharing = false;
        assert!(session.try_lock().is_ok());
        release_tx.send(()).unwrap();
        assert!(task.join().unwrap().is_err());
        assert!(!shared.lock().unwrap().sharing);
    }
    #[test]
    fn id_entropy() {
        assert_eq!(random_id().unwrap().len(), 32);
        assert_ne!(random_id().unwrap(), random_id().unwrap());
    }
    #[test]
    fn process_identity_parses_commands_with_spaces_and_parentheses() {
        let tail = ["S", "42"]
            .into_iter()
            .chain(std::iter::repeat_n("0", 17))
            .chain(std::iter::once("12345"))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            process_parent_and_start(&format!("123 (App with ) spaces) {tail} 0 0")).unwrap(),
            (42, 12345)
        );
        assert!(process_parent_and_start("123 (App) S 0").is_err());
    }
}
