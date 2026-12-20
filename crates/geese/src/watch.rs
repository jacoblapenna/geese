//! Another peer's repo, as it stands now.
//!
//! A peer decides from what a repo holds, never from what it once said:
//! rules that were replaced are not rules, and an approval that was
//! deleted approves nothing. So a peer keeps a verified copy of every
//! repo it reads and looks at the copy when it has to decide. A [`Watch`]
//! is that copy, kept current.
//!
//! What a watch promises:
//!
//! - **Only what the owner signed.** Every state is verified against the
//!   repo's own key before it is held. What does not verify changes
//!   nothing.
//! - **Deletions count.** The copy is the whole repo, so a record its
//!   owner deleted is gone from it.
//! - **It mends itself.** A frame that is lost, refused or unreadable, a
//!   stream that ends, a producer that restarts: each sends the watch
//!   back for the producer's whole repo, and it carries on from there.
//!   While it cannot, it keeps what it last verified and says what is
//!   wrong ([`Following::trouble`]), trying again at a slowing pace.
//! - **It says when the link is down.** A quiet repo and a dead link
//!   look the same to whoever is listening, and telling them apart is
//!   the source's work: FastATP's opens its connection again when
//!   nothing has come for a while, from where it left off, and keeps
//!   its health where the watch can read it. The watch looks
//!   ([`Pace::check`]) while it waits, and a link its source tried to
//!   open again and could not is trouble, with the source's reason,
//!   until the source says it is connected again. So a producer that is gone, or that refuses
//!   this peer, is found out without a record coming, and a quiet repo
//!   is never fetched again to find out nothing.
//! - **It never goes backwards.** Given a file to keep its place in, a
//!   watch started again refuses any state older than the last one it
//!   held, however validly signed.
//!   A producer restored from an old backup is refused the same way, and
//!   says so as trouble: deleting the file is how its operator says the
//!   older repo is the one to follow.
//!
//! - **It can keep the copy.** A watch started with
//!   [`Watch::start_frozen`] also keeps the whole repo on its own disk,
//!   as a frozen repo: one this peer has no pen for, which takes only
//!   what verifies under the owner's key. Started again, it holds that
//!   copy before it has reached the producer, and goes on holding it
//!   while it cannot. This is how a service peer still has its user's
//!   rules after a restart with the user's peer out of reach.
//!
//! A watch opens no socket. It reads from a
//! [`FrameSource`], which is what knows how
//! to reach the producer.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use fastatp::cid::Cid;
use fastatp::crypto::{AnyPublicKey, decode_did_key};
use fastatp::mirror::{FollowStatus, RepoMirror};
use fastatp::repo::{Import, Repo, RepoError};
use fastatp::resolver::KeyResolver;
use fastatp::source::{FrameSource, Health, HealthWatch};
use fastatp::storage::Storage;
use thiserror::Error;

use crate::identity;
use tokio::sync::{RwLock, RwLockReadGuard, watch};
use tokio::task::JoinHandle;

/// Why a watch could not be started.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum WatchError {
    /// The repo to watch is not named by a key.
    #[error("{0} is not a did:key, and a geese peer is always named by its key")]
    NotAKey(String),
    /// The pace would have the watch retry, check or give up without a
    /// pause, or wait longer at first than it ever may.
    #[error(
        "a watch cannot keep this pace: the first wait ({:?}) has to be more than nothing and \
         no more than the longest ({:?}), and the check ({:?}) and the patience ({:?}) more \
         than nothing",
        .0.first, .0.most, .0.check, .0.patience
    )]
    Pace(Pace),
    /// The file that keeps the watch's place is there and cannot be used.
    /// The watch does not start without it: starting from nothing would
    /// take whatever state it is shown first, however old.
    #[error("the place kept in {path} cannot be read: {reason}")]
    Kept {
        /// The file.
        path: PathBuf,
        /// What is wrong with it.
        reason: String,
    },
    /// The folder a frozen copy is kept in cannot be used.
    #[error("the copy kept in {path} cannot be opened: {reason}")]
    Copy {
        /// The folder.
        path: PathBuf,
        /// What is wrong with it.
        reason: String,
    },
}

