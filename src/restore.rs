//! Archive verification, preview, and restore from `.pbar` files.

use std::fs::{self, File, FileTimes};
use std::io::{self, IsTerminal, Read};
use std::os::unix::fs::{symlink, DirBuilderExt};
use std::path::{Component, Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use crossbeam_channel::Sender;
use flate2::bufread::GzDecoder;
use tar::{Archive, Entry};

use crate::cli::RestoreArgs;
use crate::events::{BackupPhase, ProgressEvent};
use crate::network::{self, NetworkRecord};
use crate::packages;
use crate::pbar::{derive_argon2_key, PbarChunkReader, PbarHeader, PbarManifest};
use crate::utils;

const MAX_METADATA: u64 = 8 * 1024 * 1024;

pub fn inspect_header(path: &Path) -> io::Result<PbarHeader> {
    PbarHeader::read_from(File::open(path)?)
}

pub fn handle_restore_with_tx(
    args: &RestoreArgs,
    tx: Option<&Sender<ProgressEvent>>,
) -> io::Result<()> {
    restore_with_cancel(args, tx, &AtomicBool::new(false))
}

pub fn restore_with_cancel(
    args: &RestoreArgs,
    tx: Option<&Sender<ProgressEvent>>,
    canceled: &AtomicBool,
) -> io::Result<()> {
    utils::check_canceled(canceled)?;
    let path = utils::expand_user_path(&args.archive_path);
    let mut file = File::open(&path)?;
    let header = PbarHeader::read_from(&mut file)?;
    if u64::from(header.manifest_size) > MAX_METADATA {
        return Err(io::Error::other("Archive manifest is too large"));
    }

    let phase = |phase| {
        if let Some(tx) = tx {
            let _ = tx.send(ProgressEvent::PhaseChanged(phase));
        }
    };
    phase(BackupPhase::Scanning);
    let password;
    let key = if header.is_encrypted() {
        let value = match args.decrypt_key.as_deref().filter(|s| !s.is_empty()) {
            Some(password) => password,
            None if tx.is_none() && io::stdin().is_terminal() => {
                password = dialoguer::Password::new()
                    .with_prompt("Archive password")
                    .interact()
                    .map_err(io::Error::other)?;
                &password
            }
            None => return Err(io::Error::other("Enter the archive password")),
        };
        Some(derive_argon2_key(value.as_bytes(), &header.salt)?)
    } else {
        None
    };

    let mut reader = PbarChunkReader::new(
        utils::CancelReader(file, canceled),
        key,
        header.base_nonce,
    );
    let mut manifest_bytes = vec![0; header.manifest_size as usize];
    reader.read_exact(&mut manifest_bytes)?;
    let manifest = PbarManifest::from_json_slice(&manifest_bytes)?;
    let home = std::env::var_os("HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    let destination = args.dest.as_deref().map(utils::expand_user_path).or(home.clone());
    let stage_parent = destination
        .as_ref()
        .and_then(|path| path.ancestors().find(|p| p.is_dir()))
        .or(home.as_deref());
    let workspace = match stage_parent {
        Some(parent) => utils::private_workspace_in(".parch-restore-", parent),
        None => utils::private_workspace("parch-restore-"),
    }?;
    let staging = workspace.path();
    let mut archive = Archive::new(GzDecoder::new(io::BufReader::new(reader)));
    let mut apps = Vec::new();
    let mut flatpaks = Vec::new();
    let mut networks: Vec<NetworkRecord> = Vec::new();
    phase(BackupPhase::Restoring);

    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        if !is_relative(&path) || !entry.header().entry_type().is_file() {
            return Err(io::Error::other("Invalid archive entry"));
        }
        let subfolder = match path.to_str() {
            Some("manifest.json") => {
                if read_metadata(&mut entry)? != manifest_bytes {
                    return Err(io::Error::other("Archive manifests differ"));
                }
                continue;
            }
            Some("appsb/apps.txt") => {
                apps = read_list(&mut entry)?;
                continue;
            }
            Some("flatpakb/flatpak_apps.txt") => {
                flatpaks = read_list(&mut entry)?;
                continue;
            }
            Some("wifib/networks.json") => {
                networks = serde_json::from_slice(&read_metadata(&mut entry)?)?;
                continue;
            }
            Some("homeb/home_backup.tar.gz" | "homeb/custom_files.tar.gz") => staging.to_path_buf(),
            Some("sshb/ssh_backup.tar.gz") => staging.join(".ssh"),
            Some("gnupgb/gnupg_backup.tar.gz") => staging.join(".gnupg"),
            _ => {
                return Err(io::Error::other(format!(
                    "Unknown archive entry {}",
                    path.display()
                )))
            }
        };
        if let Some(tx) = tx {
            let _ = tx.send(ProgressEvent::FileProgress {
                file_name: path.display().to_string(),
                bytes_processed: entry.size(),
            });
        }
        unpack_component(&mut entry, &subfolder)?;
    }
    finish_gzip(archive.into_inner())?;
    packages::validate_packages(&apps)?;
    packages::validate_flatpak_refs(&flatpaks)?;

    let files = walkdir::WalkDir::new(staging)
        .min_depth(1)
        .into_iter()
        .collect::<Result<Vec<_>, _>>()?;
    let summary = format!(
        "{} · {} file entries · {} packages · {} Flatpaks · {} Wi-Fi profiles",
        manifest.creator,
        files.len(),
        apps.len(),
        flatpaks.len(),
        networks.len()
    );
    if args.preview {
        let paths = files.iter().map(|entry| {
            entry
                .path()
                .strip_prefix(staging)
                .map(|p| p.to_string_lossy().into_owned())
                .map_err(io::Error::other)
        });
        if let Some(tx) = tx {
            let paths = paths.take(1000).collect::<io::Result<Vec<_>>>()?;
            let _ = tx.send(ProgressEvent::Preview {
                summary: summary.clone(),
                paths,
            });
        } else {
            for path in paths {
                println!("{}", path?);
            }
        }
        return complete(tx, summary);
    }

    utils::check_canceled(canceled)?;
    let target = destination.ok_or_else(|| io::Error::other("Home folder is unavailable"))?;
    fs::create_dir_all(&target)?;
    let target = target.canonicalize()?;

    for entry in &files {
        let relative = entry
            .path()
            .strip_prefix(staging)
            .map_err(io::Error::other)?;
        check_destination(
            &target,
            relative,
            entry.file_type().is_dir(),
            args.overwrite,
        )?;
    }
    phase(BackupPhase::ApplyingRestore);
    let mut created_dirs = Vec::new();
    for entry in &files {
        utils::check_canceled(canceled)?;
        let relative = entry
            .path()
            .strip_prefix(staging)
            .map_err(io::Error::other)?;
        let is_dir = entry.file_type().is_dir();
        check_destination(&target, relative, is_dir, args.overwrite)?;
        let dest = target.join(relative);
        if is_dir {
            if !dest.exists() {
                fs::DirBuilder::new().mode(0o700).create(&dest)?;
                created_dirs.push((dest, entry.metadata()?));
            }
        } else {
            publish_entry(entry.path(), &dest, args.overwrite, canceled)?;
        }
    }

    for (path, metadata) in created_dirs.into_iter().rev() {
        let directory = File::open(path)?;
        directory.set_times(FileTimes::new().set_modified(metadata.modified()?))?;
        directory.set_permissions(metadata.permissions())?;
    }

    let mut warnings = Vec::new();
    if args.dest.is_none() {
        let mut failures = Vec::new();
        utils::check_canceled(canceled)?;
        if !apps.is_empty() {
            match packages::restore_installed_apps(&apps) {
                Ok(skipped) if !skipped.is_empty() => {
                    let msg = format!(
                        "Skipped local or unavailable packages ({}): {}",
                        skipped.len(),
                        skipped.join(", ")
                    );
                    eprintln!("Warning: {msg}");
                    if let Some(tx) = tx {
                        let _ = tx.send(ProgressEvent::Warning(msg.clone()));
                    }
                    warnings.push(msg);
                }
                Ok(_) => {}
                Err(error) => {
                    failures.push(format!("Packages: {error}"));
                }
            }
        }
        utils::check_canceled(canceled)?;
        if !flatpaks.is_empty() {
            if let Err(error) = packages::restore_installed_flatpak_apps(&flatpaks) {
                failures.push(format!("Flatpaks: {error}"));
            }
        }
        utils::check_canceled(canceled)?;
        if !networks.is_empty() {
            if let Err(error) = network::import_networks(&networks) {
                failures.push(format!("Wi-Fi profiles: {error}"));
            }
        }
        if !failures.is_empty() {
            return Err(io::Error::other(format!(
                "Files restored to {}. Some items failed: {}",
                target.display(),
                failures.join("; ")
            )));
        }
    }
    let final_msg = if warnings.is_empty() {
        format!("Restore finished in {}", target.display())
    } else {
        format!(
            "Restore finished in {} with warnings: {}",
            target.display(),
            warnings.join("; ")
        )
    };
    complete(tx, final_msg)
}

fn complete(tx: Option<&Sender<ProgressEvent>>, message: String) -> io::Result<()> {
    println!("{message}");
    if let Some(tx) = tx {
        let _ = tx.send(ProgressEvent::StatusMessage(message));
        let _ = tx.send(ProgressEvent::Completed);
    }
    Ok(())
}

pub fn handle_restore(args: &RestoreArgs) -> io::Result<()> {
    let canceled = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&canceled);
    ctrlc::set_handler(move || flag.store(true, Ordering::Relaxed)).map_err(io::Error::other)?;
    restore_with_cancel(args, None, &canceled)
}

