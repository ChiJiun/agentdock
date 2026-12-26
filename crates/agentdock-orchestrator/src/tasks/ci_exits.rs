//! The ways out of `ci` that go on with the task (P8-4): CI failed and the task goes back to the
//! agent (T38), or the repair loop stops (T42); or the user sends it back (T38). And the ways the
//! user ends a task in `ci` or `pr`: accept a green CI (T39), give up a failed publish (T36).
//!
//! A poll only says when to look. Whether the task goes back is decided from the store, in the
//! transaction that writes T38: the poll read GitHub without the task lock, and one that had
//! nothing new to record did not even look at the task's state.

use std::collections::BTreeSet;
use std::sync::Arc;

use agentdock_core::redact::Redactor;
use agentdock_core::{ActorKind, TaskId, TaskState, TaskTrigger};
use agentdock_store::{Store, TaskRow, Tx};

use super::ci_phase::CiStatus;
use super::ci_watcher::left_ci;
use super::projection::{accept_refusal, project_phase, status_reason, PhaseInputs};
use super::prompts::ci_section;
use super::repair::{
    failed_ci_checks, last_change_seq, round_history, stop_message, undelivered_round, RoundEvent,
};
use super::review_events::write_note;
use super::review_exits::{coding_session, stored_note, SendBack};
use super::stop::{stop_reason, Round};
use super::store_sink::{ci_round, end_ci_checks, known_ci_checks};
use super::{
    blocking, change, run_tx, transition, valid_text, PhaseExit, TaskError, TaskFailureCode,
    TaskService,
};
use crate::publish_pr::publish_basis;

/// T38, always by the orchestrator (the transition table's only actor), also on the user's command.
/// Returns its `seq`.
fn write_send_back(tx: &mut Tx<'_>, store: &Store, task: &TaskId) -> Result<i64, TaskError> {
    end_ci_checks(tx, store, task)?;
    let p = change(TaskState::Ci, TaskState::Running, TaskTrigger::CiFailed);
    transition(tx, store, task, p, ActorKind::Orchestrator, None)?;
    last_change_seq(tx, task)
}

/// What the T38 `round` hands over, read back from the store: the user's note as it was stored
/// ([`write_note`], redacted) and the CI checks that had failed in that stay in `ci`. `None`:
/// neither is stored.
pub(super) fn stored_ci_send_back(
    tx: &Tx<'_>,
    task: &TaskId,
    round: &RoundEvent,
    redactor: &Redactor,
) -> Result<Option<String>, TaskError> {
    let note = stored_note(tx, task, round)?;
    let failed = failed_ci_checks(tx, task, round.window_start, round.seq)?;
    if note.is_none() && failed.is_empty() {
        return Ok(None);
    }
    Ok(Some(ci_section(redactor, note.as_deref(), &failed)))
}

/// Whether the user may give the task up now (T36): it is in `pr`, no operation has an unknown
/// outcome, and the latest push or pull request creation of this PR round failed. A failed
/// task cannot be retried while an operation still waits for "Check result", so that is refused
/// before anything else.
pub(super) fn may_give_up(tx: &Tx<'_>, row: &TaskRow) -> Result<(), TaskError> {
    if row.state != TaskState::Pr {
        return Err(TaskError::Transition(format!(
            "task is {}, giving up a pull request needs pr",
            row.state.as_str()
        )));
    }
    if !publish_basis(tx, &row.id)?.open.is_empty() {
        return Err(TaskError::OperationUnreconciled);
    }
    let latest_failed: bool = tx
        .sql()
        .query_row(
            "SELECT COALESCE((SELECT state = 'failed' FROM operations \
             WHERE task_id = ?1 AND kind IN ('git_push', 'pr_create') \
             AND recorded_seq > (SELECT pr_round_start_seq FROM tasks WHERE task_id = ?1) \
             ORDER BY recorded_seq DESC LIMIT 1), 0)",
            [row.id.as_str()],
            |r| r.get(0),
        )
        .map_err(agentdock_store::Error::Sqlite)?;
    if latest_failed {
        return Ok(());
    }
    Err(TaskError::Transition(
        "the latest push or pull request creation of this round did not fail".into(),
    ))
}

