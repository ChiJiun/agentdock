//! P9-2a: `task_metrics` over every contract fixture.

mod common;

use std::collections::BTreeMap;

use agentdock_core::metrics::{decode_events, run_metrics, task_metrics, to_csv, to_markdown};
use agentdock_core::{EventEnvelope, TaskId, TaskState};

/// Fixture file name → its live events by task, in `seq` order.
fn by_task() -> BTreeMap<String, BTreeMap<String, Vec<EventEnvelope>>> {
    let mut out: BTreeMap<String, BTreeMap<String, Vec<EventEnvelope>>> = BTreeMap::new();
    for (file, _, line) in common::all_fixture_lines() {
        let env: EventEnvelope = serde_json::from_str(&line).unwrap();
        let name = file.rsplit(['/', '\\']).next().unwrap().to_owned();
        let predelete = file.contains("predelete");
        if let (Some(task), None, false) = (&env.task_id, &env.tombstone, predelete) {
            let task = task.as_str().to_owned();
            out.entry(name)
                .or_default()
                .entry(task)
                .or_default()
                .push(env);
        }
    }
    out
}

#[test]
fn every_fixture_task_has_metrics_without_integrity_errors() {
    let mut all = Vec::new();
    for (file, tasks) in by_task() {
        for (task, events) in tasks {
            let created = events
                .iter()
                .any(|e| e.event_type.as_str() == "task.created");
            let m = task_metrics(&decode_events(events));
            assert_eq!(m.is_some(), created, "{file} {task}");
            if let Some(m) = m {
                assert_eq!(m.integrity_errors, 0, "{file} {task}");
                all.push(m);
            }
        }
    }
    assert!(
        all.len() > 20,
        "the fixtures hold many tasks: {}",
        all.len()
    );
    let summary = run_metrics(&all);
    assert_eq!(summary.tasks as usize, all.len());
    assert!(summary.gate8.no_integrity_errors);
    assert_eq!(to_csv(&all).lines().count(), all.len() + 1);
    assert!(to_markdown(&all, &summary).contains("Gate 8"));
}

#[test]
fn happy_path_and_quota_fixtures() {
    let fixtures = by_task();
    let of = |file: &str, task: &str| {
        let id = TaskId::parse(task).unwrap();
        task_metrics(&decode_events(fixtures[file][id.as_str()].clone())).unwrap()
    };
    let happy = of("01-happy-path-pr.jsonl", "tsk_01JDQ001000000000000000001");
    assert_eq!(happy.outcome, TaskState::Completed);
    assert!(happy.approvals.user_approved >= 1);
    assert_eq!(happy.acceptances, 2, "T28 and T39");
    assert_eq!(happy.reported_cost.get("USD"), Some(&0.42));
    let quota = of(
        "05-quota-interrupt-auto-resume.jsonl",
        "tsk_01JDQ005000000000000000001",
    );
    assert_eq!(quota.interruptions.get("quota_exhausted"), Some(&1));
    assert_eq!(quota.resumed_after_interruption, 1);
}
