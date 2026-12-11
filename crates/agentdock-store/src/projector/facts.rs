//! P2-3 facts built from the projections, read through the append transaction.

use std::collections::HashMap;

use agentdock_core::payload::common::{CapabilitySnapshot, Interruption};
use agentdock_core::transitions::{
    ChecksSincePhase, InterruptionFacts, LaunchCapabilities, SessionFacts, TaskFacts,
};
use agentdock_core::{
    ApprovalId, ApprovalReturnState, ApprovalSource, ApprovalState, CheckOrigin, CheckState,
    LaunchMethod, OperationKind, OperationState, ResumePhase, SessionState, TaskState,
};
use rusqlite::{OptionalExtension, Transaction};

use super::{wire, Reject};

type R<T> = std::result::Result<T, Reject>;

fn parse_opt<T>(v: Option<String>, f: impl FnOnce(&str) -> R<T>) -> R<Option<T>> {
    v.map(|s| f(&s)).transpose()
}

/// The columns of a task row that transitions read and update.
#[derive(Debug, Clone)]
pub(super) struct TaskCore {
    pub state: TaskState,
    pub resume_phase: Option<ResumePhase>,
    pub interruption: Option<Interruption>,
    pub awaiting: Option<(ApprovalId, ApprovalReturnState)>,
    pub entered_verifying_seq: Option<i64>,
    pub entered_ci_seq: Option<i64>,
    pub pr_round_start_seq: Option<i64>,
}

type TaskCols = (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    (Option<i64>, Option<i64>, Option<i64>),
);

pub(super) fn load_task(tx: &Transaction<'_>, task: &str) -> R<TaskCore> {
    let cols: Option<TaskCols> = tx
        .query_row(
            "SELECT state, resume_phase, interruption_json, awaiting_approval_id, \
             awaiting_return_state, entered_verifying_seq, \
             entered_ci_seq, pr_round_start_seq FROM tasks WHERE task_id = ?1",
            [task],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    (r.get(5)?, r.get(6)?, r.get(7)?),
                ))
            },
        )
        .optional()?;
    let (state, resume, intr, aid, rs, (ver, ci, round)) =
        cols.ok_or_else(|| Reject(format!("unknown task {task}")))?;
    let aid = parse_opt(aid, |s| Ok(ApprovalId::parse(s)?))?;
    let rs = parse_opt(rs, |s| Ok(wire::<ApprovalReturnState>(s)?))?;
    Ok(TaskCore {
        state: wire(&state)?,
        resume_phase: parse_opt(resume, |s| Ok(wire(s)?))?,
        interruption: parse_opt(intr, |s| Ok(serde_json::from_str(s)?))?,
        awaiting: aid.zip(rs),
        entered_verifying_seq: ver,
        entered_ci_seq: ci,
        pr_round_start_seq: round,
    })
}

fn add_check(c: &mut ChecksSincePhase, state: CheckState) {
    c.all_passed = (c.started == 0 || c.all_passed) && state == CheckState::Passed;
    c.started += 1;
}

