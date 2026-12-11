//! P8-6a: `task_sessions` (and, in PR 1c, `transcript_page`).

use std::path::PathBuf;

use agentdock_core::{AdapterId, SessionId, SessionOutcome, SessionRole, SessionState};
use agentdock_desktop::commands::transcript::{session_views, task_sessions_of, TranscriptError};
use agentdock_store::{NewEvent, OpenOptions, Store, TaskSessionRow};
use serde_json::{json, Value};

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
    // Two open candidates (none replaced): only the newest one is live.
    let two_open = session_views(sample_rows(&[
        (SessionRole::Primary, SessionState::Idle, None),
        (SessionRole::Repair, SessionState::Idle, None),
    ]));
    let live: Vec<bool> = two_open.iter().map(|v| v.live).collect();
    assert_eq!(live, [false, true]);
}

fn fixture_lines(name: &str) -> Vec<Value> {
    let path = format!(
        "{}/../docs/contracts/fixtures/{name}.jsonl",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn replay(temp: &Temp, name: &str) -> Store {
    let store = Store::open(temp.opts()).unwrap();
    for line in fixture_lines(name) {
        store
            .replay_fixture_event(serde_json::from_value(line).unwrap())
            .unwrap();
    }
    store
}

/// Appends `event` through the store's normal path (the store assigns `seq`).
fn append(store: &Store, mut event: Value) {
    event["seq"] = json!(0);
    event["id"] = json!(agentdock_core::EventId::generate().as_str());
    store
        .transact(|tx| {
            tx.append(NewEvent {
                envelope: serde_json::from_value(event.clone()).unwrap(),
            })
        })
        .unwrap();
}

/// A `session.created` of a review session in contract fixture `nn` (ids `…{nn}…01`).
fn review_created(nn: &str, session: &str, parent: &str) -> Value {
    json!({
        "schema_version": 1, "id": "", "authority_id": "local", "seq": 0,
        "occurred_at": "2026-11-17T09:00:00.000Z", "recorded_at": "2026-11-17T09:00:00.000Z",
        "project_id": format!("prj_01JDQ{nn}000000000000000001"),
        "task_id": format!("tsk_01JDQ{nn}000000000000000001"),
        "session_id": session, "type": "session.created", "actor": {"kind": "orchestrator"},
        "provenance": "live", "redaction": {"policy_version": 1, "applied_rules": []},
        "payload": {"role": "review", "adapter_id": "codex", "launch_method": "new",
            "parent_session_id": parent},
    })
}

#[test]
fn task_sessions_after_repair_relaunch() {
    let temp = Temp::new("repair");
    let store = replay(&temp, "06-crash-unknown-push");
    let repair = "ses_01JDQ006000000000000000002";
    append(
        &store,
        review_created("006", "ses_01JDQ006000000000000000003", repair),
    );
    let views = task_sessions_of(&store, "tsk_01JDQ006000000000000000001").unwrap();
    let live: Vec<(SessionRole, bool)> = views.iter().map(|v| (v.role, v.live)).collect();
    assert_eq!(
        live,
        [
            (SessionRole::Primary, false),
            (SessionRole::Repair, true),
            (SessionRole::Review, false)
        ]
    );
    // Read from the `sessions` projection, in creation order (`rowid`).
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

#[test]
fn reattach_keeps_session_order() {
    let temp = Temp::new("reattach");
    let store = Store::open(temp.opts()).unwrap();
    let lines = fixture_lines("04-disconnect-resume-reattach");
    let primary = "ses_01JDQ004000000000000000001";
    // Up to seq 14 the primary is disconnected; a review session starts, then the primary
    // reattaches (fixture seq 15-17).
    for line in &lines[..14] {
        store
            .replay_fixture_event(serde_json::from_value(line.clone()).unwrap())
            .unwrap();
    }
    append(
        &store,
        review_created("004", "ses_01JDQ004000000000000000002", primary),
    );
    for line in &lines[14..17] {
        append(&store, line.clone());
    }
    let task = agentdock_core::TaskId::parse("tsk_01JDQ004000000000000000001").unwrap();
    let rows = store.task_sessions(&task).unwrap();
    let launch = |id: &str| {
        rows.iter()
            .find(|r| r.session_id.as_str() == id)
            .unwrap()
            .launch_seq
    };
    assert!(
        launch(primary) > launch("ses_01JDQ004000000000000000002"),
        "precondition: the reattach moved the primary's launch_seq past the review's"
    );
    let order = |store: &Store| -> Vec<(SessionRole, bool)> {
        session_views(store.task_sessions(&task).unwrap())
            .iter()
            .map(|v| (v.role, v.live))
            .collect()
    };
    let expected = [(SessionRole::Primary, true), (SessionRole::Review, false)];
    assert_eq!(order(&store), expected);
    // The order survives a projection rebuild and a restart.
    store.rebuild_projections().unwrap();
    assert_eq!(order(&store), expected, "after rebuild_projections");
    drop(store);
    let reopened = Store::open(temp.opts()).unwrap();
    assert_eq!(order(&reopened), expected, "after reopening the store");
}

#[test]
fn tasks_do_not_see_each_others_sessions() {
    let temp = Temp::new("isolation");
    let store = replay(&temp, "06-crash-unknown-push");
    for line in fixture_lines("04-disconnect-resume-reattach") {
        append(&store, line);
    }
    let ids = |task: &str| -> Vec<String> {
        task_sessions_of(&store, task)
            .unwrap()
            .iter()
            .map(|v| v.session_id.as_str().to_owned())
            .collect()
    };
    assert_eq!(
        ids("tsk_01JDQ006000000000000000001"),
        [
            "ses_01JDQ006000000000000000001",
            "ses_01JDQ006000000000000000002"
        ]
    );
    assert_eq!(
        ids("tsk_01JDQ004000000000000000001"),
        ["ses_01JDQ004000000000000000001"]
    );
    let local = agentdock_core::AuthorityId::local();
    for (session, other_task) in [
        (
            "ses_01JDQ006000000000000000002",
            "tsk_01JDQ004000000000000000001",
        ),
        (
            "ses_01JDQ004000000000000000001",
            "tsk_01JDQ006000000000000000001",
        ),
    ] {
        let id = SessionId::parse(session).unwrap();
        let events = store.session_events_after(&local, &id, 0, 10_000).unwrap();
        assert!(!events.is_empty(), "precondition: {session} has events");
        assert!(events.iter().all(|e| e.session_id.as_ref() == Some(&id)));
        assert!(events
            .iter()
            .all(|e| e.task_id.as_ref().map(|t| t.as_str()) != Some(other_task)));
    }
}
