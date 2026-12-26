//! `PublishService` (P7-2a, issues #10 / #9 / #8): commit with a checkpoint, `git_push` through
//! [`ApprovalService::execute_guarded`], and read-only push reconciliation
//! (`docs/tasks/P7-2-commit-push-pr.md` §5 P7-2a; `checkpoint-and-replay.md` Rules 1–11).
//!
//! * Only the task's own branch (`agentdock/task-<12 hex>`, derived from the task id) is pushed,
//!   to `origin`, as `<expected_sha>:refs/heads/<branch>`: fast-forward only (P7-2a `push_ref`).
//! * **Only the tested commit is pushed**: HEAD must equal the clean `verifying` checkpoint the
//!   task recorded when it last entered `verifying`, and since then the latest run of every local
//!   check name passed (`local_checks` in the projection: at least one name, each latest run
//!   `passed`). Read from the store, never from the caller.
//! * Before any event, a push also needs: `origin` pushing to the one URL `ls-remote` reads,
//!   and no sensitive file added or modified by any commit since the task's first worktree
//!   checkpoint (P7-2b-1).
//! * That URL, read before the card, is what the user approves ([`Destination`]). The effect reads
//!   it again and pushes nothing when it is another one. Not closed: git resolves `origin` itself,
//!   a few git processes after that comparison, and a change in between sends the branch to the
//!   new URL. git has no option that pins the URL without putting it on the command line. It is
//!   read once more afterwards, so such a push is not reported as done (unless `origin` was also
//!   changed back by then).
//! * A push that failed in an unknown way is never retried: `outcome_unknown` (or a `failed` with
//!   unknown effect) blocks a new push until [`PublishService::reconcile`] decided it; the probe
//!   (`git ls-remote`) never pushes. A new attempt names the one it supersedes and needs a new
//!   approval.
//!
//! `pr_create` (P7-2b-2) is in [`crate::publish_pr`]; it shares `previous_attempt` and
//! [`PublishService::reconcile`].

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use agentdock_core::payload::operation::{FailureEffect, OperationTarget, ReconcileFinding};
use agentdock_core::payload::task::CheckpointWorktree;
use agentdock_core::payload::{OperationReconciledPayload, TaskCheckpointRecordedPayload};
use agentdock_core::redact::Redactor;
use agentdock_core::{
    ActorKind, ApprovalId, ApprovalReturnState, CheckpointId, EventBody, GitSha, OperationId,
    OperationKind, OperationState, ReconcileStrategy, TaskId, TaskState,
};
use agentdock_integrations::git::status::{status_counts, UpstreamState};
use agentdock_integrations::git::write::{
    commit_all, first_parent, push_ref_with_timeout, range_sensitive_files, remote_exists,
    remote_ref_sha, sole_url, Committed, RangeFile, WriteError, PUSH_TIMEOUT,
};
use agentdock_integrations::git::Git;
use agentdock_integrations::github::{GhError, GitHubRepo};
use agentdock_integrations::worktree::WorktreeManager;
use agentdock_policy::path_scope::{PathIntent, ScopeDecision, ScopedPath};
use agentdock_store::{Store, TaskRow, Tx};
use serde_json::{json, Value};

use crate::approvals::{run_tx, ApprovalError, ApprovalService, Writer};
use crate::checks::RepoLookup;
use crate::guarded::{EffectOutcome, GuardError, OperationRequest};
use crate::publish_pr::{in_repo, origin_repo, recorded_in, GitHubAccess};

/// Alpha pushes to `origin` of the task's repository only (§1 non-goals: no forks).
pub(crate) const REMOTE: &str = "origin";
/// Characters of a (redacted) push error kept in the result.
const ERROR_CHARS: usize = 240;

