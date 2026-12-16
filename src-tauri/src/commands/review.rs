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

/// The code of `e` that only the review commands add to the task commands' own (`Some`), or
/// `None` for every other variant. Exhaustive on purpose: a new `TaskError` variant fails to
/// compile here until it is classified, and `review_error_codes_match_fixture` compares the
/// `Some` codes with `findings_view.json`.
pub(crate) fn review_only_code(e: &TaskError) -> Option<&'static str> {
    match e {
        TaskError::UnverifiedItems { .. } => Some("unverified_items"),
        TaskError::Transition(_)
        | TaskError::NotFound
        | TaskError::BadObjective
        | TaskError::ProjectUnavailable
        | TaskError::AdapterUnavailable
        | TaskError::CommitMessageRequired
        | TaskError::CommittedStillDirty
        | TaskError::ChecksRunning
        | TaskError::WorktreeChangedAfterChecks
        | TaskError::Uninterruptible
        | TaskError::NoLiveTurn
        | TaskError::Worktree(_)
        | TaskError::Session(_)
        | TaskError::Checks(_)
        | TaskError::Publish(_)
        | TaskError::Store(_)
        | TaskError::Approval(_)
        | TaskError::Guard(_) => None,
    }
}

fn review_error(e: &TaskError) -> ReviewIpcError {
    let mut out = ReviewIpcError::from(task_error(e));
    if let Some(code) = review_only_code(e) {
        out.code = code.to_owned();
    }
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
    use crate::commands::tasks::task_error_code;

    /// CONVENTIONS §0 rule 10 (a): the `Some` codes of [`review_only_code`] over a sample of every
    /// `TaskError` variant equal the fixture's `error_codes`; `review_error` uses the same code.
    #[test]
    fn review_error_codes_match_fixture() {
        use agentdock_integrations::worktree::WorktreeError;
        use agentdock_orchestrator::checks::CheckServiceError;
        use agentdock_orchestrator::{ApprovalError, GuardError, OrchestratorError, PublishError};
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../tests/fixtures/ipc/findings_view.json"))
                .unwrap();
        // Every variant has one sample at its own position: a new variant fails to compile here.
        let position = |e: &TaskError| match e {
            TaskError::Transition(_) => 0,
            TaskError::NotFound => 1,
            TaskError::BadObjective => 2,
            TaskError::ProjectUnavailable => 3,
            TaskError::AdapterUnavailable => 4,
            TaskError::CommitMessageRequired => 5,
            TaskError::CommittedStillDirty => 6,
            TaskError::ChecksRunning => 7,
            TaskError::WorktreeChangedAfterChecks => 8,
            TaskError::UnverifiedItems { .. } => 9,
            TaskError::Uninterruptible => 10,
            TaskError::NoLiveTurn => 11,
            TaskError::Worktree(_) => 12,
            TaskError::Session(_) => 13,
            TaskError::Checks(_) => 14,
            TaskError::Publish(_) => 15,
            TaskError::Store(_) => 16,
            TaskError::Approval(_) => 17,
            TaskError::Guard(_) => 18,
        };
        let samples = [
            TaskError::Transition("x".into()),
            TaskError::NotFound,
            TaskError::BadObjective,
            TaskError::ProjectUnavailable,
            TaskError::AdapterUnavailable,
            TaskError::CommitMessageRequired,
            TaskError::CommittedStillDirty,
            TaskError::ChecksRunning,
            TaskError::WorktreeChangedAfterChecks,
            TaskError::UnverifiedItems {
                ids: vec!["ac_2".into()],
            },
            TaskError::Uninterruptible,
            TaskError::NoLiveTurn,
            TaskError::Worktree(WorktreeError::NotARepository),
            TaskError::Session(OrchestratorError::Closed),
            TaskError::Checks(CheckServiceError::WrongState),
            TaskError::Publish(PublishError::NotFound),
            TaskError::Store(agentdock_store::Error::AlreadyOpen),
            TaskError::Approval(ApprovalError::NotFound),
            TaskError::Guard(GuardError::Denied),
        ];
        for (i, e) in samples.iter().enumerate() {
            assert_eq!(position(e), i);
        }
        let codes: Vec<&str> = samples.iter().filter_map(review_only_code).collect();
        assert_eq!(fixture["error_codes"], serde_json::json!(codes));
        for e in &samples {
            let out = review_error(e);
            match review_only_code(e) {
                Some(code) => {
                    assert_eq!(out.code, code);
                    assert_eq!(code, task_error_code(e));
                }
                None => assert!(out.ids.is_none(), "{e:?}"),
            }
        }
        let err = review_error(&samples[9]);
        assert_eq!(
            serde_json::to_value(&err).unwrap()["ids"],
            serde_json::json!(["ac_2"])
        );
    }
}
