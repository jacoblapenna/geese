//! A peer's own page: where a model peer or a service peer is
//! connected, and where a credential its MCP server needs is typed.
//!
//! A model peer and a service peer each stand in for something that
//! would, in time, run a peer of its own somewhere else. So each is
//! met the way a service on the internet is: on a page it serves
//! itself. Two things happen there.
//!
//! **It is connected.** The user's dashboard sends the browser here
//! with the user's peer's hello ([`connect`](crate::connect)). The page
//! shows who is asking and waits for a button. Pressed, this peer keeps
//! that hello and sends the browser back with its own. From then on the
//! two read the one repo each keeps for the other, and this peer knows
//! of no other peer. The page also disconnects: this peer forgets the
//! user's peer and nobody reads its repo.
//!
//! **A credential is typed**, when the peer is a service whose MCP
//! server needs one. This part exists because the service is an MCP
//! server and not a peer. Between Geese's peers nothing is ever logged
//! in to: each has a key, and a signed record says what it may do. An
//! MCP server that wants an API key or a token has no part in that, so
//! something has to be given the secret. The rule is that it is typed
//! into the one container that keeps it:
//!
//! - The page is served by the peer itself, on a loopback address the
//!   operator names, and by nothing else. The dashboard links to it and
//!   never sees what is typed.
//! - What is typed is written to a file in the service peer's state
//!   folder, for its owner alone, and handed to the MCP server in its
//!   environment. That is the one wire it crosses.
//! - Geese writes it in no record, so no other peer and no archive is
//!   given it by Geese. The page itself never shows it again: only
//!   whether one is kept. What the MCP server does with it is the
//!   server's: one that sends its key back as a tool's result has put
//!   it in that result, which is a record like any other.
//!
//! The page is plain HTML with no script. Like the dashboard, it
//! refuses a request that names another host, and one that changes
//! anything unless it comes from the page itself, because loopback is
//! every page open in the browser. Being sent here to connect changes
//! nothing: only the button on this page does.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::net::SocketAddr;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::extract::{DefaultBodyLimit, Form, Query, Request, State};
use axum::http::{Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Router, extract::rejection::FormRejection};
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::connect::{self, ConnectError, Connections, Hello, USER};
use crate::identity;

/// The folder, in a service peer's state folder, that holds what was
/// typed on its page.
const SECRETS: &str = "secrets";

/// The most one secret may be, in bytes: a long token, and no more.
const SECRET_MAX: usize = 16 * 1024;

/// The most a request to the page may carry.
const BODY_MAX: usize = 64 * 1024;

