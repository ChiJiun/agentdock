//! Commit and push (P7-2a, issues #10 / #9): the only Git writes that leave the task worktree's
//! index and branch, all through the P5-1 wrapper (hooks off, no local transport, checked flags).
//!
//! * [`commit_all`] stages everything, refuses (and unstages again, index only) when a sensitive
//!   file name ([`is_sensitive_path`]) is staged, and commits with the user's own identity.
//! * [`push_ref`] pushes exactly `<sha>:refs/heads/agentdock/task-<12 hex>` to a remote **name**:
//!   never `+`, never `--force`, never another ref (`--no-follow-tags --recurse-submodules=no`
//!   override `push.followTags` / `push.recurseSubmodules`), never a URL or path as the remote.
//! * [`remote_ref_sha`] is the read-only probe reconciliation uses (`git ls-remote`).
//! * [`range_sensitive_files`] and [`sole_url`] are the read-only checks before a push (P7-2b): no
//!   sensitive file anywhere in the pushed history, and git pushes to the one URL `ls-remote`
//!   reads.

use std::time::Duration;

use agentdock_policy::path_scope::ScopedPath;

use crate::git::diff::is_sensitive_path;
use crate::git::{Git, GitError, GitOutput, TIMEOUT_CHECKOUT, TIMEOUT_DEFAULT};

/// Passed as one argv entry; well below the 32,767-character Windows command-line limit.
pub const MAX_COMMIT_MESSAGE_CHARS: usize = 8_000;
/// `git push` timeout (P5-1 checkout/network class).
pub const PUSH_TIMEOUT: Duration = TIMEOUT_CHECKOUT;

const TASK_BRANCH_PREFIX: &str = "agentdock/task-";
const TASK_SLUG_LEN: usize = 12;

#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    #[error("nothing to commit")]
    NothingToCommit,
    /// The index has already been restored (`git reset -q`); the working tree is untouched.
    #[error("sensitive files would be committed: {0:?}")]
    SensitiveFiles(Vec<String>),
    #[error("invalid commit message")]
    BadMessage,
    #[error("branch {0} is not an AgentDock task branch")]
    NotTaskBranch(String),
    #[error("invalid remote or sha")]
    BadArgument,
    /// The task ref's porcelain line is `!` with `[rejected]` or `[remote rejected]`, and no
    /// other ref was reported: the remote refused the update (non-fast-forward, protected, hook).
    #[error("push rejected by remote (non-fast-forward or protected)")]
    Rejected,
    /// The push ran but its output does not prove the outcome of the task ref (no line for it,
    /// another ref reported, `[remote failure]`, ...): it may have landed.
    #[error("push outcome not confirmed: {0}")]
    Unconfirmed(String),
    /// `git commit` found no usable `user.name` / `user.email`. No commit was made; the changes
    /// stay staged.
    #[error("git has no user name and e-mail for commits")]
    IdentityMissing,
    #[error(transparent)]
    Git(#[from] GitError),
}

