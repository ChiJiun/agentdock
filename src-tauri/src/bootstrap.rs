//! App startup (P3-7): resolve directories → open the store (single-instance lock, integrity
//! check, migrations) → `Store::recover` → shared services. No Tauri types, so tests call
//! [`bootstrap`] directly.
//!
//! Failure paths only report: nothing is deleted, rebuilt or rewritten. A corrupt database or a
//! failed migration keeps the original and the store's backup, and the path is shown to the user.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use agentdock_core::redact::Redactor;
use agentdock_core::time::Timestamp;
use agentdock_core::AuthorityId;
use agentdock_orchestrator::project_tier::ProjectTierService;
use agentdock_orchestrator::projects::ProjectService;
use agentdock_orchestrator::publish_pr::sweep_body_files;
use agentdock_orchestrator::{
    AcceptanceService, ApprovalService, SystemClock, TaskDeps, TaskService, TaskSettings,
    TrustGate, DEFAULT_ACP_TTL,
};
use agentdock_store::{ArtifactStore, Error as StoreError, OpenOptions, Store};

use crate::commands::tasks::{adapter_lookup, project_lookup, ProjectServicesCache};
use crate::state::{Ready, StartupStatus};

/// Database file inside the app data directory.
pub const DB_FILE_NAME: &str = "agentdock.sqlite3";
/// Artifact root inside the app data directory (never inside a user repository).
pub const ARTIFACTS_DIR: &str = "artifacts";
/// Temporary pull request texts (P7-2b); swept at every start.
pub const PR_BODY_DIR: &str = "pr-bodies";
/// Default worktree root (P5-2).
pub const WORKTREES_DIR: &str = "worktrees";
/// Workspace trust records inside the app data directory (P3-9; never inside a repository).
pub const TRUST_FILE_NAME: &str = "workspace-trust.json";
/// The user's check commands (P6-1a); acceptance items name them (P6-3).
pub const CHECKS_FILE_NAME: &str = "checks.json";
/// Optional user trust rules inside the app data directory (P3-9; adds to the built-in rules).
pub const TRUST_RULES_FILE_NAME: &str = "trust-rules.json";
/// The user's approval policy rules (P4-3a). Only this app data file is read; never a policy
/// file of a repository or worktree.
pub const POLICY_FILE_NAME: &str = "policy.json";

/// Values of rule-matching environment variables shorter than this are not known secrets.
const MIN_SECRET_LEN: usize = 8;

pub struct BootstrapInput<'a> {
    /// `resolve_data_dirs(app).data_dir` (`app_local_data_dir()`, P1-4) in production.
    pub data_dir: PathBuf,
    /// `std::env::vars_os()` (UTF-8 entries) in production.
    pub host_env: &'a [(String, String)],
    pub home_dirs: Vec<PathBuf>,
    pub now: Timestamp,
}

/// Blocking (SQLite); call from `spawn_blocking`. Never deletes or rewrites user data on failure.
/// Every failure names the app data directory (`data_dir`) so the user knows which folder it is.
pub fn bootstrap(input: BootstrapInput<'_>) -> Result<Ready, StartupStatus> {
    let shown = input.data_dir.display().to_string();
    start(input).map_err(|status| match status {
        StartupStatus::Failed {
            code,
            message,
            backup,
            ..
        } => StartupStatus::Failed {
            code,
            message,
            backup,
            data_dir: Some(shown),
        },
        other => other,
    })
}

