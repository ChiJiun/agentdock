use agentdock_core::payload::common::Failure;
use agentdock_core::transitions::{ChecksSincePhase, TaskFacts};
use agentdock_core::{TaskState, Timestamp};
use agentdock_integrations::github::read::{
    CiBucket, CiCheck, CiSnapshot, CiVerdict, PrRef, PrState,
};
use agentdock_integrations::github::GitHubRepo;
use agentdock_orchestrator::tasks::{
    publish_gate, CiDecision, CiFlowState, CiStatus, PhaseError, PhaseOutcome, PrCiFlow,
    PublishBlocker, PublishEvidence, PublishOutcome, StayReason,
};

const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn repo() -> GitHubRepo {
    GitHubRepo {
        owner: "acme".into(),
        name: "widget".into(),
    }
}

fn pr(head_sha: &str) -> PrRef {
    PrRef {
        number: 7,
        url: "https://github.com/acme/widget/pull/7".into(),
        state: PrState::Open,
        head_sha: head_sha.into(),
        head_ref: "agentdock/task-1".into(),
        base_ref: "main".into(),
        author: "chi".into(),
    }
}

fn check(bucket: CiBucket) -> CiCheck {
    CiCheck {
        name: "build".into(),
        workflow: Some("ci".into()),
        bucket,
        link: Some("https://github.com/acme/widget/actions/runs/1".into()),
    }
}

fn snapshot(head_sha: &str, bucket: CiBucket, verdict: CiVerdict) -> CiSnapshot {
    CiSnapshot {
        head_sha: head_sha.into(),
        checks: vec![check(bucket)],
        verdict,
    }
}

#[test]
fn gate_passes_then_ci_success_is_acceptable() {
    let evidence = PublishEvidence {
        task_repo: repo(),
        pushed_expected_sha: Some(SHA_A.into()),
        pr: Some(pr(SHA_A)),
        unreconciled_operation_ids: Vec::new(),
        github_unavailable: false,
    };
    assert_eq!(publish_gate(&evidence), Ok(()));

    let mut flow = CiFlowState::new(SHA_A);
    let pending = flow.observe_snapshot(&snapshot(SHA_A, CiBucket::Pending, CiVerdict::Pending));
    assert_eq!(pending.status, CiStatus::Pending);
    assert!(!pending.accept_allowed());

    let success = flow.observe_snapshot(&snapshot(SHA_A, CiBucket::Pass, CiVerdict::Success));
    assert_eq!(success.status, CiStatus::Success);
    assert!(success.accept_allowed());
}

#[test]
fn gate_blocks_head_mismatch_before_ci() {
    let evidence = PublishEvidence {
        task_repo: repo(),
        pushed_expected_sha: Some(SHA_A.into()),
        pr: Some(pr(SHA_B)),
        unreconciled_operation_ids: Vec::new(),
        github_unavailable: false,
    };
    assert_eq!(
        publish_gate(&evidence),
        Err(vec![PublishBlocker::PrHeadMismatch {
            expected: SHA_A.into(),
            found: SHA_B.into(),
        }])
    );
}

#[test]
fn no_checks_cannot_complete() {
    let mut flow = CiFlowState::new(SHA_A);
    let obs = flow.observe_snapshot(&CiSnapshot {
        head_sha: SHA_A.into(),
        checks: Vec::new(),
        verdict: CiVerdict::NoChecks,
    });
    assert_eq!(obs.status, CiStatus::NoChecks);
    assert!(!obs.accept_allowed());
    assert!(obs.plans.is_empty());
}

#[test]
fn head_changed_outside_stops_polling() {
    let mut flow = CiFlowState::new(SHA_A);
    let obs = flow.observe_snapshot(&snapshot(SHA_B, CiBucket::Pass, CiVerdict::Success));
    assert_eq!(
        obs.status,
        CiStatus::HeadChanged {
            expected: SHA_A.into(),
            found: SHA_B.into(),
        }
    );
    assert!(obs.plans.is_empty());
    assert!(flow.is_stopped());
}

