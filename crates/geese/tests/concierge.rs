//! The whole cast at work: the user's peer, the concierge, a model peer
//! and service peers, an ask becoming an answer.
//!
//! Every peer is a real [`Host`] with real keys, and each reads the
//! others through FastATP's own doorman. The model is the rule-following
//! stand-in, and the services are the stand-in MCP server that ships
//! with Geese, a real process. Where a model peer has to misbehave on
//! cue, the test writes into the model peer's repo itself.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails by panicking"
)]

mod common;
mod world;

use std::time::Duration;

use fastatp::lexicon::Lexicon;
use geese::concierge::{
    ConciergeError, STATE_DONE, STATE_STOPPED, STATE_WORKING, Work, shown_names,
};
use geese::custody;
use geese::inference::Rote;
use geese::records::{Ask, InferenceRequest, InferenceResult, Record, Ref, ToolResult};
use geese::rules::{MODE_ALLOW, MODE_ASK, Refusal};
use world::{Cast, Down, Running, WORDS, says, wait_for};

#[tokio::test]
async fn an_ask_becomes_an_answer_and_its_call_walks_back_to_the_words() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ALLOW)]).await;
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let _concierge = cast.start_concierge();

    let ask = cast.ask(WORDS).await;

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_DONE);
    assert_eq!(work.detail, "the model answered");
    let answer = cast.answer(&work).await;
    assert_eq!(answer.text.as_deref(), Some("The tool said: honk"));

    // the model was asked twice: the words, then the words and the result
    let asked = cast.asked().await;
    assert_eq!(asked.len(), 2);
    let (_, first) = &asked[0];
    assert_eq!((&first.said, first.words.as_str()), (&ask, WORDS));
    let names: Vec<&str> = first.tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(names.len(), 6);
    assert!(names.contains(&"echo"));
    let (_, second) = &asked[1];
    assert_eq!(second.results.len(), 1);
    assert!(second.refusals.is_empty());

    // one call was made, and it is the one the result answers
    let calls = cast.calls(0).await;
    assert_eq!(calls.len(), 1);
    let (named, call) = &calls[0];
    assert_eq!(call.name, "echo");
    assert_eq!(call.arguments, r#"{"text":"honk"}"#);
    assert_eq!(second.results[0].call, *named);
    assert_eq!(second.after.as_ref(), Some(&call.proposal));

    // and it walks back, through records four peers signed, to the words
    let records = cast.records().await;
    let trace = custody::trace(named, &records).unwrap();
    assert_eq!(trace.words(), WORDS);
    assert_eq!(trace.user, cast.main.did());
    assert_eq!(trace.asker, cast.requests.did());
    assert_eq!(trace.model, cast.proposals.did());
    assert_eq!(trace.concierge, cast.seats[0].work.did());
    assert_eq!(trace.service, cast.seats[0].desk.did());
    assert_eq!(trace.rounds, 1);
}

#[tokio::test]
async fn a_call_the_user_has_to_sign_waits_for_the_signature() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ASK)]).await;
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let _concierge = cast.start_concierge();
    let ask = cast.ask(WORDS).await;

    let waiting = "waiting on you to answer 1 of 1 calls";
    let work = cast.work(&ask, |work| work.detail == waiting).await;
    assert_eq!((work.state.as_str(), &work.answer), (STATE_WORKING, &None));
    let (call, _) = cast.first_kept().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(cast.asked().await.len(), 1);
    // the call waits in the user's own repo: nothing has been written
    // where the service reads
    assert_eq!(call.did(), cast.main.did());
    assert!(cast.calls(0).await.is_empty());

    cast.approve(&call).await;

    // the same call, under the same key, is now in the service's repo
    let (sent, _) = cast.first_call(0).await;
    assert_eq!((sent.rkey(), &sent.cid), (call.rkey(), &call.cid));

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_DONE);
    let answer = cast.answer(&work).await;
    assert_eq!(answer.text.as_deref(), Some("The tool said: honk"));
}

