//! P8-2: `acknowledge_opened` against a real store. The events come from the contract fixtures.

use std::path::PathBuf;

use agentdock_core::attention::{counts, AttentionItem, AttentionReason};
use agentdock_core::{ActorKind, EventEnvelope, EventId, SessionId, TaskId};
use agentdock_desktop::commands::acknowledge::{acknowledge, AckResult, AckTarget};
use agentdock_desktop::commands::attention::{attention_view, AttentionView};
use agentdock_store::{NewEvent, OpenOptions, Store};
use serde_json::{json, Value};

/// Seq 6 `running`, 25 and 28 the review child `active` and `closed` (succeeded), 50 `failed`,
/// 51 to 53 the retry back to `running`.
const REVIEW_LOOP: &str =
    include_str!("../../docs/contracts/fixtures/08-review-loop-pause-children.jsonl");
/// Seq 12 `interrupted{adapter_disconnected}`, not armed.
const RECONNECT: &str =
    include_str!("../../docs/contracts/fixtures/04-disconnect-resume-reattach.jsonl");
/// Seq 19 `completed`.
const REGISTRY: &str = include_str!("../../docs/contracts/fixtures/15-project-registry.jsonl");
const TASK: &str = "tsk_01JDQ008000000000000000001";
const CHILD: &str = "ses_01JDQ008000000000000000003";

struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!(
            "agent dock 測試-acknowledge-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Temp(dir)
    }

    fn store(&self) -> Store {
        Store::open(OpenOptions {
            path: self.0.join("events.db"),
            authority: agentdock_core::AuthorityId::local(),
        })
        .unwrap()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn lines(fixture: &str) -> Vec<Value> {
    fixture
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn append(store: &Store, events: &[Value]) {
    for v in events {
        let mut v = v.clone();
        v["seq"] = json!(0);
        let envelope: EventEnvelope = serde_json::from_value(v).unwrap();
        store
            .transact(|tx| tx.append(NewEvent { envelope }))
            .unwrap();
    }
}

fn completed_task(store: &Store) -> String {
    let events = lines(REGISTRY);
    let done = &events[18];
    assert_eq!(done["payload"]["to"], "completed");
    append(store, &events[..19]);
    done["task_id"].as_str().unwrap().to_owned()
}

fn task(id: &str) -> AckTarget {
    AckTarget::Task { task_id: id.into() }
}

fn child() -> AckTarget {
    AckTarget::Session {
        session_id: CHILD.into(),
    }
}

fn reasons(store: &Store, task: &str) -> Vec<AttentionReason> {
    attention_view(store)
        .unwrap()
        .items
        .iter()
        .filter(|i| i.task_id.as_str() == task)
        .map(|i| i.reason)
        .collect()
}

fn acks(store: &Store, ty: &str) -> Vec<EventEnvelope> {
    store
        .events_after(store.authority(), 0, 10_000)
        .unwrap()
        .into_iter()
        .filter(|e| e.event_type.as_str() == ty)
        .collect()
}

fn head(store: &Store) -> u64 {
    store.head_seq(store.authority()).unwrap()
}

#[test]
fn task_ack_written_once() {
    let temp = Temp::new("once");
    let store = temp.store();
    let id = completed_task(&store);
    assert_eq!(acknowledge(&store, &task(&id)), Ok(AckResult::Written));
    let after = head(&store);
    assert_eq!(
        acknowledge(&store, &task(&id)),
        Ok(AckResult::AlreadyAcknowledged)
    );
    assert_eq!(head(&store), after, "the second call writes nothing");
    let written = acks(&store, "task.outcome_acknowledged");
    assert_eq!(written.len(), 1);
    assert_eq!(written[0].actor.kind, ActorKind::User);
    assert_eq!(
        written[0].payload,
        json!({"acknowledged_state": "completed", "method": "opened"})
    );
}

#[test]
fn running_task_not_terminal() {
    let temp = Temp::new("running");
    let store = temp.store();
    let events = lines(REVIEW_LOOP);
    assert_eq!(events[5]["payload"]["to"], "running");
    append(&store, &events[..6]);
    let before = head(&store);
    assert_eq!(acknowledge(&store, &task(TASK)), Ok(AckResult::NotTerminal));
    assert_eq!(head(&store), before);
}

#[test]
fn ack_after_reentering_terminal_state() {
    let temp = Temp::new("reenter");
    let store = temp.store();
    let events = lines(REVIEW_LOOP);
    append(&store, &events[..50]);
    assert_eq!(acknowledge(&store, &task(TASK)), Ok(AckResult::Written));
    append(&store, &events[50..53]);
    assert_eq!(acknowledge(&store, &task(TASK)), Ok(AckResult::NotTerminal));
    let mut failed = events[1].clone();
    failed["id"] = json!(EventId::generate().as_str());
    failed["payload"] = json!({"from": "running", "to": "failed",
        "trigger": "unrecoverable_error", "failure": {"code": "x"}});
    append(&store, &[failed]);
    assert!(
        reasons(&store, TASK).contains(&AttentionReason::FailureNeedsDecision),
        "the second failure is a new result"
    );
    assert_eq!(acknowledge(&store, &task(TASK)), Ok(AckResult::Written));
    assert_eq!(acks(&store, "task.outcome_acknowledged").len(), 2);
}

#[test]
fn interrupted_task_can_be_acknowledged() {
    let temp = Temp::new("interrupted");
    let store = temp.store();
    let events = lines(RECONNECT);
    let interrupted = &events[11];
    assert_eq!(interrupted["payload"]["to"], "interrupted");
    append(&store, &events[..12]);
    let id = interrupted["task_id"].as_str().unwrap();
    let waits = AttentionReason::InterruptionNeedsDecision;
    assert!(reasons(&store, id).contains(&waits));
    assert_eq!(acknowledge(&store, &task(id)), Ok(AckResult::Written));
    assert!(!reasons(&store, id).contains(&waits));
    let written = acks(&store, "task.outcome_acknowledged");
    assert_eq!(written[0].payload["acknowledged_state"], "interrupted");
}

/// No event writes such a row (`closed` requires an outcome), so the projection is edited.
#[test]
fn closed_session_without_an_outcome_is_not_acknowledged() {
    let temp = Temp::new("no-outcome");
    let store = temp.store();
    append(&store, &lines(REVIEW_LOOP)[..28]);
    let changed = store
        .transact(|tx| {
            let sql = "UPDATE sessions SET outcome = NULL WHERE session_id = ?1";
            Ok(tx.sql().execute(sql, [CHILD])?)
        })
        .unwrap();
    assert_eq!(changed, 1);
    let before = head(&store);
    assert_eq!(acknowledge(&store, &child()), Ok(AckResult::NotTerminal));
    assert_eq!(head(&store), before);
}

#[test]
fn session_ack_requires_closed_with_outcome() {
    let temp = Temp::new("session");
    let store = temp.store();
    let events = lines(REVIEW_LOOP);
    append(&store, &events[..25]);
    assert_eq!(acknowledge(&store, &child()), Ok(AckResult::NotTerminal));
    append(&store, &events[25..28]);
    assert!(reasons(&store, TASK).contains(&AttentionReason::ChildResultUnviewed));
    assert_eq!(acknowledge(&store, &child()), Ok(AckResult::Written));
    assert_eq!(
        acknowledge(&store, &child()),
        Ok(AckResult::AlreadyAcknowledged)
    );
    let written = acks(&store, "session.result_acknowledged");
    assert_eq!(written.len(), 1);
    assert_eq!(written[0].actor.kind, ActorKind::User);
    let listed = attention_view(&store).unwrap().items;
    assert!(
        !listed
            .iter()
            .any(|i| i.session_id.as_ref().map(SessionId::as_str) == Some(CHILD)),
        "{listed:?}"
    );
}

#[test]
fn ack_clears_attention_item() {
    let temp = Temp::new("clears");
    let store = temp.store();
    let id = completed_task(&store);
    assert_eq!(reasons(&store, &id), [AttentionReason::TaskOutcomeUnviewed]);
    assert_eq!(acknowledge(&store, &task(&id)), Ok(AckResult::Written));
    assert!(reasons(&store, &id).is_empty());
    drop(store);
    assert!(
        reasons(&temp.store(), &id).is_empty(),
        "still viewed after a restart"
    );
}

#[test]
fn failed_task_cleared_only_by_opened() {
    let temp = Temp::new("failed");
    let store = temp.store();
    append(&store, &lines(REVIEW_LOOP)[..50]);
    let listed = || reasons(&store, TASK).contains(&AttentionReason::FailureNeedsDecision);
    assert!(listed());
    // Opening a child's result does not count for the task.
    let _ = acknowledge(&store, &child()).unwrap();
    assert!(listed());
    assert_eq!(acknowledge(&store, &task(TASK)), Ok(AckResult::Written));
    assert!(!listed());
    let commands = include_str!("../build.rs");
    assert!(commands.contains("\"acknowledge_opened\""));
    for other in ["mark_reviewed", "bulk"] {
        assert!(!commands.contains(other), "{other}");
    }
}

#[test]
fn unknown_ids_are_not_found() {
    let temp = Temp::new("unknown");
    let store = temp.store();
    completed_task(&store);
    let session = |id: &str| AckTarget::Session {
        session_id: id.into(),
    };
    for target in [
        task(TaskId::generate().as_str()),
        task("not an id"),
        session(SessionId::generate().as_str()),
        session("not an id"),
    ] {
        assert_eq!(
            acknowledge(&store, &target).unwrap_err().code,
            "not_found",
            "{target:?}"
        );
    }
}

#[test]
fn ipc_fixture_is_what_rust_serializes() {
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/ipc/attention_view.json")).unwrap();
    let items: Vec<AttentionItem> =
        serde_json::from_value(fixture["view"]["items"].clone()).unwrap();
    let view = AttentionView {
        counts: counts(&items),
        items,
        head_seq: 42,
    };
    assert_eq!(serde_json::to_value(&view).unwrap(), fixture["view"]);

    let next = |r: Option<AckResult>| match r {
        None => Some(AckResult::Written),
        Some(AckResult::Written) => Some(AckResult::AlreadyAcknowledged),
        Some(AckResult::AlreadyAcknowledged) => Some(AckResult::NotTerminal),
        Some(AckResult::NotTerminal) => None,
    };
    let all: Vec<AckResult> = std::iter::successors(next(None), |r| next(Some(*r))).collect();
    assert_eq!(serde_json::to_value(all).unwrap(), fixture["ack_results"]);

    for (sent, target) in [
        (json!({"target": "task", "task_id": TASK}), task(TASK)),
        (json!({"target": "session", "session_id": CHILD}), child()),
    ] {
        assert_eq!(serde_json::from_value::<AckTarget>(sent).unwrap(), target);
    }
}