#[derive(Debug, thiserror::Error)]
pub enum PublishError {
    #[error("task is in {0}, expected {1}")]
    WrongState(String, &'static str),
    #[error("unknown task or operation")]
    NotFound,
    #[error("worktree not ready")]
    WorktreeNotReady,
    #[error("worktree has uncommitted changes")]
    Dirty,
    /// Content changed after the checks: go back to `running` and verify again.
    #[error("HEAD differs from the commit that passed local checks")]
    UntestedCommit,
    #[error("repository has no `origin` remote")]
    NoRemote,
    /// `remote.origin.mirror` is true: git refuses a push of one refspec to it.
    #[error(
        "`origin` is a mirror remote (remote.origin.mirror); AgentDock pushes only the task branch"
    )]
    MirrorRemote,
    /// git would push to another URL than the one `ls-remote` reads, or to several URLs
    /// (`remote.origin.pushurl`, `pushInsteadOf`, a second `url`).
    #[error("`origin` pushes to a different URL than it fetches from; AgentDock pushes only where it can check the result")]
    PushUrlDiffers,
    /// No `task.checkpoint_recorded` with a worktree: the push range cannot be checked.
    #[error("the task has no recorded starting commit; the push range cannot be checked")]
    NoBase,
    /// Commits of the push range add or modify these sensitive files (also when a later commit
    /// deleted them again).
    #[error("commits to be pushed contain sensitive files: {0:?}")]
    SensitiveFilesInRange(Vec<RangeFile>),
    /// `origin` is not a repository on github.com (P7-3 `GitHubRepo::from_remote_url`).
    #[error("remote is not a supported GitHub repository")]
    UnsupportedRemote,
    /// `Redactor` would change the title, body or base (a secret, or a path of the home
    /// directory). The text is never rewritten: the user edits it.
    #[error("text contains what looks like a secret; edit it before sending")]
    SecretInText,
    #[error("no successful push in this PR round")]
    NotPushed,
    /// `create_pr` was not given the digest of what it would send now
    /// ([`PublishService::preview_pr`]).
    #[error("the pull request text or target is not the one that was shown; review it again")]
    PreviewChanged,
    /// After the approval: `origin` has another URL than when the approval was asked for, pushes
    /// elsewhere, is a mirror, or could not be read. Nothing was sent.
    #[error("origin changed after approval; nothing was sent")]
    OriginChanged,
    /// Whether a pull request this task recorded is still open cannot be read: a new one could be
    /// a second one.
    #[error("a pull request recorded for this task cannot be read")]
    EarlierPrUnreadable,
    #[error("an earlier pull request of this task is still open in another repository")]
    EarlierPrElsewhere,
    #[error("the pull request body could not be written to a temporary file")]
    BodyFile,
    #[error("a previous attempt has an unknown outcome; reconcile it first")]
    NeedsReconcile,
    /// Owner decision (2026-12-23): an earlier `pr_create` into `base` may have opened a pull
    /// request nobody can find, and nothing certain followed. Another base could open a second one.
    #[error("an earlier attempt of this task to create a pull request has no certain result; only its target branch can be used again")]
    BaseLocked { base: String },
    /// A push (for `create_pr`: a PR creation) of this task is recorded or started, or either of
    /// the two waits for its approval: finish or decide that one; there is nothing to reconcile yet.
    #[error("a push or pull request of this task is already waiting for approval or running")]
    InProgress,
    /// The commit exists in the worktree, but its checkpoint was not written (the task moved on,
    /// or the store refused): the caller must not treat this as "nothing was committed".
    #[error("committed {} but no checkpoint was recorded: {reason}", committed.head_sha)]
    CommittedWithoutCheckpoint {
        committed: Committed,
        reason: String,
    },
    /// The same push already succeeded (or was reconciled applied); nothing was written.
    #[error("already pushed")]
    AlreadyDone { remote_sha: String },
    #[error("operation is not in a reconcilable state")]
    NotReconcilable,
    #[error(transparent)]
    Write(#[from] WriteError),
    #[error(transparent)]
    Gh(#[from] GhError),
    #[error(transparent)]
    Guard(#[from] GuardError),
    #[error(transparent)]
    Store(#[from] agentdock_store::Error),
}

/// Where a push to `origin` goes: its one URL as git resolves it (`insteadOf`, `pushInsteadOf`).
/// It can carry credentials: only in memory, and without `Debug` so that nothing can print it.
#[derive(PartialEq, Eq)]
struct Destination(String);

impl Destination {
    /// Refuses a mirror, and an `origin` that pushes elsewhere than `ls-remote` reads.
    async fn read(git: &Git, wt: &ScopedPath) -> Result<Self, PublishError> {
        // A mirror remote refuses every refspec push (`fatal`, no ref line): without this check
        // each attempt would end `outcome_unknown` after an approval, and again after the next.
        let mirror = git.remote_is_mirror(wt, REMOTE).await;
        if mirror.map_err(WriteError::from)? {
            return Err(PublishError::MirrorRemote);
        }
        // `ls-remote` (the effect fallback, `reconcile`) reads the fetch URL: a push elsewhere,
        // or to several URLs, could never be confirmed.
        let url = sole_url(git, wt, REMOTE).await?;
        url.map(Self).ok_or(PublishError::PushUrlDiffers)
    }

    /// `origin` is still this one; an error reading it counts as changed (fail closed).
    async fn unchanged(&self, git: &Git, wt: &ScopedPath) -> bool {
        matches!(Self::read(git, wt).await, Ok(now) if now == *self)
    }

    fn repo(&self) -> Option<GitHubRepo> {
        GitHubRepo::from_remote_url(&self.0)
    }
}

/// What the approval card shows (`target.description`, no identity field: the idempotency key does
/// not cover it). An `origin` that is not on github.com is not named: its address may hold secrets.
fn push_description(branch: &str, repo: Option<&GitHubRepo>) -> String {
    let place = repo.map(in_repo).unwrap_or_default();
    format!("push {branch} to {REMOTE}{place}")
}

/// Why an effect ended `failed{none}`. The event and [`GuardError::Failed`] carry only a text; the
/// caller gets this instead, so that a refused push is not reported like a renamed repository.
#[derive(Clone, Default)]
pub(crate) struct NotApplied(Arc<Mutex<Option<PublishError>>>);

impl NotApplied {
    /// Rule 5: only when nothing can have reached the remote.
    pub(crate) fn because(&self, why: PublishError, error: impl ToString) -> EffectOutcome {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(why);
        EffectOutcome::Failed {
            effect: FailureEffect::None,
            error: error.to_string(),
        }
    }

    /// What `execute_guarded` returned, with the reason of its effect.
    pub(crate) fn explain(&self, e: GuardError) -> PublishError {
        let why = self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        match (e, why) {
            (GuardError::Failed(_), Some(why)) => why,
            (e, _) => e.into(),
        }
    }
}

/// The result of [`PublishService::reconcile`]: Rule 7 shows the evidence to the user, who decides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reconciliation {
    pub finding: ReconcileFinding,
    /// As recorded in `operation.reconciled`: a sha, a PR URL, a repository name or a fixed text.
    pub evidence: String,
}

fn rejected(e: ApprovalError) -> PublishError {
    PublishError::Guard(GuardError::Rejected(e.to_string()))
}

/// Where a test hook runs inside the push and PR effects (tests only).
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EffectPoint {
    BeforePush,
    AfterPush,
    /// After the approval, before `origin` is read again and the lookup.
    BeforePrCreate,
    /// `gh pr create` returned; nothing is recorded yet.
    AfterPrCreate,
}

#[doc(hidden)]
pub type EffectHook =
    Arc<dyn Fn(EffectPoint) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// Where a test hook runs inside [`PublishService::commit`] (tests only).
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitPoint {
    /// After the worktree probe, before the branch check.
    AfterProbe,
    /// After the branch check, right before `commit_all`.
    BeforeCommit,
}

#[doc(hidden)]
pub type CommitHook = Arc<dyn Fn(CommitPoint) + Send + Sync>;

/// What `Committed.branch` says when HEAD is detached (git's own name for it).
const DETACHED: &str = "HEAD";

pub struct PublishService {
    pub(crate) store: Arc<Store>,
    pub(crate) approvals: Arc<ApprovalService>,
    worktrees: Arc<WorktreeManager>,
    pub(crate) git: Git,
    pub(crate) redactor: Arc<Redactor>,
    repo_of: RepoLookup,
    push_timeout: Duration,
    pub(crate) hook: Option<EffectHook>,
    pub(crate) github: Option<Arc<GitHubAccess>>,
    commit_hook: Option<CommitHook>,
}

pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, PublishError> + Send + 'static,
) -> Result<T, PublishError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| PublishError::Guard(GuardError::Rejected(format!("internal: {e}"))))?
}

