//! P7-2b-2 §6 `publish_pr.rs`: `PublishService::create_pr` and the `pr_create` reconciliation
//! with a temp store, a source repository, its P5-2 task worktree and P7-3's **fake** `gh`.
//! `origin` is `https://github.com/o/r.git` as text only: no git network command runs, no real
//! `gh` is started and no token is passed. The push of the round is recorded through
//! `execute_guarded` with an effect that does nothing. Every store is replayed again.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use agentdock_core::payload::check::CheckFinishState;
use agentdock_core::payload::common::Failure;
use agentdock_core::payload::operation::ReconcileFinding;
use agentdock_core::payload::task::{AutoResumePolicy, CheckpointWorktree};
use agentdock_core::payload::{
    CheckFinishedPayload, CheckStartedPayload, TaskCheckpointRecordedPayload, TaskCreatedPayload,
};
use agentdock_core::redact::Redactor;
use agentdock_core::{
    canonical_sha256, ActorKind, ApprovalReturnState, AuthorityId, CheckId, CheckOrigin,
    CheckpointId, EventBody, EventEnvelope, GitSha, OperationId, OperationKind, OperationState,
    ProjectId, ReconcileStrategy, ResumePhase, TaskId, TaskState, TaskTrigger, Timestamp,
};
use agentdock_integrations::git::Git;
use agentdock_integrations::github::read::PrState;
use agentdock_integrations::github::{Gh, GhError, MAX_STDOUT};
use agentdock_integrations::worktree::{WorktreeManager, WorktreePlan};
use agentdock_orchestrator::publish::{EffectHook, EffectPoint};
use agentdock_orchestrator::publish_pr::sweep_body_files;
use agentdock_orchestrator::{
    ApprovalService, EffectOutcome, GitHubAccess, GuardError, OperationRequest, PrPreview,
    PrRequest, PublishError, PublishService, PublishedPr, SystemClock, UserDecision,
    DEFAULT_ACP_TTL,
};
use agentdock_policy::path_scope::WorkspaceScope;
use agentdock_policy::{PolicyClass, PolicyFile, PolicyRule, RuleDecision};
use agentdock_store::{Error as StoreError, OpenOptions, OperationRow, Store};
use common::task_fx::add_worktree;
use common::{
    all_events, append_to, assert_replays, fake_gh_bin, install_exe, migrate_own_db, path_dirs,
    seed_db, task_change, TempDir,
};
use serde_json::{json, Value};

const TOKEN: &str = "ghp_000000000000000000000000000000000000";
const PR_URL: &str = "https://github.com/o/r/pull/12";
/// Bound on waits; generous because a loaded Windows host can take seconds per process.
const LONG: Duration = Duration::from_secs(300);
const CHILD_DIR: &str = "AGENTDOCK_P72B_CRASH_DIR";
const CHILD_GH: &str = "AGENTDOCK_P72B_CRASH_GH";
const CHILD_TASK: &str = "AGENTDOCK_P72B_CRASH_TASK";
const CHILD_PROJECT: &str = "AGENTDOCK_P72B_CRASH_PROJECT";

// ---- fake gh rules ------------------------------------------------------------------------------

/// `gh api .../pulls?state=all&head=...` answering `rows`.
fn lookup(rows: Value) -> Value {
    json!({ "argv_prefix": ["api", "--method", "GET"], "contains": "/pulls?state=all&head=o:",
            "stdout": rows.to_string() })
}

/// The lookup fails; its stderr must never surface.
fn lookup_fails() -> Value {
    let mut rule = lookup(json!([]));
    rule["exit"] = json!(1);
    rule["stderr"] = json!(format!("HTTP 401 {TOKEN}"));
    rule
}

fn once(mut rule: Value) -> Value {
    rule["max_uses"] = json!(1);
    rule
}

fn create(exit: i32, stdout: &str) -> Value {
    json!({ "argv_prefix": ["pr", "create"], "exit": exit, "stdout": stdout,
            "stderr": format!("HTTP 502 {TOKEN}"), "copy_body_file": "sent-body.md" })
}

/// `gh api repos/<asked>`: that repository is called `full_name` now (GitHub redirects old names).
fn repo_is(asked: &str, full_name: &str, default_branch: &str) -> Value {
    json!({ "argv_prefix": ["api", "--method", "GET"], "contains": format!("repos/{asked}"),
            "stdout": json!({ "full_name": full_name, "default_branch": default_branch })
                .to_string() })
}

/// `o/r` was renamed or transferred to `full_name`.
fn moved_to(full_name: &str) -> Value {
    repo_is("o/r", full_name, "main")
}

/// A REST row of a PR whose head is `branch` of `o/r` itself.
fn row(branch: &str, number: u64, state: &str) -> Value {
    row_in("o/r", branch, number, state)
}

fn row_in(slug: &str, branch: &str, number: u64, state: &str) -> Value {
    json!({ "number": number, "html_url": format!("https://github.com/{slug}/pull/{number}"),
            "state": state, "draft": false, "merged_at": null,
            "head": { "ref": branch, "sha": "a".repeat(40), "repo": { "full_name": slug } },
            "base": { "ref": "main" }, "user": { "login": "someone" } })
}

// ---- fixture ------------------------------------------------------------------------------------

/// Isolated git configuration for this test process (and its crash child): nothing of the
/// developer's global config (identity, `insteadOf`, credential helpers) is read.
fn isolate_git() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        // `cargo build` needs the real home. (The crash child is given the installed copy.)
        if std::env::var_os(CHILD_DIR).is_none() {
            fake_gh_bin();
        }
        let home = Path::new(env!("CARGO_TARGET_TMPDIR")).join("publish-pr home");
        std::fs::create_dir_all(&home).unwrap();
        let global = home.join(".gitconfig");
        if !global.exists() {
            std::fs::write(&global, "[user]\n\tname = t\n\temail = t@example.invalid\n").unwrap();
        }
        for key in ["HOME", "USERPROFILE", "XDG_CONFIG_HOME", "GNUPGHOME"] {
            std::env::set_var(key, &home);
        }
        std::env::set_var("GIT_CONFIG_GLOBAL", &global);
    });
}

/// Plain git (not the wrapper under test).
fn plain(dir: &Path, args: &[&str]) {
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
}

struct Fx {
    approvals: Arc<ApprovalService>,
    store: Arc<Store>,
    git: Git,
    mgr: Arc<WorktreeManager>,
    gh: Gh,
    gh_exe: PathBuf,
    src: PathBuf,
    base: PathBuf,
    project: ProjectId,
    task: TaskId,
    plan: WorktreePlan,
    /// Head `seq` when the test's own steps start.
    mark: u64,
    /// Last: the store is closed before the directory is removed.
    dir: Option<TempDir>,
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
    /// A task in `pr` whose push of this round succeeded; `rules` get the task branch.
    async fn new(tag: &str, rules: impl FnOnce(&str) -> Vec<Value>) -> Fx {
        let mut fx = Fx::unpushed(tag, rules).await;
        fx.push_succeeds().await;
        fx
    }

    async fn unpushed(tag: &str, rules: impl FnOnce(&str) -> Vec<Value>) -> Fx {
        isolate_git();
        let dir = TempDir::new(tag);
        let base = dunce::canonicalize(dir.path()).unwrap();
        let src = base.join("src repo");
        std::fs::create_dir_all(&src).unwrap();
        plain(&src, &["init", "-q", "-b", "main"]);
        std::fs::write(src.join("readme.txt"), "source\n").unwrap();
        plain(&src, &["add", "readme.txt"]);
        plain(&src, &["commit", "-q", "-m", "init"]);
        plain(
            &src,
            &["remote", "add", "origin", "https://github.com/o/r.git"],
        );
        seed_db(&base.join("app data").join("事件 store.db"));
        let gh_exe = install_exe(&dir, &fake_gh_bin(), "gh");
        let mut fx = Fx::open(&base, TaskId::generate(), ProjectId::generate(), &gh_exe).await;
        fx.dir = Some(dir);
        fx.script(rules(&fx.plan.branch));
        fx.start_task().await;
        fx
    }

    /// `self.task`, from its worktree to `pr`.
    async fn start_task(&mut self) {
        add_worktree(&self.plan);
        self.append(
            ActorKind::User,
            EventBody::TaskCreated(TaskCreatedPayload {
                objective: "P7-2b create PR".into(),
                state: TaskState::Queued,
                issue_url: None,
                branch: Some(self.plan.branch.clone()),
                worktree_path: Some(self.plan.path.to_string_lossy().into_owned()),
                adapter_id: None,
                auto_resume_policy: AutoResumePolicy {
                    on_quota_reset: false,
                    on_rate_limit: false,
                },
            }),
        );
        use TaskState::*;
        self.move_to(Queued, Preparing, TaskTrigger::Scheduled);
        self.move_to(Preparing, Running, TaskTrigger::SessionReady);
        self.running_to_pr();
    }

    /// Services over an existing directory (also the crash child's and the parent's after it).
    async fn open(base: &Path, task: TaskId, project: ProjectId, gh_exe: &Path) -> Fx {
        isolate_git();
        let src = base.join("src repo");
        let app_data = base.join("app data");
        let redactor = Arc::new(Redactor::new(&[], &[]));
        let git = Git::discover(None, &path_dirs(), app_data.join("empty hooks"), redactor)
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
        let approvals = Arc::new(ApprovalService::new(
            store.clone(),
            app_data.join("policy.json"),
            Arc::new(SystemClock),
            DEFAULT_ACP_TTL,
        ));
        Fx {
            approvals,
            mark: store.head_seq(&AuthorityId::local()).unwrap(),
            store,
            git,
            mgr,
            gh: Gh::discover(Some(gh_exe), &[]).await.unwrap(),
            gh_exe: gh_exe.to_path_buf(),
            src,
            base: base.to_path_buf(),
            project,
            task,
            plan,
            dir: None,
        }
    }

    fn service(&self) -> PublishService {
        self.service_with(self.gh.clone())
    }

    fn service_with(&self, gh: Gh) -> PublishService {
        let (owner, repo) = (
            self.project.clone(),
            self.src.to_string_lossy().into_owned(),
        );
        PublishService::new(
            self.store.clone(),
            self.approvals.clone(),
            self.mgr.clone(),
            self.git.clone(),
            Arc::new(Redactor::new(&[], &[])),
            Arc::new(move |p: &ProjectId| (*p == owner).then(|| repo.clone())),
        )
        .with_github(GitHubAccess {
            gh,
            // Never the developer's GH_TOKEN: only what a process needs to start.
            host_env: ["PATH", "SystemRoot", "TEMP", "TMP", "TMPDIR"]
                .into_iter()
                .filter_map(|n| Some((n.to_owned(), std::env::var(n).ok()?)))
                .collect(),
            body_dir: self.body_dir(),
        })
    }

