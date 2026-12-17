//! The read-only tier detector (P2-10 §5 steps 2–3).
//!
//! [`collect_facts`] lists file names with `read_dir` and reads named dependency manifests; it
//! never executes, builds or installs anything from the repository and runs no Git command.
//! Every directory goes through the P4-1 scope check before and after it is read (a directory
//! swapped in between is discarded); links and junctions are never followed, and like skip dirs
//! (other than the root's `.git`) they set `skipped_content`. Every limit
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
/// Top-level keys that override which package a name resolves to.
const NPM_REPLACEMENTS: [&str; 3] = ["overrides", "resolutions", "pnpm"];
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
    /// Every listed file has one of `extensions` and is not a manifest the detector reads.
    OnlyDocs {
        extensions: Vec<String>,
    },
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
            Self::OnlyDocs { .. } => TierSignalKind::OnlyDocs,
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
    rules_from(BUILTIN_JSON)
}

fn rules_from(json: &str) -> TierRules {
    serde_json::from_str::<TierRules>(json)
        .ok()
        .filter(valid_table)
        .unwrap_or(TierRules {
            version: 0,
            skip_dirs: Vec::new(),
            rules: Vec::new(),
        })
}

/// The Cargo and pip scanners report extra names, so a `dependency` signal may only make a rule
/// above tier 2 match or cancel one below it: in a low rule's `when` or a high rule's `unless`,
/// an extra name would lower the suggestion.
fn valid_table(rules: &TierRules) -> bool {
    let mut ids = BTreeSet::new();
    let dependency = |s: &TierSignal| matches!(s, TierSignal::Dependency { .. });
    rules.rules.iter().all(|r| {
        (1..=64).contains(&r.id.chars().count())
            && ids.insert(r.id.as_str())
            && !r.when.is_empty()
            && r.when.iter().chain(&r.unless).all(valid_signal)
            && !(r.tier < PolicyTier::Tier2 && r.when.iter().any(dependency))
            && !(r.tier > PolicyTier::Tier2 && r.unless.iter().any(dependency))
            && !r.message.en_us.trim().is_empty()
            && !r.message.zh_tw.trim().is_empty()
    })
}

fn valid_signal(signal: &TierSignal) -> bool {
    let word = |w: &String| !w.trim().is_empty();
    let ext = |e: &String| word(e) && !e.starts_with('.');
    match signal {
        TierSignal::FileName { paths } => !paths.is_empty() && paths.iter().all(word),
        TierSignal::FileExtension { ext: e } => ext(e),
        TierSignal::DirHasFiles { dir } => word(dir),
        TierSignal::OnlyDocs { extensions } => !extensions.is_empty() && extensions.iter().all(ext),
        TierSignal::Dependency { names, .. } => !names.is_empty() && names.iter().all(word),
    }
}

