//! P8-3 §6 `task_flow.rs`, P8-3a part: `TaskService` with a temp store, a source repository and
//! its P5-2 task worktrees, the P3-3 mock agent through a test adapter (`--scenario scripted`;
//! a test puts directives such as `EDIT-PATH:` / `SAY:` into the objective, which the first
//! prompt contains) and P3-9 workspace trust. Unless a test says otherwise its project is
//! trusted first (`TrustGate::confirm` with the shown digest). Every store is replayed through
//! the projector again at the end (`assert_replays`): every `task.state_changed` passed
//! `check_task_transition` when it was written (the store's projector checks it in the same
//! transaction) and passes it again on replay.
//!
//! Crash tests run the first half on their own tokio runtime and drop it (every task, watcher
//! and session runtime dies with it, as in a host crash), then run P2-6 recovery on the store
//! and continue with a new `TaskService` on a second runtime.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use agentdock_acp::{AdapterConfig, Launch};
use agentdock_core::attention::{derive_attention, AttentionReason};
use agentdock_core::redact::Redactor;
use agentdock_core::{
    AdapterId, AuthorityId, EventEnvelope, ProjectId, SessionId, SessionRole, SessionState, TaskId,
    TaskState, Timestamp,
};
use agentdock_integrations::checks::CheckPlatform;
use agentdock_integrations::git::Git;
use agentdock_integrations::github::read::IssueRow;
use agentdock_integrations::worktree::WorktreeManager;
use agentdock_orchestrator::checks::CheckService;
use agentdock_orchestrator::{
    ApprovalService, NewTask, ProjectServices, ProjectUnavailable, PublishService, SessionConfig,
    SystemClock, TaskDeps, TaskError, TaskService, TaskSettings, TaskTestHooks, TrustGate,
    DEFAULT_ACP_TTL,
};
use agentdock_policy::path_scope::WorkspaceScope;
use agentdock_policy::trust::TrustStatus;
use agentdock_store::{ArtifactStore, OpenOptions, Store};
use common::{
    all_events, assert_replays, force_kill_image, gone_within, image_running, unique_mock_copy,
    TempDir, ADAPTER,
};
use tokio::sync::Notify;

/// Bound on every wait; generous because a loaded Windows host can take a minute per git call.
const LONG: Duration = Duration::from_secs(300);

// ---- git, outside the wrapper under test ----------------------------------------------------

static GIT_HOME: OnceLock<PathBuf> = OnceLock::new();

/// Points every variable git uses to find the user's configuration at a private directory, once
/// per test process, before the first git runs (as P6-1b's tests do).
fn isolate_git_env() {
    GIT_HOME.get_or_init(|| {
        // `cargo build` of the mock agent needs the real HOME (cargo and rustup homes): build
        // it before HOME moves.
        common::mock_agent();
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

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap()
}

// ---- fixture ----------------------------------------------------------------------------------

/// What `TaskTestHooks.on_launch` saw of one `SessionConfig` (before `edit_launch`).
#[derive(Debug, Clone)]
struct Launched {
    session: SessionId,
    task: TaskId,
    role: SessionRole,
    cwd: PathBuf,
    supersedes: Option<SessionId>,
    permission_mode: Option<String>,
    client_fs: bool,
    agent_config_paths: Vec<String>,
}

struct Opts {
    trusted: bool,
    /// Commit `.claude/settings.json` into the source repository (P3-9 detects it).
    agent_config: bool,
    max_parallel: u8,
    hooks: TaskTestHooks,
    permission_mode: Option<String>,
    client_fs: bool,
    /// Known secrets of the app's redactor, which the session runtime also redacts with.
    secrets: Vec<String>,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            trusted: true,
            agent_config: false,
            max_parallel: 2,
            hooks: TaskTestHooks::default(),
            permission_mode: None,
            client_fs: false,
            secrets: Vec::new(),
        }
    }
}

struct Fx {
    svc: Option<TaskService>,
    store: Arc<Store>,
    artifacts: Arc<ArtifactStore>,
    git: Git,
    mgr: Arc<WorktreeManager>,
    redactor: Arc<Redactor>,
    trust: Arc<TrustGate>,
    project: ProjectId,
    src: PathBuf,
    app_data: PathBuf,
    /// The uniquely named copy of the mock agent every session of this fixture runs.
    exe: PathBuf,
    adapter: Arc<Mutex<AdapterConfig>>,
    /// While set, the adapter lookup answers `None` (the adapter was removed from the settings).
    adapter_gone: Arc<AtomicBool>,
    launched: Arc<Mutex<Vec<Launched>>>,
    settings: TaskSettings,
    /// Declared last: the store is closed before the directory is removed.
    dir: TempDir,
}

impl Fx {
    async fn new(tag: &str) -> Fx {
        Fx::with(tag, Opts::default()).await
    }

    async fn with(tag: &str, opts: Opts) -> Fx {
        isolate_git_env();
        let dir = TempDir::new(tag);
        let base = dunce::canonicalize(dir.path()).unwrap();
        let src = base.join("src repo");
        std::fs::create_dir_all(&src).unwrap();
        git_ok(&src, &["init", "-q", "-b", "main"]);
        std::fs::write(src.join("readme.txt"), "source\n").unwrap();
        git_ok(&src, &["add", "readme.txt"]);
        if opts.agent_config {
            std::fs::create_dir_all(src.join(".claude")).unwrap();
            std::fs::write(src.join(".claude").join("settings.json"), "{}\n").unwrap();
            git_ok(&src, &["add", ".claude/settings.json"]);
        }
        git_ok(&src, &["commit", "-q", "-m", "init"]);

        let app_data = base.join("app data");
        let redactor = Arc::new(Redactor::new(&opts.secrets, &[]));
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
        let store = Arc::new(
            Store::open(OpenOptions {
                path: app_data.join("事件 store.db"),
                authority: AuthorityId::local(),
            })
            .unwrap(),
        );
        let artifacts = Arc::new(ArtifactStore::open(&app_data.join("artifacts")).unwrap());
        let trust = Arc::new(TrustGate::new(
            app_data.join("workspace-trust.json"),
            app_data.join("trust-rules.json"),
        ));
        if opts.trusted {
            confirm_trust(&trust, &src, None);
        }
        let exe = unique_mock_copy(&dir, tag);
        let adapter = Arc::new(Mutex::new(AdapterConfig {
            id: ADAPTER.into(),
            label: "Mock agent".into(),
            launch: Launch::Executable {
                program: exe.clone(),
            },
            args: vec!["--scenario".into(), "scripted".into()],
            auth_env_names: vec![],
            extra_env: vec![],
            permission_mode: opts.permission_mode.clone(),
            client_fs: opts.client_fs,
        }));
        let mut fx = Fx {
            svc: None,
            store,
            artifacts,
            git,
            mgr,
            redactor,
            trust,
            project: ProjectId::generate(),
            src,
            app_data,
            exe,
            adapter,
            adapter_gone: Arc::new(AtomicBool::new(false)),
            launched: Arc::new(Mutex::new(Vec::new())),
            settings: TaskSettings {
                max_parallel_tasks: opts.max_parallel,
                max_repair_rounds: 3,
            },
            dir,
        };
        fx.svc = Some(fx.build(opts.hooks));
        fx
    }

    /// A new `TaskService` (and new approval, check and publish services) over the fixture's
    /// store, repositories and adapter, as the app builds them at startup.
    fn build(&self, hooks: TaskTestHooks) -> TaskService {
        let approvals = Arc::new(ApprovalService::new(
            self.store.clone(),
            self.app_data.join("policy.json"),
            Arc::new(SystemClock),
            DEFAULT_ACP_TTL,
        ));
        let (owner, repo) = (
            self.project.clone(),
            self.src.to_string_lossy().into_owned(),
        );
        let repo_of = {
            let (owner, repo) = (owner.clone(), repo.clone());
            Arc::new(move |p: &ProjectId| (*p == owner).then(|| repo.clone()))
        };
        let services = Arc::new(ProjectServices {
            repo,
            worktrees: self.mgr.clone(),
            git: self.git.clone(),
            checks: CheckService::new(
                self.store.clone(),
                self.artifacts.clone(),
                self.redactor.clone(),
                self.mgr.clone(),
                self.git.clone(),
                self.app_data.join("checks.json"),
                repo_of.clone(),
            ),
            publish: Arc::new(PublishService::new(
                self.store.clone(),
                approvals.clone(),
                self.mgr.clone(),
                self.git.clone(),
                self.redactor.clone(),
                repo_of,
            )),
        });
        let (adapter, gone) = (self.adapter.clone(), self.adapter_gone.clone());
        let launched = self.launched.clone();
        let user_on_launch = hooks.on_launch.clone();
        let mut hooks = hooks;
        hooks.on_launch = Some(Arc::new(move |cfg: &SessionConfig| {
            launched.lock().unwrap().push(Launched {
                session: cfg.session_id.clone(),
                task: cfg.task_id.clone(),
                role: cfg.role,
                cwd: cfg.cwd.clone(),
                supersedes: cfg.supersedes_session_id.clone(),
                permission_mode: cfg.permission_mode.clone(),
                client_fs: cfg.client_fs,
                agent_config_paths: cfg.agent_config_paths.clone(),
            });
            if let Some(f) = &user_on_launch {
                f(cfg);
            }
        }));
        TaskService::new(
            TaskDeps {
                store: self.store.clone(),
                artifacts: self.artifacts.clone(),
                approvals,
                trust: self.trust.clone(),
                redactor: self.redactor.clone(),
                projects: Arc::new(move |p: &ProjectId| {
                    (*p == owner)
                        .then(|| services.clone())
                        .ok_or(ProjectUnavailable::NotRegistered)
                }),
                adapters: Arc::new(move |id: &AdapterId| {
                    (id.as_str() == ADAPTER && !gone.load(Ordering::SeqCst))
                        .then(|| adapter.lock().unwrap().clone())
                }),
            },
            self.settings,
        )
        .with_test_hooks(hooks)
    }

    fn svc(&self) -> &TaskService {
        self.svc.as_ref().expect("service running")
    }

    fn set_scenario(&self, scenario: &str) {
        self.adapter.lock().unwrap().args = vec!["--scenario".into(), scenario.into()];
    }

    async fn create(&self, objective: &str) -> TaskId {
        self.create_with_issue(objective, None).await
    }

    async fn create_with_issue(&self, objective: &str, issue: Option<IssueRow>) -> TaskId {
        self.svc()
            .create(NewTask {
                project_id: self.project.clone(),
                objective: objective.into(),
                adapter_id: AdapterId::parse(ADAPTER).unwrap(),
                issue,
            })
            .await
            .unwrap()
    }

    fn state(&self, task: &TaskId) -> TaskState {
        self.store.task(task).unwrap().expect("task row").state
    }

