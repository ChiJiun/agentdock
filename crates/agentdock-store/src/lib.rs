//! SQLite event store (P2-4, issue #7).
//!
//! * [`Store::open`]: WAL, `synchronous=FULL`, `PRAGMA quick_check`, versioned migrations with a
//!   backup before every upgrade, and a single-host OS file lock on `<db>.lock`.
//! * [`Store::transact`] / [`Tx::append`]: one `BEGIN IMMEDIATE` transaction; `seq` is
//!   `head + 1` per authority (gap-free), `recorded_at` never decreases, and subscribers see the
//!   events only after `COMMIT` (`docs/contracts/checkpoint-and-replay.md` "Durability ordering").
//! * [`Store::subscribe`]: bounded live stream; a subscriber that falls behind gets
//!   [`StreamItem::Lagged`] and pages from [`Store::events_after`].
//! * [`ContractProjector`] (P2-5): the default projector; checks transitions and keeps the
//!   projection tables, read back through [`Store::task`], [`Store::tasks`], [`Store::sessions_of`].
//! * [`Store::recover`] (P2-6): startup crash recovery inside `system.recovery_started` …
//!   `system.recovery_completed`; the projector enforces the recovery bracket.
//! * [`ArtifactStore`] (P3-5b): content-addressed artifact files (redacted raw tool I/O).
//! * [`Store::attention_input`] (P8-1b): the facts `agentdock_core::attention::derive_attention`
//!   derives the inbox from, read in one transaction (items are derived, never stored).
//! * [`Store::session_config`] (P3-10b): the session's latest config snapshot and the facts the
//!   "edited without asking" hint is derived from.
//!
//! The lock is not reliable on network drives (SMB/NFS); such database paths are unsupported.
//! Every method blocks (SQLite I/O, `busy_timeout`): call it from a dedicated thread or
//! `spawn_blocking`, never on a tokio worker thread.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod append;
mod artifacts;
mod attention_input;
mod error;
mod events_of_task;
mod migrate;
mod open;
mod projector;
mod projects;
mod read;
mod recovery;
#[cfg(any(test, feature = "fixture-replay"))]
mod replay;
mod subscribe;

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use agentdock_core::{
    ApprovalId, AuthorityId, EventBody, EventEnvelope, ProjectId, SessionId, SessionState, TaskId,
};
use rusqlite::{Connection, OptionalExtension};

pub use append::{NewEvent, Tx};
pub use artifacts::ArtifactStore;
pub use error::{Error, Result};
pub use projector::{
    ApprovalRow, CheckRow, ContractProjector, OperationRow, SessionConfigRow, SessionRow, TaskRow,
};
pub use projects::ProjectRow;
pub use read::TaskSessionRow;
pub use recovery::RecoveryReport;
pub use subscribe::{StreamItem, Subscription, SUBSCRIBER_BUFFER};

/// Where the database lives and which authority this host writes for.
#[derive(Debug, Clone)]
pub struct OpenOptions {
    pub path: PathBuf,
    /// The authority this store mints `seq` for (`local` on the desktop).
    pub authority: AuthorityId,
}

/// Updates projections inside the append transaction ([`ContractProjector`] by default).
pub trait Projector: Send + Sync {
    /// Called inside the transaction after the event row is inserted. Returning Err rolls back
    /// the whole transaction.
    fn apply(
        &self,
        tx: &rusqlite::Transaction<'_>,
        event: &EventEnvelope,
        body: &EventBody,
    ) -> std::result::Result<(), String>;
}

/// A projector that accepts every event and writes nothing (tests of the store mechanics).
pub struct NoopProjector;

impl Projector for NoopProjector {
    fn apply(
        &self,
        _tx: &rusqlite::Transaction<'_>,
        _event: &EventEnvelope,
        _body: &EventBody,
    ) -> std::result::Result<(), String> {
        Ok(())
    }
}

/// One schema step: after it runs, `PRAGMA user_version` is `version`.
#[derive(Debug, Clone, Copy)]
pub struct Migration {
    pub version: i64,
    pub sql: &'static str,
}

