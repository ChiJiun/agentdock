//! P2-6 property test (ADR-0003 §9 "Crash recovery", right column): for any legal prefix built by
//! a small generator (1-3 tasks, sessions, record / approve / start operations, checks), recovery
//! writes only allow-listed events inside its bracket, leaves nothing pending, unused, recorded,
//! started, running, live or in flight, and its `recovery_completed` lists exactly the entities
//! it changed. The generator proposes random actions; the store keeps only those the projector
//! accepts, so every prefix is legal by construction. Archived sessions are covered by fixture 13.

mod common;

use std::collections::BTreeSet;

use agentdock_core::{
    idempotency_key, ApprovalState, AuthorityId, EventEnvelope, OperationState, SessionState,
    Timestamp,
};
use agentdock_store::{NewEvent, Store};
use proptest::prelude::*;
use serde_json::{json, Value};

const LIVE: [SessionState; 5] = [
    SessionState::Starting,
    SessionState::Idle,
    SessionState::Active,
    SessionState::AwaitingPermission,
    SessionState::Suspended,
];

/// One candidate action; the generator picks one per step.
type Action = Box<dyn FnOnce(&mut Gen)>;

struct Gen {
    store: Store,
    project: String,
    tasks: Vec<String>,
    n: u32,
}

impl Gen {
    fn id(&mut self, prefix: &str) -> String {
        self.n += 1;
        format!("{prefix}_01JDQ9{:020}", self.n)
    }

    /// One transaction; a refusal rolls it back and the action is simply not part of the prefix.
    fn try_commit(&self, task: &str, session: Option<&str>, events: Vec<(&str, Value, Value)>) {
        let now = Timestamp::now().to_rfc3339_millis();
        let envs: Vec<EventEnvelope> = events
            .into_iter()
            .map(|(ty, actor, payload)| {
                let mut e = json!({
                    "schema_version": 1, "id": agentdock_core::EventId::generate().as_str(),
                    "authority_id": "local", "seq": 0, "occurred_at": now, "recorded_at": now,
                    "project_id": self.project, "task_id": task, "type": ty, "actor": actor,
                    "provenance": "live", "redaction": {"policy_version": 1, "applied_rules": []},
                    "payload": payload,
                });
                if let Some(s) = session {
                    e["session_id"] = json!(s);
                }
                serde_json::from_value(e).unwrap()
            })
            .collect();
        let _ = self.store.transact(|tx| {
            for envelope in envs {
                tx.append(NewEvent { envelope })?;
            }
            Ok(())
        });
    }

