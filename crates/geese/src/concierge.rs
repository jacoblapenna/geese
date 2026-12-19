//! The concierge: a loop in the user's peer, with no model of its own.
//!
//! The concierge is not a peer. It runs inside the user's peer, reads
//! the asks from the repo that peer writes them in, and writes in repos
//! that peer keeps. It delegates for the user. It holds no credential for any
//! service and does no thinking. It reads the user's asks, and for each
//! one it keeps a piece of work moving by writing records:
//!
//! 1. An [`InferenceRequest`] to the model peer it thinks with, carrying
//!    the user's words and a copy of every tool the services offer.
//! 2. When the model's proposal comes back, a [`Call`] for each tool
//!    call proposed, handed to the gate ([`crate::gate`]). A call is
//!    only ever made for a tool the model was shown, and it names the
//!    proposal it came from.
//! 3. When every call has ended, in a result or in a refusal, the next
//!    request, carrying those. And so on until the model stops.
//!
//! Whether a call is sent is not the loop's to say. The gate decides
//! that from the user's rules, each time, and it alone writes in a repo
//! a service reads. A call the rules hold for the user waits in the
//! user's main repo, and one they do not let through ends there in a
//! refusal the model is shown. The loop only ever asks.
//!
//! What it promises:
//!
//! - **Everything it knows is in records.** It keeps no state of its
//!   own. Where a piece of work stands is read, each time, from what the
//!   repos hold: its own requests and calls, the model's proposals, the
//!   services' answers. Started again, it carries on from there and
//!   writes nothing twice.
//! - **It says how each ask stands.** A [`Work`] record for every ask,
//!   in a repo the user reads: working, done with the proposal that is
//!   the answer, or stopped and why.
//! - **An ask taken back stops.** When the user deletes an ask, its work
//!   is stopped and the calls nobody has answered are deleted, the ones
//!   waiting for the user included. An approval then approves nothing.
//! - **Stopped work leaves nothing waiting.** However work is stopped,
//!   its calls that nobody has answered are deleted too.
//! - **It does not start old work.** An ask older than a set age that
//!   was never started is not started. A concierge that lost its repos
//!   does not run last month's asks again.
//! - **Work ends.** A piece of work has a limit of rounds, and is
//!   stopped when it reaches it.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use fastatp::dagcbor::Value;
use fastatp::lexicon::Lexicon;
use fastatp::mirror::RepoMirror;
use fastatp::repo::RepoError;
use fastatp::server::{PeerServerError, RepoHandle};
use fastatp::tid::{decode_tid, generate_tid};
use thiserror::Error;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::archive::{Archive, WriteError, write_filed};
use crate::clock;
use crate::gate::{Gate, GateError, Passed};
use crate::records::{
    Ask, Call, CarriedRefusal, CarriedResult, FINISH_CALLS, FINISH_ERROR, FINISH_LENGTH,
    InferenceRequest, InferenceResult, Invalid, OfferedTool, Record, Ref, Tool, ToolResult,
};
use crate::rules::Refusal;
use crate::service::{STATUS_KEY, Status};
use crate::shelf::Shelf;
use crate::watch::Watch;

/// The work is going on.
pub const STATE_WORKING: &str = "working";
/// The model stopped, and its last proposal is the answer.
pub const STATE_DONE: &str = "done";
/// The work was stopped before the model was done.
pub const STATE_STOPPED: &str = "stopped";

/// The longest name a model is shown a tool under: what the chat
/// protocols take.
const SHOWN_MAX: usize = 64;

/// The concierge, in the repo it keeps for the user: how the work for
/// one ask stands.
///
/// It is kept under the key of the ask ([`Ref::key`]), so an ask has one.
#[derive(Lexicon, Debug, Clone, PartialEq, Eq)]
#[lexicon(nsid = "here.geese.work", key = "any")]
pub struct Work {
    /// The user's ask this work is for.
    pub ask: Ref,
    /// `working`, `done` or `stopped`.
    #[lexicon(known_values("working", "done", "stopped"))]
    pub state: String,
    /// Where it stands, or why it stopped, for a person.
    #[lexicon(max_graphemes = 1000)]
    pub detail: String,
    /// The model's last proposal: the answer. There when, and only when,
    /// the work is done.
    pub answer: Option<Ref>,
    /// When the concierge wrote this.
    #[lexicon(rename = "createdAt", format = "datetime")]
    pub created_at: String,
}

