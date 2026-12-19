//! The whole cast at work: the user's peer, the concierge, a model peer
//! and service peers, an ask becoming an answer.
//!
//! Every peer is a real [`Host`] with real keys, and each reads the
//! others through FastATP's own doorman. The model is the rule-following
//! stand-in, and the services are the stand-in MCP server that ships
//! with Geese, a real process. Where a model peer has to misbehave on
//! cue, the test writes into the model peer's repo itself.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails by panicking"
)]

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::Wire;
use fastatp::BoxFuture;
use fastatp::authz::MemoryWireGuard;
use fastatp::lexicon::Lexicon;
use fastatp::mirror::RepoMirror;
use fastatp::resolver::KeyResolver;
use fastatp::server::RepoHandle;
use fastatp::tid::generate_tid;
use geese::concierge::{
    Concierge, ConciergeError, STATE_DONE, STATE_STOPPED, STATE_WORKING, Work, shown_names,
};
use geese::custody::{self, Records};
use geese::host::{Host, Reader};
use geese::inference::{Conversation, Inference, Model, ModelError, Proposal, Rote};
use geese::mcp::{Program, Stdio};
use geese::records::{
    Ask, Call, InferenceRequest, InferenceResult, ProposedCall, Record, Ref, ToolResult,
};
use geese::rules::{
    Approval, Caller, MODE_ALLOW, MODE_ASK, MODE_BLOCK, RULES_KEY, Refusal, Rules, ToolRule,
};
use geese::service::Service;
use geese::watch::{Following, Pace, Watch};
use tokio::task::JoinHandle;

const WORDS: &str = r#"Please echo {"text": "honk"} for me."#;

