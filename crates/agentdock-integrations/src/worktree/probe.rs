//! Worktree state probe, restart reconciliation and per-task workspace scope (P5-3, issues #9
//! and #8; ADR-0002 WT-1, WT-3, WT-9).
//!
//! * [`WorktreeManager::probe`] decides what a task's worktree is right now. It is read-only:
//!   it runs `git worktree list --porcelain -z` and `git show-ref --verify --quiet` (both
//!   through the P5-1 wrapper) and reads file metadata; it never writes to Git, never creates,
//!   moves or deletes a file and never repairs anything (`BranchOnly` and `Orphan` are only
//!   reported; the user decides).
//! * [`WorktreeManager::task_scope`] gives a [`WorkspaceScope`] whose only root is the task's
//!   worktree, and only when the probe says [`WorktreeStatus::Ready`]. The source repository and
//!   other tasks' worktrees are outside it.
//! * [`WorktreeManager::probe_all`] probes a list of plans once (startup); it writes no events
//!   (the contract has no worktree state event) and repairs nothing.
//!
//! # Rule for callers (session start P3-5b, check runner P6-1, path approvals P8-3)
//!
//! Call [`WorktreeManager::task_scope`] again right before **every** session start, check run
//! and path approval, and use the scope for that one operation only. Never cache it, and never
//! treat a status from an earlier probe (including the startup [`WorktreeManager::probe_all`])
//! as authorization: a folder replaced by a link, a registration moved to another branch or a
//! revoked source root only shows up in a new probe.
//!
//! What `Ready` does not promise:
//!
//! * The worktree's `.git` file and its contents are not checked. Run Git in it only through
//!   the P5-1 wrapper ([`crate::git::Git`]), whose layout check verifies the gitdir and its
//!   back link before any git process starts.
//! * Before using the worktree (or any path below it) as a process cwd, pass it through
//!   `scope.check(.., PathIntent::Cwd)` of the returned scope and use the returned path.
//! * Known limitation: only the working trees registered in **this** repository's porcelain are
//!   checked for nesting. A worktree of another repository, or a plain clone, placed inside the
//!   folder is just files inside this task's scope.

use std::io::ErrorKind;

use agentdock_policy::path_scope::WorkspaceScope;

use super::{parse_sha, path_key, same_path, WorktreeError, WorktreeManager, WorktreePlan};

/// Longest [`WorktreeStatus::RepositoryUnavailable`] reason, in characters.
const MAX_REASON: usize = 240;

/// What a task's worktree is right now. Not IPC and not an event value (P8 decides how to show
/// it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeStatus {
    /// Registered at `plan.path` with `refs/heads/<plan.branch>`, folder canonical and a direct
    /// child of the root.
    Ready { head_sha: String },
    /// Branch exists, nothing registered at the path, folder absent (crash between branch and
    /// worktree add).
    BranchOnly,
    /// Folder exists but is not registered for this branch (or registered with another branch /
    /// detached, then `registered_branch` is that full ref name or `None` when detached).
    /// `None` therefore covers both "registered detached" and "not registered at all"; the two
    /// are not told apart here.
    Orphan { registered_branch: Option<String> },
    /// Registered for this branch, but the location can no longer be authorized: the folder was
    /// replaced by a link, moved or removed (canonical path differs), the task branch is
    /// registered at another path (`git worktree move`), or another registered working tree of
    /// the same repository now lies inside the folder (its files would be inside this task's
    /// scope). `Relocated` rather than `Orphan`, because the registration itself is still this
    /// task's; only where it is or what it contains changed.
    Relocated,
    /// Neither branch nor folder exists (not created yet, or removed by the user).
    Missing,
    /// The repository itself is no longer inside an approved source root, the plan is not one
    /// this manager produces, or Git could not read it. `reason` is redacted (Git's stderr is
    /// redacted by the wrapper) and at most 240 characters.
    RepositoryUnavailable { reason: String },
}

impl WorktreeManager {
    /// Read-only. Runs `git worktree list --porcelain -z` and `git show-ref --verify` only.
    /// Never panics; every failure is [`WorktreeStatus::RepositoryUnavailable`].
    pub async fn probe(&self, plan: &WorktreePlan) -> WorktreeStatus {
        match self.probe_inner(plan).await {
            Ok(status) => status,
            Err(reason) => WorktreeStatus::RepositoryUnavailable {
                reason: reason.chars().take(MAX_REASON).collect(),
            },
        }
    }

