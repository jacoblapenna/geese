//! Every role run from a config file, as `geese run` runs it, with the
//! peers stood on an in-process wire in place of their tunnels.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a test fails by panicking"
)]

mod common;

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::Wire;
use fastatp::authz::MemoryWireGuard;
use fastatp::server::PeerServer;
use geese::cards::Card;
use geese::config::Config;
use geese::host::Host;
use geese::peer::{Ground, Peer, PeerError, Running, Say, Tempo, Tunnelled};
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

    fn source(&self, card: &Card, did: &str) -> Result<Wire, PeerError> {
        let servers = self.servers.lock().unwrap();
        let server = servers[&card.wg_public_key].clone();
        Ok(Wire::on(server, &self.key, did).0)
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
        cards: Duration::from_millis(5),
        reconcile: Duration::from_millis(50),
    }
}

fn config(folder: &Path, name: &str, role: &str, rest: &str) -> Config {
    let at = |part: &str| folder.join(part).to_str().unwrap().to_owned();
    let text = format!(
        "name = {name:?}\nrole = {role:?}\nstate = {:?}\ncards = {:?}\n\n[tunnel]\n\
         interface = \"wg0\"\nport = 51820\nendpoint = \"{name}.example.com:51820\"\n\
         serve_port = 2583\n\n{rest}",
        at(name),
        at("cards"),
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
        let running = self.peer.start(&self.floor, tempo(), say).await?;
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

fn user(folder: &Path, services: &[&str]) -> Config {
    let rest = format!(
        "[peers]\nconcierge = \"concierge\"\nmodel = \"model\"\nservices = {services:?}\n\n\
         [dashboard]\nlisten = \"127.0.0.1:{}\"\narchive = {:?}\n",
        std::env::var("GEESE_PAGE_PORT").unwrap_or_else(|_| "0".to_owned()),
        folder.join("archive").to_str().unwrap()
    );
    config(folder, "me", "user", &rest)
}

fn concierge(folder: &Path, services: &[&str]) -> Config {
    let rest = format!(
        "[peers]\nuser = \"me\"\nmodel = \"model\"\nservices = {services:?}\n\n\
         [concierge]\nrounds = 8\nstarting_within_seconds = 600\n"
    );
    config(folder, "concierge", "concierge", &rest)
}

const BETWEEN: &str = "[peers]\nuser = \"me\"\nconcierge = \"concierge\"\n\n";

fn model(folder: &Path) -> Config {
    let rest = format!("{BETWEEN}[model]\nkind = \"rote\"\n");
    config(folder, "model", "model", &rest)
}

fn service(folder: &Path, name: &str, command: &str) -> Config {
    let mut rest = format!("{BETWEEN}[server]\ncommand = [{command:?}]\npatience_seconds = 20\n");
    // where a coverage run asks an instrumented program to write
    if let Ok(profile) = std::env::var("LLVM_PROFILE_FILE") {
        rest.push_str(&format!(
            "[server.environment]\nLLVM_PROFILE_FILE = {profile:?}\n"
        ));
    }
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
async fn four_config_files_make_an_install_that_answers() {
    let folder = tempfile::tempdir().unwrap();
    let at = folder.path();
    let servers = Servers::default();
    let me = stand(&servers, user(at, &["standin"])).await;
    let desk = stand(&servers, concierge(at, &["standin"])).await;
    let thinker = stand(&servers, model(at)).await;
    let tool = stand(&servers, service(at, "standin", &standin())).await;

    // each wrote a card of public facts, with the desks its role keeps
    assert_eq!(me.peer.card().role, "user");
    let desks =
        |stood: &Stood| -> Vec<String> { stood.peer.card().desks.keys().cloned().collect() };
    assert_eq!(desks(&me), ["concierge", "standin"]);
    assert_eq!(desks(&desk), ["me", "model", "standin"]);
    assert_eq!(desks(&thinker), ["proposals"]);
    assert_eq!(desks(&tool), ["service"]);
    assert_eq!(tool.peer.card().endpoint, "standin.example.com:51820");
    assert!(at.join("cards/standin.json").exists());
    assert!(format!("{:?}", tool.peer).contains("standin"));

    // they start in any order: each waits for the cards it needs
    let (me, desk, thinker, tool) =
        tokio::join!(me.start(), desk.start(), thinker.start(), tool.start());
    let (me, told) = me.unwrap();
    let (desk, thinker, tool) = (desk.unwrap().0, thinker.unwrap().0, tool.unwrap().0);
    assert_eq!(desk.dashboard(), None);
    assert!(format!("{tool:?}").contains("Running"));
    let page = me.dashboard().unwrap();
    assert!(page.ip().is_loopback());
    let base = format!("http://{page}");
    let told = told.lock().unwrap().clone();
    assert!(
        told.contains(&format!("the dashboard is at {base}")),
        "{told:?}"
    );
    assert!(
        told.iter()
            .any(|line| line.starts_with("met \"concierge\", the concierge: did:key:"))
    );

    // and the install does the whole of what it is for
    sign_rules(&base, "standin").await;
    let done = ask_and_approve(&base, "standin").await;
    assert_eq!(done["answer"], "The tool said: honk");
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

    // every peer pinned the peers it met, and each watch keeps its place
    for (peer, met) in [
        ("me", vec!["concierge", "model", "standin"]),
        ("concierge", vec!["me", "model", "standin"]),
        ("model", vec!["me", "concierge"]),
        ("standin", vec!["me", "concierge"]),
    ] {
        for other in met {
            let pin = at.join(peer).join("pins").join(format!("{other}.json"));
            assert!(pin.exists(), "{}", pin.display());
        }
    }
    assert!(at.join("concierge/places").read_dir().unwrap().count() >= 3);
    assert!(at.join("standin/control").exists());
    drop((desk, thinker, tool));
}

#[tokio::test]
async fn a_peer_started_again_is_the_same_peer_and_drops_readers_no_longer_named() {
    let folder = tempfile::tempdir().unwrap();
    let at = folder.path();
    let start = async |services: &[&str]| {
        let servers = Servers::default();
        let me = stand(&servers, user(at, services)).await;
        let desk = stand(&servers, concierge(at, services)).await;
        let thinker = stand(&servers, model(at)).await;
        let mut tools = Vec::new();
        for name in services {
            tools.push(stand(&servers, service(at, name, &standin())).await);
        }
        let cards = (me.peer.card().clone(), desk.peer.card().clone());
        let (me, desk, thinker) = tokio::join!(me.start(), desk.start(), thinker.start());
        let mut running = vec![me.unwrap().0, desk.unwrap().0, thinker.unwrap().0];
        for tool in tools {
            running.push(tool.start().await.unwrap().0);
        }
        (running, cards)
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

    let (first, cards) = start(&["one", "two"]).await;
    let base = format!("http://{}", first[0].dashboard().unwrap());
    tools_of(&base, "one").await;
    tools_of(&base, "two").await;
    drop(first);
    assert_eq!(readers("concierge", "two").await, 2);
    assert_eq!(readers("me", "two").await, 1);

    // the same folders are the same peers, with the same desks; and the
    // service the config no longer names is read by nobody
    let (second, again) = start(&["one"]).await;
    assert_eq!(again.0.did, cards.0.did);
    assert_eq!(again.1.wg_public_key, cards.1.wg_public_key);
    assert_eq!(again.1.desks["one"], cards.1.desks["one"]);
    assert!(!again.1.desks.contains_key("two"));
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
    assert_eq!(readers("concierge", "two").await, 0);
    assert_eq!(readers("me", "two").await, 0);
    assert_eq!(readers("concierge", "one").await, 2);
    assert_eq!(readers("concierge", "model").await, 2);
    assert_eq!(readers("me", "concierge").await, 1);
}

#[tokio::test]
async fn a_peer_that_cannot_have_what_its_role_needs_does_not_start() {
    let folder = tempfile::tempdir().unwrap();
    let at = folder.path();
    let servers = Servers::default();
    let me = stand(&servers, user(at, &["broken"])).await;
    let desk = stand(&servers, concierge(at, &["broken"])).await;
    // a server that is no MCP server
    let tool = stand(&servers, service(at, "broken", "/nonexistent/server")).await;
    // its cards are there: the two it reads from opened a desk for it
    let why = tool.start().await.unwrap_err().to_string();
    assert!(
        why.starts_with("the MCP server could not be started"),
        "{why}"
    );
    drop((me, desk));

    // a key file that is not there, and an endpoint that is no address
    let key = at.join("no-key");
    let openai = |endpoint: &str| {
        let rest = format!(
            "{BETWEEN}[model]\nkind = \"openai\"\nendpoint = {endpoint:?}\nname = \"m\"\n\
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

    // a card that changed under a pinned name stops a peer at the door
    let mut forged = stand(&servers, concierge(at, &["broken"]))
        .await
        .peer
        .card()
        .clone();
    forged.did = common::reader().did;
    std::fs::write(
        at.join("cards/concierge.json"),
        serde_json::to_string(&forged).unwrap(),
    )
    .unwrap();
    let why = start(model(at)).await.unwrap_err();
    assert!(matches!(why, PeerError::Card(_)), "{why}");
    assert!(why.to_string().contains("has changed"), "{why}");
}

#[test]
fn a_running_peer_reads_inside_the_tunnel() {
    let peer = common::reader();
    let mut card = Card {
        name: "time".to_owned(),
        role: "service".to_owned(),
        did: peer.did.clone(),
        wg_public_key: peer.wg_public_key,
        endpoint: "time.example.com:51820".to_owned(),
        serve_port: 2583,
        desks: std::collections::BTreeMap::new(),
    };
    assert!(Tunnelled.source(&card, &peer.did).is_ok());
    card.wg_public_key = "not a key".to_owned();
    let Err(why) = Tunnelled.source(&card, &peer.did) else {
        panic!("a source for no key");
    };
    assert!(matches!(why, PeerError::Tunnel(_)), "{why}");
}

/// For working on the page: a whole install in this process, with the
/// stand-in model and server, left running with the dashboard on a port
/// you name. Not run with the other tests.
///
/// ```bash
/// GEESE_PAGE_PORT=8080 cargo test -p geese --test peer -- --ignored --nocapture
/// ```
#[tokio::test]
#[ignore = "runs until it is stopped: for looking at the page in a browser"]
async fn an_install_to_look_at() {
    let folder = tempfile::tempdir().unwrap();
    let at = folder.path();
    let servers = Servers::default();
    let me = stand(&servers, user(at, &["standin"])).await;
    let desk = stand(&servers, concierge(at, &["standin"])).await;
    let thinker = stand(&servers, model(at)).await;
    let tool = stand(&servers, service(at, "standin", &standin())).await;
    let (me, desk, thinker, tool) =
        tokio::join!(me.start(), desk.start(), thinker.start(), tool.start());
    let running = (
        me.unwrap().0,
        desk.unwrap(),
        thinker.unwrap(),
        tool.unwrap(),
    );
    println!("the page is at http://{}", running.0.dashboard().unwrap());
    std::future::pending::<()>().await;
}
