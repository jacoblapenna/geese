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
    /// The model as it is read, once one is added.
    #[serde(default)]
    pub model: Option<serde_json::Value>,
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
    /// The tools it offers, each with what the user's rules say of it.
    #[serde(default)]
    pub tools: Vec<Tool>,
    /// What the service peer says of itself, once it has said anything.
    #[serde(default)]
    pub status: Option<Status>,
}

/// What a service peer says of itself. It is the service's to write.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Status {
    /// Its own page, where what its server needs is typed. The peer
    /// hands this on only when it is a page on this machine.
    #[serde(default, deserialize_with = "words")]
    pub login: Option<String>,
    /// What it waits on a person for, when it does.
    #[serde(default, deserialize_with = "words")]
    pub needs: Option<String>,
}

/// A tool a service offers.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Tool {
    /// The service's name for it.
    pub name: String,
    /// What the service says it does, if it says so in words. This is
    /// the service's to write, so anything else there is read as nothing
    /// said: a service cannot stop the window with it.
    #[serde(default, deserialize_with = "words")]
    pub description: Option<String>,
    /// What the rules say of a call to it: `allow`, `ask` or `block`.
    pub mode: String,
}

fn words<'de, D: serde::Deserializer<'de>>(said: D) -> Result<Option<String>, D::Error> {
    Ok(Value::deserialize(said)?.as_str().map(str::to_owned))
}

/// A server found in a registry, and what adding it would do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    /// The server's name in the registry, and the version found.
    pub name: String,
    /// What the registry says it does.
    pub description: String,
    /// The program that would be run, as one line.
    pub command: String,
    /// The image its container would be run from.
    pub image: String,
    /// What would be typed on the service peer's own page.
    pub typed: Vec<String>,
    /// A name for it among the user's services, to start from.
    pub called: String,
}

/// A call walked back to the words it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Walk {
    /// Each record on the way, from the user's words to the call.
    pub steps: Vec<Step>,
}

/// One record on the way from the words to a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// What the record is, in a few words.
    pub what: &'static str,
    /// The DID of the peer that signed it.
    pub by: String,
    /// What it says.
    pub says: String,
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

/// A server found, for a picture of the window.
pub fn sample_offer() -> Offer {
    Offer {
        name: "com.example/clock 1.4.0".to_owned(),
        description: "Tells the time in any timezone.".to_owned(),
        command: "uvx clock-mcp==1.4.0".to_owned(),
        image: "geese-standin:python".to_owned(),
        typed: vec!["CLOCK_TOKEN".to_owned()],
        called: "clock".to_owned(),
    }
}

/// The call that waits in [`sample`], and a way back from it.
pub fn sample_walk() -> (Named, Walk) {
    let call = Named {
        uri: "at://did:key:zUser/com.example.call/bafyWaits".to_owned(),
        cid: "bafyWaits".to_owned(),
    };
    let step = |what, by: &str, says: &str| Step {
        what,
        by: format!("did:key:z{by}"),
        says: says.to_owned(),
    };
    let steps = vec![
        step("You asked", "User", "What time is it in Auckland?"),
        step("The concierge asked the model", "User", "2 tools offered"),
        step("The model proposed", "Model", "current_time"),
        step("The service offers the tool", "Clock", "current_time"),
        step("The concierge wrote the call", "User", "current_time {}"),
    ];
    (call, Walk { steps })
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
        "model": {},
        "services": [{
            "name": "clock",
            "trouble": null,
            "status": { "login": "http://127.0.0.1:8102/", "needs": "CLOCK_TOKEN is not typed yet" },
            "tools": [
                { "name": "current_time", "description": "The time in a timezone.", "mode": "ask" },
                { "name": "set_alarm", "description": null, "mode": "block" },
            ],
        }],
    });
    match Look::read(&look) {
        Ok(look) => Phase::Running(look),
        Err(why) => Phase::Stopped(why),
    }
}
