//! A service peer among its three repos: the user's, the concierge's and
//! its own.
//!
//! Every peer here is a real [`Host`] with real keys, and the service
//! peer reads the other two through FastATP's own doorman. The server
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

use common::{Faults, Wire};
use fastatp::BoxFuture;
use fastatp::authz::MemoryWireGuard;
use fastatp::lexicon::Lexicon;
use fastatp::server::RepoHandle;
use fastatp::tid::generate_tid;
use geese::host::{Host, Reader};
use geese::mcp::{McpError, Program, Server, Stdio};
use geese::records::{Call, InferenceResult, JSON_MAX, Record, Ref, Tool, ToolResult};
use geese::rules::{
    Approval, Caller, MODE_ALLOW, MODE_ASK, MODE_BLOCK, RULES_KEY, Refusal, Rules, ToolRule,
};
use geese::service::{STATUS_KEY, Service, ServiceError, Status};
use geese::watch::{Pace, Watch};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

/// The name each of the other two gives the repo it keeps for this
/// service.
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

/// The user's peer, the concierge and a service peer, each with the repo
/// it keeps for this service.
struct Cast {
    folder: tempfile::TempDir,
    user: Host,
    control: RepoHandle,
    concierge: Host,
    work: RepoHandle,
    desk: RepoHandle,
    /// The tunnel key the service peer reads the other two through.
    key: String,
    /// What a test can do to the wire to the user's peer.
    to_user: Mutex<Arc<Faults>>,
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
        let concierge = open("concierge").await;
        let peer = open("service").await;
        let reader = Reader {
            did: peer.did().to_owned(),
            wg_public_key: peer.wg_public_key().unwrap(),
        };
        let control = user.desk(SEAT).await.unwrap();
        user.admit(SEAT, &reader).await.unwrap();
        let work = concierge.desk(SEAT).await.unwrap();
        concierge.admit(SEAT, &reader).await.unwrap();
        let desk = peer.desk("service").await.unwrap();
        Cast {
            folder,
            user,
            control,
            concierge,
            work,
            desk,
            key: reader.wg_public_key,
            to_user: Mutex::default(),
        }
    }

    fn state(&self) -> PathBuf {
        self.folder.path().join("service")
    }

    /// Start a service peer for `server`, reading both repos afresh. With
    /// `reached` false, the user's peer does not answer it.
    fn start_reaching(&self, server: impl Server + 'static, reached: bool) -> Running {
        let (wire, _) = Wire::new(&self.concierge, &self.key, self.work.did());
        let calls = Watch::start(self.work.did(), wire, None, quick()).unwrap();
        let (wire, faults) = Wire::new(&self.user, &self.key, self.control.did());
        faults.unanswered.store(!reached, Ordering::SeqCst);
        *self.to_user.lock().unwrap() = faults;
        let kept = self.state().join("control");
        let control = Watch::start_frozen(self.control.did(), wire, &kept, quick()).unwrap();
        let service = Service::new(self.desk.clone(), server, calls, control, &self.state())
            .listening_every(Duration::from_millis(20));
        assert!(format!("{service:?}").contains(self.desk.did()));
        Running(tokio::spawn(service.run()))
    }

    fn start(&self, server: impl Server + 'static) -> Running {
        self.start_reaching(server, true)
    }

    async fn start_standin(&self) -> Running {
        self.start(Stdio::start(&standin()).await.unwrap())
    }

    /// The user signs rules: each tool named with its mode, anything
    /// else blocked, and the concierge's repo as the one caller.
    async fn rules(&self, tools: &[(&str, &str)]) {
        self.rules_as(|_| {}, tools).await;
    }

    async fn rules_as(&self, change: impl FnOnce(&mut Rules), tools: &[(&str, &str)]) {
        let tools = tools.iter().map(|(name, mode)| ToolRule {
            name: (*name).to_owned(),
            mode: (*mode).to_owned(),
        });
        let mut rules = Rules {
            service: self.desk.did().to_owned(),
            callers: vec![Caller::of(self.work.did())],
            tools: tools.collect(),
            otherwise: MODE_BLOCK.to_owned(),
            fresh_for_seconds: None,
            created_at: geese::clock::now(),
        };
        change(&mut rules);
        let record = rules.record().unwrap();
        self.control
            .put_record(Rules::NSID, RULES_KEY, record)
            .await
            .unwrap();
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

    /// The concierge calls a tool, pinning the tool record given.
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

    /// The user answers a call.
    async fn approve(&self, call: &Ref, approved: bool) {
        let approval = Approval {
            call: call.clone(),
            approved,
            created_at: geese::clock::now(),
        };
        let record = approval.record().unwrap();
        self.control
            .put_record(Approval::NSID, &Approval::key(call), record)
            .await
            .unwrap();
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
async fn an_allowed_call_is_run_and_ends_in_a_result() {
    let cast = Cast::new().await;
    cast.rules(&[("echo", MODE_ALLOW), ("fail", MODE_ALLOW)])
        .await;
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
    // and the status names the state of the user's repo it decided from
    let rev = cast.control.repo().await.rev().to_owned();
    cast.status(|status| status.user_rev.as_deref() == Some(&rev))
        .await;
}

#[tokio::test]
async fn a_call_the_rules_do_not_allow_ends_in_a_refusal_and_never_reaches_the_server() {
    let cast = Cast::new().await;
    let (server, script) = scripted(&["read", "send", "wipe"]);
    cast.rules(&[("read", MODE_ALLOW), ("wipe", MODE_BLOCK)])
        .await;
    let _service = cast.start(server);

    let blocked = cast.call("wipe", json!({})).await;
    // a tool the rules do not name is blocked too, by these rules
    let unnamed = cast.call("send", json!({})).await;
    // a call that pins another tool record than the one held
    let other = cast.tool("send").await;
    let changed = cast.call_pinning(other, "read", json!({})).await;
    let allowed = cast.call("read", json!({})).await;

    assert_eq!(cast.answer(&blocked).await.refusal().reason, "blocked");
    assert_eq!(cast.answer(&unnamed).await.refusal().reason, "blocked");
    let refusal = cast.answer(&changed).await.refusal();
    assert_eq!(refusal.reason, "tool-changed");
    assert!(refusal.detail.contains("has changed since"));
    cast.answer(&allowed).await.result();
    let calls = script.calls.lock().unwrap();
    assert_eq!(*calls, [("read".to_owned(), json!({}))]);
}

#[tokio::test]
async fn with_no_rules_or_rules_for_another_caller_nothing_runs() {
    let cast = Cast::new().await;
    let (server, script) = scripted(&["read"]);
    // the user's repo is there and holds no rules
    let nothing = fastatp::json::to_value(&json!({ "$type": "com.example.note" })).unwrap();
    cast.control
        .put_record("com.example.note", "a", nothing)
        .await
        .unwrap();
    let _service = cast.start(server);

    let unruled = cast.call("read", json!({})).await;
    assert_eq!(cast.answer(&unruled).await.refusal().reason, "no-rules");

    // rules that name another repo as the caller
    let stranger = cast.user.did().to_owned();
    cast.rules_as(
        |rules| rules.callers = vec![Caller::of(stranger)],
        &[("read", MODE_ALLOW)],
    )
    .await;
    let rev = cast.control.repo().await.rev().to_owned();
    cast.status(|status| status.user_rev.as_deref() == Some(&rev))
        .await;
    let uninvited = cast.call("read", json!({})).await;
    assert_eq!(cast.answer(&uninvited).await.refusal().reason, "caller");

    // rules for another service
    let other = cast.work.did().to_owned();
    cast.rules_as(|rules| rules.service = other, &[("read", MODE_ALLOW)])
        .await;
    let rev = cast.control.repo().await.rev().to_owned();
    cast.status(|status| status.user_rev.as_deref() == Some(&rev))
        .await;
    let misdirected = cast.call("read", json!({})).await;
    let refusal = cast.answer(&misdirected).await.refusal();
    assert_eq!(refusal.reason, "other-service");
    assert!(script.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_call_that_needs_approval_waits_for_the_users_signature() {
    let cast = Cast::new().await;
    let (server, script) = scripted(&["read", "send"]);
    cast.rules(&[("read", MODE_ALLOW), ("send", MODE_ASK)])
        .await;
    let _service = cast.start(server);

    let waiting = cast.call("send", json!({ "to": "ada" })).await;
    let denied = cast.call("send", json!({ "to": "bob" })).await;
    // calls are taken in order, so once this later one is answered the
    // two before it have been looked at and left
    let later = cast.call("read", json!({})).await;
    cast.answer(&later).await.result();
    assert!(cast.answered(&waiting).await.is_none());
    assert!(cast.answered(&denied).await.is_none());

    cast.approve(&denied, false).await;
    assert_eq!(cast.answer(&denied).await.refusal().reason, "denied");
    assert!(cast.answered(&waiting).await.is_none());

    cast.approve(&waiting, true).await;
    cast.answer(&waiting).await.result();
    let calls = script.calls.lock().unwrap();
    let sent = [
        ("read".to_owned(), json!({})),
        ("send".to_owned(), json!({ "to": "ada" })),
    ];
    assert_eq!(*calls, sent);
}

#[tokio::test]
async fn a_server_that_stops_with_nothing_asked_of_it_ends_the_service_peer() {
    let cast = Cast::new().await;
    let (server, script) = scripted(&["read"]);
    cast.rules(&[("read", MODE_ALLOW)]).await;
    let service = cast.start(server);
    let call = cast.call("read", json!({})).await;
    cast.answer(&call).await.result();

    // no call is made, and no repo changes
    script.gone.store(true, Ordering::SeqCst);

    let stopped = service.stopped().await;
    assert!(matches!(stopped, ServiceError::Server(McpError::Gone)));
}

#[tokio::test]
async fn withdrawing_a_tool_in_the_rules_stops_the_next_call_to_it() {
    let cast = Cast::new().await;
    cast.rules(&[("echo", MODE_ALLOW)]).await;
    let _service = cast.start_standin().await;
    let before = cast.call("echo", json!({ "text": "one" })).await;
    assert_eq!(said(&cast.answer(&before).await.result()), "one");

    // the user changes one word
    cast.rules(&[("echo", MODE_BLOCK)]).await;
    let rev = cast.control.repo().await.rev().to_owned();
    cast.status(|status| status.user_rev.as_deref() == Some(&rev))
        .await;
    let after = cast.call("echo", json!({ "text": "two" })).await;
    assert_eq!(cast.answer(&after).await.refusal().reason, "blocked");

    // or deletes the rules altogether
    cast.control
        .delete_record(Rules::NSID, RULES_KEY)
        .await
        .unwrap();
    let rev = cast.control.repo().await.rev().to_owned();
    cast.status(|status| status.user_rev.as_deref() == Some(&rev))
        .await;
    let last = cast.call("echo", json!({ "text": "three" })).await;
    assert_eq!(cast.answer(&last).await.refusal().reason, "no-rules");
}

#[tokio::test]
async fn a_call_the_concierge_took_back_is_never_run() {
    let cast = Cast::new().await;
    let (server, script) = scripted(&["read", "send"]);
    cast.rules(&[("read", MODE_ALLOW), ("send", MODE_ASK)])
        .await;
    let _service = cast.start(server);
    let withdrawn = cast.call("send", json!({})).await;
    let barrier = cast.call("read", json!({ "n": 1 })).await;
    cast.answer(&barrier).await.result();

    cast.work
        .delete_record(Call::NSID, withdrawn.rkey())
        .await
        .unwrap();
    // an approval that arrives for it afterwards approves nothing
    cast.approve(&withdrawn, true).await;
    let barrier = cast.call("read", json!({ "n": 2 })).await;
    cast.answer(&barrier).await.result();

    assert!(cast.answered(&withdrawn).await.is_none());
    let calls = script.calls.lock().unwrap();
    assert!(calls.iter().all(|(name, _)| name == "read"));
}

#[tokio::test]
async fn nothing_is_decided_before_the_users_repo_has_been_read() {
    let cast = Cast::new().await;
    let (server, script) = scripted(&["read"]);
    cast.rules(&[("read", MODE_ALLOW)]).await;
    // the user's peer is out of reach, and nothing was ever kept
    let _service = cast.start_reaching(server, false);
    let status = cast.status(|status| status.tools == 1).await;
    assert_eq!(status.user_rev, None);

    let call = cast.call("read", json!({})).await;
    // long enough for the service peer to have looked at it many times
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(cast.answered(&call).await.is_none());

    // and it is not refused for want of rules it has not read: it runs
    // when the user's peer can be reached
    let to_user = cast.to_user.lock().unwrap().clone();
    to_user.unanswered.store(false, Ordering::SeqCst);
    cast.answer(&call).await.result();
    assert_eq!(script.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn the_rules_kept_on_disk_decide_while_the_user_is_out_of_reach() {
    let cast = Cast::new().await;
    let (server, _) = scripted(&["read"]);
    cast.rules(&[("read", MODE_ALLOW)]).await;
    let service = cast.start(server);
    let first = cast.call("read", json!({ "n": 1 })).await;
    cast.answer(&first).await.result();
    service.unplug().await;

    // started again, with the user's peer gone
    let (server, script) = scripted(&["read"]);
    let _service = cast.start_reaching(server, false);
    let second = cast.call("read", json!({ "n": 2 })).await;

    cast.answer(&second).await.result();
    // the call answered before the restart was not run again
    let calls = script.calls.lock().unwrap();
    assert_eq!(*calls, [("read".to_owned(), json!({ "n": 2 }))]);
}

#[tokio::test]
async fn rules_go_stale_when_the_user_stops_showing_up() {
    let cast = Cast::new().await;
    let (server, script) = scripted(&["read"]);
    cast.rules_as(
        |rules| rules.fresh_for_seconds = Some(1),
        &[("read", MODE_ALLOW)],
    )
    .await;
    let _service = cast.start(server);
    let rev = cast.control.repo().await.rev().to_owned();
    cast.status(|status| status.user_rev.as_deref() == Some(&rev))
        .await;

    // the user signs nothing for longer than the rules allow
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let late = cast.call("read", json!({})).await;
    assert_eq!(cast.answer(&late).await.refusal().reason, "stale");
    assert!(script.calls.lock().unwrap().is_empty());

    // any commit of the user's renews them
    cast.rules_as(
        |rules| rules.fresh_for_seconds = Some(3600),
        &[("read", MODE_ALLOW)],
    )
    .await;
    let rev = cast.control.repo().await.rev().to_owned();
    cast.status(|status| status.user_rev.as_deref() == Some(&rev))
        .await;
    let renewed = cast.call("read", json!({})).await;
    cast.answer(&renewed).await.result();
}

#[tokio::test]
async fn a_server_that_refuses_a_call_is_a_refusal_and_the_work_goes_on() {
    let cast = Cast::new().await;
    let (server, script) = scripted(&["read"]);
    cast.rules(&[("read", MODE_ALLOW)]).await;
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
    cast.rules(&[("quit", MODE_ALLOW)]).await;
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
    cast.rules(&[("send", MODE_ALLOW)]).await;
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
    cast.rules(&[("read", MODE_ALLOW), ("send", MODE_ALLOW)])
        .await;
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
    cast.rules(&[("read", MODE_ALLOW)]).await;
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
    cast.rules(&[("read", MODE_ALLOW)]).await;
    // a file where the folder of notes would be
    std::fs::write(cast.state().join("running"), "in the way").unwrap();

    let stopped = cast.start(server).stopped().await;

    assert!(matches!(stopped, ServiceError::Note { .. }), "{stopped}");
    assert!(script.calls.lock().unwrap().is_empty());
}
