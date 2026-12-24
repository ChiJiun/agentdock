//! GitHub CLI wrapper (P7-3, issues #10 and #15). Every `gh` command AgentDock itself runs goes
//! through [`Gh`].
//!
//! # What is guaranteed
//!
//! * Only the user's own, already logged-in `gh` is used: [`Gh::discover`] resolves it once to an
//!   absolute path (a relative PATH entry is never used; on Windows only `gh.exe`, never a
//!   `.cmd` / `.bat` / `.ps1` shim). AgentDock never runs `gh auth`.
//! * The argument vector can only come from [`shapes::GhRequest`], a closed enum
//!   (ADR-0002 PRL-10). The repository is always explicit and always on `github.com`
//!   (`--hostname github.com` for `gh api`, `--repo github.com/<owner>/<name>` for `gh pr`), so
//!   `gh` never infers it from the cwd or from `GH_HOST` / `GH_REPO`.
//! * No shell. The child starts from an empty environment: [`agentdock_process::env::child_env`]
//!   (the P3-2 allowlist) plus [`GH_EXTRA_ENV`] from the given host environment, plus fixed
//!   values (`GH_PROMPT_DISABLED=1`, `GH_NO_UPDATE_NOTIFIER=1`, `NO_COLOR=1`, `GH_PAGER=` empty,
//!   `GIT_TERMINAL_PROMPT=0`). `GH_HOST`, `GH_REPO`, `GH_ENTERPRISE_TOKEN`,
//!   `GITHUB_ENTERPRISE_TOKEN` and every other variable are never passed.
//! * stdin is closed; stdout is capped at [`MAX_STDOUT`] (over the cap: the process tree is
//!   killed and the call is [`GhError::BadResponse`]); the whole call is bounded by
//!   [`GH_TIMEOUT`] (then the tree is killed: [`GhError::Timeout`]). The process tree runs in a
//!   Job Object (Windows, with `CREATE_NO_WINDOW`) or its own process group (Unix), like P5-1.
//! * **stderr never leaves this module**: it is drained (bounded) and only searched for the
//!   `no checks reported` marker of `gh pr checks` (ADR-0002 PRL-6). It is not logged, not put
//!   into an error and not returned, because it can hold tokens and local paths. Every error
//!   message is a fixed text.

use std::any::Any;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use agentdock_policy::path_scope::ScopedPath;
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

pub mod read;
pub mod shapes;

pub const GH_TIMEOUT: Duration = Duration::from_secs(60);
pub const MAX_STDOUT: usize = 8 * 1024 * 1024;
pub const MAX_PAGES: u32 = 5;

/// Passed to gh in addition to [`agentdock_process::env::ENV_ALLOWLIST`] (names compared ASCII
/// case-insensitively). `GH_HOST`, `GH_REPO`, `GH_ENTERPRISE_TOKEN` and
/// `GITHUB_ENTERPRISE_TOKEN` are never passed.
pub const GH_EXTRA_ENV: &[&str] = &[
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_CONFIG_DIR",
    "XDG_CONFIG_HOME",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NO_PROXY",
    "https_proxy",
    "http_proxy",
    "no_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

/// Never passed, whatever list a name might be on (second layer: none of them is on a list).
const BLOCKED_ENV: &[&str] = &[
    "GH_HOST",
    "GH_REPO",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
];

/// Always set, replacing any host value.
const FIXED_ENV: &[(&str, &str)] = &[
    ("GH_PROMPT_DISABLED", "1"),
    ("GH_NO_UPDATE_NOTIFIER", "1"),
    ("NO_COLOR", "1"),
    ("GH_PAGER", ""),
    ("GIT_TERMINAL_PROMPT", "0"),
];

/// stderr bytes kept for the marker search; the rest is drained and dropped.
const MAX_STDERR_KEPT: usize = 64 * 1024;
/// The only stderr content ever inspected (`gh pr checks` with no checks, PRL-6).
const NO_CHECKS_MARKER: &[u8] = b"no checks reported";
/// How long to wait for the killed direct child to be reaped.
const REAP_GRACE: Duration = Duration::from_secs(5);
const MAX_REMOTE_URL: usize = 600;
const MAX_SEGMENT: usize = 100;

/// A repository on `github.com`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubRepo {
    /// `^[A-Za-z0-9_.-]{1,100}$`, not `.` or `..`.
    pub owner: String,
    /// Same rule as `owner`.
    pub name: String,
}

