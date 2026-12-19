//! The one hop where Geese speaks MCP: a service peer to its own server.
//!
//! Everything past this hop is a signed record. This module is where a
//! record's contents come from, so it keeps one rule above convenience:
//! **what the server said is kept whole.** A tool's definition and a
//! call's result are handed on as the JSON the server sent, every field
//! of it, including fields no schema names. A client that read them into
//! its own types would sign its reading, and drop what it did not know.
//!
//! The server is a program this peer starts and talks to over its
//! standard input and output, one JSON-RPC message a line, which is
//! MCP's stdio transport. It is given the environment its configuration
//! names and nothing else of this process's: a service's token goes to
//! the one program that needs it.
//!
//! One request is made at a time. While waiting for an answer the server
//! may send notifications, which are noted or ignored, and requests of
//! its own, which are answered: a ping with a pong, anything else with
//! "not supported". Geese offers a server no sampling, no roots and no
//! questions to the user.

use std::collections::BTreeMap;
use std::process::Stdio as Pipe;
use std::time::Duration;

use fastatp::BoxFuture;
use serde_json::{Value, json};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};

/// The protocol revision Geese asks for. A server answers with the one
/// it will speak, and any revision does for listing and calling tools.
pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// The longest line read from a server. A line that long is not a
/// message Geese could keep in a record anyway.
const LINE_MAX: u64 = 8 * 1024 * 1024;

/// The most pages of tools asked for, against a server whose list never
/// ends.
const PAGES_MAX: usize = 1000;

/// Why the server could not be started, or did not answer.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum McpError {
    /// The program could not be started.
    #[error("the MCP server {program:?} could not be started: {source}")]
    Start {
        /// The program named.
        program: String,
        /// What went wrong.
        source: std::io::Error,
    },
    /// The server exited, or closed its output.
    #[error("the MCP server stopped before it answered {method}")]
    Stopped {
        /// What was asked.
        method: String,
    },
    /// The server did not answer in time. It is not asked again: what it
    /// sends next could be the answer to this, taken for the answer to
    /// something else.
    #[error("the MCP server did not answer {method} in {waited:?}")]
    Silent {
        /// What was asked.
        method: String,
        /// How long was waited.
        waited: Duration,
    },
    /// An earlier request failed in a way that leaves the conversation
    /// unusable. Start the server again.
    #[error("the MCP server is not asked again after an earlier failure: start it again")]
    Broken,
    /// The server answered with an error of its own.
    #[error("the MCP server refused {method}: {message} (code {code})")]
    Refused {
        /// What was asked.
        method: String,
        /// The server's error code.
        code: i64,
        /// The server's words.
        message: String,
    },
    /// The server sent something that is not the protocol.
    #[error("the MCP server answered {method} with something else: {reason}")]
    Protocol {
        /// What was asked.
        method: String,
        /// What was wrong.
        reason: String,
    },
    /// Writing to or reading from the server failed.
    #[error("talking to the MCP server failed: {0}")]
    Pipe(#[from] std::io::Error),
}

/// An MCP server as a service peer uses one: its tools, and a call.
pub trait Server: Send {
    /// Every tool the server offers, each as the JSON object the server
    /// sent for it.
    fn tools(&mut self) -> BoxFuture<'_, Result<Vec<Value>, McpError>>;

    /// Call a tool. The answer is the server's whole result object: its
    /// content, whether it is an error, and anything else it said.
    fn call<'a>(
        &'a mut self,
        name: &'a str,
        arguments: &'a Value,
    ) -> BoxFuture<'a, Result<Value, McpError>>;

    /// Whether the server has said its tools changed since this was last
    /// asked.
    fn tools_changed(&mut self) -> bool;
}

/// The program to run as a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    /// The program: a path, or a name looked up on the `PATH`.
    pub program: String,
    /// Its arguments.
    pub arguments: Vec<String>,
    /// The environment it is given. It gets these, the `PATH` and the
    /// `HOME` of this process, and nothing else.
    pub environment: BTreeMap<String, String>,
    /// How long one answer is waited for.
    pub patience: Duration,
}

