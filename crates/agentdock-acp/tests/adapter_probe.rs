//! P3-11 connection test against the mock agent (P3-3). Every probe runs in an empty temp dir.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use agentdock_acp::adapters::{
    connection_test, launch_preview, AdapterReport, AuthMethodView, ModeStatus, ProbeFailure,
    ProbeStage, STDERR_TAIL_MAX_BYTES,
};
use agentdock_acp::{AdapterConfig, AdapterError, Launch};
use agentdock_core::redact::Redactor;
use common::{
    force_kill, force_kill_image, gone_within, image_running, mock_agent, process_alive,
    unique_mock_copy, TempDir,
};

const TIMEOUT: Duration = Duration::from_secs(20);

fn cfg(program: PathBuf, args: &[&str], mode: Option<&str>) -> AdapterConfig {
    AdapterConfig {
        id: "probe".into(),
        label: "Probe".into(),
        launch: Launch::Executable { program },
        args: args.iter().map(|a| a.to_string()).collect(),
        auth_env_names: vec![],
        extra_env: vec![],
        permission_mode: mode.map(str::to_owned),
        client_fs: false,
        terms_ack_version: None,
    }
}

async fn probe_with(cfg: &AdapterConfig, dir: &Path, timeout: Duration) -> AdapterReport {
    connection_test(cfg, dir, timeout, &Redactor::new(&[], &[])).await
}

async fn probe(scenario: &str, mode: Option<&str>) -> AdapterReport {
    let dir = TempDir::new("probe");
    let cfg = cfg(mock_agent(), &["--scenario", scenario], mode);
    probe_with(&cfg, dir.path(), TIMEOUT).await
}

#[tokio::test(flavor = "multi_thread")]
async fn echo_reaches_done_without_prompt() {
    let dir = TempDir::new("probe-echo");
    let exe = unique_mock_copy(&dir, "probe-echo");
    let report = probe_with(&cfg(exe.clone(), &[], None), dir.path(), TIMEOUT).await;
    let gone = gone_within(Duration::from_secs(5), || image_running(&exe)).await;
    if !gone {
        force_kill_image(&exe);
    }
    assert_eq!(report.stage, ProbeStage::Done);
    assert_eq!(report.error_code, None);
    assert_eq!(report.stderr_tail, None);
    assert!(gone, "agent still running after a successful probe");
}

