use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use paneferry_protocol::{
    local_frame, LOCAL_BINARY_FRAME_HEADER_LEN, LOCAL_BINARY_FRAME_MAGIC,
    LOCAL_BINARY_FRAME_MAX_META, LOCAL_BINARY_FRAME_MAX_PAYLOAD,
};
use serde_json::Value;
use std::{sync::OnceLock, time::Duration};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt,
};
pub const MAX: usize = 16 * 1024 * 1024;
const MESSAGE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug)]
pub enum LocalMessage {
    Json(Value),
    BinaryFrame {
        meta: Value,
        payload: Vec<u8>,
    },
    /// Raw Opus from a negotiated QUIC DATAGRAM. Never a local IPC record.
    BinaryAudio {
        sequence: u64,
        timestamp_ms: u64,
        payload: Vec<u8>,
    },
}

impl LocalMessage {
    /// Adapt raw Opus for RWP/1 consumers that still expect JSON audio.
    pub fn into_audio_json(self) -> Option<Value> {
        match self {
            Self::Json(value) => Some(value),
            Self::BinaryAudio {
                sequence,
                timestamp_ms,
                payload,
            } => Some(serde_json::json!({
                "version":1, "type":"audio.frame", "sequence":sequence,
                "timestamp_ms":timestamp_ms, "data":STANDARD.encode(payload)
            })),
            Self::BinaryFrame { .. } => None,
        }
    }
}

/// The first byte may arrive after an arbitrary idle period. Keep one deadline
/// across the entire line or header, metadata and payload, including slow reads.
pub async fn read_local<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    binary_active: bool,
) -> Result<LocalMessage> {
    let first = *reader
        .fill_buf()
        .await?
        .first()
        .context("connection closed")?;
    tokio::time::timeout(MESSAGE_TIMEOUT, async {
        if first != LOCAL_BINARY_FRAME_MAGIC[0] {
            return Ok(LocalMessage::Json(line_limit(reader, MAX).await?));
        }
        ensure!(binary_active, "local binary frame not negotiated");
        let mut header = [0; LOCAL_BINARY_FRAME_HEADER_LEN];
        reader.read_exact(&mut header).await?;
        let (meta_len, payload_len) = local_frame::decode_header(&header)?;
        let mut bytes = vec![0; meta_len];
        reader.read_exact(&mut bytes).await?;
        let meta = local_frame::parse_metadata(&bytes)?;
        let mut payload = vec![0; payload_len];
        reader.read_exact(&mut payload).await?;
        Ok(LocalMessage::BinaryFrame { meta, payload })
    })
    .await?
}

pub async fn write_local_binary_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    meta: &Value,
    payload: &[u8],
) -> Result<()> {
    let prefix = local_frame::encode_prefix(meta, payload.len())?;
    writer.write_all(&prefix).await?;
    writer.write_all(payload).await?;
    writer.flush().await?;
    Ok(())
}

pub async fn line<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Value> {
    line_limit(reader, MAX).await
}
/// Publishers only accept small controls; video compatibility bridges use MAX.
pub async fn line_limit<R: AsyncBufRead + Unpin>(reader: &mut R, limit: usize) -> Result<Value> {
    ensure!(limit > 0 && limit <= MAX, "invalid message limit");
    let mut bytes = Vec::new();
    loop {
        let buf = reader.fill_buf().await?;
        ensure!(!buf.is_empty(), "connection closed");
        let n = buf
            .iter()
            .position(|c| *c == b'\n')
            .map_or(buf.len(), |n| n + 1);
        ensure!(bytes.len() + n <= limit, "message too large");
        let done = buf[n - 1] == b'\n';
        bytes.extend_from_slice(&buf[..n]);
        reader.consume(n);
        if done {
            return Ok(serde_json::from_slice(&bytes)?);
        }
    }
}
pub async fn json<W: AsyncWrite + Unpin>(writer: &mut W, value: &Value) -> Result<()> {
    let mut bytes = serde_json::to_vec(value)?;
    ensure!(bytes.len() < MAX, "message too large");
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}
const HEADER: usize = 16;
const MAX_FRAME: usize = 12 * 1024 * 1024;

