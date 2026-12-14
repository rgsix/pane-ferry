//! Keyboard delivery when the focused client has no Wayland text-input object.
//! Use the existing authorized EIS lease. No clipboard writes or layout changes.
use crate::desktop_input::Lease;
use anyhow::{ensure, Context, Result};
use paneferry_backend_x11::DesktopInput;
use serde::Deserialize;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

const UNAVAILABLE: &str = "wayland_text_unavailable";

#[derive(Clone, Copy, Debug, PartialEq)]
struct Stroke {
    key: u8,
    shift: bool,
    control: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Entry {
    Layout,
    Gtk,
    GtkLiteral,
}

fn entry_mode(maps: &str) -> Entry {
    // Only the compositor-verified WebKitGTK client may use GTK Unicode entry.
    let (mut webkit, mut fcitx) = (false, false);
    for line in maps.lines() {
        let Some((_, name)) = line.rsplit_once('/') else {
            continue;
        };
        let name = name.strip_suffix(" (deleted)").unwrap_or(name);
        webkit |=
            name.starts_with("libwebkit2gtk-4.1.so") || name.starts_with("libwebkitgtk-6.0.so");
        fcitx |= matches!(name, "im-fcitx.so" | "im-fcitx5.so");
    }
    if !webkit {
        Entry::Layout
    } else if fcitx {
        // Fcitx can compose raw ASCII again and consume a following digit as
        // a candidate choice, even when those arrive in separate commits.
        Entry::GtkLiteral
    } else {
        Entry::Gtk
    }
}

fn plan(text: &str, keys: &HashMap<u16, (u8, bool)>, entry: Entry) -> Result<Vec<Vec<Stroke>>> {
    let key = |byte: u8| {
        let &(key, shift) = keys.get(&u16::from(byte)).context(UNAVAILABLE)?;
        Ok::<_, anyhow::Error>(Stroke {
            key,
            shift,
            control: false,
        })
    };
    // Validate the complete commit before the first press. Never synthesize
    // Return, Tab, Escape or other commands from committed text.
    let mut strokes = Vec::new();
    for ch in text.chars() {
        ensure!(!ch.is_control(), UNAVAILABLE);
        let sequence = if ch.is_ascii() && entry != Entry::GtkLiteral {
            vec![key(ch as u8)?]
        } else {
            ensure!(entry != Entry::Layout, UNAVAILABLE);
            let u = key(b'u')?;
            ensure!(!u.shift, UNAVAILABLE);
            let mut sequence = vec![Stroke {
                shift: true,
                control: true,
                ..u
            }];
            for digit in format!("{:x}", ch as u32).bytes() {
                sequence.push(key(digit)?);
            }
            sequence.push(key(b' ')?);
            sequence
        };
        strokes.push(sequence);
    }
    Ok(strokes)
}

#[derive(Deserialize)]
struct Layout {
    revision: u64,
    keys: HashMap<u16, (u8, bool)>,
}

/// The whole commit is checked up front. Yield between characters so a long
/// IME commit cannot monopolize the control loop or be split inside Ctrl+Shift+U.
pub(super) struct Delivery {
    pub window: u32,
    pub pid: u32,
    pub focus_serial: Option<u64>,
    revision: u64,
    shift: u8,
    control: u8,
    sequences: std::vec::IntoIter<Vec<Stroke>>,
}

impl Delivery {
    pub fn new(
        input: &Lease,
        window: u32,
        pid: u32,
        focus_serial: Option<u64>,
        text: &str,
    ) -> Result<Self> {
        let layout: Layout =
            serde_json::from_value(input.keyboard_layout()?).context(UNAVAILABLE)?;
        let entry = std::fs::read_to_string(format!("/proc/{pid}/maps"))
            .map(|maps| entry_mode(&maps))
            .unwrap_or(Entry::Layout);
        let steps = plan(text, &layout.keys, entry)?;
        let modifier = |symbol| {
            let &(code, shifted) = layout.keys.get(&symbol).context(UNAVAILABLE)?;
            ensure!(!shifted, UNAVAILABLE);
            Ok::<_, anyhow::Error>(code)
        };
        Ok(Self {
            window,
            pid,
            focus_serial,
            revision: layout.revision,
            shift: modifier(0xffe1)?,
            control: modifier(0xffe3)?,
            sequences: steps.into_iter(),
        })
    }

    pub fn pump(&mut self, input: &Lease, check: impl Fn() -> Result<()>) -> Result<bool> {
        let remaining = self.drain(|revision, codes| input.text_stroke(revision, codes, &check))?;
        if !remaining {
            input.sync()?;
        }
        Ok(remaining)
    }