/// Why a secret could not be kept, or the page could not be served.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum PageError {
    /// The address is not a loopback one.
    #[error(
        "{0} is not a loopback address: what is typed on a service peer's page is a secret, \
         and the page is served to this machine only"
    )]
    NotLoopback(SocketAddr),
    /// The address could not be listened on.
    #[error("cannot listen on {at}: {source}")]
    Listen {
        /// The address asked for.
        at: SocketAddr,
        /// What went wrong.
        source: std::io::Error,
    },
    /// The secrets folder could not be read or written.
    #[error("{path} cannot be used: {source}")]
    Disk {
        /// The file or folder.
        path: PathBuf,
        /// What the file system said.
        source: std::io::Error,
    },
    /// The name cannot name an environment variable, so it cannot name
    /// a secret's file either.
    #[error(
        "{0:?} cannot name a secret: letters, digits and underscores, not starting with a digit"
    )]
    Name(String),
    /// The name is not one this service peer's config asks for.
    #[error("{0:?} is not something this service asks for")]
    NotAsked(String),
    /// What was typed cannot be handed to a program in its environment.
    #[error("that cannot be kept: {0}")]
    Value(&'static str),
    /// The peer asking to connect could not be kept, or the one kept
    /// could not be read.
    #[error(transparent)]
    Connect(#[from] ConnectError),
}

/// Whether `name` can name an environment variable a secret is handed
/// over in: letters, digits and underscores, not starting with a digit.
#[must_use]
pub fn is_secret_name(name: &str) -> bool {
    let first = name.chars().next();
    first.is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.len() <= 128
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// What was typed on a service peer's page, kept in its state folder.
///
/// Each secret is a file named for the environment variable the MCP
/// server reads it from, readable by its owner alone.
#[derive(Debug, Clone)]
pub struct Secrets {
    folder: PathBuf,
    names: Arc<Vec<String>>,
    changed: watch::Sender<u64>,
    // held while a secret is kept or forgotten, so one never undoes
    // the other half way
    writing: Arc<Mutex<()>>,
}

/// A secret's file being written beside its place. Removed when
/// dropped, so a write that fails, or is cut short, leaves no key in a
/// file nothing reads.
struct Beside(PathBuf);

impl Drop for Beside {
    fn drop(&mut self) {
        // gone already once it is moved into place
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Secrets {
    /// The secrets named `names`, kept under the state folder `state`.
    ///
    /// # Errors
    ///
    /// When a name is not one [`is_secret_name`] takes: each becomes a
    /// file's name in the secrets folder, so none may be a path.
    pub fn open(state: &Path, names: &[String]) -> Result<Secrets, PageError> {
        if let Some(wrong) = names.iter().find(|name| !is_secret_name(name)) {
            return Err(PageError::Name(wrong.chars().take(128).collect()));
        }
        Ok(Secrets {
            folder: state.join(SECRETS),
            names: Arc::new(names.to_vec()),
            changed: watch::Sender::new(0),
            writing: Arc::new(Mutex::new(())),
        })
    }

    fn writing(&self) -> std::sync::MutexGuard<'_, ()> {
        // nothing is held in the lock, so one a panic poisoned is as
        // good as new
        self.writing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The names this service asks for, in the config's order.
    #[must_use]
    pub fn names(&self) -> &[String] {
        &self.names
    }

    fn disk(&self, name: &str) -> impl Fn(std::io::Error) -> PageError {
        let path = self.folder.join(name);
        move |source| PageError::Disk {
            path: path.clone(),
            source,
        }
    }

    fn asked(&self, name: &str) -> Result<(), PageError> {
        // the name becomes a file's name: only one the config gave
        if self.names.iter().any(|asked| asked == name) {
            Ok(())
        } else {
            Err(PageError::NotAsked(name.chars().take(128).collect()))
        }
    }

    /// Every secret kept, by name: what the MCP server is given in its
    /// environment.
    ///
    /// # Errors
    ///
    /// When a file that is there cannot be read.
    pub fn kept(&self) -> Result<BTreeMap<String, String>, PageError> {
        let mut kept = BTreeMap::new();
        for name in self.names.iter() {
            match std::fs::read_to_string(self.folder.join(name)) {
                Ok(value) => {
                    kept.insert(name.clone(), value);
                }
                Err(none) if none.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => return Err(self.disk(name)(source)),
            }
        }
        Ok(kept)
    }

    /// The names asked for that nothing is kept under.
    ///
    /// # Errors
    ///
    /// As [`kept`](Self::kept).
    pub fn missing(&self) -> Result<Vec<String>, PageError> {
        let kept = self.kept()?;
        let missing = self.names.iter().filter(|name| !kept.contains_key(*name));
        Ok(missing.cloned().collect())
    }

    /// Keep `value` under `name`, in place of what was kept before.
    ///
    /// # Errors
    ///
    /// When the name is not one the config asks for, the value is empty,
    /// too long or holds a byte an environment cannot carry, or the
    /// file cannot be written.
    pub fn set(&self, name: &str, value: &str) -> Result<(), PageError> {
        self.asked(name)?;
        if value.is_empty() {
            return Err(PageError::Value("it is empty"));
        }
        if value.len() > SECRET_MAX {
            return Err(PageError::Value("it is longer than a key or a token is"));
        }
        if value.contains('\0') {
            return Err(PageError::Value(
                "it holds a zero byte, which no program's environment can carry",
            ));
        }
        let disk = self.disk(name);
        let _writing = self.writing();
        identity::create_private(&self.folder).map_err(&disk)?;
        // beside its place and then moved in, and made new at 0600: the
        // secret is never in a file another user could read, and a
        // write cut short never leaves half a key
        let path = self.folder.join(name);
        let beside = Beside(self.folder.join(format!("{name}.new")));
        match std::fs::remove_file(&beside.0) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(disk(error));
            }
            _ => {}
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&beside.0)
            .map_err(&disk)?;
        file.write_all(value.as_bytes()).map_err(&disk)?;
        file.sync_all().map_err(&disk)?;
        std::fs::rename(&beside.0, &path).map_err(&disk)?;
        self.changed.send_modify(|count| *count += 1);
        Ok(())
    }

    /// Forget what is kept under `name`. Answers whether anything was.
    ///
    /// # Errors
    ///
    /// When the name is not one the config asks for, or the file cannot
    /// be removed.
    pub fn forget(&self, name: &str) -> Result<bool, PageError> {
        self.asked(name)?;
        let _writing = self.writing();
        // and what a write that was killed half way left beside it
        let _ = std::fs::remove_file(self.folder.join(format!("{name}.new")));
        match std::fs::remove_file(self.folder.join(name)) {
            Ok(()) => {
                self.changed.send_modify(|count| *count += 1);
                Ok(true)
            }
            Err(none) if none.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(source) => Err(self.disk(name)(source)),
        }
    }

    /// Told each time a secret is kept or forgotten: the MCP server is
    /// started again with what is kept then.
    #[must_use]
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }
}

/// Whether `link` is the address of a peer's own page as
/// [`Serving::page`] gives it: plain HTTP, a loopback address and a
/// port, and nothing more.
///
/// A service peer says where its page is in a record, and the dashboard
/// shows that as a link to a page a secret is typed on. One that names
/// anywhere else is not shown. The user's config file says where each
/// page is too, and is held to the same.
#[must_use]
pub fn is_page(link: &str) -> bool {
    let at = link
        .strip_prefix("http://")
        .and_then(|at| at.strip_suffix('/'));
    let at = at.and_then(|at| at.parse::<SocketAddr>().ok());
    at.is_some_and(|at| at.ip().is_loopback() && at.port() != 0)
}

/// A peer's own page being served. Dropping it stops the listener.
#[derive(Debug)]
pub struct Serving {
    at: SocketAddr,
    task: JoinHandle<()>,
}

impl Serving {
    /// The address listened on.
    #[must_use]
    pub fn at(&self) -> SocketAddr {
        self.at
    }

    /// The page's address, as a browser on this machine opens it.
    #[must_use]
    pub fn page(&self) -> String {
        format!("http://{}/", self.at)
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// What a page connects: where the user's peer is kept once it is,
/// and the hello handed back to it.
#[derive(Debug, Clone)]
pub struct Accept {
    /// What this peer was handed. The user's peer is kept under
    /// [`USER`].
    pub connections: Connections,
    /// This peer's own hello, with the repo it keeps for the user's
    /// peer.
    pub hello: Hello,
}

#[derive(Clone)]
struct Page {
    name: Arc<str>,
    role: &'static str,
    accept: Accept,
    secrets: Option<Secrets>,
    hosts: Arc<[String]>,
}

/// Serve the page of the peer named `name`, a `role` (`model` or
/// `service`), on `at`. With `secrets` it is also where each of them is
/// typed.
///
/// # Errors
///
/// When the address is not a loopback one, or cannot be listened on.
pub async fn serve(
    name: &str,
    role: &'static str,
    accept: Accept,
    secrets: Option<Secrets>,
    at: SocketAddr,
) -> Result<Serving, PageError> {
    if !at.ip().is_loopback() {
        return Err(PageError::NotLoopback(at));
    }
    let listen = |source| PageError::Listen { at, source };
    let listener = TcpListener::bind(at).await.map_err(listen)?;
    let at = listener.local_addr().map_err(listen)?;
    let port = at.port();
    let page = Page {
        name: name.into(),
        role,
        accept,
        secrets,
        // the address listened on first: every address from 127.0.0.1
        // to 127.255.255.254 is this machine, and the page has to
        // answer to the one it gives out as its own
        hosts: Arc::from([
            at.to_string(),
            format!("127.0.0.1:{port}"),
            format!("localhost:{port}"),
            format!("[::1]:{port}"),
        ]),
    };
    let router = Router::new()
        .route("/", get(show))
        .route("/style.css", get(style))
        .route("/connect", get(asked_to_connect).post(connect_it))
        .route("/disconnect", post(disconnect))
        .route("/keep", post(keep))
        .route("/forget", post(forget))
        .layer(DefaultBodyLimit::max(BODY_MAX))
        .layer(middleware::from_fn_with_state(page.clone(), guard))
        .with_state(page);
    let task = tokio::spawn(async move {
        // it ends when the task is aborted
        let _ = axum::serve(listener, router).await;
    });
    Ok(Serving { at, task })
}

/// What the page may do, enforced by the browser: its own style sheet,
/// a form sent to itself, and nothing else. No script at all.
pub(crate) const POLICY: &str = "default-src 'none'; style-src 'self'; form-action 'self'; base-uri 'none'; \
                      frame-ancestors 'none'";

fn html(status: StatusCode, body: String) -> Response {
    html_under(status, POLICY, body)
}

/// A page sent with `policy` as what the browser lets it do.
pub(crate) fn html_under(status: StatusCode, policy: &str, body: String) -> Response {
    let headers = [
        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
        (header::CONTENT_SECURITY_POLICY, policy),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        // to itself only. Never `no-referrer`: under that a browser
        // sends a form's Origin as `null`, and the guard here, which
        // takes a form only from this page, would refuse the page's own
        (header::REFERRER_POLICY, "same-origin"),
        (header::CACHE_CONTROL, "no-store"),
    ];
    (status, headers, body).into_response()
}

/// Text as it is safe inside HTML, in an element or an attribute.
pub(crate) fn escaped(text: &str) -> String {
    let mut safe = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => safe.push_str("&amp;"),
            '<' => safe.push_str("&lt;"),
            '>' => safe.push_str("&gt;"),
            '"' => safe.push_str("&quot;"),
            '\'' => safe.push_str("&#39;"),
            c => safe.push(c),
        }
    }
    safe
}

fn refused(status: StatusCode, why: &str) -> Response {
    let body = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Refused</title>\
         <link rel=\"stylesheet\" href=\"/style.css\"></head><body><main><h1>Refused</h1>\
         <p class=\"trouble\">{}</p><p><a href=\"/\">Back</a></p></main></body></html>",
        escaped(why)
    );
    html(status, body)
}

