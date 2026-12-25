//! The project registry read model (P2-9a). Rows are written only by the projector from
//! `project.registered` / `project.removed` / `project.policy_tier_changed`; a removed project
//! keeps its row (`removed_at` set). `policy_tier` NULL (a row from before migration 6, or a
//! project registered without a tier) reads as [`PolicyTier::Tier2`].

use agentdock_core::payload::project::PolicyTier;
use agentdock_core::{ProjectId, TaskId, Timestamp};
use rusqlite::types::Type;
use rusqlite::{Connection, OptionalExtension};

use crate::{Result, Store, Tx};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRow {
    pub project_id: ProjectId,
    pub name: String,
    pub local_path: String,
    pub remote_origin: Option<String>,
    pub environment_id: String,
    pub default_branch: Option<String>,
    /// NULL in the database reads as `Tier2`.
    pub policy_tier: PolicyTier,
    pub created_at: Timestamp,
    pub removed_at: Option<Timestamp>,
}

const PROJECT_COLUMNS: &str = "project_id, name, local_path, remote_origin, environment_id, \
     default_branch, policy_tier, created_at, removed_at";

fn bad<E: std::error::Error + Send + Sync + 'static>(col: usize, e: E) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(col, Type::Integer, Box::new(e))
}

/// A `policy_tier` column value: NULL → `Tier2`; a value outside 0..=4 does not decode.
pub(crate) fn tier_column(col: usize, v: Option<i64>) -> rusqlite::Result<PolicyTier> {
    match v {
        None => Ok(PolicyTier::default()),
        Some(n) => {
            let n = u8::try_from(n).map_err(|e| bad(col, e))?;
            PolicyTier::try_from(n).map_err(|e| bad(col, e))
        }
    }
}

fn project_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProjectRow> {
    let ts = |col: usize, s: String| Timestamp::parse(&s).map_err(|e| bad(col, e));
    Ok(ProjectRow {
        project_id: ProjectId::parse(&row.get::<_, String>(0)?).map_err(|e| bad(0, e))?,
        name: row.get(1)?,
        local_path: row.get(2)?,
        remote_origin: row.get(3)?,
        environment_id: row.get(4)?,
        default_branch: row.get(5)?,
        policy_tier: tier_column(6, row.get(6)?)?,
        created_at: ts(7, row.get(7)?)?,
        removed_at: row
            .get::<_, Option<String>>(8)?
            .map(|s| ts(8, s))
            .transpose()?,
    })
}

fn read_project(conn: &Connection, id: &ProjectId) -> Result<Option<ProjectRow>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {PROJECT_COLUMNS} FROM projects WHERE project_id = ?1"
    ))?;
    Ok(stmt.query_row([id.as_str()], project_row).optional()?)
}

fn read_task_tier(conn: &Connection, task: &TaskId) -> Result<PolicyTier> {
    let tier: Option<i64> = conn.query_row(
        "SELECT p.policy_tier FROM tasks t LEFT JOIN projects p \
         ON p.project_id = t.project_id WHERE t.task_id = ?1",
        [task.as_str()],
        |r| r.get(0),
    )?;
    Ok(tier_column(0, tier)?)
}

fn read_last_removed_tier(conn: &Connection, local_path: &str) -> Result<Option<PolicyTier>> {
    let tier: Option<Option<i64>> = conn
        .query_row(
            "SELECT policy_tier FROM projects WHERE local_path = ?1 \
             AND removed_at IS NOT NULL ORDER BY rowid DESC LIMIT 1",
            [local_path],
            |r| r.get(0),
        )
        .optional()?;
    Ok(tier.map(|t| tier_column(0, t)).transpose()?)
}

/// The same reads inside a write transaction: the value cannot change before the append.
impl Tx<'_> {
    /// [`Store::project`] as seen by this transaction.
    pub fn project(&self, id: &ProjectId) -> Result<Option<ProjectRow>> {
        read_project(self.sql(), id)
    }

    /// [`Store::policy_tier_for_task`] as seen by this transaction.
    pub fn policy_tier_for_task(&self, task: &TaskId) -> Result<PolicyTier> {
        read_task_tier(self.sql(), task)
    }

    /// [`Store::last_removed_tier`] as seen by this transaction.
    pub fn last_removed_tier(&self, local_path: &str) -> Result<Option<PolicyTier>> {
        read_last_removed_tier(self.sql(), local_path)
    }
}

impl Store {
    /// Live projects (`removed_at IS NULL`), ordered by name.
    pub fn projects(&self) -> Result<Vec<ProjectRow>> {
        let guard = self.lock();
        let mut stmt = guard.conn.prepare(&format!(
            "SELECT {PROJECT_COLUMNS} FROM projects WHERE removed_at IS NULL \
             ORDER BY name, project_id"
        ))?;
        let rows = stmt.query_map([], project_row)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// The project, live or removed.
    pub fn project(&self, id: &ProjectId) -> Result<Option<ProjectRow>> {
        read_project(&self.lock().conn, id)
    }

    /// The tier of the task's project: `Tier2` when the project has no row or no recorded tier.
    /// An unknown task is an error (`QueryReturnedNoRows`), never a default.
    pub fn policy_tier_for_task(&self, task: &TaskId) -> Result<PolicyTier> {
        read_task_tier(&self.lock().conn, task)
    }

    /// The tier of the most recently removed project with exactly this `local_path` (NULL →
    /// `Tier2`), if any. P2-10b uses it so that remove + register again cannot drop a tier
    /// without the lowering confirmation.
    ///
    /// `local_path` is compared byte for byte: the caller passes the same canonical form it
    /// registers (P2-9b). "Most recent" is append order, never `removed_at` (the writer's
    /// `occurred_at`, events.md orders by `seq` only): a path has at most one live project
    /// (`projects_live_path`), so its projects were registered and removed one after another, and
    /// the latest `rowid` (rows are inserted in `seq` order, also by `rebuild_projections`) is
    /// the latest removal.
    pub fn last_removed_tier(&self, local_path: &str) -> Result<Option<PolicyTier>> {
        read_last_removed_tier(&self.lock().conn, local_path)
    }
}
