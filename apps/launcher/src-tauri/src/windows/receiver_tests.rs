use super::*;
use paneferry_platform::{ipc, storage};
use paneferry_protocol::local_frame;
use tokio::io::AsyncWriteExt;

fn setup() -> (tempfile::TempDir, ipc::LocalListener, String, String) {
    let directory = tempfile::tempdir().unwrap();
    storage::private_directory(directory.path()).unwrap();
    let route = directory.path().join("fixture.sock");
    let listener = ipc::bind(&route).unwrap();
    let label = format!("test-{}", uuid::Uuid::new_v4());
    let session = uuid::Uuid::new_v4().to_string();
    entries().lock().unwrap().insert(
        label.clone(),
        Entry {
            group: "test".into(),
            target: None,
            session: session.clone(),
            route,
            fps: 60,
            picture_mode: crate::display_settings::PictureMode::Source,
            epoch: 0,
            connection: None,
            on_close: None,
        },
    );
    assert_eq!(
        lookup("test", Some(&session), None).unwrap().as_deref(),
        Some(session.as_str())
    );
    (directory, listener, label, session)
}

async fn handshake(
    listener: &ipc::LocalListener,
    session: &str,
    binary: bool,
) -> (BufReader<ReadHalf<LocalStream>>, WriteHalf<LocalStream>) {
    handshake_mode(listener, session, binary, false, None).await
}

async fn handshake_mode(
    listener: &ipc::LocalListener,
    session: &str,
    binary: bool,
    concurrent: bool,
    mode: Option<&str>,
) -> (BufReader<ReadHalf<LocalStream>>, WriteHalf<LocalStream>) {
    let (stream, _) = listener.accept().await.unwrap();
    assert!(ipc::same_user(&stream));
    let (input, mut output) = tokio::io::split(stream);
    let mut input = BufReader::new(input);
    assert_eq!(
        local_rpc::read(&mut input).await.unwrap(),
        json!({"type":"hello","version":1})
    );
    let mut caps = vec!["native.h264", "video.qos", "input.key.logical"];
    if concurrent {
        caps.push("window.concurrent.v1");
    }
    if binary {
        caps.push(local_frame::LOCAL_BINARY_FRAME_CAPABILITY);
    }
    local_rpc::write(
        &mut output,
        &json!({"type":"hello","version":1,"capabilities":caps,"video_max_fps":30}),
    )
    .await
    .unwrap();
    if binary {
        assert_eq!(
            local_rpc::read(&mut input).await.unwrap(),
            json!({"type":"local.binary_frame.enable","version":1})
        );
        local_rpc::write(
            &mut output,
            &json!({"type":"local.binary_frame.ready","version":1}),
        )
        .await
        .unwrap();
    }
    assert_eq!(
        local_rpc::read(&mut input).await.unwrap(),
        json!({"type":"video.enable","version":1,"codec":"h264","max_fps":30,"feedback":true})
    );
    local_rpc::write(&mut output, &json!({"type":"video.ready","version":1}))
        .await
        .unwrap();
    assert_eq!(
        local_rpc::read(&mut input).await.unwrap(),
        json!({"type":"session.resume","version":1,"session_id":session})
    );
    let mut snapshot = json!({"type":"session.snapshot","version":1,"session_id":session,
        "windows":[{"window_id":7,"width":640,"height":480,"geometry_revision":1}]});
    if let Some(mode) = mode {
        snapshot["launch_mode"] = json!(mode);
    }
    local_rpc::write(&mut output, &snapshot).await.unwrap();
    (input, output)
}

