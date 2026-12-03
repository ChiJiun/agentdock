//! Host policy for AgentDock (issue #8).
//!
//! * [`path_scope`] (P4-1): [`WorkspaceScope`] decides whether a path may be used, after lexical
//!   Windows/Unix rules on the raw string and symlink/junction resolution on the filesystem.
//!   Every place that reads, writes, deletes or starts a child process in a path goes through it
//!   first (CONVENTIONS section 6 invariant 4).

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

pub mod path_scope;

pub use path_scope::{
    AskReason, DenyReason, PathIntent, ScopeDecision, ScopedPath, WorkspaceScope,
};
