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
//! - [`checks`] (P6-1b): [`CheckService`] runs the user's configured checks in the task worktree
//!   and is the only writer of `check.started` / `check.finished`; no API accepts a result.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod acp_map;
mod bound;
pub mod checks;
mod error;
pub mod session_runtime;
pub mod trust_gate;

pub use checks::{CheckService, CheckServiceError, RepoLookup};
pub use error::OrchestratorError;
pub use session_runtime::{
    BoxFut, PermissionContext, PermissionHandler, PromptOrigin, SessionConfig, SessionRuntime,
};
pub use trust_gate::{TrustError, TrustGate, TrustReport};
