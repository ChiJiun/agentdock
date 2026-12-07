//! P8 event-append adapter skeleton.
//!
//! This module is the narrow boundary between the pure P8-3/P8-4 planners and
//! the store's append path. It converts checked phase-exit plans and CI check
//! plans into `NewEvent` values, but it does not own persistence: callers still
//! append through `Store::transact`/`Tx::append`, the same path PR #130's
//! `CheckService` uses for local `check.started`/`check.finished` events.
//!
//! The adapter is all-or-nothing at conversion time. A head change produces no
//! event, a refused append returns no started/finished check bookkeeping for
//! the caller to record, and task completion is only converted from a checked
//! T39 plan (never from `NoChecks` or a bare CI success observation).

use std::collections::BTreeMap;

use agentdock_core::payload::{CheckFinishedPayload, CheckStartedPayload};
use agentdock_core::{
    Actor, ActorKind, AuthorityId, CheckId, CheckOrigin, EventBody, EventEnvelope, ProjectId,
    Redaction, TaskId, Timestamp,
};
use agentdock_store::NewEvent;

use super::ci_phase::{CiEventPlan, CiStatus, KnownCheck};
use super::phase_exit::{PhaseError, PhaseOutcome, PhasePlan};
use super::pr_ci_flow::{CiIntegrationOutcome, PublishOutcome};

/// Routing and stamping inputs shared by every event in one adapter batch.
#[derive(Debug, Clone)]
pub struct EventAppendContext {
    pub authority: AuthorityId,
    pub project_id: ProjectId,
    pub task_id: TaskId,
    pub redaction: Redaction,
    pub now: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoEventReason {
    Stay,
    Blocked,
    HeadChanged,
    NoChecks,
    AlreadyRepaired,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppendDisposition {
    Events,
    NoEvent(NoEventReason),
}

/// A converted, appendable batch.
///
/// `started_checks` and `finished_checks` are bookkeeping for the caller to
/// apply to `CiFlowState` only after the sink accepts the batch. They are not
/// applied by this module.
pub struct AppendBatch {
    pub events: Vec<NewEvent>,
    pub started_checks: Vec<(String, CheckId)>,
    pub finished_checks: Vec<String>,
    pub disposition: AppendDisposition,
}

impl std::fmt::Debug for AppendBatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppendBatch")
            .field("events", &self.events.len())
            .field("started_checks", &self.started_checks)
            .field("finished_checks", &self.finished_checks)
            .field("disposition", &self.disposition)
            .finish()
    }
}

impl AppendBatch {
    fn no_event(reason: NoEventReason) -> Self {
        Self {
            events: Vec::new(),
            started_checks: Vec::new(),
            finished_checks: Vec::new(),
            disposition: AppendDisposition::NoEvent(reason),
        }
    }