#[tokio::test]
async fn receiver_binds_session_negotiates_fps_and_cancels_idle_reads() {
    let (_directory, listener, label, session) = setup();
    let server = tokio::spawn(async move {
        let (mut input, _output) = handshake(&listener, &session, false).await;
        let pointer = local_rpc::read(&mut input).await.unwrap();
        assert_eq!(pointer["version"], 1);
        assert_eq!(serde_json::to_vec(&pointer).unwrap().len() + 1, 64 * 1024);
        let key = local_rpc::read(&mut input).await.unwrap();
        assert_eq!(
            key,
            json!({"type":"input.key.logical","version":1,"window_id":7,"key":"Return","pressed":true})
        );
        // Disconnect only closes the pipe; it must not send window.close.request.
        assert!(local_rpc::read(&mut input).await.is_err());
    });
    let opened = open(&label, None).await.unwrap();
    assert_eq!(opened["picture_mode"], "source");
    let epoch = opened["epoch"].as_u64().unwrap();
    assert_eq!(opened["max_fps"], 30);
    assert_eq!(opened["selected_fps"], 60);
    assert!(send(
        &label,
        epoch,
        json!({"type":"input.key.logical","window_id":8,"key":"Return","pressed":true})
    )
    .await
    .is_err());
    assert!(send(
        &label,
        epoch,
        json!({"type":"window.close.request","window_id":7})
    )
    .await
    .is_err());
    assert!(send(
        &label,
        epoch,
        json!({"type":"window.configure","window_id":7,"width":8192,"height":480})
    )
    .await
    .is_err());
    let mut pointer = json!({"type":"input.pointer","window_id":7,"version":1,"padding":""});
    let remaining = 64 * 1024 - serde_json::to_vec(&pointer).unwrap().len();
    pointer.as_object_mut().unwrap().remove("version");
    pointer["padding"] = json!("x".repeat(remaining));
    assert_eq!(
        send(&label, epoch, pointer.clone()).await.unwrap_err(),
        "输入过长。"
    );
    pointer["padding"] = json!("x".repeat(remaining - 1));
    send(&label, epoch, pointer).await.unwrap();
    send(
        &label,
        epoch,
        json!({"type":"input.key.logical","window_id":7,"key":"Return","pressed":true}),
    )
    .await
    .unwrap();
    let pending_label = label.clone();
    let pending = tokio::spawn(async move { next(&pending_label, epoch).await });
    tokio::task::yield_now().await;
    disconnect(&label);
    assert!(tokio::time::timeout(Duration::from_secs(2), pending)
        .await
        .unwrap()
        .unwrap()
        .is_err());
    assert!(send(
        &label,
        epoch,
        json!({"type":"input.key.logical","window_id":7,"key":"Return","pressed":true})
    )
    .await
    .is_err());
    tokio::time::timeout(Duration::from_secs(2), server)
        .await
        .unwrap()
        .unwrap();
    remove(&label);
}

#[tokio::test]
async fn reconnect_renegotiates_frames_tracks_windows_and_retires_bad_streams() {
    let (_dir, listener, label, session) = setup();
    let payload = b"\0\0\0\x01\x65\n\xff";
    for binary in [true, false] {
        let (opened, (mut input, mut output)) =
            tokio::join!(open(&label, None), handshake(&listener, &session, binary));
        let epoch = opened.unwrap()["epoch"].as_u64().unwrap();
        let created =
            json!({"version":1,"type":"window.created","window_id":8,"session_id":session});
        local_rpc::write(&mut output, &created).await.unwrap();
        let bytes = next(&label, epoch).await.unwrap();
        assert_eq!(local_rpc::unpack_ipc(&bytes), (created, &[][..]));
        let focus = json!({"type":"window.focus","window_id":8});
        send(&label, epoch, focus.clone()).await.unwrap();
        assert_eq!(local_rpc::read(&mut input).await.unwrap()["window_id"], 8);

        let mut meta = json!({"version":1,"type":"frame","window_id":8,"session_id":session,"seq":5,"codec":"h264"});
        if binary {
            let mut wire = Vec::new();
            local_frame::write_local_binary_frame(&mut wire, &meta, payload).unwrap();
            output.write_all(&wire).await.unwrap();
        } else {
            use base64::{engine::general_purpose::STANDARD, Engine};
            let mut legacy = meta.clone();
            legacy["data"] = json!(STANDARD.encode(payload));
            local_rpc::write(&mut output, &legacy).await.unwrap();
        }
        let bytes = next(&label, epoch).await.unwrap();
        assert_eq!(
            local_rpc::unpack_ipc(&bytes),
            (meta.clone(), payload.as_slice())
        );
        let destroyed =
            json!({"version":1,"type":"window.destroyed","window_id":8,"session_id":session});
        local_rpc::write(&mut output, &destroyed).await.unwrap();
        let bytes = next(&label, epoch).await.unwrap();
        assert_eq!(local_rpc::unpack_ipc(&bytes), (destroyed, &[][..]));
        assert!(send(&label, epoch, focus).await.is_err());

        if binary {
            meta["session_id"] = json!("another-session");
        }
        let mut wire = Vec::new();
        local_frame::write_local_binary_frame(&mut wire, &meta, payload).unwrap();
        output.write_all(&wire).await.unwrap();
        assert!(next(&label, epoch).await.is_err());
        assert!(connection(&label, epoch).is_err());
    }
    remove(&label);
}