fn is_relative(path: &Path) -> bool {
    !path.as_os_str().is_empty() && path.components().all(|c| matches!(c, Component::Normal(_)))
}

fn unpack_component<R: Read>(entry: &mut Entry<'_, R>, destination: &Path) -> io::Result<()> {
    if !destination.exists() {
        fs::DirBuilder::new().mode(0o700).create(destination)?;
    }
    if !fs::symlink_metadata(destination)?.is_dir() {
        return Err(io::Error::other(
            "Archive component overlaps a file or link",
        ));
    }
    let decoder = GzDecoder::new(io::BufReader::new(entry));
    let mut archive = Archive::new(decoder);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let kind = entry.header().entry_type();
        let path = entry.path()?;
        if !is_relative(&path) || !(kind.is_dir() || kind.is_file() || kind.is_symlink()) {
            return Err(io::Error::other("Unsupported file in backup"));
        }
        check_destination(destination, &path, kind.is_dir(), true)?;
        if !entry.unpack_in(destination)? {
            return Err(io::Error::other("File is outside the restore folder"));
        }
    }
    finish_gzip(archive.into_inner())
}

fn finish_gzip<R: io::BufRead>(mut decoder: GzDecoder<R>) -> io::Result<()> {
    io::copy(&mut decoder, &mut io::sink())?;
    let mut input = decoder.into_inner();
    if !input.fill_buf()?.is_empty() {
        return Err(io::Error::other("Unexpected data after the archive"));
    }
    Ok(())
}

