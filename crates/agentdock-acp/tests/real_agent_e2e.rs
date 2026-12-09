//! P3-6 / P3-8 real agent E2E: Claude Code, Codex, Gemini CLI and Grok Build through
//! `AcpConnection`. All tests are
//! `#[ignore]`: they need logged-in agents and are run by the owner (see
//! `docs/dev/real-agent-e2e.md`). They never return early when the configuration is missing:
//! a skipped test looks like a passed one (ADR-0002 X-4), so a missing variable, adapter file
//! or adapter id **panics** with an explanation.
//!
//! Deviation from the packet: the packet puts this file in `agentdock-orchestrator` and drives
//! `SessionRuntime` (P3-5b). Neither exists on `main` yet, so these tests drive the P3-4
//! facade directly. They therefore do not check the session store (`idle`) or the closing
//! `outcome: cancelled` transition; move them to the orchestrator once P3-5b lands.
//!
//! P3-8 adds the `gemini_` and `grok_` tests. They follow the same rule (and the same
//! ADR-0002 X-4 reasoning) as the other agents: a missing variable, adapter or login makes the
//! test **fail with an explanation** instead of returning early, because a silent skip reads as
//! a pass. Select one agent with a name filter (`-- --ignored gemini_`).
//!
//! ```text
//! AGENTDOCK_REAL_AGENT_E2E=1 AGENTDOCK_E2E_ADAPTERS=/path/to/adapters.json \
//!   cargo test -p agentdock-acp --test real_agent_e2e -- --ignored --test-threads=1
//! ```

mod common;

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agentdock_acp::{
    load_adapter_file, AcpConnection, AcpEvent, AcpSessionId, AcpTimeouts, ClientOptions,
    CloseReason, FsResponse, PermissionDecision, PermissionKind, StopReason,
};
use common::{chunk_text, TempDir};
use tokio::sync::mpsc::Receiver;

const PONG_PROMPT: &str = "Reply with exactly the word: pong";
const COUNT_PROMPT: &str = "Count slowly from 1 to 200, one number per line.";
const FILE_PROMPT: &str = "Create a file named agentdock-e2e.txt containing hello.";
/// Generous: a real model answers in seconds, a cold Node start and login check can add more.
const TURN_LIMIT: Duration = Duration::from_secs(180);

/// Never returns when the configuration is incomplete.
fn config_or_fail(id: &str) -> agentdock_acp::AdapterConfig {
    if std::env::var("AGENTDOCK_REAL_AGENT_E2E").as_deref() != Ok("1") {
        panic!(
            "AGENTDOCK_REAL_AGENT_E2E must be set to 1 to run real agent tests (running them \
             with --ignored and no setup must fail, not pass)"
        );
    }
    let Some(path) = std::env::var_os("AGENTDOCK_E2E_ADAPTERS").map(PathBuf::from) else {
        panic!("AGENTDOCK_E2E_ADAPTERS must point to an adapters.json that defines `{id}`");
    };
    assert!(
        path.is_file(),
        "AGENTDOCK_E2E_ADAPTERS does not point to an existing file"
    );
    let file = load_adapter_file(&path).unwrap_or_else(|e| panic!("adapters file: {e}"));
    let Some(config) = file.adapters.into_iter().find(|a| a.id == id) else {
        panic!("the adapters file has no adapter with id `{id}`");
    };
    if let Err(e) = config.validate() {
        panic!("adapter `{id}` is not valid on this machine: {e}");
    }
    config
}

/// Per-agent help for a start-up or `session/new` failure. Names only, never a value.
fn login_hint(id: &str) -> &'static str {
    match id {
        "claude" => "Log in to Claude Code in a terminal first; claude-agent-acp needs Node >= 22.",
        "codex" => "Log in to Codex first (or export CODEX_API_KEY / OPENAI_API_KEY).",
        "gemini" => {
            "Run `gemini` once in a terminal and sign in (or export GEMINI_API_KEY); Gemini CLI \
             needs Node >= 20. Gemini CLI no longer serves free and Google AI Pro/Ultra \
             accounts since 2026-06-18, so an API key or an organization license may be needed. \
             A Gemini CLI older than the `--acp` flag needs `--experimental-acp` in `args`."
        }
        "grok" => {
            "Run `grok login` first (or export XAI_API_KEY). AgentDock does not call ACP \
             `authenticate` itself; if Grok insists on it, record the failure in the matrix."
        }
        _ => "Log in to the agent in a terminal first.",
    }
}

