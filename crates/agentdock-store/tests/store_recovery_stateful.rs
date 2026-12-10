//! Stateful store recovery checks: append failure after insert, rollback-only transactions,
//! projector rebuild after stale projections, and event ordering across mixed commit/abort runs.

mod common;

use std::future::Future;
use std::task::{Context, Poll, Waker};

use agentdock_core::payload::task::AutoResumePolicy;
use agentdock_core::payload::TaskCreatedPayload;
use agentdock_core::{
    Actor, ActorKind, AuthorityId, EventBody, EventEnvelope, ProjectId, Redaction, TaskId,
    TaskState, Timestamp,
};
use agentdock_store::{Error, NewEvent, Projector, Store, StreamItem, Subscription, MIGRATIONS};
use proptest::prelude::*;

fn local() -> AuthorityId {
    AuthorityId::local()
}

fn task_created(objective: &str) -> EventEnvelope {
    let body = EventBody::TaskCreated(TaskCreatedPayload {
        objective: objective.to_owned(),
        state: TaskState::Queued,
        issue_url: None,
        branch: None,
        worktree_path: None,
        adapter_id: None,
        auto_resume_policy: AutoResumePolicy {
            on_quota_reset: false,
            on_rate_limit: false,
        },
    });
    let now = Timestamp::now();
    EventEnvelope::new_live(
        local(),
        Some(ProjectId::generate()),
        Some(TaskId::generate()),
        None,
        Actor {
            kind: ActorKind::User,
            id: None,
        },
        &body,
        Redaction {
            policy_version: 1,
            applied_rules: vec![],
        },
        now,
        now,
    )
}

fn all(store: &Store) -> Vec<EventEnvelope> {
    store.events_after(&local(), 0, usize::MAX).unwrap()
}

fn poll_now(sub: &mut Subscription) -> Poll<Option<StreamItem>> {
    let mut fut = std::pin::pin!(sub.next());
    fut.as_mut().poll(&mut Context::from_waker(Waker::noop()))
}

fn assert_ordered(store: &Store) -> Result<(), TestCaseError> {
    let events = all(store);
    let head = store.head_seq(&local()).unwrap();
    prop_assert_eq!(events.len() as u64, head);
    for (index, event) in events.iter().enumerate() {
        prop_assert_eq!(event.seq, index as u64 + 1);
    }
    for pair in events.windows(2) {
        prop_assert!(pair[0].recorded_at <= pair[1].recorded_at);
        prop_assert!(pair[0].seq < pair[1].seq);
    }
    for after in [0, head / 2, head] {
        let suffix = store.events_after(&local(), after, usize::MAX).unwrap();
        let expected: Vec<u64> = ((after + 1)..=head).collect();
        prop_assert_eq!(suffix.iter().map(|e| e.seq).collect::<Vec<_>>(), expected);
    }
    Ok(())
}

/// Writes a projection marker before refusing, proving the event row and projection write are
/// rolled back together when the projector fails after insert.
struct RefusingProjector;

impl Projector for RefusingProjector {
    fn apply(
        &self,
        tx: &rusqlite::Transaction<'_>,
        event: &EventEnvelope,
        body: &EventBody,
    ) -> Result<(), String> {
        tx.execute(
            "INSERT INTO meta (key, value) VALUES (?1, 'projected')",
            [event.id.as_str()],
        )
        .map_err(|e| e.to_string())?;
        match body {
            EventBody::TaskCreated(p) if p.objective == "refuse" => Err("refused".to_owned()),
            _ => Ok(()),
        }
    }
}

fn meta_count(store: &Store) -> i64 {
    store
        .transact(|tx| {
            Ok(tx
                .sql()
                .query_row("SELECT count(*) FROM meta", [], |r| r.get(0))?)
        })
        .unwrap()
}