#[tokio::test]
async fn a_refused_call_is_told_to_the_model_and_the_work_goes_on() {
    let cast = Cast::new(&["standin"]).await;
    // the user's rules name no tool, so every tool is blocked
    cast.rules(&[]).await;
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let _concierge = cast.start_concierge();

    let ask = cast.ask(WORDS).await;

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_DONE);
    let answer = cast.answer(&work).await;
    let said = answer.text.unwrap();
    assert!(
        said.starts_with("A call I proposed has no result: "),
        "{said}"
    );
    let asked = cast.asked().await;
    let (_, second) = &asked[1];
    assert!(second.results.is_empty());
    let carried = &second.refusals[0];
    assert_eq!(carried.reason, "blocked");
    assert_eq!(carried.refusal.collection(), Refusal::NSID);
    // nothing ran, and nothing was written where the service reads
    let desk = cast.seats[0].desk.repo().await;
    assert!(desk.list_records(ToolResult::NSID).is_empty());
    assert!(desk.list_records(Refusal::NSID).is_empty());
    drop(desk);
    assert!(cast.calls(0).await.is_empty());
    // the refusal the model was shown is the gate's, in the user's own
    // repo, beside the call it would not let through
    assert_eq!(carried.refusal.did(), cast.main.did());
    let (call, _) = cast.first_kept().await;
    assert_eq!(carried.call, call);
    custody::trace(&call, &cast.records().await).unwrap();
}

#[tokio::test]
async fn two_services_with_a_tool_of_one_name_are_told_apart() {
    let cast = Cast::new(&["one", "two"]).await;
    cast.rules(&[("echo", MODE_ALLOW)]).await;
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let _concierge = cast.start_concierge();

    let ask = cast
        .ask(r#"Please use two_echo with {"text": "honk"}."#)
        .await;

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_DONE, "{}", work.detail);
    let (_, first) = cast.first_request().await;
    let names: Vec<&str> = first.tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(names.len(), 12);
    assert!(names.contains(&"one_echo") && names.contains(&"two_echo"));
    // the call went to the second service, under that service's own name
    assert!(cast.calls(0).await.is_empty());
    let calls = cast.calls(1).await;
    assert_eq!(calls[0].1.name, "echo");
    assert_eq!(calls[0].1.tool.did(), cast.seats[1].desk.did());
    custody::trace(&calls[0].0, &cast.records().await).unwrap();
}

#[tokio::test]
async fn an_ask_taken_back_stops_and_its_waiting_call_is_deleted() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ASK)]).await;
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let _concierge = cast.start_concierge();
    let ask = cast.ask(WORDS).await;
    let (call, _) = cast.first_kept().await;

    assert!(cast.me.take_back(&ask).await.unwrap());

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_STOPPED);
    assert_eq!(work.detail, "the user took the ask back");
    assert!(cast.kept().await.is_empty());
    // a yes for a call that is gone is not even signed, and nothing is
    // written where the service reads
    assert!(cast.me.approve(&call, true).await.is_err());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(cast.calls(0).await.is_empty());
    let desk = cast.seats[0].desk.repo().await;
    assert!(desk.list_records(ToolResult::NSID).is_empty());
    assert_eq!(cast.asked().await.len(), 1);
}

#[tokio::test]
async fn a_concierge_started_again_carries_on_and_writes_nothing_twice() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ASK)]).await;
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let concierge = cast.start_concierge();
    let ask = cast.ask(WORDS).await;
    let (call, _) = cast.first_kept().await;

    // it stops with a call waiting, and the user signs while it is down
    drop(concierge);
    cast.approve(&call).await;
    let _concierge = cast.start_concierge();

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_DONE);
    assert_eq!(cast.asked().await.len(), 2);
    assert_eq!(cast.calls(0).await.len(), 1);

    // and once more, with the work done: nothing is written at all
    let before = cast.report.repo().await.rev().to_owned();
    let _again = cast.start_concierge();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(cast.asked().await.len(), 2);
    assert_eq!(cast.calls(0).await.len(), 1);
    assert_eq!(cast.report.repo().await.rev().to_owned(), before);
}

#[tokio::test]
async fn an_ask_too_old_to_start_is_never_started() {
    let cast = Cast::new(&["standin"]).await;
    let ask = cast.ask(WORDS).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    let concierge = cast.concierge().starting_within(Duration::from_millis(1));
    let _concierge = Running(tokio::spawn(concierge.run()));

    let work = cast.ended(&ask).await;

    assert_eq!(work.state, STATE_STOPPED);
    assert!(work.detail.contains("never started"), "{}", work.detail);
    assert!(cast.asked().await.is_empty());
}

