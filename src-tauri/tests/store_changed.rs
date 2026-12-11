//! P8-6a: the `store-changed` emitter coalesces to one emit per window and survives a lag.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agentdock_core::EventEnvelope;
use agentdock_desktop::events::{emit_changes, EMIT_WINDOW};
use agentdock_store::{
    NewEvent, NoopProjector, OpenOptions, Store, Subscription, MIGRATIONS, SUBSCRIBER_BUFFER,
};
use serde_json::json;

struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!(
            "agent dock 測試-store-changed-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Temp(dir)
    }

    fn store(&self) -> Arc<Store> {
        let opts = OpenOptions {
            path: self.0.join("events.db"),
            authority: agentdock_core::AuthorityId::local(),
        };
        Arc::new(Store::open_with(opts, Box::new(NoopProjector), MIGRATIONS).unwrap())
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn delta() -> EventEnvelope {
    serde_json::from_value(json!({
        "schema_version": 1, "id": agentdock_core::EventId::generate().as_str(),
        "authority_id": "local", "seq": 0,
        "occurred_at": "2026-11-17T02:00:00.000Z", "recorded_at": "2026-11-17T02:00:00.000Z",
        "project_id": "prj_01JDQ001000000000000000001", "task_id": "tsk_01JDQ001000000000000000001",
        "session_id": "ses_01JDQ001000000000000000001", "type": "session.message_delta",
        "actor": {"kind": "adapter", "id": "claude-code"}, "provenance": "live",
        "redaction": {"policy_version": 1, "applied_rules": []},
        "payload": {"channel": "agent_message", "content": {"text": "x"}},
    }))
    .unwrap()
}

/// `n` events in one transaction.
fn append(store: &Store, n: usize) {
    store
        .transact(|tx| {
            for _ in 0..n {
                tx.append(NewEvent { envelope: delta() })?;
            }
            Ok(())
        })
        .unwrap();
}

type Seen = Arc<Mutex<Vec<(Instant, u64)>>>;

fn start(store: &Arc<Store>, sub: Subscription) -> (Seen, tauri::async_runtime::JoinHandle<()>) {
    let seen: Seen = Arc::default();
    let sink = Arc::clone(&seen);
    let task = tauri::async_runtime::spawn(emit_changes(Arc::clone(store), sub, move |head| {
        sink.lock().unwrap().push((Instant::now(), head));
    }));
    (seen, task)
}

fn heads(seen: &Seen) -> Vec<u64> {
    seen.lock().unwrap().iter().map(|e| e.1).collect()
}

/// Polls until `head` was emitted; fails after 5 s instead of sleeping a fixed time.
fn wait_for_head(seen: &Seen, head: u64) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !heads(seen).contains(&head) {
        assert!(Instant::now() < deadline, "{head} never emitted: {seen:?}");
        std::thread::yield_now();
    }
}

/// One append per millisecond or so: enough to span several windows.
const APPENDS: usize = 400;

#[test]
fn emitter_coalesces() {
    let temp = Temp::new("coalesce");
    let store = temp.store();
    let (seen, task) = start(&store, store.subscribe());
    let began = Instant::now();
    for _ in 0..APPENDS {
        append(&store, 1);
        std::thread::sleep(Duration::from_millis(1));
    }
    wait_for_head(&seen, APPENDS as u64);
    task.abort();
    let seen = seen.lock().unwrap().clone();
    assert_eq!(
        seen.last().map(|s| s.1),
        Some(APPENDS as u64),
        "the last change is always emitted"
    );
    let elapsed = seen.last().unwrap().0 - began;
    assert!(
        elapsed >= EMIT_WINDOW * 3,
        "precondition: the appends span several windows ({elapsed:?})"
    );
    let windows = elapsed.as_millis() / EMIT_WINDOW.as_millis();
    assert!(
        seen.len() as u128 <= windows + 2,
        "{} emits in {elapsed:?}: {seen:?}",
        seen.len()
    );
    for pair in seen.windows(2) {
        let gap = pair[1].0 - pair[0].0;
        assert!(
            gap >= EMIT_WINDOW - Duration::from_millis(5),
            "{gap:?} between emits: {seen:?}"
        );
        assert!(pair[0].1 < pair[1].1);
    }
}

#[test]
fn emitter_lagged_emits_once_and_resubscribes() {
    let temp = Temp::new("lagged");
    let store = temp.store();
    let sub = store.subscribe();
    append(&store, SUBSCRIBER_BUFFER + 100);
    let (seen, task) = start(&store, sub);
    let head = (SUBSCRIBER_BUFFER + 100) as u64;
    wait_for_head(&seen, head);
    append(&store, 1);
    wait_for_head(&seen, head + 1);
    task.abort();
    assert_eq!(
        heads(&seen),
        [head, head + 1],
        "one emit for the lag, then still subscribed"
    );
}