impl Record for Work {
    fn check(&self) -> Result<(), String> {
        if self.ask.collection() != Ask::NSID {
            return Err(format!("`ask` must name a {}", Ask::NSID));
        }
        if ![STATE_WORKING, STATE_DONE, STATE_STOPPED].contains(&self.state.as_str()) {
            return Err(format!("`state` is {:?}, not a known state", self.state));
        }
        if let Some(answer) = &self.answer
            && answer.collection() != InferenceResult::NSID
        {
            return Err(format!("`answer` must name a {}", InferenceResult::NSID));
        }
        if self.answer.is_some() != (self.state == STATE_DONE) {
            return Err("`answer` is there when, and only when, the work is done".to_owned());
        }
        Ok(())
    }
}

/// Why a concierge stopped.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ConciergeError {
    /// One of the concierge's own repos would not take a record.
    #[error(transparent)]
    Desk(#[from] PeerServerError),
    /// One of the concierge's own repos could not be read.
    #[error(transparent)]
    Repo(#[from] RepoError),
    /// A record the concierge made is not one its lexicon takes.
    #[error(transparent)]
    Record(#[from] Invalid),
    /// A record just written could not be filed in the trail.
    #[error(
        "{record} could not be filed in the trail ({why}), and {}",
        if *undone { "it was taken back" } else { "it could not be taken back: it still stands" }
    )]
    Unfiled {
        /// The record.
        record: String,
        /// What went wrong.
        why: String,
        /// Whether the repo was put back as it was.
        undone: bool,
    },
    /// A watch stopped, which it does only by a fault in this program.
    #[error("the watch of {0} stopped")]
    Watch(String),
}

impl From<WriteError> for ConciergeError {
    fn from(error: WriteError) -> Self {
        match error {
            WriteError::Desk(error) => error.into(),
            WriteError::Repo(error) => error.into(),
            WriteError::Unfiled {
                record,
                why,
                undone,
            } => ConciergeError::Unfiled {
                record,
                why,
                undone,
            },
        }
    }
}

impl From<GateError> for ConciergeError {
    fn from(error: GateError) -> Self {
        match error {
            GateError::Write(error) => error.into(),
            GateError::Desk(error) => error.into(),
            GateError::Repo(error) => error.into(),
            GateError::Record(error) => error.into(),
            // the loop asks the gate only for services it gave it
            GateError::NoService(name) => ConciergeError::Watch(name),
        }
    }
}

/// A service, as the concierge knows it.
struct Seat {
    /// The operator's name for it.
    name: String,
    /// The service peer's own repo: its tools and its answers.
    service: Watch,
}

/// How one piece of work stands after a look at it.
enum Stands {
    Working(String),
    Done(Ref, String),
    Stopped(String),
}

/// A call the concierge has made: where it is, and which seat it is in.
#[derive(Clone)]
struct Made {
    seat: usize,
    named: Ref,
    id: String,
    /// Whether it is kept in the main repo and not in the service's:
    /// it waits for the user, or it was not let through.
    kept: bool,
}

/// What the concierge has written, read once for a pass over the asks.
#[derive(Default)]
struct Written {
    /// Its requests, by the key of the ask they are for.
    requests: HashMap<String, Vec<(Ref, InferenceRequest)>>,
    /// Its calls, by the key of the proposal they came from.
    calls: HashMap<String, Vec<Made>>,
    /// How each ask's work stood, by the key of the ask.
    works: HashMap<String, Work>,
}

/// A concierge at work. See the [module](self).
pub struct Concierge {
    asks: Shelf,
    archive: Option<Archive>,
    /// The only way to write in a repo a service reads. The loop holds
    /// none of those repos itself.
    gate: Gate,
    report: RepoHandle,
    requests: RepoHandle,
    proposals: Watch,
    seats: Vec<Seat>,
    rounds: usize,
    start_within: Duration,
}

impl std::fmt::Debug for Concierge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let services: Vec<&str> = self.seats.iter().map(|seat| seat.name.as_str()).collect();
        f.debug_struct("Concierge")
            .field("asks", &self.asks.did())
            .field("model", &self.proposals.did())
            .field("services", &services)
            .finish_non_exhaustive()
    }
}

