//! P2-5b: write-time lifecycle and actor rules.
//!
//! The first group ports `validate_fixtures.py` mutations (`_m_<name>`, same names) to Rust: the
//! fixture is edited the same way and the store must refuse the event the validator flags, with a
//! message naming the rule. The second group covers the validator's remaining `self.err` branches
//! of the approval / operation / check / checkpoint handlers (packet §4 "Completeness rule") and
//! the session rules with small edits of the same fixtures. Fixture 12 is replayed from its
//! `predelete/` copy (no deletion yet), like `contract_fixtures.rs`.

mod common;

use std::sync::{Arc, Barrier};

use agentdock_core::{acp_permission_fingerprint, idempotency_key, EventEnvelope};
use agentdock_store::{Error, NewEvent, Store};
use serde_json::{json, Value};

type Ev = Vec<Value>;

fn load(name: &str) -> Ev {
    let dir = common::fixtures_dir();
    let path = if name.starts_with("12-") {
        dir.join("predelete").join(name)
    } else {
        dir.join(name)
    };
    std::fs::read_to_string(&path)
        .unwrap()
        .split('\n')
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn find_nth(ev: &[Value], ty: &str, pred: impl Fn(&Value) -> bool, nth: isize) -> usize {
    let hits: Vec<usize> = (0..ev.len())
        .filter(|&i| ev[i]["type"] == ty && pred(&ev[i]))
        .collect();
    let k = if nth < 0 {
        hits.len() as isize + nth
    } else {
        nth
    };
    *hits
        .get(usize::try_from(k).unwrap())
        .unwrap_or_else(|| panic!("no {ty} #{nth}"))
}

fn find(ev: &[Value], ty: &str, pred: impl Fn(&Value) -> bool) -> usize {
    find_nth(ev, ty, pred, 0)
}

fn first(ev: &[Value], ty: &str) -> usize {
    find(ev, ty, |_| true)
}

fn next_of(ev: &[Value], ty: &str, start: usize) -> usize {
    (start..ev.len()).find(|&k| ev[k]["type"] == ty).unwrap()
}

fn op_event(ev: &[Value], oid: &str, ty: &str) -> usize {
    find(ev, ty, |e| e["payload"]["operation_id"] == oid)
}

fn s(v: &Value) -> String {
    v.as_str().unwrap().to_owned()
}

/// `{prefix}_ZZZZZZZZZZZZZZZZZZZZZZZZ{n:02}`, the ids the validator's mutations invent.
fn zid(prefix: &str, n: u32) -> String {
    format!("{prefix}_ZZZZZZZZZZZZZZZZZZZZZZZZ{n:02}")
}

fn retime(e: &mut Value, at: &Value) {
    e["occurred_at"] = at.clone();
    e["recorded_at"] = at.clone();
}

/// `_clone`: a copy with a new event id (and optionally new timestamps).
fn clone_ev(e: &Value, n: u32, at: Option<&Value>) -> Value {
    let mut c = e.clone();
    c["id"] = json!(zid("evt", n));
    if let Some(at) = at {
        retime(&mut c, at);
    }
    c
}

/// `_new_event`: routing and timestamps of `ev[r]`, new id, type, actor and payload.
fn new_event(ev: &[Value], r: usize, ty: &str, actor: Value, payload: Value, n: u32) -> Value {
    let mut e = json!({});
    for k in [
        "schema_version",
        "authority_id",
        "occurred_at",
        "recorded_at",
        "project_id",
        "task_id",
        "redaction",
    ] {
        if let Some(v) = ev[r].get(k) {
            e[k] = v.clone();
        }
    }
    let provenance = if actor["kind"] == "recovery" {
        "recovery"
    } else {
        "live"
    };
    e["id"] = json!(zid("evt", n));
    e["seq"] = json!(0);
    e["type"] = json!(ty);
    e["actor"] = actor;
    e["provenance"] = json!(provenance);
    e["payload"] = payload;
    e
}

fn remove(v: &mut Value, key: &str) {
    v.as_object_mut().unwrap().remove(key);
}

/// Swap two events but keep each position's timestamps (recorded_at must not go backwards).
fn swap_keep_time(ev: &mut Ev, i: usize, j: usize) {
    let (ti, tj) = (ev[i]["recorded_at"].clone(), ev[j]["recorded_at"].clone());
    ev.swap(i, j);
    retime(&mut ev[i], &ti);
    retime(&mut ev[j], &tj);
}

fn key(kind: &str, target: &Value) -> String {
    idempotency_key(kind, target.as_object().unwrap())
        .unwrap()
        .as_str()
        .to_owned()
}

fn user() -> Value {
    json!({"kind": "user", "id": "local-user"})
}
fn orch() -> Value {
    json!({"kind": "orchestrator"})
}
fn recovery() -> Value {
    json!({"kind": "recovery"})
}
fn policy() -> Value {
    json!({"kind": "policy", "id": "policy.default"})
}
fn adapter() -> Value {
    json!({"kind": "adapter", "id": "claude-code"})
}

/// Replays the (renumbered) stream; the 1-based seq and message of the first refusal.
fn first_rejection(ev: &mut Ev) -> Option<(u64, String)> {
    for (i, e) in ev.iter_mut().enumerate() {
        e["seq"] = json!(i + 1);
    }
    let dir = common::temp_dir();
    let opts = common::opts(&dir);
    common::seed_db(&opts.path);
    let store = Store::open(opts).unwrap();
    let (mut seq, mut undecodable) = (0, None);
    let decoded = ev.iter().map_while(|e| {
        seq = e["seq"].as_u64().unwrap();
        serde_json::from_value::<EventEnvelope>(e.clone())
            .map_err(|err| undecodable = Some(format!("decode: {err}")))
            .ok()
    });
    match store.replay_fixture_events(decoded) {
        Ok(()) => undecodable.map(|m| (seq, m)),
        Err(Error::Rejected(m)) => Some((seq, m)),
        Err(other) => panic!("seq {seq}: not a rejection: {other:?}"),
    }
}

/// Applies `edit` to `fixture`, replays it, and requires the first refusal at `seq` naming `want`.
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

const F01: &str = "01-happy-path-pr.jsonl";
const F04: &str = "04-disconnect-resume-reattach.jsonl";
const F05: &str = "05-quota-interrupt-auto-resume.jsonl";
const F06: &str = "06-crash-unknown-push.jsonl";
const F07: &str = "07-crash-pending-approval-load.jsonl";
const F08: &str = "08-review-loop-pause-children.jsonl";
const F09: &str = "09-pr-ci-edges.jsonl";
const F10: &str = "10-prepare-pause-abandon.jsonl";
const F11: &str = "11-push-denied-abandon-supersede.jsonl";
const F12: &str = "12-session-edge-cases.jsonl";
const F13: &str = "13-crash-archived-sessions.jsonl";
const F14: &str = "14-harness-additions.jsonl";

// ---------------------------------------------------------------------------------------------
// Ported validate_fixtures.py mutations. Seqs are the validator's (its first error for the
// mutated stream); the message is Rust's.

#[test]
fn e13_policy_approves_merge() {
    check(
        F09,
        69,
        "approval for pr_merge can only be granted by the user",
        |ev| {
            let i = find(ev, "operation.recorded", |e| {
                e["payload"]["kind"] == "pr_merge"
            });
            let aid = ev[i]["payload"]["approval_id"].clone();
            let j = find(ev, "approval.resolved", |e| {
                e["payload"]["approval_id"] == aid
            });
            let p = json!({"kind": "policy", "id": "auto-merge-rule"});
            ev[j]["actor"] = p.clone();
            ev[j]["payload"]["policy_rule_id"] = json!("auto_merge_when_green");
            ev[j + 1]["actor"] = p;
        },
    );
}

#[test]
fn b3a_policy_approves_acp_merge() {
    check(
        F01,
        15,
        "approval classified pr_merge can only be granted by the user",
        |ev| {
            let i = find(ev, "approval.requested", |e| {
                e["payload"]["source"] == "acp_permission"
            });
            ev[i]["payload"]["classified_kind"] = json!("pr_merge");
            let aid = ev[i]["payload"]["approval_id"].clone();
            let j = find(ev, "approval.resolved", |e| {
                e["payload"]["approval_id"] == aid
            });
            for e in &mut ev[j..j + 3] {
                e["actor"] = json!({"kind": "policy", "id": "auto-approve"});
            }
            ev[j]["payload"]["policy_rule_id"] = json!("allow_all_tools");
        },
    );
}

#[test]
fn r6_approval_resolved_routed_to_other_task() {
    check(
        F09,
        138,
        "task_id of the event is not the task of the approval it names",
        |ev| {
            let i = (0..ev.len())
                .rev()
                .find(|&k| {
                    ev[k]["type"] == "approval.resolved" && ev[k].get("session_id").is_none()
                })
                .unwrap();
            let other = ev[..i]
                .iter()
                .find(|e| e["type"] == "task.created" && e["task_id"] != ev[i]["task_id"])
                .unwrap()
                .clone();
            ev[i]["task_id"] = other["task_id"].clone();
            ev[i]["project_id"] = other["project_id"].clone();
        },
    );
}

#[test]
fn n6a_approval_of_other_task() {
    check(
        F09,
        67,
        "host_policy approval must follow operation.recorded of the same task",
        |ev| {
            let i = find(ev, "operation.recorded", |e| {
                e["payload"]["kind"] == "pr_merge"
            });
            ev[i + 1]["task_id"] = ev[0]["task_id"].clone();
        },
    );
}

#[test]
fn n4_second_blocking_approval() {
    check(F01, 13, "already pending and blocking", |ev| {
        let i = find(ev, "approval.requested", |e| {
            e["payload"]["source"] == "acp_permission"
        });
        let mut c = clone_ev(&ev[i], 1, None);
        let title = s(&c["payload"]["title"]);
        c["payload"]["approval_id"] = json!(zid("apr", 1));
        c["payload"]["acp"]["tool_call_id"] = json!("call-zz");
        c["payload"]["operation_fingerprint"] =
            json!(acp_permission_fingerprint("call-zz", &title).as_str());
        ev.insert(i + 1, c);
    });
}

#[test]
fn e5_review_approval_blocks() {
    check(
        F12,
        92,
        "is non-blocking and must not carry return_state",
        |ev| {
            let i = find(ev, "approval.requested", |e| {
                e["payload"]["source"] == "acp_permission"
                    && e["payload"].get("return_state").is_none()
            });
            ev[i]["payload"]["return_state"] = json!("running");
        },
    );
}

#[test]
fn r6_adapter_records_operation() {
    check(
        F01,
        38,
        "operation.recorded is written by the orchestrator, not adapter",
        |ev| {
            let i = first(ev, "operation.recorded");
            ev[i]["actor"] =
                ev.iter().find(|e| e["actor"]["kind"] == "adapter").unwrap()["actor"].clone();
        },
    );
}

#[test]
fn e2b_supersede_recorded_op() {
    check(
        F01,
        39,
        "(recorded); non-repeatable work must not be redone",
        |ev| {
            let i = first(ev, "operation.recorded");
            let mut c = clone_ev(&ev[i], 1, None);
            c["payload"]["supersedes_operation_id"] = ev[i]["payload"]["operation_id"].clone();
            c["payload"]["operation_id"] = json!(zid("op", 1));
            c["payload"]["approval_id"] = json!(zid("apr", 1));
            ev.insert(i + 1, c);
        },
    );
}

/// `_insert_same_identity`: a new operation whose target differs only in its description.
fn insert_same_identity(ev: &mut Ev, kind: &str, after: usize, supersede: bool) {
    let i = find(ev, "operation.recorded", |e| e["payload"]["kind"] == kind);
    let at = ev[after]["recorded_at"].clone();
    let mut rec = clone_ev(&ev[i], 1, Some(&at));
    let old = rec["payload"]["operation_id"].clone();
    rec["payload"]["operation_id"] = json!(zid("op", 1));
    rec["payload"]["approval_id"] = json!(zid("apr", 1));
    let desc = format!(
        "{} (re-requested with new wording)",
        s(&rec["payload"]["target"]["description"])
    );
    rec["payload"]["target"]["description"] = json!(desc);
    rec["payload"]["idempotency_key"] = json!(key(kind, &rec["payload"]["target"]));
    if supersede {
        rec["payload"]["supersedes_operation_id"] = old;
    }
    ev.insert(after + 1, rec);
}

#[test]
fn b1a_duplicate_pr_create_new_description() {
    check(
        F01,
        52,
        "(succeeded); non-repeatable work must not be redone",
        |ev| {
            let i = find(ev, "operation.recorded", |e| {
                e["payload"]["kind"] == "pr_create"
            });
            let oid = s(&ev[i]["payload"]["operation_id"]);
            let after = op_event(ev, &oid, "operation.succeeded");
            insert_same_identity(ev, "pr_create", after, false);
        },
    );
}

#[test]
fn b1b_repush_after_applied_new_description() {
    check(
        F06,
        33,
        "(reconciled_applied); non-repeatable work must not be redone",
        |ev| {
            let after = find(ev, "task.state_changed", |e| {
                e["payload"]["trigger"] == "resume_phase_restored"
            });
            insert_same_identity(ev, "git_push", after, true);
        },
    );
}

#[test]
fn e9_push_during_review() {
    check(
        F10,
        67,
        "cannot record git_push while task is review",
        |ev| {
            let j = ev.len() - 1;
            let task = ev[j]["task_id"].clone();
            let target = json!({"description": "push from review", "remote": "origin",
            "ref": "refs/heads/agentdock/e", "expected_sha": "1".repeat(40)});
            let mut e = new_event(
                ev,
                j,
                "operation.recorded",
                orch(),
                json!({"operation_id": zid("op", 1), "kind": "git_push",
                "repeatability": "non_repeatable", "idempotency_key": key("git_push", &target),
                "target": target, "approval_id": zid("apr", 1),
                "reconcile_strategy": "remote_ref_compare"}),
                1,
            );
            e["task_id"] = task;
            ev.push(e);
        },
    );
}

/// The validator's own first error on this stream is the T35 transition at 132 (it keeps going
/// and also reports the start at 134); the store stops at the first refusal. The start-state
/// rule itself is `start_while_task_awaits_approval` below.
#[test]
fn e1_start_after_crash() {
    check(F11, 132, "T35: condition NoOpenOperations failed", |ev| {
        let i = find(ev, "operation.abandoned", |e| {
            e["payload"]["reason"] == "host_recovery"
        });
        let oid = s(&ev[i]["payload"]["operation_id"]);
        let aid = ev[op_event(ev, &oid, "operation.recorded")]["payload"]["approval_id"].clone();
        ev.retain(|e| {
            !(e["actor"]["kind"] == "recovery"
                && (e["type"] == "operation.abandoned" || e["type"] == "approval.resolved"))
        });
        let j = find_nth(ev, "system.recovery_completed", |_| true, -1);
        ev[j]["payload"]["operations_abandoned"] = json!([]);
        ev[j]["payload"]["approvals_invalidated"] = json!([]);
        let e = new_event(
            ev,
            j - 1,
            "operation.started",
            orch(),
            json!({"operation_id": oid, "approval_id": aid}),
            1,
        );
        ev.insert(j + 1, e);
    });
}

#[test]
fn rerun_push_after_crash() {
    check(F06, 32, "executes at most once", |ev| {
        let i = first(ev, "operation.reconciled");
        let op = s(&ev[i]["payload"]["operation_id"]);
        let started = op_event(ev, &op, "operation.started");
        let mut c = ev[started].clone();
        c["id"] = json!("evt_ZZZZZZZZZZZZZZZZZZZZZZZZZZ");
        let at = ev[i]["recorded_at"].clone();
        retime(&mut c, &at);
        ev.insert(i + 1, c);
    });
}

#[test]
fn n6b_start_after_expiry() {
    check(F01, 43, "an expired grant authorizes nothing", |ev| {
        let i = find(ev, "approval.requested", |e| {
            e["payload"]["source"] == "host_policy"
        });
        ev[i]["payload"]["expires_at"] = ev[i]["recorded_at"].clone();
    });
}

#[test]
fn n6c_policy_starts_operation() {
    check(
        F01,
        43,
        "operations are started by the orchestrator, not policy",
        |ev| {
            let i = first(ev, "operation.started");
            ev[i]["actor"] = policy();
        },
    );
}

#[test]
fn r5_push_after_checkpoint_without_worktree() {
    check(
        F01,
        44,
        "the latest task.checkpoint_recorded must carry a worktree",
        |ev| {
            let push = s(&ev[find(ev, "operation.recorded", |e| {
                e["payload"]["kind"] == "git_push"
            })]["payload"]["operation_id"]);
            let i = op_event(ev, &push, "operation.started");
            let through = ev[i - 1]["seq"].clone();
            let e = new_event(
                ev,
                i - 1,
                "task.checkpoint_recorded",
                orch(),
                json!({"checkpoint_id": zid("cpt", 1), "phase": "pr", "through_seq": through,
                    "open_operation_ids": [], "pending_approval_ids": []}),
                1,
            );
            ev.insert(i, e);
        },
    );
}

#[test]
fn n3b_push_other_than_checkpoint_head() {
    check(
        F01,
        43,
        "git_push expected_sha must equal the head_sha",
        |ev| {
            let push = s(&ev[find(ev, "operation.recorded", |e| {
                e["payload"]["kind"] == "git_push"
            })]["payload"]["operation_id"]);
            let k = op_event(ev, &push, "operation.started");
            let c = (0..k)
                .rev()
                .find(|&i| ev[i]["type"] == "task.checkpoint_recorded")
                .unwrap();
            ev[c]["payload"]["worktree"]["head_sha"] = json!("9".repeat(40));
        },
    );
}

#[test]
fn n3c_merge_other_than_pushed_head() {
    check(
        F09,
        71,
        "pr_merge expected_sha must equal the PR head",
        |ev| {
            let i = find(ev, "operation.recorded", |e| {
                e["payload"]["kind"] == "pr_merge"
            });
            ev[i]["payload"]["target"]["expected_sha"] = json!("8".repeat(40));
            let k = key("pr_merge", &ev[i]["payload"]["target"]);
            ev[i]["payload"]["idempotency_key"] = json!(k);
            ev[i + 1]["payload"]["operation_fingerprint"] = json!(k);
        },
    );
}

#[test]
fn r4_adapter_reports_operation_result() {
    check(
        F06,
        39,
        "operation.succeeded is reported by the orchestrator or integration that ran it, not adapter",
        |ev| {
            let i = first(ev, "operation.succeeded");
            ev[i]["actor"] = adapter();
        },
    );
}

#[test]
fn r4_adapter_reports_check_result() {
    check(
        F01,
        25,
        "check results are reported by the orchestrator or integration, not adapter",
        |ev| {
            let i = first(ev, "check.finished");
            ev[i]["actor"] = adapter();
        },
    );
}

#[test]
fn b5_kill_started_merge() {
    check(F09, 72, "a started pr_merge cannot be killed", |ev| {
        let oid = s(&ev[find(ev, "operation.recorded", |e| {
            e["payload"]["kind"] == "pr_merge"
        })]["payload"]["operation_id"]);
        let k = op_event(ev, &oid, "operation.succeeded");
        ev[k]["type"] = json!("operation.outcome_unknown");
        ev[k]["actor"] = orch();
        ev[k]["payload"] = json!({"operation_id": oid, "cause": "killed"});
        ev[k + 1]["actor"] = user();
        ev[k + 1]["payload"] = json!({"from": "ci", "to": "cancelled", "trigger": "user_cancel"});
    });
}

/// The validator reports both rules on this event; the reason check comes first in both.
#[test]
fn abandon_while_approval_pending() {
    check(
        F11,
        21,
        "reason approval_denied but the approval is pending",
        |ev| {
            let i = find(ev, "operation.abandoned", |e| {
                e["payload"]["reason"] == "approval_denied"
            });
            ev.swap(i - 1, i);
        },
    );
}

#[test]
fn n6d_probe_less_reconcile_finding() {
    check(
        F11,
        96,
        "the only possible finding is undeterminable",
        |ev| {
            let i = first(ev, "operation.reconciled");
            let oid = s(&ev[i]["payload"]["operation_id"]);
            let r = op_event(ev, &oid, "operation.recorded");
            ev[r]["payload"]["reconcile_strategy"] = json!("none");
        },
    );
}

/// Moving the request to the other session makes it arrive while that session is idle; the
/// validator reports that at 13 too. The S10 rule itself is `permission_names_other_sessions_approval`.
#[test]
fn r6_permission_of_other_session() {
    check(
        F13,
        13,
        "ACP permission requests arrive during an active turn",
        |ev| {
            let i = find(ev, "session.state_changed", |e| {
                e["payload"]["trigger"] == "permission_requested"
            });
            let (aid, sid, tid) = (
                ev[i]["payload"]["approval_id"].clone(),
                ev[i]["session_id"].clone(),
                ev[i]["task_id"].clone(),
            );
            let other = ev[..i]
                .iter()
                .find(|e| {
                    e["type"] == "session.created" && e["task_id"] == tid && e["session_id"] != sid
                })
                .unwrap()["session_id"]
                .clone();
            for e in ev.iter_mut() {
                if (e["type"] == "approval.requested" || e["type"] == "approval.resolved")
                    && e["payload"]["approval_id"] == aid
                {
                    e["session_id"] = other.clone();
                }
            }
        },
    );
}

/// As above: the moved request arrives while the session awaits permission (validator: same
/// event first). The S09/S14 rule itself is `session_resumes_with_second_pending_approval`.
#[test]
fn r6_session_leaves_with_second_pending_approval() {
    check(
        F13,
        16,
        "ACP permission requests arrive during an active turn",
        |ev| {
            let first_resolved = find(ev, "session.state_changed", |e| {
                e["payload"]["trigger"] == "permission_resolved"
            });
            let sid = ev[first_resolved]["session_id"].clone();
            let req = find_nth(ev, "approval.requested", |e| e["session_id"] == sid, 1);
            let mut e = ev.remove(req);
            remove(&mut e["payload"], "return_state");
            let at = ev[first_resolved - 2]["recorded_at"].clone();
            retime(&mut e, &at);
            ev.insert(first_resolved - 1, e);
        },
    );
}

#[test]
fn replay_outside_load() {
    check(F04, 9, "acp_replay events are only valid", |ev| {
        let i = first(ev, "session.message_delta");
        ev[i]["provenance"] = json!("acp_replay");
    });
}

#[test]
fn illegal_transition() {
    check(F01, 2, "illegal transition", |ev| {
        let i = first(ev, "task.state_changed");
        ev[i]["payload"]["to"] = json!("running");
    });
}

#[test]
fn act_before_approval_persisted() {
    check(F01, 15, "ApprovalResolvedBefore", |ev| {
        let i = find(ev, "approval.resolved", |e| {
            e["payload"]["state"] == "approved"
        });
        let e = ev.remove(i);
        ev.insert(i + 2, e);
    });
}

#[test]
fn verify_with_failed_check() {
    check(F01, 26, "LocalChecksPassed", |ev| {
        let i = first(ev, "check.finished");
        ev[i]["payload"]["state"] = json!("failed");
    });
}

/// `_check_run`: a new local check routed like `ev[r]`, finished with `state` unless `None`.
fn check_run(ev: &[Value], r: usize, n: u32, name: &str, state: Option<&str>) -> Ev {
    let cid = zid("chk", n);
    let mut run = vec![new_event(
        ev,
        r,
        "check.started",
        orch(),
        json!({"check_id": cid, "name": name, "origin": "local",
               "command": ["cargo", "test"], "cwd": "."}),
        n,
    )];
    if let Some(state) = state {
        run.push(new_event(
            ev,
            r,
            "check.finished",
            orch(),
            json!({"check_id": cid, "state": state}),
            n + 1,
        ));
    }
    run
}

/// Inserts `run` at `at`.
fn insert_run(ev: &mut Ev, at: usize, run: Ev) {
    ev.splice(at..at, run);
}

/// `_f10_resumed_verifying`: fixture 10's task paused in `verifying` and resumed into it
/// (index of the pause, index of the new round's `check.started`).
fn f10_resumed_verifying(ev: &[Value]) -> (usize, usize) {
    let back = find(ev, "task.state_changed", |e| {
        e["payload"]["trigger"] == "resume_phase_restored" && e["payload"]["to"] == "verifying"
    });
    let tid = ev[back]["task_id"].clone();
    let pause = (0..back)
        .rev()
        .find(|&k| {
            ev[k]["type"] == "task.state_changed"
                && ev[k]["task_id"] == tid
                && ev[k]["payload"]["from"] == "verifying"
                && ev[k]["payload"]["to"] == "interrupted"
        })
        .unwrap();
    (pause, next_of(ev, "check.started", back))
}

/// The latest run of each check name decides `local_checks_passed` (state-machines.md, owner
/// decision 2026-12-11): a passed rerun after a failed, errored or cancelled run passes.
#[test]
fn rerun_passed_after_unsuccessful_run_is_accepted() {
    for state in ["errored", "failed", "cancelled"] {
        let mut ev = load(F01);
        let i = first(&ev, "check.started");
        let run = check_run(&ev, i - 1, 1, "cargo test", Some(state));
        insert_run(&mut ev, i, run);
        assert_eq!(first_rejection(&mut ev), None, "{state} then passed");
        let review = find(&ev, "task.state_changed", |e| {
            e["payload"]["trigger"] == "checks_passed"
        });
        assert!(review > i + 3, "T23 follows both runs");
    }
}

#[test]
fn verify_latest_run_failed() {
    check(F01, 28, "LocalChecksPassed", |ev| {
        let i = first(ev, "check.finished");
        let run = check_run(ev, i, 1, "cargo test", Some("failed"));
        insert_run(ev, i + 1, run);
    });
}

#[test]
fn verify_with_running_check() {
    check(F01, 27, "LocalChecksPassed", |ev| {
        let i = first(ev, "check.finished");
        let run = check_run(ev, i, 1, "cargo clippy", None);
        insert_run(ev, i + 1, run);
    });
}

#[test]
fn verify_without_check() {
    check(F01, 24, "LocalChecksPassed", |ev| {
        let i = first(ev, "check.started");
        ev.drain(i..i + 2);
    });
}

/// A check that passed before a pause does not count after the resume re-enters `verifying`.
#[test]
fn verify_pass_before_pause_not_counted() {
    check(F10, 66, "LocalChecksPassed", |ev| {
        let (pause, new) = f10_resumed_verifying(ev);
        ev.drain(new..new + 2);
        let run = check_run(ev, pause - 1, 1, "cargo test", Some("passed"));
        insert_run(ev, pause, run);
    });
}

/// A check that failed before a pause does not block the round after the resume.
#[test]
fn failure_before_pause_not_counted_is_accepted() {
    let mut ev = load(F10);
    let (pause, _) = f10_resumed_verifying(&ev);
    let run = check_run(&ev, pause - 1, 1, "cargo clippy", Some("failed"));
    insert_run(&mut ev, pause, run);
    assert_eq!(first_rejection(&mut ev), None);
}

#[test]
fn n3a_second_round_without_push() {
    check(F06, 57, "PrPublishedThisRound", |ev| {
        let j = ev.len() - 1;
        let integ = json!({"kind": "integration", "id": "github"});
        let steps = [
            (
                "task.state_changed",
                orch(),
                json!({"from": "running", "to": "verifying", "trigger": "implementation_done"}),
            ),
            (
                "check.started",
                orch(),
                json!({"check_id": zid("chk", 1), "name": "cargo test", "origin": "local"}),
            ),
            (
                "check.finished",
                orch(),
                json!({"check_id": zid("chk", 1), "state": "passed"}),
            ),
            (
                "task.state_changed",
                orch(),
                json!({"from": "verifying", "to": "review", "trigger": "checks_passed"}),
            ),
            (
                "task.state_changed",
                user(),
                json!({"from": "review", "to": "pr", "trigger": "review_passed"}),
            ),
            (
                "task.state_changed",
                integ,
                json!({"from": "pr", "to": "ci", "trigger": "pr_published"}),
            ),
        ];
        for (n, (ty, actor, payload)) in steps.into_iter().enumerate() {
            let e = new_event(ev, j, ty, actor, payload, n as u32 + 1);
            ev.push(e);
        }
    });
}

#[test]
fn b4f_bulk_mark_failed_task() {
    check(F10, 36, "never applies to a failed task", |ev| {
        let i = find(ev, "task.outcome_acknowledged", |e| {
            e["payload"]["acknowledged_state"] == "failed"
        });
        ev[i]["payload"]["method"] = json!("bulk_marked_reviewed");
    });
}

#[test]
fn r5_session_resumes_on_other_approval() {
    check(
        F13,
        24,
        "permission_resolved must name the approval the session is waiting on",
        |ev| {
            let first_resolved = find(ev, "session.state_changed", |e| {
                e["payload"]["trigger"] == "permission_resolved"
            });
            let sid = ev[first_resolved]["session_id"].clone();
            let second = find_nth(
                ev,
                "session.state_changed",
                |e| e["payload"]["trigger"] == "permission_resolved" && e["session_id"] == sid,
                1,
            );
            ev[second]["payload"]["approval_id"] =
                ev[first_resolved]["payload"]["approval_id"].clone();
        },
    );
}

fn replay_caps(ev: &Ev) -> usize {
    let start = find(ev, "session.message_delta", |e| {
        e["provenance"] == "acp_replay"
    });
    (0..start)
        .rev()
        .find(|&i| ev[i]["type"] == "session.capabilities_detected")
        .unwrap()
}

#[test]
fn r4_replay_without_current_load_capability() {
    check(
        F07,
        22,
        "acp_replay requires that the current process",
        |ev| {
            let c = replay_caps(ev);
            let snap = &mut ev[c]["payload"]["snapshot"];
            remove(&mut snap["acp_agent_capabilities"], "loadSession");
            snap["features"]["load_session"] = json!(false);
        },
    );
}

#[test]
fn r4_replay_of_other_event_type() {
    check(F07, 21, "acp_replay is only session.message_delta", |ev| {
        let c = replay_caps(ev);
        ev[c]["provenance"] = json!("acp_replay");
    });
}

#[test]
fn archive_primary() {
    check(
        F01,
        58,
        "a main (parent-less) session is never auto-archived",
        |ev| {
            let i = first(ev, "session.archived");
            ev[i]["session_id"] = ev
                .iter()
                .find(|e| e["type"] == "session.created" && e["payload"]["role"] == "primary")
                .unwrap()["session_id"]
                .clone();
        },
    );
}

#[test]
fn archive_before_open() {
    check(
        F01,
        57,
        "auto-archive requires the result to have been opened",
        |ev| {
            let (i, j) = (
                first(ev, "session.archived"),
                first(ev, "session.result_acknowledged"),
            );
            ev.swap(i, j);
        },
    );
}

#[test]
fn b4a_auto_archive_failed_child() {
    check(
        F01,
        58,
        "auto-archive requires a closed child session with outcome succeeded or cancelled",
        |ev| {
            let sid = ev[first(ev, "session.archived")]["session_id"].clone();
            let i = find(ev, "session.state_changed", |e| {
                e["session_id"] == sid && e["payload"]["to"] == "closed"
            });
            ev[i]["payload"]["outcome"] = json!("failed");
        },
    );
}

/// `_append_auto_archive`.
fn append_auto_archive(ev: &mut Ev, sid: &Value, opened: bool) {
    let j = ev.len() - 1;
    let task = ev
        .iter()
        .find(|e| e.get("session_id") == Some(sid))
        .unwrap()["task_id"]
        .clone();
    if opened {
        let mut ack = new_event(
            ev,
            j,
            "session.result_acknowledged",
            user(),
            json!({"method": "opened"}),
            1,
        );
        ack["task_id"] = task.clone();
        ack["session_id"] = sid.clone();
        ev.push(ack);
    }
    let mut arc = new_event(ev, j, "session.archived", orch(), json!({"by": "auto"}), 2);
    arc["task_id"] = task;
    arc["session_id"] = sid.clone();
    ev.push(arc);
}

/// `_failed_child`: a child session that failed with protocol_error.
fn failed_child(ev: &Ev) -> usize {
    find(ev, "session.state_changed", |e| {
        e["payload"]["to"] == "failed"
            && e["payload"]["trigger"] == "protocol_error"
            && ev.iter().any(|c| {
                c["type"] == "session.created"
                    && c["session_id"] == e["session_id"]
                    && c["payload"].get("parent_session_id").is_some()
            })
    })
}

#[test]
fn b4b_auto_archive_protocol_error_child() {
    check(
        F12,
        165,
        "auto-archive requires a closed child session with outcome succeeded or cancelled",
        |ev| {
            let sid = ev[failed_child(ev)]["session_id"].clone();
            append_auto_archive(ev, &sid, true);
        },
    );
}

#[test]
fn b4c_auto_archive_after_restore() {
    check(F08, 57, "never auto-archived again", |ev| {
        let sid = ev[find(ev, "session.unarchived", |e| e["payload"]["by"] == "user")]
            ["session_id"]
            .clone();
        append_auto_archive(ev, &sid, false);
    });
}

#[test]
fn b4d_archive_after_mark_reviewed_only() {
    check(
        F01,
        58,
        "auto-archive requires the result to have been opened",
        |ev| {
            let i = first(ev, "session.result_acknowledged");
            ev[i]["payload"]["method"] = json!("marked_reviewed");
        },
    );
}

#[test]
fn r4_auto_archive_failed_state_child() {
    check(
        F12,
        165,
        "a failed session is never auto-archived (state failed, outcome cancelled)",
        |ev| {
            let k = failed_child(ev);
            ev[k]["payload"]["outcome"] = json!("cancelled");
            let sid = ev[k]["session_id"].clone();
            append_auto_archive(ev, &sid, true);
        },
    );
}

#[test]
fn r4_bulk_mark_failed_state_session() {
    check(
        F12,
        164,
        "never applies to a failed session with outcome cancelled",
        |ev| {
            let k = failed_child(ev);
            ev[k]["payload"]["outcome"] = json!("cancelled");
            let mut ack = new_event(
                ev,
                ev.len() - 1,
                "session.result_acknowledged",
                user(),
                json!({"method": "bulk_marked_reviewed"}),
                1,
            );
            ack["task_id"] = ev[k]["task_id"].clone();
            ack["session_id"] = ev[k]["session_id"].clone();
            ev.push(ack);
        },
    );
}

fn main_session_of(ev: &Ev, tid: &Value) -> Value {
    ev.iter()
        .find(|e| {
            e["type"] == "session.created"
                && e["task_id"] == *tid
                && e["payload"].get("parent_session_id").is_none()
        })
        .unwrap()["session_id"]
        .clone()
}

#[test]
fn r4_archive_paused_main_session() {
    check(F10, 33, "(task is paused)", |ev| {
        let i = find(ev, "task.state_changed", |e| {
            e["payload"]["to"] == "interrupted"
                && e["payload"]["interruption"]["reason"] == "user_paused"
        });
        let sid = main_session_of(ev, &ev[i]["task_id"]);
        let mut a = new_event(ev, i, "session.archived", user(), json!({"by": "user"}), 1);
        a["session_id"] = sid;
        ev.insert(i + 1, a);
    });
}

#[test]
fn r4_archive_running_main_session() {
    check(F01, 8, "(task is running)", |ev| {
        let i = first(ev, "session.prompt_submitted");
        let mut a = new_event(ev, i, "session.archived", user(), json!({"by": "user"}), 1);
        a["session_id"] = ev[i]["session_id"].clone();
        ev.insert(i + 1, a);
    });
}

#[test]
fn r5_archive_idle_child() {
    check(
        F08,
        10,
        "manual archive of a child session is offered only when it is closed, failed, suspended or disconnected (session is idle)",
        |ev| {
            let i = find(ev, "session.state_changed", |e| {
                e["payload"]["to"] == "idle"
                    && ev.iter().any(|c| {
                        c["type"] == "session.created"
                            && c["session_id"] == e["session_id"]
                            && c["payload"].get("parent_session_id").is_some()
                    })
            });
            let mut a = new_event(ev, i, "session.archived", user(), json!({"by": "user"}), 1);
            a["session_id"] = ev[i]["session_id"].clone();
            ev.insert(i + 1, a);
        },
    );
}

#[test]
fn recovery_approves() {
    check(F07, 14, "approved cannot be decided by recovery", |ev| {
        let i = find(ev, "approval.resolved", |e| {
            e["payload"]["state"] == "invalidated"
        });
        ev[i]["payload"]["state"] = json!("approved");
    });
}

#[test]
fn recovery_starts_op() {
    check(
        F06,
        23,
        "crash recovery never (re)starts an operation",
        |ev| {
            let i = first(ev, "operation.started");
            ev[i]["actor"] = recovery();
            ev[i]["provenance"] = json!("recovery");
        },
    );
}

#[test]
fn acp_fingerprint() {
    check(F01, 12, "ACP operation_fingerprint is not sha256", |ev| {
        let i = find(ev, "approval.requested", |e| {
            e["payload"]["source"] == "acp_permission"
        });
        ev[i]["payload"]["operation_fingerprint"] = json!("0".repeat(64));
    });
}

#[test]
fn e2a_denied_op_left_recorded() {
    check(
        F11,
        22,
        "still recorded although its approval was denied",
        |ev| {
            ev.retain(|e| {
                !(e["type"] == "operation.abandoned" && e["payload"]["reason"] == "approval_denied")
            });
        },
    );
}

/// Without the invalidation, the host_recovery abandon (an earlier event than the validator's
/// "approved but unused after recovery" at 134, which is P2-6) leaves an unused grant.
#[test]
fn e1_recovery_keeps_unused_grant() {
    check(
        F11,
        131,
        "is approved; resolve or invalidate it before abandoning",
        |ev| {
            let i = find(ev, "approval.resolved", |e| {
                e["actor"]["kind"] == "recovery"
            });
            ev.remove(i);
            let j = next_of(ev, "system.recovery_completed", i);
            ev[j]["payload"]["approvals_invalidated"] = json!([]);
        },
    );
}

#[test]
fn r5_merge_bound_to_earlier_success() {
    check(
        F09,
        79,
        "pr_merge expected_sha must equal the PR head AgentDock last pushed",
        |ev| {
            let r = find(ev, "operation.recorded", |e| {
                e["payload"]["kind"] == "git_push"
            });
            let oid = s(&ev[r]["payload"]["operation_id"]);
            let aid = s(&ev[r]["payload"]["approval_id"]);
            let start = op_event(ev, &oid, "operation.started");
            let done = op_event(ev, &oid, "operation.succeeded");
            let cp = (0..start)
                .rev()
                .find(|&k| ev[k]["type"] == "task.checkpoint_recorded")
                .unwrap();
            let at = ev[start]["recorded_at"].clone();
            let sha_b = "b".repeat(40);
            let mut picks = vec![r];
            picks.extend(
                (r + 1..start).filter(|&k| ev[k]["payload"]["approval_id"] == aid.as_str()),
            );
            picks.extend([cp, start, done]);
            let mut extra = Vec::new();
            let mut new_key = String::new();
            for (n, k) in picks.into_iter().enumerate() {
                let mut c = clone_ev(&ev[k], n as u32 + 1, Some(&at));
                let q = &mut c["payload"];
                if q["operation_id"] == oid.as_str() {
                    q["operation_id"] = json!(zid("op", 1));
                }
                if q["approval_id"] == aid.as_str() {
                    q["approval_id"] = json!(zid("apr", 1));
                }
                match c["type"].as_str().unwrap() {
                    "operation.recorded" => {
                        c["payload"]["target"]["expected_sha"] = json!(sha_b);
                        new_key = key("git_push", &c["payload"]["target"]);
                        c["payload"]["idempotency_key"] = json!(new_key);
                    }
                    "approval.requested" => c["payload"]["operation_fingerprint"] = json!(new_key),
                    "task.checkpoint_recorded" => {
                        c["payload"]["checkpoint_id"] = json!(zid("cpt", 1));
                        c["payload"]["worktree"]["head_sha"] = json!(sha_b);
                    }
                    _ => {}
                }
                extra.push(c);
            }
            let m = find(ev, "operation.recorded", |e| {
                e["payload"]["kind"] == "pr_merge"
            });
            ev[m]["payload"]["target"]["expected_sha"] = json!(sha_b);
            let mk = key("pr_merge", &ev[m]["payload"]["target"]);
            ev[m]["payload"]["idempotency_key"] = json!(mk);
            let a = next_of(ev, "approval.requested", m);
            ev[a]["payload"]["operation_fingerprint"] = json!(mk);
            let tail = ev.split_off(start + 1);
            ev.extend(extra);
            ev.extend(tail);
        },
    );
}

/// `_recovery_writes_result`: recovery writes a result instead of outcome_unknown.
fn recovery_writes_result(ev: &mut Ev, ty: &str, payload: Value) {
    let i = find(ev, "operation.outcome_unknown", |e| {
        e["actor"]["kind"] == "recovery"
    });
    let mut p = payload;
    p["operation_id"] = ev[i]["payload"]["operation_id"].clone();
    ev[i]["type"] = json!(ty);
    ev[i]["payload"] = p;
    let j = next_of(ev, "system.recovery_completed", i);
    ev[j]["payload"]["operations_marked_unknown"] = json!([]);
    remove(
        &mut ev[j - 1]["payload"]["interruption"],
        "open_operation_ids",
    );
    ev.retain(|e| e["type"] != "operation.reconciled");
}

#[test]
fn r4_recovery_writes_succeeded() {
    check(
        F06,
        26,
        "operation.succeeded is reported by the orchestrator or integration that ran it, not recovery",
        |ev| recovery_writes_result(ev, "operation.succeeded", json!({})),
    );
}

#[test]
fn r4_recovery_passes_check() {
    check(
        F06,
        26,
        "check results are reported by the orchestrator or integration, not recovery",
        |ev| {
            let i = first(ev, "system.recovery_started");
            let started = new_event(
                ev,
                i - 1,
                "check.started",
                orch(),
                json!({"check_id": zid("chk", 1), "name": "cargo test", "origin": "local"}),
                1,
            );
            let mut finished = new_event(
                ev,
                i - 1,
                "check.finished",
                recovery(),
                json!({"check_id": zid("chk", 1), "state": "passed"}),
                2,
            );
            let at = ev[i]["recorded_at"].clone();
            retime(&mut finished, &at);
            ev.insert(i, started);
            ev.insert(i + 2, finished);
        },
    );
}

#[test]
fn r6_recovery_unarchives_as_user() {
    check(
        F13,
        56,
        "unarchived by 'user' must have a user actor",
        |ev| {
            let i = find(ev, "session.unarchived", |e| {
                e["actor"]["kind"] == "recovery"
            });
            ev[i]["payload"]["by"] = json!("user");
        },
    );
}

// ---------------------------------------------------------------------------------------------
// Remaining validator branches (approval / operation / check / checkpoint handlers) and the
// session rules, as small edits of fixture 01 unless named. Indexes are seq - 1.

#[test]
fn approval_requested_twice() {
    check(F01, 13, "approval already exists", |ev| {
        let c = clone_ev(&ev[11], 1, None);
        ev.insert(12, c);
    });
}

#[test]
fn acp_approval_requested_by_orchestrator() {
    check(
        F01,
        12,
        "ACP permission approvals are requested by the adapter",
        |ev| {
            ev[11]["actor"] = orch();
        },
    );
}

#[test]
fn acp_approval_without_session() {
    check(
        F01,
        12,
        "ACP permission approvals are session-scoped",
        |ev| remove(&mut ev[11], "session_id"),
    );
}

/// Checked by the payload rules (P2-1) before the projector runs.
#[test]
fn b3b_acp_claims_operation_kind() {
    check(F01, 12, "requires operation_kind tool_call", |ev| {
        ev[11]["payload"]["operation_kind"] = json!("destructive_command");
    });
}

/// Checked by the payload rules (P2-1) before the projector runs.
#[test]
fn e8a_key_not_canonical() {
    check(
        F01,
        38,
        "idempotency_key must equal sha256 of canonical {kind, identity}",
        |ev| {
            ev[37]["payload"]["idempotency_key"] = json!("f".repeat(64));
            ev[38]["payload"]["operation_fingerprint"] = json!("f".repeat(64));
        },
    );
}

#[test]
fn host_approval_requested_by_orchestrator() {
    check(
        F01,
        39,
        "host_policy approvals are requested by policy",
        |ev| {
            ev[38]["actor"] = orch();
        },
    );
}

#[test]
fn host_approval_fingerprint_other_than_key() {
    check(
        F01,
        39,
        "operation_kind/operation_fingerprint must equal the operation's kind/idempotency_key",
        |ev| ev[38]["payload"]["operation_fingerprint"] = json!("a".repeat(64)),
    );
}

#[test]
fn blocking_approval_without_return_state() {
    check(F01, 39, "blocks it: return_state must be pr", |ev| {
        remove(&mut ev[38]["payload"], "return_state");
    });
}

#[test]
fn cleanup_approval_with_return_state() {
    check(
        F01,
        60,
        "only non-blocking cleanup approvals (branch_delete, worktree_remove) exist for a completed task",
        |ev| ev[59]["payload"]["return_state"] = json!("running"),
    );
}

/// A turn of the idle main session asks for permission while the task waits on the push grant.
#[test]
fn approval_requested_while_task_awaits_approval() {
    check(
        F01,
        43,
        "approvals cannot be requested while the task is awaiting_approval",
        |ev| {
            let at = ev[39]["recorded_at"].clone();
            let mut prompt = clone_ev(&ev[6], 1, Some(&at));
            prompt["payload"]["turn_id"] = json!(zid("trn", 1));
            let mut start = clone_ev(&ev[7], 2, Some(&at));
            start["payload"]["turn_id"] = json!(zid("trn", 1));
            let mut req = clone_ev(&ev[11], 3, Some(&at));
            req["payload"]["approval_id"] = json!(zid("apr", 1));
            remove(&mut req["payload"], "return_state");
            ev.splice(40..40, [prompt, start, req]);
        },
    );
}

#[test]
fn resolve_unknown_approval() {
    check(F01, 15, "unknown approval", |ev| {
        ev[14]["payload"]["approval_id"] = json!(zid("apr", 1));
    });
}

#[test]
fn resolution_routed_to_other_session() {
    check(
        F01,
        41,
        "session_id of the event is not the session of the approval it names",
        |ev| ev[40]["session_id"] = ev[2]["session_id"].clone(),
    );
}

#[test]
fn resolve_twice() {
    check(F01, 42, "approval already approved", |ev| {
        let c = clone_ev(&ev[40], 1, None);
        ev.insert(41, c);
    });
}

#[test]
fn policy_decision_without_rule_id() {
    check(F01, 41, "policy decisions must name policy_rule_id", |ev| {
        ev[40]["actor"] = policy();
    });
}

#[test]
fn orchestrator_invalidates_live_request() {
    check(
        F01,
        41,
        "the orchestrator only invalidates unused grants or requests whose session is gone",
        |ev| {
            ev[40]["actor"] = orch();
            ev[40]["payload"]["state"] = json!("invalidated");
            remove(&mut ev[40]["payload"], "scope");
        },
    );
}

#[test]
fn blocking_approval_resolved_before_task_waits() {
    check(
        F01,
        40,
        "a blocking approval is resolved only while the task is awaiting_approval on it",
        |ev| swap_keep_time(ev, 39, 40),
    );
}

#[test]
fn acp_resolution_without_outcome() {
    check(
        F01,
        15,
        "ACP permission resolution must record what was answered to the agent",
        |ev| remove(&mut ev[14]["payload"], "acp_outcome"),
    );
}

#[test]
fn cancelled_acp_resolution_selects_option() {
    check(
        F01,
        15,
        "cancelled approvals answer the agent with outcome 'cancelled'",
        |ev| {
            ev[14]["payload"]["state"] = json!("cancelled");
            remove(&mut ev[14]["payload"], "scope");
        },
    );
}

#[test]
fn denied_acp_resolution_selects_allow() {
    check(F01, 15, "denied must select an reject_* option", |ev| {
        ev[14]["payload"]["state"] = json!("denied");
        remove(&mut ev[14]["payload"], "scope");
    });
}

#[test]
fn host_resolution_with_acp_outcome() {
    check(
        F01,
        41,
        "acp_outcome only applies to live ACP permission requests",
        |ev| {
            ev[40]["payload"]["acp_outcome"] = json!({"outcome": "selected", "option_id": "allow"});
        },
    );
}

#[test]
fn operation_recorded_twice() {
    check(F01, 39, "operation already recorded", |ev| {
        let c = clone_ev(&ev[37], 1, None);
        ev.insert(38, c);
    });
}

#[test]
fn operation_reuses_approval_id() {
    check(F01, 45, "each operation needs a fresh approval id", |ev| {
        ev[44]["payload"]["approval_id"] = ev[11]["payload"]["approval_id"].clone();
    });
}

#[test]
fn supersedes_unknown_operation() {
    check(F01, 45, "supersedes an unknown operation", |ev| {
        ev[44]["payload"]["supersedes_operation_id"] = json!(zid("op", 1));
    });
}

#[test]
fn supersedes_operation_with_other_key() {
    check(
        F01,
        45,
        "supersedes_operation_id must name an operation of the same task with the same idempotency_key",
        |ev| ev[44]["payload"]["supersedes_operation_id"] = ev[37]["payload"]["operation_id"].clone(),
    );
}

#[test]
fn supersede_failed_push_with_unknown_effect() {
    check(
        F01,
        45,
        "superseding a failed attempt with unknown effect requires reconciliation first",
        |ev| {
            let oid = ev[37]["payload"]["operation_id"].clone();
            ev[43]["type"] = json!("operation.failed");
            ev[43]["payload"] = json!({"operation_id": oid, "error": {"code": "push_rejected"},
                "effect": "unknown"});
            let mut rec = clone_ev(&ev[37], 1, Some(&ev[43]["recorded_at"].clone()));
            rec["payload"]["operation_id"] = json!(zid("op", 1));
            rec["payload"]["approval_id"] = json!(zid("apr", 1));
            rec["payload"]["supersedes_operation_id"] = oid;
            ev.insert(44, rec);
        },
    );
}

#[test]
fn start_unknown_operation() {
    check(
        F01,
        43,
        "operation must be recorded before it starts",
        |ev| {
            ev[42]["payload"]["operation_id"] = json!(zid("op", 1));
        },
    );
}

#[test]
fn start_while_task_awaits_approval() {
    check(
        F01,
        42,
        "operation git_push cannot start while task is awaiting_approval",
        |ev| swap_keep_time(ev, 41, 42),
    );
}

#[test]
fn start_with_other_approval() {
    check(
        F01,
        43,
        "started with a different approval than recorded",
        |ev| {
            ev[42]["payload"]["approval_id"] = ev[11]["payload"]["approval_id"].clone();
        },
    );
}

#[test]
fn start_before_approval_resolved() {
    check(
        F01,
        40,
        "operation started without an approved approval",
        |ev| {
            let mut e = ev.remove(42);
            let at = ev[38]["recorded_at"].clone();
            retime(&mut e, &at);
            ev.insert(39, e);
        },
    );
}

#[test]
fn start_push_from_dirty_checkpoint() {
    check(F01, 43, "latest clean checkpoint", |ev| {
        ev[36]["payload"]["worktree"]["dirty"] = json!(true);
    });
}

#[test]
fn succeeded_before_started() {
    check(
        F01,
        43,
        "operation must be started to become succeeded",
        |ev| swap_keep_time(ev, 42, 43),
    );
}

fn route_to_other_task(ev: &mut Ev, i: usize) {
    let other = ev[..i]
        .iter()
        .find(|e| e["type"] == "task.created" && e["task_id"] != ev[i]["task_id"])
        .unwrap()
        .clone();
    ev[i]["task_id"] = other["task_id"].clone();
    ev[i]["project_id"] = other["project_id"].clone();
    remove(&mut ev[i], "session_id");
}

/// The first event of `ty` in fixture 09 whose task is not the first task created.
fn event_after_second_task(ev: &Ev, ty: &str) -> usize {
    (0..ev.len())
        .find(|&k| {
            ev[k]["type"] == ty
                && ev[..k]
                    .iter()
                    .any(|e| e["type"] == "task.created" && e["task_id"] != ev[k]["task_id"])
        })
        .unwrap()
}

#[test]
fn operation_event_routed_to_other_task() {
    let i = event_after_second_task(&load(F09), "operation.started");
    check(
        F09,
        i as u64 + 1,
        "task_id of the event is not the task of the operation it names",
        |ev| route_to_other_task(ev, i),
    );
}

#[test]
fn check_event_routed_to_other_task() {
    let i = event_after_second_task(&load(F09), "check.finished");
    check(
        F09,
        i as u64 + 1,
        "task_id of the event is not the task of the check it names",
        |ev| route_to_other_task(ev, i),
    );
}

fn recovery_unknown(ev: &Ev) -> usize {
    find(ev, "operation.outcome_unknown", |e| {
        e["actor"]["kind"] == "recovery"
    })
}

#[test]
fn host_crash_unknown_by_orchestrator() {
    let i = recovery_unknown(&load(F06));
    check(
        F06,
        i as u64 + 1,
        "outcome_unknown with cause host_crash is assigned by recovery",
        |ev| {
            ev[i]["actor"] = orch();
            ev[i]["provenance"] = json!("live");
        },
    );
}

#[test]
fn killed_unknown_by_recovery() {
    let i = recovery_unknown(&load(F06));
    check(
        F06,
        i as u64 + 1,
        "outcome_unknown with cause killed is assigned by orchestrator",
        |ev| ev[i]["payload"]["cause"] = json!("killed"),
    );
}

#[test]
fn abandon_started_operation() {
    check(
        F01,
        45,
        "only recorded (never started) operations can be abandoned",
        |ev| {
            let e = new_event(
                ev,
                43,
                "operation.abandoned",
                orch(),
                json!({"operation_id": ev[37]["payload"]["operation_id"], "reason": "task_cancelled"}),
                1,
            );
            ev.insert(44, e);
        },
    );
}

fn denied_abandon(ev: &Ev) -> usize {
    find(ev, "operation.abandoned", |e| {
        e["payload"]["reason"] == "approval_denied"
    })
}

#[test]
fn abandon_by_integration() {
    let i = denied_abandon(&load(F11));
    check(
        F11,
        i as u64 + 1,
        "operations are not abandoned by integration",
        |ev| {
            ev[i]["actor"] = json!({"kind": "integration", "id": "github"});
        },
    );
}

#[test]
fn host_recovery_abandon_by_orchestrator() {
    let i = denied_abandon(&load(F11));
    check(
        F11,
        i as u64 + 1,
        "reason host_recovery goes with the recovery actor",
        |ev| {
            ev[i]["actor"] = orch();
            ev[i]["payload"]["reason"] = json!("host_recovery");
        },
    );
}

#[test]
fn abandon_with_pending_approval() {
    check(
        F11,
        21,
        "is pending; resolve or invalidate it before abandoning",
        |ev| {
            let i = denied_abandon(ev);
            ev[i]["payload"]["reason"] = json!("task_cancelled");
            ev.swap(i - 1, i);
        },
    );
}

#[test]
fn reconcile_twice() {
    let i = first(&load(F06), "operation.reconciled");
    check(
        F06,
        i as u64 + 2,
        "only outcome_unknown operations are reconciled",
        |ev| {
            let c = clone_ev(&ev[i], 1, None);
            ev.insert(i + 1, c);
        },
    );
}

#[test]
fn reconcile_by_adapter() {
    let i = first(&load(F06), "operation.reconciled");
    check(
        F06,
        i as u64 + 1,
        "reconciliation is a live read-only probe, not part of recovery",
        |ev| ev[i]["actor"] = adapter(),
    );
}

#[test]
fn check_started_twice() {
    check(F01, 25, "check already exists", |ev| {
        let c = clone_ev(&ev[23], 1, None);
        ev.insert(24, c);
    });
}

#[test]
fn check_finished_twice() {
    check(F01, 26, "check must be running", |ev| {
        let c = clone_ev(&ev[24], 1, None);
        ev.insert(25, c);
    });
}

#[test]
fn check_outcome_unknown_by_orchestrator() {
    check(
        F01,
        25,
        "outcome_unknown is assigned by crash recovery",
        |ev| {
            ev[24]["payload"] =
                json!({"check_id": ev[23]["payload"]["check_id"], "state": "outcome_unknown"});
        },
    );
}

#[test]
fn checkpoint_phase_other_than_state() {
    check(
        F01,
        23,
        "checkpoint phase running is not the task state verifying",
        |ev| ev[22]["payload"]["phase"] = json!("running"),
    );
}

// -- session and task rules (validate_fixtures.py session_* / task_* handlers) -----------------

#[test]
fn session_parent_unknown() {
    check(
        F01,
        27,
        "parent session must exist in the same task",
        |ev| {
            ev[26]["payload"]["parent_session_id"] = json!(zid("ses", 1));
        },
    );
}

#[test]
fn session_supersedes_live_session() {
    check(
        F01,
        27,
        "a superseded session must already be closed/failed",
        |ev| {
            ev[26]["payload"]["supersedes_session_id"] = ev[2]["session_id"].clone();
        },
    );
}

#[test]
fn session_for_terminal_task() {
    check(F01, 64, "no new sessions for a terminal task", |ev| {
        let at = ev[62]["recorded_at"].clone();
        let mut c = clone_ev(&ev[26], 1, Some(&at));
        c["session_id"] = json!(zid("ses", 1));
        ev.push(c);
    });
}

#[test]
fn capabilities_after_ready() {
    check(
        F01,
        6,
        "capabilities are detected right after initialize, while starting",
        |ev| {
            let c = clone_ev(&ev[3], 1, Some(&ev[4]["recorded_at"].clone()));
            ev.insert(5, c);
        },
    );
}

#[test]
fn turn_not_recorded() {
    check(
        F01,
        8,
        "turn must be recorded with session.prompt_submitted first",
        |ev| ev[7]["payload"]["turn_id"] = json!(zid("trn", 1)),
    );
}

#[test]
fn permission_names_unknown_approval() {
    check(
        F01,
        13,
        "ACP permission must be recorded as a pending approval first",
        |ev| ev[12]["payload"]["approval_id"] = json!(zid("apr", 1)),
    );
}

/// While the review session asks for permission, the main session claims that request.
#[test]
fn permission_names_other_sessions_approval() {
    check(
        F01,
        35,
        "permission_requested must name an approval of this session",
        |ev| {
            let at = ev[30]["recorded_at"].clone();
            let review = ev[26]["session_id"].clone();
            let mut req = clone_ev(&ev[11], 1, Some(&at));
            req["session_id"] = review;
            req["payload"]["approval_id"] = json!(zid("apr", 1));
            remove(&mut req["payload"], "return_state");
            let mut prompt = clone_ev(&ev[6], 2, Some(&at));
            prompt["payload"]["turn_id"] = json!(zid("trn", 1));
            let mut start = clone_ev(&ev[7], 3, Some(&at));
            start["payload"]["turn_id"] = json!(zid("trn", 1));
            let mut wait = clone_ev(&ev[12], 4, Some(&at));
            wait["payload"]["approval_id"] = json!(zid("apr", 1));
            ev.splice(31..31, [req, prompt, start, wait]);
        },
    );
}

/// Two non-blocking requests of the review session; S14 answers one while the other is pending.
#[test]
fn session_resumes_with_second_pending_approval() {
    check(
        F01,
        36,
        "S14: approval apr_ZZZZZZZZZZZZZZZZZZZZZZZZ02 of this session is still pending",
        |ev| {
            let at = ev[30]["recorded_at"].clone();
            let review = ev[26]["session_id"].clone();
            let title = s(&ev[11]["payload"]["title"]);
            let request = |n: u32, call: &str| {
                let mut r = clone_ev(&ev[11], n, Some(&at));
                r["session_id"] = review.clone();
                r["payload"]["approval_id"] = json!(zid("apr", n));
                r["payload"]["acp"]["tool_call_id"] = json!(call);
                r["payload"]["operation_fingerprint"] =
                    json!(acp_permission_fingerprint(call, &title).as_str());
                remove(&mut r["payload"], "return_state");
                r
            };
            let (a, b) = (request(1, "call-za"), request(2, "call-zb"));
            let mut wait = clone_ev(&ev[12], 3, Some(&at));
            wait["session_id"] = review.clone();
            wait["payload"]["approval_id"] = json!(zid("apr", 1));
            let mut resolved = clone_ev(&ev[14], 4, Some(&at));
            resolved["session_id"] = review.clone();
            resolved["payload"]["approval_id"] = json!(zid("apr", 1));
            let mut resume = clone_ev(&ev[15], 5, Some(&at));
            resume["session_id"] = review;
            resume["payload"]["approval_id"] = json!(zid("apr", 1));
            ev.splice(31..31, [a, b, wait, resolved, resume]);
        },
    );
}

/// S09: the turn ends while a request of the session is still pending.
#[test]
fn turn_ends_with_pending_approval() {
    check(
        F01,
        35,
        "S09: approval apr_ZZZZZZZZZZZZZZZZZZZZZZZZ01 of this session is still pending",
        |ev| {
            let at = ev[30]["recorded_at"].clone();
            let mut req = clone_ev(&ev[11], 1, Some(&at));
            req["session_id"] = ev[26]["session_id"].clone();
            req["payload"]["approval_id"] = json!(zid("apr", 1));
            remove(&mut req["payload"], "return_state");
            ev.insert(31, req);
        },
    );
}

#[test]
fn task_moves_on_with_pending_approval() {
    check(
        F01,
        13,
        "approval apr_01JDQ001000000000000000001 still pending while the task moves to verifying",
        |ev| {
            let c = clone_ev(&ev[21], 1, Some(&ev[11]["recorded_at"].clone()));
            ev.insert(12, c);
        },
    );
}

#[test]
fn task_moves_on_with_open_operation() {
    check(
        F01,
        23,
        "(destructive_command) is recorded but the task moves to verifying",
        |ev| {
            let target = json!({"description": "rm -rf target", "command_sha256": "c".repeat(64),
                "cwd": "."});
            let e = new_event(
                ev,
                20,
                "operation.recorded",
                orch(),
                json!({"operation_id": zid("op", 1), "kind": "destructive_command",
                    "repeatability": "non_repeatable",
                    "idempotency_key": key("destructive_command", &target), "target": target,
                    "approval_id": zid("apr", 1), "reconcile_strategy": "none"}),
                1,
            );
            ev.insert(21, e);
        },
    );
}

#[test]
fn auto_resume_armed_against_policy() {
    check(
        F05,
        13,
        "auto_resume_armed but task policy on_quota_reset is false",
        |ev| {
            ev[0]["payload"]["auto_resume_policy"] =
                json!({"on_quota_reset": false, "on_rate_limit": false});
        },
    );
}

#[test]
fn recovery_interrupts_with_other_reason() {
    let i = find(&load(F06), "task.state_changed", |e| {
        e["actor"]["kind"] == "recovery"
    });
    check(
        F06,
        i as u64 + 1,
        "recovery may only interrupt with reason host_crashed",
        |ev| ev[i]["payload"]["interruption"]["reason"] = json!("process_crashed"),
    );
}

fn task_ack(ev: &Ev) -> usize {
    first(ev, "task.outcome_acknowledged")
}

#[test]
fn task_ack_by_orchestrator() {
    let i = task_ack(&load(F10));
    check(
        F10,
        i as u64 + 1,
        "only the user acknowledges outcomes",
        |ev| {
            ev[i]["actor"] = orch();
        },
    );
}

#[test]
fn task_ack_of_other_state() {
    let i = task_ack(&load(F10));
    check(
        F10,
        i as u64 + 1,
        "acknowledged_state must be the current completed/cancelled/failed/interrupted state",
        |ev| ev[i]["payload"]["acknowledged_state"] = json!("completed"),
    );
}

#[test]
fn session_ack_while_live() {
    check(
        F01,
        22,
        "a session result can only be acknowledged once the session is closed/failed",
        |ev| {
            let mut e = new_event(
                ev,
                20,
                "session.result_acknowledged",
                user(),
                json!({"method": "opened"}),
                1,
            );
            e["session_id"] = ev[2]["session_id"].clone();
            ev.insert(21, e);
        },
    );
}

#[test]
fn session_ack_by_orchestrator() {
    check(
        F01,
        57,
        "only the user acknowledges a session result",
        |ev| {
            ev[56]["actor"] = orch();
        },
    );
}

#[test]
fn archive_twice() {
    check(F01, 59, "session is already archived", |ev| {
        let c = clone_ev(&ev[57], 1, None);
        ev.insert(58, c);
    });
}

#[test]
fn auto_archive_by_user() {
    check(
        F01,
        58,
        "auto-archive is written by the orchestrator",
        |ev| {
            ev[57]["actor"] = user();
        },
    );
}

#[test]
fn user_archive_by_orchestrator() {
    check(F01, 58, "archived by 'user' must have a user actor", |ev| {
        ev[57]["payload"]["by"] = json!("user");
    });
}

fn append_unarchive(ev: &mut Ev, session: usize, actor: Value, by: &str) {
    let mut e = new_event(ev, 62, "session.unarchived", actor, json!({"by": by}), 1);
    e["session_id"] = ev[session]["session_id"].clone();
    ev.push(e);
}

#[test]
fn unarchive_not_archived() {
    check(F01, 64, "session is not archived", |ev| {
        append_unarchive(ev, 2, user(), "user")
    });
}

#[test]
fn user_unarchive_by_orchestrator() {
    check(
        F01,
        64,
        "unarchived by 'user' must have a user actor",
        |ev| append_unarchive(ev, 26, orch(), "user"),
    );
}

#[test]
fn system_unarchive_by_user() {
    check(
        F01,
        64,
        "a system unarchive is written by the orchestrator",
        |ev| append_unarchive(ev, 26, user(), "system"),
    );
}

#[test]
fn turn_cancelled_limit_while_idle() {
    check(
        F01,
        22,
        "turn_cancelled output limits apply to the session's active turn",
        |ev| {
            let mut e = new_event(
                ev,
                20,
                "session.output_limited",
                adapter(),
                json!({"turn_id": ev[6]["payload"]["turn_id"], "limit": "max_turn_bytes",
                    "action": "turn_cancelled"}),
                1,
            );
            e["session_id"] = ev[2]["session_id"].clone();
            ev.insert(21, e);
        },
    );
}

/// Inserts a `session.output_limited` event with `limit: redaction_fallback` into F01 at seq 22.
fn insert_redaction_fallback(ev: &mut Ev, action: &str) {
    let mut e = new_event(
        ev,
        20,
        "session.output_limited",
        adapter(),
        json!({"turn_id": ev[6]["payload"]["turn_id"], "limit": "redaction_fallback",
            "action": action}),
        1,
    );
    e["session_id"] = ev[2]["session_id"].clone();
    ev.insert(21, e);
}

#[test]
fn redaction_fallback_with_turn_cancelled() {
    check(
        F01,
        22,
        "redaction_fallback output limits must use action truncated",
        |ev| insert_redaction_fallback(ev, "turn_cancelled"),
    );
}

#[test]
fn redaction_fallback_with_truncated_is_accepted() {
    let mut ev = load(F01);
    insert_redaction_fallback(&mut ev, "truncated");
    assert_eq!(first_rejection(&mut ev), None);
}

// P2-8a (fixture 14): seq 10 is the coding agent's `session.config_reported{agent_update}`,
// seq 20 creates the reviewer, seq 26 is its refused write, seq 29 closes it.

#[test]
fn config_reported_after_close() {
    check(
        F14,
        30,
        "session.config_reported needs a live session (session is closed)",
        |ev| {
            let mut e = clone_ev(&ev[9], 1, Some(&ev[28]["recorded_at"]));
            e["session_id"] = ev[19]["session_id"].clone();
            ev.insert(29, e);
        },
    );
}

#[test]
fn client_fs_write_allowed_on_reviewer() {
    check(
        F14,
        26,
        "a fs_write_text_file of a review session must be denied with deny_reason \
         read_only_session",
        |ev| {
            let p = &mut ev[25]["payload"];
            p["decision"] = json!("allowed");
            p["bytes"] = json!(1);
            remove(p, "deny_reason");
        },
    );
}

#[test]
fn usage_of_other_session() {
    check(F01, 19, "usage ids must match the envelope", |ev| {
        ev[18]["payload"]["usage"]["session_id"] = json!(zid("ses", 1));
    });
}

#[test]
fn summary_covering_itself() {
    let i = first(&load(F05), "session.summary_recorded");
    check(
        F05,
        i as u64 + 1,
        "a summary can only cover events before itself",
        |ev| {
            ev[i]["payload"]["through_seq"] = json!(i + 1);
        },
    );
}

#[test]
fn agent_summary_from_orchestrator() {
    let i = first(&load(F05), "session.summary_recorded");
    check(
        F05,
        i as u64 + 1,
        "agent_generated summaries come from the adapter",
        |ev| ev[i]["payload"]["source"] = json!("agent_generated"),
    );
}

#[test]
fn policy_updated_by_orchestrator() {
    check(F01, 3, "only the user changes auto_resume_policy", |ev| {
        let mut e = new_event(
            ev,
            1,
            "task.policy_updated",
            orch(),
            json!({"auto_resume_policy": {"on_quota_reset": true, "on_rate_limit": true}}),
            1,
        );
        e["task_id"] = ev[0]["task_id"].clone();
        ev.insert(2, e);
    });
}

#[test]
fn config_reported_by_orchestrator() {
    check(
        F14,
        10,
        "session.config_reported is written by the adapter",
        |ev| ev[9]["actor"] = orch(),
    );
}

#[test]
fn agent_update_while_starting() {
    check(
        F14,
        5,
        "trigger agent_update is written only while the session is idle, active or \
         awaiting_permission (session is starting)",
        |ev| {
            let e = clone_ev(&ev[9], 1, Some(&ev[3]["recorded_at"]));
            ev.insert(4, e);
        },
    );
}

#[test]
fn client_method_handled_by_adapter() {
    check(
        F14,
        11,
        "session.client_method_handled is written by the orchestrator",
        |ev| ev[10]["actor"] = adapter(),
    );
}

#[test]
fn client_method_handled_while_idle() {
    check(
        F14,
        15,
        "session.client_method_handled needs a session in a prompt turn (active or \
         awaiting_permission; session is idle)",
        |ev| {
            let e = clone_ev(&ev[10], 1, Some(&ev[13]["recorded_at"]));
            ev.insert(14, e);
        },
    );
}

#[test]
fn read_only_session_on_primary() {
    check(
        F14,
        12,
        "deny_reason read_only_session is only for a fs_write_text_file of a review session",
        |ev| ev[11]["payload"]["deny_reason"] = json!("read_only_session"),
    );
}

// P2-8b (fixture 14): seq 41 answers the question apr…001, seq 59 is the policy refusal of
// apr…003, seq 68 approves the ordinary permission request apr…004.

#[test]
fn policy_answers_question() {
    check(F14, 41, "answered cannot be decided by policy", |ev| {
        ev[40]["actor"] = policy();
        ev[40]["payload"]["policy_rule_id"] = json!("policy.answer_all");
    });
}

#[test]
fn answered_permission_request() {
    check(
        F14,
        68,
        "answered resolves only a question (request_kind question)",
        |ev| ev[67]["payload"]["state"] = json!("answered"),
    );
}

#[test]
fn policy_refusal_without_rule_id() {
    check(F14, 59, "policy decisions must name policy_rule_id", |ev| {
        remove(&mut ev[58]["payload"], "policy_rule_id");
    });
}

// P2-8c (fixture 14), the validator's 23 mutations: seq 96 defines task v's checklist, seq 122
// is its T23, seq 123 the orchestrator's `ac_tests` passed (check seq 121), seq 124 creates its
// reviewer, seq 132 is the `mergeable` verdict, seq 133 closes the reviewer, seq 134 the user's
// `ac_changelog` passed, seq 135 the user's T28 with `acceptance_ack`, seq 136 the user's
// `ac_docs` passed. Task x's reviewer trips the breaker at seq 158 and gets the `unparseable`
// verdict at seq 159.

fn items_mut(e: &mut Value) -> &mut Vec<Value> {
    e["payload"]["checklist"]["items"].as_array_mut().unwrap()
}

fn item_mut<'a>(e: &'a mut Value, id: &str) -> &'a mut Value {
    items_mut(e)
        .iter_mut()
        .find(|i| i["item_id"] == id)
        .unwrap()
}

