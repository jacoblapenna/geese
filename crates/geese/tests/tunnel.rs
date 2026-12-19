//! Bringing up a peer's WireGuard interface, with the `ip` and `wg`
//! programs stood in for. The same code against the real programs and a
//! real kernel is the container test.

#![allow(clippy::unwrap_used, reason = "a test fails by panicking")]

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};

use fastatp::authz::{MemoryWireGuard, WireGuardInterface, overlay_address};
use geese::host::{Host, Reader};
use geese::tunnel::{self, Run, Tunnel, TunnelError};

/// A machine as `ip` and `wg` would report and change it.
#[derive(Debug, Default)]
struct Machine {
    /// Every command line run, in order.
    ran: Vec<String>,
    link: bool,
    public_key: String,
    peers: BTreeMap<String, String>,
    endpoints: BTreeMap<String, String>,
    /// A word that makes any command holding it fail.
    refuses: Option<&'static str>,
}

fn key() -> String {
    MemoryWireGuard::new().public_key().unwrap()
}

fn machine() -> (Arc<Mutex<Machine>>, Run) {
    let machine = Arc::new(Mutex::new(Machine {
        public_key: key(),
        ..Machine::default()
    }));
    let shared = machine.clone();
    let run: Run = Arc::new(move |argv: &[String]| {
        let mut machine = shared.lock().unwrap();
        let line = argv.join(" ");
        machine.ran.push(line.clone());
        if machine.refuses.is_some_and(|word| line.contains(word)) {
            return Err("Operation not permitted".to_owned());
        }
        let words: Vec<&str> = argv.iter().map(String::as_str).collect();
        match words.as_slice() {
            ["wg", "genkey"] => Ok("cHJpdmF0ZSBrZXkgZm9yIGEgdGVzdCwgbm90IHJlYWw=\n".to_owned()),
            ["ip", "link", "show", "dev", _] if !machine.link => Err("does not exist".to_owned()),
            ["ip", "link", "add", ..] => {
                machine.link = true;
                Ok(String::new())
            }
            ["wg", "show", _, "public-key"] => Ok(format!("{}\n", machine.public_key)),
            ["wg", "show", _, "allowed-ips"] => Ok(machine
                .peers
                .iter()
                .map(|(key, ips)| format!("{key}\t{ips}\n"))
                .collect()),
            ["wg", "set", _, "peer", key, "allowed-ips", ips] => {
                machine.peers.insert((*key).to_owned(), (*ips).to_owned());
                Ok(String::new())
            }
            ["wg", "set", _, "peer", key, "endpoint", endpoint] => {
                machine
                    .endpoints
                    .insert((*key).to_owned(), (*endpoint).to_owned());
                Ok(String::new())
            }
            ["wg", "set", _, "peer", key, "remove"] => {
                machine.peers.remove(*key);
                Ok(String::new())
            }
            _ => Ok(String::new()),
        }
    });
    (machine, run)
}

fn ran(machine: &Arc<Mutex<Machine>>) -> Vec<String> {
    machine.lock().unwrap().ran.clone()
}

