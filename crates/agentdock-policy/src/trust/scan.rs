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
/// (an 8.3 spelling of the root as the caller gave it would make every check `ShortName83`),
/// without its `\\?\` prefix: P4-1 denies that prefix as a device path, so every check of a long
/// path is made with the plain spelling, never with `ScopedPath::as_path()`.
fn scan_rule(scope: &WorkspaceScope, root: &Path, rule: &TrustRule) -> Option<Found> {
    let mut path = plain(root);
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
            match walk(scope, &path, &scoped, "", 1, &mut files) {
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
    // Not covered by a test: making a path change between the open above and this check needs
    // a hook inside this function (or a racing thread that is not deterministic). The check is
    // the same `check` every other path goes through, and the comparison is `ScopedPath`
    // equality, so a swap that still resolves to the same place is accepted on purpose. It
    // narrows the window, it does not close it (P4-1 TOCTOU note: no handle-level APIs).
    match check(scope, path) {
        Checked::Allowed(again) if again == *scoped => Ok(bytes),
        _ => Err(ScanProblem::ResolvesOutsideScope),
    }
}

/// `\\?\C:\x` → `C:\x` (Windows only; any other form, including `\\?\UNC\`, is kept and then
/// refused by the scope check).
fn plain(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(rest) = path.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
            let drive = rest.as_bytes();
            if drive.first().is_some_and(u8::is_ascii_alphabetic) && drive.get(1..3) == Some(b":\\")
            {
                return PathBuf::from(rest);
            }
        }
    }
    path.to_path_buf()
}

/// Collects `(relative path, sha256)` of every file below `dir`; entries are checked one by one
/// (a link inside the directory that leaves the scope is `ResolvesOutsideScope`). `dir_path` is
/// the plain path `dir` was checked with; children are checked as `dir_path/name`.
fn walk(
    scope: &WorkspaceScope,
    dir_path: &Path,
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
        let path: PathBuf = dir_path.join(name);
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
            walk(scope, &path, &scoped, &format!("{rel}/"), depth + 1, files)?;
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
/// and `key =` lines before the first table, by [`toml_keys`] (no TOML crate). A JSON file that
/// does not parse, or a TOML file that is not UTF-8 or that `toml_keys` does not understand, is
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

/// Nested arrays / inline tables deeper than this are unreadable (bounds the recursion).
const MAX_TOML_NESTING: usize = 32;

/// The first segment of every top-level `[table]` / `[[array]]` header and of every `key =`
/// before the first header. A small TOML tokenizer, not a line scan: strings (all four kinds),
/// comments, arrays and inline tables (also across lines) are skipped as values, so nothing
/// inside a value can be taken for a key or a header. `None` (unreadable) for anything it does
/// not understand: unclosed strings or brackets, text after a value or a quoted key, nesting
/// deeper than [`MAX_TOML_NESTING`].
fn toml_keys(text: &str) -> Option<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    let mut toml = Toml { rest: text };
    let mut in_table = false;
    loop {
        toml.skip_blank(true);
        if toml.rest.is_empty() {
            return Some(names);
        }
        if toml.eat("[") {
            let array = toml.eat("[");
            toml.skip_blank(false);
            names.insert(toml.key()?);
            toml.skip_blank(false);
            if !toml.eat(if array { "]]" } else { "]" }) {
                return None;
            }
            in_table = true;
        } else {
            let name = toml.key()?;
            toml.skip_blank(false);
            if !toml.eat("=") {
                return None;
            }
            toml.skip_blank(false);
            toml.value(0)?;
            if !in_table {
                names.insert(name);
            }
        }
        toml.end_of_line()?;
    }
}

/// The unread rest of a TOML document. Every cut is at an ASCII character, so slicing by the
/// byte offsets used here stays on `char` boundaries.
struct Toml<'a> {
    rest: &'a str,
}

