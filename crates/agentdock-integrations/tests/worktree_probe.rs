//! P5-3 integration tests: `WorktreeManager::probe`, `task_scope` and `probe_all`. Same temp
//! layout as `worktree_create.rs` (P5-2): `agent dock 測試-*/src repo/` (one commit) and the
//! worktree root `src repo.worktrees/`; the source scope is `src repo`. Git never reads the
//! user's configuration (see `isolate_git_env`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, OnceLock};

use agentdock_core::ids::TaskId;
use agentdock_core::redact::Redactor;
use agentdock_integrations::git::Git;
use agentdock_integrations::worktree::{WorktreeManager, WorktreePlan, WorktreeStatus};
use agentdock_policy::path_scope::{DenyReason, PathIntent, ScopeDecision, WorkspaceScope};

const IDENT: &[&str] = &[
    "-c",
    "user.name=t",
    "-c",
    "user.email=t@example.invalid",
    "-c",
    "commit.gpgsign=false",
];

static GIT_HOME: OnceLock<PathBuf> = OnceLock::new();

/// Points every variable git uses to find the user's configuration at a private directory, once
/// per test process, before the first git runs.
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
fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(git_exe())
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .arg("-C")
        .arg(dir)
        .args(IDENT)
        .args(args)
        .output()
        .unwrap()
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

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn make_dir_link(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    junction::create(target, link).unwrap();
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
    async fn plan(&self) -> WorktreePlan {
        self.mgr
            .plan(s(&self.src), &TaskId::generate())
            .await
            .unwrap()
    }

    async fn created(&self) -> WorktreePlan {
        let plan = self.plan().await;
        self.mgr.create(&plan).await.unwrap();
        plan
    }

    fn manager(&self, sources: &[PathBuf]) -> WorktreeManager {
        WorktreeManager::new(
            self.git.clone(),
            WorkspaceScope::new(sources).unwrap(),
            self.root.clone(),
        )
        .unwrap()
    }
}

async fn fixture() -> Fx {
    isolate_git_env();
    // Canonical temp base: the Windows runner's TEMP is an 8.3 short name.
    let tmp_base = dunce::canonicalize(std::env::temp_dir()).unwrap();
    let tmp = tempfile::Builder::new()
        .prefix("agent dock 測試-")
        .tempdir_in(tmp_base)
        .unwrap();
    let base = tmp.path().to_path_buf();
    let src = base.join("src repo");
    std::fs::create_dir_all(&src).unwrap();
    ok(&src, &["init", "-q", "-b", "main"]);
    std::fs::write(src.join("readme.txt"), "source\n").unwrap();
    ok(&src, &["add", "readme.txt"]);
    ok(&src, &["commit", "-q", "-m", "init"]);
    let root = WorktreeManager::default_root(&src);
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

fn check(scope: &WorkspaceScope, p: &Path) -> ScopeDecision {
    scope.check(s(p), None, PathIntent::Read)
}

#[tokio::test]
async fn ready_after_create() {
    let fx = fixture().await;
    let a = fx.created().await;
    let head = ok(&a.path, &["rev-parse", "HEAD"]);
    assert_eq!(
        fx.mgr.probe(&a).await,
        WorktreeStatus::Ready { head_sha: head }
    );
}

#[tokio::test]
async fn ready_after_manager_restart() {
    let fx = fixture().await;
    let a = fx.created().await;
    let mgr = fx.manager(std::slice::from_ref(&fx.src));
    drop(fx.mgr);
    assert!(matches!(mgr.probe(&a).await, WorktreeStatus::Ready { .. }));
    // `probe_all` keeps the order and pairs every plan with its status.
    let missing = mgr.plan(s(&fx.src), &TaskId::generate()).await.unwrap();
    let all = mgr.probe_all(&[a.clone(), missing.clone()]).await;
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].0, a);
    assert!(matches!(all[0].1, WorktreeStatus::Ready { .. }));
    assert_eq!(all[1], (missing, WorktreeStatus::Missing));
}

#[tokio::test]
async fn branch_only_detected() {
    let fx = fixture().await;
    let a = fx.plan().await;
    ok(&fx.src, &["branch", "--no-track", &a.branch]);
    assert_eq!(fx.mgr.probe(&a).await, WorktreeStatus::BranchOnly);
}

