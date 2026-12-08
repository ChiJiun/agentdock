//! One projection update per event type; transitions are checked before anything is written.

use agentdock_core::payload::common::{AcknowledgementMethod, Interruption};
use agentdock_core::payload::operation::ReconcileFinding;
use agentdock_core::payload::session::{OutputLimitAction, UnarchivedBy};
use agentdock_core::payload::{
    ApprovalRequestedPayload, ApprovalResolvedPayload, CheckFinishedPayload, CheckStartedPayload,
    OperationRecordedPayload, SessionCreatedPayload, SessionStateChangedPayload,
    TaskCreatedPayload, TaskStateChangedPayload,
};
use agentdock_core::transitions::{
    check_session_transition, check_task_transition, SessionFacts, SessionTransitionRequest,
    TaskFacts, TaskTransitionRequest, TransitionTable,
};
use agentdock_core::{
    ApprovalSource, EventBody, EventEnvelope, InterruptionReason, OperationId, OperationState,
    SessionState, SessionTrigger, TaskState, TaskTrigger,
};
use rusqlite::{params, OptionalExtension, Transaction};
use serde::Serialize;

use super::facts::{load_session, load_task, session_facts, task_facts};
use super::lifecycle;
use super::{name, Reject};

type R<T> = std::result::Result<T, Reject>;

fn json<T: Serialize>(v: &T) -> R<String> {
    Ok(serde_json::to_string(v)?)
}

fn opt_json<T: Serialize>(v: Option<&T>) -> R<Option<String>> {
    v.map(json).transpose()
}

fn opt_name<T: Serialize>(v: Option<&T>) -> R<Option<String>> {
    v.map(name).transpose()
}

/// Ids of the event, as the envelope carries them (P2-1 validated presence per type).
struct Ids<'e> {
    seq: i64,
    at: String,
    task: Option<&'e str>,
    session: Option<&'e str>,
    project: Option<&'e str>,
}

impl Ids<'_> {
    fn task(&self) -> R<&str> {
        self.task
            .ok_or_else(|| Reject("event has no task_id".into()))
    }
    fn session(&self) -> R<&str> {
        self.session
            .ok_or_else(|| Reject("event has no session_id".into()))
    }
    fn project(&self) -> R<&str> {
        self.project
            .ok_or_else(|| Reject("event has no project_id".into()))
    }
}

/// UPDATE that must hit exactly one row.
fn update_one(tx: &Transaction<'_>, sql: &str, p: impl rusqlite::Params, what: &str) -> R<()> {
    match tx.execute(sql, p)? {
        1 => Ok(()),
        _ => Err(Reject(format!("unknown {what}"))),
    }
}

