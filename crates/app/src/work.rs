//! The peer itself, on a thread of its own beside the window's.
//!
//! The window is told of each change in what it shows, and tells the
//! peer what the user did. Nothing here draws, and nothing in the
//! window signs.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use geese::config::{Config, Role};
use geese::connect::Connections;
use geese::dashboard::Dashboard;
use geese::host::Host;
use geese::peer::{Peer, Say, Tempo};
use geese::records::Ref;
use geese::serve::serve_inside;
use geese::userspace::Userspace;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::model::{Look, Named, Phase, Seat};

/// What the window is told.
#[derive(Debug, Clone, PartialEq)]
pub enum Shown {
    /// How far the peer has got.
    Phase(Phase),
    /// Something the user did could not be done: what, and why.
    Refused(Tell, String),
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
                    Some(tell) => {
                        if let Err(why) = act(&view, tell.clone()).await {
                            show(Shown::Refused(tell, why));
                        }
                    }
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

/// Do what the user did in the window, as the user.
async fn act(view: &Dashboard, tell: Tell) -> Result<(), String> {
    match tell {
        Tell::Ask(words) => {
            let asked = view.user().ask(&words).await;
            asked.map(drop).map_err(|error| error.to_string())
        }
        Tell::Decide {
            service,
            call,
            approved,
        } => {
            let call = Ref {
                uri: call.uri,
                cid: call.cid,
            };
            let signed = view.decide(&service, &call, approved).await;
            signed.map(drop).map_err(|error| error.to_string())
        }
    }
}
