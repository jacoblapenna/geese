//! The peer itself, on a thread of its own beside the window's.
//!
//! The window is told of each change in what it shows, and tells the
//! peer what the user did. Nothing here draws, and nothing in the
//! window signs.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use geese::clock;
use geese::config::{Config, Role};
use geese::connect::Connections;
use geese::custody::Trace;
use geese::dashboard::Dashboard;
use geese::host::Host;
use geese::inference::OpenAi;
use geese::peer::{Peer, Say, Tempo};
use geese::records::Ref;
use geese::registry::{self, Found};
use geese::rules::{MODE_ASK, Rules, ToolRule};
use geese::serve::serve_inside;
use geese::userspace::Userspace;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::add::{self, Run, Settings, Thinks, What};
use crate::model::{Look, Named, Offer, Phase, Seat, Step, Walk};

/// What the window is told.
#[derive(Debug, Clone, PartialEq)]
pub enum Shown {
    /// How far the peer has got.
    Phase(Phase),
    /// Something the user did could not be done: what, and why.
    Refused(Tell, String),
    /// A call, walked back to the words it came from.
    Walked(Named, Walk),
    /// A server found in the registry, and what adding it would do.
    Found(Offer),
}

/// What the user did in the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tell {
    /// Asked for something, in these words.
    Ask(String),
    /// Answered a call that waited on them.
    Decide {
        /// The service the call is for.
        service: String,
        /// The call.
        call: Named,
        /// Whether it may run.
        approved: bool,
    },
    /// Said what a service may do with one of its tools.
    Rule {
        /// The service.
        service: String,
        /// The tool, by the service's name for it.
        tool: String,
        /// `allow`, `ask` or `block`.
        mode: String,
    },
    /// Asked where a call came from.
    Walk(Named),
    /// Asked the registry for a server, by its name there.
    Find(String),
    /// Said to add the server last found, under this name.
    Add(String),
    /// Said to add a model, as typed.
    Think {
        /// The user's name for it.
        called: String,
        /// Where its API is.
        endpoint: String,
        /// The model's name there.
        model: String,
        /// How many seconds one answer is waited for.
        patience: String,
    },
}

/// How the window is told.
pub type Show = Arc<dyn Fn(Shown) + Send + Sync>;

/// How often the repos are looked at again for the window.
const LOOK: Duration = Duration::from_millis(500);

/// Run the peer the file `config` describes until the app ends. Why it
/// could not start, or stopped, is shown: a file that could not even be
/// named among them.
pub fn start(config: Result<PathBuf, String>, show: Show, told: UnboundedReceiver<Tell>) {
    start_with(config, show, told, Arc::new(add::program), PAGE_WITHIN);
}

/// How long the page of a service just started is waited for.
const PAGE_WITHIN: Duration = Duration::from_secs(60);

/// As [`start`], with programs run by `run`, and the page of a service
/// just started waited for no longer than `page_within`.
pub fn start_with(
    config: Result<PathBuf, String>,
    show: Show,
    mut told: UnboundedReceiver<Tell>,
    run: Run,
    page_within: Duration,
) {
    let stopped = show.clone();
    let life = move || {
        // a runtime is made only for a peer there is to run
        let runtime = config.and_then(|config| {
            let runtime = tokio::runtime::Runtime::new();
            Ok((config, runtime.map_err(|error| error.to_string())?))
        });
        let why = match runtime {
            Ok((config, runtime)) => {
                let adder = Adder {
                    config: config.clone(),
                    run,
                    page_within,
                    found: None,
                };
                runtime.block_on(lives(&config, &show, &mut told, adder))
            }
            Err(why) => why,
        };
        show(Shown::Phase(Phase::Stopped(why)));
    };
    if let Err(error) = std::thread::Builder::new()
        .name("geese-peer".to_owned())
        .spawn(life)
    {
        stopped(Shown::Phase(Phase::Stopped(error.to_string())));
    }
}

/// What came of something the user did.
enum Told {
    /// It is done, and there is nothing to show for it.
    Nothing,
    /// The window is shown this.
    Show(Shown),
    /// The peer is to be started again.
    Again,
}

/// What adding a service needs between one thing the user does and the
/// next.
struct Adder {
    config: PathBuf,
    run: Run,
    page_within: Duration,
    /// The server last found: the one that is added.
    found: Option<Found>,
}