fn frame_key(value: &Value) -> &'static str {
    if value["codec"] == "h264" {
        "data"
    } else {
        "png"
    }
}

// A skipped frame must still be a valid local message. Check the alphabet in
// place and let STANDARD check only the final quartet (padding and unused bits).
pub(crate) fn validate_skipped_frame(value: &Value) -> Result<()> {
    let data = value
        .get(frame_key(value))
        .ok_or_else(|| anyhow::anyhow!("missing frame"))?
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("invalid frame"))?
        .as_bytes();
    ensure!(data.len() % 4 == 0, "invalid frame");
    ensure!(data.len() / 4 * 3 <= MAX_FRAME, "frame too large");
    if !data.is_empty() {
        let (body, tail) = data.split_at(data.len() - 4);
        ensure!(
            body.iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/')),
            "invalid frame"
        );
        STANDARD.decode_slice(tail, &mut [0; 3])?;
    }
    Ok(())
}

/// RWN/2: u32 JSON length, u32 binary length, u64 control watermark,
/// JSON metadata, binary H.264/PNG payload. All integers are big endian.
#[derive(Debug)]
pub struct Packet {
    value: Value,
    payload: Vec<u8>,
    barrier: u64,
    // Inbound packets are normally restored directly, without serializing JSON.
    prefix: OnceLock<Vec<u8>>,
    // Receiver-local QUIC stream identity; never serialized or supplied by peers.
    pub(crate) media_stream: Option<u64>,
    reservation: Option<tokio::sync::OwnedSemaphorePermit>,
    peer_reservation: Option<tokio::sync::OwnedSemaphorePermit>,
}
impl Packet {
    pub fn new(mut value: Value, barrier: u64) -> Result<Self> {
        let mut payload = Vec::new();
        if value["type"] == "frame" {
            let key = frame_key(&value);
            let encoded = value
                .as_object_mut()
                .and_then(|o| o.remove(key))
                .ok_or_else(|| anyhow::anyhow!("missing frame"))?;
            payload = STANDARD.decode(
                encoded
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("invalid frame"))?,
            )?;
            ensure!(payload.len() <= MAX_FRAME, "frame too large");
        }
        Ok(Self::from_parts(value, payload, barrier))
    }

    pub fn from_binary(meta: Value, payload: Vec<u8>, barrier: u64) -> Result<Self> {
        local_frame::validate_metadata(&meta)?;
        ensure!(
            (1..=LOCAL_BINARY_FRAME_MAX_PAYLOAD).contains(&payload.len()),
            "invalid local frame payload length"
        );
        let packet = Self::from_parts(meta, payload, barrier);
        ensure!(
            packet.prefix().len() - HEADER <= LOCAL_BINARY_FRAME_MAX_META,
            "local frame metadata too large"
        );
        Ok(packet)
    }

    fn from_parts(value: Value, payload: Vec<u8>, barrier: u64) -> Self {
        Self {
            value,
            payload,
            barrier,
            prefix: OnceLock::new(),
            media_stream: None,
            reservation: None,
            peer_reservation: None,
        }
    }
    pub async fn reserve(&mut self) -> Result<()> {
        if self.reservation.is_none() {
            self.reservation = Some(budget(self.bytes(), false, None).await?.0);
        }
        Ok(())
    }
    pub fn try_reserve(&mut self, peer: &std::sync::Arc<tokio::sync::Semaphore>) -> bool {
        let bytes = self.bytes() as u32;
        let Ok(global) = budget_pool(false).try_acquire_many_owned(bytes) else {
            return false;
        };
        let Ok(local) = peer.clone().try_acquire_many_owned(bytes) else {
            return false;
        };
        self.reservation = Some(global);
        self.peer_reservation = Some(local);
        true
    }
    /// Keep both inbound reservations until delivery, then move the access
    /// unit straight to the in-process decoder without a compatibility copy.
    pub(crate) fn into_local(self) -> Result<LocalMessage> {
        if self.value["type"] != "frame" {
            return Ok(LocalMessage::Json(self.value));
        }
        local_frame::validate_metadata(&self.value)?;
        ensure!(
            !self.payload.is_empty() && self.prefix().len() - HEADER <= LOCAL_BINARY_FRAME_MAX_META,
            "invalid binary frame"
        );
        Ok(LocalMessage::BinaryFrame {
            meta: self.value,
            payload: self.payload,
        })
    }
    pub fn restore(mut self) -> Value {
        if self.value["type"] == "frame" {
            let key = frame_key(&self.value);
            self.value[key] = Value::String(STANDARD.encode(self.payload));
        }
        self.value
    }
    pub fn value(&self) -> &Value {
        &self.value
    }
    pub fn value_mut(&mut self) -> &mut Value {
        self.prefix.take();
        &mut self.value
    }
    pub fn into_value(self) -> Value {
        self.value
    }
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }
    pub fn barrier(&self) -> u64 {
        self.barrier
    }

    fn prefix(&self) -> &[u8] {
        self.prefix.get_or_init(|| {
            let mut bytes = Vec::with_capacity(256);
            bytes.resize(HEADER, 0);
            serde_json::to_writer(&mut bytes, &self.value).expect("serialize JSON value to Vec");
            let meta = bytes.len() - HEADER;
            bytes[..4].copy_from_slice(&(meta as u32).to_be_bytes());
            bytes[4..8].copy_from_slice(&(self.payload.len() as u32).to_be_bytes());
            bytes[8..HEADER].copy_from_slice(&self.barrier.to_be_bytes());
            bytes
        })
    }
    pub async fn write<W: AsyncWrite + Unpin>(&self, writer: &mut W) -> Result<()> {
        ensure!(self.bytes() <= MAX, "packet too large");
        writer.write_all(self.prefix()).await?;
        writer.write_all(&self.payload).await?;
        writer.flush().await?;
        Ok(())
    }
    pub async fn read<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Self> {
        Self::read_optional(reader)
            .await?
            .ok_or_else(|| anyhow::anyhow!("connection closed"))
    }
    pub async fn read_optional<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Option<Self>> {
        Self::read_bounded(reader, MAX, MAX_FRAME, true, false, None).await
    }
    /// Before authentication (and for stream headers), never allocate from the
    /// media pool or accept a frame-sized metadata/body declaration.
    pub async fn read_header<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Self> {
        Self::read_bounded(reader, 8192, 0, false, true, None)
            .await?
            .ok_or_else(|| anyhow::anyhow!("connection closed"))
    }
    pub async fn read_media<R: AsyncRead + Unpin>(
        reader: &mut R,
        peer: &std::sync::Arc<tokio::sync::Semaphore>,
    ) -> Result<Option<Self>> {
        Self::read_bounded(reader, MAX, MAX_FRAME, true, false, Some(peer)).await
    }
    pub async fn read_control<R: AsyncRead + Unpin>(
        reader: &mut R,
        peer: &std::sync::Arc<tokio::sync::Semaphore>,
    ) -> Result<Self> {
        Self::read_bounded(reader, MAX, 0, true, true, Some(peer))
            .await?
            .ok_or_else(|| anyhow::anyhow!("connection closed"))
    }
    pub(crate) async fn read_query<R: AsyncRead + Unpin>(
        reader: &mut R,
        peer: &std::sync::Arc<tokio::sync::Semaphore>,
    ) -> Result<Option<Self>> {
        Self::read_bounded(reader, 64 * 1024, 0, true, true, Some(peer)).await
    }
    async fn read_bounded<R: AsyncRead + Unpin>(
        reader: &mut R,
        limit: usize,
        binary_limit: usize,
        reserve: bool,
        control: bool,
        peer: Option<&std::sync::Arc<tokio::sync::Semaphore>>,
    ) -> Result<Option<Self>> {
        let mut header = [0u8; HEADER];
        if reader.read(&mut header[..1]).await? == 0 {
            return Ok(None);
        }
        // Idle streams are valid. Once a packet begins, partial progress cannot
        // extend its absolute completion deadline indefinitely.
        tokio::time::timeout(MESSAGE_TIMEOUT, async {
            reader.read_exact(&mut header[1..]).await?;
            let meta = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
            let binary = u32::from_be_bytes(header[4..8].try_into().unwrap()) as usize;
            ensure!(
                meta > 0 && meta <= limit && binary <= binary_limit && meta + binary <= limit,
                "packet too large"
            );
            let barrier = u64::from_be_bytes(header[8..].try_into().unwrap());
            let (reservation, peer_reservation) = if reserve {
                let (global, local) = budget(meta + binary, control, peer).await?;
                (Some(global), local)
            } else {
                (None, None)
            };
            let mut bytes = vec![0; meta];
            reader.read_exact(&mut bytes).await?;
            let value: Value = serde_json::from_slice(&bytes)?;
            ensure!(value.is_object(), "invalid packet");
            ensure!(
                binary == 0 || value["type"] == "frame",
                "unexpected binary payload"
            );
            let mut payload = vec![0; binary];
            reader.read_exact(&mut payload).await?;
            Ok(Some(Self {
                value,
                payload,
                barrier,
                prefix: OnceLock::new(),
                media_stream: None,
                reservation,
                peer_reservation,
            }))
        })
        .await?
    }
    pub fn bytes(&self) -> usize {
        self.payload.len() + self.prefix().len() - HEADER
    }
}