#[test]
fn a_new_peer_gets_a_key_an_address_from_it_and_an_interface_with_nobody_on_it() {
    let state = tempfile::tempdir().unwrap();
    let (machine, run) = machine();

    let tunnel = Tunnel::up_with(state.path(), "wg0", 51820, run).unwrap();

    let public_key = machine.lock().unwrap().public_key.clone();
    assert_eq!(tunnel.public_key(), public_key);
    assert_eq!(tunnel.address(), overlay_address(&public_key).unwrap());
    let key_file = state.path().join("wg.key");
    let key_path = key_file.to_string_lossy();
    assert_eq!(
        ran(&machine),
        [
            "wg genkey".to_owned(),
            "ip link show dev wg0".to_owned(),
            "ip link add dev wg0 type wireguard".to_owned(),
            format!("wg set wg0 private-key {key_path} listen-port 51820"),
            "wg show wg0 public-key".to_owned(),
            format!("ip -6 address replace {}/64 dev wg0", tunnel.address()),
            "ip link set dev wg0 up".to_owned(),
        ]
    );
    // the private key is the owner's to read and nobody else's
    let mode = std::fs::metadata(&key_file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(tunnel.peers().unwrap().is_empty());
    assert!(format!("{tunnel:?}").contains("wg0"));
}

#[test]
fn the_same_state_is_the_same_key_and_an_interface_left_behind_is_used() {
    let state = tempfile::tempdir().unwrap();
    let (machine, run) = machine();
    Tunnel::up_with(state.path(), "wg0", 51820, run.clone()).unwrap();
    let kept = std::fs::read(state.path().join("wg.key")).unwrap();
    machine.lock().unwrap().ran.clear();

    Tunnel::up_with(state.path(), "wg0", 51820, run).unwrap();

    let again = ran(&machine);
    assert!(!again.contains(&"wg genkey".to_owned()));
    assert!(!again.iter().any(|line| line.starts_with("ip link add")));
    assert_eq!(std::fs::read(state.path().join("wg.key")).unwrap(), kept);
}

#[tokio::test]
async fn reaching_a_peer_admits_its_key_for_its_own_address_and_says_where_it_is() {
    let state = tempfile::tempdir().unwrap();
    let (machine, run) = machine();
    let tunnel = Tunnel::up_with(state.path(), "wg0", 51820, run).unwrap();
    let host = Host::open(state.path(), tunnel).await.unwrap();
    let other = key();

    let address = host.reach(&other, "concierge.example:51820").await.unwrap();

    assert_eq!(address, overlay_address(&other).unwrap());
    assert_eq!(tunnel::serves_at(&other, 2583).unwrap().ip(), address);
    let machine = machine.lock().unwrap();
    assert_eq!(machine.peers[&other], format!("{address}/128"));
    assert_eq!(machine.endpoints[&other], "concierge.example:51820");
    let keepalive = format!("wg set wg0 peer {other} persistent-keepalive 25");
    assert_eq!(machine.ran.last().unwrap(), &keepalive);
}

#[tokio::test]
async fn a_peer_that_no_longer_gives_an_address_is_no_longer_sent_to() {
    let state = tempfile::tempdir().unwrap();
    let (machine, run) = machine();
    let tunnel = Tunnel::up_with(state.path(), "wg0", 51820, run).unwrap();
    let host = Host::open(state.path(), tunnel).await.unwrap();
    let other = key();
    host.reach(&other, "concierge.example:51820").await.unwrap();

    // it stays admitted, and where it was is forgotten with the key
    let address = host.reach(&other, None).await.unwrap();
    let ran = ran(&machine);
    assert_eq!(
        ran[ran.len() - 2],
        format!("wg set wg0 peer {other} remove")
    );
    assert_eq!(
        machine.lock().unwrap().peers[&other],
        format!("{address}/128")
    );
    // and one that never gave an address is admitted and nothing more
    host.reach(&key(), None).await.unwrap();
    assert_eq!(machine.lock().unwrap().endpoints.len(), 1);
}

#[tokio::test]
async fn a_peer_is_not_reached_by_something_that_is_no_key_or_no_place() {
    let state = tempfile::tempdir().unwrap();
    let (machine, run) = machine();
    let tunnel = Tunnel::up_with(state.path(), "wg0", 51820, run).unwrap();
    let host = Host::open(state.path(), tunnel).await.unwrap();
    let other = key();

    assert!(host.reach("not a key", "host.example:51820").await.is_err());
    for nowhere in ["", "host.example", "host.example:port", ":51820"] {
        let refused = host.reach(&other, nowhere).await;
        assert!(refused.is_err(), "{nowhere:?}");
    }
    // a key that was refused a place is not left admitted
    let machine = machine.lock().unwrap();
    assert!(machine.endpoints.is_empty());
    assert!(machine.peers.is_empty());
    assert!(matches!(
        tunnel::serves_at("not a key", 2583).unwrap_err(),
        TunnelError::NotAKey(_)
    ));
}

#[tokio::test]
async fn a_reader_refused_a_place_stays_the_reader_it_was() {
    let state = tempfile::tempdir().unwrap();
    let (machine, run) = machine();
    let tunnel = Tunnel::up_with(state.path(), "wg0", 51820, run).unwrap();
    let host = Host::open(state.path(), tunnel).await.unwrap();
    host.desk("calls").await.unwrap();
    let reader = Reader {
        did: fastatp::crypto::Signer::generate(fastatp::crypto::SIGNING_ALGORITHM).did_key(),
        wg_public_key: key(),
    };
    host.admit("calls", &reader).await.unwrap();

    assert!(host.reach(&reader.wg_public_key, "nowhere").await.is_err());

    assert!(
        machine
            .lock()
            .unwrap()
            .peers
            .contains_key(&reader.wg_public_key)
    );
}

#[tokio::test]
async fn a_keepalive_that_is_refused_is_a_peer_not_reached() {
    let state = tempfile::tempdir().unwrap();
    let (machine, run) = machine();
    let tunnel = Tunnel::up_with(state.path(), "wg0", 51820, run).unwrap();
    let host = Host::open(state.path(), tunnel).await.unwrap();
    machine.lock().unwrap().refuses = Some("persistent-keepalive");

    let refused = host
        .reach(&key(), "concierge.example:51820")
        .await
        .unwrap_err();

    assert!(
        refused.to_string().contains("persistent-keepalive"),
        "{refused}"
    );
    assert!(machine.lock().unwrap().peers.is_empty());
}

#[test]
fn an_interface_name_is_one_the_kernel_would_take() {
    let state = tempfile::tempdir().unwrap();
    for name in ["", "sixteen-letters-", "wg 0", "wg0;reboot", "../wg0"] {
        let (machine, run) = machine();
        let refused = Tunnel::up_with(state.path(), name, 51820, run).unwrap_err();
        assert!(matches!(refused, TunnelError::Name(_)), "{name:?}");
        // and nothing was run to find that out
        assert!(ran(&machine).is_empty());
    }
}

#[test]
fn a_command_that_fails_is_named_with_what_it_said() {
    for refused in [
        "genkey",
        "link add",
        "private-key",
        "address replace",
        "set dev",
    ] {
        let state = tempfile::tempdir().unwrap();
        let (machine, run) = machine();
        machine.lock().unwrap().refuses = Some(refused);

        let error = Tunnel::up_with(state.path(), "wg0", 51820, run).unwrap_err();

        let said = error.to_string();
        assert!(said.contains(refused), "{said}");
        assert!(said.contains("Operation not permitted"), "{said}");
    }
}

#[test]
fn an_interface_that_reports_no_key_is_not_brought_up() {
    let state = tempfile::tempdir().unwrap();
    let (machine, run) = machine();
    machine.lock().unwrap().public_key = "(none)".to_owned();

    let error = Tunnel::up_with(state.path(), "wg0", 51820, run).unwrap_err();

    assert!(error.to_string().contains("no public key"), "{error}");
    assert!(!ran(&machine).iter().any(|line| line.contains("address")));
}

#[test]
fn a_key_that_cannot_be_kept_stops_the_tunnel() {
    let (machine, run) = machine();
    // a file where the state folder should be
    let folder = tempfile::tempdir().unwrap();
    let in_the_way = folder.path().join("state");
    std::fs::write(&in_the_way, "not a folder").unwrap();

    let error = Tunnel::up_with(&in_the_way, "wg0", 51820, run).unwrap_err();

    assert!(matches!(error, TunnelError::Key { .. }));
    assert!(error.to_string().contains("state/wg.key"));
    // and no interface was made for a peer with no key
    assert!(!ran(&machine).iter().any(|line| line.starts_with("ip ")));
}

#[test]
fn a_new_peer_with_no_state_folder_yet_gets_one_for_its_owner_only() {
    let folder = tempfile::tempdir().unwrap();
    let state = folder.path().join("not").join("there").join("yet");
    let (_, run) = machine();

    Tunnel::up_with(&state, "wg0", 51820, run).unwrap();

    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&state), 0o700);
    assert_eq!(mode(&state.join("wg.key")), 0o600);
}

