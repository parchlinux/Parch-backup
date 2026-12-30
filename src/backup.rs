//! Backup collection and consolidation into a single `.pbar` archive.

use chrono::Utc;
use crossbeam_channel::Sender;
use dialoguer::{Confirm, Password};
use flate2::write::GzEncoder;
use flate2::Compression;
use std::fs::{self, File};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::cli::BackupArgs;
use crate::events::{BackupPhase, ProgressEvent};
use crate::network;
use crate::packages;
use crate::pbar::{
    derive_argon2_key, ArchiveContents, ComponentInfo, HomeInfo, KeysInfo, NetworkInfo,
    PbarChunkWriter, PbarHeader, PbarManifest, SecurityInfo,
};
use crate::system;
use crate::utils;

pub const PBAR_EXT: &str = "pbar";

/// Where a backup component's data lives while the archive is being built.
#[derive(Debug, Clone)]
pub enum ComponentData {
    /// Data on disk owned by the job workspace.
    File(PathBuf),
    /// In-memory data (e.g. Wi-Fi profile JSON), never written to disk.
    Bytes { name: &'static str, data: Vec<u8> },
}

#[derive(Debug, Clone)]
pub struct BackupComponentMeta {
    pub category: &'static str,
    pub data: ComponentData,
    pub count: usize,
    pub size_bytes: u64,
    pub extra_info: Option<String>,
}

pub(crate) fn has_selection(args: &BackupArgs) -> bool {
    args.apps || args.home || args.flatpak || args.keys || args.networks
}

pub(crate) fn file_component(
    category: &'static str,
    path: PathBuf,
    count: usize,
    extra_info: Option<String>,
) -> io::Result<BackupComponentMeta> {
    Ok(BackupComponentMeta {
        category,
        size_bytes: fs::metadata(&path)?.len(),
        data: ComponentData::File(path),
        count,
        extra_info,
    })
}

pub(crate) fn collect_components(
    args: &BackupArgs,
    workspace: &Path,
    interrupted: &AtomicBool,
    tx: Option<&Sender<ProgressEvent>>,
) -> io::Result<Vec<BackupComponentMeta>> {
    utils::check_canceled(interrupted)?;
    let mut components = Vec::new();
    let phase = |phase| {
        if let Some(tx) = tx {
            let _ = tx.send(ProgressEvent::PhaseChanged(phase));
        }
    };
    phase(BackupPhase::Scanning);

    if args.networks {
        phase(BackupPhase::Networks);
        let records = network::export_networks()?;
        let data = serde_json::to_vec(&records)?;
        components.push(BackupComponentMeta {
            category: "wifib",
            count: records.len(),
            size_bytes: data.len() as u64,
            data: ComponentData::Bytes {
                name: "networks.json",
                data,
            },
            extra_info: None,
        });
    }
    utils::check_canceled(interrupted)?;
    if args.apps {
        phase(BackupPhase::Packages);
        let (file, count, manager) = packages::list_installed_apps(workspace)?;
        components.push(file_component("appsb", file, count, Some(manager))?);
    }
    utils::check_canceled(interrupted)?;
    if args.home || args.keys {
        let home_dir = std::env::var_os("HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| io::Error::other("Home folder is unavailable"))?;
        let home_dir = home_dir.canonicalize()?;
        if args.home {
            phase(BackupPhase::Home);
            let mut excludes = args.exclude_dir.clone();
            excludes.push(workspace.to_string_lossy().into_owned());
            let destination =
                utils::expand_user_path(args.archive_path.as_deref().unwrap_or("~/Backups"));
            let destination = fs::canonicalize(destination)?;
            if destination != home_dir && destination.starts_with(&home_dir) {
                excludes.push(destination.to_string_lossy().into_owned());
            }
            let file = system::backup_home(
                workspace,
                &home_dir,
                &args.include_dir,
                &excludes,
                interrupted,
            )?;
            components.push(file_component("homeb", file, 1, None)?);
        }
        if args.keys {
            phase(BackupPhase::Keys);
            let gpg = home_dir.join(".gnupg").try_exists()?;
            let ssh = home_dir.join(".ssh").try_exists()?;
            if !gpg && !ssh {
                return Err(io::Error::other("No SSH or GPG folders found"));
            }
            if gpg {
                let file = system::backup_gpg_keys(workspace, &home_dir, interrupted)?;
                components.push(file_component("gnupgb", file, 1, None)?);
            }
            if ssh {
                let file = system::backup_ssh_keys(workspace, &home_dir, interrupted)?;
                components.push(file_component("sshb", file, 1, None)?);
            }
        }
    }
    utils::check_canceled(interrupted)?;
    if args.flatpak {
        phase(BackupPhase::Flatpaks);
        let (file, count) = packages::list_installed_flatpak_apps(workspace)?;
        components.push(file_component("flatpakb", file, count, None)?);
    }
    if interrupted.load(Ordering::Relaxed) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Backup canceled",
        ));
    }
    Ok(components)
}

