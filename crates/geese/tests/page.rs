//! A peer's own page: how it is connected there, what is typed there,
//! where it is kept, and who may do either.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a test fails by panicking"
)]

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use fastatp::authz::{MemoryWireGuard, WireGuardInterface};
use geese::connect::{Connections, Hello, USER, query};
use geese::page::{Accept, PageError, Secrets, Serving, is_page, is_secret_name, serve};

async fn did() -> String {
    let folder = tempfile::tempdir().unwrap();
    let host = geese::host::Host::open(folder.path(), MemoryWireGuard::new()).await;
    host.unwrap().did().to_owned()
}

async fn hello(endpoint: &str) -> Hello {
    Hello {
        did: did().await,
        wg_public_key: MemoryWireGuard::new().public_key().unwrap(),
        endpoint: Some(endpoint.to_owned()),
        serve_port: 2583,
        repo: did().await,
    }
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn a_secret_is_kept_for_its_owner_alone_and_only_under_a_name_asked_for() {
    let folder = tempfile::tempdir().unwrap();
    let secrets = Secrets::open(folder.path(), &names(&["API_KEY", "ORG"])).unwrap();
    assert_eq!(secrets.names(), ["API_KEY", "ORG"]);
    assert!(secrets.kept().unwrap().is_empty());
    assert_eq!(secrets.missing().unwrap(), ["API_KEY", "ORG"]);
    let mut changes = secrets.changes();
    assert!(!changes.has_changed().unwrap());

    secrets.set("API_KEY", "s3cret value\n").unwrap();
    assert!(changes.has_changed().unwrap());
    changes.borrow_and_update();
    // exactly what was typed
    assert_eq!(secrets.kept().unwrap()["API_KEY"], "s3cret value\n");
    assert_eq!(secrets.missing().unwrap(), ["ORG"]);
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&folder.path().join("secrets")), 0o700);
    assert_eq!(mode(&folder.path().join("secrets/API_KEY")), 0o600);

    // replaced, with nothing left beside it
    secrets.set("API_KEY", "another").unwrap();
    assert_eq!(secrets.kept().unwrap()["API_KEY"], "another");
    let files = std::fs::read_dir(folder.path().join("secrets")).unwrap();
    assert_eq!(files.count(), 1);
    assert!(changes.has_changed().unwrap());
    changes.borrow_and_update();

    // a name is a file's name: only one the config gave
    for name in ["OTHER", "../API_KEY", "", "API_KEY.new"] {
        let refused = secrets.set(name, "x").unwrap_err();
        assert!(matches!(refused, PageError::NotAsked(_)), "{refused}");
        assert!(matches!(secrets.forget(name), Err(PageError::NotAsked(_))));
    }
    assert!(!folder.path().join("API_KEY").exists());
    for (value, why) in [
        (String::new(), "it is empty"),
        ("a\0b".to_owned(), "zero byte"),
        ("k".repeat(16 * 1024 + 1), "longer than"),
    ] {
        let refused = secrets.set("ORG", &value).unwrap_err().to_string();
        assert!(refused.contains(why), "{refused}");
    }
    assert!(!changes.has_changed().unwrap());

    assert!(secrets.forget("API_KEY").unwrap());
    assert!(changes.has_changed().unwrap());
    assert!(!secrets.forget("API_KEY").unwrap());
    assert_eq!(secrets.missing().unwrap(), ["API_KEY", "ORG"]);

    // a link left under the scratch name is removed, never written through
    let target = folder.path().join("target");
    std::fs::write(&target, "untouched").unwrap();
    std::os::unix::fs::symlink(&target, folder.path().join("secrets/ORG.new")).unwrap();
    secrets.set("ORG", "typed").unwrap();
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "untouched");

    // what cannot be read or written is an error, never "nothing kept"
    std::fs::remove_file(folder.path().join("secrets/ORG")).unwrap();
    std::fs::create_dir(folder.path().join("secrets/ORG")).unwrap();
    assert!(matches!(secrets.kept(), Err(PageError::Disk { .. })));
    assert!(matches!(secrets.missing(), Err(PageError::Disk { .. })));
    assert!(matches!(secrets.forget("ORG"), Err(PageError::Disk { .. })));
    // and a write that fails leaves no key in a file beside its place
    assert!(matches!(
        secrets.set("ORG", "typed again"),
        Err(PageError::Disk { .. })
    ));
    assert!(!folder.path().join("secrets/ORG.new").exists());
    std::fs::create_dir(folder.path().join("secrets/API_KEY.new")).unwrap();
    assert!(matches!(
        secrets.set("API_KEY", "x"),
        Err(PageError::Disk { .. })
    ));
}

