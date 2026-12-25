//! P8 projection + accept against a real store: replay the happy-path
//! contract fixture up to the CI phase, then prove `NoChecks` refuses and a
//! passed CI check lets the store-validated T39 accept complete the task.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;

use agentdock_core::{AuthorityId, EventEnvelope, Redaction, TaskId, TaskState, Timestamp};
use agentdock_orchestrator::tasks::{
    accept_event, accept_refusal, project_phase, ActionReason, CiStatus, EventAppendContext,
    PhaseInputs, PhaseView,
};
use agentdock_store::{OpenOptions, Store};

const TASK: &str = "tsk_01JDQ001000000000000000001";

fn fixture_events() -> Vec<EventEnvelope> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/contracts/fixtures/01-happy-path-pr.jsonl");
    let text = std::fs::read_to_string(path).unwrap();
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn open_store(tag: &str) -> (Store, PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "agent dock 測試-p8-projection-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(OpenOptions {
        path: dir.join("store.db"),
        authority: AuthorityId::local(),
    })
    .unwrap();
    (store, dir)
}

fn project(store: &Store, task: &TaskId) -> agentdock_orchestrator::tasks::PrCiPhaseView {
    let row = store.task(task).unwrap().unwrap();
    let checks = store.checks_of(task).unwrap();
    project_phase(&PhaseInputs {
        task_state: row.state,
        return_state: None,
        checks: &checks,
        live_status: None,
        publish_blockers: None,
        entered_ci_seq: None,
    })
}

#[test]
fn replayed_ci_task_refuses_no_checks_then_accepts_after_pass() {
    let (store, dir) = open_store("accept");
    let task = TaskId::parse(TASK).unwrap();
    let events = fixture_events();
    // Lines 1..=52 end at pr -> ci, before any CI check is recorded.
    for env in &events[..52] {
        store.replay_fixture_event(env.clone()).unwrap();
    }
    let view = project(&store, &task);
    assert_eq!(
        view.phase,
        PhaseView::Ci {
            status: CiStatus::NoChecks,
            checks: vec![]
        }
    );
    assert_eq!(accept_refusal(&view), Some(ActionReason::NoChecks));

    // Lines 53..=54 record one passed CI check.
    for env in &events[52..54] {
        store.replay_fixture_event(env.clone()).unwrap();
    }
    let view = project(&store, &task);
    assert!(view.actions.accept.available, "{view:?}");
    assert_eq!(accept_refusal(&view), None);

    let row = store.task(&task).unwrap().unwrap();
    let ctx = EventAppendContext {
        authority: store.authority().clone(),
        project_id: row.project_id,
        task_id: task.clone(),
        redaction: Redaction {
            policy_version: 1,
            applied_rules: Vec::new(),
        },
        now: Timestamp::now(),
    };
    store
        .transact(|tx| tx.append(accept_event(&ctx)).map(|_| ()))
        .unwrap();

    let row = store.task(&task).unwrap().unwrap();
    assert_eq!(row.state, TaskState::Completed);
    assert_eq!(project(&store, &task).phase, PhaseView::Completed);

    drop(store);
    let _ = std::fs::remove_dir_all(dir);
}
