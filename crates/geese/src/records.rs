//! The records every peer in the cast reads and writes.
//!
//! Nothing in Geese is a call past a service peer's own MCP hop. Each step
//! is a signed record in the repo of the peer that took it, pointing at the
//! exact records it acted on:
//!
//! | Record | What it is | Whose repo |
//! | --- | --- | --- |
//! | [`Ask`] | the user's words | the user's |
//! | [`Tool`] | one tool a service offers | that service peer's |
//! | [`InferenceRequest`] | the concierge asks a model | the concierge's |
//! | [`InferenceResult`] | the model's proposal | the model peer's |
//! | [`Call`] | one tool call the concierge makes | the concierge's |
//! | [`ToolResult`] | what the service answered | that service peer's |
//!
//! The records a user signs to say what a service may do, and the
//! refusal a service peer writes for a call with no result, are in
//! [`crate::rules`]. A service peer's own status is in
//! [`crate::service`], and a model peer is [`crate::inference`].
//!
//! A call names the proposal that led to it, the proposal names the request
//! it answers, and the request names the user's ask. [`crate::custody`]
//! walks that chain back.
//!
//! The type names are the same in every install. Who signed a record is the
//! operator's own DID; what kind of record it is belongs to the project.
//!
//! A record is read with [`Record::read`] and made with [`Record::record`].
//! Both hold it to its lexicon and to the rules its lexicon cannot say, so
//! a record that breaks one is never written and never acted on. Those
//! rules are about the one record: that each ref names the right type of
//! record, that a text is the JSON it should be. Whether the record a ref
//! names exists and says what this one claims takes the other record, and
//! is [`crate::custody`]'s to check.

use std::collections::HashSet;

use fastatp::cid::Cid;
use fastatp::dagcbor::{self, Value};
use fastatp::lexicon::{Lexicon, LexiconObject};
use thiserror::Error;

use crate::rules::Refusal;

/// The most JSON one field carries, in UTF-8 bytes. A record is one block
/// in a repo and a peer holds it in memory, so anything larger is not a
/// record.
pub const JSON_MAX: usize = 256 * 1024;

/// How a proposal ended: the model was done.
pub const FINISH_STOP: &str = "stop";
/// How a proposal ended: the model proposes tool calls.
pub const FINISH_CALLS: &str = "calls";
/// How a proposal ended: the model ran out of room.
pub const FINISH_LENGTH: &str = "length";
/// How a proposal ended: the model failed.
pub const FINISH_ERROR: &str = "error";

/// Why something is not a record of the type it claims to be.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error("not a valid {nsid}: {message}")]
pub struct Invalid {
    /// The record type.
    pub nsid: &'static str,
    /// What is wrong with it.
    pub message: String,
}

/// A Geese record type: a lexicon, and the rules a lexicon cannot say.
pub trait Record: Lexicon + Sized {
    /// The rules this type's lexicon cannot say: that two fields agree,
    /// that a text is JSON of the right shape.
    ///
    /// # Errors
    ///
    /// The first rule the record breaks.
    fn check(&self) -> Result<(), String>;

    /// The record, ready to sign. Refused when it breaks its lexicon or
    /// one of its rules.
    ///
    /// # Errors
    ///
    /// What the record breaks.
    fn record(&self) -> Result<Value, Invalid> {
        self.check().map_err(invalid::<Self>)?;
        self.to_value().map_err(|e| invalid::<Self>(e.to_string()))
    }

    /// Read a record of this type. Refused when it is another type, or
    /// breaks its lexicon or one of its rules.
    ///
    /// # Errors
    ///
    /// What the record breaks.
    fn read(record: &Value) -> Result<Self, Invalid> {
        let read = Self::from_value(record).map_err(|e| invalid::<Self>(e.to_string()))?;
        read.check().map_err(invalid::<Self>)?;
        Ok(read)
    }
}

