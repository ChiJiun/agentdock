//! `ContractProjector` (P2-5a, issues #7 / #3): the default [`Projector`] of [`Store`].
//!
//! Inside the append transaction it routes every event to its task / session, checks
//! `task.state_changed` and `session.state_changed` (and both creations) against the P2-3
//! transition table with facts read through the same transaction, and updates the
//! `tasks` / `sessions` / `approvals` / `operations` / `checks` projections. Any refusal rolls the
//! whole transaction back. No state is cached in memory: concurrent writers see each other's
//! committed projections because every read goes through `tx`.
//!
//! Not here yet: the approval / operation / check lifecycle and actor rules (P2-5b), the recovery
//! bracket (P2-6) and task deletion (no packet yet). `projects` has no event and stays empty.

mod apply;
mod facts;

use agentdock_core::payload::common::Interruption;
use agentdock_core::transitions::{try_table, TransitionTable};
use agentdock_core::{
    AdapterId, ApprovalId, ApprovalReturnState, EventBody, EventEnvelope, ProjectId, SessionId,
    SessionRole, SessionState, TaskId, TaskState,
};
use rusqlite::types::Type;
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::{Projector, Result, Store};

/// Checks transitions and maintains the projections (see the module docs).
pub struct ContractProjector {
    table: &'static TransitionTable,
}

impl ContractProjector {
    /// Fails closed: without a loadable `transitions.json` the store must not start.
    pub fn new() -> std::result::Result<Self, String> {
        let table = try_table().map_err(|e| format!("transition table: {e}"))?;
        Ok(ContractProjector { table })
    }
}

impl Projector for ContractProjector {
    fn apply(
        &self,
        tx: &rusqlite::Transaction<'_>,
        event: &EventEnvelope,
        body: &EventBody,
    ) -> std::result::Result<(), String> {
        apply::apply(self.table, tx, event, body).map_err(|Reject(msg)| msg)
    }
}

/// Why the projector refused an event; becomes `Error::Rejected("projector: ...")`.
pub(crate) struct Reject(pub(crate) String);

impl<E: std::fmt::Display> From<E> for Reject {
    fn from(e: E) -> Self {
        Reject(e.to_string())
    }
}

/// The wire name of a contract enum (`snake_case`).
pub(crate) fn name<T: Serialize>(value: &T) -> std::result::Result<String, Reject> {
    match serde_json::to_value(value)? {
        serde_json::Value::String(s) => Ok(s),
        other => Err(Reject(format!("expected an enum name, got {other}"))),
    }
}

/// A contract enum from its wire name.
pub(crate) fn wire<T: DeserializeOwned>(s: &str) -> serde_json::Result<T> {
    serde_json::from_value(serde_json::Value::String(s.to_owned()))
}

/// Read models (also used by Tauri commands later).
#[derive(Debug, Clone, PartialEq)]
pub struct TaskRow {
    pub id: TaskId,
    pub project_id: ProjectId,
    pub state: TaskState,
    pub objective: String,
    pub branch: Option<String>,
    pub worktree_path: Option<String>,
    pub interruption: Option<Interruption>,
    pub awaiting: Option<(ApprovalId, ApprovalReturnState)>,
    pub last_seq: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SessionRow {
    pub id: SessionId,
    pub task_id: TaskId,
    pub state: SessionState,
    pub role: SessionRole,
    pub adapter_id: AdapterId,
    pub parent_session_id: Option<SessionId>,
    pub archived: bool,
    pub last_seq: u64,
}

/// A column that does not decode (written by a newer build or edited by hand).
fn bad<E: std::error::Error + Send + Sync + 'static>(col: usize, e: E) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(col, Type::Text, Box::new(e))
}

fn opt<T>(
    col: usize,
    v: Option<String>,
    f: impl FnOnce(&str) -> std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>,
) -> rusqlite::Result<Option<T>> {
    v.map(|s| f(&s).map_err(|e| rusqlite::Error::FromSqlConversionFailure(col, Type::Text, e)))
        .transpose()
}

fn seq(col: usize, v: i64) -> rusqlite::Result<u64> {
    u64::try_from(v).map_err(|e| bad(col, e))
}

const TASK_COLUMNS: &str = "task_id, project_id, state, objective, branch, worktree_path, \
     interruption_json, awaiting_approval_id, awaiting_return_state, last_seq";

fn task_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<TaskRow> {
    let awaiting_id = opt(7, row.get(7)?, |s| Ok(ApprovalId::parse(s)?))?;
    let awaiting_rs = opt(8, row.get(8)?, |s| Ok(wire::<ApprovalReturnState>(s)?))?;
    Ok(TaskRow {
        id: TaskId::parse(&row.get::<_, String>(0)?).map_err(|e| bad(0, e))?,
        project_id: ProjectId::parse(&row.get::<_, String>(1)?).map_err(|e| bad(1, e))?,
        state: wire(&row.get::<_, String>(2)?).map_err(|e| bad(2, e))?,
        objective: row.get(3)?,
        branch: row.get(4)?,
        worktree_path: row.get(5)?,
        interruption: opt(6, row.get(6)?, |s| Ok(serde_json::from_str(s)?))?,
        awaiting: awaiting_id.zip(awaiting_rs),
        last_seq: seq(9, row.get(9)?)?,
    })
}

fn session_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionRow> {
    Ok(SessionRow {
        id: SessionId::parse(&row.get::<_, String>(0)?).map_err(|e| bad(0, e))?,
        task_id: TaskId::parse(&row.get::<_, String>(1)?).map_err(|e| bad(1, e))?,
        state: wire(&row.get::<_, String>(2)?).map_err(|e| bad(2, e))?,
        role: wire(&row.get::<_, String>(3)?).map_err(|e| bad(3, e))?,
        adapter_id: AdapterId::parse(&row.get::<_, String>(4)?).map_err(|e| bad(4, e))?,
        parent_session_id: opt(5, row.get(5)?, |s| Ok(SessionId::parse(s)?))?,
        archived: row.get(6)?,
        last_seq: seq(7, row.get(7)?)?,
    })
}

impl Store {
    pub fn task(&self, id: &TaskId) -> Result<Option<TaskRow>> {
        let guard = self.lock();
        let mut stmt = guard.conn.prepare(&format!(
            "SELECT {TASK_COLUMNS} FROM tasks WHERE task_id = ?1"
        ))?;
        let mut rows = stmt.query_map([id.as_str()], task_row)?;
        Ok(rows.next().transpose()?)
    }

    /// Every task, in creation order (`rowid` follows the `seq` of `task.created`).
    pub fn tasks(&self) -> Result<Vec<TaskRow>> {
        let guard = self.lock();
        let mut stmt = guard
            .conn
            .prepare(&format!("SELECT {TASK_COLUMNS} FROM tasks ORDER BY rowid"))?;
        let rows = stmt.query_map([], task_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// The task's sessions, in creation order.
    pub fn sessions_of(&self, task: &TaskId) -> Result<Vec<SessionRow>> {
        let guard = self.lock();
        let mut stmt = guard.conn.prepare(
            "SELECT session_id, task_id, state, role, adapter_id, parent_session_id, archived, \
             last_seq FROM sessions WHERE task_id = ?1 ORDER BY rowid",
        )?;
        let rows = stmt.query_map([task.as_str()], session_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
}
