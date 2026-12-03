//! P6-1a §6 runner tests. Every repository lives in a temp directory under the target dir of
//! this workspace, with a space and CJK characters in its name (ADR-0002 WT-4). Tests that start
//! a descendant check that it is gone afterwards, and kill it themselves if an assertion fails,
//! so a failing test leaves no orphan.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agentdock_core::redact::Redactor;
use agentdock_integrations::checks::{
    run_check, CheckContext, CheckDef, CheckRun, ErrorReason, RunState, STDOUT_LIMIT,
};
use agentdock_integrations::git::Git;
use agentdock_policy::path_scope::WorkspaceScope;
use tokio_util::sync::CancellationToken;

const CHECK_BIN: &str = env!("CARGO_BIN_EXE_agentdock-test-check");
const MARKER_BIN: &str = env!("CARGO_BIN_EXE_agentdock-test-marker");

struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
    scope: WorkspaceScope,
    git: Git,
}

fn path_dirs() -> Vec<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect()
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

/// Plain `git` for fixtures, without the inherited repository-retargeting variables.
fn plain_git(repo: &Path) -> Command {
    let mut c = Command::new(git_exe());
    c.env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .arg("-C")
        .arg(repo);
    c
}

fn git_ok(repo: &Path, args: &[&str]) {
    let status = plain_git(repo).args(args).status().unwrap();
    assert!(status.success(), "git {args:?}: {status:?}");
}

async fn setup() -> Env {
    let tmp = tempfile::Builder::new()
        .prefix("agent dock 測試-")
        .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
        .unwrap();
    let root = tmp.path().to_path_buf();
    let repo = root.join("repo 倉庫");
    std::fs::create_dir(&repo).unwrap();
    git_ok(&repo, &["init", "-q", "-b", "main"]);
    for (k, v) in [
        ("user.name", "t"),
        ("user.email", "t@example.invalid"),
        ("core.autocrlf", "false"),
    ] {
        git_ok(&repo, &["config", "--local", k, v]);
    }
    git_ok(
        &repo,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--allow-empty",
            "-q",
            "-m",
            "init",
        ],
    );
    let scope = WorkspaceScope::new(std::slice::from_ref(&repo)).unwrap();
    let git = Git::discover(
        None,
        &path_dirs(),
        root.join("empty-hooks"),
        Arc::new(Redactor::new(&[], &[])),
    )
    .await
    .unwrap();
    Env {
        _tmp: tmp,
        root,
        repo,
        scope,
        git,
    }
}

fn check(args: &[&str]) -> CheckDef {
    CheckDef {
        name: "unit".into(),
        program: PathBuf::from(CHECK_BIN),
        args: args.iter().map(|s| s.to_string()).collect(),
        cwd: None,
        timeout_secs: Some(120),
        extra_env: vec![],
        platforms: None,
    }
}

fn ctx<'a>(env: &'a Env, scope: &'a WorkspaceScope, cancel: CancellationToken) -> CheckContext<'a> {
    CheckContext {
        worktree_root: &env.repo,
        scope,
        git: &env.git,
        cancel,
    }
}