impl Concierge {
    /// A concierge for one user, thinking with one model.
    ///
    /// - `main` is the user's main repo: the asks are there, and the
    ///   rules and approvals the gate reads. `changed` is told whenever
    ///   it is written.
    /// - `report` is the repo the concierge keeps for the user, where
    ///   it says how each ask's work stands.
    /// - `requests` is the repo the concierge keeps for its model peer,
    ///   and `proposals` watches that model peer's own repo.
    pub fn new(
        main: RepoHandle,
        changed: Arc<Notify>,
        report: RepoHandle,
        requests: RepoHandle,
        proposals: Watch,
    ) -> Self {
        Concierge {
            gate: Gate::new(main.clone()),
            asks: Shelf::Own(main, changed),
            archive: None,
            report,
            requests,
            proposals,
            seats: Vec::new(),
            rounds: 16,
            start_within: Duration::from_secs(600),
        }
    }

    /// Add a service to ask for work: `name` is the operator's name for
    /// it, `calls` the repo this peer keeps for it, and `service`
    /// watches the service peer's own repo. The repo of calls goes
    /// behind the gate, and is written nowhere else.
    #[must_use]
    pub fn with_service(mut self, name: &str, calls: RepoHandle, service: Watch) -> Self {
        self.gate = self.gate.with_service(name, service.did(), calls);
        self.seats.push(Seat {
            name: name.to_owned(),
            service,
        });
        self
    }

    /// Have the gate decide under `lock`, the one the user's peer holds
    /// while it signs or deletes rules or an approval
    /// ([`crate::user::User::deciding`]): a change of the user's mind
    /// and a write that depends on it never overlap.
    #[must_use]
    pub fn deciding_with(mut self, lock: Arc<tokio::sync::Mutex<()>>) -> Self {
        self.gate = self.gate.deciding_with(lock);
        self
    }

    /// File a proof of every record the loop writes in `archive`, as
    /// it is written: the requests, the calls and how each ask stands
    /// are part of the trail a call is walked back along, and nobody
    /// else follows this peer's own repos to keep them.
    #[must_use]
    pub fn filing(mut self, archive: Archive) -> Self {
        self.gate = self.gate.filing(archive.clone());
        self.archive = Some(archive);
        self
    }

    /// The most times the model is asked for one piece of work. Sixteen
    /// unless said.
    #[must_use]
    pub fn with_rounds(mut self, rounds: usize) -> Self {
        self.rounds = rounds;
        self
    }

    /// How old an ask may be and still be started. Ten minutes unless
    /// said. Work already started is carried on however old it is.
    #[must_use]
    pub fn starting_within(mut self, age: Duration) -> Self {
        self.start_within = age;
        self
    }

    /// Keep every ask's work moving until the concierge cannot go on,
    /// and say why it stopped.
    pub async fn run(mut self) -> ConciergeError {
        match self.work().await {
            Ok(never) => match never {},
            Err(stopped) => stopped,
        }
    }

    async fn work(&mut self) -> Result<Infallible, ConciergeError> {
        let watches = std::iter::once(&self.proposals);
        let watches = watches.chain(self.seats.iter().map(|seat| &seat.service));
        let wake = Wake::on(&self.asks, watches);
        loop {
            self.pass().await?;
            wake.wait().await?;
        }
    }

    /// Look at every ask once, and move its work on as far as it goes.
    async fn pass(&mut self) -> Result<(), ConciergeError> {
        let mut written = self.written().await?;
        // every ask record the user's repo holds, read or not: an ask
        // is taken back when its record is gone, and not when it cannot
        // be read
        let mut there = HashSet::new();
        let held = self.asks.is_held().await;
        let asked = self.asks.read(|asks| {
            let listed = asks.listed(Ask::NSID).into_iter();
            let asked = listed.filter_map(|(rkey, cid)| {
                let named = Ref {
                    uri: format!("at://{}/{}/{rkey}", asks.did(), Ask::NSID),
                    cid: cid.to_string(),
                };
                there.insert(named.key());
                // a record that is no ask is nothing to work on
                let ask = asks.value(Ask::NSID, &rkey)?;
                Some((named, Ask::read(&ask).ok()?))
            });
            asked.collect::<Vec<_>>()
        });
        let asked = asked.await;
        for (named, ask) in &asked {
            let key = named.key();
            let before = written.works.get(&key).cloned();
            if before
                .as_ref()
                .is_some_and(|work| work.state != STATE_WORKING)
            {
                continue;
            }
            let stands = self.step(named, ask, &mut written).await?;
            // stopped work leaves no call waiting: one that ran later
            // would be answered to nobody
            if matches!(stands, Stands::Stopped(_)) {
                self.take_back(named, &written).await?;
            }
            self.say(named, before.as_ref(), stands).await?;
        }
        // an ask that is gone from the user's repo was taken back. Not
        // before that repo has been read: an empty copy is not an empty
        // repo
        if held {
            let gone = written
                .works
                .iter()
                .filter(|(key, work)| work.state == STATE_WORKING && !there.contains(key.as_str()));
            let gone: Vec<Work> = gone.map(|(_, work)| work.clone()).collect();
            for work in gone {
                self.take_back(&work.ask, &written).await?;
                let stopped = Stands::Stopped("the user took the ask back".to_owned());
                self.say(&work.ask, Some(&work), stopped).await?;
            }
        }
        Ok(())
    }

