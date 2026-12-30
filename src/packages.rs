//! Arch package manager (paru/yay/pacman) and Flatpak backup/restore helpers.

use std::collections::HashSet;
use std::fs::File;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const APPS_LIST_FILE: &str = "apps.txt";
const FLATPAK_APPS_LIST_FILE: &str = "flatpak_apps.txt";

// ---------------------------------------------------------------------------
// Arch packages (paru -> yay -> pacman)
// ---------------------------------------------------------------------------

pub fn detect_package_manager() -> &'static str {
    for pm in &["paru", "yay", "pacman"] {
        if Command::new(pm)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
        {
            return pm;
        }
    }
    "pacman"
}

pub fn list_installed_apps(workspace: &Path) -> io::Result<(PathBuf, usize, String)> {
    let pm = detect_package_manager();
    let output = Command::new(pm)
        .arg("-Qe")
        .stdout(Stdio::piped())
        .output()?;

    if output.status.success() {
        let lines: Vec<String> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| {
                let pkg = line.split_whitespace().next().unwrap_or("");
                if pkg.is_empty() {
                    None
                } else {
                    Some(pkg.to_string())
                }
            })
            .collect();

        let count = lines.len();
        let apps_list_path = workspace.join(APPS_LIST_FILE);
        let mut file = File::create(&apps_list_path)?;
        file.write_all(lines.join("\n").as_bytes())?;
        Ok((apps_list_path, count, pm.to_string()))
    } else {
        Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).to_string(),
        ))
    }
}

pub(crate) fn validate_packages(packages: &[String]) -> io::Result<()> {
    for name in packages {
        if name.starts_with(['-', '.'])
            || name.is_empty()
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"@._+-".contains(&c))
        {
            return Err(io::Error::other(format!("Invalid package name {name:?}")));
        }
    }
    Ok(())
}

fn installed_packages() -> HashSet<String> {
    let Ok(output) = Command::new("pacman")
        .env("LC_ALL", "C")
        .arg("-Qq")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
    else {
        return HashSet::new();
    };
    if !output.status.success() {
        return HashSet::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Parses missing package names reported by `pacman`, `paru`, or `yay`
/// under `LC_ALL=C`.
pub(crate) fn parse_missing_packages(stderr: &str) -> Vec<String> {
    let mut missing = Vec::new();
    let mut in_required_block = false;

    for line in stderr.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("error: package '") {
            if let Some(name) = rest.strip_suffix("' was not found") {
                missing.push(name.to_string());
                continue;
            }
        }
        if let Some(name) = trimmed.strip_prefix("error: target not found: ") {
            missing.push(name.trim().to_string());
            continue;
        }
        if trimmed.starts_with("error: could not find all required packages:") {
            in_required_block = true;
            continue;
        }
        if in_required_block {
            if let Some(name) = trimmed.strip_suffix("(target)").map(str::trim) {
                if !name.is_empty() {
                    missing.push(name.to_string());
                    continue;
                }
            }
            if !trimmed.is_empty() && !trimmed.ends_with("(target)") {
                in_required_block = false;
            }
        }
    }

    missing
}

/// Checks which uninstalled packages exist in configured repositories (or AUR
/// when using `paru`/`yay`). Returns `(available, skipped_missing)`.
fn filter_available_packages(pm: &str, packages: &[String]) -> (Vec<String>, Vec<String>) {
    if packages.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let output = Command::new(pm)
        .env("LC_ALL", "C")
        .arg("-Si")
        .arg("--")
        .args(packages)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output();

    let Ok(output) = output else {
        return (packages.to_vec(), Vec::new());
    };
    if output.status.success() {
        return (packages.to_vec(), Vec::new());
    }

    let missing_set: HashSet<String> =
        parse_missing_packages(&String::from_utf8_lossy(&output.stderr))
            .into_iter()
            .collect();
    if missing_set.is_empty() {
        // Query failed for another reason (e.g. offline/sync issue); let install report it.
        return (packages.to_vec(), Vec::new());
    }

    let mut available = Vec::new();
    let mut skipped = Vec::new();
    for pkg in packages {
        if missing_set.contains(pkg) {
            skipped.push(pkg.clone());
        } else {
            available.push(pkg.clone());
        }
    }
    (available, skipped)
}

fn run_install_command(pm: &str, packages: &[String]) -> io::Result<std::process::Output> {
    let mut args = vec!["-S", "--needed", "--noconfirm"];
    if pm != "pacman" && !io::stdin().is_terminal() && crate::system::is_privilege_available() {
        args.extend(["--sudo", "/usr/bin/pkexec"]);
    }
    args.push("--");
    args.extend(packages.iter().map(String::as_str));
    if pm == "pacman" && unsafe { libc::geteuid() } != 0 {
        crate::system::run_privileged("/usr/bin/pacman", &args)
    } else {
        Command::new(pm).env("LC_ALL", "C").args(args).output()
    }
}

/// Installs packages from `apps_to_install`, skipping packages that are already
/// installed or missing from configured repositories/AUR.
///
/// Returns the list of skipped unavailable/local package names so callers can
/// emit a warning instead of failing the restore.
pub fn restore_installed_apps(apps_to_install: &[String]) -> io::Result<Vec<String>> {
    validate_packages(apps_to_install)?;
    if apps_to_install.is_empty() {
        return Ok(Vec::new());
    }

    let installed = installed_packages();
    let not_installed: Vec<String> = apps_to_install
        .iter()
        .filter(|pkg| !installed.contains(pkg.as_str()))
        .cloned()
        .collect();
    if not_installed.is_empty() {
        return Ok(Vec::new());
    }

    let pm = detect_package_manager();
    let (mut to_install, mut skipped) = filter_available_packages(pm, &not_installed);
    if to_install.is_empty() {
        return Ok(skipped);
    }

    let output = run_install_command(pm, &to_install)?;
    if output.status.success() {
        return Ok(skipped);
    }

    // Fallback: if the package manager still reports missing targets during -S,
    // skip them as warnings and retry once with the remaining packages.
    let stderr = String::from_utf8_lossy(&output.stderr);
    let newly_missing: HashSet<String> = parse_missing_packages(&stderr).into_iter().collect();
    if !newly_missing.is_empty() {
        let mut remaining = Vec::new();
        for pkg in to_install.drain(..) {
            if newly_missing.contains(&pkg) {
                skipped.push(pkg);
            } else {
                remaining.push(pkg);
            }
        }
        if remaining.is_empty() {
            return Ok(skipped);
        }
        let retry = run_install_command(pm, &remaining)?;
        if retry.status.success() {
            return Ok(skipped);
        }
        return Err(io::Error::other(format!(
            "{pm} exited with {}: {}",
            retry.status,
            String::from_utf8_lossy(&retry.stderr).trim()
        )));
    }

    Err(io::Error::other(format!(
        "{pm} exited with {}: {}",
        output.status,
        stderr.trim()
    )))
}

// ---------------------------------------------------------------------------
// Flatpak applications
// ---------------------------------------------------------------------------

pub fn is_flatpak_installed() -> bool {
    Command::new("flatpak")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

pub fn list_installed_flatpak_apps(workspace: &Path) -> io::Result<(PathBuf, usize)> {
    if !is_flatpak_installed() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Flatpak is not installed.",
        ));
    }

    let output = Command::new("flatpak")
        .arg("list")
        .arg("--app")
        .arg("--columns=ref,origin,installation")
        .stdout(Stdio::piped())
        .output()?;

    if output.status.success() {
        let lines: Vec<String> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();

        let count = lines.len();
        let flatpak_list_path = workspace.join(FLATPAK_APPS_LIST_FILE);
        let mut file = File::create(&flatpak_list_path)?;
        file.write_all(lines.join("\n").as_bytes())?;
        Ok((flatpak_list_path, count))
    } else {
        Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).to_string(),
        ))
    }
}

