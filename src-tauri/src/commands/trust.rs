//! Workspace trust commands (P3-9 §5 step 6). The frontend sends ids and the digest it showed,
//! never a path: the backend resolves the project's main checkout and the task's worktree from the
//! store's projections.
//!
//! IPC error codes (stable snake_case): `TrustError::Required` → `trust_required` (the message is
//! the `NeedReason` in snake_case), `DigestMismatch` → `trust_digest_mismatch`, `Store(_)` →
//! `trust_store_unavailable` (the message names the file or the folder, never contents); an
//! unknown or malformed project or task id → `not_found`.

use std::path::PathBuf;

use agentdock_core::{ProjectId, TaskId};
use agentdock_orchestrator::{TrustError, TrustGate};
use agentdock_policy::trust::scan::DetectedConfig;
use agentdock_policy::trust::{NeedReason, TrustStatus};
use agentdock_store::Store;
use serde::Serialize;

use crate::commands::{when_ready, IpcError};
use crate::state::AppState;

/// What `workspace_trust_status` returns (IPC-only; this type is the authority, mirrored to TS
/// through `src-tauri/tests/fixtures/ipc/trust_view.json`). Absent fields are omitted, never
/// `null` (CONVENTIONS §3).
#[derive(Debug, Clone, Serialize)]
pub struct TrustView {
    pub status: TrustViewStatus,
    /// Present exactly when `needs_confirmation`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<NeedReason>,
    /// As scanned now; empty when nothing was found.
    pub detected: Vec<DetectedConfig>,
    /// Present exactly when `needs_confirmation`; sent back by `workspace_trust_confirm`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown_digest: Option<String>,
    /// The effective rules version (`load_rules`).
    pub rules_version: String,
    /// True when a task id was given and its worktree was scanned.
    pub scanned_worktree: bool,
}

/// IPC-only: `trust_view.json` `values.statuses`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustViewStatus {
    Trusted,
    NeedsConfirmation,
}

/// The stable IPC code of every `TrustError` variant.
pub fn trust_error_code(err: &TrustError) -> &'static str {
    match err {
        TrustError::Required { .. } => "trust_required",
        TrustError::DigestMismatch => "trust_digest_mismatch",
        TrustError::Store(_) => "trust_store_unavailable",
    }
}

fn trust_error(err: TrustError) -> IpcError {
    let message = match &err {
        TrustError::Required { reason, .. } => serde_json::to_value(reason)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default(),
        other => other.to_string(),
    };
    IpcError {
        code: trust_error_code(&err).to_string(),
        message,
    }
}

fn not_found(what: &str) -> IpcError {
    IpcError {
        code: "not_found".to_string(),
        message: format!("unknown {what}"),
    }
}

/// Where a scan runs: the project's main checkout and, for a task, its worktree.
struct Location {
    project_root: PathBuf,
    worktree: Option<PathBuf>,
}

/// Reads `projects.local_path` and the task's `worktree_path` from the projections (the task must
/// belong to the project). The task comes from [`Store::task`]. The store has no read API for
/// `projects` yet, so that one query runs inside [`Store::transact`] (`BEGIN IMMEDIATE`, holds the
/// write lock for one indexed `SELECT`; nothing is appended).
fn locate(store: &Store, project_id: &str, task_id: Option<&str>) -> Result<Location, IpcError> {
    let project = ProjectId::parse(project_id).map_err(|_| not_found("project"))?;
    let task = task_id
        .map(TaskId::parse)
        .transpose()
        .map_err(|_| not_found("task"))?;
    let unreadable = |_| IpcError {
        code: "internal".to_string(),
        message: "the project could not be read".to_string(),
    };
    let root: Option<String> = store
        .transact(|tx| {
            Ok(tx.sql().query_row(
                "SELECT (SELECT local_path FROM projects WHERE project_id = ?1 \
                 AND removed_at IS NULL)",
                [project.as_str()],
                |row| row.get(0),
            )?)
        })
        .map_err(unreadable)?;
    let project_root = PathBuf::from(root.ok_or_else(|| not_found("project"))?);
    let worktree = match &task {
        Some(task) => {
            let row = store.task(task).map_err(unreadable)?;
            match row {
                Some(row) if row.project_id == project => row.worktree_path,
                _ => return Err(not_found("task")),
            }
        }
        None => None,
    };
    Ok(Location {
        project_root,
        worktree: worktree.map(PathBuf::from),
    })
}

