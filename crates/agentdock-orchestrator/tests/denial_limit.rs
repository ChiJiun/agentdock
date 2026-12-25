//! P4-5b: a coding session whose permission requests are refused 3 times in a row, or 20 times in
//! total, pauses its task. The mock agent asks (`EDIT-PATH`, `EDIT-REPEAT`, `ASK-QUESTION`), the
//! real approval service answers, and the task service watches its refusals.
//!
//! Every refusal is waited for through `TaskTestHooks::refusal_ended` before a test says that
//! nothing happened.

mod common;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agentdock_core::{
    ApprovalReturnState, EventBody, EventEnvelope, InterruptionReason, OperationKind, SessionId,
    SessionRole, SessionState, TaskId, TaskState,
};
use agentdock_orchestrator::tasks::TestHookFn;
use agentdock_orchestrator::{
    EffectOutcome, PendingApproval, SessionConfig, TaskTestHooks, UserDecision,
};
use agentdock_store::{ContractProjector, Projector};
use common::assert_replays;
use common::pr_fx::{sha, PrFx};
use common::task_fx::*;
use serde_json::json;
use tokio::sync::Notify;
use UserDecision::{Approve, Deny};

// ---- hooks ------------------------------------------------------------------------------------

/// Counts the calls of a hook.
#[derive(Clone, Default)]
struct Count(Arc<AtomicUsize>);

