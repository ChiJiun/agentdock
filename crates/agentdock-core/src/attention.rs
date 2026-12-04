//! Attention items derived from task and session facts (`docs/contracts/attention.md`).
//!
//! Attention items are derived, never stored: [`derive_attention`] is a pure, deterministic function of
//! [`AttentionInput`]. It ports `Replay.attention` of `docs/contracts/validate_fixtures.py` rule by rule
//! (same order of checks); the Python is the reference for edge cases the prose does not spell out.
//!
//! `AttentionKind` and `AttentionReason` are defined here (the schema enums were deferred by P2-1/P2-2 and
//! nothing else in the crate defines them). The packet's `StopReason` is the merged `AcpStopReason`.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::enums::{
    InterruptionReason, OperationState, SessionOutcome, SessionRole, SessionState, TaskState,
};
use crate::ids::{ApprovalId, OperationId, SessionId, TaskId};
use crate::payload::common::{AcpStopReason, Interruption};

/// The three inbox sections, in display order (`needs_reply` first).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionKind {
    NeedsReply,
    NeedsReview,
    Background,
}

/// Why an item is listed (schema `AttentionReason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionReason {
    ApprovalPending,
    AgentTurnEnded,
    OutputLimited,
    SessionUnavailable,
    PhaseDecisionPending,
    ReconcileNeeded,
    InterruptionNeedsDecision,
    FailureNeedsDecision,
    ChildResultUnviewed,
    TaskOutcomeUnviewed,
    AgentWorking,
    WorkflowStep,
    Queued,
    Paused,
    WaitingForReset,
    SafetyStop,
}

impl AttentionKind {
    pub const ALL: &'static [AttentionKind] = &[
        AttentionKind::NeedsReply,
        AttentionKind::NeedsReview,
        AttentionKind::Background,
    ];
}

impl AttentionReason {
    pub const ALL: &'static [AttentionReason] = &[
        AttentionReason::ApprovalPending,
        AttentionReason::AgentTurnEnded,
        AttentionReason::OutputLimited,
        AttentionReason::SessionUnavailable,
        AttentionReason::PhaseDecisionPending,
        AttentionReason::ReconcileNeeded,
        AttentionReason::InterruptionNeedsDecision,
        AttentionReason::FailureNeedsDecision,
        AttentionReason::ChildResultUnviewed,
        AttentionReason::TaskOutcomeUnviewed,
        AttentionReason::AgentWorking,
        AttentionReason::WorkflowStep,
        AttentionReason::Queued,
        AttentionReason::Paused,
        AttentionReason::WaitingForReset,
        AttentionReason::SafetyStop,
    ];
}

/// Session states in which the agent process/session still exists.
pub const LIVE_SESSION: &[SessionState] = &[
    SessionState::Starting,
    SessionState::Idle,
    SessionState::Active,
    SessionState::AwaitingPermission,
    SessionState::Suspended,
];
/// Task states in which the task is being worked on.
pub const IN_FLIGHT_TASK: &[TaskState] = &[
    TaskState::Preparing,
    TaskState::Running,
    TaskState::AwaitingApproval,
    TaskState::Verifying,
    TaskState::Review,
    TaskState::Pr,
    TaskState::Ci,
];
/// Roles whose finished turn is "the agent waits for you".
pub const REPLY_ROLES: &[SessionRole] = &[
    SessionRole::Primary,
    SessionRole::Implementation,
    SessionRole::Repair,
];
/// Stop reasons that need a reply for any role.
pub const ATTENTION_STOPS: &[AcpStopReason] = &[
    AcpStopReason::Refusal,
    AcpStopReason::MaxTokens,
    AcpStopReason::MaxTurnRequests,
];
/// Finished-child outcomes that are listed as a result to review.
const REVIEW_SESSION_OUTCOMES: &[SessionOutcome] = &[
    SessionOutcome::Succeeded,
    SessionOutcome::Failed,
    SessionOutcome::Cancelled,
];

/// `LastStop::OutputLimited` = the turn ended with stop reason `cancelled` and that turn was the one named by
/// `session.output_limited{action: turn_cancelled}` (validate_fixtures.py lines 718-720).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LastStop {
    Reason(AcpStopReason),
    OutputLimited,
}

