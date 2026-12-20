//! The archive: a proof of every record a peer has read, kept on its own
//! disk.
//!
//! A repo is its present state. A record that is overwritten or deleted
//! is gone from it, and a chain of custody has to outlive that: the
//! concierge deletes a call it took back, a service peer rewrites a tool
//! whose definition changed. So the user's peer keeps what it reads. For
//! each record it keeps a proof: the record, the path through its repo's
//! tree, and the commit its owner signed over that tree. A proof needs
//! nothing but the owner's public key to check, and the owner's name is
//! that key, so the archive can be checked by anyone it is handed to,
//! with every peer it came from switched off.
//!
//! What it promises:
//!
//! - **Nothing unverified is kept.** A proof is checked against the key
//!   its repo is named by before it is written.
//! - **Nothing is believed from disk either.** Reading the archive back
//!   checks every proof again. A file that was changed is an error that
//!   names the file, never a record.
//! - **A record is archived before it is shown.** A [`Witness`] sits
//!   between a peer's stream and the watch that follows it, and hands a
//!   frame on only when what it proves is on disk. If the disk refuses,
//!   the watch reports trouble and tries again.
//! - **Every version is kept.** A record is filed under its address and
//!   its hash, so one that replaced another is beside it.
//!
//! What it does not promise: a record that came and went between two
//! looks. A peer that was not following when a record was written and
//! deleted never saw it. The trail is as complete as what was read.
//!
//! On disk: `<archive>/<did>/<collection>/<rkey>/<cid>.car`, one proof a
//! file. Forgetting a record is deleting its file.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use fastatp::BoxFuture;
use fastatp::crypto::decode_did_key;
use fastatp::dagcbor::{self, Value};
use fastatp::mirror::RepoMirror;
use fastatp::proof::{self, Expect};
use fastatp::repo::{Repo, RepoError};
use fastatp::resolver::KeyResolver;
use fastatp::server::{PeerServerError, RepoHandle};
use fastatp::source::{Checkpoint, FrameSource, HealthWatch, SourceError};
use fastatp::storage::Storage;
use fastatp::tid::generate_tid;
use thiserror::Error;

use crate::custody::Records;
use crate::identity;

/// Why the archive could not be used.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ArchiveError {
    /// The disk refused.
    #[error("the archive at {path}: {source}")]
    Disk {
        /// The file or folder.
        path: PathBuf,
        /// What the system said.
        source: io::Error,
    },
    /// A file in the archive is not a proof of the record it is filed as.
    #[error("the archive holds {path}, which is not a proof of the record it is filed as: {why}")]
    Spoiled {
        /// The file.
        path: PathBuf,
        /// What is wrong with it.
        why: String,
    },
}

/// Why a record was not written with its proof filed.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum WriteError {
    /// The repo would not take the record. Nothing changed.
    #[error(transparent)]
    Desk(#[from] PeerServerError),
    /// The repo could not be read. Nothing changed.
    #[error(transparent)]
    Repo(#[from] RepoError),
    /// The record was written and the proof of it could not be filed.
    #[error(
        "{record} could not be filed in the trail ({why}), and {}",
        if *undone { "it was taken back" } else { "it could not be taken back: it still stands" }
    )]
    Unfiled {
        /// The record's address.
        record: String,
        /// What went wrong.
        why: String,
        /// Whether the repo was put back as it was.
        undone: bool,
    },
}

/// Write a record in a repo of this peer's own, and file the proof of
/// it when there is an archive to file it in ([`Archive::write`]).
///
/// # Errors
///
/// [`WriteError`]: the repo would not take the record, or the proof was
/// not filed.
pub(crate) async fn write_filed(
    archive: Option<&Archive>,
    desk: &RepoHandle,
    nsid: &str,
    rkey: &str,
    record: Value,
) -> Result<(), WriteError> {
    match archive {
        Some(archive) => archive.write(desk, nsid, rkey, record).await,
        None => {
            desk.put_record(nsid, rkey, record).await?;
            Ok(())
        }
    }
}

