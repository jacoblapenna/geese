//! A model peer between the concierge's requests and its own proposals.
//!
//! Both peers are real [`Host`]s with real keys, and the model peer
//! reads the concierge's repo through FastATP's own doorman. The model
//! is the rule-following stand-in, a scripted one where a model has to
//! misbehave on cue, or the chat completions adapter pointed at a small
//! HTTP server on this machine that answers what a test tells it to.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails by panicking"
)]

mod common;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::{HeaderMap, StatusCode};
use common::Wire;
use fastatp::BoxFuture;
use fastatp::authz::MemoryWireGuard;
use fastatp::crypto::{SIGNING_ALGORITHM, Signer};
use fastatp::lexicon::Lexicon;
use fastatp::server::RepoHandle;
use fastatp::tid::generate_tid;
use geese::host::{Host, Reader};
use geese::inference::{
    Conversation, Inference, InferenceError, Model, ModelError, OpenAi, Proposal, Rote, Turn,
    answer_text,
};
use geese::records::{
    Ask, Call, CarriedRefusal, CarriedResult, InferenceRequest, InferenceResult, OfferedTool,
    ProposedCall, Record, Ref, Tool, ToolResult,
};
use geese::rules::Refusal;
use geese::watch::{Following, Pace, Watch};
use serde_json::{Value, json};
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

/// A model that says what a test tells it to, and keeps what it was
/// shown.
#[derive(Default)]
struct Script {
    shown: Mutex<Vec<Conversation>>,
    says: Mutex<VecDeque<Result<Proposal, ModelError>>>,
    /// When set, the model thinks until it is told to stop.
    thinking: Mutex<Option<Arc<tokio::sync::Notify>>>,
}

struct Scripted(Arc<Script>);

fn scripted() -> (Scripted, Arc<Script>) {
    let script = Arc::new(Script::default());
    (Scripted(script.clone()), script)
}

fn words(text: &str) -> Proposal {
    Proposal {
        text: Some(text.to_owned()),
        calls: Vec::new(),
        cut_short: false,
    }
}

fn proposing(calls: &[(&str, &str, &str)]) -> Proposal {
    let calls = calls.iter().map(|(id, name, arguments)| ProposedCall {
        id: (*id).to_owned(),
        name: (*name).to_owned(),
        arguments: (*arguments).to_owned(),
    });
    Proposal {
        text: None,
        calls: calls.collect(),
        cut_short: false,
    }
}

impl Model for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }

    fn propose<'a>(
        &'a mut self,
        conversation: &'a Conversation,
    ) -> BoxFuture<'a, Result<Proposal, ModelError>> {
        Box::pin(async move {
            self.0.shown.lock().unwrap().push(conversation.clone());
            let thinking = self.0.thinking.lock().unwrap().take();
            if let Some(thinking) = thinking {
                thinking.notified().await;
            }
            let next = self.0.says.lock().unwrap().pop_front();
            next.unwrap_or_else(|| Ok(words("Nothing more to say.")))
        })
    }
}

fn offered(name: &str) -> OfferedTool {
    let listed = json!({
        "name": name,
        "description": format!("The {name} tool."),
        "inputSchema": { "type": "object", "properties": { "text": { "type": "string" } } },
    });
    let somewhere = Signer::generate(SIGNING_ALGORITHM).did_key();
    let record = fastatp::json::to_value(&json!({ "$type": Tool::NSID })).unwrap();
    OfferedTool {
        tool: Ref::to(&somewhere, Tool::NSID, name, &record).unwrap(),
        name: name.to_owned(),
        definition: listed.to_string(),
    }
}

