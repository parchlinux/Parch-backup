use aes_gcm::aead::generic_array::GenericArray;
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::Aes256Gcm;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use crate::pbar::header::PbarHeader;
use crate::pbar::stream::{construct_ad, derive_chunk_nonce};

/// Free space (in bytes) on the filesystem containing `dir`.
pub fn free_space_bytes(dir: &Path) -> io::Result<u64> {
    let c_dir = CString::new(dir.as_os_str().as_encoded_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL byte"))?;
    let mut vfs: libc::statvfs = unsafe { std::mem::zeroed() };
    let ret = unsafe { libc::statvfs(c_dir.as_ptr(), &mut vfs) };
    if ret != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(vfs.f_bavail * vfs.f_frsize)
}

/// Resume metadata persisted next to a `.pbar.partial` file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResumeMeta {
    pub resume_token: String,
    pub highest_seq: u64,
    pub bytes: u64,
    pub header_len: u64,
    pub archive_name: String,
}

/// Writes a receiving archive to `.pbar.partial` while verifying each chunk's
/// AEAD tag (when the archive is encrypted) and tracking resume state.
pub struct PartialArchive {
    final_path: PathBuf,
    partial_path: PathBuf,
    meta_path: PathBuf,
    file: File,
    cipher: Option<Aes256Gcm>,
    base_nonce: [u8; 12],
    /// Live digest of everything written so far (header + verified chunks).
    hasher: Sha256,
    header_len: u64,
    bytes_written: u64,
    highest_seq: u64,
    archive_name: String,
}

impl PartialArchive {
    pub fn validate_name(name: &str) -> io::Result<()> {
        let path = Path::new(name);
        if path.file_name().and_then(|part| part.to_str()) != Some(name)
            || path.extension().and_then(|part| part.to_str()) != Some("pbar")
            || name.chars().any(char::is_control)
            || name.len() > 200
        {
            return Err(io::Error::other("Invalid backup filename"));
        }
        Ok(())
    }

    fn key(header: &PbarHeader, password: Option<&str>) -> io::Result<Option<Aes256Gcm>> {
        if !header.is_encrypted() {
            return Ok(None);
        }
        let password = password
            .filter(|value| !value.is_empty())
            .ok_or_else(|| io::Error::other("Enter the password to receive this backup"))?;
        let key = crate::pbar::stream::derive_argon2_key(password.as_bytes(), &header.salt)?;
        Ok(Some(Aes256Gcm::new(GenericArray::from_slice(&key))))
    }

    fn check_final(dest_dir: &Path, archive_name: &str) -> io::Result<()> {
        match fs::symlink_metadata(dest_dir.join(archive_name)) {
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "A backup with this name already exists",
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Creates a new partial archive in `dest_dir`. The final `.pbar` will be
    /// named `archive_name`. `password` is required when the offered header
    /// declares the archive encrypted.
    pub fn create(
        dest_dir: &Path,
        archive_name: &str,
        header_bytes: &[u8],
        password: Option<&str>,
    ) -> io::Result<Self> {
        Self::validate_name(archive_name)?;
        let header = PbarHeader::read_from(header_bytes)?;
        if header_bytes.len() != 40 {
            return Err(io::Error::other("Invalid backup header size"));
        }
        let cipher = Self::key(&header, password)?;
        fs::create_dir_all(dest_dir)?;
        Self::check_final(dest_dir, archive_name)?;
        let final_path = dest_dir.join(archive_name);
        let partial_path = dest_dir.join(format!("{}.partial", archive_name));
        let meta_path = dest_dir.join(format!("{}.partial.meta", archive_name));

        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&partial_path)?;
        if let Err(error) = file
            .try_lock()
            .map_err(io::Error::other)
            .and_then(|()| file.write_all(header_bytes))
        {
            let _ = fs::remove_file(&partial_path);
            return Err(error);
        }

        let mut hasher = Sha256::new();
        hasher.update(header_bytes);
        let header_len = header_bytes.len() as u64;

        let mut partial = PartialArchive {
            final_path,
            partial_path,
            meta_path,
            file,
            cipher,
            base_nonce: header.base_nonce,
            hasher,
            header_len,
            bytes_written: header_len,
            highest_seq: u64::MAX, // no chunk written yet
            archive_name: archive_name.to_string(),
        };
        if let Err(error) = partial.write_meta(false) {
            let _ = fs::remove_file(&partial.partial_path);
            return Err(error);
        }
        Ok(partial)
    }

    /// Opens an existing partial archive for resume.
    ///
    /// `password` is required for encrypted archives so future chunks can be
    /// verified. The partial's digest is recomputed once to re-seed the live
    /// hash used for resume tokens.
    pub fn open_for_resume(
        dest_dir: &Path,
        archive_name: &str,
        header_bytes: &[u8],
        password: Option<&str>,
    ) -> io::Result<Self> {
        Self::validate_name(archive_name)?;
        Self::check_final(dest_dir, archive_name)?;
        let partial_path = dest_dir.join(format!("{archive_name}.partial"));
        let meta_path = dest_dir.join(format!("{archive_name}.partial.meta"));
        let file = OpenOptions::new()
            .read(true)
            .append(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&partial_path)?;
        file.try_lock().map_err(io::Error::other)?;
        let header = PbarHeader::read_from(header_bytes)?;
        if header_bytes.len() != 40 {
            return Err(io::Error::other("Invalid backup header size"));
        }
        let cipher = Self::key(&header, password)?;
        let mut reader = &file;
        let mut saved_header = vec![0; header_bytes.len()];
        reader.read_exact(&mut saved_header)?;
        if saved_header != header_bytes {
            return Err(io::Error::other(
                "A partial backup with this name belongs to a different transfer",
            ));
        }
        let meta = match File::open(&meta_path) {
            Ok(metadata) => serde_json::from_reader::<_, ResumeMeta>(metadata.take(4096))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let mut hasher = Sha256::new();
                hasher.update(header_bytes);
                ResumeMeta {
                    resume_token: hex(&hasher.finalize()),
                    highest_seq: u64::MAX,
                    bytes: header_bytes.len() as u64,
                    header_len: header_bytes.len() as u64,
                    archive_name: archive_name.to_string(),
                }
            }
            Err(error) => return Err(error),
        };
        let header_len = header_bytes.len() as u64;
        if meta.archive_name != archive_name
            || meta.header_len != header_len
            || meta.bytes < header_len
            || file.metadata()?.len() < meta.bytes
        {
            return Err(io::Error::other("The partial backup checkpoint is invalid"));
        }
        let mut hasher = Sha256::new();
        hasher.update(header_bytes);
        let mut reader = reader.take(meta.bytes - header_len);
        let mut buf = [0; 64 * 1024];
        loop {
            let read = reader.read(&mut buf)?;
            if read == 0 {
                break;
            }
            hasher.update(&buf[..read]);
        }
        if hex(&hasher.clone().finalize()) != meta.resume_token {
            return Err(io::Error::other(
                "The partial backup checkpoint does not match the saved data",
            ));
        }
        file.set_len(meta.bytes)?;

        Ok(PartialArchive {
            final_path: dest_dir.join(archive_name),
            partial_path,
            meta_path,
            file,
            cipher,
            base_nonce: header.base_nonce,
            hasher,
            header_len,
            bytes_written: meta.bytes,
            highest_seq: meta.highest_seq,
            archive_name: archive_name.to_string(),
        })
    }

