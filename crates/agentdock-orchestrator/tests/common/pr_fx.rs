//! The P8-4 fixture of the `pr` phase: a [`Fx`] whose project has P7-3's **fake** `gh` and
//! `origin` = `https://github.com/o/r.git` (as text only: no git network command runs, no real
//! `gh` is started and no token is passed), and one task taken to `pr` by events alone, so no
//! agent runs. A push or a PR creation is recorded through `execute_guarded` with an effect that
//! does nothing.
#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agentdock_core::payload::check::CheckFinishState;
use agentdock_core::payload::operation::ReconcileFinding;
use agentdock_core::payload::task::{AutoResumePolicy, CheckpointWorktree};
use agentdock_core::payload::{
    CheckFinishedPayload, CheckStartedPayload, OperationReconciledPayload,
    TaskCheckpointRecordedPayload, TaskCreatedPayload,
};
use agentdock_core::{
    ActorKind, AdapterId, ApprovalReturnState, AuthorityId, CheckId, CheckOrigin, CheckpointId,
    EventBody, GitSha, OperationId, OperationKind, ReconcileStrategy, TaskId, TaskState,
    TaskTrigger,
};
use agentdock_integrations::github::read::PrState;
use agentdock_integrations::github::{Gh, MAX_STDOUT};
use agentdock_orchestrator::{
    ApprovalService, EffectOutcome, GuardError, OperationRequest, SystemClock, UserDecision,
    DEFAULT_ACP_TTL,
};
use serde_json::{json, Value};

use super::task_fx::{add_worktree, git_ok, Fx, Opts, LONG};
use super::{append_mixed, fake_gh_bin, install_exe, task_change, ADAPTER};

/// `origin`'s repository.
pub const REPO: &str = "o/r";

/// A commit id that names no commit: `n` as 40 hex digits.
pub fn sha(n: u32) -> String {
    format!("{n:040x}")
}

pub fn pr_url(slug: &str, number: u64) -> String {
    format!("https://github.com/{slug}/pull/{number}")
}

/// `gh api repos/<slug>/pulls/<number>` answering that PR in `state` with head `head`.
pub fn pull(slug: &str, number: u64, state: PrState, head: &str) -> Value {
    let (open, draft, merged_at) = match state {
        PrState::Open => ("open", false, Value::Null),
        PrState::Draft => ("open", true, Value::Null),
        PrState::Closed => ("closed", false, Value::Null),
        PrState::Merged => ("closed", false, json!("2026-11-17T02:00:07Z")),
    };
    let row = json!({ "number": number, "html_url": pr_url(slug, number), "state": open,
        "draft": draft, "merged_at": merged_at,
        "head": { "ref": "task", "sha": head, "repo": { "full_name": slug } },
        "base": { "ref": "main" }, "user": { "login": "someone" } });
    json!({ "argv_prefix": ["api", "--method", "GET"],
            "contains": format!("repos/{slug}/pulls/{number}"), "stdout": row.to_string() })
}

/// The link of every row of [`checks`].
pub const CHECK_LINK: &str = "https://github.com/o/r/actions/runs/7";
/// The last argument of a `gh pr checks` call, as [`PrFx::gh_paths`] lists it.
pub const CHECK_FIELDS: &str = "name,state,bucket,link,workflow";

/// `gh pr checks 12` answering `(workflow, name, bucket)` rows.
pub fn checks(rows: &[(&str, &str, &str)]) -> Value {
    let rows: Vec<Value> = rows
        .iter()
        .map(|(workflow, name, bucket)| {
            json!({ "workflow": workflow, "name": name, "bucket": bucket, "link": CHECK_LINK })
        })
        .collect();
    json!({ "argv_prefix": ["pr", "checks", "12"], "stdout": Value::from(rows).to_string() })
}

/// `gh pr checks 12` of a pull request without checks.
pub fn no_checks() -> Value {
    json!({ "argv_prefix": ["pr", "checks", "12"], "exit": 1,
            "stderr": "no checks reported on the 'task' branch" })
}

/// `rule` for its first `uses` calls; a later rule answers the others.
pub fn times(uses: u64, mut rule: Value) -> Value {
    rule["max_uses"] = json!(uses);
    rule
}

/// `rule`, answered only once [`PrFx::let_through`] was called with `file`.
pub fn held(mut rule: Value, file: &str) -> Value {
    rule["wait_for_file"] = json!(file);
    rule
}

fn approvals(fx: &Fx) -> Arc<ApprovalService> {
    Arc::new(ApprovalService::new(
        fx.store.clone(),
        fx.app_data.join("policy.json"),
        Arc::new(SystemClock),
        DEFAULT_ACP_TTL,
    ))
}

