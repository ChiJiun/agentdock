//! Whole-task reads for the dogfood metrics (P9-2a).

use agentdock_core::{EventEnvelope, TaskId};
use rusqlite::types::Type;

use crate::{Result, Store};

impl Store {
    /// Every event of `task` in `seq` order, tombstones left out (index `events_task`). It is not
    /// paged: for exports and summaries, never for a live view.
    pub fn events_of_task(&self, task: &TaskId) -> Result<Vec<EventEnvelope>> {
        let guard = self.lock();
        let mut stmt = guard.conn.prepare(
            "SELECT envelope_json FROM events INDEXED BY events_task WHERE task_id = ?1 \
             ORDER BY seq",
        )?;
        let rows = stmt.query_map([task.as_str()], |row| {
            let json: String = row.get(0)?;
            serde_json::from_str::<EventEnvelope>(&json)
                .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(e)))
        })?;
        let events = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(events
            .into_iter()
            .filter(|e| e.tombstone.is_none())
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OpenOptions;
    use agentdock_core::AuthorityId;

    fn fixture(name: &str) -> Vec<EventEnvelope> {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/contracts/fixtures");
        std::fs::read_to_string(std::path::Path::new(dir).join(name))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[test]
    fn events_of_task_keeps_order_and_leaves_out_other_tasks() {
        let dir = tempfile::Builder::new()
            .prefix("agent dock 測試-")
            .tempdir()
            .unwrap();
        let store = Store::open(OpenOptions {
            path: dir.path().join("events.db"),
            authority: AuthorityId::local(),
        })
        .unwrap();
        let all = fixture("09-pr-ci-edges.jsonl");
        for env in &all {
            store.replay_fixture_event(env.clone()).unwrap();
        }
        let tasks = store.tasks().unwrap();
        assert!(tasks.len() > 1, "the fixture has several tasks");
        for task in &tasks {
            let want: Vec<u64> = all
                .iter()
                .filter(|e| e.task_id.as_ref() == Some(&task.id))
                .map(|e| e.seq)
                .collect();
            assert!(!want.is_empty() && want.len() < all.len());
            let got = store.events_of_task(&task.id).unwrap();
            assert_eq!(got.iter().map(|e| e.seq).collect::<Vec<_>>(), want);
        }
        let unknown = TaskId::generate();
        assert!(store.events_of_task(&unknown).unwrap().is_empty());

        // Nothing writes tombstones yet (task deletion), so the row is inserted directly.
        let mut deleted = fixture("12-session-edge-cases.jsonl")
            .into_iter()
            .find(|e| e.tombstone.is_some())
            .unwrap();
        let task = &tasks[0].id;
        deleted.seq = u64::try_from(all.len()).unwrap() + 1;
        deleted.task_id = Some(task.clone());
        let before = store.events_of_task(task).unwrap().len();
        let inserted = store.lock().conn.execute(
            "INSERT INTO events (authority_id, seq, id, type, project_id, task_id, session_id, \
             actor_kind, provenance, occurred_at, recorded_at, envelope_json) \
             SELECT authority_id, ?1, 'evt_01JDQ999000000000000000999', type, project_id, ?2, \
             session_id, actor_kind, provenance, occurred_at, recorded_at, ?3 FROM events \
             ORDER BY seq DESC LIMIT 1",
            rusqlite::params![
                i64::try_from(deleted.seq).unwrap(),
                task.as_str(),
                serde_json::to_string(&deleted).unwrap()
            ],
        );
        assert_eq!(inserted.unwrap(), 1);
        assert_eq!(store.events_of_task(task).unwrap().len(), before);
    }
}
