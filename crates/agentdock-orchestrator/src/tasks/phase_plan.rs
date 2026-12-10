//! P8-3 phase-exit planning for the P8-4 PR/CI decisions.
//!
//! This skeleton is deliberately pure: it turns P8-4 decisions into checked
//! task transition plans, but it does not append events, stop watchers, or
//! close sessions. `TaskService` (`tasks::phase_exit`) executes a returned plan
//! through the store transaction and P4-3 §5A row H0. Keeping the planner pure makes
//! forbidden transitions, head changes, `NoChecks`, and one-repair-per-head
//! testable before the Tauri/UI layer exists.

use std::collections::BTreeSet;

use agentdock_core::payload::common::Failure;
use agentdock_core::payload::task::TaskStateChangedPayload;
use agentdock_core::transitions::{
    check_task_transition, try_table, TaskFacts, TaskTransitionRequest, TransitionError,
};
use agentdock_core::{ActorKind, TaskState, TaskTrigger, Timestamp};

use super::stop::{stop_reason, RepairStopReason, Round};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CiObservationKind {
    Pending,
    Success,
    Failure { failed: Vec<String> },
    NoChecks,
    HeadChanged { expected: String, found: String },
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlannedExit {
    /// T34: PR evidence is bound to the tested head; enter CI.
    Publish,
    /// T39 only: user acceptance after CI evidence passes.
    Complete,
    /// T36 from `pr` or T42 from `ci`, selected by the current state and code.
    Fail(Failure),
    /// T38: CI failure returns the task to implementation repair.
    Repair { failed: Vec<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhasePlan {
    pub rule_id: String,
    pub from: TaskState,
    pub to: TaskState,
    pub actor: ActorKind,
    pub trigger: TaskTrigger,
    pub payload: TaskStateChangedPayload,
    pub exit: PlannedExit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhaseOutcome {
    Transition(Box<PhasePlan>),
    Stay { reason: StayReason },
    Stopped { expected: String, found: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StayReason {
    PublishBlocked,
    CiPending,
    CiSuccessAwaitingUser,
    NoChecks,
    CiUnavailable,
    AlreadyRepairedForHead,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PhaseError {
    #[error("transition not allowed: {0}")]
    Transition(#[from] TransitionError),
    #[error("transition table unavailable: {0}")]
    Table(String),
    #[error("CI polling stopped after head changed from {expected} to {found}")]
    HeadChanged { expected: String, found: String },
    #[error("no CI checks were reported; completion needs CI evidence")]
    NoChecks,
    #[error("CI is still pending; completion needs a successful CI observation")]
    CiPending,
    #[error("CI failed; completion needs a successful CI observation")]
    CiFailed,
    #[error("CI status is unavailable; completion needs a successful CI observation")]
    CiUnavailable,
}

struct CheckedPlanRequest {
    from: TaskState,
    to: TaskState,
    actor: ActorKind,
    trigger: TaskTrigger,
    exit: PlannedExit,
}

/// Small `PhasePlanner` skeleton for PR/CI phase decisions.
///
/// It owns only the in-memory repair ledger needed by P8-4. Durable facts are
/// still supplied by the caller through [`TaskFacts`], and every returned
/// transition is checked against the contract transition table.
#[derive(Debug, Clone)]
pub struct PhasePlanner {
    max_repair_rounds: u8,
    repair_triggered_for_head: Option<String>,
    repair_history: Vec<Round>,
    stopped_head: Option<(String, String)>,
}

impl PhasePlanner {
    pub fn new(max_repair_rounds: u8) -> Self {
        Self {
            max_repair_rounds: max_repair_rounds.clamp(1, 10),
            repair_triggered_for_head: None,
            repair_history: Vec::new(),
            stopped_head: None,
        }
    }

    pub fn repair_history(&self) -> &[Round] {
        &self.repair_history
    }

    /// Clears the head-change stop so a new round can plan again.
    pub fn begin_round(&mut self) {
        self.stopped_head = None;
    }

    /// Plans T34 when P8-4's publish gate has already passed.
    pub fn plan_pr_published(
        &self,
        state: TaskState,
        publish_ready: bool,
        facts: &TaskFacts,
        now: Timestamp,
    ) -> Result<PhaseOutcome, PhaseError> {
        if !publish_ready {
            return Ok(PhaseOutcome::Stay {
                reason: StayReason::PublishBlocked,
            });
        }
        let plan = self.checked_plan(
            CheckedPlanRequest {
                from: state,
                to: TaskState::Ci,
                actor: ActorKind::Integration,
                trigger: TaskTrigger::PrPublished,
                exit: PlannedExit::Publish,
            },
            facts,
            now,
        )?;
        Ok(PhaseOutcome::Transition(Box::new(plan)))
    }

    /// Plans the task effect of one CI observation.
    ///
    /// `Success` never completes the task by itself; it only makes the later
    /// user acceptance possible. `NoChecks` is negative evidence and also
    /// never completes. `HeadChanged` stops this planner for the old head.
    pub fn plan_ci_observation(
        &mut self,
        state: TaskState,
        expected_head: &str,
        observation: CiObservationKind,
        facts: &TaskFacts,
        now: Timestamp,
    ) -> Result<PhaseOutcome, PhaseError> {
        self.ensure_not_stopped()?;
        if state != TaskState::Ci {
            return Err(self.forbidden(state, TaskState::Running, facts, now));
        }
        match observation {
            CiObservationKind::Pending => Ok(PhaseOutcome::Stay {
                reason: StayReason::CiPending,
            }),
            CiObservationKind::Success => Ok(PhaseOutcome::Stay {
                reason: StayReason::CiSuccessAwaitingUser,
            }),
            CiObservationKind::NoChecks => Ok(PhaseOutcome::Stay {
                reason: StayReason::NoChecks,
            }),
            CiObservationKind::Unavailable => Ok(PhaseOutcome::Stay {
                reason: StayReason::CiUnavailable,
            }),
            CiObservationKind::HeadChanged { expected, found } => {
                self.stopped_head = Some((expected.clone(), found.clone()));
                Ok(PhaseOutcome::Stopped { expected, found })
            }
            CiObservationKind::Failure { failed } => {
                self.plan_ci_failure(state, expected_head, failed, facts, now)
            }
        }
    }

    /// Plans T39 for the user's Accept action.
    ///
    /// Only a `Success` observation may complete: every other kind is
    /// refused here, before the checked transition runs, so a pending,
    /// failed, or unavailable CI can never plan `Complete` even when the
    /// supplied facts claim passing checks.
    pub fn plan_accept_ci(
        &self,
        state: TaskState,
        observation: &CiObservationKind,
        facts: &TaskFacts,
        now: Timestamp,
    ) -> Result<PhasePlan, PhaseError> {
        self.ensure_not_stopped()?;
        match observation {
            CiObservationKind::Success => {}
            CiObservationKind::NoChecks => return Err(PhaseError::NoChecks),
            CiObservationKind::Pending => return Err(PhaseError::CiPending),
            CiObservationKind::Failure { .. } => return Err(PhaseError::CiFailed),
            CiObservationKind::Unavailable => return Err(PhaseError::CiUnavailable),
            CiObservationKind::HeadChanged { expected, found } => {
                return Err(PhaseError::HeadChanged {
                    expected: expected.clone(),
                    found: found.clone(),
                });
            }
        }
        self.phase_exit_plan(state, PlannedExit::Complete, facts, now)
    }

    /// Rolls back the repair ledger entry for `head`.
    ///
    /// The caller invokes this when the repair plan's append is refused, so
    /// the same failure observation can plan the repair again instead of
    /// staying stuck at `AlreadyRepairedForHead`.
    pub fn rollback_repair(&mut self, head: &str) {
        if self.repair_triggered_for_head.as_deref() == Some(head.to_ascii_lowercase().as_str()) {
            self.repair_triggered_for_head = None;
            self.repair_history.pop();
        }
    }

    /// Plans the P8-4 exits that P8-3 `phase_exit` will later execute.
    pub fn phase_exit_plan(
        &self,
        state: TaskState,
        exit: PlannedExit,
        facts: &TaskFacts,
        now: Timestamp,
    ) -> Result<PhasePlan, PhaseError> {
        if matches!(exit, PlannedExit::Complete) {
            self.ensure_not_stopped()?;
        }
        let (to, actor, trigger) = match (&exit, state) {
            (PlannedExit::Complete, TaskState::Ci) => (
                TaskState::Completed,
                ActorKind::User,
                TaskTrigger::CiPassedAccepted,
            ),
            (PlannedExit::Repair { .. }, TaskState::Ci) => (
                TaskState::Running,
                ActorKind::Orchestrator,
                TaskTrigger::CiFailed,
            ),
            (PlannedExit::Fail(failure), TaskState::Pr) if failure.code == "operation_failed" => (
                TaskState::Failed,
                ActorKind::Orchestrator,
                TaskTrigger::OperationFailed,
            ),
            (PlannedExit::Fail(failure), TaskState::Ci) if failure.code == "repair_limit" => (
                TaskState::Failed,
                ActorKind::Orchestrator,
                TaskTrigger::RepairLimitReached,
            ),
            _ => {
                let attempted_to = match exit {
                    PlannedExit::Publish => TaskState::Ci,
                    PlannedExit::Complete => TaskState::Completed,
                    PlannedExit::Repair { .. } => TaskState::Running,
                    PlannedExit::Fail(_) => TaskState::Failed,
                };
                return Err(self.forbidden(state, attempted_to, facts, now));
            }
        };
        self.checked_plan(
            CheckedPlanRequest {
                from: state,
                to,
                actor,
                trigger,
                exit,
            },
            facts,
            now,
        )
    }

    fn plan_ci_failure(
        &mut self,
        state: TaskState,
        expected_head: &str,
        failed: Vec<String>,
        facts: &TaskFacts,
        now: Timestamp,
    ) -> Result<PhaseOutcome, PhaseError> {
        let head = expected_head.to_ascii_lowercase();
        if self.repair_triggered_for_head.as_deref() == Some(head.as_str()) {
            return Ok(PhaseOutcome::Stay {
                reason: StayReason::AlreadyRepairedForHead,
            });
        }
        // Plan against a candidate ledger first: the repair is committed
        // only after checked planning succeeds, so a refused plan leaves
        // the failure retryable instead of consuming the one repair.
        let mut candidate = self.repair_history.clone();
        candidate.push(Round {
            phase: TaskState::Ci,
            failing: failed.iter().cloned().collect::<BTreeSet<_>>(),
        });
        let plan = if let Some(reason) = stop_reason(&candidate, self.max_repair_rounds) {
            let message = match reason {
                RepairStopReason::MaxRounds => "repair round limit reached",
                RepairStopReason::SameFailureTwice => "same CI failure twice",
            };
            self.phase_exit_plan(
                state,
                PlannedExit::Fail(Failure {
                    code: "repair_limit".to_owned(),
                    message: Some(message.to_owned()),
                }),
                facts,
                now,
            )?
        } else {
            self.phase_exit_plan(state, PlannedExit::Repair { failed }, facts, now)?
        };
        self.repair_triggered_for_head = Some(head);
        self.repair_history = candidate;
        Ok(PhaseOutcome::Transition(Box::new(plan)))
    }

    fn ensure_not_stopped(&self) -> Result<(), PhaseError> {
        if let Some((expected, found)) = &self.stopped_head {
            return Err(PhaseError::HeadChanged {
                expected: expected.clone(),
                found: found.clone(),
            });
        }
        Ok(())
    }

    fn checked_plan(
        &self,
        request: CheckedPlanRequest,
        facts: &TaskFacts,
        now: Timestamp,
    ) -> Result<PhasePlan, PhaseError> {
        let CheckedPlanRequest {
            from,
            to,
            actor,
            trigger,
            exit,
        } = request;
        let payload = payload_for(from, to, trigger, &exit);
        let table = try_table().map_err(|error| PhaseError::Table(error.to_string()))?;
        let rule = check_task_transition(
            table,
            &TaskTransitionRequest {
                from: Some(from),
                to,
                actor,
                trigger,
                payload: Some(&payload),
                now,
            },
            facts,
        )?;
        Ok(PhasePlan {
            rule_id: rule.id.clone(),
            from,
            to,
            actor,
            trigger,
            payload,
            exit,
        })
    }

    fn forbidden(
        &self,
        from: TaskState,
        to: TaskState,
        facts: &TaskFacts,
        now: Timestamp,
    ) -> PhaseError {
        let payload = payload_for(
            from,
            to,
            TaskTrigger::CiFailed,
            &PlannedExit::Repair { failed: Vec::new() },
        );
        let table = match try_table() {
            Ok(table) => table,
            Err(error) => return PhaseError::Table(error.to_string()),
        };
        match check_task_transition(
            table,
            &TaskTransitionRequest {
                from: Some(from),
                to,
                actor: ActorKind::Orchestrator,
                trigger: TaskTrigger::CiFailed,
                payload: Some(&payload),
                now,
            },
            facts,
        ) {
            Ok(_) => PhaseError::Transition(TransitionError::Illegal {
                from: Some(from.as_str().to_owned()),
                to: to.as_str().to_owned(),
            }),
            Err(error) => PhaseError::Transition(error),
        }
    }
}

fn payload_for(
    from: TaskState,
    to: TaskState,
    trigger: TaskTrigger,
    exit: &PlannedExit,
) -> TaskStateChangedPayload {
    TaskStateChangedPayload {
        from,
        to,
        trigger,
        resume_phase: None,
        return_state: None,
        approval_id: None,
        interruption: None,
        failure: match exit {
            PlannedExit::Fail(failure) => Some(failure.clone()),
            PlannedExit::Publish | PlannedExit::Complete | PlannedExit::Repair { .. } => None,
        },
        checkpoint_id: None,
        acceptance_ack: None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agentdock_core::transitions::ChecksSincePhase;

    fn now() -> Timestamp {
        Timestamp::parse("2026-12-06T00:00:00.000Z").unwrap()
    }

    fn facts() -> TaskFacts {
        TaskFacts {
            pr_published_this_round: true,
            ci_checks: ChecksSincePhase {
                started: 1,
                all_passed: true,
            },
            ..TaskFacts::default()
        }
    }

    fn transition(outcome: PhaseOutcome) -> PhasePlan {
        match outcome {
            PhaseOutcome::Transition(plan) => *plan,
            other => panic!("expected transition, got {other:?}"),
        }
    }

    #[test]
    fn publish_ready_plans_t34_as_integration() {
        let service = PhasePlanner::new(3);
        let plan = transition(
            service
                .plan_pr_published(TaskState::Pr, true, &facts(), now())
                .unwrap(),
        );
        assert_eq!(plan.rule_id, "T34");
        assert_eq!(plan.actor, ActorKind::Integration);
        assert_eq!(plan.to, TaskState::Ci);
    }

    #[test]
    fn forbidden_transitions_are_rejected() {
        let service = PhasePlanner::new(3);
        assert!(matches!(
            service.plan_pr_published(TaskState::Ci, true, &facts(), now()),
            Err(PhaseError::Transition(_))
        ));
        assert!(matches!(
            service.phase_exit_plan(TaskState::Pr, PlannedExit::Complete, &facts(), now()),
            Err(PhaseError::Transition(_))
        ));
        assert!(matches!(
            service.phase_exit_plan(
                TaskState::Pr,
                PlannedExit::Repair {
                    failed: vec!["rust".into()]
                },
                &facts(),
                now()
            ),
            Err(PhaseError::Transition(_))
        ));
    }

    #[test]
    fn head_changed_stops_and_blocks_later_accept() {
        let mut service = PhasePlanner::new(3);
        let outcome = service
            .plan_ci_observation(
                TaskState::Ci,
                "aaaa",
                CiObservationKind::HeadChanged {
                    expected: "aaaa".into(),
                    found: "bbbb".into(),
                },
                &facts(),
                now(),
            )
            .unwrap();
        assert_eq!(
            outcome,
            PhaseOutcome::Stopped {
                expected: "aaaa".into(),
                found: "bbbb".into()
            }
        );
        assert!(matches!(
            service.plan_ci_observation(
                TaskState::Ci,
                "aaaa",
                CiObservationKind::Success,
                &facts(),
                now()
            ),
            Err(PhaseError::HeadChanged { .. })
        ));
    }

    #[test]
    fn stopped_head_blocks_accept_with_retained_success() {
        let mut service = PhasePlanner::new(3);
        let _ = service
            .plan_ci_observation(
                TaskState::Ci,
                "aaaa",
                CiObservationKind::HeadChanged {
                    expected: "aaaa".into(),
                    found: "bbbb".into(),
                },
                &facts(),
                now(),
            )
            .unwrap();
        assert_eq!(
            service.plan_accept_ci(TaskState::Ci, &CiObservationKind::Success, &facts(), now()),
            Err(PhaseError::HeadChanged {
                expected: "aaaa".into(),
                found: "bbbb".into(),
            })
        );
        assert_eq!(
            service.phase_exit_plan(TaskState::Ci, PlannedExit::Complete, &facts(), now()),
            Err(PhaseError::HeadChanged {
                expected: "aaaa".into(),
                found: "bbbb".into(),
            })
        );
    }

    #[test]
    fn begin_round_clears_head_changed_stop() {
        let mut service = PhasePlanner::new(3);
        let _ = service
            .plan_ci_observation(
                TaskState::Ci,
                "aaaa",
                CiObservationKind::HeadChanged {
                    expected: "aaaa".into(),
                    found: "bbbb".into(),
                },
                &facts(),
                now(),
            )
            .unwrap();
        service.begin_round();
        let plan = service
            .plan_accept_ci(TaskState::Ci, &CiObservationKind::Success, &facts(), now())
            .unwrap();
        assert_eq!(plan.rule_id, "T39");
    }

    #[test]
    fn no_checks_cannot_accept() {
        let service = PhasePlanner::new(3);
        assert_eq!(
            service.plan_accept_ci(TaskState::Ci, &CiObservationKind::NoChecks, &facts(), now()),
            Err(PhaseError::NoChecks)
        );
        let mut no_ci_facts = facts();
        no_ci_facts.ci_checks = ChecksSincePhase::default();
        assert!(matches!(
            service.plan_accept_ci(
                TaskState::Ci,
                &CiObservationKind::Success,
                &no_ci_facts,
                now()
            ),
            Err(PhaseError::Transition(_))
        ));
    }

    #[test]
    fn accept_refuses_pending_failure_and_unavailable() {
        let service = PhasePlanner::new(3);
        assert_eq!(
            service.plan_accept_ci(TaskState::Ci, &CiObservationKind::Pending, &facts(), now()),
            Err(PhaseError::CiPending)
        );
        assert_eq!(
            service.plan_accept_ci(
                TaskState::Ci,
                &CiObservationKind::Failure {
                    failed: vec!["rust-linux".into()]
                },
                &facts(),
                now()
            ),
            Err(PhaseError::CiFailed)
        );
        assert_eq!(
            service.plan_accept_ci(
                TaskState::Ci,
                &CiObservationKind::Unavailable,
                &facts(),
                now()
            ),
            Err(PhaseError::CiUnavailable)
        );
    }

    #[test]
    fn rolled_back_repair_can_be_planned_again() {
        let mut service = PhasePlanner::new(3);
        let failure = || CiObservationKind::Failure {
            failed: vec!["rust-linux".into()],
        };
        let first = transition(
            service
                .plan_ci_observation(TaskState::Ci, "aaaa", failure(), &facts(), now())
                .unwrap(),
        );
        assert_eq!(first.rule_id, "T38");
        service.rollback_repair("AAAA");
        assert!(service.repair_history().is_empty());
        let retry = transition(
            service
                .plan_ci_observation(TaskState::Ci, "aaaa", failure(), &facts(), now())
                .unwrap(),
        );
        assert_eq!(retry.rule_id, "T38");
        assert_eq!(retry.to, TaskState::Running);
    }

    #[test]
    fn ci_success_waits_for_user_then_accept_plans_t39() {
        let mut service = PhasePlanner::new(3);
        assert_eq!(
            service
                .plan_ci_observation(
                    TaskState::Ci,
                    "aaaa",
                    CiObservationKind::Success,
                    &facts(),
                    now()
                )
                .unwrap(),
            PhaseOutcome::Stay {
                reason: StayReason::CiSuccessAwaitingUser
            }
        );
        let plan = service
            .plan_accept_ci(TaskState::Ci, &CiObservationKind::Success, &facts(), now())
            .unwrap();
        assert_eq!(plan.rule_id, "T39");
        assert_eq!(plan.actor, ActorKind::User);
        assert_eq!(plan.to, TaskState::Completed);
    }

    #[test]
    fn ci_failure_repairs_once_per_head() {
        let mut service = PhasePlanner::new(3);
        let first = transition(
            service
                .plan_ci_observation(
                    TaskState::Ci,
                    "AAAA",
                    CiObservationKind::Failure {
                        failed: vec!["rust-linux".into()],
                    },
                    &facts(),
                    now(),
                )
                .unwrap(),
        );
        assert_eq!(first.rule_id, "T38");
        assert_eq!(first.to, TaskState::Running);
        assert_eq!(
            service
                .plan_ci_observation(
                    TaskState::Ci,
                    "aaaa",
                    CiObservationKind::Failure {
                        failed: vec!["rust-linux".into()],
                    },
                    &facts(),
                    now()
                )
                .unwrap(),
            PhaseOutcome::Stay {
                reason: StayReason::AlreadyRepairedForHead
            }
        );
    }

    #[test]
    fn same_failure_on_new_head_reaches_repair_limit() {
        let mut service = PhasePlanner::new(3);
        let _ = service
            .plan_ci_observation(
                TaskState::Ci,
                "aaaa",
                CiObservationKind::Failure {
                    failed: vec!["rust-linux".into()],
                },
                &facts(),
                now(),
            )
            .unwrap();
        let plan = transition(
            service
                .plan_ci_observation(
                    TaskState::Ci,
                    "bbbb",
                    CiObservationKind::Failure {
                        failed: vec!["rust-linux".into()],
                    },
                    &facts(),
                    now(),
                )
                .unwrap(),
        );
        assert_eq!(plan.rule_id, "T42");
        assert_eq!(plan.to, TaskState::Failed);
        assert_eq!(
            plan.payload
                .failure
                .as_ref()
                .map(|failure| failure.code.as_str()),
            Some("repair_limit")
        );
    }
}
