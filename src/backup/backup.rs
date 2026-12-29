use crate::backup::consolidate::{self, BackupComponentMeta, ComponentData};
use crate::cli::BackupArgs;
use crate::events::{BackupPhase, ProgressEvent};
use crate::flatpak::flatpak;
use crate::network::wifi;
use crate::pm::paru;
use crate::system::{home, keys};
use crossbeam_channel::Sender;
use dialoguer::{Confirm, Password};
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub(crate) fn has_selection(args: &BackupArgs) -> bool {
    args.apps || args.home || args.flatpak || args.keys || args.networks
}

pub(crate) fn collect_components(
    args: &BackupArgs,
    workspace: &Path,
    interrupted: &AtomicBool,
    tx: Option<&Sender<ProgressEvent>>,
) -> io::Result<Vec<BackupComponentMeta>> {
    crate::utils::check_canceled(interrupted)?;
    let mut components = Vec::new();
    let phase = |phase| {
        if let Some(tx) = tx {
            let _ = tx.send(ProgressEvent::PhaseChanged(phase));
        }
    };
    phase(BackupPhase::Scanning);

    if args.networks {
        phase(BackupPhase::Networks);
        let records = wifi::export_networks()?;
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
    crate::utils::check_canceled(interrupted)?;
    if args.apps {
        phase(BackupPhase::Packages);
        let (file, count, manager) = paru::list_installed_apps(workspace)?;
        components.push(file_component("appsb", file, count, Some(manager))?);
    }
    crate::utils::check_canceled(interrupted)?;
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
                consolidate::expand_user_path(args.archive_path.as_deref().unwrap_or("~/Backups"));
            let destination = std::fs::canonicalize(destination)?;
            if destination != home_dir && destination.starts_with(&home_dir) {
                excludes.push(destination.to_string_lossy().into_owned());
            }
            let file = home::backup_home(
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
                let file = keys::backup_gpg_keys(workspace, &home_dir, interrupted)?;
                components.push(file_component("gnupgb", file, 1, None)?);
            }
            if ssh {
                let file = keys::backup_ssh_keys(workspace, &home_dir, interrupted)?;
                components.push(file_component("sshb", file, 1, None)?);
            }
        }
    }
    crate::utils::check_canceled(interrupted)?;
    if args.flatpak {
        phase(BackupPhase::Flatpaks);
        let (file, count) = flatpak::list_installed_flatpak_apps(workspace)?;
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

pub(crate) fn file_component(
    category: &'static str,
    path: PathBuf,
    count: usize,
    extra_info: Option<String>,
) -> io::Result<BackupComponentMeta> {
    Ok(BackupComponentMeta {
        category,
        size_bytes: std::fs::metadata(&path)?.len(),
        data: ComponentData::File(path),
        count,
        extra_info,
    })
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
        args.flatpak = flatpak::is_flatpak_installed();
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
    let destination =
        consolidate::expand_user_path(args.archive_path.as_deref().unwrap_or("~/Backups"));
    std::fs::create_dir_all(&destination)?;
    let destination = destination.canonicalize()?;
    let workspace = crate::utils::private_workspace_in(".parch-backup-", &destination)?;
    let components = collect_components(&args, workspace.path(), interrupted, tx)?;
    if let Some(tx) = tx {
        let _ = tx.send(ProgressEvent::PhaseChanged(BackupPhase::Compressing));
    }
    consolidate::consolidate_with_cancel(&components, &args, interrupted)
}

pub fn handle_backup(args: &BackupArgs) -> io::Result<()> {
    handle_backup_with_tx(args, None).map(|_| ())
}
