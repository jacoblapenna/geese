//! A model peer: a model as a service peer.
//!
//! A model in Geese is asked nothing directly. The concierge commits an
//! [`InferenceRequest`] to a repo this peer reads, and this peer commits
//! an [`InferenceResult`] to a repo of its own: the model's proposal. A
//! proposal is words and proposed tool calls, and nothing acts on it but
//! the concierge, which checks it and commits calls of its own. So a
//! model that was talked into something can only write a record saying
//! so.
//!
//! What an [`Inference`] does, for as long as it runs:
//!
//! - **It reads the conversation from records.** A request names the
//!   proposal it follows, and that proposal the request before it. This
//!   peer walks them back to the first, checking each against its hash,
//!   and what the model is shown is exactly that chain: the user's
//!   words, each earlier proposal as this peer wrote it, and the results
//!   the concierge carried. A request that follows a proposal this peer
//!   did not write is not answered with a proposal.
//!
//!   That is as far as this peer can check, and on purpose: it has no
//!   tunnel to the user's peer or to any service peer, so it cannot
//!   hold the words it is given to the ask the user signed, or a
//!   carried result to the record a service wrote. The request carries
//!   refs to both, and the user's own peer, which reads every repo,
//!   holds each copy to its original ([`crate::custody`]).
//! - **It answers every request once.** A proposal is kept under a key
//!   made from the request, so a request has one answer from this peer.
//!   A model that fails, or says something that cannot be a proposal,
//!   ends the request in a result whose `finish` is `error` and whose
//!   `error` says why. The concierge is never left waiting.
//!   A request the concierge takes back while the model is thinking
//!   gets no proposal, if this peer has read the withdrawal by the
//!   time the model is done. It may not have: the request is in the
//!   concierge's repo and the proposal in this one, and no check spans
//!   two repos. So a proposal can outlive its request by a moment. It
//!   names the request by address and hash, and whoever reads it holds
//!   it to a request they still hold, as the concierge and
//!   [`crate::custody`] do; a proposal for a request that is gone names
//!   nothing and runs nothing.
//! - **It keeps the model replaceable.** Everything here speaks to a
//!   [`Model`], and there are two: [`OpenAi`], for any endpoint that
//!   speaks the chat completions protocol (a local model served by
//!   Ollama or llama.cpp, or a hosted one), and [`Rote`], a model of a
//!   dozen lines of rules, for tests and for trying Geese with nothing
//!   to download.
//!
//! Which requests are answered is decided by which repo this peer is
//! told to read. A model has no tools and changes nothing, so a request
//! needs no approval; what it costs is the operator's compute or, for a
//! hosted model, the operator's account, and the key to that account
//! lives in this peer and nowhere else.

use std::collections::HashSet;
use std::convert::Infallible;
use std::time::Duration;

use fastatp::BoxFuture;
use fastatp::lexicon::Lexicon;
use fastatp::repo::RepoError;
use fastatp::server::{PeerServerError, RepoHandle};
use serde_json::{Value, json};
use thiserror::Error;

use crate::clock;
use crate::records::{
    FINISH_CALLS, FINISH_ERROR, FINISH_LENGTH, FINISH_STOP, InferenceRequest, InferenceResult,
    Invalid, OfferedTool, ProposedCall, Record, Ref, cid_of,
};
use crate::watch::Watch;

/// The most rounds of one piece of work a model is shown. A chain longer
/// than this is not walked.
const ROUNDS_MAX: usize = 64;

/// The most a model endpoint's answer may be, in bytes.
const ANSWER_MAX: usize = 8 * 1024 * 1024;

/// The most a model's name is, in characters. A proposal holds the name
/// to 200 graphemes, and a character is at least one, so a name that
/// passes here always fits; this is the stricter of the two on purpose,
/// to count the way an operator would.
const MODEL_NAME_MAX: usize = 200;

/// The most an `error` says, in characters.
const ERROR_MAX: usize = 1000;

