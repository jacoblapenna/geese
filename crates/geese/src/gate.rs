//! The gate: the one piece of code that writes in a repo a service reads.
//!
//! The user's peer keeps one repo for each service, and that service
//! reads it and acts on what lands there. So what a service is asked to
//! do is settled by what is written in that repo, and all of it is
//! written here. Other code reads those repos; none of it writes them.
//!
//! Before each write the gate reads the user's [`Rules`] for that
//! service from the main repo, as they stand at that moment:
//!
//! | The rules say | What the gate does with a call |
//! | --- | --- |
//! | nothing: there are none | Keeps it in the main repo with a [`Refusal`]. Nothing is written to the service. |
//! | `block` | The same. |
//! | `ask` | Keeps it in the main repo, where it waits for the user. |
//! | `allow` | Writes it in the service's repo. |
//!
//! A call that waits is a record in the main repo, which nobody but
//! this peer reads. The service never learns of it. The user answers
//! with an [`Approval`] that names it by address and hash. On a yes the
//! gate reads the rules again and, if they still let the call through,
//! writes the same record in the service's repo under the same key. On
//! a no it writes a refusal beside it.
//!
//! So the permission is not something the service is trusted to check.
//! With no rules for a service its repo does not change, and deleting
//! the rules stops every call not yet written. A call already written
//! when the rules change has been asked for: it is not unwritten.
//!
//! Reading the rules and acting on them is one step. The gate holds a
//! lock from before it reads them until its write is done, and the
//! user's peer holds the same lock while it signs or deletes rules or
//! an approval ([`Gate::deciding_with`]). So rules deleted are never
//! acted on by a write that had read them a moment before.
//!
//! Every record the gate writes is filed in the trail as it is written,
//! and one that cannot be filed is taken back ([`Archive::write`]).

use std::sync::Arc;

use fastatp::dagcbor::Value;
use fastatp::lexicon::Lexicon;
use fastatp::repo::RepoError;
use fastatp::server::{PeerServerError, RepoHandle};
use thiserror::Error;
use tokio::sync::Mutex;

use crate::archive::{Archive, WriteError, write_filed};
use crate::clock;
use crate::records::{Call, Invalid, Record, Ref};
use crate::rules::{Approval, MODE_ALLOW, MODE_ASK, Reason, Refusal, Rules};
use crate::shelf;

/// Why the gate could not do what it was asked.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum GateError {
    /// A repo would not take a record, or the record could not be filed
    /// in the trail.
    #[error(transparent)]
    Write(#[from] WriteError),
    /// A repo would not give a record up.
    #[error(transparent)]
    Desk(#[from] PeerServerError),
    /// A repo could not be read.
    #[error(transparent)]
    Repo(#[from] RepoError),
    /// A record the gate made is not one its lexicon takes.
    #[error(transparent)]
    Record(#[from] Invalid),
    /// No service of this name is behind the gate.
    #[error("no service is named {0:?} here")]
    NoService(String),
}

/// What became of a call at the gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Passed {
    /// It is in the service's repo, here.
    Written(Ref),
    /// It waits in the main repo, here, for the user's answer.
    Held(Ref),
    /// The call named is not kept in the main repo: it was taken back
    /// while it waited, or it is not the record at that address now, or
    /// none ever was. Nothing is written for it.
    Gone,
    /// It is in the main repo and was not let through.
    Refused {
        /// The refusal record, in the main repo.
        refusal: Ref,
        /// What it says.
        said: Refusal,
    },
}

/// How a call kept in the main repo stands there.
enum Stands {
    /// It waits: the record.
    Waits(Value),
    /// It ended in this refusal.
    Refused { refusal: Ref, said: Refusal },
    /// The record named is not there.
    Gone,
}

/// One service behind the gate.
struct Door {
    /// The operator's name for it.
    name: String,
    /// The service: the DID of the repo it writes.
    service: String,
    /// The repo it reads, which only the gate writes.
    calls: RepoHandle,
}

/// The gate. See the [module](self).
pub struct Gate {
    main: RepoHandle,
    archive: Option<Archive>,
    doors: Vec<Door>,
    /// Held from before the rules are read until the write they allow
    /// is done.
    deciding: Arc<Mutex<()>>,
}

impl std::fmt::Debug for Gate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let services: Vec<&str> = self.doors.iter().map(|door| door.name.as_str()).collect();
        f.debug_struct("Gate")
            .field("main", &self.main.did())
            .field("services", &services)
            .finish_non_exhaustive()
    }
}

