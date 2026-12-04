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

        // A database written by the build before this migration: opening it with the full
        // `MIGRATIONS` adds the column and backfills it from the events.
        let old = common::copy_before_migration(&path, "ADD COLUMN acceptance_json");
        let old_path = common::opts(&old).path;
        let before: i64 = Connection::open(&old_path)
            .unwrap()
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        let index = MIGRATIONS
            .iter()
            .position(|m| m.sql.contains("ADD COLUMN acceptance_json"))
            .unwrap();
        assert_eq!(before, MIGRATIONS[index].version - 1);
        let store = Store::open(common::opts(&old)).unwrap();
        projected(&store, &want);
    }
    assert!(seen > 0, "no fixture defines a checklist");
}
