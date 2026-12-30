//! One adapter and one heartbeat across the publisher's per-connection desktops.
#[cfg(windows)]
mod device;

use crate::extension::{select, Output};
use anyhow::{ensure, Result};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};

const UNAVAILABLE: &str = "display_extension_unavailable";
const HEARTBEAT: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    Add,
    Remove(u16),
    Update,
    Version,
}

impl Command {
    fn encode(self) -> (u32, [u8; 32]) {
        let mut input = [0; 32];
        let code = match self {
            Self::Add => 0x0022_e004,
            Self::Remove(index) => {
                input[..2].copy_from_slice(&index.to_be_bytes());
                0x0022_a008
            }
            Self::Update => 0x0022_a00c,
            Self::Version => 0x0022_e010,
        };
        (code, input)
    }
}

trait Device: Send {
    fn ioctl(&mut self, command: Command) -> Result<u32>;
}

struct Driver {
    device: Box<dyn Device>,
    active_indices: HashSet<u16>,
    running: bool,
}

impl Driver {
    fn unplug(&mut self, index: u16) {
        if self.active_indices.remove(&index) {
            if let Err(error) = self.device.ioctl(Command::Remove(index)) {
                eprintln!("PaneFerry Windows: VDD removal failed: {error}");
            }
            let _ = self.device.ioctl(Command::Update);
        }
    }
}

struct DynamicVdd {
    driver: Mutex<Driver>,
    // Serialize snapshot -> ADD -> discovery, without blocking the heartbeat.
    plugging: Mutex<()>,
}

struct Plug {
    manager: Arc<DynamicVdd>,
    index: u16,
}

impl Drop for Plug {
    fn drop(&mut self) {
        self.manager.driver().unplug(self.index);
    }
}

impl DynamicVdd {
    fn new(device: impl Device + 'static) -> Arc<Self> {
        Arc::new(Self {
            driver: Mutex::new(Driver {
                device: Box::new(device),
                active_indices: HashSet::new(),
                running: false,
            }),
            plugging: Mutex::new(()),
        })
    }

    fn driver(&self) -> MutexGuard<'_, Driver> {
        self.driver.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn start_heartbeat(self: &Arc<Self>) -> Result<()> {
        let manager = Arc::downgrade(self);
        thread::Builder::new()
            .name("paneferry.vdd".into())
            .spawn(move || loop {
                thread::sleep(HEARTBEAT);
                let Some(manager) = manager.upgrade() else {
                    break;
                };
                let mut driver = manager.driver();
                if driver.active_indices.is_empty() {
                    driver.running = false;
                    break;
                }
                let _ = driver.device.ioctl(Command::Update);
            })?;
        Ok(())
    }

    fn add(self: &Arc<Self>) -> Result<Plug> {
        let mut driver = self.driver();
        let index = driver.device.ioctl(Command::Add)?;
        ensure!(index < 16, UNAVAILABLE);
        let index = index as u16;
        ensure!(driver.active_indices.insert(index), UNAVAILABLE);
        let result = driver.device.ioctl(Command::Update).and_then(|_| {
            if !driver.running {
                self.start_heartbeat()?;
                driver.running = true;
            }
            Ok(())
        });
        if let Err(error) = result {
            driver.unplug(index);
            return Err(error);
        }
        Ok(Plug {
            manager: self.clone(),
            index,
        })
    }

