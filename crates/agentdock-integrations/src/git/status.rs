//! Worktree status counts (P7-1a, issue #9; ADR-0002 WT-7).
//!
//! Read-only. Every command runs through the P5-1 wrapper with `--no-optional-locks` (a plain
//! `git status` refreshes the index stat cache and rewrites the index, racing the agent for
//! `index.lock`) and `-z` (paths are never quoted or escaped). `git remote` has no `-z`; only
//! whether its output is empty is used.

use std::time::Duration;

use agentdock_policy::path_scope::ScopedPath;

use crate::git::{Git, GitError, MAX_STDERR, TIMEOUT_DEFAULT};

/// `ignored` stops counting here and sets `ignored_capped`.
pub const IGNORED_CAP: u32 = 10_000;
/// Listings can be larger than the wrapper's default 1 MB (many untracked files).
pub(crate) const LIST_STDOUT: usize = 16 * 1024 * 1024;
/// The ignored listing is read up to this many bytes; anything beyond counts as capped.
const IGNORED_STDOUT: usize = 4 * 1024 * 1024;
pub(crate) const TIMEOUT: Duration = TIMEOUT_DEFAULT;

/// Upstream of the current branch (WT-7: "no remote" and "no upstream" are different things;
/// P7-2 offers no push for `NoRemote`). IPC-only: every `kind` is listed in
/// `src-tauri/tests/fixtures/ipc/changes_summary.json` `values.upstream_kinds`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UpstreamState {
    /// `git remote` is empty (also when HEAD is detached).
    NoRemote,
    /// A remote exists, the branch has no upstream (or HEAD is detached).
    NoUpstream,
    Tracking {
        upstream: String,
        ahead: u32,
        behind: u32,
    },
    /// The configured upstream ref no longer exists (deleted on the remote and pruned).
    Gone { upstream: String },
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct WorktreeStatusCounts {
    /// `None` for an unborn branch (no commit yet).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    /// `None` when HEAD is detached.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub upstream: UpstreamState,
    pub staged: u32,
    pub unstaged: u32,
    pub untracked: u32,
    pub conflicted: u32,
    /// Ignored entries as `git status --ignored=traditional` lists them: an ignored directory
    /// such as `node_modules/` counts as one.
    pub ignored: u32,
    /// `ignored` reached [`IGNORED_CAP`] (or the listing was too large to read in full).
    pub ignored_capped: bool,
}

/// One entry of `git status --porcelain=v2 -z`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Entry {
    /// Type `1` (ordinary) or `2` (renamed/copied; `orig` is the original path).
    Changed {
        x: u8,
        y: u8,
        path: String,
        orig: Option<String>,
    },
    /// Type `u`.
    Unmerged { path: String },
    /// `?`.
    Untracked { path: String },
    /// `!`.
    Ignored,
}

/// `git status --porcelain=v2 -z --branch` parsed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Porcelain {
    /// `None` for `(initial)` (unborn branch).
    pub oid: Option<String>,
    /// `None` for `(detached)`.
    pub head: Option<String>,
    pub upstream: Option<String>,
    pub ab: Option<(u32, u32)>,
    pub entries: Vec<Entry>,
}

