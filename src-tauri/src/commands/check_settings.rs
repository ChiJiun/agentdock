//! The check settings screen (P6-4): one project's entries of `<app data>/checks.json` and the
//! templates. The frontend never sends a path to the file; validation, the digest lock and the
//! write are `agentdock_integrations::checks::edit`'s.
//!
//! IPC-only values (mirrored by `src-tauri/tests/fixtures/ipc/check_settings_view.json`): the
//! codes of [`check_edit_error_code`] and the `TemplateId` strings. A project that is not
//! registered or was removed is `unknown_project`; a failed registry read is `store_failed`.

use std::path::PathBuf;

use agentdock_core::ProjectId;
use agentdock_integrations::checks::edit::{
    load_project_checks, save_project_checks, CheckEditError, FileDigest,
};
use agentdock_integrations::checks::templates::{resolve_template, CheckTemplate, TemplateId};
use agentdock_integrations::checks::CheckDef;
use serde::Serialize;

use crate::bootstrap::CHECKS_FILE_NAME;
use crate::commands::{when_ready, IpcError};
use crate::state::{AppState, Ready};

/// What `checks_load` returns (IPC-only; `check_settings_view.json` `view`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectChecksView {
    pub checks: Vec<CheckDef>,
    /// Sent back unchanged with `checks_save`.
    pub digest: FileDigest,
}

/// What `checks_save` returns: the digest of the file it wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SavedChecks {
    pub digest: FileDigest,
}

/// The stable IPC code of every [`CheckEditError`] variant (exhaustive `match`).
pub fn check_edit_error_code(err: &CheckEditError) -> &'static str {
    match err {
        CheckEditError::ChangedOnDisk => "checks_changed_on_disk",
        CheckEditError::Invalid { .. } => "checks_invalid",
        CheckEditError::Config(_) => "checks_unreadable",
        CheckEditError::Io => "checks_write_failed",
        CheckEditError::UnknownFields(_) => "checks_unknown_fields",
    }
}

/// The message is the error's `Display`: an index, a fixed reason, a key path or an error kind,
/// never a value from the file.
fn check_edit_error(err: CheckEditError) -> IpcError {
    IpcError {
        code: check_edit_error_code(&err).to_string(),
        message: err.to_string(),
    }
}

/// Only a registered, not removed project has checks to edit.
fn live_project(ready: &Ready, project_id: &str) -> Result<(), IpcError> {
    let unknown = || IpcError {
        code: "unknown_project".to_string(),
        message: "unknown project".to_string(),
    };
    let id = ProjectId::parse(project_id).map_err(|_| unknown())?;
    let row = ready.store.project(&id).map_err(|_| IpcError {
        code: "store_failed".to_string(),
        message: "the project registry could not be read".to_string(),
    })?;
    match row {
        Some(row) if row.removed_at.is_none() => Ok(()),
        _ => Err(unknown()),
    }
}

/// The project's checks and the digest of the file they came from.
#[tauri::command]
pub async fn checks_load(
    state: tauri::State<'_, AppState>,
    project_id: String,
) -> Result<ProjectChecksView, IpcError> {
    checks_load_in(&state, project_id).await
}

/// Body of `checks_load`.
pub(crate) async fn checks_load_in(
    state: &AppState,
    project_id: String,
) -> Result<ProjectChecksView, IpcError> {
    let ready = state.ready()?;
    when_ready(state, move || {
        live_project(&ready, &project_id)?;
        let path = ready.data_dir.join(CHECKS_FILE_NAME);
        let (checks, digest) = load_project_checks(&path, &project_id).map_err(check_edit_error)?;
        Ok(ProjectChecksView { checks, digest })
    })
    .await
}

/// Replaces the project's checks; `digest` is the one the screen last got.
#[tauri::command]
pub async fn checks_save(
    state: tauri::State<'_, AppState>,
    project_id: String,
    checks: Vec<CheckDef>,
    digest: String,
) -> Result<SavedChecks, IpcError> {
    checks_save_in(&state, project_id, checks, digest).await
}