/// The concierge and a model peer, each with the repo it keeps for the
/// other.
struct Cast {
    _folder: tempfile::TempDir,
    concierge: Host,
    asks: RepoHandle,
    desk: RepoHandle,
    key: String,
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

struct Running {
    task: JoinHandle<InferenceError>,
    /// How the model peer's reading of the requests is going.
    reading: tokio::sync::watch::Receiver<Following>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.task.abort();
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
        let concierge = open("concierge").await;
        let peer = open("model").await;
        let reader = Reader {
            did: peer.did().to_owned(),
            wg_public_key: peer.wg_public_key().unwrap(),
        };
        let asks = concierge.desk("model").await.unwrap();
        concierge.admit("model", &reader).await.unwrap();
        let desk = peer.desk("proposals").await.unwrap();
        Cast {
            _folder: folder,
            concierge,
            asks,
            desk,
            key: reader.wg_public_key,
        }
    }

    fn start(&self, model: impl Model + 'static) -> Running {
        let (wire, _) = Wire::new(&self.concierge, &self.key, self.asks.did());
        let requests = Watch::start(self.asks.did(), wire, None, quick()).unwrap();
        let reading = requests.changes();
        let inference = Inference::new(self.desk.clone(), model, requests);
        assert!(format!("{inference:?}").contains(self.desk.did()));
        Running {
            task: tokio::spawn(inference.run()),
            reading,
        }
    }

    /// A first request: the user's words and the tools on offer.
    fn first(&self, tools: &[&str]) -> InferenceRequest {
        let ask = fastatp::json::to_value(&json!({ "$type": Ask::NSID })).unwrap();
        InferenceRequest {
            said: Ref::to(self.concierge.did(), Ask::NSID, "a", &ask).unwrap(),
            words: WORDS.to_owned(),
            tools: tools.iter().map(|name| offered(name)).collect(),
            after: None,
            results: Vec::new(),
            refusals: Vec::new(),
            created_at: geese::clock::now(),
        }
    }

    /// The request that follows `proposal`, carrying an answer for each
    /// call id given.
    fn next(
        &self,
        first: &InferenceRequest,
        proposal: &Ref,
        answers: &[(&str, &str)],
    ) -> InferenceRequest {
        let record = fastatp::json::to_value(&json!({ "$type": "x" })).unwrap();
        let results = answers.iter().map(|(id, text)| {
            let answer = json!({ "content": [{ "type": "text", "text": text }] });
            CarriedResult {
                result: Ref::to(self.concierge.did(), ToolResult::NSID, id, &record).unwrap(),
                call: Ref::to(self.concierge.did(), Call::NSID, id, &record).unwrap(),
                id: (*id).to_owned(),
                answer: answer.to_string(),
                is_error: false,
            }
        });
        InferenceRequest {
            after: Some(proposal.clone()),
            results: results.collect(),
            ..first.clone()
        }
    }

    /// A refusal of the proposed call `id`, as a request carries it.
    fn refused(&self, id: &str) -> CarriedRefusal {
        let record = fastatp::json::to_value(&json!({ "$type": "x" })).unwrap();
        CarriedRefusal {
            refusal: Ref::to(self.concierge.did(), Refusal::NSID, id, &record).unwrap(),
            call: Ref::to(self.concierge.did(), Call::NSID, id, &record).unwrap(),
            id: id.to_owned(),
            reason: "blocked".to_owned(),
            detail: "The user's rules block this tool.".to_owned(),
        }
    }

    async fn ask(&self, request: &InferenceRequest) -> Ref {
        let record = request.record().unwrap();
        let rkey = generate_tid();
        let named = Ref::to(self.asks.did(), InferenceRequest::NSID, &rkey, &record).unwrap();
        self.asks
            .put_record(InferenceRequest::NSID, &rkey, record)
            .await
            .unwrap();
        named
    }

    async fn answered(&self, request: &Ref) -> Option<(Ref, InferenceResult)> {
        let key = request.key();
        let repo = self.desk.repo().await;
        let record = repo.get_record(InferenceResult::NSID, &key).unwrap()?;
        let named = Ref::to(self.desk.did(), InferenceResult::NSID, &key, &record).unwrap();
        Some((named, InferenceResult::read(&record).unwrap()))
    }

    /// The proposal for a request, once there is one, and where it is.
    async fn proposal(&self, request: &Ref) -> (Ref, InferenceResult) {
        let found = wait_for("a proposal", async || self.answered(request).await).await;
        assert_eq!(&found.1.request, request);
        found
    }
}

