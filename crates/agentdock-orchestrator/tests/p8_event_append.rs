use std::collections::BTreeMap;

use agentdock_core::payload::check::CheckFinishState;
use agentdock_core::transitions::{ChecksSincePhase, TaskFacts};
use agentdock_core::{
    AuthorityId, EventBody, EventEnvelope, ProjectId, Redaction, TaskId, TaskState, Timestamp,
};
use agentdock_integrations::github::read::{CiBucket, CiCheck, CiSnapshot, CiVerdict};
use agentdock_orchestrator::tasks::{
    batch_for_accept_result, batch_for_ci_integration, execute_batch, AdapterError,
    AppendDisposition, AppendExecution, CiDecision, CiEventPlan, CiIntegrationOutcome,
    CiObservation, CiStatus, EventAppendContext, EventAppendSink, NoEventReason, PhaseOutcome,
    PrCiFlow, StayReason,
};
use agentdock_store::NewEvent;

const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn now() -> Timestamp {
    Timestamp::parse("2026-12-06T00:00:00.000Z").unwrap()
}

fn ctx() -> EventAppendContext {
    EventAppendContext {
        authority: AuthorityId::local(),
        project_id: ProjectId::generate(),
        task_id: TaskId::generate(),
        redaction: Redaction {
            policy_version: 1,
            applied_rules: Vec::new(),
        },
        now: now(),
    }
}

fn facts() -> TaskFacts {
    TaskFacts {
        pr_published_this_round: true,
        ci_checks: ChecksSincePhase {
            started: 1,
            all_passed: true,
        },
        ..TaskFacts::default()
    }
}

fn snapshot(head_sha: &str, bucket: CiBucket, verdict: CiVerdict) -> CiSnapshot {
    CiSnapshot {
        head_sha: head_sha.into(),
        checks: vec![CiCheck {
            name: "build".into(),
            workflow: Some("ci".into()),
            bucket,
            link: Some("https://github.com/acme/widget/actions/runs/1".into()),
        }],
        verdict,
    }
}

fn bodies(events: &[NewEvent]) -> Vec<EventBody> {
    events
        .iter()
        .map(|event| event.envelope.body().unwrap())
        .collect()
}

fn task_transitions(events: &[NewEvent]) -> Vec<(TaskState, TaskState)> {
    bodies(events)
        .into_iter()
        .filter_map(|body| match body {
            EventBody::TaskStateChanged(payload) => Some((payload.from, payload.to)),
            _ => None,
        })
        .collect()
}

#[derive(Default)]
struct RefusingSink {
    attempted: usize,
    committed: Vec<EventEnvelope>,
}

impl EventAppendSink for RefusingSink {
    fn append_batch(&mut self, events: Vec<NewEvent>) -> Result<Vec<EventEnvelope>, String> {
        self.attempted = events.len();
        Err("projector refused append".into())
    }
}

#[test]
fn head_changed_produces_no_event() {
    let mut flow = PrCiFlow::new(SHA_A, 3);
    let outcome = flow
        .observe_ci(
            TaskState::Ci,
            &snapshot(SHA_B, CiBucket::Pass, CiVerdict::Success),
            &facts(),
            now(),
        )
        .unwrap();

    let batch = batch_for_ci_integration(&ctx(), &outcome, &BTreeMap::new()).unwrap();

    assert!(batch.events.is_empty());
    assert_eq!(
        batch.disposition,
        AppendDisposition::NoEvent(NoEventReason::HeadChanged)
    );
}

#[test]
fn accept_requires_valid_ci_evidence() {
    let mut flow = PrCiFlow::new(SHA_A, 3);
    let no_checks = flow
        .observe_ci(
            TaskState::Ci,
            &CiSnapshot {
                head_sha: SHA_A.into(),
                checks: Vec::new(),
                verdict: CiVerdict::NoChecks,
            },
            &facts(),
            now(),
        )
        .unwrap();
    let refused = batch_for_accept_result(
        &ctx(),
        flow.accept(TaskState::Ci, &no_checks.observation, &facts(), now()),
    )
    .unwrap();
    assert!(refused.events.is_empty());
    assert_eq!(
        refused.disposition,
        AppendDisposition::NoEvent(NoEventReason::NoChecks)
    );

    let success = flow
        .observe_ci(
            TaskState::Ci,
            &snapshot(SHA_A, CiBucket::Pass, CiVerdict::Success),
            &facts(),
            now(),
        )
        .unwrap();
    let accepted = batch_for_accept_result(
        &ctx(),
        flow.accept(TaskState::Ci, &success.observation, &facts(), now()),
    )
    .unwrap();

    assert_eq!(
        task_transitions(&accepted.events),
        vec![(TaskState::Ci, TaskState::Completed)]
    );
}

