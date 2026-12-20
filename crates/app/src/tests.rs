//! The window with no peer behind it, driven as a user drives it, and
//! the peer's thread when it cannot start.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a test fails by panicking"
)]

use std::sync::{Arc, mpsc as std_mpsc};
use std::time::Duration;

use geese::config::Config;
use geese::host::Host;
use geese::peer::{Peer, Tempo};
use geese::serve::serve_inside;
use geese::userspace::Userspace;
use rune::{Env, Ime, Runtime};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use crate::add;
use crate::model::{self, Look, Named, Phase, Seat};
use crate::view::{State, view};
use crate::work::{self, Show, Shown, Tell};

fn window(phase: Phase) -> (Runtime<State>, UnboundedReceiver<Tell>) {
    let (tell, told) = mpsc::unbounded_channel();
    let mut state = State::new(tell);
    state.show(Shown::Phase(phase));
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    // the size the app opens at: what is below the fold is scrolled to
    let mut window = Runtime::new(state, view, (520.0, 720.0), env);
    window.set_wheel_glide(false);
    window.frame(0.0);
    (window, told)
}

fn press(window: &mut Runtime<State>, key: &str) {
    let at = |window: &Runtime<State>| window.find(key).unwrap_or_else(|| panic!("no {key}"));
    for _ in 0..8 {
        let (_, y) = at(window);
        if (0.0..700.0).contains(&y) {
            break;
        }
        window.wheel(260.0, 400.0, 400.0 - y);
        window.frame(1.0 / 60.0);
    }
    let (x, y) = at(window);
    assert!((0.0..720.0).contains(&y), "{key} cannot be scrolled to");
    window.pointer_down(x, y);
    window.pointer_up(x, y);
    window.frame(1.0 / 60.0);
}

#[test]
fn a_peer_not_yet_connected_is_connected_at_the_door_in_a_browser() {
    let seat = |name: &str, role, connected| Seat {
        name: name.to_owned(),
        role,
        connected,
    };
    let (mut window, _told) = window(Phase::Connecting {
        door: "127.0.0.1:8100".to_owned(),
        seats: vec![
            seat("thinker", "model", true),
            seat("clock", "service", false),
        ],
    });
    assert!(window.find("seat-thinker").is_some());
    assert!(window.find("connect-thinker").is_none());
    press(&mut window, "connect-clock");
    assert_eq!(
        window.take_url_requests(),
        ["http://127.0.0.1:8100/connect/clock"]
    );
}

#[test]
fn what_is_typed_is_asked_once_and_nothing_is_not_asked() {
    let (mut window, mut told) = window(Phase::Running(Look::default()));
    press(&mut window, "ask");
    assert!(told.try_recv().is_err());

    press(&mut window, "words");
    window.ime(Ime::Commit("  what time is it?  ".into()));
    window.frame(1.0 / 60.0);
    press(&mut window, "ask");
    assert_eq!(
        told.try_recv().unwrap(),
        Tell::Ask("what time is it?".to_owned())
    );
    assert!(window.state.words.text.is_empty());
    assert!(told.try_recv().is_err());

    // words the peer would not take come back to be mended, unless
    // something else has been typed since
    let asked = || Tell::Ask("what time is it?".to_owned());
    window
        .state
        .show(Shown::Refused(asked(), "too long".to_owned()));
    assert_eq!(window.state.words.text, "what time is it?");
    window
        .state
        .show(Shown::Refused(asked(), "too long".to_owned()));
    assert_eq!(window.state.words.text, "what time is it?");
    // and words a stopped peer never got are still in the field
    drop(told);
    window.invalidate();
    window.frame(1.0 / 60.0);
    press(&mut window, "ask");
    assert_eq!(window.state.words.text, "what time is it?");
}

#[test]
fn a_call_that_waits_is_answered_by_its_exact_address_and_hash() {
    let (mut window, mut told) = window(model::sample());
    let call = Named {
        uri: "at://did:key:zUser/com.example.call/bafyWaits".to_owned(),
        cid: "bafyWaits".to_owned(),
    };
    let decided = |approved| Tell::Decide {
        service: "clock".to_owned(),
        call: call.clone(),
        approved,
    };
    press(&mut window, "approve-b-bafyWaits-bafyWaits");
    assert_eq!(told.try_recv().unwrap(), decided(true));
    // one answer is enough: there is nothing to press until the peer
    // shows it signed, or says it could not be
    assert!(window.find("answered-b-bafyWaits-bafyWaits").is_some());
    assert!(window.find("approve-b-bafyWaits-bafyWaits").is_none());
    assert!(window.find("deny-b-bafyWaits-bafyWaits").is_none());
    let refused = Shown::Refused(decided(true), "it could not be signed".to_owned());
    window.state.show(refused);
    window.invalidate();
    window.frame(1.0 / 60.0);
    press(&mut window, "deny-b-bafyWaits-bafyWaits");
    assert_eq!(told.try_recv().unwrap(), decided(false));
    // a look taken before the answer was signed does not bring the
    // buttons back, and one taken after has no call waiting
    window.state.show(Shown::Phase(model::sample()));
    window.invalidate();
    window.frame(1.0 / 60.0);
    assert!(window.find("deny-b-bafyWaits-bafyWaits").is_none());
    window
        .state
        .show(Shown::Phase(Phase::Running(Look::default())));
    window.state.show(Shown::Phase(model::sample()));
    window.invalidate();
    window.frame(1.0 / 60.0);
    assert!(window.find("deny-b-bafyWaits-bafyWaits").is_some());
    // a call that does not wait has no answer to give
    assert!(window.find("call-a-bafyDone-bafyDone").is_some());
    assert!(window.find("approve-a-bafyDone-bafyDone").is_none());
    assert!(window.find("answer-a").is_some());
    assert!(window.find("answer-b").is_none());
}

#[test]
fn what_a_service_may_do_is_said_tool_by_tool_and_a_call_is_walked_back() {
    let (mut window, mut told) = window(model::sample());
    assert!(window.find("service-clock").is_none());
    press(&mut window, "tab-services");
    assert!(window.find("ask-b").is_none());
    // the second tool the service offers, by its place
    press(&mut window, "mode-clock-1-allow");
    let rule = Tell::Rule {
        service: "clock".to_owned(),
        tool: "set_alarm".to_owned(),
        mode: "allow".to_owned(),
    };
    assert_eq!(told.try_recv().unwrap(), rule);

    // what its server needs is typed on its own page, opened from here
    assert!(window.find("needs-clock").is_some());
    press(&mut window, "login-clock");
    assert_eq!(window.take_url_requests(), ["http://127.0.0.1:8102/"]);
    let mut quiet = model::sample();
    if let Phase::Running(look) = &mut quiet {
        look.services[0].status = None;
    }
    window.state.show(Shown::Phase(quiet));
    window.invalidate();
    window.frame(1.0 / 60.0);
    assert!(window.find("login-clock").is_none() && window.find("needs-clock").is_none());

    press(&mut window, "tab-asks");
    let (call, walk) = model::sample_walk();
    press(&mut window, "walk-b-bafyWaits-bafyWaits");
    assert_eq!(told.try_recv().unwrap(), Tell::Walk(call.clone()));
    assert!(window.find("walked-b-bafyWaits-bafyWaits").is_none());
    window.state.show(Shown::Walked(call, walk));
    window.invalidate();
    window.frame(1.0 / 60.0);
    assert!(window.find("walked-b-bafyWaits-bafyWaits").is_some());
    assert!(window.find("walked-a-bafyDone-bafyDone").is_none());
    // pressed again, the way back is put away and the peer is not asked
    press(&mut window, "walk-b-bafyWaits-bafyWaits");
    assert!(window.find("walked-b-bafyWaits-bafyWaits").is_none());
    assert!(told.try_recv().is_err());
}