pub(super) fn apply(
    table: &TransitionTable,
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    body: &EventBody,
) -> R<()> {
    let ids = Ids {
        seq: i64::try_from(ev.seq)?,
        at: ev.occurred_at.to_rfc3339_millis(),
        task: ev.task_id.as_ref().map(|t| t.as_str()),
        session: ev.session_id.as_ref().map(|s| s.as_str()),
        project: ev.project_id.as_ref().map(|p| p.as_str()),
    };
    route(tx, &ids, body)?;
    lifecycle::before(tx, ev, body)?;
    match body {
        EventBody::TaskCreated(p) => task_created(table, tx, ev, &ids, p),
        EventBody::TaskStateChanged(p) => task_state_changed(table, tx, ev, &ids, p),
        EventBody::TaskPolicyUpdated(p) => {
            let task = ids.task()?;
            let core = load_task(tx, task)?;
            // Disabling the matching flag disarms a pending auto-resume; enabling never arms one.
            let interruption = core.interruption.map(|mut i| {
                let allowed = match i.reason {
                    InterruptionReason::QuotaExhausted => p.auto_resume_policy.on_quota_reset,
                    InterruptionReason::RateLimited => p.auto_resume_policy.on_rate_limit,
                    _ => false,
                };
                i.auto_resume_armed &= allowed;
                i
            });
            tx.execute(
                "UPDATE tasks SET auto_resume_policy_json = ?2, interruption_json = ?3 \
                 WHERE task_id = ?1",
                params![
                    task,
                    json(&p.auto_resume_policy)?,
                    opt_json(interruption.as_ref())?
                ],
            )?;
            Ok(())
        }
        // ack_seq: the latest acknowledgement (attention "viewed" compares seqs, never time).
        EventBody::TaskOutcomeAcknowledged(_) => update_one(
            tx,
            "UPDATE tasks SET outcome_acknowledged_at = ?2, ack_seq = ?3 WHERE task_id = ?1",
            params![ids.task()?, ids.at, ids.seq],
            "task",
        ),
        // TODO(task-deletion packet): deletion and tombstoning are not implemented; fail closed.
        EventBody::TaskDeleted(_) => Err(Reject("task deletion is not supported yet".into())),
        // The latest checkpoint binds the next git_push (checkpoint-and-replay.md Rule 9).
        EventBody::TaskCheckpointRecorded(p) => update_one(
            tx,
            "UPDATE tasks SET checkpoint_seq = ?2, checkpoint_worktree_json = ?3 \
             WHERE task_id = ?1",
            params![ids.task()?, ids.seq, opt_json(p.worktree.as_ref())?],
            "task",
        ),
        EventBody::SessionCreated(p) => session_created(table, tx, ev, &ids, p),
        EventBody::SessionCapabilitiesDetected(p) => update_one(
            tx,
            "UPDATE sessions SET capability_snapshot_json = ?2, snapshot_seq = ?3 \
             WHERE session_id = ?1",
            params![ids.session()?, json(&p.snapshot)?, ids.seq],
            "session",
        ),
        EventBody::SessionStateChanged(p) => session_state_changed(table, tx, ev, &ids, p),
        EventBody::SessionResultAcknowledged(p) => update_one(
            tx,
            "UPDATE sessions SET result_acknowledged_at = ?2, ack_seq = ?4, \
             result_opened_at = CASE WHEN ?3 THEN ?2 ELSE result_opened_at END, \
             result_opened_seq = CASE WHEN ?3 THEN ?4 ELSE result_opened_seq END \
             WHERE session_id = ?1",
            params![
                ids.session()?,
                ids.at,
                p.method == AcknowledgementMethod::Opened,
                ids.seq
            ],
            "session",
        ),
        EventBody::SessionArchived(p) => update_one(
            tx,
            "UPDATE sessions SET archived = 1, archived_by = ?2 WHERE session_id = ?1",
            params![ids.session()?, name(&p.by)?],
            "session",
        ),
        EventBody::SessionUnarchived(p) => update_one(
            tx,
            "UPDATE sessions SET archived = 0, archived_by = NULL, \
             restored_by_user = CASE WHEN ?2 THEN 1 ELSE restored_by_user END \
             WHERE session_id = ?1",
            params![ids.session()?, p.by == UnarchivedBy::User],
            "session",
        ),
        EventBody::ApprovalRequested(p) => approval_requested(tx, &ids, p),
        EventBody::ApprovalResolved(p) => approval_resolved(tx, ev, &ids, p),
        EventBody::OperationRecorded(p) => operation_recorded(tx, &ids, p),
        EventBody::OperationStarted(p) => {
            set_op(
                tx,
                &ids,
                &p.operation_id,
                OperationState::Started,
                None,
                None,
            )?;
            // Consumed in the same transaction as the start (checkpoint-and-replay.md Rule 4).
            update_one(
                tx,
                "UPDATE approvals SET consumed = 1 WHERE approval_id = ?1 AND task_id = ?2",
                params![p.approval_id.as_str(), ids.task()?],
                "approval",
            )
        }
        EventBody::OperationSucceeded(p) => set_op(
            tx,
            &ids,
            &p.operation_id,
            OperationState::Succeeded,
            Some(ids.seq),
            None,
        ),
        EventBody::OperationFailed(p) => set_op(
            tx,
            &ids,
            &p.operation_id,
            OperationState::Failed,
            None,
            Some(name(&p.effect)?),
        ),
        EventBody::OperationOutcomeUnknown(p) => set_op(
            tx,
            &ids,
            &p.operation_id,
            OperationState::OutcomeUnknown,
            None,
            None,
        ),
        EventBody::OperationReconciled(p) => {
            let (state, done) = match p.finding {
                ReconcileFinding::Applied => (OperationState::ReconciledApplied, Some(ids.seq)),
                ReconcileFinding::NotApplied => (OperationState::ReconciledNotApplied, None),
                ReconcileFinding::Undeterminable => {
                    (OperationState::ReconciledUndeterminable, None)
                }
            };
            set_op(tx, &ids, &p.operation_id, state, done, None)
        }
        EventBody::OperationAbandoned(p) => set_op(
            tx,
            &ids,
            &p.operation_id,
            OperationState::Abandoned,
            None,
            None,
        ),
        EventBody::CheckStarted(p) => check_started(tx, &ids, p),
        EventBody::CheckFinished(p) => check_finished(tx, &ids, p),
        // A turn exists once its prompt is recorded; turn triggers must name one. Like the
        // validator, the latest prompt of a turn id decides its session.
        EventBody::SessionPromptSubmitted(p) => {
            tx.execute(
                "INSERT INTO turns (turn_id, session_id) VALUES (?1, ?2) \
                 ON CONFLICT (turn_id) DO UPDATE SET session_id = excluded.session_id",
                params![p.turn_id.as_str(), ids.session()?],
            )?;
            Ok(())
        }
        // The turn an output limit cancelled: its `turn_ended{cancelled}` needs a reply
        // (validate_fixtures.py `output_limited`; attention `output_limited`).
        EventBody::SessionOutputLimited(p) => {
            if p.action == OutputLimitAction::TurnCancelled {
                update_one(
                    tx,
                    "UPDATE sessions SET limited_turn_id = ?2 WHERE session_id = ?1",
                    params![ids.session()?, p.turn_id.as_ref().map(|t| t.as_str())],
                    "session",
                )?;
            }
            Ok(())
        }
        // P3-10b: the session keeps its latest snapshot (schema `Session.config_snapshot`).
        EventBody::SessionConfigReported(p) => update_one(
            tx,
            "UPDATE sessions SET config_snapshot_json = ?2 WHERE session_id = ?1",
            params![ids.session()?, json(p)?],
            "session",
        ),
        // The event carries the whole checklist after the change (P2-8c), so the projection is
        // that list (P6-3); `lifecycle` already checked it against the previous one.
        EventBody::TaskAcceptanceRecorded(p) => update_one(
            tx,
            "UPDATE tasks SET acceptance_json = ?2 WHERE task_id = ?1",
            params![ids.task()?, json(&p.checklist)?],
            "task",
        ),
        // P2-9a: the project registry. `lifecycle` already checked the actor (user only), that
        // the project is new / live and that a tier change starts from the current tier.
        EventBody::ProjectRegistered(p) => {
            tx.execute(
                "INSERT INTO projects (project_id, name, local_path, remote_origin, \
                 environment_id, default_branch, created_at, policy_tier) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    ids.project()?,
                    p.name,
                    p.local_path,
                    p.remote_origin,
                    p.environment_id,
                    p.default_branch,
                    ids.at,
                    p.policy_tier.map(|t| t.as_u8()),
                ],
            )?;
            Ok(())
        }
        EventBody::ProjectRemoved(_) => update_one(
            tx,
            "UPDATE projects SET removed_at = ?2 WHERE project_id = ?1 AND removed_at IS NULL",
            params![ids.project()?, ids.at],
            "project",
        ),
        EventBody::ProjectPolicyTierChanged(p) => update_one(
            tx,
            "UPDATE projects SET policy_tier = ?2 WHERE project_id = ?1 AND removed_at IS NULL",
            params![ids.project()?, p.to.as_u8()],
            "project",
        ),
        // Transcript, usage and recovery bookkeeping events have no projection row, nor has
        // P2-8a's `session.client_method_handled`, nor does P2-8c's review verdict.
        EventBody::SessionMessageDelta(_)
        | EventBody::SessionToolCall(_)
        | EventBody::SessionPlanUpdated(_)
        | EventBody::SessionSummaryRecorded(_)
        | EventBody::SessionClientMethodHandled(_)
        | EventBody::SessionDenialLimitReached(_)
        | EventBody::SessionReviewVerdictRecorded(_)
        | EventBody::UsageReported(_)
        | EventBody::SystemRecoveryStarted(_)
        | EventBody::SystemRecoveryCompleted(_) => Ok(()),
        EventBody::Opaque { event_type, .. } => {
            Err(Reject(format!("unknown event type {event_type}")))
        }
    }
}

