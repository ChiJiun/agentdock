//! Commit and push (P7-2a, issues #10 / #9): the only Git writes that leave the task worktree's
//! index and branch, all through the P5-1 wrapper (hooks off, no local transport, checked flags).
//!
//! * [`commit_all`] stages everything, refuses (and unstages again, index only) when a sensitive
//!   file name ([`is_sensitive_path`]) is staged, and commits with the user's own identity.
//! * [`push_ref`] pushes exactly `<sha>:refs/heads/agentdock/task-<12 hex>` to a remote **name**:
//!   never `+`, never `--force`, never another ref, never a URL or path as the remote.
//! * [`remote_ref_sha`] is the read-only probe reconciliation uses (`git ls-remote`).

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
    /// A porcelain `!` line: the remote refused the update (non-fast-forward, protected, hook).
    #[error("push rejected by remote (non-fast-forward or protected)")]
    Rejected,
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
            WriteError::NothingToCommit
            | WriteError::SensitiveFiles(_)
            | WriteError::BadMessage => true,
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

fn first_line(out: &GitOutput) -> String {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_owned()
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
            &["diff", "--cached", "--name-only", "-z"],
            TIMEOUT_DEFAULT,
        )
        .await?;
    let names: Vec<String> = staged
        .stdout
        .split(|b| *b == 0)
        .filter(|n| !n.is_empty())
        .map(|n| String::from_utf8_lossy(n).into_owned())
        .collect();
    if names.is_empty() {
        return Err(WriteError::NothingToCommit);
    }
    let sensitive: Vec<String> = names.into_iter().filter(|n| is_sensitive_path(n)).collect();
    if !sensitive.is_empty() {
        // Index only: the files stay in the working tree for the user to deal with.
        git.run_ok(worktree, &["reset", "-q"], TIMEOUT_DEFAULT)
            .await?;
        return Err(WriteError::SensitiveFiles(sensitive));
    }
    git.run_ok(worktree, &["commit", "-m", message], TIMEOUT_DEFAULT)
        .await?;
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
    if !lexical {
        return Err(WriteError::BadArgument);
    }
    let out = ok(git
        .run(
            worktree,
            &["--no-optional-locks", "remote"],
            TIMEOUT_DEFAULT,
        )
        .await?)?;
    let listed = String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|l| l.trim() == remote);
    if listed {
        Ok(())
    } else {
        Err(WriteError::BadArgument)
    }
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
    let refspec = format!("{sha}:refs/heads/{branch}");
    let out = git
        .run(
            worktree,
            &["push", "--porcelain", remote, &refspec],
            timeout,
        )
        .await?;
    // Porcelain ref lines are `<flag>\t<from>:<to>\t<summary>`; `!` = the ref was refused.
    let refused = String::from_utf8_lossy(&out.stdout)
        .lines()
        .any(|l| l.starts_with("!\t"));
    if refused {
        return Err(WriteError::Rejected);
    }
    ok(out)?;
    Ok(())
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
