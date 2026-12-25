//! Task worktrees (P5-2, issue #9; ADR-0002 WT-1 to WT-4, WT-8, WT-9).
//!
//! [`WorktreeManager::create`] gives one task its own branch and worktree:
//!
//! * Names come from the task id only (recomputable after a crash): branch
//!   `agentdock/task-<slug>`, folder `<root>/task-<slug>`, where `<slug>` is
//!   [`slug_for_task`].
//! * WT-2: `git branch --no-track <branch> <base>` first, then `git worktree add <path>
//!   <branch>`. No `--force`; an existing branch is never moved.
//! * On failure only what this attempt created is undone: the branch, by compare-and-delete
//!   (`git update-ref -d refs/heads/<branch> <base>`), and only when no worktree uses it. **No
//!   code path here deletes a folder, removes or prunes a worktree, or force-deletes a branch.**
//! * The worktree root lies outside every approved source root (neither contains the other)
//!   and is not a symlink or junction; both are checked in [`WorktreeManager::new`] and again
//!   right before the root is used.
//! * Creates for one repository are serialized (one async mutex per repository).
//! * Idempotent: a call for a task whose worktree is already registered returns it
//!   (`already_existed`); a branch left without a worktree is reused (`reused_existing_branch`).
//!
//! No events are written here: intent is carried by `task.created{branch, worktree_path}` and a
//! failure by P8-3 (`T10 preparing -> failed`).
//!
//! [`probe`] (P5-3) reports a task worktree's current state read-only and gives the per-task
//! [`WorkspaceScope`]; callers call [`WorktreeManager::task_scope`] again before every use.
//!
//! Path comparison (WT-9): paths are compared component by component; on Windows each component
//! is compared case-insensitively and `/` counts as a separator (Git for Windows prints forward
//! slashes). Folding is wider than NTFS (see `agentdock_policy::path_scope`), which only makes
//! the checks here refuse more (a path that differs only in case counts as the same path).

pub mod porcelain;
pub mod probe;

pub use probe::WorktreeStatus;

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use agentdock_core::ids::{GitSha, TaskId};
use agentdock_policy::path_scope::{
    DenyReason, PathIntent, ScopeDecision, ScopedPath, WorkspaceScope,
};
use sha2::{Digest, Sha256};

use crate::git::{check_ref_arg, Git, GitError, GitOutput, TIMEOUT_CHECKOUT, TIMEOUT_DEFAULT};
use porcelain::{parse_porcelain_z, Registered};

/// Branch name prefix; the full name is `agentdock/task-<slug>`.
const BRANCH_PREFIX: &str = "agentdock/task-";
/// Folder name prefix below the worktree root. Short on purpose: deep repositories stay under
/// the Windows MAX_PATH limit.
const FOLDER_PREFIX: &str = "task-";
/// Hex characters of the slug.
const SLUG_LEN: usize = 12;

const NOTHING_CHANGED: &str = "nothing was changed";
const LEFT_IN_PLACE: &str = "worktree left in place for inspection";

/// A task's branch and worktree location. `repo` is the canonical repository top level (inside
/// an approved source root); `path` does not need to exist yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreePlan {
    pub repo: ScopedPath,
    /// `agentdock/task-<slug>`.
    pub branch: String,
    /// `<worktree root>/task-<slug>`.
    pub path: PathBuf,
}

/// Result of [`WorktreeManager::create`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedWorktree {
    pub plan: WorktreePlan,
    /// The commit the branch was created at. When the branch existed before this call
    /// (`reused_existing_branch` or `already_existed`) it is the branch's tip at this call.
    pub base_sha: String,
    pub reused_existing_branch: bool,
    pub already_existed: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum WorktreeError {
    #[error("repository path is not allowed: {0:?}")]
    Scope(DenyReason),
    #[error("not a Git working tree")]
    NotARepository,
    #[error("repository has no initial commit")]
    NoCommits,
    #[error("worktree root overlaps an approved workspace root")]
    RootOverlap,
    #[error("worktree root is a symlink or junction")]
    RootIsLink,
    #[error(
        "target folder exists but is not this task's registered worktree; inspect it manually"
    )]
    Orphan { path: PathBuf },
    #[error("branch is checked out in another worktree")]
    BranchInUse,
    /// `undo` says what was rolled back and what was left.
    #[error("git failed: {detail}; {undo}")]
    GitFailed { detail: String, undo: String },
    /// Windows refused the link: no Developer Mode and no symlink privilege. `undo` as in
    /// [`WorktreeError::GitFailed`].
    #[error("Git could not create a symbolic link in the worktree; {undo}")]
    SymlinkNotPermitted { undo: String },
    #[error(transparent)]
    Git(#[from] GitError),
}

