//! Host-wide Pulse routing. The journal is written before load-module, so
//! recovery must also find a module whose numeric ID was never returned.
use super::{default_sink, pulse, retune};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const NULL: &str = "paneferry_takeover";
const JOURNAL: &str = "audio_takeover_restore.json";
type Inputs = BTreeMap<u32, String>;

trait Sinks: Send {
    fn default(&self) -> Result<String>;
    fn inputs(&self) -> Result<Inputs>;
    fn load(&mut self, marker: &str) -> Result<()>;
    fn select(&mut self, sink: &str) -> Result<()>;
    fn route(&mut self, input: u32, sink: &str) -> Result<()>;
    fn module(&self, marker: &str) -> Result<Option<u32>>;
    fn unload(&mut self, module: u32) -> Result<()>;
    fn refresh(&self);
}

struct Pulse;

fn list(kind: &str) -> Result<Vec<Value>> {
    Ok(serde_json::from_slice(&pulse(&[
        "-f", "json", "list", kind,
    ])?)?)
}

fn index(value: &Value) -> Result<u32> {
    Ok(value["index"]
        .as_u64()
        .context("missing Pulse index")?
        .try_into()?)
}

impl Sinks for Pulse {
    fn default(&self) -> Result<String> {
        default_sink()
    }

    fn inputs(&self) -> Result<Inputs> {
        let sinks = list("sinks")?;
        let mut inputs = Inputs::new();
        for input in list("sink-inputs")? {
            let sink = sinks
                .iter()
                .find(|s| s["index"] == input["sink"])
                .and_then(|s| s["name"].as_str())
                .context("unknown sink")?;
            inputs.insert(index(&input)?, sink.to_owned());
        }
        Ok(inputs)
    }

    fn load(&mut self, marker: &str) -> Result<()> {
        ensure!(
            !list("sinks")?.iter().any(|s| s["name"] == NULL),
            "sink name in use"
        );
        pulse(&[
            "load-module",
            "module-null-sink",
            &format!("sink_name={NULL}"),
            "rate=48000",
            "channels=2",
            &format!("sink_properties=device.description={marker}"),
        ])?;
        ensure!(self.module(marker)?.is_some(), "unrecognized null sink");
        ensure!(
            list("sinks")?.iter().any(|s| {
                s["name"] == NULL && s["monitor_source"] == "paneferry_takeover.monitor"
            }),
            "takeover monitor unavailable"
        );
        Ok(())
    }

    fn select(&mut self, sink: &str) -> Result<()> {
        pulse(&["set-default-sink", sink])?;
        Ok(())
    }

    fn route(&mut self, input: u32, sink: &str) -> Result<()> {
        if let Err(error) = pulse(&["move-sink-input", &input.to_string(), sink]) {
            // An application may exit between list and move.
            if self.inputs()?.get(&input).is_some_and(|s| s != sink) {
                return Err(error);
            }
        }
        Ok(())
    }

    fn module(&self, marker: &str) -> Result<Option<u32>> {
        let sink = format!("sink_name={NULL}");
        let tag = format!("sink_properties=device.description={marker}");
        for module in list("modules")? {
            let args = module["argument"].as_str().unwrap_or_default();
            if module["name"] == "module-null-sink"
                && args.split_ascii_whitespace().any(|v| v == sink)
                && args.split_ascii_whitespace().any(|v| v == tag)
            {
                return Ok(Some(index(&module)?));
            }
        }
        Ok(None)
    }

    fn unload(&mut self, module: u32) -> Result<()> {
        pulse(&["unload-module", &module.to_string()])?;
        Ok(())
    }

    fn refresh(&self) {
        retune();
    }
}

#[derive(Serialize, Deserialize)]
struct Restore {
    original: String,
    inputs: Inputs,
    marker: String,
}

struct Router {
    sinks: Box<dyn Sinks>,
    journal: PathBuf,
    holder: Option<Arc<AtomicBool>>,
    sharing: bool,
}

