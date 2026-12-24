//! P8-3 §6 `review_flow.rs`, P8-3b PR 2: one review round of `TaskService` — the reviewer child
//! session that starts with T23 (or T06), its single turn, and the verdict events it becomes.
//! Same fixture as `task_flow.rs` (`tests/common/task_fx.rs`): the P3-3 mock agent with
//! `--scenario scripted`; a test edits the launch of the reviewer only (`reviewer_edit`) to give
//! it a verdict, or a failure scenario.
//!
//! Nothing here waits with a fixed delay: a test waits for a state (`wait_*`), or holds a
//! `TaskTestHooks` point and releases it. A "nothing happens" claim is checked by `never`, a
//! bounded wait for an event that must not come.
//!
//! Not in this PR (PR 3): the user's review commands (`review_proceed_to_pr`, `review_send_back`,
//! `review_rerun`), T27 / T31, and step 2 (d). A blocking verdict is recorded and the task stays
//! in `review`; `accept_without_pr` is the one user exit that exists.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agentdock_core::payload::session::{
    DenialLimits, DenialTrip, SessionDenialLimitReachedPayload,
};
use agentdock_core::{
    ActorKind, EventBody, EventEnvelope, SessionId, SessionRole, SessionState, TaskId, TaskState,
};
use agentdock_orchestrator::tasks::{EditLaunchFn, TestHookFn};
use agentdock_orchestrator::{ReviewFault, SessionConfig, ShutdownSite, TaskError, TaskTestHooks};
use common::task_fx::*;
use common::{all_events, assert_replays, force_kill_image, TempDir};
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
    // Only the user's own exit moves it (T28 itself is PR 3; T29 exists).
    fx.svc().accept_without_pr(&task, &[]).await.unwrap();
    let evs = fx.task_events(&task);
    let done = task_change_to(&evs, "completed").unwrap();
    assert_eq!(done.actor.kind, ActorKind::User);
    assert_eq!(done.payload["trigger"], "accepted_without_pr");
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn blocking_verdict_recorded_stays_review() {
    let fx = Fx::with(
        "rv-blocking",
        opts(verdict_edit(BLOCKING), TaskTestHooks::default()),
    )
    .await;
    let task = to_review(&fx).await;
    fx.wait_review_settled(&task).await;
    let evs = fx.task_events(&task);
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    let v = verdict_of(&fx, &task, &reviewer);
    assert_eq!(v[0].payload["verdict"], "blocking");
    assert_eq!(v[0].payload["blocking_count"], 1);
    assert_eq!(
        closed_outcome(&evs, &reviewer).as_deref(),
        Some("succeeded")
    );
    let t23 = task_change_to(&evs, "review").unwrap();
    assert!(!evs.iter().any(|e| is_task_change(e) && e.seq > t23.seq));
    assert_eq!(fx.state(&task), TaskState::Review);
    assert_replays(&fx.store);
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
    tokio::time::timeout(Duration::from_secs(2), fx.svc().pause(&task))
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
    let before = all_events(&fx.store).len();
    let refused = fx.svc().accept_without_pr(&task, &[]).await;
    assert!(
        matches!(
            refused,
            Err(TaskError::ReviewerRunning { close_failed: true })
        ),
        "{refused:?}"
    );
    assert_eq!(all_events(&fx.store).len(), before, "nothing written");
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
    let before = all_events(&fx.store).len();
    let refused = fx
        .svc()
        .accept_without_pr(&task, &["ac_1".to_owned()])
        .await;
    assert!(
        matches!(
            refused,
            Err(TaskError::ReviewerRunning {
                close_failed: false
            })
        ),
        "{refused:?}"
    );
    assert_eq!(
        all_events(&fx.store).len(),
        before,
        "nothing written, nothing aborted"
    );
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
    let reviewer = reviewers(&fx, &task)[0].id.clone();
    let evs = fx.task_events(&task);
    let s03 = session_change(&evs, &reviewer, "starting", "failed").unwrap();
    assert_eq!(s03.payload["trigger"], "launch_failed");
    assert!(of_session(&evs, &reviewer, "session.review_verdict_recorded").is_empty());
    assert!(interruptions(&evs).is_empty(), "no T30");
    assert_eq!(fx.state(&task), TaskState::Review);
    assert_eq!(fx.svc().reviewer_status(&task).await.unwrap(), None);
    // The task is not stuck: the user's exit works.
    fx.svc().accept_without_pr(&task, &[]).await.unwrap();
    assert_eq!(fx.state(&task), TaskState::Completed);
    assert_replays(&fx.store);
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
/// without a request reaching `decide_reviewer`; the mock agent only offers `plan`, which is the
/// mode used here); `client_fs` and the fs-guard paths are the
/// coding session's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_does_not_take_the_adapters_permission_mode() {
    // The mock answers no `session/set_mode` and has no fs: the launch itself runs without the
    // copied values, while `Launched` records them as the config had them before this edit.
    let reviewer_args = verdict_edit(MERGEABLE);
    let edit: EditLaunchFn = Arc::new(move |cfg: &mut SessionConfig| {
        cfg.permission_mode = None;
        cfg.client_fs = false;
        reviewer_args(cfg);
    });
    let mut o = opts(edit, TaskTestHooks::default());
    o.permission_mode = Some("plan".to_owned());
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
        Some("plan"),
        "the adapter's mode reached the coding session"
    );
    assert_eq!(review.permission_mode, None);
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
    const SECRET: &str = "zq83b2xkm-P7rt9w";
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
    fx.wait_review_settled(&task).await;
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