/// The mock records (`--record`) every request and notification it reads, whether or not the
/// probe waited for an answer.
#[tokio::test(flavor = "multi_thread")]
async fn the_agent_receives_only_initialize_and_session_new() {
    for (scenario, saved) in [
        ("echo", None),
        ("modes", Some("code")),
        ("config-options", Some("code")),
        ("auth-required", None),
    ] {
        let dir = TempDir::new("probe-record");
        let record = dir.path().join("received.jsonl");
        let record_arg = record.to_string_lossy().into_owned();
        let mut c = cfg(
            mock_agent(),
            &["--scenario", scenario, "--record", &record_arg],
            saved,
        );
        c.client_fs = true;
        let report = probe_with(&c, dir.path(), TIMEOUT).await;
        assert_ne!(report.stage, ProbeStage::Spawn, "{scenario}");
        let received: Vec<serde_json::Value> = std::fs::read_to_string(&record)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let methods: Vec<&str> = received
            .iter()
            .filter_map(|m| m["method"].as_str())
            .collect();
        // Nothing else: no `session/prompt`, `authenticate`, `session/set_mode`, ...
        assert_eq!(methods, ["initialize", "session/new"], "{scenario}");
        // Not even for an adapter with `client_fs`: the probe never offers file access.
        let fs = &received[0]["params"]["clientCapabilities"]["fs"];
        for capability in ["readTextFile", "writeTextFile"] {
            assert_ne!(fs[capability], true, "{scenario}: advertised fs");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn modes_reported_minus_forbidden() {
    let report = probe("modes", None).await;
    assert_eq!(report.modes, vec!["ask".to_string(), "code".to_string()]);
    assert_eq!(report.current_mode.as_deref(), Some("ask"));
    // Only the option of category exactly `mode` counts (not `model`, `Mode`, ...).
    let report = probe("config-options", None).await;
    assert_eq!(report.modes, vec!["ask".to_string(), "code".to_string()]);
    assert_eq!(report.current_mode.as_deref(), Some("ask"));
    let report = probe("no-modes", None).await;
    assert!(report.modes.is_empty());
    assert_eq!(report.current_mode, None);
    assert_eq!(report.stage, ProbeStage::Done);
}

#[tokio::test(flavor = "multi_thread")]
async fn saved_mode_statuses() {
    for (saved, want) in [
        (None, ModeStatus::NotSet),
        (Some("code"), ModeStatus::Available),
        (Some("plan"), ModeStatus::Unavailable),
        (Some("BypassPermissions"), ModeStatus::Forbidden),
    ] {
        let report = probe("modes", saved).await;
        assert_eq!(report.saved_mode_status, want, "{saved:?}");
        assert_eq!(report.saved_mode.as_deref(), saved);
        assert_eq!(report.stage, ProbeStage::Done);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn auth_required_listed_verbatim() {
    let dir = TempDir::new("probe-auth");
    let exe = unique_mock_copy(&dir, "probe-auth");
    let c = cfg(exe.clone(), &["--scenario", "auth-required"], None);
    let report = probe_with(&c, dir.path(), TIMEOUT).await;
    // The failure path ends the tree before it returns.
    let gone = gone_within(Duration::from_secs(1), || image_running(&exe)).await;
    if !gone {
        force_kill_image(&exe);
    }
    assert!(gone, "agent still running after an auth_required probe");
    assert_eq!(report.stage, ProbeStage::Initialize);
    assert_eq!(report.error_code, Some(ProbeFailure::AuthRequired));
    assert_eq!(
        report.auth_methods,
        vec![AuthMethodView {
            id: "mock-login".into(),
            name: Some("Mock login".into()),
        }]
    );
    assert_eq!(report.stderr_tail, None);
    // The report holds no agent error text, so the error's `data` is not shown either.
    assert!(!format!("{report:?}").contains("ECONNREFUSED"));
}

#[tokio::test(flavor = "multi_thread")]
async fn hang_init_times_out_and_kills() {
    let dir = TempDir::new("probe-hang");
    let exe = unique_mock_copy(&dir, "probe-hang");
    let cfg = cfg(exe.clone(), &["--scenario", "hang-init"], None);
    let report = probe_with(&cfg, dir.path(), Duration::from_secs(2)).await;
    let gone = gone_within(Duration::from_secs(5), || image_running(&exe)).await;
    if !gone {
        force_kill_image(&exe);
    }
    assert_eq!(report.error_code, Some(ProbeFailure::InitTimeout));
    assert_eq!(report.stage, ProbeStage::Spawn);
    assert!(gone, "mock still running after the probe returned");
}

/// `hang-session` answers `initialize`, starts a grandchild (same image) and never answers
/// `session/new`: the probe reports `init_timeout` with stderr and ends both processes.
#[tokio::test(flavor = "multi_thread")]
async fn session_new_timeout_is_init_timeout_and_ends_the_tree() {
    let dir = TempDir::new("probe-hang-session");
    let exe = unique_mock_copy(&dir, "probe-hang-session");
    let c = cfg(exe.clone(), &["--scenario", "hang-session"], None);
    let report = probe_with(&c, dir.path(), Duration::from_secs(5)).await;
    let gone = gone_within(Duration::from_secs(5), || image_running(&exe)).await;
    if !gone {
        force_kill_image(&exe);
    }
    assert_eq!(report.error_code, Some(ProbeFailure::InitTimeout));
    assert_eq!(report.stage, ProbeStage::Initialize);
    let tail = report.stderr_tail.expect("stderr tail");
    assert!(tail.contains("not answering session/new"), "{tail}");
    let grandchild: u32 = tail
        .split("mock hang-session: grandchild ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|pid| pid.parse().ok())
        .unwrap_or_else(|| panic!("no grandchild pid in {tail}"));
    assert_ne!(grandchild, 0, "the grandchild did not start");
    let grandchild_gone = gone_within(Duration::from_secs(5), || process_alive(grandchild)).await;
    if !grandchild_gone {
        force_kill(grandchild);
    }
    assert!(gone, "agent still running");
    assert!(grandchild_gone, "grandchild {grandchild} still running");
}

/// A credential the agent gets through `auth_env_names` is redacted even when its name does
/// not look secret and the app redactor does not know it.
#[tokio::test(flavor = "multi_thread")]
async fn auth_env_values_are_redacted_from_stderr() {
    let name = "P311_PROBE_CRED";
    let value = "zq81-plain-credential-value-77";
    std::env::set_var(name, value);
    let dir = TempDir::new("probe-auth-env");
    let mut c = cfg(
        mock_agent(),
        &["--scenario", "stderr-env", "--arg", name],
        None,
    );
    c.auth_env_names = vec![name.into()];
    let report = probe_with(&c, dir.path(), TIMEOUT).await;
    std::env::remove_var(name);
    assert_eq!(report.error_code, Some(ProbeFailure::Exited));
    assert!(!report.stderr_withheld);
    let tail = report.stderr_tail.expect("stderr tail");
    assert!(
        tail.contains("mock stderr-env: [REDACTED:known_secret]"),
        "{tail}"
    );
    assert!(!tail.contains(value), "auth env value not redacted: {tail}");
}

/// A value too short to redact withholds the whole stderr tail rather than show it.
#[tokio::test(flavor = "multi_thread")]
async fn a_short_auth_env_value_withholds_stderr() {
    let name = "P311_PROBE_SHORT";
    std::env::set_var(name, "zq81-77");
    let dir = TempDir::new("probe-auth-short");
    let mut c = cfg(
        mock_agent(),
        &["--scenario", "stderr-env", "--arg", name],
        None,
    );
    c.auth_env_names = vec![name.into()];
    let report = probe_with(&c, dir.path(), TIMEOUT).await;
    let mut echo = cfg(mock_agent(), &["--scenario", "echo"], None);
    echo.auth_env_names = vec![name.into()];
    let done = probe_with(&echo, dir.path(), TIMEOUT).await;
    std::env::remove_var(name);
    assert_eq!(report.error_code, Some(ProbeFailure::Exited));
    assert_eq!(report.stderr_tail, None);
    assert!(report.stderr_withheld);
    assert_eq!(done.stage, ProbeStage::Done);
    assert!(
        !done.stderr_withheld,
        "a report without stderr withholds nothing"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn exit_early_reported() {
    let report = probe("exit-early", None).await;
    assert_eq!(report.error_code, Some(ProbeFailure::Exited));
    assert_eq!(report.stage, ProbeStage::Spawn);

    let dir = TempDir::new("probe-missing");
    let missing = dir
        .path()
        .join(if cfg!(windows) { "none.exe" } else { "none" });
    let report = probe_with(&cfg(missing, &[], None), dir.path(), TIMEOUT).await;
    assert_eq!(report.error_code, Some(ProbeFailure::SpawnFailed));
    assert_eq!(report.stage, ProbeStage::Spawn);
}

#[tokio::test(flavor = "multi_thread")]
async fn no_agent_info_is_null() {
    let report = probe("echo", None).await;
    assert_eq!(report.agent_name, None);
    assert_eq!(report.agent_version, None);
    assert_eq!(report.protocol_version, Some(1));
    assert!(report.auth_methods.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn exit_early_carries_stderr_tail() {
    // An unknown argument makes the mock print it to stderr and exit before reading stdin.
    let token = format!("ghp_{}", "0".repeat(36));
    let bogus = format!("--bogus-{token}");
    let dir = TempDir::new("probe-stderr");
    let report = probe_with(&cfg(mock_agent(), &[&bogus], None), dir.path(), TIMEOUT).await;
    assert_eq!(report.error_code, Some(ProbeFailure::Exited));
    let tail = report.stderr_tail.expect("stderr tail");
    assert!(tail.contains("unknown argument --bogus-"), "{tail}");
    assert!(!tail.contains(&token), "token not redacted: {tail}");
    assert!(tail.len() <= STDERR_TAIL_MAX_BYTES);
}

#[test]
fn launch_preview_is_exact() {
    let sep = std::path::MAIN_SEPARATOR;
    let root = if cfg!(windows) { "C:" } else { "" };
    let node = PathBuf::from(format!("{root}{sep}n{sep}node"));
    let script = PathBuf::from(format!(
        "{root}{sep}n{sep}node_modules{sep}@a{sep}b{sep}index.js"
    ));
    let mut c = cfg(PathBuf::new(), &["--acp", "x y"], None);
    c.launch = Launch::NodeScript {
        node: node.clone(),
        script: script.clone(),
    };
    c.auth_env_names = vec!["ANTHROPIC_API_KEY".into()];
    c.extra_env = vec![("NO_COLOR".into(), "secret-looking-value".into())];
    let p = launch_preview(&c).unwrap();
    assert_eq!(p.program, node.to_string_lossy());
    assert_eq!(
        p.args,
        vec![
            script.to_string_lossy().into_owned(),
            "--acp".into(),
            "x y".into()
        ]
    );
    assert_eq!(p.env_names, vec!["ANTHROPIC_API_KEY", "NO_COLOR"]);
    assert_eq!(p.cwd_rule, "task worktree");
    let shown = serde_json::to_string(&p).unwrap();
    assert!(
        !shown.contains("secret-looking-value"),
        "env values never shown"
    );
    assert_eq!(launch_preview(&c).unwrap().digest, p.digest);
    assert_eq!(p.digest.len(), 64);
    c.args[1] = "x  y".into();
    assert_ne!(launch_preview(&c).unwrap().digest, p.digest);
    c.args[1] = "x y".into();
    c.extra_env.clear();
    assert_ne!(launch_preview(&c).unwrap().digest, p.digest);
    // A label or mode change does not change what runs.
    c.extra_env = vec![("NO_COLOR".into(), "1".into())];
    c.label = "Other".into();
    c.permission_mode = Some("ask".into());
    assert_eq!(launch_preview(&c).unwrap().digest, p.digest);

    // A Windows shim is refused by name before it is shown for confirmation (no file access).
    for (shim, field) in [("claude.CMD", "program"), ("run.ps1", "program")] {
        c.launch = Launch::Executable {
            program: PathBuf::from(format!("{root}{sep}nowhere{sep}{shim}")),
        };
        let result = launch_preview(&c);
        if cfg!(windows) {
            assert_eq!(result.unwrap_err(), AdapterError::Shim { field }, "{shim}");
        } else {
            assert!(result.is_ok(), "{shim}");
        }
    }
    // Trailing dots and an alternate data stream still name the shim Windows runs.
    for (node_name, script_name, field) in [
        ("node.bat", "index.js", "node"),
        ("node", "x.CMD", "script"),
        ("node", "x.cmd.", "script"),
        ("node", "x.cmd:ads", "script"),
    ] {
        c.launch = Launch::NodeScript {
            node: PathBuf::from(format!("{root}{sep}n{sep}{node_name}")),
            script: PathBuf::from(format!("{root}{sep}n{sep}{script_name}")),
        };
        let result = launch_preview(&c);
        if cfg!(windows) {
            assert_eq!(
                result.unwrap_err(),
                AdapterError::Shim { field },
                "{script_name}"
            );
        } else {
            assert!(result.is_ok(), "{script_name}");
        }
    }
}
