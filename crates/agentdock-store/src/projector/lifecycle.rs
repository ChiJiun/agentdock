//! Write-time lifecycle and actor rules (P2-5b): approvals, operations, checks, checkpoints,
//! acknowledgements, archiving and the session/task rules the transition table cannot express.
//!
//! The reference is `docs/contracts/validate_fixtures.py` (`class Replay`); each rule names the
//! handler it mirrors and keeps its message, so a mutation is rejected with the same text. Every
//! read goes through the append transaction. Not here: the recovery bracket and the recovery
//! allow-list (`recovery_rules`, P2-6), the "waiting session" archive rules outside the bracket
//! that need attention (P8-1), and task deletion.

use agentdock_core::payload::approval::{Refusal, RequestKind};
use agentdock_core::payload::common::{
    AcknowledgementMethod, AcpPermissionOptionKind, CapabilitySnapshot,
};
use agentdock_core::payload::operation::{
    FailureEffect, OperationTarget, OutcomeUnknownCause, ReconcileFinding,
};
use agentdock_core::payload::project::PolicyTier;
use agentdock_core::payload::session::{
    ArchivedBy, ClientFsDenyReason, ClientFsMethod, ConfigTrigger, OutputLimitAction,
    ReviewVerdict, ReviewVerdictError, UnarchivedBy,
};
use agentdock_core::payload::task::{
    AcceptanceChange, AcceptanceChecklist, AcceptanceEvidence, AcceptanceItem, AcceptanceStatus,
    AutoResumePolicy, CheckpointWorktree, Verification,
};
use agentdock_core::payload::*;
use agentdock_core::{
    acp_permission_fingerprint, ActorKind, ApprovalSource, ApprovalState, CheckState, EventBody,
    EventEnvelope, InterruptionReason, LaunchMethod, OperationKind, OperationState, PolicyClass,
    Provenance, ReconcileStrategy, Repeatability, SessionRole, SessionState, TaskState,
};
use rusqlite::{OptionalExtension, Transaction};

use super::{name, recovery_rules, wire, Reject};
use crate::projects::tier_column;

type R<T> = std::result::Result<T, Reject>;

fn ensure(ok: bool, msg: impl FnOnce() -> String) -> R<()> {
    if ok {
        Ok(())
    } else {
        Err(Reject(msg()))
    }
}

fn actor(ev: &EventEnvelope) -> ActorKind {
    ev.actor.kind
}

/// Task states in which an operation kind may be recorded and started
/// (checkpoint-and-replay.md "Classification"; validate_fixtures.py `OP_STATES`).
fn op_states(kind: OperationKind) -> &'static [TaskState] {
    use TaskState::*;
    match kind {
        OperationKind::GitPush | OperationKind::PrCreate | OperationKind::PrUpdate => &[Pr],
        OperationKind::PrComment => &[Review, Pr, Ci],
        OperationKind::PrMerge => &[Ci],
        OperationKind::DestructiveCommand | OperationKind::ExternalWrite => &[Running],
        OperationKind::BranchDelete | OperationKind::WorktreeRemove => {
            &[Completed, Cancelled, Failed]
        }
    }
}

/// Host-policy approvals only a human may grant (`HUMAN_ONLY_KINDS`).
fn human_only_kind(kind: &str) -> bool {
    matches!(
        kind,
        "pr_merge" | "branch_delete" | "worktree_remove" | "destructive_command"
    )
}

/// ACP classifications only a human may approve (`HUMAN_ONLY_CLASSES`).
fn human_only_class(class: PolicyClass) -> bool {
    matches!(
        class,
        PolicyClass::PrMerge
            | PolicyClass::ForcePush
            | PolicyClass::BranchDelete
            | PolicyClass::WorktreeRemove
            | PolicyClass::DestructiveCommand
            | PolicyClass::Unclassified
    )
}

fn live_session(state: SessionState) -> bool {
    matches!(
        state,
        SessionState::Starting
            | SessionState::Idle
            | SessionState::Active
            | SessionState::AwaitingPermission
            | SessionState::Suspended
    )
}

fn ended_task(state: TaskState) -> bool {
    matches!(
        state,
        TaskState::Completed | TaskState::Cancelled | TaskState::Failed
    )
}

/// UX terminal states a result can be acknowledged in (`ACK_TASK_STATES`).
fn ack_task_state(state: TaskState) -> bool {
    ended_task(state) || state == TaskState::Interrupted
}

fn result_actor(a: ActorKind) -> bool {
    matches!(a, ActorKind::Orchestrator | ActorKind::Integration)
}

// -- projection reads ---------------------------------------------------------------------------

struct Task {
    state: TaskState,
    awaiting_approval_id: Option<String>,
    paused: bool,
    policy: AutoResumePolicy,
    entered_ci_seq: Option<i64>,
    /// `None`: no checkpoint; `Some(None)`: the latest checkpoint carries no worktree.
    checkpoint: Option<Option<CheckpointWorktree>>,
}

fn task(tx: &Transaction<'_>, id: &str) -> R<Task> {
    type Cols = (
        String,
        Option<String>,
        Option<String>,
        String,
        Option<i64>,
        Option<String>,
        Option<i64>,
    );
    let (state, awaiting, intr, policy, cp_seq, cp, entered_ci_seq): Cols = tx
        .query_row(
            "SELECT state, awaiting_approval_id, interruption_json, auto_resume_policy_json, \
             checkpoint_seq, checkpoint_worktree_json, entered_ci_seq FROM tasks WHERE task_id = ?1",
            [id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| Reject(format!("unknown task {id}")))?;
    let state: TaskState = wire(&state)?;
    let interruption: Option<agentdock_core::payload::common::Interruption> =
        intr.map(|s| serde_json::from_str(&s)).transpose()?;
    let checkpoint = match cp_seq {
        None => None,
        Some(_) => Some(cp.map(|s| serde_json::from_str(&s)).transpose()?),
    };
    Ok(Task {
        state,
        awaiting_approval_id: awaiting,
        paused: state == TaskState::Interrupted
            && interruption.is_some_and(|i| i.reason == InterruptionReason::UserPaused),
        policy: serde_json::from_str(&policy)?,
        entered_ci_seq,
        checkpoint,
    })
}

struct Session {
    task_id: String,
    state: SessionState,
    parent: Option<String>,
    launch_method: LaunchMethod,
    launch_seq: i64,
    snapshot: Option<CapabilitySnapshot>,
    snapshot_seq: Option<i64>,
    outcome: Option<String>,
    closed_seq: Option<i64>,
    opened_seq: Option<i64>,
    archived: bool,
    restored: bool,
    waiting_approval_id: Option<String>,
}

fn session(tx: &Transaction<'_>, id: &str) -> R<Option<Session>> {
    let row = tx
        .query_row(
            "SELECT task_id, state, parent_session_id, launch_method, launch_seq, \
             capability_snapshot_json, snapshot_seq, outcome, closed_seq, result_opened_seq, \
             archived, COALESCE(restored_by_user, 0), waiting_approval_id \
             FROM sessions WHERE session_id = ?1",
            [id],
            |r| {
                Ok((
                    (r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?),
                    (
                        r.get::<_, String>(3)?,
                        r.get(4)?,
                        r.get::<_, Option<String>>(5)?,
                    ),
                    (r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?),
                    (r.get(10)?, r.get(11)?, r.get(12)?),
                ))
            },
        )
        .optional()?;
    let Some((
        (task_id, state, parent),
        (method, launch_seq, snapshot),
        (snapshot_seq, outcome, closed_seq, opened_seq),
        (archived, restored, waiting_approval_id),
    )) = row
    else {
        return Ok(None);
    };
    Ok(Some(Session {
        task_id,
        state: wire(&state)?,
        parent,
        launch_method: wire(&method)?,
        launch_seq,
        snapshot: snapshot.map(|s| serde_json::from_str(&s)).transpose()?,
        snapshot_seq,
        outcome,
        closed_seq,
        opened_seq,
        archived,
        restored,
        waiting_approval_id,
    }))
}

fn known_session(tx: &Transaction<'_>, id: &str) -> R<Session> {
    session(tx, id)?.ok_or_else(|| Reject("unknown session".into()))
}

struct Approval {
    task_id: String,
    session_id: Option<String>,
    state: ApprovalState,
    state_name: String,
    source: ApprovalSource,
    kind: String,
    classified: Option<PolicyClass>,
    fingerprint: String,
    return_state: Option<String>,
    expires_at: Option<String>,
    consumed: bool,
    acp: Option<agentdock_core::payload::common::AcpPermissionContext>,
    /// `approval.requested.request_kind == question` (NULL = permission).
    question: bool,
}

fn approval(tx: &Transaction<'_>, id: &str) -> R<Option<Approval>> {
    let row = tx
        .query_row(
            "SELECT task_id, session_id, state, source, operation_kind, classified_kind, \
             operation_fingerprint, return_state, expires_at, consumed, acp_json, \
             request_kind IS 'question' \
             FROM approvals WHERE approval_id = ?1",
            [id],
            |r| {
                Ok((
                    (r.get::<_, String>(0)?, r.get(1)?, r.get::<_, String>(2)?),
                    (
                        r.get::<_, String>(3)?,
                        r.get(4)?,
                        r.get::<_, Option<String>>(5)?,
                    ),
                    (r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?),
                    (r.get::<_, Option<String>>(10)?, r.get::<_, bool>(11)?),
                ))
            },
        )
        .optional()?;
    let Some((
        (task_id, session_id, state),
        (source, kind, classified),
        (fingerprint, return_state, expires_at, consumed),
        (acp, question),
    )) = row
    else {
        return Ok(None);
    };
    Ok(Some(Approval {
        task_id,
        session_id,
        state: wire(&state)?,
        state_name: state,
        source: wire(&source)?,
        kind,
        classified: classified.map(|c| wire(&c)).transpose()?,
        fingerprint,
        return_state,
        expires_at,
        consumed,
        acp: acp.map(|a| serde_json::from_str(&a)).transpose()?,
        question,
    }))
}

struct Operation {
    id: String,
    task_id: String,
    kind: OperationKind,
    kind_name: String,
    key: String,
    repeatability: Repeatability,
    approval_id: String,
    state: OperationState,
    state_name: String,
    effect: Option<FailureEffect>,
    strategy: ReconcileStrategy,
    target: OperationTarget,
    done_seq: Option<i64>,
}

const OP_COLUMNS: &str = "operation_id, task_id, kind, idempotency_key, repeatability, \
     approval_id, supersedes_operation_id, state, failure_effect, reconcile_strategy, \
     target_json, done_seq";

fn op_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<[Option<String>; 11]> {
    let mut out: [Option<String>; 11] = Default::default();
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = r.get(i)?;
    }
    Ok(out)
}