fn move_event(from: TaskState, to: TaskState, trigger: TaskTrigger) -> (ActorKind, EventBody) {
    let actor = match (from, to) {
        (TaskState::Review, _) => ActorKind::User,
        (_, TaskState::Ci) => ActorKind::Integration,
        _ => ActorKind::Orchestrator,
    };
    let change = task_change(from, to, trigger);
    (actor, EventBody::TaskStateChanged(change))
}

pub struct PrFx {
    pub fx: Fx,
    /// In `pr`, with no push and no pull request yet.
    pub task: TaskId,
    pub branch: String,
    /// Not the service's own: it only writes the events of the operations below. A test whose
    /// `TaskService` must find them running puts [`Fx::approvals`] here.
    pub approvals: Arc<ApprovalService>,
    gh_dir: PathBuf,
}

impl std::ops::Deref for PrFx {
    type Target = Fx;

    fn deref(&self) -> &Fx {
        &self.fx
    }
}

impl PrFx {
    /// The operations of a `task` that `fx`'s own service took this far, with no `gh`.
    pub fn of(fx: Fx, task: TaskId) -> PrFx {
        let approvals = approvals(&fx);
        let branch = fx.store.task(&task).unwrap().unwrap().branch.unwrap();
        let gh_dir = fx.dir.path().to_path_buf();
        PrFx {
            fx,
            task,
            branch,
            approvals,
            gh_dir,
        }
    }

    /// A fixture whose services have the fake `gh`, and the directory of it.
    async fn with_gh(tag: &str, opts: Opts) -> (Fx, PathBuf) {
        // `Fx::with` moves the home directory, which `cargo build` needs.
        let gh_bin = fake_gh_bin();
        let hooks = opts.hooks.clone();
        let mut fx = Fx::with(tag, opts).await;
        let origin = format!("https://github.com/{REPO}.git");
        git_ok(&fx.src, &["remote", "add", "origin", &origin]);
        let gh_exe = install_exe(&fx.dir, &gh_bin, "gh");
        let gh = Gh::discover(Some(&gh_exe), &[]).await.unwrap();
        fx.gh = Some(gh.with_limits(LONG, MAX_STDOUT));
        fx.svc = Some(fx.build(hooks));
        (fx, gh_exe.parent().unwrap().to_path_buf())
    }

    /// [`PrFx::published`] for a task of the service itself, whose implementation session is idle
    /// after its first prompt (`SAY: ok`).
    pub async fn published_with_agent(tag: &str, opts: Opts) -> PrFx {
        let (fx, gh_dir) = PrFx::with_gh(tag, opts).await;
        let (task, _) = fx.running_idle("SAY: ok").await;
        let mut fx = PrFx::of(fx, task);
        fx.gh_dir = gh_dir;
        fx.running_to_pr();
        fx.push_succeeds(&sha(1)).await;
        fx.pr_created(12, "main").await;
        fx
    }

    pub async fn new(tag: &str) -> PrFx {
        let (fx, gh_dir) = PrFx::with_gh(tag, Opts::default()).await;
        let approvals = approvals(&fx);

        let task = TaskId::generate();
        let plan = fx.mgr.plan(fx.src.to_str().unwrap(), &task).await.unwrap();
        add_worktree(&plan);
        let fx = PrFx {
            fx,
            task,
            branch: plan.branch.clone(),
            approvals,
            gh_dir,
        };
        let created = EventBody::TaskCreated(TaskCreatedPayload {
            objective: "P8-4 publish gate".into(),
            state: TaskState::Queued,
            issue_url: None,
            branch: Some(plan.branch),
            worktree_path: Some(plan.path.to_string_lossy().into_owned()),
            adapter_id: Some(AdapterId::parse(ADAPTER).unwrap()),
            auto_resume_policy: AutoResumePolicy {
                on_quota_reset: false,
                on_rate_limit: false,
            },
        });
        use TaskState::{Preparing, Queued, Running};
        fx.append_all(vec![
            (ActorKind::User, created),
            move_event(Queued, Preparing, TaskTrigger::Scheduled),
            move_event(Preparing, Running, TaskTrigger::SessionReady),
        ]);
        fx.running_to_pr();
        fx
    }

    /// [`PrFx::new`], then a push of `sha(1)` and PR 12 of [`REPO`], both recorded as succeeded.
    pub async fn published(tag: &str) -> PrFx {
        let fx = PrFx::new(tag).await;
        fx.push_succeeds(&sha(1)).await;
        fx.pr_created(12, "main").await;
        fx
    }

