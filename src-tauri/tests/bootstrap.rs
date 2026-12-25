//! P3-7 `bootstrap` tests: called directly, no Tauri runtime. Every test uses its own temporary
//! app data directory (with a space and CJK characters), never the user's real app data.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use agentdock_core::{
    AuthorityId, CheckId, EventEnvelope, ProjectId, SessionId, TaskId, Timestamp,
};
use agentdock_desktop::bootstrap::{bootstrap, is_secret_env_name, BootstrapInput};
use agentdock_desktop::state::{Ready, StartupStatus};
use agentdock_store::{NewEvent, OpenOptions, Store};
use serde_json::{json, Value};

const DB_FILE: &str = "agentdock.sqlite3";

/// A fresh directory under the system temp dir; removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "agent dock 測試-boot-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    /// The app data directory (not created yet: bootstrap creates it).
    fn data_dir(&self) -> PathBuf {
        self.0.join("app data 資料")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn input(data_dir: &Path, env: &[(String, String)]) -> Result<Ready, StartupStatus> {
    bootstrap(BootstrapInput {
        data_dir: data_dir.to_path_buf(),
        host_env: env,
        home_dirs: vec![],
        now: Timestamp::now(),
    })
}

fn start(data_dir: &Path) -> Result<Ready, StartupStatus> {
    input(data_dir, &[])
}

fn failed(r: Result<Ready, StartupStatus>) -> (String, Option<String>) {
    match r {
        Err(StartupStatus::Failed { code, backup, .. }) => (code, backup),
        Err(other) => panic!("expected Failed, got {other:?}"),
        Ok(ready) => panic!("expected Failed, got {ready:?}"),
    }
}

/// Writes one transaction of `(type, actor, session, payload)` events through the store API.
fn commit(
    store: &Store,
    project: &ProjectId,
    task: &TaskId,
    events: &[(&str, Value, Option<&SessionId>, Value)],
) {
    let now = Timestamp::now().to_rfc3339_millis();
    store
        .transact(|tx| {
            for (ty, actor, session, payload) in events {
                let mut env = json!({
                    "schema_version": 1,
                    "id": agentdock_core::EventId::generate().as_str(),
                    "authority_id": "local",
                    "seq": 0,
                    "occurred_at": now,
                    "recorded_at": now,
                    "project_id": project.as_str(),
                    "task_id": task.as_str(),
                    "type": ty,
                    "actor": actor,
                    "provenance": "live",
                    "redaction": {"policy_version": 1, "applied_rules": []},
                    "payload": payload,
                });
                if let Some(s) = session {
                    env["session_id"] = json!(s.as_str());
                }
                let envelope: EventEnvelope = serde_json::from_value(env).unwrap();
                tx.append(NewEvent { envelope })?;
            }
            Ok(())
        })
        .unwrap();
}

#[test]
fn fresh_data_dir_starts_ready() {
    let tmp = TempDir::new("fresh");
    let dir = tmp.data_dir();
    let ready = start(&dir).unwrap();
    assert!(dir.join(DB_FILE).is_file());
    assert!(dir.join("artifacts").is_dir());
    assert!(dir.join("worktrees").is_dir());
    assert!(ready.recovery.is_empty());
    assert_eq!(ready.data_dir, dir);
}

#[test]
fn the_denial_limit_is_wired() {
    let tmp = TempDir::new("denial limit");
    let ready = start(&tmp.data_dir()).unwrap();
    assert!(ready.approvals.has_refusal_observer());
}

#[test]
fn recovery_runs_before_ready() {
    let tmp = TempDir::new("recovery");
    let dir = tmp.data_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let (project, task, session, check) = (
        ProjectId::generate(),
        TaskId::generate(),
        SessionId::generate(),
        CheckId::generate(),
    );
    {
        let store = Store::open(OpenOptions {
            path: dir.join(DB_FILE),
            authority: AuthorityId::local(),
        })
        .unwrap();
        let step = |from: &str, to: &str, trigger: &str| json!({"from": from, "to": to, "trigger": trigger});
        let user = json!({"kind": "user", "id": "local-user"});
        let orch = json!({"kind": "orchestrator"});
        let adapter = json!({"kind": "adapter", "id": "mock"});
        let s = Some(&session);
        let turn = agentdock_core::TurnId::generate();
        let script = [
            vec![(
                "task.created",
                user.clone(),
                None,
                json!({"objective": "bootstrap recovery", "state": "queued",
                       "auto_resume_policy": {"on_quota_reset": false, "on_rate_limit": false}}),
            )],
            vec![(
                "task.state_changed",
                orch.clone(),
                None,
                step("queued", "preparing", "scheduled"),
            )],
            vec![(
                "session.created",
                orch.clone(),
                s,
                json!({"role": "primary", "adapter_id": "mock", "launch_method": "new"}),
            )],
            // Snapshot shape of docs/contracts/fixtures/01-happy-path-pr.jsonl seq 4.
            vec![(
                "session.capabilities_detected",
                adapter.clone(),
                s,
                json!({"snapshot": {
                    "protocol": "acp", "protocol_version": 1, "track": "v1_stable",
                    "detected_at": "2026-11-17T02:00:03.000Z",
                    "agent_info": {"name": "mock-acp-agent", "version": "0.1.0"},
                    "auth_method_ids": [],
                    "acp_agent_capabilities": {"loadSession": false},
                    "features": {
                        "load_session": false, "resume_session": false, "close_session": false,
                        "list_sessions": false, "delete_session": false,
                        "additional_directories": false, "system_prompt": false,
                        "prompt_image": false, "prompt_audio": false,
                        "prompt_embedded_context": false, "mcp_http": false, "mcp_sse": false,
                        "logout": false
                    },
                    "client_advertised": {
                        "fs_read_text_file": false, "fs_write_text_file": false, "terminal": false
                    },
                    "unstable_opt_ins": []
                }}),
            )],
            vec![(
                "session.state_changed",
                adapter,
                s,
                json!({"from": "starting", "to": "idle", "trigger": "session_ready",
                       "external_session_id": "acp-1"}),
            )],
            vec![(
                "task.state_changed",
                orch.clone(),
                None,
                step("preparing", "running", "session_ready"),
            )],
            vec![
                (
                    "session.prompt_submitted",
                    user.clone(),
                    s,
                    json!({"turn_id": turn.as_str(), "origin": "user", "content": {"text": "go"}}),
                ),
                (
                    "session.state_changed",
                    user,
                    s,
                    json!({"from": "idle", "to": "active", "trigger": "prompt_submitted",
                           "turn_id": turn.as_str()}),
                ),
            ],
            vec![(
                "check.started",
                orch,
                None,
                json!({"check_id": check.as_str(), "name": "cargo test", "origin": "local"}),
            )],
        ];
        for events in &script {
            commit(&store, &project, &task, events);
        }
    }

    let ready = start(&dir).unwrap();
    assert_eq!(ready.recovery.sessions_disconnected, vec![session]);
    assert_eq!(ready.recovery.checks_marked_unknown, vec![check]);
    assert_eq!(ready.recovery.tasks_interrupted, vec![task]);
    let events = ready
        .store
        .events_after(&AuthorityId::local(), 0, usize::MAX)
        .unwrap();
    assert_eq!(
        events.last().map(|e| e.event_type.as_str()),
        Some("system.recovery_completed")
    );
}

#[test]
fn second_instance_reports_already_running() {
    let tmp = TempDir::new("second");
    let dir = tmp.data_dir();
    let first = start(&dir).unwrap();
    let (code, backup) = failed(start(&dir));
    assert_eq!(code, "already_running");
    assert_eq!(backup, None);
    drop(first);
    // The lock is released with the first instance; the data is still usable.
    start(&dir).unwrap();
}

#[test]
fn corrupt_db_reports_backup_and_keeps_original() {
    let tmp = TempDir::new("corrupt");
    let dir = tmp.data_dir();
    drop(start(&dir).unwrap());
    let db = dir.join(DB_FILE);
    let mut bytes = std::fs::read(&db).unwrap();
    assert!(bytes.len() > 2 * 4096, "database has more than one page");
    let (from, to) = ((bytes.len() / 4).max(4096), bytes.len() * 3 / 4);
    for b in &mut bytes[from..to] {
        *b = 0x5A;
    }
    std::fs::write(&db, &bytes).unwrap();

    let (code, backup) = failed(start(&dir));
    assert_eq!(code, "database_corrupt");
    match start(&dir) {
        Err(StartupStatus::Failed { data_dir, .. }) => {
            assert_eq!(data_dir, Some(dir.display().to_string()), "folder reported");
        }
        other => panic!("{:?}", other.err()),
    }
    let backup = backup.expect("backup path reported");
    assert!(Path::new(&backup).exists());
    assert_eq!(
        std::fs::read(&db).unwrap(),
        bytes,
        "original kept unchanged"
    );
}

#[test]
fn too_new_schema_reported() {
    let tmp = TempDir::new("too-new");
    let dir = tmp.data_dir();
    drop(start(&dir).unwrap());
    let db = dir.join(DB_FILE);
    let mut bytes = std::fs::read(&db).unwrap();
    // SQLite header: `user_version` is the big-endian u32 at offset 60.
    bytes[60..64].copy_from_slice(&999u32.to_be_bytes());
    std::fs::write(&db, &bytes).unwrap();

    let (code, _) = failed(start(&dir));
    assert_eq!(code, "database_too_new");
    assert_eq!(
        std::fs::read(&db).unwrap(),
        bytes,
        "original kept unchanged"
    );
}

#[test]
fn unusable_data_dir_reports_startup_io_with_the_folder() {
    let tmp = TempDir::new("io");
    let dir = tmp.data_dir();
    // A file where the app data directory should be: create_dir_all fails, nothing is removed.
    std::fs::write(&dir, b"not a directory").unwrap();
    match start(&dir) {
        Err(StartupStatus::Failed {
            code,
            message,
            data_dir,
            ..
        }) => {
            assert_eq!(code, "startup_io");
            assert!(
                !message.contains(&*dir.to_string_lossy()),
                "kind only: {message}"
            );
            assert_eq!(data_dir, Some(dir.display().to_string()));
        }
        other => panic!("expected startup_io, got {:?}", other.err()),
    }
    assert_eq!(std::fs::read(&dir).unwrap(), b"not a directory");
}

#[test]
fn secret_env_values_are_redacted() {
    let tmp = TempDir::new("secrets");
    let env = vec![
        ("OPENAI_API_KEY".to_string(), "sk-test-abcdefgh".to_string()),
        ("MY_TOKEN".to_string(), "short".to_string()),
        ("PATH".to_string(), "C:\\Windows\\System32".to_string()),
    ];
    let ready = input(&tmp.data_dir(), &env).unwrap();
    let out = ready.redactor.redact_text("x sk-test-abcdefgh").value;
    assert!(!out.contains("sk-test-abcdefgh"), "{out}");
    assert_eq!(
        ready.redactor.redact_text("a short word").value,
        "a short word"
    );
    assert_eq!(
        ready.redactor.redact_text("C:\\Windows\\System32").value,
        "C:\\Windows\\System32",
        "values of non-secret names are not known secrets"
    );
}

#[test]
fn secret_env_name_rules() {
    for name in [
        "anthropic_api_key",
        "GH_TOKEN",
        "DB_PASSWORD",
        "CODEX_HOME",
        "OPENAI_ORG",
        "GITHUB_PAT",
        "my_client_secret",
        "NPM_TOKEN",
    ] {
        assert!(is_secret_env_name(name), "{name} should be secret");
    }
    for name in ["PATH", "USERNAME", "HOME", "TOKENIZER", "", "GHOST"] {
        assert!(!is_secret_env_name(name), "{name} should not be secret");
    }
}

#[test]
fn artifacts_root_inside_data_dir() {
    let tmp = TempDir::new("artifacts");
    let dir = tmp.data_dir();
    let ready = start(&dir).unwrap();
    assert_eq!(ready.artifacts.root(), dir.join("artifacts"));
    let artifact = ready.artifacts.put(b"redacted tool output", "txt").unwrap();
    let file = ready.artifacts.root().join(&artifact.path);
    assert!(file.is_file());
    assert!(file.starts_with(dir.join("artifacts")));
}
