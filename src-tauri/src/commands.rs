//! Typed IPC commands. The frontend only reaches Rust through these (docs/architecture.md line 28).

pub mod startup;

use std::path::{Path, PathBuf};

use agentdock_acp::adapters::discover::{discover, Candidate, DiscoverEnv};
use agentdock_acp::{load_adapter_file, save_adapter_file, AdapterError, AdapterFile};
use serde::Serialize;
use tauri::Manager;

use crate::state::AppState;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct AppInfo {
    /// `CARGO_PKG_VERSION` of agentdock-desktop.
    pub app_version: String,
    /// `agentdock_core::crate_version()`.
    pub core_version: String,
    /// `agentdock_core::SCHEMA_VERSION`.
    pub schema_version: u32,
    /// `std::env::consts::OS`, e.g. "windows".
    pub platform: String,
}

/// Error shape returned by every command (later packets reuse it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct IpcError {
    /// Stable machine code, e.g. "not_found".
    pub code: String,
    /// Human text; never contains secrets or env values.
    pub message: String,
}

/// Static build information only: no user paths, user names or environment values.
#[tauri::command]
pub fn app_info() -> AppInfo {
    AppInfo {
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        core_version: agentdock_core::crate_version().to_string(),
        schema_version: agentdock_core::SCHEMA_VERSION,
        platform: std::env::consts::OS.to_string(),
    }
}

/// Fixed values shared with the TS contract fixture (`tests/fixtures/ipc/app_info.json`).
pub fn sample_app_info() -> AppInfo {
    AppInfo {
        app_version: "0.0.0-fixture".to_string(),
        core_version: "0.0.0-fixture".to_string(),
        schema_version: 1,
        platform: "fixture-os".to_string(),
    }
}

/// File name of the adapter file inside the app data directory (P3-6). It is the only place
/// adapters are read from; no command takes a path from the frontend.
const ADAPTER_FILE_NAME: &str = "adapters.json";

fn adapter_error(err: AdapterError) -> IpcError {
    let code = match err {
        AdapterError::BadId => "adapter_bad_id",
        AdapterError::Duplicate(_) => "adapter_duplicate_id",
        AdapterError::TooMany => "adapter_too_many",
        AdapterError::BadVersion => "adapter_bad_version",
        AdapterError::BadPath { .. } => "adapter_bad_path",
        AdapterError::Shim { .. } => "adapter_shim",
        AdapterError::BadScript => "adapter_bad_script",
        AdapterError::BadArg => "adapter_bad_arg",
        AdapterError::ForbiddenEnv(_) => "adapter_forbidden_env",
        AdapterError::Io(_) => "adapter_io",
    };
    IpcError {
        code: code.to_string(),
        // The error text carries ids, variable names and error kinds, never values or paths.
        message: err.to_string(),
    }
}

fn adapter_file_path(app: &tauri::AppHandle) -> Result<PathBuf, IpcError> {
    let dir = app.path().app_data_dir().map_err(|_| IpcError {
        code: "app_data_unavailable".to_string(),
        message: "the app data directory could not be resolved".to_string(),
    })?;
    Ok(dir.join(ADAPTER_FILE_NAME))
}

fn list_adapters_at(path: &Path) -> Result<AdapterFile, IpcError> {
    load_adapter_file(path).map_err(adapter_error)
}

fn save_adapters_at(path: &Path, file: &AdapterFile) -> Result<(), IpcError> {
    save_adapter_file(path, file).map_err(adapter_error)
}

fn join_error(_: tauri::Error) -> IpcError {
    IpcError {
        code: "internal".to_string(),
        message: "the background task failed".to_string(),
    }
}

/// The startup gate of every command except `app_info` (static build constants, P1-2 fixture
/// contract) and `startup_status`: before Ready it answers `starting`, after a failed startup
/// `startup_failed` (for example a second instance must never overwrite the first instance's
/// files), and only then runs `job` off the async runtime.
async fn when_ready<T: Send + 'static>(
    state: &AppState,
    job: impl FnOnce() -> Result<T, IpcError> + Send + 'static,
) -> Result<T, IpcError> {
    state.ready()?;
    tauri::async_runtime::spawn_blocking(job)
        .await
        .map_err(join_error)?
}

