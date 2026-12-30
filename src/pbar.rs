//! `.pbar` container format: binary header, JSON manifest, and streaming
//! chunked AES-256-GCM encryption/decryption.

use aes_gcm::aead::generic_array::GenericArray;
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::Aes256Gcm;
use argon2::Argon2;
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

// ---------------------------------------------------------------------------
// Header
// ---------------------------------------------------------------------------

pub const PBAR_MAGIC: &[u8; 4] = b"PBAR";
pub const PBAR_VERSION: u16 = 0x0001; // v1.2 specification

pub const FLAG_IS_ENCRYPTED: u16 = 1 << 0;
pub const FLAG_IS_COMPRESSED: u16 = 1 << 1;
pub const FLAG_COMPRESS_ZSTD: u16 = 1 << 2; // 00 = Gzip, 01 = Zstd
pub const FLAG_ENCRYPT_CHACHA: u16 = 1 << 4; // 00 = AES-256-GCM, 01 = ChaCha20
pub const FLAG_ENCRYPTED_MANIFEST: u16 = 1 << 6;
pub const FLAG_IS_SIGNED: u16 = 1 << 8;

#[derive(Debug, Clone)]
pub struct PbarHeader {
    pub version: u16,
    pub feature_flags: u16,
    pub salt: [u8; 16],
    pub base_nonce: [u8; 12],
    pub manifest_size: u32,
    pub signature_block: Option<PbarSignatureBlock>,
}

#[derive(Debug, Clone)]
pub struct PbarSignatureBlock {
    pub sig_type: u8,
    pub public_key: [u8; 32],
    pub signature: [u8; 64],
}

impl PbarHeader {
    pub fn new(is_encrypted: bool, is_compressed: bool, manifest_size: u32) -> Self {
        use rand::RngCore;

        let mut salt = [0u8; 16];
        let mut base_nonce = [0u8; 12];
        let mut rng = rand::thread_rng();
        rng.fill_bytes(&mut salt);
        rng.fill_bytes(&mut base_nonce);

        let mut feature_flags = 0u16;
        if is_encrypted {
            feature_flags |= FLAG_IS_ENCRYPTED | FLAG_ENCRYPTED_MANIFEST;
        }
        if is_compressed {
            feature_flags |= FLAG_IS_COMPRESSED;
        }

        Self {
            version: PBAR_VERSION,
            feature_flags,
            salt,
            base_nonce,
            manifest_size,
            signature_block: None,
        }
    }

    pub fn is_encrypted(&self) -> bool {
        (self.feature_flags & FLAG_IS_ENCRYPTED) != 0
    }

    pub fn is_compressed(&self) -> bool {
        (self.feature_flags & FLAG_IS_COMPRESSED) != 0
    }

    pub fn is_signed(&self) -> bool {
        (self.feature_flags & FLAG_IS_SIGNED) != 0
    }

    pub fn write_to<W: Write>(&self, mut writer: W) -> io::Result<()> {
        writer.write_all(PBAR_MAGIC)?;
        writer.write_all(&self.version.to_be_bytes())?;
        writer.write_all(&self.feature_flags.to_be_bytes())?;
        writer.write_all(&self.salt)?;
        writer.write_all(&self.base_nonce)?;
        writer.write_all(&self.manifest_size.to_be_bytes())?;

        if let Some(sig) = &self.signature_block {
            writer.write_all(&[sig.sig_type])?;
            writer.write_all(&sig.public_key)?;
            writer.write_all(&sig.signature)?;
        }

        Ok(())
    }

    pub fn read_from<R: Read>(mut reader: R) -> io::Result<Self> {
        let mut magic = [0u8; 4];
        reader.read_exact(&mut magic)?;
        if &magic != PBAR_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid PBAR magic header. File is not a valid PBAR container.",
            ));
        }

        let mut version_bytes = [0u8; 2];
        reader.read_exact(&mut version_bytes)?;
        let version = u16::from_be_bytes(version_bytes);

        let mut flags_bytes = [0u8; 2];
        reader.read_exact(&mut flags_bytes)?;
        let feature_flags = u16::from_be_bytes(flags_bytes);
        let supported = FLAG_IS_ENCRYPTED | FLAG_IS_COMPRESSED | FLAG_ENCRYPTED_MANIFEST;
        if version != PBAR_VERSION || feature_flags & !supported != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Unsupported backup format",
            ));
        }

        let mut salt = [0u8; 16];
        reader.read_exact(&mut salt)?;

        let mut base_nonce = [0u8; 12];
        reader.read_exact(&mut base_nonce)?;

        let mut size_bytes = [0u8; 4];
        reader.read_exact(&mut size_bytes)?;
        let manifest_size = u32::from_be_bytes(size_bytes);

        let signature_block = if (feature_flags & FLAG_IS_SIGNED) != 0 {
            let mut sig_type = [0u8; 1];
            reader.read_exact(&mut sig_type)?;
            let mut public_key = [0u8; 32];
            reader.read_exact(&mut public_key)?;
            let mut signature = [0u8; 64];
            reader.read_exact(&mut signature)?;
            Some(PbarSignatureBlock {
                sig_type: sig_type[0],
                public_key,
                signature,
            })
        } else {
            None
        };

        Ok(Self {
            version,
            feature_flags,
            salt,
            base_nonce,
            manifest_size,
            signature_block,
        })
    }
}

