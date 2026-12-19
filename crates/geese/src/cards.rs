//! How the peers of an install are introduced: each writes a card.
//!
//! A peer mints its keys the first time it starts, so nobody can know
//! its name before then, and nothing can be written into another peer's
//! config file ahead of time. Instead each peer, once it is up, writes a
//! **card** to a folder the operator shares between the peers of the
//! install: a small JSON file, named for the peer, holding what another
//! peer needs to find it and to know it again.
//!
//! - its name and role, as its config file says them,
//! - its DID and the public key of its WireGuard interface,
//! - where to send to (`host:port`) and the port its repos are served
//!   on inside the tunnel,
//! - the DID of each desk it keeps, by the name of the peer that desk
//!   is for.
//!
//! Every one of those is public. No key that signs or decrypts is ever
//! on a card.
//!
//! A card is the operator's say-so, as the config file is: whoever can
//! write to that folder can introduce a peer. So the first card a peer
//! reads for a name that holds every desk it needs there is **pinned**
//! in the reading peer's own state folder, and
//! from then on a card for that name with another DID, another
//! WireGuard key, or another DID for a desk already seen is refused.
//! Where a peer is sent to may change, because a machine may move and
//! the tunnel answers only to the key. A peer rebuilt on purpose is let
//! back in by deleting its pin.

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use fastatp::authz::overlay_address;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::is_peer_name;
use crate::identity;

/// The folder, in a peer's state folder, that holds its pins.
const PINS: &str = "pins";

/// The most a card may be. A real one is under two kilobytes.
const CARD_MAX: u64 = 64 * 1024;

/// Why a card could not be written, read or believed.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum CardError {
    /// A card or a pin could not be written or read.
    #[error("{path} cannot be used: {source}")]
    Disk {
        /// The file or folder.
        path: PathBuf,
        /// What the file system said.
        source: std::io::Error,
    },
    /// The file is there and is not a card.
    #[error("{path} is not a card: {why}")]
    NotACard {
        /// The file.
        path: PathBuf,
        /// What is wrong with it.
        why: String,
    },
    /// The card is not the one pinned for its name.
    #[error(
        "the card of {name:?} has changed: {what}. If that peer was rebuilt on purpose, delete \
         {pin} and start this peer again; if not, something else wrote that card"
    )]
    Changed {
        /// The peer the card names.
        name: String,
        /// What differs.
        what: String,
        /// The pin it was held against.
        pin: PathBuf,
    },
}

/// What one peer tells the others. See the module.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Card {
    /// The peer's name.
    pub name: String,
    /// Its role: `user`, `concierge`, `model` or `service`.
    pub role: String,
    /// Its DID.
    pub did: String,
    /// The public key of its WireGuard interface.
    pub wg_public_key: String,
    /// Where other peers send to, as `host:port`.
    pub endpoint: String,
    /// The port its repos are served on, inside the tunnel.
    pub serve_port: u16,
    /// The DID of each desk it keeps, by the desk's name.
    pub desks: BTreeMap<String, String>,
}

/// What is pinned of a card: who the peer is, and never where.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Pin {
    role: String,
    did: String,
    wg_public_key: String,
    desks: BTreeMap<String, String>,
}

impl Card {
    /// What is wrong with the card, if anything is.
    fn flaw(&self) -> Option<String> {
        if !is_peer_name(&self.name) {
            return Some(format!("{:?} is not a peer's name", self.name));
        }
        if !identity::is_key(&self.did) {
            return Some(format!("{:?} is not a did:key", self.did));
        }
        if overlay_address(&self.wg_public_key).is_err() {
            return Some(format!(
                "{:?} is not a WireGuard public key",
                self.wg_public_key
            ));
        }
        let port = self.endpoint.rsplit_once(':');
        if !port.is_some_and(|(host, port)| {
            !host.is_empty() && port.parse::<u16>().is_ok_and(|port| port != 0)
        }) {
            return Some(format!("{:?} is not host:port", self.endpoint));
        }
        if self.serve_port == 0 {
            return Some("it serves on port 0, which is no port".to_owned());
        }
        let bad = |(desk, did): (&String, &String)| {
            (!identity::is_key(did)).then(|| format!("its desk {desk:?} is {did:?}, not a did:key"))
        };
        self.desks.iter().find_map(bad)
    }
}

