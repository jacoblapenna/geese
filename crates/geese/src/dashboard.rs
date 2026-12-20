//! The dashboard, served by the user's peer: a page and the small JSON
//! interface it talks to, on loopback only.
//!
//! The page a user looks at is a face on the user's peer. It holds no
//! key. Everything it shows is read from repos the user's peer holds or
//! follows, and every button is a record the user's peer signs:
//!
//! | Request | What it does |
//! | --- | --- |
//! | `GET /` | The page: static files built into this program. |
//! | `GET /api/state` | Everything to show: asks and how each stands, the calls made for them, the services and their rules, and whether each peer is being read. |
//! | `POST /api/asks` | Sign an ask. |
//! | `DELETE /api/asks/{key}` | Take an ask back. |
//! | `PUT /api/services/{name}/rules` | Sign the rules for a service. |
//! | `DELETE /api/services/{name}/rules` | Delete them: the service stops. |
//! | `POST /api/services/{name}/approvals` | Say yes or no to one call that waits, by address and hash. |
//! | `POST /api/trace` | Walk a call back to the words, from the archive. |
//!
//! Who may use it: whoever is on the machine. It listens on a loopback
//! address and refuses any other. That is every process on the machine
//! and every page open in its browser, so two more things are checked
//! on every request:
//!
//! - The `Host` header names the address it listens on. A web page that
//!   points a name of its own at this machine is refused.
//! - An `Origin` header, when a browser sends one, is this interface's
//!   own. And a request that carries anything carries JSON, which a
//!   page from elsewhere cannot send without the browser asking first.
//!
//! The page itself is a handful of static files, built from `page/` at
//! the root of the repository and compiled into this program, so
//! nothing is fetched from anywhere and no other runtime is needed. It
//! is sent with a content security policy that lets it load only its
//! own files and talk only to this interface: no inline script, no
//! other origin, no frame around it.
//!
//! There is no login. On loopback one would add nothing: whoever is on
//! the machine holds the disk the key is on.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, FromRequest, Path, Request, State};
use axum::http::{Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use fastatp::lexicon::Lexicon;
use fastatp::server::RepoHandle;
use serde_json::{Value, json};
use thiserror::Error;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use crate::clock;
use crate::concierge::Work;
use crate::inference::answer_text;
use crate::records::{Ask, Call, InferenceRequest, InferenceResult, Record, Ref, Tool, ToolResult};
use crate::rules::{Approval, MODE_ASK, Refusal, Rules, ToolRule};
use crate::service::{STATUS_KEY, Status};
use crate::shelf::{Shelf, held};
use crate::user::{User, UserError};
use crate::watch::Watch;

/// The most bytes a request may carry: more than the longest ask.
const BODY_MAX: usize = 256 * 1024;

/// Why the dashboard's interface could not be made or served.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum DashboardError {
    /// The services the user's peer signs for and the ones it was given
    /// to read are not the same.
    #[error("the service {0:?} is not both signed for and read")]
    Service(String),
    /// The address is not a loopback one.
    #[error(
        "{0} is not a loopback address: the dashboard holds the user's pen, and is served to \
         this machine only"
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
}

/// Why nothing can be asked of a peer no model is added to.
pub const NO_MODEL: &str = "no model is added yet: add one, and then ask";

/// The repos of one service that the user's peer follows.
#[derive(Debug)]
pub struct ServiceView {
    /// The operator's name for the service.
    pub name: String,
    /// The repo this peer keeps for it: the calls the gate let through.
    pub work: Shelf,
    /// The service peer's own repo: its tools, results and refusals.
    pub service: Watch,
}

/// The repos the dashboard shows, beside the user's own: the ones the
/// loop that works for the user writes, and the ones the other peers
/// keep.
#[derive(Debug)]
pub struct Views {
    /// Where the loop says how each ask stands.
    pub report: Shelf,
    /// The model's repos, once a model is added.
    pub model: Option<ModelView>,
    /// One for each service.
    pub services: Vec<ServiceView>,
}

/// The repos of the model that the user's peer keeps and follows.
#[derive(Debug)]
pub struct ModelView {
    /// The repo kept for the model: the requests to it.
    pub requests: Shelf,
    /// The model peer's own repo: its proposals.
    pub proposals: Watch,
}