#[test]
fn ci_failure_sends_back_once_per_head() {
    let mut flow = CiFlowState::new(SHA_A);
    let snap = snapshot(SHA_A, CiBucket::Fail, CiVerdict::Failure);
    let first = flow.observe_snapshot(&snap);
    assert!(matches!(first.decision, CiDecision::Repair { .. }));
    let second = flow.observe_snapshot(&snap);
    assert_eq!(second.decision, CiDecision::AlreadyRepairedForHead);
}

#[test]
fn stale_ci_from_previous_round_is_not_accepted() {
    let mut new_round = CiFlowState::new(SHA_B);
    let stale = new_round.observe_snapshot(&snapshot(SHA_A, CiBucket::Pass, CiVerdict::Success));
    assert_eq!(
        stale.status,
        CiStatus::HeadChanged {
            expected: SHA_B.into(),
            found: SHA_A.into(),
        }
    );
    assert!(!stale.accept_allowed());
}

fn now() -> Timestamp {
    Timestamp::parse("2026-12-06T00:00:00.000Z").unwrap()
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

fn publish_evidence(head_sha: &str) -> PublishEvidence {
    PublishEvidence {
        task_repo: repo(),
        pushed_expected_sha: Some(SHA_A.into()),
        pr: Some(pr(head_sha)),
        unreconciled_operation_ids: Vec::new(),
        github_unavailable: false,
    }
}

#[test]
fn integrated_publish_then_ci_success_then_accept_routes_through_phase_exit() {
    let mut flow = PrCiFlow::new(SHA_A, 3);
    let published = flow
        .publish(TaskState::Pr, &publish_evidence(SHA_A), &facts(), now())
        .unwrap();
    let PublishOutcome::Transition(plan) = published else {
        panic!("expected publish transition, got {published:?}");
    };
    assert_eq!(plan.rule_id, "T34");
    assert_eq!(plan.to, TaskState::Ci);

    let pending = flow
        .observe_ci(
            TaskState::Ci,
            &snapshot(SHA_A, CiBucket::Pending, CiVerdict::Pending),
            &facts(),
            now(),
        )
        .unwrap();
    assert_eq!(
        pending.phase,
        PhaseOutcome::Stay {
            reason: StayReason::CiPending
        }
    );

    let success = flow
        .observe_ci(
            TaskState::Ci,
            &snapshot(SHA_A, CiBucket::Pass, CiVerdict::Success),
            &facts(),
            now(),
        )
        .unwrap();
    assert_eq!(
        success.phase,
        PhaseOutcome::Stay {
            reason: StayReason::CiSuccessAwaitingUser
        }
    );
    let accepted = flow
        .accept(TaskState::Ci, &success.observation, &facts(), now())
        .unwrap();
    assert_eq!(accepted.rule_id, "T39");
    assert_eq!(accepted.to, TaskState::Completed);
}

#[test]
fn integrated_publish_blocker_stays_in_pr_phase() {
    let flow = PrCiFlow::new(SHA_A, 3);
    let outcome = flow
        .publish(TaskState::Pr, &publish_evidence(SHA_B), &facts(), now())
        .unwrap();
    assert_eq!(
        outcome,
        PublishOutcome::Blocked(vec![PublishBlocker::PrHeadMismatch {
            expected: SHA_A.into(),
            found: SHA_B.into(),
        }])
    );
}

#[test]
fn integrated_ci_failure_repairs_once_then_repair_limit_fails() {
    let mut flow = PrCiFlow::new(SHA_A, 3);
    let first = flow
        .observe_ci(
            TaskState::Ci,
            &snapshot(SHA_A, CiBucket::Fail, CiVerdict::Failure),
            &facts(),
            now(),
        )
        .unwrap();
    let PhaseOutcome::Transition(repair) = first.phase else {
        panic!("expected repair transition");
    };
    assert_eq!(repair.rule_id, "T38");
    assert_eq!(repair.to, TaskState::Running);

    let duplicate = flow
        .observe_ci(
            TaskState::Ci,
            &snapshot(SHA_A, CiBucket::Fail, CiVerdict::Failure),
            &facts(),
            now(),
        )
        .unwrap();
    assert_eq!(
        duplicate.phase,
        PhaseOutcome::Stay {
            reason: StayReason::AlreadyRepairedForHead
        }
    );

    flow.begin_round(SHA_B);
    let limited = flow
        .observe_ci(
            TaskState::Ci,
            &snapshot(SHA_B, CiBucket::Fail, CiVerdict::Failure),
            &facts(),
            now(),
        )
        .unwrap();
    let PhaseOutcome::Transition(failed) = limited.phase else {
        panic!("expected repair-limit transition");
    };
    assert_eq!(failed.rule_id, "T42");
    assert_eq!(failed.to, TaskState::Failed);
}

#[test]
fn integrated_no_checks_and_head_change_cannot_accept() {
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
    assert_eq!(
        flow.accept(TaskState::Ci, &no_checks.observation, &facts(), now()),
        Err(PhaseError::NoChecks)
    );

    let changed = flow
        .observe_ci(
            TaskState::Ci,
            &snapshot(SHA_B, CiBucket::Pass, CiVerdict::Success),
            &facts(),
            now(),
        )
        .unwrap();
    assert!(matches!(changed.phase, PhaseOutcome::Stopped { .. }));
    assert!(matches!(
        flow.accept(TaskState::Ci, &changed.observation, &facts(), now()),
        Err(PhaseError::HeadChanged { .. })
    ));
}

#[test]
fn integrated_retained_success_cannot_accept_after_head_changed_stop() {
    let mut flow = PrCiFlow::new(SHA_A, 3);
    let success = flow
        .observe_ci(
            TaskState::Ci,
            &snapshot(SHA_A, CiBucket::Pass, CiVerdict::Success),
            &facts(),
            now(),
        )
        .unwrap();
    assert!(success.observation.accept_allowed());

    let changed = flow
        .observe_ci(
            TaskState::Ci,
            &snapshot(SHA_B, CiBucket::Pass, CiVerdict::Success),
            &facts(),
            now(),
        )
        .unwrap();
    assert!(matches!(changed.phase, PhaseOutcome::Stopped { .. }));
    assert_eq!(
        flow.accept(TaskState::Ci, &success.observation, &facts(), now()),
        Err(PhaseError::HeadChanged {
            expected: SHA_A.into(),
            found: SHA_B.into(),
        })
    );
}

#[test]
fn integrated_begin_round_after_head_change_allows_new_round_accept() {
    let mut flow = PrCiFlow::new(SHA_A, 3);
    let changed = flow
        .observe_ci(
            TaskState::Ci,
            &snapshot(SHA_B, CiBucket::Pass, CiVerdict::Success),
            &facts(),
            now(),
        )
        .unwrap();
    assert!(matches!(changed.phase, PhaseOutcome::Stopped { .. }));

    flow.begin_round(SHA_B);
    let success = flow
        .observe_ci(
            TaskState::Ci,
            &snapshot(SHA_B, CiBucket::Pass, CiVerdict::Success),
            &facts(),
            now(),
        )
        .unwrap();
    assert_eq!(
        success.phase,
        PhaseOutcome::Stay {
            reason: StayReason::CiSuccessAwaitingUser
        }
    );
    let accepted = flow
        .accept(TaskState::Ci, &success.observation, &facts(), now())
        .unwrap();
    assert_eq!(accepted.rule_id, "T39");
    assert_eq!(accepted.to, TaskState::Completed);
}

#[test]
fn integrated_pr_operation_failure_uses_checked_phase_exit() {
    let flow = PrCiFlow::new(SHA_A, 3);
    let plan = flow
        .fail_operation(
            TaskState::Pr,
            Failure {
                code: "operation_failed".into(),
                message: Some("push failed".into()),
            },
            &facts(),
            now(),
        )
        .unwrap();
    assert_eq!(plan.rule_id, "T36");
    assert_eq!(plan.to, TaskState::Failed);
}
