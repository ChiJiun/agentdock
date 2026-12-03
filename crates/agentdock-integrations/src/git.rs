//! Git CLI wrapper (P5-1, issue #9). Every `git` command AgentDock itself runs goes through
//! [`Git`].
//!
//! # What is guaranteed
//!
//! * The executable is resolved once ([`Git::discover`]) to an absolute path; a relative PATH
//!   entry is never used, so a repository's own `git.exe` is never started (Windows searches the
//!   current directory first).
//! * No shell: the command is the absolute path plus an argument vector. Leading (global)
//!   options in `args` are limited to [`SAFE_GLOBAL_FLAGS`], so a caller cannot override
//!   [`safe_config`] with `-c`, `--git-dir`, `--exec-path` and the like.
//! * The child starts from an empty environment: [`agentdock_process::env::ENV_ALLOWLIST`] plus
//!   `XDG_CONFIG_HOME`, `GIT_TERMINAL_PROMPT=0`, `GCM_INTERACTIVE=never`, `GIT_EDITOR=false` and
//!   `GIT_SEQUENCE_EDITOR=false`. Inherited `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE` and every
//!   other `GIT_*` name are never passed.
//! * Every call is prefixed with [`safe_config`] (`-c` pairs; command-line config beats every
//!   config file): `core.fsmonitor` off, `core.hooksPath` at an empty directory, no `ext::`
//!   transport, no signature checks in `log`. `core.sshCommand` is deliberately not overridden.
//! * **Trust boundary for configuration**: the user's global and system git config is trusted
//!   (identity, credential helper, git-lfs filters installed with `git lfs install`). The
//!   repository's own config (scope `local`, `worktree`, anything included from it, `.gitmodules`)
//!   is **not**: the agent can edit it. Before every command, a preflight
//!   (`git config --list --show-origin --show-scope`, with the same safe config, timeout and
//!   caps) lists the untrusted entries, and the command is refused with
//!   [`GitError::UntrustedRepoConfig`] when a key in [`BLOCKED_REPO_KEYS`] is present: those keys
//!   make git run a program or change the work tree. Consequence: filters installed with
//!   `git lfs install --local` are refused; install git-lfs globally.
//! * The whole process tree is supervised (Windows Job Object, Unix process group). A timeout or
//!   an exceeded output cap kills the tree, not only the launcher (`Git\cmd\git.exe` starts
//!   `mingw64\bin\git.exe`, which starts `sh`, editors, `git-daemon`, ...).
//! * stdout and stderr are drained concurrently with caps; stderr is lossy-decoded, redacted
//!   (P2-7), whitespace-collapsed and cut to 240 characters before it reaches [`GitOutput`] or
//!   [`GitError`].
//!
//! # Residual risk (defense in depth, not a proof)
//!
//! * [`BLOCKED_REPO_KEYS`] may be incomplete: git has many config keys that name programs, and
//!   new ones appear in new versions. Keys not on the list (for example `http.*`, `url.*`,
//!   `submodule.*.update`, `alias.*`) are not checked; the `.gitattributes` / `.gitmodules` files
//!   themselves are not inspected.
//! * The preflight and the real command are two git runs; a config edited in between is not
//!   covered (the agent runs concurrently with AgentDock).
//! * A preflight that cannot be completed (non-zero exit, timeout, cap) fails closed.
//! * Subcommand-level options (`--upload-pack=...`, `--config=...`) are not validated here;
//!   callers pass ref names through [`check_ref_arg`].

use std::any::Any;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;

use agentdock_core::redact::Redactor;
use agentdock_policy::path_scope::ScopedPath;
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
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
/// How long to wait for the killed direct child to be reaped.
const REAP_GRACE: Duration = Duration::from_secs(5);

/// Extra host variables git may need beyond `ENV_ALLOWLIST` (`ProgramData` is already there).
const EXTRA_ENV: &[&str] = &["XDG_CONFIG_HOME"];

