//! `adapter_test` and `adapter_launch_preview` (P3-11). The connection test starts the agent of
//! one saved adapter in an empty directory AgentDock owns (`<app data>/adapter-test/<id>/`,
//! never a repository, so no project config is read), sends no prompt and writes no event.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use agentdock_acp::adapters::{
    connection_test, launch_preview, AdapterReport, LaunchPreview, PROBE_TIMEOUT,
};
use agentdock_acp::AdapterConfig;
use agentdock_policy::{PathIntent, ScopeDecision, WorkspaceScope};

use super::{
    adapter_error, adapter_file_source, list_adapters_at, when_ready, IpcError,
    LAUNCH_PREVIEW_CHANGED,
};
use crate::state::AppState;

/// Folder inside the app data directory that holds one scratch directory per adapter id.
pub const ADAPTER_TEST_DIR: &str = "adapter-test";

/// The error codes of `adapter_test` and `adapter_launch_preview` besides the `adapter_*` codes
/// of `adapter_error` (`LaunchPreviewChanged` is returned by `adapters_save`). IPC-only: the
/// TS mirror is checked by the `error_codes` of `adapter_report.json` / `launch_preview.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterTestError {
    Starting,
    StartupFailed,
    Internal,
    AppDataUnavailable,
    AdapterNotFound,
    TestRunning,
    ScratchUnavailable,
    LaunchPreviewChanged,
}

impl AdapterTestError {
    pub fn code(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::StartupFailed => "startup_failed",
            Self::Internal => "internal",
            Self::AppDataUnavailable => "app_data_unavailable",
            Self::AdapterNotFound => "adapter_not_found",
            Self::TestRunning => "test_running",
            Self::ScratchUnavailable => "scratch_unavailable",
            Self::LaunchPreviewChanged => LAUNCH_PREVIEW_CHANGED,
        }
    }

    fn ipc(self, message: &str) -> IpcError {
        IpcError {
            code: self.code().to_string(),
            message: message.to_string(),
        }
    }
}

/// Adapter ids with a connection test in progress (one test per adapter at a time).
static RUNNING: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

struct Running(String);

