//! P2-5: every contract fixture replays through `ContractProjector` and ends in the expected
//! task and session states.

mod common;

use std::collections::BTreeSet;

use agentdock_core::transitions::try_table;
use agentdock_core::{EventBody, EventId, Timestamp};
use agentdock_store::Store;

#[test]
fn all_13_fixtures_replay_and_match_expected_states() {
    let fixtures = common::load_fixtures();
    assert_eq!(fixtures.len(), 13);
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
