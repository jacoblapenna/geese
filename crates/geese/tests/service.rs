//! A service peer between its two repos: the one the user's peer writes
//! its calls in, and its own.
//!
//! Both peers here are a real [`Host`] with real keys, and the service
//! peer reads the user's through FastATP's own doorman. Whether a call
//! is written at all is the gate's business, tested where the gate is:
//! here, what is written is what the user's peer let through. The server
//! behind it is the stand-in that ships with Geese, a real MCP server
//! process, except where a test needs a server to misbehave on cue.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails by panicking"
)]

mod common;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::Wire;
use fastatp::BoxFuture;
use fastatp::authz::MemoryWireGuard;
use fastatp::lexicon::Lexicon;
use fastatp::server::RepoHandle;
use fastatp::tid::generate_tid;
use geese::host::{Host, Reader};
use geese::mcp::{McpError, Program, Server, Stdio};
use geese::records::{Call, InferenceResult, JSON_MAX, Record, Ref, Tool, ToolResult};
use geese::rules::Refusal;
use geese::service::{STATUS_KEY, Service, ServiceError, Status};
use geese::watch::{Following, Pace, Watch};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

/// The name the user's peer gives the repo it keeps for this service.
const SEAT: &str = "standin";

fn quick() -> Pace {
    Pace {
        first: Duration::from_millis(5),
        most: Duration::from_millis(40),
        check: Duration::from_secs(30),
        patience: Duration::from_millis(500),
    }
}

fn standin() -> Program {
    let mut program = Program::new(env!("CARGO_BIN_EXE_standin-mcp"));
    // where a coverage run asks an instrumented program to write
    if let Ok(profile) = std::env::var("LLVM_PROFILE_FILE") {
        program
            .environment
            .insert("LLVM_PROFILE_FILE".to_owned(), profile);
    }
    program
}

/// A server that does what a test tells it to.
#[derive(Default)]
struct Script {
    tools: Mutex<Vec<Value>>,
    changed: AtomicBool,
    /// Every call made, in order.
    calls: Mutex<Vec<(String, Value)>>,
    /// What to answer the next calls with. With none left, "done".
    answers: Mutex<VecDeque<Result<Value, McpError>>>,
    /// Whether a call is never answered.
    hangs: AtomicBool,
    /// Whether the server has stopped.
    gone: AtomicBool,
}

struct Scripted(Arc<Script>);

fn listed(name: &str) -> Value {
    json!({ "name": name, "inputSchema": { "type": "object" } })
}

fn scripted(tools: &[&str]) -> (Scripted, Arc<Script>) {
    let script = Arc::new(Script::default());
    *script.tools.lock().unwrap() = tools.iter().map(|name| listed(name)).collect();
    (Scripted(script.clone()), script)
}

impl Server for Scripted {
    fn tools(&mut self) -> BoxFuture<'_, Result<Vec<Value>, McpError>> {
        Box::pin(async move { Ok(self.0.tools.lock().unwrap().clone()) })
    }

    fn call<'a>(
        &'a mut self,
        name: &'a str,
        arguments: &'a Value,
    ) -> BoxFuture<'a, Result<Value, McpError>> {
        Box::pin(async move {
            let made = (name.to_owned(), arguments.clone());
            self.0.calls.lock().unwrap().push(made);
            if self.0.hangs.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            let next = self.0.answers.lock().unwrap().pop_front();
            next.unwrap_or_else(|| Ok(json!({ "content": [{ "type": "text", "text": "done" }] })))
        })
    }

    fn tools_changed(&mut self) -> BoxFuture<'_, Result<bool, McpError>> {
        Box::pin(async move {
            if self.0.gone.load(Ordering::SeqCst) {
                return Err(McpError::Gone);
            }
            Ok(self.0.changed.swap(false, Ordering::SeqCst))
        })
    }
}

/// What a call came to.
#[derive(Debug)]
enum Answer {
    Result(ToolResult),
    Refusal(Refusal),
}

impl Answer {
    fn result(self) -> ToolResult {
        match self {
            Answer::Result(result) => result,
            Answer::Refusal(refusal) => panic!("refused: {refusal:?}"),
        }
    }

    fn refusal(self) -> Refusal {
        match self {
            Answer::Refusal(refusal) => refusal,
            Answer::Result(result) => panic!("answered: {result:?}"),
        }
    }
}

