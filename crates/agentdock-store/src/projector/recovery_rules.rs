//! Crash-recovery bracket rules (P2-6; ADR-0003 §9 "Crash recovery" row;
//! checkpoint-and-replay.md "Crash recovery").
//!
//! Mirrors `validate_fixtures.py`: the recovery part of `envelope()` (allow-list and bracket),
//! `recovery_started` / `recovery_completed`, `_note_recovery`, and the `must_unarchive` rule of
//! `apply()` for events inside the bracket. The bracket lives in `meta` under `recovery_open`
//! (absent: no recovery in progress), so a crash inside it leaves it open for the next
//! `Store::recover`. Runs after the per-type checks of `apply` / `lifecycle`, so an event both
//! reject keeps the per-type message; the refused event is the same.

use std::collections::BTreeSet;

use agentdock_core::payload::approval::ResolvedState;
use agentdock_core::payload::check::CheckFinishState;
use agentdock_core::payload::operation::{AbandonReason, OutcomeUnknownCause};
use agentdock_core::payload::session::UnarchivedBy;
use agentdock_core::payload::RecoveryCompletedPayload;
use agentdock_core::{
    ActorKind, EventBody, EventEnvelope, InterruptionReason, SessionState, SessionTrigger,
    TaskState,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use super::Reject;

type R<T> = std::result::Result<T, Reject>;

const KEY: &str = "recovery_open";
const LIVE: &str = "('starting', 'idle', 'active', 'awaiting_permission', 'suspended')";
const IN_FLIGHT: &str = "('preparing', 'running', 'awaiting_approval', 'verifying', 'review', \
                         'pr', 'ci')";

/// An open recovery bracket: what the recovery events inside it changed so far.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Bracket {
    pub(crate) tasks: BTreeSet<String>,
    pub(crate) sessions: BTreeSet<String>,
    pub(crate) approvals: BTreeSet<String>,
    pub(crate) ops: BTreeSet<String>,
    pub(crate) abandoned: BTreeSet<String>,
    pub(crate) checks: BTreeSet<String>,
    /// For `RecoveryReport::sessions_unarchived` only; not in `system.recovery_completed`.
    pub(crate) unarchived: BTreeSet<String>,
    /// Archived sessions a recovery event made wait: the next event must unarchive them.
    pub(crate) must_unarchive: BTreeSet<String>,
}

/// The open bracket, if recovery is in progress.
pub(crate) fn bracket(conn: &Connection) -> R<Option<Bracket>> {
    let raw: Option<String> = conn
        .query_row("SELECT value FROM meta WHERE key = ?1", [KEY], |r| r.get(0))
        .optional()?;
    Ok(raw.map(|s| serde_json::from_str(&s)).transpose()?)
}

fn save(conn: &Connection, b: &Bracket) -> R<()> {
    conn.execute(
        "INSERT INTO meta (key, value) VALUES (?1, ?2) \
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![KEY, serde_json::to_string(b)?],
    )?;
    Ok(())
}

/// `RECOVERY_WRITES`: the only events (and payloads) the recovery actor may write.
fn allowed(body: &EventBody) -> bool {
    match body {
        EventBody::ApprovalResolved(p) => p.state == ResolvedState::Invalidated,
        EventBody::OperationOutcomeUnknown(p) => p.cause == OutcomeUnknownCause::HostCrash,
        EventBody::OperationAbandoned(p) => p.reason == AbandonReason::HostRecovery,
        EventBody::CheckFinished(p) => p.state == CheckFinishState::OutcomeUnknown,
        EventBody::SessionStateChanged(p) => {
            p.to == SessionState::Disconnected && p.trigger == SessionTrigger::HostRecovery
        }
        EventBody::TaskStateChanged(p) => {
            p.to == TaskState::Interrupted
                && p.interruption.as_ref().map(|i| i.reason)
                    == Some(InterruptionReason::HostCrashed)
        }
        EventBody::SessionUnarchived(p) => p.by == UnarchivedBy::System,
        EventBody::SystemRecoveryStarted(_) | EventBody::SystemRecoveryCompleted(_) => true,
        _ => false,
    }
}

fn is_system(body: &EventBody) -> bool {
    matches!(
        body,
        EventBody::SystemRecoveryStarted(_) | EventBody::SystemRecoveryCompleted(_)
    )
}

