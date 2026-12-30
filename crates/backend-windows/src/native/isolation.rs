//! Background input never calls the foreground preparation path. Only an
//! explicit activation can opt into SendInput, while that surface stays active.
use super::*;
use std::collections::HashMap;
use windows::Win32::Graphics::Gdi::ScreenToClient;

#[derive(Clone)]
struct Destination {
    root: Target,
    child: HWND,
}

fn belongs(root: &Target, child: HWND) -> bool {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(child, Some(&mut pid));
        pid == root.pid && (child == hwnd(root) || IsChild(hwnd(root), child).as_bool())
    }
}

fn client_point(child: HWND, screen: POINT) -> Result<POINT> {
    let mut p = screen;
    ensure!(
        unsafe { ScreenToClient(child, &mut p) }.as_bool(),
        "input_unavailable"
    );
    Ok(p)
}

fn coordinates(p: POINT) -> Result<LPARAM> {
    let x = i16::try_from(p.x).map_err(|_| anyhow::anyhow!("input_unavailable"))?;
    let y = i16::try_from(p.y).map_err(|_| anyhow::anyhow!("input_unavailable"))?;
    Ok(LPARAM((x as u16 as isize) | ((y as u16 as isize) << 16)))
}

impl Destination {
    fn at(root: &Target, screen: POINT) -> Result<Self> {
        let mut child = hwnd(root);
        for _ in 0..16 {
            let p = client_point(child, screen)?;
            let next = unsafe {
                ChildWindowFromPointEx(
                    child,
                    p,
                    CWP_SKIPDISABLED | CWP_SKIPINVISIBLE | CWP_SKIPTRANSPARENT,
                )
            };
            if child == next || next.0.is_null() {
                break;
            }
            ensure!(belongs(root, next), "input_unavailable");
            child = next;
        }
        Ok(Self {
            root: root.clone(),
            child,
        })
    }
    fn post(&self, msg: u32, w: usize, l: LPARAM) -> Result<()> {
        validate(&self.root)?;
        ensure!(belongs(&self.root, self.child), "input_unavailable");
        unsafe { PostMessageW(Some(self.child), msg, WPARAM(w), l) }
            .map_err(|_| anyhow::anyhow!("input_unavailable"))
    }
    fn key(&self, key: u16, pressed: bool) -> Result<()> {
        let scan = unsafe { MapVirtualKeyW(key.into(), MAPVK_VK_TO_VSC_EX) };
        let bits = 1
            | ((scan & 255) << 16)
            | (u32::from(scan > 255) << 24)
            | if pressed { 0 } else { 0xc000_0000 };
        self.post(
            if pressed { WM_KEYDOWN } else { WM_KEYUP },
            key.into(),
            LPARAM(bits as isize),
        )
    }
}

#[derive(Default)]
pub(super) struct InputState {
    activated: Option<Target>,
    focused: Option<Destination>,
    keys: HashMap<u16, Destination>,
    buttons: HashMap<u8, (Destination, LPARAM)>,
}

const UP: [u32; 4] = [WM_MOUSEMOVE, WM_LBUTTONUP, WM_MBUTTONUP, WM_RBUTTONUP];
const DOWN: [u32; 4] = [WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_RBUTTONDOWN];
// Low-word MK_LBUTTON, MK_MBUTTON, MK_RBUTTON flags for mouse messages.
const MASK: [usize; 4] = [0, 1, 16, 2];

impl InputState {
    pub(super) fn reset(&mut self) {
        for (key, dest) in self.keys.drain() {
            let _ = dest.key(key, false);
        }
        for (button, (dest, point)) in self.buttons.drain() {
            let _ = dest.post(UP[button as usize], 0, point);
        }
        self.focused = None;
        self.activated = None;
    }

    pub(super) fn yield_if_unfocused(&mut self, control: &mut Desktop) {
        if self
            .activated
            .as_ref()
            .is_some_and(|t| unsafe { GetForegroundWindow() } != hwnd(t) || validate(t).is_err())
        {
            self.activated = None;
            control.release();
        }
    }

    fn keyboard(&self, root: &Target) -> Destination {
        if let Some(dest) = self
            .focused
            .as_ref()
            .filter(|d| d.root.id == root.id && belongs(root, d.child))
        {
            return dest.clone();
        }
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let thread = unsafe { GetWindowThreadProcessId(hwnd(root), None) };
        let child = if thread != 0
            && unsafe { GetGUIThreadInfo(thread, &mut gui) }.is_ok()
            && belongs(root, gui.hwndFocus)
        {
            gui.hwndFocus
        } else {
            hwnd(root)
        };
        Destination {
            root: root.clone(),
            child,
        }
    }