fn run_batches(batches: &[(bool, Vec<bool>)]) -> Result<(), TestCaseError> {
    let dir = common::temp_dir();
    let store =
        Store::open_with(common::opts(&dir), Box::new(RefusingProjector), MIGRATIONS).unwrap();
    let mut sub = store.subscribe();
    let mut published = Vec::new();

    for (swallow_errors, refuse_flags) in batches {
        let before_head = store.head_seq(&local()).unwrap();
        let before_meta = meta_count(&store);
        let before_events = all(&store);
        let should_commit = !refuse_flags.iter().any(|flag| *flag);

        let result = store.transact(|tx| {
            for refuse in refuse_flags {
                let objective = if *refuse { "refuse" } else { "ok" };
                let appended = tx.append(NewEvent {
                    envelope: task_created(objective),
                });
                if !swallow_errors {
                    appended?;
                }
            }
            Ok(())
        });

        if should_commit {
            prop_assert!(result.is_ok(), "commit batch failed: {result:?}");
            prop_assert_eq!(
                store.head_seq(&local()).unwrap(),
                before_head + refuse_flags.len() as u64
            );
            prop_assert_eq!(meta_count(&store), before_meta + refuse_flags.len() as i64);
            while let Poll::Ready(Some(StreamItem::Events(batch))) = poll_now(&mut sub) {
                published.extend(batch.iter().map(|e| e.seq));
            }
            let expected: Vec<u64> = (1..=store.head_seq(&local()).unwrap()).collect();
            prop_assert_eq!(&published, &expected);
        } else {
            match result {
                Err(Error::Rejected(message)) => {
                    prop_assert!(
                        message.contains("refused") || message.contains("earlier append"),
                        "unexpected rejection: {message}"
                    );
                }
                other => prop_assert!(false, "expected rejection, got {other:?}"),
            }
            prop_assert_eq!(store.head_seq(&local()).unwrap(), before_head);
            prop_assert_eq!(meta_count(&store), before_meta);
            prop_assert_eq!(all(&store), before_events);
            prop_assert!(poll_now(&mut sub).is_pending());
        }
        assert_ordered(&store)?;
    }
    Ok(())
}

#[test]
fn append_failure_after_insert_makes_transaction_rollback_only() {
    let dir = common::temp_dir();
    let store =
        Store::open_with(common::opts(&dir), Box::new(RefusingProjector), MIGRATIONS).unwrap();
    let mut sub = store.subscribe();

    let result = store.transact(|tx| {
        tx.append(NewEvent {
            envelope: task_created("ok"),
        })?;
        let refused = tx.append(NewEvent {
            envelope: task_created("refuse"),
        });
        assert!(
            matches!(&refused, Err(Error::Rejected(m)) if m.contains("refused")),
            "{refused:?}"
        );
        let after_failure = tx.append(NewEvent {
            envelope: task_created("ok"),
        });
        assert!(
            matches!(&after_failure, Err(Error::Rejected(m)) if m.contains("earlier append")),
            "{after_failure:?}"
        );
        Ok(())
    });

    assert!(
        matches!(&result, Err(Error::Rejected(m)) if m.contains("refused")),
        "{result:?}"
    );
    assert_eq!(store.head_seq(&local()).unwrap(), 0);
    assert!(all(&store).is_empty());
    assert_eq!(meta_count(&store), 0);
    assert!(poll_now(&mut sub).is_pending());

    // The rollback did not consume a sequence number.
    let committed = store
        .transact(|tx| {
            tx.append(NewEvent {
                envelope: task_created("ok"),
            })
        })
        .unwrap();
    assert_eq!(committed.seq, 1);
}

fn run_projection_recovery(task_count: usize, corruption: u8) -> Result<(), TestCaseError> {
    let dir = common::temp_dir();
    let path = common::opts(&dir).path;
    let snapshot;
    let head;
    {
        let store = Store::open(common::opts(&dir)).unwrap();
        for _ in 0..task_count {
            store
                .transact(|tx| {
                    tx.append(NewEvent {
                        envelope: task_created("recoverable"),
                    })
                })
                .unwrap();
        }
        snapshot = store.tasks().unwrap();
        head = store.head_seq(&local()).unwrap();
    }

    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        match corruption % 4 {
            0 => conn
                .execute("UPDATE tasks SET state = 'running', last_seq = 0", [])
                .unwrap(),
            1 => conn
                .execute(
                    "DELETE FROM tasks WHERE task_id = (SELECT task_id FROM tasks ORDER BY rowid LIMIT 1)",
                    [],
                )
                .unwrap(),
            2 => conn
                .execute("UPDATE tasks SET last_seq = last_seq + 100", [])
                .unwrap(),
            _ => conn.execute("DELETE FROM tasks", []).unwrap(),
        };
    }

    let store = Store::open(common::opts(&dir)).unwrap();
    let report = store.recover(Timestamp::now()).unwrap();
    prop_assert!(
        report.is_empty(),
        "rebuild should not invent recovery work: {report:?}"
    );
    prop_assert_eq!(store.head_seq(&local()).unwrap(), head);
    prop_assert_eq!(store.tasks().unwrap(), snapshot);
    assert_ordered(&store)?;
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 128,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn mixed_commit_and_refused_batches_preserve_order_and_rollback(
        batches in prop::collection::vec(
            (any::<bool>(), prop::collection::vec(any::<bool>(), 0..6)),
            0..12,
        )
    ) {
        run_batches(&batches)?;
    }

    #[test]
    fn stale_task_projections_are_rebuilt_from_events(
        task_count in 1usize..12,
        corruption in any::<u8>(),
    ) {
        run_projection_recovery(task_count, corruption)?;
    }
}
