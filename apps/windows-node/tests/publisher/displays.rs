use super::*;

fn desktop() -> &'static Arc<Mutex<Observed>> {
    static DESKTOP: OnceLock<Arc<Mutex<Observed>>> = OnceLock::new();
    DESKTOP.get_or_init(Default::default)
}

fn factory() -> Result<Box<dyn WindowSystem>> {
    Ok(Box::new(Fixture {
        observed: desktop().clone(),
        attached: false,
        next: 0,
        frames: video_frames(),
    }))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paired_extension_is_bound_paced_reconnectable_and_revocable() {
    let root = tempfile::Builder::new()
        .prefix("pfd")
        .tempdir_in(if cfg!(unix) {
            "/tmp".into()
        } else {
            std::env::temp_dir()
        })
        .unwrap();
    paneferry_platform::storage::private_directory(root.path()).unwrap();
    let publisher = root.path().join("p.sock");
    let management = root.path().join("m.sock");
    let source = Service::new(config(root.path(), "source", publisher.clone())).unwrap();
    let receiver = Service::new(config(
        root.path(),
        "receiver",
        root.path().join("unused.sock"),
    ))
    .unwrap();
    let state = paneferry_windows::State::new(source.id().into(), true);
    let slots = Arc::new(Semaphore::new(16));
    let mut tasks = vec![
        tokio::spawn(source.clone().run()),
        tokio::spawn(receiver.clone().run()),
    ];
    for (path, local) in [(&publisher, false), (&management, true)] {
        tasks.push(tokio::spawn(paneferry_windows::serve(
            ipc::bind(path).unwrap(),
            state.clone(),
            local,
            factory,
            slots.clone(),
        )));
    }
    receiver
        .pair(
            &source.invite().await.unwrap(),
            &source.address().to_string(),
        )
        .await
        .unwrap();
    let route = root
        .path()
        .join("receiver")
        .join(format!("r-{}.sock", source.id()));
    let (mut admin, mut command) = handshake(connect(&management).await).await;
    let peer = receiver.id();
    let invite = json!({"type":"display.extension.offer","peer_id":peer});
    send(&mut command, invite.clone()).await;
    assert_eq!(
        read_value(&mut admin).await["code"],
        "display_extension_unavailable"
    );
    send(&mut command, json!({"type":"node.info"})).await;
    assert!(read_value(&mut admin).await["display_extension_hint"].is_string());
    desktop().lock().unwrap().spare = true;
    send(&mut command, json!({"type":"display.extension.status"})).await;
    let available = read_value(&mut admin).await;
    assert_eq!(available["display_name"], "Windows fixture");
    send(&mut command, invite).await;
    let pending = read_value(&mut admin).await;
    assert_eq!(pending["type"], "display.extension.offered");
    assert_eq!(pending["pending_ms"], 120000);
    assert_eq!(pending["display_backend"], "virtual");
    assert_eq!(pending["display_name"], available["display_name"]);
    let offer = pending["offer"].clone();
    send(
        &mut command,
        json!({"type":"display.extension.offer","peer_id":peer,"allow_input":true}),
    )
    .await;
    let repeat = read_value(&mut admin).await;
    assert_eq!(repeat["offer"], offer);
    assert_eq!(repeat["allow_input"], false);
    assert!(repeat["pending_ms"].as_u64().unwrap() <= 120000);
    let (mut reader, mut writer) = handshake(connect(&publisher).await).await;
    let other = uuid::Uuid::new_v4().to_string();
    send(
        &mut writer,
        json!({"type":"display.extension.query","peer_id":other}),
    )
    .await;
    assert!(read_value(&mut reader).await["offer"].is_null());
    for kind in [
        "display.extension.offer",
        "display.extension.local",
        "display.extension.status",
        "display.extension.shutdown",
        "display.extension.stop",
    ] {
        let mut value = json!({"type":kind});
        if kind != "display.extension.shutdown" {
            value["peer_id"] = json!(peer);
        }
        send(&mut writer, value).await;
        assert_eq!(read_value(&mut reader).await["code"], "invalid_request");
    }
    send(&mut writer, json!({"type":"desktop.list"})).await;
    assert_eq!(
        read_value(&mut reader).await["monitors"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    send(
        &mut writer,
        json!({"type":"desktop.start","monitor_id":"monitor-vdd","request_id":"desktop"}),
    )
    .await;
    assert_eq!(
        read_value(&mut reader).await["code"],
        "desktop_monitor_unavailable"
    );
    drop((reader, writer));
    // Pairing wakes an asynchronous route reconciler. Wait for that listener
    // before using the one-shot transport API, and verify the peer projection.
    let (mut query, mut request) = handshake(connect(&route).await).await;
    send(&mut request, json!({"type":"display.extension.query"})).await;
    let remote = read_value(&mut query).await;
    assert_eq!(remote["offer"], offer);
    assert!(remote.get("display_name").is_none());
    drop((query, request));
    let status = paneferry_transport::display_extension_peer(&paneferry_transport::Target {
        socket: route.clone(),
    })
    .await
    .unwrap();
    assert_eq!(status.offer.as_deref(), offer.as_str());
    let (mut rd, mut wr) = handshake(connect(&route).await).await;
    enable_binary(&mut rd, &mut wr).await;
    let video = json!({"type":"video.enable","codec":"h264","feedback":true});
    send(&mut wr, video.clone()).await;
    read(&mut rd, "video.ready").await;
    let id = uuid::Uuid::new_v4().to_string();
    let mut attach = json!({"type":"display.extension.attach","offer":offer,"receiver_id":id,"attempt":1,"width":2560,"height":1600,"scale":2});
    for (key, value) in [
        ("scale", json!(3)),
        ("width", Value::Null),
        ("height", json!(0)),
        ("attempt", json!(1.0)),
        ("allow_input", json!(true)),
    ] {
        let mut bad = attach.clone();
        bad[key] = value;
        send(&mut wr, bad).await;
        assert_eq!(read_value(&mut rd).await["code"], "invalid_request");
    }
    send(&mut wr, attach.clone()).await;
    let snapshot = read_value(&mut rd).await;
    assert_eq!(snapshot["session_id"], offer);
    assert_eq!(snapshot["mode"], "extension");
    let window = &snapshot["windows"][0];
    assert_eq!(window["role"], "desktop");
    assert_eq!(window["scale"], 2);
    assert_eq!(window["logical_width"], 320);
    assert_eq!(window["input_enabled"], false);
    for frame in video_frames() {
        let meta = binary_frame(&mut rd, &frame).await;
        send(
            &mut wr,
            json!({"type":"video.feedback","frame_id":meta["frame_id"]}),
        )
        .await;
    }
    let down =
        json!({"type":"input.pointer","window_id":1,"x":-5,"y":800,"button":1,"pressed":true});
    send(&mut wr, down.clone()).await;
    assert_eq!(read_value(&mut rd).await["code"], "input_unsupported");
    let grant = |allow| json!({"type":"display.extension.input","offer":offer,"peer_id":peer,"allow_input":allow});
    send(&mut command, grant(true)).await;
    assert_eq!(read_value(&mut admin).await["allow_input"], true);
    let notice = read_value(&mut rd).await;
    assert_eq!(notice["type"], "display.extension.input");
    assert_eq!(notice["session_id"], offer);
    send(&mut wr, down).await;
    wait_for(|| !desktop().lock().unwrap().input.is_empty()).await;
    send(&mut command, grant(false)).await;
    assert_eq!(read_value(&mut admin).await["allow_input"], false);
    let revoked = read_value(&mut rd).await;
    assert_eq!(revoked["allow_input"], false);
    assert!(revoked["seq"].as_u64() > notice["seq"].as_u64());
    assert_eq!(
        desktop().lock().unwrap().input,
        [
            Input::Pointer {
                x: 0,
                y: 479,
                button: 1,
                pressed: true
            },
            Input::Pointer {
                x: 0,
                y: 0,
                button: 1,
                pressed: false
            }
        ]
    );
    let (mut next, mut write) = handshake(connect(&route).await).await;
    send(&mut write, video).await;
    read(&mut next, "video.ready").await;
    send(&mut write, attach.clone()).await;
    assert_eq!(read_value(&mut next).await["code"], "session_controlled");
    attach["attempt"] = json!(2);
    attach["width"] = json!(1920);
    send(&mut write, attach).await;
    assert_eq!(read_value(&mut next).await["type"], "session.snapshot");
    assert_eq!(read(&mut next, "frame").await["key_frame"], true);
    assert_eq!(desktop().lock().unwrap().modes.len(), 1);
    drop((rd, wr));
    let (mut release, mut end) = handshake(connect(&route).await).await;
    for receiver_id in [&other, &id] {
        send(
            &mut end,
            json!({"type":"display.extension.release","offer":offer,"receiver_id":receiver_id}),
        )
        .await;
        let status = read_value(&mut release).await;
        if receiver_id == &id {
            assert_eq!(status["type"], "display.extension.status");
            assert!(status["offer"].is_null());
        } else {
            assert_eq!(status["code"], "session_expired");
        }
    }
    assert_eq!(read(&mut next, "session.exited").await["session_id"], offer);
    assert_eq!(desktop().lock().unwrap().restored, 1);
    // Legacy receivers only accept frames. A subsequent denied input acts
    // as an ordered barrier for the absence of a permission notice.
    send(
        &mut command,
        json!({"type":"display.extension.offer","peer_id":peer}),
    )
    .await;
    let legacy = read_value(&mut admin).await["offer"].clone();
    let (mut stream, mut output) = handshake(connect(&route).await).await;
    send(&mut output, json!({"type":"video.enable","codec":"h264"})).await;
    read(&mut stream, "video.ready").await;
    send(
        &mut output,
        json!({"type":"display.extension.attach","offer":legacy}),
    )
    .await;
    read(&mut stream, "session.snapshot").await;
    for _ in video_frames() {
        read(&mut stream, "frame").await;
    }
    send(
        &mut command,
        json!({"type":"display.extension.input","peer_id":peer,"offer":legacy,"allow_input":true}),
    )
    .await;
    assert_eq!(read_value(&mut admin).await["allow_input"], true);
    send(
        &mut output,
        json!({"type":"input.pointer","window_id":1,"x":7,"y":8,"button":3,"pressed":true}),
    )
    .await;
    send(
        &mut output,
        json!({"type":"input.text.commit","window_id":1,"text":"test"}),
    )
    .await;
    assert_eq!(read_value(&mut stream).await["code"], "input_unsupported");
    drop((stream, output));
    wait_for(|| desktop().lock().unwrap().input.len() == 4).await;
    send(
        &mut command,
        json!({"type":"display.extension.local","peer_id":peer}),
    )
    .await;
    assert_eq!(read_value(&mut admin).await["state"], "reconnecting");
    assert_eq!(desktop().lock().unwrap().restored, 1);
    desktop().lock().unwrap().spare = false;
    paneferry_windows::State::recover(&state, factory().unwrap().as_mut(), false);
    assert_eq!(desktop().lock().unwrap().restored, 2);
    state.lock().unwrap().stop();
    for task in tasks {
        task.abort();
    }
}
