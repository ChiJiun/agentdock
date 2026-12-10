//! P5-4 §6 environment-check tests. Fake programs are installs of the `agentdock-test-check`
//! helper with a `<name>.out` file next to them: when run they print that file and leave
//! `<name>.ran`, so a test can tell whether a program was started. Every test holds one lock
//! (they change the current directory and HOME-like variables). Fakes are installed with
//! `exe::install_exe` (a hard link on Unix: a copy could not be started while another
//! thread's child still holds it open for writing, ETXTBSY).

// The lock must cover the whole test body; each test has its own single-threaded runtime.
#![allow(clippy::await_holding_lock)]

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[path = "support/exe.rs"]
mod exe;

use agentdock_integrations::checks::{CheckDef, CheckPlatform};
use agentdock_integrations::env_check::{
    run, AdapterUse, EnvInputs, EnvReport, Probe, ProbeResult, ProbeStatus, Severity,
};

const HELPER: &str = env!("CARGO_BIN_EXE_agentdock-test-check");
static LOCK: Mutex<()> = Mutex::new(());

struct Sandbox {
    tmp: tempfile::TempDir,
    env: HashMap<String, OsString>,
}

impl Sandbox {
    /// Points HOME-like variables at the sandbox (nothing a probe runs may read user config).
    fn new() -> Self {
        let tmp = tempfile::Builder::new()
            .prefix("agent dock 測試-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        for key in ["HOME", "USERPROFILE", "XDG_CONFIG_HOME", "GNUPGHOME"] {
            std::env::set_var(key, &home);
        }
        std::env::set_var("GIT_CONFIG_GLOBAL", home.join(".gitconfig"));
        // The injected environment names the home folder only in the variable this platform
        // uses (USERPROFILE on Windows, HOME elsewhere); the other one points somewhere else, so
        // reading the wrong variable shows up as a path without `~`.
        let elsewhere = tmp.path().join("not home");
        let (own, other) = if cfg!(windows) {
            ("USERPROFILE", "HOME")
        } else {
            ("HOME", "USERPROFILE")
        };
        let mut env = HashMap::new();
        env.insert(own.to_string(), home.into_os_string());
        env.insert(other.to_string(), elsewhere.into_os_string());
        Self { tmp, env }
    }

    fn home(&self) -> PathBuf {
        self.root().join("home")
    }

    /// Like [`Sandbox::fake`], plus a sibling file `<name>.<ext>` holding `content`.
    fn fake_with(&self, rel: &str, out: &str, ext: &str, content: &str) -> PathBuf {
        let path = self.fake(rel, out);
        std::fs::write(sidecar(&path, ext), content).unwrap();
        path
    }

    fn root(&self) -> &Path {
        self.tmp.path()
    }

    /// A fake program at `<root>/<rel>` that prints `out` when run.
    fn fake(&self, rel: &str, out: &str) -> PathBuf {
        let path = self.root().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        exe::install_exe(Path::new(HELPER), &path);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let (installed, built) = (
                std::fs::metadata(&path).unwrap(),
                std::fs::metadata(HELPER).unwrap(),
            );
            assert_eq!(
                (installed.dev(), installed.ino()),
                (built.dev(), built.ino()),
                "a hard link of the helper"
            );
        }
        std::fs::write(sidecar(&path, "out"), out).unwrap();
        path
    }

    async fn run(
        &self,
        path_dirs: Vec<PathBuf>,
        adapters: &[AdapterUse],
        checks: &[CheckDef],
    ) -> EnvReport {
        let env = |k: &str| self.env.get(k).cloned();
        run(EnvInputs {
            path_dirs,
            env: &env,
            git_setting: None,
            adapters,
            checks,
        })
        .await
    }
}

fn sidecar(path: &Path, ext: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".");
    s.push(ext);
    PathBuf::from(s)
}

fn ran(path: &Path) -> bool {
    sidecar(path, "ran").exists()
}