    /// Write a record and file the proof of it, or leave the repo as it
    /// was. A record that is not in the trail does not stand: nothing
    /// later would file it.
    async fn write(
        &self,
        desk: &RepoHandle,
        nsid: &str,
        rkey: &str,
        record: Value,
    ) -> Result<(), ConciergeError> {
        Ok(write_filed(self.archive.as_ref(), desk, nsid, rkey, record).await?)
    }

    /// Everything the concierge has written, read from its own repos.
    async fn written(&mut self) -> Result<Written, ConciergeError> {
        let mut written = Written::default();
        {
            let repo = self.requests.repo().await;
            for (rkey, cid) in repo.list_records(InferenceRequest::NSID) {
                let Some(record) = repo.get_record(InferenceRequest::NSID, &rkey)? else {
                    continue;
                };
                let Ok(request) = InferenceRequest::read(&record) else {
                    continue;
                };
                let named = named(self.requests.did(), InferenceRequest::NSID, &rkey, &cid);
                let of = written.requests.entry(request.said.key()).or_default();
                of.push((named, request));
            }
        }
        // the calls that are in a service's repo, by seat and key
        let mut sent = HashSet::new();
        for (seat, at) in self.seats.iter().zip(0..) {
            for (named, call) in self.gate.written(&seat.name).await? {
                sent.insert((at, named.rkey().to_owned()));
                let made = Made {
                    seat: at,
                    named,
                    id: call.id,
                    kept: false,
                };
                let of = written.calls.entry(call.proposal.key()).or_default();
                of.push(made);
            }
        }
        // and the ones kept in the main repo: waiting for the user, or
        // not let through. One that waited and was let through is in
        // the service's repo under the same key, and counted there
        for (named, call) in self.gate.kept().await {
            let mut seats = self.seats.iter();
            let seat = seats.position(|seat| seat.service.did() == call.tool.did());
            let Some(seat) = seat else {
                continue;
            };
            if sent.contains(&(seat, named.rkey().to_owned())) {
                continue;
            }
            let made = Made {
                seat,
                named,
                id: call.id,
                kept: true,
            };
            let of = written.calls.entry(call.proposal.key()).or_default();
            of.push(made);
        }
        let repo = self.report.repo().await;
        for (rkey, _) in repo.list_records(Work::NSID) {
            let record = repo.get_record(Work::NSID, &rkey)?;
            if let Some(work) = record.and_then(|record| Work::read(&record).ok()) {
                written.works.insert(rkey, work);
            }
        }
        Ok(written)
    }

    /// Say how an ask's work stands, when that is news.
    async fn say(
        &mut self,
        ask: &Ref,
        before: Option<&Work>,
        stands: Stands,
    ) -> Result<(), ConciergeError> {
        let (state, detail, answer) = match stands {
            Stands::Working(detail) => (STATE_WORKING, detail, None),
            Stands::Done(answer, detail) => (STATE_DONE, detail, Some(answer)),
            Stands::Stopped(why) => (STATE_STOPPED, why, None),
        };
        // a character is at least one grapheme, so this fits
        let detail: String = detail.chars().take(1000).collect();
        let same = before.is_some_and(|before| {
            before.state == state && before.detail == detail && before.answer == answer
        });
        if same {
            return Ok(());
        }
        let work = Work {
            ask: ask.clone(),
            state: state.to_owned(),
            detail,
            answer,
            created_at: clock::now(),
        };
        self.write(&self.report, Work::NSID, &ask.key(), work.record()?)
            .await
    }