impl Program {
    /// The program of this name, with no arguments, nothing in its
    /// environment, and a minute's patience.
    #[must_use]
    pub fn new(program: impl Into<String>) -> Self {
        Program {
            program: program.into(),
            arguments: Vec::new(),
            environment: BTreeMap::new(),
            patience: Duration::from_secs(60),
        }
    }
}

/// How long a server is given to exit by itself once its input is
/// closed, before it is killed.
const LEAVE: Duration = Duration::from_secs(2);

/// A server running as a child of this process, spoken to over its
/// standard input and output.
///
/// Dropping it stops the server the way the protocol asks: its input is
/// closed, which a server takes as the end, and one that has not exited
/// a little later is killed.
#[derive(Debug)]
pub struct Stdio {
    // none only while being dropped
    child: Option<Child>,
    to: Option<ChildStdin>,
    from: BufReader<ChildStdout>,
    patience: Duration,
    next_id: u64,
    about: Value,
    tools_changed: bool,
    broken: bool,
}

impl Stdio {
    /// Start the program and greet it.
    ///
    /// # Errors
    ///
    /// When the program cannot be started, or does not answer the
    /// greeting as an MCP server would.
    pub async fn start(program: &Program) -> Result<Stdio, McpError> {
        let mut command = tokio::process::Command::new(&program.program);
        command
            .args(&program.arguments)
            .env_clear()
            .envs(
                ["PATH", "HOME"]
                    .into_iter()
                    .filter_map(|name| std::env::var_os(name).map(|value| (name, value))),
            )
            .envs(&program.environment)
            .stdin(Pipe::piped())
            .stdout(Pipe::piped())
            // what a server logs is the operator's to read, beside this
            // peer's own
            .stderr(Pipe::inherit())
            // the last resort, if this is dropped where nothing can wait
            .kill_on_drop(true);
        let start = |source| McpError::Start {
            program: program.program.clone(),
            source,
        };
        let mut child = command.spawn().map_err(start)?;
        let closed = || start(std::io::Error::other("it has no standard input or output"));
        let to = child.stdin.take().ok_or_else(closed)?;
        let from = BufReader::new(child.stdout.take().ok_or_else(closed)?);
        let mut server = Stdio {
            child: Some(child),
            to: Some(to),
            from,
            patience: program.patience,
            next_id: 0,
            about: Value::Null,
            tools_changed: false,
            broken: false,
        };
        let greeting = json!({
            "protocolVersion": PROTOCOL_VERSION,
            // nothing is offered: no sampling, no roots, no elicitation
            "capabilities": {},
            "clientInfo": { "name": "geese", "version": env!("CARGO_PKG_VERSION") },
        });
        server.about = server.ask("initialize", greeting).await?;
        server
            .send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .await?;
        Ok(server)
    }

    /// What the server said about itself when greeted: its name, its
    /// version, the protocol revision it speaks and what it can do.
    #[must_use]
    pub fn about(&self) -> &Value {
        &self.about
    }

    async fn send(&mut self, message: &Value) -> Result<(), McpError> {
        let mut line = message.to_string();
        line.push('\n');
        let Some(to) = self.to.as_mut() else {
            return Err(McpError::Broken);
        };
        to.write_all(line.as_bytes()).await?;
        Ok(to.flush().await?)
    }

    /// Make a request and wait for its answer.
    async fn ask(&mut self, method: &str, params: Value) -> Result<Value, McpError> {
        if self.broken {
            return Err(McpError::Broken);
        }
        self.next_id += 1;
        let id = self.next_id;
        let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let answered = tokio::time::timeout(self.patience, async {
            self.send(&request).await?;
            self.answer_to(id, method).await
        })
        .await;
        let answer = match answered {
            Ok(answer) => answer,
            Err(_) => Err(McpError::Silent {
                method: method.to_owned(),
                waited: self.patience,
            }),
        };
        // an error of the server's own is an answer, and the conversation
        // goes on. Anything else leaves it in a state nobody can name.
        self.broken = !matches!(answer, Ok(_) | Err(McpError::Refused { .. }));
        answer
    }

