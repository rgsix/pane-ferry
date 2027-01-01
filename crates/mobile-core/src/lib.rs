//! PaneFerry's in-process receiver. Operations that open a channel, persist
//! identity or wait for clipboard text are synchronous and belong on an IO
//! thread. Session input and frame acknowledgements only enqueue bounded work.
#[cfg(target_os = "android")]
mod aaudio;
mod audio;
mod control;
mod display;
#[cfg(any(test, target_os = "android"))]
mod pcm_ring;
mod session;
mod video;
mod wire;

#[cfg(any(target_os = "android", feature = "host-jni"))]
mod android_jni;

use anyhow::{ensure, Context, Result};
use paneferry_network::{lan::resolve_ipv4, service::Service};
use serde::{Deserialize, Serialize};
use std::{future::Future, io, path::PathBuf, sync::Arc, time::Duration};
use tokio::runtime::{Builder, Handle, Runtime};

pub use audio::{AudioCallback, AudioSession};
pub use control::{DisplayExtensionSession, WindowSession};
pub use paneferry_network::discovery::DiscoveredPeer;
pub use paneferry_protocol::{AudioMode, LaunchMode};
pub use session::SessionCallback as DisplayCallback;
pub use session::{OpenWindowRequest, SessionCallback, WindowTarget};
pub use wire::{ExtensionStatus, RemoteOverview};

#[derive(Serialize, Deserialize)]
pub struct ClientStatus {
    pub device_id: String,
    pub name: String,
    pub fingerprint: String,
    pub peers: Vec<PeerSummary>,
}

#[derive(Serialize, Deserialize)]
pub struct PeerSummary {
    pub device_id: String,
    pub name: String,
    pub address: String,
    pub fingerprint: String,
    pub connected: bool,
}

pub struct MobileClient {
    service: Arc<Service>,
    runtime: Arc<Executor>,
    launches: session::Launches,
}

// The last handle may be released by a reentrant callback racing a close
// from the UI. Tokio must never block a worker trying to join itself.
struct Executor(Option<Runtime>);

impl Drop for Executor {
    fn drop(&mut self) {
        if Handle::try_current().is_ok() {
            if let Some(runtime) = self.0.take() {
                runtime.shutdown_background();
            }
        }
    }
}

fn check_peer(id: &str) -> Result<()> {
    ensure!(
        uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id),
        "invalid_peer"
    );
    Ok(())
}

