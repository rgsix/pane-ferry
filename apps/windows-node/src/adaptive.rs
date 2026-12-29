//! Windows publishes exactly one root window (wire ID 1) per session.
//! Persist its native identity before moving it. Never persist a title,
//! client-supplied handle, input grant or subscription.
use anyhow::{ensure, Result};
use paneferry_backend_windows::{Placement, Rect, Target, WindowSystem};
use paneferry_platform::storage;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const GRACE: Duration = Duration::from_secs(20);
const TOLERANCE: u32 = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Active,
    Restored,
    PausedLocal,
    UnsupportedFullscreen,
}

#[derive(Serialize, Deserialize)]
struct Original {
    id: String,
    hwnd: usize,
    pid: u32,
    started: u64,
    generation: usize,
    application_key: String,
    original_rect: Rect,
}

impl Original {
    fn new(t: &Target, original_rect: Rect) -> Self {
        Self {
            id: t.id.clone(),
            hwnd: t.handle,
            pid: t.pid,
            started: t.started,
            generation: t.generation,
            application_key: t.application_key.clone(),
            original_rect,
        }
    }

    fn matches(&self, t: &Target) -> bool {
        t.monitor.is_none()
            && self.id == t.id
            && self.hwnd == t.handle
            && self.pid == t.pid
            && self.started == t.started
            && self.generation == t.generation
            && self.application_key == t.application_key
    }

    // The native backend checks the HWND property, current user, desktop,
    // PID, process creation time and packaged app again on every operation.
    fn target(&self) -> Target {
        Target {
            id: self.id.clone(),
            handle: self.hwnd,
            pid: self.pid,
            started: self.started,
            generation: self.generation,
            application_key: self.application_key.clone(),
            monitor: None,
            name: String::new(),
            auto_connectable: false,
            icon_png: None,
        }
    }
}

struct Entry {
    original: Original,
    expected: Rect,
    pending: Option<(Instant, Rect)>,
    paused: bool,
    fullscreen: bool,
    deadline: Option<Instant>,
}

impl Entry {
    fn new(original: Original) -> Self {
        Self {
            expected: original.original_rect,
            original,
            pending: None,
            paused: false,
            fullscreen: false,
            deadline: None,
        }
    }

    fn observe(&mut self, live: Placement, now: Instant) -> Option<Status> {
        let was_fullscreen = std::mem::replace(&mut self.fullscreen, live.fullscreen);
        if live.fullscreen {
            return (!was_fullscreen).then_some(Status::UnsupportedFullscreen);
        }
        if self.paused {
            return was_fullscreen.then_some(Status::PausedLocal);
        }
        let actual = live.outer;
        let base = self.expected;
        // Some toolkits complete WM_WINDOWPOSCHANGED asynchronously. Accept
        // one delayed size correction on requested axes, never a local move.
        if let Some((until, requested)) = self.pending {
            if now <= until
                && actual != base
                && base.x.abs_diff(actual.x) <= TOLERANCE
                && base.y.abs_diff(actual.y) <= TOLERANCE
            {
                if requested.width != base.width {
                    self.expected.width = actual.width;
                }
                if requested.height != base.height {
                    self.expected.height = actual.height;
                }
                self.pending = None;
            }
        }
        if !actual.near(self.expected, TOLERANCE) {
            self.paused = true;
            return Some(Status::PausedLocal);
        }
        was_fullscreen.then_some(Status::Active)
    }
}

#[derive(Default)]
pub struct Windows {
    path: Option<PathBuf>,
    entries: HashMap<String, Entry>,
}

impl Windows {
    pub fn open(directory: &Path) -> Result<Self> {
        let path = directory.join("mobile_window_restore.json");
        let mut entries = HashMap::new();
        if path.try_exists()? {
            storage::check_private_file(&path)?;
            for saved in serde_json::from_reader::<_, Vec<Original>>(
                storage::options().read(true).open(&path)?,
            )? {
                ensure!(
                    saved.hwnd != 0
                        && saved.generation != 0
                        && saved.pid != 0
                        && saved.original_rect.width > 0
                        && saved.original_rect.height > 0,
                    "invalid restore record"
                );
                let mut entry = Entry::new(saved);
                entry.deadline = Some(Instant::now());
                entries.insert(entry.original.id.clone(), entry);
            }
        }
        Ok(Self {
            path: Some(path),
            entries,
        })
    }

