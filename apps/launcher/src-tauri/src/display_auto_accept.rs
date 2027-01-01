//! Receiver-only preferences. A UUID identifies a device, but consent must
//! never carry over to a replacement certificate with the same UUID.
use crate::{
    network::{self, Device},
    runtime::{blocking, MutexExt},
    settings,
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::PathBuf, sync::Mutex};
use tauri::{AppHandle, Manager};

const PEER_LIMIT: usize = 32; // crates/network/src/service.rs
type Pins = BTreeMap<String, String>;

#[derive(Default)]
struct State {
    enabled: Pins,
    revision: u64,
    #[cfg(any(target_os = "linux", windows, test))]
    attempts: std::collections::HashSet<(String, String)>,
}

pub struct Service {
    path: PathBuf,
    state: Mutex<State>,
}

fn valid_pin(pin: &str) -> bool {
    pin.len() == 64
        && pin
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn paired_pin<'a>(status: &'a Value, id: &str) -> Option<&'a str> {
    status["peers"]
        .as_array()?
        .iter()
        .find(|p| p["device_id"] == id)?["fingerprint"]
        .as_str()
        .filter(|pin| valid_pin(pin))
}

impl Service {
    pub fn open(path: PathBuf) -> Self {
        let mut enabled: Pins = settings::load(&path);
        enabled.retain(|id, pin| {
            Device {
                peer_id: id.clone(),
            }
            .validate()
            .is_ok()
                && valid_pin(pin)
        });
        if enabled.len() > PEER_LIMIT {
            enabled.clear();
        }
        Self {
            path,
            state: Mutex::new(State {
                enabled,
                ..State::default()
            }),
        }
    }

    fn revision(&self) -> u64 {
        self.state.lock_recover().revision
    }

    // Never hold the settings lock across the network service's local IPC.
    // A revoke invalidates even a lookup started before the first enable.
    fn update(
        &self,
        revision: u64,
        status: &Value,
        change: Option<(String, bool)>,
    ) -> Result<Vec<String>, String> {
        if !status["peers"].is_array() {
            return Err("无法确认设备配对状态。".into());
        }
        let mut state = self.state.lock_recover();
        if state.revision != revision {
            return Err("设备配对或设置已变化，请刷新后重试。".into());
        }
        let mut next = state.enabled.clone();
        next.retain(|id, pin| paired_pin(status, id) == Some(pin.as_str()));
        if let Some((id, enabled)) = change {
            Device {
                peer_id: id.clone(),
            }
            .validate()
            .map_err(|e| e.to_string())?;
            if enabled {
                let pin = paired_pin(status, &id).ok_or("请先配对这台设备。")?;
                next.insert(id, pin.into());
                if next.len() > PEER_LIMIT {
                    return Err("已达到配对设备数量上限。".into());
                }
            } else {
                next.remove(&id);
            }
        }
        if next != state.enabled {
            settings::save(&self.path, &next).map_err(|_| "扩展屏设置保存失败，请重试。")?;
            state.enabled = next;
            state.revision += 1;
        }
        Ok(state.enabled.keys().cloned().collect())
    }

    pub fn forget(&self, peer: &str) {
        let mut state = self.state.lock_recover();
        state.revision += 1;
        if state.enabled.remove(peer).is_some()
            && settings::save(&self.path, &state.enabled).is_err()
        {
            eprintln!("撤销配对后清理扩展屏设置失败。");
        }
    }

    #[cfg(any(target_os = "linux", windows, test))]
    pub fn claim(&self, peer: &str, offer: &str, automatic: bool) -> Result<(), String> {
        // Keep the same guard through a workbench WebView reload. Manual
        // retries may reuse an offer, but never make it automatic again.
        let first = self
            .state
            .lock_recover()
            .attempts
            .insert((peer.into(), offer.into()));
        if automatic && !first {
            return Err("本次邀请已处理，可手动重试。".into());
        }
        Ok(())
    }

    #[cfg(any(target_os = "linux", windows, test))]
    pub fn check_enabled(&self, peer: &str, status: &Value) -> Result<(), String> {
        let state = self.state.lock_recover();
        let pin = state
            .enabled
            .get(peer)
            .ok_or("此设备未开启自动接受扩展屏。")?;
        if paired_pin(status, peer) != Some(pin) {
            return Err("设备配对已变化，请重新确认。".into());
        }
        Ok(())
    }
}

async fn preferences(
    app: AppHandle,
    change: Option<(String, bool)>,
) -> Result<Vec<String>, String> {
    let revision = app.state::<Service>().revision();
    blocking(move || {
        let status = network::manage(&app, json!({"op":"status"}))?;
        app.state::<Service>().update(revision, &status, change)
    })
    .await
}