fn named(did: &str, collection: &str, rkey: &str, record: &Value) -> Result<Ref, GateError> {
    let named = Ref::to(did, collection, rkey, record).map_err(|error| Invalid {
        nsid: Call::NSID,
        message: error.to_string(),
    })?;
    Ok(named)
}

impl Gate {
    /// A gate that reads the user's rules and approvals from `main`,
    /// and keeps there the calls it does not let through.
    #[must_use]
    pub fn new(main: RepoHandle) -> Gate {
        Gate {
            main,
            archive: None,
            doors: Vec::new(),
            deciding: Arc::default(),
        }
    }

    /// Put a service behind the gate: `name` is the operator's name for
    /// it, `service` the DID of the repo it writes, which the user's
    /// rules name, and `calls` the repo it reads.
    #[must_use]
    pub fn with_service(mut self, name: &str, service: &str, calls: RepoHandle) -> Gate {
        self.doors.push(Door {
            name: name.to_owned(),
            service: service.to_owned(),
            calls,
        });
        self
    }

    /// File a proof of every record the gate writes in `archive`.
    #[must_use]
    pub fn filing(mut self, archive: Archive) -> Gate {
        self.archive = Some(archive);
        self
    }

    /// Decide under `lock`: the one the user's peer holds while it
    /// signs or deletes rules or an approval ([`crate::user::User`]).
    /// With it, a change of the user's mind and a write that depends on
    /// it never overlap.
    #[must_use]
    pub fn deciding_with(mut self, lock: Arc<Mutex<()>>) -> Gate {
        self.deciding = lock;
        self
    }

    /// The main repo's DID.
    #[must_use]
    pub fn main(&self) -> &str {
        self.main.did()
    }

    fn door(&self, name: &str) -> Result<&Door, GateError> {
        let door = self.doors.iter().find(|door| door.name == name);
        door.ok_or_else(|| GateError::NoService(name.to_owned()))
    }

    /// The DID of the repo the service of this name reads.
    ///
    /// # Errors
    ///
    /// When no service of this name is behind the gate.
    pub fn calls_did(&self, name: &str) -> Result<&str, GateError> {
        Ok(self.door(name)?.calls.did())
    }

    /// Every call that is in the repo the service of this name reads.
    ///
    /// # Errors
    ///
    /// When no service of this name is behind the gate.
    pub async fn written(&self, name: &str) -> Result<Vec<(Ref, Call)>, GateError> {
        let door = self.door(name)?;
        Ok(shelf::held(&*door.calls.repo().await))
    }

    /// Every call kept in the main repo: the ones that wait, the ones
    /// that were refused, and the ones that waited and were let through.
    pub async fn kept(&self) -> Vec<(Ref, Call)> {
        shelf::held(&*self.main.repo().await)
    }

