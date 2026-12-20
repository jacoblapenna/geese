//! The archive: proofs kept as they are read, and believed only after
//! they are checked again.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails by panicking"
)]

mod common;
mod world;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::Wire;
use fastatp::authz::MemoryWireGuard;
use fastatp::crypto::{SIGNING_ALGORITHM, Signer};
use fastatp::dagcbor::Value;
use fastatp::repo::Repo;
use fastatp::source::{FrameSource, Health};
use fastatp::storage::Storage;
use geese::archive::{Archive, ArchiveError};
use geese::host::Host;
use geese::watch::Watch;
use serde_json::json;
use world::{quick, wait_for};

const NOTE: &str = "com.example.note";

fn note(text: &str) -> Value {
    fastatp::json::to_value(&json!({ "$type": NOTE, "text": text })).unwrap()
}

async fn repo() -> Repo {
    let signer = Signer::generate(SIGNING_ALGORITHM);
    let did = signer.did_key();
    Repo::create(did, signer, Storage::memory()).await.unwrap()
}

fn files(folder: &Path) -> Vec<PathBuf> {
    fn walk(folder: &Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, found);
            } else {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    walk(folder, &mut found);
    found.sort();
    found
}

#[tokio::test]
async fn a_proof_is_kept_once_under_the_address_and_hash_it_proves() {
    let folder = tempfile::tempdir().unwrap();
    let archive = Archive::open(&folder.path().join("kept")).unwrap();
    assert!(format!("{archive:?}").contains("kept"));
    let mut repo = repo().await;
    repo.put_record(NOTE, "first", note("honk")).await.unwrap();
    let proof = repo.prove(NOTE, "first").unwrap();
    let path = format!("{NOTE}/first");

    assert!(archive.keep(&proof, repo.did(), &path).await.unwrap());
    assert!(archive.keep(&proof, repo.did(), &path).await.unwrap());

    let kept = files(folder.path());
    assert_eq!(kept.len(), 1);
    let filed = kept[0].strip_prefix(folder.path().join("kept")).unwrap();
    let cid = repo.list_records(NOTE)[0].1.to_string();
    let expected = Path::new(repo.did()).join(NOTE).join("first");
    assert_eq!(filed, expected.join(format!("{cid}.car")));
    assert_eq!(std::fs::read(&kept[0]).unwrap(), proof);
    assert_eq!(archive.records().await.unwrap().len(), 1);
    let usage = archive.usage().await.unwrap();
    assert_eq!(usage, [(repo.did().to_owned(), proof.len() as u64)]);
}

#[tokio::test]
async fn a_proof_that_does_not_hold_is_not_kept() {
    let folder = tempfile::tempdir().unwrap();
    let archive = Archive::open(folder.path()).unwrap();
    let mut repo = repo().await;
    let other = repo.did().replace("did:key:", "did:web:");
    let stranger = Signer::generate(SIGNING_ALGORITHM).did_key();
    repo.put_record(NOTE, "first", note("honk")).await.unwrap();
    let proof = repo.prove(NOTE, "first").unwrap();
    let path = format!("{NOTE}/first");

    // signed by someone else, about another record, or no proof at all
    assert!(!archive.keep(&proof, &stranger, &path).await.unwrap());
    assert!(!archive.keep(&proof, &other, &path).await.unwrap());
    let elsewhere = format!("{NOTE}/second");
    assert!(!archive.keep(&proof, repo.did(), &elsewhere).await.unwrap());
    assert!(!archive.keep(b"honk", repo.did(), &path).await.unwrap());

    assert_eq!(archive.unproved(), 4);
    assert!(files(folder.path()).is_empty());
    assert!(archive.records().await.unwrap().is_empty());
}

