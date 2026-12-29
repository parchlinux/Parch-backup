# Parch Backup

Back up home files, installed apps, SSH and GPG keys, and saved Wi-Fi networks on Parch Linux. Use the desktop app or the CLI.

## Backup and restore

```sh
# Save home files and prompt for a password
parch-backup backup --home --encrypt

# Back up specific home folders
parch-backup backup --home --include-dir Documents Pictures --archive-path ~/Backups

# Verify a backup and list what it contains
parch-backup restore ~/Backups/example.pbar --preview

# Restore files to a separate folder
parch-backup restore ~/Backups/example.pbar --dest ~/Recovered
```

By default, restore uses your home folder and also restores packages, Flatpaks and Wi-Fi profiles in the archive. Use `--dest` to restore files only. Existing files are kept unless you choose **Replace existing files** in the app or pass `--overwrite`. The app asks for a password when the selected archive is encrypted.

Arch packages are reinstalled by name. Flatpak backups record the app ref, remote and installation scope. The recorded remotes must be configured on the destination. Wi-Fi operations require NetworkManager and administrator approval.

## ParchBeam

Use **Beam** to send an existing backup or select files and folders to package for transfer. On the other machine, choose **Receive** and compare the pairing code shown on both screens. Once the transfer finishes, you can open the archive in Restore and review your options.

```sh
# Send an existing archive
parch-backup beam send ~/Backups/example.pbar

# Send selected paths
parch-backup beam send --files ~/Documents /mnt/drive/photos

# Receive using local discovery or a direct address
parch-backup beam receive --dest ~/Backups
parch-backup beam receive --dest ~/Backups --peer 192.168.1.20:43331
```

Beam can resume sending the same archive after an interruption. When sending selected files, Beam prepares a temporary archive first. Use an existing backup when you need to restart the sender and resume the same archive later.

## Build

```sh
cargo build --locked --release
cargo build --locked --release --features gui
cargo test --locked --features gui
```

The desktop build needs GTK 4.12, Libadwaita 1.7 and VTE for GTK 4 version 0.84 or later. Beam tests open local UDP and Unix sockets.

## TODO

- [ ] Supporting scheduling
- [ ] Writing PKGBUILD