fn read_metadata<R: Read>(entry: &mut Entry<'_, R>) -> io::Result<Vec<u8>> {
    if entry.size() > MAX_METADATA || !entry.header().entry_type().is_file() {
        return Err(io::Error::other("Invalid archive metadata"));
    }
    let mut bytes = Vec::new();
    entry.read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn read_list<R: Read>(entry: &mut Entry<'_, R>) -> io::Result<Vec<String>> {
    let contents = String::from_utf8(read_metadata(entry)?).map_err(io::Error::other)?;
    Ok(contents
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect())
}

fn check_destination(
    root: &Path,
    relative: &Path,
    directory: bool,
    overwrite: bool,
) -> io::Result<()> {
    let mut path = root.to_path_buf();
    let mut parts = relative.components().peekable();
    while let Some(part) = parts.next() {
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(meta) if parts.peek().is_some() || directory => {
                if !meta.is_dir() {
                    return Err(io::Error::other(format!(
                        "Expected a folder at {}",
                        path.display()
                    )));
                }
            }
            Ok(meta) if overwrite && (meta.is_file() || meta.is_symlink()) => {}
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} already exists", path.display()),
                ))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

fn publish_entry(
    source: &Path,
    destination: &Path,
    overwrite: bool,
    canceled: &AtomicBool,
) -> io::Result<()> {
    let parent = destination
        .parent()
        .ok_or_else(|| io::Error::other("Missing restore folder"))?;
    let metadata = fs::symlink_metadata(source)?;
    if metadata.is_symlink() {
        let link = fs::read_link(source)?;
        if overwrite {
            let workspace = tempfile::tempdir_in(parent)?;
            let temp = workspace.path().join("link");
            symlink(link, &temp)?;
            fs::rename(temp, destination)
        } else {
            symlink(link, destination)
        }
    } else {
        let mut pending = tempfile::NamedTempFile::new_in(parent)?;
        io::copy(
            &mut utils::CancelReader(File::open(source)?, canceled),
            pending.as_file_mut(),
        )?;
        pending
            .as_file()
            .set_times(FileTimes::new().set_modified(metadata.modified()?))?;
        pending.as_file().set_permissions(metadata.permissions())?;
        if overwrite {
            pending.persist(destination).map_err(|error| error.error)?;
        } else {
            pending
                .persist_noclobber(destination)
                .map_err(|error| error.error)?;
        }
        Ok(())
    }
}
