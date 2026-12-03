//! P5-1 integration tests. Every repository lives in a temp directory under the target dir of
//! this workspace, with a space and CJK characters in its name (ADR-0002 WT-4).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use agentdock_core::redact::Redactor;
use agentdock_integrations::git::{Git, GitError, TIMEOUT_DEFAULT};
use agentdock_policy::path_scope::{PathIntent, ScopeDecision, ScopedPath, WorkspaceScope};

const MARKER_BIN: &str = env!("CARGO_BIN_EXE_agentdock-test-marker");

struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    git: Git,
    cwd: ScopedPath,
}

fn path_dirs() -> Vec<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect()
}

/// Forward slashes so the same string works inside a sh script and a git config value.
fn fwd(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn redactor() -> Arc<Redactor> {
    Arc::new(Redactor::new(&[], &[]))
}

fn temp_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("agent dock 測試-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap()
}

fn git_exe() -> PathBuf {
    for d in path_dirs() {
        let c = d.join(if cfg!(windows) { "git.exe" } else { "git" });
        if d.is_absolute() && c.is_file() {
            return c;
        }
    }
    panic!("no git on PATH");
}

/// Plain `git` for control runs and fixtures: no safety config on purpose, but without the
/// inherited repository-retargeting variables.
fn plain_git(repo: &Path) -> Command {
    let mut c = Command::new(git_exe());
    c.env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .arg("-C")
        .arg(repo);
    c
}

async fn setup() -> Env {
    let tmp = temp_dir();
    let root = tmp.path().to_path_buf();
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    let scope = WorkspaceScope::new(std::slice::from_ref(&root)).unwrap();
    let cwd = match scope.check(repo.to_str().unwrap(), None, PathIntent::Cwd) {
        ScopeDecision::Allow(p) => p,
        other => panic!("scope: {other:?}"),
    };
    let git = Git::discover(None, &path_dirs(), root.join("empty-hooks"), redactor())
        .await
        .unwrap();
    let env = Env {
        _tmp: tmp,
        root,
        git,
        cwd,
    };
    ok(&env, &["init", "-q", "-b", "main"]).await;
    // Local identity so commits do not depend on the machine's global config.
    for kv in [
        ("user.name", "t"),
        ("user.email", "t@example.invalid"),
        ("commit.gpgsign", "false"),
        ("core.autocrlf", "false"),
    ] {
        ok(&env, &["config", kv.0, kv.1]).await;
    }
    env
}

async fn ok(env: &Env, args: &[&str]) {
    env.git
        .run_ok(&env.cwd, args, TIMEOUT_DEFAULT)
        .await
        .unwrap_or_else(|e| panic!("git {args:?}: {e}"));
}

#[tokio::test]
async fn discover_finds_git_and_checks_version() {
    let env = setup().await;
    assert!(env.git.version() >= (2, 36, 0));
}

#[tokio::test]
async fn discover_skips_relative_path_dirs() {
    let tmp = temp_dir();
    // A fake git in the directory "." resolves to; it must never be run or even chosen.
    let fake = tmp
        .path()
        .join(if cfg!(windows) { "git.exe" } else { "git" });
    std::fs::write(&fake, b"").unwrap();
    let before = std::env::current_dir().unwrap();
    std::env::set_current_dir(tmp.path()).unwrap();
    let r = Git::discover(
        None,
        &[PathBuf::from("."), PathBuf::new()],
        tmp.path().join("hooks"),
        redactor(),
    )
    .await;
    std::env::set_current_dir(before).unwrap();
    assert!(matches!(r, Err(GitError::NotFound)), "{r:?}");
}

#[tokio::test]
async fn inherited_git_dir_is_ignored() {
    let env = setup().await;
    let other = env.root.join("other");
    std::fs::create_dir(&other).unwrap();
    assert!(plain_git(&env.root)
        .args(["init", "-q"])
        .arg(&other)
        .status()
        .unwrap()
        .success());
    std::env::set_var("GIT_DIR", other.join(".git"));
    let r = env
        .git
        .run_ok(&env.cwd, &["rev-parse", "--show-toplevel"], TIMEOUT_DEFAULT)
        .await;
    std::env::remove_var("GIT_DIR");
    let top = String::from_utf8(r.unwrap().stdout).unwrap();
    assert_eq!(
        Path::new(top.trim()).file_name(),
        env.cwd.as_path().file_name(),
        "toplevel {top:?} is not the cwd repo"
    );
}

#[tokio::test]
async fn fsmonitor_in_repo_config_is_not_executed() {
    let env = setup().await;
    ok(&env, &["commit", "--allow-empty", "-q", "-m", "init"]).await;
    let guarded = env.root.join("fsmonitor-guarded.marker");
    let control = env.root.join("fsmonitor-control.marker");
    let cmd = |m: &Path| format!("\"{}\" \"{}\"", fwd(Path::new(MARKER_BIN)), fwd(m));

    ok(&env, &["config", "core.fsmonitor", &cmd(&guarded)]).await;
    ok(&env, &["status"]).await;
    assert!(!guarded.exists(), "fsmonitor ran through the wrapper");

    // Control: plain git with the same repo config does run it, so the test can fail.
    ok(&env, &["config", "core.fsmonitor", &cmd(&control)]).await;
    assert!(plain_git(env.cwd.as_path())
        .arg("status")
        .output()
        .unwrap()
        .status
        .success());
    assert!(control.exists(), "control: plain git did not run fsmonitor");
}

#[tokio::test]
async fn repo_hooks_are_not_executed() {
    let env = setup().await;
    let guarded = env.root.join("hook-guarded.marker");
    let control = env.root.join("hook-control.marker");
    let hook = env
        .cwd
        .as_path()
        .join(".git")
        .join("hooks")
        .join("pre-commit");
    let write_hook = |m: &Path| {
        let body = format!(
            "#!/bin/sh\n\"{}\" \"{}\"\n",
            fwd(Path::new(MARKER_BIN)),
            fwd(m)
        );
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    };

    write_hook(&guarded);
    ok(&env, &["commit", "--allow-empty", "-q", "-m", "x"]).await;
    assert!(!guarded.exists(), "pre-commit ran through the wrapper");

    // Control: the same commit without the safety config runs the hook.
    write_hook(&control);
    assert!(plain_git(env.cwd.as_path())
        .args(["commit", "--allow-empty", "-q", "-m", "y"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(control.exists(), "control: plain git did not run the hook");
}

#[tokio::test]
async fn ext_protocol_is_blocked() {
    let env = setup().await;
    let url = if cfg!(windows) {
        "ext::cmd /c echo x"
    } else {
        "ext::sh -c true"
    };
    let out = env
        .git
        .run(&env.cwd, &["ls-remote", url], TIMEOUT_DEFAULT)
        .await
        .unwrap();
    assert_ne!(out.status, 0);
}

#[tokio::test]
async fn timeout_kills_git() {
    let env = setup().await;
    let r = env
        .git
        .run(&env.cwd, &["log"], Duration::from_millis(1))
        .await;
    assert!(matches!(r, Err(GitError::Timeout(_))), "{r:?}");
}

#[tokio::test]
async fn output_cap_enforced() {
    let env = setup().await;
    // 2,000 commits through fast-import (one process) instead of 2,000 `git commit` runs.
    let mut stream = String::new();
    for i in 0..2000 {
        stream.push_str(&format!(
            "commit refs/heads/main\ncommitter t <t@example.invalid> {i} +0000\ndata 12\ncommit {i:05}\n\n"
        ));
    }
    let mut child = plain_git(env.cwd.as_path())
        .args(["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stream.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());

    let r = env
        .git
        .run_with_limits(
            &env.cwd,
            &["log", "--format=%H%n%B"],
            TIMEOUT_DEFAULT,
            4096,
            64 * 1024,
        )
        .await;
    assert!(matches!(r, Err(GitError::OutputTooLarge)), "{r:?}");
    // The same call within the default limit works.
    ok(&env, &["log", "--format=%H%n%B"]).await;
}

#[tokio::test]
async fn nonzero_exit_returned_by_run_and_error_by_run_ok() {
    let env = setup().await;
    let args = ["rev-parse", "--verify", "nope"];
    let out = env.git.run(&env.cwd, &args, TIMEOUT_DEFAULT).await.unwrap();
    assert_ne!(out.status, 0);
    let r = env.git.run_ok(&env.cwd, &args, TIMEOUT_DEFAULT).await;
    assert!(matches!(r, Err(GitError::Failed { .. })), "{r:?}");
}

#[tokio::test]
async fn stderr_is_redacted_and_bounded() {
    let env = setup().await;
    let token = format!("ghp_{}", "0".repeat(36));
    let url = format!("https://{token}@127.0.0.1:1/x");
    let r = env
        .git
        .run_ok(&env.cwd, &["ls-remote", &url], TIMEOUT_DEFAULT)
        .await;
    match r {
        Err(GitError::Failed { stderr, .. }) => {
            assert!(!stderr.is_empty());
            assert!(!stderr.contains("ghp_0"), "{stderr}");
            assert!(stderr.chars().count() <= 240, "{}", stderr.len());
            assert!(!r_to_string_has_token(&stderr));
        }
        other => panic!("{other:?}"),
    }
}

fn r_to_string_has_token(s: &str) -> bool {
    s.contains(&"0".repeat(36))
}

#[tokio::test]
async fn nul_in_argument_rejected() {
    let env = setup().await;
    let r = env
        .git
        .run(&env.cwd, &["status", "a\0b"], TIMEOUT_DEFAULT)
        .await;
    assert!(matches!(r, Err(GitError::BadArgument)), "{r:?}");
}