fn view(trust: &TrustGate, at: &Location) -> Result<TrustView, IpcError> {
    let report = trust
        .inspect(&at.project_root, at.worktree.as_deref())
        .map_err(trust_error)?;
    let (status, reason, shown_digest) = match report.status {
        TrustStatus::Trusted => (TrustViewStatus::Trusted, None, None),
        TrustStatus::NeedsConfirmation {
            reason,
            shown_digest,
            ..
        } => (
            TrustViewStatus::NeedsConfirmation,
            Some(reason),
            Some(shown_digest),
        ),
    };
    Ok(TrustView {
        status,
        reason,
        detected: report.detected,
        shown_digest,
        rules_version: report.rules_version,
        scanned_worktree: at.worktree.is_some(),
    })
}

/// Scans the project's main checkout (and the task's worktree when `task_id` is given).
#[tauri::command]
pub async fn workspace_trust_status(
    state: tauri::State<'_, AppState>,
    project_id: String,
    task_id: Option<String>,
) -> Result<TrustView, IpcError> {
    workspace_trust_status_in(&state, project_id, task_id).await
}

/// Body of `workspace_trust_status`.
pub(crate) async fn workspace_trust_status_in(
    state: &AppState,
    project_id: String,
    task_id: Option<String>,
) -> Result<TrustView, IpcError> {
    let ready = state.ready()?;
    when_ready(state, move || {
        let at = locate(&ready.store, &project_id, task_id.as_deref())?;
        view(&ready.trust, &at)
    })
    .await
}

/// Called after the user clicked "Trust this workspace"; the backend re-scans and records the
/// trust only if the result is still exactly what the dialog showed (`shown_digest`).
#[tauri::command]
pub async fn workspace_trust_confirm(
    state: tauri::State<'_, AppState>,
    project_id: String,
    task_id: Option<String>,
    shown_digest: String,
) -> Result<(), IpcError> {
    workspace_trust_confirm_in(&state, project_id, task_id, shown_digest).await
}

/// Body of `workspace_trust_confirm`.
pub(crate) async fn workspace_trust_confirm_in(
    state: &AppState,
    project_id: String,
    task_id: Option<String>,
    shown_digest: String,
) -> Result<(), IpcError> {
    let ready = state.ready()?;
    when_ready(state, move || {
        let at = locate(&ready.store, &project_id, task_id.as_deref())?;
        ready
            .trust
            .confirm(&at.project_root, at.worktree.as_deref(), &shown_digest)
            .map_err(trust_error)
    })
    .await
}

/// Removes the project's trust record; the next launch asks again.
#[tauri::command]
pub async fn workspace_trust_revoke(
    state: tauri::State<'_, AppState>,
    project_id: String,
) -> Result<(), IpcError> {
    workspace_trust_revoke_in(&state, project_id).await
}

