//! RFC 9221 audio for one RWP route. Control never uses this framing.
use crate::framing::LocalMessage;
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use quinn::{Connection, SendDatagramError};
use serde_json::Value;

const VERSION: u8 = 1;
const HEADER: usize = 33;
const MAX_OPUS: usize = 1275;

#[derive(Debug)]
pub(super) struct AudioDatagram {
    pub sequence: u64,
    pub timestamp_ms: u64,
    pub payload: Vec<u8>,
}

impl AudioDatagram {
    pub fn supported(connection: &Connection) -> bool {
        connection.max_datagram_size().is_some_and(|n| n >= 1200)
    }

    fn encode(channel: [u8; 16], value: &Value) -> Result<Vec<u8>> {
        let sequence = value["sequence"]
            .as_u64()
            .filter(|s| *s > 0)
            .context("invalid audio sequence")?;
        let timestamp = value["timestamp_ms"]
            .as_u64()
            .context("invalid audio timestamp")?;
        let data = value["data"].as_str().context("invalid Opus data")?;
        ensure!(
            data.len() <= MAX_OPUS.div_ceil(3) * 4,
            "oversized Opus packet"
        );
        let mut bytes = Vec::with_capacity(HEADER + data.len().div_ceil(4) * 3);
        bytes.push(VERSION);
        bytes.extend_from_slice(&channel);
        bytes.extend_from_slice(&sequence.to_be_bytes());
        bytes.extend_from_slice(&timestamp.to_be_bytes());
        STANDARD.decode_vec(data, &mut bytes)?;
        ensure!(
            (1..=MAX_OPUS).contains(&(bytes.len() - HEADER)),
            "invalid Opus length"
        );
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Option<([u8; 16], Self)> {
        if !(HEADER + 1..=HEADER + MAX_OPUS).contains(&bytes.len()) || bytes[0] != VERSION {
            return None;
        }
        let channel = bytes[1..17].try_into().ok()?;
        let sequence = u64::from_be_bytes(bytes[17..25].try_into().ok()?);
        if sequence == 0 {
            return None;
        }
        let timestamp_ms = u64::from_be_bytes(bytes[25..HEADER].try_into().ok()?);
        Some((
            channel,
            Self {
                sequence,
                timestamp_ms,
                payload: bytes[HEADER..].to_vec(),
            },
        ))
    }

    /// False leaves the original JSON intact for reliable delivery. The path
    /// MTU can change even between the size check and send_datagram.
    pub fn send(connection: &Connection, channel: [u8; 16], value: &Value) -> Result<bool> {
        let bytes = Self::encode(channel, value)?;
        if connection
            .max_datagram_size()
            .is_none_or(|max| bytes.len() > max)
        {
            return Ok(false);
        }
        match connection.send_datagram(bytes.into()) {
            Ok(()) => Ok(true),
            Err(
                SendDatagramError::TooLarge
                | SendDatagramError::Disabled
                | SendDatagramError::UnsupportedByPeer,
            ) => Ok(false),
            Err(SendDatagramError::ConnectionLost(error)) => Err(error.into()),
        }
    }

    pub fn into_local(self) -> LocalMessage {
        LocalMessage::BinaryAudio {
            sequence: self.sequence,
            timestamp_ms: self.timestamp_ms,
            payload: self.payload,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn wire_layout_and_size_bounds() -> Result<()> {
        let channel = uuid::Uuid::new_v4().into_bytes();
        for len in [1, 80, 200, MAX_OPUS] {
            let payload = vec![0xab; len];
            let frame = json!({"sequence":0x0102030405060708_u64, "timestamp_ms":u64::MAX - 1,
                "data":STANDARD.encode(&payload)});
            let bytes = AudioDatagram::encode(channel, &frame)?;
            assert_eq!(bytes.len(), 33 + len);
            assert_eq!(bytes[0], 1);
            assert_eq!(&bytes[1..17], &channel);
            assert_eq!(&bytes[17..25], &[1, 2, 3, 4, 5, 6, 7, 8]);
            assert_eq!(&bytes[25..33], &(u64::MAX - 1).to_be_bytes());
            assert_eq!(&bytes[33..], &payload);
            let (id, decoded) = AudioDatagram::decode(&bytes).unwrap();
            assert_eq!(id, channel);
            assert_eq!(decoded.sequence, 0x0102030405060708);
            assert_eq!(decoded.timestamp_ms, u64::MAX - 1);
            assert_eq!(decoded.payload, payload);
        }
        Ok(())
    }

    #[test]
    fn malformed_audio_is_rejected() {
        let frame = json!({"sequence":1,"timestamp_ms":0,"data":"YQ=="});
        for (field, invalid) in [
            ("sequence", json!(0)),
            ("sequence", json!(-1)),
            ("sequence", json!(1.0)),
            ("timestamp_ms", json!(null)),
            ("timestamp_ms", json!(-1)),
            ("timestamp_ms", json!("1")),
            ("data", json!("")),
            ("data", json!("!")),
            ("data", json!(false)),
            ("data", json!(STANDARD.encode([0; MAX_OPUS + 1]))),
        ] {
            let mut bad = frame.clone();
            bad[field] = invalid;
            assert!(AudioDatagram::encode([0; 16], &bad).is_err());
        }
        let mut bytes = AudioDatagram::encode([0; 16], &frame).unwrap();
        for len in 0..=HEADER {
            assert!(AudioDatagram::decode(&bytes[..len]).is_none());
        }
        bytes[0] = 2;
        assert!(AudioDatagram::decode(&bytes).is_none());
        bytes[0] = VERSION;
        bytes[24] = 0;
        assert!(AudioDatagram::decode(&bytes).is_none());
        bytes[24] = 1;
        bytes.resize(HEADER + MAX_OPUS + 1, 0);
        assert!(AudioDatagram::decode(&bytes).is_none());
    }
}
