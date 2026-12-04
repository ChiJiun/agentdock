//! Acceptance checklist commands (P6-3). Every call is the user's own action in the task
//! inspector, so the service writes it with actor `user`; nothing an agent sends reaches these.
//!
//! IPC error codes (stable snake_case; this mapping is the authority, mirrored to TS through
//! `src-tauri/tests/fixtures/ipc/acceptance_view.json` `error_codes`): see
//! [`acceptance_error_code`]. A malformed task id is `not_found`, like an unknown one.

use agentdock_core::payload::task::{AcceptanceChecklist, AcceptanceStatus};
use agentdock_core::TaskId;
use agentdock_orchestrator::{AcceptanceError, ChecklistInput};
use serde::Deserialize;

use crate::commands::{when_ready, IpcError};
use crate::state::AppState;

/// What the "Define checklist" editor sends: `{ "lines": "…" }` or `{ "json": "…" }`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DefineInput {
    Lines(String),
    Json(String),
}

/// The stable IPC code of every `AcceptanceError` variant.
pub fn acceptance_error_code(err: &AcceptanceError) -> &'static str {
    match err {
        AcceptanceError::NotFound => "not_found",
        AcceptanceError::WrongState => "acceptance_wrong_state",
        AcceptanceError::Invalid(_) => "acceptance_invalid",
        AcceptanceError::UnknownCheck(_) => "acceptance_unknown_check",
        AcceptanceError::NoSuchItem => "acceptance_no_such_item",
        AcceptanceError::Stale => "acceptance_stale",
        AcceptanceError::Store(_) => "acceptance_store_error",
    }
}

fn acceptance_error(err: AcceptanceError) -> IpcError {
    IpcError {
        code: acceptance_error_code(&err).to_string(),
        message: err.to_string(),
    }
}

fn task_id(id: &str) -> Result<TaskId, IpcError> {
    TaskId::parse(id).map_err(|_| acceptance_error(AcceptanceError::NotFound))
}

/// Sets (or replaces) the task's checklist while it is queued, preparing or running.
#[tauri::command]
pub async fn acceptance_define(
    state: tauri::State<'_, AppState>,
    task_id: String,
    input: DefineInput,
) -> Result<AcceptanceChecklist, IpcError> {
    acceptance_define_in(&state, task_id, input).await
}

/// Body of `acceptance_define`.
pub(crate) async fn acceptance_define_in(
    state: &AppState,
    task: String,
    input: DefineInput,
) -> Result<AcceptanceChecklist, IpcError> {
    let ready = state.ready()?;
    when_ready(state, move || {
        let input = match input {
            DefineInput::Lines(text) => ChecklistInput::Lines(text),
            DefineInput::Json(text) => ChecklistInput::Json(text),
        };
        ready
            .acceptance
            .define(&task_id(&task)?, input)
            .map_err(acceptance_error)
    })
    .await
}

/// The user marks one item verified; `shown_status` is the status the inspector displayed.
#[tauri::command]
pub async fn acceptance_confirm(
    state: tauri::State<'_, AppState>,
    task_id: String,
    item_id: String,
    shown_status: AcceptanceStatus,
) -> Result<(), IpcError> {
    acceptance_confirm_in(&state, task_id, item_id, shown_status).await
}

/// Body of `acceptance_confirm`.
pub(crate) async fn acceptance_confirm_in(
    state: &AppState,
    task: String,
    item_id: String,
    shown_status: AcceptanceStatus,
) -> Result<(), IpcError> {
    let ready = state.ready()?;
    when_ready(state, move || {
        ready
            .acceptance
            .confirm_item(&task_id(&task)?, &item_id, shown_status)
            .map_err(acceptance_error)
    })
    .await
}

/// The user marks one item not verified again.
#[tauri::command]
pub async fn acceptance_reset(
    state: tauri::State<'_, AppState>,
    task_id: String,
    item_id: String,
) -> Result<(), IpcError> {
    acceptance_reset_in(&state, task_id, item_id).await
}