struct Inner {
    folder: PathBuf,
    /// Records a peer announced whose proof did not hold.
    unproved: AtomicU64,
    /// Held for the whole of a write: what is put back when a proof
    /// cannot be filed is what was there just before, and no other
    /// write through this archive came between.
    writing: tokio::sync::Mutex<()>,
}

/// A folder of proofs. See the [module](self). Cloning it is another
/// handle to the same folder.
#[derive(Clone)]
pub struct Archive(Arc<Inner>);

impl std::fmt::Debug for Archive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Archive").field(&self.0.folder).finish()
    }
}

fn disk(path: &Path) -> impl FnOnce(io::Error) -> ArchiveError {
    let path = path.to_owned();
    move |source| ArchiveError::Disk { path, source }
}

/// Whether a part of a record's address can be a folder or file name of
/// its own.
fn is_name(part: &str) -> bool {
    !part.is_empty()
        && part != "."
        && part != ".."
        && !part.contains(['/', '\\', '\0'])
        && part.len() <= 255
}

impl Archive {
    /// The archive kept in `folder`, made if it is not there.
    ///
    /// # Errors
    ///
    /// When the folder cannot be made.
    pub fn open(folder: &Path) -> Result<Archive, ArchiveError> {
        identity::create_private(folder).map_err(disk(folder))?;
        Ok(Archive(Arc::new(Inner {
            folder: folder.to_owned(),
            unproved: AtomicU64::new(0),
            writing: tokio::sync::Mutex::new(()),
        })))
    }

    /// How many records a peer announced with a proof that did not hold.
    /// They were not kept. The watch that follows the same peer refuses
    /// such a commit too, so this stays at nothing unless a peer is
    /// broken or lying.
    #[must_use]
    pub fn unproved(&self) -> u64 {
        self.0.unproved.load(Ordering::Relaxed)
    }

    /// Where the proof of one record is filed, when its address can be a
    /// path.
    fn file(&self, did: &str, collection: &str, rkey: &str, cid: &str) -> Option<PathBuf> {
        let parts = [did, collection, rkey, cid];
        if !identity::is_key(did) || !parts.into_iter().all(is_name) {
            return None;
        }
        let folder = self.0.folder.join(did).join(collection).join(rkey);
        Some(folder.join(format!("{cid}.car")))
    }

    /// Write a record in a repo of this peer's own and file the proof
    /// of it, or leave the repo as it was.
    ///
    /// A record that is not in the trail does not stand. If the proof
    /// cannot be filed, what was at the path before is put back: the
    /// earlier record, or nothing. For the moment between the two the
    /// record was live, and a peer that read it then may have acted on
    /// it. One write runs at a time through an archive, so what is put
    /// back is never an older record over a newer one. A repo written
    /// some other way at the same moment is not covered: every writer
    /// of a filed record goes through here.
    ///
    /// # Errors
    ///
    /// [`WriteError`]: the repo would not take the record, or the proof
    /// was not filed, with whether the repo was put back.
    pub async fn write(
        &self,
        desk: &RepoHandle,
        nsid: &str,
        rkey: &str,
        record: Value,
    ) -> Result<(), WriteError> {
        let _one_at_a_time = self.0.writing.lock().await;
        let before = desk.repo().await.get_record(nsid, rkey)?;
        desk.put_record(nsid, rkey, record).await?;
        let filed = async {
            let proof = desk.repo().await.prove(nsid, rkey);
            let proof = proof.map_err(|error| error.to_string())?;
            let path = format!("{nsid}/{rkey}");
            match self.keep(&proof, desk.did(), &path).await {
                Ok(true) => Ok(()),
                Ok(false) => Err("the proof of it did not hold".to_owned()),
                Err(error) => Err(error.to_string()),
            }
        };
        let Err(why) = filed.await else {
            return Ok(());
        };
        let undone = match before {
            Some(before) => desk.put_record(nsid, rkey, before).await.map(|_| ()),
            None => desk.delete_record(nsid, rkey).await.map(|_| ()),
        };
        Err(WriteError::Unfiled {
            record: format!("at://{}/{nsid}/{rkey}", desk.did()),
            why,
            undone: undone.is_ok(),
        })
    }