fn to_operation(cols: [Option<String>; 11], done_seq: Option<i64>) -> R<Operation> {
    let [id, task_id, kind, key, rep, approval, _supersedes, state, effect, strategy, target] =
        cols;
    let req = |v: Option<String>| v.ok_or_else(|| Reject("operation row is incomplete".into()));
    let (kind_name, state_name) = (req(kind)?, req(state)?);
    Ok(Operation {
        id: req(id)?,
        task_id: req(task_id)?,
        kind: wire(&kind_name)?,
        key: req(key)?,
        repeatability: wire(&req(rep)?)?,
        approval_id: req(approval)?,
        state: wire(&state_name)?,
        effect: effect.map(|e| wire(&e)).transpose()?,
        strategy: wire(&req(strategy)?)?,
        target: serde_json::from_str(&req(target)?)?,
        kind_name,
        state_name,
        done_seq,
    })
}

fn operations(tx: &Transaction<'_>, filter: &str, arg: &str) -> R<Vec<Operation>> {
    let mut stmt = tx.prepare(&format!(
        "SELECT {OP_COLUMNS} FROM operations WHERE {filter} = ?1 ORDER BY rowid"
    ))?;
    let mut rows = stmt.query([arg])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(to_operation(op_row(r)?, r.get(11)?)?);
    }
    Ok(out)
}

fn operation(tx: &Transaction<'_>, id: &str) -> R<Option<Operation>> {
    Ok(operations(tx, "operation_id", id)?.into_iter().next())
}

/// `routed()`: the envelope's task (and, for approvals, session) is the entity's.
fn routed(ev: &EventEnvelope, task_id: &str, what: &str) -> R<()> {
    ensure(
        ev.task_id.as_ref().map(|t| t.as_str()) == Some(task_id),
        || format!("task_id of the event is not the task of the {what} it names"),
    )
}

fn ev_task(ev: &EventEnvelope) -> R<&str> {
    ev.task_id
        .as_ref()
        .map(|t| t.as_str())
        .ok_or_else(|| Reject("event has no task_id".into()))
}

fn ev_session(ev: &EventEnvelope) -> R<&str> {
    ev.session_id
        .as_ref()
        .map(|s| s.as_str())
        .ok_or_else(|| Reject("event has no session_id".into()))
}

// -- per event --------------------------------------------------------------------------------

/// Rules checked before the event's projection update (state transitions have their own entry
/// points, called after the P2-3 check).
pub(super) fn before(tx: &Transaction<'_>, ev: &EventEnvelope, body: &EventBody) -> R<()> {
    if ev.provenance == Provenance::AcpReplay {
        acp_replay(tx, ev, body)?;
    }
    match body {
        EventBody::TaskPolicyUpdated(_) => ensure(actor(ev) == ActorKind::User, || {
            "only the user changes auto_resume_policy".into()
        }),
        EventBody::TaskOutcomeAcknowledged(p) => task_ack(tx, ev, p),
        EventBody::TaskCheckpointRecorded(p) => {
            let t = task(tx, ev_task(ev)?)?;
            ensure(p.phase == t.state, || {
                format!(
                    "checkpoint phase {} is not the task state {}",
                    p.phase.as_str(),
                    t.state.as_str()
                )
            })
        }
        EventBody::SessionCreated(p) => session_created(tx, ev, p),
        EventBody::SessionCapabilitiesDetected(_) => {
            let s = known_session(tx, ev_session(ev)?)?;
            ensure(s.state == SessionState::Starting, || {
                "capabilities are detected right after initialize, while starting".into()
            })
        }
        EventBody::SessionOutputLimited(p) => {
            if p.action != OutputLimitAction::TurnCancelled {
                return Ok(());
            }
            let s = known_session(tx, ev_session(ev)?)?;
            ensure(
                matches!(
                    s.state,
                    SessionState::Active | SessionState::AwaitingPermission
                ) && p.turn_id.is_some(),
                || {
                    "turn_cancelled output limits apply to the session's active turn \
                     (turn_id required)"
                        .into()
                },
            )
        }
        EventBody::SessionConfigReported(p) => config_reported(tx, ev, p),
        EventBody::SessionClientMethodHandled(p) => client_method_handled(tx, ev, p),
        EventBody::SessionDenialLimitReached(_) => denial_limit_reached(tx, ev),
        EventBody::SessionReviewVerdictRecorded(p) => review_verdict(tx, ev, p),
        EventBody::TaskAcceptanceRecorded(p) => acceptance_recorded(tx, ev, p),
        EventBody::SessionResultAcknowledged(p) => session_ack(tx, ev, p),
        EventBody::SessionArchived(p) => session_archived(tx, ev, p),
        EventBody::SessionUnarchived(p) => session_unarchived(tx, ev, p),
        EventBody::SessionSummaryRecorded(p) => {
            ensure(p.through_seq < ev.seq, || {
                "a summary can only cover events before itself".into()
            })?;
            ensure(
                p.source != agentdock_core::payload::common::SummarySource::AgentGenerated
                    || actor(ev) == ActorKind::Adapter,
                || "agent_generated summaries come from the adapter".into(),
            )
        }
        EventBody::UsageReported(p) => ensure(
            Some(&p.usage.task_id) == ev.task_id.as_ref()
                && Some(&p.usage.session_id) == ev.session_id.as_ref(),
            || "usage ids must match the envelope".into(),
        ),
        EventBody::ApprovalRequested(p) => approval_requested(tx, ev, p),
        EventBody::ApprovalResolved(p) => approval_resolved(tx, ev, p),
        EventBody::OperationRecorded(p) => operation_recorded(tx, ev, p),
        EventBody::OperationStarted(p) => operation_started(tx, ev, p),
        EventBody::OperationSucceeded(p) => {
            operation_finished(tx, ev, p.operation_id.as_str(), "succeeded", None)
        }
        EventBody::OperationFailed(p) => {
            operation_finished(tx, ev, p.operation_id.as_str(), "failed", None)
        }
        EventBody::OperationOutcomeUnknown(p) => operation_finished(
            tx,
            ev,
            p.operation_id.as_str(),
            "outcome_unknown",
            Some(p.cause),
        ),
        EventBody::OperationReconciled(p) => operation_reconciled(tx, ev, p),
        EventBody::OperationAbandoned(p) => operation_abandoned(tx, ev, p),
        EventBody::CheckFinished(p) => check_finished(tx, ev, p),
        EventBody::TaskCreated(_) => task_in_live_project(tx, ev),
        EventBody::ProjectRegistered(p) => project_registered(tx, ev, p),
        EventBody::ProjectRemoved(_) => project_removed(tx, ev),
        EventBody::ProjectPolicyTierChanged(p) => project_tier_changed(tx, ev, p),
        _ => Ok(()),
    }
}

// -- projects (P2-9a) -------------------------------------------------------------------------

/// validate_fixtures.py `_project_actor` (V5): an allow-list of exactly `user`, so a new actor
/// kind is refused without touching this rule.
fn project_actor(ev: &EventEnvelope) -> R<()> {
    let kind = actor(ev);
    if kind == ActorKind::User {
        return Ok(());
    }
    Err(Reject(format!(
        "{} is written only by the user (actor is {})",
        ev.event_type,
        name(&kind)?
    )))
}

fn ev_project(ev: &EventEnvelope) -> R<&str> {
    ev.project_id
        .as_ref()
        .map(|p| p.as_str())
        .ok_or_else(|| Reject("event has no project_id".into()))
}

