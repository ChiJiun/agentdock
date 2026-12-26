//! The P8-3 task fixture: `TaskService` over a temp store, a source repository and its P5-2 task
//! worktrees, and the P3-3 mock agent through a test adapter (`--scenario scripted`). Shared by
//! `task_flow.rs` and `review_flow.rs`.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use agentdock_acp::{AdapterConfig, Launch};
use agentdock_core::redact::Redactor;
use agentdock_core::{
    AdapterId, AuthorityId, EventEnvelope, ProjectId, SessionId, SessionRole, SessionState, TaskId,
    TaskState, Timestamp,
};
use agentdock_integrations::git::Git;
use agentdock_integrations::github::read::IssueRow;
use agentdock_integrations::github::Gh;
use agentdock_integrations::worktree::{WorktreeManager, WorktreePlan};
use agentdock_orchestrator::checks::CheckService;
use agentdock_orchestrator::{
    ApprovalService, GitHubAccess, NewTask, ProjectServices, ProjectUnavailable, PublishService,
    SessionConfig, SystemClock, TaskDeps, TaskService, TaskSettings, TaskTestHooks, TrustGate,
    DEFAULT_ACP_TTL,
};
use agentdock_policy::path_scope::WorkspaceScope;
use agentdock_policy::trust::TrustStatus;
use agentdock_store::{ArtifactStore, OpenOptions, Projector, Store, MIGRATIONS};

use super::{
    all_events, force_kill_image, gone_within, image_running, path_dirs, seed_db, unique_mock_copy,
    TempDir, ADAPTER, REVIEWER_MODES,
};

/// Bound on every wait; generous because a loaded Windows host can take a minute per git call.
pub const LONG: Duration = Duration::from_secs(300);

// ---- git, outside the wrapper under test ----------------------------------------------------

static GIT_HOME: OnceLock<PathBuf> = OnceLock::new();