impl WriteError {
    /// `true` when the push certainly changed nothing on the remote: refused before the push
    /// process started (argument checks, the wrapper's preflight refusals, no git), or refused by
    /// the remote itself. Every other error (timeout, kill, network, unparseable output, config
    /// changed while running, I/O) may have landed (`checkpoint-and-replay.md` Rule 5).
    pub fn push_not_applied(&self) -> bool {
        match self {
            WriteError::NotTaskBranch(_) | WriteError::BadArgument | WriteError::Rejected => true,
            WriteError::Git(e) => matches!(
                e,
                GitError::NotFound
                    | GitError::TooOld { .. }
                    | GitError::BadArgument
                    | GitError::UnsupportedSubcommand(_)
                    | GitError::UntrustedRepoConfig(_)
                    | GitError::UnsafeRepoLayout(_)
                    | GitError::SubmoduleLimit
            ),
            WriteError::Unconfirmed(_) => false,
            WriteError::NothingToCommit
            | WriteError::SensitiveFiles(_)
            | WriteError::BadMessage
            | WriteError::IdentityMissing => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Committed {
    pub head_sha: String,
    pub branch: String,
}

fn ok(out: GitOutput) -> Result<GitOutput, GitError> {
    if out.status == 0 {
        Ok(out)
    } else {
        Err(GitError::Failed {
            status: out.status,
            stderr: out.stderr,
        })
    }
}

/// stderr of `git commit` without an author identity (redacted, whitespace-collapsed). A
/// translated git does not match: its text then reaches the user as [`GitError::Failed`].
fn is_missing_identity(stderr: &str) -> bool {
    stderr.contains("Please tell me who you are")
}

fn first_line(out: &GitOutput) -> String {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_owned()
}

/// `diff --name-status -z`: `<status>\0<path>\0`, or `<R|C><score>\0<old>\0<new>\0` (the new
/// path is the one in the commit). Returns `(status letter, path in the commit)`.
fn staged_entries(out: &[u8]) -> Vec<(char, String)> {
    let entries = name_status_entries(out, false).into_iter();
    entries.map(|(_, letter, path)| (letter, path)).collect()
}

/// `log --name-status -z --format=%H`: `<id>\0` per commit, then its entries as in
/// [`staged_entries`] (the first status of a commit comes after a newline). Returns every
/// `(commit id, status letter, path in that commit)` of every commit.
fn log_entries(out: &[u8]) -> Vec<(String, char, String)> {
    name_status_entries(out, true)
}

fn name_status_entries(out: &[u8], commit_ids: bool) -> Vec<(String, char, String)> {
    let mut fields = out
        .split(|b| *b == 0)
        .map(|f| String::from_utf8_lossy(f).into_owned());
    let mut entries = Vec::new();
    let mut commit = String::new();
    while let Some(field) = fields.next() {
        let status = field.trim_start_matches('\n');
        if status.is_empty() {
            continue;
        }
        if commit_ids && is_full_sha(status) {
            commit = status.to_owned();
            continue;
        }
        let letter = status.chars().next().unwrap_or('?');
        let path = if matches!(letter, 'R' | 'C') {
            fields.next();
            fields.next()
        } else {
            fields.next()
        };
        match path {
            Some(path) => entries.push((commit.clone(), letter, path)),
            None => break,
        }
    }
    entries
}

/// `git add -A`; check the staged names; `git commit -m <message>`. Uses the user's own
/// `user.name` / `user.email` and signing settings (global config); hooks never run (P5-1).
pub async fn commit_all(
    git: &Git,
    worktree: &ScopedPath,
    message: &str,
) -> Result<Committed, WriteError> {
    let message = message.trim_end();
    if message.is_empty()
        || message.contains('\0')
        || message.chars().count() > MAX_COMMIT_MESSAGE_CHARS
    {
        return Err(WriteError::BadMessage);
    }
    git.run_ok(worktree, &["add", "-A"], TIMEOUT_DEFAULT)
        .await?;
    // The staged list after `add -A` is the reliable one (a `.gitignore` exception cannot hide a
    // sensitive file from it). `-z`: names are never quoted.
    let staged = git
        .run_ok(
            worktree,
            &["diff", "--cached", "--name-status", "-z"],
            TIMEOUT_DEFAULT,
        )
        .await?;
    let entries = staged_entries(&staged.stdout);
    if entries.is_empty() {
        return Err(WriteError::NothingToCommit);
    }
    // Deleting a tracked sensitive file removes it from the next commit: allowed.
    let sensitive: Vec<String> = entries
        .into_iter()
        .filter(|(status, name)| *status != 'D' && is_sensitive_path(name))
        .map(|(_, name)| name)
        .collect();
    if !sensitive.is_empty() {
        // Index only: the files stay in the working tree for the user to deal with.
        git.run_ok(worktree, &["reset", "-q"], TIMEOUT_DEFAULT)
            .await?;
        return Err(WriteError::SensitiveFiles(sensitive));
    }
    git.run_ok(worktree, &["commit", "-m", message], TIMEOUT_DEFAULT)
        .await
        .map_err(|e| match e {
            GitError::Failed { stderr, .. } if is_missing_identity(&stderr) => {
                WriteError::IdentityMissing
            }
            e => e.into(),
        })?;
    let head = git
        .run_ok(
            worktree,
            &["rev-parse", "--verify", "HEAD"],
            TIMEOUT_DEFAULT,
        )
        .await?;
    let branch = git
        .run_ok(
            worktree,
            &["symbolic-ref", "--short", "HEAD"],
            TIMEOUT_DEFAULT,
        )
        .await?;
    Ok(Committed {
        head_sha: first_line(&head),
        branch: first_line(&branch),
    })
}

/// A file name in the history of a push, with the commit that brought it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RangeFile {
    /// Full commit id.
    pub commit: String,
    /// Path in that commit, relative to the repository.
    pub path: String,
}

/// Sensitive names ([`is_sensitive_path`]) added or modified by **any** commit of `base..sha`,
/// also when a later commit removed them again: a push publishes the history, not only the last
/// tree. One entry for each commit that did (the user has to rewrite all of them), newest first.
/// Rename / copy: the new path; a deletion alone is not blocked (as in [`commit_all`]).
pub async fn range_sensitive_files(
    git: &Git,
    worktree: &ScopedPath,
    base: &str,
    sha: &str,
) -> Result<Vec<RangeFile>, WriteError> {
    if !is_full_sha(base) || !is_full_sha(sha) {
        return Err(WriteError::BadArgument);
    }
    let range = format!("{base}..{sha}");
    let out = git
        .run_ok(
            worktree,
            &[
                "--no-replace-objects",
                "log",
                "--name-status",
                "-z",
                "-M",
                "--format=%H",
                "--no-ext-diff",
                "--no-textconv",
                "--no-show-signature",
                "--diff-merges=first-parent",
                "--no-color",
                "--root",
                &range,
            ],
            TIMEOUT_DEFAULT,
        )
        .await?;
    let entries = log_entries(&out.stdout).into_iter();
    Ok(entries
        .filter(|(_, status, path)| *status != 'D' && is_sensitive_path(path))
        .map(|(commit, _, path)| RangeFile { commit, path })
        .collect())
}

/// The URL git pushes `remote` to, when there is exactly one and it is the fetch URL `ls-remote`
/// reads (the effect fallback and `reconcile`): `remote get-url --push --all` (after
/// `pushInsteadOf` / `insteadOf`) is one line equal to `remote get-url`. `None`: a `pushurl`, a
/// `pushInsteadOf` rewrite or a second `url` makes them differ. It may carry credentials: compare
/// or parse it, never log, show or store it.
pub async fn sole_url(
    git: &Git,
    worktree: &ScopedPath,
    remote: &str,
) -> Result<Option<String>, WriteError> {
    check_remote(git, worktree, remote).await?;
    let fetch = git
        .run_ok(worktree, &["remote", "get-url", remote], TIMEOUT_DEFAULT)
        .await?;
    let push = git
        .run_ok(
            worktree,
            &["remote", "get-url", "--push", "--all", remote],
            TIMEOUT_DEFAULT,
        )
        .await?;
    let push = String::from_utf8_lossy(&push.stdout);
    let push: Vec<&str> = push
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let fetch = first_line(&fetch);
    Ok((push == [fetch.as_str()]).then_some(fetch))
}

/// The fetch URL of `remote` after `insteadOf` (P7-2b-2: which GitHub repository `origin` is);
/// read-only. It may carry credentials: parse it, never log, show or store it.
pub async fn remote_url(
    git: &Git,
    worktree: &ScopedPath,
    remote: &str,
) -> Result<String, WriteError> {
    check_remote(git, worktree, remote).await?;
    let out = git
        .run_ok(worktree, &["remote", "get-url", remote], TIMEOUT_DEFAULT)
        .await?;
    Ok(first_line(&out))
}

/// First parent of the commit `sha` (`None` for a root commit); read-only.
pub async fn first_parent(
    git: &Git,
    worktree: &ScopedPath,
    sha: &str,
) -> Result<Option<String>, WriteError> {
    if !is_full_sha(sha) {
        return Err(WriteError::BadArgument);
    }
    let spec = format!("{sha}^");
    let out = git
        .run(
            worktree,
            &["rev-parse", "--verify", "--quiet", &spec],
            TIMEOUT_DEFAULT,
        )
        .await?;
    match out.status {
        0 => Ok(Some(first_line(&out))),
        1 => Ok(None),
        status => Err(WriteError::Git(GitError::Failed {
            status,
            stderr: out.stderr,
        })),
    }
}

/// `^agentdock/task-[0-9a-f]{12}$` (P5-2's branch name).
fn is_task_branch(branch: &str) -> bool {
    branch.strip_prefix(TASK_BRANCH_PREFIX).is_some_and(|slug| {
        slug.len() == TASK_SLUG_LEN
            && slug
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// 40 (SHA-1) or 64 (SHA-256) lower-case hex characters.
fn is_full_sha(sha: &str) -> bool {
    matches!(sha.len(), 40 | 64)
        && sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A remote **name** listed by `git remote`: never a URL, a path or `<helper>::...` (those would
/// bypass the wrapper's check of the configured remote URL). The lexical check runs first, so an
/// address never reaches git at all.
async fn check_remote(git: &Git, worktree: &ScopedPath, remote: &str) -> Result<(), WriteError> {
    let lexical = !remote.is_empty()
        && remote.len() <= 128
        && remote.starts_with(|c: char| c.is_ascii_alphanumeric())
        && remote
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if lexical && remote_exists(git, worktree, remote).await? {
        Ok(())
    } else {
        Err(WriteError::BadArgument)
    }
}

/// `true` when `git remote` lists `name` (read-only).
pub async fn remote_exists(git: &Git, worktree: &ScopedPath, name: &str) -> Result<bool, GitError> {
    let out = ok(git
        .run(
            worktree,
            &["--no-optional-locks", "remote"],
            TIMEOUT_DEFAULT,
        )
        .await?)?;
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|l| l.trim() == name))
}

/// What `git push --porcelain` proves about the one ref it was asked to update.
#[derive(Debug, PartialEq, Eq)]
enum PushReport {
    Updated,
    Rejected,
    Unconfirmed(&'static str),
}

/// Porcelain ref lines are `<flag>\t<from>:<to>\t<summary>`. Only the line for `dst` decides, and
/// only when it is the sole ref line: `[rejected]` / `[remote rejected]` are refusals; `!` with
/// any other summary (`[remote failure]`: sent, no report) proves nothing.
fn read_porcelain(stdout: &str, status: i32, dst: &str) -> PushReport {
    let mut ours = None;
    for line in stdout.lines() {
        let mut parts = line.splitn(3, '\t');
        let (Some(flag), Some(refs)) = (parts.next(), parts.next()) else {
            continue;
        };
        if flag.chars().count() != 1 {
            continue;
        }
        let to = refs.rsplit_once(':').map_or(refs, |(_, to)| to);
        if to != dst {
            return PushReport::Unconfirmed("another ref was reported");
        }
        if ours.is_some() {
            return PushReport::Unconfirmed("the ref was reported twice");
        }
        ours = Some((flag, parts.next().unwrap_or("")));
    }
    match ours {
        None => PushReport::Unconfirmed("no status line for the ref"),
        Some((" " | "*" | "=", _)) if status == 0 => PushReport::Updated,
        Some(("!", summary))
            if summary.starts_with("[rejected]") || summary.starts_with("[remote rejected]") =>
        {
            PushReport::Rejected
        }
        Some(_) => PushReport::Unconfirmed("the ref status is not a confirmed result"),
    }
}

/// The push argv: `--no-follow-tags` / `--recurse-submodules=no` switch off `push.followTags` /
/// `push.recurseSubmodules` (global or repo config), which would push refs beyond `refspec`.
fn push_argv<'a>(remote: &'a str, refspec: &'a str) -> [&'a str; 6] {
    [
        "push",
        "--porcelain",
        "--no-follow-tags",
        "--recurse-submodules=no",
        remote,
        refspec,
    ]
}

/// `git push --porcelain <remote> <sha>:refs/heads/<branch>`. Never force, never another ref.
pub async fn push_ref(
    git: &Git,
    worktree: &ScopedPath,
    remote: &str,
    branch: &str,
    sha: &str,
) -> Result<(), WriteError> {
    push_ref_with_timeout(git, worktree, remote, branch, sha, PUSH_TIMEOUT).await
}

/// [`push_ref`] with an explicit timeout (tests use a tiny one to get a killed push).
#[doc(hidden)]
pub async fn push_ref_with_timeout(
    git: &Git,
    worktree: &ScopedPath,
    remote: &str,
    branch: &str,
    sha: &str,
    timeout: Duration,
) -> Result<(), WriteError> {
    if !is_task_branch(branch) {
        return Err(WriteError::NotTaskBranch(branch.to_owned()));
    }
    if !is_full_sha(sha) {
        return Err(WriteError::BadArgument);
    }
    check_remote(git, worktree, remote).await?;
    let dst = format!("refs/heads/{branch}");
    let refspec = format!("{sha}:{dst}");
    let out = git
        .run(worktree, &push_argv(remote, &refspec), timeout)
        .await?;
    match read_porcelain(&String::from_utf8_lossy(&out.stdout), out.status, &dst) {
        PushReport::Updated => Ok(()),
        PushReport::Rejected => Err(WriteError::Rejected),
        PushReport::Unconfirmed(why) => Err(WriteError::Unconfirmed(format!(
            "{why} (exit {}): {}",
            out.status, out.stderr
        ))),
    }
}

/// `git ls-remote --refs <remote> refs/heads/<branch>`. `Ok(None)` = the ref is absent on the
/// remote. Read-only.
pub async fn remote_ref_sha(
    git: &Git,
    worktree: &ScopedPath,
    remote: &str,
    branch: &str,
) -> Result<Option<String>, GitError> {
    if !is_task_branch(branch) {
        return Err(GitError::BadArgument);
    }
    match check_remote(git, worktree, remote).await {
        Ok(()) => {}
        Err(WriteError::Git(e)) => return Err(e),
        Err(_) => return Err(GitError::BadArgument),
    }
    let full = format!("refs/heads/{branch}");
    let out = git
        .run_ok(
            worktree,
            &["ls-remote", "--refs", remote, &full],
            TIMEOUT_DEFAULT,
        )
        .await?;
    // `ls-remote` patterns match ref name tails; only the exact name counts.
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some((sha, name)) = line.split_once('\t') {
            if name.trim() == full {
                let sha = sha.trim().to_ascii_lowercase();
                return if is_full_sha(&sha) {
                    Ok(Some(sha))
                } else {
                    Err(GitError::Failed {
                        status: 0,
                        stderr: "unexpected ls-remote output".into(),
                    })
                };
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        is_missing_identity, log_entries, push_argv, read_porcelain, staged_entries, PushReport,
        WriteError,
    };
    use crate::git::GitError;

    const DST: &str = "refs/heads/agentdock/task-0123456789ab";
    const SHA: &str = "1111111111111111111111111111111111111111";

    fn line(flag: &str, to: &str, summary: &str) -> String {
        format!("To agentdocktest::k\n{flag}\t{SHA}:{to}\t{summary}\nDone\n")
    }

    #[test]
    fn missing_identity_is_recognised() {
        assert!(is_missing_identity(
            "Author identity unknown *** Please tell me who you are. Run git config --global \
             user.email \"you@example.com\""
        ));
        for other in [
            "fatal: Unable to create '.git/index.lock': File exists.",
            "error: gpg failed to sign the data",
            "",
        ] {
            assert!(!is_missing_identity(other), "{other}");
        }
    }

    #[test]
    fn porcelain_updated_only_with_exit_zero() {
        for flag in [" ", "*", "="] {
            let out = line(flag, DST, "[new branch]");
            assert_eq!(read_porcelain(&out, 0, DST), PushReport::Updated, "{flag}");
            assert!(matches!(
                read_porcelain(&out, 1, DST),
                PushReport::Unconfirmed(_)
            ));
        }
    }

    #[test]
    fn porcelain_rejected_only_for_rejected_summaries() {
        for summary in [
            "[rejected] (non-fast-forward)",
            "[remote rejected] (pre-receive hook declined)",
        ] {
            let out = line("!", DST, summary);
            assert_eq!(
                read_porcelain(&out, 1, DST),
                PushReport::Rejected,
                "{summary}"
            );
        }
    }

    #[test]
    fn porcelain_remote_failure_is_unconfirmed() {
        let out = line(
            "!",
            DST,
            "[remote failure] (remote failed to report status)",
        );
        assert!(matches!(
            read_porcelain(&out, 1, DST),
            PushReport::Unconfirmed(_)
        ));
    }

    #[test]
    fn porcelain_other_ref_is_unconfirmed() {
        // `push.followTags`: the branch landed, a tag was refused.
        let out = format!(
            "{}!\trefs/tags/v1:refs/tags/v1\t[rejected] (already exists)\n",
            line(" ", DST, "[new branch]")
        );
        assert!(matches!(
            read_porcelain(&out, 1, DST),
            PushReport::Unconfirmed(_)
        ));
        let out = format!(
            "*\trefs/tags/v1:refs/tags/v1\t[new tag]\n{}",
            line(" ", DST, "[new branch]")
        );
        assert!(matches!(
            read_porcelain(&out, 0, DST),
            PushReport::Unconfirmed(_)
        ));
        let other = line(
            "!",
            "refs/heads/agentdock/task-aaaaaaaaaaaa",
            "[rejected] (x)",
        );
        assert!(matches!(
            read_porcelain(&other, 1, DST),
            PushReport::Unconfirmed(_)
        ));
    }

    #[test]
    fn porcelain_without_ref_line_is_unconfirmed() {
        for (out, status) in [("", 0), ("Done\n", 0), ("To x\n", 128)] {
            assert!(matches!(
                read_porcelain(out, status, DST),
                PushReport::Unconfirmed(_)
            ));
        }
    }

    #[test]
    fn porcelain_duplicate_ref_line_is_unconfirmed() {
        let ok = line(" ", DST, "[new branch]");
        let rejected = line("!", DST, "[rejected] (non-fast-forward)");
        for out in [format!("{ok}{rejected}"), format!("{rejected}{rejected}")] {
            for status in [0, 1] {
                assert!(
                    matches!(
                        read_porcelain(&out, status, DST),
                        PushReport::Unconfirmed(_)
                    ),
                    "{out} (exit {status})"
                );
            }
        }
    }

    /// The layout git 2.45 prints (an empty commit, a merge, a rename, add then delete).
    #[test]
    fn log_entries_reads_every_commit() {
        let (h1, h2, h3) = ("1".repeat(40), "2".repeat(40), "3".repeat(64));
        let out = format!(
            "{h1}\0{h2}\0\nA\0side.txt\0{h3}\0\nD\0.env\0R100\0a.txt\0b.txt\0{h1}\0\nA\0.env\0A\0a b/數.txt\0"
        );
        assert_eq!(
            log_entries(out.as_bytes()),
            [
                (&h2, 'A', "side.txt"),
                (&h3, 'D', ".env"),
                (&h3, 'R', "b.txt"),
                (&h1, 'A', ".env"),
                (&h1, 'A', "a b/數.txt")
            ]
            .map(|(c, s, p)| (c.clone(), s, p.to_owned()))
        );
        assert!(log_entries(b"").is_empty());
    }

    #[test]
    fn push_argv_switches_off_extra_refs() {
        assert_eq!(
            push_argv("origin", "a:refs/heads/b"),
            [
                "push",
                "--porcelain",
                "--no-follow-tags",
                "--recurse-submodules=no",
                "origin",
                "a:refs/heads/b",
            ]
        );
    }

    #[test]
    fn only_certain_refusals_claim_nothing_happened() {
        assert!(WriteError::Rejected.push_not_applied());
        assert!(WriteError::BadArgument.push_not_applied());
        assert!(!WriteError::Unconfirmed("no status line".into()).push_not_applied());
        assert!(!WriteError::Git(GitError::Timeout(Duration::from_secs(1))).push_not_applied());
        assert!(!WriteError::Git(GitError::Failed {
            status: 128,
            stderr: "fatal".into()
        })
        .push_not_applied());
    }

    #[test]
    fn staged_entries_reads_status_and_new_path() {
        let out = b"M\0a.txt\0D\0.env\0R100\0old.txt\0new name.txt\0A\0x/.env.local\0";
        assert_eq!(
            staged_entries(out),
            vec![
                ('M', "a.txt".to_owned()),
                ('D', ".env".to_owned()),
                ('R', "new name.txt".to_owned()),
                ('A', "x/.env.local".to_owned()),
            ]
        );
    }
}
