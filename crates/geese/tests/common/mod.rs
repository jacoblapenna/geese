//! What the tests of more than one file share: the wire between two
//! peers, stood in for.
//!
//! A [`Wire`] asks a producer's server directly, arriving from the
//! address a WireGuard tunnel would give it, so FastATP's own doorman
//! decides what it may read. A test can make it lose, spoil or end what
//! it carries.

#![allow(
    dead_code,
    clippy::unwrap_used,
    reason = "each test file uses its own part of this, and a test fails by panicking"
)]

use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use fastatp::BoxFuture;
use fastatp::authz::{MemoryWireGuard, WireGuardInterface, overlay_address};
use fastatp::crypto::{SIGNING_ALGORITHM, Signer};
use fastatp::server::{
    FIREHOSE_PATH, GET_REPO_PATH, PeerServer, Request, SEQ_HEADER, Subscription,
};
use fastatp::source::{Checkpoint, FrameSource, SourceError};
use geese::host::{Host, Reader};

/// What a test can do to the wire.
#[derive(Debug, Default)]
pub struct Faults {
    /// Frames to lose before delivering one.
    pub lose: AtomicUsize,
    /// Frames to deliver as bytes that are no frame at all.
    pub spoil: AtomicUsize,
    /// Streams to end early, as a producer closing would.
    pub end: AtomicUsize,
    /// Whether the stream has gone silent: open, and carrying nothing.
    pub silent: std::sync::atomic::AtomicBool,
    /// Whether a fetch gets no answer at all.
    pub unanswered: std::sync::atomic::AtomicBool,
    /// Fetches to answer with an older copy, kept in `old`.
    pub stale: AtomicUsize,
    pub old: std::sync::Mutex<Option<Checkpoint>>,
    /// How many times the whole repo was fetched.
    pub fetches: AtomicUsize,
    /// What the source says of its connection, for a test to set.
    pub health: fastatp::source::HealthWatch,
}

fn take(count: &AtomicUsize) -> bool {
    count
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
            left.checked_sub(1)
        })
        .is_ok()
}

/// One peer's reading of a repo on `server`, through the tunnel of `key`.
pub struct Wire {
    server: PeerServer,
    from: IpAddr,
    did: String,
    cursor: Option<i64>,
    stream: Option<Subscription>,
    faults: Arc<Faults>,
}

impl Wire {
    pub fn new(host: &Host, key: &str, did: &str) -> (Wire, Arc<Faults>) {
        Wire::on(host.server().clone(), key, did)
    }

    /// As [`new`](Self::new), for a server whose host is not at hand.
    pub fn on(server: PeerServer, key: &str, did: &str) -> (Wire, Arc<Faults>) {
        let faults = Arc::new(Faults::default());
        let wire = Wire {
            server,
            from: IpAddr::V6(overlay_address(key).unwrap()),
            did: did.to_owned(),
            cursor: None,
            stream: None,
            faults: faults.clone(),
        };
        (wire, faults)
    }
}

impl FrameSource for Wire {
    fn open(&mut self) -> BoxFuture<'_, Result<(), SourceError>> {
        Box::pin(async move {
            let mut request = Request::get(FIREHOSE_PATH)
                .with_query("did", &self.did)
                .with_remote(self.from);
            if let Some(cursor) = self.cursor {
                request = request.with_query("cursor", cursor.to_string());
            }
            self.stream = Some(self.server.subscribe(&request).await);
            Ok(())
        })
    }

    fn next(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, SourceError>> {
        Box::pin(async move {
            loop {
                let Some(stream) = self.stream.as_mut() else {
                    return Ok(None);
                };
                if take(&self.faults.end) {
                    self.stream = None;
                    return Ok(None);
                }
                if self.faults.silent.load(Ordering::SeqCst) {
                    std::future::pending::<()>().await;
                }
                let Some(frame) = stream.next().await else {
                    return Ok(None);
                };
                if take(&self.faults.lose) {
                    continue;
                }
                if take(&self.faults.spoil) {
                    return Ok(Some(b"not a frame".to_vec()));
                }
                return Ok(Some(frame));
            }
        })
    }

    fn advance(&mut self, cursor: i64) {
        self.cursor = Some(cursor);
    }

    fn checkpoint<'a>(
        &'a mut self,
        did: &'a str,
    ) -> BoxFuture<'a, Result<Option<Checkpoint>, SourceError>> {
        Box::pin(async move {
            self.faults.fetches.fetch_add(1, Ordering::SeqCst);
            if self.faults.unanswered.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            let request = Request::get(GET_REPO_PATH)
                .with_query("did", did)
                .with_remote(self.from);
            let answer = self.server.handle(request).await;
            if answer.status != 200 {
                return Err(SourceError::Checkpoint {
                    url: GET_REPO_PATH.to_owned(),
                    reason: format!("status {}", answer.status),
                });
            }
            let seq = answer.header(SEQ_HEADER).unwrap().parse().unwrap();
            let fresh = Checkpoint::new(answer.body).at(seq);
            let mut old = self.faults.old.lock().unwrap();
            if take(&self.faults.stale) {
                return Ok(old.clone());
            }
            old.get_or_insert_with(|| fresh.clone());
            Ok(Some(fresh))
        })
    }

    fn close(&mut self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.stream = None;
        })
    }

    fn health(&self) -> Option<fastatp::source::HealthWatch> {
        Some(self.faults.health.clone())
    }
}

/// A peer that could be admitted somewhere: a DID and a tunnel key.
pub fn reader() -> Reader {
    Reader {
        did: Signer::generate(SIGNING_ALGORITHM).did_key(),
        wg_public_key: MemoryWireGuard::new().public_key().unwrap(),
    }
}
