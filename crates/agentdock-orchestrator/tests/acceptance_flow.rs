//! P6-3: the acceptance checklist of a task. Only the user defines it and flips its items; every
//! item starts `failing`; `unverified()` lists every item that is not `passed`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::path::PathBuf;
use std::sync::Arc;

use agentdock_core::payload::check::{CheckFinishState, CheckFinishedPayload, CheckStartedPayload};
use agentdock_core::payload::task::{
    AcceptanceChange, AcceptanceEvidence, TaskAcceptanceRecordedPayload,
};
use agentdock_core::redact::Redactor;
use agentdock_core::{
    ActorKind, CheckId, CheckOrigin, EventBody, EventEnvelope, TaskState, TaskTrigger, Timestamp,
};
use agentdock_orchestrator::acceptance::{
    AcceptanceChecklist, AcceptanceError, AcceptanceService, AcceptanceStatus, ChecklistInput,
    Verification,
};
use agentdock_store::{OpenOptions, Store};
use common::Env;

fn service(env: &Env) -> AcceptanceService {
    AcceptanceService::new(
        Arc::clone(&env.store),
        Arc::new(Redactor::new(&[], &[])),
        checks_path(env),
    )
}

fn checks_path(env: &Env) -> PathBuf {
    env.dir.path().join("app data").join("checks.json")
}

/// `<app data>/checks.json` with one check named `name` for the env's project (P6-1a format).
fn write_checks(env: &Env, name: &str) {
    let program = std::env::current_exe().unwrap();
    let file = serde_json::json!({
        "version": 1,
        "projects": { env.project.as_str(): [{ "name": name, "program": program, "args": [] }] }
    });
    std::fs::write(checks_path(env), file.to_string()).unwrap();
}

fn acceptance_events(env: &Env) -> Vec<EventEnvelope> {
    env.events()
        .into_iter()
        .filter(|e| e.event_type.as_str() == "task.acceptance_recorded")
        .collect()
}

fn payload(ev: &EventEnvelope) -> TaskAcceptanceRecordedPayload {
    serde_json::from_value(ev.payload.clone()).unwrap()
}

fn statuses(c: &AcceptanceChecklist) -> Vec<AcceptanceStatus> {
    c.items.iter().map(|i| i.status).collect()
}

fn stored(env: &Env) -> AcceptanceChecklist {
    env.store
        .task(&env.task)
        .unwrap()
        .unwrap()
        .acceptance
        .unwrap()
}

/// `item_changed` of `item_id` to `status` (with `evidence`), built from the stored checklist.
fn item_changed(
    env: &Env,
    item_id: &str,
    status: AcceptanceStatus,
    evidence: Option<AcceptanceEvidence>,
) -> EventBody {
    let mut checklist = stored(env);
    let item = checklist
        .items
        .iter_mut()
        .find(|i| i.item_id == item_id)
        .unwrap();
    item.status = status;
    item.evidence = evidence;
    EventBody::TaskAcceptanceRecorded(TaskAcceptanceRecordedPayload {
        change: AcceptanceChange::ItemChanged,
        checklist,
        item_id: Some(item_id.into()),
    })
}

fn three_lines(svc: &AcceptanceService, env: &Env) -> AcceptanceChecklist {
    svc.define(
        &env.task,
        ChecklistInput::Lines("Tests pass\nDocs updated\nNo new warnings".into()),
    )
    .unwrap()
}

