//! Every role run from a config file, as `geese run` runs it, with the
//! peers stood on an in-process wire in place of their tunnels, and
//! connected the way a user connects them: through each one's own page.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a test fails by panicking"
)]

mod common;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::Wire;
use fastatp::authz::MemoryWireGuard;
use fastatp::server::PeerServer;
use geese::config::Config;
use geese::connect::{Hello, USER};
use geese::host::Host;
use geese::peer::{Ground, Peer, PeerError, Running, Say, Tempo, Tunnelled};
use geese::records::Ref;
use geese::watch::Pace;
use reqwest::Method;
use serde_json::{Value, json};

/// Every peer's server, by its tunnel key: what the tunnels would
/// carry a reader to.
type Servers = Arc<Mutex<HashMap<String, PeerServer>>>;

/// The ground one test peer stands on: it reads another peer's server
/// directly, arriving as its own tunnel key.
struct Floor {
    servers: Servers,
    key: String,
}

impl Ground for Floor {
    type Source = Wire;

    fn source(&self, peer: &Hello) -> Result<Wire, PeerError> {
        let servers = self.servers.lock().unwrap();
        let server = servers[&peer.wg_public_key].clone();
        Ok(Wire::on(server, &self.key, &peer.repo).0)
    }
}

fn tempo() -> Tempo {
    Tempo {
        pace: Pace {
            first: Duration::from_millis(5),
            most: Duration::from_millis(40),
            check: Duration::from_secs(30),
            patience: Duration::from_secs(30),
        },
        reconcile: Duration::from_millis(50),
    }
}

fn config(folder: &Path, name: &str, role: &str, rest: &str) -> Config {
    let at = |part: &str| folder.join(part).to_str().unwrap().to_owned();
    let text = format!(
        "name = {name:?}\nrole = {role:?}\nstate = {:?}\n\n[tunnel]\n\
         interface = \"wg0\"\nport = 51820\nendpoint = \"{name}.example.com:51820\"\n\
         serve_port = 2583\n\n{rest}",
        at(name),
    );
    Config::parse(&text).unwrap()
}

/// What each peer told its operator.
type Told = Arc<Mutex<Vec<String>>>;

struct Stood {
    peer: Peer,
    floor: Floor,
    told: Told,
}

impl Stood {
    fn say(&self) -> Say {
        let told = self.told.clone();
        Arc::new(move |line| told.lock().unwrap().push(line.to_owned()))
    }

    async fn start(self) -> Result<(Running, Told), PeerError> {
        let say = self.say();
        let running = self.peer.start(self.floor, tempo(), say).await?;
        Ok((running, self.told))
    }
}

/// Open a peer from its config, on a host of its own.
async fn stand(servers: &Servers, config: Config) -> Stood {
    // a tunnel key is kept in the state folder, as a real one is
    let kept = config.state.join("test-wg.key");
    let interface = match std::fs::read_to_string(&kept) {
        Ok(key) => MemoryWireGuard::with_public_key(key).unwrap(),
        Err(_) => MemoryWireGuard::new(),
    };
    let host = Host::open(&config.state, interface).await;
    let host = Arc::new(host.unwrap());
    let key = host.wg_public_key().unwrap();
    std::fs::write(&kept, &key).unwrap();
    servers
        .lock()
        .unwrap()
        .insert(key.clone(), host.server().clone());
    Stood {
        peer: Peer::open(config, host).await.unwrap(),
        floor: Floor {
            servers: servers.clone(),
            key,
        },
        told: Told::default(),
    }
}

fn standin() -> String {
    env!("CARGO_BIN_EXE_standin-mcp").to_owned()
}

/// The user's peer, naming the model and each service in `others`,
/// with where each one's own page is.
fn user(folder: &Path, thinker: &Stood, others: &[(&str, &Stood)]) -> Config {
    let pages = others
        .iter()
        .map(|(name, stood)| (*name, stood.peer.page()));
    let pages: Vec<(&str, SocketAddr)> = pages.collect();
    user_at(folder, thinker.peer.page(), &pages)
}

fn user_at(folder: &Path, thinker: SocketAddr, others: &[(&str, SocketAddr)]) -> Config {
    let services: Vec<&str> = others.iter().map(|(name, _)| *name).collect();
    let mut pages = format!("model = \"http://{thinker}/\"\n");
    for (name, page) in others {
        pages.push_str(&format!("{name} = \"http://{page}/\"\n"));
    }
    let rest = format!(
        "[peers]\nmodel = \"model\"\nservices = {services:?}\n\n[pages]\n{pages}\n\
         [dashboard]\nlisten = \"127.0.0.1:{}\"\narchive = {:?}\n\n\
         [concierge]\nrounds = 8\nstarting_within_seconds = 600\n",
        std::env::var("GEESE_PAGE_PORT").unwrap_or_else(|_| "0".to_owned()),
        folder.join("archive").to_str().unwrap()
    );
    config(folder, "me", "user", &rest)
}

