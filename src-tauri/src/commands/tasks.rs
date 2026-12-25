//! Task commands (P8-3a a3-1, a2-1; issue #10): create, prompt, done, pause, cancel, resume and retry a task,
//! and `tasks_list` for the sidebar and the task view. Every command maps 1:1 to a
//! `TaskService` method (P8-3a §5 step 10); `tasks_list` reads projections only.
//!
//! IPC-only values (CONVENTIONS §0 rule 10 (a)): the `TaskView` shape, the error codes of
//! [`task_error_code`] plus [`PROJECT_SETUP_CODES`], and the failure codes (`TaskFailureCode`);
//! all are mirrored to TS by `tests/fixtures/ipc/task_view.json` (`src/ipc/tasks.ts`).
//!
//! The task service looks projects up synchronously, but a project's services need Git, which
//! is found asynchronously. [`ensure_project`] builds them (sharing the Checks tab's per-repository
//! `CheckService` and `WorktreeManager`, `commands::checks::repo_services`) before `task_create`,
//! `task_resume` and `task_retry`, and for every registered project at startup
//! ([`warm_projects`]); the lookup only reads that cache.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use agentdock_acp::load_adapter_file;
use agentdock_core::attention::{derive_attention, AttentionItem, AttentionReason};
use agentdock_core::payload::task::AcceptanceChecklist;
use agentdock_core::{AdapterId, InterruptionReason, ProjectId, ResumePhase, TaskId, TaskState};
use agentdock_integrations::git::write::WriteError;
use agentdock_integrations::git::GitError;
use agentdock_integrations::github::Gh;
use agentdock_integrations::worktree::WorktreeError;
use agentdock_orchestrator::checks::CheckServiceError;
use agentdock_orchestrator::tasks::{hidden_in_path, WORKTREE_CHANGED_AFTER_CHECKS};
use agentdock_orchestrator::{
    AdapterLookup, DispatchRefusal, GitHubAccess, NewTask, ProjectLookup, ProjectServices,
    ProjectUnavailable, PublishError, PublishService, TaskError,
};
use agentdock_store::{Store, TaskRow};
use serde::Serialize;

use super::changes::git_message;
use super::checks::{host_path_dirs, repo_services};
use super::publish::git_error_code;
use super::update::host_env;
use super::{when_ready, IpcError};
use crate::bootstrap::PR_BODY_DIR;
use crate::state::{AppState, Ready};

/// `TaskView::title` is the objective's first non-empty line, cut to this many characters.
pub const TITLE_MAX_CHARS: usize = 120;
/// How often the scheduler runs (P8-3a §5 step 4).
pub const TICK_INTERVAL: Duration = Duration::from_secs(1);
/// Codes `task_create`, `task_resume` and `task_retry` may return while building the project's
/// services, besides the `TaskError` codes (from `commands::checks::repo_services`).
pub const PROJECT_SETUP_CODES: [&str; 2] = ["git_unavailable", "worktree_not_ready"];

/// One row of `tasks_list`, read from projections only (P8-3a §4).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TaskView {
    pub task_id: TaskId,
    pub project_id: ProjectId,
    pub title: String,
    pub state: TaskState,
    /// `Some` exactly when `state` is `interrupted`.
    pub interruption: Option<InterruptionView>,
    /// `tasks.acceptance_json` (P6-3).
    pub acceptance: Option<AcceptanceChecklist>,
    /// The task's first attention item in inbox order (`attention_list`'s rules); `None`: none.
    pub attention_reason: Option<AttentionReason>,
    /// `Some` only when `state` is `failed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<FailureView>,
}

/// Why a task failed (`task.state_changed.failure`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FailureView {
    /// A `TaskFailureCode`; an event of another writer or version may hold another code.
    pub code: String,
    /// `Failure.message`: redacted and bounded when it was written.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InterruptionView {
    pub reason: InterruptionReason,
    pub phase: ResumePhase,
    /// `Interruption.detail`: already redacted when it was written. `auth_required` with a
    /// `DispatchRefusal::code` here is an adapter the user must fix or confirm, not a sign-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Project → services, filled by [`ensure_project`]; never evicted (a removed project is refused
