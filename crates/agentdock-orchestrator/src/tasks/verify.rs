//! Implementation done and verify (P8-3 §5 P8-3a steps 6 and 7; sub-PR a2-1).
//!
//! One check run per task at a time: [`CheckRunSlot`] holds the task's entry in `check_runs`
//! from before T13 (or the re-run's start) until the run's result is decided. A run carries the
//! verifying round it started in (`tasks.entered_verifying_seq`); its T23 is written under the
//! task lock only while the task is still `verifying` in that same round, so a run that a pause,
//! cancel or resume overtook never decides for a newer round. Phase exits cancel the run's
//! checks (`cancel_check_run`).

use std::sync::Arc;

use agentdock_core::payload::check::CheckFinishState;
use agentdock_core::payload::task::CheckpointWorktree;
use agentdock_core::payload::TaskCheckpointRecordedPayload;
use agentdock_core::{
    ActorKind, CheckpointId, EventBody, GitSha, SessionState, TaskId, TaskState, TaskTrigger,
};
use agentdock_integrations::git::status::status_counts;
use agentdock_policy::path_scope::{PathIntent, ScopeDecision};
use agentdock_store::{TaskRow, Tx};
use tokio_util::sync::CancellationToken;

use super::scheduler::{open_operations, pending_approvals};
use super::{
    append_task_event, blocking, change, lock, run_tx, transition, ProjectServices, TaskError,
    TaskService,
};
use crate::publish::PublishError;
use crate::OrchestratorError;

/// The task's check run in progress (`Inner::check_runs`).
pub(crate) struct CheckRun {
    generation: u64,
    cancel: CancellationToken,
}

/// The task's entry in `check_runs`; dropping it frees the slot (only its own entry).
pub(crate) struct CheckRunSlot {
    service: TaskService,
    task: TaskId,
    generation: u64,
    cancel: CancellationToken,
}

impl Drop for CheckRunSlot {
    fn drop(&mut self) {
        let mut runs = lock(&self.service.inner.check_runs);
        if runs
            .get(&self.task)
            .is_some_and(|r| r.generation == self.generation)
        {
            runs.remove(&self.task);
        }
    }
}

/// HEAD of the task worktree, its branch and whether it has changes.
struct Head {
    sha: String,
    branch: String,
    dirty: bool,
}

fn not_ready() -> TaskError {
    TaskError::Publish(PublishError::WorktreeNotReady)
}

/// `tasks.entered_verifying_seq`: the round of `verifying` the task is in.
fn verifying_round(tx: &Tx<'_>, task: &TaskId) -> Result<Option<i64>, TaskError> {
    tx.sql()
        .query_row(
            "SELECT entered_verifying_seq FROM tasks WHERE task_id = ?1",
            [task.as_str()],
            |r| r.get(0),
        )
        .map_err(|e| TaskError::Store(agentdock_store::Error::Sqlite(e)))
}