#[tokio::test]
async fn every_version_of_a_record_is_kept_and_a_deleted_one_stays() {
    let folder = tempfile::tempdir().unwrap();
    let archive = Archive::open(folder.path()).unwrap();
    let mut repo = repo().await;
    let path = format!("{NOTE}/latest");
    for text in ["one", "two"] {
        repo.put_record(NOTE, "latest", note(text)).await.unwrap();
        let proof = repo.prove(NOTE, "latest").unwrap();
        assert!(archive.keep(&proof, repo.did(), &path).await.unwrap());
    }
    repo.delete_record(NOTE, "latest").await.unwrap();

    assert_eq!(files(folder.path()).len(), 2);
    assert_eq!(archive.records().await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_whole_repo_is_archived_a_record_at_a_time_and_only_what_is_new() {
    let folder = tempfile::tempdir().unwrap();
    let archive = Archive::open(folder.path()).unwrap();
    let mut repo = repo().await;
    for (rkey, text) in [("a", "one"), ("b", "two"), ("c", "three")] {
        repo.put_record(NOTE, rkey, note(text)).await.unwrap();
    }
    let car = repo.export_car().unwrap();

    archive.checkpoint(repo.did(), &car).await.unwrap();

    let kept = files(folder.path());
    assert_eq!(kept.len(), 3);
    // each file is a proof of one record, not the repo over again
    assert!(
        kept.iter()
            .all(|file| std::fs::read(file).unwrap().len() < car.len())
    );
    let written: Vec<_> = kept
        .iter()
        .map(|f| f.metadata().unwrap().modified().unwrap())
        .collect();

    repo.put_record(NOTE, "d", note("four")).await.unwrap();
    let car = repo.export_car().unwrap();
    archive.checkpoint(repo.did(), &car).await.unwrap();
    archive.checkpoint(repo.did(), &car).await.unwrap();

    assert_eq!(files(folder.path()).len(), 4);
    let after = kept
        .iter()
        .map(|f| f.metadata().unwrap().modified().unwrap());
    assert_eq!(after.collect::<Vec<_>>(), written);
    assert_eq!(archive.records().await.unwrap().len(), 4);

    // a repo that is not the one named, or no repo, proves nothing
    let stranger = Signer::generate(SIGNING_ALGORITHM).did_key();
    archive.checkpoint(&stranger, &car).await.unwrap();
    archive.checkpoint(repo.did(), b"honk").await.unwrap();
    archive
        .checkpoint("did:web:example.com", &car)
        .await
        .unwrap();
    assert_eq!(files(folder.path()).len(), 4);
}

/// A host with a desk, and a reader admitted to it.
async fn hosted(folder: &Path) -> (Host, fastatp::server::RepoHandle, String) {
    let interface = Arc::new(MemoryWireGuard::new());
    let host = Host::open(&folder.join("host"), interface).await.unwrap();
    let desk = host.desk("notes").await.unwrap();
    let reader = common::reader();
    host.admit("notes", &reader).await.unwrap();
    (host, desk, reader.wg_public_key)
}

#[tokio::test]
async fn a_source_read_through_the_archive_still_says_how_its_link_is() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, key) = hosted(folder.path()).await;
    let archive = Archive::open(&folder.path().join("archive")).unwrap();
    let (wire, faults) = Wire::new(&host, &key, desk.did());
    let witness = archive.witness(desk.did(), wire);

    faults.health.failed("gone");

    let said = witness.health().unwrap().get();
    assert!(matches!(said, Health::Lost { reason, .. } if reason == "gone"));
}

#[tokio::test]
async fn what_a_watch_reads_is_archived_before_it_is_shown_and_outlives_deletion() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, key) = hosted(folder.path()).await;
    let archive = Archive::open(&folder.path().join("archive")).unwrap();
    desk.put_record(NOTE, "before", note("already there"))
        .await
        .unwrap();
    let (wire, _) = Wire::new(&host, &key, desk.did());
    let watch = Watch::start(desk.did(), archive.witness(desk.did(), wire), None, quick());
    let watch = watch.unwrap();

    // read whole at the start, then a commit at a time
    wait_for("the first read", async || {
        watch.read().await.rev().map(|_| ())
    })
    .await;
    // the note, and what the host itself keeps in a desk
    let first = archive.records().await.unwrap().len();
    assert_eq!(first, watch.read().await.entries().len());
    for text in ["one", "two"] {
        desk.put_record(NOTE, "latest", note(text)).await.unwrap();
        let now = desk.repo().await.rev().to_owned();
        wait_for("the watch to catch up", async || {
            (watch.read().await.rev() == Some(now.as_str())).then_some(())
        })
        .await;
        // what the watch shows is on disk already
        let held = archive.records().await.unwrap().len();
        assert_eq!(held, first + if text == "one" { 1 } else { 2 });
    }
    desk.delete_record(NOTE, "latest").await.unwrap();
    desk.delete_record(NOTE, "before").await.unwrap();
    let now = desk.repo().await.rev().to_owned();
    wait_for("the watch to see the deletions", async || {
        (watch.read().await.rev() == Some(now.as_str())).then_some(())
    })
    .await;

    assert_eq!(watch.read().await.entries().len(), first - 1);
    assert_eq!(archive.records().await.unwrap().len(), first + 2);
    assert_eq!(archive.unproved(), 0);
}

#[tokio::test]
async fn a_disk_that_refuses_is_trouble_for_the_watch_and_nothing_is_shown() {
    let folder = tempfile::tempdir().unwrap();
    let (host, desk, key) = hosted(folder.path()).await;
    let archive = Archive::open(&folder.path().join("archive")).unwrap();
    desk.put_record(NOTE, "first", note("honk")).await.unwrap();
    // where this repo's proofs would go, something else is in the way
    let blocked = folder.path().join("archive").join(desk.did());
    std::fs::write(&blocked, "not a folder").unwrap();
    let (wire, _) = Wire::new(&host, &key, desk.did());
    let watch = Watch::start(desk.did(), archive.witness(desk.did(), wire), None, quick());
    let watch = watch.unwrap();

    let trouble = wait_for("trouble", async || watch.following().trouble).await;

    assert!(trouble.contains("could not be archived"), "{trouble}");
    assert!(watch.read().await.rev().is_none());

    // the disk mends, and the watch gets there by itself
    std::fs::remove_file(&blocked).unwrap();
    wait_for("the read", async || watch.read().await.rev().map(|_| ())).await;
    let held = watch.read().await.entries().len();
    assert_eq!(archive.records().await.unwrap().len(), held);
}

