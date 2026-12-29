//! End-to-end ParchBeam transfer over loopback QUIC: sender streams an
//! archive to a receiver which verifies chunk AEAD tags, finishes, and the
//! received file must be byte-identical to the original.

use parch_backup::beam::messages::ManifestAccept;
use parch_backup::beam::receiver::PartialArchive;
use parch_backup::beam::sender::FileChunkSource;
use parch_backup::beam::session::{receiver_handshake, sender_handshake};
use parch_backup::beam::transport;
use parch_backup::pbar::header::PbarHeader;
use parch_backup::pbar::stream::{derive_argon2_key, PbarChunkWriter};
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

const PASSPHRASE: &str = "beam-e2e-pass";

fn build_archive(dir: &Path, name: &str, payload: &[u8], encrypted: bool) -> PathBuf {
    let manifest_bytes = br#"{"format_version":"1.2","hello":"beam"}"#.to_vec();
    let path = dir.join(name);
    let header = PbarHeader::new(encrypted, true, manifest_bytes.len() as u32);
    let key = if encrypted {
        Some(derive_argon2_key(PASSPHRASE.as_bytes(), &header.salt).unwrap())
    } else {
        None
    };

    let mut file = std::fs::File::create(&path).unwrap();
    header.write_to(&mut file).unwrap();
    let mut writer = PbarChunkWriter::new(file, key, header.base_nonce);
    writer.write_all(&manifest_bytes).unwrap();
    writer.write_all(payload).unwrap();
    writer.finish().unwrap();
    path
}

fn test_dirs() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let send = dir.path().join("send");
    let recv = dir.path().join("recv");
    std::fs::create_dir_all(&send).unwrap();
    std::fs::create_dir_all(&recv).unwrap();
    (dir, send, recv)
}

fn payload_bytes() -> Vec<u8> {
    // ~320 KB: several 64 KB chunks, so an interrupted transfer leaves a
    // partial with at least a couple of verified chunks.
    let base: Vec<u8> = (0..256u16)
        .flat_map(|i| (0..=255u8).map(move |b| b.wrapping_add(i as u8)))
        .collect();
    base.repeat(5)
}

async fn run_sender(endpoint: quinn::Endpoint, archive: PathBuf) -> io::Result<()> {
    let incoming = endpoint.accept().await.unwrap();
    let connecting = incoming.accept().unwrap();
    let conn = connecting.await.unwrap();
    let mut session = sender_handshake(conn, "old-pc").await.unwrap();
    session.confirm().await.unwrap();
    session.wait_confirm().await.unwrap();
    let mut source = FileChunkSource::open(&archive, Some(PASSPHRASE)).unwrap();
    session.send_archive(&mut source, Some(PASSPHRASE)).await
}

#[tokio::test]
async fn loopback_transfer_roundtrip() {
    let (_workspace, send_dir, recv_dir) = test_dirs();
    let archive = build_archive(&send_dir, "test-archive.pbar", &payload_bytes(), true);
    let original = std::fs::read(&archive).unwrap();

    let endpoint = transport::bind_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let port = endpoint.local_addr().unwrap().port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

    let s_archive = archive.clone();
    let sender = tokio::spawn(async move { run_sender(endpoint, s_archive).await });

    let conn = transport::connect(addr).await.unwrap();
    let mut session = receiver_handshake(conn, "new-pc").await.unwrap();
    session.confirm().await.unwrap();
    session.wait_confirm().await.unwrap();

    let (offer, archive_name) = session.receive_offer().await.unwrap();
    assert_eq!(offer.total_size, original.len() as u64);

    let mut partial = PartialArchive::create(
        &recv_dir,
        &archive_name,
        &offer.header_bytes,
        Some(PASSPHRASE),
    )
    .unwrap();
    session
        .accept_offer(ManifestAccept {
            accepted: true,
            reason: None,
            resume_from: None,
            resume_token: None,
            resume_bytes: None,
        })
        .await
        .unwrap();
    let (digest, bytes) = session
        .receive_chunks(|seq, data| partial.write_chunk(seq, data))
        .await
        .unwrap();
    let final_path = partial.finish(&digest).unwrap();
    session.notify_done().await.unwrap();

    sender.await.unwrap().unwrap();

    assert!(bytes > 0);
    let received = std::fs::read(&final_path).unwrap();
    assert_eq!(
        received, original,
        "received archive must be byte-identical"
    );
    assert!(!final_path.with_extension("pbar.partial").exists());
}