async fn run(env: &Env, def: &CheckDef) -> CheckRun {
    run_check(def, ctx(env, &env.scope, CancellationToken::new())).await
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

// ---- process liveness (same approach as P3-2's `tests/process_tree.rs`) ----

#[cfg(windows)]
fn process_alive(pid: u32) -> bool {
    let root = std::env::var_os("SystemRoot").expect("SystemRoot");
    let tasklist = Path::new(&root).join("System32").join("tasklist.exe");
    let out = Command::new(tasklist)
        .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
        .output()
        .expect("run tasklist");
    assert!(out.status.success(), "tasklist failed: {:?}", out.status);
    let text = String::from_utf8_lossy(&out.stdout);
    let want = format!("\"{pid}\"");
    // CSV row: "image","pid",...; check the image too so a reused PID is not mistaken for ours.
    text.lines().any(|l| {
        let mut fields = l.split(',');
        let image = fields.next().unwrap_or_default();
        fields.next() == Some(want.as_str()) && image.contains("agentdock-test-")
    })
}

#[cfg(unix)]
fn process_alive(pid: u32) -> bool {
    let status = Command::new("/bin/kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .expect("run /bin/kill");
    if !status.success() {
        return false;
    }
    let proc_dir = Path::new("/proc").join(pid.to_string());
    if let Ok(stat) = std::fs::read_to_string(proc_dir.join("stat")) {
        // A zombie counts as gone. Field 3 follows the ")" that closes the command name.
        let state = stat.rsplit_once(')').map(|(_, rest)| rest.trim_start());
        if state.is_some_and(|s| s.starts_with('Z')) {
            return false;
        }
        // A reused PID is not ours.
        let cmdline = std::fs::read(proc_dir.join("cmdline")).unwrap_or_default();
        return String::from_utf8_lossy(&cmdline).contains("agentdock-test-");
    }
    true
}

/// Last-resort cleanup for a failed assertion. Only ever called with PIDs this test started.
fn force_kill(pid: u32) {
    #[cfg(windows)]
    {
        let root = std::env::var_os("SystemRoot").expect("SystemRoot");
        let taskkill = Path::new(&root).join("System32").join("taskkill.exe");
        let _ = Command::new(taskkill)
            .args(["/PID", &pid.to_string(), "/F"])
            .output();
    }
    #[cfg(unix)]
    {
        let _ = Command::new("/bin/kill")
            .args(["-9", &pid.to_string()])
            .output();
    }
}

/// Asserts `pid` is gone within 5 s; kills it first if not, so the test leaves no orphan.
async fn assert_gone_within_5s(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while process_alive(pid) {
        if Instant::now() >= deadline {
            force_kill(pid);
            panic!("descendant {pid} still running 5 s after the check ended");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Waits (generously: a fresh helper exe can be slow to start under load or a virus scan) for
/// the helper to write the child PID.
async fn read_pidfile(path: &Path) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(text) = std::fs::read_to_string(path) {
            if let Ok(pid) = text.trim().parse() {
                return pid;
            }
        }
        assert!(Instant::now() < deadline, "helper never wrote {path:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn pidfile_now(path: &Path) -> Option<u32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn is_hex_sha(s: &Option<String>) -> bool {
    s.as_deref()
        .is_some_and(|h| h.len() == 40 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

// ---- tests ----

#[tokio::test]
async fn exit_zero_is_passed() {
    let env = setup().await;
    let r = run(&env, &check(&["exit", "0"])).await;
    assert_eq!(r.state, RunState::Passed, "{r:?}");
    assert_eq!(r.exit_code, Some(0));
    assert_eq!(r.error, None);
    assert!(is_hex_sha(&r.head_before), "{:?}", r.head_before);
    assert_eq!(r.head_before, r.head_after);
}

#[tokio::test]
async fn nonzero_exit_is_failed() {
    let env = setup().await;
    let r = run(&env, &check(&["exit", "3"])).await;
    assert_eq!(r.state, RunState::Failed, "{r:?}");
    assert_eq!(r.exit_code, Some(3));
    assert_eq!(r.error, None);
}

#[tokio::test]
async fn missing_program_is_errored_not_failed() {
    let env = setup().await;
    let mut def = check(&[]);
    def.program = env.root.join("does-not-exist").join("missing-check.exe");
    let r = run(&env, &def).await;
    assert_eq!(r.state, RunState::Errored, "{r:?}");
    assert!(matches!(r.error, Some(ErrorReason::Spawn(_))), "{r:?}");
    assert_eq!(r.exit_code, None);
}

#[tokio::test]
async fn timeout_is_errored_and_tree_killed() {
    let env = setup().await;
    let pidfile = env.root.join("child.pid");
    let mut def = check(&["spawn-child", &s(&pidfile)]);
    // Packet: 2 s. 6 s leaves room for the helper and its child to start on a loaded machine.
    def.timeout_secs = Some(6);
    let r = run(&env, &def).await;
    let child = pidfile_now(&pidfile);
    if let Some(pid) = child {
        assert_gone_within_5s(pid).await;
    }
    assert_eq!(r.state, RunState::Errored, "{r:?}");
    assert_eq!(r.error, Some(ErrorReason::Timeout));
    assert_eq!(r.exit_code, None);
    assert!(r.duration >= Duration::from_secs(6), "{:?}", r.duration);
    assert!(
        child.is_some(),
        "the helper did not start its child within 6 s"
    );
}

#[tokio::test]
async fn cancel_is_cancelled_and_tree_killed() {
    let env = setup().await;
    let pidfile = env.root.join("child.pid");
    let def = check(&["spawn-child", &s(&pidfile)]);
    let cancel = CancellationToken::new();
    let (r, pid) = tokio::join!(
        run_check(&def, ctx(&env, &env.scope, cancel.clone())),
        async {
            // Cancel once the descendant exists (the packet says "after 1 s"; waiting for the PID
            // file instead makes the tree-kill assertion independent of machine speed).
            let pid = read_pidfile(&pidfile).await;
            tokio::time::sleep(Duration::from_millis(500)).await;
            cancel.cancel();
            pid
        }
    );
    assert_gone_within_5s(pid).await;
    assert_eq!(r.state, RunState::Cancelled, "{r:?}");
    assert_eq!(r.error, None);
    assert!(r.duration < Duration::from_secs(60), "{:?}", r.duration);
}

#[tokio::test]
async fn leftover_descendants_killed_after_exit() {
    let env = setup().await;
    let pidfile = env.root.join("child.pid");
    let r = run(&env, &check(&["spawn-child-exit", &s(&pidfile)])).await;
    let pid = pidfile_now(&pidfile).expect("helper wrote the child PID before exiting");
    assert_gone_within_5s(pid).await;
    assert_eq!(r.state, RunState::Passed, "{r:?}");
    assert_eq!(r.exit_code, Some(0));
}

#[tokio::test]
async fn stdin_closed_immediately() {
    let env = setup().await;
    let mut def = check(&["read-stdin"]);
    def.timeout_secs = Some(10);
    let r = run(&env, &def).await;
    assert_eq!(r.state, RunState::Passed, "{r:?}");
}

#[tokio::test]
async fn stdout_keeps_last_mib() {
    let env = setup().await;
    let r = run(&env, &check(&["print", "3145728"])).await;
    assert_eq!(r.state, RunState::Passed, "{:?}", r.error);
    assert_eq!(r.stdout.len(), STDOUT_LIMIT);
    assert!(r.stdout_truncated);
    assert!(r.stdout.iter().all(|&b| b == b'x'));
}

#[tokio::test]
async fn small_stdout_is_kept_whole() {
    let env = setup().await;
    let r = run(&env, &check(&["print", "1000"])).await;
    assert_eq!(r.state, RunState::Passed, "{:?}", r.error);
    assert_eq!(r.stdout.len(), 1000);
    assert!(!r.stdout_truncated);
}

#[tokio::test]
async fn non_utf8_output_does_not_fail() {
    let env = setup().await;
    let r = run(&env, &check(&["bad-utf8"])).await;
    assert_eq!(r.state, RunState::Passed, "{r:?}");
    assert!(r.stdout.starts_with(&[0xff, 0xfe]), "{:?}", r.stdout);
}

#[tokio::test]
async fn cwd_outside_scope_not_spawned() {
    let env = setup().await;
    let other = env.root.join("other");
    std::fs::create_dir(&other).unwrap();
    let scope = WorkspaceScope::new(&[other]).unwrap();
    let marker = env.root.join("spawned.marker");
    let def = check(&["exec", MARKER_BIN, &s(&marker)]);
    let started = Instant::now();
    let r = run_check(&def, ctx(&env, &scope, CancellationToken::new())).await;
    assert_eq!(r.state, RunState::Errored, "{r:?}");
    assert_eq!(r.error, Some(ErrorReason::ScopeDenied));
    assert!(r.duration < Duration::from_secs(1), "{:?}", r.duration);
    assert!(started.elapsed() < Duration::from_secs(1));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!marker.exists(), "the check was started");
}

#[cfg(unix)]
#[tokio::test]
async fn cwd_symlink_out_of_worktree_not_spawned() {
    let env = setup().await;
    let outside = env.root.join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, env.repo.join("web")).unwrap();
    let marker = env.root.join("spawned.marker");
    let mut def = check(&["exec", MARKER_BIN, &s(&marker)]);
    def.cwd = Some("web".into());
    let r = run(&env, &def).await;
    assert_eq!(r.error, Some(ErrorReason::ScopeDenied), "{r:?}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!marker.exists(), "the check was started");
}

#[tokio::test]
async fn invalid_definition_not_spawned() {
    let env = setup().await;
    let marker = env.root.join("spawned.marker");
    let mut def = check(&["exec", MARKER_BIN, &s(&marker)]);
    // Not rejected by P3-2's environment rules; only `CheckDef::validate` stops it.
    def.extra_env = vec![("LD_PRELOAD".into(), "/tmp/x.so".into())];
    let r = run(&env, &def).await;
    assert_eq!(r.state, RunState::Errored, "{r:?}");
    assert!(matches!(r.error, Some(ErrorReason::Spawn(_))), "{r:?}");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!marker.exists(), "the check was started");
}

#[tokio::test]
async fn env_not_inherited() {
    let env = setup().await;
    std::env::set_var("AGENTDOCK_TEST_LEAK", "leak-value-123");
    let r = run(&env, &check(&["print-env", "AGENTDOCK_TEST_LEAK"])).await;
    assert_eq!(r.state, RunState::Passed, "{r:?}");
    assert_eq!(String::from_utf8_lossy(&r.stdout), "<unset>");
}

#[tokio::test]
async fn extra_env_passed() {
    let env = setup().await;
    let mut def = check(&["print-env", "CI"]);
    def.extra_env = vec![("CI".into(), "1".into())];
    let r = run(&env, &def).await;
    assert_eq!(r.state, RunState::Passed, "{r:?}");
    assert_eq!(String::from_utf8_lossy(&r.stdout), "1");
    let r = run(&env, &check(&["print-env", "NO_COLOR"])).await;
    assert_eq!(String::from_utf8_lossy(&r.stdout), "1");
}

#[tokio::test]
async fn subdirectory_cwd_is_used() {
    let env = setup().await;
    std::fs::create_dir_all(env.repo.join("web").join("應用")).unwrap();
    let mut def = check(&["exec", MARKER_BIN, "made-here.marker"]);
    def.cwd = Some("web/應用".into());
    let r = run(&env, &def).await;
    assert_eq!(r.state, RunState::Passed, "{r:?}");
    assert!(env
        .repo
        .join("web")
        .join("應用")
        .join("made-here.marker")
        .exists());
}

#[tokio::test]
async fn head_change_during_run_is_errored() {
    let env = setup().await;
    let git = s(&git_exe());
    let def = check(&[
        "exec",
        &git,
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-q",
        "-m",
        "x",
    ]);
    let r = run(&env, &def).await;
    assert_eq!(r.state, RunState::Errored, "{r:?}");
    assert_eq!(r.error, Some(ErrorReason::WorktreeChanged));
    assert_eq!(r.exit_code, Some(0));
    assert!(is_hex_sha(&r.head_before) && is_hex_sha(&r.head_after));
    assert_ne!(r.head_before, r.head_after);
}

#[tokio::test]
async fn unborn_head_is_git_unavailable() {
    let env = setup().await;
    let fresh = env.repo.join("fresh");
    std::fs::create_dir(&fresh).unwrap();
    git_ok(&fresh, &["init", "-q", "-b", "main"]);
    let scope = WorkspaceScope::new(std::slice::from_ref(&fresh)).unwrap();
    let marker = env.root.join("spawned.marker");
    let def = check(&["exec", MARKER_BIN, &s(&marker)]);
    let r = run_check(
        &def,
        CheckContext {
            worktree_root: &fresh,
            scope: &scope,
            git: &env.git,
            cancel: CancellationToken::new(),
        },
    )
    .await;
    assert_eq!(r.state, RunState::Errored, "{r:?}");
    assert_eq!(r.error, Some(ErrorReason::GitUnavailable));
    assert!(!marker.exists(), "the check was started");
}
