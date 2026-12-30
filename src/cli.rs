use clap::{Args, Parser, Subcommand};

#[derive(Parser)]
#[command(
    author = "DanielcoderX",
    version,
    about = "Back up and restore files, apps and settings"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand)]
pub enum Commands {
    /// Backup functionality
    Backup(BackupArgs),
    /// Restore functionality
    Restore(RestoreArgs),
    /// Transfer backups over SSH using rsync
    Transfer(TransferArgs),
}

#[derive(Args)]
pub struct TransferArgs {
    #[command(subcommand)]
    pub action: TransferAction,
}

#[derive(Subcommand)]
pub enum TransferAction {
    /// Send a local .pbar backup to a remote host over SSH
    Send(TransferSendArgs),
    /// Receive a .pbar backup from a remote host over SSH
    Receive(TransferReceiveArgs),
}

#[derive(Args)]
pub struct TransferSendArgs {
    /// Local .pbar backup file to send
    pub archive_path: String,
    /// Remote host, e.g. user@192.168.1.20
    #[arg(long)]
    pub host: String,
    /// Remote destination directory
    #[arg(long, default_value = "~/Backups/")]
    pub remote_path: String,
    /// Optional SSH port
    #[arg(long)]
    pub port: Option<u16>,
}

#[derive(Args)]
pub struct TransferReceiveArgs {
    /// Remote host, e.g. user@192.168.1.10
    #[arg(long)]
    pub host: String,
    /// Remote .pbar file or directory to pull
    #[arg(long, default_value = "~/Backups/")]
    pub remote_path: String,
    /// Local destination directory
    #[arg(long, default_value = "~/Backups")]
    pub dest: String,
    /// Optional SSH port
    #[arg(long)]
    pub port: Option<u16>,
}

#[derive(Args, Clone)]
pub struct BackupArgs {
    /// Backup archive location
    #[arg(long, help = "Backup archive location", default_value = "~/Backups")]
    pub archive_path: Option<String>,
    /// Backup installed apps names
    #[arg(long, help = "Backup installed apps names")]
    pub apps: bool,
    /// Backup home directory
    #[arg(long, help = "Backup home directory")]
    pub home: bool,
    /// Selected subdirectories/files in home directory to include in backup
    #[arg(long, help = "Selected subdirectories/files in home directory to include in backup", num_args(1..))]
    pub include_dir: Vec<String>,
    /// Excluded directories from backup
    #[arg(long, help = "Excluded directories from backup", num_args(1..))]
    pub exclude_dir: Vec<String>,
    /// Backup flatpak applications
    #[arg(long, help = "Backup flatpak applications")]
    pub flatpak: bool,
    /// Backup keys
    #[arg(long, help = "Backup keys")]
    pub keys: bool,
    /// Backup saved Wi-Fi networks
    #[arg(long, help = "Backup saved Wi-Fi network profiles (requires polkit)")]
    pub networks: bool,
    /// Use Encryption
    #[arg(
        long,
        help = "Use Encryption, pass the password",
        long_help = "Encrypt the backup and prompt for the password"
    )]
    pub encrypt: bool,
    /// Encryption key
    #[arg(long, help = "Encryption key", requires = "encrypt")]
    pub encrypt_key: Option<String>,
}

#[derive(Args)]
pub struct RestoreArgs {
    /// Restore files under this folder instead of the current home folder
    #[arg(long)]
    pub dest: Option<String>,
    /// Verify the archive and show its contents without restoring
    #[arg(long)]
    pub preview: bool,
    /// Replace existing files
    #[arg(long)]
    pub overwrite: bool,
    /// Archive path
    #[arg(help = "Archive path")]
    pub archive_path: String,
    /// Use Decryption
    #[arg(
        long,
        help = "Use Decryption, pass the password",
        long_help = "Prompt for the password of an encrypted archive"
    )]
    pub decrypt: bool,
    /// Decryption key
    #[arg(long, help = "Decryption key", requires = "decrypt")]
    pub decrypt_key: Option<String>,
}

pub fn parse_cli() -> Cli {
    Cli::parse()
}
