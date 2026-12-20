//! A watch of another peer's repo, read through FastATP's own doorman.
//!
//! The producer is a real [`Host`] with real keys. The wire between the
//! two is the one thing stood in for: a source that asks the producer's
//! server directly, arriving from the address a WireGuard tunnel would
//! give it, and that a test can make lose, spoil or end what it carries.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails by panicking"
)]

mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use common::{Wire, reader};
use fastatp::BoxFuture;
use fastatp::authz::MemoryWireGuard;
use fastatp::crypto::{SIGNING_ALGORITHM, Signer};
use fastatp::dagcbor::Value;
use fastatp::repo::Repo;
use fastatp::server::RepoHandle;
use fastatp::source::{Checkpoint, FrameSource, SourceError};
use fastatp::storage::Storage;
use geese::host::{Host, Reader};
use geese::watch::{Following, Pace, Watch, WatchError};

const NOTE: &str = "com.example.note";

fn quick() -> Pace {
    Pace {
        first: Duration::from_millis(5),
        most: Duration::from_millis(40),
        // long enough that no test meets either by accident
        check: Duration::from_secs(30),
        patience: Duration::from_secs(30),
    }
}

/// A producer with one desk and a reader admitted to it.
async fn producer(state: &Path) -> (Host, RepoHandle, Reader) {
    let host = Host::open(state, Arc::new(MemoryWireGuard::new()))
        .await
        .unwrap();
    let desk = host.desk("notes").await.unwrap();
    let reader = reader();
    host.admit("notes", &reader).await.unwrap();
    (host, desk, reader)
}

async fn note(desk: &RepoHandle, rkey: &str, text: &str) {
    let record =
        fastatp::json::to_value(&serde_json::json!({ "$type": NOTE, "text": text })).unwrap();
    desk.put_record(NOTE, rkey, record).await.unwrap();
}

/// The notes the watch holds, as `rkey=text`.
async fn notes(watch: &Watch) -> Vec<String> {
    let copy = watch.read().await;
    copy.entries()
        .keys()
        .filter_map(|path| path.strip_prefix("com.example.note/"))
        .map(|rkey| {
            let record = copy.get_record(NOTE, rkey).unwrap().unwrap();
            let text = record.get("text").and_then(Value::as_str).unwrap();
            format!("{rkey}={text}")
        })
        .collect()
}

/// Wait until the watch has reached the producer, holds exactly
/// `expected` and reports no trouble.
async fn holds(watch: &Watch, expected: &[&str]) {
    let mut changes = watch.changes();
    let arrived = async {
        loop {
            let following = watch.following();
            let current = following.held.is_some() && following.trouble.is_none();
            if current && notes(watch).await == expected {
                return;
            }
            changes.changed().await.unwrap();
        }
    };
    if tokio::time::timeout(Duration::from_secs(10), arrived)
        .await
        .is_err()
    {
        panic!(
            "the watch holds {:?} with {:?}, not {expected:?}",
            notes(watch).await,
            watch.following()
        );
    }
}

/// Wait until the watch reports trouble that mentions `about`, and
/// answer with how it is going then.
async fn troubled(watch: &Watch, about: &str) -> Following {
    let mut changes = watch.changes();
    let found = changes.wait_for(|following| {
        following
            .trouble
            .as_ref()
            .is_some_and(|trouble| trouble.contains(about))
    });
    match tokio::time::timeout(Duration::from_secs(10), found).await {
        Ok(following) => following.unwrap().clone(),
        Err(_) => panic!("no trouble about {about:?}: {:?}", watch.following()),
    }
}