impl TaskService {
    /// T13 (user), §5 step 6: the task is `running` and its implementation session idle. A
    /// worktree with changes is committed first with the user's `commit_message` (none or blank →
    /// `CommitMessageRequired`; never a default message). Then T13 and the `verifying` checkpoint
    /// at the clean HEAD in one transaction, and the checks run in the background.
    pub async fn implementation_done(
        &self,
        task: &TaskId,
        commit_message: Option<&str>,
    ) -> Result<(), TaskError> {
        let guard = self.lock_task(task).await;
        let row = self.row(task).await?;
        if row.state != TaskState::Running {
            return Err(TaskError::Transition(format!(
                "task is {}, implementation done needs running",
                row.state.as_str()
            )));
        }
        let session = match self.current_coding_session(task).await? {
            Some((id, SessionState::Idle)) => id,
            other => {
                let state = other.map_or(SessionState::Closed, |(_, s)| s);
                return Err(TaskError::Session(OrchestratorError::NotIdle(state)));
            }
        };
        let project =
            (self.inner.deps.projects)(&row.project_id).ok_or(TaskError::ProjectUnavailable)?;
        // Before the commit and T13: an invalid `checks.json` would otherwise only show up in the
        // background run, indistinguishable from "no runnable check" (review #191 R1).
        project.checks.validate_config().await?;
        let slot = self.claim_check_run(task)?;
        let mut head = self.head(&project, &row).await?;
        if head.dirty {
            let message = commit_message
                .filter(|m| !m.trim().is_empty())
                .ok_or(TaskError::CommitMessageRequired)?;
            project.publish.commit(task, message).await?;
            head = self.head(&project, &row).await?;
            if head.dirty {
                return Err(TaskError::CommittedStillDirty);
            }
        }
        let sha = GitSha::parse(&head.sha).map_err(|_| not_ready())?;
        if let Some(hook) = &self.inner.hooks.done_before_t13 {
            hook().await;
        }
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        let round = blocking(move || {
            run_tx(&store, |tx| {
                // `prompt` takes the task lock too; this re-read also covers a turn that was
                // submitted by an earlier call whose session write is still in flight.
                match tx.session_info(&session)? {
                    Some(info) if info.state == SessionState::Idle => {}
                    other => {
                        let state = other.map_or(SessionState::Closed, |i| i.state);
                        return Err(TaskError::Session(OrchestratorError::NotIdle(state)));
                    }
                }
                let p = change(
                    TaskState::Running,
                    TaskState::Verifying,
                    TaskTrigger::ImplementationDone,
                );
                transition(tx, &store, &id, p, ActorKind::User, None)?;
                let now = tx.task(&id)?.ok_or(TaskError::NotFound)?;
                let body = EventBody::TaskCheckpointRecorded(TaskCheckpointRecordedPayload {
                    checkpoint_id: CheckpointId::generate(),
                    phase: TaskState::Verifying,
                    through_seq: now.last_seq,
                    worktree: Some(CheckpointWorktree {
                        head_sha: sha.clone(),
                        branch: head.branch.clone(),
                        dirty: false,
                        diff_sha256: None,
                    }),
                    open_operation_ids: open_operations(tx, &id)?,
                    pending_approval_ids: pending_approvals(tx, &id)?,
                });
                let ids = (&now.project_id, &now.id);
                append_task_event(tx, &store, ids, ActorKind::Orchestrator, None, body)?;
                verifying_round(tx, &id)?.ok_or(TaskError::NotFound)
            })
        })
        .await?;
        drop(guard);
        self.spawn_verify(project, slot, round);
        Ok(())
    }

    /// Runs the checks of a `verifying` task again (the Checks tab's "Run checks again", BLOCKED
    /// or after `errored` / `cancelled` checks). `ChecksRunning` while a run of the task is on.
    pub async fn rerun_checks(&self, task: &TaskId) -> Result<(), TaskError> {
        let guard = self.lock_task(task).await;
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        let (row, round) = blocking(move || {
            run_tx(&store, |tx| {
                let row = tx.task(&id)?.ok_or(TaskError::NotFound)?;
                let round = verifying_round(tx, &id)?;
                Ok((row, round))
            })
        })
        .await?;
        let round = round
            .filter(|_| row.state == TaskState::Verifying)
            .ok_or_else(|| {
                TaskError::Transition(format!(
                    "task is {}, checks run only in verifying",
                    row.state.as_str()
                ))
            })?;
        let project =
            (self.inner.deps.projects)(&row.project_id).ok_or(TaskError::ProjectUnavailable)?;
        project.checks.validate_config().await?;
        let slot = self.claim_check_run(task)?;
        drop(guard);
        self.spawn_verify(project, slot, round);
        Ok(())
    }

    /// Cancels the checks of the task's run in progress (the Checks tab's "Cancel"). `false`
    /// when none is running.
    pub fn cancel_checks(&self, task: &TaskId) -> bool {
        self.cancel_check_run(task)
    }

    /// Tests only: whether the task has a check run registered (read-only; unlike
    /// `cancel_checks` it changes nothing).
    #[doc(hidden)]
    #[must_use]
    pub fn is_check_running(&self, task: &TaskId) -> bool {
        lock(&self.inner.check_runs).contains_key(task)
    }

    pub(crate) fn cancel_check_run(&self, task: &TaskId) -> bool {
        lock(&self.inner.check_runs)
            .get(task)
            .map(|r| r.cancel.cancel())
            .is_some()
    }

    fn claim_check_run(&self, task: &TaskId) -> Result<CheckRunSlot, TaskError> {
        let mut runs = lock(&self.inner.check_runs);
        if runs.contains_key(task) {
            return Err(TaskError::ChecksRunning);
        }
        let generation = self
            .inner
            .launch_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let cancel = CancellationToken::new();
        runs.insert(
            task.clone(),
            CheckRun {
                generation,
                cancel: cancel.clone(),
            },
        );
        Ok(CheckRunSlot {
            service: self.clone(),
            task: task.clone(),
            generation,
            cancel,
        })
    }

