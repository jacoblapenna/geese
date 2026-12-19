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
    /// The pace would have the watch retry without a pause, or wait
    /// longer at first than it ever may.
    #[error(
        "a watch cannot retry at this pace: the first wait ({:?}) has to be more than nothing \
         and no more than the longest ({:?})", .0.first, .0.most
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
}

impl Default for Pace {
    fn default() -> Self {
        Pace {
            first: Duration::from_secs(1),
            most: Duration::from_secs(60),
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
        if pace.first.is_zero() || pace.first > pace.most {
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
            let (why, progressed) = match self.catch_up().await {
                Ok(()) => {
                    let (why, frames) = self.stream().await;
                    (why, frames > 0)
                }
                Err(why) => (why, false),
            };
            self.tell(Some(why)).await;
            if progressed {
                wait = pace.first;
            }
            tokio::time::sleep(wait).await;
            wait = wait.saturating_mul(2).min(pace.most);
        }
    }

    /// Fetch the producer's whole repo, verify it, hold it, and open the
    /// stream from where it leaves off.
    async fn catch_up(&mut self) -> Result<(), String> {
        self.source.close().await;
        let fetched = self
            .source
            .checkpoint(&self.did)
            .await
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
        self.source
            .open()
            .await
            .map_err(|error| error.to_string())?;
        self.tell(None).await;
        Ok(())
    }

    /// Take frames in until one cannot be. Answers with why it stopped
    /// and how many frames were taken in.
    async fn stream(&mut self) -> (String, usize) {
        let mut frames = 0;
        loop {
            let frame = match self.source.next().await {
                Ok(Some(frame)) => frame,
                Ok(None) => return ("the peer ended its stream".to_owned(), frames),
                Err(error) => return (error.to_string(), frames),
            };
            {
                let mut mirror = self.mirror.write().await;
                if let Err(error) = mirror.handle_frame(&frame).await {
                    return (error.to_string(), frames);
                }
                if mirror.resync_target().is_some() {
                    let why = "the peer announced a state that has to be fetched";
                    return (why.to_owned(), frames);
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
