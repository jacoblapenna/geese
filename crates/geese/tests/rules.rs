//! The user's rules for a service, the answer to one call, and the
//! record of a call that has no result.

#![allow(
    clippy::unwrap_used,
    reason = "a failed unwrap in a test helper is a failed test"
)]

use fastatp::lexicon::Lexicon;
use geese::records::{Call, Record, Ref, Tool};
use geese::rules::{Approval, MODE_ALLOW, MODE_ASK, MODE_BLOCK, Reason, Refusal, Rules, ToolRule};

const WHEN: &str = "2026-12-18T09:30:00.000Z";
const SERVICE: &str = "did:key:zDnaerDaTF5BXEavCrfRZEk316dpbLsfPDZ3WJ5hRTPFU2169";
const CONCIERGE: &str = "did:key:zDnaeTiq1PdzvZXUaMdezchcMJQpBdH2VN4pgrrEhMCCbmwSb";
const STRANGER: &str = "did:key:zDnaeXduWbJ1b2Kgjf3RCdfc6Wd86iVVHQkCiZVUJNQvr1Rgc";
const TOOL_CID: &str = "bafyreidfayvfuwqa7qlnopdjiqrxzs6blmoeu4rujcjtnci5beludirz2a";
const CALL_CID: &str = "bafyreifjjcie6lypi6ny7amxnfftagclbuxndqonfipmb64f2km2devei4";
const OTHER_CID: &str = "bafyreigh2akiscaildcqabsyg3dfr6chu3fgpregiymsck7e7aqa4s52zy";

fn named(did: &str, collection: &str, rkey: &str, cid: &str) -> Ref {
    Ref {
        uri: format!("at://{did}/{collection}/{rkey}"),
        cid: cid.to_owned(),
    }
}

fn call_ref() -> Ref {
    named(CONCIERGE, Call::NSID, "c1", CALL_CID)
}

fn rule(name: &str, mode: &str) -> ToolRule {
    ToolRule {
        name: name.to_owned(),
        mode: mode.to_owned(),
    }
}

fn rules() -> Rules {
    Rules {
        service: SERVICE.to_owned(),
        tools: vec![
            rule("read", MODE_ALLOW),
            rule("send", MODE_ASK),
            rule("delete", MODE_BLOCK),
        ],
        otherwise: MODE_ASK.to_owned(),
        created_at: WHEN.to_owned(),
    }
}

fn approval(approved: bool) -> Approval {
    Approval {
        call: call_ref(),
        approved,
        created_at: WHEN.to_owned(),
    }
}

fn refused<R: Record>(record: &R) -> String {
    record.record().unwrap_err().to_string()
}

#[test]
fn a_tool_is_held_to_what_the_rules_say_of_it_by_name_or_of_the_rest() {
    let mut rules = rules();

    assert_eq!(rules.mode("read"), MODE_ALLOW);
    assert_eq!(rules.mode("send"), MODE_ASK);
    assert_eq!(rules.mode("delete"), MODE_BLOCK);
    assert_eq!(rules.mode("unheard_of"), MODE_ASK);
    rules.otherwise = MODE_BLOCK.to_owned();
    assert_eq!(rules.mode("unheard_of"), MODE_BLOCK);
    // every tool allowed is the user's to say, in so many words
    rules.otherwise = MODE_ALLOW.to_owned();
    assert_eq!(rules.mode("unheard_of"), MODE_ALLOW);
    // and a tool named is still held to what was said of it
    assert_eq!(rules.mode("delete"), MODE_BLOCK);
}

#[test]
fn a_mode_this_code_does_not_know_is_a_no() {
    // rules read from a repo are checked first; this is the answer alone
    let mut rules = rules();
    rules.tools[0].mode = "maybe".to_owned();
    assert_eq!(rules.mode("read"), MODE_BLOCK);
    rules.otherwise = "whatever".to_owned();
    assert_eq!(rules.mode("new_tool"), MODE_BLOCK);
}