/// Options allowed before the subcommand. Anything else that starts with `-` there (`-c`,
/// `--config-env`, `--exec-path`, `--git-dir`, `--work-tree`, `--namespace`, `--super-prefix`,
/// `-C`, `--bare`, `--attr-source`, ...) changes how git itself is configured or which
/// repository it works on, and is refused. None of these takes a value.
pub const SAFE_GLOBAL_FLAGS: &[&str] = &[
    "--no-optional-locks",
    "--no-pager",
    "--literal-pathspecs",
    "--glob-pathspecs",
    "--noglob-pathspecs",
    "--icase-pathspecs",
    "--no-replace-objects",
    "--no-lazy-fetch",
];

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
        // `log` would run `gpg.program` on a forged `gpgsig` header.
        "log.showSignature=false".to_string(),
    ] {
        out.push("-c".to_string());
        out.push(pair);
    }
    out
}

/// How the subsection of a config key (`section.subsection.variable`) must look to match.
#[derive(Clone, Copy)]
enum Sub {
    /// `section.variable`
    None,
    /// `section.<anything>.variable`
    Some,
    /// Either of the two.
    Any,
}

/// Repo-level config keys that make git run a program or move the work tree
/// `(section, subsection, variable)`, all compared case-insensitively; variable `*` is any.
///
/// **Defense in depth: this list may be incomplete.** See the module documentation.
const BLOCKED_REPO_KEYS: &[(&str, Sub, &str)] = &[
    // Content filters (`.gitattributes`): status, add, diff, checkout, worktree add.
    ("filter", Sub::Some, "clean"),
    ("filter", Sub::Some, "smudge"),
    ("filter", Sub::Some, "process"),
    // Signing programs (commit.gpgsign, log.showSignature, tag -s ...).
    ("gpg", Sub::Any, "program"),
    ("gpg", Sub::Some, "defaultkeycommand"),
    // Editors, pagers, hooks.
    ("core", Sub::None, "editor"),
    ("sequence", Sub::None, "editor"),
    ("core", Sub::None, "pager"),
    ("pager", Sub::Any, "*"),
    ("core", Sub::None, "fsmonitor"),
    ("core", Sub::None, "hookspath"),
    ("hook", Sub::Any, "*"),
    // Moves the work tree outside the scope-checked directory.
    ("core", Sub::None, "worktree"),
    ("core", Sub::None, "alternaterefscommand"),
    // Diff / merge drivers and tools.
    ("diff", Sub::None, "external"),
    ("diff", Sub::Some, "command"),
    ("diff", Sub::Some, "textconv"),
    ("merge", Sub::Some, "driver"),
    ("difftool", Sub::Some, "cmd"),
    ("mergetool", Sub::Some, "cmd"),
    // Network helpers.
    ("credential", Sub::Any, "helper"),
    ("core", Sub::None, "sshcommand"),
    ("core", Sub::None, "gitproxy"),
    ("remote", Sub::Some, "uploadpack"),
    ("remote", Sub::Some, "receivepack"),
    ("remote", Sub::Some, "vcs"),
    // Includes may pull in any file, also from outside the repository.
    ("include", Sub::None, "path"),
    ("includeif", Sub::Some, "path"),
];

/// Scopes whose entries are trusted: the user's own configuration (and our `-c` pairs). Every
/// other scope (`local`, `worktree`, `submodule`, `unknown`, ...) is repository-controlled.
const TRUSTED_SCOPES: &[&str] = &["system", "global", "command"];

fn is_blocked_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    let Some((section, rest)) = key.split_once('.') else {
        return false;
    };
    let (sub, var) = match rest.rsplit_once('.') {
        Some((sub, var)) => (Some(sub), var),
        None => (None, rest),
    };
    BLOCKED_REPO_KEYS.iter().any(|(s, kind, v)| {
        *s == section
            && (*v == "*" || *v == var)
            && match kind {
                Sub::None => sub.is_none(),
                Sub::Some => sub.is_some(),
                Sub::Any => true,
            }
    })
}

/// One repository-level setting that made git run be refused. The value is never kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UntrustedConfig {
    pub key: String,
    /// `file:<path>` as printed by `git config --show-origin` (redacted).
    pub origin: String,
}

