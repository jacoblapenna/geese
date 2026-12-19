//! This peer's WireGuard interface, and the peers it reaches out to.
//!
//! Nothing a Geese peer serves is public. Its repos are served on an
//! address that exists only inside its WireGuard interface, and a request
//! reaches that address only from a peer whose key the interface was
//! told to admit. The kernel does the admitting: a packet from any other
//! key is dropped before a socket sees it.
//!
//! A [`Tunnel`] is that interface, brought up from the peer's state
//! folder:
//!
//! - **A key of its own**, made on first boot with `wg genkey` and kept
//!   beside the signing key. The same key on every boot is the same
//!   address.
//! - **An address nobody assigned.** It is derived from the public key,
//!   by the function every FastATP peer uses, so a peer that knows the
//!   key knows the address.
//! - **No peers.** A new interface admits nobody. The
//!   [`Host`](crate::host::Host) puts a reader on it when a desk admits
//!   one, and a peer this one reads from when it
//!   [reaches](crate::host::Host::reach) out to it.
//!
//! The work is done by the `ip` and `wg` programs, which need
//! `CAP_NET_ADMIN`. Every command line goes through one function, so a
//! test can stand in for them and a refusal names the exact command.

use std::collections::BTreeMap;
use std::io::Write;
use std::net::{Ipv6Addr, SocketAddr};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fastatp::authz::{
    AuthzError, WgTool, WireGuardInterface, check_overlay_support, overlay_address,
};
use fastatp::server::FIREHOSE_PATH;
use fastatp::source::WebSocketSource;
use thiserror::Error;

/// The file, in a peer's state folder, that holds its WireGuard private
/// key.
pub(crate) const KEY_FILE: &str = "wg.key";

/// How often a peer that reached out says it is still there, in seconds.
const KEEPALIVE_SECONDS: &str = "25";

/// What runs a command line and answers with what it printed, or with
/// why it failed.
pub type Run = Arc<dyn Fn(&[String]) -> Result<String, String> + Send + Sync>;

/// Why the interface could not be brought up or changed.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum TunnelError {
    /// The name is not one an interface can have.
    #[error("{0:?} cannot name a network interface: 1 to 15 letters, digits, - or _")]
    Name(String),
    /// A command failed, or said something that could not be used.
    #[error("{command}: {reason}")]
    Command {
        /// The command line.
        command: String,
        /// What it said.
        reason: String,
    },
    /// The private key could not be written to the state folder.
    #[error("the WireGuard key could not be kept in {path}: {source}")]
    Key {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        source: std::io::Error,
    },
    /// A WireGuard public key is not one.
    #[error("{0:?} is not a WireGuard public key")]
    NotAKey(String),
    /// A tunnel inside this process could not be started or used.
    #[error("the tunnel could not be run in this process: {0}")]
    Inside(String),
    /// This machine cannot carry the tunnel's addresses.
    #[error(transparent)]
    Interface(#[from] AuthzError),
}

/// This peer's WireGuard interface. See the module.
#[derive(Clone)]
pub struct Tunnel {
    ifname: String,
    public_key: String,
    address: Ipv6Addr,
    run: Run,
    tool: Arc<WgTool>,
}

impl std::fmt::Debug for Tunnel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tunnel")
            .field("ifname", &self.ifname)
            .field("public_key", &self.public_key)
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

impl Tunnel {
    /// Bring up the interface named `ifname` for the peer kept in
    /// `state`, listening for other peers on UDP port `listen_port`.
    ///
    /// It can be run again: an interface that is already there is
    /// configured again and left up.
    ///
    /// # Errors
    ///
    /// When `ip` or `wg` is missing or refuses (most often for want of
    /// `CAP_NET_ADMIN`), when IPv6 is turned off here, or when the key
    /// cannot be kept in the state folder.
    pub fn up(state: &Path, ifname: &str, listen_port: u16) -> Result<Tunnel, TunnelError> {
        let tunnel = Tunnel::up_with(state, ifname, listen_port, Arc::new(run_program))?;
        // the addresses are IPv6, and a kernel with it turned off takes
        // the commands and carries nothing
        check_overlay_support(ifname, Path::new("/proc"))?;
        Ok(tunnel)
    }

    /// As [`up`](Self::up), with every command line handed to `run`: for
    /// a test without the programs or the privilege.
    ///
    /// # Errors
    ///
    /// As [`up`](Self::up).
    pub fn up_with(
        state: &Path,
        ifname: &str,
        listen_port: u16,
        run: Run,
    ) -> Result<Tunnel, TunnelError> {
        let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        if !(1..=15).contains(&ifname.len()) || !ifname.chars().all(plain) {
            return Err(TunnelError::Name(ifname.to_owned()));
        }
        let key_file = state.join(KEY_FILE);
        if !key_file.exists() {
            let private = command(&run, &["wg", "genkey"])?;
            keep_key(&key_file, private.trim()).map_err(|source| TunnelError::Key {
                path: key_file.clone(),
                source,
            })?;
        }
        if command(&run, &["ip", "link", "show", "dev", ifname]).is_err() {
            command(
                &run,
                &["ip", "link", "add", "dev", ifname, "type", "wireguard"],
            )?;
        }
        let key_path = key_file.to_string_lossy();
        let port = listen_port.to_string();
        command(
            &run,
            &[
                "wg",
                "set",
                ifname,
                "private-key",
                &key_path,
                "listen-port",
                &port,
            ],
        )?;
        let shown = ["wg", "show", ifname, "public-key"];
        let public_key = command(&run, &shown)?.trim().to_owned();
        let address = overlay_address(&public_key).map_err(|error| TunnelError::Command {
            command: shown.join(" "),
            reason: format!("it answered {public_key:?}, which is no public key: {error}"),
        })?;
        // the whole overlay is on this link: any admitted peer's address
        // is reached through it
        let on_link = format!("{address}/64");
        command(
            &run,
            &["ip", "-6", "address", "replace", &on_link, "dev", ifname],
        )?;
        command(&run, &["ip", "link", "set", "dev", ifname, "up"])?;
        let tool = {
            let run = run.clone();
            WgTool::with_runner(ifname, move |argv: &[String]| run(argv))
        };
        Ok(Tunnel {
            ifname: ifname.to_owned(),
            public_key,
            address,
            run,
            tool: Arc::new(tool),
        })
    }

