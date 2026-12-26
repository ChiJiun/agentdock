//! P7-2a §6 `publish_push.rs`: `PublishService::commit` / `push` / `reconcile` with a temp store,
//! a source repository, its P5-2 task worktree and a local bare `origin`. The task is advanced to
//! `pr` with fixture-01-style events (commit in `running`, the clean checkpoint written on entering
//! `verifying`, one `passed` local check, `review`, `pr`); approvals go through P4-3a
//! `resolve_by_user`. Every store is replayed through the projector again (`assert_replays`).
//!
//! The wrapper refuses local remotes, so `origin` is `https://agentdock.invalid/<key>`, which the
//! isolated **global** git config (trusted by the wrapper) rewrites to a test-only remote helper
//! connecting to the bare repository's `receive-pack` / `upload-pack` (see `git_write.rs` in
//! agentdock-integrations). Where `origin` has to be a github.com repository it is
//! `git@github.com:o/<key>.git`, and the global `core.sshCommand` is a script that connects to the
//! same local bare repository. No push ever leaves the machine.

mod common;

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use agentdock_core::payload::check::CheckFinishState;
use agentdock_core::payload::common::Failure;
use agentdock_core::payload::operation::{OperationTarget, OutcomeUnknownCause, ReconcileFinding};
use agentdock_core::payload::task::{AutoResumePolicy, CheckpointWorktree};
use agentdock_core::payload::{
    CheckFinishedPayload, CheckStartedPayload, OperationOutcomeUnknownPayload,
    TaskCheckpointRecordedPayload, TaskCreatedPayload,
};
use agentdock_core::redact::Redactor;
use agentdock_core::{
    ActorKind, ApprovalReturnState, AuthorityId, CheckId, CheckOrigin, CheckpointId, EventBody,
    EventEnvelope, GitSha, OperationId, OperationKind, OperationState, ProjectId,
    ReconcileStrategy, TaskId, TaskState, TaskTrigger, Timestamp,
};
use agentdock_integrations::git::write::{RangeFile, WriteError};
use agentdock_integrations::git::Git;
use agentdock_integrations::worktree::{WorktreeManager, WorktreePlan};
use agentdock_orchestrator::publish::{CommitPoint, EffectHook, EffectPoint};
use agentdock_orchestrator::{
    ApprovalService, EffectOutcome, GuardError, OperationRequest, PublishError, PublishService,
    SystemClock, UserDecision, DEFAULT_ACP_TTL,
};
use agentdock_policy::path_scope::WorkspaceScope;
use agentdock_policy::PolicyFile;
use agentdock_store::{Error as StoreError, OpenOptions, Store};
use common::task_fx::add_worktree;
use common::{
    all_events, append_to, assert_replays, migrate_own_db, path_dirs, seed_db, task_change,
    write_exec_script, TempDir,
};
use serde_json::json;
use tokio::sync::Notify;

const HELPER_URL: &str = "https://agentdock.invalid/";
/// In the test HOME, included by its global config only for repositories below a directory whose
/// name contains this: git of a parallel test never opens the file while its test writes it (git
/// for Windows fails with "Permission denied" when it meets a file being replaced).
const REPOINTED: &str = "repointed insteadOf";
const TOKEN: &str = "ghp_000000000000000000000000000000000000";
/// Bound on waits; generous because a loaded Windows host can take seconds per git call.
const LONG: Duration = Duration::from_secs(300);
const CHILD_DIR: &str = "AGENTDOCK_P72A_CRASH_DIR";
const CHILD_TASK: &str = "AGENTDOCK_P72A_CRASH_TASK";
const CHILD_PROJECT: &str = "AGENTDOCK_P72A_CRASH_PROJECT";
const HOME_VAR: &str = "AGENTDOCK_P72A_GIT_HOME";

// ---- isolated git configuration and the local remote helper ---------------------------------

/// The private HOME shared by the fixtures alive at the same time; removed when the last one is
/// dropped (retrying while a git or helper process that just exited still holds a file). A crash
/// child reuses its parent's and never removes it.
struct Home {
    dir: PathBuf,
    bin: PathBuf,
    owned: bool,
}

impl Drop for Home {
    fn drop(&mut self) {
        if self.owned {
            remove_dir_retrying(&self.dir);
        }
    }
}

