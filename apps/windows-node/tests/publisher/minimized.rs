use super::*;
use paneferry_platform::storage;
use paneferry_windows::State;

#[test]
fn legacy_geometry_defaults_to_not_minimized_or_focused() -> Result<()> {
    let geometry: Geometry = serde_json::from_value(json!({
        "title":"old", "width":800, "height":600, "visible":false
    }))?;
    assert!(!geometry.minimized);
    assert!(!geometry.focused);
    Ok(())
}

#[tokio::test]
async fn list_is_read_only_and_desktop_attach_and_resume_restore_before_capture() -> Result<()> {
    let root = tempfile::tempdir()?;
    storage::private_directory(root.path())?;
    let path = root.path().join("window.sock");
    let listener = ipc::bind(&path)?;
    for direct in [true, false] {
        let host = Arc::new(Mutex::new(Observed {
            minimized: true,
            hide_utility: true,
            ..Default::default()
        }));
        let system = Box::new(Fixture {
            observed: host.clone(),
            attached: false,
            next: 0,
            frames: video_frames(),
        });
        let (viewer, publisher) = tokio::join!(LocalStream::connect(&path), listener.accept());
        let state = State::new("fixture".into(), true);
        let publish = paneferry_windows::client(publisher?.0, state, false, system);
        let receive = async {
            let (mut rd, mut wr) = handshake(viewer.unwrap()).await;
            send(&mut wr, json!({"type":"window.list"})).await;
            let list = read_value(&mut rd).await;
            assert_eq!(list["windows"].as_array().unwrap().len(), 1);
            let entry = &list["windows"][0];
            assert_eq!(entry["id"], "win-fixture");
            assert_eq!(entry["minimized"], true);
            assert_eq!(entry["focused"], false);
            assert_eq!(entry["width"], 1000);
            assert_eq!(entry["height"], 760);
            assert!(host.lock().unwrap().minimized);
            send(&mut wr, json!({"type":"window.attach","id":"win-utility","request_id":"hidden","attach":false})).await;
            assert_eq!(read_value(&mut rd).await["code"], "window_unavailable");
            send(&mut wr, json!({"type":"video.enable","codec":"h264"})).await;
            read(&mut rd, "video.ready").await;
            let request = if direct {
                json!({"type":"window.attach","id":entry["id"],"request_id":"desktop","isolated":false})
            } else {
                json!({"type":"app.launch","app_id":"exe-fixture","request_id":"reuse","backend":"native","attach":false})
            };
            send(&mut wr, request).await;
            let started = read_value(&mut rd).await;
            assert_eq!(started["launch_mode"], "desktop");
            if direct {
                assert_eq!(read(&mut rd, "window.created").await["visible"], true);
            } else {
                send(&mut wr, json!({"type":"session.list"})).await;
                assert_eq!(read_value(&mut rd).await["sessions"][0]["window_count"], 0);
                assert!(host.lock().unwrap().minimized);
                send(
                    &mut wr,
                    json!({"type":"session.resume","session_id":started["session_id"]}),
                )
                .await;
                assert_eq!(
                    read(&mut rd, "session.snapshot").await["windows"][0]["visible"],
                    true
                );
            }
            assert_eq!(read_value(&mut rd).await["type"], "frame");
            assert_eq!(host.lock().unwrap().desktop_restores, 1);
            send(&mut wr, json!({"type":"session.detach"})).await;
            (rd, wr)
        };
        let (result, _pipe) = timeout_pair(publish, receive).await;
        result?;
    }
    Ok(())
}

fn fixture(host: &Arc<Mutex<Observed>>) -> Fixture {
    Fixture {
        observed: host.clone(),
        attached: false,
        next: 0,
        frames: vec![],
    }
}

fn journal(dir: &std::path::Path) -> Result<Value> {
    let path = dir.join("mobile_window_restore.json");
    storage::check_private_file(&path)?;
    Ok(serde_json::from_reader(
        storage::options().read(true).open(path)?,
    )?)
}

