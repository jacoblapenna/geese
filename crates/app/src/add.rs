//! Adding a service: from a server found in a registry to a service
//! peer running in a container of its own, named in this peer's config.
//!
//! This is a workaround, and it is Docker's and MCP's. A service that
//! was a peer would be somewhere of its own already, and adding it
//! would be connecting to it. An MCP server is a program somebody has
//! to run, so the app runs it: in one container, on a network of its
//! own, with nothing of the user's in it but what is typed on its page.
//!
//! What the app is told beside the peer's config is in `app.toml`, in
//! the same folder:
//!
//! ```toml
//! registry = "https://registry.example.com"   # where servers are looked up
//! docker = "docker"                            # optional: what starts a container
//!
//! [images]                                     # see the Dockerfile
//! node = "geese-standin:node"
//! python = "geese-standin:python"
//! ```
//!
//! A model is added the same way, for the same reason: it is behind an
//! API and has no peer of its own, so the app runs a model peer for it,
//! from `[images] model`. One model is used for now.
//!
//! Each peer added is one file, `services/<name>.toml`: the config
//! of its peer, which its container reads. The user's own
//! config file is never written. When the app starts its peer it reads
//! that file and names every added service beside the ones it names.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use geese::config::{Config, is_peer_name};
use geese::registry::{Found, Runtime};
use serde::{Deserialize, Serialize};
use toml::{Table, Value};

/// What `app.toml` says.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// The MCP registry servers are looked up in.
    pub registry: String,
    /// The program that starts containers.
    #[serde(default = "docker")]
    pub docker: String,
    /// The image a service peer is run from, by what its server needs.
    pub images: Images,
}

/// The images, as the Dockerfile builds them.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Images {
    /// For a server that is a package from npm.
    pub node: String,
    /// For a server that is a package from PyPI.
    pub python: String,
    /// For a model peer, which runs no server.
    pub model: Option<String>,
}

/// A model behind an endpoint, as the user described it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thinks {
    /// Where its chat completions API is, as its container reaches it.
    pub endpoint: String,
    /// The model's name there.
    pub model: String,
    /// How long one answer is waited for, in seconds.
    pub patience: u64,
}

