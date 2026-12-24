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
use agentdock_integrations::git::diff::change_set;
use agentdock_integrations::git::status::status_counts;
use agentdock_policy::path_scope::{PathIntent, ScopeDecision, ScopedPath};
use agentdock_store::{Store, TaskRow, Tx};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use super::scheduler::{open_operations, pending_approvals};
use super::{
    append_task_event, blocking, change, lock, prompt_is_waiting, run_tx, transition,
    ProjectServices, TaskError, TaskService,
};
use crate::publish::{tested_checkpoint, PublishError};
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

impl CheckRunSlot {
    pub(super) fn task_id(&self) -> &TaskId {
        &self.task
    }

    pub(super) fn cancel_token(&self) -> CancellationToken {
        self.cancel.clone()
    }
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

/// Stable code of [`TaskError::WorktreeChangedAfterChecks`] and [`VerifyHold::code`] (IPC and
/// i18n key suffix).
pub const WORKTREE_CHANGED_AFTER_CHECKS: &str = "worktree_changed_after_checks";
/// Paths a [`VerifyHold`] lists at most, each cut to [`HOLD_PATH_CHARS`] characters.
pub const HOLD_FILES_MAX: usize = 20;
const HOLD_PATH_CHARS: usize = 200;
const SHORT_SHA: usize = 7;

/// Why a `verifying` task whose checks all passed did not move to `review`: the worktree is no
/// longer the commit the `verifying` checkpoint recorded (a check wrote files that are not
/// ignored, or HEAD moved). Kept in memory per task and verifying round and read by the Checks
/// tab (`checks_hold`); cleared when a run starts. The way out is `rerun_checks` on a clean
/// worktree, which records the current HEAD as the tested commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerifyHold {
    /// Always [`WORKTREE_CHANGED_AFTER_CHECKS`].
    pub code: &'static str,
    /// HEAD is not the tested commit.
    pub head_changed: bool,
    /// The worktree has uncommitted changes (staged, unstaged, untracked or conflicted).
    pub dirty: bool,
    /// Changed paths since the tested commit, relative, control characters replaced by `?`.
    pub files: Vec<String>,
    /// More paths changed than `files` lists.
    pub files_capped: bool,
    /// The worktree is not on the task branch (detached HEAD or another branch) or is not ready:
    /// nothing can be tested until the user switches back.
    pub branch_changed: bool,
    /// Short SHA of the commit the checks last tested (`None`: none recorded for this round).
    pub tested_head: Option<String>,
    /// Short SHA of the current HEAD (`None`: not readable).
    pub head: Option<String>,
}

/// HEAD of the task worktree, its branch and whether it has changes.
pub(super) struct Head {
    pub(super) sha: String,
    pub(super) branch: String,
    pub(super) dirty: bool,
}

fn not_ready() -> TaskError {
    TaskError::Publish(PublishError::WorktreeNotReady)
}

/// The `verifying` checkpoint at the clean commit `sha`: what the checks must test and what a
/// later push is bound to. The latest one of the round is the tested commit (`tested_head`,
/// `publish::tested_checkpoint`). `implementation_done` writes the first (actor orchestrator);
/// the user's "Run checks again" writes another when HEAD moved while `verifying` (actor user).
fn record_verifying_checkpoint(
    tx: &mut Tx<'_>,
    store: &Store,
    task: &TaskId,
    sha: &GitSha,
    branch: &str,
    actor: ActorKind,
) -> Result<(), TaskError> {
    let now = tx.task(task)?.ok_or(TaskError::NotFound)?;
    let body = EventBody::TaskCheckpointRecorded(TaskCheckpointRecordedPayload {
        checkpoint_id: CheckpointId::generate(),
        phase: TaskState::Verifying,
        through_seq: now.last_seq,
        worktree: Some(CheckpointWorktree {
            head_sha: sha.clone(),
            branch: branch.to_owned(),
            dirty: false,
            diff_sha256: None,
        }),
        open_operation_ids: open_operations(tx, task)?,
        pending_approval_ids: pending_approvals(tx, task)?,
    });
    let ids = (&now.project_id, &now.id);
    append_task_event(tx, store, ids, actor, None, body)?;
    Ok(())
}

