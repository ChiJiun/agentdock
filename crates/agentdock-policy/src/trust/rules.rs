//! Detection rules of the workspace trust gate (P3-9 §4): versioned data, never code.
//!
//! The built-in rules are compiled in (`builtin_rules.json`). The user may **add** rules in
//! `<app data>/trust-rules.json` (same format); a user rule can never remove or replace a built-in
//! rule (built-in ids are reserved by their `builtin.` prefix). An invalid user file is an error,
//! never silently dropped: the user added those rules to be asked about more files.

use std::collections::BTreeSet;
use std::io::{ErrorKind, Read};
use std::path::Path;

use crate::trust::scan::ScanRoot;

/// What a detected file can make the agent do (IPC-only: `DetectedConfig.effects`; every value is
/// in `src-tauri/tests/fixtures/ipc/trust_view.json` `values.effects`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustEffect {
    Hooks,
    McpServers,
    Permissions,
    AgentSettings,
    Instructions,
}

/// not IPC: rules file format only.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    File,
    Dir,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TrustRule {
    /// `^[a-z0-9_.-]{1,64}$`; the `builtin.` prefix only in the built-in file.
    pub id: String,
    /// not IPC: rules file format; "claude" | "codex" | "gemini" | "grok" | free text, <= 40 chars.
    pub agent: String,
    /// Relative, `/` separators, no `..`, no leading `/`, <= 200 chars.
    pub path: String,
    pub kind: EntryKind,
    pub effects: Vec<TrustEffect>,
    /// URL of the vendor doc that says the agent reads this path, <= 400 chars.
    pub source: String,
    /// Which roots to scan for this rule. Absent = both. The three `builtin.instructions.` rules
    /// use `["main_checkout"]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roots: Option<Vec<ScanRoot>>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TrustRules {
    pub version: u32,
    /// <= [`MAX_RULES`] (built-in and user rules together).
    pub rules: Vec<TrustRule>,
}

/// not IPC: `TrustGate` turns it into `TrustError::Store`, whose message names the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustRulesError {
    /// The error kind only.
    Io(String),
    /// Line and column only (a serde message can quote the file's values).
    Parse(String),
    TooManyRules,
    BuiltinId(String),
    DuplicateId(String),
    /// The id of the rule whose `path` is invalid.
    InvalidPath(String),
    /// A rule whose `id`, `agent` or `source` breaks its limits: names the rule's position and
    /// field, never the value (the id itself may be the invalid value).
    InvalidRule(String),
}

impl std::fmt::Display for TrustRulesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(kind) => write!(f, "cannot read the rules file ({kind})"),
            Self::Parse(at) => write!(f, "the rules file is not valid ({at})"),
            Self::TooManyRules => write!(f, "more than {MAX_RULES} rules"),
            Self::BuiltinId(id) => write!(f, "rule {id}: the builtin. prefix is reserved"),
            Self::DuplicateId(id) => write!(f, "rule {id}: duplicate id"),
            Self::InvalidPath(id) => write!(f, "rule {id}: invalid path"),
            Self::InvalidRule(what) => write!(f, "{what}"),
        }
    }
}

impl std::error::Error for TrustRulesError {}

/// Upper limit of built-in plus user rules.
pub const MAX_RULES: usize = 128;
/// A user rules file larger than this is refused (it would be far above [`MAX_RULES`]).
const MAX_RULES_FILE_BYTES: u64 = 1024 * 1024;
const BUILTIN_PREFIX: &str = "builtin.";
const BUILTIN_JSON: &str = include_str!("builtin_rules.json");

/// The compiled-in rules. The file is checked by unit tests; should it ever fail to parse, this
/// returns no rules and [`load_rules`] returns an error, so the gate fails closed.
pub fn builtin_rules() -> TrustRules {
    parse_builtin().unwrap_or(TrustRules {
        version: 0,
        rules: Vec::new(),
    })
}