#[derive(Debug, Clone)]
pub struct TaskFact {
    pub id: TaskId,
    pub state: TaskState,
    pub interruption: Option<Interruption>,
    /// Seq of the event that put the task in its current state.
    pub entered_seq: u64,
    /// Seq of the latest `task.outcome_acknowledged` (0 = never).
    pub ack_seq: u64,
    pub last_seq: u64,
}

#[derive(Debug, Clone)]
pub struct SessionFact {
    pub id: SessionId,
    pub task_id: TaskId,
    pub state: SessionState,
    pub role: SessionRole,
    pub parent: Option<SessionId>,
    pub archived: bool,
    /// `None` after the session goes `active`/`awaiting_permission`.
    pub last_stop: Option<LastStop>,
    pub outcome: Option<SessionOutcome>,
    pub closed_seq: u64,
    pub ack_seq: u64,
    pub last_seq: u64,
}

#[derive(Debug, Clone)]
pub struct ApprovalFact {
    pub id: ApprovalId,
    pub task_id: TaskId,
    pub session_id: Option<SessionId>,
    pub pending: bool,
    pub seq: u64,
}

#[derive(Debug, Clone)]
pub struct OperationFact {
    pub id: OperationId,
    pub task_id: TaskId,
    pub state: OperationState,
    pub seq: u64,
}

#[derive(Debug, Clone)]
pub struct CheckFact {
    pub task_id: TaskId,
    pub running: bool,
}

