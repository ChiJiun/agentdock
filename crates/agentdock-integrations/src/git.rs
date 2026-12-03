//! Git CLI wrapper (P5-1, issue #9). Every `git` command AgentDock itself runs goes through
//! [`Git`].
//!
//! * The executable is resolved once ([`Git::discover`]) to an absolute path; a relative PATH
//!   entry is never used, so a repository's own `git.exe` is never started (Windows searches the
//!   current directory first).
//! * No shell: the command is the absolute path plus an argument vector.
//! * The child starts from an empty environment: [`agentdock_process::env::ENV_ALLOWLIST`] plus
//!   `XDG_CONFIG_HOME`, `GIT_TERMINAL_PROMPT=0` and `GCM_INTERACTIVE=never`. Inherited `GIT_DIR`,
//!   `GIT_WORK_TREE`, `GIT_INDEX_FILE` and every other `GIT_*` name are never passed.
//! * Every call is prefixed with [`safe_config`] (`-c` pairs): the agent can edit the repository's
//!   `.git/config` and `.git/hooks`, and AgentDock's `git status` / `git commit` must never run a
//!   program it planted. `core.sshCommand` is deliberately not overridden.
//! * stdout and stderr are drained concurrently with caps; exceeding a cap or the timeout kills
//!   the process.
//! * stderr is lossy-decoded, redacted (P2-7), whitespace-collapsed and cut to 240 characters
//!   before it reaches [`GitOutput`] or [`GitError`].
//!
//! The user's global git configuration (identity, credential helper) is still read: AgentDock
//! never prints it, and `core.hooksPath`, `core.fsmonitor` and friends are overridden by the
//! command-line `-c` pairs, which take precedence over every config file.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use agentdock_core::redact::Redactor;
use agentdock_policy::path_scope::ScopedPath;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

/// Minimum Git: `git worktree list --porcelain -z` needs 2.36.
pub const MIN_GIT: (u32, u32) = (2, 36);
pub const TIMEOUT_DEFAULT: Duration = Duration::from_secs(30);
pub const TIMEOUT_CHECKOUT: Duration = Duration::from_secs(120);
pub const MAX_STDOUT: usize = 1_000_000;
pub const MAX_STDERR: usize = 64 * 1024;
/// Characters of (redacted) stderr kept in a [`GitOutput`] and in [`GitError::Failed`].
const STDERR_CHARS: usize = 240;

/// Extra host variables git may need beyond `ENV_ALLOWLIST` (`ProgramData` is already there).
const EXTRA_ENV: &[&str] = &["XDG_CONFIG_HOME"];

/// Always prepended as `-c key=value` pairs, before the subcommand.
pub fn safe_config(empty_hooks_dir: &Path) -> Vec<String> {
    let hooks = empty_hooks_dir.to_string_lossy().replace('\\', "/");
    let mut out = Vec::new();
    for pair in [
        // The repo config can name any program to run during `git status`.
        "core.fsmonitor=false".to_string(),
        // The agent can write `.git/hooks/*`; AgentDock's commits must not run them.
        format!("core.hooksPath={hooks}"),
        // `ext::` runs arbitrary commands.
        "protocol.ext.allow=never".to_string(),
        // Default since Git 2.38.1; stated explicitly.
        "protocol.file.allow=user".to_string(),
        // No password dialog, no GCM prompt.
        "core.askPass=".to_string(),
        "credential.interactive=never".to_string(),
    ] {
        out.push("-c".to_string());
        out.push(pair);
    }
    out
}

#[derive(Debug, Clone)]
pub struct GitOutput {
    pub status: i32,
    pub stdout: Vec<u8>,
    /// Lossy UTF-8, redacted, whitespace-collapsed, at most 240 characters.
    pub stderr: String,
}

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("git executable not found")]
    NotFound,
    #[error("git {found} is older than the required 2.36")]
    TooOld { found: String },
    #[error("git timed out after {0:?}")]
    Timeout(Duration),
    #[error("git output exceeded the limit")]
    OutputTooLarge,
    /// `stderr` is redacted and at most 240 characters.
    #[error("git failed (exit {status}): {stderr}")]
    Failed { status: i32, stderr: String },
    #[error("invalid git argument")]
    BadArgument,
    #[error("io error: {0:?}")]
    Io(std::io::ErrorKind),
}

#[derive(Debug, Clone)]
pub struct Git {
    exe: PathBuf,
    version: (u32, u32, u32),
    hooks_dir: PathBuf,
    redactor: Arc<Redactor>,
}

