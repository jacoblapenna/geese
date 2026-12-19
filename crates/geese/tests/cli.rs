//! The `geese` command, run as an operator runs it.

#![allow(
    clippy::unwrap_used,
    reason = "a failed unwrap in a test helper is a failed test"
)]

use std::process::{Command, Output};

fn geese(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_geese"))
        .args(args)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}

#[test]
fn id_prints_the_same_did_every_time() {
    let host = tempfile::tempdir().unwrap();
    let state = host.path().join("state");
    let state = state.to_str().unwrap();

    let first = geese(&["id", "--state", state]);
    let second = geese(&["id", "--state", state]);

    assert!(first.status.success(), "{}", text(&first.stderr));
    let did = text(&first.stdout).trim();
    assert!(did.starts_with("did:key:"), "{did}");
    assert!(second.status.success(), "{}", text(&second.stderr));
    assert_eq!(text(&first.stdout), text(&second.stdout));
    // the DID alone, so a script can read it
    assert_eq!(text(&first.stdout).lines().count(), 1);
}

#[test]
fn id_says_why_it_failed_and_exits_nonzero() {
    let host = tempfile::tempdir().unwrap();
    let file = host.path().join("a-file");
    std::fs::write(&file, "not a folder").unwrap();
    let state = file.join("state");

    let failed = geese(&["id", "--state", state.to_str().unwrap()]);

    assert!(!failed.status.success());
    assert!(text(&failed.stdout).is_empty());
    assert!(
        text(&failed.stderr).starts_with("geese: the state folder"),
        "{}",
        text(&failed.stderr)
    );
}

#[test]
fn the_state_folder_is_required_and_has_no_default() {
    let failed = geese(&["id"]);

    assert!(!failed.status.success());
    assert!(text(&failed.stderr).contains("--state"));
}

#[test]
fn version_names_the_package() {
    let shown = geese(&["--version"]);

    assert!(shown.status.success());
    assert_eq!(
        text(&shown.stdout).trim(),
        concat!("geese ", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn run_needs_a_config_file_and_says_what_is_wrong_with_one() {
    let failed = geese(&["run"]);
    assert!(!failed.status.success());
    assert!(text(&failed.stderr).contains("--config"));

    let folder = tempfile::tempdir().unwrap();
    let missing = folder.path().join("none.toml");
    let failed = geese(&["run", "--config", missing.to_str().unwrap()]);
    assert!(!failed.status.success());
    let said = text(&failed.stderr);
    assert!(said.starts_with("geese: the config file"), "{said}");
    assert!(said.contains("cannot be read"), "{said}");

    // refused before anything is brought up: no state folder is made
    let state = folder.path().join("state");
    let config = folder.path().join("peer.toml");
    let file = format!(
        "name = \"me\"\nrole = \"butler\"\nstate = {:?}\ncards = \"/cards\"\n[tunnel]\n\
         interface = \"wg0\"\nport = 1\nendpoint = \"me.example.com:1\"\nserve_port = 2\n",
        state.to_str().unwrap()
    );
    std::fs::write(&config, file).unwrap();
    let failed = geese(&["run", "--config", config.to_str().unwrap()]);
    assert!(!failed.status.success());
    assert!(text(&failed.stdout).is_empty());
    let said = text(&failed.stderr);
    assert!(said.contains("gives role as \"butler\""), "{said}");
    assert!(!state.exists());
}
