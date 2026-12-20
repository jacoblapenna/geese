//! Looking a service up in an MCP registry: from a server's name to the
//! program a service peer would run for it.
//!
//! A registry is a list other people write. Nothing in an entry is
//! believed further than it has to be: the package's name and version
//! are held to the letters such names are made of, the command is built
//! here and never taken from the entry, and what was found is shown to
//! the user before anything is started. The version is the one the
//! entry names, pinned.
//!
//! Which registry is asked is the operator's to say. There is no
//! default.
//!
//! A service peer speaks MCP to a program it starts, over standard
//! input and output. So an entry is one Geese can run when it has a
//! package from npm or PyPI that speaks stdio. One that is offered only
//! at a URL, as a container image or in another form is refused, with
//! what it is offered as.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::Value;
use thiserror::Error;

use crate::connect::in_query;
use crate::page::is_secret_name;

/// The most of an answer that is read. An entry is a few kilobytes.
const ENTRY_MAX: usize = 256 * 1024;

/// How long a registry is waited for.
const PATIENCE: Duration = Duration::from_secs(20);

/// What a server needs beside the peer itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Runtime {
    /// Node, to run a package from npm.
    Node,
    /// Python, to run a package from PyPI.
    Python,
}

/// A server found in a registry, and how a service peer would run it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The server's name in the registry.
    pub name: String,
    /// The version found, which is the one run.
    pub version: String,
    /// What the registry says it does.
    pub description: String,
    /// What it needs to run.
    pub runtime: Runtime,
    /// The program and its arguments.
    pub command: Vec<String>,
    /// Settings the entry gives a value for.
    pub environment: BTreeMap<String, String>,
    /// The environment variables the server must be given and the
    /// entry gives no value for, a credential among them: each is typed
    /// on the service peer's own page.
    pub typed: Vec<String>,
}

/// Why a server could not be found, or cannot be run.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum RegistryError {
    /// The registry could not be asked, or did not answer with an entry.
    #[error("the registry at {registry} {why}")]
    Asked {
        /// The registry's address.
        registry: String,
        /// What went wrong.
        why: String,
    },
    /// The entry is not one a service peer can run.
    #[error("{name} cannot be run by a service peer: {why}")]
    Unrunnable {
        /// The server's name, as far as it could be read.
        name: String,
        /// Why not.
        why: String,
    },
}

/// Whether `text` is one plain word: letters, digits, dots, hyphens
/// and underscores, starting with a letter or a digit. It is then one
/// argument, and no path, no URL and no option.
fn is_word(text: &str) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    let first = text.chars().next();
    text.len() <= 100 && first.is_some_and(|c| c.is_ascii_alphanumeric()) && text.chars().all(plain)
}

/// Whether `name` names a package: a word, or for npm a scope and a
/// word, as `@scope/name`.
fn is_package(name: &str, npm: bool) -> bool {
    match name
        .strip_prefix('@')
        .and_then(|scoped| scoped.split_once('/'))
    {
        Some((scope, name)) => npm && is_word(scope) && is_word(name),
        None => is_word(name),
    }
}

/// Whether `version` is one version and not a range or a tag. For npm
/// that is three numbers and whatever follows a hyphen or a plus: npm
/// reads `1` and `1.2` as ranges. For PyPI, `==` is exact for any
/// version, which starts with a digit.
fn is_pinned(version: &str, npm: bool) -> bool {
    let rest = |c: char| c.is_ascii_alphanumeric() || ".+-".contains(c);
    let number = |part: &str| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit());
    let core = version.split(['-', '+']).next().unwrap_or_default();
    let whole = core.split('.').count() == 3 && core.split('.').all(number);
    let first = version.chars().next();
    version.len() <= 64
        && first.is_some_and(|c| c.is_ascii_digit())
        && version.chars().all(rest)
        && (whole || !npm)
}

