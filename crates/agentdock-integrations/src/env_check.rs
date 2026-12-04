//! Read-only environment check (P5-4, issues #6 and #10): Git for Windows, Git Bash, PowerShell,
//! `node`, WSL and the checks that do not run on this platform.
//!
//! Nothing here installs, repairs or configures anything: no PATH edit, no agent setting, no
//! file written. The only programs ever started are `git --version` and `node --version`, by
//! absolute path, through P3-2 (`agentdock-process`: empty environment plus allowlist,
//! `CREATE_NO_WINDOW`, Job Object), with a 5 s timeout each. Shells, PowerShell and WSL are only
//! looked up as files.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use agentdock_process::{AgentCommand, AgentProcess, ShutdownTimeouts};
use tokio::io::AsyncReadExt;

use crate::checks::config::{CheckDef, CheckPlatform};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Probe {
    Git,
    GitBash,
    ClaudeGitBashPath,
    Pwsh,
    WindowsPowershell,
    Node,
    Wsl,
} // IPC-only: src-tauri/tests/fixtures/ipc/env_report.json `probes`

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeStatus {
    Found,
    Missing,
    Unusable,
} // IPC-only: env_report.json `statuses`

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Blocking,
    Advisory,
    Info,
} // IPC-only: env_report.json `severities`

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ProbeResult {
    pub probe: Probe,
    pub status: ProbeStatus,
    pub severity: Severity,
    /// Shown to the user; the home directory is replaced by `~`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Parsed, e.g. "2.45.0".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// "git_for_windows" when the git version string says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distribution: Option<String>,
    /// One of [`REASONS`] (fixed English key, localized in the UI).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    /// Adapter ids, or "agentdock".
    pub used_by: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct EnvReport {
    /// `std::env::consts::OS`, shown as text (not a closed value set).
    pub os: &'static str,
    pub probes: Vec<ProbeResult>,
    /// Names of the configured checks whose `platforms` excludes this OS: not run here.
    pub platform_skipped_checks: Vec<String>,
    /// AgentDock's own settings files (`adapters.json`, `checks.json`) that exist but could not
    /// be read; the report then treats them as empty. Filled by the caller, empty from [`run`].
    pub unreadable_files: Vec<String>,
}

/// Not in any place the probe looks.
pub const NOT_FOUND: &str = "not_found";
/// `git_bash`: no git was found, so there is no Git installation to look in.
pub const GIT_NOT_FOUND: &str = "git_not_found";
/// `git_bash`: `git.exe` is not in a `cmd` or `bin` directory, so its installation root is unknown.
pub const GIT_ROOT_UNKNOWN: &str = "git_root_unknown";
/// `claude_git_bash_path`: the file named by the variable does not exist.
pub const PATH_NOT_FOUND: &str = "path_not_found";
/// `claude_git_bash_path`: not an absolute path to a file named `bash.exe`.
pub const NOT_BASH_EXE: &str = "not_bash_exe";
/// `--version` could not be run or its output could not be read.
pub const VERSION_UNREADABLE: &str = "version_unreadable";
/// git older than [`crate::git::MIN_GIT`].
pub const VERSION_TOO_OLD: &str = "version_too_old";

/// Every `reason` key `run` can produce (IPC-only: env_report.json `reasons`); `run` takes
/// reasons only from here.
pub const REASONS: &[&str] = &[
    NOT_FOUND,
    GIT_NOT_FOUND,
    GIT_ROOT_UNKNOWN,
    PATH_NOT_FOUND,
    NOT_BASH_EXE,
    VERSION_UNREADABLE,
    VERSION_TOO_OLD,
];

/// Only what the probes need, so `agentdock-integrations` does not depend on `agentdock-acp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterUse {
    pub id: String,
    pub node_script: bool,
    pub launch_path: String,
}

pub struct EnvInputs<'a> {
    /// From PATH; relative and empty entries are skipped.
    pub path_dirs: Vec<PathBuf>,
    /// Injected for tests (SystemRoot, ProgramFiles, CLAUDE_CODE_GIT_BASH_PATH, USERPROFILE,
    /// HOME). `Sync` so the future of [`run`] is `Send` (Tauri async command).
    pub env: &'a (dyn Fn(&str) -> Option<OsString> + Sync),
    pub git_setting: Option<PathBuf>,
    /// Filled by the Tauri command from the adapter file.
    pub adapters: &'a [AdapterUse],
    pub checks: &'a [CheckDef],
}

