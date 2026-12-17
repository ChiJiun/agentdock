//! The read-only tier detector (P2-10 §5 steps 2–3).
//!
//! [`collect_facts`] lists file names with `read_dir` and reads named dependency manifests; it
//! never executes, builds or installs anything from the repository and runs no Git command.
//! Every directory goes through the P4-1 scope check before and after it is read (a directory
//! swapped in between is discarded); links and junctions are never followed, and like skip dirs
//! (other than `.git`) they set `skipped_content`. Every limit
//! ([`MAX_LISTED_FILES`], [`MAX_VISITED_ENTRIES`] counted while a directory is read, [`MAX_DEPTH`],
//! [`MAX_MANIFESTS`], [`MAX_MANIFEST_BYTES`]) and the deadline (checked before every `read_dir`,
//! every manifest and every 1 000 entries) sets `listing_truncated` when hit. [`detect`] is pure:
//! the strictest matching rule wins and every matching rule is listed as evidence.

use std::collections::BTreeSet;
use std::fs::{File, Metadata, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

use agentdock_core::payload::project::{
    PolicyTier, TierEvidence, TierSignalKind, MAX_TIER_EVIDENCE,
};
use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, Visitor};

use crate::path_scope::{PathIntent, ScopeDecision, ScopedPath, WorkspaceScope};

pub const MAX_LISTED_FILES: usize = 20_000;
pub const MAX_VISITED_ENTRIES: usize = 50_000;
pub const MAX_DEPTH: usize = 12;
pub const MAX_MANIFESTS: usize = 64;
pub const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
/// One below the schema's `TierBasis.evidence` `maxItems`: one slot is left for the declaration.
pub const MAX_EVIDENCE: usize = MAX_TIER_EVIDENCE - 1;
const DEADLINE_EVERY: usize = 1_000;
const DOC_EXTENSIONS: [&str; 8] = ["md", "rst", "txt", "adoc", "png", "jpg", "svg", "gif"];
const NPM_SECTIONS: [&str; 4] = [
    "dependencies",
    "devDependencies",
    "peerDependencies",
    "optionalDependencies",
];
/// `TierEvidence` limits (P2-9a `rule::EVIDENCE_FIELDS`).
const MAX_EVIDENCE_PATH: usize = 1024;
const MAX_EVIDENCE_DETAIL: usize = 200;
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

/// Not IPC: the compiled-in rule table format (`builtin_tier_rules.json`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TierRules {
    pub version: u32,
    pub skip_dirs: Vec<String>,
    pub rules: Vec<TierRule>,
}

/// Not IPC: rule-table value. Matches when any `when` signal matches and no `unless` signal
/// does.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TierRule {
    pub id: String,
    pub tier: PolicyTier,
    pub when: Vec<TierSignal>,
    #[serde(default)]
    pub unless: Vec<TierSignal>,
    pub message: LocalizedText,
}

/// Not IPC. `FileName` entries without `/` match a file of that name at any depth, entries with
/// `/` the repository-relative path; names and extensions compare ASCII case-insensitively.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(tag = "signal", rename_all = "snake_case", deny_unknown_fields)]
pub enum TierSignal {
    FileName {
        paths: Vec<String>,
    },
    FileExtension {
        ext: String,
    },
    DirHasFiles {
        dir: String,
    },
    /// A struct variant, not a unit one: serde ignores `deny_unknown_fields` for an internally
    /// tagged unit variant, so `{"signal": "only_docs", "x": 1}` would parse.
    OnlyDocs {},
    Dependency {
        ecosystem: Ecosystem,
        names: Vec<String>,
    },
}

impl TierSignal {
    fn kind(&self) -> TierSignalKind {
        match self {
            Self::FileName { .. } => TierSignalKind::FileName,
            Self::FileExtension { .. } => TierSignalKind::FileExtension,
            Self::DirHasFiles { .. } => TierSignalKind::DirHasFiles,
            Self::OnlyDocs {} => TierSignalKind::OnlyDocs,
            Self::Dependency { .. } => TierSignalKind::Dependency,
        }
    }
}

/// Not IPC: rule-table value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ecosystem {
    Npm,
    Cargo,
    Pip,
}

impl Ecosystem {
    fn as_str(self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::Cargo => "cargo",
            Self::Pip => "pip",
        }
    }

    /// Lowercase; Cargo and pip also treat `_` and `.` like `-` (crates.io, PEP 503).
    fn normalize(self, name: &str) -> String {
        let lower = name.trim().to_lowercase();
        match self {
            Self::Npm => lower,
            Self::Cargo | Self::Pip => lower.replace(['_', '.'], "-"),
        }
    }
}

/// Not IPC: rule-table value.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalizedText {
    pub en_us: String,
    pub zh_tw: String,
}

const BUILTIN_JSON: &str = include_str!("builtin_tier_rules.json");

/// The compiled-in rule table (a test asserts it parses). Should it ever fail to parse or
/// validate, this is an empty table with version 0, so every repository is suggested tier 2.
pub fn builtin_tier_rules() -> TierRules {
    serde_json::from_str::<TierRules>(BUILTIN_JSON)
        .ok()
        .filter(valid_table)
        .unwrap_or(TierRules {
            version: 0,
            skip_dirs: Vec::new(),
            rules: Vec::new(),
        })
}

