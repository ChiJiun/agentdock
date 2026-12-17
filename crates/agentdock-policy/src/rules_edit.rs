//! Settings -> Approvals for `<app data>/policy.json` (P4-7): the view (PR 2a) and
//! [`save_toggles`] (PR 2b). The file is read once per call: the digest, the checks and the rules
//! come from the same bytes.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::Path;

use agentdock_core::canonical::sha256_bytes;

use crate::classify::PolicyClass;
use crate::rules::{
    auto_approvable, ignored_load, load_policy_bytes, read_policy_bytes, requires_user, PolicyFile,
    PolicyFileError, PolicyLoad, PolicyRule, PolicyStatus, RuleDecision, AUTO_APPROVABLE,
    MAX_RULES, POLICY_FILE_VERSION,
};

const ABSENT: &str = "absent";
const UNREADABLE: &str = "unreadable";
const UI_PREFIX: &str = "ui.auto.";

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
    /// A rule `ui.auto.<class>` of this class, `allow`, `created_by_user: true`, and the class is in
    /// [`AUTO_APPROVABLE`] (`is_ui_rule`).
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
        Ok(bytes) => (
            load_policy_bytes(bytes.as_deref()),
            digest_of(bytes.as_deref()),
        ),
        Err(error) => (ignored_load(error), PolicyDigest(UNREADABLE.to_owned())),
    }
}

fn digest_of(bytes: Option<&[u8]>) -> PolicyDigest {
    PolicyDigest(bytes.map_or_else(|| ABSENT.to_owned(), |b| sha256_bytes(b).to_string()))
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
        && rule.id == format!("{UI_PREFIX}{}", class_name(class))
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

/// not IPC itself: PR 4 maps each variant to an IPC code. Messages name a key path, a rule id or
/// a class, never a value or the file content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyEditError {
    ChangedOnDisk,
    /// The file does not load cleanly, cannot be read, or the new file fails a check other than
    /// the rule count.
    FileInvalid,
    /// Key path only, e.g. `rules[2].scope`: re-serializing would drop the key.
    UnknownFields(String),
    NotAutoApprovable(PolicyClass),
    /// The same class twice in `toggles` (same or opposite value).
    DuplicateToggle(PolicyClass),
    /// A hand-written Deny blocks "on", a hand-written Allow blocks "off".
    HandWrittenRule(PolicyClass),
    /// A `ui.auto.*` id that is not the settings screen's rule (`is_ui_rule`).
    ReservedId(String),
    LoosenNotConfirmed,
    TooManyRules,
    /// The temp file write, `sync_all` or `rename` failed; `policy.json` is unchanged.
    Write,
}

impl std::fmt::Display for PolicyEditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ChangedOnDisk => write!(f, "policy.json changed on disk; reload it"),
            Self::FileInvalid => write!(f, "policy.json does not load cleanly; it was not changed"),
            Self::UnknownFields(at) => write!(f, "policy.json has a key AgentDock does not know: {at}"),
            Self::NotAutoApprovable(c) => {
                write!(f, "class {} cannot be auto-approved", class_name(*c))
            }
            Self::DuplicateToggle(c) => write!(f, "class {} is toggled twice", class_name(*c)),
            Self::HandWrittenRule(c) => write!(
                f,
                "a hand-written rule decides class {}; edit policy.json to change it",
                class_name(*c)
            ),
            Self::ReservedId(id) => write!(
                f,
                "policy.json: rule id \"{id}\" uses the prefix {UI_PREFIX} but is not the settings rule"
            ),
            Self::LoosenNotConfirmed => write!(f, "turning on auto-approval was not confirmed"),
            Self::TooManyRules => write!(f, "policy.json already has {MAX_RULES} rules"),
            Self::Write => write!(f, "policy.json could not be written; it was not changed"),
        }
    }
}

impl std::error::Error for PolicyEditError {}

/// A key as shown in [`PolicyEditError::UnknownFields`]: escaped and cut (it may be anything).
fn shown_key(key: &str) -> String {
    key.chars().take(64).flat_map(char::escape_debug).collect()
}