/// `_f14_evidence_from`: `id` carries `evidence` in ev[i] and every later checklist of that task.
fn evidence_from(ev: &mut Ev, i: usize, id: &str, evidence: &Value) {
    let task = ev[i]["task_id"].clone();
    for e in ev[i..].iter_mut() {
        if e["type"] == "task.acceptance_recorded" && e["task_id"] == task {
            item_mut(e, id)["evidence"] = evidence.clone();
        }
    }
}

#[test]
fn f14_replays_with_p2_8c_events() {
    assert_eq!(first_rejection(&mut load(F14)), None);
}

#[test]
fn orchestrator_moves_review_to_pr() {
    check(F14, 135, "T28: actor Orchestrator not allowed", |ev| {
        ev[134]["actor"] = orch();
    });
}

#[test]
fn verdict_on_primary_session() {
    check(
        F14,
        132,
        "session.review_verdict_recorded needs a session whose role is review (role is primary)",
        |ev| ev[131]["session_id"] = ev[123]["payload"]["parent_session_id"].clone(),
    );
}

#[test]
fn second_verdict_same_reviewer() {
    check(
        F14,
        133,
        "at most one session.review_verdict_recorded per reviewer session",
        |ev| {
            let e = clone_ev(&ev[131], 1, None);
            ev.insert(132, e);
        },
    );
}