struct Inner {
    user: Arc<User>,
    report: Shelf,
    model: Option<ModelView>,
    services: BTreeMap<String, ServiceView>,
}

/// The dashboard's interface. See the [module](self).
#[derive(Clone)]
pub struct Dashboard(Arc<Inner>);

impl std::fmt::Debug for Dashboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Dashboard").field(&self.0.user).finish()
    }
}

/// A request that was not done, and what to tell whoever asked.
#[derive(Debug)]
pub struct Refused {
    status: StatusCode,
    why: String,
}

impl Refused {
    fn new(status: StatusCode, why: impl Into<String>) -> Refused {
        Refused {
            status,
            why: why.into(),
        }
    }

    fn bad(why: impl Into<String>) -> Refused {
        Refused::new(StatusCode::BAD_REQUEST, why)
    }
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}

impl std::error::Error for Refused {}

impl From<UserError> for Refused {
    fn from(error: UserError) -> Refused {
        let status = match &error {
            UserError::NoService(_) => StatusCode::NOT_FOUND,
            UserError::NotWaiting(_) => StatusCode::NOT_FOUND,
            UserError::Record(_) | UserError::OtherService { .. } => StatusCode::BAD_REQUEST,
            UserError::Custody(_) => StatusCode::UNPROCESSABLE_ENTITY,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        Refused::new(status, error.to_string())
    }
}

/// The page, as `page/` builds it: each file's path, its kind and its
/// bytes. The files are committed, and CI rebuilds them and fails if
/// they differ, so the page in the binary is the one in the source.
const PAGE: [(&str, &str, &[u8]); 6] = [
    (
        "/",
        "text/html; charset=utf-8",
        include_bytes!("../page/index.html"),
    ),
    (
        "/app.js",
        "text/javascript; charset=utf-8",
        include_bytes!("../page/app.js"),
    ),
    (
        "/app.css",
        "text/css; charset=utf-8",
        include_bytes!("../page/app.css"),
    ),
    (
        "/favicon.svg",
        "image/svg+xml",
        include_bytes!("../page/favicon.svg"),
    ),
    (
        "/lockup-dark.svg",
        "image/svg+xml",
        include_bytes!("../page/lockup-dark.svg"),
    ),
    (
        "/lockup-light.svg",
        "image/svg+xml",
        include_bytes!("../page/lockup-light.svg"),
    ),
];

/// What the page may do, enforced by the browser: load its own files,
/// talk to this interface, and nothing else. No inline script or style,
/// no other origin, nothing framing it.
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; \
                      connect-src 'self'; base-uri 'none'; form-action 'none'; \
                      frame-ancestors 'none'";

/// One file of the page.
fn page(kind: &'static str, bytes: &'static [u8]) -> Response {
    let headers = [
        (header::CONTENT_TYPE, kind),
        (header::CONTENT_SECURITY_POLICY, POLICY),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        // the page changes with the program: a browser asks each time
        (header::CACHE_CONTROL, "no-cache"),
    ];
    (headers, bytes).into_response()
}

fn answer(status: StatusCode, body: &Value) -> Response {
    let json = [(header::CONTENT_TYPE, "application/json")];
    // what a page is shown is never kept by a browser or anything between
    let fresh = [(header::CACHE_CONTROL, "no-store")];
    (status, json, fresh, body.to_string()).into_response()
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        answer(self.status, &json!({ "error": self.why }))
    }
}

type Answer = Result<Response, Refused>;

fn done(body: &Value) -> Answer {
    Ok(answer(StatusCode::OK, body))
}

fn named(named: &Ref) -> Value {
    json!({ "uri": named.uri, "cid": named.cid })
}

/// Every record of one kind in a repo of the user's own.
async fn own<R: Record>(desk: &RepoHandle) -> Vec<(Ref, R)> {
    crate::shelf::held(&*desk.repo().await)
}

/// A JSON text as JSON, or as the text it is when it is not.
fn parsed(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned()))
}

