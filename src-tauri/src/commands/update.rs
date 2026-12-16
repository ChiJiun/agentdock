//! In-app update (P9-4, owner decision 2026-12-16): `update_check`, `update_install` and the
//! auto-check setting. The repository is a constant in `agentdock_integrations::update`; no
//! command argument names a repository, a path or a program. `gh` is the user's own, already
//! signed-in one (`agentdock_integrations::github::Gh`).
//!
//! IPC-only values (CONVENTIONS §0 rule 10 (a)): [`UpdateStatus`], [`UpdateSettings`] and the
//! codes of [`UPDATE_ERROR_CODES`], mirrored to TS by `tests/fixtures/ipc/update.json`
//! (`src/ipc/update.ts`). `gh` output never reaches the frontend or the log.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use agentdock_core::TaskState;
use agentdock_integrations::update::{
    check_for_update, launch_installer, prepare_installer, release_tag_version, Host as UpdateHost,
    PrepareError, Semver, UpdateError, VerifiedInstaller,
};
use agentdock_store::{SessionRow, Store, TaskRow};
use serde::{Deserialize, Serialize};

use super::checks::host_path_dirs;
use super::{when_ready, IpcError};
use crate::state::AppState;

/// `<app data>/update-settings.json`.
const SETTINGS_FILE: &str = "update-settings.json";

pub const TAG_INVALID: &str = "update_bad_tag";
pub const NOT_LATEST: &str = "update_not_latest";
pub const TASKS_ACTIVE: &str = "update_tasks_active";
pub const BUSY: &str = "update_in_progress";

/// Every code `update_check`, `update_install` and the settings commands may return besides
/// `starting`, `startup_failed` and `internal` (IPC-only: update.json `error_codes`).
pub const UPDATE_ERROR_CODES: [&str; 10] = [
    "gh_not_found",
    "gh_not_authenticated",
    "update_check_failed",
    "update_download_failed",
    "update_verify_failed",
    "update_launch_failed",
    TAG_INVALID,
    NOT_LATEST,
    TASKS_ACTIVE,
    BUSY,
];

/// What `update_check` returns. `latest` and `tag` are set exactly when `available`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateStatus {
    pub current: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    pub available: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateSettings {
    pub update_auto_check: bool,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self {
            update_auto_check: true,
        }
    }
}

fn error(code: &str, message: &str) -> IpcError {
    IpcError {
        code: code.to_string(),
        message: message.to_string(),
    }
}

fn update_error(err: UpdateError) -> IpcError {
    // The message is the fixed text of the error; it never carries `gh` output.
    error(err.code(), &err.to_string())
}

/// Process environment as the `gh` wrapper wants it (it filters to its own allowlist).
fn host_env() -> Vec<(String, String)> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

/// What the host contributes; tests inject their own.
pub(crate) struct Host {
    pub path_dirs: Vec<PathBuf>,
    pub env: Vec<(String, String)>,
}

impl Host {
    fn as_update(&self) -> UpdateHost<'_> {
        UpdateHost {
            path_dirs: &self.path_dirs,
            env: &self.env,
        }
    }

    fn real() -> Self {
        Self {
            path_dirs: host_path_dirs(),
            env: host_env(),
        }
    }
}

#[tauri::command]
pub async fn update_check(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<UpdateStatus, IpcError> {
    let current = app.package_info().version.to_string();
    update_check_in(&state, &current, &Host::real()).await
}

pub(crate) async fn update_check_in(
    state: &AppState,
    current: &str,
    host: &Host,
) -> Result<UpdateStatus, IpcError> {
    let ready = state.ready()?;
    let running = Semver::parse(current).ok_or_else(|| update_error(UpdateError::CheckFailed))?;
    let tag = check_for_update(&ready.data_dir, &host.as_update(), &running)
        .await
        .map_err(update_error)?;
    Ok(UpdateStatus {
        current: current.to_string(),
        latest: tag
            .as_deref()
            .map(|t| t.strip_prefix('v').unwrap_or(t).to_string()),
        available: tag.is_some(),
        tag,
    })
}

/// Only one install runs at a time (the button is disabled too, but the backend decides).
static INSTALLING: AtomicBool = AtomicBool::new(false);

struct InstallGuard<'a>(&'a AtomicBool);

