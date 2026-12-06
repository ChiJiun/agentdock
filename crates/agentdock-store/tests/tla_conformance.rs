//! Runtime conformance tests for the TLA+ approval pilot
//! (`docs/verification/tla/AgentDockApproval.tla` in the pilot worktree).
//!
//! Model-to-runtime mapping used here:
//! - `GrantApproval` / `Start`: host-policy approval fingerprint is the
//!   operation `idempotency_key`; `operation.started` consumes it once.
//! - `ChangeHead`: a later clean checkpoint (for `git_push`) or a later
//!   published head (for `pr_merge`) makes an earlier approval stale.
//! - `Claim` / `AtMostOneOwner`: the store transaction is the claim; two
//!   writers cannot both record or start the same non-repeatable identity.
//! - `Crash` / `Reconcile`: a started operation becomes `outcome_unknown`;
//!   no start may bypass reconciliation, and a completed identity is not
//!   replayed.
//! - `RecordEvidence`: CI evidence is phase-bound; a merge may start only
//!   with passed CI evidence from the current `ci` entry.

mod common;

use std::sync::{Arc, Barrier};

use agentdock_core::{idempotency_key, EventEnvelope, OperationState, TaskId};
use agentdock_store::{Error, NewEvent, Store};
use serde_json::{json, Value};

type Ev = Vec<Value>;

const F01: &str = "01-happy-path-pr.jsonl";
const F06: &str = "06-crash-unknown-push.jsonl";
const F09: &str = "09-pr-ci-edges.jsonl";

