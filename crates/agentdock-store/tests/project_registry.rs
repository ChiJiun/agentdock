//! P2-9a: the `projects` projection is filled only by `project.*` events, and the policy tier
//! changes only through user events (the store refuses every other actor on its own).

mod common;

use agentdock_core::payload::project::PolicyTier;
use agentdock_core::{
    ActorKind, EnvelopeError, EventEnvelope, EventId, ProjectId, TaskId, Timestamp,
};
use agentdock_store::{Error, NewEvent, Store};
use serde_json::{json, Value};

const PRJ_A: &str = "prj_01JDQ900000000000000000001";
const PRJ_B: &str = "prj_01JDQ900000000000000000002";

fn prj(s: &str) -> ProjectId {
    ProjectId::parse(s).unwrap()
}

fn kind_name(kind: ActorKind) -> String {
    serde_json::to_value(kind)
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

/// A `seq: 0` envelope for [`Store::transact`]; `task` routes it to a task when given.
fn event(
    ty: &str,
    actor: ActorKind,
    project: &str,
    task: Option<&str>,
    payload: Value,
) -> EventEnvelope {
    let at = Timestamp::now().to_rfc3339_millis();
    let recovery = actor == ActorKind::Recovery;
    let mut v = json!({
        "schema_version": 1, "id": EventId::generate().as_str(), "authority_id": "local", "seq": 0,
        "occurred_at": at, "recorded_at": at, "project_id": project, "type": ty,
        "actor": {"kind": kind_name(actor)}, "provenance": if recovery { "recovery" } else { "live" },
        "redaction": {"policy_version": 1, "applied_rules": []}, "payload": payload,
    });
    if let Some(t) = task {
        v["task_id"] = json!(t);
    }
    serde_json::from_value(v).unwrap()
}

fn append(store: &Store, env: EventEnvelope) -> agentdock_store::Result<EventEnvelope> {
    store.transact(|tx| tx.append(NewEvent { envelope: env }))
}

fn rejected(r: agentdock_store::Result<EventEnvelope>) -> String {
    match r {
        Err(Error::Rejected(m)) => m,
        other => panic!("expected Rejected, got {other:?}"),
    }
}

fn basis(tier: u8) -> Value {
    json!({"suggested_tier": tier, "detector_tier": tier, "rules_version": "2026-12-08",
           "evidence": [], "evidence_truncated": false, "listing_truncated": false,
           "declaration": {"status": "absent"}})
}

fn registered(path: &str, tier: Option<u8>) -> Value {
    let mut p = json!({"name": "repo", "local_path": path, "environment_id": "local"});
    if let Some(t) = tier {
        p["policy_tier"] = json!(t);
        p["tier_basis"] = basis(t);
    }
    p
}

fn register(store: &Store, project: &str, path: &str, tier: Option<u8>) -> EventEnvelope {
    append(
        store,
        event(
            "project.registered",
            ActorKind::User,
            project,
            None,
            registered(path, tier),
        ),
    )
    .unwrap()
}

fn remove(store: &Store, project: &str) -> agentdock_store::Result<EventEnvelope> {
    append(
        store,
        event("project.removed", ActorKind::User, project, None, json!({})),
    )
}

fn tier_change(project: &str, actor: ActorKind, from: u8, to: u8) -> EventEnvelope {
    event(
        "project.policy_tier_changed",
        actor,
        project,
        None,
        json!({"from": from, "to": to, "basis": basis(to)}),
    )
}

fn create_task(store: &Store, project: &str) -> agentdock_store::Result<TaskId> {
    let task = TaskId::generate();
    let payload = json!({"objective": "x", "state": "queued",
                         "auto_resume_policy": {"on_quota_reset": false, "on_rate_limit": false}});
    append(
        store,
        event(
            "task.created",
            ActorKind::User,
            project,
            Some(task.as_str()),
            payload,
        ),
    )?;
    Ok(task)
}

fn head(store: &Store) -> usize {
    store
        .events_after(&agentdock_core::AuthorityId::local(), 0, usize::MAX)
        .unwrap()
        .len()
}

/// Every column of `projects`, ordered by `project_id`, through a raw connection.
fn dump_projects(db: &std::path::Path) -> Vec<Vec<String>> {
    let conn = rusqlite::Connection::open(db).unwrap();
    let mut stmt = conn
        .prepare("SELECT * FROM projects ORDER BY project_id")
        .unwrap();
    let n = stmt.column_count();
    stmt.query_map([], |r| {
        (0..n)
            .map(|i| Ok(format!("{:?}", r.get::<_, rusqlite::types::Value>(i)?)))
            .collect::<rusqlite::Result<Vec<_>>>()
    })
    .unwrap()
    .collect::<rusqlite::Result<Vec<_>>>()
    .unwrap()
}

#[test]
fn register_inserts_live_row() {
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    let ev = register(&store, PRJ_A, "C:\\src\\a", None);
    let rows = store.projects().unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.project_id, prj(PRJ_A));
    assert_eq!(row.local_path, "C:\\src\\a");
    assert_eq!(row.environment_id, "local");
    assert_eq!(row.created_at, ev.occurred_at);
    assert_eq!(row.removed_at, None);
    assert_eq!(store.project(&prj(PRJ_A)).unwrap().as_ref(), Some(row));
    assert_eq!(store.project(&prj(PRJ_B)).unwrap(), None);
}

