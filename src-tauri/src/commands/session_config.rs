//! `session_config` (P3-10b): what the agent of a session reports it runs with (permission mode,
//! model, effort, agent version), as the latest `session.config_reported` recorded it, plus the
//! hints derived from the session's events. Every value is the agent's report or `unknown`;
//! nothing is guessed here.

use agentdock_core::payload::session::ConfigValue;
use agentdock_core::SessionId;
use agentdock_store::SessionConfigRow;
use serde::Serialize;

use super::{when_ready, IpcError};
use crate::state::AppState;

/// The IPC view of one session's config snapshot (TS mirror: `src/ipc/sessionConfig.ts`, checked
/// by `tests/fixtures/ipc/session_config_view.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionConfigView {
    /// The P2-8a `ConfigValue` of the latest snapshot, serialized unchanged.
    pub permission_mode: ConfigValue,
    pub model: ConfigValue,
    pub effort: ConfigValue,
    pub agent_version: ConfigValue,
    /// The mode AgentDock set before the session was ready; absent when it set none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_permission_mode: Option<String>,
    /// A mode was requested and the agent's latest reported mode is another one.
    pub mode_drifted: bool,
    pub permission_requests_received: u64,
    /// Edit / delete / move tool calls and no permission request: a hint, never proof.
    pub edits_without_permission: bool,
}

/// Every error code `session_config` returns. IPC-only: the authority is this enum (and
/// `AppState::ready` / `join_error` for the first three); the TS mirror is
/// `SESSION_CONFIG_ERROR_CODES`, checked by the fixture's `error_codes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionConfigError {
    Starting,
    StartupFailed,
    Internal,
    InvalidSessionId,
    SessionNotFound,
    StoreError,
}

impl SessionConfigError {
    pub const ALL: [SessionConfigError; 6] = [
        Self::Starting,
        Self::StartupFailed,
        Self::Internal,
        Self::InvalidSessionId,
        Self::SessionNotFound,
        Self::StoreError,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::StartupFailed => "startup_failed",
            Self::Internal => "internal",
            Self::InvalidSessionId => "invalid_session_id",
            Self::SessionNotFound => "session_not_found",
            Self::StoreError => "store_error",
        }
    }

    fn ipc(self, message: &str) -> IpcError {
        IpcError {
            code: self.code().to_string(),
            message: message.to_string(),
        }
    }
}

/// The view of a stored row. Before the session's first snapshot (it never became ready) every
/// value is `unknown`.
pub fn view(row: &SessionConfigRow) -> SessionConfigView {
    let unknown = || ConfigValue {
        status: agentdock_core::payload::session::ConfigValueStatus::Unknown,
        value: None,
        source: None,
    };
    let s = row.snapshot.as_ref();
    let value = |f: fn(&agentdock_core::payload::SessionConfigReportedPayload) -> &ConfigValue| {
        s.map_or_else(unknown, |s| f(s).clone())
    };
    SessionConfigView {
        permission_mode: value(|s| &s.permission_mode),
        model: value(|s| &s.model),
        effort: value(|s| &s.effort),
        agent_version: value(|s| &s.agent_version),
        requested_permission_mode: s.and_then(|s| s.requested_permission_mode.clone()),
        mode_drifted: row.mode_drifted(),
        permission_requests_received: row.permission_requests_received,
        edits_without_permission: row.edits_without_permission(),
    }
}

#[tauri::command]
pub async fn session_config(
    state: tauri::State<'_, AppState>,
    session_id: String,
) -> Result<SessionConfigView, IpcError> {
    session_config_in(&state, session_id).await
}

