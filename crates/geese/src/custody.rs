//! Walk a call back to the user's words, and check every step.
//!
//! A call names the proposal it came from, the proposal names the request
//! it answers, and the request names the user's ask. Each of those is a
//! strong ref: an address and a hash. [`trace`] follows them and refuses
//! the chain if any record is missing, has changed since it was named, is
//! the wrong kind, or does not say what the step after it claims.
//!
//! A request late in a piece of work follows an earlier proposal and
//! carries the results that came back. [`trace`] walks those too, round by
//! round to the first request, so a model is never shown a result no
//! service wrote.
//!
//! This is the walk for a reader who can see every repo: the user's own
//! peer. A service peer cannot see a model's repo or another service's, so
//! it cannot run it; what a service peer checks before it acts is the
//! capability.
//!
//! It checks what the records say. It does not decide who may sign what:
//! that is the capability's job. A chain that holds says each step names
//! the one before it, unchanged. It does not say the proposal came from a
//! model the user chose or the answer from the service that owns the tool.
//! A [`Trace`] reports whose repo each step is in, and the caller must
//! hold those against what the user granted before trusting the chain.
//!
//! Nor can it see what is not there. A peer can delete a record from its
//! own repo, and a walk that starts from a call says nothing of calls that
//! were removed. Keeping what was seen is the job of the user's own peer.
//!
//! [`trace`] reads from records the caller has already verified. [`read`]
//! gathers them from a [`RepoMirror`], which checks each repo's commit
//! against its owner's key before it holds anything.

use std::collections::HashMap;

use fastatp::cid::Cid;
use fastatp::dagcbor::Value;
use fastatp::mirror::RepoMirror;
use thiserror::Error;

use crate::records::{
    Ask, Call, InferenceRequest, InferenceResult, Record, Ref, Tool, ToolResult, cid_of,
};
use crate::rules::Refusal;

/// Verified records by address. One address can have held more than one
/// record over time, and a ref names one of them by its hash, so every
/// one a reader verified is kept.
#[derive(Debug, Clone, Default)]
pub struct Records {
    held: HashMap<String, Vec<(Cid, Value)>>,
}

impl Records {
    /// No records.
    #[must_use]
    pub fn new() -> Records {
        Records::default()
    }

    /// Add the record that `uri` held under the hash `cid`.
    pub fn insert(&mut self, uri: String, cid: Cid, value: Value) {
        let versions = self.held.entry(uri).or_default();
        if !versions.iter().any(|(held, _)| *held == cid) {
            versions.push((cid, value));
        }
    }

    /// How many records are held, every version counted.
    #[must_use]
    pub fn len(&self) -> usize {
        self.held.values().map(Vec::len).sum()
    }

    /// Whether none is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    /// Every record `uri` is known to have held.
    fn at(&self, uri: &str) -> &[(Cid, Value)] {
        self.held.get(uri).map_or(&[], Vec::as_slice)
    }
}

/// The chain does not hold. The message says which step, and why.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error("{0}")]
pub struct Broken(pub String);

/// A call and everything behind it, each step checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trace {
    /// The user's ask.
    pub ask: Ask,
    /// The request that led to the proposal.
    pub request: InferenceRequest,
    /// The model's proposal.
    pub proposal: InferenceResult,
    /// The tool called.
    pub tool: Tool,
    /// The call.
    pub call: Call,
    /// Whose repo the ask is in.
    pub user: String,
    /// Whose repo the call is in.
    pub concierge: String,
    /// Whose repo the inference request is in.
    pub asker: String,
    /// Whose repo the proposal is in.
    pub model: String,
    /// Whose repo the tool is in.
    pub service: String,
    /// How many times the model was asked before it proposed this call.
    pub rounds: usize,
}

impl Trace {
    /// What the user said.
    #[must_use]
    pub fn words(&self) -> &str {
        &self.ask.text
    }
}

/// Add every record of a verified repo to `records`, by address.
///
/// # Errors
///
/// When the mirror holds a record it cannot decode.
pub fn read(mirror: &RepoMirror, records: &mut Records) -> Result<(), Broken> {
    for (path, cid) in mirror.entries() {
        let Some((collection, rkey)) = path.split_once('/') else {
            continue;
        };
        let uri = format!("at://{}/{path}", mirror.did());
        let value = mirror
            .get_record(collection, rkey)
            .map_err(|error| Broken(format!("the record at {uri} cannot be read: {error}")))?;
        if let Some(value) = value {
            records.insert(uri, cid.clone(), value);
        }
    }
    Ok(())
}

/// The record a ref names, if it is there, unchanged, and of this kind.
fn follow<R: Record>(records: &Records, named: &Ref, step: &str) -> Result<R, Broken> {
    let uri = &named.uri;
    let versions = records.at(uri);
    if versions.is_empty() {
        return Err(Broken(format!("{step}: no record at {uri}")));
    }
    // the one that was named: held under that hash, and hashing to it
    let named_one = versions.iter().find(|(cid, value)| {
        let hashed = cid_of(value).map(|cid| cid.to_string());
        cid.to_string() == named.cid && hashed.as_deref() == Ok(named.cid.as_str())
    });
    let Some((_, value)) = named_one else {
        return Err(Broken(format!(
            "{step}: the record at {uri} is not the one that was named"
        )));
    };
    if named.collection() != R::NSID {
        return Err(Broken(format!("{step}: {uri} is not a {}", R::NSID)));
    }
    R::read(value).map_err(|error| Broken(format!("{step}: the record at {uri} is {error}")))
}

