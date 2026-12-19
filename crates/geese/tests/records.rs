//! What is, and is not, a record of each type.

#![allow(
    clippy::unwrap_used,
    reason = "a failed unwrap in a test helper is a failed test"
)]

use fastatp::dagcbor::Value;
use fastatp::lexicon::Lexicon;
use geese::NAMESPACE;
use geese::records::{
    Ask, Call, CarriedRefusal, CarriedResult, FINISH_CALLS, FINISH_ERROR, FINISH_STOP,
    InferenceRequest, InferenceResult, JSON_MAX, OfferedTool, ProposedCall, RECORDS, Record, Ref,
    Tool, ToolResult, cid_of,
};
use geese::rules::Refusal;

const WHEN: &str = "2026-12-18T09:30:00.000Z";
const CID: &str = "bafyreidfayvfuwqa7qlnopdjiqrxzs6blmoeu4rujcjtnci5beludirz2a";
const DID: &str = "did:key:zDnaerDaTF5BXEavCrfRZEk316dpbLsfPDZ3WJ5hRTPFU2169";

fn named(collection: &str, rkey: &str) -> Ref {
    Ref {
        uri: format!("at://{DID}/{collection}/{rkey}"),
        cid: CID.to_owned(),
    }
}

fn tool_definition() -> String {
    r#"{"name": "add", "inputSchema": {"type": "object"}}"#.to_owned()
}

fn tool() -> Tool {
    Tool {
        name: "add".to_owned(),
        definition: tool_definition(),
        created_at: WHEN.to_owned(),
    }
}

fn request() -> InferenceRequest {
    InferenceRequest {
        said: named(Ask::NSID, "a"),
        words: "Add two and two.".to_owned(),
        tools: vec![OfferedTool {
            tool: named(Tool::NSID, "add"),
            name: "add".to_owned(),
            definition: tool_definition(),
        }],
        after: None,
        results: vec![],
        refusals: Vec::new(),
        created_at: WHEN.to_owned(),
    }
}

fn proposal() -> InferenceResult {
    InferenceResult {
        request: named(InferenceRequest::NSID, "r"),
        model: "stand-in".to_owned(),
        text: None,
        calls: vec![ProposedCall {
            id: "call-1".to_owned(),
            name: "add".to_owned(),
            arguments: r#"{"a": 2, "b": 2.0}"#.to_owned(),
        }],
        finish: FINISH_CALLS.to_owned(),
        error: None,
        created_at: WHEN.to_owned(),
    }
}

fn call() -> Call {
    Call {
        proposal: named(InferenceResult::NSID, "p"),
        id: "call-1".to_owned(),
        tool: named(Tool::NSID, "add"),
        name: "add".to_owned(),
        arguments: r#"{"a": 2, "b": 2.0}"#.to_owned(),
        created_at: WHEN.to_owned(),
    }
}

fn result(answer: &str, is_error: bool) -> ToolResult {
    ToolResult {
        call: named(Call::NSID, "c"),
        answer: answer.to_owned(),
        is_error,
        created_at: WHEN.to_owned(),
    }
}

/// The refusal a record gets, as text.
fn refused<R: Record>(record: &R) -> String {
    record.record().unwrap_err().to_string()
}

#[test]
fn every_type_is_named_in_the_namespace() {
    for nsid in RECORDS {
        assert!(nsid.starts_with(&format!("{NAMESPACE}.")), "{nsid}");
    }
    assert_eq!(
        RECORDS,
        [
            "here.geese.ask",
            "here.geese.tool",
            "here.geese.inference.request",
            "here.geese.inference.result",
            "here.geese.call",
            "here.geese.result",
        ]
    );
}

#[test]
fn every_type_has_a_lexicon_anyone_can_check_a_record_against() {
    let docs = [
        Ask::lexicon_json(),
        Tool::lexicon_json(),
        InferenceRequest::lexicon_json(),
        InferenceResult::lexicon_json(),
        Call::lexicon_json(),
        ToolResult::lexicon_json(),
    ];

    for (doc, nsid) in docs.iter().zip(RECORDS) {
        assert_eq!(doc["lexicon"], 1);
        assert_eq!(doc["id"], nsid);
        assert_eq!(doc["defs"]["main"]["type"], "record");
        assert!(doc["defs"]["main"]["description"].is_string(), "{nsid}");
    }
    // a tool is kept under a key made from its name and a result under
    // one made from its call; everything else under a TID
    // and a proposal under one made from its request
    for keyed in [1, 3, 5] {
        assert_eq!(docs[keyed]["defs"]["main"]["key"], "any");
    }
    for (at, doc) in docs.iter().enumerate() {
        if ![1, 3, 5].contains(&at) {
            assert_eq!(doc["defs"]["main"]["key"], "tid", "{}", RECORDS[at]);
        }
    }
}

