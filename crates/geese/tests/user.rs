//! The user's peer in its seat: it signs the asks, the rules and the
//! approvals, follows every other peer, and walks a call back to the
//! words from its own archive.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails by panicking"
)]

mod common;
mod world;

use geese::concierge::{STATE_DONE, STATE_STOPPED};
use geese::inference::Rote;
use geese::records::Ref;
use geese::rules::{Caller, MODE_ALLOW, MODE_ASK, MODE_BLOCK, Rules};
use geese::user::UserError;
use world::{Cast, WORDS, wait_for};

/// Wait until the archive holds everything a trace of `call` needs.
async fn archived(cast: &Cast, call: &Ref) {
    wait_for("the archive to hold the chain", async || {
        cast.me.trace(call).await.ok()
    })
    .await;
}

/// Every proof file in the cast's archive.
fn proofs(cast: &Cast) -> Vec<std::path::PathBuf> {
    fn walk(folder: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, found);
            } else {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    walk(&cast.folder.path().join("archive"), &mut found);
    found.sort();
    found
}

#[tokio::test]
async fn a_call_walks_back_from_the_archive_with_every_other_peer_stopped() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ASK)]).await;
    let services = cast.start_services().await;
    let model = cast.start_model(Rote);
    let concierge = cast.start_concierge();
    let watches = cast.follow();

    let ask = cast.ask(WORDS).await;
    let (call, _) = cast.first_call(0).await;
    cast.approve(0, &call).await;
    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_DONE);
    archived(&cast, &call).await;

    // everyone else is switched off, and the user's peer stops reading
    drop((services, model, concierge, watches));

    let trace = cast.me.trace(&call).await.unwrap();
    assert_eq!(trace.words(), WORDS);
    assert_eq!(trace.user, cast.asks.did());
    assert_eq!(trace.model, cast.proposals.did());
    assert_eq!(trace.service, cast.seats[0].desk.did());
    assert_eq!(trace.call.name, "echo");
    // the user's own records are in the trail too: the ask, the rules
    // and the approval
    let own = |did: &str| {
        proofs(&cast)
            .iter()
            .any(|file| file.to_str().unwrap().contains(did))
    };
    assert!(own(cast.asks.did()));
    assert!(own(cast.seats[0].control.did()));
    assert_eq!(cast.me.archive().unproved(), 0);
}

#[tokio::test]
async fn a_call_the_concierge_deleted_and_an_ask_taken_back_are_still_in_the_trail() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ASK)]).await;
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let _concierge = cast.start_concierge();
    let _watches = cast.follow();
    let ask = cast.ask(WORDS).await;
    let (call, _) = cast.first_call(0).await;
    archived(&cast, &call).await;

    assert!(cast.me.take_back(&ask).await.unwrap());

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_STOPPED);
    assert!(cast.calls(0).await.is_empty());
    assert!(
        cast.asks
            .repo()
            .await
            .list_records("here.geese.ask")
            .is_empty()
    );
    // gone from both repos, and the trail still says who asked for what
    let trace = cast.me.trace(&call).await.unwrap();
    assert_eq!(trace.words(), WORDS);
    // taken back once
    assert!(!cast.me.take_back(&ask).await.unwrap());
    assert!(!cast.me.take_back(&call).await.unwrap());
}

#[tokio::test]
async fn a_call_the_user_denies_is_not_run_and_the_model_is_told() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ASK)]).await;
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let _concierge = cast.start_concierge();
    let ask = cast.ask(WORDS).await;
    let (call, _) = cast.first_call(0).await;

    cast.me.approve("standin", &call, false).await.unwrap();

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_DONE);
    let said = cast.answer(&work).await.text.unwrap();
    assert!(
        said.starts_with("A call I proposed has no result: "),
        "{said}"
    );
    let asked = cast.asked().await;
    assert_eq!(asked[1].1.refusals[0].reason, "denied");
}

#[tokio::test]
async fn deleting_the_rules_stops_the_service() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ALLOW)]).await;
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let _concierge = cast.start_concierge();
    let ask = cast.ask(WORDS).await;
    assert_eq!(cast.ended(&ask).await.state, STATE_DONE);

    assert!(cast.me.drop_rules("standin").await.unwrap());
    assert!(!cast.me.drop_rules("standin").await.unwrap());
    // the service peer says which state of the user's repo it decides
    // from, and a call is made only once it has read this one
    let now = cast.seats[0].control.repo().await.rev().to_owned();
    wait_for("the service to read the user's repo", async || {
        let desk = cast.seats[0].desk.repo().await;
        let status = desk.get_record("here.geese.status", "self").unwrap()?;
        (status.get("userRev")?.as_str()? == now).then_some(())
    })
    .await;

    let again = cast.ask(WORDS).await;
    let work = cast.ended(&again).await;
    let asked = cast.asked().await;
    let last = &asked.last().unwrap().1;
    assert_eq!(last.refusals[0].reason, "no-rules", "{}", work.detail);
}

