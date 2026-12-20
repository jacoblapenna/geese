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
//! missing. One thing may be left out, and only by the user's peer: the
//! address other peers send to, when nothing can send to it first.
//!
//! ```toml
//! name = "me"
//! role = "user"
//! state = "/state"
//!
//! [tunnel]
//! interface = "wg0"
//! port = 51820
//! endpoint = "me.example.com:51820"
//! serve_port = 2583
//!
//! [peers]
//! model = "model"
//! services = ["time", "fetch"]
//!
//! [pages]
//! model = "http://127.0.0.1:8101/"
//! time = "http://127.0.0.1:8102/"
//! fetch = "http://127.0.0.1:8103/"
//!
//! [dashboard]
//! listen = "127.0.0.1:8080"
//! archive = "/archive"
//! ```
//!
//! Only the user's peer names other peers. `[peers]` gives the model
//! and each service a name of the user's own choosing, and `[pages]`
//! says where each one's own page is: the page the user is sent to, to
//! connect it (see [`connect`](crate::connect)). Both are left out by
//! a peer nothing is added to yet: with no model it signs rules and
//! reads its services, and nothing can be asked. A model peer and a
//! service peer name nobody: each learns of the user's peer when it is
//! connected on its page, and of no other peer ever. So each has
//! `[page]`, the loopback address that page listens on.
//!
//! A role has a table of its own where it needs one: `[dashboard]` for
//! the user's peer, `[model]` for the model peer, `[server]` for a
//! service peer. The user's peer is also the concierge, the loop that
//! works on what the user asks, and may have `[concierge]` for that
//! loop's limits. A service peer whose MCP server wants a credential
//! also has `[login]`: the names of the environment variables the
//! server reads a credential from. Each is typed on the peer's page and
//! kept in the state folder (see [`page`](crate::page)).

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
    /// This peer's name, as its own pages and its operator say it. No
    /// other peer is told it.
    pub name: String,
    /// The folder this peer keeps its keys, its repos and what it was
    /// handed by the peers it is connected to.
    pub state: PathBuf,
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
    /// The UDP port WireGuard listens on. A peer that gives no
    /// endpoint may give 0, for any free port: nobody is told it.
    pub port: u16,
    /// Where other peers send to, as `host:port`: this machine as they
    /// can reach it. It is in the hello this peer hands over. The user's
    /// peer may give none, when nothing can send to it first: it then
    /// sends first to every peer it is connected to.
    pub endpoint: Option<String>,
    /// The TCP port the repos are served on, at this peer's address
    /// inside the tunnel and nowhere else.
    pub serve_port: u16,
}

/// What a peer does, and the other peers it does it with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Role {
    /// The user's peer: the pen, the archive, the dashboard, and the
    /// loop that works on what the user asks.
    User {
        /// The model peer's name, once one is added: until then the
        /// peer signs rules and reads services, and nothing can be asked.
        model: Option<String>,
        /// The service peers' names.
        services: Vec<String>,
        /// Where the own page of the model and of each service is, by
        /// name.
        pages: BTreeMap<String, String>,
        /// Where the dashboard listens: a loopback address.
        listen: SocketAddr,
        /// The folder the trail is archived in.
        archive: PathBuf,
        /// The most times one ask goes to the model, when said.
        rounds: Option<usize>,
        /// How old an ask may be and still be started, when said.
        starting_within: Option<Duration>,
    },
    /// A model peer.
    Model {
        /// The model it asks.
        model: ModelConfig,
        /// Where its own page listens: a loopback address.
        page: SocketAddr,
    },
    /// A service peer.
    Service {
        /// The MCP server it runs.
        server: ServerConfig,
        /// Where its own page listens: a loopback address.
        page: SocketAddr,
        /// What its server needs typed on that page, when it needs a
        /// credential.
        login: Option<LoginConfig>,
    },
}

