//! Adapter connection test (P3-11): start the agent as a task launch would, run `initialize`
//! and `session/new` in an empty scratch directory, report what the agent said, shut it down.
//!
//! Never sends a prompt (it would spend the user's subscription) and writes no event.
//! ACP `authenticate` is never called: alpha lists the agent's `authMethods` verbatim and the
//! user signs in with the agent's own CLI; whether AgentDock should ever authenticate for the
//! agent is decided after the owner's walkthrough (P9-2b step 4, README open question 30).

use std::path::Path;
use std::time::{Duration, Instant};

use agentdock_core::redact::Redactor;
use serde::Serialize;
use serde_json::Value;

use super::{is_forbidden_permission_mode, AdapterConfig, MAX_PERMISSION_MODE_CHARS};
use crate::client::{
    AcpConnection, AcpError, AcpTimeouts, ClientOptions, InitializeInfo, NewSessionInfo,
};

/// Overall limit of one connection test (P3-11 §1).
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
/// Largest `stderr_tail` in bytes.
pub const STDERR_TAIL_MAX_BYTES: usize = 2 * 1024;
/// Agent-provided names, versions and ids are cut to this many characters.
pub const MAX_AGENT_TEXT_CHARS: usize = 200;
const MAX_LISTED: usize = 32;
/// The test sends no prompt, so it never advertises `fs` (whatever `client_fs` says): fs
/// requests have no refusal path before P4-6b, and advertising widens what the agent may ask.
const PROBE_CLIENT_OPTIONS: ClientOptions = ClientOptions { client_fs: false };
/// ACP `auth_required` (JSON-RPC error code of `session/new`).
const AUTH_REQUIRED_CODE: i64 = -32000;

/// The last stage that completed; `spawn` also when spawning itself failed (`spawn_failed`).
// IPC-only: tests/fixtures/ipc/adapter_report.json `stages`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeStage {
    Spawn,
    Initialize,
    NewSession,
    Done,
}

/// Status of the saved `permission_mode` against the modes of this test. Only `done` reports
/// list modes: before that a saved mode is `unavailable` because nothing was reported.
// IPC-only: adapter_report.json `mode_statuses`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModeStatus {
    NotSet,
    Available,
    Unavailable,
    Forbidden,
}

// IPC-only: adapter_report.json `report_error_codes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeFailure {
    SpawnFailed,
    InitTimeout,
    ProtocolError,
    AuthRequired,
    Exited,
    SessionFailed,
}

