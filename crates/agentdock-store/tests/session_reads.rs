//! P8-6a: per-session event reads.

mod common;

use agentdock_core::{AuthorityId, SessionId};
use agentdock_store::Store;

#[test]
fn session_reads_filter_by_session_and_page_both_ways() {
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    for env in common::load_jsonl(&common::fixtures_dir().join("01-happy-path-pr.jsonl")) {
        store.replay_fixture_event(env).unwrap();
    }
    let local = AuthorityId::local();
    let primary = SessionId::parse("ses_01JDQ001000000000000000001").unwrap();
    let all = store
        .session_events_after(&local, &primary, 0, 1000)
        .unwrap();
    let seqs: Vec<u64> = all.iter().map(|e| e.seq).collect();
    assert_eq!(seqs.first(), Some(&3));
    assert!(seqs.windows(2).all(|w| w[0] < w[1]));
    assert!(all.iter().all(|e| e.session_id.as_ref() == Some(&primary)));
    assert!(
        seqs.len() < store.events_after(&local, 0, 1000).unwrap().len(),
        "the other session's and the task's events are left out"
    );

    let after = store.session_events_after(&local, &primary, 9, 2).unwrap();
    assert_eq!(after.iter().map(|e| e.seq).collect::<Vec<_>>(), [10, 11]);
    let before = store
        .session_events_before(&local, &primary, 11, 3)
        .unwrap();
    assert_eq!(
        before.iter().map(|e| e.seq).collect::<Vec<_>>(),
        [8, 9, 10],
        "the events just before the cursor, ascending"
    );
    assert!(store
        .session_events_before(&local, &primary, 3, 10)
        .unwrap()
        .is_empty());
    let other = AuthorityId::parse("remote:other-box").unwrap();
    assert!(store
        .session_events_after(&other, &primary, 0, 10)
        .unwrap()
        .is_empty());
}

#[test]
fn session_events_before_is_scoped_to_the_authority() {
    let dir = common::temp_dir();
    let store = Store::open(common::opts(&dir)).unwrap();
    for env in common::load_jsonl(&common::fixtures_dir().join("01-happy-path-pr.jsonl")) {
        store.replay_fixture_event(env).unwrap();
    }
    let primary = SessionId::parse("ses_01JDQ001000000000000000001").unwrap();
    let local = AuthorityId::local();
    assert!(
        !store
            .session_events_before(&local, &primary, u64::MAX, 10)
            .unwrap()
            .is_empty(),
        "precondition: the session has events in the local authority"
    );
    let other = AuthorityId::parse("remote:other-box").unwrap();
    assert!(store
        .session_events_before(&other, &primary, u64::MAX, 10)
        .unwrap()
        .is_empty());
}
