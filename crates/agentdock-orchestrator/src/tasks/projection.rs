//! P8 read-only PR/CI phase projection for the Tauri/UI contract.
//!
//! The projection is derived in Rust from durable evidence (the task row and
//! its CI-origin checks) plus, once the watcher exists, a live [`CiStatus`]
//! observation and the publish gate's blockers. The UI renders this view and
//! never decides availability itself: `actions` is computed here, and the
//! accept command re-derives the same view before appending anything.
//!
//! Durable derivation mirrors the store's `ci_checks` fact: only CI checks
//! started after `entered_ci_seq` count (the current CI round, as in
//! `projector/facts.rs`), so a stale failure from an earlier repair round
//! cannot block the current round. Within the round: no CI checks is
//! `NoChecks` (negative evidence, never a pass), any running check is
//! `Pending`, any non-passed finished check is `Failure`, and `Success`
//! needs at least one CI check with every CI check passed. `HeadChanged`
//! and `Unavailable` are live-only observations; they arrive through
//! `live_status` and override the durable derivation. `accept` needs both to
//! be `Success`: a live success never hides a run that failed in this round.

use agentdock_core::payload::TaskStateChangedPayload;
use agentdock_core::{
    Actor, ActorKind, ApprovalReturnState, CheckOrigin, CheckState, EventBody, EventEnvelope,
    TaskState, TaskTrigger,
};
use agentdock_store::{CheckRow, NewEvent};

use super::ci_phase::CiStatus;
use super::event_append::EventAppendContext;
use super::pr_phase::PublishBlocker;

/// Inputs of one projection. `live_status` and `publish_blockers` are `None`
/// until the watcher / PR read that produces them is wired; `None` blockers
/// mean "gate not evaluated", never "gate passed".
pub struct PhaseInputs<'a> {
    pub task_state: TaskState,
    /// Where an `awaiting_approval` task returns to: one that comes back to `pr` or `ci` is shown
    /// there, with no action available.
    pub return_state: Option<ApprovalReturnState>,
    /// Every check of the task; current-round CI-origin checks are
    /// selected inside.
    pub checks: &'a [CheckRow],
    /// Seq at which the task entered its current CI round; CI checks
    /// started at or before it belong to earlier rounds. `None` counts
    /// from the beginning, mirroring the store fact.
    pub entered_ci_seq: Option<u64>,
    pub live_status: Option<&'a CiStatus>,
    pub publish_blockers: Option<&'a [PublishBlocker]>,
}