    pub fn append(&self, actor: ActorKind, body: EventBody) {
        self.append_all(vec![(actor, body)]);
    }

    pub fn move_to(&self, from: TaskState, to: TaskState, trigger: TaskTrigger) {
        self.append_all(vec![move_event(from, to, trigger)]);
    }

    /// One transaction with `events` in order.
    fn append_all(&self, events: Vec<(ActorKind, EventBody)>) {
        let (fx, task) = (&self.fx, &self.task);
        append_mixed(&fx.store, &fx.project, task, None, events).unwrap();
    }

    /// T13, one passed local check, T23, T28: a new PR round.
    pub fn running_to_pr(&self) {
        use TaskState::{Pr, Review, Running, Verifying};
        let check_id = CheckId::generate();
        let started = EventBody::CheckStarted(CheckStartedPayload {
            check_id: check_id.clone(),
            name: "unit".into(),
            origin: CheckOrigin::Local,
            command: Some(vec!["cargo".into(), "test".into()]),
            cwd: Some(".".into()),
            external_url: None,
        });
        let finished = EventBody::CheckFinished(CheckFinishedPayload {
            check_id,
            state: CheckFinishState::Passed,
            exit_code: Some(0),
            duration_ms: Some(10),
            artifact: None,
        });
        self.append_all(vec![
            move_event(Running, Verifying, TaskTrigger::ImplementationDone),
            (ActorKind::Orchestrator, started),
            (ActorKind::Orchestrator, finished),
            move_event(Verifying, Review, TaskTrigger::ChecksPassed),
            move_event(Review, Pr, TaskTrigger::ReviewPassed),
        ]);
    }

    /// T38 by events alone, then a new PR round.
    pub fn sent_back_to_pr(&self) {
        self.move_to(TaskState::Ci, TaskState::Running, TaskTrigger::CiFailed);
        self.running_to_pr();
    }

    pub fn state(&self) -> TaskState {
        self.fx.state(&self.task)
    }

    // ---- operations ---------------------------------------------------------------------------

    /// One operation of the task whose effect ends with `outcome` without doing anything. It
    /// waits for the user's approval ([`PrFx::decide`]).
    pub fn start(
        &self,
        kind: OperationKind,
        target: Value,
        outcome: EffectOutcome,
    ) -> tokio::task::JoinHandle<Result<Value, GuardError>> {
        self.start_until(kind, target, outcome, std::future::ready(()))
    }