#[test]
fn adapter_marks_item_passed() {
    check(
        F14,
        134,
        "item ac_changelog is marked passed only by the user or the orchestrator (actor is \
         adapter)",
        |ev| ev[133]["actor"] = adapter(),
    );
}

#[test]
fn check_evidence_of_failed_check() {
    check(
        F14,
        125,
        "item ac_tests: evidence check chk_ZZZZZZZZZZZZZZZZZZZZZZZZ01 is failed, not passed",
        |ev| {
            let cid = zid("chk", 1);
            let mut started = new_event(
                ev,
                121,
                "check.started",
                orch(),
                json!({"check_id": cid, "name": "cargo test", "origin": "local",
                    "command": ["cargo", "test"], "cwd": "."}),
                1,
            );
            started["task_id"] = ev[121]["task_id"].clone();
            let mut finished = new_event(
                ev,
                121,
                "check.finished",
                orch(),
                json!({"check_id": cid, "state": "failed", "exit_code": 1}),
                2,
            );
            finished["task_id"] = ev[121]["task_id"].clone();
            ev.insert(122, finished);
            ev.insert(122, started);
            evidence_from(ev, 124, "ac_tests", &json!({"check_id": cid}));
        },
    );
}

#[test]
fn defined_with_passed_item() {
    check(
        F14,
        96,
        "change defined: every item starts failing (item ac_docs is passed)",
        |ev| item_mut(&mut ev[95], "ac_docs")["status"] = json!("passed"),
    );
}