/// An owner or repository name: `^[A-Za-z0-9_.-]{1,100}$`, not `.` or `..`.
fn valid_segment(s: &str) -> bool {
    (1..=MAX_SEGMENT).contains(&s.len())
        && s != "."
        && s != ".."
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

impl GitHubRepo {
    /// Parses `https://github.com/o/r`, `git@github.com:o/r` and `ssh://git@github.com/o/r`
    /// (each with or without one trailing `/` and one `.git`). Anything else, including other
    /// hosts, `http://`, user-info and ports, is `None`. The input is never echoed.
    pub fn from_remote_url(url: &str) -> Option<Self> {
        if url.len() > MAX_REMOTE_URL {
            return None;
        }
        let rest = [
            "https://github.com/",
            "git@github.com:",
            "ssh://git@github.com/",
        ]
        .iter()
        .find_map(|p| url.strip_prefix(p))?;
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        let rest = rest.strip_suffix(".git").unwrap_or(rest);
        let (owner, name) = rest.split_once('/')?;
        let repo = Self {
            owner: owner.to_string(),
            name: name.to_string(),
        };
        repo.is_valid().then_some(repo)
    }

    /// `owner/name`.
    pub fn slug(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }

    /// GitHub owner and repository names are case-insensitive.
    pub fn eq_ignore_case(&self, other: &Self) -> bool {
        self.owner.eq_ignore_ascii_case(&other.owner) && self.name.eq_ignore_ascii_case(&other.name)
    }

    /// The fields are public, so every use re-checks them.
    pub(crate) fn is_valid(&self) -> bool {
        valid_segment(&self.owner) && valid_segment(&self.name)
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum GhError {
    #[error("GitHub CLI (gh) not found")]
    NotFound,
    /// Never includes stderr.
    #[error(
        "GitHub CLI request failed (check `gh auth status`, network and repository permissions)"
    )]
    Failed,
    #[error("GitHub CLI timed out")]
    Timeout,
    #[error("GitHub CLI returned an unexpected response")]
    BadResponse,
    #[error("GitHub evidence is incomplete")]
    Incomplete,
    #[error("pull request head changed during the read")]
    HeadChanged,
    /// GitHub redirects the old name, so requests still work but answers name another repository.
    #[error(
        "the repository has another name on GitHub (renamed or transferred); update the remote URL"
    )]
    RepoMoved,
    #[error("invalid argument")]
    BadArgument,
}

/// The user's `gh`.
#[derive(Debug, Clone)]
pub struct Gh {
    exe: PathBuf,
    timeout: Duration,
    max_stdout: usize,
}

/// What one `gh` run produced. stderr itself is never kept.
pub(crate) struct RawOutput {
    pub(crate) status: i32,
    pub(crate) stdout: Vec<u8>,
    /// stderr contained [`NO_CHECKS_MARKER`].
    pub(crate) no_checks_marker: bool,
}

impl Gh {
    /// Resolves gh: `explicit` (from settings; must be absolute), else the first **absolute**
    /// directory of `path_dirs` that contains `gh.exe` (Windows) / `gh` (Unix). On Windows only
    /// a native `.exe` is accepted: a `.cmd` / `.bat` / `.ps1` shim would need `cmd.exe`
    /// (CONVENTIONS section 7). Does not run gh.
    pub async fn discover(explicit: Option<&Path>, path_dirs: &[PathBuf]) -> Result<Self, GhError> {
        let exe = select_exe(explicit, path_dirs, cfg!(windows), &|p: &Path| p.is_file())
            .ok_or(GhError::NotFound)?;
        Ok(Self {
            exe,
            timeout: GH_TIMEOUT,
            max_stdout: MAX_STDOUT,
        })
    }

    /// Other limits than [`GH_TIMEOUT`] / [`MAX_STDOUT`]. For tests only.
    #[doc(hidden)]
    pub fn with_limits(mut self, timeout: Duration, max_stdout: usize) -> Self {
        self.timeout = timeout;
        self.max_stdout = max_stdout;
        self
    }

