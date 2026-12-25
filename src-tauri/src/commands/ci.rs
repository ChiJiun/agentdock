//! PR and CI phase commands (P8-4). Each maps to one decision of `TaskService`; nothing here
//! checks a state of its own.
//!
//! IPC-only values (CONVENTIONS §0 rule 10 (a)): [`PrCiStatusView`] with everything in it, and the
//! error shape [`CiIpcError`], mirrored to TS by `tests/fixtures/ipc/pr_status_view.json`
//! (`src/ipc/ci.ts`). The error codes are those of the task commands (`task_view.json`).

use std::path::PathBuf;

use agentdock_orchestrator::tasks::{ActionReason, PrCiStatusView};
use agentdock_orchestrator::TaskError;
use serde::Serialize;

use super::checks::host_path_dirs;
use super::tasks::{ensure_task_project, task_error, task_id};
use super::IpcError;
use crate::state::AppState;

/// [`IpcError`] plus, for `ci_not_accepted`, why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CiIpcError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<ActionReason>,
}

impl From<IpcError> for CiIpcError {
    fn from(e: IpcError) -> Self {
        Self {
            code: e.code,
            message: e.message,
            reason: None,
        }
    }
}

fn ci_error(e: &TaskError) -> CiIpcError {
    let mut out = CiIpcError::from(task_error(e));
    if let TaskError::CiNotAccepted { reason } = e {
        out.reason = Some(*reason);
    }
    out
}

/// What the store and the CI watch know now, in every task state. Never waits for GitHub.
#[tauri::command]
pub async fn task_pr_status(
    state: tauri::State<'_, AppState>,
    task_id: String,
) -> Result<PrCiStatusView, CiIpcError> {
    task_pr_status_in(&state, &task_id).await
}

pub(crate) async fn task_pr_status_in(
    state: &AppState,
    raw_task_id: &str,
) -> Result<PrCiStatusView, CiIpcError> {
    let ready = state.ready()?;
    let task = task_id(raw_task_id)?;
    let view = ready.tasks.pr_status(&task).await;
    view.map_err(|e| ci_error(&e))
}

/// "Check again": reads GitHub now, then returns the status. In `pr` this can write T34.
#[tauri::command]
pub async fn task_pr_check(
    state: tauri::State<'_, AppState>,
    task_id: String,
) -> Result<PrCiStatusView, CiIpcError> {
    task_pr_check_in(&state, &task_id, &host_path_dirs()).await
}

pub(crate) async fn task_pr_check_in(
    state: &AppState,
    raw_task_id: &str,
    path_dirs: &[PathBuf],
) -> Result<PrCiStatusView, CiIpcError> {
    let ready = state.ready()?;
    let task = task_id(raw_task_id)?;
    ensure_task_project(&ready, &task, path_dirs).await?;
    let checked = ready.tasks.pr_check(&task).await;
    checked.map_err(|e| ci_error(&e))?;
    task_pr_status_in(state, raw_task_id).await
}

/// T39 (user): the task completes. Nothing is merged.
#[tauri::command]
pub async fn task_accept_ci(
    state: tauri::State<'_, AppState>,
    task_id: String,
) -> Result<(), CiIpcError> {
    task_accept_ci_in(&state, &task_id, &host_path_dirs()).await
}

pub(crate) async fn task_accept_ci_in(
    state: &AppState,
    raw_task_id: &str,
    path_dirs: &[PathBuf],
) -> Result<(), CiIpcError> {
    let ready = state.ready()?;
    let task = task_id(raw_task_id)?;
    ensure_task_project(&ready, &task, path_dirs).await?;
    let done = ready.tasks.accept_ci(&task).await;
    done.map_err(|e| ci_error(&e))
}

/// T38 on the user's command: back to the implementation agent with `note` and the failed checks.
#[tauri::command]
pub async fn task_ci_send_back(
    state: tauri::State<'_, AppState>,
    task_id: String,
    note: String,
) -> Result<(), CiIpcError> {
    task_ci_send_back_in(&state, &task_id, &note, &host_path_dirs()).await
}

pub(crate) async fn task_ci_send_back_in(
    state: &AppState,
    raw_task_id: &str,
    note: &str,
    path_dirs: &[PathBuf],
) -> Result<(), CiIpcError> {
    let ready = state.ready()?;
    let task = task_id(raw_task_id)?;
    ensure_task_project(&ready, &task, path_dirs).await?;
    let done = ready.tasks.ci_send_back(&task, note).await;
    done.map_err(|e| ci_error(&e))
}

/// T36 (user): gives up after a failed push or pull request creation. Like pause and cancel it
/// does not need the project's services: a missing folder or Git must not close this exit.
#[tauri::command]
pub async fn task_fail_pr(
    state: tauri::State<'_, AppState>,
    task_id: String,
) -> Result<(), CiIpcError> {
    task_fail_pr_in(&state, &task_id).await
}