    /// Move one ask's work on as far as it goes now.
    async fn step(
        &mut self,
        ask: &Ref,
        said: &Ask,
        written: &mut Written,
    ) -> Result<Stands, ConciergeError> {
        let rounds = written
            .requests
            .get(&ask.key())
            .cloned()
            .unwrap_or_default();
        let first = rounds.iter().find(|(_, request)| request.after.is_none());
        let Some((mut at, mut request)) = first.cloned() else {
            return self.begin(ask, said).await;
        };
        let mut asked = 1;
        loop {
            let Some((proposal, proposed)) = self.proposed(&at).await else {
                return Ok(Stands::Working("the model is thinking".to_owned()));
            };
            let Ok(proposed) = proposed else {
                let why = "the model peer's answer is not a proposal for this request";
                return Ok(Stands::Stopped(why.to_owned()));
            };
            match proposed.finish.as_str() {
                FINISH_CALLS => {}
                FINISH_ERROR => {
                    let why = proposed.error.unwrap_or_default();
                    return Ok(Stands::Stopped(format!(
                        "the model gave no proposal: {why}"
                    )));
                }
                FINISH_LENGTH => {
                    let short = "the model ran out of room before it was done";
                    return Ok(Stands::Done(proposal, short.to_owned()));
                }
                _ => return Ok(Stands::Done(proposal, "the model answered".to_owned())),
            }
            let next = rounds
                .iter()
                .find(|(_, next)| next.after.as_ref() == Some(&proposal));
            if let Some((next_at, next)) = next {
                (at, request) = (next_at.clone(), next.clone());
                asked += 1;
                continue;
            }
            return self
                .call(ask, &request, &proposal, &proposed, asked, written)
                .await;
        }
    }

    /// The model peer's proposal for the request at `at`, if it has
    /// written one: where it is, and what it says if it is a proposal
    /// for exactly this request.
    async fn proposed(&mut self, at: &Ref) -> Option<(Ref, Result<InferenceResult, ()>)> {
        let proposals = self.proposals.read().await;
        let key = at.key();
        let path = format!("{}/{key}", InferenceResult::NSID);
        let cid = proposals.entries().get(&path)?;
        let named = Ref {
            uri: format!("at://{}/{path}", proposals.did()),
            cid: cid.to_string(),
        };
        let record = proposals.get_record(InferenceResult::NSID, &key).ok()??;
        let proposed = InferenceResult::read(&record).ok();
        // a proposal is acted on only for the exact request it names
        let proposed = proposed.filter(|proposed| &proposed.request == at);
        Some((named, proposed.ok_or(())))
    }

    /// Every tool the services offer now, each under the name a model is
    /// shown it by. An error names a service whose whole list of tools
    /// has not been read yet.
    async fn offer(&mut self) -> Result<Vec<OfferedTool>, String> {
        let mut found = Vec::new();
        for seat in &self.seats {
            let service = seat.service.read().await;
            let prefix = format!("{}/", Tool::NSID);
            // a service says how many tools it offers once it has
            // written them all. Until its repo holds that many, what is
            // there is part of a list
            let status = service.get_record(Status::NSID, STATUS_KEY).ok().flatten();
            let status = status.and_then(|status| Status::read(&status).ok());
            let held = service
                .entries()
                .keys()
                .filter(|path| path.starts_with(&prefix));
            let whole = status.is_some_and(|status| {
                usize::try_from(status.tools).is_ok_and(|tools| tools == held.count())
            });
            if !whole {
                return Err(seat.name.clone());
            }
            for (path, cid) in service.entries() {
                let Some(rkey) = path.strip_prefix(&prefix) else {
                    continue;
                };
                let record = service.get_record(Tool::NSID, rkey).ok().flatten();
                let Some(tool) = record.and_then(|record| Tool::read(&record).ok()) else {
                    continue;
                };
                let named = Ref {
                    uri: format!("at://{}/{path}", service.did()),
                    cid: cid.to_string(),
                };
                found.push((seat.name.clone(), named, tool));
            }
        }
        let names: Vec<(&str, &str)> = found
            .iter()
            .map(|(seat, _, tool)| (seat.as_str(), tool.name.as_str()))
            .collect();
        let shown = shown_names(&names);
        let offered = found
            .iter()
            .zip(shown)
            .map(|((_, named, tool), name)| OfferedTool {
                tool: named.clone(),
                name,
                definition: tool.definition.clone(),
            });
        Ok(offered.collect())
    }