    /// Runs one allowed request and returns its stdout. A non-zero exit is [`GhError::Failed`].
    /// `cwd` is any scoped directory (gh needs a cwd; it never reads the repository from it,
    /// because `--repo` / a fixed `repos/...` path is always given).
    pub async fn request(
        &self,
        cwd: &ScopedPath,
        req: &shapes::GhRequest,
        host_env: &[(String, String)],
    ) -> Result<Vec<u8>, GhError> {
        let out = self.run(cwd, req, host_env).await?;
        if out.status == 0 {
            Ok(out.stdout)
        } else {
            Err(GhError::Failed)
        }
    }

    /// Like [`Gh::request`], but the caller interprets the exit status (P9-4: exit code 4 is
    /// "authentication required"). stderr is still never returned.
    pub async fn request_with_status(
        &self,
        cwd: &ScopedPath,
        req: &shapes::GhRequest,
        host_env: &[(String, String)],
    ) -> Result<(i32, Vec<u8>), GhError> {
        let out = self.run(cwd, req, host_env).await?;
        Ok((out.status, out.stdout))
    }

    /// Runs one allowed request; the caller interprets the exit status (only `gh pr checks`
    /// needs that, PRL-6).
    pub(crate) async fn run(
        &self,
        cwd: &ScopedPath,
        req: &shapes::GhRequest,
        host_env: &[(String, String)],
    ) -> Result<RawOutput, GhError> {
        let argv = req.argv()?;
        let mut cmd = Command::new(&self.exe);
        cmd.args(&argv)
            .current_dir(cwd.as_path())
            .env_clear()
            .envs(gh_env(host_env))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        spawn_capped(cmd, self.timeout, self.max_stdout).await
    }
}

/// Which file [`Gh::discover`] uses. Pure apart from `is_file`, and the platform is a parameter,
/// so the Windows rules are tested on every OS.
fn select_exe(
    explicit: Option<&Path>,
    path_dirs: &[PathBuf],
    windows: bool,
    is_file: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    match explicit {
        Some(p) => {
            (p.is_absolute() && is_native_exe(p, windows) && is_file(p)).then(|| p.to_path_buf())
        }
        None => {
            let name = if windows { "gh.exe" } else { "gh" };
            path_dirs
                .iter()
                // Relative and empty entries would resolve against the current directory.
                .filter(|d| d.is_absolute())
                .map(|d| d.join(name))
                .find(|c| is_file(c))
        }
    }
}

/// On Windows only a native executable can be started without a shell.
fn is_native_exe(p: &Path, windows: bool) -> bool {
    !windows
        || p.extension()
            .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case("exe"))
}