/// Adapters from `<app data>/adapters.json` (empty when the file does not exist).
#[tauri::command]
pub async fn adapters_list(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<AdapterFile, IpcError> {
    when_ready(&state, move || list_adapters_at(&adapter_file_path(&app)?)).await
}

/// npm-installed agents found on this machine. Suggestions only: nothing is written until the
/// user confirms and the frontend calls `adapters_save`.
#[tauri::command]
pub async fn adapters_discover(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<Candidate>, IpcError> {
    when_ready(&state, || Ok(discover(&DiscoverEnv::from_host()))).await
}

/// Validates `file` in Rust (paths, shims, `extra_env` denylist, limits) and writes it
/// atomically. The frontend never chooses the file path.
#[tauri::command]
pub async fn adapters_save(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    file: AdapterFile,
) -> Result<(), IpcError> {
    when_ready(&state, move || {
        save_adapters_at(&adapter_file_path(&app)?, &file)
    })
    .await
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agentdock_acp::{AdapterConfig, Launch};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("agent dock 測試-ipc-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_adapter_file_lists_as_empty() {
        let dir = temp_dir("missing");
        let file = list_adapters_at(&dir.join(ADAPTER_FILE_NAME)).unwrap();
        assert!(file.adapters.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn save_rejects_forbidden_env_and_writes_nothing() {
        let dir = temp_dir("forbidden");
        let program = dir.join(if cfg!(windows) { "agent.exe" } else { "agent" });
        std::fs::write(&program, "").unwrap();
        let file = AdapterFile {
            version: 1,
            adapters: vec![AdapterConfig {
                id: "claude".into(),
                label: "Claude".into(),
                launch: Launch::Executable { program },
                args: vec![],
                auth_env_names: vec![],
                extra_env: vec![("XDG_CONFIG_HOME".into(), "/elsewhere".into())],
            }],
        };
        let target = dir.join(ADAPTER_FILE_NAME);
        let err = save_adapters_at(&target, &file).unwrap_err();
        assert_eq!(err.code, "adapter_forbidden_env");
        assert!(!err.message.contains("elsewhere"), "values never appear");
        assert!(!target.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn one_adapter(dir: &Path) -> AdapterFile {
        let program = dir.join(if cfg!(windows) { "agent.exe" } else { "agent" });
        std::fs::write(&program, "").unwrap();
        AdapterFile {
            version: 1,
            adapters: vec![AdapterConfig {
                id: "claude".into(),
                label: "Claude".into(),
                launch: Launch::Executable { program },
                args: vec![],
                auth_env_names: vec![],
                extra_env: vec![],
            }],
        }
    }

    /// `adapters_save` through the same gate the command uses: before Ready and after a failed
    /// startup (e.g. a second instance) nothing is written.
    #[test]
    fn save_is_refused_and_writes_nothing_until_ready() {
        let dir = temp_dir("gate");
        let target = dir.join(ADAPTER_FILE_NAME);
        let save = |state: &AppState| {
            let (target, file) = (target.clone(), one_adapter(&dir));
            tauri::async_runtime::block_on(when_ready(state, move || {
                save_adapters_at(&target, &file)
            }))
        };

        let starting = AppState::default();
        assert_eq!(save(&starting).unwrap_err().code, "starting");
        assert!(!target.exists());

        let failed = AppState::default();
        failed.set(Err(crate::state::StartupStatus::Failed {
            code: "already_running".into(),
            message: "already open".into(),
            backup: None,
        }));
        assert_eq!(save(&failed).unwrap_err().code, "startup_failed");
        assert!(!target.exists());

        let ready = AppState::default();
        let boot = crate::bootstrap::bootstrap(crate::bootstrap::BootstrapInput {
            data_dir: dir.join("app data"),
            host_env: &[],
            home_dirs: vec![],
            now: agentdock_core::time::Timestamp::now(),
        })
        .unwrap();
        ready.set(Ok(std::sync::Arc::new(boot)));
        save(&ready).unwrap();
        assert!(target.exists());
        drop(ready);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn error_codes_are_stable_snake_case() {
        let err = adapter_error(AdapterError::Duplicate("claude".into()));
        assert_eq!(err.code, "adapter_duplicate_id");
        assert_eq!(
            adapter_error(AdapterError::BadVersion).code,
            "adapter_bad_version"
        );
    }
}
