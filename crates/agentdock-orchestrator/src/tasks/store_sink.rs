//! The production [`EventAppendSink`] of a task's CI checks (P8-4), and what the store already
//! holds of the task's current stay in `ci`.
//!
//! The store accepts `check.started` in any task state, so a CI read that ends after the task
//! left `ci` would still be recorded. [`StoreSink`] refuses it in the transaction that appends.
//!
//! **One poll at a time.** The sink does not look for a check the store already has: two polls that
//! both compared GitHub with the store before either of them appended would record every new check
//! twice, and the runs nobody tracks would stay `running`. The lock of `CiWatch::flow`
//! (`ci_watcher.rs`), held from the read of GitHub until the append is done, is what rules
//! that out; there is one watch per stay in `ci`, and nothing else may use the sink.

use std::collections::BTreeMap;
use std::sync::Arc;

use agentdock_core::payload::check::CheckFinishState;
use agentdock_core::payload::CheckFinishedPayload;
use agentdock_core::{
    ActorKind, ApprovalReturnState, CheckId, EventBody, EventEnvelope, TaskId, TaskState,
};
use agentdock_store::{Error as StoreError, NewEvent, Store, Tx};

use super::append_task_event;
use super::ci_phase::KnownCheck;
use super::event_append::EventAppendSink;

/// The task's current stay in `ci`: the `seq` that entered it. `None`: the task is not in `ci`.
pub fn ci_round(tx: &Tx<'_>, task: &TaskId) -> agentdock_store::Result<Option<i64>> {
    match tx.task(task)? {
        Some(row) if row.state == TaskState::Ci => entered_ci_seq(tx, task),
        _ => Ok(None),
    }
}

pub(super) fn entered_ci_seq(tx: &Tx<'_>, task: &TaskId) -> agentdock_store::Result<Option<i64>> {
    Ok(tx.sql().query_row(
        "SELECT entered_ci_seq FROM tasks WHERE task_id = ?1",
        [task.as_str()],
        |row| row.get(0),
    )?)
}

/// The CI checks started since `round`, by label (the recorded name): the latest run of each.
pub fn known_ci_checks(
    tx: &Tx<'_>,
    task: &TaskId,
    round: i64,
) -> agentdock_store::Result<BTreeMap<String, KnownCheck>> {
    let mut stmt = tx.sql().prepare(
        "SELECT name, check_id, state != 'running', state = 'failed' FROM checks \
         WHERE task_id = ?1 AND origin = 'ci' AND started_seq > ?2 ORDER BY started_seq",
    )?;
    let mut rows = stmt.query((task.as_str(), round))?;
    let mut known = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(1)?;
        let check_id = CheckId::parse(&id).map_err(|e| StoreError::Rejected(e.to_string()))?;
        let check = KnownCheck {
            check_id,
            finished: row.get(2)?,
            failed: row.get(3)?,
        };
        known.insert(row.get(0)?, check);
    }
    Ok(known)
}

/// Ends the CI checks still recorded as running, in the transaction with which the task leaves
/// `ci`. Nobody reads them afterwards, and one that ran for good would count as progress in every
/// later phase (`derive_attention`): the user would never be asked for a decision. As `cancelled`,
/// because only recovery may write `outcome_unknown`.
pub(super) fn end_ci_checks(
    tx: &mut Tx<'_>,
    store: &Store,
    task: &TaskId,
) -> agentdock_store::Result<()> {
    let Some(row) = tx.task(task)? else {
        return Ok(());
    };
    let running: Vec<String> = tx
        .sql()
        .prepare(
            "SELECT check_id FROM checks WHERE task_id = ?1 AND origin = 'ci' \
             AND state = 'running' ORDER BY started_seq",
        )?
        .query_map([task.as_str()], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for id in running {
        let body = EventBody::CheckFinished(CheckFinishedPayload {
            check_id: CheckId::parse(&id).map_err(|e| StoreError::Rejected(e.to_string()))?,
            state: CheckFinishState::Cancelled,
            exit_code: None,
            duration_ms: None,
            artifact: None,
        });
        let ids = (&row.project_id, task);
        append_task_event(tx, store, ids, ActorKind::Orchestrator, None, body)?;
    }
    Ok(())
}

pub(super) enum Stay {
    Current,
    /// An approval inside `ci` (T40): the same stay goes on once it is resolved (T19).
    Detour,
    Over,
}

/// Whether the stay in `ci` that began at `round` goes on. Once it is over it stays over: every way
/// into `ci` writes a greater `entered_ci_seq`.
pub(super) fn stay(tx: &Tx<'_>, task: &TaskId, round: i64) -> agentdock_store::Result<Stay> {
    let Some(row) = tx.task(task)? else {
        return Ok(Stay::Over);
    };
    if entered_ci_seq(tx, task)? != Some(round) {
        return Ok(Stay::Over);
    }
    // T38 leaves `entered_ci_seq` as it is, so the state decides too; and an approval of the
    // repair turn returns to `running`, not to `ci`.
    Ok(match (row.state, row.awaiting) {
        (TaskState::Ci, _) => Stay::Current,
        (TaskState::AwaitingApproval, Some((_, ApprovalReturnState::Ci))) => Stay::Detour,
        _ => Stay::Over,
    })
}

/// Appends a batch of the task's CI check events, all or none, only while the task is in the stay
/// in `ci` that began at `round`. Does not deduplicate: only the holder of the watch's flow lock
/// may use it (module docs). Blocking, like [`Store::transact`].
pub struct StoreSink {
    store: Arc<Store>,
    task: TaskId,
    round: i64,
    left_round: bool,
}

impl StoreSink {
    pub fn new(store: Arc<Store>, task: TaskId, round: i64) -> Self {
        Self {
            store,
            task,
            round,
            left_round: false,
        }
    }

    /// The last batch was refused because this stay in `ci` is over: no later one can succeed.
    /// `false` after any other refusal.
    pub fn left_round(&self) -> bool {
        self.left_round
    }
}

impl EventAppendSink for StoreSink {
    fn append_batch(&mut self, events: Vec<NewEvent>) -> Result<Vec<EventEnvelope>, String> {
        self.left_round = false;
        let mine = |e: &NewEvent| {
            e.envelope.task_id.as_ref() == Some(&self.task)
                && matches!(
                    e.envelope.body(),
                    Ok(EventBody::CheckStarted(_) | EventBody::CheckFinished(_))
                )
        };
        if !events.iter().all(mine) {
            return Err("only check events of the task are written here".to_owned());
        }
        let mut left = false;
        let appended = self.store.transact(|tx| {
            match stay(tx, &self.task, self.round)? {
                Stay::Current => {}
                Stay::Detour => {
                    return Err(StoreError::Rejected("the task awaits an approval".into()));
                }
                Stay::Over => {
                    left = true;
                    return Err(StoreError::Rejected("this stay in ci is over".into()));
                }
            }
            events.into_iter().map(|e| tx.append(e)).collect()
        });
        self.left_round = left;
        appended.map_err(|e| e.to_string())
    }
}