    pub fn final_path(&self) -> &Path {
        &self.final_path
    }

    pub fn highest_seq(&self) -> u64 {
        self.highest_seq
    }

    pub fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    pub fn discard(self) -> io::Result<()> {
        fs::remove_file(&self.partial_path)?;
        match fs::remove_file(&self.meta_path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// Verifies (when encrypted) and appends a chunk to the partial file.
    ///
    /// For encrypted archives the on-disk layout is `[u32 len BE][ciphertext]`
    /// per chunk; the length prefix is re-added here so the received archive
    /// is byte-identical to the sender's file.
    pub fn write_chunk(&mut self, seq: u64, data: &[u8]) -> io::Result<()> {
        let max_size = crate::pbar::stream::CHUNK_SIZE + if self.cipher.is_some() { 16 } else { 0 };
        if seq != self.highest_seq.wrapping_add(1) || data.is_empty() || data.len() > max_size {
            return Err(io::Error::other("Invalid transfer chunk"));
        }
        let mut prefix_len = 0;
        if let Some(ref cipher) = self.cipher {
            let nonce = derive_chunk_nonce(&self.base_nonce, seq);
            let ad = construct_ad(seq);
            cipher
                .decrypt(
                    &nonce,
                    Payload {
                        msg: data,
                        aad: &ad,
                    },
                )
                .map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("chunk {} failed AEAD verification", seq),
                    )
                })?;
            let prefix = (data.len() as u32).to_be_bytes();
            self.file.write_all(&prefix)?;
            prefix_len = prefix.len() as u64;
        }
        self.file.write_all(data)?;
        if prefix_len != 0 {
            self.hasher.update((data.len() as u32).to_be_bytes());
        }
        self.hasher.update(data);
        self.bytes_written += prefix_len + data.len() as u64;
        self.highest_seq = seq;
        Ok(())
    }

    /// Persists the current resume metadata alongside the partial file.
    pub fn save_meta(&mut self) -> io::Result<()> {
        self.write_meta(true)
    }

    fn write_meta(&mut self, replace: bool) -> io::Result<()> {
        let meta = ResumeMeta {
            resume_token: hex(&self.hasher.clone().finalize()),
            highest_seq: self.highest_seq,
            bytes: self.bytes_written,
            header_len: self.header_len,
            archive_name: self.archive_name.clone(),
        };
        self.file.sync_data()?;
        let parent = self
            .meta_path
            .parent()
            .ok_or_else(|| io::Error::other("Missing destination"))?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(file.as_file_mut(), &meta)?;
        file.as_file().sync_all()?;
        if replace {
            file.persist(&self.meta_path).map_err(|error| error.error)?;
        } else {
            file.persist_noclobber(&self.meta_path)
                .map_err(|error| error.error)?;
        }
        Ok(())
    }

    /// Finalizes the transfer: verifies the whole-archive digest and renames
    /// the partial to the final `.pbar`, removing resume metadata.
    pub fn finish(&mut self, expected_digest: &[u8; 32]) -> io::Result<PathBuf> {
        self.file.sync_all()?;
        let actual = self.hasher.clone().finalize();
        if &actual[..] != expected_digest {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "whole-archive digest mismatch after transfer",
            ));
        }
        let partial = tempfile::TempPath::from_path(&self.partial_path);
        if let Err(error) = partial.persist_noclobber(&self.final_path) {
            let _ = error.path.keep();
            return Err(error.error);
        }
        let _ = fs::remove_file(&self.meta_path);
        Ok(self.final_path.clone())
    }

    /// Aborts leaving the partial in place for later resume.
    pub fn abort(&mut self) -> io::Result<()> {
        self.file.set_len(self.bytes_written)?;
        self.save_meta()
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{:02x}", b));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn free_space_is_positive() {
        let space = free_space_bytes(std::env::temp_dir().as_path()).unwrap();
        assert!(space > 0);
    }

    #[test]
    fn hex_encoding() {
        assert_eq!(hex(&[0xde, 0xad, 0xbe, 0xef]), "deadbeef");
    }
}
