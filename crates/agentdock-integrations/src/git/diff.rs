//! The task's change set and per-file diff (P7-1a, issue #9; UX-64).
//!
//! Read-only, like [`super::status`]: every git command gets `--no-optional-locks` and `-z`, and
//! every `git diff` also `--no-ext-diff --no-textconv --no-color`, so neither a
//! `diff.external` nor a `diff.<driver>.textconv` program ever runs (the user's global config
//! is trusted by the P5-1 wrapper and could name one; a repository-level one is already refused by
//! the wrapper's preflight). `cat-file -e` has no `-z` and prints nothing.
//!
//! Content rules: [`file_diff`] only accepts a path that is in a freshly computed change set and
//! passes it as `:(literal)<path>` after `--`, with `:(exclude,literal)<path>/` (a literal
//! pathspec also matches a directory's contents), and returns only the output sections whose
//! `diff --git` line names that entry; the content of a sensitive file ([`is_sensitive_path`],
//! of the path, a rename's old path, or an untracked link's resolved target) is never returned
//! and never read by AgentDock (Git's own `numstat` is kept); an untracked file is read only after
//! the worktree scope check (`WorkspaceScope::check(.., Read)`), so a link to outside the
//! worktree is never followed (Unix: nor a hard link; Windows hard links are not detected, see
//! `open_new_file`). Diff content is returned to the caller only; nothing here logs or stores it.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

use agentdock_policy::path_scope::{PathIntent, ScopeDecision, ScopedPath, WorkspaceScope};

use super::status::{ok, read_porcelain, Entry, LIST_STDOUT, TIMEOUT};
use crate::git::{Git, GitError, MAX_STDERR};

/// Longest `FileDiff::hunks_text`, in bytes.
pub const MAX_DIFF_BYTES: usize = 512 * 1024;
/// Longest change list; beyond it `files_capped`.
pub const MAX_FILES: usize = 2_000;
/// Untracked files up to this size are read to count their lines.
const MAX_COUNT_BYTES: u64 = 1024 * 1024;
/// A NUL in this many leading bytes makes a file binary (Git's own heuristic).
const SNIFF_BYTES: usize = 8 * 1024;
/// Total bytes read to count untracked lines per change set; later files get `added: None`.
const COUNT_BUDGET: u64 = 32 * 1024 * 1024;
/// Room for the `diff --git` / `index` / `---` / `+++` header lines in front of the first `@@`.
const HEADER_ROOM: usize = 64 * 1024;