fn valid_table(rules: &TierRules) -> bool {
    let mut ids = BTreeSet::new();
    rules.rules.iter().all(|r| {
        (1..=64).contains(&r.id.chars().count())
            && ids.insert(r.id.as_str())
            && !r.when.is_empty()
            && !r.message.en_us.trim().is_empty()
            && !r.message.zh_tw.trim().is_empty()
    })
}

pub fn rules_version(rules: &TierRules) -> String {
    format!("builtin-{}", rules.version)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoFacts {
    /// Repository-relative, `/`-separated, in walk order.
    pub files: Vec<String>,
    pub listing_truncated: bool,
    /// A skip dir other than `.git`, a link, junction or other reparse point, or a special file
    /// was left out; like a truncated listing it may hide code, so rules below tier 2 and
    /// `only_docs` do not hold.
    pub skipped_content: bool,
    /// `(ecosystem, manifest path, normalized name)`, only names some rule asks about; sorted.
    pub dependencies: Vec<(Ecosystem, String, String)>,
    pub stopped_by_deadline: bool,
}

/// Stops at the first limit or when `deadline` has passed (checked before every `read_dir` and
/// manifest read); sorted walk.
pub fn collect_facts(
    scope: &WorkspaceScope,
    root: &Path,
    rules: &TierRules,
    deadline: Instant,
) -> RepoFacts {
    let hooks = Hooks {
        before_read_dir: &mut |_| {},
        before_open: &mut |_| {},
    };
    collect_facts_with(scope, root, rules, deadline, LIMITS, hooks)
}

/// Test seams; no-ops outside tests. Each runs between a path check and the access it guards
/// (a test swaps a directory or file there).
struct Hooks<'a> {
    before_read_dir: &'a mut dyn FnMut(&Path),
    before_open: &'a mut dyn FnMut(&Path),
}

/// `limits` is [`LIMITS`] outside tests (small limits test the same boundaries quickly).
fn collect_facts_with(
    scope: &WorkspaceScope,
    root: &Path,
    rules: &TierRules,
    deadline: Instant,
    limits: Limits,
    hooks: Hooks<'_>,
) -> RepoFacts {
    let mut walk = Walk {
        scope,
        skip_dirs: &rules.skip_dirs,
        limits,
        deadline,
        hooks,
        visited: 0,
        files: Vec::new(),
        truncated: false,
        skipped: false,
        by_deadline: false,
        stopped: false,
    };
    let mut dependencies = BTreeSet::new();
    match dunce::canonicalize(root) {
        Ok(base) => {
            let base = plain(&base);
            walk.dir(&base, "", 0);
            walk.manifests(&base, rules, &mut dependencies);
        }
        Err(_) => walk.truncated = true,
    }
    RepoFacts {
        files: walk.files,
        listing_truncated: walk.truncated,
        skipped_content: walk.skipped,
        dependencies: dependencies.into_iter().collect(),
        stopped_by_deadline: walk.by_deadline,
    }
}

#[derive(Debug, Clone, Copy)]
struct Limits {
    files: usize,
    visited: usize,
}

const LIMITS: Limits = Limits {
    files: MAX_LISTED_FILES,
    visited: MAX_VISITED_ENTRIES,
};

struct Walk<'a, 'h> {
    scope: &'a WorkspaceScope,
    skip_dirs: &'a [String],
    limits: Limits,
    deadline: Instant,
    hooks: Hooks<'h>,
    visited: usize,
    files: Vec<String>,
    truncated: bool,
    skipped: bool,
    by_deadline: bool,
    stopped: bool,
}

enum Kind {
    File,
    Dir,
}

impl Walk<'_, '_> {
    fn stop(&mut self) {
        self.stopped = true;
        self.truncated = true;
    }

    fn deadline_passed(&mut self) -> bool {
        if Instant::now() < self.deadline {
            return false;
        }
        self.by_deadline = true;
        self.stop();
        true
    }

    /// `path` is plain and built from the canonical root; `depth` 0 is the root.
    fn dir(&mut self, path: &Path, rel: &str, depth: usize) {
        if self.stopped || self.deadline_passed() {
            return;
        }
        let Some(before) = allowed(self.scope, path) else {
            self.truncated = true;
            return;
        };
        (self.hooks.before_read_dir)(path);
        let Some(entries) = self.read(&before) else {
            return;
        };
        if allowed(self.scope, path).as_ref() != Some(&before) {
            self.truncated = true;
            return;
        }
        for (name, kind) in entries {
            if self.stopped {
                return;
            }
            let child = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            match kind {
                Kind::File if self.files.len() >= self.limits.files => self.stop(),
                Kind::File => self.files.push(child),
                Kind::Dir if depth + 1 >= MAX_DEPTH => self.truncated = true,
                Kind::Dir => self.dir(&path.join(&name), &child, depth + 1),
            }
        }
    }