/// The file, in the folder of a frozen copy, that keeps the watch's place.
const PLACE: &str = "place";

/// How long a watch waits before it tries again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pace {
    /// The wait after the first failure, and after any failure that
    /// follows progress. Never zero: a watch that cannot reach its
    /// producer must not ask it again without a pause.
    pub first: Duration,
    /// The longest wait. Each failure without progress doubles the wait
    /// up to this.
    pub most: Duration,
    /// How often the watch looks at what its source says of the link,
    /// while no frame comes. How long silence may last before the link
    /// is doubted is the source's to keep. Never zero.
    pub check: Duration,
    /// The longest the watch waits on one answer: the whole repo, or
    /// the stream opening. It has to cover fetching the largest repo
    /// watched over the slowest link. Never zero.
    pub patience: Duration,
}

impl Pace {
    /// Hold the pace to what a watch can keep.
    fn checked(self) -> Result<(), WatchError> {
        let unpaused = self.first.is_zero() || self.check.is_zero() || self.patience.is_zero();
        if unpaused || self.first > self.most {
            return Err(WatchError::Pace(self));
        }
        Ok(())
    }
}

impl Default for Pace {
    fn default() -> Self {
        Pace {
            first: Duration::from_secs(1),
            most: Duration::from_secs(60),
            check: Duration::from_secs(5),
            patience: Duration::from_secs(60),
        }
    }
}

/// How a watch is going.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Following {
    /// The state held: the last one that verified. None before the first.
    pub held: Option<FollowStatus>,
    /// What is stopping the watch from being current, in words for the
    /// operator. None while it is following. What is held stays as it was
    /// and may be out of date.
    pub trouble: Option<String>,
}

/// A verified copy of one peer's repo, kept current.
///
/// Dropping the watch stops it.
#[derive(Debug)]
pub struct Watch {
    did: String,
    mirror: Arc<RwLock<RepoMirror>>,
    seen: watch::Receiver<Following>,
    task: JoinHandle<()>,
}

impl Watch {
    /// Watch the repo of `did`, reading from `source`.
    ///
    /// `keep` is a file for the watch to keep its place in. With it, a
    /// watch started again takes nothing older than what the last one
    /// held. Without it, the first state shown is taken as it is.
    ///
    /// This answers at once. The watch holds nothing until it has reached
    /// the producer: wait on [`changes`](Self::changes).
    pub fn start(
        did: &str,
        source: impl FrameSource + 'static,
        keep: Option<PathBuf>,
        pace: Pace,
    ) -> Result<Watch, WatchError> {
        Watch::begin(did, Box::new(source), keep, None, pace)
    }

    /// Watch the repo of `did` and keep the whole of it in `folder`, as
    /// a frozen repo: the copy this peer decides from when it cannot
    /// reach the owner.
    ///
    /// Started again on the same folder, the watch holds the copy kept
    /// there at once, before it has reached the producer, and takes
    /// nothing older. The folder is made if it is missing, for its owner
    /// alone.
    ///
    /// Every change that arrives is saved to disk from what the watch
    /// itself verified and holds, with nothing asked of the producer
    /// again, and before the place is. Each save writes the whole
    /// repo out, which suits a repo that changes at a person's pace,
    /// such as the rules a user keeps for a service.
    ///
    /// A save the disk refuses is trouble, and the place moves on all
    /// the same: the place is what stops a watch going backwards. A
    /// watch started again with a copy older than its place holds
    /// nothing until it reaches the producer, never the older copy.
    ///
    /// # Errors
    ///
    /// As [`start`](Self::start), and when the folder cannot be made or
    /// opened.
    pub fn start_frozen(
        did: &str,
        source: impl FrameSource + 'static,
        folder: &Path,
        pace: Pace,
    ) -> Result<Watch, WatchError> {
        let unusable = |reason: String| WatchError::Copy {
            path: folder.to_owned(),
            reason,
        };
        let key = decode_did_key(did).map_err(|_| WatchError::NotAKey(did.to_owned()))?;
        // before anything is made on disk for a watch that will not start
        pace.checked()?;
        identity::create_private(folder).map_err(|error| unusable(error.to_string()))?;
        let storage = Storage::sqlite(folder).map_err(|error| unusable(error.to_string()))?;
        let copy = Frozen {
            folder: folder.to_owned(),
            storage,
            key,
            repo: None,
            thawed: false,
        };
        let keep = Some(folder.join(PLACE));
        Watch::begin(did, Box::new(source), keep, Some(copy), pace)
    }

