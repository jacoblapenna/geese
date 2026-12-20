//! A peer's config file: what is read from it, and what is refused.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a test fails by panicking"
)]

use std::time::Duration;

use geese::config::{Config, ConfigError, ModelConfig, Role};

const HEAD: &str = r#"
state = "/state"

[tunnel]
interface = "wg0"
port = 51820
endpoint = "peer.example.com:51820"
serve_port = 2583
"#;

fn file(top: &str, rest: &str) -> String {
    format!("{top}\n{HEAD}\n{rest}")
}

fn refused(top: &str, rest: &str) -> String {
    match Config::parse(&file(top, rest)) {
        Err(error) => error.to_string(),
        Ok(config) => panic!("it was taken: {config:?}"),
    }
}

const USER: &str = r#"
[peers]
model = "model"
services = ["time", "fetch"]

[pages]
model = "http://127.0.0.1:8101/"
time = "http://127.0.0.1:8102/"
fetch = "http://127.0.0.1:8103/"

[dashboard]
listen = "127.0.0.1:8080"
archive = "/archive"
"#;

#[test]
fn the_users_peer_is_read_whole() {
    let config = Config::parse(&file("name = \"me\"\nrole = \"user\"", USER)).unwrap();
    assert_eq!(config.name, "me");
    assert_eq!(config.state.to_str(), Some("/state"));
    assert_eq!(config.tunnel.interface, "wg0");
    assert_eq!(config.tunnel.port, 51820);
    assert_eq!(
        config.tunnel.endpoint.as_deref(),
        Some("peer.example.com:51820")
    );
    assert_eq!(config.tunnel.serve_port, 2583);
    assert_eq!(config.role.name(), "user");
    assert_eq!(config.role.peers(), ["model", "time", "fetch"]);
    let Role::User {
        listen,
        archive,
        pages,
        ..
    } = &config.role
    else {
        panic!("{:?}", config.role);
    };
    assert_eq!(pages.len(), 3);
    assert_eq!(pages["time"], "http://127.0.0.1:8102/");
    assert_eq!(listen.to_string(), "127.0.0.1:8080");
    assert_eq!(archive.to_str(), Some("/archive"));
}

#[test]
fn the_users_peer_is_the_concierge_and_has_limits_only_when_they_are_said() {
    let top = "name = \"me\"\nrole = \"user\"";
    let plain = Config::parse(&file(top, USER)).unwrap();
    assert!(matches!(
        plain.role,
        Role::User {
            rounds: None,
            starting_within: None,
            ..
        }
    ));

    let limits = format!("{USER}\n[concierge]\nrounds = 4\nstarting_within_seconds = 90\n");
    let limited = Config::parse(&file(top, &limits)).unwrap();
    let Role::User {
        rounds,
        starting_within,
        ..
    } = limited.role
    else {
        panic!("not the user's peer");
    };
    assert_eq!(rounds, Some(4));
    assert_eq!(starting_within, Some(Duration::from_secs(90)));

    let none = format!("{USER}\n[concierge]\nrounds = 0\n");
    assert!(refused(top, &none).contains("rounds as 0"));
    // no services at all is an install with nothing to call yet
    let alone = "[peers]\nmodel = \"model\"\n\n[pages]\nmodel = \"http://127.0.0.1:8101/\"\n\n\
                 [dashboard]\nlisten = \"127.0.0.1:8080\"\narchive = \"/archive\"\n";
    assert_eq!(
        Config::parse(&file(top, alone)).unwrap().role.peers(),
        ["model"]
    );

    // there is no concierge peer to run, or to name
    let said = refused("name = \"concierge\"\nrole = \"concierge\"", USER);
    assert!(said.contains("the user's peer is the concierge"), "{said}");
    let named = USER.replace("model = \"model\"", "model = \"model\"\nconcierge = \"c\"");
    let said = refused(top, &named);
    assert!(said.contains("concierge"), "{said}");
    // and its limits are the user's peer's to have
    let limited = "[page]\nlisten = \"127.0.0.1:8101\"\n\n[model]\nkind = \"rote\"\n\
                   [concierge]\nrounds = 4\n";
    let said = refused("name = \"model\"\nrole = \"model\"", limited);
    assert!(said.contains("has a [concierge] table"), "{said}");
}