#[tokio::test]
async fn branch_only_reconciles_after_manager_restart() {
    let fx = fixture().await;
    let a = fx.plan().await;
    // Crash point: the branch was created, but `git worktree add` never registered a worktree.
    ok(&fx.src, &["branch", "--no-track", &a.branch]);
    let branch_tip = ok(&fx.src, &["rev-parse", &format!("refs/heads/{}", a.branch)]);
    ok(&fx.src, &["commit", "-q", "--allow-empty", "-m", "later"]);

    let restarted = fx.manager(std::slice::from_ref(&fx.src));
    drop(fx.mgr);
    assert_eq!(restarted.probe(&a).await, WorktreeStatus::BranchOnly);
    let created = restarted.create(&a).await.unwrap();
    assert!(created.reused_existing_branch && !created.already_existed);
    assert_eq!(created.base_sha, branch_tip);
    assert_eq!(
        restarted.probe(&a).await,
        WorktreeStatus::Ready {
            head_sha: branch_tip
        }
    );
    assert!(restarted.task_scope(&a).await.is_ok());
}

#[tokio::test]
async fn orphan_folder_detected_and_kept() {
    let fx = fixture().await;
    let a = fx.plan().await;
    std::fs::create_dir_all(&a.path).unwrap();
    std::fs::write(a.path.join("user file.txt"), "keep").unwrap();
    assert_eq!(
        fx.mgr.probe(&a).await,
        WorktreeStatus::Orphan {
            registered_branch: None
        }
    );
    assert!(a.path.join("user file.txt").is_file());
    assert!(fx.mgr.task_scope(&a).await.is_err());
}

#[tokio::test]
async fn registration_changed_to_other_branch_revokes() {
    let fx = fixture().await;
    let a = fx.created().await;
    assert!(fx.mgr.task_scope(&a).await.is_ok());
    ok(&fx.src, &["worktree", "remove", s(&a.path)]);
    ok(&fx.src, &["branch", "other"]);
    ok(&fx.src, &["worktree", "add", s(&a.path), "other"]);
    let expected = WorktreeStatus::Orphan {
        registered_branch: Some("refs/heads/other".to_string()),
    };
    assert_eq!(fx.mgr.probe(&a).await, expected);
    assert_eq!(fx.mgr.task_scope(&a).await.unwrap_err(), expected);
}

#[tokio::test]
async fn folder_replaced_by_link_is_relocated() {
    let fx = fixture().await;
    let a = fx.created().await;
    assert!(fx.mgr.task_scope(&a).await.is_ok());
    // Symlink on Unix, junction on Windows (runs on windows-latest).
    let moved = fx.base.join("moved away");
    std::fs::rename(&a.path, &moved).unwrap();
    make_dir_link(&moved, &a.path);
    assert_eq!(fx.mgr.probe(&a).await, WorktreeStatus::Relocated);
    assert_eq!(
        fx.mgr.task_scope(&a).await.unwrap_err(),
        WorktreeStatus::Relocated
    );
}

#[tokio::test]
async fn moved_registration_is_relocated() {
    let fx = fixture().await;
    let a = fx.created().await;
    // `git worktree move`: the task branch is now registered at another path.
    ok(
        &fx.src,
        &[
            "worktree",
            "move",
            s(&a.path),
            s(&fx.base.join("elsewhere")),
        ],
    );
    assert_eq!(fx.mgr.probe(&a).await, WorktreeStatus::Relocated);
    assert!(fx.mgr.task_scope(&a).await.is_err());
}

#[tokio::test]
async fn nested_registered_worktree_revokes() {
    let fx = fixture().await;
    let a = fx.created().await;
    let b = fx.created().await;
    // A sibling whose name only extends A's folder name is not nested (component boundary).
    let a_name = a.path.file_name().unwrap().to_str().unwrap();
    let sibling = fx.root.join(format!("{a_name}b"));
    ok(&fx.src, &["worktree", "add", "-q", "--detach", s(&sibling)]);
    assert!(fx.mgr.task_scope(&a).await.is_ok());
    // B's worktree moved inside A: A's scope would contain B's files.
    let nested = a.path.join("nested b");
    ok(&fx.src, &["worktree", "move", s(&b.path), s(&nested)]);
    assert_eq!(fx.mgr.probe(&b).await, WorktreeStatus::Relocated);
    assert_eq!(fx.mgr.probe(&a).await, WorktreeStatus::Relocated);
    assert_eq!(
        fx.mgr.task_scope(&a).await.unwrap_err(),
        WorktreeStatus::Relocated
    );
}

