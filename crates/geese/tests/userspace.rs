//! Two peers on WireGuard tunnels run inside this process.
//!
//! Nothing here is privileged: the only thing asked of the machine is
//! UDP on loopback, which carries real WireGuard between the two.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a test fails by panicking"
)]

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use axum::serve::Listener;
use fastatp::authz::{WireGuardInterface, overlay_address};
use fastatp::crypto::{SIGNING_ALGORITHM, Signer};
use fastatp::server::RepoHandle;
use geese::connect::Hello;
use geese::host::{Host, Reader};
use geese::peer::Ground;
use geese::serve::serve_inside;
use geese::tunnel::TunnelError;
use geese::userspace::Userspace;
use geese::watch::{Following, Pace, Watch};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

const NOTE: &str = "com.example.note";
const PORT: u16 = 4000;

fn up() -> (tempfile::TempDir, Userspace) {
    let state = tempfile::tempdir().unwrap();
    let tunnel = Userspace::up(state.path(), 0).unwrap();
    (state, tunnel)
}

/// Each admits the other, and `from` is told where `to` listens.
fn join(from: &Userspace, to: &Userspace) {
    let only = |tunnel: &Userspace| format!("{}/128", tunnel.address());
    to.add_peer(from.public_key(), &only(from)).unwrap();
    from.add_peer(to.public_key(), &only(to)).unwrap();
    let at = format!("127.0.0.1:{}", to.port());
    from.set_endpoint(to.public_key(), &at).unwrap();
}

async fn note(repo: &RepoHandle, rkey: &str) {
    let record = fastatp::json::to_value(&serde_json::json!({ "$type": NOTE }));
    repo.put_record(NOTE, rkey, record.unwrap()).await.unwrap();
}

/// The notes in the copy the watch holds: a desk has other records too.
async fn notes(watch: &Watch) -> Vec<String> {
    let copy = watch.read().await;
    let held = copy.entries().keys();
    held.filter(|path| path.starts_with(NOTE))
        .cloned()
        .collect()
}

async fn until(watch: &Watch, what: &str, met: impl Fn(&Following, &[String]) -> bool) {
    let mut changes = watch.changes();
    let arrived = async {
        loop {
            let held = notes(watch).await;
            if met(&watch.following(), &held) {
                return;
            }
            changes.changed().await.unwrap();
        }
    };
    if timeout(Duration::from_secs(30), arrived).await.is_err() {
        panic!("never {what}: {:?}", watch.following());
    }
}

#[tokio::test]
async fn a_desk_is_read_through_the_tunnel_until_its_reader_is_evicted() {
    let (state, serving) = up();
    let (_reads, reading) = up();
    let host = Host::open(state.path(), serving.clone()).await.unwrap();
    let desk = host.desk("calls").await.unwrap();
    note(&desk, "a").await;
    let reader = Reader {
        did: Signer::generate(SIGNING_ALGORITHM).did_key(),
        wg_public_key: reading.public_key().to_owned(),
    };
    host.admit("calls", &reader).await.unwrap();
    // on a port the tunnel picks, which it then says
    let served = serve_inside(&host, &serving, 0).await.unwrap();
    assert_eq!(served.at().ip(), serving.address());
    assert_ne!(served.at().port(), 0);

    let only = format!("{}/128", serving.address());
    reading.add_peer(serving.public_key(), &only).unwrap();
    let at = format!("localhost:{}", serving.port());
    reading.set_endpoint(serving.public_key(), &at).unwrap();
    let hello = Hello {
        did: host.did().to_owned(),
        wg_public_key: serving.public_key().to_owned(),
        endpoint: Some(at),
        serve_port: served.at().port(),
        repo: desk.did().to_owned(),
    };
    let pace = Pace {
        first: Duration::from_millis(10),
        most: Duration::from_millis(80),
        check: Duration::from_millis(400),
        patience: Duration::from_secs(10),
    };
    let source = reading.source(&hello).unwrap();
    // the source reads through the tunnel, and so keeps it up
    drop(reading);
    let watch = Watch::start(desk.did(), source, None, pace).unwrap();

    let a = format!("{NOTE}/a");
    let b = format!("{NOTE}/b");
    until(&watch, "caught up", |following, held| {
        following.trouble.is_none() && held == [a.clone()]
    })
    .await;
    note(&desk, "b").await;
    until(&watch, "saw the new record", |_, held| {
        held == [a.clone(), b.clone()]
    })
    .await;

    assert!(host.evict("calls", &reader.did).await.unwrap());
    assert!(serving.peers().unwrap().is_empty());
    note(&desk, "c").await;
    until(&watch, "lost the desk", |following, _| {
        following.trouble.is_some()
    })
    .await;
    let held = notes(&watch).await;
    assert_eq!(held, [a, b]);
}

