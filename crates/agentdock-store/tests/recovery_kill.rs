//! P2-6 hard-kill tests: the crash harness is killed (SIGKILL / TerminateProcess) at every gap of
//! "persist then act"; the parent reopens the store, recovers, and checks that nothing
//! non-repeatable can run twice.

mod common;

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use agentdock_core::{
    ApprovalState, EventEnvelope, InterruptionReason, OperationState, ResumePhase, TaskState,
    Timestamp,
};
use agentdock_store::{Error, NewEvent, OpenOptions, Store, TaskRow};
use serde_json::json;

/// Killed on drop so a failing test leaves no process behind.
struct Harness(Child);

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Runs the harness to `point`, kills it there, and returns the database path.
fn crash_at(dir: &tempfile::TempDir, point: &str) -> PathBuf {
    let db = dir.path().join("事件 store.db");
    let mut child = Harness(
        Command::new(env!("CARGO_BIN_EXE_agentdock-store-crash-harness"))
            .arg(&db)
            .arg(point)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    let mut out = BufReader::new(child.0.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "READY-TO-DIE", "harness did not reach {point}");
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    db
}

/// Retries while the OS has not yet released the dead child's lock (Windows may be late).
fn reopen(path: &Path) -> Store {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match Store::open(OpenOptions {
            path: path.to_path_buf(),
            authority: agentdock_core::AuthorityId::local(),
        }) {
            Ok(store) => return store,
            Err(Error::AlreadyOpen) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => panic!("reopen failed: {e:?}"),
        }
    }
}

fn events(store: &Store) -> Vec<EventEnvelope> {
    store
        .events_after(&agentdock_core::AuthorityId::local(), 0, usize::MAX)
        .unwrap()
}

fn only_task(store: &Store) -> TaskRow {
    let mut tasks = store.tasks().unwrap();
    assert_eq!(tasks.len(), 1);
    tasks.pop().unwrap()
}

fn marker_exists(db: &Path, op: &str) -> bool {
    let mut p = db.as_os_str().to_owned();
    p.push(format!(".effect-{op}"));
    Path::new(&p).exists()
}

/// Recovers after the crash and runs the checks every scenario shares: interrupted for
/// `host_crashed` without auto-resume, a second recovery writes nothing, and an orchestrator
/// `operation.started` for the same operation is refused (`rerun_push_after_crash`).
fn recover_and_check(db: &Path, phase: ResumePhase) -> (Store, TaskRow) {
    let store = reopen(db);
    let report = store.recover(Timestamp::now()).unwrap();
    assert!(!report.is_empty());
    let task = only_task(&store);
    assert_eq!(task.state, TaskState::Interrupted);
    let intr = task.interruption.clone().unwrap();
    assert_eq!(intr.reason, InterruptionReason::HostCrashed);
    assert_eq!(intr.phase, phase);
    assert!(!intr.auto_resume_armed);
    assert_eq!(report.tasks_interrupted, vec![task.id.clone()]);

    let before = store
        .head_seq(&agentdock_core::AuthorityId::local())
        .unwrap();
    assert!(store.recover(Timestamp::now()).unwrap().is_empty());
    assert_eq!(
        store
            .head_seq(&agentdock_core::AuthorityId::local())
            .unwrap(),
        before
    );
    assert!(!events(&store)
        .iter()
        .any(|e| e.provenance == agentdock_core::Provenance::Recovery
            && e.event_type.as_str() == "operation.started"));

    let op = store.operations_of(&task.id).unwrap().pop().unwrap();
    let last = events(&store).pop().unwrap();
    let mut restart: EventEnvelope = serde_json::from_value(json!({
        "schema_version": 1, "id": agentdock_core::EventId::generate().as_str(),
        "authority_id": "local", "seq": 0,
        "occurred_at": last.recorded_at, "recorded_at": last.recorded_at,
        "project_id": task.project_id.as_str(), "task_id": task.id.as_str(),
        "type": "operation.started", "actor": {"kind": "orchestrator"}, "provenance": "live",
        "redaction": {"policy_version": 1, "applied_rules": []},
        "payload": {"operation_id": op.id.as_str(), "approval_id": op.approval_id.as_str()},
    }))
    .unwrap();
    restart.occurred_at = Timestamp::now();
    let refused = store.transact(|tx| tx.append(NewEvent { envelope: restart }));
    assert!(
        matches!(&refused, Err(Error::Rejected(m)) if m.contains("executes at most once")),
        "a second start must be refused: {refused:?}"
    );
    (store, task)
}

#[test]
fn after_operation_recorded() {
    let dir = common::temp_dir();
    let db = crash_at(&dir, "after_operation_recorded");
    let (store, task) = recover_and_check(&db, ResumePhase::Running);
    let op = store.operations_of(&task.id).unwrap().pop().unwrap();
    assert_eq!(op.state, OperationState::Abandoned);
    let apr = store.approvals_of(&task.id).unwrap().pop().unwrap();
    assert_eq!(apr.state, ApprovalState::Invalidated);
    assert!(!marker_exists(&db, op.id.as_str()));
}

#[test]
fn after_approval_granted_before_start() {
    let dir = common::temp_dir();
    let db = crash_at(&dir, "after_approval_granted_before_start");
    let (store, task) = recover_and_check(&db, ResumePhase::Running);
    let apr = store.approvals_of(&task.id).unwrap().pop().unwrap();
    assert_eq!(
        apr.state,
        ApprovalState::Invalidated,
        "grants do not survive"
    );
    let op = store.operations_of(&task.id).unwrap().pop().unwrap();
    assert_eq!(op.state, OperationState::Abandoned);
    assert!(!marker_exists(&db, op.id.as_str()));
}

#[test]
fn after_operation_started_before_effect() {
    let dir = common::temp_dir();
    let db = crash_at(&dir, "after_operation_started_before_effect");
    let (store, task) = recover_and_check(&db, ResumePhase::Running);
    let op = store.operations_of(&task.id).unwrap().pop().unwrap();
    assert_eq!(op.state, OperationState::OutcomeUnknown);
    assert_eq!(
        task.interruption.unwrap().open_operation_ids,
        Some(vec![op.id.clone()])
    );
    assert!(!marker_exists(&db, op.id.as_str()));
}

#[test]
fn after_effect_before_result() {
    let dir = common::temp_dir();
    let db = crash_at(&dir, "after_effect_before_result");
    let (store, task) = recover_and_check(&db, ResumePhase::Running);
    let op = store.operations_of(&task.id).unwrap().pop().unwrap();
    assert_eq!(op.state, OperationState::OutcomeUnknown);
    assert!(marker_exists(&db, op.id.as_str()));
    assert!(
        !events(&store)
            .iter()
            .any(|e| e.event_type.as_str() == "operation.succeeded"),
        "recovery never writes results"
    );
}

#[test]
fn during_check_running() {
    let dir = common::temp_dir();
    let db = crash_at(&dir, "during_check_running");
    let (store, task) = recover_and_check(&db, ResumePhase::Verifying);
    let check = store.checks_of(&task.id).unwrap().pop().unwrap();
    assert_eq!(check.state, agentdock_core::CheckState::OutcomeUnknown);
    let op = store.operations_of(&task.id).unwrap().pop().unwrap();
    assert_eq!(op.state, OperationState::Succeeded);
    assert!(marker_exists(&db, op.id.as_str()));
}
