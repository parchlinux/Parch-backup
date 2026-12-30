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
    Transferring,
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
    TransferProgress {
        fraction: Option<f64>,
        detail: String,
    },
    PhaseChanged(BackupPhase),
    StatusMessage(String),
    Preview {
        summary: String,
        paths: Vec<String>,
    },
    Warning(String),
    Completed,
    Error(String),
}
