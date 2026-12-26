//! P8-3b PR 1: the reviewer's read-only rule through the real `ApprovalService` and the mock
//! agent, and the events of a verdict (`write_verdict`) and the text it is parsed from
//! (`turn_agent_text`) in a real store. Every test first checks that the thing it is about
//! really happened (the reviewer session has role `review`, the request reached the service,
//! the events are in the store) and replays the whole stream into a fresh store at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agentdock_acp::StopReason;
use agentdock_core::payload::common::TextOrRef;
use agentdock_core::payload::session::{
    MessageChannel, ReviewVerdict, ReviewVerdictError, SessionMessageDeltaPayload,
};
use agentdock_core::payload::TaskCreatedPayload;
use agentdock_core::redact::Redactor;
use agentdock_core::{
    ActorKind, AuthorityId, EventBody, EventEnvelope, GitSha, PolicyClass as WireClass, ProjectId,
    SessionId, SessionOutcome, SessionRole, Sha256Hex, TaskId, TaskState, TaskTrigger, TurnId,
};
use agentdock_orchestrator::tasks::review_events::{
    canonical_json, error_kind, write_verdict, VerdictContext, VerdictRecorded,
};
use agentdock_orchestrator::tasks::turn_text::turn_agent_text;
use agentdock_orchestrator::tasks::verdict::{parse_verdict, Verdict, VERDICT_MAX_BYTES};
use agentdock_orchestrator::{
    ApprovalService, Clock, OrchestratorError, PendingApproval, PermissionHandler, PromptOrigin,
    SessionConfig, SessionRuntime, SystemClock, TaskError, UserDecision, DEFAULT_ACP_TTL,
};
use agentdock_store::{ArtifactStore, OpenOptions, Store};
use common::*;
use tokio::sync::watch;
use tokio::task::JoinHandle;

const LONG: Duration = Duration::from_secs(30);
const NONCE: &str = "0123456789abcdef";
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

// ---- harness --------------------------------------------------------------------------------

/// The canonical long form of an existing directory, without the `\\?\` prefix (the scope check
/// treats an 8.3 temp path as an ask).
fn long_path(path: &Path) -> PathBuf {
    let canonical = std::fs::canonicalize(path).unwrap();
    match canonical.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if !rest.starts_with(r"UNC\") => PathBuf::from(rest),
        _ => canonical,
    }
}

/// A store, a task `preparing` with a worktree (the workspace scope of its permissions) and the
/// real `ApprovalService` as the permission handler.
struct H {
    env: Env,
    svc: Arc<ApprovalService>,
}

fn harness(tag: &str) -> H {
    let dir = TempDir::new(tag);
    let app_data = dir.path().join("app data");
    let workdir = dir.path().join("工作 tree");
    std::fs::create_dir_all(&workdir).unwrap();
    let workdir = long_path(&workdir);
    seed_db(&app_data.join("事件 store.db"));
    let store = Store::open(OpenOptions {
        path: app_data.join("事件 store.db"),
        authority: AuthorityId::local(),
    })
    .unwrap();
    let artifacts = ArtifactStore::open(&app_data.join("artifacts")).unwrap();
    let env = Env {
        dir,
        store: Arc::new(store),
        artifacts: Arc::new(artifacts),
        project: ProjectId::generate(),
        task: TaskId::generate(),
        workdir,
    };
    env.append(
        None,
        ActorKind::User,
        EventBody::TaskCreated(TaskCreatedPayload {
            objective: "P8-3b review events test".into(),
            state: TaskState::Queued,
            issue_url: None,
            branch: Some("agentdock/p8-3b-test".into()),
            worktree_path: Some(env.workdir.to_string_lossy().into_owned()),
            adapter_id: None,
            auto_resume_policy: agentdock_core::payload::task::AutoResumePolicy {
                on_quota_reset: false,
                on_rate_limit: false,
            },
        }),
    );
    env.task_transition(
        TaskState::Queued,
        TaskState::Preparing,
        TaskTrigger::Scheduled,
        ActorKind::Orchestrator,
    );
    let svc = Arc::new(ApprovalService::new(
        Arc::clone(&env.store),
        env.dir.path().join("app data").join("policy.json"),
        Arc::new(SystemClock) as Arc<dyn Clock>,
        DEFAULT_ACP_TTL,
    ));
    H { env, svc }
}

