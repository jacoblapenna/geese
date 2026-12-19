//! A peer's desks: who reads which, and that the interface says the same
//! as the records.

#![allow(
    clippy::unwrap_used,
    reason = "a failed unwrap in a test helper is a failed test"
)]

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;

use fastatp::authz::{
    CAPABILITY_COLLECTION, MemoryWireGuard, REVOCATION_COLLECTION, WireGuardInterface,
    overlay_address,
};
use fastatp::crypto::{SIGNING_ALGORITHM, Signer};
use fastatp::dagcbor::Value;
use fastatp::server::{GET_REPO_PATH, Request};
use geese::host::{Host, HostError, Reader};

/// A peer somewhere else: a DID and the key of its WireGuard interface.
fn reader() -> Reader {
    Reader {
        did: Signer::generate(SIGNING_ALGORITHM).did_key(),
        wg_public_key: MemoryWireGuard::new().public_key().unwrap(),
    }
}

async fn host(state: &Path) -> (Host, Arc<MemoryWireGuard>) {
    let interface = Arc::new(MemoryWireGuard::new());
    (
        Host::open(state, interface.clone()).await.unwrap(),
        interface,
    )
}

/// What the doorman answers when it will not serve a repo: the same
/// whether the repo is gated or was never here.
const NOT_HERE: u16 = 404;

/// The status a peer gets asking for a repo here, arriving through the
/// tunnel of `key`.
async fn reads(host: &Host, key: &str, repo: &str) -> u16 {
    let from = IpAddr::V6(overlay_address(key).unwrap());
    let request = Request::get(GET_REPO_PATH)
        .with_query("did", repo)
        .with_remote(from);
    host.server().handle(request).await.status
}

fn on(interface: &MemoryWireGuard) -> Vec<String> {
    interface.peers().unwrap().into_keys().collect()
}

#[tokio::test]
async fn a_desk_has_a_key_of_its_own() {
    let folder = tempfile::tempdir().unwrap();
    let (host, _) = host(folder.path()).await;

    let fetch = host.desk("fetch").await.unwrap();
    let time = host.desk("time").await.unwrap();

    assert!(fetch.did().starts_with("did:key:"));
    assert_ne!(fetch.did(), time.did());
    assert_ne!(fetch.did(), host.did());
    assert_eq!(host.front().did(), host.did());
    // asked for again, it is the same desk
    assert_eq!(host.desk("fetch").await.unwrap().did(), fetch.did());
    let desks = BTreeMap::from([
        ("fetch".to_owned(), fetch.did().to_owned()),
        ("time".to_owned(), time.did().to_owned()),
    ]);
    assert_eq!(host.desks(), desks);
}

#[tokio::test]
async fn a_reader_reads_the_desk_it_was_admitted_to_and_no_other() {
    let folder = tempfile::tempdir().unwrap();
    let (host, _) = host(folder.path()).await;
    let fetch = host.desk("fetch").await.unwrap();
    let time = host.desk("time").await.unwrap();
    let (service, stranger) = (reader(), reader());

    host.admit("fetch", &service).await.unwrap();

    assert_eq!(reads(&host, &service.wg_public_key, fetch.did()).await, 200);
    // the next desk does not say it exists, to the reader of this one or
    // to anyone
    let nowhere = Signer::generate(SIGNING_ALGORITHM).did_key();
    assert_eq!(
        reads(&host, &service.wg_public_key, time.did()).await,
        NOT_HERE
    );
    assert_eq!(
        reads(&host, &stranger.wg_public_key, fetch.did()).await,
        NOT_HERE
    );
    // and that is the answer for a repo this peer never had
    assert_eq!(
        reads(&host, &service.wg_public_key, &nowhere).await,
        NOT_HERE
    );
    assert_eq!(host.readers("fetch").await.unwrap(), vec![service]);
    assert_eq!(host.readers("time").await.unwrap(), vec![]);
}