/// Body of `session_config`: nothing is read before startup is Ready.
pub(crate) async fn session_config_in(
    state: &AppState,
    session_id: String,
) -> Result<SessionConfigView, IpcError> {
    // `when_ready` checks the gate again before the job runs; `ready()` here only hands over the
    // store (it answers the same `starting` / `startup_failed`).
    let ready = state.ready()?;
    when_ready(state, move || {
        let id = SessionId::parse(&session_id)
            .map_err(|_| SessionConfigError::InvalidSessionId.ipc("not a session id"))?;
        match ready.store.session_config(&id) {
            Ok(Some(row)) => Ok(view(&row)),
            Ok(None) => Err(SessionConfigError::SessionNotFound.ipc("no such session")),
            // The store error text may quote stored values: only the kind is returned.
            Err(_) => Err(SessionConfigError::StoreError.ipc("the session could not be read")),
        }
    })
    .await
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agentdock_core::payload::session::{ConfigTrigger, ConfigValueSource, ConfigValueStatus};
    use agentdock_core::payload::SessionConfigReportedPayload;

    /// The fixture row: one reported value, three unknown, a requested mode the agent left.
    fn sample_row() -> SessionConfigRow {
        let unknown = ConfigValue {
            status: ConfigValueStatus::Unknown,
            value: None,
            source: None,
        };
        SessionConfigRow {
            snapshot: Some(SessionConfigReportedPayload {
                trigger: ConfigTrigger::AgentUpdate,
                permission_mode: ConfigValue {
                    status: ConfigValueStatus::Reported,
                    value: Some("code".into()),
                    source: Some(ConfigValueSource::AcpSessionModes),
                },
                model: unknown.clone(),
                effort: unknown.clone(),
                agent_version: unknown,
                requested_permission_mode: Some("ask".into()),
            }),
            permission_requests_received: 0,
            edit_tool_calls: 2,
        }
    }

    #[test]
    fn session_config_view_matches_fixture() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/ipc/session_config_view.json"
        ))
        .unwrap();
        assert_eq!(
            serde_json::to_value(view(&sample_row())).unwrap(),
            fixture["view"],
            "Rust SessionConfigView drifted from the TS contract fixture"
        );
        // Exhaustive: a new variant does not compile until it is listed here and in `ALL`.
        let listed = |e: SessionConfigError| match e {
            SessionConfigError::Starting
            | SessionConfigError::StartupFailed
            | SessionConfigError::Internal
            | SessionConfigError::InvalidSessionId
            | SessionConfigError::SessionNotFound
            | SessionConfigError::StoreError => e.code(),
        };
        let codes: Vec<&str> = SessionConfigError::ALL.into_iter().map(listed).collect();
        let want: Vec<&str> = fixture["error_codes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c.as_str().unwrap())
            .collect();
        assert_eq!(codes, want);
        // The gate's and the join error's codes are the ones `AppState` / `join_error` return.
        let state = AppState::default();
        assert_eq!(
            state.ready().unwrap_err().code,
            SessionConfigError::Starting.code()
        );
    }

    #[test]
    fn no_snapshot_is_all_unknown() {
        let row = SessionConfigRow {
            snapshot: None,
            permission_requests_received: 3,
            edit_tool_calls: 1,
        };
        let v = serde_json::to_value(view(&row)).unwrap();
        for key in ["permission_mode", "model", "effort", "agent_version"] {
            assert_eq!(v[key], serde_json::json!({"status": "unknown"}));
        }
        assert!(v.get("requested_permission_mode").is_none());
        assert_eq!(v["mode_drifted"], false);
        assert_eq!(v["edits_without_permission"], false);
    }

    #[test]
    fn refused_until_ready_then_checks_the_id() {
        use tauri::async_runtime::block_on;
        let err = block_on(session_config_in(&AppState::default(), "x".into())).unwrap_err();
        assert_eq!(err.code, "starting");

        let dir = std::env::temp_dir().join(format!(
            "agent dock 測試-ipc-session-config-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let state = AppState::default();
        let boot = crate::bootstrap::bootstrap(crate::bootstrap::BootstrapInput {
            data_dir: dir.join("app data"),
            host_env: &[],
            home_dirs: vec![],
            now: agentdock_core::time::Timestamp::now(),
        })
        .unwrap();
        state.set(Ok(std::sync::Arc::new(boot)));
        let err = block_on(session_config_in(&state, "not-an-id".into())).unwrap_err();
        assert_eq!(err.code, "invalid_session_id");
        let unknown = SessionId::generate().as_str().to_owned();
        let err = block_on(session_config_in(&state, unknown)).unwrap_err();
        assert_eq!(err.code, "session_not_found");
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }
}