/// `(removed, current tier)` of a project row; `None` for a project without a row.
fn project_state(tx: &Transaction<'_>, project: &str) -> R<Option<(bool, PolicyTier)>> {
    let row: Option<(bool, Option<i64>)> = tx
        .query_row(
            "SELECT removed_at IS NOT NULL, policy_tier FROM projects WHERE project_id = ?1",
            [project],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(match row {
        Some((removed, tier)) => Some((removed, tier_column(1, tier)?)),
        None => None,
    })
}

/// validate_fixtures.py `task_created` V3: no task in a removed project. A project without a
/// row (fixtures 01–14, every task before P2-9b) is still accepted.
fn task_in_live_project(tx: &Transaction<'_>, ev: &EventEnvelope) -> R<()> {
    let project = ev_project(ev)?;
    let removed = matches!(project_state(tx, project)?, Some((true, _)));
    ensure(!removed, || {
        format!("task.created for project {project}, which was removed")
    })
}

/// validate_fixtures.py `task_state_changed` V3: `project.removed` accepts a project whose tasks
/// are `failed`, so leaving `failed` (the T47 retry) is where a removed project is refused.
fn failed_task_in_live_project(tx: &Transaction<'_>, ev: &EventEnvelope, task: &str) -> R<()> {
    let project = ev_project(ev)?;
    let removed = matches!(project_state(tx, project)?, Some((true, _)));
    ensure(!removed, || {
        format!("task {task} cannot leave failed: project {project} was removed")
    })
}

/// validate_fixtures.py `project_registered` (V5, V1, V9, V4).
fn project_registered(
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    p: &ProjectRegisteredPayload,
) -> R<()> {
    project_actor(ev)?;
    let project = ev_project(ev)?;
    ensure(project_state(tx, project)?.is_none(), || {
        "project.registered at most once per project_id".into()
    })?;
    ensure(looks_canonical_path(&p.local_path), || {
        "local_path is not an absolute canonical path \
         (relative, trailing separator, or \\\\?\\ or \\\\.\\ prefix)"
            .into()
    })?;
    let other: Option<String> = tx
        .query_row(
            "SELECT project_id FROM projects WHERE local_path = ?1 AND removed_at IS NULL",
            [&p.local_path],
            |r| r.get(0),
        )
        .optional()?;
    match other {
        Some(other) => Err(Reject(format!(
            "local_path is already the path of live project {other}"
        ))),
        None => Ok(()),
    }
}

/// validate_fixtures.py `looks_canonical_path` (V9). A cheap defence only: the caller
/// canonicalizes (P2-9b) and the store compares `local_path` byte for byte (the live-path index,
/// V4, `last_removed_tier`), so case, 8.3 short names, junctions and mixed separators are the
/// caller's job. Refused: a relative path (absolute is `X:\` or `X:/`, `\\server`, or `/`), a
/// trailing separator other than on a root, and a `\\?\` or `\\.\` prefix (either separator).
fn looks_canonical_path(path: &str) -> bool {
    let b = path.as_bytes();
    let sep = |c: u8| c == b'\\' || c == b'/';
    if b.len() >= 4 && sep(b[0]) && sep(b[1]) && matches!(b[2], b'?' | b'.') && sep(b[3]) {
        return false;
    }
    let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && sep(b[2]);
    let root = path == "/" || (drive && b.len() == 3);
    let absolute = drive || b.first() == Some(&b'/') || path.starts_with("\\\\");
    absolute && (root || !b.last().copied().is_some_and(sep))
}

/// validate_fixtures.py `project_removed` (V5, V2).
fn project_removed(tx: &Transaction<'_>, ev: &EventEnvelope) -> R<()> {
    project_actor(ev)?;
    match project_state(tx, ev_project(ev)?)? {
        None => Err(Reject(
            "project.removed needs an earlier project.registered of the same project_id".into(),
        )),
        Some((true, _)) => Err(Reject("project.removed at most once per project".into())),
        Some((false, _)) => Ok(()),
    }
}

/// validate_fixtures.py `project_policy_tier_changed` (V5, V6, V7; V8 `from != to` is a payload
/// rule, `project::rule::TIER_UNCHANGED`, checked when the body is decoded).
fn project_tier_changed(
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    p: &ProjectPolicyTierChangedPayload,
) -> R<()> {
    project_actor(ev)?;
    let Some((false, current)) = project_state(tx, ev_project(ev)?)? else {
        return Err(Reject(
            "project.policy_tier_changed needs a registered project that is not removed".into(),
        ));
    };
    ensure(p.from == current, || {
        format!(
            "from {} is not the project's current tier {}",
            p.from.as_u8(),
            current.as_u8()
        )
    })
}

/// events.md line 42: history re-sent during `session/load`.
fn acp_replay(tx: &Transaction<'_>, ev: &EventEnvelope, body: &EventBody) -> R<()> {
    ensure(
        matches!(
            body,
            EventBody::SessionMessageDelta(_)
                | EventBody::SessionToolCall(_)
                | EventBody::SessionPlanUpdated(_)
        ),
        || {
            "acp_replay is only session.message_delta, session.tool_call or \
             session.plan_updated"
                .into()
        },
    )?;
    let s = known_session(tx, ev_session(ev)?)?;
    ensure(
        s.state == SessionState::Starting && s.launch_method == LaunchMethod::Load,
        || "acp_replay events are only valid while a session/load is in progress".into(),
    )?;
    let advertised = s.snapshot_seq.is_some_and(|seq| seq > s.launch_seq)
        && s.snapshot.is_some_and(|snap| snap.features.load_session);
    ensure(advertised, || {
        "acp_replay requires that the current process (capabilities detected after this \
         launch) advertised loadSession"
            .into()
    })
}

fn task_ack(tx: &Transaction<'_>, ev: &EventEnvelope, p: &TaskOutcomeAcknowledgedPayload) -> R<()> {
    let t = task(tx, ev_task(ev)?)?;
    ensure(actor(ev) == ActorKind::User, || {
        "only the user acknowledges outcomes".into()
    })?;
    ensure(
        p.acknowledged_state == t.state && ack_task_state(t.state),
        || {
            "acknowledged_state must be the current completed/cancelled/failed/interrupted state"
                .into()
        },
    )?;
    ensure(
        p.method != AcknowledgementMethod::BulkMarkedReviewed
            || matches!(t.state, TaskState::Completed | TaskState::Cancelled),
        || {
            format!(
                "'Mark completed as reviewed' never applies to a {} task",
                t.state.as_str()
            )
        },
    )
}

fn session_created(tx: &Transaction<'_>, ev: &EventEnvelope, p: &SessionCreatedPayload) -> R<()> {
    let tid = ev_task(ev)?;
    if let Some(parent) = &p.parent_session_id {
        let ok = session(tx, parent.as_str())?.is_some_and(|s| s.task_id == tid);
        ensure(ok, || "parent session must exist in the same task".into())?;
    }
    if let Some(sup) = &p.supersedes_session_id {
        let ok = session(tx, sup.as_str())?
            .is_some_and(|s| matches!(s.state, SessionState::Closed | SessionState::Failed));
        ensure(ok, || {
            "a superseded session must already be closed/failed".into()
        })?;
    }
    let t = task(tx, tid)?;
    ensure(!t.state.is_terminal(), || {
        "no new sessions for a terminal task".into()
    })
}

/// `config_reported`: the launch snapshot and later agent updates (P2-8 §5). The validator-only
/// rule that a `session_ready` snapshot is followed by the session's S02 is written by P3-10b in
/// one transaction and is not checked here.
fn config_reported(
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    p: &SessionConfigReportedPayload,
) -> R<()> {
    ensure(actor(ev) == ActorKind::Adapter, || {
        "session.config_reported is written by the adapter".into()
    })?;
    let s = known_session(tx, ev_session(ev)?)?;
    let state = s.state;
    ensure(
        !matches!(
            state,
            SessionState::Closed | SessionState::Failed | SessionState::Disconnected
        ),
        || {
            format!(
                "session.config_reported needs a live session (session is {})",
                state.as_str()
            )
        },
    )?;
    match p.trigger {
        ConfigTrigger::SessionReady => ensure(state == SessionState::Starting, || {
            format!(
                "trigger session_ready is written only while the session is starting \
                 (session is {})",
                state.as_str()
            )
        }),
        ConfigTrigger::AgentUpdate => ensure(
            matches!(
                state,
                SessionState::Idle | SessionState::Active | SessionState::AwaitingPermission
            ),
            || {
                format!(
                    "trigger agent_update is written only while the session is idle, active or \
                     awaiting_permission (session is {})",
                    state.as_str()
                )
            },
        ),
    }
}

/// `client_method_handled`: one ACP fs request AgentDock executed or refused (P2-8 §5, P4-6).
fn client_method_handled(
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    p: &SessionClientMethodHandledPayload,
) -> R<()> {
    ensure(actor(ev) == ActorKind::Orchestrator, || {
        "session.client_method_handled is written by the orchestrator".into()
    })?;
    let sid = ev_session(ev)?;
    let s = known_session(tx, sid)?;
    ensure(
        matches!(
            s.state,
            SessionState::Active | SessionState::AwaitingPermission
        ),
        || {
            format!(
                "session.client_method_handled needs a session in a prompt turn (active or \
                 awaiting_permission; session is {})",
                s.state.as_str()
            )
        },
    )?;
    let role: String = tx.query_row(
        "SELECT role FROM sessions WHERE session_id = ?1",
        [sid],
        |r| r.get(0),
    )?;
    let role: SessionRole = wire(&role)?;
    let reviewer_write = role == SessionRole::Review && p.method == ClientFsMethod::FsWriteTextFile;
    let read_only = p.deny_reason == Some(ClientFsDenyReason::ReadOnlySession);
    if reviewer_write {
        ensure(read_only, || {
            "a fs_write_text_file of a review session must be denied with deny_reason \
             read_only_session"
                .into()
        })
    } else {
        ensure(!read_only, || {
            "deny_reason read_only_session is only for a fs_write_text_file of a review session"
                .into()
        })
    }
}

/// Whether an event of type `ty` naming `column = id` comes before `ev`. CONVENTIONS §0 rule 7:
/// bounded by `seq < ev.seq`, because the store inserts before it projects and a rebuild runs
/// with every later event already in `events`.
fn earlier_event(
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    column: &str,
    id: &str,
    ty: &str,
) -> R<bool> {
    let seq = i64::try_from(ev.seq).map_err(|_| Reject("seq out of range".into()))?;
    Ok(tx
        .query_row(
            &format!(
                "SELECT 1 FROM events WHERE authority_id = ?1 AND seq < ?2 AND {column} = ?3 \
                 AND type = ?4 LIMIT 1"
            ),
            rusqlite::params![ev.authority_id.as_str(), seq, id, ty],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// `session.denial_limit_reached`: the approval circuit breaker tripped (P2-8 §5, P4-5b).
fn denial_limit_reached(tx: &Transaction<'_>, ev: &EventEnvelope) -> R<()> {
    ensure(actor(ev) == ActorKind::Orchestrator, || {
        "session.denial_limit_reached is written by the orchestrator".into()
    })?;
    let sid = ev_session(ev)?;
    let state = known_session(tx, sid)?.state;
    ensure(
        matches!(
            state,
            SessionState::Idle | SessionState::Active | SessionState::AwaitingPermission
        ),
        || {
            format!(
                "session.denial_limit_reached needs a session that is idle, active or \
                 awaiting_permission (session is {})",
                state.as_str()
            )
        },
    )?;
    ensure(
        !earlier_event(tx, ev, "session_id", sid, "session.denial_limit_reached")?,
        || "at most one session.denial_limit_reached per session".into(),
    )?;
    // P2-8c: P8-3b parses nothing after the breaker tripped.
    ensure(
        !earlier_event(tx, ev, "session_id", sid, "session.review_verdict_recorded")?,
        || {
            "a reviewer session's session.denial_limit_reached must come before its \
             session.review_verdict_recorded"
                .into()
        },
    )
}

/// `review_verdict`: the verdict the orchestrator parsed from a reviewer session's output
/// (P2-8 §5, P8-3b). It never moves the task (T28 is the user's).
fn review_verdict(
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    p: &SessionReviewVerdictRecordedPayload,
) -> R<()> {
    ensure(actor(ev) == ActorKind::Orchestrator, || {
        "session.review_verdict_recorded is written by the orchestrator".into()
    })?;
    let sid = ev_session(ev)?;
    let s = known_session(tx, sid)?;
    let role: String = tx.query_row(
        "SELECT role FROM sessions WHERE session_id = ?1",
        [sid],
        |r| r.get(0),
    )?;
    ensure(wire::<SessionRole>(&role)? == SessionRole::Review, || {
        format!(
            "session.review_verdict_recorded needs a session whose role is review (role is {role})"
        )
    })?;
    ensure(
        !matches!(s.state, SessionState::Closed | SessionState::Failed),
        || {
            format!(
                "session.review_verdict_recorded is written before the reviewer session is closed \
                 or failed (session is {})",
                s.state.as_str()
            )
        },
    )?;
    ensure(
        !earlier_event(tx, ev, "session_id", sid, "session.review_verdict_recorded")?,
        || "at most one session.review_verdict_recorded per reviewer session".into(),
    )?;
    let limited = earlier_event(tx, ev, "session_id", sid, "session.denial_limit_reached")?;
    let denial_error = p.error == Some(ReviewVerdictError::DenialLimit);
    ensure(!denial_error || limited, || {
        "error denial_limit needs an earlier session.denial_limit_reached of this session".into()
    })?;
    ensure(
        !limited || (p.verdict == ReviewVerdict::Unparseable && denial_error),
        || {
            "after a session.denial_limit_reached the reviewer's verdict is only unparseable with \
             error denial_limit"
                .into()
        },
    )
}

fn status_name(s: AcceptanceStatus) -> &'static str {
    match s {
        AcceptanceStatus::Failing => "failing",
        AcceptanceStatus::Claimed => "claimed",
        AcceptanceStatus::Passed => "passed",
    }
}

/// The checklist of the task's latest `task.acceptance_recorded` before `ev` (CONVENTIONS §0
/// rule 7: bounded by `seq < ev.seq`; "latest" is the greatest such `seq`).
fn latest_checklist(
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    task_id: &str,
) -> R<Option<AcceptanceChecklist>> {
    let seq = i64::try_from(ev.seq).map_err(|_| Reject("seq out of range".into()))?;
    let row: Option<String> = tx
        .query_row(
            "SELECT json_extract(envelope_json, '$.payload.checklist') FROM events \
             WHERE authority_id = ?1 AND seq < ?2 AND task_id = ?3 \
             AND type = 'task.acceptance_recorded' ORDER BY seq DESC LIMIT 1",
            rusqlite::params![ev.authority_id.as_str(), seq, task_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(row.map(|s| serde_json::from_str(&s)).transpose()?)
}

/// `acceptance_recorded`: the task's acceptance checklist after a change (P2-8 §5, P6-3). The
/// item ids are unique and well formed (`AcceptanceChecklist::validate`).
fn acceptance_recorded(
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    p: &TaskAcceptanceRecordedPayload,
) -> R<()> {
    let a = actor(ev);
    ensure(
        matches!(
            a,
            ActorKind::User | ActorKind::Orchestrator | ActorKind::Adapter
        ),
        || {
            "task.acceptance_recorded is written by the user, the orchestrator or the adapter"
                .into()
        },
    )?;
    let tid = ev_task(ev)?;
    match p.change {
        AcceptanceChange::Defined => {
            let st = task(tx, tid)?.state;
            ensure(a == ActorKind::User, || {
                "change defined is written only by the user".into()
            })?;
            ensure(
                matches!(
                    st,
                    TaskState::Queued | TaskState::Preparing | TaskState::Running
                ),
                || {
                    format!(
                        "change defined only while the task is queued, preparing or running \
                         (task is {})",
                        st.as_str()
                    )
                },
            )?;
            for i in &p.checklist.items {
                ensure(i.status == AcceptanceStatus::Failing, || {
                    format!(
                        "change defined: every item starts failing (item {} is {})",
                        i.item_id,
                        status_name(i.status)
                    )
                })?;
                ensure(i.evidence.is_none(), || {
                    format!(
                        "change defined: items carry no evidence (item {})",
                        i.item_id
                    )
                })?;
            }
            Ok(())
        }
        AcceptanceChange::ItemChanged => item_changed(tx, ev, p, tid, a),
    }
}

/// `item_changed`: exactly the named item changes status, by the legal moves of P2-8 §5.
fn item_changed(
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    p: &TaskAcceptanceRecordedPayload,
    tid: &str,
    a: ActorKind,
) -> R<()> {
    let iid = p
        .item_id
        .as_deref()
        .ok_or_else(|| Reject("change item_changed names no item_id".into()))?;
    let prev = latest_checklist(tx, ev, tid)?.ok_or_else(|| {
        Reject("change item_changed needs an earlier checklist of this task".into())
    })?;
    let ids = |c: &AcceptanceChecklist| -> Vec<String> {
        c.items.iter().map(|i| i.item_id.clone()).collect()
    };
    ensure(ids(&prev) == ids(&p.checklist), || {
        "item_changed keeps the items of the previous checklist (change defined replaces them)"
            .into()
    })?;
    let pos = prev
        .items
        .iter()
        .position(|i| i.item_id == iid)
        .ok_or_else(|| {
            Reject(format!(
                "item_changed names item {iid}, which the checklist does not have"
            ))
        })?;
    for (o, n) in prev.items.iter().zip(&p.checklist.items) {
        ensure(o.item_id == iid || o == n, || {
            format!(
                "item_changed changes only item {iid} (item {} differs from the previous \
                 checklist)",
                o.item_id
            )
        })?;
    }
    let (old, new) = (&prev.items[pos], &p.checklist.items[pos]);
    ensure(
        old.description == new.description && old.verification == new.verification,
        || format!("item_changed changes only the status and evidence of item {iid}"),
    )?;
    let (frm, to) = (status_name(old.status), status_name(new.status));
    ensure(frm != to, || {
        format!("item_changed must change the status of item {iid} (it stays {to})")
    })?;
    ensure(
        new.status == AcceptanceStatus::Passed || new.evidence.is_none(),
        || format!("item {iid}: a {to} item carries no evidence"),
    )?;
    match (new.status, a) {
        (AcceptanceStatus::Claimed, _) => {
            ensure(old.status == AcceptanceStatus::Failing, || {
                format!("item {iid}: only a failing item can be claimed (it is {frm})")
            })?;
            ensure(a == ActorKind::Adapter, || {
                format!(
                    "item {iid}: only the adapter claims an item (actor is {})",
                    a.as_str()
                )
            })
        }
        (AcceptanceStatus::Failing, _) => ensure(
            matches!(a, ActorKind::User | ActorKind::Orchestrator),
            || {
                format!(
                    "item {iid}: only the user or the orchestrator marks an item failing (actor \
                     is {})",
                    a.as_str()
                )
            },
        ),
        (AcceptanceStatus::Passed, ActorKind::User) => ensure(
            matches!(new.evidence, Some(AcceptanceEvidence::UserConfirmed { .. })),
            || format!("item {iid} marked passed by the user needs evidence user_confirmed_at"),
        ),
        (AcceptanceStatus::Passed, ActorKind::Orchestrator) => check_evidence(tx, ev, tid, new),
        (AcceptanceStatus::Passed, _) => Err(Reject(format!(
            "item {iid} is marked passed only by the user or the orchestrator (actor is {})",
            a.as_str()
        ))),
    }
}

/// The orchestrator's `passed` cites a passed `check.finished` of the task, named like the
/// item's check, that finished after the task last entered `verifying`.
fn check_evidence(
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    tid: &str,
    item: &AcceptanceItem,
) -> R<()> {
    let iid = &item.item_id;
    let Some(AcceptanceEvidence::Check { check_id }) = &item.evidence else {
        return Err(Reject(format!(
            "item {iid} marked passed by the orchestrator needs evidence check_id"
        )));
    };
    let Verification::Check { check_name: want } = &item.verification else {
        return Err(Reject(format!(
            "item {iid} is verified manually: only the user marks it passed"
        )));
    };
    let cid = check_id.as_str();
    let row: Option<(String, String, String)> = tx
        .query_row(
            "SELECT task_id, name, state FROM checks WHERE check_id = ?1",
            [cid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((_, cname, cstate)) = row.filter(|(t, _, _)| t == tid) else {
        return Err(Reject(format!(
            "item {iid}: evidence {cid} is not a check of this task"
        )));
    };
    ensure(cstate == "passed", || {
        format!("item {iid}: evidence check {cid} is {cstate}, not passed")
    })?;
    ensure(cname == *want, || {
        format!("item {iid}: evidence check {cid} is named {cname}, not {want}")
    })?;
    let since: Option<i64> = tx.query_row(
        "SELECT entered_verifying_seq FROM tasks WHERE task_id = ?1",
        [tid],
        |r| r.get(0),
    )?;
    let seq = i64::try_from(ev.seq).map_err(|_| Reject("seq out of range".into()))?;
    let finished: Option<i64> = tx
        .query_row(
            "SELECT seq FROM events WHERE authority_id = ?1 AND seq < ?2 AND task_id = ?3 \
             AND type = 'check.finished' \
             AND json_extract(envelope_json, '$.payload.check_id') = ?4 \
             ORDER BY seq DESC LIMIT 1",
            rusqlite::params![ev.authority_id.as_str(), seq, tid, cid],
            |r| r.get(0),
        )
        .optional()?;
    ensure(
        matches!((since, finished), (Some(s), Some(f)) if f >= s),
        || {
            format!(
                "item {iid}: evidence check {cid} finished before the task last entered verifying"
            )
        },
    )
}

/// T28 / T29: `acceptance_ack` lists exactly the items of the latest checklist that are not
/// passed, and is required when there are any (P2-8 §5, P6-3 / P8-3b).
fn acceptance_ack(
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    task_id: &str,
    rule: &str,
    p: &TaskStateChangedPayload,
) -> R<()> {
    let mut open: Vec<String> = latest_checklist(tx, ev, task_id)?
        .map(|c| {
            c.items
                .into_iter()
                .filter(|i| i.status != AcceptanceStatus::Passed)
                .map(|i| i.item_id)
                .collect()
        })
        .unwrap_or_default();
    open.sort();
    match &p.acceptance_ack {
        None => ensure(open.is_empty(), || {
            format!(
                "{rule} while acceptance items are not passed ({}) needs acceptance_ack",
                open.join(", ")
            )
        }),
        Some(ack) => {
            let mut got = ack.unverified_item_ids.clone();
            got.sort();
            ensure(got == open, || {
                let listed = if open.is_empty() {
                    "none".to_owned()
                } else {
                    open.join(", ")
                };
                format!(
                    "acceptance_ack.unverified_item_ids must be the items of the task's latest \
                     checklist that are not passed ({listed})"
                )
            })
        }
    }
}

fn session_ack(
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    p: &SessionResultAcknowledgedPayload,
) -> R<()> {
    let s = known_session(tx, ev_session(ev)?)?;
    ensure(
        matches!(s.state, SessionState::Closed | SessionState::Failed),
        || "a session result can only be acknowledged once the session is closed/failed".into(),
    )?;
    ensure(actor(ev) == ActorKind::User, || {
        "only the user acknowledges a session result".into()
    })?;
    let bulk_ok = s.state == SessionState::Closed
        && matches!(s.outcome.as_deref(), Some("succeeded" | "cancelled"));
    ensure(
        p.method != AcknowledgementMethod::BulkMarkedReviewed || bulk_ok,
        || {
            format!(
                "'Mark completed as reviewed' never applies to a {} session with outcome {}",
                s.state.as_str(),
                s.outcome.as_deref().unwrap_or("None")
            )
        },
    )
}

/// docs/ux/states-and-indicators.md section 5. The "waiting for the user" rules need the
/// attention model (P8-1) and are not checked here.
fn session_archived(tx: &Transaction<'_>, ev: &EventEnvelope, p: &SessionArchivedPayload) -> R<()> {
    let s = known_session(tx, ev_session(ev)?)?;
    ensure(!s.archived, || "session is already archived".into())?;
    match p.by {
        ArchivedBy::Auto => {
            ensure(actor(ev) == ActorKind::Orchestrator, || {
                "auto-archive is written by the orchestrator".into()
            })?;
            ensure(s.parent.is_some(), || {
                "a main (parent-less) session is never auto-archived".into()
            })?;
            let finished = s.state == SessionState::Closed
                && matches!(s.outcome.as_deref(), Some("succeeded" | "cancelled"));
            ensure(finished, || {
                format!(
                    "auto-archive requires a closed child session with outcome succeeded or \
                     cancelled; a failed session is never auto-archived (state {}, outcome {})",
                    s.state.as_str(),
                    s.outcome.as_deref().unwrap_or("None")
                )
            })?;
            ensure(
                s.opened_seq.unwrap_or(0) > s.closed_seq.unwrap_or(0),
                || {
                    "auto-archive requires the result to have been opened after the session \
                 finished (marking it reviewed does not count)"
                        .into()
                },
            )?;
            ensure(!s.restored, || {
                "a session the user restored is never auto-archived again".into()
            })
        }
        ArchivedBy::User => {
            ensure(actor(ev) == ActorKind::User, || {
                "archived by 'user' must have a user actor".into()
            })?;
            if s.parent.is_some() {
                return ensure(
                    matches!(
                        s.state,
                        SessionState::Closed
                            | SessionState::Failed
                            | SessionState::Suspended
                            | SessionState::Disconnected
                    ),
                    || {
                        format!(
                            "manual archive of a child session is offered only when it is \
                             closed, failed, suspended or disconnected (session is {})",
                            s.state.as_str()
                        )
                    },
                );
            }
            let t = task(tx, &s.task_id)?;
            ensure(ack_task_state(t.state) && !t.paused, || {
                format!(
                    "manual archive of a main session is offered only in a terminal task \
                     state, not while it is running, queued, paused or awaiting (task is {})",
                    if t.paused { "paused" } else { t.state.as_str() }
                )
            })
        }
    }
}

fn session_unarchived(
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    p: &SessionUnarchivedPayload,
) -> R<()> {
    let s = known_session(tx, ev_session(ev)?)?;
    ensure(s.archived, || "session is not archived".into())?;
    match p.by {
        UnarchivedBy::User => ensure(actor(ev) == ActorKind::User, || {
            "unarchived by 'user' must have a user actor".into()
        }),
        UnarchivedBy::System => {
            let recovering = recovery_rules::bracket(tx)?.is_some();
            let writer = if recovering {
                ActorKind::Recovery
            } else {
                ActorKind::Orchestrator
            };
            ensure(actor(ev) == writer, || {
                "a system unarchive is written by the orchestrator, or by the recovery actor \
                 while recovery is in progress"
                    .into()
            })?;
            // Outside the bracket "waiting" needs derived attention (P8-1).
            ensure(
                !recovering || recovery_rules::waiting(tx, ev_task(ev)?)?.contains(ev_session(ev)?),
                || {
                    "a system unarchive happens only when the archived session is waiting for \
                     the user"
                        .into()
                },
            )
        }
    }
}

fn approval_requested(
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    p: &ApprovalRequestedPayload,
) -> R<()> {
    let aid = p.approval_id.as_str();
    ensure(approval(tx, aid)?.is_none(), || {
        "approval already exists".into()
    })?;
    let tid = ev_task(ev)?;
    let st = task(tx, tid)?.state;
    if p.return_state.is_some() {
        let other: Option<String> = tx
            .query_row(
                "SELECT approval_id FROM approvals WHERE task_id = ?1 AND state = 'pending' \
                 AND return_state IS NOT NULL ORDER BY requested_seq LIMIT 1",
                [tid],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(other) = other {
            return Err(Reject(format!(
                "approval {other} of this task is already pending and blocking; a second \
                 blocking approval is held by the adapter/policy until the first is resolved"
            )));
        }
    }
    match p.source {
        ApprovalSource::AcpPermission => {
            let sid = ev
                .session_id
                .as_ref()
                .ok_or_else(|| Reject("ACP permission approvals are session-scoped".into()))?;
            ensure(
                known_session(tx, sid.as_str())?.state == SessionState::Active,
                || "ACP permission requests arrive during an active turn".into(),
            )?;
            ensure(actor(ev) == ActorKind::Adapter, || {
                "ACP permission approvals are requested by the adapter".into()
            })?;
            let acp = p
                .acp
                .as_ref()
                .ok_or_else(|| Reject("ACP permission approvals carry acp".into()))?;
            let want = acp_permission_fingerprint(&acp.tool_call_id, &p.title);
            ensure(p.operation_fingerprint == want, || {
                "ACP operation_fingerprint is not sha256(canonical {kind: tool_call, target: \
                 {tool_call_id, title}})"
                    .into()
            })?;
        }
        ApprovalSource::HostPolicy => {
            ensure(actor(ev) == ActorKind::Policy, || {
                "host_policy approvals are requested by policy".into()
            })?;
            let op = match &p.operation_id {
                Some(o) => operation(tx, o.as_str())?,
                None => None,
            };
            let op = op
                .filter(|o| {
                    o.task_id == tid && o.state == OperationState::Recorded && o.approval_id == aid
                })
                .ok_or_else(|| {
                    Reject(
                        "host_policy approval must follow operation.recorded of the same task \
                         naming this approval_id"
                            .into(),
                    )
                })?;
            ensure(
                p.operation_kind == op.kind_name && p.operation_fingerprint.as_str() == op.key,
                || {
                    "host_policy operation_kind/operation_fingerprint must equal the \
                     operation's kind/idempotency_key"
                        .into()
                },
            )?;
        }
    }
    if p.request_kind == Some(RequestKind::Question) {
        // P2-8 §5 (the P4-5a rule); the schema allows request_kind only for acp_permission.
        ensure(
            matches!(
                p.classified_kind,
                Some(PolicyClass::ReadOnly | PolicyClass::Unclassified)
            ),
            || {
                "request_kind question is only for classified_kind read_only or unclassified \
                 (a question names no command or path)"
                    .into()
            },
        )?;
        let options = p.acp.as_ref().map_or(&[][..], |a| &a.options[..]);
        ensure(
            options.len() >= 2
                && options
                    .iter()
                    .all(|o| o.kind == AcpPermissionOptionKind::AllowOnce),
            || "request_kind question needs at least two options, all allow_once".into(),
        )?;
    }
    let rs = p.return_state.map(|r| r.as_str());
    match st {
        TaskState::Running | TaskState::Pr | TaskState::Ci => {
            ensure(rs == Some(st.as_str()), || {
                format!(
                    "an approval requested while the task is {0} blocks it: return_state must \
                     be {0}",
                    st.as_str()
                )
            })
        }
        TaskState::Verifying | TaskState::Review => ensure(rs.is_none(), || {
            format!(
                "approval requested while task is {} is non-blocking and must not carry \
                 return_state",
                st.as_str()
            )
        }),
        s if ended_task(s) => ensure(
            p.source == ApprovalSource::HostPolicy
                && matches!(
                    p.operation_kind.as_str(),
                    "branch_delete" | "worktree_remove"
                )
                && rs.is_none(),
            || {
                format!(
                    "only non-blocking cleanup approvals (branch_delete, worktree_remove) \
                     exist for a {} task",
                    s.as_str()
                )
            },
        ),
        s => Err(Reject(format!(
            "approvals cannot be requested while the task is {}",
            s.as_str()
        ))),
    }
}

fn approval_resolved(
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    p: &ApprovalResolvedPayload,
) -> R<()> {
    use agentdock_core::payload::approval::{AcpOutcomeKind, ResolvedState};
    let aid = p.approval_id.as_str();
    let a = approval(tx, aid)?.ok_or_else(|| Reject("unknown approval".into()))?;
    routed(ev, &a.task_id, "approval")?;
    ensure(
        ev.session_id.as_ref().map(|s| s.as_str()) == a.session_id.as_deref(),
        || "session_id of the event is not the session of the approval it names".into(),
    )?;
    let state = name(&p.state)?;
    let actor = actor(ev);
    let unused_grant = a.state == ApprovalState::Approved
        && a.source == ApprovalSource::HostPolicy
        && p.state == ResolvedState::Invalidated
        && !a.consumed;
    ensure(a.state == ApprovalState::Pending || unused_grant, || {
        format!("approval already {}", a.state_name)
    })?;
    // P2-8 §5: a refusal marker takes the actors of the state it stands for, not those of
    // `cancelled`.
    let refusal = p.refusal.filter(|_| p.state == ResolvedState::Cancelled);
    let (label, allowed): (String, &[ActorKind]) = match refusal {
        Some(r) => (
            format!("cancelled with refusal {}", name(&r)?),
            match r {
                Refusal::Denied => &[ActorKind::User, ActorKind::Policy],
                Refusal::Expired => &[ActorKind::Policy, ActorKind::Orchestrator],
            },
        ),
        None => (
            state.clone(),
            match p.state {
                ResolvedState::Approved | ResolvedState::Denied => {
                    &[ActorKind::User, ActorKind::Policy]
                }
                ResolvedState::Expired => &[ActorKind::Policy, ActorKind::Orchestrator],
                ResolvedState::Cancelled => &[ActorKind::User, ActorKind::Orchestrator],
                ResolvedState::Invalidated => &[ActorKind::Recovery, ActorKind::Orchestrator],
                ResolvedState::Answered => &[ActorKind::User],
            },
        ),
    };
    ensure(allowed.contains(&actor), || {
        format!("{label} cannot be decided by {}", actor.as_str())
    })?;
    if p.state == ResolvedState::Approved && actor != ActorKind::User {
        if a.source == ApprovalSource::HostPolicy && human_only_kind(&a.kind) {
            return Err(Reject(format!(
                "approval for {} can only be granted by the user",
                a.kind
            )));
        }
        if let Some(c) = a
            .classified
            .filter(|c| a.source == ApprovalSource::AcpPermission && human_only_class(*c))
        {
            return Err(Reject(format!(
                "approval classified {} can only be granted by the user",
                name(&c)?
            )));
        }
    }
    ensure(
        !(actor == ActorKind::Policy
            && (matches!(p.state, ResolvedState::Approved | ResolvedState::Denied)
                || refusal == Some(Refusal::Denied))
            && p.policy_rule_id.is_none()),
        || "policy decisions must name policy_rule_id".into(),
    )?;
    ensure(p.state != ResolvedState::Answered || a.question, || {
        "answered resolves only a question (request_kind question)".into()
    })?;
    if p.state == ResolvedState::Invalidated && actor == ActorKind::Orchestrator && !unused_grant {
        let gone = match &a.session_id {
            Some(sid) => session(tx, sid)?.is_none_or(|s| !live_session(s.state)),
            None => false,
        };
        ensure(gone, || {
            "the orchestrator only invalidates unused grants or requests whose session is gone"
                .into()
        })?;
    }
    if a.state == ApprovalState::Pending && a.return_state.is_some() {
        let t = task(tx, &a.task_id)?;
        ensure(
            t.state == TaskState::AwaitingApproval
                && t.awaiting_approval_id.as_deref() == Some(aid),
            || {
                "a blocking approval is resolved only while the task is awaiting_approval on it"
                    .into()
            },
        )?;
    }
    let live_acp =
        a.source == ApprovalSource::AcpPermission && p.state != ResolvedState::Invalidated;
    let Some(out) = &p.acp_outcome else {
        return ensure(!live_acp, || {
            "ACP permission resolution must record what was answered to the agent".into()
        });
    };
    ensure(live_acp, || {
        "acp_outcome only applies to live ACP permission requests".into()
    })?;
    let options = a.acp.iter().flat_map(|acp| acp.options.iter());
    if p.state == ResolvedState::Cancelled {
        ensure(out.outcome == AcpOutcomeKind::Cancelled, || {
            "cancelled approvals answer the agent with outcome 'cancelled'".into()
        })?;
        let reject_offered = options.clone().any(|o| {
            matches!(
                o.kind,
                AcpPermissionOptionKind::RejectOnce | AcpPermissionOptionKind::RejectAlways
            )
        });
        return ensure(refusal.is_none() || !(a.question || reject_offered), || {
            "refusal is only for a permission request that offers no reject_* option (with one, \
             select it as denied or expired)"
                .into()
        });
    }
    let want = if matches!(p.state, ResolvedState::Approved | ResolvedState::Answered) {
        "allow_"
    } else {
        "reject_"
    };
    let kind = options
        .clone()
        .find(|o| Some(o.option_id.as_str()) == out.option_id.as_deref())
        .map(|o| name(&o.kind))
        .transpose()?;
    ensure(
        out.outcome == AcpOutcomeKind::Selected && kind.is_some_and(|k| k.starts_with(want)),
        || format!("{state} must select an {want}* option"),
    )
}

/// Rule 5 (checkpoint-and-replay.md), validator lines 938-978.
fn operation_recorded(
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    p: &OperationRecordedPayload,
) -> R<()> {
    let oid = p.operation_id.as_str();
    ensure(operation(tx, oid)?.is_none(), || {
        "operation already recorded".into()
    })?;
    let tid = ev_task(ev)?;
    ensure(actor(ev) == ActorKind::Orchestrator, || {
        format!(
            "operation.recorded is written by the orchestrator, not {}",
            actor(ev).as_str()
        )
    })?;
    let st = task(tx, tid)?.state;
    ensure(op_states(p.kind).contains(&st), || {
        format!(
            "cannot record {} while task is {}",
            name(&p.kind).unwrap_or_default(),
            st.as_str()
        )
    })?;
    ensure(approval(tx, p.approval_id.as_str())?.is_none(), || {
        "each operation needs a fresh approval id".into()
    })?;
    let key = p.idempotency_key.as_str();
    let sup = p.supersedes_operation_id.as_ref().map(|s| s.as_str());
    if let Some(sup) = sup {
        let other =
            operation(tx, sup)?.ok_or_else(|| Reject("supersedes an unknown operation".into()))?;
        ensure(other.key == key && other.task_id == tid, || {
            "supersedes_operation_id must name an operation of the same task with the same \
             idempotency_key"
                .into()
        })?;
    }
    let same_key = operations(tx, "idempotency_key", key)?;
    let superseded: Vec<String> = tx
        .prepare(
            "SELECT supersedes_operation_id FROM operations \
             WHERE supersedes_operation_id IS NOT NULL",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for other in same_key {
        use OperationState::*;
        if Some(other.id.as_str()) == sup {
            let supersedable = matches!(
                other.state,
                ReconciledNotApplied | ReconciledUndeterminable | Abandoned
            ) || (other.state == Failed
                && other.effect == Some(FailureEffect::None))
                || (other.state == OutcomeUnknown
                    && other.repeatability == Repeatability::IdempotentWithKey);
            if supersedable {
                continue;
            }
            if other.state == Failed {
                return Err(Reject(
                    "superseding a failed attempt with unknown effect requires reconciliation \
                     first"
                        .into(),
                ));
            }
        } else if superseded.contains(&other.id)
            && !matches!(
                other.state,
                Recorded | Started | Succeeded | ReconciledApplied
            )
        {
            // An earlier link of the same supersede chain that is known not to have taken effect.
            continue;
        }
        return Err(Reject(format!(
            "same idempotency_key as {} ({}); non-repeatable work must not be redone",
            other.id, other.state_name
        )));
    }
    Ok(())
}

/// Current CI evidence for a merge start: at least one CI check started
/// after the task entered `ci`, and every such check passed. An approval
/// detour does not reset `entered_ci_seq`, so evidence from before the
/// detour still counts; evidence from an earlier `ci` entry does not.
fn current_ci_evidence_passed(tx: &Transaction<'_>, t: &Task, task_id: &str) -> R<bool> {
    let since = t.entered_ci_seq.unwrap_or(0);
    let mut stmt = tx.prepare(
        "SELECT state FROM checks WHERE task_id = ?1 AND origin = 'ci' AND started_seq > ?2",
    )?;
    let mut rows = stmt.query(rusqlite::params![task_id, since])?;
    let mut started = 0usize;
    while let Some(r) = rows.next()? {
        started += 1;
        if wire::<CheckState>(&r.get::<_, String>(0)?)? != CheckState::Passed {
            return Ok(false);
        }
    }
    Ok(started > 0)
}

/// Rules 3, 4, 9, 10; validator lines 980-1020.
fn operation_started(
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    p: &OperationStartedPayload,
) -> R<()> {
    let op = operation(tx, p.operation_id.as_str())?
        .ok_or_else(|| Reject("operation must be recorded before it starts".into()))?;
    routed(ev, &op.task_id, "operation")?;
    ensure(op.state == OperationState::Recorded, || {
        format!(
            "operation is {}; an operation id executes at most once",
            op.state_name
        )
    })?;
    match actor(ev) {
        ActorKind::Recovery => {
            return Err(Reject(
                "crash recovery never (re)starts an operation".into(),
            ))
        }
        ActorKind::Orchestrator => {}
        other => {
            return Err(Reject(format!(
                "operations are started by the orchestrator, not {}",
                other.as_str()
            )))
        }
    }
    let t = task(tx, &op.task_id)?;
    let expected = op.target.expected_sha.as_ref().map(|s| s.as_str());
    if op.kind == OperationKind::GitPush {
        let clean_head = match &t.checkpoint {
            Some(Some(wt)) if !wt.dirty => Some(wt.head_sha.as_str()),
            _ => None,
        };
        ensure(clean_head.is_some() && clean_head == expected, || {
            "git_push expected_sha must equal the head_sha of the task's latest clean checkpoint \
             (the latest task.checkpoint_recorded must carry a worktree)"
                .into()
        })?;
    }
    if op.kind == OperationKind::PrMerge {
        let head = operations(tx, "task_id", &op.task_id)?
            .into_iter()
            .filter(|o| {
                o.kind == OperationKind::GitPush
                    && matches!(
                        o.state,
                        OperationState::Succeeded | OperationState::ReconciledApplied
                    )
            })
            .max_by_key(|o| o.done_seq)
            .and_then(|o| o.target.expected_sha.map(|s| s.as_str().to_owned()));
        ensure(head.as_deref() == expected, || {
            format!(
                "pr_merge expected_sha must equal the PR head AgentDock last pushed ({})",
                head.as_deref().unwrap_or("None")
            )
        })?;
        ensure(current_ci_evidence_passed(tx, &t, &op.task_id)?, || {
            "pr_merge cannot start without current CI evidence: CI checks since entering ci \
             must have passed"
                .into()
        })?;
    }
    ensure(op_states(op.kind).contains(&t.state), || {
        format!(
            "operation {} cannot start while task is {}",
            op.kind_name,
            t.state.as_str()
        )
    })?;
    ensure(op.approval_id == p.approval_id.as_str(), || {
        "started with a different approval than recorded".into()
    })?;
    let a = approval(tx, p.approval_id.as_str())?
        .filter(|a| a.state == ApprovalState::Approved)
        .ok_or_else(|| Reject("operation started without an approved approval".into()))?;
    ensure(a.task_id == op.task_id, || {
        "approval belongs to another task".into()
    })?;
    ensure(a.fingerprint == op.key, || {
        "approval fingerprint does not match the operation idempotency_key".into()
    })?;
    if let Some(exp) = &a.expires_at {
        // validate_fixtures.py compares recorded_at (the packet's table says occurred_at; the
        // validator wins).
        ensure(ev.recorded_at.to_rfc3339_millis() < *exp, || {
            format!("approval expired at {exp}; an expired grant authorizes nothing")
        })?;
    }
    ensure(!a.consumed, || {
        "approval already consumed by another execution".into()
    })
}

fn operation_finished(
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    oid: &str,
    new_state: &str,
    cause: Option<OutcomeUnknownCause>,
) -> R<()> {
    let op = operation(tx, oid)?
        .filter(|o| o.state == OperationState::Started)
        .ok_or_else(|| Reject(format!("operation must be started to become {new_state}")))?;
    routed(ev, &op.task_id, "operation")?;
    let a = actor(ev);
    match cause {
        None => ensure(result_actor(a), || {
            format!(
                "operation.{new_state} is reported by the orchestrator or integration that ran \
                 it, not {}",
                a.as_str()
            )
        }),
        Some(cause) => {
            let want = match cause {
                OutcomeUnknownCause::HostCrash => ActorKind::Recovery,
                OutcomeUnknownCause::Killed => ActorKind::Orchestrator,
            };
            ensure(a == want, || {
                format!(
                    "outcome_unknown with cause {} is assigned by {}",
                    name(&cause).unwrap_or_default(),
                    want.as_str()
                )
            })?;
            ensure(
                !(cause == OutcomeUnknownCause::Killed && op.kind == OperationKind::PrMerge),
                || {
                    "a started pr_merge cannot be killed (ADR-0002 PRL-5); cancel/interrupt \
                     waits for its result"
                        .into()
                },
            )
        }
    }
}

fn operation_abandoned(
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    p: &OperationAbandonedPayload,
) -> R<()> {
    use agentdock_core::payload::operation::AbandonReason;
    let op = operation(tx, p.operation_id.as_str())?
        .filter(|o| o.state == OperationState::Recorded)
        .ok_or_else(|| {
            Reject("only recorded (never started) operations can be abandoned".into())
        })?;
    routed(ev, &op.task_id, "operation")?;
    let a = actor(ev);
    ensure(
        matches!(
            a,
            ActorKind::Orchestrator | ActorKind::Policy | ActorKind::User | ActorKind::Recovery
        ),
        || format!("operations are not abandoned by {}", a.as_str()),
    )?;
    ensure(
        (a == ActorKind::Recovery) == (p.reason == AbandonReason::HostRecovery),
        || "reason host_recovery goes with the recovery actor".into(),
    )?;
    let appr = approval(tx, &op.approval_id)?;
    let astate = appr
        .as_ref()
        .map(|x| x.state_name.as_str())
        .unwrap_or("None");
    let reason = name(&p.reason)?;
    if let Some(want) = reason.strip_prefix("approval_") {
        ensure(astate == want, || {
            format!("reason {reason} but the approval is {astate}")
        })?;
    }
    let blocking = appr.as_ref().is_some_and(|x| {
        x.state == ApprovalState::Pending || (x.state == ApprovalState::Approved && !x.consumed)
    });
    ensure(!blocking, || {
        format!(
            "approval {} is {astate}; resolve or invalidate it before abandoning",
            op.approval_id
        )
    })
}

fn operation_reconciled(
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    p: &OperationReconciledPayload,
) -> R<()> {
    let op = operation(tx, p.operation_id.as_str())?
        .filter(|o| o.state == OperationState::OutcomeUnknown)
        .ok_or_else(|| Reject("only outcome_unknown operations are reconciled".into()))?;
    routed(ev, &op.task_id, "operation")?;
    ensure(
        matches!(
            actor(ev),
            ActorKind::Orchestrator | ActorKind::Integration | ActorKind::User
        ),
        || "reconciliation is a live read-only probe, not part of recovery".into(),
    )?;
    ensure(
        op.strategy != ReconcileStrategy::None || p.finding == ReconcileFinding::Undeterminable,
        || {
            "reconcile_strategy 'none' has no probe; the only possible finding is undeterminable"
                .into()
        },
    )
}

fn check_finished(tx: &Transaction<'_>, ev: &EventEnvelope, p: &CheckFinishedPayload) -> R<()> {
    let row: Option<(String, String)> = tx
        .query_row(
            "SELECT task_id, state FROM checks WHERE check_id = ?1",
            [p.check_id.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (task_id, _) = row
        .filter(|(_, s)| wire::<CheckState>(s).ok() == Some(CheckState::Running))
        .ok_or_else(|| Reject("check must be running".into()))?;
    routed(ev, &task_id, "check")?;
    let a = actor(ev);
    if name(&p.state)? == "outcome_unknown" {
        ensure(a == ActorKind::Recovery, || {
            "outcome_unknown is assigned by crash recovery".into()
        })
    } else {
        ensure(result_actor(a), || {
            format!(
                "check results are reported by the orchestrator or integration, not {}",
                a.as_str()
            )
        })
    }
}

// -- transitions ------------------------------------------------------------------------------

/// After the P2-3 check: validate_fixtures.py `task_state_changed` extras and
/// `_generic_task_rules` (state-machines.md "Rules checked on every task.state_changed").
pub(super) fn task_transition(
    tx: &Transaction<'_>,
    ev: &EventEnvelope,
    task_id: &str,
    p: &TaskStateChangedPayload,
) -> R<()> {
    if p.from == TaskState::Failed {
        failed_task_in_live_project(tx, ev, task_id)?;
    }
    let to = p.to;
    if to != TaskState::AwaitingApproval {
        let pending: Option<String> = tx
            .query_row(
                "SELECT approval_id FROM approvals WHERE task_id = ?1 AND state = 'pending' \
                 ORDER BY requested_seq LIMIT 1",
                [task_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(aid) = pending {
            return Err(Reject(format!(
                "approval {aid} still pending while the task moves to {}; resolve it first",
                to.as_str()
            )));
        }
    }
    for op in operations(tx, "task_id", task_id)? {
        if op.state == OperationState::Recorded {
            if let Some(a) = approval(tx, &op.approval_id)?.filter(|a| {
                matches!(
                    a.state,
                    ApprovalState::Denied
                        | ApprovalState::Expired
                        | ApprovalState::Cancelled
                        | ApprovalState::Invalidated
                )
            }) {
                return Err(Reject(format!(
                    "operation {} is still recorded although its approval was {}; record \
                     operation.abandoned first",
                    op.id, a.state_name
                )));
            }
        }
        let open = matches!(op.state, OperationState::Recorded | OperationState::Started);
        if open && to != TaskState::AwaitingApproval && !op_states(op.kind).contains(&to) {
            return Err(Reject(format!(
                "operation {} ({}) is {} but the task moves to {}",
                op.id,
                op.kind_name,
                op.state_name,
                to.as_str()
            )));
        }
    }
    if let (TaskState::Interrupted, Some(intr)) = (to, &p.interruption) {
        ensure(
            actor(ev) != ActorKind::Recovery || intr.reason == InterruptionReason::HostCrashed,
            || "recovery may only interrupt with reason host_crashed".into(),
        )?;
        // P2-8 §5: the safety stops (P4-5b, P8-3a).
        let sources: &[TaskState] = match intr.reason {
            InterruptionReason::DenialLimitReached => {
                &[TaskState::Running, TaskState::AwaitingApproval]
            }
            InterruptionReason::WorkspaceTrustRequired => {
                &[TaskState::Preparing, TaskState::Running, TaskState::Review]
            }
            _ => &[],
        };
        if !sources.is_empty() {
            let reason = name(&intr.reason)?;
            ensure(actor(ev) == ActorKind::Orchestrator, || {
                format!("interruption reason {reason} is written only by the orchestrator")
            })?;
            ensure(sources.contains(&p.from), || {
                let names: Vec<&str> = sources.iter().map(|s| s.as_str()).collect();
                let (last, rest) = names.split_last().unwrap_or((&"", &[]));
                format!(
                    "interruption reason {reason} is entered only from {} or {last} (task is {})",
                    rest.join(", "),
                    p.from.as_str()
                )
            })?;
            if intr.reason == InterruptionReason::DenialLimitReached {
                ensure(
                    earlier_event(tx, ev, "task_id", task_id, "session.denial_limit_reached")?,
                    || {
                        "interruption reason denial_limit_reached needs an earlier \
                         session.denial_limit_reached of one of the task's sessions"
                            .into()
                    },
                )?;
            }
        }
        if intr.auto_resume_armed {
            let policy = task(tx, task_id)?.policy;
            let (flag, on) = match intr.reason {
                InterruptionReason::QuotaExhausted => ("on_quota_reset", policy.on_quota_reset),
                InterruptionReason::RateLimited => ("on_rate_limit", policy.on_rate_limit),
                _ => {
                    return Err(Reject(
                        "auto_resume_armed is only allowed for quota_exhausted/rate_limited".into(),
                    ))
                }
            };
            ensure(on, || {
                format!("auto_resume_armed but task policy {flag} is false")
            })?;
        }
    }
    if p.from == TaskState::Review && matches!(to, TaskState::Pr | TaskState::Completed) {
        let rule = if to == TaskState::Pr { "T28" } else { "T29" };
        acceptance_ack(tx, ev, task_id, rule, p)?;
    }
    Ok(())
}

/// After the P2-3 check: validate_fixtures.py `session_state_changed` extras.
pub(super) fn session_transition(
    tx: &Transaction<'_>,
    session_id: &str,
    from: SessionState,
    p: &SessionStateChangedPayload,
) -> R<()> {
    use agentdock_core::SessionTrigger as T;
    if matches!(p.trigger, T::PromptSubmitted | T::ContinuePrompt) {
        let owner: Option<String> = match &p.turn_id {
            Some(turn) => tx
                .query_row(
                    "SELECT session_id FROM turns WHERE turn_id = ?1",
                    [turn.as_str()],
                    |r| r.get(0),
                )
                .optional()?,
            None => None,
        };
        ensure(owner.as_deref() == Some(session_id), || {
            "turn must be recorded with session.prompt_submitted first".into()
        })?;
    }
    if p.trigger == T::PermissionRequested {
        let aid = p.approval_id.as_ref().map(|a| a.as_str()).unwrap_or("");
        let a = approval(tx, aid)?
            .filter(|a| {
                a.state == ApprovalState::Pending && a.source == ApprovalSource::AcpPermission
            })
            .ok_or_else(|| {
                Reject("ACP permission must be recorded as a pending approval first".into())
            })?;
        ensure(a.session_id.as_deref() == Some(session_id), || {
            "permission_requested must name an approval of this session".into()
        })?;
    }
    if p.trigger == T::PermissionResolved {
        let waiting = known_session(tx, session_id)?.waiting_approval_id;
        ensure(
            p.approval_id.as_ref().map(|a| a.as_str()) == waiting.as_deref(),
            || "permission_resolved must name the approval the session is waiting on".into(),
        )?;
    }
    // S09 (active -> idle) and S14 (awaiting_permission -> active): the adapter forwards one
    // permission request of a session at a time.
    let edge = match (from, p.to) {
        (SessionState::Active, SessionState::Idle) => Some("S09"),
        (SessionState::AwaitingPermission, SessionState::Active) => Some("S14"),
        _ => None,
    };
    if let Some(edge) = edge {
        let pending: Option<String> = tx
            .query_row(
                "SELECT approval_id FROM approvals WHERE session_id = ?1 AND state = 'pending' \
                 ORDER BY requested_seq LIMIT 1",
                [session_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(other) = pending {
            return Err(Reject(format!(
                "{edge}: approval {other} of this session is still pending (the adapter \
                 forwards one permission request of a session at a time)"
            )));
        }
    }
    Ok(())
}

/// Branches of `operation_started` that no accepted event prefix can reach: an operation's
/// approval id must be fresh when it is recorded and a host_policy approval must name that
/// operation, so its approval is always of the same task and carries its key, and an approval is
/// consumed only by the one start of its operation. The validator reports them only because it
/// keeps going after an error; here the projection rows are written directly.
#[cfg(test)]
mod unreachable_start_branches {
    use super::*;
    use rusqlite::{params, Connection};

    const TASK: &str = "tsk_01JDQ001000000000000000001";
    const OTHER: &str = "tsk_01JDQ001000000000000000002";
    const KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const START: &str = r#"{"schema_version": 1, "id": "evt_01JDQ001000000000000000043",
        "authority_id": "local", "seq": 43, "occurred_at": "2026-11-17T02:00:43.000Z",
        "recorded_at": "2026-11-17T02:00:43.000Z", "project_id": "prj_01JDQ001000000000000000001",
        "task_id": "tsk_01JDQ001000000000000000001", "type": "operation.started",
        "actor": {"kind": "orchestrator"}, "provenance": "live",
        "redaction": {"policy_version": 1, "applied_rules": []},
        "payload": {"operation_id": "op_01JDQ001000000000000000001",
                    "approval_id": "apr_01JDQ001000000000000000002"}}"#;

    /// A recorded `pr_comment` of TASK (in `pr`); the approval row is the caller's.
    fn start_with_approval(task: &str, fingerprint: &str, consumed: bool) -> String {
        let mut conn = Connection::open_in_memory().unwrap();
        for m in crate::MIGRATIONS {
            conn.execute_batch(m.sql).unwrap();
        }
        for t in [TASK, OTHER] {
            conn.execute(
                "INSERT INTO tasks (task_id, project_id, objective, state, \
                 auto_resume_policy_json, created_at, updated_at, last_seq) \
                 VALUES (?1, 'prj_01JDQ001000000000000000001', 'x', 'pr', \
                 '{\"on_quota_reset\":false,\"on_rate_limit\":false}', 't', 't', 1)",
                [t],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO operations (operation_id, task_id, kind, repeatability, \
             idempotency_key, target_json, approval_id, reconcile_strategy, state, \
             attempt_count, recorded_seq) VALUES ('op_01JDQ001000000000000000001', ?1, \
             'pr_comment', 'idempotent_with_key', ?2, ?3, 'apr_01JDQ001000000000000000002', \
             'pr_state_lookup', 'recorded', 0, 2)",
            params![
                TASK,
                KEY,
                format!(r#"{{"description":"c","pr_number":1,"content_sha256":"{KEY}"}}"#)
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO approvals (approval_id, task_id, source, state, operation_kind, \
             operation_fingerprint, title, scope, requested_at, requested_seq, consumed) \
             VALUES ('apr_01JDQ001000000000000000002', ?1, 'host_policy', 'approved', \
             'pr_comment', ?2, 'Comment', 'once', 't', 3, ?3)",
            params![task, fingerprint, consumed],
        )
        .unwrap();
        let ev: EventEnvelope = serde_json::from_str(START).unwrap();
        let EventBody::OperationStarted(p) = ev.body().unwrap() else {
            unreachable!()
        };
        let tx = conn.transaction().unwrap();
        match operation_started(&tx, &ev, &p) {
            Err(Reject(m)) => m,
            Ok(()) => panic!("accepted"),
        }
    }

    #[test]
    fn approval_of_other_task() {
        assert_eq!(
            start_with_approval(OTHER, KEY, false),
            "approval belongs to another task"
        );
    }

    #[test]
    fn approval_for_other_key() {
        assert_eq!(
            start_with_approval(TASK, &"2".repeat(64), false),
            "approval fingerprint does not match the operation idempotency_key"
        );
    }

    #[test]
    fn approval_already_consumed() {
        assert_eq!(
            start_with_approval(TASK, KEY, true),
            "approval already consumed by another execution"
        );
    }
}
