//! P5-1 integration tests. Every repository lives in a temp directory under the target dir of
//! this workspace, with a space and CJK characters in its name (ADR-0002 WT-4).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use agentdock_core::redact::Redactor;
use agentdock_integrations::git::{Git, GitError, UntrustedReason, TIMEOUT_DEFAULT};
use agentdock_policy::path_scope::{PathIntent, ScopeDecision, ScopedPath, WorkspaceScope};

#[path = "support/exe.rs"]
mod exe;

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
    // Plain git: in CI the temp dir lies inside the outer checkout, whose config (gc.auto, the
    // http extraheader) the preflight would rightly refuse before the repository exists.
    assert!(plain_git(env.cwd.as_path())
        .args(["init", "-q", "-b", "main"])
        .status()
        .unwrap()
        .success());
    // Local identity so commits do not depend on the machine's global config.
    for kv in [
        ("user.name", "t"),
        ("user.email", "t@example.invalid"),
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

/// A fixture commit with plain git (the wrapper's `commit` only takes `-m`: no `--allow-empty`,
/// `-q` or `--no-gpg-sign`, which P5 to P7 never use).
fn plain_commit(env: &Env, message: &str) {
    assert!(plain_git(env.cwd.as_path())
        .args(IDENT)
        .args(["commit", "--allow-empty", "-q", "-m", message])
        .status()
        .unwrap()
        .success());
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

/// `exe::write_exec_script` creates, then replaces, a script holding exactly the body; on Unix it
/// has mode 755 and runs at once.
#[test]
fn write_exec_script_creates_and_replaces_an_executable_script() {
    let tmp = temp_dir();
    let path = tmp.path().join("hook 腳本");
    for code in [3, 5] {
        let body = format!("#!/bin/sh\nexit {code}\n");
        exe::write_exec_script(&path, &body);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
            assert_eq!(Command::new(&path).status().unwrap().code(), Some(code));
        }
    }
}

#[tokio::test]
async fn fsmonitor_in_repo_config_is_not_executed() {
    let env = setup().await;
    plain_commit(&env, "init");
    let guarded = env.root.join("fsmonitor-guarded.marker");
    let control = env.root.join("fsmonitor-control.marker");
    let cmd = |m: &Path| format!("\"{}\" \"{}\"", fwd(Path::new(MARKER_BIN)), fwd(m));

    // A boolean `core.fsmonitor` is accepted (and `safe_config` overrides it anyway); a hook
    // command as its value is refused since round 6 (value type), and nothing runs.
    set_local(&env, "core.fsmonitor", "false");
    ok(&env, &["status"]).await;
    set_local(&env, "core.fsmonitor", &cmd(&guarded));
    let r = env.git.run(&env.cwd, &["status"], TIMEOUT_DEFAULT).await;
    assert!(
        matches!(&r, Err(GitError::UntrustedRepoConfig(e))
            if e.iter().any(|x| x.key.eq_ignore_ascii_case("core.fsmonitor")
                && x.reason == UntrustedReason::UnsafeValue)),
        "{r:?}"
    );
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
        exe::write_exec_script(&hook, &body);
    };

    write_hook(&guarded);
    std::fs::write(env.cwd.as_path().join("h.txt"), "x\n").unwrap();
    ok(&env, &["add", "-A"]).await;
    ok(&env, &["commit", "-m", "x"]).await;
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
        .run(&env.cwd, &["status"], Duration::from_millis(1))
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
            "commit refs/heads/b{i}\ncommitter t <t@example.invalid> {i} +0000\ndata 12\ncommit {i:05}\n\n"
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
            &["for-each-ref", "--format=%(objectname) %(refname)"],
            TIMEOUT_DEFAULT,
            4096,
            64 * 1024,
        )
        .await;
    assert!(matches!(r, Err(GitError::OutputTooLarge)), "{r:?}");
    // The same call within the default limit works.
    ok(&env, &["for-each-ref", "--format=%(objectname) %(refname)"]).await;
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
        ("core.worktree", "/elsewhere"),
        ("diff.x.textconv", cmd.as_str()),
        ("merge.x.driver", cmd.as_str()),
        ("credential.helper", cmd.as_str()),
        ("core.sshCommand", cmd.as_str()),
        ("remote.o.uploadpack", cmd.as_str()),
        ("include.path", "/outside/the/repo.cfg"),
        ("trailer.x.cmd", cmd.as_str()),
        ("trailer.x.command", cmd.as_str()),
        ("interactive.diffFilter", cmd.as_str()),
        ("difftool.x.path", cmd.as_str()),
        ("mergetool.x.path", cmd.as_str()),
        ("gc.recentObjectsHook", cmd.as_str()),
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
    for args in [["add", "-A"], ["status", "--porcelain=v2"]] {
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
    // The key is refused whatever the git version (the listing works everywhere); on git < 2.54
    // `hook.<name>.command` does nothing, so the marker check is then trivially true. No skip:
    // a skipped test is invisible in CI output.
    let env = setup().await;
    let m = env.root.join("confighook.marker");
    set_local(&env, "hook.x.command", &marker_cmd(&m));
    set_local(&env, "hook.x.event", "pre-commit");
    let r = env
        .git
        .run(&env.cwd, &["commit", "-m", "x"], TIMEOUT_DEFAULT)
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
async fn commit_without_message_is_refused_so_no_editor_opens() {
    let env = setup().await;
    std::fs::write(env.cwd.as_path().join("e.txt"), "x\n").unwrap();
    ok(&env, &["add", "-A"]).await;
    let r = env
        .git
        .run(&env.cwd, &["commit"], Duration::from_secs(20))
        .await;
    assert!(matches!(r, Err(GitError::BadArgument)), "{r:?}");
}

const IDENT: [&str; 6] = [
    "-c",
    "user.name=t",
    "-c",
    "user.email=t@example.invalid",
    "-c",
    "commit.gpgsign=false",
];

/// A repository `sub` nested in the test repository and registered as a gitlink, with a clean
/// filter in **its own** config (not the superproject's) and a same-size modified `sub/a.txt`.
fn nested_repo_with_filter(env: &Env, marker: &Path) {
    let repo = env.cwd.as_path();
    let sub = repo.join("sub");
    std::fs::create_dir(&sub).unwrap();
    let in_sub = || plain_git(&sub);
    assert!(in_sub()
        .args(["init", "-q", "-b", "main"])
        .status()
        .unwrap()
        .success());
    std::fs::write(sub.join("a.txt"), "aaaa\n").unwrap();
    assert!(in_sub()
        .args(IDENT)
        .args(["add", "-A"])
        .status()
        .unwrap()
        .success());
    assert!(in_sub()
        .args(IDENT)
        .args(["commit", "-q", "-m", "x"])
        .status()
        .unwrap()
        .success());
    assert!(plain_git(repo)
        .args(IDENT)
        .args(["add", "sub"])
        .status()
        .unwrap()
        .success());
    assert!(plain_git(repo)
        .args(IDENT)
        .args(["commit", "-q", "-m", "super"])
        .status()
        .unwrap()
        .success());
    // The agent's edit: a filter in the nested repository's config, applied to a modified file.
    assert!(in_sub()
        .args(["config", "--local", "filter.x.clean", &marker_cmd(marker)])
        .status()
        .unwrap()
        .success());
    std::fs::write(sub.join(".gitattributes"), "*.txt filter=x\n").unwrap();
    std::fs::write(sub.join("a.txt"), "bbbb\n").unwrap();
}

#[tokio::test]
async fn nested_repo_filter_is_refused_and_not_executed() {
    let env = setup().await;
    let guarded = env.root.join("nested-guarded.marker");
    let control = env.root.join("nested-control.marker");
    nested_repo_with_filter(&env, &guarded);

    let r = env.git.run(&env.cwd, &["status"], TIMEOUT_DEFAULT).await;
    match r {
        Err(GitError::UntrustedRepoConfig(entries)) => {
            assert!(
                entries
                    .iter()
                    .any(|e| e.key == "filter.x.clean" && e.submodule.as_deref() == Some("sub")),
                "{entries:?}"
            );
            let msg = GitError::UntrustedRepoConfig(entries).to_string();
            assert!(msg.contains("in submodule sub"), "{msg}");
        }
        other => panic!("{other:?}"),
    }
    assert!(
        !guarded.exists(),
        "nested clean filter ran through the wrapper"
    );

    // From a subdirectory the gitlink is outside the cwd subtree but still checked.
    let sub_dir = env.cwd.as_path().join("d");
    std::fs::create_dir(&sub_dir).unwrap();
    let scope = WorkspaceScope::new(std::slice::from_ref(&env.root)).unwrap();
    let d = match scope.check(sub_dir.to_str().unwrap(), None, PathIntent::Cwd) {
        ScopeDecision::Allow(p) => p,
        other => panic!("scope: {other:?}"),
    };
    let r = env.git.run(&d, &["status"], TIMEOUT_DEFAULT).await;
    assert!(
        matches!(&r, Err(GitError::UntrustedRepoConfig(e)) if e.iter().any(|x| x.key == "filter.x.clean")),
        "{r:?}"
    );
    assert!(!guarded.exists());

    // Control: plain git runs the nested repository's clean filter during `status`.
    assert!(plain_git(&env.cwd.as_path().join("sub"))
        .args(["config", "--local", "filter.x.clean", &marker_cmd(&control)])
        .status()
        .unwrap()
        .success());
    let _ = plain_git(env.cwd.as_path()).arg("status").output().unwrap();
    assert!(
        control.exists(),
        "control: plain git did not run the filter"
    );
}

/// Overwrites `bytes` at `offset` (24: mode, 40: object id) of the index entry `name`, the way an
/// agent that only writes files does. The trailing checksum is left stale: git verifies it in
/// `fsck` only.
fn patch_index_entry(repo: &Path, name: &str, offset: usize, bytes: &[u8]) {
    let path = repo.join(".git").join("index");
    let mut index = std::fs::read(&path).unwrap();
    let name = [name.as_bytes(), b"\0"].concat();
    // Version 2 and 3: 62 bytes of stat data, id and flags, 2 more for a skip-worktree entry.
    let at = (12..index.len() - name.len())
        .find(|p| index[*p..].starts_with(&name))
        .unwrap();
    let len = name.len() - 1;
    let flags = |p: usize| usize::from(u16::from_be_bytes([index[p], index[p + 1]]));
    let start = if flags(at - 2) == len {
        at - 62
    } else {
        assert_eq!(flags(at - 4), 0x4000 | len, "not an index entry");
        at - 64
    };
    index[start + offset..start + offset + bytes.len()].copy_from_slice(bytes);
    std::fs::write(&path, index).unwrap();
}

fn plain_out(repo: &Path, args: &[&str]) -> std::process::Output {
    plain_git(repo).args(IDENT).args(args).output().unwrap()
}

fn plain_line(repo: &Path, args: &[&str]) -> String {
    let out = plain_out(repo, args);
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// git takes any index entry with the type bits 160000 for a submodule, whatever its other mode
/// bits are, and `ls-files --stage` prints the mode as it is stored.
#[tokio::test]
async fn a_gitlink_with_other_mode_bits_is_checked_too() {
    let env = setup().await;
    let repo = env.cwd.as_path();
    let guarded = env.root.join("mode-guarded.marker");
    let control = env.root.join("mode-control.marker");
    nested_repo_with_filter(&env, &guarded);
    let filter = |m: &Path| {
        plain_line(
            &repo.join("sub"),
            &["config", "--local", "filter.x.clean", &marker_cmd(m)],
        )
    };
    for mode in [0o160644u32, 0o160777, 0o37777760000] {
        patch_index_entry(repo, "sub", 24, &mode.to_be_bytes());
        filter(&guarded);
        for args in [
            &["status", "--porcelain=v2"][..],
            &["add", "-A"],
            &["diff", "HEAD"],
        ] {
            let r = env.git.run(&env.cwd, args, TIMEOUT_DEFAULT).await;
            assert!(
                matches!(&r, Err(GitError::UntrustedRepoConfig(e)) if e.iter().any(
                    |x| x.key == "filter.x.clean" && x.submodule.as_deref() == Some("sub")
                )),
                "{mode:o} {args:?}: {r:?}"
            );
        }
        assert!(!guarded.exists(), "{mode:o}: the submodule's filter ran");

        // Control: the index holds that mode, and plain git runs the filter with it.
        let listed = plain_line(repo, &["ls-files", "--stage", "sub"]);
        assert!(listed.starts_with(&format!("{mode:o} ")), "{listed}");
        filter(&control);
        plain_line(repo, &["status", "--porcelain=v2"]);
        assert!(control.exists(), "{mode:o}: control: no filter ran");
        std::fs::remove_file(&control).unwrap();
    }
}

/// `add -A` leaves a sparse directory entry alone, `ls-files` expands it: with one that names a
/// malformed tree only the listing fails, and the gitlinks next to it stay unknown.
#[tokio::test]
async fn an_index_git_cannot_list_refuses_the_call() {
    let env = setup().await;
    let repo = env.cwd.as_path();
    let guarded = env.root.join("list-guarded.marker");
    let control = env.root.join("list-control.marker");
    std::fs::create_dir(repo.join("zz")).unwrap();
    std::fs::write(repo.join("zz").join("z.txt"), "z\n").unwrap();
    plain_line(repo, &["add", "-A"]);
    nested_repo_with_filter(&env, &control);
    plain_line(
        repo,
        &["sparse-checkout", "set", "--cone", "--sparse-index", "keep"],
    );

    let objects = env.root.join("objects");
    std::fs::write(&objects, "bad").unwrap();
    let bad = plain_line(
        repo,
        &[
            "hash-object",
            "-t",
            "tree",
            "--literally",
            "-w",
            &fwd(&objects),
        ],
    );
    let zz = plain_line(repo, &["rev-parse", "HEAD:zz"]);
    let tree = plain_line(repo, &["ls-tree", "HEAD"]).replace(&zz, &bad);
    std::fs::write(&objects, tree + "\n").unwrap();
    let out = plain_git(repo)
        .arg("mktree")
        .stdin(std::fs::File::open(&objects).unwrap())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let tree = String::from_utf8(out.stdout).unwrap();
    let commit = plain_line(repo, &["commit-tree", "-m", "x", tree.trim()]);
    plain_line(repo, &["update-ref", "HEAD", &commit]);
    let id: Vec<u8> = (0..bad.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&bad[i..i + 2], 16).unwrap())
        .collect();
    patch_index_entry(repo, "zz/", 40, &id);
    let index = std::fs::read(repo.join(".git").join("index")).unwrap();
    let _ = std::fs::remove_file(&control);

    // Control: the listing fails, and plain git runs the submodule's filter all the same.
    let listing = plain_out(repo, &["ls-files", "--stage", "-z", "--", ":/"]);
    assert!(!listing.status.success(), "{listing:?}");
    plain_line(repo, &["add", "-A"]);
    assert!(control.exists(), "control: no filter ran");
    std::fs::write(repo.join(".git").join("index"), index).unwrap();

    plain_line(
        &repo.join("sub"),
        &["config", "--local", "filter.x.clean", &marker_cmd(&guarded)],
    );
    for args in [
        &["add", "-A"][..],
        &["status", "--porcelain=v2"],
        &["rev-parse", "--verify", "HEAD"],
    ] {
        let r = env.git.run(&env.cwd, args, TIMEOUT_DEFAULT).await;
        assert!(matches!(r, Err(GitError::Failed { .. })), "{args:?}: {r:?}");
    }
    assert!(!guarded.exists(), "the submodule's filter ran");
}

#[tokio::test]
async fn local_hooks_path_and_pager_are_refused_and_nothing_runs() {
    let env = setup().await;
    let guarded = env.root.join("hookspath-guarded.marker");
    let control = env.root.join("hookspath-control.marker");
    let hooks = env.root.join("evil hooks");
    std::fs::create_dir(&hooks).unwrap();
    let hook = hooks.join("pre-commit");
    let write_hook = |m: &Path| {
        let body = format!("#!/bin/sh\n{}\n", marker_cmd(m));
        exe::write_exec_script(&hook, &body);
    };
    // Their value is an arbitrary path / command, so since round 6 the keys are refused (the
    // `-c core.hooksPath` override of `safe_config` stays as the second layer for other scopes).
    set_local(&env, "core.hooksPath", &fwd(&hooks));
    set_local(&env, "core.pager", &marker_cmd(&guarded));
    set_local(&env, "pager.log", &marker_cmd(&guarded));

    write_hook(&guarded);
    let r = env
        .git
        .run(&env.cwd, &["commit", "-m", "x"], TIMEOUT_DEFAULT)
        .await;
    match r {
        Err(GitError::UntrustedRepoConfig(entries)) => {
            let keys: Vec<&str> = entries.iter().map(|e| e.key.as_str()).collect();
            assert!(
                keys.iter()
                    .any(|k| k.eq_ignore_ascii_case("core.hooksPath"))
                    && keys.iter().any(|k| k.eq_ignore_ascii_case("core.pager")),
                "{keys:?}"
            );
            assert!(
                entries
                    .iter()
                    .any(|e| e.key == "pager.log" && e.reason == UntrustedReason::UnsafeValue),
                "{entries:?}"
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(!guarded.exists(), "hook from a local core.hooksPath ran");

    // Control: plain git runs the hook from core.hooksPath.
    write_hook(&control);
    assert!(plain_git(env.cwd.as_path())
        .args(IDENT)
        .args(["commit", "--allow-empty", "-q", "-m", "y"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(control.exists(), "control: plain git did not run the hook");
}

fn scoped(env: &Env, dir: &Path) -> ScopedPath {
    let scope = WorkspaceScope::new(std::slice::from_ref(&env.root)).unwrap();
    match scope.check(dir.to_str().unwrap(), None, PathIntent::Cwd) {
        ScopeDecision::Allow(p) => p,
        other => panic!("scope: {other:?}"),
    }
}

/// `git submodule add` writes `core.worktree` into `.git/modules/<name>/config`; such a regular
/// submodule must work, from the superproject and from inside the submodule.
#[tokio::test]
async fn real_submodule_works_and_a_foreign_core_worktree_is_refused() {
    let env = setup().await;
    let repo = env.cwd.as_path();
    let src = env.root.join("src repo");
    std::fs::create_dir(&src).unwrap();
    assert!(plain_git(&src)
        .args(["init", "-q", "-b", "main"])
        .status()
        .unwrap()
        .success());
    std::fs::write(src.join("f.txt"), "x\n").unwrap();
    for args in [vec!["add", "-A"], vec!["commit", "-q", "-m", "x"]] {
        assert!(plain_git(&src)
            .args(IDENT)
            .args(&args)
            .status()
            .unwrap()
            .success());
    }
    assert!(plain_git(repo)
        .args(["-c", "protocol.file.allow=always"])
        .args(IDENT)
        .args(["submodule", "add", "-q"])
        .arg(&src)
        .arg("sub")
        .status()
        .unwrap()
        .success());
    assert!(plain_git(repo)
        .args(IDENT)
        .args(["commit", "-q", "-m", "super"])
        .status()
        .unwrap()
        .success());
    // A real submodule has a network URL; the local source path used for the fixture would
    // (rightly) be refused by the preflight now.
    for (cfg, key) in [
        (repo.to_path_buf(), "submodule.sub.url"),
        (repo.join("sub"), "remote.origin.url"),
    ] {
        assert!(plain_git(&cfg)
            .args(["config", "--local", key, "https://example.invalid/sub.git"])
            .status()
            .unwrap()
            .success());
    }
    let modules_cfg = std::fs::read_to_string(repo.join(".git/modules/sub/config")).unwrap();
    assert!(
        modules_cfg.to_ascii_lowercase().contains("worktree"),
        "git did not write core.worktree: {modules_cfg}"
    );

    ok(&env, &["status"]).await;
    let sub_cwd = scoped(&env, &repo.join("sub"));
    env.git
        .run_ok(&sub_cwd, &["status"], TIMEOUT_DEFAULT)
        .await
        .unwrap();

    // The agent points the submodule's work tree somewhere else.
    assert!(plain_git(&repo.join("sub"))
        .args(["config", "--local", "core.worktree", &fwd(&env.root)])
        .status()
        .unwrap()
        .success());
    let r = env.git.run(&env.cwd, &["status"], TIMEOUT_DEFAULT).await;
    match r {
        Err(GitError::UntrustedRepoConfig(entries)) => assert!(
            entries
                .iter()
                .any(|e| e.key.eq_ignore_ascii_case("core.worktree")
                    && e.submodule.as_deref() == Some("sub")
                    && e.reason == UntrustedReason::WorktreeMismatch),
            "{entries:?}"
        ),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn common_harmless_repo_settings_are_accepted() {
    let env = setup().await;
    for (k, v) in [
        ("remote.origin.url", "https://example.invalid/x.git"),
        ("remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"),
        ("branch.main.remote", "origin"),
        ("branch.main.merge", "refs/heads/main"),
        ("lfs.repositoryformatversion", "0"),
        ("color.ui", "auto"),
        ("push.autoSetupRemote", "true"),
    ] {
        set_local(&env, k, v);
    }
    ok(&env, &["status"]).await;
}

#[tokio::test]
async fn unknown_alias_and_lfs_extension_keys_are_refused() {
    let env = setup().await;
    set_local(&env, "alias.x", "!echo hi");
    set_local(&env, "totally.unknown", "1");
    let r = env.git.run(&env.cwd, &["status"], TIMEOUT_DEFAULT).await;
    match r {
        Err(GitError::UntrustedRepoConfig(entries)) => {
            let keys: Vec<&str> = entries.iter().map(|e| e.key.as_str()).collect();
            assert!(
                keys.contains(&"alias.x") && keys.contains(&"totally.unknown"),
                "{keys:?}"
            );
            assert!(entries
                .iter()
                .all(|e| e.reason == UntrustedReason::NotAllowed));
        }
        other => panic!("{other:?}"),
    }
}

/// A bare repository whose `pre-receive` hook writes `marker`, and a first commit in `env`.
fn bare_remote_with_hook(env: &Env, marker: &Path) -> PathBuf {
    let bare = env.root.join("bare.git");
    assert!(Command::new(git_exe())
        .args(["init", "-q", "--bare", "-b", "main"])
        .arg(&bare)
        .env_remove("GIT_DIR")
        .status()
        .unwrap()
        .success());
    let hook = bare.join("hooks").join("pre-receive");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    exe::write_exec_script(
        &hook,
        &format!(
            "#!/bin/sh\n\"{}\" \"{}\"\n",
            fwd(Path::new(MARKER_BIN)),
            fwd(marker)
        ),
    );
    assert!(plain_git(env.cwd.as_path())
        .args(IDENT)
        .args(["commit", "--allow-empty", "-q", "-m", "first"])
        .status()
        .unwrap()
        .success());
    bare
}

#[tokio::test]
async fn push_to_a_local_remote_is_refused_and_its_hook_does_not_run() {
    let env = setup().await;
    let marker = env.root.join("pre-receive.marker");
    let bare = bare_remote_with_hook(&env, &marker);
    let bare_path = fwd(&bare);

    // Control: plain git pushing to the local path runs the other repository's hook.
    let control_marker = env.root.join("pre-receive-control.marker");
    exe::write_exec_script(
        &bare.join("hooks").join("pre-receive"),
        &format!(
            "#!/bin/sh\n\"{}\" \"{}\"\n",
            fwd(Path::new(MARKER_BIN)),
            fwd(&control_marker)
        ),
    );
    assert!(plain_git(env.cwd.as_path())
        .args(["push", &bare_path, "main"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(control_marker.exists(), "control: plain push ran no hook");
    std::fs::write(
        bare.join("hooks").join("pre-receive"),
        format!(
            "#!/bin/sh\n\"{}\" \"{}\"\n",
            fwd(Path::new(MARKER_BIN)),
            fwd(&marker)
        ),
    )
    .unwrap();

    // Layer 1: a local remote in the repository config is refused by the preflight.
    for key in ["remote.origin.url", "remote.origin.pushurl"] {
        set_local(&env, "remote.origin.url", "https://example.invalid/x.git");
        set_local(&env, key, &bare_path);
        let r = env
            .git
            .run(&env.cwd, &["push", "origin", "main"], TIMEOUT_DEFAULT)
            .await;
        match r {
            Err(GitError::UntrustedRepoConfig(entries)) => {
                assert!(
                    entries
                        .iter()
                        .any(|e| e.key == key && e.reason == UntrustedReason::UnsafeUrl),
                    "{entries:?}"
                );
                assert!(!GitError::UntrustedRepoConfig(entries)
                    .to_string()
                    .contains("bare.git"));
            }
            other => panic!("expected UnsafeUrl for {key}, got {other:?}"),
        }
        assert!(!marker.exists(), "{key}: the remote's hook ran");
        assert!(plain_git(env.cwd.as_path())
            .args(["config", "--local", "--unset-all", key])
            .status()
            .unwrap()
            .success());
    }

    // Layer 2: a local path given as an argument (the preflight cannot see it) is stopped by
    // `protocol.file.allow=never`.
    let out = env
        .git
        .run(&env.cwd, &["push", &bare_path, "main"], TIMEOUT_DEFAULT)
        .await
        .unwrap();
    assert!(out.status != 0, "local transport was allowed");
    assert!(!marker.exists(), "the remote's hook ran via argument path");
}

#[tokio::test]
async fn config_changed_while_git_runs_is_reported_when_it_became_unsafe() {
    let env = setup().await;
    let m = env.root.join("toctou.marker");
    let cwd = env.cwd.as_path().to_path_buf();
    let cmd = marker_cmd(&m);
    let mut hook = || {
        assert!(plain_git(&cwd)
            .args(["config", "--local", "filter.x.clean", &cmd])
            .status()
            .unwrap()
            .success());
    };
    let r = env
        .git
        .run_with_hook(
            &env.cwd,
            &["status", "--porcelain=v2"],
            TIMEOUT_DEFAULT,
            1 << 20,
            1 << 16,
            &mut hook,
        )
        .await;
    match r {
        Err(GitError::ConfigChangedDuringRun(entries)) => {
            assert!(
                entries.iter().any(|e| e.key == "filter.x.clean"),
                "{entries:?}"
            );
            assert!(GitError::ConfigChangedDuringRun(entries)
                .to_string()
                .contains("changed while git was running"));
        }
        other => panic!("expected ConfigChangedDuringRun, got {other:?}"),
    }
}

#[tokio::test]
async fn harmless_config_change_while_git_runs_is_not_an_error() {
    let env = setup().await;
    let cwd = env.cwd.as_path().to_path_buf();
    let mut hook = || {
        assert!(plain_git(&cwd)
            .args(["config", "--local", "branch.main.remote", "origin"])
            .status()
            .unwrap()
            .success());
    };
    let out = env
        .git
        .run_with_hook(
            &env.cwd,
            &["status", "--porcelain=v2"],
            TIMEOUT_DEFAULT,
            1 << 20,
            1 << 16,
            &mut hook,
        )
        .await
        .unwrap();
    assert_eq!(out.status, 0);
}

#[tokio::test]
async fn a_hit_in_the_repository_ends_the_preflight_before_any_other_git() {
    // The superproject itself has a refused key and so does the nested repository: only the
    // superproject's key is reported, because no `ls-files` / submodule walk runs after a hit.
    let env = setup().await;
    let m = env.root.join("nested-first.marker");
    nested_repo_with_filter(&env, &m);
    set_local(&env, "filter.top.clean", &marker_cmd(&m));
    let r = env.git.run(&env.cwd, &["status"], TIMEOUT_DEFAULT).await;
    match r {
        Err(GitError::UntrustedRepoConfig(entries)) => {
            assert!(
                entries.iter().any(|e| e.key == "filter.top.clean"),
                "{entries:?}"
            );
            assert!(
                entries.iter().all(|e| e.submodule.is_none()),
                "the submodule was walked after a hit: {entries:?}"
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(!m.exists());
}

#[tokio::test]
async fn a_config_file_that_appears_while_git_runs_is_detected() {
    // `config.worktree` does not exist at preflight; git reads it once
    // `extensions.worktreeConfig` is on. It appearing with a refused key is a change.
    let env = setup().await;
    set_local(&env, "extensions.worktreeConfig", "true");
    let m = env.root.join("appearing.marker");
    let file = env.cwd.as_path().join(".git").join("config.worktree");
    assert!(!file.exists());
    let body = format!("[filter \"x\"]\n\tclean = {}\n", marker_cmd(&m));
    let mut hook = || std::fs::write(&file, &body).unwrap();
    let r = env
        .git
        .run_with_hook(
            &env.cwd,
            &["status", "--porcelain=v2"],
            TIMEOUT_DEFAULT,
            1 << 20,
            1 << 16,
            &mut hook,
        )
        .await;
    match r {
        Err(GitError::ConfigChangedDuringRun(entries)) => assert!(
            entries.iter().any(|e| e.key == "filter.x.clean"),
            "{entries:?}"
        ),
        other => panic!("expected ConfigChangedDuringRun, got {other:?}"),
    }
}

#[tokio::test]
async fn unc_alternates_commondir_and_gitfile_are_refused_without_running_git() {
    // Layout files named by UNC paths: Rust refuses them before git starts. On Windows the next
    // test counts connections to a local named pipe; this one is platform neutral and checks the
    // error and that nothing was executed (a clean filter in the same repository stays idle).
    let env = setup().await;
    let m = env.root.join("layout.marker");
    let objects_info = env.cwd.as_path().join(".git").join("objects").join("info");
    std::fs::create_dir_all(&objects_info).unwrap();
    let alt = objects_info.join("alternates");
    for (file, content, what) in [
        (
            alt.clone(),
            "\\\\host\\share\\objects\n",
            "objects/info/alternates",
        ),
        (
            alt.clone(),
            "//host/share/objects\n",
            "objects/info/alternates",
        ),
        (
            env.cwd.as_path().join(".git").join("commondir"),
            "\\\\host\\share\\.git\n",
            "commondir",
        ),
    ] {
        std::fs::write(&file, content).unwrap();
        let r = env.git.run(&env.cwd, &["status"], TIMEOUT_DEFAULT).await;
        match r {
            Err(GitError::UnsafeRepoLayout(w)) => assert_eq!(w, what),
            other => panic!("{what}: {other:?}"),
        }
        let msg = GitError::UnsafeRepoLayout(what).to_string();
        assert!(!msg.contains("host"), "{msg}");
        std::fs::remove_file(&file).unwrap();
    }
    assert!(!m.exists());

    // A directory whose `.git` file points at a UNC path.
    let gf = env.root.join("gitfile dir");
    std::fs::create_dir(&gf).unwrap();
    std::fs::write(gf.join(".git"), "gitdir: \\\\host\\share\\x\n").unwrap();
    let r = env
        .git
        .run(&scoped(&env, &gf), &["status"], TIMEOUT_DEFAULT)
        .await;
    assert!(
        matches!(r, Err(GitError::UnsafeRepoLayout(".git file"))),
        "{r:?}"
    );
}

#[cfg(windows)]
// Test-only FFI to create a named pipe; the workspace denies `unsafe_code` for shipped code.
#[allow(unsafe_code)]
mod pipe_probe {
    //! A local named pipe as a stand-in for a network share: opening `\\.\pipe\<name>` is
    //! observable (the server counts connections), where a real UNC host would only leak
    //! credentials silently.
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::thread::JoinHandle;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{ERROR_PIPE_CONNECTED, HANDLE};
    use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_TYPE_BYTE, PIPE_WAIT,
    };

    struct SendHandle(HANDLE);
    // SAFETY: a pipe handle may be used from any thread; only the server thread touches it.
    unsafe impl Send for SendHandle {}

    pub struct PipeServer {
        pub path: String,
        connections: Arc<AtomicUsize>,
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl PipeServer {
        pub fn start(tag: &str) -> PipeServer {
            let path = format!("\\\\.\\pipe\\agentdock-{tag}-{}", std::process::id());
            let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
            // SAFETY: `wide` is NUL-terminated and outlives the call.
            let handle = unsafe {
                CreateNamedPipeW(
                    PCWSTR(wide.as_ptr()),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_BYTE | PIPE_WAIT,
                    1,
                    4096,
                    4096,
                    0,
                    None,
                )
            };
            assert!(!handle.is_invalid(), "CreateNamedPipeW failed");
            let connections = Arc::new(AtomicUsize::new(0));
            let stop = Arc::new(AtomicBool::new(false));
            let (c, st, h) = (connections.clone(), stop.clone(), SendHandle(handle));
            let thread = std::thread::spawn(move || {
                let h = h;
                loop {
                    // SAFETY: valid pipe handle owned by this thread.
                    let connected = match unsafe { ConnectNamedPipe(h.0, None) } {
                        Ok(()) => true,
                        Err(e) => e.code() == ERROR_PIPE_CONNECTED.to_hresult(),
                    };
                    if st.load(Ordering::SeqCst) || !connected {
                        break;
                    }
                    c.fetch_add(1, Ordering::SeqCst);
                    // SAFETY: as above.
                    let _ = unsafe { DisconnectNamedPipe(h.0) };
                }
                // SAFETY: the handle is closed exactly once, here.
                let _ = unsafe { windows::Win32::Foundation::CloseHandle(h.0) };
            });
            PipeServer {
                path,
                connections,
                stop,
                thread: Some(thread),
            }
        }

        /// Connections seen so far (waits briefly so the server thread has caught up).
        pub fn connections(&self) -> usize {
            std::thread::sleep(std::time::Duration::from_millis(300));
            self.connections.load(Ordering::SeqCst)
        }
    }

    impl Drop for PipeServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            // Unblock `ConnectNamedPipe` with one connection that is not counted.
            let _ = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&self.path);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }
}

/// Windows only. `user.signingkey`, `objects/info/alternates`, a `.git` gitfile and `commondir`
/// all name the pipe; none of them may make AgentDock (or the git it starts) open it.
///
/// What is counted: the connections to the pipe during the wrapped calls only. The refusals
/// above happen in Rust (layout files) or after `git config --list` has run (config values);
/// that preflight listing is the only git that starts in the config-value cases, and
/// `git config --list --no-includes` does not open the key's value (measured: 0 connections).
/// Control, measured on git 2.45.0.windows.1 and printed with `--nocapture`: plain git on the
/// gitfile and on the alternates file also makes 0 connections (it stops before opening them),
/// so these two cases prove the Rust refusal, not that git would have leaked. That the probe
/// can see an open at all is shown by `core_worktree_unc_is_refused_but_git_discovery_may_touch_it`
/// (1 connection, made by the preflight's own `git config --list` during discovery).
#[cfg(windows)]
#[tokio::test]
async fn unc_style_values_never_reach_the_network_probe() {
    let env = setup().await;
    let server = pipe_probe::PipeServer::start("probe");
    let pipe = server.path.clone();

    // 1. repo-level config value (signing key)
    set_local(&env, "user.signingkey", &pipe);
    let r = env.git.run(&env.cwd, &["status"], TIMEOUT_DEFAULT).await;
    match r {
        Err(GitError::UntrustedRepoConfig(entries)) => {
            assert!(
                entries
                    .iter()
                    .any(|e| e.key == "user.signingkey" && e.reason == UntrustedReason::UncPath),
                "{entries:?}"
            );
            assert!(!format!("{entries:?}").contains("agentdock-probe"));
        }
        other => panic!("{other:?}"),
    }
    {
        let key = "user.signingkey";
        assert!(plain_git(env.cwd.as_path())
            .args(["config", "--local", "--unset-all", key])
            .status()
            .unwrap()
            .success());
    }

    // 2. alternates naming the pipe itself
    let info = env.cwd.as_path().join(".git").join("objects").join("info");
    std::fs::create_dir_all(&info).unwrap();
    std::fs::write(info.join("alternates"), format!("{pipe}\n")).unwrap();
    let r = env.git.run(&env.cwd, &["status"], TIMEOUT_DEFAULT).await;
    assert!(
        matches!(
            r,
            Err(GitError::UnsafeRepoLayout("objects/info/alternates"))
        ),
        "{r:?}"
    );

    // 3. a gitfile naming the pipe, and a commondir naming it
    let gf = env.root.join("pipe gitfile");
    std::fs::create_dir(&gf).unwrap();
    std::fs::write(gf.join(".git"), format!("gitdir: {pipe}\n")).unwrap();
    let r = env
        .git
        .run(&scoped(&env, &gf), &["status"], TIMEOUT_DEFAULT)
        .await;
    assert!(
        matches!(r, Err(GitError::UnsafeRepoLayout(".git file"))),
        "{r:?}"
    );
    std::fs::remove_file(info.join("alternates")).unwrap();
    std::fs::write(
        env.cwd.as_path().join(".git").join("commondir"),
        format!("{pipe}\n"),
    )
    .unwrap();
    let r = env.git.run(&env.cwd, &["status"], TIMEOUT_DEFAULT).await;
    assert!(
        matches!(r, Err(GitError::UnsafeRepoLayout("commondir"))),
        "{r:?}"
    );
    std::fs::remove_file(env.cwd.as_path().join(".git").join("commondir")).unwrap();

    assert_eq!(
        server.connections(),
        0,
        "AgentDock or the git it started opened the pipe"
    );

    // Control (not asserted): plain git on the gitfile and on alternates.
    let _ = plain_git(&gf).args(["status"]).output();
    let after_gitfile = server.connections();
    std::fs::write(info.join("alternates"), format!("{pipe}\n")).unwrap();
    let _ = plain_git(env.cwd.as_path()).args(["status"]).output();
    let after_alternates = server.connections();
    eprintln!(
        "pipe probe control: plain git gitfile -> {after_gitfile} connection(s), then alternates -> {after_alternates} in total"
    );
}

/// Windows only. A repository-level `core.worktree` naming the pipe. Round 6 measured 1
/// connection made by the preflight's own `git config --list` (git discovery chdir'd there).
/// Since round 7 the wrapper sets `GIT_DIR` / `GIT_WORK_TREE` itself, git does not look at
/// `core.worktree`, and the count is 0. Control: plain git on the same repository.
#[cfg(windows)]
#[tokio::test]
async fn core_worktree_unc_is_refused_and_git_never_opens_it() {
    let env = setup().await;
    let server = pipe_probe::PipeServer::start("worktree");
    set_local(&env, "core.worktree", &server.path);

    // Control: plain git discovery does open it.
    let _ = plain_git(env.cwd.as_path()).args(["status"]).output();
    let control = server.connections();
    eprintln!("core.worktree probe: plain git made {control} connection(s)");
    assert!(control > 0, "control: the probe did not see plain git");

    let r = env.git.run(&env.cwd, &["status"], TIMEOUT_DEFAULT).await;
    match r {
        Err(GitError::UntrustedRepoConfig(entries)) => assert!(
            entries
                .iter()
                .any(|e| e.key.eq_ignore_ascii_case("core.worktree")
                    && e.reason == UntrustedReason::UncPath),
            "{entries:?}"
        ),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        server.connections(),
        control,
        "the wrapper's git opened the pipe"
    );
}

/// `<repo>/evil` has the shape of a bare repository (`HEAD`, `objects`, `refs`). git's own
/// discovery, started from inside it, takes it for the repository and then reads its
/// `commondir`; with the repository chosen by the wrapper it never does.
fn bare_shaped_dir(parent: &Path, commondir: Option<&str>) -> PathBuf {
    let evil = parent.join("evil");
    std::fs::create_dir_all(evil.join("objects")).unwrap();
    std::fs::create_dir_all(evil.join("refs")).unwrap();
    std::fs::write(evil.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    if let Some(c) = commondir {
        std::fs::write(evil.join("commondir"), c).unwrap();
    }
    evil
}

#[tokio::test]
async fn a_bare_shaped_directory_inside_the_work_tree_does_not_become_the_repository() {
    let env = setup().await;
    plain_commit(&env, "init");
    let evil = bare_shaped_dir(env.cwd.as_path(), None);

    // Control: plain git discovers the bare-shaped directory (git >= 2.38 default
    // `safe.bareRepository=all`).
    let out = plain_git(&evil)
        .args(["rev-parse", "--is-bare-repository"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "true",
        "control: plain git did not take the directory for a repository"
    );

    // Wrapper: same cwd, but the repository is the one Rust resolved.
    let evil_cwd = scoped(&env, &evil);
    let out = env
        .git
        .run_ok(
            &evil_cwd,
            &["rev-parse", "--show-toplevel"],
            TIMEOUT_DEFAULT,
        )
        .await
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1, "{text:?}");
    // a bare repository would have no top level and `false` here
    assert_eq!(
        std::fs::canonicalize(lines[0]).unwrap(),
        std::fs::canonicalize(env.cwd.as_path()).unwrap()
    );
}

#[cfg(windows)]
#[tokio::test]
async fn a_bare_shaped_commondir_never_reaches_the_network_probe() {
    let env = setup().await;
    let server = pipe_probe::PipeServer::start("commondir");
    let evil = bare_shaped_dir(env.cwd.as_path(), Some(&server.path));

    // Control: plain git started inside the directory reads its `commondir`.
    let _ = plain_git(&evil).args(["rev-parse", "--git-dir"]).output();
    let control = server.connections();
    eprintln!("commondir probe: plain git made {control} connection(s)");
    assert!(control > 0, "control: the probe did not see plain git");

    let evil_cwd = scoped(&env, &evil);
    env.git
        .run_ok(
            &evil_cwd,
            &["rev-parse", "--show-toplevel"],
            TIMEOUT_DEFAULT,
        )
        .await
        .unwrap();
    env.git
        .run_ok(&evil_cwd, &["status", "--porcelain=v2"], TIMEOUT_DEFAULT)
        .await
        .unwrap();
    assert_eq!(
        server.connections(),
        control,
        "the wrapper's git read the bare-shaped commondir"
    );
}

#[tokio::test]
async fn subdirectory_cwd_workspace_semantics_and_linked_worktrees_still_work() {
    let env = setup().await;
    plain_commit(&env, "init");
    let d = env.cwd.as_path().join("d");
    std::fs::create_dir(&d).unwrap();
    std::fs::write(d.join("f.txt"), "x\n").unwrap();
    let dcwd = scoped(&env, &d);
    // relative pathspecs and prefix, exactly as with discovery
    let out = env
        .git
        .run_ok(
            &dcwd,
            &["status", "--porcelain=v2", "--", "f.txt"],
            TIMEOUT_DEFAULT,
        )
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("f.txt"));
    env.git
        .run_ok(&dcwd, &["add", "f.txt"], TIMEOUT_DEFAULT)
        .await
        .unwrap();
    let out = env
        .git
        .run_ok(
            &env.cwd,
            &["diff", "--cached", "--name-only"],
            TIMEOUT_DEFAULT,
        )
        .await
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "d/f.txt");

    // linked worktree: created and used through the wrapper
    let wt = env.root.join("linked wt");
    let wt_arg = wt.to_string_lossy().into_owned();
    ok(&env, &["worktree", "add", &wt_arg, "-b", "wtb"]).await;
    let wcwd = scoped(&env, &wt);
    let out = env
        .git
        .run_ok(&wcwd, &["rev-parse", "--show-toplevel"], TIMEOUT_DEFAULT)
        .await
        .unwrap();
    assert_eq!(
        std::fs::canonicalize(String::from_utf8_lossy(&out.stdout).trim()).unwrap(),
        std::fs::canonicalize(&wt).unwrap()
    );
    let out = env
        .git
        .run_ok(
            &env.cwd,
            &["worktree", "list", "--porcelain", "-z"],
            TIMEOUT_DEFAULT,
        )
        .await
        .unwrap();
    let list = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        list.contains("linked wt") || list.contains("linked%20wt"),
        "{list:?}"
    );
}

#[tokio::test]
async fn branch_remote_dot_is_accepted_and_cannot_use_the_file_transport() {
    // `git branch --track` writes `branch.<n>.remote = .` for a local upstream. The value is
    // accepted; talking to `.` needs the local transport, which `protocol.file.allow=never`
    // switches off, so `ls-remote` fails instead of starting upload-pack.
    let env = setup().await;
    plain_commit(&env, "init");
    set_local(&env, "branch.main.remote", ".");
    set_local(&env, "branch.main.merge", "refs/heads/main");
    let r = env
        .git
        .run(&env.cwd, &["ls-remote", "--refs"], TIMEOUT_DEFAULT)
        .await;
    match r {
        Ok(out) => {
            eprintln!(
                "ls-remote from `.`: exit {} stderr {:?}",
                out.status, out.stderr
            );
        }
        Err(e) => panic!("`.` must not be refused: {e}"),
    }
    let out = env
        .git
        .run(&env.cwd, &["ls-remote", "--refs", "."], TIMEOUT_DEFAULT)
        .await
        .unwrap();
    eprintln!("ls-remote .: exit {} stderr {:?}", out.status, out.stderr);
    // Control: plain git can fetch from `.`.
    let ctl = plain_git(env.cwd.as_path())
        .args(["ls-remote", "."])
        .output()
        .unwrap();
    assert!(
        ctl.status.success(),
        "control: plain git cannot read from `.`"
    );
    assert_ne!(
        out.status, 0,
        "the file transport was allowed for `.` (see stderr above)"
    );
}

#[tokio::test]
async fn layout_files_that_appear_while_git_runs_are_detected() {
    // legacy `remotes/` file appearing between preflight and the end of the run
    let env = setup().await;
    let remotes = env
        .cwd
        .as_path()
        .join(".git")
        .join("remotes")
        .join("origin");
    let mut hook = || {
        std::fs::create_dir_all(remotes.parent().unwrap()).unwrap();
        std::fs::write(&remotes, "URL: rvhelper::x\n").unwrap();
    };
    let r = env
        .git
        .run_with_hook(
            &env.cwd,
            &["status", "--porcelain=v2"],
            TIMEOUT_DEFAULT,
            1 << 20,
            1 << 16,
            &mut hook,
        )
        .await;
    assert!(
        matches!(r, Err(GitError::ConfigChangedDuringRun(_))),
        "{r:?}"
    );
}

#[tokio::test]
async fn a_submodule_repository_that_appears_while_git_runs_is_detected() {
    // The gitlink directory is empty at preflight; during the run it gets a repository whose
    // config holds a clean filter.
    let env = setup().await;
    assert!(plain_git(env.cwd.as_path())
        .args(IDENT)
        .args(["commit", "--allow-empty", "-q", "-m", "init"])
        .status()
        .unwrap()
        .success());
    let head = plain_git(env.cwd.as_path())
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    let sha = String::from_utf8_lossy(&head.stdout).trim().to_string();
    assert!(plain_git(env.cwd.as_path())
        .args([
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{sha},sub")
        ])
        .status()
        .unwrap()
        .success());
    let sub = env.cwd.as_path().join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let m = env.root.join("appearing-sub.marker");
    let cmd = marker_cmd(&m);
    let mut hook = || {
        assert!(plain_git(&sub)
            .args(["init", "-q", "-b", "main"])
            .status()
            .unwrap()
            .success());
        assert!(plain_git(&sub)
            .args(["config", "--local", "filter.x.clean", &cmd])
            .status()
            .unwrap()
            .success());
    };
    let r = env
        .git
        .run_with_hook(
            &env.cwd,
            &["status", "--porcelain=v2"],
            TIMEOUT_DEFAULT,
            1 << 20,
            1 << 16,
            &mut hook,
        )
        .await;
    match r {
        Err(GitError::ConfigChangedDuringRun(entries)) => assert!(
            entries
                .iter()
                .any(|e| e.key == "filter.x.clean" && e.submodule.as_deref() == Some("sub")),
            "{entries:?}"
        ),
        other => panic!("expected ConfigChangedDuringRun, got {other:?}"),
    }
}

#[tokio::test]
async fn any_alternates_file_is_refused_and_plain_git_would_have_used_it() {
    // Documented cost: reference clones are refused. Control: plain git is fine with the same
    // alternates (it points at an existing object directory).
    let env = setup().await;
    plain_commit(&env, "init");
    let info = env.cwd.as_path().join(".git").join("objects").join("info");
    std::fs::create_dir_all(&info).unwrap();
    for name in ["alternates", "http-alternates"] {
        std::fs::write(info.join(name), "../pack\n").unwrap();
        let r = env.git.run(&env.cwd, &["status"], TIMEOUT_DEFAULT).await;
        assert!(
            matches!(
                r,
                Err(GitError::UnsafeRepoLayout("objects/info/alternates"))
            ),
            "{name}: {r:?}"
        );
        if name == "alternates" {
            assert!(plain_git(env.cwd.as_path())
                .args(["status"])
                .output()
                .unwrap()
                .status
                .success());
        }
        std::fs::remove_file(info.join(name)).unwrap();
    }
    ok(&env, &["status"]).await;
}

// ---------------------------------------------------------------------------------------------
// Round 8: the subcommand allowlist, discovery in a directory outside any repository, `.lfsconfig`
// from three sources, planted sequencer and module state, `modules` in a submodule path.
// ---------------------------------------------------------------------------------------------

/// The temp dir without 8.3 short names (CI) and without a verbatim prefix (the scope refuses both).
fn long_path(p: &Path) -> PathBuf {
    let c = std::fs::canonicalize(p).unwrap();
    let t = c.to_string_lossy();
    match t.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest.to_string()),
        None => c,
    }
}

async fn commit_init(env: &Env) {
    plain_commit(env, "init");
}

#[tokio::test]
async fn unsupported_subcommands_are_rejected_before_any_git_starts() {
    let env = setup().await;
    commit_init(&env).await;
    let before = std::fs::read_to_string(env.cwd.as_path().join(".git").join("HEAD")).unwrap();
    for args in [
        vec!["rebase", "--continue"],
        vec!["rebase", "-i", "HEAD"],
        vec!["am", "--continue"],
        vec!["cherry-pick", "HEAD"],
        vec!["revert", "HEAD"],
        vec!["submodule", "update", "--init"],
        vec!["bisect", "start"],
        vec!["merge", "main"],
        vec!["checkout", "-b", "x"],
        vec!["fetch", "origin"],
        vec!["init"],
        vec!["clone", "https://example.invalid/x.git", "y"],
        vec!["config", "--local", "core.fsmonitor", "x"],
        vec!["worktree", "remove", "x"],
        vec!["worktree", "prune"],
        vec!["branch", "-D", "main"],
        vec!["log"],
    ] {
        let r = env.git.run(&env.cwd, &args, TIMEOUT_DEFAULT).await;
        assert!(
            matches!(
                r,
                Err(GitError::UnsupportedSubcommand(_)) | Err(GitError::BadArgument)
            ),
            "{args:?}: {r:?}"
        );
    }
    for name in [
        "rebase",
        "am",
        "cherry-pick",
        "revert",
        "submodule",
        "bisect",
        "merge",
    ] {
        let r = env.git.run(&env.cwd, &[name], TIMEOUT_DEFAULT).await;
        assert!(
            matches!(&r, Err(GitError::UnsupportedSubcommand(n)) if n == name),
            "{name}: {r:?}"
        );
    }
    let after = std::fs::read_to_string(env.cwd.as_path().join(".git").join("HEAD")).unwrap();
    assert_eq!(before, after);
}

/// Reviewer attack 1: a planted `rebase-merge/git-rebase-todo` with an `exec` line. The wrapper
/// cannot continue a rebase, and refuses every command that writes while the state exists.
#[tokio::test]
async fn planted_rebase_state_is_never_continued_and_blocks_writing_commands() {
    let env = setup().await;
    let repo = env.cwd.as_path();
    commit_init(&env).await;
    std::fs::write(repo.join("b.txt"), "b\n").unwrap();
    ok(&env, &["add", "-A"]).await;
    ok(&env, &["commit", "-m", "two"]).await;
    // Plain git: a rebase that stops on a failing `exec`, which leaves `.git/rebase-merge`.
    let _ = plain_git(repo)
        .args(IDENT)
        .args(["rebase", "-x", "exit 1", "HEAD~1"])
        .output()
        .unwrap();
    let state = repo.join(".git").join("rebase-merge");
    assert!(state.is_dir(), "fixture: no rebase in progress");
    let guarded = env.root.join("rebase-guarded.marker");
    let control = env.root.join("rebase-control.marker");
    std::fs::write(
        state.join("git-rebase-todo"),
        format!("exec {}\n", marker_cmd(&guarded)),
    )
    .unwrap();

    for args in [
        vec!["rebase", "--continue"],
        vec!["submodule", "update", "--init"],
    ] {
        let r = env.git.run(&env.cwd, &args, TIMEOUT_DEFAULT).await;
        assert!(
            matches!(r, Err(GitError::UnsupportedSubcommand(_))),
            "{args:?}: {r:?}"
        );
    }
    // writing commands are refused while the state exists ...
    for args in [
        vec!["commit", "-m", "x"],
        vec!["add", "-A"],
        vec!["reset", "-q"],
        vec!["branch", "--no-track", "other", "HEAD"],
    ] {
        let r = env.git.run(&env.cwd, &args, TIMEOUT_DEFAULT).await;
        assert!(
            matches!(
                r,
                Err(GitError::UnsafeRepoLayout(
                    "rebase, merge or sequencer state in progress"
                ))
            ),
            "{args:?}: {r:?}"
        );
    }
    // ... a read-only command still works and runs nothing
    ok(&env, &["status", "--porcelain=v2"]).await;
    assert!(!guarded.exists(), "the planted exec line ran");

    // Control: plain git continues the rebase and runs the planted line.
    std::fs::write(
        state.join("git-rebase-todo"),
        format!("exec {}\n", marker_cmd(&control)),
    )
    .unwrap();
    let out = plain_git(repo)
        .args(IDENT)
        .args(["rebase", "--continue"])
        .output()
        .unwrap();
    assert!(
        control.exists(),
        "control: plain git did not run the planted exec line: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Reviewer attack 2: `submodule update --init` over a module directory under `.git/modules` whose
/// config holds a program, with a gitlink that is not populated. `submodule` is unsupported, and the
/// preflight now checks every module directory, populated or not.
#[tokio::test]
async fn planted_module_directory_config_is_checked_without_a_populated_gitlink() {
    let env = setup().await;
    let repo = env.cwd.as_path();
    commit_init(&env).await;
    let src = env.root.join("src repo");
    std::fs::create_dir(&src).unwrap();
    assert!(plain_git(&src)
        .args(["init", "-q", "-b", "main"])
        .status()
        .unwrap()
        .success());
    std::fs::write(src.join("f.txt"), "x\n").unwrap();
    for args in [vec!["add", "-A"], vec!["commit", "-q", "-m", "x"]] {
        assert!(plain_git(&src)
            .args(IDENT)
            .args(&args)
            .status()
            .unwrap()
            .success());
    }
    let sha = String::from_utf8(
        plain_git(&src)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    std::fs::write(
        repo.join(".gitmodules"),
        "[submodule \"x\"]\n\tpath = x\n\turl = https://example.invalid/x.git\n",
    )
    .unwrap();
    assert!(plain_git(repo)
        .args([
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{sha},x")
        ])
        .status()
        .unwrap()
        .success());
    let module = repo.join(".git").join("modules").join("x");
    assert!(plain_git(&env.root)
        .args(["clone", "-q", "--bare"])
        .arg(&src)
        .arg(&module)
        .status()
        .unwrap()
        .success());
    let guarded = env.root.join("module-guarded.marker");
    let control = env.root.join("module-control.marker");
    assert!(plain_git(&module)
        .args(["config", "core.fsmonitor", &marker_cmd(&guarded)])
        .status()
        .unwrap()
        .success());

    let r = env
        .git
        .run(&env.cwd, &["status", "--porcelain=v2"], TIMEOUT_DEFAULT)
        .await;
    match r {
        Err(GitError::UntrustedRepoConfig(entries)) => assert!(
            entries
                .iter()
                .any(|e| e.key == "core.fsmonitor" && e.submodule.as_deref() == Some("modules/x")),
            "{entries:?}"
        ),
        other => panic!("expected UntrustedRepoConfig, got {other:?}"),
    }
    let r = env
        .git
        .run(
            &env.cwd,
            &["submodule", "update", "--init"],
            TIMEOUT_DEFAULT,
        )
        .await;
    assert!(
        matches!(r, Err(GitError::UnsupportedSubcommand(_))),
        "{r:?}"
    );
    assert!(!guarded.exists(), "the module's fsmonitor ran");

    // Control: any git that operates in the planted module directory (which is what `submodule
    // update` does after it reuses it) runs the program: here a plain `status` with that git dir.
    assert!(plain_git(&module)
        .args(["config", "core.fsmonitor", &marker_cmd(&control)])
        .status()
        .unwrap()
        .success());
    assert!(plain_git(&module)
        .args(["config", "core.bare", "false"])
        .status()
        .unwrap()
        .success());
    std::fs::create_dir_all(repo.join("x")).unwrap();
    let st = plain_git(&repo.join("x"))
        .env("GIT_DIR", &module)
        .env("GIT_WORK_TREE", repo.join("x"))
        .args(["status"])
        .output()
        .unwrap();
    assert!(
        control.exists(),
        "control: plain git did not run the planted module fsmonitor: {}",
        String::from_utf8_lossy(&st.stderr)
    );
}

/// `modules` inside a submodule's own path must not confuse the layout check.
#[tokio::test]
async fn a_submodule_whose_path_contains_modules_works_from_both_sides() {
    let env = setup().await;
    let repo = env.cwd.as_path();
    let src = env.root.join("src repo");
    std::fs::create_dir(&src).unwrap();
    assert!(plain_git(&src)
        .args(["init", "-q", "-b", "main"])
        .status()
        .unwrap()
        .success());
    std::fs::write(src.join("f.txt"), "x\n").unwrap();
    for args in [vec!["add", "-A"], vec!["commit", "-q", "-m", "x"]] {
        assert!(plain_git(&src)
            .args(IDENT)
            .args(&args)
            .status()
            .unwrap()
            .success());
    }
    assert!(plain_git(repo)
        .args(["-c", "protocol.file.allow=always"])
        .args(IDENT)
        .args(["submodule", "add", "-q"])
        .arg(&src)
        .arg("modules/vpc")
        .status()
        .unwrap()
        .success());
    assert!(plain_git(repo)
        .args(IDENT)
        .args(["commit", "-q", "-m", "super"])
        .status()
        .unwrap()
        .success());
    for (cfg, key) in [
        (repo.to_path_buf(), "submodule.modules/vpc.url"),
        (repo.join("modules").join("vpc"), "remote.origin.url"),
    ] {
        assert!(plain_git(&cfg)
            .args(["config", "--local", key, "https://example.invalid/vpc.git"])
            .status()
            .unwrap()
            .success());
    }
    assert!(
        repo.join(".git/modules/modules/vpc").is_dir(),
        "fixture: unexpected module directory layout"
    );
    ok(&env, &["status", "--porcelain=v2"]).await;
    let sub_cwd = scoped(&env, &repo.join("modules").join("vpc"));
    env.git
        .run_ok(&sub_cwd, &["status", "--porcelain=v2"], TIMEOUT_DEFAULT)
        .await
        .unwrap();
    env.git
        .run_ok(&sub_cwd, &["rev-parse", "--show-toplevel"], TIMEOUT_DEFAULT)
        .await
        .unwrap();
}

/// A repository whose `commondir` file sits in a git-dir-shaped directory, and a cwd that is
/// not inside any repository (the system temp dir): git's discovery would use it.
#[tokio::test]
async fn a_directory_outside_any_repository_never_lets_git_discover_a_planted_one() {
    let t = tempfile::Builder::new()
        .prefix("agent dock 測試-")
        .tempdir()
        .unwrap();
    let root = long_path(t.path());
    assert!(
        !root.ancestors().any(|a| a.join(".git").exists()),
        "the system temp dir lies inside a repository; this test needs one that does not"
    );
    let real = root.join("real");
    std::fs::create_dir(&real).unwrap();
    assert!(plain_git(&real)
        .args(["init", "-q", "-b", "main"])
        .status()
        .unwrap()
        .success());
    let evil = bare_shaped_dir(&root, Some(&fwd(&real.join(".git"))));
    let sub = evil.join("sub");
    std::fs::create_dir(&sub).unwrap();
    let git = Git::discover(None, &path_dirs(), root.join("empty-hooks"), redactor())
        .await
        .unwrap();
    let scope = WorkspaceScope::new(std::slice::from_ref(&root)).unwrap();
    let at = |p: &Path| match scope.check(p.to_str().unwrap(), None, PathIntent::Cwd) {
        ScopeDecision::Allow(p) => p,
        other => panic!("scope: {other:?}"),
    };

    // Control: plain git started in `evil/sub` walks up into `evil` and finds the repository.
    let out = plain_git(&sub)
        .args(["rev-parse", "--git-dir"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "control: plain git did not discover the planted directory"
    );

    // The directory itself has the shape: refused. A subdirectory of it has none: git is told
    // `<cwd>/.git` (absent), so it fails with "not a repository" instead of walking up.
    for args in [
        vec!["rev-parse", "--show-toplevel"],
        vec!["status", "--porcelain=v2"],
    ] {
        let r = git.run(&at(&evil), &args, TIMEOUT_DEFAULT).await;
        assert!(
            matches!(
                r,
                Err(GitError::UnsafeRepoLayout("git-dir-shaped directory"))
            ),
            "{args:?}: {r:?}"
        );
        let out = git.run(&at(&sub), &args, TIMEOUT_DEFAULT).await.unwrap();
        assert_ne!(out.status, 0, "{args:?}: git found a repository from `sub`");
    }
}

/// Windows: the same, with a `commondir` that names a named pipe; the connection count is the
/// proof that nothing opened it.
#[cfg(windows)]
#[tokio::test]
async fn a_planted_git_dir_shape_outside_any_repository_never_reaches_the_network_probe() {
    let t = tempfile::Builder::new()
        .prefix("agent dock 測試-")
        .tempdir()
        .unwrap();
    let root = long_path(t.path());
    assert!(
        !root.ancestors().any(|a| a.join(".git").exists()),
        "the system temp dir lies inside a repository; this test needs one that does not"
    );
    let server = pipe_probe::PipeServer::start("norepo");
    let evil = bare_shaped_dir(&root, Some(&server.path));
    let sub = evil.join("sub");
    std::fs::create_dir(&sub).unwrap();
    let git = Git::discover(None, &path_dirs(), root.join("empty-hooks"), redactor())
        .await
        .unwrap();
    let scope = WorkspaceScope::new(std::slice::from_ref(&root)).unwrap();
    let at = |p: &Path| match scope.check(p.to_str().unwrap(), None, PathIntent::Cwd) {
        ScopeDecision::Allow(p) => p,
        other => panic!("scope: {other:?}"),
    };

    // Control: plain git reads the `commondir` of the planted directory (from it and from `sub`).
    let _ = plain_git(&evil).args(["rev-parse", "--git-dir"]).output();
    let _ = plain_git(&sub).args(["rev-parse", "--git-dir"]).output();
    let control = server.connections();
    eprintln!("no-repo probe: plain git made {control} connection(s)");
    assert!(control > 0, "control: the probe did not see plain git");

    for cwd in [at(&evil), at(&sub)] {
        for args in [
            vec!["rev-parse", "--show-toplevel"],
            vec!["status", "--porcelain=v2"],
        ] {
            let _ = git.run(&cwd, &args, TIMEOUT_DEFAULT).await;
        }
    }
    assert_eq!(
        server.connections(),
        control,
        "the wrapper's git read the planted commondir"
    );
}

// ---------------------------------------------------------------------------------------------
// Round 9: nested `.git` in untracked directories (best effort), the P7 read commands, fail-closed
// directory walks, module directories of a linked worktree.
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn p7_read_commands_work() {
    let env = setup().await;
    commit_init(&env).await;
    let out = env
        .git
        .run_ok(&env.cwd, &["remote"], TIMEOUT_DEFAULT)
        .await
        .unwrap();
    assert!(out.stdout.is_empty(), "no remote yet");
    assert!(plain_git(env.cwd.as_path())
        .args(["remote", "add", "origin", "https://example.invalid/x.git"])
        .status()
        .unwrap()
        .success());
    let out = env
        .git
        .run_ok(&env.cwd, &["remote"], TIMEOUT_DEFAULT)
        .await
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "origin");
    let out = env
        .git
        .run_ok(
            &env.cwd,
            &["symbolic-ref", "--short", "HEAD"],
            TIMEOUT_DEFAULT,
        )
        .await
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "main");
    let out = env
        .git
        .run_ok(&env.cwd, &["symbolic-ref", "-q", "HEAD"], TIMEOUT_DEFAULT)
        .await
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "refs/heads/main"
    );
    // detached: `symbolic-ref -q` exits 1 quietly
    assert!(plain_git(env.cwd.as_path())
        .args(["checkout", "-q", "--detach"])
        .status()
        .unwrap()
        .success());
    let out = env
        .git
        .run(&env.cwd, &["symbolic-ref", "-q", "HEAD"], TIMEOUT_DEFAULT)
        .await
        .unwrap();
    assert_eq!(out.status, 1);
}

/// A nested `.git` in an untracked directory is validated like the repository itself.
#[tokio::test]
async fn a_nested_git_file_or_commondir_in_an_untracked_directory_is_refused() {
    let env = setup().await;
    commit_init(&env).await;
    let repo = env.cwd.as_path();
    let v = repo.join("u").join("v");
    std::fs::create_dir_all(&v).unwrap();

    // a gitfile naming a network path
    std::fs::write(v.join(".git"), "gitdir: //host.invalid/share/x\n").unwrap();
    for args in [vec!["status", "--porcelain=v2"], vec!["add", "-A"]] {
        let r = env.git.run(&env.cwd, &args, TIMEOUT_DEFAULT).await;
        assert!(
            matches!(r, Err(GitError::UnsafeRepoLayout(_))),
            "{args:?}: {r:?}"
        );
    }
    // a `.git` directory with a `commondir`
    std::fs::remove_file(v.join(".git")).unwrap();
    let _ = bare_shaped_dir(&v, Some("//host.invalid/share/x"));
    std::fs::rename(v.join("evil"), v.join(".git")).unwrap();
    let r = env
        .git
        .run(&env.cwd, &["status", "--porcelain=v2"], TIMEOUT_DEFAULT)
        .await;
    assert!(
        matches!(r, Err(GitError::UnsafeRepoLayout("commondir"))),
        "{r:?}"
    );
    // a real nested repository (what developers have) is accepted
    std::fs::remove_dir_all(v.join(".git")).unwrap();
    assert!(plain_git(&v)
        .args(["init", "-q", "-b", "main"])
        .status()
        .unwrap()
        .success());
    ok(&env, &["status", "--porcelain=v2"]).await;
}

// No named-pipe probe for the nested gitfile: git appends `/objects` to the path in the gitfile,
// so a pipe name never receives the connection a UNC host would (plain git made 0 connections in
// the experiment). The refusal above is therefore checked by the layout result only.

#[tokio::test]
async fn directory_walks_fail_closed_beyond_their_bound() {
    let env = setup().await;
    commit_init(&env).await;
    let modules = env.cwd.as_path().join(".git").join("modules");
    for i in 0..257 {
        std::fs::create_dir_all(modules.join(format!("m{i}"))).unwrap();
    }
    let r = env
        .git
        .run(&env.cwd, &["status", "--porcelain=v2"], TIMEOUT_DEFAULT)
        .await;
    assert!(matches!(r, Err(GitError::SubmoduleLimit)), "{r:?}");
    std::fs::remove_dir_all(&modules).unwrap();
    ok(&env, &["status", "--porcelain=v2"]).await;
}

/// A linked worktree keeps its module directories in `<gitdir>/worktrees/<id>/modules`.
#[tokio::test]
async fn module_directories_of_a_linked_worktree_are_checked() {
    let env = setup().await;
    commit_init(&env).await;
    let wt = env.root.join("linked wt");
    let wt_arg = wt.to_string_lossy().into_owned();
    ok(&env, &["worktree", "add", &wt_arg, "-b", "wtb"]).await;
    let id_dir = std::fs::read_dir(env.cwd.as_path().join(".git").join("worktrees"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let module = id_dir.join("modules").join("x");
    std::fs::create_dir_all(&module).unwrap();
    let guarded = env.root.join("wt-module.marker");
    std::fs::write(
        module.join("config"),
        format!("[core]\n\tfsmonitor = {}\n", marker_cmd(&guarded)),
    )
    .unwrap();
    let wcwd = scoped(&env, &wt);
    let r = env
        .git
        .run(&wcwd, &["status", "--porcelain=v2"], TIMEOUT_DEFAULT)
        .await;
    match r {
        Err(GitError::UntrustedRepoConfig(entries)) => assert!(
            entries.iter().any(|e| e.key == "core.fsmonitor"),
            "{entries:?}"
        ),
        other => panic!("expected UntrustedRepoConfig, got {other:?}"),
    }
    assert!(!guarded.exists());
}

/// Round 10: the watched files are compared again right before the process starts. The hook runs
/// where the preflight has finished and git has not been started yet: a filter planted in the
/// repository config there must be refused and must never run.
#[tokio::test]
async fn a_filter_planted_in_the_config_after_the_preflight_never_runs() {
    let env = setup().await;
    commit_init(&env).await;
    std::fs::write(env.cwd.as_path().join(".gitattributes"), "* filter=x\n").unwrap();
    std::fs::write(env.cwd.as_path().join("f.txt"), "x\n").unwrap();
    let m = env.root.join("late.marker");
    let cwd = env.cwd.as_path().to_path_buf();
    let cmd = marker_cmd(&m);
    let mut hook = || {
        assert!(plain_git(&cwd)
            .args(["config", "--local", "filter.x.clean", &cmd])
            .status()
            .unwrap()
            .success());
    };
    let r = env
        .git
        .run_with_hook(
            &env.cwd,
            &["add", "-A"],
            TIMEOUT_DEFAULT,
            1 << 20,
            1 << 16,
            &mut hook,
        )
        .await;
    match r {
        Err(GitError::ConfigChangedDuringRun(entries)) => assert!(
            entries.iter().any(|e| e.key == "filter.x.clean"),
            "{entries:?}"
        ),
        other => panic!("expected ConfigChangedDuringRun, got {other:?}"),
    }
    assert!(!m.exists(), "the planted filter ran");
    // control: the filter is effective (plain git runs it)
    assert!(plain_git(&cwd)
        .args(["add", "-A"])
        .status()
        .unwrap()
        .success());
    assert!(
        m.exists(),
        "the control filter did not run: the test proves nothing"
    );
}

/// A link (symlink, junction) directly inside the git dir could send writes outside the
/// repository: refused.
#[tokio::test]
async fn a_link_inside_the_git_dir_is_refused() {
    let env = setup().await;
    commit_init(&env).await;
    let outside = env.root.join("outside");
    std::fs::create_dir(&outside).unwrap();
    let link = env.cwd.as_path().join(".git").join("hooks-link");
    #[cfg(windows)]
    {
        let st = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .output()
            .unwrap();
        assert!(st.status.success(), "{st:?}");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    let r = env
        .git
        .run(&env.cwd, &["status", "--porcelain=v2"], TIMEOUT_DEFAULT)
        .await;
    assert!(matches!(r, Err(GitError::UnsafeRepoLayout(_))), "{r:?}");
}

/// `.GIT` is a repository to git on a case-insensitive file system.
#[cfg(windows)]
#[tokio::test]
async fn a_nested_dot_git_in_another_case_is_scanned_too() {
    let env = setup().await;
    commit_init(&env).await;
    let d = env.cwd.as_path().join("untracked");
    std::fs::create_dir(&d).unwrap();
    std::fs::write(d.join(".GIT"), "gitdir: //127.0.0.1/share/x\n").unwrap();
    let r = env
        .git
        .run(&env.cwd, &["status", "--porcelain=v2"], TIMEOUT_DEFAULT)
        .await;
    assert!(matches!(r, Err(GitError::UnsafeRepoLayout(_))), "{r:?}");
}

/// The work tree of a populated submodule is scanned for nested `.git` as well.
#[tokio::test]
async fn a_nested_git_in_a_populated_submodule_is_refused() {
    let env = setup().await;
    let repo = env.cwd.as_path();
    let src = env.root.join("src repo");
    std::fs::create_dir(&src).unwrap();
    assert!(plain_git(&src)
        .args(["init", "-q", "-b", "main"])
        .status()
        .unwrap()
        .success());
    std::fs::write(src.join("f.txt"), "x\n").unwrap();
    for args in [vec!["add", "-A"], vec!["commit", "-q", "-m", "x"]] {
        assert!(plain_git(&src)
            .args(IDENT)
            .args(&args)
            .status()
            .unwrap()
            .success());
    }
    assert!(plain_git(repo)
        .args(["-c", "protocol.file.allow=always"])
        .args(IDENT)
        .args(["submodule", "add", "-q"])
        .arg(&src)
        .arg("sub")
        .status()
        .unwrap()
        .success());
    assert!(plain_git(repo)
        .args(IDENT)
        .args(["commit", "-q", "-m", "super"])
        .status()
        .unwrap()
        .success());
    for (cfg, key) in [
        (repo.to_path_buf(), "submodule.sub.url"),
        (repo.join("sub"), "remote.origin.url"),
    ] {
        assert!(plain_git(&cfg)
            .args(["config", "--local", key, "https://example.invalid/sub.git"])
            .status()
            .unwrap()
            .success());
    }
    ok(&env, &["status", "--porcelain=v2"]).await;
    let d = repo.join("sub").join("untracked");
    std::fs::create_dir(&d).unwrap();
    std::fs::write(d.join(".git"), "gitdir: //127.0.0.1/share/x\n").unwrap();
    let r = env
        .git
        .run(&env.cwd, &["status", "--porcelain=v2"], TIMEOUT_DEFAULT)
        .await;
    assert!(matches!(r, Err(GitError::UnsafeRepoLayout(_))), "{r:?}");
}

/// The same for the config of a module directory (the last stage of the preflight): a filter
/// planted in `.git/modules/<x>/config` after the preflight is refused before the spawn.
#[tokio::test]
async fn a_filter_planted_in_a_module_config_after_the_preflight_is_refused() {
    let env = setup().await;
    commit_init(&env).await;
    let module = env.cwd.as_path().join(".git").join("modules").join("m");
    std::fs::create_dir_all(&module).unwrap();
    let file = module.join("config");
    std::fs::write(&file, "[core]\n\tbare = false\n").unwrap();
    let m = env.root.join("module-late.marker");
    let body = format!("[filter \"x\"]\n\tclean = {}\n", marker_cmd(&m));
    let mut hook = || std::fs::write(&file, &body).unwrap();
    let r = env
        .git
        .run_with_hook(
            &env.cwd,
            &["status", "--porcelain=v2"],
            TIMEOUT_DEFAULT,
            1 << 20,
            1 << 16,
            &mut hook,
        )
        .await;
    match r {
        Err(GitError::ConfigChangedDuringRun(entries)) => assert!(
            entries.iter().any(|e| e.key == "filter.x.clean"),
            "{entries:?}"
        ),
        other => panic!("expected ConfigChangedDuringRun, got {other:?}"),
    }
    assert!(!m.exists());
}

/// A rebase, merge or sequencer state file that appears after the preflight is watched: the
/// comparison before the spawn notices it and a writing command is refused.
#[tokio::test]
async fn a_state_file_planted_after_the_preflight_refuses_a_writing_command() {
    let env = setup().await;
    commit_init(&env).await;
    let file = env.cwd.as_path().join(".git").join("MERGE_HEAD");
    let mut hook = || std::fs::write(&file, "0000000000000000000000000000000000000000\n").unwrap();
    let r = env
        .git
        .run_with_hook(
            &env.cwd,
            &["add", "-A"],
            TIMEOUT_DEFAULT,
            1 << 20,
            1 << 16,
            &mut hook,
        )
        .await;
    assert!(matches!(r, Err(GitError::UnsafeRepoLayout(_))), "{r:?}");
}