#[tokio::test]
async fn loopback_transfer_plaintext() {
    let (_workspace, send_dir, recv_dir) = test_dirs();
    let archive = build_archive(&send_dir, "plain-archive.pbar", &payload_bytes(), false);
    let original = std::fs::read(&archive).unwrap();

    let endpoint = transport::bind_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let port = endpoint.local_addr().unwrap().port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

    let s_archive = archive.clone();
    let sender = tokio::spawn(async move { run_sender(endpoint, s_archive).await });

    let conn = transport::connect(addr).await.unwrap();
    let mut session = receiver_handshake(conn, "new-pc").await.unwrap();
    session.confirm().await.unwrap();
    session.wait_confirm().await.unwrap();

    let (offer, archive_name) = session.receive_offer().await.unwrap();
    let mut partial =
        PartialArchive::create(&recv_dir, &archive_name, &offer.header_bytes, None).unwrap();
    session
        .accept_offer(ManifestAccept {
            accepted: true,
            reason: None,
            resume_from: None,
            resume_token: None,
            resume_bytes: None,
        })
        .await
        .unwrap();
    let (digest, _bytes) = session
        .receive_chunks(|seq, data| partial.write_chunk(seq, data))
        .await
        .unwrap();
    let final_path = partial.finish(&digest).unwrap();
    session.notify_done().await.unwrap();

    sender.await.unwrap().unwrap();

    let received = std::fs::read(&final_path).unwrap();
    assert_eq!(
        received, original,
        "plaintext archive must be byte-identical"
    );
}

#[tokio::test]
async fn loopback_transfer_resumes_from_partial() {
    let (_workspace, send_dir, recv_dir) = test_dirs();
    let archive = build_archive(&send_dir, "resume-archive.pbar", &payload_bytes(), true);
    let original = std::fs::read(&archive).unwrap();

    let chunks_to_stop = 3u64;

    // ---- First attempt: receiver stops mid-stream. ----
    let endpoint = transport::bind_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let port = endpoint.local_addr().unwrap().port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

    let s_archive = archive.clone();
    let sender = tokio::spawn(async move { run_sender(endpoint, s_archive).await });

    let conn = transport::connect(addr).await.unwrap();
    let mut session = receiver_handshake(conn, "new-pc").await.unwrap();
    session.confirm().await.unwrap();
    session.wait_confirm().await.unwrap();

    let (offer, archive_name) = session.receive_offer().await.unwrap();
    let mut partial = PartialArchive::create(
        &recv_dir,
        &archive_name,
        &offer.header_bytes,
        Some(PASSPHRASE),
    )
    .unwrap();
    session
        .accept_offer(ManifestAccept {
            accepted: true,
            reason: None,
            resume_from: None,
            resume_token: None,
            resume_bytes: None,
        })
        .await
        .unwrap();

    let mut count = 0u64;
    let result = session
        .receive_chunks(|seq, data| {
            if count >= chunks_to_stop {
                return Err(io::Error::new(io::ErrorKind::Other, "stop for resume test"));
            }
            partial.write_chunk(seq, data)?;
            count += 1;
            Ok(())
        })
        .await;
    assert!(result.is_err(), "first attempt must stop early");
    partial.save_meta().unwrap();
    drop(partial);
    drop(session);
    assert!(sender.await.unwrap().is_err());

    assert_eq!(count, chunks_to_stop);

    // ---- Second attempt: resume from the partial file. ----
    let endpoint = transport::bind_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let port = endpoint.local_addr().unwrap().port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

    let s_archive = archive.clone();
    let sender = tokio::spawn(async move { run_sender(endpoint, s_archive).await });

    let conn = transport::connect(addr).await.unwrap();
    let mut session = receiver_handshake(conn, "new-pc").await.unwrap();
    session.confirm().await.unwrap();
    session.wait_confirm().await.unwrap();

    let (offer, archive_name) = session.receive_offer().await.unwrap();
    let mut partial = PartialArchive::open_for_resume(
        &recv_dir,
        &archive_name,
        &offer.header_bytes,
        Some(PASSPHRASE),
    )
    .unwrap();
    let resume_from = partial.highest_seq().wrapping_add(1);
    assert_eq!(
        resume_from, chunks_to_stop,
        "resume point must follow the last verified chunk"
    );

    session
        .accept_offer(ManifestAccept {
            accepted: true,
            reason: None,
            resume_from: Some(resume_from),
            resume_token: None,
            resume_bytes: None,
        })
        .await
        .unwrap();

    let mut resumed_chunks = 0u64;
    let (digest, _bytes) = session
        .receive_chunks(|seq, data| {
            partial.write_chunk(seq, data)?;
            resumed_chunks += 1;
            Ok(())
        })
        .await
        .unwrap();
    let final_path = partial.finish(&digest).unwrap();
    session.notify_done().await.unwrap();

    sender.await.unwrap().unwrap();

    assert!(
        resumed_chunks > 0,
        "resume must transfer the remaining chunks"
    );
    let received = std::fs::read(&final_path).unwrap();
    assert_eq!(received, original, "resumed archive must be byte-identical");
    assert!(!final_path.with_extension("pbar.partial").exists());
}