/// What a peer is added for.
#[derive(Debug, Clone, Copy)]
pub enum What<'a> {
    /// A server found in the registry.
    Service(&'a Found),
    /// A model behind an endpoint.
    Model(&'a Thinks),
}

fn docker() -> String {
    "docker".to_owned()
}

impl Settings {
    /// Read `app.toml` beside the peer's config file `config`.
    ///
    /// # Errors
    ///
    /// When it is not there or does not say what is needed.
    pub fn read(config: &Path) -> Result<Settings, String> {
        let path = config.with_file_name("app.toml");
        let wrong = |why: &dyn std::fmt::Display| {
            format!(
                "{} {why}. It says where servers are looked up and what a service peer is \
                 run from: registry = \"...\" and [images] node = \"...\", python = \"...\"",
                path.display()
            )
        };
        let text =
            std::fs::read_to_string(&path).map_err(|e| wrong(&format!("cannot be read ({e})")))?;
        toml::from_str(&text).map_err(|e| wrong(&format!("is not right ({})", e.message())))
    }

    /// The image for a server that needs `runtime`.
    pub fn image(&self, runtime: Runtime) -> &str {
        match runtime {
            Runtime::Node => &self.images.node,
            Runtime::Python => &self.images.python,
        }
    }
}

/// The folder the added services are kept in, beside `config`.
fn services(config: &Path) -> PathBuf {
    config.with_file_name("services")
}

/// The text of the peer's config file `config`, with every added
/// service named in it and its page said.
///
/// # Errors
///
/// When the file or an added service's file cannot be read.
pub fn merged(config: &Path) -> Result<String, String> {
    let read = |path: &Path| {
        let text = std::fs::read_to_string(path);
        let text = text.map_err(|error| format!("{} cannot be read: {error}", path.display()))?;
        text.parse::<Table>()
            .map_err(|error| format!("{} is not TOML: {}", path.display(), error.message()))
    };
    let mut whole = read(config)?;
    let (mut added, mut models) = (Vec::new(), Vec::new());
    let folder = services(config);
    let unread = |error: std::io::Error| format!("{} cannot be read: {error}", folder.display());
    let entries = match std::fs::read_dir(&folder) {
        Ok(entries) => entries.collect::<Result<Vec<_>, _>>().map_err(unread)?,
        // a folder that is not there holds no services; one that cannot
        // be read is never taken for an empty one
        Err(none) if none.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(unread(error)),
    };
    for entry in entries {
        let path = entry.path();
        let name = path.file_stem().and_then(|name| name.to_str());
        if let (Some(name), Some("toml")) = (name, path.extension().and_then(|e| e.to_str())) {
            let peer = read(&path)?;
            if peer.get("role").and_then(Value::as_str) == Some("model") {
                models.push(name.to_owned());
            }
            let listen = peer
                .get("page")
                .and_then(|page| page.get("listen"))
                .cloned();
            let listen = listen.and_then(|listen| listen.as_str().map(str::to_owned));
            let listen =
                listen.ok_or_else(|| format!("{} has no [page] listen", path.display()))?;
            added.push((name.to_owned(), format!("http://{listen}/")));
        }
    }
    // with nothing added the file is the user's own, read as written
    if added.is_empty() {
        return std::fs::read_to_string(config).map_err(|error| error.to_string());
    }
    // in one order every time: a folder is read in whatever order it is kept
    added.sort();
    let table = |whole: &mut Table, key: &str| {
        let held = whole
            .entry(key)
            .or_insert_with(|| Value::Table(Table::new()));
        held.as_table_mut().map(std::mem::take).unwrap_or_default()
    };
    let (mut peers, mut pages) = (table(&mut whole, "peers"), table(&mut whole, "pages"));
    let mut named = match peers.remove("services") {
        Some(Value::Array(named)) => named,
        _ => Vec::new(),
    };
    // the one the user's own file names counts, and is not an added one
    let own = peers.get("model").and_then(Value::as_str);
    if models.len() + usize::from(own.is_some()) > 1 {
        let mut all: Vec<&str> = models.iter().map(String::as_str).chain(own).collect();
        all.sort_unstable();
        return Err(format!(
            "more than one model is added ({}): one is used for now",
            all.join(", ")
        ));
    }
    for (name, page) in added {
        if models.contains(&name) {
            peers.insert("model".to_owned(), Value::String(name.clone()));
        } else {
            named.push(Value::String(name.clone()));
        }
        pages.insert(name, Value::String(page));
    }
    peers.insert("services".to_owned(), Value::Array(named));
    whole.insert("peers".to_owned(), Value::Table(peers));
    whole.insert("pages".to_owned(), Value::Table(pages));
    toml::to_string(&whole).map_err(|error| error.to_string())
}

/// A service peer's config file, as the app writes it.
#[derive(Serialize)]
struct Written<'a> {
    name: &'a str,
    role: &'static str,
    state: &'static str,
    tunnel: Tunnel,
    page: Page,
    #[serde(skip_serializing_if = "Option::is_none")]
    server: Option<Server<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    login: Option<Login<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<Model<'a>>,
}

#[derive(Serialize)]
struct Model<'a> {
    kind: &'static str,
    endpoint: &'a str,
    name: &'a str,
    patience_seconds: u64,
}

#[derive(Serialize)]
struct Tunnel {
    interface: &'static str,
    port: u16,
    endpoint: String,
    serve_port: u16,
}

#[derive(Serialize)]
struct Page {
    listen: String,
}

#[derive(Serialize)]
struct Server<'a> {
    command: &'a [String],
    environment: &'a BTreeMap<String, String>,
}

