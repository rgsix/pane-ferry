//! Publisher protocol over local IPC, with two physical monitors and a fake VDD.
use super::*;
use paneferry_windows::State;

async fn request<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    pipe: &mut (BufReader<R>, W),
    body: Value,
) -> Value {
    send(&mut pipe.1, body).await;
    read_value(&mut pipe.0).await
}

fn desktop() -> &'static Arc<Mutex<Observed>> {
    static DESKTOP: OnceLock<Arc<Mutex<Observed>>> = OnceLock::new();
    DESKTOP.get_or_init(|| {
        Arc::new(Mutex::new(Observed {
            dual_physical: true,
            dynamic_vdd: true,
            ..Default::default()
        }))
    })
}

fn factory() -> Result<Box<dyn WindowSystem>> {
    Ok(Box::new(Fixture {
        observed: desktop().clone(),
        attached: false,
        next: 0,
        frames: vec![],
    }))
}

#[tokio::test]
async fn dual_physical_monitors_alone_never_allow_extension_or_isolation() -> Result<()> {
    let root = tempfile::tempdir()?;
    paneferry_platform::storage::private_directory(root.path())?;
    let path = root.path().join("m.sock");
    let listener = ipc::bind(&path)?;
    let (viewer, publisher) = tokio::join!(LocalStream::connect(&path), listener.accept());
    let observed = Arc::new(Mutex::new(Observed {
        dual_physical: true,
        ..Default::default()
    }));
    let fixture = Box::new(Fixture {
        observed: observed.clone(),
        attached: false,
        next: 0,
        frames: vec![],
    });
    let state = State::new("test".into(), true);
    let publish = paneferry_windows::client(publisher?.0, state, true, fixture);
    let viewer = viewer?;
    let check = async move {
        let mut local = handshake(viewer).await;
        let info = request(&mut local, json!({"type":"node.info"})).await;
        assert_eq!(info["isolation_available"], false);
        assert_eq!(info["concurrent_isolation_supported"], false);
        assert_eq!(info["display_extension_hint"], "未检测到虚拟显示器驱动。请安装 Parsec Virtual Display Driver（微软签名、免重启，不占用现有显示器），安装后即可创建独立虚拟副屏和双人并发隔离屏。");
        let status = request(&mut local, json!({"type":"display.extension.status"})).await;
        assert_eq!(
            status["display_extension_hint"],
            info["display_extension_hint"]
        );
        assert!(status["display_backend"].is_null());
        for body in [
            json!({"type":"isolation.set","enabled":true}),
            json!({"type":"display.extension.offer","peer_id":uuid::Uuid::new_v4().to_string()}),
        ] {
            assert_eq!(
                request(&mut local, body).await["code"],
                "display_extension_unavailable"
            );
        }
        let monitors = request(&mut local, json!({"type":"desktop.list"})).await;
        assert_eq!(monitors["monitors"][1]["id"], "physical-secondary");
    };
    let _ = tokio::join!(publish, check);
    let host = observed.lock().unwrap();
    assert!(host.modes.is_empty() && host.rect.is_none() && host.plugged.is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dynamic_displays_are_private_and_released_independently() -> Result<()> {
    let root = tempfile::tempdir()?;
    paneferry_platform::storage::private_directory(root.path())?;
    let publisher = root.path().join("p.sock");
    let management = root.path().join("m.sock");
    let state = State::new("test".into(), true);
    let mut system = factory()?;
    let home = system.placement(&target())?.outer;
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

    let mut admin = handshake(connect(&management).await).await;
    let mut remote = handshake(connect(&publisher).await).await;
    let info = request(&mut admin, json!({"type":"isolation.set","enabled":true})).await;
    assert_eq!(info["isolation_available"], true);
    assert_eq!(info["isolation_enabled"], true);
    assert!(info.get("display_extension_hint").is_none());
    let status = request(&mut admin, json!({"type":"display.extension.local"})).await;
    assert_eq!(status["display_backend"], "virtual");
    assert!(status.get("display_name").is_none());
    let peer = uuid::Uuid::new_v4().to_string();
    let receiver = uuid::Uuid::new_v4().to_string();
    let invite = json!({"type":"display.extension.offer","peer_id":peer});
    let revoked = request(&mut admin, invite.clone()).await;
    desktop().lock().unwrap().desktop_locked = true;
    State::recover(&state, system.as_mut(), false);
    desktop().lock().unwrap().desktop_locked = false;
    let pending = request(&mut admin, invite.clone()).await;
    assert_eq!(pending["state"], "pending");
    assert_ne!(pending["offer"], revoked["offer"]);
    let offer = &pending["offer"];
    State::recover(&state, system.as_mut(), false);
    assert!(desktop().lock().unwrap().plugged.is_empty());

    let video = json!({"type":"video.enable","codec":"h264"});
    let attach = |attempt| {
        json!({"type":"display.extension.attach","peer_id":peer,
        "offer":offer,"receiver_id":receiver,"attempt":attempt,"width":1920,"height":1080,"scale":1})
    };
    let mut screen = handshake(connect(&publisher).await).await;
    assert_eq!(
        request(&mut screen, video.clone()).await["type"],
        "video.ready"
    );
    assert_eq!(request(&mut screen, attach(1)).await["mode"], "extension");
    let isolate = |id: &str, req: &str| json!({"type":"window.attach","id":id,"request_id":req,"isolated":true,"attach":false});
    request(&mut remote, json!({"type":"window.list"})).await;
    let window = request(&mut remote, isolate("win-fixture", "first")).await;
    assert_eq!(window["launch_mode"], "isolated");
    let utility = request(&mut remote, isolate("win-utility", "second")).await;
    assert_eq!(utility["launch_mode"], "isolated");
    State::recover(&state, system.as_mut(), false);
    {
        let host = desktop().lock().unwrap();
        assert_eq!(host.plugged.len(), 2);
        assert_eq!(
            host.plugged["dynamic-extension"],
            Mode::requested(1920, 1080, 1)
        );
        assert_eq!(host.plugged["dynamic-isolation"], None);
        assert!(host.unplugged.is_empty() && host.modes.is_empty());
        assert!(host.rect.unwrap().x < 0 && host.utility_rect.unwrap().x < 0);
    }
    let list = request(&mut remote, json!({"type":"desktop.list"})).await;
    assert_eq!(list["monitors"].as_array().unwrap().len(), 2);
    assert_eq!(list["monitors"][0]["id"], "monitor-fixture");
    assert_eq!(list["monitors"][1]["id"], "physical-secondary");
    for id in ["dynamic-extension", "dynamic-isolation"] {
        let denied = request(
            &mut remote,
            json!({"type":"desktop.start","monitor_id":id,"request_id":id}),
        )
        .await;
        assert_eq!(denied["code"], "desktop_monitor_unavailable");
    }

    // Losing the extension releases only its device. The retry is still bound
    // to the receiver, and cannot borrow the isolation monitor.
    drop(screen);
    wait_for(|| desktop().lock().unwrap().unplugged == ["dynamic-extension"]).await;
    let mut screen = handshake(connect(&publisher).await).await;
    request(&mut screen, video.clone()).await;
    assert_eq!(
        request(&mut screen, attach(1)).await["code"],
        "session_controlled"
    );
    let mut retry = attach(2);
    retry["width"] = json!(1280);
    assert_eq!(request(&mut screen, retry).await["mode"], "extension");
    assert_eq!(
        desktop().lock().unwrap().plugged["dynamic-extension"],
        Mode::requested(1920, 1080, 1)
    );
    assert_eq!(desktop().lock().unwrap().plugged.len(), 2);

    let mut window_client = handshake(connect(&publisher).await).await;
    request(&mut window_client, video.clone()).await;
    let resume = json!({"type":"session.resume","session_id":window["session_id"]});
    assert_eq!(
        request(&mut window_client, resume).await["launch_mode"],
        "isolated"
    );
    send(&mut window_client.1, json!({"type":"session.detach"})).await;
    wait_for(|| desktop().lock().unwrap().rect == Some(home)).await;
    assert_eq!(desktop().lock().unwrap().plugged.len(), 2);
    let info = request(&mut admin, json!({"type":"isolation.reclaim"})).await;
    assert_eq!(info["isolated_window_count"], 0);
    assert_eq!(desktop().lock().unwrap().utility_rect, Some(home));
    assert_eq!(desktop().lock().unwrap().plugged.len(), 1);
    let status = request(&mut admin, json!({"type":"display.extension.local"})).await;
    assert_eq!(status["state"], "active");
    let stop = request(&mut admin, json!({"type":"display.extension.stop"})).await;
    assert_eq!(stop["state"], "idle");
    assert_eq!(read_value(&mut screen.0).await["type"], "session.exited");
    assert_eq!(
        desktop().lock().unwrap().unplugged,
        [
            "dynamic-extension",
            "dynamic-isolation",
            "dynamic-extension"
        ]
    );

    // Roll back a failed first move. Then start in reverse order and shut down.
    desktop().lock().unwrap().fullscreen = true;
    let failed = request(&mut remote, isolate("win-fixture", "fullscreen")).await;
    assert_eq!(failed["code"], "unsupported_fullscreen");
    assert!(desktop().lock().unwrap().plugged.is_empty());
    desktop().lock().unwrap().fullscreen = false;
    assert_eq!(
        request(&mut remote, isolate("win-fixture", "retry")).await["launch_mode"],
        "isolated"
    );
    let next = request(&mut admin, invite).await;
    let mut screen = handshake(connect(&publisher).await).await;
    request(&mut screen, video).await;
    let mut next_attach = attach(1);
    next_attach["offer"] = next["offer"].clone();
    assert_eq!(request(&mut screen, next_attach).await["mode"], "extension");
    let disabled = request(&mut admin, json!({"type":"isolation.set","enabled":false})).await;
    assert_eq!(disabled["isolation_enabled"], false);
    assert_eq!(desktop().lock().unwrap().plugged.len(), 1);
    request(&mut admin, json!({"type":"display.extension.shutdown"})).await;
    assert!(desktop().lock().unwrap().plugged.is_empty());
    assert!(desktop().lock().unwrap().modes.is_empty());
    state.lock().unwrap().stop();
    for task in tasks {
        task.abort();
    }
    Ok(())
}
