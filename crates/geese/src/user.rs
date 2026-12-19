//! The user's peer: where the user's pen is.
//!
//! Everything the user decides is a record this peer signs, in a repo
//! only it writes:
//!
//! - an [`Ask`], in a repo nobody else reads: the concierge is a loop
//!   in this same peer, told of each ask as it is signed;
//! - the [`Rules`] for a service and an [`Approval`] of one call, in the
//!   repo it keeps for that service and no other.
//!
//! Nothing else is the user's word. A dashboard is a face on this type:
//! it shows what these repos and the ones this peer follows hold, and
//! every button is one of the methods here.
//!
//! A record of the user's is signed and filed in the trail together, or
//! not at all: if the archive will not take the proof, the repo is put
//! back as it was and the caller is told. For the moment between the
//! two, the record was live, and a peer that read it then may have acted
//! on it.
//!
//! The user's peer also keeps the trail. It follows the
//! model peer and each service peer through an [`Archive`], and files a
//! proof of its own records there as it signs them. So a call walks back
//! to the words the user typed from this peer's disk alone
//! ([`User::trace`]): after the concierge has deleted the call, with
//! every other peer switched off, and checked against each peer's own
//! key and not against this peer's say-so.

use std::collections::BTreeMap;
use std::sync::Arc;

use fastatp::lexicon::Lexicon;
use fastatp::repo::RepoError;
use fastatp::server::{PeerServerError, RepoHandle};
use fastatp::source::FrameSource;
use fastatp::tid::generate_tid;
use thiserror::Error;
use tokio::sync::Notify;

use crate::archive::{Archive, ArchiveError};
use crate::clock;
use crate::custody::{self, Broken, Trace};
use crate::records::{Ask, Invalid, Record, Ref};
use crate::rules::{Approval, RULES_KEY, Rules};
use crate::watch::{Pace, Watch, WatchError};