/// The shared folder of cards, as one peer uses it: where it writes its
/// own, and reads and pins the others'.
#[derive(Debug, Clone)]
pub struct Cards {
    folder: PathBuf,
    pins: PathBuf,
}

fn disk(path: &Path) -> impl Fn(std::io::Error) -> CardError {
    move |source| CardError::Disk {
        path: path.to_owned(),
        source,
    }
}

/// Write a file whole or not at all: beside its place, then moved in.
///
/// The scratch file is made new, never opened if it is there: the cards
/// folder is written by every peer, and a link left under the scratch
/// name must not send this write somewhere else. Whatever is under that
/// name is removed first, itself and never what it points to.
fn write_whole(path: &Path, text: &str) -> Result<(), CardError> {
    let mut beside = path.as_os_str().to_owned();
    beside.push(".new");
    let beside = PathBuf::from(beside);
    match std::fs::remove_file(&beside) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(disk(&beside)(error));
        }
        _ => {}
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&beside)
        .map_err(disk(&beside))?;
    file.write_all(text.as_bytes()).map_err(disk(&beside))?;
    drop(file);
    std::fs::rename(&beside, path).map_err(disk(path))
}

impl Cards {
    /// The cards in `folder`, read by the peer whose state is kept in
    /// `state`.
    #[must_use]
    pub fn new(folder: &Path, state: &Path) -> Cards {
        Cards {
            folder: folder.to_owned(),
            pins: state.join(PINS),
        }
    }

    fn card_file(&self, name: &str) -> PathBuf {
        self.folder.join(format!("{name}.json"))
    }

    fn pin_file(&self, name: &str) -> PathBuf {
        self.pins.join(format!("{name}.json"))
    }

    /// Write this peer's own card, in place of the one it wrote before.
    ///
    /// # Errors
    ///
    /// When the card is not a whole one, or the folder cannot be
    /// written.
    pub fn write(&self, card: &Card) -> Result<(), CardError> {
        let path = self.card_file(&card.name);
        if let Some(why) = card.flaw() {
            return Err(CardError::NotACard { path, why });
        }
        // a card is plain data made here: it always serializes
        let text = serde_json::to_string_pretty(card).unwrap_or_default();
        // what no reader would take is not written
        if text.len() as u64 > CARD_MAX {
            let why = format!("it would be longer than {CARD_MAX} bytes");
            return Err(CardError::NotACard { path, why });
        }
        std::fs::create_dir_all(&self.folder).map_err(disk(&self.folder))?;
        write_whole(&path, &text)
    }

