//! P3-12 §6 PR 2: the Antigravity conditions the orchestrator enforces at run time, against the
//! mock agent's `agy-like` scenario (`agentInfo.name` "Antigravity ACP Server"). The first part
//! drives a `SessionRuntime`, the second a `TaskService` over a real repository. What the agent
//! received is read from the mock's `--record` file, never from AgentDock's own events.

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use agentdock_acp::{AdapterConfig, CloseReason, Launch, StopReason};
use agentdock_core::redact::Redactor;
use agentdock_core::{
    AdapterId, AuthorityId, EventEnvelope, ProjectId, SessionId, SessionOutcome, SessionState,
    TaskId, TaskState,
};
use agentdock_integrations::git::Git;
use agentdock_integrations::worktree::WorktreeManager;
use agentdock_orchestrator::checks::CheckService;
use agentdock_orchestrator::{
    ApprovalService, DispatchRefusal, NewTask, OrchestratorError, PermissionHandler,
    ProjectServices, ProjectUnavailable, PromptOrigin, PublishService, SessionConfig,
    SessionRuntime, SystemClock, TaskDeps, TaskError, TaskService, TaskSettings, TaskTestHooks,
    TrustGate, UserDecision, DEFAULT_ACP_TTL,
};
use agentdock_policy::path_scope::WorkspaceScope;
use agentdock_policy::trust::TrustStatus;
use agentdock_store::{ArtifactStore, OpenOptions, Store};
use common::*;
use serde_json::Value;
use tokio::sync::{watch, Notify};

const LONG: Duration = Duration::from_secs(180);
const AGY: &str = "antigravity";

// ---- what the agent received, what AgentDock logged -----------------------------------------

/// The requests the mock received, as `<method>` or `session/set_mode <mode>`.
fn received(record: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(record).unwrap_or_default();
    text.lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .map(|m| match m["method"].as_str().unwrap() {
            "session/set_mode" => format!("session/set_mode {}", m["params"]["modeId"]),
            other => other.to_owned(),
        })
        .collect()
}

const SET_DEFAULT: &str = "session/set_mode \"default\"";

fn count(calls: &[String], call: &str) -> usize {
    calls.iter().filter(|c| *c == call).count()
}

/// Every WARN line of this process, as `message key=value ...` (no `tracing-subscriber` in
/// `Cargo.lock`).
fn warnings() -> &'static Mutex<Vec<String>> {
    static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static ONCE: OnceLock<()> = OnceLock::new();
    struct Capture;
    struct Fields(String);
    impl tracing::field::Visit for Fields {
        fn record_debug(&mut self, field: &tracing::field::Field, v: &dyn std::fmt::Debug) {
            self.0.push_str(&format!("{}={v:?} ", field.name()));
        }
    }
    impl tracing::Subscriber for Capture {
        fn enabled(&self, m: &tracing::Metadata<'_>) -> bool {
            *m.level() <= tracing::Level::WARN
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            let mut fields = Fields(String::new());
            event.record(&mut fields);
            LINES.lock().unwrap().push(fields.0);
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }
    ONCE.get_or_init(|| tracing::subscriber::set_global_default(Capture).unwrap());
    &LINES
}

/// The log lines of `session` that name a mode.
fn mode_warnings(session: &SessionId) -> Vec<String> {
    let lines = warnings().lock().unwrap();
    let of_session = |l: &&String| l.contains(session.as_str()) && l.contains("mode=");
    lines.iter().filter(of_session).cloned().collect()
}

// ---- one session ------------------------------------------------------------------------------

struct Session {
    env: Env,
    record: PathBuf,
    sid: SessionId,
    rt: Result<SessionRuntime, OrchestratorError>,
}

/// Launches `agy-like` with `--arg <arg>` as adapter `id`.
async fn launch_as(
    tag: &str,
    id: &str,
    arg: Option<&str>,
    handler: impl FnOnce(&Env) -> Arc<dyn PermissionHandler>,
    edit: impl FnOnce(&mut SessionConfig),
) -> Session {
    warnings();
    let env = Env::new(tag);
    let record = env.dir.path().join("received.ndjson");
    let mut extra = vec!["--record", record.to_str().unwrap()];
    if let Some(arg) = arg {
        extra.extend(["--arg", arg]);
    }
    let mut cfg = env.config(mock_agent(), "agy-like", &extra);
    cfg.adapter_id = AdapterId::parse(id).unwrap();
    // `hold` leaves `session/set_mode` unanswered for as long as the test takes.
    cfg.timeouts.new_session = LONG;
    edit(&mut cfg);
    let sid = cfg.session_id.clone();
    let (_abort_tx, abort) = watch::channel(false);
    let handler = handler(&env);
    let rt = SessionRuntime::launch(
        Arc::clone(&env.store),
        Arc::clone(&env.artifacts),
        cfg,
        handler,
        abort,
    )
    .await;
    Session {
        env,
        record,
        sid,
        rt,
    }
}

fn passive(env: &Env) -> Arc<dyn PermissionHandler> {
    FakeHandler::new(Mode::Passive, &env.store)
}

async fn launch_agy(tag: &str, arg: &str) -> Session {
    launch_as(tag, AGY, Some(arg), passive, |_| {}).await
}

impl Session {
    fn rt(&self) -> &SessionRuntime {
        self.rt.as_ref().expect("launched")
    }

    fn received(&self) -> Vec<String> {
        received(&self.record)
    }

    async fn prompt(&self, text: &str) -> Result<StopReason, OrchestratorError> {
        let turn = self.rt().prompt(text, PromptOrigin::User);
        tokio::time::timeout(LONG, turn)
            .await
            .expect("the turn ended")
            .map(|(_, stop)| stop)
    }

    fn failure(&self) -> Value {
        let evs = self.env.events();
        let last = last_transition(&of_session(&evs, &self.sid));
        assert_eq!(last.payload["to"], "failed", "{}", last.payload);
        last.payload["error"].clone()
    }

    /// `permission_mode.value` of every `session.config_reported`.
    fn modes(&self) -> Vec<String> {
        let evs = self.env.events();
        of_session(&evs, &self.sid)
            .iter()
            .filter(|e| e.event_type.as_str() == "session.config_reported")
            .map(|e| {
                e.payload["permission_mode"]["value"]
                    .as_str()
                    .unwrap()
                    .into()
            })
            .collect()
    }

    async fn close(self) {
        self.rt().shutdown(SessionOutcome::Cancelled).await.unwrap();
        assert_replays(&self.env.store);
    }

