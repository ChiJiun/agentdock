//! Contract fixtures (`docs/contracts/fixtures`) and temporary stores for the P2-5 tests.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use agentdock_core::{AuthorityId, EventEnvelope, SessionId, SessionState, TaskId, TaskState};
use agentdock_store::{NoopProjector, OpenOptions, Store, MIGRATIONS};
use rusqlite::Connection;
use tempfile::TempDir;

/// Final states a fixture's `*.expected.json` promises.
pub struct Expected {
    pub final_task_states: BTreeMap<TaskId, TaskState>,
    pub final_session_states: BTreeMap<SessionId, SessionState>,
}

/// A fixture stream ready to replay.
pub struct Fixture {
    pub name: String,
    pub events: Vec<EventEnvelope>,
    pub expected: Expected,
    /// The task the full stream deletes (its entities are not in `expected`).
    pub deleted_task: Option<TaskId>,
}

pub fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/contracts/fixtures")
}

/// One envelope per `\n`-terminated line (validate_fixtures.py `load_jsonl`).
pub fn load_jsonl(path: &Path) -> Vec<EventEnvelope> {
    let text = std::fs::read_to_string(path).unwrap();
    text.split('\n')
        .filter(|l| !l.trim().is_empty())
        .enumerate()
        .map(|(i, l)| {
            serde_json::from_str(l).unwrap_or_else(|e| panic!("{}:{}: {e}", path.display(), i + 1))
        })
        .collect()
}

fn load_expected(path: &Path) -> Expected {
    #[derive(serde::Deserialize)]
    struct Raw {
        final_task_states: BTreeMap<TaskId, TaskState>,
        final_session_states: BTreeMap<SessionId, SessionState>,
    }
    let raw: Raw = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    Expected {
        final_task_states: raw.final_task_states,
        final_session_states: raw.final_session_states,
    }
}

/// Every `NN-*.jsonl` with its `NN-*.expected.json`, sorted by name. A stream that deletes a
/// task is replaced by its `predelete/` copy (the stream before `task.deleted`): this packet
/// implements no deletion. TODO(task-deletion packet): replay the full stream.
pub fn load_fixtures() -> Vec<Fixture> {
    let dir = fixtures_dir();
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .collect();
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let stem = path.file_stem().unwrap().to_str().unwrap().to_owned();
            let full = load_jsonl(&path);
            let deleted_task = full
                .iter()
                .find(|e| e.event_type.as_str() == "task.deleted")
                .and_then(|e| e.task_id.clone());
            let events = match deleted_task {
                Some(_) => load_jsonl(&dir.join("predelete").join(format!("{stem}.jsonl"))),
                None => full,
            };
            Fixture {
                expected: load_expected(&dir.join(format!("{stem}.expected.json"))),
                name: stem,
                events,
                deleted_task,
            }
        })
        .collect()
}

pub fn temp_dir() -> TempDir {
    tempfile::Builder::new()
        .prefix("agent dock 測試-")
        .tempdir()
        .unwrap()
}

pub fn opts(dir: &TempDir) -> OpenOptions {
    OpenOptions {
        path: dir.path().join("事件 store.db"),
        authority: AuthorityId::local(),
    }
}

/// Replays `events` in one transaction.
pub fn replay(store: &Store, name: &str, events: &[EventEnvelope]) {
    let mut seq = 0;
    store
        .replay_fixture_events(events.iter().cloned().inspect(|e| seq = e.seq))
        .unwrap_or_else(|e| panic!("{name} seq {seq}: {e}"));
}

/// Writes the empty, fully migrated database to `path`, so opening it commits nothing. It is
/// migrated once per test process and kept in memory. Not for tests of opening or migrating.
pub fn seed_db(path: &Path) {
    static MIGRATED: OnceLock<Vec<u8>> = OnceLock::new();
    let bytes = MIGRATED.get_or_init(|| {
        let dir = temp_dir();
        let opts = opts(&dir);
        drop(Store::open(opts.clone()).unwrap());
        std::fs::read(&opts.path).unwrap()
    });
    std::fs::write(path, bytes).unwrap();
}

/// Final task and session states of every task in the store, except `skip`'s entities.
pub fn final_states(
    store: &Store,
    skip: Option<&TaskId>,
) -> (
    BTreeMap<TaskId, TaskState>,
    BTreeMap<SessionId, SessionState>,
) {
    let (mut tasks, mut sessions) = (BTreeMap::new(), BTreeMap::new());
    for task in store.tasks().unwrap() {
        if Some(&task.id) == skip {
            continue;
        }
        for s in store.sessions_of(&task.id).unwrap() {
            sessions.insert(s.id, s.state);
        }
        tasks.insert(task.id, task.state);
    }
    (tasks, sessions)
}

/// A database built by the migrations before the one whose SQL contains `marker`, holding the
/// rows of `path` (every column that schema has; events in seq order, so the append-only
/// triggers accept them): what a build without that migration wrote, without depending on how
/// many migrations come after it. Opening it with the full `MIGRATIONS` runs that migration and
/// every later one on the existing rows.
pub fn copy_before_migration(path: &Path, marker: &str) -> TempDir {
    let index = MIGRATIONS
        .iter()
        .position(|m| m.sql.contains(marker))
        .unwrap_or_else(|| panic!("no migration contains {marker:?}"));
    let dir = temp_dir();
    let target = opts(&dir);
    drop(
        Store::open_with(
            target.clone(),
            Box::new(NoopProjector),
            &MIGRATIONS[..index],
        )
        .unwrap(),
    );
    let conn = Connection::open(&target.path).unwrap();
    conn.execute("ATTACH DATABASE ?1 AS src", [path.to_str().unwrap()])
        .unwrap();
    let tables: Vec<String> = {
        let mut stmt = conn
            .prepare(
                "SELECT name FROM main.sqlite_master WHERE type = 'table' \
                 AND name NOT LIKE 'sqlite_%' ORDER BY name",
            )
            .unwrap();
        let rows = stmt.query_map([], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    };
    conn.execute_batch("BEGIN").unwrap();
    for table in tables {
        let columns: Vec<String> = {
            let mut stmt = conn
                .prepare("SELECT name FROM pragma_table_info(?1, 'main') ORDER BY cid")
                .unwrap();
            let rows = stmt.query_map([&table], |r| r.get::<_, String>(0)).unwrap();
            rows.map(|c| format!("\"{}\"", c.unwrap())).collect()
        };
        let list = columns.join(", ");
        let order = if table == "events" {
            " ORDER BY authority_id, seq"
        } else {
            ""
        };
        conn.execute_batch(&format!(
            "DELETE FROM main.\"{table}\"; \
             INSERT INTO main.\"{table}\" ({list}) SELECT {list} FROM src.\"{table}\"{order};"
        ))
        .unwrap();
    }
    conn.execute_batch("COMMIT").unwrap();
    conn.execute("DETACH DATABASE src", []).unwrap();
    dir
}
