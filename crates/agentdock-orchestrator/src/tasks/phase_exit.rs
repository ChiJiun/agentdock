//! Every task end (P8-3 §5 P8-3a step 8): P4-3 §5A row H0, in its order. This module only
//! names the calls; the events, their order and the session outcomes are P4-3's.

use std::collections::BTreeSet;
use std::sync::Arc;

use agentdock_core::payload::common::{Failure, Interruption};
use agentdock_core::payload::task::{AcceptanceAck, TaskStateChangedPayload};
use agentdock_core::{
    ActorKind, InterruptionReason, SessionOutcome, TaskId, TaskState, TaskTrigger,
};
use agentdock_store::{TaskRow, Tx};

use super::store_sink::end_ci_checks;
use super::{
    blocking, change, lock, phase_left, run_tx, transition_with_rules, PhaseExit, TaskError,
    TaskFailureCode, TaskGuard, TaskService,
};
use crate::acceptance::{AcceptanceError, AcceptanceService};
use crate::approvals::CancelActor;
use crate::DispatchRefusal;

/// The task transition H0 step 3 writes for `exit` in the task's current state, its actor and
/// the session outcome of row H8. `Err` before anything was done when the state has no such
/// transition.
fn plan(
    tx: &Tx<'_>,
    row: &TaskRow,
    exit: &PhaseExit,
) -> Result<(TaskStateChangedPayload, ActorKind, SessionOutcome), TaskError> {
    use TaskState as S;
    let refuse = || {
        TaskError::Transition(format!(
            "{exit:?} is not possible while the task is {}",
            row.state.as_str()
        ))
    };
    let interrupted = |reason: InterruptionReason,
                       refusal: Option<DispatchRefusal>|
     -> Result<TaskStateChangedPayload, TaskError> {
        let phase = phase_left(tx, row)?.ok_or_else(refuse)?;
        let mut p = change(row.state, S::Interrupted, TaskTrigger::Interruption);
        p.interruption = Some(Interruption {
            reason,
            phase,
            detail: refusal.map(|r| r.code().to_owned()),
            retry_hint: None,
            auto_resume_armed: false,
            summary_id: None,
            open_operation_ids: None,
        });
        Ok(p)
    };
    let (mut payload, actor, outcome) = match exit {
        PhaseExit::Cancel => {
            if !matches!(
                row.state,
                S::Queued
                    | S::Preparing
                    | S::Running
                    | S::AwaitingApproval
                    | S::Verifying
                    | S::Review
                    | S::Pr
                    | S::Ci
                    | S::Interrupted
            ) {
                return Err(refuse());
            }
            (
                change(row.state, S::Cancelled, TaskTrigger::UserCancel),
                ActorKind::User,
                SessionOutcome::Cancelled,
            )
        }
        PhaseExit::Pause => {
            let actor = if row.state == S::Preparing {
                ActorKind::Orchestrator
            } else {
                ActorKind::User
            };
            (
                interrupted(InterruptionReason::UserPaused, None)?,
                actor,
                SessionOutcome::Abandoned,
            )
        }
        PhaseExit::SafetyPause {
            reason, refusal, ..
        } => (
            interrupted(*reason, *refusal)?,
            ActorKind::Orchestrator,
            SessionOutcome::Abandoned,
        ),
        PhaseExit::Fail { failure: f, .. } => {
            let trigger = match row.state {
                S::Preparing => TaskTrigger::PreparationFailed,
                S::Running => TaskTrigger::UnrecoverableError,
                S::Verifying | S::Review | S::Ci => TaskTrigger::RepairLimitReached,
                S::Pr => TaskTrigger::OperationFailed,
                _ => return Err(refuse()),
            };
            let mut p = change(row.state, S::Failed, trigger);
            p.failure = Some(f.failure.clone());
            (p, ActorKind::Orchestrator, SessionOutcome::Failed)
        }
        PhaseExit::Complete => {
            if row.state != S::Ci {
                return Err(refuse());
            }
            (
                change(S::Ci, S::Completed, TaskTrigger::CiPassedAccepted),
                ActorKind::User,
                SessionOutcome::Succeeded,
            )
        }
        PhaseExit::AcceptWithoutPr(ack) => {
            if row.state != S::Review {
                return Err(refuse());
            }
            let mut p = change(S::Review, S::Completed, TaskTrigger::AcceptedWithoutPr);
            p.acceptance_ack = ack.clone();
            (p, ActorKind::User, SessionOutcome::Succeeded)
        }
        PhaseExit::Abandon => {
            if row.state != S::Interrupted {
                return Err(refuse());
            }
            let mut p = change(S::Interrupted, S::Failed, TaskTrigger::Abandoned);
            p.failure = Some(abandoned());
            (p, ActorKind::User, SessionOutcome::Abandoned)
        }
    };
    // Leaving `awaiting_approval` names the approval it waited for (transition table).
    if let (S::AwaitingApproval, Some((approval, _))) = (row.state, &row.awaiting) {
        payload.approval_id = Some(approval.clone());
    }
    Ok((payload, actor, outcome))
}

/// The acknowledgement T28 / T29 carries when the user acknowledged `wanted`: `Err(UnverifiedItems)`
/// unless `wanted` equals, as a set, the unverified items of the checklist as `tx` sees it;
/// `Some` exactly when that set is not empty (P2-8c).
pub(super) fn acknowledgement(
    tx: &Tx<'_>,
    task: &TaskId,
    wanted: &BTreeSet<String>,
) -> Result<Option<AcceptanceAck>, TaskError> {
    let current = AcceptanceService::unverified_in(tx, task).map_err(|e| match e {
        AcceptanceError::Store(e) => TaskError::Store(e),
        _ => TaskError::NotFound,
    })?;
    if current.iter().collect::<BTreeSet<_>>() != wanted.iter().collect::<BTreeSet<_>>() {
        return Err(TaskError::UnverifiedItems { ids: current });
    }
    Ok((!current.is_empty()).then_some(AcceptanceAck {
        unverified_item_ids: current,
    }))
}