/// Environment names are case-insensitive on Windows and exact elsewhere.
fn same_name(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// The child environment: P3-2 allowlist + [`GH_EXTRA_ENV`] (from `host`) + [`FIXED_ENV`].
fn gh_env(host: &[(String, String)]) -> Vec<(String, String)> {
    // `child_env` fails only on invalid auth / extra names, and none are given here.
    let mut env = agentdock_process::env::child_env(host, &[], &[]).unwrap_or_default();
    for (name, value) in host {
        let blocked = BLOCKED_ENV.iter().any(|b| b.eq_ignore_ascii_case(name));
        let wanted = GH_EXTRA_ENV.iter().any(|a| a.eq_ignore_ascii_case(name));
        if wanted && !blocked && !env.iter().any(|(n, _)| same_name(n, name)) {
            env.push((name.clone(), value.clone()));
        }
    }
    env.retain(|(n, _)| {
        !BLOCKED_ENV.iter().any(|b| b.eq_ignore_ascii_case(n))
            && !FIXED_ENV.iter().any(|(f, _)| f.eq_ignore_ascii_case(n))
    });
    for (name, value) in FIXED_ENV {
        env.push(((*name).to_string(), (*value).to_string()));
    }
    env
}

/// Puts the command in a Job Object (Windows) / its own process group (Unix) so that the whole
/// tree can be killed. Same wrapper order as `agentdock-process` and P5-1.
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

/// The native Tokio child under the Job / process-group wrapper (its own `wait()` also waits
/// for the rest of the tree).
async fn wait_direct(child: &mut Box<dyn ChildWrapper>) -> std::io::Result<ExitStatus> {
    {
        let inner: &mut dyn Any = child.inner_mut();
        if let Some(native) = inner.downcast_mut::<tokio::process::Child>() {
            return native.wait().await;
        }
    }
    child.wait().await
}

/// Kills the whole process tree when dropped (caller cancelled, runtime shutdown).
struct TreeGuard(Box<dyn ChildWrapper>);

impl Drop for TreeGuard {
    fn drop(&mut self) {
        let _ = self.0.start_kill();
    }
}

/// Kills the whole tree, then reaps the direct child (bounded).
async fn kill_tree(child: &mut Box<dyn ChildWrapper>) {
    let _ = child.start_kill();
    let _ = tokio::time::timeout(REAP_GRACE, wait_direct(child)).await;
}

/// Runs the command with both pipes drained concurrently and an overall timeout. On a timeout
/// or an exceeded stdout cap the whole process tree is killed before returning.
async fn spawn_capped(
    cmd: Command,
    timeout: Duration,
    max_stdout: usize,
) -> Result<RawOutput, GhError> {
    let child = wrap(cmd).spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => GhError::NotFound,
        _ => GhError::Failed,
    })?;
    let mut guard = TreeGuard(child);
    let child = &mut guard.0;
    let (Some(stdout), Some(stderr)) = (child.stdout().take(), child.stderr().take()) else {
        kill_tree(child).await;
        return Err(GhError::Failed);
    };

    let sleep = tokio::time::sleep(timeout);
    tokio::pin!(sleep);
    let io = async {
        tokio::try_join!(
            read_capped(stdout, max_stdout),
            drain_stderr(stderr, MAX_STDERR_KEPT)
        )
    };
    tokio::pin!(io);
    let (out, err) = tokio::select! {
        r = &mut io => match r {
            Ok(v) => v,
            Err(e) => {
                kill_tree(child).await;
                return Err(e);
            }
        },
        _ = &mut sleep => {
            kill_tree(child).await;
            return Err(GhError::Timeout);
        }
    };
    let status = tokio::select! {
        r = wait_direct(child) => match r {
            Ok(s) => s,
            Err(_) => {
                kill_tree(child).await;
                return Err(GhError::Failed);
            }
        },
        _ = &mut sleep => {
            kill_tree(child).await;
            return Err(GhError::Timeout);
        }
    };
    // Descendants that outlived gh must not leak.
    let _ = child.start_kill();
    let no_checks_marker = err
        .windows(NO_CHECKS_MARKER.len())
        .any(|w| w == NO_CHECKS_MARKER);
    Ok(RawOutput {
        status: status.code().unwrap_or(-1),
        stdout: out,
        no_checks_marker,
    })
}

/// stdout over `max` bytes is [`GhError::BadResponse`].
async fn read_capped<R: AsyncRead + Unpin>(mut reader: R, max: usize) -> Result<Vec<u8>, GhError> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = reader.read(&mut chunk).await.map_err(|_| GhError::Failed)?;
        if n == 0 {
            return Ok(buf);
        }
        if buf.len() + n > max {
            return Err(GhError::BadResponse);
        }
        buf.extend_from_slice(chunk.get(..n).unwrap_or_default());
    }
}