/// See `checks::same_recorded_path` (WT-9: case-insensitive on Windows, `/` is a separator).
fn same_recorded_path(recorded: &str, plan: &Path) -> bool {
    if cfg!(windows) {
        let fold = |s: &str| s.replace('/', "\\").to_lowercase();
        fold(recorded) == fold(&plan.to_string_lossy())
    } else {
        Path::new(recorded) == plan
    }
}

/// Only when that is certain: an unreadable folder counts as there.
fn worktree_deleted(row: &TaskRow) -> bool {
    let path = row.worktree_path.as_deref().map(Path::new);
    path.is_some_and(|p| matches!(p.try_exists(), Ok(false)))
}

fn ids_in<T>(tx: &Tx<'_>, sql: &str, task: &TaskId, parse: impl Fn(&str) -> Option<T>) -> Vec<T> {
    let Ok(mut stmt) = tx.sql().prepare(sql) else {
        return Vec::new();
    };
    let rows = stmt.query_map([task.as_str()], |r| r.get::<_, String>(0));
    rows.map(|it| it.flatten().filter_map(|s| parse(&s)).collect())
        .unwrap_or_default()
}

impl PublishService {
    pub fn new(
        store: Arc<Store>,
        approvals: Arc<ApprovalService>,
        worktrees: Arc<WorktreeManager>,
        git: Git,
        redactor: Arc<Redactor>,
        repo_of: RepoLookup,
    ) -> Self {
        Self {
            store,
            approvals,
            worktrees,
            git,
            redactor,
            repo_of,
            push_timeout: PUSH_TIMEOUT,
            hook: None,
            github: None,
            commit_hook: None,
        }
    }

    /// Enables [`PublishService::create_pr`] and the `pr_create` probe of
    /// [`PublishService::reconcile`]; without it both are `Gh(NotFound)`.
    #[must_use]
    pub fn with_github(mut self, access: GitHubAccess) -> Self {
        self.github = Some(Arc::new(access));
        self
    }

    /// Tests only: runs at the [`CommitPoint`]s of `commit` (a branch switch between the checks).
    #[doc(hidden)]
    #[must_use]
    pub fn with_commit_hook_for_tests(mut self, hook: CommitHook) -> Self {
        self.commit_hook = Some(hook);
        self
    }

    fn at(&self, point: CommitPoint) {
        if let Some(h) = &self.commit_hook {
            h(point);
        }
    }

    /// Tests only: a tiny push timeout makes the wrapper kill git (`push_timeout_is_outcome_unknown`).
    #[doc(hidden)]
    #[must_use]
    pub fn with_push_timeout_for_tests(mut self, timeout: Duration) -> Self {
        self.push_timeout = timeout;
        self
    }

    /// Tests only: awaited before and after the push inside the effect (crash tests).
    #[doc(hidden)]
    #[must_use]
    pub fn with_effect_hook_for_tests(mut self, hook: EffectHook) -> Self {
        self.hook = Some(hook);
        self
    }