impl Count {
    fn hook(&self) -> TestHookFn {
        let n = self.0.clone();
        Arc::new(move || {
            n.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {})
        })
    }

    fn get(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }

    async fn wait(&self, want: usize) {
        let deadline = Instant::now() + LONG;
        while self.get() < want {
            assert!(
                Instant::now() < deadline,
                "the hook ran {} of {want} times",
                self.get()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

/// Holds every call of a hook from the `from`-th (counted from 1) on, each until one `release`.
struct Gate {
    reached: Arc<Notify>,
    release: Arc<Notify>,
}

impl Gate {
    fn from(from: usize) -> (Gate, TestHookFn) {
        let gate = Gate {
            reached: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
        };
        let (r, l) = (gate.reached.clone(), gate.release.clone());
        let calls = Arc::new(AtomicUsize::new(0));
        let hook: TestHookFn = Arc::new(move || {
            let (r, l) = (r.clone(), l.clone());
            let hold = calls.fetch_add(1, Ordering::SeqCst) + 1 >= from;
            Box::pin(async move {
                if hold {
                    r.notify_one();
                    l.notified().await;
                }
            })
        });
        (gate, hook)
    }

    async fn reached(&self) {
        tokio::time::timeout(LONG, self.reached.notified())
            .await
            .expect("the hook was never reached");
    }
}

fn hooks(ended: &Count) -> TaskTestHooks {
    TaskTestHooks {
        refusal_ended: Some(ended.hook()),
        ..TaskTestHooks::default()
    }
}

fn with_hooks(hooks: TaskTestHooks) -> Opts {
    Opts {
        hooks,
        ..Opts::default()
    }
}

// ---- requests and answers ---------------------------------------------------------------------

async fn pending(fx: &Fx, task: &TaskId) -> PendingApproval {
    let deadline = Instant::now() + LONG;
    loop {
        if let Some(p) = fx.approvals().pending(task).await.unwrap().pop() {
            return p;
        }
        if Instant::now() >= deadline {
            fx.cleanup();
            panic!("no request; events: {:#?}", summary(&fx.task_events(task)));
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn decide(fx: &Fx, task: &TaskId, decision: UserDecision) {
    let p = pending(fx, task).await;
    fx.approvals()
        .resolve_by_user(task, &p.approval_id, decision, &p.operation_fingerprint)
        .await
        .unwrap();
}

fn repeat(fx: &Fx, task: &TaskId, n: usize) -> String {
    let file = fx.worktree_of(task).join("readme.txt");
    format!("EDIT-REPEAT: {n} {}", file.display())
}

fn edit(fx: &Fx, task: &TaskId) -> String {
    let file = fx.worktree_of(task).join("readme.txt");
    format!("EDIT-PATH: {}", file.display())
}

/// A task whose agent is idle after its first turn, which asked for nothing.
async fn idle_task(fx: &Fx) -> TaskId {
    fx.running_idle("SAY: ready").await.0
}

/// One turn of `text`, whose one request the user denies.
async fn denied_turn(fx: &Fx, task: &TaskId, text: &str) {
    fx.wait_session(task, SessionState::Idle).await;
    fx.svc().prompt(task, text).await.unwrap();
    decide(fx, task, Deny).await;
}

// ---- what was written -------------------------------------------------------------------------

fn of_type<'a>(evs: &'a [EventEnvelope], ty: &str) -> Vec<&'a EventEnvelope> {
    evs.iter().filter(|e| e.event_type.as_str() == ty).collect()
}

fn limit_events(evs: &[EventEnvelope]) -> Vec<&EventEnvelope> {
    of_type(evs, "session.denial_limit_reached")
}

fn resolved_states(evs: &[EventEnvelope]) -> Vec<String> {
    of_type(evs, "approval.resolved")
        .iter()
        .map(|e| e.payload["state"].as_str().unwrap().to_owned())
        .collect()
}

/// The task paused once, from `from`, because `session` reached the limit with these counts.
async fn assert_paused(
    fx: &Fx,
    task: &TaskId,
    session: &SessionId,
    from: &str,
    trip: &str,
    (consecutive, total): (u64, u64),
) {
    fx.wait_task(task, TaskState::Interrupted).await;
    fx.wait_events(task, "the coding session to close", |_| {
        fx.sessions(task)
            .iter()
            .any(|s| s.id == *session && s.state == SessionState::Closed)
    })
    .await;
    let evs = fx.task_events(task);
    let limit = limit_events(&evs);
    assert_eq!(limit.len(), 1, "{:#?}", summary(&evs));
    assert_eq!(limit[0].session_id.as_ref(), Some(session));
    assert_eq!(limit[0].actor.kind.as_str(), "orchestrator");
    assert_eq!(
        limit[0].payload,
        json!({"trip": trip, "consecutive": consecutive, "total": total,
            "limits": {"consecutive": 3, "total": 20}})
    );
    let paused = task_change_to(&evs, "interrupted").unwrap();
    assert_eq!(paused.payload["from"], from);
    assert_eq!(paused.actor.kind.as_str(), "orchestrator");
    assert_eq!(
        paused.payload["interruption"],
        json!({"reason": "denial_limit_reached", "phase": "running", "auto_resume_armed": false})
    );
    assert!(limit[0].seq < paused.seq);
    let closed = evs
        .iter()
        .find(|e| {
            is_session_change(e)
                && e.session_id.as_ref() == Some(session)
                && e.payload["to"] == "closed"
        })
        .unwrap();
    assert_eq!(closed.payload["outcome"], "abandoned");
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// Nothing was recorded and the task still works on.
fn assert_not_tripped(fx: &Fx, task: &TaskId) {
    let evs = fx.task_events(task);
    assert!(limit_events(&evs).is_empty(), "{:#?}", summary(&evs));
    assert!(task_change_to(&evs, "interrupted").is_none());
}

// ---- the limit --------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_denials_pause_the_task() {
    let fx = Fx::new("limit-three").await;
    let (task, session) = fx.running_idle("SAY: ready").await;
    fx.svc()
        .prompt(&task, &repeat(&fx, &task, 3))
        .await
        .unwrap();
    for _ in 0..3 {
        decide(&fx, &task, Deny).await;
    }
    assert_paused(&fx, &task, &session, "running", "consecutive", (3, 3)).await;
    let evs = fx.task_events(&task);
    assert_eq!(resolved_states(&evs), ["denied"; 3]);
    let last = of_type(&evs, "approval.resolved")[2].seq;
    assert!(last < limit_events(&evs)[0].seq);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_denials_do_not_pause() {
    let ended = Count::default();
    let fx = Fx::with("limit-two", with_hooks(hooks(&ended))).await;
    let task = idle_task(&fx).await;
    fx.svc()
        .prompt(&task, &repeat(&fx, &task, 2))
        .await
        .unwrap();
    for n in 1..=2 {
        decide(&fx, &task, Deny).await;
        ended.wait(n).await;
    }
    fx.wait_session(&task, SessionState::Idle).await;
    assert_not_tripped(&fx, &task);
    assert_eq!(fx.state(&task), TaskState::Running);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// The approval between the refusals counts by its place: five refusals with one in the middle
/// are no three in a row, the sixth makes them that.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_approval_in_between_resets() {
    let ended = Count::default();
    let fx = Fx::with("limit-reset", with_hooks(hooks(&ended))).await;
    let (task, session) = fx.running_idle("SAY: ready").await;
    fx.svc()
        .prompt(&task, &repeat(&fx, &task, 6))
        .await
        .unwrap();
    for decision in [Deny, Deny, Approve, Deny, Deny] {
        decide(&fx, &task, decision).await;
    }
    ended.wait(4).await;
    assert_eq!(
        resolved_states(&fx.task_events(&task)),
        ["denied", "denied", "approved", "denied", "denied"]
    );
    assert_not_tripped(&fx, &task);
    decide(&fx, &task, Deny).await;
    assert_paused(&fx, &task, &session, "running", "consecutive", (3, 5)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn twenty_denials_in_total_pause_the_task() {
    let ended = Count::default();
    let fx = Fx::with("limit-total", with_hooks(hooks(&ended))).await;
    let (task, session) = fx.running_idle("SAY: ready").await;
    fx.svc()
        .prompt(&task, &repeat(&fx, &task, 29))
        .await
        .unwrap();
    for _ in 0..9 {
        for decision in [Deny, Deny, Approve] {
            decide(&fx, &task, decision).await;
        }
    }
    decide(&fx, &task, Deny).await;
    ended.wait(19).await;
    assert_not_tripped(&fx, &task);
    decide(&fx, &task, Deny).await;
    assert_paused(&fx, &task, &session, "running", "total", (2, 20)).await;
}

// ---- what counts ------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn policy_denials_count() {
    let fx = Fx::new("limit-policy").await;
    let (task, session) = fx.running_idle("SAY: ready").await;
    let outside = fx.app_data.join("outside.txt");
    let text = format!("EDIT-REPEAT: 3 {}", outside.display());
    fx.svc().prompt(&task, &text).await.unwrap();
    assert_paused(&fx, &task, &session, "running", "consecutive", (3, 3)).await;
    let evs = fx.task_events(&task);
    let resolved = of_type(&evs, "approval.resolved");
    assert_eq!(resolved_states(&evs), ["denied"; 3]);
    assert!(resolved.iter().all(|e| e.actor.kind.as_str() == "policy"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn expiries_count() {
    let opts = Opts {
        acp_ttl: Duration::from_secs(1),
        ..Opts::default()
    };
    let fx = Fx::with("limit-expiry", opts).await;
    let expiry = tokio::spawn(fx.approvals().run_expiry_loop());
    let (task, session) = fx.running_idle("SAY: ready").await;
    fx.svc()
        .prompt(&task, &repeat(&fx, &task, 3))
        .await
        .unwrap();
    assert_paused(&fx, &task, &session, "running", "consecutive", (3, 3)).await;
    assert_eq!(resolved_states(&fx.task_events(&task)), ["expired"; 3]);
    expiry.abort();
}

/// The agent offers no reject option, so each refusal is answered and recorded as `cancelled`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refusal_without_a_reject_option_counts() {
    let fx = Fx::new("limit-no-reject").await;
    let (task, session) = fx.running_idle("SAY: ready").await;
    for _ in 0..3 {
        denied_turn(&fx, &task, "ASK-QUESTION: go on?").await;
    }
    assert_paused(&fx, &task, &session, "running", "consecutive", (3, 3)).await;
    let evs = fx.task_events(&task);
    assert_eq!(resolved_states(&evs), ["cancelled"; 3]);
    for e in of_type(&evs, "approval.resolved") {
        assert_eq!(e.payload["refusal"], "denied");
    }
}

/// A stopped turn cancels its request; that is no refusal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stopped_turn_is_not_a_refusal() {
    let ended = Count::default();
    let fx = Fx::with("limit-stop", with_hooks(hooks(&ended))).await;
    let (task, session) = fx.running_idle("SAY: ready").await;
    let text = edit(&fx, &task);
    for _ in 0..2 {
        denied_turn(&fx, &task, &text).await;
    }
    fx.wait_session(&task, SessionState::Idle).await;
    fx.svc().prompt(&task, &text).await.unwrap();
    pending(&fx, &task).await;
    fx.svc().stop_turn(&task).await.unwrap();
    fx.wait_session(&task, SessionState::Idle).await;
    ended.wait(2).await;
    assert_eq!(
        resolved_states(&fx.task_events(&task)),
        ["denied", "denied", "cancelled"]
    );
    assert_not_tripped(&fx, &task);
    denied_turn(&fx, &task, &text).await;
    assert_paused(&fx, &task, &session, "running", "consecutive", (3, 3)).await;
}

/// The reviewer's requests are denied by the policy; its rounds have their own time limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reviewer_denials_are_ignored() {
    let ended = Count::default();
    let hooks = TaskTestHooks {
        // The objective reaches both agents; only the reviewer follows it.
        edit_launch: Some(Arc::new(|cfg: &mut SessionConfig| {
            if cfg.role != SessionRole::Review {
                cfg.command.args = vec!["--scenario".into(), "echo".into()];
            }
        })),
        ..hooks(&ended)
    };
    let fx = Fx::with("limit-reviewer", with_hooks(hooks)).await;
    fx.write_checks(&[check_def("unit", &["exit", "0"])]);
    let (task, _) = fx.running_idle("Fix it\nEDIT-REPEAT: 4 readme.txt").await;
    fx.svc().implementation_done(&task, None).await.unwrap();
    fx.wait_review_settled(&task).await;
    ended.wait(4).await;
    let evs = fx.task_events(&task);
    assert_eq!(resolved_states(&evs), ["denied"; 4]);
    assert_not_tripped(&fx, &task);
    assert_eq!(fx.state(&task), TaskState::Review);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resume_starts_at_zero() {
    let ended = Count::default();
    let fx = Fx::with("limit-resume", with_hooks(hooks(&ended))).await;
    let (task, first) = fx.running_idle("SAY: ready").await;
    let text = edit(&fx, &task);
    for _ in 0..3 {
        denied_turn(&fx, &task, &text).await;
    }
    fx.wait_task(&task, TaskState::Interrupted).await;
    ended.wait(3).await;
    fx.svc().resume(&task).await.unwrap();
    fx.wait_task(&task, TaskState::Running).await;
    let prompted = |evs: &[EventEnvelope]| prompts(evs).len() == 5;
    fx.wait_events(&task, "the first prompt after the resume", prompted)
        .await;
    for _ in 0..2 {
        denied_turn(&fx, &task, &text).await;
    }
    ended.wait(5).await;
    let second = fx.wait_session(&task, SessionState::Idle).await;
    assert_ne!(first, second);
    assert_eq!(fx.state(&task), TaskState::Running);
    assert_eq!(limit_events(&fx.task_events(&task)).len(), 1);
    denied_turn(&fx, &task, &text).await;
    fx.wait_task(&task, TaskState::Interrupted).await;
    let evs = fx.task_events(&task);
    let limits = limit_events(&evs);
    assert_eq!(limits.len(), 2);
    assert_eq!(limits[1].session_id.as_ref(), Some(&second));
    assert_eq!(limits[1].payload["total"], 3);
    ended.wait(6).await;
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

// ---- races ------------------------------------------------------------------------------------

/// The agent sends its next request right after the third refusal, and one more after every
/// answer, `cancelled` included: the open request is cancelled by the orchestrator and none of
/// the later ones is recorded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn next_request_before_the_pause() {
    let (gate, hold) = Gate::from(3);
    let fx = Fx::with(
        "limit-next-request",
        with_hooks(TaskTestHooks {
            refusal_before_lock: Some(hold),
            ..TaskTestHooks::default()
        }),
    )
    .await;
    let (task, session) = fx.running_idle("SAY: ready").await;
    fx.svc()
        .prompt(&task, &repeat(&fx, &task, 50))
        .await
        .unwrap();
    for _ in 0..3 {
        decide(&fx, &task, Deny).await;
    }
    gate.reached().await;
    let fourth = pending(&fx, &task).await;
    assert_eq!(fx.state(&task), TaskState::AwaitingApproval);
    gate.release.notify_one();
    let paused_from = "awaiting_approval";
    assert_paused(&fx, &task, &session, paused_from, "consecutive", (3, 3)).await;
    let evs = fx.task_events(&task);
    assert_eq!(of_type(&evs, "approval.requested").len(), 4);
    let last = of_type(&evs, "approval.resolved").pop().unwrap();
    assert_eq!(last.payload["approval_id"], fourth.approval_id.as_str());
    assert_eq!(last.payload["state"], "cancelled");
    assert!(last.payload.get("refusal").is_none());
    assert_eq!(last.actor.kind.as_str(), "orchestrator");
}

/// The agent asks again (T12, without the task lock) while the pause of a `running` task is on
/// its way: before the pause looked at the task, then after.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_retries_when_the_state_flips() {
    for planned in [false, true] {
        let (gate, hold) = Gate::from(1);
        let mut hooks = TaskTestHooks::default();
        if planned {
            hooks.phase_exit_after_plan = Some(hold);
        } else {
            hooks.refusal_before_pause = Some(hold);
        }
        let fx = Fx::with("limit-flip", with_hooks(hooks)).await;
        let (task, session) = fx.running_idle("SAY: ready").await;
        let text = edit(&fx, &task);
        for _ in 0..3 {
            denied_turn(&fx, &task, &text).await;
        }
        gate.reached().await;
        fx.wait_session(&task, SessionState::Idle).await;
        assert_eq!(fx.state(&task), TaskState::Running);
        fx.svc()
            .prompt_without_task_lock(&task, &text)
            .await
            .unwrap();
        fx.wait_task(&task, TaskState::AwaitingApproval).await;
        // The one that is held, and the retry.
        gate.release.notify_one();
        gate.reached().await;
        gate.release.notify_one();
        let from = "awaiting_approval";
        assert_paused(&fx, &task, &session, from, "consecutive", (3, 3)).await;
    }
}

/// The task moves before each of the three attempts. The agent then waits for the user on a
/// request the failed pause must not cancel, and the next refusal pauses the task without a
/// second event.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn after_three_attempts_a_pending_request_is_left_alone() {
    let ended = Count::default();
    let (pause, hold_pause) = Gate::from(1);
    let (refusal, hold_refusal) = Gate::from(4);
    let fx = Fx::with(
        "limit-attempts",
        with_hooks(TaskTestHooks {
            refusal_before_lock: Some(hold_refusal),
            refusal_before_pause: Some(hold_pause),
            ..hooks(&ended)
        }),
    )
    .await;
    let (task, session) = fx.running_idle("SAY: ready").await;
    let text = edit(&fx, &task);
    for _ in 0..3 {
        denied_turn(&fx, &task, &text).await;
    }
    let ask = || async {
        fx.wait_session(&task, SessionState::Idle).await;
        fx.svc()
            .prompt_without_task_lock(&task, &text)
            .await
            .unwrap();
        pending(&fx, &task).await
    };
    pause.reached().await;
    ask().await;
    pause.release.notify_one();
    pause.reached().await;
    decide(&fx, &task, Deny).await;
    refusal.reached().await;
    pause.release.notify_one();
    pause.reached().await;
    let open = ask().await;
    pause.release.notify_one();
    ended.wait(3).await;

    assert_eq!(fx.state(&task), TaskState::AwaitingApproval);
    assert_eq!(pending(&fx, &task).await.approval_id, open.approval_id);
    let evs = fx.task_events(&task);
    assert_eq!(limit_events(&evs).len(), 1);

    refusal.release.notify_one();
    pause.reached().await;
    pause.release.notify_one();
    let from = "awaiting_approval";
    assert_paused(&fx, &task, &session, from, "consecutive", (3, 3)).await;
    let evs = fx.task_events(&task);
    let last = of_type(&evs, "approval.resolved").pop().unwrap();
    assert_eq!(last.payload["approval_id"], open.approval_id.as_str());
    assert_eq!(last.actor.kind.as_str(), "orchestrator");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn user_cancel_wins() {
    let ended = Count::default();
    let (gate, hold) = Gate::from(3);
    let fx = Fx::with(
        "limit-cancel",
        with_hooks(TaskTestHooks {
            refusal_before_lock: Some(hold),
            ..hooks(&ended)
        }),
    )
    .await;
    let task = idle_task(&fx).await;
    let text = edit(&fx, &task);
    for _ in 0..3 {
        denied_turn(&fx, &task, &text).await;
    }
    gate.reached().await;
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    let last = fx.task_events(&task).last().unwrap().seq;
    gate.release.notify_one();
    ended.wait(3).await;
    assert_not_tripped(&fx, &task);
    assert_eq!(fx.task_events(&task).last().unwrap().seq, last);
    assert_eq!(fx.state(&task), TaskState::Cancelled);
    assert_replays(&fx.store);
}

/// "Done" was clicked before the third refusal was handled: the session is still open, but the
/// task no longer waits for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_task_that_moved_on_is_left_alone() {
    let ended = Count::default();
    let (gate, hold) = Gate::from(3);
    let fx = Fx::with(
        "limit-done",
        with_hooks(TaskTestHooks {
            refusal_before_lock: Some(hold),
            ..hooks(&ended)
        }),
    )
    .await;
    let (task, session) = fx.running_idle("SAY: ready").await;
    let text = edit(&fx, &task);
    for _ in 0..3 {
        denied_turn(&fx, &task, &text).await;
    }
    gate.reached().await;
    fx.wait_session(&task, SessionState::Idle).await;
    fx.svc().implementation_done(&task, None).await.unwrap();
    assert_eq!(fx.state(&task), TaskState::Verifying);
    gate.release.notify_one();
    ended.wait(3).await;
    assert_not_tripped(&fx, &task);
    let row = fx.sessions(&task).pop().unwrap();
    assert_eq!((row.id, row.state), (session, SessionState::Idle));
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

/// The third refusal is handled only once the task waits for the user's answer to a push:
/// `awaiting_approval` again, but it returns to `pr`, not to the agent's work.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_push_that_waits_for_its_approval_is_left_alone() {
    let ended = Count::default();
    let (gate, hold) = Gate::from(3);
    let fx = Fx::with(
        "limit-push",
        with_hooks(TaskTestHooks {
            refusal_before_lock: Some(hold),
            ..hooks(&ended)
        }),
    )
    .await;
    let (task, session) = fx.running_idle("SAY: ready").await;
    let text = edit(&fx, &task);
    for _ in 0..3 {
        denied_turn(&fx, &task, &text).await;
    }
    gate.reached().await;
    fx.wait_session(&task, SessionState::Idle).await;
    let fx = PrFx::of(fx, task.clone());
    fx.running_to_pr();
    let pushed = EffectOutcome::Succeeded {
        result: json!({ "remote_sha": sha(1) }),
    };
    let push = fx.start(OperationKind::GitPush, fx.push_target(&sha(1)), pushed);
    fx.wait_task(&task, TaskState::AwaitingApproval).await;
    let (_, back_to) = fx.store.task(&task).unwrap().unwrap().awaiting.unwrap();
    assert_eq!(back_to, ApprovalReturnState::Pr);
    let row = fx.sessions(&task).pop().unwrap();
    assert_eq!((row.id, row.state), (session, SessionState::Idle));

    gate.release.notify_one();
    ended.wait(3).await;
    assert_not_tripped(&fx, &task);
    assert_eq!(fx.state(), TaskState::AwaitingApproval);
    fx.decide(Approve).await;
    push.await.unwrap().unwrap();
    assert_eq!(fx.state(), TaskState::Pr);
    fx.svc().cancel(&task).await.unwrap();
    fx.no_process_left().await;
    assert_replays(&fx.store);
}

// ---- failed writes ----------------------------------------------------------------------------

/// Refuses the event of the limit, or the pause it leads to, while the flag is set.
struct FailLimit {
    inner: ContractProjector,
    event: Arc<AtomicBool>,
    pause: Arc<AtomicBool>,
}

impl Projector for FailLimit {
    fn apply(
        &self,
        tx: &rusqlite::Transaction<'_>,
        event: &EventEnvelope,
        body: &EventBody,
    ) -> Result<(), String> {
        let fail = match body {
            EventBody::SessionDenialLimitReached(_) => self.event.load(Ordering::SeqCst),
            EventBody::TaskStateChanged(p) => {
                self.pause.load(Ordering::SeqCst)
                    && p.interruption
                        .as_ref()
                        .is_some_and(|i| i.reason == InterruptionReason::DenialLimitReached)
            }
            _ => false,
        };
        if fail {
            return Err("injected failure".into());
        }
        self.inner.apply(tx, event, body)
    }
}

fn failing(event: &Arc<AtomicBool>, pause: &Arc<AtomicBool>, hooks: TaskTestHooks) -> Opts {
    Opts {
        projector: Some(Box::new(FailLimit {
            inner: ContractProjector::new().unwrap(),
            event: event.clone(),
            pause: pause.clone(),
        })),
        ..with_hooks(hooks)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_event_that_was_not_written_is_tried_at_the_next_refusal() {
    let ended = Count::default();
    let event = Arc::new(AtomicBool::new(true));
    let opts = failing(&event, &Arc::default(), hooks(&ended));
    let fx = Fx::with("limit-event-fails", opts).await;
    let (task, session) = fx.running_idle("SAY: ready").await;
    let text = edit(&fx, &task);
    for _ in 0..3 {
        denied_turn(&fx, &task, &text).await;
    }
    ended.wait(3).await;
    assert_not_tripped(&fx, &task);
    assert_eq!(fx.state(&task), TaskState::Running);
    event.store(false, Ordering::SeqCst);
    denied_turn(&fx, &task, &text).await;
    assert_paused(&fx, &task, &session, "running", "consecutive", (4, 4)).await;
}

/// The pause fails three times: the agent's turn is cancelled, and the next refusal pauses the
/// task without a second event.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_pause_stops_the_agent() {
    let (ended, attempts) = (Count::default(), Count::default());
    let (gate, hold) = Gate::from(3);
    let pause = Arc::new(AtomicBool::new(true));
    let opts = failing(
        &Arc::default(),
        &pause,
        TaskTestHooks {
            refusal_before_lock: Some(hold),
            refusal_before_pause: Some(attempts.hook()),
            ..hooks(&ended)
        },
    );
    let fx = Fx::with("limit-pause-fails", opts).await;
    let (task, session) = fx.running_idle("SAY: ready").await;
    let text = edit(&fx, &task);
    for _ in 0..3 {
        denied_turn(&fx, &task, &text).await;
    }
    gate.reached().await;
    fx.wait_session(&task, SessionState::Idle).await;
    fx.svc().prompt(&task, "TICKS: 5000 100").await.unwrap();
    fx.wait_session(&task, SessionState::Active).await;
    gate.release.notify_one();
    ended.wait(3).await;
    fx.wait_session(&task, SessionState::Idle).await;
    let evs = fx.task_events(&task);
    let ticks = evs.iter().rfind(|e| is_session_change(e)).unwrap();
    assert_eq!(ticks.payload["stop_reason"], "cancelled");
    assert_eq!(attempts.get(), 3);
    assert_eq!(limit_events(&evs).len(), 1);
    assert_eq!(fx.state(&task), TaskState::Running);

    pause.store(false, Ordering::SeqCst);
    gate.release.notify_one();
    denied_turn(&fx, &task, &text).await;
    assert_paused(&fx, &task, &session, "running", "consecutive", (3, 3)).await;
}

// ---- wiring -----------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_watch_does_not_keep_the_service_alive() {
    let fx = Fx::new("limit-weak").await;
    let before = Arc::strong_count(&fx.store);
    let other = fx.build(TaskTestHooks::default());
    assert!(fx.approvals().has_refusal_observer());
    *fx.approvals.lock().unwrap() = None;
    assert!(Arc::strong_count(&fx.store) > before);
    drop(other);
    assert_eq!(Arc::strong_count(&fx.store), before);
}