/// Every key must be one [`PolicyFile`] / [`PolicyRule`] reads back (P6-4 rule).
fn check_known_fields(bytes: &[u8]) -> Result<(), PolicyEditError> {
    let json: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| PolicyEditError::FileInvalid)?;
    let top = json.as_object().ok_or(PolicyEditError::FileInvalid)?;
    if let Some(key) = top
        .keys()
        .find(|k| !["version", "rules"].contains(&k.as_str()))
    {
        return Err(PolicyEditError::UnknownFields(shown_key(key)));
    }
    let rules = top.get("rules").and_then(serde_json::Value::as_array);
    for (i, rule) in rules.into_iter().flatten().enumerate() {
        let rule = rule.as_object().ok_or(PolicyEditError::FileInvalid)?;
        let known = ["id", "class", "decision", "created_by_user"];
        if let Some(key) = rule.keys().find(|k| !known.contains(&k.as_str())) {
            return Err(PolicyEditError::UnknownFields(format!(
                "rules[{i}].{}",
                shown_key(key)
            )));
        }
    }
    Ok(())
}

fn auto_classes(rules: &[PolicyRule]) -> BTreeSet<PolicyClass> {
    AUTO_APPROVABLE
        .iter()
        .chain(OTHER_CLASSES.iter())
        .copied()
        .filter(|c| class_setting(*c, rules).state == ClassState::Auto)
        .collect()
}

/// Applies `toggles` to the rules; hand-written rules keep their order, new rules are appended.
fn apply_toggles(
    rules: &[PolicyRule],
    toggles: &[(PolicyClass, bool)],
) -> Result<Vec<PolicyRule>, PolicyEditError> {
    let mut next = rules.to_vec();
    for &(class, on) in toggles {
        let blocking = if on {
            RuleDecision::Deny
        } else {
            RuleDecision::Allow
        };
        let hand =
            |r: &PolicyRule| r.class == class && r.decision == blocking && !is_ui_rule(r, class);
        if rules.iter().any(hand) {
            return Err(PolicyEditError::HandWrittenRule(class));
        }
        let present = next.iter().any(|r| is_ui_rule(r, class));
        if on && !present {
            next.push(PolicyRule {
                id: format!("{UI_PREFIX}{}", class_name(class)),
                class,
                decision: RuleDecision::Allow,
                created_by_user: true,
            });
        } else if !on {
            next.retain(|r| !is_ui_rule(r, class));
        }
    }
    Ok(next)
}

#[cfg(test)]
thread_local! {
    static FAIL_BEFORE_RENAME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `policy.json.tmp` in the same folder, `sync_all`, `rename`; the temp file is removed on any
/// failure (the `trust_gate.rs` pattern).
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), PolicyEditError> {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".tmp");
    let tmp = path.with_file_name(name);
    let write = || -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut out = std::fs::File::create(&tmp)?;
        out.write_all(bytes)?;
        out.sync_all()?;
        drop(out);
        #[cfg(test)]
        if FAIL_BEFORE_RENAME.with(std::cell::Cell::get) {
            return Err(std::io::Error::other("test fault before rename"));
        }
        std::fs::rename(&tmp, path)
    };
    write().map_err(|_| {
        let _ = std::fs::remove_file(&tmp);
        PolicyEditError::Write
    })
}