/// What one service's repos hold, read once for a look at everything.
struct Seen {
    name: String,
    did: String,
    /// The user's main repo: a call there waits, or was not let through.
    main: String,
    calls: Vec<(Ref, Call)>,
    results: HashMap<String, ToolResult>,
    refusals: HashMap<String, Refusal>,
    tools: Vec<Tool>,
    status: Option<Status>,
    rules: Option<Rules>,
    approvals: HashMap<String, Approval>,
    trouble: Option<String>,
}

impl Seen {
    /// How one call stands, for the page.
    fn call(&self, at: &Ref, call: &Call) -> Value {
        let key = at.key();
        let result = self.results.get(&key).filter(|result| &result.call == at);
        let refusal = self
            .refusals
            .get(&key)
            .filter(|refusal| &refusal.call == at);
        let approval = self
            .approvals
            .get(&key)
            .filter(|approval| &approval.call == at);
        // a call in the main repo has not been written to the service
        let kept = at.did() == self.main;
        let state = match (result, refusal, approval) {
            (Some(_), _, _) => "done",
            (None, Some(_), _) => "refused",
            (None, None, Some(approval)) if approval.approved => "approved",
            (None, None, Some(_)) => "denied",
            (None, None, None) if kept => "waiting",
            (None, None, None) => "running",
        };
        json!({
            "call": named(at),
            "service": self.name,
            "tool": call.name,
            "arguments": parsed(&call.arguments),
            "createdAt": call.created_at,
            "state": state,
            // the one thing on the page that waits on the user
            "needsYou": state == "waiting",
            "result": result.map(|result| answer_text(&result.answer)),
            "isError": result.is_some_and(|result| result.is_error),
            "refusal": refusal.map(|refusal| json!({
                "reason": refusal.reason,
                "detail": refusal.detail,
            })),
        })
    }

    fn service(&self) -> Value {
        let tools = self.tools.iter().map(|tool| {
            let listed = parsed(&tool.definition);
            let mode = self.rules.as_ref().map(|rules| rules.mode(&tool.name));
            json!({
                "name": tool.name,
                "title": listed.get("title"),
                "description": listed.get("description"),
                // with no rules, every call is refused
                "mode": mode.unwrap_or(crate::rules::MODE_BLOCK),
            })
        });
        let status = self.status.as_ref().map(|status| {
            let unoffered = status.unoffered.iter();
            let unoffered = unoffered.map(|tool| json!({ "name": tool.name, "why": tool.why }));
            json!({
                "tools": status.tools,
                "unoffered": unoffered.collect::<Vec<_>>(),
                // the service peer's own page, and what it waits for.
                // The address is the service's word: it is shown only
                // when it is a page on this machine, never a link to
                // wherever a service would like a key typed
                "login": status.login.as_deref().filter(|link| crate::page::is_page(link)),
                "needs": status.needs,
                "createdAt": status.created_at,
            })
        });
        let rules = self.rules.as_ref().map(|rules| {
            let tools = rules.tools.iter();
            let tools = tools.map(|rule| json!({ "name": rule.name, "mode": rule.mode }));
            json!({
                "tools": tools.collect::<Vec<_>>(),
                "otherwise": rules.otherwise,
                "createdAt": rules.created_at,
            })
        });
        json!({
            "name": self.name,
            "did": self.did,
            "rules": rules,
            "tools": tools.collect::<Vec<_>>(),
            "status": status,
            "trouble": self.trouble,
        })
    }
}

impl Dashboard {
    /// The interface for one user's peer, showing the repos in `views`.
    ///
    /// # Errors
    ///
    /// When a service the user's peer signs for is not read, or one that
    /// is read is not signed for.
    pub fn new(user: Arc<User>, views: Views) -> Result<Dashboard, DashboardError> {
        let mut services = BTreeMap::new();
        for view in views.services {
            if user.service(&view.name).is_none() {
                return Err(DashboardError::Service(view.name));
            }
            services.insert(view.name.clone(), view);
        }
        if let Some(unread) = user.services().find(|name| !services.contains_key(*name)) {
            return Err(DashboardError::Service(unread.to_owned()));
        }
        Ok(Dashboard(Arc::new(Inner {
            user,
            report: views.report,
            model: views.model,
            services,
        })))
    }

    /// Whether a model is added: until one is, nothing can be asked.
    #[must_use]
    pub fn thinks(&self) -> bool {
        self.0.model.is_some()
    }

