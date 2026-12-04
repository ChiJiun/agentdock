//! `environment_report` (P5-4): the read-only environment check for the settings panel and the
//! composer warning. Nothing is written: no install, no PATH change, no agent setting, and the
//! result is not stored in the event log (environment state is not task history).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use agentdock_acp::{load_adapter_file, Launch};
use agentdock_integrations::checks::{CheckDef, CheckFile};
use agentdock_integrations::env_check::{self, AdapterUse, EnvInputs, EnvReport};

use super::IpcError;
use crate::state::AppState;

/// `<app data>/checks.json` (P6-1a); only read here, for the "not run on this platform" list.
const CHECK_FILE_NAME: &str = "checks.json";

#[tauri::command]
pub async fn environment_report(state: tauri::State<'_, AppState>) -> Result<EnvReport, IpcError> {
    let path_dirs: Vec<PathBuf> =
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
    // Only AgentDock's own process environment (never an agent's settings file).
    let env = |name: &str| -> Option<OsString> { std::env::var_os(name) };
    environment_report_in(&state, path_dirs, &env).await
}

/// Body of `environment_report`: refused until startup is Ready, like every command except
/// `startup_status`. `path_dirs` and `env` are the host's (injected by tests).
pub(crate) async fn environment_report_in(
    state: &AppState,
    path_dirs: Vec<PathBuf>,
    env: &(dyn Fn(&str) -> Option<OsString> + Sync),
) -> Result<EnvReport, IpcError> {
    let ready = state.ready()?;
    let (adapters, checks, unreadable) = configured(&ready.data_dir);
    let mut report = env_check::run(EnvInputs {
        path_dirs,
        env,
        // AgentDock has no git path setting yet; P5-1's discovery then uses PATH only.
        git_setting: None,
        adapters: &adapters,
        checks: &checks,
    })
    .await;
    report.unreadable_files = unreadable.into_iter().map(str::to_string).collect();
    Ok(report)
}