fn remove_dir_retrying(dir: &Path) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while dir.exists() && std::fs::remove_dir_all(dir).is_err() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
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
/// A crash child inherits HOME, PATH and `HOME_VAR` from its parent.
fn home() -> Arc<Home> {
    let mut slot = HOME.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(home) = slot.upgrade() {
        return home;
    }
    if std::env::var_os(CHILD_DIR).is_some() {
        let dir = PathBuf::from(std::env::var_os(HOME_VAR).expect("parent HOME"));
        let home = Arc::new(Home {
            bin: dir.join("bin"),
            dir,
            owned: false,
        });
        *slot = Arc::downgrade(&home);
        return home;
    }
    let original = ORIGINAL_PATH.get_or_init(|| std::env::var_os("PATH").unwrap_or_default());
    // `Home::drop` removes it (with a longer retry than `TempDir`'s).
    let tmp = TempDir::new("home");
    let dir = dunce::canonicalize(tmp.path()).unwrap();
    std::mem::forget(tmp);
    let bin = dir.join("bin");
    std::fs::create_dir_all(bin.join("remotes")).unwrap();
    let global = dir.join(".gitconfig");
    let ssh = bin.join("local-ssh");
    std::fs::write(
        &global,
        format!(
            "[user]\n\tname = t\n\temail = t@example.invalid\n[commit]\n\tgpgsign = false\n\
             [url \"agentdocktest::\"]\n\tinsteadOf = {HELPER_URL}\n\
             [core]\n\tsshCommand = \"sh '{}'\"\n[ssh]\n\tvariant = simple\n\
             [includeIf \"gitdir:*{REPOINTED}*/\"]\n\tpath = \"{REPOINTED}.gitconfig\"\n",
            fwd(&ssh)
        ),
    )
    .unwrap();
    // `<user@host> "git-receive-pack '<owner>/<key>.git'"`.
    write_exec_script(
        &ssh,
        &format!(
            "#!/bin/sh\neval \"set -- $2\"\nkey=${{2##*/}}\n\
             dir=$(cat \"{}/${{key%.git}}\") || exit 1\n\
             unset GIT_DIR GIT_COMMON_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_CEILING_DIRECTORIES\n\
             exec git \"${{1#git-}}\" \"$dir\"\n",
            fwd(&bin.join("remotes"))
        ),
    );
    let helper = bin.join("git-remote-agentdocktest");
    write_exec_script(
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
    std::env::set_var(HOME_VAR, &dir);
    let mut dirs = vec![bin.clone()];
    dirs.extend(std::env::split_paths(original));
    std::env::set_var("PATH", std::env::join_paths(dirs).unwrap());
    let home = Arc::new(Home {
        dir,
        bin,
        owned: true,
    });
    *slot = Arc::downgrade(&home);
    home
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

// ---- fixture ----------------------------------------------------------------------------------

/// A new bare repository and the key that names it in both kinds of URL.
fn register_bare(home: &Home, bare: &Path) -> String {
    static N: AtomicU32 = AtomicU32::new(0);
    plain(
        bare.parent().unwrap(),
        &["init", "-q", "--bare", &fwd(bare)],
    );
    plain(bare, &["config", "core.logAllRefUpdates", "true"]);
    // No key is a prefix of another one: `insteadOf` matches prefixes.
    let n = N.fetch_add(1, Ordering::SeqCst);
    let key = format!("p{}-{n}x", std::process::id());
    std::fs::write(home.bin.join("remotes").join(&key), fwd(bare)).unwrap();
    key
}

struct Fx {
    svc: PublishService,
    approvals: Arc<ApprovalService>,
    store: Arc<Store>,
    git: Git,
    mgr: Arc<WorktreeManager>,
    redactor: Arc<Redactor>,
    src: PathBuf,
    project: ProjectId,
    task: TaskId,
    plan: WorktreePlan,
    bare: PathBuf,
    base: PathBuf,
    /// Head `seq` when the test's own steps start.
    mark: u64,
    /// The store is closed before the directory is removed.
    dir: Option<TempDir>,
    /// Last: the shared HOME outlives the repositories.
    home: Arc<Home>,
}

fn open_store(app_data: &Path) -> Store {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match Store::open(OpenOptions {
            path: app_data.join("事件 store.db"),
            authority: AuthorityId::local(),
        }) {
            Ok(store) => return store,
            Err(StoreError::AlreadyOpen) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => panic!("open store: {e:?}"),
        }
    }
}

impl Fx {
    /// Source repository with `origin`, the task worktree, the store and a task in `running`,
    /// with the checkpoint P8-3 writes right after creating the worktree (the push range base).
    async fn new(tag: &str) -> Fx {
        Fx::create(tag, true).await
    }

    async fn create(tag: &str, with_base: bool) -> Fx {
        let home = home();
        let dir = TempDir::new(tag);
        let base = dunce::canonicalize(dir.path()).unwrap();
        let src = base.join("src repo");
        let bare = base.join("origin 遠端.git");
        std::fs::create_dir_all(&src).unwrap();
        let key = register_bare(&home, &bare);
        plain(&src, &["init", "-q", "-b", "main"]);
        std::fs::write(src.join("readme.txt"), "source\n").unwrap();
        plain(&src, &["add", "readme.txt"]);
        plain(&src, &["commit", "-q", "-m", "init"]);
        plain(
            &src,
            &["remote", "add", "origin", &format!("{HELPER_URL}{key}")],
        );
        seed_db(&base.join("app data").join("事件 store.db"));
        let task = TaskId::generate();
        let mut fx = Fx::open(&base, task, ProjectId::generate(), None).await;
        add_worktree(&fx.plan);
        fx.dir = Some(dir);
        let created = EventBody::TaskCreated(TaskCreatedPayload {
            objective: "P7-2a publish".into(),
            state: TaskState::Queued,
            issue_url: None,
            branch: Some(fx.plan.branch.clone()),
            worktree_path: Some(fx.plan.path.to_string_lossy().into_owned()),
            adapter_id: None,
            auto_resume_policy: AutoResumePolicy {
                on_quota_reset: false,
                on_rate_limit: false,
            },
        });
        fx.append(ActorKind::User, created);
        fx.move_to(
            TaskState::Queued,
            TaskState::Preparing,
            TaskTrigger::Scheduled,
        );
        fx.move_to(
            TaskState::Preparing,
            TaskState::Running,
            TaskTrigger::SessionReady,
        );
        if with_base {
            let start = plain(&fx.plan.path, &["rev-parse", "HEAD"]);
            fx.append(
                ActorKind::Orchestrator,
                EventBody::TaskCheckpointRecorded(TaskCheckpointRecordedPayload {
                    checkpoint_id: CheckpointId::generate(),
                    phase: TaskState::Running,
                    through_seq: fx.head(),
                    worktree: Some(CheckpointWorktree {
                        head_sha: GitSha::parse(&start).unwrap(),
                        branch: fx.plan.branch.clone(),
                        dirty: false,
                        diff_sha256: None,
                    }),
                    open_operation_ids: vec![],
                    pending_approval_ids: vec![],
                }),
            );
        }
        fx.mark = fx.head();
        fx
    }

    /// Services over an existing directory (also the crash child's and the parent's after it).
    async fn open(base: &Path, task: TaskId, project: ProjectId, policy: Option<PolicyFile>) -> Fx {
        let home = home();
        let src = base.join("src repo");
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
        let plan = mgr.plan(src.to_str().unwrap(), &task).await.unwrap();
        let store = Arc::new(open_store(&app_data));
        let mut approvals = ApprovalService::new(
            store.clone(),
            app_data.join("policy.json"),
            Arc::new(SystemClock),
            DEFAULT_ACP_TTL,
        );
        if let Some(file) = policy {
            approvals = approvals.with_unchecked_policy_for_tests(file);
        }
        let approvals = Arc::new(approvals);
        let mut fx = Fx {
            svc: PublishService::new(
                store.clone(),
                approvals.clone(),
                mgr.clone(),
                git.clone(),
                redactor.clone(),
                Arc::new(|_| None),
            ),
            approvals,
            mark: store.head_seq(&AuthorityId::local()).unwrap(),
            store,
            git,
            mgr,
            redactor,
            src,
            project,
            task,
            plan,
            bare: base.join("origin 遠端.git"),
            base: base.to_path_buf(),
            dir: None,
            home,
        };
        fx.svc = fx.service();
        fx
    }

    /// A new `PublishService` over the fixture's store, approvals, worktrees and git.
    fn service(&self) -> PublishService {
        let (owner, repo) = (
            self.project.clone(),
            self.src.to_string_lossy().into_owned(),
        );
        PublishService::new(
            self.store.clone(),
            self.approvals.clone(),
            self.mgr.clone(),
            self.git.clone(),
            self.redactor.clone(),
            Arc::new(move |p: &ProjectId| (*p == owner).then(|| repo.clone())),
        )
    }

    fn head(&self) -> u64 {
        self.store.head_seq(&AuthorityId::local()).unwrap()
    }

    fn append(&self, actor: ActorKind, body: EventBody) {
        append_to(
            &self.store,
            &self.project,
            &self.task,
            None,
            actor,
            vec![body],
        )
        .unwrap();
    }

    fn move_to(&self, from: TaskState, to: TaskState, trigger: TaskTrigger) {
        let actor = if to == TaskState::Pr {
            ActorKind::User
        } else {
            ActorKind::Orchestrator
        };
        self.append(
            actor,
            EventBody::TaskStateChanged(task_change(from, to, trigger)),
        );
    }

    fn check(&self, state: CheckFinishState) {
        let check_id = CheckId::generate();
        self.append(
            ActorKind::Orchestrator,
            EventBody::CheckStarted(CheckStartedPayload {
                check_id: check_id.clone(),
                name: "unit".into(),
                origin: CheckOrigin::Local,
                command: Some(vec!["cargo".into(), "test".into()]),
                cwd: Some(".".into()),
                external_url: None,
            }),
        );
        self.append(
            ActorKind::Orchestrator,
            EventBody::CheckFinished(CheckFinishedPayload {
                check_id,
                state,
                exit_code: Some(i64::from(state != CheckFinishState::Passed)),
                duration_ms: Some(10),
                artifact: None,
            }),
        );
    }

    fn worktree_file(&self, name: &str, text: &str) {
        std::fs::write(self.plan.path.join(name), text).unwrap();
    }

    /// Commit in `running`, T13, the clean `verifying` checkpoint, one passed local check, T23,
    /// T28. Returns the tested HEAD.
    async fn advance_to_pr(&mut self) -> String {
        self.worktree_file("功能 file.txt", "feature\n");
        let head = self
            .svc
            .commit(&self.task, "功能：新增")
            .await
            .unwrap()
            .head_sha;
        self.move_to(
            TaskState::Running,
            TaskState::Verifying,
            TaskTrigger::ImplementationDone,
        );
        self.append(
            ActorKind::Orchestrator,
            EventBody::TaskCheckpointRecorded(TaskCheckpointRecordedPayload {
                checkpoint_id: CheckpointId::generate(),
                phase: TaskState::Verifying,
                through_seq: self.head(),
                worktree: Some(CheckpointWorktree {
                    head_sha: GitSha::parse(&head).unwrap(),
                    branch: self.plan.branch.clone(),
                    dirty: false,
                    diff_sha256: None,
                }),
                open_operation_ids: vec![],
                pending_approval_ids: vec![],
            }),
        );
        self.check(CheckFinishState::Passed);
        self.move_to(
            TaskState::Verifying,
            TaskState::Review,
            TaskTrigger::ChecksPassed,
        );
        self.move_to(TaskState::Review, TaskState::Pr, TaskTrigger::ReviewPassed);
        self.mark = self.head();
        head
    }

    /// Like `advance_to_pr`, but HEAD moved while `verifying` and the user's rerun recorded a
    /// second `verifying` checkpoint of the same round: two commits, then T13, a checkpoint at
    /// `first_checkpoint`, one at `second_checkpoint` (each `false` = the first commit, `true` =
    /// the second), a passed check, T23, T28. Returns (first commit, second commit = HEAD).
    async fn advance_to_pr_with_two_checkpoints(
        &mut self,
        first_checkpoint: bool,
        second_checkpoint: bool,
    ) -> (String, String) {
        self.worktree_file("one.txt", "one\n");
        let a = self.svc.commit(&self.task, "one").await.unwrap().head_sha;
        self.worktree_file("two.txt", "two\n");
        let b = self.svc.commit(&self.task, "two").await.unwrap().head_sha;
        self.move_to(
            TaskState::Running,
            TaskState::Verifying,
            TaskTrigger::ImplementationDone,
        );
        for at_second in [first_checkpoint, second_checkpoint] {
            let sha = if at_second { &b } else { &a };
            self.append(
                ActorKind::Orchestrator,
                EventBody::TaskCheckpointRecorded(TaskCheckpointRecordedPayload {
                    checkpoint_id: CheckpointId::generate(),
                    phase: TaskState::Verifying,
                    through_seq: self.head(),
                    worktree: Some(CheckpointWorktree {
                        head_sha: GitSha::parse(sha).unwrap(),
                        branch: self.plan.branch.clone(),
                        dirty: false,
                        diff_sha256: None,
                    }),
                    open_operation_ids: vec![],
                    pending_approval_ids: vec![],
                }),
            );
        }
        self.check(CheckFinishState::Passed);
        self.move_to(
            TaskState::Verifying,
            TaskState::Review,
            TaskTrigger::ChecksPassed,
        );
        self.move_to(TaskState::Review, TaskState::Pr, TaskTrigger::ReviewPassed);
        self.mark = self.head();
        (a, b)
    }

    fn new_events(&self) -> Vec<EventEnvelope> {
        all_events(&self.store)
            .into_iter()
            .filter(|e| e.seq > self.mark)
            .collect()
    }

    /// Another remote repository, which nobody approved, and its key.
    fn other_remote(&self) -> (PathBuf, String) {
        let bare = self.base.join("other 遠端.git");
        let key = register_bare(&self.home, &bare);
        (bare, key)
    }

    fn origin_url(&self) -> String {
        plain(&self.src, &["config", "remote.origin.url"])
    }

    fn set_origin(&self, url: &str) {
        plain(&self.src, &["remote", "set-url", "origin", url]);
    }

    /// The same repository under a github.com address. Returns `owner/name`.
    fn github_origin(&self) -> String {
        let url = self.origin_url();
        let slug = format!("o/{}", url.strip_prefix(HELPER_URL).unwrap());
        self.set_origin(&format!("git@github.com:{slug}.git"));
        slug
    }

    fn bare_ref(&self) -> Option<String> {
        self.ref_in(&self.bare)
    }

    fn ref_in(&self, bare: &Path) -> Option<String> {
        let out = Command::new(git_exe())
            .arg("-C")
            .arg(bare)
            .args(["rev-parse", "--verify", "-q"])
            .arg(format!("refs/heads/{}", self.plan.branch))
            .output()
            .unwrap();
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }

    /// Lines of the bare repository's reflog for the task branch (0 when it has none).
    fn bare_reflog_entries(&self) -> usize {
        let log = self
            .bare
            .join("logs")
            .join("refs")
            .join("heads")
            .join(&self.plan.branch);
        std::fs::read_to_string(log)
            .map(|s| s.lines().count())
            .unwrap_or(0)
    }

    fn ops(&self) -> Vec<agentdock_store::OperationRow> {
        self.store.operations_of(&self.task).unwrap()
    }

    /// `svc.push` in its own task; the test decides the approval meanwhile.
    fn spawn_push(
        &self,
        svc: PublishService,
    ) -> tokio::task::JoinHandle<Result<String, PublishError>> {
        let task = self.task.clone();
        tokio::spawn(async move { svc.push(&task).await })
    }

    async fn decide(&self, decision: UserDecision) {
        let deadline = Instant::now() + LONG;
        let p = loop {
            if let Some(p) = self.approvals.pending(&self.task).await.unwrap().pop() {
                break p;
            }
            assert!(Instant::now() < deadline, "no approval was requested");
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        self.approvals
            .resolve_by_user(
                &self.task,
                &p.approval_id,
                decision,
                &p.operation_fingerprint,
            )
            .await
            .unwrap();
    }

    /// A push expected to be refused before any approval is requested: bounded, so a gate that
    /// wrongly lets it through fails the test instead of waiting for an approval forever.
    async fn refused_push(&self) -> Result<String, PublishError> {
        tokio::time::timeout(LONG, self.service().push(&self.task))
            .await
            .expect("refused without asking for approval")
    }

    /// One push the user approves, with `svc`.
    async fn approved_push(&self, svc: PublishService) -> Result<String, PublishError> {
        let h = self.spawn_push(svc);
        self.decide(UserDecision::Approve).await;
        tokio::time::timeout(LONG, h).await.unwrap().unwrap()
    }
}

fn ty(e: &EventEnvelope) -> &str {
    e.event_type.as_str()
}

fn shape(evs: &[EventEnvelope]) -> Vec<(String, ActorKind)> {
    evs.iter()
        .map(|e| {
            let name = if ty(e) == "task.state_changed" {
                format!(
                    "task {}->{}",
                    e.payload["from"].as_str().unwrap(),
                    e.payload["to"].as_str().unwrap()
                )
            } else {
                ty(e).to_owned()
            };
            (name, e.actor.kind)
        })
        .collect()
}

fn of_type<'a>(evs: &'a [EventEnvelope], t: &str) -> Vec<&'a EventEnvelope> {
    evs.iter().filter(|e| ty(e) == t).collect()
}