#[tokio::test]
async fn isolation_restores_directly_to_vdd_and_minimizes_before_unplug() -> Result<()> {
    for direct in [true, false] {
        let root = tempfile::tempdir()?;
        let host = Arc::new(Mutex::new(Observed {
            dynamic_vdd: true,
            minimized: true,
            restore_maximized: direct,
            dpi_resize_once: true,
            ..Default::default()
        }));
        let mut system = fixture(&host);
        let home = system.placement(&target())?.outer;
        let state = State::open("fixture".into(), true, root.path(), &mut system)?;
        let path = root.path().join("isolation.sock");
        let listener = ipc::bind(&path)?;
        let (viewer, publisher) = tokio::join!(LocalStream::connect(&path), listener.accept());
        system.frames = video_frames().into_iter().take(1).collect();
        let publish = paneferry_windows::client(publisher?.0, state, true, Box::new(system));
        let receive = async {
            let (mut rd, mut wr) = handshake(viewer.unwrap()).await;
            send(&mut wr, json!({"type":"isolation.set","enabled":true})).await;
            assert_eq!(read_value(&mut rd).await["isolation_enabled"], true);
            send(&mut wr, json!({"type":"window.list"})).await;
            assert_eq!(read_value(&mut rd).await["windows"][0]["minimized"], true);
            send(&mut wr, json!({"type":"video.enable","codec":"h264"})).await;
            read(&mut rd, "video.ready").await;
            let request = if direct {
                json!({"type":"window.attach","id":"win-fixture","request_id":"direct","isolated":true})
            } else {
                json!({"type":"app.launch","app_id":"exe-fixture","request_id":"app","backend":"native","launch_mode":"isolated","attach":false})
            };
            send(&mut wr, request).await;
            let started = read_value(&mut rd).await;
            assert_eq!(started["launch_mode"], "isolated");
            let saved = journal(root.path()).unwrap();
            assert_eq!(saved[0]["was_minimized"], true);
            assert_eq!(saved[0]["restore_maximized"], direct);
            assert_eq!(saved[0]["original_rect"], json!(home));
            assert_eq!(saved[0]["home"]["device"], "monitor-fixture");
            {
                let mut host = host.lock().unwrap();
                assert!(!host.minimized);
                let rect = host.rect.unwrap();
                assert_eq!((rect.x, rect.width), (-640, 640));
                assert_eq!(
                    host.moves,
                    [(
                        "dynamic-isolation".into(),
                        rect,
                        MoveMode::RestoreNoActivate
                    )]
                );
                if !direct {
                    host.minimized = true; // Minimized again before session.resume.
                }
            }
            if direct {
                read(&mut rd, "window.created").await;
            } else {
                send(
                    &mut wr,
                    json!({"type":"session.resume","session_id":started["session_id"]}),
                )
                .await;
                read(&mut rd, "session.snapshot").await;
            }
            assert_eq!(read_value(&mut rd).await["type"], "frame");
            if direct {
                send(&mut wr, json!({"type":"session.detach"})).await;
            } else {
                send(&mut wr, json!({"type":"isolation.reclaim"})).await;
                assert_eq!(read(&mut rd, "node.info").await["isolated_window_count"], 0);
                read(&mut rd, "session.exited").await;
            }
            (rd, wr)
        };
        let (result, _pipe) = timeout_pair(publish, receive).await;
        result?;
        let host = host.lock().unwrap();
        assert_eq!(host.desktop_restores, 0);
        assert!(host.input.is_empty() && host.isolated.is_empty());
        assert_eq!(host.moves.len(), if direct { 2 } else { 3 });
        assert_eq!(
            host.moves.last().unwrap(),
            &(
                "monitor-fixture".into(),
                home,
                MoveMode::MinimizeNoActivate {
                    restore_maximized: direct
                }
            )
        );
        assert_eq!(host.placement_at_unplug, Some((home, true)));
        assert_eq!(host.restore_maximized, direct);
        assert_eq!(journal(root.path())?, json!([]));
    }
    Ok(())
}

// Pre-create a lease through the real request path, then model local actions
// without a capture client. A separate WindowSystem runs maintenance/recovery.
async fn precreate(
    dir: &std::path::Path,
    host: &Arc<Mutex<Observed>>,
) -> Result<Arc<Mutex<State>>> {
    let mut system = fixture(host);
    let state = State::open("fixture".into(), true, dir, &mut system)?;
    let path = dir.join("precreate.sock");
    let listener = ipc::bind(&path)?;
    let (viewer, publisher) = tokio::join!(LocalStream::connect(&path), listener.accept());
    let publish = paneferry_windows::client(publisher?.0, state.clone(), true, Box::new(system));
    let receive = async {
        let (mut rd, mut wr) = handshake(viewer.unwrap()).await;
        send(&mut wr, json!({"type":"isolation.set","enabled":true})).await;
        assert_eq!(read_value(&mut rd).await["isolation_enabled"], true);
        send(&mut wr, json!({"type":"app.launch","app_id":"exe-fixture","request_id":"precreate","backend":"native","launch_mode":"isolated","attach":false})).await;
        assert_eq!(read_value(&mut rd).await["launch_mode"], "isolated");
        send(&mut wr, json!({"type":"session.detach"})).await;
        (rd, wr)
    };
    let (result, _pipe) = timeout_pair(publish, receive).await;
    result?;
    Ok(state)
}

