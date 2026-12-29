use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use crate::utils::compression;

const GPG_DIR: &str = ".gnupg";
const SSH_DIR: &str = ".ssh";

/// Backs up the user's GPG keys.
pub fn backup_gpg_keys(
    workspace: &Path,
    home_dir: &Path,
    interrupted: &AtomicBool,
) -> io::Result<PathBuf> {
    let gpg_path = home_dir.join(GPG_DIR);
    let file_extension = compression::ARCHIVE_EXT;
    let file_name = format!("gnupg_backup.{}", file_extension);
    let backup_file = workspace.join(file_name);
    if !fs::symlink_metadata(&gpg_path)?.is_dir() {
        return Err(io::Error::other(
            "The GPG path must be a folder inside home",
        ));
    }
    // Ensure the parent directory exists
    if let Some(parent_dir) = backup_file.parent() {
        fs::create_dir_all(parent_dir)?;
    }

    // Compress the GPG directory
    compression::compress_directory(&gpg_path, &backup_file, None, None, interrupted)?;

    Ok(backup_file)
}

/// Backs up the user's SSH keys.
pub fn backup_ssh_keys(
    workspace: &Path,
    home_dir: &Path,
    interrupted: &AtomicBool,
) -> io::Result<PathBuf> {
    let ssh_path = home_dir.join(SSH_DIR);
    let file_extension = compression::ARCHIVE_EXT;
    let file_name = format!("ssh_backup.{}", file_extension);
    let backup_file = workspace.join(file_name);
    if !fs::symlink_metadata(&ssh_path)?.is_dir() {
        return Err(io::Error::other(
            "The SSH path must be a folder inside home",
        ));
    }
    // Ensure the parent directory exists
    if let Some(parent_dir) = backup_file.parent() {
        fs::create_dir_all(parent_dir)?;
    }

    // Compress the SSH directory
    compression::compress_directory(&ssh_path, &backup_file, None, None, interrupted)?;

    Ok(backup_file)
}