/// IPC-only: every value is listed in `src-tauri/tests/fixtures/ipc/changes_summary.json`
/// `values.change_kinds`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
    Renamed,
    Untracked,
    TypeChanged,
    Conflicted,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ChangedFile {
    /// Relative, `/` separators, exactly as Git reports it (`-z`, no quoting).
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub kind: ChangeKind,
    /// `None` for binary files, untracked files over 1 MiB, untracked files that are sensitive,
    /// not regular or outside the worktree, and after the line-count budget is used up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed: Option<u32>,
    pub binary: bool,
    /// The content is never returned ([`is_sensitive_path`] of `path` or `old_path`).
    pub sensitive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ChangeSet {
    /// Some(sha) = changes since the task's base commit (committed + uncommitted);
    /// None = base unknown, only uncommitted changes against HEAD are listed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_sha: Option<String>,
    /// Sorted by path; at most [`MAX_FILES`], then `files_capped`.
    pub files: Vec<ChangedFile>,
    pub files_capped: bool,
    /// Sums over `files` (the listed entries) of the known `added` / `removed`.
    pub added: u64,
    pub removed: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct FileDiff {
    pub path: String,
    /// Unified diff body starting at the first `@@`; lossy UTF-8; at most [`MAX_DIFF_BYTES`].
    pub hunks_text: String,
    /// The diff was longer than [`MAX_DIFF_BYTES`] and was cut at a line end.
    pub truncated: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum DiffError {
    #[error("path is not in the current change set")]
    NotChanged,
    #[error("content of sensitive files is not shown")]
    Sensitive,
    #[error("binary file")]
    Binary,
    /// An untracked entry that resolves outside the worktree (a link) or is not a regular file.
    #[error("the file cannot be shown (outside the worktree or not a regular file)")]
    NotReadable,
    #[error(transparent)]
    Git(#[from] GitError),
}

/// File name (ASCII case-insensitive) is `.env`, `.env.*`, `*.pem`, `*.key`, `*.pfx`, `*.p12`,
/// `id_rsa*`, `id_ed25519*`, `id_ecdsa*`, `id_dsa`, `*.keystore`, `*.jks`, `credentials.json`,
/// `.npmrc`, `.pypirc`, `.netrc`, `_netrc`, `.git-credentials`, `.dockercfg` or
/// `service-account*.json`; or `credentials` directly under a `.aws` directory, or `config.json`
/// directly under a `.docker` directory. Windows aliases of the same file also count: the name
/// (and the parent directory name) is tried as written and again without trailing dots / spaces
/// and, for the file name, without a `:stream` suffix (`.env.`, `.env `, `.env::$DATA`). Folding
/// is only ever used to match more, never to exempt. There is no exception list: a match is final.
pub fn is_sensitive_path(path: &str) -> bool {
    let mut parts = path.rsplit(['/', '\\']);
    let name = parts.next().unwrap_or(path).to_ascii_lowercase();
    let parent = parts.next().map(str::to_ascii_lowercase);
    let alias = windows_alias_base(&name);
    let parent = parent
        .as_deref()
        .map(|p| p.trim_end_matches(['.', ' ']))
        .unwrap_or("");
    sensitive_name(&name)
        || sensitive_name(alias)
        || sensitive_in_dir(parent, &name)
        || sensitive_in_dir(parent, alias)
}

fn windows_alias_base(name: &str) -> &str {
    let name = name.split(':').next().unwrap_or(name);
    name.trim_end_matches(['.', ' '])
}

fn sensitive_name(name: &str) -> bool {
    name == ".env"
        || name.starts_with(".env.")
        || [".pem", ".key", ".pfx", ".p12", ".keystore", ".jks"]
            .iter()
            .any(|ext| name.ends_with(ext))
        || ["id_rsa", "id_ed25519", "id_ecdsa"]
            .iter()
            .any(|p| name.starts_with(p))
        || [
            "id_dsa",
            "credentials.json",
            ".npmrc",
            ".pypirc",
            ".netrc",
            "_netrc",
            ".git-credentials",
            ".dockercfg",
        ]
        .contains(&name)
        || (name.starts_with("service-account") && name.ends_with(".json"))
}

fn sensitive_in_dir(parent: &str, name: &str) -> bool {
    (parent == ".aws" && name == "credentials") || (parent == ".docker" && name == "config.json")
}

/// What the diff is taken against.
#[derive(Debug, Clone)]
enum Against {
    /// A commit: the valid task base, or HEAD's id when there is no base.
    Commit(String),
    /// Unborn branch: no commit to compare with; every entry is new.
    Nothing,
}

struct Collected {
    set: ChangeSet,
    against: Against,
}

/// Changed files of `worktree` since `base_sha` (committed and uncommitted), or only the
/// uncommitted ones against HEAD when `base_sha` is `None` or not a commit of this repository
/// (then `ChangeSet::base_sha` is `None`). Untracked files are included.
pub async fn change_set(
    git: &Git,
    worktree: &ScopedPath,
    base_sha: Option<&str>,
) -> Result<ChangeSet, GitError> {
    Ok(collect(git, worktree, base_sha).await?.set)
}

async fn collect(
    git: &Git,
    worktree: &ScopedPath,
    base_sha: Option<&str>,
) -> Result<Collected, GitError> {
    let porcelain = read_porcelain(git, worktree).await?;
    let (base, against) = match &porcelain.oid {
        None => (None, Against::Nothing),
        Some(head) => {
            let base = valid_base(git, worktree, base_sha).await?;
            let rev = base.clone().unwrap_or_else(|| head.clone());
            (base, Against::Commit(rev))
        }
    };

    let mut files: BTreeMap<String, ChangedFile> = BTreeMap::new();
    match &against {
        Against::Commit(rev) => {
            let candidates = candidates(git, worktree, &porcelain, base.as_deref()).await?;
            tracked(git, worktree, rev, &candidates, &mut files).await?;
        }
        // Unborn: what is in the index is new; there is nothing to diff against.
        Against::Nothing => {
            for e in &porcelain.entries {
                if let Entry::Changed { path, .. } = e {
                    files.insert(path.clone(), new_entry(path, ChangeKind::Added));
                }
            }
        }
    }
    for e in &porcelain.entries {
        match e {
            Entry::Untracked { path } => {
                files.insert(path.clone(), new_entry(path, ChangeKind::Untracked));
            }
            // An unmerged path is conflicted whatever `git diff` printed for it.
            Entry::Unmerged { path } => {
                files
                    .entry(path.clone())
                    .or_insert_with(|| new_entry(path, ChangeKind::Conflicted))
                    .kind = ChangeKind::Conflicted;
            }
            _ => {}
        }
    }

    let files_capped = files.len() > MAX_FILES;
    let files: Vec<ChangedFile> = files.into_values().take(MAX_FILES).collect();
    let files = count_new_files_blocking(worktree, files, &against).await?;
    let added = files.iter().filter_map(|f| f.added).map(u64::from).sum();
    let removed = files.iter().filter_map(|f| f.removed).map(u64::from).sum();
    Ok(Collected {
        set: ChangeSet {
            base_sha: base,
            files,
            files_capped,
            added,
            removed,
        },
        against,
    })
}

fn new_entry(path: &str, kind: ChangeKind) -> ChangedFile {
    ChangedFile {
        path: path.to_string(),
        old_path: None,
        kind,
        added: None,
        removed: None,
        binary: false,
        sensitive: is_sensitive_path(path),
    }
}

/// 40 or 64 lowercase hex characters naming a commit (`cat-file -e <sha>^{commit}`).
async fn valid_base(
    git: &Git,
    worktree: &ScopedPath,
    base_sha: Option<&str>,
) -> Result<Option<String>, GitError> {
    let Some(b) = base_sha else { return Ok(None) };
    let hex = b
        .bytes()
        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c));
    if !(b.len() == 40 || b.len() == 64) || !hex {
        return Ok(None);
    }
    let object = format!("{b}^{{commit}}");
    let out = git
        .run(
            worktree,
            &["--no-optional-locks", "cat-file", "-e", &object],
            TIMEOUT,
        )
        .await?;
    Ok((out.status == 0).then(|| b.to_string()))
}

/// `git --no-optional-locks diff [<mode>] -z -M --no-ext-diff --no-textconv --no-color <rev>`
/// (no mode: the patch, with `--src-prefix=a/ --dst-prefix=b/` for [`own_hunks`]). Every
/// `git diff` of this module is built here.
fn diff_args<'a>(mode: Option<&'a str>, rev: &'a str) -> Vec<&'a str> {
    let mut args = vec!["--no-optional-locks", "diff"];
    match mode {
        Some(m) => args.push(m),
        None => args.extend(["--src-prefix=a/", "--dst-prefix=b/"]),
    }
    args.extend([
        "-z",
        "-M",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        rev,
    ]);
    args
}

/// Longest pathspec list (bytes) of one `git diff` (Windows command lines end at 32,767 UTF-16
/// units; a UTF-8 byte count is never smaller than the UTF-16 count).
const PATHSPEC_BATCH: usize = 16 * 1024;

/// The tracked paths that can differ from the compared commit: everything the status listing
/// reports as changed against HEAD (with the original name of a rename) and, with a base, every
/// path of the tree-to-tree diff `base..HEAD` (which never looks at the index or the working
/// tree).
///
/// Why not one `git diff <rev>` over the whole worktree: when `git diff` finds a file whose stat
/// data changed but whose content did not, it rewrites the index to refresh the stat cache, and
/// it does so even with `--no-optional-locks` (Git's `refresh_index_quietly`, checked on Git
/// 2.45 and on Git's master branch). Limited to the paths that really changed, there is no such
/// file to refresh, so the diff does not write `.git/index`.
async fn candidates(
    git: &Git,
    worktree: &ScopedPath,
    porcelain: &super::status::Porcelain,
    base: Option<&str>,
) -> Result<BTreeSet<String>, GitError> {
    let mut out = BTreeSet::new();
    for e in &porcelain.entries {
        match e {
            Entry::Changed { path, orig, .. } => {
                out.insert(path.clone());
                out.extend(orig.iter().cloned());
            }
            Entry::Unmerged { path } => {
                out.insert(path.clone());
            }
            _ => {}
        }
    }
    if let (Some(base), Some(head)) = (base, porcelain.oid.as_deref()) {
        if base != head {
            let mut args = diff_args(Some("--name-status"), base);
            args.push(head);
            for (_, path, old) in parse_name_status(&list(git, worktree, &args).await?) {
                out.insert(path);
                out.extend(old);
            }
        }
    }
    Ok(out)
}

/// `:(literal)<path>` for each path, in groups of at most [`PATHSPEC_BATCH`] bytes.
fn pathspec_batches(paths: &BTreeSet<String>) -> Vec<Vec<String>> {
    let mut batches: Vec<Vec<String>> = Vec::new();
    let mut size = 0;
    for p in paths {
        let spec = format!(":(literal){p}");
        if batches.is_empty() || size + spec.len() > PATHSPEC_BATCH {
            batches.push(Vec::new());
            size = 0;
        }
        size += spec.len() + 1;
        if let Some(b) = batches.last_mut() {
            b.push(spec);
        }
    }
    batches
}

/// Working tree (staged and unstaged) against `rev`, limited to `candidates` (never run without
/// a pathspec): kinds from `--name-status`, counts from `--numstat`. Rename detection works
/// inside one batch.
async fn tracked(
    git: &Git,
    worktree: &ScopedPath,
    rev: &str,
    candidates: &BTreeSet<String>,
    files: &mut BTreeMap<String, ChangedFile>,
) -> Result<(), GitError> {
    for batch in pathspec_batches(candidates) {
        let with_paths = |mode: &'static str| {
            let mut args: Vec<&str> = diff_args(Some(mode), rev);
            args.push("--");
            args.extend(batch.iter().map(String::as_str));
            args
        };
        let names = list(git, worktree, &with_paths("--name-status")).await?;
        let stats = list(git, worktree, &with_paths("--numstat")).await?;
        merge_tracked(files, &names, &stats);
    }
    Ok(())
}

fn merge_tracked(files: &mut BTreeMap<String, ChangedFile>, names: &[u8], stats: &[u8]) {
    for (letter, path, old) in parse_name_status(names) {
        let kind = match letter {
            b'A' => ChangeKind::Added,
            b'D' => ChangeKind::Deleted,
            b'R' => ChangeKind::Renamed,
            b'T' => ChangeKind::TypeChanged,
            b'U' => ChangeKind::Conflicted,
            _ => ChangeKind::Modified,
        };
        let entry = files
            .entry(path.clone())
            .or_insert_with(|| new_entry(&path, kind));
        // `git diff` can print an unmerged path twice; conflicted wins.
        if entry.kind != ChangeKind::Conflicted {
            entry.kind = kind;
        }
        if let Some(old) = old {
            entry.sensitive |= is_sensitive_path(&old);
            entry.old_path = Some(old);
        }
    }
    for (counts, path) in parse_numstat(stats) {
        if let Some(entry) = files.get_mut(&path) {
            match counts {
                Some((a, d)) => {
                    entry.added = Some(a);
                    entry.removed = Some(d);
                }
                None => entry.binary = true,
            }
        }
    }
}

async fn list(git: &Git, worktree: &ScopedPath, args: &[&str]) -> Result<Vec<u8>, GitError> {
    let out = git
        .run_with_limits(worktree, args, TIMEOUT, LIST_STDOUT, MAX_STDERR)
        .await?;
    ok(&out)?;
    Ok(out.stdout)
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// `X\0path\0` or `R<score>\0old\0new\0` (also `C`) -> `(letter, path, old_path)`.
fn parse_name_status(bytes: &[u8]) -> Vec<(u8, String, Option<String>)> {
    let mut out = Vec::new();
    let mut it = bytes.split(|b| *b == 0).filter(|r| !r.is_empty());
    while let Some(status) = it.next() {
        let Some(&letter) = status.first() else { break };
        if matches!(letter, b'R' | b'C') {
            let (Some(old), Some(new)) = (it.next(), it.next()) else {
                break;
            };
            out.push((letter, text(new), Some(text(old))));
        } else {
            let Some(path) = it.next() else { break };
            out.push((letter, text(path), None));
        }
    }
    out
}

/// `a\td\tpath\0` or `a\td\t\0old\0new\0`; `-\t-` is binary (`None`).
fn parse_numstat(bytes: &[u8]) -> Vec<(Option<(u32, u32)>, String)> {
    let mut out = Vec::new();
    let mut it = bytes.split(|b| *b == 0);
    while let Some(rec) = it.next() {
        if rec.is_empty() {
            continue;
        }
        let mut parts = rec.splitn(3, |b| *b == b'\t');
        let (Some(a), Some(d), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let path = if path.is_empty() {
            // rename: the old and the new path follow as their own records
            let (Some(_old), Some(new)) = (it.next(), it.next()) else {
                break;
            };
            text(new)
        } else {
            text(path)
        };
        let n = |s: &[u8]| std::str::from_utf8(s).ok()?.parse::<u32>().ok();
        out.push((n(a).zip(n(d)), path));
    }
    out
}

/// The worktree as the only root, for the read check of untracked files.
fn read_scope(worktree: &ScopedPath) -> Option<WorkspaceScope> {
    WorkspaceScope::new(&[worktree.as_path().to_path_buf()]).ok()
}

/// `Some(path)` only when `rel` stays inside the worktree after links are resolved.
fn checked_read_path(
    scope: &WorkspaceScope,
    worktree: &ScopedPath,
    rel: &str,
) -> Option<ScopedPath> {
    match scope.check(rel, Some(worktree), PathIntent::Read) {
        ScopeDecision::Allow(p) => Some(p),
        _ => None,
    }
}

/// Opens a file AgentDock reads itself (untracked, or new on an unborn branch): only after the
/// scope check (a link to outside the worktree is refused), never when the resolved name is
/// sensitive (a link to `.env` inside the worktree), only a regular file (checked before opening,
/// so a FIFO is never opened, and again on the handle), and on Unix never a file with more than
/// one hard link (a hard link to a file outside the worktree or to a sensitive one cannot be told
/// apart by its path). Windows hard links are not detected: the link count needs
/// `GetFileInformationByHandle`, i.e. `unsafe` code, which the workspace denies (the same gap as
/// `agentdock_policy::path_scope`'s hard-link note). The time between the check and the open is
/// not closed either (`path_scope`'s TOCTOU note).
fn open_new_file(
    scope: &WorkspaceScope,
    worktree: &ScopedPath,
    rel: &str,
) -> Result<(std::fs::File, u64), DiffError> {
    let p = checked_read_path(scope, worktree, rel).ok_or(DiffError::NotReadable)?;
    if is_sensitive_path(&p.as_path().to_string_lossy()) {
        return Err(DiffError::Sensitive);
    }
    if !std::fs::metadata(p.as_path()).is_ok_and(|m| m.is_file()) {
        return Err(DiffError::NotReadable);
    }
    let file = std::fs::File::open(p.as_path()).map_err(|_| DiffError::NotReadable)?;
    let meta = file.metadata().map_err(|_| DiffError::NotReadable)?;
    if !meta.is_file() || has_other_links(&meta) {
        return Err(DiffError::NotReadable);
    }
    Ok((file, meta.len()))
}

#[cfg(unix)]
fn has_other_links(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.nlink() > 1
}

#[cfg(not(unix))]
fn has_other_links(_: &std::fs::Metadata) -> bool {
    false
}

/// [`count_new_files`] on the blocking pool (it reads up to [`COUNT_BUDGET`] bytes).
async fn count_new_files_blocking(
    worktree: &ScopedPath,
    mut files: Vec<ChangedFile>,
    against: &Against,
) -> Result<Vec<ChangedFile>, GitError> {
    let worktree = worktree.clone();
    let against = against.clone();
    tokio::task::spawn_blocking(move || {
        count_new_files(&worktree, &mut files, &against);
        files
    })
    .await
    .map_err(|_| GitError::Io(std::io::ErrorKind::Other))
}

/// Line counts of the untracked (and, on an unborn branch, the new) files that are listed, read
/// by AgentDock: sensitive files are not read, everything else only through [`open_new_file`]
/// (a file whose resolved name is sensitive is marked `sensitive`).
fn count_new_files(worktree: &ScopedPath, files: &mut [ChangedFile], against: &Against) {
    let Some(scope) = read_scope(worktree) else {
        return;
    };
    let mut budget = COUNT_BUDGET;
    for f in files.iter_mut() {
        let new = f.kind == ChangeKind::Untracked
            || (matches!(against, Against::Nothing) && f.kind == ChangeKind::Added);
        if !new || f.sensitive {
            continue;
        }
        let (mut file, len) = match open_new_file(&scope, worktree, &f.path) {
            Ok(opened) => opened,
            Err(DiffError::Sensitive) => {
                f.sensitive = true;
                continue;
            }
            Err(_) => continue,
        };
        let whole = len <= MAX_COUNT_BYTES && len <= budget;
        let limit = if whole {
            MAX_COUNT_BYTES
        } else {
            SNIFF_BYTES as u64
        };
        let mut buf = Vec::new();
        if (&mut file).take(limit).read_to_end(&mut buf).is_err() {
            continue;
        }
        budget = budget.saturating_sub(buf.len() as u64);
        if is_binary(&buf) {
            f.binary = true;
            continue;
        }
        if whole {
            f.added = Some(u32::try_from(line_count(&buf)).unwrap_or(u32::MAX));
            f.removed = Some(0);
        }
    }
}

fn is_binary(buf: &[u8]) -> bool {
    buf.iter().take(SNIFF_BYTES).any(|b| *b == 0)
}

fn line_count(buf: &[u8]) -> usize {
    let n = buf.iter().filter(|b| **b == b'\n').count();
    if buf.last().is_some_and(|b| *b != b'\n') {
        n + 1
    } else {
        n
    }
}

/// The diff of one file of the current change set. `path` must equal an entry's `path` or
/// `old_path` exactly (anything else, `..` and pathspec syntax included, is
/// [`DiffError::NotChanged`]).
pub async fn file_diff(
    git: &Git,
    worktree: &ScopedPath,
    base_sha: Option<&str>,
    path: &str,
) -> Result<FileDiff, DiffError> {
    let c = collect(git, worktree, base_sha).await?;
    let entry = c
        .set
        .files
        .iter()
        .find(|f| f.path == path || f.old_path.as_deref() == Some(path))
        .ok_or(DiffError::NotChanged)?;
    if entry.sensitive {
        return Err(DiffError::Sensitive);
    }
    if entry.binary {
        return Err(DiffError::Binary);
    }
    match (&c.against, entry.kind) {
        (_, ChangeKind::Untracked) | (Against::Nothing, _) => {
            let (worktree, entry) = (worktree.clone(), entry.clone());
            tokio::task::spawn_blocking(move || new_file_diff(&worktree, &entry))
                .await
                .map_err(|_| DiffError::NotReadable)?
        }
        (Against::Commit(rev), _) => tracked_diff(git, worktree, rev, entry).await,
    }
}

async fn tracked_diff(
    git: &Git,
    worktree: &ScopedPath,
    rev: &str,
    entry: &ChangedFile,
) -> Result<FileDiff, DiffError> {
    // `:(literal)`: the name is never read as pathspec magic or a glob. A literal pathspec `x`
    // still matches everything below a directory `x/` (a file replaced by a directory, or the
    // reverse, puts both in the change set), so `x/` is excluded; and every section of the output
    // must be one of this entry's own (`own_hunks`), so nothing else is returned even if git
    // matched more.
    let mut specs = Vec::new();
    for p in std::iter::once(&entry.path).chain(entry.old_path.iter()) {
        specs.push(format!(":(literal){p}"));
        specs.push(format!(":(exclude,literal){p}/"));
    }
    let mut args = diff_args(None, rev);
    args.push("--");
    args.extend(specs.iter().map(String::as_str));
    let (out, dropped) = git
        .run_truncated(worktree, &args, TIMEOUT, MAX_DIFF_BYTES + HEADER_ROOM)
        .await?;
    ok(&out)?;
    let body = own_hunks(&out.stdout, entry).ok_or(DiffError::NotReadable)?;
    let (hunks_text, cut) = cap_text(&body, MAX_DIFF_BYTES);
    Ok(FileDiff {
        path: entry.path.clone(),
        hunks_text,
        truncated: dropped || cut,
    })
}

/// The hunks (each section from its first `@@`) of a patch, or `None` when any section's
/// `diff --git` line is not one of `entry`'s own: `a/<p> b/<p>` (a type change prints two such
/// sections) or, for a rename, `a/<old> b/<new>` and the `old` pair. A last section cut before
/// the end of its first line (output limit) has nothing to show and is skipped.
fn own_hunks(out: &[u8], entry: &ChangedFile) -> Option<Vec<u8>> {
    let mut pairs = vec![(entry.path.as_str(), entry.path.as_str())];
    if let Some(old) = entry.old_path.as_deref() {
        pairs.push((old, entry.path.as_str()));
        pairs.push((old, old));
    }
    let headers: Vec<Vec<u8>> = pairs
        .iter()
        .flat_map(|(a, b)| [true, false].map(|high| diff_git_line(a, b, high)))
        .collect();
    let mut body = Vec::new();
    for section in sections(out) {
        let Some(end) = section.iter().position(|b| *b == b'\n') else {
            continue;
        };
        if !headers
            .iter()
            .any(|h| section.get(..end) == Some(h.as_slice()))
        {
            return None;
        }
        body.extend_from_slice(from_first_hunk(section));
    }
    Some(body)
}

/// The parts of a patch that start with a `diff ` line (`diff --git`, and `diff --cc` /
/// `diff --combined`, which never match a header and so are refused). Bytes before the first one
/// are dropped. Inside a section no line starts with `diff `: hunk lines start with ` `, `+`,
/// `-`, `@` or `\`.
fn sections(out: &[u8]) -> Vec<&[u8]> {
    let mut starts: Vec<usize> = Vec::new();
    if out.starts_with(b"diff ") {
        starts.push(0);
    }
    starts.extend(
        out.windows(6)
            .enumerate()
            .filter(|(_, w)| *w == b"\ndiff ")
            .map(|(i, _)| i + 1),
    );
    starts
        .iter()
        .enumerate()
        .filter_map(|(k, &s)| out.get(s..starts.get(k + 1).copied().unwrap_or(out.len())))
        .collect()
}

/// `diff --git a/<a> b/<b>` as git prints it with `--src-prefix=a/ --dst-prefix=b/`: each side
/// C-quoted when it has a control character, `"`, `\` or DEL, or (`high`, `core.quotePath`, the
/// default) a byte >= 0x80 (Git's `quote_two` / `quote_c_style`).
fn diff_git_line(a: &str, b: &str, high: bool) -> Vec<u8> {
    let mut line = b"diff --git ".to_vec();
    line.extend(c_quoted(&format!("a/{a}"), high));
    line.push(b' ');
    line.extend(c_quoted(&format!("b/{b}"), high));
    line
}

fn c_quoted(name: &str, high: bool) -> Vec<u8> {
    let must = |c: u8| c < 0x20 || c == b'"' || c == b'\\' || c == 0x7f || (high && c >= 0x80);
    if !name.bytes().any(must) {
        return name.as_bytes().to_vec();
    }
    let mut q = vec![b'"'];
    for c in name.bytes() {
        let esc = match c {
            0x07 => Some(b'a'),
            0x08 => Some(b'b'),
            b'\t' => Some(b't'),
            b'\n' => Some(b'n'),
            0x0b => Some(b'v'),
            0x0c => Some(b'f'),
            b'\r' => Some(b'r'),
            b'"' => Some(b'"'),
            b'\\' => Some(b'\\'),
            _ => None,
        };
        match esc {
            Some(e) => q.extend([b'\\', e]),
            None if must(c) => q.extend(format!("\\{c:03o}").bytes()),
            None => q.push(c),
        }
    }
    q.push(b'"');
    q
}

/// The bytes from the first line that starts with `@@` (header lines are dropped).
fn from_first_hunk(out: &[u8]) -> &[u8] {
    if out.starts_with(b"@@") {
        return out;
    }
    match out.windows(3).position(|w| w == b"\n@@") {
        Some(i) => out.get(i + 1..).unwrap_or_default(),
        None => &[],
    }
}

/// Lossy UTF-8 of `bytes`, at most `cap` bytes; when cut, the cut is at the end of a line.
fn cap_text(bytes: &[u8], cap: usize) -> (String, bool) {
    let mut s = String::from_utf8_lossy(bytes).into_owned();
    if s.len() <= cap {
        return (s, false);
    }
    let mut end = cap;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    let end = s
        .get(..end)
        .and_then(|h| h.rfind('\n'))
        .map_or(0, |i| i + 1);
    s.truncate(end);
    (s, true)
}

/// `@@ -0,0 +1,N @@` and every line with `+`, read only through [`open_new_file`], at most
/// [`MAX_DIFF_BYTES`] in total. Blocking.
fn new_file_diff(worktree: &ScopedPath, entry: &ChangedFile) -> Result<FileDiff, DiffError> {
    let scope = read_scope(worktree).ok_or(DiffError::NotReadable)?;
    let (file, _) = open_new_file(&scope, worktree, &entry.path)?;
    let mut buf = Vec::new();
    file.take(MAX_DIFF_BYTES as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|_| DiffError::NotReadable)?;
    if is_binary(&buf) {
        return Err(DiffError::Binary);
    }
    let mut truncated = buf.len() > MAX_DIFF_BYTES;
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.split_inclusive('\n').collect();
    if truncated && lines.last().is_some_and(|l| !l.ends_with('\n')) {
        lines.pop();
    }
    // header at most `@@ -0,0 +1,4294967295 @@\n` (28 bytes)
    let budget = MAX_DIFF_BYTES - 32;
    let mut body = String::new();
    let mut n = 0usize;
    for line in lines {
        if body.len() + line.len() + 2 > budget {
            truncated = true;
            break;
        }
        body.push('+');
        body.push_str(line);
        if !line.ends_with('\n') {
            body.push('\n');
        }
        n += 1;
    }
    let hunks_text = if n == 0 {
        String::new()
    } else {
        format!("@@ -0,0 +1,{n} @@\n{body}")
    };
    Ok(FileDiff {
        path: entry.path.clone(),
        hunks_text,
        truncated,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn name_status_with_renames() {
        let raw = b"M\0a b.txt\0R087\0old\0new\0D\0gone\0U\0c\0";
        assert_eq!(
            parse_name_status(raw),
            vec![
                (b'M', "a b.txt".into(), None),
                (b'R', "new".into(), Some("old".into())),
                (b'D', "gone".into(), None),
                (b'U', "c".into(), None),
            ]
        );
    }

    #[test]
    fn numstat_with_renames_and_binary() {
        let raw = b"1\t2\ta b.txt\0-\t-\tbin\0" as &[u8];
        let rename = b"3\t0\t\0old\0new\0" as &[u8];
        let all = [raw, rename].concat();
        assert_eq!(
            parse_numstat(&all),
            vec![
                (Some((1, 2)), "a b.txt".into()),
                (None, "bin".into()),
                (Some((3, 0)), "new".into()),
            ]
        );
    }

    #[test]
    fn hunks_start_at_first_hunk_header() {
        let out = b"diff --git a/x b/x\nindex 1..2 100644\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n";
        assert_eq!(from_first_hunk(out), b"@@ -1 +1 @@\n-a\n+b\n");
        assert_eq!(from_first_hunk(b"diff --git a/x b/x\nold mode\n"), b"");
    }

    fn entry(path: &str, old: Option<&str>) -> ChangedFile {
        ChangedFile {
            old_path: old.map(str::to_string),
            ..new_entry(path, ChangeKind::Modified)
        }
    }

    const OWN: &[u8] = b"diff --git a/x b/x\ndeleted file mode 100644\nindex 1..0\n--- a/x\n+++ /dev/null\n@@ -1 +0,0 @@\n-file x\n";
    const CHILD: &[u8] = b"diff --git a/x/.env b/x/.env\nnew file mode 100644\n--- /dev/null\n+++ b/x/.env\n@@ -0,0 +1 @@\n+SECRET\n";

    #[test]
    fn only_own_sections_are_returned() {
        let x = entry("x", None);
        assert_eq!(own_hunks(OWN, &x).unwrap(), b"@@ -1 +0,0 @@\n-file x\n");
        // a section of another path (here below `x/`), before or after the own one: refused
        assert_eq!(own_hunks(&[OWN, CHILD].concat(), &x), None);
        assert_eq!(own_hunks(&[CHILD, OWN].concat(), &x), None);
        assert_eq!(own_hunks(CHILD, &x), None);
        // combined diffs are never accepted
        assert_eq!(own_hunks(b"diff --cc x\n@@@ -1 -1 +1 @@@\n", &x), None);
        // a type change prints two sections of the same path
        let two = [
            OWN,
            b"diff --git a/x b/x\nnew file mode 120000\n@@ -0,0 +1 @@\n+t\n",
        ]
        .concat();
        assert_eq!(
            own_hunks(&two, &x).unwrap(),
            b"@@ -1 +0,0 @@\n-file x\n@@ -0,0 +1 @@\n+t\n"
        );
        // a rename: `a/old b/new`, or the two halves when git did not pair them
        let r = entry("new", Some("old"));
        assert!(own_hunks(b"diff --git a/old b/new\n@@ -1 +1 @@\n-a\n+b\n", &r).is_some());
        assert!(own_hunks(
            b"diff --git a/old b/old\n@@ -1 +0,0 @@\n-a\ndiff --git a/new b/new\n@@ -0,0 +1 @@\n+b\n",
            &r
        )
        .is_some());
        assert_eq!(own_hunks(b"diff --git a/new b/old\n", &r), None);
        // a section cut inside its first line (output limit) shows nothing and is not refused
        assert_eq!(
            own_hunks(&[OWN, b"diff --git a/x/.e"].concat(), &x).unwrap(),
            b"@@ -1 +0,0 @@\n-file x\n"
        );
        // a hunk line never starts a section
        let body = b"diff --git a/x b/x\n@@ -1 +1 @@\n-diff --git a/y b/y\n+diff --git a/z b/z\n";
        assert!(own_hunks(body, &x)
            .unwrap()
            .ends_with(b"+diff --git a/z b/z\n"));
    }

    #[test]
    fn diff_git_line_quotes_like_git() {
        assert_eq!(
            diff_git_line("a b.txt", "a b.txt", true),
            b"diff --git a/a b.txt b/a b.txt"
        );
        assert_eq!(
            diff_git_line("d \"q\"/t\tn\\x", "d \"q\"/t\tn\\x", true),
            b"diff --git \"a/d \\\"q\\\"/t\\tn\\\\x\" \"b/d \\\"q\\\"/t\\tn\\\\x\""
        );
        // `新` is e6 96 b0; DEL and other control bytes are octal
        assert_eq!(
            diff_git_line("新", "x\u{7f}\u{1}", true),
            b"diff --git \"a/\\346\\226\\260\" \"b/x\\177\\001\""
        );
        // core.quotePath=false keeps bytes >= 0x80 as they are
        assert_eq!(
            diff_git_line("新", "新", false),
            "diff --git a/新 b/新".as_bytes()
        );
    }

    #[test]
    fn cap_cuts_at_line_end() {
        assert_eq!(cap_text(b"ab\ncd\n", 10), ("ab\ncd\n".into(), false));
        assert_eq!(cap_text(b"ab\ncd\n", 5), ("ab\n".into(), true));
        // multi-byte characters are never split
        let (s, cut) = cap_text("é\né\n".as_bytes(), 4);
        assert_eq!((s.as_str(), cut), ("é\n", true));
    }

    #[test]
    fn line_counts() {
        assert_eq!(line_count(b""), 0);
        assert_eq!(line_count(b"a"), 1);
        assert_eq!(line_count(b"a\nb\n"), 2);
        assert_eq!(line_count(b"a\nb"), 2);
    }
}