#[test]
fn the_real_programs_refuse_plainly_where_they_may_not_run() {
    // run as an ordinary user: `wg genkey` works where wg is installed,
    // and making an interface does not. Either way the answer is an
    // error naming a command, never a panic and never a tunnel.
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let root = status
        .lines()
        .any(|line| line.starts_with("Uid:") && line.split_whitespace().nth(2) == Some("0"));
    if root {
        // root may be allowed to, and a test must not leave an interface
        return;
    }
    let state = tempfile::tempdir().unwrap();

    let error = Tunnel::up(state.path(), "geese-test0", 51820).unwrap_err();

    assert!(matches!(error, TunnelError::Command { .. }), "{error}");
}

#[tokio::test]
async fn a_host_on_the_tunnel_admits_readers_and_keeps_the_peers_it_reaches() {
    let state = tempfile::tempdir().unwrap();
    let (machine, run) = machine();
    let tunnel = Tunnel::up_with(state.path(), "wg0", 51820, run).unwrap();
    let host = Host::open(state.path(), tunnel.clone()).await.unwrap();
    assert_eq!(host.wg_public_key().unwrap(), tunnel.public_key());
    host.desk("calls").await.unwrap();

    // a peer this one reads from, which also reads a desk here
    let concierge = Reader {
        did: fastatp::crypto::Signer::generate(fastatp::crypto::SIGNING_ALGORITHM).did_key(),
        wg_public_key: key(),
    };
    host.reach(&concierge.wg_public_key, "concierge.example:51820")
        .await
        .unwrap();
    host.admit("calls", &concierge).await.unwrap();
    // and one that only reads
    let user = Reader {
        did: fastatp::crypto::Signer::generate(fastatp::crypto::SIGNING_ALGORITHM).did_key(),
        wg_public_key: key(),
    };
    host.admit("calls", &user).await.unwrap();
    assert_eq!(machine.lock().unwrap().peers.len(), 2);

    // evicted as readers, the one this peer reaches stays on the interface
    host.evict("calls", &concierge.did).await.unwrap();
    host.evict("calls", &user.did).await.unwrap();
    let changed = host.reconcile().await.unwrap();

    assert_eq!(changed, geese::host::Reconciled::default());
    {
        let machine = machine.lock().unwrap();
        let left: Vec<&String> = machine.peers.keys().collect();
        assert_eq!(left, [&concierge.wg_public_key]);
    }

    // and if something else takes it off, a reconcile puts it back
    // with where it is sent to
    {
        let mut machine = machine.lock().unwrap();
        machine.peers.clear();
        machine.endpoints.clear();
    }
    let changed = host.reconcile().await.unwrap();
    assert_eq!(
        changed.added,
        std::slice::from_ref(&concierge.wg_public_key)
    );
    let machine = machine.lock().unwrap();
    assert!(machine.peers.contains_key(&concierge.wg_public_key));
    assert_eq!(
        machine.endpoints[&concierge.wg_public_key],
        "concierge.example:51820"
    );
}