impl<'a> InstallGuard<'a> {
    fn acquire(flag: &'a AtomicBool) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self(flag))
    }
}

impl Drop for InstallGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Downloads and verifies the installer of `tag`, starts it detached and exits AgentDock. It
/// returns only when something failed; on success the process ends here.
#[tauri::command]
pub async fn update_install(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    tag: String,
) -> Result<(), IpcError> {
    let current = app.package_info().version.to_string();
    let host = Host::real();
    let _guard = InstallGuard::acquire(&INSTALLING)
        .ok_or_else(|| error(BUSY, "an update is already in progress"))?;
    update_install_in(
        &state,
        || update_prepare_in(&state, &current, &tag, &host),
        |installer: &VerifiedInstaller| launch_installer(installer, &host.env),
        || {
            eprintln!("agentdock: update installer started for {tag}; exiting");
            app.exit(0);
        },
    )
    .await
}

/// The install sequence with its side effects injected: `prepare` (idle check, latest check,
/// download, hash), then a second idle check, then `launch`, then `exit`. A task may have started
/// during the download, so the second check decides; if it fails neither `launch` nor `exit`
/// runs. The window between that check and `exit` is accepted (packet P9-4 §11).
pub(crate) async fn update_install_in<I, Fut>(
    state: &AppState,
    prepare: impl FnOnce() -> Fut,
    launch: impl FnOnce(&I) -> Result<(), UpdateError>,
    exit: impl FnOnce(),
) -> Result<(), IpcError>
where
    Fut: std::future::Future<Output = Result<I, IpcError>>,
{
    let installer = prepare().await?;
    ensure_idle(state).await?;
    launch(&installer).map_err(|e| {
        eprintln!("agentdock: update launch failed ({})", e.code());
        update_error(e)
    })?;
    exit();
    Ok(())
}

/// Everything before the installer starts: tag rules, idle check, "is this the latest" check,
/// download and hash verification. Returns the verified installer.
pub(crate) async fn update_prepare_in(
    state: &AppState,
    current: &str,
    tag: &str,
    host: &Host,
) -> Result<VerifiedInstaller, IpcError> {
    if release_tag_version(tag).is_none() {
        return Err(error(TAG_INVALID, "not an AgentDock alpha release tag"));
    }
    let ready = state.ready()?;
    ensure_idle(state).await?;
    let running = Semver::parse(current).ok_or_else(|| update_error(UpdateError::CheckFailed))?;
    let result = prepare_installer(&ready.data_dir, &host.as_update(), &running, tag).await;
    eprintln!(
        "agentdock: update download for {tag}: {}",
        match &result {
            Ok(_) => "hash ok",
            Err(PrepareError::NotLatest) => NOT_LATEST,
            Err(PrepareError::Update(UpdateError::VerifyFailed)) =>
                "hash mismatch (update_verify_failed)",
            Err(PrepareError::Update(e)) => e.code(),
        }
    );
    result.map_err(|e| match e {
        PrepareError::NotLatest => error(NOT_LATEST, "that is not the latest release"),
        PrepareError::Update(e) => update_error(e),
    })
}

/// `update_tasks_active` while any task is in flight or queued, or any session is live.
async fn ensure_idle(state: &AppState) -> Result<(), IpcError> {
    let ready = state.ready()?;
    let store = Arc::clone(&ready.store);
    let busy = when_ready(state, move || {
        busy(&store).map_err(|_| error("internal", "the task list could not be read"))
    })
    .await?;
    if busy {
        Err(error(
            TASKS_ACTIVE,
            "tasks are still running; pause or finish them before updating",
        ))
    } else {
        Ok(())
    }
}

fn busy(store: &Store) -> agentdock_store::Result<bool> {
    let tasks = store.tasks()?;
    let mut sessions = std::collections::HashMap::new();
    for t in &tasks {
        sessions.insert(t.id.clone(), store.sessions_of(&t.id)?);
    }
    Ok(is_busy(&tasks, &|t| {
        sessions.get(t).cloned().unwrap_or_default()
    }))
}

