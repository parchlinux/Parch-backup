//! Transfer `.pbar` archives over SSH using the system `rsync` binary.
//!
//! Uses `--partial` for resumable transfers and `--info=progress2` for live
//! cumulative progress without adding any networking dependencies.

use std::fs;
use std::io::{self, BufRead, BufReader, Read};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crossbeam_channel::Sender;

use crate::events::{BackupPhase, ProgressEvent};
use crate::restore;
use crate::utils;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferDirection {
    Send,
    Receive,
}

#[derive(Debug, Clone)]
pub struct TransferArgs {
    pub direction: TransferDirection,
    /// Local `.pbar` file (for Send) or local destination folder (for Receive).
    pub local_path: String,
    /// Remote SSH target, e.g. `user@192.168.1.20`.
    pub remote_host: String,
    /// Remote destination folder (for Send) or remote file/folder (for Receive).
    pub remote_path: String,
    /// Optional SSH port (defaults to 22 when `None` or `Some(22)`).
    pub port: Option<u16>,
}

pub fn is_rsync_available() -> bool {
    Command::new("rsync")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

pub fn validate_args(args: &TransferArgs) -> io::Result<()> {
    let host = args.remote_host.trim();
    if host.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Enter a remote host (for example user@192.168.1.20)",
        ));
    }
    if host.starts_with('-')
        || host
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == ':')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Remote host must look like user@192.168.1.20 without spaces or colons",
        ));
    }

    let remote_path = args.remote_path.trim();
    if remote_path.is_empty() || remote_path.chars().any(char::is_control) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Enter a valid remote path",
        ));
    }

    if args.port == Some(0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "SSH port must be between 1 and 65535",
        ));
    }

    let local = utils::expand_user_path(args.local_path.trim());
    match args.direction {
        TransferDirection::Send => {
            if args.local_path.trim().is_empty() || !local.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "Choose a valid .pbar backup file to send",
                ));
            }
            restore::inspect_header(&local).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Selected file is not a valid .pbar backup: {e}"),
                )
            })?;
        }
        TransferDirection::Receive => {
            if args.local_path.trim().is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Choose a local destination folder",
                ));
            }
        }
    }

    Ok(())
}

/// Builds the argument list passed to `rsync` (no shell interpolation).
pub fn build_rsync_args(args: &TransferArgs) -> Vec<String> {
    let mut ssh_cmd = String::from("ssh -o ConnectTimeout=10 -o StrictHostKeyChecking=accept-new");
    if let Some(port) = args.port.filter(|&p| p != 22) {
        ssh_cmd.push_str(&format!(" -p {port}"));
    }

    let local = utils::expand_user_path(args.local_path.trim())
        .to_string_lossy()
        .into_owned();
    let remote = format!("{}:{}", args.remote_host.trim(), args.remote_path.trim());

    let (src, dst) = match args.direction {
        TransferDirection::Send => (local, remote),
        TransferDirection::Receive => (
            remote,
            if local.ends_with('/') {
                local
            } else {
                format!("{local}/")
            },
        ),
    };

    vec![
        "-ah".to_string(),
        "--partial".to_string(),
        "--no-inc-recursive".to_string(),
        "--info=progress2".to_string(),
        "-e".to_string(),
        ssh_cmd,
        "--".to_string(),
        src,
        dst,
    ]
}

/// Runs an `rsync` transfer from the CLI, inheriting stdin/stdout/stderr so
/// interactive SSH password prompts work directly in the terminal.
pub fn handle_transfer(args: &TransferArgs) -> io::Result<()> {
    if !is_rsync_available() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "rsync is not installed. Install it with: sudo pacman -S rsync",
        ));
    }
    validate_args(args)?;

    if args.direction == TransferDirection::Receive {
        let local = utils::expand_user_path(args.local_path.trim());
        fs::create_dir_all(&local)?;
    }

    let rsync_args = build_rsync_args(args);
    let status = Command::new("rsync")
        .args(&rsync_args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()?;

    if status.success() {
        println!("Transfer complete");
        Ok(())
    } else {
        Err(io::Error::other(format!("rsync exited with {status}")))
    }
}

