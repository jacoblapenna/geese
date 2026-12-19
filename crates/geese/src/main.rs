//! The `geese` command: every peer of an install, and the operator's tools.

use std::io::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use geese::config::Config;
use geese::host::Host;
use geese::peer::{Peer, Say, Tempo, Tunnelled};
use geese::tunnel::Tunnel;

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
    /// Run one peer from its config file, until it is stopped.
    ///
    /// The file says which peer this is (the user's, the concierge, a
    /// model peer or a service peer), where it keeps its state, and
    /// which other peers it works with. It brings up the peer's
    /// WireGuard interface, which needs `CAP_NET_ADMIN`, and serves the
    /// peer's repos inside it and nowhere else.
    Run {
        /// The peer's config file, in TOML.
        #[arg(long, value_name = "FILE")]
        config: PathBuf,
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
        Command::Run { config } => return Err(serve(&config).await),
    }
    Ok(())
}

/// Run the peer a config file describes. It answers only with why the
/// peer could not start or could not go on.
async fn serve(config: &std::path::Path) -> Box<dyn std::error::Error> {
    let stopped = async {
        let config = Config::read(config)?;
        // a closed stderr is no reason for a peer to stop
        let say: Say = Arc::new(|line| drop(writeln!(std::io::stderr(), "geese: {line}")));
        let tunnel = Tunnel::up(&config.state, &config.tunnel.interface, config.tunnel.port)?;
        let host = Arc::new(Host::open(&config.state, tunnel.clone()).await?);
        let at = SocketAddr::new(tunnel.address().into(), config.tunnel.serve_port);
        let name = config.name.clone();
        // before anything listens: opening the peer evicts every reader
        // the config no longer explains
        let peer = Peer::open(config, host.clone()).await?;
        let _serving = geese::serve::serve(&host, at).await?;
        say(&format!("{name} is {}, serving at {at}", host.did()));
        let mut running = peer.start(&Tunnelled, Tempo::default(), say).await?;
        Err::<(), Box<dyn std::error::Error>>(running.stopped().await.into())
    };
    match stopped.await {
        Err(why) => why,
        Ok(()) => "the peer stopped".into(),
    }
}