#[test]
fn lines_define_failing_items() {
    let env = Env::new("acceptance-lines");
    let svc = service(&env);
    let token = format!("ghp_{}", "0".repeat(36));
    let text = format!("  Tests pass \r\n\n Docs mention {token}\r\nNo new warnings\n   \n");
    let checklist = svc.define(&env.task, ChecklistInput::Lines(text)).unwrap();
    let ids: Vec<_> = checklist.items.iter().map(|i| i.item_id.as_str()).collect();
    assert_eq!(ids, ["ac_1", "ac_2", "ac_3"]);
    assert_eq!(statuses(&checklist), [AcceptanceStatus::Failing; 3]);
    assert!(checklist
        .items
        .iter()
        .all(|i| i.verification == Verification::Manual && i.evidence.is_none()));
    assert_eq!(checklist.items[0].description, "Tests pass");
    // Descriptions are redacted before they are written (P2-7).
    assert!(!checklist.items[1].description.contains(&token));
    assert!(checklist.items[1]
        .description
        .contains("[REDACTED:github_token]"));

    let evs = acceptance_events(&env);
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0].actor.kind, ActorKind::User);
    assert!(evs[0]
        .redaction
        .applied_rules
        .contains(&"github_token".to_string()));
    let p = payload(&evs[0]);
    assert_eq!(p.change, AcceptanceChange::Defined);
    assert_eq!(p.item_id, None);
    assert_eq!(p.checklist, checklist);
    assert_eq!(stored(&env), checklist);

    // More than 64 non-empty lines, or a line over 2000 characters, is refused.
    let many = (0..65).map(|i| format!("item {i}\n")).collect::<String>();
    let long = "x".repeat(2001);
    for bad in [many, long, " \n\n".to_string()] {
        let err = svc
            .define(&env.task, ChecklistInput::Lines(bad))
            .unwrap_err();
        assert!(matches!(err, AcceptanceError::Invalid(_)), "{err:?}");
    }
    assert_eq!(acceptance_events(&env).len(), 1);
    common::assert_replays(&env.store);
}

#[test]
fn json_with_passed_item_rejected() {
    let env = Env::new("acceptance-json");
    let svc = service(&env);
    let item = |id: &str, status: &str| {
        serde_json::json!({
            "item_id": id, "description": "d", "verification": {"kind": "manual"}, "status": status
        })
    };
    let passed = serde_json::json!({
        "item_id": "ac_x", "description": "d", "verification": {"kind": "manual"},
        "status": "passed", "evidence": {"user_confirmed_at": "2026-12-04T00:00:00.000Z"}
    });
    let bad = [
        serde_json::json!({"version": 1, "items": [item("ac_a", "failing"), passed]}),
        serde_json::json!({"version": 1, "items": [item("ac_a", "claimed")]}),
        serde_json::json!({"version": 1, "items": [item("ac_a", "failing"), item("ac_a", "failing")]}),
        serde_json::json!({"version": 2, "items": [item("ac_a", "failing")]}),
        serde_json::json!({"version": 1, "items": []}),
        serde_json::json!({"version": 1, "items": [item("AC-1", "failing")]}),
    ];
    for json in bad {
        let err = svc
            .define(&env.task, ChecklistInput::Json(json.to_string()))
            .unwrap_err();
        assert!(
            matches!(err, AcceptanceError::Invalid(_)),
            "{json}: {err:?}"
        );
    }
    let err = svc
        .define(&env.task, ChecklistInput::Json("not json".into()))
        .unwrap_err();
    assert!(matches!(err, AcceptanceError::Invalid(_)));
    assert!(acceptance_events(&env).is_empty(), "nothing written");

    let ok = serde_json::json!({"version": 1, "items": [item("ac_build", "failing")]});
    let checklist = svc
        .define(&env.task, ChecklistInput::Json(ok.to_string()))
        .unwrap();
    assert_eq!(checklist.items[0].item_id, "ac_build");
    assert_eq!(acceptance_events(&env).len(), 1);
}