    /// The entries sorted by name, or `None` when a limit or the deadline cut the read short
    /// (then nothing of this directory is used, so the result does not depend on OS order).
    fn read(&mut self, dir: &ScopedPath) -> Option<Vec<(String, Kind)>> {
        let Ok(iter) = std::fs::read_dir(dir.as_path()) else {
            self.truncated = true;
            return None;
        };
        let mut entries = Vec::new();
        for entry in iter {
            if self.visited >= self.limits.visited {
                self.stop();
                return None;
            }
            self.visited += 1;
            if self.visited.is_multiple_of(DEADLINE_EVERY) && self.deadline_passed() {
                return None;
            }
            // `DirEntry::metadata` does not follow links (lstat; the find data on Windows).
            let named = entry
                .ok()
                .and_then(|e| Some((e.file_name().into_string().ok()?, e.metadata().ok()?)));
            let Some((name, meta)) = named else {
                self.truncated = true;
                continue;
            };
            match kind_of(&meta) {
                Some(Kind::Dir) if self.skip_dirs.iter().any(|d| d.eq_ignore_ascii_case(&name)) => {
                    // `.git` holds the history of the listed files, not other content.
                    self.skipped |= !name.eq_ignore_ascii_case(".git");
                }
                Some(kind) => entries.push((name, kind)),
                None => self.skipped = true,
            }
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        Some(entries)
    }

    fn manifests(
        &mut self,
        base: &Path,
        rules: &TierRules,
        out: &mut BTreeSet<(Ecosystem, String, String)>,
    ) {
        let wanted = wanted_names(rules);
        let mut manifests: Vec<(usize, String, Ecosystem)> = self
            .files
            .iter()
            .filter_map(|f| Some((f.matches('/').count(), f.clone(), manifest_kind(f)?)))
            .collect();
        // Shallow first, so the root manifests are within `MAX_MANIFESTS`.
        manifests.sort();
        for (i, (_, rel, ecosystem)) in manifests.into_iter().enumerate() {
            if i >= MAX_MANIFESTS {
                self.truncated = true;
                return;
            }
            if Instant::now() >= self.deadline {
                self.by_deadline = true;
                self.truncated = true;
                return;
            }
            let path = rel.split('/').fold(base.to_path_buf(), |p, c| p.join(c));
            let Some(bytes) = read_manifest(self.scope, &path, &mut *self.hooks.before_open) else {
                self.truncated = true;
                continue;
            };
            let (names, complete) = manifest_names(ecosystem, &bytes);
            self.truncated |= !complete;
            for name in names {
                let name = ecosystem.normalize(&name);
                if wanted.contains(&(ecosystem, name.clone())) {
                    out.insert((ecosystem, rel.clone(), name));
                }
            }
        }
    }
}

/// The scope's decision for `path`, only when it resolves to `path` itself (no link or swapped
/// directory on the way).
fn allowed(scope: &WorkspaceScope, path: &Path) -> Option<ScopedPath> {
    match scope.check(path.to_str()?, None, PathIntent::Read) {
        ScopeDecision::Allow(scoped) if plain(scoped.as_path()) == path => Some(scoped),
        _ => None,
    }
}

/// `\\?\C:\x` → `C:\x` (Windows only), as in `trust::scan`: P4-1 denies the verbatim prefix.
pub(super) fn plain(path: &Path) -> PathBuf {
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

fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

fn kind_of(meta: &Metadata) -> Option<Kind> {
    if is_link(meta) {
        None
    } else if meta.is_dir() {
        Some(Kind::Dir)
    } else if meta.is_file() {
        Some(Kind::File)
    } else {
        None
    }
}

fn manifest_kind(rel: &str) -> Option<Ecosystem> {
    let name = basename(rel).to_ascii_lowercase();
    match name.as_str() {
        "package.json" => Some(Ecosystem::Npm),
        "cargo.toml" => Some(Ecosystem::Cargo),
        "requirements.txt" => Some(Ecosystem::Pip),
        n if n.starts_with("requirements-") && n.ends_with(".txt") => Some(Ecosystem::Pip),
        _ => None,
    }
}

fn wanted_names(rules: &TierRules) -> BTreeSet<(Ecosystem, String)> {
    let mut wanted = BTreeSet::new();
    for signal in rules
        .rules
        .iter()
        .flat_map(|r| r.when.iter().chain(&r.unless))
    {
        if let TierSignal::Dependency { ecosystem, names } = signal {
            wanted.extend(names.iter().map(|n| (*ecosystem, ecosystem.normalize(n))));
        }
    }
    wanted
}

fn read_manifest(
    scope: &WorkspaceScope,
    path: &Path,
    before_open: &mut dyn FnMut(&Path),
) -> Option<Vec<u8>> {
    match read_no_follow(scope, path, MAX_MANIFEST_BYTES, before_open) {
        FileRead::Bytes(bytes) => Some(bytes),
        FileRead::Missing | FileRead::NotRegular | FileRead::TooLarge | FileRead::Moved => None,
    }
}

/// What [`read_no_follow`] found.
pub(super) enum FileRead {
    /// The open found no file.
    Missing,
    /// A link, a reparse point, a directory or another non-file, or an I/O error.
    NotRegular,
    TooLarge,
    /// The path did not resolve to itself under the root before the open or after the read.
    Moved,
    Bytes(Vec<u8>),
}

/// The last component is opened without following a link; an intermediate directory swapped
/// for a link is caught by the path check before the open and after the read (and on Unix by
/// comparing device and inode). A swap and swap-back between the checks is the residual window
/// P4-1 documents (no handle-level path API on Windows without a new crate).
pub(super) fn read_no_follow(
    scope: &WorkspaceScope,
    path: &Path,
    max: u64,
    before_open: &mut dyn FnMut(&Path),
) -> FileRead {
    let Some(before) = allowed(scope, path) else {
        return FileRead::Moved;
    };
    before_open(path);
    let mut file = match open_no_follow(before.as_path()) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return FileRead::Missing,
        Err(_) => return FileRead::NotRegular,
    };
    let Ok(meta) = file.metadata() else {
        return FileRead::NotRegular;
    };
    if !meta.is_file() || is_link(&meta) {
        return FileRead::NotRegular;
    }
    if meta.len() > max {
        return FileRead::TooLarge;
    }
    let mut bytes = Vec::new();
    if (&mut file).take(max + 1).read_to_end(&mut bytes).is_err() {
        return FileRead::NotRegular;
    }
    if bytes.len() as u64 > max {
        return FileRead::TooLarge;
    }
    match allowed(scope, path) {
        Some(after) if after == before && same_file(&meta, after.as_path()) => {
            FileRead::Bytes(bytes)
        }
        _ => FileRead::Moved,
    }
}

fn open_no_follow(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // O_NONBLOCK: a FIFO swapped in for the manifest must not block the open.
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    options.open(path)
}

#[cfg(unix)]
fn same_file(open: &Metadata, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).is_ok_and(|m| (m.dev(), m.ino()) == (open.dev(), open.ino()))
}

