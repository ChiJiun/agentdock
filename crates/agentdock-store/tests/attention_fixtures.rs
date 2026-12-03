//! P8-1b: attention items derived from the projections (`Store::attention_input`) match every
//! contract fixture's `expected.json["attention"]` (validate_fixtures.py `Replay.attention`, lines
//! 1240-1306, compared as sets like lines 1387-1390), survive a restart, and are backfilled for a
//! database created before the attention columns existed.

mod common;

use std::collections::HashSet;
use std::path::Path;

use agentdock_core::attention::{derive_attention, AttentionItem};
use agentdock_core::{EventEnvelope, TaskId};
use agentdock_store::{NoopProjector, Store, MIGRATIONS};
use rusqlite::Connection;

/// `expected.json["attention"]` of a fixture (the archived-filtered list).
fn expected_attention(name: &str) -> HashSet<AttentionItem> {
    #[derive(serde::Deserialize)]
    struct Raw {
        attention: Vec<AttentionItem>,
    }
    let path = common::fixtures_dir().join(format!("{name}.expected.json"));
    let raw: Raw = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let set: HashSet<AttentionItem> = raw.attention.iter().cloned().collect();
    assert_eq!(
        set.len(),
        raw.attention.len(),
        "{name}: duplicate expected items"
    );
    set
}

/// The derived list; items of a task the full stream deletes are not in `expected.json` (the
/// store replays the `predelete/` copy, common::load_fixtures).
fn derived(store: &Store, deleted: Option<&TaskId>) -> Vec<AttentionItem> {
    let input = store.attention_input().unwrap();
    derive_attention(&input, true)
        .into_iter()
        .filter(|i| Some(&i.task_id) != deleted)
        .collect()
}

fn as_set(name: &str, items: &[AttentionItem]) -> HashSet<AttentionItem> {
    let set: HashSet<AttentionItem> = items.iter().cloned().collect();
    assert_eq!(set.len(), items.len(), "{name}: duplicate derived items");
    set
}

fn replay(store: &Store, name: &str, events: &[EventEnvelope]) {
    for env in events.iter().cloned() {
        let seq = env.seq;
        store
            .replay_fixture_event(env)
            .unwrap_or_else(|e| panic!("{name} seq {seq}: {e}"));
    }
}

#[test]
fn all_13_fixtures_match_expected_attention() {
    let fixtures = common::load_fixtures();
    assert_eq!(fixtures.len(), 13);
    for fx in fixtures {
        let name = &fx.name;
        let dir = common::temp_dir();
        let store = Store::open(common::opts(&dir)).unwrap();
        replay(&store, name, &fx.events);
        let got = derived(&store, fx.deleted_task.as_ref());
        assert_eq!(as_set(name, &got), expected_attention(name), "{name}");
    }
}

#[test]
fn same_items_after_reopen() {
    for fx in common::load_fixtures() {
        let name = &fx.name;
        let dir = common::temp_dir();
        let before = {
            let store = Store::open(common::opts(&dir)).unwrap();
            replay(&store, name, &fx.events);
            derived(&store, None)
        };
        let store = Store::open(common::opts(&dir)).unwrap();
        // Same items in the same order (the order is part of what the inbox shows).
        assert_eq!(derived(&store, None), before, "{name}");
    }
}

/// The attention columns of every task and session row, ordered by id (never by `read_dir` or
/// insertion order).
fn attention_columns(path: &Path) -> Vec<String> {
    let conn = Connection::open(path).unwrap();
    let mut out = Vec::new();
    let mut stmt = conn
        .prepare("SELECT task_id, entered_seq, ack_seq FROM tasks ORDER BY task_id")
        .unwrap();
    let rows = stmt
        .query_map([], |r| {
            Ok(format!(
                "task {} entered={} ack={}",
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?
            ))
        })
        .unwrap();
    out.extend(rows.map(Result::unwrap));
    let mut stmt = conn
        .prepare(
            "SELECT session_id, last_stop, limited_turn_id, outcome, closed_seq, ack_seq \
             FROM sessions ORDER BY session_id",
        )
        .unwrap();
    let rows = stmt
        .query_map([], |r| {
            Ok(format!(
                "session {} last_stop={:?} limited={:?} outcome={:?} closed={:?} ack={}",
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<i64>>(4)?,
                r.get::<_, i64>(5)?
            ))
        })
        .unwrap();
    out.extend(rows.map(Result::unwrap));
    out
}

/// `(name, type, notnull, default)` of every column of `table`, in column order.
fn table_info(conn: &Connection, table: &str) -> Vec<(String, String, bool, Option<String>)> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT name, type, \"notnull\", dflt_value FROM pragma_table_info('{table}')"
        ))
        .unwrap();
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap();
    rows.map(Result::unwrap).collect()
}

