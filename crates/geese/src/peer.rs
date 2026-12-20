//! One peer, run from its config file.
//!
//! Every role is the same few steps, and this is where they are taken:
//!
//! 1. **Open the desks** the role keeps, evict every reader of a desk
//!    the config no longer names, and serve this peer's own page: the
//!    user's [front door](crate::door), or the [page](crate::page) a
//!    model peer or a service peer is connected on.
//! 2. **Wait to be connected** ([`connect`](crate::connect)). The
//!    user's peer waits for the model and every service; a model peer
//!    or a service peer waits for the one user's peer.
//! 3. **Admit** to each desk exactly the peer it is kept for, and evict
//!    any reader that is not connected.
//! 4. **Reach** the peers this one reads from, and watch their desks.
//! 5. **Do the role's work**: a model peer's inference, a service
//!    peer's MCP server, or the user's pen, archive, dashboard and
//!    concierge.
//!
//! There is no concierge peer. The concierge is a loop inside the
//! user's peer: it reads what the user asked where it is kept, asks the
//! model, and hands each call to the gate ([`crate::gate`]), which
//! writes it for the service only if the user's rules let it through.
//! A model peer and a service peer read
//! from the user's peer and from nobody else. Each knows of that one
//! peer, by what it was handed on its own page, and is told no name for
//! it. Disconnected there, it evicts its reader and waits to be
//! connected again.
//!
//! Who reads which desk is fixed here and is the same in every install:
//!
//! | Peer    | Desk              | Holds                         | Read by      |
//! |---------|-------------------|-------------------------------|--------------|
//! | user    | `main`            | asks, rules, approvals, waiting and refused calls | nobody else |
//! | user    | `report`          | how each ask stands           | nobody else  |
//! | user    | `requests-<name>` | requests to that model        | that model   |
//! | user    | `calls-<name>`    | calls to that service         | that service |
//! | model   | `proposals`       | what the model proposed       | user         |
//! | service | `service`         | its tools, answers and status | user         |
//!
//! A service peer whose MCP server needs a credential stands by,
//! offering no tools, until what the server needs has been typed on its
//! page.
//!
//! Every repo is private to a pair of peers, or to the user's peer
//! alone. No service can see that another one is there.
//!
//! How one peer's repos are read from another is the [`Ground`] the
//! peer stands on. A running peer stands on its tunnel
//! ([`Tunnelled`]); a test stands its peers on something in-process.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use fastatp::server::RepoHandle;
use fastatp::source::{FrameSource, WebSocketSource};
use thiserror::Error;
use tokio::task::JoinHandle;

use crate::archive::{Archive, ArchiveError};
use crate::concierge::{Concierge, ConciergeError};
use crate::config::{Config, ModelConfig, Role, ServerConfig};
use crate::connect::{ConnectError, Connections, Hello, USER};
use crate::dashboard::{Dashboard, DashboardError, ModelView, ServiceView, Views};
use crate::door::{self, Door};
use crate::host::{Host, HostError, Reader};
use crate::inference::{Inference, InferenceError, ModelError, OpenAi, Rote};
use crate::mcp::{McpError, Program, Stdio};
use crate::page::{self, Accept, PageError, Secrets};
use crate::service::{self, Service, ServiceError};
use crate::shelf::Shelf;
use crate::tunnel::{self, TunnelError};
use crate::user::{User, UserError};
use crate::watch::{Pace, Watch, WatchError};

/// The desk that is the user's main repo: what the user asks, the
/// rules for each service, the approvals, and the calls that wait or
/// were not let through. Nobody else reads it.
pub const MAIN: &str = "main";
/// The desk the user's peer says how each ask stands in.
pub const REPORT: &str = "report";

/// The desk the user's peer keeps its requests to the model `name` in.
#[must_use]
pub fn requests_desk(name: &str) -> String {
    format!("requests-{name}")
}

/// The desk the user's peer keeps its calls to the service `name` in.
#[must_use]
pub fn calls_desk(name: &str) -> String {
    format!("calls-{name}")
}