    fn step(&mut self, k: usize, pick: usize) {
        let (user, orch) = (
            json!({"kind": "user", "id": "u"}),
            json!({"kind": "orchestrator"}),
        );
        let adapter = json!({"kind": "adapter", "id": "claude-code"});
        let policy = json!({"kind": "policy", "id": "policy.default"});
        if k >= self.tasks.len() {
            let t = self.id("tsk");
            self.try_commit(
                &t,
                None,
                vec![(
                    "task.created",
                    user,
                    json!({
                "objective": "generated", "state": "queued",
                "auto_resume_policy": {"on_quota_reset": false, "on_rate_limit": false}}),
                )],
            );
            self.tasks.push(t);
            return;
        }
        let t = self.tasks[k].clone();
        let tid = agentdock_core::TaskId::parse(&t).unwrap();
        let Some(row) = self.store.task(&tid).unwrap() else {
            return;
        };
        let sessions = self.store.sessions_of(&tid).unwrap();
        let approvals = self.store.approvals_of(&tid).unwrap();
        let ops = self.store.operations_of(&tid).unwrap();
        let checks = self.store.checks_of(&tid).unwrap();
        let sc = |from: &str, to: &str, trigger: &str| json!({"from": from, "to": to, "trigger": trigger});
        let mut options: Vec<Action> = Vec::new();
        let st = row.state.as_str();
        let (orch2, t1) = (orch.clone(), t.clone());
        match st {
            "queued" => options.push(Box::new(move |g| {
                g.try_commit(
                    &t1,
                    None,
                    vec![(
                        "task.state_changed",
                        orch2,
                        sc("queued", "preparing", "scheduled"),
                    )],
                )
            })),
            "preparing" => options.push(Box::new(move |g| {
                g.try_commit(
                    &t1,
                    None,
                    vec![(
                        "task.state_changed",
                        orch2,
                        sc("preparing", "running", "session_ready"),
                    )],
                )
            })),
            "running" => {
                let t2 = t.clone();
                let p2 = policy.clone();
                let o3 = orch.clone();
                options.push(Box::new(move |g| {
                    let (op, apr) = (g.id("op"), g.id("apr"));
                    let target = json!({"description": "hook", "endpoint": format!("https://example.invalid/{op}"),
                                        "content_sha256": "ab".repeat(32)});
                    let key = idempotency_key("external_write", target.as_object().unwrap()).unwrap();
                    let key = key.as_str();
                    g.try_commit(&t2, None, vec![
                        ("operation.recorded", o3, json!({"operation_id": op, "kind": "external_write",
                            "repeatability": "non_repeatable", "idempotency_key": key, "target": target,
                            "approval_id": apr, "reconcile_strategy": "none"})),
                        ("approval.requested", p2.clone(), json!({"approval_id": apr, "source": "host_policy",
                            "operation_kind": "external_write", "operation_fingerprint": key,
                            "operation_id": op, "title": "hook", "scope": "once", "return_state": "running"})),
                        ("task.state_changed", p2, json!({"from": "running", "to": "awaiting_approval",
                            "trigger": "approval_requested", "approval_id": apr, "return_state": "running"})),
                    ])
                }));
                let t2 = t.clone();
                let o3 = orch.clone();
                options.push(Box::new(move |g| {
                    g.try_commit(
                        &t2,
                        None,
                        vec![(
                            "task.state_changed",
                            o3,
                            sc("running", "verifying", "implementation_done"),
                        )],
                    )
                }));
            }
            "awaiting_approval" => {
                if let Some((apr, _)) = row.awaiting.clone() {
                    let t2 = t.clone();
                    let u2 = user.clone();
                    options.push(Box::new(move |g| {
                        g.try_commit(&t2, None, vec![
                            ("approval.resolved", u2.clone(), json!({"approval_id": apr.as_str(), "state": "approved", "scope": "once"})),
                            ("task.state_changed", u2, json!({"from": "awaiting_approval", "to": "running",
                                "trigger": "approval_resolved", "approval_id": apr.as_str()})),
                        ])
                    }));
                }
            }
            "verifying" => {
                let t2 = t.clone();
                let o3 = orch.clone();
                options.push(Box::new(move |g| {
                    let chk = g.id("chk");
                    g.try_commit(
                        &t2,
                        None,
                        vec![(
                            "check.started",
                            o3,
                            json!({"check_id": chk, "name": "cargo test", "origin": "local"}),
                        )],
                    )
                }));
            }
            _ => {}
        }
        if matches!(st, "preparing" | "running") {
            let t2 = t.clone();
            let o3 = orch.clone();
            options.push(Box::new(move |g| {
                let s = g.id("ses");
                g.try_commit(&t2, Some(&s), vec![("session.created", o3,
                    json!({"role": "primary", "adapter_id": "claude-code", "launch_method": "new"}))])
            }));
        }
        for s in sessions {
            let (t2, sid, a2, u2) = (
                t.clone(),
                s.id.as_str().to_owned(),
                adapter.clone(),
                user.clone(),
            );
            match s.state {
                SessionState::Starting => options.push(Box::new(move |g| {
                    let caps = snapshot();
                    g.try_commit(&t2, Some(&sid), vec![
                        ("session.capabilities_detected", a2.clone(), caps),
                        ("session.state_changed", a2,
                            json!({"from": "starting", "to": "idle", "trigger": "session_ready", "external_session_id": "acp-1"})),
                    ])
                })),
                SessionState::Idle => options.push(Box::new(move |g| {
                    let turn = g.id("trn");
                    g.try_commit(&t2, Some(&sid), vec![
                        ("session.prompt_submitted", u2.clone(), json!({"turn_id": turn, "origin": "user", "content": {"text": "go"}})),
                        ("session.state_changed", u2, json!({"from": "idle", "to": "active", "trigger": "prompt_submitted", "turn_id": turn})),
                    ])
                })),
                _ => {}
            }
        }
        for op in ops {
            let (t2, o3) = (t.clone(), orch.clone());
            let (oid, aid) = (
                op.id.as_str().to_owned(),
                op.approval_id.as_str().to_owned(),
            );
            let granted = approvals
                .iter()
                .any(|a| a.id == op.approval_id && a.state == ApprovalState::Approved);
            match op.state {
                OperationState::Recorded if granted => options.push(Box::new(move |g| {
                    g.try_commit(
                        &t2,
                        None,
                        vec![(
                            "operation.started",
                            o3,
                            json!({"operation_id": oid, "approval_id": aid}),
                        )],
                    )
                })),
                OperationState::Started => options.push(Box::new(move |g| {
                    g.try_commit(
                        &t2,
                        None,
                        vec![(
                            "operation.succeeded",
                            json!({"kind": "integration", "id": "hook"}),
                            json!({"operation_id": oid}),
                        )],
                    )
                })),
                _ => {}
            }
        }
        for c in checks
            .into_iter()
            .filter(|c| c.state == agentdock_core::CheckState::Running)
        {
            let (t2, o3, cid) = (t.clone(), orch.clone(), c.id.as_str().to_owned());
            options.push(Box::new(move |g| {
                g.try_commit(
                    &t2,
                    None,
                    vec![(
                        "check.finished",
                        o3,
                        json!({"check_id": cid, "state": "passed", "exit_code": 0}),
                    )],
                )
            }));
        }
        if !options.is_empty() {
            let n = options.len();
            let f = options.swap_remove(pick % n);
            f(self);
        }
    }
}

/// The capability snapshot payload of fixture 01's first session.
fn snapshot() -> Value {
    let path = common::fixtures_dir().join("01-happy-path-pr.jsonl");
    let line = std::fs::read_to_string(path)
        .unwrap()
        .split('\n')
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|e| e["type"] == "session.capabilities_detected")
        .unwrap();
    line["payload"].clone()
}