#[test]
fn defined_with_evidence() {
    check(
        F14,
        96,
        "change defined: items carry no evidence (item ac_docs)",
        |ev| {
            item_mut(&mut ev[95], "ac_docs")["evidence"] =
                json!({"user_confirmed_at": ev[95]["recorded_at"].clone()});
        },
    );
}

#[test]
fn checklist_item_id_repeated() {
    check(
        F14,
        96,
        "task.acceptance_recorded: a checklist holds 1 to 64 items with unique item_id",
        |ev| {
            let first = items_mut(&mut ev[95])[0].clone();
            items_mut(&mut ev[95])[1] = first;
        },
    );
}

#[test]
fn acceptance_by_policy() {
    check(
        F14,
        96,
        "task.acceptance_recorded is written by the user, the orchestrator or the adapter",
        |ev| ev[95]["actor"] = policy(),
    );
}

#[test]
fn verdict_by_adapter() {
    check(
        F14,
        132,
        "session.review_verdict_recorded is written by the orchestrator",
        |ev| ev[131]["actor"] = json!({"kind": "adapter", "id": "codex"}),
    );
}

#[test]
fn verdict_after_reviewer_closed() {
    check(
        F14,
        133,
        "session.review_verdict_recorded is written before the reviewer session is closed or \
         failed (session is closed)",
        |ev| swap_keep_time(ev, 131, 132),
    );
}