#[tokio::test]
async fn a_watch_holds_what_was_there_and_what_comes() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, reader) = producer(folder.path()).await;
    note(&desk, "a", "before").await;
    let (wire, _) = Wire::new(&host, &reader.wg_public_key, desk.did());

    let watch = Watch::start(desk.did(), wire, None, quick()).unwrap();

    assert_eq!(watch.did(), desk.did());
    holds(&watch, &["a=before"]).await;
    note(&desk, "b", "after").await;
    holds(&watch, &["a=before", "b=after"]).await;
    note(&desk, "a", "changed").await;
    holds(&watch, &["a=changed", "b=after"]).await;
    let following = watch.following();
    assert_eq!(following.held.unwrap().rev, desk.repo().await.rev());
}

#[tokio::test]
async fn a_record_its_owner_deleted_is_gone_from_the_watch() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, reader) = producer(folder.path()).await;
    note(&desk, "a", "kept").await;
    note(&desk, "b", "withdrawn").await;
    let (wire, _) = Wire::new(&host, &reader.wg_public_key, desk.did());
    let watch = Watch::start(desk.did(), wire, None, quick()).unwrap();
    holds(&watch, &["a=kept", "b=withdrawn"]).await;

    desk.delete_record(NOTE, "b").await.unwrap();

    holds(&watch, &["a=kept"]).await;
}

#[tokio::test]
async fn a_lost_frame_is_made_up_from_the_whole_repo() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, reader) = producer(folder.path()).await;
    let (wire, faults) = Wire::new(&host, &reader.wg_public_key, desk.did());
    let watch = Watch::start(desk.did(), wire, None, quick()).unwrap();
    holds(&watch, &[]).await;
    let before = faults.fetches.load(Ordering::SeqCst);

    faults.lose.store(1, Ordering::SeqCst);
    note(&desk, "a", "lost on the way").await;
    note(&desk, "b", "arrived").await;

    holds(&watch, &["a=lost on the way", "b=arrived"]).await;
    assert!(faults.fetches.load(Ordering::SeqCst) > before);
}

#[tokio::test]
async fn bytes_that_are_no_frame_change_nothing_and_are_recovered_from() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, reader) = producer(folder.path()).await;
    note(&desk, "a", "held").await;
    let (wire, faults) = Wire::new(&host, &reader.wg_public_key, desk.did());
    let watch = Watch::start(desk.did(), wire, None, quick()).unwrap();
    holds(&watch, &["a=held"]).await;

    faults.spoil.store(1, Ordering::SeqCst);
    note(&desk, "b", "spoiled on the way").await;

    holds(&watch, &["a=held", "b=spoiled on the way"]).await;
}

#[tokio::test]
async fn a_stream_that_ends_is_opened_again() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, reader) = producer(folder.path()).await;
    let (wire, faults) = Wire::new(&host, &reader.wg_public_key, desk.did());
    let watch = Watch::start(desk.did(), wire, None, quick()).unwrap();
    holds(&watch, &[]).await;

    faults.end.store(3, Ordering::SeqCst);
    note(&desk, "a", "after the end").await;

    holds(&watch, &["a=after the end"]).await;
    assert_eq!(faults.end.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_peer_not_admitted_holds_nothing_and_says_why_until_it_is() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, _) = producer(folder.path()).await;
    note(&desk, "a", "for readers").await;
    let late = reader();
    let (wire, _) = Wire::new(&host, &late.wg_public_key, desk.did());
    let watch = Watch::start(desk.did(), wire, None, quick()).unwrap();

    let following = troubled(&watch, "404").await;
    assert_eq!(following.held, None);
    assert!(notes(&watch).await.is_empty());

    // nothing is restarted: the watch finds out by trying again
    host.admit("notes", &late).await.unwrap();
    holds(&watch, &["a=for readers"]).await;
}

