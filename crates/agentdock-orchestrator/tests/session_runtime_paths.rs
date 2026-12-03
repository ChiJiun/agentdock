//! P3-5b, beyond the §6 table: the §5A paths of `SessionRuntime` that the 20 tests of
//! `session_runtime_mock.rs` do not reach (S08, S11 → S18, S15, the shutdown-timeout hand-over of
//! an `awaiting_permission` session, an error answer to `session/prompt`, and the P3-5a
//! redaction fallback recorded as `output_limited { redaction_fallback }`), and the regression
//! tests of the #115 review (redaction rules of launch events, the `TurnCancelled` limit, the
//! artifact root check, an artifact write failure; round 2: a limit between turns, dropped
//! `prompt` / `launch` futures; round 3: `shutdown` racing a `prompt`, output after `shutdown`,
//! text between turns flushed when idle). Kept in a separate binary so that the §7 count of
//! `session_runtime_mock` stays 20.

mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agentdock_acp::{CloseReason, StopReason};
use agentdock_core::{ActorKind, SessionOutcome, SessionState};
use agentdock_orchestrator::{OrchestratorError, PromptOrigin, SessionConfig, SessionRuntime};
use common::*;
use tokio::sync::watch;

const LONG: Duration = Duration::from_secs(30);

async fn launch(env: &Env, cfg: SessionConfig, handler: &Arc<FakeHandler>) -> SessionRuntime {
    let (_abort_tx, abort) = watch::channel(false);
    SessionRuntime::launch(
        Arc::clone(&env.store),
        Arc::clone(&env.artifacts),
        cfg,
        Arc::clone(handler) as Arc<dyn agentdock_orchestrator::PermissionHandler>,
        abort,
    )
    .await
    .expect("launch")
}

async fn wait_unexpected(rt: &SessionRuntime) -> CloseReason {
    let mut rx = rt.unexpected_close();
    let got = tokio::time::timeout(LONG, rx.wait_for(Option::is_some))
        .await
        .expect("unexpected_close within the limit")
        .expect("watch open")
        .clone()
        .unwrap();
    got
}