/// by the lookup itself, see [`project_lookup`]).
#[derive(Default)]
pub struct ProjectServicesCache {
    map: Mutex<HashMap<ProjectId, Arc<ProjectServices>>>,
    /// Why the latest try to build a project's services failed; read only while `map` has none.
    failed: Mutex<HashMap<ProjectId, ProjectUnavailable>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ProjectServicesCache {
    fn get(&self, project: &ProjectId) -> Option<Arc<ProjectServices>> {
        lock(&self.map).get(project).cloned()
    }

    fn problem(&self, project: &ProjectId) -> ProjectUnavailable {
        let known = lock(&self.failed).get(project).cloned();
        known.unwrap_or(ProjectUnavailable::NotReady)
    }

    #[cfg(test)]
    pub(crate) fn clear(&self) {
        lock(&self.map).clear();
    }
}

/// The task service's project lookup. Fails closed: an unknown or removed project (or a store
/// read error) has no services, even when they are cached. A registered project without services
/// answers why, so that its task does not claim the project is missing (review #275).
pub(crate) fn project_lookup(store: Arc<Store>, cache: Arc<ProjectServicesCache>) -> ProjectLookup {
    Arc::new(move |project| match store.project(project) {
        Ok(Some(row)) if row.removed_at.is_none() => {
            cache.get(project).ok_or_else(|| cache.problem(project))
        }
        Ok(_) => Err(ProjectUnavailable::NotRegistered),
        Err(_) => Err(ProjectUnavailable::NotReady),
    })
}

/// The task service's adapter lookup: `<app data>/adapters.json`, read again on every call (the
/// file's own validation applies; an unreadable or invalid file means no adapter).
pub(crate) fn adapter_lookup(adapters_file: PathBuf) -> AdapterLookup {
    Arc::new(move |id: &AdapterId| {
        load_adapter_file(&adapters_file)
            .ok()?
            .adapters
            .into_iter()
            .find(|a| a.id == id.as_str())
    })
}

/// Builds the services of `project` unless they exist. A project that is not registered (or
/// was removed) is left out: the task service then answers `project_unavailable`.
pub(crate) async fn ensure_project(
    ready: &Arc<Ready>,
    project: &ProjectId,
    path_dirs: &[PathBuf],
) -> Result<(), IpcError> {
    if ready.projects.get(project).is_some() {
        return Ok(());
    }
    let (store, id) = (Arc::clone(&ready.store), project.clone());
    let row = tauri::async_runtime::spawn_blocking(move || store.project(&id))
        .await
        .map_err(|_| internal())?
        .map_err(|_| internal())?;
    let Some(row) = row.filter(|r| r.removed_at.is_none()) else {
        return Ok(());
    };
    let repo = repo_services(ready, &row.local_path, path_dirs)
        .await
        .map_err(|e| {
            lock(&ready.projects.failed).insert(project.clone(), e.project_unavailable());
            IpcError::from(e)
        })?;
    let known = row.local_path.clone();
    let mut publish = PublishService::new(
        Arc::clone(&ready.store),
        Arc::clone(&ready.approvals),
        Arc::clone(&repo.worktrees),
        repo.git.clone(),
        Arc::clone(&ready.redactor),
        Arc::new(move |_: &ProjectId| Some(known.clone())),
    );
    // Without `gh`, everything but the pull request commands works (`gh_not_found`). It is looked
    // for once per project and start.
    if let Ok(gh) = Gh::discover(None, path_dirs).await {
        publish = publish.with_github(GitHubAccess {
            gh,
            host_env: host_env(),
            body_dir: ready.data_dir.join(PR_BODY_DIR),
        });
    }
    let services = Arc::new(ProjectServices {
        repo: row.local_path,
        worktrees: repo.worktrees,
        git: repo.git.clone(),
        checks: repo.checks,
        publish: Arc::new(publish),
    });
    lock(&ready.projects.map)
        .entry(project.clone())
        .or_insert(services);
    Ok(())
}

/// Startup, after recovery (only once `Ready` exists): [`warm_projects`], then the scheduler
/// loop.
pub(crate) async fn warm_projects_then_tick(ready: Arc<Ready>) {
    warm_projects(&ready).await;
    ready.tasks.clone().run_scheduler(TICK_INTERVAL).await;
}

/// Builds the services of every registered project, then releases the scheduling that
/// `bootstrap` holds: until then no `tick` (a command's kick included) schedules a queued task,
/// so none fails only because its project is not built yet.
pub(crate) async fn warm_projects(ready: &Arc<Ready>) {
    let store = Arc::clone(&ready.store);
    let projects = tauri::async_runtime::spawn_blocking(move || store.projects())
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    let dirs = host_path_dirs();
    for row in projects.iter().filter(|r| r.removed_at.is_none()) {
        // A project whose services cannot be built (no Git, folder gone) is built again by
        // `task_resume` / `task_retry`; a queued task of it fails preparation with the reason
        // `ensure_project` kept.
        let _ = ensure_project(ready, &row.project_id, &dirs).await;
    }
    ready.tasks.release_scheduling();
}

/// The Git failure inside a refused action: reading HEAD wraps it as `Worktree`, the commit as
/// `Publish`.
fn git_failure(e: &TaskError) -> Option<&GitError> {
    match e {
        TaskError::Worktree(WorktreeError::Git(g))
        | TaskError::Publish(PublishError::Write(WriteError::Git(g))) => Some(g),
        _ => None,
    }
}

/// The IPC code of every `TaskError` (exhaustive: a new variant fails to compile here).
pub fn task_error_code(e: &TaskError) -> &'static str {
    if let Some(g) = git_failure(e) {
        return git_error_code(g);
    }
    match e {
        TaskError::Transition(_) => "transition_refused",
        TaskError::NotFound => "task_not_found",
        TaskError::BadObjective => "bad_objective",
        TaskError::ProjectUnavailable => "project_unavailable",
        TaskError::AdapterUnavailable => "adapter_unavailable",
        TaskError::AdapterNotAllowed => DispatchRefusal::AdapterNotAllowed.code(),
        TaskError::AdapterTermsUnconfirmed => DispatchRefusal::TermsUnconfirmed.code(),
        TaskError::CommitMessageRequired => "commit_message_required",
        TaskError::CommittedStillDirty => "commit_still_dirty",
        TaskError::ChecksRunning => "checks_running",
        TaskError::WorktreeChangedAfterChecks => WORKTREE_CHANGED_AFTER_CHECKS,
        TaskError::UnverifiedItems { .. } => "unverified_items",
        TaskError::ReviewerRunning { .. } => "reviewer_running",
        TaskError::NoMergeableVerdict => "no_mergeable_verdict",
        TaskError::CommitAlreadyPushed => "commit_already_pushed",
        TaskError::OperationUnreconciled => "operation_unreconciled",
        TaskError::CiNotAccepted { .. } => "ci_not_accepted",
        TaskError::Uninterruptible => "uninterruptible",
        TaskError::NoLiveTurn => "no_live_turn",
        TaskError::Worktree(_) => "worktree_failed",
        TaskError::Session(_) => "session_failed",
        TaskError::Checks(CheckServiceError::Config(_)) => "checks_config_invalid",
        TaskError::Checks(_) => "checks_failed",
        TaskError::Publish(PublishError::WorktreeNotReady) => "worktree_not_ready",
        TaskError::Publish(PublishError::Write(WriteError::SensitiveFiles(_))) => "sensitive_files",
        TaskError::Publish(PublishError::Write(WriteError::BadMessage)) => "bad_message",
        TaskError::Publish(PublishError::Write(WriteError::IdentityMissing)) => {
            "commit_identity_missing"
        }
        TaskError::Publish(PublishError::CommittedWithoutCheckpoint { .. }) => {
            "committed_without_checkpoint"
        }
        TaskError::Publish(_) => "publish_failed",
        TaskError::Store(_) => "internal",
        TaskError::Approval(_) => "approval_failed",
        TaskError::Guard(_) => "guard_failed",
    }
}

/// Only the transition refusal, the fixed-text variants and a Git failure ([`git_message`]) show
/// their own text; other wrapped errors may name paths or the database, so they get a fixed
/// message.
pub(crate) fn task_error(e: &TaskError) -> IpcError {
    if let Some(g) = git_failure(e) {
        return IpcError {
            code: git_error_code(g).to_string(),
            message: git_message(g),
        };
    }
    let message = match e {
        TaskError::Transition(_)
        | TaskError::NotFound
        | TaskError::BadObjective
        | TaskError::ProjectUnavailable
        | TaskError::AdapterUnavailable
        | TaskError::AdapterNotAllowed
        | TaskError::AdapterTermsUnconfirmed
        | TaskError::CommitMessageRequired
        | TaskError::CommittedStillDirty
        | TaskError::ChecksRunning
        | TaskError::WorktreeChangedAfterChecks
        | TaskError::UnverifiedItems { .. }
        | TaskError::ReviewerRunning { .. }
        | TaskError::NoMergeableVerdict
        | TaskError::CommitAlreadyPushed
        | TaskError::OperationUnreconciled
        | TaskError::CiNotAccepted { .. }
        | TaskError::Uninterruptible
        | TaskError::NoLiveTurn => e.to_string(),
        // Relative paths from `git diff --cached`, never file contents (CONVENTIONS rule 6).
        TaskError::Publish(PublishError::Write(WriteError::SensitiveFiles(files))) => {
            sensitive_files_message(files)
        }
        TaskError::Checks(CheckServiceError::Config(_)) => "checks.json is not valid".to_string(),
        TaskError::Publish(PublishError::WorktreeNotReady) => {
            "the task's worktree is not ready".to_string()
        }
        TaskError::Publish(PublishError::Write(WriteError::BadMessage)) => {
            "the commit message is not valid".to_string()
        }
        TaskError::Publish(PublishError::Write(WriteError::IdentityMissing)) => {
            "git has no user name and e-mail for commits".to_string()
        }
        // Not `reason`: it can quote the database.
        TaskError::Publish(PublishError::CommittedWithoutCheckpoint { .. }) => {
            "committed, but the commit was not recorded".to_string()
        }
        TaskError::Worktree(_)
        | TaskError::Session(_)
        | TaskError::Checks(_)
        | TaskError::Publish(_)
        | TaskError::Store(_)
        | TaskError::Approval(_)
        | TaskError::Guard(_) => "the task operation failed".to_string(),
    };
    IpcError {
        code: task_error_code(e).to_string(),
        message,
    }
}