#[test]
fn a_model_peer_names_its_model_and_nothing_is_assumed() {
    let peers = "[page]\nlisten = \"127.0.0.1:8101\"\n";
    let top = "name = \"model\"\nrole = \"model\"";
    let openai = format!(
        "{peers}\n[model]\nkind = \"openai\"\nendpoint = \"http://model.example.com/v1\"\n\
         name = \"some-model\"\nkey_file = \"/run/key\"\nsystem = \"Be brief.\"\n\
         patience_seconds = 300\n"
    );
    let config = Config::parse(&file(top, &openai)).unwrap();
    assert_eq!(config.role.name(), "model");
    // it names no other peer: it learns of one when it is connected
    assert!(config.role.peers().is_empty());
    let Role::Model { model, page } = config.role else {
        panic!("not a model peer");
    };
    assert_eq!(page.to_string(), "127.0.0.1:8101");
    assert_eq!(
        model,
        ModelConfig::OpenAi {
            endpoint: "http://model.example.com/v1".to_owned(),
            name: "some-model".to_owned(),
            key_file: Some("/run/key".into()),
            system: Some("Be brief.".to_owned()),
            patience: Duration::from_secs(300),
        }
    );

    let rote = format!("{peers}\n[model]\nkind = \"rote\"\n");
    let config = Config::parse(&file(top, &rote)).unwrap();
    assert!(matches!(
        config.role,
        Role::Model {
            model: ModelConfig::Rote,
            ..
        }
    ));

    // every part of a real model is the operator's to say
    for (left_out, named) in [
        ("endpoint", "no [model] endpoint"),
        ("name", "no [model] name"),
        ("patience_seconds", "no [model] patience_seconds"),
    ] {
        let without: String = openai
            .lines()
            .filter(|line| !line.starts_with(left_out))
            .map(|line| format!("{line}\n"))
            .collect();
        assert!(refused(top, &without).contains(named), "{left_out}");
    }
    let both = format!("{rote}endpoint = \"http://model.example.com/v1\"\n");
    assert!(refused(top, &both).contains("asks no model"));
    let other = format!("{peers}\n[model]\nkind = \"oracle\"\n");
    assert!(refused(top, &other).contains("\"openai\" or \"rote\""));
    assert!(refused(top, peers).contains("no [model] table"));
}

#[test]
fn a_service_peer_names_its_server() {
    let peers = "[page]\nlisten = \"127.0.0.1:8090\"\n";
    let top = "name = \"time\"\nrole = \"service\"";
    let server = format!(
        "{peers}\n[server]\ncommand = [\"some-server\", \"--flag\"]\npatience_seconds = 5\n\
         [server.environment]\nZONE = \"UTC\"\n"
    );
    let written = server.clone();
    let config = Config::parse(&file(top, &server)).unwrap();
    assert_eq!(config.role.name(), "service");
    assert!(config.role.peers().is_empty());
    let Role::Service { server, page, .. } = config.role else {
        panic!("not a service peer");
    };
    assert_eq!(page.to_string(), "127.0.0.1:8090");
    assert_eq!(server.command, ["some-server", "--flag"]);
    assert_eq!(server.environment["ZONE"], "UTC");
    assert_eq!(server.patience, Some(Duration::from_secs(5)));

    assert!(matches!(
        Config::parse(&file(top, &written)).unwrap().role,
        Role::Service { login: None, .. }
    ));

    // a server that wants a credential: typed on the peer's own page
    let login = format!("{written}\n[login]\nsecrets = [\"API_KEY\", \"ORG\"]\n");
    let Role::Service {
        login: Some(typed), ..
    } = Config::parse(&file(top, &login)).unwrap().role
    else {
        panic!("nothing to type");
    };
    assert_eq!(typed.secrets, ["API_KEY", "ORG"]);
    // the page has one address, said once
    let twice = login.replace("secrets =", "listen = \"127.0.0.1:8091\"\nsecrets =");
    assert!(refused(top, &twice).contains("listen"));
    for (secrets, why) in [
        ("[]", "secrets as nothing"),
        ("[\"API-KEY\"]", "names \"API-KEY\" under [login] secrets"),
        ("[\"PATH\"]", "names \"PATH\" under [login] secrets"),
        ("[\"A\", \"A\"]", "names \"A\" twice"),
        (
            "[\"ZONE\"]",
            "ZONE under [server.environment] and under [login]",
        ),
    ] {
        let wrong = login.replace("[\"API_KEY\", \"ORG\"]", secrets);
        let said = refused(top, &wrong);
        assert!(said.contains(why), "{said}");
    }
    // and only a service peer has one
    // a model's config, whole, with nothing wrong but the page
    let model = format!("{peers}\n[model]\nkind = \"rote\"\n[login]\nsecrets = [\"API_KEY\"]\n");
    let said = refused("name = \"time\"\nrole = \"model\"", &model);
    assert!(said.contains("has a [login] table"), "{said}");
    assert!(said.contains("role = \"service\" reads"), "{said}");

    assert!(refused(top, peers).contains("no [server] table"));
    for nothing in ["command = []", "command = [\"\"]"] {
        let empty = format!("{peers}\n[server]\n{nothing}\n");
        assert!(refused(top, &empty).contains("command as nothing"));
    }
}

