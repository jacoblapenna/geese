//! A peer's repos, served on one address.
//!
//! [`Host`] answers requests and opens no socket. This opens it: one TCP
//! listener, on the address the caller names, which for a running peer
//! is its address inside the tunnel and nothing else. There is no
//! default address, and "every address this machine has" (`0.0.0.0`,
//! `::`) is refused: the caller says where, and it is one place.
//!
//! Each request is handed to FastATP's server together with the address
//! it came from, which is how a caller is told apart: by the tunnel it
//! arrived through, never by what it says about itself.

use std::net::SocketAddr;

use axum::extract::connect_info::Connected;
use axum::serve::{IncomingStream, Listener, ListenerExt};
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::host::Host;
use crate::userspace::Userspace;

/// Why a peer could not be served.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ServeError {
    /// The address is every address the machine has, which would serve
    /// the peer outside its tunnel.
    #[error(
        "{0} is every address this machine has: a peer is served on one, the address inside \
         its tunnel"
    )]
    Everywhere(SocketAddr),
    /// The address could not be listened on.
    #[error("cannot listen on {at}: {source}")]
    Listen {
        /// The address asked for.
        at: SocketAddr,
        /// What went wrong.
        source: std::io::Error,
    },
}

/// A peer being served. Dropping it stops the listener: nothing new is
/// accepted. A connection already open, a stream among them, runs on
/// until it ends by itself or the process does.
#[derive(Debug)]
pub struct Serving {
    at: SocketAddr,
    task: JoinHandle<()>,
}

impl Serving {
    /// The address listened on: the one asked for, with the port the
    /// system chose when port 0 was asked for.
    #[must_use]
    pub fn at(&self) -> SocketAddr {
        self.at
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Serve every repo of `host` on `at`.
///
/// # Errors
///
/// When the address is every address the machine has, or cannot be
/// listened on.
pub async fn serve(host: &Host, at: SocketAddr) -> Result<Serving, ServeError> {
    if at.ip().is_unspecified() {
        return Err(ServeError::Everywhere(at));
    }
    let listen = |source| ServeError::Listen { at, source };
    let listener = TcpListener::bind(at).await.map_err(listen)?;
    let at = listener.local_addr().map_err(listen)?;
    Ok(Serving {
        at,
        task: carry(host, listener),
    })
}

/// Serve every repo of `host` on `port` of a tunnel run in this process,
/// or on a port the tunnel picks when that is 0.
///
/// # Errors
///
/// When the tunnel cannot listen on the port.
pub async fn serve_inside(
    host: &Host,
    tunnel: &Userspace,
    port: u16,
) -> Result<Serving, ServeError> {
    let asked = SocketAddr::new(tunnel.address().into(), port);
    let listen = |source| ServeError::Listen { at: asked, source };
    let listener = tunnel.listen(port).await.map_err(listen)?;
    let at = listener.local_addr().map_err(listen)?;
    // tapped so that axum hands each request the address its connection
    // came from, as it does by itself for a socket of the kernel's
    let task = carry(host, listener.tap_io(|_| {}));
    Ok(Serving { at, task })
}

fn carry<L>(host: &Host, listener: L) -> JoinHandle<()>
where
    L: Listener<Addr = SocketAddr>,
    SocketAddr: for<'a> Connected<IncomingStream<'a, L>>,
{
    // with the caller's address: without it the doorman is told nothing
    // about who is asking, and refuses every gated repo
    let service = host
        .server()
        .clone()
        .router()
        .into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move {
        // it ends when the task is aborted; a listener that fails by
        // itself has nothing left to serve
        let _ = axum::serve(listener, service).await;
    })
}
