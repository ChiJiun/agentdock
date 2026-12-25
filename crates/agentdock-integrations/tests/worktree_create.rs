//! P5-2 integration tests: `WorktreeManager::create`. Every test works in a temp directory
//! `agent dock 測試-*` (space and CJK, ADR-0002 WT-4) under the system temp directory, so no
//! outer repository is found above it. It holds `src repo/` (one commit) and the worktree root
//! `src repo.worktrees/`; the source scope is `src repo`.
//!
//! Git never reads the user's configuration here: `HOME`, `USERPROFILE`, `XDG_CONFIG_HOME`,
//! `GNUPGHOME` and `GIT_CONFIG_GLOBAL` point into a private directory for the whole test process
//! (set once, before the first git runs, see `isolate_git_env`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, OnceLock};

use agentdock_core::ids::TaskId;
use agentdock_core::redact::Redactor;
use agentdock_integrations::git::{Git, GitError};
use agentdock_integrations::worktree::{
    slug_for_task, WorktreeError, WorktreeManager, WorktreePlan,
};
use agentdock_policy::path_scope::{PathIntent, ScopeDecision, WorkspaceScope};

#[path = "support/exe.rs"]
mod exe;

const IDENT: &[&str] = &[
    "-c",
    "user.name=t",
    "-c",
    "user.email=t@example.invalid",
    "-c",
    "commit.gpgsign=false",
];

static GIT_HOME: OnceLock<PathBuf> = OnceLock::new();