    fn begin(
        did: &str,
        source: Box<dyn FrameSource>,
        keep: Option<PathBuf>,
        copy: Option<Frozen>,
        pace: Pace,
    ) -> Result<Watch, WatchError> {
        if !identity::is_key(did) {
            return Err(WatchError::NotAKey(did.to_owned()));
        }
        pace.checked()?;
        let mut mirror = RepoMirror::new(did, KeyResolver);
        if let Some(path) = &keep
            && let Some(floor) = kept(path)?
        {
            mirror = mirror.newer_than(&floor);
        }
        let mirror = Arc::new(RwLock::new(mirror));
        let (say, seen) = watch::channel(Following::default());
        let run = Run {
            did: did.to_owned(),
            source,
            mirror: mirror.clone(),
            say,
            keep,
            kept: None,
            unkept: None,
            copy,
            uncopied: None,
        };
        Ok(Watch {
            did: did.to_owned(),
            mirror,
            seen,
            task: tokio::spawn(run.forever(pace)),
        })
    }

    /// The DID of the repo watched.
    pub fn did(&self) -> &str {
        &self.did
    }

    /// The copy, to read. Hold it for one decision and let it go: the
    /// watch cannot take in anything new while it is held.
    pub async fn read(&self) -> RwLockReadGuard<'_, RepoMirror> {
        self.mirror.read().await
    }

    /// How the watch is going, now.
    pub fn following(&self) -> Following {
        self.seen.borrow().clone()
    }

    /// A receiver that wakes whenever the copy or the trouble changes.
    pub fn changes(&self) -> watch::Receiver<Following> {
        self.seen.clone()
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// How a stream ended.
enum Ended {
    /// Something went wrong after frames were taken in.
    Progressed(String),
    /// Something went wrong and nothing was taken in.
    Failed(String),
}

/// The answer to `asked`, or the words for having waited too long.
async fn within<T>(
    patience: Duration,
    asked: impl Future<Output = T>,
    what: &str,
) -> Result<T, String> {
    tokio::time::timeout(patience, asked)
        .await
        .map_err(|_| format!("the peer did not answer for {what} in {patience:?}"))
}

/// The task behind a watch.
struct Run {
    did: String,
    source: Box<dyn FrameSource>,
    mirror: Arc<RwLock<RepoMirror>>,
    say: watch::Sender<Following>,
    keep: Option<PathBuf>,
    /// The place last saved.
    kept: Option<(String, Cid)>,
    /// Why the place could not be saved, while it cannot.
    unkept: Option<String>,
    /// The copy kept on disk, when one is.
    copy: Option<Frozen>,
    /// Why the copy could not be read or saved, while it cannot.
    uncopied: Option<String>,
}

/// The whole repo kept on this peer's disk, with no pen for it.
struct Frozen {
    folder: PathBuf,
    storage: Storage,
    /// The owner's key, which every state saved has to verify under.
    key: AnyPublicKey,
    /// The repo, once there is one in the folder.
    repo: Option<Repo>,
    /// Whether what the folder held at the start was read and taken. A
    /// copy that was not is replaced by the next state verified,
    /// whatever rev it claims for itself.
    thawed: bool,
}

impl Run {
    async fn forever(mut self, pace: Pace) {
        let mut wait = pace.first;
        self.thaw().await;
        loop {
            let ended = match self.catch_up(pace.patience).await {
                Ok(()) => self.stream(pace.check).await,
                Err(why) => Ended::Failed(why),
            };
            match ended {
                Ended::Progressed(why) => {
                    self.tell(Some(why)).await;
                    wait = pace.first;
                    tokio::time::sleep(wait).await;
                    wait = wait.saturating_mul(2).min(pace.most);
                }
                Ended::Failed(why) => {
                    self.tell(Some(why)).await;
                    tokio::time::sleep(wait).await;
                    wait = wait.saturating_mul(2).min(pace.most);
                }
            }
        }
    }

    /// Fetch the producer's whole repo, verify it, hold it, and open the
    /// stream from where it leaves off. No one answer is waited on for
    /// longer than `patience`.
    async fn catch_up(&mut self, patience: Duration) -> Result<(), String> {
        self.source.close().await;
        let fetched = within(patience, self.source.checkpoint(&self.did), "its repo")
            .await?
            .map_err(|error| error.to_string())?
            .ok_or("there is no way to fetch the repo from here")?;
        // without it the stream could only be joined where it is now, and
        // whatever was written since the fetch would be missed unnoticed
        let seq = fetched
            .seq
            .ok_or("the peer did not say where its repo is in its stream")?;
        {
            let mut mirror = self.mirror.write().await;
            mirror
                .load_checkpoint(&fetched.car)
                .await
                .map_err(|error| error.to_string())?;
            mirror.resume_from(seq);
        }
        self.freeze(&fetched.car).await;
        self.source.advance(seq);
        within(patience, self.source.open(), "its stream")
            .await?
            .map_err(|error| error.to_string())?;
        self.tell(None).await;
        Ok(())
    }

    /// Take frames in until one cannot be. While none comes, what the
    /// source says of the link is looked at every `look`.
    async fn stream(&mut self, look: Duration) -> Ended {
        let mut frames = 0;
        let ended = |why: String, frames: usize| match frames {
            0 => Ended::Failed(why),
            _ => Ended::Progressed(why),
        };
        let health = self.source.health();
        loop {
            // the wait for a frame is never dropped: one that was on
            // its way when the watch looked is still taken in
            let mut next = self.source.next();
            let came = loop {
                if let Ok(came) = tokio::time::timeout(look, &mut next).await {
                    break came;
                }
                let down = match health.as_ref().map(HealthWatch::get) {
                    // one count is the source doubting a link that went
                    // quiet, or a drop it has not yet tried to mend; a
                    // second is a try to reach the peer that failed
                    Some(Health::Lost {
                        attempts, reason, ..
                    }) if attempts > 1 => {
                        Some(format!("the stream from the peer is down: {reason}"))
                    }
                    Some(Health::Connected { .. }) => None,
                    _ => continue,
                };
                let trouble = down
                    .or_else(|| self.unkept.clone())
                    .or_else(|| self.uncopied.clone());
                self.say.send_if_modified(|following| {
                    let changed = following.trouble != trouble;
                    following.trouble = trouble;
                    changed
                });
            };
            drop(next);
            let frame = match came {
                Ok(Some(frame)) => frame,
                Ok(None) => return ended("the peer ended its stream".to_owned(), frames),
                Err(error) => return ended(error.to_string(), frames),
            };
            let changed = {
                let mut mirror = self.mirror.write().await;
                let before = mirror.rev().map(str::to_owned);
                if let Err(error) = mirror.handle_frame(&frame).await {
                    return ended(error.to_string(), frames);
                }
                if mirror.resync_target().is_some() {
                    let why = "the peer announced a state that has to be fetched";
                    return ended(why.to_owned(), frames);
                }
                if let Some(seq) = mirror.seq() {
                    self.source.advance(seq);
                }
                mirror.rev() != before.as_deref()
            };
            frames += 1;
            if changed && self.copy.is_some() {
                // bound first: the copy is not held to be read while the
                // save waits to write to it
                let whole = self.mirror.read().await.export_car();
                match whole {
                    Ok(Some(car)) => self.freeze(&car).await,
                    Ok(None) => {}
                    Err(error) => {
                        self.uncopied = Some(format!("the copy could not be saved: {error}"));
                    }
                }
            }
            self.tell(None).await;
        }
    }

    /// Hold the copy kept on disk, if there is one, before the producer
    /// has been reached. It is verified against the owner's key again,
    /// and refused if it is older than the place kept.
    async fn thaw(&mut self) {
        let Some(copy) = self.copy.as_mut() else {
            return;
        };
        let folder = copy.folder.display();
        match Repo::open(&self.did, None, copy.storage.clone()).await {
            // nothing was kept yet
            Err(RepoError::NoHead(_)) => {}
            Err(error) => {
                self.uncopied = Some(format!("the copy kept in {folder} cannot be read: {error}"));
            }
            Ok(repo) => {
                let taken = match repo.export_car() {
                    Ok(car) => {
                        let mut mirror = self.mirror.write().await;
                        let taken = mirror.load_checkpoint(&car).await;
                        taken.map_err(|error| error.to_string())
                    }
                    Err(error) => Err(error.to_string()),
                };
                copy.thawed = taken.is_ok();
                if let Err(why) = taken {
                    self.uncopied = Some(format!("the copy kept in {folder} was not taken: {why}"));
                }
                copy.repo = Some(repo);
            }
        }
        self.tell(None).await;
    }

    /// Save the state just verified, given as the whole repo, as the
    /// copy on disk.
    async fn freeze(&mut self, car: &[u8]) {
        let Some(copy) = self.copy.as_mut() else {
            return;
        };
        let saved = match copy.repo.as_mut() {
            None => {
                let made = Repo::from_car(&self.did, car, &copy.key, copy.storage.clone()).await;
                made.map(|repo| copy.repo = Some(repo))
            }
            Some(repo) => {
                let held = repo.rev().to_owned();
                // a copy the watch could not take is not one to hold
                // the next to: the state to save was verified against
                // the place kept, and replaces it
                let import = Import {
                    verify_key: Some(&copy.key),
                    newer_than: copy.thawed.then_some(held.as_str()),
                    ..Import::default()
                };
                match repo.import_car(car, import).await {
                    // the copy on disk is this state already
                    Err(RepoError::StaleCheckpoint { rev, .. }) if rev == held => Ok(()),
                    saved => saved,
                }
            }
        };
        copy.thawed |= saved.is_ok();
        self.uncopied = saved.err().map(|error| {
            let folder = copy.folder.display();
            format!("the copy could not be saved in {folder}: {error}")
        });
    }

    /// Save the place and say how the watch is going.
    async fn tell(&mut self, trouble: Option<String>) {
        let held = self.mirror.read().await.status();
        if let (Some(path), Some(held)) = (&self.keep, &held) {
            let place = (held.rev.clone(), held.data.clone());
            if self.kept.as_ref() != Some(&place) {
                match keep(path, held).await {
                    Ok(()) => {
                        self.kept = Some(place);
                        self.unkept = None;
                    }
                    Err(error) => {
                        let path = path.display();
                        self.unkept =
                            Some(format!("the place could not be saved in {path}: {error}"));
                    }
                }
            }
        }
        let trouble = trouble
            .or_else(|| self.unkept.clone())
            .or_else(|| self.uncopied.clone());
        self.say.send_if_modified(|following| {
            let next = Following { held, trouble };
            let changed = *following != next;
            *following = next;
            changed
        });
    }
}

/// The place a watch kept in `path`: none when it kept none yet.
fn kept(path: &Path) -> Result<Option<FollowStatus>, WatchError> {
    let wrong = |reason: String| WatchError::Kept {
        path: path.to_owned(),
        reason,
    };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(wrong(error.to_string())),
    };
    let saved: serde_json::Value =
        serde_json::from_str(&text).map_err(|error| wrong(error.to_string()))?;
    let field = |name: &str| {
        saved
            .get(name)
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| wrong(format!("it has no {name}")))
    };
    let data = Cid::parse(field("data")?).map_err(|error| wrong(error.to_string()))?;
    Ok(Some(FollowStatus::new(field("rev")?, data)))
}

/// Save the place: written beside `path` and moved over it, so a reader
/// finds the old place or the new one and never half of either.
async fn keep(path: &Path, held: &FollowStatus) -> std::io::Result<()> {
    let saved = serde_json::json!({ "rev": held.rev, "data": held.data.to_string() });
    if let Some(folder) = path.parent() {
        tokio::fs::create_dir_all(folder).await?;
    }
    // the whole name with a suffix, never a changed extension: a place
    // kept in `a.new` must not be its own scratch file
    let mut beside = path.as_os_str().to_owned();
    beside.push(".new");
    let beside = PathBuf::from(beside);
    tokio::fs::write(&beside, saved.to_string()).await?;
    tokio::fs::rename(&beside, path).await
}