#[test]
fn registered_without_tier_defaults_to_2() {
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    register(&store, PRJ_A, "C:\\src\\a", None);
    register(&store, PRJ_B, "C:\\src\\b", Some(1));
    assert_eq!(
        store.project(&prj(PRJ_A)).unwrap().unwrap().policy_tier,
        PolicyTier::Tier2
    );
    assert_eq!(
        store.project(&prj(PRJ_B)).unwrap().unwrap().policy_tier,
        PolicyTier::Tier1
    );
    let a = create_task(&store, PRJ_A).unwrap();
    let b = create_task(&store, PRJ_B).unwrap();
    assert_eq!(store.policy_tier_for_task(&a).unwrap(), PolicyTier::Tier2);
    assert_eq!(store.policy_tier_for_task(&b).unwrap(), PolicyTier::Tier1);
    assert!(
        store.policy_tier_for_task(&TaskId::generate()).is_err(),
        "no task row"
    );
}

#[test]
fn legacy_project_tier_is_2() {
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    // A row written without the P2-9a columns (as a test helper or an older build would).
    let conn = rusqlite::Connection::open(common::opts(&dir).path).unwrap();
    conn.execute(
        "INSERT INTO projects (project_id, name, local_path, environment_id, created_at) \
         VALUES (?1, 'legacy', 'C:\\legacy', 'local', '2026-11-17T01:00:00.000Z')",
        [PRJ_A],
    )
    .unwrap();
    drop(conn);
    assert_eq!(
        store.project(&prj(PRJ_A)).unwrap().unwrap().policy_tier,
        PolicyTier::Tier2
    );
    let legacy = create_task(&store, PRJ_A).unwrap();
    let orphan = create_task(&store, PRJ_B).unwrap(); // no projects row at all
    assert_eq!(
        store.policy_tier_for_task(&legacy).unwrap(),
        PolicyTier::Tier2
    );
    assert_eq!(
        store.policy_tier_for_task(&orphan).unwrap(),
        PolicyTier::Tier2
    );
}

#[test]
fn remove_marks_removed_at() {
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    register(&store, PRJ_A, "C:\\src\\a", None);
    register(&store, PRJ_B, "C:\\src\\b", None);
    let ev = remove(&store, PRJ_A).unwrap();
    let live: Vec<_> = store
        .projects()
        .unwrap()
        .into_iter()
        .map(|p| p.project_id)
        .collect();
    assert_eq!(live, [prj(PRJ_B)]);
    let removed = store.project(&prj(PRJ_A)).unwrap().unwrap();
    assert_eq!(removed.removed_at, Some(ev.occurred_at));
    // Removed once only, and never a project that was not registered.
    let n = head(&store);
    assert!(rejected(remove(&store, PRJ_A)).contains("project.removed at most once per project"));
    assert!(rejected(remove(&store, "prj_01JDQ900000000000000000009"))
        .contains("project.removed needs an earlier project.registered of the same project_id"));
    assert_eq!(head(&store), n);
}

#[test]
fn live_path_unique() {
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    register(&store, PRJ_A, "C:\\src\\a", None);
    let n = head(&store);
    let second = append(
        &store,
        event(
            "project.registered",
            ActorKind::User,
            PRJ_B,
            None,
            registered("C:\\src\\a", None),
        ),
    );
    assert!(rejected(second).contains(&format!(
        "local_path is already the path of live project {PRJ_A}"
    )));
    assert_eq!(head(&store), n, "nothing committed");
    assert_eq!(store.projects().unwrap().len(), 1);
    // The same project id twice is refused as well.
    let again = append(
        &store,
        event(
            "project.registered",
            ActorKind::User,
            PRJ_A,
            None,
            registered("C:\\src\\other", None),
        ),
    );
    assert!(rejected(again).contains("project.registered at most once per project_id"));
    // After removal the path may be registered again by another project.
    remove(&store, PRJ_A).unwrap();
    register(&store, PRJ_B, "C:\\src\\a", None);
    assert_eq!(store.projects().unwrap()[0].project_id, prj(PRJ_B));
}