    /// [`PrFx::start`] with an effect that runs until `end`.
    pub fn start_until(
        &self,
        kind: OperationKind,
        target: Value,
        outcome: EffectOutcome,
        end: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> tokio::task::JoinHandle<Result<Value, GuardError>> {
        let reconcile_strategy = match kind {
            OperationKind::GitPush => ReconcileStrategy::RemoteRefCompare,
            OperationKind::PrCreate => ReconcileStrategy::PrLookupByHead,
            _ => ReconcileStrategy::None,
        };
        let return_state = match self.state() {
            TaskState::Running => ApprovalReturnState::Running,
            TaskState::Ci => ApprovalReturnState::Ci,
            _ => ApprovalReturnState::Pr,
        };
        let req = OperationRequest {
            task_id: self.task.clone(),
            kind,
            target,
            reconcile_strategy,
            return_state: Some(return_state),
            supersedes_operation_id: None,
        };
        let approvals = self.approvals.clone();
        tokio::spawn(async move {
            approvals
                .execute_guarded(req, move || async move {
                    end.await;
                    outcome
                })
                .await
        })
    }

    pub async fn decide(&self, decision: UserDecision) {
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

    /// The operation recorded last.
    pub fn last_operation(&self) -> OperationId {
        let ops = self.fx.store.operations_of(&self.task).unwrap();
        ops.last().expect("an operation").id.clone()
    }

    /// The target of a `git_push` of `sha`, which the task's checkpoint names as its HEAD from
    /// here on (the store takes no other push).
    pub fn push_target(&self, sha: &str) -> Value {
        let through_seq = self.fx.store.head_seq(&AuthorityId::local()).unwrap();
        self.append(
            ActorKind::Orchestrator,
            EventBody::TaskCheckpointRecorded(TaskCheckpointRecordedPayload {
                checkpoint_id: CheckpointId::generate(),
                phase: TaskState::Pr,
                through_seq,
                worktree: Some(CheckpointWorktree {
                    head_sha: GitSha::parse(sha).unwrap(),
                    branch: self.branch.clone(),
                    dirty: false,
                    diff_sha256: None,
                }),
                open_operation_ids: vec![],
                pending_approval_ids: vec![],
            }),
        );
        json!({ "description": "push", "remote": "origin",
                "ref": format!("refs/heads/{}", self.branch), "expected_sha": sha })
    }

    /// [`PrFx::start`], approved by the user, and its end.
    pub async fn approved(
        &self,
        kind: OperationKind,
        target: Value,
        outcome: EffectOutcome,
    ) -> (OperationId, Result<Value, GuardError>) {
        let before = self.state();
        let run = self.start(kind, target, outcome);
        self.decide(UserDecision::Approve).await;
        let result = run.await.unwrap();
        assert_eq!(self.state(), before, "back from the approval");
        (self.last_operation(), result)
    }

    /// The events of an approved `git_push` of `sha` that succeeded; nothing is pushed.
    pub async fn push_succeeds(&self, sha: &str) -> OperationId {
        let done = EffectOutcome::Succeeded {
            result: json!({ "remote_sha": sha }),
        };
        let pushed = self.approved(OperationKind::GitPush, self.push_target(sha), done);
        let (op, result) = pushed.await;
        result.unwrap();
        op
    }

    /// The events of an approved `git_push` of `sha` whose result nobody knows.
    pub async fn push_unknown(&self, sha: &str) -> OperationId {
        self.unknown(OperationKind::GitPush, self.push_target(sha))
            .await
    }

    /// The events of an approved operation whose result nobody knows.
    pub async fn unknown(&self, kind: OperationKind, target: Value) -> OperationId {
        let lost = EffectOutcome::Unknown {
            error: "simulated".into(),
        };
        let (op, result) = self.approved(kind, target, lost).await;
        assert!(
            matches!(result, Err(GuardError::OutcomeUnknown)),
            "{result:?}"
        );
        op
    }

    /// The events of an approved `pr_create` into `base` that returned PR `number` of [`REPO`];
    /// nothing is created. Another `base` is another operation.
    pub async fn pr_created(&self, number: u64, base: &str) -> OperationId {
        let target = json!({
            "description": format!("create PR \"t\" {} → {base} in {REPO}", self.branch),
            "ref": self.branch,
            "base": base,
        });
        let done = EffectOutcome::Succeeded {
            result: json!({ "pr_number": number, "url": pr_url(REPO, number) }),
        };
        let (op, result) = self.approved(OperationKind::PrCreate, target, done).await;
        result.unwrap();
        op
    }

    /// What `operation_reconcile` writes for `op` once the remote was looked at.
    pub fn reconciled(&self, op: &OperationId, finding: ReconcileFinding) {
        self.reconciled_with(op, finding, "simulated");
    }

    /// [`PrFx::reconciled`]; for a `pr_create` that was applied, `evidence` is the URL.
    pub fn reconciled_with(&self, op: &OperationId, finding: ReconcileFinding, evidence: &str) {
        self.append(
            ActorKind::Integration,
            EventBody::OperationReconciled(OperationReconciledPayload {
                operation_id: op.clone(),
                finding,
                evidence: Some(evidence.into()),
            }),
        );
    }

    // ---- fake gh ------------------------------------------------------------------------------

    pub fn script(&self, rules: Vec<Value>) {
        let text = json!({ "rules": rules }).to_string();
        std::fs::write(self.gh_dir.join("fake-gh.json"), text).unwrap();
    }

    /// The API path of every `gh` call so far, in order.
    pub fn gh_paths(&self) -> Vec<String> {
        std::fs::read_to_string(self.gh_dir.join("fake-gh.log"))
            .unwrap_or_default()
            .split_inclusive('\n')
            // The last call may still be writing its line.
            .filter(|l| l.ends_with('\n'))
            .map(|l| {
                let v: Value = serde_json::from_str(l).unwrap();
                let argv: Vec<String> = serde_json::from_value(v["argv"].clone()).unwrap();
                argv.last().expect("an argument").clone()
            })
            .collect()
    }

    /// Waits until `gh` was started `calls` times in all.
    pub async fn wait_gh_calls(&self, calls: usize) {
        let deadline = Instant::now() + LONG;
        while self.gh_paths().len() < calls {
            assert!(
                Instant::now() < deadline,
                "gh was not started {calls} times"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Lets every call a [`held`] rule with `file` keeps waiting go on.
    pub fn let_through(&self, file: &str) {
        std::fs::write(self.gh_dir.join(file), "").unwrap();
    }
}