impl Git {
    /// Resolves git: `explicit` (from settings), else the first **absolute** directory of
    /// `path_dirs` that contains `git.exe` (Windows) / `git` (Unix). Runs `git --version`,
    /// enforces [`MIN_GIT`] and creates `hooks_dir` (empty) under the app data dir.
    pub async fn discover(
        explicit: Option<&Path>,
        path_dirs: &[PathBuf],
        hooks_dir: PathBuf,
        redactor: Arc<Redactor>,
    ) -> Result<Self, GitError> {
        let exe = resolve_exe(explicit, path_dirs).ok_or(GitError::NotFound)?;
        let mut cmd = base_command(&exe);
        cmd.arg("--version");
        let out = cmd.output().await.map_err(|e| GitError::Io(e.kind()))?;
        if !out.status.success() {
            return Err(GitError::NotFound);
        }
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let version = parse_version(&text).ok_or(GitError::NotFound)?;
        if (version.0, version.1) < MIN_GIT {
            return Err(GitError::TooOld {
                found: format!("{}.{}.{}", version.0, version.1, version.2),
            });
        }
        std::fs::create_dir_all(&hooks_dir).map_err(|e| GitError::Io(e.kind()))?;
        Ok(Self {
            exe,
            version,
            hooks_dir,
            redactor,
        })
    }

    pub fn version(&self) -> (u32, u32, u32) {
        self.version
    }

    /// Runs `git <safe -c ...> -C <cwd> <args...>`. A non-zero exit is returned as
    /// `Ok(GitOutput)`; callers decide. `cwd` is a `ScopedPath`, so an unchecked path cannot be
    /// passed.
    pub async fn run(
        &self,
        cwd: &ScopedPath,
        args: &[&str],
        timeout: Duration,
    ) -> Result<GitOutput, GitError> {
        self.run_with_limits(cwd, args, timeout, MAX_STDOUT, MAX_STDERR)
            .await
    }

    /// Like [`Git::run`], but a non-zero exit is [`GitError::Failed`].
    pub async fn run_ok(
        &self,
        cwd: &ScopedPath,
        args: &[&str],
        timeout: Duration,
    ) -> Result<GitOutput, GitError> {
        let out = self.run(cwd, args, timeout).await?;
        if out.status == 0 {
            Ok(out)
        } else {
            Err(GitError::Failed {
                status: out.status,
                stderr: out.stderr,
            })
        }
    }

    /// [`Git::run`] with explicit output caps. Public only so the tests can use a small cap.
    #[doc(hidden)]
    pub async fn run_with_limits(
        &self,
        cwd: &ScopedPath,
        args: &[&str],
        timeout: Duration,
        max_stdout: usize,
        max_stderr: usize,
    ) -> Result<GitOutput, GitError> {
        if args.iter().any(|a| a.contains('\0')) {
            return Err(GitError::BadArgument);
        }
        let mut cmd = base_command(&self.exe);
        cmd.args(safe_config(&self.hooks_dir));
        cmd.arg("-C").arg(cwd.as_path());
        cmd.args(args);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn().map_err(|e| GitError::Io(e.kind()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or(GitError::Io(std::io::ErrorKind::Other))?;
        let stderr = child
            .stderr
            .take()
            .ok_or(GitError::Io(std::io::ErrorKind::Other))?;

        // Both pipes are drained at once (a full stderr pipe would block git). `try_join!` stops
        // at the first error, which is the cap being exceeded or an I/O failure.
        let work = async {
            let (out, err) = tokio::try_join!(
                read_capped(stdout, max_stdout),
                read_capped(stderr, max_stderr)
            )?;
            let status = child.wait().await.map_err(|e| GitError::Io(e.kind()))?;
            Ok::<_, GitError>((out, err, status))
        };
        match tokio::time::timeout(timeout, work).await {
            Ok(Ok((out, err, status))) => Ok(GitOutput {
                status: status.code().unwrap_or(-1),
                stdout: out,
                stderr: sanitize_stderr(&self.redactor, &err),
            }),
            Ok(Err(e)) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                Err(e)
            }
            Err(_) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                Err(GitError::Timeout(timeout))
            }
        }
    }
}

/// Parses "git version 2.45.0.windows.1" -> (2, 45, 0). The patch number is optional.
pub fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    let rest = s.trim().strip_prefix("git version")?.trim_start();
    let token = rest.split_whitespace().next()?;
    let mut parts = token.split('.');
    let mut next = |required: bool| -> Option<u32> {
        match parts.next() {
            Some(p) => {
                let digits: String = p.chars().take_while(char::is_ascii_digit).collect();
                digits.parse().ok()
            }
            None if required => None,
            None => Some(0),
        }
    };
    let major = next(true)?;
    let minor = next(true)?;
    let patch = next(false)?;
    Some((major, minor, patch))
}