/// Reads `path` once, checks (P4-7 §5 PR 2b step 2, in order; each failure writes nothing),
/// writes atomically and returns the view of the new bytes. Turning a class on that was not auto
/// needs `confirm_loosen` equal, as a set, to exactly the classes that become auto.
pub fn save_toggles(
    path: &Path,
    toggles: &[(PolicyClass, bool)],
    expected: &PolicyDigest,
    confirm_loosen: &[PolicyClass],
) -> Result<PolicySettingsView, PolicyEditError> {
    let mut seen = BTreeSet::new();
    if let Some((class, _)) = toggles.iter().find(|(c, _)| !seen.insert(*c)) {
        return Err(PolicyEditError::DuplicateToggle(*class));
    }
    let bytes = read_policy_bytes(path).map_err(|_| PolicyEditError::FileInvalid)?;
    let digest = digest_of(bytes.as_deref());
    if digest != *expected {
        return Err(PolicyEditError::ChangedOnDisk);
    }
    let load = load_policy_bytes(bytes.as_deref());
    if load.status != PolicyStatus::Loaded {
        return Err(PolicyEditError::FileInvalid);
    }
    if let Some(bytes) = &bytes {
        check_known_fields(bytes)?;
    }
    if let Some((class, _)) = toggles.iter().find(|(c, _)| !auto_approvable(*c)) {
        return Err(PolicyEditError::NotAutoApprovable(*class));
    }
    let rules = &load.file.rules;
    if let Some(r) = rules
        .iter()
        .find(|r| r.id.starts_with(UI_PREFIX) && !is_ui_rule(r, r.class))
    {
        return Err(PolicyEditError::ReservedId(r.id.clone()));
    }
    let next = apply_toggles(rules, toggles)?;
    let before = auto_classes(rules);
    let loosened: BTreeSet<_> = auto_classes(&next).difference(&before).copied().collect();
    if confirm_loosen.iter().copied().collect::<BTreeSet<_>>() != loosened {
        return Err(PolicyEditError::LoosenNotConfirmed);
    }
    if next == *rules {
        return Ok(policy_settings_view(path, &load, &digest));
    }
    let file = PolicyFile {
        version: POLICY_FILE_VERSION,
        rules: next,
    };
    let mut new_bytes = serde_json::to_vec_pretty(&file).map_err(|_| PolicyEditError::Write)?;
    new_bytes.push(b'\n');
    let new_load = load_policy_bytes(Some(&new_bytes));
    match &new_load.status {
        PolicyStatus::Loaded => {}
        PolicyStatus::DenyRulesOnly {
            error: PolicyFileError::TooManyRules,
            ..
        } => return Err(PolicyEditError::TooManyRules),
        PolicyStatus::DenyRulesOnly { .. } | PolicyStatus::Ignored { .. } => {
            return Err(PolicyEditError::FileInvalid)
        }
    }
    write_atomic(path, &new_bytes)?;
    Ok(policy_settings_view(
        path,
        &new_load,
        &digest_of(Some(&new_bytes)),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No wildcard arm: a new `PolicyClass` fails to compile here; the schema test below then
    /// fails until the class is in the schema enum and in `AUTO_APPROVABLE` or `OTHER_CLASSES`.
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
    fn auto_and_other_classes_match_the_schema_enum() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/contracts/schema/agentdock.schema.json");
        let schema: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let mut want: Vec<PolicyClass> =
            serde_json::from_value(schema["$defs"]["PolicyClass"]["enum"].clone()).unwrap();
        let mut got: Vec<PolicyClass> = AUTO_APPROVABLE
            .iter()
            .chain(OTHER_CLASSES.iter())
            .copied()
            .collect();
        want.sort_unstable();
        got.sort_unstable();
        assert!(!want.is_empty());
        assert_eq!(got, want);
        let slots: Vec<usize> = got.iter().map(|c| slot(*c)).collect();
        assert_eq!(slots, (0..want.len()).collect::<Vec<_>>());
    }

    #[test]
    fn failed_rename_leaves_file_and_no_tmp() {
        let dir = tempfile::Builder::new()
            .prefix("agent dock 測試-")
            .tempdir()
            .unwrap();
        let path = dir.path().join("policy.json");
        let tmp = dir.path().join("policy.json.tmp");
        std::fs::write(&path, r#"{"version":1,"rules":[]}"#).unwrap();
        let before = std::fs::read(&path).unwrap();
        let (_, digest) = load_with_digest(&path);
        let on = [(PolicyClass::Command, true)];
        let confirm = [PolicyClass::Command];
        FAIL_BEFORE_RENAME.with(|f| f.set(true));
        let result = save_toggles(&path, &on, &digest, &confirm);
        FAIL_BEFORE_RENAME.with(|f| f.set(false));
        assert_eq!(result, Err(PolicyEditError::Write));
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(!tmp.exists());
        save_toggles(&path, &on, &digest, &confirm).unwrap();
        assert_ne!(std::fs::read(&path).unwrap(), before);
    }
}
