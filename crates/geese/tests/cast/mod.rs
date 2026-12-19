//! A cast for tests: four peers with their own keys and signed repos, and
//! one piece of work written across them the way the real cast writes it.

#![allow(
    clippy::unwrap_used,
    dead_code,
    reason = "test support: a failed unwrap is a failed test, and no one test uses all of it"
)]

use std::collections::HashMap;

use fastatp::crypto::{SIGNING_ALGORITHM, Signer};
use fastatp::mirror::RepoMirror;
use fastatp::repo::Repo;
use fastatp::resolver::KeyResolver;
use fastatp::storage::Storage;
use fastatp::tid::generate_tid;
use geese::clock::now;
use geese::custody::{self, Records};
use geese::records::{
    Ask, Call, CarriedResult, FINISH_CALLS, InferenceRequest, InferenceResult, OfferedTool,
    ProposedCall, Record, Ref, Tool, ToolResult,
};

pub const WORDS: &str = "What time is it in Lisbon?";
pub const ARGUMENTS: &str = r#"{"timezone": "Europe/Lisbon", "precision": 0.5}"#;
pub const ANSWER: &str = r#"{"content": [{"type": "text", "text": "14:02"}], "isError": false}"#;
pub const TOOL: &str = "get_current_time";

/// A tool as an MCP server lists it.
pub fn definition(name: &str) -> String {
    serde_json::json!({
        "name": name,
        "description": "The time.",
        "inputSchema": {"type": "object", "properties": {"timezone": {"type": "string"}}},
    })
    .to_string()
}

/// One peer: a key of its own and the repo only that key writes.
pub struct Peer {
    pub repo: Repo,
}

impl Peer {
    pub async fn boot() -> Peer {
        let signer = Signer::generate(SIGNING_ALGORITHM);
        let did = signer.did_key();
        Peer {
            repo: Repo::create(did, signer, Storage::memory()).await.unwrap(),
        }
    }

    pub fn did(&self) -> &str {
        self.repo.did()
    }

    /// Sign a record into this peer's repo, and answer with the ref to it.
    pub async fn write<R: Record>(&mut self, record: &R) -> Ref {
        self.write_at(record, &generate_tid()).await
    }

    pub async fn write_at<R: Record>(&mut self, record: &R, rkey: &str) -> Ref {
        let value = record.record().unwrap();
        let named = Ref::to(self.repo.did(), R::NSID, rkey, &value).unwrap();
        self.repo.put_record(R::NSID, rkey, value).await.unwrap();
        named
    }

    /// This repo as another peer reads it: fetched whole, signature checked.
    pub async fn mirror(&self) -> RepoMirror {
        let mut mirror = RepoMirror::new(self.did(), KeyResolver);
        let car = self.repo.export_car().unwrap();
        mirror.load_checkpoint(&car).await.unwrap();
        mirror
    }
}

/// One request, start to finish, and the ref to each step.
pub struct Work {
    pub user: Peer,
    pub concierge: Peer,
    pub model: Peer,
    pub service: Peer,
    pub refs: HashMap<&'static str, Ref>,
}

impl Work {
    pub fn named(&self, step: &str) -> Ref {
        self.refs[step].clone()
    }

    /// Every record of every peer, as a reader who verified each repo
    /// holds them.
    pub async fn records(&self) -> Records {
        let mut records = Records::new();
        for peer in [&self.user, &self.concierge, &self.model, &self.service] {
            custody::read(&peer.mirror().await, &mut records).unwrap();
        }
        records
    }

    pub fn offer(&self) -> OfferedTool {
        OfferedTool {
            tool: self.named("tool"),
            name: TOOL.to_owned(),
            definition: definition(TOOL),
        }
    }

    pub fn request(&self) -> InferenceRequest {
        InferenceRequest {
            said: self.named("ask"),
            words: WORDS.to_owned(),
            tools: vec![self.offer()],
            after: None,
            results: vec![],
            refusals: Vec::new(),
            created_at: now(),
        }
    }

    pub fn proposal(&self, request: &str, id: &str) -> InferenceResult {
        InferenceResult {
            request: self.named(request),
            model: "stand-in".to_owned(),
            text: None,
            calls: vec![ProposedCall {
                id: id.to_owned(),
                name: TOOL.to_owned(),
                arguments: ARGUMENTS.to_owned(),
            }],
            finish: FINISH_CALLS.to_owned(),
            error: None,
            created_at: now(),
        }
    }

    pub fn call(&self, proposal: &str, id: &str) -> Call {
        Call {
            proposal: self.named(proposal),
            id: id.to_owned(),
            tool: self.named("tool"),
            name: TOOL.to_owned(),
            arguments: ARGUMENTS.to_owned(),
            created_at: now(),
        }
    }

    pub fn carried(&self) -> CarriedResult {
        CarriedResult {
            result: self.named("result"),
            call: self.named("call"),
            id: "call-1".to_owned(),
            answer: ANSWER.to_owned(),
            is_error: false,
        }
    }
}

/// Two rounds of work: the model proposes a call, reads its answer, and
/// proposes one more.
pub async fn work() -> Work {
    let mut w = Work {
        user: Peer::boot().await,
        concierge: Peer::boot().await,
        model: Peer::boot().await,
        service: Peer::boot().await,
        refs: HashMap::new(),
    };
    let tool = Tool {
        name: TOOL.to_owned(),
        definition: definition(TOOL),
        created_at: now(),
    };
    let named = w.service.write_at(&tool, TOOL).await;
    w.refs.insert("tool", named);
    let ask = Ask {
        text: WORDS.to_owned(),
        created_at: now(),
    };
    let named = w.user.write(&ask).await;
    w.refs.insert("ask", named);
    let named = w.concierge.write(&w.request()).await;
    w.refs.insert("request", named);
    let named = w.model.write(&w.proposal("request", "call-1")).await;
    w.refs.insert("proposal", named);
    let named = w.concierge.write(&w.call("proposal", "call-1")).await;
    w.refs.insert("call", named);
    let result = ToolResult {
        call: w.named("call"),
        answer: ANSWER.to_owned(),
        is_error: false,
        created_at: now(),
    };
    let named = w.service.write(&result).await;
    w.refs.insert("result", named);
    let followup = InferenceRequest {
        after: Some(w.named("proposal")),
        results: vec![w.carried()],
        ..w.request()
    };
    let named = w.concierge.write(&followup).await;
    w.refs.insert("followup", named);
    let named = w.model.write(&w.proposal("followup", "call-2")).await;
    w.refs.insert("proposal2", named);
    let named = w.concierge.write(&w.call("proposal2", "call-2")).await;
    w.refs.insert("call2", named);
    w
}