#[test]
fn one_tool_is_ruled_and_every_other_is_signed_as_it_stood() {
    let state = serde_json::json!({ "services": [{
        "name": "clock",
        "did": "did:key:zClock",
        "rules": { "otherwise": "block", "tools": [
            { "name": "set", "mode": "block" },
            { "name": "gone", "mode": "block" },
        ] },
        "tools": [{ "name": "now", "mode": "ask" }, { "name": "set", "mode": "block" }],
    }] });
    let rules = work::ruled(&state, "clock", "set", "allow".to_owned()).unwrap();
    let modes: Vec<_> = rules.tools.iter().map(|rule| rule.mode.as_str()).collect();
    assert_eq!(
        (rules.service.as_str(), modes),
        ("did:key:zClock", vec!["ask", "allow", "block"])
    );
    // a tool the service no longer offers keeps the rule signed for it
    assert_eq!(rules.tools[2].name, "gone");
    assert_eq!(rules.otherwise, "block");
    // a service with no rules yet asks about a tool it offers later
    let mut unruled = state.clone();
    unruled["services"][0]["rules"] = serde_json::Value::Null;
    let rules = work::ruled(&unruled, "clock", "now", "block".to_owned()).unwrap();
    assert_eq!(rules.otherwise, "ask");
    // what a service says of a tool is its own to write, and is never
    // what stops the window
    let odd = serde_json::json!({ "asks": [], "services": [{
        "name": "clock",
        "trouble": null,
        "tools": [{ "name": "now", "description": { "en": "The time." }, "mode": "ask" }],
    }] });
    assert_eq!(
        Look::read(&odd).unwrap().services[0].tools[0].description,
        None
    );
    let (mut none, _told) = window(Phase::Running(Look::default()));
    press(&mut none, "tab-services");
    assert!(none.find("list").is_some());
    for (service, tool) in [("clock", "wind"), ("radio", "now")] {
        assert!(work::ruled(&state, service, tool, "ask".to_owned()).is_err());
    }
}

#[test]
fn what_could_not_be_done_is_said_until_something_can() {
    let (mut window, told) = window(model::sample());
    assert!(window.find("refused").is_none());
    window.state.show(Shown::Refused(
        Tell::Ask(String::new()),
        "no such call".to_owned(),
    ));
    window.invalidate();
    window.frame(1.0 / 60.0);
    assert!(window.find("refused").is_some());
    press(&mut window, "ask");
    assert!(window.state.refused.is_some());
    press(&mut window, "words");
    window.ime(Ime::Commit("again".into()));
    window.frame(1.0 / 60.0);
    press(&mut window, "ask");
    assert!(window.state.refused.is_none());

    // the peer has gone: the window says so and does not pretend
    drop(told);
    press(&mut window, "deny-b-bafyWaits-bafyWaits");
    assert_eq!(
        window.state.refused.as_deref(),
        Some("the peer has stopped")
    );
}

#[test]
fn a_peer_that_stopped_says_why_and_a_look_that_is_not_one_is_an_error() {
    let (window, _told) = window(Phase::Stopped("no such file".to_owned()));
    assert!(window.find("stopped").is_some());
    assert!(window.find("ask").is_none());
    assert!(Look::read(&serde_json::json!({ "asks": 1 })).is_err());
}

/// The last phase the peer's thread shows for the config `written`.
fn stopped_with(written: Option<&str>) -> String {
    let folder = tempfile::tempdir().unwrap();
    let config = folder.path().join("me.toml");
    if let Some(written) = written {
        let state = folder.path().join("state");
        let written = written.replace("STATE", &state.to_string_lossy());
        std::fs::write(&config, written).unwrap();
    }
    let (shown, showing) = std_mpsc::channel();
    let show: Show = Arc::new(move |said| drop(shown.send(said)));
    let (_tell, told) = mpsc::unbounded_channel();
    work::start(Ok(config), show, told);
    loop {
        match showing.recv_timeout(Duration::from_secs(30)).unwrap() {
            Shown::Phase(Phase::Starting) => {}
            Shown::Phase(Phase::Stopped(why)) => return why,
            other => panic!("{other:?}"),
        }
    }
}

/// A registry that knows one server, `com.example/clock`, as a package
/// from PyPI. Answers with its address.
async fn registry(package: &str, version: &str, typed: &[&str]) -> String {
    let typed: Vec<_> = typed
        .iter()
        .map(|name| serde_json::json!({ "name": name, "isSecret": true }))
        .collect();
    let server = serde_json::json!({ "server": {
        "name": "com.example/Clock",
        "description": "Tells the time.",
        "packages": [{
            "registryType": "pypi",
            "identifier": package,
            "version": version,
            "transport": { "type": "stdio" },
            "environmentVariables": typed,
        }],
    } });
    let answer = move || async move { server.to_string() };
    let route = "/v0/servers/com.example%2Fclock/versions/latest";
    let routes = axum::Router::new().route(route, axum::routing::get(answer));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, routes).await });
    at
}

/// The config of a user's peer that names a model and no service, with
/// its state under `folder`.
fn alone(folder: &std::path::Path) -> String {
    let free = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    // a door at a port of its own, as an operator writes it: the peer
    // started again has to be able to open it again
    let door = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let door = door.local_addr().unwrap().port();
    format!(
        "name = \"me\"\nrole = \"user\"\nstate = {:?}\n\n[tunnel]\ninterface = \"wg0\"\n\
         port = {}\nserve_port = 2583\n\n[peers]\nmodel = \"model\"\n\n[pages]\n\
         model = \"http://127.0.0.1:8101/\"\n\n[dashboard]\nlisten = \"127.0.0.1:{door}\"\n\
         archive = {:?}\n",
        folder.join("state"),
        free.local_addr().unwrap().port(),
        folder.join("archive"),
    )
}

