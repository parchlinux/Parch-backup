use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum BackupPhase {
    Scanning,
    Networks,
    Packages,
    Flatpaks,
    Home,
    Keys,
    Compressing,
    Encrypting,
    Restoring,
    ApplyingRestore,
    Done,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ProgressEvent {
    Started {
        total_files: usize,
        total_bytes: u64,
    },
    FileProgress {
        file_name: String,
        bytes_processed: u64,
    },
    PhaseChanged(BackupPhase),
    StatusMessage(String),
    Preview {
        summary: String,
        paths: Vec<String>,
    },
    Completed,
    Error(String),
}
