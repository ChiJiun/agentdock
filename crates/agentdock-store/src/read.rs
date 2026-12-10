//! Cursor reads: `(authority_id, seq)` is the only read position (events.md "Cursor").

use agentdock_core::{
    AdapterId, AuthorityId, EventEnvelope, SessionId, SessionOutcome, SessionRole, SessionState,
    TaskId, Timestamp,
};
use rusqlite::types::Type;
use rusqlite::{params, Connection, OptionalExtension, Row};

use crate::error::Result;
use crate::projector::wire;
use crate::Store;

/// One session of a task as the `sessions` projection holds it (P8-6a `task_sessions`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSessionRow {
    pub session_id: SessionId,
    pub role: SessionRole,
    pub state: SessionState,
    pub adapter_id: AdapterId,
    pub launch_seq: u64,
    pub supersedes_session_id: Option<SessionId>,
    pub outcome: Option<SessionOutcome>,
}

impl Store {
    /// Events of `authority` with `seq > after_seq`, in `seq` order, at most `limit`.
    pub fn events_after(
        &self,
        authority: &AuthorityId,
        after_seq: u64,
        limit: usize,
    ) -> Result<Vec<EventEnvelope>> {
        let guard = self.lock();
        let mut stmt = guard.conn.prepare(
            "SELECT envelope_json FROM events WHERE authority_id = ?1 AND seq > ?2 \
             ORDER BY seq LIMIT ?3",
        )?;
        let after = i64::try_from(after_seq).unwrap_or(i64::MAX);
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = stmt.query_map(params![authority.as_str(), after, limit], |row| {
            let json: String = row.get(0)?;
            serde_json::from_str::<EventEnvelope>(&json)
                .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(e)))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// The task's sessions from the `sessions` projection, in creation order: `rowid` follows the
    /// `seq` of `session.created`, while a reattach rewrites `launch_seq`.
    pub fn task_sessions(&self, task: &TaskId) -> Result<Vec<TaskSessionRow>> {
        let guard = self.lock();
        let mut stmt = guard.conn.prepare(
            "SELECT session_id, role, state, adapter_id, launch_seq, supersedes_session_id, \
             outcome FROM sessions WHERE task_id = ?1 ORDER BY rowid",
        )?;
        let rows = stmt.query_map([task.as_str()], task_session_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Last committed `seq` of `authority` (0 when it has no events).
    pub fn head_seq(&self, authority: &AuthorityId) -> Result<u64> {
        Ok(head_seq(&self.lock().conn, authority)?)
    }
}

fn text_error<E: std::error::Error + Send + Sync + 'static>(col: usize, e: E) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(col, Type::Text, Box::new(e))
}

fn task_session_row(row: &Row<'_>) -> rusqlite::Result<TaskSessionRow> {
    let id = |col: usize, s: String| SessionId::parse(&s).map_err(|e| text_error(col, e));
    let launch_seq: i64 = row.get(4)?;
    Ok(TaskSessionRow {
        session_id: id(0, row.get(0)?)?,
        role: enum_at(1, row.get(1)?)?,
        state: enum_at(2, row.get(2)?)?,
        adapter_id: AdapterId::parse(&row.get::<_, String>(3)?).map_err(|e| text_error(3, e))?,
        launch_seq: u64::try_from(launch_seq).map_err(|e| text_error(4, e))?,
        supersedes_session_id: row
            .get::<_, Option<String>>(5)?
            .map(|s| id(5, s))
            .transpose()?,
        outcome: row
            .get::<_, Option<String>>(6)?
            .map(|s| enum_at(6, s))
            .transpose()?,
    })
}

fn enum_at<T: serde::de::DeserializeOwned>(col: usize, s: String) -> rusqlite::Result<T> {
    wire(&s).map_err(|e| text_error(col, e))
}

pub(crate) fn head_seq(conn: &Connection, authority: &AuthorityId) -> rusqlite::Result<u64> {
    let head: i64 = conn.query_row(
        "SELECT COALESCE(MAX(seq), 0) FROM events WHERE authority_id = ?1",
        [authority.as_str()],
        |row| row.get(0),
    )?;
    u64::try_from(head)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, Type::Integer, Box::new(e)))
}

/// `recorded_at` of the authority's last event; non-decreasing by `seq`, so this is the maximum.
pub(crate) fn last_recorded_at(
    conn: &Connection,
    authority: &AuthorityId,
) -> rusqlite::Result<Option<Timestamp>> {
    let text: Option<String> = conn
        .query_row(
            "SELECT recorded_at FROM events WHERE authority_id = ?1 ORDER BY seq DESC LIMIT 1",
            [authority.as_str()],
            |row| row.get(0),
        )
        .optional()?;
    text.map(|t| {
        Timestamp::parse(&t)
            .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(e)))
    })
    .transpose()
}