    async fn head(&self, project: &ProjectServices, row: &TaskRow) -> Result<Head, TaskError> {
        let plan = project.worktrees.plan(&project.repo, &row.id).await?;
        if row.branch.as_deref().is_some_and(|b| b != plan.branch) {
            return Err(not_ready());
        }
        let scope = project
            .worktrees
            .task_scope(&plan)
            .await
            .map_err(|_| not_ready())?;
        let path = plan.path.to_str().ok_or_else(not_ready)?;
        let ScopeDecision::Allow(cwd) = scope.check(path, None, PathIntent::Cwd) else {
            return Err(not_ready());
        };
        let counts = status_counts(&project.git, &cwd)
            .await
            .map_err(|e| TaskError::Worktree(e.into()))?;
        if counts.branch.as_deref() != Some(plan.branch.as_str()) {
            return Err(not_ready());
        }
        Ok(Head {
            sha: counts.head_sha.ok_or_else(not_ready)?,
            branch: plan.branch,
            dirty: counts.staged + counts.unstaged + counts.untracked + counts.conflicted > 0,
        })
    }

    fn spawn_verify(&self, project: Arc<ProjectServices>, slot: CheckRunSlot, round: i64) {
        let this = self.clone();
        tokio::spawn(async move {
            if let Err(e) = this.verify(project, slot, round).await {
                tracing::warn!(error = %e, "verify ended with an error");
            }
        });
    }

    /// §5 step 7 / §1 "Verify": every check of this run passed (at least one) → T23, provided the
    /// worktree is still the commit the `verifying` checkpoint recorded. No runnable check
    /// (BLOCKED), `errored` / `cancelled` only, or a `failed` one (repair is a2-2) → the task
    /// stays `verifying` and nothing is written.
    async fn verify(
        &self,
        project: Arc<ProjectServices>,
        slot: CheckRunSlot,
        round: i64,
    ) -> Result<(), TaskError> {
        // `checks.json` was validated before this run was spawned, so an error here is a change
        // since then (or the worktree / store failing): the task stays `verifying`, the user sees
        // the missing check rows and runs again.
        let results = project
            .checks
            .run_all(&slot.task, false, slot.cancel.clone())
            .await?;
        if let Some(hook) = &self.inner.hooks.verify_before_lock {
            hook().await;
        }
        let passed =
            !results.is_empty() && results.iter().all(|r| r.state == CheckFinishState::Passed);
        if !passed {
            return Ok(());
        }
        let guard = self.lock_task(&slot.task).await;
        let (store, id) = (Arc::clone(&self.inner.deps.store), slot.task.clone());
        let current = blocking(move || {
            run_tx(&store, |tx| {
                let row = tx.task(&id)?.ok_or(TaskError::NotFound)?;
                if row.state != TaskState::Verifying || verifying_round(tx, &id)? != Some(round) {
                    return Ok(None);
                }
                Ok(Some((row, tested_head(tx, &id)?)))
            })
        })
        .await?;
        let Some((row, tested)) = current else {
            return Ok(());
        };
        // What passed must be what the checkpoint recorded and what a later push is bound to.
        let head = self.head(&project, &row).await?;
        let same = tested
            .as_deref()
            .is_some_and(|t| t.eq_ignore_ascii_case(&head.sha));
        if head.dirty || !same {
            tracing::warn!(
                dirty = head.dirty,
                "checks passed but the worktree is no longer the tested commit; staying in verifying"
            );
            return Ok(());
        }
        let (store, id) = (Arc::clone(&self.inner.deps.store), slot.task.clone());
        // The projector refuses T23 unless the latest run of every check name passed
        // (`local_checks_passed`). This run passed everything it ran, so a refusal means a check
        // name of an earlier run (renamed or removed since) whose latest result is not `passed`:
        // the task correctly stays `verifying` (Pause then Resume starts a new round).
        blocking(move || {
            run_tx(&store, |tx| {
                let p = change(
                    TaskState::Verifying,
                    TaskState::Review,
                    TaskTrigger::ChecksPassed,
                );
                transition(tx, &store, &id, p, ActorKind::Orchestrator, None)
            })
        })
        .await?;
        drop(guard);
        drop(slot);
        self.kick();
        Ok(())
    }
}

/// `head_sha` of the task's latest `verifying` checkpoint (the commit the checks must test).
fn tested_head(tx: &Tx<'_>, task: &TaskId) -> Result<Option<String>, TaskError> {
    tx.sql()
        .query_row(
            "SELECT (SELECT json_extract(envelope_json, '$.payload.worktree.head_sha') \
             FROM events WHERE task_id = ?1 AND type = 'task.checkpoint_recorded' \
             AND json_extract(envelope_json, '$.payload.phase') = 'verifying' \
             ORDER BY seq DESC LIMIT 1)",
            [task.as_str()],
            |r| r.get::<_, Option<String>>(0),
        )
        .map_err(|e| TaskError::Store(agentdock_store::Error::Sqlite(e)))
}
