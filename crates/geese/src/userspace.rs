//! A WireGuard tunnel inside this process.
//!
//! [`Tunnel`](crate::tunnel::Tunnel) asks the kernel for an interface,
//! which takes `CAP_NET_ADMIN`: root, or a password. A peer that is an
//! app someone starts with a double-click has neither, and a phone has
//! no such interface to ask for. [`Userspace`] is the same tunnel with
//! nothing asked of the machine but a UDP socket: WireGuard itself and
//! the TCP/IP stack for what it carries both run here, on one thread.
//!
//! It keeps its key where the kernel's tunnel does, has the same
//! address inside the tunnel, and is the same thing to FastATP (a
//! [`WireGuardInterface`]) and to the peer at the other end, which
//! cannot tell the two apart.
//!
//! What differs is that the kernel knows nothing of it, so nothing
//! reaches it through an ordinary socket:
//!
//! - It is served on with [`Userspace::listen`]. Each connection says
//!   which tunnel address it came from, and a packet from an address its
//!   sender's key was not admitted with never arrives.
//! - It is read through with [`Userspace::forward`]. FastATP's source
//!   dials an address, so one on loopback is listened on and every
//!   connection to it is carried into the tunnel. This exists because
//!   that source cannot be handed a connection: while it listens, any
//!   program on this machine can read through the tunnel as this peer,
//!   which a kernel interface allows as well.

use std::collections::BTreeMap;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::mpsc as reply;
use std::task::{Context, Poll};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use fastatp::authz::{AuthzError, WireGuardInterface, overlay_address};
use fastatp::source::{Checkpoint, FrameSource, SourceError, WebSocketSource};
use futures_core::future::BoxFuture;
use gotatun::device::{Device, DeviceBuilder, Peer};
use gotatun::packet::{Ip, Packet, PacketBufPool};
use gotatun::tun::{IpRecv, IpSend, MtuWatcher};
use gotatun::udp::socket::UdpSocketFactory;
use gotatun::x25519::{PublicKey, StaticSecret};
use ipnetwork::IpNetwork;
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, JoinSet};
use tokio_smoltcp::device::AsyncDevice;
use tokio_smoltcp::smoltcp::iface::Config;
use tokio_smoltcp::smoltcp::phy::{DeviceCapabilities, Medium};
use tokio_smoltcp::smoltcp::wire::{HardwareAddress, IpAddress, IpCidr};
use tokio_smoltcp::{Net, NetConfig, TcpListener, TcpStream};

use crate::connect::Hello;
use crate::peer::{Ground, PeerError};
use crate::tunnel::{self, KEY_FILE, TunnelError, keep_key};

/// How often a peer that reached out says it is still there, in seconds.
const KEEPALIVE: u16 = 25;

/// The largest packet the tunnel carries: WireGuard's own default.
const MTU: u16 = 1420;

/// How many packets wait between WireGuard and the stack. One that finds
/// no room is dropped, as a network drops it, and TCP sends it again.
const WAITING: usize = 256;

type Asked<T> = reply::Sender<Result<T, AuthzError>>;
type Wg = Device<(UdpSocketFactory, Up, Down)>;

/// What the tunnel's thread is asked to do to its peer list.
enum Ask {
    Peers(Asked<BTreeMap<String, String>>),
    Add(String, String, Asked<()>),
    Remove(String, Asked<()>),
    Endpoint(String, String, Asked<()>),
}

/// This peer's WireGuard tunnel, run in this process. See the module.
///
/// It is up for as long as a copy of this is kept, or a [`Listener`] or
/// a [`Forward`] made from it.
#[derive(Clone)]
pub struct Userspace {
    public_key: String,
    address: Ipv6Addr,
    port: u16,
    net: Arc<Net>,
    asks: mpsc::UnboundedSender<Ask>,
}

impl std::fmt::Debug for Userspace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Userspace")
            .field("public_key", &self.public_key)
            .field("address", &self.address)
            .field("port", &self.port)
            .finish_non_exhaustive()
    }
}

