//! P8-4 §6 store-level tests of the `ci` phase. The task reaches `ci` by replaying the contract
//! fixtures (each prefix ends at the state the test names), so no `gh` or git process runs.
//! Every store is replayed into a fresh one at the end.
//!
//! The publish gate (`pr → ci`) runs in a `TaskService` over `common/pr_fx.rs`: a task taken to
//! `pr` by events, and P7-3's fake `gh` (no real `gh`, no network, no token). So does the CI watch,
//! which reads the PR and its checks through the same fake.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agentdock_core::attention::{derive_attention, AttentionReason};
use agentdock_core::metrics::{decode_events, task_metrics};
use agentdock_core::payload::check::CheckFinishState;
use agentdock_core::payload::common::{
    AcpPermissionContext, AcpPermissionOption, AcpPermissionOptionKind, Failure,
};
use agentdock_core::payload::operation::{FailureEffect, ReconcileFinding};
use agentdock_core::payload::{
    ApprovalRequestedPayload, CheckFinishedPayload, CheckStartedPayload,
};
use agentdock_core::{
    acp_permission_fingerprint, ActorKind, ApprovalId, ApprovalReturnState, ApprovalScope,
    ApprovalSource, AuthorityId, CheckId, CheckOrigin, CheckState, EventBody, EventEnvelope,
    OperationKind, OperationState, PolicyClass, ProjectId, Redaction, SessionState, SessionTrigger,
    TaskId, TaskState, TaskTrigger, Timestamp,
};
use agentdock_integrations::github::read::{CiBucket, CiCheck, CiSnapshot, CiVerdict, PrState};
use agentdock_orchestrator::tasks::{
    accept_event, accept_refusal, batch_for_ci_integration, ci_round, diff_ci_checks,
    execute_batch, known_ci_checks, project_phase, ActionReason, AppendBatch, AppendExecution,
    CiCheckView, CiDecision, CiEventPlan, CiFlowState, CiIntegrationOutcome, CiObservation,
    CiStatus, CiWatchState, EventAppendContext, KnownCheck, OpenOperation, PhaseInputs,
    PhaseOutcome, PhaseView, PrCiStatusView, PublishBlocker, RecordedPr, StayReason, StoreSink,
    TestHookFn,
};
use agentdock_orchestrator::{EffectOutcome, GuardError, TaskError, TaskTestHooks, UserDecision};
use agentdock_store::{CheckRow, OpenOptions, Store};
use common::pr_fx::{
    checks, held, no_checks, pull, sha, times, PrFx, CHECK_FIELDS, CHECK_LINK, REPO,
};
use common::task_fx::{
    git_ok, is_task_change, prompt_text, prompts, runtime, session_change as session_moved,
    task_change_to, task_changes, tc, Fx as TaskFx, Opts, LONG,
};
use common::{
    all_events, append_to, assert_replays, force_kill_image, migrate_own_db, seed_db,
    session_change, task_change, TempDir,
};
use serde_json::json;

const SHA: &str = "2222222222222222222222222222222222222222";
/// 01: line 52 is T34, the task's first stay in `ci`, with no check yet.
const HAPPY: &str = "01-happy-path-pr.jsonl";
/// 06: 40 T34, 43 T38 (`ci → running`), 49 the repair session runs a turn.
const SENT_BACK: &str = "06-crash-unknown-push.jsonl";
/// 09: 57 T34, 60 T41 (paused), 63 T08 (resumed), 68 T40 (approval detour), 70 T19 (back).
const EDGES: &str = "09-pr-ci-edges.jsonl";

struct Fx {
    store: Arc<Store>,
    project: ProjectId,
    task: TaskId,
    rest: std::vec::IntoIter<EventEnvelope>,
    /// Last: the store is closed before the directory is removed.
    _dir: TempDir,
}

impl Fx {
    /// The first `lines` lines of a contract fixture.
    fn at(fixture: &str, lines: usize) -> Fx {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/contracts/fixtures")
            .join(fixture);
        let events: Vec<EventEnvelope> = std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let last = events[lines - 1].clone();
        let dir = TempDir::new("ci-store");
        let path = dir.path().join("事件 store.db");
        seed_db(&path);
        let store = Store::open(OpenOptions {
            path,
            authority: AuthorityId::local(),
        })
        .unwrap();
        let mut fx = Fx {
            store: Arc::new(store),
            project: last.project_id.unwrap(),
            task: last.task_id.unwrap(),
            rest: events.into_iter(),
            _dir: dir,
        };
        fx.replay(lines);
        fx
    }

    /// The next `lines` lines of the fixture. Only before this test appended events of its own.
    fn replay(&mut self, lines: usize) {
        let next = self.rest.by_ref().take(lines);
        self.store.replay_fixture_events(next).unwrap();
    }

    fn state(&self) -> TaskState {
        self.store.task(&self.task).unwrap().unwrap().state
    }

    fn round(&self) -> Option<i64> {
        self.store.transact(|tx| ci_round(tx, &self.task)).unwrap()
    }

    fn sink(&self) -> StoreSink {
        StoreSink::new(
            Arc::clone(&self.store),
            self.task.clone(),
            self.round().expect("the task is in ci"),
        )
    }

    fn known(&self, round: i64) -> BTreeMap<String, KnownCheck> {
        self.store
            .transact(|tx| known_ci_checks(tx, &self.task, round))
            .unwrap()
    }

    fn ctx(&self) -> EventAppendContext {
        EventAppendContext {
            authority: self.store.authority().clone(),
            project_id: self.project.clone(),
            task_id: self.task.clone(),
            redaction: Redaction {
                policy_version: 1,
                applied_rules: Vec::new(),
            },
            now: Timestamp::now(),
        }
    }

    fn batch(&self, plans: Vec<CiEventPlan>, known: &BTreeMap<String, KnownCheck>) -> AppendBatch {
        let outcome = CiIntegrationOutcome {
            observation: CiObservation {
                status: CiStatus::Pending,
                plans,
                decision: CiDecision::None,
            },
            phase: PhaseOutcome::Stay {
                reason: StayReason::CiPending,
            },
        };
        batch_for_ci_integration(&self.ctx(), &outcome, known).unwrap()
    }

    /// One poll: what the store lacks of `rows` is appended through `sink`.
    fn poll(&self, sink: &mut StoreSink, round: i64, rows: &[CiCheck]) -> AppendExecution {
        let known = self.known(round);
        let batch = self.batch(diff_ci_checks(&known, &snapshot(rows)), &known);
        execute_batch(batch, sink)
    }

    fn check_states(&self) -> Vec<(String, CheckState)> {
        let mut rows = self.store.checks_of(&self.task).unwrap();
        rows.retain(|c| c.origin == agentdock_core::CheckOrigin::Ci);
        rows.sort_by_key(|c| c.started_seq);
        rows.into_iter().map(|c| (c.name, c.state)).collect()
    }

    fn head(&self) -> u64 {
        self.store.head_seq(&AuthorityId::local()).unwrap()
    }
}

fn row(workflow: Option<&str>, name: &str, bucket: CiBucket) -> CiCheck {
    CiCheck {
        name: name.into(),
        workflow: workflow.map(str::to_owned),
        bucket,
        link: Some("https://github.com/example/repo/actions/runs/7".into()),
    }
}

fn snapshot(rows: &[CiCheck]) -> CiSnapshot {
    CiSnapshot {
        head_sha: SHA.into(),
        checks: rows.to_vec(),
        verdict: CiVerdict::Pending,
    }
}

fn start(name: &str) -> CiEventPlan {
    CiEventPlan::Start {
        key: name.into(),
        name: name.into(),
        url: None,
    }
}

fn is_appended(e: &AppendExecution) -> bool {
    matches!(e, AppendExecution::Appended { .. })
}

fn is_refused(e: &AppendExecution) -> bool {
    matches!(e, AppendExecution::Refused { .. })
}

#[test]
fn sink_appends_checks_as_integration_with_the_label_and_link() {
    let fx = Fx::at(HAPPY, 52);
    let (mut sink, mark) = (fx.sink(), fx.head());
    let round = fx.round().unwrap();

    let pending = [row(Some("ci"), "build", CiBucket::Pending)];
    let done = fx.poll(&mut sink, round, &pending);
    let AppendExecution::Appended {
        envelopes,
        started_checks,
        ..
    } = done
    else {
        panic!("{done:?}");
    };
    assert_eq!(envelopes.len(), 1);
    assert_eq!(envelopes[0].seq, mark + 1, "the stored envelope");
    assert_eq!(started_checks[0].0, "ci / build");
    assert!(!sink.left_round());

    let passed = [row(Some("ci"), "build", CiBucket::Pass)];
    assert!(is_appended(&fx.poll(&mut sink, round, &passed)));
    let new: Vec<_> = all_events(&fx.store)
        .into_iter()
        .filter(|e| e.seq > mark)
        .collect();
    assert!(new.iter().all(|e| e.actor.kind == ActorKind::Integration));
    let [EventBody::CheckStarted(s), EventBody::CheckFinished(f)] =
        [new[0].body().unwrap(), new[1].body().unwrap()]
    else {
        panic!("{new:?}");
    };
    assert_eq!(s.name, "ci / build");
    assert_eq!(s.external_url, pending[0].link);
    assert_eq!(f.check_id, s.check_id);
    assert_eq!(f.state, CheckFinishState::Passed);
    assert_eq!(fx.state(), TaskState::Ci);
    assert_replays(&fx.store);
}

#[test]
fn sink_writes_a_batch_in_one_transaction() {
    let fx = Fx::at(HAPPY, 52);
    let (mut sink, before) = (fx.sink(), fx.head());
    // The projector refuses the second event: that check never started.
    let missing = BTreeMap::from([(
        "ci / lint".to_owned(),
        KnownCheck {
            check_id: CheckId::generate(),
            finished: false,
            failed: false,
        },
    )]);
    let finish = CiEventPlan::Finish {
        key: "ci / lint".into(),
        state: CheckFinishState::Passed,
    };
    let batch = fx.batch(vec![start("ci / build"), finish], &missing);
    assert_eq!(batch.events.len(), 2);

    assert!(is_refused(&execute_batch(batch, &mut sink)));
    assert_eq!(fx.head(), before);
    assert!(fx.check_states().is_empty());
    assert!(!sink.left_round(), "the task is still in this stay in ci");

    let retry = fx.batch(vec![start("ci / build")], &BTreeMap::new());
    assert!(is_appended(&execute_batch(retry, &mut sink)));
    assert_replays(&fx.store);
}

#[test]
fn sink_refuses_after_the_task_left_ci() {
    let mut fx = Fx::at(EDGES, 57);
    let mut sink = fx.sink();
    fx.replay(3);
    assert_eq!(fx.state(), TaskState::Interrupted);
    assert_eq!(fx.round(), None);
    let before = fx.head();

    let batch = fx.batch(vec![start("ci / test")], &BTreeMap::new());
    assert!(is_refused(&execute_batch(batch, &mut sink)));
    assert!(sink.left_round());
    assert_eq!(fx.head(), before);

    // Without the sink the store takes the same event: it does not look at the task's state.
    let batch = fx.batch(vec![start("ci / test")], &BTreeMap::new());
    fx.store
        .transact(|tx| {
            for e in batch.events {
                tx.append(e)?;
            }
            Ok(())
        })
        .unwrap();
}

#[test]
fn sink_refuses_an_older_stay_in_ci() {
    let mut fx = Fx::at(EDGES, 57);
    let (mut old, old_round) = (fx.sink(), fx.round().unwrap());
    fx.replay(6);
    assert_eq!(fx.state(), TaskState::Ci);
    let new_round = fx.round().unwrap();
    assert!(new_round > old_round);
    let before = fx.head();

    let batch = fx.batch(vec![start("ci / test")], &BTreeMap::new());
    assert!(is_refused(&execute_batch(batch, &mut old)));
    assert!(old.left_round());
    assert_eq!(fx.head(), before);

    let batch = fx.batch(vec![start("ci / test")], &BTreeMap::new());
    assert!(is_appended(&execute_batch(batch, &mut fx.sink())));
    assert_replays(&fx.store);
}

/// An approval inside `ci` keeps the stay: nothing is written meanwhile, and the same sink works
/// again afterwards.
#[test]
fn an_approval_detour_refuses_without_ending_the_stay() {
    let mut fx = Fx::at(EDGES, 65);
    let (mut sink, round) = (fx.sink(), fx.round().unwrap());
    fx.replay(3);
    assert_eq!(fx.state(), TaskState::AwaitingApproval);
    let before = fx.head();
    let batch = fx.batch(vec![start("ci / test")], &BTreeMap::new());
    assert!(is_refused(&execute_batch(batch, &mut sink)));
    assert!(!sink.left_round());
    assert_eq!(fx.head(), before);

    fx.replay(2);
    assert_eq!(fx.round(), Some(round));
    let batch = fx.batch(vec![start("ci / test")], &BTreeMap::new());
    assert!(is_appended(&execute_batch(batch, &mut sink)));
}

/// `entered_ci_seq` keeps its value after T38, so an approval of the *repair turn* looks like the
/// detour above except for the state it returns to.
#[test]
fn an_approval_after_the_send_back_ends_the_stay() {
    let mut fx = Fx::at(SENT_BACK, 40);
    let mut sink = fx.sink();
    fx.replay(9);
    let session = all_events(&fx.store).last().unwrap().session_id.clone();
    let session = session.expect("line 49 is a session event");
    assert_eq!(fx.state(), TaskState::Running);
    let (approval, tool_call_id) = (ApprovalId::generate(), "call-1".to_owned());
    let requested = EventBody::ApprovalRequested(ApprovalRequestedPayload {
        approval_id: approval.clone(),
        source: ApprovalSource::AcpPermission,
        operation_kind: "tool_call".into(),
        classified_kind: Some(PolicyClass::Command),
        operation_fingerprint: acp_permission_fingerprint(&tool_call_id, "cargo test"),
        operation_id: None,
        title: "cargo test".into(),
        scope: ApprovalScope::Once,
        return_state: Some(ApprovalReturnState::Running),
        acp: Some(AcpPermissionContext {
            tool_call_id,
            options: vec![AcpPermissionOption {
                option_id: "allow".into(),
                name: Some("Allow".into()),
                kind: AcpPermissionOptionKind::AllowOnce,
            }],
        }),
        expires_at: None,
        request_kind: None,
    });
    let mut s10 = session_change(
        SessionState::Active,
        SessionState::AwaitingPermission,
        SessionTrigger::PermissionRequested,
    );
    s10.approval_id = Some(approval.clone());
    let mut t12 = task_change(
        TaskState::Running,
        TaskState::AwaitingApproval,
        TaskTrigger::ApprovalRequested,
    );
    t12.approval_id = Some(approval);
    t12.return_state = Some(ApprovalReturnState::Running);
    append_to(
        &fx.store,
        &fx.project,
        &fx.task,
        Some(&session),
        ActorKind::Adapter,
        vec![
            requested,
            EventBody::SessionStateChanged(s10),
            EventBody::TaskStateChanged(t12),
        ],
    )
    .unwrap();
    assert_eq!(fx.state(), TaskState::AwaitingApproval);

    let batch = fx.batch(vec![start("ci / test")], &BTreeMap::new());
    assert!(is_refused(&execute_batch(batch, &mut sink)));
    assert!(sink.left_round());
}