    /// Read until the answer to request `id` comes, dealing with whatever
    /// else the server sends first.
    async fn answer_to(&mut self, id: u64, method: &str) -> Result<Value, McpError> {
        let protocol = |reason: String| McpError::Protocol {
            method: method.to_owned(),
            reason,
        };
        loop {
            let mut line = Vec::new();
            let read = (&mut self.from)
                .take(LINE_MAX)
                .read_until(b'\n', &mut line)
                .await?;
            if read == 0 {
                return Err(McpError::Stopped {
                    method: method.to_owned(),
                });
            }
            if line.last() != Some(&b'\n') && read as u64 == LINE_MAX {
                return Err(protocol(format!("a line longer than {LINE_MAX} bytes")));
            }
            // servers are known to print to standard output by mistake; a
            // line that is no message is passed over
            let message = match serde_json::from_slice::<Value>(&line) {
                Ok(message) if message.is_object() => message,
                _ => continue,
            };
            match (
                message.get("id"),
                message.get("method").and_then(Value::as_str),
            ) {
                // a request of the server's own
                (Some(theirs), Some(asked)) => {
                    let reply = match asked {
                        "ping" => json!({ "jsonrpc": "2.0", "id": theirs, "result": {} }),
                        _ => json!({ "jsonrpc": "2.0", "id": theirs, "error": {
                            "code": -32601, "message": "Geese does not offer this to a server" } }),
                    };
                    self.send(&reply).await?;
                }
                (None, Some("notifications/tools/list_changed")) => self.tools_changed = true,
                (None, Some(_)) => {}
                (Some(theirs), None) if theirs.as_u64() == Some(id) => {
                    if let Some(error) = message.get("error") {
                        return Err(McpError::Refused {
                            method: method.to_owned(),
                            code: error.get("code").and_then(Value::as_i64).unwrap_or(0),
                            message: error
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                        });
                    }
                    return match message.get("result") {
                        Some(result) if result.is_object() => Ok(result.clone()),
                        _ => Err(protocol("an answer with no result object".to_owned())),
                    };
                }
                // an answer to something else: nothing else was asked
                _ => return Err(protocol(format!("an answer nobody asked for: {message}"))),
            }
        }
    }

    async fn list(&mut self) -> Result<Vec<Value>, McpError> {
        let protocol = |reason: &str| McpError::Protocol {
            method: "tools/list".to_owned(),
            reason: reason.to_owned(),
        };
        // from here on: a change the server announces while it is being
        // listed is one to list again for
        self.tools_changed = false;
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..PAGES_MAX {
            let params = match &cursor {
                Some(cursor) => json!({ "cursor": cursor }),
                None => json!({}),
            };
            let mut page = self.ask("tools/list", params).await?;
            let listed = page.get_mut("tools").and_then(Value::as_array_mut);
            let listed = listed.ok_or_else(|| protocol("no list of tools"))?;
            for tool in listed.drain(..) {
                let named = tool.get("name").and_then(Value::as_str).is_some();
                if !tool.is_object() || !named {
                    return Err(protocol("a tool that is no object with a name"));
                }
                tools.push(tool);
            }
            match page.get("nextCursor").and_then(Value::as_str) {
                Some(next) => cursor = Some(next.to_owned()),
                None => return Ok(tools),
            }
        }
        Err(protocol("a list of tools with no end"))
    }
}

impl Drop for Stdio {
    fn drop(&mut self) {
        // closing its input is how a stdio server is told to stop
        drop(self.to.take());
        let Some(mut child) = self.child.take() else {
            return;
        };
        // where there is a runtime, wait for it a little and only then
        // kill it; where there is none, dropping the child kills it
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                if tokio::time::timeout(LEAVE, child.wait()).await.is_err() {
                    let _ = child.kill().await;
                }
            });
        }
    }
}

impl Server for Stdio {
    fn tools(&mut self) -> BoxFuture<'_, Result<Vec<Value>, McpError>> {
        Box::pin(self.list())
    }

    fn call<'a>(
        &'a mut self,
        name: &'a str,
        arguments: &'a Value,
    ) -> BoxFuture<'a, Result<Value, McpError>> {
        Box::pin(self.ask(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        ))
    }

    fn tools_changed(&mut self) -> bool {
        std::mem::take(&mut self.tools_changed)
    }
}