/// A Docker that keeps what it is told to make, in place of making it:
/// every program run, and what is there by kind and name. It fails to
/// start a container when `broken`, having made it, and cannot take a
/// network away when `stuck`.
#[derive(Default)]
struct Docker {
    ran: Vec<Vec<String>>,
    there: std::collections::BTreeSet<(String, String)>,
    broken: bool,
    stuck: bool,
}

impl Docker {
    fn run(&mut self, argv: &[String]) -> Result<(), String> {
        self.ran.push(argv.to_vec());
        let words: Vec<&str> = argv.iter().map(String::as_str).collect();
        let named = |kind: &str, name: &str| (kind.to_owned(), name.to_owned());
        match words[1..] {
            [kind, "inspect", name] => {
                if !self.there.contains(&named(kind, name)) {
                    return Err(format!("no such {kind}"));
                }
            }
            ["network", "create", name] => drop(self.there.insert(named("network", name))),
            ["run", _, "--name", name, ..] => {
                self.there.insert(named("container", name));
                self.there.insert(named("volume", name));
                if self.broken {
                    return Err("no such image".to_owned());
                }
            }
            ["rm", "--force", name] => drop(self.there.remove(&named("container", name))),
            ["network", "rm", _] if self.stuck => return Err("the network is in use".to_owned()),
            [kind, "rm", name] => drop(self.there.remove(&named(kind, name))),
            _ => return Err(format!("not a thing this Docker does: {words:?}")),
        }
        Ok(())
    }

    /// The programs run that were not looking to see what is there.
    fn did(&self) -> Vec<String> {
        let did = self.ran.iter().filter(|argv| argv[2] != "inspect");
        did.map(|argv| argv[1..3].join(" ")).collect()
    }
}

fn docker() -> (Arc<std::sync::Mutex<Docker>>, add::Run) {
    let docker = Arc::new(std::sync::Mutex::new(Docker::default()));
    let run = docker.clone();
    (docker, Arc::new(move |argv| run.lock().unwrap().run(argv)))
}

const SETTINGS: &str = "docker = \"podman\"\n\n[images]\nnode = \"example/standin:node\"\n\
                        python = \"example/standin:python\"\n";