/// A browser that looks at a redirect and does not follow it.
fn browser() -> reqwest::Client {
    let policy = reqwest::redirect::Policy::none();
    reqwest::Client::builder().redirect(policy).build().unwrap()
}

/// Do what a user does to connect the peer called `name`: press Connect
/// at the front door `door`, press the button on the peer's own page,
/// and come back.
async fn connect(door: SocketAddr, name: &str) {
    let browser = browser();
    let moved = async |answer: reqwest::Response| {
        let status = answer.status().as_u16();
        let Some(there) = answer.headers().get("location") else {
            panic!("{status}: {}", answer.text().await.unwrap());
        };
        assert_eq!(status, 303);
        there.to_str().unwrap().to_owned()
    };
    let leave = browser.get(format!("http://{door}/connect/{name}"));
    let there = moved(leave.send().await.unwrap()).await;
    // the peer's own page says who asks, and waits for its button
    let (page, sent) = there.split_once("/connect?").unwrap();
    let shown = browser.get(&there).send().await.unwrap();
    assert_eq!(shown.status().as_u16(), 200);
    let shown = shown.text().await.unwrap();
    assert!(shown.contains("asks to connect"), "{shown}");
    let pressed = browser
        .post(format!("{page}/connect"))
        .header("origin", page)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(sent.to_owned());
    let back = moved(pressed.send().await.unwrap()).await;
    assert!(
        back.starts_with(&format!("http://{door}/connected?")),
        "{back}"
    );
    let home = moved(browser.get(&back).send().await.unwrap()).await;
    assert_eq!(home, "/");
}

/// Start the user's peer, connecting each peer in `names` that is not
/// connected yet, as a user would at its front door.
async fn start_connecting(me: Stood, names: &[&str]) -> (Running, Told) {
    let door = me.peer.page();
    let kept = me.peer.connections().clone();
    let connecting = async {
        for name in names {
            if kept.get(name).unwrap().is_none() {
                connect(door, name).await;
            }
        }
    };
    let (me, ()) = tokio::join!(me.start(), connecting);
    me.unwrap()
}

/// Where a model peer's or a service peer's own page listens.
const PAGE: &str = "[page]\nlisten = \"127.0.0.1:0\"\n\n";

fn model(folder: &Path) -> Config {
    let rest = format!("{PAGE}[model]\nkind = \"rote\"\n");
    config(folder, "model", "model", &rest)
}

fn service(folder: &Path, name: &str, command: &str) -> Config {
    service_with(folder, name, &[command], "")
}

/// A service peer whose server is run with `command`, with more of the
/// config file after its `[server]` table.
fn service_with(folder: &Path, name: &str, command: &[&str], more: &str) -> Config {
    let mut rest = format!("{PAGE}[server]\ncommand = {command:?}\npatience_seconds = 20\n");
    // where a coverage run asks an instrumented program to write
    if let Ok(profile) = std::env::var("LLVM_PROFILE_FILE") {
        rest.push_str(&format!(
            "[server.environment]\nLLVM_PROFILE_FILE = {profile:?}\n"
        ));
    }
    rest.push_str(more);
    config(folder, name, "service", &rest)
}

