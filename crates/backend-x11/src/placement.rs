//! Managed X11 clients, including isolated Openbox and Xwayland. Always
//! measure the client in root pixels, independent of the WM's parent frame.
use super::*;
use anyhow::ensure;

pub struct Placement {
    pub pid: u32,
    pub frame: LogicalLayout,
    pub fullscreen: bool,
}

fn moveresize_data(width: u32, height: u32, position: Option<(i32, i32)>) -> [u32; 5] {
    // EWMH source=pager, width + height. StaticGravity makes the supplied
    // position the client origin even when decorations have changed.
    let size = (2 << 12) | (1 << 10) | (1 << 11);
    match position {
        Some((x, y)) => [
            size | (1 << 8) | (1 << 9) | 10,
            x as u32,
            y as u32,
            width,
            height,
        ],
        None => [size, 0, 0, width, height],
    }
}

impl Backend {
    fn raw_placement(&self, id: u32) -> Result<Placement> {
        let pid = self.client_pid(id)?;
        let states = self.prop(id, "_NET_WM_STATE", AtomEnum::ATOM)?;
        let fullscreen = states
            .value32()
            .into_iter()
            .flatten()
            .any(|atom| atom == self.atom("_NET_WM_STATE_FULLSCREEN"));
        let geometry = self.conn.get_geometry(id)?.reply()?;
        let point = self
            .conn
            .translate_coordinates(id, self.root, 0, 0)?
            .reply()?;
        Ok(Placement {
            pid,
            fullscreen,
            frame: LogicalLayout {
                x: point.dst_x.into(),
                y: point.dst_y.into(),
                width: geometry.width.into(),
                height: geometry.height.into(),
            },
        })
    }

    pub fn placement(&self, id: u32) -> Result<Placement> {
        self.known(id)?;
        ensure!(self.windows[&id].role != "popup", "input_unsupported");
        self.raw_placement(id)
    }

    pub fn place(&self, id: u32, pid: u32, frame: LogicalLayout, restore: bool) -> Result<()> {
        let current = self.placement(id)?;
        ensure!(current.pid == pid, "unknown window");
        ensure!(!current.fullscreen, "unsupported_fullscreen");
        ensure!(restore || self.windows[&id].visible, "window is hidden");
        paneferry_protocol::dimensions(frame.width, frame.height)?;
        // Do not call the legacy compositor resize path: it is allowed to
        // unfullscreen or promote the window to a private display.
        self.configure_managed(
            id,
            frame.width,
            frame.height,
            restore.then_some((frame.x, frame.y)),
        )
    }

    /// Startup recovery must not map, focus, discover or capture a window.
    /// The agent has already checked process start time, executable and UID.
    pub fn restore_existing(
        display: u16,
        authority: &Path,
        id: u32,
        pid: u32,
        frame: LogicalLayout,
    ) -> Result<()> {
        let conn = authenticated_connection(display, authority)?;
        let source = Self::from_connection(conn, 0, Some(pid))?;
        if source.conn.get_window_attributes(id)?.reply().is_err() || source.client_pid(id)? != pid
        {
            return Ok(());
        }
        let current = source.raw_placement(id)?;
        ensure!(current.pid == pid, "unknown window");
        ensure!(!current.fullscreen, "unsupported_fullscreen");
        paneferry_protocol::dimensions(frame.width, frame.height)?;
        if current.frame == frame {
            return Ok(());
        }
        source.configure_managed(id, frame.width, frame.height, Some((frame.x, frame.y)))?;
        // SendEvent success only means the X server accepted the message.
        // Keep the crash record if the WM ignores or rejects the restore.
        for _ in 0..12 {
            let observed = source.raw_placement(id)?;
            ensure!(
                observed.pid == pid && !observed.fullscreen,
                "window_resize_failed"
            );
            if observed.frame == frame {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        bail!("window_resize_failed")
    }

    pub(super) fn configure_managed(
        &self,
        id: u32,
        width: u32,
        height: u32,
        position: Option<(i32, i32)>,
    ) -> Result<()> {
        for event in [
            ClientMessageEvent::new(
                32,
                id,
                self.atom("_NET_WM_STATE"),
                [
                    0,
                    self.atom("_NET_WM_STATE_MAXIMIZED_HORZ"),
                    self.atom("_NET_WM_STATE_MAXIMIZED_VERT"),
                    2,
                    0,
                ],
            ),
            ClientMessageEvent::new(
                32,
                id,
                self.atom("_NET_MOVERESIZE_WINDOW"),
                moveresize_data(width, height, position),
            ),
        ] {
            self.conn
                .send_event(
                    false,
                    self.root,
                    EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                    event,
                )?
                .check()?;
        }
        self.conn.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ordinary_resizes_leave_position_alone_and_restore_signed_client_coordinates() {
        assert_eq!(moveresize_data(900, 500, None), [0x2c00, 0, 0, 900, 500]);
        assert_eq!(
            moveresize_data(900, 500, Some((-102, 35))),
            [0x2f0a, (-102_i32) as u32, 35, 900, 500]
        );
    }
}
