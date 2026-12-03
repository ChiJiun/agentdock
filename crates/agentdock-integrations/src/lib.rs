//! Integrations with external tools (issue #9: Git; later GitHub and the check runner).
//!
//! * [`git`] (P5-1): the only way AgentDock itself runs `git`.
//! * [`checks`] (P6-1a): the controlled check runner for the user's own test commands.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

pub mod checks;
pub mod git;

pub use git::{Git, GitError, GitOutput};