fn exe(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

fn probe(report: &EnvReport, p: Probe) -> Option<&ProbeResult> {
    report.probes.iter().find(|r| r.probe == p)
}

fn check(name: &str, platforms: Option<Vec<CheckPlatform>>) -> CheckDef {
    CheckDef {
        name: name.to_string(),
        program: PathBuf::from(if cfg!(windows) {
            "C:\\tools\\cargo.exe"
        } else {
            "/usr/bin/cargo"
        }),
        args: vec![],
        cwd: None,
        timeout_secs: None,
        extra_env: vec![],
        platforms,
    }
}

#[cfg(windows)]
#[tokio::test]
async fn git_for_windows_detected() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let sb = Sandbox::new();
    let git = sb.fake("Git\\cmd\\git.exe", "git version 2.45.0.windows.1\n");
    let report = sb.run(vec![git.parent().unwrap().into()], &[], &[]).await;
    let r = probe(&report, Probe::Git).unwrap();
    assert_eq!(r.status, ProbeStatus::Found, "{r:?}");
    assert_eq!(r.severity, Severity::Blocking);
    assert_eq!(r.version.as_deref(), Some("2.45.0"));
    assert_eq!(r.distribution.as_deref(), Some("git_for_windows"));
    assert_eq!(r.used_by, vec!["agentdock".to_string()]);
    assert!(ran(&git));
}

#[cfg(windows)]
#[tokio::test]
async fn git_bash_from_git_root() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let sb = Sandbox::new();
    let git = sb.fake("Git\\cmd\\git.exe", "git version 2.45.0.windows.1\n");
    let bash = sb.fake("Git\\bin\\bash.exe", "bash\n");
    let claude = AdapterUse {
        id: "claude".into(),
        node_script: false,
        launch_path: "C:\\agents\\claude-agent-acp.exe".into(),
    };
    let report = sb
        .run(vec![git.parent().unwrap().into()], &[claude], &[])
        .await;
    let r = probe(&report, Probe::GitBash).unwrap();
    assert_eq!(r.status, ProbeStatus::Found, "{r:?}");
    assert_eq!(r.severity, Severity::Advisory);
    assert_eq!(r.used_by, vec!["claude".to_string()]);
    let shown = r.path.as_deref().unwrap();
    let expected = sb.root().join("Git").join("bin").join("bash.exe");
    assert_eq!(Path::new(shown), expected.as_path());
    assert!(!ran(&bash), "bash must never be run");
}

#[cfg(windows)]
#[tokio::test]
async fn git_bash_missing_is_advisory() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let sb = Sandbox::new();
    let git = sb.fake("Git\\cmd\\git.exe", "git version 2.45.0.windows.1\n");
    let report = sb.run(vec![git.parent().unwrap().into()], &[], &[]).await;
    let r = probe(&report, Probe::GitBash).unwrap();
    assert_eq!(r.status, ProbeStatus::Missing, "{r:?}");
    assert_eq!(r.severity, Severity::Advisory);
    assert_eq!(r.reason, Some("not_found"));
}

#[cfg(windows)]
#[tokio::test]
async fn claude_git_bash_path_points_nowhere() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut sb = Sandbox::new();
    let nowhere = sb.root().join("nope").join("bash.exe");
    sb.env
        .insert("CLAUDE_CODE_GIT_BASH_PATH".into(), nowhere.into_os_string());
    let report = sb.run(vec![], &[], &[]).await;
    let r = probe(&report, Probe::ClaudeGitBashPath).unwrap();
    assert_eq!(r.status, ProbeStatus::Unusable, "{r:?}");
    assert_eq!(r.severity, Severity::Advisory);
    assert_eq!(r.reason, Some("path_not_found"));
}

#[tokio::test]
async fn claude_git_bash_path_absent_not_reported() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let sb = Sandbox::new();
    let report = sb.run(vec![], &[], &[]).await;
    assert!(probe(&report, Probe::ClaudeGitBashPath).is_none());
    // The probe still produced the rest of the report.
    assert!(probe(&report, Probe::Git).is_some());
}

#[tokio::test]
async fn relative_path_entries_skipped() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let sb = Sandbox::new();
    let fake = sb.fake(&exe("git"), "git version 2.45.0\n");
    let before = std::env::current_dir().unwrap();
    std::env::set_current_dir(sb.root()).unwrap();
    let report = sb
        .run(vec![PathBuf::from("."), PathBuf::new()], &[], &[])
        .await;
    std::env::set_current_dir(before).unwrap();
    let r = probe(&report, Probe::Git).unwrap();
    assert_eq!(r.status, ProbeStatus::Missing, "{r:?}");
    assert_eq!(r.reason, Some("not_found"));
    assert!(!ran(&fake), "a git in a relative PATH entry must never run");
}