/// T38, T39, T41 and T42 end sessions too (`phase_exit`): the sink takes check events only, and
/// only of its own task.
#[test]
fn sink_takes_only_check_events_of_its_task() {
    let fx = Fx::at(HAPPY, 52);
    let (mut sink, round, before) = (fx.sink(), fx.round().unwrap(), fx.head());
    let mut accept = fx.batch(
        diff_ci_checks(
            &BTreeMap::new(),
            &snapshot(&[row(Some("ci"), "build", CiBucket::Pass)]),
        ),
        &BTreeMap::new(),
    );
    accept.events.push(accept_event(&fx.ctx()));
    assert!(is_refused(&execute_batch(accept, &mut sink)));
    assert!(!sink.left_round());

    let mut other = StoreSink::new(Arc::clone(&fx.store), TaskId::generate(), round);
    let batch = fx.batch(vec![start("ci / build")], &BTreeMap::new());
    assert!(is_refused(&execute_batch(batch, &mut other)));
    assert_eq!(fx.head(), before);
    assert_eq!(fx.state(), TaskState::Ci);
}

#[test]
fn known_checks_are_rebuilt_from_the_store() {
    // An `errored` run of `ci / build` belongs to the first stay in `ci`.
    let fx = Fx::at(EDGES, 63);
    let (mut sink, round) = (fx.sink(), fx.round().unwrap());
    assert_eq!(fx.check_states().len(), 1);
    assert!(fx.known(round).is_empty());

    let rows = [
        row(Some("A"), "build", CiBucket::Pass),
        row(Some("B"), "build", CiBucket::Pending),
        row(None, "legacy", CiBucket::Fail),
        // `push` and `pull_request` runs of one workflow.
        row(Some("ci"), "test", CiBucket::Pass),
        row(Some("ci"), "test", CiBucket::Pending),
        row(Some("ci"), "docs", CiBucket::Skipping),
    ];
    let started = match fx.poll(&mut sink, round, &rows) {
        AppendExecution::Appended { started_checks, .. } => started_checks,
        other => panic!("{other:?}"),
    };
    let known = fx.known(round);
    let finished: Vec<(&str, bool)> = known
        .iter()
        .map(|(label, k)| (label.as_str(), k.finished))
        .collect();
    assert_eq!(
        finished,
        [
            ("A / build", true),
            ("B / build", false),
            ("ci / test", false),
            ("legacy", true)
        ]
    );
    for (label, id) in &started {
        assert_eq!(&known[label].check_id, id);
    }

    // A flow rebuilt after a restart writes nothing for what it already recorded.
    let mut flow = CiFlowState::new(SHA);
    flow.set_known(known);
    assert_eq!(flow.expected_head(), SHA);
    assert!(flow.observe_snapshot(&snapshot(&rows)).plans.is_empty());

    // A rerun: the latest run is the known one.
    let rerun = [row(None, "legacy", CiBucket::Pending)];
    assert!(is_appended(&fx.poll(&mut sink, round, &rerun)));
    let latest = &fx.known(round)["legacy"];
    assert!(!latest.finished);
    assert!(started.iter().all(|(_, id)| *id != latest.check_id));
    assert_replays(&fx.store);
}

/// `state-machines.md` counts `ci` checks only; a local check can have any name.
#[test]
fn a_local_check_is_not_a_known_ci_check() {
    let fx = Fx::at(HAPPY, 52);
    let (mut sink, round) = (fx.sink(), fx.round().unwrap());
    let local = EventBody::CheckStarted(CheckStartedPayload {
        check_id: CheckId::generate(),
        name: "ci / build".into(),
        origin: CheckOrigin::Local,
        command: Some(vec!["cargo".into(), "test".into()]),
        cwd: Some(".".into()),
        external_url: None,
    });
    let actor = ActorKind::Orchestrator;
    append_to(&fx.store, &fx.project, &fx.task, None, actor, vec![local]).unwrap();
    assert!(fx.known(round).is_empty());

    // Taken for the CI check, the local one would be finished with GitHub's result.
    let passed = [row(Some("ci"), "build", CiBucket::Pass)];
    assert!(is_appended(&fx.poll(&mut sink, round, &passed)));
    let states = [("ci / build".to_owned(), CheckState::Passed)];
    assert_eq!(fx.check_states(), states);
    let rows = fx.store.checks_of(&fx.task).unwrap();
    let running = rows.iter().filter(|c| c.state == CheckState::Running);
    assert_eq!(
        running.map(|c| c.origin).collect::<Vec<_>>(),
        [CheckOrigin::Local]
    );
}

/// The projection refuses exactly when the store would: a failed run of this stay in `ci` counts
/// although a later run of the same check passed.
#[test]
fn a_failed_run_blocks_accept_after_a_green_rerun() {
    let fx = Fx::at(HAPPY, 52);
    let (mut sink, round) = (fx.sink(), fx.round().unwrap());
    for bucket in [CiBucket::Fail, CiBucket::Pending, CiBucket::Pass] {
        let rows = [row(Some("ci"), "build", bucket)];
        assert!(is_appended(&fx.poll(&mut sink, round, &rows)));
    }
    let name = || "ci / build".to_owned();
    assert_eq!(
        fx.check_states(),
        [(name(), CheckState::Failed), (name(), CheckState::Passed)]
    );

    let checks = fx.store.checks_of(&fx.task).unwrap();
    let view = project_phase(&PhaseInputs {
        task_state: fx.state(),
        return_state: None,
        checks: &checks,
        entered_ci_seq: u64::try_from(round).ok(),
        live_status: Some(&CiStatus::Success),
        publish_blockers: None,
    });
    assert_eq!(accept_refusal(&view), Some(ActionReason::EarlierFailure));

    let refused = fx
        .store
        .transact(|tx| tx.append(accept_event(&fx.ctx())))
        .unwrap_err()
        .to_string();
    assert!(refused.contains("CiChecksPassed"), "{refused}");
    assert_eq!(fx.state(), TaskState::Ci);
}

// ---- the publish gate (`pr → ci`) ---------------------------------------------------------------

/// The file a [`held`] read of the pull request waits for.
const ANSWER: &str = "answer-pull";
const PULL_12: &str = "repos/o/r/pulls/12";

type Gate = Result<Result<(), Vec<PublishBlocker>>, TaskError>;

async fn gate(fx: &PrFx) -> Gate {
    fx.svc().publish_gate(&fx.task).await
}

fn spawn_gate(fx: &PrFx) -> tokio::task::JoinHandle<Gate> {
    let (svc, task) = (fx.svc().clone(), fx.task.clone());
    tokio::spawn(async move { svc.publish_gate(&task).await })
}

fn head_seq(fx: &PrFx) -> u64 {
    fx.store.head_seq(&AuthorityId::local()).unwrap()
}

/// Every `→ ci` of the task.
fn t34s(fx: &PrFx) -> Vec<(String, String, String, String)> {
    let mut changes = task_changes(&fx.task_events(&fx.task));
    changes.retain(|c| c.1 == "ci");
    changes
}

async fn kept_blockers(fx: &PrFx) -> Option<Vec<PublishBlocker>> {
    fx.svc().publish_blockers(&fx.task).await.unwrap()
}

/// What keeps the gate closed. It wrote nothing, and the service keeps the answer for the view.
async fn blocked(fx: &PrFx) -> Vec<PublishBlocker> {
    let before = head_seq(fx);
    let found = gate(fx).await.unwrap().unwrap_err();
    assert_eq!(head_seq(fx), before, "a closed gate writes nothing");
    assert_eq!(fx.state(), TaskState::Pr);
    assert_eq!(kept_blockers(fx).await, Some(found.clone()));
    found
}

