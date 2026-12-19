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
    let mut window = Runtime::new(state, view, (520.0, 720.0), env);
    window.frame(0.0);
    (window, told)
}

fn press(window: &mut Runtime<State>, key: &str) {
    let (x, y) = window.find(key).unwrap_or_else(|| panic!("no {key}"));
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
    match showing.recv_timeout(Duration::from_secs(30)).unwrap() {
        Shown::Phase(Phase::Stopped(why)) => why,
        other => panic!("{other:?}"),
    }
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
    let waited = async {
        loop {
            let said = showing.recv().await.unwrap();
            if met(&said) {
                return said;
            }
            if let Shown::Phase(Phase::Stopped(why)) = said {
                panic!("{what}: the peer stopped: {why}");
            }
        }
    };
    match tokio::time::timeout(Duration::from_secs(120), waited).await {
        Ok(said) => said,
        Err(_) => panic!("waited too long for {what}"),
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
