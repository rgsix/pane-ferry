//! Enumerate the desktop and temporarily configure a verified virtual output.
use super::*;
use crate::extension::{select, Backend, Display, Mode, Output};
use windows::{core::PCWSTR, Win32::Graphics::Gdi::*};

const UNAVAILABLE: &str = "display_extension_unavailable";

fn text(name: &[u16]) -> String {
    String::from_utf16_lossy(&name[..name.iter().position(|&c| c == 0).unwrap_or(name.len())])
}

fn devices(parent: PCWSTR) -> impl Iterator<Item = DISPLAY_DEVICEW> {
    (0..128).map_while(move |i| {
        let mut d = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        unsafe { EnumDisplayDevicesW(parent, i, &mut d, 0) }
            .as_bool()
            .then_some(d)
    })
}

fn dpi(handle: HMONITOR) -> u32 {
    let (mut x, mut y) = (0, 0);
    if unsafe { GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut x, &mut y) }.is_ok() && x > 0 {
        x
    } else {
        96
    }
}

pub(super) fn outputs() -> Result<Vec<Output>> {
    desktop_ready().map_err(|_| anyhow::anyhow!("desktop_locked"))?;
    enumerate()
}

fn enumerate() -> Result<Vec<Output>> {
    let monitors = monitor::enumerate()?;
    let adapters: Vec<_> = devices(PCWSTR::null()).collect();
    let mut outputs = vec![];
    for (m, target) in monitors {
        let handle = HMONITOR(target.handle as *mut _);
        let info = monitor::info(handle)?;
        let Some(adapter) = adapters
            .iter()
            .find(|a| text(&a.DeviceName) == text(&info.szDevice))
        else {
            continue;
        };
        let flags = adapter.StateFlags;
        if !flags.contains(DISPLAY_DEVICE_ATTACHED_TO_DESKTOP)
            || flags.contains(DISPLAY_DEVICE_MIRRORING_DRIVER)
            || flags.contains(DISPLAY_DEVICE_PRIMARY_DEVICE) != m.primary
            || monitor::id(&info) != m.id
        {
            continue;
        }
        // Only the adapter identifies the driver. A monitor name or a substring
        // in a PnP/registry path must not authorize a physical output.
        let backend = Backend::detect(&text(&adapter.DeviceString));
        let mut description = format!(
            "{} {} {}",
            text(&adapter.DeviceString),
            text(&adapter.DeviceID),
            text(&adapter.DeviceKey)
        );
        let mut active = 0;
        for device in devices(PCWSTR(info.szDevice.as_ptr()))
            .filter(|d| d.StateFlags.contains(DISPLAY_DEVICE_ACTIVE))
        {
            active += 1;
            description.push_str(&format!(
                " {} {} {}",
                text(&device.DeviceString),
                text(&device.DeviceID),
                text(&device.DeviceKey)
            ));
        }
        // A cloned GDI source can list multiple active physical targets.
        if active > 1 {
            continue;
        }
        outputs.push(Output {
            target,
            identity: format!("{:x}", Sha256::digest(description.as_bytes())),
            backend,
            primary: m.primary,
            bounds: info.monitorInfo.rcMonitor.into(),
            work: info.monitorInfo.rcWork.into(),
            dpi: dpi(handle),
        });
    }
    Ok(outputs)
}

// Cheap check on every input and frame. Maintenance additionally re-enumerates
// adapter fingerprints to catch hotplug and cloning without a bounds change.
pub(super) fn check(output: &Output) -> Result<()> {
    desktop_ready().map_err(|_| anyhow::anyhow!("desktop_locked"))?;
    let handle = HMONITOR(output.target.handle as *mut _);
    let info = monitor::info(handle)?;
    ensure!(
        output.backend == Backend::Virtual
            && !output.primary
            && info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY == 0
            && monitor::id(&info) == output.target.id
            && crate::Rect::from(info.monitorInfo.rcMonitor) == output.bounds,
        UNAVAILABLE
    );
    Ok(())
}

fn mode(name: PCWSTR, index: ENUM_DISPLAY_SETTINGS_MODE) -> Option<DEVMODEW> {
    let mut settings = DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    unsafe { EnumDisplaySettingsW(name, index, &mut settings) }
        .as_bool()
        .then_some(settings)
}