async fn wait_permission_forwarded(handler: &FakeHandler) {
    let deadline = Instant::now() + LONG;
    while handler.count(|c| matches!(c, Call::Permission { .. })) == 0 {
        assert!(Instant::now() < deadline, "permission never forwarded");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn assert_gone(exe: &Path) {
    let gone = gone_within(Duration::from_secs(15), || image_running(exe)).await;
    if !gone {
        force_kill_image(exe);
    }
    assert!(gone, "the agent process is still running");
}

/// §5A row C2 step 4: the turn ends while the session is `awaiting_permission` (the approval was
/// cancelled by the handler, not S14) → S15 `awaiting_permission → idle (turn_ended)`, adapter.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn turn_cancel_while_awaiting_permission_writes_s15() {
    let env = Env::new("s15");
    let handler = FakeHandler::new(Mode::Recording, &env.store);
    let cfg = env.config(mock_agent(), "scripted", &[]);
    let sid = cfg.session_id.clone();
    let rt = Arc::new(launch(&env, cfg, &handler).await);
    env.set_running();

    let target = env.workdir.join("edit me.txt");
    let prompt = format!("EDIT-PATH: {}\nON-CANCEL: end", target.display());
    let turn = tokio::spawn({
        let rt = Arc::clone(&rt);
        async move { rt.prompt(&prompt, PromptOrigin::User).await }
    });
    env.wait_state(&sid, SessionState::AwaitingPermission, LONG)
        .await;
    rt.cancel().await.unwrap();
    let (_, stop) = tokio::time::timeout(LONG, turn)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(stop, StopReason::Cancelled);

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let last = last_transition(&ses);
    assert_eq!(
        transitions(&[last]),
        [t("awaiting_permission", "idle", "turn_ended")]
    );
    assert_eq!(last.actor.kind, ActorKind::Adapter);
    assert_eq!(last.payload["stop_reason"], "cancelled");
    assert!(!target.exists());
    assert_eq!(env.session_state(&sid), SessionState::Idle);

    rt.shutdown(SessionOutcome::Cancelled).await.unwrap();
    assert_eq!(env.session_state(&sid), SessionState::Closed);
    assert_replays(&env.store);
}

/// The agent answers `session/prompt` with a JSON-RPC error: treated as a protocol error (S13,
/// adapter, `outcome: failed`), reported once, and the process is stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn prompt_error_is_a_protocol_error() {
    let env = Env::new("prompt error");
    let handler = FakeHandler::new(Mode::Recording, &env.store);
    let exe = unique_mock_copy(&env.dir, "prompterr");
    let mut cfg = env.config(exe.clone(), "prompt-error", &[]);
    // The facade's text of the agent's error is "agent returned error -32603: boom"; known
    // secrets need 8 characters, so the secret is the tail (#115 review B2: S13 stores the rules
    // that fired on its error message).
    cfg.known_secrets = vec!["-32603: boom".into()];
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;

    let err = rt.prompt("hi", PromptOrigin::User).await.unwrap_err();
    assert!(matches!(err, OrchestratorError::Agent(_)), "{err:?}");
    let reason = wait_unexpected(&rt).await;
    assert!(
        matches!(reason, CloseReason::ProtocolError(_)),
        "{reason:?}"
    );

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let last = last_transition(&ses);
    assert_eq!(
        transitions(&[last]),
        [t("active", "failed", "protocol_error")]
    );
    assert_eq!(last.actor.kind, ActorKind::Adapter);
    assert_eq!(last.payload["outcome"], "failed");
    assert_eq!(last.payload["error"]["code"], "prompt_failed");
    assert!(
        !last.payload.to_string().contains("boom"),
        "{}",
        last.payload
    );
    assert!(
        last.redaction
            .applied_rules
            .contains(&"known_secret".to_owned()),
        "{:?}",
        last.redaction.applied_rules
    );
    assert_gone(&exe).await;
    // The `Closed` of the stop that follows is not written or reported again.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let after = env.events();
    assert_eq!(after.len(), evs.len());
    assert_eq!(env.session_state(&sid), SessionState::Failed);
    rt.shutdown(SessionOutcome::Failed).await.unwrap();
    assert_eq!(
        env.events().len(),
        evs.len(),
        "shutdown of a failed session writes nothing"
    );
    assert_replays(&env.store);
}

/// §5A row A1 for `idle`: the agent dies between turns → S08 `idle → disconnected`, adapter.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_process_exit_writes_s08() {
    let env = Env::new("s08");
    let handler = FakeHandler::new(Mode::Recording, &env.store);
    let exe = unique_mock_copy(&env.dir, "s08");
    let cfg = env.config(exe.clone(), "echo", &[]);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;
    assert!(image_running(&exe));

    force_kill_image(&exe);
    let reason = wait_unexpected(&rt).await;
    assert!(
        matches!(reason, CloseReason::ProcessExited { .. }),
        "{reason:?}"
    );
    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let last = last_transition(&ses);
    assert_eq!(
        transitions(&[last]),
        [t("idle", "disconnected", "process_exited")]
    );
    assert_eq!(last.actor.kind, ActorKind::Adapter);
    assert!(handler
        .calls()
        .iter()
        .all(|c| !matches!(c, Call::SessionClosed(_))));
    assert!(matches!(
        rt.prompt("again", PromptOrigin::User).await,
        Err(OrchestratorError::Closed | OrchestratorError::NotIdle(_))
    ));

    // §5A row H5 through `shutdown`: S21 `disconnected → closed (abandoned)`.
    rt.shutdown(SessionOutcome::Abandoned).await.unwrap();
    let evs = env.events();
    let last = last_transition(&of_session(&evs, &sid));
    assert_eq!(
        transitions(&[last]),
        [t("disconnected", "closed", "abandoned")]
    );
    assert_eq!(last.payload["outcome"], "abandoned");
    assert_replays(&env.store);
}