async fn asked(method: Method, at: &str, body: Option<Value>) -> (u16, Value) {
    let mut request = reqwest::Client::new().request(method, at);
    if let Some(body) = body {
        request = request
            .header("content-type", "application/json")
            .body(body.to_string());
    }
    let answer = request.send().await.unwrap();
    let status = answer.status().as_u16();
    let text = answer.text().await.unwrap();
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

/// The dashboard's state, once `is` finds what it is looking for.
async fn state<T>(base: &str, what: &str, is: impl Fn(&Value) -> Option<T>) -> T {
    let found = async {
        loop {
            let (status, state) = asked(Method::GET, &format!("{base}/api/state"), None).await;
            assert_eq!(status, 200, "{state}");
            if let Some(found) = is(&state) {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    match tokio::time::timeout(Duration::from_secs(30), found).await {
        Ok(found) => found,
        Err(_) => panic!("waited too long for {what}"),
    }
}

/// Ask for an echo through the dashboard, approve it, and read the
/// answer.
async fn ask_and_approve(base: &str, name: &str) -> Value {
    let words = r#"Please echo {"text": "honk"} for me."#;
    let (status, ask) = asked(
        Method::POST,
        &format!("{base}/api/asks"),
        Some(json!({ "words": words })),
    )
    .await;
    assert_eq!(status, 200, "{ask}");
    let key = ask["ask"]["uri"].as_str().unwrap().to_owned();
    let mine = move |state: &Value| {
        let asks = state["asks"].as_array()?;
        asks.iter()
            .find(|asked| asked["ask"]["uri"] == key.as_str())
            .cloned()
    };
    let call = state(base, "a call that waits on the user", |state| {
        let call = mine(state)?["calls"].get(0)?.clone();
        (call["needsYou"] == true).then_some(call)
    })
    .await;
    assert_eq!(call["service"], name);
    let approval = json!({ "call": call["call"], "approved": true });
    let at = format!("{base}/api/services/{name}/approvals");
    let (status, signed) = asked(Method::POST, &at, Some(approval)).await;
    assert_eq!(status, 200, "{signed}");
    state(base, "the answer", |state| {
        let asked = mine(state)?;
        (asked["state"] == "done").then_some(asked)
    })
    .await
}

async fn sign_rules(base: &str, name: &str) {
    state(base, "the service's tools", |state| {
        let services = state["services"].as_array()?;
        let service = services.iter().find(|service| service["name"] == name)?;
        (service["tools"].as_array()?.len() == 6).then_some(())
    })
    .await;
    let rules = json!({ "tools": [{ "name": "echo", "mode": "ask" }], "otherwise": "block" });
    let at = format!("{base}/api/services/{name}/rules");
    let (status, signed) = asked(Method::PUT, &at, Some(rules)).await;
    assert_eq!(status, 200, "{signed}");
}

#[tokio::test]
async fn three_config_files_make_an_install_that_answers() {
    let folder = tempfile::tempdir().unwrap();
    let at = folder.path();
    let servers = Servers::default();
    let thinker = stand(&servers, model(at)).await;
    let tool = stand(&servers, service(at, "standin", &standin())).await;
    let me = stand(&servers, user(at, &thinker, &[("standin", &tool)])).await;

    // the user's peer is the concierge: its main repo and how each ask
    // stands are its own, and each other peer has one repo of its own.
    // A hello names the one repo kept for the peer it is handed to
    let mine = ["calls-standin", "main", "report", "requests-model"];
    let repos: Vec<String> = mine
        .iter()
        .map(|desk| me.peer.hello(desk).unwrap().repo)
        .collect();
    assert!(repos.iter().all(|repo| repo.starts_with("did:key:")));
    let apart: std::collections::BTreeSet<&String> = repos.iter().collect();
    assert_eq!(apart.len(), 4);
    assert!(thinker.peer.hello("proposals").is_ok());
    for (stood, desk) in [
        (&thinker, "service"),
        (&tool, "proposals"),
        (&me, "service"),
    ] {
        let none = stood.peer.hello(desk).unwrap_err().to_string();
        assert!(none.contains("keeps no desk"), "{none}");
    }
    let hello = tool.peer.hello("service").unwrap();
    assert_eq!(hello.endpoint.as_deref(), Some("standin.example.com:51820"));
    assert!(format!("{:?}", tool.peer).contains("standin"));
    // nothing is shared: a peer's folder holds nothing of another's yet
    assert!(!at.join("me/connected").exists());
    assert!(!at.join("standin/connected").exists());

    // a model peer and a service peer start at once, and wait on their
    // own pages to be connected
    let door = me.peer.page();
    let own_did = me.peer.hello("main").unwrap().did;
    let (thinker, _) = thinker.start().await.unwrap();
    let (tool, tool_told) = tool.start().await.unwrap();
    assert_eq!(thinker.dashboard(), None);
    let own = tool.page().unwrap();
    assert!(own.ip().is_loopback());
    assert!(format!("{tool:?}").contains("Running"));

    // until everything is connected the front door has only the way to
    // connect, and it answers to this machine's own names only
    let browser = browser();
    let base = format!("http://{door}");
    let home = browser.get(&base).send().await.unwrap();
    assert_eq!(home.status().as_u16(), 303);
    assert_eq!(home.headers()["location"], "/connect");
    let early = browser.get(format!("{base}/api/state")).send().await;
    assert_eq!(early.unwrap().status().as_u16(), 503);
    for path in ["/connect", "/api/state", "/connect/standin"] {
        let other = browser
            .get(format!("{base}{path}"))
            .header("host", "example.com");
        assert_eq!(other.send().await.unwrap().status().as_u16(), 403, "{path}");
    }
    let shown = browser.get(format!("{base}/connect")).send().await.unwrap();
    let policy = shown.headers()["content-security-policy"].to_str().unwrap();
    assert!(policy.contains("default-src 'none'"), "{policy}");
    let shown = shown.text().await.unwrap();
    assert!(shown.contains("Not connected yet."), "{shown}");
    assert!(shown.contains(&own_did), "{shown}");
    assert!(shown.contains(&format!("http://{own}/")), "{shown}");
    assert!(!shown.contains("<script"), "{shown}");
    let css = browser.get(format!("{base}/connect.css")).send().await;
    assert!(css.unwrap().text().await.unwrap().contains("--primary"));
    // a door told to listen on another of this machine's own addresses
    // answers to that one
    let aside = geese::door::Door {
        name: "me".to_owned(),
        did: own_did.clone(),
        seats: Vec::new(),
        connections: geese::connect::Connections::open(&at.join("aside")),
    };
    let aside = geese::door::serve(aside, "127.0.0.2:0".parse().unwrap());
    let aside = aside.await.unwrap();
    let shown = browser.get(format!("http://{}/connect", aside.at()));
    assert_eq!(shown.send().await.unwrap().status().as_u16(), 200);
    let none = browser.get(format!("{base}/connect/nobody")).send().await;
    assert_eq!(none.unwrap().status().as_u16(), 404);
    // a hello comes back only with a state given out here, and once
    let made_up = browser.get(format!("{base}/connected?state=abc")).send();
    let made_up = made_up.await.unwrap();
    assert_eq!(made_up.status().as_u16(), 400);
    assert!(
        made_up
            .text()
            .await
            .unwrap()
            .contains("Press Connect again")
    );

    let mine = me.peer.connections().clone();
    let (me, told) = start_connecting(me, &["model", "standin"]).await;
    let page = me.dashboard().unwrap();
    assert_eq!((page, me.page()), (door, None));
    assert!(page.ip().is_loopback());
    let told = told.lock().unwrap().clone();
    assert!(
        told.contains(&format!("the dashboard is at {base}")),
        "{told:?}"
    );
    assert!(
        told.iter()
            .any(|line| line.starts_with("connected to \"model\", the model: did:key:")),
        "{told:?}"
    );
    assert!(
        told.iter().any(|line| line.contains("waiting for")),
        "{told:?}"
    );
    let shown = browser.get(format!("{base}/connect")).send().await.unwrap();
    let shown = shown.text().await.unwrap();
    assert!(shown.contains("Open the dashboard"), "{shown}");
    assert!(shown.contains(&hello.did), "{shown}");

    // and the install does the whole of what it is for
    sign_rules(&base, "standin").await;
    let done = ask_and_approve(&base, "standin").await;
    assert_eq!(done["answer"], "The tool said: honk");

    // an app that is this peer needs no door to it: the running peer
    // hands over the same look and the same signatures
    assert!(thinker.view().is_none());
    let view = me.view().unwrap();
    let words = r#"Please echo {"text": "honk again"} for me."#;
    let again = view.user().ask(words).await.unwrap();
    let waits = state(&base, "a second call that waits", |state| {
        let asks = state["asks"].as_array()?.iter();
        let mine = asks
            .into_iter()
            .find(|ask| ask["ask"]["uri"] == again.uri.as_str())?;
        let call = mine["calls"].get(0)?;
        (call["needsYou"] == true).then(|| Ref {
            uri: call["call"]["uri"].as_str().unwrap().to_owned(),
            cid: call["call"]["cid"].as_str().unwrap().to_owned(),
        })
    })
    .await;
    assert_eq!(
        view.state().await["asks"][0]["ask"]["uri"],
        again.uri.as_str()
    );
    // an answer is to a call that waits for that service, exactly
    let other = Ref {
        uri: waits.uri.clone(),
        cid: again.cid.clone(),
    };
    let refused = view.decide("standin", &other, true).await.unwrap_err();
    assert!(refused.to_string().contains("no such call"), "{refused}");
    assert!(view.decide("nobody", &waits, true).await.is_err());
    view.decide("standin", &waits, true).await.unwrap();
    state(&base, "the second answer", |state| {
        (state["asks"][0]["answer"] == "The tool said: honk again").then_some(())
    })
    .await;
    assert_eq!(done["model"], "rote");
    let trace = json!({ "call": done["calls"][0]["call"] });
    let walked = async {
        loop {
            let (status, trace) = asked(
                Method::POST,
                &format!("{base}/api/trace"),
                Some(trace.clone()),
            )
            .await;
            if status == 200 {
                return trace;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    let trace = tokio::time::timeout(Duration::from_secs(30), walked).await;
    assert!(trace.unwrap().to_string().contains("honk"));

    // each peer keeps what it was handed, and each watch keeps its place
    for (peer, met) in [
        ("me", vec!["model", "standin"]),
        ("model", vec!["user"]),
        ("standin", vec!["user"]),
    ] {
        let kept = at.join(peer).join("connected").read_dir().unwrap();
        let kept = kept.map(|file| file.unwrap().file_name().into_string().unwrap());
        let mut kept: Vec<String> = kept.collect();
        kept.sort();
        let met: Vec<String> = met.iter().map(|name| format!("{name}.json")).collect();
        // a service peer and a model peer know of the user's peer and
        // of nobody else
        assert_eq!(kept, met, "{peer}");
    }
    assert!(at.join("me/places").read_dir().unwrap().count() >= 2);
    // a service peer keeps one repo, its own, and no copy of anything
    // the user decided
    let kept = at.join("standin/desks").read_dir().unwrap();
    let kept: Vec<_> = kept.map(|desk| desk.unwrap().file_name()).collect();
    assert_eq!(kept, ["service"]);

    // disconnected on its own page, the service forgets the user's
    // peer, lets nobody read it, and waits to be connected again
    let own = format!("http://{own}");
    let press = async |path: &str| {
        let pressed = browser
            .post(format!("{own}{path}"))
            .header("origin", &own)
            .header("content-type", "application/x-www-form-urlencoded");
        assert_eq!(pressed.send().await.unwrap().status().as_u16(), 303);
    };
    let said = async |what: &str, count: usize| {
        let heard = async {
            loop {
                let told = tool_told.lock().unwrap().clone();
                if told.iter().filter(|line| line.contains(what)).count() >= count {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let heard = tokio::time::timeout(Duration::from_secs(30), heard).await;
        assert!(heard.is_ok(), "{what}: {:?}", tool_told.lock().unwrap());
    };
    press("/disconnect").await;
    said("not connected: a user's Geese connects this peer", 2).await;
    assert!(!at.join("standin/connected/user.json").exists());
    // the user's peer still has it by name, and connects it again
    assert_eq!(mine.get("standin").unwrap(), Some(hello));
    connect(door, "standin").await;
    said("connected to the user's peer", 2).await;
    let done = ask_and_approve(&base, "standin").await;
    assert_eq!(done["answer"], "The tool said: honk");
    drop((thinker, tool));
}

#[tokio::test]
async fn a_peer_with_no_model_yet_reads_its_services_and_is_asked_nothing() {
    let folder = tempfile::tempdir().unwrap();
    let at = folder.path();
    let servers = Servers::default();
    let tool = stand(&servers, service(at, "standin", &standin())).await;
    let rest = format!(
        "[peers]\nservices = [\"standin\"]\n\n[pages]\nstandin = \"http://{}/\"\n\n\
         [dashboard]\nlisten = \"127.0.0.1:0\"\narchive = {:?}\n",
        tool.peer.page(),
        at.join("archive")
    );
    let me = stand(&servers, config(at, "me", "user", &rest)).await;
    assert!(me.peer.hello("requests-model").is_err());
    let base = format!("http://{}", me.peer.page());
    let (_tool, _) = tool.start().await.unwrap();
    let (_me, _) = start_connecting(me, &["standin"]).await;

    // the service is read and ruled as it is with a model
    sign_rules(&base, "standin").await;
    let seen = state(&base, "a state", |state| Some(state.clone())).await;
    assert!(seen["model"].is_null(), "{seen}");
    // and nothing is asked: no ask is signed that nobody would work on
    let words = json!({ "words": "hello" });
    let (status, why) = asked(Method::POST, &format!("{base}/api/asks"), Some(words)).await;
    assert_eq!(status, 400);
    assert!(why.to_string().contains("no model is added yet"), "{why}");
    let after = state(&base, "a state", |state| Some(state.clone())).await;
    assert_eq!(after["asks"], json!([]));
}

#[tokio::test]
async fn a_peer_started_again_is_the_same_peer_and_drops_readers_no_longer_named() {
    let folder = tempfile::tempdir().unwrap();
    let at = folder.path();
    let start = async |services: &[&str]| {
        let servers = Servers::default();
        let thinker = stand(&servers, model(at)).await;
        let mut tools = Vec::new();
        for name in services {
            tools.push(stand(&servers, service(at, name, &standin())).await);
        }
        let named: Vec<(&str, &Stood)> = services.iter().copied().zip(&tools).collect();
        let me = stand(&servers, user(at, &thinker, &named)).await;
        let hello = |stood: &Stood, desk: &str| stood.peer.hello(desk).ok();
        let hellos = (
            hello(&me, "calls-one"),
            hello(&me, "main"),
            hello(&me, "calls-two"),
            hello(&thinker, "proposals"),
        );
        let mut running = vec![thinker.start().await.unwrap().0];
        for tool in tools {
            running.push(tool.start().await.unwrap().0);
        }
        // only what is not connected yet is connected: a peer started
        // again knows who it was connected to
        let mut names = vec!["model"];
        names.extend(services);
        running.insert(0, start_connecting(me, &names).await.0);
        (running, hellos)
    };
    let tools_of = async |base: &str, name: &str| {
        state(base, "a service's tools", |state| {
            let services = state["services"].as_array()?;
            let service = services.iter().find(|service| service["name"] == name)?;
            (service["tools"].as_array()?.len() == 6).then_some(())
        })
        .await;
    };
    // who reads a desk, by the records in it, once nothing has it open
    let readers = async |peer: &str, desk: &str| {
        let opened = async {
            loop {
                if let Ok(host) = Host::open(&at.join(peer), MemoryWireGuard::new()).await {
                    return host;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let host = tokio::time::timeout(Duration::from_secs(30), opened).await;
        host.unwrap().readers(desk).await.unwrap().len()
    };

    let (first, hellos) = start(&["one", "two"]).await;
    assert!(hellos.2.is_some());
    let base = format!("http://{}", first[0].dashboard().unwrap());
    tools_of(&base, "one").await;
    tools_of(&base, "two").await;
    drop(first);
    assert_eq!(readers("me", "calls-two").await, 1);

    // the same folders are the same peers, with the same desks; and the
    // service the config no longer names is read by nobody
    let (second, again) = start(&["one"]).await;
    assert_eq!((&again.0, &again.1), (&hellos.0, &hellos.1));
    assert_eq!(again.3, hellos.3);
    assert_eq!(again.2, None);
    let base = format!("http://{}", second[0].dashboard().unwrap());
    let names = state(&base, "the services", |state| {
        let services = state["services"].as_array()?;
        Some(
            services
                .iter()
                .map(|s| s["name"].clone())
                .collect::<Vec<_>>(),
        )
    })
    .await;
    assert_eq!(names, ["one"]);
    sign_rules(&base, "one").await;
    let done = ask_and_approve(&base, "one").await;
    assert_eq!(done["answer"], "The tool said: honk");
    drop(second);
    assert_eq!(readers("me", "calls-two").await, 0);
    assert_eq!(readers("me", "calls-one").await, 1);
    assert_eq!(readers("me", "requests-model").await, 1);
    // the main repo, where the user asks and says what each service
    // may do, and how each ask stands, nobody else reads
    assert_eq!(readers("me", "main").await, 0);
    assert_eq!(readers("me", "report").await, 0);
}

/// Every file under `folder`, but for the one folder a secret belongs in.
fn files_outside(folder: &Path, but: &Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path == but {
            continue;
        }
        if path.is_dir() {
            found.extend(files_outside(&path, but));
        } else {
            found.push(path);
        }
    }
    found
}

#[tokio::test]
async fn a_key_typed_on_the_services_own_page_reaches_its_server_and_nothing_else() {
    const SECRET: &str = "geese-test-secret-4f1c9a";
    let folder = tempfile::tempdir().unwrap();
    let at = folder.path();
    let servers = Servers::default();
    let thinker = stand(&servers, model(at)).await;
    let login = "[login]\nsecrets = [\"API_KEY\"]\n";
    let command = [standin(), "--needs".to_owned(), "API_KEY".to_owned()];
    let command: Vec<&str> = command.iter().map(String::as_str).collect();
    let tool = stand(&servers, service_with(at, "keyed", &command, login)).await;
    let me = stand(&servers, user(at, &thinker, &[("keyed", &tool)])).await;
    let _thinker = thinker.start().await.unwrap();
    let (tool, told) = tool.start().await.unwrap();
    let (me, _) = start_connecting(me, &["model", "keyed"]).await;
    let base = format!("http://{}", me.dashboard().unwrap());
    let page = format!("http://{}", tool.page().unwrap());
    let told = told.lock().unwrap().clone();
    let line = format!("not connected: a user's Geese connects this peer, on its page {page}/");
    assert!(told.contains(&line), "{told:?}");

    // with nothing typed, it stands by: no tools, and it says what it
    // needs and where to give it
    let service = |state: &Value| state["services"][0].clone();
    let waiting = state(&base, "the service to say what it needs", |state| {
        let status = service(state)["status"].clone();
        status["needs"].is_string().then_some(status)
    })
    .await;
    let needs = waiting["needs"].as_str().unwrap();
    assert!(needs.contains("API_KEY"), "{needs}");
    assert_eq!(waiting["login"], format!("{page}/"));
    assert_eq!(waiting["tools"], 0);

    // typed on the service peer's own page
    let typed = async |path: &str, form: String| {
        let request = reqwest::Client::new()
            .post(format!("{page}{path}"))
            .header("origin", &page)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(form);
        let answer = request.send().await.unwrap();
        assert!(answer.status().is_success(), "{}", answer.status());
    };
    typed("/keep", format!("name=API_KEY&value={SECRET}")).await;
    state(&base, "the service to offer its tools", |state| {
        let service = service(state);
        let ready = service["tools"].as_array()?.len() == 6 && service["status"]["needs"].is_null();
        ready.then_some(())
    })
    .await;

    // the server was given it, and does its work
    let rules = json!({ "tools": [
        { "name": "echo", "mode": "ask" },
        { "name": "environment", "mode": "allow" },
    ], "otherwise": "block" });
    let rules_at = format!("{base}/api/services/keyed/rules");
    assert_eq!(asked(Method::PUT, &rules_at, Some(rules)).await.0, 200);
    let words = json!({ "words": "Please run environment {} for me." });
    assert_eq!(
        asked(Method::POST, &format!("{base}/api/asks"), Some(words))
            .await
            .0,
        200
    );
    let given = state(&base, "what the server was given", |state| {
        let call = state["asks"][0]["calls"].get(0)?.clone();
        (call["state"] == "done").then_some(call["result"].clone())
    })
    .await;
    assert!(given.as_str().unwrap().contains("API_KEY"), "{given}");
    let done = ask_and_approve(&base, "keyed").await;
    assert_eq!(done["answer"], "The tool said: honk");

    // and it is in the one folder it belongs in: no repo, no archive,
    // no hello and no place holds it
    let kept = at.join("keyed/secrets");
    assert_eq!(
        std::fs::read_to_string(kept.join("API_KEY")).unwrap(),
        SECRET
    );
    let elsewhere = files_outside(at, &kept);
    assert!(elsewhere.len() > 20, "{}", elsewhere.len());
    for file in elsewhere {
        let bytes = std::fs::read(&file).unwrap();
        let found = bytes
            .windows(SECRET.len())
            .any(|part| part == SECRET.as_bytes());
        assert!(!found, "the secret is in {}", file.display());
    }

    // forgotten, the server is stopped and the service stands by again
    typed("/forget", "name=API_KEY".to_owned()).await;
    state(&base, "the service to stand by again", |state| {
        let service = service(state);
        let stood = service["status"]["needs"].is_string() && service["tools"] == json!([]);
        stood.then_some(())
    })
    .await;
    // typed again, it is back at work
    typed("/keep", "name=API_KEY&value=".to_owned() + SECRET).await;
    state(&base, "the service to come back", |state| {
        (service(state)["tools"].as_array()?.len() == 6).then_some(())
    })
    .await;
}

#[tokio::test]
async fn a_server_that_will_not_start_with_what_was_typed_is_said_and_waited_on() {
    let folder = tempfile::tempdir().unwrap();
    let at = folder.path();
    let servers = Servers::default();
    let thinker = stand(&servers, model(at)).await;
    // the server wants a key the page does not ask for: whatever is
    // typed, it refuses to start
    let login = "[login]\nsecrets = [\"API_KEY\"]\n";
    let command = [standin(), "--needs".to_owned(), "ANOTHER".to_owned()];
    let command: Vec<&str> = command.iter().map(String::as_str).collect();
    let tool = stand(&servers, service_with(at, "keyed", &command, login)).await;
    let me = stand(&servers, user(at, &thinker, &[("keyed", &tool)])).await;
    let _thinker = thinker.start().await.unwrap();
    let (mut tool, told) = tool.start().await.unwrap();
    let (me, _) = start_connecting(me, &["model", "keyed"]).await;
    let base = format!("http://{}", me.dashboard().unwrap());
    let page = format!("http://{}", tool.page().unwrap());

    let request = reqwest::Client::new()
        .post(format!("{page}/keep"))
        .header("origin", &page)
        .header("content-type", "application/x-www-form-urlencoded")
        .body("name=API_KEY&value=wrong");
    assert!(request.send().await.unwrap().status().is_success());
    let needs = state(
        &base,
        "the service to say its server did not start",
        |state| {
            let needs = state["services"][0]["status"]["needs"].as_str()?.to_owned();
            needs.contains("did not start").then_some(needs)
        },
    )
    .await;
    // why is the server's own words, which may hold what it was given:
    // they are said on this peer and written in no record
    assert!(needs.contains("own log"), "{needs}");
    assert!(!needs.contains("this server was given no key"), "{needs}");
    let told = told.lock().unwrap().join("\n");
    assert!(told.contains("this server was given no key"), "{told}");
    // the peer is still there, waiting for what is typed next
    let stopped = tokio::time::timeout(Duration::from_millis(100), tool.stopped());
    assert!(stopped.await.is_err());
}

#[tokio::test]
async fn a_peer_that_cannot_have_what_its_role_needs_does_not_start() {
    let folder = tempfile::tempdir().unwrap();
    let at = folder.path();
    let servers = Servers::default();
    let nowhere: SocketAddr = "127.0.0.1:1".parse().unwrap();
    let elsewhere: SocketAddr = "127.0.0.1:2".parse().unwrap();
    let me = stand(&servers, user_at(at, nowhere, &[("broken", elsewhere)])).await;
    // a server that is no MCP server is found out when somebody is
    // connected, which is when it is first run
    let tool = stand(&servers, service(at, "broken", "/nonexistent/server")).await;
    let mine = me.peer.hello("calls-broken").unwrap();
    assert!(tool.peer.connections().keep(USER, &mine).unwrap());
    let (mut tool, _) = tool.start().await.unwrap();
    let why = tokio::time::timeout(Duration::from_secs(30), tool.stopped());
    let why = why.await.unwrap().to_string();
    assert!(
        why.starts_with("the MCP server could not be started"),
        "{why}"
    );

    // a key file that is not there, and an endpoint that is no address
    let key = at.join("no-key");
    let openai = |endpoint: &str| {
        let rest = format!(
            "{PAGE}[model]\nkind = \"openai\"\nendpoint = {endpoint:?}\nname = \"m\"\n\
             key_file = {:?}\nsystem = \"Be brief.\"\npatience_seconds = 5\n",
            key.to_str().unwrap()
        );
        config(at, "model", "model", &rest)
    };
    let start = async |config: Config| stand(&servers, config).await.start().await;
    let why = start(openai("http://model.example.com/v1"))
        .await
        .unwrap_err();
    assert!(matches!(why, PeerError::Key { .. }), "{why}");
    assert!(why.to_string().contains("no-key"), "{why}");
    std::fs::write(&key, "a-key\n").unwrap();
    let why = start(openai("model.example.com")).await.unwrap_err();
    assert!(matches!(why, PeerError::Model(_)), "{why}");
    // with both, it starts, and asks nothing until it is asked
    let (mut running, _) = start(openai("http://model.example.com/v1")).await.unwrap();
    let stopped = tokio::time::timeout(Duration::from_millis(100), running.stopped());
    assert!(stopped.await.is_err());

    drop(running);

    // what a peer kept and can no longer read stops it, and is said
    let kept = at.join("model/connected");
    std::fs::create_dir_all(kept.join("user.json")).unwrap();
    let (mut running, _) = start(model(at)).await.unwrap();
    let why = tokio::time::timeout(Duration::from_secs(30), running.stopped());
    let why = why.await.unwrap();
    assert!(matches!(why, PeerError::Connect(_)), "{why}");
    std::fs::create_dir_all(at.join("me/connected/model.json")).unwrap();
    let why = me.start().await.unwrap_err();
    assert!(matches!(why, PeerError::Connect(_)), "{why}");
    assert!(why.to_string().contains("cannot be used"), "{why}");
}

#[test]
fn a_running_peer_reads_inside_the_tunnel() {
    let peer = common::reader();
    let mut hello = Hello {
        did: peer.did.clone(),
        wg_public_key: peer.wg_public_key,
        endpoint: Some("time.example.com:51820".to_owned()),
        serve_port: 2583,
        repo: peer.did,
    };
    assert!(Tunnelled.source(&hello).is_ok());
    hello.wg_public_key = "not a key".to_owned();
    let Err(why) = Tunnelled.source(&hello) else {
        panic!("a source for no key");
    };
    assert!(matches!(why, PeerError::Tunnel(_)), "{why}");
}

/// For working on the pages: a whole install in this process, with the
/// stand-in model and two stand-in servers, one of which wants a key
/// typed on its own page. It waits at its front door, on a port you
/// name, for you to connect each one, and is then left running. Not run with the other tests.
///
/// ```bash
/// GEESE_PAGE_PORT=8080 cargo test -p geese --test peer -- --ignored --nocapture
/// ```
#[tokio::test]
#[ignore = "runs until it is stopped: for looking at the pages in a browser"]
async fn an_install_to_look_at() {
    let folder = tempfile::tempdir().unwrap();
    let at = folder.path();
    let servers = Servers::default();
    let thinker = stand(&servers, model(at)).await;
    let tool = stand(&servers, service(at, "standin", &standin())).await;
    let login = "[login]\nsecrets = [\"API_KEY\"]\n";
    let command = [standin(), "--needs".to_owned(), "API_KEY".to_owned()];
    let command: Vec<&str> = command.iter().map(String::as_str).collect();
    let keyed = stand(&servers, service_with(at, "keyed", &command, login)).await;
    let named = [("standin", &tool), ("keyed", &keyed)];
    let me = stand(&servers, user(at, &thinker, &named)).await;
    println!("connect at http://{}/connect", me.peer.page());
    let others = (
        thinker.start().await.unwrap(),
        tool.start().await.unwrap(),
        keyed.start().await.unwrap(),
    );
    println!(
        "keyed's own page is at http://{}",
        others.2.0.page().unwrap()
    );
    let running = me.start().await.unwrap();
    println!("the page is at http://{}", running.0.dashboard().unwrap());
    std::future::pending::<()>().await;
}
