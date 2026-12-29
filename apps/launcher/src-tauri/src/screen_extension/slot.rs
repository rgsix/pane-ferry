use super::stream::{Driver, Receiver, Stopped};
use paneferry_transport::DisplayExtensionPeer;
use std::{collections::HashMap, future::Future, path::PathBuf, sync::Arc};
use tokio::sync::{oneshot, watch};

/// Keep the reservation through reconnect. After exit, a source may still
/// advertise the old offer until it receives the release or times out.
#[derive(Default)]
pub(super) struct Slot {
    closed: watch::Sender<bool>,
    current: Option<Arc<Receiver>>,
    revoked: bool,
    failure: Option<String>,
    retired: HashMap<String, Retired>,
}

struct Retired {
    offer: String,
    // Dropping this entry on unpair or replacement cancels the retry loop.
    _cancel: oneshot::Sender<()>,
}

impl Slot {
    // The workbench can close while another remote window keeps Tauri alive.
    // Subscribe under the lock, then drop the lock before polling the network.
    pub fn while_open<T>(
        &self,
        query: impl Future<Output = Result<T, String>>,
    ) -> impl Future<Output = Result<T, String>> {
        let mut closed = self.closed.subscribe();
        async move {
            tokio::select! {
                biased;
                _ = closed.wait_for(|v| *v) => Err("工作台已关闭。".into()),
                response = query => response,
            }
        }
    }

    fn retired(&self, peer: &str, offer: &str) -> bool {
        self.retired.get(peer).is_some_and(|r| r.offer == offer)
    }

    pub fn filter_offer(&self, peer: &str, remote: &mut DisplayExtensionPeer) {
        if remote
            .offer
            .as_deref()
            .is_some_and(|id| self.retired(peer, id))
        {
            remote.offer = None;
            remote.pending_ms = None;
            remote.allow_input = None;
        }
    }

    pub fn reserve(
        &mut self,
        peer: &str,
        offer: &str,
        route: PathBuf,
    ) -> Result<Option<(Arc<Receiver>, Driver)>, String> {
        // Shutdown may also occur after the query but before reservation.
        if *self.closed.borrow() {
            return Err("工作台已关闭。".into());
        }
        if self.retired(peer, offer) {
            return Err("这次副屏连接已退出，请等待对方重新邀请。".into());
        }
        if let Some(current) = &self.current {
            return if current.peer == peer && current.offer == offer {
                Ok(None)
            } else {
                Err("本机屏幕正在显示另一条扩展连接。".into())
            };
        }
        self.retired.remove(peer);
        self.failure = None;
        let (receiver, driver) = Receiver::new(peer.into(), offer.into(), route);
        self.current = Some(receiver.clone());
        Ok(Some((receiver, driver)))
    }

    pub fn window(&self, label: &str) -> Result<Arc<Receiver>, String> {
        self.current
            .as_ref()
            .filter(|r| r.label == label)
            .cloned()
            .ok_or_else(|| "副屏窗口已关闭。".into())
    }

    pub fn status(&mut self, peer: &str) -> Result<Option<(String, &'static str)>, String> {
        if self.failure.as_deref() == Some(peer) {
            self.failure = None;
            return Err(
                "副屏连接失败，请检查网络、源设备的录屏权限和本机 WebView2 的 H.264 解码支持。"
                    .into(),
            );
        }
        Ok(self
            .current
            .as_ref()
            .filter(|r| r.peer == peer)
            .map(|r| (r.offer.clone(), r.phase())))
    }

    pub fn detach(&self, peer: &str, offer: &str) -> Result<(), String> {
        if let Some(r) = &self.current {
            if r.peer != peer || r.offer != offer {
                return Err("当前设备已切换，请刷新。".into());
            }
            r.close(false);
        }
        Ok(())
    }

    pub fn forget(&mut self, peer: &str) {
        self.retired.remove(peer);
        if let Some(r) = self.current.as_ref().filter(|r| r.peer == peer) {
            self.revoked = true;
            r.close(false);
        }
        if self.failure.as_deref() == Some(peer) {
            self.failure = None;
        }
    }

    pub fn shutdown(&self) {
        self.closed.send_replace(true);
        if let Some(receiver) = &self.current {
            receiver.close(false);
        }
    }

    pub fn finish(
        &mut self,
        label: &str,
        stopped: Stopped,
    ) -> Option<impl Future<Output = ()> + Send + 'static> {
        let r = self.current.take_if(|r| r.label == label)?;
        if std::mem::take(&mut self.revoked) {
            return None;
        }
        self.failure = stopped.failed.then(|| r.peer.clone());
        let release = stopped.release?;
        let (cancel, cancelled) = oneshot::channel();
        self.retired.insert(
            r.peer.clone(),
            Retired {
                offer: r.offer.clone(),
                _cancel: cancel,
            },
        );
        Some(async move {
            tokio::select! {
                biased;
                _ = cancelled => (),
                _ = release.run() => (),
            }
        })
    }
}