impl Router {
    fn acquire(&mut self) -> Result<()> {
        self.restore()?;
        let saved = Restore {
            original: self.sinks.default()?,
            inputs: self.sinks.inputs()?,
            marker: format!(
                "PaneFerry-{}",
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
            ),
        };
        ensure!(saved.original != NULL, "sink name in use");
        let tmp = self.journal.with_extension("tmp");
        let _ = fs::remove_file(&tmp);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(&serde_json::to_vec(&saved)?)?;
        file.sync_all()?;
        fs::rename(tmp, &self.journal)?;
        self.sinks.load(&saved.marker)?;
        let selected = self.sinks.default()?;
        ensure!(
            selected == saved.original || selected == NULL,
            "local output changed"
        );
        self.sinks.select(NULL)?;
        for (id, sink) in self.sinks.inputs()? {
            if sink != NULL {
                self.sinks.route(id, NULL)?;
            }
        }
        ensure!(self.sinks.default()? == NULL, "local output changed");
        self.sinks.refresh();
        Ok(())
    }

    fn restore(&mut self) -> Result<()> {
        if !self.journal.try_exists()? {
            return Ok(());
        }
        let saved: Restore = serde_json::from_slice(&fs::read(&self.journal)?)?;
        // Never unload a foreign sink or a recycled numeric module ID.
        if let Some(module) = self.sinks.module(&saved.marker)? {
            let current = self.sinks.default()?;
            let overridden = current != NULL && current != saved.original;
            let inputs = self.sinks.inputs()?;
            if current == NULL {
                self.sinks.select(&saved.original)?;
            }
            for (id, sink) in inputs {
                if sink == NULL {
                    let to = if overridden {
                        &current
                    } else {
                        saved.inputs.get(&id).unwrap_or(&saved.original)
                    };
                    self.sinks.route(id, to)?;
                }
            }
            self.sinks.refresh();
            self.sinks.unload(module)?;
        }
        fs::remove_file(&self.journal)?;
        Ok(())
    }

    fn release(&mut self) {
        self.holder = None;
        if let Err(error) = self.restore() {
            eprintln!("PaneFerry audio restore pending: {error}");
        }
    }

    fn owns(&self, token: &Arc<AtomicBool>) -> bool {
        self.holder
            .as_ref()
            .is_some_and(|owner| Arc::ptr_eq(owner, token))
    }
}

#[derive(Clone)]
pub struct Takeover(Arc<Mutex<Router>>);

impl Takeover {
    pub fn new(directory: &Path, sharing: bool) -> Self {
        Self::with_sinks(directory, sharing, Box::new(Pulse))
    }

    fn with_sinks(directory: &Path, sharing: bool, sinks: Box<dyn Sinks>) -> Self {
        let mut router = Router {
            sinks,
            journal: directory.join(JOURNAL),
            holder: None,
            sharing,
        };
        router.release();
        Self(Arc::new(Mutex::new(router)))
    }

    pub fn active(&self) -> bool {
        self.0.lock().unwrap().holder.is_some()
    }

    pub fn set_sharing(&self, enabled: bool) {
        let mut router = self.0.lock().unwrap();
        router.sharing = enabled;
        if !enabled {
            router.release();
        }
    }

    pub fn reclaim(&self) {
        let mut router = self.0.lock().unwrap();
        if let Some(holder) = &router.holder {
            holder.store(true, Ordering::Release);
        }
        router.release();
    }

    pub fn lease(&self) -> Lease {
        Lease {
            router: self.clone(),
            token: Arc::new(AtomicBool::new(false)),
            checked: Instant::now(),
        }
    }
}

/// A subscription owns its token until EOF, stall, cancellation or error.
pub struct Lease {
    router: Takeover,
    token: Arc<AtomicBool>,
    checked: Instant,
}

