//! Cards: how peers are introduced, and how a peer once met is known
//! again.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a test fails by panicking"
)]

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use common::reader;
use geese::cards::{Card, CardError, Cards};

fn card(name: &str, role: &str, desks: &[&str]) -> Card {
    let peer = reader();
    Card {
        name: name.to_owned(),
        role: role.to_owned(),
        did: peer.did,
        wg_public_key: peer.wg_public_key,
        endpoint: format!("{name}.example.com:51820"),
        serve_port: 2583,
        desks: desks
            .iter()
            .map(|desk| ((*desk).to_owned(), reader().did))
            .collect(),
    }
}

/// The shared folder, as two peers of one install see it.
fn two(folder: &Path) -> (Cards, Cards) {
    let shared = folder.join("cards");
    (
        Cards::new(&shared, &folder.join("one")),
        Cards::new(&shared, &folder.join("other")),
    )
}

fn said(refused: Result<impl std::fmt::Debug, CardError>) -> String {
    refused.unwrap_err().to_string()
}

#[test]
fn a_card_written_by_one_peer_is_read_by_another() {
    let folder = tempfile::tempdir().unwrap();
    let (mine, theirs) = two(folder.path());
    assert_eq!(theirs.read("time", "service").unwrap(), None);

    let written = card("time", "service", &["service"]);
    mine.write(&written).unwrap();
    assert_eq!(
        theirs.read("time", "service").unwrap(),
        Some(written.clone())
    );
    // on disk it is what the docs say: plain JSON, public facts only
    let text = std::fs::read_to_string(folder.path().join("cards/time.json")).unwrap();
    let json: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(json["wgPublicKey"], written.wg_public_key.as_str());
    assert_eq!(json["servePort"], 2583);
    let fields: Vec<&String> = json.as_object().unwrap().keys().collect();
    assert_eq!(
        fields,
        [
            "desks",
            "did",
            "endpoint",
            "name",
            "role",
            "servePort",
            "wgPublicKey"
        ]
    );

    // written again, it replaces the first
    let mut moved = written.clone();
    moved.endpoint = "elsewhere.example.com:4000".to_owned();
    mine.write(&moved).unwrap();
    assert_eq!(theirs.read("time", "service").unwrap(), Some(moved));
}

#[test]
fn a_pinned_peer_is_the_only_one_believed_under_its_name() {
    let folder = tempfile::tempdir().unwrap();
    let (mine, theirs) = two(folder.path());
    let first = card("time", "service", &["service"]);
    mine.write(&first).unwrap();
    theirs.pin(&first).unwrap();
    theirs.pin(&first).unwrap();
    let pin = folder.path().join("other/pins/time.json");
    assert!(pin.exists());

    // where it is sent to may change: the tunnel answers to the key
    let mut moved = first.clone();
    moved.endpoint = "elsewhere.example.com:4000".to_owned();
    moved.serve_port = 9;
    mine.write(&moved).unwrap();
    assert_eq!(theirs.read("time", "service").unwrap(), Some(moved.clone()));
    theirs.pin(&moved).unwrap();

    // who it is may not
    let other = card("time", "service", &[]);
    let mut forged = first.clone();
    forged.did = other.did.clone();
    mine.write(&forged).unwrap();
    let why = said(theirs.read("time", "service"));
    assert!(why.contains("its DID was"), "{why}");
    assert!(why.contains(pin.to_str().unwrap()), "{why}");
    assert!(why.contains("rebuilt on purpose"), "{why}");
    assert!(said(theirs.pin(&forged)).contains("its DID was"));

    let mut rekeyed = first.clone();
    rekeyed.wg_public_key = other.wg_public_key;
    mine.write(&rekeyed).unwrap();
    assert!(said(theirs.read("time", "service")).contains("its WireGuard key was"));

    let mut redesked = first.clone();
    redesked.desks.insert("service".to_owned(), other.did);
    mine.write(&redesked).unwrap();
    assert!(said(theirs.read("time", "service")).contains("its desk \"service\" was"));

    let mut recast = first.clone();
    recast.role = "model".to_owned();
    mine.write(&recast).unwrap();
    assert!(said(theirs.read("time", "model")).contains("its role was service"));

    // the peer that pinned nothing believes any of them: a pin is each
    // reader's own
    assert!(mine.read("time", "model").unwrap().is_some());

    // rebuilt on purpose: the operator deletes the pin
    std::fs::remove_file(&pin).unwrap();
    mine.write(&forged).unwrap();
    assert_eq!(theirs.read("time", "service").unwrap(), Some(forged));
}

