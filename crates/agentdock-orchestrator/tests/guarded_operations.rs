//! P4-3b `execute_guarded` (`docs/tasks/P4-3-approval-engine.md` §6, `guarded_operations.rs`).
//!
//! Each test replays a prefix of contract fixture 01 into a fresh store (task in `pr`, `ci` or
//! `completed`), then runs one guarded operation whose effect writes a marker file. Every store
//! is checked again by replaying its events through the P2-5 projector (`assert_replays`).

mod common;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agentdock_core::payload::project::PolicyTier;
use agentdock_core::{
    ActorKind, ApprovalReturnState, ApprovalState, AuthorityId, EventEnvelope, OperationKind,
    OperationState, ProjectId, ReconcileStrategy, TaskId, TaskState, Timestamp,
};
use agentdock_orchestrator::card_text::flatten;
use agentdock_orchestrator::{
    timestamp_after, ApprovalService, Clock, EffectOutcome, GuardError, OperationRequest,
    PendingApproval, RefusalObserver, UserDecision, DEFAULT_ACP_TTL,
};

/// The card's command with its markers written out (`card_text::flatten`).
fn shown_text(p: &PendingApproval) -> Option<String> {
    p.command.as_deref().map(flatten)
}
use agentdock_policy::{PolicyClass, PolicyFile, PolicyRule, RuleDecision};
use agentdock_store::{Error as StoreError, OpenOptions, Store};
use common::{
    all_events, assert_replays, corrupt_tier, gone_within, image_running, migrate_own_db,
    register_project, seed_db, unique_mock_copy, TempDir,
};
use serde_json::{json, Value};
use tokio::sync::oneshot;

const FIXTURE_01: &str = include_str!("../../../docs/contracts/fixtures/01-happy-path-pr.jsonl");
/// Fixture 01 prefixes: task in `pr` with a clean checkpoint at `SHA2` (events 1–37), in `pr`
/// with only the dirty checkpoint of `verifying` (1–36), in `ci` after the push of `SHA2`
/// succeeded (1–54), and `completed` (1–58).
const IN_PR: usize = 37;
const IN_PR_NO_CLEAN_CHECKPOINT: usize = 36;
const IN_CI: usize = 54;
const COMPLETED: usize = 58;
const SHA2: &str = "2222222222222222222222222222222222222222";
/// The project of fixture 01's task.
const FIXTURE_PROJECT: &str = "prj_01JDQ001000000000000000001";
const LONG: Duration = Duration::from_secs(20);
const CRASH_CHILD: &str = "AGENTDOCK_GUARDED_CRASH_CHILD";

struct ManualClock(Mutex<Timestamp>);

impl Clock for ManualClock {
    fn now(&self) -> Timestamp {
        *self.0.lock().unwrap()
    }
}

impl ManualClock {
    fn advance(&self, d: Duration) {
        let mut t = self.0.lock().unwrap();
        *t = timestamp_after(*t, d).unwrap();
    }
}

struct G {
    svc: Arc<ApprovalService>,
    clock: Arc<ManualClock>,
    store: Arc<Store>,
    task: TaskId,
    /// Head `seq` after the fixture prefix: the events of the test come after it.
    base: u64,
    marker: PathBuf,
    /// Declared last: the store is closed before the directory is removed (None in the crash
    /// child, whose directory belongs to the parent test).
    dir: Option<TempDir>,
}

fn allow(id: &str, class: PolicyClass) -> PolicyRule {
    PolicyRule {
        id: id.into(),
        class,
        decision: RuleDecision::Allow,
        created_by_user: true,
    }
}

fn rules(rules: Vec<PolicyRule>) -> Option<PolicyFile> {
    Some(PolicyFile { version: 1, rules })
}

fn db_path(dir: &Path) -> PathBuf {
    dir.join("app data").join("事件 store.db")
}