/// §5A row H2, timeout: the agent ignores `session/cancel` → S11 `active → suspended` then S18
/// `suspended → closed`, both orchestrator, before the process is stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_active_timeout_writes_s11_then_s18() {
    let env = Env::new("s11 s18");
    // Passive: the permission is forwarded but nothing is recorded, so the session stays active.
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let exe = unique_mock_copy(&env.dir, "ignore");
    let cfg = env.config(exe.clone(), "scripted", &[]);
    let sid = cfg.session_id.clone();
    let rt = Arc::new(launch(&env, cfg, &handler).await);

    let target = env.workdir.join("edit me.txt");
    let prompt = format!("EDIT-PATH: {}\nON-CANCEL: ignore", target.display());
    let turn = tokio::spawn({
        let rt = Arc::clone(&rt);
        async move { rt.prompt(&prompt, PromptOrigin::User).await }
    });
    wait_permission_forwarded(&handler).await;
    assert_eq!(env.session_state(&sid), SessionState::Active);

    let started = Instant::now();
    rt.shutdown(SessionOutcome::Abandoned).await.unwrap();
    assert!(
        started.elapsed() >= Duration::from_secs(4),
        "waited for cancel_ack"
    );
    assert!(tokio::time::timeout(LONG, turn)
        .await
        .unwrap()
        .unwrap()
        .is_err());

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let tr = transitions(&ses);
    assert_eq!(
        tr[tr.len() - 2..],
        [
            t("active", "suspended", "task_interrupted"),
            t("suspended", "closed", "session_closed"),
        ]
    );
    let last = last_transition(&ses);
    assert_eq!(last.actor.kind, ActorKind::Orchestrator);
    assert_eq!(last.payload["outcome"], "abandoned");
    assert!(tr.iter().all(|(_, to, _)| to != "disconnected"));
    assert_gone(&exe).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(rt.unexpected_close().borrow().is_none());
    assert_replays(&env.store);
}

/// §5A row H3, timeout: approval already cancelled, the agent ignores `session/cancel` → the
/// process is stopped, the handler writes S16 (`on_session_closed(ShutDown)`), then S21.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_awaiting_timeout_hands_close_to_handler() {
    let env = Env::new("h3 timeout");
    let handler = FakeHandler::new(Mode::Recording, &env.store);
    let exe = unique_mock_copy(&env.dir, "h3");
    let cfg = env.config(exe.clone(), "scripted", &[]);
    let sid = cfg.session_id.clone();
    let rt = Arc::new(launch(&env, cfg, &handler).await);
    env.set_running();

    let target = env.workdir.join("edit me.txt");
    let prompt = format!("EDIT-PATH: {}\nON-CANCEL: ignore", target.display());
    let turn = tokio::spawn({
        let rt = Arc::clone(&rt);
        async move { rt.prompt(&prompt, PromptOrigin::User).await }
    });
    env.wait_state(&sid, SessionState::AwaitingPermission, LONG)
        .await;
    assert!(matches!(
        rt.shutdown(SessionOutcome::Abandoned).await,
        Err(OrchestratorError::ApprovalPending)
    ));
    rt.cancel().await.unwrap();
    rt.shutdown(SessionOutcome::Abandoned).await.unwrap();
    assert!(tokio::time::timeout(LONG, turn)
        .await
        .unwrap()
        .unwrap()
        .is_err());

    let closes: Vec<_> = handler
        .calls()
        .into_iter()
        .filter(|c| matches!(c, Call::SessionClosed(_)))
        .collect();
    assert_eq!(closes.len(), 1, "{closes:?}");
    assert!(matches!(
        closes[0],
        Call::SessionClosed(CloseReason::ShutDown)
    ));
    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let tr = transitions(&ses);
    assert_eq!(
        tr[tr.len() - 2..],
        [
            t("awaiting_permission", "disconnected", "process_exited"),
            t("disconnected", "closed", "abandoned"),
        ]
    );
    let last = last_transition(&ses);
    assert_eq!(last.actor.kind, ActorKind::Orchestrator);
    assert_eq!(last.payload["outcome"], "abandoned");
    assert_gone(&exe).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(rt.unexpected_close().borrow().is_none());
    assert_replays(&env.store);
}