fn quick() -> Pace {
    Pace {
        first: Duration::from_millis(5),
        most: Duration::from_millis(40),
        check: Duration::from_secs(30),
        patience: Duration::from_secs(30),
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

async fn wait_for<T>(what: &str, mut look: impl AsyncFnMut() -> Option<T>) -> T {
    let found = async {
        loop {
            if let Some(found) = look().await {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    match tokio::time::timeout(Duration::from_secs(30), found).await {
        Ok(found) => found,
        Err(_) => panic!("waited too long for {what}"),
    }
}

/// A model that cannot be reached.
struct Down;

impl Model for Down {
    fn name(&self) -> &str {
        "down"
    }

    fn propose<'a>(
        &'a mut self,
        _: &'a Conversation,
    ) -> BoxFuture<'a, Result<Proposal, ModelError>> {
        Box::pin(async {
            Err(ModelError::Unreachable {
                url: "https://example.com/v1".to_owned(),
                reason: "nobody home".to_owned(),
            })
        })
    }
}

/// A task that ends with the test.
struct Running<E>(JoinHandle<E>);

impl<E> Drop for Running<E> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// One service peer, and the repo each of the other two keeps for it.
struct Seat {
    name: String,
    host: Host,
    /// The user's rules and approvals for this service.
    control: RepoHandle,
    /// The concierge's calls to this service.
    work: RepoHandle,
    /// The service peer's own repo.
    desk: RepoHandle,
    key: String,
}

struct Cast {
    folder: tempfile::TempDir,
    user: Host,
    /// Where the user asks.
    asks: RepoHandle,
    concierge: Host,
    /// The concierge's tunnel key.
    key: String,
    /// Where the concierge says how each ask stands.
    report: RepoHandle,
    /// Where the concierge asks the model.
    requests: RepoHandle,
    model: Host,
    model_key: String,
    proposals: RepoHandle,
    seats: Vec<Seat>,
    /// How each running service peer's reading of its calls is going.
    reading: Mutex<Vec<tokio::sync::watch::Receiver<Following>>>,
}

async fn open(folder: &tempfile::TempDir, name: &str) -> (Host, Reader) {
    let interface = Arc::new(MemoryWireGuard::new());
    let host = Host::open(&folder.path().join(name), interface)
        .await
        .unwrap();
    let reader = Reader {
        did: host.did().to_owned(),
        wg_public_key: host.wg_public_key().unwrap(),
    };
    (host, reader)
}

impl Cast {
    /// The cast with a service peer of each name given.
    async fn new(services: &[&str]) -> Cast {
        let folder = tempfile::tempdir().unwrap();
        let (user, _) = open(&folder, "user").await;
        let (concierge, concierge_reads) = open(&folder, "concierge").await;
        let (model, model_reads) = open(&folder, "model").await;
        let asks = user.desk("concierge").await.unwrap();
        user.admit("concierge", &concierge_reads).await.unwrap();
        let report = concierge.desk("user").await.unwrap();
        let requests = concierge.desk("model").await.unwrap();
        concierge.admit("model", &model_reads).await.unwrap();
        let proposals = model.desk("proposals").await.unwrap();
        model.admit("proposals", &concierge_reads).await.unwrap();
        let mut seats = Vec::new();
        for name in services {
            let (host, reads) = open(&folder, name).await;
            let control = user.desk(name).await.unwrap();
            user.admit(name, &reads).await.unwrap();
            let work = concierge.desk(name).await.unwrap();
            concierge.admit(name, &reads).await.unwrap();
            let desk = host.desk("service").await.unwrap();
            host.admit("service", &concierge_reads).await.unwrap();
            seats.push(Seat {
                name: (*name).to_owned(),
                host,
                control,
                work,
                desk,
                key: reads.wg_public_key,
            });
        }
        Cast {
            folder,
            user,
            asks,
            concierge,
            key: concierge_reads.wg_public_key,
            report,
            requests,
            model,
            model_key: model_reads.wg_public_key,
            proposals,
            seats,
            reading: Mutex::default(),
        }
    }

    /// The concierge, reading every repo afresh.
    fn concierge(&self) -> Concierge {
        let watch = |host: &Host, did: &str| {
            let (wire, _) = Wire::new(host, &self.key, did);
            Watch::start(did, wire, None, quick()).unwrap()
        };
        let mut concierge = Concierge::new(
            watch(&self.user, self.asks.did()),
            self.report.clone(),
            self.requests.clone(),
            watch(&self.model, self.proposals.did()),
        );
        for seat in &self.seats {
            let service = watch(&seat.host, seat.desk.did());
            concierge = concierge.with_service(&seat.name, seat.work.clone(), service);
        }
        concierge
    }

    fn start_concierge(&self) -> Running<ConciergeError> {
        let concierge = self.concierge();
        assert!(format!("{concierge:?}").contains(self.asks.did()));
        Running(tokio::spawn(concierge.run()))
    }

    fn start_model(
        &self,
        model: impl Model + 'static,
    ) -> Running<geese::inference::InferenceError> {
        let (wire, _) = Wire::new(&self.concierge, &self.model_key, self.requests.did());
        let requests = Watch::start(self.requests.did(), wire, None, quick()).unwrap();
        Running(tokio::spawn(
            Inference::new(self.proposals.clone(), model, requests).run(),
        ))
    }

    /// Start every service peer on the stand-in server.
    async fn start_services(&self) -> Vec<Running<geese::service::ServiceError>> {
        let mut running = Vec::new();
        for seat in &self.seats {
            let (wire, _) = Wire::new(&self.concierge, &seat.key, seat.work.did());
            let calls = Watch::start(seat.work.did(), wire, None, quick()).unwrap();
            self.reading.lock().unwrap().push(calls.changes());
            let (wire, _) = Wire::new(&self.user, &seat.key, seat.control.did());
            let state = self.folder.path().join(&seat.name);
            let control =
                Watch::start_frozen(seat.control.did(), wire, &state.join("control"), quick())
                    .unwrap();
            let server = Stdio::start(&standin()).await.unwrap();
            let service = Service::new(seat.desk.clone(), server, calls, control, &state)
                .listening_every(Duration::from_millis(20));
            running.push(Running(tokio::spawn(service.run())));
        }
        running
    }

    /// The user signs rules for every service: each tool named with its
    /// mode, anything else blocked.
    async fn rules(&self, tools: &[(&str, &str)]) {
        for seat in &self.seats {
            let tools = tools.iter().map(|(name, mode)| ToolRule {
                name: (*name).to_owned(),
                mode: (*mode).to_owned(),
            });
            let rules = Rules {
                service: seat.desk.did().to_owned(),
                callers: vec![Caller::of(seat.work.did())],
                tools: tools.collect(),
                otherwise: MODE_BLOCK.to_owned(),
                fresh_for_seconds: None,
                created_at: geese::clock::now(),
            };
            seat.control
                .put_record(Rules::NSID, RULES_KEY, rules.record().unwrap())
                .await
                .unwrap();
        }
    }

    /// The user asks.
    async fn ask(&self, words: &str) -> Ref {
        let ask = Ask {
            text: words.to_owned(),
            created_at: geese::clock::now(),
        };
        let record = ask.record().unwrap();
        let rkey = generate_tid();
        let named = Ref::to(self.asks.did(), Ask::NSID, &rkey, &record).unwrap();
        self.asks
            .put_record(Ask::NSID, &rkey, record)
            .await
            .unwrap();
        named
    }

    /// How the work for an ask stands, once `is` holds of it.
    async fn work(&self, ask: &Ref, is: impl Fn(&Work) -> bool) -> Work {
        wait_for("the work to get there", async || {
            let repo = self.report.repo().await;
            let record = repo.get_record(Work::NSID, &ask.key()).unwrap()?;
            let work = Work::read(&record).unwrap();
            assert_eq!(&work.ask, ask);
            is(&work).then_some(work)
        })
        .await
    }

    async fn ended(&self, ask: &Ref) -> Work {
        self.work(ask, |work| work.state != STATE_WORKING).await
    }

    /// What the model's answer says.
    async fn answer(&self, work: &Work) -> InferenceResult {
        let answer = work.answer.as_ref().expect("an answer");
        let repo = self.proposals.repo().await;
        let record = repo.get_record(InferenceResult::NSID, answer.rkey());
        InferenceResult::read(&record.unwrap().unwrap()).unwrap()
    }

    /// Every request the concierge has made of the model, oldest first.
    async fn asked(&self) -> Vec<(Ref, InferenceRequest)> {
        let repo = self.requests.repo().await;
        let held = repo.list_records(InferenceRequest::NSID).into_iter();
        let read = held.map(|(rkey, _)| {
            let record = repo.get_record(InferenceRequest::NSID, &rkey).unwrap();
            let record = record.unwrap();
            let named =
                Ref::to(self.requests.did(), InferenceRequest::NSID, &rkey, &record).unwrap();
            (named, InferenceRequest::read(&record).unwrap())
        });
        read.collect()
    }

    /// Every call the concierge has made of a service, oldest first.
    async fn calls(&self, seat: usize) -> Vec<(Ref, Call)> {
        let work = &self.seats[seat].work;
        let repo = work.repo().await;
        let held = repo.list_records(Call::NSID).into_iter();
        let read = held.map(|(rkey, _)| {
            let record = repo.get_record(Call::NSID, &rkey).unwrap().unwrap();
            let named = Ref::to(work.did(), Call::NSID, &rkey, &record).unwrap();
            (named, Call::read(&record).unwrap())
        });
        read.collect()
    }

    async fn first_call(&self, seat: usize) -> (Ref, Call) {
        wait_for("a call", async || self.calls(seat).await.into_iter().next()).await
    }

    /// Wait until a service peer has read the concierge's calls as they
    /// are now, a deletion included.
    async fn calls_read(&self, seat: usize) {
        let now = self.seats[seat].work.repo().await.rev().to_owned();
        let reading = self.reading.lock().unwrap()[seat].clone();
        wait_for("the service to read its calls", async || {
            let held = reading.borrow().held.clone()?;
            (held.rev == now).then_some(())
        })
        .await;
    }

    /// The user answers a call.
    async fn approve(&self, seat: usize, call: &Ref) {
        let approval = Approval {
            call: call.clone(),
            approved: true,
            created_at: geese::clock::now(),
        };
        self.seats[seat]
            .control
            .put_record(
                Approval::NSID,
                &Approval::key(call),
                approval.record().unwrap(),
            )
            .await
            .unwrap();
    }

    /// The model peer writes `proposal` as its answer to `request`.
    async fn propose(&self, request: &Ref, proposal: &InferenceResult) {
        self.proposals
            .put_record(
                InferenceResult::NSID,
                &request.key(),
                proposal.record().unwrap(),
            )
            .await
            .unwrap();
    }

    /// The concierge's first request to the model, once it is there.
    async fn first_request(&self) -> (Ref, InferenceRequest) {
        wait_for("a request", async || self.asked().await.into_iter().next()).await
    }

    /// Every record of every repo, as a reader who verified each holds
    /// them.
    async fn records(&self) -> Records {
        let mut records = Records::new();
        let mut repos = vec![&self.asks, &self.requests, &self.proposals, &self.report];
        for seat in &self.seats {
            repos.extend([&seat.work, &seat.desk, &seat.control]);
        }
        for repo in repos {
            let mut mirror = RepoMirror::new(repo.did(), KeyResolver);
            let car = repo.repo().await.export_car().unwrap();
            mirror.load_checkpoint(&car).await.unwrap();
            custody::read(&mirror, &mut records).unwrap();
        }
        records
    }
}

fn says(request: &Ref, finish: &str, calls: &[(&str, &str)]) -> InferenceResult {
    let calls = calls.iter().map(|(id, name)| ProposedCall {
        id: (*id).to_owned(),
        name: (*name).to_owned(),
        arguments: "{}".to_owned(),
    });
    InferenceResult {
        request: request.clone(),
        model: "scripted".to_owned(),
        text: Some("So far.".to_owned()),
        calls: calls.collect(),
        finish: finish.to_owned(),
        error: None,
        created_at: geese::clock::now(),
    }
}

#[tokio::test]
async fn an_ask_becomes_an_answer_and_its_call_walks_back_to_the_words() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ALLOW)]).await;
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let _concierge = cast.start_concierge();

    let ask = cast.ask(WORDS).await;

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_DONE);
    assert_eq!(work.detail, "the model answered");
    let answer = cast.answer(&work).await;
    assert_eq!(answer.text.as_deref(), Some("The tool said: honk"));

    // the model was asked twice: the words, then the words and the result
    let asked = cast.asked().await;
    assert_eq!(asked.len(), 2);
    let (_, first) = &asked[0];
    assert_eq!((&first.said, first.words.as_str()), (&ask, WORDS));
    let names: Vec<&str> = first.tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(names.len(), 6);
    assert!(names.contains(&"echo"));
    let (_, second) = &asked[1];
    assert_eq!(second.results.len(), 1);
    assert!(second.refusals.is_empty());

    // one call was made, and it is the one the result answers
    let calls = cast.calls(0).await;
    assert_eq!(calls.len(), 1);
    let (named, call) = &calls[0];
    assert_eq!(call.name, "echo");
    assert_eq!(call.arguments, r#"{"text":"honk"}"#);
    assert_eq!(second.results[0].call, *named);
    assert_eq!(second.after.as_ref(), Some(&call.proposal));

    // and it walks back, through records four peers signed, to the words
    let records = cast.records().await;
    let trace = custody::trace(named, &records).unwrap();
    assert_eq!(trace.words(), WORDS);
    assert_eq!(trace.user, cast.asks.did());
    assert_eq!(trace.asker, cast.requests.did());
    assert_eq!(trace.model, cast.proposals.did());
    assert_eq!(trace.concierge, cast.seats[0].work.did());
    assert_eq!(trace.service, cast.seats[0].desk.did());
    assert_eq!(trace.rounds, 1);
}