#[tokio::test]
async fn an_ask_whose_key_is_no_time_is_never_started() {
    let cast = Cast::new(&[]).await;
    let ask = Ask {
        text: WORDS.to_owned(),
        created_at: geese::clock::now(),
    };
    let record = ask.record().unwrap();
    let named = Ref::to(cast.main.did(), Ask::NSID, "whenever", &record).unwrap();
    cast.main
        .put_record(Ask::NSID, "whenever", record)
        .await
        .unwrap();
    let _concierge = cast.start_concierge();

    let work = cast.ended(&named).await;

    assert_eq!(work.state, STATE_STOPPED);
    assert!(work.detail.contains("not a time"), "{}", work.detail);
}

#[tokio::test]
async fn work_waits_for_a_service_that_has_not_been_read() {
    let cast = Cast::new(&["standin"]).await;
    // the service peer is not running: its repo was never written
    let _model = cast.start_model(Rote);
    let _concierge = cast.start_concierge();

    let ask = cast.ask(WORDS).await;

    let waiting = r#"waiting to read what the service "standin" offers"#;
    cast.work(&ask, |work| work.detail == waiting).await;
    assert!(cast.asked().await.is_empty());

    cast.rules(&[("echo", MODE_ALLOW)]).await;
    let _services = cast.start_services().await;
    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_DONE);
}

#[tokio::test]
async fn work_that_keeps_proposing_calls_is_stopped_at_the_limit() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ALLOW)]).await;
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let concierge = cast.concierge().with_rounds(1);
    let _concierge = Running(tokio::spawn(concierge.run()));

    let ask = cast.ask(WORDS).await;

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_STOPPED);
    assert_eq!(
        work.detail,
        "the model was asked 1 times and was still proposing calls"
    );
    assert_eq!(cast.asked().await.len(), 1);
    // a call made now could never be answered to the model: none is
    assert!(cast.calls(0).await.is_empty());
}

#[tokio::test]
async fn a_limit_lowered_while_stopped_holds_for_rounds_already_asked() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ALLOW)]).await;
    let _services = cast.start_services().await;
    let concierge = cast.start_concierge();
    let ask = cast.ask(WORDS).await;
    let (first, _) = cast.first_request().await;
    cast.propose(&first, &says(&first, "calls", &[("a", "echo")]))
        .await;
    let asked = wait_for("a second request", async || {
        let asked = cast.asked().await;
        (asked.len() == 2).then_some(asked)
    })
    .await;
    drop(concierge);

    // the model proposes again, and the concierge comes back allowed to
    // ask once
    let (second, _) = &asked[1];
    cast.propose(second, &says(second, "calls", &[("b", "echo")]))
        .await;
    let concierge = cast.concierge().with_rounds(1);
    let _concierge = Running(tokio::spawn(concierge.run()));

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_STOPPED);
    assert_eq!(
        work.detail,
        "the model was asked 2 times and was still proposing calls"
    );
    assert_eq!(cast.calls(0).await.len(), 1);
}

#[tokio::test]
async fn work_stopped_at_the_limit_leaves_no_call_waiting() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ASK)]).await;
    let _services = cast.start_services().await;
    let concierge = cast.start_concierge();
    let ask = cast.ask(WORDS).await;
    let (first, _) = cast.first_request().await;
    cast.propose(&first, &says(&first, "calls", &[("a", "echo")]))
        .await;
    let (call, _) = cast.first_kept().await;
    drop(concierge);

    // the call waits on the user, and the concierge comes back with a
    // limit the work is already past
    let concierge = cast.concierge().with_rounds(0);
    let _concierge = Running(tokio::spawn(concierge.run()));

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_STOPPED);
    assert!(cast.kept().await.is_empty());
    assert!(cast.me.approve(&call, true).await.is_err());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(cast.calls(0).await.is_empty());
    let desk = cast.seats[0].desk.repo().await;
    assert!(desk.list_records(ToolResult::NSID).is_empty());
}

#[tokio::test]
async fn a_model_that_cannot_answer_stops_the_work_and_says_why() {
    let cast = Cast::new(&[]).await;
    let _model = cast.start_model(Down);
    let _concierge = cast.start_concierge();

    let ask = cast.ask(WORDS).await;

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_STOPPED);
    assert!(
        work.detail.starts_with("the model gave no proposal: "),
        "{}",
        work.detail
    );
    assert!(work.detail.contains("nobody home"), "{}", work.detail);
}