#[test]
fn a_key_half_written_is_never_taken_for_a_key() {
    // a write cut short leaves its scratch file, not the key
    let state = tempfile::tempdir().unwrap();
    let scratch = state.path().join("wg.key.new");
    std::fs::write(&scratch, "half a k").unwrap();
    std::fs::set_permissions(&scratch, std::fs::Permissions::from_mode(0o644)).unwrap();
    let (machine, run) = machine();

    Tunnel::up_with(state.path(), "wg0", 51820, run).unwrap();

    assert!(ran(&machine).contains(&"wg genkey".to_owned()));
    let key_file = state.path().join("wg.key");
    let kept = std::fs::read_to_string(&key_file).unwrap();
    assert!(kept.starts_with("cHJpdmF0ZSBrZXk"));
    assert!(!scratch.exists());
    // and the key did not inherit what the leftover allowed
    let mode = std::fs::metadata(&key_file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn a_link_left_where_the_key_is_written_is_not_followed() {
    let state = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let target = elsewhere.path().join("readable-by-others");
    std::fs::write(&target, "untouched").unwrap();
    std::os::unix::fs::symlink(&target, state.path().join("wg.key.new")).unwrap();
    let (_, run) = machine();

    Tunnel::up_with(state.path(), "wg0", 51820, run).unwrap();

    assert_eq!(std::fs::read_to_string(&target).unwrap(), "untouched");
    let key_file = state.path().join("wg.key");
    assert!(!key_file.is_symlink());
    let mode = std::fs::metadata(&key_file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}