/// T13 → a passing local check → T23, as the review phase is entered.
fn into_review(env: &Env) {
    use agentdock_core::payload::check::{
        CheckFinishState, CheckFinishedPayload, CheckStartedPayload,
    };
    use agentdock_core::{CheckId, CheckOrigin};
    env.task_transition(
        TaskState::Running,
        TaskState::Verifying,
        TaskTrigger::ImplementationDone,
        ActorKind::Orchestrator,
    );
    let check_id = CheckId::generate();
    env.append(
        None,
        ActorKind::Orchestrator,
        EventBody::CheckStarted(CheckStartedPayload {
            check_id: check_id.clone(),
            name: "cargo test".into(),
            origin: CheckOrigin::Local,
            command: None,
            cwd: None,
            external_url: None,
        }),
    );
    env.append(
        None,
        ActorKind::Orchestrator,
        EventBody::CheckFinished(CheckFinishedPayload {
            check_id,
            state: CheckFinishState::Passed,
            exit_code: Some(0),
            duration_ms: None,
            artifact: None,
        }),
    );
    env.task_transition(
        TaskState::Verifying,
        TaskState::Review,
        TaskTrigger::ChecksPassed,
        ActorKind::Orchestrator,
    );
}

async fn launch(h: &H, cfg: SessionConfig) -> Arc<SessionRuntime> {
    let (_abort_tx, abort) = watch::channel(false);
    Arc::new(
        SessionRuntime::launch(
            Arc::clone(&h.env.store),
            Arc::clone(&h.env.artifacts),
            cfg,
            Arc::clone(&h.svc) as Arc<dyn PermissionHandler>,
            abort,
        )
        .await
        .expect("launch"),
    )
}

type Turn = JoinHandle<Result<StopReason, OrchestratorError>>;

fn prompt(rt: &Arc<SessionRuntime>, text: &str) -> Turn {
    let rt = Arc::clone(rt);
    let text = text.to_owned();
    tokio::spawn(async move {
        rt.prompt(&text, PromptOrigin::User)
            .await
            .map(|(_, stop)| stop)
    })
}

async fn finished(turn: Turn) -> StopReason {
    tokio::time::timeout(LONG, turn)
        .await
        .expect("the turn ended within the limit")
        .expect("turn task")
        .expect("prompt")
}

/// The task's coding session (the reviewer's parent), launched while the task is `preparing`;
/// leaves the task `running`.
async fn coding_session(h: &H, scenario: &str) -> (SessionId, Arc<SessionRuntime>) {
    let cfg = h.env.config(mock_agent(), scenario, &[]);
    let id = cfg.session_id.clone();
    let rt = launch(h, cfg).await;
    h.env.set_running();
    (id, rt)
}

/// A `review` session (child of `parent`) of the mock agent.
async fn reviewer(h: &H, parent: &SessionId, scenario: &str) -> (SessionId, Arc<SessionRuntime>) {
    let mut cfg = h.env.config(mock_agent(), scenario, &REVIEWER_MODES);
    cfg.role = SessionRole::Review;
    cfg.parent_session_id = Some(parent.clone());
    let id = cfg.session_id.clone();
    let rt = launch(h, cfg).await;
    (id, rt)
}

fn role_of(h: &H, session: &SessionId) -> SessionRole {
    h.env
        .store
        .sessions_of(&h.env.task)
        .unwrap()
        .into_iter()
        .find(|s| &s.id == session)
        .expect("session row")
        .role
}

fn of_type<'a>(evs: &'a [EventEnvelope], ty: &str) -> Vec<&'a EventEnvelope> {
    evs.iter().filter(|e| e.event_type.as_str() == ty).collect()
}

fn printed(h: &H, sid: &SessionId) -> String {
    let evs = h.env.events();
    delta_text(&of_session(&evs, sid))
}

