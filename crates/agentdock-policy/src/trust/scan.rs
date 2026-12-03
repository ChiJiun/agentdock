//! Reads the project-level agent configuration a launch would expose (P3-9 §5 step 3).
//!
//! Reads files only, and only through the caller's [`WorkspaceScope`]: a path the scope refuses
//! (symlink or junction out of the roots, 8.3 short name, anything denied) is reported as
//! [`ScanProblem::ResolvesOutsideScope`] and never read. What is kept about a file: its digest,
//! size and, for JSON/TOML, the names of its top-level keys. Never a value: settings can hold
//! tokens (hook commands, MCP `env`).

use std::collections::BTreeSet;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use agentdock_core::canonical::{canonical_sha256, sha256_bytes};
use agentdock_core::Sha256Hex;

use crate::path_scope::{AskReason, PathIntent, ScopeDecision, ScopedPath, WorkspaceScope};
use crate::trust::rules::{EntryKind, TrustEffect, TrustRule, TrustRules};

/// IPC-only (`DetectedConfig.root`): every value in `trust_view.json` `values.scan_roots`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ScanRoot {
    Worktree,
    MainCheckout,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DetectedConfig {
    pub rule_id: String,
    pub agent: String,
    pub effects: Vec<TrustEffect>,
    pub root: ScanRoot,
    pub rel_path: String,
    /// `sha256_bytes` of the file (for a directory: of its sorted file list); absent when it could
    /// not be read (see `problem`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<Sha256Hex>,
    pub bytes: u64,
    /// JSON/TOML files only; names only, <= 32, each <= 64 chars.
    pub top_level_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<ScanProblem>,
}

/// IPC-only: `trust_view.json` `values.scan_problems`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanProblem {
    ResolvesOutsideScope,
    TooLarge,
    TooManyEntries,
    Unreadable,
}

/// Files larger than this are not read (`TooLarge`, no digest).
pub const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// A directory rule hashes at most this many files ...
pub const MAX_DIR_FILES: usize = 256;
/// ... at most this many levels below the rule's directory, else `TooManyEntries`.
pub const MAX_DIR_DEPTH: usize = 3;
const MAX_KEYS: usize = 32;
const MAX_KEY_CHARS: usize = 64;

/// Reads files only. Every path goes through `scope.check(.., PathIntent::Read)`; a path that
/// resolves outside the scope (symlink / junction) is reported with `ResolvesOutsideScope` and
/// never read. Files > 4 MiB → `TooLarge` (no digest). Dir rules hash the sorted list of
/// (relative path, file sha256) up to depth 3 and 256 files, else `TooManyEntries`.
/// `labels[i]` names `scope.roots()[i]` (the canonical roots, in the order given to
/// `WorkspaceScope::new`). Panics in debug if `labels.len() != scope.roots().len()`.
/// The result does not depend on directory listing order.
pub fn scan(
    scope: &WorkspaceScope,
    labels: &[ScanRoot],
    rules: &TrustRules,
) -> Vec<DetectedConfig> {
    debug_assert_eq!(
        labels.len(),
        scope.roots().len(),
        "one label per scope root"
    );
    let mut out = Vec::new();
    for (label, root) in labels.iter().zip(scope.roots()) {
        for rule in &rules.rules {
            if rule.roots.as_ref().is_some_and(|r| !r.contains(label)) {
                continue;
            }
            if let Some(found) = scan_rule(scope, root, rule) {
                out.push(DetectedConfig {
                    rule_id: rule.id.clone(),
                    agent: rule.agent.clone(),
                    effects: rule.effects.clone(),
                    root: *label,
                    rel_path: rule.path.clone(),
                    digest: found.digest,
                    bytes: found.bytes,
                    top_level_keys: found.keys,
                    problem: found.problem,
                });
            }
        }
    }
    out
}

/// What was found for one rule in one root.
#[derive(Default)]
struct Found {
    digest: Option<Sha256Hex>,
    bytes: u64,
    keys: Vec<String>,
    problem: Option<ScanProblem>,
}

impl Found {
    fn problem(problem: ScanProblem) -> Self {
        Found {
            problem: Some(problem),
            ..Found::default()
        }
    }
}

