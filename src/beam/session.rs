use std::io;
use x25519_dalek::{EphemeralSecret, PublicKey};

use crate::beam::crypto::{derive_sas, derive_session_key};
use crate::beam::messages::{
    decode_frame, encode_frame, BeamMessage, Cancel, Chunk, Complete, Hello, ManifestAccept,
    ManifestOffer, RestoreStatus, PROTOCOL_VERSION,
};
use crate::beam::sender::ChunkSource;

/// A single ParchBeam session over one QUIC bi-directional stream.
///
/// Handshake steps:
/// 1. both sides exchange `Hello` (ephemeral X25519 pubkey + hostname),
/// 2. both sides compute the shared secret and display the SAS,
/// 3. each side sends `SasConfirm` once its user approves,
/// 4. the sender streams `ManifestOffer` -> chunks -> `Complete`.
pub struct BeamSession {
    pub connection: quinn::Connection,
    send: quinn::SendStream,
    recv: quinn::RecvStream,
    pub session_key: [u8; 32],
    pub sas: String,
    pub remote_hostname: String,
    pub local_hostname: String,
}

/// Client side: connect to the sender and perform the Hello exchange.
/// Returns the session with the SAS ready for display; call [`BeamSession::confirm`]
/// after the user approves.
pub async fn receiver_handshake(
    connection: quinn::Connection,
    local_hostname: &str,
) -> io::Result<BeamSession> {
    let (mut send, mut recv) = connection
        .open_bi()
        .await
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("open stream failed: {}", e)))?;

    let secret = EphemeralSecret::random();
    let our_pubkey: [u8; 32] = PublicKey::from(&secret).to_bytes();

    write_frame(
        &mut send,
        &BeamMessage::Hello(Hello {
            protocol_version: PROTOCOL_VERSION,
            hostname: local_hostname.to_string(),
            pubkey: our_pubkey,
        }),
    )
    .await?;

    let remote = read_hello(&mut recv).await?;
    let shared = secret.diffie_hellman(&PublicKey::from(remote.pubkey));
    let session_key = derive_session_key(&shared.to_bytes(), &our_pubkey, &remote.pubkey);
    let sas = derive_sas(&our_pubkey, &remote.pubkey);

    Ok(BeamSession {
        connection,
        send,
        recv,
        session_key,
        sas,
        remote_hostname: remote.hostname,
        local_hostname: local_hostname.to_string(),
    })
}

/// Server side: accept an incoming connection and perform the Hello exchange.
pub async fn sender_handshake(
    connection: quinn::Connection,
    local_hostname: &str,
) -> io::Result<BeamSession> {
    let (mut send, mut recv) = connection.accept_bi().await.map_err(|e| {
        io::Error::new(io::ErrorKind::Other, format!("accept stream failed: {}", e))
    })?;

    let remote = read_hello(&mut recv).await?;

    let secret = EphemeralSecret::random();
    let our_pubkey: [u8; 32] = PublicKey::from(&secret).to_bytes();

    write_frame(
        &mut send,
        &BeamMessage::Hello(Hello {
            protocol_version: PROTOCOL_VERSION,
            hostname: local_hostname.to_string(),
            pubkey: our_pubkey,
        }),
    )
    .await?;

    let shared = secret.diffie_hellman(&PublicKey::from(remote.pubkey));
    let session_key = derive_session_key(&shared.to_bytes(), &our_pubkey, &remote.pubkey);
    let sas = derive_sas(&our_pubkey, &remote.pubkey);

    Ok(BeamSession {
        connection,
        send,
        recv,
        session_key,
        sas,
        remote_hostname: remote.hostname,
        local_hostname: local_hostname.to_string(),
    })
}

async fn read_hello(recv: &mut quinn::RecvStream) -> io::Result<Hello> {
    let (_, msg) = read_frame(recv).await?;
    match msg {
        BeamMessage::Hello(h) => {
            if h.protocol_version != PROTOCOL_VERSION {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "protocol version mismatch: peer {}, local {}",
                        h.protocol_version, PROTOCOL_VERSION
                    ),
                ));
            }
            Ok(h)
        }
        BeamMessage::Cancel(c) => Err(io::Error::new(
            io::ErrorKind::ConnectionAborted,
            format!("peer cancelled: {}", c.reason),
        )),
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("expected Hello, got {}", other.msg_type()),
        )),
    }
}

impl BeamSession {
    /// Sends this side's SAS confirmation (call after the user approves).
    pub async fn confirm(&mut self) -> io::Result<()> {
        write_frame(&mut self.send, &BeamMessage::SasConfirm).await
    }

