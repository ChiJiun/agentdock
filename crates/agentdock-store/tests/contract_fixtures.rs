//! P2-5: every contract fixture replays through `ContractProjector` and ends in the expected
//! task and session states.

mod common;

use std::collections::{BTreeMap, BTreeSet};

use agentdock_core::transitions::try_table;
use agentdock_core::{EventBody, EventId, Timestamp};
use agentdock_store::Store;

#[test]
fn all_15_fixtures_replay_and_match_expected_states() {
    let fixtures = common::load_fixtures();
    assert_eq!(fixtures.len(), 15);
    for fx in fixtures {
        let name = &fx.name;
        let dir = common::temp_dir();
        let store = Store::open(common::opts(&dir)).unwrap();
        for env in fx.events.clone() {
            let seq = env.seq;
            store
                .replay_fixture_event(env)
                .unwrap_or_else(|e| panic!("{name} seq {seq}: {e}"));
        }
        // seq and recorded_at are the fixture's, byte for byte.
        let stored = store
            .events_after(&agentdock_core::AuthorityId::local(), 0, usize::MAX)
            .unwrap();
        assert_eq!(stored, fx.events, "{name}");
        let (tasks, sessions) = common::final_states(&store, fx.deleted_task.as_ref());
        assert_eq!(tasks, fx.expected.final_task_states, "{name}");
        assert_eq!(sessions, fx.expected.final_session_states, "{name}");
    }
}

#[test]
fn every_transition_in_table_is_exercised_by_some_fixture() {
    let (mut task_seen, mut session_seen) = (BTreeSet::new(), BTreeSet::new());
    for fx in common::load_fixtures() {
        for env in &fx.events {
            match env.body().unwrap() {
                EventBody::TaskCreated(p) => {
                    task_seen.insert((None, p.state.as_str().to_owned()));
                }
                EventBody::TaskStateChanged(p) => {
                    task_seen.insert((Some(p.from.as_str().to_owned()), p.to.as_str().to_owned()));
                }
                EventBody::SessionCreated(_) => {
                    session_seen.insert((None, "starting".to_owned()));
                }
                EventBody::SessionStateChanged(p) => {
                    session_seen
                        .insert((Some(p.from.as_str().to_owned()), p.to.as_str().to_owned()));
                }
                _ => {}
            }
        }
    }
    let table = try_table().unwrap();
    let pairs = |rules: &[agentdock_core::transitions::TransitionRule]| -> BTreeSet<_> {
        rules
            .iter()
            .map(|r| (r.from.clone(), r.to.clone()))
            .collect()
    };
    let (task_table, session_table) = (pairs(&table.task), pairs(&table.session));
    assert_eq!((task_table.len(), session_table.len()), (47, 25));
    assert_eq!(task_seen, task_table);
    assert_eq!(session_seen, session_table);
}

/// `{"x": ..}` -> wire name.
fn wire<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v)
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

type Rows = Vec<(String, String, bool)>;

/// What the projections must hold after a fixture, derived from its events without the store:
/// per task its branch, interruption, awaiting approval, and its approvals (id, state, consumed),
/// operations (id, state) and checks (id, state) in event order.
#[derive(Default, Debug, PartialEq)]
struct TaskView {
    branch: Option<String>,
    interruption: Option<serde_json::Value>,
    awaiting: Option<(String, String)>,
    approvals: Rows,
    operations: Rows,
    checks: Rows,
}