/// At most this many sensitive paths are named, each cut to [`SENSITIVE_PATH_CHARS`].
const SENSITIVE_PATHS_SHOWN: usize = 10;
const SENSITIVE_PATH_CHARS: usize = 200;

fn sensitive_files_message(files: &[String]) -> String {
    let shown: Vec<String> = files
        .iter()
        .take(SENSITIVE_PATHS_SHOWN)
        .map(|f| {
            f.chars()
                .take(SENSITIVE_PATH_CHARS)
                .map(|c| if hidden_in_path(c) { '?' } else { c })
                .collect()
        })
        .collect();
    let more = files.len().saturating_sub(SENSITIVE_PATHS_SHOWN);
    let tail = if more > 0 {
        format!(" (and {more} more)")
    } else {
        String::new()
    };
    format!(
        "sensitive files would be committed: {}{tail}",
        shown.join(", ")
    )
}

/// The code of `TaskError::Store`: a store read here failed, or a background task stopped.
fn internal() -> IpcError {
    IpcError {
        code: "internal".to_string(),
        message: "the task operation failed".to_string(),
    }
}

/// Bidirectional controls and zero-width characters: in a title they could reorder or hide what
/// the user reads (review #189).
fn hidden_in_title(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// The objective's first line that is not empty once bidirectional controls and zero-width
/// characters are removed (other control characters become spaces), at most
/// [`TITLE_MAX_CHARS`] characters.
pub fn title_of(objective: &str) -> String {
    objective
        .split(['\n', '\r', '\u{2028}', '\u{2029}'])
        .map(|line| {
            let kept: String = line
                .chars()
                .filter(|c| !hidden_in_title(*c))
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            kept.trim().to_owned()
        })
        .find(|l| !l.is_empty())
        .map(|l| l.chars().take(TITLE_MAX_CHARS).collect())
        .unwrap_or_default()
}

pub fn task_view(row: TaskRow, attention: &[AttentionItem]) -> TaskView {
    let attention_reason = attention
        .iter()
        .find(|item| item.task_id == row.id)
        .map(|item| item.reason);
    let interruption = row
        .interruption
        .filter(|_| row.state == TaskState::Interrupted)
        .map(|i| InterruptionView {
            reason: i.reason,
            phase: i.phase,
            detail: i.detail,
        });
    let failure = row
        .failure
        .filter(|_| row.state == TaskState::Failed)
        .map(|f| FailureView {
            code: f.code,
            detail: f.message,
        });
    TaskView {
        title: title_of(&row.objective),
        task_id: row.id,
        project_id: row.project_id,
        state: row.state,
        interruption,
        acceptance: row.acceptance,
        attention_reason,
        failure,
    }
}

fn task_views(store: &Store) -> Result<Vec<TaskView>, IpcError> {
    let rows = store.tasks().map_err(|_| internal())?;
    let input = store.attention_input().map_err(|_| internal())?;
    let attention = derive_attention(&input, true);
    Ok(rows
        .into_iter()
        .map(|row| task_view(row, &attention))
        .collect())
}

pub(crate) fn task_id(raw: &str) -> Result<TaskId, IpcError> {
    TaskId::parse(raw).map_err(|_| task_error(&TaskError::NotFound))
}

#[tauri::command]
pub async fn tasks_list(state: tauri::State<'_, AppState>) -> Result<Vec<TaskView>, IpcError> {
    tasks_list_in(&state).await
}

pub(crate) async fn tasks_list_in(state: &AppState) -> Result<Vec<TaskView>, IpcError> {
    let ready = state.ready()?;
    let store = Arc::clone(&ready.store);
    when_ready(state, move || task_views(&store)).await
}

/// T01 (user). Returns the new task's id.
#[tauri::command]
pub async fn task_create(
    state: tauri::State<'_, AppState>,
    project_id: String,
    adapter_id: String,
    objective: String,
) -> Result<TaskId, IpcError> {
    task_create_in(
        &state,
        &project_id,
        &adapter_id,
        objective,
        &host_path_dirs(),
    )
    .await
}

pub(crate) async fn task_create_in(
    state: &AppState,
    project_id: &str,
    adapter_id: &str,
    objective: String,
    path_dirs: &[PathBuf],
) -> Result<TaskId, IpcError> {
    let ready = state.ready()?;
    let project =
        ProjectId::parse(project_id).map_err(|_| task_error(&TaskError::ProjectUnavailable))?;
    let adapter =
        AdapterId::parse(adapter_id).map_err(|_| task_error(&TaskError::AdapterUnavailable))?;
    let new = NewTask {
        project_id: project.clone(),
        objective,
        adapter_id: adapter,
        issue: None,
    };
    ready.tasks.validate(&new).map_err(|e| task_error(&e))?;
    ensure_project(&ready, &project, path_dirs).await?;
    ready.tasks.create(new).await.map_err(|e| task_error(&e))
}

/// A user prompt to the task's live implementation session.
#[tauri::command]
pub async fn task_prompt(
    state: tauri::State<'_, AppState>,
    task_id: String,
    text: String,
) -> Result<(), IpcError> {
    let ready = state.ready()?;
    let task = self::task_id(&task_id)?;
    ready
        .tasks
        .prompt(&task, &text)
        .await
        .map_err(|e| task_error(&e))
}

/// Stop this turn only: ACP `session/cancel`. The task stays where it is; no pause, no cancel,
/// no process ends. `no_live_turn` when the agent is not running a turn.
#[tauri::command]
pub async fn task_stop_turn(
    state: tauri::State<'_, AppState>,
    task_id: String,
) -> Result<(), IpcError> {
    let ready = state.ready()?;
    let task = self::task_id(&task_id)?;
    ready
        .tasks
        .stop_turn(&task)
        .await
        .map_err(|e| task_error(&e))
}

/// Which `TaskService` method a task command calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskAction {
    Pause,
    Cancel,
    Resume,
    Retry,
}

/// [`ensure_project`] for the project of `task`.
pub(crate) async fn ensure_task_project(
    ready: &Arc<Ready>,
    task: &TaskId,
    path_dirs: &[PathBuf],
) -> Result<(), IpcError> {
    let (store, id) = (Arc::clone(&ready.store), task.clone());
    let row = tauri::async_runtime::spawn_blocking(move || store.task(&id))
        .await
        .map_err(|_| internal())?
        .map_err(|_| internal())?
        .ok_or_else(|| task_error(&TaskError::NotFound))?;
    ensure_project(ready, &row.project_id, path_dirs).await
}