#[test]
fn a_secret_is_named_as_an_environment_variable_is() {
    for name in ["API_KEY", "_x", "a1", "Token"] {
        assert!(is_secret_name(name), "{name}");
    }
    for name in ["", "1A", "A-B", "A B", "A=B", "../x", "É"] {
        assert!(!is_secret_name(name), "{name}");
    }
    assert!(!is_secret_name(&"A".repeat(129)));

    // and nothing else is ever a secret's file: the name is refused
    // where the secrets are opened, whoever opens them
    let folder = tempfile::tempdir().unwrap();
    for name in ["../API_KEY", "a/b", "", "API_KEY.new"] {
        let refused = Secrets::open(folder.path(), &names(&["ORG", name])).unwrap_err();
        assert!(matches!(refused, PageError::Name(_)), "{refused}");
        assert!(refused.to_string().contains("cannot name a secret"));
    }
}

#[test]
fn only_a_page_on_this_machine_is_a_service_peers_page() {
    for link in [
        "http://127.0.0.1:8090/",
        "http://127.0.0.2:8090/",
        "http://[::1]:8090/",
    ] {
        assert!(is_page(link), "{link}");
    }
    for link in [
        "https://127.0.0.1:8090/",
        "http://127.0.0.1:8090",
        "http://127.0.0.1:8090/keep",
        "http://127.0.0.1:0/",
        "http://127.0.0.1/",
        "http://localhost:8090/",
        "http://192.0.2.1:8090/",
        "http://example.com/",
        "http://127.0.0.1:8090@example.com/",
        "http://example.com#127.0.0.1:8090/",
        "javascript:alert(1)",
        "",
    ] {
        assert!(!is_page(link), "{link}");
    }
}

struct Page {
    serving: Serving,
    secrets: Secrets,
    accept: Accept,
    client: reqwest::Client,
    _folder: tempfile::TempDir,
}

impl Page {
    async fn new() -> Page {
        let folder = tempfile::tempdir().unwrap();
        let secrets = Secrets::open(folder.path(), &names(&["API_KEY", "ORG"])).unwrap();
        let at = "127.0.0.1:0".parse().unwrap();
        let accept = Accept {
            connections: Connections::open(folder.path()),
            hello: hello("weather.example.com:51820").await,
        };
        let typed = Some(secrets.clone());
        let serving = serve("weather <b>", "service", accept.clone(), typed, at);
        let serving = serving.await.unwrap();
        // a redirect is followed by the browser, and looked at here
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        Page {
            serving,
            secrets,
            accept,
            client,
            _folder: folder,
        }
    }

    fn origin(&self) -> String {
        format!("http://{}", self.serving.at())
    }

    async fn get(&self, path: &str) -> (u16, reqwest::header::HeaderMap, String) {
        let answer = self.client.get(format!("{}{path}", self.origin()));
        let answer = answer.send().await.unwrap();
        let (status, headers) = (answer.status().as_u16(), answer.headers().clone());
        (status, headers, answer.text().await.unwrap())
    }

    /// Send a form as this page's own would be sent.
    async fn post(&self, path: &str, form: &str) -> (u16, String) {
        self.post_from(path, form, Some(&self.origin())).await
    }

    async fn post_from(&self, path: &str, form: &str, origin: Option<&str>) -> (u16, String) {
        let mut request = self
            .client
            .post(format!("{}{path}", self.origin()))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(form.to_owned());
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        let answer = request.send().await.unwrap();
        (answer.status().as_u16(), answer.text().await.unwrap())
    }
}