#[test]
fn a_desk_once_seen_stays_pinned_and_a_new_one_is_added() {
    let folder = tempfile::tempdir().unwrap();
    let (mine, theirs) = two(folder.path());
    let first = card("concierge", "concierge", &["me", "time"]);
    mine.write(&first).unwrap();
    theirs.pin(&first).unwrap();

    // a service is added: a desk more
    let mut grown = first.clone();
    grown.desks.insert("fetch".to_owned(), reader().did);
    mine.write(&grown).unwrap();
    theirs
        .pin(&theirs.read("concierge", "concierge").unwrap().unwrap())
        .unwrap();

    // a desk left off a card is still pinned, so it cannot come back as
    // another repo
    let mut shrunk = grown.clone();
    shrunk.desks.remove("time");
    mine.write(&shrunk).unwrap();
    theirs.pin(&shrunk).unwrap();
    let mut back = grown.clone();
    back.desks.insert("time".to_owned(), reader().did);
    mine.write(&back).unwrap();
    assert!(said(theirs.read("concierge", "concierge")).contains("its desk \"time\" was"));
    let mut swapped = grown.clone();
    swapped.desks.insert("fetch".to_owned(), reader().did);
    assert!(said(theirs.pin(&swapped)).contains("its desk \"fetch\" was"));
}

#[test]
fn what_is_not_a_card_is_refused() {
    let folder = tempfile::tempdir().unwrap();
    let (mine, theirs) = two(folder.path());
    let good = card("time", "service", &["service"]);
    let wrong = |change: &dyn Fn(&mut Card)| {
        let mut card = good.clone();
        change(&mut card);
        said(mine.write(&card))
    };
    assert!(wrong(&|card| card.name = "Time".to_owned()).contains("not a peer's name"));
    assert!(wrong(&|card| card.did = "did:web:example.com".to_owned()).contains("not a did:key"));
    let not_a_key = wrong(&|card| card.wg_public_key = "key".to_owned());
    assert!(not_a_key.contains("not a WireGuard public key"));
    assert!(wrong(&|card| card.endpoint = "nowhere".to_owned()).contains("not host:port"));
    assert!(wrong(&|card| card.endpoint = ":1".to_owned()).contains("not host:port"));
    let nowhere = wrong(&|card| card.endpoint = "time.example.com:0".to_owned());
    assert!(nowhere.contains("not host:port"), "{nowhere}");
    assert!(wrong(&|card| card.serve_port = 0).contains("serves on port 0"));
    let desk = wrong(&|card| drop(card.desks.insert("service".to_owned(), "x".to_owned())));
    assert!(desk.contains("its desk \"service\" is \"x\""), "{desk}");
    // a card no reader would take for its length is not written either
    let long = wrong(&|card| {
        for desk in 0..1500 {
            card.desks.insert(format!("desk-{desk}"), card.did.clone());
        }
    });
    assert!(long.contains("it would be longer than"), "{long}");
    // nothing was written for any of them
    assert_eq!(theirs.read("time", "service").unwrap(), None);

    // the same holds for a file something else put there
    let path = folder.path().join("cards/time.json");
    std::fs::create_dir(folder.path().join("cards")).unwrap();
    let put = |text: &str| std::fs::write(&path, text).unwrap();
    put("{ not json");
    let why = said(theirs.read("time", "service"));
    assert!(why.contains("is not a card"), "{why}");
    assert!(why.contains("time.json"), "{why}");
    let mut json = serde_json::to_value(&good).unwrap();
    json["signingKey"] = "a secret".into();
    put(&json.to_string());
    assert!(said(theirs.read("time", "service")).contains("signingKey"));
    let mut bad = good.clone();
    bad.did = "did:key:zNotAKey".to_owned();
    put(&serde_json::to_string(&bad).unwrap());
    assert!(said(theirs.read("time", "service")).contains("not a did:key"));
    put(&format!(
        "{}{}",
        serde_json::to_string(&good).unwrap(),
        " ".repeat(70_000)
    ));
    assert!(said(theirs.read("time", "service")).contains("longer than"));

    // a card for another name, or another role than it was asked for as
    mine.write(&good).unwrap();
    std::fs::copy(&path, folder.path().join("cards/fetch.json")).unwrap();
    assert!(said(theirs.read("fetch", "service")).contains("it names \"time\""));
    let why = said(theirs.read("time", "model"));
    assert!(why.contains("the card of a service"), "{why}");

    // a name is a file's name, and one that would leave the folder is
    // no name: nothing is read, and nothing is pinned
    let stray = folder.path().join("outside.json");
    std::fs::write(stray, serde_json::to_string(&good).unwrap()).unwrap();
    let why = said(theirs.read("../outside", "service"));
    assert!(why.contains("is not a peer's name"), "{why}");
    let mut outside = good.clone();
    outside.name = "../../outside".to_owned();
    assert!(said(theirs.pin(&outside)).contains("is not a peer's name"));
    assert!(!folder.path().join("other").exists());

    // the scratch file is made new: a link left under its name is
    // removed, and what it points to is untouched
    let target = folder.path().join("target");
    let scratch = folder.path().join("cards/time.json.new");
    std::fs::write(&target, "untouched").unwrap();
    std::os::unix::fs::symlink(&target, &scratch).unwrap();
    mine.write(&good).unwrap();
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "untouched");
    assert_eq!(theirs.read("time", "service").unwrap(), Some(good.clone()));
    // and a scratch name that cannot be cleared is an error
    std::fs::create_dir(&scratch).unwrap();
    assert!(matches!(mine.write(&good), Err(CardError::Disk { .. })));
    std::fs::remove_dir(&scratch).unwrap();

    // a pin that is not one, and a folder that cannot be read
    theirs.pin(&good).unwrap();
    std::fs::write(folder.path().join("other/pins/time.json"), "{}").unwrap();
    assert!(said(theirs.read("time", "service")).contains("no pin this peer wrote"));
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(matches!(
        theirs.read("time", "service"),
        Err(CardError::Disk { .. })
    ));
}

