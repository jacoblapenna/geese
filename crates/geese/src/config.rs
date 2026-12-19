//! A peer's config file: which peer this is, and what the operator
//! decided for it.
//!
//! Every Geese peer is the same program. What makes one the user's
//! peer and another a service peer is this file, read once when the
//! peer starts. It is TOML. It holds no key of any peer and no secret
//! two peers share: a peer's keys are minted on first boot and kept in
//! its state folder, never written here. A hosted model's key is named
//! by the file it is kept in. A credential an MCP server needs is typed
//! on that service peer's own page (`[login]`) and kept in its state
//! folder. `[server.environment]` is for settings; a credential written
//! there would work, and would be in that one peer's file and go to
//! that one server, but the page is the place for it.
//!
//! Nothing in it has a default that names a place. The state folder,
//! the interface, the ports, the address other peers send to, a model's
//! endpoint, a server's command line: each is the operator's to say,
//! and a file that leaves one out is refused with the name of what is
//! missing.
//!
//! ```toml
//! name = "concierge"
//! role = "concierge"
//! state = "/state"
//! cards = "/cards"
//!
//! [tunnel]
//! interface = "wg0"
//! port = 51820
//! endpoint = "concierge.example.com:51820"
//! serve_port = 2583
//!
//! [peers]
//! user = "me"
//! model = "model"
//! services = ["time", "fetch"]
//! ```
//!
//! `[peers]` names the other peers this one works with, by the names on
//! their cards (see [`cards`](crate::cards)). A role has a table of its
//! own where it needs one: `[dashboard]` for the user's peer, `[model]`
//! for the model peer, `[server]` for a service peer, and `[concierge]`
//! for the concierge's limits, which may be left out. A service peer
//! whose MCP server wants a credential also has `[login]`: a loopback
//! address for its own page, and the names of the environment variables
//! the server reads a credential from. What is typed there is kept in
//! the state folder (see [`login`](crate::login)).

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;
use thiserror::Error;

/// Why a config file could not be used.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// The file could not be read.
    #[error("the config file {path} cannot be read: {source}")]
    Read {
        /// The file.
        path: PathBuf,
        /// What the file system said.
        source: std::io::Error,
    },
    /// The file is not TOML, or holds a key nothing reads, or a value of
    /// the wrong kind.
    #[error("the config file is not one a peer can start from: {0}")]
    Parse(#[from] toml::de::Error),
    /// The file is TOML and still does not say what this role needs.
    #[error("the config file {0}")]
    Says(String),
}

fn says(what: impl Into<String>) -> ConfigError {
    ConfigError::Says(what.into())
}

/// What one peer is started from. See the module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// This peer's name: the name on its card, and what the other peers'
    /// config files call it.
    pub name: String,
    /// The folder this peer keeps its keys, its repos and its pins in.
    pub state: PathBuf,
    /// The folder every peer of the install writes its card to.
    pub cards: PathBuf,
    /// This peer's WireGuard interface.
    pub tunnel: TunnelConfig,
    /// What this peer does.
    pub role: Role,
}

/// A peer's WireGuard interface, and where its repos are served inside
/// it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TunnelConfig {
    /// The interface's name, such as `wg0`.
    pub interface: String,
    /// The UDP port WireGuard listens on.
    pub port: u16,
    /// Where other peers send to, as `host:port`: this machine as they
    /// can reach it. It goes on this peer's card.
    pub endpoint: String,
    /// The TCP port the repos are served on, at this peer's address
    /// inside the tunnel and nowhere else.
    pub serve_port: u16,
}

/// What a peer does, and the other peers it does it with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Role {
    /// The user's peer: the pen, the archive and the dashboard.
    User {
        /// The concierge's name.
        concierge: String,
        /// The model peer's name.
        model: String,
        /// The service peers' names.
        services: Vec<String>,
        /// Where the dashboard listens: a loopback address.
        listen: SocketAddr,
        /// The folder the trail is archived in.
        archive: PathBuf,
    },
    /// The concierge.
    Concierge {
        /// The user's peer's name.
        user: String,
        /// The model peer's name.
        model: String,
        /// The service peers' names.
        services: Vec<String>,
        /// The most times one ask goes to the model, when said.
        rounds: Option<usize>,
        /// How old an ask may be and still be started, when said.
        starting_within: Option<Duration>,
    },
    /// A model peer.
    Model {
        /// The user's peer's name.
        user: String,
        /// The concierge's name.
        concierge: String,
        /// The model it asks.
        model: ModelConfig,
    },
    /// A service peer.
    Service {
        /// The user's peer's name.
        user: String,
        /// The concierge's name.
        concierge: String,
        /// The MCP server it runs.
        server: ServerConfig,
        /// Its own page, when its server needs a credential typed in.
        login: Option<LoginConfig>,
    },
}