#[tokio::test]
async fn a_caller_is_named_by_its_tunnel_address_and_heard_from_no_other() {
    let (_a, listening) = up();
    let (_b, calling) = up();
    let (_c, another) = up();
    join(&calling, &listening);
    let mut listener = listening.listen(PORT).await.unwrap();
    assert_eq!(listener.local_addr().unwrap().port(), PORT);
    let to = (listening.address(), PORT).into();
    let forward = calling.forward(to).unwrap();
    assert!(forward.at().ip().is_loopback());

    // admitted, but with an address that is not its own: its packets
    // are WireGuard's to drop
    let wrong = format!("{}/128", another.address());
    listening.add_peer(calling.public_key(), &wrong).unwrap();
    let mut unheard = TcpStream::connect(forward.at()).await.unwrap();
    unheard.write_all(b"unheard").await.unwrap();
    let nothing = timeout(Duration::from_secs(2), listener.accept()).await;
    assert!(nothing.is_err());

    let right = format!("{}/128", calling.address());
    listening.add_peer(calling.public_key(), &right).unwrap();
    assert_eq!(
        listening.peers().unwrap().get(calling.public_key()),
        Some(&right)
    );
    let mut near = TcpStream::connect(forward.at()).await.unwrap();
    near.write_all(b"heard").await.unwrap();
    let (mut far, from) = timeout(Duration::from_secs(30), listener.accept())
        .await
        .unwrap();
    assert_eq!(from.ip(), calling.address());
    let mut said = [0u8; 5];
    far.read_exact(&mut said[..2]).await.unwrap();
    // whichever connection got through first, it began with the same
    assert!(&said[..2] == b"he" || &said[..2] == b"un");
    far.write_all(b"back").await.unwrap();
    drop(forward);
}

#[tokio::test]
async fn the_key_is_kept_and_the_peer_list_is_the_tunnels() {
    let (state, first) = up();
    let key_file = state.path().join("wg.key");
    let mode = std::fs::metadata(&key_file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(
        first.address(),
        overlay_address(first.public_key()).unwrap()
    );
    assert_eq!(
        WireGuardInterface::public_key(&first).unwrap(),
        first.public_key()
    );
    assert_ne!(first.port(), 0);
    assert!(format!("{first:?}").contains(first.public_key()));
    let again = Userspace::up(state.path(), 0).unwrap();
    assert_eq!(again.public_key(), first.public_key());
    // the UDP port is one tunnel's
    let taken = Userspace::up(state.path(), first.port());
    assert!(matches!(taken, Err(TunnelError::Inside(_))), "{taken:?}");

    let (_other, other) = up();
    let key = other.public_key();
    let only = format!("{}/128", other.address());
    assert!(first.peers().unwrap().is_empty());
    assert!(first.add_peer("not a key", &only).is_err());
    assert!(first.add_peer(key, "not an address").is_err());
    assert!(first.set_endpoint(key, "127.0.0.1:9").is_err());
    first.add_peer(key, &only).unwrap();
    assert!(first.set_endpoint(key, "nowhere").is_err());
    first.set_endpoint(key, "127.0.0.1:9").unwrap();
    assert_eq!(first.peers().unwrap().get(key), Some(&only));
    first.remove_peer(key).unwrap();
    first.remove_peer(key).unwrap();
    assert!(first.peers().unwrap().is_empty());

    std::fs::write(&key_file, "not a key\n").unwrap();
    let unreadable = Userspace::up(state.path(), 0);
    assert!(matches!(unreadable, Err(TunnelError::Key { .. })));
}