#[test]
fn a_folder_that_cannot_be_written_is_an_error() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("a-file");
    std::fs::write(&file, "not a folder").unwrap();
    let cards = Cards::new(&file.join("cards"), &file.join("state"));
    let good = card("time", "service", &[]);
    assert!(matches!(cards.write(&good), Err(CardError::Disk { .. })));
    assert!(matches!(cards.pin(&good), Err(CardError::Disk { .. })));
    // a pin folder that is a file cannot be read either
    let shared = folder.path().join("cards");
    let odd = Cards::new(&shared, folder.path());
    std::fs::create_dir_all(folder.path().join("pins/time.json")).unwrap();
    odd.write(&good).unwrap();
    assert!(matches!(
        odd.read("time", "service"),
        Err(CardError::Disk { .. })
    ));
}

#[tokio::test]
async fn a_card_is_waited_for_until_it_holds_the_desks_asked_for() {
    let folder = tempfile::tempdir().unwrap();
    let (mine, theirs) = two(folder.path());
    let every = Duration::from_millis(5);
    let told = std::sync::Mutex::new(Vec::new());
    let tell = |what: &str| told.lock().unwrap().push(what.to_owned());

    let first = card("concierge", "concierge", &["me"]);
    let mut grown = first.clone();
    grown.desks.insert("time".to_owned(), reader().did);
    let write = async {
        tokio::time::sleep(Duration::from_millis(30)).await;
        mine.write(&first).unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        mine.write(&grown).unwrap();
    };
    let wait = theirs.wait("concierge", "concierge", &["me", "time"], every, tell);
    let (met, ()) = tokio::join!(wait, write);
    assert_eq!(met.unwrap(), grown);
    // told once, of the first thing missing
    let told = told.into_inner().unwrap();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].starts_with("the card of \"concierge\" in "),
        "{told:?}"
    );
    // and it is pinned
    let desks: BTreeMap<String, String> = grown.desks.clone();
    let pin = std::fs::read_to_string(folder.path().join("other/pins/concierge.json")).unwrap();
    let pin: serde_json::Value = serde_json::from_str(&pin).unwrap();
    assert_eq!(pin["desks"], serde_json::to_value(desks).unwrap());

    // a card already whole is not waited on, and nothing is told
    let again = theirs.wait("concierge", "concierge", &["me"], every, |_: &str| {
        panic!("there was nothing to wait for")
    });
    assert_eq!(again.await.unwrap(), grown);

    // a desk that is missing is what is told
    let tell = |what: &str| told_of_desk(what);
    let short = theirs.wait("concierge", "concierge", &["fetch"], every, tell);
    assert!(
        tokio::time::timeout(Duration::from_millis(40), short)
            .await
            .is_err()
    );

    // a card that is wrong is an error at once
    let mut forged = grown.clone();
    forged.did = reader().did;
    mine.write(&forged).unwrap();
    let refused = theirs.wait("concierge", "concierge", &[], every, |_: &str| {});
    assert!(matches!(refused.await, Err(CardError::Changed { .. })));
}

fn told_of_desk(what: &str) {
    assert_eq!(what, "\"concierge\" to open its desk \"fetch\"");
}