/// state-machines.md "Conditions", computed over this task's rows.
pub(super) fn task_facts(tx: &Transaction<'_>, task: &str, core: &TaskCore) -> R<TaskFacts> {
    let mut f = TaskFacts {
        recorded_resume_phase: core.resume_phase,
        current_interruption: core.interruption.as_ref().map(InterruptionFacts::from),
        awaiting: core.awaiting.clone(),
        ..TaskFacts::default()
    };

    let mut stmt = tx.prepare(
        "SELECT approval_id, state, source, return_state, consumed FROM approvals \
         WHERE task_id = ?1 ORDER BY requested_seq",
    )?;
    let mut rows = stmt.query([task])?;
    while let Some(r) = rows.next()? {
        let id = ApprovalId::parse(&r.get::<_, String>(0)?)?;
        let state: ApprovalState = wire(&r.get::<_, String>(1)?)?;
        let source: ApprovalSource = wire(&r.get::<_, String>(2)?)?;
        let rs = parse_opt(r.get(3)?, |s| Ok(wire::<ApprovalReturnState>(s)?))?;
        let consumed: bool = r.get(4)?;
        if state == ApprovalState::Approved && source == ApprovalSource::HostPolicy && !consumed {
            f.unused_grants += 1;
        }
        if state != ApprovalState::Pending {
            f.approval_resolved.push(id);
            continue;
        }
        if let Some(rs) = rs {
            f.blocking_requested = Some((id.clone(), rs));
        }
        f.approval_pending.push(id);
    }

    // `pr_published_this_round`: a push recorded in this round and a PR (a `pr_create` of any
    // round, or a `pr_update` of this round), both succeeded or reconciled applied.
    let round = core.pr_round_start_seq;
    let in_round = |recorded: Option<i64>| round.is_some_and(|r| recorded.is_some_and(|s| s > r));
    let (mut pushed, mut pr_exists) = (false, false);
    let mut stmt =
        tx.prepare("SELECT kind, state, recorded_seq FROM operations WHERE task_id = ?1")?;
    let mut rows = stmt.query([task])?;
    while let Some(r) = rows.next()? {
        let kind: OperationKind = wire(&r.get::<_, String>(0)?)?;
        let state: OperationState = wire(&r.get::<_, String>(1)?)?;
        let recorded: Option<i64> = r.get(2)?;
        match state {
            OperationState::Recorded | OperationState::Started => f.ops_recorded_or_started += 1,
            OperationState::OutcomeUnknown => f.ops_outcome_unknown += 1,
            _ => {}
        }
        if !matches!(
            state,
            OperationState::Succeeded | OperationState::ReconciledApplied
        ) {
            continue;
        }
        match kind {
            OperationKind::GitPush => pushed |= in_round(recorded),
            OperationKind::PrCreate => pr_exists = true,
            OperationKind::PrUpdate => pr_exists |= in_round(recorded),
            OperationKind::PrMerge => f.merge_applied = true,
            _ => {}
        }
    }
    f.pr_published_this_round = round.is_some() && pushed && pr_exists;

    // `local_checks_passed` reads only the latest run of each check name since the phase began
    // (state-machines.md, owner decision 2026-12-11); `ci_checks_passed` reads every run.
    let mut latest_local: HashMap<String, (i64, CheckState)> = HashMap::new();
    let mut stmt =
        tx.prepare("SELECT origin, state, started_seq, name FROM checks WHERE task_id = ?1")?;
    let mut rows = stmt.query([task])?;
    while let Some(r) = rows.next()? {
        let origin: CheckOrigin = wire(&r.get::<_, String>(0)?)?;
        let state: CheckState = wire(&r.get::<_, String>(1)?)?;
        let started: i64 = r.get(2)?;
        match origin {
            CheckOrigin::Local if started > core.entered_verifying_seq.unwrap_or(0) => {
                let run = latest_local.entry(r.get(3)?).or_insert((started, state));
                if started > run.0 {
                    *run = (started, state);
                }
            }
            CheckOrigin::Ci if started > core.entered_ci_seq.unwrap_or(0) => {
                add_check(&mut f.ci_checks, state);
            }
            CheckOrigin::Local | CheckOrigin::Ci => {}
        }
    }
    for (_, state) in latest_local.into_values() {
        add_check(&mut f.local_checks, state);
    }
    Ok(f)
}

/// The columns of a session row that transitions read and update.
#[derive(Debug, Clone)]
pub(super) struct SessionCore {
    pub state: SessionState,
    pub launch_method: LaunchMethod,
    pub launch_seq: i64,
    pub snapshot: Option<CapabilitySnapshot>,
    pub snapshot_seq: Option<i64>,
    pub external_session_id: Option<String>,
}

type SessionCols = (
    String,
    String,
    i64,
    Option<String>,
    Option<i64>,
    Option<String>,
);

pub(super) fn load_session(tx: &Transaction<'_>, session: &str) -> R<SessionCore> {
    let cols: Option<SessionCols> = tx
        .query_row(
            "SELECT state, launch_method, launch_seq, capability_snapshot_json, \
             snapshot_seq, external_session_id FROM sessions WHERE session_id = ?1",
            [session],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?;
    let (state, method, launch_seq, snapshot, snapshot_seq, external) =
        cols.ok_or_else(|| Reject(format!("unknown session {session}")))?;
    Ok(SessionCore {
        state: wire(&state)?,
        launch_method: wire(&method)?,
        launch_seq,
        snapshot: parse_opt(snapshot, |s| Ok(serde_json::from_str(s)?))?,
        snapshot_seq,
        external_session_id: external,
    })
}

pub(super) fn session_facts(
    tx: &Transaction<'_>,
    session: &str,
    core: &SessionCore,
) -> R<SessionFacts> {
    let latest = core
        .snapshot
        .as_ref()
        .map(|s| LaunchCapabilities::from(&s.features));
    // A snapshot recorded after the launch (or reattach) event belongs to this launch.
    let this_launch = core.snapshot_seq.is_some_and(|s| s > core.launch_seq);
    let mut f = SessionFacts {
        launch_method: Some(core.launch_method),
        snapshot_for_this_launch: latest.filter(|_| this_launch),
        latest_snapshot: latest,
        external_session_id_known: core.external_session_id.is_some(),
        ..SessionFacts::default()
    };
    let mut stmt = tx.prepare(
        "SELECT approval_id, state FROM approvals WHERE session_id = ?1 ORDER BY requested_seq",
    )?;
    let mut rows = stmt.query([session])?;
    while let Some(r) = rows.next()? {
        let id = ApprovalId::parse(&r.get::<_, String>(0)?)?;
        if wire::<ApprovalState>(&r.get::<_, String>(1)?)? == ApprovalState::Pending {
            f.pending_approvals_of_session.push(id);
        } else {
            f.approval_resolved.push(id);
        }
    }
    Ok(f)
}
