//! Task commands (P8-3a a3-1, a2-1; issue #10): create, prompt, done, pause, cancel, resume and retry a task,
//! and `tasks_list` for the sidebar and the task view. Every command maps 1:1 to a
//! `TaskService` method (P8-3a §5 step 10); `tasks_list` reads projections only.
//!
//! IPC-only values (CONVENTIONS §0 rule 10 (a)): the `TaskView` shape and the error codes of
//! [`task_error_code`] plus [`PROJECT_SETUP_CODES`]; both are mirrored to TS by
//! `tests/fixtures/ipc/task_view.json` (`src/ipc/tasks.ts`).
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
use agentdock_orchestrator::{
    AdapterLookup, NewTask, ProjectLookup, ProjectServices, PublishService, TaskError,
};
use agentdock_store::{Store, TaskRow};
use serde::Serialize;

use super::checks::{host_path_dirs, repo_services};
use super::{when_ready, IpcError};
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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InterruptionView {
    pub reason: InterruptionReason,
    pub phase: ResumePhase,
}

/// Project → services, filled by [`ensure_project`]; never evicted (a removed project is refused
/// by the lookup itself, see [`project_lookup`]).
#[derive(Default)]
pub struct ProjectServicesCache {
    map: Mutex<HashMap<ProjectId, Arc<ProjectServices>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ProjectServicesCache {
    fn get(&self, project: &ProjectId) -> Option<Arc<ProjectServices>> {
        lock(&self.map).get(project).cloned()
    }
}

/// The task service's project lookup. Fails closed: an unknown or removed project (or a store
/// read error) has no services, even when they are cached.
pub(crate) fn project_lookup(store: Arc<Store>, cache: Arc<ProjectServicesCache>) -> ProjectLookup {
    Arc::new(move |project| {
        let live = store
            .project(project)
            .ok()
            .flatten()
            .is_some_and(|row| row.removed_at.is_none());
        live.then(|| cache.get(project)).flatten()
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
    let repo = repo_services(ready, &row.local_path, path_dirs).await?;
    let known = row.local_path.clone();
    let publish = PublishService::new(
        Arc::clone(&ready.store),
        Arc::clone(&ready.approvals),
        Arc::clone(&repo.worktrees),
        repo.git.clone(),
        Arc::clone(&ready.redactor),
        Arc::new(move |_: &ProjectId| Some(known.clone())),
    );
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

/// Startup: the services of every registered project, then the scheduler loop. Runs after
/// recovery (only once `Ready` exists), so queued tasks are scheduled with their project found.
pub(crate) async fn warm_projects_then_tick(ready: Arc<Ready>) {
    let store = Arc::clone(&ready.store);
    let projects = tauri::async_runtime::spawn_blocking(move || store.projects())
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    let dirs = host_path_dirs();
    for row in projects.iter().filter(|r| r.removed_at.is_none()) {
        // A project whose services cannot be built (no Git) is built again by `task_resume`
        // / `task_retry`; a queued task of it fails preparation with `project_unavailable`.
        let _ = ensure_project(&ready, &row.project_id, &dirs).await;
    }
    ready.tasks.clone().run_scheduler(TICK_INTERVAL).await;
}

/// The IPC code of every `TaskError` (exhaustive: a new variant fails to compile here).
pub fn task_error_code(e: &TaskError) -> &'static str {
    match e {
        TaskError::Transition(_) => "transition_refused",
        TaskError::NotFound => "task_not_found",
        TaskError::BadObjective => "bad_objective",
        TaskError::ProjectUnavailable => "project_unavailable",
        TaskError::AdapterUnavailable => "adapter_unavailable",
        TaskError::CommitMessageRequired => "commit_message_required",
        TaskError::ChecksRunning => "checks_running",
        TaskError::Uninterruptible => "uninterruptible",
        TaskError::Worktree(_) => "worktree_failed",
        TaskError::Session(_) => "session_failed",
        TaskError::Checks(_) => "checks_failed",
        TaskError::Publish(_) => "publish_failed",
        TaskError::Store(_) => "internal",
        TaskError::Approval(_) => "approval_failed",
        TaskError::Guard(_) => "guard_failed",
    }
}

/// Only the transition refusal and the fixed-text variants show their own text; wrapped errors
/// may name paths or the database, so they get a fixed message.
fn task_error(e: &TaskError) -> IpcError {
    let message = match e {
        TaskError::Transition(_)
        | TaskError::NotFound
        | TaskError::BadObjective
        | TaskError::ProjectUnavailable
        | TaskError::AdapterUnavailable
        | TaskError::CommitMessageRequired
        | TaskError::ChecksRunning
        | TaskError::Uninterruptible => e.to_string(),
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

/// The code of `TaskError::Store`: a store read here failed, or a background task stopped.
fn internal() -> IpcError {
    IpcError {
        code: "internal".to_string(),
        message: "the task operation failed".to_string(),
    }
}

/// The objective's first non-empty line, at most [`TITLE_MAX_CHARS`] characters.
pub fn title_of(objective: &str) -> String {
    let line = objective
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default();
    line.chars().take(TITLE_MAX_CHARS).collect()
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
        });
    TaskView {
        title: title_of(&row.objective),
        task_id: row.id,
        project_id: row.project_id,
        state: row.state,
        interruption,
        acceptance: row.acceptance,
        attention_reason,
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

fn task_id(raw: &str) -> Result<TaskId, IpcError> {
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
    ensure_project(&ready, &project, path_dirs).await?;
    ready
        .tasks
        .create(NewTask {
            project_id: project,
            objective,
            adapter_id: adapter,
            issue: None,
        })
        .await
        .map_err(|e| task_error(&e))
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agentdock_core::EventEnvelope;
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

    /// Contract fixture 14 appended through the store (it assigns `seq`).
    fn append_fixture_14(store: &Store) {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../docs/contracts/fixtures/14-harness-additions.jsonl");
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
        append_fixture_14(&state.ready().unwrap().store);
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
        };
        assert_eq!(
            serde_json::to_value(&view).unwrap()["acceptance"],
            acceptance["checklist"]
        );
    }

    /// CONVENTIONS §0 rule 10 (a): every `TaskError` code, then the project setup codes, equal
    /// the fixture's `error_codes`. The samples are paired with an exhaustive `match`: a new
    /// variant fails to compile there.
    #[test]
    fn task_error_codes_match_fixture() {
        use agentdock_integrations::worktree::WorktreeError;
        use agentdock_orchestrator::checks::CheckServiceError;
        use agentdock_orchestrator::{ApprovalError, GuardError, OrchestratorError, PublishError};
        let position = |e: &TaskError| match e {
            TaskError::Transition(_) => 0,
            TaskError::NotFound => 1,
            TaskError::BadObjective => 2,
            TaskError::ProjectUnavailable => 3,
            TaskError::AdapterUnavailable => 4,
            TaskError::CommitMessageRequired => 5,
            TaskError::ChecksRunning => 6,
            TaskError::Uninterruptible => 7,
            TaskError::Worktree(_) => 8,
            TaskError::Session(_) => 9,
            TaskError::Checks(_) => 10,
            TaskError::Publish(_) => 11,
            TaskError::Store(_) => 12,
            TaskError::Approval(_) => 13,
            TaskError::Guard(_) => 14,
        };
        let samples = [
            TaskError::Transition("x".into()),
            TaskError::NotFound,
            TaskError::BadObjective,
            TaskError::ProjectUnavailable,
            TaskError::AdapterUnavailable,
            TaskError::CommitMessageRequired,
            TaskError::ChecksRunning,
            TaskError::Uninterruptible,
            TaskError::Worktree(WorktreeError::NotARepository),
            TaskError::Session(OrchestratorError::Closed),
            TaskError::Checks(CheckServiceError::WrongState),
            TaskError::Publish(PublishError::NotFound),
            TaskError::Store(agentdock_store::Error::AlreadyOpen),
            TaskError::Approval(ApprovalError::NotFound),
            TaskError::Guard(GuardError::Denied),
        ];
        for (i, e) in samples.iter().enumerate() {
            assert_eq!(position(e), i);
        }
        let mut codes: Vec<&str> = samples.iter().map(task_error_code).collect();
        codes.extend(PROJECT_SETUP_CODES);
        assert_eq!(fixture()["error_codes"], serde_json::json!(codes));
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
        assert!(lookup(&project).is_none(), "nothing cached yet");
        block_on(ensure_project(&ready, &project, &host_path_dirs())).unwrap();
        let services = lookup(&project).expect("registered and built");
        assert_eq!(services.repo, repo.to_str().unwrap());
        project_event(&ready.store, "project.removed", &project, "");
        assert!(ready.projects.get(&project).is_some(), "still cached");
        assert!(lookup(&project).is_none(), "a removed project is refused");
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
        assert!(lookup(&ProjectId::generate()).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
