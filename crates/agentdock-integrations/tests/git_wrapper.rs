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
        assert!(plain_git(env.cwd.as_path())
            .args(["config", "--local", kv.0, kv.1])
            .status()
            .unwrap()
            .success());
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

    set_local(&env, "core.fsmonitor", &cmd(&guarded));
    let r = env.git.run(&env.cwd, &["status"], TIMEOUT_DEFAULT).await;
    expect_untrusted(r, "core.fsmonitor");
    assert!(!guarded.exists(), "fsmonitor ran through the wrapper");

    // Control: plain git with the same repo config does run it, so the test can fail.
    set_local(&env, "core.fsmonitor", &cmd(&control));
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

/// Writes a repository-level (untrusted) setting the way an agent could: straight into the
/// repo's config, bypassing the wrapper.
fn set_local(env: &Env, key: &str, value: &str) {
    assert!(plain_git(env.cwd.as_path())
        .args(["config", "--local", key, value])
        .status()
        .unwrap()
        .success());
}

fn expect_untrusted(r: Result<agentdock_integrations::git::GitOutput, GitError>, key: &str) {
    match r {
        Err(GitError::UntrustedRepoConfig(entries)) => {
            assert!(
                entries.iter().any(|e| e.key.eq_ignore_ascii_case(key)),
                "{key} not in {entries:?}"
            );
            let msg = GitError::UntrustedRepoConfig(entries).to_string();
            assert!(msg.contains("git lfs install"), "{msg}");
        }
        other => panic!("expected UntrustedRepoConfig({key}), got {other:?}"),
    }
}

fn marker_cmd(m: &Path) -> String {
    format!("\"{}\" \"{}\"", fwd(Path::new(MARKER_BIN)), fwd(m))
}

#[tokio::test]
async fn repo_level_program_settings_are_refused_before_running() {
    let env = setup().await;
    let m = env.root.join("settings.marker");
    let cmd = marker_cmd(&m);
    let settings = [
        ("filter.x.clean", cmd.as_str()),
        ("filter.x.smudge", cmd.as_str()),
        ("filter.x.process", cmd.as_str()),
        ("gpg.program", cmd.as_str()),
        ("gpg.ssh.program", cmd.as_str()),
        ("core.editor", cmd.as_str()),
        ("sequence.editor", cmd.as_str()),
        ("core.hooksPath", "/elsewhere"),
        ("core.worktree", "/elsewhere"),
        ("diff.x.textconv", cmd.as_str()),
        ("merge.x.driver", cmd.as_str()),
        ("core.pager", cmd.as_str()),
        ("pager.log", cmd.as_str()),
        ("credential.helper", cmd.as_str()),
        ("core.sshCommand", cmd.as_str()),
        ("remote.o.uploadpack", cmd.as_str()),
        ("include.path", "/outside/the/repo.cfg"),
    ];
    // All at once (every git run costs ~0.3 s on Windows): one refusal must list every key.
    for (key, value) in settings {
        set_local(&env, key, value);
    }
    let r = env.git.run(&env.cwd, &["status"], TIMEOUT_DEFAULT).await;
    match r {
        Err(GitError::UntrustedRepoConfig(entries)) => {
            for (key, _) in settings {
                assert!(
                    entries.iter().any(|e| e.key.eq_ignore_ascii_case(key)),
                    "{key} not refused: {entries:?}"
                );
            }
            // values are never reported
            let msg = GitError::UntrustedRepoConfig(entries).to_string();
            assert!(!msg.contains("agentdock-test-marker"), "{msg}");
        }
        other => panic!("{other:?}"),
    }
    assert!(!m.exists());
}