    fn drain(&mut self, mut send: impl FnMut(u64, &[u8]) -> Result<()>) -> Result<bool> {
        let started = Instant::now();
        let mut count = 0;
        for sequence in self.sequences.by_ref() {
            count += sequence.len();
            for stroke in sequence {
                let mut codes = Vec::with_capacity(3);
                if stroke.control {
                    codes.push(self.control);
                }
                if stroke.shift {
                    codes.push(self.shift);
                }
                codes.push(stroke.key);
                send(self.revision, &codes)?;
            }
            if count >= 16 || started.elapsed() >= Duration::from_millis(8) {
                break;
            }
        }
        Ok(!self.sequences.as_slice().is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preflight_is_atomic_and_understands_shift_and_gtk_unicode() {
        let mut keys = ascii();
        keys.insert(u16::from(b'A'), (b'a', true));
        keys.insert(u16::from(b':'), (b';', true));
        let strokes = plan("A:中🙂", &keys, Entry::Gtk).unwrap();
        assert_eq!(
            strokes[0][0],
            Stroke {
                key: b'a',
                shift: true,
                control: false
            }
        );
        assert_eq!(strokes[1][0].key, b';');
        assert!(strokes[2][0].control && strokes[2][0].shift);
        assert_eq!(
            strokes[2].iter().map(|s| s.key).collect::<Vec<_>>(),
            b"u4e2d "
        );
        assert_eq!(
            strokes[3].iter().map(|s| s.key).collect::<Vec<_>>(),
            b"u1f642 "
        );
        assert!(plan("prefix🙂", &keys, Entry::Layout).is_err());
        assert!(plan("prefix\n", &keys, Entry::Gtk).is_err());
        keys.remove(&u16::from(b'2'));
        assert!(plan("prefix中", &keys, Entry::Gtk).is_err());
    }

    #[test]
    fn fcitx_cannot_recompose_committed_letters_or_consume_digits() {
        let webkit = "/usr/lib/libwebkit2gtk-4.1.so.0";
        let fcitx = "/usr/lib/gtk-3.0/immodules/im-fcitx.so";
        assert_eq!(entry_mode(fcitx), Entry::Layout);
        assert_eq!(entry_mode(webkit), Entry::Gtk);
        let mode = entry_mode(&format!("{fcitx}\n{webkit}"));
        assert_eq!(mode, Entry::GtkLiteral);
        let keys = ascii();
        let whole = plan("abc2026中文", &keys, mode).unwrap();
        let split: Vec<_> = ["abc", "2", "026", "中文"]
            .into_iter()
            .flat_map(|part| plan(part, &keys, mode).unwrap())
            .collect();
        assert_eq!(whole, split);
        assert!(whole.iter().all(|seq| seq[0].control && seq[0].shift));
        assert_eq!(
            whole.iter().flatten().map(|s| s.key).collect::<Vec<_>>(),
            b"u61 u62 u63 u32 u30 u32 u36 u4e2d u6587 "
        );
        assert!(plan("abc\t", &keys, mode).is_err());
        let mut missing = keys;
        missing.remove(&u16::from(b'u'));
        assert!(plan("abc", &missing, mode).is_err());
    }

    fn ascii() -> HashMap<u16, (u8, bool)> {
        (32..=126).map(|k| (u16::from(k), (k, false))).collect()
    }

    fn delivery(text: &str) -> Delivery {
        Delivery {
            window: 1,
            pid: 2,
            focus_serial: Some(3),
            revision: 4,
            shift: 50,
            control: 37,
            sequences: plan(text, &ascii(), Entry::Gtk).unwrap().into_iter(),
        }
    }

    #[test]
    fn broker_mapping_preserves_active_layout_and_modifiers() {
        let layout: Layout = serde_json::from_value(serde_json::json!({
            "status":"ready", "revision":1, "keys":{"121":[52,false],"89":[52,true],"65505":[50,false]}
        })).unwrap();
        let steps = plan("yY", &layout.keys, Entry::Layout).unwrap();
        assert_eq!(steps[0][0].key, 52);
        assert!(steps[1][0].shift);
        assert_eq!(layout.keys[&0xffe1], (50, false));
    }

    #[test]
    fn coalesced_unicode_yields_only_after_complete_characters() {
        let mut job = delivery(&"中".repeat(100));
        let mut output = Vec::new();
        loop {
            let more = job
                .drain(|revision, codes| {
                    assert_eq!(revision, 4);
                    if codes.last() == Some(&b'u') {
                        assert_eq!(codes, &[37, 50, b'u']);
                    }
                    output.push(*codes.last().unwrap());
                    Ok(())
                })
                .unwrap();
            assert_eq!(output.len() % 6, 0);
            if !more {
                break;
            }
        }
        assert_eq!(output, b"u4e2d ".repeat(100));
    }

    #[test]
    fn target_loss_stops_before_the_next_stroke() {
        let mut job = delivery("a中b");
        let mut sent = Vec::new();
        let result = job.drain(|_, codes| {
            ensure!(sent.is_empty(), "window_unavailable");
            sent.push(codes.to_vec());
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(sent, vec![vec![b'a']]);
    }
}
