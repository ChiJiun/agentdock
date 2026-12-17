//! Read-only view of `<app data>/policy.json` for Settings -> Approvals (P4-7 PR 2a). The file
//! is read once: the digest and the rules come from the same bytes.

use std::path::Path;

use agentdock_core::canonical::sha256_bytes;

use crate::classify::PolicyClass;
use crate::rules::{
    auto_approvable, ignored_load, load_policy_bytes, read_policy_bytes, requires_user,
    PolicyFileError, PolicyLoad, PolicyRule, PolicyStatus, RuleDecision, AUTO_APPROVABLE,
};

const ABSENT: &str = "absent";
const UNREADABLE: &str = "unreadable";

/// The classes outside [`AUTO_APPROVABLE`], in `PolicyClass` declaration order.
const OTHER_CLASSES: [PolicyClass; 10] = [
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

/// Lowercase hex SHA-256 of the file bytes, `"absent"` for no file, `"unreadable"` for a read error.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PolicyDigest(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClassState {
    Auto,
    Ask,
    DeniedByRule,
    UserOnly,
    NotOffered,
}

/// `Absent` and `Loaded` are `PolicyStatus::Loaded` split by the digest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyFileState {
    Absent,
    Loaded,
    DenyRulesOnly,
    Ignored,
}