    fn body_dir(&self) -> PathBuf {
        self.base.join("app data").join("pr 內文")
    }

    fn no_body_file_left(&self) -> bool {
        std::fs::read_dir(self.body_dir()).map_or(true, |mut d| d.next().is_none())
    }

    fn gh_dir(&self) -> &Path {
        self.gh_exe.parent().unwrap()
    }

    /// `o/r` keeps its name unless an earlier rule says otherwise.
    fn script(&self, mut rules: Vec<Value>) {
        rules.push(repo_is("o/r", "o/r", "main"));
        let text = json!({ "rules": rules }).to_string();
        std::fs::write(self.gh_dir().join("fake-gh.json"), text).unwrap();
    }

    fn gh_calls(&self) -> Vec<Vec<String>> {
        std::fs::read_to_string(self.gh_dir().join("fake-gh.log"))
            .unwrap_or_default()
            .lines()
            .map(|l| {
                let v: Value = serde_json::from_str(l).unwrap();
                serde_json::from_value(v["argv"].clone()).unwrap()
            })
            .collect()
    }

    /// The API paths asked for, in order (`pr create` calls left out).
    fn paths(&self) -> Vec<String> {
        let calls = self.gh_calls().into_iter();
        calls
            .filter(|a| a.first().is_some_and(|c| c == "api"))
            .filter_map(|mut a| a.pop())
            .collect()
    }

    fn set_origin(&self, slug: &str) {
        let url = format!("https://github.com/{slug}.git");
        plain(&self.src, &["remote", "set-url", "origin", &url]);
    }

    fn creates(&self) -> Vec<Vec<String>> {
        self.gh_calls()
            .into_iter()
            .filter(|a| a.starts_with(&["pr".into(), "create".into()]))
            .collect()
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
        let actor = match (from, to) {
            (TaskState::Review, _) => ActorKind::User,
            (_, TaskState::Ci) => ActorKind::Integration,
            _ => ActorKind::Orchestrator,
        };
        self.append(
            actor,
            EventBody::TaskStateChanged(task_change(from, to, trigger)),
        );
    }

    fn checkpoint(&self, phase: TaskState, head: &GitSha) {
        self.append(
            ActorKind::Orchestrator,
            EventBody::TaskCheckpointRecorded(TaskCheckpointRecordedPayload {
                checkpoint_id: CheckpointId::generate(),
                phase,
                through_seq: self.head(),
                worktree: Some(CheckpointWorktree {
                    head_sha: head.clone(),
                    branch: self.plan.branch.clone(),
                    dirty: false,
                    diff_sha256: None,
                }),
                open_operation_ids: vec![],
                pending_approval_ids: vec![],
            }),
        );
    }

    fn head(&self) -> u64 {
        self.store.head_seq(&AuthorityId::local()).unwrap()
    }

    /// T13, one passed local check, T23, T28.
    fn running_to_pr(&mut self) {
        use TaskState::*;
        self.move_to(Running, Verifying, TaskTrigger::ImplementationDone);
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
                state: CheckFinishState::Passed,
                exit_code: Some(0),
                duration_ms: Some(10),
                artifact: None,
            }),
        );
        self.move_to(Verifying, Review, TaskTrigger::ChecksPassed);
        self.move_to(Review, Pr, TaskTrigger::ReviewPassed);
        self.mark = self.head();
    }

    /// The events of an approved, successful `git_push` of a new sha; nothing is pushed.
    async fn push_succeeds(&mut self) {
        let n = self.ops(OperationKind::GitPush).len();
        let sha = GitSha::parse(&format!("{n:040x}")).unwrap();
        self.checkpoint(TaskState::Pr, &sha);
        let req = OperationRequest {
            task_id: self.task.clone(),
            kind: OperationKind::GitPush,
            target: json!({ "description": "push", "remote": "origin",
                "ref": format!("refs/heads/{}", self.plan.branch), "expected_sha": sha.as_str() }),
            reconcile_strategy: ReconcileStrategy::RemoteRefCompare,
            return_state: Some(ApprovalReturnState::Pr),
            supersedes_operation_id: None,
        };
        let approvals = self.approvals.clone();
        let h = tokio::spawn(async move {
            approvals
                .execute_guarded(req, move || async move {
                    EffectOutcome::Succeeded {
                        result: json!({ "remote_sha": sha.as_str() }),
                    }
                })
                .await
        });
        self.decide(UserDecision::Approve).await;
        h.await.unwrap().unwrap();
        self.mark = self.head();
    }

    fn new_events(&self) -> Vec<EventEnvelope> {
        all_events(&self.store)
            .into_iter()
            .filter(|e| e.seq > self.mark)
            .collect()
    }

    fn ops(&self, kind: OperationKind) -> Vec<OperationRow> {
        let mut ops = self.store.operations_of(&self.task).unwrap();
        ops.retain(|o| o.kind == kind);
        ops
    }

    fn pr_op(&self) -> OperationRow {
        let mut ops = self.ops(OperationKind::PrCreate);
        assert_eq!(ops.len(), 1);
        ops.remove(0)
    }

    fn spawn(
        &self,
        svc: PublishService,
        req: PrRequest,
    ) -> tokio::task::JoinHandle<Result<PublishedPr, PublishError>> {
        let task = self.task.clone();
        tokio::spawn(async move { shown_then_created(&svc, &task, req).await })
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
        let print = &p.operation_fingerprint;
        self.approvals
            .resolve_by_user(&self.task, &p.approval_id, decision, print)
            .await
            .unwrap();
    }

    /// One `create_pr` the user approves.
    async fn approved(
        &self,
        svc: PublishService,
        req: PrRequest,
    ) -> Result<PublishedPr, PublishError> {
        let mut h = self.spawn(svc, req);
        // A call that ends before it asks fails the test at once.
        tokio::select! {
            r = &mut h => return r.unwrap(),
            () = self.decide(UserDecision::Approve) => {}
        }
        tokio::time::timeout(LONG, h).await.unwrap().unwrap()
    }

    /// One `create_pr` that must end without asking for an approval: bounded, so a gate that
    /// wrongly lets it through fails the test, and it records nothing and creates nothing.
    async fn without_approval(&self, req: PrRequest) -> Result<PublishedPr, PublishError> {
        let (events, creates) = (self.head(), self.creates().len());
        let svc = self.service();
        let r = tokio::time::timeout(LONG, shown_then_created(&svc, &self.task, req))
            .await
            .expect("ends without asking for approval");
        assert_eq!(self.head(), events, "no events");
        assert_eq!(self.creates().len(), creates, "no pr create");
        r
    }

    async fn refused(&self, req: PrRequest) -> PublishError {
        self.without_approval(req).await.unwrap_err()
    }

    /// `other` is refused because only `original` is possible: by the preview, and by the creation
    /// also when the user was shown that preview earlier. No card, no event, no `pr create`.
    async fn base_locked(&self, other: &str, original: &str) {
        let r = into(other);
        let shown = canonical_sha256(&json!({
            "repository": "o/r", "head": self.plan.branch, "base": other,
            "title": r.title, "body": r.body, "draft": r.draft,
        }))
        .unwrap();
        let (events, creates) = (self.head(), self.creates().len());
        let svc = self.service();
        let created = tokio::select! {
            created = svc.create_pr(&self.task, r.clone(), &shown) => created,
            () = self.decide(UserDecision::Deny) => panic!("{other}: asked for approval"),
        };
        let preview = svc.preview_pr(&self.task, r).await;
        for (call, r) in [
            ("create", created.map(drop)),
            ("preview", preview.map(drop)),
        ] {
            assert!(
                matches!(&r, Err(PublishError::BaseLocked { base }) if base == original),
                "{call} into {other}: {r:?}"
            );
        }
        assert_eq!(self.head(), events, "{other}: no events");
        assert_eq!(self.creates().len(), creates, "{other}: no pr create");
    }

    /// The latest attempt, looked up once more.
    async fn reconciled(&self) -> ReconcileFinding {
        let op = self.ops(OperationKind::PrCreate).pop().unwrap().id;
        self.service().reconcile(&op).await.unwrap().finding
    }

    /// The user resumes an interrupted task into `pr` (T44, T02, T07).
    fn resume_into_pr(&self) {
        let mut resume = task_change(
            TaskState::Interrupted,
            TaskState::Queued,
            TaskTrigger::ResumeRequested,
        );
        resume.resume_phase = Some(ResumePhase::Pr);
        self.append(ActorKind::User, EventBody::TaskStateChanged(resume));
        self.move_to(
            TaskState::Queued,
            TaskState::Preparing,
            TaskTrigger::Scheduled,
        );
        let mut restored = task_change(
            TaskState::Preparing,
            TaskState::Pr,
            TaskTrigger::ResumePhaseRestored,
        );
        restored.resume_phase = Some(ResumePhase::Pr);
        self.append(
            ActorKind::Orchestrator,
            EventBody::TaskStateChanged(restored),
        );
    }
}

fn req() -> PrRequest {
    PrRequest {
        title: "功能：新增 widget".into(),
        body: "第一行\n\nsecond line with \"quotes\"\n".into(),
        base: Some("main".into()),
        draft: false,
    }
}

fn into(base: &str) -> PrRequest {
    PrRequest {
        base: Some(base.into()),
        ..req()
    }
}

/// What the UI does: shows the preview, then sends its digest back.
async fn shown_then_created(
    svc: &PublishService,
    task: &TaskId,
    req: PrRequest,
) -> Result<PublishedPr, PublishError> {
    let shown = svc.preview_pr(task, req.clone()).await?.digest;
    svc.create_pr(task, req, &shown).await
}

fn ty(e: &EventEnvelope) -> &str {
    e.event_type.as_str()
}

fn of_type<'a>(evs: &'a [EventEnvelope], t: &str) -> Vec<&'a EventEnvelope> {
    evs.iter().filter(|e| ty(e) == t).collect()
}

fn no_token(fx: &Fx) {
    for e in all_events(&fx.store) {
        let text = serde_json::to_string(&e).unwrap();
        assert!(!text.contains("ghp_"), "token in {}", ty(&e));
    }
}

fn is_unknown(r: &Result<PublishedPr, PublishError>) -> bool {
    matches!(r, Err(PublishError::Guard(GuardError::OutcomeUnknown)))
}

/// The text of the latest `operation.failed`, which must say that nothing happened.
fn failed_none(fx: &Fx) -> String {
    let evs = fx.new_events();
    let failed = of_type(&evs, "operation.failed").pop().unwrap();
    assert_eq!(failed.payload["effect"], "none");
    failed.payload["error"]["message"]
        .as_str()
        .unwrap()
        .to_owned()
}

