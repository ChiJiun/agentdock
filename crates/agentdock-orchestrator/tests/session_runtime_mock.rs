//! P3-5b §6: `SessionRuntime` against the P3-3 mock agent, a real store in a temporary directory
//! and a fake `PermissionHandler`. Every test ends by checking the projected session state and
//! the event order (`events_after(0)`), and replays the whole stream into a fresh store.

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agentdock_acp::{CloseReason, PermissionDecision, StopReason};
use agentdock_core::output::OutputLimits;
use agentdock_core::{SessionId, SessionOutcome, SessionRole, SessionState};
use agentdock_orchestrator::reported_changes::{ReportedCall, ReportedEffect};
use agentdock_orchestrator::{
    BoxFut, OrchestratorError, PermissionContext, PermissionHandler, PromptOrigin, SessionConfig,
    SessionRuntime,
};
use common::*;
use serde_json::json;
use tokio::sync::watch;

const LONG: Duration = Duration::from_secs(30);

async fn launch_with(
    env: &Env,
    cfg: SessionConfig,
    handler: &Arc<FakeHandler>,
) -> Result<SessionRuntime, OrchestratorError> {
    let (_abort_tx, abort) = watch::channel(false);
    SessionRuntime::launch(
        Arc::clone(&env.store),
        Arc::clone(&env.artifacts),
        cfg,
        Arc::clone(handler) as Arc<dyn agentdock_orchestrator::PermissionHandler>,
        abort,
    )
    .await
}

async fn launch(env: &Env, cfg: SessionConfig, handler: &Arc<FakeHandler>) -> SessionRuntime {
    launch_with(env, cfg, handler).await.expect("launch")
}

/// Waits until `unexpected_close()` carries a reason.
async fn wait_unexpected(rt: &SessionRuntime) -> (CloseReason, Instant) {
    let mut rx = rt.unexpected_close();
    let got = tokio::time::timeout(LONG, rx.wait_for(Option::is_some))
        .await
        .expect("unexpected_close within the limit")
        .expect("watch open")
        .clone()
        .unwrap();
    (got, Instant::now())
}

