//! A peer's identity: a key of its own, minted on first boot.
//!
//! Every Geese peer is a `did:key`. The name is the public key, so nothing
//! is registered anywhere, no domain is needed, and nobody has to be asked.
//! The key is minted the first time a peer starts and kept in that peer's
//! state folder, which the operator mounts from the host. Starting again
//! with the same folder is the same peer. An empty folder is a new peer,
//! and every capability that named the old one no longer applies.
//!
//! No peer's key is ever handed to another peer. A repo is written by one
//! key, its owner's.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use fastatp::identity::{Identity, IdentityError};
use thiserror::Error;

/// Why a peer's identity could not be minted or loaded.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum OpenError {
    /// The state folder could not be created or secured.
    #[error("the state folder {path} cannot be used: {source}")]
    Folder {
        /// The folder asked for.
        path: PathBuf,
        /// What the file system said.
        source: io::Error,
    },
    /// FastATP could not mint or load the identity in the folder.
    #[error("the identity in {path} cannot be opened: {source}")]
    Identity {
        /// The folder asked for.
        path: PathBuf,
        /// What FastATP said.
        source: Box<IdentityError>,
    },
    /// The folder holds an identity that is not a `did:key`.
    #[error(
        "the state folder {path} holds {did}, and a Geese peer is always a did:key. Give this \
         peer a state folder of its own."
    )]
    NotAKey {
        /// The folder asked for.
        path: PathBuf,
        /// The identity found there.
        did: String,
    },
}

/// Open the peer whose state is kept in `state`: mint it if the folder is
/// new or empty, load it otherwise.
///
/// A folder this creates is readable by its owner alone, and so is the key
/// file inside it.
///
/// # Errors
///
/// When the folder cannot be created, when what it holds cannot be read as
/// an identity, and when the identity it holds is not a `did:key`.
pub async fn open(state: &Path) -> Result<Identity, OpenError> {
    create_private(state).map_err(|source| OpenError::Folder {
        path: state.to_owned(),
        source,
    })?;
    let identity = Identity::builder()
        .state_dir(state)
        .bootstrap()
        .await
        .map_err(|source| OpenError::Identity {
            path: state.to_owned(),
            source: Box::new(source),
        })?;
    if !identity.did().starts_with("did:key:") {
        return Err(OpenError::NotAKey {
            path: state.to_owned(),
            did: identity.did().to_owned(),
        });
    }
    Ok(identity)
}

/// Create the folder and any missing parents, each new one for its owner
/// only. A folder that exists already is left as the operator made it.
pub(crate) fn create_private(folder: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(folder)
}

/// Whether `did` is a `did:key` that names a real public key. Every
/// Geese peer and every desk is named by one, so anything else is not a
/// name to act on.
pub fn is_key(did: &str) -> bool {
    did.starts_with("did:key:") && fastatp::crypto::decode_did_key(did).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_new_folder_mints_a_key_identity() {
        let host = tempfile::tempdir().unwrap();
        let state = host.path().join("state").join("concierge");

        let identity = open(&state).await.unwrap();

        assert!(identity.did().starts_with("did:key:"));
        assert_eq!(identity.signer().did_key(), identity.did());
    }

    #[tokio::test]
    async fn the_same_folder_is_the_same_peer() {
        let host = tempfile::tempdir().unwrap();

        let first = open(host.path()).await.unwrap().did().to_owned();
        let second = open(host.path()).await.unwrap().did().to_owned();

        assert_eq!(first, second);
    }

    #[tokio::test]
    async fn another_folder_is_another_peer() {
        let host = tempfile::tempdir().unwrap();

        let one = open(&host.path().join("one")).await.unwrap();
        let other = open(&host.path().join("other")).await.unwrap();

        assert_ne!(one.did(), other.did());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_folder_and_the_key_are_the_owners_alone() {
        use std::os::unix::fs::PermissionsExt;
        let host = tempfile::tempdir().unwrap();
        let state = host.path().join("state");

        open(&state).await.unwrap();

        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&state), 0o700);
        assert_eq!(mode(&state.join("signing.key")), 0o600);
    }

    #[tokio::test]
    async fn a_folder_holding_a_domain_identity_is_refused() {
        let host = tempfile::tempdir().unwrap();
        Identity::builder()
            .domain("peer.example")
            .state_dir(host.path())
            .bootstrap()
            .await
            .unwrap();

        let refused = open(host.path()).await.unwrap_err();

        assert!(
            matches!(&refused, OpenError::NotAKey { did, .. } if did == "did:web:peer.example"),
            "{refused}"
        );
    }

    #[tokio::test]
    async fn a_folder_that_cannot_be_made_is_an_error() {
        let host = tempfile::tempdir().unwrap();
        let file = host.path().join("a-file");
        fs::write(&file, "not a folder").unwrap();

        let refused = open(&file.join("state")).await.unwrap_err();

        assert!(matches!(refused, OpenError::Folder { .. }), "{refused}");
    }

    #[tokio::test]
    async fn a_folder_holding_a_broken_identity_is_an_error() {
        let host = tempfile::tempdir().unwrap();
        fs::write(host.path().join("identity.json"), "{ not json").unwrap();

        let refused = open(host.path()).await.unwrap_err();

        assert!(matches!(refused, OpenError::Identity { .. }), "{refused}");
    }

    #[test]
    fn only_a_whole_did_key_is_a_key() {
        let real = fastatp::crypto::Signer::generate(fastatp::crypto::SIGNING_ALGORITHM).did_key();

        assert!(is_key(&real));
        assert!(!is_key("did:key:"));
        assert!(!is_key("did:key:zNotAKey"));
        assert!(!is_key(&real[..real.len() - 4]));
        assert!(!is_key("did:web:example.com"));
        assert!(!is_key(real.trim_start_matches("did:key:")));
    }
}
