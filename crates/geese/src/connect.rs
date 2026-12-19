//! How a service is connected: two peers hand each other a hello.
//!
//! A service peer stands in for the service running a peer of its own
//! somewhere on the internet. Such a peer shares no disk with the
//! user's, so nothing about it can be read from a folder: the two are
//! introduced the way a person signs up to a service, on the service's
//! own page.
//!
//! A [`Hello`] is what one side tells the other, and every part of it
//! is public:
//!
//! - its DID and the public key of its WireGuard interface,
//! - where to send to (`host:port`), if it can be sent to at all, and
//!   the port its repos are served on inside the tunnel,
//! - the DID of the one repo it keeps for the other side.
//!
//! That repo is private to the pair. No record anywhere says which
//! services a user has connected: each service knows of itself and of
//! nothing else.
//!
//! The user's browser carries the two hellos, as it carries an OAuth
//! redirect. The dashboard sends it to the service peer's page with the
//! user's hello, a value made for this one connection (the **state**),
//! and where to come back to. The page shows who is asking and waits
//! for a button. Then it sends the browser back with the service's own
//! hello and the same state, and the user's peer takes a hello only
//! with a state it gave out, once.
//!
//! What each side was handed is kept in its state folder
//! ([`Connections`]). It is held as a pin is: a peer already connected
//! under a name is not replaced by another DID or another tunnel key
//! until it is forgotten on purpose.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read as _, Write as _};
use std::net::SocketAddr;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fastatp::authz::overlay_address;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::watch;

use crate::config::is_peer_name;
use crate::identity;

/// The name a model peer or a service peer keeps the user's peer
/// under. It is connected to one, and is told no name for it.
pub const USER: &str = "user";

/// The path, on the user's peer, a browser comes back to with the
/// other peer's hello.
pub const BACK: &str = "/connected";

/// The origin of `link`, if it is where a browser may be sent back to:
/// plain HTTP on a loopback address with a port, and the path
/// [`BACK`]. A peer's page sends a browser nowhere else, so it cannot
/// be made to send one to a page of somebody's choosing.
#[must_use]
pub fn back_origin(link: &str) -> Option<&str> {
    let origin = link.strip_suffix(BACK)?;
    let at = origin.strip_prefix("http://")?;
    let port = |port: &str| port.parse::<u16>().is_ok_and(|port| port != 0);
    let numbered = at.parse::<SocketAddr>();
    let loopback = numbered.is_ok_and(|at| at.ip().is_loopback() && at.port() != 0)
        || at.strip_prefix("localhost:").is_some_and(port);
    loopback.then_some(origin)
}

/// Whether `state` is one [`States`] could have issued: letters and
/// digits, and no longer than a state is.
#[must_use]
pub fn is_state(state: &str) -> bool {
    (1..=128).contains(&state.len()) && state.chars().all(|c| c.is_ascii_alphanumeric())
}

/// The folder, in a peer's state folder, that holds what it was handed.
const CONNECTED: &str = "connected";

/// The most a kept hello may be on disk. A real one is under a
/// kilobyte.
const HELLO_MAX: u64 = 16 * 1024;

/// How long a state is good for: long enough to read a page and press
/// a button, and to log in to a service on the way.
const STATE_LIFE: Duration = Duration::from_secs(15 * 60);

/// The most connections that may be waiting to come back at once. Past
/// it the oldest is dropped.
const STATES_MAX: usize = 64;

/// Why a hello could not be believed, kept or read.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ConnectError {
    /// The hello is not a whole one.
    #[error("that is not a peer's hello: {0}")]
    NotAHello(String),
    /// The name is not a peer's name.
    #[error("{0:?} is not a peer's name")]
    Name(String),
    /// Another peer is connected under that name already.
    #[error(
        "{name:?} is connected already, to another peer: {what}. If that peer was rebuilt on \
         purpose, forget the old one first: delete {}", kept.display()
    )]
    Changed {
        /// The name connected under.
        name: String,
        /// What differs.
        what: String,
        /// The file the peer connected already is kept in.
        kept: PathBuf,
    },
    /// What is kept could not be read or written.
    #[error("{path} cannot be used: {source}")]
    Disk {
        /// The file or folder.
        path: PathBuf,
        /// What the file system said.
        source: std::io::Error,
    },
    /// No state could be made: the machine gave no random bytes.
    #[error("no random bytes could be read from {path}: {source}")]
    Random {
        /// Where they are read from.
        path: &'static str,
        /// What the file system said.
        source: std::io::Error,
    },
}

