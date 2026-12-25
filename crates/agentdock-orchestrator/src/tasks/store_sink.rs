//! The production [`EventAppendSink`] of a task's CI checks (P8-4), and what the store already
//! holds of the task's current stay in `ci`.
//!
//! The store accepts `check.started` in any task state, so a CI read that ends after the task
//! left `ci` would still be recorded. [`StoreSink`] refuses it in the transaction that appends.

use std::collections::BTreeMap;
use std::sync::Arc;

use agentdock_core::{ApprovalReturnState, CheckId, EventBody, EventEnvelope, TaskId, TaskState};
use agentdock_store::{Error as StoreError, NewEvent, Store, Tx};

use super::ci_phase::KnownCheck;
use super::event_append::EventAppendSink;

/// The task's current stay in `ci`: the `seq` that entered it. `None`: the task is not in `ci`.
pub fn ci_round(tx: &Tx<'_>, task: &TaskId) -> agentdock_store::Result<Option<i64>> {
    match tx.task(task)? {
        Some(row) if row.state == TaskState::Ci => entered_ci_seq(tx, task),
        _ => Ok(None),
    }
}

fn entered_ci_seq(tx: &Tx<'_>, task: &TaskId) -> agentdock_store::Result<Option<i64>> {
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
        "SELECT name, check_id, state != 'running' FROM checks \
         WHERE task_id = ?1 AND origin = 'ci' AND started_seq > ?2 ORDER BY started_seq",
    )?;
    let mut rows = stmt.query((task.as_str(), round))?;
    let mut known = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(1)?;
        let check_id = CheckId::parse(&id).map_err(|e| StoreError::Rejected(e.to_string()))?;
        let finished = row.get(2)?;
        known.insert(row.get(0)?, KnownCheck { check_id, finished });
    }
    Ok(known)
}

enum Stay {
    Current,
    /// An approval inside `ci` (T40): the same stay goes on once it is resolved (T19).
    Detour,
    Over,
}

/// Appends a batch of the task's CI check events, all or none, only while the task is in the stay
/// in `ci` that began at `round`. Blocking, like [`Store::transact`].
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

    fn stay(&self, tx: &Tx<'_>) -> agentdock_store::Result<Stay> {
        let Some(row) = tx.task(&self.task)? else {
            return Ok(Stay::Over);
        };
        if entered_ci_seq(tx, &self.task)? != Some(self.round) {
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
            match self.stay(tx)? {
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