fn valid_flatpak_field(field: &str) -> bool {
    !field.is_empty()
        && !field.starts_with(['-', '.'])
        && field
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

pub(crate) fn validate_flatpak_refs(apps: &[String]) -> io::Result<()> {
    for entry in apps {
        let fields: Vec<_> = entry.split_whitespace().collect();
        let valid = match fields.as_slice() {
            [app] => valid_flatpak_field(app),
            [reference, remote, installation] => {
                reference.split('/').all(valid_flatpak_field)
                    && reference.split('/').count() >= 3
                    && valid_flatpak_field(remote)
                    && valid_flatpak_field(installation)
            }
            _ => false,
        };
        if !valid {
            return Err(io::Error::other(format!("Invalid Flatpak entry {entry:?}")));
        }
    }
    Ok(())
}

pub fn restore_installed_flatpak_apps(apps: &[String]) -> io::Result<()> {
    validate_flatpak_refs(apps)?;
    let mut failures = Vec::new();
    for entry in apps {
        let fields: Vec<_> = entry.split_whitespace().collect();
        let mut command = Command::new("flatpak");
        command.args(["install", "--noninteractive", "--assumeyes"]);
        match fields.as_slice() {
            [reference, remote, installation] => {
                match *installation {
                    "user" => {
                        command.arg("--user");
                    }
                    "system" => {
                        command.arg("--system");
                    }
                    other => {
                        command.arg(format!("--installation={other}"));
                    }
                }
                command.args(["--", remote, reference]);
            }
            [app] => {
                command.args(["--", app]);
            }
            _ => unreachable!("References were validated"),
        }
        let output = command.output()?;
        if !output.status.success() {
            failures.push(format!(
                "{}: {}",
                fields[0],
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other(failures.join("; ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_missing_packages_from_pm_stderr() {
        let si_err = "error: package 'parch-recovery' was not found\nerror: package 'local-pkg' was not found\n";
        assert_eq!(
            parse_missing_packages(si_err),
            vec!["parch-recovery", "local-pkg"]
        );

        let paru_err = "error: could not find all required packages:\n    parch-recovery (target)\n    my-local-app (target)\n";
        assert_eq!(
            parse_missing_packages(paru_err),
            vec!["parch-recovery", "my-local-app"]
        );

        let pacman_err = "error: target not found: parch-recovery\n";
        assert_eq!(parse_missing_packages(pacman_err), vec!["parch-recovery"]);
    }
}
