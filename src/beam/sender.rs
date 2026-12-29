use aes_gcm::aead::generic_array::GenericArray;
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::Aes256Gcm;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use crate::beam::messages::Chunk;
use crate::pbar::header::PbarHeader;
use crate::pbar::stream::{construct_ad, derive_argon2_key, derive_chunk_nonce, CHUNK_SIZE};

/// Abstraction over the stream of chunks handed to the sender.
///
/// The `FileChunkSource` streams an existing `.pbar` archive. A future
/// `LiveChunkSource` can stream chunks as a backup is produced without
/// touching the session or framing layers, as long as it honours the same
/// contract: chunk `seq` equals the on-disk chunk index and the AEAD nonce
/// scheme of the PBAR container.
pub trait ChunkSource: Send {
    /// Raw plaintext PBAR header bytes (byte-identical to the archive start).
    fn header_bytes(&self) -> &[u8];
    /// The PBAR manifest JSON embedded at the start of the payload.
    fn manifest_json(&self) -> &[u8];
    /// Suggested `.pbar` filename for the received archive.
    fn archive_name(&self) -> String;
    /// Total archive size in bytes.
    fn total_size(&self) -> u64;
    /// SHA-256 digest of the whole archive.
    fn archive_digest(&self) -> [u8; 32];
    /// Next chunk, or `None` at end of stream.
    fn next_chunk(&mut self) -> io::Result<Option<Chunk>>;
    /// Skips chunks `0..seq`, leaving the stream positioned at `seq`.
    ///
    /// Used for resume: the receiver has already verified chunks below `seq`
    /// and asks the sender to continue from there. Implementations must keep
    /// the seq numbering identical to the on-disk chunk index.
    fn seek_to_seq(&mut self, seq: u64) -> io::Result<()>;
}

/// Streams an existing `.pbar` archive from disk.
///
/// For encrypted archives the on-disk chunk stream is `[u32 len][ciphertext]`
/// per 64KB plaintext unit; those ciphertext bytes are forwarded verbatim as
/// `CHUNK` messages, so the receiver writes a byte-identical archive. Each
/// chunk is verified (AEAD tag) before being handed off.
pub struct FileChunkSource {
    reader: BufReader<File>,
    archive_name: String,
    header_bytes: Vec<u8>,
    manifest_json: Vec<u8>,
    total_size: u64,
    digest: [u8; 32],
    cipher: Option<Aes256Gcm>,
    base_nonce: [u8; 12],
    payload_start: u64,
    seq: u64,
    eof: bool,
}

impl FileChunkSource {
    /// Opens an archive for streaming. `password` is required when the
    /// archive is encrypted (needed to read the manifest and verify chunks).
    pub fn open(path: &Path, password: Option<&str>) -> io::Result<Self> {
        let mut file = File::open(path)?;
        let total_size = file.metadata()?.len();

        // Raw header bytes first (plaintext, possibly with signature block).
        let mut header_bytes = vec![0u8; 40];
        file.read_exact(&mut header_bytes)?;
        let header = PbarHeader::read_from(header_bytes.as_slice())?;
        if header.is_signed() {
            let mut sig = vec![0u8; 97];
            file.read_exact(&mut sig)?;
            header_bytes.extend_from_slice(&sig);
        }
        let payload_start = header_bytes.len() as u64;

        let cipher = if header.is_encrypted() {
            let password = password.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "archive is encrypted: a password is required to stream it",
                )
            })?;
            let key = derive_argon2_key(password.as_bytes(), &header.salt)?;
            Some(Aes256Gcm::new(GenericArray::from_slice(&key)))
        } else {
            None
        };

        let digest = {
            let mut hasher = Sha256::new();
            file.rewind()?;
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = file.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
            hasher.finalize().into()
        };

        let mut source = FileChunkSource {
            reader: BufReader::new(file),
            archive_name: path
                .file_name()
                .map(|f| f.to_string_lossy().to_string())
                .unwrap_or_else(|| "backup.pbar".to_string()),
            header_bytes,
            manifest_json: Vec::new(),
            total_size,
            digest,
            cipher,
            base_nonce: header.base_nonce,
            payload_start,
            seq: 0,
            eof: false,
        };
        source.rewind_payload()?;
        source.manifest_json = read_manifest_json_from(&mut source.reader, &header, password)?;
        source.rewind_payload()?;
        Ok(source)
    }

    fn rewind_payload(&mut self) -> io::Result<()> {
        self.reader.seek(SeekFrom::Start(self.payload_start))?;
        self.seq = 0;
        self.eof = false;
        Ok(())
    }

    fn decrypt_chunk(&self, seq: u64, data: &[u8], cipher: &Aes256Gcm) -> io::Result<Vec<u8>> {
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
            })
    }
}