    /// Start the work for an ask: the first request to the model.
    async fn begin(&mut self, ask: &Ref, said: &Ask) -> Result<Stands, ConciergeError> {
        // an ask's key is the time the user committed it, by their clock
        let Ok((asked_at, _)) = decode_tid(ask.rkey()) else {
            let why = "the ask's key is not a time, so its age cannot be told";
            return Ok(Stands::Stopped(why.to_owned()));
        };
        let age = clock::micros_now().saturating_sub(i64::try_from(asked_at).unwrap_or(i64::MAX));
        let limit = i64::try_from(self.start_within.as_micros()).unwrap_or(i64::MAX);
        if age > limit {
            return Ok(Stands::Stopped(format!(
                "the ask was never started and is older than {:?}, so it is not started now",
                self.start_within
            )));
        }
        self.ask_model(ask, &said.text, None, Vec::new(), Vec::new())
            .await
    }

    /// Write a request to the model.
    async fn ask_model(
        &mut self,
        ask: &Ref,
        words: &str,
        after: Option<Ref>,
        results: Vec<CarriedResult>,
        refusals: Vec<CarriedRefusal>,
    ) -> Result<Stands, ConciergeError> {
        let tools = match self.offer().await {
            Ok(tools) => tools,
            Err(unread) => {
                return Ok(Stands::Working(format!(
                    "waiting to read what the service {unread:?} offers"
                )));
            }
        };
        let again = after.is_some();
        let request = InferenceRequest {
            said: ask.clone(),
            words: words.to_owned(),
            tools,
            after,
            results,
            refusals,
            created_at: clock::now(),
        };
        let record = match request.record() {
            Ok(record) => record,
            Err(invalid) => {
                return Ok(Stands::Stopped(format!(
                    "the request to the model cannot be written: {invalid}"
                )));
            }
        };
        let rkey = generate_tid();
        self.write(&self.requests, InferenceRequest::NSID, &rkey, record)
            .await?;
        Ok(Stands::Working(match again {
            true => "the model was shown what came back, and is thinking".to_owned(),
            false => "the model is thinking".to_owned(),
        }))
    }

