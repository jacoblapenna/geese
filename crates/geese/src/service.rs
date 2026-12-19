//! A service peer: the one place a service's secret lives.
//!
//! It sits between one MCP server and everyone else. On the server's
//! side it is an MCP client ([`crate::mcp`]). On every other side there
//! are no calls at all, only two repos, each written by its owner:
//!
//! | Repo | Written by | Holds | Here it is |
//! | --- | --- | --- | --- |
//! | calls | the user's peer | [`Call`]s | a [`Watch`] |
//! | service | this peer | [`Tool`]s, [`ToolResult`]s, [`Refusal`]s, its [`Status`] | a desk of this peer's |
//!
//! A service peer decides nothing about what the user allows. Whether a
//! call is written at all is settled in the user's peer, by
//! [`crate::gate`], before anything reaches the repo read here. This
//! peer runs what lands in that one repo. A service that ran a peer of
//! its own would be in the same place, and what it chose to check
//! before acting would be its own business.
//!
//! What a [`Service`] does, for as long as it runs:
//!
//! - **It says what the server offers.** Each tool the server lists is a
//!   [`Tool`] record carrying the server's own definition, whole. A
//!   record is rewritten only when the definition changes, so a call
//!   made for a tool is refused once the tool is no longer the one the
//!   model was shown.
//! - **It answers every call it reads, once.** A call for a tool it
//!   holds, exactly as the call names it, is given to the server and
//!   ends in a [`ToolResult`]. Any other ends in a [`Refusal`].
//! - **It never runs a call twice.** A result or a refusal is kept under
//!   a key made from the call, so a call has one answer. Before a call
//!   goes to the server a note of it is left on disk; a service peer
//!   that finds such a note when it starts writes a refusal that says
//!   the call was interrupted, and does not run it again.
//! - **It acts on what is there now.** A call that was deleted before
//!   its turn is not run.
//!
//! One call is with the server at a time, in the order they were
//! written.
//!
//! When the server stops, under a call or with nothing asked of it, or
//! the conversation with it can no longer be trusted, [`Service::run`]
//! ends with the reason. Whoever runs the peer
//! starts it again; nothing is lost, because everything it knows is in
//! the two repos and the notes on its disk.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::time::Duration;

use fastatp::lexicon::{Lexicon, LexiconObject};
use fastatp::repo::RepoError;
use fastatp::server::{PeerServerError, RepoHandle};
use thiserror::Error;
use tokio::io::AsyncWriteExt as _;

use crate::clock;
use crate::identity;
use crate::mcp::{McpError, Server};
use crate::records::{Call, Invalid, Record, Ref, Tool, ToolResult};
use crate::rules::{Reason, Refusal};
use crate::watch::Watch;

/// The record key of a service peer's status: there is one.
pub const STATUS_KEY: &str = "self";

/// The folder, in a service peer's state folder, of the notes it leaves
/// while a call is with the server.
const RUNNING: &str = "running";

/// The most tools a status names as not offered.
const UNOFFERED_MAX: usize = 64;

/// A tool the server lists and this service peer does not offer.
#[derive(LexiconObject, Debug, Clone, PartialEq, Eq)]
pub struct Unoffered {
    /// The tool's name, as far as it fits.
    #[lexicon(max_length = 1024)]
    pub name: String,
    /// Why it is not offered.
    #[lexicon(max_length = 4096)]
    pub why: String,
}

/// A service peer, in its own repo: how it stands.
///
/// It is what a dashboard reads to say why a service is doing nothing.
#[derive(Lexicon, Debug, Clone, PartialEq, Eq)]
#[lexicon(nsid = "here.geese.status", key = "literal:self")]
pub struct Status {
    /// How many tools it offers.
    #[lexicon(minimum = 0)]
    pub tools: i64,
    /// Tools the server lists that are not offered, and why. At most the
    /// first 64.
    pub unoffered: Vec<Unoffered>,
    /// The address of this service peer's own page, where a credential
    /// its server needs is typed. Left out when its server needs none.
    /// It is a loopback address: it means something only on the machine
    /// the service peer runs on.
    #[lexicon(max_length = 1024)]
    pub login: Option<String>,
    /// What this service peer waits on a person for, when it does: it
    /// offers no tools until then.
    #[lexicon(max_length = 1024)]
    pub needs: Option<String>,
    /// When the service peer wrote this.
    #[lexicon(rename = "createdAt", format = "datetime")]
    pub created_at: String,
}

