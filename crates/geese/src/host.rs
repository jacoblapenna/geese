//! One peer's repos, and who may read each.
//!
//! Reading is granted for a whole repo, never for one record. So a peer
//! keeps a repo for every audience it has: the user's peer keeps one for
//! the calls to each service, one for the requests to each model, and a
//! main one nobody else reads. Geese calls such a repo a **desk**. Each desk has
//! a key of its own, minted when the desk is first opened and kept in the
//! peer's state folder, and a list of readers that is itself a set of
//! signed records in the desk.
//!
//! A [`Host`] is the peer as it serves them: one server, one WireGuard
//! interface, a front repo and any number of desks.
//!
//! - **The front repo** is the peer's own identity, and every peer that
//!   can reach this host at all can read it. Nothing private goes there.
//! - **A desk** is read only by the peers admitted to it, and each is
//!   told apart by the tunnel it arrives through. A reader of one desk
//!   cannot read the next.
//!
//! Admission is two things kept the same: a capability record in the
//! desk, which is the user-visible, signed reason, and a peer on the
//! WireGuard interface, which is the teeth. [`Host::admit`] and
//! [`Host::evict`] change both, record first, and [`Host::reconcile`]
//! makes the interface match the records again after a crash.

use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv6Addr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fastatp::authz::{
    AuthzError, Grant, Reconciler, WireGuardInterface, WireGuardPeer, live_capabilities,
};
use fastatp::repo::{Repo, RepoError};
use fastatp::resolver::KeyResolver;
use fastatp::server::{Hosting, PeerServer, PeerServerError, RepoHandle};
use thiserror::Error;
use tokio::sync::Mutex;

use crate::identity::{self, OpenError};

/// The folder, inside a peer's state folder, that holds its desks.
const DESKS: &str = "desks";

/// Why a host could not be opened or changed.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum HostError {
    /// A key or a repo in the state folder could not be opened.
    #[error(transparent)]
    Open(#[from] OpenError),
    /// A repo in the state folder could not be read.
    #[error(transparent)]
    Repo(#[from] RepoError),
    /// The server would not host a repo.
    #[error(transparent)]
    Server(#[from] PeerServerError),
    /// A capability could not be written, or the interface would not take
    /// a change.
    #[error(transparent)]
    Authz(#[from] AuthzError),
    /// The state folder could not be read.
    #[error("the state folder {path} cannot be read: {source}")]
    Folder {
        /// The folder.
        path: PathBuf,
        /// What the file system said.
        source: std::io::Error,
    },
    /// A desk was named with something other than lower-case letters,
    /// digits and hyphens.
    #[error(
        "{0:?} is not a desk name: use 1 to 80 lower-case letters, digits and hyphens, \
         starting with a letter or digit"
    )]
    DeskName(String),
    /// No desk of that name is open on this host.
    #[error("this peer has no desk named {0:?}")]
    NoDesk(String),
    /// A reader was named by something that is not a `did:key`.
    #[error("{0} is not a did:key, and every Geese peer is one")]
    NotAKey(String),
}

/// A peer that may read a desk: who it is, and the WireGuard key its
/// tunnel is made with.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Reader {
    /// The peer's DID.
    pub did: String,
    /// The public key of the peer's WireGuard interface.
    pub wg_public_key: String,
}

/// What [`Host::reconcile`] changed on the interface.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reconciled {
    /// The WireGuard keys put on the interface.
    pub added: Vec<String>,
    /// The WireGuard keys taken off it.
    pub removed: Vec<String>,
}

/// One peer as it serves its repos. See the module.
pub struct Host {
    did: String,
    state: PathBuf,
    server: PeerServer,
    interface: Arc<dyn WireGuardInterface>,
    desks: std::sync::Mutex<BTreeMap<String, RepoHandle>>,
    /// The peers this one reaches out to: each WireGuard key, and where
    /// it is sent to. They are on the interface for this peer's own
    /// reading, and no desk explains them.
    reached: std::sync::Mutex<BTreeMap<String, Option<String>>>,
    /// One change to who is admitted at a time, across every desk: they
    /// share the one interface.
    admitting: Mutex<()>,
}

