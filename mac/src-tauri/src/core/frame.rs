//! Plaintext framing: `kind(1) || payload`.

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const KIND_ENVELOPE: u8 = 0x01;
pub const KIND_CHUNK: u8 = 0x02;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Envelope {
    pub id: String,
    pub ns: String,
    #[serde(rename = "type")]
    pub ty: String,
    pub ts: i64,
    #[serde(default)]
    pub body: serde_json::Value,
}

impl Envelope {
    pub fn new(ns: &str, ty: &str, body: serde_json::Value) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            ns: ns.to_owned(),
            ty: ty.to_owned(),
            ts: now_ms(),
            body,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Plain {
    Envelope(Envelope),
    Chunk { stream: Uuid, seq: u32, data: Bytes },
}

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("empty frame")]
    Empty,
    #[error("unknown frame kind {0:#04x}")]
    UnknownKind(u8),
    #[error("chunk frame too short")]
    ShortChunk,
    #[error("bad envelope json: {0}")]
    Json(#[from] serde_json::Error),
}

impl Plain {
    /// Exact size of [`Plain::encode`] for chunks; an estimate for envelopes.
    pub fn encoded_len(&self) -> usize {
        match self {
            Plain::Envelope(_) => 256,
            Plain::Chunk { data, .. } => 1 + 16 + 4 + data.len(),
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.encoded_len());
        self.encode_into(&mut out);
        out
    }

    /// Append `kind || payload` to `out` (lets the sealer encrypt in place).
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        match self {
            Plain::Envelope(env) => {
                out.push(KIND_ENVELOPE);
                serde_json::to_writer(&mut *out, env).expect("envelope serializes");
            }
            Plain::Chunk { stream, seq, data } => {
                out.push(KIND_CHUNK);
                out.extend_from_slice(stream.as_bytes());
                out.extend_from_slice(&seq.to_be_bytes());
                out.extend_from_slice(data);
            }
        }
    }

    pub fn decode(buf: &[u8]) -> Result<Self, FrameError> {
        Self::decode_bytes(Bytes::copy_from_slice(buf))
    }

    /// Decode without copying chunk data (it stays a slice of `buf`).
    pub fn decode_bytes(buf: Bytes) -> Result<Self, FrameError> {
        let (&kind, payload) = buf.split_first().ok_or(FrameError::Empty)?;
        match kind {
            KIND_ENVELOPE => Ok(Plain::Envelope(serde_json::from_slice(payload)?)),
            KIND_CHUNK => {
                if payload.len() < 20 {
                    return Err(FrameError::ShortChunk);
                }
                let stream = Uuid::from_slice(&payload[..16]).expect("16 bytes");
                let seq = u32::from_be_bytes(payload[16..20].try_into().unwrap());
                Ok(Plain::Chunk { stream, seq, data: buf.slice(21..) })
            }
            k => Err(FrameError::UnknownKind(k)),
        }
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_serializes_in_protocol_field_order() {
        let env = Envelope {
            id: "m1".into(),
            ns: "core".into(),
            ty: "ping".into(),
            ts: 1700000000000,
            body: serde_json::json!({}),
        };
        let bytes = Plain::Envelope(env.clone()).encode();
        assert_eq!(
            &bytes[1..],
            br#"{"id":"m1","ns":"core","type":"ping","ts":1700000000000,"body":{}}"#
        );
        assert_eq!(Plain::decode(&bytes).unwrap(), Plain::Envelope(env));
    }

    #[test]
    fn chunk_roundtrip() {
        let p = Plain::Chunk { stream: Uuid::new_v4(), seq: 0x01020304, data: Bytes::from_static(b"hello") };
        let enc = p.encode();
        assert_eq!(enc[0], KIND_CHUNK);
        assert_eq!(&enc[17..21], &[1, 2, 3, 4]);
        assert_eq!(Plain::decode(&enc).unwrap(), p);
    }

    #[test]
    fn rejects_garbage() {
        assert!(Plain::decode(&[]).is_err());
        assert!(Plain::decode(&[0x07, 1]).is_err());
        assert!(Plain::decode(&[KIND_CHUNK, 1, 2]).is_err());
        assert!(Plain::decode(b"\x01not json").is_err());
    }
}