/// What one peer hands another to be followed. See the module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Hello {
    /// The peer's DID.
    pub did: String,
    /// The public key of its WireGuard interface.
    pub wg_public_key: String,
    /// Where other peers send to, as `host:port`. A peer nobody can
    /// send to first, such as one behind a home router, gives none: it
    /// sends first, and the tunnel answers where that came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// The port its repos are served on, inside the tunnel.
    pub serve_port: u16,
    /// The DID of the repo it keeps for the peer this hello is handed
    /// to.
    pub repo: String,
}

impl Hello {
    /// The hello, if it is a whole one.
    ///
    /// # Errors
    ///
    /// What is wrong with it.
    pub fn checked(self) -> Result<Hello, ConnectError> {
        let wrong = |why: String| Err(ConnectError::NotAHello(why));
        let short = |text: &str| text.chars().take(128).collect::<String>();
        if !identity::is_key(&self.did) {
            return wrong(format!("{:?} is not a did:key", short(&self.did)));
        }
        if !identity::is_key(&self.repo) {
            return wrong(format!("its repo {:?} is not a did:key", short(&self.repo)));
        }
        if overlay_address(&self.wg_public_key).is_err() {
            let key = short(&self.wg_public_key);
            return wrong(format!("{key:?} is not a WireGuard public key"));
        }
        if let Some(endpoint) = self.endpoint.as_deref().filter(|at| !is_endpoint(at)) {
            return wrong(format!("{:?} is not host:port", short(endpoint)));
        }
        if self.serve_port == 0 {
            return wrong("it serves on port 0, which is no port".to_owned());
        }
        Ok(self)
    }

    /// The hello as the fields of a form or a query, in the order they
    /// are written. No endpoint is written as an empty one.
    #[must_use]
    pub fn fields(&self) -> [(&'static str, String); 5] {
        [
            ("did", self.did.clone()),
            ("wgPublicKey", self.wg_public_key.clone()),
            ("endpoint", self.endpoint.clone().unwrap_or_default()),
            ("servePort", self.serve_port.to_string()),
            ("repo", self.repo.clone()),
        ]
    }

    /// Read a hello out of the fields of a form or a query.
    ///
    /// # Errors
    ///
    /// When a field is missing or the hello is not a whole one.
    pub fn from_fields(fields: &BTreeMap<String, String>) -> Result<Hello, ConnectError> {
        let field = |name: &str| {
            let held = fields.get(name).filter(|value| !value.is_empty());
            held.cloned()
                .ok_or_else(|| ConnectError::NotAHello(format!("it has no {name}")))
        };
        let serve_port = field("servePort")?.parse::<u16>();
        let hello = Hello {
            did: field("did")?,
            wg_public_key: field("wgPublicKey")?,
            endpoint: fields.get("endpoint").filter(|at| !at.is_empty()).cloned(),
            serve_port: serve_port
                .map_err(|_| ConnectError::NotAHello("its servePort is no port".to_owned()))?,
            repo: field("repo")?,
        };
        hello.checked()
    }
}

/// Whether `endpoint` is where a peer can be sent to: `host:port`,
/// where the host is a name (letters, digits, hyphens and dots), an
/// IPv4 address, or an IPv6 address in brackets, and the port is not 0.
///
/// A hello comes from another peer and is kept, and the tunnel is told
/// its endpoint each time this peer starts. So what is kept is only
/// what a tunnel can be told.
#[must_use]
pub fn is_endpoint(endpoint: &str) -> bool {
    let Some((host, port)) = endpoint.rsplit_once(':') else {
        return false;
    };
    let bracketed = host.strip_prefix('[').and_then(|v6| v6.strip_suffix(']'));
    let named = match bracketed {
        Some(v6) => v6.parse::<std::net::Ipv6Addr>().is_ok(),
        None => {
            let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '.';
            let whole =
                |label: &str| !label.is_empty() && !label.starts_with('-') && !label.ends_with('-');
            (1..=253).contains(&host.len()) && host.chars().all(plain) && host.split('.').all(whole)
        }
    };
    named && port.parse::<u16>().is_ok_and(|port| port != 0)
}

/// `text` as it may stand in a query: every byte that is not a letter,
/// a digit or one of `-._~` written as `%XX`.
#[must_use]
pub fn in_query(text: &str) -> String {
    let mut safe = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            safe.push(char::from(byte));
        } else {
            safe.push_str(&format!("%{byte:02X}"));
        }
    }
    safe
}

