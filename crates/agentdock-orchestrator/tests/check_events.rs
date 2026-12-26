//! P6-1b §6 tests: `CheckService` writes `check.started` (committed before the spawn) and
//! `check.finished` (on every path), stores the redacted log as an artifact and feeds
//! `local_checks_passed`. Each test has its own store, source repository and P5-2 task worktree
//! in a temporary directory with a space and CJK characters; the task is advanced to `verifying`
//! first unless the test says otherwise. Every process a test starts is a uniquely named install
//! (`common::install_exe`) of `agentdock-test-check` (P6-1a), so the test can prove none is left
//! and kill it if one is.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use agentdock_core::payload::check::CheckFinishState;
use agentdock_core::payload::task::AutoResumePolicy;
use agentdock_core::payload::{CheckFinishedPayload, CheckStartedPayload, TaskCreatedPayload};
use agentdock_core::redact::Redactor;
use agentdock_core::{
    ActorKind, AuthorityId, CheckId, CheckOrigin, CheckState, EventBody, EventEnvelope, ProjectId,
    TaskId, TaskState, TaskTrigger, Timestamp,
};
use agentdock_integrations::checks::{CheckDef, CheckFile, CheckPlatform};
use agentdock_integrations::git::Git;
use agentdock_integrations::worktree::{WorktreeManager, WorktreePlan, WorktreeStatus};
use agentdock_orchestrator::checks::{CheckService, CheckServiceError};
use agentdock_policy::path_scope::WorkspaceScope;
use agentdock_store::{ArtifactStore, OpenOptions, Store};
use common::task_fx::add_worktree;
use common::{all_events, append_to, assert_replays, force_kill_image, image_running, task_change};
use common::{gone_within, install_exe, migrate_own_db, path_dirs, seed_db, TempDir};
use tokio_util::sync::CancellationToken;

const SECRET: &str = "ghp_000000000000000000000000000000000000";

// ---- the check helper (P6-1a §6) ------------------------------------------------------------

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

/// `agentdock-test-check`, built once per test process.
fn check_helper() -> PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        let root = workspace_root();
        let status = Command::new(env!("CARGO"))
            .args([
                "build",
                "-q",
                "-p",
                "agentdock-integrations",
                "--bin",
                "agentdock-test-check",
            ])
            .current_dir(&root)
            .status()
            .expect("run cargo build --bin agentdock-test-check");
        assert!(status.success(), "building agentdock-test-check failed");
        let target = match std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from) {
            Some(dir) if dir.is_absolute() => dir,
            Some(dir) => root.join(dir),
            None => root.join("target"),
        };
        let mut path = target.join("debug").join("agentdock-test-check");
        if cfg!(windows) {
            path.set_extension("exe");
        }
        assert!(path.is_file(), "helper not found at {}", path.display());
        path
    })
    .clone()
}

// ---- git, outside the wrapper under test ----------------------------------------------------

static GIT_HOME: OnceLock<PathBuf> = OnceLock::new();