fn load(name: &str) -> Ev {
    std::fs::read_to_string(common::fixtures_dir().join(name))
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

fn first(ev: &[Value], ty: &str) -> usize {
    find(ev, ty, |_| true)
}

fn op_event(ev: &[Value], oid: &str, ty: &str) -> usize {
    find(ev, ty, |e| e["payload"]["operation_id"] == oid)
}

fn s(v: &Value) -> String {
    v.as_str().unwrap().to_owned()
}

fn zid(prefix: &str, n: u32) -> String {
    format!("{prefix}_ZZZZZZZZZZZZZZZZZZZZZZZZ{n:02}")
}

fn retime(e: &mut Value, at: &Value) {
    e["occurred_at"] = at.clone();
    e["recorded_at"] = at.clone();
}

fn clone_ev(e: &Value, n: u32, at: Option<&Value>) -> Value {
    let mut c = e.clone();
    c["id"] = json!(zid("evt", n));
    if let Some(at) = at {
        retime(&mut c, at);
    }
    c
}

fn key(kind: &str, target: &Value) -> String {
    idempotency_key(kind, target.as_object().unwrap())
        .unwrap()
        .as_str()
        .to_owned()
}

/// Replays the (renumbered) stream; the 1-based seq and message of the first refusal.
fn first_rejection(ev: &mut Ev) -> Option<(u64, String)> {
    for (i, e) in ev.iter_mut().enumerate() {
        e["seq"] = json!(i + 1);
    }
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    for e in ev.iter() {
        let seq = e["seq"].as_u64().unwrap();
        let env: EventEnvelope = match serde_json::from_value(e.clone()) {
            Ok(env) => env,
            Err(err) => return Some((seq, format!("decode: {err}"))),
        };
        match store.replay_fixture_event(env) {
            Ok(()) => {}
            Err(Error::Rejected(m)) => return Some((seq, m)),
            Err(other) => panic!("seq {seq}: not a rejection: {other:?}"),
        }
    }
    None
}

fn assert_rejected_at(ev: &mut Ev, seq: u64, want: &str) {
    match first_rejection(ev) {
        Some((at, msg)) => assert!(
            at == seq && msg.contains(want),
            "rejected seq {at} with {msg:?}; want seq {seq} containing {want:?}"
        ),
        None => panic!("accepted; want seq {seq} containing {want:?}"),
    }
}

fn append_value(store: &Store, e: &Value) -> Result<(), Error> {
    let mut envelope: EventEnvelope = serde_json::from_value(e.clone()).unwrap();
    envelope.seq = 0;
    store.transact(|tx| tx.append(NewEvent { envelope }).map(|_| ()))
}

/// `NoStaleApprovalStart`: approval was granted for head A; the host then
/// observes head B in a clean checkpoint. The old approval must not start.
#[test]
fn tla_stale_approval_after_head_change_is_rejected() {
    let mut ev = load(F01);
    let rec = find(&ev, "operation.recorded", |e| {
        e["payload"]["kind"] == "git_push"
    });
    let oid = s(&ev[rec]["payload"]["operation_id"]);
    let start = op_event(&ev, &oid, "operation.started");
    let checkpoint = (0..start)
        .rev()
        .find(|&i| ev[i]["type"] == "task.checkpoint_recorded")
        .unwrap();
    let at = ev[start]["recorded_at"].clone();
    let mut changed_head = clone_ev(&ev[checkpoint], 1, Some(&at));
    changed_head["payload"]["checkpoint_id"] = json!(zid("cpt", 1));
    changed_head["payload"]["worktree"]["head_sha"] = json!("9".repeat(40));
    changed_head["payload"]["open_operation_ids"] = json!([oid]);
    ev.insert(start, changed_head);

    assert_rejected_at(
        &mut ev,
        (start + 2) as u64,
        "git_push expected_sha must equal the head_sha",
    );
}

/// `GrantApproval` is bound to the exact operation identity: changing
/// `expected_sha` changes the idempotency key, so the old fingerprint no
/// longer names the recorded operation.
#[test]
fn tla_approval_fingerprint_binds_operation_identity() {
    let mut ev = load(F01);
    let rec = find(&ev, "operation.recorded", |e| {
        e["payload"]["kind"] == "git_push"
    });
    ev[rec]["payload"]["target"]["expected_sha"] = json!("9".repeat(40));
    let changed_key = key("git_push", &ev[rec]["payload"]["target"]);
    ev[rec]["payload"]["idempotency_key"] = json!(changed_key);

    assert_rejected_at(
        &mut ev,
        (rec + 2) as u64,
        "operation_kind/operation_fingerprint must equal the operation's kind/idempotency_key",
    );
}

/// `AtMostOneOwner`: two integrators race to start the same approved
/// operation. The append transaction admits exactly one start and consumes
/// the approval once.
#[test]
fn tla_concurrent_starts_have_at_most_one_owner() {
    let ev = load(F01);
    let rec = find(&ev, "operation.recorded", |e| {
        e["payload"]["kind"] == "git_push"
    });
    let oid = s(&ev[rec]["payload"]["operation_id"]);
    let start = op_event(&ev, &oid, "operation.started");

    let dir = common::temp_dir();
    let store = Arc::new(Store::open(common::opts(&dir)).unwrap());
    for e in &ev[..start] {
        append_value(&store, e).unwrap();
    }

    let barrier = Arc::new(Barrier::new(2));
    let writers: Vec<_> = (1..=2u32)
        .map(|n| {
            let (store, barrier) = (Arc::clone(&store), Arc::clone(&barrier));
            let mut started = clone_ev(&ev[start], n, None);
            started["seq"] = json!(0);
            std::thread::spawn(move || {
                barrier.wait();
                append_value(&store, &started)
            })
        })
        .collect();
    let results: Vec<_> = writers.into_iter().map(|w| w.join().unwrap()).collect();
    assert_eq!(
        results.iter().filter(|r| r.is_ok()).count(),
        1,
        "{results:?}"
    );
    let refused = results.into_iter().find_map(|r| r.err()).unwrap();
    match refused {
        Error::Rejected(m) => assert!(m.contains("executes at most once"), "{m}"),
        other => panic!("not a rejection: {other:?}"),
    }

    let task = TaskId::parse(ev[0]["task_id"].as_str().unwrap()).unwrap();
    let ops = store.operations_of(&task).unwrap();
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0].state, OperationState::Started);
    let approvals = store.approvals_of(&task).unwrap();
    assert_eq!(approvals.iter().filter(|a| a.consumed).count(), 1);
}

