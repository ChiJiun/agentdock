//! P6-2: the Checks tab IPC shapes that `src/ipc/checks.ts` mirrors (CONVENTIONS §0 rule 10 (a)),
//! and the two read-side guards of `check_log` (task ownership, artifact path scope).
//! Each test uses its own temporary app data directory (with a space and CJK characters).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use agentdock_core::payload::check::CheckFinishState;
use agentdock_core::payload::common::ArtifactRef;
use agentdock_core::payload::task::AutoResumePolicy;
use agentdock_core::payload::{CheckFinishedPayload, CheckStartedPayload, TaskCreatedPayload};
use agentdock_core::{
    Actor, ActorKind, CheckId, CheckOrigin, EventBody, EventEnvelope, ProjectId, Redaction, TaskId,
    TaskState, TaskTrigger, Timestamp,
};
use agentdock_desktop::bootstrap::{bootstrap, BootstrapInput};
use agentdock_desktop::commands::checks::{
    list_checks, read_log, CheckLog, CheckView, ERROR_CODES, LOG_TAIL_BYTES,
};
use agentdock_desktop::state::Ready;
use agentdock_store::NewEvent;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "agent dock 測試-checks-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture() -> serde_json::Value {
    serde_json::from_str(include_str!("fixtures/ipc/check_view.json")).unwrap()
}

#[test]
fn check_view_matches_fixture() {
    let fx = fixture();
    let finished = CheckView {
        check_id: "chk_01JD0000000000000000000000".into(),
        name: "unit tests".into(),
        origin: "local".into(),
        state: "failed".into(),
        command: vec!["/opt/node bin/node".into(), "--test".into(), "a b".into()],
        exit_code: Some(1),
        duration_ms: Some(4210),
        started_at: "2026-12-08T02:10:00.000Z".into(),
        has_log: true,
    };
    assert_eq!(serde_json::to_value(&finished).unwrap(), fx["finished"]);

    let running = CheckView {
        check_id: "chk_01JD0000000000000000000001".into(),
        name: "typecheck".into(),
        origin: "local".into(),
        state: "running".into(),
        command: vec!["npm".into(), "run".into(), "typecheck".into()],
        exit_code: None,
        duration_ms: None,
        started_at: "2026-12-08T02:11:00.000Z".into(),
        has_log: false,
    };
    let json = serde_json::to_value(&running).unwrap();
    assert_eq!(json, fx["running"]);
    let object = json.as_object().unwrap();
    assert!(!object.contains_key("exit_code"), "absent, never null");
    assert!(!object.contains_key("duration_ms"), "absent, never null");

    let log = CheckLog {
        text: "## stdout\nok\n".into(),
        truncated: false,
    };
    assert_eq!(serde_json::to_value(&log).unwrap(), fx["log"]);
}

/// `checks_hold` answers a `VerifyHold`; `src/ipc/checks.ts` `isChecksHold` parses the same
/// fixture. The code is the one of `TaskError::WorktreeChangedAfterChecks`.
#[test]
fn hold_matches_fixture() {
    let fx = fixture();
    let hold = agentdock_orchestrator::tasks::VerifyHold {
        code: agentdock_orchestrator::tasks::WORKTREE_CHANGED_AFTER_CHECKS,
        head_changed: false,
        dirty: true,
        files: vec!["gen.txt".to_owned(), "out/report.json".to_owned()],
        files_capped: false,
        branch_changed: false,
        tested_head: Some("a1b2c3d".to_owned()),
        head: Some("e4f5a6b".to_owned()),
    };
    assert_eq!(serde_json::to_value(&hold).unwrap(), fx["hold"]);
    assert!(ERROR_CODES.contains(&hold.code));
}

#[test]
fn error_codes_match_fixture() {
    let want: BTreeSet<String> = fixture()["error_codes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    let have: BTreeSet<String> = ERROR_CODES.iter().map(|c| c.to_string()).collect();
    assert_eq!(have, want);
    // Every code `CheckServiceError` maps to is a listed one (the mapping is an exhaustive match).
    for code in check_error_codes_of_service() {
        assert!(have.contains(code), "{code} is not in ERROR_CODES");
    }
}

fn check_error_codes_of_service() -> Vec<&'static str> {
    use agentdock_integrations::worktree::WorktreeStatus;
    use agentdock_orchestrator::checks::CheckServiceError as E;
    [
        E::WrongState,
        E::UnknownCheck,
        E::Busy,
        E::WorktreeNotReady(WorktreeStatus::Relocated),
        E::Internal(String::new()),
    ]
    .iter()
    .map(agentdock_desktop::commands::checks::checks_error_code)
    .collect()
}

// ---- check_log guards -----------------------------------------------------------------------

struct Env {
    ready: Ready,
    dir: TempDir,
}

fn env(tag: &str) -> Env {
    env_in(tag, |dir| dir.join("app data 資料"))
}