fn invalid<R: Lexicon>(message: String) -> Invalid {
    Invalid {
        nsid: R::NSID,
        message,
    }
}

// A record holds no fractional numbers, and a tool's definition, arguments
// and answer are whatever JSON the service and the model make of them: 0.7
// included. So that JSON travels as text, byte for byte, and its hash covers
// exactly what the service or the model wrote.
//
// It is also why any MCP server works. A Tool carries the server's whole
// tool definition and a ToolResult its whole answer, as given, so a field
// this code has never heard of (one a later MCP revision adds, or a server's
// own) is kept and signed like the rest. Geese lifts out only what it must
// check.

/// Read a text as a JSON object. `what` names the field in the refusal.
fn json_object(
    text: &str,
    what: &str,
) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    // serde_json reads JSON and nothing more: NaN and Infinity, which some
    // parsers take, are refused here, so every peer agrees on what was said
    match serde_json::from_str(text) {
        Ok(serde_json::Value::Object(object)) => Ok(object),
        Ok(_) => Err(format!("{what} must be a JSON object")),
        Err(error) => Err(format!("{what} is not JSON: {error}")),
    }
}

/// Read a text as a tool the way an MCP server lists one: an object with a
/// name and an `inputSchema` object. Answers with the name.
fn listed_tool(text: &str, what: &str) -> Result<String, String> {
    let listed = json_object(text, what)?;
    let Some(name) = listed.get("name").and_then(|name| name.as_str()) else {
        return Err(format!("{what} has no name"));
    };
    if !listed.get("inputSchema").is_some_and(|s| s.is_object()) {
        return Err(format!("{what} has no inputSchema object"));
    }
    Ok(name.to_owned())
}

/// Read a text as a tool's answer the way an MCP server gives one: an
/// object with a `content` list. Answers with whether it says it failed.
fn answered(text: &str, what: &str) -> Result<bool, String> {
    let given = json_object(text, what)?;
    if !given.get("content").is_some_and(|c| c.is_array()) {
        return Err(format!("{what} has no content list"));
    }
    match given.get("isError") {
        None => Ok(false),
        Some(serde_json::Value::Bool(said)) => Ok(*said),
        Some(_) => Err(format!("{what}'s isError is not true or false")),
    }
}

/// A strong ref: which record, and exactly which version of it.
///
/// The URI says where the record lives; the CID is the hash of its bytes.
/// A ref to a record that has since changed no longer matches, so nobody
/// can quietly edit a step after another was built on it.
#[derive(LexiconObject, Debug, Clone, PartialEq, Eq, Hash)]
pub struct Ref {
    /// Where the record lives: `at://<did>/<collection>/<record key>`.
    #[lexicon(format = "at-uri")]
    pub uri: String,
    /// The hash of the record's bytes.
    #[lexicon(format = "cid")]
    pub cid: String,
}

impl Ref {
    /// The ref to `record`, kept in `did`'s repo under `collection` and
    /// `rkey`.
    ///
    /// # Errors
    ///
    /// When the record cannot be encoded, and so has no hash.
    pub fn to(
        did: &str,
        collection: &str,
        rkey: &str,
        record: &Value,
    ) -> Result<Ref, dagcbor::DagCborError> {
        Ok(Ref {
            uri: format!("at://{did}/{collection}/{rkey}"),
            cid: cid_of(record)?.to_string(),
        })
    }

    fn parts(&self) -> impl Iterator<Item = &str> {
        self.uri
            .strip_prefix("at://")
            .unwrap_or_default()
            .split('/')
    }

    /// The repo the record is in.
    #[must_use]
    pub fn did(&self) -> &str {
        self.parts().next().unwrap_or_default()
    }

    /// The record's collection, which is its type.
    #[must_use]
    pub fn collection(&self) -> &str {
        self.parts().nth(1).unwrap_or_default()
    }

    /// The record's key in its collection.
    #[must_use]
    pub fn rkey(&self) -> &str {
        self.parts().nth(2).unwrap_or_default()
    }

