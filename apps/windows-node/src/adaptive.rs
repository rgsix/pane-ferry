//! Windows publishes exactly one root window (wire ID 1) per session.
//! Persist its native identity before moving it. Never persist a title,
//! client-supplied handle, input grant or subscription.
use anyhow::{ensure, Result};
use paneferry_backend_windows::{
    extension::Output, MoveMode, Placement, Rect, Target, WindowSystem,
};
use paneferry_platform::storage;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(super) const GRACE: Duration = Duration::from_secs(20);
const TOLERANCE: u32 = 12;

// A WM_DPICHANGED handler can replace the requested bounds during a move.
// Correct one such adjustment, but never pull a locally moved window back.
fn isolated_bounds(
    system: &mut dyn WindowSystem,
    target: &Target,
    monitor: Rect,
    mut live: Placement,
) -> Result<Placement> {
    ensure!(live.monitor == monitor, "session_exited");
    ensure!(!live.minimized, "window_unavailable");
    let bounded = live.outer.bounded(live.work);
    if !live.fullscreen && bounded != live.outer {
        system.place(target, bounded)?;
        live = system.placement(target)?;
        ensure!(live.monitor == monitor, "session_exited");
        ensure!(
            !live.minimized && live.outer.near(live.outer.bounded(live.work), TOLERANCE),
            "window_resize_failed"
        );
    }
    Ok(live)
}

pub(super) fn move_to_isolation(
    system: &mut dyn WindowSystem,
    target: &Target,
    destination: &Output,
    wanted: Rect,
    live: Placement,
) -> Result<Placement> {
    let mode = if live.minimized {
        MoveMode::RestoreNoActivate
    } else {
        MoveMode::MoveOnly
    };
    system.move_to(target, destination, wanted, mode)?;
    let after = system.placement(target)?;
    let after = isolated_bounds(system, target, destination.bounds, after)?;
    ensure!(!after.fullscreen, "window_resize_failed");
    Ok(after)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Active,
    Restored,
    PausedLocal,
    UnsupportedFullscreen,
}

#[derive(Serialize, Deserialize)]
struct Home {
    device: String,
    identity: String,
    monitor: Rect,
    isolation: Rect,
    destination: String,
    destination_identity: String,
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
    #[serde(default)]
    was_minimized: bool,
    #[serde(default)]
    restore_maximized: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    home: Option<Home>,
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
            was_minimized: false,
            restore_maximized: false,
            home: None,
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
    adaptive_origin: Option<Rect>,
    pending: Option<(Instant, Rect)>,
    paused: bool,
    fullscreen: bool,
    deadline: Option<Instant>,
}

impl Entry {
    fn new(original: Original) -> Self {
        Self {
            expected: original.original_rect,
            adaptive_origin: None,
            original,
            pending: None,
            paused: false,
            fullscreen: false,
            deadline: None,
        }
    }

    fn observe(&mut self, live: Placement, now: Instant) -> Option<Status> {
        if live.minimized {
            return None;
        }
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
        let records: Vec<_> = self.entries.values().map(|e| &e.original).collect();
        save_private(path, &records)
    }

    pub(super) fn isolate(
        &mut self,
        system: &mut dyn WindowSystem,
        t: &Target,
        outputs: &[Output],
        destination: &Output,
    ) -> Result<()> {
        ensure!(
            t.monitor.is_none() && !destination.primary,
            "window_unavailable"
        );
        // Finish any outstanding adaptive handoff before taking the home snapshot.
        if self.entries.contains_key(&t.id) {
            self.finish(system, t)?;
            ensure!(!self.entries.contains_key(&t.id), "unsupported_fullscreen");
        }
        let live = system.placement(t)?;
        ensure!(!live.fullscreen, "unsupported_fullscreen");
        let home = outputs
            .iter()
            .find(|d| d.bounds == live.monitor && !(live.minimized && d.same_device(destination)))
            .or_else(|| outputs.iter().find(|d| live.minimized && d.primary))
            .ok_or_else(|| anyhow::anyhow!("window_unavailable"))?;
        let mut original = Original::new(t, live.outer);
        original.was_minimized = live.minimized;
        original.restore_maximized = live.restore_maximized;
        original.home = Some(Home {
            device: home.target.id.clone(),
            identity: home.identity.clone(),
            monitor: live.monitor,
            isolation: destination.bounds,
            destination: destination.target.id.clone(),
            destination_identity: destination.identity.clone(),
        });
        let mut entry = Entry::new(original);
        entry.deadline = Some(Instant::now());
        self.entries.insert(t.id.clone(), entry);
        if self.persist().is_err() {
            self.entries.remove(&t.id);
            anyhow::bail!("window_resize_failed");
        }
        let area = destination.work;
        let mut wanted = live.outer.bounded(area);
        wanted.x = area
            .x
            .saturating_add_unsigned((area.width - wanted.width) / 2);
        wanted.y = area
            .y
            .saturating_add_unsigned((area.height - wanted.height) / 2);
        let moved = (|| {
            system.check_output(destination)?;
            let current = system.placement(t)?;
            ensure!(
                current.monitor == live.monitor
                    && current.minimized == live.minimized
                    && current.outer.near(live.outer, TOLERANCE),
                "window_unavailable"
            );
            let after = move_to_isolation(system, t, destination, wanted, live)?;
            let entry = self.entries.get_mut(&t.id).unwrap();
            entry.expected = after.outer;
            entry.deadline = None;
            Ok(())
        })();
        if moved.is_err() {
            self.recover(system, Instant::now(), false);
        }
        moved
    }