/// Body of `workspace_trust_revoke`.
pub(crate) async fn workspace_trust_revoke_in(
    state: &AppState,
    project_id: String,
) -> Result<(), IpcError> {
    let ready = state.ready()?;
    when_ready(state, move || {
        let at = locate(&ready.store, &project_id, None)?;
        ready.trust.revoke(&at.project_root).map_err(trust_error)
    })
    .await
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agentdock_core::Sha256Hex;
    use agentdock_policy::trust::rules::TrustEffect;
    use agentdock_policy::trust::scan::{ScanProblem, ScanRoot};
    use std::collections::BTreeSet;
    use std::path::Path;

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!("../../tests/fixtures/ipc/trust_view.json")).unwrap()
    }

    fn fixture_set(value: &serde_json::Value) -> BTreeSet<String> {
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect()
    }

    fn wire_set<T: serde::Serialize>(items: &[T]) -> BTreeSet<String> {
        items
            .iter()
            .map(|i| {
                serde_json::to_value(i)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect()
    }

    fn is_snake_case(s: &str) -> bool {
        !s.is_empty()
            && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
            && !s.starts_with('_')
            && !s.ends_with('_')
    }

    #[test]
    fn trust_error_codes_are_stable_snake_case() {
        let all = [
            TrustError::Required {
                reason: NeedReason::FirstUse,
                shown_digest: String::new(),
            },
            TrustError::DigestMismatch,
            TrustError::Store("x".into()),
        ];
        // A new variant fails to compile here until it is listed above and in the fixture.
        for err in &all {
            match err {
                TrustError::Required { .. } | TrustError::DigestMismatch | TrustError::Store(_) => {
                }
            }
        }
        let codes: BTreeSet<String> = all
            .iter()
            .map(|e| trust_error_code(e).to_string())
            .collect();
        assert!(codes.iter().all(|c| is_snake_case(c)), "{codes:?}");
        assert_eq!(codes, fixture_set(&fixture()["error_codes"]));
        let err = trust_error(TrustError::Required {
            reason: NeedReason::Unfingerprintable,
            shown_digest: "d".into(),
        });
        assert_eq!(err.code, "trust_required");
        assert_eq!(err.message, "unfingerprintable");
    }

    fn sample_needs_confirmation() -> TrustView {
        TrustView {
            status: TrustViewStatus::NeedsConfirmation,
            reason: Some(NeedReason::Unfingerprintable),
            detected: vec![
                DetectedConfig {
                    rule_id: "builtin.claude.settings".into(),
                    agent: "claude".into(),
                    effects: vec![
                        TrustEffect::Hooks,
                        TrustEffect::Permissions,
                        TrustEffect::AgentSettings,
                    ],
                    root: ScanRoot::Worktree,
                    rel_path: ".claude/settings.json".into(),
                    digest: Some(Sha256Hex::parse(&"a".repeat(64)).unwrap()),
                    bytes: 58,
                    top_level_keys: vec!["<img src=x onerror=alert(1)>".into(), "hooks".into()],
                    problem: None,
                },
                DetectedConfig {
                    rule_id: "builtin.claude.mcp".into(),
                    agent: "claude".into(),
                    effects: vec![TrustEffect::McpServers],
                    root: ScanRoot::MainCheckout,
                    rel_path: ".mcp.json".into(),
                    digest: None,
                    bytes: 0,
                    top_level_keys: vec![],
                    problem: Some(ScanProblem::ResolvesOutsideScope),
                },
            ],
            shown_digest: Some("b".repeat(64)),
            rules_version: "1".into(),
            scanned_worktree: true,
        }
    }

    fn sample_trusted() -> TrustView {
        TrustView {
            status: TrustViewStatus::Trusted,
            reason: None,
            detected: vec![DetectedConfig {
                rule_id: "builtin.instructions.agents_md".into(),
                agent: "any".into(),
                effects: vec![TrustEffect::Instructions],
                root: ScanRoot::MainCheckout,
                rel_path: "AGENTS.md".into(),
                digest: Some(Sha256Hex::parse(&"c".repeat(64)).unwrap()),
                bytes: 12,
                top_level_keys: vec![],
                problem: None,
            }],
            shown_digest: None,
            rules_version: "1+0123456789ab".into(),
            scanned_worktree: false,
        }
    }

    #[test]
    fn trust_view_matches_fixture() {
        let fixture = fixture();
        assert_eq!(
            serde_json::to_value(sample_needs_confirmation()).unwrap(),
            fixture["needs_confirmation"]
        );
        assert_eq!(
            serde_json::to_value(sample_trusted()).unwrap(),
            fixture["trusted"]
        );
    }

    #[test]
    fn trust_value_lists_match_fixture() {
        let values = &fixture()["values"];
        let statuses: Vec<TrustViewStatus> =
            [TrustViewStatus::Trusted, TrustViewStatus::NeedsConfirmation]
                .into_iter()
                .inspect(|v| match v {
                    TrustViewStatus::Trusted | TrustViewStatus::NeedsConfirmation => {}
                })
                .collect();
        assert_eq!(wire_set(&statuses), fixture_set(&values["statuses"]));

        let reasons: Vec<NeedReason> = [
            NeedReason::FirstUse,
            NeedReason::ConfigChanged,
            NeedReason::RulesChanged,
            NeedReason::Unfingerprintable,
        ]
        .into_iter()
        .inspect(|v| match v {
            NeedReason::FirstUse
            | NeedReason::ConfigChanged
            | NeedReason::RulesChanged
            | NeedReason::Unfingerprintable => {}
        })
        .collect();
        assert_eq!(wire_set(&reasons), fixture_set(&values["need_reasons"]));

        let problems: Vec<ScanProblem> = [
            ScanProblem::ResolvesOutsideScope,
            ScanProblem::TooLarge,
            ScanProblem::TooManyEntries,
            ScanProblem::Unreadable,
        ]
        .into_iter()
        .inspect(|v| match v {
            ScanProblem::ResolvesOutsideScope
            | ScanProblem::TooLarge
            | ScanProblem::TooManyEntries
            | ScanProblem::Unreadable => {}
        })
        .collect();
        assert_eq!(wire_set(&problems), fixture_set(&values["scan_problems"]));

        let roots: Vec<ScanRoot> = [ScanRoot::Worktree, ScanRoot::MainCheckout]
            .into_iter()
            .inspect(|v| match v {
                ScanRoot::Worktree | ScanRoot::MainCheckout => {}
            })
            .collect();
        assert_eq!(wire_set(&roots), fixture_set(&values["scan_roots"]));

        let effects: Vec<TrustEffect> = [
            TrustEffect::Hooks,
            TrustEffect::McpServers,
            TrustEffect::Permissions,
            TrustEffect::AgentSettings,
            TrustEffect::Instructions,
        ]
        .into_iter()
        .inspect(|v| match v {
            TrustEffect::Hooks
            | TrustEffect::McpServers
            | TrustEffect::Permissions
            | TrustEffect::AgentSettings
            | TrustEffect::Instructions => {}
        })
        .collect();
        assert_eq!(wire_set(&effects), fixture_set(&values["effects"]));
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent dock 測試-trust-ipc-{tag}-{}",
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
            now: agentdock_core::time::Timestamp::now(),
        })
        .unwrap();
        state.set(Ok(std::sync::Arc::new(boot)));
        state
    }

    /// The three bodies refuse before Ready (`starting`) and touch no file.
    #[test]
    fn trust_commands_are_refused_until_ready() {
        use tauri::async_runtime::block_on;
        let state = AppState::default();
        let project = agentdock_core::ProjectId::generate().to_string();
        let err = block_on(workspace_trust_status_in(&state, project.clone(), None)).unwrap_err();
        assert_eq!(err.code, "starting");
        let err = block_on(workspace_trust_confirm_in(
            &state,
            project.clone(),
            None,
            "d".into(),
        ))
        .unwrap_err();
        assert_eq!(err.code, "starting");
        let err = block_on(workspace_trust_revoke_in(&state, project)).unwrap_err();
        assert_eq!(err.code, "starting");
    }

    /// Unknown or malformed ids are `not_found`; the frontend never sends a path.
    #[test]
    fn trust_unknown_ids_are_not_found() {
        use tauri::async_runtime::block_on;
        let dir = temp_dir("ids");
        let state = ready_state(&dir);
        let project = agentdock_core::ProjectId::generate().to_string();
        for (p, t) in [
            (project.clone(), None),
            ("../etc".to_string(), None),
            (
                project.clone(),
                Some(agentdock_core::TaskId::generate().to_string()),
            ),
        ] {
            let err = block_on(workspace_trust_status_in(&state, p, t)).unwrap_err();
            assert_eq!(err.code, "not_found");
        }
        let err = block_on(workspace_trust_revoke_in(&state, project)).unwrap_err();
        assert_eq!(err.code, "not_found");
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// P2-9a: a removed project has no folder to scan (its row stays, `removed_at` set).
    #[test]
    fn trust_removed_project_is_not_found() {
        use agentdock_core::payload::{EmptyPayload, ProjectRegisteredPayload};
        use agentdock_core::{
            Actor, ActorKind, AuthorityId, EventBody, EventEnvelope, ProjectId, Redaction,
            Timestamp,
        };
        use agentdock_store::{NewEvent, OpenOptions};
        let dir = temp_dir("removed");
        let store = Store::open(OpenOptions {
            path: dir.join("events.db"),
            authority: AuthorityId::local(),
        })
        .unwrap();
        let project = ProjectId::generate();
        let append = |body: EventBody| {
            let now = Timestamp::now();
            let envelope = EventEnvelope::new_live(
                AuthorityId::local(),
                Some(project.clone()),
                None,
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
        };
        append(EventBody::ProjectRegistered(ProjectRegisteredPayload {
            name: "p".into(),
            local_path: dir.join("repo").to_string_lossy().into_owned(),
            remote_origin: None,
            environment_id: "local".into(),
            default_branch: None,
            policy_tier: None,
            tier_basis: None,
        }));
        let at = locate(&store, project.as_str(), None).ok().unwrap();
        assert_eq!(at.project_root, dir.join("repo"));
        append(EventBody::ProjectRemoved(EmptyPayload {}));
        let err = locate(&store, project.as_str(), None).err().unwrap();
        assert_eq!(err.code, "not_found");
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }
}