impl Record for Status {
    fn check(&self) -> Result<(), String> {
        if self.unoffered.len() > UNOFFERED_MAX {
            return Err(format!("more than {UNOFFERED_MAX} tools are named"));
        }
        Ok(())
    }
}

/// Why a service peer stopped.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ServiceError {
    /// The server stopped, or the conversation with it cannot go on.
    #[error("the service's server: {0}")]
    Server(#[from] McpError),
    /// The service's own repo would not take a record.
    #[error(transparent)]
    Desk(#[from] PeerServerError),
    /// The service's own repo could not be read.
    #[error(transparent)]
    Repo(#[from] RepoError),
    /// A record this service peer made is not one its lexicon takes.
    #[error(transparent)]
    Record(#[from] Invalid),
    /// The note of a call being run could not be kept, read or removed.
    /// Without it a call could run twice, so nothing runs.
    #[error("the note of a running call at {path}: {source}")]
    Note {
        /// The note, or the folder of notes.
        path: PathBuf,
        /// What went wrong.
        source: std::io::Error,
    },
    /// A watch stopped, which it does only by a fault in this program.
    #[error("the watch of {0} stopped")]
    Watch(String),
}

/// A service peer at work. See the [module](self).
pub struct Service {
    desk: RepoHandle,
    server: Box<dyn Server>,
    calls: Watch,
    running: PathBuf,
    listen: Duration,
    login: Option<String>,
    offered: usize,
    unoffered: Vec<Unoffered>,
}

impl std::fmt::Debug for Service {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Service")
            .field("service", &self.desk.did())
            .field("calls", &self.calls.did())
            .finish_non_exhaustive()
    }
}

impl Service {
    /// A service peer for `server`.
    ///
    /// - `desk` is the repo it writes: its tools, its answers and its
    ///   status. Its DID is the service the user's rules name, and the
    ///   user's peer is admitted to read it.
    /// - `calls` watches the repo the user's peer keeps for this
    ///   service: the one repo this peer reads.
    /// - `state` is this peer's state folder, where the notes of running
    ///   calls are kept.
    pub fn new(
        desk: RepoHandle,
        server: impl Server + 'static,
        calls: Watch,
        state: &Path,
    ) -> Service {
        Service {
            desk,
            server: Box::new(server),
            calls,
            running: state.join(RUNNING),
            listen: Duration::from_secs(30),
            login: None,
            offered: 0,
            unoffered: Vec::new(),
        }
    }

    /// How often, with nothing else to do, the service peer hears what
    /// the server has said meanwhile, such as that its tools changed.
    /// Thirty seconds unless said. A change is always heard before the
    /// next call is decided, whatever this is. It is also how soon a
    /// server that stopped while idle is found out.
    #[must_use]
    pub fn listening_every(mut self, listen: Duration) -> Service {
        self.listen = listen;
        self
    }

    /// Say, in the status, where this service peer's own page is: the
    /// page a credential for its server is typed on.
    #[must_use]
    pub fn with_login(mut self, page: impl Into<String>) -> Service {
        self.login = Some(page.into());
        self
    }

    /// Do the work of a service peer until it cannot go on, and answer
    /// with why it stopped.
    pub async fn run(mut self) -> ServiceError {
        self.run_here().await
    }

    /// As [`run`](Self::run), leaving the service peer with its caller:
    /// for a caller that may stop the work itself, to start it again
    /// with another server. Work that is stopped while a call is with
    /// the server leaves that call's note behind, and the next start
    /// answers it as a call that may have run.
    pub async fn run_here(&mut self) -> ServiceError {
        match self.work().await {
            Ok(never) => match never {},
            Err(stopped) => stopped,
        }
    }

    /// End this service peer and its server, and hand back its watch
    /// of the calls as it stands.
    #[must_use]
    pub fn into_watch(self) -> Watch {
        self.calls
    }

    async fn work(&mut self) -> Result<Infallible, ServiceError> {
        self.recover().await?;
        self.publish().await?;
        let mut calls = self.calls.changes();
        loop {
            // seen now, so that a change while the work below is done
            // wakes the wait after it
            calls.borrow_and_update();
            // a server that stopped with nothing asked of it is found
            // out here, and ends the work
            if self.server.tools_changed().await? {
                self.publish().await?;
            }
            self.answer().await?;
            self.report().await?;
            tokio::select! {
                seen = calls.changed() => {
                    seen.map_err(|_| ServiceError::Watch(self.calls.did().to_owned()))?;
                }
                () = tokio::time::sleep(self.listen) => {}
            }
        }
    }

    /// Make the tool records in the desk match what the server lists
    /// now: a record for each tool, unchanged where the tool is, and
    /// none for a tool the server no longer lists.
    async fn publish(&mut self) -> Result<(), ServiceError> {
        let listed = self.server.tools().await?;
        let mut offered = BTreeMap::new();
        let mut unoffered = Vec::new();
        let mut twice = BTreeSet::new();
        for listed in &listed {
            let name = listed.get("name").and_then(|name| name.as_str());
            let name = name.unwrap_or_default().to_owned();
            let tool = Tool {
                name: name.clone(),
                definition: listed.to_string(),
                created_at: clock::now(),
            };
            match tool.record() {
                Err(invalid) => unoffered.push(unoffered_tool(&name, &invalid.to_string())),
                Ok(_) => {
                    if offered.insert(Tool::key(&name), tool).is_some() {
                        twice.insert(name);
                    }
                }
            }
        }
        // a call names its tool by name, so one name has to mean one tool
        for name in twice {
            offered.remove(&Tool::key(&name));
            unoffered.push(unoffered_tool(
                &name,
                "the server lists two tools of this name",
            ));
        }
        self.offered = offered.len();
        self.unoffered = unoffered;

        let held: Vec<(String, Option<Tool>)> = {
            let repo = self.desk.repo().await;
            let held = repo.list_records(Tool::NSID).into_iter();
            held.map(|(rkey, _)| {
                let record = repo.get_record(Tool::NSID, &rkey).ok().flatten();
                let tool = record.and_then(|record| Tool::read(&record).ok());
                (rkey, tool)
            })
            .collect()
        };
        for (rkey, held) in held {
            let same = |tool: &Tool| {
                held.as_ref().is_some_and(|held| {
                    held.name == tool.name && held.definition == tool.definition
                })
            };
            match offered.get(&rkey) {
                None => {
                    self.desk.delete_record(Tool::NSID, &rkey).await?;
                }
                // as it stands: its hash, which calls pin, stays
                Some(tool) if same(tool) => {
                    offered.remove(&rkey);
                }
                Some(_) => {}
            }
        }
        for (rkey, tool) in offered {
            self.desk
                .put_record(Tool::NSID, &rkey, tool.record()?)
                .await?;
        }
        Ok(())
    }

    /// Say how this service peer stands, when that has changed.
    async fn report(&mut self) -> Result<(), ServiceError> {
        let status = Status {
            tools: i64::try_from(self.offered).unwrap_or(i64::MAX),
            unoffered: self.unoffered.iter().take(UNOFFERED_MAX).cloned().collect(),
            login: self.login.clone(),
            needs: None,
            created_at: clock::now(),
        };
        let said = self
            .desk
            .repo()
            .await
            .get_record(Status::NSID, STATUS_KEY)?;
        let said = said.and_then(|said| Status::read(&said).ok());
        let same = said.is_some_and(|said| {
            said.tools == status.tools
                && said.unoffered == status.unoffered
                && said.login == status.login
                && said.needs == status.needs
        });
        if !same {
            self.desk
                .put_record(Status::NSID, STATUS_KEY, status.record()?)
                .await?;
        }
        Ok(())
    }

    // The methods below take `&mut self` though they change nothing: a
    // server need not be shareable between threads, so neither is this.

    /// The keys of the calls this service peer has answered.
    async fn answered(&mut self) -> HashSet<String> {
        let repo = self.desk.repo().await;
        let results = repo.list_records(ToolResult::NSID).into_iter();
        let refusals = repo.list_records(Refusal::NSID).into_iter();
        results.chain(refusals).map(|(rkey, _)| rkey).collect()
    }

    /// Answer every call that can be answered now.
    async fn answer(&mut self) -> Result<(), ServiceError> {
        let mut answered = self.answered().await;
        let asked: Vec<(String, Ref)> = {
            let calls = self.calls.read().await;
            let prefix = format!("{}/", Call::NSID);
            let asked = calls.entries().iter().filter_map(|(path, cid)| {
                let named = Ref {
                    uri: format!("at://{}/{path}", calls.did()),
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
            // a tool run a moment ago may have changed what the server
            // offers, and the next call is decided on what it offers now
            if self.server.tools_changed().await? {
                self.publish().await?;
            }
            let Some(call) = self.asked_now(&path, &named).await else {
                continue;
            };
            // the tool the model was shown and the user was asked about
            // is the one pinned by hash; if this peer's tool is no
            // longer that, nobody agreed to what would run
            if self.holds(&call).await {
                self.run_call(&key, named, &call).await?;
            } else {
                let refusal = Refusal::of(named, Reason::ToolChanged, clock::now());
                self.desk
                    .put_record(Refusal::NSID, &key, refusal.record()?)
                    .await?;
            }
            answered.insert(key);
        }
        Ok(())
    }

    /// The call at `path`, if the concierge's repo holds it now exactly
    /// as it was named. A call deleted or changed since is not this call,
    /// and a record that is no call is nothing to answer.
    async fn asked_now(&mut self, path: &str, named: &Ref) -> Option<Call> {
        let calls = self.calls.read().await;
        let cid = calls.entries().get(path)?;
        if cid.to_string() != named.cid {
            return None;
        }
        let record = calls.get_record(Call::NSID, named.rkey()).ok()??;
        Call::read(&record).ok()
    }

    /// What to do with `call`, by the user's repo as it is held now. None
    /// while none is held.
    /// Whether this peer holds, now, the exact tool record a call names.
    async fn holds(&mut self, call: &Call) -> bool {
        let repo = self.desk.repo().await;
        let key = Tool::key(&call.name);
        let mut tools = repo.list_records(Tool::NSID).into_iter();
        let held = tools.find(|(rkey, _)| *rkey == key);
        let held = held.map(|(_, cid)| cid.to_string());
        call.tool.did() == self.desk.did() && held.as_deref() == Some(call.tool.cid.as_str())
    }

    async fn run_call(&mut self, key: &str, named: Ref, call: &Call) -> Result<(), ServiceError> {
        // a call is held to its lexicon when it is read, so this is JSON
        let arguments = serde_json::from_str(&call.arguments).unwrap_or(serde_json::Value::Null);
        self.note(key, &named).await?;
        let outcome = self.server.call(&call.name, &arguments).await;
        let failed = |wrong: &str| Refusal::failed(named.clone(), wrong, clock::now()).record();
        let (collection, record, stopped) = match outcome {
            Ok(answer) => {
                let result = ToolResult {
                    call: named.clone(),
                    is_error: answer.get("isError").and_then(|said| said.as_bool()) == Some(true),
                    answer: answer.to_string(),
                    created_at: clock::now(),
                };
                match result.record() {
                    Ok(record) => (ToolResult::NSID, record, None),
                    Err(invalid) => {
                        let wrong = format!("its answer cannot be kept as a record: {invalid}");
                        (Refusal::NSID, failed(&wrong)?, None)
                    }
                }
            }
            Err(error) => {
                let record = failed(&error.to_string())?;
                // an error of the server's own is an answer, and the
                // conversation goes on. After anything else it cannot
                // be trusted, and the server is started afresh
                let goes_on = matches!(error, McpError::Refused { .. });
                (Refusal::NSID, record, (!goes_on).then_some(error))
            }
        };
        self.desk.put_record(collection, key, record).await?;
        self.unnote(key).await?;
        match stopped {
            Some(error) => Err(error.into()),
            None => Ok(()),
        }
    }

    fn note_error(path: &Path) -> impl FnOnce(std::io::Error) -> ServiceError {
        let path = path.to_owned();
        move |source| ServiceError::Note { path, source }
    }

    /// Leave a note on disk that the call is going to the server, and
    /// know it is there before it goes.
    async fn note(&mut self, key: &str, named: &Ref) -> Result<(), ServiceError> {
        let folder = &self.running;
        identity::create_private(folder).map_err(Self::note_error(folder))?;
        let path = folder.join(key);
        let said = serde_json::json!({ "uri": named.uri, "cid": named.cid }).to_string();
        let written = async {
            let mut note = tokio::fs::File::create(&path).await?;
            note.write_all(said.as_bytes()).await?;
            note.sync_all().await?;
            // and the folder, which is what holds the note's name
            tokio::fs::File::open(folder).await?.sync_all().await
        };
        written.await.map_err(Self::note_error(&path))
    }

    async fn unnote(&mut self, key: &str) -> Result<(), ServiceError> {
        let path = self.running.join(key);
        let removed = tokio::fs::remove_file(&path).await;
        removed.map_err(Self::note_error(&path))
    }

    /// Answer every call an earlier run left with the server: it is not
    /// known whether it ran, so it is refused as interrupted and never
    /// run again.
    async fn recover(&mut self) -> Result<(), ServiceError> {
        let folder = self.running.clone();
        let mut notes = match tokio::fs::read_dir(&folder).await {
            Ok(notes) => notes,
            Err(none) if none.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(source) => return Err(Self::note_error(&folder)(source)),
        };
        let answered = self.answered().await;
        loop {
            let next = notes.next_entry().await;
            let Some(note) = next.map_err(Self::note_error(&folder))? else {
                return Ok(());
            };
            let path = note.path();
            let said = tokio::fs::read_to_string(&path).await;
            let said = said.map_err(Self::note_error(&path))?;
            // a note cut short was never synced, so its call never went
            let named = serde_json::from_str::<serde_json::Value>(&said).ok();
            let field = |name: &str| Some(named.as_ref()?.get(name)?.as_str()?.to_owned());
            if let (Some(uri), Some(cid)) = (field("uri"), field("cid")) {
                let named = Ref { uri, cid };
                let key = named.key();
                if !answered.contains(&key) {
                    let refusal = Refusal::of(named, Reason::Interrupted, clock::now());
                    self.desk
                        .put_record(Refusal::NSID, &key, refusal.record()?)
                        .await?;
                }
            }
            tokio::fs::remove_file(&path)
                .await
                .map_err(Self::note_error(&path))?;
        }
    }
}

/// Say, in a service peer's own repo, that it is not at work and what
/// it waits on a person for: it offers no tools, so its tool records
/// go, and its status names what is needed and the page to give it on.
///
/// A service peer whose server needs a credential stands by like this
/// until it has one.
///
/// # Errors
///
/// When the repo cannot be read or written.
pub async fn stand_by(desk: &RepoHandle, login: &str, needs: &str) -> Result<(), ServiceError> {
    let held: Vec<String> = {
        let repo = desk.repo().await;
        let held = repo.list_records(Tool::NSID).into_iter();
        held.map(|(rkey, _)| rkey).collect()
    };
    for rkey in held {
        desk.delete_record(Tool::NSID, &rkey).await?;
    }
    let fit = |text: &str| text.chars().take(256).collect::<String>();
    let status = Status {
        tools: 0,
        unoffered: Vec::new(),
        login: Some(fit(login)),
        needs: Some(fit(needs)),
        created_at: clock::now(),
    };
    desk.put_record(Status::NSID, STATUS_KEY, status.record()?)
        .await?;
    Ok(())
}

/// A tool that is not offered, with its name and the reason cut to what a
/// status holds.
fn unoffered_tool(name: &str, why: &str) -> Unoffered {
    let fit = |text: &str, most: usize| text.chars().take(most).collect::<String>();
    // a character is at most four bytes
    Unoffered {
        name: fit(name, 256),
        why: fit(why, 1024),
    }
}