#[tokio::test]
async fn activation_requires_the_current_isolated_snapshot_and_capability() {
    let (_dir, listener, label, session) = setup();
    let activate = json!({"type":"window.focus","window_id":7,"activate":true});
    for (concurrent, mode) in [
        (true, Some("isolated")),
        (true, Some("desktop")),
        (true, None),
        (false, Some("isolated")),
    ] {
        let (opened, (mut input, mut output)) = tokio::join!(
            open(&label, None),
            handshake_mode(&listener, &session, false, concurrent, mode)
        );
        let opened = opened.unwrap();
        let epoch = opened["epoch"].as_u64().unwrap();
        assert_eq!(opened["concurrent_window"], concurrent);
        assert_eq!(opened["launch_mode"], mode.unwrap_or("desktop"));
        for bad in [
            json!({"type":"window.focus","window_id":7,"activate":1}),
            json!({"type":"window.focus","window_id":8,"activate":true}),
            json!({"type":"input.pointer","window_id":7,"activate":true}),
        ] {
            assert!(send(&label, epoch, bad).await.is_err());
        }
        if concurrent && mode == Some("isolated") {
            send(&label, epoch, activate.clone()).await.unwrap();
            assert_eq!(
                local_rpc::read(&mut input).await.unwrap(),
                json!({"version":1,"type":"window.focus","window_id":7,"activate":true})
            );
        } else {
            assert!(send(&label, epoch, activate.clone()).await.is_err());
        }
        send(&label, epoch, json!({"type":"window.focus","window_id":7}))
            .await
            .unwrap();
        assert_eq!(
            local_rpc::read(&mut input).await.unwrap(),
            json!({"version":1,"type":"window.focus","window_id":7})
        );
        let exited = json!({"version":1,"type":"session.exited","session_id":session});
        local_rpc::write(&mut output, &exited).await.unwrap();
        assert_eq!(
            local_rpc::unpack_ipc(&next(&label, epoch).await.unwrap()).0,
            exited
        );
        assert!(send(&label, epoch, activate.clone()).await.is_err());
    }
    remove(&label);
}

#[tokio::test]
async fn explicit_close_returns_an_isolated_window_without_closing_the_app() {
    let (_dir, listener, label, session) = setup();
    let (opened, (mut input, _output)) = tokio::join!(
        open(&label, None),
        handshake_mode(&listener, &session, false, true, Some("isolated"))
    );
    let epoch = opened.unwrap()["epoch"].as_u64().unwrap();
    detach(&label).await;
    assert_eq!(
        local_rpc::read(&mut input).await.unwrap(),
        json!({"version":1,"type":"session.detach"})
    );
    assert!(connection(&label, epoch).is_err());
    remove(&label);
}