/// `data_dir` of the app, derived from the temporary directory.
fn env_in(tag: &str, data_dir: impl FnOnce(&Path) -> PathBuf) -> Env {
    let dir = TempDir::new(tag);
    let data_dir = data_dir(&dir.0);
    let ready = bootstrap(BootstrapInput {
        data_dir,
        host_env: &[],
        home_dirs: vec![],
        now: Timestamp::now(),
    })
    .unwrap();
    Env { ready, dir }
}

fn append(ready: &Ready, project: &ProjectId, task: &TaskId, actor: ActorKind, body: EventBody) {
    let now = Timestamp::now();
    let envelope = EventEnvelope::new_live(
        ready.store.authority().clone(),
        Some(project.clone()),
        Some(task.clone()),
        None,
        Actor {
            kind: actor,
            id: None,
        },
        &body,
        Redaction {
            policy_version: 1,
            applied_rules: vec![],
        },
        now,
        now,
    );
    ready
        .store
        .transact(|tx| tx.append(NewEvent { envelope }))
        .unwrap();
}

/// A task (with its project) in `verifying`: T01, T02, T04, T13 of the transition table.
fn verifying_task(ready: &Ready) -> (ProjectId, TaskId) {
    let project = ProjectId::generate();
    let task = TaskId::generate();
    let now = Timestamp::now();
    ready
        .store
        .transact(|tx| {
            // The path is the id: one live project per folder (P2-9a `projects_live_path`).
            tx.sql().execute(
                "INSERT INTO projects (project_id, name, local_path, environment_id, \
                 created_at) VALUES (?1, 'p', ?1, 'env_x', ?2)",
                [project.as_str(), now.to_string().as_str()],
            )?;
            Ok(())
        })
        .unwrap();
    append(
        ready,
        &project,
        &task,
        ActorKind::User,
        EventBody::TaskCreated(TaskCreatedPayload {
            objective: "x".into(),
            state: TaskState::Queued,
            issue_url: None,
            branch: None,
            worktree_path: None,
            adapter_id: None,
            auto_resume_policy: AutoResumePolicy {
                on_quota_reset: false,
                on_rate_limit: false,
            },
        }),
    );
    for (from, to, trigger) in [
        (
            TaskState::Queued,
            TaskState::Preparing,
            TaskTrigger::Scheduled,
        ),
        (
            TaskState::Preparing,
            TaskState::Running,
            TaskTrigger::SessionReady,
        ),
        (
            TaskState::Running,
            TaskState::Verifying,
            TaskTrigger::ImplementationDone,
        ),
    ] {
        append(
            ready,
            &project,
            &task,
            ActorKind::Orchestrator,
            EventBody::TaskStateChanged(agentdock_core::payload::TaskStateChangedPayload {
                from,
                to,
                trigger,
                resume_phase: None,
                return_state: None,
                approval_id: None,
                interruption: None,
                failure: None,
                checkpoint_id: None,
                acceptance_ack: None,
            }),
        );
    }
    (project, task)
}

/// One finished check with the given artifact; returns its id.
fn finished_check(
    ready: &Ready,
    project: &ProjectId,
    task: &TaskId,
    artifact: Option<ArtifactRef>,
) -> CheckId {
    let id = CheckId::generate();
    append(
        ready,
        project,
        task,
        ActorKind::Orchestrator,
        EventBody::CheckStarted(CheckStartedPayload {
            check_id: id.clone(),
            name: "unit".into(),
            origin: CheckOrigin::Local,
            command: Some(vec!["node".into(), "a b".into()]),
            cwd: None,
            external_url: None,
        }),
    );
    append(
        ready,
        project,
        task,
        ActorKind::Orchestrator,
        EventBody::CheckFinished(CheckFinishedPayload {
            check_id: id.clone(),
            state: CheckFinishState::Failed,
            exit_code: Some(1),
            duration_ms: Some(1234),
            artifact,
        }),
    );
    id
}

#[test]
fn list_reads_command_duration_and_log_flag_newest_first() {
    let e = env("list");
    let (project, task) = verifying_task(&e.ready);
    let artifact = e.ready.artifacts.put(b"log text", "log").unwrap();
    let first = finished_check(&e.ready, &project, &task, Some(artifact));
    let second = finished_check(&e.ready, &project, &task, None);

    let views = list_checks(&e.ready.store, &task).unwrap();
    let ids: Vec<&str> = views.iter().map(|v| v.check_id.as_str()).collect();
    assert_eq!(ids, [second.as_str(), first.as_str()], "newest first");
    let newest = &views[0];
    assert_eq!(newest.state, "failed");
    assert_eq!(newest.exit_code, Some(1));
    assert_eq!(newest.duration_ms, Some(1234));
    assert_eq!(newest.command, ["node", "a b"]);
    assert!(!newest.has_log);
    assert!(views[1].has_log);
    assert!(!views[1].started_at.is_empty());

    assert_eq!(
        list_checks(&e.ready.store, &TaskId::generate())
            .unwrap_err()
            .code,
        "not_found"
    );
}