/// Hold one call to the proposal it names and the request that proposal
/// answers: the model proposed it, with these arguments, for this tool, and
/// was shown the tool as its record says. Answers with the tool. `step`
/// names the call in a refusal.
fn check_call(
    records: &Records,
    call: &Call,
    proposal: &InferenceResult,
    request: &InferenceRequest,
    step: &str,
) -> Result<Tool, Broken> {
    let tool: Tool = follow(records, &call.tool, &format!("{step}'s tool"))?;
    if tool.name != call.name {
        return Err(Broken(format!(
            "{step} is for {:?}, but the tool it names is {:?}",
            call.name, tool.name
        )));
    }
    let Some(proposed) = proposal.proposed(&call.id) else {
        return Err(Broken(format!(
            "{step}: the proposal has no call {:?}",
            call.id
        )));
    };
    if proposed.arguments != call.arguments {
        return Err(Broken(format!(
            "{step}'s arguments are not the ones proposed as {:?}",
            call.id
        )));
    }
    // the model names a tool by the name it was shown, and one name is one tool
    let Some(shown) = request.offered(&proposed.name) else {
        return Err(Broken(format!(
            "{step}: the model proposed {:?}, a tool it was never offered",
            proposed.name
        )));
    };
    if shown.tool != call.tool {
        return Err(Broken(format!(
            "{step} is for another tool than the one offered as {:?}",
            proposed.name
        )));
    }
    if shown.definition != tool.definition {
        return Err(Broken(format!(
            "{step}: the tool the model was shown is not what the tool's record says"
        )));
    }
    Ok(tool)
}

/// Walk one call back to the user's ask.
///
/// # Errors
///
/// [`Broken`], naming the first step that does not hold.
pub fn trace(call: &Ref, records: &Records) -> Result<Trace, Broken> {
    let the_call: Call = follow(records, call, "the call")?;
    let proposal: InferenceResult = follow(records, &the_call.proposal, "the call's proposal")?;
    let request: InferenceRequest = follow(records, &proposal.request, "the proposal's request")?;
    let tool = check_call(records, &the_call, &proposal, &request, "the call")?;

    let ask: Ask = follow(records, &request.said, "the request's ask")?;
    if request.words != ask.text {
        return Err(Broken(
            "the words the model was given are not the words the user signed".to_owned(),
        ));
    }
    let rounds = earlier(records, &request)?;

    Ok(Trace {
        user: request.said.did().to_owned(),
        concierge: call.did().to_owned(),
        asker: proposal.request.did().to_owned(),
        model: the_call.proposal.did().to_owned(),
        service: the_call.tool.did().to_owned(),
        ask,
        request,
        proposal,
        tool,
        call: the_call,
        rounds,
    })
}

/// Check every round before this request, back to the first. Answers with
/// how many requests the work has had, this one included.
fn earlier(records: &Records, last: &InferenceRequest) -> Result<usize, Broken> {
    let mut request = last.clone();
    let mut rounds = 1;
    while let Some(after) = request.after.clone() {
        let step = format!("round {rounds} back");
        let before: InferenceResult =
            follow(records, &after, &format!("{step}: the proposal followed"))?;
        for carried in &request.results {
            let result: ToolResult = follow(
                records,
                &carried.result,
                &format!("{step}: a carried result"),
            )?;
            if result.answer != carried.answer || result.is_error != carried.is_error {
                return Err(Broken(format!(
                    "{step}: the model was shown an answer the service did not give"
                )));
            }
            if result.call != carried.call {
                return Err(Broken(format!(
                    "{step}: a carried result answers another call than it is shown for"
                )));
            }
        }
        for carried in &request.refusals {
            let refusal: Refusal = follow(
                records,
                &carried.refusal,
                &format!("{step}: a carried refusal"),
            )?;
            if refusal.reason != carried.reason || refusal.detail != carried.detail {
                return Err(Broken(format!(
                    "{step}: the model was shown a refusal the service did not write"
                )));
            }
            if refusal.call != carried.call {
                return Err(Broken(format!(
                    "{step}: a carried refusal is of another call than it is shown for"
                )));
            }
        }
        let prior: InferenceRequest = follow(
            records,
            &before.request,
            &format!("{step}: the request before"),
        )?;
        // each answer the model was shown, a result or a refusal, is for
        // a call it had proposed, held to the same checks as the call
        // being traced
        let results = request.results.iter();
        let results = results.map(|carried| (&carried.call, &carried.id, "result"));
        let refusals = request.refusals.iter();
        let refusals = refusals.map(|carried| (&carried.call, &carried.id, "refusal"));
        for (call, id, kind) in results.chain(refusals) {
            let answered: Call =
                follow(records, call, &format!("{step}: a carried {kind}'s call"))?;
            if answered.proposal != after {
                return Err(Broken(format!(
                    "{step}: a carried {kind} is not for a call of the proposal followed"
                )));
            }
            let named = format!("{step}: an answered call");
            check_call(records, &answered, &before, &prior, &named)?;
            if &answered.id != id {
                return Err(Broken(format!(
                    "{step}: a {kind} was shown to the model as the answer to {id:?}, and it \
                     answers {:?}",
                    answered.id
                )));
            }
        }
        if prior.said != request.said || prior.words != request.words {
            return Err(Broken(format!(
                "{step}: the request before is for other words of the user's"
            )));
        }
        request = prior;
        rounds += 1;
    }
    Ok(rounds)
}