#[tokio::test(flavor = "multi_thread")]
async fn a_service_is_found_shown_and_started_and_the_peer_comes_back_naming_it() {
    let folder = tempfile::tempdir().unwrap();
    let config = folder.path().join("me.toml");
    let mine = alone(folder.path());
    std::fs::write(&config, &mine).unwrap();
    // every program the app runs, in place of running it
    let (ran, run) = docker();
    let (shown, mut showing) = mpsc::unbounded_channel();
    let show: Show = Arc::new(move |said| drop(shown.send(said)));
    let (tell, told) = mpsc::unbounded_channel();
    work::start_with(Ok(config.clone()), show, told, run, Duration::ZERO);
    let seats = |said: Shown| match said {
        Shown::Phase(Phase::Connecting { seats, .. }) => seats,
        other => panic!("{other:?}"),
    };
    let connecting = |said: &Shown| matches!(said, Shown::Phase(Phase::Connecting { .. }));
    assert_eq!(
        seats(until(&mut showing, "the door", &connecting).await).len(),
        1
    );

    // with nothing said of where to look, that is what is said
    let find = || Tell::Find("com.example/clock".to_owned());
    let refused = |said: &Shown| matches!(said, Shown::Refused(..));
    tell.send(find()).unwrap();
    let Shown::Refused(_, why) = until(&mut showing, "a refusal", &refused).await else {
        unreachable!()
    };
    assert!(
        why.contains("app.toml") && why.contains("registry ="),
        "{why}"
    );
    tell.send(Tell::Add("clock".to_owned())).unwrap();
    let Shown::Refused(_, why) = until(&mut showing, "a refusal", &refused).await else {
        unreachable!()
    };
    assert_eq!(why, "look a server up first");
    // and a peer that is not running yet is not asked anything
    tell.send(Tell::Ask("hello".to_owned())).unwrap();
    until(&mut showing, "a refusal", &refused).await;

    let at = registry("clock-mcp", "1.4.0", &["CLOCK_TOKEN"]).await;
    let settings = format!("registry = {at:?}\n{SETTINGS}");
    std::fs::write(folder.path().join("app.toml"), settings).unwrap();
    tell.send(find()).unwrap();
    let found = |said: &Shown| matches!(said, Shown::Found(_));
    let Shown::Found(offer) = until(&mut showing, "the server", &found).await else {
        unreachable!()
    };
    assert_eq!(offer.name, "com.example/Clock 1.4.0");
    assert_eq!(offer.command, "uvx clock-mcp==1.4.0");
    assert_eq!(offer.image, "example/standin:python");
    assert_eq!(
        (offer.typed, offer.called.as_str()),
        (vec!["CLOCK_TOKEN".to_owned()], "clock")
    );

    // a name that is no peer's is refused, and nothing is started
    tell.send(Tell::Add("My Clock".to_owned())).unwrap();
    until(&mut showing, "a refusal", &refused).await;
    assert!(ran.lock().unwrap().ran.is_empty());

    tell.send(Tell::Add(offer.called)).unwrap();
    let named = |said: &Shown| matches!(said, Shown::Phase(Phase::Connecting { seats, .. }) if seats.len() == 2);
    let seats = seats(until(&mut showing, "the peer to come back", &named).await);
    assert_eq!(
        (seats[1].name.as_str(), seats[1].role, seats[1].connected),
        ("clock", "service", false)
    );

    // its network, then its container: on loopback, with one privilege
    // nothing of its name was there; then its network, then its container
    assert_eq!(
        ran.lock().unwrap().did(),
        ["network create", "run --detach"]
    );
    let ran: Vec<_> = ran
        .lock()
        .unwrap()
        .ran
        .clone()
        .into_iter()
        .skip(3)
        .collect();
    assert_eq!(ran[0], ["podman", "network", "create", "geese-clock"]);
    let started = ran[1].join(" ");
    assert!(started.starts_with("podman run --detach --name geese-clock --network geese-clock"));
    assert!(
        started.contains("--cap-drop ALL --cap-add NET_ADMIN"),
        "{started}"
    );
    assert!(started.ends_with(" example/standin:python"), "{started}");
    let published: Vec<_> = ran[1]
        .iter()
        .filter(|part| part.contains(":8080") || part.ends_with("/udp"))
        .collect();
    assert!(published.iter().all(|part| part.starts_with("127.0.0.1:")) && published.len() == 2);
    // what its container reads is a whole service peer's config, with the
    // credential's name and never a value
    let written = std::fs::read_to_string(folder.path().join("services/clock.toml")).unwrap();
    let Config {
        role: geese::config::Role::Service { login, server, .. },
        ..
    } = Config::parse(&written).unwrap()
    else {
        panic!("{written}")
    };
    assert_eq!(server.command, ["uvx", "clock-mcp==1.4.0"]);
    assert_eq!(login.unwrap().secrets, ["CLOCK_TOKEN"]);
    // and the user's own file is as it was written
    assert_eq!(std::fs::read_to_string(&config).unwrap(), mine);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_model_is_typed_and_started_and_the_peer_comes_back_naming_it() {
    let folder = tempfile::tempdir().unwrap();
    let config = folder.path().join("me.toml");
    crate::first(&config, &folder.path().join("kept")).unwrap();
    let app = folder.path().join("app.toml");
    std::fs::write(&app, format!("registry = \"\"\n{SETTINGS}")).unwrap();
    let (ran, run) = docker();
    let (shown, mut showing) = mpsc::unbounded_channel();
    let show: Show = Arc::new(move |said| drop(shown.send(said)));
    let (tell, told) = mpsc::unbounded_channel();
    work::start_with(Ok(config.clone()), show, told, run, Duration::ZERO);
    let running = |said: &Shown| matches!(said, Shown::Phase(Phase::Running(_)));
    until(&mut showing, "the peer", &running).await;

    let think = |called: &str, patience: &str| Tell::Think {
        called: called.to_owned(),
        endpoint: "http://host.docker.internal:8000/v1".to_owned(),
        model: "small".to_owned(),
        patience: patience.to_owned(),
    };
    let refused = |said: &Shown| matches!(said, Shown::Refused(..));
    let mut why = async |tell_it: Tell| {
        tell.send(tell_it).unwrap();
        match until(&mut showing, "a refusal", &refused).await {
            Shown::Refused(_, why) => why,
            _ => unreachable!(),
        }
    };
    // what cannot be a peer is said, and nothing is started for it
    assert!(
        why(think("thinker", "soon"))
            .await
            .contains("number of seconds")
    );
    assert!(
        why(think("thinker", "300"))
            .await
            .contains("[images] model")
    );
    std::fs::write(
        &app,
        format!("registry = \"\"\n{SETTINGS}model = \"example/standin\"\n"),
    )
    .unwrap();
    assert!(why(think("My Model", "300")).await.contains("not a name"));
    assert!(
        why(think("thinker", "0"))
            .await
            .contains("number of seconds")
    );
    let unnamed = Tell::Think {
        called: "thinker".to_owned(),
        endpoint: String::new(),
        model: String::new(),
        patience: "300".to_owned(),
    };
    assert!(why(unnamed).await.contains("not an http or https address"));
    assert!(ran.lock().unwrap().ran.is_empty());

    tell.send(think("thinker", "300")).unwrap();
    let named = |said: &Shown| matches!(said, Shown::Phase(Phase::Connecting { .. }));
    let Shown::Phase(Phase::Connecting { seats, .. }) =
        until(&mut showing, "the peer to come back", &named).await
    else {
        unreachable!()
    };
    assert_eq!(
        (seats[0].name.as_str(), seats[0].role),
        ("thinker", "model")
    );
    // its container is a service's, but for the image and a name for
    // this machine, where the model's API may be
    let started = ran.lock().unwrap().ran.last().unwrap().join(" ");
    assert!(
        started.contains("--cap-drop ALL --cap-add NET_ADMIN"),
        "{started}"
    );
    assert!(
        started.ends_with("--add-host host.docker.internal:host-gateway example/standin"),
        "{started}"
    );
    let written = std::fs::read_to_string(folder.path().join("services/thinker.toml")).unwrap();
    let Config {
        role: geese::config::Role::Model { model, .. },
        ..
    } = Config::parse(&written).unwrap()
    else {
        panic!("{written}")
    };
    let geese::config::ModelConfig::OpenAi {
        endpoint,
        name,
        patience,
        ..
    } = model
    else {
        panic!("{model:?}")
    };
    assert_eq!(endpoint, "http://host.docker.internal:8000/v1");
    assert_eq!(
        (name.as_str(), patience),
        ("small", Duration::from_secs(300))
    );
    // one model is used for now: a second is said, not picked between
    std::fs::write(folder.path().join("services/other.toml"), written).unwrap();
    let said = add::merged(&config).unwrap_err();
    assert!(
        said.contains("more than one model") && said.contains("other, thinker"),
        "{said}"
    );
}

#[test]
fn a_model_is_added_from_the_window_once() {
    let (mut window, mut told) = window(Phase::Running(Look::default()));
    for (key, typed) in [
        ("model-called", " thinker "),
        ("model-endpoint", "http://host.docker.internal:8000/v1"),
        ("model-name", "small"),
        ("model-patience", "300"),
    ] {
        press(&mut window, key);
        window.ime(Ime::Commit(typed.into()));
        window.frame(1.0 / 60.0);
    }
    press(&mut window, "model-add");
    let think = |called: &str| Tell::Think {
        called: called.to_owned(),
        endpoint: "http://host.docker.internal:8000/v1".to_owned(),
        model: "small".to_owned(),
        patience: "300".to_owned(),
    };
    assert_eq!(told.try_recv().unwrap(), think("thinker"));
    // one press starts one container, and a refusal gives the form back
    assert!(window.find("model-adding").is_some() && window.find("model-add").is_none());
    let refused = Shown::Refused(think("thinker"), "no such image".to_owned());
    window.state.show(refused);
    window.invalidate();
    window.frame(1.0 / 60.0);
    assert_eq!(window.state.thinking.name.text, "small");
    // a model with no name is not started, and the form stays
    window.state.thinking.called = rune::TextEdit::new(" ");
    press(&mut window, "model-add");
    assert!(told.try_recv().is_err() && window.find("model-add").is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_service_whose_page_never_answers_is_taken_away_again() {
    let folder = tempfile::tempdir().unwrap();
    let config = folder.path().join("me.toml");
    std::fs::write(&config, alone(folder.path())).unwrap();
    let at = registry("clock-mcp", "1.4.0", &[]).await;
    let settings = format!("registry = {at:?}\n{SETTINGS}");
    std::fs::write(folder.path().join("app.toml"), settings).unwrap();
    let (ran, run) = docker();
    let (shown, mut showing) = mpsc::unbounded_channel();
    let show: Show = Arc::new(move |said| drop(shown.send(said)));
    let (tell, told) = mpsc::unbounded_channel();
    work::start_with(Ok(config), show, told, run, Duration::from_millis(300));
    tell.send(Tell::Find("com.example/clock".to_owned()))
        .unwrap();
    until(&mut showing, "the server", &|said| {
        matches!(said, Shown::Found(_))
    })
    .await;
    tell.send(Tell::Add("clock".to_owned())).unwrap();
    let refused = |said: &Shown| matches!(said, Shown::Refused(..));
    let Shown::Refused(_, why) = until(&mut showing, "a refusal", &refused).await else {
        unreachable!()
    };
    assert!(why.contains("its page did not answer"), "{why}");
    // started, then taken away: container, its state, network and file
    let ran = ran.lock().unwrap();
    let all = [
        "network create",
        "run --detach",
        "rm --force",
        "volume rm",
        "network rm",
    ];
    assert_eq!(ran.did(), all);
    assert!(ran.there.is_empty());
    assert!(!folder.path().join("services/clock.toml").exists());
}

#[test]
fn a_service_that_cannot_be_started_leaves_nothing_behind() {
    let folder = tempfile::tempdir().unwrap();
    let config = folder.path().join("me.toml");
    std::fs::write(&config, alone(folder.path())).unwrap();
    assert!(
        add::Settings::read(&config)
            .unwrap_err()
            .contains("cannot be read")
    );
    std::fs::write(folder.path().join("app.toml"), SETTINGS).unwrap();
    assert!(
        add::Settings::read(&config)
            .unwrap_err()
            .contains("missing field `registry`")
    );
    let settings = format!("registry = \"https://registry.example.com\"\n{SETTINGS}");
    std::fs::write(
        folder.path().join("app.toml"),
        settings.replace("docker = \"podman\"\n", ""),
    )
    .unwrap();
    let settings = add::Settings::read(&config).unwrap();
    assert_eq!(settings.docker, "docker");

    let found = geese::registry::Found {
        name: "com.example/clock".to_owned(),
        version: "1.4.0".to_owned(),
        description: String::new(),
        runtime: geese::registry::Runtime::Node,
        command: vec!["npx".to_owned(), "-y".to_owned(), "clock@1.4.0".to_owned()],
        environment: [("ZONE".to_owned(), "a \"quoted\" value".to_owned())].into(),
        typed: Vec::new(),
    };
    let planned = add::planned(
        &config,
        &settings,
        add::What::Service(&found),
        "clock",
        (18200, 18201),
    )
    .unwrap();
    assert!(planned.start[1].last().unwrap() == "example/standin:node");
    // something of that name is in Docker already, and is not this
    // service's: nothing is made, and nothing is taken away
    let (theirs, run) = docker();
    let other = ("volume".to_owned(), "geese-clock".to_owned());
    theirs.lock().unwrap().there.insert(other.clone());
    let said = add::add(&config, &planned, &run).unwrap_err();
    assert!(
        said.contains("a volume called geese-clock already"),
        "{said}"
    );
    assert!(theirs.lock().unwrap().did().is_empty() && !planned.file.exists());
    assert!(theirs.lock().unwrap().there.contains(&other));

    // the container fails to start, having been made: it, its state, its
    // network and its file are gone
    let (broken, failing) = docker();
    broken.lock().unwrap().broken = true;
    let said = add::add(&config, &planned, &failing).unwrap_err();
    assert_eq!(said, "no such image");
    assert!(broken.lock().unwrap().there.is_empty() && !planned.file.exists());
    assert!(!add::merged(&config).unwrap().contains("clock"));
    // and what could not be taken away is said, never passed over
    broken.lock().unwrap().stuck = true;
    let said = add::add(&config, &planned, &failing).unwrap_err();
    assert!(said.ends_with("Not all of it could be taken away again: the network is in use"));
    assert_eq!(broken.lock().unwrap().there.len(), 1);

    // started, it is named in this peer's config with its page
    let (_made, run) = docker();
    add::add(&config, &planned, &run).unwrap();
    let merged = add::merged(&config).unwrap();
    let read = Config::parse(&merged).unwrap();
    let geese::config::Role::User {
        services, pages, ..
    } = &read.role
    else {
        panic!("{merged}")
    };
    assert_eq!(services, &["clock"]);
    assert_eq!(pages["clock"], "http://127.0.0.1:18200/");
    // one that is there is never written over, and nothing is run for it
    let (again, run) = docker();
    let said = add::add(&config, &planned, &run).unwrap_err();
    assert!(said.contains("clock.toml"), "{said}");
    assert!(planned.file.exists() && again.lock().unwrap().did().is_empty());
    // and a folder of services that cannot be read is not an empty one
    let folder_of = planned.file.parent().unwrap();
    std::fs::rename(folder_of, folder.path().join("aside")).unwrap();
    std::fs::write(folder_of, "not a folder").unwrap();
    assert!(add::merged(&config).unwrap_err().contains("cannot be read"));
    std::fs::remove_file(folder_of).unwrap();
    std::fs::rename(folder.path().join("aside"), folder_of).unwrap();
    // nor is one the user's own file names already
    let model = add::planned(
        &config,
        &settings,
        add::What::Service(&found),
        "model",
        (18202, 18203),
    )
    .unwrap();
    let said = add::add(&config, &model, &run).unwrap_err();
    assert!(said.contains("twice"), "{said}");
    assert!(!model.file.exists());
    assert!(add::program(&["false".to_owned()]).is_err() && add::program(&[]).is_err());
    assert!(add::program(&["true".to_owned()]).is_ok());
}

#[test]
fn a_server_is_looked_up_and_started_from_the_window_once() {
    let (mut window, mut told) = window(model::sample());
    press(&mut window, "tab-services");
    press(&mut window, "find");
    assert!(told.try_recv().is_err());
    press(&mut window, "find-name");
    window.ime(Ime::Commit(" com.example/clock ".into()));
    window.frame(1.0 / 60.0);
    press(&mut window, "find");
    assert_eq!(
        told.try_recv().unwrap(),
        Tell::Find("com.example/clock".to_owned())
    );
    assert!(window.find("add-start").is_none());

    window.state.show(Shown::Found(model::sample_offer()));
    window.invalidate();
    window.frame(1.0 / 60.0);
    assert!(window.find("offer").is_some());
    assert_eq!(window.state.called.text, "clock");
    press(&mut window, "add-start");
    assert_eq!(told.try_recv().unwrap(), Tell::Add("clock".to_owned()));
    // one press starts one container
    assert!(window.find("adding").is_some());
    assert!(window.find("add-start").is_none());
    // nothing else is looked up while one is being started
    press(&mut window, "find");
    assert!(told.try_recv().is_err());
    // it could not be started: the form is there to try again
    let refused = Shown::Refused(Tell::Add("clock".to_owned()), "no such image".to_owned());
    window.state.show(refused);
    window.invalidate();
    window.frame(1.0 / 60.0);
    // looking another up puts away what was found before
    press(&mut window, "find");
    assert_eq!(
        told.try_recv().unwrap(),
        Tell::Find("com.example/clock".to_owned())
    );
    assert!(window.find("offer").is_none() && window.find("add-start").is_none());
    window.state.show(Shown::Found(model::sample_offer()));
    window.invalidate();
    window.frame(1.0 / 60.0);
    press(&mut window, "add-start");
    assert_eq!(told.try_recv().unwrap(), Tell::Add("clock".to_owned()));
    // started, the peer comes back and the form is done with
    let seat = Seat {
        name: "clock".to_owned(),
        role: "service",
        connected: false,
    };
    let door = "127.0.0.1:8100".to_owned();
    window.state.show(Shown::Phase(Phase::Connecting {
        door,
        seats: vec![seat],
    }));
    window.invalidate();
    window.frame(1.0 / 60.0);
    assert!(window.find("connect-clock").is_some());
    assert!(window.find("add").is_some());
    assert!(window.find("offer").is_none());
    assert!(window.state.find.text.is_empty());
}

#[test]
fn the_config_is_the_one_named_or_the_apps_own_and_never_one_lying_about() {
    let named = Some("/etc/geese/me.toml".into());
    let folder = Some("/home/user/.config/geese".into());
    let config = crate::config(named, folder.clone()).unwrap();
    assert_eq!(config.to_str(), Some("/etc/geese/me.toml"));
    // unset, or set to nothing
    for named in [None, Some("".into())] {
        let config = crate::config(named, folder.clone()).unwrap();
        assert_eq!(config.to_str(), Some("/home/user/.config/geese/me.toml"));
    }
    let nowhere = crate::config(None, None).unwrap_err();
    assert!(nowhere.contains("GEESE_CONFIG"), "{nowhere}");

    // and what could not be named is said in the window
    let (shown, showing) = std_mpsc::channel();
    let show: Show = Arc::new(move |said| drop(shown.send(said)));
    let (_tell, told) = mpsc::unbounded_channel();
    work::start(Err(nowhere.clone()), show, told);
    let said = showing.recv_timeout(Duration::from_secs(30)).unwrap();
    assert_eq!(said, Shown::Phase(Phase::Stopped(nowhere)));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_app_writes_its_own_config_once_and_opens_on_an_empty_window() {
    let folder = tempfile::tempdir().unwrap();
    let config = folder.path().join("me.toml");
    // the first time, the app writes a peer that names nobody; after
    // that the file is the user's, and is left as it is
    crate::first(&config, &folder.path().join("kept")).unwrap();
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 1);
    let written = std::fs::read_to_string(&config).unwrap();
    std::fs::write(&config, format!("{written}# mine\n")).unwrap();
    crate::first(&config, folder.path()).unwrap();
    assert!(
        std::fs::read_to_string(&config)
            .unwrap()
            .ends_with("# mine\n")
    );
    assert!(crate::first(&config.join("under"), folder.path()).is_err());
    let (shown, mut showing) = mpsc::unbounded_channel();
    let show: Show = Arc::new(move |said| drop(shown.send(said)));
    let (tell, told) = mpsc::unbounded_channel();
    work::start_with(Ok(config), show, told, docker().1, Duration::ZERO);
    // nobody to connect: the window is the peer's at once
    let running = |said: &Shown| matches!(said, Shown::Phase(Phase::Running(_)));
    let Shown::Phase(phase) = until(&mut showing, "the peer", &running).await else {
        unreachable!()
    };
    assert_eq!(phase, Phase::Running(Look::default()));
    tell.send(Tell::Ask("hello".to_owned())).unwrap();
    let refused = |said: &Shown| matches!(said, Shown::Refused(..));
    let Shown::Refused(_, why) = until(&mut showing, "a refusal", &refused).await else {
        unreachable!()
    };
    assert_eq!(why, geese::dashboard::NO_MODEL);
    assert!(folder.path().join("kept/state").is_dir());

    let (window, _told) = window(phase);
    assert!(window.find("no-model").is_some());
    let (window, _told) = self::window(model::sample());
    assert!(window.find("no-model").is_none());
}

#[test]
fn a_peer_that_cannot_start_says_why_in_the_window() {
    assert!(stopped_with(None).contains("me.toml"));
    let model = "name = \"model\"\nrole = \"model\"\nstate = \"STATE\"\n\n\
                 [tunnel]\ninterface = \"wg0\"\nport = 51820\nendpoint = \"model.example.com:51820\"\n\
                 serve_port = 2583\n\n[page]\nlisten = \"127.0.0.1:8101\"\n\n[model]\nkind = \"rote\"\n";
    assert!(stopped_with(Some(model)).contains("not the user's"));
}

/// Do what a user does in a browser to connect the peer called `name`:
/// follow the door to that peer's own page, press its button, and come
/// back with its hello.
async fn connect(door: &str, name: &str) {
    let policy = reqwest::redirect::Policy::none();
    let browser = reqwest::Client::builder().redirect(policy).build().unwrap();
    let moved = |answer: reqwest::Response| {
        assert_eq!(answer.status().as_u16(), 303);
        answer.headers()["location"].to_str().unwrap().to_owned()
    };
    let leave = browser.get(format!("http://{door}/connect/{name}"));
    let there = moved(leave.send().await.unwrap());
    let (page, sent) = there.split_once("/connect?").unwrap();
    let pressed = browser
        .post(format!("{page}/connect"))
        .header("origin", page)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(sent.to_owned());
    let back = moved(pressed.send().await.unwrap());
    moved(browser.get(&back).send().await.unwrap());
}

/// Wait until the peer shows what `met` looks for.
async fn until(
    showing: &mut UnboundedReceiver<Shown>,
    what: &str,
    met: &dyn Fn(&Shown) -> bool,
) -> Shown {
    // what was shown last says where a wait that ran out had got to
    let mut last = None;
    let waited = async {
        loop {
            let said = showing.recv().await.unwrap();
            if met(&said) {
                return said;
            }
            match &said {
                Shown::Phase(Phase::Stopped(why)) => panic!("{what}: the peer stopped: {why}"),
                // a refusal nobody was waiting for is the reason
                Shown::Refused(tell, why) => panic!("{what}: {tell:?} was refused: {why}"),
                _ => last = Some(said),
            }
        }
    };
    match tokio::time::timeout(Duration::from_secs(120), waited).await {
        Ok(said) => said,
        Err(_) => panic!("waited too long for {what}; shown last: {last:#?}"),
    }
}

/// A look at the running peer in which `met` holds.
async fn look(
    showing: &mut UnboundedReceiver<Shown>,
    what: &str,
    met: &dyn Fn(&Look) -> bool,
) -> Look {
    let running = |said: &Shown| matches!(said, Shown::Phase(Phase::Running(look)) if met(look));
    match until(showing, what, &running).await {
        Shown::Phase(Phase::Running(look)) => look,
        _ => unreachable!(),
    }
}

/// The app from its first start: nothing is there but Docker and a
/// model's API on this machine. Run by `tests/app/run.sh`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts a container: see tests/app/run.sh"]
async fn a_model_added_to_a_new_peer_answers_in_containers() {
    let folder = tempfile::tempdir().unwrap();
    let config = folder.path().join("me.toml");
    crate::first(&config, &folder.path().join("kept")).unwrap();
    let settings = "registry = \"\"\n\n[images]\nnode = \"\"\npython = \"\"\n\
                    model = \"geese-standin:model\"\n";
    std::fs::write(folder.path().join("app.toml"), settings).unwrap();
    // a model's API, where a container reaches this machine
    let said = serde_json::json!({
        "model": "small",
        "choices": [{ "message": { "role": "assistant", "content": "honk" } }],
    });
    let answer = move || async move { said.to_string() };
    let routes = axum::Router::new().route("/v1/chat/completions", axum::routing::post(answer));
    let listener = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, routes).await });

    let (shown, mut showing) = mpsc::unbounded_channel();
    let show: Show = Arc::new(move |said| drop(shown.send(said)));
    let (tell, told) = mpsc::unbounded_channel();
    work::start(Ok(config), show, told);
    look(&mut showing, "the empty peer", &|look| look.model.is_none()).await;
    tell.send(Tell::Think {
        called: "apptest-model".to_owned(),
        endpoint: format!("http://host.docker.internal:{port}/v1"),
        model: "small".to_owned(),
        patience: "30".to_owned(),
    })
    .unwrap();
    let named = |said: &Shown| matches!(said, Shown::Phase(Phase::Connecting { .. }));
    let Shown::Phase(Phase::Connecting { door, .. }) =
        until(&mut showing, "the peer to come back", &named).await
    else {
        unreachable!()
    };
    connect(&door, "apptest-model").await;
    look(&mut showing, "the model", &|look| look.model.is_some()).await;
    tell.send(Tell::Ask("hello".to_owned())).unwrap();
    let answered =
        |look: &Look| look.asks.first().and_then(|ask| ask.answer.as_deref()) == Some("honk");
    look(&mut showing, "the answer", &answered).await;
}