    async fn seen(&self, view: &ServiceView) -> Option<Seen> {
        let user = &self.0.user;
        user.service(&view.name)?;
        let main = user.main();
        let mut calls = view.work.held::<Call>().await;
        let service = view.service.read().await;
        let service = &*service;
        // and the calls for this service kept in the main repo: one
        // that was let through is in the service's repo under the same
        // key, and shown from there
        let kept = own::<Call>(main).await.into_iter().filter(|(at, call)| {
            let sent = calls.iter().any(|(sent, _)| sent.rkey() == at.rkey());
            call.tool.did() == service.did() && !sent
        });
        let kept: Vec<(Ref, Call)> = kept.collect();
        calls.extend(kept);
        let keyed = |named: &Ref| named.rkey().to_owned();
        let results = held::<ToolResult>(service);
        // a refusal is the service's, of a call it read, or the gate's,
        // of one it did not let through
        let refusals = held::<Refusal>(service).into_iter();
        let refusals = refusals.chain(own::<Refusal>(main).await);
        let status = service.get_record(Status::NSID, STATUS_KEY).ok().flatten();
        let approvals = own::<Approval>(main).await;
        let rules = own::<Rules>(main).await;
        Some(Seen {
            name: view.name.clone(),
            did: service.did().to_owned(),
            main: main.did().to_owned(),
            calls,
            results: results.into_iter().map(|(at, r)| (keyed(&at), r)).collect(),
            refusals: refusals.map(|(at, r)| (keyed(&at), r)).collect(),
            tools: held::<Tool>(service)
                .into_iter()
                .map(|(_, tool)| tool)
                .collect(),
            status: status.and_then(|status| Status::read(&status).ok()),
            rules: rules
                .into_iter()
                .find(|(at, rules)| {
                    at.rkey() == Rules::key(service.did()) && rules.service == service.did()
                })
                .map(|(_, r)| r),
            approvals: approvals
                .into_iter()
                .map(|(at, a)| (keyed(&at), a))
                .collect(),
            trouble: view
                .service
                .following()
                .trouble
                .or_else(|| view.work.following().and_then(|work| work.trouble)),
        })
    }