    /// Keep `proof` as the proof that the repo of `did` held a record at
    /// `path` (`collection/rkey`). Answers whether it was kept: a proof
    /// that does not hold is not, and is counted in
    /// [`unproved`](Archive::unproved).
    ///
    /// # Errors
    ///
    /// When the disk refuses.
    pub async fn keep(&self, proof: &[u8], did: &str, path: &str) -> Result<bool, ArchiveError> {
        let expect = Expect::any().signer(did).path(path);
        let Ok(proved) = proof::verify(proof, &KeyResolver, expect).await else {
            self.0.unproved.fetch_add(1, Ordering::Relaxed);
            return Ok(false);
        };
        let cid = proved.record_cid.to_string();
        let Some(file) = self.file(did, &proved.collection, &proved.rkey, &cid) else {
            self.0.unproved.fetch_add(1, Ordering::Relaxed);
            return Ok(false);
        };
        // a file already there is left only if it is still a proof of
        // this record. One that was changed is written over
        if self.holds(&file, did, path, &cid).await? {
            return Ok(true);
        }
        let folder = file.parent().unwrap_or(&self.0.folder).to_owned();
        let made = folder.clone();
        let made = tokio::task::spawn_blocking(move || identity::create_private(&made)).await;
        made.map_err(io::Error::other)
            .and_then(|made| made)
            .map_err(disk(&folder))?;
        // written whole under another name, then given its own: a file
        // in the archive is a whole proof or is not there
        // under a name no other write has, so two keeping the same
        // record at once each rename a whole file of their own
        let partial = folder.join(format!(".{cid}.{}.partial", generate_tid()));
        let written = async {
            let mut options = tokio::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            options.mode(0o600);
            let mut out = options.open(&partial).await?;
            tokio::io::AsyncWriteExt::write_all(&mut out, proof).await?;
            out.sync_all().await?;
            tokio::fs::rename(&partial, &file).await
        };
        let written = written.await;
        if written.is_err() {
            // nothing half-written is left to be found
            let _ = tokio::fs::remove_file(&partial).await;
        }
        written.map_err(disk(&file))?;
        Ok(true)
    }

    /// Whether `file` is there and is a proof that the repo of `did`
    /// held, at `path`, the record with the hash `cid`.
    async fn holds(
        &self,
        file: &Path,
        did: &str,
        path: &str,
        cid: &str,
    ) -> Result<bool, ArchiveError> {
        let kept = match tokio::fs::read(file).await {
            Ok(kept) => kept,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(disk(file)(error)),
        };
        let expect = Expect::any().signer(did).path(path);
        let proved = proof::verify(&kept, &KeyResolver, expect).await;
        Ok(proved.is_ok_and(|proved| proved.record_cid.to_string() == cid))
    }

    /// Keep what one frame of the stream of `did` proves: each record
    /// its commit created or changed. A frame that is no commit of that
    /// repo proves nothing and is left to whoever reads it next.
    ///
    /// # Errors
    ///
    /// When the disk refuses.
    pub async fn frame(&self, did: &str, frame: &[u8]) -> Result<(), ArchiveError> {
        let Some((blocks, paths)) = commit_of(did, frame) else {
            return Ok(());
        };
        for path in paths {
            // the blocks a commit travels with are the commit, every
            // tree node it changed and every record it wrote: a proof of
            // each of those records as it stands. A commit that writes
            // many records is kept, and checked, once for each: cutting
            // one record's path out of it takes the tree code FastATP
            // keeps to itself
            self.keep(&blocks, did, &path).await?;
        }
        Ok(())
    }