    /// The interface's public key: what another peer admits this one by.
    #[must_use]
    pub fn public_key(&self) -> &str {
        &self.public_key
    }

    /// This peer's address inside the tunnel: where it serves its repos.
    #[must_use]
    pub fn address(&self) -> Ipv6Addr {
        self.address
    }
}

/// The interface as FastATP changes it: a reader's key put on when a
/// desk admits it, and taken off when the last desk lets it go.
impl WireGuardInterface for Tunnel {
    fn peers(&self) -> Result<BTreeMap<String, String>, AuthzError> {
        self.tool.peers()
    }

    fn add_peer(&self, public_key: &str, allowed_ips: &str) -> Result<(), AuthzError> {
        self.tool.add_peer(public_key, allowed_ips)
    }

    fn remove_peer(&self, public_key: &str) -> Result<(), AuthzError> {
        self.tool.remove_peer(public_key)
    }

    fn public_key(&self) -> Result<String, AuthzError> {
        Ok(self.public_key.clone())
    }

    /// Say where a peer is sent to, and keep saying this peer is there:
    /// WireGuard is silent by design, and a router between two peers
    /// forgets a silent pair, so the side that reaches out sends a
    /// keepalive.
    fn set_endpoint(&self, public_key: &str, endpoint: &str) -> Result<(), AuthzError> {
        self.tool.set_endpoint(public_key, endpoint)?;
        let keepalive = [
            "wg",
            "set",
            &self.ifname,
            "peer",
            public_key,
            "persistent-keepalive",
            KEEPALIVE_SECONDS,
        ];
        command(&self.run, &keepalive)
            .map(|_| ())
            .map_err(|refused| AuthzError::Enforcement(refused.to_string()))
    }
}

/// Where the peer whose interface has the key `public_key` serves its
/// repos, when it serves them on `port`.
///
/// # Errors
///
/// When the key is not a WireGuard public key.
pub fn serves_at(public_key: &str, port: u16) -> Result<SocketAddr, TunnelError> {
    let address =
        overlay_address(public_key).map_err(|_| TunnelError::NotAKey(public_key.to_owned()))?;
    Ok(SocketAddr::new(address.into(), port))
}

/// A source that reads the repo of `did` from the peer serving at `at`:
/// its stream over a WebSocket, and its whole repo over HTTP, both
/// inside the tunnel.
#[must_use]
pub fn source(at: SocketAddr, did: &str) -> WebSocketSource {
    // the watch decides how long silence may last, and asks for the
    // whole repo when it has: the source does not also hang up by itself
    WebSocketSource::new(format!("ws://{at}{FIREHOSE_PATH}?did={did}")).recv_timeout(None)
}

fn command(run: &Run, argv: &[&str]) -> Result<String, TunnelError> {
    let owned: Vec<String> = argv.iter().map(|part| (*part).to_owned()).collect();
    run(&owned).map_err(|reason| TunnelError::Command {
        command: argv.join(" "),
        reason,
    })
}

/// Write the private key where only this user can read it: beside its
/// place first and then moved into it, so that a write cut short never
/// leaves half a key where the next boot would take it for a whole one.
pub(crate) fn keep_key(path: &Path, private: &str) -> std::io::Result<()> {
    // the tunnel is the first thing a new peer brings up, so the state
    // folder may not be there yet: made as the identity would make it
    if let Some(folder) = path.parent() {
        crate::identity::create_private(folder)?;
    }
    let mut beside = path.as_os_str().to_owned();
    beside.push(".new");
    let beside = PathBuf::from(beside);
    // whatever was left there goes first, itself and never what it points
    // to. The file is then made new, which a link put in its place fails,
    // so the key is only ever written to a file made here at 0600.
    match std::fs::remove_file(&beside) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&beside)?;
    writeln!(file, "{private}")?;
    file.sync_all()?;
    std::fs::rename(&beside, path)
}

/// Run a program and answer with what it printed.
fn run_program(argv: &[String]) -> Result<String, String> {
    let (program, arguments) = argv.split_first().ok_or("nothing to run")?;
    let output = std::process::Command::new(program)
        .args(arguments)
        .output()
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => format!("{program} is not installed here"),
            _ => error.to_string(),
        })?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        let said = String::from_utf8_lossy(&output.stderr);
        Err(match said.trim() {
            "" => format!("it failed ({})", output.status),
            said => said.to_owned(),
        })
    }
}