#[tokio::test]
async fn a_reader_evicted_stops_seeing_and_keeps_what_it_verified() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, reader) = producer(folder.path()).await;
    note(&desk, "a", "seen").await;
    let (wire, faults) = Wire::new(&host, &reader.wg_public_key, desk.did());
    let watch = Watch::start(desk.did(), wire, None, quick()).unwrap();
    holds(&watch, &["a=seen"]).await;

    host.evict("notes", &reader.did).await.unwrap();
    // its tunnel is gone with its last desk, and the stream with it
    faults.end.store(1, Ordering::SeqCst);
    note(&desk, "b", "after eviction").await;

    let following = troubled(&watch, "404").await;
    assert!(following.held.is_some());
    assert_eq!(notes(&watch).await, ["a=seen"]);
}

#[tokio::test]
async fn a_stream_open_at_eviction_ends_though_the_tunnel_stands() {
    // the reader's tunnel stays, for the other desk that still admits
    // its key: what ends the stream is the record that is gone
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, reader) = producer(folder.path()).await;
    host.desk("other").await.unwrap();
    host.admit("other", &reader).await.unwrap();
    let (wire, _) = Wire::new(&host, &reader.wg_public_key, desk.did());
    let watch = Watch::start(desk.did(), wire, None, quick()).unwrap();
    holds(&watch, &[]).await;

    host.evict("notes", &reader.did).await.unwrap();
    note(&desk, "a", "written after eviction").await;

    troubled(&watch, "404").await;
    assert!(notes(&watch).await.is_empty());
}

#[tokio::test]
async fn a_repo_signed_by_another_key_is_never_held() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, reader) = producer(folder.path()).await;
    note(&desk, "a", "another peer's").await;
    let claimed = Signer::generate(SIGNING_ALGORITHM).did_key();
    // a wire that answers for the DID asked with another repo's bytes
    let (wire, _) = Wire::new(&host, &reader.wg_public_key, desk.did());
    let lying = Lying(wire, desk.did().to_owned());

    let watch = Watch::start(&claimed, lying, None, quick()).unwrap();

    let following = troubled(&watch, "commit is for").await;
    assert_eq!(following.held, None);
    assert!(notes(&watch).await.is_empty());
}

/// A wire that serves one repo whatever DID it is asked for.
struct Lying(Wire, String);

impl FrameSource for Lying {
    fn open(&mut self) -> BoxFuture<'_, Result<(), SourceError>> {
        self.0.open()
    }
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, SourceError>> {
        self.0.next()
    }
    fn advance(&mut self, cursor: i64) {
        self.0.advance(cursor);
    }
    fn checkpoint<'a>(
        &'a mut self,
        _: &'a str,
    ) -> BoxFuture<'a, Result<Option<Checkpoint>, SourceError>> {
        self.0.checkpoint(&self.1)
    }
    fn close(&mut self) -> BoxFuture<'_, ()> {
        self.0.close()
    }
}

#[tokio::test]
async fn a_watch_started_again_takes_nothing_older_than_it_held() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, reader) = producer(folder.path()).await;
    let place = folder.path().join("follows").join("notes.json");
    note(&desk, "a", "approved").await;

    // the first watch sees the record, then sees it deleted
    let (wire, faults) = Wire::new(&host, &reader.wg_public_key, desk.did());
    let watch = Watch::start(desk.did(), wire, Some(place.clone()), quick()).unwrap();
    holds(&watch, &["a=approved"]).await;
    let old = faults.old.lock().unwrap().clone().unwrap();
    desk.delete_record(NOTE, "a").await.unwrap();
    holds(&watch, &[]).await;
    drop(watch);

    // the second is shown the old repo, validly signed, record and all
    let (wire, faults) = Wire::new(&host, &reader.wg_public_key, desk.did());
    *faults.old.lock().unwrap() = Some(old);
    faults.stale.store(2, Ordering::SeqCst);
    let watch = Watch::start(desk.did(), wire, Some(place), quick()).unwrap();

    let following = troubled(&watch, "not newer than").await;
    assert_eq!(following.held, None);
    assert!(notes(&watch).await.is_empty());
    // and the current one, when it comes, is taken
    holds(&watch, &[]).await;
    assert!(watch.following().held.is_some());
}

