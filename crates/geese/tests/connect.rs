//! The hello two peers hand each other, how it is kept, and the state
//! a connection comes back with.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a test fails by panicking"
)]

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;

use fastatp::authz::MemoryWireGuard;
use fastatp::authz::WireGuardInterface;
use geese::connect::{
    BACK, ConnectError, Connections, Hello, States, USER, back_origin, in_query, is_state, query,
};

fn key() -> String {
    MemoryWireGuard::new().public_key().unwrap()
}

async fn did() -> String {
    let folder = tempfile::tempdir().unwrap();
    let host = geese::host::Host::open(folder.path(), MemoryWireGuard::new()).await;
    host.unwrap().did().to_owned()
}

async fn hello() -> Hello {
    Hello {
        did: did().await,
        wg_public_key: key(),
        endpoint: Some("service.example.com:51820".to_owned()),
        serve_port: 2583,
        repo: did().await,
    }
}

#[tokio::test]
async fn a_hello_is_whole_or_it_is_refused() {
    let whole = hello().await;
    assert_eq!(whole.clone().checked().unwrap(), whole);

    // it crosses a browser as the fields of a query, and comes back the same
    let fields = whole.fields();
    let sent = query(fields.iter().map(|(name, value)| (*name, value.as_str())));
    assert!(!sent.contains('+') && !sent.contains('/') && !sent.contains(' '));
    // read back as whoever is sent it reads it: split, and each %XX a byte
    let decoded = |text: &str| {
        let mut bytes = Vec::new();
        let mut rest = text.bytes();
        while let Some(byte) = rest.next() {
            if byte == b'%' {
                let hex = [rest.next().unwrap(), rest.next().unwrap()];
                let hex = std::str::from_utf8(&hex).unwrap();
                bytes.push(u8::from_str_radix(hex, 16).unwrap());
            } else {
                bytes.push(byte);
            }
        }
        String::from_utf8(bytes).unwrap()
    };
    let read: BTreeMap<String, String> = sent
        .split('&')
        .map(|pair| pair.split_once('=').unwrap())
        .map(|(name, value)| (decoded(name), decoded(value)))
        .collect();
    assert_eq!(read.len(), 5);
    assert_eq!(Hello::from_fields(&read).unwrap(), whole);
    assert_eq!(in_query("a b+c/d=é~"), "a%20b%2Bc%2Fd%3D%C3%A9~");

    let wrong = |change: fn(&mut Hello), why: &str| {
        let mut hello = whole.clone();
        change(&mut hello);
        let said = hello.checked().unwrap_err().to_string();
        assert!(said.contains(why), "{said}");
    };
    wrong(
        |h| h.did = "did:web:example.com".to_owned(),
        "not a did:key",
    );
    wrong(|h| h.repo = "did:key:zNope".to_owned(), "its repo");
    wrong(
        |h| h.wg_public_key = "key".to_owned(),
        "WireGuard public key",
    );
    wrong(
        |h| h.endpoint = Some("example.com".to_owned()),
        "not host:port",
    );
    wrong(
        |h| h.endpoint = Some("example.com:0".to_owned()),
        "not host:port",
    );
    wrong(|h| h.endpoint = Some(":51820".to_owned()), "not host:port");
    // a host is a name or an address, and nothing a tunnel cannot be told
    for host in [
        "<script>x</script>",
        "a b",
        "-a.example.com",
        "a..example.com",
        "[::1",
        "::1",
    ] {
        let mut hello = whole.clone();
        hello.endpoint = Some(format!("{host}:51820"));
        assert!(hello.checked().is_err(), "{host}");
    }
    for host in ["192.0.2.1", "[2001:db8::1]", "service", "a-b.example.com"] {
        let mut hello = whole.clone();
        hello.endpoint = Some(format!("{host}:51820"));
        assert!(hello.checked().is_ok(), "{host}");
    }
    wrong(|h| h.serve_port = 0, "port 0");

    // a peer nobody can send to first gives no endpoint, and says so
    // by an empty one
    let mut fields = read.clone();
    fields.insert("endpoint".to_owned(), String::new());
    let waits = Hello::from_fields(&fields).unwrap();
    assert_eq!(waits.endpoint, None);
    assert_eq!(waits.fields()[2], ("endpoint", String::new()));
    assert!(!serde_json::to_string(&waits).unwrap().contains("endpoint"));
    fields.remove("endpoint");
    assert_eq!(Hello::from_fields(&fields).unwrap(), waits);

    for missing in ["did", "wgPublicKey", "servePort", "repo"] {
        let mut fields = read.clone();
        fields.remove(missing);
        let said = Hello::from_fields(&fields).unwrap_err().to_string();
        assert!(said.contains(&format!("no {missing}")), "{said}");
    }
    let mut fields = read.clone();
    fields.insert("servePort".to_owned(), "70000".to_owned());
    let said = Hello::from_fields(&fields).unwrap_err().to_string();
    assert!(said.contains("servePort is no port"), "{said}");
}