    /// `Ready` → `Ok(scope with exactly one root = plan.path)`. Anything else → `Err(status)`.
    /// Call it again before every operation (module docs).
    pub async fn task_scope(&self, plan: &WorktreePlan) -> Result<WorkspaceScope, WorktreeStatus> {
        match self.probe(plan).await {
            WorktreeStatus::Ready { .. } => {}
            other => return Err(other),
        }
        // `new` canonicalizes the root again: a folder removed or replaced by a link after the
        // probe gives no scope or a root that is not `plan.path`.
        let scope = WorkspaceScope::new(std::slice::from_ref(&plan.path))
            .map_err(|_| WorktreeStatus::Relocated)?;
        match scope.roots() {
            [root] if same_path(root, &plan.path) => Ok(scope),
            _ => Err(WorktreeStatus::Relocated),
        }
    }

    /// Startup: probe every plan, in order; never mutates anything.
    pub async fn probe_all(&self, plans: &[WorktreePlan]) -> Vec<(WorktreePlan, WorktreeStatus)> {
        let mut out = Vec::with_capacity(plans.len());
        for plan in plans {
            out.push((plan.clone(), self.probe(plan).await));
        }
        out
    }

    async fn probe_inner(&self, plan: &WorktreePlan) -> Result<WorktreeStatus, String> {
        // 1. The repository is still approved (checked on every probe, so a revoked source root
        //    never recovers by itself) and the names are the ones this manager derives.
        self.check_plan(plan).map_err(|e| match e {
            WorktreeError::Scope(reason) => {
                format!("repository is outside the approved source roots ({reason:?})")
            }
            _ => "the plan was not produced by this worktree manager".to_string(),
        })?;
        let branch_ref = format!("refs/heads/{}", plan.branch);
        let records = self
            .registered(&plan.repo)
            .await
            .map_err(|e| e.to_string())?;
        // `repo` must be a working tree top level of that repository (as `create` requires),
        // not an approved subdirectory of a repository outside the roots.
        if !records
            .iter()
            .any(|r| same_path(&r.path, plan.repo.as_path()))
        {
            return Err("the repository path is not a working tree top level".to_string());
        }

        // 2. Registered at the planned path (component comparison; case-insensitive and with
        //    `/` as a separator on Windows, where Git prints `C:/...`).
        if let Some(rec) = records.iter().find(|r| same_path(&r.path, &plan.path)) {
            if rec.branch.as_deref() != Some(branch_ref.as_str()) {
                return Ok(WorktreeStatus::Orphan {
                    registered_branch: rec.branch.clone(),
                });
            }
            if !self.still_in_place(&plan.path) {
                return Ok(WorktreeStatus::Relocated);
            }
            // Another registered working tree inside this folder (`git worktree move` of another
            // task's worktree into it) would be inside this task's scope.
            let own = path_key(&plan.path);
            if records.iter().any(|r| {
                let key = path_key(&r.path);
                key.len() > own.len() && key.starts_with(&own)
            }) {
                return Ok(WorktreeStatus::Relocated);
            }
            let head_sha = rec
                .head
                .as_deref()
                .and_then(|h| parse_sha(h.as_bytes()))
                .ok_or_else(|| "the registered worktree has no valid HEAD".to_string())?;
            return Ok(WorktreeStatus::Ready { head_sha });
        }

        // 3. Not registered at the path.
        match std::fs::symlink_metadata(&plan.path) {
            Ok(_) => {
                return Ok(WorktreeStatus::Orphan {
                    registered_branch: None,
                })
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(format!("cannot read the worktree folder: {:?}", e.kind())),
        }
        if records
            .iter()
            .any(|r| r.branch.as_deref() == Some(branch_ref.as_str()))
        {
            return Ok(WorktreeStatus::Relocated);
        }
        match self.branch_exists(plan, &branch_ref).await {
            Ok(true) => Ok(WorktreeStatus::BranchOnly),
            Ok(false) => Ok(WorktreeStatus::Missing),
            Err(e) => Err(e.to_string()),
        }
    }
}