fn quick_limits() -> OutputLimits {
    // No carry and a short window: deltas of the `slow` scenario reach the store at once.
    OutputLimits {
        flush_interval_ms: 20,
        carry_chars: 0,
        ..OutputLimits::default()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn launch_writes_created_capabilities_ready_in_order() {
    let env = Env::new("launch");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let cfg = env.config(mock_agent(), "echo", &[]);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;
    assert_eq!(rt.session_id(), &sid);

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    assert_eq!(
        types(&ses),
        [
            "session.created",
            "session.capabilities_detected",
            "session.config_reported",
            "session.state_changed"
        ]
    );
    assert_eq!(ses[0].payload["role"], "primary");
    assert_eq!(ses[0].payload["launch_method"], "new");
    assert_eq!(ses[0].payload["adapter_id"], ADAPTER);
    assert_eq!(ses[0].actor.kind, agentdock_core::ActorKind::Orchestrator);
    assert!(
        !ses[1].payload.to_string().contains("_meta"),
        "snapshot keeps no _meta"
    );
    assert_eq!(ses[1].payload["snapshot"]["protocol_version"], 1);
    // P4-6a: `client_fs: false` (the default) advertises no ACP fs.
    let advertised = &ses[1].payload["snapshot"]["client_advertised"];
    assert_eq!(advertised["fs_read_text_file"], false, "{advertised}");
    assert_eq!(advertised["fs_write_text_file"], false, "{advertised}");
    assert_eq!(transitions(&ses), [t("starting", "idle", "session_ready")]);
    assert_eq!(ses[3].payload["external_session_id"], "mock-session-1");
    assert_eq!(ses[3].actor.kind, agentdock_core::ActorKind::Adapter);
    assert_eq!(env.session_state(&sid), SessionState::Idle);
    assert!(handler.calls().is_empty());

    rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn review_session_records_role_and_parent() {
    let env = Env::new("review");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let parent_cfg = env.config(mock_agent(), "echo", &[]);
    let parent = parent_cfg.session_id.clone();
    let coding = launch(&env, parent_cfg, &handler).await;

    let mut cfg = env.config(mock_agent(), "echo", &REVIEWER_MODES);
    cfg.role = SessionRole::Review;
    cfg.parent_session_id = Some(parent.clone());
    let sid = cfg.session_id.clone();
    let reviewer = launch(&env, cfg, &handler).await;

    let evs = env.events();
    let created = of_session(&evs, &sid)[0];
    assert_eq!(created.event_type.as_str(), "session.created");
    assert_eq!(created.payload["role"], "review");
    assert_eq!(created.payload["parent_session_id"], parent.as_str());
    let row = env
        .store
        .sessions_of(&env.task)
        .unwrap()
        .into_iter()
        .find(|s| s.id == sid)
        .unwrap();
    assert_eq!(row.role, SessionRole::Review);
    assert_eq!(row.parent_session_id, Some(parent));
    assert_eq!(row.state, SessionState::Idle);

    reviewer.shutdown(SessionOutcome::Succeeded).await.unwrap();
    coding.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prompt_turn_events_in_order() {
    let env = Env::new("prompt");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let cfg = env.config(mock_agent(), "echo", &[]);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;

    let prompt = "請實作 issue #12, then report";
    let (turn, stop) = rt.prompt(prompt, PromptOrigin::User).await.unwrap();
    assert_eq!(stop, StopReason::EndTurn);

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let ty = types(&ses);
    let submitted = ty
        .iter()
        .position(|t| t == "session.prompt_submitted")
        .unwrap();
    // prompt_submitted and S05 in one transaction: adjacent seqs, same actor.
    let s05 = ses[submitted + 1];
    assert_eq!(s05.seq, ses[submitted].seq + 1);
    assert_eq!(s05.payload["trigger"], "prompt_submitted");
    assert_eq!(s05.payload["turn_id"], turn.as_str());
    assert_eq!(s05.actor.kind, agentdock_core::ActorKind::User);
    assert_eq!(ses[submitted].payload["content"]["text"], prompt);
    assert_eq!(ses[submitted].payload["origin"], "user");
    let rest = &ses[submitted + 2..];
    let deltas = rest
        .iter()
        .take_while(|e| e.event_type.as_str() == "session.message_delta")
        .count();
    assert!(deltas >= 1, "at least one delta");
    assert!(rest[..deltas]
        .iter()
        .all(|e| e.payload["turn_id"] == turn.as_str()));
    assert_eq!(delta_text(rest), prompt);
    let s09 = rest[deltas];
    assert_eq!(rest.len(), deltas + 1, "S09 is the last event");
    assert_eq!(
        transitions(&[s09]),
        [t("active", "idle", "turn_ended")],
        "{ty:?}"
    );
    assert_eq!(s09.payload["stop_reason"], "end_turn");
    assert_eq!(s09.payload["turn_id"], turn.as_str());
    assert_eq!(s09.actor.kind, agentdock_core::ActorKind::Adapter);
    assert_eq!(env.session_state(&sid), SessionState::Idle);

    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();
    assert_replays(&env.store);
}

/// Values of the host environment that must never appear in a stored error.
fn env_values() -> Vec<String> {
    ["PATH", "HOME", "USERPROFILE", "TEMP", "TMPDIR"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .filter(|v| v.len() >= 8)
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn launch_failure_is_recorded_as_failed() {
    let env = Env::new("exit early");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let mut cfg = env.config(mock_agent(), "exit-early", &[]);
    cfg.known_secrets = vec![format!("sk-ant-{}", "0".repeat(24))];
    let sid = cfg.session_id.clone();
    let err = launch_with(&env, cfg, &handler).await.expect_err("fails");
    assert!(matches!(err, OrchestratorError::LaunchFailed(_)), "{err:?}");

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    assert_eq!(
        types(&ses),
        ["session.created", "session.state_changed"],
        "no capabilities, no S04"
    );
    assert_eq!(
        transitions(&ses),
        [t("starting", "failed", "launch_failed")]
    );
    let s03 = ses[1];
    assert_eq!(s03.actor.kind, agentdock_core::ActorKind::Orchestrator);
    assert_eq!(s03.payload["outcome"], "failed");
    let error = s03.payload["error"].to_string();
    assert!(s03.payload["error"]["code"].is_string());
    for value in env_values() {
        assert!(!error.contains(&value), "error leaks an environment value");
    }
    assert!(!error.contains("sk-ant-"));
    assert_eq!(env.session_state(&sid), SessionState::Failed);
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn protocol_v2_agent_fails_launch() {
    let env = Env::new("v2");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let cfg = env.config(mock_agent(), "wrong-version", &[]);
    let sid = cfg.session_id.clone();
    assert!(launch_with(&env, cfg, &handler).await.is_err());

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    assert_eq!(
        transitions(&ses),
        [t("starting", "failed", "launch_failed")]
    );
    assert_eq!(ses.last().unwrap().payload["outcome"], "failed");
    assert_eq!(env.session_state(&sid), SessionState::Failed);
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn process_exit_mid_turn_disconnects() {
    let env = Env::new("exit mid turn");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let cfg = env.config(mock_agent(), "exit-mid-turn", &[]);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;

    let err = rt.prompt("go", PromptOrigin::Orchestrator).await;
    assert!(err.is_err(), "{err:?}");
    let (reason, _) = wait_unexpected(&rt).await;
    assert!(
        matches!(reason, CloseReason::ProcessExited { .. }),
        "{reason:?}"
    );

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let last = last_transition(&ses);
    assert_eq!(
        transitions(&[last]),
        [t("active", "disconnected", "process_exited")]
    );
    assert_eq!(last.actor.kind, agentdock_core::ActorKind::Adapter);
    assert_eq!(delta_text(&ses), "partial reply", "text flushed before S12");
    let s12 = ses.iter().position(|e| e.seq == last.seq).unwrap();
    assert!(ses[..s12]
        .iter()
        .any(|e| e.event_type.as_str() == "session.message_delta"));
    assert!(handler.calls().is_empty(), "not awaiting permission");
    assert_eq!(env.session_state(&sid), SessionState::Disconnected);
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversize_line_is_protocol_error() {
    let env = Env::new("oversize");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let cfg = env.config(mock_agent(), "oversize", &[]);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;

    assert!(rt.prompt("go", PromptOrigin::User).await.is_err());
    let (reason, _) = wait_unexpected(&rt).await;
    assert_eq!(reason, CloseReason::LineTooLong);

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let last = last_transition(&ses);
    assert_eq!(
        transitions(&[last]),
        [t("active", "failed", "protocol_error")]
    );
    assert_eq!(last.payload["outcome"], "failed");
    assert_eq!(last.actor.kind, agentdock_core::ActorKind::Adapter);
    assert_eq!(env.session_state(&sid), SessionState::Failed);
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn flood_is_coalesced() {
    let env = Env::new("flood");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let cfg = env.config(mock_agent(), "flood", &[]);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;

    let (_, stop) = rt.prompt("flood", PromptOrigin::User).await.unwrap();
    assert_eq!(stop, StopReason::EndTurn);

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let deltas: Vec<_> = ses
        .iter()
        .filter(|e| e.event_type.as_str() == "session.message_delta")
        .collect();
    assert!(deltas.len() < 1000, "{} deltas", deltas.len());
    let text = delta_text(&ses);
    assert_eq!(text.len(), 100_000);
    assert_eq!(text, "0123456789".repeat(10_000));
    let chunks: u64 = deltas
        .iter()
        .map(|e| e.payload["coalesced_chunks"].as_u64().unwrap())
        .sum();
    // Every chunk is counted; a delta made only of carried-over text counts as 1
    // (`OutputGovernor` reports `max(1, chunks since the last delta)`).
    let deltas_n = u64::try_from(deltas.len()).unwrap();
    assert!(
        (10_000..=10_000 + deltas_n).contains(&chunks),
        "{chunks} chunks over {deltas_n} deltas"
    );
    assert_eq!(
        transitions(&[last_transition(&ses)]),
        [t("active", "idle", "turn_ended")]
    );
    assert_eq!(env.session_state(&sid), SessionState::Idle);

    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn secret_echo_is_redacted_in_store() {
    let env = Env::new("secret");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let cfg = env.config(mock_agent(), "secret-echo", &[]);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;

    rt.prompt("echo a token", PromptOrigin::User).await.unwrap();

    let evs = env.events();
    for e in &evs {
        let json = serde_json::to_string(e).unwrap();
        assert!(!json.contains("ghp_0"), "token stored in seq {}", e.seq);
    }
    let ses = of_session(&evs, &sid);
    let flagged = ses.iter().any(|e| {
        e.event_type.as_str() == "session.message_delta"
            && e.redaction
                .applied_rules
                .iter()
                .any(|r| r == "github_token")
    });
    assert!(flagged, "a delta lists github_token");
    assert_eq!(delta_text(&ses), "token [REDACTED:github_token] end");
    assert_eq!(env.session_state(&sid), SessionState::Idle);

    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tool_call_raw_io_goes_to_artifact() {
    let env = Env::new("raw io");
    let handler = FakeHandler::new(Mode::Allow, &env.store);
    let cfg = env.config(mock_agent(), "permission", &[]);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;

    let (_, stop) = rt
        .prompt("run the tests", PromptOrigin::User)
        .await
        .unwrap();
    assert_eq!(stop, StopReason::EndTurn);

    let evs = env.events();
    for e in &evs {
        let json = serde_json::to_string(e).unwrap();
        assert!(
            !json.contains("cargo test"),
            "rawInput inline in seq {}",
            e.seq
        );
        assert!(
            !json.contains("rawInput"),
            "rawInput inline in seq {}",
            e.seq
        );
    }
    let ses = of_session(&evs, &sid);
    let calls: Vec<_> = ses
        .iter()
        .filter(|e| e.event_type.as_str() == "session.tool_call")
        .collect();
    assert_eq!(calls.len(), 2, "tool_call and tool_call_update");
    let first = &calls[0].payload;
    assert_eq!(first["tool_call_id"], "call_1");
    assert_eq!(first["title"], "Run tests");
    assert_eq!(first["kind"], "execute");
    assert_eq!(first["status"], "pending");
    assert_eq!(calls[1].payload["status"], "completed");
    assert!(
        calls[1].payload.get("raw_io").is_none(),
        "no raw I/O, no artifact"
    );

    let raw = &first["raw_io"];
    let rel = raw["path"].as_str().unwrap();
    assert!(rel.starts_with("sha256/") && !rel.contains('\\') && !rel.contains(".."));
    let file = env.artifacts.root().join(rel);
    let bytes = std::fs::read(&file).unwrap();
    assert_eq!(raw["bytes"].as_u64().unwrap(), bytes.len() as u64);
    let stored: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(stored["rawInput"]["command"], "cargo test");
    // Outside the repository and outside the agent's working directory.
    let repo = std::fs::canonicalize(env!("CARGO_MANIFEST_DIR"))
        .unwrap()
        .join("..")
        .join("..");
    let repo = std::fs::canonicalize(repo).unwrap();
    let file = std::fs::canonicalize(file).unwrap();
    assert!(!file.starts_with(&repo), "artifact inside the repository");
    assert!(!file.starts_with(std::fs::canonicalize(&env.workdir).unwrap()));

    assert_eq!(delta_text(&ses), "approved");
    assert_eq!(handler.count(|c| matches!(c, Call::Permission { .. })), 1);
    assert_eq!(env.session_state(&sid), SessionState::Idle);
    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn permission_is_delegated_not_answered() {
    let env = Env::new("delegated");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let cfg = env.config(mock_agent(), "permission", &[]);
    let sid = cfg.session_id.clone();
    let rt = Arc::new(launch(&env, cfg, &handler).await);

    let turn = tokio::spawn({
        let rt = Arc::clone(&rt);
        async move { rt.prompt("run the tests", PromptOrigin::User).await }
    });
    let deadline = Instant::now() + LONG;
    while handler.count(|c| matches!(c, Call::Permission { .. })) == 0 {
        assert!(Instant::now() < deadline, "handler never called");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Not answered by the runtime: the turn is still running.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !turn.is_finished(),
        "the permission was answered by someone"
    );
    assert_eq!(env.session_state(&sid), SessionState::Active);

    rt.cancel().await.unwrap();
    let (_, stop) = tokio::time::timeout(LONG, turn)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(stop, StopReason::Cancelled);

    let evs = env.events();
    assert!(
        evs.iter()
            .all(|e| !e.event_type.as_str().starts_with("approval.")),
        "approval events are P4-3's"
    );
    assert_eq!(handler.count(|c| matches!(c, Call::Permission { .. })), 1);
    assert_eq!(handler.count(|c| *c == Call::TurnCancel), 1);
    let ses = of_session(&evs, &sid);
    let last = last_transition(&ses);
    assert_eq!(transitions(&[last]), [t("active", "idle", "turn_ended")]);
    assert_eq!(last.payload["stop_reason"], "cancelled");
    assert_eq!(env.session_state(&sid), SessionState::Idle);
    rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unknown_updates_are_ignored_not_fatal() {
    let env = Env::new("unknown");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let cfg = env.config(mock_agent(), "unknown-notification", &[]);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;

    let (_, stop) = rt.prompt("hello", PromptOrigin::User).await.unwrap();
    assert_eq!(stop, StopReason::EndTurn);

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let after_ready: Vec<String> = types(&ses).into_iter().skip(3).collect();
    let mut kinds = after_ready.clone();
    kinds.sort();
    kinds.dedup();
    assert_eq!(
        kinds,
        [
            "session.message_delta",
            "session.prompt_submitted",
            "session.state_changed"
        ],
        "{after_ready:?}"
    );
    assert_eq!(delta_text(&ses), "update with _metahello");
    for e in &evs {
        assert!(!serde_json::to_string(e).unwrap().contains("_meta\":"));
        assert!(!serde_json::to_string(e)
            .unwrap()
            .contains("agentdock-mock\""));
    }
    assert_eq!(env.session_state(&sid), SessionState::Idle);
    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_persists_before_session_cancel() {
    let env = Env::new("cancel order");
    // §6 says 300 ms; 1 s (about five 200 ms chunks of `slow`) keeps the test stable when the
    // mock is slowed down by a loaded machine (300 ms failed once with all tests in parallel).
    let handler = FakeHandler::with_delays(
        Mode::Passive,
        &env.store,
        Duration::from_millis(1000),
        Duration::ZERO,
    );
    let mut cfg = env.config(mock_agent(), "slow", &[]);
    cfg.limits = quick_limits();
    let sid = cfg.session_id.clone();
    let rt = Arc::new(launch(&env, cfg, &handler).await);

    let turn = tokio::spawn({
        let rt = Arc::clone(&rt);
        async move { rt.prompt("slowly", PromptOrigin::User).await }
    });
    let deadline = Instant::now() + LONG;
    loop {
        let evs = env.events();
        let n = of_session(&evs, &sid)
            .iter()
            .filter(|e| e.event_type.as_str() == "session.message_delta")
            .count();
        if n >= 2 {
            break;
        }
        assert!(Instant::now() < deadline, "no deltas");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    rt.cancel().await.unwrap();
    let (_, stop) = tokio::time::timeout(LONG, turn)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(stop, StopReason::Cancelled);

    let (before, after, ended) = handler.cancel_probe.lock().unwrap().unwrap();
    assert!(!ended, "the turn ended before the handler returned");
    assert!(
        after > before,
        "no delta was written while the handler ran ({before} -> {after}): session/cancel was sent too early"
    );
    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let last = last_transition(&ses);
    assert_eq!(transitions(&[last]), [t("active", "idle", "turn_ended")]);
    assert_eq!(last.payload["stop_reason"], "cancelled");
    assert_eq!(last.actor.kind, agentdock_core::ActorKind::Adapter);
    assert_eq!(env.session_state(&sid), SessionState::Idle);
    rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_idle_writes_s06_not_disconnected() {
    let env = Env::new("shutdown idle");
    let handler = FakeHandler::new(Mode::Recording, &env.store);
    let exe = unique_mock_copy(&env.dir, "idle");
    let cfg = env.config(exe.clone(), "echo", &[]);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;
    assert!(image_running(&exe));

    rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let last = last_transition(&ses);
    assert_eq!(
        transitions(&[last]),
        [t("idle", "closed", "session_closed")]
    );
    assert_eq!(last.actor.kind, agentdock_core::ActorKind::Orchestrator);
    assert_eq!(last.payload["outcome"], "cancelled");
    assert!(ses.last().unwrap().seq == last.seq, "nothing after S06");

    let gone = gone_within(Duration::from_secs(15), || image_running(&exe)).await;
    if !gone {
        force_kill_image(&exe);
    }
    assert!(gone, "the agent process is still running");
    // The `Closed { ShutDown }` of our own shutdown is never reported.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(rt.unexpected_close().borrow().is_none());
    assert!(handler
        .calls()
        .iter()
        .all(|c| !matches!(c, Call::SessionClosed(_))));

    let head = env
        .store
        .head_seq(&agentdock_core::AuthorityId::local())
        .unwrap();
    rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_eq!(
        env.store
            .head_seq(&agentdock_core::AuthorityId::local())
            .unwrap(),
        head,
        "a second shutdown writes nothing"
    );
    let evs = env.events();
    assert!(transitions(&of_session(&evs, &sid))
        .iter()
        .all(|(_, to, _)| to != "disconnected"));
    assert!(rt.unexpected_close().borrow().is_none());
    assert_eq!(env.session_state(&sid), SessionState::Closed);
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_mid_turn_cancels_then_closes() {
    let env = Env::new("shutdown turn");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let mut cfg = env.config(mock_agent(), "slow", &[]);
    cfg.limits = quick_limits();
    let sid = cfg.session_id.clone();
    let rt = Arc::new(launch(&env, cfg, &handler).await);

    let turn = tokio::spawn({
        let rt = Arc::clone(&rt);
        async move { rt.prompt("slowly", PromptOrigin::User).await }
    });
    env.wait_state(&sid, SessionState::Active, LONG).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    rt.shutdown(SessionOutcome::Abandoned).await.unwrap();
    let (_, stop) = tokio::time::timeout(LONG, turn)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(stop, StopReason::Cancelled);

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let tr = transitions(&ses);
    assert_eq!(
        tr[tr.len() - 2..],
        [
            t("active", "idle", "turn_ended"),
            t("idle", "closed", "session_closed")
        ]
    );
    let changes: Vec<_> = ses
        .iter()
        .filter(|e| e.event_type.as_str() == "session.state_changed")
        .collect();
    let s09 = changes[changes.len() - 2];
    let s06 = changes[changes.len() - 1];
    assert_eq!(s09.payload["stop_reason"], "cancelled");
    assert_eq!(s09.actor.kind, agentdock_core::ActorKind::Adapter);
    assert_eq!(s06.actor.kind, agentdock_core::ActorKind::Orchestrator);
    assert_eq!(s06.payload["outcome"], "abandoned");
    assert!(!tr.contains(&t("active", "disconnected", "process_exited")));
    assert!(rt.unexpected_close().borrow().is_none());
    assert_eq!(env.session_state(&sid), SessionState::Closed);
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_outcome_is_the_argument() {
    let env = Env::new("outcomes");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let outcomes = [
        SessionOutcome::Succeeded,
        SessionOutcome::Failed,
        SessionOutcome::Cancelled,
        SessionOutcome::Abandoned,
        SessionOutcome::Superseded,
    ];
    let mut closed: Vec<(SessionId, SessionOutcome)> = vec![];
    for outcome in outcomes {
        let cfg = env.config(mock_agent(), "echo", &[]);
        let sid = cfg.session_id.clone();
        let rt = launch(&env, cfg, &handler).await;
        rt.shutdown(outcome).await.unwrap();
        closed.push((sid, outcome));
    }
    // One session left `disconnected` by its agent, then closed with `Superseded` (S21).
    let cfg = env.config(mock_agent(), "exit-mid-turn", &[]);
    let gone = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;
    assert!(rt.prompt("go", PromptOrigin::User).await.is_err());
    env.wait_state(&gone, SessionState::Disconnected, LONG)
        .await;
    rt.shutdown(SessionOutcome::Superseded).await.unwrap();

    let evs = env.events();
    for (sid, outcome) in &closed {
        let ses = of_session(&evs, sid);
        let last = last_transition(&ses);
        assert_eq!(
            transitions(&[last]),
            [t("idle", "closed", "session_closed")]
        );
        assert_eq!(
            last.payload["outcome"],
            serde_json::to_value(outcome).unwrap()
        );
        assert_eq!(env.session_state(sid), SessionState::Closed);
    }
    let ses = of_session(&evs, &gone);
    let last = last_transition(&ses);
    assert_eq!(
        transitions(&[last]),
        [t("disconnected", "closed", "superseded")]
    );
    assert_eq!(last.payload["outcome"], "superseded");
    assert_eq!(last.actor.kind, agentdock_core::ActorKind::Orchestrator);
    assert_eq!(env.session_state(&gone), SessionState::Closed);
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closed_while_awaiting_permission_calls_handler_once() {
    let env = Env::new("closed awaiting");
    let handler = FakeHandler::with_delays(
        Mode::Recording,
        &env.store,
        Duration::ZERO,
        Duration::from_millis(200),
    );
    let gate = env.dir.path().join("fault gate");
    let arg = format!("exit@{}", gate.display());
    let cfg = env.config(mock_agent(), "permission-fault", &["--arg", &arg]);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;
    env.set_running();
    *handler.unexpected_probe.lock().unwrap() = Some(rt.unexpected_close());

    // The agent exits only once the handler recorded S10, not after a fixed delay.
    let release = async {
        let deadline = Instant::now() + LONG;
        while env.session_state(&sid) != SessionState::AwaitingPermission {
            assert!(Instant::now() < deadline, "S10 was never written");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        std::fs::write(&gate, b"go").unwrap();
    };
    let (result, ()) = tokio::join!(rt.prompt("run the tests", PromptOrigin::User), release);
    assert!(result.is_err(), "{result:?}");
    let (reason, seen_at) = wait_unexpected(&rt).await;
    assert!(
        matches!(reason, CloseReason::ProcessExited { .. }),
        "{reason:?}"
    );

    let closes: Vec<_> = handler
        .calls()
        .into_iter()
        .filter(|c| matches!(c, Call::SessionClosed(_)))
        .collect();
    assert_eq!(closes.len(), 1, "{closes:?}");
    assert!(matches!(
        closes[0],
        Call::SessionClosed(CloseReason::ProcessExited { .. })
    ));
    let returned_at = handler.closed_returned_at.lock().unwrap().unwrap();
    assert!(seen_at >= returned_at);
    assert_eq!(
        *handler.unexpected_none_at_return.lock().unwrap(),
        Some(true),
        "unexpected_close fired before the handler returned"
    );

    let evs = env.events();
    let tr = transitions(&of_session(&evs, &sid));
    assert_eq!(
        tr[tr.len() - 2..],
        [
            t("active", "awaiting_permission", "permission_requested"),
            t("awaiting_permission", "disconnected", "process_exited")
        ],
        "only the handler's S16 after S10; no S08/S12 by the runtime"
    );
    assert_eq!(env.session_state(&sid), SessionState::Disconnected);
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closed_after_turn_cancel_still_calls_handler() {
    let env = Env::new("closed after cancel");
    let handler = FakeHandler::new(Mode::Recording, &env.store);
    let cfg = env.config(mock_agent(), "scripted", &[]);
    let sid = cfg.session_id.clone();
    let rt = Arc::new(launch(&env, cfg, &handler).await);
    env.set_running();

    let target = env.workdir.join("edit me.txt");
    let prompt = format!("EDIT-PATH: {}\nON-CANCEL: exit", target.display());
    let turn = tokio::spawn({
        let rt = Arc::clone(&rt);
        async move { rt.prompt(&prompt, PromptOrigin::User).await }
    });
    env.wait_state(&sid, SessionState::AwaitingPermission, LONG)
        .await;
    rt.cancel().await.unwrap();
    let (reason, _) = wait_unexpected(&rt).await;
    assert!(
        matches!(reason, CloseReason::ProcessExited { .. }),
        "{reason:?}"
    );
    assert!(tokio::time::timeout(LONG, turn)
        .await
        .unwrap()
        .unwrap()
        .is_err());

    let approvals = env.store.approvals_of(&env.task).unwrap();
    assert_eq!(approvals.len(), 1);
    assert_eq!(
        approvals[0].state,
        agentdock_core::ApprovalState::Cancelled,
        "resolved by the turn cancel, before the agent exited"
    );
    let closes: Vec<_> = handler
        .calls()
        .into_iter()
        .filter(|c| matches!(c, Call::SessionClosed(_)))
        .collect();
    assert_eq!(closes.len(), 1, "{closes:?}");
    assert!(matches!(
        closes[0],
        Call::SessionClosed(CloseReason::ProcessExited { .. })
    ));
    let evs = env.events();
    let ses = of_session(&evs, &sid);
    assert_eq!(
        transitions(&[last_transition(&ses)]),
        [t("awaiting_permission", "disconnected", "process_exited")]
    );
    assert!(!target.exists(), "the edit never happened");
    assert_eq!(env.session_state(&sid), SessionState::Disconnected);
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn launch_abort_writes_failed_cancelled() {
    let env = Env::new("abort");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let exe = unique_mock_copy(&env.dir, "hang");
    let cfg = env.config(exe.clone(), "hang-init", &[]);
    let sid = cfg.session_id.clone();
    let (abort_tx, abort) = watch::channel(false);
    let flip = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        abort_tx.send_replace(true);
        abort_tx
    });
    let result = SessionRuntime::launch(
        Arc::clone(&env.store),
        Arc::clone(&env.artifacts),
        cfg,
        Arc::clone(&handler) as Arc<dyn agentdock_orchestrator::PermissionHandler>,
        abort,
    )
    .await;
    let _abort_tx = flip.await.unwrap();
    assert!(
        matches!(result, Err(OrchestratorError::Aborted)),
        "{:?}",
        result.err()
    );

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    assert_eq!(types(&ses), ["session.created", "session.state_changed"]);
    assert_eq!(
        transitions(&ses),
        [t("starting", "failed", "launch_failed")]
    );
    assert_eq!(ses[1].payload["outcome"], "cancelled");
    assert_eq!(ses[1].actor.kind, agentdock_core::ActorKind::Orchestrator);

    let gone = gone_within(Duration::from_secs(15), || image_running(&exe)).await;
    if !gone {
        force_kill_image(&exe);
    }
    assert!(gone, "the agent process is still running");
    assert_eq!(env.session_state(&sid), SessionState::Failed);
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn close_disconnected_after_restart() {
    let env = Env::new("close disconnected");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let cfg = env.config(mock_agent(), "exit-mid-turn", &[]);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;
    assert!(rt.prompt("go", PromptOrigin::User).await.is_err());
    env.wait_state(&sid, SessionState::Disconnected, LONG).await;
    drop(rt); // as after a host restart: no runtime object for the session

    SessionRuntime::close_disconnected(Arc::clone(&env.store), &sid, SessionOutcome::Abandoned)
        .await
        .unwrap();
    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let last = last_transition(&ses);
    assert_eq!(
        transitions(&[last]),
        [t("disconnected", "closed", "abandoned")]
    );
    assert_eq!(last.payload["outcome"], "abandoned");
    assert_eq!(last.actor.kind, agentdock_core::ActorKind::Orchestrator);

    let head = env
        .store
        .head_seq(&agentdock_core::AuthorityId::local())
        .unwrap();
    SessionRuntime::close_disconnected(Arc::clone(&env.store), &sid, SessionOutcome::Abandoned)
        .await
        .unwrap();
    assert_eq!(
        env.store
            .head_seq(&agentdock_core::AuthorityId::local())
            .unwrap(),
        head
    );

    // An idle session is not closed through this path.
    let cfg = env.config(mock_agent(), "echo", &[]);
    let idle = cfg.session_id.clone();
    let live = launch(&env, cfg, &handler).await;
    let head = env
        .store
        .head_seq(&agentdock_core::AuthorityId::local())
        .unwrap();
    let err = SessionRuntime::close_disconnected(
        Arc::clone(&env.store),
        &idle,
        SessionOutcome::Abandoned,
    )
    .await;
    assert!(
        matches!(err, Err(OrchestratorError::NotDisconnected)),
        "{err:?}"
    );
    assert_eq!(
        env.store
            .head_seq(&agentdock_core::AuthorityId::local())
            .unwrap(),
        head
    );
    live.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_eq!(env.session_state(&sid), SessionState::Closed);
    assert_eq!(env.session_state(&idle), SessionState::Closed);
    assert_replays(&env.store);
}

/// #83 item 9: another thread has the store. On a runtime with this one thread the future that
/// makes it let go runs only if the close waits for the store somewhere else.
#[tokio::test(flavor = "current_thread")]
async fn close_disconnected_does_not_block_the_runtime() {
    let env = Env::new("close off the runtime");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let cfg = env.config(mock_agent(), "exit-mid-turn", &[]);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;
    assert!(rt.prompt("go", PromptOrigin::User).await.is_err());
    env.wait_state(&sid, SessionState::Disconnected, LONG).await;
    drop(rt);

    let (locked, has_store) = tokio::sync::oneshot::channel();
    let (let_go, told) = std::sync::mpsc::channel::<()>();
    let store = Arc::clone(&env.store);
    let holder = std::thread::spawn(move || {
        store
            .transact(|_| {
                locked.send(()).unwrap();
                Ok(told.recv_timeout(LONG).is_ok())
            })
            .unwrap()
    });
    has_store.await.unwrap();
    let close =
        SessionRuntime::close_disconnected(Arc::clone(&env.store), &sid, SessionOutcome::Abandoned);
    let let_go = async { let_go.send(()).unwrap_or_default() };
    let (closed, ()) = tokio::join!(biased; close, let_go);
    closed.unwrap();
    assert!(
        holder.join().unwrap(),
        "the close blocked the runtime thread"
    );
    assert_eq!(env.session_state(&sid), SessionState::Closed);
    assert_replays(&env.store);
}

// ---- P3-10b: session launch snapshot (`session.config_reported`) ---------------------------

type Ev = agentdock_core::EventEnvelope;

/// The session's `session.config_reported` events.
fn config_events<'a>(ses: &[&'a Ev]) -> Vec<&'a Ev> {
    ses.iter()
        .copied()
        .filter(|e| e.event_type.as_str() == "session.config_reported")
        .collect()
}

/// The `session_ready` snapshot is the event right before S02, in the same transaction.
fn ready_snapshot<'a>(ses: &[&'a Ev]) -> &'a Ev {
    let s02 = ses
        .iter()
        .position(|e| e.payload["trigger"] == "session_ready" && e.payload["to"] == "idle")
        .expect("S02");
    let snap = ses[s02 - 1];
    assert_eq!(snap.event_type.as_str(), "session.config_reported");
    assert_eq!(snap.payload["trigger"], "session_ready");
    // Adjacent in the whole log (no other writer between them), not only within the session.
    assert_eq!(
        snap.seq + 1,
        ses[s02].seq,
        "snapshot at seq n, S02 at n + 1"
    );
    assert_eq!(snap.actor.kind, agentdock_core::ActorKind::Adapter);
    snap
}

fn reported(v: &serde_json::Value, value: &str, source: &str) {
    assert_eq!(v["status"], "reported", "{v}");
    assert_eq!(v["value"], value, "{v}");
    assert_eq!(v["source"], source, "{v}");
}

fn unknown(v: &serde_json::Value) {
    assert_eq!(v, &serde_json::json!({"status": "unknown"}));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn snapshot_written_with_s02_in_one_tx() {
    let env = Env::new("snapshot");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let cfg = env.config(mock_agent(), "modes", &[]);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let snap = ready_snapshot(&ses);
    reported(&snap.payload["permission_mode"], "ask", "acp_session_modes");
    assert!(snap.payload.get("requested_permission_mode").is_none());
    assert_eq!(config_events(&ses).len(), 1);
    let row = env.store.session_config(&sid).unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(row.snapshot.as_ref().unwrap()).unwrap(),
        snap.payload
    );

    rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&env.store);
}

/// The mock's `set-calls` text only proves the request was sent; that it was sent before S02 is
/// shown by the store: S02 is the event right after the snapshot that already records the mode
/// as set, and `launch` writes them only after `session/set_mode` answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requested_mode_is_set_before_ready() {
    let env = Env::new("set mode");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let mut cfg = env.config(mock_agent(), "modes", &[]);
    cfg.permission_mode = Some("code".into());
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let snap = ready_snapshot(&ses);
    assert_eq!(snap.payload["requested_permission_mode"], "code");
    reported(
        &snap.payload["permission_mode"],
        "code",
        "acp_session_modes",
    );

    // The first prompt of `modes` reports `current_mode_update{code}`: identical, so nothing.
    rt.prompt("hi", PromptOrigin::User).await.unwrap();
    let evs = env.events();
    let ses = of_session(&evs, &sid);
    assert_eq!(delta_text(&ses), "set-calls: set_mode code");
    assert_eq!(config_events(&ses).len(), 1);
    let row = env.store.session_config(&sid).unwrap().unwrap();
    assert!(!row.mode_drifted());

    rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requested_mode_via_config_option_reports_its_source() {
    let env = Env::new("set option");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let mut cfg = env.config(mock_agent(), "config-options", &[]);
    cfg.permission_mode = Some("code".into());
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let snap = ready_snapshot(&ses);
    assert_eq!(snap.payload["requested_permission_mode"], "code");
    reported(
        &snap.payload["permission_mode"],
        "code",
        "acp_config_options",
    );

    rt.prompt("hi", PromptOrigin::User).await.unwrap();
    let evs = env.events();
    let text = delta_text(&of_session(&evs, &sid));
    assert_eq!(text, "set-calls: set_config_option mode=code");
    assert!(!text.contains("set_mode"));

    rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unoffered_mode_fails_launch() {
    let env = Env::new("no such mode");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let exe = unique_mock_copy(&env.dir, "plan");
    let mut cfg = env.config(exe.clone(), "modes", &[]);
    cfg.permission_mode = Some("plan".into());
    let sid = cfg.session_id.clone();
    let err = launch_with(&env, cfg, &handler).await.unwrap_err();
    assert!(matches!(err, OrchestratorError::LaunchFailed(_)), "{err:?}");

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    assert_eq!(
        transitions(&ses),
        [t("starting", "failed", "launch_failed")]
    );
    let last = last_transition(&ses);
    assert_eq!(last.payload["error"]["code"], "permission_mode_unavailable");
    assert_eq!(last.payload["outcome"], "failed");
    assert!(config_events(&ses).is_empty());
    assert_eq!(env.session_state(&sid), SessionState::Failed);
    let gone = gone_within(Duration::from_secs(15), || image_running(&exe)).await;
    if !gone {
        force_kill_image(&exe);
    }
    assert!(gone, "the agent process is still running");
    assert_replays(&env.store);
}

/// The methods in a `--record` file, `session/set_mode` with its mode.
fn methods(record: &std::path::Path) -> Vec<String> {
    let text = std::fs::read_to_string(record).unwrap();
    text.lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .map(|m| match m["params"]["modeId"].as_str() {
            Some(mode) => format!("{} {mode}", m["method"].as_str().unwrap()),
            None => m["method"].as_str().unwrap().to_owned(),
        })
        .collect()
}

/// AgentDock picks the mode of a review session only: a coding session without a saved mode gets
/// no `session/set_mode`, not even when the agent changes its mode by itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_a_review_session_is_put_in_an_asking_mode() {
    let modes = "auto,read-only,acceptEdits;drift=1";
    let set_read_only = vec!["session/set_mode read-only"];
    for (role, saved, set) in [
        (SessionRole::Primary, None, vec![]),
        (SessionRole::Repair, None, vec![]),
        (SessionRole::Review, None, set_read_only.clone()),
        // The adapter's saved mode never reaches a reviewer.
        (SessionRole::Review, Some("acceptEdits"), set_read_only),
    ] {
        let env = Env::new("mode by role");
        let handler = FakeHandler::new(Mode::Passive, &env.store);
        let record = env.dir.path().join("received.ndjson");
        let extra = ["--modes", modes, "--record", record.to_str().unwrap()];
        let mut cfg = env.config(mock_agent(), "echo", &extra);
        cfg.role = role;
        cfg.permission_mode = saved.map(str::to_owned);
        let sid = cfg.session_id.clone();
        let rt = launch(&env, cfg, &handler).await;
        rt.prompt("hi", PromptOrigin::User).await.unwrap();
        // The reset of the drift that comes with the first turn.
        let resets = set.clone();
        let want: Vec<&str> = ["initialize", "session/new"]
            .into_iter()
            .chain(set)
            .chain(["session/prompt"])
            .chain(resets)
            .collect();
        assert_eq!(methods(&record), want, "{role:?} {saved:?}");
        let evs = env.events();
        let snap = ready_snapshot(&of_session(&evs, &sid)).payload.clone();
        let requested = snap.get("requested_permission_mode");
        if role == SessionRole::Review {
            assert_eq!(requested.unwrap(), "read-only");
            // Ready, the drift, and back.
            let deadline = Instant::now() + Duration::from_secs(30);
            let modes = loop {
                let evs = env.events();
                let modes: Vec<_> = config_events(&of_session(&evs, &sid))
                    .iter()
                    .map(|e| e.payload["permission_mode"]["value"].clone())
                    .collect();
                if modes.len() == 3 {
                    break modes;
                }
                assert!(Instant::now() < deadline, "{modes:?}");
                tokio::time::sleep(Duration::from_millis(20)).await;
            };
            assert_eq!(modes, ["read-only", "auto", "read-only"]);
        } else {
            assert_eq!(requested, None, "{role:?}");
            reported(&snap["permission_mode"], "auto", "acp_session_modes");
        }
        rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
        assert_replays(&env.store);
    }
}

/// No asking mode on offer: a review session fails before S02, also when the saved mode is one
/// the agent does offer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_review_session_never_falls_back_to_the_saved_mode() {
    let env = Env::new("no asking mode");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let record = env.dir.path().join("received.ndjson");
    let extra = [
        "--modes",
        "auto,acceptEdits",
        "--record",
        record.to_str().unwrap(),
    ];
    let mut cfg = env.config(mock_agent(), "echo", &extra);
    cfg.role = SessionRole::Review;
    cfg.permission_mode = Some("acceptEdits".into());
    let sid = cfg.session_id.clone();
    let err = launch_with(&env, cfg, &handler).await.unwrap_err();
    assert!(matches!(err, OrchestratorError::LaunchFailed(_)), "{err:?}");
    assert_eq!(methods(&record), ["initialize", "session/new"]);
    let evs = env.events();
    let ses = of_session(&evs, &sid);
    assert_eq!(
        transitions(&ses),
        [t("starting", "failed", "launch_failed")]
    );
    let error = &last_transition(&ses).payload["error"];
    assert_eq!(error["code"], "permission_mode_unavailable");
    assert_replays(&env.store);
}

/// Every way `launch` sets a requested mode: `session/set_mode` (scenarios with `modes`) and
/// `session/set_config_option` on the category `mode` option (scenarios with `configOptions`).
/// Each pair is (scenario that accepts the switch, scenario that refuses it, source reported).
const MODE_PATHS: [(&str, &str, &str); 2] = [
    ("modes", "modes-locked", "acp_session_modes"),
    (
        "config-options",
        "config-options-locked",
        "acp_config_options",
    ),
];

/// The agent offers the mode but refuses to switch (`modes-locked`, `config-options-locked`):
/// on every set path the launch fails before S02, so the first prompt can never run in a mode
/// other than the requested one. A set sent after S02, or its error ignored, leaves an idle
/// session instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rejected_mode_fails_launch() {
    for (_, scenario, _) in MODE_PATHS {
        let env = Env::new("mode refused");
        let handler = FakeHandler::new(Mode::Passive, &env.store);
        let exe = unique_mock_copy(&env.dir, scenario);
        let mut cfg = env.config(exe.clone(), scenario, &[]);
        cfg.permission_mode = Some("code".into());
        let sid = cfg.session_id.clone();
        let err = launch_with(&env, cfg, &handler).await.expect_err(scenario);
        assert!(
            matches!(err, OrchestratorError::LaunchFailed(_)),
            "{scenario}: {err:?}"
        );

        let evs = env.events();
        let ses = of_session(&evs, &sid);
        assert_eq!(
            transitions(&ses),
            [t("starting", "failed", "launch_failed")],
            "{scenario}"
        );
        let last = last_transition(&ses);
        assert_eq!(
            last.payload["error"]["code"], "permission_mode_rejected",
            "{scenario}"
        );
        assert_eq!(last.payload["outcome"], "failed", "{scenario}");
        assert!(config_events(&ses).is_empty(), "{scenario}");
        assert_eq!(env.session_state(&sid), SessionState::Failed, "{scenario}");
        let gone = gone_within(Duration::from_secs(15), || image_running(&exe)).await;
        if !gone {
            force_kill_image(&exe);
        }
        assert!(gone, "{scenario}: the agent process is still running");
        assert_replays(&env.store);
    }
}

/// The order itself, without a failure: with `--arg <file>` the mock writes each set request
/// to the file as soon as it arrives and answers 1.5 s later. While the request is recorded but
/// not answered, the session must still be `starting` with no S02; S02 follows the answer. On
/// every set path (a set sent after S02 is recorded only once the session is already idle).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requested_mode_is_answered_before_s02() {
    for (scenario, _, source) in MODE_PATHS {
        let env = Env::new("mode order");
        let handler = FakeHandler::new(Mode::Passive, &env.store);
        let record = env.dir.path().join(format!("set requests {scenario}.log"));
        let record_arg = record.to_str().unwrap().to_owned();
        let mut cfg = env.config(mock_agent(), scenario, &["--arg", &record_arg]);
        cfg.permission_mode = Some("code".into());
        let sid = cfg.session_id.clone();

        let watch = async {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !record.exists() {
                assert!(
                    Instant::now() < deadline,
                    "{scenario}: no set request recorded"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            // Recorded, not yet answered: nothing of S02 may exist.
            let evs = env.events();
            let ses = of_session(&evs, &sid);
            let early = transitions(&ses);
            assert!(early.is_empty(), "{scenario}: {early:?}");
            assert!(config_events(&ses).is_empty(), "{scenario}");
            assert_eq!(
                env.session_state(&sid),
                SessionState::Starting,
                "{scenario}"
            );
        };
        let (rt, ()) = tokio::join!(launch_with(&env, cfg, &handler), watch);
        let rt = rt.expect(scenario);

        let recorded = std::fs::read_to_string(&record).unwrap();
        let expected = match scenario {
            "modes" => "set_mode code",
            _ => "set_config_option mode=code",
        };
        assert_eq!(
            recorded.lines().collect::<Vec<_>>(),
            [expected],
            "{scenario}"
        );
        let evs = env.events();
        let ses = of_session(&evs, &sid);
        assert_eq!(
            transitions(&ses),
            [t("starting", "idle", "session_ready")],
            "{scenario}"
        );
        let snap = ready_snapshot(&ses);
        reported(&snap.payload["permission_mode"], "code", source);
        rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
        assert_replays(&env.store);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unknown_values_recorded_as_unknown() {
    let env = Env::new("unknown");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let cfg = env.config(mock_agent(), "no-modes", &[]);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    // The mock's `initialize` has no `agentInfo`.
    let caps = ses
        .iter()
        .find(|e| e.event_type.as_str() == "session.capabilities_detected")
        .unwrap();
    assert!(caps.payload["snapshot"].get("agent_info").is_none());
    let snap = ready_snapshot(&ses);
    for key in ["permission_mode", "model", "effort", "agent_version"] {
        unknown(&snap.payload[key]);
    }

    rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn never_sets_model_or_effort() {
    let env = Env::new("no model set");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let cfg = env.config(mock_agent(), "config-options", &[]);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;

    rt.prompt("hi", PromptOrigin::User).await.unwrap();
    let evs = env.events();
    let ses = of_session(&evs, &sid);
    assert_eq!(delta_text(&ses), "set-calls: none");
    let snap = ready_snapshot(&ses);
    reported(
        &snap.payload["permission_mode"],
        "ask",
        "acp_config_options",
    );
    reported(&snap.payload["model"], "mock-model-a", "acp_config_options");
    reported(&snap.payload["effort"], "medium", "acp_config_options");
    unknown(&snap.payload["agent_version"]);

    rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agent_mode_change_recorded_once() {
    let env = Env::new("mode change");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let cfg = env.config(mock_agent(), "modes", &[]);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;

    // Only the first prompt sends `current_mode_update{code}`.
    rt.prompt("one", PromptOrigin::User).await.unwrap();
    rt.prompt("two", PromptOrigin::User).await.unwrap();
    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let configs = config_events(&ses);
    assert_eq!(configs.len(), 2, "session_ready + one agent_update");
    let update = configs[1];
    assert_eq!(update.payload["trigger"], "agent_update");
    assert_eq!(update.actor.kind, agentdock_core::ActorKind::Adapter);
    reported(
        &update.payload["permission_mode"],
        "code",
        "acp_session_modes",
    );
    let row = env.store.session_config(&sid).unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(row.snapshot.as_ref().unwrap()).unwrap(),
        update.payload,
        "the projection holds the latest snapshot"
    );
    assert!(!row.mode_drifted(), "no mode was requested");

    rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn permission_request_count_projected() {
    let env = Env::new("perm count");
    let handler = FakeHandler::new(Mode::Recording, &env.store);
    let cfg = env.config(mock_agent(), "permission", &[]);
    let sid = cfg.session_id.clone();
    let rt = Arc::new(launch(&env, cfg, &handler).await);
    env.set_running();
    let before = env.store.session_config(&sid).unwrap().unwrap();
    assert_eq!(before.permission_requests_received, 0);

    let turn = tokio::spawn({
        let rt = Arc::clone(&rt);
        async move { rt.prompt("run the tests", PromptOrigin::User).await }
    });
    env.wait_state(&sid, SessionState::AwaitingPermission, LONG)
        .await;
    let row = env.store.session_config(&sid).unwrap().unwrap();
    assert_eq!(row.permission_requests_received, 1);
    assert!(!row.edits_without_permission());

    rt.cancel().await.unwrap();
    let (_, stop) = tokio::time::timeout(LONG, turn)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(stop, StopReason::Cancelled);
    rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    let after = env.store.session_config(&sid).unwrap().unwrap();
    assert_eq!(after.permission_requests_received, 1);
    assert_replays(&env.store);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn edits_without_permission_flag() {
    let env = Env::new("unasked edit");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let cfg = env.config(mock_agent(), "scripted", &[]);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;
    let before = env.store.session_config(&sid).unwrap().unwrap();
    assert!(!before.edits_without_permission());

    let target = env.workdir.join("edit me.txt");
    let prompt = format!("EDIT-UNASKED: {}", target.display());
    let (_, stop) = rt.prompt(&prompt, PromptOrigin::User).await.unwrap();
    assert_eq!(stop, StopReason::EndTurn);
    let row = env.store.session_config(&sid).unwrap().unwrap();
    assert_eq!(row.permission_requests_received, 0);
    assert!(row.edits_without_permission());
    assert!(handler.calls().is_empty(), "no permission was requested");
    assert!(!target.exists());

    rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&env.store);
}

/// Keeps what each permission request carried of the earlier report and answers `cancelled`: the
/// mock then ends the turn without a final status for the tool call.
struct Reports(Mutex<Vec<Option<ReportedCall>>>);

impl PermissionHandler for Reports {
    fn on_permission(&self, ctx: PermissionContext) -> BoxFut<'_> {
        self.0.lock().unwrap().push(ctx.reported);
        ctx.connection
            .respond_permission(ctx.ticket, PermissionDecision::Cancelled)
            .unwrap();
        Box::pin(async {})
    }
    fn on_turn_cancel(&self, _: SessionId) -> BoxFut<'_> {
        Box::pin(async {})
    }
    fn on_session_closed(&self, _: SessionId, _: CloseReason) -> BoxFut<'_> {
        Box::pin(async {})
    }
}

/// One turn per `CODEX-PATCH` value, in one session; the report each request carried.
async fn reports_of(name: &str, patches: &[serde_json::Value]) -> Vec<Option<ReportedCall>> {
    let env = Env::new(name);
    let handler = Arc::new(Reports(Mutex::new(vec![])));
    let (_abort_tx, abort) = watch::channel(false);
    let rt = SessionRuntime::launch(
        Arc::clone(&env.store),
        Arc::clone(&env.artifacts),
        env.config(mock_agent(), "scripted", &[]),
        Arc::clone(&handler) as Arc<dyn PermissionHandler>,
        abort,
    )
    .await
    .expect("launch");
    for patch in patches {
        let prompt = format!("CODEX-PATCH: {patch}");
        let turn = rt.prompt(&prompt, PromptOrigin::User);
        assert_eq!(
            tokio::time::timeout(LONG, turn).await.unwrap().unwrap().1,
            StopReason::Cancelled
        );
    }
    rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_replays(&env.store);
    let mut got = handler.0.lock().unwrap();
    std::mem::take(&mut *got)
}

fn codex_delete(reported_id: &str) -> serde_json::Value {
    json!({"reported_id": reported_id, "locations": [{"path": "gone.txt"}],
           "content": [{"type": "diff", "path": "gone.txt", "oldText": "old", "newText": ""}]})
}

fn emptied() -> Option<ReportedCall> {
    Some(ReportedCall {
        changes: vec![("gone.txt".into(), ReportedEffect::Emptied)],
        more: false,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_permission_context_carries_the_earlier_report() {
    let got = reports_of("reported", &[codex_delete("call_1")]).await;
    assert_eq!(got, [emptied()]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_report_of_the_previous_turn_is_gone() {
    // The second turn asks for `call_1` again and reports only another call.
    let turns = [codex_delete("call_1"), codex_delete("call_2")];
    assert_eq!(
        reports_of("reported stale", &turns).await,
        [emptied(), None]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn another_call_s_report_is_not_used() {
    let turns = [codex_delete("call_2"), codex_delete("call_1")];
    assert_eq!(
        reports_of("reported other", &turns).await,
        [None, emptied()]
    );
}
