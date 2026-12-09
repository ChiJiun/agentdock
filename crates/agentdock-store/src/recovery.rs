//! `Store::recover` (P2-6): startup crash recovery, `docs/contracts/checkpoint-and-replay.md`
//! "Crash recovery (host restart)" steps 1-9.
//!
//! Recovery only moves things towards a safe stop and never writes a result: it disconnects
//! sessions, invalidates pending approvals and unused grants, marks started operations
//! `outcome_unknown{host_crash}`, abandons recorded ones, marks running checks `outcome_unknown`
//! and interrupts in-flight tasks (`host_crashed`, never auto-resumable). One transaction per
//! entity, in the order of the steps (line 54); the projector's bracket rules
//! (`projector::recovery_rules`) check every event again.

use agentdock_core::payload::approval::ResolvedState;
use agentdock_core::payload::check::CheckFinishState;
use agentdock_core::payload::common::Interruption;
use agentdock_core::payload::operation::{AbandonReason, OutcomeUnknownCause};
use agentdock_core::payload::session::UnarchivedBy;
use agentdock_core::payload::*;
use agentdock_core::{
    Actor, ActorKind, ApprovalId, CheckId, EventBody, EventEnvelope, InterruptionReason,
    OperationId, ProjectId, Redaction, ResumePhase, SessionId, SessionState, SessionTrigger,
    TaskId, TaskState, TaskTrigger, Timestamp,
};
use rusqlite::TransactionBehavior;

use crate::error::busy_or;
use crate::projector::{bracket, Bracket};
use crate::{Error, NewEvent, Result, Store, Tx};

/// What one call of [`Store::recover`] (together with an interrupted earlier call whose bracket
/// it closed) changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    pub tasks_interrupted: Vec<TaskId>,
    pub sessions_disconnected: Vec<SessionId>,
    pub approvals_invalidated: Vec<ApprovalId>,
    pub operations_marked_unknown: Vec<OperationId>,
    pub operations_abandoned: Vec<OperationId>,
    pub checks_marked_unknown: Vec<CheckId>,
    /// Report only: not a field of `system.recovery_completed` (`additionalProperties: false`).
    pub sessions_unarchived: Vec<SessionId>,
}

impl RecoveryReport {
    pub fn is_empty(&self) -> bool {
        self == &RecoveryReport::default()
    }
}

/// One recovery event: routing plus body.
struct Step {
    project: ProjectId,
    task: TaskId,
    session: Option<SessionId>,
    body: EventBody,
}

const LIVE: &str = "('starting', 'idle', 'active', 'awaiting_permission', 'suspended')";

/// A value read back from the projections that does not decode.
fn bad(e: impl std::fmt::Display) -> Error {
    Error::Rejected(format!("recovery: {e}"))
}

fn reject(r: crate::projector::Reject) -> Error {
    Error::Rejected(r.0)
}

/// Steps 2-7: (query, event builder). Each query returns `(id, task_id, project_id, extra)`.
type Build = fn(&str, &str) -> Result<(Option<SessionId>, EventBody)>;

