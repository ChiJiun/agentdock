//! P6-3: `tasks.acceptance_json` is the checklist of the task's latest `task.acceptance_recorded`,
//! after live appends, after a rebuild, and after the migration backfills a database written
//! before the column existed.

mod common;

use agentdock_core::payload::task::AcceptanceChecklist;
use agentdock_core::{EventEnvelope, TaskId};
use agentdock_store::{Store, MIGRATIONS};
use rusqlite::Connection;

/// The checklist of each task's last `task.acceptance_recorded` in `events`.
fn latest_checklists(events: &[EventEnvelope]) -> Vec<(TaskId, AcceptanceChecklist)> {
    let mut out: Vec<(TaskId, AcceptanceChecklist)> = Vec::new();
    for e in events
        .iter()
        .filter(|e| e.event_type.as_str() == "task.acceptance_recorded")
    {
        let task = e.task_id.clone().unwrap();
        let list = serde_json::from_value(e.payload["checklist"].clone()).unwrap();
        out.retain(|(t, _)| *t != task);
        out.push((task, list));
    }
    out
}

fn projected(store: &Store, want: &[(TaskId, AcceptanceChecklist)]) {
    for (task, list) in want {
        let row = store.task(task).unwrap().unwrap();
        assert_eq!(
            row.acceptance.as_ref(),
            Some(list),
            "task {}",
            task.as_str()
        );
    }
    for row in store.tasks().unwrap() {
        if !want.iter().any(|(t, _)| *t == row.id) {
            assert_eq!(
                row.acceptance,
                None,
                "task {} has no checklist",
                row.id.as_str()
            );
        }
    }
}

#[test]
fn acceptance_json_follows_latest_event_and_is_backfilled() {
    let fixtures = common::load_fixtures();
    let mut seen = 0;
    for fx in fixtures {
        let want = latest_checklists(&fx.events);
        seen += want.len();
        let dir = common::temp_dir();
        let path = common::opts(&dir).path;
        let store = Store::open(common::opts(&dir)).unwrap();
        for env in fx.events.iter().cloned() {
            store.replay_fixture_event(env).unwrap();
        }
        projected(&store, &want);
        store.rebuild_projections().unwrap();
        projected(&store, &want);
        drop(store);

        // The migration's backfill on rows projected before the column was kept (the column is
        // cleared; running only the backfill keeps this test valid when later migrations exist).
        let migration = MIGRATIONS
            .iter()
            .find(|m| m.sql.contains("ADD COLUMN acceptance_json"))
            .unwrap();
        let backfill = migration
            .sql
            .replace("ALTER TABLE tasks ADD COLUMN acceptance_json TEXT;", "");
        assert_ne!(backfill, migration.sql);
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("UPDATE tasks SET acceptance_json = NULL")
            .unwrap();
        conn.execute_batch(&backfill).unwrap();
        drop(conn);
        let store = Store::open(common::opts(&dir)).unwrap();
        projected(&store, &want);
    }
    assert!(seen > 0, "no fixture defines a checklist");
}
