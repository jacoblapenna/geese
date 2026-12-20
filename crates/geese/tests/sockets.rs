//! A peer served on a real socket and read over one.
//!
//! Loopback stands in for the tunnel's address, which shows two things:
//! the serving and reading code works over TCP and a WebSocket, and a
//! caller that did not come through a tunnel reads only a repo hosted for
//! anyone, which a Geese peer has none of.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a test fails by panicking"
)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use fastatp::authz::{MemoryWireGuard, WireGuardInterface};
use fastatp::crypto::{SIGNING_ALGORITHM, Signer};
use fastatp::dagcbor::Value;
use fastatp::repo::Repo;
use fastatp::server::{Hosting, RepoHandle};
use fastatp::storage::Storage;
use geese::host::{Host, Reader};
use geese::serve::{ServeError, serve};
use geese::tunnel;
use geese::watch::{Following, Pace, Watch};

const NOTE: &str = "com.example.note";

fn loopback() -> SocketAddr {
    "127.0.0.1:0".parse().unwrap()
}

fn pace() -> Pace {
    Pace {
        first: Duration::from_millis(10),
        most: Duration::from_millis(80),
        check: Duration::from_millis(400),
        patience: Duration::from_secs(10),
    }
}

async fn note(repo: &RepoHandle, rkey: &str, text: &str) {
    let record = fastatp::json::to_value(&serde_json::json!({ "$type": NOTE, "text": text }));
    repo.put_record(NOTE, rkey, record.unwrap()).await.unwrap();
}

async fn until(watch: &Watch, what: &str, met: impl Fn(&Following, &[String]) -> bool) {
    let mut changes = watch.changes();
    let arrived = async {
        loop {
            let held: Vec<String> = {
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
            };
            if met(&watch.following(), &held) {
                return;
            }
            changes.changed().await.unwrap();
        }
    };
    if tokio::time::timeout(Duration::from_secs(20), arrived)
        .await
        .is_err()
    {
        panic!("never {what}: {:?}", watch.following());
    }
}

fn current(following: &Following) -> bool {
    following.held.is_some() && following.trouble.is_none()
}

/// A repo of the test's own, hosted for anyone who reaches the host.
/// Loopback names no caller, so it is the only kind read over it.
async fn open_to_all(host: &Host) -> RepoHandle {
    let signer = Signer::generate(SIGNING_ALGORITHM);
    let did = signer.did_key();
    let repo = Repo::create(&did, signer, Storage::memory()).await;
    let open = host.server().register(repo.unwrap(), Hosting::public());
    open.await.unwrap()
}

#[tokio::test]
async fn a_repo_is_read_over_a_socket_as_it_changes() {
    let state = tempfile::tempdir().unwrap();
    let host = Host::open(state.path(), Arc::new(MemoryWireGuard::new()))
        .await
        .unwrap();
    let repo = open_to_all(&host).await;
    note(&repo, "a", "there before").await;
    let serving = serve(&host, loopback()).await.unwrap();
    assert_ne!(serving.at().port(), 0);

    let source = tunnel::source(serving.at(), repo.did());
    let watch = Watch::start(repo.did(), source, None, pace()).unwrap();

    until(&watch, "caught up", |following, held| {
        current(following) && held == ["a=there before"]
    })
    .await;
    note(&repo, "b", "written after").await;
    until(&watch, "saw the new record", |following, held| {
        current(following) && held == ["a=there before", "b=written after"]
    })
    .await;
    repo.delete_record(NOTE, "a").await.unwrap();
    until(&watch, "saw the deletion", |following, held| {
        current(following) && held == ["b=written after"]
    })
    .await;
}

#[tokio::test]
async fn a_desk_is_not_read_from_outside_a_tunnel() {
    let state = tempfile::tempdir().unwrap();
    let host = Host::open(state.path(), Arc::new(MemoryWireGuard::new()))
        .await
        .unwrap();
    let desk = host.desk("calls").await.unwrap();
    note(&desk, "a", "for its reader").await;
    // even for a reader the desk admits: it is the tunnel that says who
    // is asking, and loopback is not one
    let reader = Reader {
        did: Signer::generate(SIGNING_ALGORITHM).did_key(),
        wg_public_key: MemoryWireGuard::new().public_key().unwrap(),
    };
    host.admit("calls", &reader).await.unwrap();
    let serving = serve(&host, loopback()).await.unwrap();

    let source = tunnel::source(serving.at(), desk.did());
    let watch = Watch::start(desk.did(), source, None, pace()).unwrap();

    until(&watch, "was refused", |following, held| {
        let refused = following
            .trouble
            .as_ref()
            .is_some_and(|trouble| trouble.contains("404"));
        refused && following.held.is_none() && held.is_empty()
    })
    .await;
}

#[tokio::test]
async fn a_peer_that_stops_serving_is_trouble_until_it_serves_again() {
    let state = tempfile::tempdir().unwrap();
    let host = Host::open(state.path(), Arc::new(MemoryWireGuard::new()))
        .await
        .unwrap();
    let repo = open_to_all(&host).await;
    note(&repo, "a", "seen").await;
    let serving = serve(&host, loopback()).await.unwrap();
    let at = serving.at();
    // what was open stays open and silent: the source doubts it soon
    let source = tunnel::source(at, repo.did()).recv_timeout(Some(Duration::from_millis(400)));
    let watch = Watch::start(repo.did(), source, None, pace()).unwrap();
    until(&watch, "caught up", |following, held| {
        current(following) && held == ["a=seen"]
    })
    .await;

    // no record comes to give it away: the source says the link is lost
    drop(serving);
    until(&watch, "noticed", |following, held| {
        following.trouble.is_some() && held == ["a=seen"]
    })
    .await;

    note(&repo, "b", "written while away").await;
    let _serving = serve(&host, at).await.unwrap();
    until(&watch, "came back", |following, held| {
        current(following) && held == ["a=seen", "b=written while away"]
    })
    .await;
}

#[tokio::test]
async fn an_address_already_taken_is_refused_by_name() {
    let state = tempfile::tempdir().unwrap();
    let host = Host::open(state.path(), Arc::new(MemoryWireGuard::new()))
        .await
        .unwrap();
    let serving = serve(&host, loopback()).await.unwrap();

    let ServeError::Listen { at, .. } = serve(&host, serving.at()).await.unwrap_err() else {
        panic!("not a refusal to listen");
    };

    assert_eq!(at, serving.at());
    assert!(format!("{serving:?}").contains("Serving"));
}

#[tokio::test]
async fn a_peer_is_never_served_on_every_address_the_machine_has() {
    let state = tempfile::tempdir().unwrap();
    let host = Host::open(state.path(), Arc::new(MemoryWireGuard::new()))
        .await
        .unwrap();

    for everywhere in ["0.0.0.0:0", "[::]:0"] {
        let refused = serve(&host, everywhere.parse().unwrap()).await.unwrap_err();
        assert!(matches!(refused, ServeError::Everywhere(_)), "{everywhere}");
        assert!(refused.to_string().contains("every address"));
    }
}
