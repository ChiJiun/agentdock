//! P5-1 tests that change process-global state (the environment, the current directory). They
//! live in their own test binary so no other test runs while they do, and they serialize
//! themselves with a mutex.

// The lock is held across awaits on purpose: it must cover the whole test body, and each test
// runs on its own single-threaded runtime, so nothing can deadlock on it.
#![allow(clippy::await_holding_lock)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use agentdock_core::redact::Redactor;
use agentdock_integrations::git::{Git, GitError, TIMEOUT_DEFAULT};
use agentdock_policy::path_scope::{PathIntent, ScopeDecision, WorkspaceScope};

static GLOBAL_STATE: Mutex<()> = Mutex::new(());

fn path_dirs() -> Vec<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect()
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

fn plain_git(repo: &Path) -> Command {
    let mut c = Command::new(git_exe());
    c.env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .arg("-C")
        .arg(repo);
    c
}

#[tokio::test]
async fn discover_skips_relative_path_dirs() {
    let _guard = GLOBAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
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
    let _guard = GLOBAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = temp_dir();
    let root = tmp.path().to_path_buf();
    let repo = root.join("repo");
    let other = root.join("other");
    std::fs::create_dir(&repo).unwrap();
    std::fs::create_dir(&other).unwrap();
    for dir in [&repo, &other] {
        assert!(plain_git(dir)
            .args(["init", "-q", "-b", "main"])
            .status()
            .unwrap()
            .success());
    }
    let scope = WorkspaceScope::new(std::slice::from_ref(&root)).unwrap();
    let cwd = match scope.check(repo.to_str().unwrap(), None, PathIntent::Cwd) {
        ScopeDecision::Allow(p) => p,
        other => panic!("scope: {other:?}"),
    };
    let git = Git::discover(None, &path_dirs(), root.join("empty-hooks"), redactor())
        .await
        .unwrap();

    std::env::set_var("GIT_DIR", other.join(".git"));
    let r = git
        .run_ok(&cwd, &["rev-parse", "--show-toplevel"], TIMEOUT_DEFAULT)
        .await;
    std::env::remove_var("GIT_DIR");
    let top = String::from_utf8(r.unwrap().stdout).unwrap();
    assert_eq!(
        Path::new(top.trim()).file_name(),
        cwd.as_path().file_name(),
        "toplevel {top:?} is not the cwd repo"
    );
}
