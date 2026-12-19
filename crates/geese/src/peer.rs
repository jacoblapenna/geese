//! One peer, run from its config file.
//!
//! Every role is the same few steps, and this is where they are taken:
//!
//! 1. **Open the desks** the role keeps, evict every reader of a desk
//!    the config no longer names, and write this peer's
//!    [card](crate::cards).
//! 2. **Wait for the cards** of the peers the config names, and pin
//!    them.
//! 3. **Admit** to each desk exactly the peers that role lets read it,
//!    and evict any reader the config no longer explains.
//! 4. **Reach** the peers this one reads from, and watch their desks.
//! 5. **Do the role's work**: a model peer's inference, a service
//!    peer's MCP server, or the user's pen, archive, dashboard and
//!    concierge.
//!
//! There is no concierge peer. The concierge is a loop inside the
//! user's peer: it reads what the user asked where it is kept, asks the
//! model, and writes the calls. A model peer and a service peer read
//! from the user's peer and from nobody else.
//!
//! Who reads which desk is fixed here and is the same in every install:
//!
//! | Peer    | Desk              | Holds                         | Read by      |
//! |---------|-------------------|-------------------------------|--------------|
//! | user    | `asks`            | what the user asks            | nobody else  |
//! | user    | `report`          | how each ask stands           | nobody else  |
//! | user    | `requests-<name>` | requests to that model        | that model   |
//! | user    | `rules-<name>`    | a service's rules, approvals  | that service |
//! | user    | `calls-<name>`    | calls to that service         | that service |
//! | model   | `proposals`       | what the model proposed       | user         |
//! | service | `service`         | its tools, answers and status | user         |
//!
//! A service peer whose MCP server needs a credential also serves a
//! page of its own ([`login`](crate::login)) and stands by, offering no
//! tools, until what the server needs has been typed there.
//!
//! Every repo is private to a pair of peers, or to the user's peer
//! alone. No service can see that another one is there.
//!
//! How one peer's repos are read from another is the [`Ground`] the
//! peer stands on. A running peer stands on its tunnel
//! ([`Tunnelled`]); a test stands its peers on something in-process.

use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use fastatp::server::RepoHandle;
use fastatp::source::{FrameSource, WebSocketSource};
use thiserror::Error;
use tokio::task::JoinHandle;

use crate::archive::{Archive, ArchiveError};
use crate::cards::{Card, CardError, Cards};
use crate::concierge::{Concierge, ConciergeError};
use crate::config::{Config, ModelConfig, Role, ServerConfig};
use crate::dashboard::{self, Dashboard, DashboardError, ServiceView, Views};
use crate::host::{Host, HostError, Reader};
use crate::inference::{Inference, InferenceError, ModelError, OpenAi, Rote};
use crate::login::{self, LoginError, Secrets};
use crate::mcp::{McpError, Program, Stdio};
use crate::service::{self, Service, ServiceError};
use crate::shelf::Shelf;
use crate::tunnel::{self, TunnelError};
use crate::user::{User, UserError};
use crate::watch::{Pace, Watch, WatchError};

/// The desk the user's peer keeps what the user asks in.
pub const ASKS: &str = "asks";
/// The desk the user's peer says how each ask stands in.
pub const REPORT: &str = "report";

/// The desk the user's peer keeps its requests to the model `name` in.
#[must_use]
pub fn requests_desk(name: &str) -> String {
    format!("requests-{name}")
}

