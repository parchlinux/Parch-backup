use chrono::Utc;
use flate2::write::GzEncoder;
use flate2::Compression;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::cli::BackupArgs;
use crate::pbar::manifest::{
    ArchiveContents, ComponentInfo, HomeInfo, KeysInfo, NetworkInfo, PbarManifest, SecurityInfo,
};
use crate::pbar::{derive_argon2_key, PbarChunkWriter, PbarHeader};
use crate::system::info::collect_system_info;

pub const PBAR_EXT: &str = "pbar";

/// Where a backup component's data lives while the archive is being built.
#[derive(Debug, Clone)]
pub enum ComponentData {
    /// Data on disk owned by the job workspace.
    File(PathBuf),
    /// In-memory data (e.g. the Wi-Fi profile JSON), never written to disk.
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

pub fn expand_user_path(p: &str) -> PathBuf {
    if p.starts_with("~/") || p == "~" {
        if let Ok(home) = std::env::var("HOME") {
            if p == "~" {
                return PathBuf::from(home);
            } else {
                return PathBuf::from(home).join(&p[2..]);
            }
        }
    }
    PathBuf::from(p)
}

/// Consolidates individual backup files into a single `.pbar` container archive.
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
    crate::utils::check_canceled(canceled)?;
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
    let archive_name = format!("backup-{}-{}.{}", timestamp, flags_str, PBAR_EXT);

    let raw_archive_dir = args.archive_path.as_deref().unwrap_or("~/Backups");
    let archive_dir = expand_user_path(raw_archive_dir);

    if !archive_dir.exists() {
        fs::create_dir_all(&archive_dir)?;
        println!("Created directory: {}", archive_dir.display());
    }

    let archive_path = archive_dir.join(&archive_name);
    let mut pending = tempfile::NamedTempFile::new_in(&archive_dir)?;

    // Build PbarManifest
    let sys_info = collect_system_info();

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
            "gnupgb" => {
                gpg_included = true;
            }
            "sshb" => {
                ssh_included = true;
            }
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

    let manifest_bytes = manifest.to_json_bytes().map_err(|e| {
        io::Error::new(io::ErrorKind::InvalidData, format!("Manifest error: {}", e))
    })?;

    // Prepare PbarHeader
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

    // 1. Write PBAR Header in plaintext at the start of the file.
    //    It must never go through the (possibly encrypted) chunk writer,
    //    since the salt and base nonce inside it are required to derive
    //    the key and construct the reader on the restore side.
    let archive_file = pending.as_file_mut();
    header.write_to(&mut *archive_file)?;

    let mut pbar_writer = PbarChunkWriter::new(archive_file, derived_key, header.base_nonce);

    // 2. Write Manifest bytes through the chunk writer (encrypted when enabled)
    pbar_writer.write_all(&manifest_bytes)?;

    // 3. Write POSIX inner tarball compressed stream into payload
    {
        let enc = GzEncoder::new(&mut pbar_writer, Compression::default());
        let mut tar_builder = tar::Builder::new(enc);

        // Add manifest.json as first file in tarball
        let mut manifest_header = tar::Header::new_gnu();
        manifest_header.set_size(manifest_bytes.len() as u64);
        manifest_header.set_mode(0o644);
        manifest_header.set_cksum();
        tar_builder.append_data(&mut manifest_header, "manifest.json", &manifest_bytes[..])?;

        // Add each backup component to tarball
        for meta in components {
            crate::utils::check_canceled(canceled)?;
            let file_name = match &meta.data {
                ComponentData::File(p) => p.file_name().unwrap().to_os_string(),
                ComponentData::Bytes { name, .. } => std::ffi::OsString::from(*name),
            };
            let subdir = meta.category;
            let path_in_archive = Path::new(subdir).join(file_name);

            match &meta.data {
                ComponentData::File(path) => {
                    let file = File::open(path)?;
                    let mut header = tar::Header::new_gnu();
                    header.set_metadata(&file.metadata()?);
                    tar_builder.append_data(
                        &mut header,
                        &path_in_archive,
                        crate::utils::CancelReader(file, canceled),
                    )?;
                }
                ComponentData::Bytes { data, .. } => {
                    // 0600: in-memory components (Wi-Fi profiles) hold secrets
                    // and must not be readable outside the archive.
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
    crate::utils::check_canceled(canceled)?;
    pending
        .persist_noclobber(&archive_path)
        .map_err(|e| e.error)?;

    println!(
        "PBAR archive created successfully: {}",
        archive_path.display()
    );
    Ok(archive_path)
}