/// Read-only. Runs at most `git --version` and `node --version` (absolute path, empty
/// environment plus allowlist, `CREATE_NO_WINDOW`, 5 s timeout each, via P3-2). Never runs
/// bash, pwsh, powershell or wsl.
pub async fn run(inputs: EnvInputs<'_>) -> EnvReport {
    let env = inputs.env;
    let home = env(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    let show = |p: &Path| display_path(p, home.as_deref());
    let dirs: Vec<&Path> = inputs
        .path_dirs
        .iter()
        // Relative and empty entries would resolve against the current directory (P5-1).
        .filter(|d| d.is_absolute())
        .map(PathBuf::as_path)
        .collect();
    let claude_users: Vec<String> = inputs
        .adapters
        .iter()
        .filter(|a| {
            a.id.to_ascii_lowercase().contains("claude")
                || a.launch_path.to_ascii_lowercase().contains("claude")
        })
        .map(|a| a.id.clone())
        .collect();
    let mut probes = Vec::new();

    // git: the P5-1 `Git::discover` rules (setting, else absolute PATH entries) and `MIN_GIT`.
    let git_exe = match &inputs.git_setting {
        Some(p) => (p.is_absolute() && p.is_file()).then(|| p.clone()),
        None => find_in(&dirs, &exe_name("git")),
    };
    let mut git = result(Probe::Git, Severity::Blocking, vec!["agentdock".into()]);
    if let Some(exe) = &git_exe {
        git.path = Some(show(exe));
        let text = version_output(exe).await;
        match text.as_deref().and_then(crate::git::parse_version) {
            None => unusable(&mut git, VERSION_UNREADABLE),
            Some((major, minor, patch)) => {
                git.version = Some(format!("{major}.{minor}.{patch}"));
                if text.is_some_and(|t| t.contains(".windows.")) {
                    git.distribution = Some("git_for_windows".into());
                }
                if (major, minor) < crate::git::MIN_GIT {
                    unusable(&mut git, VERSION_TOO_OLD);
                } else {
                    git.status = ProbeStatus::Found;
                    git.reason = None;
                }
            }
        }
    }
    probes.push(git);

    if cfg!(windows) {
        // Git Bash: `<git root>\bin\bash.exe`, `<git root>` = parent of the `cmd`/`bin` dir.
        let mut bash = result(Probe::GitBash, Severity::Advisory, claude_users.clone());
        match git_exe.as_deref().map(git_root) {
            None => bash.reason = Some(GIT_NOT_FOUND),
            Some(None) => bash.reason = Some(GIT_ROOT_UNKNOWN),
            Some(Some(root)) => {
                let candidate = root.join("bin").join("bash.exe");
                if candidate.is_file() {
                    found(&mut bash, show(&candidate));
                }
            }
        }
        probes.push(bash);

        if let Some(value) = env("CLAUDE_CODE_GIT_BASH_PATH") {
            let mut r = result(Probe::ClaudeGitBashPath, Severity::Advisory, claude_users);
            let p = PathBuf::from(value);
            let named_bash = p
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("bash.exe"));
            if p.is_absolute() {
                r.path = Some(show(&p));
            }
            if !p.is_absolute() || !named_bash || (p.exists() && !p.is_file()) {
                unusable(&mut r, NOT_BASH_EXE);
            } else if !p.exists() {
                unusable(&mut r, PATH_NOT_FOUND);
            } else {
                r.status = ProbeStatus::Found;
                r.reason = None;
            }
            probes.push(r);
        }

        let mut pwsh = result(Probe::Pwsh, Severity::Info, vec![]);
        let default_pwsh = env("ProgramFiles")
            .map(|d| Path::new(&d).join("PowerShell").join("7").join("pwsh.exe"))
            .filter(|p| p.is_absolute() && p.is_file());
        if let Some(p) = find_in(&dirs, "pwsh.exe").or(default_pwsh) {
            found(&mut pwsh, show(&p));
        }
        probes.push(pwsh);

        let system32 = env("SystemRoot")
            .map(|d| Path::new(&d).join("System32"))
            .filter(|d| d.is_absolute());
        for (probe, rel) in [
            (
                Probe::WindowsPowershell,
                "WindowsPowerShell\\v1.0\\powershell.exe",
            ),
            (Probe::Wsl, "wsl.exe"),
        ] {
            let mut r = result(probe, Severity::Info, vec![]);
            let candidate = system32.as_ref().map(|d| d.join(rel));
            if let Some(p) = candidate.filter(|p| p.is_file()) {
                found(&mut r, show(&p));
            }
            probes.push(r);
        }
    } else {
        // Linux / macOS: only `bash` from absolute PATH entries, reported as `git_bash`.
        let mut bash = result(Probe::GitBash, Severity::Info, vec![]);
        if let Some(p) = find_in(&dirs, "bash") {
            found(&mut bash, show(&p));
        }
        probes.push(bash);
    }

    // node: blocking only when an adapter launches a node script (P3-6 `Launch::NodeScript`).
    let node_users: Vec<String> = inputs
        .adapters
        .iter()
        .filter(|a| a.node_script)
        .map(|a| a.id.clone())
        .collect();
    let severity = if node_users.is_empty() {
        Severity::Info
    } else {
        Severity::Blocking
    };
    let mut node = result(Probe::Node, severity, node_users);
    if let Some(exe) = find_in(&dirs, &exe_name("node")) {
        node.path = Some(show(&exe));
        let text = version_output(&exe).await;
        match text.as_deref().and_then(parse_node_version) {
            Some(v) => {
                node.version = Some(v);
                node.status = ProbeStatus::Found;
                node.reason = None;
            }
            None => unusable(&mut node, VERSION_UNREADABLE),
        }
    }
    probes.push(node);

    let here = CheckPlatform::current();
    let platform_skipped_checks = inputs
        .checks
        .iter()
        .filter(|c| c.platforms.as_ref().is_some_and(|p| !p.contains(&here)))
        .map(|c| c.name.clone())
        .collect();

    EnvReport {
        os: std::env::consts::OS,
        probes,
        platform_skipped_checks,
        unreadable_files: vec![],
    }
}

