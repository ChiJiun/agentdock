//! AgentDock application layer: wires the store, the ACP facade and (later) policy and
//! integrations together.
//!
//! - [`session_runtime`] (P3-5b): [`SessionRuntime`] turns the events of one ACP connection
//!   into session events in the store, in contract order; permissions go to a
//!   [`PermissionHandler`] (P4-3). Cancel, shutdown and close follow the single state table of
//!   `docs/tasks/P4-3-approval-engine.md` §5A (rows owned by `SessionRuntime` only).
//! - [`trust_gate`] (P3-9): [`TrustGate`] must allow every agent launch
//!   ([`TrustGate::check_before_launch`]); it re-scans the project-level agent configuration each
//!   time and compares it with what the user confirmed.
//! - [`config_snapshot`] (P3-10b): what the agent reports it runs with (permission mode, model,
//!   effort, agent version) → `session.config_reported` payloads; unreported values are
//!   `unknown`, never guessed.
//! - [`acceptance`] (P6-3): [`AcceptanceService`], the task's acceptance checklist; only the user
//!   defines it and marks items verified, and [`AcceptanceService::unverified`] feeds the T28/T29
//!   guard (P8-3b).
//! - [`approvals`] (P4-3a): [`ApprovalService`], the [`PermissionHandler`] of every session; the
//!   user decision API ([`ApprovalService::resolve_by_user`]) and approval expiry. Every
//!   resolution is committed before the agent is answered.
//! - [`guarded`] (P4-3b): [`ApprovalService::execute_guarded`], every non-repeatable operation
//!   AgentDock itself performs: record intent → host-policy approval → started → effect → result;
//!   the effect runs only after `operation.started` committed.
//! - [`project_tier`] (P2-10b): `ProjectTierService`, the read-only tier assessment of a
//!   repository and the user's confirmation of a tier.
//! - [`publish`] (P7-2a): [`PublishService`], commit with a checkpoint, `git_push` of the tested
//!   commit through `execute_guarded`, and read-only push reconciliation.
//! - [`publish_pr`] (P7-2b): [`PublishService::create_pr`] through `execute_guarded` and the user's
//!   `gh`, which looks for an open PR of the branch first, and its read-only reconciliation.
//! - [`reported_changes`] (#253): what the agent reported about a tool call before it asked for
//!   permission, for the approval card only.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

pub mod acceptance;
mod acp_map;
pub mod approvals;
mod bound;
pub mod card_text;
pub mod checks;
pub mod client_fs;
pub mod config_snapshot;
mod error;
pub mod guarded;
mod lookalike;
mod mode_guard;
pub mod project_tier;
pub mod projects;
pub mod publish;
pub mod publish_pr;
pub mod reported_changes;
pub mod session_runtime;
pub mod tasks;
pub mod trust_gate;

pub use acceptance::{AcceptanceError, AcceptanceService, ChecklistInput};
pub use approvals::{
    timestamp_after, ApprovalError, ApprovalService, CancelActor, Clock, PendingApproval,
    RefusalObserver, ReportedChange, Revealed, SystemClock, UserDecision, DEFAULT_ACP_TTL,
};
pub use card_text::Segment;
pub use client_fs::{agent_config_paths, ClientFsService, FsDenyReason};
pub use error::{DispatchRefusal, OrchestratorError};
pub use guarded::{EffectOutcome, GuardError, OperationRequest};
pub use publish::{PublishError, PublishService, Reconciliation};
pub use publish_pr::{GitHubAccess, PrPreview, PrRequest, PublishedPr};
pub use reported_changes::ReportedEffect;
pub use session_runtime::{
    BoxFut, DispatchGate, PermissionContext, PermissionHandler, PromptOrigin, SessionConfig,
    SessionRuntime,
};
pub use tasks::{
    AdapterLookup, NewTask, ProjectLookup, ProjectServices, ProjectUnavailable, TaskDeps,
    TaskError, TaskFailureCode, TaskService, TaskSettings, TaskTestHooks,
};
#[doc(hidden)]
pub use tasks::{ReviewFault, ShutdownSite};
pub use trust_gate::{TrustError, TrustGate, TrustReport};