#[tokio::test]
async fn reading_the_archive_believes_no_file() {
    let folder = tempfile::tempdir().unwrap();
    let archive = Archive::open(folder.path()).unwrap();
    let mut repo = repo().await;
    repo.put_record(NOTE, "a", note("one")).await.unwrap();
    let a = repo.prove(NOTE, "a").unwrap();
    repo.put_record(NOTE, "b", note("two")).await.unwrap();
    let b = repo.prove(NOTE, "b").unwrap();
    archive
        .keep(&a, repo.did(), &format!("{NOTE}/a"))
        .await
        .unwrap();
    archive
        .keep(&b, repo.did(), &format!("{NOTE}/b"))
        .await
        .unwrap();
    let kept = files(folder.path());
    let (file_a, file_b) = (&kept[0], &kept[1]);

    // what a write that was cut off leaves, and a stray file, are passed over
    std::fs::write(file_a.with_file_name(".x.partial"), "half").unwrap();
    std::fs::write(folder.path().join("README"), "notes").unwrap();
    assert_eq!(archive.records().await.unwrap().len(), 2);

    let spoiled = async |why: &str| {
        let error = archive.records().await.unwrap_err();
        assert!(matches!(&error, ArchiveError::Spoiled { path, .. } if path == file_a));
        let error = error.to_string();
        assert!(error.contains(why), "{error}");
    };
    // bytes that are no proof
    std::fs::write(file_a, "honk").unwrap();
    spoiled("not a proof of the record it is filed as").await;
    // a sound proof of another record
    std::fs::copy(file_b, file_a).unwrap();
    spoiled("not a proof of the record it is filed as").await;
    // a sound proof of that record as it was at another time
    repo.put_record(NOTE, "a", note("changed")).await.unwrap();
    std::fs::write(file_a, repo.prove(NOTE, "a").unwrap()).unwrap();
    spoiled("it proves another record").await;
}

#[test]
fn an_archive_needs_a_folder_it_can_make() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("file");
    std::fs::write(&file, "in the way").unwrap();

    let refused = Archive::open(&file.join("archive")).unwrap_err();

    assert!(matches!(refused, ArchiveError::Disk { .. }));
    assert!(refused.to_string().contains("file"), "{refused}");
}

#[tokio::test]
async fn a_kept_file_that_was_changed_is_written_over_when_its_record_is_read_again() {
    let folder = tempfile::tempdir().unwrap();
    let archive = Archive::open(folder.path()).unwrap();
    let mut repo = repo().await;
    repo.put_record(NOTE, "first", note("honk")).await.unwrap();
    let proof = repo.prove(NOTE, "first").unwrap();
    let path = format!("{NOTE}/first");
    archive.keep(&proof, repo.did(), &path).await.unwrap();
    let file = files(folder.path()).remove(0);

    std::fs::write(&file, "honk").unwrap();
    assert!(archive.records().await.is_err());
    assert!(archive.keep(&proof, repo.did(), &path).await.unwrap());
    assert_eq!(std::fs::read(&file).unwrap(), proof);

    // and the same when the whole repo is read again
    std::fs::write(&file, "honk").unwrap();
    let car = repo.export_car().unwrap();
    archive.checkpoint(repo.did(), &car).await.unwrap();
    assert_eq!(archive.records().await.unwrap().len(), 1);
}

#[tokio::test]
async fn one_record_kept_many_times_at_once_is_one_whole_file() {
    let folder = tempfile::tempdir().unwrap();
    let archive = Archive::open(folder.path()).unwrap();
    let mut repo = repo().await;
    repo.put_record(NOTE, "first", note(&"honk ".repeat(20_000)))
        .await
        .unwrap();
    let proof = Arc::new(repo.prove(NOTE, "first").unwrap());
    let path = format!("{NOTE}/first");

    let keeping = (0..16).map(|_| {
        let (archive, proof) = (archive.clone(), proof.clone());
        let (did, path) = (repo.did().to_owned(), path.clone());
        tokio::spawn(async move { archive.keep(&proof, &did, &path).await.unwrap() })
    });
    for kept in keeping.collect::<Vec<_>>() {
        assert!(kept.await.unwrap());
    }

    let kept = files(folder.path());
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(std::fs::read(&kept[0]).unwrap(), *proof);
}