#[test]
fn a_tool_of_any_name_has_a_key_a_repo_takes() {
    let plain = Tool::key("echo");
    let awkward = Tool::key("files/read all: now!");

    assert_ne!(plain, awkward);
    assert_eq!(plain, Tool::key("echo"));
    for key in [plain, awkward] {
        assert!(key.len() < 100 && key.chars().all(|c| c.is_ascii_alphanumeric()));
    }
}

#[test]
fn fields_are_camel_case_on_the_wire() {
    let record = result(r#"{"content": [], "isError": true}"#, true)
        .record()
        .unwrap();

    assert_eq!(record.get("isError"), Some(&Value::Bool(true)));
    assert_eq!(record.get("createdAt").and_then(Value::as_str), Some(WHEN));
    assert!(record.get("is_error").is_none());
    assert!(record.get("created_at").is_none());
}

#[test]
fn every_type_reads_back_what_it_wrote() {
    let asked = Ask {
        text: "Add two and two.".to_owned(),
        created_at: WHEN.to_owned(),
    };
    assert_eq!(Ask::read(&asked.record().unwrap()).unwrap(), asked);
    assert_eq!(Tool::read(&tool().record().unwrap()).unwrap(), tool());
    assert_eq!(
        InferenceRequest::read(&request().record().unwrap()).unwrap(),
        request()
    );
    assert_eq!(
        InferenceResult::read(&proposal().record().unwrap()).unwrap(),
        proposal()
    );
    assert_eq!(Call::read(&call().record().unwrap()).unwrap(), call());
    let answered = result(r#"{"content": []}"#, false);
    assert_eq!(
        ToolResult::read(&answered.record().unwrap()).unwrap(),
        answered
    );
}

#[test]
fn a_record_of_one_type_is_not_read_as_another() {
    let record = call().record().unwrap();

    let refused = Ask::read(&record).unwrap_err();

    assert_eq!(refused.nsid, "here.geese.ask");
    assert!(refused.to_string().contains("$type"), "{refused}");
}

#[test]
fn a_ref_reads_its_own_address() {
    let value = tool().record().unwrap();

    let to = Ref::to(DID, Tool::NSID, "add", &value).unwrap();

    assert_eq!(to.uri, format!("at://{DID}/here.geese.tool/add"));
    assert_eq!(to.cid, cid_of(&value).unwrap().to_string());
    assert_eq!(to.did(), DID);
    assert_eq!(to.collection(), "here.geese.tool");
    assert_eq!(to.rkey(), "add");
}

#[test]
fn a_ref_that_is_no_address_names_nothing() {
    let nothing = Ref {
        uri: "https://example.com/a/b".to_owned(),
        cid: CID.to_owned(),
    };

    assert_eq!(nothing.did(), "");
    assert_eq!(nothing.collection(), "");
    assert_eq!(nothing.rkey(), "");
}

#[test]
fn a_ref_needs_a_real_address_and_hash() {
    let mut bad_uri = call();
    bad_uri.tool.uri = "https://example.com/tool".to_owned();
    let mut bad_cid = call();
    bad_cid.tool.cid = "not-a-cid".to_owned();

    assert!(refused(&bad_uri).contains("tool"), "{}", refused(&bad_uri));
    assert!(refused(&bad_cid).contains("tool"), "{}", refused(&bad_cid));
}

#[test]
fn arguments_must_be_a_json_object() {
    for text in ["", "{not json", "[1, 2]", "\"a string\"", "7", "null"] {
        let mut made = call();
        made.arguments = text.to_owned();
        assert!(refused(&made).contains("the arguments"), "{text:?}");

        let mut proposed = proposal();
        proposed.calls[0].arguments = text.to_owned();
        assert!(
            refused(&proposed).contains("a proposed call's arguments"),
            "{text:?}"
        );
    }
}

#[test]
fn what_some_parsers_read_but_json_does_not_have_is_refused() {
    for constant in ["NaN", "Infinity", "-Infinity"] {
        let mut made = call();
        made.arguments = format!(r#"{{"x": {constant}}}"#);

        assert!(refused(&made).contains("is not JSON"), "{constant}");
    }
}

#[test]
fn json_too_large_for_a_record_is_refused() {
    let padding = "x".repeat(JSON_MAX);
    let mut made = call();
    made.arguments = format!(r#"{{"x": "{padding}"}}"#);

    assert!(refused(&made).contains("arguments"), "{}", refused(&made));
}

#[test]
fn the_size_limit_counts_bytes_and_not_characters() {
    // a two-byte character: just under the limit in characters, over in bytes
    let wrapper = r#"{"x": ""}"#.len();
    let fits = "x".repeat(JSON_MAX - wrapper);
    let over = "é".repeat(JSON_MAX / 2);
    let mut made = call();

    made.arguments = format!(r#"{{"x": "{fits}"}}"#);
    assert_eq!(made.arguments.len(), JSON_MAX);
    assert!(made.record().is_ok());

    made.arguments = format!(r#"{{"x": "{over}"}}"#);
    assert!(made.arguments.chars().count() < JSON_MAX);
    assert!(made.record().is_err());
}

#[test]
fn an_ask_needs_words_and_a_tool_needs_a_name() {
    let silent = Ask {
        text: String::new(),
        created_at: WHEN.to_owned(),
    };
    let mut nameless = tool();
    nameless.name = String::new();
    let undated = Ask {
        text: "Hello.".to_owned(),
        created_at: "yesterday".to_owned(),
    };

    assert!(refused(&silent).contains("text"), "{}", refused(&silent));
    assert!(silent.record().is_err());
    assert!(nameless.record().is_err());
    assert!(
        refused(&undated).contains("createdAt"),
        "{}",
        refused(&undated)
    );
}

#[test]
fn a_tool_keeps_everything_its_server_said() {
    // fields no revision of MCP names, and a fractional number
    let said = r#"{"name": "add", "description": "Adds.", "inputSchema": {"type": "object", "x-weight": 0.7}, "annotations": {"readOnlyHint": true}, "vendor": {"a": [1, 2.5]}}"#;
    let kept = Tool {
        name: "add".to_owned(),
        definition: said.to_owned(),
        created_at: WHEN.to_owned(),
    };

    let read = Tool::read(&kept.record().unwrap()).unwrap();

    assert_eq!(read.definition, said);
    assert_eq!(read.description().as_deref(), Some("Adds."));
    assert_eq!(read.input_schema().unwrap()["x-weight"], 0.7);
    assert_eq!(tool().description(), None);
}

#[test]
fn a_tool_is_the_one_its_definition_names() {
    let mut other = tool();
    other.name = "subtract".to_owned();
    let mut schemaless = tool();
    schemaless.definition = r#"{"name": "add"}"#.to_owned();
    let mut listed = tool();
    listed.definition = "[]".to_owned();

    assert!(refused(&other).ends_with("the definition is for another tool than `name` says"));
    assert!(refused(&schemaless).ends_with("the definition has no inputSchema object"));
    assert!(refused(&listed).ends_with("the definition must be a JSON object"));
    assert_eq!(listed.description(), None);
    assert_eq!(listed.input_schema(), None);
}

#[test]
fn an_answer_must_be_a_tool_result() {
    for answer in ["", "{not json", r#"{"type": "text"}"#, "null", "[]"] {
        assert!(result(answer, false).record().is_err(), "{answer:?}");
    }
    let odd = result(r#"{"content": [], "isError": "no"}"#, false);

    assert!(refused(&odd).ends_with("the answer's isError is not true or false"));
}

#[test]
fn a_failed_tool_is_a_result_that_says_so() {
    let failed = r#"{"content": [{"type": "text", "text": "no such zone"}], "isError": true}"#;

    assert!(result(failed, true).record().is_ok());
    // the lifted flag is the answer's own, both ways
    assert!(refused(&result(failed, false)).ends_with("`isError` is not what the answer says"));
    let fine = r#"{"content": []}"#;
    assert!(refused(&result(fine, true)).ends_with("`isError` is not what the answer says"));
}

#[test]
fn one_name_is_one_tool_in_a_request() {
    let mut twice = request();
    twice.tools.push(twice.tools[0].clone());

    assert!(refused(&twice).ends_with(r#"two tools are offered as "add""#));
    assert!(request().offered("add").is_some());
    assert!(request().offered("subtract").is_none());
}

#[test]
fn results_are_carried_only_after_a_proposal() {
    let carried = CarriedResult {
        result: named(ToolResult::NSID, "x"),
        call: named(Call::NSID, "c"),
        id: "call-1".to_owned(),
        answer: r#"{"content": []}"#.to_owned(),
        is_error: false,
    };
    let mut orphaned = request();
    orphaned.results.push(carried.clone());
    let mut followed = orphaned.clone();
    followed.after = Some(named(InferenceResult::NSID, "p"));
    let mut garbled = followed.clone();
    garbled.results[0].answer = "14:02".to_owned();
    let mut mistold = request();
    mistold.tools[0].definition = "add".to_owned();

    assert!(refused(&orphaned).ends_with("name it in `after`"));
    assert_eq!(
        InferenceRequest::read(&followed.record().unwrap()).unwrap(),
        followed
    );
    assert!(refused(&garbled).contains("a carried result's answer is not JSON"));
    assert!(refused(&mistold).contains("an offered tool's definition is not JSON"));
}

#[test]
fn a_proposal_finishes_with_calls_when_and_only_when_it_proposes_some() {
    let mut stopped_with_calls = proposal();
    stopped_with_calls.finish = FINISH_STOP.to_owned();
    let mut calls_with_none = proposal();
    calls_with_none.calls.clear();
    let mut said = calls_with_none.clone();
    said.finish = FINISH_STOP.to_owned();
    said.text = Some("Four.".to_owned());
    let mut unknown = said.clone();
    unknown.finish = "bored".to_owned();

    let rule = "`finish` is \"calls\" when, and only when, calls are proposed";
    assert!(refused(&stopped_with_calls).ends_with(rule));
    assert!(refused(&calls_with_none).ends_with(rule));
    assert_eq!(
        InferenceResult::read(&said.record().unwrap()).unwrap(),
        said
    );
    assert!(refused(&unknown).contains(r#"`finish` is "bored""#));
}

#[test]
fn a_proposal_that_failed_says_why_and_no_other_does() {
    let mut failed = proposal();
    failed.calls.clear();
    failed.finish = FINISH_ERROR.to_owned();
    let unexplained = failed.clone();
    failed.error = Some("the model did not answer".to_owned());
    let mut empty = failed.clone();
    empty.error = Some(String::new());
    let mut explained_success = proposal();
    explained_success.error = Some("nothing went wrong".to_owned());

    assert_eq!(
        InferenceResult::read(&failed.record().unwrap()).unwrap(),
        failed
    );
    let rule = "`error` says why when, and only when, `finish` is \"error\"";
    assert!(refused(&unexplained).ends_with(rule));
    assert!(refused(&explained_success).ends_with(rule));
    // and saying nothing is not saying why
    assert!(refused(&empty).contains("error"));
}

#[test]
fn two_results_are_not_carried_for_one_proposed_call() {
    let result = named(ToolResult::NSID, "x");
    let mut twice = carrying(result, named(Call::NSID, "c"), r#"{"content": []}"#, false);
    twice.results.push(twice.results[0].clone());

    assert!(refused(&twice).contains(r#"two carried results answer the proposed call "call-1""#));
}

#[test]
fn proposed_calls_are_told_apart_by_id() {
    let mut twice = proposal();
    twice.calls.push(twice.calls[0].clone());

    assert!(refused(&twice).ends_with(r#"two proposed calls share the id "call-1""#));
    assert!(proposal().proposed("call-1").is_some());
    assert!(proposal().proposed("call-2").is_none());
}

#[test]
fn a_record_that_breaks_a_rule_is_not_read_either() {
    // made past the rules, as a peer that skipped them would sign it
    let mut made = call();
    made.arguments = "[]".to_owned();
    let raw = made.to_value().unwrap();

    let refused = Call::read(&raw).unwrap_err();

    assert_eq!(
        refused.to_string(),
        "not a valid here.geese.call: the arguments must be a JSON object"
    );
}

#[test]
fn a_ref_names_the_type_of_record_its_field_is_for() {
    let wrong = named(Ask::NSID, "x");
    let mut said = request();
    said.said = named(Call::NSID, "x");
    let mut after = request();
    after.after = Some(wrong.clone());
    let mut offered = request();
    offered.tools[0].tool = wrong.clone();
    let mut answers = proposal();
    answers.request = wrong.clone();
    let mut from = call();
    from.proposal = wrong.clone();
    let mut tooled = call();
    tooled.tool = wrong.clone();
    let mut answered = result(r#"{"content": []}"#, false);
    answered.call = wrong.clone();

    assert!(refused(&said).contains("`said` must name a here.geese.ask, not at://"));
    assert!(refused(&after).contains("`after` must name a here.geese.inference.result"));
    assert!(refused(&offered).contains("an offered tool must name a here.geese.tool"));
    assert!(refused(&answers).contains("`request` must name a here.geese.inference.request"));
    assert!(refused(&from).contains("`proposal` must name a here.geese.inference.result"));
    assert!(refused(&tooled).contains("`tool` must name a here.geese.tool"));
    assert!(refused(&answered).contains("`call` must name a here.geese.call"));
}

fn carrying(result: Ref, call: Ref, answer: &str, is_error: bool) -> InferenceRequest {
    let mut followed = request();
    followed.after = Some(named(InferenceResult::NSID, "p"));
    followed.results.push(CarriedResult {
        result,
        call,
        id: "call-1".to_owned(),
        answer: answer.to_owned(),
        is_error,
    });
    followed
}

#[test]
fn a_carried_result_is_held_to_what_a_result_is() {
    let (result, call) = (named(ToolResult::NSID, "x"), named(Call::NSID, "c"));
    let fine = r#"{"content": []}"#;
    let failed = r#"{"content": [], "isError": true}"#;
    let wrong = named(Ask::NSID, "x");

    assert!(
        carrying(result.clone(), call.clone(), failed, true)
            .record()
            .is_ok()
    );
    let flag = "a carried result's `isError` is not what its answer says";
    assert!(refused(&carrying(result.clone(), call.clone(), failed, false)).ends_with(flag));
    assert!(refused(&carrying(result.clone(), call.clone(), fine, true)).ends_with(flag));
    assert!(
        refused(&carrying(result.clone(), call.clone(), "{}", false))
            .ends_with("a carried result's answer has no content list")
    );
    assert!(
        refused(&carrying(wrong.clone(), call, fine, false))
            .contains("a carried result must name a here.geese.result")
    );
    assert!(
        refused(&carrying(result, wrong, fine, false))
            .contains("a carried result's call must name a here.geese.call")
    );
}

#[test]
fn an_offered_tool_is_held_to_what_a_tool_is() {
    let mut nameless = request();
    nameless.tools[0].definition = r#"{"inputSchema": {}}"#.to_owned();
    let mut schemaless = request();
    schemaless.tools[0].definition = r#"{"name": "add"}"#.to_owned();
    // shown to the model under another name than the service's own
    let mut renamed = request();
    renamed.tools[0].name = "math__add".to_owned();

    assert!(refused(&nameless).ends_with("an offered tool's definition has no name"));
    assert!(
        refused(&schemaless).ends_with("an offered tool's definition has no inputSchema object")
    );
    assert!(renamed.record().is_ok());
}

#[test]
fn a_refusal_is_carried_after_a_proposal_and_never_beside_a_result_for_one_call() {
    let carried = CarriedRefusal {
        refusal: named(Refusal::NSID, "x"),
        call: named(Call::NSID, "c"),
        id: "call-2".to_owned(),
        reason: "blocked".to_owned(),
        detail: "The user's rules block this tool.".to_owned(),
    };
    let mut orphaned = request();
    orphaned.refusals.push(carried.clone());
    let result = named(ToolResult::NSID, "x");
    let mut followed = carrying(result, named(Call::NSID, "c"), r#"{"content": []}"#, false);
    followed.refusals.push(carried.clone());
    let mut both = followed.clone();
    both.refusals[0].id = "call-1".to_owned();
    let mut twice = followed.clone();
    twice.refusals.push(carried);
    let mut of_a_result = followed.clone();
    of_a_result.refusals[0].refusal = named(ToolResult::NSID, "x");
    let mut for_a_tool = followed.clone();
    for_a_tool.refusals[0].call = named(Tool::NSID, "add");

    assert!(refused(&orphaned).ends_with("name it in `after`"));
    assert_eq!(
        InferenceRequest::read(&followed.record().unwrap()).unwrap(),
        followed
    );
    let one_answer = r#"two carried answers are for the proposed call "call-1""#;
    assert!(refused(&both).contains(one_answer));
    assert!(refused(&twice).contains(&one_answer.replace("call-1", "call-2")));
    assert!(refused(&of_a_result).contains("a carried refusal must name a here.geese.refusal"));
    assert!(refused(&for_a_tool).contains("a carried refusal's call must name a here.geese.call"));
}