#[test]
fn rules_read_back_and_live_under_the_service_they_are_for() {
    let written = rules();

    let record = written.record().unwrap();

    assert_eq!(Rules::read(&record).unwrap(), written);
    assert_eq!(Rules::lexicon_json()["defs"]["main"]["key"], "any");
    assert_eq!(Rules::key(SERVICE), SERVICE);
}

#[test]
fn rules_that_say_something_unclear_are_not_rules() {
    let mut unclear = rules();
    unclear.otherwise = "sometimes".to_owned();
    let mut vague = rules();
    vague.tools[0].mode = "maybe".to_owned();
    let mut twice = rules();
    twice.tools.push(rule("read", MODE_BLOCK));
    let mut unaddressed = rules();
    unaddressed.service = "fetch".to_owned();

    assert!(unclear.record().is_err());
    assert!(refused(&vague).contains(r#"the mode of "read" is "maybe""#));
    assert!(refused(&twice).ends_with(r#"two rules name the tool "read""#));
    assert!(unaddressed.record().is_err());
}

#[test]
fn an_approval_answers_one_call_and_is_kept_under_its_hash() {
    let yes = approval(true);
    let mut misnamed = approval(true);
    misnamed.call = named(SERVICE, Tool::NSID, "read", TOOL_CID);

    assert_eq!(Approval::read(&yes.record().unwrap()).unwrap(), yes);
    // one key per call: the same bytes at another address are another call
    let mut elsewhere = yes.call.clone();
    elsewhere.uri = format!("at://{STRANGER}/here.geese.call/c1");
    let mut changed = yes.call.clone();
    changed.cid = OTHER_CID.to_owned();
    let key = Approval::key(&yes.call);
    assert_eq!(key, Approval::key(&call_ref()));
    assert_ne!(key, Approval::key(&elsewhere));
    assert_ne!(key, Approval::key(&changed));
    // and it is a record key a repo takes
    assert!(key.len() < 100 && key.chars().all(|c| c.is_ascii_alphanumeric()));
    assert_eq!(Approval::lexicon_json()["defs"]["main"]["key"], "any");
    assert!(refused(&misnamed).contains("`call` must name a here.geese.call"));
}

#[test]
fn every_reason_makes_a_refusal_a_person_can_read() {
    let mut codes = std::collections::HashSet::new();
    for reason in Reason::ALL {
        let refusal = Refusal::of(call_ref(), reason, WHEN.to_owned());

        assert_eq!(Refusal::read(&refusal.record().unwrap()).unwrap(), refusal);
        assert_eq!(refusal.reason, reason.code());
        assert!(refusal.detail.len() > 20, "{reason:?}");
        assert!(codes.insert(reason.code()), "{reason:?}");
    }
}

#[test]
fn a_failed_call_says_what_went_wrong_in_as_much_as_a_record_holds() {
    let short = Refusal::failed(call_ref(), "the server said no", WHEN.to_owned());
    // more than fits, in characters of more than one byte
    let long = Refusal::failed(call_ref(), &"é".repeat(5000), WHEN.to_owned());

    assert_eq!(short.reason, "failed");
    assert!(short.detail.starts_with(Reason::Failed.says()));
    assert!(short.detail.ends_with(": the server said no"));
    assert_eq!(Refusal::read(&short.record().unwrap()).unwrap(), short);
    assert_eq!(long.detail.chars().count(), 1000);
    assert_eq!(Refusal::read(&long.record().unwrap()).unwrap(), long);
    // a refusal is kept under its call's key, like a result
    assert_eq!(Refusal::lexicon_json()["defs"]["main"]["key"], "any");
}

#[test]
fn a_refusal_names_a_call_and_a_known_reason() {
    let mut unknown = Refusal::of(call_ref(), Reason::Blocked, WHEN.to_owned());
    unknown.reason = "tired".to_owned();
    let mut misnamed = Refusal::of(call_ref(), Reason::Blocked, WHEN.to_owned());
    misnamed.call = named(SERVICE, Tool::NSID, "read", TOOL_CID);

    assert!(refused(&unknown).contains(r#"`reason` is "tired""#));
    assert!(refused(&misnamed).contains("`call` must name a here.geese.call"));
}