#[tokio::test]
async fn admission_is_a_signed_record_in_the_desk_and_a_peer_on_the_interface() {
    let folder = tempfile::tempdir().unwrap();
    let (host, interface) = host(folder.path()).await;
    let fetch = host.desk("fetch").await.unwrap();
    let service = reader();

    host.admit("fetch", &service).await.unwrap();

    let repo = fetch.repo().await;
    let held = repo.list_records(CAPABILITY_COLLECTION);
    assert_eq!(held.len(), 1);
    let record = repo
        .get_record(CAPABILITY_COLLECTION, &held[0].0)
        .unwrap()
        .unwrap();
    assert_eq!(
        record.get("subject").and_then(Value::as_str),
        Some(service.did.as_str())
    );
    assert_eq!(on(&interface), vec![service.wg_public_key.clone()]);
}

#[tokio::test]
async fn an_evicted_reader_is_cut_off_and_the_desk_says_why() {
    let folder = tempfile::tempdir().unwrap();
    let (host, interface) = host(folder.path()).await;
    let fetch = host.desk("fetch").await.unwrap();
    let service = reader();
    host.admit("fetch", &service).await.unwrap();

    assert!(host.evict("fetch", &service.did).await.unwrap());

    assert_eq!(
        reads(&host, &service.wg_public_key, fetch.did()).await,
        NOT_HERE
    );
    assert!(on(&interface).is_empty());
    assert!(host.readers("fetch").await.unwrap().is_empty());
    let repo = fetch.repo().await;
    assert!(repo.list_records(CAPABILITY_COLLECTION).is_empty());
    assert_eq!(repo.list_records(REVOCATION_COLLECTION).len(), 1);
    drop(repo);
    // evicting someone who is not a reader changes nothing
    assert!(!host.evict("fetch", &service.did).await.unwrap());
}

#[tokio::test]
async fn evicting_a_reader_from_one_desk_leaves_its_other_desks_open() {
    let folder = tempfile::tempdir().unwrap();
    let (host, interface) = host(folder.path()).await;
    let fetch = host.desk("fetch").await.unwrap();
    let time = host.desk("time").await.unwrap();
    // the user's own peer reads both
    let user = reader();
    host.admit("fetch", &user).await.unwrap();
    host.admit("time", &user).await.unwrap();

    host.evict("fetch", &user.did).await.unwrap();

    assert_eq!(on(&interface), vec![user.wg_public_key.clone()]);
    assert_eq!(reads(&host, &user.wg_public_key, time.did()).await, 200);
    assert_eq!(
        reads(&host, &user.wg_public_key, fetch.did()).await,
        NOT_HERE
    );
    // and the last one closes the tunnel
    host.evict("time", &user.did).await.unwrap();
    assert!(on(&interface).is_empty());
}

#[tokio::test]
async fn a_reader_admitted_again_with_a_new_key_loses_the_old_one() {
    let folder = tempfile::tempdir().unwrap();
    let (host, interface) = host(folder.path()).await;
    let fetch = host.desk("fetch").await.unwrap();
    let before = reader();
    let after = Reader {
        did: before.did.clone(),
        ..reader()
    };
    host.admit("fetch", &before).await.unwrap();

    host.admit("fetch", &after).await.unwrap();

    assert_eq!(on(&interface), vec![after.wg_public_key.clone()]);
    assert_eq!(
        reads(&host, &before.wg_public_key, fetch.did()).await,
        NOT_HERE
    );
    assert_eq!(reads(&host, &after.wg_public_key, fetch.did()).await, 200);
    assert_eq!(host.readers("fetch").await.unwrap(), vec![after]);
}

#[tokio::test]
async fn a_restart_is_the_same_peer_desks_and_readers() {
    let folder = tempfile::tempdir().unwrap();
    let (service, user) = (reader(), reader());
    let (did, fetch_did) = {
        let (host, _) = host(folder.path()).await;
        let fetch = host.desk("fetch").await.unwrap();
        host.desk("time").await.unwrap();
        host.admit("fetch", &service).await.unwrap();
        host.admit("time", &user).await.unwrap();
        (host.did().to_owned(), fetch.did().to_owned())
    };

    // a new process, and an interface that has forgotten everything
    let (again, interface) = host(folder.path()).await;

    assert_eq!(again.did(), did);
    assert_eq!(again.desks()["fetch"], fetch_did);
    assert_eq!(again.readers("fetch").await.unwrap(), vec![service.clone()]);
    let mut keys = vec![service.wg_public_key.clone(), user.wg_public_key.clone()];
    keys.sort();
    assert_eq!(on(&interface), keys);
    assert_eq!(reads(&again, &service.wg_public_key, &fetch_did).await, 200);
}