fn budget_pool(control: bool) -> std::sync::Arc<tokio::sync::Semaphore> {
    static MEDIA: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
        std::sync::OnceLock::new();
    static CONTROL: std::sync::OnceLock<std::sync::Arc<tokio::sync::Semaphore>> =
        std::sync::OnceLock::new();
    let (pool, size) = if control {
        (&CONTROL, 32 * 1024 * 1024)
    } else {
        (&MEDIA, 128 * 1024 * 1024)
    };
    pool.get_or_init(|| std::sync::Arc::new(tokio::sync::Semaphore::new(size)))
        .clone()
}
async fn budget(
    bytes: usize,
    control: bool,
    peer: Option<&std::sync::Arc<tokio::sync::Semaphore>>,
) -> Result<(
    tokio::sync::OwnedSemaphorePermit,
    Option<tokio::sync::OwnedSemaphorePermit>,
)> {
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        // Per-device quota first: a busy device must not hold global permits
        // while it waits for its own packets to drain.
        let local = match peer {
            Some(peer) => Some(peer.clone().acquire_many_owned(bytes as u32).await?),
            None => None,
        };
        Ok((
            budget_pool(control)
                .acquire_many_owned(bytes as u32)
                .await?,
            local,
        ))
    })
    .await?
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn fragmented_local_stream_keeps_json_boundaries_and_moves_payload_into_rwn2() {
        let meta = json!({"version":1,"type":"frame","codec":"h264","seq":17,"key_frame":true});
        let data = b"\0PFB\n\xff{}\n";
        let control = json!({"version":1,"type":"video.ready"});
        let mut wire = Vec::new();
        json(&mut wire, &control).await.unwrap();
        local_frame::write_local_binary_frame(&mut wire, &meta, data).unwrap();
        write_local_binary_frame(&mut wire, &meta, data)
            .await
            .unwrap();
        json(&mut wire, &control).await.unwrap();

        let mut reader = BufReader::with_capacity(1, wire.as_slice());
        assert!(matches!(read_local(&mut reader, false).await.unwrap(),
            LocalMessage::Json(v) if v == control));
        for _ in 0..2 {
            let LocalMessage::BinaryFrame {
                meta: received,
                payload,
            } = read_local(&mut reader, true).await.unwrap()
            else {
                panic!("expected binary frame")
            };
            assert_eq!(received, meta);
            assert_eq!(payload, data);
            let original = payload.as_ptr();
            let packet = Packet::from_binary(received, payload, 9).unwrap();
            assert_eq!(packet.payload().as_ptr(), original);
            let mut rwn = Vec::new();
            packet.write(&mut rwn).await.unwrap();
            let packet = Packet::read(&mut rwn.as_slice()).await.unwrap();
            assert_eq!(packet.value(), &meta);
            assert_eq!(packet.payload(), data);
            assert_eq!(packet.barrier(), 9);
        }
        assert!(matches!(read_local(&mut reader, true).await.unwrap(),
            LocalMessage::Json(v) if v == control));
    }

    #[tokio::test]
    async fn local_reader_rejects_unnegotiated_or_invalid_frames_before_reading_body() {
        assert!(read_local(&mut &b"\0"[..], false)
            .await
            .unwrap_err()
            .to_string()
            .contains("not negotiated"));
        for (magic, m, p) in [
            (b"\0BAD", 1u32, 1u32),
            (b"\0PFB", 0, 1),
            (b"\0PFB", 1, 0),
            (b"\0PFB", 65_537, 1),
            (b"\0PFB", 1, 12 * 1024 * 1024 + 1),
            (b"\0PFB", u32::MAX, u32::MAX),
        ] {
            let mut header = magic.to_vec();
            header.extend(m.to_be_bytes());
            header.extend(p.to_be_bytes());
            let err = read_local(&mut header.as_slice(), true).await.unwrap_err();
            assert!(err.to_string().contains("invalid local frame"), "{err}");
        }
        for meta in [
            b"{".as_slice(),
            b"[]",
            b"\xff",
            br#"{"version":1,"type":"hello"}"#,
            br#"{"version":1,"type":"frame","png":null}"#,
            br#"{"version":1,"type":"frame","data":"AA=="}"#,
        ] {
            let mut wire = local_frame::encode_header(meta.len(), LOCAL_BINARY_FRAME_MAX_PAYLOAD)
                .unwrap()
                .to_vec();
            wire.extend(meta);
            let err = read_local(&mut wire.as_slice(), true).await.unwrap_err();
            assert!(
                !err.is::<std::io::Error>(),
                "reader waited for a payload: {err}"
            );
        }
        let meta = json!({"version":1,"type":"frame","codec":"h264"});
        assert!(Packet::from_binary(meta.clone(), Vec::new(), 0).is_err());
        let mut wire = Vec::new();
        write_local_binary_frame(&mut wire, &meta, b"\x01")
            .await
            .unwrap();
        wire.pop();
        assert!(read_local(&mut wire.as_slice(), true).await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn local_deadline_spans_header_metadata_and_payload_but_excludes_idle_time() {
        let meta = json!({"version":1,"type":"frame","codec":"h264"});
        let prefix = local_frame::encode_prefix(&meta, 10).unwrap();
        for partial in [b"{\"version\":1".as_slice(), &prefix[..12], &prefix[..]] {
            let (mut write, read) = tokio::io::duplex(256);
            let task =
                tokio::spawn(async move { read_local(&mut BufReader::new(read), true).await });
            tokio::task::yield_now().await;
            tokio::time::advance(Duration::from_secs(60)).await;
            assert!(!task.is_finished());
            write.write_all(&partial[..1]).await.unwrap();
            tokio::task::yield_now().await;
            tokio::time::advance(Duration::from_secs(10)).await;
            assert!(!task.is_finished());
            write.write_all(&partial[1..]).await.unwrap();
            let error = tokio::time::timeout(Duration::from_secs(6), task)
                .await
                .expect("progress must not extend the deadline")
                .unwrap()
                .unwrap_err();
            assert!(error.is::<tokio::time::error::Elapsed>());
        }
    }

    #[tokio::test]
    async fn control_and_media_have_independent_budgets() {
        assert!(!std::sync::Arc::ptr_eq(
            &budget_pool(false),
            &budget_pool(true)
        ));
        let peer = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
        let mut packet = Packet::new(
            serde_json::json!({"type":"frame","codec":"h264","data":"YQ=="}),
            0,
        )
        .unwrap();
        assert!(!packet.try_reserve(&peer));
        let control = std::sync::Arc::new(tokio::sync::Semaphore::new(1024));
        assert!(budget(32, true, Some(&control)).await.is_ok());
        assert_eq!(control.available_permits(), 1024);
    }
    #[tokio::test]
    async fn handshake_rejects_large_or_binary_headers_before_reading_a_body() {
        for (meta, binary) in [(8193u32, 0u32), (32, 1), (16 * 1024 * 1024, 0)] {
            let mut header = Vec::new();
            header.extend(meta.to_be_bytes());
            header.extend(binary.to_be_bytes());
            header.extend(0u64.to_be_bytes());
            assert!(Packet::read_header(&mut header.as_slice())
                .await
                .unwrap_err()
                .to_string()
                .contains("packet too large"));
        }
        let mut bytes = Vec::new();
        Packet::new(serde_json::json!({"op":"auth","device_id":"test"}), 0)
            .unwrap()
            .write(&mut bytes)
            .await
            .unwrap();
        assert_eq!(
            Packet::read_header(&mut bytes.as_slice())
                .await
                .unwrap()
                .value["op"],
            "auth"
        );
    }
    #[tokio::test(start_paused = true)]
    async fn packet_deadline_starts_with_first_byte_but_idle_is_not_eof() {
        let (mut writer, mut reader) = tokio::io::duplex(32);
        let task = tokio::spawn(async move { Packet::read_optional(&mut reader).await });
        tokio::time::advance(std::time::Duration::from_secs(60)).await;
        assert!(!task.is_finished());
        writer.write_all(&[0]).await.unwrap();
        tokio::task::yield_now().await;
        tokio::time::advance(std::time::Duration::from_secs(16)).await;
        assert!(task.await.unwrap().is_err());
        assert!(Packet::read_optional(&mut &b""[..])
            .await
            .unwrap()
            .is_none());
    }
    #[tokio::test]
    async fn publisher_control_limit_rejects_large_partial_lines() {
        let data = vec![b'a'; 65 * 1024];
        let mut read = tokio::io::BufReader::new(data.as_slice());
        assert!(line_limit(&mut read, 64 * 1024).await.is_err());
        let mut read = tokio::io::BufReader::new(&b"{\"type\":\"hello\"}\n"[..]);
        assert_eq!(line_limit(&mut read, 64).await.unwrap()["type"], "hello");
    }
    #[tokio::test]
    async fn cached_prefix_matches_rwn2_and_quota_excludes_header() {
        let mut packet = Packet::new(
            serde_json::json!({"type":"frame","codec":"h264","data":"AAECAw==","seq":55}),
            0x0102030405060708,
        )
        .unwrap();
        let meta = serde_json::to_vec(packet.value()).unwrap();
        assert_eq!(packet.bytes(), meta.len() + 4);
        let cached = packet.prefix().as_ptr();
        let mut wire = Vec::new();
        packet.write(&mut wire).await.unwrap();
        assert_eq!(packet.prefix().as_ptr(), cached);
        assert_eq!(&wire[..4], &(meta.len() as u32).to_be_bytes());
        assert_eq!(&wire[4..16], &[0, 0, 0, 4, 1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(&wire[16..16 + meta.len()], meta);
        assert_eq!(&wire[16 + meta.len()..], &[0, 1, 2, 3]);
        packet.value_mut()["seq"] = serde_json::json!(1234);
        wire.clear();
        packet.write(&mut wire).await.unwrap();
        assert_eq!(wire.len(), HEADER + packet.bytes());
        assert_eq!(
            Packet::read(&mut wire.as_slice()).await.unwrap().value()["seq"],
            1234
        );
    }

    #[tokio::test]
    async fn binary_frame_roundtrip_and_oversize_before_allocation() {
        let packet = Packet::new(
            serde_json::json!({"type":"frame","codec":"h264","data":"AAECAw==","seq":55}),
            9,
        )
        .unwrap();
        let mut wire = Vec::new();
        packet.write(&mut wire).await.unwrap();
        let packet = Packet::read(&mut wire.as_slice()).await.unwrap();
        assert_eq!(packet.barrier, 9);
        assert_eq!(packet.restore()["data"], "AAECAw==");
        let mut hostile: &[u8] = &[255; HEADER];
        assert!(Packet::read(&mut hostile).await.is_err());
    }
}
