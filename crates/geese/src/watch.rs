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
//! - **It notices silence.** A quiet repo and a dead link look the same
//!   to whoever is listening. When nothing at all has come for a while
//!   ([`Pace::check`]) the watch fetches the whole repo again, waiting
//!   no longer than [`Pace::patience`] for it. So a producer that is
//!   gone, or that refuses this peer and sends it nothing, becomes
//!   trouble within those two times together, and not at the next
//!   record, which may never come. A stream that keeps delivering is
//!   never doubted: the watch does not find out by itself that it was
//!   evicted while frames still arrive.
//! - **It never goes backwards.** Given a file to keep its place in, a
//!   watch started again refuses any state older than the last one it
//!   held, however validly signed.
//!   A producer restored from an old backup is refused the same way, and
//!   says so as trouble: deleting the file is how its operator says the
//!   older repo is the one to follow.
//!
//! A watch opens no socket. It reads from a
//! [`FrameSource`], which is what knows how
//! to reach the producer.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use fastatp::cid::Cid;
use fastatp::mirror::{FollowStatus, RepoMirror};
use fastatp::resolver::KeyResolver;
use fastatp::source::FrameSource;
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
}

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
    /// The longest the watch hears nothing before it asks the producer
    /// for its whole repo again. A quiet repo and a dead link look the
    /// same from here, and asking is how the watch tells them apart.
    /// Never zero.
    pub check: Duration,
    /// The longest the watch waits on one answer: the whole repo, or
    /// the stream opening. It has to cover fetching the largest repo
    /// watched over the slowest link. Never zero.
    pub patience: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Pace {
            first: Duration::from_secs(1),
            most: Duration::from_secs(60),
            check: Duration::from_secs(300),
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
        if !identity::is_key(did) {
            return Err(WatchError::NotAKey(did.to_owned()));
        }
        let unpaused = pace.first.is_zero() || pace.check.is_zero() || pace.patience.is_zero();
        if unpaused || pace.first > pace.most {
            return Err(WatchError::Pace(pace));
        }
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
            source: Box::new(source),
            mirror: mirror.clone(),
            say,
            keep,
            kept: None,
            unkept: None,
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
    /// Nothing came for long enough that it is time to ask again.
    Quiet,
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
}

impl Run {
    async fn forever(mut self, pace: Pace) {
        let mut wait = pace.first;
        loop {
            let ended = match self.catch_up(pace.patience).await {
                Ok(()) => self.stream(pace.check).await,
                Err(why) => Ended::Failed(why),
            };
            match ended {
                // nothing is wrong: it is time to look again
                Ended::Quiet => wait = pace.first,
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
        self.source.advance(seq);
        within(patience, self.source.open(), "its stream")
            .await?
            .map_err(|error| error.to_string())?;
        self.tell(None).await;
        Ok(())
    }

    /// Take frames in until one cannot be, or until nothing has come for
    /// `quiet`.
    async fn stream(&mut self, quiet: Duration) -> Ended {
        let mut frames = 0;
        let ended = |why: String, frames: usize| match frames {
            0 => Ended::Failed(why),
            _ => Ended::Progressed(why),
        };
        loop {
            let frame = match tokio::time::timeout(quiet, self.source.next()).await {
                // whatever was in flight is had again from the whole repo
                Err(_) => return Ended::Quiet,
                Ok(Ok(Some(frame))) => frame,
                Ok(Ok(None)) => return ended("the peer ended its stream".to_owned(), frames),
                Ok(Err(error)) => return ended(error.to_string(), frames),
            };
            {
                let mut mirror = self.mirror.write().await;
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
            }
            frames += 1;
            self.tell(None).await;
        }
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
        let trouble = trouble.or_else(|| self.unkept.clone());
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