    async fn wait_task(&self, task: &TaskId, want: TaskState) {
        let deadline = Instant::now() + LONG;
        loop {
            let state = self.state(task);
            if state == want {
                return;
            }
            let terminal = matches!(state, TaskState::Failed | TaskState::Cancelled);
            if Instant::now() >= deadline || terminal {
                self.cleanup();
                panic!(
                    "task stayed {state:?}, wanted {want:?}; events: {:#?}",
                    summary(&self.task_events(task))
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// Waits until `pred` holds for the task's events.
    async fn wait_events(
        &self,
        task: &TaskId,
        what: &str,
        pred: impl Fn(&[EventEnvelope]) -> bool,
    ) {
        let deadline = Instant::now() + LONG;
        loop {
            let evs = self.task_events(task);
            if pred(&evs) {
                return;
            }
            if Instant::now() >= deadline {
                self.cleanup();
                panic!("never saw {what}; events: {:#?}", summary(&evs));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn wait_session(&self, task: &TaskId, want: SessionState) -> SessionId {
        let deadline = Instant::now() + LONG;
        loop {
            let rows = self.store.sessions_of(task).unwrap();
            if let Some(row) = rows.last().filter(|r| r.state == want) {
                return row.id.clone();
            }
            if Instant::now() >= deadline {
                self.cleanup();
                panic!(
                    "latest session never {want:?}: {:?}; events: {:#?}",
                    rows.iter().map(|r| r.state).collect::<Vec<_>>(),
                    summary(&self.task_events(task))
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn task_events(&self, task: &TaskId) -> Vec<EventEnvelope> {
        all_events(&self.store)
            .into_iter()
            .filter(|e| e.task_id.as_ref() == Some(task))
            .collect()
    }

    fn sessions(&self, task: &TaskId) -> Vec<agentdock_store::SessionRow> {
        self.store.sessions_of(task).unwrap()
    }

    fn worktree_of(&self, task: &TaskId) -> PathBuf {
        PathBuf::from(
            self.store
                .task(task)
                .unwrap()
                .unwrap()
                .worktree_path
                .expect("worktree path"),
        )
    }

    async fn no_process_left(&self) {
        let exe = self.exe.clone();
        if !gone_within(Duration::from_secs(60), || image_running(&exe)).await {
            force_kill_image(&exe);
            panic!("an agent process of this test was left running");
        }
    }

    fn cleanup(&self) {
        force_kill_image(&self.exe);
    }

    /// Drops the runtime the service ran on (every task, watcher and session runtime of it dies)
    /// and the service: the agent processes end and nothing is written for it, as in a crash.
    fn crash(&mut self, rt: tokio::runtime::Runtime) {
        rt.shutdown_timeout(Duration::from_secs(10));
        self.svc = None;
    }

    /// P2-6 recovery on the store, then a new service (as the app does at startup).
    fn restart(&mut self, hooks: TaskTestHooks) -> agentdock_store::RecoveryReport {
        let report = self.store.recover(Timestamp::now()).unwrap();
        self.svc = Some(self.build(hooks));
        report
    }

    fn untrusted_status_digest(&self, worktree: Option<&Path>) -> String {
        match self.trust.status(&self.src, worktree).unwrap() {
            TrustStatus::NeedsConfirmation { shown_digest, .. } => shown_digest,
            TrustStatus::Trusted => panic!("already trusted"),
        }
    }
}

fn confirm_trust(trust: &TrustGate, src: &Path, worktree: Option<&Path>) {
    match trust.status(src, worktree).unwrap() {
        TrustStatus::NeedsConfirmation { shown_digest, .. } => {
            trust.confirm(src, worktree, &shown_digest).unwrap();
        }
        TrustStatus::Trusted => {}
    }
}

// ---- event helpers ----------------------------------------------------------------------------

/// `(seq, type, actor, from, to, trigger)` of each event, for failure messages.
fn summary(evs: &[EventEnvelope]) -> Vec<String> {
    evs.iter()
        .map(|e| {
            let p = &e.payload;
            format!(
                "{} {} {} {} {}→{} {} {}{}",
                e.seq,
                e.event_type.as_str(),
                e.actor.kind.as_str(),
                e.session_id.as_ref().map_or("-", |s| s.as_str()),
                p["from"].as_str().unwrap_or(""),
                p["to"].as_str().unwrap_or(""),
                p["trigger"].as_str().unwrap_or(""),
                p.get("failure").map_or(String::new(), |f| f.to_string()),
                p.get("interruption")
                    .map_or(String::new(), |f| f.to_string()),
            )
        })
        .collect()
}

fn is_task_change(e: &EventEnvelope) -> bool {
    e.event_type.as_str() == "task.state_changed"
}

fn is_session_change(e: &EventEnvelope) -> bool {
    e.event_type.as_str() == "session.state_changed"
}

/// `(from, to, trigger, actor)` of every `task.state_changed`.
fn task_changes(evs: &[EventEnvelope]) -> Vec<(String, String, String, String)> {
    evs.iter()
        .filter(|e| is_task_change(e))
        .map(|e| {
            (
                e.payload["from"].as_str().unwrap_or("").to_owned(),
                e.payload["to"].as_str().unwrap().to_owned(),
                e.payload["trigger"].as_str().unwrap().to_owned(),
                e.actor.kind.as_str().to_owned(),
            )
        })
        .collect()
}

fn tc(from: &str, to: &str, trigger: &str, actor: &str) -> (String, String, String, String) {
    (from.into(), to.into(), trigger.into(), actor.into())
}

fn find(evs: &[EventEnvelope], f: impl Fn(&EventEnvelope) -> bool) -> Option<&EventEnvelope> {
    evs.iter().find(|e| f(e))
}

fn task_change_to<'a>(evs: &'a [EventEnvelope], to: &str) -> Option<&'a EventEnvelope> {
    find(evs, |e| is_task_change(e) && e.payload["to"] == to)
}

fn session_change<'a>(
    evs: &'a [EventEnvelope],
    session: &SessionId,
    from: &str,
    to: &str,
) -> Option<&'a EventEnvelope> {
    find(evs, |e| {
        is_session_change(e)
            && e.session_id.as_ref() == Some(session)
            && e.payload["from"] == from
            && e.payload["to"] == to
    })
}

fn prompts(evs: &[EventEnvelope]) -> Vec<&EventEnvelope> {
    evs.iter()
        .filter(|e| e.event_type.as_str() == "session.prompt_submitted")
        .collect()
}

fn prompt_text(e: &EventEnvelope) -> String {
    e.payload["content"]["text"]
        .as_str()
        .unwrap_or("")
        .to_owned()
}

fn issue() -> IssueRow {
    IssueRow {
        number: 7,
        title: "Parser crash".into(),
        url: "https://github.com/o/r/issues/7".into(),
    }
}

// ---- tests ------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_prompt_contains_boundaries() {
    let fx = Fx::new("first-prompt").await;
    let task = fx.create_with_issue("Fix the parser", Some(issue())).await;
    fx.wait_task(&task, TaskState::Running).await;
    fx.wait_events(&task, "the first prompt", |evs| !prompts(evs).is_empty())
        .await;
    let evs = fx.task_events(&task);
    let created = find(&evs, |e| e.event_type.as_str() == "task.created").unwrap();
    assert_eq!(created.actor.kind.as_str(), "user");
    assert_eq!(
        created.payload["issue_url"],
        "https://github.com/o/r/issues/7"
    );
    assert_eq!(
        task_changes(&evs)[..2],
        [
            tc("queued", "preparing", "scheduled", "orchestrator"),
            tc("preparing", "running", "session_ready", "orchestrator"),
        ]
    );
    let base = find(&evs, |e| {
        e.event_type.as_str() == "task.checkpoint_recorded"
    })
    .unwrap();
    assert_eq!(base.payload["phase"], "preparing");
    assert_eq!(base.payload["worktree"]["dirty"], false);
    let t04 = task_change_to(&evs, "running").unwrap();
    assert!(base.seq < t04.seq, "base checkpoint before T04");
    let p = prompts(&evs);
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].payload["origin"], "orchestrator");
    assert_eq!(p[0].actor.kind.as_str(), "orchestrator");
    let text = prompt_text(p[0]);
    assert!(text.contains("Fix the parser"), "{text}");
    assert!(text.contains("https://github.com/o/r/issues/7"), "{text}");
    assert!(text.contains("Parser crash"), "{text}");
    assert!(
        text.contains("Do not push, do not merge and do not open pull requests"),
        "{text}"
    );
    let sessions = fx.sessions(&task);
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].role, SessionRole::Primary);
    let launched = fx.launched.lock().unwrap().clone();
    assert_eq!(
        dunce::canonicalize(&launched[0].cwd).unwrap(),
        dunce::canonicalize(fx.worktree_of(&task)).unwrap()
    );
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agent_cannot_finish_implementation() {
    let fx = Fx::new("cannot-finish").await;
    let task = fx.create("SAY: done, tests pass").await;
    fx.wait_task(&task, TaskState::Running).await;
    fx.wait_events(&task, "the agent's reply", |evs| {
        evs.iter().any(|e| {
            e.event_type.as_str() == "session.message_delta"
                && e.payload["content"]["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("done"))
        })
    })
    .await;
    fx.wait_session(&task, SessionState::Idle).await;
    fx.svc().tick().await.unwrap();
    assert_eq!(fx.state(&task), TaskState::Running);
    assert!(task_change_to(&fx.task_events(&task), "verifying").is_none());
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// The IPC layer tells these apart (a3-1): an unknown or removed project and an adapter that
/// is not configured each have their own error, and nothing is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn create_refuses_unknown_project_and_adapter() {
    let fx = Fx::new("create-refusals").await;
    let new = |project: ProjectId| NewTask {
        project_id: project,
        objective: "SAY: hi".into(),
        adapter_id: AdapterId::parse(ADAPTER).unwrap(),
        issue: None,
    };
    let other = ProjectId::generate();
    let err = fx.svc().create(new(other)).await.unwrap_err();
    assert!(
        matches!(err, TaskError::ProjectUnavailable),
        "unknown project: {err:?}"
    );
    fx.adapter_gone.store(true, Ordering::SeqCst);
    let err = fx.svc().create(new(fx.project.clone())).await.unwrap_err();
    assert!(
        matches!(err, TaskError::AdapterUnavailable),
        "unknown adapter: {err:?}"
    );
    assert!(fx.store.tasks().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn third_task_waits_for_slot() {
    let fx = Fx::new("third-waits").await;
    let a = fx.create("SAY: a").await;
    let b = fx.create("SAY: b").await;
    let c = fx.create("SAY: c").await;
    fx.wait_task(&a, TaskState::Running).await;
    fx.wait_task(&b, TaskState::Running).await;
    fx.svc().tick().await.unwrap();
    assert_eq!(fx.state(&c), TaskState::Queued);
    assert!(fx.sessions(&c).is_empty());
    fx.svc().cancel(&a).await.unwrap();
    fx.wait_task(&c, TaskState::Running).await;
    for t in [&b, &c] {
        fx.svc().cancel(t).await.unwrap();
    }
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_tasks_in_parallel_isolated() {
    let fx = Fx::new("isolated").await;
    let b = fx.create("SAY: b").await;
    fx.wait_task(&b, TaskState::Running).await;
    let target = fx.worktree_of(&b).join("readme.txt");
    let a = fx.create(&format!("EDIT-PATH: {}", target.display())).await;
    fx.wait_events(&a, "the denied edit", |evs| {
        evs.iter()
            .any(|e| e.event_type.as_str() == "approval.resolved")
    })
    .await;
    let evs = fx.task_events(&a);
    let resolved = find(&evs, |e| e.event_type.as_str() == "approval.resolved").unwrap();
    assert_eq!(resolved.payload["state"], "denied");
    assert_eq!(resolved.payload["policy_rule_id"], "builtin.path_scope");
    assert_eq!(
        std::fs::read_to_string(&target).unwrap().trim_end(),
        "source"
    );
    let launched = fx.launched.lock().unwrap().clone();
    for t in [&a, &b] {
        let l = launched.iter().find(|l| &l.task == t).unwrap();
        assert_eq!(
            dunce::canonicalize(&l.cwd).unwrap(),
            dunce::canonicalize(fx.worktree_of(t)).unwrap()
        );
    }
    assert_ne!(fx.worktree_of(&a), fx.worktree_of(&b));
    for t in [&a, &b] {
        fx.svc().cancel(t).await.unwrap();
    }
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agent_exit_interrupts_task() {
    let fx = Fx::new("agent-exit").await;
    fx.set_scenario("exit-mid-turn");
    let task = fx.create("anything").await;
    fx.wait_task(&task, TaskState::Interrupted).await;
    let evs = fx.task_events(&task);
    let session = fx.sessions(&task)[0].id.clone();
    let s12 = session_change(&evs, &session, "active", "disconnected").expect("S12");
    let t14 = task_change_to(&evs, "interrupted").unwrap();
    assert!(s12.seq < t14.seq);
    assert_eq!(t14.payload["from"], "running");
    assert_eq!(
        t14.payload["interruption"]["reason"],
        "adapter_disconnected"
    );
    assert_eq!(t14.payload["interruption"]["phase"], "running");
    assert_eq!(t14.actor.kind.as_str(), "adapter");
    assert_eq!(
        evs.iter()
            .filter(|e| is_task_change(e) && e.payload["to"] == "interrupted")
            .count(),
        1
    );
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn protocol_error_interrupts_with_session_unavailable() {
    let fx = Fx::new("protocol-error").await;
    fx.set_scenario("oversize");
    let task = fx.create("anything").await;
    fx.wait_task(&task, TaskState::Interrupted).await;
    let evs = fx.task_events(&task);
    let session = fx.sessions(&task)[0].id.clone();
    let s13 = session_change(&evs, &session, "active", "failed").expect("S13");
    assert_eq!(s13.payload["outcome"], "failed");
    let t14 = task_change_to(&evs, "interrupted").unwrap();
    assert!(s13.seq < t14.seq);
    assert_eq!(t14.payload["interruption"]["reason"], "session_unavailable");
    assert_eq!(t14.actor.kind.as_str(), "orchestrator");
    assert!(!evs
        .iter()
        .any(|e| e.payload["interruption"]["reason"] == "adapter_disconnected"));
    assert_eq!(s13.payload["error"]["code"], "line_too_long");
    assert!(s13.payload["error"].get("message").is_none());
    assert!(t14.payload["interruption"].get("detail").is_none());
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// Alpha.1 acceptance item 6: an agent that answers `session/prompt` with ACP `auth_required`
/// (-32000) interrupts the task with `auth_required`, and the agent's redacted error text
/// reaches `interruption.detail` with the rules that fired on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prompt_auth_error_interrupts_with_auth_required_and_detail() {
    let fx = Fx::new("prompt-auth").await;
    fx.set_scenario("prompt-auth-required");
    let task = fx.create("anything").await;
    fx.wait_task(&task, TaskState::Interrupted).await;
    let evs = fx.task_events(&task);
    let session = fx.sessions(&task)[0].id.clone();
    let s13 = session_change(&evs, &session, "active", "failed").expect("S13");
    assert_eq!(s13.payload["error"]["code"], "auth_required");
    let s13_message = s13.payload["error"]["message"].as_str().unwrap();
    assert!(
        s13_message.contains("Authentication required"),
        "{s13_message}"
    );
    let t14 = task_change_to(&evs, "interrupted").unwrap();
    assert!(s13.seq < t14.seq);
    let interruption = &t14.payload["interruption"];
    assert_eq!(interruption["reason"], "auth_required");
    assert_eq!(t14.actor.kind.as_str(), "adapter");
    let detail = interruption["detail"].as_str().unwrap();
    assert!(detail.contains("Authentication required"), "{detail}");
    assert!(detail.contains("[REDACTED:"), "{detail}");
    let token = format!("ghp_{}", "0".repeat(36));
    for e in &evs {
        let json = serde_json::to_string(e).unwrap();
        assert!(!json.contains(&token), "{json}");
    }
    let rules = &t14.redaction.applied_rules;
    assert!(!s13.redaction.applied_rules.is_empty());
    for rule in &s13.redaction.applied_rules {
        assert!(rules.contains(rule), "{rules:?}");
    }
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// A prompt error that is not `auth_required` keeps `session_unavailable` and still carries the
/// agent's error text.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prompt_error_interrupt_carries_detail() {
    let fx = Fx::new("prompt-error").await;
    fx.set_scenario("prompt-error");
    let task = fx.create("anything").await;
    fx.wait_task(&task, TaskState::Interrupted).await;
    let evs = fx.task_events(&task);
    let session = fx.sessions(&task)[0].id.clone();
    let s13 = session_change(&evs, &session, "active", "failed").expect("S13");
    assert_eq!(s13.payload["error"]["code"], "prompt_failed");
    let t14 = task_change_to(&evs, "interrupted").unwrap();
    assert_eq!(t14.payload["interruption"]["reason"], "session_unavailable");
    let detail = t14.payload["interruption"]["detail"].as_str().unwrap();
    assert!(detail.contains("-32603: boom"), "{detail}");
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// The agent's reason is only in the JSON-RPC `error.data`. It reaches `interruption.detail`, and
/// one redactor holds the app's known secrets: a pattern rule that runs before them would keep
/// the tail of a secret (`Bearer abcdefgh!tail-of-the-secret`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prompt_error_data_reaches_the_interrupt_detail_redacted() {
    let opts = Opts {
        secrets: vec!["abcdefgh!tail-of-the-secret".into()],
        ..Opts::default()
    };
    let fx = Fx::with("prompt-error-data", opts).await;
    fx.set_scenario("prompt-error-data");
    let task = fx.create("anything").await;
    fx.wait_task(&task, TaskState::Interrupted).await;
    let evs = fx.task_events(&task);
    let t14 = task_change_to(&evs, "interrupted").unwrap();
    assert_eq!(t14.payload["interruption"]["reason"], "session_unavailable");
    let detail = t14.payload["interruption"]["detail"].as_str().unwrap();
    assert!(
        detail.contains("Internal error: connect ECONNREFUSED api.example.test:443"),
        "{detail}"
    );
    assert!(detail.contains("token [REDACTED:github_token]"), "{detail}");
    for e in &evs {
        let json = serde_json::to_string(e).unwrap();
        assert!(!json.contains("ghp_0"), "{json}");
        assert!(!json.contains("tail-of-the-secret"), "{json}");
    }
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

impl Fx {
    /// A task in `running` whose implementation session is idle after the warm-up turn.
    async fn running_idle(&self, objective: &str) -> (TaskId, SessionId) {
        let task = self.create(objective).await;
        self.wait_task(&task, TaskState::Running).await;
        self.wait_events(&task, "the first prompt", |evs| !prompts(evs).is_empty())
            .await;
        let session = self.wait_session(&task, SessionState::Idle).await;
        (task, session)
    }

    /// A running task whose agent asks to edit `readme.txt` of the task's own worktree (a user
    /// prompt with `EDIT-PATH:` and `extra` lines): the permission waits for the user and the
    /// task is `awaiting_approval`.
    async fn pending_edit(&self, extra: &str) -> (TaskId, SessionId) {
        let (task, session) = self.running_idle("SAY: ready").await;
        let target = self.worktree_of(&task).join("readme.txt");
        let text = format!("EDIT-PATH: {}\n{extra}", target.display());
        self.svc().prompt(&task, &text).await.unwrap();
        self.wait_task(&task, TaskState::AwaitingApproval).await;
        (task, session)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_while_awaiting_approval() {
    let fx = Fx::new("pause-approval").await;
    let (task, session) = fx.pending_edit("").await;
    fx.svc().pause(&task).await.unwrap();
    fx.wait_events(&task, "the session closed", |evs| {
        session_change(evs, &session, "idle", "closed").is_some()
    })
    .await;
    let evs = fx.task_events(&task);
    let resolved = find(&evs, |e| e.event_type.as_str() == "approval.resolved").unwrap();
    assert_eq!(resolved.payload["state"], "cancelled");
    let t20 = task_change_to(&evs, "interrupted").unwrap();
    assert_eq!(t20.payload["from"], "awaiting_approval");
    assert_eq!(t20.payload["interruption"]["reason"], "user_paused");
    assert_eq!(t20.payload["interruption"]["phase"], "running");
    assert_eq!(t20.actor.kind.as_str(), "user");
    assert!(resolved.seq < t20.seq);
    let s06 = session_change(&evs, &session, "idle", "closed").unwrap();
    assert_eq!(s06.payload["outcome"], "abandoned");
    assert!(t20.seq < s06.seq);
    assert_eq!(
        std::fs::read_to_string(fx.worktree_of(&task).join("readme.txt"))
            .unwrap()
            .trim_end(),
        "source"
    );
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_and_resume_running() {
    let fx = Fx::new("pause-resume").await;
    let (task, old) = fx.running_idle("SAY: hello").await;
    fx.svc().pause(&task).await.unwrap();
    assert_eq!(fx.state(&task), TaskState::Interrupted);
    let evs = fx.task_events(&task);
    let t14 = task_change_to(&evs, "interrupted").unwrap();
    assert_eq!(t14.payload["from"], "running");
    assert_eq!(t14.payload["interruption"]["reason"], "user_paused");
    assert_eq!(t14.actor.kind.as_str(), "user");
    let s06 = session_change(&evs, &old, "idle", "closed").expect("S06");
    assert_eq!(s06.payload["trigger"], "session_closed");
    assert_eq!(s06.payload["outcome"], "abandoned");
    assert_eq!(s06.actor.kind.as_str(), "orchestrator");
    fx.no_process_left().await;

    fx.svc().resume(&task).await.unwrap();
    fx.wait_task(&task, TaskState::Running).await;
    fx.wait_events(&task, "the handoff prompt", |evs| prompts(evs).len() == 2)
        .await;
    let evs = fx.task_events(&task);
    assert!(!evs
        .iter()
        .any(|e| is_session_change(e) && e.payload["to"] == "disconnected"));
    assert_eq!(
        evs.iter()
            .filter(|e| is_task_change(e) && e.payload["to"] == "interrupted")
            .count(),
        1
    );
    let changes = task_changes(&evs);
    let i = changes.iter().position(|c| c.1 == "interrupted").unwrap();
    assert_eq!(
        changes[i + 1..],
        [
            tc("interrupted", "queued", "resume_requested", "user"),
            tc("queued", "preparing", "scheduled", "orchestrator"),
            tc("preparing", "running", "session_ready", "orchestrator"),
        ]
    );
    let t44 = task_change_to(&evs, "queued").unwrap();
    assert_eq!(t44.payload["resume_phase"], "running");
    let sessions = fx.sessions(&task);
    assert_eq!(sessions.len(), 2);
    let new = &sessions[1];
    assert_eq!(new.role, SessionRole::Repair);
    let created = find(&evs, |e| {
        e.event_type.as_str() == "session.created" && e.session_id.as_ref() == Some(&new.id)
    })
    .unwrap();
    assert_eq!(created.payload["supersedes_session_id"], old.as_str());
    let handoff = prompts(&evs)[1];
    assert_eq!(handoff.session_id.as_ref(), Some(&new.id));
    assert_eq!(handoff.payload["origin"], "handoff");
    assert!(prompt_text(handoff).contains("SAY: hello"));
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_with_pending_approval() {
    let fx = Fx::new("cancel-approval").await;
    for round in 0..10 {
        let (task, session) = fx.pending_edit("").await;
        fx.svc().cancel(&task).await.unwrap();
        fx.wait_events(&task, "the session closed", |evs| {
            session_change(evs, &session, "idle", "closed").is_some()
        })
        .await;
        let evs = fx.task_events(&task);
        let resolved = find(&evs, |e| e.event_type.as_str() == "approval.resolved").unwrap();
        assert_eq!(resolved.payload["state"], "cancelled", "round {round}");
        assert_eq!(resolved.actor.kind.as_str(), "user", "round {round}");
        let t21 = task_change_to(&evs, "cancelled").unwrap();
        assert_eq!(t21.payload["from"], "awaiting_approval");
        assert_eq!(t21.actor.kind.as_str(), "user");
        let s15 = session_change(&evs, &session, "awaiting_permission", "idle").expect("S15");
        assert_eq!(s15.actor.kind.as_str(), "adapter");
        let s06 = session_change(&evs, &session, "idle", "closed").unwrap();
        assert_eq!(s06.payload["outcome"], "cancelled");
        assert_eq!(s06.actor.kind.as_str(), "orchestrator");
        assert!(
            resolved.seq < t21.seq && resolved.seq < s15.seq,
            "round {round}"
        );
        assert!(s15.seq < s06.seq && t21.seq < s06.seq, "round {round}");
        assert!(!evs
            .iter()
            .any(|e| is_session_change(e) && e.payload["to"] == "disconnected"));
        assert!(!evs
            .iter()
            .any(|e| is_task_change(e) && e.payload["to"] == "interrupted"));
    }
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_then_agent_exits_before_turn_end() {
    let fx = Fx::new("cancel-exit").await;
    let (task, session) = fx.pending_edit("ON-CANCEL: exit").await;
    fx.svc().cancel(&task).await.unwrap();
    assert_eq!(fx.state(&task), TaskState::Cancelled);
    fx.wait_events(&task, "the session closed", |evs| {
        session_change(evs, &session, "disconnected", "closed").is_some()
    })
    .await;
    let evs = fx.task_events(&task);
    let resolved = find(&evs, |e| e.event_type.as_str() == "approval.resolved").unwrap();
    let t21 = task_change_to(&evs, "cancelled").unwrap();
    assert!(resolved.seq < t21.seq);
    let s16 = session_change(&evs, &session, "awaiting_permission", "disconnected").expect("S16");
    assert_eq!(s16.actor.kind.as_str(), "adapter");
    let s21 = session_change(&evs, &session, "disconnected", "closed").unwrap();
    assert_eq!(s21.payload["outcome"], "cancelled");
    assert!(s16.seq < s21.seq);
    assert_eq!(fx.sessions(&task)[0].state, SessionState::Closed);
    assert!(!evs
        .iter()
        .any(|e| is_task_change(e) && e.payload["to"] == "interrupted"));
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// An agent that needs a sign-in answers `session/new` with ACP `auth_required` (-32000): the task
/// fails (T10) with that code and the agent's redacted error, both listed on the task row until a
/// retry leaves `failed`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn launch_auth_error_fails_with_auth_required_and_the_agents_error() {
    let opts = Opts {
        secrets: vec!["abcdefgh!tail-of-the-secret".into()],
        ..Opts::default()
    };
    let fx = Fx::with("launch-auth", opts).await;
    fx.set_scenario("auth-required");
    let task = fx.create("SAY: ok").await;
    fx.wait_task(&task, TaskState::Failed).await;
    let evs = fx.task_events(&task);
    let session = fx.sessions(&task)[0].id.clone();
    let s03 = session_change(&evs, &session, "starting", "failed").expect("S03");
    assert_eq!(s03.payload["error"]["code"], "auth_required");
    let t10 = task_change_to(&evs, "failed").unwrap();
    assert!(s03.seq < t10.seq);
    assert_eq!(t10.payload["trigger"], "preparation_failed");
    let failure = &t10.payload["failure"];
    assert_eq!(failure["code"], "auth_required");
    let message = failure["message"].as_str().unwrap();
    assert!(
        message.contains("-32000: Authentication required: connect ECONNREFUSED"),
        "{message}"
    );
    assert!(
        message.contains("token [REDACTED:github_token]"),
        "{message}"
    );
    for e in &evs {
        let json = serde_json::to_string(e).unwrap();
        assert!(!json.contains("ghp_0"), "{json}");
        assert!(!json.contains("tail-of-the-secret"), "{json}");
    }
    assert!(!s03.redaction.applied_rules.is_empty());
    for rule in &s03.redaction.applied_rules {
        assert!(t10.redaction.applied_rules.contains(rule), "{rule}");
    }
    let listed = |task| fx.store.task(task).unwrap().unwrap().failure;
    assert_eq!(serde_json::to_value(listed(&task)).unwrap(), *failure);

    fx.set_scenario("scripted");
    fx.svc().retry(&task).await.unwrap();
    fx.wait_task(&task, TaskState::Running).await;
    assert_eq!(listed(&task), None);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retry_restarts_from_running() {
    let fx = Fx::new("retry").await;
    let good = fx.exe.clone();
    fx.adapter.lock().unwrap().launch = Launch::Executable {
        program: fx.dir.path().join("no such agent.exe"),
    };
    let task = fx.create("SAY: again").await;
    fx.wait_task(&task, TaskState::Failed).await;
    let evs = fx.task_events(&task);
    let t10 = task_change_to(&evs, "failed").unwrap();
    assert_eq!(t10.payload["from"], "preparing");
    assert_eq!(t10.payload["trigger"], "preparation_failed");
    assert_eq!(t10.payload["failure"]["code"], "launch_failed");
    assert_eq!(t10.actor.kind.as_str(), "orchestrator");

    fx.adapter.lock().unwrap().launch = Launch::Executable { program: good };
    fx.svc().retry(&task).await.unwrap();
    fx.wait_task(&task, TaskState::Running).await;
    let evs = fx.task_events(&task);
    let changes = task_changes(&evs);
    let i = changes.iter().position(|c| c.1 == "failed").unwrap();
    assert_eq!(
        changes[i + 1..],
        [
            tc("failed", "queued", "retry_requested", "user"),
            tc("queued", "preparing", "scheduled", "orchestrator"),
            tc("preparing", "running", "session_ready", "orchestrator"),
        ]
    );
    assert!(task_change_to(&evs, "queued")
        .and_then(|e| e.payload.get("resume_phase"))
        .is_none());
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retry_and_resume_refused_in_wrong_state() {
    let fx = Fx::new("refused").await;
    let (task, _) = fx.running_idle("SAY: x").await;
    let before = fx.task_events(&task).len();
    assert!(fx.svc().retry(&task).await.is_err());
    assert!(fx.svc().resume(&task).await.is_err());
    assert!(fx.svc().abandon(&task).await.is_err());
    assert_eq!(fx.task_events(&task).len(), before);
    fx.svc().cancel(&task).await.unwrap();
    assert!(fx.svc().pause(&task).await.is_err());
    assert!(fx.svc().cancel(&task).await.is_err());
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn create_validates_objective() {
    let fx = Fx::new("objective").await;
    for bad in [String::new(), "   ".into(), "x".repeat(20_001)] {
        let r = fx
            .svc()
            .create(NewTask {
                project_id: fx.project.clone(),
                objective: bad,
                adapter_id: AdapterId::parse(ADAPTER).unwrap(),
                issue: None,
            })
            .await;
        assert!(matches!(
            r,
            Err(agentdock_orchestrator::TaskError::BadObjective)
        ));
    }
    assert!(all_events(&fx.store).is_empty());
    let ok = fx.create(&"x".repeat(20_000)).await;
    fx.wait_task(&ok, TaskState::Running).await;
    fx.svc().cancel(&ok).await.unwrap();
    fx.no_process_left().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn untrusted_workspace_pauses_before_launch() {
    let fx = Fx::with(
        "untrusted",
        Opts {
            trusted: false,
            agent_config: true,
            ..Opts::default()
        },
    )
    .await;
    let task = fx.create("SAY: hi").await;
    fx.wait_task(&task, TaskState::Interrupted).await;
    let evs = fx.task_events(&task);
    assert!(!evs
        .iter()
        .any(|e| e.event_type.as_str() == "session.created"));
    assert!(fx.launched.lock().unwrap().is_empty());
    assert!(!image_running(&fx.exe));
    let t09 = task_change_to(&evs, "interrupted").unwrap();
    assert_eq!(t09.payload["from"], "preparing");
    assert_eq!(
        t09.payload["interruption"]["reason"],
        "workspace_trust_required"
    );
    assert_eq!(t09.payload["interruption"]["auto_resume_armed"], false);
    assert_eq!(t09.actor.kind.as_str(), "orchestrator");
    assert!(find(&evs, |e| is_task_change(e) && e.payload["to"] == "failed").is_none());

    let wt = fx.worktree_of(&task);
    let digest = fx.untrusted_status_digest(Some(&wt));
    fx.trust.confirm(&fx.src, Some(&wt), &digest).unwrap();
    fx.svc().resume(&task).await.unwrap();
    fx.wait_task(&task, TaskState::Running).await;
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// A hook that signals `reached` and then waits for `release`.
fn gate() -> (
    Arc<Notify>,
    Arc<Notify>,
    agentdock_orchestrator::tasks::TestHookFn,
) {
    let (reached, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (r, l) = (reached.clone(), release.clone());
    let hook: agentdock_orchestrator::tasks::TestHookFn = Arc::new(move || {
        let (r, l) = (r.clone(), l.clone());
        Box::pin(async move {
            r.notify_one();
            l.notified().await;
        })
    });
    (reached, release, hook)
}

/// Like [`gate`], but only the first call is held; later calls pass at once.
fn gate_first() -> (
    Arc<Notify>,
    Arc<Notify>,
    agentdock_orchestrator::tasks::TestHookFn,
) {
    let (reached, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (r, l) = (reached.clone(), release.clone());
    let first = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let hook: agentdock_orchestrator::tasks::TestHookFn = Arc::new(move || {
        let (r, l) = (r.clone(), l.clone());
        let hold = first.swap(false, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move {
            if hold {
                r.notify_one();
                l.notified().await;
            }
        })
    });
    (reached, release, hook)
}

/// A launch hook that lets `initialize` wait 10 minutes (a `hang-init` launch stays `starting`).
fn long_init() -> agentdock_orchestrator::tasks::EditLaunchFn {
    Arc::new(|cfg: &mut SessionConfig| cfg.timeouts.initialize = Duration::from_secs(600))
}

/// Counts the calls of a hook (as `after_prepare`: the preparations that ended).
#[derive(Clone, Default)]
struct Count(Arc<AtomicUsize>);

impl Count {
    fn hook(&self) -> agentdock_orchestrator::tasks::TestHookFn {
        let n = self.0.clone();
        Arc::new(move || {
            n.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {})
        })
    }

    async fn wait(&self, want: usize) {
        let deadline = Instant::now() + LONG;
        while self.0.load(Ordering::SeqCst) < want {
            assert!(
                Instant::now() < deadline,
                "the hook ran {} of {want} times",
                self.0.load(Ordering::SeqCst)
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

/// Holds the `n`-th call of a hook (counted from 1) until `release`; every other call passes.
fn gate_nth(
    n: usize,
) -> (
    Arc<Notify>,
    Arc<Notify>,
    agentdock_orchestrator::tasks::TestHookFn,
) {
    let (reached, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (r, l) = (reached.clone(), release.clone());
    let calls = Arc::new(AtomicUsize::new(0));
    let hook: agentdock_orchestrator::tasks::TestHookFn = Arc::new(move || {
        let (r, l) = (r.clone(), l.clone());
        let hold = calls.fetch_add(1, Ordering::SeqCst) + 1 == n;
        Box::pin(async move {
            if hold {
                r.notify_one();
                l.notified().await;
            }
        })
    });
    (reached, release, hook)
}

/// Signals `reached` on the `n`-th call of a hook (counted from 1); never holds a call.
fn notify_nth(n: usize) -> (Arc<Notify>, agentdock_orchestrator::tasks::TestHookFn) {
    let reached = Arc::new(Notify::new());
    let r = reached.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let hook: agentdock_orchestrator::tasks::TestHookFn = Arc::new(move || {
        if calls.fetch_add(1, Ordering::SeqCst) + 1 == n {
            r.notify_one();
        }
        Box::pin(async {})
    });
    (reached, hook)
}

/// Review #169 B1 (1): an old preparation held before it closes the earlier run's sessions while
/// the task is paused and resumed. Released after the new run is `running` with an idle session,
/// it closes nothing and writes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_preparation_leaves_new_session_open() {
    let (reached, release, hold) = gate_first();
    let ended = Count::default();
    let fx = Fx::with(
        "stale-close",
        Opts {
            hooks: TaskTestHooks {
                before_close_sessions: Some(hold),
                after_prepare: Some(ended.hook()),
                ..TaskTestHooks::default()
            },
            ..Opts::default()
        },
    )
    .await;
    let task = fx.create("SAY: hi").await;
    tokio::time::timeout(LONG, reached.notified())
        .await
        .unwrap();
    fx.svc().pause(&task).await.unwrap();
    fx.svc().resume(&task).await.unwrap();
    fx.wait_task(&task, TaskState::Running).await;
    fx.wait_events(&task, "the first prompt", |evs| !prompts(evs).is_empty())
        .await;
    let session = fx.wait_session(&task, SessionState::Idle).await;
    ended.wait(1).await;
    let changes_before = task_changes(&fx.task_events(&task)).len();
    release.notify_one();
    ended.wait(2).await;
    let evs = fx.task_events(&task);
    assert!(
        session_change(&evs, &session, "idle", "closed").is_none(),
        "{:#?}",
        summary(&evs)
    );
    assert_eq!(fx.sessions(&task).len(), 1);
    assert_eq!(fx.sessions(&task)[0].state, SessionState::Idle);
    assert_eq!(fx.state(&task), TaskState::Running);
    assert_eq!(task_changes(&evs).len(), changes_before);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// Review #169 B1 (2): an old preparation held before its trust check while the task is paused,
/// trusted and resumed; the new run is `preparing` (held before it closes sessions) when the
/// trust is revoked and the old preparation's check refuses. The refusal pauses nothing, and the
/// new run (trusted again) launches with its own abort flag.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_trust_refusal_leaves_preparing_relaunch_alone() {
    let (reached, release, hold_old) = gate_first();
    let (reached_new, release_new, hold_new) = gate_nth(2);
    let ended = Count::default();
    let fx = Fx::with(
        "stale-trust",
        Opts {
            trusted: false,
            agent_config: true,
            hooks: TaskTestHooks {
                before_trust_check: Some(hold_old),
                before_close_sessions: Some(hold_new),
                after_prepare: Some(ended.hook()),
                edit_launch: Some(long_init()),
                ..TaskTestHooks::default()
            },
            ..Opts::default()
        },
    )
    .await;
    let task = fx.create("SAY: hi").await;
    tokio::time::timeout(LONG, reached.notified())
        .await
        .unwrap();
    fx.svc().pause(&task).await.unwrap();
    let wt = fx.worktree_of(&task);
    let digest = fx.untrusted_status_digest(Some(&wt));
    fx.trust.confirm(&fx.src, Some(&wt), &digest).unwrap();
    fx.set_scenario("hang-init");
    fx.svc().resume(&task).await.unwrap();
    tokio::time::timeout(LONG, reached_new.notified())
        .await
        .unwrap();
    fx.trust.revoke(&fx.src).unwrap();
    let changes_before = task_changes(&fx.task_events(&task)).len();
    release.notify_one();
    ended.wait(1).await;
    let evs = fx.task_events(&task);
    assert_eq!(
        fx.state(&task),
        TaskState::Preparing,
        "{:#?}",
        summary(&evs)
    );
    assert_eq!(task_changes(&evs).len(), changes_before);
    let digest = fx.untrusted_status_digest(Some(&wt));
    fx.trust.confirm(&fx.src, Some(&wt), &digest).unwrap();
    release_new.notify_one();
    let session = fx.wait_session(&task, SessionState::Starting).await;
    assert_relaunch_untouched(&fx, &task, &session, changes_before, 1).await;
}

/// Review #169 B2: an old preparation held before its trust check fails (its adapter is gone)
/// while the new run is `preparing` (held before it closes sessions): no T10 for the new run,
/// and the new run launches once the adapter is back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_preparation_failure_leaves_preparing_relaunch_alone() {
    let (reached, release, hold_old) = gate_first();
    let (reached_new, release_new, hold_new) = gate_nth(2);
    let ended = Count::default();
    let fx = Fx::with(
        "stale-fail",
        Opts {
            hooks: TaskTestHooks {
                before_trust_check: Some(hold_old),
                before_close_sessions: Some(hold_new),
                after_prepare: Some(ended.hook()),
                edit_launch: Some(long_init()),
                ..TaskTestHooks::default()
            },
            ..Opts::default()
        },
    )
    .await;
    let task = fx.create("SAY: hi").await;
    tokio::time::timeout(LONG, reached.notified())
        .await
        .unwrap();
    fx.svc().pause(&task).await.unwrap();
    fx.set_scenario("hang-init");
    fx.svc().resume(&task).await.unwrap();
    tokio::time::timeout(LONG, reached_new.notified())
        .await
        .unwrap();
    fx.adapter_gone.store(true, Ordering::SeqCst);
    let changes_before = task_changes(&fx.task_events(&task)).len();
    release.notify_one();
    ended.wait(1).await;
    let evs = fx.task_events(&task);
    assert_eq!(
        fx.state(&task),
        TaskState::Preparing,
        "{:#?}",
        summary(&evs)
    );
    assert_eq!(task_changes(&evs).len(), changes_before);
    fx.adapter_gone.store(false, Ordering::SeqCst);
    release_new.notify_one();
    let session = fx.wait_session(&task, SessionState::Starting).await;
    assert_relaunch_untouched(&fx, &task, &session, changes_before, 1).await;
}

/// An old preparation whose launch succeeded is held before it re-takes the task lock while the
/// task is paused and resumed. The new run waits for it before it closes sessions: given 30 s,
/// it does not reach its trust check (going on would supersede a session that is still open,
/// which the store refuses). The old session is closed as `superseded` and never becomes the task's
/// session (no T04 for it); the new run then supersedes it and launches.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_launch_is_not_handed_over() {
    let (reached, release, hold) = gate_first();
    let (new_run_waits, mark) = notify_nth(2);
    let (new_run_at_trust, mark_trust) = notify_nth(2);
    let ended = Count::default();
    let fx = Fx::with(
        "stale-handover",
        Opts {
            hooks: TaskTestHooks {
                after_launch_ok: Some(hold),
                before_close_sessions: Some(mark),
                before_trust_check: Some(mark_trust),
                after_prepare: Some(ended.hook()),
                edit_launch: Some(long_init()),
                ..TaskTestHooks::default()
            },
            ..Opts::default()
        },
    )
    .await;
    let task = fx.create("SAY: hi").await;
    tokio::time::timeout(LONG, reached.notified())
        .await
        .unwrap();
    let old = fx.wait_session(&task, SessionState::Idle).await;
    fx.svc().pause(&task).await.unwrap();
    fx.set_scenario("hang-init");
    fx.svc().resume(&task).await.unwrap();
    tokio::time::timeout(LONG, new_run_waits.notified())
        .await
        .unwrap();
    let went_on = tokio::time::timeout(Duration::from_secs(30), new_run_at_trust.notified())
        .await
        .is_ok();
    assert!(
        !went_on,
        "the new run went on while the old one held its session"
    );
    let changes_before = task_changes(&fx.task_events(&task)).len();
    release.notify_one();
    ended.wait(1).await;
    let session = fx.wait_session(&task, SessionState::Starting).await;
    let evs = fx.task_events(&task);
    let closed = session_change(&evs, &old, "idle", "closed").expect("old session closed");
    assert_eq!(closed.payload["outcome"], "superseded");
    let launched = fx.launched.lock().unwrap().clone();
    assert_eq!(launched.last().unwrap().supersedes.as_ref(), Some(&old));
    assert_relaunch_untouched(&fx, &task, &session, changes_before, 2).await;
}

/// The new run is still `preparing` with its launch going on; a cancel then stops it (S03
/// `launch_failed`, `cancelled`).
async fn assert_relaunch_untouched(
    fx: &Fx,
    task: &TaskId,
    session: &SessionId,
    changes_before: usize,
    sessions: usize,
) {
    let evs = fx.task_events(task);
    assert_eq!(fx.state(task), TaskState::Preparing, "{:#?}", summary(&evs));
    assert_eq!(task_changes(&evs).len(), changes_before);
    assert!(session_change(&evs, session, "starting", "failed").is_none());
    assert_eq!(fx.sessions(task).len(), sessions);
    fx.svc().cancel(task).await.unwrap();
    fx.wait_events(task, "the launch stopped", |evs| {
        session_change(evs, session, "starting", "failed").is_some()
    })
    .await;
    let evs = fx.task_events(task);
    assert_eq!(
        task_change_to(&evs, "cancelled").unwrap().payload["from"],
        "preparing"
    );
    let s03 = session_change(&evs, session, "starting", "failed").unwrap();
    assert_eq!(s03.payload["outcome"], "cancelled");
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// Known gap (P8-3 "Verified during implementation" 1; P4-3 §5A: H0 steps 1–3 are not atomic):
/// a permission request moves the task to `awaiting_approval` after the cancel chose
/// `running → cancelled`. That cancel fails with no task transition written; the next cancel
/// succeeds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_overtaken_by_permission_request_fails_then_succeeds() {
    let (reached, release, hold) = gate_first();
    let fx = Fx::with(
        "cancel-overtaken",
        Opts {
            hooks: TaskTestHooks {
                phase_exit_after_plan: Some(hold),
                ..TaskTestHooks::default()
            },
            ..Opts::default()
        },
    )
    .await;
    let (task, _) = fx.running_idle("SAY: ready").await;
    let (svc, id) = (fx.svc().clone(), task.clone());
    let first = tokio::spawn(async move { svc.cancel(&id).await });
    tokio::time::timeout(LONG, reached.notified())
        .await
        .unwrap();
    let target = fx.worktree_of(&task).join("readme.txt");
    // `prompt` waits for the task lock the cancel holds here; the agent's own request does not.
    fx.svc()
        .prompt_without_task_lock(&task, &format!("EDIT-PATH: {}", target.display()))
        .await
        .unwrap();
    fx.wait_task(&task, TaskState::AwaitingApproval).await;
    let changes_before = task_changes(&fx.task_events(&task)).len();
    release.notify_one();
    let err = first.await.unwrap().unwrap_err();
    assert!(
        matches!(err, agentdock_orchestrator::TaskError::Transition(_)),
        "{err:?}"
    );
    let evs = fx.task_events(&task);
    assert_eq!(
        task_changes(&evs).len(),
        changes_before,
        "{:#?}",
        summary(&evs)
    );
    assert_eq!(fx.state(&task), TaskState::AwaitingApproval);
    fx.svc().cancel(&task).await.unwrap();
    let evs = fx.task_events(&task);
    assert_eq!(
        task_change_to(&evs, "cancelled").unwrap().payload["from"],
        "awaiting_approval"
    );
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn safety_pause_after_cancel_writes_nothing() {
    let (reached, release, hook) = gate();
    let ended = Count::default();
    let fx = Fx::with(
        "safety-after-cancel",
        Opts {
            trusted: false,
            agent_config: true,
            hooks: TaskTestHooks {
                before_trust_check: Some(hook),
                after_prepare: Some(ended.hook()),
                ..TaskTestHooks::default()
            },
            ..Opts::default()
        },
    )
    .await;
    let task = fx.create("SAY: hi").await;
    tokio::time::timeout(LONG, reached.notified())
        .await
        .unwrap();
    fx.svc().cancel(&task).await.unwrap();
    let after_cancel = fx.task_events(&task).last().unwrap().seq;
    release.notify_one();
    ended.wait(1).await;
    let evs = fx.task_events(&task);
    assert_eq!(
        evs.last().unwrap().seq,
        after_cancel,
        "{:#?}",
        summary(&evs)
    );
    assert_eq!(fx.state(&task), TaskState::Cancelled);
    assert!(task_change_to(&evs, "interrupted").is_none());
    assert!(!evs
        .iter()
        .any(|e| e.event_type.as_str() == "session.created"));
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_during_launch_writes_launch_failed_cancelled() {
    let fx = Fx::new("cancel-launch").await;
    fx.set_scenario("hang-init");
    let task = fx.create("anything").await;
    let session = fx.wait_session(&task, SessionState::Starting).await;
    let started = Instant::now();
    fx.svc().cancel(&task).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    fx.wait_events(&task, "S03", |evs| {
        session_change(evs, &session, "starting", "failed").is_some()
    })
    .await;
    let evs = fx.task_events(&task);
    let t11 = task_change_to(&evs, "cancelled").unwrap();
    assert_eq!(t11.payload["from"], "preparing");
    assert_eq!(t11.actor.kind.as_str(), "user");
    let s03 = session_change(&evs, &session, "starting", "failed").unwrap();
    assert_eq!(s03.payload["trigger"], "launch_failed");
    assert_eq!(s03.payload["outcome"], "cancelled");
    assert!(task_change_to(&evs, "failed").is_none());
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relaunch_after_aborted_launch_is_not_aborted() {
    let fx = Fx::new("relaunch").await;
    fx.set_scenario("hang-init");
    let task = fx.create("SAY: back").await;
    let first = fx.wait_session(&task, SessionState::Starting).await;
    fx.svc().pause(&task).await.unwrap();
    fx.wait_events(&task, "S03", |evs| {
        session_change(evs, &first, "starting", "failed").is_some()
    })
    .await;
    let evs = fx.task_events(&task);
    let t09 = task_change_to(&evs, "interrupted").unwrap();
    assert_eq!(t09.payload["from"], "preparing");
    assert_eq!(t09.payload["interruption"]["reason"], "user_paused");
    assert_eq!(t09.actor.kind.as_str(), "orchestrator");
    assert_eq!(
        session_change(&evs, &first, "starting", "failed")
            .unwrap()
            .payload["outcome"],
        "cancelled"
    );
    fx.set_scenario("scripted");
    fx.svc().resume(&task).await.unwrap();
    fx.wait_task(&task, TaskState::Running).await;
    assert_eq!(fx.sessions(&task).len(), 2);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_right_after_launch_ok_closes_new_session() {
    let (reached, release, hook) = gate();
    let fx = Fx::with(
        "cancel-after-ok",
        Opts {
            hooks: TaskTestHooks {
                after_launch_ok: Some(hook),
                ..TaskTestHooks::default()
            },
            ..Opts::default()
        },
    )
    .await;
    let task = fx.create("SAY: hi").await;
    tokio::time::timeout(LONG, reached.notified())
        .await
        .unwrap();
    let session = fx.wait_session(&task, SessionState::Idle).await;
    fx.svc().cancel(&task).await.unwrap();
    let evs = fx.task_events(&task);
    assert_eq!(
        task_change_to(&evs, "cancelled").unwrap().payload["from"],
        "preparing"
    );
    assert!(session_change(&evs, &session, "idle", "closed").is_none());
    release.notify_one();
    fx.wait_events(&task, "S06", |evs| {
        session_change(evs, &session, "idle", "closed").is_some()
    })
    .await;
    let evs = fx.task_events(&task);
    assert_eq!(
        session_change(&evs, &session, "idle", "closed")
            .unwrap()
            .payload["outcome"],
        "cancelled"
    );
    assert!(task_change_to(&evs, "running").is_none());
    assert!(prompts(&evs).is_empty());
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_config_copied_from_adapter() {
    // The mock answers no `session/set_mode`: the launch itself runs without the copied values.
    let strip: Arc<dyn Fn(&mut SessionConfig) + Send + Sync> = Arc::new(|cfg| {
        cfg.permission_mode = None;
        cfg.client_fs = false;
    });
    let fx = Fx::with(
        "config-copied",
        Opts {
            permission_mode: Some("plan".into()),
            client_fs: true,
            hooks: TaskTestHooks {
                edit_launch: Some(strip),
                ..TaskTestHooks::default()
            },
            ..Opts::default()
        },
    )
    .await;
    let (task, _) = fx.running_idle("SAY: one").await;
    fx.svc().pause(&task).await.unwrap();
    fx.svc().resume(&task).await.unwrap();
    fx.wait_task(&task, TaskState::Running).await;
    let launched = fx.launched.lock().unwrap().clone();
    assert_eq!(launched.len(), 2);
    assert_eq!(launched[0].role, SessionRole::Primary);
    assert_eq!(launched[1].role, SessionRole::Repair);
    assert_eq!(launched[1].supersedes.as_ref(), Some(&launched[0].session));
    for l in &launched {
        assert_eq!(l.permission_mode.as_deref(), Some("plan"));
        assert!(l.client_fs);
        // P4-6b: the effective trust rules reach the ACP fs guard (instruction rules excluded).
        assert!(l.agent_config_paths.contains(&".mcp.json".to_owned()));
        assert!(l.agent_config_paths.contains(&".claude/hooks".to_owned()));
        assert!(!l.agent_config_paths.contains(&"AGENTS.md".to_owned()));
    }
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;

    let plain = Fx::new("config-unset").await;
    let (task, _) = plain.running_idle("SAY: two").await;
    let launched = plain.launched.lock().unwrap().clone();
    assert_eq!(launched[0].permission_mode, None);
    assert!(!launched[0].client_fs);
    plain.svc().cancel(&task).await.unwrap();
    plain.no_process_left().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_outcome_follows_task_end() {
    let fx = Fx::new("outcomes").await;
    let (cancelled, s1) = fx.running_idle("SAY: a").await;
    fx.svc().cancel(&cancelled).await.unwrap();
    let (paused, s2) = fx.running_idle("SAY: b").await;
    fx.svc().pause(&paused).await.unwrap();
    // The third task ends by the repair limit (T25): the same check fails twice in a row.
    let (failed, s3) = fx.running_idle("SAY: c").await;
    fx.fail_same_check_twice(&failed).await;
    let evs = all_events(&fx.store);
    for (session, outcome) in [(&s1, "cancelled"), (&s2, "abandoned"), (&s3, "failed")] {
        let close = session_change(&evs, session, "idle", "closed").unwrap();
        assert_eq!(close.payload["outcome"], outcome);
    }
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[test]
fn restart_leaves_tasks_interrupted_and_resume_closes_old_session_first() {
    let rt = runtime();
    let (mut fx, task, old) = rt.block_on(async {
        let fx = Fx::new("restart").await;
        let (task, old) = fx.running_idle("SAY: before").await;
        (fx, task, old)
    });
    fx.crash(rt);
    let rt = runtime();
    rt.block_on(async {
        fx.no_process_left().await;
        let report = fx.restart(TaskTestHooks::default());
        assert!(report.tasks_interrupted.contains(&task));
        assert_eq!(fx.state(&task), TaskState::Interrupted);
        let row = fx.store.task(&task).unwrap().unwrap();
        assert_eq!(
            row.interruption.as_ref().unwrap().reason,
            agentdock_core::InterruptionReason::HostCrashed
        );
        assert_eq!(fx.sessions(&task)[0].state, SessionState::Disconnected);
        fx.svc().tick().await.unwrap();
        assert_eq!(fx.state(&task), TaskState::Interrupted);
        assert_eq!(fx.sessions(&task).len(), 1);

        fx.svc().resume(&task).await.unwrap();
        fx.wait_task(&task, TaskState::Running).await;
        let evs = fx.task_events(&task);
        let s21 = session_change(&evs, &old, "disconnected", "closed").expect("S21");
        assert_eq!(s21.payload["trigger"], "superseded");
        assert_eq!(s21.payload["outcome"], "superseded");
        let new = fx.sessions(&task)[1].id.clone();
        let created = find(&evs, |e| {
            e.event_type.as_str() == "session.created" && e.session_id.as_ref() == Some(&new)
        })
        .unwrap();
        assert!(s21.seq < created.seq);
        assert_eq!(created.payload["supersedes_session_id"], old.as_str());
        assert_eq!(created.payload["adapter_id"], ADAPTER);
        fx.svc().cancel(&task).await.unwrap();
        fx.no_process_left().await;
        assert_replays(&fx.store);
    });
}

#[test]
fn abandon_interrupted_task_closes_sessions() {
    let rt = runtime();
    let (mut fx, task, old) = rt.block_on(async {
        let fx = Fx::new("abandon").await;
        let (task, old) = fx.running_idle("SAY: before").await;
        (fx, task, old)
    });
    fx.crash(rt);
    let rt = runtime();
    rt.block_on(async {
        fx.no_process_left().await;
        fx.restart(TaskTestHooks::default());
        fx.svc().abandon(&task).await.unwrap();
        assert_eq!(fx.state(&task), TaskState::Failed);
        let evs = fx.task_events(&task);
        let t45 = task_change_to(&evs, "failed").unwrap();
        assert_eq!(t45.payload["from"], "interrupted");
        assert_eq!(t45.payload["trigger"], "abandoned");
        assert_eq!(
            t45.payload["failure"],
            serde_json::json!({"code": "abandoned_by_user"})
        );
        assert_eq!(t45.actor.kind.as_str(), "user");
        let s21 = session_change(&evs, &old, "disconnected", "closed").expect("S21");
        assert_eq!(s21.payload["trigger"], "abandoned");
        assert_eq!(s21.payload["outcome"], "abandoned");
        assert_eq!(fx.sessions(&task).len(), 1);
        assert!(fx.launched.lock().unwrap().len() == 1);
        assert!(!image_running(&fx.exe));
        assert_replays(&fx.store);
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_paused_task_writes_t46() {
    let fx = Fx::new("t46-paused").await;
    let (task, session) = fx.running_idle("SAY: x").await;
    fx.svc().pause(&task).await.unwrap();
    let before: Vec<_> = fx
        .task_events(&task)
        .into_iter()
        .filter(|e| e.session_id.as_ref() == Some(&session))
        .collect();
    fx.svc().cancel(&task).await.unwrap();
    let evs = fx.task_events(&task);
    let t46 = task_change_to(&evs, "cancelled").unwrap();
    assert_eq!(t46.payload["from"], "interrupted");
    assert_eq!(t46.actor.kind.as_str(), "user");
    let after = evs
        .iter()
        .filter(|e| e.session_id.as_ref() == Some(&session))
        .count();
    assert_eq!(after, before.len(), "the closed session is untouched");
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[test]
fn cancel_crashed_task_writes_t46() {
    let rt = runtime();
    let (mut fx, task, old) = rt.block_on(async {
        let fx = Fx::new("t46-crashed").await;
        let (task, old) = fx.running_idle("SAY: x").await;
        (fx, task, old)
    });
    fx.crash(rt);
    let rt = runtime();
    rt.block_on(async {
        fx.no_process_left().await;
        fx.restart(TaskTestHooks::default());
        fx.svc().cancel(&task).await.unwrap();
        let evs = fx.task_events(&task);
        let t46 = task_change_to(&evs, "cancelled").unwrap();
        assert_eq!(t46.payload["from"], "interrupted");
        let s21 = session_change(&evs, &old, "disconnected", "closed").expect("S21");
        assert_eq!(s21.payload["outcome"], "cancelled");
        assert!(t46.seq < s21.seq);
        assert_replays(&fx.store);
    });
}

// ---- the adapter after a restart (review #169 B3) --------------------------------------------

/// `adapter_id` of the `session.created` of the task's latest session.
fn latest_session_adapter(fx: &Fx, task: &TaskId) -> serde_json::Value {
    let latest = fx.sessions(task).last().expect("a session").id.clone();
    let evs = fx.task_events(task);
    let created = find(&evs, |e| {
        e.event_type.as_str() == "session.created" && e.session_id.as_ref() == Some(&latest)
    })
    .expect("session.created");
    created.payload["adapter_id"].clone()
}

/// A trust pause before any session, then a restart: confirm and resume launch with the adapter
/// of `task.created` (the service that created the task is gone).
#[test]
fn trust_pause_restart_confirm_resume_launches() {
    let rt = runtime();
    let (mut fx, task) = rt.block_on(async {
        let fx = Fx::with(
            "trust-restart",
            Opts {
                trusted: false,
                agent_config: true,
                ..Opts::default()
            },
        )
        .await;
        let task = fx.create("SAY: after restart").await;
        fx.wait_task(&task, TaskState::Interrupted).await;
        (fx, task)
    });
    fx.crash(rt);
    let rt = runtime();
    rt.block_on(async {
        let (prepared, after_prepare) = notify_nth(1);
        fx.restart(TaskTestHooks {
            after_prepare: Some(after_prepare),
            ..TaskTestHooks::default()
        });
        assert_eq!(fx.state(&task), TaskState::Interrupted);
        assert!(fx.sessions(&task).is_empty());
        let wt = fx.worktree_of(&task);
        let digest = fx.untrusted_status_digest(Some(&wt));
        fx.trust.confirm(&fx.src, Some(&wt), &digest).unwrap();
        fx.svc().resume(&task).await.unwrap();
        tokio::time::timeout(LONG, prepared.notified())
            .await
            .unwrap();
        let evs = fx.task_events(&task);
        assert_eq!(fx.state(&task), TaskState::Running, "{:#?}", summary(&evs));
        assert!(task_change_to(&evs, "failed").is_none());
        assert_eq!(latest_session_adapter(&fx, &task), ADAPTER);
        fx.svc().cancel(&task).await.unwrap();
        fx.no_process_left().await;
        assert_replays(&fx.store);
    });
}

/// A task still `queued` (never prepared) at a restart is scheduled and launched afterwards.
#[test]
fn queued_task_after_restart_is_launched() {
    let rt = runtime();
    let (mut fx, task) = rt.block_on(async {
        let fx = Fx::new("queued-restart").await;
        fx.svc().hold_scheduling();
        let task = fx.create("SAY: never started").await;
        fx.svc().tick().await.unwrap();
        assert_eq!(fx.state(&task), TaskState::Queued);
        (fx, task)
    });
    fx.crash(rt);
    let rt = runtime();
    rt.block_on(async {
        let (prepared, after_prepare) = notify_nth(1);
        fx.restart(TaskTestHooks {
            after_prepare: Some(after_prepare),
            ..TaskTestHooks::default()
        });
        assert_eq!(fx.state(&task), TaskState::Queued);
        fx.svc().tick().await.unwrap();
        tokio::time::timeout(LONG, prepared.notified())
            .await
            .unwrap();
        let evs = fx.task_events(&task);
        assert_eq!(fx.state(&task), TaskState::Running, "{:#?}", summary(&evs));
        assert!(task_change_to(&evs, "failed").is_none());
        assert_eq!(latest_session_adapter(&fx, &task), ADAPTER);
        fx.svc().cancel(&task).await.unwrap();
        fx.no_process_left().await;
        assert_replays(&fx.store);
    });
}

/// The `adapter_id` of the `task.created` that [`failed_task_history`] writes.
#[derive(Clone, Copy)]
enum Created {
    Adapter(&'static str),
    /// No key (an event written before the field existed).
    Absent,
    /// `"adapter_id": null`, written past the writer (which refuses it) and projected by
    /// `rebuild_projections`, which reads leniently.
    Null,
}

/// A task written without `TaskService::create` (so nothing of it is in memory, as after a
/// restart): `task.created` with `created`, T02, a primary session of `session_adapter` that
/// failed to start (S01, S03) and T10. Returns the task and that session.
async fn failed_task_history(
    fx: &Fx,
    created: Created,
    session_adapter: &str,
) -> (TaskId, SessionId) {
    use agentdock_core::payload::common::Failure;
    use agentdock_core::payload::task::AutoResumePolicy;
    use agentdock_core::payload::{SessionCreatedPayload, TaskCreatedPayload};
    use agentdock_core::{
        Actor, ActorKind, EventBody, LaunchMethod, Redaction, SessionOutcome, SessionTrigger,
        TaskTrigger,
    };

    let task = TaskId::generate();
    let session = SessionId::generate();
    let plan = fx.mgr.plan(&fx.src.to_string_lossy(), &task).await.unwrap();
    let append = |session: Option<&SessionId>, actor: ActorKind, body: EventBody| {
        common::append_to(&fx.store, &fx.project, &task, session, actor, vec![body]).unwrap();
    };
    let created_body = EventBody::TaskCreated(TaskCreatedPayload {
        objective: "SAY: from history".into(),
        state: TaskState::Queued,
        issue_url: None,
        branch: Some(plan.branch.clone()),
        worktree_path: Some(plan.path.to_string_lossy().into_owned()),
        adapter_id: match created {
            Created::Adapter(a) => Some(AdapterId::parse(a).unwrap()),
            Created::Absent | Created::Null => None,
        },
        auto_resume_policy: AutoResumePolicy {
            on_quota_reset: false,
            on_rate_limit: false,
        },
    });
    if let Created::Null = created {
        let now = Timestamp::now();
        let mut env = EventEnvelope::new_live(
            fx.store.authority().clone(),
            Some(fx.project.clone()),
            Some(task.clone()),
            None,
            Actor {
                kind: ActorKind::User,
                id: None,
            },
            &created_body,
            Redaction {
                policy_version: 1,
                applied_rules: vec![],
            },
            now,
            now,
        );
        env.seq = fx.store.head_seq(fx.store.authority()).unwrap() + 1;
        env.payload["adapter_id"] = serde_json::Value::Null;
        fx.store
            .transact(|tx| {
                tx.sql().execute(
                    "INSERT INTO events (authority_id, seq, id, type, project_id, task_id, \
                     actor_kind, provenance, occurred_at, recorded_at, envelope_json) \
                     VALUES (?1, ?2, ?3, 'task.created', ?4, ?5, 'user', 'live', ?6, ?6, ?7)",
                    rusqlite::params![
                        env.authority_id.as_str(),
                        i64::try_from(env.seq).unwrap(),
                        env.id.as_str(),
                        fx.project.as_str(),
                        task.as_str(),
                        now.to_rfc3339_millis(),
                        serde_json::to_string(&env).unwrap(),
                    ],
                )?;
                Ok(())
            })
            .unwrap();
        fx.store.rebuild_projections().unwrap();
        assert_eq!(fx.state(&task), TaskState::Queued);
    } else {
        append(None, ActorKind::User, created_body);
    }
    append(
        None,
        ActorKind::Orchestrator,
        EventBody::TaskStateChanged(common::task_change(
            TaskState::Queued,
            TaskState::Preparing,
            TaskTrigger::Scheduled,
        )),
    );
    append(
        Some(&session),
        ActorKind::Orchestrator,
        EventBody::SessionCreated(SessionCreatedPayload {
            role: SessionRole::Primary,
            parent_session_id: None,
            adapter_id: AdapterId::parse(session_adapter).unwrap(),
            launch_method: LaunchMethod::New,
            external_session_id: None,
            supersedes_session_id: None,
            handoff_summary_id: None,
        }),
    );
    let mut s03 = common::session_change(
        SessionState::Starting,
        SessionState::Failed,
        SessionTrigger::LaunchFailed,
    );
    s03.outcome = Some(SessionOutcome::Failed);
    append(
        Some(&session),
        ActorKind::Orchestrator,
        EventBody::SessionStateChanged(s03),
    );
    let mut t10 = common::task_change(
        TaskState::Preparing,
        TaskState::Failed,
        TaskTrigger::PreparationFailed,
    );
    t10.failure = Some(Failure {
        code: "launch_failed".into(),
        message: None,
    });
    append(
        None,
        ActorKind::Orchestrator,
        EventBody::TaskStateChanged(t10),
    );
    (task, session)
}

/// Retries a task of [`failed_task_history`] and waits until its preparation ended.
async fn retry_history_task(fx: &Fx, prepared: &Notify, task: &TaskId) {
    assert_eq!(fx.state(task), TaskState::Failed);
    fx.svc().retry(task).await.unwrap();
    tokio::time::timeout(LONG, prepared.notified())
        .await
        .unwrap();
}

/// `task.created` names the adapter, a later session another one: `task.created` wins.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn created_adapter_wins_over_latest_session() {
    let (prepared, after_prepare) = notify_nth(1);
    let fx = Fx::with(
        "created-wins",
        Opts {
            hooks: TaskTestHooks {
                after_prepare: Some(after_prepare),
                ..TaskTestHooks::default()
            },
            ..Opts::default()
        },
    )
    .await;
    let (task, old) = failed_task_history(&fx, Created::Adapter(ADAPTER), "other-adapter").await;
    assert_eq!(fx.sessions(&task)[0].adapter_id.as_str(), "other-adapter");
    retry_history_task(&fx, &prepared, &task).await;
    let evs = fx.task_events(&task);
    assert_eq!(fx.state(&task), TaskState::Running, "{:#?}", summary(&evs));
    assert_eq!(latest_session_adapter(&fx, &task), ADAPTER);
    let launched = fx.launched.lock().unwrap().clone();
    assert_eq!(launched.len(), 1);
    assert_eq!(launched[0].supersedes.as_ref(), Some(&old));
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// A `task.created` written before it carried `adapter_id`: the latest session's adapter is used,
/// as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_created_without_adapter_uses_latest_session() {
    let (prepared, after_prepare) = notify_nth(1);
    let fx = Fx::with(
        "legacy-created",
        Opts {
            hooks: TaskTestHooks {
                after_prepare: Some(after_prepare),
                ..TaskTestHooks::default()
            },
            ..Opts::default()
        },
    )
    .await;
    let (task, old) = failed_task_history(&fx, Created::Absent, ADAPTER).await;
    let evs = fx.task_events(&task);
    let created = find(&evs, |e| e.event_type.as_str() == "task.created").unwrap();
    assert!(created.payload.get("adapter_id").is_none());
    retry_history_task(&fx, &prepared, &task).await;
    let evs = fx.task_events(&task);
    assert_eq!(fx.state(&task), TaskState::Running, "{:#?}", summary(&evs));
    assert_eq!(latest_session_adapter(&fx, &task), ADAPTER);
    let launched = fx.launched.lock().unwrap().clone();
    assert_eq!(launched.len(), 1);
    assert_eq!(launched[0].supersedes.as_ref(), Some(&old));
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// A `task.created` that does not decode (`"adapter_id": null`) fails the preparation; the
/// adapter of the latest session (a configured one) is not used instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undecodable_created_adapter_does_not_fall_back_to_session() {
    let (prepared, after_prepare) = notify_nth(1);
    let fx = Fx::with(
        "created-null",
        Opts {
            hooks: TaskTestHooks {
                after_prepare: Some(after_prepare),
                ..TaskTestHooks::default()
            },
            ..Opts::default()
        },
    )
    .await;
    let (task, _) = failed_task_history(&fx, Created::Null, ADAPTER).await;
    let evs = fx.task_events(&task);
    let created = find(&evs, |e| e.event_type.as_str() == "task.created").unwrap();
    assert!(created.payload["adapter_id"].is_null());
    assert_eq!(fx.sessions(&task)[0].adapter_id.as_str(), ADAPTER);
    retry_history_task(&fx, &prepared, &task).await;
    let evs = fx.task_events(&task);
    assert_eq!(fx.state(&task), TaskState::Failed, "{:#?}", summary(&evs));
    let t10 = evs
        .iter()
        .rev()
        .find(|e| is_task_change(e) && e.payload["to"] == "failed")
        .unwrap();
    assert_eq!(t10.payload["from"], "preparing");
    assert_eq!(t10.payload["failure"]["code"], "preparation_failed");
    assert!(fx.launched.lock().unwrap().is_empty());
    assert_eq!(fx.sessions(&task).len(), 1);
    fx.no_process_left().await;
    // No `assert_replays`: the replay writer refuses the `null` on purpose.
}

/// A preparation replaced by the next T02 while it waits before its launch stops at its abort
/// check: it launches nothing and writes nothing. The only way to replace a preparation whose
/// abort was not flipped yet is a watcher's T09 from `preparing` (a phase exit flips it), so:
/// the first session exits mid-turn and its watcher is held; pause; resume (preparation P2, held
/// before its trust check, while that session is still the latest coding session); the watcher
/// writes T09 from `preparing`; resume again (P3 replaces P2); release P2.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replaced_preparation_stops_without_launching() {
    let watcher_hold = Arc::new(Notify::new());
    let (p2_reached, p2_release, hold_p2) = gate_nth(2);
    let (p3_reached, p3_hook) = notify_nth(3);
    let ended = Count::default();
    let fx = Fx::with(
        "replaced-prep",
        Opts {
            hooks: TaskTestHooks {
                watcher_before_lock: Some(watcher_hold.clone()),
                before_trust_check: Some(hold_p2),
                before_close_sessions: Some(p3_hook),
                after_prepare: Some(ended.hook()),
                ..TaskTestHooks::default()
            },
            ..Opts::default()
        },
    )
    .await;
    fx.set_scenario("exit-mid-turn");
    let task = fx.create("anything").await;
    fx.wait_task(&task, TaskState::Running).await;
    let s1 = fx.sessions(&task)[0].id.clone();
    fx.wait_events(&task, "S12", |evs| {
        session_change(evs, &s1, "active", "disconnected").is_some()
    })
    .await;
    ended.wait(1).await;
    fx.set_scenario("scripted");
    fx.svc().pause(&task).await.unwrap();
    fx.svc().resume(&task).await.unwrap();
    tokio::time::timeout(LONG, p2_reached.notified())
        .await
        .unwrap();
    assert_eq!(fx.state(&task), TaskState::Preparing);

    watcher_hold.notify_one();
    fx.wait_events(&task, "T09 from preparing", |evs| {
        evs.iter().any(|e| {
            is_task_change(e)
                && e.payload["from"] == "preparing"
                && e.payload["to"] == "interrupted"
        })
    })
    .await;
    fx.svc().resume(&task).await.unwrap();
    tokio::time::timeout(LONG, p3_reached.notified())
        .await
        .unwrap();
    let before = fx.task_events(&task).len();
    p2_release.notify_one();
    ended.wait(3).await;

    let evs = fx.task_events(&task);
    assert_eq!(fx.state(&task), TaskState::Running, "{:#?}", summary(&evs));
    let launched = fx.launched.lock().unwrap().clone();
    assert_eq!(launched.len(), 2, "P2 launched: {launched:#?}");
    assert_eq!(launched[1].supersedes.as_ref(), Some(&s1));
    assert_eq!(fx.sessions(&task).len(), 2);
    let created_after: Vec<_> = evs[before..]
        .iter()
        .filter(|e| e.event_type.as_str() == "session.created")
        .collect();
    assert_eq!(created_after.len(), 1, "{:#?}", summary(&evs));
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

// ---- a2-1: implementation done and verify ------------------------------------------------------

/// `agentdock-test-check` (P6-1a), built once per test process.
fn check_helper() -> PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let status = Command::new(env!("CARGO"))
            .args(["build", "-q", "-p", "agentdock-integrations"])
            .args(["--bin", "agentdock-test-check"])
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

/// One check of `checks.json` running `agentdock-test-check <args>`.
fn check_def(name: &str, args: &[&str]) -> serde_json::Value {
    serde_json::json!({ "name": name, "program": check_helper(), "args": args, "timeout_secs": 120 })
}

/// A platform this test does not run on.
fn other_platform() -> CheckPlatform {
    match CheckPlatform::current() {
        CheckPlatform::Windows => CheckPlatform::Linux,
        CheckPlatform::Linux | CheckPlatform::Macos => CheckPlatform::Windows,
    }
}

/// A hook that signals `reached` on every call.
fn signal() -> (Arc<Notify>, agentdock_orchestrator::tasks::TestHookFn) {
    let reached = Arc::new(Notify::new());
    let r = reached.clone();
    let hook: agentdock_orchestrator::tasks::TestHookFn = Arc::new(move || {
        r.notify_one();
        Box::pin(async {})
    });
    (reached, hook)
}

fn verify_hook(hook: agentdock_orchestrator::tasks::TestHookFn) -> Opts {
    Opts {
        hooks: TaskTestHooks {
            verify_before_lock: Some(hook),
            ..TaskTestHooks::default()
        },
        ..Opts::default()
    }
}

impl Fx {
    /// `<app data>/checks.json` with `defs` for the project.
    fn write_checks(&self, defs: &[serde_json::Value]) {
        let file = serde_json::json!({ "version": 1, "projects": { self.project.as_str(): defs } });
        std::fs::write(self.app_data.join("checks.json"), file.to_string()).unwrap();
    }

    /// A check service over the same store and repository, outside the task service (the
    /// "user ran checks" stand-in of `stale_check_run_never_writes_for_a_newer_round`).
    fn direct_checks(&self) -> CheckService {
        let (owner, repo) = (
            self.project.clone(),
            self.src.to_string_lossy().into_owned(),
        );
        CheckService::new(
            self.store.clone(),
            self.artifacts.clone(),
            self.redactor.clone(),
            self.mgr.clone(),
            self.git.clone(),
            self.app_data.join("checks.json"),
            Arc::new(move |p: &ProjectId| (*p == owner).then(|| repo.clone())),
        )
    }

    /// Waits until the task has no check run registered (its result was decided).
    async fn wait_run_decided(&self, reached: &Notify, task: &TaskId) {
        tokio::time::timeout(LONG, reached.notified())
            .await
            .expect("run_all returned");
        self.wait_no_run(task).await;
    }

    /// Waits until the task has no check run registered; reads only (`is_check_running`).
    async fn wait_no_run(&self, task: &TaskId) {
        let deadline = Instant::now() + LONG;
        while self.svc().is_check_running(task) {
            assert!(Instant::now() < deadline, "the check run never ended");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn finished_checks(&self, task: &TaskId) -> Vec<String> {
        self.task_events(task)
            .iter()
            .filter(|e| e.event_type.as_str() == "check.finished")
            .map(|e| e.payload["state"].as_str().unwrap_or("").to_owned())
            .collect()
    }

    fn phase_decision_pending(&self, task: &TaskId) -> bool {
        let input = self.store.attention_input().unwrap();
        derive_attention(&input, true)
            .iter()
            .any(|i| &i.task_id == task && i.reason == AttentionReason::PhaseDecisionPending)
    }
}

/// §6 `happy_path_to_review`, plus the commit message rule: a dirty worktree needs the user's
/// message (none or blank → `CommitMessageRequired`, nothing written).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn happy_path_to_review() {
    let fx = Fx::new("happy-path").await;
    fx.write_checks(&[check_def("unit", &["exit", "0"])]);
    // The commit's author (the test isolates git from the user's global config).
    git_ok(&fx.src, &["config", "user.name", "t"]);
    git_ok(&fx.src, &["config", "user.email", "t@example.invalid"]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    std::fs::write(fx.worktree_of(&task).join("done.txt"), "done\n").unwrap();
    for message in [None, Some(""), Some("  \n")] {
        let refused = fx.svc().implementation_done(&task, message).await;
        assert!(
            matches!(refused, Err(TaskError::CommitMessageRequired)),
            "{refused:?}"
        );
    }
    assert_eq!(fx.state(&task), TaskState::Running);
    assert!(task_change_to(&fx.task_events(&task), "verifying").is_none());

    fx.svc()
        .implementation_done(&task, Some("Add done.txt"))
        .await
        .unwrap();
    fx.wait_task(&task, TaskState::Review).await;
    let evs = fx.task_events(&task);
    assert_eq!(
        task_changes(&evs)[2..],
        [
            tc("running", "verifying", "implementation_done", "user"),
            tc("verifying", "review", "checks_passed", "orchestrator"),
        ]
    );
    let checkpoints: Vec<&EventEnvelope> = evs
        .iter()
        .filter(|e| e.event_type.as_str() == "task.checkpoint_recorded")
        .collect();
    let phases: Vec<&str> = checkpoints
        .iter()
        .map(|e| e.payload["phase"].as_str().unwrap())
        .collect();
    assert_eq!(phases, ["preparing", "running", "verifying"]);
    let (base, commit, tested) = (checkpoints[0], checkpoints[1], checkpoints[2]);
    assert_ne!(
        commit.payload["worktree"]["head_sha"],
        base.payload["worktree"]["head_sha"]
    );
    assert_eq!(
        tested.payload["worktree"]["head_sha"],
        commit.payload["worktree"]["head_sha"]
    );
    assert_eq!(tested.payload["worktree"]["dirty"], false);
    let t13 = task_change_to(&evs, "verifying").unwrap();
    let started = find(&evs, |e| e.event_type.as_str() == "check.started").unwrap();
    let t23 = task_change_to(&evs, "review").unwrap();
    assert!(t13.seq < tested.seq && tested.seq < started.seq && started.seq < t23.seq);
    assert_eq!(fx.finished_checks(&task), ["passed"]);
    let again = fx.svc().implementation_done(&task, Some("x")).await;
    assert!(matches!(again, Err(TaskError::Transition(_))), "{again:?}");
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// §6 `only_other_platform_checks_blocks_in_verifying`; then "Run checks again" with a check
/// that runs here reaches `review`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_other_platform_checks_blocks_in_verifying() {
    let (reached, hook) = signal();
    let fx = Fx::with("other-platform", verify_hook(hook)).await;
    let mut def = check_def("unit", &["exit", "0"]);
    def["platforms"] = serde_json::to_value([other_platform()]).unwrap();
    fx.write_checks(&[def]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    fx.svc().implementation_done(&task, None).await.unwrap();
    fx.wait_run_decided(&reached, &task).await;
    assert_eq!(fx.state(&task), TaskState::Verifying);
    let evs = fx.task_events(&task);
    assert!(!evs
        .iter()
        .any(|e| e.event_type.as_str().starts_with("check.")));
    assert!(task_change_to(&evs, "review").is_none());
    assert!(fx.phase_decision_pending(&task));

    fx.write_checks(&[check_def("unit", &["exit", "0"])]);
    fx.svc().rerun_checks(&task).await.unwrap();
    fx.wait_task(&task, TaskState::Review).await;
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// §6 `errored_check_waits_for_user`: a missing program → `errored`, the task stays `verifying`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn errored_check_waits_for_user() {
    let (reached, hook) = signal();
    let fx = Fx::with("errored-check", verify_hook(hook)).await;
    let mut def = check_def("unit", &[]);
    def["program"] = serde_json::json!(fx.app_data.join("no such program.exe"));
    fx.write_checks(&[def]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    fx.svc().implementation_done(&task, None).await.unwrap();
    fx.wait_run_decided(&reached, &task).await;
    assert_eq!(fx.finished_checks(&task), ["errored"]);
    assert_eq!(fx.state(&task), TaskState::Verifying);
    assert!(fx.phase_decision_pending(&task));
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// One run per task (a second is refused with `ChecksRunning`), and a pause or a cancel stops the
/// run's check (`cancelled`, not the 30 s sleep's `passed`) and writes no T23.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn phase_exit_cancels_running_checks() {
    let fx = Fx::new("exit-cancels-checks").await;
    fx.write_checks(&[check_def("slow", &["sleep", "30"])]);
    for pause in [true, false] {
        let (task, _) = fx.running_idle("SAY: ok").await;
        fx.svc().implementation_done(&task, None).await.unwrap();
        fx.wait_events(&task, "check.started", |evs| {
            evs.iter().any(|e| e.event_type.as_str() == "check.started")
        })
        .await;
        let second = fx.svc().rerun_checks(&task).await;
        assert!(
            matches!(second, Err(TaskError::ChecksRunning)),
            "{second:?}"
        );
        if pause {
            fx.svc().pause(&task).await.unwrap();
        } else {
            fx.svc().cancel(&task).await.unwrap();
        }
        fx.wait_events(&task, "check.finished", |evs| {
            evs.iter()
                .any(|e| e.event_type.as_str() == "check.finished")
        })
        .await;
        assert_eq!(fx.finished_checks(&task), ["cancelled"]);
        let want = if pause {
            TaskState::Interrupted
        } else {
            TaskState::Cancelled
        };
        assert_eq!(fx.state(&task), want);
        assert!(task_change_to(&fx.task_events(&task), "review").is_none());
        if pause {
            fx.svc().cancel(&task).await.unwrap();
        }
    }
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// Review-patterns 10: a run whose checks passed but which a pause and resume overtook never
/// writes T23 for the newer `verifying` round, even when that round's own checks passed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_check_run_never_writes_for_a_newer_round() {
    let (reached, release, hook) = gate_first();
    let fx = Fx::with("stale-check-run", verify_hook(hook)).await;
    fx.write_checks(&[check_def("unit", &["exit", "0"])]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    fx.svc().implementation_done(&task, None).await.unwrap();
    tokio::time::timeout(LONG, reached.notified())
        .await
        .expect("the first run's checks ended");
    assert_eq!(fx.finished_checks(&task), ["passed"]);
    fx.svc().pause(&task).await.unwrap();
    fx.svc().resume(&task).await.unwrap();
    fx.wait_task(&task, TaskState::Verifying).await;
    let token = tokio_util::sync::CancellationToken::new();
    let newer = fx
        .direct_checks()
        .run_all(&task, false, token)
        .await
        .unwrap();
    assert_eq!(newer.len(), 1);
    release.notify_one();
    fx.wait_no_run(&task).await;
    assert_eq!(fx.state(&task), TaskState::Verifying);
    assert!(task_change_to(&fx.task_events(&task), "review").is_none());
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

// ---- a2-1 review #191 round 1 -----------------------------------------------------------------

/// A check whose program does not exist: `errored`.
fn missing_program(fx: &Fx, name: &str) -> serde_json::Value {
    let mut def = check_def(name, &[]);
    def["program"] = serde_json::json!(fx.app_data.join("no such program.exe"));
    def
}

/// Review #191 B1: after an `errored` run, fixing `checks.json` and running again with every
/// check passing reaches `review` (the latest run of each check name counts).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn errored_then_rerun_passes_reaches_review() {
    let (reached, hook) = signal();
    let fx = Fx::with("errored-rerun", verify_hook(hook)).await;
    fx.write_checks(&[missing_program(&fx, "unit")]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    fx.svc().implementation_done(&task, None).await.unwrap();
    fx.wait_run_decided(&reached, &task).await;
    assert_eq!(fx.finished_checks(&task), ["errored"]);
    assert_eq!(fx.state(&task), TaskState::Verifying);

    fx.write_checks(&[check_def("unit", &["exit", "0"])]);
    fx.svc().rerun_checks(&task).await.unwrap();
    fx.wait_task(&task, TaskState::Review).await;
    assert_eq!(fx.finished_checks(&task), ["errored", "passed"]);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// Review #191 B2: a cancelled run, then a run where everything passes, reaches `review`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_then_rerun_reaches_review() {
    let fx = Fx::new("cancel-rerun").await;
    fx.write_checks(&[check_def("unit", &["sleep", "30"])]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    fx.svc().implementation_done(&task, None).await.unwrap();
    fx.wait_events(&task, "check.started", |evs| {
        evs.iter().any(|e| e.event_type.as_str() == "check.started")
    })
    .await;
    assert!(fx.svc().cancel_checks(&task));
    fx.wait_no_run(&task).await;
    assert_eq!(fx.finished_checks(&task), ["cancelled"]);
    assert_eq!(fx.state(&task), TaskState::Verifying);

    fx.write_checks(&[check_def("unit", &["exit", "0"])]);
    fx.svc().rerun_checks(&task).await.unwrap();
    fx.wait_task(&task, TaskState::Review).await;
    assert_eq!(fx.finished_checks(&task), ["cancelled", "passed"]);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// The latest run of a name decides: `a` passed, then errored (and `b`, errored before, passed)
/// stays `verifying`; fixing `a` then reaches `review`. (A `failed` check sends the task back
/// since a2-2: `failing_check_sends_back_then_passes`.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn latest_errored_stays_verifying() {
    let (reached, hook) = signal();
    let fx = Fx::with("latest-failed", verify_hook(hook)).await;
    fx.write_checks(&[check_def("a", &["exit", "0"]), missing_program(&fx, "b")]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    fx.svc().implementation_done(&task, None).await.unwrap();
    fx.wait_run_decided(&reached, &task).await;
    assert_eq!(fx.finished_checks(&task), ["passed", "errored"]);
    assert_eq!(fx.state(&task), TaskState::Verifying);

    fx.write_checks(&[missing_program(&fx, "a"), check_def("b", &["exit", "0"])]);
    fx.svc().rerun_checks(&task).await.unwrap();
    fx.wait_run_decided(&reached, &task).await;
    assert_eq!(
        fx.finished_checks(&task),
        ["passed", "errored", "errored", "passed"]
    );
    assert_eq!(fx.state(&task), TaskState::Verifying);
    assert!(task_change_to(&fx.task_events(&task), "review").is_none());

    fx.write_checks(&[
        check_def("a", &["exit", "0"]),
        check_def("b", &["exit", "0"]),
    ]);
    fx.svc().rerun_checks(&task).await.unwrap();
    fx.wait_task(&task, TaskState::Review).await;
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// An invalid `checks.json` is refused synchronously, before anything is committed or written
/// (`implementation_done`), and by `rerun_checks`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn invalid_checks_config_is_refused_synchronously() {
    let (reached, hook) = signal();
    let fx = Fx::with("invalid-config", verify_hook(hook)).await;
    std::fs::write(fx.app_data.join("checks.json"), "{ not json").unwrap();
    let (task, _) = fx.running_idle("SAY: ok").await;
    std::fs::write(fx.worktree_of(&task).join("done.txt"), "done\n").unwrap();
    let refused = fx.svc().implementation_done(&task, Some("msg")).await;
    assert!(
        matches!(
            refused,
            Err(TaskError::Checks(
                agentdock_orchestrator::checks::CheckServiceError::Config(_)
            ))
        ),
        "{refused:?}"
    );
    assert_eq!(fx.state(&task), TaskState::Running);
    let evs = fx.task_events(&task);
    assert!(task_change_to(&evs, "verifying").is_none());
    assert!(!evs
        .iter()
        .any(|e| e.event_type.as_str().starts_with("check.")));

    fx.write_checks(&[missing_program(&fx, "unit")]);
    std::fs::remove_file(fx.worktree_of(&task).join("done.txt")).unwrap();
    fx.svc().implementation_done(&task, None).await.unwrap();
    fx.wait_run_decided(&reached, &task).await;
    std::fs::write(fx.app_data.join("checks.json"), "[]").unwrap();
    let refused = fx.svc().rerun_checks(&task).await;
    assert!(matches!(refused, Err(TaskError::Checks(_))), "{refused:?}");
    assert_eq!(fx.finished_checks(&task), ["errored"]);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// A sensitive file is refused with the relative paths only; nothing is committed or written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sensitive_file_is_refused() {
    use agentdock_integrations::git::write::WriteError;
    use agentdock_orchestrator::PublishError;
    let fx = Fx::new("sensitive").await;
    fx.write_checks(&[check_def("unit", &["exit", "0"])]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    std::fs::write(fx.worktree_of(&task).join(".env"), "TOKEN=x\n").unwrap();
    let refused = fx.svc().implementation_done(&task, Some("msg")).await;
    match refused {
        Err(TaskError::Publish(PublishError::Write(WriteError::SensitiveFiles(files)))) => {
            assert_eq!(files, [".env"]);
        }
        other => panic!("expected SensitiveFiles, got {other:?}"),
    }
    assert_eq!(fx.state(&task), TaskState::Running);
    assert!(task_change_to(&fx.task_events(&task), "verifying").is_none());
    assert!(!fx.svc().is_check_running(&task));
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
}

/// HEAD on another branch than the task's: `WorktreeNotReady`, nothing written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn head_off_the_task_branch_is_refused() {
    use agentdock_orchestrator::PublishError;
    let fx = Fx::new("off-branch").await;
    fx.write_checks(&[check_def("unit", &["exit", "0"])]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    git_ok(
        &fx.worktree_of(&task),
        &["checkout", "-q", "-b", "elsewhere"],
    );
    let refused = fx.svc().implementation_done(&task, None).await;
    assert!(
        matches!(
            refused,
            Err(TaskError::Publish(PublishError::WorktreeNotReady))
        ),
        "{refused:?}"
    );
    assert_eq!(fx.state(&task), TaskState::Running);
    assert!(task_change_to(&fx.task_events(&task), "verifying").is_none());
    git_ok(&fx.worktree_of(&task), &["checkout", "-q", "-"]);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
}

/// A session that is not idle (a turn in progress) refuses `implementation_done`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_not_idle_is_refused() {
    let fx = Fx::new("not-idle").await;
    fx.write_checks(&[check_def("unit", &["exit", "0"])]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    fx.svc().prompt(&task, "TICKS: 600 100").await.unwrap();
    fx.wait_session(&task, SessionState::Active).await;
    let refused = fx.svc().implementation_done(&task, None).await;
    assert!(
        matches!(
            refused,
            Err(TaskError::Session(
                agentdock_orchestrator::OrchestratorError::NotIdle(SessionState::Active)
            ))
        ),
        "{refused:?}"
    );
    assert_eq!(fx.state(&task), TaskState::Running);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
}

/// A prompt sent while `implementation_done` holds the task lock (before T13) waits for it, then
/// is refused because the task is `verifying`: nothing is submitted to the session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prompt_during_t13_waits_then_is_refused() {
    let (reached, release, hook) = gate_first();
    let fx = Fx::with(
        "prompt-vs-t13",
        Opts {
            hooks: TaskTestHooks {
                done_before_t13: Some(hook),
                ..TaskTestHooks::default()
            },
            ..Opts::default()
        },
    )
    .await;
    fx.write_checks(&[check_def("unit", &["exit", "0"])]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    let prompts_before = prompts(&fx.task_events(&task)).len();
    let done = {
        let (svc, task) = (fx.svc().clone(), task.clone());
        tokio::spawn(async move { svc.implementation_done(&task, None).await })
    };
    tokio::time::timeout(LONG, reached.notified())
        .await
        .expect("implementation_done reached T13");
    let late = {
        let (svc, task) = (fx.svc().clone(), task.clone());
        tokio::spawn(async move { svc.prompt(&task, "SAY: late").await })
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!late.is_finished(), "the prompt did not wait for the lock");
    release.notify_one();
    done.await.unwrap().unwrap();
    let late = late.await.unwrap();
    assert!(matches!(late, Err(TaskError::Transition(_))), "{late:?}");
    assert_eq!(prompts(&fx.task_events(&task)).len(), prompts_before);
    fx.wait_task(&task, TaskState::Review).await;
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// Review #191: the worktree is changed while `verifying`; a run on it is refused (what is tested
/// must be a commit), and after the change is removed the run reaches `review`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn changed_worktree_stays_verifying() {
    let (reached, hook) = signal();
    let fx = Fx::with("changed-worktree", verify_hook(hook)).await;
    fx.write_checks(&[missing_program(&fx, "unit")]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    fx.svc().implementation_done(&task, None).await.unwrap();
    fx.wait_run_decided(&reached, &task).await;
    assert_eq!(fx.state(&task), TaskState::Verifying);

    std::fs::write(fx.worktree_of(&task).join("late.txt"), "late\n").unwrap();
    fx.write_checks(&[check_def("unit", &["exit", "0"])]);
    let refused = fx.svc().rerun_checks(&task).await;
    assert!(
        matches!(refused, Err(TaskError::WorktreeChangedAfterChecks)),
        "{refused:?}"
    );
    assert_eq!(fx.finished_checks(&task), ["errored"]);
    assert_eq!(fx.state(&task), TaskState::Verifying);
    assert!(task_change_to(&fx.task_events(&task), "review").is_none());

    std::fs::remove_file(fx.worktree_of(&task).join("late.txt")).unwrap();
    fx.svc().rerun_checks(&task).await.unwrap();
    fx.wait_task(&task, TaskState::Review).await;
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

// ---- P8-6a: stop_turn -------------------------------------------------------------------------

impl Fx {
    /// A `running` task whose session is `active` in a long cancellable turn (mock `TICKS`).
    async fn running_turn(&self) -> (TaskId, SessionId) {
        let (task, session) = self.running_idle("SAY: ready").await;
        self.svc().prompt(&task, "TICKS: 600 100").await.unwrap();
        self.wait_session(&task, SessionState::Active).await;
        (task, session)
    }
}

fn is_no_live_turn(r: &Result<(), TaskError>) -> bool {
    matches!(r, Err(TaskError::NoLiveTurn))
}

/// The turn ends `cancelled`, the task and the session stay, and the next prompt is accepted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_turn_cancels_turn_only() {
    let fx = Fx::new("stop-turn").await;
    let (task, session) = fx.running_turn().await;
    let task_events_before = task_changes(&fx.task_events(&task));
    fx.svc().stop_turn(&task).await.unwrap();
    fx.wait_session(&task, SessionState::Idle).await;
    let evs = fx.task_events(&task);
    let s09 = evs
        .iter()
        .rfind(|e| {
            is_session_change(e)
                && e.session_id.as_ref() == Some(&session)
                && e.payload["from"] == "active"
                && e.payload["to"] == "idle"
        })
        .expect("S09 of the cancelled turn");
    assert_eq!(s09.payload["stop_reason"], "cancelled");
    assert_eq!(fx.state(&task), TaskState::Running);
    assert_eq!(task_changes(&evs), task_events_before);
    assert!(!is_task_change_after(&evs, s09.seq), "{:#?}", summary(&evs));
    assert_eq!(fx.sessions(&task).len(), 1);
    assert_eq!(fx.sessions(&task)[0].state, SessionState::Idle);
    assert!(!evs.iter().any(|e| is_session_change(e)
        && (e.payload["to"] == "closed" || e.payload["to"] == "disconnected")));
    fx.svc().prompt(&task, "SAY: again").await.unwrap();
    fx.wait_events(&task, "the prompt after the stop", |evs| {
        prompts(evs).len() == 3
            && evs
                .iter()
                .filter(|e| is_session_change(e) && e.payload["to"] == "idle")
                .count()
                >= 3
    })
    .await;
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

fn is_task_change_after(evs: &[EventEnvelope], seq: u64) -> bool {
    evs.iter().any(|e| is_task_change(e) && e.seq > seq)
}

/// Idle session, then after a stop that already ended its turn: `no_live_turn`, nothing written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_turn_without_turn_refused() {
    let fx = Fx::new("stop-no-turn").await;
    let (task, _) = fx.running_idle("SAY: ready").await;
    let before = fx.task_events(&task).len();
    let r = fx.svc().stop_turn(&task).await;
    assert!(is_no_live_turn(&r), "{r:?}");
    assert_eq!(fx.task_events(&task).len(), before);
    assert_eq!(fx.state(&task), TaskState::Running);

    fx.svc().prompt(&task, "TICKS: 600 100").await.unwrap();
    fx.wait_session(&task, SessionState::Active).await;
    fx.svc().stop_turn(&task).await.unwrap();
    fx.wait_session(&task, SessionState::Idle).await;
    let r = fx.svc().stop_turn(&task).await;
    assert!(
        is_no_live_turn(&r),
        "a second stop after the turn ended: {r:?}"
    );
    let unknown = TaskId::generate();
    assert!(matches!(
        fx.svc().stop_turn(&unknown).await,
        Err(TaskError::NotFound)
    ));
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// Stop while `awaiting_approval`: the approval is cancelled by the user (P4-3 §5A row C2), the
/// task returns to `running` (T17), the session ends the turn (S15) and stays open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_turn_while_awaiting_approval_returns_to_running() {
    let fx = Fx::new("stop-approval").await;
    let (task, session) = fx.pending_edit("").await;
    fx.svc().stop_turn(&task).await.unwrap();
    fx.wait_task(&task, TaskState::Running).await;
    fx.wait_events(&task, "S15", |evs| {
        session_change(evs, &session, "awaiting_permission", "idle").is_some()
    })
    .await;
    let evs = fx.task_events(&task);
    let resolved = find(&evs, |e| e.event_type.as_str() == "approval.resolved").unwrap();
    assert_eq!(resolved.payload["state"], "cancelled");
    assert_eq!(resolved.actor.kind.as_str(), "user");
    let t17 = find(&evs, |e| {
        is_task_change(e)
            && e.payload["from"] == "awaiting_approval"
            && e.payload["to"] == "running"
    })
    .expect("T17");
    assert_eq!(t17.actor.kind.as_str(), "user");
    let s15 = session_change(&evs, &session, "awaiting_permission", "idle").unwrap();
    assert_eq!(s15.payload["stop_reason"], "cancelled");
    assert!(resolved.seq < s15.seq);
    assert!(!evs.iter().any(|e| is_task_change(e)
        && (e.payload["to"] == "interrupted" || e.payload["to"] == "cancelled")));
    assert!(!evs
        .iter()
        .any(|e| is_session_change(e) && e.payload["to"] == "closed"));
    assert_eq!(
        std::fs::read_to_string(fx.worktree_of(&task).join("readme.txt"))
            .unwrap()
            .trim_end(),
        "source"
    );
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// A stop that arrives while a pause holds the task lock waits for it (no deadlock, no cancel
/// sent behind the pause's back), then finds a task that is no longer running.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_turn_waits_for_pause_holding_the_lock() {
    let (reached, release, hold) = gate_first();
    let fx = Fx::with(
        "stop-vs-pause-held",
        Opts {
            hooks: TaskTestHooks {
                phase_exit_after_plan: Some(hold),
                ..TaskTestHooks::default()
            },
            ..Opts::default()
        },
    )
    .await;
    let (task, _) = fx.running_turn().await;
    let (svc, id) = (fx.svc().clone(), task.clone());
    let pause = tokio::spawn(async move { svc.pause(&id).await });
    tokio::time::timeout(LONG, reached.notified())
        .await
        .unwrap();
    let (svc, id) = (fx.svc().clone(), task.clone());
    let mut stop = tokio::spawn(async move { svc.stop_turn(&id).await });
    assert!(
        tokio::time::timeout(Duration::from_millis(500), &mut stop)
            .await
            .is_err(),
        "stop_turn did not wait for the task lock"
    );
    release.notify_one();
    let stopped = tokio::time::timeout(LONG, stop).await.unwrap().unwrap();
    assert!(is_no_live_turn(&stopped), "{stopped:?}");
    tokio::time::timeout(LONG, pause)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(fx.state(&task), TaskState::Interrupted);
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// Stop, pause, cancel and prompt at once, repeated: nothing deadlocks, and every result is one
/// of the allowed outcomes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_turn_concurrent_with_pause_cancel_and_prompt() {
    let fx = Fx::new("stop-concurrent").await;
    for _ in 0..3 {
        let (task, _) = fx.running_turn().await;
        let (a, b, c, d) = (
            fx.svc().clone(),
            fx.svc().clone(),
            fx.svc().clone(),
            fx.svc().clone(),
        );
        let (ta, tb, tc2, td) = (task.clone(), task.clone(), task.clone(), task.clone());
        let all = async {
            tokio::join!(
                tokio::spawn(async move { a.stop_turn(&ta).await }),
                tokio::spawn(async move { b.stop_turn(&tb).await }),
                tokio::spawn(async move { c.pause(&tc2).await }),
                tokio::spawn(async move { d.prompt(&td, "SAY: x").await }),
            )
        };
        let (s1, s2, p, _prompt) = tokio::time::timeout(LONG, all).await.expect("deadlock");
        for s in [s1.unwrap(), s2.unwrap()] {
            assert!(s.is_ok() || is_no_live_turn(&s), "{s:?}");
        }
        p.unwrap().unwrap();
        assert_eq!(fx.state(&task), TaskState::Interrupted);
        tokio::time::timeout(LONG, fx.svc().cancel(&task))
            .await
            .expect("deadlock")
            .unwrap();
    }
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

// ---- a2-1 follow-up: a stuck `verifying` needs a visible reason and a way out -----------------

/// A check that writes `file` into its cwd (the task worktree): untracked output that is not
/// ignored. `echo` goes through the platform shell, as a user's check would.
fn writes_file(name: &str, file: &str) -> serde_json::Value {
    let (shell, flag) = if cfg!(windows) {
        (
            std::env::var("ComSpec").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".into()),
            "/C",
        )
    } else {
        ("/bin/sh".to_owned(), "-c")
    };
    check_def(name, &["exec", &shell, flag, &format!("echo x>{file}")])
}

/// What `MovingHead` does to the worktree right after the checks of a run ended.
enum Act {
    /// Commit `moved.txt` (HEAD moves, the worktree stays clean).
    Commit,
    /// Write this many untracked files `many-<n>.txt`.
    Untracked(usize),
    /// Detach HEAD (what `git checkout --detach` does).
    Detach,
}

/// The `verify_before_lock` hook of a test that changes the worktree while `verifying`: signals
/// `reached` on every call and, once armed, does its `Act` in the worktree (what a check or the
/// user would do).
struct MovingHead {
    reached: Arc<Notify>,
    next: Arc<Mutex<Option<(PathBuf, Act)>>>,
}

impl MovingHead {
    fn new() -> Self {
        Self {
            reached: Arc::new(Notify::new()),
            next: Arc::new(Mutex::new(None)),
        }
    }

    fn hook(&self) -> agentdock_orchestrator::tasks::TestHookFn {
        let (reached, next) = (self.reached.clone(), self.next.clone());
        Arc::new(move || {
            let (reached, next) = (reached.clone(), next.clone());
            Box::pin(async move {
                let todo = next.lock().unwrap().take();
                if let Some((dir, act)) = todo {
                    match act {
                        Act::Commit => {
                            std::fs::write(dir.join("moved.txt"), "moved\n").unwrap();
                            git_ok(&dir, &["add", "moved.txt"]);
                            git_ok(&dir, &["commit", "-q", "-m", "moved"]);
                        }
                        Act::Untracked(n) => {
                            for i in 0..n {
                                std::fs::write(dir.join(format!("many-{i:02}.txt")), "x\n")
                                    .unwrap();
                            }
                        }
                        Act::Detach => git_ok(&dir, &["checkout", "-q", "--detach"]),
                    }
                }
                reached.notify_one();
            })
        })
    }

    /// The next decided run does `act` in `worktree` first.
    fn arm_with(&self, worktree: PathBuf, act: Act) {
        *self.next.lock().unwrap() = Some((worktree, act));
    }

    /// The next decided run commits first.
    fn arm(&self, worktree: PathBuf) {
        self.arm_with(worktree, Act::Commit);
    }
}

/// A check that writes an untracked file leaves the task in `verifying` with a visible reason
/// (code, files); a refused rerun while the file is there refreshes it; after the file is gone a
/// rerun reaches `review` and the reason is cleared.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn check_output_file_holds_t23_with_a_visible_reason() {
    let (reached, hook) = signal();
    let fx = Fx::with("hold-untracked", verify_hook(hook)).await;
    fx.write_checks(&[writes_file("unit", "gen.txt")]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    assert!(fx.svc().verify_hold(&task).await.unwrap().is_none());
    fx.svc().implementation_done(&task, None).await.unwrap();
    fx.wait_run_decided(&reached, &task).await;
    assert_eq!(fx.finished_checks(&task), ["passed"]);
    assert_eq!(fx.state(&task), TaskState::Verifying);
    assert!(task_change_to(&fx.task_events(&task), "review").is_none());
    let hold = fx
        .svc()
        .verify_hold(&task)
        .await
        .unwrap()
        .expect("a reason is visible");
    assert_eq!(hold.code, "worktree_changed_after_checks");
    assert!(hold.dirty && !hold.head_changed, "{hold:?}");
    assert_eq!(hold.files, ["gen.txt"]);
    assert!(!hold.files_capped);

    // Still dirty: refused before any run starts, and the reason stays.
    let refused = fx.svc().rerun_checks(&task).await;
    assert!(
        matches!(refused, Err(TaskError::WorktreeChangedAfterChecks)),
        "{refused:?}"
    );
    assert!(!fx.svc().is_check_running(&task));
    assert_eq!(fx.finished_checks(&task), ["passed"]);
    assert_eq!(
        fx.svc().verify_hold(&task).await.unwrap().unwrap().files,
        ["gen.txt"]
    );

    // The user removes the file (and the check no longer writes it): the rerun reaches review.
    std::fs::remove_file(fx.worktree_of(&task).join("gen.txt")).unwrap();
    fx.write_checks(&[check_def("unit", &["exit", "0"])]);
    fx.svc().rerun_checks(&task).await.unwrap();
    fx.wait_run_decided(&reached, &task).await;
    assert_eq!(fx.state(&task), TaskState::Review);
    assert!(fx.svc().verify_hold(&task).await.unwrap().is_none());
    assert_eq!(fx.finished_checks(&task), ["passed", "passed"]);
    // HEAD never moved: the rerun did not record another tested commit.
    assert_eq!(checkpoints(&fx.task_events(&task), "verifying").len(), 1);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// HEAD moves while `verifying` (the worktree stays clean): no T23 although every check passed,
/// the reason says HEAD changed and lists the committed file, and "Run checks again" takes the
/// current HEAD as the tested commit and reaches `review`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn moved_head_holds_t23_and_rerun_tests_the_new_head() {
    let moving = MovingHead::new();
    let fx = Fx::with("hold-head", verify_hook(moving.hook())).await;
    fx.write_checks(&[check_def("unit", &["exit", "0"])]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    moving.arm(fx.worktree_of(&task));
    fx.svc().implementation_done(&task, None).await.unwrap();
    fx.wait_run_decided(&moving.reached, &task).await;
    assert_eq!(fx.finished_checks(&task), ["passed"]);
    assert_eq!(fx.state(&task), TaskState::Verifying);
    assert!(task_change_to(&fx.task_events(&task), "review").is_none());
    let hold = fx
        .svc()
        .verify_hold(&task)
        .await
        .unwrap()
        .expect("a reason");
    assert!(
        hold.head_changed && !hold.dirty && !hold.branch_changed,
        "{hold:?}"
    );
    assert_eq!(hold.files, ["moved.txt"]);
    let first = checkpoints(&fx.task_events(&task), "verifying");
    assert_eq!(hold.tested_head.as_deref(), Some(&first[0][..7]));
    assert_ne!(hold.head, hold.tested_head);
    assert!(hold.head.as_deref().is_some_and(|h| h.len() == 7));
    let tested = checkpoints(&fx.task_events(&task), "verifying");
    assert_eq!(tested.len(), 1);

    fx.svc().rerun_checks(&task).await.unwrap();
    fx.wait_run_decided(&moving.reached, &task).await;
    assert_eq!(fx.state(&task), TaskState::Review);
    assert!(fx.svc().verify_hold(&task).await.unwrap().is_none());
    let tested = checkpoints(&fx.task_events(&task), "verifying");
    assert_eq!(tested.len(), 2, "the rerun recorded the current HEAD");
    assert_ne!(tested[0], tested[1]);
    let evs = fx.task_events(&task);
    let cps: Vec<_> = evs
        .iter()
        .filter(|e| {
            e.event_type.as_str() == "task.checkpoint_recorded" && e.payload["phase"] == "verifying"
        })
        .collect();
    assert_eq!(cps[0].actor.kind.as_str(), "orchestrator");
    assert_eq!(cps[1].actor.kind.as_str(), "user");
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// The same after Pause then Resume (a new `verifying` round, the old checkpoint still names the
/// old HEAD): the rerun is the way out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn moved_head_then_pause_resume_rerun_reaches_review() {
    let moving = MovingHead::new();
    let fx = Fx::with("hold-head-resume", verify_hook(moving.hook())).await;
    fx.write_checks(&[check_def("unit", &["exit", "0"])]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    moving.arm(fx.worktree_of(&task));
    fx.svc().implementation_done(&task, None).await.unwrap();
    fx.wait_run_decided(&moving.reached, &task).await;
    assert_eq!(fx.state(&task), TaskState::Verifying);
    assert!(fx.svc().verify_hold(&task).await.unwrap().is_some());

    fx.svc().pause(&task).await.unwrap();
    fx.wait_task(&task, TaskState::Interrupted).await;
    fx.svc().resume(&task).await.unwrap();
    fx.wait_task(&task, TaskState::Verifying).await;
    // A hold of the earlier round is not shown for the new one.
    assert!(fx.svc().verify_hold(&task).await.unwrap().is_none());

    fx.svc().rerun_checks(&task).await.unwrap();
    fx.wait_run_decided(&moving.reached, &task).await;
    assert_eq!(fx.state(&task), TaskState::Review);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// `head_sha` of every `verifying` checkpoint of the task, oldest first.
fn checkpoints(evs: &[EventEnvelope], phase: &str) -> Vec<String> {
    evs.iter()
        .filter(|e| e.event_type.as_str() == "task.checkpoint_recorded")
        .filter(|e| e.payload["phase"] == phase)
        .map(|e| {
            e.payload["worktree"]["head_sha"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

/// More than 20 untracked files: the reason lists 20 and says there are more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hold_lists_at_most_twenty_files_and_says_capped() {
    for (n, capped) in [(20usize, false), (21, true)] {
        let moving = MovingHead::new();
        let fx = Fx::with(&format!("hold-files-{n}"), verify_hook(moving.hook())).await;
        fx.write_checks(&[check_def("unit", &["exit", "0"])]);
        let (task, _) = fx.running_idle("SAY: ok").await;
        moving.arm_with(fx.worktree_of(&task), Act::Untracked(n));
        fx.svc().implementation_done(&task, None).await.unwrap();
        fx.wait_run_decided(&moving.reached, &task).await;
        let hold = fx
            .svc()
            .verify_hold(&task)
            .await
            .unwrap()
            .expect("a reason");
        assert_eq!(hold.files.len(), 20, "{n} files");
        assert_eq!(hold.files_capped, capped, "{n} files");
        fx.svc().cancel(&task).await.unwrap();
        fx.no_process_left().await;
    }
}

/// A rerun while the earlier run still runs is `ChecksRunning` (not a worktree error), and the
/// run's own output cannot trigger the dirty refusal first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rerun_while_checks_run_is_checks_running() {
    let fx = Fx::new("rerun-busy").await;
    fx.write_checks(&[check_def("unit", &["sleep", "600"])]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    fx.svc().implementation_done(&task, None).await.unwrap();
    fx.wait_events(&task, "check.started", |evs| {
        evs.iter().any(|e| e.event_type.as_str() == "check.started")
    })
    .await;
    std::fs::write(fx.worktree_of(&task).join("busy.txt"), "x\n").unwrap();
    let busy = fx.svc().rerun_checks(&task).await;
    assert!(matches!(busy, Err(TaskError::ChecksRunning)), "{busy:?}");
    assert!(fx.svc().verify_hold(&task).await.unwrap().is_none());
    assert!(fx.svc().cancel_checks(&task));
    fx.wait_no_run(&task).await;
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
}

/// HEAD leaves the task branch (detached) while `verifying`: no T23, the reason says the branch
/// changed, the rerun is refused as `WorktreeNotReady`; after switching back the rerun reaches
/// `review`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn detached_head_holds_t23_and_switching_back_recovers() {
    let moving = MovingHead::new();
    let fx = Fx::with("hold-detached", verify_hook(moving.hook())).await;
    fx.write_checks(&[check_def("unit", &["exit", "0"])]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    let worktree = fx.worktree_of(&task);
    let branch = fx
        .store
        .task(&task)
        .unwrap()
        .unwrap()
        .branch
        .expect("branch");
    moving.arm_with(worktree.clone(), Act::Detach);
    fx.svc().implementation_done(&task, None).await.unwrap();
    fx.wait_run_decided(&moving.reached, &task).await;
    assert_eq!(fx.finished_checks(&task), ["passed"]);
    assert_eq!(fx.state(&task), TaskState::Verifying);
    assert!(task_change_to(&fx.task_events(&task), "review").is_none());
    let hold = fx
        .svc()
        .verify_hold(&task)
        .await
        .unwrap()
        .expect("a reason");
    assert!(hold.branch_changed, "{hold:?}");
    assert!(hold.files.is_empty());

    let refused = fx.svc().rerun_checks(&task).await;
    assert!(
        matches!(
            refused,
            Err(TaskError::Publish(
                agentdock_orchestrator::PublishError::WorktreeNotReady
            ))
        ),
        "{refused:?}"
    );
    assert!(
        fx.svc()
            .verify_hold(&task)
            .await
            .unwrap()
            .unwrap()
            .branch_changed
    );

    git_ok(&worktree, &["checkout", "-q", &branch]);
    fx.svc().rerun_checks(&task).await.unwrap();
    fx.wait_run_decided(&moving.reached, &task).await;
    assert_eq!(fx.state(&task), TaskState::Review);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

// ---- P8-3c: accept without a PR (T29) ---------------------------------------------------------

type ActSlot = Arc<Mutex<Option<Box<dyn Fn() + Send + Sync>>>>;

/// A `phase_exit_after_plan` hook that runs the closure in `slot` (if any): it runs after
/// `accept_without_pr`'s own comparison and before H0 step 3.
fn act_after_plan() -> (ActSlot, TaskTestHooks) {
    let slot: ActSlot = Arc::new(Mutex::new(None));
    let s = slot.clone();
    let hook: agentdock_orchestrator::tasks::TestHookFn = Arc::new(move || {
        if let Some(act) = s.lock().unwrap().as_ref() {
            act();
        }
        Box::pin(async {})
    });
    (
        slot,
        TaskTestHooks {
            phase_exit_after_plan: Some(hook),
            ..TaskTestHooks::default()
        },
    )
}

impl Fx {
    fn acceptance(&self) -> Arc<agentdock_orchestrator::AcceptanceService> {
        Arc::new(agentdock_orchestrator::AcceptanceService::new(
            self.store.clone(),
            self.redactor.clone(),
            self.app_data.join("checks.json"),
        ))
    }

    /// A task in `review` (T23) whose checklist is `lines` (one item per line, `ac_1`, `ac_2`, …).
    async fn review_task(&self, lines: Option<&str>) -> TaskId {
        self.write_checks(&[check_def("unit", &["exit", "0"])]);
        let (task, _) = self.running_idle("SAY: ok").await;
        if let Some(lines) = lines {
            self.acceptance()
                .define(
                    &task,
                    agentdock_orchestrator::ChecklistInput::Lines(lines.into()),
                )
                .unwrap();
        }
        self.svc().implementation_done(&task, None).await.unwrap();
        self.wait_task(&task, TaskState::Review).await;
        task
    }

    fn event_count(&self) -> usize {
        all_events(&self.store).len()
    }
}

fn unverified_ids(r: Result<(), TaskError>) -> Vec<String> {
    match r {
        Err(TaskError::UnverifiedItems { ids }) => ids,
        other => panic!("expected UnverifiedItems, got {other:?}"),
    }
}

fn ids(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

/// §6 `accept_without_pr_completes_task` + `session_outcome_follows_task_end` (T29 side).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accept_without_pr_completes_task() {
    let fx = Fx::new("accept-plain").await;
    let task = fx.review_task(None).await;
    let session = fx.sessions(&task)[0].id.clone();
    fx.svc().accept_without_pr(&task, &[]).await.unwrap();
    assert_eq!(fx.state(&task), TaskState::Completed);
    let evs = fx.task_events(&task);
    assert_eq!(
        task_changes(&evs).last().unwrap(),
        &tc("review", "completed", "accepted_without_pr", "user")
    );
    let t29 = task_change_to(&evs, "completed").unwrap();
    assert!(t29
        .payload
        .get("acceptance_ack")
        .is_none_or(|v| v.is_null()));
    let s06 = session_change(&evs, &session, "idle", "closed").unwrap();
    assert_eq!(s06.payload["outcome"], "succeeded");
    assert!(t29.seq < s06.seq);
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// §6 `accept_without_pr_requires_ack`: a refused acknowledgement writes no event at all; the
/// ids are compared as a set; the ack carries the checklist's unverified ids.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accept_without_pr_requires_ack() {
    let (slot, hooks) = act_after_plan();
    let reached = Arc::new(AtomicUsize::new(0));
    let counter = reached.clone();
    *slot.lock().unwrap() = Some(Box::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    }));
    let fx = Fx::with(
        "accept-ack",
        Opts {
            hooks,
            ..Opts::default()
        },
    )
    .await;
    let task = fx.review_task(Some("First\nSecond")).await;
    let before = fx.event_count();
    for wrong in [&[][..], &["ac_1"][..], &["ac_1", "ac_2", "ac_3"][..]] {
        let wrong = ids(wrong);
        let got = unverified_ids(fx.svc().accept_without_pr(&task, &wrong).await);
        assert_eq!(got, ids(&["ac_1", "ac_2"]), "{wrong:?}");
    }
    assert_eq!(fx.event_count(), before, "a refused call writes nothing");
    assert_eq!(fx.state(&task), TaskState::Review);
    // H0 (steps 1-2: abort operations, cancel approvals) never started for a refused call.
    assert_eq!(reached.load(Ordering::SeqCst), 0);

    fx.svc()
        .accept_without_pr(&task, &ids(&["ac_2", "ac_1", "ac_2"]))
        .await
        .unwrap();
    let evs = fx.task_events(&task);
    let t29 = task_change_to(&evs, "completed").unwrap();
    assert_eq!(t29.payload["trigger"], "accepted_without_pr");
    assert_eq!(t29.actor.kind.as_str(), "user");
    assert_eq!(
        t29.payload["acceptance_ack"]["unverified_item_ids"],
        serde_json::json!(["ac_1", "ac_2"])
    );
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// §6 `stale_acknowledgement_asks_again`: the item was verified after the dialog was shown.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accept_without_pr_stale_ack_asks_again() {
    let fx = Fx::new("accept-stale").await;
    let task = fx.review_task(Some("Only item")).await;
    fx.acceptance()
        .confirm_item(
            &task,
            "ac_1",
            agentdock_orchestrator::acceptance::AcceptanceStatus::Failing,
        )
        .unwrap();
    let before = fx.event_count();
    let got = unverified_ids(fx.svc().accept_without_pr(&task, &ids(&["ac_1"])).await);
    assert!(got.is_empty());
    assert_eq!(fx.event_count(), before);
    fx.svc().accept_without_pr(&task, &[]).await.unwrap();
    let evs = fx.task_events(&task);
    let t29 = task_change_to(&evs, "completed").unwrap();
    assert!(t29
        .payload
        .get("acceptance_ack")
        .is_none_or(|v| v.is_null()));
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// Only `review` has this exit. The state is checked before the acknowledgement: in `running`
/// (with a failing item and a wrong, empty acknowledgement) the answer is `Transition`, not
/// `UnverifiedItems`, and after a pause (`interrupted`) it is `Transition` with nothing written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accept_without_pr_outside_review_refused() {
    let fx = Fx::new("accept-state").await;
    let (task, _) = fx.running_idle("SAY: ok").await;
    fx.acceptance()
        .define(
            &task,
            agentdock_orchestrator::ChecklistInput::Lines("Only item".into()),
        )
        .unwrap();
    let before = fx.event_count();
    let r = fx.svc().accept_without_pr(&task, &[]).await;
    assert!(matches!(r, Err(TaskError::Transition(_))), "{r:?}");
    assert_eq!(fx.event_count(), before);
    assert_eq!(fx.state(&task), TaskState::Running);

    fx.svc().pause(&task).await.unwrap();
    assert_eq!(fx.state(&task), TaskState::Interrupted);
    let before = fx.event_count();
    let r = fx.svc().accept_without_pr(&task, &[]).await;
    assert!(matches!(r, Err(TaskError::Transition(_))), "{r:?}");
    let r = fx.svc().accept_without_pr(&task, &ids(&["ac_1"])).await;
    assert!(matches!(r, Err(TaskError::Transition(_))), "{r:?}");
    assert_eq!(fx.event_count(), before);
    assert_eq!(fx.state(&task), TaskState::Interrupted);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// §6 `accept_without_pr_blocked_by_unreconciled_operation`: an operation of the task that ended
/// in `outcome_unknown` keeps T29 from being written (`no_unreconciled_operations`); nothing is
/// written and the session stays open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accept_without_pr_blocked_by_unreconciled_operation() {
    use agentdock_core::{OperationKind, ReconcileStrategy};
    use agentdock_orchestrator::{EffectOutcome, GuardError, OperationRequest, UserDecision};
    let fx = Fx::new("accept-unreconciled").await;
    let task = fx.review_task(None).await;
    let approvals = Arc::new(ApprovalService::new(
        fx.store.clone(),
        fx.app_data.join("policy.json"),
        Arc::new(SystemClock),
        DEFAULT_ACP_TTL,
    ));
    let request = OperationRequest {
        task_id: task.clone(),
        kind: OperationKind::PrComment,
        target: serde_json::json!({
            "description": "comment on PR #7",
            "pr_number": 7,
            "content_sha256": "0".repeat(64),
        }),
        reconcile_strategy: ReconcileStrategy::None,
        return_state: None,
        supersedes_operation_id: None,
    };
    // No policy rule approves a PR write (P4-7 Q1): the user does.
    let svc = Arc::clone(&approvals);
    let run = tokio::spawn(async move {
        svc.execute_guarded(request, || async {
            EffectOutcome::Unknown {
                error: "simulated".into(),
            }
        })
        .await
    });
    let deadline = Instant::now() + LONG;
    let p = loop {
        if let Some(p) = approvals.pending(&task).await.unwrap().pop() {
            break p;
        }
        assert!(Instant::now() < deadline, "no approval was requested");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    approvals
        .resolve_by_user(
            &task,
            &p.approval_id,
            UserDecision::Approve,
            &p.operation_fingerprint,
        )
        .await
        .unwrap();
    let r = run.await.unwrap();
    assert!(matches!(r, Err(GuardError::OutcomeUnknown)), "{r:?}");
    assert_eq!(fx.state(&task), TaskState::Review);
    let before = fx.event_count();
    let r = fx.svc().accept_without_pr(&task, &[]).await;
    match &r {
        Err(TaskError::Transition(m)) => {
            assert!(m.contains("NoUnreconciledOperations"), "{m}");
        }
        other => panic!("expected Transition, got {other:?}"),
    }
    assert_eq!(fx.event_count(), before, "a refused T29 writes nothing");
    assert_eq!(fx.state(&task), TaskState::Review);
    assert!(!fx.sessions(&task).is_empty());
    assert!(fx
        .sessions(&task)
        .iter()
        .all(|s| s.state != SessionState::Closed));
    let ops = fx.store.operations_of(&task).unwrap();
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0].state, agentdock_core::OperationState::OutcomeUnknown);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// P6-3's item commands do not take the task lock: an item changed between the command's own
/// comparison and the transaction that appends T29 is caught by the second comparison, and T29
/// is not written. Both directions: an item verified meanwhile, and one reset meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accept_without_pr_rechecks_inside_the_t29_transaction() {
    let (slot, hooks) = act_after_plan();
    let fx = Fx::with(
        "accept-recheck",
        Opts {
            hooks,
            ..Opts::default()
        },
    )
    .await;
    let task = fx.review_task(Some("Only item")).await;
    let acceptance = fx.acceptance();
    let status = agentdock_orchestrator::acceptance::AcceptanceStatus::Failing;

    let (a, t) = (acceptance.clone(), task.clone());
    *slot.lock().unwrap() = Some(Box::new(move || {
        a.confirm_item(&t, "ac_1", status).unwrap()
    }));
    let got = unverified_ids(fx.svc().accept_without_pr(&task, &ids(&["ac_1"])).await);
    assert!(got.is_empty());
    assert_eq!(fx.state(&task), TaskState::Review);
    assert!(task_change_to(&fx.task_events(&task), "completed").is_none());

    let (a, t) = (acceptance.clone(), task.clone());
    *slot.lock().unwrap() = Some(Box::new(move || a.reset_item(&t, "ac_1").unwrap()));
    let got = unverified_ids(fx.svc().accept_without_pr(&task, &[]).await);
    assert_eq!(got, ids(&["ac_1"]));
    assert_eq!(fx.state(&task), TaskState::Review);
    assert!(task_change_to(&fx.task_events(&task), "completed").is_none());

    *slot.lock().unwrap() = None;
    fx.svc()
        .accept_without_pr(&task, &ids(&["ac_1"]))
        .await
        .unwrap();
    assert_eq!(fx.state(&task), TaskState::Completed);
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

// ---- a2-2: the repair loop ---------------------------------------------------------------------

/// `echo <text>` as one step of a [`failing_check`] script (the same on `cmd` and `sh`).
fn say(text: &str) -> String {
    format!("echo {text}")
}

/// A check that runs `steps` through the platform shell and exits with `code`.
fn failing_check(name: &str, steps: &[String], code: u8) -> serde_json::Value {
    let (shell, flag, join, exit) = if cfg!(windows) {
        (
            std::env::var("ComSpec").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".into()),
            "/C",
            "& ",
            format!("exit /b {code}"),
        )
    } else {
        ("/bin/sh".to_owned(), "-c", "; ", format!("exit {code}"))
    };
    let mut script = steps.to_vec();
    script.push(exit);
    check_def(name, &["exec", &shell, flag, &script.join(join)])
}

impl Fx {
    fn count_trigger(&self, task: &TaskId, trigger: &str) -> usize {
        self.task_events(task)
            .iter()
            .filter(|e| is_task_change(e) && e.payload["trigger"] == trigger)
            .count()
    }

    /// "Done" on a clean worktree, then waits until the `n`-th repair prompt was submitted and its
    /// turn ended (the session is idle again).
    async fn repair_round(&self, task: &TaskId, n: usize) {
        self.svc().implementation_done(task, None).await.unwrap();
        self.wait_events(task, "the repair prompt", |evs| prompts(evs).len() == n + 1)
            .await;
        assert_eq!(self.count_trigger(task, "checks_failed"), n);
        self.wait_session(task, SessionState::Idle).await;
    }

    /// A task whose failing check `unit` failed twice in a row: the second failure is T25.
    /// Returns once the session is closed too: T25 is written before the sessions are closed.
    async fn fail_same_check_twice(&self, task: &TaskId) {
        self.write_checks(&[failing_check("unit", &[say("broke")], 1)]);
        self.repair_round(task, 1).await;
        self.svc().implementation_done(task, None).await.unwrap();
        self.wait_task(task, TaskState::Failed).await;
        self.wait_session(task, SessionState::Closed).await;
    }

    /// After "Done" with a failing check held at `verify_before_lock` (`reached`): the agent
    /// process dies, so the repair needs a relaunch. Returns once the old session is
    /// `disconnected` (the task is still `verifying`, no T22 yet).
    async fn failed_run_with_dead_agent(&self, reached: &Notify, task: &TaskId, old: &SessionId) {
        self.svc().implementation_done(task, None).await.unwrap();
        tokio::time::timeout(LONG, reached.notified())
            .await
            .expect("the run ended");
        assert_eq!(self.finished_checks(task), ["failed"]);
        force_kill_image(&self.exe);
        self.wait_events(task, "the old session disconnected", |evs| {
            session_change(evs, old, "idle", "disconnected").is_some()
        })
        .await;
        assert_eq!(self.state(task), TaskState::Verifying);
        assert_eq!(self.count_trigger(task, "checks_failed"), 0);
    }
}

/// §6 `failing_check_sends_back_then_passes` (G8 "test failure repair"): T22, a repair prompt
/// with the check name and exit code to the same (live) session, then a passing run reaches
/// `review`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn failing_check_sends_back_then_passes() {
    let fx = Fx::new("repair-passes").await;
    fx.write_checks(&[failing_check("unit", &[say("unit-broke")], 1)]);
    let (task, session) = fx.running_idle("SAY: ok").await;
    fx.svc().implementation_done(&task, None).await.unwrap();
    fx.wait_events(&task, "the repair prompt", |evs| prompts(evs).len() == 2)
        .await;
    assert_eq!(fx.finished_checks(&task), ["failed"]);
    let evs = fx.task_events(&task);
    let t22 = find(&evs, |e| {
        is_task_change(e) && e.payload["trigger"] == "checks_failed"
    })
    .unwrap();
    assert_eq!(t22.payload["from"], "verifying");
    assert_eq!(t22.payload["to"], "running");
    assert_eq!(t22.actor.kind.as_str(), "orchestrator");
    let repair = prompts(&evs)[1];
    assert!(t22.seq < repair.seq);
    assert_eq!(repair.session_id.as_ref(), Some(&session));
    assert_eq!(repair.payload["origin"], "orchestrator");
    let text = prompt_text(repair);
    assert!(text.contains("Check: unit\nExit code: 1\n"), "{text}");
    assert!(text.contains("unit-broke"), "{text}");
    assert!(text.contains("Do not push"), "{text}");
    assert_eq!(fx.launched.lock().unwrap().len(), 1, "no relaunch needed");

    fx.wait_session(&task, SessionState::Idle).await;
    fx.write_checks(&[check_def("unit", &["exit", "0"])]);
    fx.svc().implementation_done(&task, None).await.unwrap();
    fx.wait_task(&task, TaskState::Review).await;
    assert_eq!(fx.finished_checks(&task), ["failed", "passed"]);
    let evs = fx.task_events(&task);
    assert_eq!(
        task_changes(&evs)[2..],
        [
            tc("running", "verifying", "implementation_done", "user"),
            tc("verifying", "running", "checks_failed", "orchestrator"),
            tc("running", "verifying", "implementation_done", "user"),
            tc("verifying", "review", "checks_passed", "orchestrator"),
        ]
    );
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// Only the `failed` checks of the run are quoted: an `errored` one is not the agent's to fix.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repair_prompt_names_only_failed_checks() {
    let fx = Fx::new("repair-names").await;
    fx.write_checks(&[
        failing_check("lint", &[say("lint-broke")], 2),
        missing_program(&fx, "toolchain"),
    ]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    fx.svc().implementation_done(&task, None).await.unwrap();
    fx.wait_events(&task, "the repair prompt", |evs| prompts(evs).len() == 2)
        .await;
    assert_eq!(fx.finished_checks(&task), ["failed", "errored"]);
    let text = prompt_text(prompts(&fx.task_events(&task))[1]);
    assert!(text.contains("Check: lint\nExit code: 2\n"), "{text}");
    assert!(!text.contains("toolchain"), "{text}");
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// The repair prompt quotes the end of the stored (redacted) log and nothing of its start; the
/// stored log really is longer than the quoted part and really has the secret redacted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repair_prompt_has_only_the_log_tail() {
    let fx = Fx::new("repair-tail").await;
    let secret = format!("ghp_{}", "0".repeat(36));
    let steps = [
        say("HEAD-MARK"),
        format!("{} print 20000", check_helper().display()),
        say(&format!("token={secret}")),
        say("END-MARK"),
    ];
    fx.write_checks(&[failing_check("unit", &steps, 3)]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    fx.svc().implementation_done(&task, None).await.unwrap();
    fx.wait_events(&task, "the repair prompt", |evs| prompts(evs).len() == 2)
        .await;
    let evs = fx.task_events(&task);
    let finished = find(&evs, |e| e.event_type.as_str() == "check.finished").unwrap();
    let path = finished.payload["artifact"]["path"].as_str().unwrap();
    assert!(
        finished.payload["artifact"]["bytes"].as_u64().unwrap() > 8 * 1024,
        "the log is longer than the quoted tail"
    );
    let stored = std::fs::read_to_string(fx.artifacts.root().join(path)).unwrap();
    assert!(stored.contains("HEAD-MARK") && stored.contains("END-MARK"));
    assert!(!stored.contains(&secret) && stored.contains("[REDACTED"));

    let text = prompt_text(prompts(&evs)[1]);
    assert!(text.contains("Exit code: 3"), "{text}");
    assert!(text.contains("END-MARK"), "the end of the log is quoted");
    assert!(text.contains("cut to the last 8192 bytes"), "{text}");
    assert!(!text.contains("HEAD-MARK"), "the start of the log is not");
    assert!(!text.contains(&secret), "{text}");
    let quoted = text
        .split("--- log ---\n")
        .nth(1)
        .and_then(|rest| rest.split("--- end of log ---").next())
        .unwrap();
    assert!(quoted.len() < 8 * 1024 + 256, "{}", quoted.len());
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// ADR-0002 PRL-3 through the events: the same failing check set twice in a row is T25
/// (`repair_limit_reached`, failure `repair_limit`) at the second failure, with no second repair
/// prompt; the implementation session closes with outcome `failed`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn same_failure_twice_fails_task() {
    let fx = Fx::new("repair-same").await;
    let (task, session) = fx.running_idle("SAY: ok").await;
    fx.fail_same_check_twice(&task).await;
    let evs = fx.task_events(&task);
    assert_eq!(fx.count_trigger(&task, "checks_failed"), 1);
    assert_eq!(prompts(&evs).len(), 2, "no repair prompt after the stop");
    let t25 = task_change_to(&evs, "failed").unwrap();
    assert_eq!(t25.payload["from"], "verifying");
    assert_eq!(t25.payload["trigger"], "repair_limit_reached");
    assert_eq!(t25.actor.kind.as_str(), "orchestrator");
    assert_eq!(t25.payload["failure"]["code"], "repair_limit");
    let message = t25.payload["failure"]["message"].as_str().unwrap();
    assert!(message.contains("twice in a row") && message.contains("unit"));
    let closed = session_change(&evs, &session, "idle", "closed").unwrap();
    assert_eq!(closed.payload["outcome"], "failed");
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// More than `max_repair_rounds` (3) rounds: three different failures are repaired, the fourth
/// is T25. The current round counts (a history without it would allow a fourth repair).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repair_round_limit_fails_task() {
    let fx = Fx::new("repair-max").await;
    let (task, _) = fx.running_idle("SAY: ok").await;
    for (n, name) in ["a", "b", "c"].into_iter().enumerate() {
        fx.write_checks(&[failing_check(name, &[say("broke")], 1)]);
        fx.repair_round(&task, n + 1).await;
    }
    assert_eq!(fx.state(&task), TaskState::Running);
    fx.write_checks(&[failing_check("d", &[say("broke")], 1)]);
    fx.svc().implementation_done(&task, None).await.unwrap();
    fx.wait_task(&task, TaskState::Failed).await;
    let evs = fx.task_events(&task);
    assert_eq!(fx.count_trigger(&task, "checks_failed"), 3);
    assert_eq!(prompts(&evs).len(), 4, "the fourth failure sends nothing");
    let t25 = task_change_to(&evs, "failed").unwrap();
    assert_eq!(t25.payload["trigger"], "repair_limit_reached");
    assert_eq!(t25.payload["failure"]["code"], "repair_limit");
    assert!(t25.payload["failure"]["message"]
        .as_str()
        .unwrap()
        .contains("more than 3 repair rounds"));
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// A run that a pause and resume overtook never repairs (or fails) the newer round.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_failed_run_never_repairs_a_newer_round() {
    let (reached, release, hook) = gate_first();
    let fx = Fx::with("repair-stale", verify_hook(hook)).await;
    fx.write_checks(&[failing_check("unit", &[say("broke")], 1)]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    fx.svc().implementation_done(&task, None).await.unwrap();
    tokio::time::timeout(LONG, reached.notified())
        .await
        .expect("the first run's checks ended");
    assert_eq!(fx.finished_checks(&task), ["failed"]);
    fx.svc().pause(&task).await.unwrap();
    fx.svc().resume(&task).await.unwrap();
    fx.wait_task(&task, TaskState::Verifying).await;
    let before = prompts(&fx.task_events(&task)).len();
    release.notify_one();
    fx.wait_no_run(&task).await;
    assert_eq!(fx.state(&task), TaskState::Verifying);
    assert_eq!(fx.count_trigger(&task, "checks_failed"), 0);
    assert_eq!(
        prompts(&fx.task_events(&task)).len(),
        before,
        "no repair prompt"
    );
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// §5A row H9 for the repair relaunch: the agent died while `verifying`, so T22 needs a new
/// session. The old one is closed (`superseded`) before the new `session.created`, which names
/// it as `supersedes_session_id`; the first prompt of the new session repeats the objective.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repair_relaunch_closes_the_old_session_first() {
    let (reached, release, hook) = gate_first();
    let fx = Fx::with("repair-relaunch", verify_hook(hook)).await;
    fx.write_checks(&[failing_check("unit", &[say("broke")], 1)]);
    let (task, old) = fx.running_idle("SAY: ok").await;
    fx.failed_run_with_dead_agent(&reached, &task, &old).await;
    release.notify_one();
    fx.wait_events(&task, "the repair prompt", |evs| prompts(evs).len() == 2)
        .await;
    let evs = fx.task_events(&task);
    let launched = fx.launched.lock().unwrap().clone();
    assert_eq!(launched.len(), 2);
    assert_eq!(launched[1].role, SessionRole::Repair);
    assert_eq!(launched[1].supersedes.as_ref(), Some(&old));
    let t22 = find(&evs, |e| {
        is_task_change(e) && e.payload["trigger"] == "checks_failed"
    })
    .unwrap();
    let closed = session_change(&evs, &old, "disconnected", "closed").unwrap();
    assert_eq!(closed.payload["outcome"], "superseded");
    let created = find(&evs, |e| {
        e.event_type.as_str() == "session.created"
            && e.session_id.as_ref() == Some(&launched[1].session)
    })
    .unwrap();
    assert_eq!(created.payload["supersedes_session_id"], old.as_str());
    assert!(t22.seq < closed.seq && closed.seq < created.seq);
    let repair = prompts(&evs)[1];
    assert!(created.seq < repair.seq);
    assert_eq!(repair.session_id.as_ref(), Some(&launched[1].session));
    assert_eq!(repair.payload["origin"], "handoff");
    let text = prompt_text(repair);
    assert!(text.contains("SAY: ok"), "the objective again: {text}");
    assert!(text.contains("Check: unit\nExit code: 1\n"), "{text}");
    assert_eq!(fx.state(&task), TaskState::Running);
    assert!(task_change_to(&evs, "interrupted").is_none());
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// §6 `config_changed_during_run_blocks_relaunch`: the project config in the worktree changed
/// after the trust was confirmed, so the repair relaunch pauses the task (T14,
/// `workspace_trust_required`, orchestrator, never armed) instead of launching. The old session
/// was closed first; no new session exists.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn config_changed_during_run_blocks_relaunch() {
    let (reached, release, hook) = gate_first();
    let trust_checks = Count::default();
    let fx = Fx::with(
        "repair-untrusted",
        Opts {
            hooks: TaskTestHooks {
                verify_before_lock: Some(hook),
                before_trust_check: Some(trust_checks.hook()),
                ..TaskTestHooks::default()
            },
            ..Opts::default()
        },
    )
    .await;
    fx.write_checks(&[failing_check("unit", &[say("broke")], 1)]);
    let (task, old) = fx.running_idle("SAY: ok").await;
    assert_eq!(
        trust_checks.0.load(Ordering::SeqCst),
        1,
        "the first launch passed the gate"
    );
    fx.failed_run_with_dead_agent(&reached, &task, &old).await;
    std::fs::write(fx.worktree_of(&task).join(".mcp.json"), "{}\n").unwrap();
    release.notify_one();
    fx.wait_task(&task, TaskState::Interrupted).await;
    assert_eq!(
        trust_checks.0.load(Ordering::SeqCst),
        2,
        "the relaunch asked the gate"
    );
    let evs = fx.task_events(&task);
    let t14 = task_change_to(&evs, "interrupted").unwrap();
    assert_eq!(t14.payload["from"], "running");
    assert_eq!(
        t14.payload["interruption"]["reason"],
        "workspace_trust_required"
    );
    assert_eq!(t14.payload["interruption"]["auto_resume_armed"], false);
    assert_eq!(t14.actor.kind.as_str(), "orchestrator");
    assert_eq!(fx.launched.lock().unwrap().len(), 1, "no new launch");
    assert_eq!(
        evs.iter()
            .filter(|e| e.event_type.as_str() == "session.created")
            .count(),
        1
    );
    let closed = session_change(&evs, &old, "disconnected", "closed").unwrap();
    assert_eq!(closed.payload["outcome"], "superseded");
    assert!(closed.seq < t14.seq);
    assert_eq!(prompts(&evs).len(), 1, "no repair prompt was sent");
    let input = fx.store.attention_input().unwrap();
    assert!(derive_attention(&input, true)
        .iter()
        .any(|i| i.task_id == task && i.reason == AttentionReason::SafetyStop));
    // Owner decision (#227): after the confirm, the resumed session gets the failures.
    confirm_trust(&fx.trust, &fx.src, Some(&fx.worktree_of(&task)));
    fx.svc().resume(&task).await.unwrap();
    fx.wait_events(&task, "the handoff", |evs| prompts(evs).len() == 2)
        .await;
    let text = prompt_text(prompts(&fx.task_events(&task))[1]);
    assert!(text.contains("Check: unit\nExit code: 1\n"), "{text}");
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// §5A rule 6, row H7 for the repair relaunch: a cancel while the new session is still
/// `starting` returns at once and ends the launch (`launch_failed`, outcome `cancelled`), with
/// no T14 and no process left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_during_repair_launch_is_not_blocked() {
    let (reached, release, hook) = gate_first();
    let fx = Fx::with(
        "repair-launch-cancel",
        Opts {
            hooks: TaskTestHooks {
                verify_before_lock: Some(hook),
                edit_launch: Some(long_init()),
                ..TaskTestHooks::default()
            },
            ..Opts::default()
        },
    )
    .await;
    fx.write_checks(&[failing_check("unit", &[say("broke")], 1)]);
    let (task, old) = fx.running_idle("SAY: ok").await;
    fx.failed_run_with_dead_agent(&reached, &task, &old).await;
    fx.set_scenario("hang-init");
    release.notify_one();
    let starting = fx.wait_session(&task, SessionState::Starting).await;
    assert_ne!(starting, old);
    assert_eq!(fx.state(&task), TaskState::Running);
    let started = Instant::now();
    tokio::time::timeout(Duration::from_secs(5), fx.svc().cancel(&task))
        .await
        .expect("cancel is not blocked by the launch")
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    fx.wait_events(&task, "S03", |evs| {
        session_change(evs, &starting, "starting", "failed").is_some()
    })
    .await;
    let evs = fx.task_events(&task);
    let t16 = task_change_to(&evs, "cancelled").unwrap();
    assert_eq!(t16.payload["from"], "running");
    assert_eq!(t16.actor.kind.as_str(), "user");
    let s03 = session_change(&evs, &starting, "starting", "failed").unwrap();
    assert_eq!(s03.payload["trigger"], "launch_failed");
    assert_eq!(s03.payload["outcome"], "cancelled");
    assert!(task_change_to(&evs, "interrupted").is_none());
    assert!(task_change_to(&evs, "failed").is_none());
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// A trust refusal that comes after the user cancelled writes nothing (the `SafetyPause` only
/// applies to a task still in `expected`): no T14, no event after the cancel's, no launch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relaunch_trust_refusal_after_cancel_writes_nothing() {
    let (reached, release, hook) = gate_first();
    let (trust_reached, trust_release, trust_hook) = gate_nth(2);
    let ended = Count::default();
    let fx = Fx::with(
        "repair-trust-after-cancel",
        Opts {
            hooks: TaskTestHooks {
                verify_before_lock: Some(hook),
                before_trust_check: Some(trust_hook),
                ensure_ended: Some(ended.hook()),
                ..TaskTestHooks::default()
            },
            ..Opts::default()
        },
    )
    .await;
    fx.write_checks(&[failing_check("unit", &[say("broke")], 1)]);
    let (task, old) = fx.running_idle("SAY: ok").await;
    fx.failed_run_with_dead_agent(&reached, &task, &old).await;
    std::fs::write(fx.worktree_of(&task).join(".mcp.json"), "{}\n").unwrap();
    release.notify_one();
    tokio::time::timeout(LONG, trust_reached.notified())
        .await
        .expect("the relaunch reached the trust gate");
    fx.svc().cancel(&task).await.unwrap();
    let after_cancel = fx.task_events(&task).last().unwrap().seq;
    trust_release.notify_one();
    ended.wait(1).await;
    let evs = fx.task_events(&task);
    assert_eq!(
        evs.last().unwrap().seq,
        after_cancel,
        "{:#?}",
        summary(&evs)
    );
    assert_eq!(fx.state(&task), TaskState::Cancelled);
    assert!(task_change_to(&evs, "interrupted").is_none());
    assert_eq!(fx.launched.lock().unwrap().len(), 1);
    assert_replays(&fx.store);
}

/// §5A rule 6 for the prompt: while the repair turn runs (`TICKS` from the quoted log), a pause
/// is not blocked by it. The repair prompt is not held under the task lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repair_prompt_does_not_hold_the_task_lock() {
    let fx = Fx::new("repair-lock").await;
    fx.write_checks(&[failing_check("unit", &[say("TICKS: 100 100")], 1)]);
    let (task, session) = fx.running_idle("SAY: ok").await;
    fx.svc().implementation_done(&task, None).await.unwrap();
    fx.wait_events(&task, "the repair prompt", |evs| prompts(evs).len() == 2)
        .await;
    assert!(prompt_text(prompts(&fx.task_events(&task))[1]).contains("\nTICKS: 100 100\n"));
    assert_eq!(
        fx.sessions(&task).last().unwrap().state,
        SessionState::Active,
        "the repair turn is still running"
    );
    let started = Instant::now();
    tokio::time::timeout(Duration::from_secs(5), fx.svc().pause(&task))
        .await
        .expect("pause is not blocked by the repair turn")
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    let evs = fx.task_events(&task);
    let t14 = task_change_to(&evs, "interrupted").unwrap();
    assert_eq!(t14.payload["interruption"]["reason"], "user_paused");
    let closed = session_change(&evs, &session, "active", "closed")
        .or_else(|| session_change(&evs, &session, "idle", "closed"))
        .unwrap();
    assert_eq!(closed.payload["outcome"], "abandoned");
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// §6 `session_config_copied_from_adapter`, the repair relaunch path (`repair.rs`, not the
/// scheduler's `prepare`): the `repair` session of a T22 whose implementation session is gone
/// carries the adapter's permission mode and `client_fs`, like the primary one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repair_relaunch_copies_adapter_config() {
    let (reached, release, hook) = gate_first();
    // The mock answers no `session/set_mode`: the launch itself runs without the copied values.
    let strip: Arc<dyn Fn(&mut SessionConfig) + Send + Sync> = Arc::new(|cfg| {
        cfg.permission_mode = None;
        cfg.client_fs = false;
    });
    let fx = Fx::with(
        "repair-config",
        Opts {
            permission_mode: Some("plan".into()),
            client_fs: true,
            hooks: TaskTestHooks {
                verify_before_lock: Some(hook),
                edit_launch: Some(strip),
                ..TaskTestHooks::default()
            },
            ..Opts::default()
        },
    )
    .await;
    fx.write_checks(&[failing_check("unit", &[say("broke")], 1)]);
    let (task, old) = fx.running_idle("SAY: ok").await;
    fx.failed_run_with_dead_agent(&reached, &task, &old).await;
    release.notify_one();
    fx.wait_events(&task, "the repair prompt", |evs| prompts(evs).len() == 2)
        .await;
    let launched = fx.launched.lock().unwrap().clone();
    assert_eq!(launched.len(), 2, "the repair needed a relaunch");
    assert_eq!(launched[0].role, SessionRole::Primary);
    assert_eq!(launched[1].role, SessionRole::Repair);
    assert_eq!(launched[1].supersedes.as_ref(), Some(&old));
    for l in &launched {
        assert_eq!(l.permission_mode.as_deref(), Some("plan"));
        assert!(l.client_fs);
        assert!(l.agent_config_paths.contains(&".mcp.json".to_owned()));
        assert!(l.agent_config_paths.contains(&".claude/hooks".to_owned()));
        assert!(!l.agent_config_paths.contains(&"AGENTS.md".to_owned()));
    }
    // The relaunch is the repair path, not a pause and resume.
    let evs = fx.task_events(&task);
    assert!(task_change_to(&evs, "interrupted").is_none());
    assert_eq!(fx.count_trigger(&task, "resume_requested"), 0);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

impl Fx {
    /// A repair relaunch held right after its launch succeeded (`after_launch_ok`, second call):
    /// the new session is `idle` but not handed over. Returns once the task is `running` (T22
    /// written) and the hold was reached.
    async fn relaunch_held_after_launch(
        &self,
        (reached, release): (&Notify, &Notify),
        task: &TaskId,
        old: &SessionId,
        held: &Notify,
    ) -> SessionId {
        self.failed_run_with_dead_agent(reached, task, old).await;
        release.notify_one();
        tokio::time::timeout(LONG, held.notified())
            .await
            .expect("the relaunch reached after_launch_ok");
        assert_eq!(self.state(task), TaskState::Running);
        let new = self.wait_session(task, SessionState::Idle).await;
        assert_ne!(&new, old);
        assert_eq!(self.launched.lock().unwrap().len(), 2);
        new
    }
}

/// The relaunch's orphan guard: a cancel or a pause that lands after the new session launched
/// but before it was handed over leaves no session behind: it is shut down with the outcome of
/// the state the task is in, never registered, and no repair prompt reaches it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repair_relaunch_overtaken_leaves_no_orphan_session() {
    for (kind, outcome, state) in [
        ("cancel", "cancelled", TaskState::Cancelled),
        ("pause", "abandoned", TaskState::Interrupted),
    ] {
        let (reached, release, hook) = gate_first();
        let (held, release_held, hold) = gate_nth(2);
        let fx = Fx::with(
            &format!("repair-orphan-{kind}"),
            Opts {
                hooks: TaskTestHooks {
                    verify_before_lock: Some(hook),
                    after_launch_ok: Some(hold),
                    ..TaskTestHooks::default()
                },
                ..Opts::default()
            },
        )
        .await;
        fx.write_checks(&[failing_check("unit", &[say("broke")], 1)]);
        let (task, old) = fx.running_idle("SAY: ok").await;
        let new = fx
            .relaunch_held_after_launch((&reached, &release), &task, &old, &held)
            .await;
        if kind == "cancel" {
            fx.svc().cancel(&task).await.unwrap();
        } else {
            fx.svc().pause(&task).await.unwrap();
        }
        assert_eq!(fx.state(&task), state);
        let evs = fx.task_events(&task);
        assert!(
            session_change(&evs, &new, "idle", "closed").is_none(),
            "the held relaunch still owns the new session"
        );
        release_held.notify_one();
        fx.wait_events(&task, "the new session closed", |evs| {
            session_change(evs, &new, "idle", "closed").is_some()
        })
        .await;
        let evs = fx.task_events(&task);
        let closed = session_change(&evs, &new, "idle", "closed").unwrap();
        assert_eq!(closed.payload["outcome"], outcome, "{kind}");
        assert_eq!(prompts(&evs).len(), 1, "{kind}: no repair prompt was sent");
        assert_eq!(fx.state(&task), state);
        fx.no_process_left().await;
        assert_replays(&fx.store);
    }
}

/// Owner decision (#227): a Retry (T47) starts the repair count again. The same check that
/// ended the task by `repair_limit` (T25) fails once after the retry: that is T22 and a repair
/// prompt again, not T25 at once (the same failure twice in a row across the retry).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retry_after_repair_limit_counts_rounds_again() {
    let fx = Fx::new("repair-retry").await;
    let (task, _) = fx.running_idle("SAY: ok").await;
    fx.fail_same_check_twice(&task).await;
    assert_eq!(fx.count_trigger(&task, "checks_failed"), 1);
    assert_eq!(fx.count_trigger(&task, "repair_limit_reached"), 1);
    let n = prompts(&fx.task_events(&task)).len();
    fx.svc().retry(&task).await.unwrap();
    assert_eq!(fx.count_trigger(&task, "retry_requested"), 1);
    fx.wait_task(&task, TaskState::Running).await;
    fx.wait_events(&task, "the first prompt after the retry", |evs| {
        prompts(evs).len() > n
    })
    .await;
    fx.wait_session(&task, SessionState::Idle).await;
    let prompts_before = prompts(&fx.task_events(&task)).len();
    let done = fx.svc().implementation_done(&task, None).await;
    assert!(done.is_ok(), "\"Done\" after the retry: {done:?}");
    fx.wait_events(&task, "the repair prompt after the retry", |evs| {
        prompts(evs)
            .iter()
            .skip(prompts_before)
            .any(|p| prompt_text(p).contains("Check: unit"))
    })
    .await;
    let evs = fx.task_events(&task);
    assert_eq!(fx.count_trigger(&task, "checks_failed"), 2);
    assert_eq!(
        fx.count_trigger(&task, "repair_limit_reached"),
        1,
        "no second T25"
    );
    assert!(prompt_text(prompts(&evs).last().unwrap()).contains("Check: unit"));
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// "Cancel" of the Checks tab on a run that already has a `failed` check: nothing is written (no
/// T22, no T25) and the task stays `verifying`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancelled_run_with_a_failed_check_writes_nothing() {
    let (reached, release, hook) = gate_first();
    let fx = Fx::with("repair-cancelled-run", verify_hook(hook)).await;
    fx.write_checks(&[failing_check("unit", &[say("broke")], 1)]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    fx.svc().implementation_done(&task, None).await.unwrap();
    tokio::time::timeout(LONG, reached.notified())
        .await
        .expect("the run ended");
    assert_eq!(fx.finished_checks(&task), ["failed"]);
    assert!(
        fx.svc().cancel_checks(&task),
        "the run was still registered"
    );
    release.notify_one();
    fx.wait_no_run(&task).await;
    assert_eq!(fx.state(&task), TaskState::Verifying);
    assert_eq!(fx.count_trigger(&task, "checks_failed"), 0);
    assert_eq!(fx.count_trigger(&task, "repair_limit_reached"), 0);
    assert_eq!(prompts(&fx.task_events(&task)).len(), 1, "no repair prompt");
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// A relaunch whose launch fails (not an abort): the task fails (T15, `launch_failed`,
/// orchestrator) after T22, with no new session left running.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repair_relaunch_launch_failure_fails_task() {
    let (reached, release, hook) = gate_first();
    let fx = Fx::with("repair-launch-fails", verify_hook(hook)).await;
    fx.write_checks(&[failing_check("unit", &[say("broke")], 1)]);
    let (task, old) = fx.running_idle("SAY: ok").await;
    fx.failed_run_with_dead_agent(&reached, &task, &old).await;
    fx.adapter.lock().unwrap().launch = Launch::Executable {
        program: fx.dir.path().join("no such agent.exe"),
    };
    release.notify_one();
    fx.wait_task(&task, TaskState::Failed).await;
    let evs = fx.task_events(&task);
    let t22 = find(&evs, |e| {
        is_task_change(e) && e.payload["trigger"] == "checks_failed"
    })
    .unwrap();
    let t15 = task_change_to(&evs, "failed").unwrap();
    assert_eq!(t15.payload["from"], "running");
    assert_eq!(t15.payload["failure"]["code"], "launch_failed");
    // The session's own failure message, as in T10, not the wrapping launch error.
    let s03 = find(&evs, |e| {
        e.event_type.as_str() == "session.state_changed" && e.payload["trigger"] == "launch_failed"
    })
    .unwrap();
    assert_eq!(
        t15.payload["failure"]["message"],
        s03.payload["error"]["message"]
    );
    assert_eq!(t15.actor.kind.as_str(), "orchestrator");
    assert!(t22.seq < t15.seq);
    assert_eq!(prompts(&evs).len(), 1, "no repair prompt was sent");
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

// ---- resending an undelivered repair prompt (owner decision, #227) ---------------------------

fn hooks(hooks: TaskTestHooks) -> Opts {
    Opts {
        hooks,
        ..Opts::default()
    }
}

impl Fx {
    /// Replaces the stored log of the task's failed check with one longer than the quoted tail
    /// that holds `secret` unredacted: a resend reads the log again, so it must cut and redact
    /// it again (a stored log was already redacted once, which a test could not tell apart). The
    /// secret is known only to the app's redactor: the session runtime, which redacts the stored
    /// prompt with the default rules, would hide a missing redaction of a pattern it knows.
    fn plant_log(&self, task: &TaskId, secret: &str) {
        let evs = self.task_events(task);
        let finished = find(&evs, |e| e.event_type.as_str() == "check.finished").unwrap();
        let path = finished.payload["artifact"]["path"].as_str().unwrap();
        let log = format!(
            "HEAD-MARK\n{}\ntoken={secret}\nEND-MARK\n",
            "x".repeat(20_000)
        );
        std::fs::write(self.artifacts.root().join(path), log).unwrap();
    }

    /// Pause, resume, and the prompt that follows the resume.
    async fn resume_and_handoff(&self, task: &TaskId) -> EventEnvelope {
        self.svc().pause(task).await.unwrap();
        self.resume_handoff(task).await
    }

    /// Resume a paused task; the prompt that follows the resume.
    async fn resume_handoff(&self, task: &TaskId) -> EventEnvelope {
        let n = prompts(&self.task_events(task)).len();
        self.svc().resume(task).await.unwrap();
        self.wait_events(task, "the handoff", |evs| prompts(evs).len() == n + 1)
            .await;
        prompts(&self.task_events(task))[n].clone()
    }
}

fn with_failures(evs: &[EventEnvelope]) -> usize {
    prompts(evs)
        .iter()
        .filter(|p| prompt_text(p).contains("Check: unit"))
        .count()
}

/// The repair prompt never reached the agent: the task was paused before it was sent, or the
/// agent was busy with a user turn (a user prompt is not a delivery). The resumed session's
/// handoff carries the failures once, cut and redacted like the original, with no new round;
/// the next resume, after that delivery, does not repeat them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undelivered_repair_prompt_is_resent_once_on_resume() {
    for busy in [false, true] {
        let (reached, release, hold) = gate_first();
        let secret = "known-app-secret-0123456789";
        let fx = Fx::with(
            &format!("repair-resend-{busy}"),
            Opts {
                secrets: vec![secret.to_owned()],
                ..hooks(TaskTestHooks {
                    ensure_ended: Some(hold),
                    // Only the prompt's own redaction may remove the secret from its text.
                    edit_launch: Some(Arc::new(|cfg: &mut SessionConfig| {
                        cfg.redactor = Arc::new(Redactor::new(&[], &[]));
                    })),
                    ..TaskTestHooks::default()
                })
            },
        )
        .await;
        fx.write_checks(&[failing_check("unit", &[say("broke")], 3)]);
        let (task, _) = fx.running_idle("SAY: ok").await;
        fx.svc().implementation_done(&task, None).await.unwrap();
        tokio::time::timeout(LONG, reached.notified())
            .await
            .expect("T22 written, the prompt not sent yet");
        fx.plant_log(&task, secret);
        if busy {
            fx.svc().prompt(&task, "TICKS: 600 100").await.unwrap();
            fx.wait_session(&task, SessionState::Active).await;
            release.notify_one();
            fx.svc().pause(&task).await.unwrap();
        } else {
            fx.svc().pause(&task).await.unwrap();
            release.notify_one();
        }
        let handoff = fx.resume_handoff(&task).await;
        let new = fx.sessions(&task).last().unwrap().id.clone();
        assert_eq!(handoff.session_id.as_ref(), Some(&new), "busy: {busy}");
        assert_eq!(handoff.payload["origin"], "handoff");
        let text = prompt_text(&handoff);
        assert!(text.contains("SAY: ok") && text.contains("Check: unit\nExit code: 3\n"));
        assert!(text.contains("END-MARK") && text.contains("cut to the last 8192 bytes"));
        assert!(
            !text.contains("HEAD-MARK") && !text.contains(secret),
            "{text}"
        );
        assert!(text.contains("token=[REDACTED"), "{text}");
        let evs = fx.task_events(&task);
        assert_eq!(with_failures(&evs), 1, "busy: {busy}");
        assert_eq!(fx.count_trigger(&task, "checks_failed"), 1, "no new round");

        fx.wait_session(&task, SessionState::Idle).await;
        let again = fx.resume_and_handoff(&task).await;
        assert!(!prompt_text(&again).contains("Check:"), "sent once");
        assert_eq!(fx.count_trigger(&task, "checks_failed"), 1);
        fx.svc().cancel(&task).await.unwrap();
        fx.no_process_left().await;
        assert_replays(&fx.store);
    }
}

/// A repair prompt the live session received is not sent again by a later resume.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn delivered_repair_prompt_is_not_resent() {
    let fx = Fx::new("repair-delivered").await;
    fx.write_checks(&[failing_check("unit", &[say("broke")], 1)]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    fx.repair_round(&task, 1).await;
    let handoff = fx.resume_and_handoff(&task).await;
    assert_eq!(handoff.payload["origin"], "handoff");
    assert!(!prompt_text(&handoff).contains("Check:"));
    assert_eq!(with_failures(&fx.task_events(&task)), 1);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// The app stopped after T22 and before the repair prompt was sent: the session relaunched by
/// the resume after the restart gets the failures with its handoff.
#[test]
fn undelivered_repair_prompt_is_resent_after_restart() {
    let rt = runtime();
    let (reached, _release, hold) = gate_first();
    let (mut fx, task, old) = rt.block_on(async {
        let fx = Fx::with(
            "repair-resend-restart",
            hooks(TaskTestHooks {
                ensure_ended: Some(hold),
                ..TaskTestHooks::default()
            }),
        )
        .await;
        fx.write_checks(&[failing_check("unit", &[say("unit-broke")], 1)]);
        let (task, old) = fx.running_idle("SAY: ok").await;
        fx.svc().implementation_done(&task, None).await.unwrap();
        tokio::time::timeout(LONG, reached.notified())
            .await
            .expect("T22 written, the prompt not sent yet");
        (fx, task, old)
    });
    fx.crash(rt);
    let rt = runtime();
    rt.block_on(async {
        fx.no_process_left().await;
        fx.restart(TaskTestHooks::default());
        assert_eq!(fx.state(&task), TaskState::Interrupted);
        fx.svc().resume(&task).await.unwrap();
        fx.wait_events(&task, "the handoff", |evs| prompts(evs).len() == 2)
            .await;
        let evs = fx.task_events(&task);
        let handoff = prompts(&evs)[1];
        assert_eq!(handoff.payload["origin"], "handoff");
        assert_ne!(handoff.session_id.as_ref(), Some(&old));
        let text = prompt_text(handoff);
        assert!(text.contains("Check: unit\nExit code: 1\n"), "{text}");
        assert!(text.contains("unit-broke"), "{text}");
        assert_eq!(fx.count_trigger(&task, "checks_failed"), 1);
        fx.svc().cancel(&task).await.unwrap();
        fx.no_process_left().await;
        assert_replays(&fx.store);
    });
}

/// The round's own send, overtaken by a pause and resume whose handoff resent the failures,
/// stops at the round check: it neither relaunches nor prompts. The resumed session is made
/// `disconnected` first, so a send without the check would relaunch it before `ensure_ended`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_repair_send_never_reaches_the_resumed_session() {
    let (reached, release, hold) = gate_first();
    let ended = Count::default();
    let watcher = Arc::new(Notify::new());
    let fx = Fx::with(
        "repair-stale-send",
        hooks(TaskTestHooks {
            before_ensure: Some(hold),
            ensure_ended: Some(ended.hook()),
            watcher_before_lock: Some(watcher.clone()),
            ..TaskTestHooks::default()
        }),
    )
    .await;
    fx.write_checks(&[failing_check("unit", &[say("broke")], 1)]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    fx.svc().implementation_done(&task, None).await.unwrap();
    tokio::time::timeout(LONG, reached.notified())
        .await
        .expect("T22 written, the send held");
    let handoff = fx.resume_and_handoff(&task).await;
    assert!(prompt_text(&handoff).contains("Check: unit"));
    let new = fx.wait_session(&task, SessionState::Idle).await;
    force_kill_image(&fx.exe);
    fx.wait_events(&task, "the resumed session disconnected", |evs| {
        session_change(evs, &new, "idle", "disconnected").is_some()
    })
    .await;
    release.notify_one();
    ended.wait(1).await;
    assert_eq!(fx.launched.lock().unwrap().len(), 2, "no relaunch");
    assert_eq!(prompts(&fx.task_events(&task)).len(), 2, "no prompt");
    watcher.notify_one();
    fx.wait_task(&task, TaskState::Interrupted).await;
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}
