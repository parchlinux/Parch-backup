//! Host metadata collection, home/key archival, and PolicyKit elevation.

use crate::pbar::SystemInfo;
use crate::utils;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::AtomicBool;

const GPG_DIR: &str = ".gnupg";
const SSH_DIR: &str = ".ssh";

pub const PRIVILEGE_BACKEND: &str = "pkexec";

// ---------------------------------------------------------------------------
// Host metadata
// ---------------------------------------------------------------------------

pub fn collect_system_info() -> SystemInfo {
    let mut distro = "Parch Linux".to_string();
    let mut release = "Unknown".to_string();

    if let Ok(content) = fs::read_to_string("/etc/os-release") {
        for line in content.lines() {
            if line.starts_with("NAME=") {
                distro = line
                    .trim_start_matches("NAME=")
                    .trim_matches('"')
                    .to_string();
            } else if line.starts_with("VERSION_ID=") {
                release = line
                    .trim_start_matches("VERSION_ID=")
                    .trim_matches('"')
                    .to_string();
            }
        }
    }

    let kernel = Command::new("uname")
        .arg("-r")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|_| "Linux".to_string());

    let arch = Command::new("uname")
        .arg("-m")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|_| "x86_64".to_string());

    let hostname = Command::new("hostname")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|_| "parch-desktop".to_string());

    SystemInfo {
        distro,
        release,
        kernel,
        arch,
        hostname,
    }
}

// ---------------------------------------------------------------------------
// Home directory & SSH/GPG keys
// ---------------------------------------------------------------------------

pub fn backup_home(
    workspace: &Path,
    home_dir: &Path,
    include_dir: &[String],
    exclude_dir: &[String],
    interrupted: &AtomicBool,
) -> io::Result<PathBuf> {
    let backup_file = workspace.join(format!("home_backup.{}", utils::ARCHIVE_EXT));
    if let Some(parent_dir) = backup_file.parent() {
        fs::create_dir_all(parent_dir)?;
    }

    utils::compress_directory(
        home_dir,
        &backup_file,
        Some(include_dir),
        Some(exclude_dir),
        interrupted,
    )
    .inspect_err(|e| eprintln!("Failed to backup home directory: {e}"))?;
    Ok(backup_file)
}

fn backup_dot_dir(
    workspace: &Path,
    home_dir: &Path,
    folder: &str,
    archive_stem: &str,
    label: &str,
    interrupted: &AtomicBool,
) -> io::Result<PathBuf> {
    let target_dir = home_dir.join(folder);
    let backup_file = workspace.join(format!("{archive_stem}.{}", utils::ARCHIVE_EXT));
    if !fs::symlink_metadata(&target_dir)?.is_dir() {
        return Err(io::Error::other(format!(
            "The {label} path must be a folder inside home"
        )));
    }
    if let Some(parent_dir) = backup_file.parent() {
        fs::create_dir_all(parent_dir)?;
    }
    utils::compress_directory(&target_dir, &backup_file, None, None, interrupted)?;
    Ok(backup_file)
}

pub fn backup_gpg_keys(
    workspace: &Path,
    home_dir: &Path,
    interrupted: &AtomicBool,
) -> io::Result<PathBuf> {
    backup_dot_dir(
        workspace,
        home_dir,
        GPG_DIR,
        "gnupg_backup",
        "GPG",
        interrupted,
    )
}

pub fn backup_ssh_keys(
    workspace: &Path,
    home_dir: &Path,
    interrupted: &AtomicBool,
) -> io::Result<PathBuf> {
    backup_dot_dir(
        workspace,
        home_dir,
        SSH_DIR,
        "ssh_backup",
        "SSH",
        interrupted,
    )
}

// ---------------------------------------------------------------------------
// Privilege elevation (pkexec)
// ---------------------------------------------------------------------------

pub fn is_privilege_available() -> bool {
    Command::new(PRIVILEGE_BACKEND)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub fn run_privileged(program: &str, args: &[&str]) -> io::Result<Output> {
    if !is_privilege_available() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "pkexec (polkit) is not available; cannot elevate privileges.",
        ));
    }
    Command::new(PRIVILEGE_BACKEND)
        .arg(program)
        .args(args)
        .output()
}