pub(crate) async fn task_fail_pr_in(state: &AppState, raw_task_id: &str) -> Result<(), CiIpcError> {
    let ready = state.ready()?;
    let task = task_id(raw_task_id)?;
    let done = ready.tasks.fail_pr(&task).await;
    done.map_err(|e| ci_error(&e))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Arc;

    use agentdock_core::{
        CheckId, CheckOrigin, CheckState, OperationId, OperationKind, OperationState, TaskId,
        TaskState,
    };
    use agentdock_orchestrator::tasks::{
        project_phase, ActionActor, CiStatus, CiWatchState, OpenOperation, PhaseInputs, PhaseView,
        PublishBlocker, RecordedPr,
    };
    use agentdock_store::CheckRow;
    use serde_json::{json, Value};
    use tauri::async_runtime::block_on;

    use crate::commands::publish::task_push_in;
    use crate::commands::publish::tests::{
        checks_rule, create_rule, git_ok, no_pr_rule, pull_rule, ready_state, repo_rule, temp_dir,
        Fx, PUSHED_SHA,
    };
    use crate::commands::tasks::{project_lookup, task_error_code, task_error_samples};

    fn fixture() -> Value {
        serde_json::from_str(include_str!("../../tests/fixtures/ipc/pr_status_view.json")).unwrap()
    }

    /// One value per variant: the exhaustive `match` stops compiling when a variant is added.
    macro_rules! every {
        ($ty:ident { $($variant:ident $({ $($field:ident: $value:expr),+ })?),+ $(,)? }) => {{
            fn listed(v: &$ty) {
                match v {
                    $($ty::$variant { .. } => {})+
                }
            }
            let all = vec![$($ty::$variant $({ $($field: $value),+ })?),+];
            all.iter().for_each(listed);
            all
        }};
    }

    fn view(
        task_state: TaskState,
        checks: &[CheckRow],
        live: Option<&CiStatus>,
        blockers: Option<&[PublishBlocker]>,
    ) -> PrCiStatusView {
        let phase = project_phase(&PhaseInputs {
            task_state,
            return_state: None,
            checks,
            entered_ci_seq: None,
            live_status: live,
            publish_blockers: blockers,
        });
        PrCiStatusView {
            phase,
            pull_request: None,
            pushed_sha: None,
            open_operations: vec![],
            can_give_up: false,
            ci_watch: CiWatchState::None,
        }
    }

    #[test]
    fn pr_status_view_matches_fixture() {
        let green_with = |recorded: CheckState| {
            let row = CheckRow {
                id: CheckId::generate(),
                task_id: TaskId::generate(),
                name: "CI / build".into(),
                origin: CheckOrigin::Ci,
                state: recorded,
                exit_code: None,
                started_seq: 1,
            };
            let mut green = view(TaskState::Ci, &[row], Some(&CiStatus::Success), None);
            let PhaseView::Ci { checks, .. } = &mut green.phase.phase else {
                panic!("not in ci")
            };
            checks[0].url = Some("https://github.com/o/r/actions/runs/1/job/2".into());
            green.pull_request = Some(RecordedPr {
                number: 12,
                url: "https://github.com/o/r/pull/12".into(),
            });
            green.pushed_sha = Some("a".repeat(40));
            green.ci_watch = CiWatchState::Polling;
            green
        };
        let missing = [PublishBlocker::NotPushedThisRound, PublishBlocker::NoPr];
        let mut failed_push = view(TaskState::Pr, &[], None, Some(&missing));
        failed_push.can_give_up = true;
        let mut lost_push = view(TaskState::Interrupted, &[], None, None);
        lost_push.open_operations = [
            OperationState::Recorded,
            OperationState::Started,
            OperationState::OutcomeUnknown,
        ]
        .into_iter()
        .map(|state| OpenOperation {
            operation_id: OperationId::parse("op_01JD0000000000000000000001").unwrap(),
            kind: OperationKind::GitPush,
            state,
        })
        .collect();
        let sha = |c: &str| c.repeat(40);
        let expected = json!({
            "views": {
                "pr": view(TaskState::Pr, &[], None, None),
                "failed_push": failed_push,
                "ci": green_with(CheckState::Passed),
                "ci_green_not_recorded": green_with(CheckState::Running),
                "ci_green_after_a_failure": green_with(CheckState::Failed),
                "open_operations": lost_push,
                "completed": view(TaskState::Completed, &[], None, None),
            },
            "publish_blockers": every!(PublishBlocker {
                NotPushedThisRound,
                NoPr,
                UnreconciledOperation { operation_id: "op_1".into() },
                PrNotOpen,
                PrIsDraft,
                PrHeadMismatch { expected: sha("a"), found: sha("b") },
                PrOtherRepository,
                GitHubUnavailable,
            }),
            "ci_statuses": every!(CiStatus {
                Pending,
                Success,
                Failure { failed: vec!["CI / build".into(), "lint".into()] },
                NoChecks,
                HeadChanged { expected: sha("a"), found: sha("c") },
                Unavailable { consecutive_failures: 3 },
            }),
            "ci_watch_states": every!(CiWatchState { None, Starting, Polling, Stopped }),
            "action_actors": every!(ActionActor { User, Integration, Orchestrator }),
            "action_reasons": every!(ActionReason {
                WrongState,
                PublishBlocked,
                NotEvaluated,
                CiPending,
                CiFailed,
                NoChecks,
                HeadChanged,
                CiUnavailable,
                EarlierFailure,
            }),
            "errors": {
                "plain": ci_error(&TaskError::NotFound),
                "not_accepted": ci_error(&TaskError::CiNotAccepted {
                    reason: ActionReason::EarlierFailure,
                }),
            },
        });
        assert_eq!(expected, fixture());
    }

    /// The codes are the task commands' own, and only `ci_not_accepted` has a `reason`.
    #[test]
    fn ci_errors_keep_the_task_codes() {
        for e in &task_error_samples() {
            let out = ci_error(e);
            assert_eq!(out.code, task_error_code(e));
            assert_eq!(out.reason.is_some(), out.code == "ci_not_accepted", "{e:?}");
        }
    }

    fn codes(state: &AppState, task: &str) -> [String; 5] {
        block_on(async {
            [
                task_pr_status_in(state, task).await.unwrap_err().code,
                task_pr_check_in(state, task, &[]).await.unwrap_err().code,
                task_accept_ci_in(state, task, &[]).await.unwrap_err().code,
                task_ci_send_back_in(state, task, "fix it", &[])
                    .await
                    .unwrap_err()
                    .code,
                task_fail_pr_in(state, task).await.unwrap_err().code,
            ]
        })
    }

    #[test]
    fn commands_need_ready_and_a_known_task() {
        assert_eq!(codes(&AppState::default(), "t"), ["starting"; 5]);
        let dir = temp_dir("ci-ids");
        let state = ready_state(&dir);
        for task in ["bad", TaskId::generate().as_str()] {
            assert_eq!(codes(&state, task), ["task_not_found"; 5], "{task}");
        }
        drop(state);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_again_moves_on_and_only_green_ci_is_accepted() {
        let fx = Fx::new("ci-accept");
        fx.pushed();
        let (state, task, dirs) = (&fx.state, fx.task.as_str(), &fx.path_dirs);
        let rules = |draft: bool, bucket: &str| {
            json!([
                pull_rule(PUSHED_SHA, draft),
                checks_rule(bucket),
                no_pr_rule(),
                create_rule(),
                repo_rule()
            ])
        };
        fx.script(rules(true, "pending"));
        fx.create_pr().unwrap();
        let draft = PhaseView::Pr {
            blockers: Some(vec![PublishBlocker::PrIsDraft]),
        };
        let shown = block_on(task_pr_status_in(state, task)).unwrap();
        assert_eq!((shown.phase.phase, fx.state_now()), (draft, TaskState::Pr));

        fx.script(rules(false, "pending"));
        block_on(task_pr_check_in(state, task, dirs)).unwrap();
        assert_eq!(fx.state_now(), TaskState::Ci);
        let view = block_on(task_pr_check_in(state, task, dirs)).unwrap();
        assert_eq!(view.ci_watch, CiWatchState::Polling);
        let PhaseView::Ci { status, checks } = view.phase.phase else {
            panic!("not in ci")
        };
        assert_eq!((status, checks.len()), (CiStatus::Pending, 1));
        assert_eq!(view.pull_request.unwrap().number, 12);
        assert_eq!(view.pushed_sha.as_deref(), Some(PUSHED_SHA));
        let refused = block_on(task_accept_ci_in(state, task, dirs)).unwrap_err();
        assert_eq!(
            (refused.code.as_str(), refused.reason),
            ("ci_not_accepted", Some(ActionReason::CiPending))
        );
        assert_eq!(fx.state_now(), TaskState::Ci);

        fx.script(rules(false, "pass"));
        block_on(task_accept_ci_in(state, task, dirs)).unwrap();
        assert_eq!(fx.state_now(), TaskState::Completed);
        let view = block_on(task_pr_status_in(state, task)).unwrap();
        assert_eq!(view.phase.phase, PhaseView::Completed);
        assert_eq!(view.pull_request.unwrap().number, 12);
    }

    /// After a start of the app nothing has built the project's services yet.
    #[test]
    fn check_again_builds_the_project_services() {
        let fx = Fx::new("ci-services");
        fx.pushed();
        let (state, task, dirs) = (&fx.state, fx.task.as_str(), &fx.path_dirs);
        let rules = |draft: bool| {
            json!([
                pull_rule(PUSHED_SHA, draft),
                checks_rule("pending"),
                no_pr_rule(),
                create_rule(),
                repo_rule()
            ])
        };
        fx.script(rules(true));
        fx.create_pr().unwrap();
        assert_eq!(fx.state_now(), TaskState::Pr);

        fx.script(rules(false));
        fx.ready.projects.clear();
        block_on(task_pr_check_in(state, task, dirs)).unwrap();
        assert_eq!(fx.state_now(), TaskState::Ci);
        fx.ready.projects.clear();
        let view = block_on(task_pr_check_in(state, task, dirs)).unwrap();
        let PhaseView::Ci { status, .. } = view.phase.phase else {
            panic!("not in ci")
        };
        assert_eq!(status, CiStatus::Pending);
    }

    #[test]
    fn send_back_needs_a_note_and_leaves_ci() {
        let fx = Fx::new("ci-back");
        fx.pushed();
        fx.script(json!([
            pull_rule(PUSHED_SHA, false),
            checks_rule("pending"),
            no_pr_rule(),
            create_rule(),
            repo_rule()
        ]));
        fx.create_pr().unwrap();
        assert_eq!(fx.state_now(), TaskState::Ci);
        let (state, task, dirs) = (&fx.state, fx.task.as_str(), &fx.path_dirs);
        let send = |note: &str| block_on(task_ci_send_back_in(state, task, note, dirs));
        assert_eq!(send("  ").unwrap_err().code, "bad_objective");
        assert_eq!(fx.state_now(), TaskState::Ci);
        send("rename the parser").unwrap();
        assert_ne!(fx.state_now(), TaskState::Ci);
    }

    /// A push refused for the worktree or its commit records no operation, so the failed one before
    /// it still allows "Give up". `PrPhasePanel` names that exit, not "Cancel task".
    #[test]
    fn a_push_refused_after_a_failed_publish_can_still_be_given_up() {
        let fx = Fx::new("ci-refused-push");
        let (state, task) = (&fx.state, fx.task.as_str());
        let can_give_up = || {
            let shown = block_on(task_pr_status_in(state, task));
            shown.unwrap().can_give_up
        };
        let push = || {
            let pushed = block_on(task_push_in(state, task, &fx.path_dirs));
            pushed.unwrap_err().code
        };
        let row = fx.ready.store.task(&fx.task).unwrap().unwrap();
        let tree = PathBuf::from(row.worktree_path.unwrap());
        git_ok(&tree, &["commit", "-q", "--allow-empty", "-m", "by hand"]);
        assert_eq!(push(), "untested_commit");
        assert!(!can_give_up(), "nothing failed yet");

        git_ok(&tree, &["reset", "-q", "--hard", "HEAD~1"]);
        fx.pushed();
        let mut broken = create_rule();
        broken["exit"] = json!(1);
        broken["stdout"] = json!("");
        fx.script(json!([no_pr_rule(), broken, repo_rule()]));
        assert_eq!(fx.create_pr().unwrap_err().code, "gh_failed");
        git_ok(&tree, &["commit", "-q", "--allow-empty", "-m", "by hand"]);
        assert_eq!(push(), "untested_commit");
        assert!(can_give_up());
        std::fs::write(tree.join("left.txt"), "x").unwrap();
        assert_eq!(push(), "worktree_dirty");
        assert!(can_give_up());
        block_on(task_fail_pr_in(state, task)).unwrap();
        assert_eq!(fx.state_now(), TaskState::Failed);
    }

    #[test]
    fn giving_up_needs_a_failed_publish_but_no_project_services() {
        let fx = Fx::new("ci-give-up");
        fx.pushed();
        let (state, task) = (&fx.state, fx.task.as_str());
        let refused = block_on(task_fail_pr_in(state, task)).unwrap_err();
        assert_eq!(refused.code, "transition_refused");
        let mut broken = create_rule();
        broken["exit"] = json!(1);
        broken["stdout"] = json!("");
        fx.script(json!([no_pr_rule(), broken, repo_rule()]));
        assert_eq!(fx.create_pr().unwrap_err().code, "gh_failed");
        let shown = block_on(task_pr_status_in(state, task)).unwrap();
        assert!(shown.can_give_up);
        fx.ready.projects.clear();
        block_on(task_fail_pr_in(state, task)).unwrap();
        let lookup = project_lookup(Arc::clone(&fx.ready.store), Arc::clone(&fx.ready.projects));
        assert!(lookup(&fx.project).is_err(), "not built for this");
        assert_eq!(fx.state_now(), TaskState::Failed);
        let row = fx.ready.store.task(&fx.task).unwrap().unwrap();
        assert_eq!(row.failure.unwrap().code, "operation_failed");
    }
}