/// One turn of the conversation a model is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Turn {
    /// The user's words.
    User(String),
    /// What the model proposed in an earlier round.
    Proposed {
        /// What it said.
        text: Option<String>,
        /// The calls it proposed.
        calls: Vec<ProposedCall>,
    },
    /// What came back for one call it proposed.
    Answered {
        /// The model's own id for the call.
        id: String,
        /// The service's answer, as its result record holds it.
        answer: String,
        /// Whether the tool failed.
        is_error: bool,
    },
    /// A call it proposed that was not answered by its service, and why.
    Refused {
        /// The model's own id for the call.
        id: String,
        /// Why, as the service peer's refusal record says it.
        detail: String,
    },
}

/// What a model is shown: the tools it may propose, and everything said
/// so far.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conversation {
    /// The tools on offer.
    pub tools: Vec<OfferedTool>,
    /// The turns, oldest first. The first is the user's words.
    pub turns: Vec<Turn>,
}

/// What a model said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    /// Words for the user, if any.
    pub text: Option<String>,
    /// The calls it proposes.
    pub calls: Vec<ProposedCall>,
    /// Whether it stopped because it ran out of room.
    pub cut_short: bool,
}

/// Why a model gave no proposal.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ModelError {
    /// The address given for the model cannot be used.
    #[error("the model endpoint {endpoint:?} cannot be used: {reason}")]
    Endpoint {
        /// The address.
        endpoint: String,
        /// What is wrong with it.
        reason: String,
    },
    /// The name given for the model cannot be written into a proposal.
    #[error("{0:?} cannot name a model: a name is 1 to 200 characters")]
    Name(String),
    /// The endpoint could not be reached, or did not answer in time.
    #[error("the model at {url} did not answer: {reason}")]
    Unreachable {
        /// Where it was asked.
        url: String,
        /// What went wrong.
        reason: String,
    },
    /// The endpoint answered with an error of its own.
    #[error("the model at {url} refused (status {status}): {said}")]
    Refused {
        /// Where it was asked.
        url: String,
        /// The HTTP status.
        status: u16,
        /// What it said, as far as fits.
        said: String,
    },
    /// The endpoint answered with something that is not a completion.
    #[error("the model's answer could not be read: {0}")]
    Unreadable(String),
}

/// A model, as a model peer uses one.
pub trait Model: Send {
    /// The model's name, as its peer knows it: 1 to 200 characters. It
    /// is written into every proposal.
    fn name(&self) -> &str;

    /// What the model says next.
    fn propose<'a>(
        &'a mut self,
        conversation: &'a Conversation,
    ) -> BoxFuture<'a, Result<Proposal, ModelError>>;
}

