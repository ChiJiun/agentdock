//! The read-only tier detector (P2-10 §5 steps 2–3).
//!
//! [`collect_facts`] lists file names with `read_dir` and reads named dependency manifests; it
//! never executes, builds or installs anything from the repository and runs no Git command.
//! Every directory goes through the P4-1 scope check before and after it is read (a directory
//! swapped in between is discarded); links and junctions are never followed. Every limit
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
/// Same limit as the schema's `TierBasis.evidence` `maxItems`.
pub const MAX_EVIDENCE: usize = MAX_TIER_EVIDENCE;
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

/// Matches when any `when` signal matches and no `unless` signal does.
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
    collect_facts_with(scope, root, rules, deadline, LIMITS, &mut |_| {})
}

/// `limits` is [`LIMITS`] outside tests (small limits test the same boundaries quickly).
/// `before_open` runs between a manifest's first path check and its open (a test swaps a
/// directory there).
fn collect_facts_with(
    scope: &WorkspaceScope,
    root: &Path,
    rules: &TierRules,
    deadline: Instant,
    limits: Limits,
    before_open: &mut dyn FnMut(&Path),
) -> RepoFacts {
    let mut walk = Walk {
        scope,
        skip_dirs: &rules.skip_dirs,
        limits,
        deadline,
        visited: 0,
        files: Vec::new(),
        truncated: false,
        by_deadline: false,
        stopped: false,
    };
    let mut dependencies = BTreeSet::new();
    match dunce::canonicalize(root) {
        Ok(base) => {
            let base = plain(&base);
            walk.dir(&base, "", 0);
            walk.manifests(&base, rules, before_open, &mut dependencies);
        }
        Err(_) => walk.truncated = true,
    }
    RepoFacts {
        files: walk.files,
        listing_truncated: walk.truncated,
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

struct Walk<'a> {
    scope: &'a WorkspaceScope,
    skip_dirs: &'a [String],
    limits: Limits,
    deadline: Instant,
    visited: usize,
    files: Vec<String>,
    truncated: bool,
    by_deadline: bool,
    stopped: bool,
}

enum Kind {
    File,
    Dir,
}

impl Walk<'_> {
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
                Some(Kind::Dir) if self.skip_dirs.contains(&name) => {}
                Some(kind) => entries.push((name, kind)),
                None => {}
            }
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        Some(entries)
    }

    fn manifests(
        &mut self,
        base: &Path,
        rules: &TierRules,
        before_open: &mut dyn FnMut(&Path),
        out: &mut BTreeSet<(Ecosystem, String, String)>,
    ) {
        let wanted = wanted_names(rules);
        let manifests: Vec<(Ecosystem, String)> = self
            .files
            .iter()
            .filter_map(|f| Some((manifest_kind(f)?, f.clone())))
            .collect();
        for (i, (ecosystem, rel)) in manifests.into_iter().enumerate() {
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
            let Some(bytes) = read_manifest(self.scope, &path, before_open) else {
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

/// The last component is opened without following a link; an intermediate directory swapped
/// for a link is caught by the path check before the open and after the read (and on Unix by
/// comparing device and inode). A swap and swap-back between the checks is the residual window
/// P4-1 documents (no handle-level path API on Windows without a new crate).
fn read_manifest(
    scope: &WorkspaceScope,
    path: &Path,
    before_open: &mut dyn FnMut(&Path),
) -> Option<Vec<u8>> {
    let before = allowed(scope, path)?;
    before_open(path);
    let mut file = open_no_follow(before.as_path()).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || is_link(&meta) || meta.len() > MAX_MANIFEST_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_MANIFEST_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return None;
    }
    let after = allowed(scope, path)?;
    (after == before && same_file(&meta, after.as_path())).then_some(bytes)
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
/// `complete` is false for any error, so the listing is reported as truncated.
fn manifest_names(ecosystem: Ecosystem, bytes: &[u8]) -> (Vec<String>, bool) {
    match ecosystem {
        Ecosystem::Npm => npm_names(bytes),
        Ecosystem::Cargo => {
            let (text, complete) = decode(bytes);
            (cargo_names(&text), complete)
        }
        Ecosystem::Pip => {
            let (text, complete) = decode(bytes);
            (pip_names(&text), complete)
        }
    }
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

/// A line scanner, not a TOML parser (no TOML crate). It may report extra names (never fewer
/// for the forms it knows); extra names only make the suggestion stricter.
fn cargo_names(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut section = CargoSection::Other;
    for line in text.lines().map(str::trim) {
        if let Some(header) = line.strip_prefix('[') {
            section = CargoSection::Other;
            let inner = header
                .rfind(']')
                .and_then(|end| header.get(..end))
                .map(str::trim)
                .unwrap_or_default();
            if header.starts_with('[') {
                continue;
            }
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
        let Some(key) = leading_key(line) else {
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
    names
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

/// The name before the first of `[<>=!~;@`, space or tab, skipping blank, comment and option
/// lines.
fn pip_names(text: &str) -> Vec<String> {
    let stop = ['[', '<', '>', '=', '!', '~', ';', '@', ' ', '\t'];
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with(['#', '-']))
        .filter_map(|l| l.get(..l.find(stop).unwrap_or(l.len())))
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .collect()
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
/// is below the default (tier 2) needs a complete listing: it rests on what the repository does
/// not contain, which a truncated listing cannot show. Evidence: one entry per matching `when`
/// signal (per `paths` / `names` entry), sorted by tier descending then rule id, at most
/// [`MAX_EVIDENCE`].
pub fn detect(facts: &RepoFacts, rules: &TierRules) -> Detection {
    let mut tier: Option<PolicyTier> = None;
    let mut evidence = Vec::new();
    for rule in &rules.rules {
        if rule.tier < PolicyTier::Tier2 && facts.listing_truncated {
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
                !facts.listing_truncated && !facts.files.is_empty() && facts.files.iter().all(doc);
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
        std::fs::write(
            outside.path().join("package.json"),
            br#"{"dependencies": {"stripe": "1"}}"#,
        )
        .unwrap();
        let scope = WorkspaceScope::new(&[repo.path().to_path_buf()]).unwrap();
        let rules = builtin_tier_rules();
        let mut swapped = false;
        let facts = collect_facts_with(
            &scope,
            repo.path(),
            &rules,
            Instant::now() + Duration::from_secs(60),
            LIMITS,
            &mut |path: &Path| {
                assert!(path.ends_with("a/package.json"));
                std::fs::rename(&a, repo.path().join("a-old")).unwrap();
                link_dir(outside.path(), &a);
                swapped = true;
            },
        );
        assert!(swapped);
        assert_eq!(facts.files, ["a/package.json"]);
        assert!(facts.dependencies.is_empty());
        assert!(facts.listing_truncated);
    }

    fn walk_with(root: &Path, files: usize, visited: usize) -> RepoFacts {
        let scope = WorkspaceScope::new(&[root.to_path_buf()]).unwrap();
        let limits = Limits { files, visited };
        let later = Instant::now() + Duration::from_secs(60);
        collect_facts_with(
            &scope,
            root,
            &builtin_tier_rules(),
            later,
            limits,
            &mut |_| {},
        )
    }

    fn touch(root: &Path, rel: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"").unwrap();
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
        let names = cargo_names(
            "[[bin]]\nraft = 1\n[dependencies] # c\n'q' = 1\nx = { package = \"openraft\" }\n[dependencies.\"r\"]\npackage = \"async_stripe\"\n[package.metadata]\nopenraft = 1\n",
        );
        assert_eq!(names, ["q", "openraft", "x", "r", "async_stripe"]);
    }
}