    /// Keep a proof of every record in the whole repo of `did`, fetched
    /// as `car`, that is not kept already. A repo that does not verify
    /// under the key `did` names proves nothing.
    ///
    /// # Errors
    ///
    /// When the disk refuses.
    pub async fn checkpoint(&self, did: &str, car: &[u8]) -> Result<(), ArchiveError> {
        let Ok(key) = decode_did_key(did) else {
            return Ok(());
        };
        let mut mirror = RepoMirror::new(did, KeyResolver);
        if mirror.load_checkpoint(car).await.is_err() {
            return Ok(());
        }
        let mut wanted = Vec::new();
        for (path, cid) in mirror.entries() {
            let Some((collection, rkey)) = path.split_once('/') else {
                continue;
            };
            let Some(file) = self.file(did, collection, rkey, &cid.to_string()) else {
                continue;
            };
            if !self.holds(&file, did, path, &cid.to_string()).await? {
                wanted.push((collection, rkey, path));
            }
        }
        if wanted.is_empty() {
            return Ok(());
        }
        // a repo with no pen, in memory, only to cut one proof a record
        let Ok(repo) = Repo::from_car(did, car, &key, Storage::memory()).await else {
            return Ok(());
        };
        for (collection, rkey, path) in wanted {
            if let Ok(proof) = repo.prove(collection, rkey) {
                self.keep(&proof, did, path).await?;
            }
        }
        Ok(())
    }

    /// Put the archive between `source`, the stream of the repo of `did`,
    /// and whatever follows it.
    pub fn witness<S: FrameSource>(&self, did: &str, source: S) -> Witness<S> {
        Witness {
            source,
            archive: self.clone(),
            did: did.to_owned(),
        }
    }

    /// Every record the archive holds, each proof checked again as it is
    /// read.
    ///
    /// # Errors
    ///
    /// When the disk refuses, or a file is not a proof of the record it
    /// is filed as.
    pub async fn records(&self) -> Result<Records, ArchiveError> {
        let folder = self.0.folder.clone();
        let files = tokio::task::spawn_blocking(move || proofs_in(&folder)).await;
        let files = files
            .map_err(io::Error::other)
            .map_err(disk(&self.0.folder))??;
        let mut records = Records::new();
        for (file, [did, collection, rkey, cid]) in files {
            let spoiled = |why: String| ArchiveError::Spoiled {
                path: file.clone(),
                why,
            };
            let proof = tokio::fs::read(&file).await.map_err(disk(&file))?;
            let path = format!("{collection}/{rkey}");
            let expect = Expect::any().signer(&did).path(&path);
            let proved = proof::verify(&proof, &KeyResolver, expect).await;
            let proved = proved.map_err(|error| spoiled(error.to_string()))?;
            if proved.record_cid.to_string() != cid {
                return Err(spoiled("it proves another record".to_owned()));
            }
            let uri = format!("at://{did}/{path}");
            records.insert(uri, &proved.record_cid, proved.record);
        }
        Ok(records)
    }

    /// How many bytes of proofs are kept for each repo, by DID.
    ///
    /// # Errors
    ///
    /// When the disk refuses.
    pub async fn usage(&self) -> Result<Vec<(String, u64)>, ArchiveError> {
        let folder = self.0.folder.clone();
        let files = tokio::task::spawn_blocking(move || proofs_in(&folder)).await;
        let files = files
            .map_err(io::Error::other)
            .map_err(disk(&self.0.folder))??;
        let mut usage: Vec<(String, u64)> = Vec::new();
        for (file, [did, ..]) in files {
            let size = tokio::fs::metadata(&file).await.map_err(disk(&file))?.len();
            match usage.last_mut() {
                Some((last, bytes)) if *last == did => *bytes += size,
                _ => usage.push((did, size)),
            }
        }
        Ok(usage)
    }
}