#[test]
fn unparseable_without_error() {
    check(
        F14,
        159,
        "verdict unparseable requires error and zero counts",
        |ev| {
            remove(&mut ev[158]["payload"], "error");
        },
    );
}

#[test]
fn unparseable_with_counts() {
    check(
        F14,
        159,
        "verdict unparseable requires error and zero counts",
        |ev| {
            ev[158]["payload"]["blocking_count"] = json!(1);
        },
    );
}

#[test]
fn mergeable_with_error() {
    check(
        F14,
        132,
        "verdict mergeable/blocking carries no error",
        |ev| {
            ev[131]["payload"]["error"] = json!("bad_json");
        },
    );
}

#[test]
fn verdict_denial_limit_without_event() {
    check(
        F14,
        158,
        "error denial_limit needs an earlier session.denial_limit_reached of this session",
        |ev| {
            assert_eq!(ev[157]["type"], "session.denial_limit_reached");
            ev.remove(157);
        },
    );
}

#[test]
fn defined_by_orchestrator() {
    check(
        F14,
        96,
        "change defined is written only by the user",
        |ev| {
            ev[95]["actor"] = orch();
        },
    );
}

#[test]
fn defined_in_review() {
    check(
        F14,
        123,
        "change defined only while the task is queued, preparing or running (task is review)",
        |ev| {
            let e = clone_ev(&ev[95], 1, Some(&ev[121]["recorded_at"]));
            ev.insert(122, e);
        },
    );
}