/// Why a model peer stopped.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum InferenceError {
    /// The peer's own repo would not take a record.
    #[error(transparent)]
    Desk(#[from] PeerServerError),
    /// The peer's own repo could not be read.
    #[error(transparent)]
    Repo(#[from] RepoError),
    /// A record this peer made is not one its lexicon takes.
    #[error(transparent)]
    Record(#[from] Invalid),
    /// The watch stopped, which it does only by a fault in this program.
    #[error("the watch of {0} stopped")]
    Watch(String),
}

/// A model peer at work. See the [module](self).
pub struct Inference {
    desk: RepoHandle,
    model: Box<dyn Model>,
    requests: Watch,
}

impl std::fmt::Debug for Inference {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inference")
            .field("model", &self.model.name())
            .field("proposals", &self.desk.did())
            .field("requests", &self.requests.did())
            .finish_non_exhaustive()
    }
}

impl Inference {
    /// A model peer for `model`.
    ///
    /// - `desk` is the repo it writes its proposals in. Whoever asks is
    ///   admitted to read it.
    /// - `requests` watches the repo the concierge keeps for this model.
    pub fn new(desk: RepoHandle, model: impl Model + 'static, requests: Watch) -> Inference {
        Inference {
            desk,
            model: Box::new(model),
            requests,
        }
    }

    /// Answer requests until this peer cannot go on, and say why it
    /// stopped.
    pub async fn run(mut self) -> InferenceError {
        match self.work().await {
            Ok(never) => match never {},
            Err(stopped) => stopped,
        }
    }

    async fn work(&mut self) -> Result<Infallible, InferenceError> {
        let mut changes = self.requests.changes();
        loop {
            // seen now, so a request that arrives while the model thinks
            // wakes the wait after it
            changes.borrow_and_update();
            self.answer().await?;
            let seen = changes.changed().await;
            seen.map_err(|_| InferenceError::Watch(self.requests.did().to_owned()))?;
        }
    }

    /// Answer every request that has no answer yet, oldest first.
    async fn answer(&mut self) -> Result<(), InferenceError> {
        let mut answered: HashSet<String> = {
            let repo = self.desk.repo().await;
            let held = repo.list_records(InferenceResult::NSID).into_iter();
            held.map(|(rkey, _)| rkey).collect()
        };
        let asked: Vec<(String, Ref)> = {
            let requests = self.requests.read().await;
            let prefix = format!("{}/", InferenceRequest::NSID);
            let asked = requests.entries().iter().filter_map(|(path, cid)| {
                let named = Ref {
                    uri: format!("at://{}/{path}", requests.did()),
                    cid: cid.to_string(),
                };
                path.starts_with(&prefix).then(|| (path.clone(), named))
            });
            asked.collect()
        };
        for (path, named) in asked {
            let key = named.key();
            if answered.contains(&key) {
                continue;
            }
            // a request taken back while an earlier one was thought
            // about is not answered, and a record that is no request is
            // nothing to answer
            let Some(request) = self.asked_now(&path, &named).await else {
                continue;
            };
            let said = match self.conversation(&request).await {
                Ok(conversation) => {
                    let said = self.model.propose(&conversation).await;
                    said.map_err(|error| error.to_string())
                }
                Err(broken) => Err(broken),
            };
            let result = said.and_then(|proposal| {
                // a model names a tool by the name it was shown, and a
                // name it was not shown names nothing
                let unoffered = proposal.calls.iter();
                let mut unoffered = unoffered.filter(|call| request.offered(&call.name).is_none());
                if let Some(call) = unoffered.next() {
                    return Err(format!(
                        "the model proposed {:?}, a tool it was not offered",
                        call.name
                    ));
                }
                let result = self.result(&named, proposal);
                // what a model says is held to the lexicon like any
                // record, and a proposal that is not one is an error
                let kept = result.record().map(|_| result);
                kept.map_err(|invalid| format!("the model's proposal cannot be kept: {invalid}"))
            });
            let result = result.unwrap_or_else(|why| self.failed(&named, &why));
            // a model takes its time, and a request taken back or
            // replaced meanwhile is no longer a request to answer. The
            // request is in another peer's repo, so this narrows the
            // gap and cannot close it: see the module's note on a
            // proposal that outlives its request
            if self.asked_now(&path, &named).await.is_none() {
                continue;
            }
            self.desk
                .put_record(InferenceResult::NSID, &key, result.record()?)
                .await?;
            answered.insert(key);
        }
        Ok(())
    }

    /// The request at `path`, if the repo read holds it now exactly as
    /// it was named.
    async fn asked_now(&mut self, path: &str, named: &Ref) -> Option<InferenceRequest> {
        let requests = self.requests.read().await;
        let cid = requests.entries().get(path)?;
        if cid.to_string() != named.cid {
            return None;
        }
        let record = requests.get_record(InferenceRequest::NSID, named.rkey());
        InferenceRequest::read(&record.ok()??).ok()
    }

    fn result(&self, request: &Ref, proposal: Proposal) -> InferenceResult {
        let finish = match (proposal.calls.is_empty(), proposal.cut_short) {
            (false, _) => FINISH_CALLS,
            (true, true) => FINISH_LENGTH,
            (true, false) => FINISH_STOP,
        };
        InferenceResult {
            request: request.clone(),
            model: self.model.name().to_owned(),
            text: proposal.text,
            calls: proposal.calls,
            finish: finish.to_owned(),
            error: None,
            created_at: clock::now(),
        }
    }

    fn failed(&self, request: &Ref, why: &str) -> InferenceResult {
        InferenceResult {
            request: request.clone(),
            model: self.model.name().to_owned(),
            text: None,
            calls: Vec::new(),
            finish: FINISH_ERROR.to_owned(),
            // a character is at least one grapheme, so this fits
            error: Some(why.chars().take(ERROR_MAX).collect()),
            created_at: clock::now(),
        }
    }

    /// Everything said before `request`, read from the records it names
    /// and each held to its hash.
    ///
    /// # Errors
    ///
    /// In words, when the chain does not hold.
    async fn conversation(&mut self, request: &InferenceRequest) -> Result<Conversation, String> {
        let mut rounds: Vec<Vec<Turn>> = Vec::new();
        let mut at = request.clone();
        while let Some(after) = at.after.clone() {
            if rounds.len() == ROUNDS_MAX {
                return Err(format!(
                    "the work has more than {ROUNDS_MAX} rounds behind it"
                ));
            }
            let proposal = self.proposed(&after).await?;
            let mut round = vec![Turn::Proposed {
                text: proposal.text.clone(),
                calls: proposal.calls.clone(),
            }];
            for carried in &at.results {
                if proposal.proposed(&carried.id).is_none() {
                    return Err(format!(
                        "a result is carried for the call {:?}, which the proposal followed \
                         did not propose",
                        carried.id
                    ));
                }
                round.push(Turn::Answered {
                    id: carried.id.clone(),
                    answer: carried.answer.clone(),
                    is_error: carried.is_error,
                });
            }
            for carried in &at.refusals {
                if proposal.proposed(&carried.id).is_none() {
                    return Err(format!(
                        "a refusal is carried for the call {:?}, which the proposal followed \
                         did not propose",
                        carried.id
                    ));
                }
                round.push(Turn::Refused {
                    id: carried.id.clone(),
                    detail: carried.detail.clone(),
                });
            }
            rounds.push(round);
            let before = self.asked_before(&proposal.request).await?;
            if before.said != at.said || before.words != at.words {
                return Err("the request before is for other words of the user's".to_owned());
            }
            at = before;
        }
        let mut turns = vec![Turn::User(at.words)];
        turns.extend(rounds.into_iter().rev().flatten());
        Ok(Conversation {
            tools: request.tools.clone(),
            turns,
        })
    }

    /// The proposal a request says it follows, if this peer wrote it and
    /// holds it unchanged.
    async fn proposed(&mut self, after: &Ref) -> Result<InferenceResult, String> {
        let not_ours = || {
            format!(
                "the request follows {}, which is not a proposal this model peer holds",
                after.uri
            )
        };
        if after.did() != self.desk.did() || after.collection() != InferenceResult::NSID {
            return Err(not_ours());
        }
        let repo = self.desk.repo().await;
        let held = repo.get_record(InferenceResult::NSID, after.rkey());
        let held = held.ok().flatten().ok_or_else(not_ours)?;
        if cid_of(&held).map(|cid| cid.to_string()).ok().as_deref() != Some(&after.cid) {
            return Err(not_ours());
        }
        InferenceResult::read(&held).map_err(|_| not_ours())
    }

    /// The request an earlier proposal answered, if the repo read still
    /// holds it unchanged.
    async fn asked_before(&mut self, named: &Ref) -> Result<InferenceRequest, String> {
        let gone = || format!("the earlier request {} is gone, or has changed", named.uri);
        let requests = self.requests.read().await;
        if named.did() != requests.did() || named.collection() != InferenceRequest::NSID {
            return Err(gone());
        }
        let path = format!("{}/{}", InferenceRequest::NSID, named.rkey());
        let held = requests.entries().get(&path).map(ToString::to_string);
        if held.as_deref() != Some(&named.cid) {
            return Err(gone());
        }
        let record = requests.get_record(InferenceRequest::NSID, named.rkey());
        let record = record.ok().flatten().ok_or_else(gone)?;
        InferenceRequest::read(&record).map_err(|_| gone())
    }
}

/// What a tool's answer says, for a model to read: its text, or the whole
/// answer when it has none.
#[must_use]
pub fn answer_text(answer: &str) -> String {
    let parsed: Option<Value> = serde_json::from_str(answer).ok();
    let parts = parsed
        .as_ref()
        .and_then(|parsed| parsed.get("content")?.as_array());
    let texts: Vec<&str> = parts
        .into_iter()
        .flatten()
        .filter_map(|part| part.get("text")?.as_str())
        .collect();
    if texts.is_empty() {
        return answer.to_owned();
    }
    texts.join("\n")
}

/// A model behind any endpoint that speaks the chat completions protocol
/// `OpenAI` made common: Ollama and llama.cpp for a local model, and most
/// hosted ones.
///
/// The endpoint and the model's name are the operator's to give. There
/// is no default for either.
#[derive(Debug)]
pub struct OpenAi {
    client: reqwest::Client,
    url: String,
    model: String,
    key: Option<String>,
    system: Option<String>,
}

impl OpenAi {
    /// The model named `model` at `endpoint`, the base address the
    /// protocol's paths hang from (`https://example.com/v1`). One
    /// answer is waited on for `patience`: a model on a CPU is slow, so
    /// this is minutes.
    ///
    /// # Errors
    ///
    /// When the endpoint is not an `http` or `https` address, when the
    /// model's name is empty or longer than a proposal can carry, or
    /// when no HTTP client can be made.
    pub fn new(endpoint: &str, model: &str, patience: Duration) -> Result<OpenAi, ModelError> {
        let unusable = |reason: String| ModelError::Endpoint {
            endpoint: endpoint.to_owned(),
            reason,
        };
        let base = endpoint.trim_end_matches('/');
        if !(base.starts_with("http://") || base.starts_with("https://")) {
            return Err(unusable("it is not an http or https address".to_owned()));
        }
        // the name goes into every proposal, which holds it to this
        if model.trim().is_empty() || model.chars().count() > MODEL_NAME_MAX {
            return Err(ModelError::Name(model.to_owned()));
        }
        let client = reqwest::Client::builder().timeout(patience).build();
        Ok(OpenAi {
            client: client.map_err(|error| unusable(error.to_string()))?,
            url: format!("{base}/chat/completions"),
            model: model.to_owned(),
            key: None,
            system: None,
        })
    }

    /// Send this key with every request, as a bearer token. A hosted
    /// model needs one; a local one does not.
    #[must_use]
    pub fn with_key(mut self, key: impl Into<String>) -> OpenAi {
        self.key = Some(key.into());
        self
    }

    /// Begin every conversation with these instructions.
    #[must_use]
    pub fn with_system(mut self, system: impl Into<String>) -> OpenAi {
        self.system = Some(system.into());
        self
    }

    /// The request body for a conversation.
    fn body(&self, conversation: &Conversation) -> Value {
        let mut messages = Vec::new();
        if let Some(system) = &self.system {
            messages.push(json!({ "role": "system", "content": system }));
        }
        // the calls of the last proposal that have had no answer yet
        let mut open: Vec<String> = Vec::new();
        let close = |open: &mut Vec<String>, messages: &mut Vec<Value>| {
            // the protocol wants an answer for every call proposed, and
            // a call the concierge carried nothing for has none
            for id in open.drain(..) {
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": id,
                    "content": "No result: this call was not run.",
                }));
            }
        };
        for turn in &conversation.turns {
            match turn {
                Turn::User(words) => {
                    close(&mut open, &mut messages);
                    messages.push(json!({ "role": "user", "content": words }));
                }
                Turn::Proposed { text, calls } => {
                    close(&mut open, &mut messages);
                    let mut message = json!({
                        "role": "assistant",
                        "content": text.clone().unwrap_or_default(),
                    });
                    if !calls.is_empty() {
                        let calls = calls.iter().map(|call| {
                            json!({
                                "id": call.id,
                                "type": "function",
                                "function": { "name": call.name, "arguments": call.arguments },
                            })
                        });
                        message["tool_calls"] = calls.collect();
                    }
                    open = calls.iter().map(|call| call.id.clone()).collect();
                    messages.push(message);
                }
                Turn::Answered {
                    id,
                    answer,
                    is_error,
                } => {
                    open.retain(|open| open != id);
                    let said = answer_text(answer);
                    let content = match is_error {
                        true => format!("The tool failed: {said}"),
                        false => said,
                    };
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": id,
                        "content": content,
                    }));
                }
                Turn::Refused { id, detail } => {
                    open.retain(|open| open != id);
                    messages.push(json!({
                        "role": "tool",
                        "tool_call_id": id,
                        "content": format!("This call has no result: {detail}"),
                    }));
                }
            }
        }
        close(&mut open, &mut messages);
        let mut body = json!({ "model": self.model, "messages": messages, "stream": false });
        if !conversation.tools.is_empty() {
            let tools = conversation.tools.iter().map(|offered| {
                let listed: Value = serde_json::from_str(&offered.definition).unwrap_or_default();
                let mut function = json!({
                    // the name the model is shown, which may not be the
                    // service's own
                    "name": offered.name,
                    "parameters": listed.get("inputSchema").cloned().unwrap_or_else(|| json!({})),
                });
                if let Some(description) = listed.get("description").and_then(Value::as_str) {
                    function["description"] = json!(description);
                }
                json!({ "type": "function", "function": function })
            });
            body["tools"] = tools.collect();
        }
        body
    }

    /// Ask the endpoint, and answer with what it said as JSON.
    async fn ask(&self, body: &Value) -> Result<Value, ModelError> {
        let unreachable = |error: reqwest::Error| ModelError::Unreachable {
            url: self.url.clone(),
            // the cause, which is where reqwest says what went wrong
            reason: match std::error::Error::source(&error) {
                Some(cause) => format!("{error}: {cause}"),
                None => error.to_string(),
            },
        };
        let mut request = self
            .client
            .post(&self.url)
            .header("content-type", "application/json")
            .body(body.to_string());
        if let Some(key) = &self.key {
            request = request.bearer_auth(key);
        }
        let mut answer = request.send().await.map_err(unreachable)?;
        let status = answer.status();
        let mut said = Vec::new();
        while let Some(chunk) = answer.chunk().await.map_err(unreachable)? {
            if said.len() + chunk.len() > ANSWER_MAX {
                return Err(ModelError::Unreadable(format!(
                    "it is more than {ANSWER_MAX} bytes"
                )));
            }
            said.extend_from_slice(&chunk);
        }
        if !status.is_success() {
            let said = String::from_utf8_lossy(&said);
            return Err(ModelError::Refused {
                url: self.url.clone(),
                status: status.as_u16(),
                said: said.chars().take(500).collect(),
            });
        }
        serde_json::from_slice(&said)
            .map_err(|error| ModelError::Unreadable(format!("it is not JSON: {error}")))
    }
}