#[derive(Serialize)]
struct Login<'a> {
    secrets: &'a [String],
}

/// How a program is run: its name and arguments in, what went wrong
/// out. Never through a shell.
pub type Run = Arc<dyn Fn(&[String]) -> Result<(), String> + Send + Sync>;

/// Run a program and wait for it.
///
/// # Errors
///
/// When it cannot be started or says it failed, with what it said.
pub fn program(argv: &[String]) -> Result<(), String> {
    let (name, arguments) = argv.split_first().ok_or("no program was named")?;
    let ran = std::process::Command::new(name).args(arguments).output();
    let ran = ran.map_err(|error| format!("{name} could not be run: {error}"))?;
    if ran.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&ran.stderr);
    Err(format!("{} failed: {}", argv.join(" "), said.trim()))
}

/// Something in Docker that a service is given: how to see whether it
/// is there, and how to take it away.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    /// What it is, in a word.
    pub what: &'static str,
    /// The program that succeeds when it is there.
    pub probe: Vec<String>,
    /// The program that takes it away.
    pub remove: Vec<String>,
}

/// A service about to be added: its file, and what starts and removes
/// its container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    /// The service peer's config file.
    pub file: PathBuf,
    /// What is written in it.
    pub text: String,
    /// The name its container, its network and its state go by.
    pub held: String,
    /// The programs run to start it, in order.
    pub start: Vec<Vec<String>>,
    /// What is made in Docker for it, in the order it is taken away.
    pub made: Vec<Held>,
}

/// Plan the peer for `what`, called `called` by the user, with
/// its page on loopback port `page` and its tunnel sent to at loopback
/// port `tunnel`.
///
/// # Errors
///
/// When `called` is not a peer's name, no image is said for it, or what
/// was said of it does not make a peer's config.
pub fn planned(
    config: &Path,
    settings: &Settings,
    what: What<'_>,
    called: &str,
    (page, tunnel): (u16, u16),
) -> Result<Planned, String> {
    if !is_peer_name(called) {
        return Err(format!(
            "{called:?} is not a name for a peer: use lower-case letters, digits and hyphens"
        ));
    }
    let listen = format!("127.0.0.1:{page}");
    let (role, image) = match what {
        What::Service(found) => ("service", settings.image(found.runtime)),
        What::Model(_) => {
            let none = "app.toml says no image for a model peer: [images] model = \"...\"";
            ("model", settings.images.model.as_deref().ok_or(none)?)
        }
    };
    let found = match what {
        What::Service(found) => Some(found),
        What::Model(_) => None,
    };
    let written = Written {
        name: called,
        role,
        state: "/state",
        tunnel: Tunnel {
            interface: "wg0",
            port: 51820,
            endpoint: format!("127.0.0.1:{tunnel}"),
            serve_port: 2583,
        },
        page: Page {
            listen: listen.clone(),
        },
        server: found.map(|found| Server {
            command: &found.command,
            environment: &found.environment,
        }),
        login: found
            .filter(|found| !found.typed.is_empty())
            .map(|found| Login {
                secrets: &found.typed,
            }),
        model: match what {
            What::Model(thinks) => Some(Model {
                kind: "openai",
                endpoint: &thinks.endpoint,
                name: &thinks.model,
                patience_seconds: thinks.patience,
            }),
            What::Service(_) => None,
        },
    };
    let text = toml::to_string(&written).map_err(|error| error.to_string())?;
    let file = services(config).join(format!("{called}.toml"));
    // the container, its network and its state are all named for it
    let held = format!("geese-{called}");
    let docker = |arguments: &[&str]| {
        let argv = std::iter::once(settings.docker.as_str()).chain(arguments.iter().copied());
        argv.map(str::to_owned).collect::<Vec<String>>()
    };
    let mut start = vec![
        // a network of its own: no other container is on it
        docker(&["network", "create", &held]),
        docker(&[
            "run",
            "--detach",
            "--name",
            &held,
            "--network",
            &held,
            "--restart",
            "unless-stopped",
            "--init",
            // it configures its own WireGuard interface, and that is all
            // the privilege it has
            "--cap-drop",
            "ALL",
            "--cap-add",
            "NET_ADMIN",
            "--security-opt",
            "no-new-privileges:true",
            "--sysctl",
            "net.ipv6.conf.all.disable_ipv6=0",
            "--env",
            &format!("PAGE={listen}"),
            // its page and its tunnel, on this machine's loopback only
            "--publish",
            &format!("127.0.0.1:{page}:8080"),
            "--publish",
            &format!("127.0.0.1:{tunnel}:51820/udp"),
            "--volume",
            &format!("{}:/config.toml:ro", file.display()),
            "--volume",
            &format!("{held}:/state"),
            image,
        ]),
    ];
    // a model's API may be on this machine, which a container reaches
    // by Docker's name for it and not by loopback
    if matches!(what, What::Model(_)) {
        let host = ["--add-host", "host.docker.internal:host-gateway"];
        let image = start[1].len() - 1;
        start[1].splice(image..image, host.map(str::to_owned));
    }
    let made = |what, kind: &str, remove: &[&str]| Held {
        what,
        probe: docker(&[kind, "inspect", &held]),
        remove: docker(remove),
    };
    let made = vec![
        made("container", "container", &["rm", "--force", &held]),
        made("volume", "volume", &["volume", "rm", &held]),
        made("network", "network", &["network", "rm", &held]),
    ];
    Ok(Planned {
        file,
        text,
        held: held.clone(),
        start,
        made,
    })
}