#[test]
fn routing_rejects_task_id() {
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    let want = EnvelopeError::ProjectRouting.to_string();
    let with_task = event(
        "project.registered",
        ActorKind::User,
        PRJ_A,
        Some("tsk_01JDQ900000000000000000001"),
        registered("C:\\src\\a", None),
    );
    let mut checked = with_task.clone();
    checked.seq = 1;
    assert_eq!(checked.validate(), Err(EnvelopeError::ProjectRouting));
    assert_eq!(rejected(append(&store, with_task)), want);
    let mut no_project = event("project.removed", ActorKind::User, PRJ_A, None, json!({}));
    no_project.project_id = None;
    assert_eq!(rejected(append(&store, no_project)), want);
    assert_eq!(head(&store), 0);
}

#[test]
fn actor_must_be_user() {
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    register(&store, PRJ_A, "C:\\src\\a", None);
    let others: Vec<ActorKind> = ActorKind::ALL
        .iter()
        .copied()
        .filter(|k| *k != ActorKind::User)
        .collect();
    assert_eq!(others.len(), ActorKind::ALL.len() - 1);
    for kind in others {
        let cases = [
            event(
                "project.registered",
                kind,
                PRJ_B,
                None,
                registered("C:\\src\\b", None),
            ),
            event("project.removed", kind, PRJ_A, None, json!({})),
            tier_change(PRJ_A, kind, 2, 3),
        ];
        for env in cases {
            let ty = env.event_type.as_str().to_owned();
            let n = head(&store);
            let msg = rejected(append(&store, env));
            assert!(
                msg.contains(&format!(
                    "{ty} is written only by the user (actor is {})",
                    kind_name(kind)
                )),
                "{ty} by {kind:?}: {msg}"
            );
            assert_eq!(head(&store), n, "{ty} by {kind:?}: nothing committed");
        }
    }
    let rows = store.projects().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].policy_tier, PolicyTier::Tier2);
    assert_eq!(rows[0].removed_at, None);
}

#[test]
fn tier_change_actor_must_be_user() {
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    register(&store, PRJ_A, "C:\\src\\a", Some(1));
    for kind in ActorKind::ALL
        .iter()
        .copied()
        .filter(|k| *k != ActorKind::User)
    {
        let env = tier_change(PRJ_A, kind, 1, 4);
        // Envelope and payload are valid on their own: only the projector's actor rule refuses it.
        let mut stamped = env.clone();
        stamped.seq = 1;
        assert_eq!(stamped.validate(), Ok(()), "{kind:?}");
        assert!(stamped.body().is_ok(), "{kind:?}");
        let msg = rejected(append(&store, env));
        assert!(msg.starts_with("projector: "), "{kind:?}: {msg}");
        assert_eq!(
            store.project(&prj(PRJ_A)).unwrap().unwrap().policy_tier,
            PolicyTier::Tier1
        );
    }
    append(&store, tier_change(PRJ_A, ActorKind::User, 1, 4)).unwrap();
    assert_eq!(
        store.project(&prj(PRJ_A)).unwrap().unwrap().policy_tier,
        PolicyTier::Tier4
    );
}

#[test]
fn tier_change_from_must_match() {
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    register(&store, PRJ_A, "C:\\src\\a", None);
    let msg = rejected(append(&store, tier_change(PRJ_A, ActorKind::User, 1, 3)));
    assert!(
        msg.contains("from 1 is not the project's current tier 2"),
        "{msg}"
    );
    append(&store, tier_change(PRJ_A, ActorKind::User, 2, 3)).unwrap();
    assert_eq!(
        store.project(&prj(PRJ_A)).unwrap().unwrap().policy_tier,
        PolicyTier::Tier3
    );
    let msg = rejected(append(&store, tier_change(PRJ_A, ActorKind::User, 3, 3)));
    assert!(
        msg.contains("project.policy_tier_changed: from must differ from to"),
        "{msg}"
    );
    // Unknown and removed projects have no tier to change.
    let msg = rejected(append(&store, tier_change(PRJ_B, ActorKind::User, 2, 3)));
    assert!(
        msg.contains("needs a registered project that is not removed"),
        "{msg}"
    );
    remove(&store, PRJ_A).unwrap();
    let msg = rejected(append(&store, tier_change(PRJ_A, ActorKind::User, 3, 4)));
    assert!(
        msg.contains("needs a registered project that is not removed"),
        "{msg}"
    );
}

