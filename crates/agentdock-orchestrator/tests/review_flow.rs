//! P8-3 §6 `review_flow.rs`, P8-3b PR 2 and PR 3a: one review round of `TaskService` — the reviewer
//! child session that starts with T23 (or T06), its single turn, the verdict events it becomes,
//! and the ways out of `review` (T27, T28, T31, a new round).
//! Same fixture as `task_flow.rs` (`tests/common/task_fx.rs`): the P3-3 mock agent with
//! `--scenario scripted`; a test edits the launch of the reviewer only (`reviewer_edit`) to give
//! it a verdict, or a failure scenario.
//!
//! Nothing here waits with a fixed delay: a test waits for a state (`wait_*`), or holds a
//! `TaskTestHooks` point and releases it. A "nothing happens" claim is checked by `never`, a
//! bounded wait for an event that must not come.
//!
//! Not here: `reviewer_never_gets_questions` (needs P4-5a) and
//! `reviewer_denial_limit_through_hook` (P4-5b gives a reviewer session no limit yet).

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agentdock_core::metrics::{decode_events, task_metrics};
use agentdock_core::payload::common::Failure;
use agentdock_core::payload::operation::{FailureEffect, ReconcileFinding};
use agentdock_core::payload::session::{
    DenialLimits, DenialTrip, SessionDenialLimitReachedPayload,
};
use agentdock_core::payload::session::{ReviewVerdict, ReviewVerdictError};
use agentdock_core::{
    ActorKind, EventBody, EventEnvelope, OperationKind, SessionId, SessionRole, SessionState,
    TaskId, TaskState, TaskTrigger,
};
use agentdock_orchestrator::acceptance::AcceptanceStatus;
use agentdock_orchestrator::tasks::{
    EditLaunchFn, FindingsView, ReviewFailure, ReviewFailureCode, ReviewerStatus, TestHookFn,
};
use agentdock_orchestrator::{AcceptanceService, ChecklistInput};
use agentdock_orchestrator::{
    EffectOutcome, GuardError, ReviewFault, SessionConfig, ShutdownSite, TaskError, TaskTestHooks,
};
use common::pr_fx::PrFx;
use common::task_fx::*;
use common::{all_events, assert_replays, force_kill_image, migrate_own_db, task_change, TempDir};
use tokio::sync::Notify;

const MERGEABLE: &str = r#"{"verdict":"mergeable","blocking":[],"suggestions":[]}"#;
const BLOCKING: &str = r#"{"verdict":"blocking","blocking":[{"title":"Panic","category":"bug","file":"a.rs","line":3,"detail":"x"}],"suggestions":[]}"#;

/// Changes the launch of every reviewer (role `review`) to run `args` instead of the adapter's.
fn reviewer_edit(args: &[&str]) -> EditLaunchFn {
    let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    Arc::new(move |cfg: &mut SessionConfig| {
        if cfg.role == SessionRole::Review {
            cfg.command.args = args.clone();
        }
    })
}

/// The reviewer prints `json` as its verdict block (nonce taken from the brief).
fn verdict_edit(json: &str) -> EditLaunchFn {
    reviewer_edit(&["--scenario", "scripted", "--arg", json])
}

/// The `n`-th reviewer launch runs the `n`-th argument list; the last list serves every later one.
fn reviewer_edits(rounds: &[&[&str]]) -> EditLaunchFn {
    let edits: Vec<EditLaunchFn> = rounds.iter().map(|args| reviewer_edit(args)).collect();
    let launches = AtomicUsize::new(0);
    Arc::new(move |cfg: &mut SessionConfig| {
        if cfg.role == SessionRole::Review {
            let n = launches.fetch_add(1, Ordering::SeqCst);
            edits[n.min(edits.len() - 1)](cfg);
        }
    })
}

/// A blocking verdict with one finding of `category`.
fn blocking_with(category: &str) -> String {
    BLOCKING.replace("\"bug\"", &format!("\"{category}\""))
}

fn opts(edit: EditLaunchFn, mut hooks: TaskTestHooks) -> Opts {
    hooks.edit_launch = Some(edit);
    Opts {
        hooks,
        ..Opts::default()
    }
}

/// A `before_trust_check` hook that holds the `n`-th call (the first is the preparation's, the
/// second the reviewer's); `reached` fires when it holds, `release` lets it go.
fn gate_nth(n: usize) -> (Arc<Notify>, Arc<Notify>, TestHookFn) {
    let (reached, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (r, l) = (reached.clone(), release.clone());
    let calls = Arc::new(AtomicUsize::new(0));
    let hook: TestHookFn = Arc::new(move || {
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

/// Waits for `signal`, bounded.
async fn seen(signal: &Notify) {
    tokio::time::timeout(LONG, signal.notified())
        .await
        .expect("the test hook was never reached");
}

/// A task whose checks pass and whose implementation is done: T13 is written and the checks run;
/// T23 (and the reviewer) follow. Does not wait.
async fn to_review(fx: &Fx) -> TaskId {
    fx.write_checks(&[check_def("unit", &["exit", "0"])]);
    git_ok(&fx.src, &["config", "user.name", "t"]);
    git_ok(&fx.src, &["config", "user.email", "t@example.invalid"]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    fx.svc().implementation_done(&task, None).await.unwrap();
    task
}

fn of_type<'a>(evs: &'a [EventEnvelope], ty: &str) -> Vec<&'a EventEnvelope> {
    evs.iter().filter(|e| e.event_type.as_str() == ty).collect()
}

fn of_session<'a>(
    evs: &'a [EventEnvelope],
    session: &SessionId,
    ty: &str,
) -> Vec<&'a EventEnvelope> {
    of_type(evs, ty)
        .into_iter()
        .filter(|e| e.session_id.as_ref() == Some(session))
        .collect()
}

fn reviewers(fx: &Fx, task: &TaskId) -> Vec<agentdock_store::SessionRow> {
    fx.sessions(task)
        .into_iter()
        .filter(|s| s.role == SessionRole::Review)
        .collect()
}

fn interruptions(evs: &[EventEnvelope]) -> Vec<&EventEnvelope> {
    evs.iter()
        .filter(|e| is_task_change(e) && e.payload["to"] == "interrupted")
        .collect()
}

/// True when `pred` never holds for the task's events during a short bounded wait. Used for
/// "nothing is written"; the other half of such a test is the positive event that proves the
/// path that could have written it was reached.
async fn never(fx: &Fx, task: &TaskId, pred: impl Fn(&[EventEnvelope]) -> bool) -> bool {
    tokio::time::timeout(
        Duration::from_secs(2),
        fx.wait_events(task, "an event that must not come", pred),
    )
    .await
    .is_err()
}

fn verdict_of(fx: &Fx, task: &TaskId, session: &SessionId) -> Vec<EventEnvelope> {
    of_session(
        &fx.task_events(task),
        session,
        "session.review_verdict_recorded",
    )
    .into_iter()
    .cloned()
    .collect()
}

/// A closing transition of `session` to `closed` and its outcome.
fn closed_outcome(evs: &[EventEnvelope], session: &SessionId) -> Option<String> {
    evs.iter()
        .find(|e| {
            is_session_change(e)
                && e.session_id.as_ref() == Some(session)
                && e.payload["to"] == "closed"
        })
        .and_then(|e| e.payload["outcome"].as_str().map(str::to_owned))
}

// ---- the round --------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_is_fresh_child_review_role() {
    let fx = Fx::with(
        "rv-fresh",
        opts(verdict_edit(MERGEABLE), TaskTestHooks::default()),
    )
    .await;
    let task = to_review(&fx).await;
    fx.wait_review_settled(&task).await;
    let rows = fx.sessions(&task);
    assert_eq!(rows.len(), 2, "one implementation session and one reviewer");
    let (coding, review) = (&rows[0], &rows[1]);
    assert_eq!(review.role, SessionRole::Review);
    assert_eq!(review.parent_session_id.as_ref(), Some(&coding.id));
    let evs = fx.task_events(&task);
    let created = of_session(&evs, &review.id, "session.created");
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].payload["role"], "review");
    assert_eq!(created[0].payload["launch_method"], "new");
    assert_eq!(created[0].payload["parent_session_id"], coding.id.as_str());
    assert!(created[0].payload.get("supersedes_session_id").is_none());
    let launched = fx.launched.lock().unwrap().clone();
    let l = launched
        .iter()
        .find(|l| l.role == SessionRole::Review)
        .unwrap();
    assert_eq!(
        l.cwd,
        fx.worktree_of(&task),
        "the reviewer reads the task worktree"
    );
    assert!(l.supersedes.is_none());
    assert!(
        l.agent_config_paths.contains(&".mcp.json".to_owned()),
        "the reviewer gets the same fs-guard paths as the coding session"
    );
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn brief_has_only_allowed_parts() {
    let fx = Fx::with(
        "rv-brief",
        opts(verdict_edit(MERGEABLE), TaskTestHooks::default()),
    )
    .await;
    fx.write_checks(&[check_def("unit", &["exit", "0"])]);
    git_ok(&fx.src, &["config", "user.name", "t"]);
    git_ok(&fx.src, &["config", "user.email", "t@example.invalid"]);
    let task = fx.create_with_issue("SAY: ok", Some(issue())).await;
    fx.wait_task(&task, TaskState::Running).await;
    // The session is idle before the first prompt too: wait for that prompt, then for its end.
    fx.wait_events(&task, "the first prompt", |evs| {
        evs.iter()
            .any(|e| e.event_type.as_str() == "session.prompt_submitted")
    })
    .await;
    fx.wait_session(&task, SessionState::Idle).await;
    // The implementer's transcript: a user prompt and the agent's answer to it.
    fx.svc()
        .prompt(&task, "SAY: transcript-only-xyz")
        .await
        .unwrap();
    fx.wait_events(&task, "the second turn", |evs| {
        evs.iter()
            .filter(|e| e.event_type.as_str() == "session.prompt_submitted")
            .count()
            == 2
    })
    .await;
    fx.wait_session(&task, SessionState::Idle).await;
    std::fs::write(fx.worktree_of(&task).join("done.txt"), "done\n").unwrap();
    fx.svc()
        .implementation_done(&task, Some("Add done.txt"))
        .await
        .unwrap();
    fx.wait_review_settled(&task).await;

    let evs = fx.task_events(&task);
    let coding = fx.sessions(&task)[0].id.clone();
    let impl_prompts: Vec<String> = evs
        .iter()
        .filter(|e| {
            e.event_type.as_str() == "session.prompt_submitted"
                && e.session_id.as_ref() == Some(&coding)
        })
        .map(prompt_text)
        .collect();
    assert!(impl_prompts
        .iter()
        .any(|p| p.contains("transcript-only-xyz")));
    assert!(impl_prompts[0].contains(agentdock_orchestrator::tasks::prompts::BOUNDARIES));
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    let brief = prompt_text(of_session(&evs, &reviewer, "session.prompt_submitted")[0]);
    let tested = evs
        .iter()
        .filter(|e| e.event_type.as_str() == "task.checkpoint_recorded")
        .next_back()
        .unwrap();
    let head = tested.payload["worktree"]["head_sha"].as_str().unwrap();
    let branch = fx.store.task(&task).unwrap().unwrap().branch.unwrap();
    for want in [
        "SAY: ok",
        "https://github.com/o/r/issues/7",
        "Parser crash",
        &format!("Branch: {branch}"),
        &format!("Tested commit: {head}"),
        "done.txt",
        "unit: Passed",
        "<<<AGENTDOCK-VERDICT NONCE>>>",
        "Verdict nonce: ",
    ] {
        assert!(
            brief.contains(want),
            "{want:?} missing from the brief:\n{brief}"
        );
    }
    assert!(
        !brief.contains("transcript-only-xyz"),
        "the implementer's transcript"
    );
    assert!(!brief.contains(agentdock_orchestrator::tasks::prompts::BOUNDARIES));
    assert!(!brief.contains("Do not push"));
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mergeable_waits_for_user() {
    let fx = Fx::with(
        "rv-mergeable",
        opts(verdict_edit(MERGEABLE), TaskTestHooks::default()),
    )
    .await;
    let task = to_review(&fx).await;
    fx.wait_review_settled(&task).await;
    let evs = fx.task_events(&task);
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    let t23 = task_change_to(&evs, "review").unwrap();
    // Nothing moved the task after T23, and the verdict is not an approval.
    assert!(
        !evs.iter().any(|e| is_task_change(e) && e.seq > t23.seq),
        "{:#?}",
        summary(&evs)
    );
    let v = verdict_of(&fx, &task, &reviewer);
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].payload["verdict"], "mergeable");
    assert_eq!(
        closed_outcome(&evs, &reviewer).as_deref(),
        Some("succeeded")
    );
    let view = findings(&fx, &task).await;
    let shown = view.verdict.expect("a verdict");
    assert_eq!(shown.verdict, ReviewVerdict::Mergeable);
    assert!(shown.current && shown.blocking.is_empty());
    assert_eq!((view.reviewer, view.failure), (None, None));
    // Only the user moves it. Without a checklist nothing needs an acknowledgement.
    fx.svc().review_proceed_to_pr(&task, &[]).await.unwrap();
    let evs = fx.task_events(&task);
    let t28 = task_change_to(&evs, "pr").unwrap();
    assert_eq!(t28.actor.kind, ActorKind::User);
    assert_eq!(t28.payload["from"], "review");
    assert_eq!(t28.payload["trigger"], "review_passed");
    assert!(t28
        .payload
        .get("acceptance_ack")
        .is_none_or(|v| v.is_null()));
    // The command is no second T28.
    let again = fx.svc().review_proceed_to_pr(&task, &[]).await;
    assert!(matches!(again, Err(TaskError::Transition(_))), "{again:?}");
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn verdict_event_recorded_not_approval() {
    let fx = Fx::with(
        "rv-event",
        opts(verdict_edit(MERGEABLE), TaskTestHooks::default()),
    )
    .await;
    let task = to_review(&fx).await;
    fx.wait_review_settled(&task).await;
    let evs = fx.task_events(&task);
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    let summaries = of_session(&evs, &reviewer, "session.summary_recorded");
    let verdicts = of_session(&evs, &reviewer, "session.review_verdict_recorded");
    assert_eq!((summaries.len(), verdicts.len()), (1, 1));
    let (s, v) = (summaries[0], verdicts[0]);
    assert_eq!(
        s.actor.kind,
        ActorKind::Adapter,
        "the agent's text: the adapter's summary"
    );
    assert_eq!(s.payload["source"], "agent_generated");
    assert_eq!(s.payload["purpose"], "completion");
    assert_eq!(v.actor.kind, ActorKind::Orchestrator);
    assert_eq!(v.payload["verdict"], "mergeable");
    assert_eq!(v.payload["summary_id"], s.payload["summary_id"]);
    let head = evs
        .iter()
        .filter(|e| e.event_type.as_str() == "task.checkpoint_recorded")
        .next_back()
        .unwrap()
        .payload["worktree"]["head_sha"]
        .clone();
    assert_eq!(v.payload["head_sha"], head, "the briefed (tested) commit");
    assert!(s.seq < v.seq);
    assert_eq!(fx.state(&task), TaskState::Review);
    assert!(
        !evs.iter()
            .any(|e| is_task_change(e) && e.payload["to"] == "pr"),
        "an AI verdict never moves the task to pr"
    );
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agent_mergeable_never_moves_to_pr_alone() {
    let fx = Fx::with(
        "rv-nopr",
        opts(verdict_edit(MERGEABLE), TaskTestHooks::default()),
    )
    .await;
    let task = to_review(&fx).await;
    fx.wait_review_settled(&task).await;
    // The round is over (reviewer closed, registration removed); a scheduler step and a bounded
    // wait for any later task change find nothing to do.
    fx.svc().tick().await.unwrap();
    let after = fx.task_events(&task).last().unwrap().seq;
    assert!(
        never(&fx, &task, |evs| evs
            .iter()
            .any(|e| is_task_change(e) && e.seq > after))
        .await
    );
    assert_eq!(fx.state(&task), TaskState::Review);
    assert_replays(&fx.store);
}

/// A blocking verdict sends the task back by itself: summary, verdict, T27, then the findings go
/// to the live implementation session as its next prompt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blocking_verdict_sends_back() {
    let fx = Fx::with(
        "rv-blocking",
        opts(verdict_edit(BLOCKING), TaskTestHooks::default()),
    )
    .await;
    let task = to_review(&fx).await;
    let coding = fx.sessions(&task)[0].id.clone();
    fx.wait_events(&task, "the repair prompt", |evs| {
        of_session(evs, &coding, "session.prompt_submitted").len() == 2
    })
    .await;
    let evs = fx.task_events(&task);
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    let v = verdict_of(&fx, &task, &reviewer);
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].payload["verdict"], "blocking");
    assert_eq!(v[0].payload["blocking_count"], 1);
    assert_eq!(
        closed_outcome(&evs, &reviewer).as_deref(),
        Some("succeeded")
    );
    let t27 = t27s(&evs);
    assert_eq!(t27.len(), 1, "{:#?}", summary(&evs));
    assert_eq!(t27[0].payload["from"], "review");
    assert_eq!(t27[0].payload["to"], "running");
    assert_eq!(t27[0].actor.kind, ActorKind::Orchestrator);
    assert!(v[0].seq < t27[0].seq, "the verdict is stored first");
    assert_eq!(interventions(&fx, &task), 1, "only the done click");
    let prompt = of_session(&evs, &coding, "session.prompt_submitted")[1];
    assert!(t27[0].seq < prompt.seq, "persist, then prompt");
    assert_eq!(prompt.payload["origin"], "orchestrator");
    let text = prompt_text(prompt);
    for want in [
        "Panic",
        "bug",
        "a.rs:3",
        agentdock_orchestrator::tasks::prompts::BOUNDARIES,
    ] {
        assert!(text.contains(want), "{want:?} missing from:\n{text}");
    }
    assert_eq!(fx.state(&task), TaskState::Running);
    assert_eq!(fx.svc().reviewer_status(&task).await.unwrap(), None);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// The human interventions the dogfood metrics count for the task (P9-2a).