/// Points every variable git uses to find the user's configuration at a private directory, once
/// per test process, before the first git runs (as P6-1b's tests do).
pub fn isolate_git_env() {
    GIT_HOME.get_or_init(|| {
        // `cargo build` of the mock agent needs the real HOME (cargo and rustup homes): build
        // it before HOME moves.
        super::mock_agent();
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

pub fn git_exe() -> PathBuf {
    for d in path_dirs() {
        let c = d.join(if cfg!(windows) { "git.exe" } else { "git" });
        if d.is_absolute() && c.is_file() {
            return c;
        }
    }
    panic!("no git on PATH");
}

pub fn git_ok(dir: &Path, args: &[&str]) {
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

/// The branch and worktree of `plan` as `WorktreeManager::create` leaves them, with one git
/// process instead of 24. For tests whose subject starts after the worktree exists.
pub fn add_worktree(plan: &WorktreePlan) {
    let path = plan.path.to_str().unwrap();
    git_ok(
        plan.repo.as_path(),
        &[
            "worktree",
            "add",
            "-q",
            "--no-track",
            "-b",
            &plan.branch,
            path,
        ],
    );
}

pub fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .unwrap()
}

// ---- fixture ----------------------------------------------------------------------------------

/// What `TaskTestHooks.on_launch` saw of one `SessionConfig` (before `edit_launch`).
#[derive(Debug, Clone)]
pub struct Launched {
    pub session: SessionId,
    pub task: TaskId,
    pub role: SessionRole,
    pub cwd: PathBuf,
    pub supersedes: Option<SessionId>,
    pub permission_mode: Option<String>,
    pub client_fs: bool,
    pub agent_config_paths: Vec<String>,
}

pub struct Opts {
    pub trusted: bool,
    /// Commit `.claude/settings.json` into the source repository (P3-9 detects it).
    pub agent_config: bool,
    pub max_parallel: u8,
    pub hooks: TaskTestHooks,
    pub permission_mode: Option<String>,
    pub client_fs: bool,
    /// Known secrets of the app's redactor, which the session runtime also redacts with.
    pub secrets: Vec<String>,
    /// Names of the environment variables the adapter's `auth_env_names` lists.
    pub auth_env_names: Vec<String>,
    /// How long a permission request waits for the user.
    pub acp_ttl: Duration,
    /// Replaces the store's projector (to make a write fail).
    pub projector: Option<Box<dyn Projector>>,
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
            auth_env_names: vec![],
            acp_ttl: DEFAULT_ACP_TTL,
            projector: None,
        }
    }
}

pub struct Fx {
    pub svc: Option<TaskService>,
    pub store: Arc<Store>,
    pub artifacts: Arc<ArtifactStore>,
    pub git: Git,
    pub mgr: Arc<WorktreeManager>,
    pub redactor: Arc<Redactor>,
    pub trust: Arc<TrustGate>,
    pub project: ProjectId,
    pub src: PathBuf,
    pub app_data: PathBuf,
    /// The uniquely named copy of the mock agent every session of this fixture runs.
    pub exe: PathBuf,
    pub adapter: Arc<Mutex<AdapterConfig>>,
    /// While set, the adapter lookup answers `None` (the adapter was removed from the settings).
    pub adapter_gone: Arc<AtomicBool>,
    pub launched: Arc<Mutex<Vec<Launched>>>,
    pub settings: TaskSettings,
    /// The `gh` of the services [`Fx::build`] makes next (`pr_fx.rs` sets a fake one).
    pub gh: Option<Gh>,
    pub acp_ttl: Duration,
    /// The approval service of the `TaskService` that [`Fx::build`] made last.
    pub approvals: Mutex<Option<Arc<ApprovalService>>>,
    /// Declared last: the store is closed before the directory is removed.
    pub dir: TempDir,
}

impl Fx {
    pub async fn new(tag: &str) -> Fx {
        Fx::with(tag, Opts::default()).await
    }

    pub async fn with(tag: &str, opts: Opts) -> Fx {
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
        let open = OpenOptions {
            path: app_data.join("事件 store.db"),
            authority: AuthorityId::local(),
        };
        seed_db(&open.path);
        let store = match opts.projector {
            Some(projector) => Store::open_with(open, projector, MIGRATIONS),
            None => Store::open(open),
        };
        let store = Arc::new(store.unwrap());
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
            auth_env_names: opts.auth_env_names.clone(),
            extra_env: vec![],
            permission_mode: opts.permission_mode.clone(),
            client_fs: opts.client_fs,
            terms_ack_version: None,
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
            gh: None,
            acp_ttl: opts.acp_ttl,
            approvals: Mutex::new(None),
            dir,
        };
        fx.svc = Some(fx.build(opts.hooks));
        fx
    }

    /// A new `TaskService` (and new approval, check and publish services) over the fixture's
    /// store, repositories and adapter, as the app builds them at startup. A reviewer's mock gets
    /// [`REVIEWER_MODES`] unless its arguments, after the test's own `edit_launch`, name `--modes`.
    pub fn build(&self, hooks: TaskTestHooks) -> TaskService {
        let approvals = Arc::new(ApprovalService::new(
            self.store.clone(),
            self.app_data.join("policy.json"),
            Arc::new(SystemClock),
            self.acp_ttl,
        ));
        *self.approvals.lock().unwrap() = Some(approvals.clone());
        let (owner, repo) = (
            self.project.clone(),
            self.src.to_string_lossy().into_owned(),
        );
        let repo_of = {
            let (owner, repo) = (owner.clone(), repo.clone());
            Arc::new(move |p: &ProjectId| (*p == owner).then(|| repo.clone()))
        };
        let mut publish = PublishService::new(
            self.store.clone(),
            approvals.clone(),
            self.mgr.clone(),
            self.git.clone(),
            self.redactor.clone(),
            repo_of.clone(),
        );
        if let Some(gh) = self.gh.clone() {
            publish = publish.with_github(GitHubAccess {
                gh,
                // Never the developer's GH_TOKEN: only what a process needs to start.
                host_env: ["PATH", "SystemRoot", "TEMP", "TMP", "TMPDIR"]
                    .into_iter()
                    .filter_map(|n| Some((n.to_owned(), std::env::var(n).ok()?)))
                    .collect(),
                body_dir: self.app_data.join("pr 內文"),
            });
        }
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
                repo_of,
            ),
            publish: Arc::new(publish),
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
        let user_edit = hooks.edit_launch.take();
        hooks.edit_launch = Some(Arc::new(move |cfg: &mut SessionConfig| {
            if let Some(edit) = &user_edit {
                edit(cfg);
            }
            let args = &mut cfg.command.args;
            if cfg.role == SessionRole::Review && !args.iter().any(|a| a == "--modes") {
                args.extend(REVIEWER_MODES.map(str::to_owned));
            }
        }));
        let svc = TaskService::new(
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
                    let adapter = adapter.lock().unwrap();
                    (id.as_str() == adapter.id && !gone.load(Ordering::SeqCst))
                        .then(|| adapter.clone())
                }),
            },
            self.settings,
        )
        .with_test_hooks(hooks);
        svc.watch_refusals();
        svc
    }

    /// The approval service the running agents ask.
    pub fn approvals(&self) -> Arc<ApprovalService> {
        self.approvals
            .lock()
            .unwrap()
            .clone()
            .expect("service built")
    }

    pub fn svc(&self) -> &TaskService {
        self.svc.as_ref().expect("service running")
    }

    pub fn set_scenario(&self, scenario: &str) {
        self.adapter.lock().unwrap().args = vec!["--scenario".into(), scenario.into()];
    }

    pub async fn create(&self, objective: &str) -> TaskId {
        self.create_with_issue(objective, None).await
    }

    pub async fn create_with_issue(&self, objective: &str, issue: Option<IssueRow>) -> TaskId {
        let adapter_id = AdapterId::parse(&self.adapter.lock().unwrap().id).unwrap();
        self.svc()
            .create(NewTask {
                project_id: self.project.clone(),
                objective: objective.into(),
                adapter_id,
                issue,
            })
            .await
            .unwrap()
    }

    pub fn state(&self, task: &TaskId) -> TaskState {
        self.store.task(task).unwrap().expect("task row").state
    }

    pub async fn wait_task(&self, task: &TaskId, want: TaskState) {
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
    pub async fn wait_events(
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

    pub async fn wait_session(&self, task: &TaskId, want: SessionState) -> SessionId {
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

    pub fn task_events(&self, task: &TaskId) -> Vec<EventEnvelope> {
        all_events(&self.store)
            .into_iter()
            .filter(|e| e.task_id.as_ref() == Some(task))
            .collect()
    }

    pub fn sessions(&self, task: &TaskId) -> Vec<agentdock_store::SessionRow> {
        self.store.sessions_of(task).unwrap()
    }

    pub fn worktree_of(&self, task: &TaskId) -> PathBuf {
        PathBuf::from(
            self.store
                .task(task)
                .unwrap()
                .unwrap()
                .worktree_path
                .expect("worktree path"),
        )
    }

    /// Waits until the task is in `review` and its first review round is over: a review session
    /// exists and every review session is `closed` / `failed`, then (under the task lock, so a
    /// step 2 that is half done has finished) `reviewer_status` is `None`. Every test that goes
    /// through T23 waits here (P8-3b: the reviewer starts with T23).
    pub async fn wait_review_settled(&self, task: &TaskId) {
        self.wait_task(task, TaskState::Review).await;
        self.wait_events(task, "the review round to end", |_| {
            let rows = self.sessions(task);
            let mut reviewers = rows.iter().filter(|s| s.role == SessionRole::Review);
            reviewers.clone().next().is_some()
                && reviewers.all(|s| matches!(s.state, SessionState::Closed | SessionState::Failed))
        })
        .await;
        let status = self.svc().reviewer_status(task).await.unwrap();
        assert_eq!(status, None, "a reviewer is still registered or open");
    }

    pub async fn no_process_left(&self) {
        let exe = self.exe.clone();
        if !gone_within(Duration::from_secs(60), || image_running(&exe)).await {
            force_kill_image(&exe);
            panic!("an agent process of this test was left running");
        }
    }

    pub fn cleanup(&self) {
        force_kill_image(&self.exe);
    }

    /// Drops the runtime the service ran on (every task, watcher and session runtime of it dies)
    /// and the service: the agent processes end and nothing is written for it, as in a crash.
    pub fn crash(&mut self, rt: tokio::runtime::Runtime) {
        rt.shutdown_timeout(Duration::from_secs(10));
        self.svc = None;
    }

    /// P2-6 recovery on the store, then a new service (as the app does at startup).
    pub fn restart(&mut self, hooks: TaskTestHooks) -> agentdock_store::RecoveryReport {
        let report = self.store.recover(Timestamp::now()).unwrap();
        self.svc = Some(self.build(hooks));
        report
    }

    pub fn untrusted_status_digest(&self, worktree: Option<&Path>) -> String {
        match self.trust.status(&self.src, worktree).unwrap() {
            TrustStatus::NeedsConfirmation { shown_digest, .. } => shown_digest,
            TrustStatus::Trusted => panic!("already trusted"),
        }
    }
}

pub fn confirm_trust(trust: &TrustGate, src: &Path, worktree: Option<&Path>) {
    match trust.status(src, worktree).unwrap() {
        TrustStatus::NeedsConfirmation { shown_digest, .. } => {
            trust.confirm(src, worktree, &shown_digest).unwrap();
        }
        TrustStatus::Trusted => {}
    }
}

// ---- event helpers ----------------------------------------------------------------------------

/// `(seq, type, actor, from, to, trigger)` of each event, for failure messages.
pub fn summary(evs: &[EventEnvelope]) -> Vec<String> {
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

pub fn is_task_change(e: &EventEnvelope) -> bool {
    e.event_type.as_str() == "task.state_changed"
}

pub fn is_session_change(e: &EventEnvelope) -> bool {
    e.event_type.as_str() == "session.state_changed"
}

/// `(from, to, trigger, actor)` of every `task.state_changed`.
pub fn task_changes(evs: &[EventEnvelope]) -> Vec<(String, String, String, String)> {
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

pub fn tc(from: &str, to: &str, trigger: &str, actor: &str) -> (String, String, String, String) {
    (from.into(), to.into(), trigger.into(), actor.into())
}

pub fn find(evs: &[EventEnvelope], f: impl Fn(&EventEnvelope) -> bool) -> Option<&EventEnvelope> {
    evs.iter().find(|e| f(e))
}

pub fn task_change_to<'a>(evs: &'a [EventEnvelope], to: &str) -> Option<&'a EventEnvelope> {
    find(evs, |e| is_task_change(e) && e.payload["to"] == to)
}

pub fn session_change<'a>(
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

pub fn prompts(evs: &[EventEnvelope]) -> Vec<&EventEnvelope> {
    evs.iter()
        .filter(|e| e.event_type.as_str() == "session.prompt_submitted")
        .collect()
}

pub fn prompt_text(e: &EventEnvelope) -> String {
    e.payload["content"]["text"]
        .as_str()
        .unwrap_or("")
        .to_owned()
}

pub fn issue() -> IssueRow {
    IssueRow {
        number: 7,
        title: "Parser crash".into(),
        url: "https://github.com/o/r/issues/7".into(),
    }
}

/// `agentdock-test-check` (P6-1a), built once per test process.
pub fn check_helper() -> PathBuf {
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
pub fn check_def(name: &str, args: &[&str]) -> serde_json::Value {
    serde_json::json!({ "name": name, "program": check_helper(), "args": args, "timeout_secs": 120 })
}

impl Fx {
    /// `<app data>/checks.json` with `defs` for the project.
    pub fn write_checks(&self, defs: &[serde_json::Value]) {
        let file = serde_json::json!({ "version": 1, "projects": { self.project.as_str(): defs } });
        std::fs::write(self.app_data.join("checks.json"), file.to_string()).unwrap();
    }

    /// A task in `running` whose implementation session is idle after the warm-up turn.
    pub async fn running_idle(&self, objective: &str) -> (TaskId, SessionId) {
        let task = self.create(objective).await;
        self.wait_task(&task, TaskState::Running).await;
        self.wait_events(&task, "the first prompt", |evs| !prompts(evs).is_empty())
            .await;
        let session = self.wait_session(&task, SessionState::Idle).await;
        (task, session)
    }
}
