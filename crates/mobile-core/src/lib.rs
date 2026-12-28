//! PaneFerry's in-process receiver. Operations that open a channel, persist
//! identity or wait for clipboard text are synchronous and belong on an IO
//! thread. Session input and frame acknowledgements only enqueue bounded work.
mod control;
mod session;
mod video;
mod wire;

#[cfg(any(target_os = "android", feature = "host-jni"))]
mod android_jni;

use anyhow::{ensure, Context, Result};
use paneferry_network::service::Service;
use serde::{Deserialize, Serialize};
use std::{
    future::Future,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::runtime::{Builder, Handle, Runtime};

pub use control::{DisplayExtensionSession, WindowSession};
pub use paneferry_protocol::LaunchMode;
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

// The endpoint is IPv4. Resolve names once, then persist the concrete address
// through Service. A new address never replaces the peer's certificate pin.
async fn resolve(input: &str) -> Result<SocketAddr> {
    let (host, port) = match input.split_once(':') {
        Some((host, port)) => {
            ensure!(
                !port.is_empty() && port.bytes().all(|c| c.is_ascii_digit()),
                "invalid_address"
            );
            (host, port.parse::<u16>().ok().context("invalid_address")?)
        }
        None => (input, 42424),
    };
    ensure!(
        port != 0
            && host.len() <= 253
            && host.split('.').all(|part| {
                !part.is_empty()
                    && part.len() <= 63
                    && !part.starts_with('-')
                    && !part.ends_with('-')
                    && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            }),
        "invalid_address"
    );
    let addr = if let Ok(ip) = host.parse::<Ipv4Addr>() {
        ip
    } else {
        let addresses = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::lookup_host((host, port)),
        )
        .await??;
        addresses
            .filter_map(|addr| match addr {
                SocketAddr::V4(a) => Some(*a.ip()),
                _ => None,
            })
            .next()
            .context("invalid_address")?
    };
    ensure!(
        !addr.is_unspecified() && !addr.is_broadcast() && !addr.is_multicast(),
        "invalid_address"
    );
    Ok(SocketAddrV4::new(addr, port).into())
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
            .build()?;
        let service = {
            let _guard = runtime.enter();
            Service::new_client_only(state_dir, device_name, None)?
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
        self.run(async {
            let address = resolve(&address).await?;
            let peer = self
                .service
                .pair(&invitation, &address.to_string())
                .await
                .map_err(|_| anyhow::anyhow!("pair_failed"))?;
            self.status()
                .peers
                .into_iter()
                .find(|p| p.device_id == peer.device_id)
                .context("unpaired_device")
        })
    }

    pub fn update_peer_address(&self, peer_id: String, address: String) -> Result<()> {
        check_peer(&peer_id)?;
        self.run(async {
            self.service
                .update_address(&peer_id, resolve(&address).await?)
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

    #[tokio::test]
    async fn only_accept_concrete_ipv4_endpoints_or_host_names() {
        assert_eq!(resolve("127.0.0.1").await.unwrap().port(), 42424);
        assert_eq!(resolve("localhost:1234").await.unwrap().port(), 1234);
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
            assert!(resolve(bad).await.is_err());
        }
    }
}
