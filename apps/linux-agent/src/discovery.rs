mod attribution;
use crate::ProcessIdentity;
use anyhow::{bail, Context, Result};
pub(crate) use attribution::attribute_windows;
use base64::{engine::general_purpose::STANDARD, Engine};
use paneferry_backend_x11::DesktopWindow;
use paneferry_core::{App, SessionBus};
use paneferry_protocol::LaunchMode;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::Read,
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Deserialize)]
pub struct DesktopApp {
    pub id: String,
    pub desktop_id: String,
    pub name: String,
    pub description: String,
    pub icon_png: Option<String>,
    startup_class: String,
    #[serde(default)]
    dbus_activatable: bool,
    pub executable: String,
    pub argv: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub snap: Option<String>,
    #[serde(default)]
    pub session_bus: SessionBus,
    pub unavailable_reason: Option<String>,
}
impl DesktopApp {
    pub fn scale_argument(&self, scale: u8) -> Option<String> {
        // Installed Feishu forwards argv to its Chromium-based libframe.
        // GTK/Qt environment variables do not configure that renderer. Only
        // apply this known switch to a newly launched, exact catalog entry.
        (self.desktop_id == "bytedance-feishu.desktop"
            && self.executable == "/usr/bin/bytedance-feishu-stable"
            && !self
                .argv
                .iter()
                .any(|a| a.starts_with("--force-device-scale-factor")))
        .then(|| format!("--force-device-scale-factor={scale}"))
    }
    pub fn public(&self) -> Value {
        let launch_modes = match &self.unavailable_reason {
            None => vec![LaunchMode::Desktop, LaunchMode::Isolated],
            Some(_) if self.supports_desktop_launch() => vec![LaunchMode::Desktop],
            Some(_) => vec![],
        };
        let unavailable = self
            .unavailable_reason
            .as_deref()
            .filter(|_| launch_modes.is_empty());
        json!({"id":self.id,"name":self.name,"description":self.description,"icon_png":self.icon_png,
            "source":"desktop","unavailable_reason":unavailable,"launch_modes":launch_modes})
    }
    pub fn app(&self) -> App {
        App {
            id: self.id.clone(),
            name: self.name.clone(),
            description: self.description.clone(),
            executable: self.executable.clone(),
            argv: self.argv.clone(),
            session_bus: self.session_bus,
            existing: None,
        }
    }
    fn supports_desktop_launch(&self) -> bool {
        self.unavailable_reason.is_none()
            || (self.dbus_activatable
                && self.unavailable_reason.as_deref() == Some("desktop_activation_unavailable"))
    }
    pub fn resolve(&self, mode: LaunchMode) -> Result<Self> {
        let entry: Option<Self> = serde_json::from_slice(&helper(&["resolve", &self.desktop_id])?)?;
        let entry = entry.context("desktop application unavailable")?;
        entry.validate()?;
        let available = if mode == LaunchMode::Desktop {
            entry.supports_desktop_launch()
        } else {
            entry.unavailable_reason.is_none()
        };
        if entry.id != self.id || !available {
            bail!("desktop application unavailable")
        }
        Ok(entry)
    }
    fn validate(&self) -> Result<()> {
        if !paneferry_protocol::identifier(&self.id)
            || !self.id.starts_with("desktop-")
            || self.name.is_empty()
            || self.name.len() > 1024
            || self.description.len() > 4096
            || self.desktop_id.len() > 1024
            || self.startup_class.len() > 1024
            || self.argv.len() > 64
            || self.argv.iter().any(|s| s.len() > 4096 || s.contains('\0'))
            || self.cwd.as_ref().is_some_and(|p| !p.is_absolute())
            || self.snap.as_ref().is_some_and(|s| {
                s.is_empty()
                    || s.len() > 64
                    || !s
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            })
            || self.snap.is_some() && self.session_bus != SessionBus::Isolated
        {
            bail!("invalid desktop application")
        }
        if self.unavailable_reason.is_none()
            && (!Path::new(&self.executable).is_absolute() || self.executable.contains('\0'))
        {
            bail!("invalid desktop executable")
        }
        if let Some(icon) = &self.icon_png {
            let bytes = STANDARD.decode(icon)?;
            if bytes.len() > 16 * 1024 || !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
                bail!("invalid desktop icon")
            }
        }
        Ok(())
    }
}

