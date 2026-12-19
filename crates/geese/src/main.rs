//! The `geese` command: every peer of an install, and the operator's tools.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// A self-hosted personal assistant where every tool call is a signed
/// record.
#[derive(Debug, Parser)]
#[command(name = "geese", version, about, propagate_version = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Print the DID of the peer kept in a state folder, minting it first
    /// if the folder is new.
    ///
    /// A peer's DID is how every other peer names it: in the capability
    /// that lets it read a repo, and in the record that says what it may
    /// ask for.
    Id {
        /// The peer's state folder. It holds the peer's key, so it stays
        /// on this machine.
        #[arg(long, value_name = "FOLDER")]
        state: PathBuf,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli.command).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("geese: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(command: Command) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        Command::Id { state } => {
            let identity = geese::identity::open(&state).await?;
            // a closed stdout is an error to report, never a panic
            writeln!(std::io::stdout(), "{}", identity.did())?;
        }
    }
    Ok(())
}