fn describe_untrusted(entries: &[UntrustedConfig]) -> String {
    entries
        .iter()
        .map(|e| format!("{} ({})", e.key, e.origin))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Parses `git config --list --show-origin --show-scope -z` (`scope NUL origin NUL key [LF value]
/// NUL`, repeated) and returns the blocked keys in untrusted scopes.
fn untrusted_entries(stdout: &[u8], redactor: &Redactor) -> Vec<UntrustedConfig> {
    let text = String::from_utf8_lossy(stdout);
    let fields: Vec<&str> = text.split('\0').collect();
    let mut out: Vec<UntrustedConfig> = Vec::new();
    for chunk in fields.chunks(3) {
        let [scope, origin, kv] = chunk else { continue };
        if TRUSTED_SCOPES.contains(scope) {
            continue;
        }
        let key = kv.split_once('\n').map_or(*kv, |(k, _)| k);
        if is_blocked_key(key) {
            let entry = UntrustedConfig {
                key: key.to_string(),
                origin: redactor.redact_text(origin).value,
            };
            if !out.contains(&entry) {
                out.push(entry);
            }
        }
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
    /// The repository's own config names a program git would run (or moves the work tree).
    /// Nothing was executed. The user has to remove the settings.
    #[error(
        "repository git config contains settings that can run programs or move the work tree: {}; \
         remove them or move them to your global git config (settings in the global config are \
         trusted). git-lfs: use `git lfs install` (global), not `git lfs install --local`",
        describe_untrusted(.0)
    )]
    UntrustedRepoConfig(Vec<UntrustedConfig>),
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
    /// `path_dirs` that contains `git.exe` (Windows) / `git` (Unix). Runs `git --version`
    /// (with a timeout), enforces [`MIN_GIT`] and creates `hooks_dir` (empty) under the app data
    /// dir.
    pub async fn discover(
        explicit: Option<&Path>,
        path_dirs: &[PathBuf],
        hooks_dir: PathBuf,
        redactor: Arc<Redactor>,
    ) -> Result<Self, GitError> {
        let exe = resolve_exe(explicit, path_dirs).ok_or(GitError::NotFound)?;
        let mut cmd = base_command(&exe);
        cmd.arg("--version");
        let out = spawn_capped(cmd, TIMEOUT_DEFAULT, MAX_STDOUT, MAX_STDERR).await?;
        if out.status != 0 {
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

    /// Runs `git <safe -c ...> -C <cwd> <args...>` after the config preflight. A non-zero exit
    /// is returned as `Ok(GitOutput)`; callers decide. `cwd` is a `ScopedPath`, so an unchecked
    /// path cannot be passed.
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
    /// The preflight uses the default caps and `min(timeout, TIMEOUT_DEFAULT)`.
    #[doc(hidden)]
    pub async fn run_with_limits(
        &self,
        cwd: &ScopedPath,
        args: &[&str],
        timeout: Duration,
        max_stdout: usize,
        max_stderr: usize,
    ) -> Result<GitOutput, GitError> {
        validate_args(args)?;
        self.preflight(cwd, timeout.min(TIMEOUT_DEFAULT)).await?;
        let captured = self
            .exec(cwd, args, timeout, max_stdout, max_stderr)
            .await?;
        Ok(GitOutput {
            status: captured.status,
            stdout: captured.stdout,
            stderr: sanitize_stderr(&self.redactor, &captured.stderr),
        })
    }

    /// Lists the repository-level config and refuses when it names a program to run.
    async fn preflight(&self, cwd: &ScopedPath, timeout: Duration) -> Result<(), GitError> {
        let captured = self
            .exec(
                cwd,
                &[
                    "config",
                    "--list",
                    "--includes",
                    "--show-origin",
                    "--show-scope",
                    "-z",
                ],
                timeout,
                MAX_STDOUT,
                MAX_STDERR,
            )
            .await?;
        if captured.status != 0 {
            return Err(GitError::Failed {
                status: captured.status,
                stderr: sanitize_stderr(&self.redactor, &captured.stderr),
            });
        }
        let hits = untrusted_entries(&captured.stdout, &self.redactor);
        if hits.is_empty() {
            Ok(())
        } else {
            Err(GitError::UntrustedRepoConfig(hits))
        }
    }

    /// The only place that starts a git command: safe config, `-C`, the arguments.
    async fn exec(
        &self,
        cwd: &ScopedPath,
        args: &[&str],
        timeout: Duration,
        max_stdout: usize,
        max_stderr: usize,
    ) -> Result<Captured, GitError> {
        let mut cmd = base_command(&self.exe);
        cmd.args(safe_config(&self.hooks_dir));
        cmd.arg("-C").arg(cwd.as_path());
        cmd.args(args);
        spawn_capped(cmd, timeout, max_stdout, max_stderr).await
    }
}

/// NUL bytes and global options other than [`SAFE_GLOBAL_FLAGS`] before the subcommand.
fn validate_args(args: &[&str]) -> Result<(), GitError> {
    if args.iter().any(|a| a.contains('\0')) {
        return Err(GitError::BadArgument);
    }
    for arg in args {
        if !arg.starts_with('-') {
            break; // the subcommand; later options belong to it
        }
        if !SAFE_GLOBAL_FLAGS.contains(arg) {
            return Err(GitError::BadArgument);
        }
    }
    Ok(())
}

struct Captured {
    status: i32,
    stdout: Vec<u8>,
    /// Raw; sanitize before it leaves this module.
    stderr: Vec<u8>,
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

/// `env_clear()` + allow-list; no stdin.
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
    // No editor can start (`commit` without -m, `rebase -i`); `false` fails at once.
    cmd.env("GIT_EDITOR", OsString::from("false"));
    cmd.env("GIT_SEQUENCE_EDITOR", OsString::from("false"));
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

/// Puts the command in a Job Object (Windows) / its own process group (Unix) so that the whole
/// tree can be killed. Same wrapper order as `agentdock-process`.
fn wrap(cmd: Command) -> CommandWrap {
    let mut wrap = CommandWrap::from(cmd);
    #[cfg(windows)]
    {
        use process_wrap::tokio::{CreationFlags, JobObject};
        use windows::Win32::System::Threading::CREATE_NO_WINDOW;
        wrap.wrap(CreationFlags(CREATE_NO_WINDOW));
        wrap.wrap(JobObject);
    }
    #[cfg(unix)]
    {
        use process_wrap::tokio::ProcessGroup;
        wrap.wrap(ProcessGroup::leader());
    }
    // Required with JobObject: without it process-wrap does not set KILL_ON_JOB_CLOSE.
    wrap.wrap(KillOnDrop);
    wrap
}

/// The native Tokio child under the Job / process-group wrapper. The wrappers' own `wait()` also
/// waits for the rest of the tree, which is not what "git exited" means here.
async fn wait_direct(child: &mut Box<dyn ChildWrapper>) -> std::io::Result<ExitStatus> {
    {
        let inner: &mut dyn Any = child.inner_mut();
        if let Some(native) = inner.downcast_mut::<tokio::process::Child>() {
            return native.wait().await;
        }
    }
    child.wait().await
}

/// Kills the whole tree, then reaps the direct child (bounded).
async fn kill_tree(child: &mut Box<dyn ChildWrapper>) {
    let _ = child.start_kill();
    let _ = tokio::time::timeout(REAP_GRACE, wait_direct(child)).await;
}

/// Runs the command with both pipes drained concurrently under caps and an overall timeout. On a
/// timeout or an exceeded cap the **whole process tree** is killed before returning.
async fn spawn_capped(
    cmd: Command,
    timeout: Duration,
    max_stdout: usize,
    max_stderr: usize,
) -> Result<Captured, GitError> {
    let mut child = wrap(cmd).spawn().map_err(|e| GitError::Io(e.kind()))?;
    let stdout = child
        .stdout()
        .take()
        .ok_or(GitError::Io(std::io::ErrorKind::Other))?;
    let stderr = child
        .stderr()
        .take()
        .ok_or(GitError::Io(std::io::ErrorKind::Other))?;

    let sleep = tokio::time::sleep(timeout);
    tokio::pin!(sleep);
    // `try_join!` stops at the first error: a cap being exceeded or an I/O failure.
    let io = async {
        tokio::try_join!(
            read_capped(stdout, max_stdout),
            read_capped(stderr, max_stderr)
        )
    };
    tokio::pin!(io);

    let (out, err) = tokio::select! {
        r = &mut io => match r {
            Ok(v) => v,
            Err(e) => {
                kill_tree(&mut child).await;
                return Err(e);
            }
        },
        _ = &mut sleep => {
            kill_tree(&mut child).await;
            return Err(GitError::Timeout(timeout));
        }
    };
    // Both pipes are at EOF; wait for the exit code.
    let status = tokio::select! {
        r = wait_direct(&mut child) => match r {
            Ok(s) => s,
            Err(e) => {
                kill_tree(&mut child).await;
                return Err(GitError::Io(e.kind()));
            }
        },
        _ = &mut sleep => {
            kill_tree(&mut child).await;
            return Err(GitError::Timeout(timeout));
        }
    };
    // Descendants that outlived git must not leak.
    let _ = child.start_kill();
    Ok(Captured {
        status: status.code().unwrap_or(-1),
        stdout: out,
        stderr: err,
    })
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
            "log.showSignature=false",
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

    #[test]
    fn blocked_keys_match_case_insensitively() {
        for key in [
            "filter.lfs.clean",
            "Filter.LFS.Smudge",
            "filter.x.process",
            "gpg.program",
            "gpg.ssh.program",
            "gpg.openpgp.program",
            "gpg.ssh.defaultKeyCommand",
            "core.editor",
            "core.Editor",
            "sequence.editor",
            "core.fsmonitor",
            "core.hooksPath",
            "hook.x.command",
            "hook.x.event",
            "core.worktree",
            "diff.external",
            "diff.word.textconv",
            "diff.x.command",
            "merge.x.driver",
            "core.pager",
            "pager.log",
            "credential.helper",
            "credential.https://h.example.helper",
            "core.sshCommand",
            "core.gitProxy",
            "remote.origin.uploadpack",
            "remote.origin.receivepack",
            "include.path",
            "includeIf.gitdir:/x/.path",
        ] {
            assert!(is_blocked_key(key), "{key}");
        }
    }

    #[test]
    fn harmless_keys_are_not_blocked() {
        for key in [
            "user.name",
            "core.autocrlf",
            "filter.lfs.required",
            "gpg.format",
            "commit.gpgsign",
            "remote.origin.url",
            "diff.algorithm",
            "merge.ff",
            "core.bare",
            "noperiod",
        ] {
            assert!(!is_blocked_key(key), "{key}");
        }
    }

    fn listing(entries: &[(&str, &str, &str)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (scope, origin, kv) in entries {
            for part in [scope, origin, kv] {
                out.extend_from_slice(part.as_bytes());
                out.push(0);
            }
        }
        out
    }

    #[test]
    fn only_repository_scopes_are_untrusted() {
        let r = Redactor::new(&[], &[]);
        let bytes = listing(&[
            (
                "system",
                "file:/etc/gitconfig",
                "filter.lfs.clean\ngit-lfs clean",
            ),
            (
                "global",
                "file:/home/u/.gitconfig",
                "filter.lfs.smudge\ngit-lfs smudge",
            ),
            ("command", "command line:", "core.hooksPath\n/x"),
            (
                "local",
                "file:/r/.git/config",
                "filter.x.clean\nprog --a\nb",
            ),
            (
                "worktree",
                "file:/r/.git/config.worktree",
                "core.editor\nvim",
            ),
            ("submodule", "file:/r/.gitmodules", "hook.y.command\nz"),
            ("local", "file:/r/.git/config", "user.name\nt"),
            ("local", "file:/r/.git/config", "core.bare"),
        ]);
        let hits = untrusted_entries(&bytes, &r);
        let keys: Vec<&str> = hits.iter().map(|h| h.key.as_str()).collect();
        assert_eq!(keys, ["filter.x.clean", "core.editor", "hook.y.command"]);
        // values never appear in the entries
        assert!(hits.iter().all(|h| !h.origin.contains("prog")));
    }

    #[test]
    fn global_flags_are_allow_listed() {
        for ok in [
            vec!["status"],
            vec!["--no-optional-locks", "status"],
            vec!["--no-pager", "--literal-pathspecs", "log"],
            vec!["log", "-c", "x"], // after the subcommand: the subcommand's own option
        ] {
            assert!(validate_args(&ok).is_ok(), "{ok:?}");
        }
        for bad in [
            vec!["-c", "core.fsmonitor=x", "status"],
            vec!["--config-env=a=B", "status"],
            vec!["--exec-path=/x", "status"],
            vec!["--git-dir=/x", "status"],
            vec!["--work-tree=/x", "status"],
            vec!["--namespace=x", "status"],
            vec!["--super-prefix=x", "status"],
            vec!["-C", "/x", "status"],
            vec!["--no-pager", "-c", "a=b", "status"],
            vec!["status", "a\0b"],
        ] {
            assert!(
                matches!(validate_args(&bad), Err(GitError::BadArgument)),
                "{bad:?}"
            );
        }
    }
}