#[tokio::test]
async fn a_call_the_user_has_to_sign_waits_for_the_signature() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ASK)]).await;
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let _concierge = cast.start_concierge();
    let ask = cast.ask(WORDS).await;

    let waiting = "waiting on 1 of 1 calls to be answered";
    let work = cast.work(&ask, |work| work.detail == waiting).await;
    assert_eq!((work.state.as_str(), &work.answer), (STATE_WORKING, &None));
    let (call, _) = cast.first_call(0).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(cast.asked().await.len(), 1);

    cast.approve(0, &call).await;

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_DONE);
    let answer = cast.answer(&work).await;
    assert_eq!(answer.text.as_deref(), Some("The tool said: honk"));
}

#[tokio::test]
async fn a_refused_call_is_told_to_the_model_and_the_work_goes_on() {
    let cast = Cast::new(&["standin"]).await;
    // the user's rules name no tool, so every tool is blocked
    cast.rules(&[]).await;
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let _concierge = cast.start_concierge();

    let ask = cast.ask(WORDS).await;

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_DONE);
    let answer = cast.answer(&work).await;
    let said = answer.text.unwrap();
    assert!(
        said.starts_with("A call I proposed has no result: "),
        "{said}"
    );
    let asked = cast.asked().await;
    let (_, second) = &asked[1];
    assert!(second.results.is_empty());
    let carried = &second.refusals[0];
    assert_eq!(carried.reason, "blocked");
    assert_eq!(carried.refusal.collection(), Refusal::NSID);
    // nothing ran
    let desk = cast.seats[0].desk.repo().await;
    assert!(desk.list_records(ToolResult::NSID).is_empty());
    drop(desk);
    // and the refusal the model was shown is the one the service signed
    let (call, _) = cast.first_call(0).await;
    custody::trace(&call, &cast.records().await).unwrap();
}