/// A long `Cookie` header value with no safe cut point (like `value_of` in
/// `agentdock-core/tests/output_governor.rs`).
fn cookie_value(len: usize) -> String {
    let mut v = String::new();
    let mut i = 0;
    while v.len() < len {
        v.push_str(&format!("c{i}=v{i}; "));
        i += 1;
    }
    v.truncate(len);
    v
}

/// P3-5a fail-closed fallback (`GovernorOutput::Suppressed`) → `session.output_limited {
/// limit: redaction_fallback, action: truncated }` (orchestrator), with the turn-wide
/// cumulative `dropped_bytes`; nothing of the value reaches the store; the turn ends normally.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn redaction_fallback_is_recorded_as_output_limited() {
    let env = Env::new("fallback");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let cfg = env.config(mock_agent(), "scripted", &[]);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;

    let value = cookie_value(9000);
    let (_, stop) = rt
        .prompt(&format!("SAY: Cookie: {value}"), PromptOrigin::User)
        .await
        .unwrap();
    assert_eq!(stop, StopReason::EndTurn);

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let limited: Vec<_> = ses
        .iter()
        .filter(|e| e.event_type.as_str() == "session.output_limited")
        .collect();
    assert_eq!(limited.len(), 1, "one Suppressed, one event");
    let p = &limited[0].payload;
    assert_eq!(p["limit"], "redaction_fallback");
    assert_eq!(p["action"], "truncated");
    assert!(p["dropped_bytes"].as_u64().unwrap() > 0, "{p}");
    assert_eq!(limited[0].actor.kind, ActorKind::Orchestrator);
    // After the delta that carries the truncation, never before it.
    let first_delta = ses
        .iter()
        .filter(|e| e.event_type.as_str() == "session.message_delta")
        .map(|e| e.seq)
        .min()
        .expect("a delta");
    assert!(limited[0].seq > first_delta);
    assert!(applied_rules(&ses).contains("truncated"));
    // No part of the cookie value is stored anywhere.
    for e in &evs {
        let json = serde_json::to_string(e).unwrap();
        assert!(!json.contains("c100=v100"), "seq {} leaks the value", e.seq);
    }
    assert_eq!(
        transitions(&[last_transition(&ses)]),
        [t("active", "idle", "turn_ended")]
    );
    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();
    assert_replays(&env.store);
}

/// #115 review B2: the rules that fired while scrubbing the snapshot and the S03 error are the
/// `redaction.applied_rules` of those events. `auth-required`: `initialize` offers the auth method
/// `mock-login`, then `session/new` fails with "Authentication required".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn launch_events_store_their_redaction_rules() {
    let env = Env::new("auth rules");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let mut cfg = env.config(mock_agent(), "auth-required", &[]);
    cfg.known_secrets = vec!["mock-login".into(), "Authentication".into()];
    let sid = cfg.session_id.clone();
    let (_abort_tx, abort) = watch::channel(false);
    let err = SessionRuntime::launch(
        Arc::clone(&env.store),
        Arc::clone(&env.artifacts),
        cfg,
        Arc::clone(&handler) as Arc<dyn agentdock_orchestrator::PermissionHandler>,
        abort,
    )
    .await
    .expect_err("session/new fails");
    assert!(matches!(err, OrchestratorError::LaunchFailed(_)), "{err:?}");

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let known = "known_secret".to_owned();
    let caps = ses
        .iter()
        .find(|e| e.event_type.as_str() == "session.capabilities_detected")
        .expect("capabilities_detected");
    assert!(
        caps.redaction.applied_rules.contains(&known),
        "{:?}",
        caps.redaction.applied_rules
    );
    let s03 = last_transition(&ses);
    assert_eq!(
        transitions(&[s03]),
        [t("starting", "failed", "launch_failed")]
    );
    assert!(
        s03.redaction.applied_rules.contains(&known),
        "{:?}",
        s03.redaction.applied_rules
    );
    for e in &ses {
        let json = serde_json::to_string(&e.payload).unwrap();
        assert!(!json.contains("mock-login"), "seq {} leaks", e.seq);
        assert!(!json.contains("Authentication"), "seq {} leaks", e.seq);
    }
    assert_replays(&env.store);
}