/// A task that is queued or in flight (`preparing` to `ci`), or any live session of any task.
/// `interrupted`, `failed`, `completed` and `cancelled` tasks without a live session do not
/// block an update.
fn is_busy(
    tasks: &[TaskRow],
    sessions: &dyn Fn(&agentdock_core::TaskId) -> Vec<SessionRow>,
) -> bool {
    tasks.iter().any(|t| {
        t.state == TaskState::Queued
            || t.state.is_in_flight()
            || sessions(&t.id).iter().any(|s| s.state.is_live())
    })
}

#[tauri::command]
pub async fn update_settings_get(
    state: tauri::State<'_, AppState>,
) -> Result<UpdateSettings, IpcError> {
    update_settings_get_in(&state).await
}

pub(crate) async fn update_settings_get_in(state: &AppState) -> Result<UpdateSettings, IpcError> {
    let ready = state.ready()?;
    when_ready(state, move || {
        Ok(read_settings(&ready.data_dir.join(SETTINGS_FILE)))
    })
    .await
}

#[tauri::command]
pub async fn update_settings_set(
    state: tauri::State<'_, AppState>,
    update_auto_check: bool,
) -> Result<UpdateSettings, IpcError> {
    update_settings_set_in(&state, update_auto_check).await
}

pub(crate) async fn update_settings_set_in(
    state: &AppState,
    update_auto_check: bool,
) -> Result<UpdateSettings, IpcError> {
    let ready = state.ready()?;
    when_ready(state, move || {
        let settings = UpdateSettings { update_auto_check };
        write_settings(&ready.data_dir.join(SETTINGS_FILE), settings)
            .map_err(|_| error("internal", "the update setting could not be saved"))?;
        Ok(settings)
    })
    .await
}

