//! P8-4 §6 store-level tests of the `ci` phase. The task reaches `ci` by replaying the contract
//! fixtures (each prefix ends at the state the test names), so no `gh` or git process runs.
//! Every store is replayed into a fresh one at the end.
//!
//! The publish gate (`pr → ci`) runs in a `TaskService` over `common/pr_fx.rs`: a task taken to
//! `pr` by events, and P7-3's fake `gh` (no real `gh`, no network, no token).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use agentdock_core::payload::check::CheckFinishState;
use agentdock_core::payload::common::{
    AcpPermissionContext, AcpPermissionOption, AcpPermissionOptionKind,
};
use agentdock_core::payload::operation::ReconcileFinding;
use agentdock_core::payload::ApprovalRequestedPayload;
use agentdock_core::{
    acp_permission_fingerprint, ActorKind, ApprovalId, ApprovalReturnState, ApprovalScope,
    ApprovalSource, AuthorityId, CheckId, CheckState, EventBody, EventEnvelope, OperationKind,
    PolicyClass, ProjectId, Redaction, SessionState, SessionTrigger, TaskId, TaskState,
    TaskTrigger, Timestamp,
};
use agentdock_integrations::github::read::{CiBucket, CiCheck, CiSnapshot, CiVerdict, PrState};
use agentdock_orchestrator::tasks::{
    accept_event, accept_refusal, batch_for_ci_integration, ci_round, diff_ci_checks,
    execute_batch, known_ci_checks, project_phase, ActionReason, AppendBatch, AppendExecution,
    CiDecision, CiEventPlan, CiFlowState, CiIntegrationOutcome, CiObservation, CiStatus,
    EventAppendContext, KnownCheck, PhaseInputs, PhaseOutcome, PublishBlocker, StayReason,
    StoreSink,
};
use agentdock_orchestrator::{EffectOutcome, TaskError, TaskTestHooks, UserDecision};
use agentdock_store::{OpenOptions, Store};
use common::pr_fx::{held, pull, sha, PrFx, REPO};
use common::task_fx::{git_ok, is_task_change, task_changes, tc, Fx as TaskFx};
use common::{all_events, append_to, assert_replays, session_change, task_change, TempDir};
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
        let store = Store::open(OpenOptions {
            path: dir.path().join("事件 store.db"),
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
        for env in self.rest.by_ref().take(lines) {
            self.store.replay_fixture_event(env).unwrap();
        }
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
    let mut flow = CiFlowState::with_known(SHA, known);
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
    assert_eq!(fx.gh_paths(), ["repos/o/r/pulls/34"]);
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