fn derive(events: &[agentdock_core::EventEnvelope]) -> BTreeMap<String, TaskView> {
    use agentdock_core::payload::operation::ReconcileFinding;
    use agentdock_core::{InterruptionReason, TaskState};
    let mut tasks: BTreeMap<String, TaskView> = BTreeMap::new();
    let set = |rows: &mut Rows, id: &str, state: String| {
        rows.iter_mut().find(|r| r.0 == id).unwrap().1 = state;
    };
    for env in events {
        let Some(tid) = env.task_id.as_ref().map(|t| t.as_str().to_owned()) else {
            continue;
        };
        let t = tasks.entry(tid).or_default();
        match env.body().unwrap() {
            EventBody::TaskCreated(p) => t.branch = p.branch,
            EventBody::TaskStateChanged(p) => {
                if p.from == TaskState::Interrupted {
                    t.interruption = None;
                }
                if p.to == TaskState::Interrupted {
                    t.interruption = Some(serde_json::to_value(&p.interruption).unwrap());
                }
                if p.from == TaskState::AwaitingApproval {
                    t.awaiting = None;
                }
                if p.to == TaskState::AwaitingApproval {
                    t.awaiting = Some((
                        p.approval_id.unwrap().as_str().to_owned(),
                        p.return_state.unwrap().as_str().to_owned(),
                    ));
                }
            }
            EventBody::TaskPolicyUpdated(p) => {
                // Disabling the matching flag disarms a pending auto-resume.
                if let Some(i) = t.interruption.as_mut() {
                    let on = match i["reason"].as_str() {
                        Some(r) if r == wire(&InterruptionReason::QuotaExhausted) => {
                            p.auto_resume_policy.on_quota_reset
                        }
                        Some(r) if r == wire(&InterruptionReason::RateLimited) => {
                            p.auto_resume_policy.on_rate_limit
                        }
                        _ => false,
                    };
                    if !on {
                        i["auto_resume_armed"] = false.into();
                    }
                }
            }
            EventBody::ApprovalRequested(p) => {
                t.approvals
                    .push((p.approval_id.as_str().to_owned(), "pending".into(), false))
            }
            EventBody::ApprovalResolved(p) => {
                set(&mut t.approvals, p.approval_id.as_str(), wire(&p.state))
            }
            EventBody::OperationRecorded(p) => {
                t.operations
                    .push((p.operation_id.as_str().to_owned(), "recorded".into(), false))
            }
            EventBody::OperationStarted(p) => {
                set(&mut t.operations, p.operation_id.as_str(), "started".into());
                let a = t
                    .approvals
                    .iter_mut()
                    .find(|r| r.0 == p.approval_id.as_str());
                a.unwrap().2 = true;
            }
            EventBody::OperationSucceeded(p) => set(
                &mut t.operations,
                p.operation_id.as_str(),
                "succeeded".into(),
            ),
            EventBody::OperationFailed(p) => {
                set(&mut t.operations, p.operation_id.as_str(), "failed".into())
            }
            EventBody::OperationOutcomeUnknown(p) => set(
                &mut t.operations,
                p.operation_id.as_str(),
                "outcome_unknown".into(),
            ),
            EventBody::OperationAbandoned(p) => set(
                &mut t.operations,
                p.operation_id.as_str(),
                "abandoned".into(),
            ),
            EventBody::OperationReconciled(p) => {
                let state = match p.finding {
                    ReconcileFinding::Applied => "reconciled_applied",
                    ReconcileFinding::NotApplied => "reconciled_not_applied",
                    ReconcileFinding::Undeterminable => "reconciled_undeterminable",
                };
                set(&mut t.operations, p.operation_id.as_str(), state.into())
            }
            EventBody::CheckStarted(p) => {
                t.checks
                    .push((p.check_id.as_str().to_owned(), "running".into(), false))
            }
            EventBody::CheckFinished(p) => set(&mut t.checks, p.check_id.as_str(), wire(&p.state)),
            _ => {}
        }
    }
    tasks
}

/// expected.json only lists final states; the other projection columns and the approval /
/// operation / check rows are compared with an independent pass over the same events.
#[test]
fn fixture_projections_match_an_independent_derivation() {
    for fx in common::load_fixtures() {
        let name = &fx.name;
        let dir = common::temp_dir();
        let store = Store::open(common::opts(&dir)).unwrap();
        for env in fx.events.clone() {
            store.replay_fixture_event(env).unwrap();
        }
        let mut got = BTreeMap::new();
        for task in store.tasks().unwrap() {
            let view = TaskView {
                branch: task.branch.clone(),
                interruption: task
                    .interruption
                    .as_ref()
                    .map(|i| serde_json::to_value(i).unwrap()),
                awaiting: task
                    .awaiting
                    .as_ref()
                    .map(|(a, r)| (a.as_str().to_owned(), r.as_str().to_owned())),
                approvals: store
                    .approvals_of(&task.id)
                    .unwrap()
                    .into_iter()
                    .map(|a| (a.id.as_str().to_owned(), wire(&a.state), a.consumed))
                    .collect(),
                operations: store
                    .operations_of(&task.id)
                    .unwrap()
                    .into_iter()
                    .map(|o| (o.id.as_str().to_owned(), wire(&o.state), false))
                    .collect(),
                checks: store
                    .checks_of(&task.id)
                    .unwrap()
                    .into_iter()
                    .map(|c| (c.id.as_str().to_owned(), wire(&c.state), false))
                    .collect(),
            };
            got.insert(task.id.as_str().to_owned(), view);
        }
        assert_eq!(got, derive(&fx.events), "{name}");
    }
}