    async fn wait(&self, what: &str, done: impl Fn(&Session) -> bool) {
        let deadline = Instant::now() + LONG;
        while !done(self) {
            assert!(Instant::now() < deadline, "never saw {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn old_or_unknown_version_refused() {
    for (id, arg) in [
        (AGY, Some("1.5.29")),
        (AGY, Some("1.5")),
        (AGY, None),
        ("antigravity-2", Some("1.5.29")),
    ] {
        let s = launch_as("agy-version", id, arg, passive, |_| {}).await;
        assert!(
            matches!(&s.rt, Err(OrchestratorError::LaunchFailed(m)) if m.contains("1.5.30")),
            "{id} {arg:?}: {:?}",
            s.rt
        );
        assert_eq!(s.failure()["code"], "agent_version_unsupported");
        assert_eq!(s.received(), ["initialize"], "{id} {arg:?}");
        assert_replays(&s.env.store);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn custom_adapter_running_agy_gets_same_rules() {
    let custom = launch_as("agy-custom", "my-agent", Some("1.6.2"), passive, |_| {}).await;
    assert!(custom.rt.is_err());
    assert_eq!(custom.failure()["code"], "agent_requires_builtin_entry");
    assert_eq!(custom.received(), ["initialize"]);

    let second = launch_as(
        "agy-second",
        "antigravity-2",
        Some("1.5.30"),
        passive,
        |_| {},
    )
    .await;
    assert_eq!(second.modes(), ["default"]);
    assert_eq!(
        second.received(),
        ["initialize", "session/new", SET_DEFAULT]
    );
    second.close().await;
}

/// The mode is forced by the adapter id, also when the launch config asks for none or another.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn auto_mode_switched_to_default() {
    for configured in [None, Some("auto"), Some("default")] {
        let s = launch_as("agy-auto", AGY, Some("1.5.30"), passive, |cfg| {
            cfg.permission_mode = configured.map(str::to_owned);
        })
        .await;
        s.prompt("SAY: hi").await.unwrap();
        assert_eq!(
            s.received(),
            ["initialize", "session/new", SET_DEFAULT, "session/prompt"],
            "{configured:?}"
        );
        let warned = mode_warnings(&s.sid);
        assert_eq!(warned.len(), 1, "{warned:?}");
        assert!(
            warned[0].contains(r#"mode="auto""#) && warned[0].contains("adapter_id=antigravity"),
            "{warned:?}"
        );
        assert_eq!(s.modes(), ["default"]);
        s.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mid_session_auto_is_reset() {
    let s = launch_agy("agy-drift", "1.5.30;start=default").await;
    assert!(mode_warnings(&s.sid).is_empty());
    assert_eq!(
        s.prompt("DRIFT: 1\nSAY: done").await.unwrap(),
        StopReason::EndTurn
    );
    s.wait("the default mode again", |s| s.modes().len() == 3)
        .await;
    assert_eq!(s.modes(), ["default", "auto", "default"]);
    assert_eq!(
        s.received(),
        [
            "initialize",
            "session/new",
            SET_DEFAULT,
            "session/prompt",
            SET_DEFAULT
        ],
        "one reset, and no session/cancel"
    );
    let warned = mode_warnings(&s.sid);
    assert_eq!(warned.len(), 1, "{warned:?}");
    assert!(warned[0].contains(r#"mode="auto""#), "{warned:?}");
    assert_eq!(s.prompt("SAY: more").await.unwrap(), StopReason::EndTurn);
    s.close().await;
}

/// A prompt that arrives while the agent is in another mode waits for the reset.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prompt_waits_for_the_reset_between_turns() {
    let s = launch_agy("agy-idle", "1.5.30;start=default;reset=slow").await;
    s.prompt("SAY: one\nDRIFT-AFTER: 1").await.unwrap();
    s.wait("the reset request", |s| {
        count(&s.received(), SET_DEFAULT) == 2
    })
    .await;
    assert_eq!(s.modes(), ["default", "auto"], "the reset is unanswered");
    assert_eq!(s.prompt("SAY: two").await.unwrap(), StopReason::EndTurn);
    let evs = s.env.events();
    let ses = of_session(&evs, &s.sid);
    let seq = |f: &dyn Fn(&EventEnvelope) -> bool| {
        ses.iter().filter(|e| f(e)).map(|e| e.seq).max().unwrap()
    };
    let back = seq(&|e| e.payload["permission_mode"]["value"] == "default");
    let second = seq(&|e| e.event_type.as_str() == "session.prompt_submitted");
    assert!(back < second, "the prompt came before the mode was back");
    s.close().await;
}

/// The cap (three resets), and a reset the agent refuses; in and between turns.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repeated_mode_switch_fails_session() {
    for (arg, text, resets) in [
        ("1.5.30;start=default", "DRIFT: 4\nSAY: x", 3),
        (
            "1.5.30;start=default;reset=refuse",
            "DRIFT: 1\nTICKS: 100 100",
            1,
        ),
        ("1.5.30;start=default", "SAY: x\nDRIFT-AFTER: 4", 3),
    ] {
        let s = launch_agy("agy-repeat", arg).await;
        let turn = s.prompt(text).await;
        let between = text.contains("AFTER");
        assert_eq!(turn.is_ok(), between, "{text}: {turn:?}");
        let mut closed = s.rt().unexpected_close();
        let reason = tokio::time::timeout(LONG, closed.wait_for(Option::is_some))
            .await
            .expect("the session ended")
            .unwrap()
            .clone();
        assert!(matches!(reason, Some(CloseReason::ProtocolError(_))));
        assert_eq!(s.failure()["code"], "agent_mode_reset_failed", "{text}");
        assert!(matches!(
            s.prompt("SAY: more").await,
            Err(OrchestratorError::Closed)
        ));
        let calls = s.received();
        assert_eq!(count(&calls, SET_DEFAULT), 1 + resets, "{calls:?}");
        assert_eq!(count(&calls, "session/prompt"), 1, "{calls:?}");
        let _ = s.rt().shutdown(SessionOutcome::Failed).await;
        assert_replays(&s.env.store);
    }
}

/// The same switch reported a second time by the `mode` option, right before the reset is
/// answered, is not another switch: three of them fit in the cap of three.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn switch_reported_twice_counts_once() {
    let s = launch_agy("agy-mirror", "1.5.30;start=default;mirror=option").await;
    s.prompt("DRIFT: 3\nSAY: done").await.unwrap();
    assert_eq!(s.prompt("SAY: more").await.unwrap(), StopReason::EndTurn);
    assert_eq!(mode_warnings(&s.sid).len(), 3);
    s.close().await;
}

/// Also a prompt that has not reached the event loop yet (here: queued behind the first one).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn withdrawn_prompts_never_reach_the_agent() {
    let dir = TempDir::new("agy-withdraw");
    let hold = dir.path().join("hold");
    let arg = format!("1.5.30;start=default;hold={}", hold.display());
    let s = launch_agy("agy-withdraw", &arg).await;
    s.prompt("SAY: one\nDRIFT-AFTER: 1").await.unwrap();
    s.wait("the reset request", |s| {
        count(&s.received(), SET_DEFAULT) == 2
    })
    .await;
    let withdraw = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(s.rt().prompt_waiting());
        s.rt().withdraw_waiting().await.unwrap();
    };
    let (a, b, ()) = tokio::join!(s.prompt("SAY: a"), s.prompt("SAY: b"), withdraw);
    for refused in [a, b] {
        assert!(
            matches!(refused, Err(OrchestratorError::Withdrawn)),
            "{refused:?}"
        );
    }
    assert!(!s.rt().prompt_waiting());
    std::fs::write(&hold, "").unwrap();
    assert_eq!(s.prompt("SAY: c").await.unwrap(), StopReason::EndTurn);
    assert_eq!(count(&s.received(), "session/prompt"), 2);
    s.close().await;
}

/// The turn that runs while the withdrawn prompt waits behind it is not the withdrawn one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn withdrawing_a_prompt_leaves_the_running_turn_alone() {
    let s = launch_agy("agy-behind", "1.5.30;start=default").await;
    let behind = async {
        s.wait("the first turn", |s| {
            !s.rt().prompt_waiting() && s.env.session_state(&s.sid) == SessionState::Active
        })
        .await;
        let withdraw = async {
            assert!(s.rt().withdraw_waiting().await.unwrap());
            assert!(!s.rt().prompt_waiting());
            assert_eq!(s.env.session_state(&s.sid), SessionState::Active);
        };
        tokio::join!(s.prompt("SAY: behind"), withdraw).0
    };
    let (running, behind) = tokio::join!(s.prompt("TICKS: 20 100"), behind);
    assert_eq!(running.unwrap(), StopReason::EndTurn);
    assert!(
        matches!(behind, Err(OrchestratorError::Withdrawn)),
        "{behind:?}"
    );
    let calls = s.received();
    assert_eq!(count(&calls, "session/cancel"), 0, "{calls:?}");
    assert_eq!(count(&calls, "session/prompt"), 1, "{calls:?}");
    s.close().await;
}

/// The reset is refused while an approval waits: it is cancelled before the session fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn refused_reset_closes_the_pending_approval() {
    let service = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&service);
    let s = launch_as(
        "agy-pending",
        AGY,
        Some("1.5.30;start=default;reset=refuse"),
        |env| {
            let svc = Arc::new(ApprovalService::new(
                Arc::clone(&env.store),
                env.dir.path().join("policy.json"),
                Arc::new(SystemClock),
                DEFAULT_ACP_TTL,
            ));
            *slot.lock().unwrap() = Some(Arc::clone(&svc));
            svc
        },
        |_| {},
    )
    .await;
    let svc = service.lock().unwrap().take().unwrap();
    s.env.set_running();
    let when = s.env.dir.path().join("drift now");
    let text = format!("REVIEW: call approved\nDRIFT-WHEN: {}", when.display());
    let drift = async {
        let deadline = Instant::now() + LONG;
        while svc.pending(&s.env.task).await.unwrap().is_empty() {
            assert!(Instant::now() < deadline, "no pending approval");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        std::fs::write(&when, "").unwrap();
    };
    let (turn, ()) = tokio::join!(s.prompt(&text), drift);
    assert!(matches!(turn, Err(OrchestratorError::Closed)), "{turn:?}");
    assert_eq!(s.failure()["code"], "agent_mode_reset_failed");
    assert!(svc.pending(&s.env.task).await.unwrap().is_empty());
    let evs = s.env.events();
    let resolved: Vec<_> = evs
        .iter()
        .filter(|e| e.event_type.as_str() == "approval.resolved")
        .map(|e| (e.actor.kind.as_str(), e.payload["state"].as_str().unwrap()))
        .collect();
    assert_eq!(resolved, [("orchestrator", "cancelled")]);
    let task = s.env.store.task(&s.env.task).unwrap().unwrap();
    assert_eq!(task.state, TaskState::Interrupted);
    let _ = s.rt().shutdown(SessionOutcome::Failed).await;
    assert_replays(&s.env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn other_adapters_keep_their_mode() {
    let env = Env::new("agy-others");
    let mut cfg = env.config(mock_agent(), "modes", &[]);
    cfg.permission_mode = Some("ask".into());
    let (_abort_tx, abort) = watch::channel(false);
    let (store, artifacts) = (Arc::clone(&env.store), Arc::clone(&env.artifacts));
    let handler = passive(&env);
    let rt = SessionRuntime::launch(store, artifacts, cfg, handler, abort)
        .await
        .unwrap();
    // `modes` reports `code` in the first prompt and answers the set requests it got.
    for _ in 0..2 {
        rt.prompt("x", PromptOrigin::User).await.unwrap();
    }
    let evs = env.events();
    let text = delta_text(&of_session(&evs, rt.session_id()));
    assert_eq!(text, "set-calls: set_mode askset-calls: set_mode ask");
    rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
}

/// The self-review reaches the card as text and decides nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn autoreview_is_not_approval() {
    for (prompt, want) in [
        ("REVIEW: call approved", Some("approved")),
        ("REVIEW: request approved", Some("approved")),
        ("SAY: none", None),
    ] {
        let service = Arc::new(Mutex::new(None));
        let slot = Arc::clone(&service);
        let s = launch_as(
            "agy-review",
            AGY,
            Some("1.5.30"),
            |env| {
                let svc = Arc::new(ApprovalService::new(
                    Arc::clone(&env.store),
                    env.dir.path().join("policy.json"),
                    Arc::new(SystemClock),
                    DEFAULT_ACP_TTL,
                ));
                *slot.lock().unwrap() = Some(Arc::clone(&svc));
                svc
            },
            |_| {},
        )
        .await;
        let svc = service.lock().unwrap().take().unwrap();
        s.env.set_running();
        let Some(want) = want else {
            s.prompt(prompt).await.unwrap();
            assert!(svc.pending(&s.env.task).await.unwrap().is_empty());
            s.close().await;
            continue;
        };
        let turn = async { s.prompt(prompt).await.unwrap() };
        let decide = async {
            let deadline = Instant::now() + LONG;
            let card = loop {
                if let Some(p) = svc.pending(&s.env.task).await.unwrap().pop() {
                    break p;
                }
                assert!(Instant::now() < deadline, "no pending approval");
                tokio::time::sleep(Duration::from_millis(20)).await;
            };
            assert_eq!(card.agent_review.as_deref(), Some(want));
            tokio::time::sleep(Duration::from_millis(500)).await;
            let still = svc.pending(&s.env.task).await.unwrap();
            assert_eq!(still, std::slice::from_ref(&card), "it waits for the user");
            svc.resolve_by_user(
                &s.env.task,
                &card.approval_id,
                UserDecision::Approve,
                &card.operation_fingerprint,
            )
            .await
            .unwrap();
        };
        let (stop, ()) = tokio::join!(turn, decide);
        assert_eq!(stop, StopReason::EndTurn);
        let evs = s.env.events();
        let resolved: Vec<_> = evs
            .iter()
            .filter(|e| e.event_type.as_str() == "approval.resolved")
            .map(|e| e.actor.kind.as_str())
            .collect();
        assert_eq!(resolved, ["user"], "{prompt}");
        s.close().await;
    }
}

/// The gate of `SessionConfig` stops the orchestrator's prompts, never the user's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dispatch_gate_spares_user_prompts() {
    let s = launch_as("agy-gate", AGY, Some("1.5.30"), passive, |cfg| {
        cfg.dispatch_gate = Some(Arc::new(|| Err(DispatchRefusal::TermsUnconfirmed)));
    })
    .await;
    for origin in [PromptOrigin::Orchestrator, PromptOrigin::Handoff] {
        let refused = s.rt().prompt("SAY: x", origin).await.unwrap_err();
        assert!(
            matches!(
                refused,
                OrchestratorError::DispatchRefused(DispatchRefusal::TermsUnconfirmed)
            ),
            "{refused:?}"
        );
    }
    assert_eq!(count(&s.received(), "session/prompt"), 0);
    assert_eq!(s.env.session_state(&s.sid), SessionState::Idle);
    s.prompt("SAY: x").await.unwrap();
    assert_eq!(count(&s.received(), "session/prompt"), 1);
    s.close().await;
}

/// The promise `implementation_done` relies on: a prompt waits until its S05 is committed, so
/// whoever sees none waiting and *then* an idle session knows that no turn can still start. The
/// dispatch gate holds the event loop right before that write.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prompt_waits_until_its_turn_is_written() {
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (open, opened) = std::sync::mpsc::channel::<()>();
    let opened = Mutex::new(opened);
    let s = launch_as("agy-s05", AGY, Some("1.5.30"), passive, |cfg| {
        cfg.dispatch_gate = Some(Arc::new(move || {
            entered_tx.send(()).unwrap();
            opened.lock().unwrap().recv_timeout(LONG).unwrap();
            Ok(())
        }));
    })
    .await;
    let look = async {
        tokio::task::block_in_place(|| entered.recv_timeout(LONG)).unwrap();
        let seen = (s.rt().prompt_waiting(), s.env.session_state(&s.sid));
        open.send(()).unwrap();
        seen
    };
    let (turn, seen) = tokio::join!(s.rt().prompt("SAY: x", PromptOrigin::Orchestrator), look);
    turn.unwrap();
    assert_eq!(seen, (true, SessionState::Idle));
    assert!(!s.rt().prompt_waiting());
    s.close().await;
}

/// A withdrawal that comes after the event loop looked at the prompt's flag: the prompt waits until
/// its S05 is committed, and the turn is then cancelled.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_prompt_withdrawn_while_it_starts_waits_until_its_turn_is_written() {
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (open, opened) = std::sync::mpsc::channel::<()>();
    let opened = Mutex::new(opened);
    let s = launch_as("agy-late-stop", AGY, Some("1.5.30"), passive, |cfg| {
        cfg.dispatch_gate = Some(Arc::new(move || {
            entered_tx.send(()).unwrap();
            opened.lock().unwrap().recv_timeout(LONG).unwrap();
            Ok(())
        }));
    })
    .await;
    let withdraw = async {
        tokio::task::block_in_place(|| entered.recv_timeout(LONG)).unwrap();
        let mut withdraw = std::pin::pin!(s.rt().withdraw_waiting());
        let early = tokio::time::timeout(Duration::from_millis(200), &mut withdraw).await;
        let seen = (s.rt().prompt_waiting(), s.env.session_state(&s.sid));
        open.send(()).unwrap();
        withdraw.await.unwrap();
        assert!(early.is_err(), "the event loop was held");
        seen
    };
    let prompt = s.rt().prompt("TICKS: 6000 100", PromptOrigin::Orchestrator);
    let (turn, seen) = tokio::join!(prompt, withdraw);
    assert_eq!(turn.unwrap().1, StopReason::Cancelled);
    assert_eq!(seen, (true, SessionState::Idle));
    assert!(!s.rt().prompt_waiting());
    s.close().await;
}

