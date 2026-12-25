//! Typed IPC commands. The frontend only reaches Rust through these (docs/architecture.md line 28).

pub mod acceptance;
pub mod acknowledge;
pub mod adapter_test;
pub mod approvals;
pub mod attention;
pub mod changes;
pub mod check_settings;
pub mod checks;
pub mod ci;
pub mod dogfood;
pub mod environment;
pub mod legacy_data;
pub mod policy_settings;
pub mod project_tier;
pub mod projects;
pub mod publish;
pub mod review;
pub mod session_config;
pub mod startup;
pub mod tasks;
pub mod transcript;
pub mod trust;
pub mod update;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use agentdock_acp::adapters::discover::{discover, Candidate, DiscoverEnv};
use agentdock_acp::adapters::launch_preview;
use agentdock_acp::{load_adapter_file, save_adapter_file, AdapterError, AdapterFile};
use serde::Serialize;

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

/// Static build information only: no user paths, user names or environment values. Like every
/// command except `startup_status`, it answers `starting` / `startup_failed` until startup is
/// Ready. The JSON of `Ok(info)` is the same `AppInfo` object as before (P1-2 fixture contract).
#[tauri::command]
pub fn app_info(state: tauri::State<'_, AppState>) -> Result<AppInfo, IpcError> {
    app_info_in(&state)
}

/// Body of `app_info`.
pub(crate) fn app_info_in(state: &AppState) -> Result<AppInfo, IpcError> {
    state.ready()?;
    Ok(current_app_info())
}

/// What `app_info` returns once Ready.
pub fn current_app_info() -> AppInfo {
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
pub(crate) const ADAPTER_FILE_NAME: &str = "adapters.json";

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
        AdapterError::ForbiddenMode => "adapter_forbidden_mode",
        AdapterError::RequiresBuiltin => "adapter_requires_builtin",
        AdapterError::ForbiddenArg(_) => "adapter_forbidden_arg",
        AdapterError::FirstArgFixed { .. } => "adapter_first_arg_fixed",
        AdapterError::ModeFixed { .. } => "adapter_mode_fixed",
        AdapterError::Io(_) => "adapter_io",
    };
    IpcError {
        code: code.to_string(),
        // The error text carries ids, variable names and error kinds, never values or paths.
        message: err.to_string(),
    }
}

fn adapter_file_path(app: &tauri::AppHandle) -> Result<PathBuf, IpcError> {
    Ok(crate::data_dir::resolve_data_dirs(app)?
        .data_dir
        .join(ADAPTER_FILE_NAME))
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

/// The startup gate of the async command bodies: before Ready it answers `starting`, after a
/// failed startup `startup_failed` (for example a second instance must never overwrite the first
/// instance's files), and only then runs `job` off the async runtime.
async fn when_ready<T: Send + 'static>(
    state: &AppState,
    job: impl FnOnce() -> Result<T, IpcError> + Send + 'static,
) -> Result<T, IpcError> {
    state.ready()?;
    tauri::async_runtime::spawn_blocking(job)
        .await
        .map_err(join_error)?
}

type PathSource = Box<dyn FnOnce() -> Result<PathBuf, IpcError> + Send>;

fn adapter_file_source(app: tauri::AppHandle) -> PathSource {
    Box::new(move || adapter_file_path(&app))
}

/// `adapters_list`: the file plus the entries AgentDock refuses to start (P3-12).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AdapterListView {
    #[serde(flatten)]
    pub file: AdapterFile,
    /// Adapter id → the `adapter_*` code of `AdapterConfig::check_launch_rules`.
    pub issues: BTreeMap<String, String>,
}