/// Refuse a request that names another host, and one that changes
/// anything unless it comes from this page.
async fn guard(State(page): State<Page>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let text = |name: header::HeaderName| headers.get(name).and_then(|value| value.to_str().ok());
    let host = text(header::HOST).unwrap_or_default();
    if !page.hosts.iter().any(|ours| ours == host) {
        let why = "this is the page of one machine's peer, asked for by another name";
        return refused(StatusCode::FORBIDDEN, why);
    }
    // a form is something any page can send here, so one that changes
    // a secret has to say it comes from this page. A browser always
    // says where a POST comes from
    if request.method() != Method::GET {
        let origin = text(header::ORIGIN);
        let ours = origin.is_some_and(|origin| {
            let mut hosts = page.hosts.iter();
            hosts.any(|host| origin == format!("http://{host}"))
        });
        if !ours {
            let why = "this request does not come from this peer's own page";
            return refused(StatusCode::FORBIDDEN, why);
        }
    }
    next.run(request).await
}

pub(crate) async fn style() -> Response {
    let headers = [
        (header::CONTENT_TYPE, "text/css; charset=utf-8"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::CACHE_CONTROL, "no-cache"),
    ];
    (headers, include_str!("page.css")).into_response()
}

/// The top of every page here, up to and with the opening of `main`.
fn top(title: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <meta name=\"color-scheme\" content=\"dark light\"><title>{title}</title>\
         <link rel=\"stylesheet\" href=\"/style.css\"></head><body><main>"
    )
}

