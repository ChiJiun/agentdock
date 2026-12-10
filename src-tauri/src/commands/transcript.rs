//! `task_sessions` (P8-6a): read-only view of a task's sessions, so the frontend knows which
//! session's transcript to read and which one takes input.

use std::collections::HashSet;

use agentdock_core::{AdapterId, SessionId, SessionOutcome, SessionRole, SessionState, TaskId};
use agentdock_store::{Store, TaskSessionRow};
use serde::Serialize;

use super::{when_ready, IpcError};
use crate::state::AppState;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskSessionView {
    pub session_id: SessionId,
    pub role: SessionRole,
    pub state: SessionState,
    pub adapter_id: AdapterId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes_session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<SessionOutcome>,
    pub live: bool,
}

/// Every error code of this module's commands. IPC-only: the authority is this
/// enum (and `AppState::ready` / `join_error` for the first three); the TS mirror is
/// `TRANSCRIPT_ERROR_CODES`, checked by `transcript_page.json` `error_codes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptError {
    Starting,
    StartupFailed,
    Internal,
    UnknownTask,
    StoreError,
}

impl TranscriptError {
    pub const ALL: [TranscriptError; 5] = [
        Self::Starting,
        Self::StartupFailed,
        Self::Internal,
        Self::UnknownTask,
        Self::StoreError,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::StartupFailed => "startup_failed",
            Self::Internal => "internal",
            Self::UnknownTask => "unknown_task",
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

/// The store error text may quote stored values: only the kind is returned.
fn store_error<E>(_: E) -> IpcError {
    TranscriptError::StoreError.ipc("the event store could not be read")
}

#[tauri::command]
pub async fn task_sessions(
    state: tauri::State<'_, AppState>,
    task_id: String,
) -> Result<Vec<TaskSessionView>, IpcError> {
    let ready = state.ready()?;
    when_ready(&state, move || task_sessions_of(&ready.store, &task_id)).await
}

pub fn task_sessions_of(store: &Store, task_id: &str) -> Result<Vec<TaskSessionView>, IpcError> {
    let unknown = || TranscriptError::UnknownTask.ipc("no such task");
    let task = TaskId::parse(task_id).map_err(|_| unknown())?;
    store
        .task(&task)
        .map_err(store_error)?
        .ok_or_else(unknown)?;
    Ok(session_views(
        store.task_sessions(&task).map_err(store_error)?,
    ))
}

/// `live`: the newest `primary` / `repair` session that is not closed or failed and that no
/// other session supersedes (at most one per task).
pub fn session_views(rows: Vec<TaskSessionRow>) -> Vec<TaskSessionView> {
    let replaced: HashSet<SessionId> = rows
        .iter()
        .filter_map(|r| r.supersedes_session_id.clone())
        .collect();
    let live = rows
        .iter()
        .rposition(|r| {
            matches!(r.role, SessionRole::Primary | SessionRole::Repair)
                && !r.state.is_terminal()
                && !replaced.contains(&r.session_id)
        })
        .map(|i| rows[i].session_id.clone());
    rows.into_iter()
        .map(|r| TaskSessionView {
            live: live.as_ref() == Some(&r.session_id),
            session_id: r.session_id,
            role: r.role,
            state: r.state,
            adapter_id: r.adapter_id,
            supersedes_session_id: r.supersedes_session_id,
            outcome: r.outcome,
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::state::StartupStatus;

    #[test]
    fn gate_and_join_codes_are_the_listed_ones() {
        let state = AppState::default();
        let code = |s: &AppState| s.ready().err().map(|e| e.code);
        assert_eq!(
            code(&state).as_deref(),
            Some(TranscriptError::Starting.code())
        );
        state.set(Err(StartupStatus::Failed {
            code: "database_corrupt".to_string(),
            message: "m".to_string(),
            backup: None,
            data_dir: None,
        }));
        assert_eq!(
            code(&state).as_deref(),
            Some(TranscriptError::StartupFailed.code())
        );
        assert_eq!(
            super::super::join_error(tauri::Error::FailedToReceiveMessage).code,
            TranscriptError::Internal.code()
        );
    }
}