#[test]
fn item_changed_without_item_id() {
    check(
        F14,
        136,
        "item_id is required exactly when change is item_changed",
        |ev| remove(&mut ev[135]["payload"], "item_id"),
    );
}

#[test]
fn item_changed_without_checklist() {
    // Without the definition (seq 96) the adapter's claim moves up to seq 105.
    check(
        F14,
        105,
        "change item_changed needs an earlier checklist of this task",
        |ev| {
            ev.remove(95);
        },
    );
}

#[test]
fn item_changed_two_items() {
    check(
        F14,
        136,
        "item_changed changes only item ac_docs (item ac_tests differs from the previous \
         checklist)",
        |ev| {
            let tests = item_mut(&mut ev[135], "ac_tests");
            tests["status"] = json!("failing");
            remove(tests, "evidence");
        },
    );
}

#[test]
fn item_changed_keeps_status() {
    check(
        F14,
        136,
        "item_changed must change the status of item ac_docs (it stays failing)",
        |ev| {
            let docs = item_mut(&mut ev[135], "ac_docs");
            docs["status"] = json!("failing");
            remove(docs, "evidence");
        },
    );
}

#[test]
fn item_changed_rewrites_description() {
    check(
        F14,
        136,
        "item_changed changes only the status and evidence of item ac_docs",
        |ev| item_mut(&mut ev[135], "ac_docs")["description"] = json!("Something else."),
    );
}