/// What a failed CI leads to ([`TaskService::after_ci_failure`]).
enum AfterFailure {
    /// The stay is over, or a check runs again: a later poll decides.
    Wait,
    NotRecorded,
    SendBack(SendBack),
    Stop(String),
}

impl TaskService {
    /// T39 (actor `user`): completes a task whose CI is green. Reads GitHub once more first: the
    /// store does not have what changed since the last poll, nor a check that went from passed to
    /// cancelled, because only a failure is recorded for a run that already ended. Refused with
    /// nothing written, cancelled or closed when that read is not `Success` (`CiNotAccepted`; also
    /// when GitHub cannot be read) or when a check run recorded in this stay did not pass. The read
    /// itself records checks and can send the task back (T38), like any other poll. Nothing is
    /// merged.
    pub async fn accept_ci(&self, task: &TaskId) -> Result<(), TaskError> {
        let poll = self.poll_ci(task).await?;
        if poll.status != CiStatus::Success {
            return Err(TaskError::CiNotAccepted {
                reason: status_reason(&poll.status),
            });
        }
        let guard = self.lock_task(task).await;
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        // Before `phase_exit_locked`, which cancels approvals before the store can refuse T39.
        blocking(move || {
            run_tx(&store, |tx| {
                if ci_round(tx, &id)? != Some(poll.round) {
                    return Err(left_ci());
                }
                if !publish_basis(tx, &id)?.open.is_empty() {
                    return Err(TaskError::OperationUnreconciled);
                }
                let view = project_phase(&PhaseInputs {
                    task_state: TaskState::Ci,
                    return_state: None,
                    checks: &tx.checks_of(&id)?,
                    entered_ci_seq: u64::try_from(poll.round).ok(),
                    live_status: Some(&poll.status),
                    publish_blockers: None,
                });
                match accept_refusal(&view) {
                    Some(reason) => Err(TaskError::CiNotAccepted { reason }),
                    None => Ok(()),
                }
            })
        })
        .await?;
        self.phase_exit_locked(&guard, task, PhaseExit::Complete)
            .await
    }

    /// T36: the user gives up after a push or a pull request creation failed ([`may_give_up`]).
    /// Never automatic: a failed operation leaves the task in `pr`, where it can be tried again.
    pub async fn fail_pr(&self, task: &TaskId) -> Result<(), TaskError> {
        let guard = self.lock_task(task).await;
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        blocking(move || {
            run_tx(&store, |tx| {
                may_give_up(tx, &tx.task(&id)?.ok_or(TaskError::NotFound)?)
            })
        })
        .await?;
        let message = "The user gave up after a push or pull request creation failed.";
        let exit = PhaseExit::Fail {
            failure: self.failure(TaskFailureCode::OperationFailed, message),
            launch: None,
        };
        self.phase_exit_locked(&guard, task, exit).await
    }