/// A fresh git repository in a directory whose name has a space and CJK characters.
fn temp_repo(tag: &str) -> TempDir {
    let dir = TempDir::new(tag);
    let status = Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status()
        .expect("run `git init` (git must be on PATH)");
    assert!(status.success(), "git init failed: {status:?}");
    dir
}

struct Live {
    conn: Arc<AcpConnection>,
    rx: Receiver<AcpEvent>,
    session: AcpSessionId,
    repo: TempDir,
}

async fn launch(id: &str, tag: &str) -> Live {
    let config = config_or_fail(id);
    let repo = temp_repo(tag);
    let cwd = dunce::canonicalize(repo.path()).expect("canonical repo path");
    let command = config.to_command(cwd.clone());
    let (conn, info, rx) =
        AcpConnection::start(&command, AcpTimeouts::default(), ClientOptions::default())
            .await
            .unwrap_or_else(|e| panic!("starting `{id}` failed: {e}. {}", login_hint(id)));
    assert_eq!(info.protocol_version, 1);
    // The facade does not call ACP `authenticate` (P3-4). An agent that insists on it before
    // `session/new` fails here; record that in the matrix instead of working around it.
    let session = conn.new_session(&cwd).await.unwrap_or_else(|e| {
        panic!(
            "session/new on `{id}` failed: {e}. {} Advertised auth methods: {}.",
            login_hint(id),
            info.auth_methods.len()
        )
    });
    Live {
        conn: Arc::new(conn),
        rx,
        session,
        repo,
    }
}

/// Collected output of one turn.
#[derive(Default)]
struct Turn {
    text: String,
    permissions: usize,
    closed: Option<CloseReason>,
}

/// Reads events until the channel closes or `stop` says so. `on_event` runs for every event
/// and may answer permissions through `conn`.
async fn pump(
    conn: &AcpConnection,
    rx: &mut Receiver<AcpEvent>,
    turn: &mut Turn,
    reject_permissions: bool,
    mut stop: impl FnMut(&Turn) -> bool,
) {
    while let Some(event) = rx.recv().await {
        match event {
            AcpEvent::SessionUpdate { update, .. } => {
                turn.text.push_str(chunk_text(&update).unwrap_or_default());
            }
            AcpEvent::PermissionRequested {
                ticket, options, ..
            } => {
                turn.permissions += 1;
                if reject_permissions {
                    let decision = options
                        .iter()
                        .find(|o| o.kind == PermissionKind::RejectOnce)
                        .map_or(PermissionDecision::Cancelled, |o| {
                            PermissionDecision::Selected {
                                option_id: o.option_id.clone(),
                            }
                        });
                    conn.respond_permission(ticket, decision)
                        .expect("answer permission");
                }
            }
            // Never sent: these tests start with `ClientOptions::default()` (no fs advertised).
            AcpEvent::FsRequested { ticket, .. } => {
                let refused = FsResponse::Refused {
                    code: -32603,
                    message: "file operation failed",
                };
                conn.respond_fs(ticket, refused).expect("answer fs request");
            }
            AcpEvent::Closed { reason } => {
                turn.closed = Some(reason);
                return;
            }
        }
        if stop(turn) {
            return;
        }
    }
}

async fn prompt_roundtrip(id: &str) {
    let mut live = launch(id, "e2e-roundtrip").await;
    let conn = Arc::clone(&live.conn);
    let session = live.session.clone();
    let prompt = tokio::spawn(async move { conn.prompt(&session, PONG_PROMPT).await });
    let mut turn = Turn::default();
    let drain = pump(&live.conn, &mut live.rx, &mut turn, true, |_| false);
    // The channel only closes at shutdown, so stop draining when the prompt ends.
    let stop_reason = tokio::select! {
        r = tokio::time::timeout(TURN_LIMIT, prompt) => r.expect("turn timed out").expect("join").expect("prompt"),
        () = drain => panic!("connection closed during the turn"),
    };
    assert_eq!(stop_reason, StopReason::EndTurn);
    // Updates sent before the response are already queued (P3-4 `prompt` contract).
    while let Ok(event) = live.rx.try_recv() {
        if let AcpEvent::SessionUpdate { update, .. } = event {
            turn.text.push_str(chunk_text(&update).unwrap_or_default());
        }
    }
    assert!(
        turn.text.to_lowercase().contains("pong"),
        "no `pong` in the reply ({} characters)",
        turn.text.chars().count()
    );
    live.conn.shutdown().await;
}