/// `tasks.entered_verifying_seq`: the round of `verifying` the task is in.
pub(super) fn verifying_round(tx: &Tx<'_>, task: &TaskId) -> Result<Option<i64>, TaskError> {
    tx.sql()
        .query_row(
            "SELECT entered_verifying_seq FROM tasks WHERE task_id = ?1",
            [task.as_str()],
            |r| r.get(0),
        )
        .map_err(|e| TaskError::Store(agentdock_store::Error::Sqlite(e)))
}

impl TaskService {
    /// T13 (user), §5 step 6: the task is `running` and its implementation session idle, with no
    /// prompt waiting for its turn. A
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
        if self.prompt_waiting(&session) {
            return Err(prompt_is_waiting());
        }
        let project = (self.inner.deps.projects)(&row.project_id)?;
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
        let this = self.clone();
        let round = blocking(move || {
            run_tx(&store, |tx| {
                // `prompt` takes the task lock too; this re-read also covers a turn that was
                // submitted by an earlier call whose session write is still in flight. In this
                // order: the turn's S05 is committed before its prompt stops waiting.
                if this.prompt_waiting(&session) {
                    return Err(prompt_is_waiting());
                }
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
                record_verifying_checkpoint(
                    tx,
                    &store,
                    &id,
                    &sha,
                    &head.branch,
                    ActorKind::Orchestrator,
                )?;
                verifying_round(tx, &id)?.ok_or(TaskError::NotFound)
            })
        })
        .await?;
        drop(guard);
        self.spawn_verify(project, slot, round);
        Ok(())
    }

    /// Runs the checks of a `verifying` task again (the Checks tab's "Run checks again", BLOCKED,
    /// after `errored` / `cancelled` checks, or after a [`VerifyHold`]). `ChecksRunning` while a
    /// run of the task is on. A worktree with changes is refused with
    /// `WorktreeChangedAfterChecks` (and the hold refreshed): what is tested must be a commit.
    /// On a clean worktree whose HEAD is not the tested commit, the user's click records the
    /// current HEAD as the tested commit (a new `verifying` checkpoint) before the run starts;
    /// T23 still needs every check of this run to pass.
    pub async fn rerun_checks(&self, task: &TaskId) -> Result<(), TaskError> {
        let guard = self.lock_task(task).await;
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        let (row, round, tested) = blocking(move || {
            run_tx(&store, |tx| {
                let row = tx.task(&id)?.ok_or(TaskError::NotFound)?;
                let round = verifying_round(tx, &id)?;
                Ok((row, round, tested_head(tx, &id)?))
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
        let project = (self.inner.deps.projects)(&row.project_id)?;
        project.checks.validate_config().await?;
        let slot = self.claim_check_run(task)?;
        let head = match self.head(&project, &row).await {
            Ok(head) => head,
            Err(e @ TaskError::Publish(PublishError::WorktreeNotReady)) => {
                self.set_hold(task, round, branch_hold(tested.as_deref()));
                return Err(e);
            }
            Err(e) => return Err(e),
        };
        if head.dirty {
            let hold = self.hold_of(&project, &row, tested.as_deref(), &head).await;
            self.set_hold(task, round, hold);
            return Err(TaskError::WorktreeChangedAfterChecks);
        }
        let same = tested
            .as_deref()
            .is_some_and(|t| t.eq_ignore_ascii_case(&head.sha));
        if !same {
            let sha = GitSha::parse(&head.sha).map_err(|_| not_ready())?;
            let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
            let branch = head.branch.clone();
            blocking(move || {
                run_tx(&store, |tx| {
                    let row = tx.task(&id)?.ok_or(TaskError::NotFound)?;
                    if row.state != TaskState::Verifying || verifying_round(tx, &id)? != Some(round)
                    {
                        return Err(TaskError::Transition("the task left verifying".to_owned()));
                    }
                    record_verifying_checkpoint(tx, &store, &id, &sha, &branch, ActorKind::User)
                })
            })
            .await?;
        }
        drop(guard);
        self.spawn_verify(project, slot, round);
        Ok(())
    }

    /// The reason the task's passed checks did not move it to `review`, while it is still in the
    /// `verifying` round the reason was recorded for (`None` otherwise).
    pub async fn verify_hold(&self, task: &TaskId) -> Result<Option<VerifyHold>, TaskError> {
        let Some((round, hold)) = lock(&self.inner.verify_holds).get(task).cloned() else {
            return Ok(None);
        };
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        let (state, current) = blocking(move || {
            run_tx(&store, |tx| {
                let row = tx.task(&id)?.ok_or(TaskError::NotFound)?;
                Ok((row.state, verifying_round(tx, &id)?))
            })
        })
        .await?;
        Ok((state == TaskState::Verifying && current == Some(round)).then_some(hold))
    }

    fn set_hold(&self, task: &TaskId, round: i64, hold: VerifyHold) {
        lock(&self.inner.verify_holds).insert(task.clone(), (round, hold));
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
        lock(&self.inner.verify_holds).remove(task);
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

    /// The task worktree as a scoped cwd, with its branch.
    pub(super) async fn cwd_of(
        &self,
        project: &ProjectServices,
        row: &TaskRow,
    ) -> Result<(ScopedPath, String), TaskError> {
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
        Ok((cwd, plan.branch))
    }

    pub(super) async fn head(
        &self,
        project: &ProjectServices,
        row: &TaskRow,
    ) -> Result<Head, TaskError> {
        let (cwd, branch) = self.cwd_of(project, row).await?;
        let counts = status_counts(&project.git, &cwd)
            .await
            .map_err(|e| TaskError::Worktree(e.into()))?;
        if counts.branch.as_deref() != Some(branch.as_str()) {
            return Err(not_ready());
        }
        Ok(Head {
            sha: counts.head_sha.ok_or_else(not_ready)?,
            branch,
            dirty: counts.staged + counts.unstaged + counts.untracked + counts.conflicted > 0,
        })
    }

    /// The [`VerifyHold`] for the worktree `head` describes. The file list is best effort: when
    /// git cannot list it, the hold still names the reason.
    async fn hold_of(
        &self,
        project: &ProjectServices,
        row: &TaskRow,
        tested: Option<&str>,
        head: &Head,
    ) -> VerifyHold {
        let head_changed = !tested.is_some_and(|t| t.eq_ignore_ascii_case(&head.sha));
        let listed = match self.cwd_of(project, row).await {
            Ok((cwd, _)) => change_set(&project.git, &cwd, tested).await.ok(),
            Err(_) => None,
        };
        let (files, files_capped) = listed.map_or((Vec::new(), false), |set| {
            let mut files: Vec<String> = Vec::new();
            let mut capped = set.files_capped;
            for f in set.files {
                let shown = shown_path(&f.path);
                if files.contains(&shown) {
                    continue;
                }
                if files.len() == HOLD_FILES_MAX {
                    capped = true;
                    break;
                }
                files.push(shown);
            }
            (files, capped)
        });
        VerifyHold {
            code: WORKTREE_CHANGED_AFTER_CHECKS,
            head_changed,
            dirty: head.dirty,
            files,
            files_capped,
            branch_changed: false,
            tested_head: tested.map(short),
            head: Some(short(&head.sha)),
        }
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
    /// worktree is still the commit the `verifying` checkpoint recorded. A `failed` check →
    /// the repair loop (`repair`: T22, or T25 at the stop condition). No runnable check
    /// (BLOCKED) or `errored` / `cancelled` only → the task stays `verifying` and nothing is
    /// written.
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
        if results.iter().any(|r| r.state == CheckFinishState::Failed) {
            // A run cancelled in the Checks tab writes nothing: `repair` decides it in the
            // transaction that would write T22.
            return self.repair(slot, round, &results).await;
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
        let head = match self.head(&project, &row).await {
            Ok(head) => head,
            Err(TaskError::Publish(PublishError::WorktreeNotReady)) => {
                tracing::warn!(
                    "checks passed but the worktree is not on the task branch; staying in verifying"
                );
                self.set_hold(&slot.task, round, branch_hold(tested.as_deref()));
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let same = tested
            .as_deref()
            .is_some_and(|t| t.eq_ignore_ascii_case(&head.sha));
        if head.dirty || !same {
            // Visible to the Checks tab (`checks_hold`); the way out is `rerun_checks` after the
            // user cleaned the worktree.
            let hold = self.hold_of(&project, &row, tested.as_deref(), &head).await;
            tracing::warn!(
                dirty = hold.dirty,
                head_changed = hold.head_changed,
                "checks passed but the worktree is no longer the tested commit; staying in verifying"
            );
            self.set_hold(&slot.task, round, hold);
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
        lock(&self.inner.verify_holds).remove(&slot.task);
        // The review round starts under the lock that wrote T23 (P8-3b step 1): a command that
        // takes the lock afterwards sees the reviewer.
        let review = self.start_review_locked(&guard, &slot.task).await;
        let task = slot.task.clone();
        drop(guard);
        drop(slot);
        self.kick();
        if let Some(start) = review {
            self.spawn_reviewer(task, start);
        }
        Ok(())
    }
}

/// Characters that could reorder, hide or split what the user reads in a path: Cc, and the Cf,
/// bidi and default-ignorable ones (soft hyphen, ALM, zero-width, bidi marks and isolates,
/// U+2028/2029, word joiner and invisible operators, BOM, variation selectors, tags).
pub fn hidden_in_path(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{00AD}' | '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{17B4}'
            | '\u{17B5}' | '\u{180B}'..='\u{180F}' | '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}' | '\u{FEFF}' | '\u{FFA0}' | '\u{FFF0}'..='\u{FFFB}'
            | '\u{1BCA0}'..='\u{1BCA3}' | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}')
}

/// A path as the hold lists it: hidden characters replaced by `?`, cut to [`HOLD_PATH_CHARS`]
/// characters with a trailing `…` when cut.
pub(super) fn shown_path(path: &str) -> String {
    let mut out: String = path
        .chars()
        .take(HOLD_PATH_CHARS)
        .map(|c| if hidden_in_path(c) { '?' } else { c })
        .collect();
    if path.chars().nth(HOLD_PATH_CHARS).is_some() {
        out.push('…');
    }
    out
}

fn short(sha: &str) -> String {
    sha.chars().take(SHORT_SHA).collect()
}

/// The hold of a worktree that is not on the task branch (or not ready).
fn branch_hold(tested: Option<&str>) -> VerifyHold {
    VerifyHold {
        code: WORKTREE_CHANGED_AFTER_CHECKS,
        head_changed: false,
        dirty: false,
        files: Vec::new(),
        files_capped: false,
        branch_changed: true,
        tested_head: tested.map(short),
        head: None,
    }
}

/// `head_sha` of the latest `verifying` checkpoint of the current round (the commit the checks
/// must test); the same query `push_gate` uses.
fn tested_head(tx: &Tx<'_>, task: &TaskId) -> Result<Option<String>, TaskError> {
    Ok(tested_checkpoint(tx, task)?.and_then(|(sha, _)| sha))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shown_path_replaces_hidden_characters_and_marks_the_cut() {
        assert_eq!(shown_path("a\u{1b}[31m\nb\0.txt"), "a?[31m?b?.txt");
        // Bidi override, zero-width space, line and paragraph separators, BOM, tag, ALM.
        assert_eq!(
            shown_path("a\u{202E}b\u{200B}c\u{2028}d\u{2029}e\u{FEFF}f\u{E0041}g\u{061C}h"),
            "a?b?c?d?e?f?g?h"
        );
        assert_eq!(shown_path("dir/ä 檔.txt"), "dir/ä 檔.txt");
        let cut = shown_path(&"x".repeat(500));
        assert_eq!(cut.chars().count(), HOLD_PATH_CHARS + 1);
        assert!(cut.ends_with('…'));
        let exact = shown_path(&"x".repeat(HOLD_PATH_CHARS));
        assert_eq!(exact.chars().count(), HOLD_PATH_CHARS);
        assert!(!exact.ends_with('…'));
    }
}