#[tokio::test]
async fn clean_filter_from_repo_config_is_not_executed() {
    let env = setup().await;
    let guarded = env.root.join("filter-guarded.marker");
    let control = env.root.join("filter-control.marker");
    let repo = env.cwd.as_path();
    std::fs::write(repo.join(".gitattributes"), "*.txt filter=x\n").unwrap();
    std::fs::write(repo.join("a.txt"), "hello\n").unwrap();

    set_local(&env, "filter.x.clean", &marker_cmd(&guarded));
    for args in [["add", "-A"], ["status", "--short"]] {
        let r = env.git.run(&env.cwd, &args, TIMEOUT_DEFAULT).await;
        expect_untrusted(r, "filter.x.clean");
    }
    assert!(!guarded.exists(), "clean filter ran through the wrapper");

    // Control: plain git runs the filter on `add`.
    set_local(&env, "filter.x.clean", &marker_cmd(&control));
    let _ = plain_git(repo).args(["add", "-A"]).output().unwrap();
    assert!(
        control.exists(),
        "control: plain git did not run the filter"
    );
}

#[tokio::test]
async fn config_hooks_are_refused_on_new_git() {
    let env = setup().await;
    if env.git.version() < (2, 54, 0) {
        eprintln!(
            "SKIPPED: git {:?} has no hook.<name>.command",
            env.git.version()
        );
        return;
    }
    let m = env.root.join("confighook.marker");
    set_local(&env, "hook.x.command", &marker_cmd(&m));
    set_local(&env, "hook.x.event", "pre-commit");
    let r = env
        .git
        .run(
            &env.cwd,
            &["commit", "--allow-empty", "-q", "-m", "x"],
            TIMEOUT_DEFAULT,
        )
        .await;
    expect_untrusted(r, "hook.x.command");
    assert!(!m.exists(), "config hook ran through the wrapper");
}

#[tokio::test]
async fn global_options_in_args_are_rejected() {
    let env = setup().await;
    let m = env.root.join("override.marker");
    let cfg = format!("core.fsmonitor={}", marker_cmd(&m));
    for args in [
        vec!["-c", cfg.as_str(), "status"],
        vec!["--exec-path=/x", "status"],
        vec!["--git-dir=/x", "status"],
        vec!["--work-tree=/x", "status"],
    ] {
        let r = env.git.run(&env.cwd, &args, TIMEOUT_DEFAULT).await;
        assert!(matches!(r, Err(GitError::BadArgument)), "{args:?}: {r:?}");
    }
    assert!(!m.exists());
    ok(&env, &["--no-optional-locks", "status"]).await;
}

#[tokio::test]
async fn commit_without_message_does_not_open_an_editor() {
    let env = setup().await;
    let r = env
        .git
        .run(
            &env.cwd,
            &["commit", "--allow-empty"],
            Duration::from_secs(20),
        )
        .await;
    match r {
        Ok(out) => assert_ne!(out.status, 0),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn timeout_kills_the_whole_process_tree() {
    let env = setup().await;
    // `git daemon` listens from a child process (on Windows `cmd\git.exe` starts
    // `mingw64\bin\git.exe`, which starts `git-daemon`).
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let listen = "--listen=127.0.0.1";
    let port_arg = format!("--port={port}");
    let base = format!("--base-path={}", fwd(env.cwd.as_path()));
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    // Proves the daemon really was listening during the call (so the final check is not vacuous).
    let poller = tokio::task::spawn_blocking(move || {
        let end = std::time::Instant::now() + Duration::from_secs(20);
        while std::time::Instant::now() < end {
            if std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        false
    });
    let started = std::time::Instant::now();
    let r = env
        .git
        .run(
            &env.cwd,
            &[
                "daemon",
                listen,
                &port_arg,
                "--reuseaddr",
                &base,
                "--export-all",
            ],
            Duration::from_secs(8),
        )
        .await;
    assert!(matches!(r, Err(GitError::Timeout(_))), "{r:?}");
    assert!(
        started.elapsed() < Duration::from_secs(60),
        "call did not return promptly"
    );
    assert!(poller.await.unwrap(), "git daemon never started listening");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(1)).is_err(),
        "git daemon is still listening on {port}: process tree was not killed"
    );
}