fn open_at(head: &str) -> serde_json::Value {
    pull(REPO, 12, PrState::Open, head)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_blocks_without_push() {
    let fx = PrFx::new("gate-no-push").await;
    assert_eq!(
        blocked(&fx).await,
        [PublishBlocker::NotPushedThisRound, PublishBlocker::NoPr]
    );
    fx.push_succeeds(&sha(1)).await;
    assert_eq!(blocked(&fx).await, [PublishBlocker::NoPr]);
    assert!(fx.gh_paths().is_empty(), "no recorded PR to ask GitHub for");
    assert!(t34s(&fx).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_blocks_head_mismatch() {
    let fx = PrFx::published("gate-head").await;
    fx.script(vec![open_at(&sha(2))]);
    let mismatch = PublishBlocker::PrHeadMismatch {
        expected: sha(1),
        found: sha(2),
    };
    assert_eq!(blocked(&fx).await, [mismatch]);
    assert_eq!(fx.gh_paths(), [PULL_12]);
    assert!(t34s(&fx).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_blocks_draft_and_closed() {
    let fx = PrFx::published("gate-state").await;
    for (state, blocker) in [
        (PrState::Draft, PublishBlocker::PrIsDraft),
        (PrState::Closed, PublishBlocker::PrNotOpen),
        (PrState::Merged, PublishBlocker::PrNotOpen),
    ] {
        fx.script(vec![pull(REPO, 12, state, &sha(1))]);
        assert_eq!(blocked(&fx).await, [blocker], "{state:?}");
    }
    // "Check again" once the pull request is ready for review.
    fx.script(vec![open_at(&sha(1))]);
    assert_eq!(gate(&fx).await.unwrap(), Ok(()));
    assert_eq!(fx.state(), TaskState::Ci);
    assert_eq!(kept_blockers(&fx).await, None, "nothing blocks any more");
    assert_replays(&fx.store);
}

/// The pull request is asked for where it was recorded, and `origin` names another repository.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_blocks_other_repository() {
    let fx = PrFx::published("gate-repo").await;
    let other = "https://github.com/other/x.git";
    git_ok(&fx.src, &["remote", "set-url", "origin", other]);
    fx.script(vec![open_at(&sha(1))]);
    assert_eq!(blocked(&fx).await, [PublishBlocker::PrOtherRepository]);
    assert_eq!(fx.gh_paths(), [PULL_12]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_passes_writes_t34_as_integration() {
    let fx = PrFx::published("gate-pass").await;
    fx.script(vec![open_at(&sha(1))]);
    let before = head_seq(&fx);
    assert_eq!(gate(&fx).await.unwrap(), Ok(()));

    assert_eq!(fx.state(), TaskState::Ci);
    assert_eq!(t34s(&fx), [tc("pr", "ci", "pr_published", "integration")]);
    assert_eq!(head_seq(&fx), before + 1, "T34 and nothing else");
    assert!(is_task_change(fx.task_events(&fx.task).last().unwrap()));
    let round = fx.store.transact(|tx| ci_round(tx, &fx.task)).unwrap();
    assert!(round.is_some(), "a stay in ci began");
    assert_eq!(kept_blockers(&fx).await, None);

    let again = gate(&fx).await;
    assert!(matches!(again, Err(TaskError::Transition(_))), "{again:?}");
    assert_eq!(head_seq(&fx), before + 1);
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn new_round_needs_new_push() {
    let fx = PrFx::published("gate-round").await;
    fx.script(vec![open_at(&sha(1))]);
    assert_eq!(gate(&fx).await.unwrap(), Ok(()));
    fx.sent_back_to_pr();

    // The pull request is still open at the commit of the first round.
    assert_eq!(blocked(&fx).await, [PublishBlocker::NotPushedThisRound]);
    assert_eq!(t34s(&fx).len(), 1);

    // No second pull request: the new push moves the one that exists.
    fx.push_succeeds(&sha(2)).await;
    fx.script(vec![open_at(&sha(2))]);
    assert_eq!(gate(&fx).await.unwrap(), Ok(()));
    assert_eq!(t34s(&fx).len(), 2);
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_uses_the_latest_push_of_the_round() {
    let fx = PrFx::published("gate-push-2").await;
    fx.push_succeeds(&sha(2)).await;
    fx.script(vec![open_at(&sha(1))]);
    let mismatch = PublishBlocker::PrHeadMismatch {
        expected: sha(2),
        found: sha(1),
    };
    assert_eq!(blocked(&fx).await, [mismatch]);

    fx.script(vec![open_at(&sha(2))]);
    assert_eq!(gate(&fx).await.unwrap(), Ok(()));
    assert_replays(&fx.store);
}

/// The first pull request was closed and the task recorded a new one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_uses_the_latest_pull_request() {
    let fx = PrFx::published("gate-pr-2").await;
    fx.pr_created(34, "develop").await;
    fx.script(vec![
        pull(REPO, 12, PrState::Closed, &sha(1)),
        pull(REPO, 34, PrState::Open, &sha(1)),
    ]);
    assert_eq!(gate(&fx).await.unwrap(), Ok(()));
    let paths = fx.gh_paths();
    assert_eq!(paths[0], "repos/o/r/pulls/34");
    assert!(!paths.iter().any(|p| p == PULL_12), "{paths:?}");
    assert_replays(&fx.store);
}

/// GitHub is read without the task lock; what the read finds is void once the task left `pr`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_read_does_not_block_a_pause() {
    let fx = PrFx::published("gate-pause").await;
    fx.script(vec![held(open_at(&sha(1)), ANSWER)]);
    let reading = spawn_gate(&fx);
    fx.wait_gh_calls(1).await;

    let pause = fx.svc().pause(&fx.task);
    let paused = tokio::time::timeout(Duration::from_secs(60), pause).await;
    fx.let_through(ANSWER);
    paused.expect("the pause waited for the read").unwrap();

    let late = reading.await.unwrap();
    assert!(matches!(late, Err(TaskError::Transition(_))), "{late:?}");
    assert_eq!(fx.state(), TaskState::Interrupted);
    assert!(t34s(&fx).is_empty());

    // An interrupted task is not asked about at all.
    let (before, calls) = (head_seq(&fx), fx.gh_paths().len());
    let refused = gate(&fx).await;
    assert!(
        matches!(refused, Err(TaskError::Transition(_))),
        "{refused:?}"
    );
    assert_eq!((head_seq(&fx), fx.gh_paths().len()), (before, calls));
    assert_replays(&fx.store);
}

/// The store alone would let T34 through here: a push of this round succeeded and a pull request
/// exists. But GitHub was asked about the commit of the push before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_refuses_when_a_push_came_meanwhile() {
    let fx = PrFx::published("gate-meanwhile").await;
    fx.script(vec![held(open_at(&sha(1)), ANSWER)]);
    let reading = spawn_gate(&fx);
    fx.wait_gh_calls(1).await;
    fx.push_succeeds(&sha(2)).await;
    let before = head_seq(&fx);
    fx.let_through(ANSWER);

    let mismatch = PublishBlocker::PrHeadMismatch {
        expected: sha(2),
        found: sha(1),
    };
    assert_eq!(reading.await.unwrap().unwrap(), Err(vec![mismatch.clone()]));
    assert_eq!(head_seq(&fx), before);
    assert_eq!(fx.state(), TaskState::Pr);
    assert_eq!(kept_blockers(&fx).await, Some(vec![mismatch]));

    // Another pull request recorded meanwhile: the one that was read says nothing about it, so
    // its head is not held against the new push either.
    let second = "answer-pull-2";
    fx.script(vec![held(open_at(&sha(2)), second)]);
    let reading = spawn_gate(&fx);
    fx.wait_gh_calls(2).await;
    fx.push_succeeds(&sha(3)).await;
    fx.pr_created(34, "develop").await;
    let before = head_seq(&fx);
    fx.let_through(second);
    let late = reading.await.unwrap();
    assert!(matches!(late, Err(TaskError::Transition(_))), "{late:?}");
    assert_eq!(head_seq(&fx), before);
    assert!(t34s(&fx).is_empty());
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_twice_at_once_writes_one_t34() {
    let fx = PrFx::published("gate-twice").await;
    fx.script(vec![held(open_at(&sha(1)), ANSWER)]);
    let (a, b) = (spawn_gate(&fx), spawn_gate(&fx));
    fx.wait_gh_calls(2).await;
    fx.let_through(ANSWER);

    let ends = [a.await.unwrap(), b.await.unwrap()];
    let passed = ends.iter().filter(|r| matches!(r, Ok(Ok(())))).count();
    let is_late = |r: &&Gate| matches!(r, Err(TaskError::Transition(_)));
    let late = ends.iter().filter(is_late).count();
    assert_eq!((passed, late), (1, 1), "{ends:?}");
    assert_eq!(t34s(&fx).len(), 1);
    assert_replays(&fx.store);
}

/// A recorded pull request that cannot be read is not "no pull request".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn github_unavailable_is_not_no_pr() {
    let mut fx = PrFx::published("gate-down").await;
    let mut down = open_at(&sha(1));
    down["exit"] = json!(1);
    down["stdout"] = json!("");
    fx.script(vec![down]);
    assert_eq!(blocked(&fx).await, [PublishBlocker::GitHubUnavailable]);
    assert_eq!(fx.gh_paths(), [PULL_12]);

    // No `gh` on this machine.
    fx.fx.gh = None;
    fx.fx.svc = Some(fx.fx.build(TaskTestHooks::default()));
    assert_eq!(blocked(&fx).await, [PublishBlocker::GitHubUnavailable]);
    assert_eq!(fx.gh_paths().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_names_an_operation_with_an_unknown_outcome() {
    let fx = PrFx::published("gate-unknown").await;
    let lost = fx.push_unknown(&sha(2)).await;
    fx.script(vec![open_at(&sha(1))]);
    let unreconciled = PublishBlocker::UnreconciledOperation {
        operation_id: lost.as_str().to_owned(),
    };
    assert_eq!(blocked(&fx).await, [unreconciled]);
}

/// While the card of a push is open the task is `awaiting_approval`: no blocker list, no read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_is_refused_while_an_approval_is_open() {
    let fx = PrFx::published("gate-card").await;
    let done = EffectOutcome::Succeeded {
        result: json!({ "remote_sha": sha(2) }),
    };
    let push = fx.start(OperationKind::GitPush, fx.push_target(&sha(2)), done);
    fx.wait_task(&fx.task, TaskState::AwaitingApproval).await;
    let before = head_seq(&fx);

    let refused = gate(&fx).await;
    assert!(
        matches!(refused, Err(TaskError::Transition(_))),
        "{refused:?}"
    );
    assert_eq!(head_seq(&fx), before);
    assert!(fx.gh_paths().is_empty());
    assert_eq!(kept_blockers(&fx).await, None);

    fx.decide(UserDecision::Approve).await;
    push.await.unwrap().unwrap();

    // The card opens while GitHub is read: still a refusal, not the open operation as a blocker.
    fx.script(vec![held(open_at(&sha(2)), ANSWER)]);
    let reading = spawn_gate(&fx);
    fx.wait_gh_calls(1).await;
    let done = EffectOutcome::Succeeded {
        result: json!({ "remote_sha": sha(3) }),
    };
    let push = fx.start(OperationKind::GitPush, fx.push_target(&sha(3)), done);
    fx.wait_task(&fx.task, TaskState::AwaitingApproval).await;
    let before = head_seq(&fx);
    fx.let_through(ANSWER);
    let late = reading.await.unwrap();
    assert!(matches!(late, Err(TaskError::Transition(_))), "{late:?}");
    assert_eq!(head_seq(&fx), before);
    fx.decide(UserDecision::Approve).await;
    push.await.unwrap().unwrap();
    assert!(t34s(&fx).is_empty());
    assert_replays(&fx.store);
}

/// What a gate found is shown for its PR round and by its process only; in every other case the
/// gate counts as not evaluated, never as passed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blockers_are_kept_for_their_round_only() {
    let fx = PrFx::published("gate-kept").await;
    assert_eq!(kept_blockers(&fx).await, None, "not evaluated yet");
    fx.script(vec![pull(REPO, 12, PrState::Draft, &sha(1))]);
    assert_eq!(blocked(&fx).await, [PublishBlocker::PrIsDraft]);

    // The store itself takes T34 here (it cannot see GitHub); then T38 and a new round.
    fx.move_to(TaskState::Pr, TaskState::Ci, TaskTrigger::PrPublished);
    fx.sent_back_to_pr();
    assert_eq!(kept_blockers(&fx).await, None, "found in the round before");

    let found = blocked(&fx).await;
    assert_eq!(
        found,
        [
            PublishBlocker::NotPushedThisRound,
            PublishBlocker::PrIsDraft
        ]
    );
    let restarted = fx.build(TaskTestHooks::default());
    let kept = restarted.publish_blockers(&fx.task).await.unwrap();
    assert_eq!(kept, None, "another process");
}

// ---- resuming into `pr` / `ci` with an unknown outcome -----------------------------------------

/// `resume` is refused and writes nothing.
async fn resume_refused(fx: &PrFx, svc: &agentdock_orchestrator::TaskService) {
    let before = head_seq(fx);
    let refused = svc.resume(&fx.task).await;
    assert!(
        matches!(refused, Err(TaskError::OperationUnreconciled)),
        "{refused:?}"
    );
    assert_eq!(head_seq(fx), before);
    assert_eq!(fx.state(), TaskState::Interrupted);
}

/// T07 / T08 would be refused after the relaunch and the task would fail, where T47 is refused by
/// the same condition: the task stays `interrupted`, also for the service of the next app start.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_into_pr_with_an_unknown_operation_is_refused() {
    let fx = PrFx::published("resume-unknown-pr").await;
    fx.push_unknown(&sha(2)).await;
    fx.svc().pause(&fx.task).await.unwrap();
    resume_refused(&fx, fx.svc()).await;
    resume_refused(&fx, &fx.build(TaskTestHooks::default())).await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_into_ci_with_an_unknown_operation_is_refused() {
    let fx = PrFx::published("resume-unknown-ci").await;
    fx.move_to(TaskState::Pr, TaskState::Ci, TaskTrigger::PrPublished);
    let target = json!({
        "description": "comment on PR #12",
        "pr_number": 12,
        "content_sha256": "0".repeat(64),
    });
    fx.unknown(OperationKind::PrComment, target).await;
    fx.svc().pause(&fx.task).await.unwrap();
    resume_refused(&fx, fx.svc()).await;
    assert_replays(&fx.store);
}

/// The way out: once the result was looked up, the task goes on in the same PR round.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_after_reconcile_works() {
    let fx = PrFx::published("resume-reconciled").await;
    let lost = fx.push_unknown(&sha(2)).await;
    fx.svc().pause(&fx.task).await.unwrap();
    resume_refused(&fx, fx.svc()).await;

    fx.reconciled(&lost, ReconcileFinding::NotApplied);
    fx.svc().resume(&fx.task).await.unwrap();
    fx.wait_task(&fx.task, TaskState::Pr).await;
    fx.script(vec![open_at(&sha(1))]);
    assert_eq!(gate(&fx).await.unwrap(), Ok(()), "the round is the same");
    fx.svc().cancel(&fx.task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// T04 has no such condition: the agent can go on working.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_into_running_is_not_blocked() {
    let fx = TaskFx::new("resume-unknown-running").await;
    let (task, _) = fx.running_idle("SAY: ok").await;
    let fx = PrFx::of(fx, task);
    let target = json!({
        "description": "write to an external service",
        "endpoint": "https://example.invalid/",
        "content_sha256": "0".repeat(64),
    });
    fx.unknown(OperationKind::ExternalWrite, target).await;
    fx.svc().pause(&fx.task).await.unwrap();
    fx.svc().resume(&fx.task).await.unwrap();
    fx.wait_task(&fx.task, TaskState::Running).await;
    fx.svc().cancel(&fx.task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

// ---- the CI watch (`ci`) -----------------------------------------------------------------------

/// The file a [`held`] `gh pr checks` waits for.
const CI_ANSWER: &str = "answer-checks";

/// [`PrFx::published`]'s task goes `pr → ci` through the gate, and with it its watch starts.
async fn enter_ci(mut fx: PrFx, hooks: TaskTestHooks, rules: Vec<serde_json::Value>) -> PrFx {
    fx.fx.svc = Some(fx.fx.build(hooks));
    fx.script(rules);
    assert_eq!(gate(&fx).await.unwrap(), Ok(()));
    fx
}

fn every(millis: u64) -> TaskTestHooks {
    TaskTestHooks {
        ci_poll: Some(Duration::from_millis(millis)),
        ..TaskTestHooks::default()
    }
}

async fn wait_until(what: &str, holds: impl Fn() -> bool) {
    let deadline = Instant::now() + LONG;
    while !holds() {
        assert!(Instant::now() < deadline, "never saw {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Waits for `state` and `status` of the task's watch.
async fn wait_watch(fx: &PrFx, state: CiWatchState, status: CiStatus) {
    let want = (state, Some(status));
    let what = format!("{want:?}");
    wait_until(&what, || fx.svc().ci_watch(&fx.task) == want).await;
}

/// The task's CI checks in the order they started.
fn ci_rows(fx: &PrFx) -> Vec<CheckRow> {
    let mut rows = fx.store.checks_of(&fx.task).unwrap();
    rows.retain(|c| c.origin == CheckOrigin::Ci);
    rows.sort_by_key(|c| c.started_seq);
    rows
}

fn ci_states(fx: &PrFx) -> Vec<(String, CheckState)> {
    let rows = ci_rows(fx);
    rows.into_iter().map(|c| (c.name, c.state)).collect()
}

fn state_of(name: &str, state: CheckState) -> (String, CheckState) {
    (name.to_owned(), state)
}

/// Every `check.*` event of `origin: ci`.
fn ci_events(fx: &PrFx) -> Vec<EventEnvelope> {
    let ids: Vec<CheckId> = ci_rows(fx).into_iter().map(|c| c.id).collect();
    let mut events = fx.task_events(&fx.task);
    events.retain(|e| match e.body() {
        Ok(EventBody::CheckStarted(p)) => ids.contains(&p.check_id),
        Ok(EventBody::CheckFinished(p)) => ids.contains(&p.check_id),
        _ => false,
    });
    events
}

/// Whether the user could accept: what the projection says and what the store does with T39
/// (rolled back). `None`: both agree that it is possible.
fn accept_refused(fx: &PrFx) -> Option<ActionReason> {
    let checks = fx.store.checks_of(&fx.task).unwrap();
    let round = fx.store.transact(|tx| ci_round(tx, &fx.task)).unwrap();
    let (_, live) = fx.svc().ci_watch(&fx.task);
    let view = project_phase(&PhaseInputs {
        task_state: fx.state(),
        return_state: None,
        checks: &checks,
        entered_ci_seq: round.and_then(|r| u64::try_from(r).ok()),
        live_status: live.as_ref(),
        publish_blockers: None,
    });
    let ctx = EventAppendContext {
        authority: fx.store.authority().clone(),
        project_id: fx.project.clone(),
        task_id: fx.task.clone(),
        redaction: Redaction {
            policy_version: 1,
            applied_rules: Vec::new(),
        },
        now: Timestamp::now(),
    };
    let tried = fx.store.transact(|tx| -> agentdock_store::Result<()> {
        tx.append(accept_event(&ctx))?;
        Err(agentdock_store::Error::Rejected("accepted, undone".into()))
    });
    let stored = tried.unwrap_err().to_string();
    let refusal = accept_refusal(&view);
    assert_eq!(
        refusal.is_none(),
        stored.contains("accepted, undone"),
        "{refusal:?} but the store: {stored}"
    );
    refusal
}

async fn resumed_into_ci(fx: &PrFx) {
    fx.svc().resume(&fx.task).await.unwrap();
    fx.wait_task(&fx.task, TaskState::Ci).await;
}

async fn cancelled(fx: &PrFx) {
    fx.svc().cancel(&fx.task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ci_checks_recorded_as_ci_origin() {
    let fx = PrFx::published("ci-origin").await;
    let rules = vec![
        open_at(&sha(1)),
        times(1, checks(&[("ci", "build", "pending")])),
        checks(&[("ci", "build", "pass")]),
    ];
    let fx = enter_ci(fx, every(20), rules).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Success).await;
    fx.wait_gh_calls(fx.gh_paths().len() + 6).await;

    let events = ci_events(&fx);
    assert!(events
        .iter()
        .all(|e| e.actor.kind == ActorKind::Integration));
    let bodies: Vec<EventBody> = events.iter().map(|e| e.body().unwrap()).collect();
    let [EventBody::CheckStarted(started), EventBody::CheckFinished(finished)] = &bodies[..] else {
        panic!("not one start and one finish: {bodies:?}");
    };
    assert_eq!(started.origin, CheckOrigin::Ci);
    assert_eq!(started.name, "ci / build");
    assert_eq!(started.external_url.as_deref(), Some(CHECK_LINK));
    assert_eq!(finished.check_id, started.check_id);
    assert_eq!(finished.state, CheckFinishState::Passed);
    assert_eq!(fx.state(), TaskState::Ci, "green CI waits for the user");
    assert_replays(&fx.store);
}

/// Ticks start one watch, also while the task in `ci` takes the only slot of the scheduler.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_watch_per_stay_in_ci() {
    let mut fx = PrFx::published("ci-one").await;
    fx.fx.settings.max_parallel_tasks = 1;
    assert_eq!(fx.svc().ci_watch(&fx.task), (CiWatchState::None, None));
    let rules = vec![open_at(&sha(1)), checks(&[("ci", "build", "pending")])];
    let fx = enter_ci(fx, TaskTestHooks::default(), rules).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Pending).await;
    for _ in 0..10 {
        fx.svc().tick().await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let polled_once = [PULL_12, PULL_12, CHECK_FIELDS, PULL_12];
    assert_eq!(fx.gh_paths(), polled_once, "the gate and one poll");
}

/// The head moves between the two reads of one poll: what `gh pr checks` said is void.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn head_changed_outside_stops_polling() {
    let fx = PrFx::published("ci-head").await;
    let green = checks(&[("ci", "build", "pass")]);
    let rules = vec![times(2, open_at(&sha(1))), open_at(&sha(2)), green.clone()];
    let fx = enter_ci(fx, every(20), rules).await;
    let changed = CiStatus::HeadChanged {
        expected: sha(1),
        found: sha(2),
    };
    wait_watch(&fx, CiWatchState::Stopped, changed.clone()).await;
    let calls = fx.gh_paths().len();
    assert_eq!(calls, 5, "the gate, one poll and the look at the new head");
    for _ in 0..3 {
        fx.svc().tick().await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fx.gh_paths().len(), calls, "nobody reads CI any more");
    assert!(ci_rows(&fx).is_empty());
    assert_eq!(accept_refused(&fx), Some(ActionReason::HeadChanged));

    // "Check again" reads, and the watch stays stopped while the head is another one.
    fx.svc().pr_check(&fx.task).await.unwrap();
    let watch = fx.svc().ci_watch(&fx.task);
    assert_eq!(watch, (CiWatchState::Stopped, Some(changed)));
    assert!(fx.gh_paths().len() > calls);
    assert!(ci_rows(&fx).is_empty());

    fx.script(vec![open_at(&sha(1)), green]);
    fx.svc().pr_check(&fx.task).await.unwrap();
    let watch = fx.svc().ci_watch(&fx.task);
    assert_eq!(watch, (CiWatchState::Polling, Some(CiStatus::Success)));
    let passed = [state_of("ci / build", CheckState::Passed)];
    assert_eq!(ci_states(&fx), passed);
    fx.wait_gh_calls(fx.gh_paths().len() + 6).await;
    assert_eq!(ci_states(&fx), passed);
    assert_replays(&fx.store);
}

/// GitHub answered one read with an older head: at the next look it is the pushed commit again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_head_that_is_back_at_once_does_not_stop_the_watch() {
    let fx = PrFx::published("ci-head-back").await;
    let rules = vec![
        times(2, open_at(&sha(1))),
        times(1, open_at(&sha(2))),
        open_at(&sha(1)),
        checks(&[("ci", "build", "pass")]),
    ];
    let fx = enter_ci(fx, TaskTestHooks::default(), rules).await;
    let missed = CiStatus::Unavailable {
        consecutive_failures: 1,
    };
    wait_watch(&fx, CiWatchState::Polling, missed).await;
    assert!(ci_rows(&fx).is_empty(), "nothing is known from that poll");
    fx.svc().pr_check(&fx.task).await.unwrap();
    let passed = [state_of("ci / build", CheckState::Passed)];
    assert_eq!(ci_states(&fx), passed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gh_outage_backs_off() {
    let fx = PrFx::published("ci-outage").await;
    let mut down = open_at(&sha(1));
    down["exit"] = json!(1);
    down["stdout"] = json!("");
    let rules = vec![times(1, open_at(&sha(1))), down];
    let fx = enter_ci(fx, every(200), rules).await;
    let since = Instant::now();
    let failures = |n| CiStatus::Unavailable {
        consecutive_failures: n,
    };
    wait_watch(&fx, CiWatchState::Polling, failures(4)).await;
    // 2, 4 and 8 times the interval lie between the four polls.
    let waited = since.elapsed();
    assert!(waited >= Duration::from_millis(2400), "{waited:?}");
    assert_eq!(accept_refused(&fx), Some(ActionReason::CiUnavailable));
    assert!(ci_rows(&fx).is_empty());

    // "Check again" does not wait for the next poll.
    let green = checks(&[("ci", "build", "pass")]);
    fx.script(vec![open_at(&sha(1)), green]);
    fx.svc().pr_check(&fx.task).await.unwrap();
    let watch = fx.svc().ci_watch(&fx.task);
    assert_eq!(watch, (CiWatchState::Polling, Some(CiStatus::Success)));
    assert_eq!(accept_refused(&fx), None);
    assert_replays(&fx.store);
}

/// No `gh` on this machine, then no worktree either: CI is unknown, and the watch goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn without_gh_or_a_worktree_ci_is_unavailable() {
    let mut fx = PrFx::published("ci-no-gh").await;
    fx.fx.gh = None;
    fx.fx.svc = Some(fx.fx.build(TaskTestHooks::default()));
    fx.move_to(TaskState::Pr, TaskState::Ci, TaskTrigger::PrPublished);
    fx.svc().tick().await.unwrap();
    let failures = |n| CiStatus::Unavailable {
        consecutive_failures: n,
    };
    wait_watch(&fx, CiWatchState::Polling, failures(1)).await;
    std::fs::remove_dir_all(fx.worktree_of(&fx.task)).unwrap();
    fx.svc().pr_check(&fx.task).await.unwrap();
    let watch = fx.svc().ci_watch(&fx.task);
    assert_eq!(watch, (CiWatchState::Polling, Some(failures(2))));
    assert!(ci_rows(&fx).is_empty());
}

/// Right after a push GitHub may not have registered the checks yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_checks_keeps_polling() {
    let fx = PrFx::published("ci-none").await;
    let rules = vec![
        open_at(&sha(1)),
        times(2, no_checks()),
        checks(&[("ci", "build", "pass")]),
    ];
    let fx = enter_ci(fx, every(500), rules).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::NoChecks).await;
    assert_eq!(accept_refused(&fx), Some(ActionReason::NoChecks));
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Success).await;
    let passed = [state_of("ci / build", CheckState::Passed)];
    assert_eq!(ci_states(&fx), passed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_during_a_ci_read_writes_nothing() {
    let fx = PrFx::published("ci-pause").await;
    let rules = vec![
        open_at(&sha(1)),
        times(1, no_checks()),
        held(checks(&[("ci", "build", "pass")]), CI_ANSWER),
    ];
    let fx = enter_ci(fx, TaskTestHooks::default(), rules).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::NoChecks).await;
    let calls = fx.gh_paths().len();
    let reading = {
        let (svc, task) = (fx.svc().clone(), fx.task.clone());
        tokio::spawn(async move { svc.pr_check(&task).await })
    };
    fx.wait_gh_calls(calls + 2).await;
    let pause = fx.svc().pause(&fx.task);
    let paused = tokio::time::timeout(Duration::from_secs(60), pause).await;
    fx.let_through(CI_ANSWER);
    paused.expect("the pause waited for the read").unwrap();

    let late = reading.await.unwrap();
    assert!(matches!(late, Err(TaskError::Transition(_))), "{late:?}");
    assert_eq!(fx.state(), TaskState::Interrupted);
    assert!(ci_rows(&fx).is_empty());
    let gone = (CiWatchState::None, None);
    wait_until("no watch", || fx.svc().ci_watch(&fx.task) == gone).await;
    let refused = fx.svc().pr_check(&fx.task).await;
    assert!(
        matches!(refused, Err(TaskError::Transition(_))),
        "{refused:?}"
    );
    assert_replays(&fx.store);
}

/// A new stay in `ci`: the failed check of the one before counts for nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_into_ci_starts_a_fresh_watch() {
    let fx = PrFx::published("ci-resume").await;
    let rows = checks(&[("ci", "build", "fail"), ("ci", "lint", "pending")]);
    let rules = vec![open_at(&sha(1)), rows];
    let fx = enter_ci(fx, TaskTestHooks::default(), rules).await;
    let failed = CiStatus::Failure {
        failed: vec!["ci / build".into()],
    };
    wait_watch(&fx, CiWatchState::Polling, failed).await;
    assert_eq!(accept_refused(&fx), Some(ActionReason::CiFailed));
    fx.svc().pause(&fx.task).await.unwrap();

    fx.script(vec![open_at(&sha(1)), checks(&[("ci", "build", "pass")])]);
    resumed_into_ci(&fx).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Success).await;
    let name = "ci / build";
    assert_eq!(
        ci_states(&fx),
        [
            state_of(name, CheckState::Failed),
            state_of("ci / lint", CheckState::Cancelled),
            state_of(name, CheckState::Passed)
        ]
    );
    assert_eq!(accept_refused(&fx), None);
    cancelled(&fx).await;
}

/// A check that was running when the task was paused: nobody reads it any more, so it ends with
/// the stay. Left running it would count as progress for good, and the user would never be told
/// that the green CI of the next stay waits for them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_check_running_at_a_pause_does_not_hide_the_next_green_ci() {
    let fx = PrFx::published("ci-pause-running").await;
    let rules = vec![open_at(&sha(1)), checks(&[("ci", "build", "pending")])];
    let fx = enter_ci(fx, TaskTestHooks::default(), rules).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Pending).await;
    let listed = |reason| {
        let input = fx.store.attention_input().unwrap();
        let items = derive_attention(&input, true);
        items.iter().any(|i| i.reason == reason)
    };
    assert!(listed(AttentionReason::WorkflowStep), "CI is running");
    fx.svc().pause(&fx.task).await.unwrap();
    let ended = state_of("ci / build", CheckState::Cancelled);
    assert_eq!(ci_states(&fx), std::slice::from_ref(&ended));
    let last = ci_events(&fx).pop().unwrap();
    assert_eq!(last.actor.kind, ActorKind::Orchestrator);

    fx.script(vec![open_at(&sha(1)), checks(&[("ci", "build", "pass")])]);
    resumed_into_ci(&fx).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Success).await;
    let passed = state_of("ci / build", CheckState::Passed);
    assert_eq!(ci_states(&fx), [ended, passed]);
    assert_eq!(accept_refused(&fx), None);
    wait_until("the decision that is waiting", || {
        listed(AttentionReason::PhaseDecisionPending)
    })
    .await;
    assert!(!listed(AttentionReason::WorkflowStep));
    cancelled(&fx).await;
}

/// The green check of the stay before does not let the user accept in the new one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_ci_from_previous_round_ignored() {
    let fx = PrFx::published("ci-stale").await;
    let rules = vec![open_at(&sha(1)), checks(&[("ci", "build", "pass")])];
    let fx = enter_ci(fx, TaskTestHooks::default(), rules).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Success).await;
    assert_eq!(accept_refused(&fx), None);
    fx.svc().pause(&fx.task).await.unwrap();

    fx.script(vec![open_at(&sha(1)), no_checks()]);
    resumed_into_ci(&fx).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::NoChecks).await;
    let passed = [state_of("ci / build", CheckState::Passed)];
    assert_eq!(ci_states(&fx), passed);
    assert_eq!(accept_refused(&fx), Some(ActionReason::NoChecks));
    cancelled(&fx).await;
}