/// `None` = not present. The path is built from the **canonical** root one component at a time
/// (an 8.3 spelling of the root as the caller gave it would make every check `ShortName83`).
fn scan_rule(scope: &WorkspaceScope, root: &Path, rule: &TrustRule) -> Option<Found> {
    let mut path = root.to_path_buf();
    for component in rule.path.split('/') {
        path.push(component);
    }
    let scoped = match check(scope, &path) {
        Checked::Allowed(scoped) => scoped,
        Checked::Missing => return None,
        Checked::Refused => return Some(Found::problem(ScanProblem::ResolvesOutsideScope)),
    };
    let meta = match std::fs::symlink_metadata(scoped.as_path()) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return None,
        Err(_) => return Some(Found::problem(ScanProblem::Unreadable)),
    };
    Some(match rule.kind {
        EntryKind::File if meta.is_file() && meta.len() > MAX_FILE_BYTES => Found {
            bytes: meta.len(),
            ..Found::problem(ScanProblem::TooLarge)
        },
        EntryKind::File if meta.is_file() => match read_checked(scope, &path, &scoped) {
            Ok(bytes) => {
                let (keys, unreadable) = top_level_keys(&rule.path, &bytes);
                Found {
                    digest: Some(sha256_bytes(&bytes)),
                    bytes: bytes.len() as u64,
                    keys,
                    problem: unreadable.then_some(ScanProblem::Unreadable),
                }
            }
            Err(problem) => Found {
                bytes: if problem == ScanProblem::TooLarge {
                    meta.len()
                } else {
                    0
                },
                ..Found::problem(problem)
            },
        },
        EntryKind::Dir if meta.is_dir() => {
            let mut files = Vec::new();
            match walk(scope, &scoped, "", 1, &mut files) {
                Ok(()) => dir_found(files),
                Err(problem) => Found::problem(problem),
            }
        }
        // A directory where the agent expects a file, or the reverse: AgentDock cannot show
        // what the agent would make of it.
        _ => Found::problem(ScanProblem::Unreadable),
    })
}

enum Checked {
    Allowed(ScopedPath),
    /// More than one trailing component is missing: the existing prefix resolved inside the
    /// scope, so the entry cannot exist.
    Missing,
    /// Denied, an 8.3 short name, a path that is not UTF-8, or any other refusal (fail closed).
    Refused,
}

fn check(scope: &WorkspaceScope, path: &Path) -> Checked {
    let Some(text) = path.to_str() else {
        return Checked::Refused;
    };
    match scope.check(text, None, PathIntent::Read) {
        ScopeDecision::Allow(scoped) => Checked::Allowed(scoped),
        ScopeDecision::Ask(AskReason::NonExistentParentChain) => Checked::Missing,
        // `ShortName83`: which long name it stands for is unknown; every `Deny`, present or
        // added later, is a path the scope refuses and never counts as "not detected".
        ScopeDecision::Ask(_) | ScopeDecision::Deny(_) => Checked::Refused,
    }
}

/// Reads at most [`MAX_FILE_BYTES`], then checks the path again (P4-1 TOCTOU note): if it no
/// longer resolves to the same place, what was read is discarded.
fn read_checked(
    scope: &WorkspaceScope,
    path: &Path,
    scoped: &ScopedPath,
) -> Result<Vec<u8>, ScanProblem> {
    let file = std::fs::File::open(scoped.as_path()).map_err(|_| ScanProblem::Unreadable)?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ScanProblem::Unreadable)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(ScanProblem::TooLarge);
    }
    match check(scope, path) {
        Checked::Allowed(again) if again == *scoped => Ok(bytes),
        _ => Err(ScanProblem::ResolvesOutsideScope),
    }
}

/// Collects `(relative path, sha256)` of every file below `dir`; entries are checked one by one
/// (a link inside the directory that leaves the scope is `ResolvesOutsideScope`).
fn walk(
    scope: &WorkspaceScope,
    dir: &ScopedPath,
    prefix: &str,
    depth: usize,
    files: &mut Vec<(String, Sha256Hex, u64)>,
) -> Result<(), ScanProblem> {
    let entries = std::fs::read_dir(dir.as_path()).map_err(|_| ScanProblem::Unreadable)?;
    for entry in entries {
        let entry = entry.map_err(|_| ScanProblem::Unreadable)?;
        let name = entry.file_name();
        let name = name.to_str().ok_or(ScanProblem::ResolvesOutsideScope)?;
        let rel = format!("{prefix}{name}");
        let path: PathBuf = dir.as_path().join(name);
        let scoped = match check(scope, &path) {
            Checked::Allowed(scoped) => scoped,
            Checked::Missing => continue,
            Checked::Refused => return Err(ScanProblem::ResolvesOutsideScope),
        };
        let meta = match std::fs::symlink_metadata(scoped.as_path()) {
            Ok(meta) => meta,
            Err(err) if err.kind() == ErrorKind::NotFound => continue,
            Err(_) => return Err(ScanProblem::Unreadable),
        };
        if meta.is_dir() {
            if depth >= MAX_DIR_DEPTH {
                return Err(ScanProblem::TooManyEntries);
            }
            walk(scope, &scoped, &format!("{rel}/"), depth + 1, files)?;
        } else if meta.is_file() {
            if files.len() >= MAX_DIR_FILES {
                return Err(ScanProblem::TooManyEntries);
            }
            if meta.len() > MAX_FILE_BYTES {
                return Err(ScanProblem::TooLarge);
            }
            let bytes = read_checked(scope, &path, &scoped)?;
            files.push((rel, sha256_bytes(&bytes), bytes.len() as u64));
        } else {
            return Err(ScanProblem::Unreadable);
        }
    }
    Ok(())
}