fn interventions(fx: &Fx, task: &TaskId) -> u32 {
    let events = decode_events(fx.task_events(task));
    task_metrics(&events).unwrap().human_interventions
}

/// Every T27 of the task.
fn t27s(evs: &[EventEnvelope]) -> Vec<&EventEnvelope> {
    evs.iter()
        .filter(|e| is_task_change(e) && e.payload["trigger"] == "review_blocking_findings")
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unparseable_verdict_is_recorded_and_the_task_stays() {
    // No `--arg`: the reviewer answers with plain text and no block.
    let fx = Fx::with(
        "rv-noblock",
        opts(
            reviewer_edit(&["--scenario", "scripted"]),
            TaskTestHooks::default(),
        ),
    )
    .await;
    let task = to_review(&fx).await;
    fx.wait_review_settled(&task).await;
    let evs = fx.task_events(&task);
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    let summaries = of_session(&evs, &reviewer, "session.summary_recorded");
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].actor.kind, ActorKind::Orchestrator);
    assert_eq!(summaries[0].payload["source"], "host_generated");
    assert_eq!(
        summaries[0].payload["content"]["text"],
        "verdict unparseable: no_block"
    );
    let v = verdict_of(&fx, &task, &reviewer);
    assert_eq!(v[0].payload["verdict"], "unparseable");
    assert_eq!(v[0].payload["error"], "no_block");
    assert_eq!(closed_outcome(&evs, &reviewer).as_deref(), Some("failed"));
    assert_eq!(fx.state(&task), TaskState::Review);
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nonce_from_previous_round_rejected() {
    let fx = Fx::with(
        "rv-nonce",
        opts(
            reviewer_edit(&[
                "--scenario",
                "scripted",
                "--arg",
                MERGEABLE,
                "--nonce",
                "0123456789abcdef",
            ]),
            TaskTestHooks::default(),
        ),
    )
    .await;
    let task = to_review(&fx).await;
    fx.wait_review_settled(&task).await;
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    let evs = fx.task_events(&task);
    let brief = prompt_text(of_session(&evs, &reviewer, "session.prompt_submitted")[0]);
    assert!(
        !brief.contains("0123456789abcdef"),
        "the block's nonce is not this round's"
    );
    let v = verdict_of(&fx, &task, &reviewer);
    assert_eq!(v[0].payload["verdict"], "unparseable");
    assert_eq!(v[0].payload["error"], "wrong_nonce");
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_write_permission_denied_by_policy() {
    // The reviewer-only directive: the implementation prompt has no `Verdict nonce:` line.
    let fx = Fx::new("rv-denied").await;
    let task = to_review_with(&fx, "SAY: ok\nREVIEWER-EDIT-PATH: readme.txt").await;
    fx.wait_review_settled(&task).await;
    let evs = fx.task_events(&task);
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    let requested = of_session(&evs, &reviewer, "approval.requested");
    assert_eq!(
        requested.len(),
        1,
        "the reviewer's request reached the approval service"
    );
    let resolved = of_session(&evs, &reviewer, "approval.resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].actor.kind, ActorKind::Policy);
    assert_eq!(resolved[0].payload["state"], "denied");
    assert_eq!(
        resolved[0].payload["policy_rule_id"],
        "builtin.reviewer_read_only"
    );
    assert_eq!(
        std::fs::read_to_string(fx.worktree_of(&task).join("readme.txt"))
            .unwrap()
            .trim_end(),
        "source",
        "the reviewer's edit never happened"
    );
    assert_replays(&fx.store);
}

/// [`to_review`] with the given objective.
async fn to_review_with(fx: &Fx, objective: &str) -> TaskId {
    fx.write_checks(&[check_def("unit", &["exit", "0"])]);
    git_ok(&fx.src, &["config", "user.name", "t"]);
    git_ok(&fx.src, &["config", "user.email", "t@example.invalid"]);
    let (task, _) = fx.running_idle(objective).await;
    fx.svc().implementation_done(&task, None).await.unwrap();
    task
}

// ---- the reviewer breaks during its turn: T30 (step 2 row (a), whatever the lock order) ------

#[derive(Clone, Copy, Debug)]
enum Order {
    /// The watcher takes the lock first: step 2 is held until T30 is in the store.
    WatcherFirst,
    /// Step 2 takes the lock first (and writes nothing): the watcher is held until it is done.
    TurnFirst,
}

async fn reviewer_breaks(scenario: &str, reason: &str, actor: &str, from: &str, order: Order) {
    let (before_lock, after_unlock, watcher) = (
        Arc::new(Notify::new()),
        Arc::new(Notify::new()),
        Arc::new(Notify::new()),
    );
    let mut hooks = TaskTestHooks {
        review_turn_after_unlock: Some(after_unlock.clone()),
        ..TaskTestHooks::default()
    };
    match order {
        Order::WatcherFirst => hooks.review_turn_before_lock = Some(before_lock.clone()),
        Order::TurnFirst => hooks.watcher_before_lock = Some(watcher.clone()),
    }
    let tag = format!("rv-break-{scenario}-{order:?}");
    let fx = Fx::with(&tag, opts(reviewer_edit(&["--scenario", scenario]), hooks)).await;
    let task = to_review(&fx).await;
    match order {
        Order::WatcherFirst => {
            fx.wait_events(&task, "T30", |evs| !interruptions(evs).is_empty())
                .await;
            // Step 2 is still held: its registration is there and it has not run.
            assert_eq!(fx.svc().reviewer_status(&task).await.unwrap(), Some(false));
            before_lock.notify_one();
            seen(&after_unlock).await;
        }
        Order::TurnFirst => {
            seen(&after_unlock).await;
            // Step 2 ran and the watcher is held: the task is still in `review`.
            assert_eq!(fx.state(&task), TaskState::Review);
            assert!(interruptions(&fx.task_events(&task)).is_empty());
            watcher.notify_one();
            fx.wait_events(&task, "T30", |evs| !interruptions(evs).is_empty())
                .await;
        }
    }
    let evs = fx.task_events(&task);
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    assert!(
        session_change(&evs, &reviewer, "active", from).is_some(),
        "{:#?}",
        summary(&evs)
    );
    let t30 = interruptions(&evs);
    assert_eq!(t30.len(), 1, "exactly one T30");
    assert_eq!(t30[0].payload["from"], "review");
    assert_eq!(t30[0].payload["interruption"]["reason"], reason);
    assert_eq!(t30[0].payload["interruption"]["phase"], "review");
    assert_eq!(t30[0].actor.kind.as_str(), actor);
    let detail = t30[0].payload["interruption"]["detail"].as_str();
    let boom = detail.is_some_and(|d| d.contains("-32603: boom"));
    assert_eq!(boom, scenario == "prompt-error", "{detail:?}");
    assert!(of_session(&evs, &reviewer, "session.review_verdict_recorded").is_empty());
    assert!(of_session(&evs, &reviewer, "session.summary_recorded").is_empty());
    assert_ne!(
        fx.svc().reviewer_status(&task).await.unwrap(),
        Some(false),
        "the round is gone"
    );
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_exit_interrupts_review_watcher_first() {
    reviewer_breaks(
        "exit-mid-turn",
        "adapter_disconnected",
        "adapter",
        "disconnected",
        Order::WatcherFirst,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_exit_interrupts_review_turn_first() {
    reviewer_breaks(
        "exit-mid-turn",
        "adapter_disconnected",
        "adapter",
        "disconnected",
        Order::TurnFirst,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_prompt_error_interrupts_review_watcher_first() {
    reviewer_breaks(
        "prompt-error",
        "session_unavailable",
        "orchestrator",
        "failed",
        Order::WatcherFirst,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_prompt_error_interrupts_review_turn_first() {
    reviewer_breaks(
        "prompt-error",
        "session_unavailable",
        "orchestrator",
        "failed",
        Order::TurnFirst,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_protocol_error_interrupts_review_watcher_first() {
    reviewer_breaks(
        "oversize",
        "session_unavailable",
        "orchestrator",
        "failed",
        Order::WatcherFirst,
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_protocol_error_interrupts_review_turn_first() {
    reviewer_breaks(
        "oversize",
        "session_unavailable",
        "orchestrator",
        "failed",
        Order::TurnFirst,
    )
    .await;
}

/// The agent's reason reaches the T30 of a broken reviewer as it reaches a coding session's T14:
/// ACP `auth_required` is the `auth_required` stop, with the redacted text and its rules.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_auth_error_interrupts_review_with_the_agents_reason() {
    let edit = reviewer_edit(&["--scenario", "prompt-auth-required"]);
    let fx = Fx::with("rv-auth", opts(edit, TaskTestHooks::default())).await;
    let task = to_review(&fx).await;
    fx.wait_events(&task, "T30", |evs| !interruptions(evs).is_empty())
        .await;
    let evs = fx.task_events(&task);
    let t30 = interruptions(&evs)[0];
    let interruption = &t30.payload["interruption"];
    assert_eq!(t30.payload["from"], "review");
    assert_eq!(interruption["reason"], "auth_required");
    assert_eq!(t30.actor.kind.as_str(), "adapter");
    let detail = interruption["detail"].as_str().unwrap();
    assert!(detail.contains("Authentication required"), "{detail}");
    assert!(detail.contains("[REDACTED:"), "{detail}");
    assert!(!t30.redaction.applied_rules.is_empty());
    let token = format!("ghp_{}", "0".repeat(36));
    assert!(evs
        .iter()
        .all(|e| !serde_json::to_string(e).unwrap().contains(&token)));
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// L7: the reviewer's turn ended normally and a valid `mergeable` block is stored, then its
/// process dies before step 2 takes the lock. `prompt` returned `Ok`, but the stored session is
/// `disconnected`: nothing is recorded and the watcher writes T30. Here the watcher takes the
/// lock first, so step 2 meets a task that already left `review` (the stale arm answers).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_exit_between_turn_end_and_lock_interrupts_review_watcher_first() {
    let (before_lock, after_unlock) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let hooks = TaskTestHooks {
        review_turn_before_lock: Some(before_lock.clone()),
        review_turn_after_unlock: Some(after_unlock.clone()),
        ..TaskTestHooks::default()
    };
    let fx = Fx::with("rv-between", opts(verdict_edit(MERGEABLE), hooks)).await;
    let task = to_review(&fx).await;
    // The turn ended (S09) and step 2 is held before the lock.
    fx.wait_events(&task, "the reviewer's turn end", |evs| {
        reviewers(&fx, &task)
            .first()
            .is_some_and(|r| session_change(evs, &r.id, "active", "idle").is_some())
    })
    .await;
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    assert!(
        of_session(
            &fx.task_events(&task),
            &reviewer,
            "session.review_verdict_recorded"
        )
        .is_empty(),
        "step 2 has not run"
    );
    force_kill_image(&fx.exe);
    fx.wait_events(&task, "T30", |evs| !interruptions(evs).is_empty())
        .await;
    before_lock.notify_one();
    seen(&after_unlock).await;
    let evs = fx.task_events(&task);
    assert!(session_change(&evs, &reviewer, "idle", "disconnected").is_some());
    assert_eq!(interruptions(&evs).len(), 1);
    assert!(
        of_session(&evs, &reviewer, "session.review_verdict_recorded").is_empty(),
        "a valid block on a disconnected session is not recorded"
    );
    assert!(of_session(&evs, &reviewer, "session.summary_recorded").is_empty());
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// Same as above, but step 2 takes the lock first: the task is still in `review`, so only the
/// stored `disconnected` state (rows (a) and (a'')) keeps step 2 from recording the block.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_exit_between_turn_end_and_lock_interrupts_review_turn_first() {
    let (before_lock, after_unlock, watcher) = (
        Arc::new(Notify::new()),
        Arc::new(Notify::new()),
        Arc::new(Notify::new()),
    );
    let hooks = TaskTestHooks {
        review_turn_before_lock: Some(before_lock.clone()),
        review_turn_after_unlock: Some(after_unlock.clone()),
        watcher_before_lock: Some(watcher.clone()),
        ..TaskTestHooks::default()
    };
    let fx = Fx::with("rv-between2", opts(verdict_edit(MERGEABLE), hooks)).await;
    let task = to_review(&fx).await;
    fx.wait_events(&task, "the reviewer's turn end", |evs| {
        reviewers(&fx, &task)
            .first()
            .is_some_and(|r| session_change(evs, &r.id, "active", "idle").is_some())
    })
    .await;
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    force_kill_image(&fx.exe);
    fx.wait_events(&task, "the reviewer's exit", |evs| {
        session_change(evs, &reviewer, "idle", "disconnected").is_some()
    })
    .await;
    // Precondition: the task is still in review and the watcher has not written T30.
    assert_eq!(fx.state(&task), TaskState::Review);
    assert!(interruptions(&fx.task_events(&task)).is_empty());
    before_lock.notify_one();
    seen(&after_unlock).await;
    let evs = fx.task_events(&task);
    assert!(
        of_session(&evs, &reviewer, "session.review_verdict_recorded").is_empty(),
        "a valid block on a disconnected session is not recorded"
    );
    assert!(of_session(&evs, &reviewer, "session.summary_recorded").is_empty());
    assert!(interruptions(&evs).is_empty());
    watcher.notify_one();
    watcher.notify_one();
    fx.wait_events(&task, "T30", |evs| !interruptions(evs).is_empty())
        .await;
    assert_eq!(interruptions(&fx.task_events(&task)).len(), 1);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn implementation_exit_during_review_writes_no_t30() {
    let fx = Fx::with(
        "rv-impl-exit",
        opts(verdict_edit(MERGEABLE), TaskTestHooks::default()),
    )
    .await;
    let task = to_review(&fx).await;
    fx.wait_review_settled(&task).await;
    let coding = fx.sessions(&task)[0].id.clone();
    force_kill_image(&fx.exe);
    fx.wait_events(&task, "the implementation session's exit", |evs| {
        session_change(evs, &coding, "idle", "disconnected").is_some()
    })
    .await;
    let after = fx.task_events(&task).last().unwrap().seq;
    assert!(
        never(&fx, &task, |evs| evs
            .iter()
            .any(|e| is_task_change(e) && e.seq > after))
        .await
    );
    assert_eq!(fx.state(&task), TaskState::Review);
    assert!(interruptions(&fx.task_events(&task)).is_empty());
    fx.svc().cancel(&task).await.unwrap();
    assert_replays(&fx.store);
}

// ---- the turn does not hold the lock; stale reviewers -----------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review_turn_does_not_hold_task_lock() {
    let after_unlock = Arc::new(Notify::new());
    let hooks = TaskTestHooks {
        review_turn_after_unlock: Some(after_unlock.clone()),
        ..TaskTestHooks::default()
    };
    let fx = Fx::with(
        "rv-lock",
        opts(reviewer_edit(&["--scenario", "slow"]), hooks),
    )
    .await;
    let task = to_review(&fx).await;
    // Precondition: the reviewer's turn is running (S05 written, S09 not).
    fx.wait_events(&task, "the reviewer's turn", |evs| {
        reviewers(&fx, &task).first().is_some_and(|r| {
            session_change(evs, &r.id, "idle", "active").is_some()
                && session_change(evs, &r.id, "active", "idle").is_none()
        })
    })
    .await;
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    // The whole turn takes 10 s (50 chunks, 200 ms apart).
    tokio::time::timeout(Duration::from_secs(5), fx.svc().pause(&task))
        .await
        .expect("pause did not wait for the reviewer's turn")
        .unwrap();
    let evs = fx.task_events(&task);
    let t30 = interruptions(&evs);
    assert_eq!(t30[0].payload["interruption"]["reason"], "user_paused");
    seen(&after_unlock).await;
    let evs = fx.task_events(&task);
    assert_eq!(
        closed_outcome(&evs, &reviewer).as_deref(),
        Some("abandoned")
    );
    assert!(of_session(&evs, &reviewer, "session.review_verdict_recorded").is_empty());
    assert!(of_session(&evs, &reviewer, "session.summary_recorded").is_empty());
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// A reviewer whose shutdown at phase exit failed (the test hook says so), whose turn then ends
/// with a valid block: step 2 closes it with the outcome of the pause and writes no verdict.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_reviewer_is_closed_without_verdict() {
    let (before_lock, after_unlock) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let hooks = TaskTestHooks {
        review_turn_before_lock: Some(before_lock.clone()),
        review_turn_after_unlock: Some(after_unlock.clone()),
        skip_shutdown: Some(Arc::new(|site: ShutdownSite, _: &SessionId| {
            site == ShutdownSite::PhaseExit
        })),
        ..TaskTestHooks::default()
    };
    let fx = Fx::with("rv-stale", opts(verdict_edit(MERGEABLE), hooks)).await;
    let task = to_review(&fx).await;
    fx.wait_events(&task, "the reviewer's turn end", |evs| {
        reviewers(&fx, &task)
            .first()
            .is_some_and(|r| session_change(evs, &r.id, "active", "idle").is_some())
    })
    .await;
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    fx.svc().pause(&task).await.unwrap();
    // Precondition: the pause could not close the reviewer.
    let evs = fx.task_events(&task);
    assert!(
        closed_outcome(&evs, &reviewer).is_none(),
        "the hook skipped its shutdown"
    );
    assert_eq!(fx.svc().reviewer_status(&task).await.unwrap(), Some(true));
    before_lock.notify_one();
    seen(&after_unlock).await;
    let evs = fx.task_events(&task);
    assert_eq!(
        closed_outcome(&evs, &reviewer).as_deref(),
        Some("abandoned")
    );
    assert!(of_session(&evs, &reviewer, "session.review_verdict_recorded").is_empty());
    assert!(of_session(&evs, &reviewer, "session.summary_recorded").is_empty());
    assert_eq!(fx.state(&task), TaskState::Interrupted);
    assert_eq!(fx.svc().reviewer_status(&task).await.unwrap(), None);
    // The hook skipped the pause's shutdowns, so the implementation process is still there.
    force_kill_image(&fx.exe);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_exit_after_verdict_writes_no_t30() {
    let watcher = Arc::new(Notify::new());
    let hooks = TaskTestHooks {
        watcher_before_lock: Some(watcher.clone()),
        skip_shutdown: Some(Arc::new(|site: ShutdownSite, _: &SessionId| {
            site == ShutdownSite::AfterVerdict
        })),
        ..TaskTestHooks::default()
    };
    let fx = Fx::with("rv-after-verdict", opts(verdict_edit(MERGEABLE), hooks)).await;
    let task = to_review(&fx).await;
    fx.wait_events(&task, "the verdict", |evs| {
        !of_type(evs, "session.review_verdict_recorded").is_empty()
    })
    .await;
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    // Precondition: the reviewer is still open after its verdict.
    assert!(closed_outcome(&fx.task_events(&task), &reviewer).is_none());
    force_kill_image(&fx.exe);
    fx.wait_events(&task, "the reviewer's exit", |evs| {
        session_change(evs, &reviewer, "idle", "disconnected").is_some()
    })
    .await;
    // Both watchers (the reviewer's and the implementation session's) may now take the lock.
    watcher.notify_one();
    watcher.notify_one();
    let after = fx.task_events(&task).last().unwrap().seq;
    assert!(
        never(&fx, &task, |evs| evs
            .iter()
            .any(|e| is_task_change(e) && e.seq > after))
        .await
    );
    assert_eq!(fx.state(&task), TaskState::Review);
    fx.svc().cancel(&task).await.unwrap();
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_close_failure_allows_only_pause_or_cancel() {
    let skip = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let s = skip.clone();
    let hooks = TaskTestHooks {
        skip_shutdown: Some(Arc::new(move |_: ShutdownSite, _: &SessionId| {
            s.load(Ordering::SeqCst)
        })),
        ..TaskTestHooks::default()
    };
    let fx = Fx::with("rv-close-failed", opts(verdict_edit(MERGEABLE), hooks)).await;
    let task = to_review(&fx).await;
    fx.wait_events(&task, "the verdict", |evs| {
        !of_type(evs, "session.review_verdict_recorded").is_empty()
    })
    .await;
    // The round ended (registration removed under the lock): only the open session remains.
    assert_eq!(fx.svc().reviewer_status(&task).await.unwrap(), Some(true));
    let view = findings(&fx, &task).await;
    assert_eq!(
        view.reviewer,
        Some(ReviewerStatus {
            close_failed: true,
            denial_limit: false,
            closing: false
        })
    );
    assert!(!view.verdict.expect("the verdict is shown").current);
    all_review_commands_refused(&fx, &task, true).await;
    skip.store(false, Ordering::SeqCst);
    fx.svc().pause(&task).await.unwrap();
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    fx.wait_events(&task, "the reviewer closed", |evs| {
        closed_outcome(evs, &reviewer).is_some()
    })
    .await;
    assert_eq!(
        closed_outcome(&fx.task_events(&task), &reviewer).as_deref(),
        Some("abandoned")
    );
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// Every review command answers `ReviewerRunning { close_failed }` and writes nothing, whatever
/// else is wrong with its arguments.
async fn all_review_commands_refused(fx: &Fx, task: &TaskId, close_failed: bool) {
    // The reviewer itself may still write (its turn runs): count what no command may write.
    let written = || {
        let evs = fx.task_events(task);
        evs.iter()
            .filter(|e| is_task_change(e) || e.event_type.as_str() == "session.created")
            .count()
    };
    let before = written();
    let svc = fx.svc();
    let unknown = ["ac_1".to_owned()];
    for (name, refused) in [
        ("rerun", svc.review_rerun(task).await),
        ("proceed", svc.review_proceed_to_pr(task, &unknown).await),
        ("accept", svc.accept_without_pr(task, &unknown).await),
        ("send back", svc.review_send_back(task, "x").await),
    ] {
        assert!(
            matches!(refused, Err(TaskError::ReviewerRunning { close_failed: c }) if c == close_failed),
            "{name}: {refused:?}"
        );
    }
    assert_eq!(written(), before, "nothing written, nothing aborted");
}

async fn findings(fx: &Fx, task: &TaskId) -> FindingsView {
    fx.svc().review_findings(task).await.unwrap()
}

/// Waits until a round whose reviewer did not start has ended: its S03 is written before that.
async fn round_failure(fx: &Fx, task: &TaskId) -> ReviewFailure {
    let deadline = Instant::now() + LONG;
    loop {
        if let Some(failure) = findings(fx, task).await.failure {
            return failure;
        }
        assert!(Instant::now() < deadline, "the round never failed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review_commands_refused_while_reviewer_runs() {
    let fx = Fx::with(
        "rv-refused",
        opts(
            reviewer_edit(&["--scenario", "slow"]),
            TaskTestHooks::default(),
        ),
    )
    .await;
    let task = to_review(&fx).await;
    fx.wait_events(&task, "the reviewer's turn", |evs| {
        reviewers(&fx, &task)
            .first()
            .is_some_and(|r| session_change(evs, &r.id, "idle", "active").is_some())
    })
    .await;
    all_review_commands_refused(&fx, &task, false).await;
    let view = findings(&fx, &task).await;
    assert_eq!(
        view.reviewer,
        Some(ReviewerStatus {
            close_failed: false,
            denial_limit: false,
            closing: false
        })
    );
    assert_eq!(view.verdict, None);
    assert_eq!(fx.svc().reviewer_status(&task).await.unwrap(), Some(false));
    // Pause stays available and closes the reviewer.
    fx.svc().pause(&task).await.unwrap();
    assert_eq!(fx.state(&task), TaskState::Interrupted);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

// ---- denial events ------------------------------------------------------------------------------

fn denial_event() -> EventBody {
    EventBody::SessionDenialLimitReached(SessionDenialLimitReachedPayload {
        trip: DenialTrip::Consecutive,
        consecutive: 3,
        total: 3,
        limits: DenialLimits {
            consecutive: 3,
            total: 20,
        },
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn denial_event_skips_parsing() {
    let (before_lock, after_unlock) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let hooks = TaskTestHooks {
        review_turn_before_lock: Some(before_lock.clone()),
        review_turn_after_unlock: Some(after_unlock.clone()),
        ..TaskTestHooks::default()
    };
    let fx = Fx::with("rv-denial", opts(verdict_edit(MERGEABLE), hooks)).await;
    let task = to_review(&fx).await;
    fx.wait_events(&task, "the reviewer's turn end", |evs| {
        reviewers(&fx, &task)
            .first()
            .is_some_and(|r| session_change(evs, &r.id, "active", "idle").is_some())
    })
    .await;
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    // The block is valid, but the breaker tripped before step 2 looked.
    let project = fx.project.clone();
    common::append_to(
        &fx.store,
        &project,
        &task,
        Some(&reviewer),
        ActorKind::Orchestrator,
        vec![denial_event()],
    )
    .unwrap();
    before_lock.notify_one();
    seen(&after_unlock).await;
    let evs = fx.task_events(&task);
    let v = verdict_of(&fx, &task, &reviewer);
    assert_eq!(v.len(), 1, "exactly one verdict");
    assert_eq!(v[0].payload["verdict"], "unparseable");
    assert_eq!(v[0].payload["error"], "denial_limit");
    let summaries = of_session(&evs, &reviewer, "session.summary_recorded");
    assert_eq!(summaries.len(), 1);
    assert_eq!(
        summaries[0].payload["content"]["text"],
        "verdict unparseable: denial_limit"
    );
    assert_eq!(closed_outcome(&evs, &reviewer).as_deref(), Some("failed"));
    assert_eq!(fx.state(&task), TaskState::Review);
    assert_replays(&fx.store);
}

/// The breaker trips during the turn (the event is appended while the reviewer is `active`) and
/// the turn then ends: exactly one `denial_limit` verdict and one host summary. The turn here
/// ends by itself; `SessionRuntime::cancel()` of the real hook is P4-5b's (the runtime is not
/// reachable from a test).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn denial_limit_during_the_turn_records_unparseable_verdict() {
    let fx = Fx::new("rv-denial-turn").await;
    let task = to_review_with(&fx, "SAY: ok\nTICKS: 30 100").await;
    fx.wait_events(&task, "the reviewer's turn", |evs| {
        reviewers(&fx, &task).first().is_some_and(|r| {
            session_change(evs, &r.id, "idle", "active").is_some()
                && session_change(evs, &r.id, "active", "idle").is_none()
        })
    })
    .await;
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    let project = fx.project.clone();
    common::append_to(
        &fx.store,
        &project,
        &task,
        Some(&reviewer),
        ActorKind::Orchestrator,
        vec![denial_event()],
    )
    .unwrap();
    fx.wait_review_settled(&task).await;
    let evs = fx.task_events(&task);
    let v = verdict_of(&fx, &task, &reviewer);
    assert_eq!(v.len(), 1);
    assert_eq!(v[0].payload["error"], "denial_limit");
    assert_eq!(
        of_session(&evs, &reviewer, "session.summary_recorded").len(),
        1
    );
    assert_eq!(closed_outcome(&evs, &reviewer).as_deref(), Some("failed"));
    assert_replays(&fx.store);
}

// ---- the round's start: lock, abort, trust ------------------------------------------------------

/// L3 / L13: the launch runs without the task lock and a cancel aborts it; only S03 is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_during_reviewer_launch_is_not_blocked() {
    let long: EditLaunchFn = Arc::new(|cfg: &mut SessionConfig| {
        if cfg.role == SessionRole::Review {
            cfg.command.args = vec!["--scenario".into(), "hang-init".into()];
            cfg.timeouts.initialize = Duration::from_secs(600);
        }
    });
    let fx = Fx::with("rv-launch-cancel", opts(long, TaskTestHooks::default())).await;
    let task = to_review(&fx).await;
    // Precondition: the reviewer exists and is still `starting`.
    fx.wait_events(&task, "the reviewer's session", |_| {
        reviewers(&fx, &task)
            .first()
            .is_some_and(|r| r.state == SessionState::Starting)
    })
    .await;
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    tokio::time::timeout(Duration::from_secs(5), fx.svc().cancel(&task))
        .await
        .expect("cancel was blocked by the launch")
        .unwrap();
    fx.wait_events(&task, "S03", |evs| {
        session_change(evs, &reviewer, "starting", "failed").is_some()
    })
    .await;
    let evs = fx.task_events(&task);
    let s03 = session_change(&evs, &reviewer, "starting", "failed").unwrap();
    assert_eq!(s03.payload["outcome"], "cancelled");
    let t32 = task_change_to(&evs, "cancelled").unwrap();
    assert_eq!(t32.payload["from"], "review");
    assert!(of_session(&evs, &reviewer, "session.review_verdict_recorded").is_empty());
    assert!(
        !evs.iter()
            .any(|e| is_task_change(e) && e.payload["to"] == "failed"),
        "no T31"
    );
    assert_eq!(fx.svc().reviewer_status(&task).await.unwrap(), None);
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// L4: a command that takes the task lock while T23's lock holder is about to register the round
/// waits and then sees the reviewer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn accept_right_after_t23_is_refused_while_reviewer_starts() {
    let (reached, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (r, l) = (reached.clone(), release.clone());
    let hold: TestHookFn = Arc::new(move || {
        let (r, l) = (r.clone(), l.clone());
        Box::pin(async move {
            r.notify_one();
            l.notified().await;
        })
    });
    let hooks = TaskTestHooks {
        review_before_register: Some(hold),
        ..TaskTestHooks::default()
    };
    let fx = Fx::with("rv-t23-window", opts(verdict_edit(MERGEABLE), hooks)).await;
    let task = to_review(&fx).await;
    seen(&reached).await;
    // Precondition: T23 is written and its lock holder has not registered the round yet.
    assert_eq!(fx.state(&task), TaskState::Review);
    let svc = fx.svc().clone();
    let id = task.clone();
    let mut accept = tokio::spawn(async move { svc.accept_without_pr(&id, &[]).await });
    assert!(
        tokio::time::timeout(Duration::from_secs(1), &mut accept)
            .await
            .is_err(),
        "accept took the lock that the T23 writer still holds"
    );
    release.notify_one();
    let refused = accept.await.unwrap();
    assert!(
        matches!(
            refused,
            Err(TaskError::ReviewerRunning {
                close_failed: false
            })
        ),
        "{refused:?}"
    );
    assert!(task_change_to(&fx.task_events(&task), "completed").is_none());
    fx.wait_review_settled(&task).await;
    assert_replays(&fx.store);
}

/// L16: the workspace changed between T23 and the reviewer's launch (a config file appeared):
/// the trust gate refuses, the task is paused with T30 and no reviewer is launched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn untrusted_reviewer_launch_pauses_with_t30() {
    let (reached, release, hook) = gate_nth(2);
    let hooks = TaskTestHooks {
        before_trust_check: Some(hook),
        ..TaskTestHooks::default()
    };
    let fx = Fx::with("rv-untrusted", opts(verdict_edit(MERGEABLE), hooks)).await;
    let task = to_review(&fx).await;
    seen(&reached).await;
    std::fs::write(fx.worktree_of(&task).join(".mcp.json"), "{}\n").unwrap();
    release.notify_one();
    fx.wait_events(&task, "T30", |evs| !interruptions(evs).is_empty())
        .await;
    let evs = fx.task_events(&task);
    let t30 = interruptions(&evs);
    assert_eq!(
        t30[0].payload["interruption"]["reason"],
        "workspace_trust_required"
    );
    assert_eq!(t30[0].payload["from"], "review");
    assert_eq!(t30[0].actor.kind, ActorKind::Orchestrator);
    assert!(reviewers(&fx, &task).is_empty(), "no reviewer was created");
    assert!(fx
        .launched
        .lock()
        .unwrap()
        .iter()
        .all(|l| l.role != SessionRole::Review));
    assert_eq!(fx.svc().reviewer_status(&task).await.unwrap(), None);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// An argument no adapter entry may have (P3-12), so `dispatch_allowed` refuses the adapter.
const FORBIDDEN_ARG: &str = "--dangerously-skip-permissions";

fn break_rules(adapter: &std::sync::Mutex<agentdock_acp::AdapterConfig>) {
    adapter.lock().unwrap().args.push(FORBIDDEN_ARG.into());
}

/// A refused dispatch of the reviewer: T30 (`auth_required`, the refusal as `detail`), no brief
/// sent, no verdict, and nothing of the round left.
async fn paused_by_refusal(fx: &Fx, task: &TaskId) {
    fx.wait_task(task, TaskState::Interrupted).await;
    verdicts(fx, task, 0).await;
    let evs = fx.task_events(task);
    let t30 = interruptions(&evs);
    assert_eq!(t30.len(), 1);
    assert_eq!(t30[0].payload["from"], "review");
    assert_eq!(t30[0].actor.kind, ActorKind::Orchestrator);
    let interruption = &t30[0].payload["interruption"];
    assert_eq!(interruption["reason"], "auth_required");
    assert_eq!(interruption["phase"], "review");
    assert_eq!(interruption["detail"], "adapter_not_allowed");
    for r in reviewers(fx, task) {
        assert_eq!(r.state, SessionState::Closed);
        assert!(of_session(&evs, &r.id, "session.prompt_submitted").is_empty());
    }
    assert_eq!(findings(fx, task).await.failure, None);
}

/// P3-12 `dispatch_allowed` before the reviewer is prepared: no reviewer is launched, and once
/// the entry is fixed the resumed task gets its review.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_adapter_pauses_the_review_before_the_reviewer_starts() {
    let (reached, release, hook) = gate_nth(2);
    let hooks = TaskTestHooks {
        before_trust_check: Some(hook),
        ..TaskTestHooks::default()
    };
    let fx = Fx::with("rv-rules", opts(verdict_edit(MERGEABLE), hooks)).await;
    let task = to_review(&fx).await;
    seen(&reached).await;
    let good = fx.adapter.lock().unwrap().clone();
    break_rules(&fx.adapter);
    release.notify_one();
    paused_by_refusal(&fx, &task).await;
    assert!(reviewers(&fx, &task).is_empty(), "no reviewer was created");
    assert_eq!(fx.launched.lock().unwrap().len(), 1, "no reviewer launch");
    let refused = fx.svc().resume(&task).await;
    assert!(
        matches!(refused, Err(TaskError::AdapterNotAllowed)),
        "{refused:?}"
    );

    *fx.adapter.lock().unwrap() = good;
    fx.svc().resume(&task).await.unwrap();
    fx.wait_review_settled(&task).await;
    verdicts(&fx, &task, 1).await;
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// The entry changes after the preparation asked: the launch's own check refuses, nothing starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_reviewer_launch_pauses_the_review() {
    type Entry = Arc<std::sync::Mutex<agentdock_acp::AdapterConfig>>;
    let slot: Arc<std::sync::OnceLock<Entry>> = Arc::default();
    let adapter = slot.clone();
    let edit: EditLaunchFn = Arc::new(move |cfg: &mut SessionConfig| {
        if cfg.role == SessionRole::Review {
            break_rules(adapter.get().unwrap());
        }
    });
    let fx = Fx::with("rv-rules-launch", opts(edit, TaskTestHooks::default())).await;
    assert!(slot.set(fx.adapter.clone()).is_ok());
    let task = to_review(&fx).await;
    paused_by_refusal(&fx, &task).await;
    assert!(reviewers(&fx, &task).is_empty(), "no reviewer was created");
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// The entry changes once the reviewer runs: its brief is refused and the reviewer is closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_review_brief_pauses_the_review_and_closes_the_reviewer() {
    let (reached, release, hook) = gate_nth(2);
    let hooks = TaskTestHooks {
        after_launch_ok: Some(hook),
        ..TaskTestHooks::default()
    };
    let fx = Fx::with("rv-rules-brief", opts(verdict_edit(MERGEABLE), hooks)).await;
    let task = to_review(&fx).await;
    seen(&reached).await;
    break_rules(&fx.adapter);
    release.notify_one();
    paused_by_refusal(&fx, &task).await;
    let reviewer = reviewers(&fx, &task).pop().expect("the reviewer started");
    assert_eq!(
        closed_outcome(&fx.task_events(&task), &reviewer.id).as_deref(),
        Some("abandoned")
    );
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// L16 / L6: a trust refusal of a reviewer round that a pause and resume replaced writes
/// nothing: no T30, no second reviewer, and the newer round's registration is not touched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_reviewer_trust_refusal_writes_nothing() {
    let (reached, release, hook) = gate_nth(2);
    let launches = Arc::new(AtomicUsize::new(0));
    let l = launches.clone();
    let hooks = TaskTestHooks {
        before_trust_check: Some(hook),
        on_launch: Some(Arc::new(move |cfg: &SessionConfig| {
            if cfg.role == SessionRole::Review {
                l.fetch_add(1, Ordering::SeqCst);
            }
        })),
        ..TaskTestHooks::default()
    };
    let fx = Fx::with(
        "rv-stale-trust",
        opts(reviewer_edit(&["--scenario", "slow"]), hooks),
    )
    .await;
    let task = to_review(&fx).await;
    seen(&reached).await;
    // The first round is held before its trust check; a pause and a resume start a second one.
    fx.svc().pause(&task).await.unwrap();
    fx.svc().resume(&task).await.unwrap();
    // The second round's reviewer is mid-turn (slow): its registration is what the stale round
    // must not remove.
    fx.wait_events(&task, "the second reviewer's turn", |evs| {
        reviewers(&fx, &task)
            .last()
            .is_some_and(|r| session_change(evs, &r.id, "idle", "active").is_some())
    })
    .await;
    assert_eq!(
        launches.load(Ordering::SeqCst),
        1,
        "the second round launched its reviewer"
    );
    assert_eq!(fx.svc().reviewer_status(&task).await.unwrap(), Some(false));
    let t30s = interruptions(&fx.task_events(&task)).len();
    // The first round now meets a trust refusal.
    std::fs::write(fx.worktree_of(&task).join(".mcp.json"), "{}\n").unwrap();
    let before = all_events(&fx.store).len();
    let before_seq = fx.task_events(&task).last().unwrap().seq;
    release.notify_one();
    assert!(
        never(&fx, &task, |evs| evs
            .last()
            .is_some_and(|e| e.seq > before_seq))
        .await
    );
    assert_eq!(
        launches.load(Ordering::SeqCst),
        1,
        "the stale round launched a reviewer"
    );
    assert_eq!(
        all_events(&fx.store).len(),
        before,
        "the stale refusal wrote nothing"
    );
    assert_eq!(interruptions(&fx.task_events(&task)).len(), t30s);
    assert_eq!(fx.state(&task), TaskState::Review);
    assert_eq!(
        fx.svc().reviewer_status(&task).await.unwrap(),
        Some(false),
        "the newer round's registration is still there"
    );
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_launch_failure_leaves_review_with_exit() {
    let fx = Fx::with(
        "rv-launch-fail",
        opts(
            reviewer_edit(&["--scenario", "exit-early"]),
            TaskTestHooks::default(),
        ),
    )
    .await;
    let task = to_review(&fx).await;
    fx.wait_events(&task, "S03", |_| {
        reviewers(&fx, &task)
            .first()
            .is_some_and(|r| r.state == SessionState::Failed)
    })
    .await;
    round_failure(&fx, &task).await;
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    let evs = fx.task_events(&task);
    let s03 = session_change(&evs, &reviewer, "starting", "failed").unwrap();
    assert_eq!(s03.payload["trigger"], "launch_failed");
    assert!(of_session(&evs, &reviewer, "session.review_verdict_recorded").is_empty());
    assert!(interruptions(&evs).is_empty(), "no T30");
    assert_eq!(fx.state(&task), TaskState::Review);
    assert_eq!(fx.svc().reviewer_status(&task).await.unwrap(), None);
    let view = findings(&fx, &task).await;
    let failure = view.failure.expect("the user sees why");
    assert_eq!(failure.code, ReviewFailureCode::LaunchFailed);
    assert!(failure.detail.is_some_and(|d| !d.trim().is_empty()));
    assert_eq!((view.verdict, view.reviewer), (None, None));
    // No verdict: only the user's other exits work.
    let refused = fx.svc().review_proceed_to_pr(&task, &[]).await;
    assert!(
        matches!(refused, Err(TaskError::NoMergeableVerdict)),
        "{refused:?}"
    );
    fx.svc().accept_without_pr(&task, &[]).await.unwrap();
    assert_eq!(fx.state(&task), TaskState::Completed);
    assert_eq!(findings(&fx, &task).await.failure, None);
    assert_replays(&fx.store);
}

/// ACP `auth_required` at the launch: the user reads which agent to sign in to, and after that
/// "Rerun review" starts a reviewer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_launch_auth_error_names_the_agent_to_sign_in_to() {
    let edit = reviewer_edits(&[
        &["--scenario", "auth-required"],
        &["--scenario", "scripted", "--arg", MERGEABLE],
    ]);
    let fx = Fx::with("rv-launch-auth", opts(edit, TaskTestHooks::default())).await;
    let task = to_review(&fx).await;
    let failure = round_failure(&fx, &task).await;
    assert!(interruptions(&fx.task_events(&task)).is_empty(), "no T30");
    assert_eq!(failure.code, ReviewFailureCode::AuthRequired);
    assert_eq!(failure.agent.as_deref(), Some("Mock agent"));
    let detail = failure.detail.unwrap();
    assert!(detail.contains("Authentication required"), "{detail}");
    assert!(!detail.contains("ghp_0"), "{detail}");

    fx.svc().review_rerun(&task).await.unwrap();
    verdicts(&fx, &task, 1).await;
    assert_eq!(findings(&fx, &task).await.failure, None);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

// ---- an Antigravity reviewer (P3-12) -------------------------------------------------------------

/// A task in `review` whose adapter is the built-in Antigravity entry; its agents run `agy-like`,
/// the reviewer with `--arg <reviewer>`. Also the methods the reviewer receives (a file).
async fn antigravity_review(tag: &str, reviewer: &str) -> (Fx, TaskId, std::path::PathBuf) {
    let records = TempDir::new(tag);
    let record = records.path().join("reviewer.ndjson");
    let (arg, file) = (reviewer.to_owned(), record.to_string_lossy().into_owned());
    let edit: EditLaunchFn = Arc::new(move |cfg: &mut SessionConfig| {
        let args = match cfg.role {
            SessionRole::Review => vec!["--arg", &arg, "--record", &file],
            _ => vec!["--arg", "1.5.30"],
        };
        cfg.command.args = ["--scenario", "agy-like"]
            .into_iter()
            .chain(args)
            .map(str::to_owned)
            .collect();
        // Keeps the record's directory for as long as the service lives.
        let _ = &records;
    });
    let fx = Fx::with(tag, opts(edit, TaskTestHooks::default())).await;
    {
        let mut adapter = fx.adapter.lock().unwrap();
        adapter.id = "antigravity".into();
        adapter.label = "Antigravity".into();
        adapter.args = vec!["acp".into()];
        adapter.permission_mode = Some("default".into());
        adapter.terms_ack_version = Some(1);
    }
    let task = to_review(&fx).await;
    (fx, task, record)
}

/// The methods in a `--record` file, `session/set_mode` with its mode.
fn methods(record: &std::path::Path) -> Vec<String> {
    let text = std::fs::read_to_string(record).unwrap_or_default();
    text.lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .map(|m| match m["params"]["modeId"].as_str() {
            Some(mode) => format!("{} {mode}", m["method"].as_str().unwrap()),
            None => m["method"].as_str().unwrap().to_owned(),
        })
        .collect()
}

const SET_DEFAULT: &str = "session/set_mode default";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn antigravity_reviewer_is_in_default_mode_before_its_brief() {
    let arg = format!("1.5.30;verdict={MERGEABLE}");
    let (fx, task, record) = antigravity_review("rv-agy", &arg).await;
    fx.wait_review_settled(&task).await;
    verdicts(&fx, &task, 1).await;
    assert_eq!(
        methods(&record)[..4],
        ["initialize", "session/new", SET_DEFAULT, "session/prompt"]
    );
    let reviewer = reviewers(&fx, &task).remove(0);
    assert_eq!(reviewer.adapter_id.as_str(), "antigravity");
    let view = findings(&fx, &task).await;
    assert_eq!(view.verdict.unwrap().verdict, ReviewVerdict::Mergeable);
    assert_eq!(view.failure, None);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_old_antigravity_reviewer_is_refused_before_session_new() {
    let (fx, task, record) = antigravity_review("rv-agy-old", "1.5.29").await;
    let failure = round_failure(&fx, &task).await;
    assert_eq!(methods(&record), ["initialize"]);
    assert_eq!(failure.code, ReviewFailureCode::LaunchFailed);
    assert_eq!(failure.agent, None);
    let detail = failure.detail.unwrap();
    assert!(
        detail.contains("1.5.29") && detail.contains("1.5.30"),
        "{detail}"
    );
    assert_eq!(fx.state(&task), TaskState::Review);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// Three resets are allowed; the fourth switch ends the reviewer and interrupts the review.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_antigravity_reviewer_that_keeps_leaving_default_mode_is_closed() {
    let arg = format!("1.5.30;start=default;drift=4;verdict={MERGEABLE}");
    let (fx, task, record) = antigravity_review("rv-agy-drift", &arg).await;
    fx.wait_task(&task, TaskState::Interrupted).await;
    let evs = fx.task_events(&task);
    let interruption = &interruptions(&evs)[0].payload["interruption"];
    assert_eq!(interruption["reason"], "session_unavailable");
    assert_eq!(interruption["phase"], "review");
    let reviewer = reviewers(&fx, &task).remove(0);
    assert_eq!(reviewer.state, SessionState::Failed);
    let failed = session_change(&evs, &reviewer.id, "active", "failed").unwrap();
    assert_eq!(failed.payload["error"]["code"], "agent_mode_reset_failed");
    assert!(of_type(&evs, "session.review_verdict_recorded").is_empty());
    let calls = methods(&record);
    let resets = calls.iter().filter(|c| *c == SET_DEFAULT).count();
    assert_eq!(resets, 1 + 3, "{calls:?}");
    // Cancel closes only the implementation session: `no_process_left` also proves the reviewer's end.
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

// ---- the mode of every other reviewer ------------------------------------------------------------

/// A task in `review` whose reviewer offers `modes` (the mock's `--modes`) and would answer with a
/// mergeable verdict. Also the methods the reviewer receives (a file).
async fn moded_review(tag: &str, modes: &str) -> (Fx, TaskId, std::path::PathBuf) {
    let records = TempDir::new(tag);
    let record = records.path().join("reviewer.ndjson");
    let file = record.to_string_lossy().into_owned();
    let args = ["--scenario", "scripted", "--arg", MERGEABLE];
    let moded = reviewer_edit(&[&args[..], &["--record", &file, "--modes", modes]].concat());
    let edit: EditLaunchFn = Arc::new(move |cfg: &mut SessionConfig| {
        moded(cfg);
        // Keeps the record's directory for as long as the service lives.
        let _ = &records;
    });
    let fx = Fx::with(tag, opts(edit, TaskTestHooks::default())).await;
    let task = to_review(&fx).await;
    (fx, task, record)
}

/// The mode ids of claude-agent-acp and codex-acp, which both start in a mode that does not ask.
/// codex-acp reports every change of its mode with `config_option_update` only.
const CLAUDE_MODES: &str = "auto,default,acceptEdits,plan,bypassPermissions";
const CODEX_MODES: &str = "agent,read-only,workspace-write,agent-full-access;report=option";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_is_in_an_asking_mode_before_its_brief() {
    for (modes, mode) in [(CLAUDE_MODES, "default"), (CODEX_MODES, "read-only")] {
        let (fx, task, record) = moded_review("rv-mode-set", modes).await;
        fx.wait_review_settled(&task).await;
        verdicts(&fx, &task, 1).await;
        let set = format!("session/set_mode {mode}");
        assert_eq!(
            methods(&record)[..4],
            ["initialize", "session/new", &set, "session/prompt"]
        );
        let sets = methods(&record).iter().filter(|m| **m == set).count();
        assert_eq!(
            sets, 1,
            "the agent's own report of {mode} asks for no reset"
        );
        let reviewer = reviewers(&fx, &task).remove(0);
        let config = fx.store.session_config(&reviewer.id).unwrap().unwrap();
        assert!(!config.mode_drifted());
        let snapshot = config.snapshot.unwrap();
        assert_eq!(snapshot.requested_permission_mode.as_deref(), Some(mode));
        assert_eq!(snapshot.permission_mode.value.as_deref(), Some(mode));
        fx.svc().cancel(&task).await.unwrap();
        fx.no_process_left().await;
        assert_replays(&fx.store);
    }
}

/// Without an asking mode the policy would not see the reviewer's writes: the round ends with the
/// reason, and completing without a pull request stays possible.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_without_an_asking_mode_gets_no_brief() {
    for modes in ["", "ask,code"] {
        let (fx, task, record) = moded_review("rv-mode-none", modes).await;
        let failure = round_failure(&fx, &task).await;
        assert_eq!(failure.code, ReviewFailureCode::LaunchFailed);
        let detail = failure.detail.unwrap();
        assert!(
            detail.contains("read-only") && detail.contains("default"),
            "{detail}"
        );
        assert_eq!(methods(&record), ["initialize", "session/new"]);
        verdicts(&fx, &task, 0).await;
        assert_eq!(fx.state(&task), TaskState::Review);
        fx.svc().accept_without_pr(&task, &[]).await.unwrap();
        assert_eq!(fx.state(&task), TaskState::Completed);
        fx.no_process_left().await;
        assert_replays(&fx.store);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_whose_mode_is_refused_gets_no_brief() {
    for (set, code) in [
        ("refuse", ReviewFailureCode::LaunchFailed),
        ("auth", ReviewFailureCode::AuthRequired),
    ] {
        let modes = format!("{CLAUDE_MODES};set={set}");
        let (fx, task, record) = moded_review("rv-mode-refused", &modes).await;
        let failure = round_failure(&fx, &task).await;
        assert_eq!(failure.code, code);
        let detail = failure.detail.unwrap();
        assert!(!detail.contains("ghp_0"), "{detail}");
        assert_eq!(
            methods(&record),
            ["initialize", "session/new", SET_DEFAULT],
            "{set}"
        );
        verdicts(&fx, &task, 0).await;
        assert_eq!(fx.state(&task), TaskState::Review);
        fx.svc().cancel(&task).await.unwrap();
        fx.no_process_left().await;
        assert_replays(&fx.store);
    }
}

/// As for Antigravity: three resets, to the mode this reviewer was given, then it is closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reviewer_that_keeps_leaving_its_mode_is_closed() {
    for (modes, mode) in [
        (format!("{CLAUDE_MODES};drift=4"), "default"),
        (format!("{CODEX_MODES};drift=4"), "read-only"),
    ] {
        let (fx, task, record) = moded_review("rv-mode-drift", &modes).await;
        fx.wait_task(&task, TaskState::Interrupted).await;
        let evs = fx.task_events(&task);
        let interruption = &interruptions(&evs)[0].payload["interruption"];
        assert_eq!(interruption["reason"], "session_unavailable");
        assert_eq!(interruption["phase"], "review");
        let reviewer = reviewers(&fx, &task).remove(0);
        assert_eq!(reviewer.state, SessionState::Failed);
        let failed = session_change(&evs, &reviewer.id, "active", "failed").unwrap();
        let error = &failed.payload["error"];
        assert_eq!(error["code"], "agent_mode_reset_failed");
        assert!(
            error["message"].as_str().unwrap().ends_with(mode),
            "{error}"
        );
        assert!(of_type(&evs, "session.review_verdict_recorded").is_empty());
        let mut calls = methods(&record);
        calls.retain(|c| c.starts_with("session/set_mode"));
        assert_eq!(calls, vec![format!("session/set_mode {mode}"); 1 + 3]);
        fx.svc().cancel(&task).await.unwrap();
        fx.no_process_left().await;
        assert_replays(&fx.store);
    }
}

/// H9 and T06: a task that resumes into `review` gets a fresh reviewer, a child of the new
/// implementation session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_into_review_starts_fresh_reviewer() {
    let fx = Fx::with(
        "rv-resume",
        opts(verdict_edit(MERGEABLE), TaskTestHooks::default()),
    )
    .await;
    let task = to_review(&fx).await;
    fx.wait_review_settled(&task).await;
    fx.svc().pause(&task).await.unwrap();
    assert_eq!(fx.state(&task), TaskState::Interrupted);
    fx.svc().resume(&task).await.unwrap();
    fx.wait_events(&task, "the second reviewer's verdict", |evs| {
        of_type(evs, "session.review_verdict_recorded").len() == 2
    })
    .await;
    fx.wait_review_settled(&task).await;
    let rows = fx.sessions(&task);
    let roles: Vec<SessionRole> = rows.iter().map(|s| s.role).collect();
    assert_eq!(
        roles,
        [
            SessionRole::Primary,
            SessionRole::Review,
            SessionRole::Repair,
            SessionRole::Review
        ]
    );
    assert_eq!(rows[3].parent_session_id.as_ref(), Some(&rows[2].id));
    let evs = fx.task_events(&task);
    let t06 = evs
        .iter()
        .find(|e| is_task_change(e) && e.payload["trigger"] == "resume_phase_restored")
        .expect("T06");
    assert_eq!(t06.payload["to"], "review");
    let created = of_session(&evs, &rows[3].id, "session.created")[0];
    assert!(t06.seq < created.seq, "the reviewer starts after T06");
    for r in [&rows[1], &rows[3]] {
        assert_eq!(
            verdict_of(&fx, &task, &r.id).len(),
            1,
            "one verdict per reviewer"
        );
    }
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

// ---- review of PR 2 (r1): permission mode, failed turns, unreadable list, secrets ---------------

fn fault_at(at: ReviewFault) -> TaskTestHooks {
    TaskTestHooks {
        review_fault: Some(Arc::new(move |f| f == at)),
        ..TaskTestHooks::default()
    }
}

/// The reviewer never takes the adapter's permission mode (`acceptEdits` would let it write
/// without a request reaching `decide_reviewer`); `client_fs` and the fs-guard paths are the
/// coding session's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_does_not_take_the_adapters_permission_mode() {
    // The mock has no fs: the launch itself runs without the copied value, while `Launched`
    // records it as the config had it before this edit.
    let reviewer_args = verdict_edit(MERGEABLE);
    let edit: EditLaunchFn = Arc::new(move |cfg: &mut SessionConfig| {
        cfg.client_fs = false;
        reviewer_args(cfg);
        let modes = ["--modes", CLAUDE_MODES].map(str::to_owned);
        cfg.command.args.extend(modes);
    });
    let mut o = opts(edit, TaskTestHooks::default());
    o.permission_mode = Some("acceptEdits".to_owned());
    o.client_fs = true;
    let fx = Fx::with("rv-mode", o).await;
    let task = to_review(&fx).await;
    fx.wait_review_settled(&task).await;
    let launched = fx.launched.lock().unwrap().clone();
    let coding = launched
        .iter()
        .find(|l| l.role != SessionRole::Review)
        .unwrap();
    let review = launched
        .iter()
        .find(|l| l.role == SessionRole::Review)
        .unwrap();
    assert_eq!(
        coding.permission_mode.as_deref(),
        Some("acceptEdits"),
        "the adapter's mode reached the coding session"
    );
    assert_eq!(review.permission_mode, None);
    let requested = |session: &SessionId| {
        let config = fx.store.session_config(session).unwrap().unwrap();
        config.snapshot.unwrap().requested_permission_mode
    };
    assert_eq!(requested(&coding.session).as_deref(), Some("acceptEdits"));
    assert_eq!(requested(&review.session).as_deref(), Some("default"));
    assert!(coding.client_fs && review.client_fs);
    assert!(!coding.agent_config_paths.is_empty());
    assert_eq!(review.agent_config_paths, coding.agent_config_paths);
    assert_replays(&fx.store);
}

async fn failed_turn_closes_reviewer(at: ReviewFault) {
    let tag = format!("rv-fault-{at:?}");
    let fx = Fx::with(&tag, opts(verdict_edit(MERGEABLE), fault_at(at))).await;
    let task = to_review(&fx).await;
    // `wait_review_settled` needs the reviewer closed: a reviewer left open fails it.
    fx.wait_review_settled(&task).await;
    let evs = fx.task_events(&task);
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    assert_eq!(closed_outcome(&evs, &reviewer).as_deref(), Some("failed"));
    assert!(of_session(&evs, &reviewer, "session.review_verdict_recorded").is_empty());
    assert_eq!(fx.state(&task), TaskState::Review);
    let failure = findings(&fx, &task).await.failure.expect("a reason");
    assert_eq!(failure.code, ReviewFailureCode::NotRecorded);
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn facts_failure_closes_the_reviewer() {
    failed_turn_closes_reviewer(ReviewFault::Facts).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn verdict_write_failure_closes_the_reviewer() {
    failed_turn_closes_reviewer(ReviewFault::RecordVerdict).await;
}

/// `launch` returned `Ok`, then the task could not be re-read: nothing of the round stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn row_read_failure_after_launch_leaves_no_reviewer() {
    let fx = Fx::with(
        "rv-row-fault",
        opts(
            verdict_edit(MERGEABLE),
            fault_at(ReviewFault::RowAfterLaunch),
        ),
    )
    .await;
    let task = to_review(&fx).await;
    fx.wait_review_settled(&task).await;
    let evs = fx.task_events(&task);
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    assert_eq!(closed_outcome(&evs, &reviewer).as_deref(), Some("failed"));
    assert!(of_session(&evs, &reviewer, "session.prompt_submitted").is_empty());
    assert_eq!(fx.svc().reviewer_status(&task).await.unwrap(), None);
    // The launch entry is gone too: a later pause finds nothing to abort and the task is usable.
    fx.svc().accept_without_pr(&task, &[]).await.unwrap();
    assert_replays(&fx.store);
}

/// A changed-file list that cannot be read is not an empty one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unreadable_change_list_is_not_reported_as_empty() {
    let fx = Fx::with(
        "rv-no-diff",
        opts(verdict_edit(MERGEABLE), fault_at(ReviewFault::ChangeSet)),
    )
    .await;
    let task = to_review(&fx).await;
    fx.wait_review_settled(&task).await;
    let evs = fx.task_events(&task);
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    let brief = prompt_text(of_session(&evs, &reviewer, "session.prompt_submitted")[0]);
    assert!(
        brief.contains("could not be read; inspect the worktree"),
        "{brief}"
    );
    assert!(!brief.contains("(none listed)"), "{brief}");
    assert_replays(&fx.store);
}

/// What reaches the reviewer as its brief is redacted with the app's redactor, as a repair prompt
/// is. Read from what the agent received: the runtime redacts what it stores, not what it sends,
/// so the stored prompt alone would hide a brief sent with the value.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_known_secret_in_a_check_name_is_not_in_the_brief() {
    let secret = "known-app-secret-0123456789";
    let dir = TempDir::new("rv-brief-record");
    let record = dir.path().join("received.jsonl");
    let edit = reviewer_edit(&[
        "--scenario",
        "scripted",
        "--arg",
        MERGEABLE,
        "--record",
        record.to_str().unwrap(),
    ]);
    let fx = Fx::with(
        "rv-brief-secret",
        Opts {
            secrets: vec![secret.to_owned()],
            ..opts(edit, TaskTestHooks::default())
        },
    )
    .await;
    fx.write_checks(&[check_def(&format!("unit {secret}"), &["exit", "0"])]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    fx.svc().implementation_done(&task, None).await.unwrap();
    fx.wait_review_settled(&task).await;
    assert!(
        fx.store.checks_of(&task).unwrap()[0].name.contains(secret),
        "precondition: the stored name still holds the value"
    );
    let evs = fx.task_events(&task);
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    let stored = prompt_text(of_session(&evs, &reviewer, "session.prompt_submitted")[0]);
    let received = std::fs::read_to_string(&record).unwrap();
    let sent: Vec<String> = received
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
        .filter(|m| m["method"] == "session/prompt")
        .map(|m| {
            m["params"]["prompt"][0]["text"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(sent.len(), 1, "{received}");
    assert!(!received.contains(secret), "{received}");
    for brief in [&sent[0], &stored] {
        assert!(!brief.contains(secret), "{brief}");
        assert!(brief.contains("unit [REDACTED"), "{brief}");
    }
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// T22 and the review round together: the repair prompt of a round the user already fixed is
/// still on its way when the reviewer runs. It reaches nobody and does not abort the reviewer;
/// the reviewer is briefed with the latest run of each check; and a resume into `review` starts a
/// new reviewer without handing the old failure to the coding session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stale_repair_send_does_not_disturb_the_review_round() {
    let (send_held, release_send, before_ensure) = gate_nth(1);
    let send_ended = Arc::new(Notify::new());
    let ended = Arc::clone(&send_ended);
    let turn = Arc::new(Notify::new());
    let hooks = TaskTestHooks {
        before_ensure: Some(before_ensure),
        ensure_ended: Some(Arc::new(move || {
            ended.notify_one();
            Box::pin(async {})
        })),
        review_turn_before_lock: Some(Arc::clone(&turn)),
        ..TaskTestHooks::default()
    };
    let fx = Fx::with("rv-after-repair", opts(verdict_edit(MERGEABLE), hooks)).await;
    fx.write_checks(&[check_def("unit", &["exit", "1"])]);
    let (task, coding) = fx.running_idle("SAY: ok").await;
    fx.svc().implementation_done(&task, None).await.unwrap();
    seen(&send_held).await;
    assert_eq!(fx.state(&task), TaskState::Running, "T22 is written");

    fx.write_checks(&[check_def("unit", &["exit", "0"])]);
    fx.svc().implementation_done(&task, None).await.unwrap();
    fx.wait_events(&task, "the reviewer's brief", |evs| prompts(evs).len() == 2)
        .await;
    release_send.notify_one();
    seen(&send_ended).await;
    assert_eq!(
        fx.svc().reviewer_status(&task).await.unwrap(),
        Some(false),
        "the review round is still registered"
    );
    turn.notify_one();
    fx.wait_review_settled(&task).await;

    let evs = fx.task_events(&task);
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    assert_eq!(verdict_of(&fx, &task, &reviewer).len(), 1);
    assert_eq!(
        of_session(&evs, &coding, "session.prompt_submitted").len(),
        1,
        "the repair prompt was not sent"
    );
    let brief = prompt_text(of_session(&evs, &reviewer, "session.prompt_submitted")[0]);
    assert!(brief.contains("unit: Passed"), "{brief}");
    assert!(!brief.contains("unit: Failed"), "{brief}");

    turn.notify_one();
    fx.svc().pause(&task).await.unwrap();
    fx.svc().resume(&task).await.unwrap();
    fx.wait_events(&task, "the second reviewer's verdict", |evs| {
        of_type(evs, "session.review_verdict_recorded").len() == 2
    })
    .await;
    fx.wait_review_settled(&task).await;
    let evs = fx.task_events(&task);
    let all = prompts(&evs);
    assert_eq!(all.len(), 3, "the first prompt and one brief per reviewer");
    assert!(all.iter().all(|p| !prompt_text(p).contains("Check: unit")));
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// The adapter's own secret reaches the verdict through a JSON escape (the delta's text never
/// holds it), so only the redactor of the verdict transaction can mask it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn adapter_secret_in_a_verdict_is_masked() {
    const VAR: &str = "AGENTDOCK_P83B2_TEST_AUTH";
    // No 4-character piece may look like part of an id or a SHA: lowercase letters after `g` only.
    const SECRET: &str = "zqxkmw-vjqzyw-kxqjzt";
    std::env::set_var(VAR, SECRET);
    let escaped: String = SECRET
        .chars()
        .map(|c| format!("\\u{:04x}", c as u32))
        .collect();
    let json = format!(
        r#"{{"verdict":"blocking","blocking":[{{"title":"key {escaped}","category":"bug","detail":"d {escaped}"}}],"suggestions":[]}}"#
    );
    let mut o = opts(verdict_edit(&json), TaskTestHooks::default());
    o.auth_env_names = vec![VAR.to_owned()];
    let fx = Fx::with("rv-secret", o).await;
    let task = to_review(&fx).await;
    fx.wait_events(&task, "T27", |evs| !t27s(evs).is_empty())
        .await;
    let evs = fx.task_events(&task);
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    let verdict = verdict_of(&fx, &task, &reviewer);
    assert_eq!(verdict[0].payload["verdict"], "blocking", "the JSON parsed");
    let summaries = of_session(&evs, &reviewer, "session.summary_recorded");
    assert_eq!(summaries.len(), 1);
    assert!(
        !summaries[0].redaction.applied_rules.is_empty(),
        "a rule fired"
    );
    let chars: Vec<char> = SECRET.chars().collect();
    let all = serde_json::to_string(
        &of_session(&evs, &reviewer, "session.summary_recorded")
            .into_iter()
            .chain(of_session(
                &evs,
                &reviewer,
                "session.review_verdict_recorded",
            ))
            .collect::<Vec<_>>(),
    )
    .unwrap();
    for w in chars.windows(4) {
        let piece: String = w.iter().collect();
        assert!(!all.contains(&piece), "{piece:?} leaked: {all}");
    }
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

// ---- `launch` returned `Ok`, but the round is over before the hand-over --------------------------

/// Holds the reviewer's launch after it returned `Ok`: `after_launch_ok` runs for the primary
/// session first, for the reviewer second.
async fn held_after_reviewer_launch(tag: &str) -> (Fx, TaskId, SessionId, Arc<Notify>) {
    let (reached, release, hook) = gate_nth(2);
    let hooks = TaskTestHooks {
        after_launch_ok: Some(hook),
        ..TaskTestHooks::default()
    };
    let fx = Fx::with(tag, opts(verdict_edit(MERGEABLE), hooks)).await;
    let task = to_review(&fx).await;
    seen(&reached).await;
    let held = reviewers(&fx, &task);
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].state, SessionState::Idle, "the launch is done");
    let reviewer = held[0].id.clone();
    (fx, task, reviewer, release)
}

/// The task left `review` in that window: the reviewer is closed with the outcome of the event
/// that moved it, and it is never prompted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn task_leaving_review_before_the_hand_over_closes_the_reviewer() {
    let (fx, task, reviewer, release) = held_after_reviewer_launch("rv-handover-left").await;
    fx.svc().pause(&task).await.unwrap();
    assert!(
        closed_outcome(&fx.task_events(&task), &reviewer).is_none(),
        "the pause leaves a session that is not handed over to its launch"
    );
    release.notify_one();
    fx.wait_events(&task, "the reviewer closed", |evs| {
        closed_outcome(evs, &reviewer).is_some()
    })
    .await;
    let evs = fx.task_events(&task);
    assert_eq!(
        closed_outcome(&evs, &reviewer).as_deref(),
        Some("abandoned")
    );
    assert!(of_session(&evs, &reviewer, "session.prompt_submitted").is_empty());
    assert_eq!(fx.state(&task), TaskState::Interrupted);
    assert_eq!(fx.svc().reviewer_status(&task).await.unwrap(), None);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// A pause and a resume put the task back in `review` with a newer round in that window: the
/// older reviewer is closed as `superseded` and the newer round is untouched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_replaced_before_the_hand_over_is_superseded() {
    let (fx, task, old, release) = held_after_reviewer_launch("rv-handover-newer").await;
    fx.svc().pause(&task).await.unwrap();
    fx.svc().resume(&task).await.unwrap();
    fx.wait_events(&task, "the newer reviewer's verdict", |evs| {
        !of_type(evs, "session.review_verdict_recorded").is_empty()
    })
    .await;
    assert_eq!(fx.state(&task), TaskState::Review);
    release.notify_one();
    fx.wait_events(&task, "the older reviewer closed", |evs| {
        closed_outcome(evs, &old).is_some()
    })
    .await;
    fx.wait_review_settled(&task).await;
    let evs = fx.task_events(&task);
    assert_eq!(closed_outcome(&evs, &old).as_deref(), Some("superseded"));
    assert!(of_session(&evs, &old, "session.prompt_submitted").is_empty());
    assert!(verdict_of(&fx, &task, &old).is_empty());
    let newer = reviewers(&fx, &task).last().unwrap().id.clone();
    assert_ne!(newer, old);
    assert_eq!(verdict_of(&fx, &task, &newer).len(), 1);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// H0 step 4 removes the round: after a pause the registration is gone while the reviewer's
/// step 2 has not taken the lock yet. (Step 2 would remove it too; this is the earlier cut.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn leaving_review_clears_the_round_before_step_two() {
    let (before_lock, after_unlock) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let hooks = TaskTestHooks {
        review_turn_before_lock: Some(before_lock.clone()),
        review_turn_after_unlock: Some(after_unlock.clone()),
        ..TaskTestHooks::default()
    };
    let fx = Fx::with("rv-h0", opts(reviewer_edit(&["--scenario", "slow"]), hooks)).await;
    let task = to_review(&fx).await;
    fx.wait_events(&task, "the reviewer's turn", |evs| {
        reviewers(&fx, &task)
            .first()
            .is_some_and(|r| session_change(evs, &r.id, "idle", "active").is_some())
    })
    .await;
    assert_eq!(fx.svc().reviewer_status(&task).await.unwrap(), Some(false));
    fx.svc().pause(&task).await.unwrap();
    // Step 2 is held before the lock; the pause's own phase exit has cleared the round.
    assert_eq!(fx.svc().reviewer_status(&task).await.unwrap(), None);
    before_lock.notify_one();
    seen(&after_unlock).await;
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

// ---- PR 3a: the ways out of `review` -----------------------------------------------------------

/// Waits until the latest implementation session (not a reviewer) is idle.
async fn coding_idle(fx: &Fx, task: &TaskId) {
    fx.wait_events(task, "the implementation session idle", |_| {
        fx.sessions(task)
            .iter()
            .rfind(|s| s.role != SessionRole::Review)
            .is_some_and(|s| s.state == SessionState::Idle)
    })
    .await;
}

/// The implementation is done again after a T27 (its prompt was submitted already).
async fn done_again(fx: &Fx, task: &TaskId) {
    coding_idle(fx, task).await;
    fx.svc().implementation_done(task, None).await.unwrap();
}

/// Waits until `n` verdicts are stored, then for the end of the round that wrote the last one.
async fn verdicts(fx: &Fx, task: &TaskId, n: usize) {
    fx.wait_events(task, "the verdicts", |evs| {
        of_type(evs, "session.review_verdict_recorded").len() == n
    })
    .await;
    let settled = async {
        while fx.svc().reviewer_status(task).await.unwrap().is_some() {
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(LONG, settled)
        .await
        .expect("the review round did not end");
}

/// The repair prompts (T27's) of the implementation sessions.
async fn wait_repair_prompts(fx: &Fx, task: &TaskId, n: usize) -> Vec<String> {
    let find = |evs: &[EventEnvelope]| -> Vec<String> {
        prompts(evs)
            .into_iter()
            .map(prompt_text)
            .filter(|t| t.contains("Check each finding against the code"))
            .collect()
    };
    fx.wait_events(task, "the repair prompts", |evs| find(evs).len() == n)
        .await;
    find(&fx.task_events(task))
}

/// `blocking_verdict_round_history` and `repeated_category_fails_task`: the history is read from
/// the really written T27 events. A different category goes on; the same one twice in a row is
/// T31, and nothing is sent to the implementation session for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repeated_category_fails_task() {
    let (bug, style) = (blocking_with("bug"), blocking_with("style"));
    let fx = Fx::with(
        "rv-repeated",
        opts(
            reviewer_edits(&[
                &["--scenario", "scripted", "--arg", &bug],
                &["--scenario", "scripted", "--arg", &style],
            ]),
            TaskTestHooks::default(),
        ),
    )
    .await;
    let task = to_review(&fx).await;
    wait_repair_prompts(&fx, &task, 1).await;
    done_again(&fx, &task).await;
    // Precondition of the repeat: the second round (`style` after `bug`) did not stop the task.
    wait_repair_prompts(&fx, &task, 2).await;
    assert_eq!(t27s(&fx.task_events(&task)).len(), 2);
    done_again(&fx, &task).await;
    fx.wait_task(&task, TaskState::Failed).await;
    let evs = fx.task_events(&task);
    let t31 = task_change_to(&evs, "failed").unwrap();
    assert_eq!(t31.payload["from"], "review");
    assert_eq!(t31.payload["trigger"], "repair_limit_reached");
    assert_eq!(t31.actor.kind, ActorKind::Orchestrator);
    assert_eq!(t31.payload["failure"]["code"], "repair_limit");
    let message = t31.payload["failure"]["message"].as_str().unwrap();
    assert!(message.contains("twice in a row: style"), "{message}");
    assert_eq!(of_type(&evs, "session.review_verdict_recorded").len(), 3);
    assert_eq!(t27s(&evs).len(), 2, "T31 instead of a third T27");
    assert_eq!(wait_repair_prompts(&fx, &task, 2).await.len(), 2);
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// `proceed_requires_ack_for_unverified_items` and `stale_acknowledgement_asks_again`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn proceed_requires_ack_for_unverified_items() {
    let fx = Fx::with(
        "rv-ack",
        opts(verdict_edit(MERGEABLE), TaskTestHooks::default()),
    )
    .await;
    fx.write_checks(&[check_def("unit", &["exit", "0"])]);
    let (task, _) = fx.running_idle("SAY: ok").await;
    let acceptance = AcceptanceService::new(
        fx.store.clone(),
        fx.redactor.clone(),
        fx.app_data.join("checks.json"),
    );
    acceptance
        .define(&task, ChecklistInput::Lines("First\nSecond".into()))
        .unwrap();
    fx.svc().implementation_done(&task, None).await.unwrap();
    fx.wait_review_settled(&task).await;
    let ids = |list: &[&str]| -> Vec<String> { list.iter().map(|s| (*s).to_owned()).collect() };
    let refused = |r: Result<(), TaskError>| match r {
        Err(TaskError::UnverifiedItems { ids }) => ids,
        other => panic!("expected UnverifiedItems, got {other:?}"),
    };
    let before = all_events(&fx.store).len();
    let svc = fx.svc();
    let current = refused(svc.review_proceed_to_pr(&task, &[]).await);
    assert_eq!(current, ids(&["ac_1", "ac_2"]));
    assert_eq!(all_events(&fx.store).len(), before, "nothing written");
    // The dialog showed both; the user verified one of them meanwhile.
    acceptance
        .confirm_item(&task, "ac_1", AcceptanceStatus::Failing)
        .unwrap();
    assert_eq!(
        refused(svc.review_proceed_to_pr(&task, &current).await),
        ids(&["ac_2"])
    );
    assert_eq!(fx.state(&task), TaskState::Review);
    svc.review_proceed_to_pr(&task, &ids(&["ac_2"]))
        .await
        .unwrap();
    let evs = fx.task_events(&task);
    let t28 = task_change_to(&evs, "pr").unwrap();
    assert_eq!(t28.actor.kind, ActorKind::User);
    assert_eq!(
        t28.payload["acceptance_ack"]["unverified_item_ids"],
        serde_json::json!(["ac_2"])
    );
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// The verdict is about the tested commit: a worktree with a new file or a new commit is refused,
/// and nothing is written. Without the change the same verdict is accepted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn proceed_and_rerun_need_the_tested_worktree() {
    let fx = Fx::with(
        "rv-worktree",
        opts(verdict_edit(MERGEABLE), TaskTestHooks::default()),
    )
    .await;
    let task = to_review(&fx).await;
    fx.wait_review_settled(&task).await;
    let wt = fx.worktree_of(&task);
    let before = all_events(&fx.store).len();
    let refused = |what: &'static str| {
        let (svc, task) = (fx.svc().clone(), task.clone());
        async move {
            for r in [
                svc.review_proceed_to_pr(&task, &[]).await,
                svc.review_rerun(&task).await,
            ] {
                assert!(
                    matches!(r, Err(TaskError::WorktreeChangedAfterChecks)),
                    "{what}: {r:?}"
                );
            }
        }
    };
    std::fs::write(wt.join("late.txt"), "late\n").unwrap();
    refused("a new file").await;
    git_ok(&wt, &["add", "late.txt"]);
    git_ok(&wt, &["commit", "-q", "-m", "late"]);
    refused("a new commit").await;
    assert_eq!(all_events(&fx.store).len(), before, "nothing written");
    assert_eq!(fx.state(&task), TaskState::Review);
    git_ok(&wt, &["reset", "-q", "--hard", "HEAD~1"]);
    fx.svc().review_proceed_to_pr(&task, &[]).await.unwrap();
    assert_eq!(fx.state(&task), TaskState::Pr);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

// ---- a commit this task already pushed (P8-4) --------------------------------------------------

/// A task that `review_proceed_to_pr` took to `pr`, and its tested commit.
async fn in_pr(tag: &str) -> (PrFx, String) {
    let hooks = TaskTestHooks::default();
    let fx = Fx::with(tag, opts(verdict_edit(MERGEABLE), hooks)).await;
    let task = to_review(&fx).await;
    verdicts(&fx, &task, 1).await;
    fx.svc().review_proceed_to_pr(&task, &[]).await.unwrap();
    let head = verdict_head(&fx, &task);
    (PrFx::of(fx, task), head)
}

/// The commit of the latest verdict.
fn verdict_head(fx: &Fx, task: &TaskId) -> String {
    let evs = fx.task_events(task);
    let last = of_type(&evs, "session.review_verdict_recorded");
    let head = last.last().unwrap().payload["head_sha"].as_str();
    head.unwrap().to_owned()
}

/// T34 and T38 by events alone.
async fn sent_back_by_ci(fx: &PrFx) {
    use TaskState::{Ci, Pr, Running};
    fx.pr_created(12, "main").await;
    fx.move_to(Pr, Ci, TaskTrigger::PrPublished);
    fx.move_to(Ci, Running, TaskTrigger::CiFailed);
}

async fn refused_as_pushed(fx: &PrFx) {
    let before = all_events(&fx.store).len();
    let refused = fx.svc().review_proceed_to_pr(&fx.task, &[]).await;
    assert!(
        matches!(refused, Err(TaskError::CommitAlreadyPushed)),
        "{refused:?}"
    );
    assert_eq!(all_events(&fx.store).len(), before, "nothing written");
    assert_eq!(fx.state(), TaskState::Review);
}

/// `push` would answer `AlreadyDone`, so the new PR round could never reach `ci`, and `pr` has no
/// way back to `running`. The task stays in `review`, where it can still be completed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn proceeding_with_a_pushed_commit_is_refused() {
    let (fx, head) = in_pr("rv-pushed").await;
    fx.push_succeeds(&head).await;
    sent_back_by_ci(&fx).await;
    fx.svc().implementation_done(&fx.task, None).await.unwrap();
    verdicts(&fx, &fx.task, 2).await;
    assert_eq!(verdict_head(&fx, &fx.task), head, "no new commit");
    refused_as_pushed(&fx).await;
    fx.svc().accept_without_pr(&fx.task, &[]).await.unwrap();
    assert_eq!(fx.state(), TaskState::Completed);
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// The other way out: sent back, the agent's new commit starts the round. Here the first push only
/// counts because it was reconciled as applied.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn proceeding_with_a_new_commit_is_allowed() {
    let (fx, head) = in_pr("rv-new-commit").await;
    let lost = fx.push_unknown(&head).await;
    fx.reconciled(&lost, ReconcileFinding::Applied);
    sent_back_by_ci(&fx).await;
    fx.svc().implementation_done(&fx.task, None).await.unwrap();
    verdicts(&fx, &fx.task, 2).await;
    refused_as_pushed(&fx).await;

    let back = fx.svc().review_send_back(&fx.task, "change something");
    back.await.unwrap();
    wait_repair_prompts(&fx, &fx.task, 1).await;
    coding_idle(&fx, &fx.task).await;
    std::fs::write(fx.worktree_of(&fx.task).join("fix.txt"), "fix\n").unwrap();
    let done = fx.svc().implementation_done(&fx.task, Some("Add fix.txt"));
    done.await.unwrap();
    verdicts(&fx, &fx.task, 3).await;
    assert_ne!(verdict_head(&fx, &fx.task), head);
    let proceed = fx.svc().review_proceed_to_pr(&fx.task, &[]);
    proceed.await.unwrap();
    assert_eq!(fx.state(), TaskState::Pr);
    fx.svc().cancel(&fx.task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// After a push that failed the user gives up (T36) and retries: the commit never reached the
/// remote, so it may start a new round.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_push_does_not_block_proceeding() {
    let (fx, head) = in_pr("rv-failed-push").await;
    let rejected = EffectOutcome::Failed {
        effect: FailureEffect::None,
        error: "simulated".into(),
    };
    let target = fx.push_target(&head);
    let (_, result) = fx.approved(OperationKind::GitPush, target, rejected).await;
    assert!(matches!(result, Err(GuardError::Failed(_))), "{result:?}");
    let failed = (TaskState::Pr, TaskState::Failed);
    let mut t36 = task_change(failed.0, failed.1, TaskTrigger::OperationFailed);
    t36.failure = Some(Failure {
        code: "operation_failed".into(),
        message: None,
    });
    fx.append(ActorKind::Orchestrator, EventBody::TaskStateChanged(t36));

    let coding = fx.sessions(&fx.task).len();
    fx.svc().retry(&fx.task).await.unwrap();
    fx.wait_task(&fx.task, TaskState::Running).await;
    fx.wait_events(&fx.task, "the handoff prompt", |evs| {
        let new = &fx.sessions(&fx.task)[coding].id;
        !of_session(evs, new, "session.prompt_submitted").is_empty()
    })
    .await;
    done_again(&fx, &fx.task).await;
    verdicts(&fx, &fx.task, 2).await;
    assert_eq!(verdict_head(&fx, &fx.task), head);
    let proceed = fx.svc().review_proceed_to_pr(&fx.task, &[]);
    proceed.await.unwrap();
    assert_eq!(fx.state(), TaskState::Pr);
    fx.svc().cancel(&fx.task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// `unparseable_verdict_offers_rerun`: no way to a PR, but a rerun starts a fresh reviewer with a
/// new nonce, whose verdict then counts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unparseable_verdict_offers_rerun() {
    let fx = Fx::with(
        "rv-rerun",
        opts(
            reviewer_edits(&[
                &["--scenario", "scripted"],
                &["--scenario", "scripted", "--arg", MERGEABLE],
            ]),
            TaskTestHooks::default(),
        ),
    )
    .await;
    let task = to_review(&fx).await;
    fx.wait_review_settled(&task).await;
    let shown = findings(&fx, &task).await.verdict.expect("a verdict");
    assert_eq!(shown.verdict, ReviewVerdict::Unparseable);
    assert_eq!(shown.error, Some(ReviewVerdictError::NoBlock));
    let refused = fx.svc().review_proceed_to_pr(&task, &[]).await;
    assert!(
        matches!(refused, Err(TaskError::NoMergeableVerdict)),
        "{refused:?}"
    );
    fx.svc().review_rerun(&task).await.unwrap();
    // The round is registered before the command returns: a second rerun has to wait.
    let second = fx.svc().review_rerun(&task).await;
    assert!(
        matches!(
            second,
            Err(TaskError::ReviewerRunning {
                close_failed: false
            })
        ),
        "{second:?}"
    );
    verdicts(&fx, &task, 2).await;
    let rows = reviewers(&fx, &task);
    assert_eq!(rows.len(), 2, "one reviewer per round");
    let evs = fx.task_events(&task);
    let nonce = |s: &SessionId| {
        let brief = prompt_text(of_session(&evs, s, "session.prompt_submitted")[0]);
        brief.rsplit("Verdict nonce: ").next().unwrap().to_owned()
    };
    assert_ne!(nonce(&rows[0].id), nonce(&rows[1].id));
    assert!(findings(&fx, &task).await.verdict.unwrap().current);
    fx.svc().review_proceed_to_pr(&task, &[]).await.unwrap();
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// A `mergeable` verdict of an earlier round never moves the task once a later round failed
/// before it had a verdict: neither when the later reviewer did not start (it is the latest
/// review session) nor when no reviewer session exists for the later round at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_verdict_of_an_earlier_round_does_not_proceed() {
    let broken = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let b = broken.clone();
    let hooks = TaskTestHooks {
        review_fault: Some(Arc::new(move |f| {
            f == ReviewFault::Prepare && b.load(Ordering::SeqCst)
        })),
        ..TaskTestHooks::default()
    };
    let fx = Fx::with(
        "rv-earlier",
        opts(
            reviewer_edits(&[
                &["--scenario", "scripted", "--arg", MERGEABLE],
                &["--scenario", "exit-early"],
                &["--scenario", "scripted", "--arg", MERGEABLE],
            ]),
            hooks,
        ),
    )
    .await;
    let task = to_review(&fx).await;
    fx.wait_review_settled(&task).await;
    let refused = || async {
        let r = fx.svc().review_proceed_to_pr(&task, &[]).await;
        assert!(matches!(r, Err(TaskError::NoMergeableVerdict)), "{r:?}");
        assert_eq!(fx.state(&task), TaskState::Review);
    };

    // Round 2: its reviewer does not start.
    fx.svc().review_rerun(&task).await.unwrap();
    verdicts(&fx, &task, 1).await;
    let view = findings(&fx, &task).await;
    assert_eq!(view.failure.unwrap().code, ReviewFailureCode::LaunchFailed);
    assert_eq!(view.verdict, None, "the latest reviewer has none");
    refused().await;

    // Round 3 has a verdict; round 4 fails before it creates a session.
    fx.svc().review_rerun(&task).await.unwrap();
    verdicts(&fx, &task, 2).await;
    let view = findings(&fx, &task).await;
    assert_eq!(view.failure, None, "a new round clears the reason");
    assert!(view.verdict.unwrap().current);
    broken.store(true, Ordering::SeqCst);
    fx.svc().review_rerun(&task).await.unwrap();
    verdicts(&fx, &task, 2).await;
    let view = findings(&fx, &task).await;
    let failure = view.failure.unwrap();
    assert_eq!(failure.code, ReviewFailureCode::PrepareFailed);
    assert!(failure.detail.unwrap().contains("injected preparation"));
    let old = view.verdict.unwrap();
    assert_eq!(old.verdict, ReviewVerdict::Mergeable);
    assert!(!old.current, "round 3's verdict is not round 4's");
    refused().await;
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// `review_send_back`: T27 on the user's command, although the verdict is `mergeable`; the note
/// and the round's findings reach the implementation agent, here a relaunched one. In the next
/// stay in `review` the old findings are not sent again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn send_back_hands_over_the_note_and_the_findings() {
    let suggestion = r#"{"verdict":"mergeable","blocking":[],"suggestions":[{"title":"Rename it","category":"style","detail":"clearer"}]}"#;
    let broken = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let b = broken.clone();
    let hooks = TaskTestHooks {
        review_fault: Some(Arc::new(move |f| {
            f == ReviewFault::Prepare && b.load(Ordering::SeqCst)
        })),
        ..TaskTestHooks::default()
    };
    let fx = Fx::with("rv-send-back", opts(verdict_edit(suggestion), hooks)).await;
    let task = to_review(&fx).await;
    fx.wait_review_settled(&task).await;
    let coding = fx.sessions(&task)[0].id.clone();
    force_kill_image(&fx.exe);
    fx.wait_events(&task, "the implementation session's exit", |evs| {
        session_change(evs, &coding, "idle", "disconnected").is_some()
    })
    .await;
    for blank in ["", " \n"] {
        let r = fx.svc().review_send_back(&task, blank).await;
        assert!(matches!(r, Err(TaskError::BadObjective)), "{r:?}");
    }
    assert!(t27s(&fx.task_events(&task)).is_empty());
    let before = interventions(&fx, &task);
    fx.svc()
        .review_send_back(&task, "Use the shorter name")
        .await
        .unwrap();
    let sent = wait_repair_prompts(&fx, &task, 1).await;
    assert_eq!(interventions(&fx, &task), before + 1, "one click");
    for want in ["Use the shorter name", "Rename it", "clearer", "SAY: ok"] {
        assert!(sent[0].contains(want), "{want:?} missing:\n{}", sent[0]);
    }
    let evs = fx.task_events(&task);
    let t27 = t27s(&evs);
    assert_eq!(t27.len(), 1);
    assert_eq!(t27[0].actor.kind, ActorKind::Orchestrator);
    let last = fx.sessions(&task).last().unwrap().clone();
    assert_eq!(last.role, SessionRole::Repair, "the session was relaunched");
    let again = fx.svc().review_send_back(&task, "x").await;
    assert!(matches!(again, Err(TaskError::Transition(_))), "{again:?}");

    broken.store(true, Ordering::SeqCst);
    done_again(&fx, &task).await;
    fx.wait_task(&task, TaskState::Review).await;
    verdicts(&fx, &task, 1).await;
    let view = findings(&fx, &task).await;
    assert_eq!(view.failure.unwrap().code, ReviewFailureCode::PrepareFailed);
    fx.svc()
        .review_send_back(&task, "Second note")
        .await
        .unwrap();
    let sent = wait_repair_prompts(&fx, &task, 2).await;
    assert!(sent[1].contains("Second note"), "{}", sent[1]);
    assert!(!sent[1].contains("Rename it"), "{}", sent[1]);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

// ---- a T27 whose prompt never reached the implementation agent -----------------------------------

const ADAPTER_VAR: &str = "AGENTDOCK_P83B3C_TEST_AUTH";
const APP_SECRET: &str = "known-app-secret-0123456789";
const ADAPTER_SECRET: &str = "known-adapter-secret-9876543210";

/// Resumes the paused task and returns the first prompt of the session the resume launches.
async fn resume_handoff(fx: &Fx, task: &TaskId) -> EventEnvelope {
    let n = prompts(&fx.task_events(task)).len();
    fx.svc().resume(task).await.unwrap();
    next_prompt(fx, task, n).await
}

/// As [`resume_handoff`], for "Retry" of the failed task.
async fn retry_handoff(fx: &Fx, task: &TaskId) -> EventEnvelope {
    let n = prompts(&fx.task_events(task)).len();
    fx.svc().retry(task).await.unwrap();
    next_prompt(fx, task, n).await
}

/// The task's prompt number `n` (from 0).
async fn next_prompt(fx: &Fx, task: &TaskId, n: usize) -> EventEnvelope {
    fx.wait_events(task, "the handoff", |evs| prompts(evs).len() == n + 1)
        .await;
    prompts(&fx.task_events(task))[n].clone()
}

/// The user sent the task back, the implementation session was gone, and the task was paused
/// during the relaunch: the resumed session's handoff carries the note (stored redacted, with the
/// app's and the adapter's secrets) and the findings, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undelivered_send_back_is_resent_once_on_resume() {
    let suggestion = r#"{"verdict":"mergeable","blocking":[],"suggestions":[{"title":"Rename it","category":"style","detail":"clearer"}]}"#;
    std::env::set_var(ADAPTER_VAR, ADAPTER_SECRET);
    // The third trust check is the relaunch's (after the preparation and the reviewer).
    let (held, release, gate) = gate_nth(3);
    let hooks = TaskTestHooks {
        before_trust_check: Some(gate),
        ..TaskTestHooks::default()
    };
    let mut o = opts(verdict_edit(suggestion), hooks);
    o.secrets = vec![APP_SECRET.to_owned()];
    o.auth_env_names = vec![ADAPTER_VAR.to_owned()];
    let fx = Fx::with("rv-resend-note", o).await;
    let task = to_review(&fx).await;
    fx.wait_review_settled(&task).await;
    let coding = fx.sessions(&task)[0].id.clone();
    force_kill_image(&fx.exe);
    fx.wait_events(&task, "the implementation session's exit", |evs| {
        session_change(evs, &coding, "idle", "disconnected").is_some()
    })
    .await;
    let note = format!("Use the shorter name a={APP_SECRET} b={ADAPTER_SECRET} END-NOTE");
    fx.svc().review_send_back(&task, &note).await.unwrap();
    seen(&held).await;
    fx.svc().pause(&task).await.unwrap();
    release.notify_one();
    let sent = |evs: &[EventEnvelope]| {
        prompts(evs)
            .iter()
            .filter(|p| prompt_text(p).contains("Use the shorter name"))
            .count()
    };
    assert_eq!(
        sent(&fx.task_events(&task)),
        0,
        "precondition: not delivered"
    );

    let handoff = resume_handoff(&fx, &task).await;
    assert_eq!(handoff.payload["origin"], "handoff");
    let text = prompt_text(&handoff);
    for want in [
        "SAY: ok",
        "The user's note:\nUse the shorter name a=[REDACTED",
        "END-NOTE",
        "Rename it",
        "clearer",
    ] {
        assert!(text.contains(want), "{want:?} missing:\n{text}");
    }
    let all = serde_json::to_string(&fx.task_events(&task)).unwrap();
    assert!(!all.contains(APP_SECRET) && !all.contains(ADAPTER_SECRET));
    let evs = fx.task_events(&task);
    let notes: Vec<_> = of_session(&evs, &coding, "session.summary_recorded");
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].actor.kind, ActorKind::User);
    assert_eq!(notes[0].payload["source"], "user_written");
    assert_eq!(notes[0].payload["purpose"], "handoff");
    assert!(!notes[0].redaction.applied_rules.is_empty(), "a rule fired");
    assert!(notes[0].seq < t27s(&evs)[0].seq);
    assert_eq!(t27s(&evs).len(), 1, "a resend is no new round");

    coding_idle(&fx, &task).await;
    fx.svc().pause(&task).await.unwrap();
    let again = resume_handoff(&fx, &task).await;
    assert!(!prompt_text(&again).contains("Rename it"), "sent once");
    assert_eq!(sent(&fx.task_events(&task)), 1);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// The user sent the task back and the relaunch of the gone implementation session failed (T15),
/// and so did the first Retry (T10): the first session that starts gets the note and the findings,
/// once, and the repair rounds count from zero after the Retry.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undelivered_send_back_survives_a_failed_relaunch_and_retry() {
    let suggestion = r#"{"verdict":"mergeable","blocking":[],"suggestions":[{"title":"Rename it","category":"style","detail":"clearer"}]}"#;
    let texts: Vec<String> = ["bug", "style", "tests", "security"]
        .iter()
        .map(|c| blocking_with(c))
        .collect();
    let mut args = vec![["--scenario", "scripted", "--arg", suggestion]];
    args.extend(texts.iter().map(|t| ["--scenario", "scripted", "--arg", t]));
    let rounds: Vec<&[&str]> = args.iter().map(|a| &a[..]).collect();
    let review = reviewer_edits(&rounds);
    let launches = AtomicUsize::new(0);
    // Of the implementation launches, the relaunch (2nd) and the first Retry's (3rd) fail.
    let edit: EditLaunchFn = Arc::new(move |cfg: &mut SessionConfig| {
        review(cfg);
        if cfg.role != SessionRole::Review
            && [1, 2].contains(&launches.fetch_add(1, Ordering::SeqCst))
        {
            cfg.command.args = vec!["--scenario".into(), "exit-early".into()];
        }
    });
    let fx = Fx::with("rv-resend-retry", opts(edit, TaskTestHooks::default())).await;
    let task = to_review(&fx).await;
    fx.wait_review_settled(&task).await;
    let coding = fx.sessions(&task)[0].id.clone();
    force_kill_image(&fx.exe);
    fx.wait_events(&task, "the implementation session's exit", |evs| {
        session_change(evs, &coding, "idle", "disconnected").is_some()
    })
    .await;
    fx.svc()
        .review_send_back(&task, "Use the shorter name")
        .await
        .unwrap();
    let failures = |evs: &[EventEnvelope]| -> Vec<String> {
        evs.iter()
            .filter(|e| is_task_change(e) && e.payload["to"] == "failed")
            .map(|e| format!("{} {}", e.payload["from"], e.payload["failure"]["code"]))
            .collect()
    };
    fx.wait_events(&task, "T15", |evs| failures(evs).len() == 1)
        .await;
    fx.svc().retry(&task).await.unwrap();
    fx.wait_events(&task, "T10", |evs| failures(evs).len() == 2)
        .await;
    assert_eq!(
        failures(&fx.task_events(&task)),
        [
            r#""running" "launch_failed""#,
            r#""preparing" "launch_failed""#
        ],
        "precondition: both launches failed"
    );

    let handoff = retry_handoff(&fx, &task).await;
    assert_eq!(handoff.payload["origin"], "handoff");
    let text = prompt_text(&handoff);
    for want in [
        "SAY: ok",
        "The user's note:\nUse the shorter name",
        "Rename it",
    ] {
        assert!(text.contains(want), "{want:?} missing:\n{text}");
    }
    assert_eq!(t27s(&fx.task_events(&task)).len(), 1, "no new round");
    coding_idle(&fx, &task).await;
    fx.svc().pause(&task).await.unwrap();
    let again = prompt_text(&resume_handoff(&fx, &task).await);
    assert!(
        !again.contains("shorter name") && !again.contains("Rename it"),
        "sent once:\n{again}"
    );

    for n in 1..=3 {
        done_again(&fx, &task).await;
        fx.wait_events(&task, "the next T27", |evs| t27s(evs).len() == 1 + n)
            .await;
        wait_repair_prompts(&fx, &task, 1 + n).await;
    }
    done_again(&fx, &task).await;
    fx.wait_task(&task, TaskState::Failed).await;
    let evs = fx.task_events(&task);
    assert_eq!(t27s(&evs).len(), 4, "three rounds after the Retry");
    let t31 = evs
        .iter()
        .rfind(|e| is_task_change(e) && e.payload["to"] == "failed")
        .unwrap();
    assert_eq!(
        t31.payload["failure"]["message"],
        "more than 3 repair rounds"
    );
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// Neither the T27 of the user nor the T22 that followed it reached the agent: the next handoff
/// holds both, in the order they happened.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undelivered_send_back_is_resent_next_to_a_later_failed_check() {
    let hooks = TaskTestHooks {
        before_ensure: Some(Arc::new(|| Box::pin(std::future::pending()))),
        ..TaskTestHooks::default()
    };
    let fx = Fx::with("rv-resend-both", opts(verdict_edit(MERGEABLE), hooks)).await;
    let task = to_review(&fx).await;
    fx.wait_review_settled(&task).await;
    fx.svc().review_send_back(&task, "My note").await.unwrap();
    fx.write_checks(&[check_def("unit", &["exit", "3"])]);
    done_again(&fx, &task).await;
    fx.wait_events(&task, "T22", |evs| {
        evs.iter()
            .any(|e| is_task_change(e) && e.payload["trigger"] == "checks_failed")
    })
    .await;
    fx.svc().pause(&task).await.unwrap();
    let text = prompt_text(&resume_handoff(&fx, &task).await);
    let note = text.find("The user's note:\nMy note");
    let check = text.find("Check: unit\nExit code: 3");
    assert!(note.is_some() && note < check, "{text}");
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// A resend holds the note and the findings of the undelivered T27's own stay in `review`, never
/// those of an earlier one: an automatic T27 after a stored note, and a user's T27 of a stay
/// whose round had no verdict.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resend_holds_only_its_own_rounds_note_and_findings() {
    let suggestion = r#"{"verdict":"mergeable","blocking":[],"suggestions":[{"title":"Rename it","category":"style"}]}"#;
    let broken = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let b = broken.clone();
    let hooks = TaskTestHooks {
        before_ensure: Some(Arc::new(|| Box::pin(std::future::pending()))),
        review_fault: Some(Arc::new(move |f| {
            f == ReviewFault::Prepare && b.load(Ordering::SeqCst)
        })),
        ..TaskTestHooks::default()
    };
    let edit = reviewer_edits(&[
        &["--scenario", "scripted", "--arg", suggestion],
        &["--scenario", "scripted", "--arg", BLOCKING],
    ]);
    let fx = Fx::with("rv-resend-own", opts(edit, hooks)).await;
    let task = to_review(&fx).await;
    fx.wait_review_settled(&task).await;
    fx.svc()
        .review_send_back(&task, "First note")
        .await
        .unwrap();
    done_again(&fx, &task).await;
    fx.wait_events(&task, "the automatic T27", |evs| t27s(evs).len() == 2)
        .await;
    fx.svc().pause(&task).await.unwrap();
    let text = prompt_text(&resume_handoff(&fx, &task).await);
    assert!(text.contains("Panic"), "{text}");
    assert!(
        !text.contains("First note") && !text.contains("Rename it"),
        "{text}"
    );

    broken.store(true, Ordering::SeqCst);
    done_again(&fx, &task).await;
    fx.wait_task(&task, TaskState::Review).await;
    verdicts(&fx, &task, 2).await;
    fx.svc()
        .review_send_back(&task, "Third note")
        .await
        .unwrap();
    fx.svc().pause(&task).await.unwrap();
    let text = prompt_text(&resume_handoff(&fx, &task).await);
    assert!(text.contains("The user's note:\nThird note"), "{text}");
    assert!(
        !text.contains("First note") && !text.contains("Panic"),
        "{text}"
    );
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// The app stopped after an automatic T27 and before its prompt was sent: the session the resume
/// launches gets the blocking findings (no note, no suggestions). They were delivered then, so
/// the same category in the next round is a real repeat: T31.
#[test]
fn undelivered_blocking_findings_are_resent_after_restart() {
    migrate_own_db();
    let blocking = BLOCKING.replace(
        r#""suggestions":[]"#,
        r#""suggestions":[{"title":"Rename it","category":"style","detail":"clearer"}]"#,
    );
    let rt = runtime();
    let (held, _release, gate) = gate_nth(1);
    let edit = verdict_edit(&blocking);
    let hooks = TaskTestHooks {
        before_ensure: Some(gate),
        ..TaskTestHooks::default()
    };
    let (mut fx, task) = rt.block_on(async {
        let fx = Fx::with("rv-resend-restart", opts(edit.clone(), hooks)).await;
        let task = to_review(&fx).await;
        seen(&held).await;
        (fx, task)
    });
    assert_eq!(t27s(&fx.task_events(&task)).len(), 1);
    fx.crash(rt);
    let rt = runtime();
    rt.block_on(async {
        fx.no_process_left().await;
        fx.restart(TaskTestHooks {
            edit_launch: Some(edit),
            ..TaskTestHooks::default()
        });
        assert_eq!(fx.state(&task), TaskState::Interrupted);
        let handoff = resume_handoff(&fx, &task).await;
        assert_eq!(handoff.payload["origin"], "handoff");
        let text = prompt_text(&handoff);
        for want in ["SAY: ok", "found blocking problems", "Panic", "a.rs:3"] {
            assert!(text.contains(want), "{want:?} missing:\n{text}");
        }
        assert!(!text.contains("The user's note") && !text.contains("Rename it"));

        done_again(&fx, &task).await;
        fx.wait_task(&task, TaskState::Failed).await;
        let evs = fx.task_events(&task);
        assert_eq!(t27s(&evs).len(), 1);
        let message = task_change_to(&evs, "failed").unwrap().payload["failure"]["message"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(message.contains("twice in a row: bug"), "{message}");
        fx.no_process_left().await;
        assert_replays(&fx.store);
    });
}

/// Findings that never reached the agent are not "the same findings twice": the next round with
/// the same category goes back again. Only once they were delivered is a repeat T31.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undelivered_findings_do_not_count_as_a_repeat() {
    let (held, _release, gate) = gate_nth(1);
    let hooks = TaskTestHooks {
        before_ensure: Some(gate),
        ..TaskTestHooks::default()
    };
    let fx = Fx::with("rv-undelivered-repeat", opts(verdict_edit(BLOCKING), hooks)).await;
    let task = to_review(&fx).await;
    seen(&held).await;
    assert_eq!(fx.state(&task), TaskState::Running, "T27 is written");
    done_again(&fx, &task).await;
    wait_repair_prompts(&fx, &task, 1).await;
    assert_eq!(t27s(&fx.task_events(&task)).len(), 2);
    done_again(&fx, &task).await;
    fx.wait_task(&task, TaskState::Failed).await;
    let evs = fx.task_events(&task);
    let t31 = task_change_to(&evs, "failed").unwrap();
    let message = t31.payload["failure"]["message"].as_str().unwrap();
    assert!(message.contains("twice in a row: bug"), "{message}");
    assert_eq!(t27s(&evs).len(), 2);
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// The round limit of the review path. Rounds whose findings never reached the agent count
/// towards it like any other, so the same category cannot go round forever either.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review_rounds_stop_at_the_repair_limit() {
    for delivered in [true, false] {
        let texts: Vec<String> = ["bug", "style", "tests", "security"]
            .iter()
            .enumerate()
            .map(|(n, c)| {
                blocking_with(if delivered { c } else { "bug" })
                    .replace("Panic", &format!("Panic {}", n + 1))
            })
            .collect();
        let args: Vec<[&str; 4]> = texts
            .iter()
            .map(|t| ["--scenario", "scripted", "--arg", t.as_str()])
            .collect();
        let rounds: Vec<&[&str]> = args.iter().map(|a| &a[..]).collect();
        let never_sent: TestHookFn = Arc::new(|| Box::pin(std::future::pending()));
        let hooks = TaskTestHooks {
            before_ensure: (!delivered).then_some(never_sent),
            ..TaskTestHooks::default()
        };
        let fx = Fx::with(
            &format!("rv-limit-{delivered}"),
            opts(reviewer_edits(&rounds), hooks),
        )
        .await;
        let task = to_review(&fx).await;
        for n in 1..=3 {
            fx.wait_events(&task, "the next T27", |evs| t27s(evs).len() == n)
                .await;
            if delivered {
                wait_repair_prompts(&fx, &task, n).await;
            }
            done_again(&fx, &task).await;
        }
        fx.wait_task(&task, TaskState::Failed).await;
        let evs = fx.task_events(&task);
        let t31 = task_change_to(&evs, "failed").unwrap();
        assert_eq!(t31.payload["from"], "review");
        assert_eq!(t31.payload["trigger"], "repair_limit_reached");
        assert_eq!(t31.payload["failure"]["code"], "repair_limit");
        assert_eq!(
            t31.payload["failure"]["message"], "more than 3 repair rounds",
            "delivered: {delivered}"
        );
        assert_eq!(t27s(&evs).len(), 3);
        assert_eq!(of_type(&evs, "session.review_verdict_recorded").len(), 4);
        wait_repair_prompts(&fx, &task, if delivered { 3 } else { 0 }).await;
        // "Retry" hands over the last T27 with its own findings, unless it was delivered.
        let text = prompt_text(&retry_handoff(&fx, &task).await);
        assert_eq!(text.contains("Panic 3"), !delivered, "{text}");
        for other in ["Panic 1", "Panic 2", "Panic 4"] {
            assert!(!text.contains(other), "{other}:\n{text}");
        }
        fx.svc().cancel(&task).await.unwrap();
        fx.no_process_left().await;
        assert_replays(&fx.store);
    }
}

/// `old_reviewer_exit_while_running_writes_no_t14`: a reviewer that could not be closed after its
/// blocking verdict dies while the task is `running` again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn old_reviewer_exit_while_running_writes_no_t14() {
    let watcher = Arc::new(Notify::new());
    let hooks = TaskTestHooks {
        watcher_before_lock: Some(watcher.clone()),
        skip_shutdown: Some(Arc::new(|site: ShutdownSite, _: &SessionId| {
            site == ShutdownSite::AfterVerdict
        })),
        ..TaskTestHooks::default()
    };
    // The reviewer runs from its own copy of the mock, so that the test can kill it alone.
    let copy: Arc<std::sync::Mutex<Option<std::path::PathBuf>>> = Arc::default();
    let (c, verdict) = (copy.clone(), verdict_edit(BLOCKING));
    let edit: EditLaunchFn = Arc::new(move |cfg: &mut SessionConfig| {
        verdict(cfg);
        if cfg.role == SessionRole::Review {
            let exe = cfg.command.program.clone();
            let name = format!("rv-{}", exe.file_name().unwrap().to_string_lossy());
            let own = exe.with_file_name(name);
            std::fs::copy(&exe, &own).unwrap();
            cfg.command.program = own.clone();
            *c.lock().unwrap() = Some(own);
        }
    });
    let fx = Fx::with("rv-old-exit", opts(edit, hooks)).await;
    let task = to_review(&fx).await;
    wait_repair_prompts(&fx, &task, 1).await;
    coding_idle(&fx, &task).await;
    let reviewer = reviewers(&fx, &task)[0].clone();
    assert_eq!(reviewer.state, SessionState::Idle, "still open");
    let coding = fx.sessions(&task)[0].id.clone();
    let view = findings(&fx, &task).await;
    assert!(view.reviewer.unwrap().close_failed);
    assert_eq!(view.verdict.unwrap().blocking[0].title, "Panic");
    let own = copy.lock().unwrap().clone().expect("the reviewer's image");
    force_kill_image(&own);
    fx.wait_events(&task, "the reviewer's exit", |evs| {
        session_change(evs, &reviewer.id, "idle", "disconnected").is_some()
    })
    .await;
    let after = fx.task_events(&task).last().unwrap().seq;
    watcher.notify_one();
    assert!(
        never(&fx, &task, |evs| evs
            .iter()
            .any(|e| is_task_change(e) && e.seq > after))
        .await,
        "neither T14 nor T30"
    );
    assert_eq!(fx.state(&task), TaskState::Running);
    let row = fx.sessions(&task).into_iter().find(|s| s.id == coding);
    assert_eq!(row.unwrap().state, SessionState::Idle);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

// ---- PR 3a: a reviewer that does not end its turn (step 2 (d)) -----------------------------------

/// The reviewer's launch gets a one-second `cancel_ack`.
fn short_cancel_ack() -> EditLaunchFn {
    Arc::new(|cfg: &mut SessionConfig| {
        if cfg.role == SessionRole::Review {
            cfg.timeouts.cancel_ack = Duration::from_secs(1);
        }
    })
}

/// One `unparseable` verdict of `kind`, the reviewer closed `failed`, its process gone, and the
/// task still in `review` with a rerun accepted.
async fn closed_as_unparseable(fx: &Fx, task: &TaskId, reviewer: &SessionId, kind: &str) {
    fx.wait_review_settled(task).await;
    let evs = fx.task_events(task);
    let v = verdict_of(fx, task, reviewer);
    assert_eq!(v.len(), 1, "exactly one verdict");
    assert_eq!(v[0].payload["verdict"], "unparseable");
    assert_eq!(v[0].payload["error"], kind);
    assert_eq!(
        of_session(&evs, reviewer, "session.summary_recorded").len(),
        1
    );
    assert_eq!(closed_outcome(&evs, reviewer).as_deref(), Some("failed"));
    assert_eq!(fx.state(task), TaskState::Review);
    assert!(interruptions(&evs).is_empty());
}

const IGNORES_CANCEL: &str = "SAY: ok\nREVIEWER-EDIT-PATH: readme.txt\nON-CANCEL: ignore";

/// `denial_limit_ignored_cancel_closes_reviewer`: the test does what P4-5b's hook does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn denial_limit_ignored_cancel_closes_reviewer() {
    let fx = Fx::with(
        "rv-denial-ignored",
        opts(short_cancel_ack(), TaskTestHooks::default()),
    )
    .await;
    let task = to_review_with(&fx, IGNORES_CANCEL).await;
    fx.wait_events(&task, "the policy's denial", |evs| {
        of_type(evs, "approval.resolved").len() == 1
    })
    .await;
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    let project = fx.project.clone();
    common::append_to(
        &fx.store,
        &project,
        &task,
        Some(&reviewer),
        ActorKind::Orchestrator,
        vec![denial_event()],
    )
    .unwrap();
    let view = findings(&fx, &task).await;
    assert_eq!(
        view.reviewer,
        Some(ReviewerStatus {
            close_failed: false,
            denial_limit: true,
            closing: false
        })
    );
    fx.svc().cancel_session_turn_for_tests(&reviewer).await;
    // Precondition: the cancel alone does not end the turn.
    assert!(verdict_of(&fx, &task, &reviewer).is_empty());
    fx.svc().note_reviewer_denial_trip(&task, &reviewer);
    closed_as_unparseable(&fx, &task, &reviewer, "denial_limit").await;
    assert_eq!(findings(&fx, &task).await.failure, None);
    fx.svc().review_rerun(&task).await.unwrap();
    // A late notice about the first reviewer does not stop the second one; its own does.
    fx.wait_events(&task, "the second reviewer's request", |evs| {
        of_type(evs, "approval.resolved").len() == 2
    })
    .await;
    let second = reviewers(&fx, &task)[1].id.clone();
    fx.svc().note_reviewer_denial_trip(&task, &reviewer);
    let ended = |evs: &[EventEnvelope]| {
        !of_session(evs, &second, "session.review_verdict_recorded").is_empty()
    };
    assert!(never(&fx, &task, ended).await, "the second one was stopped");
    fx.svc().note_reviewer_denial_trip(&task, &second);
    fx.wait_events(&task, "the second reviewer's end", ended)
        .await;
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

async fn reviewer_over_its_time_limit(tag: &str, objective: &str, edit: EditLaunchFn) {
    let hooks = TaskTestHooks {
        review_turn_timeout: Some(Duration::from_secs(1)),
        ..TaskTestHooks::default()
    };
    let fx = Fx::with(tag, opts(edit, hooks)).await;
    let task = to_review_with(&fx, objective).await;
    fx.wait_review_settled(&task).await;
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    closed_as_unparseable(&fx, &task, &reviewer, "turn_not_ended").await;
    let view = findings(&fx, &task).await;
    assert_eq!(view.failure.unwrap().code, ReviewFailureCode::TurnTimeout);
    let refused = fx.svc().review_proceed_to_pr(&task, &[]).await;
    assert!(
        matches!(refused, Err(TaskError::NoMergeableVerdict)),
        "{refused:?}"
    );
    fx.svc().review_rerun(&task).await.unwrap();
    assert_eq!(findings(&fx, &task).await.failure, None);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// The agent answers the cancel: the turn ends `cancelled`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_turn_timeout_cancels_the_turn() {
    // `slow` alone runs for about 10 s and then ends normally.
    let edit = reviewer_edit(&["--scenario", "slow"]);
    reviewer_over_its_time_limit("rv-timeout", "SAY: ok", edit).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_turn_timeout_closes_an_agent_that_ignores_the_cancel() {
    reviewer_over_its_time_limit("rv-timeout-ignored", IGNORES_CANCEL, short_cancel_ack()).await;
}

/// The reviewer waits for the user's answer to a read request (`awaiting_permission`) when the
/// time limit is reached: the request is cancelled, never left pending or answered for the user.
async fn waiting_reviewer_over_its_time_limit(tag: &str, on_cancel: &str, edit: EditLaunchFn) {
    let hooks = TaskTestHooks {
        // Long enough for the request to arrive on a loaded host (asserted below).
        review_turn_timeout: Some(Duration::from_secs(10)),
        ..TaskTestHooks::default()
    };
    let fx = Fx::with(tag, opts(edit, hooks)).await;
    let objective = format!("SAY: ok\nREVIEWER-READ-PATH: readme.txt\nON-CANCEL: {on_cancel}");
    let task = to_review_with(&fx, &objective).await;
    fx.wait_review_settled(&task).await;
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    let evs = fx.task_events(&task);
    assert!(
        session_change(&evs, &reviewer, "active", "awaiting_permission").is_some(),
        "precondition: it waited for the user; events: {:#?}",
        summary(&evs)
    );
    let resolved = of_type(&evs, "approval.resolved");
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].payload["state"], "cancelled");
    assert_ne!(resolved[0].actor.kind, ActorKind::User);
    closed_as_unparseable(&fx, &task, &reviewer, "turn_not_ended").await;
    let view = findings(&fx, &task).await;
    assert_eq!(view.failure.unwrap().code, ReviewFailureCode::TurnTimeout);
    assert_eq!(view.reviewer, None);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waiting_reviewer_timeout_cancels_the_request_and_the_turn() {
    waiting_reviewer_over_its_time_limit(
        "rv-wait-timeout",
        "end",
        Arc::new(|_: &mut SessionConfig| {}),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waiting_reviewer_timeout_closes_an_agent_that_ignores_the_cancel() {
    waiting_reviewer_over_its_time_limit("rv-wait-ignored", "ignore", short_cancel_ack()).await;
}

// ---- what the view says about a round that is over ------------------------------------------------

/// The round is over but its reviewer is still being closed: `closing`, with the round's own
/// verdict or failure, never as an earlier result under a review in progress.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_round_that_is_over_is_shown_as_closing() {
    let slow = reviewer_edit(&["--scenario", "slow"]);
    let cases: [(&str, EditLaunchFn, TaskTestHooks, _, _); 3] = [
        (
            "rv-closing-verdict",
            verdict_edit(MERGEABLE),
            TaskTestHooks::default(),
            Some(ReviewVerdict::Mergeable),
            None,
        ),
        (
            "rv-closing-timeout",
            slow,
            TaskTestHooks {
                review_turn_timeout: Some(Duration::from_secs(1)),
                ..TaskTestHooks::default()
            },
            Some(ReviewVerdict::Unparseable),
            Some(ReviewFailureCode::TurnTimeout),
        ),
        (
            "rv-closing-not-recorded",
            verdict_edit(MERGEABLE),
            fault_at(ReviewFault::RecordVerdict),
            None,
            Some(ReviewFailureCode::NotRecorded),
        ),
    ];
    for (tag, edit, mut hooks, verdict, failure) in cases {
        let reached = Arc::new(Notify::new());
        let (release, held) = std::sync::mpsc::channel::<()>();
        let (r, held) = (reached.clone(), std::sync::Mutex::new(held));
        // Holds the shutdown of the reviewer: the only place where the round is over and the
        // reviewer still open. After the release (or `LONG`) it runs as usual.
        hooks.skip_shutdown = Some(Arc::new(move |site: ShutdownSite, _: &SessionId| {
            if matches!(site, ShutdownSite::AfterVerdict | ShutdownSite::Stale) {
                r.notify_one();
                tokio::task::block_in_place(|| {
                    let _ = held.lock().unwrap().recv_timeout(LONG);
                });
            }
            false
        }));
        let fx = Fx::with(tag, opts(edit, hooks)).await;
        let task = to_review(&fx).await;
        seen(&reached).await;
        let view = findings(&fx, &task).await;
        assert_eq!(
            view.reviewer,
            Some(ReviewerStatus {
                close_failed: false,
                denial_limit: false,
                closing: true
            }),
            "{tag}"
        );
        assert_eq!(view.verdict.map(|v| v.verdict), verdict, "{tag}");
        assert_eq!(view.failure.map(|f| f.code), failure, "{tag}");
        drop(release);
        fx.wait_review_settled(&task).await;
        assert_eq!(findings(&fx, &task).await.reviewer, None, "{tag}");
        fx.svc().cancel(&task).await.unwrap();
        fx.no_process_left().await;
        assert_replays(&fx.store);
    }
}

/// While the next reviewer is prepared the view still holds the previous round's verdict: that one
/// is not of the round in flight, so nothing is closing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_round_is_not_shown_as_closing() {
    let (held, release, gate) = gate_nth(3);
    let hooks = TaskTestHooks {
        before_trust_check: Some(gate),
        ..TaskTestHooks::default()
    };
    let fx = Fx::with("rv-not-closing", opts(verdict_edit(MERGEABLE), hooks)).await;
    let task = to_review(&fx).await;
    fx.wait_review_settled(&task).await;
    fx.svc().review_rerun(&task).await.unwrap();
    seen(&held).await;
    let view = findings(&fx, &task).await;
    assert_eq!(
        view.reviewer,
        Some(ReviewerStatus {
            close_failed: false,
            denial_limit: false,
            closing: false
        })
    );
    assert_eq!(view.verdict.unwrap().verdict, ReviewVerdict::Mergeable);
    release.notify_one();
    verdicts(&fx, &task, 2).await;
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}
