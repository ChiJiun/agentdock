//! P8-4 §6 store-level tests of the `ci` phase. The task reaches `ci` by replaying the contract
//! fixtures (each prefix ends at the state the test names), so no `gh` or git process runs.
//! Every store is replayed into a fresh one at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use agentdock_core::payload::check::CheckFinishState;
use agentdock_core::payload::common::{
    AcpPermissionContext, AcpPermissionOption, AcpPermissionOptionKind,
};
use agentdock_core::payload::ApprovalRequestedPayload;
use agentdock_core::{
    acp_permission_fingerprint, ActorKind, ApprovalId, ApprovalReturnState, ApprovalScope,
    ApprovalSource, AuthorityId, CheckId, CheckState, EventBody, EventEnvelope, PolicyClass,
    ProjectId, Redaction, SessionState, SessionTrigger, TaskId, TaskState, TaskTrigger, Timestamp,
};
use agentdock_integrations::github::read::{CiBucket, CiCheck, CiSnapshot, CiVerdict};
use agentdock_orchestrator::tasks::{
    accept_event, accept_refusal, batch_for_ci_integration, ci_round, diff_ci_checks,
    execute_batch, known_ci_checks, project_phase, ActionReason, AppendBatch, AppendExecution,
    CiDecision, CiEventPlan, CiFlowState, CiIntegrationOutcome, CiObservation, CiStatus,
    EventAppendContext, KnownCheck, PhaseInputs, PhaseOutcome, StayReason, StoreSink,
};
use agentdock_store::{OpenOptions, Store};
use common::{all_events, append_to, assert_replays, session_change, task_change, TempDir};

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