#[test]
fn restart_in_ci_marks_unknown_then_repolls() {
    migrate_own_db();
    let rt = runtime();
    let mut fx = rt.block_on(async {
        let fx = PrFx::published("ci-restart").await;
        let rules = vec![open_at(&sha(1)), checks(&[("ci", "build", "pending")])];
        let fx = enter_ci(fx, TaskTestHooks::default(), rules).await;
        wait_watch(&fx, CiWatchState::Polling, CiStatus::Pending).await;
        fx
    });
    let name = "ci / build";
    assert_eq!(ci_states(&fx), [state_of(name, CheckState::Running)]);
    fx.fx.crash(rt);
    let rt = runtime();
    rt.block_on(async {
        fx.fx.restart(TaskTestHooks::default());
        assert_eq!(fx.state(), TaskState::Interrupted);
        assert_eq!(ci_states(&fx), [state_of(name, CheckState::OutcomeUnknown)]);

        resumed_into_ci(&fx).await;
        wait_watch(&fx, CiWatchState::Polling, CiStatus::Pending).await;
        assert_eq!(
            ci_states(&fx),
            [
                state_of(name, CheckState::OutcomeUnknown),
                state_of(name, CheckState::Running)
            ]
        );
        cancelled(&fx).await;
    });
}

/// The store refuses the events while an approval is open in `ci`: the stay goes on, so does its
/// watch, and the same events are written once the approval is resolved.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refused_append_is_tried_again() {
    let fx = PrFx::published("ci-refused").await;
    let rules = vec![open_at(&sha(1)), no_checks()];
    let fx = enter_ci(fx, every(20), rules).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::NoChecks).await;
    let target = json!({
        "description": "comment on PR #12",
        "pr_number": 12,
        "content_sha256": "0".repeat(64),
    });
    let done = EffectOutcome::Succeeded { result: json!({}) };
    let comment = fx.start(OperationKind::PrComment, target, done);
    fx.wait_task(&fx.task, TaskState::AwaitingApproval).await;

    fx.script(vec![open_at(&sha(1)), checks(&[("ci", "build", "pass")])]);
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Success).await;
    fx.wait_gh_calls(fx.gh_paths().len() + 6).await;
    fx.svc().tick().await.unwrap();
    let watch = fx.svc().ci_watch(&fx.task);
    assert_eq!(watch, (CiWatchState::Polling, Some(CiStatus::Success)));
    assert!(ci_rows(&fx).is_empty());

    fx.decide(UserDecision::Approve).await;
    comment.await.unwrap().unwrap();
    wait_until("the check", || !ci_rows(&fx).is_empty()).await;
    fx.wait_gh_calls(fx.gh_paths().len() + 6).await;
    let passed = [state_of("ci / build", CheckState::Passed)];
    assert_eq!(ci_states(&fx), passed);
    assert_eq!(ci_events(&fx).len(), 2);
    assert_replays(&fx.store);
}

/// [`StoreSink`] does not look for duplicates: the watch lets one poll in at a time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_polls_at_once_record_one_set() {
    let fx = PrFx::published("ci-twice").await;
    let rules = vec![
        open_at(&sha(1)),
        times(1, no_checks()),
        held(checks(&[("ci", "build", "pass")]), CI_ANSWER),
    ];
    let fx = enter_ci(fx, TaskTestHooks::default(), rules).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::NoChecks).await;
    let calls = fx.gh_paths().len();
    let check_again = || {
        let (svc, task) = (fx.svc().clone(), fx.task.clone());
        tokio::spawn(async move { svc.pr_check(&task).await })
    };
    let (a, b) = (check_again(), check_again());
    fx.wait_gh_calls(calls + 2).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fx.gh_paths().len(), calls + 2, "the second one waits");
    fx.let_through(CI_ANSWER);
    a.await.unwrap().unwrap();
    b.await.unwrap().unwrap();
    let passed = [state_of("ci / build", CheckState::Passed)];
    assert_eq!(ci_states(&fx), passed);
    assert_eq!(ci_events(&fx).len(), 2);
    assert_replays(&fx.store);
}

/// A check recorded as running that GitHub then skipped: it ends, it is no evidence, and it does
/// not keep the task from being accepted in a new stay in `ci`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_running_check_that_github_skipped_ends() {
    let fx = PrFx::published("ci-skipped").await;
    let rows = |docs| checks(&[("ci", "build", "pass"), ("ci", "docs", docs)]);
    let rules = vec![open_at(&sha(1)), rows("pending")];
    let fx = enter_ci(fx, TaskTestHooks::default(), rules).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Pending).await;
    let build = || state_of("ci / build", CheckState::Passed);
    let running = state_of("ci / docs", CheckState::Running);
    assert_eq!(ci_states(&fx), [build(), running]);

    fx.script(vec![open_at(&sha(1)), rows("skipping")]);
    for _ in 0..2 {
        fx.svc().pr_check(&fx.task).await.unwrap();
        let ended = state_of("ci / docs", CheckState::Cancelled);
        assert_eq!(ci_states(&fx), [build(), ended]);
    }
    assert_eq!(accept_refused(&fx), Some(ActionReason::EarlierFailure));

    fx.svc().pause(&fx.task).await.unwrap();
    resumed_into_ci(&fx).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Success).await;
    assert_eq!(
        ci_states(&fx)[2..],
        [build()],
        "a skipped row is not recorded"
    );
    assert_eq!(accept_refused(&fx), None);
    cancelled(&fx).await;
}

/// A check recorded as running that GitHub no longer lists: the store would refuse T39 for good
/// while GitHub says success.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_running_check_that_github_no_longer_lists_ends() {
    let fx = PrFx::published("ci-vanished").await;
    let both = checks(&[("ci", "build", "pass"), ("ci", "docs", "pending")]);
    let fx = enter_ci(fx, TaskTestHooks::default(), vec![open_at(&sha(1)), both]).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Pending).await;
    let build = || state_of("ci / build", CheckState::Passed);
    let running = state_of("ci / docs", CheckState::Running);
    assert_eq!(ci_states(&fx), [build(), running]);

    let green = checks(&[("ci", "build", "pass")]);
    fx.script(vec![open_at(&sha(1)), green]);
    not_accepted(&fx, ActionReason::EarlierFailure).await;
    let ended = state_of("ci / docs", CheckState::Cancelled);
    assert_eq!(ci_states(&fx), [build(), ended]);

    fx.svc().pause(&fx.task).await.unwrap();
    resumed_into_ci(&fx).await;
    fx.svc().accept_ci(&fx.task).await.unwrap();
    assert_eq!(fx.state(), TaskState::Completed);
    assert_replays(&fx.store);
}

