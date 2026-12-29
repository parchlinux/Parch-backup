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
    /// ParchBeam: transfer a backup archive between two machines over the LAN
    Beam(BeamArgs),
    // Schedule(ScheduleArgs),
}

#[derive(Args)]
pub struct BeamArgs {
    #[command(subcommand)]
    pub action: BeamAction,
}

#[derive(Subcommand)]
pub enum BeamAction {
    /// Send a backup over the local network
    Send(BeamSendArgs),
    /// Receive a backup over the local network
    Receive(BeamReceiveArgs),
}

#[derive(Args, Clone)]
pub struct BeamSendArgs {
    /// Path to the .pbar archive to transfer (optional if live mode or live files/components are specified)
    #[arg(help = "Path to the .pbar archive to transfer")]
    pub archive: Option<String>,
    /// Create a backup from selected files or components before sending
    #[arg(long, help = "Create a backup from the selected files or components")]
    pub live: bool,
    /// Specific live files or directories to send
    #[arg(long, help = "Specific live files or directories to send", num_args(1..))]
    pub files: Vec<String>,
    /// Live backup: installed apps names
    #[arg(long, help = "Live backup: installed apps names")]
    pub apps: bool,
    /// Live backup: home directory
    #[arg(long, help = "Live backup: home directory")]
    pub home: bool,
    /// Live backup: included subdirectories/files in home directory
    #[arg(long, help = "Live backup: included home subdirectories/files", num_args(1..))]
    pub include_dir: Vec<String>,
    /// Live backup: excluded directories from home backup
    #[arg(long, help = "Live backup: excluded directories from home", num_args(1..))]
    pub exclude_dir: Vec<String>,
    /// Live backup: flatpak applications
    #[arg(long, help = "Live backup: flatpak applications")]
    pub flatpak: bool,
    /// Live backup: GPG and SSH keys
    #[arg(long, help = "Live backup: GPG and SSH keys")]
    pub keys: bool,
    /// Live backup: saved Wi-Fi network profiles
    #[arg(long, help = "Live backup: saved Wi-Fi network profiles")]
    pub networks: bool,
    /// Password for encrypted archives
    #[arg(long, help = "Password for encrypted archives")]
    pub password: Option<String>,
    /// UDP port for the QUIC listener
    #[arg(long, help = "UDP port for the QUIC listener", default_value_t = 43331)]
    pub port: u16,
    /// How long (seconds) to keep advertising before timing out
    #[arg(
        long,
        help = "How long (seconds) to keep advertising",
        default_value_t = 300
    )]
    pub timeout: u64,
}

#[derive(Args)]
pub struct BeamReceiveArgs {
    /// Directory to save the received archive into
    #[arg(
        long,
        help = "Directory to save the received archive",
        default_value = "~/Backups"
    )]
    pub dest: Option<String>,
    /// Password for encrypted archives
    #[arg(long, help = "Password for encrypted archives")]
    pub password: Option<String>,
    /// Peer address to connect to directly, e.g. 192.168.1.20:43331
    #[arg(long, help = "Peer address (skips mDNS discovery)")]
    pub peer: Option<String>,
    /// How long (seconds) to wait for a sender to appear on the LAN
    #[arg(
        long,
        help = "How long (seconds) to wait for a sender",
        default_value_t = 30
    )]
    pub timeout: u64,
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

// #[derive(Args)]
// pub struct ScheduleArgs {
//     /// Cron expression for scheduling
//     /// sec  min   hour   day of month   month   day of week   year
//     #[arg(
//         short,
//         long,
//         help = "Cron expression for scheduling backup functionality: \nExample: 'sec  min   hour   day of month   month   day of week   year'\n"
//     )]
//     pub cron: String,
//     /// Backup installed apps names
//     #[arg(long, help = "Backup installed apps names")]
//     pub apps: bool,
//     /// Backup home directory
//     #[arg(long, help = "Backup home directory")]
//     pub home: bool,
//     /// Execluded directories from backup
//     #[arg(long, help = "Excluded directories from backup", num_args(1..))]
//     pub exclude_dir: Vec<String>,
//     /// Backup flatpak applications
//     #[arg(long, help = "Backup flatpak applications")]
//     pub flatpak: bool,
//     /// Backup keys
//     #[arg(long, help = "Backup keys")]
//     pub keys: bool,
//     /// Use Encryption
//     #[arg(
//         long,
//         help = "Use Encryption, pass the password",
//         long_help = "Encrypt the backup and prompt for the password"
//     )]
//     pub encrypt: bool,
//     /// Encryption key
//     #[arg(long, help = "Encryption key", requires = "encrypt")]
//     pub encrypt_key: Option<String>,
// }

pub fn parse_cli() -> Cli {
    Cli::parse()
}