/// Every event names an existing task (except `task.created`) and a session of that task
/// (except `session.created`). Also stamps `last_seq` on both rows.
fn route(tx: &Transaction<'_>, ids: &Ids<'_>, body: &EventBody) -> R<()> {
    if let (Some(task), false) = (ids.task, matches!(body, EventBody::TaskCreated(_))) {
        update_one(
            tx,
            "UPDATE tasks SET last_seq = ?2, updated_at = ?3 WHERE task_id = ?1",
            params![task, ids.seq, ids.at],
            "task",
        )?;
    }
    if let (Some(session), false) = (ids.session, matches!(body, EventBody::SessionCreated(_))) {
        let owner: Option<String> = tx
            .query_row(
                "UPDATE sessions SET last_seq = ?2 WHERE session_id = ?1 RETURNING task_id",
                params![session, ids.seq],
                |r| r.get(0),
            )
            .optional()?;
        match owner {
            None => return Err(Reject("unknown session".into())),
            Some(t) if Some(t.as_str()) != ids.task => {
                return Err(Reject("session belongs to another task".into()))
            }
            Some(_) => {}
        }
    }
    Ok(())
}

fn task_created(
    table: &TransitionTable,
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    ids: &Ids<'_>,
    p: &TaskCreatedPayload,
) -> R<()> {
    let req = TaskTransitionRequest {
        from: None,
        to: p.state,
        actor: ev.actor.kind,
        trigger: TaskTrigger::TaskCreated,
        payload: None,
        now: ev.recorded_at,
    };
    check_task_transition(table, &req, &TaskFacts::default())?;
    let project = ev
        .project_id
        .as_ref()
        .ok_or_else(|| Reject("task.created has no project_id".into()))?;
    let inserted = tx.execute(
        "INSERT INTO tasks (task_id, project_id, objective, state, issue_url, branch, \
         worktree_path, auto_resume_policy_json, created_at, updated_at, last_seq, entered_seq) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?10, ?10) ON CONFLICT DO NOTHING",
        params![
            ids.task()?,
            project.as_str(),
            p.objective,
            p.state.as_str(),
            p.issue_url,
            p.branch,
            p.worktree_path,
            json(&p.auto_resume_policy)?,
            ids.at,
            ids.seq
        ],
    )?;
    match inserted {
        1 => Ok(()),
        _ => Err(Reject("task already exists".into())),
    }
}