/// The services of `task`'s project, built when needed. Goes through [`project_lookup`], so a
/// removed project is `project_unavailable` although its services stay cached.
pub(crate) async fn task_services(
    ready: &Arc<Ready>,
    task: &TaskId,
    path_dirs: &[PathBuf],
) -> Result<Arc<ProjectServices>, IpcError> {
    ensure_task_project(ready, task, path_dirs).await?;
    let (store, cache, id) = (
        Arc::clone(&ready.store),
        Arc::clone(&ready.projects),
        task.clone(),
    );
    let services = tauri::async_runtime::spawn_blocking(move || {
        let row = store.task(&id).ok().flatten()?;
        project_lookup(store, cache)(&row.project_id).ok()
    });
    services
        .await
        .map_err(|_| internal())?
        .ok_or_else(|| task_error(&TaskError::ProjectUnavailable))
}

/// T13 (user): "Done — run checks". `commit_message` is the user's, used only when the worktree
/// has changes (P8-3a §5 step 6).
#[tauri::command]
pub async fn task_done(
    state: tauri::State<'_, AppState>,
    task_id: String,
    commit_message: Option<String>,
) -> Result<(), IpcError> {
    task_done_in(
        &state,
        &task_id,
        commit_message.as_deref(),
        &host_path_dirs(),
    )
    .await
}

pub(crate) async fn task_done_in(
    state: &AppState,
    task_id: &str,
    commit_message: Option<&str>,
    path_dirs: &[PathBuf],
) -> Result<(), IpcError> {
    let ready = state.ready()?;
    let task = self::task_id(task_id)?;
    ensure_task_project(&ready, &task, path_dirs).await?;
    ready
        .tasks
        .implementation_done(&task, commit_message)
        .await
        .map_err(|e| task_error(&e))
}

pub(crate) async fn task_action_in(
    state: &AppState,
    task_id: &str,
    action: TaskAction,
    path_dirs: &[PathBuf],
) -> Result<(), IpcError> {
    let ready = state.ready()?;
    let task = self::task_id(task_id)?;
    if matches!(action, TaskAction::Resume | TaskAction::Retry) {
        // The relaunch needs the project's services (they may be missing after a restart).
        ensure_task_project(&ready, &task, path_dirs).await?;
    }
    let tasks = &ready.tasks;
    match action {
        TaskAction::Pause => tasks.pause(&task).await,
        TaskAction::Cancel => tasks.cancel(&task).await,
        TaskAction::Resume => tasks.resume(&task).await,
        TaskAction::Retry => tasks.retry(&task).await,
    }
    .map_err(|e| task_error(&e))
}

/// `interrupted{user_paused}`.
#[tauri::command]
pub async fn task_pause(
    state: tauri::State<'_, AppState>,
    task_id: String,
) -> Result<(), IpcError> {
    task_action_in(&state, &task_id, TaskAction::Pause, &[]).await
}

/// Cancel (T03 … T43 by state, T46 from `interrupted`).
#[tauri::command]
pub async fn task_cancel(
    state: tauri::State<'_, AppState>,
    task_id: String,
) -> Result<(), IpcError> {
    task_action_in(&state, &task_id, TaskAction::Cancel, &[]).await
}

/// T44: `interrupted → queued`.
#[tauri::command]
pub async fn task_resume(
    state: tauri::State<'_, AppState>,
    task_id: String,
) -> Result<(), IpcError> {
    task_action_in(&state, &task_id, TaskAction::Resume, &host_path_dirs()).await
}

/// T47: `failed → queued`.
#[tauri::command]
pub async fn task_retry(
    state: tauri::State<'_, AppState>,
    task_id: String,
) -> Result<(), IpcError> {
    task_action_in(&state, &task_id, TaskAction::Retry, &host_path_dirs()).await
}

/// One table drives both `task_error_position` (an exhaustive `match`, no `_` arm) and
/// `task_error_samples`: a new `TaskError` variant without a row fails to compile, and a row
/// always yields a sample.
#[cfg(test)]
macro_rules! task_error_table {
    ($($idx:literal, $pat:pat => $sample:expr;)+) => {
        pub(crate) fn task_error_position(e: &TaskError) -> usize {
            match e {
                $($pat => $idx,)+
            }
        }

        /// One sample per `TaskError` variant, in `task_error_position` order. The review
        /// commands' test reuses it.
        pub(crate) fn task_error_samples() -> Vec<TaskError> {
            use agentdock_integrations::worktree::WorktreeError;
            use agentdock_orchestrator::checks::CheckServiceError;
            use agentdock_orchestrator::{
                ApprovalError, GuardError, OrchestratorError, PublishError,
            };
            vec![$($sample,)+]
        }
    };
}

