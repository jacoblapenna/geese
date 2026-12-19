//! The MCP hop, against a real server process: the stand-in that ships
//! with Geese, spoken to over its standard input and output.

#![allow(clippy::unwrap_used, reason = "a test fails by panicking")]

use std::time::Duration;

use geese::mcp::{McpError, Program, Server, Stdio};
use serde_json::{Value, json};

fn standin(flags: &[&str]) -> Program {
    let mut program = Program::new(env!("CARGO_BIN_EXE_standin-mcp"));
    program.arguments = flags.iter().map(|flag| (*flag).to_owned()).collect();
    // where a coverage run asks an instrumented program to write, so the
    // stand-in's own lines are counted
    if let Ok(profile) = std::env::var("LLVM_PROFILE_FILE") {
        program
            .environment
            .insert("LLVM_PROFILE_FILE".to_owned(), profile);
    }
    program
}

fn text(result: &Value) -> &str {
    result["content"][0]["text"].as_str().unwrap()
}

#[tokio::test]
async fn a_server_is_greeted_and_says_what_it_is() {
    let server = Stdio::start(&standin(&[])).await.unwrap();

    assert_eq!(server.about()["serverInfo"]["name"], "standin-mcp");
    assert_eq!(
        server.about()["protocolVersion"],
        geese::mcp::PROTOCOL_VERSION
    );
    assert!(format!("{server:?}").contains("Stdio"));
}

#[tokio::test]
async fn a_tool_is_handed_on_as_the_server_sent_it_unknown_fields_and_all() {
    let mut server = Stdio::start(&standin(&[])).await.unwrap();

    let tools = server.tools().await.unwrap();

    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        ["echo", "add", "fail", "environment", "sleep", "quit"]
    );
    // every field, in the server's words: the ones the protocol names,
    // and the two it does not
    assert_eq!(
        tools[0],
        json!({
            "name": "echo",
            "title": "Echo",
            "description": "Say back the text given.",
            "inputSchema": {
                "type": "object",
                "properties": { "text": { "type": "string" } },
                "required": ["text"],
            },
            "annotations": { "readOnlyHint": true },
            "x-standin": { "note": "a field no schema names" },
            "_meta": { "standin/origin": "built in" },
        })
    );
}

#[tokio::test]
async fn a_list_that_comes_in_pages_is_read_to_its_end() {
    let mut whole = Stdio::start(&standin(&[])).await.unwrap();
    let mut paged = Stdio::start(&standin(&["--pages"])).await.unwrap();

    assert_eq!(paged.tools().await.unwrap(), whole.tools().await.unwrap());
}

#[tokio::test]
async fn a_call_answers_with_the_servers_whole_result() {
    let mut server = Stdio::start(&standin(&[])).await.unwrap();

    let said = server
        .call("echo", &json!({ "text": "honk" }))
        .await
        .unwrap();
    assert_eq!(
        said,
        json!({ "content": [{ "type": "text", "text": "honk" }] })
    );

    let sum = server
        .call("add", &json!({ "a": 2, "b": 3 }))
        .await
        .unwrap();
    assert_eq!(sum["structuredContent"], json!({ "sum": 5.0 }));

    // a tool that fails has answered: the failure is the result
    let failed = server.call("fail", &json!({})).await.unwrap();
    assert_eq!(failed["isError"], true);
    assert_eq!(text(&failed), "this tool always fails");
    let unknown = server.call("no-such-tool", &json!({})).await.unwrap();
    assert_eq!(unknown["isError"], true);
}

#[tokio::test]
async fn the_server_is_given_the_environment_named_and_nothing_else_of_ours() {
    // this process has plenty the server must not see
    let ours = std::env::vars().count();
    assert!(ours > 3, "the test itself has an environment to withhold");
    let mut program = standin(&[]);
    program
        .environment
        .insert("SERVICE_TOKEN".to_owned(), "the one secret".to_owned());
    let mut server = Stdio::start(&program).await.unwrap();

    let result = server.call("environment", &json!({})).await.unwrap();

    // what a coverage run adds for itself is not ours to count
    let given: Vec<&str> = text(&result)
        .split(' ')
        .filter(|name| !name.contains("LLVM"))
        .collect();
    assert_eq!(given, ["HOME", "PATH", "SERVICE_TOKEN"]);
}