#[test]
fn what_a_role_needs_is_asked_for_by_name() {
    let top = "name = \"me\"\nrole = \"user\"";
    let without = |line: &str| -> String {
        USER.lines()
            .filter(|kept| !kept.starts_with(line))
            .map(|kept| format!("{kept}\n"))
            .collect()
    };
    // a peer nothing is added to yet names nobody, and is still a peer
    let alone = format!("[dashboard]{}", USER.split_once("[dashboard]").unwrap().1);
    let alone = Config::parse(&file(top, &alone)).unwrap();
    assert!(alone.role.peers().is_empty());
    let unthinking = Config::parse(&file(top, &without("model"))).unwrap();
    assert_eq!(unthinking.role.peers(), ["time", "fetch"]);
    let no_page: String = USER.split("[dashboard]").next().unwrap().to_owned();
    assert!(refused(top, &no_page).contains("no [dashboard] table"));

    let none = USER.replace("[peers]", "[others]");
    assert!(refused(top, &none).contains("others"));
    let unnamed: String = USER.split("[peers]").nth(1).unwrap().to_owned();
    let unnamed = unnamed.split("[pages]").nth(1).unwrap();
    let said = refused(top, &format!("[pages]{unnamed}"));
    assert!(said.contains("which [peers] does not name"), "{said}");

    // a model peer and a service peer are connected on a page of their
    // own, and say where it listens
    let model = "name = \"model\"\nrole = \"model\"";
    let said = refused(model, "[model]\nkind = \"rote\"\n");
    assert!(
        said.contains("no [page] table, and a model peer needs one"),
        "{said}"
    );
    let service = "name = \"time\"\nrole = \"service\"";
    let said = refused(service, "[server]\ncommand = [\"some-server\"]\n");
    assert!(
        said.contains("no [page] table, and a service peer needs one"),
        "{said}"
    );
}

#[test]
fn every_peer_named_has_a_page_on_this_machine_and_no_other_has() {
    let top = "name = \"me\"\nrole = \"user\"";
    let without = USER.replace("fetch = \"http://127.0.0.1:8103/\"\n", "");
    let said = refused(top, &without);
    assert!(
        said.contains("no page for \"fetch\" under [pages]"),
        "{said}"
    );
    let none: String = USER.split("[pages]").next().unwrap().to_owned();
    let none = format!("{none}[dashboard]\nlisten = \"127.0.0.1:8080\"\narchive = \"/a\"\n");
    assert!(refused(top, &none).contains("no page for \"model\""));
    let stray = USER.replace(
        "[dashboard]",
        "weather = \"http://127.0.0.1:8104/\"\n[dashboard]",
    );
    let said = refused(top, &stray);
    assert!(said.contains("a page for \"weather\""), "{said}");
    // its own name is no peer it connects
    let own = USER.replace(
        "[dashboard]",
        "me = \"http://127.0.0.1:8104/\"\n[dashboard]",
    );
    let said = refused(top, &own);
    assert!(said.contains("a page for \"me\""), "{said}");
    // and one page is one peer's
    let shared = USER.replace("8103", "8102");
    let said = refused(top, &shared);
    assert!(said.contains("more than once"), "{said}");
    for page in [
        "http://127.0.0.1:8102",
        "https://127.0.0.1:8102/",
        "http://time.example.com:8102/",
        "http://192.0.2.1:8102/",
        "http://127.0.0.1:8102/connect",
        "127.0.0.1:8102",
    ] {
        let wrong = USER.replace("http://127.0.0.1:8102/", page);
        let said = refused(top, &wrong);
        assert!(
            said.contains("gives the page of \"time\""),
            "{page}: {said}"
        );
    }
}

#[test]
fn a_table_or_a_peer_another_role_reads_is_refused() {
    // the user's tables on a model peer
    let top = "name = \"model\"\nrole = \"model\"";
    let said = refused(top, USER);
    assert!(said.contains("[peers] table"), "{said}");
    assert!(said.contains("role = \"user\""), "{said}");
    let page = "[page]\nlisten = \"127.0.0.1:8101\"\n";
    let rote = "[model]\nkind = \"rote\"\n";
    let dashboard = "[dashboard]\nlisten = \"127.0.0.1:8080\"\narchive = \"/archive\"\n";
    let said = refused(top, &format!("{page}{rote}{dashboard}"));
    assert!(said.contains("[dashboard] table"), "{said}");
    let pages = "[pages]\nmodel = \"http://127.0.0.1:8101/\"\n";
    let said = refused(top, &format!("{page}{rote}{pages}"));
    assert!(said.contains("[pages] table"), "{said}");

    // a model peer and a service peer name nobody
    let service = "name = \"time\"\nrole = \"service\"";
    let server = "[server]\ncommand = [\"some-server\"]\n";
    let peers = "[peers]\nmodel = \"other\"\n";
    assert!(refused(top, &format!("{peers}{page}{rote}")).contains("[peers] table"));
    assert!(refused(service, &format!("{peers}{page}{server}")).contains("[peers] table"));
    // and no peer is told the user's name
    let user = "name = \"me\"\nrole = \"user\"";
    let itself = USER.replace("[peers]", "[peers]\nuser = \"other\"");
    assert!(refused(user, &itself).contains("user"));
    // the user's peer is opened at its dashboard's address
    let said = refused(user, &format!("{USER}{page}"));
    assert!(said.contains("has a [page] table"), "{said}");
}

