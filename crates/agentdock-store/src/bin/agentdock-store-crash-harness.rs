//! Child process for the P2-6 hard-kill tests: `agentdock-store-crash-harness <db> <kill-point>`.
//!
//! Runs a fixed script the projector accepts (task → preparing → running → record an
//! `external_write` with a host-policy approval → approve → start → effect → succeed → verifying
//! → start a check). At `<kill-point>` it prints `READY-TO-DIE`, flushes and sleeps until the
//! parent kills it. The external side effect is a marker file `<db>.effect-<operation_id>`,
//! written strictly after the `operation.started` commit (persist then act).

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use agentdock_core::{
    idempotency_key, ApprovalId, AuthorityId, CheckId, EventEnvelope, OperationId, ProjectId,
    TaskId, Timestamp,
};
use agentdock_store::{NewEvent, OpenOptions, Store};
use serde_json::{json, Value};

const KILL_POINTS: [&str; 5] = [
    "after_operation_recorded",
    "after_approval_granted_before_start",
    "after_operation_started_before_effect",
    "after_effect_before_result",
    "during_check_running",
];

struct Script {
    store: Store,
    project: ProjectId,
    task: TaskId,
}

impl Script {
    /// One transaction with the given `(type, actor, payload)` events.
    fn commit(&self, events: &[(&str, Value, Value)]) -> Result<(), String> {
        let now = Timestamp::now().to_rfc3339_millis();
        let envelopes = events
            .iter()
            .map(|(ty, actor, payload)| {
                serde_json::from_value::<EventEnvelope>(json!({
                    "schema_version": 1,
                    "id": agentdock_core::EventId::generate().as_str(),
                    "authority_id": "local",
                    "seq": 0,
                    "occurred_at": now,
                    "recorded_at": now,
                    "project_id": self.project.as_str(),
                    "task_id": self.task.as_str(),
                    "type": ty,
                    "actor": actor,
                    "provenance": "live",
                    "redaction": {"policy_version": 1, "applied_rules": []},
                    "payload": payload,
                }))
                .map_err(|e| format!("{ty}: {e}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.store
            .transact(|tx| {
                for envelope in envelopes {
                    tx.append(NewEvent { envelope })?;
                }
                Ok(())
            })
            .map_err(|e| e.to_string())
    }
}

fn die_here(point: &str, at: &str) {
    if point != at {
        return;
    }
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "READY-TO-DIE").and_then(|()| out.flush());
    loop {
        std::thread::sleep(std::time::Duration::from_secs(60));
    }
}

fn run(db: PathBuf, point: &str) -> Result<(), String> {
    let store = Store::open(OpenOptions {
        path: db.clone(),
        authority: AuthorityId::local(),
    })
    .map_err(|e| format!("open: {e}"))?;
    let s = Script {
        store,
        project: ProjectId::generate(),
        task: TaskId::generate(),
    };
    let (user, orch) = (
        json!({"kind": "user", "id": "local-user"}),
        json!({"kind": "orchestrator"}),
    );
    let policy = json!({"kind": "policy", "id": "policy.default"});
    let (op, apr, chk) = (
        OperationId::generate(),
        ApprovalId::generate(),
        CheckId::generate(),
    );
    let target = json!({
        "description": "notify the hook",
        "endpoint": "https://example.invalid/hook",
        "content_sha256": "ab".repeat(32),
    });
    let key = target
        .as_object()
        .ok_or("target")
        .and_then(|t| idempotency_key("external_write", t).map_err(|_| "key"))?;
    let key = key.as_str();

    s.commit(&[(
        "task.created",
        user.clone(),
        json!({"objective": "crash harness", "state": "queued",
               "auto_resume_policy": {"on_quota_reset": false, "on_rate_limit": false}}),
    )])?;
    let step =
        |from: &str, to: &str, trigger: &str| json!({"from": from, "to": to, "trigger": trigger});
    s.commit(&[(
        "task.state_changed",
        orch.clone(),
        step("queued", "preparing", "scheduled"),
    )])?;
    s.commit(&[(
        "task.state_changed",
        orch.clone(),
        step("preparing", "running", "session_ready"),
    )])?;
    s.commit(&[
        (
            "operation.recorded",
            orch.clone(),
            json!({"operation_id": op.as_str(), "kind": "external_write",
                   "repeatability": "non_repeatable", "idempotency_key": key, "target": target,
                   "approval_id": apr.as_str(), "reconcile_strategy": "none"}),
        ),
        (
            "approval.requested",
            policy.clone(),
            json!({"approval_id": apr.as_str(), "source": "host_policy",
                   "operation_kind": "external_write", "operation_fingerprint": key,
                   "operation_id": op.as_str(), "title": "Notify the hook", "scope": "once",
                   "return_state": "running"}),
        ),
        (
            "task.state_changed",
            policy,
            json!({"from": "running", "to": "awaiting_approval", "trigger": "approval_requested",
                   "approval_id": apr.as_str(), "return_state": "running"}),
        ),
    ])?;
    die_here(point, "after_operation_recorded");
    s.commit(&[
        (
            "approval.resolved",
            user.clone(),
            json!({"approval_id": apr.as_str(), "state": "approved", "scope": "once"}),
        ),
        (
            "task.state_changed",
            user,
            json!({"from": "awaiting_approval", "to": "running", "trigger": "approval_resolved",
                   "approval_id": apr.as_str()}),
        ),
    ])?;
    die_here(point, "after_approval_granted_before_start");
    s.commit(&[(
        "operation.started",
        orch.clone(),
        json!({"operation_id": op.as_str(), "approval_id": apr.as_str()}),
    )])?;
    die_here(point, "after_operation_started_before_effect");
    // The effect, only after the start is committed.
    let mut marker = db.into_os_string();
    marker.push(format!(".effect-{}", op.as_str()));
    std::fs::write(&marker, b"done").map_err(|e| format!("effect: {e}"))?;
    die_here(point, "after_effect_before_result");
    s.commit(&[(
        "operation.succeeded",
        json!({"kind": "integration", "id": "hook"}),
        json!({"operation_id": op.as_str()}),
    )])?;
    s.commit(&[(
        "task.state_changed",
        orch.clone(),
        step("running", "verifying", "implementation_done"),
    )])?;
    s.commit(&[(
        "check.started",
        orch,
        json!({"check_id": chk.as_str(), "name": "cargo test", "origin": "local"}),
    )])?;
    die_here(point, "during_check_running");
    Err(format!("kill point {point} was never reached"))
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let (Some(db), Some(point)) = (args.next(), args.next().and_then(|p| p.into_string().ok()))
    else {
        eprintln!("usage: agentdock-store-crash-harness <db> <kill-point>");
        return ExitCode::from(2);
    };
    if !KILL_POINTS.contains(&point.as_str()) {
        eprintln!("unknown kill point; one of {KILL_POINTS:?}");
        return ExitCode::from(2);
    }
    match run(PathBuf::from(db), &point) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("crash harness: {e}");
            ExitCode::FAILURE
        }
    }
}
