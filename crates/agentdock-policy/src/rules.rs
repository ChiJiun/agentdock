//! Host policy rules (P4-3a §4, §5 step 2): the user's rule file `<app data>/policy.json` and the
//! pure decision for one classified operation.
//!
//! - The file is read from the app data directory only, never from a repository or worktree
//!   (stricter than ADR-0002 APR-9: alpha reads no project-level rules at all), so an agent cannot
//!   edit it.
//! - [`requires_user`] classes (P4-2's `user_only()` set plus `config_write`) are never approved by
//!   policy: a file with an `Allow` rule for one is refused at load, and [`decide`] ignores such a
//!   rule if it reaches it anyway.
//! - Any `Ask` path (P4-1) means the user decides; only a `Deny` may settle it without the user.
//! - Only an `Allow` rule of an [`AUTO_APPROVABLE`] class approves anything (P4-7 Q1). An `Allow`
//!   rule of any other class (`git_push`, `pr_write`, `external_write`) is ignored, not an error:
//!   the file's other rules still apply. `created_by_user` no longer changes a decision.

use std::io::{ErrorKind, Read};
use std::path::Path;

use agentdock_core::SessionRole;

use crate::classify::{AutoExclusions, AutoKind, PolicyClass};
use crate::path_scope::ScopeDecision;

/// The rule id of the built-in deny for a path P4-1 refused (`any_deny`).
pub const BUILTIN_PATH_SCOPE: &str = "builtin.path_scope";
/// The rule id of the built-in deny of every request of a `review` session whose class is not
/// `read_only` (P8-3b: the reviewer is read-only; a user `Allow` rule cannot lift it).
pub const BUILTIN_REVIEWER_READ_ONLY: &str = "builtin.reviewer_read_only";
/// The rule id recorded when an `Allow` rule matched but the agent offered no allow option, so
/// the request is denied (P4-3 §5 step 4 "no allow-type option → treat as denied"). Recording
/// the `Allow` rule's id on a denial would misstate what that rule did.
pub const BUILTIN_NO_ALLOW_OPTION: &str = "builtin.no_allow_option";
/// The only classes a policy Allow rule can approve (Q1, P4-7). Order is display order.
pub const AUTO_APPROVABLE: [PolicyClass; 3] = [
    PolicyClass::ReadOnly,
    PolicyClass::WorkspaceEdit,
    PolicyClass::Command,
];

/// A `match` with no wildcard arm: a new `PolicyClass` fails to compile here until it is placed.
pub fn auto_approvable(class: PolicyClass) -> bool {
    match class {
        PolicyClass::ReadOnly | PolicyClass::WorkspaceEdit | PolicyClass::Command => true,
        PolicyClass::ConfigWrite
        | PolicyClass::ExternalWrite
        | PolicyClass::PrWrite
        | PolicyClass::GitPush
        | PolicyClass::WorktreeRemove
        | PolicyClass::BranchDelete
        | PolicyClass::PrMerge
        | PolicyClass::ForcePush
        | PolicyClass::DestructiveCommand
        | PolicyClass::Unclassified => false,
    }
}

/// The only `PolicyFile.version` this build reads.
pub const POLICY_FILE_VERSION: u32 = 1;
/// At most this many rules per file.
pub const MAX_RULES: usize = 64;
/// A larger file is refused before it is parsed.
const MAX_FILE_BYTES: u64 = 256 * 1024;
const RESERVED_PREFIX: &str = "builtin.";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PolicyRule {
    /// `^[a-z0-9_.-]{1,64}$`; the `builtin.` prefix is reserved.
    pub id: String,
    pub class: PolicyClass,
    pub decision: RuleDecision,
    /// Set by the settings UI. NOTE: in alpha the file is hand-written in app data, so this flag is
    /// self-declared and only records intent; the real protection is that the file lives outside
    /// every repo/worktree (agents cannot edit it).
    #[serde(default)]
    pub created_by_user: bool,
}

/// not IPC: `<app data>/policy.json` format only (§5 step 2); no schema enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleDecision {
    Allow,
    Deny,
}

/// not IPC: the `<app data>/policy.json` format. `version` 1; at most [`MAX_RULES`] rules.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PolicyFile {
    pub version: u32,
    pub rules: Vec<PolicyRule>,
}

impl Default for PolicyFile {
    /// What a missing file means: version 1, no rules.
    fn default() -> Self {
        Self {
            version: POLICY_FILE_VERSION,
            rules: Vec::new(),
        }
    }
}

/// not IPC: what [`decide`] returns to the approval engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    Approve { rule_id: String },
    Deny { rule_id: String },
    AskUser,
}

/// The classes no policy may approve: `class.user_only()` (P4-2) or `class == ConfigWrite`.
pub fn requires_user(class: PolicyClass) -> bool {
    class.user_only() || class == PolicyClass::ConfigWrite
}

/// What the path checks of P4-2's `Classification.paths` said, reduced for [`decide`]
/// (host-policy operations pass both false).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PathVerdict {
    pub any_deny: bool,
    pub any_ask: bool,
}