#[test]
fn names_are_plain_and_every_peer_has_its_own() {
    let said = refused("name = \"Me\"\nrole = \"user\"", USER);
    assert!(said.contains("names this peer \"Me\""), "{said}");
    let top = "name = \"me\"\nrole = \"user\"";
    let shouting = USER.replace("\"time\"", "\"Time Server\"");
    assert!(refused(top, &shouting).contains("names a peer \"Time Server\""));
    let twice = USER.replace("\"fetch\"", "\"time\"");
    assert!(refused(top, &twice).contains("names \"time\" twice"));
    let itself = USER.replace("\"fetch\"", "\"me\"");
    assert!(refused(top, &itself).contains("names \"me\" twice"));
    let taken = refused(top, &USER.replace("fetch", "user"));
    assert!(taken.contains("names a peer \"user\""), "{taken}");
    let shared = USER.replace("model = \"model\"", "model = \"time\"");
    assert!(refused(top, &shared).contains("names \"time\" twice"));
}

#[test]
fn a_file_that_is_not_a_config_says_what_is_wrong() {
    let top = "name = \"me\"\nrole = \"user\"";
    assert!(refused("name = \"me\"\nrole = \"butler\"", USER).contains("role as \"butler\""));
    // a key nothing reads is a typo to be told about, never ignored
    let typo = USER.replace("listen", "lisen");
    assert!(refused(top, &typo).contains("lisen"));
    let extra = format!("{USER}\n[extras]\nthing = 1\n");
    assert!(refused(top, &extra).contains("extras"));
    for endpoint in [
        "peer.example.com",
        ":51820",
        "peer.example.com:port",
        "peer.example.com:0",
    ] {
        let head = file(top, USER).replace("peer.example.com:51820", endpoint);
        let said = Config::parse(&head).unwrap_err().to_string();
        assert!(said.contains("it is host:port"), "{said}");
    }
    // the user's peer may be one nothing can send to first; no other may
    let unsent = |top| file(top, "").replace("endpoint = \"peer.example.com:51820\"\n", "");
    let waits = Config::parse(&format!("{}{USER}", unsent(top))).unwrap();
    assert_eq!(waits.tunnel.endpoint, None);
    let model = "name = \"model\"\nrole = \"model\"";
    let said = Config::parse(&unsent(model)).unwrap_err().to_string();
    assert!(
        said.contains("only the user's peer may leave it out"),
        "{said}"
    );
    for (key, port) in [
        ("port", "port = 51820"),
        ("serve_port", "serve_port = 2583"),
    ] {
        let zero = file(top, USER).replace(port, &format!("{key} = 0"));
        let said = Config::parse(&zero).unwrap_err().to_string();
        assert!(said.contains(&format!("[tunnel] {key} as 0")), "{said}");
    }
    // a peer with no endpoint tells nobody its port: any free one does
    let quiet = file(top, USER).replace("endpoint =", "# endpoint =");
    let unserved = quiet.replace("serve_port = 2583", "serve_port = 0");
    let said = Config::parse(&unserved).unwrap_err().to_string();
    assert!(said.contains("[tunnel] serve_port as 0"), "{said}");
    let quiet = Config::parse(&quiet.replace("port = 51820", "port = 0")).unwrap();
    assert_eq!(quiet.tunnel.port, 0);
    assert!(matches!(
        Config::parse("not = [toml"),
        Err(ConfigError::Parse(_))
    ));
    // nothing has a default: a file with no tunnel is no config
    let said = Config::parse("name = \"me\"\nrole = \"user\"\nstate = \"/s\"\n");
    assert!(said.unwrap_err().to_string().contains("tunnel"));
}

#[test]
fn a_config_is_read_from_a_file() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("peer.toml");
    std::fs::write(&path, file("name = \"me\"\nrole = \"user\"", USER)).unwrap();
    assert_eq!(Config::read(&path).unwrap().name, "me");

    let missing = folder.path().join("none.toml");
    let said = Config::read(&missing).unwrap_err().to_string();
    assert!(said.contains("none.toml"), "{said}");
    assert!(said.contains("cannot be read"), "{said}");
}