async fn pending(h: &H) -> PendingApproval {
    let deadline = Instant::now() + LONG;
    loop {
        if let Some(p) = h.svc.pending(&h.env.task).await.unwrap().into_iter().next() {
            return p;
        }
        assert!(Instant::now() < deadline, "no pending approval");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn task_state(h: &H) -> TaskState {
    h.env.store.task(&h.env.task).unwrap().unwrap().state
}

// ---- the reviewer is read-only --------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_role_write_denied_by_policy() {
    let h = harness("reviewer denied");
    let target = h.env.workdir.join("edit me.txt");
    let (coding, coding_rt) = coding_session(&h, "echo").await;
    into_review(&h.env);
    let (sid, rt) = reviewer(&h, &coding, "scripted").await;

    // The precondition: the request below is made by a session whose stored role is `review`,
    // of a task in `review`, for a path inside the worktree and that does not exist yet.
    assert_eq!(role_of(&h, &sid), SessionRole::Review);
    assert_eq!(task_state(&h), TaskState::Review);
    assert!(!target.exists());

    let text = format!(
        "REVIEWER-EDIT-PATH: {}\nVerdict nonce: {NONCE}\n",
        target.display()
    );
    let stop = finished(prompt(&rt, &text)).await;
    assert_eq!(stop, StopReason::EndTurn);

    let evs = h.env.events();
    let requested = of_type(&evs, "approval.requested");
    assert_eq!(requested.len(), 1, "the request reached the service");
    assert_eq!(requested[0].session_id.as_ref(), Some(&sid));
    assert_eq!(requested[0].payload["classified_kind"], "workspace_edit");
    let resolved = of_type(&evs, "approval.resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].actor.kind, ActorKind::Policy);
    assert_eq!(resolved[0].payload["state"], "denied");
    assert_eq!(
        resolved[0].payload["policy_rule_id"],
        "builtin.reviewer_read_only"
    );
    assert_eq!(
        resolved[0].payload["acp_outcome"]["option_id"],
        "reject-once"
    );
    assert!(
        h.svc.pending(&h.env.task).await.unwrap().is_empty(),
        "no card was left for the user"
    );
    assert!(!target.exists(), "the reviewer's edit never happened");
    assert!(printed(&h, &sid).contains("denied"));
    assert_eq!(task_state(&h), TaskState::Review);

    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();
    coding_rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&h.env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn coding_role_same_request_not_affected() {
    let h = harness("coding unaffected");
    let target = h.env.workdir.join("edit me.txt");
    let (sid, rt) = coding_session(&h, "scripted").await;
    assert_eq!(role_of(&h, &sid), SessionRole::Primary);
    assert!(!target.exists());

    let turn = prompt(&rt, &format!("EDIT-PATH: {}\n", target.display()));
    let p = pending(&h).await;
    assert_eq!(p.classified_kind, Some(WireClass::WorkspaceEdit));
    // Not decided by policy: it waits for the user, and nothing was resolved yet.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(of_type(&h.env.events(), "approval.resolved").is_empty());
    assert!(!target.exists());

    h.svc
        .resolve_by_user(
            &h.env.task,
            &p.approval_id,
            UserDecision::Approve,
            &p.operation_fingerprint,
        )
        .await
        .unwrap();
    assert_eq!(finished(turn).await, StopReason::EndTurn);
    let evs = h.env.events();
    let resolved = of_type(&evs, "approval.resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].actor.kind, ActorKind::User);
    assert!(resolved[0].payload.get("policy_rule_id").is_none());
    assert!(
        target.exists(),
        "the coding session's approved edit happened"
    );
    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();
    assert_replays(&h.env.store);
}

// ---- write_verdict --------------------------------------------------------------------------

fn context(h: &H, session: &SessionId) -> VerdictContext {
    VerdictContext {
        project_id: h.env.project.clone(),
        task_id: h.env.task.clone(),
        session_id: session.clone(),
        adapter_id: agentdock_core::AdapterId::parse(ADAPTER).unwrap(),
        head_sha: GitSha::parse(HEAD).unwrap(),
    }
}

fn record(
    h: &H,
    ctx: &VerdictContext,
    parsed: Result<Verdict, ReviewVerdictError>,
) -> Result<VerdictRecorded, TaskError> {
    record_with(h, ctx, &Redactor::new(&[], &[]), parsed)
}

fn record_with(
    h: &H,
    ctx: &VerdictContext,
    redactor: &Redactor,
    parsed: Result<Verdict, ReviewVerdictError>,
) -> Result<VerdictRecorded, TaskError> {
    let store = Arc::clone(&h.env.store);
    let mut out = None;
    let _ = store.transact(
        |tx| match write_verdict(tx, &store, ctx, redactor, parsed) {
            Ok(v) => {
                out = Some(Ok(v));
                Ok(())
            }
            Err(e) => {
                out = Some(Err(e));
                Err(agentdock_store::Error::Rejected("rolled back".into()))
            }
        },
    );
    out.expect("the closure ran")
}

fn block(json: &str) -> String {
    format!("<<<AGENTDOCK-VERDICT {NONCE}>>>\n{json}\n<<<END-AGENTDOCK-VERDICT {NONCE}>>>")
}

fn parse(json: &str) -> Result<Verdict, ReviewVerdictError> {
    parse_verdict(&block(json), NONCE, StopReason::EndTurn)
}

/// The summary and the verdict of `session`, in `seq` order.
fn verdict_events(
    evs: &[EventEnvelope],
    session: &SessionId,
) -> (Vec<EventEnvelope>, Vec<EventEnvelope>) {
    let mine: Vec<&EventEnvelope> = of_session(evs, session);
    let pick = |ty: &str| {
        mine.iter()
            .filter(|e| e.event_type.as_str() == ty)
            .map(|e| (*e).clone())
            .collect::<Vec<_>>()
    };
    (
        pick("session.summary_recorded"),
        pick("session.review_verdict_recorded"),
    )
}

/// A review session in a task in `review` that the verdict can be written for. Returns the
/// session; the parent and runtimes stay alive in the tuple.
async fn review_setup(h: &H) -> (SessionId, Arc<SessionRuntime>, Arc<SessionRuntime>) {
    let (coding, coding_rt) = coding_session(h, "echo").await;
    into_review(&h.env);
    let (sid, rt) = reviewer(h, &coding, "echo").await;
    assert_eq!(role_of(h, &sid), SessionRole::Review);
    (sid, rt, coding_rt)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn write_verdict_mergeable_uses_adapter_summary_actor() {
    let h = harness("verdict mergeable");
    let (sid, rt, coding_rt) = review_setup(&h).await;
    let before = h.env.events();
    let last_seq = of_session(&before, &sid).last().unwrap().seq;
    let verdict = parse(
        r#"{"verdict":"mergeable","blocking":[],"suggestions":[{"title":"Rename","category":"style"}]}"#,
    )
    .unwrap();
    let ctx = context(&h, &sid);

    let recorded = record(&h, &ctx, Ok(verdict.clone())).unwrap();
    assert_eq!(recorded.verdict, ReviewVerdict::Mergeable);
    assert_eq!(recorded.error, None);
    assert_eq!((recorded.blocking_count, recorded.suggestion_count), (0, 1));

    let evs = h.env.events();
    let (summaries, verdicts) = verdict_events(&evs, &sid);
    assert_eq!((summaries.len(), verdicts.len()), (1, 1));
    let (summary, verdict_ev) = (&summaries[0], &verdicts[0]);
    // The summary is the agent's text, so it comes from the adapter (the store requires it).
    assert_eq!(summary.actor.kind, ActorKind::Adapter);
    assert_eq!(summary.actor.id.as_deref(), Some(ADAPTER));
    assert_eq!(summary.payload["source"], "agent_generated");
    assert_eq!(summary.payload["purpose"], "completion");
    assert_eq!(summary.payload["content"]["text"], canonical_json(&verdict));
    assert_eq!(summary.payload["through_seq"], last_seq);
    assert!(summary.payload["through_seq"].as_u64().unwrap() < summary.seq);
    // The verdict is the orchestrator's, written right after it in the same transaction.
    assert_eq!(verdict_ev.actor.kind, ActorKind::Orchestrator);
    assert_eq!(verdict_ev.seq, summary.seq + 1);
    assert_eq!(verdict_ev.payload["verdict"], "mergeable");
    assert_eq!(verdict_ev.payload["head_sha"], HEAD);
    assert_eq!(verdict_ev.payload["blocking_count"], 0);
    assert_eq!(verdict_ev.payload["suggestion_count"], 1);
    assert_eq!(
        verdict_ev.payload["summary_id"],
        summary.payload["summary_id"]
    );
    assert!(verdict_ev.payload.get("error").is_none());
    // An AI verdict moves nothing.
    assert_eq!(task_state(&h), TaskState::Review);
    assert_eq!(
        evs.len(),
        before.len() + 2,
        "exactly the summary and the verdict were written"
    );

    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();
    coding_rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&h.env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn write_verdict_blocking_counts_findings() {
    let h = harness("verdict blocking");
    let (sid, rt, coding_rt) = review_setup(&h).await;
    let verdict = parse(
        r#"{"verdict":"blocking","blocking":[{"title":"a","category":"bug"},{"title":"b","category":"bug"}],"suggestions":[{"title":"c","category":"style"}]}"#,
    )
    .unwrap();
    let recorded = record(&h, &context(&h, &sid), Ok(verdict)).unwrap();
    assert_eq!(recorded.verdict, ReviewVerdict::Blocking);
    let (_, verdicts) = verdict_events(&h.env.events(), &sid);
    assert_eq!(verdicts[0].payload["verdict"], "blocking");
    assert_eq!(verdicts[0].payload["blocking_count"], 2);
    assert_eq!(verdicts[0].payload["suggestion_count"], 1);
    rt.shutdown(SessionOutcome::Failed).await.unwrap();
    coding_rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&h.env.store);
}

/// Windows of `len` characters of `text`.
fn windows(text: &str, len: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    chars.windows(len).map(|w| w.iter().collect()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn escaped_api_key_in_a_finding_is_redacted_in_the_summary() {
    let h = harness("verdict escaped key");
    let (sid, rt, coding_rt) = review_setup(&h).await;
    // `\u0073` is an `s`: the raw text has no `sk-ant-`, the parsed title has.
    let json = r#"{"verdict":"blocking","blocking":[{"title":"leak \u0073k-ant-api03-abcdefghijklmnopqrstuvwxyz0123","category":"security","file":"\u0073k-ant-api03-zyxwvutsrqponmlkjihgfedcba9876.rs","detail":"d \u0073k-ant-api03-ABCDEFGHIJKLMNOPQRSTUVWXYZ4567"}],"suggestions":[]}"#;
    let redactor = Redactor::new(&[], &[]);
    let raw = block(json);
    assert!(
        !raw.contains("sk-ant"),
        "the escape hides the key from the raw text"
    );
    assert!(
        redactor.redact_text(&raw).applied.is_empty(),
        "the redactor does not see the key in the raw text: this is the bypass"
    );
    let verdict = parse(json).unwrap();
    assert!(verdict.blocking[0].title.contains("sk-ant-api03-"));
    assert!(canonical_json(&verdict).contains("sk-ant-api03-"));

    record_with(&h, &context(&h, &sid), &redactor, Ok(verdict)).unwrap();
    let (summaries, _) = verdict_events(&h.env.events(), &sid);
    let content = summaries[0].payload["content"]["text"].as_str().unwrap();
    assert!(!content.contains("sk-"), "{content}");
    assert!(content.contains("[REDACTED:api_key]"), "{content}");
    let rules = summaries[0].redaction.applied_rules.clone();
    assert!(rules.contains(&"api_key".to_owned()), "{rules:?}");
    rt.shutdown(SessionOutcome::Failed).await.unwrap();
    coding_rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&h.env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn escaped_known_secret_in_a_finding_is_redacted_in_the_summary() {
    let h = harness("verdict escaped secret");
    let (sid, rt, coding_rt) = review_setup(&h).await;
    let secret = "Zx9-quartz-8Vb";
    let json = r#"{"verdict":"blocking","blocking":[{"title":"t","category":"bug","detail":"the token is \u005ax9-quartz-8Vb ok"}],"suggestions":[{"title":"\u005ax9-quartz-8Vb","category":"style"}]}"#;
    let redactor = Redactor::new(&[secret.to_owned()], &[]);
    let raw = block(json);
    assert!(!raw.contains(secret));
    assert!(
        redactor.redact_text(&raw).applied.is_empty(),
        "the raw text does not match the known secret"
    );
    let verdict = parse(json).unwrap();
    assert!(verdict.blocking[0].detail.contains(secret));

    record_with(&h, &context(&h, &sid), &redactor, Ok(verdict)).unwrap();
    let (summaries, _) = verdict_events(&h.env.events(), &sid);
    let content = summaries[0].payload["content"]["text"].as_str().unwrap();
    for w in windows(secret, 4) {
        assert!(!content.contains(&w), "{w:?} in {content}");
    }
    assert!(content.contains("[REDACTED:known_secret]"), "{content}");
    assert!(summaries[0]
        .redaction
        .applied_rules
        .contains(&"known_secret".to_owned()));
    rt.shutdown(SessionOutcome::Failed).await.unwrap();
    coding_rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&h.env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn category_that_redaction_changed_is_bad_json() {
    let h = harness("verdict secret category");
    let (sid, rt, coding_rt) = review_setup(&h).await;
    // A category the parser accepts (`^[a-z_]{1,40}$`) that is also a known secret of the
    // adapter: masked, it would be `[REDACTED:known_secret]`, no category any more.
    let secret = "secretvalue";
    let json = r#"{"verdict":"blocking","blocking":[{"title":"t","category":"secretvalue"}],"suggestions":[]}"#;
    let verdict = parse(json).expect("the parser accepts the category");
    assert_eq!(verdict.blocking[0].category, secret);
    let redactor = Redactor::new(&[], &[]).with_extra_known_secrets(&[secret.to_owned()]);
    assert!(
        redactor.redact_text(secret).value != secret,
        "the precondition: this redactor masks the category"
    );

    let recorded = record_with(&h, &context(&h, &sid), &redactor, Ok(verdict)).unwrap();
    assert_eq!(recorded.verdict, ReviewVerdict::Unparseable);
    assert_eq!(recorded.error, Some(ReviewVerdictError::BadJson));
    let (summaries, verdicts) = verdict_events(&h.env.events(), &sid);
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].actor.kind, ActorKind::Orchestrator);
    assert_eq!(
        summaries[0].payload["content"]["text"],
        "verdict unparseable: bad_json"
    );
    assert_eq!(verdicts[0].payload["verdict"], "unparseable");
    assert_eq!(verdicts[0].payload["error"], "bad_json");
    // No stored text holds the secret or a masked category.
    let all = serde_json::to_string(&h.env.events()).unwrap();
    assert!(!all.contains(secret), "{all}");
    rt.shutdown(SessionOutcome::Failed).await.unwrap();
    coding_rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&h.env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn size_limit_applies_after_redaction() {
    let h = harness("verdict redaction growth");
    let (sid, rt, coding_rt) = review_setup(&h).await;
    // Each 8-character secret becomes the longer `[REDACTED:known_secret]`.
    let secret = "AAAAAAAA";
    let detail = format!("{secret} ").repeat(120);
    let one = format!(r#"{{"title":"t","category":"bug","detail":"{detail}"}}"#);
    let list = vec![one; 25].join(",");
    let json = format!(r#"{{"verdict":"blocking","blocking":[{list}],"suggestions":[]}}"#);
    let redactor = Redactor::new(&[secret.to_owned()], &[]);
    let verdict = parse(&json).expect("the block parses");
    let before = canonical_json(&verdict).chars().count();
    let (red, rules) =
        agentdock_orchestrator::tasks::review_events::redact_verdict(&verdict, &redactor);
    let after = canonical_json(&red).chars().count();
    assert!(rules.iter().any(|r| r.as_str() == "known_secret"));
    assert!(before <= agentdock_core::redact::MAX_TEXT_CHARS, "{before}");
    assert!(after > agentdock_core::redact::MAX_TEXT_CHARS, "{after}");

    let recorded = record_with(&h, &context(&h, &sid), &redactor, Ok(verdict)).unwrap();
    assert_eq!(recorded.error, Some(ReviewVerdictError::TooLarge));
    let (summaries, _) = verdict_events(&h.env.events(), &sid);
    assert_eq!(
        summaries[0].payload["content"]["text"],
        "verdict unparseable: too_large"
    );
    assert!(summaries[0].redaction.applied_rules.is_empty());
    rt.shutdown(SessionOutcome::Failed).await.unwrap();
    coding_rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&h.env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn write_verdict_unparseable_uses_host_summary() {
    let h = harness("verdict unparseable");
    let (coding, coding_rt) = coding_session(&h, "echo").await;
    into_review(&h.env);
    let kinds = [
        ReviewVerdictError::NoBlock,
        ReviewVerdictError::TooLarge,
        ReviewVerdictError::TurnNotEnded,
    ];
    for kind in kinds {
        let (sid, rt) = reviewer(&h, &coding, "echo").await;
        assert_eq!(role_of(&h, &sid), SessionRole::Review);
        let recorded = record(&h, &context(&h, &sid), Err(kind)).unwrap();
        assert_eq!(recorded.verdict, ReviewVerdict::Unparseable);
        assert_eq!(recorded.error, Some(kind));

        let (summaries, verdicts) = verdict_events(&h.env.events(), &sid);
        assert_eq!((summaries.len(), verdicts.len()), (1, 1), "{kind:?}");
        // The host wrote this text, so it is not an `agent_generated` summary of the adapter.
        assert_eq!(summaries[0].actor.kind, ActorKind::Orchestrator, "{kind:?}");
        assert_eq!(summaries[0].payload["source"], "host_generated");
        assert_eq!(
            summaries[0].payload["content"]["text"],
            format!("verdict unparseable: {}", error_kind(kind))
        );
        assert_eq!(verdicts[0].actor.kind, ActorKind::Orchestrator);
        assert_eq!(verdicts[0].payload["verdict"], "unparseable");
        assert_eq!(verdicts[0].payload["error"], error_kind(kind));
        assert_eq!(verdicts[0].payload["blocking_count"], 0);
        assert_eq!(verdicts[0].payload["suggestion_count"], 0);
        assert_eq!(
            verdicts[0].payload["summary_id"],
            summaries[0].payload["summary_id"]
        );
        rt.shutdown(SessionOutcome::Failed).await.unwrap();
    }
    assert_eq!(task_state(&h), TaskState::Review);
    coding_rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&h.env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn second_verdict_rejected_by_store() {
    let h = harness("second verdict");
    let (sid, rt, coding_rt) = review_setup(&h).await;
    let ctx = context(&h, &sid);
    let ok = parse(r#"{"verdict":"mergeable","blocking":[],"suggestions":[]}"#).unwrap();
    record(&h, &ctx, Ok(ok.clone())).unwrap();
    let after_first = h.env.events();
    assert_eq!(verdict_events(&after_first, &sid).1.len(), 1);

    for second in [Ok(ok), Err(ReviewVerdictError::NoBlock)] {
        match record(&h, &ctx, second) {
            Err(TaskError::Store(agentdock_store::Error::Rejected(why))) => {
                assert!(why.contains("at most one"), "{why}");
            }
            other => panic!("the store did not refuse a second verdict: {other:?}"),
        }
        // The refused attempt wrote nothing, not even its summary.
        assert_eq!(h.env.events().len(), after_first.len());
    }
    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();
    coding_rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&h.env.store);
}

/// 100 findings whose block fits in 64 KiB, but whose canonical JSON (which spells out the
/// missing `detail` fields) is longer than the 65,536 characters a summary can hold.
fn oversized_when_canonical() -> String {
    let missing = format!(r#"{{"title":"{}","category":"a"}}"#, "t".repeat(300));
    let full = format!(
        r#"{{"title":"{}","category":"a","detail":"{}"}}"#,
        "t".repeat(300),
        "d".repeat(800)
    );
    let list = format!(
        "{},{}",
        vec![missing.as_str(); 30].join(","),
        vec![full.as_str(); 20].join(",")
    );
    format!(r#"{{"verdict":"blocking","blocking":[{list}],"suggestions":[{list}]}}"#)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversized_canonical_json_becomes_too_large() {
    let h = harness("oversized canonical");
    let (sid, rt, coding_rt) = review_setup(&h).await;
    let json = oversized_when_canonical();
    // The preconditions: the block is accepted by the parser, and only its canonical form is too
    // long for a summary.
    assert!(json.len() <= VERDICT_MAX_BYTES, "{}", json.len());
    let verdict = parse(&json).expect("the block parses");
    assert_eq!(
        (verdict.blocking.len(), verdict.suggestions.len()),
        (50, 50)
    );
    let canonical = canonical_json(&verdict);
    assert!(canonical.chars().count() > agentdock_core::redact::MAX_TEXT_CHARS);

    let recorded = record(&h, &context(&h, &sid), Ok(verdict)).unwrap();
    assert_eq!(recorded.verdict, ReviewVerdict::Unparseable);
    assert_eq!(recorded.error, Some(ReviewVerdictError::TooLarge));
    let (summaries, verdicts) = verdict_events(&h.env.events(), &sid);
    assert_eq!(summaries[0].payload["source"], "host_generated");
    assert_eq!(summaries[0].actor.kind, ActorKind::Orchestrator);
    assert_eq!(
        summaries[0].payload["content"]["text"],
        "verdict unparseable: too_large"
    );
    assert_eq!(verdicts[0].payload["verdict"], "unparseable");
    assert_eq!(verdicts[0].payload["error"], "too_large");
    assert_eq!(verdicts[0].payload["blocking_count"], 0);
    rt.shutdown(SessionOutcome::Failed).await.unwrap();
    coding_rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&h.env.store);
}

// ---- turn_agent_text ------------------------------------------------------------------------

fn delta(session: &SessionId, h: &H, turn: Option<&TurnId>, channel: MessageChannel, text: &str) {
    h.env.append(
        Some(session),
        ActorKind::Adapter,
        EventBody::SessionMessageDelta(SessionMessageDeltaPayload {
            turn_id: turn.cloned(),
            channel,
            content: TextOrRef {
                text: Some(text.to_owned()),
                text_ref: None,
            },
            coalesced_chunks: None,
        }),
    );
}

fn text_of(
    h: &H,
    session: &SessionId,
    turn: &TurnId,
) -> agentdock_orchestrator::tasks::turn_text::TurnAgentText {
    let mut out = None;
    h.env
        .store
        .transact(|tx| {
            out = Some(turn_agent_text(tx, h.env.store.authority(), session, turn).unwrap());
            Ok(())
        })
        .unwrap();
    out.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn turn_agent_text_reads_only_agent_channel_of_that_turn() {
    let h = harness("turn text");
    let (sid, rt, coding_rt) = review_setup(&h).await;
    let (t1, t2, t3) = (TurnId::generate(), TurnId::generate(), TurnId::generate());
    let good = block(r#"{"verdict":"mergeable","blocking":[],"suggestions":[]}"#);
    // Turn 1: an earlier turn with its own block. Turn 2: the one that is read, with every
    // other channel mixed in. Turn 3: the only block is in the thought channel. Also a delta
    // without a turn.
    delta(&sid, &h, Some(&t1), MessageChannel::AgentMessage, &good);
    delta(&sid, &h, Some(&t2), MessageChannel::AgentMessage, "Hello ");
    delta(
        &sid,
        &h,
        Some(&t2),
        MessageChannel::AgentThought,
        "SECRET THOUGHT",
    );
    delta(
        &sid,
        &h,
        Some(&t2),
        MessageChannel::UserMessage,
        "USER ECHO",
    );
    delta(&sid, &h, None, MessageChannel::AgentMessage, "NO TURN");
    delta(&sid, &h, Some(&t2), MessageChannel::AgentMessage, "world");
    delta(&sid, &h, Some(&t3), MessageChannel::AgentThought, &good);
    delta(
        &sid,
        &h,
        Some(&t3),
        MessageChannel::AgentMessage,
        "I have no verdict.",
    );

    // The preconditions: every kind of delta above is stored, so each exclusion below is real.
    let deltas = of_type(&h.env.events(), "session.message_delta").len();
    assert!(deltas >= 8, "{deltas}");
    let channels: Vec<String> = of_type(&h.env.events(), "session.message_delta")
        .iter()
        .map(|e| e.payload["channel"].as_str().unwrap().to_owned())
        .collect();
    for want in ["agent_message", "agent_thought", "user_message"] {
        assert!(channels.iter().any(|c| c == want), "{want} in {channels:?}");
    }

    let two = text_of(&h, &sid, &t2);
    assert_eq!(two.text, "Hello world");
    assert!(!two.compacted);
    assert_eq!(text_of(&h, &sid, &t1).text, good);
    // A turn with only a thought block has no verdict: the thought does not count.
    let three = text_of(&h, &sid, &t3);
    assert_eq!(three.text, "I have no verdict.");
    assert_eq!(
        three.parse(NONCE, StopReason::EndTurn),
        Err(ReviewVerdictError::NoBlock)
    );
    // Another session's turn text is empty.
    let other = SessionId::generate();
    assert_eq!(text_of(&h, &other, &t1).text, "");
    // The turn that did say it parses.
    assert!(text_of(&h, &sid, &t1)
        .parse(NONCE, StopReason::EndTurn)
        .is_ok());
    assert_eq!(
        text_of(&h, &sid, &t1).parse(NONCE, StopReason::Cancelled),
        Err(ReviewVerdictError::TurnNotEnded)
    );

    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();
    coding_rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&h.env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn turn_text_with_a_stored_reference_is_bad_json() {
    use agentdock_core::payload::common::ArtifactRef;
    let h = harness("turn text ref");
    let (sid, rt, coding_rt) = review_setup(&h).await;
    let turn = TurnId::generate();
    h.env.append(
        Some(&sid),
        ActorKind::Adapter,
        EventBody::SessionMessageDelta(SessionMessageDeltaPayload {
            turn_id: Some(turn.clone()),
            channel: MessageChannel::AgentMessage,
            content: TextOrRef {
                text: None,
                text_ref: Some(ArtifactRef {
                    path: "turn.txt".into(),
                    sha256: Sha256Hex::parse(&"0".repeat(64)).unwrap(),
                    bytes: 10,
                }),
            },
            coalesced_chunks: None,
        }),
    );
    // The rest of the block is inline, so only the reference makes the text untrustworthy.
    delta(
        &sid,
        &h,
        Some(&turn),
        MessageChannel::AgentMessage,
        &block(r#"{"verdict":"mergeable","blocking":[],"suggestions":[]}"#),
    );
    let text = text_of(&h, &sid, &turn);
    assert!(text.compacted);
    assert!(parse_verdict(&text.text, NONCE, StopReason::EndTurn).is_ok());
    assert_eq!(
        text.parse(NONCE, StopReason::EndTurn),
        Err(ReviewVerdictError::BadJson)
    );
    assert_eq!(
        text.parse(NONCE, StopReason::Cancelled),
        Err(ReviewVerdictError::TurnNotEnded)
    );
    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();
    coding_rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&h.env.store);
}