fn start(input: BootstrapInput<'_>) -> Result<Ready, StartupStatus> {
    let data_dir = input.data_dir;
    for dir in [
        data_dir.clone(),
        data_dir.join(ARTIFACTS_DIR),
        data_dir.join(WORKTREES_DIR),
    ] {
        std::fs::create_dir_all(&dir).map_err(|e| io_failure(&e))?;
    }

    let store = Store::open(OpenOptions {
        path: data_dir.join(DB_FILE_NAME),
        authority: AuthorityId::local(),
    })
    .map_err(open_failure)?;
    // Only now: the store lock proves that no other AgentDock is sending one of these files.
    sweep_body_files(&data_dir.join(PR_BODY_DIR));

    // Recovery must finish before anything reads projections; a failure stops startup because
    // the projections may describe processes and approvals that no longer exist.
    let recovery = store
        .recover(input.now)
        .map_err(|e| StartupStatus::Failed {
            code: "recovery_failed".to_string(),
            message: format!("recovery failed: {}", error_kind(&e)),
            backup: None,
            data_dir: None,
        })?;

    let redactor = Redactor::new(&known_secrets(input.host_env), &input.home_dirs);
    let artifacts = open_artifacts(&data_dir.join(ARTIFACTS_DIR))?;
    // Reads nothing at construction; every check loads the files again (P3-9).
    let trust = TrustGate::new(
        data_dir.join(TRUST_FILE_NAME),
        data_dir.join(TRUST_RULES_FILE_NAME),
    );

    let store = Arc::new(store);
    let redactor = Arc::new(redactor);
    let acceptance = AcceptanceService::new(
        Arc::clone(&store),
        Arc::clone(&redactor),
        data_dir.join(CHECKS_FILE_NAME),
    );
    // Reads nothing and writes no event at construction; the rule file is read for every
    // permission request (P4-3a). The expiry loop is started by `crate::run` after startup.
    let approvals = ApprovalService::new(
        Arc::clone(&store),
        data_dir.join(POLICY_FILE_NAME),
        Arc::new(SystemClock),
        DEFAULT_ACP_TTL,
    )
    .with_redactor(Arc::clone(&redactor));
    let (artifacts, trust, approvals) = (Arc::new(artifacts), Arc::new(trust), Arc::new(approvals));
    let project_tiers = Arc::new(
        ProjectTierService::new(Arc::clone(&store), Arc::clone(&trust))
            .with_redactor(Arc::clone(&redactor)),
    );
    // Git is looked for on each registration, in the PATH AgentDock started with.
    let project_registry = ProjectService::new(
        Arc::clone(&store),
        Arc::clone(&redactor),
        data_dir.clone(),
        host_path_dirs(input.host_env),
        Arc::clone(&project_tiers),
    );
    // Reads nothing and writes no event at construction; `crate::run` starts the scheduler.
    let projects = Arc::new(ProjectServicesCache::default());
    let tasks = TaskService::new(
        TaskDeps {
            store: Arc::clone(&store),
            artifacts: Arc::clone(&artifacts),
            approvals: Arc::clone(&approvals),
            trust: Arc::clone(&trust),
            projects: project_lookup(Arc::clone(&store), Arc::clone(&projects)),
            adapters: adapter_lookup(data_dir.join(crate::commands::ADAPTER_FILE_NAME)),
            redactor: Arc::clone(&redactor),
        },
        TaskSettings::default(),
    );
    // Released by `commands::tasks::warm_projects` once every project's services exist.
    tasks.hold_scheduling();
    tasks.watch_refusals();

    // Later packets construct their services here. Construction must not write events.
    Ok(Ready {
        data_dir,
        store,
        artifacts,
        redactor,
        recovery,
        trust,
        acceptance: Arc::new(acceptance),
        approvals,
        checks: crate::commands::checks::ChecksRuntime::default(),
        tasks,
        projects,
        project_registry: Arc::new(project_registry),
        project_tiers,
    })
}

fn host_path_dirs(host_env: &[(String, String)]) -> Vec<PathBuf> {
    let is_path = |name: &str| {
        if cfg!(windows) {
            name.eq_ignore_ascii_case("PATH")
        } else {
            name == "PATH"
        }
    };
    host_env
        .iter()
        .find(|(name, _)| is_path(name))
        .map(|(_, value)| std::env::split_paths(value).collect())
        .unwrap_or_default()
}