#[tokio::test]
async fn node_blocking_only_with_node_script_adapter() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let sb = Sandbox::new();
    let report = sb.run(vec![], &[], &[]).await;
    let r = probe(&report, Probe::Node).unwrap();
    assert_eq!(r.severity, Severity::Info, "{r:?}");
    assert!(r.used_by.is_empty());

    let script = AdapterUse {
        id: "codex".into(),
        node_script: true,
        launch_path: "/opt/codex/index.js".into(),
    };
    let plain = AdapterUse {
        id: "other".into(),
        node_script: false,
        launch_path: "/opt/other/agent".into(),
    };
    let report = sb.run(vec![], &[script, plain], &[]).await;
    let r = probe(&report, Probe::Node).unwrap();
    assert_eq!(r.severity, Severity::Blocking, "{r:?}");
    assert_eq!(r.status, ProbeStatus::Missing);
    assert_eq!(r.used_by, vec!["codex".to_string()]);
}

#[tokio::test]
async fn old_git_unusable() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let sb = Sandbox::new();
    let git = sb.fake(&format!("old/{}", exe("git")), "git version 2.20.0\n");
    let report = sb.run(vec![git.parent().unwrap().into()], &[], &[]).await;
    let r = probe(&report, Probe::Git).unwrap();
    assert_eq!(r.status, ProbeStatus::Unusable, "{r:?}");
    assert_eq!(r.reason, Some("version_too_old"));
    assert_eq!(r.version.as_deref(), Some("2.20.0"));
    assert_eq!(r.distribution, None);
}

#[tokio::test]
async fn platform_skipped_checks_listed() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let sb = Sandbox::new();
    let elsewhere = if cfg!(windows) {
        CheckPlatform::Linux
    } else {
        CheckPlatform::Windows
    };
    let checks = [
        check("everywhere", None),
        check("linux only", Some(vec![elsewhere])),
        check("here too", Some(vec![elsewhere, CheckPlatform::current()])),
    ];
    let report = sb.run(vec![], &[], &checks).await;
    assert_eq!(
        report.platform_skipped_checks,
        vec!["linux only".to_string()]
    );
    assert_eq!(report.os, std::env::consts::OS);
}

#[tokio::test]
async fn never_runs_shells() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut sb = Sandbox::new();
    let bin = sb.root().join("bin");
    let mut fakes = vec![];
    for name in ["bash", "pwsh", "powershell", "wsl", "sh", "cmd"] {
        fakes.push(sb.fake(&format!("bin/{}", exe(name)), "shell\n"));
    }
    // Every other place a probe looks at: the Git root, %SystemRoot%, %ProgramFiles%.
    let git = sb.fake(&format!("Git/cmd/{}", exe("git")), "git version 2.45.0\n");
    fakes.push(sb.fake(&format!("Git/bin/{}", exe("bash")), "shell\n"));
    fakes.push(sb.fake("Windows/System32/wsl.exe", "shell\n"));
    fakes.push(sb.fake(
        "Windows/System32/WindowsPowerShell/v1.0/powershell.exe",
        "shell\n",
    ));
    fakes.push(sb.fake("Program Files/PowerShell/7/pwsh.exe", "shell\n"));
    let claude_bash = sb.fake("claude/bash.exe", "shell\n");
    fakes.push(claude_bash.clone());
    for (k, v) in [
        ("SystemRoot", sb.root().join("Windows")),
        ("ProgramFiles", sb.root().join("Program Files")),
        ("CLAUDE_CODE_GIT_BASH_PATH", claude_bash),
    ] {
        sb.env.insert(k.into(), v.into_os_string());
    }
    let report = sb
        .run(vec![bin, git.parent().unwrap().into()], &[], &[])
        .await;
    for f in &fakes {
        assert!(!ran(f), "{} was run", f.display());
    }
    assert!(ran(&git), "git --version is the one program that may run");
    assert!(!report.probes.is_empty());
}

// ---- Round 2 (review of PR #124): each test below kills a mutant the §6 tests let through.

/// A `--version` that never exits is cut off by the 5 s timeout (and its tree killed).
#[tokio::test]
async fn hung_version_probe_times_out() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let sb = Sandbox::new();
    let git = sb.fake_with(
        &format!("hang/{}", exe("git")),
        "git version 2.45.0\n",
        "hang",
        "",
    );
    let started = std::time::Instant::now();
    let report = tokio::time::timeout(
        std::time::Duration::from_secs(8),
        sb.run(vec![git.parent().unwrap().into()], &[], &[]),
    )
    .await
    .expect("run must return within 8 s although git --version never exits");
    let r = probe(&report, Probe::Git).unwrap();
    assert_eq!(r.status, ProbeStatus::Unusable, "{r:?}");
    assert_eq!(r.reason, Some("version_unreadable"));
    assert!(started.elapsed() >= std::time::Duration::from_secs(4));
    assert!(ran(&git));
}