/// `NoStartFromUnknown`: after crash recovery marks a started push
/// `outcome_unknown`, an orchestrator start for the same operation is
/// refused until reconciliation resolves the effect.
#[test]
fn tla_no_start_from_unknown_before_reconcile() {
    let mut ev = load(F06);
    let unknown = first(&ev, "operation.outcome_unknown");
    let oid = s(&ev[unknown]["payload"]["operation_id"]);
    let started = op_event(&ev, &oid, "operation.started");
    let recovered = first(&ev, "system.recovery_completed");
    let at = ev[recovered]["recorded_at"].clone();
    let retry = clone_ev(&ev[started], 1, Some(&at));
    ev.insert(recovered + 1, retry);

    assert_rejected_at(&mut ev, (recovered + 2) as u64, "executes at most once");
}

/// `NoCompletedReplay`: once reconciliation proves the push applied, the
/// same operation id cannot be started again.
#[test]
fn tla_no_replay_after_reconciled_applied() {
    let mut ev = load(F06);
    let reconciled = first(&ev, "operation.reconciled");
    let oid = s(&ev[reconciled]["payload"]["operation_id"]);
    let started = op_event(&ev, &oid, "operation.started");
    let at = ev[reconciled]["recorded_at"].clone();
    let replay = clone_ev(&ev[started], 1, Some(&at));
    ev.insert(reconciled + 1, replay);

    assert_rejected_at(&mut ev, (reconciled + 2) as u64, "executes at most once");
}

/// `NoCompletedReplay` by identity: a completed non-repeatable identity
/// cannot be recorded again under a new operation id, even with new
/// description wording.
#[test]
fn tla_completed_identity_is_not_recorded_again() {
    let mut ev = load(F01);
    let rec = find(&ev, "operation.recorded", |e| {
        e["payload"]["kind"] == "git_push"
    });
    let oid = s(&ev[rec]["payload"]["operation_id"]);
    let done = op_event(&ev, &oid, "operation.succeeded");
    let at = ev[done]["recorded_at"].clone();
    let mut again = clone_ev(&ev[rec], 1, Some(&at));
    again["payload"]["operation_id"] = json!(zid("op", 1));
    again["payload"]["approval_id"] = json!(zid("apr", 1));
    again["payload"]["target"]["description"] = json!("push agentdock/0001 to origin (again)");
    ev.insert(done + 1, again);

    assert_rejected_at(
        &mut ev,
        (done + 2) as u64,
        "(succeeded); non-repeatable work must not be redone",
    );
}

/// `NoStartWithoutCurrentEvidence`: CI evidence from the current `ci`
/// entry must pass before a merge starts. A failed current CI check blocks
/// the merge start itself, not only the later completion transition.
#[test]
fn tla_pr_merge_start_requires_current_ci_evidence() {
    let mut ev = load(F09);
    let merge = find(&ev, "operation.recorded", |e| {
        e["payload"]["kind"] == "pr_merge"
    });
    let oid = s(&ev[merge]["payload"]["operation_id"]);
    let start = op_event(&ev, &oid, "operation.started");
    let ci = (0..merge)
        .rev()
        .find(|&i| ev[i]["type"] == "check.finished" && ev[i]["payload"]["state"] == "passed")
        .unwrap();
    ev[ci]["payload"]["state"] = json!("failed");
    ev[ci]["payload"]["exit_code"] = json!(1);

    assert_rejected_at(
        &mut ev,
        (start + 1) as u64,
        "pr_merge cannot start without current CI evidence",
    );
}
