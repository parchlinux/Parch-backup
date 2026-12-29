use std::io::{self, BufRead, BufReader};
use std::process::{Command, ExitStatus, Output, Stdio};

/// The privilege elevation mechanism used for root operations.
///
/// Operations that require root (NetworkManager connection export/import,
/// package restoration) are executed through `pkexec`, which triggers the
/// session's PolicyKit agent and shows a native GUI prompt. Each privileged
/// command is elevated individually and runs only as long as needed, keeping
/// the rest of the application unprivileged.
pub const PRIVILEGE_BACKEND: &str = "pkexec";

/// Returns true when a PolicyKit elevation backend is available.
pub fn is_privilege_available() -> bool {
    Command::new(PRIVILEGE_BACKEND)
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Runs a command as root via `pkexec`, returning its combined output.
///
/// Errors if `pkexec` is missing or the command is rejected. A non-zero exit
/// status is reported through `status()` on the returned `Output`.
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

/// Runs a command as root via `pkexec`, streaming stdout/stderr line by line
/// to `on_line` while the process is alive.
///
/// `on_line` is invoked from a background thread, so it must be `Send`.
/// Output is drained concurrently on both pipes to avoid pipe backpressure
/// deadlocks. Returns the exit status of the elevated command.
pub fn run_privileged_streaming<F>(
    program: &str,
    args: &[&str],
    on_line: F,
) -> io::Result<ExitStatus>
where
    F: FnMut(&str) + Send + 'static,
{
    if !is_privilege_available() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "pkexec (polkit) is not available; cannot elevate privileges.",
        ));
    }

    let mut child = Command::new(PRIVILEGE_BACKEND)
        .arg(program)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("failed to capture stdout"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("failed to capture stderr"))?;

    let (tx, rx) = crossbeam_channel::unbounded();

    let tx_stdout = tx.clone();
    let stdout_thread = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if let Ok(line) = line {
                let _ = tx_stdout.send(line);
            }
        }
    });

    let tx_stderr = tx.clone();
    let stderr_thread = std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines() {
            if let Ok(line) = line {
                let _ = tx_stderr.send(line);
            }
        }
    });

    let forwarder = std::thread::spawn(move || {
        let mut on_line = on_line;
        while let Ok(line) = rx.recv() {
            on_line(&line);
        }
    });

    let status = child.wait()?;

    drop(tx);
    stdout_thread.join().ok();
    stderr_thread.join().ok();
    forwarder.join().ok();

    Ok(status)
}