/// Adapters from `<app data>/adapters.json` (empty when the file does not exist).
#[tauri::command]
pub async fn adapters_list(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<AdapterListView, IpcError> {
    adapters_list_in(&state, adapter_file_source(app)).await
}

/// Body of `adapters_list`; `path` is only called once Ready.
pub(crate) async fn adapters_list_in(
    state: &AppState,
    path: impl FnOnce() -> Result<PathBuf, IpcError> + Send + 'static,
) -> Result<AdapterListView, IpcError> {
    when_ready(state, move || {
        let file = list_adapters_at(&path()?)?;
        let issues = file
            .adapters
            .iter()
            .filter_map(|a| {
                Some((
                    a.id.clone(),
                    adapter_error(a.check_launch_rules().err()?).code,
                ))
            })
            .collect();
        Ok(AdapterListView { file, issues })
    })
    .await
}

/// npm-installed agents found on this machine. Suggestions only: nothing is written until the
/// user confirms and the frontend calls `adapters_save`.
#[tauri::command]
pub async fn adapters_discover(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<Candidate>, IpcError> {
    adapters_discover_in(&state, || discover(&DiscoverEnv::from_host())).await
}

/// Body of `adapters_discover`; `find` is only called once Ready.
pub(crate) async fn adapters_discover_in(
    state: &AppState,
    find: impl FnOnce() -> Vec<Candidate> + Send + 'static,
) -> Result<Vec<Candidate>, IpcError> {
    when_ready(state, move || Ok(find())).await
}

/// Error code of `adapters_save` when a new or changed adapter's launch is not the one the user
/// was shown (P3-11).
pub const LAUNCH_PREVIEW_CHANGED: &str = "launch_preview_changed";

/// Validates `file` in Rust (paths, shims, `extra_env` denylist, limits) and writes it
/// atomically. The frontend never chooses the file path. `shown_digests` (adapter id →
/// `adapter_launch_preview` digest) must cover every adapter that is new or changed against
/// the file on disk (P3-11).
#[tauri::command]
pub async fn adapters_save(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    file: AdapterFile,
    shown_digests: BTreeMap<String, String>,
) -> Result<(), IpcError> {
    adapters_save_in(&state, adapter_file_source(app), file, shown_digests).await
}

/// Body of `adapters_save`; `path` is only called (and the file only written) once Ready.
pub(crate) async fn adapters_save_in(
    state: &AppState,
    path: impl FnOnce() -> Result<PathBuf, IpcError> + Send + 'static,
    file: AdapterFile,
    shown_digests: BTreeMap<String, String>,
) -> Result<(), IpcError> {
    when_ready(state, move || {
        let path = path()?;
        check_shown(&path, &file, &shown_digests)?;
        save_adapters_at(&path, &file)
    })
    .await
}

/// Every adapter of `file` that is not on disk unchanged must have the digest of its current
/// launch preview in `shown`, so nothing AgentDock saves runs other than shown. A file on disk
/// that cannot be read counts as empty (every adapter needs a digest).
fn check_shown(
    path: &Path,
    file: &AdapterFile,
    shown: &BTreeMap<String, String>,
) -> Result<(), IpcError> {
    let on_disk = load_adapter_file(path).unwrap_or_else(|_| AdapterFile::empty());
    for cfg in file
        .adapters
        .iter()
        .filter(|c| !on_disk.adapters.contains(c))
    {
        let preview = launch_preview(cfg).map_err(adapter_error)?;
        if shown.get(&cfg.id) != Some(&preview.digest) {
            return Err(IpcError {
                code: LAUNCH_PREVIEW_CHANGED.to_string(),
                message: format!(
                    "the launch of adapter {} is not the one that was shown; review it again",
                    cfg.id
                ),
            });
        }
    }
    Ok(())
}
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agentdock_acp::{AdapterConfig, Launch};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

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
                permission_mode: None,
                client_fs: false,
                terms_ack_version: None,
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
                permission_mode: None,
                client_fs: false,
                terms_ack_version: None,
            }],
        }
    }

    /// The digests the frontend sends after showing every adapter's launch preview.
    fn shown(file: &AdapterFile) -> BTreeMap<String, String> {
        file.adapters
            .iter()
            .map(|c| (c.id.clone(), launch_preview(c).unwrap().digest))
            .collect()
    }

    #[test]
    fn save_requires_shown_digest() {
        let dir = temp_dir("digest");
        let target = dir.join(ADAPTER_FILE_NAME);
        let file = one_adapter(&dir);
        let mut other = file.clone();
        other.adapters[0].args = vec!["--other".into()];
        for digests in [BTreeMap::new(), shown(&other)] {
            let err = check_shown(&target, &file, &digests).unwrap_err();
            assert_eq!(err.code, LAUNCH_PREVIEW_CHANGED);
        }
        check_shown(&target, &file, &shown(&file)).unwrap();
        save_adapters_at(&target, &file).unwrap();
        let written = std::fs::read(&target).unwrap();
        // Unchanged adapters need no digest; a changed one does, and nothing is written.
        check_shown(&target, &file, &BTreeMap::new()).unwrap();
        let err = check_shown(&target, &other, &shown(&file)).unwrap_err();
        assert_eq!(err.code, LAUNCH_PREVIEW_CHANGED);
        let state = ready_state(&dir);
        let (_, path) = tracked(&target);
        let err =
            tauri::async_runtime::block_on(adapters_save_in(&state, path, other, shown(&file)))
                .unwrap_err();
        assert_eq!(err.code, LAUNCH_PREVIEW_CHANGED);
        assert_eq!(std::fs::read(&target).unwrap(), written, "file unchanged");
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Entries that break the launch rules are listed with their code and stop neither the list
    /// nor a save of another adapter; a changed one is refused, and nothing is written.
    #[test]
    fn adapters_list_reports_issues() {
        let dir = temp_dir("issues");
        let target = dir.join(ADAPTER_FILE_NAME);
        let program = dir.join(if cfg!(windows) { "agent.exe" } else { "agent" });
        let agy = dir.join(if cfg!(windows) { "agy.exe" } else { "agy" });
        for path in [&program, &agy] {
            std::fs::write(path, "").unwrap();
        }
        let entry = |id: &str, program: &Path, args: &[&str]| {
            serde_json::json!({"id": id, "label": id, "args": args,
                "launch": {"type": "executable", "program": program}})
        };
        let text = serde_json::json!({"version": 1, "adapters": [
            entry("my-agy", &agy, &["acp"]),
            entry("antigravity", &agy, &["acp"]),
            entry("codex", &program, &["--dangerously-x"]),
            entry("claude", &program, &[]),
            entry("antigravity-2", &program, &["/c", "agy --dangerously-skip-permissions acp"]),
            entry("antigravity-3", &agy, &["acp", "--gemini-dir", "x"]),
        ]});
        std::fs::write(&target, text.to_string()).unwrap();
        let state = ready_state(&dir);
        let list = || {
            let (_, path) = tracked(&target);
            tauri::async_runtime::block_on(adapters_list_in(&state, path)).unwrap()
        };
        let save = |file: AdapterFile, digests| {
            let (_, path) = tracked(&target);
            tauri::async_runtime::block_on(adapters_save_in(&state, path, file, digests))
        };
        let view = serde_json::to_value(list()).unwrap();
        assert_eq!(view["version"], 1);
        assert_eq!(view["adapters"].as_array().unwrap().len(), 6);
        assert_eq!(
            view["issues"],
            serde_json::json!({
                "my-agy": "adapter_requires_builtin",
                "antigravity": "adapter_mode_fixed",
                "codex": "adapter_forbidden_arg",
                "antigravity-2": "adapter_first_arg_fixed",
                "antigravity-3": "adapter_first_arg_fixed",
            })
        );

        let mut file = list().file;
        file.adapters[3].label = "Claude Code".into();
        let digest = launch_preview(&file.adapters[3]).unwrap().digest;
        save(
            file.clone(),
            BTreeMap::from([("claude".to_string(), digest)]),
        )
        .unwrap();
        assert_eq!(list().file, file);
        let written = std::fs::read(&target).unwrap();
        file.adapters[0].label = "changed".into();
        let err = save(file, BTreeMap::new()).unwrap_err();
        assert_eq!(err.code, "adapter_requires_builtin");
        assert_eq!(std::fs::read(&target).unwrap(), written, "file unchanged");
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The script of a hand-edited Antigravity entry is an argument in front of `acp`.
    #[test]
    fn adapters_list_reports_antigravity_node_scripts() {
        let dir = temp_dir("script-issues");
        let target = dir.join(ADAPTER_FILE_NAME);
        let agy = dir.join(if cfg!(windows) { "agy.exe" } else { "agy" });
        std::fs::write(&agy, "").unwrap();
        let entry = |id: &str, script: &str| {
            serde_json::json!({"id": id, "label": id, "args": ["acp"], "permission_mode": "default",
                "launch": {"type": "node_script", "node": agy, "script": script}})
        };
        let text = serde_json::json!({"version": 1, "adapters": [
            entry("antigravity", "--dangerously-skip-permissions"),
            entry("antigravity-2", "--gemini-dir=x"),
            entry("antigravity-3", "/c agy --dangerously-skip-permissions"),
        ]});
        std::fs::write(&target, text.to_string()).unwrap();
        let state = ready_state(&dir);
        let (_, path) = tracked(&target);
        let list = tauri::async_runtime::block_on(adapters_list_in(&state, path)).unwrap();
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
        assert_eq!(
            serde_json::to_value(list).unwrap()["issues"],
            serde_json::json!({
                "antigravity": "adapter_forbidden_arg",
                "antigravity-2": "adapter_first_arg_fixed",
                "antigravity-3": "adapter_first_arg_fixed",
            })
        );
    }

    fn failed_state() -> AppState {
        let state = AppState::default();
        state.set(Err(crate::state::StartupStatus::Failed {
            code: "already_running".into(),
            message: "already open".into(),
            backup: None,
            data_dir: None,
        }));
        state
    }

    fn ready_state(dir: &Path) -> AppState {
        let state = AppState::default();
        let boot = crate::bootstrap::bootstrap(crate::bootstrap::BootstrapInput {
            data_dir: dir.join("app data"),
            host_env: &[],
            home_dirs: vec![],
            now: agentdock_core::time::Timestamp::now(),
        })
        .unwrap();
        state.set(Ok(std::sync::Arc::new(boot)));
        state
    }

    /// A path source that records whether the command body ever asked for the path.
    fn tracked(target: &Path) -> (Arc<AtomicBool>, PathSource) {
        let used = Arc::new(AtomicBool::new(false));
        let (flag, target) = (Arc::clone(&used), target.to_path_buf());
        (
            used,
            Box::new(move || {
                flag.store(true, Ordering::SeqCst);
                Ok(target)
            }),
        )
    }

    /// Every command body except `startup_status` (`app_info` and the three `adapters_*`) refuses
    /// before Ready and after a failed startup, touches no file and never runs its job; once Ready
    /// it works. Removing the gate from any one body makes this test fail.
    #[test]
    fn every_command_is_refused_until_ready() {
        let dir = temp_dir("gate");
        let target = dir.join(ADAPTER_FILE_NAME);
        use tauri::async_runtime::block_on;
        for (state, code) in [
            (AppState::default(), "starting"),
            (failed_state(), "startup_failed"),
        ] {
            assert_eq!(app_info_in(&state).unwrap_err().code, code);

            let (used, path) = tracked(&target);
            let err = block_on(adapters_list_in(&state, path)).unwrap_err();
            assert_eq!(err.code, code);
            assert!(!used.load(Ordering::SeqCst), "list ran before Ready");

            let ran = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&ran);
            let err = block_on(adapters_discover_in(&state, move || {
                flag.store(true, Ordering::SeqCst);
                vec![]
            }))
            .unwrap_err();
            assert_eq!(err.code, code);
            assert!(!ran.load(Ordering::SeqCst), "discover ran before Ready");

            let (used, path) = tracked(&target);
            let file = one_adapter(&dir);
            let err =
                block_on(adapters_save_in(&state, path, file.clone(), shown(&file))).unwrap_err();
            assert_eq!(err.code, code);
            assert!(!used.load(Ordering::SeqCst), "save ran before Ready");
            assert!(!target.exists(), "nothing written before Ready");

            let missing = dir.join("missing").display().to_string();
            for err in [
                block_on(projects::projects_list_in(&state)).unwrap_err(),
                block_on(projects::project_register_in(
                    &state, missing, None, None, None, None,
                ))
                .unwrap_err(),
                block_on(projects::project_remove_in(&state, "prj_x")).unwrap_err(),
            ] {
                assert_eq!(err.code, code);
            }
        }

        let ready = ready_state(&dir);
        assert_eq!(app_info_in(&ready).unwrap(), current_app_info());
        let (_, path) = tracked(&target);
        let file = one_adapter(&dir);
        block_on(adapters_save_in(&ready, path, file.clone(), shown(&file))).unwrap();
        assert!(target.exists());
        let (_, path) = tracked(&target);
        assert_eq!(
            block_on(adapters_list_in(&ready, path))
                .unwrap()
                .file
                .adapters
                .len(),
            1
        );
        assert!(block_on(adapters_discover_in(&ready, Vec::new))
            .unwrap()
            .is_empty());
        assert!(block_on(projects::projects_list_in(&ready))
            .unwrap()
            .is_empty());
        let missing = dir.join("missing").display().to_string();
        let err = block_on(projects::project_register_in(
            &ready, missing, None, None, None, None,
        ))
        .unwrap_err();
        assert_eq!(err.code, "not_found");
        let err = block_on(projects::project_remove_in(&ready, "prj_x")).unwrap_err();
        assert_eq!(err.code, "unknown_project");
        drop(ready);
        let _ = std::fs::remove_dir_all(dir);
    }
    /// Detection to saved entry (PR #265): adding a detected `agy` passes the launch rules and
    /// confirms nothing, so no task can use it before the user confirms the terms.
    #[test]
    fn a_detected_agy_is_saved_unconfirmed() {
        use tauri::async_runtime::block_on;
        let dir = temp_dir("detected-agy");
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join(if cfg!(windows) { "agy.exe" } else { "agy" }), "").unwrap();
        let ready = ready_state(&dir);
        let env = DiscoverEnv {
            npm_global_roots: vec![],
            path_dirs: vec![bin],
            agent_bin_dirs: vec![],
        };
        let found = block_on(adapters_discover_in(&ready, move || discover(&env))).unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
        let file = AdapterFile {
            version: 1,
            adapters: vec![found[0].suggested.clone()],
        };
        let target = dir.join(ADAPTER_FILE_NAME);
        let path = target.clone();
        block_on(adapters_save_in(
            &ready,
            move || Ok(path),
            file.clone(),
            shown(&file),
        ))
        .unwrap();
        let listed = block_on(adapters_list_in(&ready, move || Ok(target))).unwrap();
        assert!(listed.issues.is_empty(), "{:?}", listed.issues);
        let saved = &listed.file.adapters[0];
        assert_eq!(saved.id, "antigravity");
        assert_eq!(saved.terms_ack_version, None);
        assert!(!saved.terms_acknowledged());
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
        assert_eq!(
            adapter_error(AdapterError::ForbiddenMode).code,
            "adapter_forbidden_mode"
        );
    }
}