#[test]
fn item_changed_drops_an_item() {
    check(
        F14,
        136,
        "item_changed keeps the items of the previous checklist (change defined replaces them)",
        |ev| {
            items_mut(&mut ev[135]).remove(0);
        },
    );
}

#[test]
fn check_evidence_before_verifying() {
    check(
        F14,
        123,
        "item ac_tests: evidence check chk_01JDQ014000000000000000002 finished before the task \
         last entered verifying",
        |ev| {
            let cid = ev[108]["payload"]["check_id"].clone();
            assert_eq!(ev[108]["payload"]["name"], "cargo test");
            evidence_from(ev, 122, "ac_tests", &json!({"check_id": cid}));
        },
    );
}

#[test]
fn check_evidence_of_other_name() {
    check(
        F14,
        123,
        "item ac_tests: evidence check chk_01JDQ014000000000000000004 is named cargo test, not \
         cargo nextest",
        |ev| {
            for e in ev
                .iter_mut()
                .filter(|e| e["type"] == "task.acceptance_recorded")
            {
                item_mut(e, "ac_tests")["verification"]["check_name"] = json!("cargo nextest");
            }
        },
    );
}

#[test]
fn check_evidence_on_manual_item() {
    check(
        F14,
        123,
        "item ac_tests is verified manually: only the user marks it passed",
        |ev| {
            for e in ev
                .iter_mut()
                .filter(|e| e["type"] == "task.acceptance_recorded")
            {
                item_mut(e, "ac_tests")["verification"] = json!({"kind": "manual"});
            }
        },
    );
}