#[tokio::test]
async fn what_is_typed_is_kept_and_never_shown_again() {
    let page = Page::new().await;
    assert_eq!(page.serving.page(), format!("{}/", page.origin()));
    assert!(format!("{:?}", page.serving).contains("Serving"));

    let (status, headers, html) = page.get("/").await;
    assert_eq!(status, 200);
    let header = |name: &str| headers[name].to_str().unwrap().to_owned();
    assert_eq!(header("content-type"), "text/html; charset=utf-8");
    assert_eq!(header("cache-control"), "no-store");
    // a browser names this page as a form's origin only when the page
    // lets it: under `no-referrer` it would say `null` and be refused
    assert_eq!(header("referrer-policy"), "same-origin");
    // no script at all, its own style sheet, forms to itself only
    let policy = header("content-security-policy");
    assert!(policy.contains("default-src 'none'"), "{policy}");
    assert!(policy.contains("form-action 'self'"), "{policy}");
    assert!(!policy.contains("script"), "{policy}");
    assert!(!html.contains("<script"), "{html}");
    // the service's name is the operator's, and is shown as text
    assert!(html.contains("weather &lt;b&gt;"), "{html}");
    assert!(!html.contains("<b>"), "{html}");
    assert!(html.contains("an MCP server and not a peer"), "{html}");
    assert_eq!(html.matches("Nothing is kept yet.").count(), 2);
    assert_eq!(html.matches("type=\"password\"").count(), 2);

    let (status, headers, css) = page.get("/style.css").await;
    assert_eq!(status, 200);
    assert_eq!(headers["content-type"], "text/css; charset=utf-8");
    assert!(css.contains("--primary"));

    // typed, with the characters a form has to escape
    let (status, _) = page
        .post("/keep", "name=API_KEY&value=s3cret%2B%26+%C3%A9%3D")
        .await;
    assert_eq!(status, 303);
    assert_eq!(page.secrets.kept().unwrap()["API_KEY"], "s3cret+& é=");
    let (_, _, html) = page.get("/").await;
    assert!(!html.contains("s3cret"), "{html}");
    assert_eq!(html.matches("Kept in this container.").count(), 1);
    assert_eq!(html.matches("Forget it").count(), 1);

    let (status, _) = page.post("/forget", "name=API_KEY").await;
    assert_eq!(status, 303);
    assert!(page.secrets.kept().unwrap().is_empty());
    // forgetting what is not kept is no error
    assert_eq!(page.post("/forget", "name=API_KEY").await.0, 303);

    // what the page will not take, it says so and keeps nothing
    for (form, why) in [
        (
            "name=OTHER&value=x",
            "is not something this service asks for",
        ),
        ("name=API_KEY&value=", "it is empty"),
        ("name=API_KEY", "it is empty"),
        ("value=x", "is not something this service asks for"),
    ] {
        let (status, said) = page.post("/keep", form).await;
        assert_eq!(status, 400, "{form}");
        assert!(said.contains(why), "{form}: {said}");
    }
    let (status, said) = page.post("/forget", "name=%3Cscript%3E").await;
    assert_eq!(status, 400);
    assert!(
        said.contains("&lt;script&gt;") && !said.contains("<script>"),
        "{said}"
    );
    let long = format!("name=API_KEY&value={}", "k".repeat(70_000));
    assert_eq!(page.post("/keep", &long).await.0, 413);
    let json = page
        .client
        .post(format!("{}/keep", page.origin()))
        .header("origin", page.origin())
        .header("content-type", "application/json")
        .body("{}");
    assert_eq!(json.send().await.unwrap().status().as_u16(), 415);
    assert!(page.secrets.kept().unwrap().is_empty());
    assert_eq!(page.get("/secrets/API_KEY").await.0, 404);
}

#[tokio::test]
async fn only_this_page_on_this_machine_may_type() {
    let page = Page::new().await;
    let port = page.serving.at().port();
    let form = "name=API_KEY&value=x";

    // a form sent from another page, or from nowhere a browser names
    for origin in [Some("https://example.com"), Some("null"), None] {
        let (status, said) = page.post_from("/keep", form, origin).await;
        assert_eq!(status, 403, "{origin:?}");
        assert!(said.contains("own page"), "{said}");
        assert_eq!(page.post_from("/forget", form, origin).await.0, 403);
    }
    assert!(page.secrets.kept().unwrap().is_empty());
    // this machine by its other name
    let local = format!("http://localhost:{port}");
    let named = page
        .client
        .post(format!("{}/keep", page.origin()))
        .header("host", format!("localhost:{port}"))
        .header("origin", &local)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(form);
    assert_eq!(named.send().await.unwrap().status().as_u16(), 303);

    // the page answers to the address it gives out, whichever of this
    // machine's own it was told to listen on
    let aside = serve(
        "weather",
        "service",
        page.accept.clone(),
        Some(page.secrets.clone()),
        "127.0.0.2:0".parse().unwrap(),
    );
    let aside = aside.await.unwrap();
    assert!(is_page(&aside.page()));
    let shown = page.client.get(aside.page()).send().await.unwrap();
    assert_eq!(shown.status().as_u16(), 200);
    let typed = page
        .client
        .post(format!("{}keep", aside.page()))
        .header("origin", aside.page().trim_end_matches('/'))
        .header("content-type", "application/x-www-form-urlencoded")
        .body("name=ORG&value=y");
    assert_eq!(typed.send().await.unwrap().status().as_u16(), 303);

    // a name of someone else's pointed at this machine
    let other = page
        .client
        .get(page.origin())
        .header("host", format!("example.com:{port}"));
    let other = other.send().await.unwrap();
    assert_eq!(other.status().as_u16(), 403);
    assert!(other.text().await.unwrap().contains("another name"));

    // and it is served on loopback or not at all
    let accept = page.accept.clone();
    let away = "192.0.2.1:0".parse().unwrap();
    let refused = serve("weather", "service", accept.clone(), None, away).await;
    assert!(matches!(refused, Err(PageError::NotLoopback(_))));
    let taken = serve("weather", "service", accept, None, page.serving.at()).await;
    assert!(matches!(taken, Err(PageError::Listen { .. })));
}