impl Running {
    fn claim(id: &str) -> Result<Self, IpcError> {
        let mut running = RUNNING.lock().unwrap_or_else(|e| e.into_inner());
        if !running.insert(id.to_string()) {
            return Err(AdapterTestError::TestRunning.ipc("a test of this adapter is running"));
        }
        Ok(Self(id.to_string()))
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

/// Connection test of the saved adapter `adapter_id` (P3-11 §1). The report is returned, not
/// stored; the frontend keeps the last one in memory.
#[tauri::command]
pub async fn adapter_test(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    adapter_id: String,
) -> Result<AdapterReport, IpcError> {
    adapter_test_in(&state, adapter_file_source(app), adapter_id).await
}

/// Body of `adapter_test`; nothing is read or started before Ready.
pub(crate) async fn adapter_test_in(
    state: &AppState,
    path: impl FnOnce() -> Result<PathBuf, IpcError> + Send + 'static,
    adapter_id: String,
) -> Result<AdapterReport, IpcError> {
    let ready = state.ready()?;
    let _running = Running::claim(&adapter_id)?;
    let data_dir = ready.data_dir.clone();
    let (cfg, scratch) = when_ready(state, move || {
        let file = list_adapters_at(&path()?)?;
        let cfg = file
            .adapters
            .into_iter()
            .find(|a| a.id == adapter_id)
            .ok_or_else(|| AdapterTestError::AdapterNotFound.ipc("no adapter with this id"))?;
        // Paths must exist and must not be shims before anything is started.
        cfg.validate().map_err(adapter_error)?;
        let scratch = fresh_scratch_dir(&data_dir, &cfg)?;
        Ok((cfg, scratch))
    })
    .await?;
    Ok(connection_test(&cfg, &scratch, PROBE_TIMEOUT, &ready.redactor).await)
}

/// Removes and recreates `<data_dir>/adapter-test/<id>/` (always empty when the agent starts)
/// and returns it after the `agentdock-policy` cwd scope check.
fn fresh_scratch_dir(data_dir: &Path, cfg: &AdapterConfig) -> Result<PathBuf, IpcError> {
    let unavailable =
        |_| AdapterTestError::ScratchUnavailable.ipc("the test folder could not be prepared");
    let root = data_dir.join(ADAPTER_TEST_DIR);
    std::fs::create_dir_all(&root).map_err(unavailable)?;
    let scope = WorkspaceScope::new(std::slice::from_ref(&root))
        .map_err(|_| AdapterTestError::ScratchUnavailable.ipc("the test folder is not usable"))?;
    // Built from the canonical root: an 8.3 spelling of the data dir (`RUNNER~1`) would make
    // the scope check ask instead of allow. `cfg.id` passed validation: one plain component.
    let canonical_root = scope
        .roots()
        .first()
        .ok_or_else(|| AdapterTestError::ScratchUnavailable.ipc("the test folder is not usable"))?;
    let dir = canonical_root.join(&cfg.id);
    match std::fs::remove_dir_all(&dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(unavailable(e)),
        _ => {}
    }
    std::fs::create_dir(&dir).map_err(unavailable)?;
    match scope.check(&dir.to_string_lossy(), None, PathIntent::Cwd) {
        ScopeDecision::Allow(scoped) => Ok(scoped.as_path().to_path_buf()),
        _ => Err(AdapterTestError::ScratchUnavailable.ipc("the test folder is not usable")),
    }
}

/// What a launch of `config` would run (P3-11). Pure: nothing is started or written.
#[tauri::command]
pub async fn adapter_launch_preview(
    state: tauri::State<'_, AppState>,
    config: AdapterConfig,
) -> Result<LaunchPreview, IpcError> {
    adapter_launch_preview_in(&state, config).await
}

/// Body of `adapter_launch_preview`.
pub(crate) async fn adapter_launch_preview_in(
    state: &AppState,
    config: AdapterConfig,
) -> Result<LaunchPreview, IpcError> {
    when_ready(state, move || {
        launch_preview(&config).map_err(adapter_error)
    })
    .await
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agentdock_acp::adapters::{AuthMethodView, ModeStatus, ProbeFailure, ProbeStage};
    use agentdock_acp::{AdapterError, Launch};
    use serde_json::Value;

    fn fixture(name: &str) -> Value {
        let text = match name {
            "report" => include_str!("../../tests/fixtures/ipc/adapter_report.json"),
            _ => include_str!("../../tests/fixtures/ipc/launch_preview.json"),
        };
        serde_json::from_str(text).unwrap()
    }

    fn strings(v: &Value) -> Vec<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().to_string())
            .collect()
    }