type Dump = BTreeMap<&'static str, Vec<Vec<String>>>;

/// Every column of every projection table, rows ordered by primary key, read through a raw
/// connection (the store's read API shows only some columns).
fn dump_projections(db: &std::path::Path) -> Dump {
    let conn = rusqlite::Connection::open(db).unwrap();
    let mut out = BTreeMap::new();
    for (table, key) in [
        ("projects", "project_id"),
        ("tasks", "task_id"),
        ("sessions", "session_id"),
        ("turns", "turn_id"),
        ("approvals", "approval_id"),
        ("operations", "operation_id"),
        ("checks", "check_id"),
    ] {
        let mut stmt = conn
            .prepare(&format!("SELECT * FROM {table} ORDER BY {key}"))
            .unwrap();
        let n = stmt.column_count();
        let rows = stmt
            .query_map([], |r| {
                (0..n)
                    .map(|i| Ok(format!("{:?}", r.get::<_, rusqlite::types::Value>(i)?)))
                    .collect::<rusqlite::Result<Vec<_>>>()
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        out.insert(table, rows);
    }
    out
}

/// CONVENTIONS §0 rule 7: projector rules read only events before the one being applied, so a
/// rebuild (every later event already in `events`) gives exactly what appending gave.
#[test]
fn rebuild_matches_append_for_every_fixture() {
    let fixtures = common::load_fixtures();
    assert_eq!(fixtures.len(), 15);
    for fx in fixtures {
        let name = &fx.name;
        let dir = common::temp_dir();
        let store = Store::open(common::opts(&dir)).unwrap();
        for env in fx.events.clone() {
            store.replay_fixture_event(env).unwrap();
        }
        let db = common::opts(&dir).path;
        let appended = dump_projections(&db);
        assert!(!appended["tasks"].is_empty(), "{name}: no task rows");
        store
            .rebuild_projections()
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(dump_projections(&db), appended, "{name}");
    }
}

fn rejected(r: agentdock_store::Result<()>) -> String {
    match r {
        Err(agentdock_store::Error::Rejected(m)) => m,
        other => panic!("expected Rejected, got {other:?}"),
    }
}

#[test]
fn replay_keeps_the_cursor_rules_and_runs_the_projector() {
    let fx = common::load_fixtures().remove(0);
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    let first = fx.events[0].clone();
    let mut second = fx.events[1].clone();
    // A gap is refused.
    assert!(rejected(store.replay_fixture_event(second.clone())).contains("head + 1"));
    store.replay_fixture_event(first.clone()).unwrap();
    // recorded_at may not go backwards.
    let mut early = second.clone();
    early.recorded_at = Timestamp::parse("2000-01-01T00:00:00.000Z").unwrap();
    early.occurred_at = early.recorded_at;
    assert!(rejected(store.replay_fixture_event(early)).contains("recorded_at"));
    // The projector still runs: the same transition twice is refused.
    store.replay_fixture_event(second.clone()).unwrap();
    second.seq += 1;
    second.id = EventId::generate();
    assert!(rejected(store.replay_fixture_event(second)).contains("projector"));
    assert_eq!(store.head_seq(&first.authority_id).unwrap(), 2);
}

/// `(session_id, config_snapshot_json, permission_requests_received)` of every session row; the
/// snapshot parsed, since the backfill keeps the envelope's key order and the projector writes
/// serde's (the column is only ever read back through serde).
fn session_config_columns(path: &std::path::Path) -> Vec<(String, Option<serde_json::Value>, i64)> {
    let conn = rusqlite::Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT session_id, config_snapshot_json, permission_requests_received FROM sessions \
             ORDER BY session_id",
        )
        .unwrap();
    let rows = stmt
        .query_map([], |r| {
            Ok((r.get(0)?, r.get::<_, Option<String>>(1)?, r.get(2)?))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    rows.into_iter()
        .map(|(id, snap, n)| (id, snap.map(|s| serde_json::from_str(&s).unwrap()), n))
        .collect()
}

/// P3-10b: the session config migration's backfill gives the rows of a database written before
/// it the values the projector gives the same events (fixtures with `session.config_reported` and
/// `acp_permission` requests).
#[test]
fn session_config_backfill_matches_the_projector() {
    let (mut snapshots, mut requests) = (0, 0);
    for fx in common::load_fixtures() {
        let name = &fx.name;
        let dir = common::temp_dir();
        let path = common::opts(&dir).path;
        {
            let store = Store::open(common::opts(&dir)).unwrap();
            for env in fx.events.clone() {
                store.replay_fixture_event(env).unwrap();
            }
        }
        let projected = session_config_columns(&path);
        snapshots += projected.iter().filter(|r| r.1.is_some()).count();
        requests += projected.iter().map(|r| r.2).sum::<i64>();
        // The rows a build without the session config columns projected; opening migrates them.
        let older = common::copy_before_migration(&path, "ADD COLUMN config_snapshot_json");
        drop(Store::open(common::opts(&older)).unwrap());
        let backfilled = session_config_columns(&common::opts(&older).path);
        assert_eq!(backfilled, projected, "{name}");
    }
    // The fixtures exercise both columns, so the comparison is not vacuous.
    assert!(snapshots > 0 && requests > 0, "{snapshots} {requests}");
}

/// P3-10b #126 review: only `approval.requested{source: acp_permission}` counts, in the
/// projector and in the backfill. Fixture 01 inline (the file is unchanged): its first
/// `host_policy` approval (requested at seq 39, resolved at 41) also names the task's first
/// session, idle at that point.
#[test]
fn session_config_counts_only_acp_permission_requests() {
    let fx = common::load_fixtures()
        .into_iter()
        .find(|f| f.name.starts_with("01-"))
        .unwrap();
    let session = fx.events[2].session_id.clone().unwrap();
    let mut events = fx.events.clone();
    let host = events
        .iter()
        .find(|e| {
            e.event_type.as_str() == "approval.requested" && e.payload["source"] == "host_policy"
        })
        .unwrap();
    assert_eq!(host.seq, 39);
    let approval = host.payload["approval_id"].clone();
    for e in events.iter_mut().filter(|e| {
        e.event_type.as_str().starts_with("approval.") && e.payload["approval_id"] == approval
    }) {
        e.session_id = Some(session.clone());
    }
    let dir = common::temp_dir();
    let path = common::opts(&dir).path;
    {
        let store = Store::open(common::opts(&dir)).unwrap();
        for env in events {
            let seq = env.seq;
            store
                .replay_fixture_event(env)
                .unwrap_or_else(|e| panic!("seq {seq}: {e}"));
        }
    }
    let projected = session_config_columns(&path);
    let row = projected.iter().find(|r| r.0 == session.as_str()).unwrap();
    // The ACP permission request of seq 12 only.
    assert_eq!(row.2, 1, "{projected:?}");
    let older = common::copy_before_migration(&path, "ADD COLUMN config_snapshot_json");
    drop(Store::open(common::opts(&older)).unwrap());
    assert_eq!(
        session_config_columns(&common::opts(&older).path),
        projected
    );
}

fn fixture_14() -> common::Fixture {
    common::load_fixtures()
        .into_iter()
        .find(|f| f.name.starts_with("14-"))
        .unwrap()
}

type ApprovalKinds = Vec<(String, Option<String>, Option<String>)>;

/// `(approval_id, request_kind, refusal)` of every approval row, read through a raw connection.
fn approval_kinds(db: &std::path::Path) -> ApprovalKinds {
    let conn = rusqlite::Connection::open(db).unwrap();
    let mut stmt = conn
        .prepare("SELECT approval_id, request_kind, refusal FROM approvals ORDER BY approval_id")
        .unwrap();
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    rows
}

/// P2-8b: the projection keeps `request_kind` and `refusal` as the events state them (absent =
/// NULL), on append and on rebuild.
#[test]
fn refusal_is_projected() {
    let fx = fixture_14();
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    for env in fx.events.clone() {
        store.replay_fixture_event(env).unwrap();
    }
    let db = common::opts(&dir).path;
    let some = |s: &str| Some(s.to_owned());
    let apr = |n: u32| format!("apr_01JDQ01400000000000000000{n}");
    let want: ApprovalKinds = vec![
        // The question the user answered.
        (apr(1), some("question"), None),
        // The user's refusal, the rule's refusal, the approved request, the expiry.
        (apr(2), some("permission"), some("denied")),
        (apr(3), None, some("denied")),
        (apr(4), None, None),
        (apr(5), None, some("expired")),
    ];
    assert_eq!(approval_kinds(&db), want);
    store.rebuild_projections().unwrap();
    assert_eq!(approval_kinds(&db), want);
}

/// P2-8b, CONVENTIONS §0 rule 7: the "at most one per session" rule reads only earlier events,
/// so the event being appended (already in `events`) does not count against itself.
#[test]
fn denial_limit_event_not_counted_against_itself() {
    let fx = fixture_14();
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    // Task 1 and its primary session, up to the session's S02 (idle).
    for env in fx.events[..6].iter().cloned() {
        store.replay_fixture_event(env).unwrap();
    }
    let session = &fx.events[2];
    assert_eq!(session.event_type.as_str(), "session.created");
    let template = fx
        .events
        .iter()
        .find(|e| e.event_type.as_str() == "session.denial_limit_reached")
        .unwrap();
    let denial = |seq: u64| {
        let mut e = template.clone();
        e.seq = seq;
        e.id = EventId::generate();
        e.task_id = session.task_id.clone();
        e.session_id = session.session_id.clone();
        e
    };
    store.replay_fixture_event(denial(7)).unwrap();
    let m = rejected(store.replay_fixture_event(denial(8)));
    assert!(
        m.contains("at most one session.denial_limit_reached per session"),
        "{m}"
    );
}

/// P2-8c, CONVENTIONS §0 rule 7: the verdict, checklist and `acceptance_ack` rules read only
/// earlier events. Fixture 14's two P2-8c tasks on their own (renumbered from 1): a reviewer
/// that trips the breaker and then gets `unparseable{denial_limit}`, and a checklist whose last
/// item is confirmed after the T28 that acknowledged it. A rule reading a later event (the
/// final all-passed checklist at the T28, the verdict at the breaker trip) fails the rebuild.
#[test]
fn rebuild_ignores_later_verdict_and_checklist() {
    let fx = fixture_14();
    let first = fx
        .events
        .iter()
        .position(|e| e.event_type.as_str() == "task.acceptance_recorded")
        .unwrap()
        - 1;
    assert_eq!(fx.events[first].event_type.as_str(), "task.created");
    let offset = fx.events[first].seq - 1;
    let events: Vec<_> = fx.events[first..]
        .iter()
        .cloned()
        .map(|mut e| {
            e.seq -= offset;
            if let Some(through) = e.payload.get("through_seq").and_then(|v| v.as_u64()) {
                e.payload["through_seq"] = serde_json::json!(through - offset);
            }
            e
        })
        .collect();
    let at = |ty: &str| {
        events
            .iter()
            .position(|e| e.event_type.as_str() == ty)
            .unwrap_or_else(|| panic!("no {ty}"))
    };
    let t28 = events
        .iter()
        .position(|e| e.payload.get("acceptance_ack").is_some())
        .unwrap();
    let last_item = events
        .iter()
        .rposition(|e| e.event_type.as_str() == "task.acceptance_recorded")
        .unwrap();
    assert!(t28 < last_item, "the last item is confirmed after the T28");
    let denial = at("session.denial_limit_reached");
    let verdict = events
        .iter()
        .rposition(|e| e.event_type.as_str() == "session.review_verdict_recorded")
        .unwrap();
    assert!(denial < verdict && events[verdict].session_id == events[denial].session_id);
    assert_eq!(events[verdict].payload["error"], "denial_limit");

    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    for env in events {
        let seq = env.seq;
        store
            .replay_fixture_event(env)
            .unwrap_or_else(|e| panic!("seq {seq}: {e}"));
    }
    let db = common::opts(&dir).path;
    let appended = dump_projections(&db);
    store.rebuild_projections().unwrap();
    assert_eq!(dump_projections(&db), appended);
}
