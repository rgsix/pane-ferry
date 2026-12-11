//! Keyboard delivery when the focused client has no Wayland text-input object.
//! Use the existing authorized EIS lease. No clipboard writes or layout changes.
use anyhow::{ensure, Context, Result};
use paneferry_backend_x11::{Backend as X11, DesktopInput};
use std::collections::HashMap;

const UNAVAILABLE: &str = "wayland_text_unavailable";

#[derive(Clone, Copy, Debug, PartialEq)]
struct Stroke {
    key: u8,
    shift: bool,
    control: bool,
}

fn webkit_gtk(pid: u32) -> bool {
    // The GTK Unicode entry sequence is not portable to other toolkits.
    // Look only for the mapped library in the compositor-verified client.
    std::fs::read_to_string(format!("/proc/{pid}/maps")).is_ok_and(|maps| {
        maps.lines().any(|s| {
            let name = s.rsplit('/').next().unwrap_or_default();
            name.starts_with("libwebkit2gtk-4.1.so") || name.starts_with("libwebkitgtk-6.0.so")
        })
    })
}

fn plan(text: &str, keys: &HashMap<u8, (u8, bool)>, unicode: bool) -> Result<Vec<Vec<Stroke>>> {
    let key = |byte| {
        let &(key, shift) = keys.get(&byte).context(UNAVAILABLE)?;
        Ok::<_, anyhow::Error>(Stroke {
            key,
            shift,
            control: false,
        })
    };
    // Validate the complete commit before the first press. Never synthesize
    // Return, Tab, Escape or other commands from committed text.
    let mut strokes = Vec::new();
    let mut count = 0;
    for ch in text.chars() {
        ensure!(!ch.is_control(), UNAVAILABLE);
        let sequence = if ch.is_ascii() {
            vec![key(ch as u8)?]
        } else {
            ensure!(unicode, UNAVAILABLE);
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
        count += sequence.len();
        ensure!(count <= 512, UNAVAILABLE);
        strokes.push(sequence);
    }
    Ok(strokes)
}

fn send_stroke(
    stroke: Stroke,
    shift: u8,
    control: u8,
    mut send: impl FnMut(u8, bool) -> Result<()>,
) -> Result<()> {
    let mut held = Vec::with_capacity(3);
    let mut result = (|| {
        for code in [
            stroke.control.then_some(control),
            stroke.shift.then_some(shift),
            Some(stroke.key),
        ]
        .into_iter()
        .flatten()
        {
            send(code, true)?;
            held.push(code);
        }
        Ok(())
    })();
    for code in held.into_iter().rev() {
        result = result.and(send(code, false));
    }
    result
}

pub(super) fn commit(
    input: &dyn DesktopInput,
    keymap: &X11,
    pid: u32,
    text: &str,
    check: impl Fn() -> Result<()>,
) -> Result<()> {
    let keys = keymap.printable_keys()?;
    let steps = plan(text, &keys, !text.is_ascii() && webkit_gtk(pid))?;
    let shift = keymap.keycode(0xffe1)?;
    let control = keymap.keycode(0xffe3)?;
    let mut budget = 0;
    for sequence in steps {
        if budget < sequence.len() {
            input.sync()?;
            check()?;
            budget = 16;
        }
        budget -= sequence.len();
        for stroke in sequence {
            if let Err(error) =
                send_stroke(stroke, shift, control, |code, down| input.key(code, down))
            {
                input.release_all();
                return Err(error);
            }
        }
    }
    input.sync()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preflight_is_atomic_and_understands_shift_and_gtk_unicode() {
        let mut keys: HashMap<_, _> = (32..=126).map(|k| (k, (k, false))).collect();
        keys.insert(b'A', (b'a', true));
        keys.insert(b':', (b';', true));
        let strokes = plan("A:中🙂", &keys, true).unwrap();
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
        assert!(plan("prefix🙂", &keys, false).is_err());
        assert!(plan("prefix\n", &keys, true).is_err());
        assert!(plan(&"z".repeat(513), &keys, true).is_err());
        keys.remove(&b'2');
        assert!(plan("prefix中", &keys, true).is_err());
    }

    #[test]
    fn failed_key_down_releases_both_modifiers() {
        let mut events = Vec::new();
        let result = send_stroke(
            Stroke {
                key: 30,
                shift: true,
                control: true,
            },
            50,
            37,
            |k, down| {
                events.push((k, down));
                ensure!(k != 30, "injection failed");
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!(
            events,
            [(37, true), (50, true), (30, true), (50, false), (37, false)]
        );
    }
}