/// The app's peer on this machine, with a model peer and a service peer
/// in containers on the kernel's WireGuard. Run by `tests/app/run.sh`,
/// which starts the containers.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the containers tests/app/run.sh starts"]
async fn the_app_runs_against_peers_in_containers() {
    let folder = tempfile::tempdir().unwrap();
    let written = include_str!("../../../tests/app/me.toml");
    let config = folder.path().join("me.toml");
    let state = folder.path().to_str().unwrap();
    std::fs::write(&config, written.replace("STATE", state)).unwrap();
    let (shown, mut showing) = mpsc::unbounded_channel();
    let show: Show = Arc::new(move |said| drop(shown.send(said)));
    let (tell, told) = mpsc::unbounded_channel();
    work::start(Ok(config), show, told);

    let door = |said: &Shown| matches!(said, Shown::Phase(Phase::Connecting { .. }));
    let Shown::Phase(Phase::Connecting { door, .. }) = until(&mut showing, "the door", &door).await
    else {
        unreachable!()
    };
    connect(&door, "model").await;
    connect(&door, "standin").await;
    // the service's tools were read through the tunnel
    let read = |look: &Look| {
        look.services
            .first()
            .is_some_and(|seen| !seen.tools.is_empty())
    };
    look(&mut showing, "the service's tools", &read).await;

    // nothing may run until the user says so: the tool is asked about
    let rule = |mode: &str| Tell::Rule {
        service: "standin".to_owned(),
        tool: "echo".to_owned(),
        mode: mode.to_owned(),
    };
    tell.send(rule("ask")).unwrap();

    // a call made before the service has read the rules is refused, so
    // ask until one waits for the user
    let words = r#"Please echo {"text": "honk"} for me."#;
    let mut asked = 0;
    let call = loop {
        tell.send(Tell::Ask(words.to_owned())).unwrap();
        asked += 1;
        assert!(asked < 30, "no call ever waited for the user");
        let settled = |look: &Look| {
            let calls = &look
                .asks
                .first()
                .filter(|_| look.asks.len() == asked)?
                .calls;
            calls
                .iter()
                .find(|call| call.needs_you || call.refusal.is_some())
                .cloned()
        };
        let seen = look(&mut showing, "a call", &|look| settled(look).is_some()).await;
        if let Some(call) = settled(&seen).filter(|call| call.needs_you) {
            break call;
        }
    };
    assert_eq!(
        (call.service.as_str(), call.tool.as_str()),
        ("standin", "echo")
    );
    let walked = call.call.clone();
    let decide = Tell::Decide {
        service: call.service,
        call: call.call,
        approved: true,
    };
    tell.send(decide).unwrap();
    let answered = |look: &Look| look.asks[0].answer.as_deref() == Some("The tool said: honk");
    look(&mut showing, "the answer", &answered).await;

    // the call walks back to the words typed, each step signed by a peer
    tell.send(Tell::Walk(walked.clone())).unwrap();
    let found = |said: &Shown| matches!(said, Shown::Walked(..));
    let Shown::Walked(call, walk) = until(&mut showing, "the way back", &found).await else {
        unreachable!()
    };
    assert_eq!(call, walked);
    assert_eq!((walk.steps.len(), walk.steps[0].says.as_str()), (5, words));
    assert!(
        walk.steps
            .iter()
            .all(|step| step.by.starts_with("did:key:"))
    );

    // the user blocks the tool, and the service stops running it
    tell.send(rule("block")).unwrap();
    let blocked = |look: &Look| {
        look.services[0]
            .tools
            .iter()
            .any(|tool| tool.mode == "block")
    };
    look(&mut showing, "the tool to show as blocked", &blocked).await;
    tell.send(Tell::Ask(words.to_owned())).unwrap();
    let refused = |look: &Look| {
        let refusal = look.asks[0]
            .calls
            .first()
            .and_then(|call| call.refusal.as_ref());
        look.asks.len() == asked + 1 && refusal.is_some_and(|refusal| refusal.reason == "blocked")
    };
    look(&mut showing, "the call to be refused", &refused).await;

    // a service is added: a real server from PyPI, looked up in a
    // registry stood up here, started by the app in a container
    // the registry says it reads a credential, so one has to be typed
    let at = registry("mcp-server-time", "2026.12.18", &["TIME_TOKEN"]).await;
    let settings = format!(
        "registry = {at:?}\n\n[images]\nnode = \"geese-standin:node\"\n\
         python = \"geese-standin:python\"\n"
    );
    std::fs::write(folder.path().join("app.toml"), settings).unwrap();
    tell.send(Tell::Find("com.example/clock".to_owned()))
        .unwrap();
    let found = |said: &Shown| matches!(said, Shown::Found(_));
    until(&mut showing, "the server", &found).await;
    tell.send(Tell::Add("apptest-time".to_owned())).unwrap();
    // the peer comes back with the two it was connected to, and the new one
    let back = |said: &Shown| {
        let Shown::Phase(Phase::Connecting { seats, .. }) = said else {
            return false;
        };
        let connected: Vec<bool> = seats.iter().map(|seat| seat.connected).collect();
        connected == [true, true, false]
    };
    until(&mut showing, "the peer to come back", &back).await;
    connect(&door, "apptest-time").await;
    let time = |look: &Look| {
        look.services
            .iter()
            .find(|seen| seen.name == "apptest-time")
            .cloned()
    };
    // it offers nothing until what its server needs is typed, on its own
    // page: the window says so and links there, and a browser does it
    let status = |look: &Look| time(look).and_then(|seen| seen.status);
    let waits = |look: &Look| {
        let needs = status(look).and_then(|status| status.needs);
        needs.is_some_and(|needs| needs.contains("TIME_TOKEN"))
    };
    let seen = look(&mut showing, "the service to wait", &waits).await;
    assert!(time(&seen).unwrap().tools.is_empty());
    let waiting = status(&seen).unwrap();
    let page = waiting.login.unwrap();
    let typed = reqwest::Client::new()
        .post(format!("{page}keep"))
        .header("origin", page.trim_end_matches('/'))
        .header("content-type", "application/x-www-form-urlencoded")
        .body("name=TIME_TOKEN&value=typed-on-its-own-page");
    assert!(typed.send().await.unwrap().status().is_success());
    let offered = |look: &Look| time(look).is_some_and(|seen| !seen.tools.is_empty());
    let seen = look(&mut showing, "the added service's tools", &offered).await;
    assert!(
        time(&seen)
            .unwrap()
            .tools
            .iter()
            .any(|tool| tool.name == "get_current_time")
    );

    // allowed, its tool runs with no question, and the answer is the time
    let allow = Tell::Rule {
        service: "apptest-time".to_owned(),
        tool: "get_current_time".to_owned(),
        mode: "allow".to_owned(),
    };
    tell.send(allow).unwrap();
    let allowed = |look: &Look| {
        let tools = time(look).map(|seen| seen.tools).unwrap_or_default();
        tools
            .iter()
            .any(|tool| tool.name == "get_current_time" && tool.mode == "allow")
    };
    look(&mut showing, "the rule", &allowed).await;
    let words = r#"Please get_current_time {"timezone": "UTC"} for me."#;
    let mut asked = 0;
    let answer = loop {
        tell.send(Tell::Ask(words.to_owned())).unwrap();
        asked += 1;
        assert!(asked < 30, "the added service never answered");
        // an ask made before the service has read the rule is refused
        let before = seen_asks(&mut showing, words, asked).await;
        if let Some(answer) = before {
            break answer;
        }
    };
    assert!(answer.contains("UTC"), "{answer}");
}