    pub(super) fn pending_isolation(&self, t: &Target) -> bool {
        self.entries
            .get(&t.id)
            .is_some_and(|e| e.original.home.is_some())
    }

    pub(super) fn pending_on(&self, output: &Output) -> bool {
        self.entries.values().any(|entry| {
            entry.original.home.as_ref().is_some_and(|home| {
                home.destination == output.target.id && home.destination_identity == output.identity
            })
        })
    }

    // A client restore only undoes adaptive sizing. Lifecycle recovery always
    // goes back to the original physical placement saved before isolation.
    fn finish(&mut self, system: &mut dyn WindowSystem, t: &Target) -> Result<Option<Status>> {
        let Some(entry) = self.entries.get(&t.id) else {
            return Ok(None);
        };
        let Some(home) = entry.original.home.as_ref() else {
            return self.restore(system, t);
        };
        ensure!(entry.original.matches(t), "window_unavailable");
        let live = system.placement(t)?;
        let outputs = system.outputs()?;
        let destination = outputs
            .iter()
            .find(|d| d.target.id == home.destination && d.identity == home.destination_identity);
        if destination.is_some_and(|d| d.bounds != live.monitor) {
            // A local drag takes precedence, even just before reclaim or a crash.
            self.forget(&t.id)?;
            return Ok(Some(Status::Restored));
        }
        if live.fullscreen && !entry.original.was_minimized {
            return Ok(Some(Status::UnsupportedFullscreen));
        }
        let output = outputs
            .iter()
            .find(|d| d.target.id == home.device && d.identity == home.identity)
            .or_else(|| outputs.iter().find(|d| d.primary))
            .ok_or_else(|| anyhow::anyhow!("window_unavailable"))?;
        let mut goal = entry.original.original_rect;
        goal.x = output
            .bounds
            .x
            .saturating_add(goal.x.saturating_sub(home.monitor.x));
        goal.y = output
            .bounds
            .y
            .saturating_add(goal.y.saturating_sub(home.monitor.y));
        let goal = goal.bounded(output.work);
        let minimize = entry.original.was_minimized || live.minimized;
        if minimize {
            // Keep a locally minimized window minimized too, even if it was
            // originally visible. Its normal rectangle must survive unplug.
            let restore_maximized = if entry.original.was_minimized {
                entry.original.restore_maximized
            } else {
                live.restore_maximized
            };
            system.move_to(
                t,
                output,
                goal,
                MoveMode::MinimizeNoActivate { restore_maximized },
            )?;
        } else if goal != live.outer {
            system.move_to(t, output, goal, MoveMode::MoveOnly)?;
        }
        let actual = system.placement(t)?;
        ensure!(
            actual.minimized == minimize
                && actual.monitor == output.bounds
                && actual.outer.near(goal, TOLERANCE),
            "window_resize_failed"
        );
        self.forget(&t.id)?;
        Ok(Some(Status::Restored))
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
        ensure!(!live.minimized, "window_unavailable");
        if let Some(entry) = self.entries.get_mut(&t.id) {
            ensure!(entry.original.matches(t), "window_unavailable");
            if let Some(home) = &entry.original.home {
                ensure!(home.isolation == live.monitor, "session_exited");
                if entry.adaptive_origin.is_none() {
                    entry.expected = live.outer;
                }
            }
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
        if entry.original.home.is_some() {
            entry.adaptive_origin.get_or_insert(live.outer);
        }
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
        let after = if let Some(home) = &entry.original.home {
            isolated_bounds(system, t, home.isolation, after)?
        } else {
            after
        };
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
        if entry.original.home.is_some() && entry.adaptive_origin.is_none() {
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
        let isolated = entry.original.home.is_some();
        let goal = if let Some(home) = &entry.original.home {
            ensure!(home.isolation == live.monitor, "session_exited");
            let Some(origin) = entry.adaptive_origin else {
                return Ok(None);
            };
            origin
        } else {
            entry.original.original_rect
        }
        .bounded(live.work);
        if goal != live.outer {
            if live.minimized {
                // A previous desktop resize may still be pending at handoff.
                // Undo it in the normal rectangle without waking the window.
                let outputs = system.outputs()?;
                let output = outputs
                    .iter()
                    .find(|d| d.bounds == live.monitor)
                    .ok_or_else(|| anyhow::anyhow!("window_unavailable"))?;
                system.move_to(
                    t,
                    output,
                    goal,
                    MoveMode::MinimizeNoActivate {
                        restore_maximized: live.restore_maximized,
                    },
                )?;
            } else {
                system.place(t, goal)?;
            }
            let after = system.placement(t)?;
            if after.fullscreen {
                return Ok(Some(Status::UnsupportedFullscreen));
            }
            ensure!(
                after.minimized == live.minimized && after.outer.near(goal, TOLERANCE),
                "window_resize_failed"
            );
        }
        if isolated {
            let entry = self.entries.get_mut(&t.id).unwrap();
            entry.adaptive_origin = None;
            entry.expected = goal;
            entry.paused = false;
            entry.pending = None;
        } else {
            self.forget(&t.id)?;
        }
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
            match self.finish(system, &target) {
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

pub(super) fn save_private(path: &Path, value: &impl Serialize) -> Result<()> {
    if path.try_exists()? {
        storage::check_private_file(path)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let mut file = storage::options().write(true).create_new(true).open(&tmp)?;
    let result = (|| {
        serde_json::to_writer(&mut file, value)?;
        file.sync_all()?;
        drop(file);
        storage::replace(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

#[cfg(test)]
mod tests;