#[tokio::test]
async fn loopback_transfer_live_mode() {
    use parch_backup::cli::BeamSendArgs;
    let (_workspace, send_dir, recv_dir) = test_dirs();

    // Create a live file inside send_dir
    let live_file = send_dir.join("live_document.txt");
    std::fs::write(&live_file, b"Live content streamed via ParchBeam").unwrap();

    let send_args = BeamSendArgs {
        archive: None,
        live: true,
        files: vec![live_file.to_string_lossy().to_string()],
        apps: false,
        home: false,
        include_dir: vec![],
        exclude_dir: vec![],
        flatpak: false,
        keys: false,
        networks: false,
        password: Some(PASSPHRASE.to_string()),
        port: 0,
        timeout: 30,
    };

    let endpoint = transport::bind_server("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let port = endpoint.local_addr().unwrap().port();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);

    let sender = tokio::spawn(async move {
        let incoming = endpoint.accept().await.unwrap();
        let connecting = incoming.accept().unwrap();
        let conn = connecting.await.unwrap();
        let mut session = sender_handshake(conn, "old-pc").await.unwrap();
        session.confirm().await.unwrap();
        session.wait_confirm().await.unwrap();

        let backup = parch_backup::beam::run::prepare_send_archive(&send_args).unwrap();
        let mut source = FileChunkSource::open(&backup.path, Some(PASSPHRASE)).unwrap();
        session
            .send_archive(&mut source, Some(PASSPHRASE))
            .await
            .unwrap();
    });

    let conn = transport::connect(addr).await.unwrap();
    let mut session = receiver_handshake(conn, "new-pc").await.unwrap();
    session.confirm().await.unwrap();
    session.wait_confirm().await.unwrap();

    let (offer, archive_name) = session.receive_offer().await.unwrap();
    let mut partial = PartialArchive::create(
        &recv_dir,
        &archive_name,
        &offer.header_bytes,
        Some(PASSPHRASE),
    )
    .unwrap();
    session
        .accept_offer(ManifestAccept {
            accepted: true,
            reason: None,
            resume_from: None,
            resume_token: None,
            resume_bytes: None,
        })
        .await
        .unwrap();
    let (digest, bytes) = session
        .receive_chunks(|seq, data| partial.write_chunk(seq, data))
        .await
        .unwrap();
    let final_path = partial.finish(&digest).unwrap();
    session.notify_done().await.unwrap();

    sender.await.unwrap();

    assert!(bytes > 0);
    assert!(final_path.exists());
    let metadata = std::fs::metadata(&final_path).unwrap();
    assert!(metadata.len() > 0);
}
