//! Integrations with external tools (issue #9: Git; later GitHub and the check runner).
//!
//! * [`git`] (P5-1): the only way AgentDock itself runs `git`.
//! * [`worktree`] (P5-2): one branch and one worktree per task.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

pub mod git;
pub mod worktree;

pub use git::{Git, GitError, GitOutput};
pub use worktree::{CreatedWorktree, WorktreeError, WorktreeManager, WorktreePlan};