/// Runs an `rsync` transfer in the background, reporting cumulative progress
/// through `tx` and supporting cancellation via `canceled`.
pub fn transfer_with_cancel(
    args: &TransferArgs,
    tx: &Sender<ProgressEvent>,
    canceled: &AtomicBool,
) -> io::Result<()> {
    if !is_rsync_available() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "rsync is not installed. Install it with: sudo pacman -S rsync",
        ));
    }
    validate_args(args)?;

    if args.direction == TransferDirection::Receive {
        let local = utils::expand_user_path(args.local_path.trim());
        fs::create_dir_all(&local)?;
    }

    let _ = tx.send(ProgressEvent::PhaseChanged(BackupPhase::Transferring));
    let rsync_args = build_rsync_args(args);

    let mut child = Command::new("rsync")
        .args(&rsync_args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| io::Error::other(format!("Failed to start rsync: {e}")))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("Failed to capture rsync stdout"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("Failed to capture rsync stderr"))?;

    let tx_out = tx.clone();
    let stdout_thread = thread::spawn(move || {
        read_cr_lf_lines(stdout, |line| {
            let line = line.trim();
            if line.is_empty() {
                return;
            }
            if let Some(fraction) = parse_progress_fraction(line) {
                let _ = tx_out.send(ProgressEvent::TransferProgress {
                    fraction: Some(fraction),
                    detail: normalize_spaces(line),
                });
            }
        });
    });

    let stderr_buf = Arc::new(std::sync::Mutex::new(String::new()));
    let stderr_clone = Arc::clone(&stderr_buf);
    let stderr_thread = thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if let Ok(mut buf) = stderr_clone.lock() {
                if !buf.is_empty() {
                    buf.push('\n');
                }
                buf.push_str(&line);
            }
        }
    });

    let status = loop {
        if canceled.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout_thread.join();
            let _ = stderr_thread.join();
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "Transfer canceled",
            ));
        }
        match child.try_wait()? {
            Some(status) => break status,
            None => thread::sleep(Duration::from_millis(80)),
        }
    };

    let _ = stdout_thread.join();
    let _ = stderr_thread.join();

    if status.success() {
        let message = match args.direction {
            TransferDirection::Send => format!(
                "Sent to {}:{}",
                args.remote_host.trim(),
                args.remote_path.trim()
            ),
            TransferDirection::Receive => format!(
                "Received into {}",
                utils::expand_user_path(args.local_path.trim()).display()
            ),
        };
        let _ = tx.send(ProgressEvent::StatusMessage(message));
        let _ = tx.send(ProgressEvent::Completed);
        Ok(())
    } else {
        let stderr_text = stderr_buf
            .lock()
            .map(|b| b.trim().to_string())
            .unwrap_or_default();
        let err_msg = if stderr_text.is_empty() {
            format!("rsync exited with {status}")
        } else if stderr_text.to_lowercase().contains("permission denied") {
            format!(
                "{stderr_text}\nTip: configure SSH key authentication (ssh-copy-id) or install an SSH askpass helper for GUI transfers."
            )
        } else {
            stderr_text
        };
        Err(io::Error::other(err_msg))
    }
}

fn read_cr_lf_lines<R: Read, F: FnMut(&str)>(reader: R, mut on_line: F) {
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte) {
            Ok(0) => {
                if !buf.is_empty() {
                    on_line(&String::from_utf8_lossy(&buf));
                }
                break;
            }
            Ok(_) => {
                if byte[0] == b'\r' || byte[0] == b'\n' {
                    if !buf.is_empty() {
                        on_line(&String::from_utf8_lossy(&buf));
                        buf.clear();
                    }
                } else {
                    buf.push(byte[0]);
                    if buf.len() > 4096 {
                        buf.clear();
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

/// Extracts the percentage (`0.0..=1.0`) from an `rsync --info=progress2` line.
pub fn parse_progress_fraction(line: &str) -> Option<f64> {
    for token in line.split_whitespace() {
        if let Some(num) = token.strip_suffix('%') {
            if let Ok(pct) = num.parse::<f64>() {
                return Some((pct / 100.0).clamp(0.0, 1.0));
            }
        }
    }
    None
}

fn normalize_spaces(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_progress2_lines() {
        let line = "    123.45M  42%   15.20MB/s    0:00:08";
        let f = parse_progress_fraction(line).unwrap();
        assert!((f - 0.42).abs() < 1e-6);

        let done = "    290.12M 100%   22.10MB/s    0:00:13 (xfr#1, to-chk=0/1)";
        assert_eq!(parse_progress_fraction(done), Some(1.0));
        assert_eq!(parse_progress_fraction("no percent here"), None);
    }

    #[test]
    fn rejects_option_injection_in_host() {
        let args = TransferArgs {
            direction: TransferDirection::Receive,
            local_path: "/tmp".into(),
            remote_host: "--rsh=evil".into(),
            remote_path: "~/Backups/".into(),
            port: None,
        };
        assert!(validate_args(&args).is_err());
    }

    #[test]
    fn builds_send_and_receive_args_with_custom_port() {
        let send = TransferArgs {
            direction: TransferDirection::Send,
            local_path: "/tmp/test.pbar".into(),
            remote_host: "alice@192.168.1.20".into(),
            remote_path: "~/Backups/".into(),
            port: Some(2222),
        };
        let args = build_rsync_args(&send);
        assert!(args.iter().any(|a| a.contains("-p 2222")));
        assert_eq!(args[args.len() - 2], "/tmp/test.pbar");
        assert_eq!(args[args.len() - 1], "alice@192.168.1.20:~/Backups/");

        let recv = TransferArgs {
            direction: TransferDirection::Receive,
            local_path: "/tmp/dest".into(),
            remote_host: "alice@192.168.1.20".into(),
            remote_path: "~/Backups/test.pbar".into(),
            port: None,
        };
        let args = build_rsync_args(&recv);
        assert!(!args.iter().any(|a| a.contains("-p ")));
        assert_eq!(args[args.len() - 2], "alice@192.168.1.20:~/Backups/test.pbar");
        assert_eq!(args[args.len() - 1], "/tmp/dest/");
    }
}
