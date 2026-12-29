use std::io::{self, BufRead, IsTerminal, Write};
use std::net::SocketAddr;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

use crate::beam::discovery::{advertise, discover_one, DiscoveryInfo};
use crate::beam::messages::ManifestAccept;
use crate::beam::receiver::PartialArchive;
use crate::beam::sender::{ChunkSource, FileChunkSource};
use crate::beam::session::{receiver_handshake, sender_handshake, BeamSession};
use crate::beam::transport;
use crate::beam::ui::UiBridge;
use crate::cli::{BeamReceiveArgs, BeamSendArgs};
use crate::system::info::collect_system_info;

const CHUNKS_BETWEEN_META: u64 = 100;

fn transfer_runtime() -> io::Result<(tokio::runtime::Runtime, Arc<AtomicBool>)> {
    let canceled = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&canceled);
    ctrlc::set_handler(move || flag.store(true, Ordering::Relaxed)).map_err(io::Error::other)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    Ok((runtime, canceled))
}

async fn canceled(flag: &AtomicBool) -> io::Result<()> {
    while !flag.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(io::Error::other("Transfer canceled"))
}

/// Runs the sender side of a transfer.
pub fn run_send(args: &BeamSendArgs) -> io::Result<()> {
    run_send_with_ui(args, UiBridge::from_env())
}

pub fn run_send_with_ui(args: &BeamSendArgs, bridge: UiBridge) -> io::Result<()> {
    let mut args = args.clone();
    if args.password.is_none() && !bridge.is_attached() && io::stdin().is_terminal() {
        if let Some(path) = &args.archive {
            let path = crate::backup::consolidate::expand_user_path(path);
            if crate::restore::restore::inspect_header(&path)?.is_encrypted() {
                args.password = Some(prompt_password()?);
            }
        }
    }
    let (runtime, flag) = transfer_runtime()?;
    let archive = prepare_archive(&args, &flag)?;
    let result = runtime.block_on(async {
        tokio::select! {
            result = run_send_async(&args, &archive, bridge) => result,
            result = canceled(&flag) => result,
        }
    });
    runtime.shutdown_timeout(Duration::from_millis(100));
    result
}

fn prompt_password() -> io::Result<String> {
    dialoguer::Password::new()
        .with_prompt("Backup password")
        .interact()
        .map_err(io::Error::other)
}

pub struct PreparedArchive {
    pub path: std::path::PathBuf,
    _workspace: Option<tempfile::TempDir>,
}

pub fn prepare_send_archive(args: &BeamSendArgs) -> io::Result<PreparedArchive> {
    prepare_archive(args, &AtomicBool::new(false))
}