/// Checks the event against the bracket, then records what it changed (after the projection
/// update of the same transaction).
pub(super) fn apply(conn: &Connection, ev: &EventEnvelope, body: &EventBody) -> R<()> {
    let open = bracket(conn)?;
    let recovery = ev.actor.kind == ActorKind::Recovery;
    if open.is_some() && !is_system(body) && !recovery {
        return Err(Reject(
            "only recovery-actor events may be written while recovery is in progress".into(),
        ));
    }
    if recovery && !allowed(body) {
        return Err(Reject(
            "the recovery actor may only invalidate approvals, mark started operations/running \
             checks outcome_unknown{host_crash}, abandon recorded operations (host_recovery), \
             disconnect sessions (host_recovery), interrupt tasks (host_crashed) and unarchive \
             (by: system) an archived session that these events made wait"
                .into(),
        ));
    }
    if recovery && open.is_none() && !matches!(body, EventBody::SystemRecoveryStarted(_)) {
        return Err(Reject(
            "recovery-actor events are only written between system.recovery_started and \
             system.recovery_completed"
                .into(),
        ));
    }
    if let Some(sid) = open.as_ref().and_then(|b| b.must_unarchive.iter().next()) {
        let unarchives = matches!(body, EventBody::SessionUnarchived(p) if p.by == UnarchivedBy::System)
            && ev.session_id.as_ref().is_some_and(|s| {
                open.as_ref()
                    .is_some_and(|b| b.must_unarchive.contains(s.as_str()))
            });
        if !unarchives {
            return Err(Reject(format!(
                "archived session {sid} is waiting for the user; session.unarchived{{by: system}} \
                 must be written in the same transaction"
            )));
        }
    }
    match (body, open) {
        (EventBody::SystemRecoveryStarted(_), open) => {
            if open.is_some() {
                return Err(Reject("recovery already in progress".into()));
            }
            if !recovery {
                return Err(Reject("recovery events need the recovery actor".into()));
            }
            save(conn, &Bracket::default())
        }
        (EventBody::SystemRecoveryCompleted(_), None) => {
            Err(Reject("recovery_completed without recovery_started".into()))
        }
        (EventBody::SystemRecoveryCompleted(p), Some(b)) => {
            if !recovery {
                return Err(Reject(
                    "system.recovery_completed is written by the recovery actor".into(),
                ));
            }
            end_state(conn)?;
            lists(&b, p)?;
            conn.execute("DELETE FROM meta WHERE key = ?1", [KEY])?;
            Ok(())
        }
        (_, Some(mut b)) => {
            note(&mut b, ev, body);
            if let Some(task) = &ev.task_id {
                let waiting = waiting(conn, task.as_str())?;
                b.must_unarchive
                    .extend(archived(conn, task.as_str(), &waiting)?);
            }
            save(conn, &b)
        }
        (_, None) => Ok(()),
    }
}

/// `_note_recovery`: the entities an event inside the bracket changed.
fn note(b: &mut Bracket, ev: &EventEnvelope, body: &EventBody) {
    let sid = ev.session_id.as_ref().map(|s| s.as_str().to_owned());
    let tid = ev.task_id.as_ref().map(|t| t.as_str().to_owned());
    match body {
        EventBody::TaskStateChanged(p) if p.to == TaskState::Interrupted => b.tasks.extend(tid),
        EventBody::SessionStateChanged(p) if p.to == SessionState::Disconnected => {
            b.sessions.extend(sid)
        }
        EventBody::ApprovalResolved(p) if p.state == ResolvedState::Invalidated => {
            b.approvals.insert(p.approval_id.as_str().to_owned());
        }
        EventBody::OperationOutcomeUnknown(p) => {
            b.ops.insert(p.operation_id.as_str().to_owned());
        }
        EventBody::OperationAbandoned(p) => {
            b.abandoned.insert(p.operation_id.as_str().to_owned());
        }
        EventBody::CheckFinished(p) if p.state == CheckFinishState::OutcomeUnknown => {
            b.checks.insert(p.check_id.as_str().to_owned());
        }
        EventBody::SessionUnarchived(_) => {
            if let Some(s) = sid {
                b.must_unarchive.remove(&s);
                b.unarchived.insert(s);
            }
        }
        _ => {}
    }
}

fn first(conn: &Connection, sql: &str) -> R<Option<(String, String)>> {
    Ok(conn
        .query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?)
}

/// `recovery_completed`: nothing may be left pending, unused, open, running, live or in flight.
fn end_state(conn: &Connection) -> R<()> {
    if let Some((id, state)) = first(
        conn,
        "SELECT approval_id, state FROM approvals WHERE state = 'pending' OR (state = 'approved' \
         AND source = 'host_policy' AND consumed = 0) ORDER BY requested_seq LIMIT 1",
    )? {
        return Err(Reject(if state == "pending" {
            format!("approval {id} still pending after recovery")
        } else {
            format!(
                "approval {id} is approved but unused after recovery; a grant never survives a \
                 crash"
            )
        }));
    }
    let checks = [
        (
            "SELECT operation_id, state FROM operations WHERE state IN ('started', 'recorded') \
             ORDER BY recorded_seq LIMIT 1"
                .to_owned(),
            ("operation", ""),
        ),
        (
            "SELECT check_id, state FROM checks WHERE state = 'running' ORDER BY started_seq \
             LIMIT 1"
                .to_owned(),
            ("check", ""),
        ),
        (
            format!("SELECT session_id, state FROM sessions WHERE state IN {LIVE} LIMIT 1"),
            ("session", " (processes do not survive a host crash)"),
        ),
        (
            format!("SELECT task_id, state FROM tasks WHERE state IN {IN_FLIGHT} LIMIT 1"),
            ("task", ""),
        ),
    ];
    for (sql, (what, why)) in checks {
        if let Some((id, state)) = first(conn, &sql)? {
            return Err(Reject(format!(
                "{what} {id} still {state} after recovery{why}"
            )));
        }
    }
    Ok(())
}