/// Turns a current database into the one the previous migration set (`MIGRATIONS` without the
/// attention migration, the last entry) wrote: the attention columns dropped and `user_version`
/// set back. The projections of the older columns are what that build's projector wrote, because
/// this packet does not change how they are maintained.
fn downgrade_to_previous_version(path: &Path) {
    let attention = MIGRATIONS
        .iter()
        .position(|m| m.sql.contains("ADD COLUMN entered_seq"))
        .unwrap();
    assert_eq!(
        attention,
        MIGRATIONS.len() - 1,
        "a migration after the attention columns exists: undo it here too before dropping them"
    );
    let previous = i64::try_from(MIGRATIONS.len()).unwrap() - 1;
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "ALTER TABLE tasks DROP COLUMN entered_seq; ALTER TABLE tasks DROP COLUMN ack_seq; \
         ALTER TABLE sessions DROP COLUMN last_stop; \
         ALTER TABLE sessions DROP COLUMN limited_turn_id; \
         ALTER TABLE sessions DROP COLUMN ack_seq;",
    )
    .unwrap();
    conn.pragma_update(None, "user_version", previous).unwrap();
    drop(conn);

    // The downgraded tables have exactly the columns of a database built by the previous set.
    let fresh_dir = common::temp_dir();
    let fresh_opts = common::opts(&fresh_dir);
    let previous_set = &MIGRATIONS[..MIGRATIONS.len() - 1];
    drop(Store::open_with(fresh_opts.clone(), Box::new(NoopProjector), previous_set).unwrap());
    let fresh = Connection::open(&fresh_opts.path).unwrap();
    let downgraded = Connection::open(path).unwrap();
    for table in ["tasks", "sessions"] {
        assert_eq!(
            table_info(&downgraded, table),
            table_info(&fresh, table),
            "{table}"
        );
    }
}

#[test]
fn migration_backfills_columns() {
    let fixtures = common::load_fixtures();
    assert!(fixtures.iter().any(|f| f.name.starts_with("04-")));
    for fx in fixtures {
        let name = &fx.name;
        let dir = common::temp_dir();
        let path = common::opts(&dir).path;
        let projected = {
            let store = Store::open(common::opts(&dir)).unwrap();
            replay(&store, name, &fx.events);
            drop(store);
            attention_columns(&path)
        };
        downgrade_to_previous_version(&path);

        // Opening runs the attention migration on the existing rows.
        let store = Store::open(common::opts(&dir)).unwrap();
        drop(store);
        assert_eq!(
            attention_columns(&path),
            projected,
            "{name}: backfill != projector"
        );
        let store = Store::open(common::opts(&dir)).unwrap();
        let got = derived(&store, fx.deleted_task.as_ref());
        assert_eq!(as_set(name, &got), expected_attention(name), "{name}");
    }
}

/// PR #29 `apps/runtime/attention.test.mjs` line 66 (scenario only): an event that is not a state
/// change, arriving after the user viewed a result, does not bring the item back.
#[test]
fn adapter_bookkeeping_does_not_resurrect_viewed_turn() {
    let fx = common::load_fixtures()
        .into_iter()
        .find(|f| f.name.starts_with("08-"))
        .unwrap();
    // Seq 28 closes the review child ses_..003 (succeeded); seq 30 is the user opening its result.
    let child = "ses_01JDQ008000000000000000003";
    let unviewed = |store: &Store| {
        derive_attention(&store.attention_input().unwrap(), false)
            .into_iter()
            .any(|i| {
                i.reason == agentdock_core::attention::AttentionReason::ChildResultUnviewed
                    && i.session_id.as_ref().map(|s| s.as_str()) == Some(child)
            })
    };
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    replay(&store, &fx.name, &fx.events[..29]);
    assert!(unviewed(&store), "listed before the user opened it");
    replay(&store, &fx.name, &fx.events[29..30]);
    assert_eq!(
        fx.events[29].event_type.as_str(),
        "session.result_acknowledged"
    );
    assert!(!unviewed(&store), "cleared by session.result_acknowledged");

    // Adapter bookkeeping for the same (closed) session: a usage report, not a state change.
    let usage: EventEnvelope = serde_json::from_value(serde_json::json!({
        "schema_version": 1, "id": "evt_01JDQ008000000000000000931", "authority_id": "local",
        "seq": 31, "occurred_at": "2026-11-17T09:00:30.500Z",
        "recorded_at": "2026-11-17T09:00:30.500Z", "project_id": "prj_01JDQ008000000000000000001",
        "task_id": "tsk_01JDQ008000000000000000001", "session_id": child,
        "type": "usage.reported", "actor": {"kind": "adapter", "id": "codex"},
        "provenance": "live", "redaction": {"policy_version": 1, "applied_rules": []},
        "payload": {"usage": {
            "usage_id": "use_01JDQ008000000000000000001",
            "task_id": "tsk_01JDQ008000000000000000001", "session_id": child,
            "source": "provider_reported", "measured_at": "2026-11-17T09:00:30.000Z",
            "reporter": "acp_usage_update", "scope": "cumulative",
            "context_window": {"used": 1000, "size": 200000}}}
    }))
    .unwrap();
    store.replay_fixture_event(usage).unwrap();
    assert!(
        !unviewed(&store),
        "bookkeeping must not resurrect the viewed result"
    );
    drop(store);
    let store = Store::open(common::opts(&dir)).unwrap();
    assert!(!unviewed(&store), "still viewed after a restart");
}