    /// A record key made from this ref: a hash of the address and the
    /// record's own hash together. Whatever answers one exact record is
    /// kept under it (the user's approval of a call, the service's
    /// result), so there is one answer and it is found without
    /// searching. The same bytes at two addresses are two records, and
    /// get two keys.
    #[must_use]
    pub fn key(&self) -> String {
        let named = format!("{}\n{}", self.uri, self.cid);
        Cid::from_raw(named.as_bytes()).to_string()
    }

    /// Hold this ref to naming a record of type `R`. `what` names the
    /// field in the refusal.
    fn names<R: Lexicon>(&self, what: &str) -> Result<(), String> {
        if self.collection() == R::NSID {
            return Ok(());
        }
        Err(format!("{what} must name a {}, not {}", R::NSID, self.uri))
    }
}

/// A record's CID, from its bytes: what a strong ref pins.
///
/// # Errors
///
/// When the record cannot be encoded.
pub fn cid_of(record: &Value) -> Result<Cid, dagcbor::DagCborError> {
    Ok(Cid::from_dag_cbor(&dagcbor::encode(record)?))
}

// --- the records, in the order a request writes them ----------------------

/// The user, in the user's own repo: what they want, in their own words.
///
/// Every call the assistant makes checks back to one of these.
#[derive(Lexicon, Debug, Clone, PartialEq, Eq)]
#[lexicon(nsid = "here.geese.ask")]
pub struct Ask {
    /// What the user said.
    #[lexicon(min_length = 1, max_graphemes = 20000)]
    pub text: String,
    /// When they said it.
    #[lexicon(rename = "createdAt", format = "datetime")]
    pub created_at: String,
}

impl Record for Ask {
    fn check(&self) -> Result<(), String> {
        Ok(())
    }
}

/// A service peer, in its own repo: one tool its service offers.
///
/// `definition` is the tool as its MCP server lists it, whole and
/// unchanged: its description, its argument schema, and anything else the
/// server says. What it says about itself, a "read-only" hint included, is
/// the service's claim and not a fact. `name` is lifted out of it, because
/// a call is matched to its tool by name.
#[derive(Lexicon, Debug, Clone, PartialEq, Eq)]
#[lexicon(nsid = "here.geese.tool", key = "any")]
pub struct Tool {
    /// The tool's name, as its service knows it.
    #[lexicon(min_length = 1, max_length = 256)]
    pub name: String,
    /// The server's own tool object, as given, as JSON text.
    #[lexicon(max_length = 262144)]
    pub definition: String,
    /// When the service peer wrote this.
    #[lexicon(rename = "createdAt", format = "datetime")]
    pub created_at: String,
}

impl Tool {
    /// The record key a tool of this name is kept under: a hash of the
    /// name. A service may name a tool with characters a record key
    /// cannot hold, and one rule for every name is simpler than two.
    #[must_use]
    pub fn key(name: &str) -> String {
        Cid::from_raw(name.as_bytes()).to_string()
    }

    /// What the service says the tool does, if it says.
    #[must_use]
    pub fn description(&self) -> Option<String> {
        let listed = json_object(&self.definition, "the definition").ok()?;
        listed.get("description")?.as_str().map(str::to_owned)
    }

    /// The JSON Schema of the tool's arguments.
    #[must_use]
    pub fn input_schema(&self) -> Option<serde_json::Value> {
        let listed = json_object(&self.definition, "the definition").ok()?;
        listed.get("inputSchema").cloned()
    }
}

impl Record for Tool {
    fn check(&self) -> Result<(), String> {
        if listed_tool(&self.definition, "the definition")? != self.name {
            return Err("the definition is for another tool than `name` says".to_owned());
        }
        Ok(())
    }
}

