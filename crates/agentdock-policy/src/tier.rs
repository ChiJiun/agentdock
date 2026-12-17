//! Project policy tier (P2-10a, issue #51).
//!
//! * [`detect`]: the read-only detector. It lists file names and reads named manifests within
//!   fixed limits and a deadline; nothing from the repository is executed. Its rules are data
//!   (`builtin_tier_rules.json`, versioned), so recognizing a new kind of project is a JSON change.
//! * [`declaration`]: the repository's `.agentdock/policy.json`, read only for a trusted main
//!   checkout and never through a link.
//! * [`combine`] merges both into the suggestion the user confirms; [`tighten`] applies a tier
//!   to a policy decision.
//!
//! A tier is only a suggestion here; the effective tier comes from the user's confirmation event
//! (P2-9a), and in alpha a tier can only make approvals stricter.

pub mod declaration;
pub mod detect;

pub use agentdock_core::payload::project::{
    DeclarationState, DeclarationStatus, PolicyTier, TierBasis, TierEvidence, TierSignalKind,
};

use agentdock_core::payload::project::MAX_TIER_EVIDENCE;

use crate::{PolicyClass, PolicyDecision};

/// Not IPC: library result; P2-10b records `basis` in `project.policy_tier_changed` (P2-9a).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TierSuggestion {
    pub basis: TierBasis,
    /// The declaration is valid and looser than the detector (it is then not applied).
    pub conflict: bool,
}

/// Suggested tier = the stricter of the detector and a valid declaration. A declaration that was
/// read (valid, invalid or too large) is listed first in the evidence; when the evidence is then
/// over the schema's limit the last detector entry is dropped and `evidence_truncated` is set.
pub fn combine(detection: &detect::Detection, declaration: &DeclarationState) -> TierSuggestion {
    // No wildcard arms: a new status must be placed here by the compiler.
    let declared = match declaration.status {
        DeclarationStatus::Valid => declaration.tier,
        DeclarationStatus::Absent
        | DeclarationStatus::NotReadUntrusted
        | DeclarationStatus::Invalid
        | DeclarationStatus::TooLarge => None,
    };
    let read = match declaration.status {
        DeclarationStatus::Valid | DeclarationStatus::Invalid | DeclarationStatus::TooLarge => true,
        DeclarationStatus::Absent | DeclarationStatus::NotReadUntrusted => false,
    };
    let mut evidence = Vec::with_capacity(detection.evidence.len() + 1);
    if read {
        evidence.push(TierEvidence {
            rule_id: "declaration".to_string(),
            signal: TierSignalKind::Declaration,
            // An unreadable declaration carries the detector's tier: it raises nothing.
            tier: declared.unwrap_or(detection.tier),
            path: Some(declaration::DECLARATION_PATH.to_string()),
            detail: None,
        });
    }
    evidence.extend(detection.evidence.iter().cloned());
    let evidence_truncated = detection.evidence_truncated || evidence.len() > MAX_TIER_EVIDENCE;
    evidence.truncate(MAX_TIER_EVIDENCE);
    TierSuggestion {
        basis: TierBasis {
            suggested_tier: declared.map_or(detection.tier, |d| d.max(detection.tier)),
            detector_tier: detection.tier,
            rules_version: detection.rules_version.clone(),
            evidence,
            evidence_truncated,
            listing_truncated: detection.listing_truncated,
            declaration: declaration.clone(),
        },
        conflict: declared.is_some_and(|d| d < detection.tier),
    }
}

