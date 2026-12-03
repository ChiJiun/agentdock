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
        // A skipped test is invisible in CI output, so on CI (the `CI` variable is set) a missing
        // git-lfs fails the test. Both runners ship git-lfs.
        assert!(
            std::env::var_os("CI").is_none(),
            "git-lfs is missing on CI: this test must run there"
        );
        eprintln!("SKIPPED (local only): git-lfs is not installed on this machine");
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
    for args in [["add", "-A"], ["status", "--porcelain=v2"]] {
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

/// `branch.<n>.remote` / `pushremote` may be any string git then treats as a remote name or URL:
/// `rvhelper::x` and `rvhelper://host/x` make `git fetch` start `git-remote-rvhelper` from `PATH`.
/// The fake helper is a script that creates a marker (it is found through `PATH`, which is
/// process-global, hence this binary).
#[tokio::test]
async fn branch_remote_naming_a_helper_is_refused_and_the_helper_does_not_run() {
    let _guard = GLOBAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = temp_dir();
    let root = tmp.path().to_path_buf();
    let repo = root.join("repo");
    let bin = root.join("bin");
    std::fs::create_dir(&repo).unwrap();
    std::fs::create_dir(&bin).unwrap();
    let marker_bin = env!("CARGO_BIN_EXE_agentdock-test-marker").replace('\\', "/");
    let fwd = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let guarded = root.join("helper-guarded.marker");
    let control = root.join("helper-control.marker");
    let helper = bin.join("git-remote-rvhelper");
    let write_helper = |m: &Path| {
        std::fs::write(
            &helper,
            format!("#!/bin/sh\n\"{marker_bin}\" \"{}\"\nexit 1\n", fwd(m)),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    };
    assert!(plain_git(&repo)
        .args(["init", "-q", "-b", "main"])
        .status()
        .unwrap()
        .success());
    assert!(plain_git(&repo)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(["commit", "--allow-empty", "-q", "-m", "x"])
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
    let _restore = PathRestore(std::env::var_os("PATH"));
    let mut dirs = vec![bin.clone()];
    dirs.extend(path_dirs());
    std::env::set_var("PATH", std::env::join_paths(dirs).unwrap());

    let set = |k: &str, v: &str| {
        assert!(plain_git(&repo)
            .args(["config", "--local", k, v])
            .status()
            .unwrap()
            .success());
    };

    // Control: plain git `fetch` runs the helper for `rvhelper::x` as the branch's remote.
    write_helper(&control);
    set("branch.main.remote", "rvhelper::x");
    set("branch.main.merge", "refs/heads/main");
    let _ = plain_git(&repo).args(["fetch"]).output().unwrap();
    assert!(
        control.exists(),
        "control: plain git did not start git-remote-rvhelper"
    );

    // Wrapped: refused before anything runs, for both spellings and for pushremote.
    write_helper(&guarded);
    for (key, value) in [
        ("branch.main.remote", "rvhelper::x"),
        ("branch.main.remote", "rvhelper://host/x"),
        ("branch.main.pushremote", "rvhelper::x"),
        ("branch.main.remote", "/some/local/bare.git"),
    ] {
        set("branch.main.remote", "origin");
        set("branch.main.pushremote", "origin");
        set(key, value);
        let r = git
            .run(
                &cwd,
                &["push", "--porcelain", "origin", "main"],
                TIMEOUT_DEFAULT,
            )
            .await;
        match r {
            Err(GitError::UntrustedRepoConfig(entries)) => {
                assert!(
                    entries.iter().any(|e| e.key == key
                        && e.reason == agentdock_integrations::git::UntrustedReason::UnsafeUrl),
                    "{key}={value}: {entries:?}"
                );
                assert!(!format!("{entries:?}").contains("rvhelper"));
            }
            other => panic!("{key}={value}: expected UntrustedRepoConfig, got {other:?}"),
        }
        assert!(!guarded.exists(), "{key}={value}: the helper ran");
    }
}

/// Legacy remote definitions: git still reads `.git/remotes/<name>` (`URL: ...`) and
/// `.git/branches/<name>` (a bare URL) when a remote of that name is not in the config. Both can
/// name `rvhelper::x`. Not config keys, so only the layout check can stop them.
#[tokio::test]
async fn legacy_remotes_and_branches_files_are_refused_and_the_helper_does_not_run() {
    let _guard = GLOBAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = temp_dir();
    let root = tmp.path().to_path_buf();
    let repo = root.join("repo");
    let bin = root.join("bin");
    std::fs::create_dir(&repo).unwrap();
    std::fs::create_dir(&bin).unwrap();
    let marker_bin = env!("CARGO_BIN_EXE_agentdock-test-marker").replace('\\', "/");
    let fwd = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let guarded = root.join("legacy-guarded.marker");
    let control = root.join("legacy-control.marker");
    let helper = bin.join("git-remote-rvhelper");
    let write_helper = |m: &Path| {
        std::fs::write(
            &helper,
            format!("#!/bin/sh\n\"{marker_bin}\" \"{}\"\nexit 1\n", fwd(m)),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    };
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
    let _restore = PathRestore(std::env::var_os("PATH"));
    let mut dirs = vec![bin.clone()];
    dirs.extend(path_dirs());
    std::env::set_var("PATH", std::env::join_paths(dirs).unwrap());

    for (dir, content, what) in [
        ("remotes", "URL: rvhelper::x\n", "remotes"),
        ("branches", "rvhelper::x\n", "branches"),
    ] {
        let file = repo.join(".git").join(dir).join("origin");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, content).unwrap();

        // Control: plain git `fetch origin` starts the helper.
        let _ = std::fs::remove_file(&control);
        write_helper(&control);
        let _ = plain_git(&repo).args(["fetch", "origin"]).output().unwrap();
        assert!(
            control.exists(),
            "control: plain git did not start git-remote-rvhelper for .git/{dir}/origin"
        );

        // Wrapper: refused before any git runs.
        write_helper(&guarded);
        let r = git
            .run(&cwd, &["ls-remote", "--refs", "origin"], TIMEOUT_DEFAULT)
            .await;
        assert!(
            matches!(&r, Err(GitError::UnsafeRepoLayout(w)) if *w == what),
            "{dir}: {r:?}"
        );
        assert!(!guarded.exists(), "{dir}: the helper ran");
        std::fs::remove_file(&file).unwrap();
    }
}

/// Restores environment variables when dropped (also when the test panics).
struct EnvRestore(Vec<(&'static str, Option<std::ffi::OsString>)>);

impl EnvRestore {
    fn set(vars: &[(&'static str, &Path)]) -> Self {
        let saved = vars
            .iter()
            .map(|(k, _)| (*k, std::env::var_os(k)))
            .collect();
        for (k, v) in vars {
            std::env::set_var(k, v);
        }
        EnvRestore(saved)
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        for (k, v) in self.0.drain(..) {
            match v {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
    }
}

/// A local server that answers every request with `401` + `WWW-Authenticate: Negotiate` and counts
/// the connections it accepts: what an LFS server that makes the HTTP stack authenticate with the
/// Windows account looks like from the outside.
struct NegotiateServer {
    url: String,
    connections: Arc<std::sync::atomic::AtomicUsize>,
    stop: Arc<std::sync::atomic::AtomicBool>,
}

impl NegotiateServer {
    fn start() -> Self {
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let connections = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (c, st) = (connections.clone(), stop.clone());
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                if st.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut conn) = conn else { continue };
                c.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 4096];
                let _ = conn.set_read_timeout(Some(std::time::Duration::from_millis(500)));
                let _ = conn.read(&mut buf);
                let _ = conn.write_all(
                    b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Negotiate\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        NegotiateServer {
            url: format!("http://127.0.0.1:{port}/lfs"),
            connections,
            stop,
        }
    }

    fn count(&self) -> usize {
        std::thread::sleep(std::time::Duration::from_millis(500));
        self.connections.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for NegotiateServer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::net::TcpStream::connect(
            self.url
                .trim_start_matches("http://")
                .trim_end_matches("/lfs"),
        );
    }
}

/// git-lfs is switched off for every command: with a globally installed lfs filter, an LFS
/// pointer in the repository and a `.lfsconfig` naming a server, `worktree add`, `status`,
/// `add -A` and `commit` through the wrapper make **no request** (plain git's checkout does).
/// Needs git-lfs; without it the test prints why and returns (on CI a missing git-lfs fails it).
#[tokio::test]
async fn git_lfs_is_never_started_and_never_contacts_the_server() {
    let _guard = GLOBAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let has_lfs = Command::new(git_exe())
        .args(["lfs", "version"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !has_lfs {
        assert!(
            std::env::var_os("CI").is_none(),
            "git-lfs is missing on CI: this test must run there"
        );
        eprintln!("SKIPPED (local only): git-lfs is not installed on this machine");
        return;
    }
    let tmp = temp_dir();
    let root = tmp.path().to_path_buf();
    // A private HOME so `git lfs install` writes a *global* filter configuration there and the
    // machine's own configuration is not touched.
    let home = root.join("home");
    std::fs::create_dir(&home).unwrap();
    let global_config = home.join(".gitconfig");
    // `git lfs install` writes the user-level config: HOME and USERPROFILE, but also the files
    // named by `GIT_CONFIG_GLOBAL` and `XDG_CONFIG_HOME`, must point into the private home, or the
    // test writes (and reads) the real one.
    let _env = EnvRestore::set(&[
        ("HOME", &home),
        ("USERPROFILE", &home),
        ("GIT_CONFIG_GLOBAL", &global_config),
        ("XDG_CONFIG_HOME", &home),
    ]);
    assert!(Command::new(git_exe())
        .args(["lfs", "install", "--skip-repo"])
        .status()
        .unwrap()
        .success());

    let server = NegotiateServer::start();
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    assert!(plain_git(&repo)
        .args(["init", "-q", "-b", "main"])
        .status()
        .unwrap()
        .success());
    for kv in [
        ("user.name", "t"),
        ("user.email", "t@example.invalid"),
        ("core.autocrlf", "false"),
    ] {
        assert!(plain_git(&repo)
            .args(["config", "--local", kv.0, kv.1])
            .status()
            .unwrap()
            .success());
    }
    std::fs::write(
        repo.join(".gitattributes"),
        "*.bin filter=lfs diff=lfs merge=lfs -text\n",
    )
    .unwrap();
    std::fs::write(
        repo.join(".lfsconfig"),
        format!("[lfs]\n\turl = {}\n", server.url),
    )
    .unwrap();
    // An LFS pointer whose object exists nowhere: any smudge has to ask a server.
    std::fs::write(
        repo.join("a.bin"),
        format!(
            "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize 5\n",
            "ab".repeat(32)
        ),
    )
    .unwrap();
    // Committed with the lfs filter off (the pointer is stored as it is).
    let off = [
        "-c",
        "filter.lfs.process=",
        "-c",
        "filter.lfs.smudge=",
        "-c",
        "filter.lfs.clean=",
        "-c",
        "filter.lfs.required=false",
    ];
    assert!(plain_git(&repo)
        .args(off)
        .args(["add", "-A"])
        .status()
        .unwrap()
        .success());
    assert!(plain_git(&repo)
        .args(off)
        .args(["commit", "-q", "-m", "pointer"])
        .status()
        .unwrap()
        .success());
    assert_eq!(server.count(), 0, "fixture: the server was contacted");

    // Control: a plain checkout of the pointer asks the server.
    let ctl = root.join("ctl");
    let _ = plain_git(&repo)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .args([
            "-c",
            "credential.helper=",
            "-c",
            "lfs.transfer.maxretries=0",
        ])
        .args(["worktree", "add", "-q"])
        .arg(&ctl)
        .args(["-b", "ctl"])
        .output()
        .unwrap();
    let control = server.count();
    eprintln!("lfs probe: plain git made {control} request(s)");
    assert!(
        control > 0,
        "control: plain git did not contact the lfs server"
    );

    let scope = WorkspaceScope::new(std::slice::from_ref(&root)).unwrap();
    let at = |p: &Path| match scope.check(p.to_str().unwrap(), None, PathIntent::Cwd) {
        ScopeDecision::Allow(p) => p,
        other => panic!("scope: {other:?}"),
    };
    let git = Git::discover(None, &path_dirs(), root.join("empty-hooks"), redactor())
        .await
        .unwrap();
    let cwd = at(&repo);
    let wt = root.join("wt");
    let wt_arg = wt.to_string_lossy().into_owned();
    git.run_ok(
        &cwd,
        &["worktree", "add", &wt_arg, "-b", "wtb"],
        TIMEOUT_DEFAULT,
    )
    .await
    .unwrap();
    git.run_ok(&cwd, &["status", "--porcelain=v2"], TIMEOUT_DEFAULT)
        .await
        .unwrap();
    std::fs::write(repo.join("a.bin"), "changed\n").unwrap();
    std::fs::write(repo.join("b.bin"), "new\n").unwrap();
    git.run_ok(&cwd, &["add", "-A"], TIMEOUT_DEFAULT)
        .await
        .unwrap();
    git.run_ok(&cwd, &["commit", "-m", "changed"], TIMEOUT_DEFAULT)
        .await
        .unwrap();
    // the task worktree holds the pointer file, not the content
    let pointer = std::fs::read_to_string(wt.join("a.bin")).unwrap();
    assert!(pointer.starts_with("version https://git-lfs.github.com/spec/v1"));
    assert_eq!(
        server.count(),
        control,
        "the wrapper's git contacted the lfs server"
    );
}
