//! P7-2a §6 `git_write.rs`: `commit_all`, `push_ref` and `remote_ref_sha` through the P5-1
//! wrapper. Temp repositories have a space and CJK characters in their path.
//!
//! The wrapper refuses local remotes (a local path in the repository config, and the local
//! transport through `protocol.file.allow=never`), so the "origin" here is a local bare repository
//! reached through a test-only remote helper: the isolated **global** config (trusted by the
//! wrapper) rewrites `https://agentdock.invalid/<key>` to `agentdocktest::<key>`, and
//! `git-remote-agentdocktest` connects git to `upload-pack` / `receive-pack` of the bare repository
//! named by `<key>`. Nothing leaves the machine.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use agentdock_core::redact::Redactor;
use agentdock_integrations::git::write::{
    commit_all, first_parent, push_ref, range_sensitive_files, remote_ref_sha, sole_url, RangeFile,
    WriteError, MAX_COMMIT_MESSAGE_CHARS,
};
use agentdock_integrations::git::Git;
use agentdock_policy::path_scope::{PathIntent, ScopeDecision, ScopedPath, WorkspaceScope};

#[path = "support/exe.rs"]
mod exe;

const BRANCH: &str = "agentdock/task-0123456789ab";
const HELPER_URL: &str = "https://agentdock.invalid/";

// ---- isolated git configuration and the local remote helper ---------------------------------

/// The private HOME shared by the fixtures alive at the same time; removed when the last one is
/// dropped (retrying while a git or helper process that just exited still holds a file).
struct Home {
    dir: PathBuf,
    bin: PathBuf,
}

impl Drop for Home {
    fn drop(&mut self) {
        remove_dir_retrying(&self.dir);
    }
}

