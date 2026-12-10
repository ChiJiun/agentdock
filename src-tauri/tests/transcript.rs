//! P8-6a: `task_sessions` (and, in PR 1c, `transcript_page`).

use std::path::PathBuf;

use agentdock_core::{AdapterId, SessionId, SessionOutcome, SessionRole, SessionState};
use agentdock_desktop::commands::transcript::{session_views, task_sessions_of, TranscriptError};
use agentdock_store::{OpenOptions, Store, TaskSessionRow};
use serde_json::Value;

struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!(
            "agent dock 測試-transcript-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Temp(dir)
    }

    fn opts(&self) -> OpenOptions {
        OpenOptions {
            path: self.0.join("events.db"),
            authority: agentdock_core::AuthorityId::local(),
        }
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/ipc/transcript_page.json")).unwrap()
}

fn sample_rows(states: &[(SessionRole, SessionState, Option<usize>)]) -> Vec<TaskSessionRow> {
    let ids: Vec<SessionId> = (1..=states.len())
        .map(|n| SessionId::parse(&format!("ses_01JDQ0060000000000000000{n:02}")).unwrap())
        .collect();
    states
        .iter()
        .enumerate()
        .map(|(i, (role, state, supersedes))| TaskSessionRow {
            session_id: ids[i].clone(),
            role: *role,
            state: *state,
            adapter_id: AdapterId::parse("claude-code").unwrap(),
            launch_seq: 10 * (i as u64 + 1),
            supersedes_session_id: supersedes.map(|s| ids[s].clone()),
            outcome: state.is_terminal().then_some(SessionOutcome::Superseded),
        })
        .collect()
}

fn strings(v: &Value) -> Vec<&str> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap())
        .collect()
}

#[test]
fn task_sessions_match_fixture() {
    let fixture = fixture();
    let repaired = sample_rows(&[
        (SessionRole::Primary, SessionState::Closed, None),
        (SessionRole::Repair, SessionState::Idle, Some(0)),
        (SessionRole::Review, SessionState::Active, None),
    ]);
    let single = sample_rows(&[(SessionRole::Primary, SessionState::Idle, None)]);
    assert_eq!(
        serde_json::to_value(session_views(repaired)).unwrap(),
        fixture["sessions"]
    );
    assert_eq!(
        serde_json::to_value(session_views(single)).unwrap(),
        fixture["single"]
    );
}

#[test]
fn transcript_error_codes_match_fixture() {
    // Exhaustive match: a new variant does not compile until it is listed here.
    let code = |e: TranscriptError| match e {
        TranscriptError::Starting
        | TranscriptError::StartupFailed
        | TranscriptError::Internal
        | TranscriptError::UnknownTask
        | TranscriptError::StoreError => e.code(),
    };
    let codes: Vec<&str> = TranscriptError::ALL.into_iter().map(code).collect();
    assert_eq!(codes, strings(&fixture()["error_codes"]));
}

#[test]
fn single_primary_session_is_live() {
    let views = session_views(sample_rows(&[(
        SessionRole::Primary,
        SessionState::Idle,
        None,
    )]));
    assert_eq!(views.len(), 1);
    assert!(views[0].live);
    let reviewer_only = session_views(sample_rows(&[(
        SessionRole::Review,
        SessionState::Idle,
        None,
    )]));
    assert!(!reviewer_only[0].live);
    // The repair that replaced it failed: the replaced primary does not come back to life.
    let failed_repair = session_views(sample_rows(&[
        (SessionRole::Primary, SessionState::Disconnected, None),
        (SessionRole::Repair, SessionState::Failed, Some(0)),
    ]));
    assert!(failed_repair.iter().all(|v| !v.live));
}

fn replay(temp: &Temp, name: &str) -> Store {
    let store = Store::open(temp.opts()).unwrap();
    let path = format!(
        "{}/../docs/contracts/fixtures/{name}.jsonl",
        env!("CARGO_MANIFEST_DIR")
    );
    for line in std::fs::read_to_string(path).unwrap().lines() {
        if !line.trim().is_empty() {
            store
                .replay_fixture_event(serde_json::from_str(line).unwrap())
                .unwrap();
        }
    }
    store
}

#[test]
fn task_sessions_after_repair_relaunch() {
    let temp = Temp::new("repair");
    let store = replay(&temp, "06-crash-unknown-push");
    let views = task_sessions_of(&store, "tsk_01JDQ006000000000000000001").unwrap();
    let live: Vec<(SessionRole, bool)> = views.iter().map(|v| (v.role, v.live)).collect();
    assert_eq!(
        live,
        [(SessionRole::Primary, false), (SessionRole::Repair, true)]
    );
    // Read from the `sessions` projection, in launch order.
    assert_eq!(views[0].state, SessionState::Closed);
    assert_eq!(views[0].outcome, Some(SessionOutcome::Abandoned));
    assert_eq!(views[0].supersedes_session_id, None);
    assert_eq!(
        views[1].supersedes_session_id.as_ref(),
        Some(&views[0].session_id)
    );
    for bad in ["tsk_01JDQ006000000000000000009", "not-a-task"] {
        assert_eq!(
            task_sessions_of(&store, bad).unwrap_err().code,
            "unknown_task"
        );
    }
}