#[test]
fn check_log_reads_the_tail_and_marks_truncation() {
    let e = env("tail");
    let (project, task) = verifying_task(&e.ready);
    let mut big = vec![b'a'; usize::try_from(LOG_TAIL_BYTES).unwrap()];
    big.extend_from_slice(b"END");
    let artifact = e.ready.artifacts.put(&big, "log").unwrap();
    let id = finished_check(&e.ready, &project, &task, Some(artifact));
    let log = read_log(&e.ready, &task, &id).unwrap();
    assert!(log.truncated);
    assert!(log.text.ends_with("END"));
    assert_eq!(log.text.len() as u64, LOG_TAIL_BYTES);

    let small = e.ready.artifacts.put(b"short", "log").unwrap();
    let id = finished_check(&e.ready, &project, &task, Some(small));
    let log = read_log(&e.ready, &task, &id).unwrap();
    assert_eq!((log.text.as_str(), log.truncated), ("short", false));
}

#[test]
fn check_log_rejects_other_task() {
    let e = env("other");
    let (project_a, task_a) = verifying_task(&e.ready);
    let (project_b, task_b) = verifying_task(&e.ready);
    let secret = e.ready.artifacts.put(b"task B private log", "log").unwrap();
    let check_b = finished_check(&e.ready, &project_b, &task_b, Some(secret));
    let own = e.ready.artifacts.put(b"task A log", "log").unwrap();
    let check_a = finished_check(&e.ready, &project_a, &task_a, Some(own));

    assert_eq!(
        read_log(&e.ready, &task_b, &check_b).unwrap().text,
        "task B private log"
    );
    assert_eq!(
        read_log(&e.ready, &task_a, &check_a).unwrap().text,
        "task A log"
    );
    // B's check id asked for with A's task id: not found, and nothing of B's log.
    let err = read_log(&e.ready, &task_a, &check_b).unwrap_err();
    assert_eq!(err.code, "not_found");
    assert!(!err.message.contains("private"));
}

/// An artifact path that leaves the artifact root reads nothing, whatever the file holds.
#[test]
fn check_log_rejects_path_outside_artifacts() {
    let e = env("outside");
    let (project, task) = verifying_task(&e.ready);
    let outside = e.dir.0.join("secret.txt");
    std::fs::write(&outside, "TOP SECRET").unwrap();
    let root = e.ready.artifacts.root().to_path_buf();
    let candidates = [
        "../../secret.txt".to_string(),
        "sha256/../../../secret.txt".to_string(),
        outside.to_string_lossy().into_owned(),
        // The data dir is the artifact root's parent: its database must not be readable either.
        format!(
            "../{}",
            Path::new(agentdock_desktop::bootstrap::DB_FILE_NAME).display()
        ),
    ];
    for path in candidates {
        let tampered = ArtifactRef {
            path,
            sha256: agentdock_core::Sha256Hex::parse(&"b".repeat(64)).unwrap(),
            bytes: 10,
        };
        let id = finished_check(&e.ready, &project, &task, Some(tampered.clone()));
        let err = read_log(&e.ready, &task, &id).unwrap_err();
        assert_eq!(err.code, "log_unavailable", "{}", tampered.path);
        assert!(!err.message.contains("SECRET"));
    }
    assert!(root.is_dir());
}

/// The configured artifact root is not in canonical form (here a `..` segment; on the Windows
/// runner the temporary directory is an 8.3 short name): a legitimate log is still read, and an
/// escaping path is still refused.
#[test]
fn check_log_reads_when_artifact_root_is_not_canonical() {
    let e = env_in("noncanon", |dir| {
        std::fs::create_dir_all(dir.join("detour")).unwrap();
        dir.join("detour").join("..").join("app data 資料")
    });
    let (project, task) = verifying_task(&e.ready);
    let artifact = e.ready.artifacts.put(b"through a detour", "log").unwrap();
    let id = finished_check(&e.ready, &project, &task, Some(artifact));
    assert_eq!(
        read_log(&e.ready, &task, &id).unwrap().text,
        "through a detour"
    );
    let escaping = ArtifactRef {
        path: "../../secret.txt".into(),
        sha256: agentdock_core::Sha256Hex::parse(&"c".repeat(64)).unwrap(),
        bytes: 1,
    };
    let id = finished_check(&e.ready, &project, &task, Some(escaping));
    assert_eq!(
        read_log(&e.ready, &task, &id).unwrap_err().code,
        "log_unavailable"
    );
}

#[test]
fn check_without_artifact_has_no_log() {
    let e = env("nolog");
    let (project, task) = verifying_task(&e.ready);
    let id = finished_check(&e.ready, &project, &task, None);
    assert_eq!(
        read_log(&e.ready, &task, &id).unwrap_err().code,
        "log_unavailable"
    );
}
