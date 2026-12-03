//! P3-5b, beyond the §6 table: the §5A paths of `SessionRuntime` that the 20 tests of
//! `session_runtime_mock.rs` do not reach (S08, S11 → S18, S15, the shutdown-timeout hand-over of
//! an `awaiting_permission` session, an error answer to `session/prompt`, and the P3-5a
//! redaction fallback recorded as `output_limited { redaction_fallback }`). Kept in a separate
//! binary so that the §7 count of `session_runtime_mock` stays 20.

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
    let cfg = env.config(exe.clone(), "prompt-error", &[]);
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