/// Wait until the newest of `asked` asks for `words` is answered or has
/// a call refused, and give the answer if there is one.
async fn seen_asks(
    showing: &mut UnboundedReceiver<Shown>,
    words: &str,
    asked: usize,
) -> Option<String> {
    let mine = |look: &Look| {
        let asks: Vec<_> = look
            .asks
            .iter()
            .filter(|ask| ask.words == words)
            .cloned()
            .collect();
        asks.first().filter(|_| asks.len() == asked).cloned()
    };
    let settled = |look: &Look| {
        mine(look).is_some_and(|ask| {
            ask.answer.is_some() || ask.calls.iter().any(|call| call.refusal.is_some())
        })
    };
    let seen = look(showing, "the added service to answer", &settled).await;
    mine(&seen).and_then(|ask| ask.answer)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_peer_connects_its_model_over_a_tunnel_and_answers_what_is_asked() {
    let folder = tempfile::tempdir().unwrap();
    let at = |part: &str| folder.path().join(part).to_str().unwrap().to_owned();
    let free = || {
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.local_addr().unwrap().port()
    };
    let written = |name: &str, role: &str, port: u16, rest: &str| {
        format!(
            "name = {name:?}\nrole = {role:?}\nstate = {:?}\n\n[tunnel]\ninterface = \"wg0\"\n\
             port = {port}\nendpoint = \"127.0.0.1:{port}\"\nserve_port = 2583\n\n{rest}",
            at(name)
        )
    };

    // a model peer, on a tunnel of its own in this process
    let rest = "[page]\nlisten = \"127.0.0.1:0\"\n\n[model]\nkind = \"rote\"\n";
    let model = Config::parse(&written("model", "model", free(), rest)).unwrap();
    let tunnel = Userspace::up(&model.state, model.tunnel.port).unwrap();
    let host = Host::open(&model.state, tunnel.clone()).await.unwrap();
    let host = Arc::new(host);
    let peer = Peer::open(model, host.clone()).await.unwrap();
    let _serving = serve_inside(&host, &tunnel, 2583).await.unwrap();
    let page = peer.page();
    let quiet: geese::peer::Say = Arc::new(|_| {});
    let _model = peer.start(tunnel, Tempo::default(), quiet).await.unwrap();

    // the app's peer, as the app starts it
    let rest = format!(
        "[peers]\nmodel = \"model\"\n\n[pages]\nmodel = \"http://{page}/\"\n\n\
         [dashboard]\nlisten = \"127.0.0.1:0\"\narchive = {:?}\n\n[concierge]\nrounds = 8\n",
        at("archive")
    );
    let config = folder.path().join("me.toml");
    // nothing can send to the app first: it gives no endpoint, and sends
    // first
    let (port, mine) = (free(), written("me", "user", 0, &rest));
    let mine = mine.replace("endpoint = \"127.0.0.1:0\"\n", "");
    std::fs::write(&config, mine.replace("port = 0", &format!("port = {port}"))).unwrap();
    let (shown, mut showing) = mpsc::unbounded_channel();
    let show: Show = Arc::new(move |said| drop(shown.send(said)));
    let (tell, told) = mpsc::unbounded_channel();
    work::start(Ok(config), show, told);
    let waiting = |said: &Shown| matches!(said, Shown::Phase(Phase::Connecting { seats, .. }) if !seats[0].connected);
    let Shown::Phase(Phase::Connecting { door, seats }) =
        until(&mut showing, "the door", &waiting).await
    else {
        unreachable!()
    };
    assert_eq!((seats[0].name.as_str(), seats[0].role), ("model", "model"));
    connect(&door, "model").await;
    until(&mut showing, "the peer to run", &|said| {
        matches!(said, Shown::Phase(Phase::Running(_)))
    })
    .await;

    tell.send(Tell::Ask("hello".to_owned())).unwrap();
    let answered = |said: &Shown| {
        let Shown::Phase(Phase::Running(look)) = said else {
            return false;
        };
        let asked = look.asks.first();
        asked.is_some_and(|ask| ask.words == "hello" && ask.answer.is_some())
    };
    until(&mut showing, "an answer", &answered).await;

    // what cannot be done is said, and the peer goes on
    let nothing = Named {
        uri: "at://did:key:zNobody/com.example.call/none".to_owned(),
        cid: "bafyNone".to_owned(),
    };
    let decide = Tell::Decide {
        service: "nobody".to_owned(),
        call: nothing,
        approved: true,
    };
    tell.send(decide).unwrap();
    until(&mut showing, "a refusal", &|said| {
        matches!(said, Shown::Refused(..))
    })
    .await;

    // the window closing is the peer stopping
    drop(tell);
    let closed = |said: &Shown| matches!(said, Shown::Phase(Phase::Stopped(why)) if why == "the window closed");
    until(&mut showing, "the peer to stop", &closed).await;
}