#[test]
fn unknown_check_name_rejected() {
    let env = Env::new("acceptance-check");
    let svc = service(&env);
    let with_check = |name: &str| {
        serde_json::json!({"version": 1, "items": [{
            "item_id": "ac_tests", "description": "tests pass",
            "verification": {"kind": "check", "check_name": name}, "status": "failing"
        }]})
        .to_string()
    };
    // No checks.json at all: no check is configured.
    let err = svc
        .define(&env.task, ChecklistInput::Json(with_check("cargo test")))
        .unwrap_err();
    assert!(
        matches!(err, AcceptanceError::UnknownCheck(ref n) if n == "cargo test"),
        "{err:?}"
    );

    write_checks(&env, "cargo build");
    let err = svc
        .define(&env.task, ChecklistInput::Json(with_check("cargo test")))
        .unwrap_err();
    assert!(
        matches!(err, AcceptanceError::UnknownCheck(ref n) if n == "cargo test"),
        "{err:?}"
    );
    // check_name is bounded in the backend (schema maxLength 256), not only by the validator.
    for name in [String::new(), "c".repeat(257)] {
        let err = svc
            .define(&env.task, ChecklistInput::Json(with_check(&name)))
            .unwrap_err();
        assert!(matches!(err, AcceptanceError::Invalid(_)), "{err:?}");
    }
    assert!(acceptance_events(&env).is_empty());

    let checklist = svc
        .define(&env.task, ChecklistInput::Json(with_check("cargo build")))
        .unwrap();
    assert_eq!(
        checklist.items[0].verification,
        Verification::Check {
            check_name: "cargo build".into()
        }
    );
}

/// `preparing` → `running` → `verifying`, one passed local check, → `review` (T04, T13, T23).
fn into_review(env: &Env) {
    env.set_running();
    env.task_transition(
        TaskState::Running,
        TaskState::Verifying,
        TaskTrigger::ImplementationDone,
        ActorKind::Orchestrator,
    );
    let check_id = CheckId::generate();
    env.append(
        None,
        ActorKind::Orchestrator,
        EventBody::CheckStarted(CheckStartedPayload {
            check_id: check_id.clone(),
            name: "cargo test".into(),
            origin: CheckOrigin::Local,
            command: None,
            cwd: None,
            external_url: None,
        }),
    );
    env.append(
        None,
        ActorKind::Orchestrator,
        EventBody::CheckFinished(CheckFinishedPayload {
            check_id,
            state: CheckFinishState::Passed,
            exit_code: Some(0),
            duration_ms: None,
            artifact: None,
        }),
    );
    env.task_transition(
        TaskState::Verifying,
        TaskState::Review,
        TaskTrigger::ChecksPassed,
        ActorKind::Orchestrator,
    );
}

#[test]
fn define_after_running_rejected() {
    let env = Env::new("acceptance-state");
    let svc = service(&env);
    // Allowed while preparing and running.
    three_lines(&svc, &env);
    env.set_running();
    three_lines(&svc, &env);
    assert_eq!(acceptance_events(&env).len(), 2);

    let env = Env::new("acceptance-review");
    let svc = service(&env);
    into_review(&env);
    assert_eq!(
        env.store.task(&env.task).unwrap().unwrap().state,
        TaskState::Review
    );
    let err = svc
        .define(&env.task, ChecklistInput::Lines("late".into()))
        .unwrap_err();
    assert!(matches!(err, AcceptanceError::WrongState), "{err:?}");
    assert!(acceptance_events(&env).is_empty());

    let unknown = agentdock_core::TaskId::generate();
    let err = svc
        .define(&unknown, ChecklistInput::Lines("x".into()))
        .unwrap_err();
    assert!(matches!(err, AcceptanceError::NotFound));
}

#[test]
fn confirm_sets_evidence_and_user() {
    let env = Env::new("acceptance-confirm");
    let svc = service(&env);
    let before = three_lines(&svc, &env);
    svc.confirm_item(&env.task, "ac_2", AcceptanceStatus::Failing)
        .unwrap();
    let after = stored(&env);
    assert_eq!(after.items[0], before.items[0]);
    assert_eq!(after.items[2], before.items[2]);
    assert_eq!(after.items[1].status, AcceptanceStatus::Passed);
    assert!(matches!(
        after.items[1].evidence,
        Some(AcceptanceEvidence::UserConfirmed { .. })
    ));
    assert_eq!(after.items[1].description, before.items[1].description);

    let evs = acceptance_events(&env);
    let last = evs.last().unwrap();
    assert_eq!(last.actor.kind, ActorKind::User);
    let p = payload(last);
    assert_eq!(p.change, AcceptanceChange::ItemChanged);
    assert_eq!(p.item_id.as_deref(), Some("ac_2"));
    assert_eq!(p.checklist, after);

    let err = svc
        .confirm_item(&env.task, "ac_9", AcceptanceStatus::Failing)
        .unwrap_err();
    assert!(matches!(err, AcceptanceError::NoSuchItem));
    common::assert_replays(&env.store);
}