/// More than 4 KiB of `--version` output is not accepted.
#[tokio::test]
async fn oversized_version_output_unreadable() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let sb = Sandbox::new();
    let out = format!("git version 2.45.0\n{}", "x".repeat(5000));
    let git = sb.fake(&format!("big/{}", exe("git")), &out);
    let report = sb.run(vec![git.parent().unwrap().into()], &[], &[]).await;
    let r = probe(&report, Probe::Git).unwrap();
    assert_eq!(r.status, ProbeStatus::Unusable, "{r:?}");
    assert_eq!(r.reason, Some("version_unreadable"));
}

/// A `--version` that exits non-zero is not trusted, even with a valid version line.
#[tokio::test]
async fn nonzero_exit_unreadable() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let sb = Sandbox::new();
    let git = sb.fake_with(
        &format!("fail/{}", exe("git")),
        "git version 2.45.0\n",
        "exit",
        "3",
    );
    let report = sb.run(vec![git.parent().unwrap().into()], &[], &[]).await;
    let r = probe(&report, Probe::Git).unwrap();
    assert_eq!(r.status, ProbeStatus::Unusable, "{r:?}");
    assert_eq!(r.reason, Some("version_unreadable"));
}

/// Shell probes are information only: AgentDock itself needs none of them.
#[tokio::test]
async fn shell_probes_are_info() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let sb = Sandbox::new();
    let report = sb.run(vec![], &[], &[]).await;
    let shells: &[Probe] = if cfg!(windows) {
        &[Probe::Pwsh, Probe::WindowsPowershell, Probe::Wsl]
    } else {
        &[Probe::GitBash]
    };
    for p in shells {
        let r = probe(&report, *p).unwrap_or_else(|| panic!("{p:?} not reported"));
        assert_eq!(r.severity, Severity::Info, "{r:?}");
    }
}

/// Paths under the home folder are shown with `~`, read from the platform's own variable.
#[tokio::test]
async fn paths_under_home_shown_with_tilde() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let sb = Sandbox::new();
    let git = sb.fake(
        &format!("home/tools/{}", exe("git")),
        "git version 2.45.0\n",
    );
    assert!(git.starts_with(sb.home()));
    let report = sb.run(vec![git.parent().unwrap().into()], &[], &[]).await;
    let shown = probe(&report, Probe::Git).unwrap().path.clone().unwrap();
    assert!(shown.starts_with('~'), "{shown}");
    assert!(!shown.contains("home"), "{shown}");
    assert!(shown.ends_with(&exe("git")), "{shown}");
}

/// A relative `CLAUDE_CODE_GIT_BASH_PATH` is never resolved.
#[cfg(windows)]
#[tokio::test]
async fn claude_git_bash_path_relative_rejected() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut sb = Sandbox::new();
    sb.env.insert(
        "CLAUDE_CODE_GIT_BASH_PATH".into(),
        OsString::from("relative\\bash.exe"),
    );
    let report = sb.run(vec![], &[], &[]).await;
    let r = probe(&report, Probe::ClaudeGitBashPath).unwrap();
    assert_eq!(r.status, ProbeStatus::Unusable, "{r:?}");
    assert_eq!(r.reason, Some("not_bash_exe"));
    assert_eq!(r.path, None);
}

/// Git for Windows also ships `<Git>\mingw64\bin\git.exe`; Git Bash is still `<Git>\bin\bash.exe`.
#[cfg(windows)]
#[tokio::test]
async fn git_bash_found_for_mingw64_git() {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let sb = Sandbox::new();
    let git = sb.fake(
        "Git\\mingw64\\bin\\git.exe",
        "git version 2.45.0.windows.1\n",
    );
    sb.fake("Git\\bin\\bash.exe", "bash\n");
    let report = sb.run(vec![git.parent().unwrap().into()], &[], &[]).await;
    let r = probe(&report, Probe::GitBash).unwrap();
    assert_eq!(r.status, ProbeStatus::Found, "{r:?}");
    let expected = sb.root().join("Git").join("bin").join("bash.exe");
    assert_eq!(Path::new(r.path.as_deref().unwrap()), expected.as_path());
}
