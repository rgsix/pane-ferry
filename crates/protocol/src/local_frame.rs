//! Negotiated RWP/1 framing for a single local connection. RWN/2 has its own
//! header and control watermark. Neither is part of this format.
use anyhow::{ensure, Result};
use serde::de::{self, Deserializer, MapAccess, Visitor};
use serde_json::{Map, Value};
use std::io::{self, Write};

pub const LOCAL_BINARY_FRAME_CAPABILITY: &str = "local.binary_frame.v1";
pub const LOCAL_BINARY_FRAME_ENABLE: &str = "local.binary_frame.enable";
pub const LOCAL_BINARY_FRAME_READY: &str = "local.binary_frame.ready";
pub const LOCAL_BINARY_FRAME_MAGIC: [u8; 4] = *b"\0PFB";
pub const LOCAL_BINARY_FRAME_HEADER_LEN: usize = 12;
pub const LOCAL_BINARY_FRAME_MAX_META: usize = 65_536;
pub const LOCAL_BINARY_FRAME_MAX_PAYLOAD: usize = 12 * 1024 * 1024;

fn check_lengths(meta_len: usize, payload_len: usize) -> Result<()> {
    ensure!(
        (1..=LOCAL_BINARY_FRAME_MAX_META).contains(&meta_len),
        "invalid local frame metadata length"
    );
    ensure!(
        (1..=LOCAL_BINARY_FRAME_MAX_PAYLOAD).contains(&payload_len),
        "invalid local frame payload length"
    );
    Ok(())
}

pub fn encode_header(
    meta_len: usize,
    payload_len: usize,
) -> Result<[u8; LOCAL_BINARY_FRAME_HEADER_LEN]> {
    check_lengths(meta_len, payload_len)?;
    let mut header = [0; LOCAL_BINARY_FRAME_HEADER_LEN];
    header[..4].copy_from_slice(&LOCAL_BINARY_FRAME_MAGIC);
    header[4..8].copy_from_slice(&(meta_len as u32).to_be_bytes());
    header[8..].copy_from_slice(&(payload_len as u32).to_be_bytes());
    Ok(header)
}

/// Check both lengths before allocating either buffer.
pub fn decode_header(header: &[u8; LOCAL_BINARY_FRAME_HEADER_LEN]) -> Result<(usize, usize)> {
    ensure!(
        header[..4] == LOCAL_BINARY_FRAME_MAGIC,
        "invalid local frame magic"
    );
    let meta_len = u32::from_be_bytes(header[4..8].try_into().unwrap()) as usize;
    let payload_len = u32::from_be_bytes(header[8..].try_into().unwrap()) as usize;
    check_lengths(meta_len, payload_len)?;
    Ok((meta_len, payload_len))
}

/// Keep codec and window metadata intact for the usual RWP/1 validators.
pub fn validate_metadata(meta: &Value) -> Result<()> {
    ensure!(
        meta.is_object() && meta["version"] == 1 && meta["type"] == "frame",
        "invalid local frame metadata"
    );
    ensure!(
        meta.get("data").is_none() && meta.get("png").is_none(),
        "conflicting local frame payload"
    );
    Ok(())
}

pub fn parse_metadata(bytes: &[u8]) -> Result<Value> {
    // Value's default map deserializer silently overwrites duplicate fields.
    struct Metadata;
    impl<'de> Visitor<'de> for Metadata {
        type Value = Value;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("a local frame metadata object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut input: A) -> Result<Value, A::Error> {
            let mut map = Map::new();
            while let Some(key) = input.next_key::<String>()? {
                if map.insert(key, input.next_value()?).is_some() {
                    return Err(de::Error::custom("duplicate local frame field"));
                }
            }
            Ok(Value::Object(map))
        }
    }
    ensure!(
        (1..=LOCAL_BINARY_FRAME_MAX_META).contains(&bytes.len()),
        "invalid local frame metadata length"
    );
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let meta = deserializer.deserialize_map(Metadata)?;
    deserializer.end()?;
    validate_metadata(&meta)?;
    Ok(meta)
}

