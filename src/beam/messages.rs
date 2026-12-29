use serde::{Deserialize, Serialize};
use std::io;

/// Protocol version advertised in HELLO and in the mDNS discovery record.
pub const PROTOCOL_VERSION: u32 = 1;

/// Maximum accepted session-layer frame body size (1 MiB).
pub const MAX_FRAME_BODY: usize = 1024 * 1024;

/// ParchBeam session-layer messages (RFC §14).
///
/// Everything above the raw PBAR chunk bytes is CBOR-encoded and framed with
/// a five byte header: `u8 msg_type` + `u32 len (LE)` + CBOR payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum BeamMessage {
    /// 0x01 — ephemeral X25519 public key, protocol version, hostname.
    Hello(Hello),
    /// 0x02 — the displayed SAS was confirmed by the user on this side.
    SasConfirm,
    /// 0x03 — sender to receiver: manifest JSON, size, digest, resume token.
    ManifestOffer(ManifestOffer),
    /// 0x04 — receiver to sender: acceptance, reason, optional resume point.
    ManifestAccept(ManifestAccept),
    /// 0x05 — sender to receiver: sequence number + AEAD chunk ciphertext.
    Chunk(Chunk),
    /// 0x06 — receiver to sender: highest contiguous verified sequence number.
    ChunkAck(ChunkAck),
    /// 0x07 — sender to receiver: bytes sent so far, ETA.
    Progress(Progress),
    /// 0x08 — either side: reason string, ends the session gracefully.
    Cancel(Cancel),
    /// 0x09 — sender to receiver: final whole-archive digest.
    Complete(Complete),
    /// 0x0A — receiver to sender: live restoration status.
    RestoreStatus(RestoreStatus),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hello {
    pub protocol_version: u32,
    pub hostname: String,
    pub pubkey: [u8; 32],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestOffer {
    /// The PBAR manifest JSON exactly as embedded in the archive header.
    pub manifest_json: Vec<u8>,
    /// Raw PBAR header bytes (plaintext magic/version/flags/salt/nonce/...),
    /// required to reconstruct a byte-identical archive on the receiver.
    pub header_bytes: Vec<u8>,
    /// Suggested `.pbar` filename for the received archive.
    pub archive_name: String,
    /// Total archive size in bytes.
    pub total_size: u64,
    /// SHA-256 digest of the whole archive.
    pub digest: [u8; 32],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestAccept {
    pub accepted: bool,
    pub reason: Option<String>,
    /// First sequence number to send when resuming (verified + 1).
    pub resume_from: Option<u64>,
    /// Digest of the receiver's partial file, so the sender can verify the
    /// resume point matches its own archive before trusting it.
    pub resume_token: Option<String>,
    /// Byte length of the partial file the token covers.
    pub resume_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Chunk {
    pub seq: u64,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkAck {
    pub up_to: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Progress {
    pub bytes_sent: u64,
    pub eta_secs: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cancel {
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Complete {
    pub digest: [u8; 32],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RestoreStatus {
    pub status: String,
}

impl BeamMessage {
    /// The wire msg_type byte for this message.
    pub fn msg_type(&self) -> u8 {
        match self {
            BeamMessage::Hello(_) => 0x01,
            BeamMessage::SasConfirm => 0x02,
            BeamMessage::ManifestOffer(_) => 0x03,
            BeamMessage::ManifestAccept(_) => 0x04,
            BeamMessage::Chunk(_) => 0x05,
            BeamMessage::ChunkAck(_) => 0x06,
            BeamMessage::Progress(_) => 0x07,
            BeamMessage::Cancel(_) => 0x08,
            BeamMessage::Complete(_) => 0x09,
            BeamMessage::RestoreStatus(_) => 0x0A,
        }
    }
}

/// Encodes a message into its framed wire form.
pub fn encode_frame(msg: &BeamMessage) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    ciborium::ser::into_writer(msg, &mut body).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("CBOR encode failed: {}", e),
        )
    })?;

    let mut frame = Vec::with_capacity(5 + body.len());
    frame.push(msg.msg_type());
    frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
    frame.extend_from_slice(&body);
    Ok(frame)
}

/// Decodes a framed message from a complete buffer (at least 5 bytes).
pub fn decode_frame(buf: &[u8]) -> io::Result<(u8, BeamMessage)> {
    if buf.len() < 5 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "frame shorter than header",
        ));
    }
    let msg_type = buf[0];
    let body_len = u32::from_le_bytes(buf[1..5].try_into().unwrap()) as usize;
    if body_len > MAX_FRAME_BODY {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame body too large: {} bytes", body_len),
        ));
    }
    if 5 + body_len > buf.len() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "incomplete frame body",
        ));
    }

    let msg: BeamMessage = ciborium::de::from_reader(&buf[5..5 + body_len]).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("CBOR decode failed: {}", e),
        )
    })?;

    if msg.msg_type() != msg_type {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "msg_type mismatch: header {}, payload {}",
                msg_type,
                msg.msg_type()
            ),
        ));
    }

    Ok((msg_type, msg))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_roundtrip() {
        let msg = BeamMessage::Hello(Hello {
            protocol_version: 1,
            hostname: "old-pc".to_string(),
            pubkey: [7u8; 32],
        });
        let frame = encode_frame(&msg).unwrap();
        assert_eq!(frame[0], 0x01);
        let (ty, decoded) = decode_frame(&frame).unwrap();
        assert_eq!(ty, 0x01);
        match decoded {
            BeamMessage::Hello(h) => {
                assert_eq!(h.hostname, "old-pc");
                assert_eq!(h.pubkey, [7u8; 32]);
            }
            _ => panic!("expected Hello"),
        }
    }

    #[test]
    fn chunk_roundtrip() {
        let msg = BeamMessage::Chunk(Chunk {
            seq: 1401,
            data: vec![0xAB; 65540],
        });
        let frame = encode_frame(&msg).unwrap();
        let (ty, decoded) = decode_frame(&frame).unwrap();
        assert_eq!(ty, 0x05);
        match decoded {
            BeamMessage::Chunk(c) => {
                assert_eq!(c.seq, 1401);
                assert_eq!(c.data.len(), 65540);
            }
            _ => panic!("expected Chunk"),
        }
    }

    #[test]
    fn rejects_truncated_frame() {
        let msg = BeamMessage::Cancel(Cancel {
            reason: "bye".into(),
        });
        let frame = encode_frame(&msg).unwrap();
        assert!(decode_frame(&frame[..frame.len() - 2]).is_err());
    }
}