    fn events(
        events: Vec<NewEvent>,
        started_checks: Vec<(String, CheckId)>,
        finished_checks: Vec<String>,
    ) -> Self {
        let disposition = if events.is_empty() {
            AppendDisposition::NoEvent(NoEventReason::Stay)
        } else {
            AppendDisposition::Events
        };
        Self {
            events,
            started_checks,
            finished_checks,
            disposition,
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AdapterError {
    #[error("CI finish plan references unknown check key {0}")]
    UnknownCheck(String),
    #[error("CI finish plan references already-finished check key {0}")]
    FinishedCheck(String),
    #[error("phase planner refused the transition: {0}")]
    Phase(#[from] PhaseError),
}

/// The append sink used by [`execute_batch`].
///
/// Production callers implement this with one `Store::transact` call that
/// appends every event in the batch. Test sinks can refuse the batch to prove
/// the adapter does not leak check bookkeeping on rollback.
pub trait EventAppendSink {
    fn append_batch(&mut self, events: Vec<NewEvent>) -> Result<Vec<EventEnvelope>, String>;
}

#[derive(Debug, Clone, PartialEq)]
pub enum AppendExecution {
    Appended {
        envelopes: Vec<EventEnvelope>,
        started_checks: Vec<(String, CheckId)>,
        finished_checks: Vec<String>,
    },
    NoEvent(NoEventReason),
    Refused {
        reason: String,
        attempted: usize,
    },
}

/// Executes a converted batch through a sink.
///
/// On refusal the started/finished bookkeeping is dropped with the batch, so a
/// caller cannot record a check as started or finished for a rolled-back
/// append.
pub fn execute_batch(batch: AppendBatch, sink: &mut impl EventAppendSink) -> AppendExecution {
    let AppendBatch {
        events,
        started_checks,
        finished_checks,
        disposition,
    } = batch;
    if let AppendDisposition::NoEvent(reason) = disposition {
        return AppendExecution::NoEvent(reason);
    }
    let attempted = events.len();
    match sink.append_batch(events) {
        Ok(envelopes) => AppendExecution::Appended {
            envelopes,
            started_checks,
            finished_checks,
        },
        Err(reason) => AppendExecution::Refused { reason, attempted },
    }
}

/// Converts a publish outcome. Blocked publishes stay in the PR phase and
/// append nothing.
pub fn batch_for_publish_outcome(
    ctx: &EventAppendContext,
    outcome: &PublishOutcome,
) -> AppendBatch {
    match outcome {
        PublishOutcome::Transition(plan) => {
            AppendBatch::events(vec![task_event(ctx, plan)], Vec::new(), Vec::new())
        }
        PublishOutcome::Blocked(_) => AppendBatch::no_event(NoEventReason::Blocked),
        PublishOutcome::Stay => AppendBatch::no_event(NoEventReason::Stay),
    }
}

/// Converts one phase outcome. `Stopped` is the head-change stop and appends
/// nothing for the stale head.
pub fn batch_for_phase_outcome(ctx: &EventAppendContext, outcome: &PhaseOutcome) -> AppendBatch {
    match outcome {
        PhaseOutcome::Transition(plan) => {
            AppendBatch::events(vec![task_event(ctx, plan)], Vec::new(), Vec::new())
        }
        PhaseOutcome::Stay { reason } => AppendBatch::no_event(match reason {
            super::phase_exit::StayReason::NoChecks => NoEventReason::NoChecks,
            super::phase_exit::StayReason::AlreadyRepairedForHead => NoEventReason::AlreadyRepaired,
            super::phase_exit::StayReason::PublishBlocked => NoEventReason::Blocked,
            super::phase_exit::StayReason::CiPending
            | super::phase_exit::StayReason::CiSuccessAwaitingUser
            | super::phase_exit::StayReason::CiUnavailable => NoEventReason::Stay,
        }),
        PhaseOutcome::Stopped { .. } => AppendBatch::no_event(NoEventReason::HeadChanged),
    }
}

/// Converts an accept-plan result.
///
/// `NoChecks` and `HeadChanged` are negative evidence: they produce no event.
/// Other planner refusals are adapter errors so the caller cannot accidentally
/// treat a forbidden completion as a quiet stay.
pub fn batch_for_accept_result(
    ctx: &EventAppendContext,
    result: Result<PhasePlan, PhaseError>,
) -> Result<AppendBatch, AdapterError> {
    match result {
        Ok(plan) => Ok(AppendBatch::events(
            vec![task_event(ctx, &plan)],
            Vec::new(),
            Vec::new(),
        )),
        Err(PhaseError::NoChecks) => Ok(AppendBatch::no_event(NoEventReason::NoChecks)),
        Err(PhaseError::HeadChanged { .. }) => {
            Ok(AppendBatch::no_event(NoEventReason::HeadChanged))
        }
        Err(error) => Err(AdapterError::Phase(error)),
    }
}

/// Converts one integrated CI observation.
///
/// Check evidence is appended before the task transition that consumes it.
/// A duplicate failure observation for a head that already repaired is a
/// no-event stay at this boundary, so the repair transition is emitted once.
pub fn batch_for_ci_integration(
    ctx: &EventAppendContext,
    outcome: &CiIntegrationOutcome,
    known: &BTreeMap<String, KnownCheck>,
) -> Result<AppendBatch, AdapterError> {
    if matches!(outcome.observation.status, CiStatus::HeadChanged { .. })
        || matches!(outcome.phase, PhaseOutcome::Stopped { .. })
    {
        return Ok(AppendBatch::no_event(NoEventReason::HeadChanged));
    }
    if matches!(
        outcome.phase,
        PhaseOutcome::Stay {
            reason: super::phase_exit::StayReason::AlreadyRepairedForHead
        }
    ) {
        return Ok(AppendBatch::no_event(NoEventReason::AlreadyRepaired));
    }

    let mut events = Vec::new();
    let mut started_checks = Vec::new();
    let mut finished_checks = Vec::new();
    let mut started_by_key: BTreeMap<String, CheckId> = BTreeMap::new();

    for plan in &outcome.observation.plans {
        match plan {
            CiEventPlan::Start { key, name, url } => {
                let check_id = CheckId::generate();
                started_by_key.insert(key.clone(), check_id.clone());
                started_checks.push((key.clone(), check_id.clone()));
                events.push(check_event(
                    ctx,
                    EventBody::CheckStarted(CheckStartedPayload {
                        check_id,
                        name: name.clone(),
                        origin: CheckOrigin::Ci,
                        command: None,
                        cwd: None,
                        external_url: url.clone(),
                    }),
                ));
            }
            CiEventPlan::Finish { key, state } => {
                let check_id = if let Some(check_id) = started_by_key.get(key) {
                    check_id.clone()
                } else if let Some(known_check) = known.get(key) {
                    if known_check.finished {
                        return Err(AdapterError::FinishedCheck(key.clone()));
                    }
                    known_check.check_id.clone()
                } else {
                    return Err(AdapterError::UnknownCheck(key.clone()));
                };
                finished_checks.push(key.clone());
                events.push(check_event(
                    ctx,
                    EventBody::CheckFinished(CheckFinishedPayload {
                        check_id,
                        state: *state,
                        exit_code: None,
                        duration_ms: None,
                        artifact: None,
                    }),
                ));
            }
        }
    }

    if let PhaseOutcome::Transition(plan) = &outcome.phase {
        events.push(task_event(ctx, plan));
    }

    if events.is_empty() {
        return Ok(batch_for_phase_outcome(ctx, &outcome.phase));
    }
    Ok(AppendBatch::events(events, started_checks, finished_checks))
}

fn task_event(ctx: &EventAppendContext, plan: &PhasePlan) -> NewEvent {
    NewEvent {
        envelope: EventEnvelope::new_live(
            ctx.authority.clone(),
            Some(ctx.project_id.clone()),
            Some(ctx.task_id.clone()),
            None,
            Actor {
                kind: plan.actor,
                id: None,
            },
            &EventBody::TaskStateChanged(plan.payload.clone()),
            ctx.redaction.clone(),
            ctx.now,
            ctx.now,
        ),
    }
}

fn check_event(ctx: &EventAppendContext, body: EventBody) -> NewEvent {
    NewEvent {
        envelope: EventEnvelope::new_live(
            ctx.authority.clone(),
            Some(ctx.project_id.clone()),
            Some(ctx.task_id.clone()),
            None,
            Actor {
                kind: ActorKind::Integration,
                id: None,
            },
            &body,
            ctx.redaction.clone(),
            ctx.now,
            ctx.now,
        ),
    }
}