/// #115 review suggestion 4: the governor's `TurnCancelled` limit → `output_limited {
/// max_turn_bytes, turn_cancelled }`, the turn is cancelled through the handler exactly once,
/// and the agent's `cancelled` ends the turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn turn_byte_limit_cancels_the_turn_once() {
    let env = Env::new("turn cancelled");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    // `slow` sends 50 × "chunk N " 200 ms apart and answers `session/cancel` with `cancelled`.
    let mut cfg = env.config(mock_agent(), "slow", &[]);
    cfg.limits.max_turn_bytes = 40;
    cfg.on_limit = agentdock_core::output::LimitAction::TurnCancelled;
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;

    let (_, stop) = tokio::time::timeout(LONG, rt.prompt("go", PromptOrigin::User))
        .await
        .expect("turn ends")
        .unwrap();
    assert_eq!(stop, StopReason::Cancelled);
    assert_eq!(handler.count(|c| matches!(c, Call::TurnCancel)), 1);

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let limited: Vec<_> = ses
        .iter()
        .filter(|e| e.event_type.as_str() == "session.output_limited")
        .collect();
    assert_eq!(limited.len(), 1, "{limited:?}");
    assert_eq!(limited[0].payload["limit"], "max_turn_bytes");
    assert_eq!(limited[0].payload["action"], "turn_cancelled");
    assert_eq!(limited[0].actor.kind, ActorKind::Orchestrator);
    let last = last_transition(&ses);
    assert_eq!(transitions(&[last]), [t("active", "idle", "turn_ended")]);
    assert_eq!(last.payload["stop_reason"], "cancelled");
    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();
    assert_replays(&env.store);
}

/// #115 review suggestion 5: an artifact directory inside the agent's working directory is
/// refused before anything is written or spawned.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn artifact_root_inside_the_workdir_is_refused() {
    let env = Env::new("artifact root");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let inside = agentdock_store::ArtifactStore::open(&env.workdir.join("artifacts")).unwrap();
    let cfg = env.config(mock_agent(), "echo", &[]);
    let sid = cfg.session_id.clone();
    let before = env.events().len();
    let (_abort_tx, abort) = watch::channel(false);
    let err = SessionRuntime::launch(
        Arc::clone(&env.store),
        Arc::new(inside),
        cfg,
        Arc::clone(&handler) as Arc<dyn agentdock_orchestrator::PermissionHandler>,
        abort,
    )
    .await
    .expect_err("refused");
    assert!(
        matches!(err, OrchestratorError::InvalidConfig(_)),
        "{err:?}"
    );
    let evs = env.events();
    assert_eq!(evs.len(), before);
    assert!(of_session(&evs, &sid).is_empty());
}

/// #115 review suggestion 6: the raw I/O artifact cannot be written → the tool call is still
/// recorded (without `raw_io`), the turn ends, and the prompt reports the write failure.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn artifact_failure_keeps_the_tool_call() {
    let env = Env::new("artifact failure");
    let handler = FakeHandler::new(Mode::Allow, &env.store);
    let cfg = env.config(mock_agent(), "permission", &[]);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;
    // `put` creates `sha256/<xx>/` under the root: a file named `sha256` makes it fail.
    let blocker = env.artifacts.root().join("sha256");
    assert!(!blocker.exists());
    std::fs::write(&blocker, b"not a directory").unwrap();

    let err = rt
        .prompt("run the tests", PromptOrigin::User)
        .await
        .expect_err("the artifact write failed");
    assert!(matches!(err, OrchestratorError::WriteFailed(_)), "{err:?}");

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let calls: Vec<_> = ses
        .iter()
        .filter(|e| e.event_type.as_str() == "session.tool_call")
        .collect();
    assert_eq!(calls.len(), 2, "tool_call and tool_call_update");
    assert_eq!(calls[0].payload["tool_call_id"], "call_1");
    assert!(calls.iter().all(|c| c.payload.get("raw_io").is_none()));
    for e in &evs {
        let json = serde_json::to_string(e).unwrap();
        assert!(
            !json.contains("cargo test"),
            "rawInput inline in seq {}",
            e.seq
        );
    }
    assert_eq!(
        transitions(&[last_transition(&ses)]),
        [t("active", "idle", "turn_ended")]
    );
    assert_eq!(env.session_state(&sid), SessionState::Idle);
    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();
    assert_replays(&env.store);
}