#[test]
fn task_in_removed_project_is_refused() {
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    register(&store, PRJ_A, "C:\\src\\a", None);
    create_task(&store, PRJ_A).unwrap();
    remove(&store, PRJ_A).unwrap();
    let msg = match create_task(&store, PRJ_A) {
        Err(Error::Rejected(m)) => m,
        other => panic!("expected Rejected, got {other:?}"),
    };
    assert!(
        msg.contains(&format!(
            "task.created for project {PRJ_A}, which was removed"
        )),
        "{msg}"
    );
}

#[test]
fn unknown_payload_field_is_refused_on_write() {
    // Reads tolerate unknown fields (contracts README "Rust mapping"); the write path does not.
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    let mut payload = registered("C:\\src\\a", None);
    payload["added_by_newer_writer"] = json!(true);
    let env = event("project.registered", ActorKind::User, PRJ_A, None, payload);
    assert!(env.body().is_ok(), "the read path accepts it");
    let msg = rejected(append(&store, env));
    assert!(msg.contains("payload is not in canonical form"), "{msg}");
    let msg = rejected(append(
        &store,
        event(
            "project.removed",
            ActorKind::User,
            PRJ_A,
            None,
            json!({"x": 1}),
        ),
    ));
    assert!(msg.contains("payload is not in canonical form"), "{msg}");
    assert_eq!(head(&store), 0);
}

#[test]
fn last_removed_tier_found() {
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    register(&store, PRJ_A, "C:\\src\\a", Some(3));
    assert_eq!(
        store.last_removed_tier("C:\\src\\a").unwrap(),
        None,
        "still live"
    );
    remove(&store, PRJ_A).unwrap();
    assert_eq!(
        store.last_removed_tier("C:\\src\\a").unwrap(),
        Some(PolicyTier::Tier3)
    );
    // The latest removal wins; a NULL tier reads as 2.
    register(&store, PRJ_B, "C:\\src\\a", None);
    remove(&store, PRJ_B).unwrap();
    assert_eq!(
        store.last_removed_tier("C:\\src\\a").unwrap(),
        Some(PolicyTier::Tier2)
    );
    assert_eq!(store.last_removed_tier("C:\\src\\never").unwrap(), None);
}

#[test]
fn rebuild_restores_projects() {
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    register(&store, PRJ_A, "C:\\src\\a", None);
    register(&store, PRJ_B, "C:\\src\\b", Some(1));
    append(&store, tier_change(PRJ_A, ActorKind::User, 2, 3)).unwrap();
    create_task(&store, PRJ_A).unwrap();
    remove(&store, PRJ_B).unwrap();
    let db = common::opts(&dir).path;
    let before = dump_projects(&db);
    assert_eq!(before.len(), 2);
    store.rebuild_projections().unwrap();
    assert_eq!(dump_projects(&db), before);
    let a = store.project(&prj(PRJ_A)).unwrap().unwrap();
    assert_eq!((a.policy_tier, a.removed_at), (PolicyTier::Tier3, None));
    assert!(store
        .project(&prj(PRJ_B))
        .unwrap()
        .unwrap()
        .removed_at
        .is_some());
}

#[test]
fn rebuild_matches_append_for_fixture_15() {
    let fx = common::load_fixtures()
        .into_iter()
        .find(|f| f.name == "15-project-registry")
        .expect("fixture 15");
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    for env in fx.events.clone() {
        store.replay_fixture_event(env).unwrap();
    }
    let db = common::opts(&dir).path;
    let appended = dump_projects(&db);
    let first = prj("prj_01JDQ015000000000000000001");
    let second = prj("prj_01JDQ015000000000000000002");
    let a = store.project(&first).unwrap().unwrap();
    let b = store.project(&second).unwrap().unwrap();
    assert_eq!(
        (a.policy_tier, a.removed_at.is_some()),
        (PolicyTier::Tier3, false)
    );
    assert_eq!(
        (b.policy_tier, b.removed_at.is_some()),
        (PolicyTier::Tier1, true)
    );
    assert_eq!(a.default_branch.as_deref(), Some("main"));
    let task = store.tasks().unwrap().remove(0);
    assert_eq!(
        store.policy_tier_for_task(&task.id).unwrap(),
        PolicyTier::Tier3
    );
    store.rebuild_projections().unwrap();
    assert_eq!(dump_projects(&db), appended);
}
