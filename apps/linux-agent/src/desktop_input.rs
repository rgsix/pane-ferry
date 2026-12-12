//! One input-only portal/EIS connection for the Agent's graphical desktop.
//! A disconnected controller releases its inputs, not the shared permission.
use anyhow::{bail, Context, Result};
use paneferry_backend_x11::DesktopInput;
use paneferry_protocol::read_line_limit;
use serde_json::{json, Value};
use std::{
    io::{BufReader, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

#[derive(Clone)]
pub struct Manager(Arc<Inner>);
struct Inner {
    runtime: PathBuf,
    broker: Mutex<Option<Broker>>,
    next: AtomicU64,
}
struct Broker {
    child: Child,
    stream: BufReader<UnixStream>,
    status: &'static str,
    checked: Instant,
}
pub struct Lease {
    inner: Arc<Inner>,
    owner: u64,
}
impl Manager {
    pub fn new(runtime: PathBuf) -> Self {
        Self(Arc::new(Inner {
            runtime,
            broker: Mutex::new(None),
            next: AtomicU64::new(1),
        }))
    }
    pub fn lease(&self) -> Arc<Lease> {
        Arc::new(Lease {
            inner: self.0.clone(),
            owner: self.0.next.fetch_add(1, Ordering::Relaxed),
        })
    }
}
impl Broker {
    fn start(runtime: &std::path::Path) -> Result<Self> {
        let (parent, child) = UnixStream::pair()?;
        parent.set_read_timeout(Some(Duration::from_secs(2)))?;
        parent.set_write_timeout(Some(Duration::from_secs(2)))?;
        let input: OwnedFd = child.try_clone()?.into();
        let output: OwnedFd = child.into();
        let child = Command::new("/usr/bin/python3")
            .args(["-I", "-u", "-c", include_str!("desktop_input.py")])
            .arg(runtime)
            .arg(std::env::current_exe()?)
            .stdin(Stdio::from(input))
            .stdout(Stdio::from(output))
            .stderr(Stdio::null())
            .spawn()?;
        Ok(Self {
            child,
            stream: BufReader::new(parent),
            status: "pending",
            checked: Instant::now(),
        })
    }
    fn exchange(&mut self, request: Value) -> Result<Value> {
        serde_json::to_writer(self.stream.get_mut(), &request)?;
        self.stream.get_mut().write_all(b"\n")?;
        let line = read_line_limit(&mut self.stream, 4096)?.context("input broker ended")?;
        Ok(serde_json::from_slice(&line)?)
    }
    fn call(&mut self, request: Value) -> Result<Value> {
        let value = self
            .exchange(request)
            .context("input broker transport failed")?;
        let status = match value["status"].as_str() {
            Some("ready") => "ready",
            Some("pending") => "pending",
            Some("denied") => "denied",
            Some("paused") => "paused",
            _ => "unavailable",
        };
        self.status = status;
        self.checked = Instant::now();
        if let Some(error) = value["error"].as_str() {
            bail!(
                "{}",
                match error {
                    "desktop_authorization_pending" => "desktop_authorization_pending",
                    "desktop_authorization_denied" => "desktop_authorization_denied",
                    "desktop_input_paused" => "desktop_input_paused",
                    "wayland_text_unavailable" => "wayland_text_unavailable",
                    _ => "desktop_input_unavailable",
                }
            );
        }
        Ok(value)
    }
}
impl Drop for Broker {
    fn drop(&mut self) {
        // EOF normally lets the helper release its devices and close the portal.
        let _ = self.stream.get_mut().shutdown(std::net::Shutdown::Both);
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}
impl Lease {
    fn call(&self, request: Value, create: bool) -> Result<&'static str> {
        self.with_broker(create, |broker| {
            broker.call(request)?;
            Ok(broker.status)
        })
    }

    pub fn keyboard_layout(&self) -> Result<Value> {
        self.with_broker(false, |broker| {
            broker.call(json!({"type":"keyboard.layout"}))
        })
    }

    pub fn text_stroke(
        &self,
        revision: u64,
        codes: &[u8],
        check: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        // Another session must not interleave a click/key between the target
        // check and the matching chord. Never activate a window from check().
        self.with_broker(false, |broker| {
            broker.call(json!({"type":"sync"}))?;
            if broker.status != "ready" {
                bail!("desktop_input_unavailable")
            }
            check()?;
            broker.call(json!({"type":"text.stroke","owner":self.owner,
                "revision":revision,"codes":codes}))?;
            Ok(())
        })
    }

    fn with_broker<T>(
        &self,
        create: bool,
        operation: impl FnOnce(&mut Broker) -> Result<T>,
    ) -> Result<T> {
        let mut slot = self.inner.broker.lock().unwrap();
        if slot
            .as_mut()
            .is_some_and(|b| !matches!(b.child.try_wait(), Ok(None)))
        {
            *slot = None;
        }
        if slot.is_none() {
            if !create {
                bail!("desktop_input_unavailable")
            }
            *slot = Some(
                Broker::start(&self.inner.runtime)
                    .map_err(|_| anyhow::anyhow!("desktop_input_unavailable"))?,
            );
        }
        let broker = slot.as_mut().unwrap();
        let result = operation(broker);
        if result
            .as_ref()
            .is_err_and(|e| e.to_string() == "input broker transport failed")
        {
            // Never replay a possibly delivered event after an ambiguous failure.
            *slot = None;
            bail!("desktop_input_unavailable")
        }
        result
    }
}
impl DesktopInput for Lease {
    fn prepare(&self) {
        let _ = self.call(json!({"type":"ensure"}), true);
    }
    fn status(&self) -> &'static str {
        {
            let slot = self.inner.broker.lock().unwrap();
            if let Some(broker) = &*slot {
                if broker.checked.elapsed() < Duration::from_millis(50) {
                    return broker.status;
                }
            } else {
                return "unavailable";
            }
        }
        self.call(json!({"type":"status"}), false)
            .unwrap_or("unavailable")
    }
    fn pointer(&self, x: i32, y: i32, button: u8, pressed: bool) -> Result<()> {
        self.call(json!({"type":"pointer","owner":self.owner,"x":x,"y":y,"button":button,"pressed":pressed}), pressed || button == 0)?;
        Ok(())
    }
    fn release_button(&self, button: u8) {
        let _ = self.call(
            json!({"type":"button.release","owner":self.owner,"button":button}),
            false,
        );
    }
    fn key(&self, code: u8, pressed: bool) -> Result<()> {
        self.call(
            json!({"type":"key","owner":self.owner,"code":code,"pressed":pressed}),
            pressed,
        )?;
        Ok(())
    }
    fn release_all(&self) {
        let _ = self.call(json!({"type":"release","owner":self.owner}), false);
    }
    fn sync(&self) -> Result<()> {
        if self.call(json!({"type":"sync"}), false)? != "ready" {
            bail!("desktop_input_unavailable")
        }
        Ok(())
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        self.release_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (Manager, std::thread::JoinHandle<Vec<Value>>) {
        let (parent, mut peer) = UnixStream::pair().unwrap();
        parent
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        // A live child pins the Broker lifetime; all protocol traffic stays in
        // this test-owned socket pair, without starting a portal or touching X11.
        let child = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let manager = Manager::new(PathBuf::from("/unused-fixture"));
        *manager.0.broker.lock().unwrap() = Some(Broker {
            child,
            stream: BufReader::new(parent),
            status: "ready",
            checked: Instant::now(),
        });
        let reader = std::thread::spawn(move || {
            let mut requests = Vec::new();
            let mut reader = BufReader::new(peer.try_clone().unwrap());
            while let Some(line) = read_line_limit(&mut reader, 4096).unwrap() {
                requests.push(serde_json::from_slice(&line).unwrap());
                peer.write_all(b"{\"status\":\"ready\"}\n").unwrap();
            }
            requests
        });
        (manager, reader)
    }
    #[test]
    fn applications_and_reconnect_keep_one_broker_with_distinct_owners() {
        let (manager, reader) = fixture();
        {
            let first = manager.lease();
            let second = manager.lease();
            first.prepare();
            first.key(38, true).unwrap();
            second.key(38, true).unwrap();
            first.release_all();
            first.prepare(); // Controller reconnect retains its input lease.
            second.pointer(100, 200, 1, true).unwrap();
        }
        drop(manager);
        let requests = reader.join().unwrap();
        assert_eq!(requests[1]["owner"], 1);
        assert_eq!(requests[2]["owner"], 2);
        assert_eq!(requests[3], json!({"type":"release","owner":1}));
        assert_eq!(requests[4], json!({"type":"ensure"}));
        assert_eq!(requests[5]["type"], "pointer");
        assert_eq!(requests[5]["owner"], 2);
        assert_eq!(
            requests.iter().filter(|r| r["type"] == "release").count(),
            3
        );
    }
    #[test]
    fn focus_failure_stops_the_chord_and_preserves_the_shared_broker() {
        let (manager, reader) = fixture();
        let lease = manager.lease();
        let error = lease
            .text_stroke(12, &[50, 38], || bail!("window_unavailable"))
            .unwrap_err();
        assert_eq!(error.to_string(), "window_unavailable");
        lease.text_stroke(13, &[50, 52], || Ok(())).unwrap();
        drop(lease);
        drop(manager);
        assert_eq!(
            reader.join().unwrap(),
            [
                json!({"type":"sync"}),
                json!({"type":"sync"}),
                json!({"type":"text.stroke","owner":1,"revision":13,"codes":[50,52]}),
                json!({"type":"release","owner":1}),
            ]
        );
    }

    #[test]
    fn disconnect_cleanup_does_not_start_or_authorize_a_helper() {
        let manager = Manager::new(PathBuf::from("/unused-fixture"));
        let lease = manager.lease();
        assert!(lease.sync().is_err());
        lease.release_all();
        drop(lease);
        assert!(manager.0.broker.lock().unwrap().is_none());
    }
}