#[tokio::test]
async fn minimize_during_isolation_retries_failed_readback_before_unplug() -> Result<()> {
    let root = tempfile::tempdir()?;
    let host = Arc::new(Mutex::new(Observed {
        dynamic_vdd: true,
        ..Default::default()
    }));
    let mut system = fixture(&host);
    let home = system.placement(&target())?.outer;
    let state = precreate(root.path(), &host).await?;
    {
        let mut host = host.lock().unwrap();
        assert!(host.rect.unwrap().x < 0);
        host.minimized = true;
        host.restore_maximized = true;
        host.skip_home_move_once = true;
        host.desktop_locked = true;
    }
    // An inaccessible desktop retires the lease but must retain its journal and display.
    State::recover(&state, &mut system, false);
    assert!(host.lock().unwrap().unplugged.is_empty());
    assert_eq!(journal(root.path())?[0]["was_minimized"], false);
    host.lock().unwrap().desktop_locked = false;
    State::recover(&state, &mut system, true);
    assert!(host.lock().unwrap().unplugged.is_empty());
    assert_eq!(journal(root.path())?.as_array().unwrap().len(), 1);
    State::recover(&state, &mut system, true);
    let host = host.lock().unwrap();
    assert_eq!(host.placement_at_unplug, Some((home, true)));
    assert!(host.minimized && host.restore_maximized);
    assert_eq!(journal(root.path())?, json!([]));
    Ok(())
}

#[tokio::test]
async fn local_drag_wins_over_original_minimized_state() -> Result<()> {
    let root = tempfile::tempdir()?;
    let host = Arc::new(Mutex::new(Observed {
        dynamic_vdd: true,
        minimized: true,
        ..Default::default()
    }));
    let state = precreate(root.path(), &host).await?;
    let local = Rect {
        x: 240,
        y: 120,
        width: 720,
        height: 530,
    };
    host.lock().unwrap().rect = Some(local);
    State::recover(&state, &mut fixture(&host), false);
    let host = host.lock().unwrap();
    assert_eq!(host.placement_at_unplug, Some((local, false)));
    assert_eq!(host.moves.len(), 1);
    assert_eq!(journal(root.path())?, json!([]));
    Ok(())
}

#[tokio::test]
async fn restart_recovers_minimized_placements_and_legacy_records() -> Result<()> {
    for legacy in [false, true] {
        let root = tempfile::tempdir()?;
        let host = Arc::new(Mutex::new(Observed {
            spare: true,
            minimized: !legacy,
            restore_maximized: !legacy,
            ..Default::default()
        }));
        let mut system = fixture(&host);
        let home = system.placement(&target())?.outer;
        let state = precreate(root.path(), &host).await?;
        drop(state);
        if legacy {
            let mut saved = journal(root.path())?;
            let entry = saved[0].as_object_mut().unwrap();
            entry.remove("was_minimized");
            entry.remove("restore_maximized");
            let file = storage::options()
                .write(true)
                .truncate(true)
                .open(root.path().join("mobile_window_restore.json"))?;
            serde_json::to_writer(file, &saved)?;
            host.lock().unwrap().minimized = true;
        }
        let _restarted = State::open("fixture".into(), false, root.path(), &mut system)?;
        let live = system.placement(&target())?;
        assert_eq!(live.outer, home);
        assert!(live.minimized);
        assert_eq!(live.restore_maximized, !legacy);
        assert_eq!(journal(root.path())?, json!([]));
    }
    Ok(())
}

#[tokio::test]
async fn pending_adaptive_restore_does_not_block_minimized_isolation() -> Result<()> {
    let root = tempfile::tempdir()?;
    storage::private_directory(root.path())?;
    let host = Arc::new(Mutex::new(Observed {
        dynamic_vdd: true,
        minimized: true,
        restore_maximized: true,
        ..Default::default()
    }));
    let mut system = fixture(&host);
    let t = target();
    let home = system.placement(&t)?.outer;
    // The publisher stopped after a mobile resize on the physical desktop.
    host.lock().unwrap().rect = Some(Rect {
        width: 500,
        height: 640,
        ..home
    });
    let saved = json!([{
        "id":t.id, "hwnd":t.handle, "pid":t.pid, "started":t.started,
        "generation":t.generation, "application_key":t.application_key,
        "original_rect":home
    }]);
    let file = storage::options()
        .write(true)
        .create_new(true)
        .open(root.path().join("mobile_window_restore.json"))?;
    serde_json::to_writer(file, &saved)?;

    let state = precreate(root.path(), &host).await?;
    assert_eq!(journal(root.path())?[0]["original_rect"], json!(home));
    State::recover(&state, &mut system, true);
    let host = host.lock().unwrap();
    assert_eq!(host.desktop_restores, 0);
    assert_eq!(host.placement_at_unplug, Some((home, true)));
    assert!(host.restore_maximized);
    assert_eq!(journal(root.path())?, json!([]));
    Ok(())
}