// ---------------------------------------------------------------------------
// Manifest
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PbarManifest {
    pub format_version: String,
    pub created_at: String,
    pub creator: String,
    pub security: SecurityInfo,
    pub system_info: SystemInfo,
    pub archive_contents: ArchiveContents,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecurityInfo {
    pub encrypted: bool,
    pub signed: bool,
    pub signature_type: String,
    pub kdf: String,
    pub cipher: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemInfo {
    pub distro: String,
    pub release: String,
    pub kernel: String,
    pub arch: String,
    pub hostname: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveContents {
    pub apps: ComponentInfo,
    pub flatpak: ComponentInfo,
    pub home_dotfiles: HomeInfo,
    pub keys: KeysInfo,
    pub systemd_services: ComponentInfo,
    pub wifib: NetworkInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkInfo {
    pub included: bool,
    #[serde(default)]
    pub count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComponentInfo {
    pub included: bool,
    #[serde(default)]
    pub count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package_manager: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HomeInfo {
    pub included: bool,
    pub uncompressed_size_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeysInfo {
    pub included: bool,
    pub gpg_keys: bool,
    pub ssh_keys: bool,
}

impl PbarManifest {
    pub fn to_json_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec_pretty(self)
    }

    pub fn from_json_slice(slice: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(slice)
    }
}

// ---------------------------------------------------------------------------
// Streaming chunked AEAD
// ---------------------------------------------------------------------------

pub const CHUNK_SIZE: usize = 64 * 1024; // 64 KB

pub fn derive_argon2_key(passphrase: &[u8], salt: &[u8; 16]) -> io::Result<[u8; 32]> {
    let mut key = [0u8; 32];
    Argon2::default()
        .hash_password_into(passphrase, salt, &mut key)
        .map_err(|e| io::Error::other(format!("Argon2 KDF failed: {e}")))?;
    Ok(key)
}

pub fn derive_chunk_nonce(
    base_nonce: &[u8; 12],
    chunk_index: u64,
) -> GenericArray<u8, aes_gcm::aead::consts::U12> {
    let mut nonce = *base_nonce;
    let idx_bytes = chunk_index.to_be_bytes();
    for i in 0..8 {
        nonce[4 + i] ^= idx_bytes[i];
    }
    GenericArray::clone_from_slice(&nonce)
}

pub fn construct_ad(chunk_index: u64) -> Vec<u8> {
    let mut ad = Vec::with_capacity(12);
    ad.extend_from_slice(&chunk_index.to_be_bytes());
    ad.extend_from_slice(b"PBAR");
    ad
}

/// Writer wrapper that streams plaintext, encrypts in 64 KB AEAD chunks, and writes to the sink.
pub struct PbarChunkWriter<W: Write> {
    writer: W,
    cipher: Option<Aes256Gcm>,
    base_nonce: [u8; 12],
    chunk_index: u64,
    buffer: Vec<u8>,
    bytes_written: u64,
}

impl<W: Write> PbarChunkWriter<W> {
    pub fn new(writer: W, key: Option<[u8; 32]>, base_nonce: [u8; 12]) -> Self {
        let cipher = key.map(|k| Aes256Gcm::new(GenericArray::from_slice(&k)));
        Self {
            writer,
            cipher,
            base_nonce,
            chunk_index: 0,
            buffer: Vec::with_capacity(CHUNK_SIZE),
            bytes_written: 0,
        }
    }

    pub fn total_bytes_written(&self) -> u64 {
        self.bytes_written
    }

    fn flush_chunk(&mut self) -> io::Result<()> {
        if self.buffer.is_empty() {
            return Ok(());
        }

        if let Some(ref cipher) = self.cipher {
            let nonce = derive_chunk_nonce(&self.base_nonce, self.chunk_index);
            let ad = construct_ad(self.chunk_index);
            let ciphertext = cipher
                .encrypt(
                    &nonce,
                    Payload {
                        msg: &self.buffer,
                        aad: &ad,
                    },
                )
                .map_err(|_| io::Error::other("AES-GCM chunk encryption failed"))?;

            let chunk_len = ciphertext.len() as u32;
            self.writer.write_all(&chunk_len.to_be_bytes())?;
            self.writer.write_all(&ciphertext)?;
        } else {
            self.writer.write_all(&self.buffer)?;
        }

        self.bytes_written += self.buffer.len() as u64;
        self.chunk_index += 1;
        self.buffer.clear();
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<W> {
        self.flush_chunk()?;
        self.writer.flush()?;
        Ok(self.writer)
    }
}

impl<W: Write> Write for PbarChunkWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut written = 0;
        while written < buf.len() {
            let space = CHUNK_SIZE - self.buffer.len();
            let to_copy = (buf.len() - written).min(space);
            self.buffer
                .extend_from_slice(&buf[written..written + to_copy]);
            written += to_copy;

            if self.buffer.len() == CHUNK_SIZE {
                self.flush_chunk()?;
            }
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_chunk()?;
        self.writer.flush()
    }
}

/// Reader wrapper that reads 64 KB AEAD chunks and decrypts into a plaintext stream.
pub struct PbarChunkReader<R: Read> {
    reader: R,
    cipher: Option<Aes256Gcm>,
    base_nonce: [u8; 12],
    chunk_index: u64,
    buffer: Vec<u8>,
    buffer_offset: usize,
    eof: bool,
}

impl<R: Read> PbarChunkReader<R> {
    pub fn new(reader: R, key: Option<[u8; 32]>, base_nonce: [u8; 12]) -> Self {
        let cipher = key.map(|k| Aes256Gcm::new(GenericArray::from_slice(&k)));
        Self {
            reader,
            cipher,
            base_nonce,
            chunk_index: 0,
            buffer: Vec::new(),
            buffer_offset: 0,
            eof: false,
        }
    }

    fn read_next_chunk(&mut self) -> io::Result<bool> {
        if self.eof {
            return Ok(false);
        }

        if let Some(ref cipher) = self.cipher {
            let mut len_bytes = [0u8; 4];
            loop {
                match self.reader.read(&mut len_bytes[..1]) {
                    Ok(0) => {
                        self.eof = true;
                        return Ok(false);
                    }
                    Ok(_) => break,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error),
                }
            }
            self.reader.read_exact(&mut len_bytes[1..])?;
            let chunk_len = u32::from_be_bytes(len_bytes) as usize;
            if !(17..=CHUNK_SIZE + 16).contains(&chunk_len) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Invalid archive chunk size",
                ));
            }
            let mut ciphertext = vec![0u8; chunk_len];
            self.reader.read_exact(&mut ciphertext)?;

            let nonce = derive_chunk_nonce(&self.base_nonce, self.chunk_index);
            let ad = construct_ad(self.chunk_index);

            let plaintext = cipher
                .decrypt(
                    &nonce,
                    Payload {
                        msg: &ciphertext,
                        aad: &ad,
                    },
                )
                .map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "AES-GCM decryption failed or bad password/tag",
                    )
                })?;

            self.buffer = plaintext;
            self.buffer_offset = 0;
            self.chunk_index += 1;
            Ok(true)
        } else {
            let mut raw_buf = vec![0u8; CHUNK_SIZE];
            let n = self.reader.read(&mut raw_buf)?;
            if n == 0 {
                self.eof = true;
                return Ok(false);
            }
            raw_buf.truncate(n);
            self.buffer = raw_buf;
            self.buffer_offset = 0;
            Ok(true)
        }
    }
}

impl<R: Read> Read for PbarChunkReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.buffer_offset >= self.buffer.len() && !self.read_next_chunk()? {
            return Ok(0);
        }

        let available = self.buffer.len() - self.buffer_offset;
        let to_read = buf.len().min(available);
        buf[..to_read]
            .copy_from_slice(&self.buffer[self.buffer_offset..self.buffer_offset + to_read]);
        self.buffer_offset += to_read;
        Ok(to_read)
    }
}
