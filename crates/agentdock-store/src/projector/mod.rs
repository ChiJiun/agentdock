//! `ContractProjector` (P2-5a, issues #7 / #3): the default [`Projector`] of [`Store`].
//!
//! Inside the append transaction it routes every event to its task / session, checks
//! `task.state_changed` and `session.state_changed` (and both creations) against the P2-3
//! transition table with facts read through the same transaction, and updates the
//! `tasks` / `sessions` / `approvals` / `operations` / `checks` projections. Any refusal rolls the
//! whole transaction back. No state is cached in memory: concurrent writers see each other's
//! committed projections because every read goes through `tx`.
//!
//! Before each projection update `lifecycle` applies the approval / operation / check lifecycle,
//! actor and archive rules (P2-5b); after it `recovery_rules` checks the crash-recovery bracket
//! (P2-6). Not here yet: the "waiting for the user" rules outside the bracket, which need derived
//! attention (P8-1), and task deletion (no packet yet). `projects` is filled by the `project.*`
//! events (P2-9a); only the user writes them.

mod apply;
mod facts;
mod lifecycle;
mod recovery_rules;

pub(crate) use recovery_rules::{bracket, Bracket};

use agentdock_core::payload::common::{Failure, Interruption};
use agentdock_core::payload::operation::OperationTarget;
use agentdock_core::payload::task::AcceptanceChecklist;
use agentdock_core::payload::SessionConfigReportedPayload;
use agentdock_core::transitions::{try_table, TransitionTable};
use agentdock_core::{
    AdapterId, ApprovalId, ApprovalReturnState, ApprovalScope, ApprovalSource, ApprovalState,
    CheckId, CheckOrigin, CheckState, EventBody, EventEnvelope, OperationId, OperationKind,
    OperationState, PolicyClass, ProjectId, SessionId, SessionRole, SessionState, Sha256Hex,
    TaskId, TaskState, Timestamp,
};
use rusqlite::types::Type;
use rusqlite::OptionalExtension;
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::{Projector, Result, Store, Tx};

/// Checks transitions and maintains the projections (see the module docs).
pub struct ContractProjector {
    table: &'static TransitionTable,
}

impl ContractProjector {
    /// Fails closed: without a loadable `transitions.json` the store must not start.
    pub fn new() -> std::result::Result<Self, String> {
        let table = try_table().map_err(|e| e.to_string())?;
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
        apply::apply(self.table, tx, event, body)
            .and_then(|()| recovery_rules::apply(tx, event, body))
            .map_err(|Reject(msg)| msg)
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
    /// `tasks.acceptance_json`: the checklist of the latest `task.acceptance_recorded` (P6-3).
    pub acceptance: Option<AcceptanceChecklist>,
    /// Why the task entered `failed` (`tasks.failure_json`); `None` once a retry leaves it.
    pub failure: Option<Failure>,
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
    /// Payload of the session's latest `session.config_reported` (P3-10b); `None` before one.
    pub config_snapshot: Option<SessionConfigReportedPayload>,
    /// Number of `approval.requested{source: acp_permission}` of the session (P3-10b).
    pub permission_requests_received: u64,
}

/// What `session_config` (P3-10b) reads for one session.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionConfigRow {
    /// Payload of the latest `session.config_reported`; `None` before the session was ready.
    pub snapshot: Option<SessionConfigReportedPayload>,
    pub permission_requests_received: u64,
    /// `session.tool_call` events of the session whose `kind` is `edit`, `delete` or `move`.
    pub edit_tool_calls: u64,
}

impl SessionConfigRow {
    /// AgentDock set a permission mode and the agent's latest reported mode is another one.
    pub fn mode_drifted(&self) -> bool {
        let Some(s) = &self.snapshot else {
            return false;
        };
        match (&s.requested_permission_mode, &s.permission_mode.value) {
            (Some(requested), Some(reported)) => requested != reported,
            _ => false,
        }
    }