impl MobileClient {
    pub fn new(state_dir: PathBuf, device_name: String) -> Result<Self> {
        ensure!(
            !device_name.trim().is_empty()
                && device_name.len() <= 128
                && !device_name.chars().any(char::is_control),
            "invalid_name"
        );
        ensure!(Handle::try_current().is_err(), "io_thread_required");
        let runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|_| anyhow::anyhow!("client_init_failed"))?;
        let service = {
            let _guard = runtime.enter();
            Service::new_client_with_responder(
                state_dir,
                device_name,
                None,
                Some(wire::receiver_reply),
            )
            .map_err(|error| {
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::WouldBlock)
                {
                    anyhow::anyhow!("service_locked")
                } else {
                    anyhow::anyhow!("client_init_failed")
                }
            })?
        };
        Ok(Self {
            runtime: Arc::new(Executor(Some(runtime))),
            service,
            launches: session::Launches::default(),
        })
    }

    fn run<T>(&self, job: impl Future<Output = Result<T>>) -> Result<T> {
        ensure!(Handle::try_current().is_err(), "io_thread_required");
        self.runtime.0.as_ref().expect("live runtime").block_on(job)
    }

    pub fn status(&self) -> ClientStatus {
        // Project the network service's local status onto a schema with no
        // certificates, IPC paths, invitation or other private state.
        serde_json::from_value(self.service.status()).expect("local service status schema")
    }

    pub fn pair(&self, address: String, invitation: String) -> Result<PeerSummary> {
        self.pair_candidates(&invitation, Some(&address), &[])
    }

    pub fn pair_candidates(
        &self,
        invitation: &str,
        address: Option<&str>,
        addresses: &[String],
    ) -> Result<PeerSummary> {
        self.run(async {
            let peer = self
                .service
                .pair_candidates(invitation, address, addresses)
                .await
                .map_err(|error| match error.to_string().as_str() {
                    "invalid_address" => anyhow::anyhow!("invalid_address"),
                    _ => anyhow::anyhow!("pair_failed"),
                })?;
            self.status()
                .peers
                .into_iter()
                .find(|p| p.device_id == peer.device_id)
                .context("unpaired_device")
        })
    }

    /// Each scan uses temporary sockets. This client never advertises its
    /// identity or keeps a LAN discovery listener running between scans.
    pub fn discover_lan(&self) -> Result<Vec<DiscoveredPeer>> {
        self.run(async { Ok(self.service.discover(Duration::from_millis(1500)).await) })
    }

    pub fn update_peer_address(&self, peer_id: String, address: String) -> Result<()> {
        check_peer(&peer_id)?;
        self.run(async {
            self.service
                .update_address(&peer_id, resolve_ipv4(&address).await?)
                .await
        })
    }

    pub fn revoke_peer(&self, peer_id: String) -> Result<()> {
        check_peer(&peer_id)?;
        self.run(self.service.revoke(&peer_id))?;
        self.launches.forget(&peer_id);
        Ok(())
    }

    pub fn list_remote_overview(&self, peer_id: String) -> Result<RemoteOverview> {
        check_peer(&peer_id)?;
        self.run(wire::overview(&self.service, &peer_id))
    }

    /// Invitation polling must not fetch catalogs or depend on app sharing.
    pub fn display_extension_status(&self, peer_id: &str) -> Result<Option<ExtensionStatus>> {
        check_peer(peer_id)?;
        self.run(wire::extension(&self.service, peer_id))
    }

    pub fn open_window_session(
        &self,
        request: OpenWindowRequest,
        callbacks: Arc<dyn SessionCallback>,
    ) -> Result<Arc<WindowSession>> {
        check_peer(&request.peer_id)?;
        let handle = self.run(session::open(
            self,
            session::Plan::window(request)?,
            callbacks,
        ))?;
        Ok(Arc::new(WindowSession(handle)))
    }

    /// `offer` accepts the original invitation ID or a JSON object with
    /// `offer` and optional physical `width`, `height` and integer `scale`.
    pub fn open_display_extension(
        &self,
        peer_id: String,
        offer: String,
        callbacks: Arc<dyn DisplayCallback>,
    ) -> Result<Arc<DisplayExtensionSession>> {
        check_peer(&peer_id)?;
        let handle = self.run(session::open(
            self,
            session::Plan::display(peer_id, offer)?,
            callbacks,
        ))?;
        Ok(Arc::new(DisplayExtensionSession(handle)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initialization_exposes_only_stable_error_codes() -> Result<()> {
        let root = tempfile::tempdir()?;
        let state = root.path().join("private-client");
        let create = || MobileClient::new(state.clone(), "phone".into());
        let client = create()?;
        let locked = create().err().expect("second client must be excluded");
        assert_eq!(format!("{locked:#}"), "service_locked");
        drop(client);
        drop(create()?);

        let invalid = tempfile::NamedTempFile::new_in(root.path())?;
        let failed = MobileClient::new(invalid.path().into(), "phone".into())
            .err()
            .expect("a file cannot be a state directory");
        assert_eq!(format!("{failed:#}"), "client_init_failed");
        assert_eq!(
            MobileClient::new(state, " ".into())
                .err()
                .unwrap()
                .to_string(),
            "invalid_name"
        );
        Ok(())
    }

    #[tokio::test]
    async fn initialization_rejects_runtime_worker() {
        let error = MobileClient::new(PathBuf::new(), "phone".into())
            .err()
            .unwrap();
        assert_eq!(error.to_string(), "io_thread_required");
    }

    #[tokio::test]
    async fn only_accept_concrete_ipv4_endpoints_or_host_names() {
        assert_eq!(resolve_ipv4("127.0.0.1").await.unwrap().port(), 42424);
        assert_eq!(resolve_ipv4("localhost:1234").await.unwrap().port(), 1234);
        for bad in [
            "",
            "-opt",
            "::1",
            "a\n",
            "a..b",
            "1.2.3.4:0",
            "a:65536",
            "a:80:80",
            "0.0.0.0",
            "a/b",
            "tcp://localhost",
        ] {
            assert!(resolve_ipv4(bad).await.is_err());
        }
    }
}