fn task_state_changed(
    table: &TransitionTable,
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    ids: &Ids<'_>,
    p: &TaskStateChangedPayload,
) -> R<()> {
    let task = ids.task()?;
    let core = load_task(tx, task)?;
    let facts = task_facts(tx, task, &core)?;
    let req = TaskTransitionRequest {
        from: Some(core.state),
        to: p.to,
        actor: ev.actor.kind,
        trigger: p.trigger,
        payload: Some(p),
        now: ev.recorded_at,
    };
    check_task_transition(table, &req, &facts)?;
    lifecycle::task_transition(tx, ev, task, p)?;

    // What the transition records (mirrors validate_fixtures.py `task_state_changed`).
    let (from, to) = (core.state, p.to);
    let mut t = core;
    let mut interruption: Option<Interruption> = t.interruption.take();
    if to == TaskState::Interrupted {
        interruption = p.interruption.clone();
    }
    if from == TaskState::Interrupted {
        interruption = None;
    }
    if to == TaskState::Queued {
        // T44 records where to resume; T47 (retry) always restarts from running.
        t.resume_phase = if from == TaskState::Failed {
            None
        } else {
            p.resume_phase
        };
    }
    if from == TaskState::Preparing && to.is_in_flight() {
        t.resume_phase = None;
    }
    if to == TaskState::AwaitingApproval {
        t.awaiting = p.approval_id.clone().zip(p.return_state);
    }
    if from == TaskState::AwaitingApproval {
        t.awaiting = None;
    } else {
        // An approval detour is not a new phase: checks keep counting from the first entry.
        match to {
            TaskState::Verifying => t.entered_verifying_seq = Some(ids.seq),
            TaskState::Ci => t.entered_ci_seq = Some(ids.seq),
            _ => {}
        }
    }
    if from == TaskState::Review && to == TaskState::Pr {
        // T28 starts a new PR round; a resume into `pr` (T07) continues the old one.
        t.pr_round_start_seq = Some(ids.seq);
    }
    let (aid, rs) = match &t.awaiting {
        Some((a, r)) => (Some(a.as_str()), Some(r.as_str())),
        None => (None, None),
    };
    tx.execute(
        "UPDATE tasks SET state = ?2, resume_phase = ?3, interruption_json = ?4, \
         awaiting_approval_id = ?5, awaiting_return_state = ?6, entered_verifying_seq = ?7, \
         entered_ci_seq = ?8, pr_round_start_seq = ?9, \
         failure_json = CASE WHEN ?10 THEN ?11 WHEN ?12 THEN NULL ELSE failure_json END, \
         entered_seq = ?13 \
         WHERE task_id = ?1",
        params![
            task,
            to.as_str(),
            t.resume_phase.map(|r| r.as_str()),
            opt_json(interruption.as_ref())?,
            aid,
            rs,
            t.entered_verifying_seq,
            t.entered_ci_seq,
            t.pr_round_start_seq,
            to == TaskState::Failed,
            opt_json(p.failure.as_ref())?,
            from == TaskState::Failed,
            // Every state change, an approval detour included (attention "viewed" is relative
            // to the current state; validate_fixtures.py `task_state_changed`).
            ids.seq,
        ],
    )?;
    Ok(())
}