/// Reads stderr to EOF, keeping at most `keep` bytes (only for the marker search).
async fn drain_stderr<R: AsyncRead + Unpin>(
    mut reader: R,
    keep: usize,
) -> Result<Vec<u8>, GhError> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = reader.read(&mut chunk).await.map_err(|_| GhError::Failed)?;
        if n == 0 {
            return Ok(buf);
        }
        let room = keep.saturating_sub(buf.len()).min(n);
        buf.extend_from_slice(chunk.get(..room).unwrap_or_default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `select_exe` with an injected file system: only `files` exist.
    fn select(
        explicit: Option<&Path>,
        dirs: &[PathBuf],
        windows: bool,
        files: &[PathBuf],
    ) -> Option<PathBuf> {
        select_exe(explicit, dirs, windows, &|p: &Path| {
            files.iter().any(|f| f == p)
        })
    }

    #[test]
    fn exe_selection_rules() {
        let base = std::env::temp_dir().join("agent dock 測試 select");
        let (abs_a, abs_b) = (base.join("a"), base.join("b"));
        let rel = PathBuf::from("rel dir");
        for (windows, name) in [(true, "gh.exe"), (false, "gh")] {
            let files = vec![rel.join(name), abs_b.join(name), abs_a.join("gh.cmd")];
            // Relative and empty PATH entries are skipped even when they hold gh.
            assert_eq!(
                select(
                    None,
                    &[rel.clone(), PathBuf::new(), abs_a.clone(), abs_b.clone()],
                    windows,
                    &files
                ),
                Some(abs_b.join(name)),
                "windows={windows}"
            );
            assert_eq!(
                select(None, std::slice::from_ref(&rel), windows, &files),
                None
            );
            // An explicit path must be absolute and exist; no PATH fallback.
            assert_eq!(
                select(
                    Some(&rel.join(name)),
                    std::slice::from_ref(&abs_b),
                    windows,
                    &files
                ),
                None
            );
            assert_eq!(
                select(
                    Some(&abs_a.join(name)),
                    std::slice::from_ref(&abs_b),
                    windows,
                    &files
                ),
                None
            );
            assert_eq!(
                select(Some(&abs_b.join(name)), &[], windows, &files),
                Some(abs_b.join(name))
            );
        }
        // Windows: only `gh.exe` on PATH, and an explicit shim is refused (any case).
        let shims: Vec<PathBuf> = ["gh.cmd", "gh.bat", "gh.ps1", "gh.CMD", "gh"]
            .iter()
            .map(|n| abs_a.join(n))
            .collect();
        assert_eq!(
            select(None, std::slice::from_ref(&abs_a), true, &shims),
            None
        );
        for shim in &shims {
            assert_eq!(select(Some(shim), &[], true, &shims), None, "{shim:?}");
        }
        assert_eq!(
            select(
                Some(&abs_a.join("gh.EXE")),
                &[],
                true,
                &[abs_a.join("gh.EXE")]
            ),
            Some(abs_a.join("gh.EXE"))
        );
        // Elsewhere an explicit file is taken as it is.
        assert_eq!(
            select(Some(&abs_a.join("gh.cmd")), &[], false, &shims),
            Some(abs_a.join("gh.cmd"))
        );
    }

    fn parse(url: &str) -> Option<(String, String)> {
        GitHubRepo::from_remote_url(url).map(|r| (r.owner, r.name))
    }

    #[test]
    fn remote_url_formats() {
        let want = Some(("acme".to_string(), "widget.rs".to_string()));
        for url in [
            "https://github.com/acme/widget.rs",
            "https://github.com/acme/widget.rs.git",
            "https://github.com/acme/widget.rs/",
            "https://github.com/acme/widget.rs.git/",
            "git@github.com:acme/widget.rs",
            "git@github.com:acme/widget.rs.git",
            "ssh://git@github.com/acme/widget.rs",
            "ssh://git@github.com/acme/widget.rs.git",
            "ssh://git@github.com/acme/widget.rs/",
        ] {
            assert_eq!(parse(url), want, "{url}");
        }
        let token = format!("ghp_{}", "0".repeat(36));
        for url in [
            "https://gitlab.com/o/r".to_string(),
            "http://github.com/o/r".to_string(),
            "https://github.com/o".to_string(),
            "https://github.com/o/r/x".to_string(),
            "https://github.com/../r".to_string(),
            "https://github.com/o/..".to_string(),
            "https://github.com/./r".to_string(),
            format!("https://user:{token}@github.com/o/r"),
            "https://github.com.evil.example/o/r".to_string(),
            "https://github.com//r".to_string(),
            "https://github.com/o/r?x=1".to_string(),
            "https://github.com/o/.git".to_string(),
            "git@github.com:o/r/x".to_string(),
            "ssh://git@github.com:22/o/r".to_string(),
            "file:///github.com/o/r".to_string(),
            "".to_string(),
            format!("https://github.com/o/{}", "r".repeat(101)),
            format!("https://github.com/{}/r", "o".repeat(101)),
        ] {
            assert_eq!(parse(&url), None, "{url}");
        }
        // The 600-character cap is checked before anything else.
        let long = format!("https://github.com/o/{}", "r".repeat(601 - 21));
        assert_eq!(long.len(), 601);
        assert_eq!(parse(&long), None);
        // One `.git` and one trailing `/` are stripped, no more.
        assert_eq!(
            parse("https://github.com/o/r.git.git"),
            Some(("o".to_string(), "r.git".to_string()))
        );
        let repo = GitHubRepo::from_remote_url("git@github.com:Acme/Widget.git").unwrap();
        assert_eq!(repo.slug(), "Acme/Widget");
        assert!(repo.eq_ignore_case(&GitHubRepo {
            owner: "acme".into(),
            name: "widget".into()
        }));
        assert!(!repo.eq_ignore_case(&GitHubRepo {
            owner: "acme".into(),
            name: "widget2".into()
        }));
    }
}