fn prepare_archive(args: &BeamSendArgs, interrupted: &AtomicBool) -> io::Result<PreparedArchive> {
    use crate::backup::{backup, consolidate};
    use std::path::Path;

    let has_components = args.apps || args.home || args.flatpak || args.keys || args.networks;
    if let Some(archive) = &args.archive {
        if args.live
            || !args.files.is_empty()
            || has_components
            || !args.include_dir.is_empty()
            || !args.exclude_dir.is_empty()
        {
            return Err(io::Error::other(
                "Choose an existing backup or select files and components",
            ));
        }
        let path = consolidate::expand_user_path(archive);
        crate::beam::sender::validate_archive(&path)?;
        return Ok(PreparedArchive {
            path,
            _workspace: None,
        });
    }

    if !has_components && args.files.is_empty() {
        return Err(io::Error::other(
            "Select files or backup components to send",
        ));
    }
    if !args.files.is_empty() && has_components {
        return Err(io::Error::other("Choose files or backup components"));
    }
    if !args.home && (!args.include_dir.is_empty() || !args.exclude_dir.is_empty()) {
        return Err(io::Error::other(
            "Home filters require the home backup option",
        ));
    }

    println!("Preparing backup for transfer");
    let workspace = crate::utils::private_workspace("parch-beam-")?;
    let destination = workspace.path().join("archive");
    std::fs::create_dir(&destination)?;
    let backup_args = crate::cli::BackupArgs {
        archive_path: Some(destination.to_string_lossy().into_owned()),
        apps: args.apps,
        home: args.home,
        include_dir: args.include_dir.clone(),
        exclude_dir: args.exclude_dir.clone(),
        flatpak: args.flatpak,
        keys: args.keys,
        networks: args.networks,
        encrypt: args.password.is_some(),
        encrypt_key: args.password.clone(),
    };
    let components = if args.files.is_empty() {
        backup::collect_components(&backup_args, workspace.path(), interrupted, None)?
    } else {
        let path = workspace.path().join("custom_files.tar.gz");
        let file = std::fs::File::create(&path)?;
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            file,
            flate2::Compression::default(),
        ));
        tar.follow_symlinks(false);
        let mut names = std::collections::HashSet::new();
        for input in &args.files {
            let input = consolidate::expand_user_path(input);
            let name = input
                .file_name()
                .ok_or_else(|| io::Error::other("Choose a file or named folder"))?;
            if !names.insert(name.to_os_string()) {
                return Err(io::Error::other(format!(
                    "More than one selection is named {}",
                    name.to_string_lossy()
                )));
            }
            let parent = input
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."))
                .canonicalize()?;
            let input = parent.join(name);
            let entries = walkdir::WalkDir::new(&input)
                .follow_root_links(false)
                .into_iter()
                .filter_entry(|entry| !entry.path().starts_with(workspace.path()));
            for entry in entries {
                let entry = entry?;
                let name = entry
                    .path()
                    .strip_prefix(&parent)
                    .map_err(io::Error::other)?;
                crate::utils::compression::append_entry(&mut tar, &entry, name, interrupted)?;
            }
        }
        tar.into_inner()?.finish()?;
        vec![backup::file_component(
            "homeb",
            path,
            args.files.len(),
            None,
        )?]
    };
    let path = consolidate::consolidate_with_cancel(&components, &backup_args, interrupted)?;
    Ok(PreparedArchive {
        path,
        _workspace: Some(workspace),
    })
}

async fn run_send_async(
    args: &BeamSendArgs,
    archive: &PreparedArchive,
    bridge: UiBridge,
) -> io::Result<()> {
    let archive_path = &archive.path;
    let mut source = FileChunkSource::open(archive_path, args.password.as_deref())
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("cannot open archive: {}", e)))?;

    let hostname = collect_system_info().hostname;
    let addr = SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, args.port));
    let endpoint = match transport::bind_server(addr).await {
        Ok(endpoint) => endpoint,
        Err(_) => {
            transport::bind_server(SocketAddr::from((
                std::net::Ipv4Addr::UNSPECIFIED,
                args.port,
            )))
            .await?
        }
    };
    let local_addr = endpoint
        .local_addr()
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("no local address: {}", e)))?;

    let instance_name = format!("ParchBeam on {}", hostname);
    let discovery_token = hex_token(&source.archive_digest()[..4]);
    let _daemon = match advertise(
        &instance_name,
        &hostname,
        local_addr.port(),
        &discovery_token,
    ) {
        Ok(daemon) => Some(daemon),
        Err(error) => {
            eprintln!("Discovery unavailable: {error}. Connect using the sender address");
            None
        }
    };
    println!("Listening on port {}", local_addr.port());
    println!("Waiting for a receiver ({} s)", args.timeout);

    let incoming = tokio::time::timeout(Duration::from_secs(args.timeout), endpoint.accept())
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "timed out waiting for a receiver"))?
        .ok_or_else(|| io::Error::new(io::ErrorKind::Other, "listener closed"))?;
    let connecting = incoming
        .accept()
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("accept failed: {}", e)))?;
    let connection = connecting
        .await
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("connection failed: {}", e)))?;

    let mut session = sender_handshake(connection, &hostname).await?;
    println!(
        "Peer: {} ({})",
        session.remote_hostname,
        session.connection.remote_address()
    );
    pair(&mut session, &bridge).await?;

    session
        .send_archive(&mut source, args.password.as_deref())
        .await?;
    if archive._workspace.is_some() {
        println!("Transfer complete");
    } else {
        println!("Transfer complete: {}", archive_path.display());
    }
    Ok(())
}

/// Runs the receiver side (new PC): discover, connect, pair, receive.
pub fn run_receive(args: &BeamReceiveArgs) -> io::Result<()> {
    run_receive_with_ui(args, UiBridge::from_env())
}