fn session_created(
    table: &TransitionTable,
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    ids: &Ids<'_>,
    p: &SessionCreatedPayload,
) -> R<()> {
    let req = SessionTransitionRequest {
        from: None,
        to: SessionState::Starting,
        actor: ev.actor.kind,
        trigger: SessionTrigger::Launch,
        payload: None,
    };
    check_session_transition(table, &req, &SessionFacts::default())?;
    let inserted = tx.execute(
        "INSERT INTO sessions (session_id, task_id, parent_session_id, role, adapter_id, state, \
         external_session_id, launch_method, launch_seq, supersedes_session_id, \
         handoff_summary_id, archived, created_at, last_seq) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 0, ?12, ?9) \
         ON CONFLICT DO NOTHING",
        params![
            ids.session()?,
            ids.task()?,
            p.parent_session_id.as_ref().map(|s| s.as_str()),
            name(&p.role)?,
            p.adapter_id.as_str(),
            SessionState::Starting.as_str(),
            p.external_session_id,
            p.launch_method.as_str(),
            ids.seq,
            p.supersedes_session_id.as_ref().map(|s| s.as_str()),
            p.handoff_summary_id.as_ref().map(|s| s.as_str()),
            ids.at,
        ],
    )?;
    match inserted {
        1 => Ok(()),
        _ => Err(Reject("session already exists".into())),
    }
}