/// The variant of [`PolicyFileError`], never its text or the file content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyFileErrorKind {
    Io,
    Parse,
    Version,
    TooManyRules,
    BadId,
    DuplicateId,
    ReservedPrefix,
    AllowForUserOnlyClass,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ClassSetting {
    pub class: PolicyClass,
    pub state: ClassState,
    /// `ui.auto.<class>` is present and well-formed.
    pub ui_managed: bool,
    /// The hand-written rules that decide `state` (Deny, or an Allow not made by the UI).
    pub rule_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PolicySettingsView {
    pub file_state: PolicyFileState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_error: Option<PolicyFileErrorKind>,
    pub file_path: String,
    pub digest: PolicyDigest,
    /// All 13: [`AUTO_APPROVABLE`] first, then the `PolicyClass` declaration order.
    pub classes: Vec<ClassSetting>,
    /// Allow rules outside [`AUTO_APPROVABLE`] (Q1): `decide` stops applying them from PR 3a on.
    pub ignored_rule_ids: Vec<String>,
}

/// One read of `path` feeds the digest and the load. A read error gives `Ignored { Io }` and
/// `"unreadable"`.
pub fn load_with_digest(path: &Path) -> (PolicyLoad, PolicyDigest) {
    match read_policy_bytes(path) {
        Ok(Some(bytes)) => (
            load_policy_bytes(Some(&bytes)),
            PolicyDigest(sha256_bytes(&bytes).to_string()),
        ),
        Ok(None) => (load_policy_bytes(None), PolicyDigest(ABSENT.to_owned())),
        Err(error) => (ignored_load(error), PolicyDigest(UNREADABLE.to_owned())),
    }
}

fn class_name(class: PolicyClass) -> String {
    serde_json::to_value(class)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn error_kind(error: &PolicyFileError) -> PolicyFileErrorKind {
    match error {
        PolicyFileError::Io(_) => PolicyFileErrorKind::Io,
        PolicyFileError::Parse(_) => PolicyFileErrorKind::Parse,
        PolicyFileError::Version(_) => PolicyFileErrorKind::Version,
        PolicyFileError::TooManyRules => PolicyFileErrorKind::TooManyRules,
        PolicyFileError::BadId(_) => PolicyFileErrorKind::BadId,
        PolicyFileError::DuplicateId(_) => PolicyFileErrorKind::DuplicateId,
        PolicyFileError::ReservedPrefix(_) => PolicyFileErrorKind::ReservedPrefix,
        PolicyFileError::AllowForUserOnlyClass { .. } => PolicyFileErrorKind::AllowForUserOnlyClass,
    }
}

fn is_ui_rule(rule: &PolicyRule, class: PolicyClass) -> bool {
    auto_approvable(class)
        && rule.class == class
        && rule.decision == RuleDecision::Allow
        && rule.created_by_user
        && rule.id == format!("ui.auto.{}", class_name(class))
}

fn class_setting(class: PolicyClass, rules: &[PolicyRule]) -> ClassSetting {
    let of_class = |decision: RuleDecision| {
        rules
            .iter()
            .filter(move |r| r.class == class && r.decision == decision)
    };
    let ids = |decision: RuleDecision| -> Vec<String> {
        of_class(decision).map(|r| r.id.clone()).collect()
    };
    let ui_managed = rules.iter().any(|r| is_ui_rule(r, class));
    // The order of `decide`: a user Deny comes before `requires_user`.
    let (state, rule_ids) = if of_class(RuleDecision::Deny).next().is_some() {
        (ClassState::DeniedByRule, ids(RuleDecision::Deny))
    } else if requires_user(class) {
        (ClassState::UserOnly, Vec::new())
    } else if !auto_approvable(class) {
        (ClassState::NotOffered, Vec::new())
    } else if of_class(RuleDecision::Allow).next().is_some() {
        let hand = of_class(RuleDecision::Allow)
            .filter(|r| !is_ui_rule(r, class))
            .map(|r| r.id.clone())
            .collect();
        (ClassState::Auto, hand)
    } else {
        (ClassState::Ask, Vec::new())
    };
    ClassSetting {
        class,
        state,
        ui_managed,
        rule_ids,
    }
}

/// Pure: what the screen shows for `load`, with the digest of the same bytes.
pub fn policy_settings_view(
    path: &Path,
    load: &PolicyLoad,
    digest: &PolicyDigest,
) -> PolicySettingsView {
    let (file_state, file_error) = match &load.status {
        PolicyStatus::Loaded if digest.0 == ABSENT => (PolicyFileState::Absent, None),
        PolicyStatus::Loaded => (PolicyFileState::Loaded, None),
        PolicyStatus::DenyRulesOnly { error, .. } => {
            (PolicyFileState::DenyRulesOnly, Some(error_kind(error)))
        }
        PolicyStatus::Ignored { error } => (PolicyFileState::Ignored, Some(error_kind(error))),
    };
    let rules = &load.file.rules;
    PolicySettingsView {
        file_state,
        file_error,
        file_path: dunce::simplified(path).display().to_string(),
        digest: digest.clone(),
        classes: AUTO_APPROVABLE
            .iter()
            .chain(OTHER_CLASSES.iter())
            .map(|class| class_setting(*class, rules))
            .collect(),
        ignored_rule_ids: rules
            .iter()
            .filter(|r| r.decision == RuleDecision::Allow && !auto_approvable(r.class))
            .map(|r| r.id.clone())
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No wildcard arm: a new `PolicyClass` fails to compile here until `OTHER_CLASSES` is revisited.
    fn slot(class: PolicyClass) -> usize {
        match class {
            PolicyClass::ReadOnly => 0,
            PolicyClass::WorkspaceEdit => 1,
            PolicyClass::Command => 2,
            PolicyClass::ConfigWrite => 3,
            PolicyClass::ExternalWrite => 4,
            PolicyClass::PrWrite => 5,
            PolicyClass::GitPush => 6,
            PolicyClass::WorktreeRemove => 7,
            PolicyClass::BranchDelete => 8,
            PolicyClass::PrMerge => 9,
            PolicyClass::ForcePush => 10,
            PolicyClass::DestructiveCommand => 11,
            PolicyClass::Unclassified => 12,
        }
    }

    #[test]
    fn auto_and_other_classes_cover_every_class_once() {
        let mut slots: Vec<usize> = AUTO_APPROVABLE
            .iter()
            .chain(OTHER_CLASSES.iter())
            .map(|c| slot(*c))
            .collect();
        slots.sort_unstable();
        assert_eq!(slots, (0..13).collect::<Vec<_>>());
    }
}