/// A missing or unreadable file means the default (auto-check on): the setting is a convenience,
/// not a safety control.
fn read_settings(path: &Path) -> UpdateSettings {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn write_settings(path: &Path, settings: UpdateSettings) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec(&settings)?)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agentdock_core::payload::task::AutoResumePolicy;
    use agentdock_core::payload::TaskCreatedPayload;
    use agentdock_core::{
        Actor, ActorKind, EventBody, EventEnvelope, ProjectId, Redaction, TaskId, Timestamp,
    };
    use agentdock_store::NewEvent;
    use tauri::async_runtime::block_on;

    const TAG: &str = "v0.1.0-alpha.1";

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!("../../tests/fixtures/ipc/update.json")).unwrap()
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent dock 測試-update-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ready_state(dir: &Path) -> AppState {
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

    fn queued_task(store: &Store) -> TaskId {
        let task = TaskId::generate();
        let now = Timestamp::now();
        let body = EventBody::TaskCreated(TaskCreatedPayload {
            objective: "x".to_owned(),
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
            store.authority().clone(),
            Some(ProjectId::generate()),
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
        store
            .transact(|tx| tx.append(NewEvent { envelope }))
            .unwrap();
        task
    }

    #[test]
    fn ipc_values_match_the_fixture() {
        let fx = fixture();
        let want: Vec<&str> = fx["error_codes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(UPDATE_ERROR_CODES.to_vec(), want);
        let status = UpdateStatus {
            current: "0.1.0-alpha.0".into(),
            latest: Some("0.1.0-alpha.1".into()),
            tag: Some("v0.1.0-alpha.1".into()),
            available: true,
        };
        assert_eq!(
            serde_json::to_value(&status).unwrap(),
            fx["status_available"]
        );
        let none = UpdateStatus {
            current: "0.1.0-alpha.0".into(),
            latest: None,
            tag: None,
            available: false,
        };
        assert_eq!(serde_json::to_value(&none).unwrap(), fx["status_current"]);
        assert_eq!(
            serde_json::to_value(UpdateSettings::default()).unwrap(),
            fx["settings_default"]
        );
    }

    #[test]
    fn every_update_error_code_is_listed() {
        for e in UpdateError::ALL {
            assert!(UPDATE_ERROR_CODES.contains(&e.code()), "{e:?}");
        }
    }

    #[test]
    fn refused_until_ready() {
        let starting = AppState::default();
        let host = Host {
            path_dirs: vec![],
            env: vec![],
        };
        assert_eq!(
            block_on(update_check_in(&starting, "0.1.0-alpha.0", &host))
                .unwrap_err()
                .code,
            "starting"
        );
        assert_eq!(
            block_on(update_settings_get_in(&starting))
                .unwrap_err()
                .code,
            "starting"
        );
        assert_eq!(
            block_on(update_prepare_in(&starting, "0.1.0-alpha.0", TAG, &host))
                .unwrap_err()
                .code,
            "starting"
        );
    }

    #[test]
    fn settings_default_to_on_and_round_trip() {
        let dir = temp_dir("settings");
        let state = ready_state(&dir);
        assert!(
            block_on(update_settings_get_in(&state))
                .unwrap()
                .update_auto_check
        );
        block_on(update_settings_set_in(&state, false)).unwrap();
        assert!(
            !block_on(update_settings_get_in(&state))
                .unwrap()
                .update_auto_check
        );
        block_on(update_settings_set_in(&state, true)).unwrap();
        assert!(
            block_on(update_settings_get_in(&state))
                .unwrap()
                .update_auto_check
        );
        // A damaged file reads as the default.
        let file = state.ready().unwrap().data_dir.join(SETTINGS_FILE);
        std::fs::write(&file, "{ nope").unwrap();
        assert!(read_settings(&file).update_auto_check);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn no_gh(dir: &Path) -> Host {
        Host {
            path_dirs: vec![dir.to_path_buf()],
            env: vec![],
        }
    }

    // The gh-driven paths (list, auth, not-latest, download, hash) run against a fake gh in
    // `agentdock-integrations/tests/update.rs`; here only what lives in the desktop crate.
    #[test]
    fn check_without_gh_is_gh_not_found() {
        let dir = temp_dir("nogh");
        let state = ready_state(&dir);
        let err = block_on(update_check_in(&state, "0.1.0-alpha.0", &no_gh(&dir))).unwrap_err();
        assert_eq!(err.code, "gh_not_found");
        let err = block_on(update_check_in(&state, "garbage", &no_gh(&dir))).unwrap_err();
        assert_eq!(err.code, "update_check_failed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_refuses_a_bad_tag_before_anything_else() {
        let dir = temp_dir("badtag");
        let state = ready_state(&dir);
        queued_task(&state.ready().unwrap().store);
        for bad in [
            "",
            "v0.1.0",
            "../v0.1.0-alpha.1",
            "v0.1.0-alpha.1 --clobber",
            "latest",
        ] {
            let err = block_on(update_prepare_in(
                &state,
                "0.1.0-alpha.0",
                bad,
                &no_gh(&dir),
            ))
            .unwrap_err();
            assert_eq!(err.code, TAG_INVALID, "{bad:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_refuses_while_a_task_is_active_before_gh_runs() {
        let dir = temp_dir("busy");
        let state = ready_state(&dir);
        // Idle: the flow goes on and stops at the missing gh (proves the busy check is what
        // stops the next case, not an earlier failure).
        let err = block_on(update_prepare_in(
            &state,
            "0.1.0-alpha.0",
            TAG,
            &no_gh(&dir),
        ))
        .unwrap_err();
        assert_eq!(err.code, "gh_not_found");
        queued_task(&state.ready().unwrap().store);
        let err = block_on(update_prepare_in(
            &state,
            "0.1.0-alpha.0",
            TAG,
            &no_gh(&dir),
        ))
        .unwrap_err();
        assert_eq!(err.code, TASKS_ACTIVE);
        assert!(!state.ready().unwrap().data_dir.join("updates").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn busy_rule_counts_queued_in_flight_and_live_sessions_only() {
        use agentdock_core::{AdapterId, SessionId, SessionRole, SessionState};
        let row = |state| TaskRow {
            id: TaskId::generate(),
            project_id: ProjectId::generate(),
            state,
            objective: String::new(),
            branch: None,
            worktree_path: None,
            interruption: None,
            awaiting: None,
            last_seq: 0,
            acceptance: None,
        };
        let no_sessions = |_: &TaskId| Vec::new();
        for (state, want) in [
            (TaskState::Queued, true),
            (TaskState::Preparing, true),
            (TaskState::Running, true),
            (TaskState::AwaitingApproval, true),
            (TaskState::Verifying, true),
            (TaskState::Review, true),
            (TaskState::Pr, true),
            (TaskState::Ci, true),
            (TaskState::Interrupted, false),
            (TaskState::Failed, false),
            (TaskState::Completed, false),
            (TaskState::Cancelled, false),
        ] {
            assert_eq!(is_busy(&[row(state)], &no_sessions), want, "{state:?}");
        }
        assert!(!is_busy(&[], &no_sessions));
        let finished = row(TaskState::Completed);
        let session = |state| SessionRow {
            id: SessionId::generate(),
            task_id: finished.id.clone(),
            state,
            role: SessionRole::Implementation,
            adapter_id: AdapterId::parse("claude").unwrap(),
            parent_session_id: None,
            archived: false,
            last_seq: 0,
            config_snapshot: None,
            permission_requests_received: 0,
        };
        let live = |_: &TaskId| vec![session(SessionState::Idle)];
        let dead = |_: &TaskId| {
            vec![
                session(SessionState::Closed),
                session(SessionState::Disconnected),
            ]
        };
        assert!(is_busy(std::slice::from_ref(&finished), &live));
        assert!(!is_busy(std::slice::from_ref(&finished), &dead));
    }

    #[test]
    fn only_one_install_at_a_time() {
        let flag = AtomicBool::new(false);
        let first = InstallGuard::acquire(&flag);
        assert!(first.is_some());
        assert!(InstallGuard::acquire(&flag).is_none());
        drop(first);
        assert!(InstallGuard::acquire(&flag).is_some());
    }

    fn counter() -> (
        Arc<std::sync::atomic::AtomicUsize>,
        Arc<std::sync::atomic::AtomicUsize>,
    ) {
        (Arc::default(), Arc::default())
    }

    #[test]
    fn a_task_started_during_the_download_stops_the_install() {
        let dir = temp_dir("race");
        let state = ready_state(&dir);
        let (launched, exited) = counter();
        let store = Arc::clone(&state.ready().unwrap().store);
        let (l, x) = (Arc::clone(&launched), Arc::clone(&exited));
        let err = block_on(update_install_in(
            &state,
            || async {
                // The idle check at the start passed; now a task appears while "downloading".
                queued_task(&store);
                Ok(())
            },
            |_: &()| {
                l.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            || {
                x.fetch_add(1, Ordering::SeqCst);
            },
        ))
        .unwrap_err();
        assert_eq!(err.code, TASKS_ACTIVE);
        assert_eq!(launched.load(Ordering::SeqCst), 0);
        assert_eq!(exited.load(Ordering::SeqCst), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_idle_install_launches_once_and_exits_once() {
        let dir = temp_dir("idle-install");
        let state = ready_state(&dir);
        let (launched, exited) = counter();
        let (l, x) = (Arc::clone(&launched), Arc::clone(&exited));
        block_on(update_install_in(
            &state,
            || async { Ok(()) },
            |_: &()| {
                l.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
            || {
                x.fetch_add(1, Ordering::SeqCst);
            },
        ))
        .unwrap();
        assert_eq!(launched.load(Ordering::SeqCst), 1);
        assert_eq!(exited.load(Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_launch_does_not_exit() {
        let dir = temp_dir("launch-fail");
        let state = ready_state(&dir);
        let exited = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let x = Arc::clone(&exited);
        let err = block_on(update_install_in(
            &state,
            || async { Ok(()) },
            |_: &()| Err(UpdateError::LaunchFailed),
            || {
                x.fetch_add(1, Ordering::SeqCst);
            },
        ))
        .unwrap_err();
        assert_eq!(err.code, "update_launch_failed");
        assert_eq!(exited.load(Ordering::SeqCst), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_listed_code_is_produced_by_a_variant() {
        // ALL is exhaustive by construction (`position` has no wildcard arm); the codes it
        // yields must all be in the IPC list.
        for (i, e) in UpdateError::ALL.into_iter().enumerate() {
            assert_eq!(e.position(), i);
            assert!(UPDATE_ERROR_CODES.contains(&e.code()), "{e:?}");
        }
    }
}