    /// Task in `running` (before verifying) or `pr`. `git add -A` + commit, then
    /// `task.checkpoint_recorded{phase: <state>, worktree{head_sha, branch, dirty}}` with `dirty`
    /// probed after the commit. A commit in `pr` makes the next push `UntestedCommit` by design.
    /// HEAD must be on the task branch (a detached HEAD would get the commit with no branch to
    /// push): `WorktreeNotReady` before anything is committed. The worktree probe already refuses
    /// it (`Orphan`); the check here covers a switch after the probe. A commit that landed on
    /// another branch gets no checkpoint (`CommittedWithoutCheckpoint` with the real branch).
    ///
    /// When `commit_all` fails: its refusals without a commit (`NothingToCommit`, `SensitiveFiles`,
    /// `BadMessage`, `IdentityMissing`) are returned as they are. A `Git(_)` error may come after
    /// `git commit` ran: if HEAD can be read again, moved, and its parent is the HEAD from before,
    /// the result is `CommittedWithoutCheckpoint` (a heuristic: a commit someone else made at
    /// that moment looks the same). If HEAD cannot be read again, the `Git(_)` error is returned,
    /// and the caller must treat `Write(Git(_))` as "may have committed".
    pub async fn commit(&self, task: &TaskId, message: &str) -> Result<Committed, PublishError> {
        let row = self.row(task).await?;
        if !matches!(row.state, TaskState::Running | TaskState::Pr) {
            return Err(PublishError::WrongState(
                row.state.as_str().into(),
                "running or pr",
            ));
        }
        let (branch, wt) = self.worktree(&row).await?;
        self.at(CommitPoint::AfterProbe);
        let before = status_counts(&self.git, &wt)
            .await
            .map_err(WriteError::from)?;
        if before.branch.as_deref() != Some(branch.as_str()) {
            return Err(PublishError::WorktreeNotReady);
        }
        self.at(CommitPoint::BeforeCommit);
        let committed = match commit_all(&self.git, &wt, message).await {
            Ok(c) => c,
            Err(e @ WriteError::Git(_)) => {
                return Err(match self.landed(&wt, before.head_sha.as_deref()).await {
                    Some(committed) => PublishError::CommittedWithoutCheckpoint {
                        committed,
                        reason: e.to_string(),
                    },
                    None => e.into(),
                });
            }
            Err(e) => return Err(e.into()),
        };
        if committed.branch != branch {
            let reason = format!(
                "committed on {}, not on the task branch {branch}",
                committed.branch
            );
            return Err(PublishError::CommittedWithoutCheckpoint { committed, reason });
        }
        let recorded = async {
            let counts = status_counts(&self.git, &wt)
                .await
                .map_err(WriteError::from)?;
            let dirty = counts.staged + counts.unstaged + counts.untracked + counts.conflicted > 0;
            self.checkpoint(&row, &committed.head_sha, &committed.branch, dirty)
                .await
        };
        match recorded.await {
            Ok(()) => Ok(committed),
            Err(e) => Err(PublishError::CommittedWithoutCheckpoint {
                committed,
                reason: e.to_string(),
            }),
        }
    }

    /// Task in `pr`. Pushes the tested HEAD of the task branch to `origin` through
    /// `execute_guarded` (fixture 01 events 38–44). Returns the remote sha.
    pub async fn push(&self, task: &TaskId) -> Result<String, PublishError> {
        let row = self.row_in_pr(task).await?;
        let (branch, wt) = self.worktree(&row).await?;
        let counts = status_counts(&self.git, &wt)
            .await
            .map_err(WriteError::from)?;
        if counts.staged + counts.unstaged + counts.untracked + counts.conflicted > 0 {
            return Err(PublishError::Dirty);
        }
        // Checked before any event: without `origin` the push could only fail after approval.
        if counts.upstream == UpstreamState::NoRemote
            || !remote_exists(&self.git, &wt, REMOTE)
                .await
                .map_err(WriteError::from)?
        {
            return Err(PublishError::NoRemote);
        }
        // Read before the card, which names it; the effect compares with this very value.
        let approved = Destination::read(&self.git, &wt).await?;
        if counts.branch.as_deref() != Some(branch.as_str()) {
            return Err(PublishError::WorktreeNotReady);
        }
        let head = counts.head_sha.ok_or(PublishError::UntestedCommit)?;
        let sha = GitSha::parse(&head).map_err(|_| PublishError::UntestedCommit)?;
        // `commit_all` checks only the commits it makes; the push publishes every commit since
        // the task started (also the agent's own), including files deleted again later.
        let base = self.base_sha(task).await?.ok_or(PublishError::NoBase)?;
        let sensitive = range_sensitive_files(&self.git, &wt, &base, &head).await?;
        if !sensitive.is_empty() {
            return Err(PublishError::SensitiveFilesInRange(sensitive));
        }
        let target = json!({
            "description": push_description(&branch, approved.repo().as_ref()),
            "remote": REMOTE,
            "ref": format!("refs/heads/{branch}"),
            "expected_sha": sha.as_str(),
        });
        let key = serde_json::from_value::<OperationTarget>(target.clone())
            .map_err(|e| PublishError::Guard(GuardError::Rejected(e.to_string())))?
            .idempotency_key(OperationKind::GitPush);

        let (store, id, h) = (Arc::clone(&self.store), task.clone(), head.clone());
        let supersedes =
            blocking(move || store.transact(|tx| push_gate(tx, &id, &h, key.as_str()))?).await?;

        // Rule 9 binds `operation.started` to the latest checkpoint: one before every push.
        self.checkpoint(&row, &head, &branch, false).await?;
        let req = OperationRequest {
            task_id: task.clone(),
            kind: OperationKind::GitPush,
            target,
            reconcile_strategy: ReconcileStrategy::RemoteRefCompare,
            return_state: Some(ApprovalReturnState::Pr),
            supersedes_operation_id: supersedes,
        };
        let (git, redactor, timeout, hook) = (
            self.git.clone(),
            Arc::clone(&self.redactor),
            self.push_timeout,
            self.hook.clone(),
        );
        let expected = head.clone();
        let not_applied = NotApplied::default();
        let failed = not_applied.clone();
        let effect = move || async move {
            if let Some(h) = &hook {
                h(EffectPoint::BeforePush).await;
            }
            // The approval may have waited long: `origin` is read again before git runs. No push
            // process has started yet, so a refusal here is `failed{none}`. What a change between
            // this and git's own reading does: module docs.
            if !approved.unchanged(&git, &wt).await {
                return failed.because(
                    PublishError::OriginChanged,
                    "origin changed after approval (URL or mirror); nothing was pushed",
                );
            }
            let pushed =
                push_ref_with_timeout(&git, &wt, REMOTE, &branch, &expected, timeout).await;
            if let Some(h) = &hook {
                h(EffectPoint::AfterPush).await;
            }
            let clean = |e: &WriteError| -> String {
                let red = redactor.redact_text(&e.to_string()).value;
                red.chars().take(ERROR_CHARS).collect()
            };
            let same_origin = approved.unchanged(&git, &wt).await;
            match pushed {
                Ok(()) if same_origin => EffectOutcome::Succeeded {
                    result: json!({ "remote_sha": expected }),
                },
                Ok(()) => {
                    tracing::warn!("origin changed while a push ran; its result is not trusted");
                    EffectOutcome::Unknown {
                        error: "origin changed while the push ran".into(),
                    }
                }
                // Rule 5: only a refusal before the push process ran, or by the remote, is
                // "nothing happened".
                Err(e) if e.push_not_applied() => {
                    let text = clean(&e);
                    failed.because(e.into(), text)
                }
                // Killed, timed out, network: it may have landed (or land later). Another
                // `origin` cannot tell.
                Err(e) if !same_origin => EffectOutcome::Unknown { error: clean(&e) },
                Err(e) => match remote_ref_sha(&git, &wt, REMOTE, &branch).await {
                    Ok(Some(found)) if found == expected => EffectOutcome::Succeeded {
                        result: json!({ "remote_sha": expected }),
                    },
                    _ => EffectOutcome::Unknown { error: clean(&e) },
                },
            }
        };
        let pushed = self.approvals.execute_guarded(req, effect).await;
        pushed.map_err(|e| not_applied.explain(e))?;
        Ok(head)
    }