/// Names and links come from whoever can change a workflow of the repository.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn secrets_in_check_names_and_links_are_not_stored() {
    let token = format!("ghp_{}", "0".repeat(36));
    // The adapter's own secret, which the app's redactor does not know.
    let (var, key) = ("AGENTDOCK_TEST_CI_WATCH_KEY", "ci-watch-adapter-key");
    std::env::set_var(var, key);
    let fx = PrFx::published("ci-secret").await;
    let var = var.to_owned();
    fx.adapter.lock().unwrap().auth_env_names.push(var);
    let rows = |bucket: &str| {
        let mut rule = checks(&[]);
        let link = format!("https://ci.example/{token}/1");
        rule["stdout"] = json!(json!([
            { "name": format!("deploy {token}"), "workflow": key, "bucket": bucket, "link": link },
            { "name": "", "workflow": "", "bucket": "pass", "link": CHECK_LINK },
        ])
        .to_string());
        rule
    };
    let label = "[REDACTED:known_secret] / deploy [REDACTED:github_token]";
    let rules = vec![open_at(&sha(1)), rows("pending")];
    let fx = enter_ci(fx, TaskTestHooks::default(), rules).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Pending).await;
    let unnamed = || state_of("(unnamed)", CheckState::Passed);
    let running = state_of(label, CheckState::Running);
    assert_eq!(ci_states(&fx), [unnamed(), running]);

    // The recorded name is the key: a flow rebuilt from the store knows every check.
    let other = fx.build(TaskTestHooks::default());
    other.tick().await.unwrap();
    let pending = (CiWatchState::Polling, Some(CiStatus::Pending));
    wait_until("the other watch", || other.ci_watch(&fx.task) == pending).await;
    assert_eq!(ci_rows(&fx).len(), 2);

    // Not `fail`, which would send the task back.
    fx.script(vec![open_at(&sha(1)), rows("cancel")]);
    fx.svc().pr_check(&fx.task).await.unwrap();
    let failed = CiStatus::Failure {
        failed: vec![label.to_owned()],
    };
    assert_eq!(fx.svc().ci_watch(&fx.task).1, Some(failed));
    assert_eq!(
        ci_states(&fx),
        [unnamed(), state_of(label, CheckState::Cancelled)]
    );
    let events = ci_events(&fx);
    for e in &events {
        let text = serde_json::to_string(e).unwrap();
        assert!(!text.contains(&token) && !text.contains(key), "{text}");
        let rules = &e.redaction.applied_rules;
        assert_eq!(rules, &["github_token", "known_secret"]);
    }
    let links: Vec<_> = events
        .iter()
        .filter_map(|e| match e.body() {
            Ok(EventBody::CheckStarted(p)) => Some(p.external_url),
            _ => None,
        })
        .collect();
    assert_eq!(links, [Some(CHECK_LINK.to_owned()), None]);
    assert_replays(&fx.store);
}

/// "Check again" in `pr` is the publish gate.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn check_again_in_pr_runs_the_gate() {
    let fx = PrFx::published("ci-again-pr").await;
    fx.script(vec![pull(REPO, 12, PrState::Draft, &sha(1))]);
    fx.svc().pr_check(&fx.task).await.unwrap();
    assert_eq!(fx.state(), TaskState::Pr);
    let draft = Some(vec![PublishBlocker::PrIsDraft]);
    assert_eq!(kept_blockers(&fx).await, draft);
    fx.script(vec![open_at(&sha(1)), no_checks()]);
    fx.svc().pr_check(&fx.task).await.unwrap();
    assert_eq!(fx.state(), TaskState::Ci);
}

// ---- the ways back from `ci` to the agent (T38, T42) -------------------------------------------

/// [`PrFx::published_with_agent`]'s task in `ci`, read every 50 ms.
async fn ci_with_agent(tag: &str, mut opts: Opts, rows: serde_json::Value) -> PrFx {
    opts.hooks.ci_poll = Some(Duration::from_millis(50));
    let fx = PrFx::published_with_agent(tag, opts).await;
    fx.script(vec![open_at(&sha(1)), rows]);
    assert_eq!(gate(&fx).await.unwrap(), Ok(()));
    fx
}

/// The agent is done with a new commit `sha(n)`, which goes to `ci` as the next PR round.
async fn next_round(fx: &PrFx, n: u32, rows: serde_json::Value) {
    fx.wait_session(&fx.task, SessionState::Idle).await;
    fx.running_to_pr();
    fx.push_succeeds(&sha(n)).await;
    fx.script(vec![open_at(&sha(n)), rows]);
    assert_eq!(gate(fx).await.unwrap(), Ok(()));
}

fn failing(name: &str) -> serde_json::Value {
    checks(&[("ci", name, "fail"), ("ci", "docs", "pass")])
}

fn t38s(fx: &PrFx) -> Vec<EventEnvelope> {
    let mut events = fx.task_events(&fx.task);
    events.retain(|e| is_task_change(e) && e.payload["trigger"] == "ci_failed");
    events
}

async fn wait_t38s(fx: &PrFx, n: usize) {
    fx.wait_events(&fx.task, "T38", |_| t38s(fx).len() == n)
        .await;
}

/// The task's prompt number `n` (from 0).
async fn prompt(fx: &PrFx, n: usize) -> EventEnvelope {
    fx.wait_events(&fx.task, "the prompt", |evs| prompts(evs).len() > n)
        .await;
    prompts(&fx.task_events(&fx.task))[n].clone()
}

/// The text of the first prompt after `resume` / `retry` moved the task on.
async fn handoff_after(
    fx: &PrFx,
    go: impl std::future::Future<Output = Result<(), TaskError>>,
) -> String {
    let n = prompts(&fx.task_events(&fx.task)).len();
    go.await.unwrap();
    let sent = prompt(fx, n).await;
    assert_eq!(sent.payload["origin"], "handoff");
    prompt_text(&sent)
}

/// Why the task failed.
async fn failed_with(fx: &PrFx) -> String {
    fx.wait_task(&fx.task, TaskState::Failed).await;
    let events = fx.task_events(&fx.task);
    let t42 = task_change_to(&events, "failed").unwrap();
    assert_eq!(t42.payload["from"], "ci");
    assert_eq!(t42.payload["trigger"], "repair_limit_reached");
    assert_eq!(t42.actor.kind, ActorKind::Orchestrator);
    assert_eq!(t42.payload["failure"]["code"], "repair_limit");
    let message = t42.payload["failure"]["message"].as_str();
    message.unwrap().to_owned()
}

/// Holds the first `n` send-backs for good: their prompts never reach the agent.
fn first_not_delivered(n: usize) -> TaskTestHooks {
    let calls = AtomicUsize::new(0);
    let hook: TestHookFn = Arc::new(move || {
        let hold = calls.fetch_add(1, Ordering::SeqCst) < n;
        Box::pin(async move {
            if hold {
                std::future::pending::<()>().await;
            }
        })
    });
    TaskTestHooks {
        before_ensure: Some(hook),
        ..TaskTestHooks::default()
    }
}

fn with_hooks(hooks: TaskTestHooks) -> Opts {
    Opts {
        hooks,
        ..Opts::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ci_failure_sends_back_once_per_head() {
    let fx = ci_with_agent("ci-back", Opts::default(), failing("build")).await;
    wait_t38s(&fx, 1).await;
    assert_eq!(t38s(&fx)[0].actor.kind, ActorKind::Orchestrator);
    let sent = prompt(&fx, 1).await;
    assert_eq!(sent.payload["origin"], "orchestrator", "the same session");
    let text = prompt_text(&sent);
    let listed = format!("\n- ci / build\n  {CHECK_LINK}\n\n");
    assert!(text.contains(&listed), "{text}");
    assert!(!text.contains("ci / docs"), "it passed:\n{text}");

    let calls = fx.gh_paths().len();
    let refused = fx.svc().pr_check(&fx.task).await;
    assert!(
        matches!(refused, Err(TaskError::Transition(_))),
        "{refused:?}"
    );
    let gone = (CiWatchState::None, None);
    wait_until("no watch", || fx.svc().ci_watch(&fx.task) == gone).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fx.gh_paths().len(), calls, "nobody reads CI any more");
    assert_eq!(t38s(&fx).len(), 1);
    assert_eq!(fx.state(), TaskState::Running);
    cancelled(&fx).await;
}

/// #83 item 5: the implementation session ended while the task was in `ci`. After T38 it is closed
/// before the new one starts, which gets the failed check with the hand-over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ci_failure_after_the_agent_exited_starts_a_new_session() {
    let pending = checks(&[("ci", "build", "pending")]);
    let fx = ci_with_agent("ci-back-dead", Opts::default(), pending).await;
    let old = fx.wait_session(&fx.task, SessionState::Idle).await;
    force_kill_image(&fx.exe);
    fx.wait_events(&fx.task, "the old session disconnected", |evs| {
        session_moved(evs, &old, "idle", "disconnected").is_some()
    })
    .await;
    assert_eq!(fx.state(), TaskState::Ci);
    fx.script(vec![open_at(&sha(1)), failing("build")]);
    let sent = prompt(&fx, 1).await;

    let events = fx.task_events(&fx.task);
    let t38s = t38s(&fx);
    assert_eq!(t38s.len(), 1);
    let closed = session_moved(&events, &old, "disconnected", "closed").unwrap();
    assert_eq!(closed.payload["outcome"], "superseded");
    let new = fx.sessions(&fx.task).last().unwrap().id.clone();
    let created = events
        .iter()
        .find(|e| e.event_type.as_str() == "session.created" && e.session_id.as_ref() == Some(&new))
        .unwrap();
    assert_eq!(created.payload["supersedes_session_id"], old.as_str());
    assert!(t38s[0].seq < closed.seq && closed.seq < created.seq && created.seq < sent.seq);
    assert_eq!(sent.session_id.as_ref(), Some(&new));
    assert_eq!(sent.payload["origin"], "handoff");
    let text = prompt_text(&sent);
    assert!(text.contains("- ci / build\n"), "{text}");
    assert_eq!(fx.sessions(&fx.task).len(), 2);
    assert_eq!(fx.state(), TaskState::Running);
    cancelled(&fx).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failure_with_pending_checks_waits() {
    let rows = checks(&[("ci", "build", "fail"), ("ci", "docs", "pending")]);
    let fx = ci_with_agent("ci-back-waits", Opts::default(), rows).await;
    let failed = CiStatus::Failure {
        failed: vec!["ci / build".into()],
    };
    wait_watch(&fx, CiWatchState::Polling, failed).await;
    fx.wait_gh_calls(fx.gh_paths().len() + 6).await;
    assert!(t38s(&fx).is_empty());
    assert_eq!(fx.state(), TaskState::Ci);
    fx.script(vec![open_at(&sha(1)), failing("build")]);
    wait_t38s(&fx, 1).await;
    cancelled(&fx).await;
}

/// "Check again" acts on what it finds like the loop does, which here does not poll again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn check_again_sends_a_failed_ci_back() {
    let fx = PrFx::published("ci-back-again").await;
    let rows = checks(&[("ci", "build", "pending")]);
    let rules = vec![open_at(&sha(1)), times(1, rows), failing("build")];
    let fx = enter_ci(fx, TaskTestHooks::default(), rules).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Pending).await;
    fx.svc().pr_check(&fx.task).await.unwrap();
    assert_eq!(t38s(&fx).len(), 1);
    cancelled(&fx).await;
}

/// A commit status such as `codecov/patch` goes from passed to failed without a pending.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_passed_check_that_fails_later_sends_back() {
    let status = "codecov/patch";
    let green = checks(&[("", status, "pass"), ("ci", "docs", "pending")]);
    let fx = ci_with_agent("ci-back-status", Opts::default(), green).await;
    wait_until("both checks", || ci_rows(&fx).len() == 2).await;
    let red = |docs| checks(&[("", status, "fail"), ("ci", "docs", docs)]);
    fx.script(vec![open_at(&sha(1)), red("pending")]);
    wait_until("the failure", || ci_rows(&fx).len() == 3).await;
    fx.wait_gh_calls(fx.gh_paths().len() + 6).await;
    let states = |docs| {
        [
            state_of("ci / docs", docs),
            state_of(status, CheckState::Passed),
            state_of(status, CheckState::Failed),
        ]
    };
    assert_eq!(ci_states(&fx), states(CheckState::Running), "one new run");
    assert!(t38s(&fx).is_empty(), "docs is still pending");

    fx.script(vec![open_at(&sha(1)), red("pass")]);
    wait_t38s(&fx, 1).await;
    let text = prompt_text(&prompt(&fx, 1).await);
    let listed = format!("\n- {status}\n  {CHECK_LINK}\n\n");
    assert!(text.contains(&listed), "{text}");
    assert_eq!(ci_states(&fx), states(CheckState::Passed));
    cancelled(&fx).await;
}

/// `push` and `pull_request` both ran the workflow, and concurrency cancelled the first run: the
/// label is recorded as cancelled while the second run goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failure_after_a_cancelled_row_of_the_same_label_sends_back() {
    let fx = PrFx::published("ci-back-twin").await;
    let rows = |second| checks(&[("ci", "build", "cancel"), ("ci", "build", second)]);
    let fx = enter_ci(fx, every(20), vec![open_at(&sha(1)), rows("pending")]).await;
    let cancel = || state_of("ci / build", CheckState::Cancelled);
    wait_until("the cancelled row", || ci_states(&fx) == [cancel()]).await;
    fx.wait_gh_calls(fx.gh_paths().len() + 6).await;
    assert!(t38s(&fx).is_empty());

    fx.script(vec![open_at(&sha(1)), rows("fail")]);
    wait_t38s(&fx, 1).await;
    let failed = state_of("ci / build", CheckState::Failed);
    assert_eq!(ci_states(&fx), [cancel(), failed]);
    cancelled(&fx).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_cancelled_checks_do_not_send_back() {
    let fx = PrFx::published("ci-back-cancel").await;
    let rows = checks(&[("ci", "build", "cancel"), ("ci", "docs", "pass")]);
    let fx = enter_ci(fx, every(20), vec![open_at(&sha(1)), rows]).await;
    let failed = CiStatus::Failure {
        failed: vec!["ci / build".into()],
    };
    wait_watch(&fx, CiWatchState::Polling, failed).await;
    fx.wait_gh_calls(fx.gh_paths().len() + 6).await;
    assert!(t38s(&fx).is_empty());
    assert_eq!(fx.state(), TaskState::Ci);
}

/// The same check fails in two rounds: T42 (the history is read from the events of the CI watch),
/// and the session ends with the task.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ci_repair_limit() {
    let fx = ci_with_agent("ci-twice-red", Opts::default(), failing("build")).await;
    wait_t38s(&fx, 1).await;
    prompt(&fx, 1).await;
    next_round(&fx, 2, failing("build")).await;
    assert_eq!(
        failed_with(&fx).await,
        "the same CI checks failed twice in a row: ci / build"
    );
    assert_eq!(t38s(&fx).len(), 1);
    fx.wait_session(&fx.task, SessionState::Closed).await;
    let session = fx.sessions(&fx.task)[0].id.clone();
    let events = fx.task_events(&fx.task);
    let closed = session_moved(&events, &session, "idle", "closed").unwrap();
    assert_eq!(closed.payload["outcome"], "failed");
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// The human interventions the dogfood metrics count for the task (P9-2a).
fn interventions(fx: &PrFx) -> u32 {
    let events = decode_events(fx.task_events(&fx.task));
    task_metrics(&events).unwrap().human_interventions
}

