//! A peer's repos, served on one address.
//!
//! [`Host`] answers requests and opens no socket. This opens it: one TCP
//! listener, on the address the caller names, which for a running peer
//! is its address inside the tunnel and nothing else. There is no
//! default address and no way to ask for every interface by accident:
//! the caller says where.
//!
//! Each request is handed to FastATP's server together with the address
//! it came from, which is how a caller is told apart: by the tunnel it
//! arrived through, never by what it says about itself.

use std::net::SocketAddr;

use thiserror::Error;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::host::Host;

/// Why a peer could not be served.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ServeError {
    /// The address could not be listened on.
    #[error("cannot listen on {at}: {source}")]
    Listen {
        /// The address asked for.
        at: SocketAddr,
        /// What went wrong.
        source: std::io::Error,
    },
}

/// A peer being served. Dropping it stops the listener and every
/// connection it has open.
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
/// When the address cannot be listened on.
pub async fn serve(host: &Host, at: SocketAddr) -> Result<Serving, ServeError> {
    let listen = |source| ServeError::Listen { at, source };
    let listener = TcpListener::bind(at).await.map_err(listen)?;
    let at = listener.local_addr().map_err(listen)?;
    // with the caller's address: without it the doorman is told nothing
    // about who is asking, and refuses every gated repo
    let service = host
        .server()
        .clone()
        .router()
        .into_make_service_with_connect_info::<SocketAddr>();
    let task = tokio::spawn(async move {
        // it ends when the task is dropped; a listener that fails by
        // itself has nothing left to serve
        let _ = axum::serve(listener, service).await;
    });
    Ok(Serving { at, task })
}