    /// Read-only probe of an operation in `outcome_unknown`, then
    /// `operation.reconciled{finding, evidence}` (actor integration): a `git_push` with `git
    /// ls-remote` against `expected_sha`, a `pr_create` with the P7-3 lookup by head branch.
    /// Never pushes and never creates a PR. A `failed{effect: unknown}` cannot be reconciled in
    /// the contract: `NeedsReconcile`. A cancelled or failed task whose worktree folder was deleted
    /// is `undeterminable`: the probe needs the folder, and nothing else could settle the operation
    /// (T47 refuses the retry until then).
    pub async fn reconcile(&self, operation: &OperationId) -> Result<Reconciliation, PublishError> {
        let (store, id) = (Arc::clone(&self.store), operation.clone());
        let (task, effect): (TaskId, Option<String>) = blocking(move || {
            let (task, effect) = store.transact(|tx| {
                Ok(tx.sql().query_row(
                    "SELECT (SELECT task_id FROM operations WHERE operation_id = ?1), \
                     (SELECT failure_effect FROM operations WHERE operation_id = ?1)",
                    [id.as_str()],
                    |r| {
                        Ok((
                            r.get::<_, Option<String>>(0)?,
                            r.get::<_, Option<String>>(1)?,
                        ))
                    },
                )?)
            })?;
            let task = task.and_then(|t| TaskId::parse(&t).ok());
            Ok((task.ok_or(PublishError::NotFound)?, effect))
        })
        .await?;
        let (store, t) = (Arc::clone(&self.store), task.clone());
        let ops = blocking(move || Ok(store.operations_of(&t)?)).await?;
        let op = ops
            .into_iter()
            .find(|o| &o.id == operation)
            .ok_or(PublishError::NotFound)?;
        match op.state {
            OperationState::OutcomeUnknown => {}
            OperationState::Failed if effect.as_deref() != Some("none") => {
                return Err(PublishError::NeedsReconcile)
            }
            _ => return Err(PublishError::NotReconcilable),
        }
        let row = self.row(&task).await?;
        let (finding, evidence) = match (self.worktree(&row).await, op.kind) {
            (Err(_), _)
                if matches!(row.state, TaskState::Cancelled | TaskState::Failed)
                    && worktree_deleted(&row) =>
            {
                (
                    ReconcileFinding::Undeterminable,
                    "the worktree folder of this task does not exist any more".into(),
                )
            }
            (Err(e), _) => return Err(e),
            (Ok((branch, wt)), OperationKind::GitPush) => {
                self.reconcile_push(&op.target, &wt, &branch).await?
            }
            (Ok((branch, wt)), OperationKind::PrCreate) => {
                self.reconcile_pr_create(&op.target, &wt, &branch).await?
            }
            _ => return Err(PublishError::NotReconcilable),
        };
        let store = Arc::clone(&self.store);
        let (project, op_id) = (row.project_id.clone(), op.id.clone());
        let recorded = evidence.clone();
        blocking(move || {
            run_tx(&store, |tx| {
                let w = Writer {
                    store: &store,
                    project: &project,
                    task: &task,
                    adapter: None,
                };
                let body = EventBody::OperationReconciled(OperationReconciledPayload {
                    operation_id: op_id.clone(),
                    finding,
                    evidence: Some(recorded.clone()),
                });
                w.append(tx, None, ActorKind::Integration, body, &Default::default())
            })
            .map_err(rejected)
        })
        .await?;
        Ok(Reconciliation { finding, evidence })
    }