/// How a service peer would run the registry entry `entry`: the
/// `server` object of the registry's answer.
///
/// # Errors
///
/// When the entry has no package a service peer can run, or its package
/// needs something that cannot be given.
pub fn plan(entry: &Value) -> Result<Found, RegistryError> {
    let text = |value: &Value, field: &str| value[field].as_str().unwrap_or_default().to_owned();
    let name = text(entry, "name").chars().take(200).collect::<String>();
    let unrunnable = |why: String| RegistryError::Unrunnable {
        name: name.clone(),
        why,
    };
    let packages = entry["packages"].as_array().map_or(&[][..], Vec::as_slice);
    let run = |package: &&Value| {
        let stdio = package["transport"]["type"] == "stdio";
        stdio && matches!(package["registryType"].as_str(), Some("npm" | "pypi"))
    };
    let Some(package) = packages.iter().find(run) else {
        let mut offered: Vec<String> = packages
            .iter()
            .map(|package| {
                format!(
                    "{} over {}",
                    text(package, "registryType"),
                    text(&package["transport"], "type")
                )
            })
            .collect();
        if entry["remotes"]
            .as_array()
            .is_some_and(|remotes| !remotes.is_empty())
        {
            offered.push("a URL".to_owned());
        }
        let offered = match offered.as_slice() {
            [] => "nothing".to_owned(),
            offered => offered.join(", "),
        };
        return Err(unrunnable(format!(
            "it is offered as {offered}, and a service peer runs a package from npm or PyPI \
             that speaks stdio"
        )));
    };
    let (identifier, version) = (text(package, "identifier"), text(package, "version"));
    let npm = package["registryType"] == "npm";
    if !is_package(&identifier, npm) || !is_pinned(&version, npm) {
        return Err(unrunnable(format!(
            "its package is named {identifier:?} at version {version:?}, which is not a \
             package's name and a pinned version"
        )));
    }
    let (runtime, command) = if npm {
        (
            Runtime::Node,
            vec![
                "npx".to_owned(),
                "-y".to_owned(),
                format!("{identifier}@{version}"),
            ],
        )
    } else {
        (
            Runtime::Python,
            vec!["uvx".to_owned(), format!("{identifier}=={version}")],
        )
    };
    // an argument the server must be given is one nothing here can
    // choose for the user
    let arguments = package["packageArguments"].as_array().into_iter().flatten();
    if let Some(needed) = arguments
        .into_iter()
        .find(|argument| argument["isRequired"] == true)
    {
        let needed = text(needed, "name").chars().take(100).collect::<String>();
        return Err(unrunnable(format!(
            "it must be started with an argument ({needed:?}), and Geese cannot yet be told one"
        )));
    }
    let mut found = Found {
        name: name.clone(),
        version,
        description: text(entry, "description").chars().take(500).collect(),
        runtime,
        command,
        environment: BTreeMap::new(),
        typed: Vec::new(),
    };
    let variables = package["environmentVariables"]
        .as_array()
        .into_iter()
        .flatten();
    for variable in variables {
        let named = text(variable, "name");
        let short = named.chars().take(100).collect::<String>();
        // held to what a service peer's config takes, so that what is
        // found here is never refused when the peer is started
        let taken = found.environment.contains_key(&named) || found.typed.contains(&named);
        if !is_secret_name(&named) || ["PATH", "HOME"].contains(&named.as_str()) || taken {
            return Err(unrunnable(format!(
                "it reads {short:?}, which is not an environment variable's name, is PATH or \
                 HOME, or is named twice"
            )));
        }
        let secret = match &variable["isSecret"] {
            Value::Null => false,
            Value::Bool(secret) => *secret,
            _ => {
                return Err(unrunnable(format!(
                    "it does not say whether {short} is a secret"
                )));
            }
        };
        match variable["default"].as_str() {
            // a program's environment holds no NUL
            Some(default) if default.contains('\0') => {
                return Err(unrunnable(format!("its value for {short} is not text")));
            }
            Some(default) if !secret => drop(found.environment.insert(named, default.to_owned())),
            _ if secret || variable["isRequired"] == true => found.typed.push(named),
            _ => {}
        }
    }
    Ok(found)
}

/// Ask the registry at `registry` for the latest version of the server
/// called `name`, and how a service peer would run it.
///
/// # Errors
///
/// When the registry cannot be asked or does not know the server, and
/// as [`plan`].
pub async fn find(registry: &str, name: &str) -> Result<Found, RegistryError> {
    let asked = |why: String| RegistryError::Asked {
        registry: registry.to_owned(),
        why,
    };
    let base = registry.trim_end_matches('/');
    let link = format!("{base}/v0/servers/{}/versions/latest", in_query(name));
    let client = reqwest::Client::builder().timeout(PATIENCE).build();
    let client = client.map_err(|error| asked(format!("cannot be asked: {error}")))?;
    let sent = client.get(&link).send().await;
    let mut answer = sent.map_err(|error| asked(format!("did not answer: {error}")))?;
    if answer.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(asked(format!("knows no server called {name:?}")));
    }
    if !answer.status().is_success() {
        return Err(asked(format!("answered {}", answer.status())));
    }
    let mut said = Vec::new();
    loop {
        let chunk = answer.chunk().await;
        let chunk = chunk.map_err(|error| asked(format!("stopped answering: {error}")))?;
        let Some(chunk) = chunk else { break };
        if said.len() + chunk.len() > ENTRY_MAX {
            return Err(asked(format!("answered with more than {ENTRY_MAX} bytes")));
        }
        said.extend_from_slice(&chunk);
    }
    let entry: Value = serde_json::from_slice(&said)
        .map_err(|error| asked(format!("answered with what is not JSON: {error}")))?;
    plan(&entry["server"])
}
