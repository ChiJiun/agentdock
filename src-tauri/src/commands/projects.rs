//! Project registry commands (P2-9b). The backend canonicalizes and checks the folder
//! (`ProjectService`); the frontend only sends what the user typed.
//!
//! IPC error codes (stable snake_case, mirrored by `src-tauri/tests/fixtures/ipc/project_view.json`
//! `error_codes`): one per [`ProjectError`] variant, see [`project_error_code`], then the codes of a
//! registration with a tier (`crate::commands::project_tier`); a malformed project id is
//! `unknown_project`. Messages never contain a remote URL or file contents.

use std::sync::Arc;

use agentdock_core::ProjectId;
use agentdock_integrations::git::GitError;
use agentdock_orchestrator::projects::{ProjectError, RegisterProject};
use agentdock_store::ProjectRow;
use serde::Serialize;

use crate::commands::project_tier::{confirmed_tier, tier_error};
use crate::commands::{when_ready, IpcError};
use crate::state::AppState;

/// One registered project (IPC-only; this type is the authority, mirrored to TS through
/// `project_view.json` `view`). Absent fields are omitted, never `null` (CONVENTIONS §3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectView {
    pub project_id: String,
    pub name: String,
    pub local_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
    pub policy_tier: u8,
    pub created_at: String,
}

impl From<&ProjectRow> for ProjectView {
    fn from(row: &ProjectRow) -> Self {
        Self {
            project_id: row.project_id.to_string(),
            name: row.name.clone(),
            local_path: row.local_path.clone(),
            remote_origin: row.remote_origin.clone(),
            default_branch: row.default_branch.clone(),
            policy_tier: row.policy_tier.as_u8(),
            created_at: row.created_at.to_string(),
        }
    }
}

/// The stable IPC code of every `ProjectError` variant.
pub fn project_error_code(err: &ProjectError) -> &'static str {
    match err {
        ProjectError::NotFound => "not_found",
        ProjectError::NotRepoRoot => "not_repo_root",
        ProjectError::AlreadyRegistered => "already_registered",
        ProjectError::NestedPath => "nested_path",
        ProjectError::UnknownProject => "unknown_project",
        ProjectError::HasOpenTasks => "has_open_tasks",
        ProjectError::BadName => "bad_name",
        ProjectError::Git(GitError::UntrustedRepoConfig(_)) => "untrusted_repo_config",
        ProjectError::Git(_) => "git_failed",
        ProjectError::Store(_) => "store_failed",
    }
}