const VERSION_TIMEOUT: Duration = Duration::from_secs(5);
/// More than any `--version` line; the rest is not read.
const VERSION_OUTPUT_LIMIT: u64 = 4096;
/// The probe is killed at once after it exited or timed out (stdin is already closed).
const KILL_NOW: ShutdownTimeouts = ShutdownTimeouts {
    stdin_grace: Duration::ZERO,
    term_grace: Duration::from_secs(2),
};

/// A missing result; the probe code upgrades it.
fn result(probe: Probe, severity: Severity, used_by: Vec<String>) -> ProbeResult {
    ProbeResult {
        probe,
        status: ProbeStatus::Missing,
        severity,
        path: None,
        version: None,
        distribution: None,
        reason: Some(NOT_FOUND),
        used_by,
    }
}

fn found(r: &mut ProbeResult, path: String) {
    r.status = ProbeStatus::Found;
    r.path = Some(path);
    r.reason = None;
}

fn unusable(r: &mut ProbeResult, reason: &'static str) {
    r.status = ProbeStatus::Unusable;
    r.reason = Some(reason);
}

fn exe_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

/// The first `dirs` entry (already absolute) that holds the file `name`.
fn find_in(dirs: &[&Path], name: &str) -> Option<PathBuf> {
    dirs.iter().map(|d| d.join(name)).find(|c| c.is_file())
}

/// The parent of the `cmd` or `bin` directory that holds `git.exe` (ASCII case-insensitive).
/// Git for Windows also ships `<Git>\mingw64\bin\git.exe` (`mingw32`, `clangarm64` on other
/// architectures); its root is then one level higher.
fn git_root(git_exe: &Path) -> Option<&Path> {
    let dir = git_exe.parent()?;
    let name = dir.file_name()?;
    if !(name.eq_ignore_ascii_case("cmd") || name.eq_ignore_ascii_case("bin")) {
        return None;
    }
    let root = dir.parent()?;
    let is_mingw = name.eq_ignore_ascii_case("bin")
        && root.file_name().is_some_and(|n| {
            ["mingw64", "mingw32", "clangarm64"]
                .iter()
                .any(|m| n.eq_ignore_ascii_case(m))
        });
    if is_mingw {
        root.parent()
    } else {
        Some(root)
    }
}

