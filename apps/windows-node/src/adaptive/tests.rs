use super::*;
use paneferry_backend_windows::{Geometry, Input, VideoFrame};

const ORIGINAL: Rect = Rect {
    x: -1320,
    y: 120,
    width: 1100,
    height: 740,
};
struct Desktop {
    target: Target,
    frame: Rect,
    fullscreen: bool,
    delayed: bool,
    writes: usize,
    rounding: u32,
}
impl Default for Desktop {
    fn default() -> Self {
        Self {
            target: Target {
                monitor: None,
                id: "window".into(),
                handle: 12,
                pid: 42,
                started: 100,
                generation: 8,
                application_key: "exe-x".into(),
                name: String::new(),
                auto_connectable: false,
                icon_png: None,
            },
            frame: ORIGINAL,
            fullscreen: false,
            delayed: false,
            writes: 0,
            rounding: 0,
        }
    }
}
impl WindowSystem for Desktop {
    fn windows(&mut self) -> Result<Vec<Target>> {
        Ok(vec![self.target.clone()])
    }
    fn placement(&mut self, t: &Target) -> Result<Placement> {
        ensure!(
            Original::new(&self.target, self.frame).matches(t),
            "session_exited"
        );
        Ok(Placement {
            outer: self.frame,
            work: Rect {
                x: -1440,
                y: 40,
                width: 1440,
                height: 860,
            },
            monitor: Rect {
                x: -1440,
                y: 0,
                width: 1440,
                height: 900,
            },
            scale: 1.5,
            border: (16, 8),
            fullscreen: self.fullscreen,
            minimized: false,
            restore_maximized: false,
        })
    }
    fn place(&mut self, t: &Target, rect: Rect) -> Result<()> {
        self.placement(t)?;
        self.writes += 1;
        if !self.delayed {
            self.frame = Rect {
                width: rect.width.max(550) + self.rounding,
                ..rect
            };
        }
        Ok(())
    }
    fn geometry(&mut self, _: &Target) -> Result<Geometry> {
        unreachable!()
    }
    fn attach(&mut self, _: &Target, _: u32) -> Result<()> {
        unreachable!()
    }
    fn keyframe(&mut self, _: &Target) -> Result<()> {
        unreachable!()
    }
    fn frame(&mut self, _: &Target) -> Result<Option<VideoFrame>> {
        unreachable!()
    }
    fn input(&mut self, _: &Target, _: Input) -> Result<()> {
        unreachable!()
    }
    fn detach(&mut self) {}
}

#[test]
fn physical_pixels_dpi_minimum_work_area_and_local_priority() -> Result<()> {
    let mut d = Desktop::default();
    let t = d.target.clone();
    let mut w = Windows::default();
    assert_eq!(
        d.placement(&t)?.fit(20, 20),
        Rect {
            width: 496,
            height: 368,
            ..ORIGINAL
        }
    );
    assert_eq!(w.configure(&mut d, &t, 800, 1200, false)?, Status::Active);
    assert_eq!(
        d.frame,
        Rect {
            x: -1320,
            y: 40,
            width: 816,
            height: 860
        }
    );
    w.configure(&mut d, &t, 400, 500, false)?;
    assert_eq!(d.frame.width, 550);
    assert_eq!(w.maintain(&mut d, &t), None);
    d.frame.x += 13;
    assert_eq!(w.maintain(&mut d, &t), Some(Status::PausedLocal));
    assert_eq!(w.maintain(&mut d, &t), None);
    assert_eq!(
        w.configure(&mut d, &t, 600, 700, false)?,
        Status::PausedLocal
    );
    assert_eq!(d.writes, 2);
    assert_eq!(w.configure(&mut d, &t, 600, 700, true)?, Status::Active);
    d.frame.width += 14;
    assert_eq!(
        w.configure(&mut d, &t, 600, 700, false)?,
        Status::PausedLocal
    );
    d.rounding = 4;
    assert_eq!(w.restore(&mut d, &t)?, Some(Status::Restored));
    assert!(d.frame.near(ORIGINAL, 4));
    assert_eq!(w.restore(&mut d, &t)?, None);
    Ok(())
}