impl Userspace {
    /// Bring the tunnel up for the peer kept in `state`, listening for
    /// other peers on UDP port `listen_port`, or on one the system picks
    /// when that is 0.
    ///
    /// # Errors
    ///
    /// When the key cannot be kept in or read from the state folder, or
    /// the UDP port cannot be listened on.
    pub fn up(state: &Path, listen_port: u16) -> Result<Userspace, TunnelError> {
        let key_file = state.join(KEY_FILE);
        let key = |source| TunnelError::Key {
            path: key_file.clone(),
            source,
        };
        if !key_file.exists() {
            let mut private = [0u8; 32];
            getrandom::fill(&mut private).map_err(|error| key(io::Error::other(error)))?;
            keep_key(&key_file, &STANDARD.encode(private)).map_err(key)?;
        }
        let kept = std::fs::read_to_string(&key_file).map_err(key)?;
        let private = key_bytes(&kept).ok_or_else(|| {
            let why = "it does not hold a WireGuard private key";
            key(io::Error::new(io::ErrorKind::InvalidData, why))
        })?;
        let private = StaticSecret::from(private);
        let public_key = STANDARD.encode(PublicKey::from(&private).as_bytes());
        let address = overlay_address(&public_key).map_err(AuthzError::from)?;

        let inside = |why: String| TunnelError::Inside(why);
        let (started, starting) = reply::channel();
        let (asks, asked) = mpsc::unbounded_channel();
        std::thread::Builder::new()
            .name("geese-tunnel".to_owned())
            .spawn(move || run(private, address, listen_port, &started, asked))
            .map_err(|error| inside(error.to_string()))?;
        let (net, port) = starting
            .recv()
            .map_err(|_| inside("its thread stopped".to_owned()))?
            .map_err(inside)?;
        Ok(Userspace {
            public_key,
            address,
            port,
            net: Arc::new(net),
            asks,
        })
    }

    /// The tunnel's public key: what another peer admits this one by.
    #[must_use]
    pub fn public_key(&self) -> &str {
        &self.public_key
    }

    /// This peer's address inside the tunnel: where it serves its repos.
    #[must_use]
    pub fn address(&self) -> Ipv6Addr {
        self.address
    }

    /// The UDP port other peers send to.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Listen on `port` at this peer's address inside the tunnel, or on
    /// one the stack picks when that is 0.
    ///
    /// # Errors
    ///
    /// When the stack cannot listen on it.
    pub async fn listen(&self, port: u16) -> io::Result<Listener> {
        let asked = SocketAddr::new(self.address.into(), port);
        let listener = self.net.tcp_bind(asked).await?;
        Ok(Listener {
            // the port the stack picked, when it was asked for any
            at: listener.local_addr()?,
            listener,
            _tunnel: self.clone(),
        })
    }

    /// Listen on a loopback port the system picks, and carry every
    /// connection made to it through the tunnel to `to`. See the module
    /// for why this exists and what it costs.
    ///
    /// # Errors
    ///
    /// When no loopback port can be listened on.
    pub fn forward(&self, to: SocketAddr) -> io::Result<Forward> {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let listener = tokio::net::TcpListener::from_std(listener)?;
        let at = listener.local_addr()?;
        let net = self.net.clone();
        let task = tokio::spawn(async move {
            // carried connections end with the forwarder: they are this
            // task's, and are dropped with it
            let mut carried = JoinSet::new();
            loop {
                let Ok((mut near, _)) = listener.accept().await else {
                    // nothing was accepted: listen on, and not in a spin
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                };
                let net = net.clone();
                carried.spawn(async move {
                    if let Ok(mut far) = net.tcp_connect(to).await {
                        let _ = tokio::io::copy_bidirectional(&mut near, &mut far).await;
                    }
                });
                // those that ended are let go of
                while carried.try_join_next().is_some() {}
            }
        });
        Ok(Forward {
            at,
            task,
            _tunnel: self.clone(),
        })
    }

    fn ask<T>(&self, ask: impl FnOnce(Asked<T>) -> Ask) -> Result<T, AuthzError> {
        let stopped = || AuthzError::Enforcement("the tunnel has stopped".to_owned());
        let (answer, answered) = reply::channel();
        self.asks.send(ask(answer)).map_err(|_| stopped())?;
        answered.recv().map_err(|_| stopped())?
    }
}

/// The tunnel as FastATP changes it: a reader's key put on when a desk
/// admits it, and taken off when the last desk lets it go.
impl WireGuardInterface for Userspace {
    fn peers(&self) -> Result<BTreeMap<String, String>, AuthzError> {
        self.ask(Ask::Peers)
    }

    fn add_peer(&self, public_key: &str, allowed_ips: &str) -> Result<(), AuthzError> {
        self.ask(|answer| Ask::Add(public_key.to_owned(), allowed_ips.to_owned(), answer))
    }

    fn remove_peer(&self, public_key: &str) -> Result<(), AuthzError> {
        self.ask(|answer| Ask::Remove(public_key.to_owned(), answer))
    }

    fn public_key(&self) -> Result<String, AuthzError> {
        Ok(self.public_key.clone())
    }

    fn set_endpoint(&self, public_key: &str, endpoint: &str) -> Result<(), AuthzError> {
        self.ask(|answer| Ask::Endpoint(public_key.to_owned(), endpoint.to_owned(), answer))
    }
}