#[tokio::test]
async fn a_request_gets_a_signed_proposal_and_the_next_one_the_whole_conversation() {
    let cast = Cast::new().await;
    let _model = cast.start(Rote);
    let first = cast.first(&["add", "echo"]);

    let asked = cast.ask(&first).await;

    let (named, proposal) = cast.proposal(&asked).await;
    assert_eq!(proposal.model, "rote");
    assert_eq!(proposal.finish, "calls");
    assert_eq!(proposal.text, None);
    assert_eq!(proposal.error, None);
    let call = &proposal.calls[0];
    assert_eq!((call.id.as_str(), call.name.as_str()), ("call-1", "echo"));
    assert_eq!(call.arguments, r#"{"text":"honk"}"#);

    // the result comes back, and the model is asked again
    let followup = cast.next(&first, &named, &[("call-1", "honk")]);
    let asked = cast.ask(&followup).await;

    let (_, last) = cast.proposal(&asked).await;
    assert_eq!(last.finish, "stop");
    assert_eq!(last.text.as_deref(), Some("The tool said: honk"));
    assert!(last.calls.is_empty());
}

#[tokio::test]
async fn a_model_is_shown_exactly_what_the_records_say_was_said() {
    let cast = Cast::new().await;
    let (model, script) = scripted();
    script.says.lock().unwrap().extend([
        Ok(proposing(&[
            ("a", "echo", "{}"),
            ("b", "add", r#"{"n": 1}"#),
        ])),
        Ok(Proposal {
            text: Some("One more.".to_owned()),
            ..proposing(&[("c", "echo", "{}")])
        }),
    ]);
    let _model = cast.start(model);
    let first = cast.first(&["add", "echo"]);
    let asked = cast.ask(&first).await;
    let (one, _) = cast.proposal(&asked).await;
    // the second call was refused, so one result is carried and one
    // refusal
    let mut second = cast.next(&first, &one, &[("a", "first answer")]);
    second.refusals.push(cast.refused("b"));
    let asked = cast.ask(&second).await;
    let (two, _) = cast.proposal(&asked).await;
    let third = cast.next(&first, &two, &[("c", "second answer")]);
    let asked = cast.ask(&third).await;
    cast.proposal(&asked).await;

    let shown = script.shown.lock().unwrap();
    assert_eq!(shown.len(), 3);
    assert_eq!(shown[0].turns, [Turn::User(WORDS.to_owned())]);
    assert_eq!(shown[0].tools, first.tools);
    let answered = |id: &str, text: &str| Turn::Answered {
        id: id.to_owned(),
        answer: json!({ "content": [{ "type": "text", "text": text }] }).to_string(),
        is_error: false,
    };
    let expected = [
        Turn::User(WORDS.to_owned()),
        Turn::Proposed {
            text: None,
            calls: proposing(&[("a", "echo", "{}"), ("b", "add", r#"{"n": 1}"#)]).calls,
        },
        answered("a", "first answer"),
        Turn::Refused {
            id: "b".to_owned(),
            detail: "The user's rules block this tool.".to_owned(),
        },
        Turn::Proposed {
            text: Some("One more.".to_owned()),
            calls: proposing(&[("c", "echo", "{}")]).calls,
        },
        answered("c", "second answer"),
    ];
    assert_eq!(shown[2].turns, expected);
    assert_eq!(shown[1].turns, expected[..4]);
}

#[tokio::test]
async fn a_refusal_carried_for_a_call_never_proposed_gets_no_proposal() {
    let cast = Cast::new().await;
    let _model = cast.start(Rote);
    let first = cast.first(&["echo"]);
    let asked = cast.ask(&first).await;
    let (one, _) = cast.proposal(&asked).await;
    let mut second = cast.next(&first, &one, &[]);
    second.refusals.push(cast.refused("call-9"));

    let asked = cast.ask(&second).await;

    let (_, answer) = cast.proposal(&asked).await;
    assert_eq!(answer.finish, "error");
    let why = answer.error.unwrap();
    assert!(
        why.contains(r#"a refusal is carried for the call "call-9""#),
        "{why}"
    );
}

#[tokio::test]
async fn the_stand_in_says_what_was_refused() {
    let cast = Cast::new().await;
    let _model = cast.start(Rote);
    let first = cast.first(&["echo"]);
    let asked = cast.ask(&first).await;
    let (one, _) = cast.proposal(&asked).await;
    let mut second = cast.next(&first, &one, &[]);
    second.refusals.push(cast.refused("call-1"));

    let asked = cast.ask(&second).await;

    let (_, answer) = cast.proposal(&asked).await;
    assert_eq!(
        answer.text.as_deref(),
        Some("A call I proposed has no result: The user's rules block this tool.")
    );
}

#[tokio::test]
async fn a_chat_model_is_told_a_refused_call_has_no_result_and_why() {
    let server = endpoint(vec![completion(
        json!({ "content": "I could not." }),
        "stop",
    )])
    .await;
    let mut model = OpenAi::new(&server.address, "small", patient()).unwrap();
    let conversation = Conversation {
        tools: vec![offered("echo")],
        turns: vec![
            Turn::User(WORDS.to_owned()),
            Turn::Proposed {
                text: None,
                calls: proposing(&[("x1", "echo", "{}")]).calls,
            },
            Turn::Refused {
                id: "x1".to_owned(),
                detail: "The user's rules block this tool.".to_owned(),
            },
        ],
    };

    model.propose(&conversation).await.unwrap();

    let asked = server.asked.lock().unwrap();
    let body = serde_json::from_str::<Value>(&asked[0].1).unwrap();
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(
        messages[2],
        json!({ "role": "tool", "tool_call_id": "x1",
            "content": "This call has no result: The user's rules block this tool." })
    );
}

#[tokio::test]
async fn a_request_that_follows_what_this_model_never_said_gets_no_proposal() {
    let cast = Cast::new().await;
    let (model, script) = scripted();
    script
        .says
        .lock()
        .unwrap()
        .push_back(Ok(proposing(&[("a", "echo", "{}")])));
    let _model = cast.start(model);
    let first = cast.first(&["echo"]);
    let asked = cast.ask(&first).await;
    let (real, _) = cast.proposal(&asked).await;
    let error = async |request: &InferenceRequest| {
        let asked = cast.ask(request).await;
        let (_, result) = cast.proposal(&asked).await;
        assert_eq!(result.finish, "error");
        assert!(result.calls.is_empty() && result.text.is_none());
        result.error.unwrap()
    };

    // a proposal in somebody else's repo
    let mut elsewhere = real.clone();
    elsewhere.uri = elsewhere.uri.replace(cast.desk.did(), cast.concierge.did());
    let forged = cast.next(&first, &elsewhere, &[]);
    assert!(
        error(&forged)
            .await
            .contains("not a proposal this model peer holds")
    );
    // this model's proposal, with other contents than it wrote
    let mut changed = real.clone();
    changed.cid = first.said.cid.clone();
    let forged = cast.next(&first, &changed, &[]);
    assert!(
        error(&forged)
            .await
            .contains("not a proposal this model peer holds")
    );
    // one that was never written
    let mut missing = real.clone();
    missing.uri = format!("{}x", missing.uri);
    let forged = cast.next(&first, &missing, &[]);
    assert!(
        error(&forged)
            .await
            .contains("not a proposal this model peer holds")
    );
    // an answer to a call it never proposed
    let forged = cast.next(&first, &real, &[("z", "made up")]);
    assert!(
        error(&forged)
            .await
            .contains(r#"the call "z", which the proposal followed"#)
    );
    // the real proposal, under other words of the user's
    let mut reworded = cast.next(&first, &real, &[]);
    reworded.words = "Delete everything.".to_owned();
    assert!(error(&reworded).await.contains("other words of the user's"));

    // the model itself was asked once, for the one true request
    assert_eq!(script.shown.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn an_earlier_request_that_was_taken_back_breaks_the_chain() {
    let cast = Cast::new().await;
    let (model, _) = scripted();
    let _model = cast.start(model);
    let first = cast.first(&["echo"]);
    let asked = cast.ask(&first).await;
    let (one, _) = cast.proposal(&asked).await;

    cast.asks
        .delete_record(InferenceRequest::NSID, asked.rkey())
        .await
        .unwrap();
    let followup = cast.next(&first, &one, &[]);
    let asked = cast.ask(&followup).await;

    let (_, result) = cast.proposal(&asked).await;
    assert_eq!(result.finish, "error");
    assert!(result.error.unwrap().contains("is gone, or has changed"));
}

#[tokio::test]
async fn a_model_that_fails_or_says_what_is_no_proposal_ends_the_request_in_an_error() {
    let cast = Cast::new().await;
    let (model, script) = scripted();
    script.says.lock().unwrap().extend([
        Err(ModelError::Unreadable("it has no choices".to_owned())),
        // arguments that are not JSON, as a small model will write
        Ok(proposing(&[("a", "echo", "{text: honk")])),
        // two calls under one id
        Ok(proposing(&[("a", "echo", "{}"), ("a", "echo", "{}")])),
        // a tool nobody offered it
        Ok(proposing(&[("a", "wipe", "{}")])),
        Ok(Proposal {
            cut_short: true,
            ..words("And then")
        }),
    ]);
    let _model = cast.start(model);
    let first = cast.first(&["echo"]);
    let mut results = Vec::new();
    for _ in 0..5 {
        let asked = cast.ask(&first).await;
        results.push(cast.proposal(&asked).await.1);
    }

    let error = |at: usize| results[at].error.clone().unwrap();
    assert_eq!(
        error(0),
        "the model's answer could not be read: it has no choices"
    );
    assert!(error(1).starts_with("the model's proposal cannot be kept"));
    assert!(error(1).contains("arguments"));
    assert!(error(2).contains("share the id"));
    assert_eq!(
        error(3),
        r#"the model proposed "wipe", a tool it was not offered"#
    );
    for failed in &results[..4] {
        assert_eq!(failed.finish, "error");
        assert_eq!(failed.model, "scripted");
    }
    // running out of room is not an error: what was said is kept
    assert_eq!(results[4].finish, "length");
    assert_eq!(results[4].text.as_deref(), Some("And then"));
}

#[tokio::test]
async fn a_request_taken_back_while_the_model_thinks_gets_no_proposal() {
    let cast = Cast::new().await;
    let (model, script) = scripted();
    let thinking = Arc::new(tokio::sync::Notify::new());
    *script.thinking.lock().unwrap() = Some(thinking.clone());
    let mut model = cast.start(model);
    let first = cast.first(&["echo"]);
    let withdrawn = cast.ask(&first).await;
    wait_for("the model to be asked", async || {
        (script.shown.lock().unwrap().len() == 1).then_some(())
    })
    .await;

    cast.asks
        .delete_record(InferenceRequest::NSID, withdrawn.rkey())
        .await
        .unwrap();
    let later = cast.ask(&first).await;
    // the model goes on thinking until its peer has read both changes
    let rev = cast.asks.repo().await.rev().to_owned();
    let read = model.reading.wait_for(|reading| {
        let held = reading.held.as_ref();
        held.is_some_and(|held| held.rev == rev)
    });
    tokio::time::timeout(Duration::from_secs(20), read)
        .await
        .unwrap()
        .unwrap();
    thinking.notify_one();

    cast.proposal(&later).await;
    assert!(cast.answered(&withdrawn).await.is_none());
    assert_eq!(script.shown.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_request_is_answered_once_and_a_record_that_is_no_request_never() {
    let cast = Cast::new().await;
    let (model, script) = scripted();
    let running = cast.start(model);
    let first = cast.first(&["echo"]);
    let junk = fastatp::json::to_value(&json!({ "$type": InferenceRequest::NSID })).unwrap();
    let rkey = generate_tid();
    let unreadable = Ref::to(cast.asks.did(), InferenceRequest::NSID, &rkey, &junk).unwrap();
    cast.asks
        .put_record(InferenceRequest::NSID, &rkey, junk)
        .await
        .unwrap();
    let asked = cast.ask(&first).await;
    let (_, before) = cast.proposal(&asked).await;
    assert_eq!(script.shown.lock().unwrap().len(), 1);
    drop(running);

    // started again, with a model that would say something else
    let (model, script) = scripted();
    let _model = cast.start(model);
    let again = cast.ask(&first).await;
    cast.proposal(&again).await;

    assert_eq!(cast.proposal(&asked).await.1, before);
    assert!(cast.answered(&unreadable).await.is_none());
    assert_eq!(script.shown.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn the_stand_in_model_follows_its_three_rules() {
    let conversation = |turns: Vec<Turn>| Conversation {
        tools: vec![offered("add"), offered("echo")],
        turns,
    };
    let say = async |turns: Vec<Turn>| Rote.propose(&conversation(turns)).await.unwrap();
    let user = |words: &str| Turn::User(words.to_owned());
    let proposed = Turn::Proposed {
        text: None,
        calls: proposing(&[("call-1", "echo", "{}")]).calls,
    };
    let answered = |answer: Value| Turn::Answered {
        id: "call-1".to_owned(),
        answer: answer.to_string(),
        is_error: false,
    };

    // a tool is named by a whole word, and "added" names none
    let unnamed = say(vec![user("What is two added to two?")]).await;
    assert_eq!(
        unnamed.text.as_deref(),
        Some("Name a tool and I will propose it. I was offered: add, echo.")
    );
    // no arguments written out is no arguments
    let bare = say(vec![user("add, please (not {this})")]).await;
    assert_eq!(bare.calls, proposing(&[("call-1", "add", "{}")]).calls);
    // a proposal that got nothing back
    let unanswered = say(vec![user("echo"), proposed.clone()]).await;
    assert_eq!(
        unanswered.text.as_deref(),
        Some("The call I proposed was not run.")
    );
    // an answer with no text in it is shown whole
    let picture = json!({ "content": [{ "type": "image", "data": "AAAA" }] });
    let shown = say(vec![user("echo"), proposed, answered(picture.clone())]).await;
    assert_eq!(shown.text.unwrap(), format!("The tool said: {picture}"));
    assert_eq!(answer_text("not json"), "not json");
    assert_eq!(Rote.name(), "rote");
}

/// What an endpoint was sent: the key, if any, and the body.
type Sent = (Option<String>, String);

/// A chat completions endpoint on this machine that answers what a test
/// tells it to and keeps what it was sent.
struct Endpoint {
    address: String,
    asked: Arc<Mutex<Vec<Sent>>>,
    _serving: JoinHandle<()>,
}

async fn endpoint(answers: Vec<(u16, String)>) -> Endpoint {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let answers = Arc::new(Mutex::new(VecDeque::from(answers)));
    let seen = asked.clone();
    let handler = async move |headers: HeaderMap, body: String| {
        let key = headers.get("authorization");
        let key = key.map(|key| key.to_str().unwrap().to_owned());
        seen.lock().unwrap().push((key, body));
        let (status, said) = answers.lock().unwrap().pop_front().unwrap();
        (StatusCode::from_u16(status).unwrap(), said)
    };
    let router = axum::Router::new().route("/v1/chat/completions", axum::routing::post(handler));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}/v1", listener.local_addr().unwrap());
    let serving = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Endpoint {
        address,
        asked,
        _serving: serving,
    }
}

fn completion(message: Value, finish: &str) -> (u16, String) {
    let said = json!({ "choices": [{ "message": message, "finish_reason": finish }] });
    (200, said.to_string())
}

fn patient() -> Duration {
    Duration::from_secs(20)
}

#[tokio::test]
async fn a_conversation_is_put_to_a_chat_completions_endpoint_in_its_own_terms() {
    let calls = json!([
        { "id": "x1", "type": "function",
          "function": { "name": "echo", "arguments": "{\"text\": \"honk\"}" } },
        // a server that sends the object itself, and no id
        { "function": { "name": "add", "arguments": { "a": 1 } } },
        // and one that sends no arguments at all
        { "id": "x3", "function": { "name": "echo" } },
    ]);
    let server = endpoint(vec![
        completion(
            json!({ "role": "assistant", "content": "", "tool_calls": calls }),
            "tool_calls",
        ),
        completion(
            json!({ "role": "assistant", "content": "It said honk." }),
            "stop",
        ),
    ])
    .await;
    let mut model = OpenAi::new(&format!("{}/", server.address), "qwen-small", patient())
        .unwrap()
        .with_system("Be brief.");
    assert_eq!(model.name(), "qwen-small");
    let tools = vec![offered("add"), offered("echo")];
    let mut conversation = Conversation {
        tools,
        turns: vec![Turn::User(WORDS.to_owned())],
    };

    let proposal = model.propose(&conversation).await.unwrap();

    let expected = proposing(&[
        ("x1", "echo", r#"{"text": "honk"}"#),
        ("call-2", "add", r#"{"a":1}"#),
        ("x3", "echo", "{}"),
    ]);
    assert_eq!(proposal, expected);

    // two of the three calls came back, one of them failed
    conversation.turns.extend([
        Turn::Proposed {
            text: None,
            calls: proposal.calls,
        },
        Turn::Answered {
            id: "x1".to_owned(),
            answer: json!({ "content": [{ "type": "text", "text": "honk" }] }).to_string(),
            is_error: false,
        },
        Turn::Answered {
            id: "x3".to_owned(),
            answer: json!({ "content": [{ "type": "text", "text": "no text" }], "isError": true })
                .to_string(),
            is_error: true,
        },
    ]);
    let last = model.propose(&conversation).await.unwrap();
    assert_eq!(last, words("It said honk."));

    let asked = server.asked.lock().unwrap();
    let body = |at: usize| serde_json::from_str::<Value>(&asked[at].1).unwrap();
    // a local model is sent no key
    assert_eq!(asked[0].0, None);
    let first = &body(0);
    assert_eq!(first["model"], "qwen-small");
    assert_eq!(first["stream"], false);
    assert_eq!(
        first["messages"],
        json!([
            { "role": "system", "content": "Be brief." },
            { "role": "user", "content": WORDS },
        ])
    );
    assert_eq!(
        first["tools"][1],
        json!({ "type": "function", "function": {
            "name": "echo",
            "description": "The echo tool.",
            "parameters": { "type": "object", "properties": { "text": { "type": "string" } } },
        }})
    );
    let second = body(1);
    let messages = second["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 6);
    assert_eq!(messages[2]["role"], "assistant");
    assert_eq!(messages[2]["tool_calls"][1]["id"], "call-2");
    assert_eq!(
        messages[2]["tool_calls"][0]["function"],
        json!({ "name": "echo", "arguments": r#"{"text": "honk"}"# })
    );
    let tool =
        |id: &str, content: &str| json!({ "role": "tool", "tool_call_id": id, "content": content });
    assert_eq!(messages[3], tool("x1", "honk"));
    assert_eq!(messages[4], tool("x3", "The tool failed: no text"));
    // the protocol wants an answer for every call, and one had none
    assert_eq!(
        messages[5],
        tool("call-2", "No result: this call was not run.")
    );
}

#[tokio::test]
async fn a_key_is_sent_only_when_one_is_given_and_a_cut_off_answer_says_so() {
    let server = endpoint(vec![completion(json!({ "content": "And th" }), "length")]).await;
    let mut model = OpenAi::new(&server.address, "hosted", patient())
        .unwrap()
        .with_key("sk-not-a-real-key");
    let conversation = Conversation {
        tools: Vec::new(),
        turns: vec![Turn::User("Go on.".to_owned())],
    };

    let proposal = model.propose(&conversation).await.unwrap();

    assert!(proposal.cut_short);
    assert_eq!(proposal.text.as_deref(), Some("And th"));
    let asked = server.asked.lock().unwrap();
    assert_eq!(asked[0].0.as_deref(), Some("Bearer sk-not-a-real-key"));
    // with no tools on offer, none are named
    let body: Value = serde_json::from_str(&asked[0].1).unwrap();
    assert!(body.get("tools").is_none());
}

#[tokio::test]
async fn an_endpoint_that_refuses_or_talks_nonsense_or_is_not_there_is_an_error() {
    let server = endpoint(vec![
        (500, "the model is still loading".to_owned()),
        (200, "<html>not this</html>".to_owned()),
        (200, json!({ "choices": [] }).to_string()),
        (
            200,
            json!({ "choices": [{ "finish_reason": "stop" }] }).to_string(),
        ),
        completion(
            json!({ "tool_calls": [{ "id": "a", "function": {} }] }),
            "tool_calls",
        ),
        completion(json!({ "content": "Done.", "tool_calls": "echo" }), "stop"),
    ])
    .await;
    let mut model = OpenAi::new(&server.address, "m", patient()).unwrap();
    let conversation = Conversation {
        tools: Vec::new(),
        turns: vec![Turn::User("Hello.".to_owned())],
    };
    let mut errors = Vec::new();
    for _ in 0..6 {
        errors.push(model.propose(&conversation).await.unwrap_err());
    }

    assert!(
        matches!(&errors[0], ModelError::Refused { status: 500, said, .. }
        if said == "the model is still loading")
    );
    assert!(errors[0].to_string().contains("refused (status 500)"));
    assert!(errors[1].to_string().contains("it is not JSON"));
    assert!(errors[2].to_string().contains("it has no choices"));
    assert!(errors[3].to_string().contains("no message"));
    assert!(errors[4].to_string().contains("no function name"));
    // calls that cannot be read are not taken for no calls
    assert!(errors[5].to_string().contains("tool calls are not a list"));

    // nothing listens here
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let nowhere = format!("http://{}/v1", listener.local_addr().unwrap());
    drop(listener);
    let mut model = OpenAi::new(&nowhere, "m", patient()).unwrap();
    let gone = model.propose(&conversation).await.unwrap_err();
    assert!(matches!(gone, ModelError::Unreachable { .. }), "{gone}");
    assert!(gone.to_string().contains("did not answer"));

    // and an address that is no address is refused before anything is sent
    let refused = OpenAi::new("ollama:11434", "m", patient()).unwrap_err();
    assert!(matches!(refused, ModelError::Endpoint { .. }));
    assert!(refused.to_string().contains("not an http or https address"));
    // nor is a model with no name, or one too long for a proposal
    for unnameable in [String::new(), "  ".to_owned(), "m".repeat(201)] {
        let refused = OpenAi::new("https://example.com/v1", &unnameable, patient()).unwrap_err();
        assert!(matches!(refused, ModelError::Name(_)), "{unnameable:?}");
        assert!(refused.to_string().contains("cannot name a model"));
    }
}

#[tokio::test]
async fn the_adapter_serves_a_model_peer_like_any_model() {
    let calls = json!([{ "id": "c", "function": { "name": "echo", "arguments": "{}" } }]);
    let server = endpoint(vec![
        completion(
            json!({ "content": null, "tool_calls": calls }),
            "tool_calls",
        ),
        (503, "busy".to_owned()),
    ])
    .await;
    let cast = Cast::new().await;
    let _model = cast.start(OpenAi::new(&server.address, "local", patient()).unwrap());
    let first = cast.first(&["echo"]);

    let asked = cast.ask(&first).await;
    let (_, proposal) = cast.proposal(&asked).await;
    let again = cast.ask(&first).await;
    let (_, failed) = cast.proposal(&again).await;

    assert_eq!(proposal.model, "local");
    assert_eq!(proposal.calls, proposing(&[("c", "echo", "{}")]).calls);
    assert_eq!(failed.finish, "error");
    assert!(failed.error.unwrap().contains("refused (status 503): busy"));
}