fn s(name: &str, actor: ActorKind) -> (String, ActorKind) {
    (name.to_owned(), actor)
}

// ---- tests ------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn push_event_order_matches_fixture_01() {
    let mut fx = Fx::new("order").await;
    let head = fx.advance_to_pr().await;
    let pushed = fx.approved_push(fx.service()).await.unwrap();
    assert_eq!(pushed, head);
    assert_eq!(fx.bare_ref().as_deref(), Some(head.as_str()));
    let evs = fx.new_events();
    use ActorKind::*;
    assert_eq!(
        shape(&evs),
        vec![
            s("task.checkpoint_recorded", Orchestrator),
            s("operation.recorded", Orchestrator),
            s("approval.requested", Policy),
            s("task pr->awaiting_approval", Policy),
            s("approval.resolved", User),
            s("task awaiting_approval->pr", User),
            s("operation.started", Orchestrator),
            s("operation.succeeded", Integration),
        ]
    );
    assert_eq!(evs[0].payload["phase"], "pr");
    assert_eq!(evs[0].payload["worktree"]["head_sha"], head.as_str());
    assert_eq!(evs[0].payload["worktree"]["dirty"], false);
    let target = &evs[1].payload["target"];
    assert_eq!(evs[1].payload["kind"], "git_push");
    assert_eq!(target["remote"], "origin");
    assert_eq!(target["ref"], format!("refs/heads/{}", fx.plan.branch));
    assert_eq!(target["expected_sha"], head.as_str());
    assert_eq!(evs[1].payload["reconcile_strategy"], "remote_ref_compare");
    assert_eq!(evs[2].payload["return_state"], "pr");
    assert_eq!(evs[7].payload["result"]["remote_sha"], head.as_str());
    assert_eq!(fx.bare_reflog_entries(), 1);
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread")]
async fn denied_push_never_runs() {
    let mut fx = Fx::new("denied").await;
    fx.advance_to_pr().await;
    let h = fx.spawn_push(fx.service());
    fx.decide(UserDecision::Deny).await;
    let r = tokio::time::timeout(LONG, h).await.unwrap().unwrap();
    assert!(
        matches!(r, Err(PublishError::Guard(GuardError::Denied))),
        "{r:?}"
    );
    let evs = fx.new_events();
    assert_eq!(of_type(&evs, "operation.abandoned").len(), 1);
    assert!(of_type(&evs, "operation.started").is_empty());
    assert_eq!(fx.bare_ref(), None, "nothing was pushed");
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread")]
async fn dirty_worktree_refused() {
    let mut fx = Fx::new("dirty").await;
    fx.advance_to_pr().await;
    fx.worktree_file("uncommitted.txt", "x\n");
    let r = fx.refused_push().await;
    assert!(matches!(r, Err(PublishError::Dirty)), "{r:?}");
    assert!(fx.new_events().is_empty(), "no events");
    assert_eq!(fx.bare_ref(), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn untested_commit_refused() {
    let mut fx = Fx::new("untested").await;
    let tested = fx.advance_to_pr().await;
    fx.worktree_file("later.txt", "after the checks\n");
    let later = fx.svc.commit(&fx.task, "after checks").await.unwrap();
    assert_ne!(later.head_sha, tested);
    fx.mark = fx.head();
    let r = fx.refused_push().await;
    assert!(matches!(r, Err(PublishError::UntestedCommit)), "{r:?}");
    assert!(of_type(&fx.new_events(), "operation.recorded").is_empty());
    assert!(fx.new_events().is_empty());
    assert_eq!(fx.bare_ref(), None);
    assert_replays(&fx.store);
}

/// The tested commit is the latest `verifying` checkpoint of the round (a rerun after HEAD moved
/// writes a second one): at HEAD → pushed; an older one at HEAD's parent is not enough.
#[tokio::test(flavor = "multi_thread")]
async fn latest_verifying_checkpoint_is_the_tested_commit() {
    let mut fx = Fx::new("two-checkpoints").await;
    let (_, head) = fx.advance_to_pr_with_two_checkpoints(false, true).await;
    fx.approved_push(fx.service()).await.unwrap();
    assert_eq!(fx.bare_ref().as_deref(), Some(head.as_str()));
    assert_replays(&fx.store);

    let mut stale = Fx::new("two-checkpoints-stale").await;
    stale.advance_to_pr_with_two_checkpoints(true, false).await;
    let r = stale.refused_push().await;
    assert!(matches!(r, Err(PublishError::UntestedCommit)), "{r:?}");
    assert_eq!(stale.bare_ref(), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_check_refused() {
    let mut fx = Fx::new("failed-check").await;
    fx.advance_to_pr().await;
    fx.check(CheckFinishState::Failed);
    fx.mark = fx.head();
    let r = fx.refused_push().await;
    assert!(matches!(r, Err(PublishError::UntestedCommit)), "{r:?}");
    assert!(fx.new_events().is_empty());
    assert_eq!(fx.bare_ref(), None);
}

/// The tested-commit gate reads the latest run of each local check name, like the projector's
/// `local_checks` fact: a passed rerun after the failed one is tested again.
#[tokio::test(flavor = "multi_thread")]
async fn passed_rerun_after_failed_check_is_pushed() {
    let mut fx = Fx::new("rerun-check").await;
    let head = fx.advance_to_pr().await;
    fx.check(CheckFinishState::Failed);
    fx.check(CheckFinishState::Passed);
    fx.mark = fx.head();
    fx.approved_push(fx.service()).await.unwrap();
    assert_eq!(fx.bare_ref().as_deref(), Some(head.as_str()));
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_state_refused() {
    let fx = Fx::new("wrong-state").await;
    let r = fx.refused_push().await;
    assert!(
        matches!(&r, Err(PublishError::WrongState(state, "pr")) if state == "running"),
        "{r:?}"
    );
    assert!(fx.new_events().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn same_push_twice_does_not_duplicate() {
    let mut fx = Fx::new("twice").await;
    let head = fx.advance_to_pr().await;
    fx.approved_push(fx.service()).await.unwrap();
    let after_first = fx.head();
    let r = fx.refused_push().await;
    assert!(
        matches!(&r, Err(PublishError::AlreadyDone { remote_sha }) if *remote_sha == head),
        "{r:?}"
    );
    assert_eq!(fx.head(), after_first, "no new events");
    assert_eq!(of_type(&fx.new_events(), "operation.recorded").len(), 1);
    assert_eq!(fx.bare_reflog_entries(), 1);
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread")]
async fn push_timeout_is_outcome_unknown() {
    let mut fx = Fx::new("timeout").await;
    fx.advance_to_pr().await;
    let svc = fx
        .service()
        .with_push_timeout_for_tests(Duration::from_millis(1));
    let r = fx.approved_push(svc).await;
    assert!(
        matches!(r, Err(PublishError::Guard(GuardError::OutcomeUnknown))),
        "{r:?}"
    );
    let evs = fx.new_events();
    let unknown = of_type(&evs, "operation.outcome_unknown");
    assert_eq!(unknown.len(), 1);
    assert_eq!(unknown[0].payload["cause"], "killed");
    assert!(of_type(&evs, "operation.failed").is_empty(), "never failed");
    let op = fx.ops().pop().unwrap();
    assert_eq!(op.state, OperationState::OutcomeUnknown);
    // A later reconcile decides (read-only).
    let finding = fx.service().reconcile(&op.id).await.unwrap().finding;
    assert_eq!(finding, ReconcileFinding::NotApplied);
    assert_eq!(
        fx.ops().pop().unwrap().state,
        OperationState::ReconciledNotApplied
    );
    assert_eq!(fx.bare_ref(), None);
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread")]
async fn new_push_blocked_while_outcome_unknown() {
    let mut fx = Fx::new("blocked").await;
    fx.advance_to_pr().await;
    let svc = fx
        .service()
        .with_push_timeout_for_tests(Duration::from_millis(1));
    assert!(fx.approved_push(svc).await.is_err());
    let before = fx.head();
    let r = fx.refused_push().await;
    assert!(matches!(r, Err(PublishError::NeedsReconcile)), "{r:?}");
    assert_eq!(fx.head(), before, "nothing written");
    assert_eq!(fx.bare_ref(), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn superseding_push_after_not_applied() {
    let mut fx = Fx::new("supersede").await;
    let head = fx.advance_to_pr().await;
    let svc = fx
        .service()
        .with_push_timeout_for_tests(Duration::from_millis(1));
    assert!(fx.approved_push(svc).await.is_err());
    let first = fx.ops().pop().unwrap().id;
    assert_eq!(
        fx.service().reconcile(&first).await.unwrap().finding,
        ReconcileFinding::NotApplied
    );
    let r = fx.approved_push(fx.service()).await;
    assert_eq!(r.unwrap(), head);
    let evs = fx.new_events();
    let recorded = of_type(&evs, "operation.recorded");
    assert_eq!(recorded.len(), 2);
    assert_eq!(
        recorded[1].payload["supersedes_operation_id"],
        first.as_str()
    );
    assert_eq!(
        of_type(&evs, "approval.requested").len(),
        2,
        "a new approval"
    );
    assert_eq!(fx.bare_ref().as_deref(), Some(head.as_str()));
    assert_eq!(fx.bare_reflog_entries(), 1);
    assert_replays(&fx.store);
}

/// A running or undecided push of another HEAD (other idempotency key) still blocks: it may land
/// later.
#[tokio::test(flavor = "multi_thread")]
async fn undecided_push_of_other_head_blocks() {
    let mut fx = Fx::new("other head").await;
    fx.advance_to_pr().await;
    let other = "2".repeat(40);
    let branch = fx.plan.branch.clone();
    // Rule 9: a checkpoint before the simulated push's `operation.started`.
    fx.append(
        ActorKind::Orchestrator,
        EventBody::TaskCheckpointRecorded(TaskCheckpointRecordedPayload {
            checkpoint_id: CheckpointId::generate(),
            phase: TaskState::Pr,
            through_seq: fx.head(),
            worktree: Some(CheckpointWorktree {
                head_sha: GitSha::parse(&other).unwrap(),
                branch: branch.clone(),
                dirty: false,
                diff_sha256: None,
            }),
            open_operation_ids: vec![],
            pending_approval_ids: vec![],
        }),
    );
    let req = OperationRequest {
        task_id: fx.task.clone(),
        kind: OperationKind::GitPush,
        target: json!({
            "description": format!("push {branch} to origin"),
            "remote": "origin",
            "ref": format!("refs/heads/{branch}"),
            "expected_sha": other,
        }),
        reconcile_strategy: ReconcileStrategy::RemoteRefCompare,
        return_state: Some(ApprovalReturnState::Pr),
        supersedes_operation_id: None,
    };
    let approvals = Arc::clone(&fx.approvals);
    let (reached, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (r2, l2) = (Arc::clone(&reached), Arc::clone(&release));
    let h = tokio::spawn(async move {
        approvals
            .execute_guarded(req, move || async move {
                r2.notify_one();
                l2.notified().await;
                EffectOutcome::Unknown {
                    error: "simulated".into(),
                }
            })
            .await
    });
    fx.decide(UserDecision::Approve).await;
    tokio::time::timeout(LONG, reached.notified())
        .await
        .expect("the simulated effect started");
    // While the other HEAD's push runs (`started`).
    let before = fx.head();
    let r = fx.refused_push().await;
    assert!(matches!(r, Err(PublishError::InProgress)), "{r:?}");
    assert_eq!(fx.head(), before, "nothing written");
    release.notify_one();
    let r = tokio::time::timeout(LONG, h).await.unwrap().unwrap();
    assert!(matches!(r, Err(GuardError::OutcomeUnknown)), "{r:?}");
    // After it ended in `outcome_unknown`.
    let before = fx.head();
    let r = fx.refused_push().await;
    assert!(matches!(r, Err(PublishError::NeedsReconcile)), "{r:?}");
    assert_eq!(fx.head(), before, "nothing written");
    assert_eq!(fx.bare_ref(), None);
}

/// A second push while the first one's effect runs: `InProgress`, nothing written.
#[tokio::test(flavor = "multi_thread")]
async fn push_while_another_runs_is_in_progress() {
    let mut fx = Fx::new("in progress").await;
    let head = fx.advance_to_pr().await;
    let (reached, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (r2, l2) = (Arc::clone(&reached), Arc::clone(&release));
    let hook: EffectHook = Arc::new(move |at| {
        let (reached, release) = (Arc::clone(&r2), Arc::clone(&l2));
        Box::pin(async move {
            if at == EffectPoint::BeforePush {
                reached.notify_one();
                release.notified().await;
            }
        })
    });
    let h = fx.spawn_push(fx.service().with_effect_hook_for_tests(hook));
    fx.decide(UserDecision::Approve).await;
    tokio::time::timeout(LONG, reached.notified())
        .await
        .expect("the effect started");
    let before = fx.head();
    let r = fx.refused_push().await;
    assert!(matches!(r, Err(PublishError::InProgress)), "{r:?}");
    assert_eq!(fx.head(), before, "nothing written");
    release.notify_one();
    let r = tokio::time::timeout(LONG, h).await.unwrap().unwrap();
    assert_eq!(r.unwrap(), head);
    assert_eq!(of_type(&fx.new_events(), "operation.recorded").len(), 1);
    assert_eq!(fx.bare_reflog_entries(), 1);
    assert_replays(&fx.store);
}

/// Without an `origin` remote the push is refused before any event.
#[tokio::test(flavor = "multi_thread")]
async fn push_without_origin_is_no_remote() {
    let mut fx = Fx::new("no origin").await;
    fx.advance_to_pr().await;
    plain(&fx.src, &["remote", "rename", "origin", "upstream"]);
    let r = fx.refused_push().await;
    assert!(matches!(r, Err(PublishError::NoRemote)), "{r:?}");
    assert!(fx.new_events().is_empty());
    assert_eq!(fx.bare_ref(), None);
}

/// `remote.origin.mirror=true` turns every refspec push into a fatal error: refused before any
/// event, so no approval is asked for a push that cannot run.
#[tokio::test(flavor = "multi_thread")]
async fn push_to_mirror_remote_is_refused() {
    let mut fx = Fx::new("mirror").await;
    fx.advance_to_pr().await;
    plain(&fx.src, &["config", "remote.origin.mirror", "true"]);
    let r = fx.refused_push().await;
    assert!(matches!(r, Err(PublishError::MirrorRemote)), "{r:?}");
    assert!(fx.new_events().is_empty());
    assert_eq!(fx.bare_ref(), None);
}

/// A sensitive file committed and deleted again inside the push range (base = the task's first
/// worktree checkpoint) is still in the pushed history: refused before any event.
#[tokio::test(flavor = "multi_thread")]
async fn push_with_sensitive_file_in_history_refused() {
    let mut fx = Fx::new("sensitive history").await;
    let wt = fx.plan.path.clone();
    fx.worktree_file(".env", "SECRET=1\n");
    plain(&wt, &["add", "-A"]);
    plain(&wt, &["commit", "-q", "-m", "oops"]);
    let oops = plain(&wt, &["rev-parse", "HEAD"]);
    plain(&wt, &["rm", "-q", ".env"]);
    plain(&wt, &["commit", "-q", "-m", "remove again"]);
    fx.advance_to_pr().await;
    let r = fx.refused_push().await;
    match r {
        Err(PublishError::SensitiveFilesInRange(files)) => {
            let want = RangeFile {
                commit: oops,
                path: ".env".into(),
            };
            assert_eq!(files, vec![want], "the commit that brought it");
        }
        other => panic!("expected SensitiveFilesInRange, got {other:?}"),
    }
    assert!(fx.new_events().is_empty());
    assert_eq!(fx.bare_ref(), None);
}

/// A credential file such as `.npmrc` committed in the push range is refused before any event;
/// there is no per-file approval that lets it through.
#[tokio::test(flavor = "multi_thread")]
async fn push_with_npmrc_in_range_refused() {
    let mut fx = Fx::new("sensitive npmrc").await;
    let wt = fx.plan.path.clone();
    fx.worktree_file(".npmrc", "//registry.npmjs.org/:_authToken=x\n");
    plain(&wt, &["add", "-A"]);
    plain(&wt, &["commit", "-q", "-m", "add npmrc"]);
    fx.advance_to_pr().await;
    let r = fx.refused_push().await;
    match r {
        Err(PublishError::SensitiveFilesInRange(files)) => {
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].path, ".npmrc");
        }
        other => panic!("expected SensitiveFilesInRange, got {other:?}"),
    }
    assert!(fx.new_events().is_empty());
    assert_eq!(fx.bare_ref(), None);
}

/// `origin` pushes somewhere else than `ls-remote` (the effect fallback and `reconcile`) reads.
#[tokio::test(flavor = "multi_thread")]
async fn push_url_differing_from_fetch_url_refused() {
    let mut fx = Fx::new("pushurl").await;
    fx.advance_to_pr().await;
    let other = format!("{HELPER_URL}elsewhere");
    plain(&fx.src, &["remote", "set-url", "--push", "origin", &other]);
    let r = fx.refused_push().await;
    assert!(matches!(r, Err(PublishError::PushUrlDiffers)), "{r:?}");
    assert!(fx.new_events().is_empty());
    assert_eq!(fx.bare_ref(), None);
}

/// The repo config changes while the approval waits (here: right before the push, at the effect
/// hook): the effect reads it again and ends `failed{none}`, no push process started, nothing in
/// the bare repository.
#[tokio::test(flavor = "multi_thread")]
async fn config_changed_after_approval_is_failed_none() {
    let other = format!("{HELPER_URL}elsewhere");
    let cases: [(&str, Vec<String>); 2] = [
        (
            "pushurl",
            vec!["remote", "set-url", "--push", "origin", &other]
                .into_iter()
                .map(str::to_owned)
                .collect(),
        ),
        (
            "mirror",
            ["config", "remote.origin.mirror", "true"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
        ),
    ];
    for (name, args) in cases {
        let mut fx = Fx::new(&format!("toctou {name}")).await;
        fx.advance_to_pr().await;
        let (src, args2) = (fx.src.clone(), args.clone());
        let hook: EffectHook = Arc::new(move |at| {
            let (src, args) = (src.clone(), args2.clone());
            Box::pin(async move {
                if at == EffectPoint::BeforePush {
                    let args: Vec<&str> = args.iter().map(String::as_str).collect();
                    plain(&src, &args);
                }
            })
        });
        let r = fx
            .approved_push(fx.service().with_effect_hook_for_tests(hook))
            .await;
        assert!(
            matches!(r, Err(PublishError::OriginChanged)),
            "{name}: {r:?}"
        );
        let evs = fx.new_events();
        let failed = of_type(&evs, "operation.failed");
        assert_eq!(failed.len(), 1, "{name}");
        let text = failed[0].payload["error"]["message"].as_str().unwrap();
        assert!(text.contains("changed after approval"), "{name}: {text}");
        assert_eq!(failed[0].payload["effect"], "none", "{name}");
        assert!(
            of_type(&evs, "operation.outcome_unknown").is_empty(),
            "{name}"
        );
        assert_eq!(fx.bare_ref(), None, "{name}");
        assert_eq!(fx.bare_reflog_entries(), 0, "{name}");
    }
}

/// Runs plain git in `dir` when the effect reaches `point`.
fn effect_hook_running(point: EffectPoint, dir: &Path, args: &[&str]) -> EffectHook {
    let dir = dir.to_path_buf();
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    Arc::new(move |at| {
        if at == point {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            plain(&dir, &args);
        }
        Box::pin(async {})
    })
}

/// Review #283 round 2: fetch and push URL of `origin` change **together** while the card is open,
/// so `origin` still looks normal, but it is not the repository the user approved.
#[tokio::test(flavor = "multi_thread")]
async fn origin_repointed_after_approval_pushes_nothing() {
    for case in ["set-url", "github set-url", "insteadOf", "removed"] {
        let mut fx = Fx::new(&format!("repointed {case}")).await;
        fx.advance_to_pr().await;
        let (other, key) = fx.other_remote();
        let hook = match case {
            "set-url" => {
                let url = format!("{HELPER_URL}{key}");
                let args = ["remote", "set-url", "origin", &url];
                effect_hook_running(EffectPoint::BeforePush, &fx.src, &args)
            }
            "github set-url" => {
                fx.github_origin();
                let url = format!("git@github.com:o/{key}.git");
                let args = ["remote", "set-url", "origin", &url];
                effect_hook_running(EffectPoint::BeforePush, &fx.src, &args)
            }
            "insteadOf" => {
                // Only the global config changes: `remote.origin.url` stays as it was.
                let rewrite = format!(
                    "[url \"agentdocktest::{key}\"]\n\tinsteadOf = {}\n",
                    fx.origin_url()
                );
                let file = fx.home.dir.join(format!("{REPOINTED}.gitconfig"));
                let hook: EffectHook = Arc::new(move |at| {
                    if at == EffectPoint::BeforePush {
                        std::fs::write(&file, &rewrite).unwrap();
                    }
                    Box::pin(async {})
                });
                hook
            }
            _ => {
                let args = ["remote", "remove", "origin"];
                effect_hook_running(EffectPoint::BeforePush, &fx.src, &args)
            }
        };
        let r = fx
            .approved_push(fx.service().with_effect_hook_for_tests(hook))
            .await;
        assert_eq!(fx.ref_in(&other), None, "{case}: never approved");
        assert_eq!(fx.bare_ref(), None, "{case}");
        assert!(
            matches!(r, Err(PublishError::OriginChanged)),
            "{case}: {r:?}"
        );
        let evs = fx.new_events();
        let failed = of_type(&evs, "operation.failed");
        assert_eq!(failed.len(), 1, "{case}");
        assert_eq!(failed[0].payload["effect"], "none", "{case}");
        for e in &evs {
            let text = serde_json::to_string(e).unwrap();
            assert!(!text.contains("agentdock.invalid"), "{case}: {text}");
            assert!(!text.contains("agentdocktest"), "{case}: {text}");
        }
        assert_replays(&fx.store);
    }
}

/// `origin` changes while git runs. The compare before the push cannot see that, so what is
/// reported afterwards must not be a success: the push may have gone to either repository.
#[tokio::test(flavor = "multi_thread")]
async fn origin_changed_while_the_push_ran_is_unknown() {
    for (case, timeout) in [("pushed", LONG), ("killed", Duration::from_millis(1))] {
        let mut fx = Fx::new(&format!("changed meanwhile {case}")).await;
        let head = fx.advance_to_pr().await;
        let (other, key) = fx.other_remote();
        // The other repository has the very commit `ls-remote` would look for.
        let refspec = format!("{head}:refs/heads/{}", fx.plan.branch);
        plain(&fx.src, &["push", "-q", &fwd(&other), &refspec]);
        let url = format!("{HELPER_URL}{key}");
        let hook = effect_hook_running(
            EffectPoint::AfterPush,
            &fx.src,
            &["remote", "set-url", "origin", &url],
        );
        let svc = fx.service().with_push_timeout_for_tests(timeout);
        let r = fx.approved_push(svc.with_effect_hook_for_tests(hook)).await;
        assert!(
            matches!(r, Err(PublishError::Guard(GuardError::OutcomeUnknown))),
            "{case}: {r:?}"
        );
        assert_eq!(fx.bare_ref().is_some(), case == "pushed", "{case}");
        assert_replays(&fx.store);
    }
}

/// The card names the repository on github.com, from the same reading as the check in the effect.
/// It is no identity field: the fingerprint is the one of a target without it.
#[tokio::test(flavor = "multi_thread")]
async fn the_card_names_the_github_repository() {
    let mut fx = Fx::new("card").await;
    let head = fx.advance_to_pr().await;
    let without = format!("push {} to origin", fx.plan.branch);
    let slug = fx.github_origin();
    fx.approved_push(fx.service()).await.unwrap();
    assert_eq!(fx.bare_ref(), Some(head), "an ordinary push still works");
    let evs = fx.new_events();
    let recorded = &of_type(&evs, "operation.recorded")[0].payload;
    let card = format!("{without} in {slug}");
    assert_eq!(recorded["target"]["description"], card);
    assert_eq!(
        of_type(&evs, "approval.requested")[0].payload["title"],
        card
    );
    let mut target: OperationTarget = serde_json::from_value(recorded["target"].clone()).unwrap();
    target.description = without;
    let key = target.idempotency_key(OperationKind::GitPush);
    assert_eq!(recorded["idempotency_key"], key.as_str());
    assert_replays(&fx.store);

    // Not a supported github.com address: nothing of it is shown.
    for url in [
        format!("https://user:{TOKEN}@github.com/o/r.git"),
        "https://gitlab.example.invalid/o/r.git".to_owned(),
    ] {
        let mut fx = Fx::new("card without").await;
        fx.advance_to_pr().await;
        fx.set_origin(&url);
        let h = fx.spawn_push(fx.service());
        fx.decide(UserDecision::Deny).await;
        let r = tokio::time::timeout(LONG, h).await.unwrap().unwrap();
        assert!(r.is_err());
        let evs = fx.new_events();
        let recorded = &of_type(&evs, "operation.recorded")[0].payload;
        let want = format!("push {} to origin", fx.plan.branch);
        assert_eq!(recorded["target"]["description"], want);
        for e in &evs {
            let text = serde_json::to_string(e).unwrap();
            assert!(!text.contains(TOKEN) && !text.contains("gitlab"), "{text}");
        }
    }
}

/// The outcome of a push is unknown and `origin` names another repository by now: finding nothing
/// there says nothing about the attempt, and `not_applied` would claim it does.
#[tokio::test(flavor = "multi_thread")]
async fn reconcile_push_after_origin_changed_is_undeterminable() {
    use ReconcileFinding::{NotApplied, Undeterminable};
    for (case, want) in [
        ("another repository", Undeterminable),
        ("not on github.com", Undeterminable),
        ("same repository, other spelling", NotApplied),
        // Recorded before the card named the repository, or `origin` was not on github.com.
        ("no repository recorded", NotApplied),
    ] {
        let mut fx = Fx::new("reconcile origin").await;
        fx.advance_to_pr().await;
        let slug = match case {
            "no repository recorded" => String::new(),
            _ => fx.github_origin(),
        };
        let svc = fx
            .service()
            .with_push_timeout_for_tests(Duration::from_millis(1));
        let r = fx.approved_push(svc).await;
        assert!(
            matches!(r, Err(PublishError::Guard(GuardError::OutcomeUnknown))),
            "{case}: {r:?}"
        );
        let (_, key) = fx.other_remote();
        fx.set_origin(&match case {
            "another repository" => format!("git@github.com:o/{key}.git"),
            "not on github.com" | "no repository recorded" => format!("{HELPER_URL}{key}"),
            _ => format!("ssh://git@github.com/{}", slug.replacen('o', "O", 1)),
        });
        let op = fx.ops().pop().unwrap().id;
        let got = fx.service().reconcile(&op).await.unwrap();
        assert_eq!(got.finding, want, "{case}: {}", got.evidence);
        assert!(!got.evidence.contains("agentdock.invalid"), "{case}");
        assert_eq!(fx.bare_ref(), None, "{case}: never pushed again");
        assert_replays(&fx.store);
    }
}

/// The user deletes worktrees by hand. After a cancel or a failure nothing but the lookup can
/// settle the operation, so it must not fail for ever; before it, the folder has to come back.
#[tokio::test(flavor = "multi_thread")]
async fn reconcile_push_of_an_ended_task_without_its_worktree_is_undeterminable() {
    for ended in [TaskState::Cancelled, TaskState::Failed] {
        ended_without_its_worktree(ended).await;
    }
}

async fn ended_without_its_worktree(ended: TaskState) {
    let mut fx = Fx::new("reconcile cancelled").await;
    fx.advance_to_pr().await;
    let svc = fx
        .service()
        .with_push_timeout_for_tests(Duration::from_millis(1));
    let r = fx.approved_push(svc).await;
    assert!(
        matches!(r, Err(PublishError::Guard(GuardError::OutcomeUnknown))),
        "{r:?}"
    );
    let op = fx.ops().pop().unwrap().id;
    let away = fx.base.join("moved away");
    std::fs::rename(&fx.plan.path, &away).unwrap();
    let r = fx.service().reconcile(&op).await;
    assert!(matches!(r, Err(PublishError::WorktreeNotReady)), "{r:?}");
    std::fs::rename(&away, &fx.plan.path).unwrap();
    let (actor, trigger) = match ended {
        TaskState::Failed => (ActorKind::Orchestrator, TaskTrigger::OperationFailed),
        _ => (ActorKind::User, TaskTrigger::UserCancel),
    };
    let mut change = task_change(TaskState::Pr, ended, trigger);
    change.failure = (ended == TaskState::Failed).then(|| Failure {
        code: "operation_failed".into(),
        message: None,
    });
    fx.append(actor, EventBody::TaskStateChanged(change));
    // Not usable for another reason, with the folder still there: the user can repair that.
    let unknown_project = PublishService::new(
        fx.store.clone(),
        fx.approvals.clone(),
        fx.mgr.clone(),
        fx.git.clone(),
        fx.redactor.clone(),
        Arc::new(|_| None),
    );
    let r = unknown_project.reconcile(&op).await;
    assert!(matches!(r, Err(PublishError::WorktreeNotReady)), "{r:?}");
    std::fs::rename(&fx.plan.path, &away).unwrap();
    let got = fx.service().reconcile(&op).await.unwrap();
    assert_eq!(got.finding, ReconcileFinding::Undeterminable);
    assert!(got.evidence.contains("does not exist"), "{}", got.evidence);
    assert_eq!(
        fx.ops().pop().unwrap().state,
        OperationState::ReconciledUndeterminable
    );
    if ended == TaskState::Failed {
        // T47 needs `no_unreconciled_operations`: the task can be retried again.
        let retry = task_change(ended, TaskState::Queued, TaskTrigger::RetryRequested);
        fx.append(ActorKind::User, EventBody::TaskStateChanged(retry));
    }
    assert_replays(&fx.store);
}

/// With its worktree, a cancelled task is looked up like any other.
#[tokio::test(flavor = "multi_thread")]
async fn reconcile_push_of_a_cancelled_task_reads_the_remote() {
    let mut fx = Fx::new("reconcile cancelled remote").await;
    fx.advance_to_pr().await;
    let svc = fx
        .service()
        .with_push_timeout_for_tests(Duration::from_millis(1));
    assert!(fx.approved_push(svc).await.is_err());
    fx.append(
        ActorKind::User,
        EventBody::TaskStateChanged(task_change(
            TaskState::Pr,
            TaskState::Cancelled,
            TaskTrigger::UserCancel,
        )),
    );
    let op = fx.ops().pop().unwrap().id;
    let got = fx.service().reconcile(&op).await.unwrap();
    assert_eq!(got.finding, ReconcileFinding::NotApplied);
    assert_eq!(fx.bare_ref(), None, "never pushed again");
    assert_replays(&fx.store);
}

/// Review #283: the refusal of the remote reaches the caller as what it is, not as a text.
#[tokio::test(flavor = "multi_thread")]
async fn push_the_remote_refuses_says_so() {
    let mut fx = Fx::new("diverged").await;
    fx.advance_to_pr().await;
    let other = plain(&fx.src, &["commit-tree", "HEAD^{tree}", "-m", "other"]);
    let refspec = format!("{other}:refs/heads/{}", fx.plan.branch);
    plain(&fx.src, &["push", "-q", &fwd(&fx.bare), &refspec]);
    let r = fx.approved_push(fx.service()).await;
    assert!(
        matches!(r, Err(PublishError::Write(WriteError::Rejected))),
        "{r:?}"
    );
    let evs = fx.new_events();
    let failed = of_type(&evs, "operation.failed");
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].payload["effect"], "none");
    assert_eq!(
        failed[0].payload["error"]["message"],
        WriteError::Rejected.to_string()
    );
    assert_eq!(fx.bare_ref(), Some(other), "never forced");
    assert_replays(&fx.store);
}

/// The commit reached the remote but the store refuses the result (here: the operation already
/// ended): never "not started", and nothing is pushed again.
#[tokio::test(flavor = "multi_thread")]
async fn done_but_not_recorded_push_says_so() {
    let mut fx = Fx::new("not recorded").await;
    let head = fx.advance_to_pr().await;
    let (store, project, task) = (fx.store.clone(), fx.project.clone(), fx.task.clone());
    let hook: EffectHook = Arc::new(move |at| {
        if at == EffectPoint::AfterPush {
            let op = store.operations_of(&task).unwrap().pop().unwrap().id;
            let ended = EventBody::OperationOutcomeUnknown(OperationOutcomeUnknownPayload {
                operation_id: op,
                cause: OutcomeUnknownCause::Killed,
            });
            let actor = ActorKind::Orchestrator;
            append_to(&store, &project, &task, None, actor, vec![ended]).unwrap();
        }
        Box::pin(async {})
    });
    let r = fx
        .approved_push(fx.service().with_effect_hook_for_tests(hook))
        .await;
    assert!(
        matches!(r, Err(PublishError::Guard(GuardError::NotRecorded(_)))),
        "{r:?}"
    );
    assert_eq!(fx.bare_ref(), Some(head), "the push landed");
    let again = fx.refused_push().await;
    assert!(
        matches!(again, Err(PublishError::NeedsReconcile)),
        "{again:?}"
    );
}

/// No checkpoint with a worktree at all (so no range base): refused before any event. Any later
/// checkpoint with a worktree (also `commit`'s) becomes the base, so this needs a task that
/// reached `pr` without one.
#[tokio::test(flavor = "multi_thread")]
async fn push_without_base_checkpoint_refused() {
    let mut fx = Fx::create("no base", false).await;
    fx.move_to(
        TaskState::Running,
        TaskState::Verifying,
        TaskTrigger::ImplementationDone,
    );
    fx.check(CheckFinishState::Passed);
    fx.move_to(
        TaskState::Verifying,
        TaskState::Review,
        TaskTrigger::ChecksPassed,
    );
    fx.move_to(TaskState::Review, TaskState::Pr, TaskTrigger::ReviewPassed);
    fx.mark = fx.head();
    let r = fx.refused_push().await;
    assert!(matches!(r, Err(PublishError::NoBase)), "{r:?}");
    assert!(fx.new_events().is_empty());
}

/// A detached HEAD (or another branch) in the task worktree: refused before `git commit` runs.
#[tokio::test(flavor = "multi_thread")]
async fn commit_on_detached_head_refused() {
    let fx = Fx::new("detached").await;
    plain(&fx.plan.path, &["checkout", "-q", "--detach"]);
    let head = plain(&fx.plan.path, &["rev-parse", "HEAD"]);
    fx.worktree_file("功能 file.txt", "feature\n");
    let r = fx.svc.commit(&fx.task, "功能：新增").await;
    assert!(matches!(r, Err(PublishError::WorktreeNotReady)), "{r:?}");
    assert_eq!(
        plain(&fx.plan.path, &["rev-parse", "HEAD"]),
        head,
        "no commit"
    );
    assert!(fx.new_events().is_empty());
}

/// `svc` with a commit hook that runs `args` (plain git, in the task worktree) at `at` only.
fn commit_hook_running(fx: &Fx, at: CommitPoint, args: &'static [&'static str]) -> PublishService {
    let wt = fx.plan.path.clone();
    fx.service()
        .with_commit_hook_for_tests(Arc::new(move |p: CommitPoint| {
            if p == at {
                plain(&wt, args);
            }
        }))
}

/// HEAD detached after the worktree probe passed (the probe alone would answer `Orphan`): the
/// branch check before `git commit` refuses it.
#[tokio::test(flavor = "multi_thread")]
async fn commit_after_branch_switch_past_the_probe_refused() {
    let fx = Fx::new("detached late").await;
    let svc = commit_hook_running(
        &fx,
        CommitPoint::AfterProbe,
        &["checkout", "-q", "--detach"],
    );
    let head = plain(&fx.plan.path, &["rev-parse", "HEAD"]);
    fx.worktree_file("功能 file.txt", "feature\n");
    let r = svc.commit(&fx.task, "功能：新增").await;
    assert!(matches!(r, Err(PublishError::WorktreeNotReady)), "{r:?}");
    assert_eq!(
        plain(&fx.plan.path, &["rev-parse", "HEAD"]),
        head,
        "no commit"
    );
    assert!(fx.new_events().is_empty());
}

/// The commit landed on another branch (switched after the branch check): it exists, but it is
/// not the task's, so no checkpoint is written and the real branch is reported.
#[tokio::test(flavor = "multi_thread")]
async fn commit_landing_on_another_branch_has_no_checkpoint() {
    let fx = Fx::new("other branch").await;
    let svc = commit_hook_running(
        &fx,
        CommitPoint::BeforeCommit,
        &["checkout", "-q", "-b", "other"],
    );
    fx.worktree_file("功能 file.txt", "feature\n");
    match svc.commit(&fx.task, "功能：新增").await {
        Err(PublishError::CommittedWithoutCheckpoint { committed, .. }) => {
            assert_eq!(committed.branch, "other");
            assert_eq!(
                committed.head_sha,
                plain(&fx.plan.path, &["rev-parse", "HEAD"])
            );
        }
        other => panic!("expected CommittedWithoutCheckpoint, got {other:?}"),
    }
    assert!(fx.new_events().is_empty(), "no checkpoint");
}

/// `commit_all` refused before `git commit` ran (here: nothing to commit) while someone else
/// moved HEAD: that is not "committed".
#[tokio::test(flavor = "multi_thread")]
async fn refusal_before_git_commit_is_not_reported_as_committed() {
    let fx = Fx::new("moved head").await;
    let svc = commit_hook_running(
        &fx,
        CommitPoint::BeforeCommit,
        &["commit", "-q", "--allow-empty", "-m", "someone else"],
    );
    let r = svc.commit(&fx.task, "功能：新增").await;
    assert!(
        matches!(r, Err(PublishError::Write(WriteError::NothingToCommit))),
        "{r:?}"
    );
    assert!(fx.new_events().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn push_error_text_redacted() {
    let mut fx = Fx::new("redacted").await;
    fx.advance_to_pr().await;
    plain(
        &fx.src,
        &[
            "remote",
            "set-url",
            "origin",
            &format!("https://user:{TOKEN}@127.0.0.1:1/x.git"),
        ],
    );
    let r = fx.approved_push(fx.service()).await;
    // A network failure may have landed: §5 P7-2a step 7 writes `outcome_unknown`, never
    // `failed` (a `failed{none}` would let the next push supersede it unreconciled).
    let err = r.unwrap_err();
    assert!(!err.to_string().contains(TOKEN), "{err}");
    assert!(
        matches!(err, PublishError::Guard(GuardError::OutcomeUnknown)),
        "{err:?}"
    );
    let evs = fx.new_events();
    assert_eq!(of_type(&evs, "operation.outcome_unknown").len(), 1);
    assert!(of_type(&evs, "operation.failed").is_empty(), "never failed");
    for e in all_events(&fx.store) {
        let text = serde_json::to_string(&e).unwrap();
        assert!(!text.contains(TOKEN), "token in {}", ty(&e));
    }
    assert_replays(&fx.store);
}

// ---- crash tests (a child process is killed inside the effect) --------------------------------

/// Killed on drop so a failing test leaves no process behind.
struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Child role: a push the user approves (no policy rule approves `git_push`, P4-7 Q1); at
/// `point` the effect reports and waits until the parent kills this process.
async fn crash_child(point: EffectPoint) {
    let base = PathBuf::from(std::env::var_os(CHILD_DIR).unwrap());
    let task = TaskId::parse(&std::env::var(CHILD_TASK).unwrap()).unwrap();
    let project = ProjectId::parse(&std::env::var(CHILD_PROJECT).unwrap()).unwrap();
    let fx = Fx::open(&base, task, project, None).await;
    let hook: EffectHook = Arc::new(move |at| {
        Box::pin(async move {
            if at == point {
                println!("READY-TO-DIE");
                std::io::stdout().flush().unwrap();
                tokio::time::sleep(Duration::from_secs(120)).await;
            }
        })
    });
    let _ = fx
        .approved_push(fx.service().with_effect_hook_for_tests(hook))
        .await;
}

/// Parent role: runs the child (test `name`) to its effect point, kills it, recovers (P2-6) and reconciles.
async fn crash_and_reconcile(name: &str) -> (Fx, ReconcileFinding) {
    migrate_own_db();
    let mut fx = Fx::new(name).await;
    fx.advance_to_pr().await;
    let dir = fx.dir.take().unwrap();
    let (base, task, project) = (fx.base.clone(), fx.task.clone(), fx.project.clone());
    // Keeps the HOME (helper, remotes map) for the child and the parent's reopened fixture.
    let home = Arc::clone(&fx.home);
    drop(fx);
    let mut child = KillOnDrop(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture", "--test-threads=1"])
            .env(CHILD_DIR, &base)
            .env(HOME_VAR, &home.dir)
            .env(CHILD_TASK, task.as_str())
            .env(CHILD_PROJECT, project.as_str())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    let mut out = BufReader::new(child.0.stdout.take().unwrap());
    let mut line = String::new();
    let mut ready = false;
    while out.read_line(&mut line).unwrap() > 0 {
        // libtest prints the test name on the same line: `test <name> ... READY-TO-DIE`.
        if line.trim_end().ends_with("READY-TO-DIE") {
            ready = true;
            break;
        }
        line.clear();
    }
    assert!(ready, "the child did not reach the effect");
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    drop(child);

    let mut fx = Fx::open(&base, task, project, None).await;
    fx.dir = Some(dir);
    fx.store.recover(Timestamp::now()).unwrap();
    let evs = all_events(&fx.store);
    let unknown = of_type(&evs, "operation.outcome_unknown");
    assert_eq!(unknown.len(), 1);
    assert_eq!(unknown[0].payload["cause"], "host_crash");
    assert_eq!(of_type(&evs, "operation.started").len(), 1);
    let op: OperationId = fx.ops().pop().unwrap().id;
    let finding = fx.service().reconcile(&op).await.unwrap().finding;
    let evs = all_events(&fx.store);
    let reconciled = of_type(&evs, "operation.reconciled");
    assert_eq!(reconciled.len(), 1);
    assert_eq!(reconciled[0].actor.kind, ActorKind::Integration);
    assert_eq!(of_type(&evs, "operation.started").len(), 1, "never re-run");
    (fx, finding)
}

#[tokio::test(flavor = "multi_thread")]
async fn crash_after_started_then_reconcile_applied() {
    if std::env::var_os(CHILD_DIR).is_some() {
        return crash_child(EffectPoint::AfterPush).await;
    }
    let (fx, finding) = crash_and_reconcile("crash_after_started_then_reconcile_applied").await;
    assert_eq!(finding, ReconcileFinding::Applied);
    assert_eq!(
        fx.ops().pop().unwrap().state,
        OperationState::ReconciledApplied
    );
    assert_eq!(fx.bare_reflog_entries(), 1, "pushed exactly once");
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread")]
async fn crash_before_push_reconcile_not_applied() {
    if std::env::var_os(CHILD_DIR).is_some() {
        return crash_child(EffectPoint::BeforePush).await;
    }
    let (fx, finding) = crash_and_reconcile("crash_before_push_reconcile_not_applied").await;
    assert_eq!(finding, ReconcileFinding::NotApplied);
    assert_eq!(fx.bare_ref(), None, "no automatic re-push");
    assert_eq!(fx.bare_reflog_entries(), 0);
    assert_replays(&fx.store);
}