/// A [`Tool`] as a model is shown it: the record, and what the record says.
///
/// A model peer has no tunnel to a service peer, so it cannot read the tool
/// record itself. The concierge carries the copy, and the ref lets anyone
/// who can read both check the copy is true.
///
/// `name` is the name the model is shown, and it is unique in its request:
/// a model proposes a tool by name alone, so one name must mean one tool.
/// When two services offer a tool of the same name, the concierge shows
/// them under two names. The definition keeps the service's own.
#[derive(LexiconObject, Debug, Clone, PartialEq, Eq)]
pub struct OfferedTool {
    /// The service peer's tool record.
    pub tool: Ref,
    /// The tool's name as the model is shown it.
    #[lexicon(min_length = 1, max_length = 256)]
    pub name: String,
    /// The tool record's definition, copied.
    #[lexicon(max_length = 262144)]
    pub definition: String,
}

/// A [`ToolResult`] as a model is shown it, carried for the same reason an
/// [`OfferedTool`] is.
#[derive(LexiconObject, Debug, Clone, PartialEq, Eq)]
pub struct CarriedResult {
    /// The service peer's result record.
    pub result: Ref,
    /// The call it answers.
    pub call: Ref,
    /// Which call of the proposal followed that was: the model's own id
    /// for it. A model peer cannot read the concierge's call record, and
    /// this is how it puts an answer beside the call it proposed.
    #[lexicon(min_length = 1, max_length = 128)]
    pub id: String,
    /// The result record's answer, copied.
    #[lexicon(max_length = 262144)]
    pub answer: String,
    /// Whether the tool failed, as the result record says.
    #[lexicon(rename = "isError")]
    pub is_error: bool,
}

/// A [`Refusal`] as a model is shown it: a call the model proposed that
/// has no result, and why. Carried for the same reason a
/// [`CarriedResult`] is, so a model can tell the user what was not done
/// instead of guessing.
#[derive(LexiconObject, Debug, Clone, PartialEq, Eq)]
pub struct CarriedRefusal {
    /// The service peer's refusal record.
    pub refusal: Ref,
    /// The call it answers.
    pub call: Ref,
    /// Which call of the proposal followed that was: the model's own id
    /// for it.
    #[lexicon(min_length = 1, max_length = 128)]
    pub id: String,
    /// The refusal record's reason, copied.
    #[lexicon(min_length = 1, max_length = 64)]
    pub reason: String,
    /// The refusal record's detail, copied.
    #[lexicon(max_graphemes = 1000)]
    pub detail: String,
}

/// The concierge, in its own repo: a question for the model it thinks with.
///
/// The first request of a piece of work carries the user's words and the
/// tools on offer. Each later one names the proposal it follows and carries
/// the results that came back, so the whole conversation is the chain of
/// requests and proposals, and the model peer reads it from records.
#[derive(Lexicon, Debug, Clone, PartialEq, Eq)]
#[lexicon(nsid = "here.geese.inference.request")]
pub struct InferenceRequest {
    /// The user's ask, exactly as the user signed it.
    pub said: Ref,
    /// What the ask says, carried for the model.
    #[lexicon(min_length = 1, max_graphemes = 20000)]
    pub words: String,
    /// The tools the model may propose.
    pub tools: Vec<OfferedTool>,
    /// The proposal this follows. Left out on the first request.
    pub after: Option<Ref>,
    /// What came back for the calls of the proposal this follows.
    pub results: Vec<CarriedResult>,
    /// The calls of the proposal this follows that have no result, and
    /// why.
    pub refusals: Vec<CarriedRefusal>,
    /// When the concierge asked.
    #[lexicon(rename = "createdAt", format = "datetime")]
    pub created_at: String,
}

impl InferenceRequest {
    /// The tool the model was shown under this name.
    #[must_use]
    pub fn offered(&self, name: &str) -> Option<&OfferedTool> {
        self.tools.iter().find(|offered| offered.name == name)
    }
}