/// Another peer's repo is read through the tunnel: FastATP's own source,
/// dialling a forwarder that is kept for as long as the source is.
impl Ground for Userspace {
    type Source = Forwarded;

    fn source(&self, peer: &Hello) -> Result<Forwarded, PeerError> {
        let at = tunnel::serves_at(&peer.wg_public_key, peer.serve_port)?;
        let forward = self
            .forward(at)
            .map_err(|error| TunnelError::Inside(error.to_string()))?;
        Ok(Forwarded {
            source: tunnel::source(forward.at(), &peer.repo),
            _forward: forward,
        })
    }
}

/// A port inside the tunnel, listened on. A connection is handed over
/// with the tunnel address it came from.
pub struct Listener {
    listener: TcpListener,
    at: SocketAddr,
    _tunnel: Userspace,
}

impl axum::serve::Listener for Listener {
    type Io = TcpStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (TcpStream, SocketAddr) {
        loop {
            match self.listener.accept().await {
                Ok(connection) => return connection,
                // nothing was accepted: listen on, and not in a spin
                Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.at)
    }
}

/// A loopback address whose connections are carried through the tunnel.
/// Dropping it stops the listening and ends what it was carrying.
#[derive(Debug)]
pub struct Forward {
    at: SocketAddr,
    task: JoinHandle<()>,
    _tunnel: Userspace,
}

impl Forward {
    /// The loopback address listened on.
    #[must_use]
    pub fn at(&self) -> SocketAddr {
        self.at
    }
}

impl Drop for Forward {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// FastATP's source for another peer's repo, and the forwarder it reads
/// through.
#[derive(Debug)]
pub struct Forwarded {
    source: WebSocketSource,
    _forward: Forward,
}

impl FrameSource for Forwarded {
    fn open(&mut self) -> BoxFuture<'_, Result<(), SourceError>> {
        self.source.open()
    }

    fn next(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, SourceError>> {
        self.source.next()
    }

    fn advance(&mut self, cursor: i64) {
        self.source.advance(cursor);
    }

    fn checkpoint<'a>(
        &'a mut self,
        did: &'a str,
    ) -> BoxFuture<'a, Result<Option<Checkpoint>, SourceError>> {
        self.source.checkpoint(did)
    }

    fn close(&mut self) -> BoxFuture<'_, ()> {
        self.source.close()
    }
}

/// The 32 bytes a WireGuard key is, from how it is written.
fn key_bytes(written: &str) -> Option<[u8; 32]> {
    STANDARD.decode(written.trim()).ok()?.try_into().ok()
}

/// The tunnel's thread: WireGuard, the stack, and the peer list, until
/// nothing asks any more.
fn run(
    private: StaticSecret,
    address: Ipv6Addr,
    port: u16,
    started: &reply::Sender<Result<(Net, u16), String>>,
    mut asked: mpsc::UnboundedReceiver<Ask>,
) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let _ = started.send(Err(error.to_string()));
            return;
        }
    };
    runtime.block_on(async {
        let (up, risen) = mpsc::channel(WAITING);
        let (down, sunk) = mpsc::channel(WAITING);
        let built = DeviceBuilder::new()
            .with_default_udp()
            .with_ip_pair(Up(up), Down(sunk))
            .build()
            .await;
        let mut device = match built {
            Ok(device) => device,
            Err(error) => {
                let _ = started.send(Err(error.to_string()));
                return;
            }
        };
        // the key and the port together: the UDP socket is bound once,
        // and a port the system picked is known from here on
        let bound = device.write(async |device| {
            device.set_listen_port(port);
            device.set_private_key(private).await;
        });
        if let Err(error) = bound.await {
            let _ = started.send(Err(format!("UDP port {port}: {error}")));
            return;
        }
        let port = device.read(async |device| device.listen_port()).await;

        let mut capabilities = DeviceCapabilities::default();
        capabilities.medium = Medium::Ip;
        capabilities.max_transmission_unit = usize::from(MTU);
        let wire = Wire {
            risen,
            down,
            capabilities,
        };
        // the whole overlay is on this link: any admitted peer's address
        // is reached through it
        let on_link = IpCidr::new(IpAddress::Ipv6(address), 64);
        let config = NetConfig::new(Config::new(HardwareAddress::Ip), on_link, Vec::new());
        if started.send(Ok((Net::new(wire, config), port))).is_err() {
            return;
        }

        let mut held = BTreeMap::new();
        while let Some(ask) = asked.recv().await {
            match ask {
                Ask::Peers(answer) => drop(answer.send(Ok(held.clone()))),
                Ask::Add(key, allowed, answer) => {
                    drop(answer.send(add(&mut device, &mut held, key, allowed).await));
                }
                Ask::Remove(key, answer) => {
                    drop(answer.send(remove(&mut device, &mut held, &key).await));
                }
                Ask::Endpoint(key, endpoint, answer) => {
                    drop(answer.send(send_to(&mut device, &held, &key, &endpoint).await));
                }
            }
        }
    });
}

