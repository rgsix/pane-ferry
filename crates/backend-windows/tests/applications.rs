#![cfg(windows)]
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use paneferry_backend_windows::{CaptureRuntime, Desktop, WindowSystem};

#[test]
#[ignore = "reads the current user's installed application catalog"]
fn installed_catalog_is_bounded_and_has_stable_unique_ids() -> Result<()> {
    let _runtime = CaptureRuntime::new()?;
    let mut desktop = Desktop::new()?;
    let apps = desktop.applications()?;
    ensure!(
        !apps.is_empty() && apps.len() <= 512,
        "unexpected catalog size"
    );
    let ids: std::collections::HashSet<_> = apps.iter().map(|a| &a.id).collect();
    ensure!(ids.len() == apps.len(), "duplicate application IDs");
    for app in &apps {
        ensure!(
            paneferry_protocol::identifier(&app.id),
            "invalid application ID"
        );
        ensure!(!app.name.is_empty(), "empty application name");
    }
    let again = desktop.applications()?;
    let count = apps.len();
    ensure!(count == again.len(), "catalog size changed");
    let mut icons = 0;
    for (mut first, mut second) in apps.into_iter().zip(again) {
        // A slow Shell provider can finish after the first listing's deadline.
        let initial = first.icon_png.take();
        let current = second.icon_png.take();
        ensure!(first == second, "catalog identity changed");
        if initial.is_some() {
            ensure!(initial == current, "cached icon changed");
        }
        if let Some(value) = current {
            let bytes = STANDARD.decode(value)?;
            ensure!(bytes.len() <= 12 * 1024, "icon exceeds RWP budget");
            let mut decoder = png::Decoder::new(&bytes[..]);
            decoder.ignore_checksums(false);
            let mut reader = decoder.read_info()?;
            let (w, h) = reader.info().size();
            ensure!(w <= 64 && h <= 64, "oversized catalog icon");
            reader.next_frame(&mut vec![0; reader.output_buffer_size()])?;
            reader.finish()?;
            icons += 1;
        }
    }
    ensure!(icons > 0, "no Windows application icons extracted");
    eprintln!("Verified {count} local application entries with {icons} icons");
    Ok(())
}

#[test]
#[ignore = "opt in with PANEFERRY_TEST_CALCULATOR=1; launches Calculator if not running and leaves it open"]
fn launch_calculator_then_reuse_its_validated_window() -> Result<()> {
    ensure!(
        std::env::var("PANEFERRY_TEST_CALCULATOR").as_deref() == Ok("1"),
        "explicit fixture opt-in required"
    );
    let _runtime = CaptureRuntime::new()?;
    let mut desktop = Desktop::new()?;
    let app = desktop
        .applications()?
        .into_iter()
        .find(|a| a.name == "计算器" || a.name == "Calculator")
        .context("Windows Calculator is not installed")?;
    let first = desktop.launch_application(&app.id, true)?;
    ensure!(
        first.application_key == app.id,
        "launched window belongs to another application"
    );
    let second = desktop.launch_application(&app.id, false)?;
    ensure!(first.id == second.id, "retry did not reuse the same window");
    desktop.geometry(&first)?;
    let mut changed = first.clone();
    changed.application_key = "appx-another-application".into();
    ensure!(
        desktop.geometry(&changed).is_err(),
        "accepted a different hosted application"
    );
    desktop.attach(&first, 30)?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut captured = false;
    while std::time::Instant::now() < deadline {
        if let Some(frame) = desktop.frame(&first)? {
            ensure!(
                frame.key_frame && !frame.data.is_empty(),
                "missing initial H.264 keyframe"
            );
            captured = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    desktop.detach();
    ensure!(captured, "Calculator produced no video frame");
    Ok(())
}