/// The schema of this build, oldest first; versions are `1..=n` without gaps.
pub static MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        sql: include_str!("migrations/0001_init.sql"),
    },
    // P8-1b: attention facts (task entered/ack seqs, session last stop and ack seq), backfilled.
    Migration {
        version: 2,
        sql: include_str!("migrations/0002_attention_columns.sql"),
    },
    // P2-8b: approvals.request_kind and approvals.refusal (NULL for earlier rows).
    Migration {
        version: 3,
        sql: include_str!("migrations/0003_approval_request_kind.sql"),
    },
    // P3-10b: the session's latest config snapshot and permission request count, backfilled.
    Migration {
        version: 4,
        sql: include_str!("migrations/0004_session_config.sql"),
    },
    // P6-3: tasks.acceptance_json (the latest checklist), backfilled.
    Migration {
        version: 5,
        sql: include_str!("migrations/0005_task_acceptance.sql"),
    },
    // P2-9a: projects.removed_at, projects.policy_tier and the live-path unique index.
    Migration {
        version: 6,
        sql: include_str!("migrations/0006_project_registry.sql"),
    },
];

/// Fields drop in declaration order: the connection is closed before the file lock is released.
///
/// After [`Store::open`] the caller (the P3-7 app bootstrap) must run [`Store::recover`] before
/// processing any command; the projector's recovery bracket rejects non-recovery events while a
/// recovery is in progress as a second line of defence.
pub struct Store {
    inner: Mutex<Inner>,
    hub: subscribe::Hub,
    projector: Box<dyn Projector>,
    authority: AuthorityId,
    path: PathBuf,
    _lock: File,
}

struct Inner {
    conn: Connection,
    /// Last committed `seq` of `authority`; only changed after a successful `COMMIT`.
    head: u64,
}

impl Store {
    /// Opens with [`ContractProjector`]; fails closed if `transitions.json` cannot be loaded.
    pub fn open(opts: OpenOptions) -> Result<Store> {
        let projector = ContractProjector::new().map_err(Error::TransitionTable)?;
        Store::open_with(opts, Box::new(projector), MIGRATIONS)
    }

    /// Like [`Store::open`] with an explicit projector and migration list (tests inject both).
    pub fn open_with(
        opts: OpenOptions,
        projector: Box<dyn Projector>,
        migrations: &'static [Migration],
    ) -> Result<Store> {
        let opened = open::open(&opts.path, migrations)?;
        let head = read::head_seq(&opened.conn, &opts.authority)?;
        Ok(Store {
            inner: Mutex::new(Inner {
                conn: opened.conn,
                head,
            }),
            hub: subscribe::Hub::new(),
            projector,
            authority: opts.authority,
            path: opts.path,
            _lock: opened.lock,
        })
    }

    /// The database file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The authority this store mints `seq` for (writers put it in `authority_id`).
    pub fn authority(&self) -> &AuthorityId {
        &self.authority
    }

    /// The session's routing ids and projected state (see [`SessionInfo`]).
    pub fn session_info(&self, session: &SessionId) -> Result<Option<SessionInfo>> {
        read_session_info(&self.lock().conn, session)
    }

    /// A poisoned mutex only means a closure panicked; the transaction was rolled back when it
    /// was dropped during unwinding, so the connection is still consistent.
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A session's routing ids, projected state and pending approval (P3-5b). Writers that choose a
/// session transition read it through [`Tx::session_info`] inside the transaction that writes
/// (P4-3 §5A rule 7), so the state cannot change between the read and the append.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionInfo {
    pub task_id: TaskId,
    pub project_id: ProjectId,
    pub state: SessionState,
    /// The oldest approval of this session that is still `pending`.
    pub pending_approval: Option<ApprovalId>,
}

impl Tx<'_> {
    /// [`Store::session_info`] as seen by this transaction.
    pub fn session_info(&self, session: &SessionId) -> Result<Option<SessionInfo>> {
        read_session_info(self.sql(), session)
    }
}

fn read_session_info(conn: &Connection, session: &SessionId) -> Result<Option<SessionInfo>> {
    let row: Option<(String, String, String, Option<String>)> = conn
        .query_row(
            "SELECT s.task_id, t.project_id, s.state, \
             (SELECT a.approval_id FROM approvals a WHERE a.session_id = s.session_id \
              AND a.state = 'pending' ORDER BY a.requested_seq LIMIT 1) \
             FROM sessions s JOIN tasks t ON t.task_id = s.task_id WHERE s.session_id = ?1",
            [session.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((task, project, state, pending)) = row else {
        return Ok(None);
    };
    let bad = |e: String| Error::Rejected(format!("sessions projection: {e}"));
    Ok(Some(SessionInfo {
        task_id: TaskId::parse(&task).map_err(|e| bad(e.to_string()))?,
        project_id: ProjectId::parse(&project).map_err(|e| bad(e.to_string()))?,
        state: projector::wire(&state).map_err(|e| bad(e.to_string()))?,
        pending_approval: pending
            .map(|a| ApprovalId::parse(&a))
            .transpose()
            .map_err(|e| bad(e.to_string()))?,
    }))
}