/// The user's send-back is never refused by the limit, but it counts for the next round. Only the
/// user's is a human intervention.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ci_send_back_ignores_the_repair_limit() {
    let mut fx = PrFx::published("ci-limit").await;
    fx.fx.settings.max_repair_rounds = 1;
    let before = interventions(&fx);
    let fx = enter_ci(fx, every(50), vec![open_at(&sha(1)), failing("build")]).await;
    wait_t38s(&fx, 1).await;
    assert_eq!(interventions(&fx), before, "sent back by itself");
    prompt(&fx, 0).await;

    let rows = checks(&[("ci", "build", "fail"), ("ci", "docs", "pending")]);
    next_round(&fx, 2, rows).await;
    let before = interventions(&fx);
    fx.svc().ci_send_back(&fx.task, "Try it").await.unwrap();
    assert_eq!(t38s(&fx).len(), 2);
    assert_eq!(interventions(&fx), before + 1, "one click");
    prompt(&fx, 1).await;

    next_round(&fx, 3, failing("lint")).await;
    assert_eq!(failed_with(&fx).await, "more than 1 repair rounds");
    assert_eq!(t38s(&fx).len(), 2);
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// Rounds of another phase and of an earlier start of the app count too.
#[test]
fn repair_count_survives_restart() {
    migrate_own_db();
    let rt = runtime();
    let (mut fx, calls) = rt.block_on(async {
        let mut fx = PrFx::published("ci-count").await;
        fx.fx.settings.max_repair_rounds = 2;
        let fx = enter_ci(fx, every(50), vec![open_at(&sha(1)), failing("build")]).await;
        wait_t38s(&fx, 1).await;
        prompt(&fx, 0).await;
        fx.wait_session(&fx.task, SessionState::Idle).await;
        // T22 by events.
        use TaskState::{Running, Verifying};
        fx.move_to(Running, Verifying, TaskTrigger::ImplementationDone);
        let check_id = CheckId::generate();
        let started = CheckStartedPayload {
            check_id: check_id.clone(),
            name: "unit".into(),
            origin: CheckOrigin::Local,
            command: Some(vec!["cargo".into(), "test".into()]),
            cwd: Some(".".into()),
            external_url: None,
        };
        let finished = CheckFinishedPayload {
            check_id,
            state: CheckFinishState::Failed,
            exit_code: Some(1),
            duration_ms: Some(10),
            artifact: None,
        };
        fx.append(ActorKind::Orchestrator, EventBody::CheckStarted(started));
        fx.append(ActorKind::Orchestrator, EventBody::CheckFinished(finished));
        fx.move_to(Verifying, Running, TaskTrigger::ChecksFailed);
        let calls = prompts(&fx.task_events(&fx.task)).len();
        (fx, calls)
    });
    fx.fx.crash(rt);
    let rt = runtime();
    rt.block_on(async {
        fx.no_process_left().await;
        fx.fx.restart(every(50));
        fx.svc().resume(&fx.task).await.unwrap();
        prompt(&fx, calls).await;
        next_round(&fx, 2, failing("lint")).await;
        assert_eq!(failed_with(&fx).await, "more than 2 repair rounds");
        assert_eq!(t38s(&fx).len(), 1);
        fx.no_process_left().await;
        assert_replays(&fx.store);
    });
}

const NOTE_VAR: &str = "AGENTDOCK_TEST_CI_NOTE_KEY";
const APP_SECRET: &str = "known-app-secret-0123456789";
const ADAPTER_SECRET: &str = "known-adapter-secret-9876543210";

/// The user sends the task back while CI still runs. The note, the end of the running check and T38
/// are one transaction; no secret of the note is stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ci_send_back_stores_the_note_with_t38() {
    std::env::set_var(NOTE_VAR, ADAPTER_SECRET);
    let opts = Opts {
        secrets: vec![APP_SECRET.to_owned()],
        auth_env_names: vec![NOTE_VAR.to_owned()],
        ..Opts::default()
    };
    let rows = checks(&[("ci", "build", "fail"), ("ci", "docs", "pending")]);
    let fx = ci_with_agent("ci-note", opts, rows).await;
    wait_until("both checks", || ci_rows(&fx).len() == 2).await;
    let before = head_seq(&fx);
    for blank in ["", " \n"] {
        let refused = fx.svc().ci_send_back(&fx.task, blank).await;
        assert!(
            matches!(refused, Err(TaskError::BadObjective)),
            "{refused:?}"
        );
    }
    assert_eq!(head_seq(&fx), before);

    let note = format!("Skip that job a={APP_SECRET} b={ADAPTER_SECRET} END-NOTE");
    fx.svc().ci_send_back(&fx.task, &note).await.unwrap();
    let events = fx.task_events(&fx.task);
    let written: Vec<_> = events.iter().filter(|e| e.seq > before).take(3).collect();
    let types: Vec<&str> = written.iter().map(|e| e.event_type.as_str()).collect();
    assert_eq!(
        types,
        [
            "session.summary_recorded",
            "check.finished",
            "task.state_changed"
        ]
    );
    assert_eq!(written[0].actor.kind, ActorKind::User);
    assert_eq!(written[0].payload["source"], "user_written");
    assert_eq!(written[0].payload["purpose"], "handoff");
    assert_eq!(written[2].payload["trigger"], "ci_failed");
    assert_eq!(written[2].actor.kind, ActorKind::Orchestrator);
    let docs = state_of("ci / docs", CheckState::Cancelled);
    assert_eq!(ci_states(&fx)[1], docs);

    let text = prompt_text(&prompt(&fx, 1).await);
    for want in [
        "The user's note:\nSkip that job a=[REDACTED",
        "END-NOTE",
        "\n- ci / build\n",
    ] {
        assert!(text.contains(want), "{want:?} missing:\n{text}");
    }
    assert!(!text.contains("ci / docs"), "{text}");
    let all = serde_json::to_string(&fx.task_events(&fx.task)).unwrap();
    assert!(!all.contains(APP_SECRET) && !all.contains(ADAPTER_SECRET));

    let before = t38s(&fx).len();
    let again = fx.svc().ci_send_back(&fx.task, "x").await;
    assert!(matches!(again, Err(TaskError::Transition(_))), "{again:?}");
    assert_eq!(t38s(&fx).len(), before);
    cancelled(&fx).await;
}

/// The prompt of an automatic T38 never reached the agent: the next session gets it, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undelivered_ci_failure_is_sent_on_resume() {
    let opts = with_hooks(first_not_delivered(1));
    let fx = ci_with_agent("ci-resend", opts, failing("build")).await;
    wait_t38s(&fx, 1).await;
    fx.svc().pause(&fx.task).await.unwrap();
    assert_eq!(prompts(&fx.task_events(&fx.task)).len(), 1, "not delivered");
    let text = handoff_after(&fx, fx.svc().resume(&fx.task)).await;
    let listed = format!("\n- ci / build\n  {CHECK_LINK}\n\n");
    for want in ["SAY: ok", "The pull request's CI failed", &listed] {
        assert!(text.contains(want), "{want:?} missing:\n{text}");
    }
    assert!(!text.contains("The user's note"), "{text}");
    assert_eq!(t38s(&fx).len(), 1, "a resend is no new round");

    fx.wait_session(&fx.task, SessionState::Idle).await;
    fx.svc().pause(&fx.task).await.unwrap();
    let again = handoff_after(&fx, fx.svc().resume(&fx.task)).await;
    assert!(!again.contains("ci / build"), "sent once:\n{again}");
    cancelled(&fx).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undelivered_ci_note_survives_a_retry() {
    let opts = with_hooks(first_not_delivered(1));
    let rows = checks(&[("ci", "build", "pass")]);
    let fx = ci_with_agent("ci-resend-note", opts, rows).await;
    let green = CiStatus::Success;
    wait_watch(&fx, CiWatchState::Polling, green).await;
    fx.svc().ci_send_back(&fx.task, "My note").await.unwrap();
    // T15, as when the relaunch that was to carry the note fails.
    let (from, to) = (TaskState::Running, TaskState::Failed);
    let mut t15 = task_change(from, to, TaskTrigger::UnrecoverableError);
    t15.failure = Some(Failure {
        code: "launch_failed".into(),
        message: None,
    });
    fx.append(ActorKind::Orchestrator, EventBody::TaskStateChanged(t15));

    let text = handoff_after(&fx, fx.svc().retry(&fx.task)).await;
    assert!(
        text.contains("sent this task back from CI.\n\nThe user's note:\nMy note\n"),
        "{text}"
    );
    assert!(!text.contains("ci / build"), "it passed:\n{text}");
    cancelled(&fx).await;
}

/// The agent never heard of the first failure, so the same one again is no repeat; the third is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_undelivered_round_is_not_the_same_failure_twice() {
    let opts = with_hooks(first_not_delivered(1));
    let fx = ci_with_agent("ci-unheard", opts, failing("build")).await;
    wait_t38s(&fx, 1).await;
    next_round(&fx, 2, failing("build")).await;
    wait_t38s(&fx, 2).await;
    prompt(&fx, 1).await;
    next_round(&fx, 3, failing("build")).await;
    let why = failed_with(&fx).await;
    assert!(why.contains("twice in a row: ci / build"), "{why}");
    assert_eq!(t38s(&fx).len(), 2);
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// A read of the stay before ends in the next stay with a failure that is not new, so nothing is
/// written and the sink refuses nothing: the T38 transaction itself has to see that the stay is over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failure_of_an_earlier_stay_does_not_send_back() {
    let fx = PrFx::published("ci-back-late").await;
    let rows = checks(&[("ci", "build", "fail"), ("ci", "docs", "pending")]);
    let rules = vec![
        open_at(&sha(1)),
        times(1, rows),
        held(checks(&[("ci", "build", "fail")]), CI_ANSWER),
    ];
    let fx = enter_ci(fx, TaskTestHooks::default(), rules).await;
    wait_until("both checks", || ci_rows(&fx).len() == 2).await;
    let calls = fx.gh_paths().len();
    let reading = {
        let (svc, task) = (fx.svc().clone(), fx.task.clone());
        tokio::spawn(async move { svc.pr_check(&task).await })
    };
    fx.wait_gh_calls(calls + 2).await;
    fx.svc().pause(&fx.task).await.unwrap();
    // Nothing of the new stay is recorded, which the old read would try to finish.
    fx.script(vec![open_at(&sha(1)), no_checks()]);
    resumed_into_ci(&fx).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::NoChecks).await;
    let before = head_seq(&fx);

    fx.let_through(CI_ANSWER);
    reading.await.unwrap().unwrap();
    assert_eq!(head_seq(&fx), before, "nothing written");
    assert_eq!(fx.state(), TaskState::Ci);
    assert!(t38s(&fx).is_empty());
    cancelled(&fx).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn user_and_watcher_send_back_at_once_write_one_t38() {
    let rows = checks(&[("ci", "build", "fail"), ("ci", "docs", "pending")]);
    let fx = ci_with_agent("ci-back-both", Opts::default(), rows).await;
    wait_until("both checks", || ci_rows(&fx).len() == 2).await;
    fx.script(vec![open_at(&sha(1)), failing("build")]);
    let (user, watcher) = tokio::join!(
        fx.svc().ci_send_back(&fx.task, "My note"),
        fx.svc().pr_check(&fx.task)
    );
    for end in [user, watcher] {
        assert!(
            matches!(end, Ok(()) | Err(TaskError::Transition(_))),
            "{end:?}"
        );
    }
    prompt(&fx, 1).await;
    fx.wait_session(&fx.task, SessionState::Idle).await;
    assert_eq!(t38s(&fx).len(), 1);
    assert_eq!(prompts(&fx.task_events(&fx.task)).len(), 2);
    assert_eq!(fx.state(), TaskState::Running);
    cancelled(&fx).await;
}

// ---- accepting, giving up and the status (P8-4 `accept_ci`, `fail_pr`, `pr_status`) -------------

async fn status(fx: &PrFx) -> PrCiStatusView {
    fx.svc().pr_status(&fx.task).await.unwrap()
}

/// `accept_ci` refused with `reason`: the task stays in `ci` with its watch, and T39 is not there.
async fn not_accepted(fx: &PrFx, reason: ActionReason) {
    let refused = fx.svc().accept_ci(&fx.task).await;
    assert!(
        matches!(&refused, Err(TaskError::CiNotAccepted { reason: r }) if *r == reason),
        "{reason:?}: {refused:?}"
    );
    assert_eq!(fx.state(), TaskState::Ci);
    let view = status(fx).await;
    assert_eq!(view.phase.actions.accept.reason, Some(reason));
    assert_ne!(view.ci_watch, CiWatchState::None);
}

fn t39(fx: &PrFx) -> Option<(String, String, String, String)> {
    let mut changes = task_changes(&fx.task_events(&fx.task));
    changes.retain(|c| c.1 == "completed");
    changes.pop()
}