    /// `git ls-remote` of the pushed ref against `expected_sha`. `undeterminable` when the attempt
    /// names the repository it went to and `origin` is not that one (as in `reconcile_pr_create`).
    /// An attempt recorded without one (before P7-2b-3, or `origin` not on github.com) cannot be
    /// compared: whatever `origin` is now decides.
    async fn reconcile_push(
        &self,
        target: &OperationTarget,
        wt: &ScopedPath,
        branch: &str,
    ) -> Result<(ReconcileFinding, String), PublishError> {
        let pushed_ref = format!("refs/heads/{branch}");
        let (Some(remote), Some(expected)) = (target.remote.as_deref(), &target.expected_sha)
        else {
            return Err(PublishError::NotReconcilable);
        };
        if target.r#ref.as_deref() != Some(&pushed_ref) {
            return Err(PublishError::NotReconcilable);
        }
        if target.description != push_description(branch, None) {
            let now = origin_repo(&self.git, wt).await;
            if !matches!(&now, Ok(repo) if recorded_in(target, repo)) {
                return Ok((
                    ReconcileFinding::Undeterminable,
                    "origin is not the repository of this attempt now".into(),
                ));
            }
        }
        Ok(match remote_ref_sha(&self.git, wt, remote, branch).await {
            Ok(Some(sha)) if sha == expected.as_str() => {
                (ReconcileFinding::Applied, format!("remote ref = {sha}"))
            }
            Ok(Some(sha)) => (ReconcileFinding::NotApplied, format!("remote ref = {sha}")),
            Ok(None) => (ReconcileFinding::NotApplied, "remote ref = absent".into()),
            Err(_) => (
                ReconcileFinding::Undeterminable,
                "remote ref could not be read".into(),
            ),
        })
    }

    pub(crate) async fn row(&self, task: &TaskId) -> Result<TaskRow, PublishError> {
        let (store, id) = (Arc::clone(&self.store), task.clone());
        blocking(move || store.task(&id)?.ok_or(PublishError::NotFound)).await
    }

    /// The task, which must be in `pr`. While the card of its own push or PR creation is open it is
    /// `awaiting_approval`: that is `InProgress`, not a task whose checks or review are missing.
    pub(crate) async fn row_in_pr(&self, task: &TaskId) -> Result<TaskRow, PublishError> {
        let row = self.row(task).await?;
        if row.state == TaskState::Pr {
            return Ok(row);
        }
        if row.state == TaskState::AwaitingApproval {
            let (store, id) = (Arc::clone(&self.store), task.clone());
            let open = move |tx: &mut Tx<'_>| -> agentdock_store::Result<i64> {
                Ok(tx.sql().query_row(
                    "SELECT COUNT(*) FROM operations WHERE task_id = ?1 \
                     AND kind IN ('git_push', 'pr_create') AND state = 'recorded'",
                    [id.as_str()],
                    |r| r.get(0),
                )?)
            };
            if blocking(move || Ok(store.transact(open)?)).await? > 0 {
                return Err(PublishError::InProgress);
            }
        }
        Err(PublishError::WrongState(row.state.as_str().into(), "pr"))
    }

    /// `head_sha` of the task's **first** `task.checkpoint_recorded` with a `worktree` (P8-3
    /// writes it right after creating the worktree; the Changes tab uses the same rule). The
    /// projection keeps only the latest checkpoint, so the log is read.
    async fn base_sha(&self, task: &TaskId) -> Result<Option<String>, PublishError> {
        const PAGE: usize = 500;
        let (store, id) = (Arc::clone(&self.store), task.clone());
        blocking(move || {
            let authority = store.authority().clone();
            let mut after = 0;
            loop {
                let page = store.events_after(&authority, after, PAGE)?;
                let found = page
                    .iter()
                    .filter(|e| e.task_id.as_ref() == Some(&id))
                    .find_map(|e| match e.body() {
                        Ok(EventBody::TaskCheckpointRecorded(p)) => {
                            p.worktree.map(|w| w.head_sha.as_str().to_owned())
                        }
                        _ => None,
                    });
                if found.is_some() {
                    return Ok(found);
                }
                match page.last() {
                    Some(last) if page.len() == PAGE => after = last.seq,
                    _ => return Ok(None),
                }
            }
        })
        .await
    }

    /// After a `commit_all` error that may come after `git commit` ran: the commit it made, if
    /// HEAD can be read, moved, and its first parent is `before` (no parent when `before` is
    /// `None`). `branch` is the real one, [`DETACHED`] when HEAD is detached.
    async fn landed(&self, wt: &ScopedPath, before: Option<&str>) -> Option<Committed> {
        let after = status_counts(&self.git, wt).await.ok()?;
        let head_sha = after.head_sha.filter(|h| Some(h.as_str()) != before)?;
        let parent = first_parent(&self.git, wt, &head_sha).await.ok()?;
        (parent.as_deref() == before).then(|| Committed {
            head_sha,
            branch: after.branch.unwrap_or_else(|| DETACHED.to_owned()),
        })
    }

    /// The task's P5-2 plan derived again, matching what `task.created` recorded, probed `Ready`
    /// right now (P5-3: never cached), and the worktree as a checked `Cwd`. Returns its branch.
    pub(crate) async fn worktree(
        &self,
        row: &TaskRow,
    ) -> Result<(String, ScopedPath), PublishError> {
        let not_ready = || PublishError::WorktreeNotReady;
        let repo = (self.repo_of)(&row.project_id).ok_or_else(not_ready)?;
        let plan = self
            .worktrees
            .plan(&repo, &row.id)
            .await
            .map_err(|_| not_ready())?;
        let branch_ok = row.branch.as_deref().is_none_or(|b| b == plan.branch);
        let path_ok = row
            .worktree_path
            .as_deref()
            .is_none_or(|p| same_recorded_path(p, &plan.path));
        if !branch_ok || !path_ok {
            return Err(not_ready());
        }
        let scope = self
            .worktrees
            .task_scope(&plan)
            .await
            .map_err(|_| not_ready())?;
        let path = plan.path.to_str().ok_or_else(not_ready)?;
        match scope.check(path, None, PathIntent::Cwd) {
            ScopeDecision::Allow(p) => Ok((plan.branch, p)),
            _ => Err(not_ready()),
        }
    }

    /// `task.checkpoint_recorded{phase: <state>, worktree{head, branch, dirty}}`, actor
    /// orchestrator, only while the task is still in the state `row` was read in.
    async fn checkpoint(
        &self,
        row: &TaskRow,
        head: &str,
        branch: &str,
        dirty: bool,
    ) -> Result<(), PublishError> {
        let head = GitSha::parse(head).map_err(|_| PublishError::UntestedCommit)?;
        let (store, row, branch) = (Arc::clone(&self.store), row.clone(), branch.to_owned());
        blocking(move || {
            let mut moved = None;
            run_tx(&store, |tx| {
                let now = tx
                    .task(&row.id)
                    .map_err(|e| ApprovalError::Rejected(e.to_string()))?
                    .ok_or(ApprovalError::NotFound)?;
                if now.state != row.state {
                    moved = Some(now.state);
                    return Ok(());
                }
                let open_operation_ids = ids_in(
                    tx,
                    "SELECT operation_id FROM operations WHERE task_id = ?1 \
                     AND state IN ('recorded', 'started') ORDER BY recorded_seq",
                    &row.id,
                    |s| OperationId::parse(s).ok(),
                );
                let pending_approval_ids = ids_in(
                    tx,
                    "SELECT approval_id FROM approvals WHERE task_id = ?1 AND state = 'pending' \
                     ORDER BY requested_seq",
                    &row.id,
                    |s| ApprovalId::parse(s).ok(),
                );
                let body = EventBody::TaskCheckpointRecorded(TaskCheckpointRecordedPayload {
                    checkpoint_id: CheckpointId::generate(),
                    phase: now.state,
                    through_seq: now.last_seq,
                    worktree: Some(CheckpointWorktree {
                        head_sha: head.clone(),
                        branch: branch.clone(),
                        dirty,
                        diff_sha256: None,
                    }),
                    open_operation_ids,
                    pending_approval_ids,
                });
                let w = Writer {
                    store: &store,
                    project: &now.project_id,
                    task: &now.id,
                    adapter: None,
                };
                w.append(tx, None, ActorKind::Orchestrator, body, &Default::default())
            })
            .map_err(rejected)?;
            match moved {
                Some(state) => Err(PublishError::WrongState(
                    state.as_str().into(),
                    "the state it was read in",
                )),
                None => Ok(()),
            }
        })
        .await
    }
}