/// Read a chat completion as a proposal.
fn completion(said: &Value) -> Result<Proposal, ModelError> {
    let unreadable = |what: &str| ModelError::Unreadable(what.to_owned());
    let choice = said.get("choices").and_then(|choices| choices.get(0));
    let choice = choice.ok_or_else(|| unreadable("it has no choices"))?;
    let message = choice.get("message").filter(|message| message.is_object());
    let message = message.ok_or_else(|| unreadable("its first choice has no message"))?;
    let text = message.get("content").and_then(Value::as_str);
    let text = text.filter(|text| !text.trim().is_empty());
    let mut calls = Vec::new();
    let proposed = match message.get("tool_calls") {
        None | Some(Value::Null) => None,
        Some(Value::Array(proposed)) => Some(proposed),
        // calls that cannot be read are not the same as no calls
        Some(_) => return Err(unreadable("its tool calls are not a list")),
    };
    for (at, call) in proposed.into_iter().flatten().enumerate() {
        let function = call.get("function");
        let name = function.and_then(|function| function.get("name")?.as_str());
        let name = name.ok_or_else(|| unreadable("a tool call has no function name"))?;
        // the protocol says a string of JSON; some servers send the
        // object itself, and none at all means no arguments
        let arguments = match function.and_then(|function| function.get("arguments")) {
            None | Some(Value::Null) => "{}".to_owned(),
            Some(Value::String(text)) if text.trim().is_empty() => "{}".to_owned(),
            Some(Value::String(text)) => text.clone(),
            Some(other) => other.to_string(),
        };
        let id = call.get("id").and_then(Value::as_str);
        let id = id.filter(|id| !id.is_empty());
        calls.push(ProposedCall {
            // a server that gives a call no id gets one by its place
            id: id.map_or_else(|| format!("call-{}", at + 1), str::to_owned),
            name: name.to_owned(),
            arguments,
        });
    }
    let reason = choice.get("finish_reason").and_then(Value::as_str);
    Ok(Proposal {
        text: text.map(str::to_owned),
        calls,
        cut_short: reason == Some("length"),
    })
}

