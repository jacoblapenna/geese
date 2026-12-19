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

#[test]
fn reaching_a_peer_admits_its_key_for_its_own_address_and_says_where_it_is() {
    let state = tempfile::tempdir().unwrap();
    let (machine, run) = machine();
    let tunnel = Tunnel::up_with(state.path(), "wg0", 51820, run).unwrap();
    let other = key();

    let address = tunnel.reach(&other, "concierge.example:51820").unwrap();

    assert_eq!(address, overlay_address(&other).unwrap());
    let machine = machine.lock().unwrap();
    assert_eq!(machine.peers[&other], format!("{address}/128"));
    assert_eq!(machine.endpoints[&other], "concierge.example:51820");
    let keepalive = format!("wg set wg0 peer {other} persistent-keepalive 25");
    assert_eq!(machine.ran.last().unwrap(), &keepalive);
}

#[test]
fn a_peer_is_not_reached_by_something_that_is_no_key_or_no_place() {
    let state = tempfile::tempdir().unwrap();
    let (machine, run) = machine();
    let tunnel = Tunnel::up_with(state.path(), "wg0", 51820, run).unwrap();
    let other = key();

    let no_key = tunnel.reach("not a key", "host.example:51820").unwrap_err();
    assert!(matches!(no_key, TunnelError::NotAKey(_)));
    for nowhere in ["", "host.example", "host.example:port", ":51820"] {
        let refused = tunnel.reach(&other, nowhere).unwrap_err();
        assert!(matches!(refused, TunnelError::Interface(_)), "{nowhere:?}");
    }
    assert!(machine.lock().unwrap().endpoints.is_empty());
    assert!(matches!(
        tunnel::serves_at("not a key", 2583).unwrap_err(),
        TunnelError::NotAKey(_)
    ));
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
    let (_, run) = machine();
    let nowhere = Path::new("/nonexistent/geese/state");

    let error = Tunnel::up_with(nowhere, "wg0", 51820, run).unwrap_err();

    assert!(matches!(error, TunnelError::Key { .. }));
    assert!(
        error
            .to_string()
            .contains("/nonexistent/geese/state/wg.key")
    );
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
    tunnel
        .reach(&concierge.wg_public_key, "concierge.example:51820")
        .unwrap();
    host.reaches(&concierge.wg_public_key);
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

    assert!(changed.removed.is_empty());
    let machine = machine.lock().unwrap();
    let left: Vec<&String> = machine.peers.keys().collect();
    assert_eq!(left, [&concierge.wg_public_key]);
    assert_eq!(
        machine.endpoints[&concierge.wg_public_key],
        "concierge.example:51820"
    );
}