    /// The session edited, deleted or moved files and never asked for permission: only a hint
    /// that the agent may run in its own auto / bypass mode, never proof of it.
    pub fn edits_without_permission(&self) -> bool {
        self.edit_tool_calls > 0 && self.permission_requests_received == 0
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalRow {
    pub id: ApprovalId,
    pub task_id: TaskId,
    pub session_id: Option<SessionId>,
    pub source: ApprovalSource,
    pub operation_kind: String,
    pub classified_kind: Option<PolicyClass>,
    pub fingerprint: Sha256Hex,
    pub state: ApprovalState,
    pub scope: ApprovalScope,
    pub return_state: Option<ApprovalReturnState>,
    pub expires_at: Option<Timestamp>,
    /// An operation started with this grant (checkpoint-and-replay.md Rule 4).
    pub consumed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct OperationRow {
    pub id: OperationId,
    pub task_id: TaskId,
    pub kind: OperationKind,
    pub idempotency_key: Sha256Hex,
    pub state: OperationState,
    pub approval_id: ApprovalId,
    pub target: OperationTarget,
    pub supersedes: Option<OperationId>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CheckRow {
    pub id: CheckId,
    pub task_id: TaskId,
    pub name: String,
    pub origin: CheckOrigin,
    pub state: CheckState,
    pub exit_code: Option<i64>,
    pub started_seq: u64,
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
     interruption_json, awaiting_approval_id, awaiting_return_state, last_seq, acceptance_json, \
     failure_json";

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
        acceptance: opt(10, row.get(10)?, |s| Ok(serde_json::from_str(s)?))?,
        failure: opt(11, row.get(11)?, |s| Ok(serde_json::from_str(s)?))?,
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
        config_snapshot: opt(8, row.get(8)?, |s| Ok(serde_json::from_str(s)?))?,
        permission_requests_received: seq(9, row.get(9)?)?,
    })
}

fn enum_col<T: DeserializeOwned>(row: &rusqlite::Row<'_>, col: usize) -> rusqlite::Result<T> {
    wire(&row.get::<_, String>(col)?).map_err(|e| bad(col, e))
}

const APPROVAL_COLUMNS: &str = "approval_id, task_id, session_id, source, operation_kind, \
     classified_kind, operation_fingerprint, state, scope, return_state, expires_at, consumed";

fn approval_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ApprovalRow> {
    Ok(ApprovalRow {
        id: ApprovalId::parse(&row.get::<_, String>(0)?).map_err(|e| bad(0, e))?,
        task_id: TaskId::parse(&row.get::<_, String>(1)?).map_err(|e| bad(1, e))?,
        session_id: opt(2, row.get(2)?, |s| Ok(SessionId::parse(s)?))?,
        source: enum_col(row, 3)?,
        operation_kind: row.get(4)?,
        classified_kind: opt(5, row.get(5)?, |s| Ok(wire::<PolicyClass>(s)?))?,
        fingerprint: Sha256Hex::parse(&row.get::<_, String>(6)?).map_err(|e| bad(6, e))?,
        state: enum_col(row, 7)?,
        scope: enum_col(row, 8)?,
        return_state: opt(9, row.get(9)?, |s| Ok(wire::<ApprovalReturnState>(s)?))?,
        expires_at: opt(10, row.get(10)?, |s| Ok(Timestamp::parse(s)?))?,
        consumed: row.get(11)?,
    })
}

fn operation_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<OperationRow> {
    Ok(OperationRow {
        id: OperationId::parse(&row.get::<_, String>(0)?).map_err(|e| bad(0, e))?,
        task_id: TaskId::parse(&row.get::<_, String>(1)?).map_err(|e| bad(1, e))?,
        kind: enum_col(row, 2)?,
        idempotency_key: Sha256Hex::parse(&row.get::<_, String>(3)?).map_err(|e| bad(3, e))?,
        state: enum_col(row, 4)?,
        approval_id: ApprovalId::parse(&row.get::<_, String>(5)?).map_err(|e| bad(5, e))?,
        target: serde_json::from_str(&row.get::<_, String>(6)?).map_err(|e| bad(6, e))?,
        supersedes: opt(7, row.get(7)?, |s| Ok(OperationId::parse(s)?))?,
    })
}

fn check_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CheckRow> {
    Ok(CheckRow {
        id: CheckId::parse(&row.get::<_, String>(0)?).map_err(|e| bad(0, e))?,
        task_id: TaskId::parse(&row.get::<_, String>(1)?).map_err(|e| bad(1, e))?,
        name: row.get(2)?,
        origin: enum_col(row, 3)?,
        state: enum_col(row, 4)?,
        exit_code: row.get(5)?,
        started_seq: seq(6, row.get(6)?)?,
    })
}

/// The task's operations, in recording order.
fn operations_of(conn: &rusqlite::Connection, task: &TaskId) -> Result<Vec<OperationRow>> {
    let mut stmt = conn.prepare(
        "SELECT operation_id, task_id, kind, idempotency_key, state, approval_id, target_json, \
         supersedes_operation_id FROM operations WHERE task_id = ?1 ORDER BY recorded_seq",
    )?;
    let rows = stmt.query_map([task.as_str()], operation_row)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// The task's checks, in start order.
fn checks_of(conn: &rusqlite::Connection, task: &TaskId) -> Result<Vec<CheckRow>> {
    let mut stmt = conn.prepare(
        "SELECT check_id, task_id, name, origin, state, exit_code, started_seq FROM checks \
         WHERE task_id = ?1 ORDER BY started_seq",
    )?;
    let rows = stmt.query_map([task.as_str()], check_row)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

impl Tx<'_> {
    /// [`Store::task`] inside the caller's transaction: sees the events appended in it so far.
    pub fn task(&self, id: &TaskId) -> Result<Option<TaskRow>> {
        let mut stmt = self.sql().prepare(&format!(
            "SELECT {TASK_COLUMNS} FROM tasks WHERE task_id = ?1"
        ))?;
        let mut rows = stmt.query_map([id.as_str()], task_row)?;
        Ok(rows.next().transpose()?)
    }

    /// [`Store::operations_of`] as seen by this transaction.
    pub fn operations_of(&self, task: &TaskId) -> Result<Vec<OperationRow>> {
        operations_of(self.sql(), task)
    }

    /// [`Store::checks_of`] as seen by this transaction.
    pub fn checks_of(&self, task: &TaskId) -> Result<Vec<CheckRow>> {
        checks_of(self.sql(), task)
    }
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
             last_seq, config_snapshot_json, permission_requests_received FROM sessions \
             WHERE task_id = ?1 ORDER BY rowid",
        )?;
        let rows = stmt.query_map([task.as_str()], session_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// `adapter_id` of the task's `task.created` (#179), read through the `events_task` index.
    /// `Ok(None)`: no `task.created`, or one written before the field existed. A `task.created`
    /// that does not decode is an error, never "absent" (the message carries no payload); so is
    /// `"adapter_id": null`, which serde would read as absent but the schema does not allow.
    pub fn task_created_adapter(&self, task: &TaskId) -> Result<Option<AdapterId>> {
        let guard = self.lock();
        let json: Option<String> = guard
            .conn
            .query_row(
                "SELECT envelope_json FROM events WHERE task_id = ?1 AND type = 'task.created' \
                 ORDER BY seq LIMIT 1",
                [task.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        let Some(json) = json else {
            return Ok(None);
        };
        let undecodable = |what: &str| {
            rusqlite::Error::FromSqlConversionFailure(
                0,
                Type::Text,
                format!("task.created of {} does not decode: {what}", task.as_str()).into(),
            )
        };
        let envelope: EventEnvelope =
            serde_json::from_str(&json).map_err(|_| undecodable("envelope"))?;
        if envelope
            .payload
            .get("adapter_id")
            .is_some_and(serde_json::Value::is_null)
        {
            return Err(undecodable("payload").into());
        }
        match envelope.body().map_err(|_| undecodable("payload"))? {
            EventBody::TaskCreated(created) => Ok(created.adapter_id),
            _ => Err(undecodable("type").into()),
        }
    }

    /// P3-10b: the session's latest config snapshot, its permission request count and its
    /// edit / delete / move tool calls (read from the events; both reads under the one store lock,
    /// so no append runs between them). `None` for an unknown session.
    pub fn session_config(&self, session: &SessionId) -> Result<Option<SessionConfigRow>> {
        let guard = self.lock();
        let conn = &guard.conn;
        let row = conn
            .query_row(
                "SELECT config_snapshot_json, permission_requests_received FROM sessions \
                 WHERE session_id = ?1",
                [session.as_str()],
                |row| {
                    Ok((
                        opt(0, row.get(0)?, |s| Ok(serde_json::from_str(s)?))?,
                        seq(1, row.get(1)?)?,
                    ))
                },
            )
            .optional()?;
        let Some((snapshot, permission_requests_received)) = row else {
            return Ok(None);
        };
        let edits: i64 = conn.query_row(
            "SELECT COUNT(*) FROM events WHERE session_id = ?1 AND type = 'session.tool_call' \
             AND json_extract(envelope_json, '$.payload.kind') IN ('edit', 'delete', 'move')",
            [session.as_str()],
            |row| row.get(0),
        )?;
        Ok(Some(SessionConfigRow {
            snapshot,
            permission_requests_received,
            edit_tool_calls: seq(0, edits)?,
        }))
    }

    /// The task's approvals, in request order.
    pub fn approvals_of(&self, task: &TaskId) -> Result<Vec<ApprovalRow>> {
        let guard = self.lock();
        let mut stmt = guard.conn.prepare(&format!(
            "SELECT {APPROVAL_COLUMNS} FROM approvals WHERE task_id = ?1 ORDER BY requested_seq"
        ))?;
        let rows = stmt.query_map([task.as_str()], approval_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// The task's operations, in recording order.
    pub fn operations_of(&self, task: &TaskId) -> Result<Vec<OperationRow>> {
        operations_of(&self.lock().conn, task)
    }

    /// The task's checks, in start order.
    pub fn checks_of(&self, task: &TaskId) -> Result<Vec<CheckRow>> {
        checks_of(&self.lock().conn, task)
    }
}