pub fn handle_backup(args: &BackupArgs) -> io::Result<()> {
    handle_backup_with_tx(args, None).map(|_| ())
}

pub fn handle_backup_with_tx(
    args: &BackupArgs,
    tx: Option<&Sender<ProgressEvent>>,
) -> io::Result<PathBuf> {
    let interrupted = Arc::new(AtomicBool::new(false));
    if tx.is_none() {
        let flag = Arc::clone(&interrupted);
        ctrlc::set_handler(move || flag.store(true, Ordering::Relaxed))
            .map_err(io::Error::other)?;
    }
    backup_with_cancel(args, tx, &interrupted)
}

pub fn backup_with_cancel(
    args: &BackupArgs,
    tx: Option<&Sender<ProgressEvent>>,
    interrupted: &AtomicBool,
) -> io::Result<PathBuf> {
    let result = run_backup(args, tx, interrupted);
    if let Some(tx) = tx {
        let event = match &result {
            Ok(path) => ProgressEvent::StatusMessage(format!("Backup saved to {}", path.display())),
            Err(error) => ProgressEvent::Error(error.to_string()),
        };
        let _ = tx.send(event);
        if result.is_ok() {
            let _ = tx.send(ProgressEvent::Completed);
        }
    }
    result
}

fn run_backup(
    args: &BackupArgs,
    tx: Option<&Sender<ProgressEvent>>,
    interrupted: &AtomicBool,
) -> io::Result<PathBuf> {
    let mut args = args.clone();
    if !has_selection(&args) {
        if tx.is_some() || !io::stdin().is_terminal() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Select at least one backup item",
            ));
        }
        if !Confirm::new()
            .with_prompt("Back up home files, installed apps and keys")
            .interact()
            .map_err(io::Error::other)?
        {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Backup canceled",
            ));
        }
        args.apps = true;
        args.home = true;
        args.keys = std::env::var_os("HOME")
            .map(PathBuf::from)
            .is_some_and(|home| home.join(".ssh").is_dir() || home.join(".gnupg").is_dir());
        args.flatpak = packages::is_flatpak_installed();
    }
    if args.encrypt && args.encrypt_key.is_none() {
        args.encrypt_key = Some(
            Password::new()
                .with_prompt("Backup password")
                .with_confirmation("Confirm password", "Passwords differ")
                .interact()
                .map_err(io::Error::other)?,
        );
    }
    let destination = utils::expand_user_path(args.archive_path.as_deref().unwrap_or("~/Backups"));
    fs::create_dir_all(&destination)?;
    let destination = destination.canonicalize()?;
    let workspace = utils::private_workspace_in(".parch-backup-", &destination)?;
    let components = collect_components(&args, workspace.path(), interrupted, tx)?;
    if let Some(tx) = tx {
        let _ = tx.send(ProgressEvent::PhaseChanged(BackupPhase::Compressing));
    }
    consolidate_with_cancel(&components, &args, interrupted)
}

/// Consolidates individual backup components into a single `.pbar` archive.
pub fn consolidate_backups(
    components: &[BackupComponentMeta],
    args: &BackupArgs,
) -> io::Result<PathBuf> {
    consolidate_with_cancel(components, args, &AtomicBool::new(false))
}