#[tokio::test]
async fn secrets_that_cannot_be_read_are_said_to_be_that() {
    let page = Page::new().await;
    page.secrets.set("ORG", "x").unwrap();
    let file = page._folder.path().join("secrets/ORG");
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    let (status, _, said) = page.get("/").await;
    assert_eq!(status, 500);
    assert!(said.contains("cannot be used"), "{said}");
    assert_eq!(page.post("/forget", "name=ORG").await.0, 500);
}

/// What a dashboard sends a browser here with.
fn asking(user: &Hello, state: &str, back: &str) -> String {
    let fields = user.fields();
    let carried = fields.iter().map(|(name, value)| (*name, value.as_str()));
    query(carried.chain([("state", state), ("return", back)]))
}

#[tokio::test]
async fn a_peer_is_connected_by_the_button_on_its_own_page_and_by_nothing_else() {
    let page = Page::new().await;
    let kept = &page.accept.connections;
    let (_, _, html) = page.get("/").await;
    assert!(html.contains("Not connected"), "{html}");
    assert!(html.contains(&page.accept.hello.did), "{html}");

    let user = hello("me.example.com:51820").await;
    let back = "http://127.0.0.1:8080/connected";
    let sent = asking(&user, "abc123", back);

    // being sent here shows who asks, and keeps nothing
    let (status, headers, html) = page.get(&format!("/connect?{sent}")).await;
    assert_eq!(status, 200, "{html}");
    assert!(html.contains(&user.did), "{html}");
    assert!(html.contains("me.example.com:51820"), "{html}");
    assert!(html.contains("http://127.0.0.1:8080"), "{html}");
    assert!(html.contains("do not connect"), "{html}");
    let policy = headers["content-security-policy"].to_str().unwrap();
    // the button's answer goes back to the dashboard, and nowhere else
    assert!(
        policy.contains("form-action 'self' http://127.0.0.1:8080;"),
        "{policy}"
    );
    assert_eq!(kept.get(USER).unwrap(), None);

    // the button is this page's own: no other page can press it
    for origin in [None, Some("http://127.0.0.1:8080"), Some("null")] {
        let (status, said) = page.post_from("/connect", &sent, origin).await;
        assert_eq!(status, 403, "{origin:?}");
        assert!(said.contains("own page"), "{said}");
    }
    assert_eq!(kept.get(USER).unwrap(), None);

    // pressed, the peer is kept and the browser goes back with this
    // peer's hello and the state it came with
    let pressed = page
        .client
        .post(format!("{}/connect", page.origin()))
        .header("origin", page.origin())
        .header("content-type", "application/x-www-form-urlencoded")
        .body(sent.clone());
    let pressed = pressed.send().await.unwrap();
    assert_eq!(pressed.status().as_u16(), 303);
    let there = pressed.headers()["location"].to_str().unwrap().to_owned();
    let own = page.accept.hello.fields();
    let own = own.iter().map(|(name, value)| (*name, value.as_str()));
    let carried = query(own.chain([("state", "abc123")]));
    assert_eq!(there, format!("{back}?{carried}"));
    assert_eq!(kept.get(USER).unwrap(), Some(user.clone()));
    let (_, _, html) = page.get("/").await;
    assert!(html.contains("<h2>Connected</h2>"), "{html}");
    assert!(html.contains(&user.did), "{html}");

    // the same peer may come again; another is refused until this one
    // is disconnected here
    assert_eq!(page.post("/connect", &sent).await.0, 303);
    let other = hello("other.example.com:51820").await;
    let (status, said) = page.post("/connect", &asking(&other, "s", back)).await;
    assert_eq!(status, 409, "{said}");
    assert!(said.contains("connected already"), "{said}");
    assert_eq!(kept.get(USER).unwrap(), Some(user.clone()));

    assert_eq!(page.post_from("/disconnect", "", None).await.0, 403);
    assert_eq!(page.post("/disconnect", "").await.0, 303);
    assert_eq!(kept.get(USER).unwrap(), None);
    assert_eq!(page.post("/disconnect", "").await.0, 303);
    let (status, _) = page.post("/connect", &asking(&other, "s", back)).await;
    assert_eq!(status, 303);
    assert_eq!(kept.get(USER).unwrap(), Some(other));
}