fn remove_dir_retrying(dir: &Path) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while dir.exists() && std::fs::remove_dir_all(dir).is_err() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Replaces a config file that git processes of parallel tests may be reading: they see the old
/// text or the new one, never a truncated file. Windows refuses while a reader holds it.
fn replace_shared(file: &Path, text: &str) {
    let new = file.with_extension("new");
    std::fs::write(&new, text).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while let Err(e) = std::fs::rename(&new, file) {
        assert!(Instant::now() < deadline, "{e}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

static HOME: Mutex<Weak<Home>> = Mutex::new(Weak::new());
static ORIGINAL_PATH: OnceLock<OsString> = OnceLock::new();

fn fwd(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// Before any git of a fixture runs: a private HOME whose global config has an identity, no
/// signing and the `insteadOf` rewrite; the helper directory goes first on PATH. The P5-1 wrapper
/// passes only allow-listed variables of **this process** to git (no per-command environment), so
/// HOME / PATH are set process-wide; a new HOME is made only while no fixture holds the old one.
fn home() -> Arc<Home> {
    let mut slot = HOME.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(home) = slot.upgrade() {
        return home;
    }
    let original = ORIGINAL_PATH.get_or_init(|| std::env::var_os("PATH").unwrap_or_default());
    {
        let dir = tempfile::Builder::new()
            .prefix("agent dock 測試-home-")
            .tempdir()
            .unwrap()
            .keep();
        let dir = dunce::canonicalize(dir).unwrap();
        let bin = dir.join("bin");
        std::fs::create_dir_all(bin.join("remotes")).unwrap();
        let global = dir.join(".gitconfig");
        std::fs::write(
            &global,
            format!(
                "[user]\n\tname = t\n\temail = t@example.invalid\n[commit]\n\tgpgsign = false\n\
                 [url \"agentdocktest::\"]\n\tinsteadOf = {HELPER_URL}\n"
            ),
        )
        .unwrap();
        let helper = bin.join("git-remote-agentdocktest");
        exe::write_exec_script(
            &helper,
            &format!(
                "#!/bin/sh\ndir=$(cat \"{}/$2\") || exit 1\n\
                 unset GIT_COMMON_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_CEILING_DIRECTORIES\n\
                 export GIT_DIR=\"$dir\"\n\
                 while read -r line; do\n  case \"$line\" in\n\
                 \x20   capabilities) printf 'connect\\n\\n' ;;\n\
                 \x20   'connect git-upload-pack') printf '\\n'; exec git upload-pack \"$dir\" ;;\n\
                 \x20   'connect git-receive-pack') printf '\\n'; exec git receive-pack \"$dir\" ;;\n\
                 \x20   *) exit 1 ;;\n  esac\ndone\n",
                fwd(&bin.join("remotes"))
            ),
        );
        for key in ["HOME", "USERPROFILE", "XDG_CONFIG_HOME", "GNUPGHOME"] {
            std::env::set_var(key, &dir);
        }
        std::env::set_var("GIT_CONFIG_GLOBAL", &global);
        let mut dirs = vec![bin.clone()];
        dirs.extend(std::env::split_paths(original));
        std::env::set_var("PATH", std::env::join_paths(dirs).unwrap());
        let home = Arc::new(Home { dir, bin });
        *slot = Arc::downgrade(&home);
        home
    }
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

/// Plain git (not the wrapper under test).
fn plain(dir: &Path, args: &[&str]) -> String {
    let out = Command::new(git_exe())
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

struct Fx {
    git: Git,
    repo: PathBuf,
    wt: ScopedPath,
    bare: PathBuf,
    _dir: tempfile::TempDir,
    /// Last: dropped after the repositories.
    _home: Arc<Home>,
}

/// A repository with one commit on `main`, and `origin` = a fresh bare repository through the
/// helper (reflog on, so a test can count ref updates).
async fn fx() -> Fx {
    static N: AtomicU32 = AtomicU32::new(0);
    let home = home();
    let dir = tempfile::Builder::new()
        .prefix("agent dock 測試-")
        .tempdir()
        .unwrap();
    let base = dunce::canonicalize(dir.path()).unwrap();
    let repo = base.join("工作 repo");
    let bare = base.join("origin 遠端.git");
    std::fs::create_dir_all(&repo).unwrap();
    plain(&base, &["init", "-q", "--bare", &fwd(&bare)]);
    plain(&bare, &["config", "core.logAllRefUpdates", "true"]);
    let key = format!(
        "w{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst)
    );
    std::fs::write(home.bin.join("remotes").join(&key), fwd(&bare)).unwrap();
    plain(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("readme.txt"), "one\n").unwrap();
    plain(&repo, &["add", "readme.txt"]);
    plain(&repo, &["commit", "-q", "-m", "init"]);
    plain(
        &repo,
        &["remote", "add", "origin", &format!("{HELPER_URL}{key}")],
    );
    let git = Git::discover(
        None,
        &path_dirs(),
        base.join("empty hooks"),
        Arc::new(Redactor::new(&[], &[])),
    )
    .await
    .unwrap();
    let scope = WorkspaceScope::new(std::slice::from_ref(&repo)).unwrap();
    let wt = match scope.check(repo.to_str().unwrap(), None, PathIntent::Cwd) {
        ScopeDecision::Allow(p) => p,
        other => panic!("scope: {other:?}"),
    };
    Fx {
        git,
        repo,
        wt,
        bare,
        _dir: dir,
        _home: home,
    }
}

impl Fx {
    fn staged(&self) -> String {
        plain(&self.repo, &["diff", "--cached", "--name-only"])
    }

    fn bare_ref(&self) -> Option<String> {
        let out = Command::new(git_exe())
            .arg("-C")
            .arg(&self.bare)
            .args([
                "rev-parse",
                "--verify",
                "-q",
                &format!("refs/heads/{BRANCH}"),
            ])
            .output()
            .unwrap();
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }

    async fn commit_file(&self, name: &str, text: &str) -> String {
        std::fs::write(self.repo.join(name), text).unwrap();
        commit_all(&self.git, &self.wt, &format!("add {name}"))
            .await
            .unwrap()
            .head_sha
    }
}

// ---- commit_all ---------------------------------------------------------------------------

#[tokio::test]
async fn commit_creates_commit_with_message() {
    let f = fx().await;
    std::fs::write(f.repo.join("新 檔案.txt"), "x\n").unwrap();
    let message = "功能：新增檔案\n\n第二段 body";
    let c = commit_all(&f.git, &f.wt, message).await.unwrap();
    assert_eq!(c.branch, "main");
    assert_eq!(c.head_sha, plain(&f.repo, &["rev-parse", "HEAD"]));
    assert_eq!(
        plain(&f.repo, &["log", "-1", "--format=%B", &c.head_sha]),
        message
    );
    assert_eq!(plain(&f.repo, &["status", "--porcelain"]), "");
}

#[tokio::test]
async fn nothing_to_commit() {
    let f = fx().await;
    let head = plain(&f.repo, &["rev-parse", "HEAD"]);
    let r = commit_all(&f.git, &f.wt, "nothing").await;
    assert!(matches!(r, Err(WriteError::NothingToCommit)), "{r:?}");
    assert_eq!(plain(&f.repo, &["rev-parse", "HEAD"]), head);
}

#[tokio::test]
async fn sensitive_file_blocks_and_restores_index() {
    let f = fx().await;
    let head = plain(&f.repo, &["rev-parse", "HEAD"]);
    std::fs::write(f.repo.join(".env"), "TOKEN=fake\n").unwrap();
    std::fs::write(f.repo.join("a.txt"), "a\n").unwrap();
    let r = commit_all(&f.git, &f.wt, "with env").await;
    match r {
        Err(WriteError::SensitiveFiles(files)) => assert_eq!(files, vec![".env".to_owned()]),
        other => panic!("expected SensitiveFiles, got {other:?}"),
    }
    assert_eq!(f.staged(), "", "the index was restored");
    assert!(f.repo.join(".env").is_file() && f.repo.join("a.txt").is_file());
    assert_eq!(plain(&f.repo, &["rev-parse", "HEAD"]), head, "no commit");
}

#[tokio::test]
async fn bad_message_rejected() {
    let f = fx().await;
    std::fs::write(f.repo.join("a.txt"), "a\n").unwrap();
    let long = "x".repeat(MAX_COMMIT_MESSAGE_CHARS + 1);
    for message in ["", "  \n\t ", "a\0b", long.as_str()] {
        let r = commit_all(&f.git, &f.wt, message).await;
        assert!(matches!(r, Err(WriteError::BadMessage)), "{r:?}");
    }
    assert_eq!(f.staged(), "", "nothing was staged for a bad message");
    let ok = "y".repeat(MAX_COMMIT_MESSAGE_CHARS);
    commit_all(&f.git, &f.wt, &format!("{ok}\n\n  "))
        .await
        .unwrap();
}

#[tokio::test]
async fn hooks_not_run_on_commit() {
    let f = fx().await;
    let marker = f.repo.parent().unwrap().join("pre-commit.marker");
    let hook = f.repo.join(".git").join("hooks").join("pre-commit");
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\n\"{}\" \"{}\"\n",
            fwd(Path::new(env!("CARGO_BIN_EXE_agentdock-test-marker"))),
            fwd(&marker)
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    f.commit_file("a.txt", "a\n").await;
    assert!(!marker.exists(), "the repository's pre-commit hook ran");
}

// ---- push_ref / remote_ref_sha ------------------------------------------------------------

#[tokio::test]
async fn push_fast_forward_ok() {
    let f = fx().await;
    let first = f.commit_file("a.txt", "a\n").await;
    push_ref(&f.git, &f.wt, "origin", BRANCH, &first)
        .await
        .unwrap();
    assert_eq!(f.bare_ref().as_deref(), Some(first.as_str()));
    let second = f.commit_file("b.txt", "b\n").await;
    push_ref(&f.git, &f.wt, "origin", BRANCH, &second)
        .await
        .unwrap();
    assert_eq!(f.bare_ref().as_deref(), Some(second.as_str()));
}

#[tokio::test]
async fn push_non_fast_forward_rejected_not_forced() {
    let f = fx().await;
    // A commit that is not an ancestor of ours, pushed with plain git.
    let tree = plain(&f.repo, &["rev-parse", "HEAD^{tree}"]);
    let other = plain(&f.repo, &["commit-tree", &tree, "-m", "unrelated"]);
    plain(
        &f.repo,
        &[
            "push",
            "-q",
            "origin",
            &format!("{other}:refs/heads/{BRANCH}"),
        ],
    );
    assert_eq!(f.bare_ref().as_deref(), Some(other.as_str()));
    let ours = f.commit_file("a.txt", "a\n").await;
    let r = push_ref(&f.git, &f.wt, "origin", BRANCH, &ours).await;
    assert!(matches!(r, Err(WriteError::Rejected)), "{r:?}");
    assert_eq!(f.bare_ref().as_deref(), Some(other.as_str()), "not forced");
}

#[tokio::test]
async fn push_refuses_non_task_branch() {
    let f = fx().await;
    let head = f.commit_file("a.txt", "a\n").await;
    for branch in [
        "main",
        "refs/heads/main",
        "+agentdock/task-aaaaaaaaaaaa",
        "agentdock/task-AAAAAAAAAAAA",
        "agentdock/task-aaaaaaaaaaa",
        "agentdock/task-aaaaaaaaaaaaa",
        "agentdock/task-aaaaaaaaaaaa:refs/heads/main",
    ] {
        let r = push_ref(&f.git, &f.wt, "origin", branch, &head).await;
        assert!(
            matches!(&r, Err(WriteError::NotTaskBranch(b)) if b == branch),
            "{branch}: {r:?}"
        );
    }
    assert_eq!(plain(&f.bare, &["for-each-ref"]), "", "nothing was pushed");
}

#[tokio::test]
async fn push_refuses_url_remote() {
    let f = fx().await;
    let head = f.commit_file("a.txt", "a\n").await;
    let bare = fwd(&f.bare);
    for remote in [
        "https://example.invalid/x.git",
        bare.as_str(),
        "-origin",
        "agentdocktest::x",
        // A plain name that `git remote` does not list.
        "origin2",
    ] {
        let r = push_ref(&f.git, &f.wt, remote, BRANCH, &head).await;
        assert!(matches!(r, Err(WriteError::BadArgument)), "{remote}: {r:?}");
    }
    for sha in ["HEAD", "main", &head.to_uppercase(), &head[..39]] {
        let r = push_ref(&f.git, &f.wt, "origin", BRANCH, sha).await;
        assert!(matches!(r, Err(WriteError::BadArgument)), "{sha}: {r:?}");
    }
    assert_eq!(plain(&f.bare, &["for-each-ref"]), "", "nothing was pushed");
}

#[tokio::test]
async fn remote_ref_sha_absent_and_present() {
    let f = fx().await;
    assert_eq!(
        remote_ref_sha(&f.git, &f.wt, "origin", BRANCH)
            .await
            .unwrap(),
        None
    );
    let head = f.commit_file("a.txt", "a\n").await;
    push_ref(&f.git, &f.wt, "origin", BRANCH, &head)
        .await
        .unwrap();
    assert_eq!(
        remote_ref_sha(&f.git, &f.wt, "origin", BRANCH)
            .await
            .unwrap(),
        Some(head)
    );
}

#[tokio::test]
async fn push_never_pushes_tags_with_follow_tags_config() {
    let f = fx().await;
    // A user's `push.followTags=true` (allowed in the repository config by the wrapper) and an
    // annotated tag on the pushed commit: only the task branch may reach the remote.
    plain(&f.repo, &["config", "push.followTags", "true"]);
    let head = f.commit_file("a.txt", "a\n").await;
    plain(&f.repo, &["tag", "-a", "v9.9.9", "-m", "release", &head]);
    push_ref(&f.git, &f.wt, "origin", BRANCH, &head)
        .await
        .unwrap();
    assert_eq!(f.bare_ref().as_deref(), Some(head.as_str()));
    assert_eq!(
        plain(&f.bare, &["for-each-ref", "--format=%(refname)"]),
        format!("refs/heads/{BRANCH}"),
        "nothing but the task branch was pushed"
    );
}

#[tokio::test]
async fn deleting_tracked_sensitive_file_is_allowed() {
    let f = fx().await;
    std::fs::write(f.repo.join(".env"), "TOKEN=fake\n").unwrap();
    plain(&f.repo, &["add", "-f", ".env"]);
    plain(&f.repo, &["commit", "-q", "-m", "tracked env"]);
    std::fs::remove_file(f.repo.join(".env")).unwrap();
    let c = commit_all(&f.git, &f.wt, "remove env").await.unwrap();
    assert_eq!(c.head_sha, plain(&f.repo, &["rev-parse", "HEAD"]));
    assert_eq!(
        plain(&f.repo, &["ls-files", ".env"]),
        "",
        "the deletion was committed"
    );
}

#[tokio::test]
async fn renaming_tracked_file_to_sensitive_name_blocks() {
    let f = fx().await;
    f.commit_file("notes.txt", "plain notes\n").await;
    let head = plain(&f.repo, &["rev-parse", "HEAD"]);
    // `add -A` stages it as a rename (R100 notes.txt -> .env): the new path is what the commit
    // would contain.
    std::fs::rename(f.repo.join("notes.txt"), f.repo.join(".env")).unwrap();
    match commit_all(&f.git, &f.wt, "rename").await {
        Err(WriteError::SensitiveFiles(files)) => assert_eq!(files, vec![".env".to_owned()]),
        other => panic!("expected SensitiveFiles, got {other:?}"),
    }
    assert_eq!(f.staged(), "", "the index was restored");
    assert!(
        f.repo.join(".env").is_file(),
        "the working tree is untouched"
    );
    assert_eq!(plain(&f.repo, &["rev-parse", "HEAD"]), head, "no commit");
}

#[tokio::test]
async fn remote_is_mirror_reads_the_config() {
    let f = fx().await;
    assert!(!f.git.remote_is_mirror(&f.wt, "origin").await.unwrap());
    plain(&f.repo, &["config", "remote.origin.mirror", "yes"]);
    assert!(f.git.remote_is_mirror(&f.wt, "origin").await.unwrap());
    plain(&f.repo, &["config", "remote.origin.mirror", "false"]);
    assert!(!f.git.remote_is_mirror(&f.wt, "origin").await.unwrap());
    for bad in ["https://example.invalid/x.git", "", "a b", "-c"] {
        assert!(f.git.remote_is_mirror(&f.wt, bad).await.is_err(), "{bad:?}");
    }
}

#[tokio::test]
async fn first_parent_of_child_and_root() {
    let f = fx().await;
    let root = plain(&f.repo, &["rev-list", "--max-parents=0", "HEAD"]);
    f.commit_file("child.txt", "child\n").await;
    let child = plain(&f.repo, &["rev-parse", "HEAD"]);
    let parent = plain(&f.repo, &["rev-parse", "HEAD^"]);
    assert_eq!(
        first_parent(&f.git, &f.wt, &child).await.unwrap(),
        Some(parent)
    );
    assert_eq!(first_parent(&f.git, &f.wt, &root).await.unwrap(), None);
    assert!(matches!(
        first_parent(&f.git, &f.wt, "HEAD").await,
        Err(WriteError::BadArgument)
    ));
}

async fn range_paths(
    git: &Git,
    wt: &ScopedPath,
    base: &str,
    sha: &str,
) -> Result<Vec<String>, WriteError> {
    let files = range_sensitive_files(git, wt, base, sha).await?;
    Ok(files.into_iter().map(|f| f.path).collect())
}

/// The refusal names every commit the user has to rewrite, newest first.
#[tokio::test]
async fn range_sensitive_files_names_each_commit() {
    let f = fx().await;
    let base = plain(&f.repo, &["rev-parse", "HEAD"]);
    let mut commits = Vec::new();
    for text in ["one", "two"] {
        std::fs::write(f.repo.join(".env"), text).unwrap();
        plain(&f.repo, &["add", "-A"]);
        plain(&f.repo, &["commit", "-q", "-m", text]);
        commits.insert(0, plain(&f.repo, &["rev-parse", "HEAD"]));
    }
    let found = range_sensitive_files(&f.git, &f.wt, &base, &commits[0]).await;
    let want: Vec<RangeFile> = commits
        .into_iter()
        .map(|commit| RangeFile {
            commit,
            path: ".env".into(),
        })
        .collect();
    assert_eq!(found.unwrap(), want);
}

/// Every commit of `base..sha` counts, not only the final tree: a sensitive file added and then
/// deleted again is still in the history a push publishes. Deletions alone are not blocked; a
/// rename is checked by its new path.
#[tokio::test]
async fn range_sensitive_files_reads_every_commit() {
    let f = fx().await;
    let at = |r: &str| plain(&f.repo, &["rev-parse", r]);
    let base = at("HEAD");
    std::fs::write(f.repo.join(".env"), "SECRET=1\n").unwrap();
    std::fs::write(f.repo.join("a.txt"), "a\n").unwrap();
    plain(&f.repo, &["add", "-A"]);
    plain(&f.repo, &["commit", "-q", "-m", "add"]);
    let with_env = at("HEAD");
    plain(&f.repo, &["rm", "-q", ".env"]);
    plain(&f.repo, &["commit", "-q", "-m", "remove"]);
    let removed = at("HEAD");
    let range = |a: &str, b: &str| {
        let (git, wt, a, b) = (f.git.clone(), f.wt.clone(), a.to_owned(), b.to_owned());
        async move { range_paths(&git, &wt, &a, &b).await }
    };
    assert_eq!(
        range(&base, &removed).await.unwrap(),
        vec![".env".to_owned()]
    );
    assert_eq!(
        range(&with_env, &removed).await.unwrap(),
        Vec::<String>::new()
    );
    plain(&f.repo, &["mv", "a.txt", ".env"]);
    plain(&f.repo, &["commit", "-q", "-m", "rename"]);
    let renamed = at("HEAD");
    assert_eq!(
        range(&removed, &renamed).await.unwrap(),
        vec![".env".to_owned()]
    );
    assert_eq!(
        range(&renamed, &renamed).await.unwrap(),
        Vec::<String>::new()
    );
    for (a, b) in [("HEAD", renamed.as_str()), (base.as_str(), "x..y")] {
        assert!(
            matches!(range(a, b).await, Err(WriteError::BadArgument)),
            "{a} {b}"
        );
    }
}

/// The range is read as `push` sends it. pack-objects ignores `refs/replace/*`, so a replacement
/// commit without the `.env` must not hide the real one from `log`; a `.git/info/grafts` that cuts
/// the leaking commit out of the range must not either.
#[tokio::test]
async fn range_sensitive_files_ignores_replace_refs_and_grafts() {
    let f = fx().await;
    let at = |r: &str| plain(&f.repo, &["rev-parse", r]);
    let base = at("HEAD");
    std::fs::write(f.repo.join(".env"), "SECRET=1\n").unwrap();
    plain(&f.repo, &["add", ".env"]);
    plain(&f.repo, &["commit", "-q", "-m", "leak"]);
    let leak = at("HEAD");
    std::fs::write(f.repo.join("b.txt"), "b\n").unwrap();
    plain(&f.repo, &["rm", "-q", ".env"]);
    plain(&f.repo, &["add", "b.txt"]);
    plain(&f.repo, &["commit", "-q", "-m", "tip"]);
    let tip = at("HEAD");
    let tree = at(&format!("{tip}^{{tree}}"));
    let fake = plain(&f.repo, &["commit-tree", &tree, "-p", &base, "-m", "leak"]);
    let range = || {
        let (git, wt, a, b) = (f.git.clone(), f.wt.clone(), base.clone(), tip.clone());
        async move { range_paths(&git, &wt, &a, &b).await }
    };
    plain(&f.repo, &["replace", &leak, &fake]);
    assert_eq!(range().await.unwrap(), vec![".env".to_owned()], "replace");
    plain(&f.repo, &["replace", "-d", &leak]);
    let info = f.repo.join(".git").join("info");
    std::fs::create_dir_all(&info).unwrap();
    std::fs::write(info.join("grafts"), format!("{tip} {base}\n")).unwrap();
    assert_eq!(range().await.unwrap(), vec![".env".to_owned()], "grafts");
}

/// A root commit inside the range (an unrelated history) lists its files only with `--root`: a
/// user's global `log.showRoot=false` (read from the trusted global config, not from the repo)
/// must not hide a `.env` committed there and deleted by the next commit.
#[tokio::test]
async fn range_sensitive_files_sees_root_commits_despite_show_root_false() {
    struct Restore(PathBuf, String);
    impl Drop for Restore {
        fn drop(&mut self) {
            replace_shared(&self.0, &self.1);
        }
    }
    let f = fx().await;
    let at = |r: &str| plain(&f.repo, &["rev-parse", r]);
    let base = at("HEAD");
    plain(&f.repo, &["checkout", "-q", "--orphan", "unrelated"]);
    plain(&f.repo, &["rm", "-q", "-rf", "."]);
    std::fs::write(f.repo.join(".env"), "SECRET=1\n").unwrap();
    plain(&f.repo, &["add", ".env"]);
    plain(&f.repo, &["commit", "-q", "-m", "root with secret"]);
    plain(&f.repo, &["rm", "-q", ".env"]);
    plain(&f.repo, &["commit", "-q", "--allow-empty", "-m", "removed"]);
    let tip = at("HEAD");
    let added_env = || {
        plain(
            &f.repo,
            &[
                "log",
                "--name-status",
                "--format=%H",
                &format!("{base}..{tip}"),
            ],
        )
        .lines()
        .filter(|l| l.starts_with('A') && l.ends_with(".env"))
        .count()
    };
    assert_eq!(
        added_env(),
        1,
        "precondition: a plain log lists the root's .env"
    );
    let global = PathBuf::from(std::env::var_os("GIT_CONFIG_GLOBAL").unwrap());
    let original = std::fs::read_to_string(&global).unwrap();
    let _restore = Restore(global.clone(), original.clone());
    replace_shared(&global, &format!("{original}[log]\n\tshowRoot = false\n"));
    assert_eq!(
        added_env(),
        0,
        "precondition: showRoot=false hides the root commit's files from a plain log"
    );
    assert_eq!(
        range_paths(&f.git, &f.wt, &base, &tip).await.unwrap(),
        vec![".env".to_owned()]
    );
}

/// Patches `objects/info/commit-graph` so `commit`'s first parent is `fake_parent` (what a forged
/// graph does: `log` walks the graph, pack-objects walks the real history).
fn forge_commit_graph_parent(repo: &Path, commit: &str, fake_parent: &str) {
    let path = repo
        .join(".git")
        .join("objects")
        .join("info")
        .join("commit-graph");
    let mut b = std::fs::read(&path).unwrap();
    let chunks = b[6] as usize;
    let chunk = |id: &[u8; 4]| -> usize {
        (0..chunks)
            .map(|i| 8 + i * 12)
            .find(|&at| &b[at..at + 4] == id)
            .map(|at| u64::from_be_bytes(b[at + 4..at + 12].try_into().unwrap()) as usize)
            .unwrap()
    };
    let (oidl, cdat) = (chunk(b"OIDL"), chunk(b"CDAT"));
    let nth = |oid: &str| -> usize {
        let raw: Vec<u8> = (0..oid.len() / 2)
            .map(|i| u8::from_str_radix(&oid[2 * i..2 * i + 2], 16).unwrap())
            .collect();
        assert_eq!(raw.len(), 20, "SHA-1 repository");
        (0..)
            .map(|i| oidl + i * 20)
            .position(|at| b[at..at + 20] == raw[..])
            .unwrap()
    };
    let (tip_at, parent_idx) = (cdat + nth(commit) * 36 + 20, nth(fake_parent) as u32);
    b[tip_at..tip_at + 4].copy_from_slice(&parent_idx.to_be_bytes());
    // git writes the graph read-only.
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, b).unwrap();
}

/// `base`, `leak` (adds `.env`), `mid` (deletes it), `tip`. The commit-graph says `mid`'s parent is
/// `base`: `log base..tip` reaches `mid` through the graph and never `leak` (a tip named on the
/// command line is read from the object, so the forged commit has to be one reached by the walk),
/// while a push of `tip` still sends `leak`. With `commitGraph` / bitmaps off in `safe_config`,
/// `log` reads the real parents.
async fn forged_graph_is_seen_through(bitmap: bool) {
    let f = fx().await;
    let at = |r: &str| plain(&f.repo, &["rev-parse", r]);
    let base = at("HEAD");
    std::fs::write(f.repo.join(".env"), "SECRET=1\n").unwrap();
    plain(&f.repo, &["add", ".env"]);
    plain(&f.repo, &["commit", "-q", "-m", "leak"]);
    let leak = at("HEAD");
    std::fs::write(f.repo.join("b.txt"), "b\n").unwrap();
    plain(&f.repo, &["rm", "-q", ".env"]);
    plain(&f.repo, &["add", "b.txt"]);
    plain(&f.repo, &["commit", "-q", "-m", "mid"]);
    let mid = at("HEAD");
    std::fs::write(f.repo.join("c.txt"), "c\n").unwrap();
    plain(&f.repo, &["add", "c.txt"]);
    plain(&f.repo, &["commit", "-q", "-m", "tip"]);
    let tip = at("HEAD");
    plain(&f.repo, &["branch", "-f", BRANCH, &tip]);
    if bitmap {
        plain(&f.repo, &["repack", "-adbq"]);
        let packs = f.repo.join(".git").join("objects").join("pack");
        assert!(
            std::fs::read_dir(packs).unwrap().any(|e| e
                .unwrap()
                .path()
                .extension()
                .is_some_and(|x| x == "bitmap")),
            "precondition: a bitmap exists"
        );
    }
    plain(&f.repo, &["commit-graph", "write", "--reachable"]);
    forge_commit_graph_parent(&f.repo, &mid, &base);
    let plain_log = plain(
        &f.repo,
        &[
            "log",
            "--name-status",
            "--format=%H",
            &format!("{base}..{tip}"),
        ],
    );
    assert!(
        !plain_log.contains(".env"),
        "precondition: the forged graph hides the leak from a plain log:\n{plain_log}"
    );
    assert_eq!(
        range_paths(&f.git, &f.wt, &base, &tip).await.unwrap(),
        vec![".env".to_owned()]
    );
    // What `log` checks is what `push` sends: the leaking commit does reach the remote.
    push_ref(&f.git, &f.wt, "origin", BRANCH, &tip)
        .await
        .unwrap();
    let in_bare = Command::new(git_exe())
        .arg("-C")
        .arg(&f.bare)
        .args(["cat-file", "-e", &leak])
        .status()
        .unwrap()
        .success();
    assert!(in_bare, "precondition: the push carries the hidden commit");
}

#[tokio::test]
async fn range_sensitive_files_sees_through_a_forged_commit_graph() {
    forged_graph_is_seen_through(false).await;
}

#[tokio::test]
async fn range_sensitive_files_sees_through_a_forged_commit_graph_and_bitmap() {
    forged_graph_is_seen_through(true).await;
}

/// git pushes to every push URL (`pushurl`, or all `url` values, after `pushInsteadOf`), while
/// `ls-remote` reads the first fetch URL: only one push URL equal to it is accepted.
#[tokio::test]
async fn push_url_must_be_the_fetch_url() {
    let f = fx().await;
    let sole = || {
        let (git, wt) = (f.git.clone(), f.wt.clone());
        async move { sole_url(&git, &wt, "origin").await.unwrap() }
    };
    // As git resolves it, not as `remote.origin.url` has it.
    let configured = plain(&f.repo, &["config", "remote.origin.url"]);
    let resolved = configured.replace(HELPER_URL, "agentdocktest::");
    assert_ne!(configured, resolved);
    assert_eq!(sole().await.as_ref(), Some(&resolved));
    let other = format!("{HELPER_URL}elsewhere");
    plain(&f.repo, &["remote", "set-url", "--push", "origin", &other]);
    assert_eq!(sole().await, None, "pushurl differs");
    plain(&f.repo, &["config", "--unset", "remote.origin.pushurl"]);
    assert_eq!(sole().await, Some(resolved));
    plain(&f.repo, &["remote", "set-url", "--add", "origin", &other]);
    assert_eq!(sole().await, None, "two URLs: git pushes to both");
    assert!(matches!(
        sole_url(&f.git, &f.wt, "https://example.invalid/x.git").await,
        Err(WriteError::BadArgument)
    ));
}