#[tokio::test]
async fn two_services_with_a_tool_of_one_name_are_told_apart() {
    let cast = Cast::new(&["one", "two"]).await;
    cast.rules(&[("echo", MODE_ALLOW)]).await;
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let _concierge = cast.start_concierge();

    let ask = cast
        .ask(r#"Please use two_echo with {"text": "honk"}."#)
        .await;

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_DONE, "{}", work.detail);
    let (_, first) = cast.first_request().await;
    let names: Vec<&str> = first.tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(names.len(), 12);
    assert!(names.contains(&"one_echo") && names.contains(&"two_echo"));
    // the call went to the second service, under that service's own name
    assert!(cast.calls(0).await.is_empty());
    let calls = cast.calls(1).await;
    assert_eq!(calls[0].1.name, "echo");
    assert_eq!(calls[0].1.tool.did(), cast.seats[1].desk.did());
    custody::trace(&calls[0].0, &cast.records().await).unwrap();
}

#[tokio::test]
async fn an_ask_taken_back_stops_and_its_waiting_call_is_deleted() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ASK)]).await;
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let _concierge = cast.start_concierge();
    let ask = cast.ask(WORDS).await;
    let (call, _) = cast.first_call(0).await;

    cast.asks
        .delete_record(Ask::NSID, ask.rkey())
        .await
        .unwrap();

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_STOPPED);
    assert_eq!(work.detail, "the user took the ask back");
    assert!(cast.calls(0).await.is_empty());
    // an approval that arrives once the service has seen the call go
    // approves nothing
    cast.calls_read(0).await;
    cast.approve(0, &call).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let desk = cast.seats[0].desk.repo().await;
    assert!(desk.list_records(ToolResult::NSID).is_empty());
    assert_eq!(cast.asked().await.len(), 1);
}

