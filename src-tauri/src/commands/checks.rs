//! Check commands (P6-2, issue #10; UX-64, UX-67, UX-80): the Checks tab's view of the checks
//! AgentDock itself ran, their redacted logs, and the user's "run again" / "cancel".
//!
//! **There is deliberately no command that accepts a check result** (state, exit code, log):
//! results are written only by `CheckService` (P6-1b) after it ran the command itself. What an
//! agent says in chat never reaches this module.
//!
//! IPC-only values (CONVENTIONS §0 rule 10 (a)): the `CheckView` shape and the error codes of
//! [`checks_error_code`]; both are mirrored to TS by `tests/fixtures/ipc/check_view.json`
//! (`src/ipc/checks.ts`, `src/components/ChecksPanel.tsx`). `CheckView::state` and `origin` are
//! the schema's `CheckState` / `CheckOrigin` (`/$defs/CheckState`, `/$defs/CheckOrigin`).
//!
//! Deviation from the packet text: one `CheckService` owns a single `WorktreeManager`, whose root
//! and source scope belong to one repository (the same per-repository manager `changes.rs`
//! builds), so `Ready` cannot hold one service at startup. [`ChecksRuntime`] builds the service
//! of a repository on first use and keeps it (so the per-service limits keep working). Since
//! P8-3a a2-1 "run again" and "cancel" go through the task service, which owns the one run per
//! task and its cancellation.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use agentdock_core::{CheckId, EventBody, EventEnvelope, TaskId, TaskState};
use agentdock_integrations::git::{Git, GitError};
use agentdock_integrations::worktree::{WorktreeError, WorktreeManager};
use agentdock_orchestrator::checks::{CheckService, CheckServiceError};
use agentdock_orchestrator::tasks::{VerifyHold, WORKTREE_CHANGED_AFTER_CHECKS};
use agentdock_orchestrator::{ProjectUnavailable, PublishError, TaskError};
use agentdock_policy::path_scope::{DenyReason, PathIntent, ScopeDecision, WorkspaceScope};
use agentdock_store::Store;
use serde::Serialize;

use super::{when_ready, IpcError};
use crate::state::{AppState, Ready};

/// Rows `checks_list` returns at most (newest first).
pub const MAX_CHECKS: usize = 50;
/// The log is shown from its end: this many bytes at most.
pub const LOG_TAIL_BYTES: u64 = 256 * 1024;
/// The empty hooks directory the P5-1 wrapper points `core.hooksPath` at (same as `changes.rs`).
const HOOKS_DIR: &str = "git-empty-hooks";
/// Events read per page while looking for a task's check events.
const PAGE: usize = 500;

/// One check row as the Checks tab shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckView {
    pub check_id: String,
    pub name: String,
    /// `local` | `ci`.
    pub origin: String,
    /// `CheckState` snake_case, includes `running`.
    pub state: String,
    /// Already redacted (from `check.started`); display only, never executed.
    pub command: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// RFC 3339.
    pub started_at: String,
    pub has_log: bool,
}

/// The end of a check log (redacted when it was stored).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckLog {
    pub text: String,
    pub truncated: bool,
}