impl Role {
    /// The role's name, as the config file and a card say it.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Role::User { .. } => "user",
            Role::Concierge { .. } => "concierge",
            Role::Model { .. } => "model",
            Role::Service { .. } => "service",
        }
    }

    /// The names of the other peers this one works with.
    #[must_use]
    pub fn peers(&self) -> Vec<&str> {
        let (one, other, services): (&String, &String, &[String]) = match self {
            Role::User {
                concierge,
                model,
                services,
                ..
            } => (concierge, model, services),
            Role::Concierge {
                user,
                model,
                services,
                ..
            } => (user, model, services),
            Role::Model {
                user, concierge, ..
            }
            | Role::Service {
                user, concierge, ..
            } => (user, concierge, &[]),
        };
        let mut peers = vec![one.as_str(), other.as_str()];
        peers.extend(services.iter().map(String::as_str));
        peers
    }
}

/// The model a model peer asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelConfig {
    /// A model behind the chat protocol `OpenAI` made common: a local
    /// one in Ollama or llama.cpp, or a hosted one.
    OpenAi {
        /// The base address the protocol's paths hang from.
        endpoint: String,
        /// The model's name there.
        name: String,
        /// A file holding the key a hosted model wants. The key is read
        /// from it at start and is never in the config file.
        key_file: Option<PathBuf>,
        /// Instructions every conversation begins with.
        system: Option<String>,
        /// How long one answer is waited for.
        patience: Duration,
    },
    /// The stand-in that proposes the tool the user names. It is no
    /// model: it is for trying an install before one is downloaded.
    Rote,
}

/// The MCP server a service peer runs, as a child of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    /// The program and its arguments.
    pub command: Vec<String>,
    /// The environment it is given, beside `PATH` and `HOME`.
    pub environment: BTreeMap<String, String>,
    /// How long one answer is waited for, when said.
    pub patience: Option<Duration>,
}

/// A service peer's own page, for the credentials its MCP server needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginConfig {
    /// Where the page listens: a loopback address.
    pub listen: SocketAddr,
    /// The environment variables the server reads a credential from.
    /// Each is typed on the page, kept in the state folder, and never
    /// written in this file.
    pub secrets: Vec<String>,
}