fn steps() -> [(String, Build); 6] {
    let sessions = format!(
        "SELECT s.session_id, s.task_id, t.project_id, s.state FROM sessions s \
         JOIN tasks t ON t.task_id = s.task_id WHERE s.state IN {LIVE} ORDER BY s.rowid"
    );
    let approvals = |cond: &str| {
        format!(
            "SELECT a.approval_id, a.task_id, t.project_id, a.session_id FROM approvals a \
             JOIN tasks t ON t.task_id = a.task_id WHERE {cond} ORDER BY a.requested_seq"
        )
    };
    let ops = |state: &str| {
        format!(
            "SELECT o.operation_id, o.task_id, t.project_id, NULL FROM operations o \
             JOIN tasks t ON t.task_id = o.task_id WHERE o.state = '{state}' \
             ORDER BY o.recorded_seq"
        )
    };
    let invalidate: Build = |id, session| {
        let body = EventBody::ApprovalResolved(ApprovalResolvedPayload {
            approval_id: ApprovalId::parse(id).map_err(bad)?,
            state: ResolvedState::Invalidated,
            scope: None,
            policy_rule_id: None,
            refusal: None,
            acp_outcome: None,
        });
        let session = (!session.is_empty())
            .then(|| SessionId::parse(session).map_err(bad))
            .transpose()?;
        Ok((session, body))
    };
    [
        // 2. Agent processes do not survive a host crash.
        (sessions, |id, state| {
            let body = EventBody::SessionStateChanged(SessionStateChangedPayload {
                from: crate::projector::wire::<SessionState>(state).map_err(bad)?,
                to: SessionState::Disconnected,
                trigger: SessionTrigger::HostRecovery,
                turn_id: None,
                stop_reason: None,
                external_session_id: None,
                launch_method: None,
                approval_id: None,
                outcome: None,
                error: None,
            });
            Ok((Some(SessionId::parse(id).map_err(bad)?), body))
        }),
        // 3. Pending approvals are never carried over.
        (approvals("a.state = 'pending'"), invalidate),
        // 4. A grant never survives a crash.
        (
            approvals("a.state = 'approved' AND a.source = 'host_policy' AND a.consumed = 0"),
            invalidate,
        ),
        // 5. Nothing is retried.
        (ops("started"), |id, _| {
            let body = EventBody::OperationOutcomeUnknown(OperationOutcomeUnknownPayload {
                operation_id: OperationId::parse(id).map_err(bad)?,
                cause: OutcomeUnknownCause::HostCrash,
            });
            Ok((None, body))
        }),
        // 6. Never started: may be superseded later with a fresh approval.
        (ops("recorded"), |id, _| {
            let body = EventBody::OperationAbandoned(OperationAbandonedPayload {
                operation_id: OperationId::parse(id).map_err(bad)?,
                reason: AbandonReason::HostRecovery,
            });
            Ok((None, body))
        }),
        // 7. A running check's result is unknown.
        (
            "SELECT c.check_id, c.task_id, t.project_id, NULL FROM checks c \
             JOIN tasks t ON t.task_id = c.task_id WHERE c.state = 'running' \
             ORDER BY c.started_seq"
                .to_owned(),
            |id, _| {
                let body = EventBody::CheckFinished(CheckFinishedPayload {
                    check_id: CheckId::parse(id).map_err(bad)?,
                    state: CheckFinishState::OutcomeUnknown,
                    exit_code: None,
                    duration_ms: None,
                    artifact: None,
                });
                Ok((None, body))
            },
        ),
    ]
}

