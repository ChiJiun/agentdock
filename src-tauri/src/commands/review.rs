//! Review-phase commands (P8-3c; P8-3b adds its commands here). `review_accept_without_pr`
//! is T29: the user ends a `review` task without a PR. It maps 1:1 to
//! `TaskService::accept_without_pr`.
//!
//! IPC-only values (CONVENTIONS §0 rule 10 (a)): the error shape [`ReviewIpcError`] and its
//! codes, mirrored to TS by `tests/fixtures/ipc/findings_view.json` (`error_codes`,
//! `src/ipc/review.ts`).

use agentdock_core::TaskId;
use agentdock_orchestrator::TaskError;
use serde::Serialize;

use super::tasks::{task_error, task_id};
use super::IpcError;
use crate::state::AppState;

/// [`IpcError`] plus, for `unverified_items`, the ids that are unverified now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReviewIpcError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ids: Option<Vec<String>>,
}

impl From<IpcError> for ReviewIpcError {
    fn from(e: IpcError) -> Self {
        Self {
            code: e.code,
            message: e.message,
            ids: None,
        }
    }
}

fn review_error(e: &TaskError) -> ReviewIpcError {
    let mut out = ReviewIpcError::from(task_error(e));
    if let TaskError::UnverifiedItems { ids } = e {
        out.ids = Some(ids.clone());
    }
    out
}

/// T29 (user). `acknowledged_ids` are the unverified acceptance items the user was shown and
/// ticked (empty when none were shown). Different from the current ones → `unverified_items`
/// with the current ids, nothing written.
#[tauri::command]
pub async fn review_accept_without_pr(
    state: tauri::State<'_, AppState>,
    task_id: String,
    acknowledged_ids: Vec<String>,
) -> Result<(), ReviewIpcError> {
    review_accept_without_pr_in(&state, &task_id, &acknowledged_ids).await
}

pub(crate) async fn review_accept_without_pr_in(
    state: &AppState,
    raw_task_id: &str,
    acknowledged_ids: &[String],
) -> Result<(), ReviewIpcError> {
    let ready = state.ready()?;
    let task: TaskId = task_id(raw_task_id)?;
    ready
        .tasks
        .accept_without_pr(&task, acknowledged_ids)
        .await
        .map_err(|e| review_error(&e))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CONVENTIONS §0 rule 10 (a): the fixture's `error_codes` are the codes this module adds to
    /// the task commands' own.
    #[test]
    fn review_error_codes_match_fixture() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../tests/fixtures/ipc/findings_view.json"))
                .unwrap();
        let err = review_error(&TaskError::UnverifiedItems {
            ids: vec!["ac_2".into()],
        });
        assert_eq!(fixture["error_codes"], serde_json::json!([err.code]));
        assert_eq!(
            serde_json::to_value(&err).unwrap()["ids"],
            serde_json::json!(["ac_2"])
        );
        let other = serde_json::to_value(review_error(&TaskError::NotFound)).unwrap();
        assert!(other.get("ids").is_none());
    }
}