    fn codes<T: serde::Serialize>(all: &[T]) -> Vec<String> {
        all.iter()
            .map(|v| {
                serde_json::to_value(v)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect()
    }

    /// Every `adapter_*` code of `adapter_error`, then the codes of [`AdapterTestError`].
    fn error_codes() -> Vec<String> {
        let errors = [
            AdapterError::BadId,
            AdapterError::Duplicate(String::new()),
            AdapterError::TooMany,
            AdapterError::BadVersion,
            AdapterError::BadPath { field: "program" },
            AdapterError::Shim { field: "program" },
            AdapterError::BadScript,
            AdapterError::BadArg,
            AdapterError::ForbiddenEnv(String::new()),
            AdapterError::ForbiddenMode,
            AdapterError::Io(String::new()),
        ];
        // Exhaustive: a new variant does not compile until it is listed above.
        for e in &errors {
            match e {
                AdapterError::BadId
                | AdapterError::Duplicate(_)
                | AdapterError::TooMany
                | AdapterError::BadVersion
                | AdapterError::BadPath { .. }
                | AdapterError::Shim { .. }
                | AdapterError::BadScript
                | AdapterError::BadArg
                | AdapterError::ForbiddenEnv(_)
                | AdapterError::ForbiddenMode
                | AdapterError::Io(_) => {}
            }
        }
        let own = |e: AdapterTestError| match e {
            AdapterTestError::Starting
            | AdapterTestError::StartupFailed
            | AdapterTestError::Internal
            | AdapterTestError::AppDataUnavailable
            | AdapterTestError::AdapterNotFound
            | AdapterTestError::TestRunning
            | AdapterTestError::ScratchUnavailable
            | AdapterTestError::LaunchPreviewChanged => e.code().to_string(),
        };
        errors
            .into_iter()
            .map(|e| adapter_error(e).code)
            .chain(
                [
                    AdapterTestError::Starting,
                    AdapterTestError::StartupFailed,
                    AdapterTestError::Internal,
                    AdapterTestError::AppDataUnavailable,
                    AdapterTestError::AdapterNotFound,
                    AdapterTestError::TestRunning,
                    AdapterTestError::ScratchUnavailable,
                    AdapterTestError::LaunchPreviewChanged,
                ]
                .map(own),
            )
            .collect()
    }

    fn sample_report() -> AdapterReport {
        AdapterReport {
            adapter_id: "claude".into(),
            stage: ProbeStage::Done,
            error_code: None,
            agent_name: Some("claude-agent-acp".into()),
            agent_version: None,
            protocol_version: Some(1),
            auth_methods: vec![AuthMethodView {
                id: "claude-login".into(),
                name: Some("Log in with Claude".into()),
            }],
            modes: vec!["default".into(), "plan".into()],
            current_mode: Some("default".into()),
            saved_mode: Some("acceptEdits".into()),
            saved_mode_status: ModeStatus::Unavailable,
            stderr_tail: None,
        }
    }

    #[test]
    fn adapter_report_matches_fixture() {
        let f = fixture("report");
        assert_eq!(
            serde_json::to_value(sample_report()).unwrap(),
            f["report"],
            "Rust AdapterReport drifted from the TS contract fixture"
        );
        assert_eq!(strings(&f["error_codes"]), error_codes());
    }

    #[test]
    fn probe_enums_match_fixture() {
        let stage = |s: ProbeStage| match s {
            ProbeStage::Spawn
            | ProbeStage::Initialize
            | ProbeStage::NewSession
            | ProbeStage::Done => s,
        };
        let status = |s: ModeStatus| match s {
            ModeStatus::NotSet
            | ModeStatus::Available
            | ModeStatus::Unavailable
            | ModeStatus::Forbidden => s,
        };
        let failure = |s: ProbeFailure| match s {
            ProbeFailure::SpawnFailed
            | ProbeFailure::InitTimeout
            | ProbeFailure::ProtocolError
            | ProbeFailure::AuthRequired
            | ProbeFailure::Exited
            | ProbeFailure::SessionFailed => s,
        };
        let f = fixture("report");
        use ProbeStage as S;
        let stages = [S::Spawn, S::Initialize, S::NewSession, S::Done].map(stage);
        assert_eq!(strings(&f["stages"]), codes(&stages));
        use ModeStatus as M;
        let statuses = [M::NotSet, M::Available, M::Unavailable, M::Forbidden].map(status);
        assert_eq!(strings(&f["mode_statuses"]), codes(&statuses));
        use ProbeFailure as P;
        let failures = [
            P::SpawnFailed,
            P::InitTimeout,
            P::ProtocolError,
            P::AuthRequired,
            P::Exited,
            P::SessionFailed,
        ]
        .map(failure);
        assert_eq!(strings(&f["report_error_codes"]), codes(&failures));
    }

    #[test]
    fn launch_preview_matches_fixture() {
        let config = AdapterConfig {
            id: "codex".into(),
            label: "Codex".into(),
            launch: Launch::Executable {
                program: PathBuf::from("/opt/codex-acp"),
            },
            args: vec!["--acp".into()],
            auth_env_names: vec!["OPENAI_API_KEY".into()],
            extra_env: vec![("NO_COLOR".into(), "1".into())],
            permission_mode: None,
            client_fs: false,
        };
        let f = fixture("preview");
        assert_eq!(
            serde_json::to_value(launch_preview(&config).unwrap()).unwrap(),
            f["preview"],
            "Rust LaunchPreview drifted from the TS contract fixture"
        );
        assert_eq!(strings(&f["error_codes"]), error_codes());
    }

    #[test]
    fn commands_are_refused_until_ready_and_test_runs_once_per_adapter() {
        use tauri::async_runtime::block_on;
        let state = AppState::default();
        let config = AdapterConfig {
            id: "codex".into(),
            label: "Codex".into(),
            launch: Launch::Executable {
                program: PathBuf::from("/x"),
            },
            args: vec![],
            auth_env_names: vec![],
            extra_env: vec![],
            permission_mode: None,
            client_fs: false,
        };
        let err = block_on(adapter_launch_preview_in(&state, config)).unwrap_err();
        assert_eq!(err.code, "starting");
        let err = block_on(adapter_test_in(
            &state,
            || panic!("path read before Ready"),
            "codex".into(),
        ))
        .unwrap_err();
        assert_eq!(err.code, "starting");

        let first = Running::claim("p3-11-guard").unwrap();
        assert_eq!(
            Running::claim("p3-11-guard").err().unwrap().code,
            "test_running"
        );
        drop(first);
        drop(Running::claim("p3-11-guard").unwrap());
    }

    #[test]
    fn scratch_dir_is_emptied_and_inside_the_test_folder() {
        let data =
            std::env::temp_dir().join(format!("agent dock 測試-scratch-{}", std::process::id()));
        let cfg = AdapterConfig {
            id: "claude".into(),
            label: "Claude".into(),
            launch: Launch::Executable {
                program: PathBuf::from("/x"),
            },
            args: vec![],
            auth_env_names: vec![],
            extra_env: vec![],
            permission_mode: None,
            client_fs: false,
        };
        let dir = fresh_scratch_dir(&data, &cfg).unwrap();
        std::fs::write(dir.join("CLAUDE.md"), "left over").unwrap();
        let again = fresh_scratch_dir(&data, &cfg).unwrap();
        assert_eq!(std::fs::read_dir(&again).unwrap().count(), 0);
        assert!(again.ends_with(Path::new(ADAPTER_TEST_DIR).join("claude")));
        let _ = std::fs::remove_dir_all(data);
    }

    /// CI runners' temp dir is an 8.3 spelling (`RUNNER~1`); the scope check asks for such a
    /// path, so the scratch dir must be built from the canonical root.
    #[cfg(windows)]
    #[test]
    fn scratch_dir_works_under_an_8_3_data_dir() {
        use std::os::windows::process::CommandExt;
        let long = std::env::temp_dir().join(format!(
            "agentdock scratch long name {}",
            std::process::id()
        ));
        std::fs::create_dir_all(&long).unwrap();
        let cmd = Path::new(&std::env::var_os("SystemRoot").unwrap())
            .join("System32")
            .join("cmd.exe");
        let out = std::process::Command::new(cmd)
            .raw_arg(format!(
                "/c for %I in (\"{}\") do @echo %~sI",
                long.display()
            ))
            .output()
            .unwrap();
        let short = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let cfg = AdapterConfig {
            id: "codex".into(),
            label: "Codex".into(),
            launch: Launch::Executable {
                program: PathBuf::from("/x"),
            },
            args: vec![],
            auth_env_names: vec![],
            extra_env: vec![],
            permission_mode: None,
            client_fs: false,
        };
        let result = fresh_scratch_dir(Path::new(&short), &cfg);
        let _ = std::fs::remove_dir_all(&long);
        // Volumes without 8.3 names give the long path back; the test then proves nothing new.
        assert!(
            short.contains('~') || short == long.display().to_string(),
            "{short}"
        );
        assert!(result
            .unwrap()
            .ends_with(Path::new(ADAPTER_TEST_DIR).join("codex")));
    }
}
