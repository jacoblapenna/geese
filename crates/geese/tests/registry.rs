//! A server looked up in a registry, against a registry stood up here.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a test fails by panicking"
)]

use axum::Router;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::routing::get;
use geese::registry::{self, Runtime};
use serde_json::{Value, json};

/// An entry as a registry answers it, with one package.
fn entry(package: Value) -> Value {
    json!({
        "name": "com.example/clock",
        "description": "Tells the time.",
        "version": "1.4.0",
        "packages": [package],
    })
}

fn refused(entry: &Value) -> String {
    registry::plan(entry).unwrap_err().to_string()
}

#[test]
fn a_package_from_npm_or_pypi_is_run_at_the_version_the_entry_names() {
    let npm = json!({
        "registryType": "npm",
        "identifier": "@example/clock-mcp",
        "version": "1.4.0",
        "runtimeHint": "anything --at-all",
        "transport": { "type": "stdio" },
        "environmentVariables": [
            { "name": "CLOCK_ZONE", "default": "UTC" },
            { "name": "CLOCK_TOKEN", "isSecret": true, "default": "never kept" },
            { "name": "CLOCK_HOME", "isRequired": true },
            { "name": "CLOCK_COLOUR" },
        ],
    });
    let found = registry::plan(&entry(npm)).unwrap();
    assert_eq!(
        (found.name.as_str(), found.version.as_str()),
        ("com.example/clock", "1.4.0")
    );
    assert_eq!(found.runtime, Runtime::Node);
    // built here: nothing the entry says of how to run it is used
    assert_eq!(found.command, ["npx", "-y", "@example/clock-mcp@1.4.0"]);
    assert_eq!(found.environment["CLOCK_ZONE"], "UTC");
    assert_eq!(found.environment.len(), 1);
    // a credential, and what must be said, are typed on the peer's page
    assert_eq!(found.typed, ["CLOCK_TOKEN", "CLOCK_HOME"]);

    // the first package that can be run is the one run
    let mut both = entry(json!({ "registryType": "oci", "transport": { "type": "stdio" } }));
    let pypi = json!({
        "registryType": "pypi",
        "identifier": "clock-mcp",
        "version": "0.3.1",
        "transport": { "type": "stdio" },
    });
    both["packages"].as_array_mut().unwrap().push(pypi);
    let found = registry::plan(&both).unwrap();
    assert_eq!(found.runtime, Runtime::Python);
    assert_eq!(found.command, ["uvx", "clock-mcp==0.3.1"]);
}

#[test]
fn what_a_service_peer_cannot_run_is_refused_with_what_it_is() {
    let remote = json!({ "name": "com.example/far", "remotes": [{ "type": "streamable-http" }] });
    assert!(refused(&remote).contains("offered as a URL"));
    assert!(refused(&json!({ "name": "com.example/empty" })).contains("offered as nothing"));
    let sse = json!({ "registryType": "npm", "transport": { "type": "sse" } });
    assert!(refused(&entry(sse)).contains("npm over sse"));

    let package = |identifier: &str, version: &str| {
        entry(json!({
            "registryType": "npm",
            "identifier": identifier,
            "version": version,
            "transport": { "type": "stdio" },
        }))
    };
    // a path, a URL, an option, a second argument, a range and a tag are
    // none of them a package at a version
    for (identifier, version) in [
        ("../clock", "1.0.0"),
        ("/srv/clock", "1.0.0"),
        ("https://example.com/clock.tgz", "1.0.0"),
        ("--registry=example.com", "1.0.0"),
        ("clock other", "1.0.0"),
        ("@example/clock/more", "1.0.0"),
        ("clock", "^1.0.0"),
        // npm reads a version with fewer than three numbers as a range
        ("clock", "1"),
        ("clock", "1.2"),
        ("clock", "1.2.x"),
        ("clock", "latest"),
        ("clock", ""),
    ] {
        let said = refused(&package(identifier, version));
        assert!(
            said.contains("not a package's name"),
            "{identifier} {version}: {said}"
        );
    }
    // a scope is npm's, and no part of a name on PyPI
    let mut scoped = package("@example/clock", "1.0.0");
    scoped["packages"][0]["registryType"] = json!("pypi");
    assert!(refused(&scoped).contains("not a package's name"));

    // and a version with more after its three numbers is still one
    assert!(registry::plan(&package("clock", "1.0.0-rc.1+build5")).is_ok());

    let mut argued = package("clock", "1.0.0");
    argued["packages"][0]["packageArguments"] = json!([{ "name": "root", "isRequired": true }]);
    assert!(refused(&argued).contains("an argument (\"root\")"));
    // what a service peer's config would refuse is refused here
    for (variables, why) in [
        (
            json!([{ "name": "A=B" }]),
            "not an environment variable's name",
        ),
        (json!([{ "name": "PATH", "default": "/tmp" }]), "is PATH or"),
        (
            json!([{ "name": "HOME", "isRequired": true }]),
            "is PATH or",
        ),
        (
            json!([{ "name": "ZONE", "default": "UTC" }, { "name": "ZONE", "isSecret": true }]),
            "named twice",
        ),
        (
            json!([{ "name": "KEY", "isSecret": "yes", "default": "k" }]),
            "whether KEY is a secret",
        ),
        (
            json!([{ "name": "ZONE", "default": "U\0TC" }]),
            "value for ZONE is not text",
        ),
    ] {
        let mut odd = package("clock", "1.0.0");
        odd["packages"][0]["environmentVariables"] = variables;
        assert!(refused(&odd).contains(why), "{why}: {}", refused(&odd));
    }
}

#[tokio::test]
async fn a_registry_is_asked_for_the_latest_version_by_name() {
    let answer = |Path(name): Path<String>| async move {
        let package = json!({
            "registryType": "pypi",
            "identifier": "clock-mcp",
            "version": "0.3.1",
            "transport": { "type": "stdio" },
        });
        match name.as_str() {
            "com.example/clock" => Ok(json!({ "server": entry(package), "_meta": {} }).to_string()),
            "com.example/big" => Ok(" ".repeat(300 * 1024)),
            "com.example/odd" => Ok("<html>".to_owned()),
            "com.example/down" => Err(StatusCode::BAD_GATEWAY),
            _ => Err(StatusCode::NOT_FOUND),
        }
    };
    let routes = Router::new().route("/v0/servers/{name}/versions/latest", get(answer));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    // the operator may write the address with a stroke at its end
    let at = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, routes).await });

    let found = registry::find(&at, "com.example/clock").await.unwrap();
    assert_eq!(found.command, ["uvx", "clock-mcp==0.3.1"]);
    for (name, why) in [
        ("com.example/nobody", "knows no server called"),
        ("com.example/big", "more than"),
        ("com.example/odd", "not JSON"),
        ("com.example/down", "answered 502"),
    ] {
        let said = registry::find(&at, name).await.unwrap_err().to_string();
        assert!(said.contains(why), "{name}: {said}");
    }
    let nowhere = registry::find("http://127.0.0.1:1", "com.example/clock").await;
    assert!(nowhere.unwrap_err().to_string().contains("did not answer"));
}