/// Serialize only the header and metadata. Bound the scratch buffer even for
/// metadata coming from a transport with a larger maximum packet size.
pub fn encode_prefix(meta: &Value, payload_len: usize) -> Result<Vec<u8>> {
    struct Prefix(Vec<u8>);
    impl Write for Prefix {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.0.len() + bytes.len()
                > LOCAL_BINARY_FRAME_HEADER_LEN + LOCAL_BINARY_FRAME_MAX_META
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "local frame metadata too large",
                ));
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    validate_metadata(meta)?;
    let mut prefix = Prefix(Vec::with_capacity(256));
    prefix.0.resize(LOCAL_BINARY_FRAME_HEADER_LEN, 0);
    serde_json::to_writer(&mut prefix, meta)?;
    let header = encode_header(prefix.0.len() - LOCAL_BINARY_FRAME_HEADER_LEN, payload_len)?;
    prefix.0[..LOCAL_BINARY_FRAME_HEADER_LEN].copy_from_slice(&header);
    Ok(prefix.0)
}

/// Write one complete local frame without appending a newline or copying the payload.
pub fn write_local_binary_frame<W: Write + ?Sized>(
    writer: &mut W,
    meta: &Value,
    payload: &[u8],
) -> Result<()> {
    writer.write_all(&encode_prefix(meta, payload.len())?)?;
    writer.write_all(payload)?;
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn header_is_big_endian_and_limits_are_inclusive() {
        let header = encode_header(0x1234, 0x56789a).unwrap();
        assert_eq!(header, *b"\0PFB\0\0\x12\x34\0\x56\x78\x9a");
        for lengths in [(1, 1), (65_536, 12 * 1024 * 1024)] {
            let header = encode_header(lengths.0, lengths.1).unwrap();
            assert_eq!(decode_header(&header).unwrap(), lengths);
        }
    }

    #[test]
    fn rejects_invalid_lengths_before_integer_conversion_or_allocation() {
        for (meta, payload) in [
            (0, 1),
            (1, 0),
            (65_537, 1),
            (1, 12 * 1024 * 1024 + 1),
            (usize::MAX, 1),
            (1, usize::MAX),
        ] {
            assert!(encode_header(meta, payload).is_err());
            let mut header = encode_header(1, 1).unwrap();
            header[4..8].copy_from_slice(&(meta as u32).to_be_bytes());
            header[8..].copy_from_slice(&(payload as u32).to_be_bytes());
            assert!(decode_header(&header).is_err());
        }
        let mut header = encode_header(1, 1).unwrap();
        for i in 0..4 {
            header[i] ^= 1;
            assert!(decode_header(&header).is_err());
            header[i] ^= 1;
        }
    }

    #[test]
    fn sync_writer_preserves_metadata_and_exact_binary_boundaries() {
        let meta = json!({"version":1,"type":"frame","codec":"h264","window_id":4,
            "geometry_revision":3,"width":32,"height":24,"encoded_width":32,"encoded_height":24,
            "stream_id":8,"key_frame":true,"seq":1,"color":{"mode":"compatible"}});
        let payload = b"\0\n\xff{\0PFB";
        let mut wire = Vec::new();
        write_local_binary_frame(&mut wire, &meta, payload).unwrap();
        let (m, p) = decode_header(wire[..12].try_into().unwrap()).unwrap();
        assert_eq!(parse_metadata(&wire[12..12 + m]).unwrap(), meta);
        assert_eq!(p, payload.len());
        assert_eq!(&wire[12 + m..], payload);
    }

    #[test]
    fn rejects_malformed_ambiguous_or_oversized_metadata_before_writing() {
        for bytes in [
            b"\xff".as_slice(),
            b"{",
            b"null",
            b"[]",
            b"{}",
            br#"{"version":2,"type":"frame"}"#,
            br#"{"version":1,"type":"hello"}"#,
            br#"{"version":1,"type":"hello","type":"frame"}"#,
            br#"{"version":1,"type":"frame","data":null}"#,
            br#"{"version":1,"type":"frame","png":""}"#,
            br#"{"version":1,"type":"frame","data":"","data":""}"#,
            br#"{"version":1,"type":"frame"}{}"#,
        ] {
            assert!(parse_metadata(bytes).is_err());
        }
        for meta in [
            json!({"version":1,"type":"frame","data":"AA=="}),
            json!({"version":1,"type":"frame","png":null}),
            json!({"version":1,"type":"frame","x":"x".repeat(LOCAL_BINARY_FRAME_MAX_META)}),
        ] {
            let mut wire = Vec::new();
            assert!(write_local_binary_frame(&mut wire, &meta, b"x").is_err());
            assert!(wire.is_empty());
        }
    }
}