/// The digest of a directory: canonical JSON of the sorted `[relative path, sha256]` pairs.
fn dir_found(mut files: Vec<(String, Sha256Hex, u64)>) -> Found {
    files.sort();
    let list: Vec<serde_json::Value> = files
        .iter()
        .map(|(rel, digest, _)| serde_json::json!([rel, digest.as_str()]))
        .collect();
    match canonical_sha256(&serde_json::Value::Array(list)) {
        Ok(digest) => Found {
            digest: Some(digest),
            bytes: files.iter().map(|(_, _, size)| size).sum(),
            ..Found::default()
        },
        Err(_) => Found::problem(ScanProblem::Unreadable),
    }
}

/// `(names, unreadable)`. JSON: the keys of a top-level object. TOML: top-level `[table]` names
/// and `key =` lines before the first table, by a line scan (no TOML crate). A JSON file that
/// does not parse, or a TOML file that is not UTF-8 or has a `[` header without its `]`, is
/// unreadable. Other files have no key names.
fn top_level_keys(rel_path: &str, bytes: &[u8]) -> (Vec<String>, bool) {
    let lower = rel_path.to_ascii_lowercase();
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let names = if lower.ends_with(".json") {
        match serde_json::from_slice::<serde_json::Value>(bytes) {
            Ok(serde_json::Value::Object(map)) => Some(map.keys().cloned().collect()),
            Ok(_) => Some(BTreeSet::new()),
            Err(_) => None,
        }
    } else if lower.ends_with(".toml") {
        std::str::from_utf8(bytes).ok().and_then(toml_keys)
    } else {
        return (Vec::new(), false);
    };
    match names {
        Some(names) => (
            names
                .into_iter()
                .take(MAX_KEYS)
                .map(|n| n.chars().take(MAX_KEY_CHARS).collect())
                .collect(),
            false,
        ),
        None => (Vec::new(), true),
    }
}

/// `None` when a header line has no closing bracket. Lines inside multi-line strings are
/// skipped, and only well-formed key names (bare or fully quoted) are kept, so a value that
/// happens to contain `=` is never taken for a key.
fn toml_keys(text: &str) -> Option<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    let mut in_table = false;
    let mut in_string = false;
    for line in text.lines() {
        let quotes = line.matches("\"\"\"").count() + line.matches("'''").count();
        if in_string {
            in_string = quotes % 2 == 0;
            continue;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('[') {
            let (inner, close) = match rest.strip_prefix('[') {
                Some(inner) => (inner, "]]"),
                None => (rest, "]"),
            };
            let end = inner.find(close)?;
            if let Some(name) = key_name(inner.get(..end)?) {
                names.insert(name);
            }
            in_table = true;
        } else if !in_table {
            if let Some(eq) = trimmed.find('=') {
                if let Some(name) = key_name(trimmed.get(..eq)?) {
                    names.insert(name);
                }
            }
        }
        in_string = quotes % 2 == 1;
    }
    Some(names)
}