#[test]
fn orchestrator_passes_without_check_id() {
    check(
        F14,
        123,
        "item ac_tests marked passed by the orchestrator needs evidence check_id",
        |ev| {
            let at = ev[122]["recorded_at"].clone();
            evidence_from(ev, 122, "ac_tests", &json!({"user_confirmed_at": at}));
        },
    );
}

#[test]
fn user_passed_without_evidence() {
    check(
        F14,
        136,
        "item ac_docs marked passed by the user needs evidence user_confirmed_at",
        |ev| remove(item_mut(&mut ev[135], "ac_docs"), "evidence"),
    );
}

#[test]
fn claimed_by_user() {
    check(
        F14,
        106,
        "item ac_changelog: only the adapter claims an item (actor is user)",
        |ev| ev[105]["actor"] = user(),
    );
}

#[test]
fn adapter_marks_item_failing() {
    check(
        F14,
        114,
        "item ac_changelog: only the user or the orchestrator marks an item failing (actor is \
         adapter)",
        |ev| ev[113]["actor"] = adapter(),
    );
}

#[test]
fn ack_on_other_transition() {
    check(
        F14,
        122,
        "acceptance_ack only on review to pr/completed (T28/T29)",
        |ev| ev[121]["payload"]["acceptance_ack"] = json!({"unverified_item_ids": ["ac_docs"]}),
    );
}

#[test]
fn ack_items_mismatch() {
    check(
        F14,
        135,
        "acceptance_ack.unverified_item_ids must be the items of the task's latest checklist \
         that are not passed (ac_docs)",
        |ev| {
            ev[134]["payload"]["acceptance_ack"]["unverified_item_ids"] =
                json!(["ac_docs", "ac_tests"]);
        },
    );
}

#[test]
fn t28_unverified_without_ack() {
    check(
        F14,
        135,
        "T28 while acceptance items are not passed (ac_docs) needs acceptance_ack",
        |ev| remove(&mut ev[134]["payload"], "acceptance_ack"),
    );
}

#[test]
fn denial_after_verdict() {
    check(
        F14,
        133,
        "a reviewer session's session.denial_limit_reached must come before its \
         session.review_verdict_recorded",
        |ev| {
            let mut e = clone_ev(&ev[157], 1, Some(&ev[131]["recorded_at"]));
            e["task_id"] = ev[131]["task_id"].clone();
            e["session_id"] = ev[131]["session_id"].clone();
            ev.insert(132, e);
        },
    );
}

#[test]
fn mergeable_after_denial() {
    check(
        F14,
        159,
        "after a session.denial_limit_reached the reviewer's verdict is only unparseable with \
         error denial_limit",
        |ev| {
            ev[158]["payload"]["verdict"] = json!("mergeable");
            remove(&mut ev[158]["payload"], "error");
        },
    );
}

// ---------------------------------------------------------------------------------------------

/// ADR-0003 §9: two writers race to record operations with the same idempotency_key; the append
/// transactions serialize and exactly one is accepted.
#[test]
fn two_writers_same_idempotency_key() {
    let ev = load(F01);
    let dir = common::temp_dir();
    let store = Arc::new(Store::open(common::opts(&dir)).unwrap());
    // Fixture 01 up to the PR checkpoint (task in `pr`), stamped by the store.
    for e in &ev[..37] {
        let mut envelope: EventEnvelope = serde_json::from_value(e.clone()).unwrap();
        envelope.seq = 0;
        store
            .transact(|tx| tx.append(NewEvent { envelope }).map(|_| ()))
            .unwrap();
    }
    let barrier = Arc::new(Barrier::new(2));
    let writers: Vec<_> = (1..=2u32)
        .map(|n| {
            let (store, barrier) = (Arc::clone(&store), Arc::clone(&barrier));
            let mut rec = clone_ev(&ev[37], n, None);
            rec["payload"]["operation_id"] = json!(zid("op", n));
            rec["payload"]["approval_id"] = json!(zid("apr", n));
            rec["seq"] = json!(0);
            std::thread::spawn(move || {
                let envelope: EventEnvelope = serde_json::from_value(rec).unwrap();
                barrier.wait();
                store.transact(|tx| tx.append(NewEvent { envelope }).map(|_| ()))
            })
        })
        .collect();
    let results: Vec<_> = writers.into_iter().map(|w| w.join().unwrap()).collect();
    let accepted = results.iter().filter(|r| r.is_ok()).count();
    assert_eq!(accepted, 1, "{results:?}");
    let refused = results.into_iter().find_map(|r| r.err()).unwrap();
    match refused {
        Error::Rejected(m) => assert!(m.contains("non-repeatable work must not be redone"), "{m}"),
        other => panic!("not a rejection: {other:?}"),
    }
    let task = agentdock_core::TaskId::parse(ev[0]["task_id"].as_str().unwrap()).unwrap();
    assert_eq!(store.operations_of(&task).unwrap().len(), 1);
}
