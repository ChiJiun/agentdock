//! The ways out of `review` (P8-3b steps 3 and 5): a blocking verdict sends the task back (T27)
//! or stops the repair loop (T31); the user proceeds to a PR (T28), sends the task back (T27) or
//! asks for a new reviewer.
//!
//! An AI `mergeable` verdict is never an approval: it only allows the user's
//! [`TaskService::review_proceed_to_pr`], which is the one writer of T28. Every command here
//! takes the task lock, and refuses while a reviewer of the task is open.

use std::collections::BTreeSet;
use std::sync::Arc;

use agentdock_core::payload::session::ReviewVerdict;
use agentdock_core::redact::Redactor;
use agentdock_core::{ActorKind, SessionId, TaskId, TaskState, TaskTrigger};
use agentdock_store::{TaskRow, Tx};

use super::phase_exit::acknowledgement;
use super::prompts::review_section;
use super::repair::{last_change_seq, round_history, stop_message, undelivered_round, RoundEvent};
use super::review_events::write_note;
use super::review_view::{in_current_review, latest_verdict, verdict_before, RecordedVerdict};
use super::scheduler::known_secrets;
use super::stop::{stop_reason, Round};
use super::{
    blocking, change, run_tx, transition, valid_text, PhaseExit, TaskError, TaskFailureCode,
    TaskGuard, TaskService,
};
use crate::publish::{commit_pushed, tested_checkpoint};

/// T27 or T38 is written: what the implementation session is told, once the task lock is released.
pub(super) struct SendBack {
    /// The `seq` of the T27 or T38.
    pub(super) round: i64,
    pub(super) body: String,
}

/// T27, always by the orchestrator (the transition table's only actor), also on the user's
/// command. Returns its `seq`.
fn write_send_back(
    tx: &mut Tx<'_>,
    store: &agentdock_store::Store,
    task: &TaskId,
) -> Result<i64, TaskError> {
    let p = change(
        TaskState::Review,
        TaskState::Running,
        TaskTrigger::ReviewBlockingFindings,
    );
    transition(tx, store, task, p, ActorKind::Orchestrator, None)?;
    last_change_seq(tx, task)
}

/// The task's latest coding session, read in the caller's transaction.
pub(super) fn coding_session(tx: &Tx<'_>, task: &TaskId) -> Result<Option<SessionId>, TaskError> {
    let id: Option<String> = tx
        .sql()
        .query_row(
            "SELECT (SELECT session_id FROM sessions WHERE task_id = ?1 \
             AND role IN ('primary', 'repair') ORDER BY rowid DESC LIMIT 1)",
            [task.as_str()],
            |r| r.get(0),
        )
        .map_err(|e| TaskError::Store(agentdock_store::Error::Sqlite(e)))?;
    Ok(id.and_then(|id| SessionId::parse(&id).ok()))
}

/// The user's note of the T27 or T38 `round` ([`write_note`]), from the stay it ended.
pub(super) fn stored_note(
    tx: &Tx<'_>,
    task: &TaskId,
    round: &RoundEvent,
) -> Result<Option<String>, TaskError> {
    tx.sql()
        .query_row(
            "SELECT (SELECT json_extract(envelope_json, '$.payload.content.text') FROM events \
             WHERE task_id = ?1 AND type = 'session.summary_recorded' \
             AND json_extract(envelope_json, '$.payload.source') = 'user_written' \
             AND json_extract(envelope_json, '$.payload.purpose') = 'handoff' \
             AND seq > CAST(?2 AS INTEGER) AND seq < CAST(?3 AS INTEGER) \
             ORDER BY seq DESC LIMIT 1)",
            [
                task.as_str(),
                &round.window_start.to_string(),
                &round.seq.to_string(),
            ],
            |r| r.get(0),
        )
        .map_err(|e| TaskError::Store(agentdock_store::Error::Sqlite(e)))
}

/// What the T27 `round` hands over, read back from the store: the user's note as it was stored
/// ([`write_note`], redacted) and the findings of the verdict of that stay in `review`; the
/// suggestions only with a note, as the two writers of T27 below send them. `None`: neither is
/// stored.
pub(super) fn stored_send_back(
    tx: &Tx<'_>,
    task: &TaskId,
    round: &RoundEvent,
) -> Result<Option<String>, TaskError> {
    let note = stored_note(tx, task, round)?;
    let (blocking, mut suggestions) = verdict_before(tx, task, round.seq)?
        .filter(|v| v.seq > round.window_start)
        .and_then(|v| v.findings)
        .map_or_else(Default::default, |f| (f.blocking, f.suggestions));
    if note.is_none() {
        suggestions.clear();
        if blocking.is_empty() {
            return Ok(None);
        }
    }
    Ok(Some(review_section(
        note.as_deref(),
        &blocking,
        &suggestions,
    )))
}