fn helper(arguments: &[&str]) -> Result<Vec<u8>> {
    let mut child = Command::new("/usr/bin/python3")
        .args(["-I", "-c", include_str!("desktop_apps.py")])
        .args(arguments)
        // Catalog/icon parsing needs no display or portal. A stale login
        // authority (or an initializing Wayland portal) must not hide apps.
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let stdout = child.stdout.take().context("desktop discovery pipe")?;
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .take(12 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let deadline = Instant::now() + Duration::from_secs(8);
    let result = loop {
        if let Some(status) = child.try_wait()? {
            break status.success();
        }
        if Instant::now() >= deadline {
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.wait();
            break false;
        }
        thread::sleep(Duration::from_millis(10));
    };
    let bytes = reader
        .join()
        .map_err(|_| anyhow::anyhow!("desktop discovery reader"))??;
    if !result || bytes.len() > 12 * 1024 * 1024 {
        bail!("application discovery unavailable")
    }
    Ok(bytes)
}
pub fn applications() -> Result<Vec<DesktopApp>> {
    let apps: Vec<DesktopApp> = serde_json::from_slice(&helper(&["list"])?)?;
    if apps.len() > 512 {
        bail!("application discovery limit")
    }
    let mut ids = std::collections::HashSet::new();
    for app in &apps {
        app.validate()?;
        if !ids.insert(&app.id) {
            bail!("duplicate desktop application")
        }
    }
    Ok(apps)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Desktop {
    pub display: u16,
    pub authority: PathBuf,
}
fn desktop(display: &str, authority: PathBuf) -> Option<Desktop> {
    let number = display.strip_prefix(':')?.split('.').next()?.parse().ok()?;
    valid_authority(&authority).then_some(Desktop {
        display: number,
        authority,
    })
}
fn valid_authority(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.uid() == unsafe { libc::geteuid() })
}
pub fn environment() -> Option<Desktop> {
    let display = std::env::var("DISPLAY").ok()?;
    let authority = std::env::var_os("XAUTHORITY")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".Xauthority")))?;
    desktop(&display, authority)
}
fn login_desktop() -> Option<Desktop> {
    // Ask the user manager for exactly the graphical login's display/cookie.
    // Never enumerate /proc environments or change global XAUTHORITY.
    let output = Command::new("/usr/bin/systemctl")
        .args(["--user", "show-environment"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() || output.stdout.len() > 1024 * 1024 {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let fields: HashMap<_, _> = text.lines().filter_map(|s| s.split_once('=')).collect();
    desktop(
        fields.get("DISPLAY")?,
        PathBuf::from(fields.get("XAUTHORITY")?),
    )
}

pub fn desktops(explicit: &Option<Desktop>, configured: &[App]) -> Vec<Desktop> {
    desktop_sources(explicit, configured, login_desktop).0
}

// Cache only list lookups. Launch, input and recovery checks use a fresh login.
pub fn inventory_desktops(
    explicit: &Option<Desktop>,
    configured: &[App],
) -> (Vec<Desktop>, Option<Desktop>) {
    static LOGIN: Mutex<Option<(Instant, Desktop)>> = Mutex::new(None);
    desktop_sources(explicit, configured, || {
        cached_login(&mut LOGIN.lock().unwrap(), Instant::now(), login_desktop)
    })
}

fn cached_login(
    cache: &mut Option<(Instant, Desktop)>,
    now: Instant,
    lookup: impl FnOnce() -> Option<Desktop>,
) -> Option<Desktop> {
    if let Some((at, login)) = cache {
        if now.duration_since(*at) < Duration::from_secs(5) && valid_authority(&login.authority) {
            return Some(login.clone());
        }
    }
    let login = lookup();
    *cache = login.clone().map(|value| (now, value));
    login
}

fn desktop_sources(
    explicit: &Option<Desktop>,
    configured: &[App],
    lookup: impl FnOnce() -> Option<Desktop>,
) -> (Vec<Desktop>, Option<Desktop>) {
    if let Some(value) = explicit {
        if value.authority.exists() {
            return (vec![value.clone()], Some(value.clone()));
        }
    }
    // A configured display alone never identifies the graphical login.
    let graphical = lookup();
    let mut values: Vec<_> = graphical.iter().cloned().collect();
    for app in configured {
        if let Some(existing) = &app.existing {
            if let Some(value) = desktop(
                &format!(":{}", existing.display),
                PathBuf::from(&existing.xauthority),
            ) {
                if !values.contains(&value) {
                    values.push(value);
                }
            }
        }
    }
    values.truncate(8);
    (values, graphical)
}

// Preserve the wire's string/null representation while keeping the source
// local. A catalog refresh must never cause a stale catalog icon to be reused.
#[derive(Clone)]
enum WindowIcon {
    Catalog(String),
    X11(Option<Arc<str>>),
    // A lite poll must not cache an unread property as a missing icon.
    Unrequested,
}

#[derive(Clone)]
pub struct RunningWindow {
    pub id: String,
    pub app_id: Option<String>,
    pub desktop: Desktop,
    pub identity: ProcessIdentity,
    pub window_id: u32,
    pub title: String,
    pub name: String,
    pub minimized: bool,
    pub focused: bool,
    icon_png: WindowIcon,
}
/// An application preference survives process/window recreation. Window IDs
/// remain the separate attachment identity; this key never grants ownership.
pub fn application_key(catalog_id: Option<&str>, executable: &Path) -> String {
    catalog_id.map(str::to_owned).unwrap_or_else(|| {
        use std::os::unix::ffi::OsStrExt;
        format!(
            "executable-{:x}",
            Sha256::digest(executable.as_os_str().as_bytes())
        )
    })
}
impl RunningWindow {
    fn from_desktop(
        desktop: &Desktop,
        window: DesktopWindow,
        identity: ProcessIdentity,
        matching: Option<&DesktopApp>,
        previous: &HashMap<String, Self>,
        include_icons: bool,
        read_icon: impl FnOnce(u32) -> Result<Option<Vec<u8>>>,
    ) -> Result<Self> {
        // The last inventory is already bounded to 128 live windows. Its key
        // includes the process start time so PID/XID reuse misses the cache.
        let id = format!(
            "window-{}-{}-{}-{}",
            desktop.display, identity.pid, identity.started, window.window_id
        );
        let icon_png = if let Some(icon) = matching
            .filter(|_| include_icons)
            .and_then(|app| app.icon_png.as_ref())
        {
            WindowIcon::Catalog(icon.clone())
        } else if let Some(old) = previous.get(&id).filter(|old| {
            old.desktop == *desktop
                && old.identity == identity
                && matches!(old.icon_png, WindowIcon::X11(_))
        }) {
            old.icon_png.clone()
        } else if include_icons {
            WindowIcon::X11(read_icon(window.window_id)?.map(|bytes| STANDARD.encode(bytes).into()))
        } else {
            WindowIcon::Unrequested
        };
        let name = matching.map(|a| a.name.clone()).unwrap_or_else(|| {
            if window.class.is_empty() {
                identity
                    .executable
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default()
            } else {
                window.class
            }
        });
        Ok(Self {
            id,
            app_id: matching.map(|app| app.id.clone()),
            desktop: desktop.clone(),
            identity,
            window_id: window.window_id,
            title: window.title,
            name,
            minimized: window.minimized,
            focused: window.focused,
            icon_png,
        })
    }

    pub fn app(&self) -> App {
        App {
            id: self.id.clone(),
            name: self.name.clone(),
            description: self.title.clone(),
            executable: self.identity.executable.to_string_lossy().into_owned(),
            argv: vec![],
            session_bus: SessionBus::Isolated,
            existing: Some(paneferry_core::ExistingWindow {
                display: self.desktop.display,
                xauthority: self.desktop.authority.to_string_lossy().into_owned(),
                process_id: self.identity.pid,
                scale_factor: 1,
            }),
        }
    }
    pub fn public(
        &self,
        controlled: bool,
        session_id: Option<String>,
        include_icons: bool,
    ) -> Value {
        let icon = match &self.icon_png {
            WindowIcon::Catalog(icon) if include_icons => Some(icon.as_str()),
            WindowIcon::X11(icon) if include_icons => icon.as_deref(),
            _ => None,
        };
        json!({"id":self.id,"app_id":self.app_id,"window_id":self.window_id,"name":self.name,"title":self.title,
            "icon_png":icon,"minimized":self.minimized,"focused":self.focused,
            "controlled":controlled,"session_id":session_id,
            "application_scene":false,"auto_connectable":true,
            "application_key":application_key(self.app_id.as_deref(), &self.identity.executable)})
    }
}
pub fn running(
    desktops: &[Desktop],
    apps: &[DesktopApp],
    excluded: &[u16],
    previous: &HashMap<String, RunningWindow>,
    include_icons: bool,
) -> Result<(HashMap<String, RunningWindow>, bool)> {
    let mut values = HashMap::new();
    let mut connected = false;
    'sources: for desktop in desktops {
        if excluded.contains(&desktop.display) {
            continue;
        }
        let Ok((windows, mut icons)) =
            paneferry_backend_x11::desktop_window_metadata(desktop.display, &desktop.authority)
        else {
            continue;
        };
        connected = true;
        for (window, identity, matching) in
            attribute_windows(apps, windows, |w| (w.process_id, &w.class))
        {
            let Ok(value) = RunningWindow::from_desktop(
                desktop,
                window,
                identity,
                matching,
                previous,
                include_icons,
                |id| icons.read(id),
            ) else {
                continue;
            };
            values.insert(value.id.clone(), value);
            if values.len() >= 128 {
                break 'sources;
            }
        }
    }
    Ok((values, connected))
}

/// Never publish a received remote window back to another paired device.
pub fn is_receiver(identity: &ProcessIdentity) -> bool {
    let Ok(root) = crate::runtime() else {
        return true;
    };
    let receiver = root
        .join("receivers")
        .join(format!("{}.json", identity.pid));
    !receiver.is_symlink()
        && fs::metadata(&receiver).is_ok_and(|m| m.len() <= 1024)
        && fs::read(&receiver)
            .ok()
            .and_then(|data| serde_json::from_slice::<Value>(&data).ok())
            .is_some_and(|value| {
                value["pid"] == identity.pid && value["started"] == identity.started
            })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_icons_skip_x11_and_only_live_fallback_icons_are_reused() -> Result<()> {
        let mut app: DesktopApp = serde_json::from_value(json!({
            "id":"desktop-editor","desktop_id":"editor.desktop","name":"Editor",
            "description":"","startup_class":"Editor","executable":"/bin/editor",
            "argv":[],"icon_png":"catalog"
        }))?;
        fn scan(
            previous: &mut HashMap<String, RunningWindow>,
            app: Option<&DesktopApp>,
            started: u64,
            focused: bool,
            include_icons: bool,
            read_icon: impl FnOnce(u32) -> Result<Option<Vec<u8>>>,
        ) -> Result<Value> {
            let desktop = Desktop {
                display: 1,
                authority: "/fixture".into(),
            };
            let process = ProcessIdentity {
                pid: 20,
                started,
                executable: "/bin/editor".into(),
            };
            let window = DesktopWindow {
                window_id: 42,
                process_id: process.pid,
                title: "fixture".into(),
                class: "Editor".into(),
                minimized: false,
                focused,
                icon_png: None,
            };
            let running = RunningWindow::from_desktop(
                &desktop,
                window,
                process,
                app,
                previous,
                include_icons,
                read_icon,
            )?;
            let value = running.public(false, None, include_icons);
            *previous = HashMap::from([(running.id.clone(), running)]);
            Ok(value)
        }

        let mut previous = HashMap::new();
        let no_read = |_| panic!("unexpected _NET_WM_ICON read");
        let matched = scan(&mut previous, Some(&app), 30, false, true, no_read)?;
        assert_eq!(matched["icon_png"], "catalog");
        let lite = scan(&mut previous, Some(&app), 30, false, false, no_read)?;
        let mut without_icon = matched;
        without_icon["icon_png"] = Value::Null;
        assert_eq!(lite, without_icon);

        // Losing the catalog icon requires one read, even for a matched app.
        app.icon_png = None;
        let lite = scan(&mut previous, Some(&app), 30, false, false, no_read)?;
        assert_eq!(lite.get("icon_png"), Some(&Value::Null));
        let fallback = scan(&mut previous, Some(&app), 30, false, true, |id| {
            assert_eq!(id, 42);
            Ok(Some(vec![1, 2, 3]))
        })?;
        assert_eq!(fallback["icon_png"], "AQID");
        let lite = scan(&mut previous, None, 30, true, false, no_read)?;
        assert_eq!(lite.get("icon_png"), Some(&Value::Null));
        let reused = scan(&mut previous, None, 30, true, true, no_read)?;
        assert_eq!(reused["icon_png"], "AQID");
        assert_eq!(reused["focused"], true);
        assert!(reused["app_id"].is_null());

        // A reused PID/XID belongs to a different process. Cache a missing
        // property too, but forget it as soon as the window leaves the scan.
        scan(&mut previous, None, 31, false, false, no_read)?;
        let other = scan(&mut previous, None, 31, false, true, |_| Ok(None))?;
        assert!(other["icon_png"].is_null());
        scan(&mut previous, None, 31, false, true, no_read)?;
        previous.clear();
        let remapped = scan(&mut previous, None, 31, false, true, |_| {
            Ok(Some(vec![4, 5, 6]))
        })?;
        assert_eq!(remapped["icon_png"], "BAUG");
        Ok(())
    }

    #[test]
    fn inventory_rechecks_expired_or_missing_authority_and_never_caches_a_miss() {
        let login = Desktop {
            display: 1,
            authority: std::env::temp_dir().join(crate::random_id().unwrap()),
        };
        fs::write(&login.authority, []).unwrap();
        let now = Instant::now();
        let mut cache = None;
        assert!(cached_login(&mut cache, now, || None).is_none());
        let lookup = || Some(login.clone());
        assert_eq!(cached_login(&mut cache, now, lookup), lookup());
        assert_eq!(
            cached_login(&mut cache, now + Duration::from_secs(4), || panic!(
                "cached"
            )),
            lookup()
        );
        let expired = now + Duration::from_secs(5);
        assert!(cached_login(&mut cache, expired, || None).is_none());
        assert_eq!(cached_login(&mut cache, expired, lookup), lookup());
        fs::remove_file(&login.authority).unwrap();
        assert!(cached_login(&mut cache, expired, || None).is_none());
    }

    #[test]
    fn configured_display_is_never_promoted_to_graphical_login() {
        let authority = std::env::temp_dir().join(crate::random_id().unwrap());
        fs::write(&authority, []).unwrap();
        let configured = [serde_json::from_value(json!({
            "id":"configured","name":"fixture","executable":"/bin/fixture",
            "existing":{"display":42,"xauthority":authority,"process_id":2}
        }))
        .unwrap()];
        let (sources, graphical) = desktop_sources(&None, &configured, || None);
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].display, 42);
        assert!(graphical.is_none());
        let login = Desktop {
            display: 1,
            authority: authority.clone(),
        };
        let (sources, graphical) = desktop_sources(&None, &configured, || Some(login.clone()));
        assert_eq!(sources.len(), 2);
        assert_eq!(graphical.as_ref(), Some(&login));
        let (sources, graphical) =
            desktop_sources(&Some(login.clone()), &configured, || panic!("explicit"));
        assert_eq!(sources, std::slice::from_ref(&login));
        assert_eq!(graphical, Some(login));
        fs::remove_file(authority).unwrap();
    }

    #[test]
    fn application_preferences_use_catalog_or_executable_not_window_title_or_pid() {
        assert_eq!(
            application_key(Some("desktop-editor"), Path::new("/bin/editor")),
            "desktop-editor"
        );
        let key = application_key(None, Path::new("/opt/editor"));
        assert_eq!(key, application_key(None, Path::new("/opt/editor")));
        assert_ne!(key, application_key(None, Path::new("/other/editor")));
        assert!(paneferry_protocol::identifier(&key));
    }
    #[test]
    fn feishu_startup_scale_is_scoped_to_the_known_renderer_and_respects_explicit_args() {
        let mut app: DesktopApp = serde_json::from_value(json!({
            "id":"desktop-fixture", "desktop_id":"bytedance-feishu.desktop", "name":"Feishu",
            "description":"", "startup_class":"", "executable":"/usr/bin/bytedance-feishu-stable", "argv":[]
        })).unwrap();
        assert_eq!(
            app.scale_argument(2).as_deref(),
            Some("--force-device-scale-factor=2")
        );
        app.argv.push("--force-device-scale-factor=1.5".into());
        assert!(app.scale_argument(2).is_none());
        app.argv.clear();
        app.executable = "/usr/bin/firefox".into();
        assert!(app.scale_argument(2).is_none());
        app.executable = "/usr/bin/bytedance-feishu-stable".into();
        app.desktop_id = "other.desktop".into();
        assert!(app.scale_argument(2).is_none());
    }
}