#[tokio::test]
async fn a_proposal_for_some_other_request_is_not_acted_on() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ALLOW)]).await;
    let _services = cast.start_services().await;
    let _concierge = cast.start_concierge();
    let ask = cast.ask(WORDS).await;
    let (request, _) = cast.first_request().await;

    // the model peer answers, under this request's key, a request that
    // is not this one
    let other = Ref {
        cid: ask.cid.clone(),
        ..request.clone()
    };
    cast.propose(&request, &says(&other, "calls", &[("a", "echo")]))
        .await;

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_STOPPED);
    assert_eq!(
        work.detail,
        "the model peer's answer is not a proposal for this request"
    );
    assert!(cast.calls(0).await.is_empty());
}

#[tokio::test]
async fn a_call_to_a_tool_the_model_was_not_shown_is_never_made() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ALLOW)]).await;
    let _services = cast.start_services().await;
    let _concierge = cast.start_concierge();
    let ask = cast.ask(WORDS).await;
    let (request, _) = cast.first_request().await;

    let proposal = says(&request, "calls", &[("a", "echo"), ("b", "launch")]);
    cast.propose(&request, &proposal).await;

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_STOPPED);
    assert_eq!(
        work.detail,
        r#"the model proposed "launch", a tool it was not offered"#
    );
    // and the call beside it, to a tool it was shown, is not made either
    assert!(cast.calls(0).await.is_empty());
}

#[tokio::test]
async fn an_answer_cut_short_is_still_the_answer_and_says_so() {
    let cast = Cast::new(&[]).await;
    let _concierge = cast.start_concierge();
    let ask = cast.ask(WORDS).await;
    let (request, first) = cast.first_request().await;
    assert!(first.tools.is_empty());

    cast.propose(&request, &says(&request, "length", &[])).await;

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_DONE);
    assert_eq!(work.detail, "the model ran out of room before it was done");
    assert_eq!(cast.answer(&work).await.text.as_deref(), Some("So far."));
}

#[test]
fn a_model_is_shown_names_it_can_say_and_no_two_alike() {
    // a name every service agrees on is left alone
    assert_eq!(shown_names(&[("a", "echo"), ("a", "add")]), ["echo", "add"]);
    // one two services share gets its service in front
    assert_eq!(
        shown_names(&[("mail", "search"), ("files", "search"), ("files", "read")]),
        ["mail_search", "files_search", "read"]
    );
    // what a chat protocol will not take becomes an underscore
    assert_eq!(
        shown_names(&[("a", "get.time now"), ("a", "")]),
        ["get_time_now", "tool"]
    );
    // and what still clashes is numbered
    assert_eq!(
        shown_names(&[("a", "x.y"), ("a", "x_y"), ("a", "x y")]),
        ["a_x_y", "a_x_y_2", "a_x_y_3"]
    );
    let long = "n".repeat(80);
    let shown = shown_names(&[("a", &long), ("b", &long), ("a", &long)]);
    assert!(shown.iter().all(|name| name.len() <= 64), "{shown:?}");
    let alike: std::collections::HashSet<&String> = shown.iter().collect();
    assert_eq!(alike.len(), 3, "{shown:?}");
}

#[test]
fn a_work_record_says_one_thing() {
    let record = fastatp::json::to_value(&serde_json::json!({ "$type": "x" })).unwrap();
    let somewhere = "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK";
    let ask = Ref::to(somewhere, Ask::NSID, "a", &record).unwrap();
    let answer = Ref::to(somewhere, InferenceResult::NSID, "a", &record).unwrap();
    let work = Work {
        ask: ask.clone(),
        state: STATE_DONE.to_owned(),
        detail: "the model answered".to_owned(),
        answer: Some(answer.clone()),
        created_at: geese::clock::now(),
    };
    assert_eq!(Work::read(&work.record().unwrap()).unwrap(), work);

    let wrong = |change: fn(&mut Work, Ref)| {
        let mut work = work.clone();
        change(&mut work, ask.clone());
        work.record().unwrap_err().to_string()
    };
    assert!(wrong(|work, _| work.answer = None).contains("only when"));
    assert!(wrong(|work, _| work.state = STATE_WORKING.to_owned()).contains("only when"));
    assert!(wrong(|work, _| work.state = "resting".to_owned()).contains("resting"));
    assert!(wrong(|work, ask| work.answer = Some(ask)).contains("`answer` must name"));
    assert!(wrong(|work, _| work.ask = work.answer.clone().unwrap()).contains("`ask` must name"));
}