/// Where the peer of `hello` is sent to, as a sentence without its stop.
fn sent_to(hello: &Hello) -> String {
    match &hello.endpoint {
        Some(at) => format!("It is sent to at <code>{}</code>", escaped(at)),
        None => "It gives no address to be sent to: it sends first, and is answered where \
                 that came from"
            .to_owned(),
    }
}

/// The part of the page that says who this peer is connected to.
fn connection(page: &Page) -> Result<String, PageError> {
    let role = page.role;
    let own = escaped(&page.accept.hello.did);
    let Some(user) = page.accept.connections.get(USER)? else {
        return Ok(format!(
            "<section><h2>Not connected</h2><p class=\"missing\">Nobody reads this {role} \
             yet.</p><p>Connecting starts from your own Geese: open its dashboard and press \
             Connect next to this {role}. It sends you here, and this page asks you before \
             anything is connected.</p><p>This {role} is <code>{own}</code>.</p></section>"
        ));
    };
    Ok(format!(
        "<section><h2>Connected</h2><p class=\"kept\">This {role} answers to one peer: \
         <code>{}</code>. {}.</p><p>That peer reads the one \
         repo this {role} keeps for it, and this {role} reads the one repo that peer keeps \
         for it. It knows of no other peer.</p><p>This {role} is <code>{own}</code>.</p>\
         <p class=\"note\">Disconnect is this {role}'s side only: it forgets that peer, \
         stops reading it and lets nobody read this {role}. That peer goes on naming this \
         {role} until its own config file no longer does, and can ask to connect again.</p>\
         <form method=\"post\" action=\"/disconnect\"><button class=\"quiet\">Disconnect\
         </button></form></section>",
        escaped(&user.did),
        sent_to(&user),
    ))
}

