//! Project policy tier (P2-10a, issue #51).
//!
//! * [`detect`]: the read-only detector. It lists file names and reads named manifests within
//!   fixed limits and a deadline; nothing from the repository is executed. Its rules are data
//!   (`builtin_tier_rules.json`, versioned), so recognizing a new kind of project is a JSON change.
//!
//! A tier is only a suggestion here; the effective tier comes from the user's confirmation event
//! (P2-9a), and in alpha a tier can only make approvals stricter.

pub mod detect;

pub use agentdock_core::payload::project::{
    DeclarationState, DeclarationStatus, PolicyTier, TierBasis, TierEvidence, TierSignalKind,
};