    fn flags(&self) -> usize {
        let mut flags = self
            .buttons
            .keys()
            .fold(0, |mask, &b| mask | MASK[b as usize]);
        if self.keys.keys().any(|k| matches!(k, 0xa0 | 0xa1)) {
            flags |= 4;
        }
        if self.keys.keys().any(|k| matches!(k, 0xa2 | 0xa3)) {
            flags |= 8;
        }
        flags
    }

    pub(super) fn dispatch(
        &mut self,
        control: &mut Desktop,
        scene: &scene::InputScene,
        input: Input,
        activate: bool,
    ) -> Result<()> {
        validate(&scene.anchor)?;
        ensure!(scene.anchor.monitor.is_none(), "input_unsupported");
        self.yield_if_unfocused(control);
        if !activate {
            // Ups go to the original control, even after a drag outside the
            // surface, popup or focus change.
            match input {
                Input::Key {
                    virtual_key,
                    pressed: false,
                } => {
                    if let Some(dest) = self.keys.remove(&virtual_key) {
                        return dest.key(virtual_key, false);
                    }
                    if control.keys.remove(&virtual_key) {
                        key_event(virtual_key, false)?;
                    }
                    return Ok(());
                }
                Input::Pointer {
                    button: b @ 1..=3,
                    pressed: false,
                    ..
                } => {
                    if let Some((dest, point)) = self.buttons.remove(&b) {
                        return dest.post(UP[b as usize], self.flags(), point);
                    }
                    if control.buttons.remove(&b) {
                        mouse_button(b, false)?;
                    }
                    return Ok(());
                }
                _ => {}
            }
        }
        // A stale layout must not deliver background messages to a minimized
        // window. The releases above still go to their original destinations.
        ensure!(
            !unsafe { IsIconic(hwnd(&scene.anchor)).as_bool() },
            "window_unavailable"
        );
        let (target, input) = scene.route(input)?;
        validate(&target)?;
        ensure!(
            unsafe { IsWindowEnabled(hwnd(&target)) }.as_bool(),
            "input_focus_required"
        );
        if activate {
            ensure!(input == Input::Focus, "invalid_request");
            self.reset();
            control.release();
            // One request only. Never retry against the local user's selection.
            unsafe {
                let _ = SetForegroundWindow(hwnd(&target));
            }
            ensure!(
                unsafe { GetForegroundWindow() } == hwnd(&target),
                "input_focus_required"
            );
            self.activated = Some(target);
            return Ok(());
        }
        if self.activated.as_ref().is_some_and(|t| t.id == target.id) {
            control.input_scene = Some(scene.clone());
            return control.input_one(&target, input, false);
        }
        match input {
            Input::Focus => Ok(()),
            Input::Key {
                virtual_key,
                pressed: true,
            } => {
                let dest = self.keyboard(&target);
                dest.key(virtual_key, true)?;
                self.keys.insert(virtual_key, dest);
                Ok(())
            }
            Input::Text(text) => {
                paneferry_protocol::validate_text(&text)?;
                let dest = self.keyboard(&target);
                for unit in text.encode_utf16() {
                    dest.post(WM_CHAR, unit.into(), LPARAM(1))?;
                }
                Ok(())
            }
            Input::Pointer {
                x,
                y,
                button,
                pressed,
            } => {
                ensure!(button <= 7, "invalid_request");
                if button >= 4 && !pressed {
                    return Ok(());
                }
                let rect = bounds(&target)?;
                let screen = POINT {
                    x: rect.left.saturating_add(x),
                    y: rect.top.saturating_add(y),
                };
                let dest = if button == 0 && !self.buttons.is_empty() {
                    self.buttons.values().next().unwrap().0.clone()
                } else {
                    Destination::at(&target, screen)?
                };
                let flags = self.flags();
                if button >= 4 {
                    let delta = if matches!(button, 4 | 7) {
                        120i16
                    } else {
                        -120
                    };
                    return dest.post(
                        if button >= 6 {
                            WM_MOUSEHWHEEL
                        } else {
                            WM_MOUSEWHEEL
                        },
                        flags | ((delta as u16 as usize) << 16),
                        coordinates(screen)?,
                    );
                }
                let point = coordinates(client_point(dest.child, screen)?)?;
                dest.post(DOWN[button as usize], flags | MASK[button as usize], point)?;
                if button != 0 {
                    self.focused = Some(dest.clone());
                    self.buttons.insert(button, (dest, point));
                } else {
                    for (held, position) in self.buttons.values_mut() {
                        if held.child == dest.child {
                            *position = point;
                        }
                    }
                }
                Ok(())
            }
            Input::Close => Destination {
                child: hwnd(&target),
                root: target,
            }
            .post(WM_CLOSE, 0, LPARAM(0)),
            _ => bail!("input_unsupported"),
        }
    }
}