    /// Everything the page shows, read from the repos as they are now.
    pub async fn state(&self) -> Value {
        let inner = &self.0;
        let mut seen = Vec::new();
        for view in inner.services.values() {
            seen.extend(self.seen(view).await);
        }
        let works: HashMap<String, Work> = {
            let works = inner.report.held::<Work>().await.into_iter();
            works
                .map(|(at, work)| (at.rkey().to_owned(), work))
                .collect()
        };
        let mut requests = Vec::new();
        let mut proposals: HashMap<String, (Ref, InferenceResult)> = HashMap::new();
        if let Some(model) = &inner.model {
            requests = model.requests.held::<InferenceRequest>().await;
            let said = model.proposals.read().await;
            let said = held::<InferenceResult>(&*said).into_iter();
            proposals = said
                .map(|(at, said)| (at.rkey().to_owned(), (at, said)))
                .collect();
        }
        let mut asks = own::<Ask>(inner.user.main()).await;
        // newest first: an ask's key is the time it was signed
        asks.reverse();
        let asks = asks.iter().map(|(at, ask)| {
            let work = works.get(&at.key()).filter(|work| &work.ask == at);
            // the proposals made for this ask, each for the exact
            // request it is kept under
            let rounds = requests.iter().filter(|(_, request)| &request.said == at);
            let proposed = rounds.filter_map(|(request, _)| {
                let (named, said) = proposals.get(&request.key())?;
                (&said.request == request).then_some(named)
            });
            let proposed: Vec<&Ref> = proposed.collect();
            let calls = seen.iter().flat_map(|service| {
                let made = service.calls.iter();
                let made = made.filter(|(_, call)| proposed.contains(&&call.proposal));
                made.map(|(named, call)| service.call(named, call))
            });
            let said = work
                .and_then(|work| work.answer.as_ref())
                .and_then(|answer| {
                    let (named, said) = proposals.get(answer.rkey())?;
                    (named == answer).then_some(said)
                });
            json!({
                "ask": named(at),
                "key": at.rkey(),
                "words": ask.text,
                "createdAt": ask.created_at,
                // before the concierge has said anything
                "state": work.map_or("asked", |work| work.state.as_str()),
                "detail": work.map_or("the concierge has not picked this up yet", |work| {
                    work.detail.as_str()
                }),
                "answer": said.and_then(|said| said.text.as_deref()),
                "model": said.map(|said| said.model.as_str()),
                "calls": calls.collect::<Vec<_>>(),
            })
        });
        let asks: Vec<Value> = asks.collect();
        let archive = inner.user.archive();
        // an archive that cannot be read is said to be that, never
        // shown as an empty one
        let (usage, unread) = match archive.usage().await {
            Ok(usage) => (usage, None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        let usage = usage
            .iter()
            .map(|(did, bytes)| json!({ "did": did, "bytes": bytes }));
        let reading = |watch: &Watch| {
            let following = watch.following();
            json!({
                "did": watch.did(),
                "rev": following.held.map(|held| held.rev),
                "trouble": following.trouble,
            })
        };
        json!({
            "asks": asks,
            "services": seen.iter().map(Seen::service).collect::<Vec<_>>(),
            "model": inner.model.as_ref().map(|model| reading(&model.proposals)),
            "archive": {
                "repos": usage.collect::<Vec<_>>(),
                "unproved": archive.unproved(),
                "trouble": unread,
            },
        })
    }

    async fn ask(&self, body: &Value) -> Answer {
        let Some(words) = body.get("words").and_then(Value::as_str) else {
            return Err(Refused::bad("`words` is what you are asking for, as text"));
        };
        if !self.thinks() {
            return Err(Refused::bad(NO_MODEL));
        }
        let ask = self.0.user.ask(words).await?;
        done(&json!({ "ask": named(&ask) }))
    }

    async fn take_back(&self, key: &str) -> Answer {
        let asks = own::<Ask>(self.0.user.main()).await;
        let Some((ask, _)) = asks.into_iter().find(|(at, _)| at.rkey() == key) else {
            return Err(Refused::new(StatusCode::NOT_FOUND, "there is no such ask"));
        };
        let gone = self.0.user.take_back(&ask).await?;
        done(&json!({ "takenBack": gone }))
    }

    async fn set_rules(&self, service: &str, body: &Value) -> Answer {
        let inner = &self.0;
        let no_service = || Refused::from(UserError::NoService(service.to_owned()));
        let view = inner.services.get(service).ok_or_else(no_service)?;
        let Some(tools) = body.get("tools").and_then(Value::as_array) else {
            return Err(Refused::bad("`tools` is a list of { name, mode }"));
        };
        let tools = tools.iter().map(|rule| {
            let text = |field: &str| rule.get(field).and_then(Value::as_str);
            Some(ToolRule {
                name: text("name")?.to_owned(),
                mode: text("mode")?.to_owned(),
            })
        });
        let Some(tools) = tools.collect::<Option<Vec<_>>>() else {
            return Err(Refused::bad("each of `tools` has a `name` and a `mode`"));
        };
        let otherwise = match body.get("otherwise") {
            None | Some(Value::Null) => None,
            Some(Value::String(otherwise)) => Some(otherwise.as_str()),
            Some(_) => {
                return Err(Refused::bad(
                    "`otherwise` is \"allow\", \"ask\" or \"block\"",
                ));
            }
        };
        let rules = Rules {
            service: view.service.did().to_owned(),
            tools,
            // what the page did not say is asked about, never allowed
            otherwise: otherwise.unwrap_or(MODE_ASK).to_owned(),
            created_at: clock::now(),
        };
        let signed = inner.user.set_rules(service, &rules).await?;
        done(&json!({ "rules": named(&signed) }))
    }

    async fn drop_rules(&self, service: &str) -> Answer {
        let gone = self.0.user.drop_rules(service).await?;
        done(&json!({ "dropped": gone }))
    }

    async fn approve(&self, service: &str, body: &Value) -> Answer {
        // a service that is not there is said before what is wrong
        // with the rest
        if !self.0.services.contains_key(service) {
            return Err(UserError::NoService(service.to_owned()).into());
        }
        let call = call_named(body)?;
        let Some(approved) = body.get("approved").and_then(Value::as_bool) else {
            return Err(Refused::bad("`approved` is true or false"));
        };
        let signed = self.decide(service, &call, approved).await?;
        done(&json!({ "approval": named(&signed) }))
    }

    /// The user this is the interface of: who asks, and who signs.
    #[must_use]
    pub fn user(&self) -> &User {
        &self.0.user
    }

    /// Sign the user's answer to a call that waits on them: let it
    /// through to `service`, or not.
    ///
    /// # Errors
    ///
    /// When no service has that name, the call does not wait for it, or
    /// the answer cannot be signed.
    pub async fn decide(&self, service: &str, call: &Ref, approved: bool) -> Result<Ref, Refused> {
        let inner = &self.0;
        let no_service = || Refused::from(UserError::NoService(service.to_owned()));
        let view = inner.services.get(service).ok_or_else(no_service)?;
        // an answer is to a call that waits in the main repo for this
        // service, exactly as named: never to an address a page made up
        let kept = own::<Call>(inner.user.main()).await;
        let waits = kept
            .iter()
            .any(|(at, kept)| at == call && kept.tool.did() == view.service.did());
        if !waits {
            let why = "no such call is waiting: it may have been taken back, or have changed";
            return Err(Refused::new(StatusCode::NOT_FOUND, why));
        }
        Ok(inner.user.approve(call, approved).await?)
    }

    async fn trace(&self, body: &Value) -> Answer {
        let call = call_named(body)?;
        let trace = self.0.user.trace(&call).await?;
        let step = |what: &str, by: &str, says: Value| json!({ "step": what, "signedBy": by, "says": says });
        done(&json!({
            "words": trace.words(),
            "rounds": trace.rounds,
            // from the user's words to the call, each by the peer that
            // signed it
            "steps": [
                step("ask", &trace.user, json!({ "text": trace.ask.text })),
                step("request", &trace.asker, json!({
                    "words": trace.request.words,
                    "tools": trace.request.tools.len(),
                })),
                step("proposal", &trace.model, json!({
                    "model": trace.proposal.model,
                    "text": trace.proposal.text,
                })),
                step("tool", &trace.service, json!({ "name": trace.tool.name })),
                step("call", &trace.concierge, json!({
                    "tool": trace.call.name,
                    "arguments": parsed(&trace.call.arguments),
                })),
            ],
        }))
    }

    /// The routes, for requests that say they are for `at`.
    pub(crate) fn router(self, at: SocketAddr) -> Router {
        let port = at.port();
        // the address listened on first: every address from 127.0.0.1
        // to 127.255.255.254 is this machine, and the dashboard has to
        // answer to the one it was told to listen on
        let hosts = [
            at.to_string(),
            format!("127.0.0.1:{port}"),
            format!("localhost:{port}"),
            format!("[::1]:{port}"),
        ];
        let api = Router::new()
            .route("/api/state", get(state))
            .route("/api/asks", post(ask))
            .route("/api/asks/{key}", delete(take_back))
            .route("/api/services/{name}/rules", put(set_rules))
            .route("/api/services/{name}/rules", delete(drop_rules))
            .route("/api/services/{name}/approvals", post(approve))
            .route("/api/trace", post(trace));
        let api = PAGE.iter().fold(api, |routes, (path, kind, bytes)| {
            routes.route(path, get(move || async move { page(kind, bytes) }))
        });
        // a request is refused for where it comes from before any of it
        // is read, and one that is too long is not read to its end
        api.layer(DefaultBodyLimit::max(BODY_MAX))
            .layer(middleware::from_fn_with_state(Arc::new(hosts), guard))
            .with_state(self)
    }
}

fn call_named(body: &Value) -> Result<Ref, Refused> {
    let field = |name: &str| body.get("call")?.get(name)?.as_str().map(str::to_owned);
    match (field("uri"), field("cid")) {
        (Some(uri), Some(cid)) => Ok(Ref { uri, cid }),
        _ => Err(Refused::bad(
            "`call` is { uri, cid }: the call's address and hash",
        )),
    }
}

/// Refuse a request that did not come from this interface's own page or
/// from someone at this machine's own command line.
async fn guard(State(hosts): State<Arc<[String; 4]>>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let text = |name: header::HeaderName| headers.get(name).and_then(|value| value.to_str().ok());
    let refuse = |why: &str| Refused::new(StatusCode::FORBIDDEN, why).into_response();
    let host = text(header::HOST).unwrap_or_default();
    if !hosts.iter().any(|ours| ours == host) {
        return refuse("this is the dashboard of one machine, asked for by another name");
    }
    if let Some(origin) = text(header::ORIGIN) {
        let ours = hosts.iter().any(|host| origin == format!("http://{host}"));
        if !ours {
            return refuse("this request comes from a page that is not the dashboard");
        }
    }
    // POST is the one a page from elsewhere can send without the
    // browser asking this interface first, when it carries a form or
    // plain text. JSON is not one of the kinds it can send that way
    let reads = ![Method::POST, Method::PUT].contains(request.method());
    let json = text(header::CONTENT_TYPE).is_some_and(|kind| {
        let kind = kind.split(';').next().unwrap_or_default();
        kind.trim().eq_ignore_ascii_case("application/json")
    });
    if !reads && !json {
        let why = "a request that carries anything carries JSON, and says so";
        return Refused::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, why).into_response();
    }
    next.run(request).await
}

/// What a request says, as JSON. The router reads and parses it, to its
/// limit and no further, and what it refuses is answered as everything
/// else here is: a status and `{ "error": ... }`.
struct Said(Value);

impl<S: Send + Sync> FromRequest<S> for Said {
    type Rejection = Refused;

