use parch_backup::pbar::header::{PbarHeader, PBAR_MAGIC};
use parch_backup::pbar::manifest::{
    ArchiveContents, ComponentInfo, HomeInfo, KeysInfo, NetworkInfo, PbarManifest, SecurityInfo,
    SystemInfo,
};
use parch_backup::pbar::stream::{derive_argon2_key, PbarChunkReader, PbarChunkWriter};
use std::io::{Read, Write};

#[test]
fn test_header_serialization_roundtrip() {
    let original = PbarHeader::new(true, true, 512);
    let mut buffer = Vec::new();
    original.write_to(&mut buffer).expect("Write header");

    assert_eq!(&buffer[0..4], PBAR_MAGIC);

    let parsed = PbarHeader::read_from(&buffer[..]).expect("Read header");
    assert_eq!(parsed.version, original.version);
    assert_eq!(parsed.feature_flags, original.feature_flags);
    assert_eq!(parsed.salt, original.salt);
    assert_eq!(parsed.base_nonce, original.base_nonce);
    assert_eq!(parsed.manifest_size, 512);
    assert!(parsed.is_encrypted());
    assert!(parsed.is_compressed());
}

#[test]
fn test_manifest_json_serialization() {
    let manifest = PbarManifest {
        format_version: "1.2".to_string(),
        created_at: "2026-08-02T12:00:00Z".to_string(),
        creator: "Parch Backup v0.1.0".to_string(),
        security: SecurityInfo {
            encrypted: true,
            signed: false,
            signature_type: "None".to_string(),
            kdf: "Argon2id".to_string(),
            cipher: "AES-256-GCM".to_string(),
        },
        system_info: SystemInfo {
            distro: "Parch Linux".to_string(),
            release: "2026.07".to_string(),
            kernel: "6.10.2".to_string(),
            arch: "x86_64".to_string(),
            hostname: "parch-desktop".to_string(),
        },
        archive_contents: ArchiveContents {
            apps: ComponentInfo {
                included: true,
                count: 100,
                package_manager: Some("paru".to_string()),
                file_path: Some("appsb/apps.txt".to_string()),
            },
            flatpak: ComponentInfo {
                included: true,
                count: 5,
                package_manager: None,
                file_path: Some("flatpakb/flatpak_apps.txt".to_string()),
            },
            home_dotfiles: HomeInfo {
                included: true,
                uncompressed_size_bytes: 1048576,
                file_path: Some("homeb/home_backup.tar.gz".to_string()),
            },
            keys: KeysInfo {
                included: true,
                gpg_keys: true,
                ssh_keys: true,
            },
            systemd_services: ComponentInfo {
                included: false,
                count: 0,
                package_manager: None,
                file_path: None,
            },
            wifib: NetworkInfo {
                included: false,
                count: 0,
                file_path: None,
            },
        },
    };

    let json_bytes = manifest.to_json_bytes().expect("To JSON");
    let parsed_manifest = PbarManifest::from_json_slice(&json_bytes).expect("From JSON");

    assert_eq!(parsed_manifest.format_version, "1.2");
    assert_eq!(parsed_manifest.system_info.distro, "Parch Linux");
    assert_eq!(parsed_manifest.archive_contents.apps.count, 100);
}

#[test]
fn test_streaming_encryption_roundtrip() {
    let passphrase = b"secret-passphrase";
    let salt = [42u8; 16];
    let base_nonce = [7u8; 12];

    let key = derive_argon2_key(passphrase, &salt).expect("Argon2 KDF");

    let sample_data =
        b"Hello, Parch Linux PBAR container format streaming test data! ".repeat(1000);

    let mut output_buf = Vec::new();
    {
        let mut writer = PbarChunkWriter::new(&mut output_buf, Some(key), base_nonce);
        writer.write_all(&sample_data).expect("Write data");
        writer.finish().expect("Finish writer");
    }

    let mut reader = PbarChunkReader::new(&output_buf[..], Some(key), base_nonce);
    let mut decrypted_data = Vec::new();
    reader
        .read_to_end(&mut decrypted_data)
        .expect("Read decrypted");

    assert_eq!(sample_data, decrypted_data);
}