#[derive(Debug, Clone, Default)]
pub struct AttentionInput {
    pub tasks: Vec<TaskFact>,
    pub sessions: Vec<SessionFact>,
    pub approvals: Vec<ApprovalFact>,
    pub operations: Vec<OperationFact>,
    pub checks: Vec<CheckFact>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AttentionItem {
    pub kind: AttentionKind,
    pub reason: AttentionReason,
    pub task_id: TaskId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct InboxCounts {
    pub needs_reply: u32,
    pub needs_review: u32,
    pub background: u32,
}

impl InboxCounts {
    /// Badge count: reply + review. Background never counts (`99+` is the UI's job).
    pub fn badge(&self) -> u32 {
        self.needs_reply.saturating_add(self.needs_review)
    }
}

/// Derives the inbox from facts. `filter_archived = true` for the UI (UX rule 2); the fixture conformance test
/// uses `true` as well because `expected.json` is filtered.
///
/// Order: `needs_reply`, `needs_review`, `background`; inside a kind by the referenced entity's last event seq,
/// newest first; ties by `(task_id, session_id, ref_id)`.
pub fn derive_attention(input: &AttentionInput, filter_archived: bool) -> Vec<AttentionItem> {
    use AttentionKind::{Background, NeedsReply, NeedsReview};
    use AttentionReason as R;

    // Item -> seq of the entity it names (task, approval, operation or session). Duplicates collapse.
    let mut items: HashMap<AttentionItem, u64> = HashMap::new();
    let mut add = |kind: AttentionKind,
                   reason: AttentionReason,
                   task: &TaskId,
                   session: Option<&SessionId>,
                   r: Option<&str>,
                   seq: u64| {
        let item = AttentionItem {
            kind,
            reason,
            task_id: task.clone(),
            session_id: session.cloned(),
            ref_id: r.map(str::to_owned),
        };
        let slot = items.entry(item).or_insert(seq);
        *slot = (*slot).max(seq);
    };

    let pending_tasks: HashSet<&TaskId> = input
        .approvals
        .iter()
        .filter(|a| a.pending)
        .map(|a| &a.task_id)
        .collect();

    for t in &input.tasks {
        let tid = &t.id;
        let unviewed = t.ack_seq < t.entered_seq;
        let sessions = || input.sessions.iter().filter(move |s| &s.task_id == tid);
        match t.state {
            TaskState::Queued => add(Background, R::Queued, tid, None, None, t.last_seq),
            TaskState::Preparing => add(Background, R::WorkflowStep, tid, None, None, t.last_seq),
            TaskState::Verifying | TaskState::Review | TaskState::Pr | TaskState::Ci => {
                let progressing = sessions()
                    .any(|s| matches!(s.state, SessionState::Starting | SessionState::Active))
                    || input.checks.iter().any(|c| &c.task_id == tid && c.running)
                    || input
                        .operations
                        .iter()
                        .any(|o| &o.task_id == tid && o.state == OperationState::Started);
                if progressing {
                    add(Background, R::WorkflowStep, tid, None, None, t.last_seq);
                } else if !pending_tasks.contains(tid) {
                    add(
                        NeedsReply,
                        R::PhaseDecisionPending,
                        tid,
                        None,
                        None,
                        t.last_seq,
                    );
                }
            }
            TaskState::Running => {
                let reply_session = |s: &&SessionFact| REPLY_ROLES.contains(&s.role);
                if !sessions()
                    .filter(reply_session)
                    .any(|s| LIVE_SESSION.contains(&s.state))
                {
                    add(
                        NeedsReply,
                        R::SessionUnavailable,
                        tid,
                        None,
                        None,
                        t.last_seq,
                    );
                } else if sessions().filter(reply_session).any(|s| {
                    // A live agent that is neither working nor asking: starting, suspended, no turn yet, or its
                    // last turn was cancelled by the user (UX rule 5: running in background).
                    matches!(s.state, SessionState::Starting | SessionState::Suspended)
                        || (s.state == SessionState::Idle
                            && matches!(
                                s.last_stop,
                                None | Some(LastStop::Reason(AcpStopReason::Cancelled))
                            ))
                }) {
                    add(Background, R::WorkflowStep, tid, None, None, t.last_seq);
                }
            }
            TaskState::Interrupted => {
                let intr = t.interruption.as_ref();
                if intr.is_some_and(|i| i.reason == InterruptionReason::UserPaused) {
                    add(Background, R::Paused, tid, None, None, t.last_seq);
                } else if intr.is_some_and(|i| i.auto_resume_armed) {
                    add(Background, R::WaitingForReset, tid, None, None, t.last_seq);
                } else if intr.is_some_and(|i| {
                    matches!(
                        i.reason,
                        InterruptionReason::DenialLimitReached
                            | InterruptionReason::WorkspaceTrustRequired
                    )
                }) {
                    // A safety stop waits for the user; viewing it does not clear it.
                    add(NeedsReply, R::SafetyStop, tid, None, None, t.last_seq);
                } else if unviewed {
                    add(
                        NeedsReview,
                        R::InterruptionNeedsDecision,
                        tid,
                        None,
                        None,
                        t.last_seq,
                    );
                }
            }
            TaskState::Failed if unviewed => add(
                NeedsReview,
                R::FailureNeedsDecision,
                tid,
                None,
                None,
                t.last_seq,
            ),
            TaskState::Completed | TaskState::Cancelled if unviewed => add(
                NeedsReview,
                R::TaskOutcomeUnviewed,
                tid,
                None,
                None,
                t.last_seq,
            ),
            // `awaiting_approval` is covered by its approval item; viewed terminal states list nothing.
            _ => {}
        }
    }

    for a in input.approvals.iter().filter(|a| a.pending) {
        add(
            NeedsReply,
            R::ApprovalPending,
            &a.task_id,
            a.session_id.as_ref(),
            Some(a.id.as_str()),
            a.seq,
        );
    }
    for op in input
        .operations
        .iter()
        .filter(|o| o.state == OperationState::OutcomeUnknown)
    {
        add(
            NeedsReply,
            R::ReconcileNeeded,
            &op.task_id,
            None,
            Some(op.id.as_str()),
            op.seq,
        );
    }

    let task_state: HashMap<&TaskId, TaskState> =
        input.tasks.iter().map(|t| (&t.id, t.state)).collect();
    for s in &input.sessions {
        // A session whose task is unknown is not in flight (the Python would raise a KeyError).
        let tstate = task_state.get(&s.task_id).copied();
        let in_flight = tstate.is_some_and(|st| IN_FLIGHT_TASK.contains(&st));
        let (tid, sid) = (&s.task_id, Some(&s.id));
        if s.state == SessionState::Active {
            add(Background, R::AgentWorking, tid, sid, None, s.last_seq);
        }
        if s.state == SessionState::Idle && in_flight {
            match s.last_stop {
                Some(LastStop::OutputLimited) => {
                    add(NeedsReply, R::OutputLimited, tid, sid, None, s.last_seq)
                }
                Some(LastStop::Reason(r))
                    if ATTENTION_STOPS.contains(&r)
                        || (r == AcpStopReason::EndTurn
                            && tstate == Some(TaskState::Running)
                            && REPLY_ROLES.contains(&s.role)) =>
                {
                    add(NeedsReply, R::AgentTurnEnded, tid, sid, None, s.last_seq)
                }
                _ => {}
            }
        }
        if s.parent.is_some()
            && matches!(s.state, SessionState::Closed | SessionState::Failed)
            && s.outcome
                .is_some_and(|o| REVIEW_SESSION_OUTCOMES.contains(&o))
            && s.ack_seq <= s.closed_seq
        {
            add(
                NeedsReview,
                R::ChildResultUnviewed,
                tid,
                sid,
                None,
                s.last_seq,
            );
        }
    }

    let mut out: Vec<(AttentionItem, u64)> = items.into_iter().collect();
    if filter_archived {
        // UX rule 2: archived -> not listed. needs_reply is never hidden (rule 1 wins).
        let archived: HashMap<&SessionId, bool> =
            input.sessions.iter().map(|s| (&s.id, s.archived)).collect();
        let hidden = |item: &AttentionItem| -> bool {
            if item.kind == NeedsReply {
                return false;
            }
            if let Some(sid) = &item.session_id {
                return archived.get(sid).copied().unwrap_or(false);
            }
            let mut mains = input
                .sessions
                .iter()
                .filter(|s| s.task_id == item.task_id && s.parent.is_none())
                .peekable();
            mains.peek().is_some() && mains.all(|s| s.archived)
        };
        out.retain(|(item, _)| !hidden(item));
    }
    out.sort_by(|(a, sa), (b, sb)| {
        (
            a.kind,
            Reverse(*sa),
            &a.task_id,
            &a.session_id,
            &a.ref_id,
            a.reason,
        )
            .cmp(&(
                b.kind,
                Reverse(*sb),
                &b.task_id,
                &b.session_id,
                &b.ref_id,
                b.reason,
            ))
    });
    out.into_iter().map(|(item, _)| item).collect()
}

/// Section counts of an item list.
pub fn counts(items: &[AttentionItem]) -> InboxCounts {
    let mut c = InboxCounts::default();
    for item in items {
        let slot = match item.kind {
            AttentionKind::NeedsReply => &mut c.needs_reply,
            AttentionKind::NeedsReview => &mut c.needs_review,
            AttentionKind::Background => &mut c.background,
        };
        *slot = slot.saturating_add(1);
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enums::ResumePhase;
    use proptest::prelude::*;
    use AttentionKind::{Background, NeedsReply, NeedsReview};
    use AttentionReason as R;

    fn tid(n: u8) -> TaskId {
        TaskId::parse(&format!("tsk_{n:0>26}")).unwrap()
    }
    fn sid(n: u8) -> SessionId {
        SessionId::parse(&format!("ses_{n:0>26}")).unwrap()
    }
    fn aid(n: u8) -> ApprovalId {
        ApprovalId::parse(&format!("apr_{n:0>26}")).unwrap()
    }
    fn oid(n: u8) -> OperationId {
        OperationId::parse(&format!("op_{n:0>26}")).unwrap()
    }

    fn task(n: u8, state: TaskState) -> TaskFact {
        TaskFact {
            id: tid(n),
            state,
            interruption: None,
            entered_seq: 10,
            ack_seq: 0,
            last_seq: 10,
        }
    }
    fn session(n: u8, task: u8, state: SessionState, role: SessionRole) -> SessionFact {
        SessionFact {
            id: sid(n),
            task_id: tid(task),
            state,
            role,
            parent: None,
            archived: false,
            last_stop: None,
            outcome: None,
            closed_seq: 0,
            ack_seq: 0,
            last_seq: 20,
        }
    }
    fn primary(n: u8, task: u8, state: SessionState) -> SessionFact {
        session(n, task, state, SessionRole::Primary)
    }
    fn idle_stop(n: u8, task: u8, role: SessionRole, stop: LastStop) -> SessionFact {
        let mut s = session(n, task, SessionState::Idle, role);
        s.last_stop = Some(stop);
        s
    }
    fn approval(n: u8, task: u8, session: Option<u8>, seq: u64) -> ApprovalFact {
        ApprovalFact {
            id: aid(n),
            task_id: tid(task),
            session_id: session.map(sid),
            pending: true,
            seq,
        }
    }
    fn interruption(reason: InterruptionReason, armed: bool) -> Interruption {
        Interruption {
            reason,
            phase: ResumePhase::Running,
            detail: None,
            retry_hint: None,
            auto_resume_armed: armed,
            summary_id: None,
            open_operation_ids: None,
        }
    }
    fn input(
        tasks: Vec<TaskFact>,
        sessions: Vec<SessionFact>,
        approvals: Vec<ApprovalFact>,
    ) -> AttentionInput {
        AttentionInput {
            tasks,
            sessions,
            approvals,
            ..Default::default()
        }
    }
    /// `(kind, reason)` pairs of the derived list, in order.
    fn kr(i: &AttentionInput) -> Vec<(AttentionKind, AttentionReason)> {
        derive_attention(i, true)
            .into_iter()
            .map(|x| (x.kind, x.reason))
            .collect()
    }
    fn end_turn() -> LastStop {
        LastStop::Reason(AcpStopReason::EndTurn)
    }

    #[test]
    fn queued_and_preparing_are_background() {
        let i = input(vec![task(1, TaskState::Queued)], vec![], vec![]);
        assert_eq!(kr(&i), [(Background, R::Queued)]);
        let i = input(vec![task(1, TaskState::Preparing)], vec![], vec![]);
        assert_eq!(kr(&i), [(Background, R::WorkflowStep)]);
    }

    #[test]
    fn phase_waiting_without_progress_needs_reply() {
        let i = input(vec![task(1, TaskState::Review)], vec![], vec![]);
        assert_eq!(kr(&i), [(NeedsReply, R::PhaseDecisionPending)]);
    }

    #[test]
    fn phase_with_running_check_is_background() {
        let mut i = input(vec![task(1, TaskState::Verifying)], vec![], vec![]);
        i.checks.push(CheckFact {
            task_id: tid(1),
            running: true,
        });
        assert_eq!(kr(&i), [(Background, R::WorkflowStep)]);
        // A started operation counts as progress too.
        let mut i = input(vec![task(1, TaskState::Pr)], vec![], vec![]);
        i.operations.push(OperationFact {
            id: oid(1),
            task_id: tid(1),
            state: OperationState::Started,
            seq: 5,
        });
        assert_eq!(kr(&i), [(Background, R::WorkflowStep)]);
    }

    #[test]
    fn phase_with_pending_approval_has_no_phase_item() {
        let i = input(
            vec![task(1, TaskState::Review)],
            vec![],
            vec![approval(1, 1, None, 30)],
        );
        assert_eq!(kr(&i), [(NeedsReply, R::ApprovalPending)]);
        let items = derive_attention(&i, true);
        assert_eq!(items[0].ref_id.as_deref(), Some(aid(1).as_str()));
    }

    #[test]
    fn running_without_live_reply_session() {
        let i = input(
            vec![task(1, TaskState::Running)],
            vec![session(1, 1, SessionState::Idle, SessionRole::Review)],
            vec![],
        );
        assert_eq!(kr(&i), [(NeedsReply, R::SessionUnavailable)]);
        let i = input(
            vec![task(1, TaskState::Running)],
            vec![primary(1, 1, SessionState::Disconnected)],
            vec![],
        );
        assert_eq!(kr(&i), [(NeedsReply, R::SessionUnavailable)]);
    }

    #[test]
    fn end_turn_primary_needs_reply() {
        let i = input(
            vec![task(1, TaskState::Running)],
            vec![idle_stop(1, 1, SessionRole::Primary, end_turn())],
            vec![],
        );
        assert_eq!(kr(&i), [(NeedsReply, R::AgentTurnEnded)]);
        // A review-role child's end_turn is not a reply request.
        let i = input(
            vec![task(1, TaskState::Running)],
            vec![
                primary(1, 1, SessionState::Active),
                idle_stop(2, 1, SessionRole::Review, end_turn()),
            ],
            vec![],
        );
        assert_eq!(kr(&i), [(Background, R::AgentWorking)]);
    }

    #[test]
    fn user_cancelled_turn_is_background() {
        let i = input(
            vec![task(1, TaskState::Running)],
            vec![idle_stop(
                1,
                1,
                SessionRole::Primary,
                LastStop::Reason(AcpStopReason::Cancelled),
            )],
            vec![],
        );
        assert_eq!(kr(&i), [(Background, R::WorkflowStep)]);
    }

    #[test]
    fn output_limited_needs_reply() {
        let i = input(
            vec![task(1, TaskState::Running)],
            vec![idle_stop(
                1,
                1,
                SessionRole::Primary,
                LastStop::OutputLimited,
            )],
            vec![],
        );
        assert_eq!(kr(&i), [(NeedsReply, R::OutputLimited)]);
    }

    #[test]
    fn refusal_in_review_child_needs_reply() {
        let mut child = idle_stop(
            2,
            1,
            SessionRole::Review,
            LastStop::Reason(AcpStopReason::Refusal),
        );
        child.parent = Some(sid(1));
        let i = input(
            vec![task(1, TaskState::Review)],
            vec![primary(1, 1, SessionState::Idle), child],
            vec![],
        );
        let items = derive_attention(&i, true);
        assert!(items.iter().any(|x| x.kind == NeedsReply
            && x.reason == R::AgentTurnEnded
            && x.session_id == Some(sid(2))));
    }

    #[test]
    fn interrupted_variants() {
        let mut t = task(1, TaskState::Interrupted);
        t.interruption = Some(interruption(InterruptionReason::UserPaused, false));
        assert_eq!(
            kr(&input(vec![t], vec![], vec![])),
            [(Background, R::Paused)]
        );

        let mut t = task(1, TaskState::Interrupted);
        t.interruption = Some(interruption(InterruptionReason::QuotaExhausted, true));
        assert_eq!(
            kr(&input(vec![t], vec![], vec![])),
            [(Background, R::WaitingForReset)]
        );

        let mut t = task(1, TaskState::Interrupted);
        t.interruption = Some(interruption(InterruptionReason::ProcessCrashed, false));
        assert_eq!(
            kr(&input(vec![t.clone()], vec![], vec![])),
            [(NeedsReview, R::InterruptionNeedsDecision)]
        );
        t.ack_seq = t.entered_seq;
        assert!(kr(&input(vec![t], vec![], vec![])).is_empty());
    }

    #[test]
    fn safety_stops_need_a_reply_until_the_task_leaves_interrupted() {
        for reason in [
            InterruptionReason::DenialLimitReached,
            InterruptionReason::WorkspaceTrustRequired,
        ] {
            let mut t = task(1, TaskState::Interrupted);
            t.interruption = Some(interruption(reason, false));
            assert_eq!(
                kr(&input(vec![t.clone()], vec![], vec![])),
                [(NeedsReply, R::SafetyStop)]
            );
            // Viewing it does not clear it: only leaving `interrupted` does.
            t.ack_seq = t.entered_seq;
            assert_eq!(
                kr(&input(vec![t], vec![], vec![])),
                [(NeedsReply, R::SafetyStop)]
            );
        }
    }

    #[test]
    fn terminal_unviewed_and_viewed() {
        let i = input(vec![task(1, TaskState::Failed)], vec![], vec![]);
        assert_eq!(kr(&i), [(NeedsReview, R::FailureNeedsDecision)]);
        for st in [TaskState::Completed, TaskState::Cancelled] {
            let i = input(vec![task(1, st)], vec![], vec![]);
            assert_eq!(kr(&i), [(NeedsReview, R::TaskOutcomeUnviewed)]);
        }
        for st in [
            TaskState::Failed,
            TaskState::Completed,
            TaskState::Cancelled,
        ] {
            let mut t = task(1, st);
            t.ack_seq = t.entered_seq;
            assert!(kr(&input(vec![t], vec![], vec![])).is_empty());
        }
    }

    #[test]
    fn ack_before_reentering_does_not_count() {
        let mut t = task(1, TaskState::Completed);
        t.entered_seq = 50;
        t.ack_seq = 40;
        assert_eq!(
            kr(&input(vec![t], vec![], vec![])),
            [(NeedsReview, R::TaskOutcomeUnviewed)]
        );
    }

    #[test]
    fn outcome_unknown_after_task_ended() {
        let mut t = task(1, TaskState::Completed);
        t.ack_seq = t.entered_seq;
        let mut i = input(vec![t], vec![], vec![]);
        i.operations.push(OperationFact {
            id: oid(7),
            task_id: tid(1),
            state: OperationState::OutcomeUnknown,
            seq: 60,
        });
        let items = derive_attention(&i, true);
        assert_eq!(items.len(), 1);
        assert_eq!(
            (items[0].kind, items[0].reason),
            (NeedsReply, R::ReconcileNeeded)
        );
        assert_eq!(items[0].ref_id.as_deref(), Some(oid(7).as_str()));
    }

    #[test]
    fn child_result_unviewed() {
        let t = task(1, TaskState::Running);
        let mut child = session(2, 1, SessionState::Closed, SessionRole::Subtask);
        child.parent = Some(sid(1));
        child.outcome = Some(SessionOutcome::Succeeded);
        child.closed_seq = 30;
        child.ack_seq = 30;
        let main = primary(1, 1, SessionState::Active);
        let i = input(vec![t.clone()], vec![main.clone(), child.clone()], vec![]);
        assert!(kr(&i).contains(&(NeedsReview, R::ChildResultUnviewed)));
        child.ack_seq = 31;
        let i = input(vec![t], vec![main, child], vec![]);
        assert!(!kr(&i).contains(&(NeedsReview, R::ChildResultUnviewed)));
    }

    #[test]
    fn archived_hides_review_and_background_not_reply() {
        let mut s = primary(1, 1, SessionState::Active);
        s.archived = true;
        let i = input(
            vec![task(1, TaskState::Running)],
            vec![s],
            vec![approval(1, 1, Some(1), 40)],
        );
        assert_eq!(kr(&i), [(NeedsReply, R::ApprovalPending)]);
        // Unfiltered keeps the background item.
        assert!(derive_attention(&i, false)
            .iter()
            .any(|x| x.reason == R::AgentWorking));
    }

    #[test]
    fn task_items_hidden_only_when_all_main_sessions_archived() {
        let mut a = primary(1, 1, SessionState::Idle);
        a.archived = true;
        let b = primary(2, 1, SessionState::Idle);
        let t = task(1, TaskState::Completed);
        let i = input(vec![t.clone()], vec![a.clone(), b.clone()], vec![]);
        assert_eq!(kr(&i), [(NeedsReview, R::TaskOutcomeUnviewed)]);
        let mut b2 = b;
        b2.archived = true;
        let i = input(vec![t], vec![a, b2], vec![]);
        assert!(kr(&i).is_empty());
    }

    #[test]
    fn sort_order() {
        let mut t_done = task(1, TaskState::Completed);
        t_done.last_seq = 100;
        let mut t_fail = task(2, TaskState::Failed);
        t_fail.last_seq = 200;
        let mut t_run = task(3, TaskState::Running);
        t_run.last_seq = 150;
        let mut t_queued = task(4, TaskState::Queued);
        t_queued.last_seq = 300;
        let mut s = primary(1, 3, SessionState::Active);
        s.last_seq = 10;
        let i = input(
            vec![t_done, t_fail, t_run, t_queued],
            vec![s],
            vec![approval(1, 3, Some(1), 90), approval(2, 3, Some(1), 95)],
        );
        let order: Vec<_> = derive_attention(&i, true)
            .into_iter()
            .map(|x| (x.kind, x.reason, x.task_id, x.ref_id))
            .collect();
        assert_eq!(
            order,
            [
                (
                    NeedsReply,
                    R::ApprovalPending,
                    tid(3),
                    Some(aid(2).to_string())
                ),
                (
                    NeedsReply,
                    R::ApprovalPending,
                    tid(3),
                    Some(aid(1).to_string())
                ),
                (NeedsReview, R::FailureNeedsDecision, tid(2), None),
                (NeedsReview, R::TaskOutcomeUnviewed, tid(1), None),
                (Background, R::Queued, tid(4), None),
                (Background, R::AgentWorking, tid(3), None),
            ]
        );
    }

    #[test]
    fn badge_excludes_background() {
        let mk = |kind, n: u8| AttentionItem {
            kind,
            reason: R::Queued,
            task_id: tid(n),
            session_id: None,
            ref_id: None,
        };
        let mut items = vec![mk(NeedsReply, 1), mk(NeedsReview, 2), mk(NeedsReview, 3)];
        items.extend((10..15).map(|n| mk(Background, n)));
        let c = counts(&items);
        assert_eq!(
            c,
            InboxCounts {
                needs_reply: 1,
                needs_review: 2,
                background: 5
            }
        );
        assert_eq!(c.badge(), 3);
    }

    fn scenario() -> AttentionInput {
        let mut t6 = task(6, TaskState::Interrupted);
        t6.interruption = Some(interruption(InterruptionReason::QuotaExhausted, true));
        let mut child = session(5, 1, SessionState::Closed, SessionRole::Subtask);
        child.parent = Some(sid(1));
        child.outcome = Some(SessionOutcome::Failed);
        child.closed_seq = 9;
        let mut archived = primary(7, 4, SessionState::Active);
        archived.archived = true;
        let mut i = input(
            vec![
                task(1, TaskState::Running),
                task(2, TaskState::Review),
                task(3, TaskState::Completed),
                task(4, TaskState::Running),
                task(5, TaskState::Failed),
                t6,
            ],
            vec![
                primary(1, 1, SessionState::Active),
                idle_stop(
                    2,
                    2,
                    SessionRole::Review,
                    LastStop::Reason(AcpStopReason::MaxTokens),
                ),
                idle_stop(3, 3, SessionRole::Primary, LastStop::OutputLimited),
                primary(4, 4, SessionState::Suspended),
                child,
                archived,
            ],
            vec![approval(1, 1, Some(1), 30), approval(2, 2, None, 30)],
        );
        i.operations.push(OperationFact {
            id: oid(1),
            task_id: tid(3),
            state: OperationState::OutcomeUnknown,
            seq: 30,
        });
        i.checks.push(CheckFact {
            task_id: tid(5),
            running: false,
        });
        i
    }

    #[test]
    fn enums_match_the_json_schema() {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/contracts/schema/agentdock.schema.json");
        let schema: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let schema_set = |name: &str| -> std::collections::BTreeSet<String> {
            schema["$defs"][name]["enum"]
                .as_array()
                .unwrap_or_else(|| panic!("schema has no enum {name}"))
                .iter()
                .map(|v| v.as_str().unwrap().to_owned())
                .collect()
        };
        fn names<T: Serialize>(all: &[T]) -> std::collections::BTreeSet<String> {
            let set: std::collections::BTreeSet<String> = all
                .iter()
                .map(|v| {
                    serde_json::to_value(v)
                        .unwrap()
                        .as_str()
                        .unwrap()
                        .to_owned()
                })
                .collect();
            assert_eq!(set.len(), all.len(), "duplicate variant in ALL");
            set
        }
        assert_eq!(names(AttentionKind::ALL), schema_set("AttentionKind"));
        assert_eq!(names(AttentionReason::ALL), schema_set("AttentionReason"));
    }

    proptest! {
        #[test]
        fn deterministic_with_duplicate_facts(
            tasks in Just(scenario().tasks).prop_shuffle(),
            sessions in Just(scenario().sessions).prop_shuffle(),
            approvals in Just(scenario().approvals).prop_shuffle(),
        ) {
            // The same fact delivered twice (task and session rows, approvals) must not make the
            // result depend on which copy comes first.
            let base = scenario();
            fn dup<T: Clone>(mut v: Vec<T>) -> Vec<T> {
                let c = v.clone();
                v.extend(c);
                v
            }
            let a = AttentionInput {
                tasks: dup(tasks),
                sessions: dup(sessions),
                approvals: dup(approvals),
                operations: base.operations.clone(),
                checks: base.checks.clone(),
            };
            let mut b = a.clone();
            b.tasks.reverse();
            b.sessions.reverse();
            b.approvals.reverse();
            prop_assert_eq!(derive_attention(&a, true), derive_attention(&b, true));
        }

        #[test]
        fn deterministic_under_input_order(
            tasks in Just(scenario().tasks).prop_shuffle(),
            sessions in Just(scenario().sessions).prop_shuffle(),
            approvals in Just(scenario().approvals).prop_shuffle(),
            operations in Just(scenario().operations).prop_shuffle(),
            checks in Just(scenario().checks).prop_shuffle(),
        ) {
            let base = derive_attention(&scenario(), true);
            prop_assert!(base.len() > 5);
            let shuffled = AttentionInput { tasks, sessions, approvals, operations, checks };
            prop_assert_eq!(derive_attention(&shuffled, true), base);
        }
    }
}