/// The tested commit of the task's current `verifying` round: `(head_sha, dirty)` of the latest
/// `phase = verifying` checkpoint written after the task last entered `verifying`. P8-3 writes
/// one on entering, and `rerun_checks` writes another when HEAD moved while `verifying`, so the
/// latest one is what the checks last tested. Shared by the T23 gate (`tasks::verify`) and
/// `push_gate`: one definition of "tested commit".
pub(crate) fn tested_checkpoint(
    tx: &Tx<'_>,
    task: &TaskId,
) -> agentdock_store::Result<Option<(Option<String>, Option<i64>)>> {
    let mut stmt = tx.sql().prepare(
        "SELECT json_extract(envelope_json, '$.payload.worktree.head_sha'), \
         json_extract(envelope_json, '$.payload.worktree.dirty') \
         FROM events WHERE task_id = ?1 AND type = 'task.checkpoint_recorded' \
         AND json_extract(envelope_json, '$.payload.phase') = 'verifying' \
         AND seq > (SELECT entered_verifying_seq FROM tasks WHERE task_id = ?1) \
         ORDER BY seq DESC LIMIT 1",
    )?;
    let row = stmt
        .query_map([task.as_str()], |r| {
            Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<i64>>(1)?))
        })?
        .next()
        .transpose()?;
    Ok(row)
}

