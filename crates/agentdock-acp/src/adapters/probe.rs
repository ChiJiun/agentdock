//! Adapter connection test (P3-11): start the agent as a task launch would, run `initialize`
//! and `session/new` in an empty scratch directory, report what the agent said, shut it down.
//!
//! Never sends a prompt (it would spend the user's subscription) and writes no event.
//! ACP `authenticate` is never called: alpha lists the agent's `authMethods` verbatim and the
//! user signs in with the agent's own CLI; whether AgentDock should ever authenticate for the
//! agent is decided after the owner's walkthrough (P9-2b step 4, README open question 30).

use std::ffi::OsString;
use std::path::Path;
use std::time::{Duration, Instant};

use agentdock_core::redact::{Redactor, MIN_KNOWN_SECRET_LEN};
use serde::Serialize;
use serde_json::Value;

use super::{
    check_agent_info, is_forbidden_permission_mode, AdapterConfig, AgentRefusal,
    MAX_PERMISSION_MODE_CHARS,
};
use crate::client::{
    AcpConnection, AcpError, AcpTimeouts, ClientOptions, InitializeInfo, NewSessionInfo,
};

/// Overall limit of one connection test (P3-11 §1).
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
/// Largest `stderr_tail` in bytes.
pub const STDERR_TAIL_MAX_BYTES: usize = 2 * 1024;
/// How much of the end of stderr is redacted, far below `redact::MAX_TEXT_CHARS`.
const STDERR_WINDOW_BYTES: usize = 8 * 1024;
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
    /// Same codes as [`AgentRefusal::code`]: refused after `initialize`, before `session/new`.
    AgentVersionUnsupported,
    AgentRequiresBuiltinEntry,
}

impl From<AgentRefusal> for ProbeFailure {
    fn from(refusal: AgentRefusal) -> Self {
        match refusal {
            AgentRefusal::VersionUnsupported => Self::AgentVersionUnsupported,
            AgentRefusal::RequiresBuiltinEntry => Self::AgentRequiresBuiltinEntry,
        }
    }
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
    /// Reported verbatim (bounded), even when forbidden: never a default to preselect.
    pub current_mode: Option<String>,
    /// `current_mode` is one of `FORBIDDEN_PERMISSION_MODES` (the agent starts in a mode that
    /// skips permission requests; the UI warns "Policy not enforced").
    pub current_mode_forbidden: bool,
    pub saved_mode: Option<String>,
    /// Meaningful only when `stage` is `done`; earlier stages listed no modes.
    pub saved_mode_status: ModeStatus,
    /// Redacted (P2-7, plus the values of `auth_env_names`), at most
    /// [`STDERR_TAIL_MAX_BYTES`]; only for the failures of `ProbeFailure::shows_stderr`. `None`
    /// when an `auth_env_names` value is shorter than `MIN_KNOWN_SECRET_LEN` (8) characters or not
    /// UTF-8, since such a value could not be redacted.
    pub stderr_tail: Option<String>,
    /// The failure shows stderr but it was withheld for that reason, so the UI never says the
    /// agent printed nothing when it did (`stderr_tail` is then `None`).
    pub stderr_withheld: bool,
}

/// Starts `cfg` with `scratch_cwd` as its working directory (the caller creates it empty and
/// scope-checks it), runs `initialize` + `session/new`, never prompts, and always shuts the
/// process tree down before returning. An agent [`check_agent_info`] refuses gets no
/// `session/new`. `timeout` bounds the whole test.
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
        current_mode_forbidden: false,
        saved_mode: cfg.permission_mode.clone(),
        saved_mode_status: ModeStatus::NotSet,
        stderr_tail: None,
        stderr_withheld: false,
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
            let failure = match check_agent_info(&cfg.id, info.agent_info.as_ref()) {
                Err(refusal) => Some(refusal.into()),
                Ok(()) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    match tokio::time::timeout(left, conn.new_session_info(scratch_cwd)).await {
                        Err(_) => Some(ProbeFailure::InitTimeout),
                        Ok(Err(e)) => Some(session_failure(&e)),
                        Ok(Ok(session)) => {
                            report.stage = ProbeStage::NewSession;
                            read_session(&mut report, &session);
                            None
                        }
                    }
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
            if failure.shows_stderr() {
                let auth = auth_values(cfg.auth_env_names.iter().filter_map(std::env::var_os));
                report.stderr_withheld = auth.is_none();
                report.stderr_tail =
                    auth.and_then(|auth| report_stderr(&stderr.get(), &auth, redactor));
            }
        }
    }
    report
}

/// The host values the agent receives through `auth_env_names` (secrets whatever their name),
/// or `None` when one of them could not be redacted (shorter than `MIN_KNOWN_SECRET_LEN` or not
/// UTF-8): no stderr is better than a leaked value. Empty values hold nothing to leak.
fn auth_values(values: impl Iterator<Item = OsString>) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for value in values {
        let value = value.into_string().ok()?;
        if value.is_empty() {
            continue;
        }
        if value.chars().count() < MIN_KNOWN_SECRET_LEN {
            return None;
        }
        out.push(value);
    }
    Some(out)
}

