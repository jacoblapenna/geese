//! The whole cast for tests: the user's peer (the concierge too), a model
//! peer and service peers, each a real [`Host`] with real keys, reading
//! one another through FastATP's own doorman.

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "each test file uses its own part of this, and a test fails by panicking"
)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::common::Wire;
use fastatp::BoxFuture;
use fastatp::authz::MemoryWireGuard;
use fastatp::lexicon::Lexicon;
use fastatp::mirror::RepoMirror;
use fastatp::resolver::KeyResolver;
use fastatp::server::RepoHandle;
use geese::archive::Archive;
use geese::concierge::{Concierge, ConciergeError, STATE_WORKING, Work};
use geese::custody::{self, Records};
use geese::dashboard::{Dashboard, ModelView, ServiceView, Serving, Views};
use geese::host::{Host, Reader};
use geese::inference::{Conversation, Inference, Model, ModelError, Proposal};
use geese::mcp::{Program, Stdio};
use geese::records::{Call, InferenceRequest, InferenceResult, ProposedCall, Record, Ref};
use geese::rules::{MODE_BLOCK, Rules, ToolRule};
use geese::service::Service;
use geese::shelf::Shelf;
use geese::user::User;
use geese::watch::{Following, Pace, Watch};
use tokio::task::JoinHandle;

pub const WORDS: &str = r#"Please echo {"text": "honk"} for me."#;

pub fn quick() -> Pace {
    Pace {
        first: Duration::from_millis(5),
        most: Duration::from_millis(40),
        check: Duration::from_secs(30),
        patience: Duration::from_secs(30),
    }
}

pub fn standin() -> Program {
    let mut program = Program::new(env!("CARGO_BIN_EXE_standin-mcp"));
    // where a coverage run asks an instrumented program to write
    if let Ok(profile) = std::env::var("LLVM_PROFILE_FILE") {
        program
            .environment
            .insert("LLVM_PROFILE_FILE".to_owned(), profile);
    }
    program
}