    /// The card of the peer named `name`, if it has written one, held
    /// against the pin for that name. Nothing is pinned by reading.
    ///
    /// # Errors
    ///
    /// When the file is not a card, is a card for another name or
    /// another role than `role`, or differs from what is pinned.
    pub fn read(&self, name: &str, role: &str) -> Result<Option<Card>, CardError> {
        let path = self.card_file(name);
        let not = |why: String| CardError::NotACard {
            path: path.clone(),
            why,
        };
        // the name becomes a file's name, here and under the pins
        if !is_peer_name(name) {
            return Err(not(format!("{name:?} is not a peer's name")));
        }
        let file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(none) if none.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(disk(&path)(source)),
        };
        let mut text = String::new();
        // one byte past the most, so a card too long is seen to be
        let read = file.take(CARD_MAX + 1).read_to_string(&mut text);
        read.map_err(disk(&path))?;
        if text.len() as u64 > CARD_MAX {
            return Err(not(format!("it is longer than {CARD_MAX} bytes")));
        }
        let card: Card = serde_json::from_str(&text).map_err(|error| not(error.to_string()))?;
        if let Some(why) = card.flaw() {
            return Err(not(why));
        }
        if card.name != name {
            return Err(not(format!("it names {:?}", card.name)));
        }
        if card.role != role {
            let said = &card.role;
            return Err(not(format!(
                "it is the card of a {said}, and {name:?} is named here as a {role}"
            )));
        }
        if let Some(pin) = self.pinned(name)? {
            self.hold(&card, &pin)?;
        }
        Ok(Some(card))
    }

    fn pinned(&self, name: &str) -> Result<Option<Pin>, CardError> {
        let path = self.pin_file(name);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(none) if none.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(disk(&path)(source)),
        };
        let pin = serde_json::from_str(&text).map_err(|error| CardError::NotACard {
            path,
            why: format!("it is no pin this peer wrote: {error}"),
        })?;
        Ok(Some(pin))
    }

    /// Hold a card against the pin for its name.
    fn hold(&self, card: &Card, pin: &Pin) -> Result<(), CardError> {
        let changed = |what: String| CardError::Changed {
            name: card.name.clone(),
            what,
            pin: self.pin_file(&card.name),
        };
        let differs = |what: &str, was: &str, is: &str| {
            (was != is).then(|| format!("its {what} was {was} and is now {is}"))
        };
        let what = differs("role", &pin.role, &card.role)
            .or_else(|| differs("DID", &pin.did, &card.did))
            .or_else(|| differs("WireGuard key", &pin.wg_public_key, &card.wg_public_key))
            .or_else(|| {
                pin.desks.iter().find_map(|(desk, was)| {
                    let is = card.desks.get(desk)?;
                    differs(&format!("desk {desk:?}"), was, is)
                })
            });
        what.map_or(Ok(()), |what| Err(changed(what)))
    }

    /// Pin a card: from here on, only this peer is believed under this
    /// name. A desk the pin has not seen is added to it.
    ///
    /// # Errors
    ///
    /// When the card is not a whole one, differs from what is pinned
    /// already, or the pin cannot be written.
    pub fn pin(&self, card: &Card) -> Result<(), CardError> {
        if let Some(why) = card.flaw() {
            let path = self.pin_file(&card.name);
            return Err(CardError::NotACard { path, why });
        }
        let mut pin = Pin {
            role: card.role.clone(),
            did: card.did.clone(),
            wg_public_key: card.wg_public_key.clone(),
            desks: card.desks.clone(),
        };
        if let Some(held) = self.pinned(&card.name)? {
            self.hold(card, &held)?;
            // a desk once seen stays pinned, on the card today or not
            for (desk, did) in &held.desks {
                pin.desks.entry(desk.clone()).or_insert_with(|| did.clone());
            }
            if held == pin {
                return Ok(());
            }
        }
        identity::create_private(&self.pins).map_err(disk(&self.pins))?;
        let text = serde_json::to_string_pretty(&pin).unwrap_or_default();
        write_whole(&self.pin_file(&card.name), &text)
    }

    /// Wait for the peer named `name` to have written a card that holds
    /// every desk in `desks`, looking every `every`, then pin it.
    /// `waiting` is told once, if there is any waiting to do.
    ///
    /// # Errors
    ///
    /// As [`read`](Self::read) and [`pin`](Self::pin). A card that is
    /// wrong is an error at once, never waited on.
    pub async fn wait(
        &self,
        name: &str,
        role: &str,
        desks: &[&str],
        every: Duration,
        waiting: impl FnOnce(&str),
    ) -> Result<Card, CardError> {
        let mut waiting = Some(waiting);
        loop {
            let card = self.read(name, role)?;
            let missing = match &card {
                None => Some(format!("the card of {name:?} in {}", self.folder.display())),
                Some(card) => desks
                    .iter()
                    .find(|desk| !card.desks.contains_key(**desk))
                    .map(|desk| format!("{name:?} to open its desk {desk:?}")),
            };
            match (card, missing) {
                (Some(card), None) => {
                    self.pin(&card)?;
                    return Ok(card);
                }
                (_, missing) => {
                    if let (Some(tell), Some(missing)) = (waiting.take(), missing) {
                        tell(&missing);
                    }
                }
            }
            tokio::time::sleep(every).await;
        }
    }
}
