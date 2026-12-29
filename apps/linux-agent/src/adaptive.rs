//! The original belongs to the source window, never to a wire-supplied PID,
//! path, display or frame. Only the owning session can change live entries.
use crate::{process_identity, ProcessIdentity};
use anyhow::{bail, ensure, Context, Result};
use paneferry_backend_x11::{Backend as X11, LogicalLayout};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Source {
    Desktop(u16),
    Isolated(u16),
    Wayland,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owner {
    pub process: ProcessIdentity,
    pub compositor_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frame {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl From<Frame> for LogicalLayout {
    fn from(value: Frame) -> Self {
        Self {
            x: value.x,
            y: value.y,
            width: value.width,
            height: value.height,
        }
    }
}

impl Frame {
    pub fn confirm(self, mut read: impl FnMut() -> Result<Self>) -> Result<()> {
        let start = Instant::now();
        while read()? != self {
            ensure!(
                start.elapsed() < Duration::from_millis(250),
                "window_resize_failed"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }
}

pub struct Live {
    pub owner: Owner,
    pub frame: Frame,
    pub fullscreen: bool,
}

/// Only application backends implement placement. Width and height on the
/// wire are pixels; the saved frame always uses the platform's own units.
pub trait Geometry {
    fn geometry(&self, _id: u32) -> Result<Live> {
        bail!("input_unsupported")
    }
    fn target_size(&self, _id: u32, width: u32, height: u32) -> Result<(u32, u32)> {
        Ok((width, height))
    }
    fn place_frame(&self, _id: u32, _owner: &Owner, _frame: Frame, _restore: bool) -> Result<()> {
        bail!("input_unsupported")
    }
}

impl Geometry for X11 {
    fn geometry(&self, id: u32) -> Result<Live> {
        let p = self.placement(id)?;
        Ok(Live {
            owner: Owner {
                process: process_identity(p.pid)?,
                compositor_id: None,
            },
            frame: Frame {
                x: p.frame.x,
                y: p.frame.y,
                width: p.frame.width,
                height: p.frame.height,
            },
            fullscreen: p.fullscreen,
        })
    }
    fn place_frame(&self, id: u32, owner: &Owner, frame: Frame, restore: bool) -> Result<()> {
        ensure!(
            owner.process == process_identity(owner.process.pid)?,
            "unknown window"
        );
        self.place(id, owner.process.pid, frame.into(), restore)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Original {
    source: Source,
    window_id: u32,
    owner: Owner,
    frame: Frame,
    timestamp: u64,
}

// The service owns a single user socket. Serialize only short file updates,
// never compositor RPCs, across simultaneous controller leases.
static FILE_LOCK: Mutex<()> = Mutex::new(());
struct Ledger(PathBuf);
impl Ledger {
    fn new(directory: &Path) -> Self {
        Self(directory.join("mobile_window_restore.json"))
    }

    fn read(&self) -> Result<Vec<Original>> {
        match fs::read(&self.0) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.into()),
        }
    }

    fn update<T>(&self, edit: impl FnOnce(&mut Vec<Original>) -> T) -> Result<T> {
        let _guard = FILE_LOCK.lock().unwrap();
        let mut records = self.read()?;
        let result = edit(&mut records);
        let tmp = self
            .0
            .with_extension(format!("{}.tmp", crate::random_id()?));
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)?;
        let write = || -> Result<()> {
            serde_json::to_writer(&file, &records)?;
            file.sync_all()?;
            fs::rename(&tmp, &self.0)?;
            Ok(())
        };
        if let Err(e) = write() {
            let _ = fs::remove_file(tmp);
            return Err(e);
        }
        Ok(result)
    }

    fn remember(&self, original: Original) -> Result<Original> {
        self.update(|records| {
            if let Some(old) = records.iter().find(|r| {
                r.source == original.source
                    && r.window_id == original.window_id
                    && r.owner == original.owner
            }) {
                return old.clone();
            }
            records.retain(|r| r.source != original.source || r.window_id != original.window_id);
            records.push(original.clone());
            original
        })
    }

    fn forget(&self, original: &Original) -> Result<()> {
        self.update(|records| records.retain(|r| r != original))
    }

    fn replay(&self, mut restore: impl FnMut(&Original) -> Result<()>) -> Result<()> {
        for saved in self.read()? {
            // Permission, display or fullscreen failures are retryable. A
            // positively stale identity is discarded by the recovery adapter.
            if restore(&saved).is_ok() {
                self.forget(&saved)?;
            }
        }
        Ok(())
    }
}

pub fn recover(
    directory: &Path,
    desktop: &Option<crate::discovery::Desktop>,
    apps: &[paneferry_core::App],
) -> Result<()> {
    Ledger::new(directory).replay(|saved| {
        let process = &saved.owner.process;
        if process_identity(process.pid).ok().as_ref() != Some(process) {
            return Ok(());
        }
        paneferry_protocol::dimensions(saved.frame.width, saved.frame.height)?;
        match saved.source {
            Source::Wayland => {
                crate::wayland::restore_existing(saved.window_id, &saved.owner, saved.frame)
            }
            Source::Isolated(display) => X11::restore_existing(
                display,
                &directory.join("Xauthority"),
                saved.window_id,
                process.pid,
                saved.frame.into(),
            ),
            Source::Desktop(display) => {
                // Use only the login or administrator-approved authority. No
                // path from the journal is ever opened or passed to xauth.
                let login = crate::discovery::desktops(desktop, apps)
                    .into_iter()
                    .find(|d| d.display == display);
                let path = login
                    .map(|d| d.authority)
                    .or_else(|| {
                        apps.iter()
                            .filter_map(|a| a.existing.as_ref())
                            .find(|e| e.display == display && e.process_id == process.pid)
                            .map(|e| PathBuf::from(&e.xauthority))
                    })
                    .context("desktop unavailable")?;
                X11::restore_existing(
                    display,
                    &path,
                    saved.window_id,
                    process.pid,
                    saved.frame.into(),
                )
            }
        }
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Active,
    Restored,
    PausedLocal,
    UnsupportedFullscreen,
}

impl State {
    pub fn event(self, id: u32) -> serde_json::Value {
        serde_json::json!({"type":"window.adaptive.state","window_id":id,"state":self})
    }
}

struct Entry {
    original: Original,
    expected: Frame,
    // A WM may acknowledge ConfigureRequest before the app applies min/max
    // hints. Only calibrate the first size change on the requested axes.
    pending: Option<(Instant, Frame)>,
    paused: bool,
    fullscreen: bool,
}

impl Entry {
    fn observe(&mut self, live: &Live, now: Instant) -> Option<State> {
        let was_fullscreen = std::mem::replace(&mut self.fullscreen, live.fullscreen);
        if live.fullscreen {
            return (!was_fullscreen).then_some(State::UnsupportedFullscreen);
        }
        if self.paused {
            return was_fullscreen.then_some(State::PausedLocal);
        }
        let actual = live.frame;
        let base = self.expected;
        let moved = base.x.abs_diff(actual.x) > 8 || base.y.abs_diff(actual.y) > 8;
        if let Some((until, target)) = self.pending {
            if now <= until && !moved && actual != base {
                if target.width != base.width {
                    self.expected.width = actual.width;
                }
                if target.height != base.height {
                    self.expected.height = actual.height;
                }
                self.pending = None;
            }
        }
        if moved
            || self.expected.width.abs_diff(actual.width) > 8
            || self.expected.height.abs_diff(actual.height) > 8
        {
            self.paused = true;
            return Some(State::PausedLocal);
        }
        was_fullscreen.then_some(State::Active)
    }
}

pub struct Windows {
    source: Source,
    ledger: Ledger,
    entries: HashMap<u32, Entry>,
    last_check: Option<Instant>,
}

impl Windows {
    pub fn new(directory: &Path, source: Source) -> Self {
        Self {
            source,
            ledger: Ledger::new(directory),
            entries: HashMap::new(),
            last_check: None,
        }
    }

    pub fn ids(&self) -> Vec<u32> {
        self.entries.keys().copied().collect()
    }

    pub fn resize(
        &mut self,
        backend: &dyn Geometry,
        id: u32,
        width: u32,
        height: u32,
        force: bool,
    ) -> Result<State> {
        paneferry_protocol::dimensions(width, height)?;
        let live = backend.geometry(id)?;
        paneferry_protocol::dimensions(live.frame.width, live.frame.height)?;
        if let Some(entry) = self.entries.get_mut(&id) {
            ensure!(entry.original.owner == live.owner, "unknown window");
            entry.observe(&live, Instant::now());
            if entry.paused && !force && !live.fullscreen {
                return Ok(State::PausedLocal);
            }
        }
        if live.fullscreen {
            return Ok(State::UnsupportedFullscreen);
        }
        let (width, height) = backend.target_size(id, width, height)?;
        let target = Frame {
            width,
            height,
            ..live.frame
        };
        if let std::collections::hash_map::Entry::Vacant(slot) = self.entries.entry(id) {
            let original = self
                .ledger
                .remember(Original {
                    source: self.source,
                    window_id: id,
                    owner: live.owner.clone(),
                    frame: live.frame,
                    timestamp: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
                })
                .context("window_resize_failed")?;
            slot.insert(Entry {
                original,
                expected: live.frame,
                pending: None,
                paused: false,
                fullscreen: false,
            });
        }
        let entry = self.entries.get_mut(&id).unwrap();
        if let Err(error) = backend.place_frame(id, &live.owner, target, false) {
            match error.to_string().as_str() {
                "unsupported_fullscreen" => {
                    entry.fullscreen = true;
                    return Ok(State::UnsupportedFullscreen);
                }
                "local_input_active" => {
                    entry.paused = true;
                    return Ok(State::PausedLocal);
                }
                _ => return Err(error),
            }
        }
        entry.paused = false;
        entry.expected = live.frame;
        entry.pending = Some((Instant::now() + Duration::from_millis(350), target));
        // Synchronous WMs have already clamped/moved the frame. Deferred WMs
        // settle on the next maintenance scan or before the next configure.
        if let Ok(after) = backend.geometry(id) {
            ensure!(after.owner == live.owner, "unknown window");
            if after.fullscreen {
                entry.fullscreen = true;
                return Ok(State::UnsupportedFullscreen);
            }
            if after.frame.width != live.frame.width
                || after.frame.height != live.frame.height
                || target == live.frame
            {
                entry.expected = after.frame;
                entry.pending = None;
            } else {
                // A compositor may apply the requested position before the
                // client has supplied its resized buffer.
                entry.expected = after.frame;
            }
        }
        Ok(State::Active)
    }

    pub fn maintain(&mut self, backend: &dyn Geometry) -> Vec<(u32, State)> {
        let now = Instant::now();
        if self.entries.is_empty()
            || self
                .last_check
                .is_some_and(|last| now.duration_since(last) < Duration::from_millis(80))
        {
            return vec![];
        }
        self.last_check = Some(now);
        let mut changes = vec![];
        for (&id, entry) in &mut self.entries {
            let Ok(live) = backend.geometry(id) else {
                continue;
            };
            if entry.original.owner != live.owner {
                continue;
            }
            if let Some(state) = entry.observe(&live, now) {
                changes.push((id, state));
            }
        }
        changes
    }

    pub fn forget(&mut self, id: u32) -> Result<()> {
        if let Some(entry) = self.entries.get(&id) {
            self.ledger
                .forget(&entry.original)
                .context("window_resize_failed")?;
            self.entries.remove(&id);
        }
        Ok(())
    }

    pub fn restore(&mut self, backend: &dyn Geometry, id: u32) -> Result<Option<State>> {
        let Some(entry) = self.entries.get(&id) else {
            return Ok(None);
        };
        let live = backend.geometry(id)?;
        if live.owner != entry.original.owner {
            self.forget(id)?;
            return Ok(None);
        }
        if live.fullscreen {
            return Ok(Some(State::UnsupportedFullscreen));
        }
        let frame = entry.original.frame;
        if let Err(error) = backend.place_frame(id, &live.owner, frame, true) {
            if error.to_string() == "unsupported_fullscreen" {
                return Ok(Some(State::UnsupportedFullscreen));
            }
            return Err(error);
        }
        // A successful X11 SendEvent or Wayland configure may precede the
        // actual move. Do not acknowledge or forget a refused restore.
        frame.confirm(|| {
            let observed = backend.geometry(id)?;
            ensure!(
                observed.owner == live.owner && !observed.fullscreen,
                "window_resize_failed"
            );
            Ok(observed.frame)
        })?;
        self.forget(id)?;
        Ok(Some(State::Restored))
    }

    pub fn release(&mut self, backend: &dyn Geometry) {
        for id in self.ids() {
            let _ = self.restore(backend, id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, os::unix::fs::PermissionsExt};

    const ORIGINAL: Frame = Frame {
        x: -900,
        y: 130,
        width: 890,
        height: 720,
    };
    struct Fixture {
        dir: PathBuf,
        frame: Cell<Frame>,
        fullscreen: Cell<bool>,
        delayed: Cell<bool>,
        started: Cell<u64>,
        writes: Cell<usize>,
    }
    impl Fixture {
        fn new() -> Result<Self> {
            let dir = std::env::temp_dir().join(format!("paneferry-{}", crate::random_id()?));
            fs::create_dir(&dir)?;
            Ok(Self {
                dir,
                frame: Cell::new(ORIGINAL),
                fullscreen: Cell::new(false),
                delayed: Cell::new(false),
                started: Cell::new(1234),
                writes: Cell::new(0),
            })
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
    impl Geometry for Fixture {
        fn geometry(&self, id: u32) -> Result<Live> {
            ensure!(id == 7, "unknown window");
            Ok(Live {
                owner: Owner {
                    process: ProcessIdentity {
                        pid: 42,
                        started: self.started.get(),
                        executable: "/test/editor".into(),
                    },
                    compositor_id: None,
                },
                frame: self.frame.get(),
                fullscreen: self.fullscreen.get(),
            })
        }
        fn place_frame(
            &self,
            id: u32,
            owner: &Owner,
            mut frame: Frame,
            restore: bool,
        ) -> Result<()> {
            assert_eq!(self.geometry(id)?.owner, *owner);
            assert!(!self.fullscreen.get());
            // Crash safety requires a readable original before the first write.
            assert!(!Ledger::new(&self.dir).read()?.is_empty());
            self.writes.set(self.writes.get() + 1);
            if !self.delayed.get() || restore {
                frame.width = frame.width.max(600);
                self.frame.set(frame);
            }
            Ok(())
        }
    }

    #[test]
    fn first_frame_survives_clamping_takeover_force_and_repeated_restore() -> Result<()> {
        let backend = Fixture::new()?;
        let mut windows = Windows::new(&backend.dir, Source::Desktop(0));
        backend.fullscreen.set(true);
        assert_eq!(
            windows.resize(&backend, 7, 400, 400, true)?,
            State::UnsupportedFullscreen
        );
        assert!(!windows.ledger.0.exists());
        backend.fullscreen.set(false);
        assert_eq!(windows.resize(&backend, 7, 400, 400, false)?, State::Active);
        assert_eq!(backend.frame.get().width, 600);
        assert_eq!(
            fs::metadata(&windows.ledger.0)?.permissions().mode() & 0o777,
            0o600
        );
        let saved = fs::read(&windows.ledger.0)?;
        assert!(windows.maintain(&backend).is_empty());
        backend.frame.set(Frame {
            x: ORIGINAL.x + 8,
            ..backend.frame.get()
        });
        assert_eq!(windows.resize(&backend, 7, 425, 430, false)?, State::Active);
        backend.frame.set(Frame {
            x: ORIGINAL.x + 17,
            ..backend.frame.get()
        });
        windows.last_check = None;
        assert_eq!(windows.maintain(&backend), vec![(7, State::PausedLocal)]);
        assert_eq!(
            windows.resize(&backend, 7, 440, 430, false)?,
            State::PausedLocal
        );
        assert_eq!(backend.writes.get(), 2);
        assert_eq!(windows.resize(&backend, 7, 700, 610, true)?, State::Active);
        assert_eq!(backend.writes.get(), 3);
        backend.frame.set(Frame {
            height: 590,
            ..backend.frame.get()
        });
        assert_eq!(
            windows.resize(&backend, 7, 640, 420, false)?,
            State::PausedLocal
        );
        assert_eq!(saved, fs::read(&windows.ledger.0)?);
        backend.fullscreen.set(true);
        assert_eq!(
            windows.restore(&backend, 7)?,
            Some(State::UnsupportedFullscreen)
        );
        assert_eq!(windows.ids(), [7]);
        backend.fullscreen.set(false);
        assert_eq!(windows.restore(&backend, 7)?, Some(State::Restored));
        assert_eq!(windows.restore(&backend, 7)?, None);
        assert_eq!(windows.restore(&backend, 100)?, None);
        assert_eq!(backend.frame.get(), ORIGINAL);
        assert!(windows.ledger.read()?.is_empty());
        Ok(())
    }

    #[test]
    fn delayed_wm_readback_then_local_resize_and_release() -> Result<()> {
        let backend = Fixture::new()?;
        let mut windows = Windows::new(&backend.dir, Source::Isolated(101));
        backend.delayed.set(true);
        windows.resize(&backend, 7, 400, 420, false)?;
        backend.frame.set(Frame {
            width: 640,
            height: 420,
            ..ORIGINAL
        });
        assert!(windows.maintain(&backend).is_empty());
        backend.frame.set(Frame {
            width: 700,
            ..backend.frame.get()
        });
        assert_eq!(
            windows.resize(&backend, 7, 400, 420, false)?,
            State::PausedLocal
        );
        windows.release(&backend);
        assert_eq!(backend.frame.get(), ORIGINAL);
        assert!(windows.ledger.read()?.is_empty());
        Ok(())
    }

    #[test]
    fn startup_replay_keeps_retryable_records_and_scopes_identical_ids_by_source() -> Result<()> {
        let backend = Fixture::new()?;
        let mut desktop = Windows::new(&backend.dir, Source::Desktop(0));
        let mut isolated = Windows::new(&backend.dir, Source::Isolated(101));
        desktop.resize(&backend, 7, 400, 420, false)?;
        isolated.resize(&backend, 7, 660, 480, false)?;
        let ledger = Ledger::new(&backend.dir);
        assert_eq!(ledger.read()?.len(), 2);
        drop((desktop, isolated));
        ledger.replay(|record| {
            if record.source != Source::Desktop(0) {
                bail!("temporarily unavailable");
            }
            backend.place_frame(record.window_id, &record.owner, record.frame, true)
        })?;
        assert_eq!(backend.frame.get(), ORIGINAL);
        assert_eq!(ledger.read()?.len(), 1);
        assert_eq!(ledger.read()?[0].source, Source::Isolated(101));
        // A stale process has no right to an X11 connection on startup.
        recover(&backend.dir, &None, &[])?;
        assert!(ledger.read()?.is_empty());
        assert_eq!(fs::read_dir(&backend.dir)?.count(), 1);
        Ok(())
    }

    #[test]
    fn refused_restore_keeps_the_original_for_retry() -> Result<()> {
        let backend = Fixture::new()?;
        let mut windows = Windows::new(&backend.dir, Source::Desktop(0));
        // Simulate an application whose new minimum width exceeds its old size.
        backend.frame.set(Frame {
            width: 500,
            ..ORIGINAL
        });
        windows.resize(&backend, 7, 700, 500, false)?;
        assert!(windows.restore(&backend, 7).is_err());
        assert_eq!(windows.ledger.read()?[0].frame.width, 500);
        assert_eq!(windows.ids(), [7]);
        Ok(())
    }

    #[test]
    fn failed_journal_write_or_reused_pid_never_moves_a_replacement() -> Result<()> {
        let backend = Fixture::new()?;
        let mut windows = Windows::new(&backend.dir.join("missing"), Source::Wayland);
        assert!(windows.resize(&backend, 7, 400, 420, false).is_err());
        assert_eq!(backend.writes.get(), 0);
        let mut windows = Windows::new(&backend.dir, Source::Wayland);
        windows.resize(&backend, 7, 400, 420, false)?;
        backend.started.set(5678);
        assert!(windows.resize(&backend, 7, 900, 720, true).is_err());
        assert_eq!(windows.restore(&backend, 7)?, None);
        assert_eq!(backend.writes.get(), 1);
        assert!(windows.ledger.read()?.is_empty());
        Ok(())
    }
}