/// The part of the page where what the MCP server needs is typed.
fn typed(name: &str, secrets: &Secrets) -> Result<String, PageError> {
    let kept = secrets.kept()?;
    let mut rows = format!(
        "<section><h2>What its server needs</h2><p>What you type here is kept in the folder \
         of the service peer <strong>{name}</strong> and handed to its MCP server. Geese sends \
         it nowhere else and writes it in no record: no other peer, the dashboard and the \
         model included, is given it. What the server does with it is the server's own \
         doing.</p><p class=\"note\">This part exists because the service is an MCP server \
         and not a peer. A service that was itself a peer would need no key typed anywhere.\
         </p></section>"
    );
    for name in secrets.names() {
        let name = escaped(name);
        let (state, class, verb, forget) = if kept.contains_key(name.as_str()) {
            (
                "Kept in this container. It is not shown again.",
                "kept",
                "Replace",
                format!(
                    "<form method=\"post\" action=\"/forget\"><input type=\"hidden\" \
                     name=\"name\" value=\"{name}\"><button class=\"quiet\">Forget it</button>\
                     </form>"
                ),
            )
        } else {
            ("Nothing is kept yet.", "missing", "Keep", String::new())
        };
        rows.push_str(&format!(
            "<section><h2><code>{name}</code></h2><p class=\"{class}\">{state}</p>\
             <form method=\"post\" action=\"/keep\" autocomplete=\"off\">\
             <input type=\"hidden\" name=\"name\" value=\"{name}\">\
             <label for=\"value-{name}\">Type or paste it</label>\
             <input id=\"value-{name}\" name=\"value\" type=\"password\" required \
             autocomplete=\"off\" spellcheck=\"false\"><button>{verb}</button></form>{forget}\
             </section>"
        ));
    }
    Ok(rows)
}

fn failed(error: &PageError) -> Response {
    let status = match error {
        PageError::Disk { .. } | PageError::Connect(ConnectError::Disk { .. }) => {
            StatusCode::INTERNAL_SERVER_ERROR
        }
        PageError::Connect(ConnectError::Changed { .. }) => StatusCode::CONFLICT,
        _ => StatusCode::BAD_REQUEST,
    };
    refused(status, &error.to_string())
}

async fn show(State(page): State<Page>) -> Response {
    let name = escaped(&page.name);
    let role = page.role;
    let connection = match connection(&page) {
        Ok(connection) => connection,
        Err(error) => return failed(&error),
    };
    let typed = match page.secrets.as_ref().map(|secrets| typed(&name, secrets)) {
        Some(Ok(typed)) => typed,
        Some(Err(error)) => return failed(&error),
        None => String::new(),
    };
    let body = format!(
        "{}<h1>{name}</h1><p>This page is served by the {role} peer <strong>{name}</strong> \
         itself, to this machine only.</p>{connection}{typed}</main></body></html>",
        top(&format!("{name}: this {role}'s own page")),
    );
    html(StatusCode::OK, body)
}

/// What a browser sent here to connect carries: the asking peer's
/// hello, the state its peer made for this one connection, and where
/// to go back to.
struct Asking {
    hello: Hello,
    state: String,
    back: String,
    origin: String,
}

impl Asking {
    fn read(fields: &BTreeMap<String, String>) -> Result<Asking, PageError> {
        let hello = Hello::from_fields(fields)?;
        let not = |why: &str| PageError::Connect(ConnectError::NotAHello(why.to_owned()));
        let state = field(fields, "state");
        if !connect::is_state(state) {
            return Err(not("it carries no state to come back with"));
        }
        let back = field(fields, "return");
        let Some(origin) = connect::back_origin(back) else {
            let why = "where it asks to come back to is not a dashboard on this machine";
            return Err(not(why));
        };
        Ok(Asking {
            hello,
            state: state.to_owned(),
            back: back.to_owned(),
            origin: origin.to_owned(),
        })
    }
}

