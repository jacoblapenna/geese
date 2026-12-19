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
    assert!(!server.tools_changed());
    let said = server
        .call("echo", &json!({ "text": "still here" }))
        .await
        .unwrap();
    assert_eq!(text(&said), "still here");

    // after the call it said its tools changed; that is read with the
    // next answer, and told once
    server
        .call("echo", &json!({ "text": "again" }))
        .await
        .unwrap();
    assert!(server.tools_changed());
    assert!(!server.tools_changed());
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
    // each is a server that answers the greeting properly, then one
    // request in its own way
    let greeted =
        r#"read line; echo '{"jsonrpc":"2.0","id":1,"result":{}}'; read line; read line;"#;
    for (then, expected) in [
        (
            r#"echo '{"jsonrpc":"2.0","id":2,"result":{"tools":"none"}}'"#,
            "no list of tools",
        ),
        (
            r#"echo '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"title":"nameless"}]}}'"#,
            "no object with a name",
        ),
        (
            r#"echo '{"jsonrpc":"2.0","id":2,"result":"text"}'"#,
            "no result object",
        ),
        (
            r#"echo '{"jsonrpc":"2.0","id":99,"result":{}}'"#,
            "nobody asked for",
        ),
    ] {
        let mut program = Program::new("sh");
        program.arguments = vec!["-c".to_owned(), format!("{greeted} {then}; sleep 2")];
        let mut server = Stdio::start(&program).await.unwrap();

        let refused = server.tools().await.unwrap_err();

        assert!(matches!(refused, McpError::Protocol { .. }), "{refused}");
        assert!(refused.to_string().contains(expected), "{refused}");
    }
}

#[tokio::test]
async fn a_list_of_tools_with_no_end_is_given_up_on() {
    let endless = r#"read line; echo '{"jsonrpc":"2.0","id":1,"result":{}}'; read line;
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
    let greeted = r#"read line; echo '{"jsonrpc":"2.0","id":1,"result":{}}'"#;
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
