//! The ways out of `ci` that go on with the task (P8-4): CI failed and the task goes back to the
//! agent (T38), or the repair loop stops (T42); or the user sends it back (T38).
//!
//! A poll only says when to look. Whether the task goes back is decided from the store, in the
//! transaction that writes T38: the poll read GitHub without the task lock, and one that had
//! nothing new to record did not even look at the task's state.

use std::collections::BTreeSet;
use std::sync::Arc;

use agentdock_core::redact::Redactor;
use agentdock_core::{ActorKind, TaskId, TaskState, TaskTrigger};
use agentdock_store::{Store, Tx};

use super::prompts::ci_section;
use super::repair::{
    failed_ci_checks, last_change_seq, round_history, stop_message, undelivered_round, RoundEvent,
};
use super::review_events::write_note;
use super::review_exits::{coding_session, stored_note, SendBack};
use super::stop::{stop_reason, Round};
use super::store_sink::{ci_round, end_ci_checks};
use super::{
    blocking, change, run_tx, transition, valid_text, PhaseExit, TaskError, TaskFailureCode,
    TaskService,
};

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

impl TaskService {
    /// After a poll that wants a repair, in the stay in `ci` that began at `round`: T38, or T42
    /// when the repair loop stops. Does nothing when that stay is over or no failed check of it is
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
                    return Ok(None);
                }
                let failed = failed_ci_checks(tx, &id, round, i64::MAX)?;
                if failed.is_empty() {
                    return Ok(None);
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
                    return Ok(Some(Err(stop_message(reason, max, what, &failing))));
                }
                let body = ci_section(&redactor, None, &failed);
                let round = write_send_back(tx, &store, &id)?;
                Ok(Some(Ok(SendBack { round, body })))
            })
        })
        .await?;
        match decided {
            None => {}
            Some(Ok(back)) => {
                drop(guard);
                self.deliver_in_background(task, back);
            }
            Some(Err(message)) => {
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