/// `fields` as a query, with no leading `?`.
#[must_use]
pub fn query<'a>(fields: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let pairs = fields.into_iter();
    let pairs = pairs.map(|(name, value)| format!("{}={}", in_query(name), in_query(value)));
    pairs.collect::<Vec<_>>().join("&")
}

/// The hellos a peer was handed, each under the name it calls that
/// peer by, kept in its state folder.
#[derive(Debug, Clone)]
pub struct Connections {
    folder: PathBuf,
    changed: watch::Sender<u64>,
    // held while one is kept or forgotten
    writing: Arc<Mutex<()>>,
}

impl Connections {
    /// The connections kept under the state folder `state`.
    #[must_use]
    pub fn open(state: &Path) -> Connections {
        Connections {
            folder: state.join(CONNECTED),
            changed: watch::Sender::new(0),
            writing: Arc::new(Mutex::new(())),
        }
    }

    fn file(&self, name: &str) -> Result<PathBuf, ConnectError> {
        // the name becomes a file's name
        if !is_peer_name(name) {
            return Err(ConnectError::Name(name.chars().take(128).collect()));
        }
        Ok(self.folder.join(format!("{name}.json")))
    }

    fn writing(&self) -> std::sync::MutexGuard<'_, ()> {
        let lock = self.writing.lock();
        lock.unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The hello kept under `name`, if one is.
    ///
    /// # Errors
    ///
    /// When the name is not a peer's name, or what is kept cannot be
    /// read or is no hello.
    pub fn get(&self, name: &str) -> Result<Option<Hello>, ConnectError> {
        let path = self.file(name)?;
        let disk = |source| ConnectError::Disk {
            path: path.clone(),
            source,
        };
        let file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(none) if none.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(disk(source)),
        };
        let mut text = String::new();
        let read = file.take(HELLO_MAX + 1).read_to_string(&mut text);
        read.map_err(disk)?;
        if text.len() as u64 > HELLO_MAX {
            let why = format!("{} holds more than a hello does", path.display());
            return Err(ConnectError::NotAHello(why));
        }
        let hello: Hello = serde_json::from_str(&text).map_err(|error| {
            ConnectError::NotAHello(format!("{} is not one: {error}", path.display()))
        })?;
        hello.checked().map(Some)
    }

    /// Keep `hello` under `name`. Answers whether anything changed.
    ///
    /// A peer connected under that name already is held to: the same
    /// DID and tunnel key again may say a new address or a new repo,
    /// and another DID or key is refused. Only the user's peer, kept
    /// as [`USER`], may give no endpoint: it sends first, and a peer it
    /// could not send to would never be met.
    ///
    /// # Errors
    ///
    /// When the name is not a peer's name, the hello is not a whole
    /// one, another peer is connected under the name, or the file
    /// cannot be written.
    pub fn keep(&self, name: &str, hello: &Hello) -> Result<bool, ConnectError> {
        let hello = hello.clone().checked()?;
        if name != USER && hello.endpoint.is_none() {
            let why = "it gives no address to be sent to, and only the user's peer may";
            return Err(ConnectError::NotAHello(why.to_owned()));
        }
        let path = self.file(name)?;
        let _writing = self.writing();
        if let Some(held) = self.get(name)? {
            let differs = |what: &str, was: &str, is: &str| {
                (was != is).then(|| format!("its {what} was {was} and would be {is}"))
            };
            let what = differs("DID", &held.did, &hello.did)
                .or_else(|| differs("WireGuard key", &held.wg_public_key, &hello.wg_public_key));
            if let Some(what) = what {
                let (name, kept) = (name.to_owned(), path);
                return Err(ConnectError::Changed { name, what, kept });
            }
            if held == hello {
                return Ok(false);
            }
        }
        let disk = |path: &Path| {
            let path = path.to_owned();
            move |source| ConnectError::Disk { path, source }
        };
        identity::create_private(&self.folder).map_err(disk(&self.folder))?;
        let beside = Beside(path.with_extension("json.new"));
        match std::fs::remove_file(&beside.0) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(disk(&beside.0)(error));
            }
            _ => {}
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&beside.0)
            .map_err(disk(&beside.0))?;
        let text = serde_json::to_string_pretty(&hello).unwrap_or_default();
        file.write_all(text.as_bytes()).map_err(disk(&beside.0))?;
        file.sync_all().map_err(disk(&beside.0))?;
        std::fs::rename(&beside.0, &path).map_err(disk(&path))?;
        self.changed.send_modify(|count| *count += 1);
        Ok(true)
    }

    /// Forget the peer kept under `name`. Answers whether one was.
    ///
    /// # Errors
    ///
    /// When the name is not a peer's name, or the file cannot be
    /// removed.
    pub fn forget(&self, name: &str) -> Result<bool, ConnectError> {
        let path = self.file(name)?;
        let _writing = self.writing();
        match std::fs::remove_file(&path) {
            Ok(()) => {
                self.changed.send_modify(|count| *count += 1);
                Ok(true)
            }
            Err(none) if none.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(source) => Err(ConnectError::Disk { path, source }),
        }
    }

    /// Told each time a peer is connected or forgotten.
    #[must_use]
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }
}

