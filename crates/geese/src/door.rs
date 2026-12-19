//! The user's peer's front door: where the model and each service are
//! connected, on the address the dashboard is served at.
//!
//! The user's peer starts knowing no other peer. Its config file names
//! a model and services and says where each one's own page is, and
//! that is all. This is where each is connected, the way a person
//! signs up to a service:
//!
//! 1. `/connect` lists the model and each service, and says whether it
//!    is connected.
//! 2. `/connect/<name>` sends the browser to that peer's own page, with
//!    this peer's hello ([`Hello`]), a state made for this one
//!    connection, and where to come back to.
//! 3. That page asks, and sends the browser back to `/connected` with
//!    its own hello and the same state. The hello is kept only if the
//!    state was given out here, for that name, and has not come back
//!    before.
//!
//! Nothing here is a secret, and nothing here is signed: a hello is
//! what a peer tells anyone it works with. What it lets a peer do is
//! read the one repo this peer keeps for it. What a service may be
//! asked to do is another matter, signed in the main repo
//! ([`gate`](crate::gate)).
//!
//! Until the model and every service are connected there is nothing
//! for a dashboard to show, so every other address answers by sending
//! the browser to `/connect`. Once they are, the peer opens the door
//! ([`Serving::open`]) and the same listener serves the dashboard.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};