/// The desk the user's peer keeps the rules for the service `name` in.
#[must_use]
pub fn rules_desk(name: &str) -> String {
    format!("rules-{name}")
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
/// The folder, in a service peer's state folder, that holds its copy of
/// the user's rules.
const CONTROL: &str = "control";

/// Something told to the operator as a peer runs: one line.
pub type Say = Arc<dyn Fn(&str) + Send + Sync>;

/// Why a peer could not start, or stopped.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum PeerError {
    /// A desk could not be opened, or a reader admitted or evicted.
    #[error(transparent)]
    Host(#[from] HostError),
    /// A card could not be written, read or believed.
    #[error(transparent)]
    Card(#[from] CardError),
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
    /// A service peer's own page could not be served, or what was typed
    /// on it could not be read.
    #[error(transparent)]
    Login(#[from] LoginError),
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

    /// A source for the repo of `did`, served by the peer `card` names.
    ///
    /// # Errors
    ///
    /// When the card does not say where that peer serves.
    fn source(&self, card: &Card, did: &str) -> Result<Self::Source, PeerError>;
}

/// The ground a running peer stands on: every repo is read inside the
/// tunnel, at the address the other peer's WireGuard key derives.
#[derive(Debug, Clone, Copy, Default)]
pub struct Tunnelled;

impl Ground for Tunnelled {
    type Source = WebSocketSource;

    fn source(&self, card: &Card, did: &str) -> Result<WebSocketSource, PeerError> {
        let at = tunnel::serves_at(&card.wg_public_key, card.serve_port)?;
        Ok(tunnel::source(at, did))
    }
}

/// How a peer paces itself. [`Default`] is what a running peer uses; a
/// test hurries.
#[derive(Debug, Clone, Copy)]
pub struct Tempo {
    /// How every watch paces itself.
    pub pace: Pace,
    /// How often the shared folder is looked in for a card not there
    /// yet.
    pub cards: Duration,
    /// How often the interface is made to match the desks' readers
    /// again.
    pub reconcile: Duration,
}

impl Default for Tempo {
    fn default() -> Tempo {
        Tempo {
            pace: Pace::default(),
            cards: Duration::from_secs(1),
            reconcile: Duration::from_secs(60),
        }
    }
}

/// A peer with its desks open and its card written, not yet doing its
/// role's work.
#[derive(Debug)]
pub struct Peer {
    config: Config,
    host: Arc<Host>,
    cards: Cards,
    card: Card,
}

/// A peer doing its role's work. Dropping it stops the work.
#[derive(Debug)]
pub struct Running {
    work: JoinHandle<PeerError>,
    reconciling: JoinHandle<()>,
    dashboard: Option<dashboard::Serving>,
    login: Option<login::Serving>,
}

/// A service peer whose server needs a credential: it stands by until
/// every one is typed on its page, runs the server with them, and
/// starts the server again whenever one is replaced or forgotten.
struct LoggedIn {
    desk: RepoHandle,
    program: Program,
    secrets: Secrets,
    page: String,
    state: PathBuf,
    say: Say,
}

impl LoggedIn {
    async fn run(self, mut calls: Watch, mut control: Watch) -> Result<Infallible, PeerError> {
        let mut changes = self.secrets.changes();
        loop {
            // seen now, so a change while the server starts is not missed
            changes.borrow_and_update();
            let missing = self.secrets.missing()?;
            let needs = if missing.is_empty() {
                // the server that ran before is gone: so are the tools
                // it offered, before the next one is waited for
                service::stand_by(&self.desk, &self.page, "its server is starting").await?;
                let mut program = self.program.clone();
                program.environment.extend(self.secrets.kept()?);
                match Stdio::start(&program).await {
                    Ok(server) => {
                        let service =
                            Service::new(self.desk.clone(), server, calls, control, &self.state);
                        let mut service = service.with_login(&self.page);
                        tokio::select! {
                            stopped = service.run_here() => return Err(stopped.into()),
                            _ = changes.changed() => {}
                        }
                        // the server goes with the service, and the
                        // next turn starts one with what is kept now
                        (calls, control) = service.into_watches();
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
            service::stand_by(&self.desk, &self.page, &needs).await?;
            if changes.changed().await.is_err() {
                return Err(PeerError::Ended("the service's page stopped".to_owned()));
            }
        }
    }
}

impl Running {
    /// Where the dashboard is served, when this is the user's peer.
    #[must_use]
    pub fn dashboard(&self) -> Option<std::net::SocketAddr> {
        self.dashboard.as_ref().map(dashboard::Serving::at)
    }

    /// Where this service peer's own page is served, when its server
    /// needs a credential.
    #[must_use]
    pub fn login(&self) -> Option<std::net::SocketAddr> {
        self.login.as_ref().map(login::Serving::at)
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
    /// Open the desks the config's role keeps on `host`, and write this
    /// peer's card.
    ///
    /// # Errors
    ///
    /// When a desk cannot be opened or the card cannot be written.
    pub async fn open(config: Config, host: Arc<Host>) -> Result<Peer, PeerError> {
        let desks: Vec<String> = match &config.role {
            // the user's peer is the concierge too: it keeps the asks
            // and how each stands for itself alone, a repo of requests
            // for the model, and for each service one repo of rules
            // and one of calls
            Role::User {
                model, services, ..
            } => {
                let mut desks = vec![ASKS.to_owned(), REPORT.to_owned(), requests_desk(model)];
                for service in services {
                    desks.extend([rules_desk(service), calls_desk(service)]);
                }
                desks
            }
            Role::Model { .. } => vec![PROPOSALS.to_owned()],
            Role::Service { .. } => vec![SERVICE.to_owned()],
        };
        let mut card = Card {
            name: config.name.clone(),
            role: config.role.name().to_owned(),
            did: host.did().to_owned(),
            wg_public_key: host.wg_public_key()?,
            endpoint: config.tunnel.endpoint.clone(),
            serve_port: config.tunnel.serve_port,
            desks: std::collections::BTreeMap::new(),
        };
        // a desk kept from an earlier config, for a peer this one no
        // longer names, is read by nobody from here on
        for kept in host.desks().into_keys() {
            if desks.contains(&kept) {
                continue;
            }
            for reader in host.readers(&kept).await? {
                host.evict(&kept, &reader.did).await?;
            }
        }
        for desk in desks {
            let did = host.desk(&desk).await?.did().to_owned();
            card.desks.insert(desk, did);
        }
        let cards = Cards::new(&config.cards, &config.state);
        cards.write(&card)?;
        Ok(Peer {
            config,
            host,
            cards,
            card,
        })
    }

    /// This peer's own card, as it wrote it.
    #[must_use]
    pub fn card(&self) -> &Card {
        &self.card
    }

    /// Wait for the other peers' cards, admit and reach them, and start
    /// the role's work.
    ///
    /// # Errors
    ///
    /// When a card is wrong or has changed, a reader cannot be admitted,
    /// or what the role needs (its model, its MCP server, its archive,
    /// its dashboard's address) cannot be had.
    pub async fn start<G: Ground>(
        self,
        ground: &G,
        tempo: Tempo,
        say: Say,
    ) -> Result<Running, PeerError> {
        let mut dashboard = None;
        let mut login_page = None;
        let me = self.config.name.as_str();
        let work = match &self.config.role {
            Role::User {
                model,
                services,
                listen,
                archive,
                rounds,
                starting_within,
            } => {
                let model = self.meet(model, "model", &[PROPOSALS], tempo, &say).await?;
                // read by this peer alone: what the user asked, and
                // how the work on each ask stands
                let asks = self.desk(ASKS, &[]).await?;
                let report = self.desk(REPORT, &[]).await?;
                let named = requests_desk(&model.name);
                let requests = self.desk(&named, &[&model]).await?;
                let archive = Archive::open(archive)?;
                let mut user = User::new(asks.clone(), archive.clone());
                let mut seats = Vec::new();
                for name in services {
                    let service = self.meet(name, "service", &[SERVICE], tempo, &say).await?;
                    let control = self.desk(&rules_desk(name), &[&service]).await?;
                    let calls = self.desk(&calls_desk(name), &[&service]).await?;
                    user = user.with_service(name, control, desk_of(&service, SERVICE));
                    seats.push((service, calls));
                }
                let asked = user.asked();
                // the loop that works on the asks: the concierge. It
                // reads this peer's own repos where they are kept, and
                // files what it writes in the same archive
                let own = |desk: &RepoHandle| Shelf::Own(desk.clone(), asked.clone());
                let proposals = self.watch(ground, &model, PROPOSALS, tempo)?;
                let mut concierge =
                    Concierge::new(own(&asks), report.clone(), requests.clone(), proposals);
                concierge = concierge.filing(archive);
                let follow = |card: &Card, desk: &str| -> Result<Watch, PeerError> {
                    let did = desk_of(card, desk);
                    Ok(user.follow(did, ground.source(card, did)?, tempo.pace)?)
                };
                let mut views = Views {
                    report: own(&report),
                    requests: own(&requests),
                    proposals: follow(&model, PROPOSALS)?,
                    services: Vec::new(),
                };
                for (service, calls) in seats {
                    views.services.push(ServiceView {
                        name: service.name.clone(),
                        work: own(&calls),
                        service: follow(&service, SERVICE)?,
                    });
                    let watch = self.watch(ground, &service, SERVICE, tempo)?;
                    concierge = concierge.with_service(&service.name, calls, watch);
                }
                if let Some(rounds) = rounds {
                    concierge = concierge.with_rounds(*rounds);
                }
                if let Some(age) = starting_within {
                    concierge = concierge.starting_within(*age);
                }
                let page = Dashboard::new(Arc::new(user), views)?;
                let serving = dashboard::serve(page, *listen).await?;
                say(&format!("the dashboard is at http://{}", serving.at()));
                dashboard = Some(serving);
                tokio::spawn(async move { PeerError::from(concierge.run().await) })
            }
            Role::Model { user, model } => {
                let reads = requests_desk(me);
                let user = self.meet(user, "user", &[&reads], tempo, &say).await?;
                let desk = self.desk(PROPOSALS, &[&user]).await?;
                let requests = self.watch(ground, &user, &reads, tempo)?;
                match model {
                    ModelConfig::Rote => {
                        let inference = Inference::new(desk, Rote, requests);
                        tokio::spawn(async move { PeerError::from(inference.run().await) })
                    }
                    ModelConfig::OpenAi { .. } => {
                        let inference = Inference::new(desk, asked(model)?, requests);
                        tokio::spawn(async move { PeerError::from(inference.run().await) })
                    }
                }
            }
            Role::Service {
                user,
                server,
                login,
            } => {
                let (rules, reads) = (rules_desk(me), calls_desk(me));
                let wanted = [rules.as_str(), reads.as_str()];
                let user = self.meet(user, "user", &wanted, tempo, &say).await?;
                let desk = self.desk(SERVICE, &[&user]).await?;
                let calls = self.watch(ground, &user, &reads, tempo)?;
                // the user's rules are kept whole on this peer's disk,
                // so they still hold when the user cannot be reached
                let did = desk_of(&user, &rules);
                let folder = self.config.state.join(CONTROL);
                let source = ground.source(&user, did)?;
                let control = Watch::start_frozen(did, source, &folder, tempo.pace)?;
                let state = self.config.state.clone();
                match login {
                    None => {
                        let server = Stdio::start(&program(server)).await?;
                        let service = Service::new(desk, server, calls, control, &state);
                        tokio::spawn(async move { PeerError::from(service.run().await) })
                    }
                    Some(login) => {
                        let secrets = Secrets::open(&state, &login.secrets)?;
                        let serving = login::serve(me, secrets.clone(), login.listen).await?;
                        say(&format!("this service's own page is at {}", serving.page()));
                        let work = LoggedIn {
                            desk,
                            program: program(server),
                            secrets,
                            page: serving.page(),
                            state,
                            say: say.clone(),
                        };
                        login_page = Some(serving);
                        tokio::spawn(async move {
                            match work.run(calls, control).await {
                                Ok(never) => match never {},
                                Err(stopped) => stopped,
                            }
                        })
                    }
                }
            }
        };
        let host = self.host.clone();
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
            dashboard,
            login: login_page,
        })
    }

    /// Wait for a peer's card, with the desks this peer reads on it, and
    /// reach that peer if there are any.
    async fn meet(
        &self,
        name: &str,
        role: &str,
        desks: &[&str],
        tempo: Tempo,
        say: &Say,
    ) -> Result<Card, PeerError> {
        let waiting = |what: &str| say(&format!("waiting for {what}"));
        let card = self.cards.wait(name, role, desks, tempo.cards, waiting);
        let card = card.await?;
        say(&format!("met {name:?}, the {role}: {}", card.did));
        // this peer reads a desk of that one: its tunnel has to know
        // where to send to
        if !desks.is_empty() {
            self.host.reach(&card.wg_public_key, &card.endpoint).await?;
        }
        Ok(card)
    }

    /// One of this peer's desks, read by exactly `readers`: each is
    /// admitted, and a reader the config no longer explains is evicted.
    async fn desk(&self, name: &str, readers: &[&Card]) -> Result<RepoHandle, PeerError> {
        let handle = self.host.desk(name).await?;
        let wanted: Vec<Reader> = readers
            .iter()
            .map(|card| Reader {
                did: card.did.clone(),
                wg_public_key: card.wg_public_key.clone(),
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

    /// Watch the desk a peer keeps under `desk`, keeping the watch's
    /// place in this peer's state folder.
    fn watch<G: Ground>(
        &self,
        ground: &G,
        card: &Card,
        desk: &str,
        tempo: Tempo,
    ) -> Result<Watch, PeerError> {
        let did = desk_of(card, desk);
        let place = self.config.state.join(PLACES).join(did.replace(':', "-"));
        let source = ground.source(card, did)?;
        Ok(Watch::start(did, source, Some(place), tempo.pace)?)
    }
}

/// The DID of the desk a card holds under `desk`. Every card was waited
/// on until it held the desks this peer reads, so one is always there;
/// a name that is not answers with nothing a watch will take.
fn desk_of<'a>(card: &'a Card, desk: &str) -> &'a str {
    card.desks.get(desk).map_or("", String::as_str)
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