#[tokio::test]
async fn a_page_connects_only_a_whole_hello_that_goes_back_to_this_machine() {
    let page = Page::new().await;
    let user = hello("me.example.com:51820").await;
    let back = "http://127.0.0.1:8080/connected";
    let broken = Hello {
        serve_port: 0,
        ..user.clone()
    };
    for (sent, why) in [
        (asking(&broken, "abc", back), "port 0"),
        (asking(&user, "", back), "no state"),
        (asking(&user, "a b", back), "no state"),
        (
            asking(&user, "abc", "http://example.com/connected"),
            "not a dashboard on this machine",
        ),
        (
            asking(&user, "abc", "http://127.0.0.1:8080/elsewhere"),
            "not a dashboard on this machine",
        ),
        ("did=x".to_owned(), "it has no"),
    ] {
        let (status, _, said) = page.get(&format!("/connect?{sent}")).await;
        assert_eq!(status, 400, "{sent}: {said}");
        assert!(said.contains(why), "{sent}: {said}");
        let (status, said) = page.post("/connect", &sent).await;
        assert_eq!(status, 400, "{sent}: {said}");
    }
    assert_eq!(page.post("/connect", "%").await.0, 400);
    assert_eq!(page.accept.connections.get(USER).unwrap(), None);

    // an address no tunnel could be told is no hello, and is said as text
    let sly = Hello {
        endpoint: Some("<script>x</script>:1".to_owned()),
        ..user
    };
    let (status, _, html) = page
        .get(&format!("/connect?{}", asking(&sly, "abc", back)))
        .await;
    assert_eq!(status, 400);
    assert!(html.contains("not host:port"), "{html}");
    assert!(!html.contains("<script>"), "{html}");

    // a peer with no address to be sent to is asked about as one
    let waits = Hello {
        endpoint: None,
        ..sly
    };
    let (status, _, html) = page
        .get(&format!("/connect?{}", asking(&waits, "abc", back)))
        .await;
    assert_eq!(status, 200, "{html}");
    assert!(html.contains("it sends first"), "{html}");

    // what is kept and cannot be read is said to be that
    let file = page._folder.path().join("connected");
    std::fs::create_dir_all(file.join("user.json")).unwrap();
    let (status, _, said) = page.get("/").await;
    assert_eq!(status, 500, "{said}");
    assert_eq!(page.post("/disconnect", "").await.0, 500);
}

#[tokio::test]
async fn a_page_with_nothing_to_type_keeps_nothing_typed() {
    let folder = tempfile::tempdir().unwrap();
    let accept = Accept {
        connections: Connections::open(folder.path()),
        hello: hello("model.example.com:51820").await,
    };
    let at = "127.0.0.1:0".parse().unwrap();
    let serving = serve("thinker", "model", accept, None, at).await.unwrap();
    let client = reqwest::Client::new();
    let html = client.get(serving.page()).send().await.unwrap();
    let html = html.text().await.unwrap();
    assert!(html.contains("this model"), "{html}");
    assert!(!html.contains("What its server needs"), "{html}");
    for path in ["keep", "forget"] {
        let typed = client
            .post(format!("{}{path}", serving.page()))
            .header("origin", serving.page().trim_end_matches('/'))
            .header("content-type", "application/x-www-form-urlencoded")
            .body("name=API_KEY&value=x");
        assert_eq!(typed.send().await.unwrap().status().as_u16(), 400);
    }
    assert!(!folder.path().join("secrets").exists());
}