use axum::Router;
use axum::extract::{Path, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tower::ServiceExt as _;

use crate::connect::{self, BACK, Connections, Hello, States};
use crate::dashboard::{Dashboard, DashboardError};
use crate::page::{POLICY, escaped, html_under};

/// One peer the user's peer connects: the model, or a service.
#[derive(Debug, Clone)]
pub struct Seat {
    /// The name the user's config file gives it.
    pub name: String,
    /// `model` or `service`.
    pub role: &'static str,
    /// Where its own page is.
    pub page: String,
    /// The hello it is handed: this peer's, with the one repo kept for
    /// it.
    pub hello: Hello,
}

/// What the front door is served from.
#[derive(Debug, Clone)]
pub struct Door {
    /// The user's peer's name.
    pub name: String,
    /// The user's peer's DID.
    pub did: String,
    /// The model and each service.
    pub seats: Vec<Seat>,
    /// What this peer was handed, by the names in `seats`.
    pub connections: Connections,
}

#[derive(Clone)]
struct Front {
    door: Arc<Door>,
    states: States,
    hosts: Arc<[String; 4]>,
    dashboard: Arc<OnceLock<Router>>,
}

/// The front door being served. Dropping it stops the listener.
#[derive(Debug)]
pub struct Serving {
    at: SocketAddr,
    task: JoinHandle<()>,
    dashboard: Arc<OnceLock<Router>>,
}

impl Serving {
    /// The address listened on: the one asked for, with the port the
    /// system chose when port 0 was asked for.
    #[must_use]
    pub fn at(&self) -> SocketAddr {
        self.at
    }

    /// Serve `dashboard` at this address from now on. `/connect` stays
    /// where it was. Opening a door a second time changes nothing.
    pub fn open(&self, dashboard: Dashboard) {
        let _ = self.dashboard.set(dashboard.router(self.at));
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Serve the front door on `at`, a loopback address.
///
/// # Errors
///
/// When the address is not a loopback one, or cannot be listened on.
pub async fn serve(door: Door, at: SocketAddr) -> Result<Serving, DashboardError> {
    if !at.ip().is_loopback() {
        return Err(DashboardError::NotLoopback(at));
    }
    let listen = |source| DashboardError::Listen { at, source };
    let listener = TcpListener::bind(at).await.map_err(listen)?;
    let at = listener.local_addr().map_err(listen)?;
    let port = at.port();
    let dashboard = Arc::new(OnceLock::new());
    let front = Front {
        door: Arc::new(door),
        states: States::default(),
        // the address listened on first: every address from 127.0.0.1
        // to 127.255.255.254 is this machine, and the door has to
        // answer to the one it was told to listen on
        hosts: Arc::new([
            at.to_string(),
            format!("127.0.0.1:{port}"),
            format!("localhost:{port}"),
            format!("[::1]:{port}"),
        ]),
        dashboard: dashboard.clone(),
    };
    let router = Router::new()
        .route("/connect", get(show))
        .route("/connect.css", get(crate::page::style))
        .route("/connect/{name}", get(leave))
        .route(BACK, get(back))
        .route_layer(middleware::from_fn_with_state(front.clone(), guard))
        .fallback(rest)
        .with_state(front);
    let task = tokio::spawn(async move {
        // it ends when the task is aborted
        let _ = axum::serve(listener, router).await;
    });
    Ok(Serving {
        at,
        task,
        dashboard,
    })
}

fn html(status: StatusCode, body: String) -> Response {
    html_under(status, POLICY, body)
}

fn top(title: &str, more: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <meta name=\"color-scheme\" content=\"dark light\">{more}<title>{title}</title>\
         <link rel=\"stylesheet\" href=\"/connect.css\"></head><body><main>"
    )
}

fn refused(status: StatusCode, why: &str) -> Response {
    let body = format!(
        "{}<h1>Not connected</h1><p class=\"trouble\">{}</p>\
         <p><a href=\"/connect\">Back</a></p></main></body></html>",
        top("Not connected", ""),
        escaped(why)
    );
    html(status, body)
}

/// The host a request names, when it is this door's own.
fn host(front: &Front, request: &Request) -> Option<String> {
    let named = request.headers().get(header::HOST)?.to_str().ok()?;
    let ours = front.hosts.iter().any(|ours| ours == named);
    ours.then(|| named.to_owned())
}

/// Refuse a request that names another host: loopback is every page
/// open in the browser, and this is one machine's own door.
async fn guard(State(front): State<Front>, request: Request, next: Next) -> Response {
    if host(&front, &request).is_none() {
        let why = "this is the door of one machine's Geese, asked for by another name";
        return refused(StatusCode::FORBIDDEN, why);
    }
    next.run(request).await
}

/// Everything that is not the door itself: the dashboard once it is
/// open, and until then the way to `/connect`.
async fn rest(State(front): State<Front>, request: Request) -> Response {
    if let Some(dashboard) = front.dashboard.get() {
        return match dashboard.clone().oneshot(request).await {
            Ok(answer) => answer,
            Err(never) => match never {},
        };
    }
    if host(&front, &request).is_none() {
        let why = "this is the door of one machine's Geese, asked for by another name";
        return refused(StatusCode::FORBIDDEN, why);
    }
    if request.uri().path() == "/" {
        return Redirect::to("/connect").into_response();
    }
    let why = "nothing is here until the model and every service are connected";
    refused(StatusCode::SERVICE_UNAVAILABLE, why)
}

async fn show(State(front): State<Front>) -> Response {
    let door = &front.door;
    let mut rows = String::new();
    let mut waiting = 0;
    for seat in &door.seats {
        let name = escaped(&seat.name);
        let role = seat.role;
        let page = escaped(&seat.page);
        let (class, stands, verb) = match door.connections.get(&seat.name) {
            Ok(Some(peer)) => (
                "kept",
                format!("Connected to <code>{}</code>.", escaped(&peer.did)),
                "Connect again",
            ),
            Ok(None) => {
                waiting += 1;
                ("missing", "Not connected yet.".to_owned(), "Connect")
            }
            Err(error) => {
                waiting += 1;
                ("trouble", escaped(&error.to_string()), "Connect")
            }
        };
        rows.push_str(&format!(
            "<section><h2>{name} <small>{role}</small></h2><p class=\"{class}\">{stands}</p>\
             <p>Its own page is <code>{page}</code>.</p>\
             <p><a class=\"button\" href=\"/connect/{name}\">{verb}</a></p></section>"
        ));
    }
    let open = front.dashboard.get().is_some();
    let (refresh, next) = match (waiting, open) {
        (0, true) => ("", "<p><a href=\"/\">Open the dashboard</a></p>"),
        // each is connected and the peer is starting its work: look
        // again in a moment
        (0, false) => (
            "<meta http-equiv=\"refresh\" content=\"1;url=/\">",
            "<p class=\"kept\">Everything is connected. The dashboard is starting.</p>",
        ),
        _ => (
            "",
            "<p>The dashboard opens once the model and every service are connected.</p>",
        ),
    };
    let body = format!(
        "{}<h1>Connect</h1><p>This is the Geese peer <strong>{}</strong>, to this machine \
         only. It is <code>{}</code>: each page you are sent to shows the DID that asks to \
         connect, and it should be this one.</p><p>Connect sends you to that peer's own \
         page. Nothing is connected until you press the button there. Each peer is told of \
         this one and of no other, and is given one repo to read: the one kept for it.</p>\
         {rows}{next}<p class=\"note\">To take a peer away, press Disconnect on its own page; \
         it stops reading and nobody reads it. This peer goes on naming it until its name is \
         taken out of the config file and the peer is started again.</p></main></body></html>",
        top("Geese: connect", refresh),
        escaped(&door.name),
        escaped(&door.did),
    );
    html(StatusCode::OK, body)
}

/// Send the browser to the page of the peer called `name`, to connect
/// it.
async fn leave(State(front): State<Front>, Path(name): Path<String>, request: Request) -> Response {
    let Some(seat) = front.door.seats.iter().find(|seat| seat.name == name) else {
        let why = "this peer's config file names no such peer";
        return refused(StatusCode::NOT_FOUND, why);
    };
    // the guard let it through, so it names this door
    let host = host(&front, &request).unwrap_or_default();
    let state = match front.states.issue(&seat.name) {
        Ok(state) => state,
        Err(error) => return refused(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    };
    let back = format!("http://{host}{BACK}");
    let hello = seat.hello.fields();
    let carried = hello.iter().map(|(field, value)| (*field, value.as_str()));
    let carried = carried.chain([("state", state.as_str()), ("return", back.as_str())]);
    let there = format!("{}connect?{}", seat.page, connect::query(carried));
    Redirect::to(&there).into_response()
}

/// The browser, back from a peer's own page with that peer's hello.
async fn back(
    State(front): State<Front>,
    Query(fields): Query<BTreeMap<String, String>>,
) -> Response {
    let state = fields.get("state").map_or("", String::as_str);
    let Some(name) = front.states.take(state) else {
        let why = "this did not come back from a Connect pressed here, or came back too late \
                   or twice. Press Connect again";
        return refused(StatusCode::BAD_REQUEST, why);
    };
    let kept = Hello::from_fields(&fields).and_then(|hello| {
        let kept = front.door.connections.keep(&name, &hello);
        kept.map(|_| ())
    });
    match kept {
        Ok(()) => Redirect::to("/").into_response(),
        Err(error @ connect::ConnectError::Disk { .. }) => {
            refused(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string())
        }
        Err(error @ connect::ConnectError::Changed { .. }) => {
            refused(StatusCode::CONFLICT, &error.to_string())
        }
        Err(error) => refused(StatusCode::BAD_REQUEST, &error.to_string()),
    }
}