/// Sent here by a dashboard: show who is asking, and wait for the
/// button. Nothing is kept yet.
async fn asked_to_connect(
    State(page): State<Page>,
    Query(fields): Query<BTreeMap<String, String>>,
) -> Response {
    let asking = match Asking::read(&fields) {
        Ok(asking) => asking,
        Err(error) => return failed(&error),
    };
    let name = escaped(&page.name);
    let role = page.role;
    let mut hidden = String::new();
    let carried = asking.hello.fields().into_iter().chain([
        ("state", asking.state.clone()),
        ("return", asking.back.clone()),
    ]);
    for (field, value) in carried {
        hidden.push_str(&format!(
            "<input type=\"hidden\" name=\"{field}\" value=\"{}\">",
            escaped(&value)
        ));
    }
    let body = format!(
        "{}<h1>{name}</h1><section><h2>A Geese peer asks to connect</h2>\
         <p><code>{}</code></p><p>{}. You came from \
         <code>{}</code>.</p><p>Check that DID against the one your own Geese shows on its \
         Connect page. If they differ, this did not come from your Geese: do not connect.</p>\
         <p>Connected, that peer reads the one repo this {role} keeps for it, and this {role} \
         reads the one repo that peer keeps for it. This {role} is told of no other peer, and \
         no other peer is told of this one.</p>\
         <form method=\"post\" action=\"/connect\">{hidden}<button>Connect</button></form>\
         <p><a href=\"/\">No, do not connect</a></p></section></main></body></html>",
        top(&format!("{name}: connect")),
        escaped(&asking.hello.did),
        sent_to(&asking.hello),
        escaped(&asking.origin),
    );
    // the button's answer sends the browser back to the dashboard, and
    // a browser holds a form to this policy through every redirect
    let policy = POLICY.replace(
        "form-action 'self'",
        &format!("form-action 'self' {}", asking.origin),
    );
    html_under(StatusCode::OK, &policy, body)
}

/// The button: keep the asking peer, and send the browser back with
/// this peer's own hello and the state it came with.
async fn connect_it(State(page): State<Page>, fields: Fields) -> Response {
    let Ok(Form(form)) = fields else {
        return refused(StatusCode::BAD_REQUEST, "that was not this page's form");
    };
    let asking = match Asking::read(&form) {
        Ok(asking) => asking,
        Err(error) => return failed(&error),
    };
    if let Err(error) = page.accept.connections.keep(USER, &asking.hello) {
        return failed(&error.into());
    }
    let own = page.accept.hello.fields();
    let carried = own.iter().map(|(field, value)| (*field, value.as_str()));
    let carried = carried.chain([("state", asking.state.as_str())]);
    let back = format!("{}?{}", asking.back, connect::query(carried));
    Redirect::to(&back).into_response()
}

async fn disconnect(State(page): State<Page>) -> Response {
    match page.accept.connections.forget(USER) {
        Ok(_) => Redirect::to("/").into_response(),
        Err(error) => failed(&error.into()),
    }
}

/// A form's fields, or why it could not be read.
type Fields = Result<Form<BTreeMap<String, String>>, FormRejection>;

fn field<'a>(form: &'a BTreeMap<String, String>, name: &str) -> &'a str {
    form.get(name).map_or("", String::as_str)
}

fn changed(done: Result<(), PageError>) -> Response {
    match done {
        // back to the page, which shows how things stand now
        Ok(()) => Redirect::to("/").into_response(),
        Err(error) => failed(&error),
    }
}

/// A page with no secrets has no form that keeps one.
fn secrets(page: &Page) -> Result<&Secrets, PageError> {
    let none = || PageError::NotAsked("anything typed".to_owned());
    page.secrets.as_ref().ok_or_else(none)
}

async fn keep(State(page): State<Page>, fields: Fields) -> Response {
    match fields {
        Ok(Form(form)) => changed(
            secrets(&page)
                .and_then(|secrets| secrets.set(field(&form, "name"), field(&form, "value"))),
        ),
        Err(unread) => refused(unread.status(), "that was not this page's form"),
    }
}

async fn forget(State(page): State<Page>, fields: Fields) -> Response {
    match fields {
        Ok(Form(form)) => changed(
            secrets(&page)
                .and_then(|secrets| secrets.forget(field(&form, "name")))
                .map(|_| ()),
        ),
        Err(unread) => refused(unread.status(), "that was not this page's form"),
    }
}