fn session_state_changed(
    table: &TransitionTable,
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    ids: &Ids<'_>,
    p: &SessionStateChangedPayload,
) -> R<()> {
    let session = ids.session()?;
    let core = load_session(tx, session)?;
    let facts = session_facts(tx, session, &core)?;
    let req = SessionTransitionRequest {
        from: Some(core.state),
        to: p.to,
        actor: ev.actor.kind,
        trigger: p.trigger,
        payload: Some(p),
    };
    check_session_transition(table, &req, &facts)?;
    lifecycle::session_transition(tx, session, core.state, p)?;

    let (mut method, mut launch_seq) = (core.launch_method, core.launch_seq);
    if p.trigger == SessionTrigger::ReattachAttempt {
        // A reattach starts a new launch: later snapshots and conditions refer to it.
        method = p.launch_method.unwrap_or(method);
        launch_seq = ids.seq;
    }
    let mut external = core.external_session_id;
    if core.state == SessionState::Starting && p.to == SessionState::Idle {
        external = p.external_session_id.clone().or(external);
    }
    let ended = matches!(p.to, SessionState::Closed | SessionState::Failed);
    // The approval the session waits on (S13 names it; permission_resolved must name it too).
    let waiting = match p.trigger {
        SessionTrigger::PermissionRequested => p.approval_id.as_ref().map(|a| a.as_str()),
        _ => None,
    };
    // last_stop (validate_fixtures.py `session_state_changed`): a finished turn records its stop
    // reason, or `output_limited` when an output limit cancelled exactly this turn (`IS`:
    // NULL = NULL, like the validator's `None == None`); a working or asking session has none.
    let turn_ended = p.trigger == SessionTrigger::TurnEnded;
    let working = matches!(
        p.to,
        SessionState::Active | SessionState::AwaitingPermission
    );
    tx.execute(
        "UPDATE sessions SET state = ?2, launch_method = ?3, launch_seq = ?4, \
         external_session_id = ?5, outcome = CASE WHEN ?6 THEN ?7 ELSE outcome END, \
         closed_at = CASE WHEN ?6 THEN ?8 ELSE closed_at END, \
         closed_seq = CASE WHEN ?6 THEN ?9 ELSE closed_seq END, \
         waiting_approval_id = COALESCE(?10, waiting_approval_id), \
         last_stop = CASE \
           WHEN ?11 THEN CASE WHEN ?12 = 'cancelled' AND limited_turn_id IS ?13 \
             THEN 'output_limited' ELSE ?12 END \
           WHEN ?14 THEN NULL ELSE last_stop END \
         WHERE session_id = ?1",
        params![
            session,
            p.to.as_str(),
            method.as_str(),
            launch_seq,
            external,
            ended,
            opt_name(p.outcome.as_ref())?,
            ids.at,
            ids.seq,
            waiting,
            turn_ended,
            opt_name(p.stop_reason.as_ref())?,
            p.turn_id.as_ref().map(|t| t.as_str()),
            working,
        ],
    )?;
    Ok(())
}

fn approval_requested(tx: &Transaction<'_>, ids: &Ids<'_>, p: &ApprovalRequestedPayload) -> R<()> {
    tx.execute(
        "INSERT INTO approvals (approval_id, task_id, session_id, source, state, operation_kind, \
         classified_kind, operation_fingerprint, operation_id, title, scope, return_state, \
         acp_json, requested_at, expires_at, requested_seq, request_kind) \
         VALUES (?1, ?2, ?3, ?4, 'pending', ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, \
         ?16)",
        params![
            p.approval_id.as_str(),
            ids.task()?,
            ids.session,
            name(&p.source)?,
            p.operation_kind,
            opt_name(p.classified_kind.as_ref())?,
            p.operation_fingerprint.as_str(),
            p.operation_id.as_ref().map(|o| o.as_str()),
            p.title,
            name(&p.scope)?,
            p.return_state.map(|r| r.as_str()),
            opt_json(p.acp.as_ref())?,
            ids.at,
            p.expires_at.map(|t| t.to_rfc3339_millis()),
            ids.seq,
            opt_name(p.request_kind.as_ref())?,
        ],
    )?;
    // P3-10b: schema `Session.permission_requests_received`.
    if let (ApprovalSource::AcpPermission, Some(session)) = (p.source, ids.session) {
        update_one(
            tx,
            "UPDATE sessions SET permission_requests_received = permission_requests_received + 1 \
             WHERE session_id = ?1",
            params![session],
            "session",
        )?;
    }
    Ok(())
}