pub fn rules_version(rules: &TierRules) -> String {
    format!("builtin-{}", rules.version)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoFacts {
    /// Repository-relative, `/`-separated, in walk order.
    pub files: Vec<String>,
    pub listing_truncated: bool,
    /// A skip dir other than the root's `.git`, a link, junction or other reparse point, or a
    /// special file was left out; like a truncated listing it may hide code, so rules below
    /// tier 2 and `only_docs` do not hold.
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
        let Some(entries) = self.read(&before, depth) else {
            return;
        };
        if allowed(self.scope, path).as_ref() != Some(&before) {
            self.truncated = true;
            return;
        }
        let child = |name: &str| {
            if rel.is_empty() {
                name.to_string()
            } else {
                format!("{rel}/{name}")
            }
        };
        // Files before subdirectories, so a limit hit deeper down cannot hide a root manifest.
        let (files, dirs): (Vec<_>, Vec<_>) = entries
            .into_iter()
            .partition(|(_, kind)| matches!(kind, Kind::File));
        for (name, _) in files {
            if self.files.len() >= self.limits.files {
                self.stop();
                return;
            }
            self.files.push(child(&name));
        }
        for (name, _) in dirs {
            if self.stopped {
                return;
            }
            if depth + 1 >= MAX_DEPTH {
                self.truncated = true;
            } else {
                self.dir(&path.join(&name), &child(&name), depth + 1);
            }
        }
    }

    /// The entries sorted by name, or `None` when a limit or the deadline cut the read short
    /// (then nothing of this directory is used, so the result does not depend on OS order).
    fn read(&mut self, dir: &ScopedPath, depth: usize) -> Option<Vec<(String, Kind)>> {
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
                    // The root's `.git` holds the history of the listed files, not other content.
                    self.skipped |= !(depth == 0 && is_git_dir(&name, cfg!(windows)));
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

/// Windows file names are case-insensitive, so `.GIT` there is the same directory Git uses.
/// `windows` is a parameter so that both rules are tested on every platform.
fn is_git_dir(name: &str, windows: bool) -> bool {
    if windows {
        name.eq_ignore_ascii_case(".git")
    } else {
        name == ".git"
    }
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

/// A `.txt` that is, by pip convention, a requirements or constraints file the detector does not
/// read (`requirements_dev.txt`, `dev-requirements.txt`, `requirements/base.txt`,
/// `constraints-ci.txt`): never documentation.
fn requirements_like(rel: &str) -> bool {
    let name = basename(rel).to_ascii_lowercase();
    let dirs = rel.rsplit_once('/').map_or("", |(dirs, _)| dirs);
    name.ends_with(".txt")
        && (name.contains("requirements")
            || name.starts_with("constraints")
            || dirs
                .split('/')
                .any(|d| d.eq_ignore_ascii_case("requirements")))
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
    let (mut names, mut parsed) = if ecosystem == Ecosystem::Pip {
        pip_names(&text)
    } else {
        cargo_names(&text)
    };
    if ecosystem == Ecosystem::Cargo {
        // The line scanner reads escaped names undecoded; only the token scan sees them.
        let (unescaped, known) = toml_unescape(&text);
        parsed &= known && unescaped == text;
        // Joined lines only add names that were split; the original tokens stay, because a
        // line-ending backslash in a comment would otherwise glue the next line's first name on.
        if unescaped != text {
            names.extend(tokens(&unescaped, ecosystem));
        }
    }
    names.extend(tokens(&text, ecosystem));
    (names, decoded && parsed)
}

fn tokens(text: &str, ecosystem: Ecosystem) -> impl Iterator<Item = String> + '_ {
    let part = move |c: char| {
        c.is_alphanumeric() || c == '-' || c == '_' || (ecosystem == Ecosystem::Pip && c == '.')
    };
    text.split(move |c: char| !part(c))
        .filter(|t| !t.is_empty())
        .map(str::to_string)
}

/// TOML basic-string `\uXXXX` / `\UXXXXXXXX` (and the newer `\xHH`) escapes decoded anywhere in the
/// text (also in literal strings and comments: extra names only make the suggestion stricter). A
/// backslash followed by white space is a line-ending backslash: it and all white space after it
/// are dropped, so a name split over two lines is joined (`"""async-\` newline `stripe"""`). Any
/// other escape, `\` included, is kept as written. The flag is false when the text has a
/// line-ending backslash or a backslash followed by anything but `b t n f r " \\` or a
/// decodable `\u` / `\U` / `\x`: the names are then not trusted.
fn toml_unescape(text: &str) -> (String, bool) {
    let mut known = true;
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('\\') {
        out.push_str(rest.get(..at).unwrap_or_default());
        let tail = rest.get(at..).unwrap_or_default();
        let digits = match tail.as_bytes().get(1) {
            Some(b'u') => 4,
            Some(b'U') => 8,
            Some(b'x') => 2,
            _ => 0,
        };
        let decoded = tail
            .get(2..2 + digits)
            .filter(|h| digits > 0 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|h| u32::from_str_radix(h, 16).ok())
            .and_then(char::from_u32);
        let used = match decoded {
            Some(c) => {
                out.push(c);
                2 + digits
            }
            None => {
                let after = tail.get(1..).unwrap_or_default();
                let next = after.chars().next();
                if next.is_some_and(char::is_whitespace) {
                    known = false;
                    tail.len() - after.trim_start().len()
                } else {
                    known &=
                        next.is_some_and(|c| matches!(c, 'b' | 't' | 'n' | 'f' | 'r' | '"' | '\\'));
                    let used = 1 + next.map_or(0, char::len_utf8);
                    out.push_str(tail.get(..used).unwrap_or_default());
                    used
                }
            }
        };
        rest = tail.get(used..).unwrap_or_default();
    }
    out.push_str(rest);
    (out, known)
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

/// The keys of `dependencies`, `devDependencies`, `peerDependencies` and `optionalDependencies`
/// and the packages their `npm:` aliases name; every occurrence of a duplicated key counts.
/// serde_json's recursion limit bounds nesting.
fn npm_names(bytes: &[u8]) -> (Vec<String>, bool) {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let mut found = NpmNames {
        names: Vec::new(),
        complete: true,
    };
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let parsed = de.deserialize_map(NpmTop(&mut found)).is_ok() && de.end().is_ok();
    (found.names, parsed && found.complete)
}

struct NpmNames {
    names: Vec<String>,
    /// False when a spec names its package somewhere that is not read (git, URL, path).
    complete: bool,
}

/// `npm:<name>[@<range>]` (the prefix in any case, as npm reads it) adds `<name>`, and its range
/// must pass `npm_registry_spec` (an empty one is `latest`). `workspace:` names a package of the
/// same repository. Any other spec is complete only when `npm_registry_spec` accepts it; the rest
/// (path, tarball, `file:`, `link:`, git, URL, GitHub shorthand) is not read, and the name its
/// last path component starts with is added (a `file:` or `link:` prefix is dropped first).
/// The `npm:` and `workspace:` prefixes are matched on the text as written: npm-package-arg does
/// not trim before it looks for them, so ` npm:x/y` is a directory there.
fn npm_spec(spec: &str, found: &mut NpmNames) {
    let alias = spec
        .get(..4)
        .filter(|p| p.eq_ignore_ascii_case("npm:"))
        .and_then(|_| spec.get(4..));
    if let Some(alias) = alias {
        // A scoped name starts with `@`; the version follows the next `@`.
        let at = alias
            .get(1..)
            .and_then(|r| r.find('@'))
            .map_or(alias.len(), |i| i + 1);
        found.names.extend(alias.get(..at).map(str::to_string));
        let range = alias.get(at + 1..).unwrap_or_default();
        found.complete &= range.is_empty() || npm_registry_spec(range);
    } else if spec.starts_with("workspace:") {
    } else if !npm_registry_spec(spec) {
        let spec = spec.trim_matches([' ', '\t']);
        found.complete = false;
        let prefix = spec
            .get(..5)
            .filter(|p| p.eq_ignore_ascii_case("file:") || p.eq_ignore_ascii_case("link:"));
        let rest = prefix.and_then(|_| spec.get(5..)).unwrap_or(spec);
        match pip_archive_name(rest) {
            Some(name) => found.names.push(name),
            None => found.names.extend(bare_names(rest)),
        }
    }
}

/// A spec that is not a path (`stripe-7.0.0.tar_gz`, `stripe.tar-gz`): the whole text, the part
/// before the first `.` and the part before the first `-<digit>`. Extra names only make the
/// suggestion stricter.
fn bare_names(spec: &str) -> Vec<String> {
    let digit = spec
        .as_bytes()
        .windows(2)
        .position(|w| matches!(w, [b'-', d] if d.is_ascii_digit()));
    let cuts = [spec.find('.'), digit];
    let mut names = vec![spec.to_string()];
    names.extend(
        cuts.into_iter()
            .flatten()
            .filter_map(|i| spec.get(..i))
            .map(str::to_string),
    );
    names.retain(|n| !n.is_empty());
    names
}

/// An allow-list: true only for what npm resolves from the registry by name, which is a dist-tag
/// or a semver range (npm-package-arg, node-semver). Everything else is a path, a tarball or a
/// source npm fetches elsewhere. npm-package-arg decides by exclusion (any `\` means a file on
/// Windows, `/[.](?:tgz|tar.gz|tar)$/i` means a tarball, where the middle `.` of `tar.gz` is not
/// escaped and so matches any character in npm 10), so this never lists the other forms; a spec
/// this does not recognise is not trusted. Every class below is ASCII only, so any other character
/// (a Unicode space included) fails by construction; the text is trimmed and split on `' '` and
/// `'\t'` only (npm trims with JavaScript's wider set).
/// - A `.tar` or `.tgz` anywhere (in any case) is refused first, whichever branch it would match.
/// - dist-tag: `^[A-Za-z][A-Za-z0-9_-]*$`; no `.`, so no file extension can be spelled.
/// - range: `||`-separated sets of comparators; each is an optional operator (`^ ~ ~> >= <= > < =`),
///   an optional `v`, and a strict node-semver version: one to three dot-separated parts, each
///   digits or `x` `X` `*`, then an optional `-prerelease` and `+build` of `.`-separated
///   `[0-9A-Za-z-]+` identifiers. A lone `-` joins a hyphen range.
fn npm_registry_spec(spec: &str) -> bool {
    let spec = spec.trim_matches([' ', '\t']);
    let lower = spec.to_ascii_lowercase();
    if spec.is_empty() || lower.contains(".tar") || lower.contains(".tgz") {
        return false;
    }
    let dist_tag = spec.starts_with(|c: char| c.is_ascii_alphabetic())
        && spec
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    let range = spec.split("||").all(|set| {
        let words: Vec<&str> = set.split([' ', '\t']).filter(|w| !w.is_empty()).collect();
        words.iter().any(|w| *w != "-") && words.iter().all(|w| *w == "-" || npm_comparator(w))
    });
    dist_tag || range
}

fn npm_comparator(word: &str) -> bool {
    let version = word.trim_start_matches(['^', '~', '>', '<', '=']);
    let version = version.strip_prefix('v').unwrap_or(version);
    let (version, build) = version
        .split_once('+')
        .map_or((version, None), |(v, b)| (v, Some(b)));
    let (core, pre) = version
        .split_once('-')
        .map_or((version, None), |(c, p)| (c, Some(p)));
    let ids = |list: Option<&str>| {
        list.is_none_or(|l| {
            l.split('.').all(|id| {
                !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            })
        })
    };
    let parts: Vec<&str> = core.split('.').collect();
    (1..=3).contains(&parts.len())
        && parts.iter().all(|p| {
            matches!(*p, "x" | "X" | "*")
                || (!p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        })
        && ids(pre)
        && ids(build)
}

struct NpmTop<'a>(&'a mut NpmNames);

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
            } else if NPM_REPLACEMENTS.contains(&key.as_str()) {
                // These replace what a dependency resolves to (an alias, a path) and are not read.
                names.complete = false;
                map.next_value::<IgnoredAny>()?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(())
    }
}

struct NpmSection<'a>(&'a mut NpmNames);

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
            self.0.names.push(name);
            match map.next_value::<serde_json::Value>()? {
                serde_json::Value::String(spec) => npm_spec(&spec, self.0),
                _ => self.0.complete = false,
            }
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
/// Options that add no requirement (written in full: pip also takes abbreviations, which are not
/// trusted). Any other option, `-r`, `-c` and `-e` included, pulls in something not read here.
const PIP_OPTIONS: [&str; 14] = [
    "-i",
    "--index-url",
    "--extra-index-url",
    "--no-index",
    "-f",
    "--find-links",
    "--trusted-host",
    "--pre",
    "--hash",
    "--require-hashes",
    "--only-binary",
    "--no-binary",
    "--prefer-binary",
    "--use-feature",
];
const PIP_ARCHIVES: [&str; 7] = [
    ".whl", ".zip", ".tar.gz", ".tgz", ".tar.bz2", ".tar.xz", ".tar",
];

