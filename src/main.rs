use clap::Parser;
use parch_backup::cli::{BeamAction, Cli, Commands};

fn main() {
    let result = match Cli::parse().command {
        Commands::Backup(args) => parch_backup::backup::backup::handle_backup(&args),
        Commands::Restore(args) => parch_backup::restore::restore::handle_restore(&args),
        Commands::Beam(args) => match args.action {
            BeamAction::Send(args) => parch_backup::beam::run::run_send(&args),
            BeamAction::Receive(args) => parch_backup::beam::run::run_receive(&args),
        },
    };
    if let Err(error) = result {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
