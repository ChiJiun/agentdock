//! App state (P3-7): the single place where Tauri commands get the store and services.
//!
//! `AppState` starts empty ("starting"). The bootstrap task (`crate::bootstrap`) fills it exactly
//! once, after the store was opened and `Store::recover` finished. Until then every command except
//! `startup_status` gets `IpcError { code: "starting" }` from [`AppState::ready`], so nothing can
//! read projections from before recovery (`docs/contracts/checkpoint-and-replay.md` line 54).

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use agentdock_core::redact::Redactor;
use agentdock_orchestrator::project_tier::ProjectTierService;
use agentdock_orchestrator::projects::ProjectService;
use agentdock_orchestrator::{AcceptanceService, ApprovalService, TaskService, TrustGate};
use agentdock_store::{ArtifactStore, RecoveryReport, Store};
use serde::Serialize;

use crate::commands::IpcError;

/// Everything a command may use once startup succeeded.
pub struct Ready {
    pub data_dir: PathBuf,
    pub store: Arc<Store>,
    pub artifacts: Arc<ArtifactStore>,
    pub redactor: Arc<Redactor>,
    pub recovery: RecoveryReport,
    /// Workspace trust gate (P3-9): records in `<app data>/workspace-trust.json`, user rules in
    /// `<app data>/trust-rules.json`.
    pub trust: Arc<TrustGate>,
    /// Acceptance checklists (P6-3); check names are looked up in `<app data>/checks.json`.
    pub acceptance: Arc<AcceptanceService>,
    /// Approvals (P4-3a): the permission handler of every session, user decisions and expiry;
    /// policy rules in `<app data>/policy.json`.
    pub approvals: Arc<ApprovalService>,
    /// The per-repository check services (and their worktree managers) that the Checks tab and
    /// the task service share (P6-2); built on first use (see `crate::commands::checks`).
    pub checks: crate::commands::checks::ChecksRuntime,
    /// The project registry (P2-9b).
    pub project_registry: Arc<ProjectService>,
    /// Tier assessments and the user's confirmed tier (P2-10b); `project_registry` shares it.
    pub project_tiers: Arc<ProjectTierService>,
    /// Tasks (P8-3a): scheduling, preparation, pause / cancel / resume / retry. The scheduler
    /// loop is started by `crate::run` after startup (`commands::tasks::warm_projects_then_tick`).
    pub tasks: TaskService,
    /// The project services the task service looks up (`commands::tasks::ensure_project`).
    pub projects: Arc<crate::commands::tasks::ProjectServicesCache>,
    // Later packets add fields here.
}

impl std::fmt::Debug for Ready {
    // The store and redactor are left out: the redactor holds secret values.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ready")
            .field("data_dir", &self.data_dir)
            .field("recovery", &self.recovery)
            .finish_non_exhaustive()
    }
}

/// What the frontend shows while and after the app starts (`startup_status` command and the
/// `startup-status` event).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum StartupStatus {
    Starting,
    Ready {
        recovered_items: usize,
        /// Set on the first start after a legacy copy (P1-4): the old folder the user may delete.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        legacy_copied_from: Option<String>,
    },
    Failed {
        code: String,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        backup: Option<String>,
        /// The app data directory, so the user knows which folder is affected (unknown when the
        /// path itself could not be resolved).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data_dir: Option<String>,
    },
    /// Data of an earlier build was found in the legacy (Roaming) folder (P1-4). Nothing else
    /// starts until the user picks `legacy_data_copy` or `legacy_data_skip`, which restart the app.
    LegacyData {
        legacy_dir: String,
        data_dir: String,
        /// `false` when only an unfinished earlier copy keeps the prompt (the old database is
        /// gone): then only "Start with empty data" can succeed.
        legacy_found: bool,
    },
}

/// Number of entities recovery changed: the lists of `system.recovery_completed`.
/// `sessions_unarchived` is not counted: those are archived sessions of a task that recovery left
/// waiting for the user, which recovery unarchives (`session.unarchived{by: system}`) so they are
/// visible again; that is a visibility change, not one of the recovery results.
pub fn recovered_items(report: &RecoveryReport) -> usize {
    report.tasks_interrupted.len()
        + report.sessions_disconnected.len()
        + report.approvals_invalidated.len()
        + report.operations_marked_unknown.len()
        + report.operations_abandoned.len()
        + report.checks_marked_unknown.len()
}

#[derive(Default)]
pub struct AppState {
    inner: OnceLock<Result<Arc<Ready>, StartupStatus>>,
    legacy_notice: OnceLock<String>,
}

impl AppState {
    /// Every command except `startup_status` (including `app_info`) checks this first, through the
    /// command bodies in `crate::commands` (`*_in`), and does nothing else when it fails.
    pub fn ready(&self) -> Result<Arc<Ready>, IpcError> {
        match self.inner.get() {
            None => Err(IpcError {
                code: "starting".to_string(),
                message: "AgentDock is still starting".to_string(),
            }),
            Some(Ok(ready)) => Ok(Arc::clone(ready)),
            Some(Err(_)) => Err(IpcError {
                code: "startup_failed".to_string(),
                message: "AgentDock failed to start".to_string(),
            }),
        }
    }

    pub fn status(&self) -> StartupStatus {
        match self.inner.get() {
            None => StartupStatus::Starting,
            Some(Ok(ready)) => StartupStatus::Ready {
                recovered_items: recovered_items(&ready.recovery),
                legacy_copied_from: self.legacy_notice.get().cloned(),
            },
            Some(Err(status)) => status.clone(),
        }
    }