fn abandoned() -> Failure {
    Failure {
        code: TaskFailureCode::AbandonedByUser.as_str().to_owned(),
        message: None,
    }
}

impl TaskService {
    /// Takes the task lock and runs [`TaskService::phase_exit_locked`]. Never called by a holder
    /// of the lock.
    pub(crate) async fn phase_exit(&self, task: &TaskId, exit: PhaseExit) -> Result<(), TaskError> {
        let guard = self.lock_task(task).await;
        self.phase_exit_locked(&guard, task, exit).await
    }

    /// T29 (P8-3c): the user ends a `review` task without a PR. Under the task lock, before
    /// anything is aborted, cancelled or written, `acknowledged_ids` must equal the current
    /// unverified acceptance items as a set (else `UnverifiedItems`); H0 step 3 checks it again
    /// in the transaction that appends T29, because P6-3's item commands do not take the lock.
    pub async fn accept_without_pr(
        &self,
        task: &TaskId,
        acknowledged_ids: &[String],
    ) -> Result<(), TaskError> {
        let guard = self.lock_task(task).await;
        let wanted: BTreeSet<String> = acknowledged_ids.iter().cloned().collect();
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        let this = self.clone();
        let ack = blocking(move || {
            run_tx(&store, |tx| {
                let row = tx.task(&id)?.ok_or(TaskError::NotFound)?;
                if row.state != TaskState::Review {
                    return Err(TaskError::Transition(format!(
                        "task is {}, accepting without a PR needs review",
                        row.state.as_str()
                    )));
                }
                // State, then reviewer, then acknowledgement (P8-3b step 5).
                if let Some(close_failed) = this.reviewer_status_in(tx, &id)? {
                    return Err(TaskError::ReviewerRunning { close_failed });
                }
                acknowledgement(tx, &id, &wanted)
            })
        })
        .await?;
        self.phase_exit_locked(&guard, task, PhaseExit::AcceptWithoutPr(ack))
            .await
    }

    /// P4-3 §5A row H0 under the task lock:
    /// 0. An exit decided by a preparation (`launch: Some`) that is no longer the task's current
    ///    one, and a `SafetyPause` for a task no longer in `expected`, leave the task alone.
    /// 1. Flip the in-flight launch's abort; abort started operations (`Uninterruptible` before
    ///    anything is written).
    /// 2. Cancel the task's open approvals (`by` = the actor of step 3's transition).
    /// 3. The task transition (T29 first re-checks its acknowledgement in the same transaction),
    ///    after the end of the CI checks that are still running.
    /// 4. Close the task's sessions with row H8's outcome (errors are logged, the transition
    ///    stays).
    pub(crate) async fn phase_exit_locked(
        &self,
        guard: &TaskGuard,
        task: &TaskId,
        exit: PhaseExit,
    ) -> Result<(), TaskError> {
        debug_assert_eq!(&guard.task, task);
        let launch = match &exit {
            PhaseExit::Fail { launch, .. } | PhaseExit::SafetyPause { launch, .. } => *launch,
            PhaseExit::Cancel
            | PhaseExit::Pause
            | PhaseExit::Complete
            | PhaseExit::AcceptWithoutPr(_)
            | PhaseExit::Abandon => None,
        };
        if launch.is_some_and(|generation| !self.is_current_launch(guard, generation)) {
            return Ok(());
        }
        let store = Arc::clone(&self.inner.deps.store);
        let (id, planned) = (task.clone(), exit.clone());
        let decided = blocking(move || {
            run_tx(&store, |tx| {
                let row = tx.task(&id)?.ok_or(TaskError::NotFound)?;
                if let PhaseExit::SafetyPause { expected, .. } = &planned {
                    if row.state != *expected {
                        return Ok(None);
                    }
                }
                plan(tx, &row, &planned).map(Some)
            })
        })
        .await?;
        let Some((payload, actor, outcome)) = decided else {
            return Ok(());
        };
        if let Some(hook) = &self.inner.hooks.phase_exit_after_plan {
            hook().await;
        }

        if let Some((_, abort)) = lock(&self.inner.launch_aborts).get(task) {
            abort.send_replace(true);
        }
        self.cancel_check_run(task);
        let approvals = &self.inner.deps.approvals;
        approvals.abort_started_operations_for_task(task).await?;

        let by = if actor == ActorKind::User {
            CancelActor::User
        } else {
            CancelActor::Orchestrator
        };
        approvals.cancel_open_for_task(task, by).await?;

        let acknowledged = match &exit {
            PhaseExit::AcceptWithoutPr(ack) => Some(
                ack.iter()
                    .flat_map(|a| a.unverified_item_ids.iter().cloned())
                    .collect::<BTreeSet<String>>(),
            ),
            _ => None,
        };
        let rules = match exit {
            PhaseExit::Fail { failure, .. } => failure.rules,
            _ => vec![],
        };
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        blocking(move || {
            run_tx(&store, |tx| {
                if let Some(wanted) = &acknowledged {
                    acknowledgement(tx, &id, wanted)?;
                }
                end_ci_checks(tx, &store, &id)?;
                transition_with_rules(tx, &store, &id, payload, (actor, None), rules)
            })
        })
        .await?;

        self.close_open_sessions(task, outcome).await;
        // After the sessions (a reviewer included) were closed: the round ends with the task's
        // exit, whichever generation it belongs to (P8-3b L10).
        self.end_review_round(guard);
        self.kick();
        Ok(())
    }
}