fn refused(why: impl std::fmt::Display) -> AuthzError {
    AuthzError::Enforcement(why.to_string())
}

fn public(key: &str) -> Result<PublicKey, AuthzError> {
    // FastATP's own check of a key first, for its own words about one
    overlay_address(key)?;
    let bytes = key_bytes(key).ok_or_else(|| refused(format!("{key:?} is not a public key")))?;
    Ok(PublicKey::from(bytes))
}

async fn add(
    device: &mut Wg,
    held: &mut BTreeMap<String, String>,
    key: String,
    allowed: String,
) -> Result<(), AuthzError> {
    let public = public(&key)?;
    let networks = allowed
        .split(',')
        .map(|network| network.trim().parse::<IpNetwork>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| refused(format!("allowed addresses {allowed:?}: {error}")))?;
    if held.contains_key(&key) {
        // the peer stays as it is, where it is sent to included
        let change = device.modify_peer(&public, |peer| {
            peer.clear_allowed_ips();
            peer.add_allowed_ips(networks);
        });
        change.await.map_err(refused)?;
    } else {
        let peer = Peer::new(public).with_allowed_ips(networks);
        device.add_peer(peer).await.map_err(refused)?;
    }
    held.insert(key, allowed);
    Ok(())
}

async fn remove(
    device: &mut Wg,
    held: &mut BTreeMap<String, String>,
    key: &str,
) -> Result<(), AuthzError> {
    // off the tunnel first: a peer it still carries is still listed
    if held.contains_key(key) {
        device.remove_peer(&public(key)?).await.map_err(refused)?;
        held.remove(key);
    }
    Ok(())
}

async fn send_to(
    device: &mut Wg,
    held: &BTreeMap<String, String>,
    key: &str,
    endpoint: &str,
) -> Result<(), AuthzError> {
    let public = public(key)?;
    if !held.contains_key(key) {
        return Err(refused(format!("{key} is not a peer of this tunnel")));
    }
    let nowhere = |why: String| refused(format!("endpoint {endpoint:?}: {why}"));
    let at = tokio::net::lookup_host(endpoint)
        .await
        .map_err(|error| nowhere(error.to_string()))?
        .next()
        .ok_or_else(|| nowhere("the name has no address".to_owned()))?;
    let change = device.modify_peer(&public, |peer| {
        peer.set_endpoint(Some(at));
        // the side that reached out keeps the path open, so the other
        // can send to it whenever it has something
        peer.set_keepalive(Some(KEEPALIVE));
    });
    change.await.map_err(refused)?;
    Ok(())
}

/// Packets WireGuard took out of the tunnel, on their way up to the
/// stack.
struct Up(mpsc::Sender<Vec<u8>>);

impl IpSend for Up {
    async fn send(&mut self, packet: Packet<Ip>) -> io::Result<()> {
        let _ = self.0.try_send(packet.into_bytes().to_vec());
        Ok(())
    }
}

/// Packets the stack sent, on their way down into the tunnel.
struct Down(mpsc::Receiver<Vec<u8>>);

impl IpRecv for Down {
    async fn recv<'a>(
        &'a mut self,
        _pool: &mut PacketBufPool,
    ) -> io::Result<impl Iterator<Item = Packet<Ip>> + Send + 'a> {
        loop {
            let sent = self.0.recv().await.ok_or(io::ErrorKind::BrokenPipe)?;
            // the stack writes whole IP packets: one that is not is let go
            if let Ok(packet) = Packet::from_bytes(sent.as_slice().into()).try_into_ip() {
                return Ok(std::iter::once(packet));
            }
        }
    }

    fn mtu(&self) -> MtuWatcher {
        MtuWatcher::new(MTU)
    }
}

/// The stack's network device: the two queues to and from WireGuard.
struct Wire {
    risen: mpsc::Receiver<Vec<u8>>,
    down: mpsc::Sender<Vec<u8>>,
    capabilities: DeviceCapabilities,
}

impl futures_core::Stream for Wire {
    type Item = io::Result<Vec<u8>>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.risen.poll_recv(cx).map(|packet| packet.map(Ok))
    }
}

impl futures_sink::Sink<Vec<u8>> for Wire {
    type Error = io::Error;

    fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn start_send(self: Pin<&mut Self>, packet: Vec<u8>) -> io::Result<()> {
        let _ = self.down.try_send(packet);
        Ok(())
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl AsyncDevice for Wire {
    fn capabilities(&self) -> &DeviceCapabilities {
        &self.capabilities
    }
}