#[cfg(not(unix))]
fn same_file(_: &Metadata, _: &Path) -> bool {
    true
}

/// `(names, complete)`. Names found before a parse error are kept (more evidence, never less);
/// `complete` is false for any error, so the listing is reported as truncated. The Cargo and
/// pip scanners are not full parsers, so every name-shaped token of those files is added too:
/// a form they miss still counts (extra names only make the suggestion stricter).
fn manifest_names(ecosystem: Ecosystem, bytes: &[u8]) -> (Vec<String>, bool) {
    if ecosystem == Ecosystem::Npm {
        return npm_names(bytes);
    }
    let (text, decoded) = decode(bytes);
    let (mut names, parsed) = if ecosystem == Ecosystem::Pip {
        pip_names(&text)
    } else {
        cargo_names(&text)
    };
    let part = |c: char| {
        c.is_alphanumeric() || c == '-' || c == '_' || (ecosystem == Ecosystem::Pip && c == '.')
    };
    names.extend(
        text.split(|c: char| !part(c))
            .filter(|t| !t.is_empty())
            .map(str::to_string),
    );
    (names, decoded && parsed)
}

/// UTF-8 (optional BOM) or UTF-16 with a BOM (pip accepts it); lossy with `false` otherwise.
fn decode(bytes: &[u8]) -> (String, bool) {
    let (units, big_endian) = match bytes {
        [0xFF, 0xFE, rest @ ..] => (rest, false),
        [0xFE, 0xFF, rest @ ..] => (rest, true),
        _ => {
            let text = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
            return match std::str::from_utf8(text) {
                Ok(text) => (text.to_string(), true),
                Err(_) => (String::from_utf8_lossy(text).into_owned(), false),
            };
        }
    };
    let pairs = units.chunks_exact(2);
    let even = pairs.remainder().is_empty();
    let words: Vec<u16> = pairs
        .map(|pair| match pair {
            [a, b] if big_endian => u16::from_be_bytes([*a, *b]),
            [a, b] => u16::from_le_bytes([*a, *b]),
            _ => 0xFFFD,
        })
        .collect();
    match String::from_utf16(&words) {
        Ok(text) => (text, even),
        Err(_) => (String::from_utf16_lossy(&words), false),
    }
}

/// The keys of `dependencies`, `devDependencies`, `peerDependencies` and `optionalDependencies`;
/// every occurrence of a duplicated key counts. serde_json's recursion limit bounds nesting.
fn npm_names(bytes: &[u8]) -> (Vec<String>, bool) {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let mut names = Vec::new();
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let complete = de.deserialize_map(NpmTop(&mut names)).is_ok() && de.end().is_ok();
    (names, complete)
}

struct NpmTop<'a>(&'a mut Vec<String>);

impl<'de> Visitor<'de> for NpmTop<'_> {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a package.json object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let names = self.0;
        while let Some(key) = map.next_key::<String>()? {
            if NPM_SECTIONS.contains(&key.as_str()) {
                map.next_value_seed(NpmSection(&mut *names))?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(())
    }
}

struct NpmSection<'a>(&'a mut Vec<String>);

impl<'de> DeserializeSeed<'de> for NpmSection<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for NpmSection<'_> {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("an object of dependencies")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(name) = map.next_key::<String>()? {
            self.0.push(name);
            map.next_value::<IgnoredAny>()?;
        }
        Ok(())
    }
}

enum CargoSection {
    Other,
    /// `[dependencies]`, `[dev-dependencies]`, `[target.'…'.dependencies]`, …: keys are names.
    List,
    /// `[dependencies.<name>]`: only a `package = "…"` rename adds a name.
    Table,
}

/// A line scanner, not a TOML parser (no TOML crate). Only a whole line `[name]` or `[[name]]`
/// (optionally followed by a comment) outside any array, inline table or multi-line string is a
/// section header, and keys are read only from lines that start outside them. `complete` is
/// false when one of those is still open at the end or a bracket or quote does not pair up.
fn cargo_names(text: &str) -> (Vec<String>, bool) {
    let mut names = Vec::new();
    let mut section = CargoSection::Other;
    let mut open = TomlNesting::default();
    for line in text.lines().map(str::trim) {
        let top = open.top_level();
        if top {
            if let Some(header) = cargo_header(line) {
                section = CargoSection::Other;
                let Some(inner) = header else {
                    continue;
                };
                if dependency_list(inner) {
                    section = CargoSection::List;
                } else if let Some(at) = inner.rfind("dependencies.") {
                    if inner.get(..at + 12).is_some_and(dependency_list) {
                        names.extend(inner.get(at + 13..).map(unquote));
                        section = CargoSection::Table;
                    }
                }
                continue;
            }
        }
        open.scan(line);
        let Some(key) = leading_key(line).filter(|_| top) else {
            continue;
        };
        match section {
            CargoSection::List => {
                names.extend(package_rename(line));
                names.push(key);
            }
            CargoSection::Table if key == "package" => names.extend(package_rename(line)),
            CargoSection::Table | CargoSection::Other => {}
        }
    }
    let complete = open.top_level() && !open.broken;
    (names, complete)
}