impl PathVerdict {
    /// From **every** entry of `Classification.paths`. The match has no wildcard arm: a new
    /// `ScopeDecision` variant fails to compile here instead of passing as `Allow`.
    pub fn of(paths: &[(String, ScopeDecision)]) -> Self {
        let mut verdict = Self::default();
        for (_, decision) in paths {
            match decision {
                ScopeDecision::Allow(_) => {}
                ScopeDecision::Ask(_) => verdict.any_ask = true,
                ScopeDecision::Deny(_) => verdict.any_deny = true,
            }
        }
        verdict
    }
}

/// Pure. Order: built-in deny (`paths.any_deny` → `Deny{builtin.path_scope}`) → user Deny rules →
/// `requires_user(class)` or `paths.any_ask` → AskUser (no Allow rule is consulted) → user Allow
/// rules, only for an [`auto_approvable`] class (Q1) → AskUser. Invalid file content was already
/// rejected at load.
pub fn decide(class: PolicyClass, paths: PathVerdict, file: &PolicyFile) -> PolicyDecision {
    if paths.any_deny {
        return PolicyDecision::Deny {
            rule_id: BUILTIN_PATH_SCOPE.to_owned(),
        };
    }
    let of_class = |decision: RuleDecision| {
        file.rules
            .iter()
            .filter(move |r| r.class == class && r.decision == decision)
    };
    if let Some(rule) = of_class(RuleDecision::Deny).next() {
        return PolicyDecision::Deny {
            rule_id: rule.id.clone(),
        };
    }
    if requires_user(class) || paths.any_ask {
        return PolicyDecision::AskUser;
    }
    match of_class(RuleDecision::Allow).find(|_| auto_approvable(class)) {
        Some(rule) => PolicyDecision::Approve {
            rule_id: rule.id.clone(),
        },
        None => PolicyDecision::AskUser,
    }
}

/// P4-7 PR 3b. Non-loosening like `tier::tighten`: only `Approve` can change, and only to
/// `AskUser`. `Approve` stands only for the (class, kind) pairs (ReadOnly, Read | Search | Think |
/// Execute), (WorkspaceEdit, Edit), (Command, Execute) when the class has no flag: ReadOnly needs
/// `!runs_git && !secret_read` (Q6, Q11), Command `!runs_git` (Q10; `kind: fetch` is
/// `AutoKind::Other`), WorkspaceEdit `!delete_or_move` (Q12); every class needs
/// `!diff_not_allowed` (review of #254).
pub fn exclude_from_auto(
    decision: PolicyDecision,
    class: PolicyClass,
    ex: &AutoExclusions,
) -> PolicyDecision {
    match decision {
        PolicyDecision::Approve { .. } if !auto_stands(class, ex) => PolicyDecision::AskUser,
        other => other,
    }
}

/// Both `match`es have no wildcard arm: a new class or kind fails to compile until placed.
fn auto_stands(class: PolicyClass, ex: &AutoExclusions) -> bool {
    use AutoKind as K;
    let listed = |read: bool, edit: bool, execute: bool| match ex.kind {
        K::Read | K::Search | K::Think => read,
        K::Edit => edit,
        K::Execute => execute,
        K::Other => false,
    };
    if ex.diff_not_allowed {
        return false;
    }
    match class {
        PolicyClass::ReadOnly => listed(true, false, true) && !ex.runs_git && !ex.secret_read,
        PolicyClass::WorkspaceEdit => listed(false, true, false) && !ex.delete_or_move,
        PolicyClass::Command => listed(false, false, true) && !ex.runs_git,
        PolicyClass::ConfigWrite
        | PolicyClass::ExternalWrite
        | PolicyClass::PrWrite
        | PolicyClass::GitPush
        | PolicyClass::WorktreeRemove
        | PolicyClass::BranchDelete
        | PolicyClass::PrMerge
        | PolicyClass::ForcePush
        | PolicyClass::DestructiveCommand
        | PolicyClass::Unclassified => false,
    }
}

/// [`decide`] for a `review` session (P8-3b): a request whose class is not `read_only` is denied
/// before any user rule or path check is consulted. An allow-list, not a list of denied classes:
/// a class added later is denied for a reviewer until someone decides otherwise. A `read_only`
/// request goes through [`decide`] unchanged, unless `ex.diff_not_allowed`: then it is denied
/// as well (review of #256). After #254 a diff path went through every location check, so any
/// reason that makes a location unclassified (for example P4-1 not allowing it, protected
/// configuration, a leading `~` or braces, a path too long or too deep, too many paths, or for
/// read and search a path that cannot be inspected) made such a request `unclassified`, so
/// denied; now any diff under a kind other than edit is denied, which is stricter.
pub fn decide_reviewer(
    class: PolicyClass,
    paths: PathVerdict,
    ex: &AutoExclusions,
    file: &PolicyFile,
) -> PolicyDecision {
    if class != PolicyClass::ReadOnly || ex.diff_not_allowed {
        return PolicyDecision::Deny {
            rule_id: BUILTIN_REVIEWER_READ_ONLY.to_owned(),
        };
    }
    decide(class, paths, file)
}

/// not IPC: the session has no known role, so no decision can be made for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoleUnknown;