impl Model for OpenAi {
    fn name(&self) -> &str {
        &self.model
    }

    fn propose<'a>(
        &'a mut self,
        conversation: &'a Conversation,
    ) -> BoxFuture<'a, Result<Proposal, ModelError>> {
        Box::pin(async move {
            let said = self.ask(&self.body(conversation)).await?;
            completion(&said)
        })
    }
}

/// A model that follows three rules and has no opinions. It is for
/// tests, and for trying Geese end to end with nothing to download.
///
/// - Shown what came of the calls it proposed, results or refusals, it
///   says what they were and stops.
/// - Shown a proposal of its own that nothing came of, it says so and
///   stops.
/// - Otherwise it proposes the first tool on offer whose name is a word
///   of what the user said, with the first JSON object in those words as
///   the arguments. If the user named no tool, it lists the tools.
#[derive(Debug, Clone, Copy, Default)]
pub struct Rote;

impl Rote {
    fn say(conversation: &Conversation) -> Proposal {
        let said = |text: String| Proposal {
            text: Some(text),
            calls: Vec::new(),
            cut_short: false,
        };
        let mut answers = Vec::new();
        for turn in conversation.turns.iter().rev() {
            match turn {
                Turn::Answered { answer, .. } => {
                    answers.push(format!("The tool said: {}", answer_text(answer)));
                }
                Turn::Refused { detail, .. } => {
                    answers.push(format!("A call I proposed has no result: {detail}"));
                }
                Turn::Proposed { .. } if answers.is_empty() => {
                    return said("The call I proposed was not run.".to_owned());
                }
                Turn::Proposed { .. } => {
                    answers.reverse();
                    return said(answers.join("\n"));
                }
                Turn::User(_) => break,
            }
        }
        let words = conversation.turns.iter().find_map(|turn| match turn {
            Turn::User(words) => Some(words.as_str()),
            _ => None,
        });
        let words = words.unwrap_or_default();
        let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
        let named = conversation.tools.iter().find(|offered| {
            let mut spoken = words.split(|c| !is_word(c));
            spoken.any(|word| word == offered.name)
        });
        let Some(named) = named else {
            let names: Vec<&str> = conversation.tools.iter().map(|t| t.name.as_str()).collect();
            return said(format!(
                "Name a tool and I will propose it. I was offered: {}.",
                names.join(", ")
            ));
        };
        Proposal {
            text: None,
            calls: vec![ProposedCall {
                id: "call-1".to_owned(),
                name: named.name.clone(),
                arguments: first_object(words).unwrap_or_else(|| "{}".to_owned()),
            }],
            cut_short: false,
        }
    }
}

/// The first JSON object written out in `words`, as text.
fn first_object(words: &str) -> Option<String> {
    words.match_indices('{').find_map(|(start, _)| {
        let mut read = serde_json::Deserializer::from_str(&words[start..]).into_iter::<Value>();
        let object = read.next()?.ok()?;
        object.is_object().then(|| object.to_string())
    })
}

impl Model for Rote {
    fn name(&self) -> &str {
        "rote"
    }

    fn propose<'a>(
        &'a mut self,
        conversation: &'a Conversation,
    ) -> BoxFuture<'a, Result<Proposal, ModelError>> {
        Box::pin(async move { Ok(Rote::say(conversation)) })
    }
}