impl Store {
    /// Startup crash recovery (checkpoint-and-replay.md "Crash recovery", steps 1-9).
    ///
    /// If nothing needs changing (and no bracket is open), writes **no** events and returns an
    /// empty report. Otherwise writes `system.recovery_started` (unless a crash inside an
    /// earlier recovery left the bracket open: then it continues inside it), one transaction per
    /// entity in the order of steps 2..8 (each followed by step 8a's `session.unarchived{by:
    /// system}` where needed), then `system.recovery_completed`. A second call is a no-op.
    ///
    /// `now` is the `occurred_at` of the recovery events and must not be in the future.
    /// No command may be processed before this returns.
    pub fn recover(&self, now: Timestamp) -> Result<RecoveryReport> {
        self.verify_events()?;
        let open = bracket(&self.lock().conn).map_err(reject)?.is_some();
        if !open && !self.needs_recovery()? {
            return Ok(RecoveryReport::default());
        }
        if !open {
            let last = self.head_seq(&self.authority)?;
            let body = EventBody::SystemRecoveryStarted(RecoveryStartedPayload {
                // No run ids are tracked yet (P3-7 owns the app lifecycle).
                previous_run_id: "unknown".to_owned(),
                last_seq_before_crash: last,
            });
            self.transact(|tx| self.append_recovery(tx, now, None, &body).map(|_| ()))?;
        }
        for (sql, build) in steps() {
            for row in self.rows(&sql, [])? {
                let (session, body) = build(&row[0], &row[3])?;
                let step = Step {
                    project: ProjectId::parse(&row[2]).map_err(bad)?,
                    task: TaskId::parse(&row[1]).map_err(bad)?,
                    session,
                    body,
                };
                self.transact(|tx| self.append_step(tx, now, &step))?;
            }
        }
        // 8. In-flight tasks: interrupted, never auto-resumable.
        let tasks = "SELECT task_id, project_id, state, \
                     COALESCE(awaiting_return_state, resume_phase), awaiting_approval_id \
                     FROM tasks WHERE state IN ('preparing', 'running', 'awaiting_approval', \
                     'verifying', 'review', 'pr', 'ci') ORDER BY rowid";
        for row in self.rows(tasks, [])? {
            let step = self.interrupt(&row)?;
            self.transact(|tx| self.append_step(tx, now, &step))?;
        }
        // 9. The lists cover the whole bracket, including an interrupted earlier run.
        self.transact(|tx| {
            let b = bracket(tx.sql()).map_err(reject)?.unwrap_or_default();
            let report = report(&b)?;
            let body = EventBody::SystemRecoveryCompleted(RecoveryCompletedPayload {
                tasks_interrupted: report.tasks_interrupted.clone(),
                sessions_disconnected: report.sessions_disconnected.clone(),
                approvals_invalidated: report.approvals_invalidated.clone(),
                operations_marked_unknown: report.operations_marked_unknown.clone(),
                operations_abandoned: report.operations_abandoned.clone(),
                checks_marked_unknown: report.checks_marked_unknown.clone(),
            });
            self.append_recovery(tx, now, None, &body)?;
            Ok(report)
        })
    }

