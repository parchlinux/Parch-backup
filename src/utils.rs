//! Shared filesystem, cancellation, path expansion, and tar.gz helpers.

use flate2::write::GzEncoder;
use flate2::Compression;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use walkdir::WalkDir;

pub const ARCHIVE_EXT: &str = "tar.gz";

pub fn expand_user_path(p: &str) -> PathBuf {
    if p.starts_with("~/") || p == "~" {
        if let Ok(home) = std::env::var("HOME") {
            if p == "~" {
                return PathBuf::from(home);
            }
            return PathBuf::from(home).join(&p[2..]);
        }
    }
    PathBuf::from(p)
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_size_formats() {
        assert_eq!(human_size(0), "0 B");
        assert!(human_size(1024).contains("KiB"));
        assert!(human_size(1024 * 1024).contains("MiB"));
    }
}

pub(crate) fn private_workspace(prefix: &str) -> io::Result<tempfile::TempDir> {
    private_workspace_in(prefix, &std::env::temp_dir())
}

pub(crate) fn private_workspace_in(prefix: &str, parent: &Path) -> io::Result<tempfile::TempDir> {
    use std::os::unix::fs::PermissionsExt;
    let workspace = tempfile::Builder::new().prefix(prefix).tempdir_in(parent)?;
    std::fs::set_permissions(workspace.path(), std::fs::Permissions::from_mode(0o700))?;
    Ok(workspace)
}

pub(crate) fn check_canceled(flag: &AtomicBool) -> io::Result<()> {
    if flag.load(Ordering::Relaxed) {
        return Err(io::Error::other("Operation canceled"));
    }
    Ok(())
}

pub(crate) struct CancelReader<'a, R>(pub R, pub &'a AtomicBool);

impl<R: Read> Read for CancelReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        check_canceled(self.1)?;
        self.0.read(buffer)
    }
}

pub fn compress_directory<P: AsRef<Path>>(
    source_dir: P,
    target_file: P,
    include_dirs: Option<&[String]>,
    exclude_dirs: Option<&[String]>,
    should_stop: &AtomicBool,
) -> io::Result<()> {
    let source = source_dir.as_ref().canonicalize()?;
    let mut includes = Vec::new();
    for input in include_dirs.unwrap_or_default() {
        let path = expand_user_path(input);
        let path = if path.is_absolute() {
            path.strip_prefix(&source)
                .map_err(|_| io::Error::other(format!("{input} is outside home")))?
                .to_path_buf()
        } else {
            path
        };
        if path.as_os_str().is_empty()
            || path
                .components()
                .any(|c| !matches!(c, std::path::Component::Normal(_)))
        {
            return Err(io::Error::other(format!("Invalid home selection: {input}")));
        }
        let mut current = source.clone();
        let mut entries = path.components().peekable();
        while let Some(part) = entries.next() {
            current.push(part);
            let metadata = std::fs::symlink_metadata(&current)?;
            if entries.peek().is_some() && !metadata.is_dir() {
                return Err(io::Error::other(format!(
                    "A parent of {input} is not a folder"
                )));
            }
        }
        includes.push(path);
    }

    let target = target_file.as_ref();
    let mut excludes: Vec<_> = exclude_dirs
        .unwrap_or_default()
        .iter()
        .filter(|s| !s.is_empty())
        .map(|input| source.join(expand_user_path(input)))
        .collect();
    let target_parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    excludes.push(
        target_parent.canonicalize()?.join(
            target
                .file_name()
                .ok_or_else(|| io::Error::other("Missing archive name"))?,
        ),
    );
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)?;
    let mut tar = tar::Builder::new(GzEncoder::new(file, Compression::default()));
    tar.follow_symlinks(false);
    let entries = WalkDir::new(&source)
        .min_depth(1)
        .into_iter()
        .filter_entry(|entry| {
            let path = entry.path();
            let relative = path.strip_prefix(&source).unwrap_or(path);
            !excludes.iter().any(|exclude| path.starts_with(exclude))
                && !(relative.components().count() == 1
                    && relative.file_name().is_some_and(|name| {
                        let name = name.to_string_lossy();
                        (name.starts_with("backup-") && name.ends_with(".pbar"))
                            || name.starts_with(".parch-backup-")
                            || name.starts_with(".parch-restore-")
                    })
                    && !includes.iter().any(|include| relative.starts_with(include)))
                && (includes.is_empty()
                    || includes.iter().any(|include| {
                        relative.starts_with(include) || include.starts_with(relative)
                    }))
        });
    let mut matched_selection = includes.is_empty();
    for entry in entries {
        let entry = entry?;
        let relative = entry
            .path()
            .strip_prefix(&source)
            .map_err(io::Error::other)?;
        append_entry(&mut tar, &entry, relative, should_stop)?;
        matched_selection |= includes.iter().any(|include| relative.starts_with(include));
    }
    if !matched_selection {
        return Err(io::Error::other("The selected paths are excluded"));
    }
    tar.into_inner()?.finish()?;
    Ok(())
}

pub(crate) fn append_entry<W: io::Write>(
    tar: &mut tar::Builder<W>,
    entry: &walkdir::DirEntry,
    name: &Path,
    should_stop: &AtomicBool,
) -> io::Result<()> {
    check_canceled(should_stop)?;
    let kind = entry.file_type();
    if kind.is_file() {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(entry.path())?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(io::Error::other("File changed during backup"));
        }
        let mut header = tar::Header::new_gnu();
        header.set_metadata(&meta);
        let mut contents = CancelReader(file, should_stop).take(meta.len());
        tar.append_data(&mut header, name, &mut contents)?;
        if contents.limit() != 0 {
            return Err(io::Error::other(format!(
                "{} changed during backup",
                entry.path().display()
            )));
        }
    } else if kind.is_dir() || kind.is_symlink() {
        tar.append_path_with_name(entry.path(), name)?;
    } else {
        eprintln!("Skipping special file {}", entry.path().display());
    }
    Ok(())
}