#[tokio::test]
async fn what_a_server_sends_in_the_middle_of_an_answer_is_dealt_with() {
    // before each answer this server logs, asks for our roots and pings
    let mut server = Stdio::start(&standin(&["--chatty"])).await.unwrap();

    assert_eq!(server.tools().await.unwrap().len(), 6);
    assert!(!server.tools_changed().await.unwrap());
    let said = server
        .call("echo", &json!({ "text": "still here" }))
        .await
        .unwrap();
    assert_eq!(text(&said), "still here");

    // after its answer it said its tools changed: nothing more is asked
    // of it, and the change is still seen, and told once
    let mut changed = false;
    for _ in 0..500 {
        changed = server.tools_changed().await.unwrap();
        if changed {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(changed);
    assert!(!server.tools_changed().await.unwrap());
    // and the conversation goes on
    let said = server
        .call("echo", &json!({ "text": "again" }))
        .await
        .unwrap();
    assert_eq!(text(&said), "again");
}

#[tokio::test]
async fn a_server_that_is_slow_is_not_waited_on_for_ever_or_asked_again() {
    let mut program = standin(&[]);
    program.patience = Duration::from_millis(300);
    let mut server = Stdio::start(&program).await.unwrap();

    let slow = server
        .call("sleep", &json!({ "seconds": 5 }))
        .await
        .unwrap_err();
    assert!(matches!(slow, McpError::Silent { .. }), "{slow}");
    assert!(slow.to_string().contains("tools/call"));

    // its late answer could be taken for the answer to this one
    let after = server
        .call("echo", &json!({ "text": "hello?" }))
        .await
        .unwrap_err();
    assert!(matches!(after, McpError::Broken));
    assert!(matches!(
        server.tools().await.unwrap_err(),
        McpError::Broken
    ));
}

#[tokio::test]
async fn a_server_that_stops_is_said_to_have_stopped() {
    let mut server = Stdio::start(&standin(&[])).await.unwrap();

    let stopped = server.call("quit", &json!({})).await.unwrap_err();

    assert!(matches!(stopped, McpError::Stopped { .. }), "{stopped}");
    assert!(matches!(
        server
            .call("echo", &json!({ "text": "x" }))
            .await
            .unwrap_err(),
        McpError::Broken
    ));
}

#[tokio::test]
async fn a_server_that_refuses_the_greeting_is_not_started() {
    let refused = Stdio::start(&standin(&["--refuse-initialize"]))
        .await
        .unwrap_err();

    let McpError::Refused {
        method,
        code,
        message,
    } = refused
    else {
        panic!("not a refusal: {refused}");
    };
    assert_eq!((method.as_str(), code), ("initialize", -32600));
    assert_eq!(message, "this server refuses everyone");
}

#[tokio::test]
async fn a_program_that_is_not_there_or_is_no_server_is_named() {
    let missing = Stdio::start(&Program::new("/nonexistent/mcp-server"))
        .await
        .unwrap_err();
    assert!(matches!(missing, McpError::Start { .. }));
    assert!(missing.to_string().contains("/nonexistent/mcp-server"));

    // a program that exits at once
    let not_a_server = Stdio::start(&Program::new("true")).await.unwrap_err();
    assert!(
        matches!(not_a_server, McpError::Stopped { .. } | McpError::Pipe(_)),
        "{not_a_server}"
    );

    // one that prints, and none of it a message, then ends
    let mut chatter = Program::new("sh");
    chatter.arguments = vec!["-c".to_owned(), "echo hello; echo '[1,2]'".to_owned()];
    let ended = Stdio::start(&chatter).await.unwrap_err();
    assert!(
        matches!(ended, McpError::Stopped { .. } | McpError::Pipe(_)),
        "{ended}"
    );
}

#[tokio::test]
async fn answers_that_are_not_the_protocol_are_refused_by_name() {
    for (result, expected) in [
        (r#"{"tools":"none"}"#, "no list of tools"),
        (
            r#"{"tools":[{"title":"nameless","inputSchema":{}}]}"#,
            "no name",
        ),
        (r#"{"tools":[{"name":"schemaless"}]}"#, "no input schema"),
        (r#"{"tools":[],"nextCursor":7}"#, "cursor that is not text"),
        (r#""text""#, "no result object"),
    ] {
        let answer = format!(r#"{{"jsonrpc":"2.0","id":2,"result":{result}}}"#);
        let mut server = Stdio::start(&answers_with(&answer)).await.unwrap();

        let refused = server.tools().await.unwrap_err();

        assert!(matches!(refused, McpError::Protocol { .. }), "{refused}");
        assert!(refused.to_string().contains(expected), "{refused}");
    }
}

/// A server, as a shell script, that greets properly and then answers
/// the one request after it with `answer`, a whole line.
fn answers_with(answer: &str) -> Program {
    let greeting = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{},"serverInfo":{"name":"sh"}}}"#;
    let script =
        format!("read line; echo '{greeting}'; read line; read line; echo '{answer}'; sleep 2");
    let mut program = Program::new("sh");
    program.arguments = vec!["-c".to_owned(), script];
    program.patience = Duration::from_millis(500);
    program
}

#[tokio::test]
async fn an_answer_to_something_nobody_asked_ends_the_conversation() {
    let stray = r#"{"jsonrpc":"2.0","id":99,"result":{}}"#;
    let mut server = Stdio::start(&answers_with(stray)).await.unwrap();

    let refused = server.tools().await.unwrap_err();

    assert!(
        refused.to_string().contains("nobody asked for"),
        "{refused}"
    );
    assert!(matches!(
        server.tools().await.unwrap_err(),
        McpError::Broken
    ));
}

#[tokio::test]
async fn a_line_that_is_not_json_rpc_is_not_taken_for_an_answer() {
    // the right id and a result, and no word that it is JSON-RPC
    let unmarked = r#"{"id":2,"result":{"tools":[]}}"#;
    let mut server = Stdio::start(&answers_with(unmarked)).await.unwrap();

    let waited = server.tools().await.unwrap_err();

    assert!(matches!(waited, McpError::Silent { .. }), "{waited}");
}

#[tokio::test]
async fn a_result_that_cannot_be_read_as_one_is_refused_and_the_server_asked_again() {
    for malformed in [
        r#"{"text":"no content"}"#,
        r#"{"content":[],"isError":"no"}"#,
    ] {
        let answer = format!(r#"{{"jsonrpc":"2.0","id":2,"result":{malformed}}}"#);
        let mut server = Stdio::start(&answers_with(&answer)).await.unwrap();

        let refused = server.call("anything", &json!({})).await.unwrap_err();

        assert!(matches!(refused, McpError::Protocol { .. }), "{refused}");
        // it was an answer, only a bad one: the conversation is whole
        let next = server.call("anything", &json!({})).await.unwrap_err();
        assert!(matches!(next, McpError::Silent { .. }), "{next}");
    }
}

#[tokio::test]
async fn a_greeting_answered_without_a_revision_geese_speaks_is_refused() {
    for (about, expected) in [
        (r#"{}"#, "no protocol revision"),
        (
            r#"{"protocolVersion":"2025-06-18"}"#,
            "no protocol revision, capabilities",
        ),
        (
            r#"{"protocolVersion":"1999-01-01","capabilities":{},"serverInfo":{}}"#,
            "1999-01-01",
        ),
    ] {
        let script =
            format!(r#"read line; echo '{{"jsonrpc":"2.0","id":1,"result":{about}}}'; sleep 1"#);
        let mut program = Program::new("sh");
        program.arguments = vec!["-c".to_owned(), script];

        let refused = Stdio::start(&program).await.unwrap_err();

        assert!(matches!(refused, McpError::Protocol { .. }), "{refused}");
        assert!(refused.to_string().contains(expected), "{refused}");
    }
}

#[tokio::test]
async fn a_server_that_stops_between_requests_is_found_out_when_asked_what_changed() {
    let greeting = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{},"serverInfo":{"name":"sh"}}}"#;
    let folder = tempfile::tempdir().unwrap();
    let pid_file = folder.path().join("pid");
    let script = format!(
        "echo $$ > {}; read line; echo '{greeting}'; read line",
        pid_file.display()
    );
    let mut program = Program::new("sh");
    program.arguments = vec!["-c".to_owned(), script];
    let mut server = Stdio::start(&program).await.unwrap();
    let pid = std::fs::read_to_string(&pid_file).unwrap();
    let process = std::path::PathBuf::from(format!("/proc/{}/stat", pid.trim()));

    // nothing is asked of it. However long it takes to stop, looking is
    // what finds out, and the next request is refused without being sent
    let exited = || {
        // gone, or waiting to be reaped
        std::fs::read_to_string(&process).map_or(true, |stat| stat.contains(") Z "))
    };
    for _ in 0..500 {
        if exited() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(exited(), "the script never exited");
    let found = server.tools_changed().await.unwrap_err();
    assert!(matches!(found, McpError::Gone), "{found}");
    assert!(found.to_string().contains("start it again"));
    // and from then on, without looking again
    assert!(matches!(
        server.tools_changed().await.unwrap_err(),
        McpError::Broken
    ));
    assert!(matches!(
        server.tools().await.unwrap_err(),
        McpError::Broken
    ));
}

#[tokio::test]
async fn a_server_that_never_stops_talking_is_given_up_on() {
    // it greets, then sends notifications for as long as it runs
    let greeting = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{},"serverInfo":{"name":"sh"}}}"#;
    let noise = r#"{"jsonrpc":"2.0","method":"notifications/message","params":{}}"#;
    let script = format!("read line; echo '{greeting}'; read line; yes '{noise}'");
    let mut program = Program::new("sh");
    program.arguments = vec!["-c".to_owned(), script];
    program.patience = Duration::from_secs(5);
    let mut server = Stdio::start(&program).await.unwrap();

    // each look answers and does not read for ever. On a slow machine
    // the first may come before the noise has started, and finds nothing
    let flooded = async {
        loop {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if let Err(gone) = server.tools_changed().await {
                return gone;
            }
        }
    };
    let asked = tokio::time::timeout(Duration::from_secs(20), flooded).await;

    assert!(matches!(asked, Ok(McpError::Gone)), "{asked:?}");
    assert!(matches!(
        server.tools().await.unwrap_err(),
        McpError::Broken
    ));
}

#[tokio::test]
async fn a_list_of_tools_with_no_end_is_given_up_on() {
    let endless = r#"read line; echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{},"serverInfo":{"name":"sh"}}}'; read line;
        n=2; while read line; do
          echo "{\"jsonrpc\":\"2.0\",\"id\":$n,\"result\":{\"tools\":[],\"nextCursor\":\"more\"}}"
          n=$((n+1)); done"#;
    let mut program = Program::new("sh");
    program.arguments = vec!["-c".to_owned(), endless.to_owned()];
    let mut server = Stdio::start(&program).await.unwrap();

    let refused = server.tools().await.unwrap_err();

    assert!(refused.to_string().contains("no end"), "{refused}");
}

#[tokio::test]
async fn a_server_let_go_is_asked_to_leave_and_killed_if_it_will_not() {
    // one that leaves when its input closes, and one that never reads it
    let leaves = Stdio::start(&standin(&[])).await.unwrap();
    let folder = tempfile::tempdir().unwrap();
    let pid_file = folder.path().join("pid");
    let greeted = r#"read line; echo '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{},"serverInfo":{"name":"sh"}}}'"#;
    let mut stays = Program::new("sh");
    // it says which process it is, then becomes one that reads nothing
    let script = format!(
        "{greeted}; echo $$ > {}; exec sleep 600",
        pid_file.display()
    );
    stays.arguments = vec!["-c".to_owned(), script];
    let stays = Stdio::start(&stays).await.unwrap();
    let mut pid = String::new();
    while pid.trim().is_empty() {
        tokio::time::sleep(Duration::from_millis(20)).await;
        pid = std::fs::read_to_string(&pid_file).unwrap_or_default();
    }
    let process = std::path::PathBuf::from(format!("/proc/{}", pid.trim()));
    assert!(process.exists());

    drop(leaves);
    drop(stays);

    // still there while it is being given its chance, gone after
    assert!(process.exists());
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!process.exists());
}