impl Record for InferenceRequest {
    fn check(&self) -> Result<(), String> {
        self.said.names::<Ask>("`said`")?;
        if let Some(after) = &self.after {
            after.names::<InferenceResult>("`after`")?;
        }
        let carries = !(self.results.is_empty() && self.refusals.is_empty());
        if carries && self.after.is_none() {
            return Err(
                "results and refusals answer a proposal's calls: name it in `after`".to_owned(),
            );
        }
        let mut names = HashSet::new();
        for offered in &self.tools {
            if !names.insert(offered.name.as_str()) {
                return Err(format!("two tools are offered as {:?}", offered.name));
            }
            offered.tool.names::<Tool>("an offered tool")?;
            // the name inside is the service's own, which the model may be
            // shown under another; the shape is a tool's either way
            listed_tool(&offered.definition, "an offered tool's definition")?;
        }
        let mut answered_ids = HashSet::new();
        for carried in &self.results {
            if !answered_ids.insert(carried.id.as_str()) {
                return Err(format!(
                    "two carried results answer the proposed call {:?}",
                    carried.id
                ));
            }
            carried.result.names::<ToolResult>("a carried result")?;
            carried.call.names::<Call>("a carried result's call")?;
            if answered(&carried.answer, "a carried result's answer")? != carried.is_error {
                return Err("a carried result's `isError` is not what its answer says".to_owned());
            }
        }
        for carried in &self.refusals {
            // a call ends in a result or in a refusal, never both
            if !answered_ids.insert(carried.id.as_str()) {
                return Err(format!(
                    "two carried answers are for the proposed call {:?}",
                    carried.id
                ));
            }
            carried.refusal.names::<Refusal>("a carried refusal")?;
            carried.call.names::<Call>("a carried refusal's call")?;
        }
        Ok(())
    }
}

/// One tool call a model proposes. A proposal, and nothing more: no service
/// acts on it. The concierge checks it and commits a [`Call`] of its own.
#[derive(LexiconObject, Debug, Clone, PartialEq, Eq)]
pub struct ProposedCall {
    /// The model's own name for this call, unique in its proposal.
    #[lexicon(min_length = 1, max_length = 128)]
    pub id: String,
    /// The tool, by the name the model was shown.
    #[lexicon(min_length = 1, max_length = 256)]
    pub name: String,
    /// The arguments, a JSON object as text.
    #[lexicon(max_length = 262144)]
    pub arguments: String,
}

/// A model peer, in its own repo: the model's proposal for one request.
///
/// It is kept under the key of the request it answers ([`Ref::key`]), so
/// a request has one proposal from a model peer.
#[derive(Lexicon, Debug, Clone, PartialEq, Eq)]
#[lexicon(nsid = "here.geese.inference.result", key = "any")]
pub struct InferenceResult {
    /// The request this answers.
    pub request: Ref,
    /// What answered: the model's name, as its peer knows it.
    #[lexicon(min_length = 1, max_graphemes = 200)]
    pub model: String,
    /// What the model says to the user, if anything.
    #[lexicon(max_graphemes = 100000)]
    pub text: Option<String>,
    /// The tool calls it proposes.
    pub calls: Vec<ProposedCall>,
    /// How it ended: `calls` when, and only when, it proposes calls.
    #[lexicon(known_values("stop", "calls", "length", "error"))]
    pub finish: String,
    /// Why there is no proposal, in the model peer's words. There when,
    /// and only when, `finish` is `error`.
    #[lexicon(min_length = 1, max_graphemes = 1000)]
    pub error: Option<String>,
    /// When the model peer wrote this.
    #[lexicon(rename = "createdAt", format = "datetime")]
    pub created_at: String,
}

impl InferenceResult {
    /// The proposed call with this id.
    #[must_use]
    pub fn proposed(&self, id: &str) -> Option<&ProposedCall> {
        self.calls.iter().find(|call| call.id == id)
    }
}