/// Add what was planned: see that nothing in Docker has its name, write
/// the file, see that this peer's config still reads with it, and start
/// the container. If any of it fails, what was done is undone.
///
/// # Errors
///
/// When a service of that name is there already, in the folder or in
/// Docker, the config would not read, or a program fails.
pub fn add(config: &Path, planned: &Planned, run: &Run) -> Result<(), String> {
    // nothing by this name is anybody's but this service's from here on,
    // which is what lets an undo take away whatever has the name
    if let Some(there) = planned.made.iter().find(|made| run(&made.probe).is_ok()) {
        return Err(format!(
            "Docker has a {} called {} already: choose another name, or take that one away",
            there.what, planned.held
        ));
    }
    let disk = |error: std::io::Error| format!("{}: {error}", planned.file.display());
    if let Some(folder) = planned.file.parent() {
        std::fs::create_dir_all(folder).map_err(disk)?;
    }
    // never over one that is there: that service is running
    let mut file = std::fs::OpenOptions::new();
    let file = file.write(true).create_new(true).open(&planned.file);
    let mut file = file.map_err(disk)?;
    let done = std::io::Write::write_all(&mut file, planned.text.as_bytes())
        .map_err(disk)
        .and_then(|()| {
            let text = merged(config)?;
            Config::parse(&text).map_err(|error| format!("with it, this peer's config {error}"))
        })
        .and_then(|_| planned.start.iter().try_for_each(|argv| run(argv)));
    done.map_err(|why| format!("{why}{}", undo(planned, run)))
}

/// Take away what adding `planned` made, and its file. Answers with
/// nothing, or with what could not be taken away, to be said after why
/// it is being taken away.
pub fn undo(planned: &Planned, run: &Run) -> String {
    drop(std::fs::remove_file(&planned.file));
    // only what is there: a program that fails here has left something
    let there = planned.made.iter().filter(|made| run(&made.probe).is_ok());
    let left: Vec<String> = there.filter_map(|made| run(&made.remove).err()).collect();
    if left.is_empty() {
        return String::new();
    }
    format!(
        ". Not all of it could be taken away again: {}",
        left.join("; ")
    )
}