/// A `git_push` of `sha` by this task, in any PR round, succeeded or was reconciled applied: `push`
/// answers [`PublishError::AlreadyDone`] for it from then on ([`previous_attempt`]).
pub(crate) fn commit_pushed(
    tx: &Tx<'_>,
    task: &TaskId,
    sha: &GitSha,
) -> agentdock_store::Result<bool> {
    let pushes: i64 = tx.sql().query_row(
        "SELECT COUNT(*) FROM operations WHERE task_id = ?1 AND kind = 'git_push' \
         AND state IN ('succeeded', 'reconciled_applied') \
         AND json_extract(target_json, '$.expected_sha') = ?2",
        [task.as_str(), sha.as_str()],
        |r| r.get(0),
    )?;
    Ok(pushes > 0)
}

/// Steps 3 and 4 of §5 P7-2a `push`, read in one transaction: the tested commit, then the
/// previous attempt with the same idempotency key. `Ok(supersedes)`.
fn push_gate(
    tx: &Tx<'_>,
    task: &TaskId,
    head: &str,
    key: &str,
) -> agentdock_store::Result<Result<Option<OperationId>, PublishError>> {
    let sql = tx.sql();
    let id = task.as_str();
    // Tested commit: the latest `verifying` checkpoint of the current round (`tested_checkpoint`),
    // which must be clean and at HEAD; and the projection's `local_checks` since entering: at
    // least one name, the latest run of each passed. An approval detour does not move
    // `entered_verifying_seq` (projector `apply.rs`). The checks query must stay equal to the
    // projector's `local_checks` fact (`agentdock-store` `projector/facts.rs`), which the store
    // does not expose to this crate.
    let since = "(SELECT entered_verifying_seq FROM tasks WHERE task_id = ?1)";
    let tested = matches!(
        tested_checkpoint(tx, task)?,
        Some((Some(sha), Some(0))) if sha == head
    );
    let mut stmt = sql.prepare(&format!(
        "SELECT c.state FROM checks c WHERE c.task_id = ?1 AND c.origin = 'local' \
         AND c.started_seq > {since} AND c.started_seq = (SELECT MAX(l.started_seq) FROM checks l \
         WHERE l.task_id = c.task_id AND l.origin = 'local' AND l.name = c.name)"
    ))?;
    let checks = stmt
        .query_map([id], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    if !tested || checks.is_empty() || checks.iter().any(|s| s != "passed") {
        return Ok(Err(PublishError::UntestedCommit));
    }

    Ok(
        previous_attempt(tx, task, "git_push", key)?.and_then(|p| match p {
            Previous::Done(_) => Err(PublishError::AlreadyDone {
                remote_sha: head.to_owned(),
            }),
            Previous::Go(supersedes) => Ok(supersedes),
        }),
    )
}

/// What Rule 5 allows for the next operation with a given key.
pub(crate) enum Previous {
    /// The work was done by this operation (`succeeded` or `reconciled_applied`): never redone.
    Done(OperationId),
    /// Allowed; names the attempt it supersedes, if there was one.
    Go(Option<OperationId>),
}

/// The Rule 5 gate of `push` and `create_pr` (`kind` is the wire name), inside the caller's
/// transaction.
pub(crate) fn previous_attempt(
    tx: &Tx<'_>,
    task: &TaskId,
    kind: &str,
    key: &str,
) -> agentdock_store::Result<Result<Previous, PublishError>> {
    let sql = tx.sql();
    let id = task.as_str();
    // Any operation of this kind and task still open or undecided blocks a new one, whatever its
    // key: a push of an earlier HEAD, or a PR into another base, may still land.
    let open: i64 = sql.query_row(
        "SELECT COUNT(*) FROM operations WHERE task_id = ?1 AND kind = ?2 \
         AND state IN ('recorded', 'started')",
        [id, kind],
        |r| r.get(0),
    )?;
    if open > 0 {
        return Ok(Err(PublishError::InProgress));
    }
    let undecided: i64 = sql.query_row(
        "SELECT COUNT(*) FROM operations WHERE task_id = ?1 AND kind = ?2 \
         AND (state = 'outcome_unknown' OR (state = 'failed' AND failure_effect <> 'none'))",
        [id, kind],
        |r| r.get(0),
    )?;
    if undecided > 0 {
        return Ok(Err(PublishError::NeedsReconcile));
    }
    let mut stmt = sql.prepare(
        "SELECT operation_id, state, failure_effect FROM operations \
         WHERE task_id = ?1 AND idempotency_key = ?2 ORDER BY recorded_seq DESC LIMIT 1",
    )?;
    let previous = stmt
        .query_map([id, key], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?
        .next()
        .transpose()?;
    let Some((op, state, effect)) = previous else {
        return Ok(Ok(Previous::Go(None)));
    };
    let state = serde_json::from_value::<OperationState>(Value::String(state)).ok();
    let op = OperationId::parse(&op).map_err(|_| PublishError::NeedsReconcile);
    Ok(match state {
        Some(OperationState::Succeeded | OperationState::ReconciledApplied) => {
            op.map(Previous::Done)
        }
        Some(
            OperationState::Abandoned
            | OperationState::ReconciledNotApplied
            | OperationState::ReconciledUndeterminable,
        ) => op.map(|o| Previous::Go(Some(o))),
        Some(OperationState::Failed) if effect.as_deref() == Some("none") => {
            op.map(|o| Previous::Go(Some(o)))
        }
        Some(OperationState::Recorded | OperationState::Started) => Err(PublishError::InProgress),
        // `outcome_unknown`, `failed{unknown}` (already refused above), unreadable state.
        _ => Err(PublishError::NeedsReconcile),
    })
}
