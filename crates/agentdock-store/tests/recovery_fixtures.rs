//! P2-6: `Store::recover` against the crash fixtures (06, 07, 13), plus the projector's recovery
//! bracket rules as `validate_fixtures.py` mutations (`_m_<name>`, same edits).
//!
//! The bracket mutations already ported in `contract_mutations.rs` are not repeated here:
//! `recovery_approves`, `recovery_starts_op`, `e1_recovery_keeps_unused_grant`,
//! `r4_recovery_writes_succeeded`, `r4_recovery_passes_check`, `r6_recovery_unarchives_as_user`.

mod common;

use std::collections::BTreeSet;

use agentdock_core::{
    ApprovalState, AuthorityId, EventEnvelope, InterruptionReason, SessionState, TaskState,
    Timestamp,
};
use agentdock_store::{Error, Store};
use serde_json::{json, Value};

type Ev = Vec<Value>;

const F06: &str = "06-crash-unknown-push.jsonl";
const F07: &str = "07-crash-pending-approval-load.jsonl";
const F11: &str = "11-push-denied-abandon-supersede.jsonl";
const F12: &str = "12-session-edge-cases.jsonl";
const F13: &str = "13-crash-archived-sessions.jsonl";

fn load(name: &str) -> Ev {
    let dir = common::fixtures_dir();
    let path = if name == F12 {
        dir.join("predelete").join(name)
    } else {
        dir.join(name)
    };
    std::fs::read_to_string(path)
        .unwrap()
        .split('\n')
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn find(ev: &[Value], ty: &str, pred: impl Fn(&Value) -> bool) -> usize {
    (0..ev.len())
        .find(|&i| ev[i]["type"] == ty && pred(&ev[i]))
        .unwrap_or_else(|| panic!("no {ty}"))
}

fn is_recovery(e: &Value) -> bool {
    e["actor"]["kind"] == "recovery"
}

fn renumber(ev: &mut Ev) {
    for (i, e) in ev.iter_mut().enumerate() {
        e["seq"] = json!(i + 1);
    }
}

fn replay(store: &Store, ev: &[Value]) {
    for e in ev {
        let env: EventEnvelope = serde_json::from_value(e.clone()).unwrap();
        store.replay_fixture_event(env).unwrap();
    }
}

/// Replays the fixture up to (not including) `system.recovery_started`, then recovers.
/// Returns the fixture, its recovery bracket and the events `recover` wrote.
fn recover_fixture(name: &str) -> (Ev, Ev, Vec<Value>) {
    let ev = load(name);
    let start = find(&ev, "system.recovery_started", |_| true);
    let end = find(&ev, "system.recovery_completed", |_| true);
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    replay(&store, &ev[..start]);
    let report = store.recover(Timestamp::now()).unwrap();
    assert!(!report.is_empty());
    let written = store
        .events_after(&AuthorityId::local(), start as u64, usize::MAX)
        .unwrap()
        .into_iter()
        .map(|e| serde_json::to_value(e).unwrap())
        .collect();
    let bracket = ev[start..=end].to_vec();
    (ev, bracket, written)
}

/// `(type, entity)`: the contract checks sets and end states, not the order of entities.
fn targets(ev: &[Value]) -> BTreeSet<(String, String)> {
    ev.iter()
        .map(|e| {
            let p = &e["payload"];
            let id = ["approval_id", "operation_id", "check_id"]
                .iter()
                .find_map(|k| p[*k].as_str())
                .or_else(|| e["session_id"].as_str())
                .or_else(|| e["task_id"].as_str())
                .unwrap_or("");
            (e["type"].as_str().unwrap().to_owned(), id.to_owned())
        })
        .collect()
}

/// The completed event's lists as sets.
fn lists(completed: &Value) -> Vec<BTreeSet<String>> {
    completed["payload"]
        .as_object()
        .unwrap()
        .values()
        .map(|v| {
            v.as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap().to_owned())
                .collect()
        })
        .collect()
}

fn assert_same_bracket(fixture: &Ev, written: &[Value]) {
    assert!(written.iter().all(is_recovery));
    assert_eq!(targets(fixture), targets(written));
    assert_eq!(
        lists(fixture.last().unwrap()),
        lists(written.last().unwrap())
    );
    for e in written {
        if let Some(i) = e["payload"]["interruption"].as_object() {
            assert_eq!(i["reason"], "host_crashed");
            assert_eq!(i["auto_resume_armed"], false);
        }
    }
}

