<p align="center">
  <img src="assets/parch-backup.svg" width="96" height="96" alt="Parch Backup icon" />
</p>

<h1 align="center">Parch Backup</h1>

<p align="center">
  Back up, restore, and transfer home files, installed apps, SSH/GPG keys, and saved Wi-Fi profiles on Parch Linux.
</p>

## Features

- **`.pbar` container format** with streaming chunked AES-256-GCM encryption and Argon2id key derivation
- **Packages & Flatpaks** via `paru`, `yay`, or `pacman` (plus Flatpak ref, remote, and scope); local or unavailable packages are skipped with a warning during restore
- **Keys & Wi-Fi profiles** (`~/.ssh`, `~/.gnupg`, and NetworkManager profiles kept in memory without plaintext temp files)
- **Transfer over SSH** using the system `rsync` binary with automatic resume (`--partial`)
- **GTK4 + Libadwaita + Blueprint** desktop app (`parch-backup-gui`) with responsive layout, recent backups list, archive inspection, theme selector, and keyboard shortcuts

## CLI Usage

```sh
# Save home files and prompt for a password
parch-backup backup --home --encrypt

# Back up specific home folders
parch-backup backup --home --include-dir Documents Pictures --archive-path ~/Backups

# Verify a backup and list what it contains
parch-backup restore ~/Backups/example.pbar --preview

# Restore files to a separate folder
parch-backup restore ~/Backups/example.pbar --dest ~/Recovered

# Send a backup to another computer over SSH (requires rsync + openssh)
parch-backup transfer send ~/Backups/example.pbar --host user@192.168.1.20

# Receive a backup from another computer over SSH
parch-backup transfer receive --host user@192.168.1.10 --remote-path ~/Backups/example.pbar
```

By default, restore uses your home folder and also restores packages, Flatpaks, and Wi-Fi profiles in the archive. Use `--dest` to restore files only. Existing files are kept unless you enable **Replace existing files** in the app or pass `--overwrite`.

## Build & Run

```sh
# Run the desktop app (default)
cargo run

# Build release binaries (CLI + GUI)
cargo build --locked --release

# Build CLI only (no GTK or Blueprint required)
cargo build --locked --no-default-features --bin parch-backup

# Run tests
cargo test --locked
```

Desktop builds require **GTK 4.12+**, **Libadwaita 1.7+**, **`blueprint-compiler`**, and **`glib-compile-resources`** (`glib2`).

## Packaging (Arch / Parch Linux)

A ready-to-use `PKGBUILD` is provided in [`pkgbuild/PKGBUILD`](pkgbuild/PKGBUILD):

```sh
cd pkgbuild
makepkg -si
```

## License

Licensed under the [GPL-3.0-or-later](LICENSE).
