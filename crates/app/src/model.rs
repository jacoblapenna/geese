//! What the window shows: the peer's phase, and once it runs, a look at
//! everything in its repos.
//!
//! The look is the one [`Dashboard::state`](geese::dashboard::Dashboard::state)
//! gives, read here into the few things this window shows of it.

use serde::Deserialize;
use serde_json::Value;

/// How far the user's peer has got.
#[derive(Debug, Clone, PartialEq)]
pub enum Phase {
    /// The peer is being opened.
    Starting,
    /// The model and each service are being connected, at the peer's
    /// front door.
    Connecting {
        /// The door's address, as `host:port`.
        door: String,
        /// The model, then each service.
        seats: Vec<Seat>,
    },
    /// The peer is doing its work.
    Running(Look),
    /// The peer could not start or could not go on, and why.
    Stopped(String),
}

/// A peer the user's peer works with, as its config names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seat {
    /// The operator's name for it.
    pub name: String,
    /// `model` or `service`.
    pub role: &'static str,
    /// Whether its hello is kept.
    pub connected: bool,
}

/// What is shown of the peer's repos.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Look {
    /// What the user asked for, newest first.
    pub asks: Vec<Ask>,
    /// Each service as it is read.
    pub services: Vec<Service>,
}

/// One thing the user asked for, and how it stands.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Ask {
    /// The record key of the ask.
    pub key: String,
    /// What was typed.
    pub words: String,
    /// How the work on it stands, in a word.
    pub state: String,
    /// And in a sentence.
    pub detail: String,
    /// The answer, once there is one.
    pub answer: Option<String>,
    /// The tool calls made for it.
    pub calls: Vec<Call>,
}

/// A record's address and hash.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Named {
    /// Where the record lives.
    pub uri: String,
    /// The hash of its bytes.
    pub cid: String,
}

/// One tool call, and how it stands.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Call {
    /// The call record.
    pub call: Named,
    /// The service it is for.
    pub service: String,
    /// The tool, by the service's name for it.
    pub tool: String,
    /// What the tool is called with.
    pub arguments: Value,
    /// How it stands, in a word.
    pub state: String,
    /// Whether it waits for the user's answer.
    pub needs_you: bool,
    /// What the tool answered.
    pub result: Option<String>,
    /// Why it was not run.
    pub refusal: Option<Refusal>,
}

/// Why a call was not run.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Refusal {
    /// In a word.
    pub reason: String,
    /// In a sentence.
    pub detail: String,
}

/// A service, as far as this window shows one.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Service {
    /// The operator's name for it.
    pub name: String,
    /// What is wrong with reading it, if anything is.
    pub trouble: Option<String>,
}

impl Look {
    /// Whether the call `named` waits for the user's answer.
    pub fn waits(&self, named: &Named) -> bool {
        let mut calls = self.asks.iter().flat_map(|ask| &ask.calls);
        calls.any(|call| call.needs_you && &call.call == named)
    }

    /// The look in what the peer's interface answers.
    ///
    /// # Errors
    ///
    /// When it is not shaped as this window reads it.
    pub fn read(state: &Value) -> Result<Look, String> {
        Look::deserialize(state).map_err(|error| error.to_string())
    }
}

/// A peer with something of everything in it, for a picture of the
/// window with no peer behind it.
pub fn sample() -> Phase {
    let call = |cid: &str, state: &str, waits: bool| {
        serde_json::json!({
            "call": { "uri": format!("at://did:key:zUser/com.example.call/{cid}"), "cid": cid },
            "service": "clock",
            "tool": "current_time",
            "arguments": { "timezone": "Pacific/Auckland" },
            "state": state,
            "needsYou": waits,
            "result": (!waits).then_some("09:41 on Saturday"),
            "refusal": null,
        })
    };
    let ask = |key: &str, words: &str, state: &str, answer: Option<&str>, calls: Vec<Value>| {
        serde_json::json!({
            "key": key,
            "words": words,
            "state": state,
            "detail": if answer.is_some() { "answered" } else { "a call waits for you" },
            "answer": answer,
            "calls": calls,
        })
    };
    let waiting = vec![call("bafyWaits", "waiting", true)];
    let done = vec![call("bafyDone", "done", false)];
    let look = serde_json::json!({
        "asks": [
            ask("b", "What time is it in Auckland?", "working", None, waiting),
            ask("a", "And an hour ago?", "done", Some("It was 09:41 on Saturday."), done),
        ],
        "services": [{ "name": "clock", "trouble": null }],
    });
    match Look::read(&look) {
        Ok(look) => Phase::Running(look),
        Err(why) => Phase::Stopped(why),
    }
}
