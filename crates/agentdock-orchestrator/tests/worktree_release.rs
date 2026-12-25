//! P5-5 A: after `SessionRuntime::shutdown` nothing AgentDock started holds the worktree, not even
//! a process the agent started there, so the user can delete it. AgentDock never deletes a
//! worktree (#37); these tests do, because on Windows a process's working directory cannot be
//! deleted or renamed.

mod common;

use std::sync::Arc;
use std::time::Duration;

use agentdock_core::SessionOutcome;
use agentdock_orchestrator::{PermissionHandler, PromptOrigin, SessionRuntime};
use common::task_fx::{git_ok, isolate_git_env};
use common::*;
use tokio::sync::watch;

const START: Duration = Duration::from_secs(30);
const RELEASE: Duration = Duration::from_secs(5);

/// Processes whose working directory is `dir` or below it.
#[cfg(target_os = "linux")]
fn holders(dir: &std::path::Path) -> usize {
    let dir = std::fs::canonicalize(dir).unwrap();
    std::fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|e| std::fs::read_link(e.path().join("cwd")).ok())
        .filter(|cwd| cwd.starts_with(&dir))
        .count()
}

async fn shutdown_releases_worktree(tag: &str, outcome: SessionOutcome) {
    isolate_git_env();
    let mut env = Env::new(tag);
    let src = env.dir.path().join("src repo");
    std::fs::create_dir(&src).unwrap();
    git_ok(&src, &["init", "-q", "-b", "main"]);
    std::fs::write(src.join("readme.txt"), "source\n").unwrap();
    git_ok(&src, &["add", "readme.txt"]);
    git_ok(&src, &["commit", "-q", "-m", "init"]);
    let worktree = env.dir.path().join("src repo.worktrees").join("task 1");
    git_ok(
        &src,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "t1",
            worktree.to_str().unwrap(),
        ],
    );
    env.workdir = worktree.clone();

    let exe = unique_mock_copy(&env.dir, tag);
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let (_abort_tx, abort) = watch::channel(false);
    let rt = SessionRuntime::launch(
        Arc::clone(&env.store),
        Arc::clone(&env.artifacts),
        env.config(exe.clone(), "child-in-cwd", &[]),
        handler as Arc<dyn PermissionHandler>,
        abort,
    )
    .await
    .expect("launch");
    rt.prompt("hi", PromptOrigin::User).await.unwrap();

    // Preconditions: the agent and its child run in the worktree and hold it.
    assert!(
        gone_within(START, || image_count(&exe) < 2).await,
        "the agent's child did not start"
    );
    #[cfg(target_os = "linux")]
    assert!(
        gone_within(START, || holders(&worktree) < 2).await,
        "the agent's child does not run in the worktree"
    );
    #[cfg(windows)]
    assert!(
        std::fs::rename(&worktree, worktree.with_file_name("moved")).is_err(),
        "nothing holds the worktree"
    );

    rt.shutdown(outcome).await.unwrap();

    let released = gone_within(RELEASE, || image_running(&exe)).await;
    if !released {
        force_kill_image(&exe);
    }
    assert!(released, "a process outlived the session");
    #[cfg(target_os = "linux")]
    assert_eq!(holders(&worktree), 0);
    let mut last = None;
    let removed = gone_within(RELEASE, || {
        last = std::fs::remove_dir_all(&worktree).err();
        last.is_some()
    })
    .await;
    assert!(removed, "the worktree cannot be deleted: {last:?}");
    assert!(!worktree.exists());
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_releases_worktree() {
    shutdown_releases_worktree("release-cancel", SessionOutcome::Cancelled).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn close_succeeded_releases_worktree() {
    shutdown_releases_worktree("release-close", SessionOutcome::Succeeded).await;
}
