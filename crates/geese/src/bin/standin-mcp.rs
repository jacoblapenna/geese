//! A small MCP server over stdio, with harmless tools and no login.
//!
//! It stands in for a real service wherever one is not wanted: in Geese's
//! own tests, and for trying Geese with nothing to sign up for. It
//! speaks the protocol the way real servers do, including the parts a
//! client has to cope with: tool lists that come in pages, fields no
//! schema names, notifications and requests of its own in the middle of
//! an answer.
//!
//! Tools:
//!
//! - `echo`: says back the `text` it was given.
//! - `add`: adds `a` and `b`, and answers with structured content too.
//! - `fail`: always answers with an error result.
//! - `environment`: the names of the environment variables it was
//!   started with, for showing what a service peer hands its server.
//! - `sleep`: waits `seconds`, then answers.
//! - `quit`: exits without answering, as a crashed server would.
//!
//! Flags: `--pages` sends the tool list one tool at a time;
//! `--chatty` sends a notification and a request of its own before each
//! answer; `--refuse-initialize` answers the first request with an
//! error; `--needs NAME` refuses the first request unless the
//! environment variable `NAME` is set, as a server that wants a key
//! does.

use std::io::{BufRead, Write};

use serde_json::{Value, json};

fn main() {
    let flags: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| flags.iter().any(|flag| flag == name);
    let (pages, chatty, refuse) = (
        flag("--pages"),
        flag("--chatty"),
        flag("--refuse-initialize"),
    );

    // a server that wants a credential in its environment, and has none
    let needs = flags.iter().position(|flag| flag == "--needs");
    let needs = needs.and_then(|at| flags.get(at + 1));
    let unmet = needs.is_some_and(|name| std::env::var_os(name).is_none_or(|v| v.is_empty()));

    let mut out = std::io::stdout().lock();
    let mut asked_of_client = 0u64;
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { return };
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        // a notification, or the client's answer to something asked of it
        let (Some(id), Some(method)) = (message.get("id"), message.get("method")) else {
            continue;
        };
        if chatty {
            asked_of_client += 1;
            say(
                &mut out,
                &json!({ "jsonrpc": "2.0", "method": "notifications/message",
                "params": { "level": "info", "data": "working on it" } }),
            );
            say(
                &mut out,
                &json!({ "jsonrpc": "2.0", "id": format!("server-{asked_of_client}"),
                "method": "roots/list" }),
            );
            say(
                &mut out,
                &json!({ "jsonrpc": "2.0", "id": format!("ping-{asked_of_client}"),
                "method": "ping" }),
            );
        }
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let answer = match method.as_str().unwrap_or_default() {
            "initialize" if refuse => Err((-32600, "this server refuses everyone")),
            "initialize" if unmet => Err((-32600, "this server was given no key")),
            "initialize" => Ok(json!({
                "protocolVersion": params.get("protocolVersion").cloned().unwrap_or(Value::Null),
                "capabilities": { "tools": { "listChanged": true } },
                "serverInfo": { "name": "standin-mcp", "version": env!("CARGO_PKG_VERSION") },
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(list(pages, params.get("cursor").and_then(Value::as_str))),
            "tools/call" => match call(&params) {
                Some(result) => Ok(result),
                None => return,
            },
            _ => Err((-32601, "method not found")),
        };
        let reply = match answer {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err((code, message)) => json!({ "jsonrpc": "2.0", "id": id,
                "error": { "code": code, "message": message } }),
        };
        say(&mut out, &reply);
        if method == "tools/call" && chatty {
            say(
                &mut out,
                &json!({ "jsonrpc": "2.0",
                "method": "notifications/tools/list_changed" }),
            );
        }
    }
}

fn say(out: &mut impl Write, message: &Value) {
    // a client that has gone is the end of the server
    if writeln!(out, "{message}")
        .and_then(|()| out.flush())
        .is_err()
    {
        std::process::exit(0);
    }
}

fn tools() -> Vec<Value> {
    let text = json!({ "type": "object", "properties": { "text": { "type": "string" } },
        "required": ["text"] });
    let nothing = json!({ "type": "object", "properties": {} });
    vec![
        json!({ "name": "echo", "title": "Echo", "description": "Say back the text given.",
            "inputSchema": text, "annotations": { "readOnlyHint": true },
            // nothing in the protocol names these two, and a client that
            // keeps custody keeps them
            "x-standin": { "note": "a field no schema names" },
            "_meta": { "standin/origin": "built in" } }),
        json!({ "name": "add", "description": "Add two numbers.",
            "inputSchema": { "type": "object",
                "properties": { "a": { "type": "number" }, "b": { "type": "number" } },
                "required": ["a", "b"] },
            "outputSchema": { "type": "object",
                "properties": { "sum": { "type": "number" } }, "required": ["sum"] } }),
        json!({ "name": "fail", "description": "Always fails.", "inputSchema": nothing }),
        json!({ "name": "environment",
            "description": "The names of the environment variables this server was given.",
            "inputSchema": nothing }),
        json!({ "name": "sleep", "description": "Wait, then answer.",
            "inputSchema": { "type": "object",
                "properties": { "seconds": { "type": "number" } }, "required": ["seconds"] } }),
        json!({ "name": "quit", "description": "Exit without answering.",
            "inputSchema": nothing }),
    ]
}

fn list(pages: bool, cursor: Option<&str>) -> Value {
    let tools = tools();
    if !pages {
        return json!({ "tools": tools });
    }
    let at: usize = cursor.and_then(|cursor| cursor.parse().ok()).unwrap_or(0);
    let mut page = json!({ "tools": tools.get(at).into_iter().collect::<Vec<_>>() });
    if at + 1 < tools.len() {
        page["nextCursor"] = json!((at + 1).to_string());
    }
    page
}

/// The result of a call, or none for the tool that exits.
fn call(params: &Value) -> Option<Value> {
    let arguments = params.get("arguments").cloned().unwrap_or(Value::Null);
    let text = |text: String| json!({ "content": [{ "type": "text", "text": text }] });
    let wrong =
        |text: &str| json!({ "content": [{ "type": "text", "text": text }], "isError": true });
    Some(
        match params
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
        {
            "echo" => match arguments.get("text").and_then(Value::as_str) {
                Some(said) => text(said.to_owned()),
                None => wrong("echo needs text"),
            },
            "add" => {
                let number = |name: &str| arguments.get(name).and_then(Value::as_f64);
                match (number("a"), number("b")) {
                    (Some(a), Some(b)) => {
                        let mut result = text((a + b).to_string());
                        result["structuredContent"] = json!({ "sum": a + b });
                        result
                    }
                    _ => wrong("add needs a and b"),
                }
            }
            "fail" => wrong("this tool always fails"),
            "environment" => {
                let mut names: Vec<String> = std::env::vars_os()
                    .map(|(name, _)| name.to_string_lossy().into_owned())
                    .collect();
                names.sort();
                text(names.join(" "))
            }
            "sleep" => {
                let seconds = arguments
                    .get("seconds")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                std::thread::sleep(std::time::Duration::from_secs_f64(seconds.clamp(0.0, 60.0)));
                text(format!("slept {seconds}"))
            }
            "quit" => return None,
            other => wrong(&format!("there is no tool named {other:?}")),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(result: &Value) -> &str {
        result["content"][0]["text"].as_str().unwrap_or_default()
    }

    #[test]
    fn the_whole_list_and_the_paged_one_hold_the_same_tools() {
        let whole = list(false, None);
        let mut paged = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let page = list(true, cursor.as_deref());
            paged.extend(page["tools"].as_array().cloned().unwrap_or_default());
            match page.get("nextCursor").and_then(Value::as_str) {
                Some(next) => cursor = Some(next.to_owned()),
                None => break,
            }
        }
        assert_eq!(whole["tools"], Value::Array(paged));
        // a cursor past the end is an empty last page
        assert_eq!(list(true, Some("99")), json!({ "tools": [] }));
    }

    #[test]
    fn each_tool_answers_or_says_what_it_needs() {
        let call =
            |name: &str, arguments: Value| call(&json!({ "name": name, "arguments": arguments }));
        let answered = |name: &str, arguments: Value| call(name, arguments).unwrap_or_default();

        assert_eq!(said(&answered("echo", json!({ "text": "honk" }))), "honk");
        assert_eq!(answered("echo", json!({}))["isError"], true);
        let sum = answered("add", json!({ "a": 1.5, "b": 2 }));
        assert_eq!(sum["structuredContent"]["sum"], 3.5);
        assert_eq!(answered("add", json!({ "a": 1 }))["isError"], true);
        assert_eq!(answered("fail", json!({}))["isError"], true);
        assert!(said(&answered("environment", json!({}))).contains("PATH"));
        assert_eq!(said(&answered("sleep", json!({ "seconds": 0 }))), "slept 0");
        assert_eq!(answered("nothing", json!({}))["isError"], true);
        assert_eq!(call("quit", json!({})), None);
    }
}