    async fn from_request(request: Request, state: &S) -> Result<Said, Refused> {
        match Json::<Value>::from_request(request, state).await {
            Ok(Json(said)) => Ok(Said(said)),
            Err(JsonRejection::JsonSyntaxError(error)) => {
                Err(Refused::bad(format!("not JSON: {}", error.body_text())))
            }
            Err(refusal) if refusal.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                let why = "that is too much to ask";
                Err(Refused::new(StatusCode::PAYLOAD_TOO_LARGE, why))
            }
            Err(refusal) => Err(Refused::new(refusal.status(), refusal.body_text())),
        }
    }
}

async fn state(State(dashboard): State<Dashboard>) -> Answer {
    done(&dashboard.state().await)
}

async fn ask(State(dashboard): State<Dashboard>, Said(said): Said) -> Answer {
    dashboard.ask(&said).await
}

async fn take_back(State(dashboard): State<Dashboard>, Path(key): Path<String>) -> Answer {
    dashboard.take_back(&key).await
}

async fn set_rules(
    State(dashboard): State<Dashboard>,
    Path(name): Path<String>,
    Said(said): Said,
) -> Answer {
    dashboard.set_rules(&name, &said).await
}

async fn drop_rules(State(dashboard): State<Dashboard>, Path(name): Path<String>) -> Answer {
    dashboard.drop_rules(&name).await
}

