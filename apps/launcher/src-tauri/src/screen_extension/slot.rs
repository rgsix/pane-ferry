use super::stream::{Driver, Receiver};
use std::{path::PathBuf, sync::Arc};

/// Keep the reservation through reconnect, window teardown and confirmed
/// release. Never hold the lock while creating a webview or doing I/O.
#[derive(Default)]
pub(super) struct Slot {
    current: Option<Arc<Receiver>>,
    failure: Option<String>,
}

impl Slot {
    pub fn reserve(
        &mut self,
        peer: &str,
        offer: &str,
        route: PathBuf,
    ) -> Result<Option<(Arc<Receiver>, Driver)>, String> {
        if let Some(current) = &self.current {
            return if current.peer == peer && current.offer == offer {
                Ok(None)
            } else {
                Err("本机屏幕正在显示另一条扩展连接。".into())
            };
        }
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
        if let Some(r) = self.current.as_ref().filter(|r| r.peer == peer) {
            r.close(false);
        }
        if self.failure.as_deref() == Some(peer) {
            self.failure = None;
        }
    }

    pub fn shutdown(&self) {
        if let Some(receiver) = &self.current {
            receiver.close(false);
        }
    }

    pub fn finish(&mut self, label: &str, failed: bool) {
        if let Some(r) = self.current.as_ref().filter(|r| r.label == label) {
            self.failure = failed.then(|| r.peer.clone());
            self.current = None;
        }
    }
}