impl Lease {
    pub fn change(&mut self, takeover: bool) -> Option<&'static str> {
        let mut router = self.router.0.lock().unwrap();
        if self.token.swap(false, Ordering::AcqRel) {
            return Some("reclaimed");
        }
        if router.owns(&self.token) {
            if !takeover {
                router.release();
            } else if router.sinks.default().is_ok_and(|s| s != NULL) {
                router.release();
                return Some("local_override");
            }
        } else if takeover {
            if router.holder.is_some() {
                return Some("busy");
            }
            if !router.sharing || router.acquire().is_err() {
                router.release();
                return Some("unsupported");
            }
            self.checked = Instant::now();
            router.holder = Some(self.token.clone());
        }
        None
    }

    pub fn poll(&mut self) -> Option<&'static str> {
        if self.token.load(Ordering::Acquire)
            || self.checked.elapsed() >= Duration::from_millis(200)
        {
            self.checked = Instant::now();
            let mut router = self.router.0.lock().unwrap();
            if self.token.swap(false, Ordering::AcqRel) {
                return Some("reclaimed");
            }
            if router.owns(&self.token) && router.sinks.default().is_ok_and(|s| s != NULL) {
                router.release();
                return Some("local_override");
            }
        }
        None
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut router = self.router.0.lock().unwrap();
        if router.owns(&self.token) {
            router.release();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct Server {
        selected: String,
        inputs: Inputs,
        module: Option<String>,
        journal: PathBuf,
        fail_move: bool,
        fail_unload: bool,
        monitors: Vec<String>,
    }

    type Mock = Arc<Mutex<Server>>;

    impl Sinks for Mock {
        fn default(&self) -> Result<String> {
            Ok(self.lock().unwrap().selected.clone())
        }
        fn inputs(&self) -> Result<Inputs> {
            Ok(self.lock().unwrap().inputs.clone())
        }
        fn load(&mut self, marker: &str) -> Result<()> {
            let mut state = self.lock().unwrap();
            let path = &state.journal;
            assert_eq!(fs::metadata(path)?.permissions().mode() & 0o777, 0o600);
            let saved: Restore = serde_json::from_slice(&fs::read(path)?)?;
            assert_eq!(saved.original, state.selected);
            assert_eq!(saved.inputs, state.inputs);
            assert_eq!(saved.marker, marker);
            ensure!(state.module.is_none(), "name in use");
            state.module = Some(marker.into());
            Ok(())
        }
        fn select(&mut self, sink: &str) -> Result<()> {
            self.lock().unwrap().selected = sink.into();
            Ok(())
        }
        fn route(&mut self, input: u32, sink: &str) -> Result<()> {
            let mut state = self.lock().unwrap();
            ensure!(
                !(state.fail_move && input == 8 && sink == NULL),
                "move failed"
            );
            state.inputs.insert(input, sink.into());
            Ok(())
        }
        fn module(&self, marker: &str) -> Result<Option<u32>> {
            Ok((self.lock().unwrap().module.as_deref() == Some(marker)).then_some(42))
        }
        fn unload(&mut self, module: u32) -> Result<()> {
            let mut state = self.lock().unwrap();
            assert_eq!(module, 42);
            assert_ne!(state.selected, NULL);
            assert!(state.inputs.values().all(|s| s != NULL));
            ensure!(!state.fail_unload, "server restarting");
            state.module = None;
            Ok(())
        }
        fn refresh(&self) {
            let mut state = self.lock().unwrap();
            let monitor = format!("{}.monitor", state.selected);
            state.monitors.push(monitor);
        }
    }

    fn fixture() -> (tempfile::TempDir, Mock, Takeover) {
        let dir = tempfile::tempdir().unwrap();
        let server = Arc::new(Mutex::new(Server {
            selected: "speaker".into(),
            inputs: Inputs::from([(7, "speaker".into()), (8, "usb".into())]),
            journal: dir.path().join(JOURNAL),
            module: None,
            fail_move: false,
            fail_unload: false,
            monitors: vec![],
        }));
        let router = Takeover::with_sinks(dir.path(), true, Box::new(server.clone()));
        (dir, server, router)
    }

    fn restored(server: &Mock) {
        let s = server.lock().unwrap();
        assert_eq!(s.selected, "speaker");
        assert_eq!(s.inputs[&7], "speaker");
        assert_eq!(s.inputs[&8], "usb");
        assert!(!s.journal.exists() && s.module.is_none());
    }

    #[test]
    fn one_holder_and_listeners_survive_switch_reclaim_drop_and_sharing_off() {
        let (_dir, server, router) = fixture();
        let mut first = router.lease();
        let mut second = router.lease();
        assert_eq!(first.change(true), None);
        assert!(router.active());
        assert!(server.inputs().unwrap().values().all(|sink| sink == NULL));
        assert_eq!(second.change(true), Some("busy"));
        assert_eq!(second.change(false), None);
        assert_eq!(server.default().unwrap(), NULL);
        server.lock().unwrap().inputs.insert(9, NULL.into());
        assert_eq!(first.change(false), None);
        restored(&server);
        assert_eq!(server.inputs().unwrap()[&9], "speaker");
        assert_eq!(second.change(true), None);
        router.reclaim();
        restored(&server);
        assert_eq!(second.poll(), Some("reclaimed"));
        assert_eq!(first.poll(), None);
        assert_eq!(first.change(true), None);
        drop(first);
        restored(&server);
        assert_eq!(second.change(true), None);
        router.set_sharing(false);
        restored(&server);
        assert_eq!(second.change(true), Some("unsupported"));
        assert!(!router.active());
    }

    #[test]
    fn override_keeps_new_default_and_never_automatically_reacquires() {
        let (_dir, server, router) = fixture();
        let mut lease = router.lease();
        assert_eq!(lease.change(true), None);
        server.lock().unwrap().selected = "headphones".into();
        lease.checked -= Duration::from_secs(1);
        assert_eq!(lease.poll(), Some("local_override"));
        assert_eq!(lease.poll(), None);
        assert!(!router.active());
        drop(lease);
        let s = server.lock().unwrap();
        assert_eq!(s.selected, "headphones");
        assert!(s.inputs.values().all(|v| v == "headphones"));
        assert_eq!(
            s.monitors,
            ["paneferry_takeover.monitor", "headphones.monitor"]
        );
        assert!(!s.journal.exists() && s.module.is_none());
    }

    #[test]
    fn recovery_handles_crash_after_load_and_after_move_without_module_id_reuse() {
        for partial in [false, true] {
            let (dir, server, router) = fixture();
            // Leave the transaction in progress without constructing a lease.
            router.0.lock().unwrap().acquire().unwrap();
            drop(router);
            if partial {
                server.lock().unwrap().selected = "speaker".into();
            }
            Takeover::with_sinks(dir.path(), false, Box::new(server.clone()));
            restored(&server);
        }
        let (_dir, server, router) = fixture();
        server.lock().unwrap().module = Some("foreign".into());
        assert_eq!(router.lease().change(true), Some("unsupported"));
        assert_eq!(server.lock().unwrap().module.as_deref(), Some("foreign"));
    }

    #[test]
    fn partial_move_rolls_back_and_failed_unload_is_retried() {
        let (dir, server, router) = fixture();
        let mut lease = router.lease();
        server.lock().unwrap().fail_move = true;
        assert_eq!(lease.change(true), Some("unsupported"));
        restored(&server);
        server.lock().unwrap().fail_move = false;
        assert_eq!(lease.change(true), None);
        server.lock().unwrap().fail_unload = true;
        drop(lease);
        assert!(dir.path().join(JOURNAL).is_file());
        server.lock().unwrap().fail_unload = false;
        Takeover::with_sinks(dir.path(), true, Box::new(server.clone()));
        restored(&server);
    }
}