#[tokio::test]
async fn without_a_place_kept_the_first_state_shown_is_taken() {
    // what the test above would be without the file: the reason to keep it
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, reader) = producer(folder.path()).await;
    note(&desk, "a", "approved").await;
    let (wire, faults) = Wire::new(&host, &reader.wg_public_key, desk.did());
    let watch = Watch::start(desk.did(), wire, None, quick()).unwrap();
    holds(&watch, &["a=approved"]).await;
    let old = faults.old.lock().unwrap().clone().unwrap();
    desk.delete_record(NOTE, "a").await.unwrap();
    holds(&watch, &[]).await;
    drop(watch);

    let (wire, faults) = Wire::new(&host, &reader.wg_public_key, desk.did());
    *faults.old.lock().unwrap() = Some(old);
    faults.stale.store(1, Ordering::SeqCst);
    faults.end.store(usize::MAX, Ordering::SeqCst);
    let watch = Watch::start(desk.did(), wire, None, quick()).unwrap();

    let mut changes = watch.changes();
    changes
        .wait_for(|following| following.held.is_some())
        .await
        .unwrap();
    assert_eq!(notes(&watch).await, ["a=approved"]);
}

#[tokio::test]
async fn a_place_that_cannot_be_read_stops_the_watch_from_starting() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, reader) = producer(folder.path()).await;
    let start = |place: &Path| {
        let (wire, _) = Wire::new(&host, &reader.wg_public_key, desk.did());
        Watch::start(desk.did(), wire, Some(place.to_owned()), quick())
    };

    for (name, text) in [
        ("torn.json", "{\"rev\": \"3l"),
        ("no-rev.json", "{\"data\": \"bafy\"}"),
        ("no-data.json", "{\"rev\": \"3lxyz\"}"),
        (
            "bad-data.json",
            "{\"rev\": \"3lxyz\", \"data\": \"not a cid\"}",
        ),
    ] {
        let place = folder.path().join(name);
        std::fs::write(&place, text).unwrap();
        let refused = start(&place).unwrap_err();
        assert!(matches!(refused, WatchError::Kept { .. }), "{name}");
        assert!(refused.to_string().contains(name));
    }
    // a folder where the file should be is not "nothing kept yet"
    assert!(matches!(
        start(folder.path()).unwrap_err(),
        WatchError::Kept { .. }
    ));
}

#[tokio::test]
async fn a_place_that_cannot_be_saved_is_trouble_and_the_watch_goes_on() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, reader) = producer(folder.path()).await;
    note(&desk, "a", "seen").await;
    // a folder that may be read and not written
    let locked = folder.path().join("follows");
    std::fs::create_dir(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
    let place = locked.join("notes.json");
    let (wire, _) = Wire::new(&host, &reader.wg_public_key, desk.did());

    let watch = Watch::start(desk.did(), wire, Some(place), quick()).unwrap();

    troubled(&watch, "could not be saved").await;
    let mut changes = watch.changes();
    changes
        .wait_for(|following| following.held.is_some())
        .await
        .unwrap();
    assert_eq!(notes(&watch).await, ["a=seen"]);
}