/// The per-repository services the commands share (a field of [`Ready`]).
#[derive(Default)]
pub struct ChecksRuntime {
    /// One entry per repository (the key is the project's `local_path`). The task service
    /// (`commands::tasks`) uses the same entry, so checks run by the Checks tab and by a task
    /// share one `CheckService` and one `WorktreeManager`.
    services: Mutex<HashMap<String, RepoServices>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The stable IPC code of every `CheckServiceError` variant (exhaustive: a new variant fails to
/// compile until it has a code).
pub fn checks_error_code(err: &CheckServiceError) -> &'static str {
    match err {
        CheckServiceError::WrongState | CheckServiceError::Busy | CheckServiceError::Cancelled => {
            "conflict"
        }
        CheckServiceError::UnknownCheck => "unknown_check",
        CheckServiceError::WorktreeNotReady(_) => "worktree_not_ready",
        CheckServiceError::Config(_) => "checks_config_invalid",
        CheckServiceError::Internal(_) | CheckServiceError::Store(_) => "internal",
    }
}

/// Every code a Checks command can answer besides the startup gate's (`starting`,
/// `startup_failed`); `tests/fixtures/ipc/check_view.json` `error_codes` lists exactly these.
pub const ERROR_CODES: &[&str] = &[
    "not_found",
    "conflict",
    "unknown_check",
    "worktree_not_ready",
    "checks_config_invalid",
    "git_unavailable",
    "log_unavailable",
    "internal",
    "worktree_changed_after_checks",
];

fn error(code: &str, message: &str) -> IpcError {
    IpcError {
        code: code.to_string(),
        message: message.to_string(),
    }
}

fn not_found() -> IpcError {
    error("not_found", "unknown task or check")
}

fn internal() -> IpcError {
    error("internal", "the checks could not be read")
}

fn service_error(err: &CheckServiceError) -> IpcError {
    let message = match err {
        CheckServiceError::WrongState => "task is not verifying",
        CheckServiceError::Busy => "a check is already running for this task",
        CheckServiceError::Cancelled => "the check run was cancelled",
        CheckServiceError::UnknownCheck => "unknown check name",
        CheckServiceError::WorktreeNotReady(_) => "the task's worktree is not ready",
        CheckServiceError::Config(_) => "checks.json is not valid",
        // The text of these may name paths or database details.
        CheckServiceError::Internal(_) | CheckServiceError::Store(_) => "the check run failed",
    };
    error(checks_error_code(err), message)
}

fn task_id(id: &str) -> Result<TaskId, IpcError> {
    TaskId::parse(id).map_err(|_| not_found())
}

/// The task's checks, newest first, at most [`MAX_CHECKS`].
#[tauri::command]
pub async fn checks_list(
    state: tauri::State<'_, AppState>,
    task_id: String,
) -> Result<Vec<CheckView>, IpcError> {
    checks_list_in(&state, task_id).await
}

/// Body of `checks_list`.
pub(crate) async fn checks_list_in(
    state: &AppState,
    task: String,
) -> Result<Vec<CheckView>, IpcError> {
    let ready = state.ready()?;
    let task = task_id(&task)?;
    when_ready(state, move || list_checks(&ready.store, &task)).await
}

/// Starts every configured check of the task in the background (`CheckService::run_all`: every
/// check runs unless the run is cancelled; the task moves to `review` only when each one passed).
/// The task must be `verifying` with a clean worktree; the user's click is the only trigger.
#[tauri::command]
pub async fn checks_run(
    state: tauri::State<'_, AppState>,
    task_id: String,
) -> Result<(), IpcError> {
    checks_run_in(&state, task_id, &host_path_dirs()).await
}

/// Why the task's passed checks did not move it to `review` (`None`: no such reason now). Reads
/// the orchestrator's in-memory hold; nothing is written.
#[tauri::command]
pub async fn checks_hold(
    state: tauri::State<'_, AppState>,
    task_id: String,
) -> Result<Option<VerifyHold>, IpcError> {
    checks_hold_in(&state, task_id).await
}

/// Body of `checks_hold`.
pub(crate) async fn checks_hold_in(
    state: &AppState,
    task: String,
) -> Result<Option<VerifyHold>, IpcError> {
    let ready = state.ready()?;
    let task = task_id(&task)?;
    ready.tasks.verify_hold(&task).await.map_err(|e| match e {
        TaskError::NotFound => not_found(),
        _ => internal(),
    })
}

/// Cancels the check of the task that is running now (nothing happens when none is).
#[tauri::command]
pub async fn checks_cancel(
    state: tauri::State<'_, AppState>,
    task_id: String,
) -> Result<(), IpcError> {
    checks_cancel_in(&state, task_id).await
}

/// The last [`LOG_TAIL_BYTES`] of the check's log. The check must belong to the task and the
/// artifact path must lie inside the artifact root.
#[tauri::command]
pub async fn check_log(
    state: tauri::State<'_, AppState>,
    task_id: String,
    check_id: String,
) -> Result<CheckLog, IpcError> {
    check_log_in(&state, task_id, check_id).await
}

/// Body of `check_log`.
pub(crate) async fn check_log_in(
    state: &AppState,
    task: String,
    check: String,
) -> Result<CheckLog, IpcError> {
    let ready = state.ready()?;
    let (task, check) = (
        task_id(&task)?,
        CheckId::parse(&check).map_err(|_| not_found())?,
    );
    when_ready(state, move || read_log(&ready, &task, &check)).await
}

/// Body of `checks_cancel`.
pub(crate) async fn checks_cancel_in(state: &AppState, task: String) -> Result<(), IpcError> {
    let ready = state.ready()?;
    ready.tasks.cancel_checks(&task_id(&task)?);
    Ok(())
}

/// Body of `checks_run`. `path_dirs` is where git is looked for (injected by tests).
pub(crate) async fn checks_run_in(
    state: &AppState,
    task: String,
    path_dirs: &[PathBuf],
) -> Result<(), IpcError> {
    let ready = state.ready()?;
    let task = task_id(&task)?;
    // Cheap refusals first; the service checks the state again in the transaction that writes
    // `check.started`.
    let store = Arc::clone(&ready.store);
    let id = task.clone();
    when_ready(state, move || task_repo(&store, &id)).await?;
    // P8-3a a2-1: the run goes through the task service, which allows one run per task and
    // moves the task to `review` when every check passed.
    super::tasks::ensure_task_project(&ready, &task, path_dirs).await?;
    ready
        .tasks
        .rerun_checks(&task)
        .await
        .map_err(|e| rerun_error(&e))
}

/// The Checks tab's codes for a refused run (`conflict`: not `verifying`, or a run is on).
fn rerun_error(e: &TaskError) -> IpcError {
    match e {
        TaskError::Transition(_) => service_error(&CheckServiceError::WrongState),
        TaskError::ChecksRunning => service_error(&CheckServiceError::Busy),
        TaskError::WorktreeChangedAfterChecks => error(
            WORKTREE_CHANGED_AFTER_CHECKS,
            "the worktree has changes; see the reason on the Checks tab",
        ),
        TaskError::Publish(PublishError::WorktreeNotReady) => error(
            "worktree_not_ready",
            "the task's worktree is not on its branch or is not ready; see the Checks tab",
        ),
        TaskError::NotFound => not_found(),
        TaskError::ProjectUnavailable => {
            error("worktree_not_ready", "the task's project has no repository")
        }
        TaskError::Checks(e) => service_error(e),
        TaskError::BadObjective
        | TaskError::AdapterUnavailable
        | TaskError::AdapterNotAllowed
        | TaskError::AdapterTermsUnconfirmed
        | TaskError::CommitMessageRequired
        | TaskError::CommittedStillDirty
        | TaskError::Uninterruptible
        | TaskError::NoLiveTurn
        | TaskError::Worktree(_)
        | TaskError::Session(_)
        | TaskError::Publish(_)
        | TaskError::Store(_)
        | TaskError::Approval(_)
        | TaskError::UnverifiedItems { .. }
        | TaskError::ReviewerRunning { .. }
        | TaskError::NoMergeableVerdict
        | TaskError::CommitAlreadyPushed
        | TaskError::OperationUnreconciled
        | TaskError::CiNotAccepted { .. }
        | TaskError::Guard(_) => error("internal", "the check run failed"),
    }
}

/// `Ok(repo)` for a `verifying` task; `not_found` / `conflict` otherwise.
fn task_repo(store: &Store, task: &TaskId) -> Result<String, IpcError> {
    let row = store
        .task(task)
        .map_err(|_| internal())?
        .ok_or_else(not_found)?;
    if row.state != TaskState::Verifying {
        return Err(service_error(&CheckServiceError::WrongState));
    }
    let repo: Option<String> = store
        .transact(|tx| {
            Ok(tx.sql().query_row(
                "SELECT (SELECT local_path FROM projects WHERE project_id = ?1 \
                 AND removed_at IS NULL)",
                [row.project_id.as_str()],
                |r| r.get(0),
            )?)
        })
        .map_err(|_| internal())?;
    repo.ok_or_else(|| error("worktree_not_ready", "the task's project has no repository"))
}

/// What one repository's commands share.
#[derive(Clone)]
pub(crate) struct RepoServices {
    pub(crate) git: Git,
    pub(crate) worktrees: Arc<WorktreeManager>,
    pub(crate) checks: CheckService,
}

/// Why the services of a repository cannot be built.
#[derive(Debug)]
pub(crate) enum RepoSetupError {
    /// No Git that AgentDock can use.
    Git(GitError),
    Folder(DenyReason),
    Worktrees(WorktreeError),
}

impl RepoSetupError {
    /// The reason a task of this repository's project fails with. The detail is redacted when the
    /// task failure is written.
    pub(crate) fn project_unavailable(&self) -> ProjectUnavailable {
        match self {
            Self::Git(e) => ProjectUnavailable::Git {
                detail: e.to_string(),
            },
            Self::Folder(DenyReason::RootMissing) => ProjectUnavailable::Repository {
                detail: "the project folder is missing or is not a folder".to_owned(),
            },
            Self::Folder(reason) => ProjectUnavailable::Repository {
                detail: format!("the project folder is not allowed: {reason:?}"),
            },
            Self::Worktrees(e) => ProjectUnavailable::Repository {
                detail: e.to_string(),
            },
        }
    }
}

impl From<RepoSetupError> for IpcError {
    fn from(e: RepoSetupError) -> Self {
        match e {
            RepoSetupError::Git(GitError::NotFound | GitError::TooOld { .. }) => {
                error("git_unavailable", "Git is not available")
            }
            RepoSetupError::Git(_) | RepoSetupError::Folder(_) | RepoSetupError::Worktrees(_) => {
                error("worktree_not_ready", "the task's worktree is not ready")
            }
        }
    }
}

/// The services of `repo`, built on first use.
pub(crate) async fn repo_services(
    ready: &Arc<Ready>,
    repo: &str,
    path_dirs: &[PathBuf],
) -> Result<RepoServices, RepoSetupError> {
    if let Some(services) = lock(&ready.checks.services).get(repo) {
        return Ok(services.clone());
    }
    let git = Git::discover(
        None,
        path_dirs,
        ready.data_dir.join(HOOKS_DIR),
        Arc::clone(&ready.redactor),
    )
    .await
    .map_err(RepoSetupError::Git)?;
    let sources = WorkspaceScope::new(&[PathBuf::from(repo)]).map_err(RepoSetupError::Folder)?;
    let top = sources
        .roots()
        .first()
        .cloned()
        .ok_or(RepoSetupError::Folder(DenyReason::RootMissing))?;
    let manager = WorktreeManager::new(git.clone(), sources, WorktreeManager::default_root(&top))
        .map_err(RepoSetupError::Worktrees)?;
    let known = repo.to_owned();
    let worktrees = Arc::new(manager);
    let checks = CheckService::new(
        Arc::clone(&ready.store),
        Arc::clone(&ready.artifacts),
        Arc::clone(&ready.redactor),
        Arc::clone(&worktrees),
        git.clone(),
        ready.data_dir.join(crate::bootstrap::CHECKS_FILE_NAME),
        // The project → repository mapping: the repository this service was built for.
        Arc::new(move |_| Some(known.clone())),
    );
    let built = RepoServices {
        git,
        worktrees,
        checks,
    };
    Ok(lock(&ready.checks.services)
        .entry(repo.to_owned())
        .or_insert(built)
        .clone())
}

/// What the event log says about one check.
#[derive(Default)]
struct Logged {
    command: Vec<String>,
    started_at: String,
    duration_ms: Option<u64>,
    artifact: Option<agentdock_core::payload::common::ArtifactRef>,
}

/// The `check.started` / `check.finished` events of `task` from `from_seq` on, by check id. The
/// projection keeps neither the command, the duration nor the artifact.
fn logged_checks(
    store: &Store,
    task: &TaskId,
    from_seq: u64,
) -> Result<BTreeMap<String, Logged>, IpcError> {
    let authority = store.authority().clone();
    let mut out: BTreeMap<String, Logged> = BTreeMap::new();
    let mut after = from_seq;
    loop {
        let page = store
            .events_after(&authority, after, PAGE)
            .map_err(|_| internal())?;
        for event in page.iter().filter(|e| e.task_id.as_ref() == Some(task)) {
            collect(&mut out, event);
        }
        match page.last() {
            Some(last) if page.len() == PAGE => after = last.seq,
            _ => return Ok(out),
        }
    }
}

fn collect(out: &mut BTreeMap<String, Logged>, event: &EventEnvelope) {
    match event.body() {
        Ok(EventBody::CheckStarted(p)) => {
            let entry = out.entry(p.check_id.as_str().to_owned()).or_default();
            entry.command = p.command.unwrap_or_default();
            entry.started_at = event.occurred_at.to_string();
        }
        Ok(EventBody::CheckFinished(p)) => {
            let entry = out.entry(p.check_id.as_str().to_owned()).or_default();
            entry.duration_ms = p.duration_ms;
            entry.artifact = p.artifact;
        }
        _ => {}
    }
}

/// The snake_case wire name of a contract enum (its serde form).
fn wire<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(name)) => name,
        _ => String::new(),
    }
}