#[cfg(test)]
task_error_table! {
    0, TaskError::Transition(_) => TaskError::Transition("x".into());
    1, TaskError::NotFound => TaskError::NotFound;
    2, TaskError::BadObjective => TaskError::BadObjective;
    3, TaskError::ProjectUnavailable => TaskError::ProjectUnavailable;
    4, TaskError::AdapterUnavailable => TaskError::AdapterUnavailable;
    5, TaskError::CommitMessageRequired => TaskError::CommitMessageRequired;
    6, TaskError::ChecksRunning => TaskError::ChecksRunning;
    7, TaskError::Uninterruptible => TaskError::Uninterruptible;
    8, TaskError::NoLiveTurn => TaskError::NoLiveTurn;
    9, TaskError::Worktree(_) => TaskError::Worktree(WorktreeError::NotARepository);
    10, TaskError::Session(_) => TaskError::Session(OrchestratorError::Closed);
    11, TaskError::Checks(_) => TaskError::Checks(CheckServiceError::WrongState);
    12, TaskError::Publish(_) => TaskError::Publish(PublishError::NotFound);
    13, TaskError::Store(_) => TaskError::Store(agentdock_store::Error::AlreadyOpen);
    14, TaskError::Approval(_) => TaskError::Approval(ApprovalError::NotFound);
    15, TaskError::Guard(_) => TaskError::Guard(GuardError::Denied);
    16, TaskError::CommittedStillDirty => TaskError::CommittedStillDirty;
    17, TaskError::WorktreeChangedAfterChecks => TaskError::WorktreeChangedAfterChecks;
    18, TaskError::UnverifiedItems { .. } => TaskError::UnverifiedItems { ids: vec![] };
    19, TaskError::ReviewerRunning { .. } => TaskError::ReviewerRunning { close_failed: false };
    20, TaskError::NoMergeableVerdict => TaskError::NoMergeableVerdict;
    21, TaskError::AdapterNotAllowed => TaskError::AdapterNotAllowed;
    22, TaskError::AdapterTermsUnconfirmed => TaskError::AdapterTermsUnconfirmed;
    23, TaskError::CommitAlreadyPushed => TaskError::CommitAlreadyPushed;
    24, TaskError::OperationUnreconciled => TaskError::OperationUnreconciled;
    25, TaskError::CiNotAccepted { .. } => TaskError::CiNotAccepted {
        reason: agentdock_orchestrator::tasks::ActionReason::CiPending,
    };
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::commands::publish::git_error_samples;
    use agentdock_core::payload::common::{Failure, Interruption};
    use agentdock_core::EventEnvelope;
    use agentdock_orchestrator::TaskFailureCode;
    use agentdock_store::NewEvent;
    use tauri::async_runtime::block_on;

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!("../../tests/fixtures/ipc/task_view.json")).unwrap()
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent dock 測試-tasks-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ready_state(dir: &std::path::Path) -> AppState {
        let state = AppState::default();
        let boot = crate::bootstrap::bootstrap(crate::bootstrap::BootstrapInput {
            data_dir: dir.join("app data"),
            host_env: &[],
            home_dirs: vec![],
            now: agentdock_core::Timestamp::now(),
        })
        .unwrap();
        state.set(Ok(Arc::new(boot)));
        state
    }

    /// A contract fixture appended through the store (it assigns `seq`).
    fn append_contract_fixture(store: &Store, name: &str) {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../docs/contracts/fixtures")
            .join(name);
        let text = std::fs::read_to_string(path).unwrap();
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let mut v: serde_json::Value = serde_json::from_str(line).unwrap();
            v["seq"] = 0.into();
            let envelope: EventEnvelope = serde_json::from_value(v).unwrap();
            store
                .transact(|tx| tx.append(NewEvent { envelope }))
                .unwrap();
        }
    }

    /// CONVENTIONS §0 rule 10 (a): fixture 14's T09 task (`preparing → interrupted
    /// {workspace_trust_required}`) through `tasks_list` is exactly the fixture's `view`.
    #[test]
    fn task_view_matches_fixture() {
        let dir = temp_dir("view");
        let state = ready_state(&dir);
        append_contract_fixture(&state.ready().unwrap().store, "14-harness-additions.jsonl");
        let views = block_on(tasks_list_in(&state)).unwrap();
        let want = &fixture()["view"];
        let got = views
            .iter()
            .find(|v| v.task_id.as_str() == want["task_id"])
            .expect("the fixture task is listed");
        assert_eq!(&serde_json::to_value(got).unwrap(), want);
        // Every other task: `interruption` exactly when interrupted.
        for v in &views {
            assert_eq!(
                v.interruption.is_some(),
                v.state == TaskState::Interrupted,
                "{v:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Fixture 04's task ends `failed` with a code and a message: `tasks_list` lists both from the
    /// projection exactly as the fixture's `failed_view`.
    #[test]
    fn failed_task_view_matches_fixture() {
        let dir = temp_dir("failed-view");
        let state = ready_state(&dir);
        append_contract_fixture(
            &state.ready().unwrap().store,
            "04-disconnect-resume-reattach.jsonl",
        );
        let views = block_on(tasks_list_in(&state)).unwrap();
        assert_eq!(
            serde_json::to_value(&views).unwrap(),
            serde_json::json!([fixture()["failed_view"]])
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failure_is_listed_only_while_the_task_is_failed() {
        let row = |state, message: Option<&str>| TaskRow {
            id: TaskId::generate(),
            project_id: ProjectId::generate(),
            state,
            objective: "t".into(),
            branch: None,
            worktree_path: None,
            interruption: None,
            awaiting: None,
            last_seq: 1,
            acceptance: None,
            failure: Some(Failure {
                code: "launch_failed".into(),
                message: message.map(str::to_owned),
            }),
        };
        let json = |row| serde_json::to_value(task_view(row, &[])).unwrap();
        assert_eq!(
            json(row(TaskState::Failed, None))["failure"],
            serde_json::json!({"code": "launch_failed"})
        );
        let queued = json(row(TaskState::Queued, Some("m")));
        assert!(queued.get("failure").is_none(), "{queued}");
    }

    #[test]
    fn task_failure_codes_match_fixture() {
        let codes: Vec<&str> = TaskFailureCode::ALL.iter().map(|c| c.as_str()).collect();
        assert_eq!(fixture()["failure_codes"], serde_json::json!(codes));
    }

    /// `interruption.detail` (the agent's redacted error) is listed when the row has one:
    /// fixture `view_with_detail`; `task_view_matches_fixture` covers the row without one.
    #[test]
    fn task_view_detail_matches_fixture() {
        let want = &fixture()["view_with_detail"];
        let text = |key: &str| want[key].as_str().unwrap().to_owned();
        let row = TaskRow {
            id: TaskId::parse(&text("task_id")).unwrap(),
            project_id: ProjectId::parse(&text("project_id")).unwrap(),
            state: TaskState::Interrupted,
            objective: text("title"),
            branch: None,
            worktree_path: None,
            interruption: Some(Interruption {
                reason: InterruptionReason::AuthRequired,
                phase: ResumePhase::Running,
                detail: want["interruption"]["detail"].as_str().map(str::to_owned),
                retry_hint: None,
                auto_resume_armed: false,
                summary_id: None,
                open_operation_ids: None,
            }),
            awaiting: None,
            last_seq: 1,
            acceptance: None,
            failure: None,
        };
        assert_eq!(&serde_json::to_value(task_view(row, &[])).unwrap(), want);
    }

    /// The refused adapter of an `auth_required` stop reaches the UI: fixture `view_refused`, and
    /// `dispatch_refusals` lists every code `detail` may hold for it.
    #[test]
    fn task_view_names_the_refused_adapter() {
        let refusals = [
            DispatchRefusal::AdapterNotAllowed,
            DispatchRefusal::TermsUnconfirmed,
        ];
        for r in refusals {
            match r {
                DispatchRefusal::AdapterNotAllowed | DispatchRefusal::TermsUnconfirmed => {}
            }
        }
        let codes = refusals.map(DispatchRefusal::code);
        assert_eq!(fixture()["dispatch_refusals"], serde_json::json!(codes));

        let want = &fixture()["view_refused"];
        let text = |key: &str| want[key].as_str().unwrap().to_owned();
        let row = TaskRow {
            id: TaskId::parse(&text("task_id")).unwrap(),
            project_id: ProjectId::parse(&text("project_id")).unwrap(),
            state: TaskState::Interrupted,
            objective: text("title"),
            branch: None,
            worktree_path: None,
            interruption: Some(Interruption {
                reason: InterruptionReason::AuthRequired,
                phase: ResumePhase::Running,
                detail: Some(DispatchRefusal::TermsUnconfirmed.code().into()),
                retry_hint: None,
                auto_resume_armed: false,
                summary_id: None,
                open_operation_ids: None,
            }),
            awaiting: None,
            last_seq: 1,
            acceptance: None,
            failure: None,
        };
        assert_eq!(&serde_json::to_value(task_view(row, &[])).unwrap(), want);
    }

    /// `acceptance` is `tasks.acceptance_json` as is: the same JSON as acceptance_view.json's
    /// checklist.
    #[test]
    fn task_view_acceptance_is_the_checklist() {
        let acceptance: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/ipc/acceptance_view.json"
        ))
        .unwrap();
        let checklist: AcceptanceChecklist =
            serde_json::from_value(acceptance["checklist"].clone()).unwrap();
        let view = TaskView {
            task_id: TaskId::generate(),
            project_id: ProjectId::generate(),
            title: "t".into(),
            state: TaskState::Running,
            interruption: None,
            acceptance: Some(checklist),
            attention_reason: None,
            failure: None,
        };
        assert_eq!(
            serde_json::to_value(&view).unwrap()["acceptance"],
            acceptance["checklist"]
        );
    }

    /// CONVENTIONS §0 rule 10 (a): every `TaskError` code, then the project setup codes, equal
    /// the fixture's `error_codes`. `task_error_table!` generates the samples and the exhaustive
    /// position `match` from one list: a new variant without a row fails to compile.
    #[test]
    fn task_error_codes_match_fixture() {
        use agentdock_orchestrator::checks::CheckServiceError;
        let samples = task_error_samples();
        for (i, e) in samples.iter().enumerate() {
            assert_eq!(task_error_position(e), i);
        }
        // Variants of a wrapped error that get a code of their own (`worktree_not_ready` is
        // listed with the project setup codes).
        let nested = [
            TaskError::Checks(CheckServiceError::Config(
                agentdock_integrations::checks::CheckConfigError::Json,
            )),
            TaskError::Publish(PublishError::Write(WriteError::SensitiveFiles(vec![
                ".env".into(),
            ]))),
            TaskError::Publish(PublishError::Write(WriteError::BadMessage)),
            TaskError::Publish(PublishError::Write(WriteError::IdentityMissing)),
            committed_without_checkpoint(""),
        ];
        let mut codes: Vec<&str> = samples.iter().map(task_error_code).collect();
        codes.extend(nested.iter().map(task_error_code));
        let git = git_error_samples()
            .into_iter()
            .map(|g| TaskError::Worktree(WorktreeError::Git(g)))
            .chain(git_error_samples().into_iter().map(published));
        for code in git.map(|e| task_error_code(&e)) {
            if !codes.contains(&code) && !PROJECT_SETUP_CODES.contains(&code) {
                codes.push(code);
            }
        }
        codes.extend(PROJECT_SETUP_CODES);
        assert_eq!(fixture()["error_codes"], serde_json::json!(codes));
        assert_eq!(
            task_error_code(&TaskError::Publish(PublishError::WorktreeNotReady)),
            "worktree_not_ready"
        );
    }

    /// The sensitive-files message names relative paths only, bounded, without control
    /// characters.
    #[test]
    fn sensitive_files_message_lists_paths() {
        let files: Vec<String> = (0..12).map(|i| format!("dir/.env{i}")).collect();
        let ipc = task_error(&TaskError::Publish(PublishError::Write(
            WriteError::SensitiveFiles(files),
        )));
        assert_eq!(ipc.code, "sensitive_files");
        assert!(ipc.message.contains("dir/.env0"), "{}", ipc.message);
        assert!(!ipc.message.contains("dir/.env11"), "{}", ipc.message);
        assert!(ipc.message.contains("and 2 more"), "{}", ipc.message);
        let ctl = task_error(&TaskError::Publish(PublishError::Write(
            WriteError::SensitiveFiles(vec!["a\nb\u{202E}".into()]),
        )));
        assert!(!ctl.message.contains(['\n', '\u{202E}']));
    }

    fn published(g: GitError) -> TaskError {
        TaskError::Publish(PublishError::Write(WriteError::Git(g)))
    }

    fn committed_without_checkpoint(reason: &str) -> TaskError {
        TaskError::Publish(PublishError::CommittedWithoutCheckpoint {
            committed: agentdock_integrations::git::write::Committed {
                head_sha: "a".repeat(40),
                branch: "agentdock/task-0123456789ab".into(),
            },
            reason: reason.into(),
        })
    }

    /// The commit's Git failure and the one of reading HEAD both keep code and reason.
    #[test]
    fn done_git_failure_keeps_the_reason() {
        let failed = || GitError::Failed {
            status: 128,
            stderr: "gpg failed to sign the data (/srv/someone/repo)".into(),
        };
        for e in [
            published(failed()),
            TaskError::Worktree(WorktreeError::Git(failed())),
        ] {
            let ipc = task_error(&e);
            assert_eq!(ipc.code, "git_failed");
            assert!(ipc.message.contains("gpg failed to sign the data"));
            assert!(!ipc.message.contains("someone"), "{}", ipc.message);
        }
        let ipc = task_error(&published(GitError::UntrustedRepoConfig(vec![])));
        assert_eq!(ipc.code, "untrusted_repo_config");
        let ipc = task_error(&committed_without_checkpoint(r"db at C:\Users\someone"));
        assert_eq!(ipc.code, "committed_without_checkpoint");
        assert!(!ipc.message.contains("someone"), "{}", ipc.message);
    }

    /// Wrapped errors may name paths or the database: they get a fixed text.
    #[test]
    fn wrapped_errors_show_fixed_text() {
        let e = TaskError::Store(agentdock_store::Error::Corrupt {
            backup: PathBuf::from(r"C:\Users\someone\secret.db"),
        });
        let ipc = task_error(&e);
        assert_eq!(ipc.code, "internal");
        assert!(!ipc.message.contains("someone"), "{}", ipc.message);
    }

    #[test]
    fn title_is_the_first_non_empty_line_cut() {
        assert_eq!(title_of("\n  \n  Fix the bug  \nmore"), "Fix the bug");
        assert_eq!(title_of(""), "");
        let long = "字".repeat(TITLE_MAX_CHARS + 5);
        assert_eq!(title_of(&long).chars().count(), TITLE_MAX_CHARS);
    }

    /// Review #189: no bidirectional control or zero-width character reaches the title, a line
    /// of only those is skipped, U+2028 ends a line and other control characters become spaces.
    #[test]
    fn title_drops_hidden_characters() {
        assert_eq!(
            title_of("\u{200B}\u{202E}\u{2066}\nFix\u{202E}cod.exe"),
            "Fixcod.exe"
        );
        assert_eq!(title_of("First\u{2028}second"), "First");
        assert_eq!(title_of("a\tb\u{7}c\u{FEFF}"), "a b c");
        assert_eq!(title_of("\u{200D}\u{2069}"), "");
    }

    #[test]
    fn commands_wait_for_startup() {
        let state = AppState::default();
        assert_eq!(
            block_on(tasks_list_in(&state)).unwrap_err().code,
            "starting"
        );
        let err = block_on(task_create_in(&state, "p", "a", "x".into(), &[])).unwrap_err();
        assert_eq!(err.code, "starting");
        let err = block_on(task_action_in(&state, "t", TaskAction::Pause, &[])).unwrap_err();
        assert_eq!(err.code, "starting");
    }

    /// A malformed or unknown project, adapter or task id is refused with its own code and
    /// nothing is written.
    #[test]
    fn create_and_actions_refuse_unknown_ids() {
        let dir = temp_dir("ids");
        let state = ready_state(&dir);
        let code = |r: Result<TaskId, IpcError>| r.unwrap_err().code;
        assert_eq!(
            code(block_on(task_create_in(
                &state,
                "bad",
                "mock",
                "x".into(),
                &[]
            ))),
            "project_unavailable"
        );
        let project = ProjectId::generate();
        assert_eq!(
            code(block_on(task_create_in(
                &state,
                project.as_str(),
                "Bad Id",
                "x".into(),
                &[]
            ))),
            "adapter_unavailable"
        );
        // A valid but unconfigured adapter (no adapters.json): refused before the project.
        assert_eq!(
            code(block_on(task_create_in(
                &state,
                project.as_str(),
                "claude",
                "x".into(),
                &[]
            ))),
            "adapter_unavailable"
        );
        for action in [
            TaskAction::Pause,
            TaskAction::Cancel,
            TaskAction::Resume,
            TaskAction::Retry,
        ] {
            let bad = block_on(task_action_in(&state, "bad", action, &[])).unwrap_err();
            assert_eq!(bad.code, "task_not_found", "{action:?}");
            let unknown = TaskId::generate();
            let err = block_on(task_action_in(&state, unknown.as_str(), action, &[])).unwrap_err();
            assert_eq!(err.code, "task_not_found", "{action:?}");
        }
        assert!(state.ready().unwrap().store.tasks().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The adapter lookup reads adapters.json on every call; a missing or invalid file means no
    /// adapter (fail closed).
    #[test]
    fn adapter_lookup_reads_the_file_each_time() {
        let dir = temp_dir("adapters");
        let file = dir.join("adapters.json");
        let lookup = adapter_lookup(file.clone());
        let id = AdapterId::parse("claude").unwrap();
        assert!(lookup(&id).is_none(), "no file");
        std::fs::write(&file, "{ not json").unwrap();
        assert!(lookup(&id).is_none(), "invalid file");
        let program = dir.join(if cfg!(windows) { "agent.exe" } else { "agent" });
        std::fs::write(&program, "").unwrap();
        let adapters = agentdock_acp::AdapterFile {
            version: 1,
            adapters: vec![agentdock_acp::AdapterConfig {
                id: "claude".into(),
                label: "Claude".into(),
                launch: agentdock_acp::Launch::Executable { program },
                args: vec![],
                auth_env_names: vec![],
                extra_env: vec![],
                permission_mode: None,
                client_fs: false,
                terms_ack_version: None,
            }],
        };
        std::fs::remove_file(&file).unwrap();
        agentdock_acp::save_adapter_file(&file, &adapters).unwrap();
        assert_eq!(lookup(&id).unwrap().id, "claude");
        assert!(lookup(&AdapterId::parse("codex").unwrap()).is_none());
        std::fs::remove_file(&file).unwrap();
        assert!(lookup(&id).is_none(), "read again after the file is gone");
        let _ = std::fs::remove_dir_all(&dir);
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

    /// Contract fixture 15's first `project.registered` and its `project.removed`, for
    /// `project` at `local_path`.
    fn project_event(store: &Store, kind: &str, project: &ProjectId, local_path: &str) {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../docs/contracts/fixtures/15-project-registry.jsonl");
        let text = std::fs::read_to_string(path).unwrap();
        let mut v: serde_json::Value = text
            .lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
            .find(|v| v["type"] == kind)
            .unwrap();
        v["seq"] = 0.into();
        v["id"] = agentdock_core::EventId::generate().as_str().into();
        v["project_id"] = project.as_str().into();
        if kind == "project.registered" {
            v["payload"]["local_path"] = local_path.into();
        }
        let envelope: EventEnvelope = serde_json::from_value(v).unwrap();
        store
            .transact(|tx| tx.append(NewEvent { envelope }))
            .unwrap();
    }

    /// `ensure_project` builds the services of a registered project (found by the lookup), and
    /// the lookup refuses the project once it is removed although its services stay cached.
    #[test]
    fn lookup_refuses_a_removed_project_even_when_cached() {
        let dir = temp_dir("removed");
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git_ok(&repo, &["init", "-q"]);
        std::fs::write(repo.join("a.txt"), "a").unwrap();
        git_ok(&repo, &["add", "a.txt"]);
        git_ok(&repo, &["commit", "-q", "-m", "init"]);
        let state = ready_state(&dir);
        let ready = state.ready().unwrap();
        let project = ProjectId::generate();
        project_event(
            &ready.store,
            "project.registered",
            &project,
            repo.to_str().unwrap(),
        );
        let lookup = project_lookup(Arc::clone(&ready.store), Arc::clone(&ready.projects));
        let refused = |project: &ProjectId| lookup(project).err();
        assert_eq!(
            refused(&project),
            Some(ProjectUnavailable::NotReady),
            "nothing cached yet"
        );
        block_on(ensure_project(&ready, &project, &host_path_dirs())).unwrap();
        let services = lookup(&project).expect("registered and built");
        assert_eq!(services.repo, repo.to_str().unwrap());
        project_event(&ready.store, "project.removed", &project, "");
        assert!(ready.projects.get(&project).is_some(), "still cached");
        assert_eq!(
            refused(&project),
            Some(ProjectUnavailable::NotRegistered),
            "a removed project is refused"
        );
        drop(state);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The project lookup refuses a project that is not registered, cached or not.
    #[test]
    fn project_lookup_needs_a_registered_project() {
        let dir = temp_dir("lookup");
        let state = ready_state(&dir);
        let ready = state.ready().unwrap();
        let lookup = project_lookup(Arc::clone(&ready.store), Arc::clone(&ready.projects));
        assert_eq!(
            lookup(&ProjectId::generate()).err(),
            Some(ProjectUnavailable::NotRegistered)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn git_repo(dir: &std::path::Path) -> PathBuf {
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git_ok(&repo, &["init", "-q"]);
        std::fs::write(repo.join("a.txt"), "a").unwrap();
        git_ok(&repo, &["add", "a.txt"]);
        git_ok(&repo, &["commit", "-q", "-m", "init"]);
        repo
    }

    /// A `task.created{state: queued}` of `project` (fixture 14's first event, new ids), as a
    /// queued task left over from before a restart.
    fn append_queued_task(store: &Store, project: &ProjectId) -> TaskId {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../docs/contracts/fixtures/14-harness-additions.jsonl");
        let text = std::fs::read_to_string(path).unwrap();
        let mut v: serde_json::Value = text
            .lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
            .find(|v| v["type"] == "task.created")
            .unwrap();
        let task = TaskId::generate();
        v["seq"] = 0.into();
        v["id"] = agentdock_core::EventId::generate().as_str().into();
        v["project_id"] = project.as_str().into();
        v["task_id"] = task.as_str().into();
        let envelope: EventEnvelope = serde_json::from_value(v).unwrap();
        store
            .transact(|tx| tx.append(NewEvent { envelope }))
            .unwrap();
        task
    }

    /// Review #189: until the startup warm-up has built the project services, no tick (a
    /// command's kick included) schedules a queued task, so a registered project that is only
    /// not built yet never fails it with `project_unavailable`. The warm-up builds every
    /// registered project except a removed one.
    #[test]
    fn queued_task_waits_for_the_startup_warm_up() {
        let dir = temp_dir("warm");
        let repo = git_repo(&dir);
        let state = ready_state(&dir);
        let ready = state.ready().unwrap();
        let (project, removed) = (ProjectId::generate(), ProjectId::generate());
        project_event(
            &ready.store,
            "project.registered",
            &project,
            repo.to_str().unwrap(),
        );
        let other = dir.join("removed repo");
        project_event(
            &ready.store,
            "project.registered",
            &removed,
            other.to_str().unwrap(),
        );
        project_event(&ready.store, "project.removed", &removed, "");
        let task = append_queued_task(&ready.store, &project);
        let state_of = |t: &TaskId| ready.store.task(t).unwrap().unwrap().state;

        block_on(ready.tasks.tick()).unwrap();
        assert_eq!(
            state_of(&task),
            TaskState::Queued,
            "held before the warm-up"
        );

        block_on(warm_projects(&ready));
        assert!(ready.projects.get(&project).is_some());
        assert!(
            ready.projects.get(&removed).is_none(),
            "a removed project is not built"
        );
        block_on(ready.tasks.tick()).unwrap();
        wait_prepared(&ready, &task);
        // The preparation found the project (it then stops on the missing adapter or trust).
        let events: Vec<serde_json::Value> = ready
            .store
            .events_after(&agentdock_core::AuthorityId::local(), 0, 1_000_000)
            .unwrap()
            .into_iter()
            .filter(|e| e.task_id.as_ref() == Some(&task))
            .map(|e| serde_json::to_value(e).unwrap())
            .collect();
        let text = serde_json::Value::from(events).to_string();
        assert!(
            text.contains("preparation_failed") || text.contains("workspace_trust"),
            "{text}"
        );
        for code in ["project_unavailable", "not ready", "repository_unavailable"] {
            assert!(!text.contains(code), "{text}");
        }
        drop(state);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The task once its preparation ended.
    fn wait_prepared(ready: &Ready, task: &TaskId) -> TaskRow {
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            let row = ready.store.task(task).unwrap().unwrap();
            if !matches!(row.state, TaskState::Queued | TaskState::Preparing) {
                return row;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "preparation never ended"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Review #275: a queued task left from before a restart whose project is still registered but
    /// has no services (its folder is gone, or no Git) fails with the actual cause, never with
    /// `project_unavailable` ("not registered, or removed"). A project that was removed keeps that
    /// code. `Retry` works once the folder is back.
    #[test]
    fn queued_task_of_a_project_without_services_fails_with_the_cause() {
        let dir = temp_dir("no-services");
        // Canonical: the Windows runner's TEMP is an 8.3 short name, which the repository checks
        // after the project lookup refuse.
        let scope = agentdock_policy::path_scope::WorkspaceScope::new(&[dir]).unwrap();
        let dir = scope.roots()[0].clone();
        let state = ready_state(&dir);
        let ready = state.ready().unwrap();
        let register = |path: &std::path::Path| {
            let id = ProjectId::generate();
            let path = path.to_str().unwrap();
            project_event(&ready.store, "project.registered", &id, path);
            id
        };
        let (moved, old) = (dir.join("moved"), dir.join("old"));
        let (gone, no_git, removed) = (register(&moved), register(&dir), register(&old));
        let tasks = [&gone, &no_git, &removed].map(|p| append_queued_task(&ready.store, p));
        project_event(&ready.store, "project.removed", &removed, "");

        // No Git: the services of `no_git` are built with an empty PATH; the warm-up's own try
        // would find this machine's Git, so scheduling is released without it.
        block_on(ensure_project(&ready, &gone, &host_path_dirs())).unwrap_err();
        block_on(ensure_project(&ready, &no_git, &[])).unwrap_err();
        ready.tasks.release_scheduling();
        for task in &tasks {
            block_on(ready.tasks.tick()).unwrap();
            assert_eq!(wait_prepared(&ready, task).state, TaskState::Failed);
        }
        let views = block_on(tasks_list_in(&state)).unwrap();
        let failure = |t: &TaskId| {
            let view = views.iter().find(|v| v.task_id == *t).unwrap();
            view.failure.clone().unwrap()
        };
        let live = |p: &ProjectId| {
            ready
                .store
                .project(p)
                .unwrap()
                .unwrap()
                .removed_at
                .is_none()
        };
        assert!(live(&gone) && live(&no_git) && !live(&removed));
        let view = |code: &str, detail: Option<&str>| FailureView {
            code: code.into(),
            detail: detail.map(str::to_owned),
        };
        assert_eq!(
            failure(&tasks[0]),
            view(
                "repository_unavailable",
                Some("the project folder is missing or is not a folder")
            )
        );
        assert_eq!(
            failure(&tasks[1]),
            view("git_unavailable", Some("git executable not found"))
        );
        assert_eq!(failure(&tasks[2]), view("project_unavailable", None));

        assert_eq!(git_repo(&dir), dir.join("repo"));
        std::fs::rename(dir.join("repo"), &moved).unwrap();
        block_on(task_action_in(
            &state,
            tasks[0].as_str(),
            TaskAction::Retry,
            &host_path_dirs(),
        ))
        .unwrap();
        // The project is found now: the preparation gets as far as the workspace trust gate (T09).
        let row = wait_prepared(&ready, &tasks[0]);
        assert_eq!((row.state, row.failure), (TaskState::Interrupted, None));
        drop(state);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The startup path itself: the warm-up cannot build the project, and the queued task it then
    /// releases does not claim that the registered project is missing.
    #[test]
    fn warm_up_that_cannot_build_a_project_keeps_the_reason() {
        let dir = temp_dir("warm-fails");
        let state = ready_state(&dir);
        let ready = state.ready().unwrap();
        let project = ProjectId::generate();
        let gone = dir.join("gone");
        project_event(
            &ready.store,
            "project.registered",
            &project,
            gone.to_str().unwrap(),
        );
        let task = append_queued_task(&ready.store, &project);
        block_on(warm_projects(&ready));
        block_on(ready.tasks.tick()).unwrap();
        let row = wait_prepared(&ready, &task);
        assert_eq!(row.failure.unwrap().code, "repository_unavailable");
        drop(state);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Review #189: `task_create` checks the objective and the adapter before it builds the
    /// project's services, so their codes come before the project's.
    #[test]
    fn create_checks_the_objective_before_the_project() {
        let dir = temp_dir("order");
        let state = ready_state(&dir);
        let ready = state.ready().unwrap();
        let project = ProjectId::generate();
        let missing = dir.join("no repo here");
        project_event(
            &ready.store,
            "project.registered",
            &project,
            missing.to_str().unwrap(),
        );
        let err = block_on(task_create_in(
            &state,
            project.as_str(),
            "claude",
            "   ".into(),
            &host_path_dirs(),
        ))
        .unwrap_err();
        assert_eq!(err.code, "bad_objective");
        let err = block_on(task_create_in(
            &state,
            project.as_str(),
            "claude",
            "x".into(),
            &host_path_dirs(),
        ))
        .unwrap_err();
        assert_eq!(err.code, "adapter_unavailable");
        assert!(ready.store.tasks().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A prompt follows the objective's rule: whitespace only is refused before anything else.
    #[test]
    fn blank_prompt_is_refused() {
        let dir = temp_dir("prompt");
        let state = ready_state(&dir);
        let ready = state.ready().unwrap();
        let err = block_on(ready.tasks.prompt(&TaskId::generate(), " \n\t")).unwrap_err();
        assert!(matches!(err, TaskError::BadObjective), "{err:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