fn comment_target() -> serde_json::Value {
    json!({
        "description": "comment on PR #12",
        "pr_number": 12,
        "content_sha256": "0".repeat(64),
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ci_success_waits_for_user_then_accept_closes_the_session() {
    let green = checks(&[("ci", "build", "pass")]);
    let fx = ci_with_agent("ci-accept", Opts::default(), green).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Success).await;
    fx.wait_gh_calls(fx.gh_paths().len() + 6).await;
    assert_eq!(fx.state(), TaskState::Ci, "green CI waits for the user");
    let session = fx.sessions(&fx.task)[0].id.clone();

    fx.svc().accept_ci(&fx.task).await.unwrap();
    assert_eq!(fx.state(), TaskState::Completed);
    let accepted = tc("ci", "completed", "ci_passed_accepted", "user");
    assert_eq!(t39(&fx), Some(accepted));
    fx.wait_session(&fx.task, SessionState::Closed).await;
    let events = fx.task_events(&fx.task);
    let closed = session_moved(&events, &session, "idle", "closed").unwrap();
    assert_eq!(closed.payload["outcome"], "succeeded");
    let gone = (CiWatchState::None, None);
    wait_until("no watch", || fx.svc().ci_watch(&fx.task) == gone).await;
    assert_eq!(status(&fx).await.phase.phase, PhaseView::Completed);

    let again = fx.svc().accept_ci(&fx.task).await;
    assert!(matches!(again, Err(TaskError::Transition(_))), "{again:?}");
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[test]
fn agent_cannot_accept_ci() {
    let fx = Fx::at(HAPPY, 52);
    let (mut sink, round) = (fx.sink(), fx.round().unwrap());
    let passed = [row(Some("ci"), "build", CiBucket::Pass)];
    assert!(is_appended(&fx.poll(&mut sink, round, &passed)));
    let t39 = |actor| {
        let accepted = task_change(
            TaskState::Ci,
            TaskState::Completed,
            TaskTrigger::CiPassedAccepted,
        );
        let body = vec![EventBody::TaskStateChanged(accepted)];
        append_to(&fx.store, &fx.project, &fx.task, None, actor, body)
    };
    for actor in [
        ActorKind::Adapter,
        ActorKind::Policy,
        ActorKind::Orchestrator,
    ] {
        assert!(t39(actor).is_err(), "{actor:?}");
        assert_eq!(fx.state(), TaskState::Ci);
    }
    t39(ActorKind::User).unwrap();
    assert_eq!(fx.state(), TaskState::Completed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_checks_cannot_complete() {
    let fx = PrFx::published("accept-none").await;
    let rules = vec![open_at(&sha(1)), no_checks()];
    let fx = enter_ci(fx, TaskTestHooks::default(), rules).await;
    not_accepted(&fx, ActionReason::NoChecks).await;
    assert!(ci_rows(&fx).is_empty());
}

/// What the last poll found is not enough: a check appeared since.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accept_reads_github_again() {
    let fx = PrFx::published("accept-again").await;
    let build = ("ci", "build", "pass");
    let rules = vec![open_at(&sha(1)), checks(&[build])];
    let fx = enter_ci(fx, TaskTestHooks::default(), rules).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Success).await;
    assert_eq!(accept_refused(&fx), None, "as far as the last poll knows");

    let pending = checks(&[build, ("ci", "deploy", "pending")]);
    fx.script(vec![open_at(&sha(1)), pending]);
    not_accepted(&fx, ActionReason::CiPending).await;
    let deploy = state_of("ci / deploy", CheckState::Running);
    assert!(ci_states(&fx).contains(&deploy));

    let green = checks(&[build, ("ci", "deploy", "pass")]);
    fx.script(vec![open_at(&sha(1)), green]);
    fx.svc().accept_ci(&fx.task).await.unwrap();
    assert_eq!(fx.state(), TaskState::Completed);
    assert_replays(&fx.store);
}

/// A check went from passed to cancelled between two polls (rerun on GitHub). That is not recorded
/// for a run that already ended, so the store alone would let the user complete the task.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accept_sees_a_failure_that_the_store_does_not_have() {
    let fx = PrFx::published("accept-flip").await;
    let rules = vec![open_at(&sha(1)), checks(&[("ci", "build", "pass")])];
    let fx = enter_ci(fx, TaskTestHooks::default(), rules).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Success).await;
    assert_eq!(accept_refused(&fx), None);

    fx.script(vec![open_at(&sha(1)), checks(&[("ci", "build", "cancel")])]);
    let before = head_seq(&fx);
    not_accepted(&fx, ActionReason::CiFailed).await;
    let passed = [state_of("ci / build", CheckState::Passed)];
    assert_eq!(ci_states(&fx), passed, "the store still says passed");
    assert_eq!(head_seq(&fx), before, "nothing was written");
}

/// CI that failed since the last poll does what every poll does: the task goes back to the agent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accept_of_a_failed_ci_sends_the_task_back() {
    let fx = PrFx::published("accept-failed").await;
    let pending = checks(&[("ci", "build", "pending")]);
    let fx = enter_ci(
        fx,
        TaskTestHooks::default(),
        vec![open_at(&sha(1)), pending],
    )
    .await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Pending).await;
    fx.script(vec![open_at(&sha(1)), failing("build")]);
    let refused = fx.svc().accept_ci(&fx.task).await;
    let failed = ActionReason::CiFailed;
    assert!(
        matches!(&refused, Err(TaskError::CiNotAccepted { reason }) if *reason == failed),
        "{refused:?}"
    );
    assert_eq!((t38s(&fx).len(), t39(&fx)), (1, None));
    cancelled(&fx).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accept_needs_the_pushed_head_and_a_readable_github() {
    let fx = PrFx::published("accept-head").await;
    let green = checks(&[("ci", "build", "pass")]);
    let rules = vec![open_at(&sha(1)), green.clone()];
    let fx = enter_ci(fx, TaskTestHooks::default(), rules).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Success).await;
    let before = head_seq(&fx);

    let mut down = open_at(&sha(1));
    down["exit"] = json!(1);
    down["stdout"] = json!("");
    fx.script(vec![down]);
    not_accepted(&fx, ActionReason::CiUnavailable).await;
    fx.script(vec![open_at(&sha(2)), green.clone()]);
    not_accepted(&fx, ActionReason::HeadChanged).await;
    assert_eq!(status(&fx).await.ci_watch, CiWatchState::Stopped);
    assert_eq!(head_seq(&fx), before);

    fx.script(vec![open_at(&sha(1)), green]);
    fx.svc().accept_ci(&fx.task).await.unwrap();
    assert_eq!(fx.state(), TaskState::Completed);
}

/// The read of GitHub was green for the stay before: it says nothing about this one, although its
/// checks passed too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accept_of_an_earlier_stay_is_refused() {
    let fx = PrFx::published("accept-late").await;
    let green = checks(&[("ci", "build", "pass")]);
    let rules = vec![
        open_at(&sha(1)),
        times(1, green.clone()),
        held(green.clone(), CI_ANSWER),
    ];
    let fx = enter_ci(fx, TaskTestHooks::default(), rules).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Success).await;
    let calls = fx.gh_paths().len();
    let accepting = {
        let (svc, task) = (fx.svc().clone(), fx.task.clone());
        tokio::spawn(async move { svc.accept_ci(&task).await })
    };
    fx.wait_gh_calls(calls + 2).await;
    fx.svc().pause(&fx.task).await.unwrap();
    fx.script(vec![open_at(&sha(1)), green]);
    resumed_into_ci(&fx).await;
    let passed = || state_of("ci / build", CheckState::Passed);
    wait_until("the new stay", || ci_states(&fx) == [passed(), passed()]).await;

    fx.let_through(CI_ANSWER);
    let refused = accepting.await.unwrap();
    assert!(
        matches!(refused, Err(TaskError::Transition(_))),
        "{refused:?}"
    );
    assert_eq!((fx.state(), t39(&fx)), (TaskState::Ci, None));
    fx.svc().accept_ci(&fx.task).await.unwrap();
    assert_eq!(fx.state(), TaskState::Completed);
}

/// The store refuses T39 for good in a stay in which a run failed; the next stay starts anew.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accept_after_a_rerun_is_refused_then_pause_and_resume_allow_it() {
    let red = checks(&[("ci", "build", "fail"), ("ci", "docs", "pending")]);
    let fx = ci_with_agent("accept-rerun", Opts::default(), red).await;
    wait_until("both checks", || ci_rows(&fx).len() == 2).await;
    let green = checks(&[("ci", "build", "pass"), ("ci", "docs", "pass")]);
    fx.script(vec![open_at(&sha(1)), green]);
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Success).await;
    wait_until("docs", || {
        ci_states(&fx).contains(&state_of("ci / docs", CheckState::Passed))
    })
    .await;

    let before = head_seq(&fx);
    not_accepted(&fx, ActionReason::EarlierFailure).await;
    assert_eq!(head_seq(&fx), before, "nothing cancelled, nothing closed");
    fx.wait_session(&fx.task, SessionState::Idle).await;

    fx.svc().pause(&fx.task).await.unwrap();
    resumed_into_ci(&fx).await;
    fx.svc().accept_ci(&fx.task).await.unwrap();
    assert_eq!(fx.state(), TaskState::Completed);
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// T39 needs every operation reconciled: refused before anything is cancelled or closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accept_with_an_unknown_operation_leaves_the_session_alone() {
    let green = checks(&[("ci", "build", "pass")]);
    let fx = ci_with_agent("accept-unknown", Opts::default(), green).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Success).await;
    let lost = fx.unknown(OperationKind::PrComment, comment_target()).await;
    let before = head_seq(&fx);
    let refused = fx.svc().accept_ci(&fx.task).await;
    assert!(
        matches!(refused, Err(TaskError::OperationUnreconciled)),
        "{refused:?}"
    );
    assert_eq!(head_seq(&fx), before);
    fx.wait_session(&fx.task, SessionState::Idle).await;

    fx.reconciled(&lost, ReconcileFinding::Undeterminable);
    fx.svc().accept_ci(&fx.task).await.unwrap();
    assert_eq!(fx.state(), TaskState::Completed);
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// An approved operation of `kind` that failed before it had any effect.
async fn failed_operation(fx: &PrFx, kind: OperationKind, target: serde_json::Value) {
    let failed = EffectOutcome::Failed {
        effect: FailureEffect::None,
        error: "simulated".into(),
    };
    fx.approved(kind, target, failed).await.1.unwrap_err();
}

/// `fail_pr` is refused and writes nothing, and the view says so.
async fn give_up_refused(fx: &PrFx) -> TaskError {
    assert!(!status(fx).await.can_give_up);
    let (before, state) = (head_seq(fx), fx.state());
    let refused = fx.svc().fail_pr(&fx.task).await.unwrap_err();
    assert_eq!((head_seq(fx), fx.state()), (before, state));
    refused
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn give_up_after_failed_push_writes_t36() {
    let fx = PrFx::published_with_agent("give-up", Opts::default()).await;
    failed_operation(&fx, OperationKind::GitPush, fx.push_target(&sha(2))).await;
    assert_eq!(fx.state(), TaskState::Pr, "never by itself");
    assert!(status(&fx).await.can_give_up);

    fx.svc().fail_pr(&fx.task).await.unwrap();
    assert_eq!(fx.state(), TaskState::Failed);
    let events = fx.task_events(&fx.task);
    let last = task_changes(&events).pop().unwrap();
    assert_eq!(last, tc("pr", "failed", "operation_failed", "orchestrator"));
    let t36 = task_change_to(&events, "failed").unwrap();
    assert_eq!(t36.payload["failure"]["code"], "operation_failed");
    fx.wait_session(&fx.task, SessionState::Closed).await;
    let session = fx.sessions(&fx.task)[0].id.clone();
    let events = fx.task_events(&fx.task);
    let closed = session_moved(&events, &session, "idle", "closed").unwrap();
    assert_eq!(closed.payload["outcome"], "failed");
    assert!(!status(&fx).await.can_give_up);

    fx.svc().retry(&fx.task).await.expect("not a dead end");
    fx.wait_task(&fx.task, TaskState::Running).await;
    cancelled(&fx).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn give_up_needs_a_failed_latest_publish() {
    let fx = PrFx::new("give-up-when").await;
    let transition = |e: TaskError| assert!(matches!(e, TaskError::Transition(_)), "{e:?}");
    transition(give_up_refused(&fx).await);
    failed_operation(&fx, OperationKind::GitPush, fx.push_target(&sha(1))).await;
    assert!(status(&fx).await.can_give_up);
    fx.push_succeeds(&sha(2)).await;
    transition(give_up_refused(&fx).await);

    let target = json!({ "description": "create PR", "ref": fx.branch, "base": "develop" });
    failed_operation(&fx, OperationKind::PrCreate, target).await;
    assert!(status(&fx).await.can_give_up);
    // Another kind of operation is no publish: the failed one is still the latest.
    let commented = EffectOutcome::Succeeded { result: json!({}) };
    let comment = fx.approved(OperationKind::PrComment, comment_target(), commented);
    comment.await.1.unwrap();
    assert!(status(&fx).await.can_give_up);

    fx.pr_created(12, "main").await;
    transition(give_up_refused(&fx).await);
    fx.script(vec![open_at(&sha(2)), no_checks()]);
    assert_eq!(gate(&fx).await.unwrap(), Ok(()));
    wait_watch(&fx, CiWatchState::Polling, CiStatus::NoChecks).await;
    transition(give_up_refused(&fx).await);
    assert_replays(&fx.store);
}

/// A failure of the round before says nothing about this one, in which nothing was tried yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn give_up_ignores_a_failure_of_an_earlier_round() {
    let fx = PrFx::published("give-up-round").await;
    let target = json!({ "description": "create PR", "ref": fx.branch, "base": "develop" });
    failed_operation(&fx, OperationKind::PrCreate, target).await;
    assert!(status(&fx).await.can_give_up);
    fx.move_to(TaskState::Pr, TaskState::Ci, TaskTrigger::PrPublished);
    fx.sent_back_to_pr();
    let refused = give_up_refused(&fx).await;
    assert!(matches!(refused, TaskError::Transition(_)), "{refused:?}");

    failed_operation(&fx, OperationKind::GitPush, fx.push_target(&sha(2))).await;
    assert!(status(&fx).await.can_give_up);
    fx.svc().fail_pr(&fx.task).await.unwrap();
    assert_eq!(fx.state(), TaskState::Failed);
    assert_replays(&fx.store);
}

/// In `failed` nothing could reconcile the operation, and T47 is refused until it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn give_up_waits_for_an_unknown_operation() {
    let fx = PrFx::new("give-up-unknown").await;
    let lost = fx.unknown(OperationKind::PrComment, comment_target()).await;
    failed_operation(&fx, OperationKind::GitPush, fx.push_target(&sha(1))).await;
    let refused = give_up_refused(&fx).await;
    assert!(
        matches!(refused, TaskError::OperationUnreconciled),
        "{refused:?}"
    );

    fx.reconciled(&lost, ReconcileFinding::Undeterminable);
    assert!(status(&fx).await.can_give_up);
    fx.svc().fail_pr(&fx.task).await.unwrap();
    assert_eq!(fx.state(), TaskState::Failed);
    assert_replays(&fx.store);
}

/// A push that still runs may succeed: giving up neither ends the task nor aborts the push.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn give_up_does_not_touch_a_running_push() {
    let fx = PrFx::new("give-up-running").await;
    let done = EffectOutcome::Succeeded {
        result: json!({ "remote_sha": sha(1) }),
    };
    let (end, ended) = tokio::sync::oneshot::channel::<()>();
    let until = async move { ended.await.unwrap() };
    let target = fx.push_target(&sha(1));
    let push = fx.start_until(OperationKind::GitPush, target, done, until);
    fx.decide(UserDecision::Approve).await;
    fx.wait_task(&fx.task, TaskState::Pr).await;
    let started = [OperationState::Started];
    let open = |view: PrCiStatusView| -> Vec<OperationState> {
        view.open_operations.iter().map(|o| o.state).collect()
    };
    let deadline = Instant::now() + LONG;
    while open(status(&fx).await) != started {
        assert!(Instant::now() < deadline, "the push did not start");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let refused = give_up_refused(&fx).await;
    assert!(
        matches!(refused, TaskError::OperationUnreconciled),
        "{refused:?}"
    );
    assert_eq!(open(status(&fx).await), started);
    end.send(()).unwrap();
    push.await.unwrap().unwrap();
    assert_eq!(status(&fx).await.pushed_sha, Some(sha(1)));
    assert_replays(&fx.store);
}

/// Says so when it is dropped, and holds the thread that drops it until it is told to go on.
struct HeldDrop {
    dropping: Option<tokio::sync::oneshot::Sender<()>>,
    go_on: std::sync::mpsc::Receiver<()>,
}

impl Drop for HeldDrop {
    fn drop(&mut self) {
        let _ = self.dropping.take().unwrap().send(());
        let _ = tokio::task::block_in_place(|| self.go_on.recv_timeout(LONG));
    }
}

/// Starts an operation that runs until it is aborted (and `held` is dropped); the user approved
/// it and `operation.started` is written.
async fn running_operation(
    fx: &PrFx,
    kind: OperationKind,
    target: serde_json::Value,
    held: Option<HeldDrop>,
) -> tokio::task::JoinHandle<Result<serde_json::Value, GuardError>> {
    let (begun, runs) = tokio::sync::oneshot::channel();
    let forever = async move {
        let _held = held;
        begun.send(()).unwrap();
        std::future::pending::<()>().await;
    };
    let never = EffectOutcome::Succeeded { result: json!({}) };
    let run = fx.start_until(kind, target, never, forever);
    fx.decide(UserDecision::Approve).await;
    tokio::time::timeout(LONG, runs)
        .await
        .expect("the operation started")
        .unwrap();
    run
}