/// Creates task worktrees for repositories inside the approved source roots.
#[derive(Debug)]
pub struct WorktreeManager {
    git: Git,
    sources: WorkspaceScope,
    /// Absolute; its existing part is canonical (checked in `new`).
    root: PathBuf,
    /// One lock per repository (key: [`path_key`] of the repository top level).
    locks: Mutex<HashMap<Vec<OsString>, Arc<tokio::sync::Mutex<()>>>>,
}

impl WorktreeManager {
    /// Validates the root: absolute, not a symlink or junction (nor below one), and not
    /// overlapping any source root in either direction. The root is created lazily by the first
    /// [`WorktreeManager::create`].
    pub fn new(
        git: Git,
        sources: WorkspaceScope,
        worktree_root: PathBuf,
    ) -> Result<Self, WorktreeError> {
        let root = check_root(&sources, &worktree_root)?;
        Ok(Self {
            git,
            sources,
            root,
            locks: Mutex::new(HashMap::new()),
        })
    }

    /// Default root for a repository (WT-1): `<parent>/<name>.worktrees`, outside the
    /// repository.
    pub fn default_root(repo_top: &Path) -> PathBuf {
        let name = repo_top
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "repository".to_string());
        let parent = repo_top.parent().unwrap_or(repo_top);
        parent.join(format!("{name}.worktrees"))
    }

    /// Naming and repository resolution only (`git rev-parse --show-toplevel`,
    /// `git check-ref-format`); no Git writes and no file system writes.
    pub async fn plan(
        &self,
        repo_input: &str,
        task_id: &TaskId,
    ) -> Result<WorktreePlan, WorktreeError> {
        let start = self.allowed(repo_input)?;
        let repo = self.top_level(&start).await?;

        let slug = slug_for_task(task_id);
        let branch = format!("{BRANCH_PREFIX}{slug}");
        check_ref_arg(&branch)?;
        self.git
            .run_ok(
                &repo,
                &["check-ref-format", "--branch", &branch],
                TIMEOUT_DEFAULT,
            )
            .await?;
        Ok(WorktreePlan {
            repo,
            branch,
            path: self.root.join(format!("{FOLDER_PREFIX}{slug}")),
        })
    }

    /// Idempotent create, serialized per repository. See the module docs for what is undone on
    /// failure.
    pub async fn create(&self, plan: &WorktreePlan) -> Result<CreatedWorktree, WorktreeError> {
        self.create_with_hook(plan, &mut || {}).await
    }

    /// [`WorktreeManager::create`] with a callback that runs after the branch step and before
    /// `git worktree add` (tests use it to move the branch or check it out elsewhere inside
    /// that window, so the rollback rules are exercised).
    #[doc(hidden)]
    pub async fn create_with_hook(
        &self,
        plan: &WorktreePlan,
        after_branch: &mut (dyn FnMut() + Send),
    ) -> Result<CreatedWorktree, WorktreeError> {
        // Read-only validation first (no lock needed).
        self.check_plan(plan)?;
        // `WorktreePlan` has public fields, so `repo` may not come from `plan`: it must be the
        // top level of its repository, and that top level must be approved (an approved
        // subdirectory of a repository outside the roots is refused here, before any write).
        let top = self.top_level(&plan.repo).await?;
        if !same_path(top.as_path(), plan.repo.as_path()) {
            return Err(WorktreeError::NotARepository);
        }
        // The wrapper has validated the repository layout by now (it refuses network paths in
        // layout files), so reading `.git` for the lock key is safe.
        let lock = self.repo_lock(plan.repo.as_path());
        let _guard = lock.lock().await;
        self.create_locked(plan, after_branch).await
    }

    /// One lock per repository, keyed by its common git dir, so the main working tree and its
    /// linked worktrees (which share `.git/worktrees`) take the same lock. Falls back to the
    /// top level when the common dir cannot be read.
    fn repo_lock(&self, repo: &Path) -> Arc<tokio::sync::Mutex<()>> {
        let key = path_key(&common_dir(repo).unwrap_or_else(|| repo.to_path_buf()));
        let mut locks = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        locks.entry(key).or_default().clone()
    }

    /// Everything after validation; runs under the repository lock.
    async fn create_locked(
        &self,
        plan: &WorktreePlan,
        after_branch: &mut (dyn FnMut() + Send),
    ) -> Result<CreatedWorktree, WorktreeError> {
        let branch_ref = format!("refs/heads/{}", plan.branch);

        // 1. The commit the new branch starts at.
        let head = self
            .git
            .run(
                &plan.repo,
                &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
                TIMEOUT_DEFAULT,
            )
            .await?;
        if head.status != 0 {
            return Err(WorktreeError::NoCommits);
        }
        let head_sha = parse_sha(&head.stdout).ok_or_else(|| WorktreeError::GitFailed {
            detail: "HEAD did not resolve to a commit id".to_string(),
            undo: NOTHING_CHANGED.to_string(),
        })?;

        // 2. What Git has registered already.
        let records = self.registered(&plan.repo).await?;
        if let Some(rec) = records.iter().find(|r| same_path(&r.path, &plan.path)) {
            if rec.branch.as_deref() != Some(branch_ref.as_str()) {
                return Err(WorktreeError::Orphan {
                    path: plan.path.clone(),
                });
            }
            if !self.still_in_place(&plan.path) {
                return Err(WorktreeError::GitFailed {
                    detail: "this task's worktree is registered, but its folder is missing, \
                             moved or replaced by a link"
                        .to_string(),
                    undo: format!(
                        "{NOTHING_CHANGED}; inspect {} manually",
                        plan.path.display()
                    ),
                });
            }
            let base_sha = self.branch_tip(plan, &branch_ref).await?;
            return Ok(CreatedWorktree {
                plan: plan.clone(),
                base_sha,
                reused_existing_branch: false,
                already_existed: true,
            });
        }
        if records
            .iter()
            .any(|r| r.branch.as_deref() == Some(branch_ref.as_str()))
        {
            return Err(WorktreeError::BranchInUse);
        }
        match std::fs::symlink_metadata(&plan.path) {
            Ok(_) => {
                return Err(WorktreeError::Orphan {
                    path: plan.path.clone(),
                })
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(GitError::Io(e.kind()).into()),
        }

        // 3. The root, checked again right before it is used: before `create_dir_all` (a link
        //    on the existing part would otherwise receive the new directories) and after it.
        check_root(&self.sources, &self.root)?;
        std::fs::create_dir_all(&self.root).map_err(|e| GitError::Io(e.kind()))?;
        check_root(&self.sources, &self.root)?;

        // 4. Branch first (WT-2).
        let created_branch = if self.branch_exists(plan, &branch_ref).await? {
            false
        } else {
            match self
                .git
                .run(
                    &plan.repo,
                    &["branch", "--no-track", &plan.branch, &head_sha],
                    TIMEOUT_DEFAULT,
                )
                .await
            {
                Ok(out) if out.status == 0 => true,
                Ok(out) => {
                    return Err(WorktreeError::GitFailed {
                        detail: exit_detail(&out),
                        undo: NOTHING_CHANGED.to_string(),
                    })
                }
                Err(e) => {
                    let undo = if may_have_run(&e) {
                        format!(
                            "the branch {} may or may not have been created; nothing was \
                             deleted, and a retry reuses it",
                            plan.branch
                        )
                    } else {
                        NOTHING_CHANGED.to_string()
                    };
                    return Err(WorktreeError::GitFailed {
                        detail: e.to_string(),
                        undo,
                    });
                }
            }
        };
        let base_sha = if created_branch {
            head_sha
        } else {
            self.branch_tip(plan, &branch_ref).await?
        };

        after_branch();

        // 5. Then the worktree.
        let path = plan.path.to_str().ok_or(GitError::BadArgument)?;
        let failure = match self
            .git
            .run(
                &plan.repo,
                &["worktree", "add", path, &plan.branch],
                TIMEOUT_CHECKOUT,
            )
            .await
        {
            Ok(out) if out.status == 0 => None,
            Ok(out) => Some((exit_detail(&out), is_symlink_permission_error(&out.stderr))),
            Err(e) => Some((e.to_string(), false)),
        };
        if let Some((detail, symlink_refused)) = failure {
            let undo = self
                .undo_failed_create(plan, &branch_ref, &base_sha, created_branch)
                .await;
            return Err(if symlink_refused {
                WorktreeError::SymlinkNotPermitted { undo }
            } else {
                WorktreeError::GitFailed { detail, undo }
            });
        }

        // 6. Verify: in place, and registered for this branch.
        let registered = match self.registered(&plan.repo).await {
            Ok(records) => records.iter().any(|r| {
                same_path(&r.path, &plan.path) && r.branch.as_deref() == Some(branch_ref.as_str())
            }),
            Err(_) => false,
        };
        if !registered || !self.still_in_place(&plan.path) {
            return Err(WorktreeError::GitFailed {
                detail: "git did not register the expected worktree and branch, or the folder \
                         moved or became a link"
                    .to_string(),
                undo: LEFT_IN_PLACE.to_string(),
            });
        }
        Ok(CreatedWorktree {
            plan: plan.clone(),
            base_sha,
            reused_existing_branch: !created_branch,
            already_existed: false,
        })
    }

    /// Undoes only what this attempt created (WT-2): the branch, by compare-and-delete, and only
    /// when no worktree uses it or the target path. Never deletes a folder, never removes or
    /// prunes a worktree, never force-deletes a branch. Returns what was done, for the user.
    async fn undo_failed_create(
        &self,
        plan: &WorktreePlan,
        branch_ref: &str,
        base_sha: &str,
        created_branch: bool,
    ) -> String {
        let branch = &plan.branch;
        let path = plan.path.display();
        let records = match self.registered(&plan.repo).await {
            Ok(records) => records,
            Err(_) => {
                return format!(
                    "could not re-read worktree state; branch {branch} and folder {path} kept \
                     for manual inspection"
                )
            }
        };
        if records
            .iter()
            .any(|r| r.branch.as_deref() == Some(branch_ref) || same_path(&r.path, &plan.path))
        {
            return format!(
                "a worktree uses branch {branch} or is registered at {path}; branch and folder \
                 kept for manual inspection"
            );
        }
        let folder = if std::fs::symlink_metadata(&plan.path).is_ok() {
            format!("unregistered folder {path} kept for manual inspection")
        } else {
            "no folder was left".to_string()
        };
        if !created_branch {
            return format!("branch {branch} existed before this attempt and was kept; {folder}");
        }
        let deleted = self
            .git
            .run(
                &plan.repo,
                &["update-ref", "-d", branch_ref, base_sha],
                TIMEOUT_DEFAULT,
            )
            .await;
        match deleted {
            Ok(out) if out.status == 0 => format!("branch {branch} deleted; {folder}"),
            _ => format!("branch {branch} kept because it moved or could not be deleted; {folder}"),
        }
    }

    /// `plan` must be one this manager would produce: the repository still approved, the names
    /// derived from one slug, the path directly below this root.
    fn check_plan(&self, plan: &WorktreePlan) -> Result<(), WorktreeError> {
        let repo = plan.repo.as_path().to_str().ok_or(GitError::BadArgument)?;
        match self.sources.check(repo, None, PathIntent::Read) {
            ScopeDecision::Allow(p) if same_path(p.as_path(), plan.repo.as_path()) => {}
            ScopeDecision::Allow(_) | ScopeDecision::Ask(_) => {
                return Err(WorktreeError::Scope(DenyReason::OutsideRoots))
            }
            ScopeDecision::Deny(reason) => return Err(WorktreeError::Scope(reason)),
        }
        let slug = plan
            .branch
            .strip_prefix(BRANCH_PREFIX)
            .filter(|s| s.len() == SLUG_LEN && s.bytes().all(is_lower_hex))
            .ok_or(GitError::BadArgument)?;
        check_ref_arg(&plan.branch)?;
        if plan.path != self.root.join(format!("{FOLDER_PREFIX}{slug}")) {
            return Err(GitError::BadArgument.into());
        }
        Ok(())
    }

    /// The canonical top level of the repository containing `start`
    /// (`git rev-parse --show-toplevel`), checked against the source roots again: it can lie
    /// above an approved subdirectory.
    async fn top_level(&self, start: &ScopedPath) -> Result<ScopedPath, WorktreeError> {
        if !start.as_path().is_dir() {
            return Err(WorktreeError::NotARepository);
        }
        let out = match self
            .git
            .run(start, &["rev-parse", "--show-toplevel"], TIMEOUT_DEFAULT)
            .await
        {
            Ok(out) if out.status == 0 => out,
            Ok(_) | Err(GitError::Failed { .. }) => return Err(WorktreeError::NotARepository),
            Err(e) => return Err(e.into()),
        };
        let top = String::from_utf8(out.stdout).map_err(|_| WorktreeError::NotARepository)?;
        let top = top.trim_end_matches(['\r', '\n']);
        if top.is_empty() {
            return Err(WorktreeError::NotARepository);
        }
        let top = dunce::canonicalize(top).map_err(|_| WorktreeError::NotARepository)?;
        self.allowed(top.to_str().ok_or(WorktreeError::NotARepository)?)
    }

    fn allowed(&self, input: &str) -> Result<ScopedPath, WorktreeError> {
        match self.sources.check(input, None, PathIntent::Read) {
            ScopeDecision::Allow(p) => Ok(p),
            ScopeDecision::Deny(reason) => Err(WorktreeError::Scope(reason)),
            // A missing parent chain is not a repository; an 8.3 short name would need a user
            // approval this API cannot ask for (pass the long path instead).
            ScopeDecision::Ask(_) => Err(WorktreeError::NotARepository),
        }
    }

    async fn registered(&self, repo: &ScopedPath) -> Result<Vec<Registered>, GitError> {
        let out = self
            .git
            .run_ok(
                repo,
                &["worktree", "list", "--porcelain", "-z"],
                TIMEOUT_DEFAULT,
            )
            .await?;
        Ok(parse_porcelain_z(&out.stdout))
    }

    async fn branch_exists(
        &self,
        plan: &WorktreePlan,
        branch_ref: &str,
    ) -> Result<bool, WorktreeError> {
        let out = self
            .git
            .run(
                &plan.repo,
                &["show-ref", "--verify", "--quiet", branch_ref],
                TIMEOUT_DEFAULT,
            )
            .await?;
        match out.status {
            0 => Ok(true),
            1 => Ok(false),
            status => Err(GitError::Failed {
                status,
                stderr: out.stderr,
            }
            .into()),
        }
    }

    async fn branch_tip(
        &self,
        plan: &WorktreePlan,
        branch_ref: &str,
    ) -> Result<String, WorktreeError> {
        let out = self
            .git
            .run_ok(
                &plan.repo,
                &["rev-parse", "--verify", "--quiet", branch_ref],
                TIMEOUT_DEFAULT,
            )
            .await?;
        parse_sha(&out.stdout).ok_or_else(|| WorktreeError::GitFailed {
            detail: format!("{branch_ref} did not resolve to a commit id"),
            undo: NOTHING_CHANGED.to_string(),
        })
    }

    /// The folder exists, its canonical path is the planned path (no link on the way) and its
    /// parent is this root.
    fn still_in_place(&self, path: &Path) -> bool {
        let Ok(real) = dunce::canonicalize(path) else {
            return false;
        };
        real.is_dir()
            && same_path(&real, path)
            && real.parent().is_some_and(|p| same_path(p, &self.root))
    }
}

