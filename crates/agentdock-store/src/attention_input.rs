//! `Store::attention_input` (P8-1b): the facts of `agentdock_core::attention` read back from the
//! projections, so the inbox after a restart is the inbox before it. Items are derived by the
//! caller (`derive_attention`), never stored here.

use agentdock_core::attention::{
    ApprovalFact, AttentionInput, CheckFact, LastStop, OperationFact, SessionFact, TaskFact,
};
use agentdock_core::payload::common::AcpStopReason;
use agentdock_core::{ApprovalId, OperationId, SessionId, TaskId};
use rusqlite::types::Type;
use rusqlite::{Row, Transaction};

use crate::error::busy_or;
use crate::projector::wire;
use crate::{Result, Store, Tx};

/// `sessions.last_stop` value for [`LastStop::OutputLimited`] (validate_fixtures.py
/// `session_state_changed`).
const OUTPUT_LIMITED: &str = "output_limited";

fn bad<E: std::error::Error + Send + Sync + 'static>(col: usize, e: E) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(col, Type::Text, Box::new(e))
}

fn seq(row: &Row<'_>, col: usize) -> rusqlite::Result<u64> {
    let v: i64 = row.get(col)?;
    u64::try_from(v)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(col, Type::Integer, Box::new(e)))
}

fn text<T: serde::de::DeserializeOwned>(row: &Row<'_>, col: usize) -> rusqlite::Result<T> {
    wire(&row.get::<_, String>(col)?).map_err(|e| bad(col, e))
}

fn opt_text<T: serde::de::DeserializeOwned>(
    row: &Row<'_>,
    col: usize,
) -> rusqlite::Result<Option<T>> {
    row.get::<_, Option<String>>(col)?
        .map(|s| wire(&s).map_err(|e| bad(col, e)))
        .transpose()
}

fn task_id(row: &Row<'_>, col: usize) -> rusqlite::Result<TaskId> {
    TaskId::parse(&row.get::<_, String>(col)?).map_err(|e| bad(col, e))
}

fn session_id(row: &Row<'_>, col: usize) -> rusqlite::Result<Option<SessionId>> {
    row.get::<_, Option<String>>(col)?
        .map(|s| SessionId::parse(&s).map_err(|e| bad(col, e)))
        .transpose()
}

fn last_stop(row: &Row<'_>, col: usize) -> rusqlite::Result<Option<LastStop>> {
    match row.get::<_, Option<String>>(col)? {
        None => Ok(None),
        Some(s) if s == OUTPUT_LIMITED => Ok(Some(LastStop::OutputLimited)),
        Some(s) => wire::<AcpStopReason>(&s)
            .map(|r| Some(LastStop::Reason(r)))
            .map_err(|e| bad(col, e)),
    }
}

fn collect<T>(
    tx: &Transaction<'_>,
    sql: &str,
    f: impl FnMut(&Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Vec<T>> {
    let mut stmt = tx.prepare(sql)?;
    let rows = stmt.query_map([], f)?;
    rows.collect()
}

fn read(tx: &Transaction<'_>) -> rusqlite::Result<AttentionInput> {
    let tasks = collect(
        tx,
        "SELECT task_id, state, interruption_json, entered_seq, ack_seq, last_seq \
         FROM tasks ORDER BY rowid",
        |r| {
            Ok(TaskFact {
                id: task_id(r, 0)?,
                state: text(r, 1)?,
                interruption: r
                    .get::<_, Option<String>>(2)?
                    .map(|s| serde_json::from_str(&s).map_err(|e| bad(2, e)))
                    .transpose()?,
                entered_seq: seq(r, 3)?,
                ack_seq: seq(r, 4)?,
                last_seq: seq(r, 5)?,
            })
        },
    )?;
    let sessions = collect(
        tx,
        "SELECT session_id, task_id, state, role, parent_session_id, archived, last_stop, \
         outcome, COALESCE(closed_seq, 0), ack_seq, last_seq FROM sessions ORDER BY rowid",
        |r| {
            Ok(SessionFact {
                id: SessionId::parse(&r.get::<_, String>(0)?).map_err(|e| bad(0, e))?,
                task_id: task_id(r, 1)?,
                state: text(r, 2)?,
                role: text(r, 3)?,
                parent: session_id(r, 4)?,
                archived: r.get(5)?,
                last_stop: last_stop(r, 6)?,
                outcome: opt_text(r, 7)?,
                closed_seq: seq(r, 8)?,
                ack_seq: seq(r, 9)?,
                last_seq: seq(r, 10)?,
            })
        },
    )?;
    let approvals = collect(
        tx,
        "SELECT approval_id, task_id, session_id, state = 'pending', requested_seq \
         FROM approvals ORDER BY requested_seq",
        |r| {
            Ok(ApprovalFact {
                id: ApprovalId::parse(&r.get::<_, String>(0)?).map_err(|e| bad(0, e))?,
                task_id: task_id(r, 1)?,
                session_id: session_id(r, 2)?,
                pending: r.get(3)?,
                seq: seq(r, 4)?,
            })
        },
    )?;
    // The sort key of an `outcome_unknown` operation is the event that made it so; the other
    // states are not listed, so their recording seq is enough. The subquery does not filter on
    // `authority_id`: the store holds a single authority (`Tx::append` rejects any other,
    // src/append.rs), so `seq` values are comparable; a multi-authority store must bound it.
    let operations = collect(
        tx,
        "SELECT o.operation_id, o.task_id, o.state, COALESCE((SELECT MAX(e.seq) FROM events e \
           WHERE e.task_id = o.task_id AND e.type = 'operation.outcome_unknown' \
           AND json_extract(e.envelope_json, '$.payload.operation_id') = o.operation_id), \
           o.recorded_seq, 0) \
         FROM operations o ORDER BY o.recorded_seq",
        |r| {
            Ok(OperationFact {
                id: OperationId::parse(&r.get::<_, String>(0)?).map_err(|e| bad(0, e))?,
                task_id: task_id(r, 1)?,
                state: text(r, 2)?,
                seq: seq(r, 3)?,
            })
        },
    )?;
    let checks = collect(
        tx,
        "SELECT task_id, state = 'running' FROM checks ORDER BY started_seq",
        |r| {
            Ok(CheckFact {
                task_id: task_id(r, 0)?,
                running: r.get(1)?,
            })
        },
    )?;
    Ok(AttentionInput {
        tasks,
        sessions,
        approvals,
        operations,
        checks,
    })
}

impl Tx<'_> {
    /// [`Store::attention_input`] as seen by this transaction.
    pub fn attention_input(&self) -> Result<AttentionInput> {
        Ok(read(self.sql())?)
    }
}

impl Store {
    /// The facts of every task, session, approval, operation and check, read in one transaction
    /// so the list never mixes two states of the store (P8-1 §11). Pass the result to
    /// `agentdock_core::attention::derive_attention`.
    pub fn attention_input(&self) -> Result<AttentionInput> {
        let mut guard = self.lock();
        let tx = guard.conn.transaction().map_err(busy_or)?;
        let input = read(&tx)?;
        // Read only: ending the transaction either way leaves the database unchanged.
        tx.commit().map_err(busy_or)?;
        Ok(input)
    }
}