#[test]
fn repair_transition_is_emitted_once_per_head() {
    let mut flow = PrCiFlow::new(SHA_A, 3);
    let first = flow
        .observe_ci(
            TaskState::Ci,
            &snapshot(SHA_A, CiBucket::Fail, CiVerdict::Failure),
            &facts(),
            now(),
        )
        .unwrap();
    let first_batch = batch_for_ci_integration(&ctx(), &first, flow.ci().known()).unwrap();
    assert_eq!(
        task_transitions(&first_batch.events),
        vec![(TaskState::Ci, TaskState::Running)]
    );
    assert!(matches!(
        bodies(&first_batch.events).as_slice(),
        [
            EventBody::CheckStarted(_),
            EventBody::CheckFinished(_),
            EventBody::TaskStateChanged(_)
        ]
    ));

    let duplicate = flow
        .observe_ci(
            TaskState::Ci,
            &snapshot(SHA_A, CiBucket::Fail, CiVerdict::Failure),
            &facts(),
            now(),
        )
        .unwrap();
    let duplicate_batch = batch_for_ci_integration(&ctx(), &duplicate, flow.ci().known()).unwrap();

    assert!(duplicate_batch.events.is_empty());
    assert_eq!(
        duplicate_batch.disposition,
        AppendDisposition::NoEvent(NoEventReason::AlreadyRepaired)
    );
}

#[test]
fn refused_append_rolls_back_adapter_bookkeeping() {
    let mut flow = PrCiFlow::new(SHA_A, 3);
    let outcome = flow
        .observe_ci(
            TaskState::Ci,
            &snapshot(SHA_A, CiBucket::Fail, CiVerdict::Failure),
            &facts(),
            now(),
        )
        .unwrap();
    let batch = batch_for_ci_integration(&ctx(), &outcome, flow.ci().known()).unwrap();
    assert_eq!(batch.started_checks.len(), 1);
    assert_eq!(batch.finished_checks.len(), 1);

    let mut sink = RefusingSink::default();
    let execution = execute_batch(batch, &mut sink);

    assert_eq!(sink.attempted, 3);
    assert!(sink.committed.is_empty());
    assert_eq!(
        execution,
        AppendExecution::Refused {
            reason: "projector refused append".into(),
            attempted: 3,
        }
    );
}

#[test]
fn refused_repair_append_can_be_retried_after_rollback() {
    let mut flow = PrCiFlow::new(SHA_A, 3);
    let outcome = flow
        .observe_ci(
            TaskState::Ci,
            &snapshot(SHA_A, CiBucket::Fail, CiVerdict::Failure),
            &facts(),
            now(),
        )
        .unwrap();
    let batch = batch_for_ci_integration(&ctx(), &outcome, flow.ci().known()).unwrap();
    let mut sink = RefusingSink::default();
    assert!(matches!(
        execute_batch(batch, &mut sink),
        AppendExecution::Refused { .. }
    ));

    flow.rollback_repair();
    let retry = flow
        .observe_ci(
            TaskState::Ci,
            &snapshot(SHA_A, CiBucket::Fail, CiVerdict::Failure),
            &facts(),
            now(),
        )
        .unwrap();
    let retry_batch = batch_for_ci_integration(&ctx(), &retry, flow.ci().known()).unwrap();
    assert_eq!(
        task_transitions(&retry_batch.events),
        vec![(TaskState::Ci, TaskState::Running)]
    );
}

#[test]
fn unknown_finish_check_is_refused_before_append() {
    let mut flow = PrCiFlow::new(SHA_A, 3);
    let pending = flow
        .observe_ci(
            TaskState::Ci,
            &snapshot(SHA_A, CiBucket::Pending, CiVerdict::Pending),
            &facts(),
            now(),
        )
        .unwrap();
    let started = batch_for_ci_integration(&ctx(), &pending, flow.ci().known()).unwrap();
    assert_eq!(started.started_checks.len(), 1);

    // Do not record the started check: a finish-only plan has no durable
    // check id at the adapter boundary and must be refused before append.
    let success = CiIntegrationOutcome {
        observation: CiObservation {
            status: CiStatus::Success,
            plans: vec![CiEventPlan::Finish {
                key: "ci\u{1f}build".into(),
                state: CheckFinishState::Passed,
            }],
            decision: CiDecision::None,
        },
        phase: PhaseOutcome::Stay {
            reason: StayReason::CiSuccessAwaitingUser,
        },
    };
    let error = batch_for_ci_integration(&ctx(), &success, flow.ci().known()).unwrap_err();

    assert!(matches!(error, AdapterError::UnknownCheck(_)));
}