/// A file being written beside its place, removed when dropped.
struct Beside(PathBuf);

impl Drop for Beside {
    fn drop(&mut self) {
        // gone already once it is moved into place
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Where random bytes are read from.
const RANDOM: &str = "/dev/urandom";

/// The connections a user's peer has sent a browser off to make, each
/// known by its state until the browser comes back or the state is too
/// old.
#[derive(Debug, Clone, Default)]
pub struct States {
    waiting: Arc<Mutex<HashMap<String, (String, Instant)>>>,
}

impl States {
    /// A new state for connecting the peer called `name`: 32 random
    /// characters nobody can guess.
    ///
    /// # Errors
    ///
    /// When the machine gives no random bytes.
    pub fn issue(&self, name: &str) -> Result<String, ConnectError> {
        let random = |source| ConnectError::Random {
            path: RANDOM,
            source,
        };
        let mut bytes = [0u8; 16];
        let mut file = std::fs::File::open(RANDOM).map_err(random)?;
        file.read_exact(&mut bytes).map_err(random)?;
        let state: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        let now = Instant::now();
        let mut waiting = self.waiting.lock().unwrap_or_else(|p| p.into_inner());
        waiting.retain(|_, (_, made)| now.duration_since(*made) < STATE_LIFE);
        if waiting.len() >= STATES_MAX {
            let oldest = waiting.iter().min_by_key(|(_, (_, made))| *made);
            if let Some(oldest) = oldest.map(|(state, _)| state.clone()) {
                waiting.remove(&oldest);
            }
        }
        waiting.insert(state.clone(), (name.to_owned(), now));
        Ok(state)
    }

    /// The name `state` was issued for, if it was issued here, is not
    /// too old and has not been taken before. It cannot be taken again.
    #[must_use]
    pub fn take(&self, state: &str) -> Option<String> {
        let mut waiting = self.waiting.lock().unwrap_or_else(|p| p.into_inner());
        let (name, made) = waiting.remove(state)?;
        (made.elapsed() < STATE_LIFE).then_some(name)
    }
}
