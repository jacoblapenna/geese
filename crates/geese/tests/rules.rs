//! What a service peer does with a call, and that the answer starts at no.

#![allow(
    clippy::unwrap_used,
    reason = "a failed unwrap in a test helper is a failed test"
)]

use fastatp::lexicon::Lexicon;
use geese::records::{Call, InferenceResult, Record, Ref, Tool};
use geese::rules::{
    Approval, Asked, Caller, Decision, MODE_ALLOW, MODE_ASK, MODE_BLOCK, RULES_KEY, Reason,
    Refusal, Rules, Standing, ToolRule, decide,
};

const WHEN: &str = "2026-12-18T09:30:00.000Z";
const SERVICE: &str = "did:key:zDnaerDaTF5BXEavCrfRZEk316dpbLsfPDZ3WJ5hRTPFU2169";
const CONCIERGE: &str = "did:key:zDnaeTiq1PdzvZXUaMdezchcMJQpBdH2VN4pgrrEhMCCbmwSb";
const STRANGER: &str = "did:key:zDnaeXduWbJ1b2Kgjf3RCdfc6Wd86iVVHQkCiZVUJNQvr1Rgc";
const TOOL_CID: &str = "bafyreidfayvfuwqa7qlnopdjiqrxzs6blmoeu4rujcjtnci5beludirz2a";
const CALL_CID: &str = "bafyreifjjcie6lypi6ny7amxnfftagclbuxndqonfipmb64f2km2devei4";
const OTHER_CID: &str = "bafyreigh2akiscaildcqabsyg3dfr6chu3fgpregiymsck7e7aqa4s52zy";
const NOW: i64 = 1_800_000_000_000_000;
const SECOND: i64 = 1_000_000;

fn named(did: &str, collection: &str, rkey: &str, cid: &str) -> Ref {
    Ref {
        uri: format!("at://{did}/{collection}/{rkey}"),
        cid: cid.to_owned(),
    }
}

fn call_ref() -> Ref {
    named(CONCIERGE, Call::NSID, "c1", CALL_CID)
}