pub(crate) fn project_error(err: ProjectError) -> IpcError {
    // Git and store errors may quote stderr or SQL text: a fixed message instead.
    let message = match &err {
        // Key names only (never values or the config file path), e.g. `remote.origin.url` of a
        // remote that is a local path, which the P5-1 wrapper refuses.
        ProjectError::Git(GitError::UntrustedRepoConfig(found)) => format!(
            "the repository's Git configuration has settings AgentDock does not run Git with: {}",
            found
                .iter()
                .map(|c| c.key.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        ProjectError::Git(_) => "Git could not read the folder".to_string(),
        ProjectError::Store(_) => "the project registry could not be updated".to_string(),
        other => other.to_string(),
    };
    IpcError {
        code: project_error_code(&err).to_string(),
        message,
    }
}

/// Live projects, ordered by name.
#[tauri::command]
pub async fn projects_list(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<ProjectView>, IpcError> {
    projects_list_in(&state).await
}

pub(crate) async fn projects_list_in(state: &AppState) -> Result<Vec<ProjectView>, IpcError> {
    let ready = state.ready()?;
    when_ready(state, move || {
        let rows = ready.project_registry.list().map_err(project_error)?;
        Ok(rows.iter().map(ProjectView::from).collect())
    })
    .await
}

/// `policy_tier`, `shown_digest` and `confirm_lower` are the user's choice after
/// `project_tier_preview`; without `policy_tier` the project gets the default tier or keeps the
/// tier of the project removed from this folder.
#[tauri::command]
pub async fn project_register(
    state: tauri::State<'_, AppState>,
    path: String,
    name: Option<String>,
    policy_tier: Option<u8>,
    shown_digest: Option<String>,
    confirm_lower: Option<bool>,
) -> Result<ProjectView, IpcError> {
    project_register_in(&state, path, name, policy_tier, shown_digest, confirm_lower).await
}

pub(crate) async fn project_register_in(
    state: &AppState,
    path: String,
    name: Option<String>,
    policy_tier: Option<u8>,
    shown_digest: Option<String>,
    confirm_lower: Option<bool>,
) -> Result<ProjectView, IpcError> {
    let ready = state.ready()?;
    let tier = policy_tier
        .map(|tier| confirmed_tier(tier, shown_digest, confirm_lower))
        .transpose()?;
    let id = ready
        .project_registry
        .register(RegisterProject { path, name, tier })
        .await
        .map_err(tier_error)?;
    let store = Arc::clone(&ready.store);
    when_ready(state, move || match store.project(&id) {
        Ok(Some(row)) => Ok(ProjectView::from(&row)),
        Ok(None) => Err(project_error(ProjectError::UnknownProject)),
        Err(e) => Err(project_error(e.into())),
    })
    .await
}

/// Forgets the project; no file or Git data is touched.
#[tauri::command]
pub async fn project_remove(
    state: tauri::State<'_, AppState>,
    project_id: String,
) -> Result<(), IpcError> {
    project_remove_in(&state, &project_id).await
}

pub(crate) async fn project_remove_in(state: &AppState, project_id: &str) -> Result<(), IpcError> {
    let ready = state.ready()?;
    let id =
        ProjectId::parse(project_id).map_err(|_| project_error(ProjectError::UnknownProject))?;
    ready
        .project_registry
        .remove(&id)
        .await
        .map_err(project_error)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::commands::project_tier::tier_error_code;
    use agentdock_orchestrator::project_tier::TierError;
    use agentdock_orchestrator::TrustError;

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!("../../tests/fixtures/ipc/project_view.json")).unwrap()
    }

    #[test]
    fn project_view_matches_fixture() {
        let view = ProjectView {
            project_id: "prj_01JD0000000000000000000000".into(),
            name: "我的 repo".into(),
            local_path: r"C:\src\my repo".into(),
            remote_origin: Some("https://github.com/owner/my-repo.git".into()),
            default_branch: Some("main".into()),
            policy_tier: 2,
            created_at: "2026-12-10T08:00:00.000Z".into(),
        };
        assert_eq!(serde_json::to_value(&view).unwrap(), fixture()["view"]);
        let bare = ProjectView {
            remote_origin: None,
            default_branch: None,
            ..view
        };
        let json = serde_json::to_value(&bare).unwrap();
        assert!(json.get("remote_origin").is_none() && json.get("default_branch").is_none());
    }

    #[test]
    fn project_error_codes_match_fixture() {
        let all = [
            ProjectError::NotFound,
            ProjectError::NotRepoRoot,
            ProjectError::AlreadyRegistered,
            ProjectError::NestedPath,
            ProjectError::UnknownProject,
            ProjectError::HasOpenTasks,
            ProjectError::BadName,
            ProjectError::Git(GitError::UntrustedRepoConfig(Vec::new())),
            ProjectError::Git(GitError::NotFound),
            ProjectError::Store(agentdock_store::Error::Busy),
        ];
        // A new variant fails to compile here until it is listed above and in the fixture.
        let position = |e: &ProjectError| match e {
            ProjectError::NotFound => 0,
            ProjectError::NotRepoRoot => 1,
            ProjectError::AlreadyRegistered => 2,
            ProjectError::NestedPath => 3,
            ProjectError::UnknownProject => 4,
            ProjectError::HasOpenTasks => 5,
            ProjectError::BadName => 6,
            ProjectError::Git(GitError::UntrustedRepoConfig(_)) => 7,
            ProjectError::Git(_) => 8,
            ProjectError::Store(_) => 9,
        };
        for (i, e) in all.iter().enumerate() {
            assert_eq!(position(e), i);
        }
        let mut codes: Vec<&str> = all.iter().map(project_error_code).collect();
        // What a registration with a tier adds; `tier_unchanged` cannot happen there.
        codes.extend(
            [
                TierError::AssessmentChanged,
                TierError::LowerNotConfirmed,
                TierError::Trust(TrustError::Store("x".into())),
            ]
            .iter()
            .map(tier_error_code),
        );
        codes.push("bad_tier");
        assert_eq!(fixture()["error_codes"], serde_json::json!(codes));

        let secret = "https://user:ghp_secret@example.invalid/o/r.git";
        let err = project_error(ProjectError::Git(GitError::Failed {
            status: 128,
            stderr: secret.into(),
        }));
        assert_eq!(err.code, "git_failed");
        assert!(!err.message.contains("ghp_secret"), "{}", err.message);

        let err = project_error(ProjectError::Git(GitError::UntrustedRepoConfig(vec![
            agentdock_integrations::git::UntrustedConfig {
                submodule: None,
                key: "remote.origin.url".into(),
                origin: "file:C:/私密/.git/config".into(),
                reason: agentdock_integrations::git::UntrustedReason::UnsafeUrl,
            },
        ])));
        assert_eq!(err.code, "untrusted_repo_config");
        assert!(err.message.contains("remote.origin.url"), "{}", err.message);
        assert!(!err.message.contains("私密"), "{}", err.message);
    }
}
