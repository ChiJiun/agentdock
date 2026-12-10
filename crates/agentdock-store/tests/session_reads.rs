//! P8-6a: per-session event reads and the task's session list.

mod common;

use agentdock_core::{SessionId, SessionOutcome, SessionRole, SessionState, TaskId};
use agentdock_store::Store;

fn replay(name: &str) -> (tempfile::TempDir, Store) {
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    for env in common::load_jsonl(&common::fixtures_dir().join(format!("{name}.jsonl"))) {
        store.replay_fixture_event(env).unwrap();
    }
    (dir, store)
}

fn id(s: &str) -> SessionId {
    SessionId::parse(s).unwrap()
}

#[test]
fn task_sessions_after_repair_relaunch() {
    let (_dir, store) = replay("06-crash-unknown-push");
    let task = TaskId::parse("tsk_01JDQ006000000000000000001").unwrap();
    let rows = store.task_sessions(&task).unwrap();
    let primary = id("ses_01JDQ006000000000000000001");
    let repair = id("ses_01JDQ006000000000000000002");
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (rows[0].session_id.clone(), rows[0].role, rows[0].state),
        (primary.clone(), SessionRole::Primary, SessionState::Closed)
    );
    assert_eq!(rows[0].outcome, Some(SessionOutcome::Abandoned));
    assert_eq!(rows[0].supersedes_session_id, None);
    assert_eq!(rows[1].session_id, repair);
    assert_eq!(rows[1].role, SessionRole::Repair);
    assert_eq!(rows[1].supersedes_session_id, Some(primary));
    assert!(rows[0].launch_seq < rows[1].launch_seq);
    let unknown = TaskId::generate();
    assert!(store.task_sessions(&unknown).unwrap().is_empty());
}