/// Polls `f` every 20 ms until it is true; panics after `LONG`.
async fn eventually(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + LONG;
    while !f() {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn has_event(env: &Env, sid: &agentdock_core::SessionId, event_type: &str) -> bool {
    let evs = env.events();
    let found = of_session(&evs, sid)
        .iter()
        .any(|e| e.event_type.as_str() == event_type);
    found
}

/// #115 round 2 review, suggestion 2: agent text between turns (`early-update` sends a chunk
/// right after `session/new`) hits the `TurnCancelled` turn-byte limit → stored as
/// `output_limited { truncated }` without a turn, nothing is cancelled, and the next turn starts
/// with a clean governor (its text is stored, no limit carries over).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn limit_between_turns_does_not_stop_the_next_turn() {
    let env = Env::new("between turns");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let mut cfg = env.config(mock_agent(), "early-update", &[]);
    // "early update" is 12 bytes; the next turn's echo of "hi" is 2.
    cfg.limits.max_turn_bytes = 8;
    cfg.on_limit = agentdock_core::output::LimitAction::TurnCancelled;
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;
    eventually("the early update reaches the store", || {
        has_event(&env, &sid, "session.output_limited")
    })
    .await;

    let (turn, stop) = rt.prompt("hi", PromptOrigin::User).await.unwrap();
    assert_eq!(stop, StopReason::EndTurn);
    assert_eq!(handler.count(|c| matches!(c, Call::TurnCancel)), 0);

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let limited: Vec<_> = ses
        .iter()
        .filter(|e| e.event_type.as_str() == "session.output_limited")
        .collect();
    assert_eq!(limited.len(), 1, "{limited:?}");
    assert!(limited[0]
        .payload
        .get("turn_id")
        .is_none_or(|v| v.is_null()));
    assert_eq!(limited[0].payload["limit"], "max_turn_bytes");
    assert_eq!(limited[0].payload["action"], "truncated");
    let turn_id = serde_json::to_value(&turn).unwrap();
    let in_turn: Vec<_> = ses
        .iter()
        .copied()
        .filter(|e| e.payload["turn_id"] == turn_id)
        .collect();
    assert_eq!(delta_text(&in_turn), "hi");
    let last = last_transition(&ses);
    assert_eq!(transitions(&[last]), [t("active", "idle", "turn_ended")]);
    assert_eq!(last.payload["stop_reason"], "end_turn");
    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();
    assert_replays(&env.store);
}

/// #115 round 2 review, suggestion 1: a `prompt` future dropped right after it started does not
/// leave the session `active`: its turn still runs to S09, and the next prompt works.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropped_prompt_still_ends_its_turn() {
    let env = Env::new("dropped prompt");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let cfg = env.config(mock_agent(), "echo", &[]);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;

    let early = tokio::time::timeout(
        Duration::from_millis(1),
        rt.prompt("dropped", PromptOrigin::User),
    )
    .await;
    assert!(early.is_err(), "a turn cannot finish within 1 ms");
    eventually("the dropped prompt's turn ends", || {
        let evs = env.events();
        let ses = of_session(&evs, &sid);
        let submitted = ses
            .iter()
            .filter(|e| e.event_type.as_str() == "session.prompt_submitted")
            .count();
        let ended = ses
            .iter()
            .filter(|e| e.payload["trigger"] == "turn_ended")
            .count();
        submitted == 1 && ended == 1
    })
    .await;
    assert_eq!(env.session_state(&sid), SessionState::Idle);

    let (_, stop) = rt.prompt("again", PromptOrigin::User).await.unwrap();
    assert_eq!(stop, StopReason::EndTurn);
    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();
    assert_replays(&env.store);
}