#[tauri::command]
pub async fn display_extension_auto_accept_peers(app: AppHandle) -> Result<Vec<String>, String> {
    preferences(app, None).await
}

#[tauri::command]
pub async fn set_display_extension_auto_accept(
    app: AppHandle,
    peer_id: String,
    enabled: bool,
) -> Result<Vec<String>, String> {
    if enabled && !cfg!(any(windows, target_os = "linux")) {
        return Err("本机暂不支持接收扩展屏。".into());
    }
    preferences(app, Some((peer_id, enabled))).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, Service, String, Value) {
        let dir = tempfile::tempdir().unwrap();
        paneferry_platform::storage::private_directory(dir.path()).unwrap();
        let service = Service::open(dir.path().join("auto-accept.json"));
        let id = uuid::Uuid::new_v4().to_string();
        let status = json!({"peers":[{"device_id":id,"fingerprint":"a".repeat(64)}]});
        (dir, service, id, status)
    }

    #[test]
    fn default_off_persists_only_a_paired_identity_and_clears_on_revoke() {
        let (_dir, service, id, status) = fixture();
        assert!(service.update(0, &status, None).unwrap().is_empty());
        assert!(service.check_enabled(&id, &status).is_err());
        let enabled = service
            .update(0, &status, Some((id.clone(), true)))
            .unwrap();
        assert_eq!(enabled, std::slice::from_ref(&id));
        paneferry_platform::storage::check_private_file(&service.path).unwrap();
        let loaded = Service::open(service.path.clone());
        loaded.check_enabled(&id, &status).unwrap();
        loaded.forget(&id);
        assert!(Service::open(service.path)
            .update(0, &status, None)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn invalid_unpaired_or_replaced_identities_are_never_trusted() {
        let (_dir, service, id, mut status) = fixture();
        for bad in ["not-a-uuid".to_string(), uuid::Uuid::new_v4().to_string()] {
            assert!(service.update(0, &status, Some((bad, true))).is_err());
        }
        service
            .update(0, &status, Some((id.clone(), true)))
            .unwrap();
        status["peers"][0]["fingerprint"] = json!("b".repeat(64));
        assert!(service.check_enabled(&id, &status).is_err());
        assert!(service
            .update(service.revision(), &status, None)
            .unwrap()
            .is_empty());
        status["peers"][0]["fingerprint"] = json!("");
        assert!(service
            .update(service.revision(), &status, Some((id, true)))
            .is_err());
    }

    #[test]
    fn rejects_invalid_and_oversized_saved_lists() {
        let (_dir, service, id, _) = fixture();
        let mut pins = Pins::from([("invalid".into(), "a".repeat(64)), (id, "bad".into())]);
        settings::save(&service.path, &pins).unwrap();
        assert!(Service::open(service.path.clone())
            .state
            .lock_recover()
            .enabled
            .is_empty());
        for _ in 0..=PEER_LIMIT {
            pins.insert(uuid::Uuid::new_v4().to_string(), "a".repeat(64));
        }
        settings::save(&service.path, &pins).unwrap();
        assert!(Service::open(service.path)
            .state
            .lock_recover()
            .enabled
            .is_empty());
    }

    #[test]
    fn attempts_survive_renderer_reload_and_allow_manual_retry_only() {
        let (_dir, service, id, _) = fixture();
        service.claim(&id, "one", true).unwrap();
        service.claim(&id, "two", false).unwrap();
        assert!(service.claim(&id, "one", true).is_err());
        assert!(service.claim(&id, "two", true).is_err());
        service.claim(&id, "one", false).unwrap();
        service.claim("another", "one", true).unwrap();
        service.claim(&id, "three", true).unwrap();
    }

    #[test]
    fn revoke_invalidates_even_the_first_in_flight_enable() {
        let (_dir, service, id, status) = fixture();
        let before_lookup = service.revision();
        service.forget(&id);
        assert!(service
            .update(before_lookup, &status, Some((id.clone(), true)))
            .is_err());
        assert!(service.check_enabled(&id, &status).is_err());
        assert!(!service.path.exists());
    }

    #[test]
    fn failed_save_preserves_preferences_but_revoke_still_disables() {
        let (_dir, service, id, status) = fixture();
        service
            .update(0, &status, Some((id.clone(), true)))
            .unwrap();
        std::fs::remove_file(&service.path).unwrap();
        std::fs::create_dir(&service.path).unwrap();
        assert!(service
            .update(service.revision(), &status, Some((id.clone(), false)))
            .is_err());
        service.check_enabled(&id, &status).unwrap();
        service.forget(&id);
        assert!(service.check_enabled(&id, &status).is_err());
        assert!(service
            .update(service.revision(), &status, Some((id.clone(), true)))
            .is_err());
        assert!(service.check_enabled(&id, &status).is_err());
    }
}
