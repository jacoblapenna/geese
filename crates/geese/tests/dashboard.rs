//! The dashboard's interface, asked over real HTTP on loopback, with
//! the whole cast behind it.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails by panicking"
)]

mod common;
mod world;

use geese::dashboard::{Dashboard, DashboardError, ServiceView, Views};
use geese::inference::Rote;
use geese::records::Ref;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use world::{Cast, WORDS, wait_for};

/// Ask the interface, as its own page would.
async fn asked(method: Method, at: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut request = reqwest::Client::new().request(method, at);
    if let Some(body) = body {
        request = request
            .header("content-type", "application/json")
            .body(body.to_string());
    }
    let answer = request.send().await.unwrap();
    let status = answer.status();
    let text = answer.text().await.unwrap();
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

async fn get(at: &str) -> Value {
    let (status, body) = asked(Method::GET, at, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

async fn post(at: &str, body: Value) -> Value {
    let (status, body) = asked(Method::POST, at, Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// The state, once `is` finds what it is looking for in it.
async fn state<T>(base: &str, what: &str, is: impl Fn(&Value) -> Option<T>) -> T {
    wait_for(what, async || is(&get(&format!("{base}/api/state")).await)).await
}

fn rules(echo: &str) -> Value {
    json!({ "tools": [{ "name": "echo", "mode": echo }], "otherwise": "block" })
}

#[tokio::test]
async fn ask_approve_read_and_walk_back_through_the_interface() {
    let cast = Cast::new(&["standin"]).await;
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let _concierge = cast.start_concierge();
    let (_serving, base) = cast.dashboard().await;
    let service = format!("{base}/api/services/standin");

    // nothing is allowed until the user signs rules
    let before = state(&base, "the service's tools", |state| {
        let service = state["services"][0].clone();
        (service["tools"].as_array()?.len() == 6).then_some(service)
    })
    .await;
    assert_eq!(before["name"], "standin");
    assert_eq!(before["rules"], Value::Null);
    assert!(
        before["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|tool| tool["mode"] == "block")
    );

    let (status, signed) =
        asked(Method::PUT, &format!("{service}/rules"), Some(rules("ask"))).await;
    assert_eq!(status, StatusCode::OK, "{signed}");
    assert!(
        signed["rules"]["uri"]
            .as_str()
            .unwrap()
            .ends_with("/here.geese.rules/self")
    );
    let after = state(&base, "the rules to arrive", |state| {
        let service = state["services"][0].clone();
        (service["rulesArrived"] == true).then_some(service)
    })
    .await;
    assert_eq!(after["rules"]["otherwise"], "block");
    let echo = after["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "echo");
    assert_eq!(echo.unwrap()["mode"], "ask");
    assert_eq!(echo.unwrap()["description"], "Say back the text given.");
    assert_eq!(after["caller"], cast.seats[0].work.did());

    let ask = post(&format!("{base}/api/asks"), json!({ "words": WORDS })).await;
    let waiting = state(&base, "a call that waits on the user", |state| {
        let asked = &state["asks"][0];
        let call = asked["calls"].get(0)?;
        (call["needsYou"] == true).then(|| (asked.clone(), call.clone()))
    })
    .await;
    let (asked_for, call) = waiting;
    assert_eq!(asked_for["ask"], ask["ask"]);
    assert_eq!(asked_for["words"], WORDS);
    assert_eq!(asked_for["state"], "working");
    assert_eq!(asked_for["answer"], Value::Null);
    assert_eq!(call["state"], "waiting");
    assert_eq!(call["tool"], "echo");
    assert_eq!(call["arguments"], json!({ "text": "honk" }));

    let approval = json!({ "call": call["call"], "approved": true });
    post(&format!("{service}/approvals"), approval).await;

    let done = state(&base, "the answer", |state| {
        let asked = state["asks"][0].clone();
        (asked["state"] == "done").then_some(asked)
    })
    .await;
    assert_eq!(done["answer"], "The tool said: honk");
    assert_eq!(done["model"], "rote");
    assert_eq!(done["calls"][0]["state"], "done");
    assert_eq!(done["calls"][0]["result"], "honk");
    assert_eq!(done["calls"][0]["isError"], false);

    // and the call walks back to the words, from the archive
    let trace = wait_for("the trail", async || {
        let body = json!({ "call": call["call"] });
        let (status, trace) = asked(Method::POST, &format!("{base}/api/trace"), Some(body)).await;
        (status == StatusCode::OK).then_some(trace)
    })
    .await;
    assert_eq!(trace["words"], WORDS);
    let steps: Vec<&str> = trace["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|step| step["step"].as_str().unwrap())
        .collect();
    assert_eq!(steps, ["ask", "request", "proposal", "tool", "call"]);
    assert_eq!(trace["steps"][0]["signedBy"], cast.asks.did());
    assert_eq!(
        trace["steps"][4]["says"]["arguments"],
        json!({ "text": "honk" })
    );

    let whole = get(&format!("{base}/api/state")).await;
    assert_eq!(whole["model"]["trouble"], Value::Null);
    assert_eq!(whole["archive"]["unproved"], 0);
    assert!(whole["archive"]["repos"].as_array().unwrap().len() >= 5);
}

#[tokio::test]
async fn a_service_is_linked_to_only_when_its_page_is_on_this_machine() {
    let cast = Cast::new(&["standin"]).await;
    let (_serving, base) = cast.dashboard().await;
    let desk = &cast.seats[0].desk;

    let page = "http://127.0.0.1:8090/";
    geese::service::stand_by(desk, page, "its server needs API_KEY")
        .await
        .unwrap();
    let status = state(&base, "the service to stand by", |state| {
        let status = state["services"][0]["status"].clone();
        (status["needs"] == "its server needs API_KEY").then_some(status)
    })
    .await;
    assert_eq!(status["login"], page);

    // where the page is said to be is the service's word. One that
    // says anywhere else is not handed to the browser as a link
    geese::service::stand_by(desk, "https://example.com/", "a key typed elsewhere")
        .await
        .unwrap();
    let status = state(&base, "the service to say otherwise", |state| {
        let status = state["services"][0]["status"].clone();
        (status["needs"] == "a key typed elsewhere").then_some(status)
    })
    .await;
    assert_eq!(status["login"], Value::Null);
}

#[tokio::test]
async fn deny_take_back_and_drop_the_rules() {
    let cast = Cast::new(&["standin"]).await;
    let _services = cast.start_services().await;
    let _model = cast.start_model(Rote);
    let _concierge = cast.start_concierge();
    let (_serving, base) = cast.dashboard().await;
    let service = format!("{base}/api/services/standin");
    asked(Method::PUT, &format!("{service}/rules"), Some(rules("ask"))).await;

    // a call the user denies is refused, and says so
    post(&format!("{base}/api/asks"), json!({ "words": WORDS })).await;
    let call = state(&base, "a call that waits", |state| {
        let call = state["asks"][0]["calls"].get(0)?.clone();
        (call["needsYou"] == true).then_some(call)
    })
    .await;
    post(
        &format!("{service}/approvals"),
        json!({ "call": call["call"], "approved": false }),
    )
    .await;
    let refused = state(&base, "the refusal", |state| {
        let call = state["asks"][0]["calls"][0].clone();
        (call["state"] == "refused").then_some(call)
    })
    .await;
    assert_eq!(refused["refusal"]["reason"], "denied");
    assert_eq!(refused["needsYou"], false);

    // an ask taken back is gone, and so is its call
    let second = post(&format!("{base}/api/asks"), json!({ "words": WORDS })).await;
    let key = second["ask"]["uri"]
        .as_str()
        .unwrap()
        .rsplit('/')
        .next()
        .unwrap()
        .to_owned();
    let second_call = state(&base, "the second call", |state| {
        let call = state["asks"][0]["calls"].get(0)?.clone();
        (call["needsYou"] == true).then_some(call)
    })
    .await;
    let taken = asked(Method::DELETE, &format!("{base}/api/asks/{key}"), None).await;
    assert_eq!(taken, (StatusCode::OK, json!({ "takenBack": true })));
    let again = asked(Method::DELETE, &format!("{base}/api/asks/{key}"), None).await;
    assert_eq!(again.0, StatusCode::NOT_FOUND);
    wait_for("the call to go", async || {
        cast.calls(0).await.len().eq(&1).then_some(())
    })
    .await;
    let left = get(&format!("{base}/api/state")).await;
    assert_eq!(left["asks"].as_array().unwrap().len(), 1);
    // once the user's peer has read that the call is gone it signs no
    // approval of it, and one signed anyway runs nothing once the
    // service has read the same
    let late = json!({ "call": second_call["call"], "approved": true });
    wait_for("the approval to be refused", async || {
        let (status, _) = asked(
            Method::POST,
            &format!("{service}/approvals"),
            Some(late.clone()),
        )
        .await;
        (status == StatusCode::NOT_FOUND).then_some(())
    })
    .await;
    cast.calls_read(0).await;
    let gone = Ref {
        uri: second_call["call"]["uri"].as_str().unwrap().to_owned(),
        cid: second_call["call"]["cid"].as_str().unwrap().to_owned(),
    };
    cast.approve(0, &gone).await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let desk = cast.seats[0].desk.repo().await;
    assert!(desk.list_records("here.geese.result").is_empty());
    drop(desk);

    // with the rules gone, every tool is blocked
    let dropped = asked(Method::DELETE, &format!("{service}/rules"), None).await;
    assert_eq!(dropped, (StatusCode::OK, json!({ "dropped": true })));
    let dropped = asked(Method::DELETE, &format!("{service}/rules"), None).await;
    assert_eq!(dropped.1, json!({ "dropped": false }));
    let bare = get(&format!("{base}/api/state")).await;
    assert_eq!(bare["services"][0]["rules"], Value::Null);
    assert_eq!(bare["services"][0]["tools"][0]["mode"], "block");
}

#[tokio::test]
async fn what_is_asked_wrongly_is_refused_and_says_why() {
    let cast = Cast::new(&["standin"]).await;
    let (_serving, base) = cast.dashboard().await;
    let refused = async |method: Method, path: &str, body: Value| {
        let (status, said) = asked(method, &format!("{base}{path}"), Some(body)).await;
        (
            status.as_u16(),
            said["error"].as_str().unwrap_or_default().to_owned(),
        )
    };

    let (status, why) = refused(Method::POST, "/api/asks", json!({})).await;
    assert_eq!(status, 400, "{why}");
    assert!(why.contains("`words`"), "{why}");
    let (status, why) = refused(Method::POST, "/api/asks", json!({ "words": "" })).await;
    assert_eq!(status, 400, "{why}");
    let rules_at = "/api/services/standin/rules";
    let (status, _) = refused(Method::PUT, "/api/services/mail/rules", rules("ask")).await;
    assert_eq!(status, 404);
    let (status, why) = refused(Method::PUT, rules_at, json!({ "tools": "all" })).await;
    assert_eq!((status, why.contains("`tools`")), (400, true));
    let (status, _) = refused(
        Method::PUT,
        rules_at,
        json!({ "tools": [{ "name": "echo" }] }),
    )
    .await;
    assert_eq!(status, 400);
    let (status, why) = refused(Method::PUT, rules_at, rules("always")).await;
    assert_eq!(status, 400, "{why}");
    let stale = json!({ "tools": [], "freshForSeconds": "soon" });
    let (status, why) = refused(Method::PUT, rules_at, stale).await;
    assert_eq!((status, why.contains("freshForSeconds")), (400, true));
    // a tool the rules do not name is never allowed by default
    let open = json!({ "tools": [], "otherwise": "allow" });
    let (status, why) = refused(Method::PUT, rules_at, open).await;
    assert_eq!(status, 400, "{why}");
    let unclear = json!({ "tools": [], "otherwise": true });
    let (status, why) = refused(Method::PUT, rules_at, unclear).await;
    assert_eq!((status, why.contains("`otherwise`")), (400, true));
    // left out, it is asked about
    let (status, signed) = asked(
        Method::PUT,
        &format!("{base}{rules_at}"),
        Some(json!({ "tools": [], "freshForSeconds": 60 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{signed}");
    let now = get(&format!("{base}/api/state")).await;
    assert_eq!(now["services"][0]["rules"]["otherwise"], "ask");
    assert_eq!(now["services"][0]["rules"]["freshForSeconds"], 60);

    // an approval is of a call the user's peer has read, and no other
    let approvals = "/api/services/standin/approvals";
    let made_up = json!({ "uri": format!("at://{}/here.geese.call/x", cast.asks.did()),
        "cid": "bafyreihdwdcefgh4dqkjv67uzcmw7ojee6xedzdetojuzjevtenxquvyku" });
    let (status, why) = refused(
        Method::POST,
        approvals,
        json!({ "call": made_up, "approved": true }),
    )
    .await;
    assert_eq!(status, 404, "{why}");
    let (status, _) = refused(Method::POST, approvals, json!({ "approved": true })).await;
    assert_eq!(status, 400);
    let (status, _) = refused(Method::POST, approvals, json!({ "call": made_up })).await;
    assert_eq!(status, 400);
    let (status, _) = refused(
        Method::POST,
        "/api/services/mail/approvals",
        json!({ "call": made_up, "approved": true }),
    )
    .await;
    assert_eq!(status, 404);
    let control = cast.seats[0].control.repo().await;
    assert!(control.list_records("here.geese.approval").is_empty());
    drop(control);

    // a call nobody can walk back is said to be that
    let (status, why) = refused(Method::POST, "/api/trace", json!({ "call": made_up })).await;
    assert_eq!(status, 422, "{why}");
    assert!(why.contains("the chain of custody does not hold"), "{why}");
    let (status, _) = refused(Method::POST, "/api/trace", json!({})).await;
    assert_eq!(status, 400);

    // not JSON, and too much
    let client = reqwest::Client::new();
    let send = async |body: String| {
        let request = client.post(format!("{base}/api/asks"));
        let request = request.header("content-type", "application/json; charset=utf-8");
        let response = request.body(body).send().await.unwrap();
        let status = response.status().as_u16();
        // refused as everything else is: in JSON, saying why
        let why: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        (status, why["error"].as_str().unwrap().to_owned())
    };
    let (status, why) = send("{".to_owned()).await;
    assert_eq!(status, 400);
    assert!(why.starts_with("not JSON"), "{why}");
    assert_eq!(send(String::new()).await.0, 400);
    let (status, why) = send(format!(r#"{{"words":"{}"}}"#, "a".repeat(300_000))).await;
    assert_eq!((status, why.as_str()), (413, "that is too much to ask"));
}

#[tokio::test]
async fn only_this_machines_own_page_is_answered() {
    let cast = Cast::new(&[]).await;
    let (serving, base) = cast.dashboard().await;
    let port = serving.at().port();
    let client = reqwest::Client::new();
    let state = format!("{base}/api/state");
    let status =
        async |request: reqwest::RequestBuilder| request.send().await.unwrap().status().as_u16();

    // a page elsewhere that points a name of its own at this machine
    assert_eq!(
        status(client.get(&state).header("host", "example.com")).await,
        403
    );
    assert_eq!(
        status(
            client
                .get(&state)
                .header("host", format!("example.com:{port}"))
        )
        .await,
        403
    );
    // this machine by its other names
    assert_eq!(
        status(
            client
                .get(&state)
                .header("host", format!("localhost:{port}"))
        )
        .await,
        200
    );
    assert_eq!(
        status(client.get(&state).header("host", format!("[::1]:{port}"))).await,
        200
    );
    // a page from elsewhere, asking from the user's own browser
    assert_eq!(
        status(client.get(&state).header("origin", "https://example.com")).await,
        403
    );
    assert_eq!(
        status(
            client
                .get(&state)
                .header("origin", format!("http://localhost:{port}"))
        )
        .await,
        200
    );
    // which can send a form without the browser asking first, and JSON not
    let form = client
        .post(format!("{base}/api/asks"))
        .header("content-type", "text/plain");
    assert_eq!(
        status(form.body(json!({ "words": WORDS }).to_string())).await,
        415
    );
    let bare = client
        .post(format!("{base}/api/asks"))
        .body(json!({ "words": WORDS }).to_string());
    assert_eq!(status(bare).await, 415);
    // a deletion is never sent without the browser asking first, and
    // is refused by where it comes from
    let taking = client
        .delete(format!("{base}/api/asks/x"))
        .header("origin", "https://example.com");
    assert_eq!(status(taking).await, 403);
    assert_eq!(
        status(client.delete(format!("{base}/api/asks/x"))).await,
        404
    );
    assert!(
        cast.asks
            .repo()
            .await
            .list_records("here.geese.ask")
            .is_empty()
    );
    // nothing else is served
    assert_eq!(status(client.get(format!("{base}/api/nothing"))).await, 404);
    let answer = client.get(&state).send().await.unwrap();
    assert_eq!(answer.headers()["cache-control"], "no-store");
}

#[tokio::test]
async fn the_dashboard_is_served_to_this_machine_and_nowhere_else() {
    let cast = Cast::new(&["standin"]).await;
    let views = |cast: &Cast, names: &[&str]| {
        let mut watches = cast.follow().into_iter();
        let mut next = || watches.next().unwrap();
        let (report, requests, proposals) = (next(), next(), next());
        let services = names.iter().map(|name| ServiceView {
            name: (*name).to_owned(),
            work: next(),
            service: next(),
        });
        Views {
            report,
            requests,
            proposals,
            services: services.collect(),
        }
    };
    let dashboard = Dashboard::new(cast.me.clone(), views(&cast, &["standin"])).unwrap();
    assert!(format!("{dashboard:?}").contains(cast.asks.did()));

    for elsewhere in ["0.0.0.0:0", "192.0.2.1:0", "[::]:0", "[2001:db8::1]:0"] {
        let at = elsewhere.parse().unwrap();
        let refused = geese::dashboard::serve(dashboard.clone(), at)
            .await
            .unwrap_err();
        assert!(
            matches!(refused, DashboardError::NotLoopback(_)),
            "{refused}"
        );
    }
    let taken = geese::dashboard::serve(dashboard.clone(), "127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let again = geese::dashboard::serve(dashboard, taken.at())
        .await
        .unwrap_err();
    assert!(matches!(again, DashboardError::Listen { .. }), "{again}");

    // a service read and not signed for, and one signed for and not read
    let unknown = Dashboard::new(cast.me.clone(), views(&cast, &["mail"])).unwrap_err();
    assert!(unknown.to_string().contains("\"mail\""), "{unknown}");
    let unread = Dashboard::new(cast.me.clone(), views(&cast, &[])).unwrap_err();
    assert!(unread.to_string().contains("\"standin\""), "{unread}");
}

#[tokio::test]
async fn the_page_is_served_whole_and_may_load_only_itself() {
    let cast = Cast::new(&[]).await;
    let (serving, base) = cast.dashboard().await;
    let client = reqwest::Client::new();
    let fetch = async |path: &str| {
        let answer = client.get(format!("{base}{path}")).send().await.unwrap();
        let header = |name: &str| {
            let value = answer.headers().get(name);
            value.map(|value| value.to_str().unwrap().to_owned())
        };
        let (kind, policy) = (header("content-type"), header("content-security-policy"));
        let rest = (header("x-content-type-options"), header("cache-control"));
        let status = answer.status().as_u16();
        (status, kind, policy, rest, answer.text().await.unwrap())
    };

    let (status, kind, policy, rest, html) = fetch("/").await;
    assert_eq!(status, 200);
    assert_eq!(kind.as_deref(), Some("text/html; charset=utf-8"));
    assert_eq!(rest.0.as_deref(), Some("nosniff"));
    assert_eq!(rest.1.as_deref(), Some("no-cache"));
    // only its own files, only this interface, nothing inline, no frame
    let policy = policy.unwrap();
    for part in [
        "default-src 'none'",
        "script-src 'self'",
        "style-src 'self'",
        "connect-src 'self'",
        "frame-ancestors 'none'",
    ] {
        assert!(policy.contains(part), "{policy}");
    }
    assert!(!policy.contains("unsafe"), "{policy}");
    assert!(html.contains("<div id=\"app\">"), "{html}");
    // the policy would stop these; the page does not rely on it
    assert!(!html.contains("style="), "{html}");
    assert!(
        !html.contains("http://") && !html.contains("https://"),
        "{html}"
    );

    // every file the page names is served, as what it is
    let named = |attribute: &str| -> Vec<String> {
        let marker = format!("{attribute}=\"");
        let found = html.split(marker.as_str()).skip(1);
        let found = found.map(|rest| rest.split('"').next().unwrap());
        found
            .map(|path| path.trim_start_matches('.').to_owned())
            .collect()
    };
    let (scripts, links) = (named("src"), named("href"));
    assert_eq!(scripts, ["/app.js"]);
    assert_eq!(links, ["/favicon.svg", "/app.css"]);
    for (path, is) in [
        ("/app.js", "text/javascript; charset=utf-8"),
        ("/app.css", "text/css; charset=utf-8"),
        ("/favicon.svg", "image/svg+xml"),
        ("/lockup-dark.svg", "image/svg+xml"),
        ("/lockup-light.svg", "image/svg+xml"),
    ] {
        let (status, kind, policy, _, body) = fetch(path).await;
        assert_eq!((status, kind.as_deref()), (200, Some(is)), "{path}");
        assert!(policy.is_some(), "{path}");
        assert!(!body.is_empty(), "{path}");
    }
    // the script talks to this interface by relative paths alone
    let (_, _, _, _, script) = fetch("/app.js").await;
    assert!(script.contains("./api/state"));
    assert_eq!(fetch("/app.js.map").await.0, 404);
    assert_eq!(fetch("/../Cargo.toml").await.0, 404);

    // and it is guarded as the interface is: by another name, refused
    let port = serving.at().port();
    let other = client
        .get(&base)
        .header("host", format!("example.com:{port}"));
    assert_eq!(other.send().await.unwrap().status().as_u16(), 403);
}