/// Points every variable git uses to find the user's configuration at a private directory.
/// Runs once per test process; every test calls it first, so no other test thread is running
/// git (or reading the environment for a child) while the variables change.
fn isolate_git_env() {
    GIT_HOME.get_or_init(|| {
        let home = tempfile::Builder::new()
            .prefix("agent dock 測試-home-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .unwrap()
            .keep();
        let global = home.join(".gitconfig");
        std::fs::write(&global, "").unwrap();
        for key in ["HOME", "USERPROFILE", "XDG_CONFIG_HOME", "GNUPGHOME"] {
            std::env::set_var(key, &home);
        }
        std::env::set_var("GIT_CONFIG_GLOBAL", &global);
        home
    });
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

/// Plain git for fixtures and observations (not the wrapper under test).
fn plain_git(dir: &Path) -> Command {
    let mut c = Command::new(git_exe());
    c.env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .arg("-C")
        .arg(dir)
        .args(IDENT);
    c
}

fn run(dir: &Path, args: &[&str]) -> Output {
    plain_git(dir).args(args).output().unwrap()
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let out = run(dir, args);
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

fn head(dir: &Path) -> String {
    ok(dir, &["rev-parse", "HEAD"])
}

fn branches(dir: &Path) -> BTreeSet<String> {
    ok(dir, &["for-each-ref", "--format=%(refname)", "refs/heads"])
        .lines()
        .map(str::to_string)
        .collect()
}

fn branch_exists(dir: &Path, branch: &str) -> bool {
    run(
        dir,
        &[
            "show-ref",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
    .status
    .success()
}

/// Sorted, so the result never depends on `read_dir` order.
fn entries(dir: &Path) -> BTreeSet<String> {
    match std::fs::read_dir(dir) {
        Ok(rd) => rd
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect(),
        Err(_) => BTreeSet::new(),
    }
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn init_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    ok(dir, &["init", "-q", "-b", "main"]);
    std::fs::write(dir.join("readme.txt"), "source\n").unwrap();
    ok(dir, &["add", "readme.txt"]);
    ok(dir, &["commit", "-q", "-m", "init"]);
}

struct Fx {
    _tmp: tempfile::TempDir,
    base: PathBuf,
    src: PathBuf,
    root: PathBuf,
    git: Git,
    mgr: WorktreeManager,
}

impl Fx {
    async fn plan(&self, id: &TaskId) -> WorktreePlan {
        self.mgr.plan(s(&self.src), id).await.unwrap()
    }

    /// Another manager over the same git, for scope and root variants.
    fn manager(
        &self,
        sources: &[PathBuf],
        root: PathBuf,
    ) -> Result<WorktreeManager, WorktreeError> {
        WorktreeManager::new(
            self.git.clone(),
            WorkspaceScope::new(sources).unwrap(),
            root,
        )
    }
}

async fn fixture() -> Fx {
    isolate_git_env();
    // Canonical temp base: the Windows runner's TEMP is an 8.3 short name (`RUNNER~1`), which
    // the scope check would (rightly) not allow without an approval.
    let tmp_base = dunce::canonicalize(std::env::temp_dir()).unwrap();
    let tmp = tempfile::Builder::new()
        .prefix("agent dock 測試-")
        .tempdir_in(tmp_base)
        .unwrap();
    let base = tmp.path().to_path_buf();
    let src = base.join("src repo");
    init_repo(&src);
    let root = WorktreeManager::default_root(&src);
    assert_eq!(root, base.join("src repo.worktrees"));
    let git = Git::discover(
        None,
        &path_dirs(),
        base.join("empty hooks"),
        Arc::new(Redactor::new(&[], &[])),
    )
    .await
    .unwrap();
    let mgr = WorktreeManager::new(
        git.clone(),
        WorkspaceScope::new(std::slice::from_ref(&src)).unwrap(),
        root.clone(),
    )
    .unwrap();
    Fx {
        _tmp: tmp,
        base,
        src,
        root,
        git,
        mgr,
    }
}

#[tokio::test]
async fn creates_isolated_branch_and_worktree() {
    let fx = fixture().await;
    let id = TaskId::generate();
    let source_head = head(&fx.src);
    let plan = fx.plan(&id).await;
    let slug = slug_for_task(&id);
    assert_eq!(plan.branch, format!("agentdock/task-{slug}"));
    assert_eq!(plan.path, fx.root.join(format!("task-{slug}")));
    assert_eq!(plan.repo.as_path(), fx.src.as_path());
    assert!(!fx.root.exists(), "plan must not write anything");

    let created = fx.mgr.create(&plan).await.unwrap();
    assert_eq!(created.plan, plan);
    assert!(!created.already_existed && !created.reused_existing_branch);
    assert_eq!(created.base_sha, source_head);

    // Branch and worktree exist; the worktree is on the task branch at the source HEAD.
    assert!(branch_exists(&fx.src, &plan.branch));
    assert_eq!(head(&plan.path), source_head);
    assert_eq!(
        ok(&plan.path, &["symbolic-ref", "--short", "HEAD"]),
        plan.branch
    );
    // Git for Windows' system config may set `core.autocrlf` (the system config is trusted).
    assert_eq!(
        std::fs::read_to_string(plan.path.join("readme.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "source\n"
    );
    // The source is untouched.
    assert_eq!(ok(&fx.src, &["symbolic-ref", "--short", "HEAD"]), "main");
    assert_eq!(head(&fx.src), source_head);
    assert_eq!(ok(&fx.src, &["status", "--porcelain"]), "");
    assert_eq!(
        std::fs::read_to_string(fx.src.join("readme.txt")).unwrap(),
        "source\n"
    );
    // No upstream.
    let upstream = run(
        &fx.src,
        &[
            "rev-parse",
            "--abbrev-ref",
            &format!("{}@{{u}}", plan.branch),
        ],
    );
    assert!(
        !upstream.status.success(),
        "new branch must have no upstream"
    );
}

#[tokio::test]
async fn editing_worktree_does_not_touch_source() {
    let fx = fixture().await;
    let plan = fx.plan(&TaskId::generate()).await;
    fx.mgr.create(&plan).await.unwrap();
    let source_head = head(&fx.src);

    std::fs::write(plan.path.join("readme.txt"), "changed in task\n").unwrap();
    std::fs::write(plan.path.join("new.txt"), "new\n").unwrap();
    ok(&plan.path, &["add", "-A"]);
    ok(&plan.path, &["commit", "-q", "-m", "task work"]);
    assert_ne!(head(&plan.path), source_head);

    assert_eq!(head(&fx.src), source_head);
    assert_eq!(ok(&fx.src, &["symbolic-ref", "--short", "HEAD"]), "main");
    assert_eq!(ok(&fx.src, &["status", "--porcelain"]), "");
    assert_eq!(
        std::fs::read_to_string(fx.src.join("readme.txt")).unwrap(),
        "source\n"
    );
    assert!(!fx.src.join("new.txt").exists());
}

#[tokio::test]
async fn create_is_idempotent() {
    let fx = fixture().await;
    let plan = fx.plan(&TaskId::generate()).await;
    let first = fx.mgr.create(&plan).await.unwrap();
    assert!(!first.already_existed);
    let refs = branches(&fx.src);
    let folders = entries(&fx.root);

    let second = fx.mgr.create(&plan).await.unwrap();
    assert!(second.already_existed);
    assert!(!second.reused_existing_branch);
    assert_eq!(second.plan, plan);
    assert_eq!(second.base_sha, first.base_sha);
    assert_eq!(branches(&fx.src), refs, "no new branch");
    assert_eq!(entries(&fx.root), folders, "no new folder");
}

#[tokio::test]
async fn branch_only_partial_is_completed_by_reuse() {
    let fx = fixture().await;
    let plan = fx.plan(&TaskId::generate()).await;
    // Simulated crash after `git branch`: the branch exists, no worktree.
    ok(&fx.src, &["branch", "--no-track", &plan.branch, "HEAD"]);
    let tip = head(&fx.src);
    // The source moves on afterwards; the reused branch keeps its own tip.
    ok(&fx.src, &["commit", "-q", "--allow-empty", "-m", "later"]);
    assert_ne!(head(&fx.src), tip);

    let created = fx.mgr.create(&plan).await.unwrap();
    assert!(created.reused_existing_branch && !created.already_existed);
    assert_eq!(created.base_sha, tip);
    assert_eq!(head(&plan.path), tip);
    assert_eq!(
        ok(&plan.path, &["symbolic-ref", "--short", "HEAD"]),
        plan.branch
    );
}

#[tokio::test]
async fn existing_unregistered_folder_is_orphan_and_kept() {
    let fx = fixture().await;
    let plan = fx.plan(&TaskId::generate()).await;
    std::fs::create_dir_all(&plan.path).unwrap();
    std::fs::write(plan.path.join("user file.txt"), "keep me\n").unwrap();
    let before = branches(&fx.src);

    let r = fx.mgr.create(&plan).await;
    assert!(
        matches!(&r, Err(WorktreeError::Orphan { path }) if *path == plan.path),
        "{r:?}"
    );
    assert_eq!(
        std::fs::read_to_string(plan.path.join("user file.txt")).unwrap(),
        "keep me\n"
    );
    assert_eq!(
        entries(&plan.path),
        BTreeSet::from(["user file.txt".to_string()])
    );
    assert!(!branch_exists(&fx.src, &plan.branch));
    assert_eq!(branches(&fx.src), before);
}

#[tokio::test]
async fn branch_and_unregistered_folder_crash_keeps_both() {
    let fx = fixture().await;
    let plan = fx.plan(&TaskId::generate()).await;
    // Simulated crash after `git branch` and after a partial folder appeared, but before Git
    // registered the worktree. Reconciliation must not delete either side of the partial state.
    ok(&fx.src, &["branch", "--no-track", &plan.branch, "HEAD"]);
    std::fs::create_dir_all(&plan.path).unwrap();
    std::fs::write(plan.path.join("partial.txt"), "partial\n").unwrap();
    let before = branches(&fx.src);

    let r = fx.mgr.create(&plan).await;
    assert!(
        matches!(&r, Err(WorktreeError::Orphan { path }) if *path == plan.path),
        "{r:?}"
    );
    assert!(branch_exists(&fx.src, &plan.branch));
    assert_eq!(branches(&fx.src), before);
    assert_eq!(
        std::fs::read_to_string(plan.path.join("partial.txt")).unwrap(),
        "partial\n"
    );
    assert_eq!(
        entries(&plan.path),
        BTreeSet::from(["partial.txt".to_string()])
    );
}

#[tokio::test]
async fn create_revalidates_same_path_after_registration_changed() {
    let fx = fixture().await;
    let plan = fx.plan(&TaskId::generate()).await;
    fx.mgr.create(&plan).await.unwrap();

    // The recorded path is later registered for another branch. A restarted manager must
    // revalidate the same path instead of treating the old plan as still owned by this task.
    ok(&fx.src, &["worktree", "remove", s(&plan.path)]);
    ok(&fx.src, &["branch", "other"]);
    ok(&fx.src, &["worktree", "add", s(&plan.path), "other"]);
    let restarted = fx
        .manager(std::slice::from_ref(&fx.src), fx.root.clone())
        .unwrap();

    let r = restarted.create(&plan).await;
    assert!(
        matches!(&r, Err(WorktreeError::Orphan { path }) if *path == plan.path),
        "{r:?}"
    );
    assert_eq!(
        ok(&plan.path, &["symbolic-ref", "--short", "HEAD"]),
        "other"
    );
    assert!(branch_exists(&fx.src, &plan.branch));
    assert!(branch_exists(&fx.src, "other"));
}

#[tokio::test]
async fn branch_checked_out_elsewhere_is_rejected() {
    let fx = fixture().await;
    let plan = fx.plan(&TaskId::generate()).await;
    let other = fx.base.join("other place");
    ok(&fx.src, &["branch", "--no-track", &plan.branch, "HEAD"]);
    ok(&fx.src, &["worktree", "add", s(&other), &plan.branch]);

    let r = fx.mgr.create(&plan).await;
    assert!(matches!(r, Err(WorktreeError::BranchInUse)), "{r:?}");
    assert!(!plan.path.exists());
    assert!(branch_exists(&fx.src, &plan.branch));
    assert_eq!(
        ok(&other, &["symbolic-ref", "--short", "HEAD"]),
        plan.branch
    );
}

#[tokio::test]
async fn outside_scope_repo_rejected_without_git_writes() {
    let fx = fixture().await;
    let other = fx.base.join("other repo");
    init_repo(&other);
    let before = branches(&other);
    let id = TaskId::generate();

    // A repository outside every approved root.
    let r = fx.mgr.plan(s(&other), &id).await;
    assert!(matches!(r, Err(WorktreeError::Scope(_))), "{r:?}");

    // A forged plan whose repository was approved by another scope is refused by `create`.
    let wide = WorkspaceScope::new(std::slice::from_ref(&fx.base)).unwrap();
    let ScopeDecision::Allow(repo) = wide.check(s(&other), None, PathIntent::Read) else {
        panic!("wide scope must allow the other repository");
    };
    let slug = slug_for_task(&id);
    let forged = WorktreePlan {
        repo,
        branch: format!("agentdock/task-{slug}"),
        path: fx.root.join(format!("task-{slug}")),
    };
    let r = fx.mgr.create(&forged).await;
    assert!(matches!(r, Err(WorktreeError::Scope(_))), "{r:?}");
    assert_eq!(branches(&other), before);
    assert!(!forged.path.exists());

    // An approved subdirectory whose repository top level lies outside the approved root.
    let sub = fx.src.join("sub dir");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("f.txt"), "f\n").unwrap();
    ok(&fx.src, &["add", "-A"]);
    ok(&fx.src, &["commit", "-q", "-m", "sub"]);
    let src_before = branches(&fx.src);
    let narrow = fx
        .manager(std::slice::from_ref(&sub), fx.base.join("narrow.worktrees"))
        .unwrap();
    let r = narrow.plan(s(&sub), &id).await;
    assert!(matches!(r, Err(WorktreeError::Scope(_))), "{r:?}");
    assert_eq!(branches(&fx.src), src_before);
}

#[tokio::test]
async fn traversal_input_rejected() {
    let fx = fixture().await;
    let other = fx.base.join("other");
    init_repo(&other);
    let input = fx.src.join("..").join("other");
    let r = fx.mgr.plan(s(&input), &TaskId::generate()).await;
    assert!(matches!(r, Err(WorktreeError::Scope(_))), "{r:?}");
    assert_eq!(
        branches(&other),
        BTreeSet::from(["refs/heads/main".to_string()])
    );
}

#[tokio::test]
async fn non_repository_rejected() {
    let fx = fixture().await;
    let plain = fx.base.join("plain folder");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::write(plain.join("a.txt"), "a\n").unwrap();
    let mgr = fx
        .manager(
            std::slice::from_ref(&plain),
            fx.base.join("plain.worktrees"),
        )
        .unwrap();
    let r = mgr.plan(s(&plain), &TaskId::generate()).await;
    assert!(matches!(r, Err(WorktreeError::NotARepository)), "{r:?}");
    assert_eq!(entries(&plain), BTreeSet::from(["a.txt".to_string()]));
}

#[tokio::test]
async fn empty_repository_rejected() {
    let fx = fixture().await;
    let empty = fx.base.join("empty repo");
    std::fs::create_dir_all(&empty).unwrap();
    ok(&empty, &["init", "-q", "-b", "main"]);
    let root = fx.base.join("empty repo.worktrees");
    let mgr = fx
        .manager(std::slice::from_ref(&empty), root.clone())
        .unwrap();
    let plan = mgr.plan(s(&empty), &TaskId::generate()).await.unwrap();
    let r = mgr.create(&plan).await;
    assert!(matches!(r, Err(WorktreeError::NoCommits)), "{r:?}");
    assert!(branches(&empty).is_empty());
    assert!(!root.exists(), "nothing is created for an empty repository");
}

#[tokio::test]
async fn root_overlap_rejected() {
    let fx = fixture().await;
    let sources = std::slice::from_ref(&fx.src);
    // Root inside the source root.
    let r = fx.manager(sources, fx.src.join("wt"));
    assert!(matches!(r, Err(WorktreeError::RootOverlap)), "{r:?}");
    // Root equal to the source root.
    let r = fx.manager(sources, fx.src.clone());
    assert!(matches!(r, Err(WorktreeError::RootOverlap)), "{r:?}");
    // Source root inside the worktree root.
    let r = fx.manager(sources, fx.base.clone());
    assert!(matches!(r, Err(WorktreeError::RootOverlap)), "{r:?}");
    // A sibling that only shares a string prefix does not overlap (component comparison).
    assert!(fx.manager(sources, fx.base.join("src repo2")).is_ok());
    // WT-9: a differently cased root inside the source root still overlaps on Windows.
    #[cfg(windows)]
    {
        let upper = PathBuf::from(s(&fx.src).to_uppercase()).join("wt");
        let r = fx.manager(sources, upper);
        assert!(matches!(r, Err(WorktreeError::RootOverlap)), "{r:?}");
    }
}

fn make_dir_link(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    junction::create(target, link).unwrap();
}

#[tokio::test]
async fn root_link_rejected() {
    let fx = fixture().await;
    let sources = std::slice::from_ref(&fx.src);
    let real = fx.base.join("real root");
    std::fs::create_dir_all(&real).unwrap();
    let link = fx.base.join("link root");
    make_dir_link(&real, &link);

    // The root itself is a symlink (Unix) / junction (Windows).
    let r = fx.manager(sources, link.clone());
    assert!(matches!(r, Err(WorktreeError::RootIsLink)), "{r:?}");
    // A link in an ancestor of a root that does not exist yet.
    let r = fx.manager(sources, link.join("nested"));
    assert!(matches!(r, Err(WorktreeError::RootIsLink)), "{r:?}");

    // The root becomes a link after `new`: `create` checks again before creating anything.
    let late = fx.base.join("late root");
    let mgr = fx.manager(sources, late.clone()).unwrap();
    let plan = mgr.plan(s(&fx.src), &TaskId::generate()).await.unwrap();
    make_dir_link(&real, &late);
    let before = branches(&fx.src);
    let r = mgr.create(&plan).await;
    assert!(matches!(r, Err(WorktreeError::RootIsLink)), "{r:?}");
    assert_eq!(branches(&fx.src), before, "no branch before the root check");
    assert!(
        entries(&real).is_empty(),
        "nothing written through the link"
    );
}

#[tokio::test]
async fn concurrent_creations_get_distinct_folders() {
    let fx = fixture().await;
    let (a, b, c) = (
        fx.plan(&TaskId::generate()).await,
        fx.plan(&TaskId::generate()).await,
        fx.plan(&TaskId::generate()).await,
    );
    let (ra, rb, rc) = tokio::join!(fx.mgr.create(&a), fx.mgr.create(&b), fx.mgr.create(&c));
    let created = [ra.unwrap(), rb.unwrap(), rc.unwrap()];
    assert!(created.iter().all(|c| !c.already_existed));
    let paths: BTreeSet<_> = created.iter().map(|c| c.plan.path.clone()).collect();
    let names: BTreeSet<_> = created.iter().map(|c| c.plan.branch.clone()).collect();
    assert_eq!(paths.len(), 3);
    assert_eq!(names.len(), 3);
    for c in &created {
        assert_eq!(
            ok(&c.plan.path, &["symbolic-ref", "--short", "HEAD"]),
            c.plan.branch
        );
    }
    assert_eq!(entries(&fx.root).len(), 3);
    let task_branches = branches(&fx.src)
        .into_iter()
        .filter(|b| b.starts_with("refs/heads/agentdock/task-"))
        .count();
    assert_eq!(task_branches, 3);
}

#[tokio::test]
async fn concurrent_same_task_creates_once() {
    let fx = fixture().await;
    let plan = fx.plan(&TaskId::generate()).await;
    let (r1, r2) = tokio::join!(fx.mgr.create(&plan), fx.mgr.create(&plan));
    let (r1, r2) = (r1.unwrap(), r2.unwrap());
    let existed = [r1.already_existed, r2.already_existed];
    assert_eq!(existed.iter().filter(|x| **x).count(), 1, "{existed:?}");
    assert_eq!(
        branches(&fx.src)
            .into_iter()
            .filter(|b| *b == format!("refs/heads/{}", plan.branch))
            .count(),
        1
    );
    assert_eq!(entries(&fx.root).len(), 1);
}

/// Makes `git worktree add` fail after the branch exists. Returns `None` when the platform
/// variant cannot run (Unix as root), after printing why.
#[cfg(unix)]
fn break_checkout(fx: &Fx) -> Option<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(&fx.root).unwrap();
    std::fs::set_permissions(&fx.root, std::fs::Permissions::from_mode(0o555)).unwrap();
    // Root (common in containers) ignores the mode: detect it by trying to write.
    let probe = fx.root.join("probe");
    if std::fs::create_dir(&probe).is_ok() {
        std::fs::remove_dir(&probe).unwrap();
        println!("skipped: running as root");
        return None;
    }
    Some(())
}

#[cfg(unix)]
fn restore_checkout(fx: &Fx) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&fx.root, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Windows: a committed file with a reserved device name (`aux.txt`) cannot be checked out.
#[cfg(windows)]
fn break_checkout(fx: &Fx) -> Option<()> {
    let mut child = plain_git(&fx.src)
        .args(["hash-object", "-w", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"reserved\n")
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let blob = String::from_utf8(out.stdout).unwrap().trim().to_string();
    ok(
        &fx.src,
        &[
            // Only this fixture step turns the NTFS name checks off, so the index accepts the
            // name; the wrapper's checkout runs with the default (on) and refuses it.
            "-c",
            "core.protectNTFS=false",
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("100644,{blob},aux.txt"),
        ],
    );
    ok(&fx.src, &["commit", "-q", "-m", "reserved name"]);
    Some(())
}

#[cfg(windows)]
fn restore_checkout(_fx: &Fx) {}

#[tokio::test]
async fn failed_checkout_removes_only_new_branch() {
    let fx = fixture().await;
    let fresh = fx.plan(&TaskId::generate()).await;
    let reused = fx.plan(&TaskId::generate()).await;
    if break_checkout(&fx).is_none() {
        return;
    }
    // A branch that existed before the attempt (an earlier crash) must survive the failure.
    ok(&fx.src, &["branch", "--no-track", &reused.branch, "HEAD"]);
    let before = branches(&fx.src);

    let r = fx.mgr.create(&fresh).await;
    let leftover = fresh.path.exists();
    let r2 = fx.mgr.create(&reused).await;
    restore_checkout(&fx);

    let Err(WorktreeError::GitFailed { detail, undo }) = r else {
        panic!("expected GitFailed, got {r:?}");
    };
    assert!(!detail.is_empty());
    assert!(
        !branch_exists(&fx.src, &fresh.branch),
        "the branch this attempt created is deleted ({undo})"
    );
    assert!(undo.contains("deleted"), "{undo}");
    assert!(undo.contains(&fresh.branch), "{undo}");
    if leftover {
        assert!(fresh.path.exists(), "a leftover folder is never deleted");
        assert!(undo.contains("kept"), "{undo}");
    }

    // Same failure with a branch from before the attempt: it is kept.
    let Err(WorktreeError::GitFailed { undo, .. }) = r2 else {
        panic!("expected GitFailed, got {r2:?}");
    };
    assert!(branch_exists(&fx.src, &reused.branch), "{undo}");
    assert!(undo.contains("kept"), "{undo}");
    assert_eq!(branches(&fx.src), before, "no other branch changed");
}

/// A `git` that answers `worktree add` with the text of `answer` and exit code 128 while that file
/// exists, and is the real git otherwise.
#[cfg(unix)]
async fn failing_worktree_add(fx: &Fx, answer: &Path) -> WorktreeManager {
    let script = fx.base.join("fake git");
    let real = git_exe();
    exe::write_exec_script(
        &script,
        &format!(
            "#!/bin/sh\ncase \" $* \" in\n*' worktree add '*)\n  if [ -f '{answer}' ]; then \
             cat '{answer}' >&2; exit 128; fi;;\nesac\nexec '{real}' \"$@\"\n",
            answer = answer.display(),
            real = real.display(),
        ),
    );
    let git = Git::discover(
        Some(&script),
        &path_dirs(),
        fx.base.join("empty hooks"),
        Arc::new(Redactor::new(&[], &[])),
    )
    .await
    .unwrap();
    WorktreeManager::new(
        git,
        WorkspaceScope::new(std::slice::from_ref(&fx.src)).unwrap(),
        fx.root.clone(),
    )
    .unwrap()
}

/// A refused symbolic link has its own error, and is rolled back exactly like `GitFailed`.
#[cfg(unix)]
#[tokio::test]
async fn symlink_error_rolls_back() {
    let fx = fixture().await;
    let answer = fx.base.join("worktree add stderr");
    let mgr = failing_worktree_add(&fx, &answer).await;
    let symlink = "Preparing worktree (checking out 'x')\n\
                   error: unable to create symlink link: Permission denied\n\
                   fatal: Could not reset index file to revision 'HEAD'.\n";
    let other = symlink.replace(
        "symlink link: Permission denied",
        "file a: Permission denied",
    );
    let fresh = fx.plan(&TaskId::generate()).await;
    let reused = fx.plan(&TaskId::generate()).await;
    ok(&fx.src, &["branch", "--no-track", &reused.branch, "HEAD"]);
    let before = branches(&fx.src);

    for plan in [&fresh, &reused] {
        std::fs::write(&answer, &other).unwrap();
        let r = mgr.create(plan).await;
        let Err(WorktreeError::GitFailed { undo: expected, .. }) = r else {
            panic!("expected GitFailed, got {r:?}");
        };
        std::fs::write(&answer, symlink).unwrap();
        let r = mgr.create(plan).await;
        let Err(WorktreeError::SymlinkNotPermitted { undo }) = r else {
            panic!("expected SymlinkNotPermitted, got {r:?}");
        };
        assert_eq!(undo, expected);
        assert_eq!(branches(&fx.src), before, "{undo}");
        assert!(!plan.path.exists());
    }

    // Once Git may create the link, the same plan works.
    std::fs::remove_file(&answer).unwrap();
    let created = mgr.create(&fresh).await.unwrap();
    assert!(!created.reused_existing_branch && !created.already_existed);
}

// ---- Round 2 (review of PR #120) ----

/// A plan built by hand whose `repo` is an approved subdirectory, not the repository top level
/// (which lies outside the approved root): `create` must refuse it without any Git write.
#[tokio::test]
async fn forged_subdirectory_plan_is_rejected() {
    let fx = fixture().await;
    let sub = fx.src.join("sub dir");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("f.txt"), "f\n").unwrap();
    ok(&fx.src, &["add", "-A"]);
    ok(&fx.src, &["commit", "-q", "-m", "sub"]);
    let before = branches(&fx.src);
    let root = fx.base.join("narrow.worktrees");
    let narrow = fx
        .manager(std::slice::from_ref(&sub), root.clone())
        .unwrap();
    let scope = WorkspaceScope::new(std::slice::from_ref(&sub)).unwrap();
    let ScopeDecision::Allow(repo) = scope.check(s(&sub), None, PathIntent::Read) else {
        panic!("the subdirectory is approved");
    };
    let slug = slug_for_task(&TaskId::generate());
    let forged = WorktreePlan {
        repo,
        branch: format!("agentdock/task-{slug}"),
        path: root.join(format!("task-{slug}")),
    };
    let r = narrow.create(&forged).await;
    assert!(matches!(r, Err(WorktreeError::Scope(_))), "{r:?}");
    assert_eq!(
        branches(&fx.src),
        before,
        "no branch in the outer repository"
    );
    assert!(!root.exists(), "no worktree root created");
}

/// The commit the test moves the task branch to inside the hook. On Windows it holds a file
/// named `aux.txt`, so checking it out fails; `main` and the index are left unchanged.
#[cfg(windows)]
fn moved_commit(fx: &Fx) -> String {
    let mut child = plain_git(&fx.src)
        .args(["hash-object", "-w", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"reserved\n")
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    let blob = String::from_utf8(out.stdout).unwrap().trim().to_string();
    ok(
        &fx.src,
        &[
            "-c",
            "core.protectNTFS=false",
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("100644,{blob},aux.txt"),
        ],
    );
    let tree = ok(&fx.src, &["-c", "core.protectNTFS=false", "write-tree"]);
    let commit = ok(
        &fx.src,
        &["commit-tree", &tree, "-p", "HEAD", "-m", "moved"],
    );
    ok(&fx.src, &["reset", "-q"]);
    commit
}

/// Unix: any other commit; the checkout fails because the root is read-only.
#[cfg(unix)]
fn moved_commit(fx: &Fx) -> String {
    ok(
        &fx.src,
        &["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "moved"],
    )
}

/// The branch this attempt created moves before the rollback (someone committed to it): the
/// compare-and-delete must fail and keep it.
#[tokio::test]
async fn rollback_keeps_a_branch_that_moved() {
    let fx = fixture().await;
    let plan = fx.plan(&TaskId::generate()).await;
    let moved = moved_commit(&fx);
    #[cfg(unix)]
    if break_checkout(&fx).is_none() {
        return;
    }
    let (src, branch_ref, target) = (
        fx.src.clone(),
        format!("refs/heads/{}", plan.branch),
        moved.clone(),
    );
    let mut hook = move || {
        ok(&src, &["update-ref", &branch_ref, &target]);
    };
    let r = fx.mgr.create_with_hook(&plan, &mut hook).await;
    restore_checkout(&fx);
    let Err(WorktreeError::GitFailed { undo, .. }) = r else {
        panic!("expected GitFailed, got {r:?}");
    };
    assert!(branch_exists(&fx.src, &plan.branch), "{undo}");
    assert_eq!(
        ok(
            &fx.src,
            &["rev-parse", &format!("refs/heads/{}", plan.branch)]
        ),
        moved
    );
    assert!(undo.contains("kept"), "{undo}");
}

/// Another worktree starts using the branch before the rollback: the branch is kept and the
/// other worktree is untouched.
#[tokio::test]
async fn rollback_keeps_a_branch_used_by_another_worktree() {
    let fx = fixture().await;
    let plan = fx.plan(&TaskId::generate()).await;
    let elsewhere = fx.base.join("elsewhere wt");
    let (src, branch, other) = (fx.src.clone(), plan.branch.clone(), elsewhere.clone());
    let mut hook = move || {
        ok(&src, &["worktree", "add", s(&other), &branch]);
    };
    let r = fx.mgr.create_with_hook(&plan, &mut hook).await;
    let Err(WorktreeError::GitFailed { undo, .. }) = r else {
        panic!("expected GitFailed, got {r:?}");
    };
    assert!(branch_exists(&fx.src, &plan.branch), "{undo}");
    assert!(undo.contains("kept"), "{undo}");
    assert_eq!(
        ok(&elsewhere, &["symbolic-ref", "--short", "HEAD"]),
        plan.branch
    );
    assert!(!plan.path.exists());
}

/// A registered worktree whose folder was replaced by a link is not returned as existing.
#[tokio::test]
async fn registered_worktree_replaced_by_link_is_not_reused() {
    let fx = fixture().await;
    let plan = fx.plan(&TaskId::generate()).await;
    fx.mgr.create(&plan).await.unwrap();
    let moved = fx.base.join("moved away");
    std::fs::rename(&plan.path, &moved).unwrap();
    make_dir_link(&moved, &plan.path);
    let r = fx.mgr.create(&plan).await;
    assert!(
        matches!(&r, Err(WorktreeError::GitFailed { undo, .. }) if undo.contains("nothing was changed")),
        "{r:?}"
    );
    assert!(moved.join("readme.txt").exists());
    assert!(branch_exists(&fx.src, &plan.branch));
}

// ---- Round 3 (review of PR #120) ----

/// `WorktreePlan` has public fields: a hand-made `path` outside the root, inside the source,
/// with another slug, or with `..` in it is refused before any Git write.
#[tokio::test]
async fn forged_plan_paths_are_rejected() {
    let fx = fixture().await;
    let id = TaskId::generate();
    let plan = fx.plan(&id).await;
    let slug = slug_for_task(&id);
    let other_slug = slug_for_task(&TaskId::generate());
    let before = branches(&fx.src);
    let cases = [
        fx.base.join("x"),
        fx.src.join("x"),
        fx.root.join(format!("task-{other_slug}")),
        fx.root.join("x").join("..").join(format!("task-{slug}")),
    ];
    for path in cases {
        let forged = WorktreePlan {
            path: path.clone(),
            ..plan.clone()
        };
        let r = fx.mgr.create(&forged).await;
        assert!(
            matches!(r, Err(WorktreeError::Git(GitError::BadArgument))),
            "{path:?}: {r:?}"
        );
        assert!(!path.exists(), "{path:?} was created");
        assert!(
            !plan.path.exists(),
            "{path:?}: the planned folder was created"
        );
        assert_eq!(branches(&fx.src), before, "{path:?}: a branch was created");
    }
}

/// `plan.repo` must be the repository top level, even when a subdirectory of an approved
/// repository is itself approved.
#[tokio::test]
async fn forged_plan_with_repo_subdirectory_is_rejected() {
    let fx = fixture().await;
    let sub = fx.src.join("sub dir");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("f.txt"), "f\n").unwrap();
    ok(&fx.src, &["add", "-A"]);
    ok(&fx.src, &["commit", "-q", "-m", "sub"]);
    let plan = fx.plan(&TaskId::generate()).await;
    let scope = WorkspaceScope::new(std::slice::from_ref(&fx.src)).unwrap();
    let ScopeDecision::Allow(repo) = scope.check(s(&sub), None, PathIntent::Read) else {
        panic!("the subdirectory is approved");
    };
    let before = branches(&fx.src);
    let forged = WorktreePlan {
        repo,
        ..plan.clone()
    };
    let r = fx.mgr.create(&forged).await;
    assert!(matches!(r, Err(WorktreeError::NotARepository)), "{r:?}");
    assert_eq!(branches(&fx.src), before);
    assert!(!plan.path.exists());
}

/// The root's parent becomes a link after `new`: nothing is created through it, not even the
/// empty root directory.
#[tokio::test]
async fn root_parent_link_after_new_writes_nothing() {
    let fx = fixture().await;
    let parent = fx.base.join("late parent");
    let mgr = fx
        .manager(std::slice::from_ref(&fx.src), parent.join("wt root"))
        .unwrap();
    let plan = mgr.plan(s(&fx.src), &TaskId::generate()).await.unwrap();
    let target = fx.base.join("link target");
    std::fs::create_dir_all(&target).unwrap();
    make_dir_link(&target, &parent);
    let before = branches(&fx.src);
    let r = mgr.create(&plan).await;
    assert!(matches!(r, Err(WorktreeError::RootIsLink)), "{r:?}");
    assert!(entries(&target).is_empty(), "written through the link");
    assert_eq!(branches(&fx.src), before);
}

/// The same task reached through the main working tree and through a linked worktree of the
/// same repository: both share one lock, so exactly one creates and the other finds it.
#[tokio::test]
async fn same_repository_through_linked_worktree_shares_the_lock() {
    let fx = fixture().await;
    let linked = fx.base.join("linked wt");
    ok(
        &fx.src,
        &["worktree", "add", "-q", "-b", "side", s(&linked)],
    );
    let mgr = fx
        .manager(&[fx.src.clone(), linked.clone()], fx.root.clone())
        .unwrap();
    let id = TaskId::generate();
    let via_main = mgr.plan(s(&fx.src), &id).await.unwrap();
    let via_linked = mgr.plan(s(&linked), &id).await.unwrap();
    assert_eq!(via_main.path, via_linked.path);
    assert_ne!(via_main.repo, via_linked.repo);
    let (a, b) = tokio::join!(mgr.create(&via_main), mgr.create(&via_linked));
    let (a, b) = (a.unwrap(), b.unwrap());
    let existed = [a.already_existed, b.already_existed];
    assert_eq!(existed.iter().filter(|x| **x).count(), 1, "{existed:?}");
    assert_eq!(
        ok(&via_main.path, &["symbolic-ref", "--short", "HEAD"]),
        via_main.branch
    );
}