/// Body of `acceptance_reset`.
pub(crate) async fn acceptance_reset_in(
    state: &AppState,
    task: String,
    item_id: String,
) -> Result<(), IpcError> {
    let ready = state.ready()?;
    when_ready(state, move || {
        ready
            .acceptance
            .reset_item(&task_id(&task)?, &item_id)
            .map_err(acceptance_error)
    })
    .await
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agentdock_core::payload::task::{AcceptanceEvidence, AcceptanceItem, Verification};
    use agentdock_core::{CheckId, Timestamp};
    use std::collections::BTreeSet;

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!(
            "../../tests/fixtures/ipc/acceptance_view.json"
        ))
        .unwrap()
    }

    /// One item of each status and both verification kinds.
    fn sample() -> AcceptanceChecklist {
        let item = |id: &str, description: &str, verification, status, evidence| AcceptanceItem {
            item_id: id.into(),
            description: description.into(),
            verification,
            status,
            evidence,
        };
        AcceptanceChecklist {
            version: 1,
            items: vec![
                item(
                    "ac_1",
                    "<img src=x onerror=alert(1)> renders as text",
                    Verification::Manual,
                    AcceptanceStatus::Failing,
                    None,
                ),
                item(
                    "ac_tests",
                    "cargo test passes",
                    Verification::Check {
                        check_name: "cargo test".into(),
                    },
                    AcceptanceStatus::Claimed,
                    None,
                ),
                item(
                    "ac_docs",
                    "Docs updated",
                    Verification::Manual,
                    AcceptanceStatus::Passed,
                    Some(AcceptanceEvidence::UserConfirmed {
                        user_confirmed_at: Timestamp::parse("2026-12-04T02:00:07.000Z").unwrap(),
                    }),
                ),
                item(
                    "ac_lint",
                    "clippy is clean",
                    Verification::Check {
                        check_name: "cargo clippy".into(),
                    },
                    AcceptanceStatus::Passed,
                    Some(AcceptanceEvidence::Check {
                        check_id: CheckId::parse("chk_01JD0000000000000000000000").unwrap(),
                    }),
                ),
            ],
        }
    }

    #[test]
    fn acceptance_view_matches_fixture() {
        assert_eq!(
            serde_json::to_value(sample()).unwrap(),
            fixture()["checklist"]
        );
    }

    #[test]
    fn acceptance_error_codes_match_fixture() {
        let all = [
            AcceptanceError::NotFound,
            AcceptanceError::WrongState,
            AcceptanceError::Invalid("x"),
            AcceptanceError::UnknownCheck("x".into()),
            AcceptanceError::NoSuchItem,
            AcceptanceError::Stale,
            AcceptanceError::Store(agentdock_store::Error::Busy),
        ];
        // A new variant fails to compile here until it is listed above and in the fixture.
        for err in &all {
            match err {
                AcceptanceError::NotFound
                | AcceptanceError::WrongState
                | AcceptanceError::Invalid(_)
                | AcceptanceError::UnknownCheck(_)
                | AcceptanceError::NoSuchItem
                | AcceptanceError::Stale
                | AcceptanceError::Store(_) => {}
            }
        }
        let codes: BTreeSet<String> = all
            .iter()
            .map(|e| acceptance_error_code(e).to_string())
            .collect();
        assert_eq!(codes.len(), all.len(), "two variants share a code");
        let want: BTreeSet<String> = fixture()["error_codes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert_eq!(codes, want);
    }

    #[test]
    fn define_input_shapes() {
        let lines: DefineInput = serde_json::from_str(r#"{"lines":"a\nb"}"#).unwrap();
        assert!(matches!(lines, DefineInput::Lines(ref t) if t == "a\nb"));
        let json: DefineInput = serde_json::from_str(r#"{"json":"{}"}"#).unwrap();
        assert!(matches!(json, DefineInput::Json(_)));
    }

    /// The three bodies refuse before Ready (`starting`) and write nothing.
    #[test]
    fn acceptance_commands_are_refused_until_ready() {
        use tauri::async_runtime::block_on;
        let state = AppState::default();
        let task = TaskId::generate().to_string();
        let err = block_on(acceptance_define_in(
            &state,
            task.clone(),
            DefineInput::Lines("x".into()),
        ))
        .unwrap_err();
        assert_eq!(err.code, "starting");
        let err = block_on(acceptance_confirm_in(
            &state,
            task.clone(),
            "ac_1".into(),
            AcceptanceStatus::Failing,
        ))
        .unwrap_err();
        assert_eq!(err.code, "starting");
        let err = block_on(acceptance_reset_in(&state, task, "ac_1".into())).unwrap_err();
        assert_eq!(err.code, "starting");
    }
}