/// The check rows of `task`, newest first, at most [`MAX_CHECKS`]. An unknown task is
/// `not_found`.
pub fn list_checks(store: &Store, task: &TaskId) -> Result<Vec<CheckView>, IpcError> {
    store
        .task(task)
        .map_err(|_| internal())?
        .ok_or_else(not_found)?;
    let rows = store.checks_of(task).map_err(|_| internal())?;
    let newest: Vec<_> = rows.into_iter().rev().take(MAX_CHECKS).collect();
    let Some(oldest) = newest.last() else {
        return Ok(vec![]);
    };
    let logged = logged_checks(store, task, oldest.started_seq.saturating_sub(1))?;
    Ok(newest
        .into_iter()
        .map(|row| {
            let info = logged.get(row.id.as_str());
            CheckView {
                check_id: row.id.as_str().to_owned(),
                name: row.name,
                origin: wire(&row.origin),
                state: wire(&row.state),
                command: info.map(|l| l.command.clone()).unwrap_or_default(),
                exit_code: row.exit_code,
                duration_ms: info.and_then(|l| l.duration_ms),
                started_at: info.map(|l| l.started_at.clone()).unwrap_or_default(),
                has_log: info.is_some_and(|l| l.artifact.is_some()),
            }
        })
        .collect())
}