/// Splits NUL-terminated records; with `complete_only` a trailing record without its NUL (a
/// truncated listing) is dropped.
fn records(bytes: &[u8], complete_only: bool) -> Vec<&[u8]> {
    let mut out: Vec<&[u8]> = bytes.split(|b| *b == 0).collect();
    // `split` yields one item after the last NUL: empty for a complete listing, the partial
    // record for a truncated one.
    let last = out.pop();
    if let Some(rest) = last {
        if !rest.is_empty() && !complete_only {
            out.push(rest);
        }
    }
    out
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// The `n`-th space-separated field and everything after it (the path, which may contain
/// spaces).
fn tail_after_fields(rec: &[u8], n: usize) -> Option<&[u8]> {
    let mut rest = rec;
    for _ in 0..n {
        let pos = rest.iter().position(|b| *b == b' ')?;
        rest = rest.get(pos + 1..)?;
    }
    Some(rest)
}

pub(crate) fn parse_porcelain(bytes: &[u8]) -> Porcelain {
    let mut p = Porcelain::default();
    let recs = records(bytes, true);
    let mut i = 0;
    while i < recs.len() {
        let rec = recs.get(i).copied().unwrap_or_default();
        i += 1;
        if let Some(h) = rec.strip_prefix(b"# ") {
            let line = text(h);
            let (key, value) = line.split_once(' ').unwrap_or((line.as_str(), ""));
            match key {
                "branch.oid" if value != "(initial)" => p.oid = Some(value.to_string()),
                "branch.head" if value != "(detached)" => p.head = Some(value.to_string()),
                "branch.upstream" => p.upstream = Some(value.to_string()),
                "branch.ab" => p.ab = parse_ab(value),
                _ => {}
            }
            continue;
        }
        let kind = rec.first().copied();
        let xy = (rec.get(2).copied(), rec.get(3).copied());
        match (kind, xy) {
            // `1 XY sub mH mI mW hH hI path`
            (Some(b'1'), (Some(x), Some(y))) => {
                if let Some(path) = tail_after_fields(rec, 8) {
                    p.entries.push(Entry::Changed {
                        x,
                        y,
                        path: text(path),
                        orig: None,
                    });
                }
            }
            // `2 XY sub mH mI mW hH hI Xscore path` NUL `origPath`
            (Some(b'2'), (Some(x), Some(y))) => {
                let orig = recs.get(i).map(|o| text(o));
                i += 1;
                if let Some(path) = tail_after_fields(rec, 9) {
                    p.entries.push(Entry::Changed {
                        x,
                        y,
                        path: text(path),
                        orig,
                    });
                }
            }
            // `u XY sub m1 m2 m3 mW h1 h2 h3 path`
            (Some(b'u'), _) => {
                if let Some(path) = tail_after_fields(rec, 10) {
                    p.entries.push(Entry::Unmerged { path: text(path) });
                }
            }
            (Some(b'?'), _) => {
                if let Some(path) = rec.get(2..) {
                    p.entries.push(Entry::Untracked { path: text(path) });
                }
            }
            (Some(b'!'), _) => p.entries.push(Entry::Ignored),
            _ => {}
        }
    }
    p
}

/// `+A -B`.
fn parse_ab(value: &str) -> Option<(u32, u32)> {
    let (a, b) = value.split_once(' ')?;
    Some((
        a.strip_prefix('+')?.parse().ok()?,
        b.strip_prefix('-')?.parse().ok()?,
    ))
}

/// `git --no-optional-locks status --porcelain=v2 -z --branch --untracked-files=all`.
pub(crate) async fn read_porcelain(
    git: &Git,
    worktree: &ScopedPath,
) -> Result<Porcelain, GitError> {
    let out = git
        .run_with_limits(
            worktree,
            &[
                "--no-optional-locks",
                "status",
                "--porcelain=v2",
                "-z",
                "--branch",
                "--untracked-files=all",
            ],
            TIMEOUT,
            LIST_STDOUT,
            MAX_STDERR,
        )
        .await?;
    ok(&out)?;
    Ok(parse_porcelain(&out.stdout))
}

pub(crate) fn ok(out: &crate::git::GitOutput) -> Result<(), GitError> {
    if out.status == 0 {
        Ok(())
    } else {
        Err(GitError::Failed {
            status: out.status,
            stderr: out.stderr.clone(),
        })
    }
}

/// HEAD, branch, upstream and the WT-7 counts of `worktree`. Three git commands (plus the
/// wrapper's preflight for each): the status listing, `git remote` (only without an upstream)
/// and the ignored listing.
pub async fn status_counts(
    git: &Git,
    worktree: &ScopedPath,
) -> Result<WorktreeStatusCounts, GitError> {
    let p = read_porcelain(git, worktree).await?;
    let upstream = match (&p.upstream, p.ab) {
        (Some(u), Some((ahead, behind))) => UpstreamState::Tracking {
            upstream: u.clone(),
            ahead,
            behind,
        },
        // porcelain v2 prints `branch.ab` only when the upstream ref exists.
        (Some(u), None) => UpstreamState::Gone {
            upstream: u.clone(),
        },
        (None, _) => {
            let out = git
                .run(worktree, &["--no-optional-locks", "remote"], TIMEOUT)
                .await?;
            ok(&out)?;
            if out.stdout.iter().all(u8::is_ascii_whitespace) {
                UpstreamState::NoRemote
            } else {
                UpstreamState::NoUpstream
            }
        }
    };
    let mut c = WorktreeStatusCounts {
        head_sha: p.oid,
        branch: p.head,
        upstream,
        staged: 0,
        unstaged: 0,
        untracked: 0,
        conflicted: 0,
        ignored: 0,
        ignored_capped: false,
    };
    for e in &p.entries {
        match e {
            Entry::Changed { x, y, .. } => {
                if *x != b'.' {
                    c.staged += 1;
                }
                if *y != b'.' {
                    c.unstaged += 1;
                }
            }
            Entry::Unmerged { .. } => c.conflicted += 1,
            Entry::Untracked { .. } => c.untracked += 1,
            Entry::Ignored => {}
        }
    }
    (c.ignored, c.ignored_capped) = ignored_count(git, worktree).await?;
    Ok(c)
}

/// `--ignored=traditional` needs untracked files listed (`--untracked-files=no` lists no ignored
/// entry either); `normal` keeps an untracked or ignored directory as one entry.
async fn ignored_count(git: &Git, worktree: &ScopedPath) -> Result<(u32, bool), GitError> {
    let (out, dropped) = git
        .run_truncated(
            worktree,
            &[
                "--no-optional-locks",
                "status",
                "--porcelain=v2",
                "-z",
                "--ignored=traditional",
                "--untracked-files=normal",
            ],
            TIMEOUT,
            IGNORED_STDOUT,
        )
        .await?;
    ok(&out)?;
    Ok(count_ignored(&out.stdout, dropped))
}

/// Counts complete `!` records, at most [`IGNORED_CAP`].
pub(crate) fn count_ignored(bytes: &[u8], truncated: bool) -> (u32, bool) {
    let mut n: u32 = 0;
    for rec in records(bytes, true) {
        if rec.first() == Some(&b'!') {
            if n == IGNORED_CAP {
                return (n, true);
            }
            n += 1;
        }
    }
    (n, truncated)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    const OID: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn parses_headers_and_entries() {
        let raw = format!(
            "# branch.oid {OID}\0# branch.head feat/x y\0# branch.upstream origin/feat\0\
             # branch.ab +2 -3\0\
             1 M. N... 100644 100644 100644 {OID} {OID} a b.txt\0\
             2 R. N... 100644 100644 100644 {OID} {OID} R100 new name\0old name\0\
             u UU N... 100644 100644 100644 100644 {OID} {OID} {OID} c.txt\0\
             ? 新 檔.txt\0! build/\0"
        );
        let p = parse_porcelain(raw.as_bytes());
        assert_eq!(p.oid.as_deref(), Some(OID));
        assert_eq!(p.head.as_deref(), Some("feat/x y"));
        assert_eq!(p.upstream.as_deref(), Some("origin/feat"));
        assert_eq!(p.ab, Some((2, 3)));
        assert_eq!(
            p.entries,
            vec![
                Entry::Changed {
                    x: b'M',
                    y: b'.',
                    path: "a b.txt".into(),
                    orig: None
                },
                Entry::Changed {
                    x: b'R',
                    y: b'.',
                    path: "new name".into(),
                    orig: Some("old name".into())
                },
                Entry::Unmerged {
                    path: "c.txt".into()
                },
                Entry::Untracked {
                    path: "新 檔.txt".into()
                },
                Entry::Ignored,
            ]
        );
    }

    #[test]
    fn initial_and_detached_are_none() {
        let p = parse_porcelain(b"# branch.oid (initial)\0# branch.head (detached)\0");
        assert_eq!((p.oid, p.head), (None, None));
    }

    #[test]
    fn ignored_count_caps_and_drops_partial_records() {
        let mut raw = Vec::new();
        for _ in 0..3 {
            raw.extend_from_slice(b"! x\0? y\0");
        }
        raw.extend_from_slice(b"! partial");
        assert_eq!(count_ignored(&raw, false), (3, false));
        assert_eq!(count_ignored(&raw, true), (3, true));
        let many = b"! a\0".repeat(IGNORED_CAP as usize + 1);
        assert_eq!(count_ignored(&many, false), (IGNORED_CAP, true));
        let exact = b"! a\0".repeat(IGNORED_CAP as usize);
        assert_eq!(count_ignored(&exact, false), (IGNORED_CAP, false));
    }
}