/// #115 round 2 review, suggestion 1: a `launch` future dropped right after it started does not
/// leave the session `starting`: the launch finishes in its own task, sees that nobody waits for
/// it, and shuts the session down (S06, outcome `cancelled`) and the process with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropped_launch_is_shut_down() {
    let env = Env::new("dropped launch");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let exe = unique_mock_copy(&env.dir, "droplaunch");
    let cfg = env.config(exe.clone(), "echo", &[]);
    let sid = cfg.session_id.clone();
    let (_abort_tx, abort) = watch::channel(false);
    let early = tokio::time::timeout(
        Duration::from_millis(1),
        SessionRuntime::launch(
            Arc::clone(&env.store),
            Arc::clone(&env.artifacts),
            cfg,
            Arc::clone(&handler) as Arc<dyn agentdock_orchestrator::PermissionHandler>,
            abort,
        ),
    )
    .await;
    assert!(early.is_err(), "a launch cannot finish within 1 ms");
    eventually("the dropped launch is closed", || {
        env.store
            .session_info(&sid)
            .unwrap()
            .is_some_and(|i| i.state == SessionState::Closed)
    })
    .await;
    let evs = env.events();
    let ses = of_session(&evs, &sid);
    assert_eq!(
        transitions(&ses),
        [
            t("starting", "idle", "session_ready"),
            t("idle", "closed", "session_closed"),
        ]
    );
    let last = last_transition(&ses);
    assert_eq!(last.payload["outcome"], "cancelled");
    assert_eq!(last.actor.kind, ActorKind::Orchestrator);
    assert_gone(&exe).await;
    assert_replays(&env.store);
}

/// #115 round 3 review B1: `shutdown` racing a `prompt`. Over 40 sessions with varied order and
/// delays, every run is one of: shutdown first (the prompt gets `Err(Closed)` and the agent never
/// sees it: no S05, or S05 then S09 `cancelled` without any agent text), or prompt first (its
/// turn ends with S09, then S06). Never S11 / `suspended`, and nothing after `closed`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_racing_a_prompt_never_reaches_the_agent_after_closed() {
    let env = Env::new("shutdown race");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let (mut refused, mut refused_after_s05, mut answered) = (0, 0, 0);
    for i in 0..40_u64 {
        let cfg = env.config(mock_agent(), "echo", &[]);
        let sid = cfg.session_id.clone();
        let rt = Arc::new(launch(&env, cfg, &handler).await);
        let delay = Duration::from_micros((i % 10) * 400);
        let prompt = || {
            let rt = Arc::clone(&rt);
            tokio::spawn(async move { rt.prompt("hello there", PromptOrigin::User).await })
        };
        let shutdown = || {
            let rt = Arc::clone(&rt);
            tokio::spawn(async move { rt.shutdown(SessionOutcome::Succeeded).await })
        };
        let (p, s) = if i % 2 == 0 {
            let p = prompt();
            if delay.is_zero() {
                tokio::task::yield_now().await;
            } else {
                tokio::time::sleep(delay).await;
            }
            (p, shutdown())
        } else {
            let s = shutdown();
            if delay.is_zero() {
                tokio::task::yield_now().await;
            } else {
                tokio::time::sleep(delay).await;
            }
            (prompt(), s)
        };
        let shut = tokio::time::timeout(LONG, s).await.unwrap().unwrap();
        let prompted = tokio::time::timeout(LONG, p).await.unwrap().unwrap();
        shut.unwrap_or_else(|e| panic!("round {i}: shutdown failed: {e:?}"));
        // Late writes of the event loop would land after the answers: give them time.
        tokio::time::sleep(Duration::from_millis(100)).await;

        let evs = env.events();
        let ses = of_session(&evs, &sid);
        let last = ses.last().expect("events");
        assert_eq!(
            transitions(&[*last]),
            [t("idle", "closed", "session_closed")],
            "round {i}: the closed transition is the last event: {:?}",
            ses.iter()
                .map(|e| e.event_type.as_str())
                .collect::<Vec<_>>()
        );
        let all = transitions(&ses);
        assert!(
            all.iter().all(|(_, to, _)| to != "suspended"),
            "round {i}: {all:?}"
        );
        match prompted {
            Err(OrchestratorError::Closed) => {
                assert_eq!(delta_text(&ses), "", "round {i}: the agent got the prompt");
                if all.len() == 2 {
                    refused += 1;
                    assert_eq!(
                        all,
                        [
                            t("starting", "idle", "session_ready"),
                            t("idle", "closed", "session_closed"),
                        ],
                        "round {i}"
                    );
                } else {
                    refused_after_s05 += 1;
                    assert_eq!(
                        all,
                        [
                            t("starting", "idle", "session_ready"),
                            t("idle", "active", "prompt_submitted"),
                            t("active", "idle", "turn_ended"),
                            t("idle", "closed", "session_closed"),
                        ],
                        "round {i}"
                    );
                    let ended = ses
                        .iter()
                        .find(|e| e.payload["trigger"] == "turn_ended")
                        .unwrap();
                    assert_eq!(ended.payload["stop_reason"], "cancelled", "round {i}");
                }
            }
            Ok(_) => {
                answered += 1;
                assert_eq!(
                    all,
                    [
                        t("starting", "idle", "session_ready"),
                        t("idle", "active", "prompt_submitted"),
                        t("active", "idle", "turn_ended"),
                        t("idle", "closed", "session_closed"),
                    ],
                    "round {i}"
                );
            }
            Err(e) => panic!("round {i}: unexpected prompt error {e:?}"),
        }
    }
    eprintln!(
        "shutdown race: refused {refused}, refused after S05 {refused_after_s05}, answered {answered}"
    );
    assert_replays(&env.store);
}