/// Points every variable git uses to find the user's configuration at a private directory, once
/// per test process, before the first git runs (as P5-3's tests do).
fn isolate_git_env() {
    GIT_HOME.get_or_init(|| {
        let home = TempDir::new("home");
        let path = home.path().to_path_buf();
        std::mem::forget(home);
        let global = path.join(".gitconfig");
        std::fs::write(&global, "").unwrap();
        for key in ["HOME", "USERPROFILE", "XDG_CONFIG_HOME", "GNUPGHOME"] {
            std::env::set_var(key, &path);
        }
        std::env::set_var("GIT_CONFIG_GLOBAL", &global);
        path
    });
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

fn git_ok(dir: &Path, args: &[&str]) {
    let out = Command::new(git_exe())
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn make_dir_link(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    junction::create(target, link).unwrap();
}

// ---- fixture ----------------------------------------------------------------------------------

struct Fx {
    svc: CheckService,
    store: Arc<Store>,
    artifacts_root: PathBuf,
    project: ProjectId,
    task: TaskId,
    plan: WorktreePlan,
    checks_file: PathBuf,
    /// The uniquely named copy of the helper every check of this fixture runs.
    exe: PathBuf,
    base: PathBuf,
    /// Runs once inside the service's repository lookup (step 3, after the state check and
    /// before `check.started`), when set.
    hook: Hook,
    /// Declared last: the store is closed before the directory is removed.
    _dir: TempDir,
}

type Hook = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

/// Fixture variations.
#[derive(Default)]
struct Opts {
    /// Leave the task in `running`.
    running: bool,
    /// The `worktree_path` recorded in `task.created` instead of the plan's.
    recorded_path: Option<String>,
    /// The `branch` recorded in `task.created` instead of the plan's.
    recorded_branch: Option<String>,
    /// Replaces the service's global limit of parallel checks.
    max_parallel: Option<usize>,
}

fn def(exe: &Path, args: &[&str]) -> CheckDef {
    CheckDef {
        name: "unit".into(),
        program: exe.to_path_buf(),
        args: args.iter().map(|s| (*s).to_owned()).collect(),
        cwd: None,
        timeout_secs: Some(120),
        extra_env: vec![],
        platforms: None,
    }
}

impl Fx {
    /// A store and a task in `verifying` (T01, T02, T04, T13) whose worktree exists, plus
    /// `checks.json` with `checks(exe)` for the task's project.
    async fn new(tag: &str, checks: impl FnOnce(&Path) -> Vec<CheckDef>) -> Fx {
        Fx::with(tag, checks, Opts::default()).await
    }

    /// Like [`Fx::new`], but the task stays in `running`.
    async fn new_running(tag: &str, checks: impl FnOnce(&Path) -> Vec<CheckDef>) -> Fx {
        let opts = Opts {
            running: true,
            ..Opts::default()
        };
        Fx::with(tag, checks, opts).await
    }

    async fn with(tag: &str, checks: impl FnOnce(&Path) -> Vec<CheckDef>, opts: Opts) -> Fx {
        isolate_git_env();
        let dir = TempDir::new(tag);
        let base = dunce::canonicalize(dir.path()).unwrap();
        let src = base.join("src repo");
        std::fs::create_dir_all(&src).unwrap();
        git_ok(&src, &["init", "-q", "-b", "main"]);
        std::fs::write(src.join("readme.txt"), "source\n").unwrap();
        git_ok(&src, &["add", "readme.txt"]);
        git_ok(&src, &["commit", "-q", "-m", "init"]);

        let app_data = base.join("app data");
        let redactor = Arc::new(Redactor::new(&[], &[]));
        let git = Git::discover(
            None,
            &path_dirs(),
            app_data.join("empty hooks"),
            redactor.clone(),
        )
        .await
        .unwrap();
        let mgr = Arc::new(
            WorktreeManager::new(
                git.clone(),
                WorkspaceScope::new(std::slice::from_ref(&src)).unwrap(),
                WorktreeManager::default_root(&src),
            )
            .unwrap(),
        );
        let task = TaskId::generate();
        let plan = mgr.plan(src.to_str().unwrap(), &task).await.unwrap();
        add_worktree(&plan);
        std::fs::create_dir_all(plan.path.join("sub 目錄")).unwrap();

        seed_db(&app_data.join("事件 store.db"));
        let store = Arc::new(
            Store::open(OpenOptions {
                path: app_data.join("事件 store.db"),
                authority: AuthorityId::local(),
            })
            .unwrap(),
        );
        let artifacts_root = app_data.join("artifacts");
        let artifacts = Arc::new(ArtifactStore::open(&artifacts_root).unwrap());

        let exe = install_exe(
            &dir,
            &check_helper(),
            &format!("agentdock-test-check-{tag}-{}", std::process::id()),
        );

        let project = ProjectId::generate();
        let checks_file = app_data.join("checks.json");
        let file = CheckFile {
            version: 1,
            projects: [(project.as_str().to_owned(), checks(&exe))].into(),
        };
        std::fs::write(&checks_file, serde_json::to_vec_pretty(&file).unwrap()).unwrap();

        let repo = src.to_str().unwrap().to_owned();
        let owner = project.clone();
        let hook: Hook = Arc::new(Mutex::new(None));
        let lookup_hook = hook.clone();
        let svc = CheckService::new(
            store.clone(),
            artifacts,
            redactor,
            mgr,
            git,
            checks_file.clone(),
            Arc::new(move |p: &ProjectId| {
                if let Some(f) = lookup_hook.lock().unwrap().take() {
                    f();
                }
                (*p == owner).then(|| repo.clone())
            }),
        );
        let svc = match opts.max_parallel {
            Some(n) => svc.with_max_parallel(n),
            None => svc,
        };
        let fx = Fx {
            svc,
            store,
            artifacts_root,
            project,
            task,
            plan,
            checks_file,
            exe,
            base,
            hook,
            _dir: dir,
        };
        let created = EventBody::TaskCreated(TaskCreatedPayload {
            objective: "P6-1b check events".into(),
            state: TaskState::Queued,
            issue_url: None,
            branch: Some(
                opts.recorded_branch
                    .unwrap_or_else(|| fx.plan.branch.clone()),
            ),
            worktree_path: Some(
                opts.recorded_path
                    .unwrap_or_else(|| fx.plan.path.to_string_lossy().into_owned()),
            ),
            adapter_id: None,
            auto_resume_policy: AutoResumePolicy {
                on_quota_reset: false,
                on_rate_limit: false,
            },
        });
        fx.append(ActorKind::User, created).unwrap();
        fx.transition(
            TaskState::Queued,
            TaskState::Preparing,
            TaskTrigger::Scheduled,
        )
        .unwrap();
        fx.transition(
            TaskState::Preparing,
            TaskState::Running,
            TaskTrigger::SessionReady,
        )
        .unwrap();
        if !opts.running {
            fx.transition(
                TaskState::Running,
                TaskState::Verifying,
                TaskTrigger::ImplementationDone,
            )
            .unwrap();
        }
        fx
    }

    fn append(&self, actor: ActorKind, body: EventBody) -> agentdock_store::Result<()> {
        append_to(
            &self.store,
            &self.project,
            &self.task,
            None,
            actor,
            vec![body],
        )
    }

    fn transition(
        &self,
        from: TaskState,
        to: TaskState,
        trigger: TaskTrigger,
    ) -> agentdock_store::Result<()> {
        self.append(
            ActorKind::Orchestrator,
            EventBody::TaskStateChanged(task_change(from, to, trigger)),
        )
    }

    /// T23 `verifying → review (checks_passed)`; the projector checks `local_checks_passed`.
    fn try_t23(&self) -> agentdock_store::Result<()> {
        self.transition(
            TaskState::Verifying,
            TaskState::Review,
            TaskTrigger::ChecksPassed,
        )
    }

    /// T23 is refused because of `local_checks_passed` (not for another reason).
    fn assert_t23_blocked(&self) {
        let err = self.try_t23().unwrap_err().to_string();
        assert!(err.contains("LocalChecksPassed"), "{err}");
    }

    fn check_events(&self) -> Vec<EventEnvelope> {
        all_events(&self.store)
            .into_iter()
            .filter(|e| e.event_type.as_str().starts_with("check."))
            .collect()
    }

    async fn run(&self) -> Result<CheckFinishedPayload, CheckServiceError> {
        self.svc
            .run(&self.task, "unit", CancellationToken::new())
            .await
    }

    /// Waits until the projection shows a running check of the task.
    async fn wait_running(&self) {
        let deadline = Instant::now() + Duration::from_secs(120);
        while !self
            .store
            .checks_of(&self.task)
            .unwrap()
            .iter()
            .any(|c| c.state == CheckState::Running)
        {
            assert!(Instant::now() < deadline, "no check started");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// No copy of the helper is left running (killed first if one is, then the test fails).
    async fn assert_no_helper_left(&self) {
        let exe = self.exe.clone();
        if !gone_within(Duration::from_secs(5), || image_running(&exe)).await {
            force_kill_image(&exe);
            panic!("a check process was left running");
        }
    }
}

fn started(e: &EventEnvelope) -> CheckStartedPayload {
    serde_json::from_value(e.payload.clone()).unwrap()
}

fn finished(e: &EventEnvelope) -> CheckFinishedPayload {
    serde_json::from_value(e.payload.clone()).unwrap()
}

fn other_platform() -> CheckPlatform {
    match CheckPlatform::current() {
        CheckPlatform::Windows => CheckPlatform::Linux,
        CheckPlatform::Linux | CheckPlatform::Macos => CheckPlatform::Windows,
    }
}

// ---- tests ------------------------------------------------------------------------------------

#[tokio::test]
async fn started_committed_before_spawn() {
    let fx = Fx::new("before-spawn", |exe| {
        let pidfile = exe.with_extension("pid");
        vec![def(exe, &["spawn-child", pidfile.to_str().unwrap()])]
    })
    .await;
    let pidfile = fx.exe.with_extension("pid");
    let token = CancellationToken::new();
    let run = {
        let svc = fx.svc.clone();
        let task = fx.task.clone();
        let token = token.clone();
        tokio::spawn(async move { svc.run(&task, "unit", token).await })
    };
    // The helper writes the pidfile only once it runs; it then sleeps until cancelled, so the
    // service cannot write anything after the spawn while this test looks.
    let deadline = Instant::now() + Duration::from_secs(120);
    while !pidfile.exists() {
        assert!(Instant::now() < deadline, "the check never started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let seen = fx.check_events();
    token.cancel();
    let result = run.await.unwrap().unwrap();
    fx.assert_no_helper_left().await;

    assert_eq!(
        seen.iter()
            .map(|e| e.event_type.as_str())
            .collect::<Vec<_>>(),
        ["check.started"],
        "check.started must be committed before the process exists"
    );
    assert_eq!(result.state, CheckFinishState::Cancelled);
    assert_eq!(result.check_id, started(&seen[0]).check_id);
}

#[tokio::test]
async fn events_in_order_with_orchestrator_actor() {
    let fx = Fx::new("order", |exe| vec![def(exe, &["exit", "0"])]).await;
    let result = fx.run().await.unwrap();
    let evs = fx.check_events();
    let types: Vec<_> = evs.iter().map(|e| e.event_type.as_str()).collect();
    assert_eq!(types, ["check.started", "check.finished"]);
    assert!(evs.iter().all(|e| e.actor.kind == ActorKind::Orchestrator));
    let (s, f) = (started(&evs[0]), finished(&evs[1]));
    assert_eq!(s.check_id, f.check_id);
    assert_eq!(s.name, "unit");
    assert_eq!(s.origin, CheckOrigin::Local);
    assert_eq!(f, result);
    assert_eq!(f.state, CheckFinishState::Passed);
    assert_eq!(f.exit_code, Some(0));
    assert!(f.duration_ms.is_some());
    assert!(f.artifact.is_some());
    assert_replays(&fx.store);
}

#[tokio::test]
async fn command_is_argv_and_redacted() {
    let fx = Fx::new("argv", |exe| {
        let mut d = def(exe, &["exit", "0", SECRET, "two words"]);
        d.cwd = Some("sub 目錄".into());
        vec![d]
    })
    .await;
    fx.run().await.unwrap();
    let s = started(&fx.check_events()[0]);
    let command = s.command.unwrap();
    assert_eq!(command.len(), 5, "argv, one element per argument");
    assert_eq!(command[0], fx.exe.to_string_lossy());
    assert_eq!(command[1..3], ["exit", "0"]);
    assert_eq!(command[3], "[REDACTED:github_token]");
    assert_eq!(command[4], "two words");
    assert_eq!(
        s.cwd.as_deref(),
        Some("sub 目錄"),
        "cwd is the relative config value"
    );
    let raw = serde_json::to_string(&all_events(&fx.store)).unwrap();
    assert!(!raw.contains(SECRET));
}

#[tokio::test]
async fn log_artifact_is_redacted() {
    let fx = Fx::new("log", |exe| vec![def(exe, &["print-secret"])]).await;
    let result = fx.run().await.unwrap();
    assert_eq!(result.state, CheckFinishState::Passed);
    let artifact = result.artifact.unwrap();
    let file = fx
        .artifacts_root
        .join(artifact.path.replace('/', std::path::MAIN_SEPARATOR_STR));
    let log = std::fs::read_to_string(file).unwrap();
    assert!(
        !log.contains(SECRET),
        "log artifact holds the secret: {log}"
    );
    assert!(log.contains("token=[REDACTED:github_token]"), "{log}");
    assert!(
        log.contains("## stdout") && log.contains("## stderr"),
        "{log}"
    );
    let raw = serde_json::to_string(&all_events(&fx.store)).unwrap();
    assert!(!raw.contains(SECRET));
    let fin = fx.check_events().pop().unwrap();
    assert!(fin
        .redaction
        .applied_rules
        .contains(&"github_token".to_owned()));
}

#[tokio::test]
async fn failed_check_blocks_local_checks_passed() {
    let fx = Fx::new("failed", |exe| vec![def(exe, &["exit", "1"])]).await;
    let result = fx.run().await.unwrap();
    assert_eq!(result.state, CheckFinishState::Failed);
    assert_eq!(result.exit_code, Some(1));
    let rows = fx.store.checks_of(&fx.task).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, CheckState::Failed);
    fx.assert_t23_blocked();
}

/// `local_checks_passed` reads the latest run of each check name (state-machines.md, owner
/// decision 2026-12-11): after a failed or errored run, a passed rerun allows T23.
#[tokio::test]
async fn passed_rerun_after_failed_or_errored_allows_t23() {
    type FirstRun = (&'static str, fn(&Path) -> CheckDef, CheckFinishState);
    let firsts: [FirstRun; 2] = [
        (
            "rerun-failed",
            |exe| def(exe, &["exit", "1"]),
            CheckFinishState::Failed,
        ),
        (
            "rerun-errored",
            |exe| def(&exe.with_file_name("no such program 不存在.exe"), &[]),
            CheckFinishState::Errored,
        ),
    ];
    for (tag, first, want) in firsts {
        let fx = Fx::new(tag, |exe| vec![first(exe)]).await;
        assert_eq!(fx.run().await.unwrap().state, want, "{tag}");
        fx.assert_t23_blocked();
        let file = CheckFile {
            version: 1,
            projects: [(
                fx.project.as_str().to_owned(),
                vec![def(&fx.exe, &["exit", "0"])],
            )]
            .into(),
        };
        std::fs::write(&fx.checks_file, serde_json::to_vec_pretty(&file).unwrap()).unwrap();
        assert_eq!(fx.run().await.unwrap().state, CheckFinishState::Passed);
        assert_eq!(fx.store.checks_of(&fx.task).unwrap().len(), 2, "{tag}");
        fx.try_t23().unwrap();
        assert_replays(&fx.store);
    }
}

#[tokio::test]
async fn passed_check_allows_t23() {
    let fx = Fx::new("passed", |exe| vec![def(exe, &["exit", "0"])]).await;
    let result = fx.run().await.unwrap();
    assert_eq!(result.state, CheckFinishState::Passed);
    let rows = fx.store.checks_of(&fx.task).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, CheckState::Passed);
    fx.try_t23().unwrap();
    assert_replays(&fx.store);
}

#[tokio::test]
async fn checks_before_verifying_do_not_count() {
    let fx = Fx::new_running("early", |exe| vec![def(exe, &["exit", "0"])]).await;
    assert!(matches!(fx.run().await, Err(CheckServiceError::WrongState)));
    assert!(matches!(
        fx.svc
            .run_all(&fx.task, true, CancellationToken::new())
            .await,
        Err(CheckServiceError::WrongState)
    ));
    assert!(fx.check_events().is_empty());
}

#[tokio::test]
async fn adapter_cannot_write_check_result() {
    let fx = Fx::new("adapter", |exe| vec![def(exe, &["exit", "0"])]).await;
    let check_id = CheckId::generate();
    fx.append(
        ActorKind::Orchestrator,
        EventBody::CheckStarted(CheckStartedPayload {
            check_id: check_id.clone(),
            name: "unit".into(),
            origin: CheckOrigin::Local,
            command: None,
            cwd: None,
            external_url: None,
        }),
    )
    .unwrap();
    let forged = EventBody::CheckFinished(CheckFinishedPayload {
        check_id,
        state: CheckFinishState::Passed,
        exit_code: Some(0),
        duration_ms: None,
        artifact: None,
    });
    let err = fx
        .append(ActorKind::Adapter, forged)
        .unwrap_err()
        .to_string();
    assert!(err.contains("not adapter"), "{err}");
    let rows = fx.store.checks_of(&fx.task).unwrap();
    assert_eq!(rows[0].state, CheckState::Running);
    fx.assert_t23_blocked();
}

#[tokio::test]
async fn spawn_failure_still_finishes() {
    let fx = Fx::new("spawn-fail", |exe| {
        vec![def(&exe.with_file_name("no such program 不存在.exe"), &[])]
    })
    .await;
    let result = fx.run().await.unwrap();
    let evs = fx.check_events();
    let types: Vec<_> = evs.iter().map(|e| e.event_type.as_str()).collect();
    assert_eq!(types, ["check.started", "check.finished"]);
    assert_eq!(result.state, CheckFinishState::Errored);
    assert_eq!(result.exit_code, None);
    assert_eq!(finished(&evs[1]), result);
}

#[tokio::test]
async fn artifact_failure_still_finishes() {
    let fx = Fx::new("artifact-fail", |exe| vec![def(exe, &["exit", "0"])]).await;
    // A file where the artifact store wants its `sha256` directory: every `put` fails.
    std::fs::write(fx.artifacts_root.join("sha256"), b"").unwrap();
    let result = fx.run().await.unwrap();
    assert_eq!(
        result.state,
        CheckFinishState::Errored,
        "a passed check without its log"
    );
    assert_eq!(result.artifact, None);
    assert_eq!(result.exit_code, Some(0));
    let evs = fx.check_events();
    assert_eq!(evs.len(), 2);
    assert_eq!(finished(&evs[1]), result);
}

/// A crash right after `check.started`: the database files are copied as they are while the
/// check runs (only committed transactions are in them), then the copy is opened and recovered.
#[tokio::test]
async fn crash_mid_check_becomes_outcome_unknown() {
    migrate_own_db();
    let fx = Fx::new("crash", |exe| vec![def(exe, &["sleep", "600"])]).await;
    let token = CancellationToken::new();
    let run = {
        let svc = fx.svc.clone();
        let task = fx.task.clone();
        let token = token.clone();
        tokio::spawn(async move { svc.run(&task, "unit", token).await })
    };
    fx.wait_running().await;
    let db = fx.store.path().to_path_buf();
    let crashed_dir = fx.base.join("crashed 快照");
    std::fs::create_dir_all(&crashed_dir).unwrap();
    let crashed = crashed_dir.join(db.file_name().unwrap());
    for suffix in ["", "-wal"] {
        let mut from = db.clone().into_os_string();
        from.push(suffix);
        let mut to = crashed.clone().into_os_string();
        to.push(suffix);
        if Path::new(&from).exists() {
            std::fs::copy(&from, &to).unwrap();
        }
    }
    token.cancel();
    assert_eq!(
        run.await.unwrap().unwrap().state,
        CheckFinishState::Cancelled
    );
    fx.assert_no_helper_left().await;

    let store = Store::open(OpenOptions {
        path: crashed,
        authority: AuthorityId::local(),
    })
    .unwrap();
    store.recover(Timestamp::now()).unwrap();
    let evs: Vec<_> = all_events(&store)
        .into_iter()
        .filter(|e| e.event_type.as_str().starts_with("check."))
        .collect();
    let types: Vec<_> = evs.iter().map(|e| e.event_type.as_str()).collect();
    assert_eq!(types, ["check.started", "check.finished"]);
    assert_eq!(evs[1].actor.kind, ActorKind::Recovery);
    assert_eq!(finished(&evs[1]).state, CheckFinishState::OutcomeUnknown);
    assert_eq!(
        store.checks_of(&fx.task).unwrap()[0].state,
        CheckState::OutcomeUnknown
    );
}

#[tokio::test]
async fn busy_task_rejects_second_run() {
    let fx = Fx::new("busy", |exe| {
        let mut quick = def(exe, &["exit", "0"]);
        quick.name = "quick".into();
        vec![def(exe, &["sleep", "60"]), quick]
    })
    .await;
    let token = CancellationToken::new();
    let first = {
        let svc = fx.svc.clone();
        let task = fx.task.clone();
        let token = token.clone();
        tokio::spawn(async move { svc.run(&task, "unit", token).await })
    };
    fx.wait_running().await;
    assert!(matches!(fx.run().await, Err(CheckServiceError::Busy)));
    token.cancel();
    let result = first.await.unwrap().unwrap();
    assert_eq!(result.state, CheckFinishState::Cancelled);
    assert_eq!(fx.check_events().len(), 2, "the refused run wrote nothing");
    fx.assert_no_helper_left().await;
    // The task is free again once the first run has finished.
    let again = fx.svc.run(&fx.task, "quick", CancellationToken::new());
    assert_eq!(again.await.unwrap().state, CheckFinishState::Passed);
}

#[tokio::test]
async fn no_runnable_check_is_blocked() {
    let fx = Fx::new("no-runnable", |exe| {
        let mut d = def(exe, &["exit", "0"]);
        d.platforms = Some(vec![other_platform()]);
        vec![d]
    })
    .await;
    let results = fx
        .svc
        .run_all(&fx.task, true, CancellationToken::new())
        .await
        .unwrap();
    assert!(results.is_empty());
    assert!(fx.check_events().is_empty());
    assert!(fx.store.checks_of(&fx.task).unwrap().is_empty());
    assert!(matches!(
        fx.run().await,
        Err(CheckServiceError::UnknownCheck)
    ));
    fx.assert_t23_blocked();
}

#[tokio::test]
async fn run_all_stops_at_first_failure() {
    let fx = Fx::new("run-all", |exe| {
        let mut a = def(exe, &["exit", "0"]);
        a.name = "first".into();
        let mut b = def(exe, &["exit", "2"]);
        b.name = "second".into();
        let mut c = def(exe, &["exit", "0"]);
        c.name = "third".into();
        vec![a, b, c]
    })
    .await;
    let results = fx
        .svc
        .run_all(&fx.task, true, CancellationToken::new())
        .await
        .unwrap();
    let states: Vec<_> = results.iter().map(|r| r.state).collect();
    assert_eq!(states, [CheckFinishState::Passed, CheckFinishState::Failed]);
    assert_eq!(fx.check_events().len(), 4);
    fx.assert_t23_blocked();
}

#[tokio::test]
async fn relocated_worktree_rejected() {
    let fx = Fx::new("relocated", |exe| vec![def(exe, &["exit", "0"])]).await;
    // Symlink on Unix, junction on Windows (as in P5-3).
    let moved = fx.base.join("moved away");
    std::fs::rename(&fx.plan.path, &moved).unwrap();
    make_dir_link(&moved, &fx.plan.path);
    match fx.run().await {
        Err(CheckServiceError::WorktreeNotReady(WorktreeStatus::Relocated)) => {}
        other => panic!("expected WorktreeNotReady(Relocated), got {other:?}"),
    }
    assert!(fx.check_events().is_empty());
}

#[tokio::test]
async fn invalid_checks_file_is_refused() {
    let fx = Fx::new("bad-config", |exe| vec![def(exe, &["exit", "0"])]).await;
    std::fs::write(&fx.checks_file, b"{ not json").unwrap();
    assert!(matches!(fx.run().await, Err(CheckServiceError::Config(_))));
    assert!(fx.check_events().is_empty());
}

#[tokio::test]
async fn task_leaving_verifying_before_started_writes_nothing() {
    let fx = Fx::new("left-verifying", |exe| vec![def(exe, &["exit", "0"])]).await;
    // After the first state check, before check.started: T22 moves the task back to running.
    let (store, project, task) = (fx.store.clone(), fx.project.clone(), fx.task.clone());
    *fx.hook.lock().unwrap() = Some(Box::new(move || {
        let back = EventBody::TaskStateChanged(task_change(
            TaskState::Verifying,
            TaskState::Running,
            TaskTrigger::ChecksFailed,
        ));
        append_to(
            &store,
            &project,
            &task,
            None,
            ActorKind::Orchestrator,
            vec![back],
        )
        .unwrap();
    }));
    assert!(matches!(fx.run().await, Err(CheckServiceError::WrongState)));
    assert!(fx.hook.lock().unwrap().is_none(), "the hook ran");
    assert!(fx.check_events().is_empty());
}

#[tokio::test]
async fn recorded_worktree_mismatch_rejected() {
    let recorded_path = Opts {
        recorded_path: Some("/elsewhere/task-other".to_owned()),
        ..Opts::default()
    };
    let recorded_branch = Opts {
        recorded_branch: Some("agentdock/task-other".to_owned()),
        ..Opts::default()
    };
    for (tag, opts) in [
        ("other-path", recorded_path),
        ("other-branch", recorded_branch),
    ] {
        let fx = Fx::with(tag, |exe| vec![def(exe, &["exit", "0"])], opts).await;
        match fx.run().await {
            Err(CheckServiceError::WorktreeNotReady(WorktreeStatus::RepositoryUnavailable {
                ..
            })) => {}
            other => {
                panic!("{tag}: expected WorktreeNotReady(RepositoryUnavailable), got {other:?}")
            }
        }
        assert!(fx.check_events().is_empty(), "{tag}");
    }
}

#[tokio::test]
async fn cancel_while_waiting_for_a_slot_spawns_nothing() {
    let opts = Opts {
        max_parallel: Some(0),
        ..Opts::default()
    };
    let fx = Fx::with(
        "no-slot",
        |exe| {
            let pidfile = exe.with_extension("pid");
            vec![def(exe, &["spawn-child", pidfile.to_str().unwrap()])]
        },
        opts,
    )
    .await;
    let token = CancellationToken::new();
    let run = {
        let svc = fx.svc.clone();
        let task = fx.task.clone();
        let token = token.clone();
        tokio::spawn(async move { svc.run(&task, "unit", token).await })
    };
    // No slot is ever free: only the cancel lets the run go on, and then nothing is written or
    // spawned (a cancelled run never starts a check, so an earlier round's run cannot write
    // `check.started` into a newer `verifying` round).
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(fx.check_events().is_empty(), "nothing before a slot");
    token.cancel();
    let result = tokio::time::timeout(Duration::from_secs(120), run)
        .await
        .expect("a cancelled run must not wait for a slot")
        .unwrap();
    assert!(
        matches!(result, Err(CheckServiceError::Cancelled)),
        "{result:?}"
    );
    assert!(
        !fx.exe.with_extension("pid").exists(),
        "the check was spawned"
    );
    assert!(fx.check_events().is_empty());
    fx.assert_no_helper_left().await;
}

/// A token that is cancelled before the run starts: no `check.started`, nothing spawned.
#[tokio::test]
async fn cancelled_token_writes_nothing() {
    let fx = Fx::new("pre-cancelled", |exe| vec![def(exe, &["exit", "0"])]).await;
    let token = CancellationToken::new();
    token.cancel();
    let result = fx.svc.run(&fx.task, "unit", token).await;
    assert!(
        matches!(result, Err(CheckServiceError::Cancelled)),
        "{result:?}"
    );
    assert!(fx.check_events().is_empty());
}

/// The fixture's helper lives under `CARGO_TARGET_TMPDIR`, on Unix as a hard link of the built
/// binary (ETXTBSY, see `common::install_exe`).
#[tokio::test]
async fn helper_is_installed_under_the_target_tmpdir() {
    let fx = Fx::new("install", |exe| vec![def(exe, &["exit", "0"])]).await;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let installed = std::fs::metadata(&fx.exe).unwrap();
        let built = std::fs::metadata(check_helper()).unwrap();
        assert_eq!(
            (installed.dev(), installed.ino()),
            (built.dev(), built.ino())
        );
    }
    assert!(
        fx.exe.starts_with(env!("CARGO_TARGET_TMPDIR")),
        "{}",
        fx.exe.display()
    );
}