/// Reads the log of `check` if it belongs to `task` and its artifact lies inside the artifact
/// root. Nothing is read from the file system before both are confirmed.
pub fn read_log(ready: &Ready, task: &TaskId, check: &CheckId) -> Result<CheckLog, IpcError> {
    let rows = ready.store.checks_of(task).map_err(|_| internal())?;
    let Some(row) = rows.iter().find(|r| r.id == *check) else {
        // Another task's check, or none: the same answer, so no log of another task is leaked.
        return Err(not_found());
    };
    let logged = logged_checks(&ready.store, task, row.started_seq.saturating_sub(1))?;
    let artifact = logged
        .get(check.as_str())
        .and_then(|l| l.artifact.clone())
        .ok_or_else(|| error("log_unavailable", "this check has no log"))?;

    let unavailable = || error("log_unavailable", "the log is not available");
    let scope =
        WorkspaceScope::new(&[ready.artifacts.root().to_path_buf()]).map_err(|_| unavailable())?;
    // The scope's canonical root, not the configured one: on Windows the configured path may be
    // an 8.3 short name or a junction, which the scope compares against its canonical form.
    let root = scope.roots().first().ok_or_else(unavailable)?;
    let joined = root.join(&artifact.path);
    let target = joined.to_str().ok_or_else(unavailable)?;
    let ScopeDecision::Allow(path) = scope.check(target, None, PathIntent::Read) else {
        return Err(unavailable());
    };
    read_tail(path.as_path()).map_err(|_| unavailable())
}