/// Every `operation.outcome_unknown` of the task as `(seq, operation, cause)`.
fn unknown_outcomes(fx: &PrFx) -> Vec<(u64, String, String)> {
    let mut events = fx.task_events(&fx.task);
    events.retain(|e| e.event_type.as_str() == "operation.outcome_unknown");
    let text = |v: &serde_json::Value| v.as_str().unwrap().to_owned();
    let of = |e: EventEnvelope| {
        let (op, cause) = (&e.payload["operation_id"], &e.payload["cause"]);
        (e.seq, text(op), text(cause))
    };
    events.into_iter().map(of).collect()
}

/// #83 item 1: H0's steps are not one step. A push that starts while step 1 still waits for the
/// end of another operation is not in its list, so step 3 refuses; the next cancel finds it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_overtaken_by_an_operation_start_fails_then_succeeds() {
    let mut fx = PrFx::published("cancel-started").await;
    fx.approvals = fx.fx.approvals();
    let (dropping, aborted) = tokio::sync::oneshot::channel();
    let (go_on, told) = std::sync::mpsc::channel();
    let held = HeldDrop {
        dropping: Some(dropping),
        go_on: told,
    };
    let comment = OperationKind::PrComment;
    let first = running_operation(&fx, comment, comment_target(), Some(held)).await;
    let first_op = fx.last_operation();
    let cancel = {
        let (svc, task) = (fx.svc().clone(), fx.task.clone());
        tokio::spawn(async move { svc.cancel(&task).await })
    };
    tokio::time::timeout(LONG, aborted)
        .await
        .expect("step 1 aborted the first operation")
        .unwrap();
    let target = fx.push_target(&sha(2));
    let second = running_operation(&fx, OperationKind::GitPush, target, None).await;
    let second_op = fx.last_operation();
    let changes = task_changes(&fx.task_events(&fx.task));
    assert!(!cancel.is_finished(), "step 1 waits for the first");
    go_on.send(()).unwrap();

    let refused = cancel.await.unwrap();
    assert!(
        matches!(refused, Err(TaskError::Transition(_))),
        "{refused:?}"
    );
    assert_eq!(task_changes(&fx.task_events(&fx.task)), changes);
    assert_eq!(fx.state(), TaskState::Pr);
    let states = || -> Vec<(String, OperationState)> {
        let ops = fx.store.operations_of(&fx.task).unwrap();
        let mine = |id: &str| [first_op.as_str(), second_op.as_str()].contains(&id);
        ops.into_iter()
            .map(|o| (o.id.as_str().to_owned(), o.state))
            .filter(|(id, _)| mine(id))
            .collect()
    };
    let (a, b) = (first_op.as_str().to_owned(), second_op.as_str().to_owned());
    let lost = OperationState::OutcomeUnknown;
    let half = [(a.clone(), lost), (b.clone(), OperationState::Started)];
    assert_eq!(states(), half);

    fx.svc().cancel(&fx.task).await.unwrap();
    assert_eq!(fx.state(), TaskState::Cancelled);
    assert_eq!(states(), [(a.clone(), lost), (b.clone(), lost)]);
    let ended = unknown_outcomes(&fx);
    let causes: Vec<_> = ended
        .iter()
        .map(|(_, op, why)| (op, why.as_str()))
        .collect();
    assert_eq!(causes, [(&a, "killed"), (&b, "killed")]);
    let events = fx.task_events(&fx.task);
    assert!(ended[1].0 < task_change_to(&events, "cancelled").unwrap().seq);
    for run in [first, second] {
        let end = run.await.unwrap();
        assert!(matches!(end, Err(GuardError::OutcomeUnknown)), "{end:?}");
    }
    assert_replays(&fx.store);
}

/// #83 item 7: a push that starts after `fail_pr` looked for open operations and before H0 step 1
/// is killed and recorded before T36. The failed task then needs its result before a retry.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_push_started_while_giving_up_is_recorded_before_t36() {
    let reached = Arc::new(tokio::sync::Notify::new());
    let open = Arc::new(tokio::sync::Semaphore::new(0));
    let (r, o) = (reached.clone(), open.clone());
    let hold: TestHookFn = Arc::new(move || {
        let (r, o) = (r.clone(), o.clone());
        Box::pin(async move {
            r.notify_one();
            drop(o.acquire().await.unwrap());
        })
    });
    let hooks = TaskTestHooks {
        phase_exit_after_plan: Some(hold),
        ..TaskTestHooks::default()
    };
    let mut fx = PrFx::published_with_agent("give-up-race", with_hooks(hooks)).await;
    failed_operation(&fx, OperationKind::GitPush, fx.push_target(&sha(2))).await;
    fx.approvals = fx.fx.approvals();
    let giving_up = {
        let (svc, task) = (fx.svc().clone(), fx.task.clone());
        tokio::spawn(async move { svc.fail_pr(&task).await })
    };
    tokio::time::timeout(LONG, reached.notified())
        .await
        .expect("the check passed");
    let target = fx.push_target(&sha(3));
    let push = running_operation(&fx, OperationKind::GitPush, target, None).await;
    let op = fx.last_operation();
    assert!(!giving_up.is_finished());
    open.add_permits(1);
    giving_up.await.unwrap().unwrap();

    assert_eq!(fx.state(), TaskState::Failed);
    let end = push.await.unwrap();
    assert!(matches!(end, Err(GuardError::OutcomeUnknown)), "{end:?}");
    let ended = unknown_outcomes(&fx);
    let [(seq, lost, cause)] = &ended[..] else {
        panic!("not one unknown outcome: {ended:?}");
    };
    assert_eq!((lost.as_str(), cause.as_str()), (op.as_str(), "killed"));
    let events = fx.task_events(&fx.task);
    assert!(*seq < task_change_to(&events, "failed").unwrap().seq);

    let refused = fx.svc().retry(&fx.task).await;
    assert!(
        matches!(refused, Err(TaskError::Transition(_))),
        "{refused:?}"
    );
    fx.reconciled(&op, ReconcileFinding::NotApplied);
    fx.svc().retry(&fx.task).await.unwrap();
    fx.wait_task(&fx.task, TaskState::Running).await;
    cancelled(&fx).await;
}

/// While the card of an operation is open the panel stays, with nothing to press.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_keeps_the_phase_while_an_approval_is_open() {
    let fx = PrFx::published("status-card").await;
    let first = status(&fx).await;
    assert_eq!(first.phase.phase, PhaseView::Pr { blockers: None });
    let recorded = RecordedPr {
        number: 12,
        url: "https://github.com/o/r/pull/12".into(),
    };
    assert_eq!(first.pull_request.as_ref(), Some(&recorded));
    assert_eq!(first.pushed_sha, Some(sha(1)));
    assert!(first.open_operations.is_empty());
    assert_eq!(first.ci_watch, CiWatchState::None);

    fx.script(vec![pull(REPO, 12, PrState::Draft, &sha(1))]);
    let draft = blocked(&fx).await;
    let done = EffectOutcome::Succeeded {
        result: json!({ "remote_sha": sha(2) }),
    };
    let push = fx.start(OperationKind::GitPush, fx.push_target(&sha(2)), done);
    fx.wait_task(&fx.task, TaskState::AwaitingApproval).await;
    let wrong_state = |view: &PrCiStatusView| {
        assert_eq!(view.phase.task_state, TaskState::AwaitingApproval);
        assert!(!view.can_give_up);
        let a = &view.phase.actions;
        for action in [&a.publish, &a.repair, &a.accept] {
            assert_eq!(action.reason, Some(ActionReason::WrongState));
        }
    };
    let view = status(&fx).await;
    wrong_state(&view);
    let kept = Some(draft.clone());
    assert_eq!(view.phase.phase, PhaseView::Pr { blockers: kept });
    let waiting = OpenOperation {
        operation_id: fx.last_operation(),
        kind: OperationKind::GitPush,
        state: OperationState::Recorded,
    };
    assert_eq!(view.open_operations, [waiting]);
    fx.decide(UserDecision::Approve).await;
    push.await.unwrap().unwrap();

    fx.script(vec![open_at(&sha(2)), checks(&[("ci", "build", "pass")])]);
    assert_eq!(gate(&fx).await.unwrap(), Ok(()));
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Success).await;
    let green = status(&fx).await;
    let build = CiCheckView {
        name: "ci / build".into(),
        state: CheckState::Passed,
        exit_code: None,
        url: Some(CHECK_LINK.into()),
    };
    let in_ci = PhaseView::Ci {
        status: CiStatus::Success,
        checks: vec![build],
    };
    assert_eq!(green.phase.phase, in_ci);
    assert!(green.phase.actions.accept.available);
    let json = serde_json::to_value(&green).unwrap();
    assert_eq!(json["task_state"], "ci");
    assert_eq!(json["phase"]["kind"], "ci");
    assert_eq!(json["ci_watch"], "polling");
    assert_eq!(json["pull_request"]["number"], 12);

    let done = EffectOutcome::Succeeded { result: json!({}) };
    let comment = fx.start(OperationKind::PrComment, comment_target(), done);
    fx.wait_task(&fx.task, TaskState::AwaitingApproval).await;
    let view = status(&fx).await;
    wrong_state(&view);
    assert_eq!(view.phase.phase, in_ci);
    assert_eq!(view.ci_watch, CiWatchState::Polling);
    let before = head_seq(&fx);
    let refused = fx.svc().accept_ci(&fx.task).await;
    assert!(
        matches!(refused, Err(TaskError::Transition(_))),
        "{refused:?}"
    );
    assert_eq!(head_seq(&fx), before, "the card is still open");
    fx.decide(UserDecision::Approve).await;
    comment.await.unwrap().unwrap();
    assert_replays(&fx.store);
}

#[test]
fn status_after_restart_names_the_pull_request_and_open_operations() {
    migrate_own_db();
    let rt = runtime();
    let (mut fx, lost) = rt.block_on(async {
        let fx = PrFx::published("status-restart").await;
        let lost = fx.push_unknown(&sha(2)).await;
        (fx, lost)
    });
    fx.fx.crash(rt);
    let rt = runtime();
    rt.block_on(async {
        fx.fx.restart(TaskTestHooks::default());
        assert_eq!(fx.state(), TaskState::Interrupted);
        let view = status(&fx).await;
        assert_eq!(view.phase.phase, PhaseView::Outside);
        assert_eq!(view.pull_request.map(|pr| pr.number), Some(12));
        assert_eq!(view.pushed_sha, Some(sha(1)));
        let unknown = OpenOperation {
            operation_id: lost,
            kind: OperationKind::GitPush,
            state: OperationState::OutcomeUnknown,
        };
        assert_eq!(view.open_operations, [unknown]);
        assert!(!view.can_give_up);
    });
}

/// Of two checks at once the one that ends last found a draft, but the other already moved the task
/// to `ci`: what it found does not count any more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_gate_leaves_no_blockers_in_ci() {
    let fx = PrFx::published("gate-late").await;
    let draft = pull(REPO, 12, PrState::Draft, &sha(1));
    fx.script(vec![times(1, held(draft, ANSWER)), open_at(&sha(1))]);
    let late = spawn_gate(&fx);
    fx.wait_gh_calls(1).await;
    assert_eq!(gate(&fx).await.unwrap(), Ok(()));
    fx.let_through(ANSWER);
    let found = Err(vec![PublishBlocker::PrIsDraft]);
    assert_eq!(late.await.unwrap().unwrap(), found);
    assert_eq!(fx.state(), TaskState::Ci);
    assert_eq!(kept_blockers(&fx).await, None);
}

/// The next stay in `ci` began (by events alone) and no tick replaced the watch yet: its green
/// answer was about the commit before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_does_not_show_the_watch_of_an_earlier_stay() {
    let fx = PrFx::published("status-stale").await;
    let rules = vec![open_at(&sha(1)), checks(&[("ci", "build", "pass")])];
    let fx = enter_ci(fx, TaskTestHooks::default(), rules).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Success).await;
    fx.sent_back_to_pr();
    fx.push_succeeds(&sha(2)).await;
    fx.move_to(TaskState::Pr, TaskState::Ci, TaskTrigger::PrPublished);
    let old = (CiWatchState::Polling, Some(CiStatus::Success));
    assert_eq!(fx.svc().ci_watch(&fx.task), old);

    let view = status(&fx).await;
    assert_eq!(view.ci_watch, CiWatchState::None);
    let unread = PhaseView::Ci {
        status: CiStatus::NoChecks,
        checks: vec![],
    };
    assert_eq!(view.phase.phase, unread);
    assert_eq!(view.pushed_sha, Some(sha(2)));
}

/// The link of a check is that of its run in this stay, not of the run before the pause.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_links_the_checks_of_this_stay() {
    let fx = PrFx::published("status-links").await;
    let green = checks(&[("ci", "build", "pass")]);
    let fx = enter_ci(fx, TaskTestHooks::default(), vec![open_at(&sha(1)), green]).await;
    wait_watch(&fx, CiWatchState::Polling, CiStatus::Success).await;
    fx.svc().pause(&fx.task).await.unwrap();
    let link = "https://github.com/o/r/actions/runs/8";
    let mut again = checks(&[("ci", "build", "pass")]);
    let rows = again["stdout"].as_str().unwrap().replace(CHECK_LINK, link);
    again["stdout"] = json!(rows);
    fx.script(vec![open_at(&sha(1)), again]);
    resumed_into_ci(&fx).await;
    wait_until("the new stay", || ci_rows(&fx).len() == 2).await;

    let PhaseView::Ci { checks, .. } = status(&fx).await.phase.phase else {
        panic!("not in ci")
    };
    let urls: Vec<_> = checks.iter().map(|c| c.url.as_deref()).collect();
    assert_eq!(urls, [Some(link)]);
}

// ---- the publish gate and reconciled operations -------------------------------------------------

/// Neither the push nor the pull request ever reported success: both were looked up afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_passes_with_reconciled_operations() {
    let fx = PrFx::new("gate-reconciled").await;
    let push = fx.push_unknown(&sha(1)).await;
    fx.reconciled(&push, ReconcileFinding::Applied);
    let target = json!({ "description": "create PR", "ref": fx.branch, "base": "main" });
    let create = fx.unknown(OperationKind::PrCreate, target).await;
    let url = "https://github.com/o/r/pull/12";
    fx.reconciled_with(&create, ReconcileFinding::Applied, url);

    let view = status(&fx).await;
    assert_eq!(view.pull_request.map(|pr| pr.url), Some(url.into()));
    assert_eq!(view.pushed_sha, Some(sha(1)));
    fx.script(vec![open_at(&sha(1))]);
    assert_eq!(gate(&fx).await.unwrap(), Ok(()));
    assert_eq!(fx.gh_paths()[0], PULL_12);
    assert_eq!(fx.state(), TaskState::Ci);
    assert_replays(&fx.store);
}

/// T34 would be refused by the store too, as an error; the gate names the operation instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_names_an_operation_lost_while_it_read() {
    let fx = PrFx::published("gate-lost").await;
    fx.script(vec![held(open_at(&sha(1)), ANSWER)]);
    let reading = spawn_gate(&fx);
    fx.wait_gh_calls(1).await;
    let lost = fx.unknown(OperationKind::PrComment, comment_target()).await;
    let before = head_seq(&fx);
    fx.let_through(ANSWER);

    let found = vec![PublishBlocker::UnreconciledOperation {
        operation_id: lost.as_str().to_owned(),
    }];
    assert_eq!(reading.await.unwrap().unwrap(), Err(found.clone()));
    assert_eq!(head_seq(&fx), before);
    assert!(t34s(&fx).is_empty());
    assert_eq!(kept_blockers(&fx).await, Some(found));
}