#[test]
fn test_consolidate_layout_encrypted_roundtrip() {
    // Mirrors the consolidate_backups() layout: plaintext PBAR header at the
    // start of the file, then manifest bytes + payload written through the
    // (encrypted) PbarChunkWriter. Restore must read the header raw and the
    // manifest through the chunk reader. Regression test for the header being
    // written through the encrypted chunk writer, which made encrypted
    // archives unreadable.
    use std::fs;
    use std::io::{Read, Write};

    let passphrase = b"consolidate-roundtrip-pass";
    let manifest_bytes = br#"{"format_version":"1.2","hello":"world"}"#.to_vec();
    let payload = b"payload data ".repeat(4096);

    let dir = std::env::temp_dir().join(format!("pbar_test_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("roundtrip.pbar");
    {
        let header = PbarHeader::new(true, true, manifest_bytes.len() as u32);
        let key = derive_argon2_key(passphrase, &header.salt).expect("Argon2 KDF");

        let mut archive_file = fs::File::create(&path).unwrap();
        header.write_to(&mut archive_file).unwrap();

        let mut writer = PbarChunkWriter::new(archive_file, Some(key), header.base_nonce);
        writer.write_all(&manifest_bytes).unwrap();
        writer.write_all(&payload).unwrap();
        writer.finish().unwrap();
    }

    let mut file = fs::File::open(&path).unwrap();
    let header = PbarHeader::read_from(&mut file).unwrap();
    assert!(header.is_encrypted(), "header must be plaintext-readable");

    let key = derive_argon2_key(passphrase, &header.salt).expect("Argon2 KDF");
    let mut chunk_reader = PbarChunkReader::new(file, Some(key), header.base_nonce);

    let mut manifest_out = vec![0u8; header.manifest_size as usize];
    chunk_reader.read_exact(&mut manifest_out).unwrap();
    assert_eq!(
        manifest_out, manifest_bytes,
        "manifest must decrypt correctly"
    );

    let mut payload_out = Vec::new();
    chunk_reader.read_to_end(&mut payload_out).unwrap();
    assert_eq!(payload_out, payload, "payload must decrypt correctly");

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn test_home_include_directory_filtering() {
    use std::fs::{self, File};
    use std::io::Write;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    let dir = std::env::temp_dir().join(format!("home_inc_test_{}", std::process::id()));
    let src_home = dir.join("home");
    let doc_dir = src_home.join("Documents");
    let pic_dir = src_home.join("Pictures");
    fs::create_dir_all(&doc_dir).unwrap();
    fs::create_dir_all(&pic_dir).unwrap();

    let doc_file = doc_dir.join("notes.txt");
    let pic_file = pic_dir.join("photo.png");
    File::create(&doc_file)
        .unwrap()
        .write_all(b"doc notes")
        .unwrap();
    File::create(&pic_file)
        .unwrap()
        .write_all(b"photo bytes")
        .unwrap();

    let target_tar = dir.join("home_backup.tar.gz");
    let interrupted = Arc::new(AtomicBool::new(false));
    let include_dirs = vec!["Documents".to_string()];

    parch_backup::utils::compression::compress_directory(
        &src_home,
        &target_tar,
        Some(&include_dirs),
        None,
        &interrupted,
    )
    .expect("Compress included dirs");

    let tar_file = File::open(&target_tar).unwrap();
    let gz_decoder = flate2::read::GzDecoder::new(tar_file);
    let mut archive = tar::Archive::new(gz_decoder);

    let entries: Vec<String> = archive
        .entries()
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path().unwrap().to_string_lossy().to_string())
        .collect();

    assert!(entries.iter().any(|p| p.contains("Documents")));
    assert!(entries.iter().any(|p| p.contains("notes.txt")));
    assert!(!entries.iter().any(|p| p.contains("Pictures")));
    assert!(!entries.iter().any(|p| p.contains("photo.png")));

    fs::remove_dir_all(&dir).ok();
}

#[test]
fn cli_backup_checks_integrity_and_preserves_existing_files() {
    use std::{fs, path::Path, process::Command};

    fn run(home: &Path, args: &[&str]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_parch-backup"))
            .env("HOME", home)
            .current_dir(home)
            .args(args)
            .output()
            .unwrap()
    }

    let workspace = tempfile::tempdir().unwrap();
    let home = workspace.path().join("home");
    let source = home.join("My Documents");
    let destination = home.join("Backups");
    let restored = workspace.path().join("restored");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("notes"), "backup data").unwrap();
    fs::write(home.join("apps.txt"), "existing app list").unwrap();

    let result = run(
        &home,
        &["backup", "--home", "--include-dir", "My Documents"],
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        fs::read_to_string(home.join("apps.txt")).unwrap(),
        "existing app list"
    );
    let archive = fs::read_dir(&destination)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let archive_path = archive.to_str().unwrap();
    let dest = restored.to_str().unwrap();
    let result = run(
        &home,
        &["restore", archive_path, "--dest", dest, "--preview"],
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(!restored.exists());

    fs::create_dir_all(restored.join("My Documents")).unwrap();
    let existing = restored.join("My Documents/notes");
    fs::write(&existing, "existing data").unwrap();
    assert!(!run(&home, &["restore", archive_path, "--dest", dest])
        .status
        .success());
    assert_eq!(fs::read_to_string(&existing).unwrap(), "existing data");
    let result = run(
        &home,
        &["restore", archive_path, "--dest", dest, "--overwrite"],
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(fs::read_to_string(&existing).unwrap(), "backup data");

    let truncated = workspace.path().join("truncated.pbar");
    let mut damaged = fs::read(&archive).unwrap();
    damaged.truncate(damaged.len() - 3);
    fs::write(&truncated, damaged).unwrap();
    fs::write(&existing, "saved data").unwrap();
    let result = run(
        &home,
        &[
            "restore",
            truncated.to_str().unwrap(),
            "--dest",
            dest,
            "--overwrite",
        ],
    );
    assert!(!result.status.success());
    assert_eq!(fs::read_to_string(existing).unwrap(), "saved data");
}
