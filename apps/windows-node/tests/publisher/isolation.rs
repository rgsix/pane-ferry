use super::*;
use paneferry_platform::storage;
use paneferry_windows::State;

fn desktop() -> &'static Arc<Mutex<Observed>> {
    static DESKTOP: OnceLock<Arc<Mutex<Observed>>> = OnceLock::new();
    DESKTOP.get_or_init(Default::default)
}

fn factory() -> Result<Box<dyn WindowSystem>> {
    Ok(Box::new(Fixture {
        observed: desktop().clone(),
        attached: false,
        next: 0,
        frames: vec![],
    }))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn isolated_handoff_adaptive_reclaim_local_drag_and_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    storage::private_directory(root.path())?;
    let publisher = root.path().join("p.sock");
    let management = root.path().join("m.sock");
    let mut system = factory()?;
    let home = system.placement(&target())?.outer;
    let state = State::open("test".into(), true, root.path(), system.as_mut())?;
    let mut tasks = vec![];
    for (path, local) in [(&publisher, false), (&management, true)] {
        tasks.push(tokio::spawn(paneferry_windows::serve(
            ipc::bind(path)?,
            state.clone(),
            local,
            factory,
            Arc::new(Semaphore::new(16)),
        )));
    }
    let (mut admin, mut command) = handshake(connect(&management).await).await;
    let (mut rd, mut wr) = handshake(connect(&publisher).await).await;
    let enable = json!({"type":"isolation.set","enabled":true});
    let reclaim = json!({"type":"isolation.reclaim"});
    for body in [enable.clone(), reclaim.clone()] {
        send(&mut wr, body).await;
        assert_eq!(read_value(&mut rd).await["code"], "invalid_request");
    }
    let attach = json!({"type":"window.attach","id":"win-fixture","request_id":"w","isolated":true,"attach":false});
    send(&mut wr, attach.clone()).await;
    assert_eq!(read_value(&mut rd).await["code"], "launch_mode_unavailable");
    send(&mut command, enable.clone()).await;
    assert_eq!(
        read_value(&mut admin).await["code"],
        "display_extension_unavailable"
    );
    desktop().lock().unwrap().spare = true;
    send(&mut command, enable).await;
    let info = read_value(&mut admin).await;
    assert_eq!(info["isolation_enabled"], true);
    assert_eq!(info["concurrent_isolation_supported"], true);
    let endpoint = paneferry_transport::Target {
        socket: publisher.clone(),
    };
    let catalog = paneferry_transport::catalog(&endpoint).await.unwrap();
    assert_eq!(catalog.apps[0].launch_modes.len(), 2);
    for id in ["exe-fixture", "win-fixture"] {
        let mut unlisted = attach.clone();
        unlisted["id"] = json!(id);
        send(&mut wr, unlisted).await;
        assert_eq!(read_value(&mut rd).await["code"], "window_unavailable");
    }
    assert!(desktop().lock().unwrap().launches.is_empty());
    desktop().lock().unwrap().dpi_resize_once = true;
    let started = paneferry_transport::attach_isolated_window(&endpoint, "win-fixture", "w")
        .await
        .unwrap();
    let id = started.session_id;
    let isolated = system.placement(&target())?.outer;
    assert!(isolated.x < 0 && isolated.width == 640);
    send(&mut command, json!({"type":"display.extension.status"})).await;
    assert!(read_value(&mut admin).await["display_extension_hint"]
        .as_str()
        .unwrap()
        .contains("正在使用"));
    let journal = root.path().join("mobile_window_restore.json");
    storage::check_private_file(&journal)?;
    let saved: Value = serde_json::from_reader(storage::options().read(true).open(&journal)?)?;
    assert_eq!(saved[0]["original_rect"], json!(home));
    assert_eq!(saved[0]["home"]["device"], "monitor-fixture");
    send(&mut wr,json!({"type":"app.launch","app_id":"win-fixture","backend":"native","request_id":"w","attach":false})).await;
    assert_eq!(read_value(&mut rd).await["code"], "request_id_conflict");
    send(&mut wr, attach.clone()).await;
    assert_eq!(read_value(&mut rd).await["session_id"], id);
    send(&mut wr, json!({"type":"session.list"})).await;
    assert_eq!(
        read_value(&mut rd).await["sessions"][0]["launch_mode"],
        "isolated"
    );
    send(&mut wr, json!({"type":"desktop.list"})).await;
    assert_eq!(
        read_value(&mut rd).await["monitors"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    send(
        &mut command,
        json!({"type":"display.extension.offer","peer_id":uuid::Uuid::new_v4().to_string()}),
    )
    .await;
    assert_eq!(
        read_value(&mut admin).await["code"],
        "display_extension_unavailable"
    );
    let video = json!({"type":"video.enable","codec":"h264"});
    let resume = json!({"type":"session.resume","session_id":id});
    send(&mut wr, video.clone()).await;
    read(&mut rd, "video.ready").await;
    send(&mut wr, resume.clone()).await;
    assert_eq!(read_value(&mut rd).await["launch_mode"], "isolated");
    for body in [
        json!({"type":"window.focus","window_id":1}),
        json!({"type":"input.text.commit","window_id":1,"text":"中文"}),
        json!({"type":"window.focus","window_id":1,"activate":true}),
    ] {
        send(&mut wr, body).await;
    }
    send(
        &mut wr,
        json!({"type":"window.configure","window_id":1,"width":400,"height":320,"adaptive":true}),
    )
    .await;
    assert_eq!(
        read(&mut rd, "window.adaptive.state").await["state"],
        "active"
    );
    assert_eq!(system.placement(&target())?.outer.width, 400);
    assert_eq!(
        desktop().lock().unwrap().isolated,
        [
            (Input::Focus, false),
            (Input::Text("中文".into()), false),
            (Input::Focus, true)
        ]
    );
    assert!(desktop().lock().unwrap().input.is_empty());
    send(&mut wr, json!({"type":"window.restore"})).await;
    assert_eq!(
        read(&mut rd, "window.adaptive.state").await["state"],
        "restored"
    );
    assert_eq!(system.placement(&target())?.outer, isolated);
    drop((wr, rd));
    wait_for(|| desktop().lock().unwrap().detached > 0).await;
    assert_eq!(system.placement(&target())?.outer, isolated);
    let (mut rd, mut wr) = handshake(connect(&publisher).await).await;
    send(&mut wr, video).await;
    read(&mut rd, "video.ready").await;
    send(&mut wr, resume).await;
    assert_eq!(read_value(&mut rd).await["launch_mode"], "isolated");
    send(&mut command, reclaim.clone()).await;
    let info = read_value(&mut admin).await;
    assert_eq!(info["isolated_window_count"], 0);
    assert_eq!(info["isolation_enabled"], true);
    assert_eq!(read_value(&mut rd).await["type"], "session.exited");
    assert_eq!(system.placement(&target())?.outer, home);
    let (mut rd, mut wr) = handshake(connect(&publisher).await).await;
    send(&mut wr, attach).await;
    assert_eq!(read_value(&mut rd).await["code"], "session_exited");
    let launch = |request| json!({"type":"app.launch","app_id":"exe-fixture","request_id":request,"backend":"native","attach":false,"launch_mode":"isolated"});
    for (name, stop) in [("detach", false), ("sharing-off", true)] {
        let mut body = launch(name);
        body["attach"] = json!(true);
        let (mut screen, mut input) = handshake(connect(&publisher).await).await;
        send(&mut input, json!({"type":"video.enable","codec":"h264"})).await;
        read(&mut screen, "video.ready").await;
        send(&mut input, body).await;
        assert_eq!(read_value(&mut screen).await["launch_mode"], "isolated");
        assert_eq!(read_value(&mut screen).await["type"], "window.created");
        if stop {
            send(&mut command, json!({"type":"sharing.set","enabled":false})).await;
            assert_eq!(read_value(&mut admin).await["enabled"], false);
            assert_eq!(read_value(&mut screen).await["type"], "session.exited");
            send(&mut command, json!({"type":"sharing.set","enabled":true})).await;
            assert_eq!(read_value(&mut admin).await["enabled"], true);
        } else {
            send(&mut input, json!({"type":"session.detach"})).await;
        }
        wait_for(|| desktop().lock().unwrap().rect == Some(home)).await;
    }
    assert_eq!(desktop().lock().unwrap().isolated_launches, 2);
    send(&mut wr, launch("local-drag")).await;
    assert_eq!(read_value(&mut rd).await["launch_mode"], "isolated");
    let local = Rect { x: 180, ..home };
    desktop().lock().unwrap().rect = Some(local);
    State::recover(&state, system.as_mut(), false);
    send(&mut command, json!({"type":"node.info"})).await;
    assert_eq!(read_value(&mut admin).await["isolated_window_count"], 0);
    assert_eq!(system.placement(&target())?.outer, local);
    send(&mut wr, launch("disable")).await;
    assert_eq!(read_value(&mut rd).await["launch_mode"], "isolated");
    send(
        &mut command,
        json!({"type":"isolation.set","enabled":false}),
    )
    .await;
    assert_eq!(read_value(&mut admin).await["isolation_enabled"], false);
    assert_eq!(system.placement(&target())?.outer, local);
    send(&mut command, json!({"type":"isolation.set","enabled":true})).await;
    read(&mut admin, "node.info").await;
    send(&mut wr, launch("restart")).await;
    assert_eq!(read_value(&mut rd).await["launch_mode"], "isolated");
    assert!(system.placement(&target())?.outer.x < 0);
    state.lock().unwrap().stop();
    for task in tasks {
        task.abort();
    }
    // Simulate a crash before the service gets its final recovery tick.
    let _restarted = State::open("test".into(), false, root.path(), system.as_mut())?;
    assert_eq!(system.placement(&target())?.outer, local);
    assert_eq!(std::fs::read_to_string(journal)?, "[]");
    Ok(())
}
