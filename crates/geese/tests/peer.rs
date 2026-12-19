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
    service_with(folder, name, &[command], "")
}

/// A service peer whose server is run with `command`, with more of the
/// config file after its `[server]` table.
fn service_with(folder: &Path, name: &str, command: &[&str], more: &str) -> Config {
    let mut rest = format!("{BETWEEN}[server]\ncommand = {command:?}\npatience_seconds = 20\n");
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
    let me = stand(&servers, user(at, &["keyed"])).await;
    let desk = stand(&servers, concierge(at, &["keyed"])).await;
    let thinker = stand(&servers, model(at)).await;
    let login = "[login]\nlisten = \"127.0.0.1:0\"\nsecrets = [\"API_KEY\"]\n";
    let command = [standin(), "--needs".to_owned(), "API_KEY".to_owned()];
    let command: Vec<&str> = command.iter().map(String::as_str).collect();
    let tool = stand(&servers, service_with(at, "keyed", &command, login)).await;
    let (me, desk, thinker, tool) =
        tokio::join!(me.start(), desk.start(), thinker.start(), tool.start());
    let (me, _) = me.unwrap();
    let (tool, told) = tool.unwrap();
    let _others = (desk.unwrap(), thinker.unwrap());
    let base = format!("http://{}", me.dashboard().unwrap());
    let page = format!("http://{}", tool.login().unwrap());
    assert_eq!(me.login(), None);
    let told = told.lock().unwrap().clone();
    let line = format!("this service's own page is at {page}/");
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
    // no card, no pin and no place holds it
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
    let me = stand(&servers, user(at, &["keyed"])).await;
    let desk = stand(&servers, concierge(at, &["keyed"])).await;
    let thinker = stand(&servers, model(at)).await;
    // the server wants a key the page does not ask for: whatever is
    // typed, it refuses to start
    let login = "[login]\nlisten = \"127.0.0.1:0\"\nsecrets = [\"API_KEY\"]\n";
    let command = [standin(), "--needs".to_owned(), "ANOTHER".to_owned()];
    let command: Vec<&str> = command.iter().map(String::as_str).collect();
    let tool = stand(&servers, service_with(at, "keyed", &command, login)).await;
    let (me, desk, thinker, tool) =
        tokio::join!(me.start(), desk.start(), thinker.start(), tool.start());
    let (me, (mut tool, told)) = (me.unwrap().0, tool.unwrap());
    let _others = (desk.unwrap(), thinker.unwrap());
    let base = format!("http://{}", me.dashboard().unwrap());
    let page = format!("http://{}", tool.login().unwrap());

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

/// For working on the pages: a whole install in this process, with the
/// stand-in model and two stand-in servers, one of which wants a key
/// typed on its own page. Left running with the dashboard on a port you
/// name. Not run with the other tests.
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
    let services = ["standin", "keyed"];
    let me = stand(&servers, user(at, &services)).await;
    let desk = stand(&servers, concierge(at, &services)).await;
    let thinker = stand(&servers, model(at)).await;
    let tool = stand(&servers, service(at, "standin", &standin())).await;
    let login = "[login]\nlisten = \"127.0.0.1:0\"\nsecrets = [\"API_KEY\"]\n";
    let command = [standin(), "--needs".to_owned(), "API_KEY".to_owned()];
    let command: Vec<&str> = command.iter().map(String::as_str).collect();
    let keyed = stand(&servers, service_with(at, "keyed", &command, login)).await;
    let (me, desk, thinker, tool, keyed) = tokio::join!(
        me.start(),
        desk.start(),
        thinker.start(),
        tool.start(),
        keyed.start()
    );
    let running = (
        me.unwrap().0,
        desk.unwrap(),
        thinker.unwrap(),
        tool.unwrap(),
        keyed.unwrap().0,
    );
    println!("the page is at http://{}", running.0.dashboard().unwrap());
    println!(
        "keyed's own page is at http://{}",
        running.4.login().unwrap()
    );
    std::future::pending::<()>().await;
}