#[tokio::test]
async fn reconcile_makes_the_interface_say_what_the_records_say() {
    let folder = tempfile::tempdir().unwrap();
    let (host, interface) = host(folder.path()).await;
    host.desk("fetch").await.unwrap();
    let service = reader();
    host.admit("fetch", &service).await.unwrap();
    // a peer no record explains, and a reader that fell off
    let stray = reader().wg_public_key;
    interface.add_peer(&stray, "fd00::1/128").unwrap();
    interface.remove_peer(&service.wg_public_key).unwrap();

    let changed = host.reconcile().await.unwrap();

    assert_eq!(changed.added, vec![service.wg_public_key.clone()]);
    assert_eq!(changed.removed, vec![stray]);
    assert_eq!(on(&interface), vec![service.wg_public_key]);
    // and again changes nothing
    let settled = host.reconcile().await.unwrap();
    assert!(settled.added.is_empty() && settled.removed.is_empty());
}

#[tokio::test]
async fn the_front_repo_is_read_by_anyone_who_can_reach_the_host() {
    // This is FastATP's, and why nothing private is kept in a front repo:
    // a server's first repo is public to whoever reaches the server.
    let folder = tempfile::tempdir().unwrap();
    let (host, _) = host(folder.path()).await;

    let stranger = reader();

    assert_eq!(reads(&host, &stranger.wg_public_key, host.did()).await, 200);
}

#[tokio::test]
async fn only_plain_names_are_desks() {
    let folder = tempfile::tempdir().unwrap();
    let (host, _) = host(folder.path()).await;

    for name in [
        "",
        "Fetch",
        "../escape",
        "a/b",
        "-lead",
        "with space",
        "a.b",
    ] {
        let refused = host.desk(name).await.err().unwrap();
        assert!(matches!(refused, HostError::DeskName(_)), "{name:?}");
    }
    let long = "a".repeat(81);
    assert!(host.desk(&long).await.is_err());
    assert!(host.desk(&"a".repeat(80)).await.is_ok());
    assert!(host.desk("fetch-2").await.is_ok());
    // nothing was made for the names refused
    assert_eq!(host.desks().len(), 2);
}

#[tokio::test]
async fn a_desk_that_is_not_open_and_a_reader_that_is_no_key_are_refused() {
    let folder = tempfile::tempdir().unwrap();
    let (host, interface) = host(folder.path()).await;
    host.desk("fetch").await.unwrap();
    let web = Reader {
        did: "did:web:service.example".to_owned(),
        ..reader()
    };
    let keyless = Reader {
        wg_public_key: "not a key".to_owned(),
        ..reader()
    };

    let no_desk = host.admit("time", &reader()).await.unwrap_err();
    let not_a_key = host.admit("fetch", &web).await.unwrap_err();

    assert!(matches!(no_desk, HostError::NoDesk(_)), "{no_desk}");
    assert!(matches!(not_a_key, HostError::NotAKey(_)), "{not_a_key}");
    assert!(host.admit("fetch", &keyless).await.is_err());
    assert!(host.evict("time", "did:key:x").await.is_err());
    assert!(host.readers("time").await.is_err());
    // nothing was written and nobody was let in
    assert!(host.readers("fetch").await.unwrap().is_empty());
    assert!(on(&interface).is_empty());
}

#[tokio::test]
async fn files_that_are_not_desks_are_left_alone() {
    let folder = tempfile::tempdir().unwrap();
    {
        let (host, _) = host(folder.path()).await;
        host.desk("fetch").await.unwrap();
    }
    let desks = folder.path().join("desks");
    std::fs::write(desks.join("notes.txt"), "mine").unwrap();
    std::fs::create_dir(desks.join("Not A Desk")).unwrap();

    let (again, _) = host(folder.path()).await;

    assert_eq!(again.desks().into_keys().collect::<Vec<_>>(), ["fetch"]);
    assert_eq!(again.wg_public_key().unwrap().len(), 44);
    assert!(format!("{again:?}").contains("fetch"));
}