    /// Only the bootstrap task calls this; a second call is ignored.
    pub(crate) fn set(&self, r: Result<Arc<Ready>, StartupStatus>) {
        let _ = self.inner.set(r);
    }

    /// The old folder named once after a legacy copy (P1-4); set before [`AppState::set`].
    pub(crate) fn set_legacy_notice(&self, legacy_dir: String) {
        let _ = self.legacy_notice.set(legacy_dir);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn failed(code: &str) -> StartupStatus {
        StartupStatus::Failed {
            code: code.to_string(),
            message: "m".to_string(),
            backup: None,
            data_dir: None,
        }
    }

    #[test]
    fn ready_before_set_is_starting() {
        let state = AppState::default();
        assert_eq!(state.ready().unwrap_err().code, "starting");
        assert_eq!(state.status(), StartupStatus::Starting);
    }

    #[test]
    fn ready_after_failure_is_startup_failed() {
        let state = AppState::default();
        state.set(Err(failed("database_corrupt")));
        assert_eq!(state.ready().unwrap_err().code, "startup_failed");
        assert_eq!(state.status(), failed("database_corrupt"));
    }

    #[test]
    fn set_twice_keeps_first() {
        let state = AppState::default();
        state.set(Err(failed("already_running")));
        state.set(Err(failed("recovery_failed")));
        assert_eq!(state.status(), failed("already_running"));
    }

    #[test]
    fn recovered_items_sums_the_completed_lists_only() {
        use agentdock_core::{ApprovalId, CheckId, OperationId, SessionId, TaskId};
        let session = SessionId::generate();
        let report = RecoveryReport {
            tasks_interrupted: vec![TaskId::generate()],
            sessions_disconnected: vec![session.clone(), SessionId::generate()],
            approvals_invalidated: vec![ApprovalId::generate()],
            operations_marked_unknown: vec![OperationId::generate()],
            operations_abandoned: vec![OperationId::generate(), OperationId::generate()],
            checks_marked_unknown: vec![CheckId::generate()],
            // Archived sessions of a waiting task that recovery unarchived: not a recovery result.
            sessions_unarchived: vec![session, SessionId::generate()],
        };
        assert_eq!(recovered_items(&report), 8);
        assert_eq!(recovered_items(&RecoveryReport::default()), 0);
    }

    #[test]
    fn status_serializes_without_null_backup() {
        let json = serde_json::to_value(failed("x")).unwrap();
        assert_eq!(json["state"], "failed");
        assert!(json.get("backup").is_none());
        let ready = serde_json::to_value(StartupStatus::Ready {
            recovered_items: 2,
            legacy_copied_from: None,
        })
        .unwrap();
        assert_eq!(
            ready,
            serde_json::json!({"state": "ready", "recovered_items": 2})
        );
    }

    /// CONVENTIONS §0 rule 10 (a): the `state` tags and legacy error codes equal the shared fixture
    /// the TS tests also read. Each sample list is paired with an exhaustive `match` giving every
    /// variant its position in that list: a new variant fails to compile there (next to the list
    /// it must join), and a list out of step with the positions fails the test.
    #[test]
    fn startup_states_match_fixture() {
        use crate::data_dir::LegacyDataError;
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/ipc/startup_states.json"))
                .unwrap();
        let tag = |s: &StartupStatus| match s {
            StartupStatus::Starting => "starting",
            StartupStatus::Ready { .. } => "ready",
            StartupStatus::Failed { .. } => "failed",
            StartupStatus::LegacyData { .. } => "legacy_data",
        };
        let state_position = |s: &StartupStatus| match s {
            StartupStatus::Starting => 0,
            StartupStatus::Ready { .. } => 1,
            StartupStatus::Failed { .. } => 2,
            StartupStatus::LegacyData { .. } => 3,
        };
        let samples = [
            StartupStatus::Starting,
            StartupStatus::Ready {
                recovered_items: 0,
                legacy_copied_from: Some("old".into()),
            },
            failed("x"),
            StartupStatus::LegacyData {
                legacy_dir: "old".into(),
                data_dir: "new".into(),
                legacy_found: true,
            },
        ];
        for (i, s) in samples.iter().enumerate() {
            assert_eq!(serde_json::to_value(s).unwrap()["state"], tag(s));
            assert_eq!(state_position(s), i);
        }
        let states: Vec<&str> = samples.iter().map(tag).collect();
        assert_eq!(fixture["states"], serde_json::json!(states));
        let error_position = |e: &LegacyDataError| match e {
            LegacyDataError::NothingToCopy => 0,
            LegacyDataError::TargetHasDatabase => 1,
            LegacyDataError::LegacyInUse => 2,
            LegacyDataError::Io(_) => 3,
            LegacyDataError::MarkerFailed(_) => 4,
            LegacyDataError::AlreadyDecided => 5,
            LegacyDataError::InProgress => 6,
            LegacyDataError::TargetNotEmpty(_) => 7,
            LegacyDataError::SkipFailed(_) => 8,
        };
        let positions: Vec<usize> = LegacyDataError::ALL.iter().map(error_position).collect();
        assert_eq!(
            positions,
            (0..LegacyDataError::ALL.len()).collect::<Vec<_>>(),
            "ALL holds each variant once, in the order error_position gives"
        );
        let codes: Vec<&str> = LegacyDataError::ALL
            .iter()
            .map(LegacyDataError::code)
            .collect();
        assert_eq!(fixture["legacy_error_codes"], serde_json::json!(codes));
    }
}