impl Adder {
    /// Do what the user did, if it is about adding a service.
    async fn told(&mut self, tell: &Tell) -> Option<Result<Told, String>> {
        match tell {
            Tell::Find(name) => Some(self.find(name).await.map(|o| Told::Show(Shown::Found(o)))),
            Tell::Add(called) => Some(self.add(called).await.map(|()| Told::Again)),
            Tell::Think {
                called,
                endpoint,
                model,
                patience,
            } => {
                let thinks = patience.trim().parse().map(|patience| Thinks {
                    endpoint: endpoint.clone(),
                    model: model.clone(),
                    patience,
                });
                // said now, and not by a container that would not start
                let Some(thinks) = thinks.ok().filter(|thinks| thinks.patience > 0) else {
                    let why = "how long one answer is waited for is a number of seconds";
                    return Some(Err(why.to_owned()));
                };
                // by the check the model peer itself makes when it starts
                let patience = Duration::from_secs(thinks.patience);
                if let Err(unusable) = OpenAi::new(endpoint, model, patience) {
                    return Some(Err(unusable.to_string()));
                }
                let started = self.start(called, What::Model(&thinks)).await;
                Some(started.map(|()| Told::Again))
            }
            _ => None,
        }
    }

    async fn find(&mut self, name: &str) -> Result<Offer, String> {
        let settings = Settings::read(&self.config)?;
        let found = registry::find(&settings.registry, name).await;
        let found = found.map_err(|error| error.to_string())?;
        // a name to start from: the last part of the registry's
        let last = found.name.rsplit('/').next().unwrap_or_default();
        let plain = |c: char| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        };
        let called: String = last.chars().map(plain).collect();
        let offer = Offer {
            name: format!("{} {}", found.name, found.version),
            description: found.description.clone(),
            command: found.command.join(" "),
            image: settings.image(found.runtime).to_owned(),
            typed: found.typed.clone(),
            called: called.trim_matches('-').to_owned(),
        };
        self.found = Some(found);
        Ok(offer)
    }

    async fn add(&mut self, called: &str) -> Result<(), String> {
        let found = self.found.take().ok_or("look a server up first")?;
        let started = self.start(called, What::Service(&found)).await;
        // one that could not be started is still the one found
        self.found = started.is_err().then_some(found);
        started
    }

    /// Start a peer for `what` in a container of its own, and wait for
    /// its page.
    async fn start(&self, called: &str, what: What<'_>) -> Result<(), String> {
        let settings = Settings::read(&self.config)?;
        // two ports on this machine's loopback, picked by the system: the
        // service's page, and where its tunnel is sent to
        let free = |error: std::io::Error| format!("no free port could be found: {error}");
        let ports = {
            let page = std::net::TcpListener::bind("127.0.0.1:0").map_err(free)?;
            let tunnel = std::net::UdpSocket::bind("127.0.0.1:0").map_err(free)?;
            let page = page.local_addr().map_err(free)?.port();
            (page, tunnel.local_addr().map_err(free)?.port())
            // both are let go of here: the container is given them next
        };
        let planned = add::planned(&self.config, &settings, what, called, ports)?;
        let (config, run) = (self.config.clone(), self.run.clone());
        // starting a container is waited for, off the peer's own thread
        let starting = planned.clone();
        let added = tokio::task::spawn_blocking(move || add::add(&config, &starting, &run));
        added.await.map_err(|error| error.to_string())??;
        // it is there to be connected once its own page answers
        if !answers(ports.0, self.page_within).await {
            let run = self.run.clone();
            let undone = tokio::task::spawn_blocking(move || add::undo(&planned, &run));
            return Err(format!(
                "{called} was started, and its page did not answer within {} seconds, so it \
                 was taken away again{}",
                self.page_within.as_secs(),
                undone.await.map_err(|error| error.to_string())?
            ));
        }
        Ok(())
    }
}