fn call(tool: &str) -> Call {
    Call {
        proposal: named(CONCIERGE, InferenceResult::NSID, "p", OTHER_CID),
        id: "call-1".to_owned(),
        tool: named(SERVICE, Tool::NSID, tool, TOOL_CID),
        name: tool.to_owned(),
        arguments: "{}".to_owned(),
        created_at: WHEN.to_owned(),
    }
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
        callers: vec![Caller::of(CONCIERGE)],
        tools: vec![
            rule("read", MODE_ALLOW),
            rule("send", MODE_ASK),
            rule("delete", MODE_BLOCK),
        ],
        otherwise: MODE_ASK.to_owned(),
        fresh_for_seconds: None,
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

/// Decide a call of `tool`, by the concierge, with these rules and this
/// answer from the user.
fn decided(tool: &str, rules: Option<&Rules>, approval: Option<&Approval>) -> Decision {
    let (named, call) = (call_ref(), call(tool));
    decide(
        Asked {
            named: &named,
            call: &call,
            service: SERVICE,
            held_tool: Some(TOOL_CID),
        },
        Standing {
            rules,
            approval,
            last_commit_micros: Some(NOW - 5 * SECOND),
            now_micros: NOW,
        },
    )
}

fn refused<R: Record>(record: &R) -> String {
    record.record().unwrap_err().to_string()
}

#[test]
fn with_no_rules_nothing_runs() {
    assert_eq!(
        decided("read", None, Some(&approval(true))),
        Decision::Refuse(Reason::NoRules)
    );
}

#[test]
fn a_tool_the_user_allowed_runs() {
    assert_eq!(decided("read", Some(&rules()), None), Decision::Run);
}

#[test]
fn a_tool_that_asks_waits_for_the_user_then_does_as_they_say() {
    let rules = rules();

    assert_eq!(decided("send", Some(&rules), None), Decision::AwaitApproval);
    assert_eq!(
        decided("send", Some(&rules), Some(&approval(true))),
        Decision::Run
    );
    assert_eq!(
        decided("send", Some(&rules), Some(&approval(false))),
        Decision::Refuse(Reason::Denied)
    );
}

#[test]
fn a_blocked_tool_never_runs_whatever_the_user_approved() {
    assert_eq!(
        decided("delete", Some(&rules()), Some(&approval(true))),
        Decision::Refuse(Reason::Blocked)
    );
}

#[test]
fn a_tool_the_rules_do_not_name_is_asked_about_or_blocked() {
    let mut rules = rules();

    assert_eq!(
        decided("new_tool", Some(&rules), None),
        Decision::AwaitApproval
    );
    rules.otherwise = MODE_BLOCK.to_owned();
    assert_eq!(
        decided("new_tool", Some(&rules), Some(&approval(true))),
        Decision::Refuse(Reason::Blocked)
    );
}

#[test]
fn a_mode_this_code_does_not_know_is_a_no() {
    // rules read from a repo are checked first; this is the decision alone
    let mut rules = rules();
    rules.tools[0].mode = "maybe".to_owned();
    rules.otherwise = MODE_ALLOW.to_owned();

    assert_eq!(
        decided("read", Some(&rules), None),
        Decision::Refuse(Reason::Blocked)
    );
    // `otherwise: allow` is refused when the record is read, and if rules
    // that skipped that check got this far, a tool nobody named still
    // would not run
    assert!(rules.record().is_err());
    assert_eq!(rules.mode("new_tool"), MODE_BLOCK);
    assert_eq!(
        decided("new_tool", Some(&rules), Some(&approval(true))),
        Decision::Refuse(Reason::Blocked)
    );
    rules.otherwise = "whatever".to_owned();
    assert_eq!(rules.mode("new_tool"), MODE_BLOCK);
}

#[test]
fn an_approval_of_another_call_is_no_answer() {
    let rules = rules();
    let mut other = approval(true);
    other.call.uri = format!("at://{CONCIERGE}/here.geese.call/c2");
    let mut changed = approval(true);
    changed.call.cid = OTHER_CID.to_owned();

    assert_eq!(
        decided("send", Some(&rules), Some(&other)),
        Decision::AwaitApproval
    );
    assert_eq!(
        decided("send", Some(&rules), Some(&changed)),
        Decision::AwaitApproval
    );
}

#[test]
fn rules_for_another_service_are_not_this_ones() {
    let mut rules = rules();
    rules.service = STRANGER.to_owned();

    assert_eq!(
        decided("read", Some(&rules), None),
        Decision::Refuse(Reason::OtherService)
    );
}

#[test]
fn a_caller_the_rules_do_not_name_is_refused() {
    let mut rules = rules();
    rules.callers = vec![Caller::of(STRANGER)];

    assert_eq!(
        decided("read", Some(&rules), Some(&approval(true))),
        Decision::Refuse(Reason::Caller)
    );
    rules.callers.clear();
    assert_eq!(
        decided("read", Some(&rules), None),
        Decision::Refuse(Reason::Caller)
    );
}

/// Decide an allowed call whose tool ref and held tool are as given.
fn decided_with_tool(tool: Ref, held: Option<&str>) -> Decision {
    let (named, mut call, rules) = (call_ref(), call("read"), rules());
    call.tool = tool;
    decide(
        Asked {
            named: &named,
            call: &call,
            service: SERVICE,
            held_tool: held,
        },
        Standing {
            rules: Some(&rules),
            approval: None,
            last_commit_micros: Some(NOW),
            now_micros: NOW,
        },
    )
}

#[test]
fn a_call_for_a_tool_this_service_does_not_hold_now_is_refused() {
    let held = named(SERVICE, Tool::NSID, "read", TOOL_CID);
    let elsewhere = named(STRANGER, Tool::NSID, "read", TOOL_CID);
    let changed = Decision::Refuse(Reason::ToolChanged);

    assert_eq!(
        decided_with_tool(held.clone(), Some(TOOL_CID)),
        Decision::Run
    );
    // the service has since rewritten the tool, or dropped it
    assert_eq!(decided_with_tool(held.clone(), Some(OTHER_CID)), changed);
    assert_eq!(decided_with_tool(held, None), changed);
    // a tool record in someone else's repo
    assert_eq!(decided_with_tool(elsewhere, Some(TOOL_CID)), changed);
}

/// Decide an allowed call under rules fresh for `fresh_for`, the user last
/// seen `age` ago.
fn decided_at(fresh_for: Option<i64>, age: Option<i64>) -> Decision {
    let (named, call, mut rules) = (call_ref(), call("read"), rules());
    rules.fresh_for_seconds = fresh_for;
    decide(
        Asked {
            named: &named,
            call: &call,
            service: SERVICE,
            held_tool: Some(TOOL_CID),
        },
        Standing {
            rules: Some(&rules),
            approval: None,
            last_commit_micros: age.map(|age| NOW - age),
            now_micros: NOW,
        },
    )
}

#[test]
fn a_user_who_stops_showing_up_stops_the_service() {
    let stale = Decision::Refuse(Reason::Stale);

    assert_eq!(decided_at(Some(60), Some(59 * SECOND)), Decision::Run);
    assert_eq!(decided_at(Some(60), Some(60 * SECOND)), stale);
    assert_eq!(decided_at(Some(60), Some(3600 * SECOND)), stale);
    // never seen at all
    assert_eq!(decided_at(Some(60), None), stale);
    // zero is how the user says stop
    assert_eq!(decided_at(Some(0), Some(0)), stale);
}

#[test]
fn rules_with_no_limit_never_go_stale() {
    assert_eq!(decided_at(None, Some(i64::MAX / 2)), Decision::Run);
    assert_eq!(decided_at(None, None), Decision::Run);
}

#[test]
fn a_clock_that_disagrees_does_not_overflow_or_panic() {
    // the user's clock ahead of the service's: seen "in the future"
    assert_eq!(decided_at(Some(60), Some(-30 * SECOND)), Decision::Run);
    assert_eq!(
        decided_at(Some(i64::MAX), Some(3600 * SECOND)),
        Decision::Run
    );
    let (named, call, mut rules) = (call_ref(), call("read"), rules());
    rules.fresh_for_seconds = Some(60);
    let extreme = decide(
        Asked {
            named: &named,
            call: &call,
            service: SERVICE,
            held_tool: Some(TOOL_CID),
        },
        Standing {
            rules: Some(&rules),
            approval: None,
            last_commit_micros: Some(i64::MIN),
            now_micros: i64::MAX,
        },
    );
    assert_eq!(extreme, Decision::Refuse(Reason::Stale));
}

#[test]
fn an_approval_just_signed_is_the_user_being_seen() {
    // stale rules, a tool that asks: the service waits for the user and
    // does not refuse, because the answer will itself be a fresh commit
    let (named, call, mut rules) = (call_ref(), call("send"), rules());
    rules.fresh_for_seconds = Some(60);
    let asked = Asked {
        named: &named,
        call: &call,
        service: SERVICE,
        held_tool: Some(TOOL_CID),
    };
    let long_ago = Standing {
        rules: Some(&rules),
        approval: None,
        last_commit_micros: Some(NOW - 3600 * SECOND),
        now_micros: NOW,
    };
    let yes = approval(true);

    assert_eq!(decide(asked, long_ago), Decision::AwaitApproval);
    let answered = Standing {
        approval: Some(&yes),
        last_commit_micros: Some(NOW - SECOND),
        ..long_ago
    };
    assert_eq!(decide(asked, answered), Decision::Run);
    // an old approval does not outlive the freshness the user set
    let old_answer = Standing {
        approval: Some(&yes),
        ..long_ago
    };
    assert_eq!(decide(asked, old_answer), Decision::Refuse(Reason::Stale));
}

#[test]
fn rules_read_back_and_live_under_one_key() {
    let mut written = rules();
    written.fresh_for_seconds = Some(86_400);

    let record = written.record().unwrap();

    assert_eq!(Rules::read(&record).unwrap(), written);
    assert_eq!(
        record.get("freshForSeconds").unwrap().as_integer(),
        Some(86_400)
    );
    assert_eq!(
        Rules::lexicon_json()["defs"]["main"]["key"],
        format!("literal:{RULES_KEY}")
    );
    assert_eq!(written.mode("read"), MODE_ALLOW);
    assert_eq!(written.mode("delete"), MODE_BLOCK);
    assert_eq!(written.mode("unheard_of"), MODE_ASK);
}

#[test]
fn rules_that_could_let_an_unnamed_tool_run_are_not_rules() {
    let mut open = rules();
    open.otherwise = MODE_ALLOW.to_owned();
    let mut vague = rules();
    vague.tools[0].mode = "maybe".to_owned();
    let mut twice = rules();
    twice.tools.push(rule("read", MODE_BLOCK));
    let mut negative = rules();
    negative.fresh_for_seconds = Some(-1);

    assert!(
        refused(&open).contains("never allowed"),
        "{}",
        refused(&open)
    );
    assert!(refused(&vague).contains(r#"the mode of "read" is "maybe""#));
    assert!(refused(&twice).ends_with(r#"two rules name the tool "read""#));
    assert!(negative.record().is_err());
}

#[test]
fn callers_and_the_service_are_dids() {
    let mut twice = rules();
    twice.callers.push(Caller::of(CONCIERGE));
    let mut unaddressed = rules();
    unaddressed.service = "fetch".to_owned();

    for not_a_did in ["the concierge", "did:", "did:key", "did::x", ""] {
        let mut nameless = rules();
        nameless.callers = vec![Caller::of(not_a_did)];
        assert!(nameless.record().is_err(), "{not_a_did:?}");
    }
    assert!(refused(&twice).ends_with("is named twice"));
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