/// `Some(Some(name))` for `[name]`, `Some(None)` for `[[name]]`, `None` for any other line.
fn cargo_header(line: &str) -> Option<Option<&str>> {
    let (body, close) = match line.strip_prefix("[[") {
        Some(body) => (body, "]]"),
        None => (line.strip_prefix('[')?, "]"),
    };
    let end = body.find(']')?;
    let inner = body.get(..end)?.trim();
    let rest = body.get(end..)?.strip_prefix(close)?.trim_start();
    let header =
        !inner.is_empty() && !inner.contains('[') && (rest.is_empty() || rest.starts_with('#'));
    header.then_some((close == "]").then_some(inner))
}

/// Open arrays and inline tables, and an open multi-line string, across lines.
#[derive(Default)]
struct TomlNesting {
    depth: usize,
    multiline: Option<&'static str>,
    broken: bool,
}

impl TomlNesting {
    fn top_level(&self) -> bool {
        self.depth == 0 && self.multiline.is_none()
    }

    fn scan(&mut self, line: &str) {
        let mut rest = line;
        loop {
            if let Some(close) = self.multiline {
                let Some(at) = rest.find(close) else {
                    return;
                };
                rest = rest.get(at + close.len()..).unwrap_or_default();
                self.multiline = None;
            }
            let Some(at) = rest.find(['"', '\'', '[', ']', '{', '}', '#']) else {
                return;
            };
            let (Some(token), Some(after)) = (rest.get(at..), rest.get(at + 1..)) else {
                return;
            };
            rest = after;
            match token.as_bytes().first() {
                Some(b'#') => return,
                Some(b'[' | b'{') => self.depth += 1,
                Some(b']' | b'}') => match self.depth.checked_sub(1) {
                    Some(depth) => self.depth = depth,
                    None => self.broken = true,
                },
                Some(&quote) => {
                    let triple = if quote == b'"' { "\"\"\"" } else { "'''" };
                    if token.starts_with(triple) {
                        self.multiline = Some(triple);
                        rest = token.get(3..).unwrap_or_default();
                    } else if let Some(end) = string_end(after, quote) {
                        rest = after.get(end + 1..).unwrap_or_default();
                    } else {
                        self.broken = true;
                        return;
                    }
                }
                None => return,
            }
        }
    }
}

/// The index of the closing quote of a one-line string (`\` escapes only in `"` strings).
fn string_end(body: &str, quote: u8) -> Option<usize> {
    let mut escaped = false;
    for (i, b) in body.bytes().enumerate() {
        match b {
            _ if escaped => escaped = false,
            b'\\' if quote == b'"' => escaped = true,
            _ if b == quote => return Some(i),
            _ => {}
        }
    }
    None
}

fn dependency_list(inner: &str) -> bool {
    inner
        .strip_suffix("dependencies")
        .is_some_and(|head| head.is_empty() || head.ends_with(['.', '-']))
}

fn unquote(s: &str) -> String {
    s.trim().trim_matches(['"', '\'']).to_string()
}

/// The first segment of a bare or quoted key followed by `=` or `.` (dotted key).
fn leading_key(line: &str) -> Option<String> {
    let (key, rest) = match line.chars().next()? {
        quote @ ('"' | '\'') => {
            let body = line.get(1..)?;
            let end = body.find(quote)?;
            (body.get(..end)?, body.get(end + 1..)?)
        }
        _ => {
            let bare = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
            let end = line.find(|c: char| !bare(c)).unwrap_or(line.len());
            (line.get(..end)?, line.get(end..)?)
        }
    };
    let rest = rest.trim_start();
    (!key.is_empty() && rest.starts_with(['=', '.'])).then(|| key.to_string())
}

/// `package = "name"` at the start of the line or after `{` / `,` (an inline-table rename).
fn package_rename(line: &str) -> Option<String> {
    let mut from = 0;
    while let Some(at) = line.get(from..)?.find("package").map(|i| i + from) {
        from = at + "package".len();
        let before = line.get(..at)?.trim_end();
        if !(before.is_empty() || before.ends_with(['{', ','])) {
            continue;
        }
        let value = line.get(from..)?.trim_start();
        if let Some(value) = value.strip_prefix('=').map(str::trim_start) {
            if let Some(body) = value.strip_prefix(['"', '\'']) {
                let end = body.find(['"', '\''])?;
                return Some(body.get(..end)?.to_string());
            }
        }
    }
    None
}

/// The line breaks of Python's `str.splitlines`, which pip uses.
const PIP_LINE_BREAKS: [char; 10] = [
    '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
];
/// Options that pull in requirements from elsewhere (not read).
const PIP_NESTED: [&str; 6] = [
    "-r",
    "-c",
    "-e",
    "--requirement",
    "--constraint",
    "--editable",
];