/// Tiers 3 and 4: a policy `Approve` for `git_push`, `pr_write` or `external_write` asks the user;
/// tier 4 also asks for `command` (coordinator decision Q2, pending owner confirmation; README open
/// questions 39 and 40). Everything else is returned unchanged, so a tier never loosens a decision.
pub fn tighten(decision: PolicyDecision, class: PolicyClass, tier: PolicyTier) -> PolicyDecision {
    // No wildcard arms: a new class, tier or decision must be placed here by the compiler.
    let gated = match class {
        PolicyClass::GitPush | PolicyClass::PrWrite | PolicyClass::ExternalWrite => match tier {
            PolicyTier::Tier3 | PolicyTier::Tier4 => true,
            PolicyTier::Tier0 | PolicyTier::Tier1 | PolicyTier::Tier2 => false,
        },
        PolicyClass::Command => match tier {
            PolicyTier::Tier4 => true,
            PolicyTier::Tier0 | PolicyTier::Tier1 | PolicyTier::Tier2 | PolicyTier::Tier3 => false,
        },
        PolicyClass::ReadOnly
        | PolicyClass::WorkspaceEdit
        | PolicyClass::ConfigWrite
        | PolicyClass::WorktreeRemove
        | PolicyClass::BranchDelete
        | PolicyClass::PrMerge
        | PolicyClass::ForcePush
        | PolicyClass::DestructiveCommand
        | PolicyClass::Unclassified => false,
    };
    match decision {
        PolicyDecision::Approve { .. } if gated => PolicyDecision::AskUser,
        PolicyDecision::Approve { .. } | PolicyDecision::Deny { .. } | PolicyDecision::AskUser => {
            decision
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    /// Every class; the match fails to compile when a class is added without being listed.
    const CLASSES: [PolicyClass; 13] = [
        PolicyClass::ReadOnly,
        PolicyClass::WorkspaceEdit,
        PolicyClass::Command,
        PolicyClass::ConfigWrite,
        PolicyClass::ExternalWrite,
        PolicyClass::PrWrite,
        PolicyClass::GitPush,
        PolicyClass::WorktreeRemove,
        PolicyClass::BranchDelete,
        PolicyClass::PrMerge,
        PolicyClass::ForcePush,
        PolicyClass::DestructiveCommand,
        PolicyClass::Unclassified,
    ];

    #[test]
    fn class_list_is_complete() {
        for class in CLASSES {
            match class {
                PolicyClass::ReadOnly
                | PolicyClass::WorkspaceEdit
                | PolicyClass::Command
                | PolicyClass::ConfigWrite
                | PolicyClass::ExternalWrite
                | PolicyClass::PrWrite
                | PolicyClass::GitPush
                | PolicyClass::WorktreeRemove
                | PolicyClass::BranchDelete
                | PolicyClass::PrMerge
                | PolicyClass::ForcePush
                | PolicyClass::DestructiveCommand
                | PolicyClass::Unclassified => {}
            }
        }
    }

    fn decisions() -> [PolicyDecision; 3] {
        [
            PolicyDecision::Approve {
                rule_id: "user.allow".to_string(),
            },
            PolicyDecision::Deny {
                rule_id: "user.deny".to_string(),
            },
            PolicyDecision::AskUser,
        ]
    }

    /// P2-10 §6: exhaustive over class × tier × decision.
    #[test]
    fn tighten_never_loosens() {
        for class in CLASSES {
            for tier in PolicyTier::ALL {
                for decision in decisions() {
                    let out = tighten(decision.clone(), class, tier);
                    assert!(
                        out == decision || out == PolicyDecision::AskUser,
                        "{class:?} {tier:?} {decision:?} -> {out:?}"
                    );
                    if tier <= PolicyTier::Tier2
                        || !matches!(decision, PolicyDecision::Approve { .. })
                    {
                        assert_eq!(out, decision, "{class:?} {tier:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn tighten_tier3_asks_for_push_pr_external() {
        let approve = || PolicyDecision::Approve {
            rule_id: "user.allow".to_string(),
        };
        for tier in [PolicyTier::Tier3, PolicyTier::Tier4] {
            for class in CLASSES {
                let asks = matches!(
                    class,
                    PolicyClass::GitPush | PolicyClass::PrWrite | PolicyClass::ExternalWrite
                ) || (class == PolicyClass::Command && tier == PolicyTier::Tier4);
                let want = if asks {
                    PolicyDecision::AskUser
                } else {
                    approve()
                };
                assert_eq!(tighten(approve(), class, tier), want, "{class:?} {tier:?}");
            }
        }
        assert_eq!(
            tighten(approve(), PolicyClass::WorkspaceEdit, PolicyTier::Tier4),
            approve()
        );
    }

    /// Q2: tier 4 asks for a `command` Approve; tier 3 and below keep it.
    #[test]
    fn tighten_tier4_asks_for_command() {
        let approve = || PolicyDecision::Approve {
            rule_id: "user.allow".to_string(),
        };
        for tier in PolicyTier::ALL {
            let want = if tier == PolicyTier::Tier4 {
                PolicyDecision::AskUser
            } else {
                approve()
            };
            assert_eq!(
                tighten(approve(), PolicyClass::Command, tier),
                want,
                "{tier:?}"
            );
        }
    }
}
