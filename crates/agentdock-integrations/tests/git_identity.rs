//! `commit_all` without a commit identity. One test in its own binary: it points HOME of the whole
//! process at an empty Git configuration.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use agentdock_core::redact::Redactor;
use agentdock_integrations::git::write::{commit_all, WriteError};
use agentdock_integrations::git::Git;
use agentdock_policy::path_scope::{PathIntent, ScopeDecision, WorkspaceScope};

fn plain(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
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

#[tokio::test]
async fn commit_without_identity_commits_nothing_and_works_once_it_is_set() {
    let tmp = tempfile::Builder::new()
        .prefix("agent dock 測試-")
        .tempdir()
        .unwrap();
    let base = dunce::canonicalize(tmp.path()).unwrap();
    let (home, repo) = (base.join("home"), base.join("工作 repo"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    let global = home.join(".gitconfig");
    // `useConfigOnly`: git must not guess an identity from the host name.
    let config = "[user]\n\tuseConfigOnly = true\n[commit]\n\tgpgsign = false\n";
    std::fs::write(&global, config).unwrap();
    for key in ["HOME", "USERPROFILE", "XDG_CONFIG_HOME"] {
        std::env::set_var(key, &home);
    }
    for key in [
        "GIT_CONFIG_GLOBAL",
        "GIT_AUTHOR_NAME",
        "GIT_AUTHOR_EMAIL",
        "GIT_COMMITTER_NAME",
        "GIT_COMMITTER_EMAIL",
        "EMAIL",
    ] {
        std::env::remove_var(key);
    }

    plain(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    plain(&repo, &["add", "a.txt"]);
    let identity = ["-c", "user.name=t", "-c", "user.email=t@example.invalid"];
    plain(
        &repo,
        &[&identity[..], &["commit", "-q", "-m", "init"]].concat(),
    );
    let before = plain(&repo, &["rev-parse", "HEAD"]);

    let dirs: Vec<PathBuf> =
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
    let git = Git::discover(
        None,
        &dirs,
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

    std::fs::write(repo.join("b.txt"), "two\n").unwrap();
    let r = commit_all(&git, &wt, "add b").await;
    assert!(matches!(r, Err(WriteError::IdentityMissing)), "{r:?}");
    assert_eq!(plain(&repo, &["rev-parse", "HEAD"]), before, "no commit");
    assert_eq!(plain(&repo, &["diff", "--cached", "--name-only"]), "b.txt");
    assert_eq!(std::fs::read(repo.join("b.txt")).unwrap(), b"two\n");

    let named = config.replace(
        "[user]\n",
        "[user]\n\tname = t\n\temail = t@example.invalid\n",
    );
    std::fs::write(&global, named).unwrap();
    let done = commit_all(&git, &wt, "add b").await.unwrap();
    assert_ne!(done.head_sha, before);
    assert_eq!(plain(&repo, &["status", "--porcelain"]), "");
}
