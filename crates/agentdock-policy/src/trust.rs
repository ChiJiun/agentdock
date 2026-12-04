//! Workspace trust (P3-9, issues #8 and #42): before AgentDock starts an agent in a project, the
//! user confirms the project-level agent configuration that agent would read (hooks, MCP servers,
//! permissions, instruction files). This module is pure: [`rules`] holds the detection rules,
//! [`scan`] reads the files through a [`crate::WorkspaceScope`], [`evaluate`] compares the scan
//! with what the user confirmed. Storing records and logging is the orchestrator's `TrustGate`.
//!
//! Limits (stated to the user by the dialog): only agents AgentDock starts are gated; the rules
//! lag behind agent releases; an agent running as the same OS user can rewrite the trust and
//! rules files in the app data directory.

use std::collections::BTreeSet;

use agentdock_core::time::Timestamp;

pub mod rules;
pub mod scan;

use scan::{DetectedConfig, ScanRoot};

/// What the user confirmed for one project (stored by `TrustGate`, never in a repository).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TrustRecord {
    /// dunce-canonical, compared case-insensitively on Windows.
    pub project_root: String,
    pub confirmed_at: Timestamp,
    pub rules_version: String,
    /// `(root, rel_path, digest)` of every entry that was detected when the user confirmed.
    pub detected: Vec<(ScanRoot, String, Option<String>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustStatus {
    Trusted,
    NeedsConfirmation {
        reason: NeedReason,
        detected: Vec<DetectedConfig>,
        shown_digest: String,
    },
}

/// IPC-only: `trust_view.json` `values.need_reasons`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NeedReason {
    FirstUse,
    ConfigChanged,
    RulesChanged,
    Unfingerprintable,
}

/// sha256 of the canonical JSON of `detected`: what the dialog shows and `confirm` compares.
pub fn detected_digest(detected: &[DetectedConfig]) -> String {
    serde_json::to_value(detected)
        .ok()
        .and_then(|value| agentdock_core::canonical_sha256(&value).ok())
        .map(|digest| digest.as_str().to_string())
        // Unreachable (strings and integers only); an empty digest never matches a shown one.
        .unwrap_or_default()
}

/// The `(root, rel_path, digest)` entries a record stores for `detected`.
pub fn record_entries(detected: &[DetectedConfig]) -> Vec<(ScanRoot, String, Option<String>)> {
    detected
        .iter()
        .map(|d| {
            (
                d.root,
                d.rel_path.clone(),
                d.digest.as_ref().map(|h| h.as_str().to_string()),
            )
        })
        .collect()
}

/// Pure. Trusted iff a record exists, its `rules_version` equals `rules_version`, no detected
/// entry has a problem, and the (root, rel_path, digest) set equals the record's.
/// An entry with a problem is never trusted, whatever the record says (`Unfingerprintable`).
pub fn evaluate(
    record: Option<&TrustRecord>,
    detected: Vec<DetectedConfig>,
    rules_version: &str,
) -> TrustStatus {
    let reason = if detected.iter().any(|d| d.problem.is_some()) {
        Some(NeedReason::Unfingerprintable)
    } else {
        match record {
            None => Some(NeedReason::FirstUse),
            Some(record) if record.rules_version != rules_version => Some(NeedReason::RulesChanged),
            Some(record) => {
                let confirmed: BTreeSet<_> = record.detected.iter().cloned().collect();
                let now: BTreeSet<_> = record_entries(&detected).into_iter().collect();
                (confirmed != now).then_some(NeedReason::ConfigChanged)
            }
        }
    };
    match reason {
        None => TrustStatus::Trusted,
        Some(reason) => TrustStatus::NeedsConfirmation {
            reason,
            shown_digest: detected_digest(&detected),
            detected,
        },
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::trust::rules::TrustEffect;

    fn entry(path: &str, digest: Option<&str>) -> DetectedConfig {
        DetectedConfig {
            rule_id: "builtin.claude.mcp".into(),
            agent: "claude".into(),
            effects: vec![TrustEffect::McpServers],
            root: ScanRoot::Worktree,
            rel_path: path.into(),
            digest: digest.map(|d| agentdock_core::Sha256Hex::parse(d).unwrap()),
            bytes: 2,
            top_level_keys: vec![],
            problem: None,
        }
    }

    #[test]
    fn shown_digest_depends_on_the_list() {
        let a = vec![entry(".mcp.json", Some(&"a".repeat(64)))];
        let b = vec![entry(".mcp.json", Some(&"b".repeat(64)))];
        assert_eq!(detected_digest(&a).len(), 64);
        assert_eq!(detected_digest(&a), detected_digest(&a.clone()));
        assert_ne!(detected_digest(&a), detected_digest(&b));
        assert_ne!(detected_digest(&[]), detected_digest(&a));
    }

    #[test]
    fn a_removed_file_is_a_change() {
        let detected = vec![entry(".mcp.json", Some(&"a".repeat(64)))];
        let record = TrustRecord {
            project_root: "p".into(),
            confirmed_at: Timestamp::now(),
            rules_version: "1".into(),
            detected: record_entries(&detected),
        };
        assert_eq!(evaluate(Some(&record), detected, "1"), TrustStatus::Trusted);
        assert!(matches!(
            evaluate(Some(&record), vec![], "1"),
            TrustStatus::NeedsConfirmation {
                reason: NeedReason::ConfigChanged,
                ..
            }
        ));
    }
}