/// What `pr_ci_phase` returns (with `task_id` / `head_seq` added by the
/// command). Serialized exactly as the shared IPC fixture checks it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PrCiPhaseView {
    pub task_state: TaskState,
    pub phase: PhaseView,
    pub actions: PhaseActions,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PhaseView {
    /// The task is not in the PR/CI part of the workflow.
    Outside,
    /// `blockers: null` means the publish gate has not been evaluated.
    Pr {
        blockers: Option<Vec<PublishBlocker>>,
    },
    Ci {
        status: CiStatus,
        checks: Vec<CiCheckView>,
    },
    Completed,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CiCheckView {
    pub name: String,
    pub state: CheckState,
    pub exit_code: Option<i64>,
    /// GitHub's page of the run. [`CheckRow`] does not carry it: the command that returns the
    /// view fills it in.
    pub url: Option<String>,
}

/// Rust-computed action availability. Only `accept` is a user action;
/// `publish` and `repair` are backend-driven transitions shown for status,
/// so the UI must not offer them as buttons.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PhaseActions {
    pub publish: ActionView,
    pub repair: ActionView,
    pub accept: ActionView,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ActionView {
    pub actor: ActionActor,
    pub available: bool,
    /// Why the action is unavailable; `null` when available.
    pub reason: Option<ActionReason>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionActor {
    User,
    Integration,
    Orchestrator,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionReason {
    WrongState,
    PublishBlocked,
    NotEvaluated,
    CiPending,
    CiFailed,
    NoChecks,
    HeadChanged,
    CiUnavailable,
    /// CI is green now, but a check run of this stay in `ci` did not pass.
    EarlierFailure,
}

/// Derives the phase view. Pure: same inputs, same view.
pub fn project_phase(inputs: &PhaseInputs<'_>) -> PrCiPhaseView {
    let since = inputs.entered_ci_seq.unwrap_or(0);
    let ci_checks: Vec<&CheckRow> = inputs
        .checks
        .iter()
        .filter(|c| c.origin == CheckOrigin::Ci && c.started_seq > since)
        .collect();
    let durable = durable_status(&ci_checks);
    let status = inputs.live_status.unwrap_or(&durable).clone();

    let phase = match shown_state(inputs.task_state, inputs.return_state) {
        TaskState::Pr => PhaseView::Pr {
            blockers: inputs.publish_blockers.map(<[PublishBlocker]>::to_vec),
        },
        TaskState::Ci => PhaseView::Ci {
            status: status.clone(),
            checks: ci_checks
                .iter()
                .map(|c| CiCheckView {
                    name: c.name.clone(),
                    state: c.state,
                    exit_code: c.exit_code,
                    url: None,
                })
                .collect(),
        },
        TaskState::Completed => PhaseView::Completed,
        _ => PhaseView::Outside,
    };

    let actions = PhaseActions {
        publish: publish_action(inputs),
        repair: repair_action(inputs.task_state, &status),
        accept: accept_action(inputs.task_state, &durable, inputs.live_status),
    };
    PrCiPhaseView {
        task_state: inputs.task_state,
        phase,
        actions,
    }
}

/// The state whose phase is shown: an approval requested in `pr` or `ci` (T40) is a detour of it.
pub(super) fn shown_state(
    task_state: TaskState,
    return_state: Option<ApprovalReturnState>,
) -> TaskState {
    match (task_state, return_state) {
        (TaskState::AwaitingApproval, Some(ApprovalReturnState::Pr)) => TaskState::Pr,
        (TaskState::AwaitingApproval, Some(ApprovalReturnState::Ci)) => TaskState::Ci,
        (state, _) => state,
    }
}

/// The accept guard shared by the view and the accept command: `None` means
/// the user may accept now.
pub fn accept_refusal(view: &PrCiPhaseView) -> Option<ActionReason> {
    if view.actions.accept.available {
        None
    } else {
        view.actions.accept.reason
    }
}

/// The T39 `task.state_changed` event for a user accept. The caller appends
/// it through `Store::transact`; the store re-validates the transition
/// against durable facts, so this event alone cannot complete a task whose
/// CI evidence does not pass.
pub fn accept_event(ctx: &EventAppendContext) -> NewEvent {
    let body = EventBody::TaskStateChanged(TaskStateChangedPayload {
        from: TaskState::Ci,
        to: TaskState::Completed,
        trigger: TaskTrigger::CiPassedAccepted,
        resume_phase: None,
        return_state: None,
        approval_id: None,
        interruption: None,
        failure: None,
        checkpoint_id: None,
        acceptance_ack: None,
    });
    NewEvent {
        envelope: EventEnvelope::new_live(
            ctx.authority.clone(),
            Some(ctx.project_id.clone()),
            Some(ctx.task_id.clone()),
            None,
            Actor {
                kind: ActorKind::User,
                id: None,
            },
            &body,
            ctx.redaction.clone(),
            ctx.now,
            ctx.now,
        ),
    }
}

fn durable_status(ci_checks: &[&CheckRow]) -> CiStatus {
    if ci_checks.is_empty() {
        return CiStatus::NoChecks;
    }
    if ci_checks.iter().any(|c| c.state == CheckState::Running) {
        return CiStatus::Pending;
    }
    let failed: Vec<String> = ci_checks
        .iter()
        .filter(|c| c.state != CheckState::Passed)
        .map(|c| c.name.clone())
        .collect();
    if failed.is_empty() {
        CiStatus::Success
    } else {
        CiStatus::Failure { failed }
    }
}

fn publish_action(inputs: &PhaseInputs<'_>) -> ActionView {
    let (available, reason) = if inputs.task_state != TaskState::Pr {
        (false, Some(ActionReason::WrongState))
    } else {
        match inputs.publish_blockers {
            None => (false, Some(ActionReason::NotEvaluated)),
            Some([]) => (true, None),
            Some(_) => (false, Some(ActionReason::PublishBlocked)),
        }
    };
    ActionView {
        actor: ActionActor::Integration,
        available,
        reason,
    }
}

fn repair_action(state: TaskState, status: &CiStatus) -> ActionView {
    let (available, reason) = if state != TaskState::Ci {
        (false, Some(ActionReason::WrongState))
    } else {
        match status {
            CiStatus::Failure { .. } => (true, None),
            CiStatus::Success => (false, Some(ActionReason::WrongState)),
            other => (false, Some(status_reason(other))),
        }
    };
    ActionView {
        actor: ActionActor::Orchestrator,
        available,
        reason,
    }
}

/// Both must be green: `ci_checks_passed` counts every recorded run of this stay in `ci`, so the
/// store refuses T39 after a failed run even when GitHub's rerun passed.
fn accept_action(state: TaskState, durable: &CiStatus, live: Option<&CiStatus>) -> ActionView {
    let reason = if state != TaskState::Ci {
        Some(ActionReason::WrongState)
    } else {
        match (durable, live) {
            (CiStatus::Success, None | Some(CiStatus::Success)) => None,
            (CiStatus::Failure { .. }, Some(CiStatus::Success)) => {
                Some(ActionReason::EarlierFailure)
            }
            (status, None | Some(CiStatus::Success)) | (_, Some(status)) => {
                Some(status_reason(status))
            }
        }
    };
    ActionView {
        actor: ActionActor::User,
        available: reason.is_none(),
        reason,
    }
}

pub(super) fn status_reason(status: &CiStatus) -> ActionReason {
    match status {
        CiStatus::Pending => ActionReason::CiPending,
        CiStatus::Success => ActionReason::WrongState,
        CiStatus::Failure { .. } => ActionReason::CiFailed,
        CiStatus::NoChecks => ActionReason::NoChecks,
        CiStatus::HeadChanged { .. } => ActionReason::HeadChanged,
        CiStatus::Unavailable { .. } => ActionReason::CiUnavailable,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agentdock_core::{CheckId, TaskId};

    fn check(name: &str, origin: CheckOrigin, state: CheckState) -> CheckRow {
        check_at(name, origin, state, 1)
    }

    fn check_at(name: &str, origin: CheckOrigin, state: CheckState, started_seq: u64) -> CheckRow {
        CheckRow {
            id: CheckId::generate(),
            task_id: TaskId::generate(),
            name: name.to_owned(),
            origin,
            state,
            exit_code: None,
            started_seq,
        }
    }

    fn view(state: TaskState, checks: &[CheckRow]) -> PrCiPhaseView {
        project_phase(&PhaseInputs {
            task_state: state,
            return_state: None,
            checks,
            live_status: None,
            publish_blockers: None,
            entered_ci_seq: None,
        })
    }

    #[test]
    fn outside_and_completed_have_no_actions() {
        for state in [TaskState::Running, TaskState::Review] {
            let v = view(state, &[]);
            assert_eq!(v.phase, PhaseView::Outside);
            assert_eq!(accept_refusal(&v), Some(ActionReason::WrongState));
        }
        let v = view(TaskState::Completed, &[]);
        assert_eq!(v.phase, PhaseView::Completed);
        assert!(!v.actions.accept.available);
    }

    #[test]
    fn pr_phase_reports_unevaluated_gate() {
        let v = view(TaskState::Pr, &[]);
        assert_eq!(v.phase, PhaseView::Pr { blockers: None });
        assert_eq!(v.actions.publish.reason, Some(ActionReason::NotEvaluated));
        assert!(!v.actions.publish.available);
    }

    #[test]
    fn pr_phase_publish_availability_follows_blockers() {
        let blocked = project_phase(&PhaseInputs {
            task_state: TaskState::Pr,
            return_state: None,
            checks: &[],
            live_status: None,
            publish_blockers: Some(&[PublishBlocker::NoPr]),
            entered_ci_seq: None,
        });
        assert_eq!(
            blocked.actions.publish.reason,
            Some(ActionReason::PublishBlocked)
        );
        let ready = project_phase(&PhaseInputs {
            task_state: TaskState::Pr,
            return_state: None,
            checks: &[],
            live_status: None,
            publish_blockers: Some(&[]),
            entered_ci_seq: None,
        });
        assert!(ready.actions.publish.available);
        assert_eq!(ready.actions.publish.actor, ActionActor::Integration);
    }

    #[test]
    fn ci_without_checks_is_no_checks_not_success() {
        let local = [check("unit", CheckOrigin::Local, CheckState::Passed)];
        let v = view(TaskState::Ci, &local);
        assert_eq!(
            v.phase,
            PhaseView::Ci {
                status: CiStatus::NoChecks,
                checks: vec![]
            }
        );
        assert_eq!(accept_refusal(&v), Some(ActionReason::NoChecks));
    }

    #[test]
    fn ci_failure_enables_repair_not_accept() {
        let checks = [
            check("build", CheckOrigin::Ci, CheckState::Passed),
            check("test", CheckOrigin::Ci, CheckState::Failed),
        ];
        let v = view(TaskState::Ci, &checks);
        assert_eq!(
            v.phase,
            PhaseView::Ci {
                status: CiStatus::Failure {
                    failed: vec!["test".to_owned()]
                },
                checks: vec![
                    CiCheckView {
                        name: "build".to_owned(),
                        state: CheckState::Passed,
                        exit_code: None,
                        url: None,
                    },
                    CiCheckView {
                        name: "test".to_owned(),
                        state: CheckState::Failed,
                        exit_code: None,
                        url: None,
                    },
                ]
            }
        );
        assert!(v.actions.repair.available);
        assert_eq!(v.actions.repair.actor, ActionActor::Orchestrator);
        assert_eq!(accept_refusal(&v), Some(ActionReason::CiFailed));
    }

    #[test]
    fn ci_pending_and_success_gate_accept() {
        let pending = [check("test", CheckOrigin::Ci, CheckState::Running)];
        let v = view(TaskState::Ci, &pending);
        assert_eq!(accept_refusal(&v), Some(ActionReason::CiPending));

        let passed = [check("test", CheckOrigin::Ci, CheckState::Passed)];
        let v = view(TaskState::Ci, &passed);
        assert!(v.actions.accept.available);
        assert_eq!(v.actions.accept.actor, ActionActor::User);
        assert_eq!(accept_refusal(&v), None);
        assert!(!v.actions.repair.available);
    }

    #[test]
    fn stale_round_one_failure_does_not_block_round_two_accept() {
        let checks = [
            check_at("test", CheckOrigin::Ci, CheckState::Failed, 3),
            check_at("test", CheckOrigin::Ci, CheckState::Passed, 9),
        ];
        let v = project_phase(&PhaseInputs {
            task_state: TaskState::Ci,
            return_state: None,
            checks: &checks,
            live_status: None,
            publish_blockers: None,
            entered_ci_seq: Some(5),
        });
        assert_eq!(
            v.phase,
            PhaseView::Ci {
                status: CiStatus::Success,
                checks: vec![CiCheckView {
                    name: "test".to_owned(),
                    state: CheckState::Passed,
                    exit_code: None,
                    url: None,
                }]
            }
        );
        assert!(v.actions.accept.available);
        assert_eq!(accept_refusal(&v), None);
    }

    #[test]
    fn live_head_changed_overrides_durable_success() {
        let passed = [check("test", CheckOrigin::Ci, CheckState::Passed)];
        let live = CiStatus::HeadChanged {
            expected: "a".repeat(40),
            found: "b".repeat(40),
        };
        let v = project_phase(&PhaseInputs {
            task_state: TaskState::Ci,
            return_state: None,
            checks: &passed,
            live_status: Some(&live),
            publish_blockers: None,
            entered_ci_seq: None,
        });
        assert_eq!(accept_refusal(&v), Some(ActionReason::HeadChanged));
        assert!(!v.actions.repair.available);
    }

    /// `ci_checks_passed` counts every run of this stay in `ci`: after a rerun on GitHub the live
    /// status is green, and the store still refuses T39.
    #[test]
    fn accept_needs_every_recorded_run() {
        let live_view = |checks: &[CheckRow], live: &CiStatus| {
            project_phase(&PhaseInputs {
                task_state: TaskState::Ci,
                return_state: None,
                checks,
                live_status: Some(live),
                publish_blockers: None,
                entered_ci_seq: None,
            })
        };
        let rerun = [
            check_at("ci / test", CheckOrigin::Ci, CheckState::Failed, 3),
            check_at("ci / test", CheckOrigin::Ci, CheckState::Passed, 9),
        ];
        let v = live_view(&rerun, &CiStatus::Success);
        assert!(!v.actions.accept.available);
        assert_eq!(accept_refusal(&v), Some(ActionReason::EarlierFailure));
        assert_eq!(
            serde_json::to_value(v.actions.accept.reason).unwrap(),
            "earlier_failure"
        );

        // GitHub is green, the store does not have it (all) yet.
        let running = [check("ci / test", CheckOrigin::Ci, CheckState::Running)];
        let v = live_view(&running, &CiStatus::Success);
        assert_eq!(accept_refusal(&v), Some(ActionReason::CiPending));
        let v = live_view(&[], &CiStatus::Success);
        assert_eq!(accept_refusal(&v), Some(ActionReason::NoChecks));

        // Both green, and a live status that is not green wins over a green store.
        let passed = [check("ci / test", CheckOrigin::Ci, CheckState::Passed)];
        assert_eq!(
            accept_refusal(&live_view(&passed, &CiStatus::Success)),
            None
        );
        let v = live_view(&passed, &CiStatus::Pending);
        assert_eq!(accept_refusal(&v), Some(ActionReason::CiPending));
        let v = live_view(
            &rerun,
            &CiStatus::Unavailable {
                consecutive_failures: 1,
            },
        );
        assert_eq!(accept_refusal(&v), Some(ActionReason::CiUnavailable));
    }

    /// An approval asked for in `pr` or `ci` keeps the phase, and nothing can be pressed.
    #[test]
    fn an_approval_detour_keeps_the_phase() {
        let passed = [check("test", CheckOrigin::Ci, CheckState::Passed)];
        let awaiting = |return_state| {
            project_phase(&PhaseInputs {
                task_state: TaskState::AwaitingApproval,
                return_state,
                checks: &passed,
                live_status: Some(&CiStatus::Success),
                publish_blockers: Some(&[]),
                entered_ci_seq: None,
            })
        };
        let pr = awaiting(Some(ApprovalReturnState::Pr));
        let blockers = Some(vec![]);
        assert_eq!(pr.phase, PhaseView::Pr { blockers });
        let ci = awaiting(Some(ApprovalReturnState::Ci));
        assert!(matches!(&ci.phase, PhaseView::Ci { checks, .. } if checks.len() == 1));
        let running = awaiting(Some(ApprovalReturnState::Running));
        for view in [&running, &awaiting(None)] {
            assert_eq!(view.phase, PhaseView::Outside);
        }
        for view in [&pr, &ci, &running] {
            assert_eq!(view.task_state, TaskState::AwaitingApproval);
            for action in [&view.actions.publish, &view.actions.repair] {
                assert_eq!(action.reason, Some(ActionReason::WrongState));
            }
            assert_eq!(accept_refusal(view), Some(ActionReason::WrongState));
        }
    }

    #[test]
    fn view_serializes_with_snake_case_kinds() {
        let passed = [check("test", CheckOrigin::Ci, CheckState::Passed)];
        let v = view(TaskState::Ci, &passed);
        let json = serde_json::to_value(&v).unwrap();
        assert_eq!(json["task_state"], "ci");
        assert_eq!(json["phase"]["kind"], "ci");
        assert_eq!(json["phase"]["status"]["kind"], "success");
        assert_eq!(json["phase"]["checks"][0]["state"], "passed");
        assert_eq!(json["actions"]["accept"]["actor"], "user");
        assert_eq!(json["actions"]["accept"]["available"], true);
        assert_eq!(json["actions"]["accept"]["reason"], serde_json::Value::Null);
    }
}