impl ProbeFailure {
    /// The failures whose report carries the agent's stderr tail.
    fn shows_stderr(self) -> bool {
        matches!(
            self,
            Self::SpawnFailed | Self::Exited | Self::InitTimeout | Self::ProtocolError
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthMethodView {
    pub id: String,
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AdapterReport {
    pub adapter_id: String,
    pub stage: ProbeStage,
    pub error_code: Option<ProbeFailure>,
    /// `agentInfo.name` / `agentInfo.version` verbatim (bounded); `None` when not reported.
    pub agent_name: Option<String>,
    pub agent_version: Option<String>,
    pub protocol_version: Option<u16>,
    pub auth_methods: Vec<AuthMethodView>,
    /// Reported mode ids (`modes` and the `configOptions` entry of category `mode`, the two
    /// places a task launch sets a mode from) minus `FORBIDDEN_PERMISSION_MODES`.
    pub modes: Vec<String>,
    pub current_mode: Option<String>,
    pub saved_mode: Option<String>,
    pub saved_mode_status: ModeStatus,
    /// Redacted (P2-7), at most [`STDERR_TAIL_MAX_BYTES`]; only for the failures of
    /// `ProbeFailure::shows_stderr`.
    pub stderr_tail: Option<String>,
}

/// Starts `cfg` with `scratch_cwd` as its working directory (the caller creates it empty and
/// scope-checks it), runs `initialize` + `session/new`, never prompts, and always shuts the
/// process tree down before returning. `timeout` bounds the whole test.
pub async fn connection_test(
    cfg: &AdapterConfig,
    scratch_cwd: &Path,
    timeout: Duration,
    redactor: &Redactor,
) -> AdapterReport {
    let deadline = Instant::now() + timeout;
    let mut report = AdapterReport {
        adapter_id: cfg.id.clone(),
        stage: ProbeStage::Spawn,
        error_code: None,
        agent_name: None,
        agent_version: None,
        protocol_version: None,
        auth_methods: Vec::new(),
        modes: Vec::new(),
        current_mode: None,
        saved_mode: cfg.permission_mode.clone(),
        saved_mode_status: ModeStatus::NotSet,
        stderr_tail: None,
    };
    let timeouts = AcpTimeouts {
        initialize: timeout,
        new_session: timeout,
        ..AcpTimeouts::default()
    };
    let cmd = cfg.to_command(scratch_cwd.to_path_buf());
    let (stderr, started) =
        AcpConnection::start_capturing_stderr(&cmd, timeouts, PROBE_CLIENT_OPTIONS).await;
    let failure = match started {
        Err(e) => Some(start_failure(&e)),
        Ok((conn, info, events)) => {
            report.stage = ProbeStage::Initialize;
            read_initialize(&mut report, &info);
            let left = deadline.saturating_duration_since(Instant::now());
            let failure = match tokio::time::timeout(left, conn.new_session_info(scratch_cwd)).await
            {
                Err(_) => Some(ProbeFailure::SessionFailed),
                Ok(Err(e)) => Some(session_failure(&e)),
                Ok(Ok(session)) => {
                    report.stage = ProbeStage::NewSession;
                    read_session(&mut report, &session);
                    None
                }
            };
            conn.shutdown().await;
            drop(events);
            failure
        }
    };
    report.saved_mode_status = mode_status(cfg.permission_mode.as_deref(), &report.modes);
    match failure {
        None => report.stage = ProbeStage::Done,
        Some(failure) => {
            report.error_code = Some(failure);
            let raw = stderr.get();
            if failure.shows_stderr() && !raw.is_empty() {
                // Redact before cutting, so a cut never leaves half a secret unmatched.
                let redacted = redactor.redact_text(&raw).value;
                report.stderr_tail = Some(tail(&redacted, STDERR_TAIL_MAX_BYTES).to_owned());
            }
        }
    }
    report
}

fn start_failure(e: &AcpError) -> ProbeFailure {
    match e {
        AcpError::Process(_) => ProbeFailure::SpawnFailed,
        AcpError::Timeout(_) => ProbeFailure::InitTimeout,
        AcpError::Closed => ProbeFailure::Exited,
        _ => ProbeFailure::ProtocolError,
    }
}

fn session_failure(e: &AcpError) -> ProbeFailure {
    match e {
        AcpError::Agent { code, message }
            if *code == AUTH_REQUIRED_CODE || message.contains("auth_required") =>
        {
            ProbeFailure::AuthRequired
        }
        AcpError::Closed => ProbeFailure::Exited,
        AcpError::Agent { .. } | AcpError::Timeout(_) => ProbeFailure::SessionFailed,
        _ => ProbeFailure::ProtocolError,
    }
}

fn read_initialize(report: &mut AdapterReport, info: &InitializeInfo) {
    report.protocol_version = Some(info.protocol_version);
    let field = |name: &str| {
        info.agent_info
            .as_ref()
            .and_then(|i| i.get(name))
            .and_then(Value::as_str)
            .map(bounded)
    };
    report.agent_name = field("name");
    report.agent_version = field("version");
    report.auth_methods = info
        .auth_methods
        .iter()
        .filter_map(|m| {
            Some(AuthMethodView {
                id: bounded(m.get("id")?.as_str()?),
                name: m.get("name").and_then(Value::as_str).map(bounded),
            })
        })
        .take(MAX_LISTED)
        .collect();
}

fn read_session(report: &mut AdapterReport, info: &NewSessionInfo) {
    report.modes = modes_from(info);
    let option_current = || {
        info.config_options
            .iter()
            .find(|o| o.category.as_deref() == Some("mode"))
            .and_then(|o| o.current_value.clone())
    };
    report.current_mode = info
        .current_mode
        .clone()
        .or_else(option_current)
        .map(|m| bounded(&m));
}

/// Mode ids a task launch could set (same sources as P3-10b), forbidden ids and ids that could
/// never be saved removed, duplicates dropped, wire order kept.
fn modes_from(info: &NewSessionInfo) -> Vec<String> {
    let from_modes = info.available_modes.iter().map(|m| &m.id);
    let from_options = info
        .config_options
        .iter()
        .filter(|o| o.category.as_deref() == Some("mode"))
        .flat_map(|o| o.values.iter());
    let mut modes: Vec<String> = Vec::new();
    for id in from_modes.chain(from_options) {
        let savable = !id.is_empty()
            && id.chars().count() <= MAX_PERMISSION_MODE_CHARS
            && !id.chars().any(char::is_control);
        if savable && !is_forbidden_permission_mode(id) && !modes.contains(id) {
            modes.push(id.clone());
        }
    }
    modes.truncate(MAX_LISTED);
    modes
}

fn mode_status(saved: Option<&str>, modes: &[String]) -> ModeStatus {
    match saved {
        None => ModeStatus::NotSet,
        Some(m) if is_forbidden_permission_mode(m) => ModeStatus::Forbidden,
        Some(m) if modes.iter().any(|r| r == m) => ModeStatus::Available,
        Some(_) => ModeStatus::Unavailable,
    }
}

fn bounded(text: &str) -> String {
    text.chars().take(MAX_AGENT_TEXT_CHARS).collect()
}

/// The last at most `max` bytes of `text`, starting on a character boundary.
fn tail(text: &str, max: usize) -> &str {
    let mut start = text.len().saturating_sub(max);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::client::{AcpSessionId, ConfigOptionView, ModeView};

    fn info(modes: &[&str], options: Vec<ConfigOptionView>) -> NewSessionInfo {
        NewSessionInfo {
            id: AcpSessionId("s".into()),
            current_mode: None,
            available_modes: modes
                .iter()
                .map(|id| ModeView {
                    id: (*id).into(),
                    name: "n".into(),
                })
                .collect(),
            config_options: options,
        }
    }

    fn option(category: Option<&str>, values: &[&str]) -> ConfigOptionView {
        ConfigOptionView {
            id: "o".into(),
            category: category.map(str::to_owned),
            current_value: values.first().map(|v| (*v).to_owned()),
            values: values.iter().map(|v| (*v).to_owned()).collect(),
        }
    }

    #[test]
    fn forbidden_and_unsavable_modes_are_never_listed() {
        let long = "m".repeat(MAX_PERMISSION_MODE_CHARS + 1);
        let i = info(
            &["default", "bypassPermissions", "plan", "a\u{7}b", &long],
            vec![
                option(Some("mode"), &["AGENT-FULL-ACCESS", "plan", "auto"]),
                option(Some("model"), &["gpt"]),
                option(Some("Mode"), &["legacy"]),
            ],
        );
        assert_eq!(modes_from(&i), vec!["default", "plan", "auto"]);
    }

    #[test]
    fn mode_status_checks_forbidden_first() {
        let modes = vec!["code".to_string()];
        assert_eq!(mode_status(None, &modes), ModeStatus::NotSet);
        assert_eq!(mode_status(Some("code"), &modes), ModeStatus::Available);
        assert_eq!(mode_status(Some("Code"), &modes), ModeStatus::Unavailable);
        assert_eq!(
            mode_status(Some("agent-full-access"), &["agent-full-access".into()]),
            ModeStatus::Forbidden
        );
    }

    #[test]
    fn agent_info_and_auth_methods_are_verbatim_and_bounded() {
        let mut report = AdapterReport {
            adapter_id: "a".into(),
            stage: ProbeStage::Initialize,
            error_code: None,
            agent_name: None,
            agent_version: None,
            protocol_version: None,
            auth_methods: vec![],
            modes: vec![],
            current_mode: None,
            saved_mode: None,
            saved_mode_status: ModeStatus::NotSet,
            stderr_tail: None,
        };
        let long = "v".repeat(MAX_AGENT_TEXT_CHARS + 5);
        let info = InitializeInfo {
            protocol_version: 1,
            agent_capabilities: serde_json::json!({}),
            auth_methods: vec![
                serde_json::json!({"id": "login", "name": "Log in"}),
                serde_json::json!({"name": "no id"}),
                serde_json::json!({"id": "key"}),
            ],
            agent_info: Some(serde_json::json!({"name": "Claude Code", "version": long})),
            client_advertised: serde_json::json!({}),
        };
        read_initialize(&mut report, &info);
        assert_eq!(report.agent_name.as_deref(), Some("Claude Code"));
        assert_eq!(
            report.agent_version.unwrap().chars().count(),
            MAX_AGENT_TEXT_CHARS
        );
        assert_eq!(
            report.auth_methods,
            vec![
                AuthMethodView {
                    id: "login".into(),
                    name: Some("Log in".into())
                },
                AuthMethodView {
                    id: "key".into(),
                    name: None
                },
            ]
        );
    }

    #[test]
    fn probe_never_advertises_fs() {
        assert_eq!(PROBE_CLIENT_OPTIONS, ClientOptions { client_fs: false });
    }

    #[test]
    fn tail_keeps_the_end_on_a_char_boundary() {
        let text = format!("{}{}", "早".repeat(1000), "end");
        let t = tail(&text, 10);
        assert!(t.len() <= 10 && t.ends_with("end"));
        assert_eq!(tail("short", 10), "short");
    }

    #[test]
    fn auth_required_is_recognized_by_code_or_text() {
        let agent = |code, message: &str| AcpError::Agent {
            code,
            message: message.into(),
        };
        assert_eq!(
            session_failure(&agent(-32000, "x")),
            ProbeFailure::AuthRequired
        );
        assert_eq!(
            session_failure(&agent(-32603, "auth_required")),
            ProbeFailure::AuthRequired
        );
        assert_eq!(
            session_failure(&agent(-32603, "boom")),
            ProbeFailure::SessionFailed
        );
        assert_eq!(session_failure(&AcpError::Closed), ProbeFailure::Exited);
    }
}