    /// What the rules say now of a tool of this service. `None` when
    /// there are no rules for it.
    async fn mode(&self, door: &Door, tool: &str) -> Option<&'static str> {
        let record = {
            let main = self.main.repo().await;
            main.get_record(Rules::NSID, Rules::key(&door.service))
        };
        // rules that cannot be read are not rules
        let rules = Rules::read(&record.ok()??).ok()?;
        // and rules for another service, kept under this one's name,
        // are not rules for this one
        (rules.service == door.service).then(|| rules.mode(tool))
    }

    async fn write(
        &self,
        desk: &RepoHandle,
        nsid: &str,
        rkey: &str,
        record: Value,
    ) -> Result<(), GateError> {
        Ok(write_filed(self.archive.as_ref(), desk, nsid, rkey, record).await?)
    }

    /// Keep a refusal of a call in the main repo.
    async fn refuse(&self, call: &Ref, reason: Reason) -> Result<Passed, GateError> {
        let said = Refusal::of(call.clone(), reason, clock::now());
        let record = said.record()?;
        let key = call.key();
        let refusal = named(self.main.did(), Refusal::NSID, &key, &record)?;
        self.write(&self.main, Refusal::NSID, &key, record).await?;
        Ok(Passed::Refused { refusal, said })
    }

    /// Commit a call to a service's repo, if the user's rules let it
    /// through now.
    ///
    /// This and [`settle`](Self::settle) are the only ways a record
    /// gets into a repo a service reads. The rules are read first, each
    /// time. A call they do not let through is kept in the main repo:
    /// waiting for the user when the rules say `ask`, and with a
    /// refusal beside it when they say `block` or there are none.
    ///
    /// # Errors
    ///
    /// When no service of this name is behind the gate, or a repo or
    /// the trail would not take a record.
    pub async fn commit_to_service(
        &self,
        name: &str,
        rkey: &str,
        call: &Call,
    ) -> Result<Passed, GateError> {
        let door = self.door(name)?;
        let record = call.record()?;
        let _decided = self.deciding.lock().await;
        let mode = self.mode(door, &call.name).await;
        if mode == Some(MODE_ALLOW) {
            let at = named(door.calls.did(), Call::NSID, rkey, &record)?;
            self.write(&door.calls, Call::NSID, rkey, record).await?;
            return Ok(Passed::Written(at));
        }
        let at = named(self.main.did(), Call::NSID, rkey, &record)?;
        self.write(&self.main, Call::NSID, rkey, record).await?;
        match mode {
            Some(MODE_ASK) => Ok(Passed::Held(at)),
            Some(_) => self.refuse(&at, Reason::Blocked).await,
            None => self.refuse(&at, Reason::NoRules).await,
        }
    }

    /// Look again at a call kept in the main repo, and let it through
    /// if the user has said yes and the rules still allow it.
    ///
    /// A yes is acted on once the rules have been read again: rules
    /// deleted or turned to `block` since the call was kept refuse it,
    /// whatever was approved. A call whose record is gone from the main
    /// repo, or is no longer the one named, is [`Passed::Gone`] and is
    /// not let through: an approval of a record that is gone approves
    /// nothing.
    ///
    /// # Errors
    ///
    /// When no service of this name is behind the gate, or a repo or
    /// the trail would not take a record.
    pub async fn settle(&self, name: &str, kept: &Ref) -> Result<Passed, GateError> {
        let door = self.door(name)?;
        let _decided = self.deciding.lock().await;
        let record = match self.stands(kept).await? {
            Stands::Refused { refusal, said } => return Ok(Passed::Refused { refusal, said }),
            Stands::Gone => return Ok(Passed::Gone),
            Stands::Waits(record) => record,
        };
        let Ok(call) = Call::read(&record) else {
            return Ok(Passed::Held(kept.clone()));
        };
        let approval = {
            let main = self.main.repo().await;
            main.get_record(Approval::NSID, &Approval::key(kept))?
        };
        // an answer to another call, or to this call before it changed,
        // is no answer to this one
        let approval = approval.and_then(|approval| Approval::read(&approval).ok());
        let approval = approval.filter(|approval| &approval.call == kept);
        match approval.map(|approval| approval.approved) {
            None => Ok(Passed::Held(kept.clone())),
            Some(false) => self.refuse(kept, Reason::Denied).await,
            Some(true) => match self.mode(door, &call.name).await {
                None => self.refuse(kept, Reason::NoRules).await,
                Some(MODE_ALLOW | MODE_ASK) => {
                    let at = named(door.calls.did(), Call::NSID, kept.rkey(), &record)?;
                    self.write(&door.calls, Call::NSID, kept.rkey(), record)
                        .await?;
                    Ok(Passed::Written(at))
                }
                Some(_) => self.refuse(kept, Reason::Blocked).await,
            },
        }
    }

    /// How a call kept in the main repo stands there, with nothing
    /// decided and nothing written.
    async fn stands(&self, kept: &Ref) -> Result<Stands, GateError> {
        let key = kept.key();
        let main = self.main.repo().await;
        // refused already: that is how it ended
        let refusals = shelf::Held::listed(&*main, Refusal::NSID);
        if let Some((_, cid)) = refusals.into_iter().find(|(rkey, _)| *rkey == key)
            && let Some(record) = main.get_record(Refusal::NSID, &key)?
            && let Ok(said) = Refusal::read(&record)
            && &said.call == kept
        {
            let refusal = Ref {
                uri: format!("at://{}/{}/{key}", self.main.did(), Refusal::NSID),
                cid: cid.to_string(),
            };
            return Ok(Stands::Refused { refusal, said });
        }
        // the exact record named, and no other under its key
        let held = shelf::Held::listed(&*main, Call::NSID);
        let there = held
            .iter()
            .any(|(rkey, cid)| rkey == kept.rkey() && cid.to_string() == kept.cid);
        if !there || kept.did() != self.main.did() {
            return Ok(Stands::Gone);
        }
        match main.get_record(Call::NSID, kept.rkey())? {
            Some(record) => Ok(Stands::Waits(record)),
            None => Ok(Stands::Gone),
        }
    }

    /// Whether a call kept in the main repo still waits there: it is
    /// the record named, and it has not ended in a refusal. Nothing is
    /// decided or written by asking.
    ///
    /// # Errors
    ///
    /// When the main repo cannot be read.
    pub async fn waits(&self, kept: &Ref) -> Result<bool, GateError> {
        Ok(matches!(self.stands(kept).await?, Stands::Waits(_)))
    }

    /// Take a call back: delete it from where it is, the service's repo
    /// or the main one. Taking something back needs nobody's leave.
    ///
    /// A call kept in the main repo is deleted only while it waits: one
    /// that ended there in a refusal is part of the trail and stays.
    /// Looking and deleting are one step, under the lock a yes is acted
    /// on under, and the same key is cleared from the service's repo
    /// too. So a call cannot be let through between the look and the
    /// delete and be left where the service reads.
    ///
    /// # Errors
    ///
    /// When no service of this name is behind the gate, or a repo
    /// would not give the record up.
    pub async fn take_back(&self, name: &str, call: &Ref) -> Result<(), GateError> {
        let door = self.door(name)?;
        let _decided = self.deciding.lock().await;
        let gone = |deleted| match deleted {
            Ok(_) | Err(PeerServerError::Repo(RepoError::NoRecord(_))) => Ok(()),
            Err(error) => Err(GateError::from(error)),
        };
        // the exact record named, in the service's repo: a key that now
        // holds another call is left alone
        let sent = async || {
            let calls = door.calls.repo().await;
            let held = shelf::Held::listed(&*calls, Call::NSID);
            held.iter()
                .any(|(rkey, cid)| rkey == call.rkey() && cid.to_string() == call.cid)
        };
        if call.did() != self.main.did() {
            return match sent().await {
                true => gone(door.calls.delete_record(Call::NSID, call.rkey()).await),
                false => Ok(()),
            };
        }
        if !matches!(self.stands(call).await?, Stands::Waits(_)) {
            return Ok(());
        }
        gone(self.main.delete_record(Call::NSID, call.rkey()).await)?;
        // the same record, if it was let through under this key
        match sent().await {
            true => gone(door.calls.delete_record(Call::NSID, call.rkey()).await),
            false => Ok(()),
        }
    }
}
