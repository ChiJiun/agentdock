//! Integrations with external tools (issue #9: Git; later GitHub and the check runner).
//!
//! * [`git`] (P5-1): the only way AgentDock itself runs `git`.
//! * [`checks`] (P6-1a): the controlled check runner for the user's own test commands.
//! * [`github`] (P7-3): the only way AgentDock itself runs `gh` (read-only evidence plus the one
//!   `pr create` shape P7-2b uses).
//! * [`worktree`] (P5-2): one branch and one worktree per task.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

pub mod checks;
pub mod git;
pub mod github;
pub mod worktree;

pub use git::{Git, GitError, GitOutput};
pub use worktree::{CreatedWorktree, WorktreeError, WorktreeManager, WorktreePlan};