/// The name before the first of `[<>=!~;@`, whitespace or a control character, skipping blank,
/// comment and option lines; a line ending in `\` continues on the next. A URL, path or archive
/// adds the name its file name starts with. `complete` is false for a continuation, an option
/// not in [`PIP_OPTIONS`] and a URL, path or archive.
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
        // pip expands `${VAR}` in a requirements file from its environment.
        complete &= !line.contains("${");
        if line.starts_with('-') {
            let option = line.split(|c: char| c.is_whitespace() || c == '=').next();
            complete &= option.is_some_and(|o| PIP_OPTIONS.contains(&o));
        } else if !line.starts_with('#') {
            let name = line.get(..line.find(stop).unwrap_or(line.len()));
            match name.and_then(pip_archive_name) {
                Some(archive) => {
                    complete = false;
                    names.push(archive);
                }
                None => names.extend(name.filter(|n| !n.is_empty()).map(str::to_string)),
            }
        }
        joined.clear();
    }
    (names, complete)
}

/// For a URL, path or archive: the file name up to the first `-<digit>` (wheel and sdist names),
/// else without the archive extension. `None` for a plain requirement name.
fn pip_archive_name(spec: &str) -> Option<String> {
    let path = spec.split(['#', '?']).next().unwrap_or(spec);
    let lower = path.to_ascii_lowercase();
    let archive = PIP_ARCHIVES.iter().find(|e| lower.ends_with(*e));
    if archive.is_none() && !spec.contains(['/', '\\', ':']) && !spec.starts_with('.') {
        return None;
    }
    let file = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let version = file
        .as_bytes()
        .windows(2)
        .position(|w| matches!(w, [b'-', d] if d.is_ascii_digit()));
    let end = version.or(archive.map(|e| file.len().saturating_sub(e.len())));
    Some(file.get(..end.unwrap_or(file.len()))?.to_string())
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
        TierSignal::OnlyDocs { extensions } => {
            let doc = |f: &String| {
                manifest_kind(f).is_none()
                    && !requirements_like(f)
                    && extension(f)
                        .is_some_and(|e| extensions.iter().any(|d| e.eq_ignore_ascii_case(d)))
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
        nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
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
    fn git_dir_name_rule_per_platform() {
        assert!(is_git_dir(".git", false) && is_git_dir(".git", true));
        assert!(!is_git_dir(".GIT", false) && is_git_dir(".GIT", true));
        assert!(!is_git_dir(".git ", true) && !is_git_dir("x.git", true));
    }

    /// A directory's files are listed before its subdirectories are walked, so a small file limit
    /// still lists the root manifest.
    #[test]
    fn root_files_listed_before_subdirs() {
        let repo = tmp();
        for i in 0..3 {
            touch(repo.path(), &format!("a/f{i}.md"));
        }
        put(repo.path(), "package.json", PKG_STRIPE);
        let got = walk_with(repo.path(), 3, 1000);
        assert_eq!(got.files, ["package.json", "a/f0.md", "a/f1.md"]);
        assert_eq!(got.dependencies.len(), 1);
        assert!(got.listing_truncated);
    }

    /// §5 step 3: the deadline is checked every 1 000 entries while one directory is read.
    #[test]
    fn read_loop_checks_deadline() {
        let repo = tmp();
        for i in 0..1500 {
            touch(repo.path(), &format!("f{i:04}.md"));
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut reached = false;
        let facts = with_hooks(repo.path(), deadline, {
            Hooks {
                before_read_dir: &mut |_| {
                    let left = deadline.saturating_duration_since(Instant::now());
                    std::thread::sleep(left + Duration::from_millis(20));
                    reached = true;
                },
                before_open: &mut |_| {},
            }
        });
        // The hook runs after the check before `read_dir`: on a machine so slow that the deadline
        // passed before it, the walk would stop there and this test would prove nothing.
        assert!(reached, "the deadline passed before the directory was read");
        assert!(facts.files.is_empty(), "{}", facts.files.len());
        assert!(facts.stopped_by_deadline);
        assert!(facts.listing_truncated);
    }

    fn rule(tier: u8, when: &str, unless: &str) -> String {
        format!(
            r#"{{"version": 7, "skip_dirs": [], "rules": [{{"id": "t", "tier": {tier},
                "when": [{when}], "unless": [{unless}], "message": {{"en_us": "x", "zh_tw": "x"}}}}]}}"#
        )
    }

    /// Rules that could lower a suggestion through the scanners' extra names, and empty or
    /// malformed signals, reject the whole table (version 0: every repository is tier 2).
    #[test]
    fn table_rejects_rules_that_could_lower() {
        let dep = r#"{"signal": "dependency", "ecosystem": "npm", "names": ["x"]}"#;
        let file = r#"{"signal": "file_name", "paths": ["a"]}"#;
        let ok = [
            rule(3, dep, file),
            rule(0, file, dep),
            rule(2, dep, dep),
            rule(4, r#"{"signal": "file_extension", "ext": "tla"}"#, ""),
        ];
        for json in ok {
            assert_eq!(rules_from(&json).version, 7, "{json}");
        }
        let bad = [
            rule(0, dep, ""),
            rule(1, dep, ""),
            rule(3, file, dep),
            rule(4, file, dep),
            rule(3, r#"{"signal": "file_name", "paths": []}"#, ""),
            rule(3, r#"{"signal": "file_name", "paths": [" "]}"#, ""),
            rule(
                3,
                r#"{"signal": "dependency", "ecosystem": "npm", "names": []}"#,
                "",
            ),
            rule(
                3,
                r#"{"signal": "dependency", "ecosystem": "npm", "names": [""]}"#,
                "",
            ),
            rule(3, r#"{"signal": "dir_has_files", "dir": ""}"#, ""),
            rule(3, r#"{"signal": "file_extension", "ext": ".tla"}"#, ""),
            rule(3, r#"{"signal": "file_extension", "ext": ""}"#, ""),
            rule(0, r#"{"signal": "only_docs", "extensions": []}"#, ""),
            rule(0, r#"{"signal": "only_docs", "extensions": [".md"]}"#, ""),
            rule(0, file, r#"{"signal": "file_name", "paths": []}"#),
        ];
        for json in bad {
            let got = rules_from(&json);
            assert_eq!((got.version, got.rules.len()), (0, 0), "{json}");
        }
        assert_eq!(rules_from("{").version, 0);
        assert_eq!(rules_from(BUILTIN_JSON), builtin_tier_rules());
        assert_ne!(builtin_tier_rules().version, 0);
    }

    /// Differential helper against npm-package-arg: reads a JSON array of specs from
    /// `AGENTDOCK_NPA_IN` and writes the ones `npm_names` calls complete to `AGENTDOCK_NPA_OUT`.
    #[test]
    #[ignore = "helper for the npm-package-arg comparison; needs AGENTDOCK_NPA_IN and AGENTDOCK_NPA_OUT"]
    fn npm_spec_complete_dump() {
        let input = std::env::var("AGENTDOCK_NPA_IN").expect("AGENTDOCK_NPA_IN");
        let output = std::env::var("AGENTDOCK_NPA_OUT").expect("AGENTDOCK_NPA_OUT");
        let specs: Vec<String> = serde_json::from_slice(&std::fs::read(input).unwrap()).unwrap();
        let complete: Vec<&String> = specs
            .iter()
            .filter(|s| {
                let json = serde_json::json!({ "dependencies": { "x": s } }).to_string();
                npm_names(json.as_bytes()).1
            })
            .collect();
        std::fs::write(output, serde_json::to_vec(&complete).unwrap()).unwrap();
    }

    #[test]
    fn npm_registry_spec_is_an_allow_list() {
        for ok in [
            "^1.2.3",
            "~1.2",
            "~>1.2",
            ">=1 <2 || 3.x",
            "<=2.0.0",
            "=1.0.0",
            "1.2.3-beta.1+build.5",
            "1.x",
            "1.2.X",
            "v2.0.0",
            "1.2.3 - 2.3.4",
            " 1.0.0 ",
            "*",
            "latest",
            "next",
            "beta-2",
            "a_b",
            "Latest-2_x",
            "\t1.0.0\t",
            "1.0.0\t||\t2",
            "=v1.2.3",
            ">=1.2.3-rc.1 <2.0.0-0",
            "1.2.3+20240101",
        ] {
            assert!(npm_registry_spec(ok), "{ok}");
        }
        for bad in [
            "",
            " ",
            ".",
            "..",
            "-",
            "||",
            "1.0.0 ||",
            r"vendor\stripe",
            r"lib\stripe",
            r"~\x",
            "~/x",
            "a/b",
            "a:b",
            "x.tar-gz",
            "1.2.3-a.tar",
            "1.2.3-a.tgz",
            "1.2.3-beta.TAR_GZ",
            "1.2.3+x.tar",
            "\u{e9}",
            "\u{e9}a",
            "x.tar_gz",
            "stripe-7.0.0.tar_gz",
            "stripe.tar-gz",
            "STRIPE.TAR_GZ",
            "stripe.tarXgz",
            "1.tarxgz",
            "1.0.0.tar+gz",
            "1.0.0.tgz",
            "1.2.3.4",
            "1.2.3.4.5",
            "latest.1",
            "a_b.c",
            "1v",
            "1..2",
            "1.2.3-",
            "1.2.3-a..b",
            "1.2.3+",
            "1.2.3-a_b",
            "1.0.0\u{a0}",
            "\u{a0}1.0.0",
            "1.0.0\u{2003}|| 2",
            "1.0.0\n",
            "1.0.0\r",
            "x.tar",
            "x.tar ",
            " x.TGZ ",
            "X-1.TGZ",
            "s.tar.gz",
            "git+https://h/x",
            "github:a/b",
            "file:x",
            "link:x",
            "http://h/x.tgz",
            "1.0.0#x",
            "@a/b",
            "^",
            "^ 1",
            "_x",
            "-x",
            "1.0.0\u{e9}",
        ] {
            assert!(!npm_registry_spec(bad), "{bad:?}");
        }
    }

    #[test]
    fn manifest_scanner_escapes_and_aliases() {
        let (names, complete) = npm_names(
            br#"{"dependencies": {"a": "npm:@s/p@1", "b": "npm:q", "c": "^1", "d": "workspace:^"}}"#,
        );
        assert_eq!(names, ["a", "@s/p", "b", "q", "c", "d"]);
        assert!(complete);
        for spec in [
            "git://x/y",
            "http://x/y.tgz",
            "file:x",
            "link:x",
            "github:u/r",
            "u/r",
            "./x",
            "npm:q@git+https://x",
            // A local path or tarball without `:` or `/` (npm reads these as files).
            ".",
            "..",
            r"..\vendor\stripe",
            r"\x",
            "x-1.0.tgz",
            "X-1.0.TAR.GZ",
            "x.tar",
            "C:x",
        ] {
            let json = format!(
                r#"{{"dependencies": {{"a": "{}"}}}}"#,
                spec.replace('\\', "\\\\")
            );
            assert!(!npm_names(json.as_bytes()).1, "{spec}");
        }

        assert_eq!(
            toml_unescape(r"a\u0062c\U00000064\\u0065"),
            (r"abcd\\u0065".to_string(), true)
        );
        assert_eq!(
            toml_unescape(r"\u00zz\U1"),
            (r"\u00zz\U1".to_string(), false)
        );
        // `from_str_radix` alone would take a sign.
        assert_eq!(toml_unescape(r"\u+041"), (r"\u+041".to_string(), false));
        // An escape the known list lacks is not trusted; the known ones are.
        for unknown in [r"\xzz", r"\e", r"a\", r"\é", r"\x7"] {
            assert!(!toml_unescape(unknown).1, "{unknown}");
        }
        assert_eq!(toml_unescape(r"\x71"), ("q".to_string(), true));
        for plain in [r#"\b\t\n\f\r\"\\"#, "C:/x"] {
            assert!(toml_unescape(plain).1, "{plain}");
        }
        // A line-ending backslash drops itself and all white space after it, so a name split over
        // two lines is joined for the token scan, and the text is not trusted.
        for split in ["a\\\n  b", "a\\\r\n\t b", "a\\ \n\n b"] {
            assert_eq!(toml_unescape(split), ("ab".to_string(), false), "{split:?}");
        }
        let (names, complete) = manifest_names(
            Ecosystem::Cargo,
            b"[dependencies.pay]\npackage = \"\"\"async-\\\n    stripe\"\"\"\n",
        );
        assert!(names.iter().any(|n| n == "async-stripe"), "{names:?}");
        assert!(!complete);
        let (names, complete) =
            manifest_names(Ecosystem::Cargo, b"[dependencies]\n\"\\u0071\" = 1\n");
        assert!(names.iter().any(|n| n == "q"), "{names:?}");
        assert!(!complete);

        let (names, complete) =
            pip_names("x-1.0.tar.gz\n../y_z-2-py3-none-any.whl\nC:\\w\\v-3.zip\n");
        assert_eq!(names, ["x", "y_z", "v"]);
        assert!(!complete);
        // pip installs the project at a bare `.` path.
        assert!(!pip_names(".[dev]\n").1);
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