#[tokio::test]
async fn a_concierge_started_again_carries_on_and_writes_nothing_twice() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ASK)]).await;
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let concierge = cast.start_concierge();
    let ask = cast.ask(WORDS).await;
    let (call, _) = cast.first_call(0).await;

    // it stops with a call waiting, and the user signs while it is down
    drop(concierge);
    cast.approve(0, &call).await;
    let _concierge = cast.start_concierge();

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_DONE);
    assert_eq!(cast.asked().await.len(), 2);
    assert_eq!(cast.calls(0).await.len(), 1);

    // and once more, with the work done: nothing is written at all
    let before = cast.report.repo().await.rev().to_owned();
    let _again = cast.start_concierge();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(cast.asked().await.len(), 2);
    assert_eq!(cast.calls(0).await.len(), 1);
    assert_eq!(cast.report.repo().await.rev().to_owned(), before);
}

#[tokio::test]
async fn an_ask_too_old_to_start_is_never_started() {
    let cast = Cast::new(&["standin"]).await;
    let ask = cast.ask(WORDS).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    let concierge = cast.concierge().starting_within(Duration::from_millis(1));
    let _concierge = Running(tokio::spawn(concierge.run()));

    let work = cast.ended(&ask).await;

    assert_eq!(work.state, STATE_STOPPED);
    assert!(work.detail.contains("never started"), "{}", work.detail);
    assert!(cast.asked().await.is_empty());
}

#[tokio::test]
async fn an_ask_whose_key_is_no_time_is_never_started() {
    let cast = Cast::new(&[]).await;
    let ask = Ask {
        text: WORDS.to_owned(),
        created_at: geese::clock::now(),
    };
    let record = ask.record().unwrap();
    let named = Ref::to(cast.asks.did(), Ask::NSID, "whenever", &record).unwrap();
    cast.asks
        .put_record(Ask::NSID, "whenever", record)
        .await
        .unwrap();
    let _concierge = cast.start_concierge();

    let work = cast.ended(&named).await;

    assert_eq!(work.state, STATE_STOPPED);
    assert!(work.detail.contains("not a time"), "{}", work.detail);
}

