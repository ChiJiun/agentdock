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

/// Restores `PATH` when dropped (also when the test panics).
struct PathRestore(Option<std::ffi::OsString>);

impl Drop for PathRestore {
    fn drop(&mut self) {
        match self.0.take() {
            Some(v) => std::env::set_var("PATH", v),
            None => std::env::remove_var("PATH"),
        }
    }
}

/// git-lfs reads `lfs.extension.<name>.clean|smudge` from the repository config and runs it, also
/// when its filter is installed globally (trusted). Needs git-lfs; skipped without it. git-lfs
/// splits the command itself and does not understand quoting, so the helper is found through
/// `PATH` (the test prepends its directory; `PATH` is process-global, hence this binary) and
/// writes its marker file relative to the directory the extension runs in.
#[tokio::test]
async fn lfs_extension_in_repo_config_is_not_executed() {
    let _guard = GLOBAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let has_lfs = Command::new(git_exe())
        .args(["lfs", "version"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !has_lfs {
        eprintln!("SKIPPED: git-lfs is not installed on this machine");
        return;
    }
    let tmp = temp_dir();
    let root = tmp.path().to_path_buf();
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    assert!(plain_git(&repo)
        .args(["init", "-q", "-b", "main"])
        .status()
        .unwrap()
        .success());
    let scope = WorkspaceScope::new(std::slice::from_ref(&root)).unwrap();
    let cwd = match scope.check(repo.to_str().unwrap(), None, PathIntent::Cwd) {
        ScopeDecision::Allow(p) => p,
        other => panic!("scope: {other:?}"),
    };
    let git = Git::discover(None, &path_dirs(), root.join("empty-hooks"), redactor())
        .await
        .unwrap();

    let marker_dir = Path::new(env!("CARGO_BIN_EXE_agentdock-test-marker"))
        .parent()
        .unwrap()
        .to_path_buf();
    let _restore = PathRestore(std::env::var_os("PATH"));
    let mut dirs = vec![marker_dir];
    dirs.extend(path_dirs());
    std::env::set_var("PATH", std::env::join_paths(dirs).unwrap());

    // The control needs the lfs filter itself; install it into this repository only.
    assert!(plain_git(&repo)
        .args(["lfs", "install", "--local", "--skip-repo"])
        .status()
        .unwrap()
        .success());
    std::fs::write(
        repo.join(".gitattributes"),
        "*.bin filter=lfs diff=lfs merge=lfs -text\n",
    )
    .unwrap();
    std::fs::write(repo.join("a.bin"), "payload\n").unwrap();

    let set_ext = |marker_name: &str| {
        let cmd = format!("agentdock-test-marker {marker_name}");
        for (k, v) in [
            ("lfs.extension.x.clean", cmd.as_str()),
            ("lfs.extension.x.smudge", cmd.as_str()),
            ("lfs.extension.x.priority", "0"),
        ] {
            assert!(plain_git(&repo)
                .args(["config", "--local", k, v])
                .status()
                .unwrap()
                .success());
        }
    };
    let seen = |name: &str| {
        // the extension runs in the work tree root, or in a temp dir of git-lfs
        repo.join(name).exists() || root.join(name).exists() || std::path::Path::new(name).exists()
    };

    set_ext("lfs-guarded.marker");
    for args in [["add", "-A"], ["status", "--short"]] {
        let r = git.run(&cwd, &args, TIMEOUT_DEFAULT).await;
        match r {
            Err(GitError::UntrustedRepoConfig(entries)) => assert!(
                entries.iter().any(|e| e.key == "lfs.extension.x.clean"),
                "{entries:?}"
            ),
            other => panic!("expected UntrustedRepoConfig, got {other:?}"),
        }
    }
    assert!(
        !seen("lfs-guarded.marker"),
        "lfs extension ran through the wrapper"
    );

    // Control: the same repository, plain git `add` runs the extension.
    set_ext("lfs-control.marker");
    let out = plain_git(&repo).args(["add", "-A"]).output().unwrap();
    assert!(
        seen("lfs-control.marker"),
        "control: plain git did not run the lfs extension: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = std::fs::remove_file("lfs-control.marker");
}
