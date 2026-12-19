//! The gate: nothing is written where a service reads unless the
//! user's rules, as they stand at that moment, let it through.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "a test fails by panicking"
)]

use std::sync::Arc;

use fastatp::authz::MemoryWireGuard;
use fastatp::lexicon::Lexicon;
use fastatp::server::RepoHandle;
use geese::archive::Archive;
use geese::gate::{Gate, GateError, Passed};
use geese::host::Host;
use geese::records::{Call, InferenceResult, Record, Ref, Tool};
use geese::rules::{Approval, MODE_ALLOW, MODE_ASK, MODE_BLOCK, Refusal, Rules, ToolRule};

const WHEN: &str = "2026-12-18T09:30:00.000Z";
const CID: &str = "bafyreidfayvfuwqa7qlnopdjiqrxzs6blmoeu4rujcjtnci5beludirz2a";

/// A user's peer with one service behind its gate.
struct Bench {
    folder: tempfile::TempDir,
    main: RepoHandle,
    calls: RepoHandle,
    /// The service: the DID of the repo it writes.
    service: String,
    gate: Gate,
}

impl Bench {
    async fn new() -> Bench {
        let folder = tempfile::tempdir().unwrap();
        let interface = Arc::new(MemoryWireGuard::new());
        let host = Host::open(&folder.path().join("user"), interface)
            .await
            .unwrap();
        let main = host.desk("main").await.unwrap();
        let calls = host.desk("calls-fetch").await.unwrap();
        // any repo's DID will do for the service's own
        let service = host.desk("stand-in").await.unwrap().did().to_owned();
        let archive = Archive::open(&folder.path().join("archive")).unwrap();
        let gate = Gate::new(main.clone())
            .with_service("fetch", &service, calls.clone())
            .filing(archive);
        Bench {
            folder,
            main,
            calls,
            service,
            gate,
        }
    }

    fn call(&self, tool: &str) -> Call {
        let named = |did: &str, collection: &str, rkey: &str| Ref {
            uri: format!("at://{did}/{collection}/{rkey}"),
            cid: CID.to_owned(),
        };
        Call {
            proposal: named(self.main.did(), InferenceResult::NSID, "p"),
            id: "call-1".to_owned(),
            tool: named(&self.service, Tool::NSID, tool),
            name: tool.to_owned(),
            arguments: "{}".to_owned(),
            created_at: WHEN.to_owned(),
        }
    }

    /// The user signs rules: `read` allowed, `send` asked about,
    /// `delete` blocked, and anything else as `otherwise` says.
    async fn rules(&self, otherwise: &str) {
        let rule = |name: &str, mode: &str| ToolRule {
            name: name.to_owned(),
            mode: mode.to_owned(),
        };
        let rules = Rules {
            service: self.service.clone(),
            tools: vec![
                rule("read", MODE_ALLOW),
                rule("send", MODE_ASK),
                rule("delete", MODE_BLOCK),
            ],
            otherwise: otherwise.to_owned(),
            created_at: WHEN.to_owned(),
        };
        self.main
            .put_record(
                Rules::NSID,
                Rules::key(&self.service),
                rules.record().unwrap(),
            )
            .await
            .unwrap();
    }

    async fn answer(&self, call: &Ref, approved: bool) {
        let approval = Approval {
            call: call.clone(),
            approved,
            created_at: WHEN.to_owned(),
        };
        self.main
            .put_record(
                Approval::NSID,
                &Approval::key(call),
                approval.record().unwrap(),
            )
            .await
            .unwrap();
    }

    async fn commit(&self, tool: &str) -> Passed {
        self.gate
            .commit_to_service("fetch", "3lcall", &self.call(tool))
            .await
            .unwrap()
    }

    /// How many calls are where the service reads.
    async fn sent(&self) -> usize {
        self.gate.written("fetch").await.unwrap().len()
    }
}

fn reason(passed: &Passed) -> &str {
    match passed {
        Passed::Refused { said, .. } => &said.reason,
        other => panic!("not refused: {other:?}"),
    }
}