/// Wait until the frozen copy kept in `folder` is the repo as `desk`
/// has it now.
async fn frozen_as(folder: &Path, desk: &RepoHandle) {
    let rev = desk.repo().await.rev().to_owned();
    let saved = async {
        loop {
            let storage = Storage::sqlite(folder).unwrap();
            if let Ok(copy) = Repo::open(desk.did(), None, storage).await {
                // it is a repo this peer has no pen for
                assert!(copy.frozen());
                if copy.rev() == rev {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    if tokio::time::timeout(Duration::from_secs(10), saved)
        .await
        .is_err()
    {
        panic!("the copy in {} never reached {rev}", folder.display());
    }
}

#[tokio::test]
async fn a_frozen_copy_is_held_again_with_the_producer_out_of_reach() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, reader) = producer(folder.path()).await;
    note(&desk, "a", "there at the start").await;
    let kept = folder.path().join("kept");
    let (wire, faults) = Wire::new(&host, &reader.wg_public_key, desk.did());
    let watch = Watch::start_frozen(desk.did(), wire, &kept, quick()).unwrap();
    holds(&watch, &["a=there at the start"]).await;
    frozen_as(&kept, &desk).await;
    let before = faults.fetches.load(Ordering::SeqCst);

    // a change that comes down the stream is saved too, from what the
    // watch holds: the producer is not asked again
    note(&desk, "b", "came later").await;
    holds(&watch, &["a=there at the start", "b=came later"]).await;
    frozen_as(&kept, &desk).await;
    assert_eq!(faults.fetches.load(Ordering::SeqCst), before);
    drop(watch);

    // started again, and the producer answers nothing
    let (wire, faults) = Wire::new(&host, &reader.wg_public_key, desk.did());
    faults.unanswered.store(true, Ordering::SeqCst);
    let watch = Watch::start_frozen(desk.did(), wire, &kept, quick()).unwrap();

    holds(&watch, &["a=there at the start", "b=came later"]).await;
    let held = watch.following().held.unwrap();
    assert_eq!(held.rev, desk.repo().await.rev());
}

#[tokio::test]
async fn a_frozen_copy_older_than_the_place_kept_is_not_held() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, reader) = producer(folder.path()).await;
    note(&desk, "a", "allowed").await;
    let kept = folder.path().join("kept");
    let (wire, _) = Wire::new(&host, &reader.wg_public_key, desk.did());
    let watch = Watch::start_frozen(desk.did(), wire, &kept, quick()).unwrap();
    holds(&watch, &["a=allowed"]).await;
    frozen_as(&kept, &desk).await;
    drop(watch);
    // what a save the disk refused leaves: a later state was verified
    // and its place kept, and the copy was not saved
    desk.delete_record(NOTE, "a").await.unwrap();
    let (wire, _) = Wire::new(&host, &reader.wg_public_key, desk.did());
    let place = Some(kept.join("place"));
    let watch = Watch::start(desk.did(), wire, place, quick()).unwrap();
    holds(&watch, &[]).await;
    drop(watch);

    let (wire, faults) = Wire::new(&host, &reader.wg_public_key, desk.did());
    faults.unanswered.store(true, Ordering::SeqCst);
    let watch = Watch::start_frozen(desk.did(), wire, &kept, quick()).unwrap();

    // the older copy, in which the record was still there, is refused
    let following = troubled(&watch, "was not taken").await;
    assert_eq!(following.held, None);
    assert!(notes(&watch).await.is_empty());
    drop(watch);

    // and the trouble is over once the producer is reached
    let (wire, _) = Wire::new(&host, &reader.wg_public_key, desk.did());
    let watch = Watch::start_frozen(desk.did(), wire, &kept, quick()).unwrap();
    holds(&watch, &[]).await;
    frozen_as(&kept, &desk).await;
}

#[tokio::test]
async fn a_folder_that_cannot_keep_a_copy_stops_the_watch_from_starting() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, reader) = producer(folder.path()).await;
    let in_the_way = folder.path().join("kept");
    std::fs::write(&in_the_way, "a file").unwrap();

    let (wire, _) = Wire::new(&host, &reader.wg_public_key, desk.did());
    let refused = Watch::start_frozen(desk.did(), wire, &in_the_way, quick()).unwrap_err();
    assert!(matches!(&refused, WatchError::Copy { path, .. } if *path == in_the_way));
    assert!(refused.to_string().contains("cannot be opened"));

    let (wire, _) = Wire::new(&host, &reader.wg_public_key, desk.did());
    let kept = folder.path().join("elsewhere");
    let refused = Watch::start_frozen("did:web:example.com", wire, &kept, quick()).unwrap_err();
    assert!(matches!(refused, WatchError::NotAKey(_)));
    let (wire, _) = Wire::new(&host, &reader.wg_public_key, desk.did());
    let unkeepable = Pace {
        check: Duration::ZERO,
        ..quick()
    };
    let refused = Watch::start_frozen(desk.did(), wire, &kept, unkeepable).unwrap_err();
    assert!(matches!(refused, WatchError::Pace(_)));
    // and nothing was made on disk for a watch that did not start
    assert!(!kept.exists());
}