/// Every proof under `folder`, in order, with the DID, collection, record
/// key and hash it is filed under.
fn proofs_in(folder: &Path) -> Result<Vec<(PathBuf, [String; 4])>, ArchiveError> {
    fn names(folder: &Path) -> Result<Vec<String>, ArchiveError> {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(folder).map_err(disk(folder))? {
            let name = entry.map_err(disk(folder))?.file_name();
            // a name that is not text was not written by the archive
            if let Some(name) = name.to_str() {
                names.push(name.to_owned());
            }
        }
        names.sort();
        Ok(names)
    }
    let mut found = Vec::new();
    for did in names(folder)? {
        let of_did = folder.join(&did);
        if !of_did.is_dir() {
            continue;
        }
        for collection in names(&of_did)? {
            let of_collection = of_did.join(&collection);
            for rkey in names(&of_collection)? {
                let of_record = of_collection.join(&rkey);
                for name in names(&of_record)? {
                    // a write that was cut off left a partial file
                    let Some(cid) = name.strip_suffix(".car") else {
                        continue;
                    };
                    let filed = [
                        did.clone(),
                        collection.clone(),
                        rkey.clone(),
                        cid.to_owned(),
                    ];
                    found.push((of_record.join(&name), filed));
                }
            }
        }
    }
    Ok(found)
}

/// The blocks a `#commit` frame of the repo of `did` carries, and the
/// paths of the records it created or changed.
fn commit_of(did: &str, frame: &[u8]) -> Option<(Vec<u8>, Vec<String>)> {
    let (header, rest) = dagcbor::decode_first(frame).ok()?;
    let (body, _) = dagcbor::decode_first(rest).ok()?;
    if header.get("t")?.as_str()? != "#commit" || body.get("repo")?.as_str()? != did {
        return None;
    }
    let Value::Bytes(blocks) = body.get("blocks")? else {
        return None;
    };
    let Value::Array(ops) = body.get("ops")? else {
        return None;
    };
    let written = ops.iter().filter_map(|op| {
        let action = op.get("action")?.as_str()?;
        let path = op.get("path")?.as_str()?;
        matches!(action, "create" | "update").then(|| path.to_owned())
    });
    Some((blocks.clone(), written.collect()))
}

/// A peer's stream with the archive in front of it: what a frame or a
/// whole repo proves is on disk before whoever follows is handed it.
#[derive(Debug)]
pub struct Witness<S> {
    source: S,
    archive: Archive,
    did: String,
}

fn unkept(error: &ArchiveError) -> SourceError {
    SourceError::Failed(format!("what was read could not be archived: {error}"))
}

impl<S: FrameSource> FrameSource for Witness<S> {
    fn open(&mut self) -> BoxFuture<'_, Result<(), SourceError>> {
        self.source.open()
    }

    fn next(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, SourceError>> {
        Box::pin(async move {
            let frame = self.source.next().await?;
            if let Some(frame) = &frame {
                let kept = self.archive.frame(&self.did, frame).await;
                kept.map_err(|error| unkept(&error))?;
            }
            Ok(frame)
        })
    }

    fn advance(&mut self, cursor: i64) {
        self.source.advance(cursor);
    }

    fn checkpoint<'a>(
        &'a mut self,
        did: &'a str,
    ) -> BoxFuture<'a, Result<Option<Checkpoint>, SourceError>> {
        Box::pin(async move {
            let fetched = self.source.checkpoint(did).await?;
            if let Some(fetched) = &fetched {
                let kept = self.archive.checkpoint(did, &fetched.car).await;
                kept.map_err(|error| unkept(&error))?;
            }
            Ok(fetched)
        })
    }

    fn close(&mut self) -> BoxFuture<'_, ()> {
        self.source.close()
    }

    fn health(&self) -> Option<HealthWatch> {
        self.source.health()
    }
}