fn parse_builtin() -> Result<TrustRules, TrustRulesError> {
    let rules: TrustRules = serde_json::from_str(BUILTIN_JSON).map_err(parse_error)?;
    validate(&rules.rules, true)?;
    Ok(rules)
}

/// Built-in rules plus the user's file (missing → built-in only). A user file that does not
/// parse, or a user rule with a `builtin.` id, a duplicate id or an invalid path, is an error:
/// the rules returned are the built-in ones only (never a partial user file) and the error is
/// returned. The error is not ignored: `TrustGate` fails closed on it.
/// The effective version is "builtin version + sha256 prefix of the user file", so a rules change
/// re-asks.
pub fn load_rules(user_file: &Path) -> (TrustRules, String, Option<TrustRulesError>) {
    let builtin = match parse_builtin() {
        Ok(rules) => rules,
        Err(err) => return (builtin_rules(), "0".to_string(), Some(err)),
    };
    let base_version = builtin.version.to_string();
    let bytes = match read_user_file(user_file) {
        Ok(None) => return (builtin, base_version, None),
        Ok(Some(bytes)) => bytes,
        Err(err) => return (builtin, base_version, Some(err)),
    };
    let digest = agentdock_core::canonical::sha256_bytes(&bytes);
    let prefix: String = digest.as_str().chars().take(12).collect();
    let version = format!("{base_version}+{prefix}");
    match merge(&builtin, &bytes) {
        Ok(rules) => (rules, version, None),
        Err(err) => (builtin, version, Some(err)),
    }
}

fn read_user_file(path: &Path) -> Result<Option<Vec<u8>>, TrustRulesError> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(TrustRulesError::Io(err.kind().to_string())),
    };
    let mut bytes = Vec::new();
    file.take(MAX_RULES_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| TrustRulesError::Io(e.kind().to_string()))?;
    if bytes.len() as u64 > MAX_RULES_FILE_BYTES {
        return Err(TrustRulesError::TooManyRules);
    }
    Ok(Some(bytes))
}

fn merge(builtin: &TrustRules, user_bytes: &[u8]) -> Result<TrustRules, TrustRulesError> {
    let user: TrustRules = serde_json::from_slice(user_bytes).map_err(parse_error)?;
    if builtin.rules.len() + user.rules.len() > MAX_RULES {
        return Err(TrustRulesError::TooManyRules);
    }
    validate(&user.rules, false)?;
    let mut ids: BTreeSet<&str> = builtin.rules.iter().map(|r| r.id.as_str()).collect();
    for rule in &user.rules {
        if !ids.insert(rule.id.as_str()) {
            return Err(TrustRulesError::DuplicateId(rule.id.clone()));
        }
    }
    let mut rules = builtin.clone();
    rules.rules.extend(user.rules);
    Ok(rules)
}

fn parse_error(e: serde_json::Error) -> TrustRulesError {
    TrustRulesError::Parse(format!("line {} column {}", e.line(), e.column()))
}

/// Shape checks of one file's rules; `builtin` = every id must carry the `builtin.` prefix,
/// otherwise none may.
fn validate(rules: &[TrustRule], builtin: bool) -> Result<(), TrustRulesError> {
    if rules.len() > MAX_RULES {
        return Err(TrustRulesError::TooManyRules);
    }
    let mut seen = BTreeSet::new();
    for (index, rule) in rules.iter().enumerate() {
        let invalid = |field: &str| {
            TrustRulesError::InvalidRule(format!("rule #{}: invalid {field}", index + 1))
        };
        if !valid_id(&rule.id) {
            return Err(invalid("id"));
        }
        if rule.id.starts_with(BUILTIN_PREFIX) != builtin {
            return Err(TrustRulesError::BuiltinId(rule.id.clone()));
        }
        if !seen.insert(rule.id.as_str()) {
            return Err(TrustRulesError::DuplicateId(rule.id.clone()));
        }
        if rule.agent.is_empty() || rule.agent.chars().count() > 40 {
            return Err(invalid("agent"));
        }
        if rule.source.trim().is_empty() || rule.source.chars().count() > 400 {
            return Err(invalid("source"));
        }
        if !valid_rel_path(&rule.path) {
            return Err(TrustRulesError::InvalidPath(rule.id.clone()));
        }
    }
    Ok(())
}

fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b))
}

/// Relative, `/`-separated, every component a plain name: no empty, `.` or `..` component, no
/// leading `/`, no `\` or `:` (Windows separators, drives and alternate data streams), no NUL.
fn valid_rel_path(path: &str) -> bool {
    !path.is_empty()
        && path.chars().count() <= 200
        && !path.contains(['\\', ':', '\0'])
        && path
            .split('/')
            .all(|c| !c.is_empty() && c != "." && c != "..")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn builtin_rules_parse_and_follow_the_table() {
        let rules = parse_builtin().unwrap();
        assert_eq!(rules.version, 1);
        assert_eq!(rules.rules.len(), 19);
        assert!(rules.rules.iter().all(|r| r.id.starts_with(BUILTIN_PREFIX)));
        let instructions: Vec<_> = rules
            .rules
            .iter()
            .filter(|r| r.id.starts_with("builtin.instructions."))
            .collect();
        assert_eq!(instructions.len(), 3);
        for rule in &rules.rules {
            let main_only = rule.id.starts_with("builtin.instructions.");
            assert_eq!(
                rule.roots.as_deref() == Some(&[ScanRoot::MainCheckout][..]),
                main_only,
                "{}",
                rule.id
            );
        }
        // `.claude` is never hashed as a whole, and skills are left out (owner decision).
        assert!(rules
            .rules
            .iter()
            .all(|r| r.path != ".claude" && !r.path.starts_with(".claude/skills")));
    }

    #[test]
    fn rel_paths_are_plain_components() {
        for ok in [".claude/settings.json", "AGENTS.md", ".grok/hooks"] {
            assert!(valid_rel_path(ok), "{ok}");
        }
        for bad in [
            "", "/etc/x", "../x", "a/../b", "a//b", "./a", "a/", "C:/x", "a\\b", "x:stream",
        ] {
            assert!(!valid_rel_path(bad), "{bad}");
        }
        assert!(!valid_rel_path(&"a".repeat(201)));
    }

    #[test]
    fn ids_follow_the_pattern() {
        assert!(valid_id("builtin.claude.settings_local"));
        assert!(valid_id("x-1"));
        for bad in ["", "X", "a b", "é", &"a".repeat(65)] {
            assert!(!valid_id(bad), "{bad}");
        }
    }

    #[test]
    fn error_text_never_quotes_values() {
        let err = merge(
            &parse_builtin().unwrap(),
            br#"{"version":1,"rules":[{"id":"x","agent":"a","path":"p","kind":"oops-secret","effects":[],"source":"s"}]}"#,
        )
        .unwrap_err();
        assert!(matches!(err, TrustRulesError::Parse(_)));
        assert!(!err.to_string().contains("oops-secret"), "{err}");
        let err = merge(
            &parse_builtin().unwrap(),
            br#"{"version":1,"rules":[{"id":"BAD secret","agent":"a","path":"p","kind":"file","effects":[],"source":"s"}]}"#,
        )
        .unwrap_err();
        assert!(!err.to_string().contains("secret"), "{err}");
    }

    #[test]
    fn too_many_user_rules_are_refused() {
        let rule = |i: usize| {
            format!(
                r#"{{"id":"u{i}","agent":"a","path":"p{i}","kind":"file","effects":[],"source":"s"}}"#
            )
        };
        let all: Vec<_> = (0..MAX_RULES).map(rule).collect();
        let text = format!(r#"{{"version":1,"rules":[{}]}}"#, all.join(","));
        assert_eq!(
            merge(&parse_builtin().unwrap(), text.as_bytes()).unwrap_err(),
            TrustRulesError::TooManyRules
        );
    }
}