#[tokio::test]
async fn revoked_source_root_is_unavailable() {
    let fx = fixture().await;
    let a = fx.created().await;
    let other = fx.base.join("other source");
    std::fs::create_dir_all(&other).unwrap();
    let revoked = fx.manager(&[other]);
    assert!(matches!(
        revoked.probe(&a).await,
        WorktreeStatus::RepositoryUnavailable { .. }
    ));
    assert!(revoked.task_scope(&a).await.is_err());
    // The repository deleted: no panic, unavailable.
    std::fs::remove_dir_all(&fx.src).unwrap();
    match fx.mgr.probe(&a).await {
        WorktreeStatus::RepositoryUnavailable { reason } => {
            assert!(
                !reason.is_empty() && reason.chars().count() <= 240,
                "{reason}"
            )
        }
        other => panic!("expected RepositoryUnavailable, got {other:?}"),
    }
}

#[tokio::test]
async fn forged_plan_never_gets_scope() {
    let fx = fixture().await;
    let a = fx.created().await;
    // The source repository's own main working tree is registered with `refs/heads/main`.
    let source = WorktreePlan {
        branch: "main".to_string(),
        path: fx.src.clone(),
        ..a.clone()
    };
    // Another folder below the root under the task branch name of A.
    let renamed = WorktreePlan {
        path: fx.root.join("task-000000000000"),
        ..a.clone()
    };
    // An approved subdirectory instead of the repository top level.
    let sub = fx.src.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let scope = WorkspaceScope::new(std::slice::from_ref(&fx.src)).unwrap();
    let ScopeDecision::Allow(sub) = check(&scope, &sub) else {
        panic!("sub not allowed")
    };
    let not_top = WorktreePlan {
        repo: sub,
        ..a.clone()
    };
    for plan in [source, renamed, not_top] {
        assert!(
            matches!(
                fx.mgr.probe(&plan).await,
                WorktreeStatus::RepositoryUnavailable { .. }
            ),
            "{plan:?}"
        );
        assert!(fx.mgr.task_scope(&plan).await.is_err(), "{plan:?}");
    }
}

#[tokio::test]
async fn missing_when_nothing_exists() {
    let fx = fixture().await;
    let a = fx.plan().await;
    assert_eq!(fx.mgr.probe(&a).await, WorktreeStatus::Missing);
    assert_eq!(
        fx.mgr.task_scope(&a).await.unwrap_err(),
        WorktreeStatus::Missing
    );
}

#[tokio::test]
async fn scope_contains_only_own_worktree() {
    let fx = fixture().await;
    let a = fx.created().await;
    let b = fx.created().await;
    let scope = fx.mgr.task_scope(&a).await.unwrap();
    assert_eq!(scope.roots().len(), 1);
    assert_eq!(scope.roots()[0], a.path);
    assert!(matches!(
        check(&scope, &a.path.join("readme.txt")),
        ScopeDecision::Allow(_)
    ));
    for outside in [b.path.join("readme.txt"), fx.src.join("readme.txt")] {
        assert_eq!(
            check(&scope, &outside),
            ScopeDecision::Deny(DenyReason::OutsideRoots),
            "{outside:?}"
        );
    }
}

#[tokio::test]
async fn sibling_reached_via_dotdot_is_denied() {
    let fx = fixture().await;
    let a = fx.created().await;
    let b = fx.created().await;
    let scope = fx.mgr.task_scope(&a).await.unwrap();
    let ScopeDecision::Allow(cwd) = scope.check(s(&a.path), None, PathIntent::Cwd) else {
        panic!("worktree is not a usable cwd")
    };
    let b_name = b.path.file_name().unwrap().to_str().unwrap();
    let mut inputs = vec![format!("../{b_name}/readme.txt")];
    // `\` is a separator only on Windows; on Unix it is part of one file name inside A.
    if cfg!(windows) {
        inputs.push(format!("..\\{b_name}\\readme.txt"));
    }
    for rel in inputs {
        let d = scope.check(&rel, Some(&cwd), PathIntent::Read);
        assert!(matches!(d, ScopeDecision::Deny(_)), "{rel}: {d:?}");
    }
}