#[tokio::test]
async fn a_record_that_cannot_be_filed_is_taken_back_and_the_loop_stops() {
    let cast = Cast::new(&[]).await;
    cast.me.ask(WORDS).await.unwrap();
    // where proofs of what the loop writes go, something is in the way
    let archive = cast.folder.path().join("archive");
    for desk in [&cast.report, &cast.requests] {
        let folder = archive.join(desk.did());
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::write(&folder, "not a folder").unwrap();
    }

    let stopped = tokio::time::timeout(Duration::from_secs(20), cast.concierge().run())
        .await
        .unwrap();
    assert!(
        matches!(stopped, ConciergeError::Unfiled { undone: true, .. }),
        "{stopped}"
    );
    // nothing the loop wrote stands: no model was asked, and the user
    // was told nothing that is not in the trail
    assert!(
        cast.requests
            .repo()
            .await
            .list_records(InferenceRequest::NSID)
            .is_empty()
    );
    assert!(cast.report.repo().await.list_records(Work::NSID).is_empty());
}

#[tokio::test]
async fn a_call_the_user_says_no_to_is_never_written_and_the_model_is_told() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ASK)]).await;
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let _concierge = cast.start_concierge();
    let ask = cast.ask(WORDS).await;
    let (call, _) = cast.first_kept().await;

    cast.me.approve(&call, false).await.unwrap();

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_DONE);
    let asked = cast.asked().await;
    let carried = &asked[1].1.refusals[0];
    assert_eq!((carried.reason.as_str(), &carried.call), ("denied", &call));
    assert!(cast.calls(0).await.is_empty());
}

#[tokio::test]
async fn a_yes_is_not_acted_on_once_the_rules_are_gone() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ASK)]).await;
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let concierge = cast.start_concierge();
    let ask = cast.ask(WORDS).await;
    let (call, _) = cast.first_kept().await;
    drop(concierge);

    // the user stops the service, and then an approval signed for the
    // call that waited arrives all the same
    assert!(cast.me.drop_rules("standin").await.unwrap());
    cast.approve(&call).await;
    let _concierge = cast.start_concierge();

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_DONE);
    let asked = cast.asked().await;
    assert_eq!(asked[1].1.refusals[0].reason, "no-rules");
    assert!(cast.calls(0).await.is_empty());
}

#[tokio::test]
async fn with_no_rules_nothing_is_written_where_a_service_reads() {
    let cast = Cast::new(&["standin"]).await;
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let _concierge = cast.start_concierge();
    let before = cast.seats[0].work.repo().await.rev().to_owned();

    let ask = cast.ask(WORDS).await;

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_DONE);
    assert_eq!(cast.asked().await[1].1.refusals[0].reason, "no-rules");
    // the repo the service reads has not changed at all
    assert_eq!(cast.seats[0].work.repo().await.rev(), before);
}

#[tokio::test]
async fn rules_that_allow_every_tool_let_a_call_straight_through() {
    let cast = Cast::new(&["standin"]).await;
    let rules = geese::rules::Rules {
        service: cast.seats[0].desk.did().to_owned(),
        tools: Vec::new(),
        otherwise: MODE_ALLOW.to_owned(),
        created_at: geese::clock::now(),
    };
    cast.me.set_rules("standin", &rules).await.unwrap();
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let _concierge = cast.start_concierge();

    let ask = cast.ask(WORDS).await;

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_DONE);
    assert_eq!(cast.calls(0).await.len(), 1);
    assert!(cast.kept().await.is_empty());
}

#[tokio::test]
async fn an_ask_taken_back_after_the_yes_and_before_it_was_acted_on_sends_nothing() {
    let cast = Cast::new(&["standin"]).await;
    cast.rules(&[("echo", MODE_ASK)]).await;
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let concierge = cast.start_concierge();
    let ask = cast.ask(WORDS).await;
    let (call, _) = cast.first_kept().await;
    drop(concierge);

    // with the loop down the user says yes, and then takes the ask back
    cast.approve(&call).await;
    assert!(cast.me.take_back(&ask).await.unwrap());
    let _concierge = cast.start_concierge();

    let work = cast.ended(&ask).await;
    assert_eq!(work.state, STATE_STOPPED);
    // stopping the work only looked at the call: the yes that waited
    // was never acted on
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(cast.calls(0).await.is_empty());
    assert!(cast.kept().await.is_empty());
    let desk = cast.seats[0].desk.repo().await;
    assert!(desk.list_records(ToolResult::NSID).is_empty());
}