/// "v22.11.0" -> "22.11.0"; anything else is unreadable.
fn parse_node_version(text: &str) -> Option<String> {
    let v = text.trim().strip_prefix('v')?;
    let ok = v.split('.').count() == 3
        && v.split('.')
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    ok.then(|| v.to_string())
}

/// `path` with the home directory replaced by `~` (ASCII case-insensitive on Windows).
fn display_path(path: &Path, home: Option<&Path>) -> String {
    let text = path.to_string_lossy().into_owned();
    let Some(home) = home.map(|h| h.to_string_lossy().into_owned()) else {
        return text;
    };
    let home = home.trim_end_matches(['/', '\\']);
    let Some((head, rest)) = text
        .split_at_checked(home.len())
        .filter(|_| !home.is_empty())
    else {
        return text;
    };
    let same = if cfg!(windows) {
        head.eq_ignore_ascii_case(home)
    } else {
        head == home
    };
    if same && (rest.is_empty() || rest.starts_with(['/', '\\'])) {
        format!("~{rest}")
    } else {
        text
    }
}

/// Runs `<exe> --version` under P3-2 supervision and returns its stdout (lossy UTF-8), or
/// `None` when it could not be started, failed, timed out or printed too much.
async fn version_output(exe: &Path) -> Option<String> {
    let cmd = AgentCommand {
        program: exe.to_path_buf(),
        args: vec!["--version".into()],
        cwd: exe.parent()?.to_path_buf(),
        auth_env_names: vec![],
        extra_env: vec![],
    };
    let mut proc = AgentProcess::spawn(&cmd).ok()?;
    let Some((stdin, stdout)) = proc.take_stdio() else {
        proc.shutdown(KILL_NOW).await;
        return None;
    };
    drop(stdin);
    let read = async {
        let mut buf = Vec::new();
        let mut limited = stdout.take(VERSION_OUTPUT_LIMIT + 1);
        limited.read_to_end(&mut buf).await.ok()?;
        if buf.len() as u64 > VERSION_OUTPUT_LIMIT {
            // Too much output: do not wait for a program that may still be writing.
            return None;
        }
        let code = proc.wait().await.ok()?;
        (code == Some(0)).then_some(buf)
    };
    let out = tokio::time::timeout(VERSION_TIMEOUT, read)
        .await
        .ok()
        .flatten();
    // Always: the whole process tree is killed, also after a normal exit.
    proc.shutdown(KILL_NOW).await;
    out.map(|b| String::from_utf8_lossy(&b).into_owned())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn home_replaced_by_tilde() {
        let (home, inside, other) = if cfg!(windows) {
            (
                "C:\\Users\\Me",
                "C:\\users\\me\\Git\\bin\\bash.exe",
                "C:\\Users\\Mel\\x",
            )
        } else {
            ("/home/me", "/home/me/bin/git", "/home/mel/x")
        };
        let shown = display_path(Path::new(inside), Some(Path::new(home)));
        assert!(shown.starts_with('~'), "{shown}");
        assert!(shown.ends_with(if cfg!(windows) { "bash.exe" } else { "git" }));
        assert_eq!(display_path(Path::new(other), Some(Path::new(home))), other);
        assert_eq!(display_path(Path::new(other), None), other);
    }

    #[test]
    fn node_version_parsed_strictly() {
        assert_eq!(parse_node_version("v22.11.0\n").as_deref(), Some("22.11.0"));
        assert_eq!(parse_node_version("22.11.0"), None);
        assert_eq!(parse_node_version("v22.x.0"), None);
    }

    #[test]
    fn git_root_needs_cmd_or_bin() {
        let base = if cfg!(windows) { "C:\\Git" } else { "/opt/Git" };
        let p = Path::new(base);
        assert_eq!(git_root(&p.join("CMD").join("git.exe")), Some(p));
        assert_eq!(git_root(&p.join("bin").join("git.exe")), Some(p));
        assert_eq!(git_root(&p.join("mingw64").join("git.exe")), None);
        let mingw = p.join("mingw64").join("bin").join("git.exe");
        assert_eq!(git_root(&mingw), Some(p));
        assert_eq!(
            git_root(&p.join("other").join("bin").join("git.exe")),
            Some(p.join("other").as_path())
        );
    }
}
