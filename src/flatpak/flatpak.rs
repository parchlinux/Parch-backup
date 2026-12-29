use std::fs::File;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

const FLATPAK_APPS_LIST_FILE: &str = "flatpak_apps.txt";

/// Check if Flatpak is installed on the system.
pub fn is_flatpak_installed() -> bool {
    Command::new("flatpak")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// List installed Flatpak application IDs and save to a file.
pub fn list_installed_flatpak_apps(
    workspace: &std::path::Path,
) -> Result<(PathBuf, usize), io::Error> {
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
        let installed_apps = lines.join("\n");

        let flatpak_list_path = workspace.join(FLATPAK_APPS_LIST_FILE);
        let mut file = File::create(&flatpak_list_path)?;
        file.write_all(installed_apps.as_bytes())?;
        Ok((flatpak_list_path, count))
    } else {
        let error_message = String::from_utf8_lossy(&output.stderr).to_string();
        Err(io::Error::new(io::ErrorKind::Other, error_message))
    }
}

fn valid_field(field: &str) -> bool {
    !field.is_empty()
        && !field.starts_with(['-', '.'])
        && field
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

pub(crate) fn validate_refs(apps: &[String]) -> io::Result<()> {
    for entry in apps {
        let fields: Vec<_> = entry.split_whitespace().collect();
        let valid = match fields.as_slice() {
            [app] => valid_field(app),
            [reference, remote, installation] => {
                reference.split('/').all(valid_field)
                    && reference.split('/').count() >= 3
                    && valid_field(remote)
                    && valid_field(installation)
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
    validate_refs(apps)?;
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