/// Body of `checks_save`.
pub(crate) async fn checks_save_in(
    state: &AppState,
    project_id: String,
    checks: Vec<CheckDef>,
    digest: String,
) -> Result<SavedChecks, IpcError> {
    let ready = state.ready()?;
    when_ready(state, move || {
        live_project(&ready, &project_id)?;
        let path = ready.data_dir.join(CHECKS_FILE_NAME);
        save_project_checks(&path, &project_id, checks, &FileDigest(digest))
            .map(|digest| SavedChecks { digest })
            .map_err(check_edit_error)
    })
    .await
}

/// Every template, with the programs found on the `PATH` AgentDock runs with. Nothing is run.
#[tauri::command]
pub async fn check_templates(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<CheckTemplate>, IpcError> {
    let path_dirs = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
    check_templates_in(&state, path_dirs).await
}

/// Body of `check_templates`; `path_dirs` is the host's (injected by tests).
pub(crate) async fn check_templates_in(
    state: &AppState,
    path_dirs: Vec<PathBuf>,
) -> Result<Vec<CheckTemplate>, IpcError> {
    when_ready(state, move || {
        Ok([
            TemplateId::RustCargoTest,
            TemplateId::NodeNpmTest,
            TemplateId::PythonPytest,
            TemplateId::Custom,
        ]
        .into_iter()
        .map(|id| resolve_template(id, &path_dirs))
        .collect())
    })
    .await
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agentdock_core::event::EventEnvelope;
    use agentdock_core::{EventId, Timestamp};
    use agentdock_integrations::checks::{CheckConfigError, CheckPlatform};
    use agentdock_store::{NewEvent, Store};
    use std::collections::BTreeSet;
    use std::path::Path;
    use std::sync::Arc;
    use tauri::async_runtime::block_on;

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!(
            "../../tests/fixtures/ipc/check_settings_view.json"
        ))
        .unwrap()
    }

    fn sample_def() -> CheckDef {
        CheckDef {
            name: "cargo test".into(),
            program: PathBuf::from(r"C:\tools\cargo.exe"),
            args: vec!["test".into(), "--workspace".into()],
            cwd: Some("web".into()),
            timeout_secs: Some(600),
            extra_env: vec![("CI".into(), "1".into())],
            platforms: Some(vec![CheckPlatform::Linux, CheckPlatform::Windows]),
        }
    }

    #[test]
    fn check_settings_view_matches_fixture() {
        let view = ProjectChecksView {
            checks: vec![sample_def()],
            digest: FileDigest("a".repeat(64)),
        };
        assert_eq!(serde_json::to_value(&view).unwrap(), fixture()["view"]);

        // A new variant fails to compile here until it is listed (and in the fixture).
        let all = [
            TemplateId::RustCargoTest,
            TemplateId::NodeNpmTest,
            TemplateId::PythonPytest,
            TemplateId::Custom,
        ];
        for id in all {
            match id {
                TemplateId::RustCargoTest
                | TemplateId::NodeNpmTest
                | TemplateId::PythonPytest
                | TemplateId::Custom => {}
            }
        }
        assert_eq!(serde_json::to_value(all).unwrap(), fixture()["templates"]);

        // What `check_templates` sends: every id once, in that order, as {id, def, program_found}.
        let dir = temp_dir("templates");
        let state = ready_state(&dir);
        let templates = block_on(check_templates_in(&state, vec![])).unwrap();
        let json = serde_json::to_value(&templates).unwrap();
        let ids: Vec<_> = templates.iter().map(|t| t.id).collect();
        assert_eq!(ids, all);
        assert_eq!(json[0]["id"], "rust_cargo_test");
        assert_eq!(json[0]["program_found"], false);
        assert_eq!(json[0]["def"]["program"], "");
        assert_eq!(json[3]["program_found"], true);
        drop(state);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_edit_codes_match_fixture() {
        let all = [
            CheckEditError::ChangedOnDisk,
            CheckEditError::Invalid {
                index: 0,
                reason: "x",
            },
            CheckEditError::Config(CheckConfigError::Json),
            CheckEditError::Io,
            CheckEditError::UnknownFields("note".into()),
        ];
        // A new variant fails to compile here until it is listed above and in the fixture.
        let position = |e: &CheckEditError| match e {
            CheckEditError::ChangedOnDisk => 0,
            CheckEditError::Invalid { .. } => 1,
            CheckEditError::Config(_) => 2,
            CheckEditError::Io => 3,
            CheckEditError::UnknownFields(_) => 4,
        };
        assert_eq!(
            all.iter().map(position).collect::<Vec<_>>(),
            [0, 1, 2, 3, 4]
        );
        let codes: Vec<&str> = all.iter().map(check_edit_error_code).collect();
        assert_eq!(serde_json::json!(codes), fixture()["error_codes"]);
        assert_eq!(codes.iter().collect::<BTreeSet<_>>().len(), codes.len());
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent dock 測試-check-settings-{tag}-{}",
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

    /// Contract fixture 15's first `project.registered` / `project.removed`, for `project`.
    fn project_event(store: &Store, kind: &str, project: &ProjectId) {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../docs/contracts/fixtures/15-project-registry.jsonl");
        let text = std::fs::read_to_string(path).unwrap();
        let mut v: serde_json::Value = text
            .lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
            .find(|v| v["type"] == kind)
            .unwrap();
        v["seq"] = 0.into();
        v["id"] = EventId::generate().as_str().into();
        v["project_id"] = project.as_str().into();
        let envelope: EventEnvelope = serde_json::from_value(v).unwrap();
        store
            .transact(|tx| tx.append(NewEvent { envelope }))
            .unwrap();
    }

    #[test]
    fn only_a_live_project_is_loaded_or_saved() {
        let dir = temp_dir("live");
        let state = ready_state(&dir);
        let ready = state.ready().unwrap();
        let path = ready.data_dir.join(CHECKS_FILE_NAME);
        let project = ProjectId::generate();
        let id = project.as_str().to_string();
        let mut def = sample_def();
        def.program = dir.join("cargo.exe");

        let refused = |id: &str| {
            let load = block_on(checks_load_in(&state, id.to_string())).unwrap_err();
            let save = block_on(checks_save_in(
                &state,
                id.to_string(),
                vec![def.clone()],
                "absent".into(),
            ))
            .unwrap_err();
            assert_eq!(
                (load.code.as_str(), save.code.as_str()),
                ("unknown_project", "unknown_project"),
                "{id}"
            );
        };
        refused("prj_x");
        refused(&id);
        assert!(!path.exists());

        project_event(&ready.store, "project.registered", &project);
        let view = block_on(checks_load_in(&state, id.clone())).unwrap();
        assert_eq!(view.digest.0, "absent");
        assert!(view.checks.is_empty());
        let saved = block_on(checks_save_in(
            &state,
            id.clone(),
            vec![def.clone()],
            view.digest.0.clone(),
        ))
        .unwrap();
        let view = block_on(checks_load_in(&state, id.clone())).unwrap();
        assert_eq!(view.checks, vec![def.clone()]);
        assert_eq!(view.digest, saved.digest);

        // The screen's digest is stale now.
        let err =
            block_on(checks_save_in(&state, id.clone(), vec![], "absent".into())).unwrap_err();
        assert_eq!(err.code, "checks_changed_on_disk");

        // A removed project is refused and its entry is not touched.
        let bytes = std::fs::read(&path).unwrap();
        project_event(&ready.store, "project.removed", &project);
        refused(&id);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        drop(state);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn commands_before_ready_are_starting() {
        let state = AppState::default();
        let codes = [
            block_on(checks_load_in(&state, "prj_x".into()))
                .unwrap_err()
                .code,
            block_on(checks_save_in(
                &state,
                "prj_x".into(),
                vec![],
                "absent".into(),
            ))
            .unwrap_err()
            .code,
            block_on(check_templates_in(&state, vec![]))
                .unwrap_err()
                .code,
        ];
        assert_eq!(codes, ["starting", "starting", "starting"]);
    }
}