fn change(name: PCWSTR, settings: &DEVMODEW) -> bool {
    unsafe {
        ChangeDisplaySettingsExW(name, Some(settings), None, CDS_TEST, None)
            == DISP_CHANGE_SUCCESSFUL
            && ChangeDisplaySettingsExW(name, Some(settings), None, CDS_TYPE(0), None)
                == DISP_CHANGE_SUCCESSFUL
    }
}

fn resolve(original: &Output) -> Result<Output> {
    select(&outputs()?, |d| d.same_device(original))
        .cloned()
        .context(UNAVAILABLE)
}

fn restore(original: Output, settings: DEVMODEW) {
    // Never apply saved settings to a different device or the new primary.
    // Locking the desktop revokes capture and input, but must not prevent
    // rolling back the borrowed output on the publisher's original desktop.
    let Ok(displays) = enumerate() else { return };
    let Some(current) = select(&displays, |d| d.same_device(&original)) else {
        return;
    };
    let Ok(info) = monitor::info(HMONITOR(current.target.handle as *mut _)) else {
        return;
    };
    if info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY == 0
        && monitor::id(&info) == original.target.id
        && !change(PCWSTR(info.szDevice.as_ptr()), &settings)
    {
        eprintln!("PaneFerry Windows: failed to restore display mode");
    }
}

pub(super) fn activate(output: &Output, requested: Mode) -> Result<Display> {
    let original = resolve(output)?;
    check(&original)?;
    let info = monitor::info(HMONITOR(original.target.handle as *mut _))?;
    let name = PCWSTR(info.szDevice.as_ptr());
    let mut saved = mode(name, ENUM_CURRENT_SETTINGS).context(UNAVAILABLE)?;
    let dimensions = |m: &DEVMODEW| (m.dmPelsWidth, m.dmPelsHeight);
    let current = dimensions(&saved);
    let modes = (0..4096)
        .map_while(|i| mode(name, ENUM_DISPLAY_SETTINGS_MODE(i)))
        .filter(|m| m.dmBitsPerPel == saved.dmBitsPerPel)
        .map(|m| dimensions(&m));
    let size = requested
        .closest(std::iter::once(current).chain(modes))
        .context(UNAVAILABLE)?;
    let mut display = Display::new(original.clone(), None);
    let mut expected = current;
    if size != current {
        // Only change the enumerated resolution. Leave orientation, position,
        // color depth and global scaling alone.
        saved.dmFields &=
            DM_PELSWIDTH | DM_PELSHEIGHT | DM_BITSPERPEL | DM_DISPLAYFREQUENCY | DM_DISPLAYFLAGS;
        let mut next = saved;
        next.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT;
        (next.dmPelsWidth, next.dmPelsHeight) = size;
        check(&original)?;
        if change(name, &next) {
            expected = size;
            display = Display::new(
                original.clone(),
                Some(Box::new(move || restore(original, saved))),
            );
        }
    }
    // HMONITOR can change during a mode switch. Resolve by device identity.
    for _ in 0..20 {
        if let Ok(live) = resolve(&display.output) {
            let size = (live.bounds.width, live.bounds.height);
            if size == expected
                && Mode::supported(size.0, size.1)
                && mode(name, ENUM_CURRENT_SETTINGS).as_ref().map(dimensions) == Some(size)
            {
                display.output = live;
                return Ok(display);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    bail!(UNAVAILABLE)
}

pub(super) fn pointer(output: &Output, input: Input) -> Result<()> {
    let Input::Pointer {
        x,
        y,
        button,
        pressed,
    } = input
    else {
        bail!("input_unsupported")
    };
    ensure!(button <= 7, "invalid_request");
    if (1..=3).contains(&button) && !pressed {
        // Only the lease owner's tracked presses reach here. A hot unplug
        // must not leave the user's button held or move the physical pointer.
        desktop_ready()?;
        return mouse_button(button, false);
    }
    check(output)?;
    if button >= 4 && !pressed {
        return Ok(());
    }
    let b = output.bounds;
    let px = b.x.saturating_add(x.clamp(0, b.width as i32 - 1));
    let py = b.y.saturating_add(y.clamp(0, b.height as i32 - 1));
    unsafe {
        SetCursorPos(px, py)?;
    }
    if button != 0 {
        check(output)?;
        let mut cursor = POINT::default();
        unsafe {
            GetCursorPos(&mut cursor)?;
        }
        ensure!(cursor.x == px && cursor.y == py, "input_unavailable");
        mouse_button(button, pressed)?;
    }
    Ok(())
}