#[tokio::test]
async fn the_users_peer_signs_only_what_makes_sense() {
    let cast = Cast::new(&["standin"]).await;
    let seat = &cast.seats[0];
    let rules = |service: &str| Rules {
        service: service.to_owned(),
        callers: vec![Caller::of(seat.work.did())],
        tools: Vec::new(),
        otherwise: MODE_BLOCK.to_owned(),
        fresh_for_seconds: None,
        created_at: geese::clock::now(),
    };
    let me = &cast.me;
    assert_eq!(me.services().collect::<Vec<_>>(), ["standin"]);
    assert!(format!("{me:?}").contains(cast.asks.did()));

    let unknown = me.set_rules("mail", &rules(seat.desk.did())).await;
    assert!(matches!(unknown, Err(UserError::NoService(name)) if name == "mail"));
    assert!(matches!(
        me.drop_rules("mail").await,
        Err(UserError::NoService(_))
    ));
    let call = me.ask("Something.").await.unwrap();
    assert!(matches!(
        me.approve("mail", &call, true).await,
        Err(UserError::NoService(_))
    ));
    // rules written for one service are not signed into another's repo
    let other = me.set_rules("standin", &rules(seat.work.did())).await;
    let other = other.unwrap_err().to_string();
    assert!(other.starts_with("these rules are for did:key:"), "{other}");
    assert!(matches!(me.ask("").await, Err(UserError::Record(_))));
    // and nothing was written for any of it
    let control = seat.control.repo().await;
    assert!(control.list_records("here.geese.rules").is_empty());
}

#[tokio::test]
async fn a_changed_file_in_the_archive_is_an_error_and_never_a_record() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ALLOW)]).await;
    let ask = cast.ask(WORDS).await;
    let files = proofs(&cast);
    assert_eq!(files.len(), 2);
    let (ask_file, rules_file) = match files[0].to_str().unwrap().contains(cast.asks.did()) {
        true => (&files[0], &files[1]),
        false => (&files[1], &files[0]),
    };

    // the rules' proof, filed as the ask's
    std::fs::copy(rules_file, ask_file).unwrap();

    let wrong = cast.me.trace(&ask).await.unwrap_err();
    let UserError::Archive(wrong) = wrong else {
        panic!("{wrong}");
    };
    let wrong = wrong.to_string();
    assert!(wrong.contains(ask_file.to_str().unwrap()), "{wrong}");
    assert!(
        wrong.contains("not a proof of the record it is filed as"),
        "{wrong}"
    );
}

#[tokio::test]
async fn a_record_that_cannot_be_filed_is_taken_back() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ALLOW)]).await;
    let control = &cast.seats[0].control;
    let rules_before = control.repo().await.list_records("here.geese.rules");
    // where proofs of the user's records go, something is in the way
    let archive = cast.folder.path().join("archive");
    let blocked = [archive.join(cast.asks.did()), archive.join(control.did())];
    for folder in &blocked {
        let _ = std::fs::remove_dir_all(folder);
        std::fs::write(folder, "not a folder").unwrap();
    }

    let unasked = cast.me.ask(WORDS).await.unwrap_err();
    let rules = Rules {
        service: cast.seats[0].desk.did().to_owned(),
        callers: vec![Caller::of(cast.seats[0].work.did())],
        tools: Vec::new(),
        otherwise: MODE_ASK.to_owned(),
        fresh_for_seconds: None,
        created_at: geese::clock::now(),
    };
    let unruled = cast.me.set_rules("standin", &rules).await.unwrap_err();

    for error in [&unasked, &unruled] {
        assert!(
            matches!(error, UserError::Unfiled { undone: true, .. }),
            "{error}"
        );
        assert!(error.to_string().contains("nothing changed"), "{error}");
    }
    // no ask stands, and the rules are the ones signed before
    assert!(
        cast.asks
            .repo()
            .await
            .list_records("here.geese.ask")
            .is_empty()
    );
    assert_eq!(
        control.repo().await.list_records("here.geese.rules"),
        rules_before
    );
}