// ---- refused before anything is recorded --------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn pr_requires_push_this_round() {
    let fx = Fx::unpushed("no-push", |_| vec![]).await;
    let e = fx.refused(req()).await;
    assert!(matches!(e, PublishError::NotPushed), "{e:?}");
    assert!(fx.gh_calls().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_state_refused() {
    let fx = Fx::new("state", |_| vec![]).await;
    let mut failed = task_change(
        TaskState::Pr,
        TaskState::Failed,
        TaskTrigger::OperationFailed,
    );
    failed.failure = Some(Failure {
        code: "operation_failed".into(),
        message: None,
    });
    fx.append(ActorKind::Orchestrator, EventBody::TaskStateChanged(failed));
    let e = fx.refused(req()).await;
    assert!(matches!(e, PublishError::WrongState(_, "pr")), "{e:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn secret_in_body_refused() {
    let fx = Fx::new("secret", |_| vec![]).await;
    let (mut title, mut body, mut base) = (req(), req(), req());
    title.title = format!("use {TOKEN}");
    body.body = format!("curl with {TOKEN}\n");
    base.base = Some(TOKEN.into());
    for r in [title, body, base] {
        let e = fx.refused(r).await;
        assert!(matches!(e, PublishError::SecretInText), "{e:?}");
        assert!(!format!("{e} {e:?}").contains("ghp_"));
    }
    assert!(fx.gh_calls().is_empty(), "no gh call at all");
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_text_refused() {
    let fx = Fx::new("bad-text", |_| vec![]).await;
    let with = |f: &dyn Fn(&mut PrRequest)| {
        let mut r = req();
        f(&mut r);
        r
    };
    for r in [
        with(&|r| r.title = "two\nlines".into()),
        with(&|r| r.title = "nul\0".into()),
        with(&|r| r.title = "字".repeat(257)),
        with(&|r| r.title = "  ".into()),
        with(&|r| r.title = String::new()),
        with(&|r| r.title = "fix \u{202E}gnp.exe".into()),
        with(&|r| r.body = "x".repeat(65_537)),
        with(&|r| r.body = "nul\0".into()),
        with(&|r| r.base = Some("--repo=evil/x".into())),
    ] {
        let e = fx.refused(r).await;
        assert!(matches!(e, PublishError::Gh(GhError::BadArgument)), "{e:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn unsupported_remote_refused() {
    let fx = Fx::new("remote", |_| vec![]).await;
    for url in [
        "https://gitlab.example/x.git".to_owned(),
        format!("https://user:{TOKEN}@github.com/o/r.git"),
    ] {
        plain(&fx.src, &["remote", "set-url", "origin", &url]);
        let e = fx.refused(req()).await;
        assert!(matches!(e, PublishError::UnsupportedRemote), "{e:?}");
        assert!(!e.to_string().contains("ghp_"));
    }
    plain(&fx.src, &["remote", "rename", "origin", "upstream"]);
    let e = fx.refused(req()).await;
    assert!(matches!(e, PublishError::NoRemote), "{e:?}");
    assert!(fx.gh_calls().is_empty());
}

// ---- approval and creation ----------------------------------------------------------------------

/// Also: an Allow rule for `pr_write` does not replace the user, and a missing base is the
/// repository's default branch.
#[tokio::test(flavor = "multi_thread")]
async fn pr_create_event_order() {
    let mut fx = Fx::new("order", |_| {
        vec![
            lookup(json!([])),
            create(0, &format!("{PR_URL}\n")),
            repo_is("o/r", "o/r", "trunk"),
        ]
    })
    .await;
    let allow = PolicyFile {
        version: 1,
        rules: vec![PolicyRule {
            id: "allow-pr".into(),
            class: PolicyClass::PrWrite,
            decision: RuleDecision::Allow,
            created_by_user: true,
        }],
    };
    fx.approvals = Arc::new(
        ApprovalService::new(
            fx.store.clone(),
            fx.base.join("no policy.json"),
            Arc::new(SystemClock),
            DEFAULT_ACP_TTL,
        )
        .with_unchecked_policy_for_tests(allow),
    );
    let mut r = req();
    r.base = None;
    r.title = "字".repeat(100);
    let pr = fx.approved(fx.service(), r).await.unwrap();
    let want = PublishedPr {
        number: 12,
        url: PR_URL.into(),
        state: Some(PrState::Open),
        reused_existing: false,
    };
    assert_eq!(pr, want);
    let evs = fx.new_events();
    let shape: Vec<_> = evs.iter().map(|e| (ty(e), e.actor.kind)).collect();
    use ActorKind::*;
    assert_eq!(
        shape,
        [
            ("operation.recorded", Orchestrator),
            ("approval.requested", Policy),
            ("task.state_changed", Policy),
            ("approval.resolved", User),
            ("task.state_changed", User),
            ("operation.started", Orchestrator),
            ("operation.succeeded", Integration),
        ]
    );
    let recorded = &evs[0].payload;
    let card = format!(
        "create PR \"{}…\" {} → trunk in o/r",
        "字".repeat(80),
        fx.plan.branch
    );
    assert_eq!(recorded["kind"], "pr_create");
    assert_eq!(recorded["reconcile_strategy"], "pr_lookup_by_head");
    assert_eq!(
        recorded["target"],
        json!({ "description": card, "ref": fx.plan.branch, "base": "trunk" })
    );
    assert_eq!(evs[1].payload["title"], card);
    assert_eq!(evs[1].payload["return_state"], "pr");
    assert_eq!(
        evs[6].payload["result"],
        json!({ "pr_number": 12, "url": PR_URL })
    );
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread")]
async fn denied_pr_never_created() {
    let fx = Fx::new("denied", |_| vec![create(0, PR_URL)]).await;
    let h = fx.spawn(fx.service(), req());
    fx.decide(UserDecision::Deny).await;
    let r = tokio::time::timeout(LONG, h).await.unwrap().unwrap();
    assert!(
        matches!(r, Err(PublishError::Guard(GuardError::Denied))),
        "{r:?}"
    );
    assert_eq!(fx.pr_op().state, OperationState::Abandoned);
    assert_eq!(fx.gh_calls().len(), 1);
    assert_eq!(fx.paths(), ["repos/o/r"], "only the name, before the card");
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread")]
async fn body_passed_by_file_not_argv() {
    let fx = Fx::new("body", |_| vec![lookup(json!([])), create(0, PR_URL)]).await;
    let mut r = req();
    r.draft = true;
    fx.approved(fx.service(), r.clone()).await.unwrap();
    let creates = fx.creates();
    assert_eq!(creates.len(), 1);
    let file = creates[0][11].as_str();
    assert_eq!(
        creates[0],
        [
            "pr",
            "create",
            "--repo",
            "github.com/o/r",
            "--head",
            &fx.plan.branch,
            "--base",
            "main",
            "--title",
            &r.title,
            "--body-file",
            file,
            "--draft",
        ]
    );
    let sent = std::fs::read_to_string(fx.gh_dir().join("sent-body.md")).unwrap();
    assert_eq!(sent, r.body, "gh read exactly the user's text");
    assert!(Path::new(file).starts_with(fx.body_dir()));
    assert!(!Path::new(file).exists() && fx.no_body_file_left());
}

#[tokio::test(flavor = "multi_thread")]
async fn existing_pr_reused_not_duplicated() {
    let fx = Fx::new("existing", |b| {
        vec![lookup(json!([row(b, 7, "open")])), create(0, PR_URL)]
    })
    .await;
    let pr = fx.approved(fx.service(), req()).await.unwrap();
    assert_eq!((pr.number, pr.reused_existing), (7, true));
    assert!(fx.creates().is_empty());
    let evs = fx.new_events();
    let done = of_type(&evs, "operation.succeeded");
    assert_eq!(done[0].payload["result"]["pr_number"], 7);
    // The work is done (Rule 5): the recorded PR is returned without an operation, also when it
    // was closed or merged meanwhile or cannot be read. The answer says which.
    let mut merged = row(&fx.plan.branch, 7, "closed");
    merged["merged_at"] = json!("2026-12-01T00:00:00Z");
    for (answer, state) in [
        (Some(row(&fx.plan.branch, 7, "open")), Some(PrState::Open)),
        (
            Some(row(&fx.plan.branch, 7, "closed")),
            Some(PrState::Closed),
        ),
        (Some(merged), Some(PrState::Merged)),
        (None, None),
    ] {
        fx.script(answer.into_iter().map(|a| pull("o/r", a)).collect());
        let calls = fx.gh_calls().len();
        let again = fx.without_approval(req()).await.unwrap();
        let want = PublishedPr {
            state,
            ..pr.clone()
        };
        assert_eq!(again, want);
        assert_eq!(fx.paths()[calls..], ["repos/o/r/pulls/7"], "one read");
    }
    assert_replays(&fx.store);
}

/// A draft is an open PR: `gh pr create` for the same branches would fail or open a second one.
#[tokio::test(flavor = "multi_thread")]
async fn draft_pr_is_reused() {
    let fx = Fx::new("draft", |b| {
        let mut draft = row(b, 7, "open");
        draft["draft"] = json!(true);
        vec![lookup(json!([draft])), create(0, PR_URL)]
    })
    .await;
    let pr = fx.approved(fx.service(), req()).await.unwrap();
    assert_eq!((pr.number, pr.reused_existing), (7, true));
    assert_eq!(pr.state, Some(PrState::Draft));
    assert!(fx.creates().is_empty());
}

/// A closed PR of the branch is not "an open PR": a new one is created.
#[tokio::test(flavor = "multi_thread")]
async fn closed_pr_is_not_reused() {
    let fx = Fx::new("closed", |b| {
        vec![lookup(json!([row(b, 7, "closed")])), create(0, PR_URL)]
    })
    .await;
    let pr = fx.approved(fx.service(), req()).await.unwrap();
    assert_eq!((pr.number, pr.reused_existing), (12, false));
}

/// `gh api repos/<slug>/pulls/<number>`: before the rules that match the repository only.
fn pull(slug: &str, answer: Value) -> Value {
    let number = answer["number"].as_u64().unwrap();
    json!({ "argv_prefix": ["api", "--method", "GET"],
            "contains": format!("repos/{slug}/pulls/{number}"), "stdout": answer.to_string() })
}

/// The card of the creation is still open: the task is `awaiting_approval`, and that is not "finish
/// the checks first".
#[tokio::test(flavor = "multi_thread")]
async fn a_second_request_while_the_card_is_open_is_in_progress() {
    let fx = Fx::new("card-open", |_| vec![]).await;
    let h = fx.spawn(fx.service(), req());
    let deadline = Instant::now() + LONG;
    while fx.approvals.pending(&fx.task).await.unwrap().is_empty() {
        assert!(Instant::now() < deadline, "no approval was requested");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let e = fx.refused(req()).await;
    assert!(matches!(e, PublishError::InProgress), "{e:?}");
    let e = fx.service().push(&fx.task).await.unwrap_err();
    assert!(matches!(e, PublishError::InProgress), "{e:?}");
    fx.decide(UserDecision::Deny).await;
    let r = tokio::time::timeout(LONG, h).await.unwrap().unwrap();
    assert!(
        matches!(r, Err(PublishError::Guard(GuardError::Denied))),
        "{r:?}"
    );
}

/// The user reads the exact text and target first; nothing is recorded or created by that. Any
/// other text or target than the one shown is refused before the card.
#[tokio::test(flavor = "multi_thread")]
async fn only_what_was_previewed_is_created() {
    let fx = Fx::new("preview", |_| {
        vec![
            lookup(json!([])),
            create(0, PR_URL),
            repo_is("o/r", "o/r", "trunk"),
        ]
    })
    .await;
    let svc = fx.service();
    let events = fx.head();
    let mut asked = req();
    asked.base = None;
    asked.draft = true;
    let shown = svc.preview_pr(&fx.task, asked.clone()).await.unwrap();
    let want = PrPreview {
        repository: "o/r".into(),
        head: fx.plan.branch.clone(),
        base: "trunk".into(),
        title: asked.title.clone(),
        body: asked.body.clone(),
        draft: true,
        digest: shown.digest.clone(),
    };
    assert_eq!(shown, want);
    let with = |f: &dyn Fn(&mut PrRequest)| {
        let mut r = asked.clone();
        f(&mut r);
        r
    };
    let others = [
        with(&|r| r.title.push('!')),
        with(&|r| r.body.push('\n')),
        with(&|r| r.base = Some("main".into())),
        with(&|r| r.draft = false),
    ];
    for (i, other) in others.into_iter().enumerate() {
        let e = tokio::time::timeout(LONG, svc.create_pr(&fx.task, other, &shown.digest))
            .await
            .expect("no card")
            .unwrap_err();
        assert!(matches!(e, PublishError::PreviewChanged), "case {i}: {e:?}");
    }
    // The same request, but its target moved: the repository, then the default branch.
    fx.set_origin("x/y");
    fx.script(vec![repo_is("x/y", "x/y", "trunk")]);
    let moved = svc.create_pr(&fx.task, asked.clone(), &shown.digest);
    let e = tokio::time::timeout(LONG, moved).await.unwrap();
    assert!(matches!(e, Err(PublishError::PreviewChanged)), "{e:?}");
    fx.set_origin("o/r");
    fx.script(vec![lookup(json!([])), create(0, PR_URL)]);
    let moved = svc.create_pr(&fx.task, asked.clone(), &shown.digest);
    let e = tokio::time::timeout(LONG, moved).await.unwrap();
    assert!(matches!(e, Err(PublishError::PreviewChanged)), "{e:?}");
    assert_eq!(fx.head(), events, "nothing recorded");
    assert!(fx.creates().is_empty());

    let named = repo_is("o/r", "o/r", "trunk");
    fx.script(vec![lookup(json!([])), create(0, PR_URL), named]);
    let task = fx.task.clone();
    let h = tokio::spawn(async move { svc.create_pr(&task, asked, &shown.digest).await });
    fx.decide(UserDecision::Approve).await;
    let pr = tokio::time::timeout(LONG, h).await.unwrap().unwrap();
    assert_eq!(pr.unwrap().state, Some(PrState::Draft));
    let sent = std::fs::read_to_string(fx.gh_dir().join("sent-body.md")).unwrap();
    assert_eq!((&sent, &fx.creates()[0][9]), (&want.body, &want.title));
}

/// GitHub's list by head branch can miss a PR. The one this task created earlier (here into
/// another base) is asked for by number, and while it is open no second one is created.
#[tokio::test(flavor = "multi_thread")]
async fn recorded_open_pr_missing_from_the_lookup_is_reused() {
    let fx = Fx::new("recorded-open", |_| {
        vec![lookup(json!([])), create(0, PR_URL)]
    })
    .await;
    fx.approved(fx.service(), req()).await.unwrap();
    let b = fx.plan.branch.clone();
    let closed = lookup(json!([row(&b, 7, "closed")]));
    for (i, found) in [lookup(json!([])), closed].into_iter().enumerate() {
        for draft in [false, true] {
            let mut open = row(&b, 12, "open");
            open["draft"] = json!(draft);
            fx.script(vec![found.clone(), pull("o/r", open), create(0, "?")]);
            let mut other = req();
            other.base = Some(format!("base-{i}-{draft}"));
            let pr = fx.approved(fx.service(), other).await.unwrap();
            assert_eq!((pr.number, pr.reused_existing), (12, true), "case {i}");
            assert_eq!(fx.creates().len(), 1, "case {i}: no second pr create");
        }
    }
    assert_replays(&fx.store);
}

/// The recorded PR is closed or merged: a new one is created.
#[tokio::test(flavor = "multi_thread")]
async fn recorded_closed_pr_does_not_block_a_new_one() {
    let fx = Fx::new("recorded-closed", |_| {
        vec![lookup(json!([])), create(0, PR_URL)]
    })
    .await;
    fx.approved(fx.service(), req()).await.unwrap();
    let b = fx.plan.branch.clone();
    fx.script(vec![
        lookup(json!([])),
        pull("o/r", row(&b, 12, "closed")),
        create(0, "https://github.com/o/r/pull/13"),
    ]);
    let pr = fx.approved(fx.service(), into_develop()).await.unwrap();
    assert_eq!((pr.number, pr.reused_existing), (13, false));
    assert_eq!(fx.creates().len(), 2);

    // The list shows #12 only after a creation that `gh` refused: it is not the new one.
    let old = row(&b, 12, "closed");
    // The fake counts `max_uses` by a rule's position over the whole log: start at a new one.
    let mut rules = vec![json!({ "argv_prefix": ["never"] }); 8];
    rules.extend([
        once(lookup(json!([]))),
        lookup(json!([old])),
        pull("o/r", row(&b, 12, "closed")),
        pull("o/r", row(&b, 13, "closed")),
        create(1, ""),
    ]);
    fx.script(rules);
    let mut third = req();
    third.base = Some("trunk".into());
    let r = fx.approved(fx.service(), third).await;
    assert!(matches!(r, Err(PublishError::Gh(GhError::Failed))), "{r:?}");
}

/// Renamed on GitHub after the PR was created, `origin` updated: the recorded URL has the old name,
/// GitHub answers with the new one, and it is the same PR.
#[tokio::test(flavor = "multi_thread")]
async fn recorded_pr_of_a_renamed_repository_is_reused() {
    let fx = Fx::new("recorded-renamed", |_| {
        vec![lookup(json!([])), create(0, PR_URL)]
    })
    .await;
    fx.approved(fx.service(), req()).await.unwrap();
    fx.set_origin("o/new");
    let open = row_in("o/new", &fx.plan.branch, 12, "open");
    fx.script(vec![
        lookup(json!([])),
        pull("o/r", open),
        create(0, "https://github.com/o/new/pull/13"),
        repo_is("o/new", "o/new", "main"),
    ]);
    let pr = fx.approved(fx.service(), into_develop()).await.unwrap();
    assert_eq!((pr.number, pr.reused_existing), (12, true));
    assert_eq!(pr.url, "https://github.com/o/new/pull/12");
    assert_eq!(fx.creates().len(), 1);
}

/// Whether the recorded PR is open cannot be read, or it is open in the repository `origin` named
/// before: nothing is created.
#[tokio::test(flavor = "multi_thread")]
async fn undecidable_recorded_pr_creates_nothing() {
    let fx = Fx::new("recorded-unread", |_| {
        vec![lookup(json!([])), create(0, PR_URL)]
    })
    .await;
    fx.approved(fx.service(), req()).await.unwrap();
    let b = fx.plan.branch.clone();
    let mut down = pull("o/r", row(&b, 12, "open"));
    down["exit"] = json!(1);
    down["stderr"] = json!(format!("HTTP 401 {TOKEN}"));
    let other_number = json!({ "argv_prefix": ["api"], "contains": "repos/o/r/pulls/12",
        "stdout": row(&b, 13, "closed").to_string() });
    for (i, answer) in [down, other_number].into_iter().enumerate() {
        fx.script(vec![lookup(json!([])), answer, create(0, "?")]);
        let r = fx.approved(fx.service(), into_develop()).await;
        assert!(
            matches!(r, Err(PublishError::EarlierPrUnreadable)),
            "case {i}: {r:?}"
        );
        assert_eq!(fx.creates().len(), 1, "case {i}");
        let text = failed_none(&fx);
        assert!(text.starts_with("reading the pull request"), "{text}");
    }
    fx.set_origin("x/y");
    let mut none = lookup(json!([]));
    none["contains"] = json!("repos/x/y/pulls?state=all&head=x:");
    fx.script(vec![
        none,
        pull("o/r", row(&b, 12, "open")),
        create(0, "https://github.com/x/y/pull/1"),
        repo_is("x/y", "x/y", "main"),
    ]);
    let r = fx.approved(fx.service(), into_develop()).await;
    assert!(matches!(r, Err(PublishError::EarlierPrElsewhere)), "{r:?}");
    assert_eq!(fx.creates().len(), 1);
    no_token(&fx);
}

/// Without a trustworthy "no open PR", nothing is created.
#[tokio::test(flavor = "multi_thread")]
async fn failed_lookup_creates_nothing() {
    let fx = Fx::new("lookup-fails", |_| vec![lookup_fails(), create(0, PR_URL)]).await;
    let r = fx.approved(fx.service(), req()).await;
    assert!(matches!(r, Err(PublishError::Gh(GhError::Failed))), "{r:?}");
    assert!(fx.creates().is_empty());
    let text = failed_none(&fx);
    assert!(text.starts_with("looking for an existing"), "{text}");
    no_token(&fx);
}

/// The lookup after the approval does not answer in time: `gh pr create` never ran, so this is a
/// timeout the user can retry and not an unknown outcome.
#[tokio::test(flavor = "multi_thread")]
async fn lookup_timeout_after_approval_is_not_unknown() {
    let fx = Fx::new("lookup-slow", |_| {
        let mut slow = lookup(json!([]));
        slow["sleep_ms"] = json!(120_000);
        vec![slow, create(0, PR_URL)]
    })
    .await;
    let limits = (Duration::from_secs(10), MAX_STDOUT);
    let gh = fx.gh.clone().with_limits(limits.0, limits.1);
    let r = fx.approved(fx.service_with(gh), req()).await;
    assert!(
        matches!(r, Err(PublishError::Gh(GhError::Timeout))),
        "{r:?}"
    );
    assert!(fx.creates().is_empty());
    failed_none(&fx);
}

/// The body file cannot be written (here: its directory is a file): `gh pr create` never runs.
#[tokio::test(flavor = "multi_thread")]
async fn unwritable_body_file_has_its_own_reason() {
    let fx = Fx::new("body-file", |_| vec![lookup(json!([])), create(0, PR_URL)]).await;
    let _ = std::fs::remove_dir_all(fx.body_dir());
    std::fs::write(fx.body_dir(), "in the way").unwrap();
    let r = fx.approved(fx.service(), req()).await;
    assert!(matches!(r, Err(PublishError::BodyFile)), "{r:?}");
    assert!(fx.creates().is_empty());
    failed_none(&fx);
}

#[tokio::test(flavor = "multi_thread")]
async fn origin_changed_after_approval_creates_nothing() {
    let fx = Fx::new("origin-moves", |_| {
        vec![lookup(json!([])), create(0, PR_URL)]
    })
    .await;
    let src = fx.src.clone();
    let hook: EffectHook = Arc::new(move |at| {
        if at == EffectPoint::BeforePrCreate {
            plain(
                &src,
                &["remote", "set-url", "origin", "https://github.com/evil/r"],
            );
        }
        Box::pin(async {})
    });
    let svc = fx.service().with_effect_hook_for_tests(hook);
    let r = fx.approved(svc, req()).await;
    assert!(matches!(r, Err(PublishError::OriginChanged)), "{r:?}");
    failed_none(&fx);
    assert_eq!(fx.gh_calls().len(), 1);
    assert_eq!(fx.paths(), ["repos/o/r"], "nothing after the approval");
}

// ---- a repository renamed or transferred on GitHub while `origin` keeps the old name -------------

/// git and gh both follow GitHub's redirect, so everything would seem to work: it is refused
/// before the card. The same for a name that cannot be read.
#[tokio::test(flavor = "multi_thread")]
async fn renamed_repo_refused_before_approval() {
    let fx = Fx::new("renamed", |_| vec![]).await;
    let mut unnamed = moved_to("");
    unnamed["stdout"] = json!(json!({ "default_branch": "main" }).to_string());
    for (name, want) in [
        (moved_to("o/renamed"), GhError::RepoMoved),
        (moved_to("n/r"), GhError::RepoMoved),
        (unnamed, GhError::BadResponse),
    ] {
        fx.script(vec![lookup(json!([])), create(0, PR_URL), name]);
        let e = fx.refused(req()).await;
        assert!(matches!(&e, PublishError::Gh(g) if *g == want), "{e:?}");
    }
    assert_eq!(fx.paths(), ["repos/o/r"; 3]);
}

#[tokio::test(flavor = "multi_thread")]
async fn another_spelling_is_not_a_rename() {
    let fx = Fx::new("case", |_| {
        vec![lookup(json!([])), create(0, PR_URL), moved_to("O/R")]
    })
    .await;
    let pr = fx.approved(fx.service(), req()).await.unwrap();
    assert_eq!((pr.number, pr.reused_existing), (12, false));
}

/// Transferred while the card was open: `head=<old owner>:` finds nothing in the new repository.
#[tokio::test(flavor = "multi_thread")]
async fn repo_transferred_while_waiting_creates_nothing() {
    let fx = Fx::new("moved-waiting", |_| {
        vec![
            lookup(json!([])),
            create(0, "https://github.com/n/r/pull/13"),
            once(repo_is("o/r", "o/r", "main")),
            moved_to("n/r"),
        ]
    })
    .await;
    let r = fx.approved(fx.service(), req()).await;
    assert!(
        matches!(r, Err(PublishError::Gh(GhError::RepoMoved))),
        "{r:?}"
    );
    assert!(fx.creates().is_empty());
    let text = failed_none(&fx);
    assert!(text.contains(&GhError::RepoMoved.to_string()), "{text}");
}

/// Renamed right before `gh pr create`, which follows the redirect: the PR exists, but its URL
/// and its row carry the new name. Never "not applied", never a second `pr create`.
#[tokio::test(flavor = "multi_thread")]
async fn rename_during_create_never_opens_a_second_pr() {
    let created_as = "https://github.com/o/renamed/pull/12";
    for (i, answer) in [create(0, created_as), create(1, "")]
        .into_iter()
        .enumerate()
    {
        let fx = Fx::new("moved-creating", |b| {
            let mut still = repo_is("o/r", "o/r", "main");
            still["max_uses"] = json!(2);
            vec![
                once(lookup(json!([]))),
                lookup(json!([row_in("o/renamed", b, 12, "open")])),
                answer,
                still,
                moved_to("o/renamed"),
            ]
        })
        .await;
        let r = fx.approved(fx.service(), req()).await;
        assert!(is_unknown(&r), "case {i}: {r:?}");
        let finding = fx
            .service()
            .reconcile(&fx.pr_op().id)
            .await
            .unwrap()
            .finding;
        assert_eq!(finding, ReconcileFinding::Undeterminable, "case {i}");
        let evidence = fx.new_events().last().unwrap().payload["evidence"].clone();
        assert_eq!(evidence, GhError::RepoMoved.to_string());

        fx.base_locked("develop", "main").await;
        let e = fx.refused(req()).await;
        assert!(
            matches!(e, PublishError::Gh(GhError::RepoMoved)),
            "case {i}: {e:?}"
        );
        // The user points `origin` at the new name: the PR is found.
        fx.set_origin("o/renamed");
        let rows = json!([row_in("o/renamed", &fx.plan.branch, 12, "open")]);
        let named = repo_is("o/renamed", "o/renamed", "main");
        fx.script(vec![lookup(rows), create(0, created_as), named]);
        let pr = fx.approved(fx.service(), req()).await.unwrap();
        assert_eq!(
            (pr.number, pr.url.as_str(), pr.reused_existing),
            (12, created_as, true)
        );
        assert_eq!(fx.creates().len(), 1, "case {i}");
        assert_replays(&fx.store);
    }
}

// ---- two requests at the same time --------------------------------------------------------------

const ANSWER: &str = "answer-name-check";

/// `rules`, with the first name check answered only after [`let_through`].
fn slow_name_check(mut rules: Vec<Value>) -> Vec<Value> {
    let mut slow = once(repo_is("o/r", "o/r", "main"));
    slow["wait_for_file"] = json!(ANSWER);
    // After the lookup rule: that path contains `repos/o/r` too.
    rules.push(slow);
    rules
}

impl Fx {
    /// A `create_pr` that passed every check so far and now waits for the name check.
    async fn stuck_at_name_check(
        &self,
        r: PrRequest,
    ) -> tokio::task::JoinHandle<Result<PublishedPr, PublishError>> {
        let gh = self.gh.clone().with_limits(LONG, MAX_STDOUT);
        let h = self.spawn(self.service_with(gh), r);
        let deadline = Instant::now() + LONG;
        while self.paths().is_empty() {
            assert!(
                !h.is_finished() && Instant::now() < deadline,
                "no name check"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(self.paths(), ["repos/o/r"]);
        h
    }

    fn let_through(&self) {
        std::fs::write(self.gh_dir().join(ANSWER), "").unwrap();
    }

    /// How the stuck call ends; it must not show a card and must record nothing.
    async fn ends_without_card(
        &self,
        h: tokio::task::JoinHandle<Result<PublishedPr, PublishError>>,
    ) -> Result<PublishedPr, PublishError> {
        let events = self.head();
        self.let_through();
        let deadline = Instant::now() + LONG;
        while !h.is_finished() {
            let cards = self.approvals.pending(&self.task).await.unwrap().len();
            assert_eq!(cards, 0, "the stale request asked for approval");
            assert!(Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(self.head(), events, "no events");
        h.await.unwrap()
    }
}

fn into_develop() -> PrRequest {
    into("develop")
}

/// The other request ended unclear while this one waited for GitHub: its PR may exist. Also when it
/// was looked up meanwhile and not found: another base stays refused in the recording transaction.
#[tokio::test(flavor = "multi_thread")]
async fn unknown_attempt_blocks_a_request_that_passed_the_gate_before() {
    for (late_base, reconciled) in [("main", false), ("develop", false), ("develop", true)] {
        let case = format!("{late_base}, reconciled: {reconciled}");
        let fx = Fx::new("race-unknown", |_| {
            slow_name_check(vec![
                lookup(json!([])),
                once(create(0, "?")),
                create(0, PR_URL),
            ])
        })
        .await;
        let late = fx.stuck_at_name_check(into(late_base)).await;
        let r = fx.approved(fx.service(), req()).await;
        assert!(is_unknown(&r), "{case}: {r:?}");
        if reconciled {
            assert_eq!(fx.reconciled().await, ReconcileFinding::NotApplied);
        }
        let r = fx.ends_without_card(late).await;
        let refused = match &r {
            Err(PublishError::NeedsReconcile) => late_base == "main",
            Err(PublishError::BaseLocked { base }) => late_base == "develop" && base == "main",
            _ => false,
        };
        assert!(refused, "{case}: {r:?}");
        assert_eq!(fx.creates().len(), 1, "{case}");
        assert_replays(&fx.store);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn running_attempt_blocks_a_request_that_passed_the_gate_before() {
    let fx = Fx::new("race-started", |_| {
        slow_name_check(vec![
            lookup(json!([])),
            once(create(0, PR_URL)),
            create(0, "https://github.com/o/r/pull/13"),
        ])
    })
    .await;
    let late = fx.stuck_at_name_check(into_develop()).await;
    let (created, end) = (
        Arc::new(tokio::sync::Notify::new()),
        Arc::new(tokio::sync::Notify::new()),
    );
    let (c, e) = (created.clone(), end.clone());
    let hook: EffectHook = Arc::new(move |at| {
        let (c, e) = (c.clone(), e.clone());
        Box::pin(async move {
            if at == EffectPoint::AfterPrCreate {
                c.notify_one();
                e.notified().await;
            }
        })
    });
    let running = fx.spawn(fx.service().with_effect_hook_for_tests(hook), req());
    fx.decide(UserDecision::Approve).await;
    tokio::time::timeout(LONG, created.notified())
        .await
        .unwrap();
    assert_eq!(fx.pr_op().state, OperationState::Started);
    let r = fx.ends_without_card(late).await;
    assert!(matches!(r, Err(PublishError::InProgress)), "{r:?}");
    end.notify_one();
    let pr = tokio::time::timeout(LONG, running).await.unwrap().unwrap();
    assert_eq!(pr.unwrap().number, 12);
    assert_eq!(fx.creates().len(), 1);
    assert_replays(&fx.store);
}

/// Same base: what the other request left decides, as if this one had started after it.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_that_waited_follows_the_latest_attempt() {
    let done = Fx::new("race-done", |_| {
        slow_name_check(vec![lookup(json!([])), create(0, PR_URL)])
    })
    .await;
    let late = done.stuck_at_name_check(req()).await;
    let pr = done.approved(done.service(), req()).await.unwrap();
    let again = done.ends_without_card(late).await.unwrap();
    assert_eq!((again.number, again.reused_existing), (pr.number, true));
    assert_eq!(done.creates().len(), 1);

    let failed = Fx::new("race-failed", |_| {
        slow_name_check(vec![
            lookup(json!([])),
            once(create(1, "")),
            create(0, PR_URL),
        ])
    })
    .await;
    let late = failed.stuck_at_name_check(req()).await;
    let r = failed.approved(failed.service(), req()).await;
    assert!(matches!(r, Err(PublishError::Gh(GhError::Failed))), "{r:?}");
    let first = failed.pr_op().id;
    failed.let_through();
    let approve = failed.decide(UserDecision::Approve);
    tokio::time::timeout(LONG, approve).await.unwrap();
    let pr = tokio::time::timeout(LONG, late).await.unwrap().unwrap();
    assert_eq!(pr.unwrap().number, 12);
    let evs = failed.new_events();
    let recorded = of_type(&evs, "operation.recorded");
    let supersedes = &recorded[1].payload["supersedes_operation_id"];
    assert_eq!(supersedes, first.as_str());
    assert_replays(&failed.store);
}

/// The push of the round is read again too: the task went through another round meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_round_while_waiting_needs_its_own_push() {
    let mut fx = Fx::new("race-round", |_| {
        slow_name_check(vec![lookup(json!([])), create(0, PR_URL)])
    })
    .await;
    let late = fx.stuck_at_name_check(into_develop()).await;
    fx.approved(fx.service(), req()).await.unwrap();
    fx.move_to(TaskState::Pr, TaskState::Ci, TaskTrigger::PrPublished);
    fx.move_to(TaskState::Ci, TaskState::Running, TaskTrigger::CiFailed);
    fx.running_to_pr();
    let r = fx.ends_without_card(late).await;
    assert!(matches!(r, Err(PublishError::NotPushed)), "{r:?}");
    assert_eq!(fx.creates().len(), 1);
}

// ---- unclear results ----------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn gh_timeout_is_outcome_unknown() {
    let fx = Fx::new("timeout", |_| {
        let mut slow = create(0, PR_URL);
        slow["sleep_ms"] = json!(120_000);
        vec![lookup(json!([])), slow]
    })
    .await;
    let gh = fx
        .gh
        .clone()
        .with_limits(Duration::from_secs(10), MAX_STDOUT);
    let r = fx.approved(fx.service_with(gh), req()).await;
    assert!(is_unknown(&r), "{r:?}");
    assert_eq!(fx.creates().len(), 1, "the timeout hit pr create");
    let evs = fx.new_events();
    let unknown = of_type(&evs, "operation.outcome_unknown");
    assert_eq!(unknown[0].payload["cause"], "killed");
    assert!(of_type(&evs, "operation.failed").is_empty());
    assert!(fx.no_body_file_left());
    // Every other attempt of the task is blocked, also into another base.
    let e = fx.refused(req()).await;
    assert!(matches!(e, PublishError::NeedsReconcile), "{e:?}");
    fx.base_locked("develop", "main").await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread")]
async fn gh_failure_then_lookup_empty_is_failed_none() {
    // The closed PR was there before the call: it does not count as created.
    let fx = Fx::new("fails", |b| {
        vec![
            lookup(json!([row(b, 7, "closed")])),
            once(create(1, "")),
            create(0, PR_URL),
        ]
    })
    .await;
    let r = fx.approved(fx.service(), req()).await;
    assert!(matches!(r, Err(PublishError::Gh(GhError::Failed))), "{r:?}");
    let text = failed_none(&fx);
    assert!(!text.contains("502") && !text.contains("ghp_"), "{text}");
    let first = fx.pr_op();
    assert_eq!(first.state, OperationState::Failed);
    // A retry names the failed attempt and needs its own approval.
    fx.approved(fx.service(), req()).await.unwrap();
    let evs = fx.new_events();
    let recorded = of_type(&evs, "operation.recorded");
    assert_eq!(recorded.len(), 2);
    let supersedes = &recorded[1].payload["supersedes_operation_id"];
    assert_eq!(supersedes, first.id.as_str());
    assert_eq!(of_type(&evs, "approval.resolved").len(), 2);
    no_token(&fx);
    assert_replays(&fx.store);
}

/// `gh` failed after GitHub had created the PR: the lookup finds it.
#[tokio::test(flavor = "multi_thread")]
async fn failed_create_that_landed_is_succeeded() {
    let fx = Fx::new("landed", |b| {
        vec![
            once(lookup(json!([]))),
            lookup(json!([row(b, 12, "open")])),
            create(1, ""),
        ]
    })
    .await;
    let pr = fx.approved(fx.service(), req()).await.unwrap();
    assert_eq!((pr.number, pr.url.as_str()), (12, PR_URL));
    assert_eq!(fx.creates().len(), 1);
}

/// `gh` prints the URL of the PR it created and can still fail afterwards: the URL counts, also
/// when the lookup does not show the PR yet. A URL of another repository never does.
#[tokio::test(flavor = "multi_thread")]
async fn printed_url_counts_whatever_the_exit_status() {
    let mut crash = create(0, PR_URL);
    crash["crash"] = json!(true);
    for (i, answer) in [create(1, PR_URL), crash].into_iter().enumerate() {
        let fx = Fx::new("url-and-error", |_| vec![lookup(json!([])), answer]).await;
        let pr = fx.approved(fx.service(), req()).await.unwrap();
        assert_eq!((pr.number, pr.reused_existing), (12, false), "case {i}");
    }
    let elsewhere = create(1, "https://github.com/x/y/pull/12");
    let fx = Fx::new("other-url", |_| vec![lookup(json!([])), elsewhere]).await;
    let r = fx.approved(fx.service(), req()).await;
    assert!(matches!(r, Err(PublishError::Gh(GhError::Failed))), "{r:?}");
}

/// Exit 0 without a URL of this repository and nothing found, or a failure whose lookup fails:
/// never `failed{none}`.
#[tokio::test(flavor = "multi_thread")]
async fn unreadable_answers_are_outcome_unknown() {
    let other_repo = create(0, "https://github.com/x/y/pull/12");
    let cases = [
        vec![lookup(json!([])), other_repo],
        vec![once(lookup(json!([]))), lookup_fails(), create(1, "")],
    ];
    for (i, rules) in cases.into_iter().enumerate() {
        let fx = Fx::new("unreadable", |_| rules).await;
        let r = fx.approved(fx.service(), req()).await;
        assert!(is_unknown(&r), "case {i}: {r:?}");
        assert_eq!(fx.pr_op().state, OperationState::OutcomeUnknown);
    }
}

/// A `gh` that crashed says nothing about the PR: an empty lookup does not make it `failed`.
#[tokio::test(flavor = "multi_thread")]
async fn crashed_gh_is_outcome_unknown() {
    let fx = Fx::new("gh-crash", |_| {
        let mut crash = create(0, "");
        crash["crash"] = json!(true);
        vec![lookup(json!([])), crash]
    })
    .await;
    let r = fx.approved(fx.service(), req()).await;
    assert!(is_unknown(&r), "{r:?}");
    assert_eq!(fx.creates().len(), 1);
    assert_eq!(fx.pr_op().state, OperationState::OutcomeUnknown);
}

/// No process ran, so nothing can have been created: `failed{none}` without another lookup.
#[tokio::test(flavor = "multi_thread")]
async fn gh_that_cannot_start_is_failed_none() {
    let fx = Fx::new("gh-gone", |_| {
        let mut last = repo_is("o/r", "o/r", "main");
        last["remove_self"] = json!(true);
        vec![
            lookup(json!([])),
            create(0, PR_URL),
            once(repo_is("o/r", "o/r", "main")),
            last,
        ]
    })
    .await;
    let r = fx.approved(fx.service(), req()).await;
    assert!(
        matches!(r, Err(PublishError::Gh(GhError::NotFound))),
        "{r:?}"
    );
    let text = failed_none(&fx);
    assert_eq!(text, GhError::NotFound.to_string());
    assert!(!fx.gh_exe.exists() && fx.creates().is_empty());
    assert_eq!(fx.paths().len(), 3, "name, lookup, name");
    assert!(fx.no_body_file_left());
}

// ---- reconciliation -----------------------------------------------------------------------------

/// A task whose `pr_create` is `outcome_unknown`.
async fn undecided(tag: &str) -> (Fx, OperationId) {
    let fx = Fx::new(tag, |_| vec![lookup(json!([])), create(0, "?")]).await;
    let r = fx.approved(fx.service(), req()).await;
    assert!(is_unknown(&r), "{r:?}");
    let op = fx.pr_op().id;
    (fx, op)
}

/// Each finding with its evidence; the probe never writes to GitHub. `applied` comes last: the
/// others allow the superseding attempt that sets up the next case. (An open PR that is not a
/// draft: `retry_after_crash_finds_pr`.)
#[tokio::test(flavor = "multi_thread")]
async fn reconcile_findings() {
    use ReconcileFinding::*;
    let (fx, _) = undecided("findings").await;
    let b = fx.plan.branch.clone();
    let mut draft = row(&b, 12, "open");
    draft["draft"] = json!(true);
    let mut merged = row(&b, 7, "closed");
    merged["merged_at"] = json!("2026-12-01T00:00:00Z");
    let mut no_name = moved_to("");
    no_name["exit"] = json!(1);
    let cases = [
        ("none", vec![lookup(json!([]))], NotApplied),
        (
            "closed",
            vec![lookup(json!([row(&b, 7, "closed")]))],
            Undeterminable,
        ),
        ("merged", vec![lookup(json!([merged]))], Undeterminable),
        ("down", vec![lookup_fails()], Undeterminable),
        (
            "renamed",
            vec![
                lookup(json!([row_in("o/renamed", &b, 12, "open")])),
                moved_to("o/renamed"),
            ],
            Undeterminable,
        ),
        (
            "transferred",
            vec![lookup(json!([])), moved_to("n/r")],
            Undeterminable,
        ),
        ("unnamed", vec![lookup(json!([])), no_name], Undeterminable),
        ("draft", vec![lookup(json!([draft]))], Applied),
    ];
    for (i, (case, rules, want)) in cases.into_iter().enumerate() {
        if i > 0 {
            fx.script(vec![lookup(json!([])), create(0, "?")]);
            let r = fx.approved(fx.service(), req()).await;
            assert!(is_unknown(&r), "{case}: {r:?}");
        }
        let op = fx.ops(OperationKind::PrCreate).pop().unwrap().id;
        fx.script(rules);
        let result = fx.service().reconcile(&op).await.unwrap();
        assert_eq!(result.finding, want, "{case}");
        let evs = fx.new_events();
        let last = evs.last().unwrap();
        assert_eq!(
            (ty(last), last.actor.kind),
            ("operation.reconciled", ActorKind::Integration)
        );
        assert_eq!(last.payload["operation_id"], op.as_str());
        let evidence = result.evidence.as_str();
        assert_eq!(last.payload["evidence"], evidence, "{case}");
        match want {
            Applied => assert_eq!(evidence, PR_URL),
            NotApplied => assert_eq!(evidence, format!("no pull request of {b} in o/r")),
            Undeterminable => assert!(!evidence.contains("401"), "{evidence}"),
        }
        assert_eq!(
            fx.creates().len(),
            i + 1,
            "{case}: the probe creates nothing"
        );
        let again = fx.service().reconcile(&op).await;
        assert!(
            matches!(again, Err(PublishError::NotReconcilable)),
            "{again:?}"
        );
    }
    no_token(&fx);
    assert_replays(&fx.store);
}

/// "None in the repository `origin` names now" says nothing about the one the attempt went to.
#[tokio::test(flavor = "multi_thread")]
async fn reconcile_after_origin_changed_is_undeterminable() {
    let none_of = |owner: &str, name: &str| {
        let mut rule = lookup(json!([]));
        rule["contains"] = json!(format!(
            "repos/{owner}/{name}/pulls?state=all&head={owner}:"
        ));
        rule
    };
    let (fx, op) = undecided("other-origin").await;
    let calls = fx.gh_calls().len();
    fx.set_origin("x/y");
    fx.script(vec![none_of("x", "y"), repo_is("x/y", "x/y", "main")]);
    let finding = fx.service().reconcile(&op).await.unwrap().finding;
    assert_eq!(finding, ReconcileFinding::Undeterminable);
    assert_eq!(fx.gh_calls().len(), calls, "not looked up elsewhere");

    let (fx, op) = undecided("same-origin").await;
    fx.set_origin("O/R");
    fx.script(vec![none_of("O", "R"), repo_is("O/R", "o/r", "main")]);
    let finding = fx.service().reconcile(&op).await.unwrap().finding;
    assert_eq!(finding, ReconcileFinding::NotApplied, "only the spelling");
}

/// An operation recorded for another head branch is not decided by looking up this one.
#[tokio::test(flavor = "multi_thread")]
async fn reconcile_of_another_head_branch_refused() {
    let fx = Fx::new("other-ref", |_| vec![lookup(json!([]))]).await;
    let request = OperationRequest {
        task_id: fx.task.clone(),
        kind: OperationKind::PrCreate,
        target: json!({ "description": "create PR in o/r", "ref": "agentdock/other",
                        "base": "main" }),
        reconcile_strategy: ReconcileStrategy::PrLookupByHead,
        return_state: Some(ApprovalReturnState::Pr),
        supersedes_operation_id: None,
    };
    let approvals = fx.approvals.clone();
    let h = tokio::spawn(async move {
        approvals
            .execute_guarded(request, || async {
                EffectOutcome::Unknown { error: "?".into() }
            })
            .await
    });
    fx.decide(UserDecision::Approve).await;
    assert!(matches!(h.await.unwrap(), Err(GuardError::OutcomeUnknown)));
    let events = fx.head();
    let r = fx.service().reconcile(&fx.pr_op().id).await;
    assert!(matches!(r, Err(PublishError::NotReconcilable)), "{r:?}");
    assert_eq!(fx.head(), events, "nothing recorded");
    assert!(fx.gh_calls().is_empty());
}

/// `not_applied` allows a new attempt, but only as a superseding operation with a new approval.
#[tokio::test(flavor = "multi_thread")]
async fn superseding_create_after_not_applied() {
    let (fx, op) = undecided("supersede").await;
    fx.service().reconcile(&op).await.unwrap();
    fx.script(vec![lookup(json!([])), create(0, PR_URL)]);
    let pr = fx.approved(fx.service(), req()).await.unwrap();
    assert_eq!(pr.number, 12);
    let evs = fx.new_events();
    let recorded = of_type(&evs, "operation.recorded");
    let supersedes = &recorded[1].payload["supersedes_operation_id"];
    assert_eq!(supersedes, op.as_str());
    assert_replays(&fx.store);
}

// ---- another base after an unclear attempt (owner decision, 2026-12-23) --------------------------

/// The first attempt opened #12 into `main`, but GitHub's list misses it all along. Whatever
/// follows, another base is refused until something certain is known; `main` follows Rule 5.
#[tokio::test(flavor = "multi_thread")]
async fn another_base_is_refused_after_an_unclear_attempt() {
    let (fx, _) = undecided("other-base").await;
    fx.base_locked("develop", "main").await;
    let e = fx.refused(req()).await;
    assert!(matches!(e, PublishError::NeedsReconcile), "{e:?}");

    assert_eq!(fx.reconciled().await, ReconcileFinding::NotApplied);
    fx.base_locked("develop", "main").await;
    assert_eq!(fx.creates().len(), 1, "the one that opened #12");

    // GitHub refuses the duplicate: certain for this attempt, not for the first one.
    fx.script(vec![lookup(json!([])), create(1, "")]);
    let r = fx.approved(fx.service(), req()).await;
    assert!(matches!(r, Err(PublishError::Gh(GhError::Failed))), "{r:?}");
    assert_eq!(failed_none(&fx), GhError::Failed.to_string());
    fx.base_locked("develop", "main").await;

    // So does an attempt that never started.
    let h = fx.spawn(fx.service(), req());
    fx.decide(UserDecision::Deny).await;
    let r = tokio::time::timeout(LONG, h).await.unwrap().unwrap();
    let denied = matches!(r, Err(PublishError::Guard(GuardError::Denied)));
    assert!(denied, "{r:?}");
    fx.base_locked("develop", "main").await;

    fx.script(vec![lookup_fails(), create(0, "?")]);
    let r = fx.approved(fx.service(), req()).await;
    assert!(matches!(r, Err(PublishError::Gh(GhError::Failed))), "{r:?}");
    fx.base_locked("develop", "main").await;

    // The list shows #12 at last: that is the pull request, and only then another base is a new
    // question, answered as before (it is still open: reused).
    let open = row(&fx.plan.branch, 12, "open");
    fx.script(vec![lookup(json!([open.clone()])), create(0, "?")]);
    let pr = fx.approved(fx.service(), req()).await.unwrap();
    assert_eq!((pr.number, pr.reused_existing), (12, true));
    fx.script(vec![lookup(json!([])), pull("o/r", open), create(0, "?")]);
    let pr = fx.approved(fx.service(), into_develop()).await.unwrap();
    assert_eq!((pr.number, pr.reused_existing), (12, true));
    assert_eq!(fx.creates().len(), 2, "never one into another base");
    assert_replays(&fx.store);
}

/// `undeterminable` lets the user decide about the same base only.
#[tokio::test(flavor = "multi_thread")]
async fn another_base_is_refused_after_undeterminable() {
    let (fx, _) = undecided("other-base-undeterminable").await;
    fx.script(vec![lookup_fails()]);
    assert_eq!(fx.reconciled().await, ReconcileFinding::Undeterminable);
    fx.script(vec![lookup(json!([])), create(0, PR_URL)]);
    fx.base_locked("develop", "main").await;
    let pr = fx.approved(fx.service(), req()).await.unwrap();
    assert_eq!((pr.number, pr.reused_existing), (12, false));
    // Certain now: once it is closed, another base is possible as before.
    fx.script(vec![
        lookup(json!([])),
        pull("o/r", row(&fx.plan.branch, 12, "closed")),
        create(0, "https://github.com/o/r/pull/13"),
    ]);
    let pr = fx.approved(fx.service(), into_develop()).await.unwrap();
    assert_eq!((pr.number, pr.reused_existing), (13, false));
    assert_eq!(fx.creates().len(), 3);
    assert_replays(&fx.store);
}

/// The pull request of the unclear attempt was found: another base follows the rules of a recorded
/// one.
#[tokio::test(flavor = "multi_thread")]
async fn another_base_is_possible_after_applied() {
    let (fx, _) = undecided("other-base-applied").await;
    fx.base_locked("develop", "main").await;
    let b = fx.plan.branch.clone();
    fx.script(vec![lookup(json!([row(&b, 12, "open")]))]);
    assert_eq!(fx.reconciled().await, ReconcileFinding::Applied);
    fx.script(vec![
        lookup(json!([])),
        pull("o/r", row(&b, 12, "closed")),
        create(0, "https://github.com/o/r/pull/13"),
    ]);
    let pr = fx.approved(fx.service(), into_develop()).await.unwrap();
    assert_eq!((pr.number, pr.reused_existing), (13, false));
}

/// Nothing was sent, and nothing before it was unclear: every base stays possible.
#[tokio::test(flavor = "multi_thread")]
async fn another_base_is_possible_after_a_certain_failure() {
    let fx = Fx::new("other-base-failed", |_| {
        vec![lookup(json!([])), once(create(1, "")), create(0, PR_URL)]
    })
    .await;
    let r = fx.approved(fx.service(), req()).await;
    assert!(matches!(r, Err(PublishError::Gh(GhError::Failed))), "{r:?}");
    let pr = fx.approved(fx.service(), into_develop()).await.unwrap();
    assert_eq!((pr.number, pr.reused_existing), (12, false));
    assert_eq!(fx.creates().len(), 2);
}

/// The unclear attempt is not the task's first one: its own base counts. An earlier pull request
/// into another base is still returned (Rule 5), nothing is created.
#[tokio::test(flavor = "multi_thread")]
async fn the_base_of_the_unclear_attempt_counts() {
    let fx = Fx::new("other-base-later", |_| {
        vec![lookup(json!([])), create(0, PR_URL)]
    })
    .await;
    fx.approved(fx.service(), req()).await.unwrap();
    let closed = pull("o/r", row(&fx.plan.branch, 12, "closed"));
    fx.script(vec![lookup(json!([])), closed, create(0, "?")]);
    let r = fx.approved(fx.service(), into_develop()).await;
    assert!(is_unknown(&r), "{r:?}");
    assert_eq!(fx.reconciled().await, ReconcileFinding::NotApplied);
    fx.base_locked("trunk", "develop").await;
    let pr = fx.without_approval(req()).await.unwrap();
    assert_eq!((pr.number, pr.state), (12, Some(PrState::Closed)));
}

/// AgentDock does not normalize a base: it is recorded, compared and sent as written. Another
/// spelling is another base, also when GitHub would take it for the same branch.
#[tokio::test(flavor = "multi_thread")]
async fn another_spelling_of_the_base_is_another_base() {
    let (fx, _) = undecided("other-base-spelling").await;
    fx.reconciled().await;
    for other in ["refs/heads/main", "heads/main", "Main", "MAIN"] {
        fx.base_locked(other, "main").await;
    }
    // No base is the default branch: the same one here, another one after it was changed.
    let mut unnamed = req();
    unnamed.base = None;
    fx.script(vec![
        lookup(json!([])),
        create(0, PR_URL),
        repo_is("o/r", "o/r", "trunk"),
    ]);
    let e = fx.refused(unnamed.clone()).await;
    assert!(
        matches!(&e, PublishError::BaseLocked { base } if base == "main"),
        "{e:?}"
    );
    fx.script(vec![lookup(json!([])), create(0, PR_URL)]);
    let pr = fx.approved(fx.service(), unnamed).await.unwrap();
    assert_eq!((pr.number, pr.reused_existing), (12, false));
}

/// One task's unclear attempt says nothing about another task of the same project.
#[tokio::test(flavor = "multi_thread")]
async fn another_task_keeps_its_own_choice_of_base() {
    let (mut fx, _) = undecided("other-base-tasks").await;
    fx.reconciled().await;
    let first = (fx.task.clone(), fx.plan.clone());
    fx.task = TaskId::generate();
    fx.plan = fx
        .mgr
        .plan(fx.src.to_str().unwrap(), &fx.task)
        .await
        .unwrap();
    fx.start_task().await;
    fx.push_succeeds().await;
    fx.script(vec![lookup(json!([])), create(0, PR_URL)]);
    let pr = fx.approved(fx.service(), into_develop()).await.unwrap();
    assert_eq!((pr.number, pr.reused_existing), (12, false));
    // Nor does the other task's success end the first one's uncertainty.
    (fx.task, fx.plan) = first;
    fx.base_locked("develop", "main").await;
}

/// The decision is read from the store: a restart of the app changes nothing.
#[tokio::test(flavor = "multi_thread")]
async fn another_base_is_refused_after_a_restart() {
    migrate_own_db();
    let (mut fx, _) = undecided("other-base-restart").await;
    let dir = fx.dir.take();
    let (base, task, project, gh_exe) = (
        fx.base.clone(),
        fx.task.clone(),
        fx.project.clone(),
        fx.gh_exe.clone(),
    );
    drop(fx);
    let mut fx = Fx::open(&base, task, project, &gh_exe).await;
    fx.dir = dir;
    fx.store.recover(Timestamp::now()).unwrap();
    assert_eq!(fx.reconciled().await, ReconcileFinding::NotApplied);
    fx.resume_into_pr();
    fx.base_locked("develop", "main").await;
    assert_eq!(fx.creates().len(), 1, "pr create ran once");
    fx.script(vec![lookup(json!([])), create(0, PR_URL)]);
    let pr = fx.approved(fx.service(), req()).await.unwrap();
    assert_eq!((pr.number, pr.reused_existing), (12, false));
    assert_replays(&fx.store);
}

/// A second PR round needs its own push; then the recorded PR is returned, never a new one.
#[tokio::test(flavor = "multi_thread")]
async fn second_round_needs_a_push_and_keeps_the_pr() {
    let mut fx = Fx::new("round-2", |_| {
        vec![once(lookup(json!([]))), create(0, PR_URL)]
    })
    .await;
    let pr = fx.approved(fx.service(), req()).await.unwrap();
    fx.move_to(TaskState::Pr, TaskState::Ci, TaskTrigger::PrPublished);
    fx.move_to(TaskState::Ci, TaskState::Running, TaskTrigger::CiFailed);
    fx.running_to_pr();
    let e = fx.refused(req()).await;
    assert!(matches!(e, PublishError::NotPushed), "{e:?}");
    fx.push_succeeds().await;
    let again = fx.without_approval(req()).await.unwrap();
    assert_eq!((again.number, again.reused_existing), (pr.number, true));
    assert_replays(&fx.store);
}

// ---- crash (a child process is killed right after `gh pr create` returned) ----------------------

/// Killed on drop so a failing test leaves no process behind.
struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn crash_child() {
    let var = |n: &str| std::env::var(n).unwrap();
    let fx = Fx::open(
        Path::new(&var(CHILD_DIR)),
        TaskId::parse(&var(CHILD_TASK)).unwrap(),
        ProjectId::parse(&var(CHILD_PROJECT)).unwrap(),
        Path::new(&var(CHILD_GH)),
    )
    .await;
    let hook: EffectHook = Arc::new(|at| {
        Box::pin(async move {
            if at == EffectPoint::AfterPrCreate {
                println!("READY-TO-DIE");
                std::io::stdout().flush().unwrap();
                tokio::time::sleep(Duration::from_secs(120)).await;
            }
        })
    });
    let svc = fx.service().with_effect_hook_for_tests(hook);
    let _ = fx.approved(svc, req()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn retry_after_crash_finds_pr() {
    migrate_own_db();
    if std::env::var_os(CHILD_DIR).is_some() {
        return crash_child().await;
    }
    let mut fx = Fx::new("crash", |b| {
        vec![
            once(lookup(json!([]))),
            lookup(json!([row(b, 12, "open")])),
            create(0, PR_URL),
        ]
    })
    .await;
    let dir = fx.dir.take().unwrap();
    let (base, task, project, gh_exe) = (
        fx.base.clone(),
        fx.task.clone(),
        fx.project.clone(),
        fx.gh_exe.clone(),
    );
    drop(fx);
    let mut child = KillOnDrop(
        Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "retry_after_crash_finds_pr"])
            .args(["--nocapture", "--test-threads=1"])
            .env(CHILD_DIR, &base)
            .env(CHILD_GH, &gh_exe)
            .env(CHILD_TASK, task.as_str())
            .env(CHILD_PROJECT, project.as_str())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    // libtest prints the test name on the same line: `test <name> ... READY-TO-DIE`.
    let ready = BufReader::new(child.0.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .any(|l| l.trim_end().ends_with("READY-TO-DIE"));
    assert!(ready, "the child did not reach the effect");
    drop(child);

    let mut fx = Fx::open(&base, task, project, &gh_exe).await;
    fx.dir = Some(dir);
    fx.store.recover(Timestamp::now()).unwrap();
    assert_eq!(fx.creates().len(), 1);
    assert_eq!(fx.pr_op().state, OperationState::OutcomeUnknown);
    let finding = fx
        .service()
        .reconcile(&fx.pr_op().id)
        .await
        .unwrap()
        .finding;
    assert_eq!(finding, ReconcileFinding::Applied);
    assert_eq!(fx.pr_op().state, OperationState::ReconciledApplied);

    // The user resumes into `pr` and asks again: the reconciled PR is returned.
    fx.resume_into_pr();
    let again = fx.without_approval(req()).await.unwrap();
    assert_eq!((again.number, again.url.as_str()), (12, PR_URL));
    assert!(again.reused_existing);
    assert_eq!(fx.creates().len(), 1, "pr create ran once");
    assert_replays(&fx.store);
}

// ---- body files a killed host left --------------------------------------------------------------

#[cfg(unix)]
fn link_dir(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[cfg(windows)]
fn link_dir(target: &Path, link: &Path) {
    junction::create(target, link).unwrap();
}

/// Only regular files with exactly the name `create_pr` gives go; links are neither followed nor
/// removed.
#[test]
fn sweep_removes_only_left_behind_body_files() {
    let dir = TempDir::new("sweep");
    let bodies = dir.path().join("pr 內文");
    sweep_body_files(&bodies);
    assert!(!bodies.exists(), "a missing directory stays missing");
    std::fs::create_dir_all(&bodies).unwrap();
    let write = |name: &str| std::fs::write(bodies.join(name), "x").unwrap();
    for name in ["pr-body-aB3xYz.md", "pr-body-000000.md"] {
        write(name);
    }
    let kept = [
        "pr-body-.md",
        "pr-body-aB3xY.md",
        "pr-body-aB3xYzz.md",
        "pr-body-aB3 Yz.md",
        "pr-body-aB3xYz.txt",
        "my-pr-body-aB3xYz.md",
        "notes.md",
    ];
    for name in kept {
        write(name);
    }
    std::fs::create_dir(bodies.join("pr-body-folder.md")).unwrap();
    let elsewhere = dir.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("pr-body-aB3xYz.md"), "mine").unwrap();
    let link = bodies.join("pr-body-linked.md");
    link_dir(&elsewhere, &link);

    sweep_body_files(&bodies);
    let mut left: Vec<String> = std::fs::read_dir(&bodies)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    let mut want: Vec<String> = kept.map(str::to_owned).to_vec();
    want.extend(["pr-body-folder.md".into(), "pr-body-linked.md".into()]);
    want.sort();
    assert_eq!(left, want);
    assert!(elsewhere.join("pr-body-aB3xYz.md").exists());

    // The directory itself is a link: nothing behind it is touched.
    sweep_body_files(&link);
    assert!(elsewhere.join("pr-body-aB3xYz.md").exists());
}

/// A symbolic link to a file, where the system lets this user create one.
#[test]
fn sweep_leaves_file_links() {
    let dir = TempDir::new("sweep-link");
    let target = dir.path().join("target.md");
    std::fs::write(&target, "mine").unwrap();
    let bodies = dir.path().join("bodies");
    std::fs::create_dir(&bodies).unwrap();
    let link = bodies.join("pr-body-aB3xYz.md");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &link).unwrap();
    #[cfg(windows)]
    if let Err(e) = std::os::windows::fs::symlink_file(&target, &link) {
        assert!(
            e.raw_os_error() == Some(1314)
                && std::env::var_os("AGENTDOCK_ALLOW_SYMLINK_SKIP").is_some(),
            "{e}"
        );
        eprintln!("skipped: no right to create symbolic links");
        return;
    }
    sweep_body_files(&bodies);
    assert!(std::fs::symlink_metadata(&link).is_ok(), "the link stays");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "mine");
}