    /// Make the calls a proposal asks for, and when each has ended, ask
    /// the model again with what came back.
    async fn call(
        &mut self,
        ask: &Ref,
        request: &InferenceRequest,
        proposal: &Ref,
        proposed: &InferenceResult,
        asked: usize,
        written: &mut Written,
    ) -> Result<Stands, ConciergeError> {
        // the model cannot be asked again past the limit, so calls made
        // now would be answered to nobody: none is made
        if asked >= self.rounds {
            return Ok(Stands::Stopped(format!(
                "the model was asked {asked} times and was still proposing calls"
            )));
        }
        // every call is checked before any is made: a proposal that
        // asks for one thing it may not have gets nothing
        let mut wanted = Vec::new();
        for call in &proposed.calls {
            // a call is made only for a tool the model was shown, in the
            // repo of the service whose tool it is
            let Some(offered) = request.offered(&call.name) else {
                return Ok(Stands::Stopped(format!(
                    "the model proposed {:?}, a tool it was not offered",
                    call.name
                )));
            };
            let seat = self
                .seats
                .iter()
                .position(|seat| seat.service.did() == offered.tool.did());
            let Some(seat) = seat else {
                return Ok(Stands::Stopped(format!(
                    "the tool offered as {:?} is of a service this concierge no longer asks",
                    call.name
                )));
            };
            let own_name = serde_json::from_str::<serde_json::Value>(&offered.definition);
            let own_name = own_name
                .ok()
                .and_then(|listed| Some(listed.get("name")?.as_str()?.to_owned()));
            let record = Call {
                proposal: proposal.clone(),
                id: call.id.clone(),
                tool: offered.tool.clone(),
                // the service's own name for it, which the model may
                // have been shown under another
                name: own_name.unwrap_or_default(),
                arguments: call.arguments.clone(),
                created_at: clock::now(),
            };
            match record.record() {
                Ok(_) => wanted.push((seat, &call.id, record)),
                Err(invalid) => {
                    return Ok(Stands::Stopped(format!(
                        "a call the model proposed cannot be written: {invalid}"
                    )));
                }
            }
        }
        let mut results = Vec::new();
        let mut refusals = Vec::new();
        let (mut waiting, mut on_user) = (0, 0);
        for (seat, id, record) in wanted {
            let made = written.calls.get(&proposal.key());
            let made = made.and_then(|made| made.iter().find(|made| &made.id == id));
            let name = self.seats[seat].name.clone();
            // a call not made yet goes to the gate, and one the gate
            // kept is looked at again: the user may have answered
            let passed = match made {
                Some(made) if !made.kept => Passed::Written(made.named.clone()),
                Some(made) => self.gate.settle(&name, &made.named).await?,
                None => {
                    let rkey = generate_tid();
                    self.gate.commit_to_service(&name, &rkey, &record).await?
                }
            };
            let (named, kept) = match &passed {
                Passed::Written(named) => (named.clone(), false),
                Passed::Held(named) => (named.clone(), true),
                Passed::Refused { said, .. } => (said.call.clone(), true),
                // taken back under this pass: the next one makes it anew
                // if the work is still going
                Passed::Gone => {
                    waiting += 1;
                    continue;
                }
            };
            if made.is_none_or(|made| made.kept != kept || made.named != named) {
                let now = Made {
                    seat,
                    named: named.clone(),
                    id: id.clone(),
                    kept,
                };
                let of = written.calls.entry(proposal.key()).or_default();
                of.retain(|made| &made.id != id);
                of.push(now);
            }
            match passed {
                Passed::Gone => {}
                Passed::Held(_) => on_user += 1,
                Passed::Refused { refusal, said } => refusals.push(CarriedRefusal {
                    refusal,
                    call: said.call,
                    id: id.clone(),
                    reason: said.reason,
                    detail: said.detail,
                }),
                Passed::Written(named) => {
                    let made = Made {
                        seat,
                        named,
                        id: id.clone(),
                        kept: false,
                    };
                    let service = self.seats[seat].service.read().await;
                    match ended(&service, &made) {
                        Some(Ended::Result(result)) => results.push(result),
                        Some(Ended::Refusal(refusal)) => refusals.push(refusal),
                        None => waiting += 1,
                    }
                }
            }
        }
        let all = proposed.calls.len();
        if on_user > 0 {
            return Ok(Stands::Working(format!(
                "waiting on you to answer {on_user} of {all} calls"
            )));
        }
        if waiting > 0 {
            return Ok(Stands::Working(format!(
                "waiting on {waiting} of {all} calls to be answered"
            )));
        }
        self.ask_model(
            ask,
            &request.words,
            Some(proposal.clone()),
            results,
            refusals,
        )
        .await
    }

    /// Delete the calls made for an ask that nobody has answered, so
    /// that nothing of it can still run.
    async fn take_back(&mut self, ask: &Ref, written: &Written) -> Result<(), ConciergeError> {
        let requests = written.requests.get(&ask.key());
        for (at, _) in requests.into_iter().flatten() {
            let Some((proposal, _)) = self.proposed(at).await else {
                continue;
            };
            for made in written.calls.get(&proposal.key()).into_iter().flatten() {
                let seat = &self.seats[made.seat];
                // a call kept in the main repo is taken back by the
                // gate while it waits, in one step: it is never
                // settled, so a yes waiting to be acted on sends
                // nothing for work that has stopped. One that ended
                // there in a refusal stays, as part of the trail. A
                // call in the service's repo is taken back unless the
                // service answered it
                let answered = match made.kept {
                    true => false,
                    false => ended(&*seat.service.read().await, made).is_some(),
                };
                if !answered {
                    self.gate.take_back(&seat.name, &made.named).await?;
                }
            }
        }
        Ok(())
    }
}

fn named(did: &str, collection: &str, rkey: &str, cid: &fastatp::cid::Cid) -> Ref {
    Ref {
        uri: format!("at://{did}/{collection}/{rkey}"),
        cid: cid.to_string(),
    }
}

/// How a call ended, as the model is to be shown it.
enum Ended {
    Result(CarriedResult),
    Refusal(CarriedRefusal),
}

