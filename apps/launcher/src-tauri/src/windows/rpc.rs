//! Same private named-pipe transport as the Windows publisher and QUIC router.
use base64::{engine::general_purpose::STANDARD, Engine};
use paneferry_platform::ipc::LocalStream;
use paneferry_protocol::{
    local_frame, LOCAL_BINARY_FRAME_CAPABILITY, LOCAL_BINARY_FRAME_ENABLE,
    LOCAL_BINARY_FRAME_HEADER_LEN, LOCAL_BINARY_FRAME_MAGIC, LOCAL_BINARY_FRAME_MAX_PAYLOAD,
    LOCAL_BINARY_FRAME_READY, MAX_LINE,
};
use serde_json::{json, Value};
use std::{path::Path, time::Duration};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};

#[derive(Debug)]
pub enum LocalMessage {
    Json(Value),
    BinaryFrame { meta: Value, payload: Vec<u8> },
}

impl LocalMessage {
    pub fn meta(&self) -> &Value {
        match self {
            Self::Json(value) | Self::BinaryFrame { meta: value, .. } => value,
        }
    }

    pub fn meta_mut(&mut self) -> &mut Value {
        match self {
            Self::Json(value) | Self::BinaryFrame { meta: value, .. } => value,
        }
    }
}

async fn read_line(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<Value, String> {
    let mut bytes = Vec::new();
    // Bound allocation even when a broken peer never sends a newline.
    reader
        .take(MAX_LINE as u64 + 1)
        .read_until(b'\n', &mut bytes)
        .await
        .map_err(|_| "连接中断。")?;
    if bytes.len() > MAX_LINE || bytes.last() != Some(&b'\n') {
        return Err("远端消息无效。".into());
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| "远端消息无效。")?;
    if !value.is_object() {
        return Err("远端消息无效。".into());
    }
    Ok(value)
}

pub async fn read_message(
    reader: &mut (impl AsyncBufRead + Unpin),
    binary_active: bool,
) -> Result<LocalMessage, String> {
    // An idle window can be silent indefinitely. Once a record starts, its
    // header, metadata and payload all share the same deadline.
    let first = *reader
        .fill_buf()
        .await
        .map_err(|_| "连接中断。")?
        .first()
        .ok_or("连接中断。")?;
    tokio::time::timeout(Duration::from_secs(15), async {
        if first != LOCAL_BINARY_FRAME_MAGIC[0] {
            return read_line(reader).await.map(LocalMessage::Json);
        }
        if !binary_active {
            return Err("未协商二进制帧。".into());
        }
        let mut header = [0; LOCAL_BINARY_FRAME_HEADER_LEN];
        reader
            .read_exact(&mut header)
            .await
            .map_err(|_| "连接中断。")?;
        let (meta_len, payload_len) =
            local_frame::decode_header(&header).map_err(|_| "视频帧头无效。")?;
        let mut bytes = vec![0; meta_len];
        reader
            .read_exact(&mut bytes)
            .await
            .map_err(|_| "连接中断。")?;
        let meta = local_frame::parse_metadata(&bytes).map_err(|_| "视频帧元数据无效。")?;
        let mut payload = vec![0; payload_len];
        reader
            .read_exact(&mut payload)
            .await
            .map_err(|_| "连接中断。")?;
        Ok(LocalMessage::BinaryFrame { meta, payload })
    })
    .await
    .map_err(|_| "远端消息超时。")?
}

pub async fn read(reader: &mut (impl AsyncBufRead + Unpin)) -> Result<Value, String> {
    match read_message(reader, false).await? {
        LocalMessage::Json(value) => Ok(value),
        LocalMessage::BinaryFrame { .. } => Err("未协商二进制帧。".into()),
    }
}

pub async fn negotiate_binary_frames(
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    hello: &Value,
) -> Result<bool, String> {
    if !hello["capabilities"]
        .as_array()
        .is_some_and(|caps| caps.iter().any(|cap| cap == LOCAL_BINARY_FRAME_CAPABILITY))
    {
        return Ok(false);
    }
    write(
        writer,
        &json!({"version":1,"type":LOCAL_BINARY_FRAME_ENABLE}),
    )
    .await?;
    // Consume precisely the ready line, leaving any prefetched bytes buffered.
    if read(reader).await? != json!({"version":1,"type":LOCAL_BINARY_FRAME_READY}) {
        return Err("二进制帧协商失败。".into());
    }
    Ok(true)
}

/// Tauri raw response: big-endian metadata length, JSON, then optional video.
/// Decode legacy frames here so the WebView never needs a Base64 string.
pub fn encode_ipc_message(message: LocalMessage) -> Result<Vec<u8>, String> {
    let (meta, payload) = match message {
        LocalMessage::BinaryFrame { meta, payload } => {
            if meta["type"] != "frame" {
                return Err("视频帧元数据无效。".into());
            }
            (meta, payload)
        }
        LocalMessage::Json(mut value) if value["type"] == "frame" => {
            let Some(Value::String(data)) = value.as_object_mut().and_then(|v| v.remove("data"))
            else {
                return Err("视频帧数据无效。".into());
            };
            if data.len() > MAX_LINE {
                return Err("视频帧过大。".into());
            }
            let payload = STANDARD.decode(data).map_err(|_| "视频帧数据无效。")?;
            (value, payload)
        }
        LocalMessage::Json(value) => (value, Vec::new()),
    };
    if meta["type"] == "frame"
        && (!(1..=LOCAL_BINARY_FRAME_MAX_PAYLOAD).contains(&payload.len())
            || meta.get("data").is_some()
            || meta.get("png").is_some())
    {
        return Err("视频帧数据无效。".into());
    }
    let mut bytes = Vec::with_capacity(256);
    bytes.extend_from_slice(&[0; 4]);
    serde_json::to_writer(&mut bytes, &meta).map_err(|_| "远端消息无效。")?;
    let len = u32::try_from(bytes.len() - 4).map_err(|_| "远端消息过大。")?;
    bytes[..4].copy_from_slice(&len.to_be_bytes());
    bytes.extend_from_slice(&payload);
    Ok(bytes)
}

/// A normal focus stays process-local. Only a user action on a
/// negotiated isolated application may request a foreground activation.
pub fn validate_activation(body: &Value, isolated: bool) -> Result<(), String> {
    if let Some(activate) = body.get("activate") {
        if body["type"] != "window.focus" || !activate.is_boolean() || !isolated {
            return Err("当前窗口不支持临时激活。".into());
        }
    }
    Ok(())
}

pub async fn write<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    body: &Value,
) -> Result<(), String> {
    let bytes = serde_json::to_vec(body).map_err(|_| "请求无效。")?;
    write_bytes(writer, bytes).await
}
pub async fn write_bytes<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    mut bytes: Vec<u8>,
) -> Result<(), String> {
    bytes.push(b'\n');
    tokio::time::timeout(Duration::from_secs(5), writer.write_all(&bytes))
        .await
        .map_err(|_| "发送超时。")?
        .map_err(|_| "连接中断。".into())
}
fn management_error(response: &Value) -> &'static str {
    match response["code"].as_str() {
        Some("display_extension_unavailable")=>"没有可用的独立虚拟屏。请安装 Parsec Virtual Display Driver（微软签名、免重启，不占用现有显示器），或释放正在使用的虚拟屏后重试。",
        Some("desktop_locked")=>"请先解锁 Windows 桌面。",
        Some("session_controlled")=>"扩展屏正在使用中，请先结束当前连接。",
        Some("session_expired")=>"屏幕扩展邀请已失效，请重新发送。",
        _=>"操作未完成，请检查设备地址、邀请和共享状态。",
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn confirmed_management(body: &Value, result: Value) -> Result<Value, String> {
    if result["version"] != 1 {
        return Err("本机共享组件协议无效。".into());
    }
    let valid = match body["type"].as_str() {
        Some("isolation.set" | "isolation.reclaim") => {
            result["type"] == "node.info"
                && result["isolation_enabled"].is_boolean()
                && result["isolated_window_count"].is_u64()
                && (body["type"] != "isolation.set"
                    || result["isolation_enabled"] == body["enabled"])
        }
        Some("display.extension.offer") => {
            matches!(
                result["type"].as_str(),
                Some("display.extension.offered" | "display.extension.status")
            ) && result["offer"].is_string()
        }
        Some(
            "display.extension.local"
            | "display.extension.status"
            | "display.extension.stop"
            | "display.extension.input",
        ) => result["type"] == "display.extension.status" && result["state"].is_string(),
        _ => false,
    };
    if valid {
        Ok(result)
    } else {
        Err("请更新本机 Windows 共享组件后重试。".into())
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn exchange(path: &Path, body: Value, hello: bool) -> Result<Value, String> {
    // All synchronous management calls enter via the blocking pool. Reuse
    // Tauri's I/O driver rather than creating a thread and runtime per probe.
    tauri::async_runtime::block_on(async {
        tokio::time::timeout(Duration::from_secs(20), async {
            let stream = LocalStream::connect(path)
                .await
                .map_err(|_| "本机服务尚未就绪。")?;
            let (input, mut output) = stream.into_split();
            let mut input = BufReader::new(input);
            if hello {
                write(
                    &mut output,
                    &serde_json::json!({"type":"hello","version":1}),
                )
                .await?;
                let response = read(&mut input).await?;
                if response["type"] != "hello" || response["version"] != 1 {
                    return Err("本机服务协议无效。".into());
                }
            }
            write(&mut output, &body).await?;
            let response = read(&mut input).await?;
            if response.get("error").is_some() || response["type"] == "error" {
                return Err(management_error(&response).into());
            }
            Ok(response)
        })
        .await
        .map_err(|_| "本机操作超时。".to_string())?
    })
}

#[cfg(test)]
pub fn unpack_ipc(bytes: &[u8]) -> (Value, &[u8]) {
    let len = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
    let (meta, payload) = bytes[4..].split_at(len);
    (serde_json::from_slice(meta).unwrap(), payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn windows_extension_and_isolation_require_management_acknowledgements() {
        let set = json!({"type":"isolation.set","enabled":true});
        let result = json!({"type":"node.info","version":1,"isolation_enabled":true,"isolated_window_count":2});
        assert_eq!(confirmed_management(&set, result.clone()).unwrap(), result);
        assert!(confirmed_management(&set, json!({"type":"node.info","version":1})).is_err());
        for kind in ["display.extension.offered", "display.extension.status"] {
            assert!(confirmed_management(
                &json!({"type":"display.extension.offer"}),
                json!({"type":kind,"version":1,"offer":"id"})
            )
            .is_ok());
        }
    }

    #[test]
    fn windows_display_guidance_only_recommends_virtual_outputs() {
        let hint = management_error(&json!({"code":"display_extension_unavailable"}));
        assert!(
            hint.contains("Parsec Virtual Display Driver（微软签名、免重启，不占用现有显示器）")
        );
        assert!(hint.contains("释放正在使用的虚拟屏"));
        assert!(!hint.contains("第二块屏幕"));
        let status = json!({"type":"display.extension.status","version":1,"state":"idle","display_backend":"virtual"});
        assert_eq!(
            confirmed_management(&json!({"type":"display.extension.local"}), status.clone())
                .unwrap(),
            status
        );
    }

    #[tokio::test]
    async fn ready_newline_switches_framing_without_consuming_the_next_message() {
        let hello = json!({"capabilities":[LOCAL_BINARY_FRAME_CAPABILITY]});
        let mut wire = Vec::new();
        write(
            &mut wire,
            &json!({"version":1,"type":LOCAL_BINARY_FRAME_READY}),
        )
        .await
        .unwrap();
        let meta = json!({"version":1,"type":"frame","seq":2,"codec":"h264","title":"窗渡"});
        let payload = b"\0\n\xff{\0PFB";
        local_frame::write_local_binary_frame(&mut wire, &meta, payload).unwrap();
        let control = json!({"version":1,"type":"session.exited","seq":3});
        write(&mut wire, &control).await.unwrap();
        let mut input = BufReader::new(wire.as_slice());
        let mut output = Vec::new();
        assert!(negotiate_binary_frames(&mut input, &mut output, &hello)
            .await
            .unwrap());
        assert_eq!(
            read(&mut output.as_slice()).await.unwrap(),
            json!({"version":1,"type":LOCAL_BINARY_FRAME_ENABLE})
        );
        let message = read_message(&mut input, true).await.unwrap();
        let bytes = encode_ipc_message(message).unwrap();
        assert_eq!(unpack_ipc(&bytes), (meta.clone(), payload.as_slice()));
        let mut legacy = meta;
        legacy["data"] = json!(STANDARD.encode(payload));
        assert_eq!(
            encode_ipc_message(LocalMessage::Json(legacy)).unwrap(),
            bytes
        );
        let bytes = encode_ipc_message(read_message(&mut input, true).await.unwrap()).unwrap();
        assert_eq!(unpack_ipc(&bytes), (control, &[][..]));
    }

    #[tokio::test]
    async fn rejects_invalid_ready_and_unnegotiated_or_malformed_binary_records() {
        let hello = json!({"capabilities":[LOCAL_BINARY_FRAME_CAPABILITY]});
        for bad in [
            "{\"version\":1,\"type\":\"local.binary_frame.ready\"}",
            "{\"version\":2,\"type\":\"local.binary_frame.ready\"}\n",
            "{\"version\":1,\"type\":\"local.binary_frame.ready\",\"seq\":2}\n",
            "{\"version\":1,\"type\":\"video.ready\"}\n",
            "\0PFB",
        ] {
            assert!(
                negotiate_binary_frames(&mut bad.as_bytes(), &mut Vec::new(), &hello)
                    .await
                    .is_err()
            );
        }
        let meta = json!({"version":1,"type":"frame"});
        let mut wire = local_frame::encode_prefix(&meta, 2).unwrap();
        wire.extend_from_slice(b"ab");
        assert!(read_message(&mut wire.as_slice(), false).await.is_err());
        for end in 0..wire.len() {
            assert!(
                read_message(&mut &wire[..end], true).await.is_err(),
                "{end}"
            );
        }
        for (offset, n) in [
            (0, 0),
            (4, 0),
            (4, 65_537),
            (8, 0),
            (8, 12 * 1024 * 1024 + 1u32),
        ] {
            let mut header = wire[..LOCAL_BINARY_FRAME_HEADER_LEN].to_vec();
            header[offset..offset + 4].copy_from_slice(&n.to_be_bytes());
            assert_eq!(
                read_message(&mut header.as_slice(), true)
                    .await
                    .unwrap_err(),
                "视频帧头无效。"
            );
        }
        for bad in [
            r#"{"version":1,"type":"frame","data":null}"#,
            r#"{"version":1,"type":"frame","png":""}"#,
            r#"{"version":1,"type":"frame","seq":1,"seq":2}"#,
        ] {
            let mut wire = local_frame::encode_header(bad.len(), LOCAL_BINARY_FRAME_MAX_PAYLOAD)
                .unwrap()
                .to_vec();
            wire.extend_from_slice(bad.as_bytes());
            // There is no payload. Metadata must fail before attempting to read it.
            assert_eq!(
                read_message(&mut wire.as_slice(), true).await.unwrap_err(),
                "视频帧元数据无效。"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn only_the_first_byte_can_wait_indefinitely() {
        let (mut write, read) = tokio::io::duplex(256);
        let mut input = BufReader::new(read);
        let prefix = local_frame::encode_prefix(&json!({"version":1,"type":"frame"}), 2).unwrap();
        let send = async {
            tokio::time::sleep(Duration::from_secs(30)).await;
            write.write_all(&prefix[..1]).await.unwrap();
            tokio::time::sleep(Duration::from_secs(10)).await;
            write.write_all(&prefix[1..]).await.unwrap();
            write.write_all(b"a").await.unwrap();
            tokio::time::sleep(Duration::from_secs(6)).await;
            write.write_all(b"b").await.unwrap();
        };
        let start = tokio::time::Instant::now();
        let receive = async {
            assert_eq!(
                read_message(&mut input, true).await.unwrap_err(),
                "远端消息超时。"
            );
            assert_eq!(start.elapsed().as_secs(), 45);
        };
        tokio::join!(send, receive);
    }

    #[test]
    fn ipc_rejects_empty_oversized_invalid_and_conflicting_video() {
        for data in [
            json!(null),
            json!(""),
            json!("!!!!"),
            json!("A".repeat(MAX_LINE + 4)),
        ] {
            assert!(
                encode_ipc_message(LocalMessage::Json(json!({"type":"frame","data":data})))
                    .is_err()
            );
        }
        for payload in [vec![], vec![0; LOCAL_BINARY_FRAME_MAX_PAYLOAD + 1]] {
            assert!(encode_ipc_message(LocalMessage::BinaryFrame {
                meta: json!({"type":"frame"}),
                payload
            })
            .is_err());
        }
        assert!(encode_ipc_message(LocalMessage::BinaryFrame {
            meta: json!({"type":"frame","data":"AA=="}),
            payload: vec![0],
        })
        .is_err());
    }

    #[tokio::test]
    async fn blocking_management_calls_reuse_the_runtime_with_and_without_hello() {
        let dir = tempfile::tempdir().unwrap();
        paneferry_platform::storage::private_directory(dir.path()).unwrap();
        let route = dir.path().join("control.sock");
        let listener = paneferry_platform::ipc::bind(&route).unwrap();
        for hello in [true, false] {
            let path = route.clone();
            let client =
                tokio::task::spawn_blocking(move || exchange(&path, json!({"op":"status"}), hello));
            let (stream, _) = listener.accept().await.unwrap();
            let (input, mut output) = stream.into_split();
            let mut input = BufReader::new(input);
            if hello {
                let msg = read(&mut input).await.unwrap();
                assert_eq!(msg, json!({"type":"hello","version":1}));
                write(&mut output, &msg).await.unwrap();
            }
            assert_eq!(read(&mut input).await.unwrap(), json!({"op":"status"}));
            write(&mut output, &json!({"ok":true})).await.unwrap();
            assert_eq!(client.await.unwrap().unwrap(), json!({"ok":true}));
        }
    }
}