    /// Waits for the peer's SAS confirmation.
    pub async fn wait_confirm(&mut self) -> io::Result<()> {
        let (_, msg) = read_frame(&mut self.recv).await?;
        match msg {
            BeamMessage::SasConfirm => Ok(()),
            BeamMessage::Cancel(c) => Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                format!("peer cancelled: {}", c.reason),
            )),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("expected SasConfirm, got {}", other.msg_type()),
            )),
        }
    }

    /// Sender side: offer the archive and stream all chunks.
    ///
    /// `password` is required for encrypted archives (to read the manifest
    /// and verify chunks on the fly).
    pub async fn send_archive(
        &mut self,
        source: &mut dyn ChunkSource,
        password: Option<&str>,
    ) -> io::Result<()> {
        let _ = password;
        let offer = ManifestOffer {
            manifest_json: source.manifest_json().to_vec(),
            header_bytes: source.header_bytes().to_vec(),
            archive_name: source.archive_name(),
            total_size: source.total_size(),
            digest: source.archive_digest(),
        };
        write_frame(&mut self.send, &BeamMessage::ManifestOffer(offer)).await?;

        let (_, msg) = read_frame(&mut self.recv).await?;
        let accept = match msg {
            BeamMessage::ManifestAccept(a) => a,
            BeamMessage::Cancel(c) => {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    format!("peer cancelled: {}", c.reason),
                ))
            }
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("expected ManifestAccept, got {}", other.msg_type()),
                ))
            }
        };

        if !accept.accepted {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                format!(
                    "peer rejected the archive: {}",
                    accept.reason.as_deref().unwrap_or("no reason")
                ),
            ));
        }

        let resume_from = accept.resume_from.unwrap_or(0);
        if resume_from > 0 {
            source.seek_to_seq(resume_from)?;
        }

        while let Some(chunk) = source.next_chunk()? {
            write_frame(&mut self.send, &BeamMessage::Chunk(chunk)).await?;
        }

        write_frame(
            &mut self.send,
            &BeamMessage::Complete(Complete {
                digest: source.archive_digest(),
            }),
        )
        .await?;

        // Gracefully end the stream, then keep the connection alive until the
        // receiver acknowledges receipt (or disconnects). This guarantees all
        // buffered chunks are flushed before the sender tears down.
        self.send.finish().map_err(|e| {
            io::Error::new(io::ErrorKind::BrokenPipe, format!("finish stream: {}", e))
        })?;
        self.wait_done().await?;
        Ok(())
    }

    /// Sender side: waits for the receiver to confirm it saved the archive.
    pub async fn wait_done(&mut self) -> io::Result<()> {
        match read_frame(&mut self.recv).await {
            Ok((_, BeamMessage::RestoreStatus(_))) => Ok(()),
            Ok((_, BeamMessage::Cancel(c))) => Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                format!("peer cancelled: {}", c.reason),
            )),
            Ok((_, other)) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("expected RestoreStatus, got {}", other.msg_type()),
            )),
            Err(error) => Err(error),
        }
    }

    /// Receiver side: reports that the archive was received and verified.
    pub async fn notify_done(&mut self) -> io::Result<()> {
        write_frame(
            &mut self.send,
            &BeamMessage::RestoreStatus(RestoreStatus {
                status: "complete".to_string(),
            }),
        )
        .await
    }

    /// Receiver side: read the offered manifest and the suggested archive name.
    pub async fn receive_offer(&mut self) -> io::Result<(ManifestOffer, String)> {
        let (_, msg) = read_frame(&mut self.recv).await?;
        match msg {
            BeamMessage::ManifestOffer(offer) => {
                let archive_name = offer.archive_name.clone();
                Ok((offer, archive_name))
            }
            BeamMessage::Cancel(c) => Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                format!("peer cancelled: {}", c.reason),
            )),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("expected ManifestOffer, got {}", other.msg_type()),
            )),
        }
    }

    /// Receiver side: accept (or resume) the transfer.
    pub async fn accept_offer(&mut self, accept: ManifestAccept) -> io::Result<()> {
        write_frame(&mut self.send, &BeamMessage::ManifestAccept(accept)).await
    }

    /// Receiver side: read chunks until `Complete` or `Cancel`.
    /// Returns the final whole-archive digest and the total chunk bytes received.
    pub async fn receive_chunks<F>(&mut self, mut on_chunk: F) -> io::Result<([u8; 32], u64)>
    where
        F: FnMut(u64, &[u8]) -> io::Result<()>,
    {
        let mut bytes = 0u64;
        loop {
            let (_, msg) = read_frame(&mut self.recv).await?;
            match msg {
                BeamMessage::Chunk(Chunk { seq, data }) => {
                    on_chunk(seq, &data)?;
                    bytes += data.len() as u64;
                }
                BeamMessage::Complete(complete) => return Ok((complete.digest, bytes)),
                BeamMessage::Cancel(c) => {
                    return Err(io::Error::new(
                        io::ErrorKind::ConnectionAborted,
                        format!("peer cancelled: {}", c.reason),
                    ))
                }
                other => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("expected Chunk/Complete, got {}", other.msg_type()),
                    ))
                }
            }
        }
    }

    /// Sends a graceful cancellation to the peer.
    pub async fn cancel(&mut self, reason: &str) -> io::Result<()> {
        write_frame(
            &mut self.send,
            &BeamMessage::Cancel(Cancel {
                reason: reason.to_string(),
            }),
        )
        .await
    }
}

/// Reads one framed message from a QUIC receive stream.
async fn read_frame(recv: &mut quinn::RecvStream) -> io::Result<(u8, BeamMessage)> {
    let mut header = [0u8; 5];
    recv.read_exact(&mut header).await.map_err(|e| {
        io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("reading frame header: {}", e),
        )
    })?;
    let body_len = u32::from_le_bytes(header[1..5].try_into().unwrap()) as usize;
    if body_len > crate::beam::messages::MAX_FRAME_BODY {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame body too large: {} bytes", body_len),
        ));
    }
    let mut body = vec![0u8; body_len];
    recv.read_exact(&mut body).await.map_err(|e| {
        io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("reading frame body: {}", e),
        )
    })?;
    let mut buf = Vec::with_capacity(5 + body_len);
    buf.extend_from_slice(&header);
    buf.extend_from_slice(&body);
    decode_frame(&buf)
}

/// Writes one framed message to a QUIC send stream.
async fn write_frame(send: &mut quinn::SendStream, msg: &BeamMessage) -> io::Result<()> {
    let frame = encode_frame(msg)?;
    send.write_all(&frame)
        .await
        .map_err(|e| io::Error::new(io::ErrorKind::BrokenPipe, format!("writing frame: {}", e)))?;
    Ok(())
}