impl Toml<'_> {
    fn eat(&mut self, token: &str) -> bool {
        match self.rest.strip_prefix(token) {
            Some(rest) => {
                self.rest = rest;
                true
            }
            None => false,
        }
    }

    fn advance(&mut self, bytes: usize) -> Option<()> {
        self.rest = self.rest.get(bytes..)?;
        Some(())
    }

    /// Spaces and tabs; with `newlines`, also line breaks and `#` comments.
    fn skip_blank(&mut self, newlines: bool) {
        loop {
            let before = self.rest.len();
            self.rest = self.rest.trim_start_matches([' ', '\t']);
            if newlines {
                self.rest = self.rest.trim_start_matches(['\r', '\n']);
                if self.rest.starts_with('#') {
                    let end = self.rest.find('\n').unwrap_or(self.rest.len());
                    self.rest = self.rest.get(end..).unwrap_or_default();
                }
            }
            if self.rest.len() == before {
                return;
            }
        }
    }

    /// Only blanks and a comment may follow a statement on its line.
    fn end_of_line(&mut self) -> Option<()> {
        self.skip_blank(false);
        if self.rest.starts_with('#') {
            let end = self.rest.find('\n').unwrap_or(self.rest.len());
            self.advance(end)?;
        }
        let ends = self.rest.is_empty() || self.eat("\n") || self.eat("\r\n");
        ends.then_some(())
    }

    /// A dotted key; returns its first segment (a quoted segment verbatim, without its quotes).
    fn key(&mut self) -> Option<String> {
        let first = self.key_segment()?;
        loop {
            let saved = self.rest;
            self.skip_blank(false);
            if !self.eat(".") {
                self.rest = saved;
                return Some(first);
            }
            self.skip_blank(false);
            self.key_segment()?;
        }
    }

    fn key_segment(&mut self) -> Option<String> {
        let segment = if self.rest.starts_with(['"', '\'']) {
            let before = self.rest;
            self.single_line_string()?;
            let len = before.len() - self.rest.len();
            before.get(1..len - 1)?
        } else {
            let bare = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
            let len = self
                .rest
                .find(|c: char| !bare(c))
                .unwrap_or(self.rest.len());
            if len == 0 {
                return None;
            }
            let segment = self.rest.get(..len)?;
            self.advance(len)?;
            segment
        };
        Some(segment.to_string())
    }

    /// `"..."` (with escapes) or `'...'`, on one line.
    fn single_line_string(&mut self) -> Option<()> {
        let quote = self.rest.chars().next()?;
        self.advance(1)?;
        let mut escaped = false;
        for (i, c) in self.rest.char_indices() {
            match c {
                '\n' | '\r' => return None,
                '\\' if quote == '"' && !escaped => escaped = true,
                c if c == quote && !escaped => return self.advance(i + 1),
                _ => escaped = false,
            }
        }
        None
    }

    /// `"""..."""` (with escapes) or `'''...'''`; up to two extra quotes may end the content.
    fn multi_line_string(&mut self, delimiter: &str) -> Option<()> {
        self.advance(3)?;
        let mut i = 0;
        loop {
            let tail = self.rest.get(i..)?;
            if delimiter == "\"\"\"" && tail.starts_with('\\') {
                i += 1 + tail.get(1..)?.chars().next()?.len_utf8();
            } else if tail.starts_with(delimiter) {
                let extra = tail
                    .get(3..)?
                    .chars()
                    .take(2)
                    .take_while(|c| delimiter.starts_with(*c));
                return self.advance(i + 3 + extra.count());
            } else {
                i += tail.chars().next()?.len_utf8();
            }
        }
    }

    fn value(&mut self, depth: usize) -> Option<()> {
        if depth > MAX_TOML_NESTING {
            return None;
        }
        if self.rest.starts_with("\"\"\"") {
            self.multi_line_string("\"\"\"")
        } else if self.rest.starts_with("'''") {
            self.multi_line_string("'''")
        } else if self.rest.starts_with(['"', '\'']) {
            self.single_line_string()
        } else if self.eat("[") {
            self.array(depth)
        } else if self.eat("{") {
            self.inline_table(depth)
        } else {
            self.scalar()
        }
    }

    fn array(&mut self, depth: usize) -> Option<()> {
        loop {
            self.skip_blank(true);
            if self.eat("]") {
                return Some(());
            }
            self.value(depth + 1)?;
            self.skip_blank(true);
            if self.eat("]") {
                return Some(());
            }
            if !self.eat(",") {
                return None;
            }
        }
    }

    /// Newlines are accepted inside (TOML 1.1); a value never leaves the braces either way.
    fn inline_table(&mut self, depth: usize) -> Option<()> {
        loop {
            self.skip_blank(true);
            if self.eat("}") {
                return Some(());
            }
            self.key()?;
            self.skip_blank(false);
            if !self.eat("=") {
                return None;
            }
            self.skip_blank(false);
            self.value(depth + 1)?;
            self.skip_blank(true);
            if self.eat("}") {
                return Some(());
            }
            if !self.eat(",") {
                return None;
            }
        }
    }

    /// Number, boolean or date-time: `[A-Za-z0-9_+-.:]`, plus one space between a date and a
    /// time (`1979-05-27 07:32:00`).
    fn scalar(&mut self) -> Option<()> {
        let part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-' | '.' | ':');
        let mut len = self
            .rest
            .find(|c: char| !part(c))
            .unwrap_or(self.rest.len());
        if len == 0 {
            return None;
        }
        let date = |s: &str| s.len() == 10 && s.as_bytes().get(4) == Some(&b'-');
        let time_follows = self
            .rest
            .get(len..)?
            .strip_prefix(' ')
            .is_some_and(|t| t.starts_with(|c: char| c.is_ascii_digit()));
        if date(self.rest.get(..len)?) && time_follows {
            let tail = self.rest.get(len + 1..)?;
            len += 1 + tail.find(|c: char| !part(c)).unwrap_or(tail.len());
        }
        self.advance(len)
    }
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

    /// Round 1 review B1: lines starting with `[` inside a multi-line array, and quoted
    /// strings followed by more text, must never become key names.
    #[test]
    fn toml_multiline_array_values_never_become_keys() {
        let nested = "allow = [\n  [\"ghp_SECRETVALUE1\", \"x\"],\n]\nafter = 1\n";
        assert_eq!(keys(nested), ["after", "allow"]);
        let flags = "args = [\n  \"ghp_SECRETVALUE3\", \"--flag=1\",\n]\nafter = 1\n";
        assert_eq!(keys(flags), ["after", "args"]);
        let deeper = "a = [\n  [\n    [\"ghp_SECRETVALUE4\"],\n  ],\n  # [fake]\n]\nb = 2\n";
        assert_eq!(keys(deeper), ["a", "b"]);
    }

    #[test]
    fn toml_multiline_inline_table_values_never_become_keys() {
        let text = "env = {\n  TOKEN = \"ghp_SECRETVALUE5\",\n  \"X\" = \"y\"\n}\nafter = 1\n";
        assert_eq!(keys(text), ["after", "env"]);
        let nested =
            "srv = { args = [\n \"ghp_SECRETVALUE6=1\",\n], env = { A = \"[b]\" } }\nz = 0\n";
        assert_eq!(keys(nested), ["srv", "z"]);
    }

    #[test]
    fn toml_strings_with_brackets_and_equals_are_values() {
        let text = "a = \"[fake] = 1\"\nb = 'x = [y]'\nc = \"esc \\\" [q] = 2\"\nd = [\"]\", '[', \"=\"]\n[t]\nk = 1\n";
        assert_eq!(keys(text), ["a", "b", "c", "d", "t"]);
        let comment = "a = 1 # [fake] = ghp_SECRETVALUE7\n# b = 2\n";
        assert_eq!(keys(comment), ["a"]);
    }

    #[test]
    fn toml_triple_quoted_strings_are_values() {
        let basic =
            "s = \"\"\"\n[fake]\nghp_SECRETVALUE8 = 1\n\\\"\"\"\nstill = 1\n\"\"\"\nafter = 1\n";
        assert_eq!(keys(basic), ["after", "s"]);
        let literal = "s = '''\n[fake]\nx = '' \n'''\nafter = 1\n";
        assert_eq!(keys(literal), ["after", "s"]);
        let in_array = "s = [\"\"\"\n] [fake]\n\"\"\", '''\n]'''\n]\nafter = 1\n";
        assert_eq!(keys(in_array), ["after", "s"]);
        let quotes_at_end = "s = \"\"\"a\"\"\"\"\"\nafter = 1\n";
        assert_eq!(keys(quotes_at_end), ["after", "s"]);
    }

    #[test]
    fn toml_quoted_keys_must_end_at_the_quote() {
        assert_eq!(keys("\"a.b\" = 1\n'c' . d = 2\n"), ["a.b", "c"]);
        assert_eq!(keys("[\"t\" . x]\n"), ["t"]);
        for bad in [
            "[ [\"ghp_SECRETVALUE9\"] ]\n",
            "\"ghp_SECRETVALUE10\", \"x\" = 1\n",
            "\"a\"b = 1\n",
            "[\"ghp_SECRETVALUE11\", \"x\"]\n",
            "[\"a\"b]\n",
            "a = 1 2\n",
            "a = [1\n",
            "a = \"open\n",
            "a = \"\"\"never closed\n",
            "a = { b = 1\n",
            "= 1\n",
            "a\n",
        ] {
            assert!(toml_keys(bad).is_none(), "{bad:?}");
        }
        let deep = format!("a = {}{}\n", "[".repeat(1000), "]".repeat(1000));
        assert!(toml_keys(&deep).is_none());
    }

    /// `MAX_TOML_NESTING` = 32 nested values below the top-level one: 33 brackets are readable,
    /// 34 are not. The same limit counts inline tables.
    #[test]
    fn toml_nesting_limit_boundary() {
        let arrays = |n: usize| format!("a = {}{}\nb = 1\n", "[".repeat(n), "]".repeat(n));
        assert_eq!(keys(&arrays(MAX_TOML_NESTING + 1)), ["a", "b"]);
        assert!(toml_keys(&arrays(MAX_TOML_NESTING + 2)).is_none());
        let tables = |n: usize| format!("a = {}{}\n", "{ k = ".repeat(n - 1) + "{", "}".repeat(n));
        assert_eq!(keys(&tables(MAX_TOML_NESTING + 1)), ["a"]);
        assert!(toml_keys(&tables(MAX_TOML_NESTING + 2)).is_none());
    }

    #[test]
    fn toml_crlf_and_dates() {
        let text = "a = 1979-05-27 07:32:00Z\r\nb = true\r\n[t]\r\n";
        assert_eq!(keys(text), ["a", "b", "t"]);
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