/// Whether the page on loopback port `page` answers within `within`. A
/// port a container publishes is open before the page behind it is, so
/// an answer is waited for and not a connection.
async fn answers(page: u16, within: Duration) -> bool {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let asked = async {
        loop {
            let once = async {
                let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", page))
                    .await
                    .ok()?;
                let ask = format!("GET / HTTP/1.0\r\nhost: 127.0.0.1:{page}\r\n\r\n");
                stream.write_all(ask.as_bytes()).await.ok()?;
                let mut said = [0u8; 5];
                stream.read_exact(&mut said).await.ok()?;
                (&said == b"HTTP/").then_some(())
            };
            if once.await.is_some() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    };
    // no time to wait is nothing to wait for
    within.is_zero() || tokio::time::timeout(within, asked).await.is_ok()
}

/// The peer's config: the user's own file, with every service added.
fn read(config: &Path) -> Result<Config, String> {
    let read = Config::parse(&add::merged(config)?);
    let read = read.map_err(|error| format!("{} {error}", config.display()))?;
    if !matches!(read.role, Role::User { .. }) {
        return Err(format!(
            "{} describes a peer that is not the user's: this app is the user's peer",
            config.display()
        ));
    }
    Ok(read)
}

/// The peer, for as long as the app runs. It answers only with why it
/// ended.
///
/// Its tunnel and the repos it serves are there the whole time. What
/// starts again when a service is added is the part that names the
/// other peers. A peer that reads this one is then not cut off: it
/// would not find out for as long as a quiet repo is waited on.
async fn lives(
    config: &Path,
    show: &Show,
    told: &mut UnboundedReceiver<Tell>,
    mut adder: Adder,
) -> String {
    let said = |error: &dyn std::fmt::Display| error.to_string();
    let stopped = async {
        let first = read(config)?;
        let tunnel = Userspace::up(&first.state, first.tunnel.port).map_err(|e| said(&e))?;
        let host = Host::open(&first.state, tunnel.clone());
        let host = Arc::new(host.await.map_err(|e| said(&e))?);
        let serving = serve_inside(&host, &tunnel, first.tunnel.serve_port);
        let _serving = serving.await.map_err(|e| said(&e))?;
        loop {
            show(Shown::Phase(Phase::Starting));
            peer(config, (&tunnel, &host), show, told, &mut adder).await?;
        }
    };
    let stopped: Result<std::convert::Infallible, String> = stopped.await;
    match stopped {
        Err(why) => why,
    }
}

/// One life of the peer. It ends with why it stopped, or with nothing
/// when it is to be started again.
async fn peer(
    config: &Path,
    (tunnel, host): (&Userspace, &Arc<Host>),
    show: &Show,
    told: &mut UnboundedReceiver<Tell>,
    adder: &mut Adder,
) -> Result<(), String> {
    let closed = || "the window closed".to_owned();
    let read = read(config)?;
    let mut seats = Vec::new();
    if let Role::User {
        model, services, ..
    } = &read.role
    {
        seats.extend(model.iter().map(|name| (name.clone(), "model")));
        seats.extend(services.iter().map(|name| (name.clone(), "service")));
    }
    // a closed stderr is no reason for a peer to stop
    let say: Say = Arc::new(|line| drop(writeln!(std::io::stderr(), "geese: {line}")));
    let said = |error: &dyn std::fmt::Display| error.to_string();
    let peer = Peer::open(read, host.clone()).await.map_err(|e| said(&e))?;

    let door = peer.page().to_string();
    let connections = peer.connections().clone();
    let mut changes = connections.changes();
    let starting = peer.start(tunnel.clone(), Tempo::default(), say);
    tokio::pin!(starting);
    let mut running = loop {
        show(Shown::Phase(Phase::Connecting {
            door: door.clone(),
            seats: seated(&connections, &seats),
        }));
        tokio::select! {
            started = &mut starting => break started.map_err(|e| said(&e))?,
            _ = changes.changed() => {}
            tell = told.recv() => {
                let tell = tell.ok_or_else(closed)?;
                match adder.told(&tell).await {
                    Some(Ok(Told::Again)) => return Ok(()),
                    Some(Ok(Told::Show(found))) => show(found),
                    Some(Ok(Told::Nothing)) => {}
                    Some(Err(why)) => show(Shown::Refused(tell, why)),
                    None => {
                        let why = "your peer is not running yet: connect each peer first";
                        show(Shown::Refused(tell, why.to_owned()));
                    }
                }
            }
        }
    };
    let view = running
        .view()
        .cloned()
        .ok_or("the peer has nothing to show")?;

    let mut shown = None;
    let mut look = tokio::time::interval(LOOK);
    loop {
        tokio::select! {
            why = running.stopped() => return Err(said(&why)),
            _ = look.tick() => {}
            tell = told.recv() => {
                // the window has gone, and the peer goes with it
                let tell = tell.ok_or_else(closed)?;
                let done = match adder.told(&tell).await {
                    Some(done) => done,
                    None => act(&view, tell.clone()).await,
                };
                match done {
                    Ok(Told::Again) => return Ok(()),
                    Ok(Told::Show(found)) => show(found),
                    Ok(Told::Nothing) => {}
                    Err(why) => show(Shown::Refused(tell, why)),
                }
            }
        }
        let state = view.state().await;
        // the window is told only of what changed: one that is at
        // rest draws nothing
        if shown.as_ref() != Some(&state) {
            show(Shown::Phase(Phase::Running(Look::read(&state)?)));
            shown = Some(state);
        }
    }
}

fn seated(connections: &Connections, seats: &[(String, &'static str)]) -> Vec<Seat> {
    let seat = |(name, role): &(String, &'static str)| Seat {
        name: name.clone(),
        role,
        connected: matches!(connections.get(name), Ok(Some(_))),
    };
    seats.iter().map(seat).collect()
}

/// Do what the user did in the window, as the user. Answers with
/// anything found that the window is to show.
async fn act(view: &Dashboard, tell: Tell) -> Result<Told, String> {
    let said = |error: &dyn std::fmt::Display| error.to_string();
    let named = |call: Named| Ref {
        uri: call.uri,
        cid: call.cid,
    };
    match tell {
        Tell::Ask(words) => {
            if !view.thinks() {
                return Err(geese::dashboard::NO_MODEL.to_owned());
            }
            let asked = view.user().ask(&words).await;
            asked.map(|_| Told::Nothing).map_err(|e| said(&e))
        }
        Tell::Decide {
            service,
            call,
            approved,
        } => {
            let signed = view.decide(&service, &named(call), approved).await;
            signed.map(|_| Told::Nothing).map_err(|e| said(&e))
        }
        Tell::Rule {
            service,
            tool,
            mode,
        } => {
            let rules = ruled(&view.state().await, &service, &tool, mode)?;
            let signed = view.user().set_rules(&service, &rules).await;
            signed.map(|_| Told::Nothing).map_err(|e| said(&e))
        }
        // adding a service is done before the peer is asked anything
        Tell::Find(_) | Tell::Add(_) | Tell::Think { .. } => Ok(Told::Nothing),
        Tell::Walk(call) => {
            let trace = view.user().trace(&named(call.clone())).await;
            let trace = trace.map_err(|e| said(&e))?;
            Ok(Told::Show(Shown::Walked(call, walk(&trace))))
        }
    }
}

/// The rules for `service` as they stand in `state`, with `tool` set to
/// `mode`. Every tool the service offers is written with what is shown
/// for it, and a rule signed for a tool it no longer offers is kept, so
/// signing one change changes nothing else.
pub fn ruled(state: &Value, service: &str, tool: &str, mode: String) -> Result<Rules, String> {
    let services = state["services"].as_array().into_iter().flatten();
    let seen = services.into_iter().find(|seen| seen["name"] == service);
    let seen = seen.ok_or_else(|| format!("no service is called {service:?}"))?;
    let rule_of = |tool: &Value| {
        Some(ToolRule {
            name: tool["name"].as_str()?.to_owned(),
            mode: tool["mode"].as_str()?.to_owned(),
        })
    };
    let tools = seen["tools"].as_array().into_iter().flatten();
    let mut tools: Vec<ToolRule> = tools.filter_map(rule_of).collect();
    let Some(rule) = tools.iter_mut().find(|rule| rule.name == tool) else {
        return Err(format!("{service} offers no tool called {tool:?}"));
    };
    rule.mode = mode;
    // a tool that is blocked stays blocked if the service offers it again
    let signed = seen["rules"]["tools"].as_array().into_iter().flatten();
    let unlisted: Vec<ToolRule> = signed.filter_map(rule_of).collect();
    let listed = |rule: &ToolRule| tools.iter().any(|tool| tool.name == rule.name);
    let unlisted: Vec<ToolRule> = unlisted.into_iter().filter(|rule| !listed(rule)).collect();
    tools.extend(unlisted);
    // a tool the service offers later is asked about until the user
    // says otherwise
    let otherwise = seen["rules"]["otherwise"].as_str().unwrap_or(MODE_ASK);
    Ok(Rules {
        service: seen["did"].as_str().unwrap_or_default().to_owned(),
        tools,
        otherwise: otherwise.to_owned(),
        created_at: clock::now(),
    })
}

/// A checked trace as the window shows it: each record from the words
/// to the call, and the peer that signed it.
fn walk(trace: &Trace) -> Walk {
    let step = |what, by: &String, says: String| Step {
        what,
        by: by.clone(),
        says,
    };
    // the trace is the checked chain behind this call; of the rounds
    // before it, it holds how many there were
    let offered = format!(
        "{} tools offered, in round {} of asking",
        trace.request.tools.len(),
        trace.rounds
    );
    let proposed = trace.proposal.text.clone().unwrap_or_default();
    let proposed = format!("{} {proposed}", trace.proposal.model);
    let call = format!("{} {}", trace.call.name, trace.call.arguments);
    let steps = vec![
        step("You asked", &trace.user, trace.ask.text.clone()),
        step("The concierge asked the model", &trace.asker, offered),
        step(
            "The model proposed",
            &trace.model,
            proposed.trim().to_owned(),
        ),
        step(
            "The service offers the tool",
            &trace.service,
            trace.tool.name.clone(),
        ),
        step("The concierge wrote the call", &trace.concierge, call),
    ];
    Walk { steps }
}