#[test]
fn stale_confirm_rejected() {
    let env = Env::new("acceptance-stale");
    let svc = service(&env);
    three_lines(&svc, &env);
    svc.confirm_item(&env.task, "ac_1", AcceptanceStatus::Failing)
        .unwrap();
    let n = acceptance_events(&env).len();
    let err = svc
        .confirm_item(&env.task, "ac_1", AcceptanceStatus::Failing)
        .unwrap_err();
    assert!(matches!(err, AcceptanceError::Stale), "{err:?}");
    // Confirming what is already passed writes nothing (item_changed must change the status).
    let err = svc
        .confirm_item(&env.task, "ac_1", AcceptanceStatus::Passed)
        .unwrap_err();
    assert!(matches!(err, AcceptanceError::Invalid(_)), "{err:?}");
    assert_eq!(acceptance_events(&env).len(), n);

    // Reset: passed → failing without evidence; resetting a failing item writes nothing.
    svc.reset_item(&env.task, "ac_1").unwrap();
    let item = &stored(&env).items[0];
    assert_eq!(item.status, AcceptanceStatus::Failing);
    assert_eq!(item.evidence, None);
    assert_eq!(acceptance_events(&env).len(), n + 1);
    svc.reset_item(&env.task, "ac_1").unwrap();
    assert_eq!(acceptance_events(&env).len(), n + 1);
    common::assert_replays(&env.store);
}

/// The UI showed `failing`, but the adapter claimed the item meanwhile: the user's confirm was
/// about a different status, so it is refused and nothing is written.
#[test]
fn confirm_after_claim_is_stale() {
    let env = Env::new("acceptance-claim-stale");
    let svc = service(&env);
    three_lines(&svc, &env);
    let claim = item_changed(&env, "ac_1", AcceptanceStatus::Claimed, None);
    common::append_to(
        &env.store,
        &env.project,
        &env.task,
        None,
        ActorKind::Adapter,
        vec![claim],
    )
    .unwrap();
    let n = acceptance_events(&env).len();
    let err = svc
        .confirm_item(&env.task, "ac_1", AcceptanceStatus::Failing)
        .unwrap_err();
    assert!(matches!(err, AcceptanceError::Stale), "{err:?}");
    assert_eq!(acceptance_events(&env).len(), n);
    assert_eq!(stored(&env).items[0].status, AcceptanceStatus::Claimed);
}

#[test]
fn adapter_cannot_mark_passed() {
    let env = Env::new("acceptance-adapter");
    let svc = service(&env);
    three_lines(&svc, &env);
    let evidence = Some(AcceptanceEvidence::UserConfirmed {
        user_confirmed_at: Timestamp::now(),
    });
    for actor in [ActorKind::Adapter, ActorKind::Policy] {
        let body = item_changed(&env, "ac_1", AcceptanceStatus::Passed, evidence.clone());
        let res = common::append_to(&env.store, &env.project, &env.task, None, actor, vec![body]);
        assert!(res.is_err(), "{actor:?} marked an item passed");
    }
    // Nor can the adapter define a checklist.
    let defined = EventBody::TaskAcceptanceRecorded(TaskAcceptanceRecordedPayload {
        change: AcceptanceChange::Defined,
        checklist: stored(&env),
        item_id: None,
    });
    let res = common::append_to(
        &env.store,
        &env.project,
        &env.task,
        None,
        ActorKind::Adapter,
        vec![defined],
    );
    assert!(res.is_err());
    assert_eq!(statuses(&stored(&env)), [AcceptanceStatus::Failing; 3]);
    assert_eq!(svc.unverified(&env.task).unwrap(), ["ac_1", "ac_2", "ac_3"]);
}

