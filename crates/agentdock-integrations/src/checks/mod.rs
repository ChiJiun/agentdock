//! Controlled check runner (P6-1a, issue #10).
//!
//! * [`config`]: the user's `checks.json` in the app data directory (never from a worktree).
//! * [`edit`]: read and replace one project's checks in that file (P6-4).
//! * [`templates`]: suggested checks, with programs found read-only on `PATH` (P6-4).
//! * [`runner`]: runs one check in the task's worktree under P3-2 process supervision and
//!   classifies the result from the exit code and the runner's own observations only.
//!
//! This module writes no events; P6-1b (`agentdock-orchestrator`) does.

pub mod config;
pub mod edit;
pub mod runner;
pub mod templates;

pub use config::{
    CheckConfigError, CheckDef, CheckFile, CheckPlatform, DEFAULT_TIMEOUT_SECS, FORBIDDEN_ENV,
    MAX_CHECKS_PER_PROJECT, MAX_TIMEOUT_SECS,
};
pub use runner::{run_check, CheckContext, CheckRun, ErrorReason, RunState, STDOUT_LIMIT};
