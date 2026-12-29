use flate2::write::GzEncoder;
use flate2::Compression;
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use walkdir::WalkDir;

pub static ARCHIVE_EXT: &str = "tar.gz";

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
        let path = crate::backup::consolidate::expand_user_path(input);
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
        .map(|input| source.join(crate::backup::consolidate::expand_user_path(input)))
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
    crate::utils::check_canceled(should_stop)?;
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
        let mut contents = crate::utils::CancelReader(file, should_stop).take(meta.len());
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

/// Create a compressed tar archive (tar.gz) from specified files.
pub fn create_tar_gz_archive<P: AsRef<Path>>(
    archive_name: P,
    backup_files: &[(String, PathBuf)],
) -> io::Result<()> {
    // Create the archive file
    let archive_file = File::create(&archive_name)?;
    let enc = GzEncoder::new(archive_file, Compression::default());
    let mut tar = tar::Builder::new(enc);

    // Add each backup file to the archive and remove original files
    for (subdir, file) in backup_files {
        let path_in_archive = Path::new(subdir).join(file.file_name().unwrap());
        tar.append_path_with_name(file, path_in_archive)?;
        std::fs::remove_file(file)?;
    }

    // Finalize the archive
    tar.finish()?;

    Ok(())
}
/// Opens and decodes a tar.gz archive file.
pub fn open_and_decode_archive<P: AsRef<Path>>(
    archive_path: P,
) -> io::Result<tar::Archive<flate2::read::GzDecoder<File>>> {
    // Open the archive file
    let archive_file = File::open(archive_path)?;
    let archive_decoder = flate2::read::GzDecoder::new(archive_file);
    let tar = tar::Archive::new(archive_decoder);
    Ok(tar)
}