    /// Step 1: `seq` contiguous; projections consistent with the last events (rebuilt if not).
    fn verify_events(&self) -> Result<()> {
        let guard = self.lock();
        let (rows, head): (i64, i64) = guard.conn.query_row(
            "SELECT COUNT(*), COALESCE(MAX(seq), 0) FROM events WHERE authority_id = ?1",
            [self.authority.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if rows != head {
            return Err(Error::Rejected(format!(
                "recovery: events of {} are not contiguous ({rows} rows, head {head})",
                self.authority.as_str()
            )));
        }
        // Every event stamps `last_seq` on its task and session rows (projector `route`).
        let stale: i64 = guard.conn.query_row(
            "SELECT (SELECT COUNT(*) FROM (SELECT task_id AS id, MAX(seq) AS m FROM events \
               WHERE task_id IS NOT NULL GROUP BY task_id) e \
               LEFT JOIN tasks t ON t.task_id = e.id WHERE t.last_seq IS NOT e.m) \
             + (SELECT COUNT(*) FROM tasks WHERE task_id NOT IN \
               (SELECT task_id FROM events WHERE task_id IS NOT NULL)) \
             + (SELECT COUNT(*) FROM (SELECT session_id AS id, MAX(seq) AS m FROM events \
               WHERE session_id IS NOT NULL GROUP BY session_id) e \
               LEFT JOIN sessions s ON s.session_id = e.id WHERE s.last_seq IS NOT e.m) \
             + (SELECT COUNT(*) FROM sessions WHERE session_id NOT IN \
               (SELECT session_id FROM events WHERE session_id IS NOT NULL))",
            [],
            |r| r.get(0),
        )?;
        drop(guard);
        if stale > 0 {
            self.rebuild_projections()?;
        }
        Ok(())
    }

    /// Replays every event through the projector into empty projections, in one transaction.
    /// A refusal rolls everything back (fail closed).
    ///
    /// Public only for the store's own tests (`rebuild_matches_append_for_every_fixture`,
    /// CONVENTIONS §0 rule 7); not product API. Preconditions: it takes the store mutex itself,
    /// so never call it while holding it (for example inside [`Store::transact`]); it deletes
    /// every projection row (`projects`, `tasks`, `sessions`, `turns`, `approvals`, `operations`,
    /// `checks`) and the `recovery_open` bracket in `meta`, then rebuilds them from the events;
    /// on any refusal everything is rolled back and the previous projections stay.
    #[doc(hidden)]
    pub fn rebuild_projections(&self) -> Result<()> {
        let mut guard = self.lock();
        let tx = guard
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(busy_or)?;
        tx.execute_batch(
            "DELETE FROM checks; DELETE FROM operations; DELETE FROM approvals; \
             DELETE FROM turns; DELETE FROM sessions; DELETE FROM tasks; DELETE FROM projects; \
             DELETE FROM meta WHERE key = 'recovery_open';",
        )?;
        let events: Vec<String> = {
            let mut stmt = tx
                .prepare("SELECT envelope_json FROM events WHERE authority_id = ?1 ORDER BY seq")?;
            let rows = stmt.query_map([self.authority.as_str()], |r| r.get(0))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        for json in events {
            let env: EventEnvelope =
                serde_json::from_str(&json).map_err(|e| Error::Rejected(e.to_string()))?;
            let body = env.body().map_err(|e| Error::Rejected(e.to_string()))?;
            self.projector.apply(&tx, &env, &body).map_err(|r| {
                Error::Rejected(format!("projection rebuild at seq {}: {r}", env.seq))
            })?;
        }
        tx.commit().map_err(busy_or)?;
        Ok(())
    }

    fn needs_recovery(&self) -> Result<bool> {
        let guard = self.lock();
        Ok(guard.conn.query_row(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM sessions WHERE state IN {LIVE}) \
                 OR EXISTS (SELECT 1 FROM approvals WHERE state = 'pending' OR (state = \
                 'approved' AND source = 'host_policy' AND consumed = 0)) \
                 OR EXISTS (SELECT 1 FROM operations WHERE state IN ('started', 'recorded')) \
                 OR EXISTS (SELECT 1 FROM checks WHERE state = 'running') \
                 OR EXISTS (SELECT 1 FROM tasks WHERE state IN ('preparing', 'running', \
                 'awaiting_approval', 'verifying', 'review', 'pr', 'ci'))"
            ),
            [],
            |r| r.get(0),
        )?)
    }

    /// Rows of text columns; NULL reads as "".
    fn rows<P: rusqlite::Params>(&self, sql: &str, params: P) -> Result<Vec<Vec<String>>> {
        let guard = self.lock();
        let mut stmt = guard.conn.prepare(sql)?;
        let n = stmt.column_count();
        let rows = stmt.query_map(params, |r| {
            (0..n)
                .map(|i| Ok(r.get::<_, Option<String>>(i)?.unwrap_or_default()))
                .collect::<rusqlite::Result<Vec<String>>>()
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Step 8 for one task row `(task_id, project_id, state, return_state or resume_phase,
    /// awaiting_approval_id)`.
    fn interrupt(&self, row: &[String]) -> Result<Step> {
        let (task, from) = (
            &row[0],
            crate::projector::wire::<TaskState>(&row[2]).map_err(bad)?,
        );
        // Interruption.phase: the phase being left; the return_state when leaving
        // awaiting_approval; the resume_phase being restored when leaving preparing, else running.
        let phase = match from {
            TaskState::AwaitingApproval | TaskState::Preparing if row[3].is_empty() => {
                ResumePhase::Running
            }
            TaskState::AwaitingApproval | TaskState::Preparing => {
                crate::projector::wire::<ResumePhase>(&row[3]).map_err(bad)?
            }
            other => crate::projector::wire::<ResumePhase>(other.as_str()).map_err(bad)?,
        };
        let open = self
            .rows(
                "SELECT operation_id FROM operations WHERE task_id = ?1 \
                 AND state = 'outcome_unknown' ORDER BY recorded_seq",
                [task],
            )?
            .iter()
            .map(|r| OperationId::parse(&r[0]).map_err(bad))
            .collect::<Result<Vec<_>>>()?;
        let approval_id = (from == TaskState::AwaitingApproval)
            .then(|| ApprovalId::parse(&row[4]).map_err(bad))
            .transpose()?;
        let body = EventBody::TaskStateChanged(TaskStateChangedPayload {
            from,
            to: TaskState::Interrupted,
            trigger: TaskTrigger::Interruption,
            resume_phase: None,
            return_state: None,
            approval_id,
            interruption: Some(Interruption {
                reason: InterruptionReason::HostCrashed,
                phase,
                detail: None,
                retry_hint: None,
                auto_resume_armed: false,
                summary_id: None,
                open_operation_ids: (!open.is_empty()).then_some(open),
            }),
            failure: None,
            checkpoint_id: None,
            acceptance_ack: None,
        });
        Ok(Step {
            project: ProjectId::parse(&row[1]).map_err(bad)?,
            task: TaskId::parse(task).map_err(bad)?,
            session: None,
            body,
        })
    }

    /// One entity's transaction: its recovery event, then step 8a for every archived session the
    /// event made wait (the projector computes them; `session.unarchived` must come next).
    fn append_step(&self, tx: &mut Tx<'_>, now: Timestamp, step: &Step) -> Result<()> {
        let routing = Some((
            step.project.clone(),
            step.task.clone(),
            step.session.clone(),
        ));
        self.append_recovery(tx, now, routing, &step.body)?;
        let waiting = bracket(tx.sql())
            .map_err(reject)?
            .unwrap_or_default()
            .must_unarchive;
        for sid in waiting {
            let body = EventBody::SessionUnarchived(SessionUnarchivedPayload {
                by: UnarchivedBy::System,
            });
            let routing = Some((
                step.project.clone(),
                step.task.clone(),
                Some(SessionId::parse(&sid).map_err(bad)?),
            ));
            self.append_recovery(tx, now, routing, &body)?;
        }
        Ok(())
    }

    fn append_recovery(
        &self,
        tx: &mut Tx<'_>,
        now: Timestamp,
        routing: Option<(ProjectId, TaskId, Option<SessionId>)>,
        body: &EventBody,
    ) -> Result<EventEnvelope> {
        let (project, task, session) = match routing {
            Some((p, t, s)) => (Some(p), Some(t), s),
            None => (None, None, None),
        };
        let envelope = EventEnvelope::new_live(
            self.authority.clone(),
            project,
            task,
            session,
            Actor {
                kind: ActorKind::Recovery,
                id: None,
            },
            body,
            Redaction {
                policy_version: 1,
                applied_rules: Vec::new(),
            },
            now,
            now,
        );
        tx.append(NewEvent { envelope })
    }
}

fn report(b: &Bracket) -> Result<RecoveryReport> {
    fn ids<T>(
        set: &std::collections::BTreeSet<String>,
        parse: fn(&str) -> std::result::Result<T, agentdock_core::ids::IdError>,
    ) -> Result<Vec<T>> {
        set.iter().map(|s| parse(s).map_err(bad)).collect()
    }
    Ok(RecoveryReport {
        tasks_interrupted: ids(&b.tasks, TaskId::parse)?,
        sessions_disconnected: ids(&b.sessions, SessionId::parse)?,
        approvals_invalidated: ids(&b.approvals, ApprovalId::parse)?,
        operations_marked_unknown: ids(&b.ops, OperationId::parse)?,
        operations_abandoned: ids(&b.abandoned, OperationId::parse)?,
        checks_marked_unknown: ids(&b.checks, CheckId::parse)?,
        sessions_unarchived: ids(&b.unarchived, SessionId::parse)?,
    })
}