/// Python's `repr` of a sorted list of ids, so messages match the validator's.
fn py_list<'a>(ids: impl IntoIterator<Item = &'a str>) -> String {
    let mut v: Vec<&str> = ids.into_iter().collect();
    v.sort_unstable();
    let quoted: Vec<String> = v.iter().map(|s| format!("'{s}'")).collect();
    format!("[{}]", quoted.join(", "))
}

/// The id lists of `system.recovery_completed`, compared as sets, equal what the bracket changed.
fn lists(b: &Bracket, p: &RecoveryCompletedPayload) -> R<()> {
    let payload = serde_json::to_value(p)?;
    let keys = [
        ("tasks_interrupted", &b.tasks),
        ("sessions_disconnected", &b.sessions),
        ("approvals_invalidated", &b.approvals),
        ("operations_marked_unknown", &b.ops),
        ("operations_abandoned", &b.abandoned),
        ("checks_marked_unknown", &b.checks),
    ];
    for (key, actual) in keys {
        let list: Vec<&str> = payload[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .collect();
        let set: BTreeSet<&str> = list.iter().copied().collect();
        if set != actual.iter().map(String::as_str).collect() {
            return Err(Reject(format!(
                "{key} lists {}, recovery changed {}",
                py_list(list),
                py_list(actual.iter().map(String::as_str))
            )));
        }
    }
    Ok(())
}

/// Sessions of `task` that wait for the user (validate_fixtures.py `_waiting_sessions`), limited to
/// the reasons a recovery event can create or leave: `awaiting_permission`, a pending approval,
/// and the task-level `reconcile_needed`, `session_unavailable` and `phase_decision_pending`
/// (attention.md). Session-level stop reasons (`agent_turn_ended`, `output_limited`) need an idle
/// session, which recovery only ever disconnects. P8-1 replaces this with the attention function.
pub(crate) fn waiting(conn: &Connection, task: &str) -> R<BTreeSet<String>> {
    let any = |sql: &str| -> R<bool> {
        Ok(conn.query_row(&format!("SELECT EXISTS ({sql})"), [task], |r| r.get(0))?)
    };
    let state: String =
        conn.query_row("SELECT state FROM tasks WHERE task_id = ?1", [task], |r| {
            r.get(0)
        })?;
    let pending = any("SELECT 1 FROM approvals WHERE task_id = ?1 AND state = 'pending'")?;
    let task_level = match state.as_str() {
        "running" => !any(&format!(
            "SELECT 1 FROM sessions WHERE task_id = ?1 AND state IN {LIVE} \
             AND role IN ('primary', 'implementation', 'repair')"
        ))?,
        "verifying" | "review" | "pr" | "ci" => !pending
            && !any(
                "SELECT 1 FROM sessions WHERE task_id = ?1 AND state IN ('starting', 'active') \
                     UNION ALL SELECT 1 FROM checks WHERE task_id = ?1 AND state = 'running' \
                     UNION ALL SELECT 1 FROM operations WHERE task_id = ?1 AND state = 'started'",
            )?,
        _ => false,
    } || any(
        "SELECT 1 FROM operations WHERE task_id = ?1 AND state = 'outcome_unknown' \
         UNION ALL SELECT 1 FROM approvals WHERE task_id = ?1 AND state = 'pending' \
         AND session_id IS NULL",
    )?;
    let mut stmt = conn.prepare(
        "SELECT session_id FROM sessions WHERE task_id = ?1 AND (state = 'awaiting_permission' \
         OR session_id IN (SELECT session_id FROM approvals WHERE task_id = ?1 \
         AND state = 'pending') OR (?2 AND parent_session_id IS NULL))",
    )?;
    let rows = stmt.query_map(params![task, task_level], |r| r.get::<_, String>(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn archived(conn: &Connection, task: &str, waiting: &BTreeSet<String>) -> R<Vec<String>> {
    let mut stmt =
        conn.prepare("SELECT session_id FROM sessions WHERE task_id = ?1 AND archived = 1")?;
    let rows = stmt.query_map([task], |r| r.get::<_, String>(0))?;
    let all: Vec<String> = rows.collect::<rusqlite::Result<_>>()?;
    Ok(all.into_iter().filter(|s| waiting.contains(s)).collect())
}