    fn persist(&self) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
        let mut file = storage::options().write(true).create_new(true).open(&tmp)?;
        let save = || -> Result<()> {
            let records: Vec<_> = self.entries.values().map(|e| &e.original).collect();
            serde_json::to_writer(&mut file, &records)?;
            file.sync_all()?;
            drop(file);
            storage::replace(&tmp, path)?;
            Ok(())
        };
        let result = save();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }

    pub fn configure(
        &mut self,
        system: &mut dyn WindowSystem,
        t: &Target,
        width: u32,
        height: u32,
        force: bool,
    ) -> Result<Status> {
        ensure!(t.monitor.is_none(), "input_unsupported");
        let live = system.placement(t)?;
        if let Some(entry) = self.entries.get_mut(&t.id) {
            ensure!(entry.original.matches(t), "window_unavailable");
            entry.observe(live, Instant::now());
            if entry.paused && !force && !live.fullscreen {
                return Ok(Status::PausedLocal);
            }
        }
        if live.fullscreen {
            return Ok(Status::UnsupportedFullscreen);
        }
        let wanted = live.fit(width, height);
        if !self.entries.contains_key(&t.id) {
            self.entries
                .insert(t.id.clone(), Entry::new(Original::new(t, live.outer)));
            if self.persist().is_err() {
                self.entries.remove(&t.id);
                anyhow::bail!("window_resize_failed");
            }
        }
        let entry = self.entries.get_mut(&t.id).unwrap();
        if let Err(err) = system.place(t, wanted) {
            if err.to_string() == "unsupported_fullscreen" {
                entry.fullscreen = true;
                return Ok(Status::UnsupportedFullscreen);
            }
            return Err(err);
        }
        entry.paused = false;
        entry.pending = None;
        entry.expected = wanted;
        let after = system.placement(t)?;
        entry.fullscreen = after.fullscreen;
        if after.fullscreen {
            return Ok(Status::UnsupportedFullscreen);
        }
        entry.expected = after.outer;
        if after.outer.width == live.outer.width
            && after.outer.height == live.outer.height
            && after.outer != wanted
        {
            entry.pending = Some((Instant::now() + Duration::from_millis(350), wanted));
        }
        Ok(Status::Active)
    }

    pub fn maintain(&mut self, system: &mut dyn WindowSystem, t: &Target) -> Option<Status> {
        let entry = self.entries.get_mut(&t.id)?;
        if !entry.original.matches(t) {
            return None;
        }
        entry.observe(system.placement(t).ok()?, Instant::now())
    }

    pub fn restore(&mut self, system: &mut dyn WindowSystem, t: &Target) -> Result<Option<Status>> {
        let Some(entry) = self.entries.get(&t.id) else {
            return Ok(None);
        };
        ensure!(entry.original.matches(t), "window_unavailable");
        let live = system.placement(t)?;
        if live.fullscreen {
            return Ok(Some(Status::UnsupportedFullscreen));
        }
        let goal = entry.original.original_rect.bounded(live.work);
        if goal != live.outer {
            system.place(t, goal)?;
            let after = system.placement(t)?;
            if after.fullscreen {
                return Ok(Some(Status::UnsupportedFullscreen));
            }
            ensure!(after.outer.near(goal, TOLERANCE), "window_resize_failed");
        }
        self.forget(&t.id)?;
        Ok(Some(Status::Restored))
    }

    fn forget(&mut self, id: &str) -> Result<()> {
        if let Some(entry) = self.entries.remove(id) {
            if let Err(err) = self.persist() {
                self.entries.insert(id.to_owned(), entry);
                return Err(err);
            }
        }
        Ok(())
    }

    pub fn resume(&mut self, t: &Target) {
        if let Some(entry) = self
            .entries
            .get_mut(&t.id)
            .filter(|e| e.original.matches(t))
        {
            entry.deadline = None;
        }
    }

    pub fn disconnect(&mut self, t: &Target, now: Instant, immediate: bool) {
        if let Some(entry) = self
            .entries
            .get_mut(&t.id)
            .filter(|e| e.original.matches(t))
        {
            entry.deadline = Some(if immediate { now } else { now + GRACE });
        }
    }

    pub fn recover(&mut self, system: &mut dyn WindowSystem, now: Instant, all: bool) {
        let due: Vec<_> = self
            .entries
            .values()
            .filter(|e| all || e.deadline.is_some_and(|d| d <= now))
            .map(|e| e.original.target())
            .collect();
        for target in due {
            match self.restore(system, &target) {
                Ok(Some(Status::Restored)) => continue,
                Err(e)
                    if e.root_cause().to_string() == "session_exited"
                        && self.forget(&target.id).is_ok() =>
                {
                    continue
                }
                _ => {}
            }
            // Locked desktops, fullscreen and readback failures are retryable.
            if let Some(entry) = self.entries.get_mut(&target.id) {
                entry.deadline = Some(now + Duration::from_secs(2));
            }
        }
    }
}

#[cfg(test)]
mod tests;