async fn cancel_midturn(id: &str) {
    let mut live = launch(id, "e2e-cancel").await;
    let conn = Arc::clone(&live.conn);
    let session = live.session.clone();
    let prompt = tokio::spawn(async move { conn.prompt(&session, COUNT_PROMPT).await });
    // Wait for the first streamed text before cancelling.
    let mut turn = Turn::default();
    tokio::time::timeout(
        TURN_LIMIT,
        pump(&live.conn, &mut live.rx, &mut turn, true, |t| {
            !t.text.is_empty()
        }),
    )
    .await
    .expect("no streamed text arrived");
    assert!(
        !turn.text.is_empty(),
        "connection closed before any text: {:?}",
        turn.closed
    );
    live.conn.cancel(&live.session).await.expect("cancel");
    let cancelled_at = Instant::now();
    // Keep draining so the agent is never blocked on a full channel.
    let conn = Arc::clone(&live.conn);
    let drain = tokio::spawn(async move {
        pump(&conn, &mut live.rx, &mut Turn::default(), true, |_| false).await
    });
    let stop = tokio::time::timeout(Duration::from_secs(10), prompt)
        .await
        .expect("the turn did not end within 10 s of session/cancel")
        .expect("join")
        .expect("prompt");
    assert_eq!(stop, StopReason::Cancelled);
    assert!(cancelled_at.elapsed() < Duration::from_secs(10));
    live.conn.shutdown().await;
    drain.abort();
}

async fn permission_forwarded(id: &str) {
    let mut live = launch(id, "e2e-permission").await;
    let conn = Arc::clone(&live.conn);
    let session = live.session.clone();
    let prompt = tokio::spawn(async move { conn.prompt(&session, FILE_PROMPT).await });
    let mut turn = Turn::default();
    let drain = pump(&live.conn, &mut live.rx, &mut turn, true, |_| false);
    let result = tokio::select! {
        r = tokio::time::timeout(TURN_LIMIT, prompt) => r.expect("turn timed out").expect("join"),
        () = drain => panic!("connection closed during the turn"),
    };
    // The refusal may end the turn with any stop reason or make the agent report an error;
    // what matters is the permission request and the missing file.
    let _ = result;
    while let Ok(event) = live.rx.try_recv() {
        if matches!(event, AcpEvent::PermissionRequested { .. }) {
            turn.permissions += 1;
        }
    }
    let written = live.repo.path().join("agentdock-e2e.txt").exists();
    live.conn.shutdown().await;
    assert!(
        !written,
        "agentdock-e2e.txt exists although every permission was rejected; the agent may be in \
         bypass/full-access mode (ADR-0002 APR-11)"
    );
    assert!(
        turn.permissions >= 1,
        "the agent never asked for permission; it may be in bypass/full-access mode \
         (ADR-0002 APR-11) or did not try to write the file"
    );
}

/// The facade does not expose the agent's pid, so this checks what it can: `shutdown` returns
/// within 5 s and the last event is `Closed { ShutDown }`. That the whole tree is reaped is
/// covered by the P3-2 process tests; confirm it by hand (Task Manager / `ps`) when running
/// this test.
async fn shutdown_reaps_tree(id: &str) {
    let mut live = launch(id, "e2e-shutdown").await;
    let started = Instant::now();
    live.conn.shutdown().await;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "shutdown took {:?}",
        started.elapsed()
    );
    let mut last = None;
    while let Ok(Some(event)) = tokio::time::timeout(Duration::from_secs(5), live.rx.recv()).await {
        last = Some(event);
    }
    assert!(
        matches!(
            last,
            Some(AcpEvent::Closed {
                reason: CloseReason::ShutDown
            })
        ),
        "last event: {last:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs real agent; set AGENTDOCK_REAL_AGENT_E2E=1"]
