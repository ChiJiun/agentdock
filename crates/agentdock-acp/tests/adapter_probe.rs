//! P3-11 connection test against the mock agent (P3-3). Every probe runs in an empty temp dir.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use agentdock_acp::adapters::{
    connection_test, launch_preview, AdapterReport, AuthMethodView, ModeStatus, ProbeFailure,
    ProbeStage, STDERR_TAIL_MAX_BYTES,
};
use agentdock_acp::{AdapterConfig, Launch};
use agentdock_core::redact::Redactor;
use common::{force_kill_image, gone_within, image_running, mock_agent, unique_mock_copy, TempDir};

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
    }
}

async fn probe_with(cfg: &AdapterConfig, dir: &Path, timeout: Duration) -> AdapterReport {
    connection_test(cfg, dir, timeout, &Redactor::new(&[], &[])).await
}

/// For a [`unique_mock_copy`]: on Linux, exec of a file another test thread's fork still holds
/// open for writing fails with ETXTBSY (`spawn_failed`); retry that case only.
async fn probe_copy(cfg: &AdapterConfig, dir: &Path, timeout: Duration) -> AdapterReport {
    for _ in 0..5 {
        let report = probe_with(cfg, dir, timeout).await;
        if report.error_code != Some(ProbeFailure::SpawnFailed) {
            return report;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    probe_with(cfg, dir, timeout).await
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
    let report = probe_copy(&cfg(exe.clone(), &[], None), dir.path(), TIMEOUT).await;
    let gone = gone_within(Duration::from_secs(5), || image_running(&exe)).await;
    if !gone {
        force_kill_image(&exe);
    }
    assert_eq!(report.stage, ProbeStage::Done);
    assert_eq!(report.error_code, None);
    assert_eq!(report.stderr_tail, None);
    assert!(gone, "agent still running after a successful probe");

    // `permission`: a prompt makes the mock ask for permission and wait for an answer the probe
    // never gives, so an awaited prompt would run into the timeout instead of reaching `done`.
    let started = Instant::now();
    let report = tokio::time::timeout(Duration::from_secs(10), probe("permission", None))
        .await
        .expect("the probe waited for a turn");
    assert_eq!(report.stage, ProbeStage::Done);
    assert!(started.elapsed() < Duration::from_secs(10), "probe waited");

    // `modes` with `--arg <file>`: the mock appends every set request to the file.
    let dir = TempDir::new("probe-set");
    let record = dir.path().join("set.log");
    let record_arg = record.to_string_lossy().into_owned();
    let cfg = cfg(
        mock_agent(),
        &["--scenario", "modes", "--arg", &record_arg],
        Some("code"),
    );
    let report = probe_with(&cfg, dir.path(), TIMEOUT).await;
    assert_eq!(report.stage, ProbeStage::Done);
    assert!(!record.exists(), "the probe sent a set request");

    // Secondary guard: the probe source never calls prompt or set_mode.
    let source = include_str!("../src/adapters/probe.rs");
    for call in [".prompt(", ".set_mode", ".cancel("] {
        assert!(!source.contains(call), "probe.rs calls {call}");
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
    let report = probe("auth-required", None).await;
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
}

#[tokio::test(flavor = "multi_thread")]
async fn hang_init_times_out_and_kills() {
    let dir = TempDir::new("probe-hang");
    let exe = unique_mock_copy(&dir, "probe-hang");
    let cfg = cfg(exe.clone(), &["--scenario", "hang-init"], None);
    let report = probe_copy(&cfg, dir.path(), Duration::from_secs(2)).await;
    let gone = gone_within(Duration::from_secs(5), || image_running(&exe)).await;
    if !gone {
        force_kill_image(&exe);
    }
    assert_eq!(report.error_code, Some(ProbeFailure::InitTimeout));
    assert_eq!(report.stage, ProbeStage::Spawn);
    assert!(gone, "mock still running after the probe returned");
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
}