    /// After a poll that wants a repair, in the stay in `ci` that began at `round`: T38, or T42
    /// when the repair loop stops. Does nothing when that stay is over, when one of its checks is
    /// recorded as running (it was started again after the poll) or when no failed check of it is
    /// recorded; the prompt runs in the background. Never under the task lock.
    pub(super) async fn after_ci_failure(
        &self,
        task: &TaskId,
        round: i64,
    ) -> Result<(), TaskError> {
        let guard = self.lock_task(task).await;
        let max = self.inner.settings.max_repair_rounds;
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        let redactor = Arc::clone(&self.inner.deps.redactor);
        let decided = blocking(move || {
            run_tx(&store, |tx| {
                if ci_round(tx, &id)? != Some(round) {
                    return Ok(AfterFailure::Wait);
                }
                if known_ci_checks(tx, &id, round)?
                    .values()
                    .any(|k| !k.finished)
                {
                    return Ok(AfterFailure::Wait);
                }
                let failed = failed_ci_checks(tx, &id, round, i64::MAX)?;
                if failed.is_empty() {
                    return Ok(AfterFailure::NotRecorded);
                }
                let failing: BTreeSet<String> = failed.iter().map(|f| f.name.clone()).collect();
                let mut history = round_history(tx, &id)?;
                // As in `after_blocking_verdict`: what never reached the agent is no repeat.
                if undelivered_round(tx, &id)?.is_some() {
                    if let Some(last) = history.last_mut() {
                        last.failing.clear();
                    }
                }
                history.push(Round {
                    phase: TaskState::Ci,
                    failing: failing.clone(),
                });
                if let Some(reason) = stop_reason(&history, max) {
                    let what = "the same CI checks failed";
                    let message = stop_message(reason, max, what, &failing);
                    return Ok(AfterFailure::Stop(message));
                }
                let body = ci_section(&redactor, None, &failed);
                let round = write_send_back(tx, &store, &id)?;
                Ok(AfterFailure::SendBack(SendBack { round, body }))
            })
        })
        .await?;
        match decided {
            AfterFailure::Wait => {}
            AfterFailure::NotRecorded => {
                tracing::warn!(task_id = %task.as_str(), "CI failed but no failed check is recorded; not sent back");
            }
            AfterFailure::SendBack(back) => {
                drop(guard);
                self.deliver_in_background(task, back);
            }
            AfterFailure::Stop(message) => {
                let exit = PhaseExit::Fail {
                    failure: self.failure(TaskFailureCode::RepairLimit, &message),
                    launch: None,
                };
                self.phase_exit_locked(&guard, task, exit).await?;
            }
        }
        Ok(())
    }

    /// T38 on the user's command, whatever CI says: back to `running` with `note` and the CI
    /// checks that failed in this stay in `ci`. Never refused by the repair limit, which only
    /// stops rounds nobody asked for; the round counts for later ones. The note is stored with the
    /// T38, so that the next resume or Retry hands it over when the prompt was never sent
    /// ([`stored_ci_send_back`]).
    pub async fn ci_send_back(&self, task: &TaskId, note: &str) -> Result<(), TaskError> {
        if !valid_text(note) {
            return Err(TaskError::BadObjective);
        }
        let guard = self.lock_task(task).await;
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        let note = note.to_owned();
        let redactor = self.task_redactor(task).await?;
        let back = blocking(move || {
            run_tx(&store, |tx| {
                let row = tx.task(&id)?.ok_or(TaskError::NotFound)?;
                let Some(stay) = ci_round(tx, &id)? else {
                    return Err(TaskError::Transition(format!(
                        "task is {}, sending the task back needs ci",
                        row.state.as_str()
                    )));
                };
                let failed = failed_ci_checks(tx, &id, stay, i64::MAX)?;
                let body = ci_section(&redactor, Some(&note), &failed);
                match coding_session(tx, &id)? {
                    Some(session) => {
                        let ids = (&row.project_id, &id, &session);
                        write_note(tx, &store, ids, &redactor, &note)?;
                    }
                    // As in `review_send_back`: not reachable, and no reason to keep the user.
                    None => tracing::error!(task_id = %id.as_str(), "send-back note not stored: no coding session"),
                }
                let round = write_send_back(tx, &store, &id)?;
                Ok(SendBack { round, body })
            })
        })
        .await?;
        drop(guard);
        self.deliver_in_background(task, back);
        Ok(())
    }

    fn deliver_in_background(&self, task: &TaskId, back: SendBack) {
        self.kick();
        let (this, task) = (self.clone(), task.clone());
        tokio::spawn(async move { this.deliver_send_back(&task, back).await });
    }
}