#[tokio::test]
async fn work_waits_for_a_service_that_has_not_been_read() {
    let cast = Cast::new(&["standin"]).await;
    // the service peer is not running: its repo was never written
    let _model = cast.start_model(Rote);
    let _concierge = cast.start_concierge();

    let ask = cast.ask(WORDS).await;

    let waiting = r#"waiting to read what the service "standin" offers"#;
    cast.work(&ask, |work| work.detail == waiting).await;
    assert!(cast.asked().await.is_empty());

    cast.rules(&[("echo", MODE_ALLOW)]).await;
    let _services = cast.start_services().await;
    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_DONE);
}

#[tokio::test]
async fn work_that_keeps_proposing_calls_is_stopped_at_the_limit() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ALLOW)]).await;
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let concierge = cast.concierge().with_rounds(1);
    let _concierge = Running(tokio::spawn(concierge.run()));

    let ask = cast.ask(WORDS).await;

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_STOPPED);
    assert_eq!(
        work.detail,
        "the model was asked 1 times and was still proposing calls"
    );
    assert_eq!(cast.asked().await.len(), 1);
    // a call made now could never be answered to the model: none is
    assert!(cast.calls(0).await.is_empty());
}

#[tokio::test]
async fn a_limit_lowered_while_stopped_holds_for_rounds_already_asked() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ALLOW)]).await;
    let _services = cast.start_services().await;
    let concierge = cast.start_concierge();
    let ask = cast.ask(WORDS).await;
    let (first, _) = cast.first_request().await;
    cast.propose(&first, &says(&first, "calls", &[("a", "echo")]))
        .await;
    let asked = wait_for("a second request", async || {
        let asked = cast.asked().await;
        (asked.len() == 2).then_some(asked)
    })
    .await;
    drop(concierge);

    // the model proposes again, and the concierge comes back allowed to
    // ask once
    let (second, _) = &asked[1];
    cast.propose(second, &says(second, "calls", &[("b", "echo")]))
        .await;
    let concierge = cast.concierge().with_rounds(1);
    let _concierge = Running(tokio::spawn(concierge.run()));

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_STOPPED);
    assert_eq!(
        work.detail,
        "the model was asked 2 times and was still proposing calls"
    );
    assert_eq!(cast.calls(0).await.len(), 1);
}

#[tokio::test]
async fn work_stopped_at_the_limit_leaves_no_call_waiting() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ASK)]).await;
    let _services = cast.start_services().await;
    let concierge = cast.start_concierge();
    let ask = cast.ask(WORDS).await;
    let (first, _) = cast.first_request().await;
    cast.propose(&first, &says(&first, "calls", &[("a", "echo")]))
        .await;
    let (call, _) = cast.first_call(0).await;
    drop(concierge);

    // the call waits on the user, and the concierge comes back with a
    // limit the work is already past
    let concierge = cast.concierge().with_rounds(0);
    let _concierge = Running(tokio::spawn(concierge.run()));

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_STOPPED);
    assert!(cast.calls(0).await.is_empty());
    cast.calls_read(0).await;
    cast.approve(0, &call).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let desk = cast.seats[0].desk.repo().await;
    assert!(desk.list_records(ToolResult::NSID).is_empty());
}

#[tokio::test]
async fn a_model_that_cannot_answer_stops_the_work_and_says_why() {
    let cast = Cast::new(&[]).await;
    let _model = cast.start_model(Down);
    let _concierge = cast.start_concierge();

    let ask = cast.ask(WORDS).await;

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_STOPPED);
    assert!(
        work.detail.starts_with("the model gave no proposal: "),
        "{}",
        work.detail
    );
    assert!(work.detail.contains("nobody home"), "{}", work.detail);
}

