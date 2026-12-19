//! Two peers on a real WireGuard tunnel, for the container test in
//! `tests/tunnel/`. It is not part of the product: it wires up by hand
//! what `geese add` will do, so that the tunnel, the doorman and the
//! watch can be tested against a real kernel before the rest exists.
//!
//! - `tunnel_pair host` keeps a desk, admits the reader, writes a note a
//!   second, and evicts the reader when told to.
//! - `tunnel_pair reader` reaches the host, watches the desk, and prints
//!   what it holds and any trouble.
//! - `tunnel_pair stranger` has a tunnel of its own that nobody
//!   admitted, and tries to read the desk anyway.
//!
//! The peers find each other through files in a shared folder, which
//! stands in for the operator: what each says there is public (a DID, a
//! WireGuard public key, an address).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use geese::host::{Host, Reader};
use geese::serve::serve;
use geese::tunnel::{self, Tunnel};
use geese::watch::{Pace, Watch};

const WIREGUARD_PORT: u16 = 51820;
const REPO_PORT: u16 = 2583;
const NOTE: &str = "com.example.note";

type Failure = Box<dyn std::error::Error>;

#[tokio::main]
async fn main() -> Result<(), Failure> {
    let role = std::env::args().nth(1).unwrap_or_default();
    // before anything is brought up: a mistyped role changes nothing
    if !["host", "reader", "stranger"].contains(&role.as_str()) {
        return Err(format!("{role:?} is not host, reader or stranger").into());
    }
    let name = std::env::var("PEER_NAME")?;
    let shared = PathBuf::from(std::env::var("SHARED")?);
    let state = PathBuf::from(std::env::var("STATE")?);

    let tunnel = Tunnel::up(&state, "wg0", WIREGUARD_PORT)?;
    let host = Host::open(&state, tunnel.clone()).await?;
    say(&format!("up as {} at {}", host.did(), tunnel.address()));

    match role.as_str() {
        "host" => keep_a_desk(&host, &tunnel, &name, &shared).await,
        _ => read_the_desk(&host, &tunnel, &name, &shared).await,
    }
}

async fn keep_a_desk(
    host: &Host,
    tunnel: &Tunnel,
    name: &str,
    shared: &Path,
) -> Result<(), Failure> {
    let desk = host.desk("notes").await?;
    let _serving = serve(host, SocketAddr::new(tunnel.address().into(), REPO_PORT)).await?;
    publish(
        shared,
        name,
        &serde_json::json!({
            "desk": desk.did(),
            "key": tunnel.public_key(),
            "endpoint": format!("{name}:{WIREGUARD_PORT}"),
        }),
    )?;

    let reader = wait_for(shared, "reader").await?;
    let reader = Reader {
        did: text(&reader, "did")?,
        wg_public_key: text(&reader, "key")?,
    };
    host.admit("notes", &reader).await?;
    say("admitted the reader");

    let mut evicted = false;
    for count in 1u64.. {
        let record = serde_json::json!({ "$type": NOTE, "count": count });
        desk.put_record(NOTE, "latest", fastatp::json::to_value(&record)?)
            .await?;
        if !evicted && shared.join("evict").exists() {
            host.evict("notes", &reader.did).await?;
            evicted = true;
            say(&format!("evicted the reader at {count}"));
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    Ok(())
}

async fn read_the_desk(
    host: &Host,
    tunnel: &Tunnel,
    name: &str,
    shared: &Path,
) -> Result<(), Failure> {
    publish(
        shared,
        name,
        &serde_json::json!({ "did": host.did(), "key": tunnel.public_key() }),
    )?;
    let producer = wait_for(shared, "host").await?;
    let (desk, key) = (text(&producer, "desk")?, text(&producer, "key")?);
    // outside the tunnel, on the network every container shares, the
    // host listens on nothing at all
    let lan = format!("host:{REPO_PORT}");
    match tokio::net::TcpStream::connect(&lan).await {
        Ok(_) => say(&format!("LAN OPEN at {lan}")),
        Err(refused) => say(&format!("LAN refused at {lan}: {refused}")),
    }
    host.reach(&key, text(&producer, "endpoint")?.as_str())
        .await?;

    let pace = Pace {
        first: Duration::from_secs(1),
        most: Duration::from_secs(2),
        check: Duration::from_secs(3),
        patience: Duration::from_secs(3),
    };
    let source = tunnel::source(tunnel::serves_at(&key, REPO_PORT)?, &desk);
    let watch = Watch::start(&desk, source, None, pace)?;
    let mut changes = watch.changes();
    loop {
        let following = watch.following();
        let count = {
            let copy = watch.read().await;
            copy.get_record(NOTE, "latest")?
                .and_then(|record| record.get("count").and_then(|count| count.as_integer()))
        };
        match (following.trouble, count) {
            (Some(trouble), _) => say(&format!("TROUBLE {trouble}")),
            (None, Some(count)) => say(&format!("HOLDS {count}")),
            (None, None) => say("HOLDS nothing"),
        }
        changes.changed().await?;
    }
}

fn say(line: &str) {
    println!("{line}");
}

/// Write what this peer tells the others, whole or not at all.
fn publish(shared: &Path, name: &str, said: &serde_json::Value) -> Result<(), Failure> {
    let scratch = shared.join(format!(".{name}.json"));
    std::fs::write(&scratch, said.to_string())?;
    std::fs::rename(scratch, shared.join(format!("{name}.json")))?;
    Ok(())
}

async fn wait_for(shared: &Path, name: &str) -> Result<serde_json::Value, Failure> {
    let path = shared.join(format!("{name}.json"));
    loop {
        if let Ok(said) = std::fs::read_to_string(&path) {
            return Ok(serde_json::from_str(&said)?);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn text(said: &serde_json::Value, field: &str) -> Result<String, Failure> {
    let value = said.get(field).and_then(serde_json::Value::as_str);
    Ok(value
        .ok_or_else(|| format!("no {field} was published"))?
        .to_owned())
}
