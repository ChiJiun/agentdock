//! What the UI shows of a task's pull request and CI (P8-4). Read from the store and this process's
//! memory only: never waits for the network, a poll or the task lock, and works in every task
//! state, so that an operation with an unknown outcome is still named after a restart.

use agentdock_core::{OperationId, OperationKind, OperationState, TaskId, TaskState};
use agentdock_store::Tx;

use super::ci_exits::may_give_up;
use super::ci_watcher::CiWatchState;
use super::pr_phase::{current_blockers, KeptBlockers};
use super::projection::{project_phase, shown_state, PhaseInputs, PhaseView, PrCiPhaseView};
use super::store_sink::entered_ci_seq;
use super::{blocking, run_tx, TaskError, TaskService};
use crate::publish_pr::{parse_recorded, publish_basis};

/// Mirrored to TS by `src/ipc/ci.ts`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PrCiStatusView {
    #[serde(flatten)]
    pub phase: PrCiPhaseView,
    /// The latest pull request recorded in any round.
    pub pull_request: Option<RecordedPr>,
    /// The commit pushed in this PR round.
    pub pushed_sha: Option<String>,
    pub open_operations: Vec<OpenOperation>,
    /// Whether [`TaskService::fail_pr`] would be accepted now.
    pub can_give_up: bool,
    /// Before `polling`, the CI status in `phase` comes from the store alone: `no_checks` then
    /// means "not read yet".
    pub ci_watch: CiWatchState,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RecordedPr {
    pub number: u64,
    pub url: String,
}

/// An operation that is `recorded`, `started` or `outcome_unknown`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct OpenOperation {
    pub operation_id: OperationId,
    pub kind: OperationKind,
    pub state: OperationState,
}

/// GitHub's page of each CI check started since `round`, in the order of `Store::checks_of`.
fn ci_check_urls(
    tx: &Tx<'_>,
    task: &TaskId,
    round: i64,
) -> agentdock_store::Result<Vec<Option<String>>> {
    let mut stmt = tx.sql().prepare(
        "SELECT external_url FROM checks WHERE task_id = ?1 AND origin = 'ci' \
         AND started_seq > ?2 ORDER BY started_seq",
    )?;
    let urls = stmt
        .query_map((task.as_str(), round), |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(urls)
}

impl TaskService {
    pub async fn pr_status(&self, task: &TaskId) -> Result<PrCiStatusView, TaskError> {
        let kept = self.kept_blockers(task);
        let (this, id) = (self.clone(), task.clone());
        blocking(move || run_tx(&this.inner.deps.store, |tx| this.status_in(tx, &id, kept))).await
    }

    fn status_in(
        &self,
        tx: &Tx<'_>,
        task: &TaskId,
        kept: Option<KeptBlockers>,
    ) -> Result<PrCiStatusView, TaskError> {
        let row = tx.task(task)?.ok_or(TaskError::NotFound)?;
        let return_state = row.awaiting.as_ref().map(|(_, state)| *state);
        let round = match shown_state(row.state, return_state) {
            TaskState::Ci => entered_ci_seq(tx, task)?,
            _ => None,
        };
        let (ci_watch, live) = match round {
            Some(round) => self.ci_watch_in(task, round),
            None => (CiWatchState::None, None),
        };
        let blockers = current_blockers(tx, &row, kept)?;
        let mut phase = project_phase(&PhaseInputs {
            task_state: row.state,
            return_state,
            checks: &tx.checks_of(task)?,
            entered_ci_seq: round.and_then(|r| u64::try_from(r).ok()),
            live_status: live.as_ref(),
            publish_blockers: blockers.as_deref(),
        });
        if let (PhaseView::Ci { checks, .. }, Some(round)) = (&mut phase.phase, round) {
            for (check, url) in checks.iter_mut().zip(ci_check_urls(tx, task, round)?) {
                check.url = url;
            }
        }
        let basis = publish_basis(tx, task)?;
        let can_give_up = match may_give_up(tx, &row) {
            Ok(()) => true,
            Err(TaskError::Transition(_) | TaskError::OperationUnreconciled) => false,
            Err(e) => return Err(e),
        };
        let open = |state| {
            matches!(
                state,
                OperationState::Recorded | OperationState::Started | OperationState::OutcomeUnknown
            )
        };
        Ok(PrCiStatusView {
            phase,
            pull_request: basis.pr_url.and_then(|url| {
                let (_, number) = parse_recorded(&url)?;
                Some(RecordedPr { number, url })
            }),
            pushed_sha: basis.push.map(|(_, sha)| sha),
            open_operations: tx
                .operations_of(task)?
                .into_iter()
                .filter(|o| open(o.state))
                .map(|o| OpenOperation {
                    operation_id: o.id,
                    kind: o.kind,
                    state: o.state,
                })
                .collect(),
            can_give_up,
            ci_watch,
        })
    }
}