async fn approve(
    State(dashboard): State<Dashboard>,
    Path(name): Path<String>,
    Said(said): Said,
) -> Answer {
    dashboard.approve(&name, &said).await
}

async fn trace(State(dashboard): State<Dashboard>, Said(said): Said) -> Answer {
    dashboard.trace(&said).await
}

/// A dashboard being served. Dropping it stops the listener.
#[derive(Debug)]
pub struct Serving {
    at: SocketAddr,
    task: JoinHandle<()>,
}

impl Serving {
    /// The address listened on: the one asked for, with the port the
    /// system chose when port 0 was asked for.
    #[must_use]
    pub fn at(&self) -> SocketAddr {
        self.at
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Serve the dashboard's interface on `at`, a loopback address.
///
/// # Errors
///
/// When the address is not a loopback one, or cannot be listened on.
pub async fn serve(dashboard: Dashboard, at: SocketAddr) -> Result<Serving, DashboardError> {
    if !at.ip().is_loopback() {
        return Err(DashboardError::NotLoopback(at));
    }
    let listen = |source| DashboardError::Listen { at, source };
    let listener = TcpListener::bind(at).await.map_err(listen)?;
    let at = listener.local_addr().map_err(listen)?;
    let router = dashboard.router(at);
    let task = tokio::spawn(async move {
        // it ends when the task is aborted
        let _ = axum::serve(listener, router).await;
    });
    Ok(Serving { at, task })
}
