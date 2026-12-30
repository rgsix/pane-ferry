//! One dedicated virtual display shared by individually authorized
//! window sessions. All lease changes serialize with desktop reservations.
use super::*;
use anyhow::Context;
use paneferry_backend_windows::extension::{select, Display, Output};
use paneferry_backend_windows::Placement;
use paneferry_platform::storage;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub(super) struct Isolation {
    path: Option<PathBuf>,
    pub enabled: bool,
    pub generation: u64,
    display: Option<Display>,
    leases: HashMap<String, Lease>,
}

struct Lease {
    title: String,
    deadline: Option<Instant>,
    notices: watch::Sender<Notice>,
}

impl Isolation {
    pub fn output(&self) -> Option<&Output> {
        self.display.as_ref().map(|display| &display.output)
    }

    pub fn open(directory: &Path) -> Result<Self> {
        let path = directory.join("isolation.json");
        let enabled = if path.try_exists()? {
            storage::check_private_file(&path)?;
            serde_json::from_reader::<_, Value>(storage::options().read(true).open(&path)?)?
                ["enabled"]
                == true
        } else {
            false
        };
        Ok(Self {
            path: Some(path),
            enabled,
            ..Self::default()
        })
    }
    pub fn contains(&self, id: &str) -> bool {
        self.leases.contains_key(id)
    }
    pub fn mode(&self, id: &str) -> LaunchMode {
        if self.contains(id) {
            LaunchMode::Isolated
        } else {
            LaunchMode::Desktop
        }
    }
    pub fn authorize(&self, generation: u64) -> Result<()> {
        ensure!(self.enabled, "launch_mode_unavailable");
        ensure!(generation == self.generation, "session_expired");
        Ok(())
    }
    pub fn resume(&mut self, id: &str) -> Option<watch::Receiver<Notice>> {
        let lease = self.leases.get_mut(id)?;
        lease.deadline = None;
        Some(lease.notices.subscribe())
    }
    pub fn disconnected(&mut self, id: &str) {
        if let Some(lease) = self.leases.get_mut(id) {
            lease.deadline = Some(Instant::now() + adaptive::GRACE);
        }
    }
}

impl State {
    pub(super) fn isolation_info(&self, value: &mut Value, can_allocate: bool) {
        let available = self.isolation.display.is_some() || can_allocate;
        value["isolation_available"] = json!(available);
        value["concurrent_isolation_supported"] = json!(available);
        value["isolation_enabled"] = json!(self.isolation.enabled);
        let mut windows: Vec<_> = self
            .isolation
            .leases
            .iter()
            .filter_map(|(id, lease)| {
                let session = self.sessions.get(id)?;
                Some(json!({"window_id":1,"app_name":session.target.name,"title":lease.title}))
            })
            .collect();
        windows.sort_by(|a, b| a["title"].as_str().cmp(&b["title"].as_str()));
        value["isolated_window_count"] = json!(windows.len());
        value["isolated_windows"] = json!(windows);
    }

    pub(super) fn require_isolation_display(&self, system: &mut dyn WindowSystem) -> Result<()> {
        ensure!(
            self.isolation.display.is_some()
                || system.dynamic_virtual_display_available()
                || self.spare(&system.outputs()?).is_some(),
            "display_extension_unavailable"
        );
        Ok(())
    }

    pub(super) fn set_isolation(
        &mut self,
        system: &mut dyn WindowSystem,
        enabled: bool,
    ) -> Result<()> {
        if enabled {
            self.require_isolation_display(system)?;
        }
        if let Some(path) = &self.isolation.path {
            adaptive::save_private(path, &json!({"enabled":enabled}))?;
        }
        self.isolation.enabled = enabled;
        if !enabled {
            self.reclaim(system);
        }
        Ok(())
    }

    pub(super) fn reclaim(&mut self, system: &mut dyn WindowSystem) {
        // Invalidate a launch waiting for an application window outside the lock.
        self.isolation.generation = self.isolation.generation.wrapping_add(1);
        let ids: Vec<_> = self.isolation.leases.keys().cloned().collect();
        for id in ids {
            self.retire(&id, system);
        }
    }

