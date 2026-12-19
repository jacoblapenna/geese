//! A repo to read from, whoever keeps it.
//!
//! The loop that works for the user, and the page that shows the user
//! how things stand, both read repos of two kinds: ones another peer
//! keeps, which this peer follows and holds a verified copy of
//! ([`Watch`]), and ones this peer keeps itself. A [`Shelf`] is either,
//! read the same way.
//!
//! A repo of this peer's own is read as it stands, with nothing to
//! verify: this peer signed it. FastATP serves a repo to the peers
//! admitted to it and has no way for the peer that keeps a repo to be
//! told that it changed, so a change to one is said by whoever made it,
//! on the [`Notify`] the shelf was made with.

use std::sync::Arc;

use fastatp::cid::Cid;
use fastatp::dagcbor::Value;
use fastatp::mirror::RepoMirror;
use fastatp::repo::Repo;
use fastatp::server::RepoHandle;
use tokio::sync::Notify;

use crate::records::{Record, Ref};
use crate::watch::{Following, Watch};

/// What can be read out of a repo: the records it holds now.
pub trait Held {
    /// The repo's DID.
    fn did(&self) -> &str;

    /// The key and the hash of every record in a collection.
    fn listed(&self, collection: &str) -> Vec<(String, Cid)>;

    /// The record at a path, if one is there and can be read.
    fn value(&self, collection: &str, rkey: &str) -> Option<Value>;
}

impl Held for RepoMirror {
    fn did(&self) -> &str {
        RepoMirror::did(self)
    }

    fn listed(&self, collection: &str) -> Vec<(String, Cid)> {
        let prefix = format!("{collection}/");
        let listed = self.entries().iter().filter_map(|(path, cid)| {
            let rkey = path.strip_prefix(&prefix)?;
            Some((rkey.to_owned(), cid.clone()))
        });
        listed.collect()
    }

    fn value(&self, collection: &str, rkey: &str) -> Option<Value> {
        self.get_record(collection, rkey).ok().flatten()
    }
}

impl Held for Repo {
    fn did(&self) -> &str {
        Repo::did(self)
    }

    fn listed(&self, collection: &str) -> Vec<(String, Cid)> {
        self.list_records(collection)
    }

    fn value(&self, collection: &str, rkey: &str) -> Option<Value> {
        self.get_record(collection, rkey).ok().flatten()
    }
}

/// Every record in one collection, as the repo holds it, with the ref
/// to each.
fn lifted(copy: &(impl Held + ?Sized), collection: &str) -> Vec<(Ref, Value)> {
    let read = copy
        .listed(collection)
        .into_iter()
        .filter_map(|(rkey, cid)| {
            let record = copy.value(collection, &rkey)?;
            let named = Ref {
                uri: format!("at://{}/{collection}/{rkey}", copy.did()),
                cid: cid.to_string(),
            };
            Some((named, record))
        });
    read.collect()
}

fn parsed<R: Record>(lifted: Vec<(Ref, Value)>) -> Vec<(Ref, R)> {
    let read = lifted
        .into_iter()
        .filter_map(|(named, record)| Some((named, R::read(&record).ok()?)));
    read.collect()
}

/// Every record of one kind a repo holds, with the ref to each. A
/// record that is not what its collection says is passed over.
pub fn held<R: Record>(copy: &(impl Held + ?Sized)) -> Vec<(Ref, R)> {
    parsed(lifted(copy, R::NSID))
}

/// A repo to read from. See the [module](self).
#[derive(Debug, Clone)]
pub enum Shelf {
    /// A repo another peer keeps, followed.
    Followed(Arc<Watch>),
    /// A repo this peer keeps, and what is told when it changes.
    Own(RepoHandle, Arc<Notify>),
}

impl Shelf {
    /// A repo another peer keeps.
    #[must_use]
    pub fn followed(watch: Watch) -> Shelf {
        Shelf::Followed(Arc::new(watch))
    }

    /// The repo's DID.
    #[must_use]
    pub fn did(&self) -> &str {
        match self {
            Shelf::Followed(watch) => watch.did(),
            Shelf::Own(handle, _) => handle.did(),
        }
    }

    /// Read the repo as it stands now.
    pub async fn read<T>(&self, read: impl FnOnce(&dyn Held) -> T) -> T {
        match self {
            Shelf::Followed(watch) => read(&*watch.read().await),
            Shelf::Own(handle, _) => read(&*handle.repo().await),
        }
    }

    /// Every record of one kind it holds now, with the ref to each.
    pub async fn held<R: Record>(&self) -> Vec<(Ref, R)> {
        // the repo is held only while the records are lifted out, so
        // a followed one can take in what is new while they are read
        parsed(self.read(|copy| lifted(copy, R::NSID)).await)
    }

    /// Whether anything has been read of it yet. A repo of this peer's
    /// own always has.
    pub async fn is_held(&self) -> bool {
        match self {
            Shelf::Followed(watch) => watch.read().await.rev().is_some(),
            Shelf::Own(..) => true,
        }
    }

    /// How following it is going. A repo of this peer's own is never in
    /// trouble: it is read where it is kept.
    #[must_use]
    pub fn following(&self) -> Option<Following> {
        match self {
            Shelf::Followed(watch) => Some(watch.following()),
            Shelf::Own(..) => None,
        }
    }
}