impl TaskService {
    /// The common gate of the review commands, under the task lock: the task is in `review`,
    /// then no reviewer of it is open.
    pub(super) fn review_gate(
        &self,
        tx: &Tx<'_>,
        task: &TaskId,
        action: &str,
    ) -> Result<TaskRow, TaskError> {
        let row = tx.task(task)?.ok_or(TaskError::NotFound)?;
        if row.state != TaskState::Review {
            return Err(TaskError::Transition(format!(
                "task is {}, {action} needs review",
                row.state.as_str()
            )));
        }
        if let Some(close_failed) = self.reviewer_status_in(tx, task)? {
            return Err(TaskError::ReviewerRunning { close_failed });
        }
        Ok(row)
    }

    /// The worktree is clean and at the commit the checks tested, else
    /// `WorktreeChangedAfterChecks` (or `WorktreeNotReady` on another branch).
    async fn require_tested_worktree(
        &self,
        row: &TaskRow,
        tested: Option<String>,
    ) -> Result<(), TaskError> {
        let project = (self.inner.deps.projects)(&row.project_id)?;
        let head = self.head(&project, row).await?;
        let same = tested.is_some_and(|t| t.eq_ignore_ascii_case(&head.sha));
        if head.dirty || !same {
            return Err(TaskError::WorktreeChangedAfterChecks);
        }
        Ok(())
    }

    /// T28 (user): `review → pr`. In this order, each refusal writing nothing: the gate above;
    /// the latest round's verdict is `mergeable`, of this stay in `review` and about the tested
    /// commit (else `NoMergeableVerdict`); the worktree still is that commit, with no change (else
    /// `WorktreeChangedAfterChecks`); this task did not push that commit before (else
    /// `CommitAlreadyPushed`); `acknowledged_ids` equal the unverified acceptance items as a set
    /// (else `UnverifiedItems`). The last two are read in the transaction that appends T28.
    pub async fn review_proceed_to_pr(
        &self,
        task: &TaskId,
        acknowledged_ids: &[String],
    ) -> Result<(), TaskError> {
        let guard = self.lock_task(task).await;
        let wanted: BTreeSet<String> = acknowledged_ids.iter().cloned().collect();
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        let this = self.clone();
        let (row, tested) = blocking(move || {
            run_tx(&store, |tx| {
                let row = this.review_gate(tx, &id, "proceeding to a PR")?;
                let verdict = latest_verdict(tx, &id)?
                    .filter(|v| v.payload.verdict == ReviewVerdict::Mergeable)
                    .ok_or(TaskError::NoMergeableVerdict)?;
                if !this.verdict_is_current(tx, &row, &verdict)? {
                    return Err(TaskError::NoMergeableVerdict);
                }
                Ok((row, verdict.payload.head_sha))
            })
        })
        .await?;
        self.require_tested_worktree(&row, Some(tested.as_str().to_owned()))
            .await?;
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        blocking(move || {
            run_tx(&store, |tx| {
                if commit_pushed(tx, &id, &tested)? {
                    return Err(TaskError::CommitAlreadyPushed);
                }
                let mut p = change(TaskState::Review, TaskState::Pr, TaskTrigger::ReviewPassed);
                p.acceptance_ack = acknowledgement(tx, &id, &wanted)?;
                transition(tx, &store, &id, p, ActorKind::User, None)
            })
        })
        .await?;
        self.clear_review_failure(&guard);
        drop(guard);
        self.kick();
        Ok(())
    }

    /// The app's redactor plus the known secrets of the task's adapter.
    pub(super) async fn task_redactor(&self, task: &TaskId) -> Result<Redactor, TaskError> {
        let secrets = self
            .adapter_of(task)
            .await?
            .and_then(|id| (self.inner.deps.adapters)(&id))
            .map(|adapter| known_secrets(&adapter))
            .unwrap_or_default();
        Ok(self.inner.deps.redactor.with_extra_known_secrets(&secrets))
    }