#[tokio::test]
async fn only_a_repo_named_by_a_key_is_watched() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, reader) = producer(folder.path()).await;
    let (wire, _) = Wire::new(&host, &reader.wg_public_key, desk.did());

    let refused = Watch::start("did:web:example.com", wire, None, quick()).unwrap_err();
    assert!(matches!(refused, WatchError::NotAKey(did) if did == "did:web:example.com"));

    // a did:key in name only is not one either
    for not_a_key in ["did:key:", "did:key:zNotAKey"] {
        let (wire, _) = Wire::new(&host, &reader.wg_public_key, desk.did());
        let refused = Watch::start(not_a_key, wire, None, quick()).unwrap_err();
        assert!(matches!(refused, WatchError::NotAKey(_)), "{not_a_key}");
    }
}

#[tokio::test]
async fn a_pace_that_would_never_pause_or_outruns_its_own_limit_is_refused() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, reader) = producer(folder.path()).await;
    let second = Duration::from_secs(1);

    let steady = Pace {
        first: second,
        most: second,
        check: second,
        patience: second,
    };

    for unkeepable in [
        Pace {
            first: Duration::ZERO,
            ..steady
        },
        Pace {
            first: second * 2,
            ..steady
        },
        Pace {
            check: Duration::ZERO,
            ..steady
        },
        Pace {
            patience: Duration::ZERO,
            ..steady
        },
    ] {
        let (wire, _) = Wire::new(&host, &reader.wg_public_key, desk.did());
        let refused = Watch::start(desk.did(), wire, None, unkeepable).unwrap_err();
        assert!(matches!(refused, WatchError::Pace(_)));
        assert!(refused.to_string().contains("pace"));
    }
    // the same wait every time is a pace
    let (wire, _) = Wire::new(&host, &reader.wg_public_key, desk.did());
    assert!(Watch::start(desk.did(), wire, None, steady).is_ok());
}

#[tokio::test]
async fn a_place_whose_name_ends_in_new_is_not_its_own_scratch_file() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, reader) = producer(folder.path()).await;
    note(&desk, "a", "seen").await;
    let place = folder.path().join("notes.new");
    let (wire, _) = Wire::new(&host, &reader.wg_public_key, desk.did());
    let watch = Watch::start(desk.did(), wire, Some(place.clone()), quick()).unwrap();
    holds(&watch, &["a=seen"]).await;
    drop(watch);

    // what was kept reads back, and nothing was left beside it
    let (wire, _) = Wire::new(&host, &reader.wg_public_key, desk.did());
    let watch = Watch::start(desk.did(), wire, Some(place), quick()).unwrap();
    holds(&watch, &["a=seen"]).await;
    assert!(!folder.path().join("notes.new.new").exists());
}

#[tokio::test]
async fn a_wire_that_cannot_fetch_or_place_a_repo_is_trouble() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, reader) = producer(folder.path()).await;

    let (wire, _) = Wire::new(&host, &reader.wg_public_key, desk.did());
    let watch = Watch::start(desk.did(), Blind(wire, None), None, quick()).unwrap();
    troubled(&watch, "no way to fetch").await;

    let (wire, _) = Wire::new(&host, &reader.wg_public_key, desk.did());
    let car = desk.repo().await.export_car().unwrap();
    let unplaced = Some(Checkpoint::new(car));
    let watch = Watch::start(desk.did(), Blind(wire, unplaced), None, quick()).unwrap();
    let following = troubled(&watch, "where its repo is").await;
    assert_eq!(following.held, None);
}