/// Picks [`decide_reviewer`] or [`decide`] by the session's role. `None` (the role could not be
/// read) is an error, never the ordinary [`decide`]: the caller refuses the request unrecorded.
/// The match has no wildcard arm: a new `SessionRole` fails to compile here until it is placed.
pub fn decide_for_role(
    role: Option<SessionRole>,
    class: PolicyClass,
    paths: PathVerdict,
    ex: &AutoExclusions,
    file: &PolicyFile,
) -> Result<PolicyDecision, RoleUnknown> {
    match role {
        None => Err(RoleUnknown),
        Some(SessionRole::Review) => Ok(decide_reviewer(class, paths, ex, file)),
        Some(
            SessionRole::Primary
            | SessionRole::Implementation
            | SessionRole::Repair
            | SessionRole::Explore
            | SessionRole::Subtask,
        ) => Ok(decide(class, paths, file)),
    }
}

/// not IPC: returned by [`load_policy_file`] only (the checks of §5 step 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyFileError {
    /// The I/O error kind (never the path or the content).
    Io(String),
    /// Where the JSON is malformed (category, line, column), never the content.
    Parse(String),
    Version(u32),
    TooManyRules,
    BadId(String),
    DuplicateId(String),
    ReservedPrefix(String),
    AllowForUserOnlyClass {
        rule_id: String,
    },
}

/// A rule id as shown in a message: escaped and cut to the id length limit (an id that failed
/// the format check may be anything).
fn shown(id: &str) -> String {
    id.chars().take(64).flat_map(char::escape_debug).collect()
}

impl std::fmt::Display for PolicyFileError {
    /// Names the file and the rule id, never the file's contents.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(kind) => write!(f, "policy.json could not be read: {kind}"),
            Self::Parse(at) => write!(f, "policy.json is not a valid policy file: {at}"),
            Self::Version(v) => write!(
                f,
                "policy.json has version {v}; this build reads version {POLICY_FILE_VERSION}"
            ),
            Self::TooManyRules => write!(f, "policy.json has more than {MAX_RULES} rules"),
            Self::BadId(id) => write!(
                f,
                "policy.json: rule id \"{}\" is not ^[a-z0-9_.-]{{1,64}}$",
                shown(id)
            ),
            Self::DuplicateId(id) => {
                write!(f, "policy.json: rule id \"{}\" is used twice", shown(id))
            }
            Self::ReservedPrefix(id) => write!(
                f,
                "policy.json: rule id \"{}\" uses the reserved prefix {RESERVED_PREFIX}",
                shown(id)
            ),
            Self::AllowForUserOnlyClass { rule_id } => write!(
                f,
                "policy.json: rule \"{}\" allows a class only the user may approve",
                shown(rule_id)
            ),
        }
    }
}

impl std::error::Error for PolicyFileError {}

/// Missing → empty rules. Rejects (besides the §5 step 2 checks: version, rule count, id format,
/// unique ids, reserved `builtin.` prefix) any `Allow` rule whose class [`requires_user`]
/// (`PolicyFileError::AllowForUserOnlyClass { rule_id }`): such a file is an error, never
/// silently trimmed. [`load_policy`] is what the approval engine uses.
pub fn load_policy_file(path: &Path) -> Result<PolicyFile, PolicyFileError> {
    let Some(bytes) = read_policy_bytes(path)? else {
        return Ok(PolicyFile::default());
    };
    let parsed: PolicyFile = serde_json::from_slice(&bytes).map_err(|e| parse_error(&e))?;
    validate(&parsed)?;
    Ok(parsed)
}

/// What [`load_policy`] made of `<app data>/policy.json` (not IPC yet: P4-4 shows it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyStatus {
    /// The file is valid, or there is none.
    Loaded,
    /// Valid JSON that [`load_policy_file`] refuses: only its well-formed `Deny` rules apply
    /// (`deny_rules` of them) and every `Allow` rule is ignored, so the result is never less
    /// strict than what the user wrote.
    DenyRulesOnly {
        error: PolicyFileError,
        deny_rules: usize,
    },
    /// Unreadable, too large or not JSON: no rule applies, every request goes to the user (a
    /// `Deny` rule of the file is lost too).
    Ignored { error: PolicyFileError },
}

/// The rules the approval engine applies, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyLoad {
    pub file: PolicyFile,
    pub status: PolicyStatus,
}

/// [`load_policy_file`] for the approval engine: an invalid file does not turn into "no rules"
/// when its `Deny` rules can still be read (see [`PolicyStatus`]).
pub fn load_policy(path: &Path) -> PolicyLoad {
    match read_policy_bytes(path) {
        Ok(bytes) => load_policy_bytes(bytes.as_deref()),
        Err(error) => ignored_load(error),
    }
}

/// [`load_policy`] minus the read, so one read can feed both a digest and the load (P4-7 PR 2a).
/// `None` = no file.
pub(crate) fn load_policy_bytes(bytes: Option<&[u8]>) -> PolicyLoad {
    let Some(bytes) = bytes else {
        return PolicyLoad {
            file: PolicyFile::default(),
            status: PolicyStatus::Loaded,
        };
    };
    let error = match serde_json::from_slice::<PolicyFile>(bytes) {
        Ok(file) => match validate(&file) {
            Ok(()) => {
                return PolicyLoad {
                    file,
                    status: PolicyStatus::Loaded,
                }
            }
            Err(error) => error,
        },
        Err(e) => parse_error(&e),
    };
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(bytes) else {
        return ignored_load(error);
    };
    let rules: Vec<PolicyRule> = json
        .get("rules")
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|rule| serde_json::from_value::<PolicyRule>(rule.clone()).ok())
        .filter(|rule| rule.decision == RuleDecision::Deny && usable_id(&rule.id))
        .collect();
    PolicyLoad {
        status: PolicyStatus::DenyRulesOnly {
            error,
            deny_rules: rules.len(),
        },
        file: PolicyFile {
            version: POLICY_FILE_VERSION,
            rules,
        },
    }
}