#[tokio::test]
async fn a_connection_is_kept_and_held_to() {
    let folder = tempfile::tempdir().unwrap();
    let kept = Connections::open(folder.path());
    let mut changes = kept.changes();
    assert_eq!(kept.get("time").unwrap(), None);
    assert!(!kept.forget("time").unwrap());

    let first = hello().await;
    assert!(kept.keep("time", &first).unwrap());
    assert!(changes.has_changed().unwrap());
    changes.borrow_and_update();
    assert_eq!(kept.get("time").unwrap(), Some(first.clone()));
    // the same again changes nothing
    assert!(!kept.keep("time", &first).unwrap());
    assert!(!changes.has_changed().unwrap());
    let mode = |path: &str| {
        let path = folder.path().join(path);
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    };
    assert_eq!(
        (mode("connected"), mode("connected/time.json")),
        (0o700, 0o600)
    );
    // and another clone of the same store sees it
    assert_eq!(
        Connections::open(folder.path()).get("time").unwrap(),
        Some(first.clone())
    );

    // the same peer may move, or keep another repo
    let mut moved = first.clone();
    moved.endpoint = Some("elsewhere.example.com:51821".to_owned());
    moved.repo = did().await;
    assert!(kept.keep("time", &moved).unwrap());
    assert_eq!(kept.get("time").unwrap(), Some(moved.clone()));
    assert_eq!(
        std::fs::read_dir(folder.path().join("connected"))
            .unwrap()
            .count(),
        1
    );

    // only the user's peer may give no address to be sent to
    let mut waits = moved.clone();
    waits.endpoint = None;
    let said = kept.keep("time", &waits).unwrap_err().to_string();
    assert!(said.contains("only the user's peer may"), "{said}");
    assert!(kept.keep(geese::connect::USER, &waits).unwrap());
    assert!(kept.forget(geese::connect::USER).unwrap());

    // another peer under the same name is refused until this one is forgotten
    let other = hello().await;
    for change in [
        Hello {
            did: other.did.clone(),
            ..moved.clone()
        },
        Hello {
            wg_public_key: other.wg_public_key.clone(),
            ..moved.clone()
        },
    ] {
        let refused = kept.keep("time", &change).unwrap_err();
        assert!(matches!(refused, ConnectError::Changed { .. }), "{refused}");
        let said = refused.to_string();
        assert!(said.contains("forget the old one first"), "{said}");
        assert!(said.contains("connected/time.json"), "{said}");
    }
    assert_eq!(kept.get("time").unwrap(), Some(moved));
    assert!(kept.forget("time").unwrap());
    assert!(kept.keep("time", &other).unwrap());

    // a name is a file's name, and a hello is checked before it is kept
    for name in ["../time", "", "a/b", "Time"] {
        assert!(
            matches!(kept.get(name), Err(ConnectError::Name(_))),
            "{name}"
        );
        assert!(matches!(
            kept.keep(name, &other),
            Err(ConnectError::Name(_))
        ));
        assert!(matches!(kept.forget(name), Err(ConnectError::Name(_))));
    }
    let broken = Hello {
        serve_port: 0,
        ..other.clone()
    };
    assert!(matches!(
        kept.keep("fetch", &broken),
        Err(ConnectError::NotAHello(_))
    ));
    assert_eq!(kept.get("fetch").unwrap(), None);

    // what is on disk and is no hello is said to be that
    let file = folder.path().join("connected/time.json");
    std::fs::write(&file, "{}").unwrap();
    assert!(matches!(kept.get("time"), Err(ConnectError::NotAHello(_))));
    std::fs::write(&file, "x".repeat(17 * 1024)).unwrap();
    let said = kept.get("time").unwrap_err().to_string();
    assert!(said.contains("more than a hello"), "{said}");
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    assert!(matches!(kept.get("time"), Err(ConnectError::Disk { .. })));
    assert!(matches!(
        kept.forget("time"),
        Err(ConnectError::Disk { .. })
    ));
}

#[test]
fn a_state_is_taken_once_by_whoever_holds_it() {
    let states = States::default();
    let first = states.issue("time").unwrap();
    let second = states.issue("fetch").unwrap();
    assert_eq!(first.len(), 32);
    assert_ne!(first, second);
    assert_eq!(states.take("made up"), None);
    assert_eq!(states.take(&second).as_deref(), Some("fetch"));
    assert_eq!(states.take(&second), None);
    // a clone is the same store
    assert_eq!(states.clone().take(&first).as_deref(), Some("time"));

    // only so many wait at once: the oldest gives way
    let oldest = states.issue("time").unwrap();
    let rest: Vec<String> = (0..64).map(|_| states.issue("time").unwrap()).collect();
    assert_eq!(states.take(&oldest), None);
    assert!(rest.iter().all(|state| states.take(state).is_some()));
}

#[test]
fn a_browser_is_sent_back_to_a_dashboard_on_this_machine_and_nowhere_else() {
    assert_eq!((USER, BACK), ("user", "/connected"));
    for (link, origin) in [
        ("http://127.0.0.1:8080/connected", "http://127.0.0.1:8080"),
        ("http://localhost:8080/connected", "http://localhost:8080"),
        ("http://[::1]:8080/connected", "http://[::1]:8080"),
        ("http://127.0.0.2:1/connected", "http://127.0.0.2:1"),
    ] {
        assert_eq!(back_origin(link), Some(origin), "{link}");
    }
    for link in [
        "https://127.0.0.1:8080/connected",
        "http://example.com:8080/connected",
        "http://192.0.2.1:8080/connected",
        "http://127.0.0.1/connected",
        "http://127.0.0.1:0/connected",
        "http://localhost:0/connected",
        "http://localhost:x/connected",
        "http://127.0.0.1:8080/elsewhere",
        "http://127.0.0.1:8080@example.com/connected",
        "http://127.0.0.1:8080/connected?to=x",
        "//127.0.0.1:8080/connected",
        "",
    ] {
        assert_eq!(back_origin(link), None, "{link}");
    }

    let states = States::default();
    assert!(is_state(&states.issue("time").unwrap()));
    for state in ["", "a b", "a&b", &"a".repeat(129)] {
        assert!(!is_state(state), "{state}");
    }
}