/// A wire whose fetch answers with what it was given.
struct Blind(Wire, Option<Checkpoint>);

impl FrameSource for Blind {
    fn open(&mut self) -> BoxFuture<'_, Result<(), SourceError>> {
        self.0.open()
    }
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, SourceError>> {
        self.0.next()
    }
    fn checkpoint<'a>(
        &'a mut self,
        _: &'a str,
    ) -> BoxFuture<'a, Result<Option<Checkpoint>, SourceError>> {
        let answer = self.1.clone();
        Box::pin(async move { Ok(answer) })
    }
    fn close(&mut self) -> BoxFuture<'_, ()> {
        self.0.close()
    }
}

/// A pace that looks at the link often.
fn watchful() -> Pace {
    Pace {
        check: Duration::from_millis(200),
        ..quick()
    }
}

#[tokio::test]
async fn a_quiet_repo_is_not_fetched_again() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, reader) = producer(folder.path()).await;
    note(&desk, "a", "all there is").await;
    let (wire, faults) = Wire::new(&host, &reader.wg_public_key, desk.did());
    faults.health.connected();
    let watch = Watch::start(desk.did(), wire, None, watchful()).unwrap();
    holds(&watch, &["a=all there is"]).await;
    let before = faults.fetches.load(Ordering::SeqCst);

    let mut changes = watch.changes();
    changes.mark_unchanged();
    tokio::time::sleep(Duration::from_millis(1100)).await;

    // it looked at the link, more than once, and asked for nothing
    assert_eq!(faults.fetches.load(Ordering::SeqCst), before);
    assert!(!changes.has_changed().unwrap());
    assert_eq!(watch.following().trouble, None);
    note(&desk, "b", "and then more").await;
    holds(&watch, &["a=all there is", "b=and then more"]).await;
}

#[tokio::test]
async fn a_link_its_source_says_is_lost_is_trouble_until_it_is_back() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, reader) = producer(folder.path()).await;
    note(&desk, "a", "seen").await;
    let (wire, faults) = Wire::new(&host, &reader.wg_public_key, desk.did());
    let watch = Watch::start(desk.did(), wire, None, watchful()).unwrap();
    holds(&watch, &["a=seen"]).await;
    let before = faults.fetches.load(Ordering::SeqCst);

    // a link the source only doubts is not trouble yet
    faults.health.failed("no frame in 300s");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(watch.following().trouble, None);
    // no record comes to give it away: the source tried, and failed
    faults.health.failed("no route to the peer");
    let following = troubled(&watch, "the stream from the peer is down: no route").await;
    assert!(following.held.is_some());
    assert_eq!(notes(&watch).await, ["a=seen"]);

    // the wait for a frame went on under it: nothing is asked for again
    faults.health.connected();
    note(&desk, "b", "written while it was down").await;
    holds(&watch, &["a=seen", "b=written while it was down"]).await;
    assert_eq!(watch.following().trouble, None);
    assert_eq!(faults.fetches.load(Ordering::SeqCst), before);
}

#[tokio::test]
async fn a_peer_that_never_answers_is_trouble_and_not_a_wait_for_ever() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, reader) = producer(folder.path()).await;
    let (wire, faults) = Wire::new(&host, &reader.wg_public_key, desk.did());
    faults.unanswered.store(true, Ordering::SeqCst);
    let impatient = Pace {
        patience: Duration::from_millis(50),
        ..quick()
    };

    let watch = Watch::start(desk.did(), wire, None, impatient).unwrap();

    let following = troubled(&watch, "did not answer for its repo").await;
    assert_eq!(following.held, None);
    // and when it answers again the watch is there
    faults.unanswered.store(false, Ordering::SeqCst);
    holds(&watch, &[]).await;
}