pub fn run_receive_with_ui(args: &BeamReceiveArgs, bridge: UiBridge) -> io::Result<()> {
    let (runtime, flag) = transfer_runtime()?;
    let result = runtime.block_on(async {
        tokio::select! {
            result = run_receive_async(args, &flag, bridge) => result,
            result = canceled(&flag) => result,
        }
    });
    runtime.shutdown_timeout(Duration::from_millis(100));
    result
}

async fn run_receive_async(
    args: &BeamReceiveArgs,
    interrupted: &AtomicBool,
    bridge: UiBridge,
) -> io::Result<()> {
    let peer = if let Some(peer) = &args.peer {
        Some(peer.parse::<SocketAddr>().map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("bad peer address: {}", e),
            )
        })?)
    } else {
        None
    };

    let hostname = collect_system_info().hostname;

    let connection = match peer {
        Some(addr) => {
            println!("Connecting to {addr}");
            tokio::time::timeout(Duration::from_secs(args.timeout), transport::connect(addr))
                .await
                .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "Connection timed out"))??
        }
        None => {
            println!("Searching for a sender ({} s)", args.timeout);
            let timeout = Duration::from_secs(args.timeout);
            let info: DiscoveryInfo = tokio::task::spawn_blocking(move || discover_one(timeout))
                .await
                .map_err(io::Error::other)??;
            let addr = SocketAddr::new(info.addr, info.port);
            println!("Found '{}' at {}", info.instance_name, addr);
            transport::connect(addr).await?
        }
    };

    let mut session = receiver_handshake(connection, &hostname).await?;
    println!("Peer: {}", session.remote_hostname);
    pair(&mut session, &bridge).await?;

    let (offer, archive_name) = session.receive_offer().await?;
    println!(
        "Archive offered: {} ({} bytes)",
        archive_name, offer.total_size
    );

    let dest_dir = expand_home(args.dest.as_deref().unwrap_or("~/Backups"));
    PartialArchive::validate_name(&archive_name)?;
    std::fs::create_dir_all(&dest_dir)?;

    let mut password = args.password.clone();
    let header = crate::pbar::PbarHeader::read_from(offer.header_bytes.as_slice())?;
    if password.is_none()
        && header.is_encrypted()
        && !bridge.is_attached()
        && io::stdin().is_terminal()
    {
        password = Some(
            tokio::task::spawn_blocking(prompt_password)
                .await
                .map_err(io::Error::other)??,
        );
    }
    let mut partial = match PartialArchive::open_for_resume(
        &dest_dir,
        &archive_name,
        &offer.header_bytes,
        password.as_deref(),
    ) {
        Ok(partial) => partial,
        Err(error) if error.kind() == io::ErrorKind::NotFound => PartialArchive::create(
            &dest_dir,
            &archive_name,
            &offer.header_bytes,
            password.as_deref(),
        )?,
        Err(error) => return Err(error),
    };

    let required = offer
        .total_size
        .checked_sub(partial.bytes_written())
        .ok_or_else(|| io::Error::other("The partial backup exceeds the offered size"))?;
    let free = crate::beam::receiver::free_space_bytes(&dest_dir)?;
    if free < required {
        let reason = format!(
            "{} free, {} required",
            human_size(free),
            human_size(required)
        );
        session
            .accept_offer(ManifestAccept {
                accepted: false,
                reason: Some(reason.clone()),
                resume_from: None,
                resume_token: None,
                resume_bytes: None,
            })
            .await?;
        return Err(io::Error::other(reason));
    }

    let resume_from = partial.highest_seq().wrapping_add(1);
    println!("Receiving into {}", dest_dir.display());
    if resume_from > 0 {
        println!("Resuming from {}", human_size(partial.bytes_written()));
    }
    session
        .accept_offer(ManifestAccept {
            accepted: true,
            reason: None,
            resume_from: Some(resume_from),
            resume_token: None,
            resume_bytes: Some(partial.bytes_written()),
        })
        .await?;

    let mut written = 0u64;
    let result = session
        .receive_chunks(|seq, data| {
            let prefix = if header.is_encrypted() { 4 } else { 0 };
            if partial
                .bytes_written()
                .saturating_add(data.len() as u64 + prefix)
                > offer.total_size
            {
                return Err(io::Error::other("The sender exceeded the offered size"));
            }
            crate::utils::check_canceled(interrupted)?;
            partial.write_chunk(seq, data)?;
            written += 1;
            if written.is_multiple_of(CHUNKS_BETWEEN_META) {
                partial.save_meta()?;
                println!("Received {}", human_size(partial.bytes_written()));
            }
            Ok(())
        })
        .await;
    let (digest, _) = match result {
        Ok(result) => result,
        Err(error) => {
            partial.abort()?;
            return Err(error);
        }
    };
    let bytes = partial.bytes_written();
    if digest != offer.digest || bytes != offer.total_size {
        partial.discard()?;
        return Err(io::Error::other(
            "The received backup does not match the offer",
        ));
    }
    let final_path = match partial.finish(&digest) {
        Ok(path) => path,
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            partial.discard()?;
            return Err(error);
        }
        Err(error) => {
            partial.abort()?;
            return Err(error);
        }
    };
    session.notify_done().await?;
    println!(
        "Transfer complete: {} ({} bytes, verified)",
        final_path.display(),
        human_size(bytes)
    );
    let _ = bridge.notify_received(&final_path);
    Ok(())
}