/// `raw` redacted by `redactor` plus the `auth` values in a single pass (two passes in sequence
/// would let one pass's pattern rules split the other's known secrets), then bounded.
fn report_stderr(raw: &str, auth: &[String], redactor: &Redactor) -> Option<String> {
    stderr_for_report(raw, &redactor.with_extra_known_secrets(auth))
}

/// The redacted end of `raw`, at most [`STDERR_TAIL_MAX_BYTES`], or `None` if nothing but
/// whitespace is left. Only the last [`STDERR_WINDOW_BYTES`] are redacted: `redact_text` keeps
/// the *start* of an over-long text, which would drop the final error. Redaction runs before
/// the final cut, so a cut never leaves part of a secret unmatched.
///
/// A window that starts inside a line skips to the next line, but only within the part the
/// final cut may drop, so the last [`STDERR_TAIL_MAX_BYTES`] are always redacted. Without such a
/// line break the window starts inside a token that may be the end of a secret: everything up
/// to the first whitespace is dropped after redaction (markers hold no whitespace).
fn stderr_for_report(raw: &str, redactor: &Redactor) -> Option<String> {
    let mut window = tail(raw, STDERR_WINDOW_BYTES);
    let mut mid_token = false;
    if window.len() < raw.len() && !raw[..raw.len() - window.len()].ends_with('\n') {
        let head = STDERR_WINDOW_BYTES - STDERR_TAIL_MAX_BYTES;
        match window.as_bytes()[..head.min(window.len())]
            .iter()
            .position(|&b| b == b'\n')
        {
            Some(newline) => window = &window[newline + 1..],
            None => mid_token = true,
        }
    }
    let mut redacted = redactor.redact_text(window).value;
    if mid_token {
        let start = redacted.find(char::is_whitespace).unwrap_or(redacted.len());
        redacted.drain(..start);
    }
    let out = tail(&redacted, STDERR_TAIL_MAX_BYTES);
    (!out.trim().is_empty()).then(|| out.to_owned())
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
        AcpError::Timeout(_) => ProbeFailure::InitTimeout,
        AcpError::Agent { .. } => ProbeFailure::SessionFailed,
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
    report.current_mode_forbidden = report
        .current_mode
        .as_deref()
        .is_some_and(is_forbidden_permission_mode);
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
            current_mode_forbidden: false,
            saved_mode: None,
            saved_mode_status: ModeStatus::NotSet,
            stderr_tail: None,
            stderr_withheld: false,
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
    fn refusals_keep_their_codes_in_the_report() {
        for refusal in [
            AgentRefusal::VersionUnsupported,
            AgentRefusal::RequiresBuiltinEntry,
        ] {
            assert_eq!(
                serde_json::to_value(ProbeFailure::from(refusal)).unwrap(),
                refusal.code()
            );
        }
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
        assert_eq!(
            session_failure(&AcpError::Timeout("session/new")),
            ProbeFailure::InitTimeout
        );
    }

    #[test]
    fn a_forbidden_current_mode_is_reported_and_flagged() {
        for (current, forbidden) in [("bypassPermissions", true), ("default", false)] {
            let mut session = info(&["default"], vec![]);
            session.current_mode = Some(current.into());
            let mut report = connection_report();
            read_session(&mut report, &session);
            assert_eq!(report.current_mode.as_deref(), Some(current));
            assert_eq!(report.current_mode_forbidden, forbidden, "{current}");
            assert_eq!(report.modes, vec!["default"]);
        }
    }

    fn connection_report() -> AdapterReport {
        AdapterReport {
            adapter_id: "a".into(),
            stage: ProbeStage::Initialize,
            error_code: None,
            agent_name: None,
            agent_version: None,
            protocol_version: None,
            auth_methods: vec![],
            modes: vec![],
            current_mode: None,
            current_mode_forbidden: false,
            saved_mode: None,
            saved_mode_status: ModeStatus::NotSet,
            stderr_tail: None,
            stderr_withheld: false,
        }
    }

    const SECRET: &str = "plain-cred-0123456789abcdef";

    /// 200 bytes that redact to a 23-byte marker: a window full of it shrinks far below the
    /// final cut, so whatever the window starts with reaches the output.
    fn long_secret() -> String {
        format!("long-{}", "L".repeat(195))
    }

    fn app_redactor() -> Redactor {
        Redactor::new(&[SECRET.to_string(), long_secret()], &[])
    }

    fn head(text: &str) -> &str {
        &text[..text.len().min(40)]
    }

    #[test]
    fn stderr_is_redacted_before_the_tail_is_cut() {
        // The last STDERR_TAIL_MAX_BYTES start 10 bytes before the end of the secret.
        let after = "y".repeat(STDERR_TAIL_MAX_BYTES - 10);
        let raw = format!("{}\n{SECRET}{after}", "p".repeat(100));
        let out = stderr_for_report(&raw, &app_redactor()).unwrap();
        assert!(out.len() <= STDERR_TAIL_MAX_BYTES && out.ends_with(&after));
        assert!(!out.contains(&SECRET[SECRET.len() - 10..]), "{out}");
    }

    #[test]
    fn a_full_64_kib_stderr_keeps_its_last_line() {
        // Every 8-character secret grows to a longer marker: redacting all 64 KiB would pass
        // `MAX_TEXT_CHARS`, and `redact_text` keeps the start.
        let short = "abcdefgh";
        let redactor = Redactor::new(&[short.to_string()], &[]);
        let mut raw = format!("{short} ").repeat(64 * 1024 / 9);
        raw.push_str("\nFINAL ERROR");
        let out = stderr_for_report(&raw, &redactor).unwrap();
        assert!(out.ends_with("FINAL ERROR"), "{}", tail(&out, 80));
        assert!(!out.contains(short));
        assert!(out.len() <= STDERR_TAIL_MAX_BYTES);
    }

    #[test]
    fn a_last_line_longer_than_the_window_is_kept() {
        let raw = format!("first\n{}END\n", "word ".repeat(2000));
        let out = stderr_for_report(&raw, &app_redactor()).unwrap();
        assert!(out.ends_with(" END\n"), "{}", tail(&out, 40));
        assert!(out.len() > STDERR_TAIL_MAX_BYTES - 10);
    }

    #[test]
    fn a_window_cut_inside_a_line_starts_at_the_next_line() {
        // The window starts 10 bytes before the end of SECRET, whose line ends 6 bytes later.
        let lines = format!("{}\n", long_secret()).repeat(40);
        let pad = STDERR_WINDOW_BYTES - 16 - lines.len();
        let raw = format!(
            "first line\n{SECRET} rest\n{}\n{lines}",
            "q".repeat(pad - 1)
        );
        let out = stderr_for_report(&raw, &app_redactor()).unwrap();
        assert!(out.starts_with("qqq"), "{}", head(&out));
        assert!(!out.contains(&SECRET[SECRET.len() - 10..]) && !out.contains("rest"));
    }

    #[test]
    fn a_window_cut_inside_a_token_drops_the_token() {
        let words = format!("{} ", long_secret()).repeat(38);
        let raw = format!("{} {words}", "Z".repeat(3000));
        let out = stderr_for_report(&raw, &app_redactor()).unwrap();
        assert!(!out.contains('Z'), "{}", head(&out));
        assert!(
            out.starts_with(" [REDACTED:known_secret] "),
            "{}",
            head(&out)
        );
    }

    #[test]
    fn nothing_but_whitespace_or_a_cut_token_gives_none() {
        let redactor = app_redactor();
        assert_eq!(stderr_for_report(&"x".repeat(9000), &redactor), None);
        assert_eq!(stderr_for_report(" \n ", &redactor), None);
        assert_eq!(stderr_for_report("", &redactor), None);
    }

    #[test]
    fn an_app_secret_holding_a_pattern_is_redacted_whole() {
        // An `sk-` api_key pattern inside the app's known secret: matched first, it would leave
        // the secret's ends visible.
        let app = "pw!sk-abcdefghijklmnopqrstuvwxyz0123.TAILPART99";
        let out = report_stderr(
            &format!("error: {app} end"),
            &["auth-value-0123".to_string()],
            &Redactor::new(&[app.to_string()], &[]),
        );
        assert_eq!(out.as_deref(), Some("error: [REDACTED:known_secret] end"));
    }

    #[test]
    fn overlapping_app_and_auth_secrets_leave_no_fragment() {
        for (app, auth) in [
            ("XXabcdefgh12YYzzQQ", "abcdefgh12"),
            ("abcdefgh12", "XXabcdefgh12YYzzQQ"),
        ] {
            let out = report_stderr(
                &format!("e {app} e {auth} e"),
                &[auth.to_string()],
                &Redactor::new(&[app.to_string()], &[]),
            );
            assert_eq!(
                out.as_deref(),
                Some("e [REDACTED:known_secret] e [REDACTED:known_secret] e"),
                "app {app}, auth {auth}"
            );
        }
    }

    #[cfg(windows)]
    fn non_utf8() -> OsString {
        use std::os::windows::ffi::OsStringExt;
        OsString::from_wide(&[0xD800, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48])
    }

    #[cfg(unix)]
    fn non_utf8() -> OsString {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(vec![0xff; 9])
    }

    #[test]
    fn auth_values_that_cannot_be_redacted_withhold_stderr() {
        let os = |values: &[&str]| values.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(
            auth_values(os(&["12345678", ""]).into_iter()),
            Some(vec!["12345678".to_string()])
        );
        assert_eq!(auth_values(os(&["12345678", "1234567"]).into_iter()), None);
        assert_eq!(auth_values(vec![non_utf8()].into_iter()), None);
    }
}
