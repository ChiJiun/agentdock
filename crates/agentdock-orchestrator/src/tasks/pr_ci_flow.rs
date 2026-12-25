//! Integrated P8-3/P8-4 backend flow.
//!
//! `PrCiFlow` is the narrow adapter between P8-4 evidence decisions and P8-3
//! checked phase-exit plans. Publish blockers stay in the PR phase; CI
//! observations are mapped into `PhasePlanner`, which owns repair-once-per-head,
//! repair-limit failure, head-change stop, and user acceptance through
//! `check_task_transition`.

use agentdock_core::payload::check::CheckFinishState;
use agentdock_core::payload::common::Failure;
use agentdock_core::transitions::TaskFacts;
use agentdock_core::{CheckId, TaskState, Timestamp};
use agentdock_integrations::github::read::CiSnapshot;

use super::ci_phase::{CiFlowState, CiObservation, CiStatus};
use super::phase_plan::{
    CiObservationKind, PhaseError, PhaseOutcome, PhasePlan, PhasePlanner, PlannedExit,
};
use super::pr_phase::{publish_gate, PublishBlocker, PublishEvidence};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublishOutcome {
    Transition(Box<PhasePlan>),
    Blocked(Vec<PublishBlocker>),
    Stay,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiIntegrationOutcome {
    pub observation: CiObservation,
    pub phase: PhaseOutcome,
}

#[derive(Debug, Clone)]
pub struct PrCiFlow {
    task: PhasePlanner,
    ci: CiFlowState,
}

impl PrCiFlow {
    pub fn new(expected_head: impl Into<String>, max_repair_rounds: u8) -> Self {
        Self {
            task: PhasePlanner::new(max_repair_rounds),
            ci: CiFlowState::new(expected_head),
        }
    }

    pub fn task(&self) -> &PhasePlanner {
        &self.task
    }

    pub fn ci(&self) -> &CiFlowState {
        &self.ci
    }

    pub fn record_check_started(&mut self, key: impl Into<String>, check_id: CheckId) {
        self.ci.record_started(key, check_id);
    }

    pub fn record_check_finished(&mut self, key: &str, state: CheckFinishState) {
        self.ci.record_finished(key, state);
    }

    /// Rolls back both repair ledgers after a refused repair append, so
    /// the same failure observation can plan the repair again.
    pub fn rollback_repair(&mut self) {
        self.task.rollback_repair(self.ci.expected_head());
        self.ci.rollback_repair();
    }

    /// Starts a new PR/CI round after repair while preserving repair history.
    pub fn begin_round(&mut self, expected_head: impl Into<String>) {
        self.task.begin_round();
        self.ci = CiFlowState::new(expected_head);
    }

    /// Routes the P8-4 publish gate into the P8-3 T34 phase-exit plan.
    pub fn publish(
        &self,
        state: TaskState,
        evidence: &PublishEvidence,
        facts: &TaskFacts,
        now: Timestamp,
    ) -> Result<PublishOutcome, PhaseError> {
        if let Err(blockers) = publish_gate(evidence) {
            return Ok(PublishOutcome::Blocked(blockers));
        }
        match self.task.plan_pr_published(state, true, facts, now)? {
            PhaseOutcome::Transition(plan) => Ok(PublishOutcome::Transition(plan)),
            PhaseOutcome::Stay { .. } => Ok(PublishOutcome::Stay),
            PhaseOutcome::Stopped { expected, found } => {
                Err(PhaseError::HeadChanged { expected, found })
            }
        }
    }

    /// Observes CI evidence, then routes the status through phase-exit checks.
    pub fn observe_ci(
        &mut self,
        state: TaskState,
        snapshot: &CiSnapshot,
        facts: &TaskFacts,
        now: Timestamp,
    ) -> Result<CiIntegrationOutcome, PhaseError> {
        let observation = self.ci.observe_snapshot(snapshot);
        let phase = self.task.plan_ci_observation(
            state,
            self.ci.expected_head(),
            observation_kind(&observation.status),
            facts,
            now,
        )?;
        Ok(CiIntegrationOutcome { observation, phase })
    }

    /// Plans user acceptance only from a CI observation that phase-exit allows.
    pub fn accept(
        &self,
        state: TaskState,
        observation: &CiObservation,
        facts: &TaskFacts,
        now: Timestamp,
    ) -> Result<PhasePlan, PhaseError> {
        self.task
            .plan_accept_ci(state, &observation_kind(&observation.status), facts, now)
    }

    /// Plans a PR-phase operation failure through the same checked exit path.
    pub fn fail_operation(
        &self,
        state: TaskState,
        failure: Failure,
        facts: &TaskFacts,
        now: Timestamp,
    ) -> Result<PhasePlan, PhaseError> {
        self.task
            .phase_exit_plan(state, PlannedExit::Fail(failure), facts, now)
    }
}

fn observation_kind(status: &CiStatus) -> CiObservationKind {
    match status {
        CiStatus::Pending => CiObservationKind::Pending,
        CiStatus::Success => CiObservationKind::Success,
        CiStatus::Failure { failed } => CiObservationKind::Failure {
            failed: failed.clone(),
        },
        CiStatus::NoChecks => CiObservationKind::NoChecks,
        CiStatus::HeadChanged { expected, found } => CiObservationKind::HeadChanged {
            expected: expected.clone(),
            found: found.clone(),
        },
        CiStatus::Unavailable { .. } => CiObservationKind::Unavailable,
    }
}
