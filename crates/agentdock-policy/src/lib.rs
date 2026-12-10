//! Host policy for AgentDock (issue #8).
//!
//! * [`path_scope`] (P4-1): [`WorkspaceScope`] decides whether a path may be used, after lexical
//!   Windows/Unix rules on the raw string and symlink/junction resolution on the filesystem.
//!   Every place that reads, writes, deletes or starts a child process in a path goes through it
//!   first (CONVENTIONS section 6 invariant 4).
//! * [`trust`] (P3-9): workspace trust rules, the scan of project-level agent configuration and
//!   its evaluation against what the user confirmed (the orchestrator's `TrustGate` stores it).
//! * [`classify`] (P4-2): [`classify_permission`] turns an ACP permission `toolCall` into a
//!   [`PolicyClass`] from the parsed command, paths and URLs (never the agent's title) and checks
//!   every path with [`path_scope`]. Defense in depth, not a guarantee (ADR-0002 APR-11).
//! * [`rules`] (P4-3a): the user's rule file `<app data>/policy.json` and [`decide`], the pure
//!   policy decision for a classified operation (user-only classes and `Ask` paths always go to
//!   the user).
//! * [`tier`] (P2-10a): the project policy tier detector (read-only, bounded, no process).

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

pub mod classify;
pub mod path_scope;
pub mod rules;
pub mod tier;
pub mod trust;

pub use classify::{
    classify_command, classify_command_on, classify_permission, classify_permission_on,
    classify_permission_with_path, Classification, Platform, PolicyClass, MAX_INPUT_BYTES,
    MAX_UNWRAP_DEPTH,
};
pub use path_scope::{
    AskReason, DenyReason, PathIntent, ScopeDecision, ScopedPath, WorkspaceScope,
};
pub use rules::{
    decide, load_policy, load_policy_file, requires_user, PathVerdict, PolicyDecision, PolicyFile,
    PolicyFileError, PolicyLoad, PolicyRule, PolicyStatus, RuleDecision, BUILTIN_NO_ALLOW_OPTION,
    BUILTIN_PATH_SCOPE,
};
