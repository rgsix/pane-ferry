//! A slow window cannot block the publisher's control/other-window reader.
//! After losing a coded frame, discard its dependent frames until an IDR.
use crate::framing::{validate_skipped_frame, Packet};
use serde_json::Value;
use std::sync::Arc;
use tokio::{
    sync::{mpsc, Semaphore},
    task::AbortHandle,
};

pub(crate) struct MediaQueue {
    pub serial: u64,
    pub sender: Option<mpsc::Sender<Packet>>,
    pub worker: Option<AbortHandle>,
    waiting_keyframe: bool,
}
impl Default for MediaQueue {
    fn default() -> Self {
        Self {
            serial: 0,
            sender: None,
            worker: None,
            waiting_keyframe: true,
        }
    }
}
impl MediaQueue {
    pub fn needs_keyframe(&self) -> bool {
        self.waiting_keyframe
    }
    pub fn prepare(&self, value: Value, barrier: u64) -> anyhow::Result<Option<Packet>> {
        if self.waiting_keyframe && value["key_frame"] != true {
            validate_skipped_frame(&value)?;
            return Ok(None);
        }
        Ok(Some(Packet::new(value, barrier)?))
    }
    pub fn prepare_binary(
        &self,
        meta: Value,
        payload: Vec<u8>,
        barrier: u64,
    ) -> anyhow::Result<Option<Packet>> {
        // read_local has already checked the header, metadata and payload length.
        if self.waiting_keyframe && meta["key_frame"] != true {
            return Ok(None);
        }
        Ok(Some(Packet::from_binary(meta, payload, barrier)?))
    }
    pub fn failed(&mut self) {
        self.sender = None;
        if let Some(worker) = self.worker.take() {
            worker.abort();
        }
        self.waiting_keyframe = true;
    }
    pub fn enqueue(&mut self, mut packet: Packet, budget: &Arc<Semaphore>) {
        if self.waiting_keyframe && packet.value()["key_frame"] != true {
            return;
        }
        if !packet.try_reserve(budget) {
            eprintln!("PF_MEDIA dropped=budget");
            self.waiting_keyframe = true;
            return;
        }
        match self.sender.as_ref().map(mpsc::Sender::try_reserve) {
            Some(Ok(permit)) => {
                permit.send(packet);
                self.waiting_keyframe = false;
                return;
            }
            Some(Err(mpsc::error::TrySendError::Full(()))) => {
                eprintln!("PF_MEDIA dropped=queue_full");
                self.waiting_keyframe = true;
                return;
            }
            Some(Err(mpsc::error::TrySendError::Closed(()))) | None => {}
        }
        eprintln!("PF_MEDIA dropped=closed");
        self.failed();
    }
}
impl Drop for MediaQueue {
    fn drop(&mut self) {
        self.failed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn frame(n: u64, key: bool) -> Packet {
        Packet::new(
            json!({"type":"frame","codec":"h264","data":"YQ==","seq":n,"key_frame":key}),
            1,
        )
        .unwrap()
    }
    #[test]
    fn skipped_dependencies_still_require_valid_frames_and_keep_the_watermark() {
        let slot = MediaQueue::default();
        for data in [
            "", "Zg==", "Zm8=", "YWJj", "Zm9v+/8=", "AA", "G===", "AB==", "!!!/AAAA", "Zg==ZA==",
        ] {
            let value = json!({"type":"frame","codec":"h264","data":data,"key_frame":false});
            let valid = Packet::new(value.clone(), 9).is_ok();
            let skipped = slot.prepare(value, 9);
            assert_eq!(valid, skipped.is_ok(), "{data}");
            if valid {
                assert!(skipped.unwrap().is_none());
            }
        }
        assert!(slot
            .prepare(json!({"type":"frame","codec":"h264"}), 9)
            .is_err());
        assert!(slot.prepare(json!({"type":"frame","png":null}), 9).is_err());
        let key = slot
            .prepare(
                json!({"type":"frame","codec":"h264","data":"YQ==","key_frame":true}),
                10,
            )
            .unwrap()
            .unwrap();
        assert_eq!(key.barrier(), 10);
        assert_eq!(key.payload(), b"a");
        assert!(slot.needs_keyframe());
    }

    #[tokio::test]
    async fn binary_frames_skip_dependencies_after_loss_and_keep_the_new_keyframe_watermark() {
        let meta = |key| json!({"version":1,"type":"frame","codec":"h264","key_frame":key});
        let budget = Arc::new(Semaphore::new(1024));
        let (tx, mut rx) = mpsc::channel(1);
        let mut slot = MediaQueue::default();
        slot.sender = Some(tx);
        let key = slot
            .prepare_binary(meta(true), vec![1], 5)
            .unwrap()
            .unwrap();
        slot.enqueue(key, &budget);
        let lost = slot
            .prepare_binary(meta(false), vec![2], 6)
            .unwrap()
            .unwrap();
        slot.enqueue(lost, &budget);
        assert!(slot.needs_keyframe());
        assert_eq!(rx.recv().await.unwrap().barrier(), 5);
        assert!(slot
            .prepare_binary(meta(false), vec![3], 7)
            .unwrap()
            .is_none());
        assert_eq!(budget.available_permits(), 1024);
        let key = slot
            .prepare_binary(meta(true), vec![4], 8)
            .unwrap()
            .unwrap();
        slot.enqueue(key, &budget);
        assert!(!slot.needs_keyframe());
        let key = rx.recv().await.unwrap();
        assert_eq!(key.barrier(), 8);
        assert_eq!(key.payload(), &[4]);
    }

    #[tokio::test]
    async fn slow_window_drops_dependencies_until_a_keyframe_and_releases_quota() {
        let budget = Arc::new(Semaphore::new(1024));
        let (tx, mut rx) = mpsc::channel(2);
        let mut slot = MediaQueue::default();
        slot.sender = Some(tx);
        slot.enqueue(frame(1, true), &budget);
        slot.enqueue(frame(2, false), &budget);
        slot.enqueue(frame(3, false), &budget); // full: 3 and its dependents cannot be decoded
        assert_eq!(rx.recv().await.unwrap().value()["seq"], 1);
        slot.enqueue(frame(4, false), &budget); // space is available, still reject a dependent
        assert_eq!(rx.recv().await.unwrap().value()["seq"], 2);
        assert!(rx.try_recv().is_err());
        slot.enqueue(frame(5, true), &budget);
        assert_eq!(rx.recv().await.unwrap().value()["seq"], 5);
        assert_eq!(budget.available_permits(), 1024);
    }
    #[test]
    fn closed_queue_releases_quota_and_requires_a_new_keyframe() {
        let budget = Arc::new(Semaphore::new(1024));
        let (tx, rx) = mpsc::channel(1);
        let mut slot = MediaQueue::default();
        slot.sender = Some(tx);
        slot.enqueue(frame(1, true), &budget);
        assert!(!slot.needs_keyframe());
        drop(rx);
        slot.enqueue(frame(2, false), &budget);
        assert!(slot.sender.is_none());
        assert!(slot.needs_keyframe());
        assert_eq!(budget.available_permits(), 1024);
    }
    #[tokio::test]
    async fn destroying_a_window_releases_a_blocked_worker_and_its_buffer() {
        let budget = Arc::new(Semaphore::new(1024));
        let (tx, mut rx) = mpsc::channel(2);
        let task = tokio::spawn(async move {
            let _packet = rx.recv().await;
            std::future::pending::<()>().await;
        });
        let mut slot = MediaQueue::default();
        slot.sender = Some(tx);
        slot.worker = Some(task.abort_handle());
        slot.enqueue(frame(1, true), &budget);
        tokio::task::yield_now().await;
        assert!(budget.available_permits() < 1024);
        drop(slot);
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(budget.available_permits(), 1024);
    }
}