/// The desk a model peer keeps.
pub const PROPOSALS: &str = "proposals";
/// The desk a service peer keeps.
pub const SERVICE: &str = "service";

/// The folder, in a peer's state folder, where its watches keep their
/// places.
const PLACES: &str = "places";
/// Something told to the operator as a peer runs: one line.
pub type Say = Arc<dyn Fn(&str) + Send + Sync>;

/// Why a peer could not start, or stopped.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum PeerError {
    /// A desk could not be opened, or a reader admitted or evicted.
    #[error(transparent)]
    Host(#[from] HostError),
    /// What this peer was handed by another could not be kept or read.
    #[error(transparent)]
    Connect(#[from] ConnectError),
    /// Another peer's tunnel key is not one.
    #[error(transparent)]
    Tunnel(#[from] TunnelError),
    /// A repo could not be watched.
    #[error(transparent)]
    Watch(#[from] WatchError),
    /// The user's peer could not follow a repo.
    #[error(transparent)]
    User(#[from] UserError),
    /// The archive could not be opened.
    #[error(transparent)]
    Archive(#[from] ArchiveError),
    /// The dashboard could not be served.
    #[error(transparent)]
    Dashboard(#[from] DashboardError),
    /// The model in the config file cannot be asked.
    #[error(transparent)]
    Model(#[from] ModelError),
    /// The file a model's key is kept in could not be read.
    #[error("the model's key cannot be read from {path}: {source}")]
    Key {
        /// The file.
        path: PathBuf,
        /// What the file system said.
        source: std::io::Error,
    },
    /// A peer's own page could not be served, or what was typed on it
    /// could not be read.
    #[error(transparent)]
    Page(#[from] PageError),
    /// The MCP server could not be started.
    #[error("the MCP server could not be started: {0}")]
    Server(#[from] McpError),
    /// The concierge stopped.
    #[error("the concierge stopped: {0}")]
    Concierge(#[from] ConciergeError),
    /// The model peer stopped.
    #[error("the model peer stopped: {0}")]
    Inference(#[from] InferenceError),
    /// The service peer stopped.
    #[error("the service peer stopped: {0}")]
    Service(#[from] ServiceError),
    /// The task doing the role's work ended without saying why.
    #[error("the peer's work ended unexpectedly: {0}")]
    Ended(String),
}

/// How one peer's repos are read from another's.
pub trait Ground {
    /// What reads one repo.
    type Source: FrameSource + 'static;

    /// A source for the repo `peer` keeps for this one, served by
    /// `peer`.
    ///
    /// # Errors
    ///
    /// When the hello does not say where that peer serves.
    fn source(&self, peer: &Hello) -> Result<Self::Source, PeerError>;
}

/// The ground a running peer stands on: every repo is read inside the
/// tunnel, at the address the other peer's WireGuard key derives.
#[derive(Debug, Clone, Copy, Default)]
pub struct Tunnelled;

impl Ground for Tunnelled {
    type Source = WebSocketSource;

    fn source(&self, peer: &Hello) -> Result<WebSocketSource, PeerError> {
        let at = tunnel::serves_at(&peer.wg_public_key, peer.serve_port)?;
        Ok(tunnel::source(at, &peer.repo))
    }
}

/// How a peer paces itself. [`Default`] is what a running peer uses; a
/// test hurries.
#[derive(Debug, Clone, Copy)]
pub struct Tempo {
    /// How every watch paces itself.
    pub pace: Pace,
    /// How often the interface is made to match the desks' readers
    /// again.
    pub reconcile: Duration,
}

impl Default for Tempo {
    fn default() -> Tempo {
        Tempo {
            pace: Pace::default(),
            reconcile: Duration::from_secs(60),
        }
    }
}

/// A peer with its desks open and its own page served, not yet doing
/// its role's work.
#[derive(Debug)]
pub struct Peer {
    config: Config,
    seat: Seat,
    desks: BTreeMap<String, String>,
    front: Front,
    secrets: Option<Secrets>,
}

/// The page a peer serves: the user's front door, or the page a model
/// peer or a service peer is connected on.
#[derive(Debug)]
enum Front {
    Door(door::Serving),
    Page(page::Serving),
}

/// What a peer's work is done with: its state folder, its desks and
/// what it was handed.
#[derive(Debug, Clone)]
struct Seat {
    state: PathBuf,
    host: Arc<Host>,
    connections: Connections,
}

/// A peer doing its role's work. Dropping it stops the work.
#[derive(Debug)]
pub struct Running {
    work: JoinHandle<PeerError>,
    reconciling: JoinHandle<()>,
    front: Front,
    view: Option<Dashboard>,
}

/// What a model peer or a service peer does for the user's peer it is
/// connected to.
enum Job {
    Model(ModelConfig),
    Service {
        program: Program,
        secrets: Option<Secrets>,
        page: String,
    },
}

impl Job {
    /// The desk the job keeps.
    fn desk(&self) -> &'static str {
        match self {
            Job::Model(_) => PROPOSALS,
            Job::Service { .. } => SERVICE,
        }
    }
}

/// A service peer whose server needs a credential: it stands by until
/// every one is typed on its page, runs the server with them, and
/// starts the server again whenever one is replaced or forgotten.
struct LoggedIn<'a> {
    desk: RepoHandle,
    program: &'a Program,
    secrets: &'a Secrets,
    page: &'a str,
    state: &'a std::path::Path,
    say: &'a Say,
}

impl LoggedIn<'_> {
    async fn run(self, mut calls: Watch) -> Result<Infallible, PeerError> {
        let mut changes = self.secrets.changes();
        loop {
            // seen now, so a change while the server starts is not missed
            changes.borrow_and_update();
            let missing = self.secrets.missing()?;
            let needs = if missing.is_empty() {
                // the server that ran before is gone: so are the tools
                // it offered, before the next one is waited for
                service::stand_by(&self.desk, self.page, "its server is starting").await?;
                let mut program = self.program.clone();
                program.environment.extend(self.secrets.kept()?);
                match Stdio::start(&program).await {
                    Ok(server) => {
                        let service = Service::new(self.desk.clone(), server, calls, self.state);
                        let mut service = service.with_login(self.page);
                        tokio::select! {
                            stopped = service.run_here() => return Err(stopped.into()),
                            _ = changes.changed() => {}
                        }
                        // the server goes with the service, and the
                        // next turn starts one with what is kept now
                        calls = service.into_watch();
                        continue;
                    }
                    // a server that will not start with what was typed
                    // is a thing to tell the user, never a reason to
                    // stop: the fix is typed on the same page
                    Err(refused) => {
                        // why is said here and not in the status: the
                        // server's own words may hold what it was given,
                        // and a status is a record other peers read
                        (self.say)(&format!(
                            "the MCP server did not start with what is kept: {refused}"
                        ));
                        "its server did not start with what is kept. Why is in this service \
                         peer's own log"
                            .to_owned()
                    }
                }
            } else {
                format!(
                    "its server needs {}, typed on this service's own page",
                    missing.join(", ")
                )
            };
            service::stand_by(&self.desk, self.page, &needs).await?;
            if changes.changed().await.is_err() {
                return Err(PeerError::Ended("the service's page stopped".to_owned()));
            }
        }
    }
}

impl Running {
    /// Everything the user's peer shows and what the user may do with
    /// it, for an app that is this peer and needs no door to it. None
    /// for a model peer or a service peer.
    #[must_use]
    pub fn view(&self) -> Option<&Dashboard> {
        self.view.as_ref()
    }

    /// Where the dashboard is served, when this is the user's peer.
    #[must_use]
    pub fn dashboard(&self) -> Option<std::net::SocketAddr> {
        match &self.front {
            Front::Door(door) => Some(door.at()),
            Front::Page(_) => None,
        }
    }

    /// Where this peer's own page is served, when it is a model peer or
    /// a service peer.
    #[must_use]
    pub fn page(&self) -> Option<std::net::SocketAddr> {
        match &self.front {
            Front::Door(_) => None,
            Front::Page(page) => Some(page.at()),
        }
    }

    /// Wait for the role's work to stop, and answer with why. A peer's
    /// work has no end of its own, so this answers only when something
    /// is wrong.
    pub async fn stopped(&mut self) -> PeerError {
        match (&mut self.work).await {
            Ok(why) => why,
            Err(ended) => PeerError::Ended(ended.to_string()),
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.work.abort();
        self.reconciling.abort();
    }
}

impl Peer {
    /// Open the desks the config's role keeps on `host`, and serve this
    /// peer's own page: where it is connected.
    ///
    /// # Errors
    ///
    /// When a desk cannot be opened or the page cannot be served.
    pub async fn open(config: Config, host: Arc<Host>) -> Result<Peer, PeerError> {
        let names: Vec<String> = match &config.role {
            // the user's peer is the concierge too: it keeps a main
            // repo and how each ask stands for itself alone, a repo of
            // requests for the model, and for each service one repo of
            // calls, which only the gate writes
            Role::User {
                model, services, ..
            } => {
                let mut desks = vec![MAIN.to_owned(), REPORT.to_owned()];
                desks.extend(model.iter().map(|model| requests_desk(model)));
                desks.extend(services.iter().map(|service| calls_desk(service)));
                desks
            }
            Role::Model { .. } => vec![PROPOSALS.to_owned()],
            Role::Service { .. } => vec![SERVICE.to_owned()],
        };
        // a desk kept from an earlier config, for a peer this one no
        // longer names, is read by nobody from here on
        for kept in host.desks().into_keys() {
            if names.contains(&kept) {
                continue;
            }
            for reader in host.readers(&kept).await? {
                host.evict(&kept, &reader.did).await?;
            }
        }
        let mut desks = BTreeMap::new();
        for desk in names {
            let did = host.desk(&desk).await?.did().to_owned();
            desks.insert(desk, did);
        }
        let seat = Seat {
            state: config.state.clone(),
            connections: Connections::open(&config.state),
            host,
        };
        let connections = seat.connections.clone();
        let name = config.name.as_str();
        let hello = |desk: &str| hello(&config, &seat.host, &desks, desk);
        let mut secrets = None;
        let front = match &config.role {
            Role::User {
                model,
                services,
                pages,
                listen,
                ..
            } => {
                let seat_of = |name: &String, role, desk: String| {
                    Ok::<_, PeerError>(door::Seat {
                        name: name.clone(),
                        role,
                        page: pages.get(name).cloned().unwrap_or_default(),
                        hello: hello(&desk)?,
                    })
                };
                let mut seats = Vec::new();
                if let Some(model) = model {
                    seats.push(seat_of(model, "model", requests_desk(model))?);
                }
                for service in services {
                    seats.push(seat_of(service, "service", calls_desk(service))?);
                }
                let door = Door {
                    name: name.to_owned(),
                    did: seat.host.did().to_owned(),
                    seats,
                    connections,
                };
                Front::Door(door::serve(door, *listen).await?)
            }
            Role::Model { page, .. } => {
                let hello = hello(PROPOSALS)?;
                let accept = Accept { connections, hello };
                Front::Page(page::serve(name, "model", accept, None, *page).await?)
            }
            Role::Service { page, login, .. } => {
                let typed = login.as_ref();
                let typed = typed.map(|login| Secrets::open(&seat.state, &login.secrets));
                secrets = typed.transpose()?;
                let hello = hello(SERVICE)?;
                let accept = Accept { connections, hello };
                let typed = secrets.clone();
                Front::Page(page::serve(name, "service", accept, typed, *page).await?)
            }
        };
        Ok(Peer {
            config,
            seat,
            desks,
            front,
            secrets,
        })
    }

    /// This peer's hello, as it is handed to the peer the desk `desk`
    /// is kept for.
    ///
    /// # Errors
    ///
    /// When the tunnel's key cannot be read, or this peer keeps no such
    /// desk.
    pub fn hello(&self, desk: &str) -> Result<Hello, PeerError> {
        hello(&self.config, &self.seat.host, &self.desks, desk)
    }

    /// What this peer was handed by the peers it is connected to.
    #[must_use]
    pub fn connections(&self) -> &Connections {
        &self.seat.connections
    }

    /// Where this peer's own page is served: the front door of the
    /// user's peer, or the page a model peer or a service peer is
    /// connected on.
    #[must_use]
    pub fn page(&self) -> std::net::SocketAddr {
        match &self.front {
            Front::Door(door) => door.at(),
            Front::Page(page) => page.at(),
        }
    }

    /// Do the role's work. The user's peer first waits until the model
    /// and every service are connected; a model peer or a service peer
    /// starts at once, and works whenever a user's peer is connected.
    ///
    /// # Errors
    ///
    /// When what was handed over cannot be read, a reader cannot be
    /// admitted, or what the role needs (its model, its archive) cannot
    /// be had.
    pub async fn start<G>(self, ground: G, tempo: Tempo, say: Say) -> Result<Running, PeerError>
    where
        G: Ground + Send + Sync + 'static,
        G::Source: Send,
    {
        let Peer {
            config,
            seat,
            front,
            secrets,
            ..
        } = self;
        let at = match &front {
            Front::Door(door) => door.at(),
            Front::Page(page) => page.at(),
        };
        let mut view = None;
        let work = match &config.role {
            Role::User {
                model,
                services,
                archive,
                rounds,
                starting_within,
                ..
            } => {
                // nobody is named by a peer nothing is added to yet
                if !config.role.peers().is_empty() {
                    say(&format!(
                        "each peer named is connected at http://{at}/connect"
                    ));
                }
                let thinker = match model {
                    Some(model) => Some((model, seat.meet(model, "model", &say).await?)),
                    None => None,
                };
                // read by this peer alone: the main repo, where the
                // user asks and says what each service may do, and how
                // the work on each ask stands
                let main = seat.desk(MAIN, &[]).await?;
                let report = seat.desk(REPORT, &[]).await?;
                let archive = Archive::open(archive)?;
                let mut user = User::new(main.clone(), archive.clone());
                let mut seats = Vec::new();
                for name in services {
                    let service = seat.meet(name, "service", &say).await?;
                    let calls = seat.desk(&calls_desk(name), &[&service]).await?;
                    user = user.with_service(name, &service.repo);
                    seats.push((name, service, calls));
                }
                let asked = user.asked();
                // the loop that works on the asks: the concierge. It
                // reads this peer's own repos where they are kept, and
                // files what it writes in the same archive
                let own = |desk: &RepoHandle| Shelf::Own(desk.clone(), asked.clone());
                let follow = |peer: &Hello| -> Result<Watch, PeerError> {
                    Ok(user.follow(&peer.repo, ground.source(peer)?, tempo.pace)?)
                };
                let mut views = Views {
                    report: own(&report),
                    model: None,
                    services: Vec::new(),
                };
                // with no model added there is nobody to ask, so no
                // loop: the pen, the rules and the services are all here
                let mut concierge = None;
                if let Some((model, thinker)) = &thinker {
                    let requests = seat.desk(&requests_desk(model), &[thinker]).await?;
                    views.model = Some(ModelView {
                        requests: own(&requests),
                        proposals: follow(thinker)?,
                    });
                    let proposals = seat.watch(&ground, thinker, tempo)?;
                    let asked = asked.clone();
                    let loops = Concierge::new(main, asked, report.clone(), requests, proposals);
                    concierge = Some(loops.filing(archive).deciding_with(user.deciding()));
                }
                for (name, service, calls) in seats {
                    views.services.push(ServiceView {
                        name: name.clone(),
                        work: own(&calls),
                        service: follow(&service)?,
                    });
                    if let Some(loops) = concierge.take() {
                        let watch = seat.watch(&ground, &service, tempo)?;
                        concierge = Some(loops.with_service(name, calls, watch));
                    }
                }
                if let Some(rounds) = rounds {
                    concierge = concierge.map(|loops| loops.with_rounds(*rounds));
                }
                if let Some(age) = starting_within {
                    concierge = concierge.map(|loops| loops.starting_within(*age));
                }
                let page = Dashboard::new(Arc::new(user), views)?;
                if let Front::Door(door) = &front {
                    door.open(page.clone());
                }
                view = Some(page);
                say(&format!("the dashboard is at http://{at}"));
                tokio::spawn(async move {
                    match concierge {
                        Some(concierge) => PeerError::from(concierge.run().await),
                        None => std::future::pending().await,
                    }
                })
            }
            Role::Model { model, .. } => {
                // a model that cannot be asked is said now, not when
                // somebody connects
                if matches!(model, ModelConfig::OpenAi { .. }) {
                    asked(model)?;
                }
                let job = Job::Model(model.clone());
                tokio::spawn(seat.clone().serve(job, ground, at, tempo, say.clone()))
            }
            Role::Service { server, .. } => {
                let job = Job::Service {
                    program: program(server),
                    secrets,
                    page: format!("http://{at}/"),
                };
                tokio::spawn(seat.clone().serve(job, ground, at, tempo, say.clone()))
            }
        };
        let host = seat.host.clone();
        let reconciling = tokio::spawn(async move {
            loop {
                tokio::time::sleep(tempo.reconcile).await;
                if let Err(trouble) = host.reconcile().await {
                    say(&format!("the tunnel could not be checked: {trouble}"));
                }
            }
        });
        Ok(Running {
            work,
            reconciling,
            front,
            view,
        })
    }
}

impl Seat {
    /// Wait until the peer called `name` is connected, and reach it.
    async fn meet(&self, name: &str, role: &str, say: &Say) -> Result<Hello, PeerError> {
        let mut changes = self.connections.changes();
        let mut told = false;
        let peer = loop {
            // seen now, so one connected while this looks is not missed
            changes.borrow_and_update();
            if let Some(peer) = self.connections.get(name)? {
                break peer;
            }
            if !told {
                say(&format!(
                    "waiting for {name:?}, the {role}, to be connected"
                ));
                told = true;
            }
            if changes.changed().await.is_err() {
                return Err(PeerError::Ended(
                    "nothing can be connected any more".to_owned(),
                ));
            }
        };
        say(&format!("connected to {name:?}, the {role}: {}", peer.did));
        // this peer reads a repo of that one: its tunnel has to know
        // where to send to
        self.host
            .reach(&peer.wg_public_key, peer.endpoint.as_deref())
            .await?;
        Ok(peer)
    }

    /// One of this peer's desks, read by exactly `readers`: each is
    /// admitted, and a reader that is not among them is evicted.
    async fn desk(&self, name: &str, readers: &[&Hello]) -> Result<RepoHandle, PeerError> {
        let handle = self.host.desk(name).await?;
        let wanted: Vec<Reader> = readers
            .iter()
            .map(|peer| Reader {
                did: peer.did.clone(),
                wg_public_key: peer.wg_public_key.clone(),
            })
            .collect();
        let admitted = self.host.readers(name).await?;
        for stale in admitted.iter().filter(|reader| !wanted.contains(reader)) {
            self.host.evict(name, &stale.did).await?;
        }
        for new in wanted.iter().filter(|reader| !admitted.contains(reader)) {
            self.host.admit(name, new).await?;
        }
        Ok(handle)
    }

    /// Watch the repo `peer` keeps for this one, keeping the watch's
    /// place in this peer's state folder.
    fn watch<G: Ground>(&self, ground: &G, peer: &Hello, tempo: Tempo) -> Result<Watch, PeerError> {
        let did = peer.repo.as_str();
        let place = self.state.join(PLACES).join(did.replace(':', "-"));
        Ok(Watch::start(
            did,
            ground.source(peer)?,
            Some(place),
            tempo.pace,
        )?)
    }

    /// A model peer's or a service peer's work, for as long as the peer
    /// runs: wait to be connected, do the job for the user's peer that
    /// is, and start over whenever what is connected changes.
    async fn serve<G>(
        self,
        job: Job,
        ground: G,
        at: std::net::SocketAddr,
        tempo: Tempo,
        say: Say,
    ) -> PeerError
    where
        G: Ground + Send + Sync + 'static,
        G::Source: Send,
    {
        let mut changes = self.connections.changes();
        loop {
            // seen now, so a change while the job starts is not missed
            changes.borrow_and_update();
            let user = match self.connections.get(USER) {
                Ok(user) => user,
                Err(unread) => return unread.into(),
            };
            if let Some(user) = user {
                say(&format!("connected to the user's peer {}", user.did));
                tokio::select! {
                    stopped = self.work(&job, &ground, &user, tempo, &say) => match stopped {
                        Ok(never) => match never {},
                        Err(stopped) => return stopped,
                    },
                    _ = changes.changed() => {}
                }
                say("what this peer is connected to changed on its page");
                continue;
            }
            // connected to nobody: nobody reads
            if let Err(kept) = self.desk(job.desk(), &[]).await {
                return kept;
            }
            say(&format!(
                "not connected: a user's Geese connects this peer, on its page http://{at}/"
            ));
            if changes.changed().await.is_err() {
                return PeerError::Ended("nothing can be connected any more".to_owned());
            }
        }
    }

    /// The job, done for the user's peer `user` until it cannot go on.
    async fn work<G: Ground>(
        &self,
        job: &Job,
        ground: &G,
        user: &Hello,
        tempo: Tempo,
        say: &Say,
    ) -> Result<Infallible, PeerError> {
        // this peer reads a repo of that one: its tunnel has to know
        // where to send to
        self.host
            .reach(&user.wg_public_key, user.endpoint.as_deref())
            .await?;
        let desk = self.desk(job.desk(), &[user]).await?;
        // the one repo this peer reads: what the user's peer wrote for
        // it
        let reads = self.watch(ground, user, tempo)?;
        match job {
            Job::Model(ModelConfig::Rote) => {
                Err(Inference::new(desk, Rote, reads).run().await.into())
            }
            Job::Model(model) => {
                let inference = Inference::new(desk, asked(model)?, reads);
                Err(inference.run().await.into())
            }
            Job::Service {
                program,
                secrets: None,
                ..
            } => {
                let server = Stdio::start(program).await?;
                let service = Service::new(desk, server, reads, &self.state);
                Err(service.run().await.into())
            }
            Job::Service {
                program,
                secrets: Some(secrets),
                page,
            } => {
                let logged_in = LoggedIn {
                    desk,
                    program,
                    secrets,
                    page,
                    state: &self.state,
                    say,
                };
                logged_in.run(reads).await
            }
        }
    }
}

fn hello(
    config: &Config,
    host: &Host,
    desks: &BTreeMap<String, String>,
    desk: &str,
) -> Result<Hello, PeerError> {
    let Some(repo) = desks.get(desk) else {
        return Err(PeerError::Ended(format!(
            "this peer keeps no desk {desk:?}"
        )));
    };
    Ok(Hello {
        did: host.did().to_owned(),
        wg_public_key: host.wg_public_key()?,
        endpoint: config.tunnel.endpoint.clone(),
        serve_port: config.tunnel.serve_port,
        repo: repo.clone(),
    })
}

fn asked(model: &ModelConfig) -> Result<OpenAi, PeerError> {
    let ModelConfig::OpenAi {
        endpoint,
        name,
        key_file,
        system,
        patience,
    } = model
    else {
        return Err(PeerError::Ended("the stand-in asks no model".to_owned()));
    };
    let mut asked = OpenAi::new(endpoint, name, *patience)?;
    if let Some(path) = key_file {
        let key = std::fs::read_to_string(path).map_err(|source| PeerError::Key {
            path: path.clone(),
            source,
        })?;
        asked = asked.with_key(key.trim());
    }
    if let Some(system) = system {
        asked = asked.with_system(system);
    }
    Ok(asked)
}

fn program(server: &ServerConfig) -> Program {
    let mut command = server.command.iter();
    let mut program = Program::new(command.next().cloned().unwrap_or_default());
    program.arguments = command.cloned().collect();
    program.environment = server.environment.clone();
    if let Some(patience) = server.patience {
        program.patience = patience;
    }
    program
}