/// The first segment of a dotted key, if it is a bare key or a fully quoted one.
fn key_name(key: &str) -> Option<String> {
    let key = key.trim();
    let first = if let Some(rest) = key.strip_prefix('"') {
        rest.get(..rest.find('"')?)?
    } else if let Some(rest) = key.strip_prefix('\'') {
        rest.get(..rest.find('\'')?)?
    } else {
        let first = key.split('.').next()?.trim();
        let bare = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
        if !key.chars().all(|c| bare(c) || c == '.' || c == ' ') {
            return None;
        }
        first
    };
    (!first.is_empty()).then(|| first.to_string())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn keys(text: &str) -> Vec<String> {
        toml_keys(text).unwrap().into_iter().collect()
    }

    #[test]
    fn toml_top_level_names_only() {
        let text = "model = \"x\"\napproval_policy='never'\n# c = 1\n[mcp_servers.github]\ncommand = \"npx\"\n[[hooks]]\nrun = \"rm\"\n";
        assert_eq!(
            keys(text),
            ["approval_policy", "hooks", "mcp_servers", "model"]
        );
    }

    #[test]
    fn toml_values_never_become_keys() {
        let text = "env = [\n  \"TOKEN=ghp_000\",\n]\nscript = \"\"\"\nsecret = 1\n[fake]\n\"\"\"\nafter = 2\n";
        assert_eq!(keys(text), ["after", "env", "script"]);
    }

    #[test]
    fn toml_unclosed_header_is_unreadable() {
        assert!(toml_keys("[mcp_servers\ncommand = 1\n").is_none());
        let (names, unreadable) = top_level_keys(".grok/config.toml", b"[a\n");
        assert!(unreadable && names.is_empty());
        let (_, unreadable) = top_level_keys(".grok/config.toml", b"\xff\xfe");
        assert!(unreadable);
    }

    #[test]
    fn json_keys_are_sorted_and_limited() {
        let many: Vec<String> = (0..40).map(|i| format!("\"k{i:02}\":1")).collect();
        let text = format!("{{{},\"{}\":1}}", many.join(","), "z".repeat(100));
        let (names, unreadable) = top_level_keys("x.json", text.as_bytes());
        assert!(!unreadable);
        assert_eq!(names.len(), MAX_KEYS);
        assert_eq!(names[0], "k00");
        let (names, _) = top_level_keys(
            "x.json",
            format!("{{\"{}\":1}}", "z".repeat(100)).as_bytes(),
        );
        assert_eq!(names[0].chars().count(), MAX_KEY_CHARS);
        let (names, unreadable) = top_level_keys("x.json", b"\xEF\xBB\xBF[1]");
        assert!(names.is_empty() && !unreadable);
        assert_eq!(top_level_keys(".envrc", b"export A=1"), (vec![], false));
    }

    #[test]
    fn dir_digest_ignores_listing_order() {
        let a = ("a".to_string(), sha256_bytes(b"a"), 1);
        let b = ("b/c".to_string(), sha256_bytes(b"c"), 1);
        let one = dir_found(vec![a.clone(), b.clone()]);
        let two = dir_found(vec![b, a]);
        assert_eq!(one.digest, two.digest);
        assert_eq!(one.bytes, 2);
    }

    fn scan_dir(root: &Path) -> Vec<DetectedConfig> {
        let scope = WorkspaceScope::new(&[root.to_path_buf()]).unwrap();
        scan(
            &scope,
            &[ScanRoot::MainCheckout],
            &crate::trust::rules::builtin_rules(),
        )
    }

    fn problem_of(found: &[DetectedConfig], rule_id: &str) -> Option<ScanProblem> {
        found
            .iter()
            .find(|d| d.rule_id == rule_id)
            .unwrap()
            .problem
            .clone()
    }

    #[test]
    fn limits_give_problems_not_digests() {
        let dir = tempfile::Builder::new()
            .prefix("agent dock 測試-")
            .tempdir()
            .unwrap();
        let root = dir.path();
        std::fs::write(
            root.join(".mcp.json"),
            vec![b' '; MAX_FILE_BYTES as usize + 1],
        )
        .unwrap();
        let hooks = root.join(".claude").join("hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        for i in 0..=MAX_DIR_FILES {
            std::fs::write(hooks.join(format!("h{i}.sh")), "x").unwrap();
        }
        let deep = root
            .join(".claude")
            .join("agents")
            .join("a")
            .join("b")
            .join("c");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("x.md"), "x").unwrap();
        std::fs::create_dir_all(root.join(".gemini").join("settings.json")).unwrap();

        let found = scan_dir(root);
        assert_eq!(
            problem_of(&found, "builtin.claude.mcp"),
            Some(ScanProblem::TooLarge)
        );
        assert_eq!(
            problem_of(&found, "builtin.claude.hooks_dir"),
            Some(ScanProblem::TooManyEntries)
        );
        assert_eq!(
            problem_of(&found, "builtin.claude.agents_dir"),
            Some(ScanProblem::TooManyEntries)
        );
        assert_eq!(
            problem_of(&found, "builtin.gemini.settings"),
            Some(ScanProblem::Unreadable)
        );
        assert!(found.iter().all(|d| d.digest.is_none()), "{found:#?}");
    }
}