    fn discover(
        self: &Arc<Self>,
        excluded: &HashSet<String>,
        mut enumerate: impl FnMut() -> Result<Vec<Output>>,
        timeout: Duration,
    ) -> Result<(Plug, Output)> {
        let _lock = self.plugging.lock().unwrap_or_else(|e| e.into_inner());
        let mut existing = excluded.clone();
        existing.extend(enumerate()?.into_iter().map(|d| d.target.id));
        // The guard owns the index before the first fallible poll. On any
        // error it unplugs immediately, even if no HMONITOR ever appeared.
        let plug = self.add()?;
        let deadline = Instant::now() + timeout;
        loop {
            let outputs = enumerate()?;
            if let Some(output) = select(&outputs, |d| !existing.contains(&d.target.id)) {
                return Ok((plug, output.clone()));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            ensure!(!remaining.is_zero(), UNAVAILABLE);
            thread::sleep(remaining.min(Duration::from_millis(60)));
        }
    }
}

#[cfg(windows)]
fn shared() -> Result<Arc<DynamicVdd>> {
    use std::sync::Weak;
    // Only active leases retain the device. Probes never pin an absent, disabled
    // or subsequently reinstalled adapter in long-lived publisher processes.
    static CURRENT: Mutex<Weak<DynamicVdd>> = Mutex::new(Weak::new());
    let mut current = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(manager) = current.upgrade() {
        return Ok(manager);
    }
    let manager = DynamicVdd::new(device::Adapter::open()?);
    *current = Arc::downgrade(&manager);
    Ok(manager)
}

#[cfg(windows)]
pub(super) fn is_available() -> bool {
    shared()
        .and_then(|manager| manager.driver().device.ioctl(Command::Version))
        .is_ok()
}

#[cfg(windows)]
pub(super) fn plug_display(
    requested: Option<crate::extension::Mode>,
    excluded_ids: &HashSet<String>,
) -> Result<crate::extension::Display> {
    use super::extension_display;
    use crate::extension::Display;
    let (plug, output) = shared()?.discover(
        excluded_ids,
        extension_display::outputs,
        Duration::from_secs(4),
    )?;
    let display = match requested {
        Some(mode) => extension_display::activate(&output, mode)?,
        None => Display::new(output, None),
    };
    Ok(Display::new(
        display.output.clone(),
        Some(Box::new(move || {
            // Restore the temporary mode while the output still exists.
            drop(display);
            drop(plug);
        })),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_payloads_are_zero_padded_and_remove_is_big_endian() {
        for (command, code) in [
            (Command::Add, 0x0022_e004),
            (Command::Update, 0x0022_a00c),
            (Command::Version, 0x0022_e010),
        ] {
            assert_eq!(command.encode(), (code, [0; 32]));
        }
        let (code, payload) = Command::Remove(0x1234).encode();
        assert_eq!(code, 0x0022_a008);
        assert_eq!(&payload[..2], &[0x12, 0x34]);
        assert_eq!(&payload[2..], &[0; 30]);
        assert_eq!(&Command::Remove(15).encode().1[..2], &[0, 15]);
    }

    struct Fake {
        calls: Arc<Mutex<Vec<Command>>>,
        index: u32,
        fail_update: bool,
    }

    impl Device for Fake {
        fn ioctl(&mut self, command: Command) -> Result<u32> {
            self.calls.lock().unwrap().push(command);
            ensure!(
                !(self.fail_update && command == Command::Update),
                "update failed"
            );
            let index = self.index;
            if command == Command::Add {
                self.index = self.index.saturating_add(1);
            }
            Ok(index)
        }
    }

    #[test]
    fn discovery_skips_existing_excluded_and_physical_displays_and_keeps_other_plugs_alive() {
        use crate::extension::tests::output;
        let calls = Arc::default();
        let manager = DynamicVdd::new(Fake {
            calls: Arc::clone(&calls),
            index: 0,
            fail_update: false,
        });
        let mut before = vec![
            output("primary", 0, true, "Intel"),
            output("existing", 1920, false, "MTT VDD"),
        ];
        let mut after = before.clone();
        after.extend([
            output("excluded", 3840, false, "Parsec VDD"),
            output("physical", -1920, false, "Dell"),
            output("wanted", 5760, false, "Parsec VDD"),
        ]);
        let (first, selected) = manager
            .discover(
                &HashSet::from(["excluded".into()]),
                || Ok(std::mem::replace(&mut before, after.clone())),
                Duration::ZERO,
            )
            .unwrap();
        assert_eq!(selected.target.id, "wanted");
        let second = manager.add().unwrap();
        assert_eq!(manager.driver().active_indices, HashSet::from([0, 1]));
        drop(first);
        assert_eq!(manager.driver().active_indices, HashSet::from([1]));
        let deadline = Instant::now() + Duration::from_secs(3);
        calls.lock().unwrap().clear();
        while calls.lock().unwrap().is_empty() {
            assert!(Instant::now() < deadline, "missing heartbeat");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(calls.lock().unwrap()[0], Command::Update);
        drop(second);
        while manager.driver().running {
            assert!(Instant::now() < deadline, "heartbeat did not exit");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(calls
            .lock()
            .unwrap()
            .ends_with(&[Command::Remove(1), Command::Update]));
    }

    #[test]
    fn invalid_indices_are_never_truncated_or_removed() {
        for index in [16, 65536, u32::MAX] {
            let calls = Arc::default();
            let manager = DynamicVdd::new(Fake {
                calls: Arc::clone(&calls),
                index,
                fail_update: false,
            });
            assert!(manager.add().is_err());
            assert_eq!(*calls.lock().unwrap(), [Command::Add]);
        }
    }

    #[test]
    fn failed_heartbeat_poll_or_timeout_rolls_back_the_plug() {
        for (fail_update, fail_poll) in [(true, false), (false, true), (false, false)] {
            let calls = Arc::default();
            let manager = DynamicVdd::new(Fake {
                calls: Arc::clone(&calls),
                index: 7,
                fail_update,
            });
            let mut polls = 0;
            let result = manager.discover(
                &HashSet::new(),
                || {
                    polls += 1;
                    ensure!(!fail_poll || polls == 1, "enumeration failed");
                    Ok(vec![])
                },
                Duration::ZERO,
            );
            assert!(result.is_err());
            assert!(manager.driver().active_indices.is_empty());
            assert_eq!(
                *calls.lock().unwrap(),
                [
                    Command::Add,
                    Command::Update,
                    Command::Remove(7),
                    Command::Update
                ]
            );
        }
    }
}