#[tokio::test]
async fn with_no_rules_nothing_is_written_to_the_service() {
    let bench = Bench::new().await;
    let before = bench.calls.repo().await.rev().to_owned();

    let passed = bench.commit("read").await;

    assert_eq!(reason(&passed), "no-rules");
    // the repo the service reads has not changed at all
    assert_eq!(bench.calls.repo().await.rev(), before);
    // the call and why it went nowhere are in the user's own repo
    let kept = bench.gate.kept().await;
    assert_eq!(kept.len(), 1);
    let Passed::Refused { refusal, said } = passed else {
        unreachable!()
    };
    assert_eq!((refusal.did(), &said.call), (bench.main.did(), &kept[0].0));
    assert_eq!(refusal.collection(), Refusal::NSID);
}

#[tokio::test]
async fn a_tool_the_user_allowed_is_written_straight_through() {
    let bench = Bench::new().await;
    bench.rules(MODE_BLOCK).await;

    let passed = bench.commit("read").await;

    let Passed::Written(at) = passed else {
        panic!("{passed:?}")
    };
    assert_eq!(at.did(), bench.calls.did());
    assert_eq!(bench.gate.written("fetch").await.unwrap()[0].0, at);
    assert!(bench.gate.kept().await.is_empty());
    assert_eq!(bench.gate.calls_did("fetch").unwrap(), bench.calls.did());
}

#[tokio::test]
async fn a_tool_that_asks_waits_in_the_main_repo_then_does_as_the_user_says() {
    let bench = Bench::new().await;
    bench.rules(MODE_BLOCK).await;

    let Passed::Held(kept) = bench.commit("send").await else {
        panic!("not held")
    };
    assert_eq!(kept.did(), bench.main.did());
    assert_eq!(bench.sent().await, 0);
    // looked at again with no answer, it still waits
    let again = bench.gate.settle("fetch", &kept).await.unwrap();
    assert_eq!(again, Passed::Held(kept.clone()));
    assert!(bench.gate.waits(&kept).await.unwrap());

    bench.answer(&kept, true).await;
    let Passed::Written(sent) = bench.gate.settle("fetch", &kept).await.unwrap() else {
        panic!("not written")
    };

    // the same record under the same key, now where the service reads
    assert_eq!((sent.rkey(), &sent.cid), (kept.rkey(), &kept.cid));
    assert_eq!(sent.did(), bench.calls.did());
    assert_eq!(bench.sent().await, 1);
}

#[tokio::test]
async fn a_no_from_the_user_is_a_refusal_and_stays_one() {
    let bench = Bench::new().await;
    bench.rules(MODE_BLOCK).await;
    let Passed::Held(kept) = bench.commit("send").await else {
        panic!("not held")
    };

    bench.answer(&kept, false).await;
    let passed = bench.gate.settle("fetch", &kept).await.unwrap();

    assert_eq!(reason(&passed), "denied");
    // a yes that comes after does not undo it
    bench.answer(&kept, true).await;
    let later = bench.gate.settle("fetch", &kept).await.unwrap();
    assert_eq!(later, passed);
    assert_eq!(bench.sent().await, 0);
}

#[tokio::test]
async fn a_blocked_tool_is_never_written_whatever_the_user_approved() {
    let bench = Bench::new().await;
    bench.rules(MODE_ASK).await;

    let passed = bench.commit("delete").await;

    assert_eq!(reason(&passed), "blocked");
    assert_eq!(bench.sent().await, 0);
}

#[tokio::test]
async fn a_tool_the_rules_do_not_name_goes_by_what_they_say_of_the_rest() {
    let bench = Bench::new().await;

    bench.rules(MODE_ASK).await;
    assert!(matches!(bench.commit("new_tool").await, Passed::Held(_)));
    bench.rules(MODE_BLOCK).await;
    assert_eq!(reason(&bench.commit("new_tool").await), "blocked");
    bench.rules(MODE_ALLOW).await;
    assert!(matches!(bench.commit("new_tool").await, Passed::Written(_)));
}