impl std::fmt::Debug for Host {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Host")
            .field("did", &self.did)
            .field("state", &self.state)
            .field("desks", &self.desks().into_keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl Host {
    /// Open the peer kept in `state`, serving its front repo and every
    /// desk it has opened before, and make `interface` match the readers
    /// those desks name.
    ///
    /// # Errors
    ///
    /// When the state folder, a key or a repo in it cannot be opened, or
    /// the interface cannot be read or changed.
    pub async fn open(
        state: &Path,
        interface: impl WireGuardInterface + 'static,
    ) -> Result<Host, HostError> {
        let front = open_repo(state).await?;
        let did = front.did().to_owned();
        // a caller is named by the tunnel it arrives through, and by
        // nothing a request says about itself
        let server = PeerServer::builder(front).tunnel_callers().build();
        let host = Host {
            did,
            state: state.to_owned(),
            server,
            interface: Arc::new(interface),
            desks: std::sync::Mutex::default(),
            reached: std::sync::Mutex::default(),
            admitting: Mutex::new(()),
        };
        for name in kept_desks(state)? {
            host.host_desk(&name).await?;
        }
        host.reconcile().await?;
        Ok(host)
    }

    /// This peer's DID: its front repo's.
    #[must_use]
    pub fn did(&self) -> &str {
        &self.did
    }

    /// The server that answers for every repo here. It opens no socket:
    /// whoever runs the peer serves its router on the tunnel interface.
    #[must_use]
    pub fn server(&self) -> &PeerServer {
        &self.server
    }

    /// The front repo. Every peer admitted to any desk here can read it.
    #[must_use]
    pub fn front(&self) -> RepoHandle {
        self.server.primary()
    }

    /// The public key of this peer's WireGuard interface: what another
    /// peer admits this one by.
    ///
    /// # Errors
    ///
    /// When the interface cannot say its key.
    pub fn wg_public_key(&self) -> Result<String, HostError> {
        Ok(self.interface.public_key()?)
    }

    /// Reach out to the peer whose interface has the key
    /// `wg_public_key`: put the key on the interface for that peer's own
    /// address and, if it gave an `endpoint` (`host:port`, the
    /// operator's to name), say where to send to. Answers with that
    /// peer's address inside the tunnel. The other peer has to have
    /// admitted this one's key, or it answers nothing.
    ///
    /// A peer that gave no endpoint is not sent to until it has sent
    /// first. If it was reached at one before, that one is forgotten
    /// with it: the key is taken off the interface and put back.
    ///
    /// The key then stays on the interface whatever the desks say:
    /// evicting that peer as a reader leaves this peer's own way to it
    /// alone, and a reconcile puts it back if it has gone. It is not
    /// kept across a restart: a peer says whom it reaches each time it
    /// starts.
    ///
    /// # Errors
    ///
    /// When the key is not a WireGuard key, an endpoint is given that
    /// is not `host:port`, or the interface refuses. A peer that was not on the
    /// interface before is not left on it.
    pub async fn reach<'a>(
        &self,
        wg_public_key: &str,
        endpoint: impl Into<Option<&'a str>>,
    ) -> Result<Ipv6Addr, HostError> {
        let endpoint = endpoint.into();
        let peer = WireGuardPeer::new(wg_public_key).map_err(AuthzError::from)?;
        let address = peer.tunnel_ip().map_err(AuthzError::from)?;
        let allowed_ips = peer.allowed_ips().map_err(AuthzError::from)?;
        // with every other change to the interface, so that no reconcile
        // sees the key on it before it is known to be reached
        let _one_at_a_time = self.admitting.lock().await;
        let was_there = self.interface.peers()?.contains_key(wg_public_key);
        let sent_to = self.reached().get(wg_public_key).cloned().flatten();
        // if the key cannot be put back now, it is still one this peer
        // reaches, and the next reconcile puts it back
        if endpoint.is_none() && sent_to.is_some() {
            self.interface.remove_peer(wg_public_key)?;
        }
        self.interface.add_peer(wg_public_key, &allowed_ips)?;
        let told = endpoint.map_or(Ok(()), |at| self.interface.set_endpoint(wg_public_key, at));
        if let Err(refused) = told {
            if !was_there {
                self.interface.remove_peer(wg_public_key)?;
            }
            return Err(refused.into());
        }
        let mut reached = self.reached.lock().unwrap_or_else(|p| p.into_inner());
        reached.insert(wg_public_key.to_owned(), endpoint.map(str::to_owned));
        Ok(address)
    }

    fn reached(&self) -> BTreeMap<String, Option<String>> {
        self.reached
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// The desks open here: each name, and its repo's DID.
    #[must_use]
    pub fn desks(&self) -> BTreeMap<String, String> {
        let desks = self.desks.lock().unwrap_or_else(|p| p.into_inner());
        desks
            .iter()
            .map(|(name, handle)| (name.clone(), handle.did().to_owned()))
            .collect()
    }

    /// The desk of this name, opened if it is new. A new desk has a key of
    /// its own and no readers.
    ///
    /// # Errors
    ///
    /// For a name that is not a desk name, and when the desk's key or
    /// repo cannot be made or opened.
    pub async fn desk(&self, name: &str) -> Result<RepoHandle, HostError> {
        if let Some(handle) = self.open_desk(name) {
            return Ok(handle);
        }
        if !is_desk_name(name) {
            return Err(HostError::DeskName(name.to_owned()));
        }
        let _one_at_a_time = self.admitting.lock().await;
        // another task may have opened it while this one waited
        if let Some(handle) = self.open_desk(name) {
            return Ok(handle);
        }
        self.host_desk(name).await
    }

    fn open_desk(&self, name: &str) -> Option<RepoHandle> {
        let desks = self.desks.lock().unwrap_or_else(|p| p.into_inner());
        desks.get(name).cloned()
    }

    fn needed_desk(&self, name: &str) -> Result<RepoHandle, HostError> {
        self.open_desk(name)
            .ok_or_else(|| HostError::NoDesk(name.to_owned()))
    }

    /// Mint or load the desk's key and repo, and serve it gated.
    async fn host_desk(&self, name: &str) -> Result<RepoHandle, HostError> {
        let repo = open_repo(&self.state.join(DESKS).join(name)).await?;
        let handle = self.server.register(repo, Hosting::gated()).await?;
        let mut desks = self.desks.lock().unwrap_or_else(|p| p.into_inner());
        desks.insert(name.to_owned(), handle.clone());
        Ok(handle)
    }

    /// Who may read the desk of this name, by the capability records in
    /// it.
    ///
    /// # Errors
    ///
    /// When no desk of that name is open here.
    pub async fn readers(&self, desk: &str) -> Result<Vec<Reader>, HostError> {
        Ok(readers_of(&self.needed_desk(desk)?).await)
    }

    /// Let `reader` read the desk of this name: sign a capability for it
    /// in the desk, then put its key on the interface. Admitting a reader
    /// again with another key replaces the first.
    ///
    /// # Errors
    ///
    /// When no desk of that name is open here, the reader is not a
    /// `did:key`, or its WireGuard key is not one. Nothing is written
    /// then.
    pub async fn admit(&self, desk: &str, reader: &Reader) -> Result<(), HostError> {
        let handle = self.needed_desk(desk)?;
        if !identity::is_key(&reader.did) {
            return Err(HostError::NotAKey(reader.did.clone()));
        }
        let _one_at_a_time = self.admitting.lock().await;
        let pinned = self.keys_admitted_outside(desk).await;
        self.reconciler(handle, pinned)
            .grant(&reader.did, Grant::by_key(&reader.wg_public_key))
            .await?;
        Ok(())
    }

    /// Stop `did` reading the desk of this name: delete its capability,
    /// leaving a revocation record that says so, then take its key off
    /// the interface unless another desk here still admits that key or
    /// this peer reaches out to it.
    /// Answers whether it was a reader.
    ///
    /// From here on the reader is refused whatever it asks of this desk.
    /// A stream it already had open is ended by its tunnel going, and
    /// its tunnel stays while another desk here still admits its key, or
    /// while this peer reaches out to it ([`reach`](Self::reach)). Such
    /// a reader keeps that stream until it breaks: FastATP checks a
    /// reader when a stream opens and not again (`FINDINGS.md`,
    /// workaround 10).
    ///
    /// # Errors
    ///
    /// When no desk of that name is open here, or the record or the
    /// interface cannot be changed.
    pub async fn evict(&self, desk: &str, did: &str) -> Result<bool, HostError> {
        let handle = self.needed_desk(desk)?;
        let _one_at_a_time = self.admitting.lock().await;
        let pinned = self.keys_admitted_outside(desk).await;
        let revoked = self
            .reconciler(handle, pinned)
            .revoke(did, "evicted")
            .await?;
        Ok(revoked.is_some())
    }

    /// Make the interface's peers exactly the readers the desks name,
    /// beside the peers this one reaches out to: add the readers
    /// missing, remove the keys nothing explains. Run when
    /// the host opens, and on a timer of the caller's own.
    ///
    /// # Errors
    ///
    /// When the interface cannot be read or changed.
    pub async fn reconcile(&self) -> Result<Reconciled, HostError> {
        let _one_at_a_time = self.admitting.lock().await;
        let mut wanted: BTreeMap<String, String> = BTreeMap::new();
        for (name, _) in self.desks() {
            let Some(handle) = self.open_desk(&name) else {
                continue;
            };
            for reader in readers_of(&handle).await {
                // a key that derives no address admits nobody
                let allowed = WireGuardPeer::new(reader.wg_public_key.as_str())
                    .and_then(|peer| peer.allowed_ips());
                if let Ok(allowed_ips) = allowed {
                    wanted.insert(reader.wg_public_key, allowed_ips);
                }
            }
        }
        let reached = self.reached();
        let held = self.interface.peers()?;
        let mut changed = Reconciled::default();
        for (key, allowed_ips) in &wanted {
            if held.get(key) != Some(allowed_ips) {
                self.interface.add_peer(key, allowed_ips)?;
                changed.added.push(key.clone());
            }
        }
        // a peer this one reaches that has gone from the interface is
        // put back, with where it is sent to
        for (key, endpoint) in &reached {
            if held.contains_key(key) || wanted.contains_key(key) {
                continue;
            }
            let allowed = WireGuardPeer::new(key.as_str()).and_then(|peer| peer.allowed_ips());
            if let Ok(allowed_ips) = allowed {
                self.interface.add_peer(key, &allowed_ips)?;
                changed.added.push(key.clone());
            }
            if let Some(endpoint) = endpoint {
                self.interface.set_endpoint(key, endpoint)?;
            }
        }
        let stray = |key: &&String| !wanted.contains_key(*key) && !reached.contains_key(*key);
        for key in held.keys().filter(stray) {
            self.interface.remove_peer(key)?;
            changed.removed.push(key.clone());
        }
        Ok(changed)
    }

    /// The WireGuard keys admitted by every desk but this one, and the
    /// keys this peer reaches out to. A change to one desk must leave
    /// them on the interface: FastATP's reconciler
    /// knows one repo, and the interface is shared by all.
    async fn keys_admitted_outside(&self, desk: &str) -> BTreeSet<String> {
        let mut keys: BTreeSet<String> = self.reached().into_keys().collect();
        for (name, _) in self.desks() {
            if name == desk {
                continue;
            }
            if let Some(handle) = self.open_desk(&name) {
                keys.extend(
                    readers_of(&handle)
                        .await
                        .into_iter()
                        .map(|r| r.wg_public_key),
                );
            }
        }
        keys
    }

    fn reconciler(&self, desk: RepoHandle, pinned: BTreeSet<String>) -> Reconciler {
        Reconciler::new(desk, self.interface.clone(), KeyResolver).pinned(pinned)
    }
}

/// The readers a desk's live capability records name.
async fn readers_of(desk: &RepoHandle) -> Vec<Reader> {
    let repo = desk.repo().await;
    let now = crate::clock::micros_now();
    live_capabilities(&repo, now)
        .into_iter()
        .filter_map(|(did, (_, capability))| {
            Some(Reader {
                did,
                wg_public_key: capability.wg_public_key?,
            })
        })
        .collect()
}

/// The repo kept in a state folder, with its key, minted if the folder is
/// new.
async fn open_repo(state: &Path) -> Result<Repo, HostError> {
    let identity = identity::open(state).await?;
    let signer = Some(identity.signer().clone());
    Ok(Repo::open(identity.did(), signer, identity.storage().clone()).await?)
}

/// Lower-case letters, digits and hyphens: a name that is safe as a
/// folder and reads the same everywhere.
fn is_desk_name(name: &str) -> bool {
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    // a peer's name, which is 64 at most, and a word before it
    (1..=80).contains(&name.len())
        && name.starts_with(plain)
        && name.chars().all(|c| plain(c) || c == '-')
}

/// The names of the desks a state folder holds, in order.
fn kept_desks(state: &Path) -> Result<Vec<String>, HostError> {
    let folder = state.join(DESKS);
    let unreadable = |source| HostError::Folder {
        path: folder.clone(),
        source,
    };
    let entries = match std::fs::read_dir(&folder) {
        Ok(entries) => entries,
        Err(none) if none.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(unreadable(source)),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(unreadable)?;
        if !entry.file_type().map_err(unreadable)?.is_dir() {
            continue;
        }
        // anything else in the folder is not a desk this code made
        if let Some(name) = entry.file_name().to_str().filter(|name| is_desk_name(name)) {
            names.push(name.to_owned());
        }
    }
    names.sort();
    Ok(names)
}