#[tokio::test]
async fn sibling_reached_via_link_inside_worktree_is_denied() {
    let fx = fixture().await;
    let a = fx.created().await;
    let b = fx.created().await;
    // Symlink on Unix, junction on Windows (runs on windows-latest).
    make_dir_link(&b.path, &a.path.join("link"));
    // An untracked link inside A does not change A's registration.
    let scope = fx.mgr.task_scope(&a).await.unwrap();
    assert_eq!(
        check(&scope, &a.path.join("link").join("readme.txt")),
        ScopeDecision::Deny(DenyReason::ResolvesOutsideRoots)
    );
}

/// Everything a probe could change: refs (with targets), registrations and a recursive listing
/// (names, sizes, modification times; links are not followed) of the repository and the root.
fn snapshot(fx: &Fx) -> (String, String, BTreeMap<PathBuf, String>) {
    fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, String>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd {
            let p = e.unwrap().path();
            let m = std::fs::symlink_metadata(&p).unwrap();
            out.insert(
                p.clone(),
                format!("{:?} {} {:?}", m.file_type(), m.len(), m.modified().ok()),
            );
            if m.is_dir() && !m.file_type().is_symlink() && !is_junction(&p) {
                walk(&p, out);
            }
        }
    }
    let mut files = BTreeMap::new();
    walk(&fx.src, &mut files);
    walk(&fx.root, &mut files);
    (
        ok(
            &fx.src,
            &["for-each-ref", "--format=%(refname) %(objectname)"],
        ),
        ok(&fx.src, &["worktree", "list", "--porcelain"]),
        files,
    )
}

#[cfg(windows)]
fn is_junction(p: &Path) -> bool {
    junction::exists(p).unwrap_or(false)
}

#[cfg(not(windows))]
fn is_junction(_: &Path) -> bool {
    false
}

#[tokio::test]
async fn probe_never_writes() {
    let fx = fixture().await;
    let ready = fx.created().await;
    let branch_only = fx.plan().await;
    ok(&fx.src, &["branch", "--no-track", &branch_only.branch]);
    let orphan = fx.plan().await;
    std::fs::create_dir_all(&orphan.path).unwrap();
    let other_branch = fx.created().await;
    ok(&fx.src, &["worktree", "remove", s(&other_branch.path)]);
    ok(&fx.src, &["branch", "other"]);
    ok(
        &fx.src,
        &["worktree", "add", s(&other_branch.path), "other"],
    );
    let relocated = fx.created().await;
    let moved = fx.base.join("moved away");
    std::fs::rename(&relocated.path, &moved).unwrap();
    make_dir_link(&moved, &relocated.path);
    let missing = fx.plan().await;
    let other = fx.base.join("other source");
    std::fs::create_dir_all(&other).unwrap();
    let revoked = fx.manager(&[other]);

    let before = snapshot(&fx);
    let cases: [(&WorktreeManager, &WorktreePlan, &str); 7] = [
        (&fx.mgr, &ready, "Ready"),
        (&fx.mgr, &branch_only, "BranchOnly"),
        (&fx.mgr, &orphan, "Orphan { registered_branch: None"),
        (&fx.mgr, &other_branch, "Orphan { registered_branch: Some"),
        (&fx.mgr, &relocated, "Relocated"),
        (&fx.mgr, &missing, "Missing"),
        (&revoked, &ready, "RepositoryUnavailable"),
    ];
    for (mgr, plan, expected) in cases {
        let status = format!("{:?}", mgr.probe(plan).await);
        assert!(status.starts_with(expected), "{expected}: {status}");
        let _ = mgr.task_scope(plan).await;
        assert_eq!(snapshot(&fx), before, "{expected} changed something");
    }
    let all = fx
        .mgr
        .probe_all(&[ready, branch_only, orphan, other_branch, relocated, missing])
        .await;
    assert_eq!(all.len(), 6);
    assert_eq!(snapshot(&fx), before);
}