/// Names whose values are treated as known secrets (ASCII case-insensitive), values >= 8 chars
/// only: `*_API_KEY`, `*_TOKEN`, `*SECRET*`, `*PASSWORD*`, `ANTHROPIC_*`, `OPENAI_*`, `CODEX_*`,
/// `GH_*`, `GITHUB_*`.
pub fn is_secret_env_name(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    name.ends_with("_API_KEY")
        || name.ends_with("_TOKEN")
        || name.contains("SECRET")
        || name.contains("PASSWORD")
        || ["ANTHROPIC_", "OPENAI_", "CODEX_", "GH_", "GITHUB_"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
}

/// Values only (never names or logs) of rule-matching variables with at least 8 characters.
fn known_secrets(host_env: &[(String, String)]) -> Vec<String> {
    host_env
        .iter()
        .filter(|(name, value)| is_secret_env_name(name) && value.chars().count() >= MIN_SECRET_LEN)
        .map(|(_, value)| value.clone())
        .collect()
}

fn open_artifacts(root: &Path) -> Result<ArtifactStore, StartupStatus> {
    ArtifactStore::open(root).map_err(|e| StartupStatus::Failed {
        code: "startup_io".to_string(),
        message: error_kind(&e),
        backup: None,
        data_dir: None,
    })
}

fn io_failure(e: &std::io::Error) -> StartupStatus {
    StartupStatus::Failed {
        code: "startup_io".to_string(),
        message: format!("io: {}", e.kind()),
        backup: None,
        data_dir: None,
    }
}

fn open_failure(e: StoreError) -> StartupStatus {
    // `message` is the error kind only; a backup path is reported once, in `backup`.
    let failed = |code: &str, backup: Option<&Path>| StartupStatus::Failed {
        code: code.to_string(),
        message: error_kind(&e),
        backup: backup.map(|p| p.display().to_string()),
        data_dir: None,
    };
    match &e {
        StoreError::AlreadyOpen => failed("already_running", None),
        StoreError::Corrupt { backup } => failed("database_corrupt", Some(backup)),
        StoreError::TooNew { .. } => failed("database_too_new", None),
        StoreError::Migration { backup, .. } => failed("migration_failed", Some(backup)),
        _ => failed("startup_io", None),
    }
}

/// The error kind only: no paths, payloads or values.
fn error_kind(e: &StoreError) -> String {
    match e {
        StoreError::Io(io) => format!("io: {}", io.kind()),
        StoreError::Sqlite(_) => "sqlite error".to_string(),
        StoreError::Busy => "database busy".to_string(),
        StoreError::Rejected(_) => "event rejected".to_string(),
        StoreError::TransitionTable(_) => "transition table unavailable".to_string(),
        StoreError::AlreadyOpen => "already open".to_string(),
        StoreError::Corrupt { .. } => "corrupt database".to_string(),
        StoreError::TooNew { .. } => "schema too new".to_string(),
        StoreError::Migration { .. } => "migration failed".to_string(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn parts(s: StartupStatus) -> (String, String, Option<String>) {
        match s {
            StartupStatus::Failed {
                code,
                message,
                backup,
                ..
            } => (code, message, backup),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn open_errors_map_to_codes_and_backups() {
        let backup = PathBuf::from("備份 dir").join("agentdock.sqlite3.pre-v2");
        let shown = backup.display().to_string();

        let (code, message, b) = parts(open_failure(StoreError::Migration {
            version: 2,
            backup: backup.clone(),
        }));
        assert_eq!(code, "migration_failed");
        assert_eq!(b.as_deref(), Some(shown.as_str()));
        assert!(
            !message.contains(&shown),
            "path only in `backup`: {message}"
        );

        let (code, message, b) = parts(open_failure(StoreError::Corrupt {
            backup: backup.clone(),
        }));
        assert_eq!(code, "database_corrupt");
        assert_eq!(b.as_deref(), Some(shown.as_str()));
        assert!(
            !message.contains(&shown),
            "path only in `backup`: {message}"
        );

        let (code, _, b) = parts(open_failure(StoreError::AlreadyOpen));
        assert_eq!((code.as_str(), b), ("already_running", None));
        let (code, _, _) = parts(open_failure(StoreError::TooNew {
            found: 9,
            supported: 1,
        }));
        assert_eq!(code, "database_too_new");
        let (code, message, _) = parts(open_failure(StoreError::Rejected("secret".into())));
        assert_eq!(code, "startup_io");
        assert!(!message.contains("secret"));
    }
}
