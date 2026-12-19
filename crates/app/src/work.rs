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
use geese::peer::{Peer, Say, Tempo};
use geese::records::Ref;
use geese::rules::{MODE_ASK, Rules, ToolRule};
use geese::serve::serve_inside;
use geese::userspace::Userspace;
use serde_json::Value;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::model::{Look, Named, Phase, Seat, Step, Walk};

/// What the window is told.
#[derive(Debug, Clone, PartialEq)]
pub enum Shown {
    /// How far the peer has got.
    Phase(Phase),
    /// Something the user did could not be done: what, and why.
    Refused(Tell, String),
    /// A call, walked back to the words it came from.
    Walked(Named, Walk),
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
}

/// How the window is told.
pub type Show = Arc<dyn Fn(Shown) + Send + Sync>;

/// How often the repos are looked at again for the window.
const LOOK: Duration = Duration::from_millis(500);

/// Run the peer the file `config` describes until the app ends. Why it
/// could not start, or stopped, is shown: a file that could not even be
/// named among them.
pub fn start(config: Result<PathBuf, String>, show: Show, told: UnboundedReceiver<Tell>) {
    let stopped = show.clone();
    let run = move || {
        // a runtime is made only for a peer there is to run
        let runtime = config.and_then(|config| {
            let runtime = tokio::runtime::Runtime::new();
            Ok((config, runtime.map_err(|error| error.to_string())?))
        });
        let why = match runtime {
            Ok((config, runtime)) => runtime.block_on(run(&config, &show, told)),
            Err(why) => why,
        };
        show(Shown::Phase(Phase::Stopped(why)));
    };
    if let Err(error) = std::thread::Builder::new()
        .name("geese-peer".to_owned())
        .spawn(run)
    {
        stopped(Shown::Phase(Phase::Stopped(error.to_string())));
    }
}

/// The peer's whole life. It answers only with why it ended.
async fn run(config: &Path, show: &Show, mut told: UnboundedReceiver<Tell>) -> String {
    let stopped = async {
        let read = Config::read(config).map_err(|error| error.to_string())?;
        let Role::User {
            model, services, ..
        } = &read.role
        else {
            return Err(format!(
                "{} describes a peer that is not the user's: this app is the user's peer",
                config.display()
            ));
        };
        let mut seats = vec![(model.clone(), "model")];
        seats.extend(services.iter().map(|name| (name.clone(), "service")));
        // a closed stderr is no reason for a peer to stop
        let say: Say = Arc::new(|line| drop(writeln!(std::io::stderr(), "geese: {line}")));
        let said = |error: &dyn std::fmt::Display| error.to_string();
        let tunnel = Userspace::up(&read.state, read.tunnel.port).map_err(|e| said(&e))?;
        let host = Host::open(&read.state, tunnel.clone());
        let host = Arc::new(host.await.map_err(|e| said(&e))?);
        let port = read.tunnel.serve_port;
        let peer = Peer::open(read, host.clone()).await.map_err(|e| said(&e))?;
        let _serving = serve_inside(&host, &tunnel, port)
            .await
            .map_err(|e| said(&e))?;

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
                tell = told.recv() => match tell {
                    Some(tell) => match act(&view, tell.clone()).await {
                        Ok(None) => {}
                        Ok(Some(found)) => show(found),
                        Err(why) => show(Shown::Refused(tell, why)),
                    },
                    // the window has gone, and the peer goes with it
                    None => return Err("the window closed".to_owned()),
                },
            }
            let state = view.state().await;
            // the window is told only of what changed: one that is at
            // rest draws nothing
            if shown.as_ref() != Some(&state) {
                show(Shown::Phase(Phase::Running(Look::read(&state)?)));
                shown = Some(state);
            }
        }
    };
    match stopped.await {
        Err(why) => why,
        Ok(()) => "the peer stopped".to_owned(),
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
async fn act(view: &Dashboard, tell: Tell) -> Result<Option<Shown>, String> {
    let said = |error: &dyn std::fmt::Display| error.to_string();
    let named = |call: Named| Ref {
        uri: call.uri,
        cid: call.cid,
    };
    match tell {
        Tell::Ask(words) => {
            let asked = view.user().ask(&words).await;
            asked.map(|_| None).map_err(|e| said(&e))
        }
        Tell::Decide {
            service,
            call,
            approved,
        } => {
            let signed = view.decide(&service, &named(call), approved).await;
            signed.map(|_| None).map_err(|e| said(&e))
        }
        Tell::Rule {
            service,
            tool,
            mode,
        } => {
            let rules = ruled(&view.state().await, &service, &tool, mode)?;
            let signed = view.user().set_rules(&service, &rules).await;
            signed.map(|_| None).map_err(|e| said(&e))
        }
        Tell::Walk(call) => {
            let trace = view.user().trace(&named(call.clone())).await;
            let trace = trace.map_err(|e| said(&e))?;
            Ok(Some(Shown::Walked(call, walk(&trace))))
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