/// The configured adapters and checks, and the names of the files that exist but could not be
/// read. Such a file counts as empty here (the report is informational; the adapter and check
/// screens report the error itself), and the panel says that it could not be read.
fn configured(data_dir: &Path) -> (Vec<AdapterUse>, Vec<CheckDef>, Vec<&'static str>) {
    let mut unreadable = Vec::new();
    let file = load_adapter_file(&data_dir.join(super::ADAPTER_FILE_NAME));
    if file.is_err() {
        unreadable.push(super::ADAPTER_FILE_NAME);
    }
    let adapters = file
        .map(|f| f.adapters)
        .unwrap_or_default()
        .into_iter()
        .map(|a| {
            let (node_script, path) = match &a.launch {
                Launch::Executable { program } => (false, program),
                Launch::NodeScript { script, .. } => (true, script),
            };
            AdapterUse {
                id: a.id,
                node_script,
                launch_path: path.to_string_lossy().into_owned(),
            }
        })
        .collect();
    let checks = match CheckFile::load(&data_dir.join(CHECK_FILE_NAME)) {
        Ok(f) => f.projects.into_values().flatten().collect(),
        Err(_) => {
            unreadable.push(CHECK_FILE_NAME);
            vec![]
        }
    };
    (adapters, checks, unreadable)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agentdock_integrations::env_check::{
        Probe, ProbeResult, ProbeStatus, Severity, NOT_FOUND, REASONS, VERSION_TOO_OLD,
    };
    use std::collections::BTreeSet;

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!("../../tests/fixtures/ipc/env_report.json")).unwrap()
    }

    fn fixture_set(key: &str) -> BTreeSet<String> {
        fixture()[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect()
    }

    fn names<T: serde::Serialize>(values: Vec<T>) -> BTreeSet<String> {
        values
            .iter()
            .map(|v| {
                serde_json::to_value(v)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn env_report_matches_fixture() {
        let report = EnvReport {
            os: "windows",
            probes: vec![
                ProbeResult {
                    probe: Probe::GitBash,
                    status: ProbeStatus::Missing,
                    severity: Severity::Advisory,
                    path: None,
                    version: None,
                    distribution: None,
                    reason: Some(NOT_FOUND),
                    used_by: vec!["claude".into()],
                },
                ProbeResult {
                    probe: Probe::Git,
                    status: ProbeStatus::Unusable,
                    severity: Severity::Blocking,
                    path: Some("~\\scoop\\apps\\git\\current\\cmd\\git.exe".into()),
                    version: Some("2.20.0".into()),
                    distribution: Some("git_for_windows".into()),
                    reason: Some(VERSION_TOO_OLD),
                    used_by: vec!["agentdock".into()],
                },
                ProbeResult {
                    probe: Probe::Node,
                    status: ProbeStatus::Found,
                    severity: Severity::Info,
                    path: Some("C:\\Program Files\\nodejs\\node.exe".into()),
                    version: Some("22.11.0".into()),
                    distribution: None,
                    reason: None,
                    used_by: vec![],
                },
            ],
            platform_skipped_checks: vec!["linux verifier".into()],
            unreadable_files: vec!["checks.json".into()],
        };
        assert_eq!(serde_json::to_value(&report).unwrap(), fixture()["report"]);
    }

    /// Each list is walked through an exhaustive `match`: a new variant does not compile until
    /// it is listed here, and then the fixture (and the TS arrays checked against it) must list it.
    #[test]
    fn env_values_match_fixture() {
        fn next_probe(p: Option<Probe>) -> Option<Probe> {
            match p {
                None => Some(Probe::Git),
                Some(Probe::Git) => Some(Probe::GitBash),
                Some(Probe::GitBash) => Some(Probe::ClaudeGitBashPath),
                Some(Probe::ClaudeGitBashPath) => Some(Probe::Pwsh),
                Some(Probe::Pwsh) => Some(Probe::WindowsPowershell),
                Some(Probe::WindowsPowershell) => Some(Probe::Node),
                Some(Probe::Node) => Some(Probe::Wsl),
                Some(Probe::Wsl) => None,
            }
        }
        fn next_status(s: Option<ProbeStatus>) -> Option<ProbeStatus> {
            match s {
                None => Some(ProbeStatus::Found),
                Some(ProbeStatus::Found) => Some(ProbeStatus::Missing),
                Some(ProbeStatus::Missing) => Some(ProbeStatus::Unusable),
                Some(ProbeStatus::Unusable) => None,
            }
        }
        fn next_severity(s: Option<Severity>) -> Option<Severity> {
            match s {
                None => Some(Severity::Blocking),
                Some(Severity::Blocking) => Some(Severity::Advisory),
                Some(Severity::Advisory) => Some(Severity::Info),
                Some(Severity::Info) => None,
            }
        }
        let probes: Vec<Probe> =
            std::iter::successors(next_probe(None), |p| next_probe(Some(*p))).collect();
        let statuses: Vec<ProbeStatus> =
            std::iter::successors(next_status(None), |s| next_status(Some(*s))).collect();
        let severities: Vec<Severity> =
            std::iter::successors(next_severity(None), |s| next_severity(Some(*s))).collect();
        assert_eq!(names(probes), fixture_set("probes"));
        assert_eq!(names(statuses), fixture_set("statuses"));
        assert_eq!(names(severities), fixture_set("severities"));
        let reasons: BTreeSet<String> = REASONS.iter().map(|r| r.to_string()).collect();
        assert_eq!(reasons.len(), REASONS.len(), "REASONS has a duplicate");
        assert_eq!(reasons, fixture_set("reasons"));
    }

    fn no_env(_: &str) -> Option<OsString> {
        None
    }

    #[test]
    fn env_report_refused_until_ready() {
        let state = AppState::default();
        let err = tauri::async_runtime::block_on(environment_report_in(&state, vec![], &no_env))
            .unwrap_err();
        assert_eq!(err.code, "starting");
    }

    /// The command reads `<app data>/adapters.json`: a `NodeScript` adapter makes a missing
    /// `node` blocking. An unreadable `checks.json` is reported, not silently dropped.
    #[test]
    fn env_adapter_file_drives_node_severity() {
        let dir = std::env::temp_dir().join(format!("agent dock 測試-env-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let data_dir = dir.join("app data");
        let state = AppState::default();
        let boot = crate::bootstrap::bootstrap(crate::bootstrap::BootstrapInput {
            data_dir: data_dir.clone(),
            host_env: &[],
            home_dirs: vec![],
            now: agentdock_core::time::Timestamp::now(),
        })
        .unwrap();
        state.set(Ok(std::sync::Arc::new(boot)));

        let node = dir.join(if cfg!(windows) { "node.exe" } else { "node" });
        let script = dir.join("node_modules").join("codex-acp").join("index.js");
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::write(&node, "").unwrap();
        std::fs::write(&script, "").unwrap();
        let file = serde_json::json!({
            "version": 1,
            "adapters": [{
                "id": "codex",
                "label": "Codex",
                "launch": { "type": "node_script", "node": node, "script": script },
            }],
        });
        std::fs::write(
            data_dir.join(super::super::ADAPTER_FILE_NAME),
            file.to_string(),
        )
        .unwrap();
        std::fs::write(data_dir.join(CHECK_FILE_NAME), "not json").unwrap();

        // No PATH entries: node is missing.
        let report =
            tauri::async_runtime::block_on(environment_report_in(&state, vec![], &no_env)).unwrap();
        let node = report
            .probes
            .iter()
            .find(|p| p.probe == Probe::Node)
            .unwrap();
        assert_eq!(node.status, ProbeStatus::Missing, "{node:?}");
        assert_eq!(node.severity, Severity::Blocking, "{node:?}");
        assert_eq!(node.used_by, vec!["codex".to_string()]);
        assert_eq!(report.unreadable_files, vec!["checks.json".to_string()]);
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }
}