/// Why the user's peer could not do what it was asked.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum UserError {
    /// One of the user's repos would not take a record.
    #[error(transparent)]
    Desk(#[from] PeerServerError),
    /// One of the user's repos could not be read.
    #[error(transparent)]
    Repo(#[from] RepoError),
    /// What was asked for is not a record its lexicon takes.
    #[error(transparent)]
    Record(#[from] Invalid),
    /// The archive could not be written or read.
    #[error(transparent)]
    Archive(#[from] ArchiveError),
    /// No service of this name was added.
    #[error("no service is named {0:?} here")]
    NoService(String),
    /// The rules name another service than the one they are being signed
    /// for.
    #[error("these rules are for {theirs}, and {name:?} is {ours}")]
    OtherService {
        /// The operator's name for the service.
        name: String,
        /// The service that name is.
        ours: String,
        /// The service the rules name.
        theirs: String,
    },
    /// A record was signed and could not be filed in the archive. The
    /// user's repo was put back as it was, unless `undone` is false: then
    /// the record stands, signed and with no proof kept.
    #[error("{}", unfiled(why, *undone))]
    Unfiled {
        /// Why it could not be filed.
        why: String,
        /// Whether the repo was put back as it was.
        undone: bool,
    },
    /// A repo could not be followed.
    #[error(transparent)]
    Watch(#[from] WatchError),
    /// The call does not walk back to the user's words.
    #[error("the chain of custody does not hold: {0}")]
    Custody(#[from] Broken),
}

fn unfiled(why: &str, undone: bool) -> String {
    let then = match undone {
        true => "it was taken back, and nothing changed",
        false => "taking it back failed too, so it stands with no proof kept",
    };
    format!("the record was signed and could not be filed in the archive ({why}); {then}")
}

/// A service, as the user's peer knows it.
struct Seat {
    /// The repo the user keeps for it: rules and approvals.
    control: RepoHandle,
    /// The service peer's own repo, by DID.
    service: String,
}

/// The user's peer. See the [module](self).
pub struct User {
    asks: RepoHandle,
    asked: Arc<Notify>,
    archive: Archive,
    seats: BTreeMap<String, Seat>,
    /// Held while a record is signed and filed, and while one is
    /// deleted: the user's repos change one decision at a time.
    signing: tokio::sync::Mutex<()>,
}

impl std::fmt::Debug for User {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let services: Vec<&String> = self.seats.keys().collect();
        f.debug_struct("User")
            .field("asks", &self.asks.did())
            .field("services", &services)
            .finish_non_exhaustive()
    }
}

/// Delete a record of the user's, and say whether it was there.
async fn remove(desk: &RepoHandle, collection: &str, rkey: &str) -> Result<bool, UserError> {
    match desk.delete_record(collection, rkey).await {
        Ok(_) => Ok(true),
        Err(PeerServerError::Repo(RepoError::NoRecord(_))) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

impl User {
    /// The user's peer: `asks` is the repo it keeps for the concierge,
    /// and `archive` is where the trail is kept.
    #[must_use]
    pub fn new(asks: RepoHandle, archive: Archive) -> User {
        User {
            asks,
            asked: Arc::new(Notify::new()),
            archive,
            seats: BTreeMap::new(),
            signing: tokio::sync::Mutex::default(),
        }
    }

    /// Add a service: `name` is the operator's name for it, `control`
    /// the repo the user keeps for it, and `service` the DID of the
    /// service peer's own repo.
    #[must_use]
    pub fn with_service(mut self, name: &str, control: RepoHandle, service: &str) -> User {
        let seat = Seat {
            control,
            service: service.to_owned(),
        };
        self.seats.insert(name.to_owned(), seat);
        self
    }

    /// Told each time an ask is signed or taken back: what the loop
    /// that works on the asks waits on.
    #[must_use]
    pub fn asked(&self) -> Arc<Notify> {
        self.asked.clone()
    }

    /// The archive this peer keeps.
    #[must_use]
    pub fn archive(&self) -> &Archive {
        &self.archive
    }

    /// The repo the user keeps for the concierge: the asks.
    #[must_use]
    pub(crate) fn asks(&self) -> &RepoHandle {
        &self.asks
    }

    /// The repo the user keeps for the service of this name: its rules
    /// and the approvals of its calls.
    #[must_use]
    pub(crate) fn control(&self, service: &str) -> Option<&RepoHandle> {
        self.seats.get(service).map(|seat| &seat.control)
    }

    /// The services added, by the operator's name for each.
    pub fn services(&self) -> impl Iterator<Item = &str> {
        self.seats.keys().map(String::as_str)
    }

    fn seat(&self, name: &str) -> Result<&Seat, UserError> {
        let seat = self.seats.get(name);
        seat.ok_or_else(|| UserError::NoService(name.to_owned()))
    }

    /// Sign a record into one of the user's repos, file the proof of it,
    /// and answer with the ref to it.
    async fn sign<R: Record>(
        &self,
        desk: &RepoHandle,
        rkey: &str,
        record: &R,
    ) -> Result<Ref, UserError> {
        let value = record.record()?;
        let named = Ref::to(desk.did(), R::NSID, rkey, &value).map_err(|error| Invalid {
            nsid: R::NSID,
            message: error.to_string(),
        })?;
        // one signature at a time: the proof filed is of the record
        // just written, and what was there before is known
        let _one_at_a_time = self.signing.lock().await;
        let before = desk.repo().await.get_record(R::NSID, rkey)?;
        desk.put_record(R::NSID, rkey, value).await?;
        // the user's own words are part of the trail, and nobody else
        // keeps them once they are replaced or taken back
        let filed = async {
            let proof = desk.repo().await.prove(R::NSID, rkey)?;
            let path = format!("{}/{rkey}", R::NSID);
            match self.archive.keep(&proof, desk.did(), &path).await? {
                true => Ok(()),
                false => Err(UserError::Unfiled {
                    why: "the proof of it did not hold".to_owned(),
                    undone: true,
                }),
            }
        };
        let Err(unfiled) = filed.await else {
            return Ok(named);
        };
        // a record that is not in the trail does not stand: the repo is
        // put back as it was
        let undone = match before {
            Some(before) => desk.put_record(R::NSID, rkey, before).await.map(|_| ()),
            None => desk.delete_record(R::NSID, rkey).await.map(|_| ()),
        };
        Err(UserError::Unfiled {
            why: match unfiled {
                UserError::Unfiled { why, .. } => why,
                other => other.to_string(),
            },
            undone: undone.is_ok(),
        })
    }

    /// Ask for something, in the user's words.
    ///
    /// # Errors
    ///
    /// When the words are not an ask (empty, or too long), or the repo
    /// or the archive will not take it.
    pub async fn ask(&self, words: &str) -> Result<Ref, UserError> {
        let ask = Ask {
            text: words.to_owned(),
            created_at: clock::now(),
        };
        let signed = self.sign(&self.asks, &generate_tid(), &ask).await;
        self.asked.notify_one();
        signed
    }

    /// Take an ask back. The concierge stops its work and deletes the
    /// calls of it nobody has answered. What was already done is done.
    /// Answers whether the ask was there.
    ///
    /// # Errors
    ///
    /// When the repo will not be written.
    pub async fn take_back(&self, ask: &Ref) -> Result<bool, UserError> {
        if ask.did() != self.asks.did() || ask.collection() != Ask::NSID {
            return Ok(false);
        }
        // not while a record is being signed: one that is put back
        // must not undo this
        let _one_at_a_time = self.signing.lock().await;
        let gone = remove(&self.asks, Ask::NSID, ask.rkey()).await;
        self.asked.notify_one();
        gone
    }

    /// Sign the rules for a service: which tools may run, which need the
    /// user's signature each time, and who may call.
    ///
    /// # Errors
    ///
    /// When no service has that name, the rules name another service, or
    /// the repo or the archive will not take them.
    pub async fn set_rules(&self, service: &str, rules: &Rules) -> Result<Ref, UserError> {
        let seat = self.seat(service)?;
        if rules.service != seat.service {
            return Err(UserError::OtherService {
                name: service.to_owned(),
                ours: seat.service.clone(),
                theirs: rules.service.clone(),
            });
        }
        self.sign(&seat.control, RULES_KEY, rules).await
    }

    /// Delete the rules for a service. With no rules, the service peer
    /// refuses every call. Answers whether there were any.
    ///
    /// # Errors
    ///
    /// When no service has that name, or the repo will not be written.
    pub async fn drop_rules(&self, service: &str) -> Result<bool, UserError> {
        let seat = self.seat(service)?;
        // not while rules are being signed: ones that are put back must
        // not undo this
        let _one_at_a_time = self.signing.lock().await;
        remove(&seat.control, Rules::NSID, RULES_KEY).await
    }

    /// Answer one call that waits on the user: approve it, or deny it.
    /// The signature is of that exact call, by address and hash.
    ///
    /// # Errors
    ///
    /// When no service has that name, or the repo or the archive will
    /// not take the answer.
    pub async fn approve(
        &self,
        service: &str,
        call: &Ref,
        approved: bool,
    ) -> Result<Ref, UserError> {
        let seat = self.seat(service)?;
        let approval = Approval {
            call: call.clone(),
            approved,
            created_at: clock::now(),
        };
        self.sign(&seat.control, &Approval::key(call), &approval)
            .await
    }

    /// Follow another peer's repo, keeping a proof of every record read
    /// from it before the watch shows it.
    ///
    /// # Errors
    ///
    /// When `did` is not a key, or `pace` is not one a watch can keep.
    pub fn follow(
        &self,
        did: &str,
        source: impl FrameSource + 'static,
        pace: Pace,
    ) -> Result<Watch, UserError> {
        let witnessed = self.archive.witness(did, source);
        Ok(Watch::start(did, witnessed, None, pace)?)
    }

    /// Walk a call back to the words the user typed, from the archive
    /// alone. Every proof is checked again, against the key of the peer
    /// that signed it.
    ///
    /// # Errors
    ///
    /// When the archive cannot be read or holds a file that is not what
    /// it is filed as, or the chain does not hold; the error says at
    /// which step.
    pub async fn trace(&self, call: &Ref) -> Result<Trace, UserError> {
        let records = self.archive.records().await?;
        Ok(custody::trace(call, &records)?)
    }
}