#[test]
fn unverified_lists_non_passed() {
    let env = Env::new("acceptance-unverified");
    let svc = service(&env);
    assert!(
        svc.unverified(&env.task).unwrap().is_empty(),
        "no checklist"
    );
    three_lines(&svc, &env);
    svc.confirm_item(&env.task, "ac_2", AcceptanceStatus::Failing)
        .unwrap();
    // The contract lets the adapter claim (V1 channel); a claim is still not verified.
    let claim = item_changed(&env, "ac_3", AcceptanceStatus::Claimed, None);
    common::append_to(
        &env.store,
        &env.project,
        &env.task,
        None,
        ActorKind::Adapter,
        vec![claim],
    )
    .unwrap();
    assert_eq!(svc.unverified(&env.task).unwrap(), ["ac_1", "ac_3"]);
    // A claimed item can be confirmed when the UI showed it as claimed.
    svc.confirm_item(&env.task, "ac_3", AcceptanceStatus::Claimed)
        .unwrap();
    assert_eq!(svc.unverified(&env.task).unwrap(), ["ac_1"]);
    let err = svc
        .unverified(&agentdock_core::TaskId::generate())
        .unwrap_err();
    assert!(matches!(err, AcceptanceError::NotFound));
}

#[test]
fn unverified_in_sees_uncommitted_change() {
    let env = Env::new("acceptance-in-tx");
    let svc = service(&env);
    three_lines(&svc, &env);
    let body = item_changed(
        &env,
        "ac_1",
        AcceptanceStatus::Passed,
        Some(AcceptanceEvidence::UserConfirmed {
            user_confirmed_at: Timestamp::now(),
        }),
    );
    let seen = env
        .store
        .transact(|tx| {
            let before = AcceptanceService::unverified_in(tx, &env.task).unwrap();
            assert_eq!(before, ["ac_1", "ac_2", "ac_3"]);
            let now = Timestamp::now();
            let ev = EventEnvelope::new_live(
                env.store.authority().clone(),
                Some(env.project.clone()),
                Some(env.task.clone()),
                None,
                agentdock_core::Actor {
                    kind: ActorKind::User,
                    id: None,
                },
                &body,
                agentdock_core::Redaction {
                    policy_version: 1,
                    applied_rules: vec![],
                },
                now,
                now,
            );
            tx.append(agentdock_store::NewEvent { envelope: ev })?;
            Ok(AcceptanceService::unverified_in(tx, &env.task).unwrap())
        })
        .unwrap();
    assert_eq!(seen, ["ac_2", "ac_3"]);
    assert_eq!(svc.unverified(&env.task).unwrap(), ["ac_2", "ac_3"]);
}

#[test]
fn replay_restores_checklist() {
    let env = Env::new("acceptance-replay");
    let svc = service(&env);
    three_lines(&svc, &env);
    svc.confirm_item(&env.task, "ac_3", AcceptanceStatus::Failing)
        .unwrap();
    let last = payload(acceptance_events(&env).last().unwrap()).checklist;
    // Rebuilding the projections from the events gives the same checklist.
    env.store.rebuild_projections().unwrap();
    assert_eq!(stored(&env), last);
    common::assert_replays(&env.store);

    let path = env.dir.path().join("app data").join("事件 store.db");
    let Env {
        store, task, dir, ..
    } = env;
    drop(svc);
    drop(
        Arc::try_unwrap(store)
            .ok()
            .expect("only owner of the store"),
    );
    let reopened = Store::open(OpenOptions {
        path,
        authority: agentdock_core::AuthorityId::local(),
    })
    .unwrap();
    assert_eq!(
        reopened.task(&task).unwrap().unwrap().acceptance,
        Some(last)
    );
    drop(reopened);
    drop(dir);
}