#[test]
fn delayed_minimum_is_calibrated_once_and_force_never_exits_fullscreen() -> Result<()> {
    let mut d = Desktop {
        delayed: true,
        fullscreen: true,
        ..Default::default()
    };
    let t = d.target.clone();
    let mut w = Windows::default();
    assert_eq!(
        w.configure(&mut d, &t, 400, 700, true)?,
        Status::UnsupportedFullscreen
    );
    assert_eq!(d.writes, 0);
    d.fullscreen = false;
    w.configure(&mut d, &t, 400, 700, false)?;
    d.frame.width = 640;
    assert_eq!(w.maintain(&mut d, &t), None);
    d.frame.width += 40;
    assert_eq!(w.maintain(&mut d, &t), Some(Status::PausedLocal));
    d.fullscreen = true;
    assert_eq!(w.maintain(&mut d, &t), Some(Status::UnsupportedFullscreen));
    assert_eq!(w.restore(&mut d, &t)?, Some(Status::UnsupportedFullscreen));
    assert_eq!(d.writes, 1);
    Ok(())
}

#[test]
fn grace_is_cancelled_by_resume_and_restart_rechecks_identity() -> Result<()> {
    let dir = tempfile::tempdir()?;
    storage::private_directory(dir.path())?;
    let mut d = Desktop::default();
    let t = d.target.clone();
    let mut w = Windows::open(dir.path())?;
    let now = Instant::now();
    w.configure(&mut d, &t, 700, 600, false)?;
    w.disconnect(&t, now, false);
    w.recover(&mut d, now + Duration::from_secs(19), false);
    assert_ne!(d.frame, ORIGINAL);
    w.resume(&t);
    w.recover(&mut d, now + GRACE, false);
    assert_ne!(d.frame, ORIGINAL);
    w.disconnect(&t, now, false);
    w.recover(&mut d, now + GRACE, false);
    assert_eq!(d.frame, ORIGINAL);
    assert!(Windows::open(dir.path())?.entries.is_empty());
    w.configure(&mut d, &t, 700, 600, false)?;
    w.configure(&mut d, &t, 500, 450, false)?;
    d.fullscreen = true;
    Windows::open(dir.path())?.recover(&mut d, now, true);
    assert_eq!(Windows::open(dir.path())?.entries.len(), 1);
    d.fullscreen = false;
    Windows::open(dir.path())?.recover(&mut d, now, true);
    assert_eq!(d.frame, ORIGINAL);
    for field in ["started", "generation", "handle", "pid"] {
        d.target = t.clone();
        let mut w = Windows::open(dir.path())?;
        w.configure(&mut d, &t, 700, 600, false)?;
        match field {
            "started" => d.target.started += 1,
            "generation" => d.target.generation += 1,
            "handle" => d.target.handle += 1,
            _ => d.target.pid += 1,
        }
        let before = d.writes;
        Windows::open(dir.path())?.recover(&mut d, now, true);
        assert_eq!(d.writes, before);
        assert!(Windows::open(dir.path())?.entries.is_empty());
    }
    Ok(())
}

#[test]
fn failed_journal_prevents_move_and_failed_readback_keeps_original() -> Result<()> {
    let dir = tempfile::tempdir()?;
    storage::private_directory(dir.path())?;
    let mut d = Desktop::default();
    let t = d.target.clone();
    let mut w = Windows::open(&dir.path().join("missing"))?;
    assert!(w.configure(&mut d, &t, 700, 600, false).is_err());
    assert_eq!(d.writes, 0);
    w = Windows::open(dir.path())?;
    w.configure(&mut d, &t, 700, 600, false)?;
    d.rounding = 60;
    assert!(w.restore(&mut d, &t).is_err());
    assert_eq!(Windows::open(dir.path())?.entries.len(), 1);
    Ok(())
}