/// `RECOVERY_WRITES`, checked on the stored JSON independently of the projector.
fn allow_listed(e: &Value) -> bool {
    let p = &e["payload"];
    e["actor"]["kind"] == "recovery"
        && match e["type"].as_str().unwrap() {
            "approval.resolved" => p["state"] == "invalidated",
            "operation.outcome_unknown" => p["cause"] == "host_crash",
            "operation.abandoned" => p["reason"] == "host_recovery",
            "check.finished" => p["state"] == "outcome_unknown",
            "session.state_changed" => p["to"] == "disconnected" && p["trigger"] == "host_recovery",
            "task.state_changed" => {
                p["to"] == "interrupted"
                    && p["interruption"]["reason"] == "host_crashed"
                    && p["interruption"]["auto_resume_armed"] == false
            }
            "session.unarchived" => p["by"] == "system",
            "system.recovery_started" | "system.recovery_completed" => true,
            _ => false,
        }
}

fn run(actions: &[(usize, usize)]) -> Result<(), TestCaseError> {
    let dir = common::temp_dir();
    let mut g = Gen {
        store: Store::open(common::opts(&dir)).unwrap(),
        project: "prj_01JDQ9000000000000000000P1".to_owned(),
        tasks: Vec::new(),
        n: 0,
    };
    for &(k, pick) in actions {
        g.step(k, pick);
    }
    let store = g.store;
    let local = AuthorityId::local();
    let head = store.head_seq(&local).unwrap();
    let report = store.recover(Timestamp::now()).unwrap();
    let bracket: Vec<Value> = store
        .events_after(&local, head, usize::MAX)
        .unwrap()
        .into_iter()
        .map(|e| serde_json::to_value(e).unwrap())
        .collect();

    // 1. Only allow-listed recovery events, inside one bracket (or nothing at all).
    prop_assert_eq!(bracket.is_empty(), report.is_empty());
    if let (Some(first), Some(last)) = (bracket.first(), bracket.last()) {
        prop_assert_eq!(&first["type"], "system.recovery_started");
        prop_assert_eq!(&last["type"], "system.recovery_completed");
    }
    for e in &bracket {
        prop_assert!(allow_listed(e), "not allow-listed: {}", e);
    }

    // 2. A safe stop.
    for t in store.tasks().unwrap() {
        prop_assert!(
            !t.state.is_in_flight(),
            "task {} still {}",
            t.id,
            t.state.as_str()
        );
        for s in store.sessions_of(&t.id).unwrap() {
            prop_assert!(
                !LIVE.contains(&s.state),
                "session {} still {}",
                s.id,
                s.state.as_str()
            );
        }
        for a in store.approvals_of(&t.id).unwrap() {
            prop_assert!(a.state != ApprovalState::Pending);
            prop_assert!(
                a.state != ApprovalState::Approved || a.consumed,
                "unused grant {}",
                a.id
            );
        }
        for o in store.operations_of(&t.id).unwrap() {
            prop_assert!(!matches!(
                o.state,
                OperationState::Recorded | OperationState::Started
            ));
        }
        for c in store.checks_of(&t.id).unwrap() {
            prop_assert!(c.state != agentdock_core::CheckState::Running);
        }
    }

    // 3. The completed lists, as sets, are exactly what the bracket changed.
    if let Some(done) = bracket.last() {
        let changed = |ty: &str, key: Option<&str>, routed: &str| -> BTreeSet<String> {
            bracket
                .iter()
                .filter(|e| e["type"] == ty)
                .map(|e| match key {
                    Some(k) => e["payload"][k].as_str().unwrap().to_owned(),
                    None => e[routed].as_str().unwrap().to_owned(),
                })
                .collect()
        };
        let listed = |key: &str| -> BTreeSet<String> {
            done["payload"][key]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect()
        };
        prop_assert_eq!(
            listed("tasks_interrupted"),
            changed("task.state_changed", None, "task_id")
        );
        prop_assert_eq!(
            listed("sessions_disconnected"),
            changed("session.state_changed", None, "session_id")
        );
        prop_assert_eq!(
            listed("approvals_invalidated"),
            changed("approval.resolved", Some("approval_id"), "")
        );
        prop_assert_eq!(
            listed("operations_marked_unknown"),
            changed("operation.outcome_unknown", Some("operation_id"), "")
        );
        prop_assert_eq!(
            listed("operations_abandoned"),
            changed("operation.abandoned", Some("operation_id"), "")
        );
        prop_assert_eq!(
            listed("checks_marked_unknown"),
            changed("check.finished", Some("check_id"), "")
        );
    }

    // A second recovery is a no-op.
    let after = store.head_seq(&local).unwrap();
    prop_assert!(store.recover(Timestamp::now()).unwrap().is_empty());
    prop_assert_eq!(store.head_seq(&local).unwrap(), after);
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn recovery_reaches_a_safe_stop(actions in prop::collection::vec((0usize..3, 0usize..8), 0..30)) {
        run(&actions)?;
    }
}