/// The name before the first of `[<>=!~;@`, whitespace or a control character, skipping blank,
/// comment and option lines; a line ending in `\` continues on the next. `complete` is false for
/// a continuation and for nested requirement files and editable installs.
fn pip_names(text: &str) -> (Vec<String>, bool) {
    let stop = |c: char| "[<>=!~;@".contains(c) || c.is_whitespace() || c.is_control();
    let mut names = Vec::new();
    let mut complete = true;
    let mut joined = String::new();
    for part in text.replace("\r\n", "\n").split(PIP_LINE_BREAKS) {
        if let Some(head) = part.strip_suffix('\\') {
            complete = false;
            joined.push_str(head);
            continue;
        }
        joined.push_str(part);
        let line = joined.trim();
        if line.starts_with('-') {
            complete &= !PIP_NESTED.iter().any(|o| line.starts_with(o));
        } else if !line.starts_with('#') {
            let name = line.get(..line.find(stop).unwrap_or(line.len()));
            names.extend(name.filter(|n| !n.is_empty()).map(str::to_string));
        }
        joined.clear();
    }
    (names, complete)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection {
    pub tier: PolicyTier,
    pub evidence: Vec<TierEvidence>,
    pub evidence_truncated: bool,
    pub listing_truncated: bool,
    pub rules_version: String,
}

/// Pure. No rule matched → tier 2. A rule's `unless` cancels that rule only. A rule whose tier
/// is below the default (tier 2) needs a complete listing with nothing skipped: it rests on what
/// the repository does not contain, which a truncated listing or skipped content cannot show. Evidence: one entry per matching `when`
/// signal (per `paths` / `names` entry), sorted by tier descending then rule id, at most
/// [`MAX_EVIDENCE`].
pub fn detect(facts: &RepoFacts, rules: &TierRules) -> Detection {
    let mut tier: Option<PolicyTier> = None;
    let mut evidence = Vec::new();
    for rule in &rules.rules {
        if rule.tier < PolicyTier::Tier2 && !complete_listing(facts) {
            continue;
        }
        if rule.unless.iter().any(|s| !hits(s, facts).is_empty()) {
            continue;
        }
        let before = evidence.len();
        for signal in &rule.when {
            for (path, detail) in hits(signal, facts) {
                evidence.push(TierEvidence {
                    rule_id: rule.id.clone(),
                    signal: signal.kind(),
                    tier: rule.tier,
                    path: path.map(|p| clip(p, MAX_EVIDENCE_PATH)),
                    detail: detail.map(|d| clip(d, MAX_EVIDENCE_DETAIL)),
                });
            }
        }
        if evidence.len() > before {
            tier = tier.max(Some(rule.tier));
        }
    }
    evidence.sort_by(|a, b| b.tier.cmp(&a.tier).then_with(|| a.rule_id.cmp(&b.rule_id)));
    let evidence_truncated = evidence.len() > MAX_EVIDENCE;
    evidence.truncate(MAX_EVIDENCE);
    Detection {
        tier: tier.unwrap_or(PolicyTier::Tier2),
        evidence,
        evidence_truncated,
        listing_truncated: facts.listing_truncated,
        rules_version: rules_version(rules),
    }
}

/// `(path, detail)` of each hit; empty when the signal does not match.
fn hits(signal: &TierSignal, facts: &RepoFacts) -> Vec<(Option<String>, Option<String>)> {
    let first = |pred: &dyn Fn(&str) -> bool| facts.files.iter().find(|f| pred(f)).cloned();
    match signal {
        TierSignal::FileName { paths } => paths
            .iter()
            .filter_map(|p| first(&|f: &str| name_matches(f, p)))
            .map(|f| (Some(f), None))
            .collect(),
        TierSignal::FileExtension { ext } => {
            first(&|f: &str| extension(f).is_some_and(|e| e.eq_ignore_ascii_case(ext)))
                .map(|f| (Some(f), None))
                .into_iter()
                .collect()
        }
        TierSignal::DirHasFiles { dir } => {
            let prefix = format!("{}/", dir.trim_end_matches('/'));
            let under = |f: &str| {
                f.get(..prefix.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(&prefix))
            };
            first(&under)
                .map(|_| (Some(dir.clone()), None))
                .into_iter()
                .collect()
        }
        TierSignal::OnlyDocs {} => {
            let doc = |f: &String| {
                extension(f)
                    .is_some_and(|e| DOC_EXTENSIONS.iter().any(|d| e.eq_ignore_ascii_case(d)))
            };
            let only =
                complete_listing(facts) && !facts.files.is_empty() && facts.files.iter().all(doc);
            if only {
                vec![(None, None)]
            } else {
                Vec::new()
            }
        }
        TierSignal::Dependency { ecosystem, names } => names
            .iter()
            .filter_map(|n| {
                let n = ecosystem.normalize(n);
                facts
                    .dependencies
                    .iter()
                    .find(|(e, _, d)| e == ecosystem && *d == n)
                    .map(|(_, path, d)| {
                        (
                            Some(path.clone()),
                            Some(format!("{}: {d}", ecosystem.as_str())),
                        )
                    })
            })
            .collect(),
    }
}

fn complete_listing(facts: &RepoFacts) -> bool {
    !facts.listing_truncated && !facts.skipped_content
}

fn basename(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

fn name_matches(file: &str, pattern: &str) -> bool {
    if pattern.contains('/') {
        file.eq_ignore_ascii_case(pattern)
    } else {
        basename(file).eq_ignore_ascii_case(pattern)
    }
}

/// `None` for names without a dot and for dot files such as `.gitignore`.
fn extension(rel: &str) -> Option<&str> {
    let (stem, ext) = basename(rel).rsplit_once('.')?;
    (!stem.is_empty() && !ext.is_empty()).then_some(ext)
}

fn clip(s: String, max: usize) -> String {
    if s.chars().count() <= max {
        s
    } else {
        s.chars().take(max).collect()
    }
}

#[cfg(all(test, unix))]
mod fifo_tool;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn tmp() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("agent dock 測試-")
            .tempdir()
            .unwrap()
    }

    #[cfg(unix)]
    fn link_dir(target: &Path, link: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    #[cfg(windows)]
    fn link_dir(target: &Path, link: &Path) {
        junction::create(target, link).unwrap();
    }

    /// P2-10 §6 `manifest_behind_swapped_dir_skipped`: the walk lists `a/package.json`; between
    /// the first path check and the open, `a` becomes a link to a folder outside the root whose
    /// `package.json` depends on `stripe`. The open goes through the link (no-follow covers only
    /// the last component); the check after the read must discard it.
    #[test]
    fn manifest_behind_swapped_dir_skipped() {
        let repo = tmp();
        let outside = tmp();
        let a = repo.path().join("a");
        std::fs::create_dir(&a).unwrap();
        std::fs::write(a.join("package.json"), b"{}").unwrap();
        std::fs::write(outside.path().join("package.json"), PKG_STRIPE).unwrap();
        let mut swapped = false;
        let facts = with_hooks(repo.path(), Instant::now() + Duration::from_secs(60), {
            Hooks {
                before_read_dir: &mut |_| {},
                before_open: &mut |path: &Path| {
                    assert!(path.ends_with("a/package.json"));
                    std::fs::rename(&a, repo.path().join("a-old")).unwrap();
                    link_dir(outside.path(), &a);
                    swapped = true;
                },
            }
        });
        assert!(swapped);
        assert_eq!(facts.files, ["a/package.json"]);
        assert!(facts.dependencies.is_empty());
        assert!(facts.listing_truncated);
    }

    fn with_hooks(root: &Path, deadline: Instant, hooks: Hooks<'_>) -> RepoFacts {
        let scope = WorkspaceScope::new(&[root.to_path_buf()]).unwrap();
        collect_facts_with(&scope, root, &builtin_tier_rules(), deadline, LIMITS, hooks)
    }

    /// A directory swapped for a link between its path check and `read_dir`: the check after
    /// the read discards what was read through the link.
    #[test]
    fn dir_swapped_before_read_discarded() {
        let repo = tmp();
        let outside = tmp();
        let a = repo.path().join("a");
        touch(repo.path(), "a/x.md");
        touch(outside.path(), "secret.tla");
        let mut swapped = false;
        let facts = with_hooks(repo.path(), Instant::now() + Duration::from_secs(60), {
            Hooks {
                before_read_dir: &mut |path: &Path| {
                    if path.ends_with("a") {
                        std::fs::rename(&a, repo.path().join("a-old")).unwrap();
                        link_dir(outside.path(), &a);
                        swapped = true;
                    }
                },
                before_open: &mut |_| {},
            }
        });
        assert!(swapped);
        assert!(facts.files.is_empty(), "{:?}", facts.files);
        assert!(facts.listing_truncated);
    }

    /// The deadline is checked before every manifest, not only before the first.
    #[test]
    fn manifest_loop_checks_deadline() {
        let repo = tmp();
        touch(repo.path(), "a/package.json");
        put(repo.path(), "b/package.json", PKG_STRIPE);
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut opened = Vec::new();
        let facts = with_hooks(repo.path(), deadline, {
            Hooks {
                before_read_dir: &mut |_| {},
                before_open: &mut |path: &Path| {
                    opened.push(path.to_path_buf());
                    let left = deadline.saturating_duration_since(Instant::now());
                    std::thread::sleep(left + Duration::from_millis(20));
                },
            }
        });
        assert_eq!(facts.files, ["a/package.json", "b/package.json"]);
        assert_eq!(opened.len(), 1);
        assert!(facts.dependencies.is_empty());
        assert!(facts.stopped_by_deadline);
        assert!(facts.listing_truncated);
    }

    /// The manifest is replaced by a FIFO between its path check and the open: the open does
    /// not block (`O_NONBLOCK`) and the FIFO is not read.
    #[cfg(unix)]
    #[test]
    fn manifest_swapped_for_fifo_does_not_block() {
        let repo = tmp();
        let spare = tmp();
        touch(repo.path(), "package.json");
        let fifo = spare.path().join("fifo");
        fifo_tool::make(&fifo);
        let root = repo.path().to_path_buf();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let target = root.join("package.json");
            let facts = with_hooks(&root, Instant::now() + Duration::from_secs(60), {
                Hooks {
                    before_read_dir: &mut |_| {},
                    before_open: &mut |_| std::fs::rename(&fifo, &target).unwrap(),
                }
            });
            tx.send(facts).unwrap();
        });
        let facts = rx
            .recv_timeout(Duration::from_secs(30))
            .expect("open blocked");
        assert_eq!(facts.files, ["package.json"]);
        assert!(facts.dependencies.is_empty());
        assert!(facts.listing_truncated);
    }

    /// The manifest is replaced by a symlink to a file outside the root between its path check
    /// and the open: the open does not follow it (`O_NOFOLLOW`).
    #[cfg(unix)]
    #[test]
    fn manifest_swapped_for_symlink_not_followed() {
        let repo = tmp();
        let outside = tmp();
        touch(repo.path(), "package.json");
        let target = outside.path().join("package.json");
        std::fs::write(&target, PKG_STRIPE).unwrap();
        let manifest = repo.path().join("package.json");
        let facts = with_hooks(repo.path(), Instant::now() + Duration::from_secs(60), {
            Hooks {
                before_read_dir: &mut |_| {},
                before_open: &mut |_| {
                    std::fs::remove_file(&manifest).unwrap();
                    std::os::unix::fs::symlink(&target, &manifest).unwrap();
                },
            }
        });
        assert!(facts.dependencies.is_empty());
        assert!(facts.listing_truncated);
    }

    fn walk_with(root: &Path, files: usize, visited: usize) -> RepoFacts {
        let scope = WorkspaceScope::new(&[root.to_path_buf()]).unwrap();
        let limits = Limits { files, visited };
        let later = Instant::now() + Duration::from_secs(60);
        let hooks = Hooks {
            before_read_dir: &mut |_| {},
            before_open: &mut |_| {},
        };
        collect_facts_with(&scope, root, &builtin_tier_rules(), later, limits, hooks)
    }

    const PKG_STRIPE: &[u8] = br#"{"dependencies": {"stripe": "1"}}"#;

    fn put(root: &Path, rel: &str, content: &[u8]) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn touch(root: &Path, rel: &str) {
        put(root, rel, b"");
    }

    /// The same boundaries as the full-size `tier_detect` tests, with small limits.
    #[test]
    fn file_limit_boundary() {
        let repo = tmp();
        for i in 0..31 {
            touch(repo.path(), &format!("d{}/f{i:02}.md", i % 3));
        }
        let all = walk_with(repo.path(), 31, 1000);
        assert_eq!(all.files.len(), 31);
        assert!(!all.listing_truncated);
        let cut = walk_with(repo.path(), 30, 1000);
        assert_eq!(cut.files, all.files[..30]);
        assert!(cut.listing_truncated);
        assert!(!cut.stopped_by_deadline);
    }

    #[test]
    fn visited_limit_boundary() {
        // 40 empty directories and one file, all in the root: 41 entries.
        let repo = tmp();
        for i in 0..40 {
            std::fs::create_dir(repo.path().join(format!("e{i:02}"))).unwrap();
        }
        touch(repo.path(), "z.tla");
        let all = walk_with(repo.path(), 1000, 41);
        assert_eq!(
            (all.files, all.listing_truncated),
            (vec!["z.tla".into()], false)
        );
        let cut = walk_with(repo.path(), 1000, 40);
        assert_eq!((cut.files, cut.listing_truncated), (vec![], true));

        // Spread: 5 + 5 × 8 directories and one file in the last one: 46 entries.
        let repo = tmp();
        for d in 0..5 {
            for i in 0..8 {
                std::fs::create_dir_all(repo.path().join(format!("d{d}/e{i}"))).unwrap();
            }
        }
        touch(repo.path(), "d4/zz.tla");
        let all = walk_with(repo.path(), 1000, 46);
        assert_eq!(
            (all.files, all.listing_truncated),
            (vec!["d4/zz.tla".into()], false)
        );
        let cut = walk_with(repo.path(), 1000, 45);
        assert_eq!((cut.files, cut.listing_truncated), (vec![], true));
    }

    #[test]
    fn cargo_scanner_edge_cases() {
        let (names, complete) = cargo_names(
            "[[bin]]\nraft = 1\n[dependencies] # c\n'q' = 1\nx = { package = \"openraft\" }\n[dependencies.\"r\"]\npackage = \"async_stripe\"\n[package.metadata]\nopenraft = 1\n",
        );
        assert_eq!(names, ["q", "openraft", "x", "r", "async_stripe"]);
        assert!(complete);

        // §6 `cargo_line_scanner`: a key under `[package]` is not a dependency (the token scan
        // in `manifest_names` may still count it).
        let (names, complete) = cargo_names(
            "[package]\nraft = \"1\"\n[dependencies]\nopenraft = \"0.9\"\nserde = { version = \"1\", features = [\"raft\"] }\n[dependencies.raft]\nversion = \"0.7\"\n[features]\nopenraft = []\n",
        );
        assert_eq!(names, ["openraft", "serde", "raft"]);
        assert!(complete);

        // Lines inside an array or a multi-line string are neither headers nor keys.
        let (names, complete) = cargo_names(
            "[dependencies]\na = [\n[1],\nb = 1,\n]\ns = \"\"\"\n[package]\nc = 1\n\"\"\"\nd = 'x]'\ne = \"y\\\"[\"\nf = 1\n",
        );
        assert_eq!(names, ["a", "s", "d", "e", "f"]);
        assert!(complete);

        // Only a whole line (a comment may follow) is a header.
        assert!(cargo_names("[dependencies] x\nq = 1\n").0.is_empty());
        assert_eq!(cargo_names("[dependencies] # c\nq = 1\n").0, ["q"]);

        for open in [
            "[dependencies]\na = [\n",
            "[dependencies]\na = '''\n",
            "[dependencies]\na = \"x\n",
            "[dependencies]\na = ]\n",
            "[dependencies\na = 1\n",
        ] {
            assert!(!cargo_names(open).1, "{open}");
        }
    }

    #[test]
    fn pip_scanner_edge_cases() {
        let (names, complete) = pip_names("a\r\nb\\\r\nc\n# d\n--index-url x\ne\u{85}f\tg\n");
        assert_eq!(names, ["a", "bc", "e", "f"]);
        assert!(!complete);
        let (names, complete) = pip_names("a\n--index-url x\n");
        assert_eq!(names, ["a"]);
        assert!(complete);
    }
}