#[tokio::test]
async fn the_rules_are_read_again_before_a_yes_is_acted_on() {
    let bench = Bench::new().await;
    bench.rules(MODE_BLOCK).await;
    let Passed::Held(kept) = bench.commit("send").await else {
        panic!("not held")
    };
    bench.answer(&kept, true).await;

    // the user deletes the rules before the yes is acted on
    bench
        .main
        .delete_record(Rules::NSID, Rules::key(&bench.service))
        .await
        .unwrap();
    let passed = bench.gate.settle("fetch", &kept).await.unwrap();

    assert_eq!(reason(&passed), "no-rules");
    assert_eq!(bench.sent().await, 0);
}

#[tokio::test]
async fn an_approval_of_another_call_is_no_answer() {
    let bench = Bench::new().await;
    bench.rules(MODE_BLOCK).await;
    let Passed::Held(kept) = bench.commit("send").await else {
        panic!("not held")
    };
    // an answer kept under this call's key that names the call as it
    // was before it changed
    let mut changed = kept.clone();
    changed.cid = CID.to_owned();
    let approval = Approval {
        call: changed,
        approved: true,
        created_at: WHEN.to_owned(),
    };
    bench
        .main
        .put_record(
            Approval::NSID,
            &Approval::key(&kept),
            approval.record().unwrap(),
        )
        .await
        .unwrap();

    let passed = bench.gate.settle("fetch", &kept).await.unwrap();

    assert_eq!(passed, Passed::Held(kept));
    assert_eq!(bench.sent().await, 0);
}

#[tokio::test]
async fn a_call_taken_back_is_not_let_through_by_a_yes_that_comes_late() {
    let bench = Bench::new().await;
    bench.rules(MODE_BLOCK).await;
    let Passed::Held(kept) = bench.commit("send").await else {
        panic!("not held")
    };

    bench.gate.take_back("fetch", &kept).await.unwrap();
    // taking back what is gone is nothing
    bench.gate.take_back("fetch", &kept).await.unwrap();
    bench.answer(&kept, true).await;
    let passed = bench.gate.settle("fetch", &kept).await.unwrap();

    // it does not wait any more: it is gone, and was never written
    assert_eq!(passed, Passed::Gone);
    assert!(!bench.gate.waits(&kept).await.unwrap());
    assert_eq!(bench.sent().await, 0);
    assert!(bench.gate.kept().await.is_empty());
}

#[tokio::test]
async fn a_call_already_written_can_be_taken_back_from_the_service() {
    let bench = Bench::new().await;
    bench.rules(MODE_BLOCK).await;
    let Passed::Written(sent) = bench.commit("read").await else {
        panic!("not written")
    };

    // named as it was before it changed, it is not the call there now
    let mut stale = sent.clone();
    stale.cid = CID.to_owned();
    bench.gate.take_back("fetch", &stale).await.unwrap();
    assert_eq!(bench.sent().await, 1);

    bench.gate.take_back("fetch", &sent).await.unwrap();

    assert_eq!(bench.sent().await, 0);
}

