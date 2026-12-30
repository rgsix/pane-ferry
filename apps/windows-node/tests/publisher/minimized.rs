use super::*;
use paneferry_platform::storage;
use paneferry_windows::State;

#[test]
fn legacy_geometry_defaults_to_not_minimized() -> Result<()> {
    let geometry: Geometry = serde_json::from_value(json!({
        "title":"old", "width":800, "height":600, "visible":false
    }))?;
    assert!(!geometry.minimized);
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