/// What the service wrote for a call, if it has: its result or its
/// refusal, held to being the answer to exactly this call.
fn ended(service: &RepoMirror, made: &Made) -> Option<Ended> {
    let key = made.named.key();
    let held = |collection: &str| -> Option<(Ref, Value)> {
        let path = format!("{collection}/{key}");
        let cid = service.entries().get(&path)?;
        let record = service.get_record(collection, &key).ok()??;
        Some((named(service.did(), collection, &key, cid), record))
    };
    if let Some((at, record)) = held(ToolResult::NSID) {
        let result = ToolResult::read(&record).ok()?;
        return (result.call == made.named).then(|| {
            Ended::Result(CarriedResult {
                result: at,
                call: made.named.clone(),
                id: made.id.clone(),
                answer: result.answer,
                is_error: result.is_error,
            })
        });
    }
    let (at, record) = held(Refusal::NSID)?;
    let refusal = Refusal::read(&record).ok()?;
    (refusal.call == made.named).then(|| {
        Ended::Refusal(CarriedRefusal {
            refusal: at,
            call: made.named.clone(),
            id: made.id.clone(),
            reason: refusal.reason,
            detail: refusal.detail,
        })
    })
}

/// The name a model is shown each tool under, given each tool's service
/// and its own name there.
///
/// A model names a tool by name alone, and the protocols models speak
/// take only letters, digits, `_` and `-`, up to 64 of them. So a
/// character outside those becomes `_`, a name two services share gets
/// its service's name in front, and whatever still clashes is numbered.
#[must_use]
pub fn shown_names(tools: &[(&str, &str)]) -> Vec<String> {
    let plain = |name: &str| -> String {
        let kept = name.chars().map(|c| match c {
            c if c.is_ascii_alphanumeric() || c == '_' || c == '-' => c,
            _ => '_',
        });
        let kept: String = kept.take(SHOWN_MAX).collect();
        match kept.is_empty() {
            true => "tool".to_owned(),
            false => kept,
        }
    };
    let own: Vec<String> = tools.iter().map(|(_, name)| plain(name)).collect();
    let mut taken = HashSet::new();
    let mut shown = Vec::new();
    for ((service, _), name) in tools.iter().zip(&own) {
        let shared = own.iter().filter(|other| *other == name).count() > 1;
        let mut wanted = match shared {
            true => plain(&format!("{service}_{name}")),
            false => name.clone(),
        };
        let mut number = 2;
        while !taken.insert(wanted.clone()) {
            let suffix = format!("_{number}");
            let stem: String = wanted.chars().take(SHOWN_MAX - suffix.len()).collect();
            // the number replaces the last one tried
            let stem = stem
                .strip_suffix(&format!("_{}", number - 1))
                .unwrap_or(&stem);
            wanted = format!("{stem}{suffix}");
            number += 1;
        }
        shown.push(wanted);
    }
    shown
}

/// Something to wait on that wakes when the asks or any of several
/// watches changes.
struct Wake {
    changed: Arc<Notify>,
    stopped: Arc<std::sync::Mutex<Option<String>>>,
    tasks: Vec<JoinHandle<()>>,
}

impl Wake {
    fn on<'a>(asks: &'a Shelf, watches: impl Iterator<Item = &'a Watch>) -> Wake {
        let changed = Arc::new(Notify::new());
        let stopped = Arc::new(std::sync::Mutex::new(None));
        let (asked, told) = match asks {
            Shelf::Followed(watch) => (Some(&**watch), None),
            Shelf::Own(_, told) => (None, Some(told.clone())),
        };
        // a repo of this peer's own says it changed by being told
        let told = told.map(|told| {
            let changed = changed.clone();
            tokio::spawn(async move {
                loop {
                    told.notified().await;
                    changed.notify_one();
                }
            })
        });
        let tasks = asked.into_iter().chain(watches).map(|watch| {
            let mut changes = watch.changes();
            let did = watch.did().to_owned();
            let (changed, stopped) = (changed.clone(), stopped.clone());
            tokio::spawn(async move {
                while changes.changed().await.is_ok() {
                    // a permit is kept when nobody waits, so a change
                    // while a pass is under way wakes the wait after it
                    changed.notify_one();
                }
                *stopped.lock().unwrap_or_else(|p| p.into_inner()) = Some(did);
                changed.notify_one();
            })
        });
        Wake {
            tasks: tasks.chain(told).collect(),
            changed,
            stopped,
        }
    }

    async fn wait(&self) -> Result<(), ConciergeError> {
        self.changed.notified().await;
        let stopped = self.stopped.lock().unwrap_or_else(|p| p.into_inner());
        match stopped.clone() {
            Some(did) => Err(ConciergeError::Watch(did)),
            None => Ok(()),
        }
    }
}

impl Drop for Wake {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}