    pub(super) fn retire(&mut self, id: &str, system: &mut dyn WindowSystem) {
        let session = self.sessions.remove(id);
        if let Some(lease) = self.isolation.leases.remove(id) {
            lease.notices.send_replace(Notice::Exit);
            if let Some(session) = session {
                let mut windows = self.adaptive.lock().unwrap();
                let now = Instant::now();
                windows.disconnect(&session.target, now, true);
                windows.recover(system, now, false);
            }
            self.release_recovered_display();
        }
    }

    pub(super) fn release_recovered_display(&mut self) {
        // A failed placement readback is retried by maintenance. Keep the
        // monitor until the last normal rectangle is safely back on home.
        if self.isolation.leases.is_empty()
            && self
                .isolation
                .output()
                .is_some_and(|output| !self.adaptive.lock().unwrap().pending_on(output))
        {
            self.isolation.display = None;
        }
    }

    pub(super) fn isolate(
        &mut self,
        system: &mut dyn WindowSystem,
        id: &str,
        target: &Target,
        title: String,
    ) -> Result<()> {
        // Keep a new lease local until the move and its recovery journal succeed.
        let pending =
            if self.isolation.display.is_none() && system.dynamic_virtual_display_available() {
                let excluded = self.excluded_ids();
                let display = system.plug_virtual_display(None, &excluded)?;
                ensure!(
                    !excluded.contains(&display.output.target.id),
                    "display_extension_unavailable"
                );
                Some(display)
            } else {
                None
            };
        let outputs = system.outputs()?;
        let destination = match self
            .isolation
            .output()
            .or_else(|| pending.as_ref().map(|d| &d.output))
        {
            Some(current) => select(&outputs, |d| {
                d.same_device(current) && d.bounds == current.bounds
            }),
            None => self.spare(&outputs),
        }
        .context("display_extension_unavailable")?;
        let mut windows = self.adaptive.lock().unwrap();
        if let Err(error) = windows.isolate(system, target, &outputs, destination) {
            if pending.is_some() && windows.pending_on(destination) {
                self.isolation.display = pending;
            }
            return Err(error);
        }
        drop(windows);
        if let Some(display) = &mut self.isolation.display {
            display.output = destination.clone();
        } else {
            self.isolation.display =
                Some(pending.unwrap_or_else(|| Display::new(destination.clone(), None)));
        }
        self.isolation.leases.insert(
            id.to_owned(),
            Lease {
                title,
                deadline: Some(Instant::now() + adaptive::GRACE),
                notices: watch::channel(Notice::Exit).0,
            },
        );
        Ok(())
    }

    pub(super) fn check_lease(
        &mut self,
        id: &str,
        system: &mut dyn WindowSystem,
        now: Instant,
    ) -> Result<Placement> {
        let lease = self.isolation.leases.get(id).context("session_exited")?;
        let session = self.sessions.get(id).context("session_exited")?;
        let output = self.isolation.output().context("session_exited")?;
        if self.sharing
            && self.isolation.enabled
            && lease.deadline.is_none_or(|d| d > now)
            && system.check_output(output).is_ok()
        {
            if let Some(live) = system
                .placement(&session.target)
                .ok()
                .filter(|p| p.monitor == output.bounds)
            {
                return Ok(live);
            }
        }
        self.retire(id, system);
        bail!("session_exited")
    }

    pub(super) fn maintain_isolation(&mut self, system: &mut dyn WindowSystem, now: Instant) {
        let Some(current) = self.isolation.output() else {
            return;
        };
        if !system.outputs().is_ok_and(|outputs| {
            select(&outputs, |d| {
                d.same_device(current) && d.bounds == current.bounds
            })
            .is_some()
        }) {
            self.reclaim(system);
            return;
        }
        let ids: Vec<_> = self.isolation.leases.keys().cloned().collect();
        for id in ids {
            let _ = self.check_lease(&id, system, now);
        }
    }
}

impl Client {
    pub(super) fn check_isolation(&mut self) -> Result<()> {
        if self.isolated {
            let (id, _) = self.session.as_ref().context("session_exited")?;
            let mut state = self.state.lock().unwrap();
            state.check_lease(id, self.system.as_mut(), Instant::now())?;
            ensure!(
                state
                    .sessions
                    .get(id)
                    .is_some_and(|s| s.controller == Some(self.id)),
                "session_exited"
            );
            self.system.yield_if_unfocused();
        }
        Ok(())
    }
}
