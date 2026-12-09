//! Task phase integration (P8-3/P8-4 skeleton).
//!
//! This slice joins the pure PR/CI decision layer to checked task phase-exit
//! plans. `PhasePlanner` owns repair/stop decisions and every transition plan is
//! validated by `check_task_transition`; `CiFlowState` owns check diffing and
//! poll backoff. Event append persistence, watcher ownership, Tauri/UI, and
//! session shutdown remain outside this backend tranche.

pub mod ci_phase;
pub mod event_append;
pub mod phase_plan;
pub mod pr_ci_flow;
pub mod pr_phase;
pub mod projection;
pub mod stop;

pub use ci_phase::{
    diff_ci_checks, next_poll_delay, read_ci_snapshot, CiDecision, CiEventPlan, CiFlowState,
    CiObservation, CiStatus, KnownCheck, CI_POLL, CI_POLL_MAX,
};
pub use event_append::{
    batch_for_accept_result, batch_for_ci_integration, batch_for_phase_outcome,
    batch_for_publish_outcome, execute_batch, AdapterError, AppendBatch, AppendDisposition,
    AppendExecution, EventAppendContext, EventAppendSink, NoEventReason,
};
pub use phase_plan::{
    CiObservationKind, PhaseError, PhaseOutcome, PhasePlan, PhasePlanner, PlannedExit, StayReason,
};
pub use pr_ci_flow::{CiIntegrationOutcome, PrCiFlow, PublishOutcome};
pub use pr_phase::{publish_gate, read_pr_for_publish, PublishBlocker, PublishEvidence};
pub use projection::{
    accept_event, accept_refusal, project_phase, ActionActor, ActionReason, ActionView,
    CiCheckView, PhaseActions, PhaseInputs, PhaseView, PrCiPhaseView,
};
pub use stop::{stop_reason, RepairStopReason, Round};