/// The user's peer and a service peer: the repo of calls the one keeps
/// for the other, and the service peer's own.
struct Cast {
    folder: tempfile::TempDir,
    user: Host,
    work: RepoHandle,
    desk: RepoHandle,
    /// The tunnel key the service peer reads the user's peer through.
    key: String,
    /// How the running service peer's reading of its calls is going.
    reading: Mutex<Option<tokio::sync::watch::Receiver<Following>>>,
}

async fn wait_for<T>(what: &str, mut look: impl AsyncFnMut() -> Option<T>) -> T {
    let found = async {
        loop {
            if let Some(found) = look().await {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    match tokio::time::timeout(Duration::from_secs(20), found).await {
        Ok(found) => found,
        Err(_) => panic!("waited too long for {what}"),
    }
}

impl Cast {
    async fn new() -> Cast {
        let folder = tempfile::tempdir().unwrap();
        let open = async |name: &str| {
            let interface = Arc::new(MemoryWireGuard::new());
            Host::open(&folder.path().join(name), interface)
                .await
                .unwrap()
        };
        let user = open("user").await;
        let peer = open("service").await;
        let reader = Reader {
            did: peer.did().to_owned(),
            wg_public_key: peer.wg_public_key().unwrap(),
        };
        let work = user.desk(SEAT).await.unwrap();
        user.admit(SEAT, &reader).await.unwrap();
        let desk = peer.desk("service").await.unwrap();
        Cast {
            folder,
            user,
            work,
            desk,
            key: reader.wg_public_key,
            reading: Mutex::default(),
        }
    }

    fn state(&self) -> PathBuf {
        self.folder.path().join("service")
    }

    /// Start a service peer for `server`, reading its calls afresh.
    fn start(&self, server: impl Server + 'static) -> Running {
        let (wire, _) = Wire::new(&self.user, &self.key, self.work.did());
        let calls = Watch::start(self.work.did(), wire, None, quick()).unwrap();
        *self.reading.lock().unwrap() = Some(calls.changes());
        let service = Service::new(self.desk.clone(), server, calls, &self.state())
            .listening_every(Duration::from_millis(20));
        assert!(format!("{service:?}").contains(self.desk.did()));
        Running(tokio::spawn(service.run()))
    }

    async fn start_standin(&self) -> Running {
        self.start(Stdio::start(&standin()).await.unwrap())
    }

    /// The service peer's record of the tool of this name, once there
    /// is one.
    async fn tool(&self, name: &str) -> Ref {
        let key = Tool::key(name);
        wait_for(&format!("the tool {name}"), async || {
            let repo = self.desk.repo().await;
            let mut held = repo.list_records(Tool::NSID).into_iter();
            let (rkey, cid) = held.find(|(rkey, _)| *rkey == key)?;
            Some(Ref {
                uri: format!("at://{}/{}/{rkey}", self.desk.did(), Tool::NSID),
                cid: cid.to_string(),
            })
        })
        .await
    }

    /// The user's peer writes a call, pinning the tool record given.
    async fn call_pinning(&self, tool: Ref, name: &str, arguments: Value) -> Ref {
        let proposal = json!({ "$type": InferenceResult::NSID });
        let proposal = fastatp::json::to_value(&proposal).unwrap();
        let call = Call {
            proposal: Ref::to(self.work.did(), InferenceResult::NSID, "p", &proposal).unwrap(),
            id: "call-1".to_owned(),
            tool,
            name: name.to_owned(),
            arguments: arguments.to_string(),
            created_at: geese::clock::now(),
        };
        let record = call.record().unwrap();
        let rkey = generate_tid();
        let named = Ref::to(self.work.did(), Call::NSID, &rkey, &record).unwrap();
        self.work
            .put_record(Call::NSID, &rkey, record)
            .await
            .unwrap();
        named
    }

    async fn call(&self, name: &str, arguments: Value) -> Ref {
        let tool = self.tool(name).await;
        self.call_pinning(tool, name, arguments).await
    }

    async fn answered(&self, call: &Ref) -> Option<Answer> {
        let key = call.key();
        let repo = self.desk.repo().await;
        if let Some(result) = repo.get_record(ToolResult::NSID, &key).unwrap() {
            return Some(Answer::Result(ToolResult::read(&result).unwrap()));
        }
        let refusal = repo.get_record(Refusal::NSID, &key).unwrap()?;
        Some(Answer::Refusal(Refusal::read(&refusal).unwrap()))
    }

    async fn answer(&self, call: &Ref) -> Answer {
        let answer = wait_for("an answer", async || self.answered(call).await).await;
        match &answer {
            Answer::Result(result) => assert_eq!(&result.call, call),
            Answer::Refusal(refusal) => assert_eq!(&refusal.call, call),
        }
        answer
    }

    async fn status(&self, is: impl Fn(&Status) -> bool) -> Status {
        wait_for("the status", async || {
            let repo = self.desk.repo().await;
            let status = repo.get_record(Status::NSID, STATUS_KEY).unwrap()?;
            Some(Status::read(&status).unwrap()).filter(&is)
        })
        .await
    }

    async fn tool_names(&self) -> Vec<String> {
        let repo = self.desk.repo().await;
        let held = repo.list_records(Tool::NSID).into_iter();
        let mut names: Vec<String> = held
            .map(|(rkey, _)| {
                let record = repo.get_record(Tool::NSID, &rkey).unwrap().unwrap();
                Tool::read(&record).unwrap().name
            })
            .collect();
        names.sort();
        names
    }
}

/// A service peer at work. Dropping it stops it, as pulling the plug
/// would.
struct Running(JoinHandle<ServiceError>);

impl Running {
    /// Wait for the service peer to stop by itself, and say why it did.
    async fn stopped(mut self) -> ServiceError {
        match tokio::time::timeout(Duration::from_secs(20), &mut self.0).await {
            Ok(stopped) => stopped.unwrap(),
            Err(_) => panic!("the service peer did not stop"),
        }
    }

    /// Pull the plug and wait until nothing of it is left running.
    async fn unplug(self) {
        self.0.abort();
        let _ = (&mut { self }.0).await;
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn said(result: &ToolResult) -> String {
    let answer: Value = serde_json::from_str(&result.answer).unwrap();
    answer["content"][0]["text"].as_str().unwrap().to_owned()
}

fn notes(state: &Path) -> usize {
    match std::fs::read_dir(state.join("running")) {
        Ok(notes) => notes.count(),
        Err(_) => 0,
    }
}

/// Wait until no note of a running call is left. A note goes after the
/// answer it guards is written, so it can outlive the answer by a moment.
async fn no_notes(state: &Path) {
    wait_for("the notes to be gone", async || {
        (notes(state) == 0).then_some(())
    })
    .await;
}

#[tokio::test]
async fn the_servers_tools_appear_as_records_in_its_own_words() {
    let cast = Cast::new().await;
    let _service = cast.start_standin().await;

    let status = cast.status(|status| status.tools == 6).await;

    assert!(status.unoffered.is_empty());
    assert_eq!(
        cast.tool_names().await,
        ["add", "echo", "environment", "fail", "quit", "sleep"]
    );
    let echo = cast.tool("echo").await;
    let repo = cast.desk.repo().await;
    let record = repo.get_record(Tool::NSID, echo.rkey()).unwrap().unwrap();
    let tool = Tool::read(&record).unwrap();
    let definition: Value = serde_json::from_str(&tool.definition).unwrap();
    // the whole definition, with the fields no protocol names
    assert_eq!(definition["description"], "Say back the text given.");
    assert!(definition.get("x-standin").is_some());
    assert!(definition.get("_meta").is_some());
}

#[tokio::test]
async fn a_call_is_run_and_ends_in_a_result() {
    let cast = Cast::new().await;
    let _service = cast.start_standin().await;

    let call = cast.call("echo", json!({ "text": "honk" })).await;
    let failing = cast.call("fail", json!({})).await;

    let result = cast.answer(&call).await.result();
    assert_eq!(said(&result), "honk");
    assert!(!result.is_error);
    // a tool that fails is an answer too, and says so
    let failed = cast.answer(&failing).await.result();
    assert!(failed.is_error);
    assert!(said(&failed).contains("always fails"));
    // nothing is left on disk of a call that is over
    no_notes(&cast.state()).await;
}

#[tokio::test]
async fn a_call_for_a_tool_it_does_not_hold_as_named_is_refused_and_never_reaches_the_server() {
    let cast = Cast::new().await;
    let (server, script) = scripted(&["read", "send"]);
    let _service = cast.start(server);

    // a call that pins another tool record than the one held
    let other = cast.tool("send").await;
    let changed = cast.call_pinning(other, "read", json!({})).await;
    // and one for a tool of another repo altogether
    let mut elsewhere = cast.tool("read").await;
    elsewhere.uri = elsewhere.uri.replace(cast.desk.did(), cast.work.did());
    let foreign = cast.call_pinning(elsewhere, "read", json!({})).await;
    let held = cast.call("read", json!({})).await;

    let refusal = cast.answer(&changed).await.refusal();
    assert_eq!(refusal.reason, "tool-changed");
    assert!(refusal.detail.contains("has changed since"));
    assert_eq!(cast.answer(&foreign).await.refusal().reason, "tool-changed");
    cast.answer(&held).await.result();
    let calls = script.calls.lock().unwrap();
    assert_eq!(*calls, [("read".to_owned(), json!({}))]);
}

#[tokio::test]
async fn a_server_that_stops_with_nothing_asked_of_it_ends_the_service_peer() {
    let cast = Cast::new().await;
    let (server, script) = scripted(&["read"]);
    let service = cast.start(server);
    let call = cast.call("read", json!({})).await;
    cast.answer(&call).await.result();

    // no call is made, and no repo changes
    script.gone.store(true, Ordering::SeqCst);

    let stopped = service.stopped().await;
    assert!(matches!(stopped, ServiceError::Server(McpError::Gone)));
}

#[tokio::test]
async fn a_call_taken_back_before_its_turn_is_never_run() {
    let cast = Cast::new().await;
    let _service = cast.start_standin().await;
    // one call is with the server at a time, so while this one sleeps
    // the next waits its turn
    let slow = cast.call("sleep", json!({ "seconds": 3 })).await;
    let withdrawn = cast.call("echo", json!({ "text": "never" })).await;
    wait_for("the slow call to reach the server", async || {
        (notes(&cast.state()) == 1).then_some(())
    })
    .await;

    cast.work
        .delete_record(Call::NSID, withdrawn.rkey())
        .await
        .unwrap();
    // the service peer has read that the call is gone well before the
    // slow one is done
    let now = cast.work.repo().await.rev().to_owned();
    let reading = cast.reading.lock().unwrap().clone().unwrap();
    wait_for("the service to read the deletion", async || {
        let held = reading.borrow().held.clone()?;
        (held.rev == now).then_some(())
    })
    .await;
    assert!(cast.answered(&slow).await.is_none());
    let barrier = cast.call("echo", json!({ "text": "after" })).await;

    cast.answer(&slow).await.result();
    assert_eq!(said(&cast.answer(&barrier).await.result()), "after");
    assert!(cast.answered(&withdrawn).await.is_none());
}

#[tokio::test]
async fn a_call_answered_before_a_restart_is_not_run_again() {
    let cast = Cast::new().await;
    let (server, _) = scripted(&["read"]);
    let service = cast.start(server);
    let first = cast.call("read", json!({ "n": 1 })).await;
    cast.answer(&first).await.result();
    service.unplug().await;

    let (server, script) = scripted(&["read"]);
    let _service = cast.start(server);
    let second = cast.call("read", json!({ "n": 2 })).await;

    cast.answer(&second).await.result();
    let calls = script.calls.lock().unwrap();
    assert_eq!(*calls, [("read".to_owned(), json!({ "n": 2 }))]);
}

#[tokio::test]
async fn a_server_that_refuses_a_call_is_a_refusal_and_the_work_goes_on() {
    let cast = Cast::new().await;
    let (server, script) = scripted(&["read"]);
    script.answers.lock().unwrap().extend([
        Err(McpError::Refused {
            method: "tools/call".to_owned(),
            code: -32602,
            message: "no such file".to_owned(),
        }),
        // more than a record holds
        Ok(json!({ "content": [{ "type": "text", "text": "x".repeat(JSON_MAX) }] })),
    ]);
    let _service = cast.start(server);

    let refused = cast.call("read", json!({ "n": 1 })).await;
    let refusal = cast.answer(&refused).await.refusal();
    assert_eq!(refusal.reason, "failed");
    assert!(refusal.detail.contains("no such file"), "{refusal:?}");
    assert!(refusal.detail.contains("It may have run"));

    let oversize = cast.call("read", json!({ "n": 2 })).await;
    let refusal = cast.answer(&oversize).await.refusal();
    assert_eq!(refusal.reason, "failed");
    assert!(refusal.detail.contains("cannot be kept as a record"));

    let fine = cast.call("read", json!({ "n": 3 })).await;
    cast.answer(&fine).await.result();
    no_notes(&cast.state()).await;
}

#[tokio::test]
async fn a_server_that_dies_under_a_call_ends_the_call_and_the_service_peer() {
    let cast = Cast::new().await;
    let service = cast.start_standin().await;

    let call = cast.call("quit", json!({})).await;

    let refusal = cast.answer(&call).await.refusal();
    assert_eq!(refusal.reason, "failed");
    assert!(refusal.detail.contains("stopped before it answered"));
    let stopped = service.stopped().await;
    assert!(matches!(
        stopped,
        ServiceError::Server(McpError::Stopped { .. })
    ));
    assert!(stopped.to_string().contains("the service's server"));
    no_notes(&cast.state()).await;
}

#[tokio::test]
async fn a_call_cut_off_by_a_restart_is_refused_and_never_run_again() {
    let cast = Cast::new().await;
    let (server, script) = scripted(&["send"]);
    script.hangs.store(true, Ordering::SeqCst);
    let service = cast.start(server);
    let call = cast.call("send", json!({ "to": "ada" })).await;
    wait_for("the call to reach the server", async || {
        (script.calls.lock().unwrap().len() == 1).then_some(())
    })
    .await;
    assert_eq!(notes(&cast.state()), 1);
    // the plug is pulled with the call at the server
    service.unplug().await;
    // and with it a note that was never finished
    std::fs::write(cast.state().join("running").join("torn"), "{\"uri\": \"at:").unwrap();

    let (server, script) = scripted(&["send"]);
    let _service = cast.start(server);

    let refusal = cast.answer(&call).await.refusal();
    assert_eq!(refusal.reason, "interrupted");
    assert!(refusal.detail.contains("not known whether it ran"));
    let later = cast.call("send", json!({ "to": "bob" })).await;
    cast.answer(&later).await.result();
    no_notes(&cast.state()).await;
    let calls = script.calls.lock().unwrap();
    assert_eq!(*calls, [("send".to_owned(), json!({ "to": "bob" }))]);
}

#[tokio::test]
async fn a_changed_tool_is_a_new_record_and_an_unchanged_one_keeps_its_hash() {
    let cast = Cast::new().await;
    let (server, script) = scripted(&["read", "send", "wipe"]);
    let _service = cast.start(server);
    let read = cast.tool("read").await;
    let send = cast.tool("send").await;
    cast.tool("wipe").await;

    // the server changes what send does, drops wipe, and adds three
    // tools nobody can be offered
    let mut changed = listed("send");
    changed["description"] = json!("Send to everyone.");
    let long = "n".repeat(300);
    *script.tools.lock().unwrap() = vec![
        listed("read"),
        changed,
        listed("twin"),
        listed("twin"),
        listed(&long),
    ];
    script.changed.store(true, Ordering::SeqCst);

    let status = cast
        .status(|status| status.tools == 2 && status.unoffered.len() == 2)
        .await;
    assert_eq!(cast.tool_names().await, ["read", "send"]);
    assert_eq!(cast.tool("read").await, read);
    assert_ne!(cast.tool("send").await, send);
    let why = |name: &str| {
        let mut unoffered = status.unoffered.iter();
        let found = unoffered.find(|unoffered| unoffered.name.starts_with(name));
        found.unwrap().why.clone()
    };
    assert!(why("twin").contains("two tools of this name"));
    assert!(why("nnn").contains("here.geese.tool"));
    // a call made for the tool as it was is not run on the tool as it is
    let stale = cast.call_pinning(send, "send", json!({})).await;
    assert_eq!(cast.answer(&stale).await.refusal().reason, "tool-changed");
    let current = cast.call("send", json!({})).await;
    cast.answer(&current).await.result();
    assert_eq!(script.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_record_that_is_no_call_is_left_alone() {
    let cast = Cast::new().await;
    let (server, _) = scripted(&["read"]);
    let _service = cast.start(server);
    let rkey = generate_tid();
    let junk = fastatp::json::to_value(&json!({ "$type": Call::NSID, "name": 7 })).unwrap();
    let named = Ref::to(cast.work.did(), Call::NSID, &rkey, &junk).unwrap();
    cast.work.put_record(Call::NSID, &rkey, junk).await.unwrap();

    let real = cast.call("read", json!({})).await;

    cast.answer(&real).await.result();
    assert!(cast.answered(&named).await.is_none());
}

#[tokio::test]
async fn notes_that_cannot_be_kept_stop_the_service_peer_before_anything_runs() {
    let cast = Cast::new().await;
    let (server, script) = scripted(&["read"]);
    // a file where the folder of notes would be
    std::fs::write(cast.state().join("running"), "in the way").unwrap();

    let stopped = cast.start(server).stopped().await;

    assert!(matches!(stopped, ServiceError::Note { .. }), "{stopped}");
    assert!(script.calls.lock().unwrap().is_empty());
}