/// Rejects values git would read as options or that are not safe ref names (WT-8). Callers
/// additionally run `git check-ref-format --branch <name>` for full validation.
pub fn check_ref_arg(s: &str) -> Result<(), GitError> {
    let bad = s.is_empty()
        || s.starts_with('-')
        || s.contains("..")
        || s.contains('\\')
        || s.chars().any(|c| c.is_whitespace() || c.is_control());
    if bad {
        Err(GitError::BadArgument)
    } else {
        Ok(())
    }
}

fn resolve_exe(explicit: Option<&Path>, path_dirs: &[PathBuf]) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return (p.is_absolute() && p.is_file()).then(|| p.to_path_buf());
    }
    let name = if cfg!(windows) { "git.exe" } else { "git" };
    path_dirs
        .iter()
        // Relative and empty entries would resolve against the current directory.
        .filter(|d| d.is_absolute())
        .map(|d| d.join(name))
        .find(|c| c.is_file())
}

/// `env_clear()` + allow-list; no stdin, no console window, killed on drop.
fn base_command(exe: &Path) -> Command {
    let mut cmd = Command::new(exe);
    cmd.env_clear();
    for name in agentdock_process::env::ENV_ALLOWLIST
        .iter()
        .chain(EXTRA_ENV.iter())
    {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    cmd.env("GIT_TERMINAL_PROMPT", OsString::from("0"));
    cmd.env("GCM_INTERACTIVE", OsString::from("never"));
    cmd.stdin(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    {
        // CREATE_NO_WINDOW: no console flashes when a GUI process starts git.
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

async fn read_capped<R: AsyncRead + Unpin>(mut reader: R, max: usize) -> Result<Vec<u8>, GitError> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = reader
            .read(&mut chunk)
            .await
            .map_err(|e| GitError::Io(e.kind()))?;
        if n == 0 {
            return Ok(buf);
        }
        if buf.len() + n > max {
            return Err(GitError::OutputTooLarge);
        }
        buf.extend_from_slice(chunk.get(..n).unwrap_or_default());
    }
}

/// Lossy UTF-8 -> redaction -> collapse whitespace -> first 240 characters.
fn sanitize_stderr(redactor: &Redactor, bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let redacted = redactor.redact_text(&text).value;
    let collapsed = redacted.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(STDERR_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_windows_version() {
        assert_eq!(
            parse_version("git version 2.45.0.windows.1"),
            Some((2, 45, 0))
        );
    }

    #[test]
    fn parses_plain_version() {
        assert_eq!(parse_version("git version 2.36.6"), Some((2, 36, 6)));
    }

    #[test]
    fn rejects_garbage_version() {
        assert_eq!(parse_version("hello"), None);
    }

    #[test]
    fn ref_arg_rules() {
        assert!(check_ref_arg("agentdock/task-0123456789ab").is_ok());
        for bad in [
            "-x",
            "--upload-pack=evil",
            "a b",
            "a..b",
            "a\\b",
            "a\nb",
            "",
        ] {
            assert!(check_ref_arg(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn safe_config_contains_required_pairs() {
        let c = safe_config(std::path::Path::new("/x/hooks"));
        for needle in [
            "core.fsmonitor=false",
            "core.hooksPath=/x/hooks",
            "protocol.ext.allow=never",
        ] {
            assert!(
                c.windows(2).any(|w| w[0] == "-c" && w[1] == needle),
                "{needle}"
            );
        }
    }

    #[test]
    fn safe_config_does_not_override_ssh_command() {
        let c = safe_config(std::path::Path::new("/x/hooks"));
        assert!(!c.iter().any(|s| s.contains("sshCommand")));
        assert_eq!(c.len() % 2, 0);
    }

    #[test]
    fn parse_version_without_patch() {
        assert_eq!(parse_version("git version 2.36"), Some((2, 36, 0)));
    }

    #[test]
    fn stderr_is_redacted_collapsed_and_cut() {
        let r = Redactor::new(&[], &[]);
        let raw = format!(
            "fatal: unable to access 'https://ghp_{}@h/x':\n\n   {}",
            "0".repeat(36),
            "z".repeat(500)
        );
        let s = sanitize_stderr(&r, raw.as_bytes());
        assert!(!s.contains("ghp_0"), "{s}");
        assert!(!s.contains('\n'));
        assert!(s.chars().count() <= 240);
    }
}