#[test]
fn fixture_06_recovery_matches() {
    let (_, bracket, written) = recover_fixture(F06);
    assert_same_bracket(&bracket, &written);
    // The interruption names the push whose outcome is unknown, like the fixture.
    let pick = |ev: &[Value]| {
        ev[find(ev, "task.state_changed", |_| true)]["payload"]["interruption"].clone()
    };
    assert_eq!(pick(&bracket), pick(&written));
}

#[test]
fn fixture_07_pending_approval_invalidated() {
    let (ev, bracket, written) = recover_fixture(F07);
    assert_same_bracket(&bracket, &written);
    let aid = &ev[find(&ev, "approval.requested", |_| true)]["payload"]["approval_id"];
    let i = find(&written, "approval.resolved", |e| {
        &e["payload"]["approval_id"] == aid
    });
    assert_eq!(written[i]["payload"]["state"], "invalidated");
    let t = find(&written, "task.state_changed", |_| true);
    assert_eq!(written[t]["payload"]["approval_id"], *aid);
    assert_eq!(written[t]["payload"]["interruption"]["phase"], "running");
}

#[test]
fn fixture_13_archived_session_unarchived_by_recovery() {
    let (_, bracket, written) = recover_fixture(F13);
    assert_same_bracket(&bracket, &written);
    // Each system unarchive directly follows the recovery event that made its session wait.
    let pairs = |ev: &[Value]| -> BTreeSet<(String, String)> {
        (1..ev.len())
            .filter(|&k| ev[k]["type"] == "session.unarchived")
            .map(|k| {
                assert_eq!(ev[k]["payload"]["by"], "system");
                assert!(is_recovery(&ev[k]));
                let prev = targets(&ev[k - 1..k]).into_iter().next().unwrap();
                (
                    format!("{}:{}", prev.0, prev.1),
                    ev[k]["session_id"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    };
    assert_eq!(pairs(&bracket), pairs(&written));
    assert_eq!(pairs(&written).len(), 2);
}

#[test]
fn nothing_to_recover_writes_nothing() {
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    assert!(store.recover(Timestamp::now()).unwrap().is_empty());
    assert_eq!(store.head_seq(&AuthorityId::local()).unwrap(), 0);
    // A fixture that ends with nothing in flight writes nothing either.
    let mut ev = load("01-happy-path-pr.jsonl");
    renumber(&mut ev);
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    replay(&store, &ev);
    assert!(store.recover(Timestamp::now()).unwrap().is_empty());
    assert_eq!(
        store.head_seq(&AuthorityId::local()).unwrap(),
        ev.len() as u64
    );
}

#[test]
fn recover_twice_is_idempotent() {
    let ev = load(F06);
    let start = find(&ev, "system.recovery_started", |_| true);
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    replay(&store, &ev[..start]);
    let first = store.recover(Timestamp::now()).unwrap();
    assert_eq!(first.operations_marked_unknown.len(), 1);
    let head = store.head_seq(&AuthorityId::local()).unwrap();
    assert!(store.recover(Timestamp::now()).unwrap().is_empty());
    assert_eq!(store.head_seq(&AuthorityId::local()).unwrap(), head);
}

/// Not defined by the contract (README open question 2): a crash inside the bracket leaves it
/// open; the next recovery continues inside it and one `recovery_completed` covers both runs.
#[test]
fn crash_inside_recovery_bracket_resumes() {
    let ev = load(F13);
    let first_unarchive = find(&ev, "session.unarchived", is_recovery);
    let dir = common::temp_dir();
    {
        let store = Store::open(common::opts(&dir)).unwrap();
        // started, outcome_unknown of the cleanup operation and its unarchive; then "crash".
        replay(&store, &ev[..=first_unarchive]);
    }
    let store = Store::open(common::opts(&dir)).unwrap();
    let report = store.recover(Timestamp::now()).unwrap();
    let written: Vec<EventEnvelope> = store
        .events_after(
            &AuthorityId::local(),
            first_unarchive as u64 + 1,
            usize::MAX,
        )
        .unwrap();
    let count = |ty: &str| {
        store
            .events_after(&AuthorityId::local(), 0, usize::MAX)
            .unwrap()
            .iter()
            .filter(|e| e.event_type.as_str() == ty)
            .count()
    };
    assert_eq!(count("system.recovery_started"), 1);
    assert_eq!(count("system.recovery_completed"), 1);
    assert!(!written
        .iter()
        .any(|e| e.event_type.as_str() == "operation.outcome_unknown"));
    let completed = serde_json::to_value(written.last().unwrap()).unwrap();
    assert_eq!(
        lists(&ev[find(&ev, "system.recovery_completed", |_| true)]),
        lists(&completed)
    );
    assert_eq!(
        report.operations_marked_unknown.len(),
        1,
        "from the first run"
    );
    assert_eq!(report.sessions_disconnected.len(), 1);
    assert_eq!(report.tasks_interrupted.len(), 1);
    assert_eq!(report.sessions_unarchived.len(), 2, "both runs");
}

/// Step 1: projections that disagree with the events are rebuilt from the events.
#[test]
fn stale_projection_is_rebuilt_from_events() {
    let ev = load(F07);
    let dir = common::temp_dir();
    let task;
    {
        let store = Store::open(common::opts(&dir)).unwrap();
        replay(&store, &ev);
        task = store.tasks().unwrap().pop().unwrap();
    }
    {
        let conn = rusqlite::Connection::open(common::opts(&dir).path).unwrap();
        conn.execute("UPDATE tasks SET state = 'running', last_seq = 1", [])
            .unwrap();
        conn.execute("DELETE FROM sessions", []).unwrap();
    }
    let store = Store::open(common::opts(&dir)).unwrap();
    assert!(store.recover(Timestamp::now()).unwrap().is_empty());
    let rebuilt = store.task(&task.id).unwrap().unwrap();
    assert_eq!(rebuilt, task);
    assert_eq!(store.sessions_of(&task.id).unwrap().len(), 1);
}

#[test]
fn recovery_report_matches_projection() {
    let ev = load(F07);
    let start = find(&ev, "system.recovery_started", |_| true);
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    replay(&store, &ev[..start]);
    let report = store.recover(Timestamp::now()).unwrap();
    let task = store.tasks().unwrap().pop().unwrap();
    assert_eq!(task.state, TaskState::Interrupted);
    assert_eq!(
        task.interruption.unwrap().reason,
        InterruptionReason::HostCrashed
    );
    for s in store.sessions_of(&task.id).unwrap() {
        assert_eq!(s.state, SessionState::Disconnected);
        assert_eq!(report.sessions_disconnected, vec![s.id]);
    }
    for a in store.approvals_of(&task.id).unwrap() {
        assert_eq!(a.state, ApprovalState::Invalidated);
        assert_eq!(report.approvals_invalidated, vec![a.id]);
    }
}

// ---------------------------------------------------------------------------------------------
// Bracket rules: validate_fixtures.py mutations. Seqs are the validator's; messages are Rust's.

fn first_rejection(ev: &mut Ev) -> Option<(u64, String)> {
    renumber(ev);
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    for e in ev.iter() {
        let env: EventEnvelope = serde_json::from_value(e.clone()).unwrap();
        match store.replay_fixture_event(env) {
            Ok(()) => {}
            Err(Error::Rejected(m)) => return Some((e["seq"].as_u64().unwrap(), m)),
            Err(other) => panic!("not a rejection: {other:?}"),
        }
    }
    None
}

fn check(fixture: &str, seq: u64, want: &str, edit: impl FnOnce(&mut Ev)) {
    let mut ev = load(fixture);
    edit(&mut ev);
    match first_rejection(&mut ev) {
        Some((at, msg)) => assert!(
            at == seq && msg.contains(want),
            "{fixture}: rejected seq {at} with {msg:?}; want seq {seq} containing {want:?}"
        ),
        None => panic!("{fixture}: accepted; want seq {seq} containing {want:?}"),
    }
}

fn retime(e: &mut Value, at: &Value) {
    e["occurred_at"] = at.clone();
    e["recorded_at"] = at.clone();
}

fn recovery_unarchives(ev: &[Value]) -> Vec<usize> {
    (0..ev.len())
        .filter(|&i| ev[i]["type"] == "session.unarchived" && is_recovery(&ev[i]))
        .collect()
}

fn make_live(e: &mut Value, actor: Value) {
    e["actor"] = actor;
    e["provenance"] = json!("live");
}

#[test]
fn r4_live_event_during_recovery() {
    check(
        F06,
        25,
        "only recovery-actor events may be written while recovery is in progress",
        |ev| {
            let i = find(ev, "session.state_changed", is_recovery);
            make_live(&mut ev[i], json!({"kind": "adapter", "id": "claude-code"}));
            ev[i]["payload"]["trigger"] = json!("process_exited");
        },
    );
}

/// The validator flags the allow-list; the per-type actor rule refuses the same event first.
#[test]
fn r4_recovery_fails_then_repush() {
    check(
        F06,
        26,
        "operation.failed is reported by the orchestrator or integration",
        |ev| {
            let i = find(ev, "operation.outcome_unknown", is_recovery);
            let oid = ev[i]["payload"]["operation_id"].clone();
            ev[i]["type"] = json!("operation.failed");
            ev[i]["payload"] = json!({"operation_id": oid, "error": {"code": "push_interrupted"},
                                  "effect": "none"});
            // The rest of the mutation (a superseding push after the crash) is never reached.
            ev.truncate(i + 1);
        },
    );
}

#[test]
fn r4_recovery_disconnects_with_other_trigger() {
    check(F06, 25, "may not use trigger process_exited", |ev| {
        let i = find(ev, "session.state_changed", is_recovery);
        ev[i]["payload"]["trigger"] = json!("process_exited");
    });
}

#[test]
fn r4_recovery_actor_outside_window() {
    check(
        F06,
        24,
        "only written between system.recovery_started and system.recovery_completed",
        |ev| {
            let i = find(ev, "system.recovery_started", |_| true);
            let j = find(ev, "session.state_changed", is_recovery);
            let mut moved = ev.remove(j);
            let at = ev[i]["recorded_at"].clone();
            retime(&mut moved, &at);
            ev.insert(i, moved);
        },
    );
}

#[test]
fn r4_orchestrator_completes_recovery() {
    check(
        F06,
        28,
        "system.recovery_completed is written by the recovery actor",
        |ev| {
            let i = find(ev, "system.recovery_completed", |_| true);
            make_live(&mut ev[i], json!({"kind": "orchestrator"}));
        },
    );
}

#[test]
fn recovery_started_twice() {
    check(F06, 25, "recovery already in progress", |ev| {
        let i = find(ev, "system.recovery_started", |_| true);
        let mut again = ev[i].clone();
        again["id"] = json!("evt_ZZZZZZZZZZZZZZZZZZZZZZZZ01");
        ev.insert(i + 1, again);
    });
}

#[test]
fn recovery_started_by_orchestrator() {
    check(F06, 24, "recovery events need the recovery actor", |ev| {
        let i = find(ev, "system.recovery_started", |_| true);
        make_live(&mut ev[i], json!({"kind": "orchestrator"}));
    });
}

/// A recovery actor would hit the window rule first; another actor reaches this one.
#[test]
fn recovery_completed_without_started() {
    check(
        F06,
        29,
        "recovery_completed without recovery_started",
        |ev| {
            let i = find(ev, "system.recovery_completed", |_| true);
            let mut again = ev[i].clone();
            again["id"] = json!("evt_ZZZZZZZZZZZZZZZZZZZZZZZZ01");
            make_live(&mut again, json!({"kind": "orchestrator"}));
            ev.insert(i + 1, again);
        },
    );
}

#[test]
fn keep_pending_after_crash() {
    check(F07, 15, "still pending after recovery", |ev| {
        let i = find(ev, "approval.resolved", |e| {
            e["payload"]["state"] == "invalidated"
        });
        let aid = ev.remove(i)["payload"]["approval_id"].clone();
        let j = find(ev, "task.state_changed", |e| {
            e["payload"]["to"] == "interrupted" && e["payload"]["approval_id"] == aid
        });
        ev.remove(j);
    });
}

/// The validator's own first error is at 133 (the recorded push blocks T35); its expected
/// message (134, "still recorded after recovery") is never reached in either implementation.
#[test]
fn e1_recovery_keeps_recorded_op() {
    check(F11, 133, "NoOpenOperations", |ev| {
        let i = find(ev, "operation.abandoned", |e| {
            e["payload"]["reason"] == "host_recovery"
        });
        ev.remove(i);
        let j = (i..ev.len())
            .find(|&k| ev[k]["type"] == "system.recovery_completed")
            .unwrap();
        ev[j]["payload"]["operations_abandoned"] = json!([]);
    });
}

#[test]
fn r4_recovery_leaves_check_running() {
    check(
        F06,
        29,
        "check chk_ZZZZZZZZZZZZZZZZZZZZZZZZ01 still running after recovery",
        |ev| {
            let i = find(ev, "system.recovery_started", |_| true);
            let mut started = ev[i - 1].clone();
            started["id"] = json!("evt_ZZZZZZZZZZZZZZZZZZZZZZZZ01");
            started["type"] = json!("check.started");
            started["actor"] = json!({"kind": "orchestrator"});
            started["provenance"] = json!("live");
            started["payload"] = json!({"check_id": "chk_ZZZZZZZZZZZZZZZZZZZZZZZZ01",
                                    "name": "cargo test", "origin": "local"});
            ev.insert(i, started);
        },
    );
}

#[test]
fn r4_recovery_leaves_session_live() {
    check(
        F06,
        27,
        "after recovery (processes do not survive a host crash)",
        |ev| {
            ev.remove(find(ev, "session.state_changed", is_recovery));
        },
    );
}

#[test]
fn r4_recovery_leaves_task_in_flight() {
    check(F06, 27, "still pr after recovery", |ev| {
        ev.remove(find(ev, "task.state_changed", is_recovery));
    });
}

#[test]
fn r4_recovery_list_omits_session() {
    check(
        F06,
        28,
        "sessions_disconnected lists [], recovery changed",
        |ev| {
            let i = find(ev, "system.recovery_completed", |_| true);
            ev[i]["payload"]["sessions_disconnected"] = json!([]);
        },
    );
}

#[test]
fn auto_resume_after_crash() {
    check(F06, 29, "auto resume is not armed", |ev| {
        let i = find(ev, "task.state_changed", |e| {
            e["payload"]["trigger"] == "resume_requested"
        });
        ev[i]["actor"] = json!({"kind": "orchestrator"});
        ev[i]["payload"]["trigger"] = json!("scheduled_resume");
    });
}

#[test]
fn r6_orchestrator_unarchives_during_recovery() {
    check(
        F13,
        56,
        "written by the orchestrator, or by the recovery actor while recovery",
        |ev| {
            let i = recovery_unarchives(ev)[0];
            make_live(&mut ev[i], json!({"kind": "orchestrator"}));
        },
    );
}

#[test]
fn r6_recovery_leaves_waiting_session_archived() {
    check(
        F13,
        56,
        "session.unarchived{by: system} must be written in the same transaction",
        |ev| {
            for i in recovery_unarchives(ev).into_iter().rev() {
                ev.remove(i);
            }
        },
    );
}

#[test]
fn r6_unarchive_deferred_until_after_recovery() {
    check(F13, 56, "must be written in the same transaction", |ev| {
        let i = recovery_unarchives(ev)[0];
        let mut e = ev.remove(i);
        let done = (i..ev.len())
            .find(|&k| ev[k]["type"] == "system.recovery_completed")
            .unwrap();
        make_live(&mut e, json!({"kind": "orchestrator"}));
        let at = ev[done - 1]["recorded_at"].clone();
        retime(&mut e, &at);
        ev.insert(done, e);
    });
}

/// The validator flags the bracket; the unarchive's own writer rule refuses the same event first.
#[test]
fn r6_recovery_actor_unarchives_live() {
    check(
        F12,
        134,
        "a system unarchive is written by the orchestrator",
        |ev| {
            let i = find(ev, "session.unarchived", |e| {
                e["payload"]["by"] == "system" && e["actor"]["kind"] == "orchestrator"
            });
            ev[i]["actor"] = json!({"kind": "recovery"});
            ev[i]["provenance"] = json!("recovery");
        },
    );
}

/// Inside the bracket a system unarchive needs a waiting session (`session_unarchived`).
#[test]
fn recovery_unarchives_session_that_does_not_wait() {
    check(
        F13,
        55,
        "only when the archived session is waiting for the user",
        |ev| {
            let i = recovery_unarchives(ev)[0];
            let (a, b) = (
                ev[i - 1]["recorded_at"].clone(),
                ev[i]["recorded_at"].clone(),
            );
            ev.swap(i - 1, i);
            retime(&mut ev[i - 1], &a);
            retime(&mut ev[i], &b);
        },
    );
}