fn approval_resolved(
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    ids: &Ids<'_>,
    p: &ApprovalResolvedPayload,
) -> R<()> {
    update_one(
        tx,
        "UPDATE approvals SET state = ?2, scope = COALESCE(?3, scope), selected_option_id = ?4, \
         decided_at = ?5, decided_by_json = ?6, refusal = ?8 \
         WHERE approval_id = ?1 AND task_id = ?7",
        params![
            p.approval_id.as_str(),
            name(&p.state)?,
            opt_name(p.scope.as_ref())?,
            p.acp_outcome.as_ref().and_then(|o| o.option_id.as_deref()),
            ids.at,
            json(&ev.actor)?,
            ids.task()?,
            opt_name(p.refusal.as_ref())?,
        ],
        "approval",
    )
}

fn operation_recorded(tx: &Transaction<'_>, ids: &Ids<'_>, p: &OperationRecordedPayload) -> R<()> {
    tx.execute(
        "INSERT INTO operations (operation_id, task_id, kind, repeatability, idempotency_key, \
         target_json, approval_id, reconcile_strategy, state, attempt_count, \
         supersedes_operation_id, recorded_seq) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'recorded', 0, ?9, ?10)",
        params![
            p.operation_id.as_str(),
            ids.task()?,
            name(&p.kind)?,
            name(&p.repeatability)?,
            p.idempotency_key.as_str(),
            json(&p.target)?,
            p.approval_id.as_str(),
            name(&p.reconcile_strategy)?,
            p.supersedes_operation_id.as_ref().map(|o| o.as_str()),
            ids.seq,
        ],
    )?;
    Ok(())
}

fn set_op(
    tx: &Transaction<'_>,
    ids: &Ids<'_>,
    id: &OperationId,
    state: OperationState,
    done_seq: Option<i64>,
    effect: Option<String>,
) -> R<()> {
    update_one(
        tx,
        "UPDATE operations SET state = ?2, done_seq = COALESCE(?3, done_seq), \
         failure_effect = COALESCE(?4, failure_effect), \
         attempt_count = CASE WHEN ?2 = 'started' THEN 1 ELSE attempt_count END \
         WHERE operation_id = ?1 AND task_id = ?5",
        params![id.as_str(), name(&state)?, done_seq, effect, ids.task()?],
        "operation",
    )
}

fn check_started(tx: &Transaction<'_>, ids: &Ids<'_>, p: &CheckStartedPayload) -> R<()> {
    let inserted = tx.execute(
        "INSERT INTO checks (check_id, task_id, session_id, name, origin, state, command_json, \
         cwd, external_url, started_at, started_seq) \
         VALUES (?1, ?2, ?3, ?4, ?5, 'running', ?6, ?7, ?8, ?9, ?10) ON CONFLICT DO NOTHING",
        params![
            p.check_id.as_str(),
            ids.task()?,
            ids.session,
            p.name,
            name(&p.origin)?,
            opt_json(p.command.as_ref())?,
            p.cwd,
            p.external_url,
            ids.at,
            ids.seq,
        ],
    )?;
    match inserted {
        1 => Ok(()),
        _ => Err(Reject("check already exists".into())),
    }
}

fn check_finished(tx: &Transaction<'_>, ids: &Ids<'_>, p: &CheckFinishedPayload) -> R<()> {
    update_one(
        tx,
        "UPDATE checks SET state = ?2, exit_code = ?3, artifact_json = ?4, finished_at = ?5 \
         WHERE check_id = ?1 AND task_id = ?6",
        params![
            p.check_id.as_str(),
            name(&p.state)?,
            p.exit_code,
            opt_json(p.artifact.as_ref())?,
            ids.at,
            ids.task()?,
        ],
        "check",
    )
}