#[tokio::test]
async fn rules_kept_for_one_service_and_naming_another_are_not_its_rules() {
    let bench = Bench::new().await;
    let rules = Rules {
        service: bench.main.did().to_owned(),
        tools: Vec::new(),
        otherwise: MODE_ALLOW.to_owned(),
        created_at: WHEN.to_owned(),
    };
    bench
        .main
        .put_record(
            Rules::NSID,
            Rules::key(&bench.service),
            rules.record().unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(reason(&bench.commit("read").await), "no-rules");
}

#[tokio::test]
async fn a_service_that_is_not_behind_the_gate_is_not_written_to() {
    let bench = Bench::new().await;
    bench.rules(MODE_ALLOW).await;

    let refused = bench
        .gate
        .commit_to_service("mail", "3lcall", &bench.call("read"))
        .await;

    assert!(matches!(refused, Err(GateError::NoService(name)) if name == "mail"));
    assert!(bench.gate.written("mail").await.is_err());
    assert!(format!("{:?}", bench.gate).contains("fetch"));
    assert_eq!(bench.gate.main(), bench.main.did());
}

#[tokio::test]
async fn a_call_whose_proof_cannot_be_filed_is_not_left_where_the_service_reads() {
    let bench = Bench::new().await;
    bench.rules(MODE_BLOCK).await;
    // where proofs of the calls go, something is in the way
    let folder = bench.folder.path().join("archive").join(bench.calls.did());
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::write(&folder, "not a folder").unwrap();

    let refused = bench
        .gate
        .commit_to_service("fetch", "3lcall", &bench.call("read"))
        .await;

    assert!(matches!(refused, Err(GateError::Write(_))), "{refused:?}");
    assert_eq!(bench.sent().await, 0);
}

#[tokio::test]
async fn looking_at_a_call_that_was_approved_does_not_send_it() {
    let bench = Bench::new().await;
    bench.rules(MODE_BLOCK).await;
    let Passed::Held(kept) = bench.commit("send").await else {
        panic!("not held")
    };
    bench.answer(&kept, true).await;

    // work that stops asks only whether the call still waits
    assert!(bench.gate.waits(&kept).await.unwrap());
    bench.gate.take_back("fetch", &kept).await.unwrap();

    assert_eq!(bench.sent().await, 0);
    assert_eq!(
        bench.gate.settle("fetch", &kept).await.unwrap(),
        Passed::Gone
    );
}

#[tokio::test]
async fn the_gate_waits_for_the_user_to_finish_changing_their_mind() {
    let bench = Bench::new().await;
    bench.rules(MODE_ALLOW).await;
    let lock = Arc::new(tokio::sync::Mutex::new(()));
    let Bench {
        gate,
        main,
        service,
        calls,
        folder: _folder,
    } = bench;
    let call = Call {
        proposal: Ref {
            uri: format!("at://{}/{}/p", main.did(), InferenceResult::NSID),
            cid: CID.to_owned(),
        },
        id: "call-1".to_owned(),
        tool: Ref {
            uri: format!("at://{service}/{}/read", Tool::NSID),
            cid: CID.to_owned(),
        },
        name: "read".to_owned(),
        arguments: "{}".to_owned(),
        created_at: WHEN.to_owned(),
    };
    let gate = Arc::new(gate.deciding_with(lock.clone()));

    // the user holds the lock while they delete the rules
    let changing = lock.lock().await;
    let writing = {
        let gate = gate.clone();
        tokio::spawn(async move { gate.commit_to_service("fetch", "3lcall", &call).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(!writing.is_finished());
    main.delete_record(Rules::NSID, Rules::key(&service))
        .await
        .unwrap();
    drop(changing);

    // the gate reads the rules only now, and they are gone
    let passed = writing.await.unwrap().unwrap();
    assert_eq!(reason(&passed), "no-rules");
    assert!(calls.repo().await.list_records(Call::NSID).is_empty());
}

#[tokio::test]
async fn taking_back_leaves_a_refused_call_in_the_trail_and_clears_one_let_through() {
    let bench = Bench::new().await;
    bench.rules(MODE_BLOCK).await;
    // refused: it stays where it is, with why
    let refused = bench.commit("delete").await;
    let Passed::Refused { said, .. } = &refused else {
        panic!("not refused")
    };
    bench.gate.take_back("fetch", &said.call).await.unwrap();
    assert_eq!(bench.gate.kept().await.len(), 1);
    bench
        .main
        .delete_record(Call::NSID, said.call.rkey())
        .await
        .unwrap();

    // let through and still kept: taken back by the address it waited
    // at, it goes from where the service reads too
    let Passed::Held(kept) = bench.commit("send").await else {
        panic!("not held")
    };
    let record = bench.call("send").record().unwrap();
    bench
        .calls
        .put_record(Call::NSID, kept.rkey(), record)
        .await
        .unwrap();
    assert_eq!(bench.sent().await, 1);

    bench.gate.take_back("fetch", &kept).await.unwrap();

    assert_eq!(bench.sent().await, 0);
    assert!(bench.gate.kept().await.is_empty());
}