impl ChunkSource for FileChunkSource {
    fn header_bytes(&self) -> &[u8] {
        &self.header_bytes
    }

    fn manifest_json(&self) -> &[u8] {
        &self.manifest_json
    }

    fn archive_name(&self) -> String {
        self.archive_name.clone()
    }

    fn total_size(&self) -> u64 {
        self.total_size
    }

    fn archive_digest(&self) -> [u8; 32] {
        self.digest
    }

    fn next_chunk(&mut self) -> io::Result<Option<Chunk>> {
        if self.eof {
            return Ok(None);
        }

        if let Some(ref cipher) = self.cipher {
            let mut len_bytes = [0u8; 4];
            if self.reader.read(&mut len_bytes[..1])? == 0 {
                self.eof = true;
                return Ok(None);
            }
            self.reader.read_exact(&mut len_bytes[1..])?;
            let len = u32::from_be_bytes(len_bytes) as usize;
            if !(17..=CHUNK_SIZE + 16).contains(&len) {
                return Err(io::Error::other("Invalid archive chunk size"));
            }
            let mut data = vec![0u8; len];
            self.reader.read_exact(&mut data)?;
            let seq = self.seq;
            self.decrypt_chunk(seq, &data, cipher)?; // verify before send
            self.seq += 1;
            Ok(Some(Chunk { seq, data }))
        } else {
            let mut buf = Vec::with_capacity(CHUNK_SIZE);
            (&mut self.reader)
                .take(CHUNK_SIZE as u64)
                .read_to_end(&mut buf)?;
            if buf.is_empty() {
                self.eof = true;
                return Ok(None);
            }
            let seq = self.seq;
            self.seq += 1;
            Ok(Some(Chunk { seq, data: buf }))
        }
    }

    fn seek_to_seq(&mut self, seq: u64) -> io::Result<()> {
        self.rewind_payload()?;
        for _ in 0..seq {
            if self.next_chunk()?.is_none() {
                return Err(io::Error::other("Resume position is beyond the backup"));
            }
        }
        Ok(())
    }
}

/// Computes the SHA-256 digest of a file (used to verify resume partials).
pub fn file_digest(path: &Path) -> io::Result<[u8; 32]> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}

/// Reads the raw PBAR header bytes of an archive (40 bytes, or 137 signed).
pub fn read_header_bytes(path: &Path) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let mut header_bytes = vec![0u8; 40];
    file.read_exact(&mut header_bytes)?;
    let header = PbarHeader::read_from(header_bytes.as_slice())?;
    if header.is_signed() {
        let mut sig = vec![0u8; 97];
        file.read_exact(&mut sig)?;
        header_bytes.extend_from_slice(&sig);
    }
    Ok(header_bytes)
}

/// Reads the PBAR manifest JSON from an archive (encrypted or not).
pub fn read_manifest_json(path: &Path, password: Option<&str>) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let header = PbarHeader::read_from(&mut file)?;
    read_manifest_json_from(file, &header, password)
}

fn read_manifest_json_from<R: Read>(
    file: R,
    header: &PbarHeader,
    password: Option<&str>,
) -> io::Result<Vec<u8>> {
    if u64::from(header.manifest_size) > 256 * 1024 {
        return Err(io::Error::other("Backup manifest is too large to send"));
    }
    let key = if header.is_encrypted() {
        let password = password.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "password required for encrypted archive",
            )
        })?;
        Some(derive_argon2_key(password.as_bytes(), &header.salt)?)
    } else {
        None
    };

    use std::io::Read as _;
    let mut reader = crate::pbar::stream::PbarChunkReader::new(file, key, header.base_nonce);
    let mut manifest_bytes = vec![0u8; header.manifest_size as usize];
    reader.read_exact(&mut manifest_bytes)?;
    Ok(manifest_bytes)
}

/// Convenience: checks whether an archive exists and is a valid PBAR file.
pub fn validate_archive(path: &Path) -> io::Result<()> {
    if !path.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("archive not found: {}", path.display()),
        ));
    }
    let mut file = File::open(path)?;
    PbarHeader::read_from(&mut file)?;
    Ok(())
}

/// Removes the `.partial` and `.partial.meta` files for an archive path.
pub fn cleanup_partials(path: &Path) {
    for suffix in [".partial", ".partial.meta"] {
        let mut p = path.to_path_buf();
        let file_name = path
            .file_name()
            .map(|f| f.to_string_lossy().to_string())
            .unwrap_or_default();
        p.pop();
        p.push(format!("{}{}", file_name, suffix));
        let _ = fs::remove_file(p);
    }
}