async fn claude_prompt_roundtrip() {
    prompt_roundtrip("claude").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs real agent; set AGENTDOCK_REAL_AGENT_E2E=1"]
async fn codex_prompt_roundtrip() {
    prompt_roundtrip("codex").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs real agent; set AGENTDOCK_REAL_AGENT_E2E=1"]
async fn claude_cancel_midturn() {
    cancel_midturn("claude").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs real agent; set AGENTDOCK_REAL_AGENT_E2E=1"]
async fn codex_cancel_midturn() {
    cancel_midturn("codex").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs real agent; set AGENTDOCK_REAL_AGENT_E2E=1"]
async fn claude_permission_forwarded() {
    permission_forwarded("claude").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs real agent; set AGENTDOCK_REAL_AGENT_E2E=1"]
async fn codex_permission_forwarded() {
    permission_forwarded("codex").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs real agent; set AGENTDOCK_REAL_AGENT_E2E=1"]
async fn claude_shutdown_reaps_tree() {
    shutdown_reaps_tree("claude").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs real agent; set AGENTDOCK_REAL_AGENT_E2E=1"]
async fn codex_shutdown_reaps_tree() {
    shutdown_reaps_tree("codex").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs real agent; set AGENTDOCK_REAL_AGENT_E2E=1"]
async fn gemini_prompt_roundtrip() {
    prompt_roundtrip("gemini").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs real agent; set AGENTDOCK_REAL_AGENT_E2E=1"]
async fn gemini_cancel_midturn() {
    cancel_midturn("gemini").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs real agent; set AGENTDOCK_REAL_AGENT_E2E=1"]
async fn gemini_permission_forwarded() {
    permission_forwarded("gemini").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs real agent; set AGENTDOCK_REAL_AGENT_E2E=1"]
async fn gemini_shutdown_reaps_tree() {
    shutdown_reaps_tree("gemini").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs real agent; set AGENTDOCK_REAL_AGENT_E2E=1"]
async fn grok_prompt_roundtrip() {
    prompt_roundtrip("grok").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs real agent; set AGENTDOCK_REAL_AGENT_E2E=1"]
async fn grok_cancel_midturn() {
    cancel_midturn("grok").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs real agent; set AGENTDOCK_REAL_AGENT_E2E=1"]
async fn grok_permission_forwarded() {
    permission_forwarded("grok").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs real agent; set AGENTDOCK_REAL_AGENT_E2E=1"]
async fn grok_shutdown_reaps_tree() {
    shutdown_reaps_tree("grok").await;
}

/// P3-10b compatibility matrix columns `session modes` and `config options`: what the agent
/// itself advertises after `session/new` (and its `agentInfo.version`). Prints ids and
/// categories only (no values of other options); sets nothing. The owner copies the output into
/// `docs/compatibility/acp-agents.md`.
async fn reports_config_snapshot(id: &str) {
    let config = config_or_fail(id);
    let repo = temp_repo("e2e-config");
    let cwd = dunce::canonicalize(repo.path()).expect("canonical repo path");
    let command = config.to_command(cwd.clone());
    let (conn, info, _rx) =
        AcpConnection::start(&command, AcpTimeouts::default(), ClientOptions::default())
            .await
            .unwrap_or_else(|e| panic!("starting `{id}` failed: {e}. {}", login_hint(id)));
    let session = conn
        .new_session_info(&cwd)
        .await
        .unwrap_or_else(|e| panic!("session/new on `{id}` failed: {e}. {}", login_hint(id)));
    let version = info
        .agent_info
        .as_ref()
        .and_then(|a| a.get("version"))
        .and_then(|v| v.as_str());
    let modes: Vec<&str> = session
        .available_modes
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    let options: Vec<String> = session
        .config_options
        .iter()
        .map(|o| format!("{} ({})", o.id, o.category.as_deref().unwrap_or("-")))
        .collect();
    println!(
        "{id}: agentInfo.version={version:?}; session modes: current={:?} available={modes:?}; \
         config options: {options:?}",
        session.current_mode
    );
    conn.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs real agent; set AGENTDOCK_REAL_AGENT_E2E=1"]
async fn claude_reports_config_snapshot() {
    reports_config_snapshot("claude").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs real agent; set AGENTDOCK_REAL_AGENT_E2E=1"]
async fn codex_reports_config_snapshot() {
    reports_config_snapshot("codex").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs real agent; set AGENTDOCK_REAL_AGENT_E2E=1"]
async fn gemini_reports_config_snapshot() {
    reports_config_snapshot("gemini").await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs real agent; set AGENTDOCK_REAL_AGENT_E2E=1"]
async fn grok_reports_config_snapshot() {
    reports_config_snapshot("grok").await;
}

/// Not ignored: proves the configuration check fails loudly instead of returning, which is
/// what the `#[ignore]`d tests rely on. Runs only when the variable is unset.
#[test]
fn missing_configuration_fails_instead_of_skipping() {
    if std::env::var_os("AGENTDOCK_REAL_AGENT_E2E").is_some() {
        return;
    }
    let result = std::panic::catch_unwind(|| config_or_fail("claude"));
    assert!(result.is_err(), "config_or_fail must panic when unset");
}
