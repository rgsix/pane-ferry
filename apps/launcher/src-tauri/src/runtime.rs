//! Synchronous platform calls run on Tokio's blocking pool. Never log the
//! captured request (it can include a pairing invitation or user input).
use crate::network::{self, Device};
use paneferry_transport::{Error, Target};
use std::sync::{Mutex, MutexGuard};

pub async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| "本机操作未能完成。")?
}

pub async fn resolve_target(app: &tauri::AppHandle, device: &Device) -> Result<Target, Error> {
    let (app, device) = (app.clone(), device.clone());
    tokio::task::spawn_blocking(move || network::target(&app, &device))
        .await
        .map_err(|_| Error::Connection)?
}

pub trait MutexExt<T> {
    fn lock_recover(&self) -> MutexGuard<'_, T>;
}

impl<T> MutexExt<T> for Mutex<T> {
    fn lock_recover(&self) -> MutexGuard<'_, T> {
        self.lock().unwrap_or_else(|error| {
            eprintln!("启动器状态锁异常，正在恢复。");
            self.clear_poison();
            error.into_inner()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poisoned_lock_remains_usable() {
        let value = Mutex::new(1);
        let _ = std::panic::catch_unwind(|| {
            let _guard = value.lock().unwrap();
            panic!("fixture");
        });
        *value.lock_recover() += 1;
        assert_eq!(*value.lock().unwrap(), 2);
    }

    #[tokio::test]
    async fn platform_calls_leave_the_runtime_worker() {
        let worker = std::thread::current().id();
        let other = blocking(|| Ok(std::thread::current().id())).await.unwrap();
        assert_ne!(worker, other);
    }
}