    /// T27 on the user's command: back to `running` with `note` and, when the latest verdict is
    /// of this stay in `review`, its findings (suggestions too: the user decided to send them).
    /// Never refused by the repair limit, which only stops rounds nobody asked for; the round
    /// counts for later ones. The prompt (and a relaunch, when the session is gone) runs in the
    /// background after the lock is released. The note is stored with the T27, so that the next
    /// resume or Retry hands it over when that prompt was never sent ([`stored_send_back`]).
    pub async fn review_send_back(&self, task: &TaskId, note: &str) -> Result<(), TaskError> {
        if !valid_text(note) {
            return Err(TaskError::BadObjective);
        }
        let guard = self.lock_task(task).await;
        let (store, id, this) = (
            Arc::clone(&self.inner.deps.store),
            task.clone(),
            self.clone(),
        );
        let note = note.to_owned();
        let redactor = self.task_redactor(task).await?;
        let back = blocking(move || {
            run_tx(&store, |tx| {
                let row = this.review_gate(tx, &id, "sending the task back")?;
                let findings = match latest_verdict(tx, &id)? {
                    Some(v) if in_current_review(tx, &row, &v)? => v.findings,
                    _ => None,
                };
                let body = review_section(
                    Some(&note),
                    findings.as_ref().map_or(&[][..], |f| &f.blocking),
                    findings.as_ref().map_or(&[][..], |f| &f.suggestions),
                );
                match coding_session(tx, &id)? {
                    Some(session) => {
                        let ids = (&row.project_id, &id, &session);
                        write_note(tx, &store, ids, &redactor, &note)?;
                    }
                    // Without a coding session there was nothing to review: not reachable, and
                    // no reason to keep the user in `review`.
                    None => tracing::error!(task_id = %id.as_str(), "send-back note not stored: no coding session"),
                }
                let round = write_send_back(tx, &store, &id)?;
                Ok(SendBack { round, body })
            })
        })
        .await?;
        self.clear_review_failure(&guard);
        drop(guard);
        self.kick();
        let (this, task) = (self.clone(), task.clone());
        tokio::spawn(async move { this.deliver_send_back(&task, back).await });
        Ok(())
    }

    /// A new round with a fresh reviewer and a new nonce, about the tested commit: refused when
    /// the worktree is no longer that commit, because the verdict would name a commit the
    /// reviewer did not see.
    pub async fn review_rerun(&self, task: &TaskId) -> Result<(), TaskError> {
        let guard = self.lock_task(task).await;
        let (store, id, this) = (
            Arc::clone(&self.inner.deps.store),
            task.clone(),
            self.clone(),
        );
        let (row, tested) = blocking(move || {
            run_tx(&store, |tx| {
                let row = this.review_gate(tx, &id, "a new review")?;
                Ok((row, tested_checkpoint(tx, &id)?.and_then(|(sha, _)| sha)))
            })
        })
        .await?;
        self.require_tested_worktree(&row, tested).await?;
        let prep = self
            .start_review_locked(&guard, task)
            .await
            .ok_or_else(|| TaskError::Transition("no tested commit is recorded".into()))?;
        drop(guard);
        self.spawn_reviewer(task.clone(), prep);
        Ok(())
    }

    /// Step 3 for a recorded `blocking` verdict, under the lock that recorded it: the round
    /// history plus this round goes to `stop_reason`; a stop is T31 through `phase_exit_locked`,
    /// otherwise T27, whose prompt the caller delivers after it released the lock. `None`: the
    /// task did not go back.
    pub(super) async fn after_blocking_verdict(
        &self,
        guard: &TaskGuard,
        task: &TaskId,
    ) -> Result<Option<SendBack>, TaskError> {
        let max = self.inner.settings.max_repair_rounds;
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        let decided = blocking(move || {
            run_tx(&store, |tx| {
                let Some(RecordedVerdict {
                    findings: Some(verdict),
                    ..
                }) = latest_verdict(tx, &id)?
                else {
                    return Err(TaskError::Session(crate::OrchestratorError::Internal(
                        "the recorded verdict has no findings".into(),
                    )));
                };
                let failing: BTreeSet<String> = verdict
                    .blocking
                    .iter()
                    .map(|f| f.category.clone())
                    .collect();
                let mut history = round_history(tx, &id)?;
                // Findings that never reached the agent cannot have been ignored by it: such a
                // round is no "same categories twice", but it still counts towards `max`.
                if undelivered_round(tx, &id)?.is_some() {
                    if let Some(last) = history.last_mut() {
                        last.failing.clear();
                    }
                }
                history.push(Round {
                    phase: TaskState::Review,
                    failing: failing.clone(),
                });
                if let Some(reason) = stop_reason(&history, max) {
                    let what = "the reviewer reported the same finding categories";
                    return Ok(Err(stop_message(reason, max, what, &failing)));
                }
                let body = review_section(None, &verdict.blocking, &[]);
                let round = write_send_back(tx, &store, &id)?;
                Ok(Ok(SendBack { round, body }))
            })
        })
        .await?;
        match decided {
            Ok(back) => Ok(Some(back)),
            Err(message) => {
                let exit = PhaseExit::Fail {
                    failure: self.failure(TaskFailureCode::RepairLimit, &message),
                    launch: None,
                };
                self.phase_exit_locked(guard, task, exit).await?;
                Ok(None)
            }
        }
    }

    /// Hands the text of a T27 or T38 to the implementation session, relaunched when it is gone. Never under
    /// the task lock.
    pub(super) async fn deliver_send_back(&self, task: &TaskId, back: SendBack) {
        if let Err(e) = self
            .send_to_implementation(task, TaskState::Running, back.round, &back.body)
            .await
        {
            tracing::warn!(task_id = %task.as_str(), error = %e, "the send-back did not reach the implementation session");
        }
    }
}