/// The last [`LOG_TAIL_BYTES`] of a file as lossy UTF-8.
fn read_tail(path: &std::path::Path) -> std::io::Result<CheckLog> {
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let start = len.saturating_sub(LOG_TAIL_BYTES);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(LOG_TAIL_BYTES).read_to_end(&mut bytes)?;
    Ok(CheckLog {
        text: String::from_utf8_lossy(&bytes).into_owned(),
        truncated: start > 0,
    })
}

/// AgentDock has no git path setting yet; P5-1's discovery then uses PATH only (as P7-1 does).
pub(crate) fn host_path_dirs() -> Vec<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agentdock_core::payload::task::AutoResumePolicy;
    use agentdock_core::{
        Actor, ActorKind, CheckState, EventEnvelope, ProjectId, Redaction, Timestamp,
    };
    use agentdock_store::NewEvent;

    /// The IPC code and the reason a task keeps for every way a repository's services can fail.
    #[test]
    fn repo_setup_errors_keep_their_reason() {
        let git = |detail: &str| ProjectUnavailable::Git {
            detail: detail.into(),
        };
        let repository = |detail: &str| ProjectUnavailable::Repository {
            detail: detail.into(),
        };
        for (e, code, reason) in [
            (
                RepoSetupError::Git(GitError::NotFound),
                "git_unavailable",
                git("git executable not found"),
            ),
            (
                RepoSetupError::Git(GitError::TooOld {
                    found: "2.20.1".into(),
                }),
                "git_unavailable",
                git("git 2.20.1 is older than the required 2.36"),
            ),
            (
                RepoSetupError::Git(GitError::Timeout(std::time::Duration::from_secs(1))),
                "worktree_not_ready",
                git("git timed out after 1s"),
            ),
            (
                RepoSetupError::Folder(DenyReason::RootMissing),
                "worktree_not_ready",
                repository("the project folder is missing or is not a folder"),
            ),
            (
                RepoSetupError::Folder(DenyReason::NotAbsolute),
                "worktree_not_ready",
                repository("the project folder is not allowed: NotAbsolute"),
            ),
            (
                RepoSetupError::Worktrees(WorktreeError::RootIsLink),
                "worktree_not_ready",
                repository("worktree root is a symlink or junction"),
            ),
        ] {
            assert_eq!(e.project_unavailable(), reason);
            assert_eq!(IpcError::from(e).code, code, "{reason:?}");
        }
    }
    use tauri::async_runtime::block_on;

    fn ready_state(dir: &std::path::Path) -> AppState {
        let state = AppState::default();
        let boot = crate::bootstrap::bootstrap(crate::bootstrap::BootstrapInput {
            data_dir: dir.join("app data"),
            host_env: &[],
            home_dirs: vec![],
            now: Timestamp::now(),
        })
        .unwrap();
        state.set(Ok(Arc::new(boot)));
        state
    }

    /// A task still `queued` (never `verifying`).
    fn queued_task(ready: &Ready) -> TaskId {
        let (project, task) = (ProjectId::generate(), TaskId::generate());
        let now = Timestamp::now();
        ready
            .store
            .transact(|tx| {
                tx.sql().execute(
                    "INSERT INTO projects (project_id, name, local_path, environment_id, \
                     created_at) VALUES (?1, 'p', 'x', 'env_x', ?2)",
                    [project.as_str(), now.to_string().as_str()],
                )?;
                Ok(())
            })
            .unwrap();
        let body = EventBody::TaskCreated(agentdock_core::payload::TaskCreatedPayload {
            objective: "x".into(),
            state: TaskState::Queued,
            issue_url: None,
            branch: None,
            worktree_path: None,
            adapter_id: None,
            auto_resume_policy: AutoResumePolicy {
                on_quota_reset: false,
                on_rate_limit: false,
            },
        });
        let envelope = EventEnvelope::new_live(
            ready.store.authority().clone(),
            Some(project),
            Some(task.clone()),
            None,
            Actor {
                kind: ActorKind::User,
                id: None,
            },
            &body,
            Redaction {
                policy_version: 1,
                applied_rules: vec![],
            },
            now,
            now,
        );
        ready
            .store
            .transact(|tx| tx.append(NewEvent { envelope }))
            .unwrap();
        task
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent dock 測試-checks-cmd-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Every command body refuses before Ready, and "run" refuses a task that is not
    /// `verifying` without starting anything or taking the task's slot.
    #[test]
    fn commands_are_gated_and_run_needs_a_verifying_task() {
        let task = TaskId::generate().as_str().to_owned();
        let check = CheckId::generate().as_str().to_owned();
        let starting = AppState::default();
        assert_eq!(
            block_on(checks_list_in(&starting, task.clone()))
                .unwrap_err()
                .code,
            "starting"
        );
        assert_eq!(
            block_on(checks_run_in(&starting, task.clone(), &[]))
                .unwrap_err()
                .code,
            "starting"
        );
        assert_eq!(
            block_on(checks_cancel_in(&starting, task.clone()))
                .unwrap_err()
                .code,
            "starting"
        );
        assert_eq!(
            block_on(check_log_in(&starting, task, check))
                .unwrap_err()
                .code,
            "starting"
        );

        let dir = temp_dir("run");
        let state = ready_state(&dir);
        let ready = state.ready().unwrap();
        let unknown = TaskId::generate().as_str().to_owned();
        for bad in [unknown.as_str(), "../etc", ""] {
            let err = block_on(checks_run_in(&state, bad.to_owned(), &[])).unwrap_err();
            assert_eq!(err.code, "not_found", "{bad}");
        }
        let queued = queued_task(&ready);
        let err = block_on(checks_run_in(&state, queued.as_str().to_owned(), &[])).unwrap_err();
        assert_eq!(err.code, "conflict");
        assert_eq!(err.message, "task is not verifying");
        assert!(
            !ready.tasks.cancel_checks(&queued),
            "the refused run left a run of the task registered"
        );
        // A cancel for a task without a run is not an error.
        block_on(checks_cancel_in(&state, unknown)).unwrap();
        drop(ready);
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// P2-9a: a removed project's verifying task has no repository to run checks in
    /// (`AND removed_at IS NULL`).
    #[test]
    fn task_repo_refuses_a_removed_project() {
        use agentdock_core::payload::{
            EmptyPayload, ProjectRegisteredPayload, TaskCreatedPayload, TaskStateChangedPayload,
        };
        use agentdock_core::{AuthorityId, TaskTrigger};
        use agentdock_store::OpenOptions;
        let dir = temp_dir("removed");
        let store = Store::open(OpenOptions {
            path: dir.join("events.db"),
            authority: AuthorityId::local(),
        })
        .unwrap();
        let (project, task) = (ProjectId::generate(), TaskId::generate());
        let append = |task: Option<&TaskId>, kind: ActorKind, body: EventBody| {
            let now = Timestamp::now();
            let envelope = EventEnvelope::new_live(
                AuthorityId::local(),
                Some(project.clone()),
                task.cloned(),
                None,
                Actor { kind, id: None },
                &body,
                Redaction {
                    policy_version: 1,
                    applied_rules: vec![],
                },
                now,
                now,
            );
            store
                .transact(|tx| tx.append(NewEvent { envelope }))
                .unwrap();
        };
        let repo = dir.join("repo").to_string_lossy().into_owned();
        append(
            None,
            ActorKind::User,
            EventBody::ProjectRegistered(ProjectRegisteredPayload {
                name: "p".into(),
                local_path: repo.clone(),
                remote_origin: None,
                environment_id: "local".into(),
                default_branch: None,
                policy_tier: None,
                tier_basis: None,
            }),
        );
        append(
            Some(&task),
            ActorKind::User,
            EventBody::TaskCreated(TaskCreatedPayload {
                objective: "x".into(),
                state: TaskState::Queued,
                issue_url: None,
                branch: None,
                worktree_path: None,
                adapter_id: None,
                auto_resume_policy: AutoResumePolicy {
                    on_quota_reset: false,
                    on_rate_limit: false,
                },
            }),
        );
        for (from, to, trigger) in [
            (
                TaskState::Queued,
                TaskState::Preparing,
                TaskTrigger::Scheduled,
            ),
            (
                TaskState::Preparing,
                TaskState::Running,
                TaskTrigger::SessionReady,
            ),
            (
                TaskState::Running,
                TaskState::Verifying,
                TaskTrigger::ImplementationDone,
            ),
        ] {
            append(
                Some(&task),
                ActorKind::Orchestrator,
                EventBody::TaskStateChanged(TaskStateChangedPayload {
                    from,
                    to,
                    trigger,
                    resume_phase: None,
                    return_state: None,
                    approval_id: None,
                    interruption: None,
                    failure: None,
                    checkpoint_id: None,
                    acceptance_ack: None,
                }),
            );
        }
        assert_eq!(task_repo(&store, &task).ok().unwrap(), repo);
        append(
            None,
            ActorKind::User,
            EventBody::ProjectRemoved(EmptyPayload {}),
        );
        let err = task_repo(&store, &task).err().unwrap();
        assert_eq!(err.code, "worktree_not_ready");
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn git_ok(dir: &std::path::Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    /// A registered project at `repo` with a `verifying` task whose worktree exists.
    fn verifying_task_with_worktree(
        ready: &Arc<Ready>,
        repo: &std::path::Path,
    ) -> (ProjectId, TaskId) {
        use agentdock_core::payload::{
            ProjectRegisteredPayload, TaskCreatedPayload, TaskStateChangedPayload,
        };
        use agentdock_core::TaskTrigger;
        let (project, task) = (ProjectId::generate(), TaskId::generate());
        let append = |task: Option<&TaskId>, kind: ActorKind, body: EventBody| {
            let now = Timestamp::now();
            let envelope = EventEnvelope::new_live(
                ready.store.authority().clone(),
                Some(project.clone()),
                task.cloned(),
                None,
                Actor { kind, id: None },
                &body,
                Redaction {
                    policy_version: 1,
                    applied_rules: vec![],
                },
                now,
                now,
            );
            ready
                .store
                .transact(|tx| tx.append(NewEvent { envelope }))
                .unwrap();
        };
        append(
            None,
            ActorKind::User,
            EventBody::ProjectRegistered(ProjectRegisteredPayload {
                name: "p".into(),
                local_path: repo.to_string_lossy().into_owned(),
                remote_origin: None,
                environment_id: "local".into(),
                default_branch: None,
                policy_tier: None,
                tier_basis: None,
            }),
        );
        append(
            Some(&task),
            ActorKind::User,
            EventBody::TaskCreated(TaskCreatedPayload {
                objective: "x".into(),
                state: TaskState::Queued,
                issue_url: None,
                branch: None,
                worktree_path: None,
                adapter_id: None,
                auto_resume_policy: AutoResumePolicy {
                    on_quota_reset: false,
                    on_rate_limit: false,
                },
            }),
        );
        for (from, to, trigger) in [
            (
                TaskState::Queued,
                TaskState::Preparing,
                TaskTrigger::Scheduled,
            ),
            (
                TaskState::Preparing,
                TaskState::Running,
                TaskTrigger::SessionReady,
            ),
            (
                TaskState::Running,
                TaskState::Verifying,
                TaskTrigger::ImplementationDone,
            ),
        ] {
            append(
                Some(&task),
                ActorKind::Orchestrator,
                EventBody::TaskStateChanged(TaskStateChangedPayload {
                    from,
                    to,
                    trigger,
                    resume_phase: None,
                    return_state: None,
                    approval_id: None,
                    interruption: None,
                    failure: None,
                    checkpoint_id: None,
                    acceptance_ack: None,
                }),
            );
        }
        let services = block_on(repo_services(
            ready,
            &repo.to_string_lossy(),
            &host_path_dirs(),
        ))
        .unwrap();
        let plan = block_on(services.worktrees.plan(&repo.to_string_lossy(), &task)).unwrap();
        block_on(services.worktrees.create(&plan)).unwrap();
        (project, task)
    }

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "never saw {what}");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    /// P8-3a a2-1 review #191: the success path of `checks_run`: it starts a run through the task
    /// service, a second call while it runs is `conflict`, and after a cancel the run can be
    /// started again.
    #[test]
    fn checks_run_starts_a_run_and_refuses_a_second_one() {
        let dir = temp_dir("run-ok");
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        // The scope's canonical form of the folder (CI temp paths may be 8.3 short names, which
        // the worktree manager refuses as "not the repository's top level").
        let repo = WorkspaceScope::new(&[repo]).unwrap().roots()[0].clone();
        git_ok(&repo, &["init", "-q"]);
        std::fs::write(repo.join("a.txt"), "a").unwrap();
        git_ok(&repo, &["add", "a.txt"]);
        git_ok(&repo, &["commit", "-q", "-m", "init"]);
        let state = ready_state(&dir);
        let ready = state.ready().unwrap();
        let (project, task) = verifying_task_with_worktree(&ready, &repo);
        let (program, args): (&str, &[&str]) = if cfg!(windows) {
            (
                "C:\\Windows\\System32\\ping.exe",
                &["-n", "60", "127.0.0.1"],
            )
        } else {
            ("/bin/sleep", &["60"])
        };
        let file = serde_json::json!({
            "version": 1,
            "projects": { project.as_str(): [{
                "name": "slow", "program": program, "args": args, "timeout_secs": 120
            }] }
        });
        std::fs::write(
            ready.data_dir.join(crate::bootstrap::CHECKS_FILE_NAME),
            file.to_string(),
        )
        .unwrap();
        let id = task.as_str().to_owned();
        let states = |ready: &Ready| -> Vec<CheckState> {
            ready
                .store
                .checks_of(&task)
                .unwrap()
                .iter()
                .map(|c| c.state)
                .collect()
        };

        block_on(checks_run_in(&state, id.clone(), &host_path_dirs())).unwrap();
        wait_until("a running check", || {
            states(&ready) == [CheckState::Running]
        });
        let err = block_on(checks_run_in(&state, id.clone(), &host_path_dirs())).unwrap_err();
        assert_eq!(err.code, "conflict");
        block_on(checks_cancel_in(&state, id.clone())).unwrap();
        wait_until("the run to end", || !ready.tasks.is_check_running(&task));
        assert_eq!(states(&ready), [CheckState::Cancelled]);
        assert_eq!(
            ready.store.task(&task).unwrap().unwrap().state,
            TaskState::Verifying
        );

        block_on(checks_run_in(&state, id.clone(), &host_path_dirs())).unwrap();
        wait_until("a second run", || states(&ready).len() == 2);
        block_on(checks_cancel_in(&state, id)).unwrap();
        wait_until("the second run to end", || {
            !ready.tasks.is_check_running(&task)
        });
        assert_eq!(
            states(&ready),
            [CheckState::Cancelled, CheckState::Cancelled]
        );
        drop(ready);
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An invalid `checks.json` is refused by `checks_run` itself with `checks_config_invalid`
    /// (review #191), not left to the background run.
    #[test]
    fn checks_run_refuses_an_invalid_config() {
        let dir = temp_dir("run-invalid");
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        // The scope's canonical form of the folder (CI temp paths may be 8.3 short names, which
        // the worktree manager refuses as "not the repository's top level").
        let repo = WorkspaceScope::new(&[repo]).unwrap().roots()[0].clone();
        git_ok(&repo, &["init", "-q"]);
        std::fs::write(repo.join("a.txt"), "a").unwrap();
        git_ok(&repo, &["add", "a.txt"]);
        git_ok(&repo, &["commit", "-q", "-m", "init"]);
        let state = ready_state(&dir);
        let ready = state.ready().unwrap();
        let (_, task) = verifying_task_with_worktree(&ready, &repo);
        std::fs::write(
            ready.data_dir.join(crate::bootstrap::CHECKS_FILE_NAME),
            "{ not json",
        )
        .unwrap();
        let err = block_on(checks_run_in(
            &state,
            task.as_str().to_owned(),
            &host_path_dirs(),
        ))
        .unwrap_err();
        assert_eq!(err.code, "checks_config_invalid");
        assert!(!ready.tasks.is_check_running(&task));
        drop(ready);
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }
}