pub(crate) fn ignored_load(error: PolicyFileError) -> PolicyLoad {
    PolicyLoad {
        file: PolicyFile::default(),
        status: PolicyStatus::Ignored { error },
    }
}

/// `None` when the file does not exist.
pub(crate) fn read_policy_bytes(path: &Path) -> Result<Option<Vec<u8>>, PolicyFileError> {
    let io = |e: std::io::Error| PolicyFileError::Io(e.kind().to_string());
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io(e)),
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(io)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(PolicyFileError::Parse(format!(
            "larger than {MAX_FILE_BYTES} bytes"
        )));
    }
    Ok(Some(bytes))
}

fn parse_error(e: &serde_json::Error) -> PolicyFileError {
    PolicyFileError::Parse(format!(
        "{:?} error at line {} column {}",
        e.classify(),
        e.line(),
        e.column()
    ))
}

/// `^[a-z0-9_.-]{1,64}$` without the reserved `builtin.` prefix.
fn usable_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b))
        && !id.starts_with(RESERVED_PREFIX)
}

fn validate(file: &PolicyFile) -> Result<(), PolicyFileError> {
    if file.version != POLICY_FILE_VERSION {
        return Err(PolicyFileError::Version(file.version));
    }
    if file.rules.len() > MAX_RULES {
        return Err(PolicyFileError::TooManyRules);
    }
    let mut seen = std::collections::BTreeSet::new();
    for rule in &file.rules {
        let id = &rule.id;
        let well_formed = (1..=64).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b));
        if !well_formed {
            return Err(PolicyFileError::BadId(id.clone()));
        }
        if id.starts_with(RESERVED_PREFIX) {
            return Err(PolicyFileError::ReservedPrefix(id.clone()));
        }
        if !seen.insert(id.as_str()) {
            return Err(PolicyFileError::DuplicateId(id.clone()));
        }
        if rule.decision == RuleDecision::Allow && requires_user(rule.class) {
            return Err(PolicyFileError::AllowForUserOnlyClass {
                rule_id: id.clone(),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every class, from the schema's `$defs.PolicyClass.enum` (the authority), in slot order.
    fn all() -> Vec<PolicyClass> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/contracts/schema/agentdock.schema.json");
        let schema: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let mut classes: Vec<PolicyClass> =
            serde_json::from_value(schema["$defs"]["PolicyClass"]["enum"].clone()).unwrap();
        classes.sort_by_key(|c| slot(*c));
        classes
    }

    /// The position of `class` in [`all`]. The match has no wildcard arm: a new `PolicyClass`
    /// fails to compile here; `all_lists_every_class_once_in_order` then fails until the schema
    /// enum and this match agree.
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
    fn auto_approvable_is_exactly_three() {
        let all = all();
        let distinct: std::collections::BTreeSet<_> = all.iter().copied().collect();
        assert_eq!(distinct.len(), all.len());
        let allowed: Vec<_> = all
            .iter()
            .copied()
            .filter(|c| auto_approvable(*c))
            .collect();
        assert_eq!(allowed, AUTO_APPROVABLE.to_vec());
        assert_eq!(
            AUTO_APPROVABLE,
            [
                PolicyClass::ReadOnly,
                PolicyClass::WorkspaceEdit,
                PolicyClass::Command
            ]
        );
    }

    /// Every `AutoKind`; the match has no wildcard arm, so a new kind fails to compile here.
    fn all_kinds() -> Vec<AutoKind> {
        let kinds = vec![
            AutoKind::Read,
            AutoKind::Search,
            AutoKind::Think,
            AutoKind::Edit,
            AutoKind::Execute,
            AutoKind::Other,
        ];
        for k in &kinds {
            match k {
                AutoKind::Read
                | AutoKind::Search
                | AutoKind::Think
                | AutoKind::Edit
                | AutoKind::Execute
                | AutoKind::Other => {}
            }
        }
        kinds
    }

    /// P4-7 §6 PR 3b. The oracle is written out as data, not as a copy of `auto_stands`.
    #[test]
    fn exclude_from_auto_table() {
        use AutoKind as K;
        use PolicyClass as C;
        const PAIRS: &[(C, K)] = &[
            (C::ReadOnly, K::Read),
            (C::ReadOnly, K::Search),
            (C::ReadOnly, K::Think),
            (C::ReadOnly, K::Execute),
            (C::WorkspaceEdit, K::Edit),
            (C::Command, K::Execute),
        ];
        // (class, flag) pairs that turn an Approve into AskUser.
        const BLOCKING: &[(C, &str)] = &[
            (C::ReadOnly, "runs_git"),
            (C::ReadOnly, "secret_read"),
            (C::Command, "runs_git"),
            (C::WorkspaceEdit, "delete_or_move"),
            (C::ReadOnly, "diff_not_allowed"),
            (C::Command, "diff_not_allowed"),
            (C::WorkspaceEdit, "diff_not_allowed"),
        ];
        let (classes, kinds) = (all(), all_kinds());
        assert_eq!(classes.len(), 13);
        assert_eq!(kinds.len(), 6);
        let approve = || PolicyDecision::Approve {
            rule_id: "ui.auto.x".to_owned(),
        };
        let deny = PolicyDecision::Deny {
            rule_id: "r".to_owned(),
        };
        let mut approved = std::collections::BTreeSet::new();
        for &class in &classes {
            for &kind in &kinds {
                for flag in [
                    "",
                    "runs_git",
                    "delete_or_move",
                    "secret_read",
                    "diff_not_allowed",
                ] {
                    let ex = AutoExclusions {
                        kind,
                        runs_git: flag == "runs_git",
                        delete_or_move: flag == "delete_or_move",
                        secret_read: flag == "secret_read",
                        diff_not_allowed: flag == "diff_not_allowed",
                    };
                    let stands =
                        PAIRS.contains(&(class, kind)) && !BLOCKING.contains(&(class, flag));
                    let want = if stands {
                        approve()
                    } else {
                        PolicyDecision::AskUser
                    };
                    let case = format!("{class:?} {kind:?} {flag:?}");
                    assert_eq!(exclude_from_auto(approve(), class, &ex), want, "{case}");
                    assert_eq!(exclude_from_auto(deny.clone(), class, &ex), deny, "{case}");
                    assert_eq!(
                        exclude_from_auto(PolicyDecision::AskUser, class, &ex),
                        PolicyDecision::AskUser,
                        "{case}"
                    );
                    if stands {
                        approved.insert(slot(class));
                    }
                }
            }
        }
        // Precondition: each auto-approvable class approves at least once (not vacuous).
        let expected: std::collections::BTreeSet<_> =
            AUTO_APPROVABLE.iter().map(|c| slot(*c)).collect();
        assert_eq!(approved, expected);
        let ex = |kind, runs_git, delete_or_move| AutoExclusions {
            kind,
            runs_git,
            delete_or_move,
            secret_read: false,
            diff_not_allowed: false,
        };
        let ask = PolicyDecision::AskUser;
        assert_eq!(
            exclude_from_auto(approve(), C::Command, &ex(K::Execute, true, false)),
            ask
        );
        assert_eq!(
            exclude_from_auto(approve(), C::Command, &ex(K::Other, false, false)),
            ask
        );
        assert_eq!(
            exclude_from_auto(approve(), C::WorkspaceEdit, &ex(K::Edit, false, true)),
            ask
        );
        assert_eq!(
            exclude_from_auto(approve(), C::ReadOnly, &ex(K::Execute, false, false)),
            approve()
        );
        assert_eq!(AutoExclusions::default().kind, K::Other);
    }

    #[test]
    fn all_lists_every_class_once_in_order() {
        let all = all();
        assert!(!all.is_empty());
        for (i, class) in all.iter().enumerate() {
            assert_eq!(slot(*class), i, "{class:?}");
        }
    }

    fn rule(id: &str, class: PolicyClass, decision: RuleDecision) -> PolicyRule {
        PolicyRule {
            id: id.into(),
            class,
            decision,
            created_by_user: true,
        }
    }

    fn file(rules: Vec<PolicyRule>) -> PolicyFile {
        PolicyFile { version: 1, rules }
    }

    const NO_PATHS: PathVerdict = PathVerdict {
        any_deny: false,
        any_ask: false,
    };

    const NO_EX: AutoExclusions = AutoExclusions {
        kind: AutoKind::Other,
        runs_git: false,
        delete_or_move: false,
        secret_read: false,
        diff_not_allowed: false,
    };

    /// A directory whose name has a space and CJK characters (CONVENTIONS §5).
    fn write_file(json: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::Builder::new()
            .prefix("agent dock 測試-")
            .tempdir()
            .unwrap();
        let path = dir.path().join("policy.json");
        std::fs::write(&path, json).unwrap();
        (dir, path)
    }

    #[test]
    fn user_only_classes_never_auto_approved() {
        let user_only = [
            PolicyClass::PrMerge,
            PolicyClass::ForcePush,
            PolicyClass::BranchDelete,
            PolicyClass::WorktreeRemove,
            PolicyClass::DestructiveCommand,
            PolicyClass::Unclassified,
            PolicyClass::ConfigWrite,
        ];
        // Built in the test, not loaded: `load_policy_file` would refuse it.
        let allow_all = file(
            user_only
                .iter()
                .enumerate()
                .map(|(i, c)| rule(&format!("allow-{i}"), *c, RuleDecision::Allow))
                .collect(),
        );
        for class in user_only {
            assert_eq!(
                decide(class, NO_PATHS, &allow_all),
                PolicyDecision::AskUser,
                "{class:?}"
            );
        }
        let required: Vec<PolicyClass> = all().into_iter().filter(|c| requires_user(*c)).collect();
        let mut want = user_only.to_vec();
        want.sort();
        assert_eq!(required, want);
    }

    #[test]
    fn allow_rule_for_user_only_class_rejected_at_load() {
        for class in ["config_write", "destructive_command", "unclassified"] {
            let (_dir, path) = write_file(&format!(
                r#"{{"version":1,"rules":[{{"id":"r1","class":"{class}","decision":"allow","created_by_user":true}}]}}"#
            ));
            assert_eq!(
                load_policy_file(&path),
                Err(PolicyFileError::AllowForUserOnlyClass {
                    rule_id: "r1".into()
                }),
                "{class}"
            );
            let (_dir, path) = write_file(&format!(
                r#"{{"version":1,"rules":[{{"id":"r1","class":"{class}","decision":"deny"}}]}}"#
            ));
            let loaded = load_policy_file(&path).unwrap();
            assert_eq!(loaded.rules.len(), 1, "{class}");
            assert_eq!(loaded.rules[0].decision, RuleDecision::Deny);
        }
    }

    #[test]
    fn path_ask_never_auto_approved() {
        let ask = PathVerdict {
            any_deny: false,
            any_ask: true,
        };
        let allow = file(vec![rule(
            "allow-edit",
            PolicyClass::WorkspaceEdit,
            RuleDecision::Allow,
        )]);
        assert_eq!(
            decide(PolicyClass::WorkspaceEdit, ask, &allow),
            PolicyDecision::AskUser
        );
        let deny = file(vec![rule(
            "deny-edit",
            PolicyClass::WorkspaceEdit,
            RuleDecision::Deny,
        )]);
        assert_eq!(
            decide(PolicyClass::WorkspaceEdit, ask, &deny),
            PolicyDecision::Deny {
                rule_id: "deny-edit".into()
            }
        );
        let both = PathVerdict {
            any_deny: true,
            any_ask: true,
        };
        assert_eq!(
            decide(PolicyClass::WorkspaceEdit, both, &allow),
            PolicyDecision::Deny {
                rule_id: BUILTIN_PATH_SCOPE.into()
            }
        );
    }

    /// Q1 (P4-7 PR 3a): an Allow rule outside [`AUTO_APPROVABLE`] approves nothing, whether or
    /// not the user made it and at every tier (tier 2 is where `tighten` changes nothing); its
    /// class's Deny rule still denies. Replaces `git_push_allow_requires_created_by_user`.
    #[test]
    fn allow_outside_allow_list_never_approves() {
        use crate::tier::tighten;
        use agentdock_core::payload::project::PolicyTier;
        let tiers = [
            PolicyTier::Tier0,
            PolicyTier::Tier1,
            PolicyTier::Tier2,
            PolicyTier::Tier3,
            PolicyTier::Tier4,
        ];
        let shape = |class, by_user| {
            let mut r = rule("mine", class, RuleDecision::Allow);
            r.created_by_user = by_user;
            file(vec![r])
        };
        // Precondition: the same file shape approves an allow-list class, so the rule is read.
        for by_user in [true, false] {
            assert_eq!(
                tighten(
                    decide(
                        PolicyClass::Command,
                        NO_PATHS,
                        &shape(PolicyClass::Command, by_user)
                    ),
                    PolicyClass::Command,
                    PolicyTier::Tier2
                ),
                PolicyDecision::Approve {
                    rule_id: "mine".into()
                }
            );
        }
        let mut seen = 0;
        for class in [
            PolicyClass::GitPush,
            PolicyClass::PrWrite,
            PolicyClass::ExternalWrite,
        ] {
            assert!(!requires_user(class), "{class:?} reaches the Allow lookup");
            for by_user in [true, false] {
                let f = shape(class, by_user);
                assert_eq!(decide(class, NO_PATHS, &f), PolicyDecision::AskUser);
                for tier in tiers {
                    let got = tighten(decide(class, NO_PATHS, &f), class, tier);
                    assert_eq!(got, PolicyDecision::AskUser, "{class:?} {by_user} {tier:?}");
                    seen += 1;
                }
            }
            let deny = file(vec![rule("no", class, RuleDecision::Deny)]);
            assert_eq!(
                decide(class, NO_PATHS, &deny),
                PolicyDecision::Deny {
                    rule_id: "no".into()
                }
            );
        }
        assert_eq!(seen, 3 * 2 * tiers.len());
        for class in all() {
            let f = shape(class, true);
            let approves = matches!(decide(class, NO_PATHS, &f), PolicyDecision::Approve { .. });
            assert_eq!(approves, auto_approvable(class), "{class:?}");
        }
    }

    #[test]
    fn deny_rule_wins_over_allow() {
        for rules in [
            vec![
                rule("a", PolicyClass::Command, RuleDecision::Allow),
                rule("d", PolicyClass::Command, RuleDecision::Deny),
            ],
            vec![
                rule("d", PolicyClass::Command, RuleDecision::Deny),
                rule("a", PolicyClass::Command, RuleDecision::Allow),
            ],
        ] {
            assert_eq!(
                decide(PolicyClass::Command, NO_PATHS, &file(rules)),
                PolicyDecision::Deny {
                    rule_id: "d".into()
                }
            );
        }
    }

    #[test]
    fn path_denied_is_builtin_deny() {
        let denied = PathVerdict {
            any_deny: true,
            any_ask: false,
        };
        let allow = file(vec![rule(
            "allow-read",
            PolicyClass::ReadOnly,
            RuleDecision::Allow,
        )]);
        assert_eq!(
            decide(PolicyClass::ReadOnly, denied, &allow),
            PolicyDecision::Deny {
                rule_id: BUILTIN_PATH_SCOPE.into()
            }
        );
    }

    #[test]
    fn default_is_ask() {
        for class in all() {
            assert_eq!(
                decide(class, NO_PATHS, &PolicyFile::default()),
                PolicyDecision::AskUser,
                "{class:?}"
            );
        }
        let dir = tempfile::Builder::new()
            .prefix("agent dock 測試-")
            .tempdir()
            .unwrap();
        assert_eq!(
            load_policy_file(&dir.path().join("policy.json")),
            Ok(PolicyFile::default())
        );
    }

    #[test]
    fn builtin_prefix_rejected_in_file() {
        let (_dir, path) = write_file(
            r#"{"version":1,"rules":[{"id":"builtin.x","class":"read_only","decision":"deny"}]}"#,
        );
        assert_eq!(
            load_policy_file(&path),
            Err(PolicyFileError::ReservedPrefix("builtin.x".into()))
        );
        for (json, want) in [
            (
                r#"{"version":2,"rules":[]}"#.to_owned(),
                PolicyFileError::Version(2),
            ),
            (
                r#"{"version":1,"rules":[{"id":"Bad Id","class":"read_only","decision":"deny"}]}"#
                    .to_owned(),
                PolicyFileError::BadId("Bad Id".into()),
            ),
            (
                r#"{"version":1,"rules":[{"id":"a","class":"read_only","decision":"deny"},{"id":"a","class":"command","decision":"deny"}]}"#
                    .to_owned(),
                PolicyFileError::DuplicateId("a".into()),
            ),
            (
                format!(
                    r#"{{"version":1,"rules":[{}]}}"#,
                    (0..=MAX_RULES)
                        .map(|i| format!(r#"{{"id":"r{i}","class":"read_only","decision":"deny"}}"#))
                        .collect::<Vec<_>>()
                        .join(",")
                ),
                PolicyFileError::TooManyRules,
            ),
        ] {
            let (_dir, path) = write_file(&json);
            assert_eq!(load_policy_file(&path), Err(want));
        }
        // A parse error names where, never what: the unknown class text is not echoed.
        let (_dir, path) = write_file(
            r#"{"version":1,"rules":[{"id":"a","class":"sekrit_value","decision":"deny"}]}"#,
        );
        let err = load_policy_file(&path).unwrap_err();
        assert!(matches!(err, PolicyFileError::Parse(_)), "{err:?}");
        assert!(!err.to_string().contains("sekrit_value"), "{err}");
    }

    /// Round 2 (owner decision): an invalid file keeps only its usable Deny rules; a file that is
    /// not JSON applies no rule; both say why. Never less strict than the file the user wrote.
    #[test]
    fn invalid_policy_keeps_only_usable_deny_rules() {
        let dir = tempfile::Builder::new()
            .prefix("agent dock 測試-")
            .tempdir()
            .unwrap();
        let missing = load_policy(&dir.path().join("policy.json"));
        assert_eq!(missing.status, PolicyStatus::Loaded);
        assert_eq!(missing.file, PolicyFile::default());

        let (_dir, path) = write_file(
            r#"{"version":1,"rules":[{"id":"allow-cmd","class":"command","decision":"allow"},{"id":"deny-push","class":"git_push","decision":"deny"}]}"#,
        );
        let valid = load_policy(&path);
        assert_eq!(valid.status, PolicyStatus::Loaded);
        assert_eq!(Ok(valid.file), load_policy_file(&path));

        // Fails validation (an Allow for a user-only class): every Allow rule goes, every usable
        // Deny rule stays; a Deny rule with a bad id, a reserved id or an unknown class goes too.
        let (_dir, path) = write_file(
            r#"{"version":1,"rules":[
                {"id":"allow-merge","class":"pr_merge","decision":"allow"},
                {"id":"allow-cmd","class":"command","decision":"allow"},
                {"id":"deny-push","class":"git_push","decision":"deny"},
                {"id":"Bad Id","class":"command","decision":"deny"},
                {"id":"builtin.x","class":"command","decision":"deny"},
                {"id":"deny-future","class":"some_future_class","decision":"deny"},
                {"id":"deny-edit","class":"workspace_edit","decision":"deny"}]}"#,
        );
        let load = load_policy(&path);
        assert!(
            matches!(
                &load.status,
                PolicyStatus::DenyRulesOnly {
                    error: PolicyFileError::Parse(_),
                    deny_rules: 2,
                }
            ),
            "{:?}",
            load.status
        );
        let kept: Vec<&str> = load.file.rules.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(kept, ["deny-push", "deny-edit"]);
        assert_eq!(
            decide(PolicyClass::Command, NO_PATHS, &load.file),
            PolicyDecision::AskUser,
            "an Allow rule of an invalid file applied"
        );
        assert_eq!(
            decide(PolicyClass::GitPush, NO_PATHS, &load.file),
            PolicyDecision::Deny {
                rule_id: "deny-push".into()
            }
        );

        // Parses, fails `validate` only: the validation error is reported.
        let (_dir, path) = write_file(
            r#"{"version":2,"rules":[{"id":"a","class":"command","decision":"allow"},{"id":"b","class":"command","decision":"deny"}]}"#,
        );
        let load = load_policy(&path);
        assert_eq!(
            load.status,
            PolicyStatus::DenyRulesOnly {
                error: PolicyFileError::Version(2),
                deny_rules: 1,
            }
        );

        // Not JSON: nothing applies.
        let (_dir, path) = write_file(r#"{"version":1,"rules":[{"id":"b","#);
        let load = load_policy(&path);
        assert!(
            matches!(
                &load.status,
                PolicyStatus::Ignored {
                    error: PolicyFileError::Parse(_)
                }
            ),
            "{:?}",
            load.status
        );
        assert_eq!(load.file, PolicyFile::default());
    }

    #[test]
    fn decide_reviewer_denies_every_non_read_only_class() {
        let deny = PolicyDecision::Deny {
            rule_id: BUILTIN_REVIEWER_READ_ONLY.to_owned(),
        };
        // A user rule that allows the class (built in the test: the loader refuses some), and
        // another that denies it, cannot change the reviewer's built-in deny.
        let all = all();
        let allow_all = file(
            all.iter()
                .enumerate()
                .map(|(i, c)| rule(&format!("allow-{i}"), *c, RuleDecision::Allow))
                .collect(),
        );
        let mut seen = 0;
        for class in all.iter().copied() {
            for paths in [
                NO_PATHS,
                PathVerdict {
                    any_deny: true,
                    any_ask: false,
                },
                PathVerdict {
                    any_deny: false,
                    any_ask: true,
                },
            ] {
                for f in [&PolicyFile::default(), &allow_all] {
                    let got = decide_reviewer(class, paths, &NO_EX, f);
                    if class == PolicyClass::ReadOnly {
                        assert_eq!(got, decide(class, paths, f), "{class:?} {paths:?}");
                    } else {
                        seen += 1;
                        assert_eq!(got, deny, "{class:?} {paths:?}");
                    }
                }
            }
        }
        // The loop reached every non-read_only class (x 3 path verdicts x 2 files).
        assert_eq!(seen, (all.len() - 1) * 3 * 2);
    }

    #[test]
    fn decide_reviewer_read_only_follows_the_ordinary_rules() {
        let allow = file(vec![rule(
            "allow-read",
            PolicyClass::ReadOnly,
            RuleDecision::Allow,
        )]);
        assert_eq!(
            decide_reviewer(PolicyClass::ReadOnly, NO_PATHS, &NO_EX, &allow),
            PolicyDecision::Approve {
                rule_id: "allow-read".into()
            }
        );
        assert_eq!(
            decide_reviewer(
                PolicyClass::ReadOnly,
                NO_PATHS,
                &NO_EX,
                &PolicyFile::default()
            ),
            PolicyDecision::AskUser
        );
        assert_eq!(
            decide_reviewer(
                PolicyClass::ReadOnly,
                PathVerdict {
                    any_deny: true,
                    any_ask: false
                },
                &NO_EX,
                &allow
            ),
            PolicyDecision::Deny {
                rule_id: BUILTIN_PATH_SCOPE.into()
            }
        );
    }

    #[test]
    fn unknown_role_refused() {
        let allow_all = file(vec![rule(
            "allow-read",
            PolicyClass::ReadOnly,
            RuleDecision::Allow,
        )]);
        assert_eq!(
            decide_for_role(None, PolicyClass::ReadOnly, NO_PATHS, &NO_EX, &allow_all),
            Err(RoleUnknown)
        );
        assert_eq!(
            decide_for_role(
                None,
                PolicyClass::WorkspaceEdit,
                NO_PATHS,
                &NO_EX,
                &allow_all
            ),
            Err(RoleUnknown)
        );
    }

    #[test]
    fn role_picks_the_reviewer_rule_only_for_review() {
        let edit_allowed = file(vec![rule(
            "allow-edit",
            PolicyClass::WorkspaceEdit,
            RuleDecision::Allow,
        )]);
        let by = |role| {
            decide_for_role(
                Some(role),
                PolicyClass::WorkspaceEdit,
                NO_PATHS,
                &NO_EX,
                &edit_allowed,
            )
        };
        assert_eq!(
            by(SessionRole::Review),
            Ok(PolicyDecision::Deny {
                rule_id: BUILTIN_REVIEWER_READ_ONLY.into()
            })
        );
        for role in [
            SessionRole::Primary,
            SessionRole::Implementation,
            SessionRole::Repair,
            SessionRole::Explore,
            SessionRole::Subtask,
        ] {
            assert_eq!(
                by(role),
                Ok(PolicyDecision::Approve {
                    rule_id: "allow-edit".into()
                }),
                "{role:?}"
            );
        }
    }

    /// Review of #256: a reviewer's `read_only` request with `diff_not_allowed` is denied; other
    /// roles decide as before (`exclude_from_auto` asks later).
    #[test]
    fn reviewer_denies_diff_not_allowed() {
        let allow_read = file(vec![rule(
            "allow-read",
            PolicyClass::ReadOnly,
            RuleDecision::Allow,
        )]);
        let flagged = AutoExclusions {
            diff_not_allowed: true,
            ..NO_EX
        };
        let by = |role, ex: &AutoExclusions| {
            decide_for_role(Some(role), PolicyClass::ReadOnly, NO_PATHS, ex, &allow_read)
        };
        let approve = Ok(PolicyDecision::Approve {
            rule_id: "allow-read".into(),
        });
        // Precondition: without the flag the reviewer's read is approved by the rule.
        assert_eq!(by(SessionRole::Review, &NO_EX), approve);
        assert_eq!(
            by(SessionRole::Review, &flagged),
            Ok(PolicyDecision::Deny {
                rule_id: BUILTIN_REVIEWER_READ_ONLY.into()
            })
        );
        assert_eq!(by(SessionRole::Primary, &flagged), approve);
    }
}
