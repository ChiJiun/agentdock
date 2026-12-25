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
//! * [`fs_guard`] (P4-6b): secret-file reads and protected-path writes an ACP client fs
//!   request is refused for, on top of [`path_scope`].
//! * [`tier`] (P2-10a): the project policy tier detector (read-only, bounded, no process).
//! * [`denial`] (P4-5b): how a session's approvals count toward its denial limit.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

pub mod classify;
pub mod denial;
pub mod fs_guard;
pub mod path_scope;
pub mod rules;
pub mod rules_edit;
pub mod tier;
pub mod trust;

pub use classify::{
    classify_command, classify_command_on, classify_permission, classify_permission_on,
    classify_permission_with_path, is_policy_file, Classification, Platform, PolicyClass,
    MAX_INPUT_BYTES, MAX_UNWRAP_DEPTH,
};
pub use denial::{DenialCount, Resolution, DEFAULT_DENIAL_LIMITS};
pub use fs_guard::{is_protected_write, is_secret_read};
pub use path_scope::{
    AskReason, DenyReason, PathIntent, ScopeDecision, ScopedPath, WorkspaceScope,
};
pub use rules::{
    auto_approvable, decide, decide_for_role, decide_reviewer, load_policy, load_policy_file,
    requires_user, PathVerdict, PolicyDecision, PolicyFile, PolicyFileError, PolicyLoad,
    PolicyRule, PolicyStatus, RoleUnknown, RuleDecision, AUTO_APPROVABLE, BUILTIN_NO_ALLOW_OPTION,
    BUILTIN_PATH_SCOPE, BUILTIN_REVIEWER_READ_ONLY,
};
pub use rules_edit::{
    load_with_digest, policy_settings_view, save_toggles, ClassSetting, ClassState, PolicyDigest,
    PolicyEditError, PolicyFileErrorKind, PolicyFileState, PolicySettingsView,
};