/// Opens a store in `dir`, retrying while a killed process still holds its lock (Windows).
fn open_store(dir: &Path) -> Store {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match Store::open(OpenOptions {
            path: db_path(dir),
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

fn service(
    store: &Arc<Store>,
    dir: &Path,
    clock: &Arc<ManualClock>,
    policy: Option<PolicyFile>,
) -> Arc<ApprovalService> {
    let mut svc = ApprovalService::new(
        Arc::clone(store),
        dir.join("app data").join("policy.json"),
        Arc::clone(clock) as Arc<dyn Clock>,
        DEFAULT_ACP_TTL,
    );
    if let Some(file) = policy {
        svc = svc.with_unchecked_policy_for_tests(file);
    }
    Arc::new(svc)
}

fn setup_in(path: &Path, dir: Option<TempDir>, upto: usize, policy: Option<PolicyFile>) -> G {
    seed_db(&db_path(path));
    let store = Arc::new(open_store(path));
    let mut task = None;
    let prefix = FIXTURE_01.lines().take(upto).map(|line| {
        let env: EventEnvelope = serde_json::from_str(line).unwrap();
        task = env.task_id.clone();
        env
    });
    store.replay_fixture_events(prefix).unwrap();
    let clock = Arc::new(ManualClock(Mutex::new(Timestamp::now())));
    G {
        svc: service(&store, path, &clock, policy),
        clock,
        base: store.head_seq(&AuthorityId::local()).unwrap(),
        store,
        task: task.unwrap(),
        marker: path.join("效果 marker.txt"),
        dir,
    }
}

fn setup(tag: &str, upto: usize, policy: Option<PolicyFile>) -> G {
    let dir = TempDir::new(tag);
    let path = dir.path().to_path_buf();
    setup_in(&path, Some(dir), upto, policy)
}

impl G {
    /// Events written after the fixture prefix.
    fn new_events(&self) -> Vec<EventEnvelope> {
        all_events(&self.store)
            .into_iter()
            .filter(|e| e.seq > self.base)
            .collect()
    }

    fn marker_writes(&self) -> usize {
        std::fs::read_to_string(&self.marker)
            .map(|s| s.lines().count())
            .unwrap_or(0)
    }

    fn task_state(&self) -> TaskState {
        self.store.task(&self.task).unwrap().unwrap().state
    }

    fn request(
        &self,
        kind: OperationKind,
        target: Value,
        rs: Option<ApprovalReturnState>,
    ) -> OperationRequest {
        let reconcile_strategy = match kind {
            OperationKind::GitPush => ReconcileStrategy::RemoteRefCompare,
            OperationKind::PrCreate => ReconcileStrategy::PrLookupByHead,
            OperationKind::PrMerge => ReconcileStrategy::PrStateLookup,
            OperationKind::WorktreeRemove => ReconcileStrategy::PathExistsLookup,
            _ => ReconcileStrategy::None,
        };
        OperationRequest {
            task_id: self.task.clone(),
            kind,
            target,
            reconcile_strategy,
            return_state: rs,
            supersedes_operation_id: None,
        }
    }

    fn push(&self, expected: &str) -> OperationRequest {
        self.request(
            OperationKind::GitPush,
            json!({
                "description": "push agentdock/0001 to origin",
                "remote": "origin",
                "ref": "refs/heads/agentdock/0001",
                "expected_sha": expected,
            }),
            Some(ApprovalReturnState::Pr),
        )
    }

    fn pr_create(&self, description: &str) -> OperationRequest {
        self.request(
            OperationKind::PrCreate,
            json!({"description": description, "ref": "agentdock/0001", "base": "main"}),
            Some(ApprovalReturnState::Pr),
        )
    }

    fn merge(&self) -> OperationRequest {
        self.request(
            OperationKind::PrMerge,
            json!({"description": "merge PR #7", "pr_number": 7, "expected_sha": SHA2}),
            Some(ApprovalReturnState::Ci),
        )
    }

    /// Runs `execute_guarded` in its own task (the test decides meanwhile).
    fn spawn<F, Fut>(
        &self,
        req: OperationRequest,
        effect: F,
    ) -> tokio::task::JoinHandle<Result<Value, GuardError>>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = EffectOutcome> + Send + 'static,
    {
        let svc = Arc::clone(&self.svc);
        tokio::spawn(async move { svc.execute_guarded(req, effect).await })
    }

    /// The one pending approval of the task, once it is recorded.
    async fn pending(&self) -> PendingApproval {
        let deadline = Instant::now() + LONG;
        loop {
            let mut pending = self.svc.pending(&self.task).await.unwrap();
            if let Some(p) = pending.pop() {
                assert!(pending.is_empty(), "one pending approval at a time");
                return p;
            }
            assert!(Instant::now() < deadline, "no approval was requested");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn decide(&self, decision: UserDecision) -> PendingApproval {
        let p = self.pending().await;
        self.svc
            .resolve_by_user(
                &self.task,
                &p.approval_id,
                decision,
                &p.operation_fingerprint,
            )
            .await
            .unwrap();
        p
    }

    fn op_state(&self) -> OperationState {
        self.store
            .operations_of(&self.task)
            .unwrap()
            .pop()
            .unwrap()
            .state
    }

    fn approval_state(&self) -> ApprovalState {
        self.store
            .approvals_of(&self.task)
            .unwrap()
            .pop()
            .unwrap()
            .state
    }
}

/// The effect of a guarded operation: appends one line to `marker`.
fn write_marker(
    marker: PathBuf,
) -> impl FnOnce() -> std::future::Ready<EffectOutcome> + Send + 'static {
    move || {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&marker)
            .unwrap();
        writeln!(f, "effect").unwrap();
        std::future::ready(EffectOutcome::Succeeded {
            result: json!({"remote_sha": SHA2}),
        })
    }
}

fn ty(e: &EventEnvelope) -> &str {
    e.event_type.as_str()
}

/// `(type, actor)` of every event, with `task.state_changed` as `from->to`.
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

fn s(name: &str, actor: ActorKind) -> (String, ActorKind) {
    (name.to_owned(), actor)
}

fn of_type<'a>(evs: &'a [EventEnvelope], t: &str) -> Vec<&'a EventEnvelope> {
    evs.iter().filter(|e| ty(e) == t).collect()
}

async fn joined(
    h: tokio::task::JoinHandle<Result<Value, GuardError>>,
) -> Result<Value, GuardError> {
    tokio::time::timeout(LONG, h)
        .await
        .expect("execute_guarded returned")
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn approved_operation_runs_once() {
    let g = setup("approved", IN_PR, None);
    let h = g.spawn(g.push(SHA2), write_marker(g.marker.clone()));
    let p = g.decide(UserDecision::Approve).await;
    // #149 review: the card shows the target the fingerprint binds; the title is AgentDock's.
    assert_eq!(p.title, "push agentdock/0001 to origin");
    let target = shown_text(&p).unwrap();
    assert!(
        target.contains(r#""ref":"refs/heads/agentdock/0001""#) && target.contains(SHA2),
        "{target}"
    );
    assert_eq!(joined(h).await.unwrap(), json!({"remote_sha": SHA2}));
    assert_eq!(g.marker_writes(), 1);
    let evs = g.new_events();
    use ActorKind::*;
    assert_eq!(
        shape(&evs),
        vec![
            s("operation.recorded", Orchestrator),
            s("approval.requested", Policy),
            s("task pr->awaiting_approval", Policy),
            s("approval.resolved", User),
            s("task awaiting_approval->pr", User),
            s("operation.started", Orchestrator),
            s("operation.succeeded", Integration),
        ]
    );
    // Fixture 01 events 38–44: one id, kind and fingerprint across the chain.
    assert_eq!(evs[0].payload["approval_id"], json!(p.approval_id.as_str()));
    assert_eq!(
        evs[1].payload["operation_id"],
        evs[0].payload["operation_id"]
    );
    assert_eq!(
        evs[1].payload["operation_fingerprint"],
        evs[0].payload["idempotency_key"]
    );
    assert_eq!(evs[1].payload["return_state"], "pr");
    assert_eq!(evs[3].payload["state"], "approved");
    assert_eq!(g.op_state(), OperationState::Succeeded);
    assert_eq!(g.task_state(), TaskState::Pr);
    assert_replays(&g.store);
}

/// #149 round 4 review (note 3): `resolve_by_user` checks the host-policy card it builds from
/// the operation's target: a target that hides a token needs a reveal, one the card cannot show
/// whole is only denied, and neither effect runs before that.
#[tokio::test(flavor = "multi_thread")]
async fn host_policy_card_checks_apply_to_resolve_by_user() {
    use agentdock_orchestrator::ApprovalError;
    let token = format!("ghp_{}", "0".repeat(36));
    for (tag, target, reveal_helps) in [
        (
            "hidden",
            json!({"description": "push", "remote": format!("https://{token}@example.invalid/r.git"),
                   "ref": "refs/heads/agentdock/0001", "expected_sha": SHA2}),
            true,
        ),
        (
            "too long",
            json!({"description": "x".repeat(70_000), "remote": "origin",
                   "ref": "refs/heads/agentdock/0001", "expected_sha": SHA2}),
            false,
        ),
    ] {
        let g = setup(&format!("host card {tag}"), IN_PR, None);
        let mut req = g.push(SHA2);
        req.target = target;
        let h = g.spawn(req, write_marker(g.marker.clone()));
        let p = g.pending().await;
        assert_eq!(
            g.svc
                .resolve_by_user(
                    &g.task,
                    &p.approval_id,
                    UserDecision::Approve,
                    &p.operation_fingerprint
                )
                .await,
            Err(if reveal_helps {
                ApprovalError::RevealRequired
            } else {
                ApprovalError::Incomplete
            }),
            "{tag}"
        );
        assert_eq!(g.approval_state(), ApprovalState::Pending, "{tag}");
        if reveal_helps {
            g.svc.reveal(&g.task, &p.approval_id).await.unwrap();
            g.decide(UserDecision::Approve).await;
            assert_eq!(joined(h).await.unwrap(), json!({"remote_sha": SHA2}));
            assert_eq!(g.marker_writes(), 1, "{tag}");
        } else {
            g.svc.reveal(&g.task, &p.approval_id).await.unwrap();
            assert_eq!(
                g.svc
                    .resolve_by_user(
                        &g.task,
                        &p.approval_id,
                        UserDecision::Approve,
                        &p.operation_fingerprint
                    )
                    .await,
                Err(ApprovalError::Incomplete),
                "revealed or not"
            );
            g.decide(UserDecision::Deny).await;
            assert!(matches!(joined(h).await, Err(GuardError::Denied)));
            assert_eq!(g.marker_writes(), 0, "{tag}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn denied_operation_never_runs() {
    let g = setup("denied", IN_PR, None);
    let h = g.spawn(g.push(SHA2), write_marker(g.marker.clone()));
    g.decide(UserDecision::Deny).await;
    assert!(matches!(joined(h).await, Err(GuardError::Denied)));
    assert_eq!(g.marker_writes(), 0);
    let evs = g.new_events();
    let abandoned = of_type(&evs, "operation.abandoned");
    assert_eq!(abandoned.len(), 1);
    assert_eq!(abandoned[0].payload["reason"], "approval_denied");
    assert!(of_type(&evs, "operation.started").is_empty());
    assert_eq!(g.op_state(), OperationState::Abandoned);
    assert_replays(&g.store);
}

#[tokio::test(flavor = "multi_thread")]
async fn expired_operation_never_runs() {
    let g = setup("expired", IN_PR, None);
    let h = g.spawn(g.push(SHA2), write_marker(g.marker.clone()));
    let p = g.pending().await;
    assert!(p.expires_at.is_some(), "a host-policy approval expires");
    g.clock.advance(DEFAULT_ACP_TTL + Duration::from_secs(1));
    let expiry = tokio::spawn(Arc::clone(&g.svc).run_expiry_loop());
    let result = joined(h).await;
    expiry.abort();
    let _ = expiry.await;
    assert!(matches!(result, Err(GuardError::Expired)), "{result:?}");
    assert_eq!(g.marker_writes(), 0);
    let evs = g.new_events();
    use ActorKind::*;
    // Fixture 11 events 65–67.
    assert_eq!(
        shape(&evs)[3..],
        [
            s("approval.resolved", Policy),
            s("operation.abandoned", Orchestrator),
            s("task awaiting_approval->pr", Policy),
        ]
    );
    assert_eq!(evs[3].payload["state"], "expired");
    assert_eq!(evs[4].payload["reason"], "approval_expired");
    assert_eq!(
        g.svc
            .resolve_by_user(
                &g.task,
                &p.approval_id,
                UserDecision::Approve,
                &p.operation_fingerprint
            )
            .await,
        Err(agentdock_orchestrator::ApprovalError::NotPending)
    );
    assert_replays(&g.store);
}

#[tokio::test(flavor = "multi_thread")]
async fn denied_returns_task_to_phase() {
    let g = setup("deny-phase", IN_PR, None);
    let h = g.spawn(g.push(SHA2), write_marker(g.marker.clone()));
    g.decide(UserDecision::Deny).await;
    assert!(matches!(joined(h).await, Err(GuardError::Denied)));
    let evs = g.new_events();
    use ActorKind::*;
    // Fixture 11 events 21–23.
    assert_eq!(
        shape(&evs),
        vec![
            s("operation.recorded", Orchestrator),
            s("approval.requested", Policy),
            s("task pr->awaiting_approval", Policy),
            s("approval.resolved", User),
            s("operation.abandoned", Orchestrator),
            s("task awaiting_approval->pr", User),
        ]
    );
    assert_eq!(evs[3].payload["state"], "denied");
    assert!(
        !evs.iter().any(|e| ty(e) == "session.state_changed"),
        "a host-policy approval has no session: never an S14"
    );
    assert_eq!(g.task_state(), TaskState::Pr);
    assert_replays(&g.store);
}

#[tokio::test(flavor = "multi_thread")]
async fn non_blocking_cleanup_has_no_task_transition() {
    let g = setup("cleanup", COMPLETED, None);
    let req = g.request(
        OperationKind::WorktreeRemove,
        json!({"description": "remove the worktree of agentdock/0001", "path": "agentdock-0001"}),
        None,
    );
    let h = g.spawn(req, write_marker(g.marker.clone()));
    let p = g.decide(UserDecision::Approve).await;
    assert!(p.user_only, "worktree_remove is user-only");
    joined(h).await.unwrap();
    assert_eq!(g.marker_writes(), 1);
    let evs = g.new_events();
    use ActorKind::*;
    assert_eq!(
        shape(&evs),
        vec![
            s("operation.recorded", Orchestrator),
            s("approval.requested", Policy),
            s("approval.resolved", User),
            s("operation.started", Orchestrator),
            s("operation.succeeded", Integration),
        ]
    );
    assert!(evs[1].payload.get("return_state").is_none());
    assert_eq!(g.task_state(), TaskState::Completed);
    assert_replays(&g.store);
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_effect_is_outcome_unknown() {
    let g = setup("unknown", IN_PR, None);
    let h = g.spawn(g.push(SHA2), || async {
        EffectOutcome::Unknown {
            error: "timed out".into(),
        }
    });
    g.decide(UserDecision::Approve).await;
    let result = joined(h).await;
    assert!(
        matches!(result, Err(GuardError::OutcomeUnknown)),
        "{result:?}"
    );
    let evs = g.new_events();
    let unknown = of_type(&evs, "operation.outcome_unknown");
    assert_eq!(unknown.len(), 1);
    assert_eq!(unknown[0].payload["cause"], "killed");
    assert_eq!(unknown[0].actor.kind, ActorKind::Orchestrator);
    assert!(of_type(&evs, "operation.failed").is_empty());
    assert_eq!(g.op_state(), OperationState::OutcomeUnknown);
    assert_replays(&g.store);
}

/// Allow rules outside the allow-list (P4-7 Q1), made by the user or not.
fn outside_allow_list_rules() -> Option<PolicyFile> {
    let mut not_mine = allow("push-not-mine", PolicyClass::GitPush);
    not_mine.created_by_user = false;
    let mut pr_not_mine = allow("pr-not-mine", PolicyClass::PrWrite);
    pr_not_mine.created_by_user = false;
    rules(vec![
        allow("push", PolicyClass::GitPush),
        not_mine,
        allow("pr-write", PolicyClass::PrWrite),
        pr_not_mine,
        allow("external", PolicyClass::ExternalWrite),
    ])
}

/// The operation waits for the user although an Allow rule names its class: the request reached
/// the decision (`approval.requested`), nothing resolved it, and the user's approval runs it.
async fn assert_user_runs_it(g: &G, req: OperationRequest, tag: &str) {
    let h = g.spawn(req, write_marker(g.marker.clone()));
    let p = g.pending().await;
    assert!(!p.user_only, "{tag}: not a user-only class");
    assert_eq!(
        of_type(&g.new_events(), "approval.requested").len(),
        1,
        "{tag}"
    );
    assert!(
        of_type(&g.new_events(), "approval.resolved").is_empty(),
        "{tag}"
    );
    g.decide(UserDecision::Approve).await;
    joined(h).await.unwrap();
    let evs = g.new_events();
    let resolved = of_type(&evs, "approval.resolved");
    assert_eq!(resolved.len(), 1, "{tag}");
    assert_eq!(resolved[0].actor.kind, ActorKind::User, "{tag}");
    assert_eq!(resolved[0].payload["state"], "approved", "{tag}");
    assert!(resolved[0].payload.get("policy_rule_id").is_none(), "{tag}");
    assert_eq!(g.marker_writes(), 1, "{tag}");
    assert_replays(&g.store);
}

/// P4-7 §6 PR 3a (replaces PR 1's `tier3_push_allow_rule_asks_user_guarded`): at every tier, and
/// with a tier that cannot be read, a `git_push` Allow rule leaves the push to the user. After Q1
/// no guarded operation can be policy-approved, so the tier and its read error change nothing
/// observable here; `decide_call_sites.rs` is what keeps `tighten` on this path (§11).
#[tokio::test(flavor = "multi_thread")]
async fn push_allow_rule_never_auto_approves_guarded() {
    let project = ProjectId::parse(FIXTURE_PROJECT).unwrap();
    for tier in [
        PolicyTier::Tier0,
        PolicyTier::Tier1,
        PolicyTier::Tier2,
        PolicyTier::Tier3,
        PolicyTier::Tier4,
    ] {
        let tag = format!("push {tier:?}");
        let g = setup(&tag, IN_PR, outside_allow_list_rules());
        register_project(&g.store, &project, Some(tier));
        assert_eq!(g.store.policy_tier_for_task(&g.task).unwrap(), tier);
        assert_user_runs_it(&g, g.push(SHA2), &tag).await;
    }
    let g = setup("push unreadable tier", IN_PR, outside_allow_list_rules());
    register_project(&g.store, &project, Some(PolicyTier::Tier2));
    corrupt_tier(&db_path(g.dir.as_ref().unwrap().path()), &project);
    assert!(g.store.policy_tier_for_task(&g.task).is_err());
    assert_user_runs_it(&g, g.push(SHA2), "unreadable tier").await;
}

/// P4-7 Q1 at tier 2 (where `tighten` changes nothing): a `pr_write` Allow rule, made by the user
/// or not, leaves a PR write to the user.
#[tokio::test(flavor = "multi_thread")]
async fn pr_write_allow_rule_never_auto_approves_guarded() {
    let project = ProjectId::parse(FIXTURE_PROJECT).unwrap();
    let g = setup("pr write tier2", IN_PR, outside_allow_list_rules());
    register_project(&g.store, &project, Some(PolicyTier::Tier2));
    assert_eq!(
        g.store.policy_tier_for_task(&g.task).unwrap(),
        PolicyTier::Tier2
    );
    assert_user_runs_it(&g, g.pr_create("open PR"), "pr_create").await;
}

/// A Deny rule still decides a guarded operation for the policy, and names itself.
#[tokio::test(flavor = "multi_thread")]
async fn policy_rule_id_recorded_when_policy_denies() {
    let mut deny = allow("deny-pr-write", PolicyClass::PrWrite);
    deny.decision = RuleDecision::Deny;
    let g = setup("policy-rule", IN_PR, rules(vec![deny]));
    let result = g
        .svc
        .execute_guarded(g.pr_create("open PR"), write_marker(g.marker.clone()))
        .await;
    assert!(
        matches!(result, Err(GuardError::DeniedByPolicy)),
        "{result:?}"
    );
    let evs = g.new_events();
    let resolved = of_type(&evs, "approval.resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].actor.kind, ActorKind::Policy);
    assert_eq!(resolved[0].payload["state"], "denied");
    assert_eq!(resolved[0].payload["policy_rule_id"], "deny-pr-write");
    let back = evs
        .iter()
        .find(|e| ty(e) == "task.state_changed" && e.payload["from"] == "awaiting_approval")
        .unwrap();
    assert_eq!(back.actor.kind, ActorKind::Policy);
    assert_eq!(g.marker_writes(), 0);
    assert_replays(&g.store);
}

#[tokio::test(flavor = "multi_thread")]
async fn merge_requires_user_even_with_allow_rule() {
    // Built in the test: `load_policy_file` refuses an Allow rule for a user-only class.
    let g = setup(
        "merge-user",
        IN_CI,
        rules(vec![allow("merge", PolicyClass::PrMerge)]),
    );
    let h = g.spawn(g.merge(), write_marker(g.marker.clone()));
    let p = g.pending().await;
    assert!(p.user_only);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!h.is_finished());
    assert_eq!(
        g.svc.pending(&g.task).await.unwrap().len(),
        1,
        "still waits for the user"
    );
    assert!(of_type(&g.new_events(), "approval.resolved").is_empty());
    assert_eq!(g.marker_writes(), 0);
    g.decide(UserDecision::Approve).await;
    joined(h).await.unwrap();
    let evs = g.new_events();
    let resolved = of_type(&evs, "approval.resolved");
    assert_eq!(resolved[0].actor.kind, ActorKind::User);
    assert_eq!(g.marker_writes(), 1);
    assert_replays(&g.store);
}

#[tokio::test(flavor = "multi_thread")]
async fn effect_panic_is_outcome_unknown() {
    let g = setup("panic", IN_PR, None);
    let h = g.spawn(g.push(SHA2), || async {
        panic!("effect blew up");
    });
    g.decide(UserDecision::Approve).await;
    let result = joined(h).await;
    assert!(
        matches!(result, Err(GuardError::OutcomeUnknown)),
        "{result:?}"
    );
    let evs = g.new_events();
    let unknown = of_type(&evs, "operation.outcome_unknown");
    assert_eq!(unknown.len(), 1);
    assert_eq!(unknown[0].payload["cause"], "killed");
    assert_eq!(unknown[0].actor.kind, ActorKind::Orchestrator);
    assert_replays(&g.store);
}

#[tokio::test(flavor = "multi_thread")]
async fn same_key_twice_without_supersede_rejected() {
    let g = setup("same-key", IN_PR, None);
    let h = g.spawn(g.pr_create("open PR"), write_marker(g.marker.clone()));
    g.decide(UserDecision::Approve).await;
    joined(h).await.unwrap();
    let head = g.store.head_seq(&AuthorityId::local()).unwrap();
    // Only the description differs: it is not part of the identity (Rule 2).
    let again = g
        .svc
        .execute_guarded(
            g.pr_create("open the PR again"),
            write_marker(g.marker.clone()),
        )
        .await;
    assert!(
        matches!(&again, Err(GuardError::Rejected(m)) if m.contains("idempotency_key")),
        "{again:?}"
    );
    assert_eq!(
        g.store.head_seq(&AuthorityId::local()).unwrap(),
        head,
        "nothing written"
    );
    assert_eq!(g.marker_writes(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn push_without_clean_checkpoint_rejected() {
    let g = setup("no-checkpoint", IN_PR_NO_CLEAN_CHECKPOINT, None);
    let h = g.spawn(g.push(SHA2), write_marker(g.marker.clone()));
    g.decide(UserDecision::Approve).await;
    let result = joined(h).await;
    assert!(matches!(result, Err(GuardError::Rejected(_))), "{result:?}");
    assert_eq!(g.marker_writes(), 0);
    let evs = g.new_events();
    assert!(of_type(&evs, "operation.started").is_empty());
    assert_eq!(g.op_state(), OperationState::Abandoned);
    assert_eq!(g.approval_state(), ApprovalState::Invalidated);
    assert_eq!(g.task_state(), TaskState::Pr);
    assert_replays(&g.store);
}

/// Child role of `crash_after_started_is_not_rerun`: the user approves the push, the effect
/// reports that it was entered and waits; the parent kills this process there.
async fn crash_child(dir: PathBuf) {
    migrate_own_db();
    let g = setup_in(&dir, None, IN_PR, None);
    let marker = g.marker.clone();
    let h = g.spawn(g.push(SHA2), move || async move {
        println!("READY-TO-DIE");
        std::io::stdout().flush().unwrap();
        tokio::time::sleep(Duration::from_secs(60)).await;
        std::fs::write(&marker, "effect\n").unwrap();
        EffectOutcome::Succeeded { result: json!({}) }
    });
    g.decide(UserDecision::Approve).await;
    let _ = h.await;
}

/// Killed on drop so a failing test leaves no process behind.
struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn crash_after_started_is_not_rerun() {
    if let Some(dir) = std::env::var_os(CRASH_CHILD) {
        return crash_child(PathBuf::from(dir)).await;
    }
    let dir = TempDir::new("crash");
    let mut child = KillOnDrop(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "crash_after_started_is_not_rerun",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CRASH_CHILD, dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    let mut out = BufReader::new(child.0.stdout.take().unwrap());
    let mut ready = false;
    let mut line = String::new();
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

    let store = Arc::new(open_store(dir.path()));
    let marker = dir.path().join("效果 marker.txt");
    let task: TaskId = TaskId::parse("tsk_01JDQ001000000000000000001").unwrap();
    store.recover(Timestamp::now()).unwrap();
    let op = store.operations_of(&task).unwrap().pop().unwrap();
    assert_eq!(op.state, OperationState::OutcomeUnknown);
    let evs = all_events(&store);
    let unknown = of_type(&evs, "operation.outcome_unknown");
    assert_eq!(unknown.len(), 1);
    assert_eq!(unknown[0].payload["cause"], "host_crash");
    assert_eq!(of_type(&evs, "operation.started").len(), 1);
    assert!(!marker.exists(), "the effect never ran to its end");

    // A new host does not run it again: same target, no supersede.
    let clock = Arc::new(ManualClock(Mutex::new(Timestamp::now())));
    let svc = service(&store, dir.path(), &clock, None);
    let head = store.head_seq(&AuthorityId::local()).unwrap();
    let req = OperationRequest {
        task_id: task.clone(),
        kind: OperationKind::GitPush,
        target: json!({
            "description": "push agentdock/0001 to origin",
            "remote": "origin",
            "ref": "refs/heads/agentdock/0001",
            "expected_sha": SHA2,
        }),
        reconcile_strategy: ReconcileStrategy::RemoteRefCompare,
        return_state: Some(ApprovalReturnState::Pr),
        supersedes_operation_id: None,
    };
    let again = svc.execute_guarded(req, write_marker(marker.clone())).await;
    assert!(
        matches!(&again, Err(GuardError::Rejected(m)) if m.contains("idempotency_key")),
        "{again:?}"
    );
    assert_eq!(store.head_seq(&AuthorityId::local()).unwrap(), head);
    assert!(!marker.exists());
    drop(svc);
    assert_replays(&store);
}

/// An effect that starts a child process (killed when the effect is dropped, like
/// `kill_on_drop(true)`), reports that it runs, and never finishes by itself.
fn child_effect(
    program: PathBuf,
    started: oneshot::Sender<()>,
) -> impl FnOnce() -> std::pin::Pin<Box<dyn std::future::Future<Output = EffectOutcome> + Send>>
       + Send
       + 'static {
    move || {
        Box::pin(async move {
            let child = Command::new(&program)
                .args(["--scenario", "sleep-forever"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let _kill = KillOnDrop(child);
            let _ = started.send(());
            std::future::pending::<()>().await;
            EffectOutcome::Succeeded { result: json!({}) }
        })
    }
}

fn killed_events(g: &G) -> Vec<EventEnvelope> {
    g.new_events()
        .into_iter()
        .filter(|e| ty(e) == "operation.outcome_unknown")
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn abort_for_task_writes_killed_once() {
    let g = setup("abort", IN_PR, None);
    let program = unique_mock_copy(g.dir.as_ref().unwrap(), "guarded-abort");
    let (tx, rx) = oneshot::channel();
    let h = g.spawn(g.push(SHA2), child_effect(program.clone(), tx));
    g.decide(UserDecision::Approve).await;
    tokio::time::timeout(LONG, rx).await.unwrap().unwrap();
    assert!(image_running(&program));
    let op = g.store.operations_of(&g.task).unwrap().pop().unwrap();
    assert_eq!(op.state, OperationState::Started);

    let ids = g
        .svc
        .abort_started_operations_for_task(&g.task)
        .await
        .unwrap();
    assert_eq!(ids, vec![op.id.clone()]);
    let killed = killed_events(&g);
    assert_eq!(killed.len(), 1);
    assert_eq!(killed[0].payload["cause"], "killed");
    assert_eq!(killed[0].actor.kind, ActorKind::Orchestrator);
    assert!(matches!(joined(h).await, Err(GuardError::OutcomeUnknown)));
    assert!(
        gone_within(Duration::from_secs(5), || image_running(&program)).await,
        "the effect's child process is gone"
    );
    assert_eq!(
        g.svc
            .abort_started_operations_for_task(&g.task)
            .await
            .unwrap(),
        vec![]
    );
    assert_eq!(killed_events(&g).len(), 1);
    assert_replays(&g.store);
}

#[tokio::test(flavor = "multi_thread")]
async fn dropped_caller_writes_killed_once() {
    let g = setup("dropped", IN_PR, None);
    let program = unique_mock_copy(g.dir.as_ref().unwrap(), "guarded-drop");
    let (tx, rx) = oneshot::channel();
    let h = g.spawn(g.push(SHA2), child_effect(program.clone(), tx));
    g.decide(UserDecision::Approve).await;
    tokio::time::timeout(LONG, rx).await.unwrap().unwrap();
    assert!(image_running(&program));
    // Dropping the caller's future (the task is dropped when the abort completes).
    h.abort();
    assert!(h.await.unwrap_err().is_cancelled());
    let _ = g
        .svc
        .abort_started_operations_for_task(&g.task)
        .await
        .unwrap();
    let deadline = Instant::now() + LONG;
    while g.op_state() == OperationState::Started {
        assert!(Instant::now() < deadline, "the drop guard wrote nothing");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let killed = killed_events(&g);
    assert_eq!(killed.len(), 1);
    assert_eq!(killed[0].payload["cause"], "killed");
    assert_eq!(killed[0].actor.kind, ActorKind::Orchestrator);
    assert!(
        gone_within(Duration::from_secs(5), || image_running(&program)).await,
        "the effect's child process is gone"
    );
    assert_eq!(
        g.svc
            .abort_started_operations_for_task(&g.task)
            .await
            .unwrap(),
        vec![]
    );
    assert_eq!(killed_events(&g).len(), 1);
    assert_replays(&g.store);
}

#[tokio::test(flavor = "multi_thread")]
async fn abort_refuses_started_pr_merge() {
    let g = setup("merge-abort", IN_CI, None);
    let (started_tx, started_rx) = oneshot::channel::<()>();
    let (release_tx, release_rx) = oneshot::channel::<()>();
    let marker = g.marker.clone();
    let h = g.spawn(g.merge(), move || async move {
        let _ = started_tx.send(());
        let _ = release_rx.await;
        std::fs::write(&marker, "effect\n").unwrap();
        EffectOutcome::Succeeded {
            result: json!({"pr_number": 7}),
        }
    });
    g.decide(UserDecision::Approve).await;
    tokio::time::timeout(LONG, started_rx)
        .await
        .unwrap()
        .unwrap();
    let head = g.store.head_seq(&AuthorityId::local()).unwrap();
    assert!(matches!(
        g.svc.abort_started_operations_for_task(&g.task).await,
        Err(GuardError::Uninterruptible)
    ));
    assert_eq!(
        g.store.head_seq(&AuthorityId::local()).unwrap(),
        head,
        "nothing written"
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!h.is_finished(), "the merge still runs");
    assert_eq!(g.op_state(), OperationState::Started);
    release_tx.send(()).unwrap();
    assert_eq!(joined(h).await.unwrap(), json!({"pr_number": 7}));
    assert_eq!(g.op_state(), OperationState::Succeeded);
    assert!(killed_events(&g).is_empty());
    assert_eq!(g.marker_writes(), 1);
    assert_replays(&g.store);
}

#[derive(Default)]
struct RefusalCount(std::sync::atomic::AtomicUsize);

impl RefusalObserver for RefusalCount {
    fn on_refusal(&self, _: &TaskId, _: &agentdock_core::SessionId) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The denial limit is about an agent's permission requests: a host-policy approval that the
/// user denies, a Deny rule denies or that expires is not a refusal for the observer.
#[tokio::test(flavor = "multi_thread")]
async fn host_policy_refusals_do_not_notify() {
    let observed = |g: &G| {
        let seen = Arc::new(RefusalCount::default());
        g.svc
            .set_refusal_observer(Arc::clone(&seen) as Arc<dyn RefusalObserver>);
        seen
    };
    let notified = |seen: &RefusalCount| seen.0.load(std::sync::atomic::Ordering::SeqCst);

    let g = setup("no notice user", IN_PR, None);
    let seen = observed(&g);
    let h = g.spawn(g.push(SHA2), write_marker(g.marker.clone()));
    g.decide(UserDecision::Deny).await;
    assert!(matches!(joined(h).await, Err(GuardError::Denied)));
    assert_eq!(g.approval_state(), ApprovalState::Denied);
    assert_eq!(notified(&seen), 0);

    let mut deny = allow("deny-pr-write", PolicyClass::PrWrite);
    deny.decision = RuleDecision::Deny;
    let g = setup("no notice policy", IN_PR, rules(vec![deny]));
    let seen = observed(&g);
    let result = g
        .svc
        .execute_guarded(g.pr_create("open PR"), write_marker(g.marker.clone()))
        .await;
    assert!(matches!(result, Err(GuardError::DeniedByPolicy)));
    assert_eq!(g.approval_state(), ApprovalState::Denied);
    assert_eq!(notified(&seen), 0);

    let g = setup("no notice expiry", IN_PR, None);
    let seen = observed(&g);
    let h = g.spawn(g.push(SHA2), write_marker(g.marker.clone()));
    g.pending().await;
    g.clock.advance(DEFAULT_ACP_TTL + Duration::from_secs(1));
    let expiry = tokio::spawn(Arc::clone(&g.svc).run_expiry_loop());
    let result = joined(h).await;
    expiry.abort();
    let _ = expiry.await;
    assert!(matches!(result, Err(GuardError::Expired)), "{result:?}");
    assert_eq!(g.approval_state(), ApprovalState::Expired);
    assert_eq!(notified(&seen), 0);
}
