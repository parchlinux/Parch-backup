use crate::utils::compression;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// Backs up the user's home directory (or selected subdirectories within it).
pub fn backup_home(
    workspace: &Path,
    home_dir: &Path,
    include_dir: &[String],
    exclude_dir: &[String],
    interrupted: &AtomicBool,
) -> io::Result<PathBuf> {
    let file_extension = compression::ARCHIVE_EXT;
    let file_name = format!("home_backup.{}", file_extension);
    let backup_file = workspace.join(file_name);

    // Ensure the parent directory exists
    if let Some(parent_dir) = backup_file.parent() {
        fs::create_dir_all(parent_dir)?;
    }

    // Compress the home directory (or selected paths)
    match compression::compress_directory(
        home_dir,
        &backup_file,
        Some(include_dir),
        Some(exclude_dir),
        interrupted,
    ) {
        Ok(_) => Ok(backup_file),
        Err(e) => {
            eprintln!("Failed to backup home directory: {}", e);
            Err(e)
        }
    }
}