// The file as it is written. Every table is read as it stands, and
// `Config::parse` then holds it to what the role needs.

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    name: String,
    role: String,
    state: PathBuf,
    cards: PathBuf,
    tunnel: TunnelConfig,
    #[serde(default)]
    peers: Peers,
    dashboard: Option<DashboardTable>,
    concierge: Option<ConciergeTable>,
    model: Option<ModelTable>,
    server: Option<ServerTable>,
    login: Option<LoginTable>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginTable {
    listen: SocketAddr,
    secrets: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Peers {
    user: Option<String>,
    concierge: Option<String>,
    model: Option<String>,
    services: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DashboardTable {
    listen: SocketAddr,
    archive: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConciergeTable {
    rounds: Option<usize>,
    starting_within_seconds: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelTable {
    kind: String,
    endpoint: Option<String>,
    name: Option<String>,
    key_file: Option<PathBuf>,
    system: Option<String>,
    patience_seconds: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerTable {
    command: Vec<String>,
    #[serde(default)]
    environment: BTreeMap<String, String>,
    patience_seconds: Option<u64>,
}

impl Config {
    /// Read the config file at `path`.
    ///
    /// # Errors
    ///
    /// When the file cannot be read, and as [`parse`](Self::parse).
    pub fn read(path: &Path) -> Result<Config, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_owned(),
            source,
        })?;
        Config::parse(&text)
    }

    /// Read a config file's text.
    ///
    /// # Errors
    ///
    /// When it is not TOML, names a key nothing reads, leaves out
    /// something its role needs, has a table another role reads, or
    /// names two peers alike.
    pub fn parse(text: &str) -> Result<Config, ConfigError> {
        let file: File = toml::from_str(text)?;
        if !is_peer_name(&file.name) {
            return Err(says(format!(
                "names this peer {:?}: use 1 to 64 lower-case letters, digits and hyphens, \
                 starting with a letter or digit",
                file.name
            )));
        }
        let endpoint = &file.tunnel.endpoint;
        let port = endpoint
            .rsplit_once(':')
            .map(|(host, port)| (host, port.parse::<u16>()));
        // a port of 0 is no port another peer can send to
        if !matches!(port, Some((host, Ok(1..))) if !host.is_empty()) {
            return Err(says(format!(
                "gives [tunnel] endpoint as {endpoint:?}: it is host:port, where other peers \
                 send to"
            )));
        }
        for (key, port) in [
            ("port", file.tunnel.port),
            ("serve_port", file.tunnel.serve_port),
        ] {
            if port == 0 {
                return Err(says(format!(
                    "gives [tunnel] {key} as 0: other peers are told this port, so it is one \
                     the operator chose"
                )));
            }
        }
        let File {
            peers,
            dashboard,
            concierge,
            model,
            server,
            login,
            ..
        } = file;
        let role = file.role.as_str();
        if !["user", "concierge", "model", "service"].contains(&role) {
            return Err(says(format!(
                "gives role as {role:?}: it is user, concierge, model or service"
            )));
        }
        // a table for another role is a mistake worth stopping for: the
        // operator meant something by it, and it would be ignored
        let tables = [
            ("dashboard", "user", dashboard.is_some()),
            ("concierge", "concierge", concierge.is_some()),
            ("model", "model", model.is_some()),
            ("server", "service", server.is_some()),
            ("login", "service", login.is_some()),
        ];
        for (table, reader, there) in tables {
            if there && reader != role {
                return Err(says(format!(
                    "has a [{table}] table, which only a peer with role = {reader:?} reads; \
                     this one has role = {role:?}"
                )));
            }
        }
        let need = |named: Option<String>, what: &str| {
            named.ok_or_else(|| {
                says(format!(
                    "names no {what} under [peers], and a {role} needs one"
                ))
            })
        };
        let unneeded = |named: bool, what: &str| match named {
            true => Err(says(format!(
                "names {what} under [peers], which a {role} has nothing to do with"
            ))),
            false => Ok(()),
        };
        let role = match role {
            "user" => {
                unneeded(peers.user.is_some(), "a user")?;
                let table = dashboard.ok_or_else(|| {
                    says("has no [dashboard] table, and the user's peer needs one")
                })?;
                Role::User {
                    concierge: need(peers.concierge, "concierge")?,
                    model: need(peers.model, "model")?,
                    services: peers.services.unwrap_or_default(),
                    listen: table.listen,
                    archive: table.archive,
                }
            }
            "concierge" => {
                unneeded(peers.concierge.is_some(), "a concierge")?;
                let table = concierge.unwrap_or(ConciergeTable {
                    rounds: None,
                    starting_within_seconds: None,
                });
                if table.rounds == Some(0) {
                    return Err(says(
                        "gives [concierge] rounds as 0: an ask needs at least one",
                    ));
                }
                Role::Concierge {
                    user: need(peers.user, "user")?,
                    model: need(peers.model, "model")?,
                    services: peers.services.unwrap_or_default(),
                    rounds: table.rounds,
                    starting_within: table.starting_within_seconds.map(Duration::from_secs),
                }
            }
            "model" => {
                unneeded(peers.model.is_some(), "a model")?;
                unneeded(peers.services.is_some(), "services")?;
                let table = model
                    .ok_or_else(|| says("has no [model] table, and a model peer needs one"))?;
                Role::Model {
                    user: need(peers.user, "user")?,
                    concierge: need(peers.concierge, "concierge")?,
                    model: model_of(table)?,
                }
            }
            // a service: the role is one of the four, checked above
            _ => {
                unneeded(peers.model.is_some(), "a model")?;
                unneeded(peers.services.is_some(), "services")?;
                let table = server
                    .ok_or_else(|| says("has no [server] table, and a service peer needs one"))?;
                if table
                    .command
                    .first()
                    .is_none_or(|program| program.is_empty())
                {
                    return Err(says(
                        "gives [server] command as nothing: it is the MCP server's program and \
                         its arguments",
                    ));
                }
                Role::Service {
                    user: need(peers.user, "user")?,
                    concierge: need(peers.concierge, "concierge")?,
                    login: login
                        .map(|login| login_of(login, &table.environment))
                        .transpose()?,
                    server: ServerConfig {
                        command: table.command,
                        environment: table.environment,
                        patience: table.patience_seconds.map(Duration::from_secs),
                    },
                }
            }
        };
        // a desk is named for the peer that reads it, so two peers of
        // one name would share a desk
        let mut names = BTreeSet::from([file.name.as_str()]);
        for peer in role.peers() {
            if !is_peer_name(peer) {
                return Err(says(format!(
                    "names a peer {peer:?} under [peers]: a peer's name is 1 to 64 lower-case \
                     letters, digits and hyphens, starting with a letter or digit"
                )));
            }
            if !names.insert(peer) {
                return Err(says(format!(
                    "names {peer:?} twice, itself included: every peer has a name of its own"
                )));
            }
        }
        Ok(Config {
            name: file.name,
            state: file.state,
            cards: file.cards,
            tunnel: file.tunnel,
            role,
        })
    }
}

fn login_of(
    table: LoginTable,
    environment: &BTreeMap<String, String>,
) -> Result<LoginConfig, ConfigError> {
    if table.secrets.is_empty() {
        return Err(says(
            "gives [login] secrets as nothing: it names the environment variables the server \
             reads a credential from",
        ));
    }
    let mut names = BTreeSet::new();
    for name in &table.secrets {
        if !crate::login::is_secret_name(name) || ["PATH", "HOME"].contains(&name.as_str()) {
            return Err(says(format!(
                "names {name:?} under [login] secrets: it is an environment variable's name, \
                 of letters, digits and underscores, and not PATH or HOME"
            )));
        }
        if !names.insert(name) {
            return Err(says(format!("names {name:?} twice under [login] secrets")));
        }
        // one place for a credential: typed on the page, never both
        if environment.contains_key(name) {
            return Err(says(format!(
                "gives {name} under [server.environment] and under [login] secrets: a \
                 credential typed on the page is not also written in this file"
            )));
        }
    }
    Ok(LoginConfig {
        listen: table.listen,
        secrets: table.secrets,
    })
}

fn model_of(table: ModelTable) -> Result<ModelConfig, ConfigError> {
    let openai_only = [
        ("endpoint", table.endpoint.is_some()),
        ("name", table.name.is_some()),
        ("key_file", table.key_file.is_some()),
        ("system", table.system.is_some()),
        ("patience_seconds", table.patience_seconds.is_some()),
    ];
    match table.kind.as_str() {
        "openai" => {
            let need = |said: Option<String>, what: &str| {
                said.ok_or_else(|| {
                    says(format!("gives no [model] {what}, and there is no default"))
                })
            };
            let patience = table.patience_seconds.ok_or_else(|| {
                says(
                    "gives no [model] patience_seconds: how long one answer is waited for, \
                     which for a model on a CPU is minutes",
                )
            })?;
            Ok(ModelConfig::OpenAi {
                endpoint: need(table.endpoint, "endpoint")?,
                name: need(table.name, "name")?,
                key_file: table.key_file,
                system: table.system,
                patience: Duration::from_secs(patience),
            })
        }
        "rote" => match openai_only.iter().find(|(_, there)| *there) {
            Some((key, _)) => Err(says(format!(
                "gives [model] {key} with kind = \"rote\", which asks no model"
            ))),
            None => Ok(ModelConfig::Rote),
        },
        other => Err(says(format!(
            "gives [model] kind as {other:?}: it is \"openai\" or \"rote\""
        ))),
    }
}

/// A peer's name: lower-case letters, digits and hyphens, as a desk's
/// is, because a desk is named for the peer that reads it.
#[must_use]
pub fn is_peer_name(name: &str) -> bool {
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    (1..=64).contains(&name.len())
        && name.starts_with(plain)
        && name.chars().all(|c| plain(c) || c == '-')
}
