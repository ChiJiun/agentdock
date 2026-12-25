//! Review-phase commands (P8-3c, P8-3b). Each maps 1:1 to one method of `TaskService`, which
//! takes the task lock and decides; nothing here checks a state of its own.
//!
//! IPC-only values (CONVENTIONS §0 rule 10 (a)): [`FindingsView`] with its failure codes, and the
//! error shape [`ReviewIpcError`] with its codes, mirrored to TS by
//! `tests/fixtures/ipc/findings_view.json` (`view`, `reviewer`, `failure_codes`,
//! `error_codes`, `src/ipc/review.ts`).

use agentdock_core::TaskId;
use agentdock_orchestrator::tasks::FindingsView;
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
    /// Only for `reviewer_running`: no review round is in flight, but a review session is still
    /// open because its shutdown failed (pause or cancel closes it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub close_failed: Option<bool>,
}

impl From<IpcError> for ReviewIpcError {
    fn from(e: IpcError) -> Self {
        Self {
            code: e.code,
            message: e.message,
            ids: None,
            close_failed: None,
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
        TaskError::ReviewerRunning { .. } => Some("reviewer_running"),
        TaskError::NoMergeableVerdict => Some("no_mergeable_verdict"),
        TaskError::CommitAlreadyPushed => Some("commit_already_pushed"),
        TaskError::Transition(_)
        | TaskError::NotFound
        | TaskError::BadObjective
        | TaskError::ProjectUnavailable
        | TaskError::AdapterUnavailable
        | TaskError::AdapterNotAllowed
        | TaskError::AdapterTermsUnconfirmed
        | TaskError::CommitMessageRequired
        | TaskError::CommittedStillDirty
        | TaskError::ChecksRunning
        | TaskError::WorktreeChangedAfterChecks
        | TaskError::OperationUnreconciled
        | TaskError::CiNotAccepted { .. }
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
    match e {
        TaskError::UnverifiedItems { ids } => out.ids = Some(ids.clone()),
        TaskError::ReviewerRunning { close_failed } => out.close_failed = Some(*close_failed),
        _ => {}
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

/// The Findings panel's data. Read again while `reviewer` is not `null`: a round that failed
/// writes no event of its own.
#[tauri::command]
pub async fn review_findings(
    state: tauri::State<'_, AppState>,
    task_id: String,
) -> Result<FindingsView, ReviewIpcError> {
    let ready = state.ready()?;
    let task: TaskId = self::task_id(&task_id)?;
    let view = ready.tasks.review_findings(&task).await;
    view.map_err(|e| review_error(&e))
}

/// T28 (user): the task moves on to `pr`. Needs a current `mergeable` verdict about the commit
/// the worktree still holds; `acknowledged_ids` as for [`review_accept_without_pr`].
#[tauri::command]
pub async fn review_proceed_to_pr(
    state: tauri::State<'_, AppState>,
    task_id: String,
    acknowledged_ids: Vec<String>,
) -> Result<(), ReviewIpcError> {
    let ready = state.ready()?;
    let task: TaskId = self::task_id(&task_id)?;
    let done = ready
        .tasks
        .review_proceed_to_pr(&task, &acknowledged_ids)
        .await;
    done.map_err(|e| review_error(&e))
}

/// T27 on the user's command: back to the implementation agent with `note` and the findings.
#[tauri::command]
pub async fn review_send_back(
    state: tauri::State<'_, AppState>,
    task_id: String,
    note: String,
) -> Result<(), ReviewIpcError> {
    let ready = state.ready()?;
    let task: TaskId = self::task_id(&task_id)?;
    let done = ready.tasks.review_send_back(&task, &note).await;
    done.map_err(|e| review_error(&e))
}

/// A new round with a fresh reviewer; returns when the round is registered.
#[tauri::command]
pub async fn review_rerun(
    state: tauri::State<'_, AppState>,
    task_id: String,
) -> Result<(), ReviewIpcError> {
    let ready = state.ready()?;
    let task: TaskId = self::task_id(&task_id)?;
    let done = ready.tasks.review_rerun(&task).await;
    done.map_err(|e| review_error(&e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::tasks::{task_error_code, task_error_samples};
    use agentdock_core::payload::session::ReviewVerdict;
    use agentdock_orchestrator::tasks::{
        FindingView, ReviewFailure, ReviewFailureCode, ReviewerStatus, VerdictView,
    };

    #[test]
    fn findings_view_matches_fixture() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../tests/fixtures/ipc/findings_view.json"))
                .unwrap();
        let view = FindingsView {
            verdict: Some(VerdictView {
                verdict: ReviewVerdict::Blocking,
                error: None,
                head_sha: "0123456789abcdef0123456789abcdef01234567".into(),
                current: true,
                blocking: vec![FindingView {
                    title: "Panic on empty input".into(),
                    category: "bug".into(),
                    file: Some("src/parser.rs".into()),
                    line: Some(42),
                    detail: "parse(\"\") unwraps None.".into(),
                }],
                suggestions: vec![FindingView {
                    title: "Name the constant".into(),
                    category: "style".into(),
                    file: None,
                    line: None,
                    detail: String::new(),
                }],
            }),
            reviewer: None,
            failure: Some(ReviewFailure {
                code: ReviewFailureCode::NotSentBack,
                detail: Some("the task was not sent back".into()),
                agent: None,
            }),
        };
        assert_eq!(serde_json::to_value(&view).unwrap(), fixture["view"]);
        let sign_in = ReviewFailure {
            code: ReviewFailureCode::AuthRequired,
            detail: Some("agent launch failed: Authentication required".into()),
            agent: Some("Claude Code".into()),
        };
        assert_eq!(
            serde_json::to_value(sign_in).unwrap(),
            fixture["sign_in_failure"]
        );
        let reviewer = ReviewerStatus {
            close_failed: false,
            denial_limit: true,
            closing: true,
        };
        assert_eq!(serde_json::to_value(reviewer).unwrap(), fixture["reviewer"]);
        assert_eq!(
            serde_json::to_value(ReviewFailureCode::ALL).unwrap(),
            fixture["failure_codes"]
        );
    }

    /// CONVENTIONS §0 rule 10 (a): the `Some` codes of [`review_only_code`] over a sample of every
    /// `TaskError` variant equal the fixture's `error_codes`; `review_error` uses the same code.
    #[test]
    fn review_error_codes_match_fixture() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../tests/fixtures/ipc/findings_view.json"))
                .unwrap();
        // `task_error_table!` (tasks.rs) yields one sample per `TaskError` variant, and
        // `task_error_codes_match_fixture` checks the same samples against `task_view.json`.
        let samples = task_error_samples();
        let mut codes: Vec<&str> = samples.iter().filter_map(review_only_code).collect();
        // The fixture lists the codes sorted (P8-3 §3), not in `TaskError` order.
        codes.sort_unstable();
        assert_eq!(fixture["error_codes"], serde_json::json!(codes));
        for e in &samples {
            let out = review_error(e);
            match review_only_code(e) {
                Some(code) => {
                    assert_eq!(out.code, code);
                    assert_eq!(code, task_error_code(e));
                }
                None => assert!(out.ids.is_none() && out.close_failed.is_none(), "{e:?}"),
            }
        }
        for close_failed in [false, true] {
            let err = review_error(&TaskError::ReviewerRunning { close_failed });
            assert_eq!(err.code, "reviewer_running");
            assert_eq!(
                serde_json::to_value(&err).unwrap()["close_failed"],
                serde_json::json!(close_failed)
            );
            assert!(err.ids.is_none());
        }
        let err = review_error(&TaskError::UnverifiedItems {
            ids: vec!["ac_2".into()],
        });
        assert_eq!(
            serde_json::to_value(&err).unwrap()["ids"],
            serde_json::json!(["ac_2"])
        );
    }
}