// ---- tasks ------------------------------------------------------------------------------------

/// A `TaskService` over a source repository, its worktrees and one `antigravity` adapter whose
/// entry the tests change while tasks run. A small copy of `task_flow.rs`'s fixture.
struct Fx {
    svc: TaskService,
    store: Arc<Store>,
    project: ProjectId,
    exe: PathBuf,
    record: PathBuf,
    adapter: Arc<Mutex<AdapterConfig>>,
    /// Added to the command of every launch: the entry itself may hold only `acp`.
    mock_args: Arc<Mutex<Vec<String>>>,
    gone: Arc<AtomicBool>,
    app_data: PathBuf,
    /// Declared last: the store is closed before the directory is removed.
    _dir: TempDir,
}

fn git_exe() -> PathBuf {
    let name = if cfg!(windows) { "git.exe" } else { "git" };
    path_dirs()
        .into_iter()
        .map(|d| d.join(name))
        .find(|c| c.is_absolute() && c.is_file())
        .expect("git on PATH")
}

fn git_ok(dir: &Path, args: &[&str]) {
    let ok = std::process::Command::new(git_exe())
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

/// git must not read the configuration of the user who runs the tests.
fn isolate_git_env() {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(|| {
        // Building the mock agent needs the real HOME.
        mock_agent();
        let home = TempDir::new("agy-home");
        let path = home.path().to_path_buf();
        std::mem::forget(home);
        std::fs::write(path.join(".gitconfig"), "").unwrap();
        for key in ["HOME", "USERPROFILE", "XDG_CONFIG_HOME", "GNUPGHOME"] {
            std::env::set_var(key, &path);
        }
        std::env::set_var("GIT_CONFIG_GLOBAL", path.join(".gitconfig"));
        path
    });
}

impl Fx {
    async fn new(tag: &str, mut hooks: TaskTestHooks) -> Fx {
        let mock_args: Arc<Mutex<Vec<String>>> = Arc::default();
        let extra = mock_args.clone();
        hooks.edit_launch = Some(Arc::new(move |cfg| {
            // As in `launch_as`: git may be slow while `hold` leaves the reset unanswered.
            cfg.timeouts.new_session = LONG;
            cfg.command.args.extend(extra.lock().unwrap().clone());
        }));
        warnings();
        isolate_git_env();
        let dir = TempDir::new(tag);
        let base = dunce::canonicalize(dir.path()).unwrap();
        let src = base.join("src repo");
        std::fs::create_dir_all(&src).unwrap();
        git_ok(&src, &["init", "-q", "-b", "main"]);
        std::fs::write(src.join("readme.txt"), "source\n").unwrap();
        git_ok(&src, &["add", "readme.txt"]);
        git_ok(&src, &["commit", "-q", "-m", "init"]);

        let app_data = base.join("app data");
        let redactor = Arc::new(Redactor::new(&[], &[]));
        let empty_hooks = app_data.join("empty hooks");
        let git = Git::discover(None, &path_dirs(), empty_hooks, redactor.clone())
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
        seed_db(&app_data.join("store.db"));
        let store = Arc::new(
            Store::open(OpenOptions {
                path: app_data.join("store.db"),
                authority: AuthorityId::local(),
            })
            .unwrap(),
        );
        let artifacts = Arc::new(ArtifactStore::open(&app_data.join("artifacts")).unwrap());
        let trust = Arc::new(TrustGate::new(
            app_data.join("workspace-trust.json"),
            app_data.join("trust-rules.json"),
        ));
        if let TrustStatus::NeedsConfirmation { shown_digest, .. } =
            trust.status(&src, None).unwrap()
        {
            trust.confirm(&src, None, &shown_digest).unwrap();
        }
        let approvals = Arc::new(ApprovalService::new(
            store.clone(),
            app_data.join("policy.json"),
            Arc::new(SystemClock),
            DEFAULT_ACP_TTL,
        ));

        let project = ProjectId::generate();
        let (owner, repo) = (project.clone(), src.to_string_lossy().into_owned());
        let repo_of = {
            let (owner, repo) = (owner.clone(), repo.clone());
            Arc::new(move |p: &ProjectId| (*p == owner).then(|| repo.clone()))
        };
        let services = Arc::new(ProjectServices {
            repo,
            worktrees: mgr.clone(),
            git: git.clone(),
            checks: CheckService::new(
                store.clone(),
                artifacts.clone(),
                redactor.clone(),
                mgr.clone(),
                git.clone(),
                app_data.join("checks.json"),
                repo_of.clone(),
            ),
            publish: Arc::new(PublishService::new(
                store.clone(),
                approvals.clone(),
                mgr,
                git,
                redactor.clone(),
                repo_of,
            )),
        });

        let exe = unique_mock_copy(&dir, tag);
        let record = app_data.join("received.ndjson");
        *mock_args.lock().unwrap() = ["--scenario", "agy-like", "--arg", "1.5.30", "--record"]
            .into_iter()
            .map(str::to_owned)
            .chain([record.to_string_lossy().into_owned()])
            .collect();
        let adapter = Arc::new(Mutex::new(AdapterConfig {
            id: AGY.into(),
            label: "Antigravity".into(),
            launch: Launch::Executable {
                program: exe.clone(),
            },
            args: vec!["acp".into()],
            auth_env_names: vec![],
            extra_env: vec![],
            permission_mode: Some("default".into()),
            client_fs: false,
            terms_ack_version: Some(1),
        }));
        let gone = Arc::new(AtomicBool::new(false));
        let (entry, missing) = (adapter.clone(), gone.clone());
        let svc = TaskService::new(
            TaskDeps {
                store: store.clone(),
                artifacts,
                approvals,
                trust,
                redactor,
                projects: Arc::new(move |p: &ProjectId| {
                    (*p == owner)
                        .then(|| services.clone())
                        .ok_or(ProjectUnavailable::NotRegistered)
                }),
                adapters: Arc::new(move |id: &AdapterId| {
                    (id.as_str() == AGY && !missing.load(Ordering::SeqCst))
                        .then(|| entry.lock().unwrap().clone())
                }),
            },
            TaskSettings::default(),
        )
        .with_test_hooks(hooks);
        Fx {
            svc,
            store,
            project,
            exe,
            record,
            adapter,
            mock_args,
            gone,
            app_data,
            _dir: dir,
        }
    }

    fn confirm(&self, version: Option<u32>) {
        self.adapter.lock().unwrap().terms_ack_version = version;
    }

    /// `--arg` of the agents started from now on.
    fn mock_arg(&self, arg: &str) {
        self.mock_args.lock().unwrap()[3] = arg.into();
    }

    /// The arguments of the entry, as after an edit of `adapters.json`.
    fn entry_args(&self, args: &[&str]) {
        self.adapter.lock().unwrap().args = args.iter().map(|&a| a.to_owned()).collect();
    }

    /// The entry edited to run the program as a "Node" with `script` before `acp`, or as it was.
    fn entry_script(&self, script: Option<&str>) {
        let exe = self.exe.clone();
        self.adapter.lock().unwrap().launch = match script {
            Some(script) => Launch::NodeScript {
                node: exe,
                script: script.into(),
            },
            None => Launch::Executable { program: exe },
        };
    }

    /// A `running` task whose session is idle in another mode; the reset is not answered until
    /// the returned file exists.
    async fn away_between_turns(&self) -> (TaskId, PathBuf) {
        let hold = self.app_data.join("answer-the-reset");
        self.mock_arg(&format!("1.5.30;start=default;hold={}", hold.display()));
        let (task, _) = self.running_idle().await;
        let drift = "SAY: two\nDRIFT-AFTER: 1";
        self.svc.prompt(&task, drift).await.unwrap();
        self.wait("the reset request", |fx| {
            count(&received(&fx.record), SET_DEFAULT) == 2 && fx.sessions_idle(&task)
        })
        .await;
        (task, hold)
    }

    async fn try_create(&self) -> Result<TaskId, TaskError> {
        self.svc
            .create(NewTask {
                project_id: self.project.clone(),
                objective: "SAY: hi".into(),
                adapter_id: AdapterId::parse(AGY).unwrap(),
                issue: None,
            })
            .await
    }

    /// A `running` task whose first prompt ended, and its idle session.
    async fn running_idle(&self) -> (TaskId, SessionId) {
        let task = self.try_create().await.unwrap();
        self.wait("the first turn's end", |fx| {
            // In this order: before its S05 the session is idle too.
            fx.prompts(&task).len() == 1 && fx.sessions_idle(&task)
        })
        .await;
        assert_eq!(self.state(&task), TaskState::Running);
        let session = self.store.sessions_of(&task).unwrap()[0].id.clone();
        (task, session)
    }

    fn sessions_idle(&self, task: &TaskId) -> bool {
        let rows = self.store.sessions_of(task).unwrap();
        rows.last().is_some_and(|s| s.state == SessionState::Idle)
    }

    /// The last turn ends `cancelled` and the task keeps running.
    async fn wait_stopped(&self, task: &TaskId) {
        self.wait("the stopped turn's end", |fx| fx.sessions_idle(task))
            .await;
        let evs = all_events(&self.store);
        let ended = evs.iter().rfind(|e| e.payload["trigger"] == "turn_ended");
        assert_eq!(ended.unwrap().payload["stop_reason"], "cancelled");
        assert_eq!(self.state(task), TaskState::Running);
    }

    fn state(&self, task: &TaskId) -> TaskState {
        self.store.task(task).unwrap().unwrap().state
    }

    async fn wait(&self, what: &str, done: impl Fn(&Fx) -> bool) {
        let deadline = Instant::now() + LONG;
        while !done(self) {
            if Instant::now() >= deadline {
                force_kill_image(&self.exe);
                panic!("never saw {what}: {:#?}", all_events(&self.store));
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }

    async fn wait_state(&self, task: &TaskId, want: TaskState) {
        self.wait(want.as_str(), |fx| fx.state(task) == want).await;
    }

    /// `origin` of every submitted prompt.
    fn prompts(&self, task: &TaskId) -> Vec<String> {
        all_events(&self.store)
            .iter()
            .filter(|e| e.task_id.as_ref() == Some(task))
            .filter(|e| e.event_type.as_str() == "session.prompt_submitted")
            .map(|e| e.payload["origin"].as_str().unwrap().to_owned())
            .collect()
    }

    fn interruption(&self, task: &TaskId) -> (String, Option<String>) {
        let row = self.store.task(task).unwrap().unwrap();
        assert_eq!(row.state, TaskState::Interrupted);
        let i = row.interruption.unwrap();
        let reason = serde_json::to_value(i.reason).unwrap();
        (reason.as_str().unwrap().to_owned(), i.detail)
    }

    /// A failing check: the mock's `exit-early` exits with 3.
    fn write_failing_check(&self) {
        let check = serde_json::json!({ "name": "unit", "program": mock_agent(),
            "args": ["--scenario", "exit-early"], "timeout_secs": 120 });
        let file = serde_json::json!({ "version": 1,
            "projects": { self.project.as_str(): [check] } });
        std::fs::write(self.app_data.join("checks.json"), file.to_string()).unwrap();
    }

    /// Overwrites the projected state through a second connection.
    fn write_task_state(&self, task: &TaskId, state: &str) {
        let conn = rusqlite::Connection::open(self.app_data.join("store.db")).unwrap();
        conn.busy_timeout(Duration::from_secs(10)).unwrap();
        let sql = "UPDATE tasks SET state = ?1 WHERE task_id = ?2";
        assert_eq!(conn.execute(sql, [state, task.as_str()]).unwrap(), 1);
    }

    async fn finish(self, task: &TaskId) {
        self.svc.cancel(task).await.unwrap();
        let exe = self.exe.clone();
        if !gone_within(Duration::from_secs(60), || image_running(&exe)).await {
            force_kill_image(&exe);
            panic!("an agent process of this test was left running");
        }
        assert_replays(&self.store);
    }
}

fn terms(detail: &str) -> (String, Option<String>) {
    ("auth_required".into(), Some(detail.into()))
}

/// Holds the first call of a hook until `release`.
fn hold_first() -> (
    Arc<Notify>,
    Arc<Notify>,
    agentdock_orchestrator::tasks::TestHookFn,
) {
    let (reached, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (r, l, first) = (reached.clone(), release.clone(), AtomicBool::new(true));
    let hook: agentdock_orchestrator::tasks::TestHookFn = Arc::new(move || {
        let (r, l) = (r.clone(), l.clone());
        let hold = first.swap(false, Ordering::SeqCst);
        Box::pin(async move {
            if hold {
                r.notify_one();
                l.notified().await;
            }
        })
    });
    (reached, release, hook)
}

async fn reached(notify: &Notify) {
    tokio::time::timeout(LONG, notify.notified())
        .await
        .expect("the hook was reached");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unconfirmed_terms_cannot_create_task() {
    let fx = Fx::new("agy-create", TaskTestHooks::default()).await;
    for version in [None, Some(0), Some(2)] {
        fx.confirm(version);
        let err = fx.try_create().await.unwrap_err();
        assert!(matches!(err, TaskError::AdapterTermsUnconfirmed), "{err:?}");
    }
    fx.confirm(Some(1));
    fx.adapter.lock().unwrap().permission_mode = Some("auto".into());
    let err = fx.try_create().await.unwrap_err();
    assert!(matches!(err, TaskError::AdapterNotAllowed), "{err:?}");
    fx.adapter.lock().unwrap().permission_mode = Some("default".into());
    for args in [&["/c", "agy acp"][..], &["acp", "--debug"], &[]] {
        fx.entry_args(args);
        let err = fx.try_create().await.unwrap_err();
        assert!(matches!(err, TaskError::AdapterNotAllowed), "{err:?}");
    }
    fx.entry_args(&["acp"]);
    for script in [
        "--dangerously-skip-permissions",
        "--gemini-dir=x",
        "/c agy --dangerously-skip-permissions",
    ] {
        fx.entry_script(Some(script));
        let err = fx.try_create().await.unwrap_err();
        assert!(matches!(err, TaskError::AdapterNotAllowed), "{err:?}");
    }
    assert!(all_events(&fx.store).is_empty(), "nothing was written");

    fx.entry_script(None);
    let (task, _) = fx.running_idle().await;
    fx.finish(&task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unconfirmed_terms_block_resume() {
    let fx = Fx::new("agy-resume", TaskTestHooks::default()).await;
    let (task, _) = fx.running_idle().await;
    fx.svc.pause(&task).await.unwrap();
    fx.confirm(None);
    let before = all_events(&fx.store).len();
    let err = fx.svc.resume(&task).await.unwrap_err();
    assert!(matches!(err, TaskError::AdapterTermsUnconfirmed), "{err:?}");
    fx.gone.store(true, Ordering::SeqCst);
    let err = fx.svc.resume(&task).await.unwrap_err();
    assert!(matches!(err, TaskError::AdapterUnavailable), "{err:?}");
    assert_eq!(all_events(&fx.store).len(), before, "nothing was written");
    assert_eq!(fx.state(&task), TaskState::Interrupted);

    fx.gone.store(false, Ordering::SeqCst);
    fx.confirm(Some(1));
    fx.entry_args(&["acp", "--debug"]);
    let err = fx.svc.resume(&task).await.unwrap_err();
    assert!(matches!(err, TaskError::AdapterNotAllowed), "{err:?}");
    fx.entry_args(&["acp"]);
    fx.entry_script(Some("--gemini-dir=x"));
    let err = fx.svc.resume(&task).await.unwrap_err();
    assert!(matches!(err, TaskError::AdapterNotAllowed), "{err:?}");
    assert_eq!(all_events(&fx.store).len(), before, "nothing was written");
    fx.entry_script(None);
    fx.svc.resume(&task).await.unwrap();
    fx.wait("the handoff", |fx| {
        fx.prompts(&task) == ["orchestrator", "handoff"]
    })
    .await;
    // A state that cannot be resumed is refused as such, whatever the adapter.
    fx.confirm(None);
    let err = fx.svc.resume(&task).await.unwrap_err();
    assert!(matches!(err, TaskError::Transition(_)), "{err:?}");
    fx.finish(&task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unconfirmed_terms_block_retry() {
    let fx = Fx::new("agy-retry", TaskTestHooks::default()).await;
    // A version that is refused after `initialize` fails the task.
    fx.mock_arg("1.5.29");
    let task = fx.try_create().await.unwrap();
    fx.wait_state(&task, TaskState::Failed).await;
    assert_eq!(received(&fx.record), ["initialize"]);

    fx.mock_arg("1.5.30");
    fx.confirm(Some(2));
    let before = all_events(&fx.store).len();
    let err = fx.svc.retry(&task).await.unwrap_err();
    assert!(matches!(err, TaskError::AdapterTermsUnconfirmed), "{err:?}");
    fx.confirm(Some(1));
    fx.entry_args(&["acp", "--debug"]);
    let err = fx.svc.retry(&task).await.unwrap_err();
    assert!(matches!(err, TaskError::AdapterNotAllowed), "{err:?}");
    fx.entry_args(&["acp"]);
    fx.entry_script(Some("--gemini-dir=x"));
    let err = fx.svc.retry(&task).await.unwrap_err();
    assert!(matches!(err, TaskError::AdapterNotAllowed), "{err:?}");
    assert_eq!(all_events(&fx.store).len(), before, "nothing was written");

    fx.entry_script(None);
    fx.svc.retry(&task).await.unwrap();
    fx.wait_state(&task, TaskState::Running).await;
    fx.finish(&task).await;
}

/// The entry changes after `create`: nothing is launched, and the task waits for the user.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn confirmation_removed_blocks_first_launch() {
    let (at_trust, release, hold) = hold_first();
    let hooks = TaskTestHooks {
        before_trust_check: Some(hold),
        ..TaskTestHooks::default()
    };
    let fx = Fx::new("agy-first", hooks).await;
    let task = fx.try_create().await.unwrap();
    reached(&at_trust).await;
    fx.confirm(None);
    release.notify_one();
    fx.wait_state(&task, TaskState::Interrupted).await;
    assert_eq!(fx.interruption(&task), terms("adapter_terms_unconfirmed"));
    assert!(fx.store.sessions_of(&task).unwrap().is_empty());
    assert!(received(&fx.record).is_empty());

    fx.confirm(Some(1));
    fx.svc.resume(&task).await.unwrap();
    fx.wait_state(&task, TaskState::Running).await;
    fx.finish(&task).await;
}

/// The last look: the entry changes after the launch path read it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn confirmation_removed_right_before_the_launch() {
    let entry: Arc<OnceLock<Arc<Mutex<AdapterConfig>>>> = Arc::default();
    let hooks = TaskTestHooks {
        on_launch: Some({
            let entry = entry.clone();
            Arc::new(move |_: &SessionConfig| {
                entry.get().unwrap().lock().unwrap().terms_ack_version = None;
            })
        }),
        ..TaskTestHooks::default()
    };
    let fx = Fx::new("agy-last", hooks).await;
    let _ = entry.set(fx.adapter.clone());
    let task = fx.try_create().await.unwrap();
    fx.wait_state(&task, TaskState::Interrupted).await;
    assert_eq!(fx.interruption(&task), terms("adapter_terms_unconfirmed"));
    assert!(fx.store.sessions_of(&task).unwrap().is_empty());
    assert!(received(&fx.record).is_empty());
    fx.finish(&task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn confirmation_removed_blocks_repair_relaunch() {
    for broken in [None, Some("args"), Some("script")] {
        let (checked, release, hold) = hold_first();
        let hooks = TaskTestHooks {
            verify_before_lock: Some(hold),
            ..TaskTestHooks::default()
        };
        let fx = Fx::new("agy-relaunch", hooks).await;
        fx.write_failing_check();
        let (task, _) = fx.running_idle().await;
        fx.svc.implementation_done(&task, None).await.unwrap();
        reached(&checked).await;
        force_kill_image(&fx.exe);
        fx.wait("the session's end", |fx| {
            fx.store.sessions_of(&task).unwrap()[0].state == SessionState::Disconnected
        })
        .await;
        let calls = received(&fx.record);
        match broken {
            Some("args") => fx.entry_args(&["acp", "--debug"]),
            Some(_) => fx.entry_script(Some("--gemini-dir=x")),
            None => fx.confirm(None),
        }
        release.notify_one();
        fx.wait_state(&task, TaskState::Interrupted).await;
        let code = if broken.is_some() {
            "adapter_not_allowed"
        } else {
            "adapter_terms_unconfirmed"
        };
        assert_eq!(fx.interruption(&task), terms(code));
        assert_eq!(fx.store.sessions_of(&task).unwrap().len(), 1, "no launch");
        assert_eq!(received(&fx.record), calls, "nothing reached an agent");
        assert_eq!(fx.prompts(&task), ["orchestrator"]);

        fx.entry_args(&["acp"]);
        fx.entry_script(None);
        fx.confirm(Some(1));
        fx.svc.resume(&task).await.unwrap();
        fx.wait("the handoff", |fx| {
            fx.prompts(&task) == ["orchestrator", "handoff"]
        })
        .await;
        fx.finish(&task).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn confirmation_removed_blocks_orchestrator_prompt() {
    for removed in [false, true] {
        let fx = Fx::new("agy-prompt", TaskTestHooks::default()).await;
        fx.write_failing_check();
        let (task, session) = fx.running_idle().await;
        if removed {
            fx.gone.store(true, Ordering::SeqCst);
        } else {
            fx.confirm(None);
        }
        // The user's own prompt is not the orchestrator's dispatch.
        fx.svc.prompt(&task, "SAY: mine").await.unwrap();
        fx.wait("the user's turn", |fx| {
            fx.prompts(&task) == ["orchestrator", "user"] && fx.sessions_idle(&task)
        })
        .await;

        fx.svc.implementation_done(&task, None).await.unwrap();
        fx.wait_state(&task, TaskState::Interrupted).await;
        assert_eq!(fx.interruption(&task), terms("adapter_terms_unconfirmed"));
        assert_eq!(fx.prompts(&task), ["orchestrator", "user"]);
        assert_eq!(count(&received(&fx.record), "session/prompt"), 2);
        fx.wait("the session's end", |fx| {
            let rows = fx.store.sessions_of(&task).unwrap();
            rows.len() == 1 && rows[0].id == session && rows[0].state == SessionState::Closed
        })
        .await;

        fx.gone.store(false, Ordering::SeqCst);
        fx.confirm(Some(1));
        fx.svc.resume(&task).await.unwrap();
        fx.wait("the handoff with the failure", |fx| {
            all_events(&fx.store).iter().any(|e| {
                e.payload["origin"] == "handoff"
                    && e.payload["content"]["text"]
                        .as_str()
                        .is_some_and(|t| t.contains("Check: unit"))
            })
        })
        .await;
        fx.finish(&task).await;
    }
}

fn not_idle(result: Result<(), TaskError>) -> bool {
    matches!(
        result,
        Err(TaskError::Session(OrchestratorError::NotIdle(_)))
    )
}

/// A prompt that waits for the reset is a turn to come: the task does not enter `verifying`
/// under it and takes no second prompt. Refused before the user's changes are committed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waiting_prompt_blocks_implementation_done() {
    let past_commit = Arc::new(AtomicBool::new(false));
    let hooks = TaskTestHooks {
        done_before_t13: Some({
            let past_commit = past_commit.clone();
            Arc::new(move || {
                past_commit.store(true, Ordering::SeqCst);
                Box::pin(async {})
            })
        }),
        ..TaskTestHooks::default()
    };
    let fx = Fx::new("agy-done", hooks).await;
    let (task, hold) = fx.away_between_turns().await;
    fx.svc.prompt(&task, "SAY: three").await.unwrap();
    assert!(not_idle(fx.svc.implementation_done(&task, None).await));
    assert!(!past_commit.load(Ordering::SeqCst));
    assert!(not_idle(fx.svc.prompt(&task, "SAY: four").await));
    assert_eq!(fx.state(&task), TaskState::Running);

    std::fs::write(&hold, "").unwrap();
    fx.wait("the waiting turn", |fx| {
        fx.prompts(&task).len() == 3 && fx.sessions_idle(&task)
    })
    .await;
    fx.svc.implementation_done(&task, None).await.unwrap();
    assert_eq!(count(&received(&fx.record), "session/prompt"), 3);
    fx.finish(&task).await;
}

/// The last look, inside T13: a prompt handed over after the first check.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prompt_handed_over_before_t13_blocks_it() {
    let late: Arc<OnceLock<(TaskService, TaskId)>> = Arc::default();
    let hooks = TaskTestHooks {
        done_before_t13: Some({
            let late = late.clone();
            Arc::new(move || {
                let late = late.clone();
                Box::pin(async move {
                    let (svc, task) = late.get().unwrap();
                    svc.prompt_without_task_lock(task, "SAY: late")
                        .await
                        .unwrap();
                })
            })
        }),
        ..TaskTestHooks::default()
    };
    let fx = Fx::new("agy-t13", hooks).await;
    let (task, hold) = fx.away_between_turns().await;
    let _ = late.set((fx.svc.clone(), task.clone()));
    assert!(not_idle(fx.svc.implementation_done(&task, None).await));
    assert_eq!(fx.state(&task), TaskState::Running);
    std::fs::write(&hold, "").unwrap();
    fx.wait("the late turn", |fx| {
        fx.prompts(&task).len() == 3 && fx.sessions_idle(&task)
    })
    .await;
    fx.finish(&task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_withdraws_the_waiting_prompt() {
    let fx = Fx::new("agy-stop", TaskTestHooks::default()).await;
    let (task, hold) = fx.away_between_turns().await;
    fx.svc.prompt(&task, "SAY: withdrawn").await.unwrap();
    fx.svc.stop_turn(&task).await.unwrap();
    let again = fx.svc.stop_turn(&task).await;
    assert!(matches!(again, Err(TaskError::NoLiveTurn)), "{again:?}");
    assert_eq!(fx.state(&task), TaskState::Running);

    std::fs::write(&hold, "").unwrap();
    fx.svc.prompt(&task, "SAY: later").await.unwrap();
    fx.wait("the later turn", |fx| {
        fx.prompts(&task).len() == 3 && fx.sessions_idle(&task)
    })
    .await;
    let sent = std::fs::read_to_string(&fx.record).unwrap();
    assert!(sent.contains("SAY: later") && !sent.contains("SAY: withdrawn"));
    assert_eq!(count(&received(&fx.record), "session/cancel"), 0);
    fx.finish(&task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn task_can_be_resumed_after_a_failed_reset() {
    let fx = Fx::new("agy-failed", TaskTestHooks::default()).await;
    fx.mock_arg("1.5.30;start=default;reset=refuse");
    let (task, session) = fx.running_idle().await;
    fx.svc
        .prompt(&task, "SAY: x\nDRIFT-AFTER: 1")
        .await
        .unwrap();
    fx.wait_state(&task, TaskState::Interrupted).await;
    assert_eq!(fx.interruption(&task).0, "session_unavailable");
    let failed = all_events(&fx.store)
        .into_iter()
        .find(|e| e.session_id.as_ref() == Some(&session) && e.payload["to"] == "failed")
        .expect("the session failed");
    assert_eq!(failed.payload["error"]["code"], "agent_mode_reset_failed");

    fx.svc.resume(&task).await.unwrap();
    fx.wait("the handoff's turn", |fx| {
        fx.prompts(&task) == ["orchestrator", "user", "handoff"] && fx.sessions_idle(&task)
    })
    .await;
    assert_eq!(fx.state(&task), TaskState::Running);
    assert_eq!(fx.store.sessions_of(&task).unwrap().len(), 2);
    fx.finish(&task).await;
}

/// One armed call of a hook: what it needs to start the waiting turn.
type BetweenReads = Arc<Mutex<Option<(TaskService, Arc<Store>, SessionId, PathBuf)>>>;

/// Returns when the session is `active` and nothing waits any more.
fn starts_the_waiting_turn(armed: &BetweenReads) -> agentdock_orchestrator::tasks::TestHookFn {
    let slot = armed.clone();
    Arc::new(move || {
        let taken = slot.lock().unwrap().take();
        Box::pin(async move {
            let Some((svc, store, session, hold)) = taken else {
                return;
            };
            let state = || store.session_info(&session).unwrap().unwrap().state;
            assert!(svc.prompt_waiting(&session), "the prompt still waits");
            assert_eq!(state(), SessionState::Idle);
            std::fs::write(&hold, "").unwrap();
            let deadline = Instant::now() + LONG;
            while state() != SessionState::Active || svc.prompt_waiting(&session) {
                assert!(Instant::now() < deadline, "the waiting turn never started");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
    })
}

/// A task with a waiting prompt whose long turn starts between the two reads of the next
/// `coding_turn`.
async fn starts_between_the_reads(
    tag: &str,
    mut hooks: TaskTestHooks,
) -> (Fx, TaskId, BetweenReads) {
    let armed = BetweenReads::default();
    hooks.coding_turn_between_reads = Some(starts_the_waiting_turn(&armed));
    let (fx, task) = long_prompt_waits(tag, hooks, &armed).await;
    (fx, task, armed)
}

async fn long_prompt_waits(tag: &str, hooks: TaskTestHooks, armed: &BetweenReads) -> (Fx, TaskId) {
    let fx = Fx::new(tag, hooks).await;
    let (task, hold) = fx.away_between_turns().await;
    fx.svc
        .prompt(&task, "SAY: three\nTICKS: 6000 100")
        .await
        .unwrap();
    let session = fx.store.sessions_of(&task).unwrap()[0].id.clone();
    *armed.lock().unwrap() = Some((fx.svc.clone(), fx.store.clone(), session, hold));
    (fx, task)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_reaches_a_turn_that_starts_between_the_reads() {
    let (fx, task, armed) =
        starts_between_the_reads("agy-stop-race", TaskTestHooks::default()).await;
    fx.svc.stop_turn(&task).await.unwrap();
    assert!(armed.lock().unwrap().is_none(), "the hook ran");
    fx.wait_stopped(&task).await;
    assert_eq!(fx.prompts(&task).len(), 3);
    fx.finish(&task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_reaches_a_turn_that_starts_after_the_lookup() {
    let armed = BetweenReads::default();
    let hooks = TaskTestHooks {
        stop_turn_after_lookup: Some(starts_the_waiting_turn(&armed)),
        ..TaskTestHooks::default()
    };
    let (fx, task) = long_prompt_waits("agy-stop-late", hooks, &armed).await;
    fx.svc.stop_turn(&task).await.unwrap();
    assert!(armed.lock().unwrap().is_none(), "the hook ran");
    fx.wait_stopped(&task).await;
    assert_eq!(fx.prompts(&task).len(), 3);
    fx.finish(&task).await;
}

/// The user's turn starts right before the repair prompt is handed over: Stop ends the turn the
/// user sees and withdraws the prompt behind it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_ends_the_running_turn_and_the_prompt_behind_it() {
    let late: Arc<OnceLock<(TaskService, TaskId, SessionId)>> = Arc::default();
    let hooks = TaskTestHooks {
        ensure_ended: Some({
            let late = late.clone();
            Arc::new(move || {
                let late = late.clone();
                Box::pin(async move {
                    let (svc, task, session) = late.get().unwrap();
                    svc.prompt(task, "TICKS: 6000 100").await.unwrap();
                    while svc.prompt_waiting(session) {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
            })
        }),
        ..TaskTestHooks::default()
    };
    let fx = Fx::new("agy-stop-both", hooks).await;
    fx.write_failing_check();
    let (task, session) = fx.running_idle().await;
    let _ = late.set((fx.svc.clone(), task.clone(), session.clone()));
    fx.svc.implementation_done(&task, None).await.unwrap();
    fx.wait("the user's turn", |fx| {
        fx.prompts(&task) == ["orchestrator", "user"]
            && count(&received(&fx.record), "session/prompt") == 2
            && fx.svc.prompt_waiting(&session)
    })
    .await;
    fx.svc.stop_turn(&task).await.unwrap();
    assert!(!fx.svc.prompt_waiting(&session));
    fx.wait_stopped(&task).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(fx.prompts(&task), ["orchestrator", "user"]);
    fx.finish(&task).await;
}

/// The user's prompt waits at the lookup; before the withdrawal its turn starts and the repair
/// prompt waits behind it. Withdrawing that one does not stand for ending the turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_reaches_a_turn_that_starts_after_the_lookup_with_a_prompt_behind_it() {
    type Late = (TaskService, TaskId, SessionId, PathBuf, PathBuf);
    let late: Arc<OnceLock<Late>> = Arc::default();
    let (handed, repair) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let hooks = TaskTestHooks {
        ensure_ended: Some({
            let (late, handed, repair) = (late.clone(), handed.clone(), repair.clone());
            Arc::new(move || {
                let (late, handed, repair) = (late.clone(), handed.clone(), repair.clone());
                Box::pin(async move {
                    let (svc, task, ..) = late.get().unwrap();
                    svc.prompt(task, "TICKS: 6000 100").await.unwrap();
                    handed.notify_one();
                    repair.notified().await;
                })
            })
        }),
        stop_turn_after_lookup: Some({
            let late = late.clone();
            Arc::new(move || {
                let (late, repair) = (late.clone(), repair.clone());
                Box::pin(async move {
                    let (svc, _, session, hold, record) = late.get().unwrap();
                    let deadline = Instant::now() + LONG;
                    let started = || count(&received(record), "session/prompt") == 3;
                    assert!(svc.prompt_waiting(session) && !started());
                    std::fs::write(hold, "").unwrap();
                    while !started() || svc.prompt_waiting(session) {
                        assert!(Instant::now() < deadline, "the user's turn never started");
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    repair.notify_one();
                    while !svc.prompt_waiting(session) {
                        assert!(Instant::now() < deadline, "the repair prompt never came");
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
            })
        }),
        ..TaskTestHooks::default()
    };
    let fx = Fx::new("agy-stop-behind", hooks).await;
    fx.write_failing_check();
    let (task, hold) = fx.away_between_turns().await;
    let session = fx.store.sessions_of(&task).unwrap()[0].id.clone();
    let _ = late.set((
        fx.svc.clone(),
        task.clone(),
        session.clone(),
        hold,
        fx.record.clone(),
    ));
    fx.svc.implementation_done(&task, None).await.unwrap();
    reached(&handed).await;
    assert!(fx.sessions_idle(&task));
    fx.svc.stop_turn(&task).await.unwrap();
    assert!(!fx.svc.prompt_waiting(&session));
    fx.wait_stopped(&task).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(fx.prompts(&task), ["orchestrator", "user", "user"]);
    assert_eq!(count(&received(&fx.record), "session/cancel"), 1);
    fx.finish(&task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_prompt_is_refused_when_the_first_starts_between_the_reads() {
    let (fx, task, armed) =
        starts_between_the_reads("agy-second-race", TaskTestHooks::default()).await;
    assert!(not_idle(fx.svc.prompt(&task, "SAY: second").await));
    assert!(armed.lock().unwrap().is_none(), "the hook ran");
    assert_eq!(fx.prompts(&task).len(), 3);
    fx.finish(&task).await;
}

/// The refusal comes before the commit: a running turn may still be writing the worktree.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn done_commits_nothing_when_a_turn_starts_between_the_reads() {
    let past_commit = Arc::new(AtomicBool::new(false));
    let hooks = TaskTestHooks {
        done_before_t13: Some({
            let past_commit = past_commit.clone();
            Arc::new(move || {
                past_commit.store(true, Ordering::SeqCst);
                Box::pin(async {})
            })
        }),
        ..TaskTestHooks::default()
    };
    let (fx, task, armed) = starts_between_the_reads("agy-done-race", hooks).await;
    assert!(not_idle(fx.svc.implementation_done(&task, None).await));
    assert!(armed.lock().unwrap().is_none(), "the hook ran");
    assert!(!past_commit.load(Ordering::SeqCst));
    assert_eq!(fx.state(&task), TaskState::Running);
    fx.finish(&task).await;
}

/// A task held after its hand-over, before its opening prompt is written.
async fn before_the_opening_prompt(
    tag: &str,
    mut hooks: TaskTestHooks,
) -> (Fx, TaskId, SessionId, Arc<Notify>) {
    let (at_prompt, release, hold) = hold_first();
    hooks.after_hand_over_unlock = Some(hold);
    let fx = Fx::new(tag, hooks).await;
    let task = fx.try_create().await.unwrap();
    reached(&at_prompt).await;
    assert_eq!(fx.state(&task), TaskState::Running);
    assert!(fx.sessions_idle(&task));
    assert!(fx.prompts(&task).is_empty());
    let session = fx.store.sessions_of(&task).unwrap()[0].id.clone();
    (fx, task, session, release)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn done_cannot_overtake_the_opening_prompt() {
    let (fx, task, _, release) =
        before_the_opening_prompt("agy-opening", TaskTestHooks::default()).await;
    assert!(not_idle(fx.svc.implementation_done(&task, None).await));
    assert!(not_idle(fx.svc.prompt(&task, "SAY: mine").await));
    assert_eq!(fx.state(&task), TaskState::Running);
    release.notify_one();
    fx.wait("the opening turn", |fx| {
        !fx.prompts(&task).is_empty() && fx.sessions_idle(&task)
    })
    .await;
    assert_eq!(fx.prompts(&task), ["orchestrator"]);
    fx.finish(&task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stop_withdraws_the_opening_prompt() {
    let prepared = Arc::new(Notify::new());
    let hooks = TaskTestHooks {
        after_prepare: Some({
            let prepared = prepared.clone();
            Arc::new(move || {
                prepared.notify_one();
                Box::pin(async {})
            })
        }),
        ..TaskTestHooks::default()
    };
    let (fx, task, session, release) = before_the_opening_prompt("agy-stop-opening", hooks).await;
    fx.svc.stop_turn(&task).await.unwrap();
    // The withdrawn prompt has not reached the event loop, and nothing waits already.
    assert!(!fx.svc.prompt_waiting(&session));
    let again = fx.svc.stop_turn(&task).await;
    assert!(matches!(again, Err(TaskError::NoLiveTurn)), "{again:?}");
    release.notify_one();
    reached(&prepared).await;
    fx.svc.prompt(&task, "SAY: mine").await.unwrap();
    fx.wait("the user's turn", |fx| {
        !fx.prompts(&task).is_empty() && fx.sessions_idle(&task)
    })
    .await;
    assert_eq!(fx.prompts(&task), ["user"]);
    assert_eq!(count(&received(&fx.record), "session/prompt"), 1);
    fx.finish(&task).await;
}

/// The task row cannot be read while the opening prompt is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_opening_prompt_leaves_nothing_waiting() {
    let prepared = Arc::new(Notify::new());
    let hooks = TaskTestHooks {
        after_prepare: Some({
            let prepared = prepared.clone();
            Arc::new(move || {
                prepared.notify_one();
                Box::pin(async {})
            })
        }),
        ..TaskTestHooks::default()
    };
    let (fx, task, session, release) = before_the_opening_prompt("agy-opening-fails", hooks).await;
    assert!(fx.svc.prompt_waiting(&session));
    fx.write_task_state(&task, "unreadable");
    release.notify_one();
    reached(&prepared).await;
    fx.write_task_state(&task, "running");
    assert!(!fx.svc.prompt_waiting(&session));
    assert!(fx.prompts(&task).is_empty());

    fx.svc.prompt(&task, "SAY: mine").await.unwrap();
    fx.wait("the user's turn", |fx| {
        !fx.prompts(&task).is_empty() && fx.sessions_idle(&task)
    })
    .await;
    assert_eq!(fx.prompts(&task), ["user"]);
    fx.finish(&task).await;
}