impl Role {
    /// The role's name, as the config file says it.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Role::User { .. } => "user",
            Role::Model { .. } => "model",
            Role::Service { .. } => "service",
        }
    }

    /// The names this peer gives the peers it connects: the model
    /// first, then each service. A model peer and a service peer name
    /// nobody.
    #[must_use]
    pub fn peers(&self) -> Vec<&str> {
        match self {
            Role::User {
                model, services, ..
            } => {
                let services = services.iter().map(String::as_str);
                model.iter().map(String::as_str).chain(services).collect()
            }
            Role::Model { .. } | Role::Service { .. } => Vec::new(),
        }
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

/// The credentials a service peer's MCP server needs, typed on that
/// peer's own page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginConfig {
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
    tunnel: TunnelConfig,
    peers: Option<Peers>,
    pages: Option<BTreeMap<String, String>>,
    page: Option<PageTable>,
    dashboard: Option<DashboardTable>,
    concierge: Option<ConciergeTable>,
    model: Option<ModelTable>,
    server: Option<ServerTable>,
    login: Option<LoginTable>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LoginTable {
    secrets: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PageTable {
    listen: SocketAddr,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Peers {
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
        match &file.tunnel.endpoint {
            Some(endpoint) => {
                // held to what a hello is, so that one this peer hands over is
                // never refused for its address
                if !crate::connect::is_endpoint(endpoint) {
                    return Err(says(format!(
                        "gives [tunnel] endpoint as {endpoint:?}: it is host:port, where other \
                         peers send to"
                    )));
                }
            }
            // two peers that both wait to be sent to never meet
            None if file.role != "user" => {
                return Err(says(
                    "gives no [tunnel] endpoint: only the user's peer may leave it out, and \
                     then sends first to every other peer",
                ));
            }
            None => {}
        }
        // a peer with no endpoint tells nobody the port it listens on:
        // it sends first, so any free one does
        for (key, port, told) in [
            ("port", file.tunnel.port, file.tunnel.endpoint.is_some()),
            ("serve_port", file.tunnel.serve_port, true),
        ] {
            if port == 0 && told {
                return Err(says(format!(
                    "gives [tunnel] {key} as 0: other peers are told this port, so it is one \
                     the operator chose"
                )));
            }
        }
        let File {
            peers,
            pages,
            page,
            dashboard,
            concierge,
            model,
            server,
            login,
            ..
        } = file;
        let role = file.role.as_str();
        if !["user", "model", "service"].contains(&role) {
            return Err(says(format!(
                "gives role as {role:?}: it is user, model or service. There is no concierge \
                 peer: the user's peer is the concierge"
            )));
        }
        // a table for another role is a mistake worth stopping for: the
        // operator meant something by it, and it would be ignored
        let tables = [
            ("peers", "user", peers.is_some()),
            ("pages", "user", pages.is_some()),
            ("dashboard", "user", dashboard.is_some()),
            ("concierge", "user", concierge.is_some()),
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
        // a model peer and a service peer are connected on a page of
        // their own, so each says where it listens
        let own_page = |page: Option<PageTable>| match (page, role) {
            (Some(_), "user") => Err(says(
                "has a [page] table, which a model peer or a service peer reads; the user's \
                 peer is opened at [dashboard] listen",
            )),
            (Some(page), _) => Ok(Some(page.listen)),
            (None, "user") => Ok(None),
            (None, _) => Err(says(format!(
                "has no [page] table, and a {role} peer needs one: listen is the loopback \
                 address of the page it is connected on"
            ))),
        };
        let page = own_page(page)?;
        let role = match (role, page) {
            ("user", _) => {
                let table = dashboard.ok_or_else(|| {
                    says("has no [dashboard] table, and the user's peer needs one")
                })?;
                let limits = concierge.unwrap_or(ConciergeTable {
                    rounds: None,
                    starting_within_seconds: None,
                });
                if limits.rounds == Some(0) {
                    return Err(says(
                        "gives [concierge] rounds as 0: an ask needs at least one",
                    ));
                }
                // a peer nothing is added to yet names nobody
                let (model, services) = peers.map_or((None, None), |p| (p.model, p.services));
                Role::User {
                    model,
                    services: services.unwrap_or_default(),
                    pages: pages.unwrap_or_default(),
                    listen: table.listen,
                    archive: table.archive,
                    rounds: limits.rounds,
                    starting_within: limits.starting_within_seconds.map(Duration::from_secs),
                }
            }
            ("model", Some(page)) => {
                let table = model
                    .ok_or_else(|| says("has no [model] table, and a model peer needs one"))?;
                Role::Model {
                    model: model_of(table)?,
                    page,
                }
            }
            // a service: the role is one of the three, checked above,
            // and it has a page
            (_, page) => {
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
                let Some(page) = page else {
                    return Err(says("has no [page] table, and a service peer needs one"));
                };
                Role::Service {
                    page,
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
            // the name every other peer keeps the user's peer under, and
            // the one name kept with no address to be sent to
            if peer == crate::connect::USER {
                return Err(says(format!(
                    "names a peer {peer:?} under [peers]: that is what every other peer calls \
                     this one, so choose another"
                )));
            }
            if !names.insert(peer) {
                return Err(says(format!(
                    "names {peer:?} twice, itself included: every peer has a name of its own"
                )));
            }
        }
        // every peer named has a page to be connected on, and no page
        // is given for a peer nobody named
        if let Role::User { pages, .. } = &role {
            let mut places = BTreeSet::new();
            for peer in role.peers() {
                let Some(page) = pages.get(peer) else {
                    return Err(says(format!(
                        "gives no page for {peer:?} under [pages]: it is where that peer's own \
                         page is, which is where it is connected"
                    )));
                };
                if !crate::page::is_page(page) {
                    return Err(says(format!(
                        "gives the page of {peer:?} as {page:?}: it is http://, a loopback \
                         address, a port and a closing /, as that peer's [page] listen says it"
                    )));
                }
                // one page is one peer's: two names for it would send
                // the browser to the same peer for both
                if !places.insert(page.as_str()) {
                    return Err(says(format!(
                        "gives {page:?} under [pages] more than once: every peer has a page of \
                         its own"
                    )));
                }
            }
            let named = role.peers();
            if let Some(stray) = pages.keys().find(|name| !named.contains(&name.as_str())) {
                return Err(says(format!(
                    "gives a page for {stray:?} under [pages], which [peers] does not name"
                )));
            }
        }
        Ok(Config {
            name: file.name,
            state: file.state,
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
        if !crate::page::is_secret_name(name) || ["PATH", "HOME"].contains(&name.as_str()) {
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