pub(crate) fn consolidate_with_cancel(
    components: &[BackupComponentMeta],
    args: &BackupArgs,
    canceled: &AtomicBool,
) -> io::Result<PathBuf> {
    utils::check_canceled(canceled)?;
    if components.is_empty() {
        return Err(io::Error::other("No backup components to save"));
    }
    let timestamp = Utc::now().format("%Y-%m-%d-%H-%M-%S-%9f").to_string();
    let mut flags_str = String::new();
    if args.apps {
        flags_str.push('a');
    }
    if args.home {
        flags_str.push('h');
    }
    if args.keys {
        flags_str.push('k');
    }
    if args.flatpak {
        flags_str.push('f');
    }
    if args.encrypt {
        flags_str.push('e');
    }
    if args.networks {
        flags_str.push('w');
    }
    let archive_name = format!("backup-{timestamp}-{flags_str}.{PBAR_EXT}");

    let raw_archive_dir = args.archive_path.as_deref().unwrap_or("~/Backups");
    let archive_dir = utils::expand_user_path(raw_archive_dir);
    if !archive_dir.exists() {
        fs::create_dir_all(&archive_dir)?;
        println!("Created directory: {}", archive_dir.display());
    }

    let archive_path = archive_dir.join(&archive_name);
    let mut pending = tempfile::NamedTempFile::new_in(&archive_dir)?;

    let sys_info = system::collect_system_info();
    let mut apps_info = ComponentInfo {
        included: false,
        count: 0,
        package_manager: None,
        file_path: None,
    };
    let mut flatpak_info = ComponentInfo {
        included: false,
        count: 0,
        package_manager: None,
        file_path: None,
    };
    let mut home_info = HomeInfo {
        included: false,
        uncompressed_size_bytes: 0,
        file_path: None,
    };
    let mut gpg_included = false;
    let mut ssh_included = false;
    let mut wifib_info = NetworkInfo {
        included: false,
        count: 0,
        file_path: None,
    };

    for meta in components {
        match meta.category {
            "appsb" => {
                apps_info.included = true;
                apps_info.count = meta.count;
                apps_info.package_manager = meta.extra_info.clone();
                apps_info.file_path = Some("appsb/apps.txt".to_string());
            }
            "flatpakb" => {
                flatpak_info.included = true;
                flatpak_info.count = meta.count;
                flatpak_info.file_path = Some("flatpakb/flatpak_apps.txt".to_string());
            }
            "homeb" => {
                home_info.included = true;
                home_info.uncompressed_size_bytes = meta.size_bytes;
                home_info.file_path = match &meta.data {
                    ComponentData::File(path) => path
                        .file_name()
                        .map(|name| format!("homeb/{}", name.to_string_lossy())),
                    ComponentData::Bytes { name, .. } => Some(format!("homeb/{name}")),
                };
            }
            "wifib" => {
                wifib_info.included = true;
                wifib_info.count = meta.count;
                wifib_info.file_path = Some("wifib/networks.json".to_string());
            }
            "gnupgb" => gpg_included = true,
            "sshb" => ssh_included = true,
            _ => {}
        }
    }

    let manifest = PbarManifest {
        format_version: "1.2".to_string(),
        created_at: Utc::now().to_rfc3339(),
        creator: "Parch Backup v0.1.0".to_string(),
        security: SecurityInfo {
            encrypted: args.encrypt,
            signed: false,
            signature_type: "None".to_string(),
            kdf: "Argon2id".to_string(),
            cipher: if args.encrypt { "AES-256-GCM" } else { "None" }.to_string(),
        },
        system_info: sys_info,
        archive_contents: ArchiveContents {
            apps: apps_info,
            flatpak: flatpak_info,
            home_dotfiles: home_info,
            keys: KeysInfo {
                included: gpg_included || ssh_included,
                gpg_keys: gpg_included,
                ssh_keys: ssh_included,
            },
            systemd_services: ComponentInfo {
                included: false,
                count: 0,
                package_manager: None,
                file_path: None,
            },
            wifib: wifib_info,
        },
    };

    let manifest_bytes = manifest
        .to_json_bytes()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("Manifest error: {e}")))?;

    let header = PbarHeader::new(args.encrypt, true, manifest_bytes.len() as u32);
    let derived_key = if args.encrypt {
        if let Some(pass) = args
            .encrypt_key
            .as_ref()
            .filter(|password| !password.is_empty())
        {
            Some(derive_argon2_key(pass.as_bytes(), &header.salt)?)
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Encryption enabled but no key provided.",
            ));
        }
    } else {
        None
    };

    // Write the plaintext header first; restore needs the salt and base nonce
    // before constructing the chunk reader.
    let archive_file = pending.as_file_mut();
    header.write_to(&mut *archive_file)?;

    let mut pbar_writer = PbarChunkWriter::new(archive_file, derived_key, header.base_nonce);
    pbar_writer.write_all(&manifest_bytes)?;

    {
        let enc = GzEncoder::new(&mut pbar_writer, Compression::default());
        let mut tar_builder = tar::Builder::new(enc);

        let mut manifest_header = tar::Header::new_gnu();
        manifest_header.set_size(manifest_bytes.len() as u64);
        manifest_header.set_mode(0o644);
        manifest_header.set_cksum();
        tar_builder.append_data(&mut manifest_header, "manifest.json", &manifest_bytes[..])?;

        for meta in components {
            utils::check_canceled(canceled)?;
            let file_name = match &meta.data {
                ComponentData::File(p) => p.file_name().unwrap().to_os_string(),
                ComponentData::Bytes { name, .. } => std::ffi::OsString::from(*name),
            };
            let path_in_archive = Path::new(meta.category).join(file_name);

            match &meta.data {
                ComponentData::File(path) => {
                    let file = File::open(path)?;
                    let mut header = tar::Header::new_gnu();
                    header.set_metadata(&file.metadata()?);
                    tar_builder.append_data(
                        &mut header,
                        &path_in_archive,
                        utils::CancelReader(file, canceled),
                    )?;
                }
                ComponentData::Bytes { data, .. } => {
                    let mut header = tar::Header::new_gnu();
                    header.set_size(data.len() as u64);
                    header.set_mode(0o600);
                    header.set_cksum();
                    tar_builder.append_data(&mut header, &path_in_archive, &data[..])?;
                }
            }
        }

        tar_builder.into_inner()?.finish()?;
    }

    pbar_writer.finish()?.sync_all()?;
    utils::check_canceled(canceled)?;
    pending
        .persist_noclobber(&archive_path)
        .map_err(|e| e.error)?;

    println!(
        "PBAR archive created successfully: {}",
        archive_path.display()
    );
    Ok(archive_path)
}