/// Shows the SAS and waits for both sides to confirm it.
///
/// When a GUI is attached (via [`UiBridge`]) the pairing decision is taken in
/// a native dialog; otherwise the user is asked to type on stdin, as with the
/// plain CLI. Declining on either path aborts the session.
async fn pair(session: &mut BeamSession, bridge: &UiBridge) -> io::Result<()> {
    println!("Short authentication string (must match the other screen):");
    println!("  {}", session.sas);

    let ok = if bridge.is_attached() {
        let socket = bridge.socket().expect("attached bridge has a socket");
        let sas = session.sas.clone();
        let host = session.remote_hostname.clone();
        tokio::task::spawn_blocking(move || {
            crate::beam::ui::prompt_sas_socket(&socket, &sas, &host)
        })
        .await
        .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("ui bridge: {}", e)))?
    } else {
        confirm_via_stdin().await
    };
    let ok = ok?;

    if ok {
        session.confirm().await?;
        session.wait_confirm().await
    } else {
        let _ = session.cancel("pairing declined by user").await;
        Err(io::Error::new(
            io::ErrorKind::ConnectionAborted,
            "pairing declined by user",
        ))
    }
}

/// Asks the user to type `confirm` on stdin. Returns `false` on cancel.
async fn confirm_via_stdin() -> io::Result<bool> {
    loop {
        print!("Type 'confirm' to approve this pairing: ");
        io::stdout().flush().ok();
        let line = tokio::task::spawn_blocking(read_confirm_line)
            .await
            .map_err(|e| io::Error::new(io::ErrorKind::Other, format!("read stdin: {}", e)))??;
        match line.trim().to_lowercase().as_str() {
            "confirm" | "yes" | "y" => return Ok(true),
            "cancel" | "quit" | "no" | "n" => return Ok(false),
            _ => {}
        }
    }
}

fn read_confirm_line() -> io::Result<String> {
    let mut line = String::new();
    let n = io::stdin().lock().read_line(&mut line)?;
    if n == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "no confirmation received (stdin closed)",
        ));
    }
    Ok(line)
}

fn hex_token(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

fn expand_home(path: &str) -> std::path::PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Ok(home) = std::env::var("HOME") {
            return std::path::PathBuf::from(home).join(rest);
        }
    }
    std::path::PathBuf::from(path)
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} {}", bytes, UNITS[unit])
    } else {
        format!("{:.1} {}", size, UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_size_formats() {
        assert_eq!(human_size(0), "0 B");
        assert!(human_size(1024).contains("KiB"));
        assert!(human_size(1024 * 1024).contains("MiB"));
    }

    #[test]
    fn expand_home_handles_tilde() {
        let home = std::env::var("HOME").unwrap();
        assert_eq!(
            expand_home("~/Backups"),
            std::path::PathBuf::from(home).join("Backups")
        );
        assert_eq!(
            expand_home("/abs/path"),
            std::path::PathBuf::from("/abs/path")
        );
    }
}
