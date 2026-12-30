use clap::Parser;
use parch_backup::cli::{Cli, Commands, TransferAction};
use parch_backup::transfer::{self, TransferArgs, TransferDirection};

fn main() {
    let result = match Cli::parse().command {
        Commands::Backup(args) => parch_backup::backup::handle_backup(&args),
        Commands::Restore(args) => parch_backup::restore::handle_restore(&args),
        Commands::Transfer(cmd) => {
            let args = match cmd.action {
                TransferAction::Send(a) => TransferArgs {
                    direction: TransferDirection::Send,
                    local_path: a.archive_path,
                    remote_host: a.host,
                    remote_path: a.remote_path,
                    port: a.port,
                },
                TransferAction::Receive(a) => TransferArgs {
                    direction: TransferDirection::Receive,
                    local_path: a.dest,
                    remote_host: a.host,
                    remote_path: a.remote_path,
                    port: a.port,
                },
            };
            transfer::handle_transfer(&args)
        }
    };
    if let Err(error) = result {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