/// The first 12 lowercase hex characters of `sha256(task_id)`.
pub fn slug_for_task(task_id: &TaskId) -> String {
    let digest = Sha256::digest(task_id.as_str().as_bytes());
    digest
        .as_slice()
        .iter()
        .take(SLUG_LEN / 2)
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Validates a worktree root and returns it with its existing part canonical. See
/// [`WorktreeManager::new`].
fn check_root(sources: &WorkspaceScope, root: &Path) -> Result<PathBuf, WorktreeError> {
    if !root.is_absolute() {
        return Err(WorktreeError::Scope(DenyReason::NotAbsolute));
    }
    if root.components().any(|c| c == Component::ParentDir) {
        return Err(WorktreeError::Scope(DenyReason::ParentEscapesRoot));
    }
    if root.to_str().is_none() {
        return Err(GitError::BadArgument.into());
    }
    match std::fs::symlink_metadata(root) {
        Ok(meta) if meta.file_type().is_symlink() => return Err(WorktreeError::RootIsLink),
        Ok(meta) if !meta.is_dir() => return Err(GitError::Io(ErrorKind::NotADirectory).into()),
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(GitError::Io(e.kind()).into()),
    }
    // A link (symlink, junction) anywhere on the existing part makes the canonical form differ.
    let resolved = resolve_existing(root)?;
    if !same_path(&resolved, root) {
        return Err(WorktreeError::RootIsLink);
    }
    if overlaps(sources, &resolved)? {
        return Err(WorktreeError::RootOverlap);
    }
    Ok(resolved)
}

/// Canonicalizes the deepest existing ancestor and appends the missing components again.
fn resolve_existing(path: &Path) -> Result<PathBuf, WorktreeError> {
    let mut existing = path.to_path_buf();
    let mut missing: Vec<OsString> = Vec::new();
    loop {
        match std::fs::symlink_metadata(&existing) {
            Ok(_) => break,
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(GitError::Io(e.kind()).into()),
        }
        match existing.file_name() {
            Some(name) => missing.push(name.to_os_string()),
            None => return Err(GitError::Io(ErrorKind::NotFound).into()),
        }
        existing.pop();
    }
    // A dangling link fails here.
    let mut resolved = dunce::canonicalize(&existing).map_err(|_| WorktreeError::RootIsLink)?;
    for name in missing.into_iter().rev() {
        resolved.push(name);
    }
    Ok(resolved)
}

/// Whether the root is inside a source root or a source root is inside the root (or they are
/// equal), decided by the P4-1 scope check in both directions. Fails closed: a source root the
/// check cannot judge counts as overlapping.
fn overlaps(sources: &WorkspaceScope, root: &Path) -> Result<bool, WorktreeError> {
    let root_str = root.to_str().ok_or(GitError::BadArgument)?;
    match sources.check(root_str, None, PathIntent::Read) {
        // Inside a source root (an ask is only given after containment was established).
        ScopeDecision::Allow(_) | ScopeDecision::Ask(_) => return Ok(true),
        ScopeDecision::Deny(DenyReason::OutsideRoots | DenyReason::ResolvesOutsideRoots) => {}
        // The root itself is not a usable path (device name, trailing dot, ...).
        ScopeDecision::Deny(reason) => return Err(WorktreeError::Scope(reason)),
    }
    // Source roots exist, so one inside the root needs the root to exist too.
    if std::fs::symlink_metadata(root).is_err() {
        return Ok(false);
    }
    let Ok(inner) = WorkspaceScope::new(&[root.to_path_buf()]) else {
        return Ok(true);
    };
    for source in sources.roots() {
        let Some(source) = source.to_str() else {
            return Ok(true);
        };
        match inner.check(source, None, PathIntent::Read) {
            ScopeDecision::Deny(DenyReason::OutsideRoots | DenyReason::ResolvesOutsideRoots) => {}
            _ => return Ok(true),
        }
    }
    Ok(false)
}

/// The common git dir of the repository whose top level is `top`, used only as a lock key:
/// `<top>/.git` for a main working tree; for a linked worktree (a `.git` file `gitdir: <dir>`)
/// the directory named by `<dir>/commondir` (or `<dir>` itself when it has none, as for a
/// submodule). Paths are joined and normalized lexically; nothing is canonicalized, and a
/// network path (two leading separators in any mix: `\\`, `//`, `\/`, `/\`) is never opened.
/// `None` when anything is unexpected.
fn common_dir(top: &Path) -> Option<PathBuf> {
    fn resolve(base: &Path, value: &str) -> Option<PathBuf> {
        let value = value.trim();
        let mut lead = value.chars();
        let unc_like = matches!(
            (lead.next(), lead.next()),
            (Some('/' | '\\'), Some('/' | '\\'))
        );
        if value.is_empty() || unc_like {
            return None;
        }
        let p = Path::new(value);
        Some(if p.is_absolute() {
            p.to_path_buf()
        } else {
            base.join(p)
        })
    }
    let dot_git = top.join(".git");
    let meta = std::fs::symlink_metadata(&dot_git).ok()?;
    if meta.is_dir() {
        return Some(normalize(&dot_git));
    }
    if !meta.is_file() || meta.len() > 4096 {
        return None;
    }
    let text = std::fs::read_to_string(&dot_git).ok()?;
    let gitdir = resolve(top, text.lines().next()?.strip_prefix("gitdir:")?)?;
    let common = match std::fs::read_to_string(gitdir.join("commondir")) {
        Ok(c) => resolve(&gitdir, c.lines().next()?)?,
        Err(e) if e.kind() == ErrorKind::NotFound => gitdir,
        Err(_) => return None,
    };
    Some(normalize(&common))
}

/// Removes `.` and folds `..` lexically (for lock keys only, never for access decisions).
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Comparison key: one entry per component; case-folded on Windows (WT-9), where `/` is a
/// separator too. `.` components are dropped.
fn path_key(path: &Path) -> Vec<OsString> {
    path.components()
        .filter(|c| *c != Component::CurDir)
        .map(|c| fold(c.as_os_str()))
        .collect()
}

#[cfg(windows)]
fn fold(s: &std::ffi::OsStr) -> OsString {
    OsString::from(s.to_string_lossy().to_lowercase())
}

#[cfg(not(windows))]
fn fold(s: &std::ffi::OsStr) -> OsString {
    s.to_os_string()
}

fn same_path(a: &Path, b: &Path) -> bool {
    path_key(a) == path_key(b)
}

fn is_lower_hex(b: u8) -> bool {
    matches!(b, b'0'..=b'9' | b'a'..=b'f')
}

/// 40 or 64 lowercase hex characters (trailing newline removed).
fn parse_sha(stdout: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(stdout)
        .ok()?
        .trim_end_matches(['\r', '\n']);
    GitSha::parse(text).ok().map(|sha| sha.as_str().to_string())
}

fn exit_detail(out: &GitOutput) -> String {
    format!("git exited with {}: {}", out.status, out.stderr)
}

/// True when Git's stderr says a symbolic link could not be created for lack of permission.
/// `stderr` is [`GitOutput`]'s (one line, cut to its first characters), so each `error:` part is
/// looked at on its own; a message cut before its reason does not count.
pub(crate) fn is_symlink_permission_error(stderr: &str) -> bool {
    stderr
        .split("fatal: ")
        .flat_map(|part| part.split("error: "))
        .any(|message| {
            message.starts_with("unable to create symlink ")
                && message.trim_end().ends_with(": Permission denied")
        })
}

/// Whether a failed run may have started git (so its effect is unknown).
fn may_have_run(e: &GitError) -> bool {
    matches!(
        e,
        GitError::Timeout(_)
            | GitError::OutputTooLarge
            | GitError::ConfigChangedDuringRun(_)
            | GitError::Io(_)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// P5-2 review: a gitfile value starting with two separators in any mix is a network path
    /// and is never opened (the lock key falls back to the top level).
    #[test]
    fn common_dir_refuses_mixed_separator_unc() {
        let top = tempfile::Builder::new()
            .prefix("agent dock 測試-")
            .tempdir()
            .unwrap();
        for value in [
            "\\\\agentdock.invalid\\share\\gitdir",
            "//agentdock.invalid/share/gitdir",
            "\\/agentdock.invalid/share/gitdir",
            "/\\agentdock.invalid\\share\\gitdir",
        ] {
            std::fs::write(top.path().join(".git"), format!("gitdir: {value}\n")).unwrap();
            assert_eq!(common_dir(top.path()), None, "{value}");
        }
        // A plain relative gitdir still resolves.
        std::fs::write(top.path().join(".git"), "gitdir: sub/gitdir\n").unwrap();
        assert_eq!(
            common_dir(top.path()),
            Some(top.path().join("sub").join("gitdir"))
        );
    }

    /// stderr of `git worktree add` as [`GitOutput`] holds it, recorded with git
    /// 2.45.0.windows.1 (Developer Mode off, `core.symlinks=true`).
    const RECORDED: &str = "Preparing worktree (checking out 'agentdock/task-0123456789ab') \
        error: unable to create symlink link: Permission denied \
        fatal: Could not reset index file to revision 'HEAD'.";

    #[test]
    fn symlink_permission_stderr_classified() {
        assert!(is_symlink_permission_error(RECORDED));
        for link in ["a folder/a link", "連結/x"] {
            let stderr = RECORDED.replace("symlink link:", &format!("symlink {link}:"));
            assert!(is_symlink_permission_error(&stderr), "{stderr}");
        }
        for unrelated in [
            "",
            "fatal: 'x' already exists",
            // Another reason, also next to a permission error of an ordinary file.
            "error: unable to create symlink link: File name too long \
             error: unable to create file a.txt: Permission denied \
             fatal: Could not reset index file to revision 'HEAD'.",
            "error: unable to create file symlink: Permission denied",
            "error: unable to create symlink link: Permission",
        ] {
            assert!(!is_symlink_permission_error(unrelated), "{unrelated}");
        }
    }
}