pub async fn wait_for<T>(what: &str, mut look: impl AsyncFnMut() -> Option<T>) -> T {
    let found = async {
        loop {
            if let Some(found) = look().await {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    match tokio::time::timeout(Duration::from_secs(30), found).await {
        Ok(found) => found,
        Err(_) => panic!("waited too long for {what}"),
    }
}

/// A model that cannot be reached.
pub struct Down;

impl Model for Down {
    fn name(&self) -> &str {
        "down"
    }

    fn propose<'a>(
        &'a mut self,
        _: &'a Conversation,
    ) -> BoxFuture<'a, Result<Proposal, ModelError>> {
        Box::pin(async {
            Err(ModelError::Unreachable {
                url: "https://example.com/v1".to_owned(),
                reason: "nobody home".to_owned(),
            })
        })
    }
}

/// A task that ends with the test.
pub struct Running<E>(pub JoinHandle<E>);

impl<E> Drop for Running<E> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// One service peer, and the repo the user's peer keeps for it.
pub struct Seat {
    pub name: String,
    pub host: Host,
    /// The calls to this service that the gate let through.
    pub work: RepoHandle,
    /// The service peer's own repo.
    pub desk: RepoHandle,
    pub key: String,
}

pub struct Cast {
    pub folder: tempfile::TempDir,
    pub user: Host,
    /// The user's main repo: asks, rules, approvals, calls that wait.
    pub main: RepoHandle,
    /// Where the concierge says how each ask stands.
    pub report: RepoHandle,
    /// Where the concierge asks the model.
    pub requests: RepoHandle,
    pub model: Host,
    pub model_key: String,
    pub proposals: RepoHandle,
    pub seats: Vec<Seat>,
    /// The user's peer: the pen, and the archive.
    pub me: Arc<User>,
    /// The user's peer's tunnel key.
    pub user_key: String,
    /// How each running service peer's reading of its calls is going.
    pub reading: Mutex<Vec<tokio::sync::watch::Receiver<Following>>>,
}

pub async fn open(folder: &tempfile::TempDir, name: &str) -> (Host, Reader) {
    let interface = Arc::new(MemoryWireGuard::new());
    let host = Host::open(&folder.path().join(name), interface)
        .await
        .unwrap();
    let reader = Reader {
        did: host.did().to_owned(),
        wg_public_key: host.wg_public_key().unwrap(),
    };
    (host, reader)
}

impl Cast {
    /// The cast with a service peer of each name given.
    pub async fn new(services: &[&str]) -> Cast {
        let folder = tempfile::tempdir().unwrap();
        let (user, user_reads) = open(&folder, "user").await;
        let (model, model_reads) = open(&folder, "model").await;
        // the user's peer is the concierge: it keeps a main repo and
        // how each ask stands for itself, and a repo for each peer it
        // works with
        let main = user.desk("main").await.unwrap();
        let report = user.desk("report").await.unwrap();
        let requests = user.desk("requests-model").await.unwrap();
        user.admit("requests-model", &model_reads).await.unwrap();
        let proposals = model.desk("proposals").await.unwrap();
        model.admit("proposals", &user_reads).await.unwrap();
        let archive = Archive::open(&folder.path().join("archive")).unwrap();
        let mut me = User::new(main.clone(), archive);
        let mut seats = Vec::new();
        for name in services {
            let (host, reads) = open(&folder, name).await;
            let calls = format!("calls-{name}");
            let work = user.desk(&calls).await.unwrap();
            user.admit(&calls, &reads).await.unwrap();
            let desk = host.desk("service").await.unwrap();
            host.admit("service", &user_reads).await.unwrap();
            me = me.with_service(name, desk.did());
            seats.push(Seat {
                name: (*name).to_owned(),
                host,
                work,
                desk,
                key: reads.wg_public_key,
            });
        }
        Cast {
            folder,
            user,
            main,
            report,
            requests,
            model,
            model_key: model_reads.wg_public_key,
            proposals,
            seats,
            me: Arc::new(me),
            user_key: user_reads.wg_public_key,
            reading: Mutex::default(),
        }
    }

    /// One of the user's peer's own repos, as the loop and the page
    /// read it.
    pub fn own(&self, desk: &RepoHandle) -> Shelf {
        Shelf::Own(desk.clone(), self.me.asked())
    }

    /// The concierge, reading every repo afresh. It files what it
    /// writes in the user's archive, as it does in the user's peer.
    pub fn concierge(&self) -> Concierge {
        let watch = |host: &Host, did: &str| {
            let (wire, _) = Wire::new(host, &self.user_key, did);
            Watch::start(did, wire, None, quick()).unwrap()
        };
        let mut concierge = Concierge::new(
            self.main.clone(),
            self.me.asked(),
            self.report.clone(),
            self.requests.clone(),
            watch(&self.model, self.proposals.did()),
        );
        concierge = concierge
            .filing(self.me.archive().clone())
            .deciding_with(self.me.deciding());
        for seat in &self.seats {
            let service = watch(&seat.host, seat.desk.did());
            concierge = concierge.with_service(&seat.name, seat.work.clone(), service);
        }
        concierge
    }

    pub fn start_concierge(&self) -> Running<ConciergeError> {
        let concierge = self.concierge();
        assert!(format!("{concierge:?}").contains(self.main.did()));
        Running(tokio::spawn(concierge.run()))
    }

    pub fn start_model(
        &self,
        model: impl Model + 'static,
    ) -> Running<geese::inference::InferenceError> {
        let (wire, _) = Wire::new(&self.user, &self.model_key, self.requests.did());
        let requests = Watch::start(self.requests.did(), wire, None, quick()).unwrap();
        Running(tokio::spawn(
            Inference::new(self.proposals.clone(), model, requests).run(),
        ))
    }

    /// Start every service peer on the stand-in server.
    pub async fn start_services(&self) -> Vec<Running<geese::service::ServiceError>> {
        let mut running = Vec::new();
        for seat in &self.seats {
            let (wire, _) = Wire::new(&self.user, &seat.key, seat.work.did());
            let calls = Watch::start(seat.work.did(), wire, None, quick()).unwrap();
            self.reading.lock().unwrap().push(calls.changes());
            let state = self.folder.path().join(&seat.name);
            let server = Stdio::start(&standin()).await.unwrap();
            let service = Service::new(seat.desk.clone(), server, calls, &state)
                .listening_every(Duration::from_millis(20));
            running.push(Running(tokio::spawn(service.run())));
        }
        running
    }

    /// The user signs rules for every service: each tool named with its
    /// mode, anything else blocked.
    pub async fn rules(&self, tools: &[(&str, &str)]) {
        for seat in &self.seats {
            let tools = tools.iter().map(|(name, mode)| ToolRule {
                name: (*name).to_owned(),
                mode: (*mode).to_owned(),
            });
            let rules = Rules {
                service: seat.desk.did().to_owned(),
                tools: tools.collect(),
                otherwise: MODE_BLOCK.to_owned(),
                created_at: geese::clock::now(),
            };
            self.me.set_rules(&seat.name, &rules).await.unwrap();
        }
    }

    /// The dashboard's interface for the user's peer, served on a
    /// loopback port, and the address to ask it at.
    pub async fn dashboard(&self) -> (Serving, String) {
        let names: Vec<&str> = self.seats.iter().map(|seat| seat.name.as_str()).collect();
        let views = self.views(&names);
        let dashboard = Dashboard::new(self.me.clone(), views).unwrap();
        let at = "127.0.0.1:0".parse().unwrap();
        let serving = geese::dashboard::serve(dashboard, at).await.unwrap();
        let address = format!("http://{}", serving.at());
        (serving, address)
    }

    /// What the dashboard shows: the user's peer's own repos, read
    /// where they are kept, and the other peers' repos, followed. A
    /// service is shown under each of `names`, in the cast's order.
    pub fn views(&self, names: &[&str]) -> Views {
        let mut watches = self.follow().into_iter();
        let mut next = || watches.next().unwrap();
        let proposals = next();
        let seats = names.iter().zip(&self.seats);
        let services = seats.map(|(name, seat)| ServiceView {
            name: (*name).to_owned(),
            work: self.own(&seat.work),
            service: next(),
        });
        Views {
            report: self.own(&self.report),
            model: Some(ModelView {
                requests: self.own(&self.requests),
                proposals,
            }),
            services: services.collect(),
        }
    }

    /// The user's peer follows every repo another peer keeps,
    /// archiving what it reads: the model's, then each service's. The
    /// watches live as long as what is returned.
    pub fn follow(&self) -> Vec<Watch> {
        let mut repos = vec![(&self.model, &self.proposals)];
        for seat in &self.seats {
            repos.push((&seat.host, &seat.desk));
        }
        let follow = repos.into_iter().map(|(host, repo)| {
            let (wire, _) = Wire::new(host, &self.user_key, repo.did());
            self.me.follow(repo.did(), wire, quick()).unwrap()
        });
        follow.collect()
    }

    /// The user asks.
    pub async fn ask(&self, words: &str) -> Ref {
        self.me.ask(words).await.unwrap()
    }

    /// How the work for an ask stands, once `is` holds of it.
    pub async fn work(&self, ask: &Ref, is: impl Fn(&Work) -> bool) -> Work {
        wait_for("the work to get there", async || {
            let repo = self.report.repo().await;
            let record = repo.get_record(Work::NSID, &ask.key()).unwrap()?;
            let work = Work::read(&record).unwrap();
            assert_eq!(&work.ask, ask);
            is(&work).then_some(work)
        })
        .await
    }

    pub async fn ended(&self, ask: &Ref) -> Work {
        self.work(ask, |work| work.state != STATE_WORKING).await
    }

    /// What the model's answer says.
    pub async fn answer(&self, work: &Work) -> InferenceResult {
        let answer = work.answer.as_ref().expect("an answer");
        let repo = self.proposals.repo().await;
        let record = repo.get_record(InferenceResult::NSID, answer.rkey());
        InferenceResult::read(&record.unwrap().unwrap()).unwrap()
    }

    /// Every request the concierge has made of the model, oldest first.
    pub async fn asked(&self) -> Vec<(Ref, InferenceRequest)> {
        let repo = self.requests.repo().await;
        let held = repo.list_records(InferenceRequest::NSID).into_iter();
        let read = held.map(|(rkey, _)| {
            let record = repo.get_record(InferenceRequest::NSID, &rkey).unwrap();
            let record = record.unwrap();
            let named =
                Ref::to(self.requests.did(), InferenceRequest::NSID, &rkey, &record).unwrap();
            (named, InferenceRequest::read(&record).unwrap())
        });
        read.collect()
    }

    /// Every call written in the repo a service reads, oldest first.
    pub async fn calls(&self, seat: usize) -> Vec<(Ref, Call)> {
        let work = &self.seats[seat].work;
        let repo = work.repo().await;
        let held = repo.list_records(Call::NSID).into_iter();
        let read = held.map(|(rkey, _)| {
            let record = repo.get_record(Call::NSID, &rkey).unwrap().unwrap();
            let named = Ref::to(work.did(), Call::NSID, &rkey, &record).unwrap();
            (named, Call::read(&record).unwrap())
        });
        read.collect()
    }

    /// Every call kept in the user's main repo, oldest first: the ones
    /// that wait for the user, and the ones not let through.
    pub async fn kept(&self) -> Vec<(Ref, Call)> {
        let repo = self.main.repo().await;
        let held = repo.list_records(Call::NSID).into_iter();
        let read = held.map(|(rkey, _)| {
            let record = repo.get_record(Call::NSID, &rkey).unwrap().unwrap();
            let named = Ref::to(self.main.did(), Call::NSID, &rkey, &record).unwrap();
            (named, Call::read(&record).unwrap())
        });
        read.collect()
    }

    /// The first call kept in the main repo, once there is one: it
    /// waits for the user, or it was not let through.
    pub async fn first_kept(&self) -> (Ref, Call) {
        wait_for("a call to be kept", async || {
            self.kept().await.into_iter().next()
        })
        .await
    }

    pub async fn first_call(&self, seat: usize) -> (Ref, Call) {
        wait_for("a call", async || self.calls(seat).await.into_iter().next()).await
    }

    /// Wait until a service peer has read the concierge's calls as they
    /// are now, a deletion included.
    pub async fn calls_read(&self, seat: usize) {
        let now = self.seats[seat].work.repo().await.rev().to_owned();
        let reading = self.reading.lock().unwrap()[seat].clone();
        wait_for("the service to read its calls", async || {
            let held = reading.borrow().held.clone()?;
            (held.rev == now).then_some(())
        })
        .await;
    }

    /// The user answers a call.
    pub async fn approve(&self, call: &Ref) {
        self.me.approve(call, true).await.unwrap();
    }

    /// The model peer writes `proposal` as its answer to `request`.
    pub async fn propose(&self, request: &Ref, proposal: &InferenceResult) {
        self.proposals
            .put_record(
                InferenceResult::NSID,
                &request.key(),
                proposal.record().unwrap(),
            )
            .await
            .unwrap();
    }

    /// The concierge's first request to the model, once it is there.
    pub async fn first_request(&self) -> (Ref, InferenceRequest) {
        wait_for("a request", async || self.asked().await.into_iter().next()).await
    }

    /// Every record of every repo, as a reader who verified each holds
    /// them.
    pub async fn records(&self) -> Records {
        let mut records = Records::new();
        let mut repos = vec![&self.main, &self.requests, &self.proposals, &self.report];
        for seat in &self.seats {
            repos.extend([&seat.work, &seat.desk]);
        }
        for repo in repos {
            let mut mirror = RepoMirror::new(repo.did(), KeyResolver);
            let car = repo.repo().await.export_car().unwrap();
            mirror.load_checkpoint(&car).await.unwrap();
            custody::read(&mirror, &mut records).unwrap();
        }
        records
    }
}

pub fn says(request: &Ref, finish: &str, calls: &[(&str, &str)]) -> InferenceResult {
    let calls = calls.iter().map(|(id, name)| ProposedCall {
        id: (*id).to_owned(),
        name: (*name).to_owned(),
        arguments: "{}".to_owned(),
    });
    InferenceResult {
        request: request.clone(),
        model: "scripted".to_owned(),
        text: Some("So far.".to_owned()),
        calls: calls.collect(),
        finish: finish.to_owned(),
        error: None,
        created_at: geese::clock::now(),
    }
}