/// #115 round 3 review, suggestion 1: agent text that is still arriving when `shutdown` times out
/// on H2 (`cancel_ack` 1 ms) is not written after the session is `closed` (no `message_delta` or
/// `output_limited` after S18).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn output_after_shutdown_is_not_written() {
    let env = Env::new("flood shutdown");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let mut cfg = env.config(mock_agent(), "flood", &[]);
    cfg.timeouts.cancel_ack = Duration::from_millis(1);
    cfg.limits.flush_bytes = 512;
    cfg.limits.flush_interval_ms = 1;
    let sid = cfg.session_id.clone();
    let rt = Arc::new(launch(&env, cfg, &handler).await);
    let turn = tokio::spawn({
        let rt = Arc::clone(&rt);
        async move { rt.prompt("flood", PromptOrigin::User).await }
    });
    eventually("the first delta is stored", || {
        has_event(&env, &sid, "session.message_delta")
    })
    .await;
    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();
    let _ = tokio::time::timeout(LONG, turn).await.unwrap().unwrap();
    // Whatever the event loop still had would be written within this time.
    tokio::time::sleep(Duration::from_millis(500)).await;

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let closed = ses
        .iter()
        .position(|e| e.payload["to"] == "closed")
        .expect("closed");
    let after: Vec<_> = ses[closed + 1..]
        .iter()
        .map(|e| e.event_type.as_str())
        .collect();
    assert!(after.is_empty(), "events after closed: {after:?}");
    assert_eq!(env.session_state(&sid), SessionState::Closed);
    assert_replays(&env.store);
}

/// #115 round 3 review, suggestion 2: text between turns is written once the agent is quiet for
/// a while (no `turn_id`), not kept in the governor until the next prompt starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn text_between_turns_is_flushed_when_idle() {
    let env = Env::new("idle flush");
    let handler = FakeHandler::new(Mode::Passive, &env.store);
    let cfg = env.config(mock_agent(), "early-update", &[]);
    let sid = cfg.session_id.clone();
    let rt = launch(&env, cfg, &handler).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;

    let evs = env.events();
    let ses = of_session(&evs, &sid);
    let deltas: Vec<_> = ses
        .iter()
        .copied()
        .filter(|e| e.event_type.as_str() == "session.message_delta")
        .collect();
    assert_eq!(delta_text(&deltas), "early update");
    assert!(deltas
        .iter()
        .all(|e| e.payload.get("turn_id").is_none_or(|v| v.is_null())));
    assert_eq!(env.session_state(&sid), SessionState::Idle);
    rt.shutdown(SessionOutcome::Succeeded).await.unwrap();
    assert_replays(&env.store);
}