#[tokio::test]
async fn a_proposal_for_some_other_request_is_not_acted_on() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ALLOW)]).await;
    let _services = cast.start_services().await;
    let _concierge = cast.start_concierge();
    let ask = cast.ask(WORDS).await;
    let (request, _) = cast.first_request().await;

    // the model peer answers, under this request's key, a request that
    // is not this one
    let other = Ref {
        cid: ask.cid.clone(),
        ..request.clone()
    };
    cast.propose(&request, &says(&other, "calls", &[("a", "echo")]))
        .await;

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_STOPPED);
    assert_eq!(
        work.detail,
        "the model peer's answer is not a proposal for this request"
    );
    assert!(cast.calls(0).await.is_empty());
}

#[tokio::test]
async fn a_call_to_a_tool_the_model_was_not_shown_is_never_made() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ALLOW)]).await;
    let _services = cast.start_services().await;
    let _concierge = cast.start_concierge();
    let ask = cast.ask(WORDS).await;
    let (request, _) = cast.first_request().await;

    let proposal = says(&request, "calls", &[("a", "echo"), ("b", "launch")]);
    cast.propose(&request, &proposal).await;

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_STOPPED);
    assert_eq!(
        work.detail,
        r#"the model proposed "launch", a tool it was not offered"#
    );
    // and the call beside it, to a tool it was shown, is not made either
    assert!(cast.calls(0).await.is_empty());
}

#[tokio::test]
async fn an_answer_cut_short_is_still_the_answer_and_says_so() {
    let cast = Cast::new(&[]).await;
    let _concierge = cast.start_concierge();
    let ask = cast.ask(WORDS).await;
    let (request, first) = cast.first_request().await;
    assert!(first.tools.is_empty());

    cast.propose(&request, &says(&request, "length", &[])).await;

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_DONE);
    assert_eq!(work.detail, "the model ran out of room before it was done");
    assert_eq!(cast.answer(&work).await.text.as_deref(), Some("So far."));
}

#[test]
fn a_model_is_shown_names_it_can_say_and_no_two_alike() {
    // a name every service agrees on is left alone
    assert_eq!(shown_names(&[("a", "echo"), ("a", "add")]), ["echo", "add"]);
    // one two services share gets its service in front
    assert_eq!(
        shown_names(&[("mail", "search"), ("files", "search"), ("files", "read")]),
        ["mail_search", "files_search", "read"]
    );
    // what a chat protocol will not take becomes an underscore
    assert_eq!(
        shown_names(&[("a", "get.time now"), ("a", "")]),
        ["get_time_now", "tool"]
    );
    // and what still clashes is numbered
    assert_eq!(
        shown_names(&[("a", "x.y"), ("a", "x_y"), ("a", "x y")]),
        ["a_x_y", "a_x_y_2", "a_x_y_3"]
    );
    let long = "n".repeat(80);
    let shown = shown_names(&[("a", &long), ("b", &long), ("a", &long)]);
    assert!(shown.iter().all(|name| name.len() <= 64), "{shown:?}");
    let alike: std::collections::HashSet<&String> = shown.iter().collect();
    assert_eq!(alike.len(), 3, "{shown:?}");
}

#[test]
fn a_work_record_says_one_thing() {
    let record = fastatp::json::to_value(&serde_json::json!({ "$type": "x" })).unwrap();
    let somewhere = "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK";
    let ask = Ref::to(somewhere, Ask::NSID, "a", &record).unwrap();
    let answer = Ref::to(somewhere, InferenceResult::NSID, "a", &record).unwrap();
    let work = Work {
        ask: ask.clone(),
        state: STATE_DONE.to_owned(),
        detail: "the model answered".to_owned(),
        answer: Some(answer.clone()),
        created_at: geese::clock::now(),
    };
    assert_eq!(Work::read(&work.record().unwrap()).unwrap(), work);

    let wrong = |change: fn(&mut Work, Ref)| {
        let mut work = work.clone();
        change(&mut work, ask.clone());
        work.record().unwrap_err().to_string()
    };
    assert!(wrong(|work, _| work.answer = None).contains("only when"));
    assert!(wrong(|work, _| work.state = STATE_WORKING.to_owned()).contains("only when"));
    assert!(wrong(|work, _| work.state = "resting".to_owned()).contains("resting"));
    assert!(wrong(|work, ask| work.answer = Some(ask)).contains("`answer` must name"));
    assert!(wrong(|work, _| work.ask = work.answer.clone().unwrap()).contains("`ask` must name"));
}