impl Record for InferenceResult {
    fn check(&self) -> Result<(), String> {
        self.request.names::<InferenceRequest>("`request`")?;
        let known = [FINISH_STOP, FINISH_CALLS, FINISH_LENGTH, FINISH_ERROR];
        if !known.contains(&self.finish.as_str()) {
            return Err(format!(
                "`finish` is {:?}, not one of {known:?}",
                self.finish
            ));
        }
        let mut ids = HashSet::new();
        for call in &self.calls {
            if !ids.insert(call.id.as_str()) {
                return Err(format!("two proposed calls share the id {:?}", call.id));
            }
            json_object(&call.arguments, "a proposed call's arguments")?;
        }
        // a proposal that stopped, ran out of room or failed proposes nothing
        if self.calls.is_empty() == (self.finish == FINISH_CALLS) {
            return Err("`finish` is \"calls\" when, and only when, calls are proposed".to_owned());
        }
        if self.error.is_some() != (self.finish == FINISH_ERROR) {
            return Err("`error` says why when, and only when, `finish` is \"error\"".to_owned());
        }
        Ok(())
    }
}

/// The concierge, in its own repo: one tool call, for one service peer.
///
/// It names the proposal it came from and which of the proposal's calls it
/// is, and it pins the exact tool record it is for. `name` is the tool's
/// own name, the one its service knows it by. The arguments are the
/// proposal's, unchanged.
#[derive(Lexicon, Debug, Clone, PartialEq, Eq)]
#[lexicon(nsid = "here.geese.call")]
pub struct Call {
    /// The model's proposal this call came from.
    pub proposal: Ref,
    /// Which of the proposal's calls this is.
    #[lexicon(min_length = 1, max_length = 128)]
    pub id: String,
    /// The service peer's tool record.
    pub tool: Ref,
    /// The tool's own name.
    #[lexicon(min_length = 1, max_length = 256)]
    pub name: String,
    /// The arguments, a JSON object as text.
    #[lexicon(max_length = 262144)]
    pub arguments: String,
    /// When the concierge made the call.
    #[lexicon(rename = "createdAt", format = "datetime")]
    pub created_at: String,
}

impl Record for Call {
    fn check(&self) -> Result<(), String> {
        self.proposal.names::<InferenceResult>("`proposal`")?;
        self.tool.names::<Tool>("`tool`")?;
        json_object(&self.arguments, "the arguments").map(|_| ())
    }
}

/// A service peer, in its own repo: what its service answered to one call.
///
/// `answer` is the MCP server's result as it was given, whole and
/// unchanged. A tool that failed is a result too, so every call ends in a
/// record; `is_error` is lifted out of the answer so a reader need not
/// parse it.
///
/// It is kept under the key of the call it answers ([`Ref::key`]), so a
/// call has one answer and a second run cannot add another.
#[derive(Lexicon, Debug, Clone, PartialEq, Eq)]
#[lexicon(nsid = "here.geese.result", key = "any")]
pub struct ToolResult {
    /// The call this answers.
    pub call: Ref,
    /// The server's own tool result, as given, as JSON text.
    #[lexicon(max_length = 262144)]
    pub answer: String,
    /// Whether the tool failed, as the answer says.
    #[lexicon(rename = "isError")]
    pub is_error: bool,
    /// When the service peer wrote this.
    #[lexicon(rename = "createdAt", format = "datetime")]
    pub created_at: String,
}

impl Record for ToolResult {
    fn check(&self) -> Result<(), String> {
        self.call.names::<Call>("`call`")?;
        if answered(&self.answer, "the answer")? != self.is_error {
            return Err("`isError` is not what the answer says".to_owned());
        }
        Ok(())
    }
}

/// The NSID of every record type here, in the order a request writes them.
pub const RECORDS: [&str; 6] = [
    Ask::NSID,
    Tool::NSID,
    InferenceRequest::NSID,
    InferenceResult::NSID,
    Call::NSID,
    ToolResult::NSID,
];
