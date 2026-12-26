//! P8-6a: `task_sessions` and `transcript_page`.

use std::collections::BTreeSet;
use std::path::PathBuf;

use agentdock_core::{
    AdapterId, EventEnvelope, SessionId, SessionOutcome, SessionRole, SessionState, SCHEMA_VERSION,
};
use agentdock_desktop::commands::transcript::{
    build_items, session_views, task_sessions_of, task_sessions_waiting, transcript_page_of,
    Delivery, NoticeCode, TranscriptError, TranscriptItem, TranscriptPage, MAX_ITEM_TEXT,
    SHORTENED,
};
use agentdock_store::{NewEvent, OpenOptions, Store, TaskSessionRow};
use serde_json::{json, Value};

const S1: &str = "ses_01JDQ001000000000000000001";
const T1: &str = "trn_01JDQ001000000000000000001";
const T2: &str = "trn_01JDQ001000000000000000002";
const T3: &str = "trn_01JDQ001000000000000000003";
const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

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

/// A live event of `session` built from JSON (seq 0 = the store assigns it).
fn ev(seq: u64, session: &str, ty: &str, payload: Value) -> EventEnvelope {
    serde_json::from_value(json!({
        "schema_version": 1, "id": agentdock_core::EventId::generate().as_str(),
        "authority_id": "local", "seq": seq,
        "occurred_at": "2026-11-17T02:00:00.000Z", "recorded_at": "2026-11-17T02:00:00.000Z",
        "project_id": "prj_01JDQ006000000000000000001", "task_id": "tsk_01JDQ006000000000000000001",
        "session_id": session, "type": ty, "actor": {"kind": "adapter", "id": "claude-code"},
        "provenance": "live", "redaction": {"policy_version": 1, "applied_rules": []},
        "payload": payload,
    }))
    .unwrap()
}

fn prompt(seq: u64, turn: &str) -> EventEnvelope {
    let p = json!({"turn_id": turn, "origin": "user", "content": {"text": "Fix it."}});
    ev(seq, S1, "session.prompt_submitted", p)
}

fn delta(seq: u64, turn: Option<&str>, channel: &str, text: &str) -> EventEnvelope {
    let mut p = json!({"channel": channel, "content": {"text": text}});
    if let Some(t) = turn {
        p["turn_id"] = json!(t);
    }
    ev(seq, S1, "session.message_delta", p)
}

fn turn_ended(seq: u64, turn: &str) -> EventEnvelope {
    let p = json!({"from": "active", "to": "idle", "trigger": "turn_ended", "turn_id": turn,
        "stop_reason": "cancelled"});
    ev(seq, S1, "session.state_changed", p)
}

fn tool(seq: u64, turn: &str) -> EventEnvelope {
    let p = json!({"turn_id": turn, "tool_call_id": "call-1", "title": "Run tests",
        "kind": "execute", "status": "completed", "locations": ["src/lib.rs"],
        "raw_io": {"path": format!("sha256/aa/{SHA}.json"), "sha256": SHA, "bytes": 12288}});
    ev(seq, S1, "session.tool_call", p)
}

fn deliveries(items: &[TranscriptItem]) -> Vec<Delivery> {
    items
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::UserPrompt { delivery, .. } => Some(*delivery),
            _ => None,
        })
        .collect()
}

fn nothing_more() -> Vec<EventEnvelope> {
    vec![]
}

/// The fixture page: one item of every kind and every delivery value.
fn sample_page() -> TranscriptPage {
    let approval = json!({"approval_id": "apr_01JDQ001000000000000000001",
        "source": "acp_permission", "operation_kind": "tool_call", "classified_kind": "command",
        "operation_fingerprint": "ad26caec3535bc60c9214d0778ac9cc0f749a9efa00b832028d04e74d1d66a45",
        "title": "Run cargo test", "scope": "once", "return_state": "running",
        "acp": {"tool_call_id": "call-1", "options": [{"option_id": "allow", "kind": "allow_once"}]}});
    let plan = json!({"entries": [{"content": "Add tests", "priority": "high",
        "status": "pending"}]});
    let limited = json!({"turn_id": T2, "limit": "max_turn_bytes", "action": "truncated"});
    let events = vec![
        prompt(1, T1),
        ev(2, S1, "session.plan_updated", plan),
        delta(3, Some(T1), "agent_message", "Token [REDACTED:api_key] "),
        delta(4, Some(T1), "agent_message", "is not logged."),
        tool(5, T1),
        ev(6, S1, "approval.requested", approval),
        turn_ended(7, T1),
        prompt(8, T2),
        ev(9, S1, "session.output_limited", limited),
        turn_ended(10, T2),
        prompt(11, T3),
    ];
    TranscriptPage {
        items: build_items(&events, nothing_more),
        first_seq: 1,
        last_seq: 11,
        has_earlier: false,
        turn_running: true,
    }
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
fn transcript_page_matches_fixture() {
    assert_eq!(
        serde_json::to_value(sample_page()).unwrap(),
        fixture()["page"]
    );
}

#[test]
fn transcript_error_codes_match_fixture() {
    // Exhaustive match: a new variant does not compile until it is listed here.
    let code = |e: TranscriptError| match e {
        TranscriptError::Starting
        | TranscriptError::StartupFailed
        | TranscriptError::Internal
        | TranscriptError::NotFound
        | TranscriptError::BadCursor
        | TranscriptError::UnknownTask
        | TranscriptError::StoreError => e.code(),
    };
    let codes: Vec<&str> = TranscriptError::ALL.into_iter().map(code).collect();
    assert_eq!(codes, strings(&fixture()["error_codes"]));
}

#[test]
fn transcript_enums_match_fixture() {
    let fixture = fixture();
    // Exhaustive matches: a new variant does not compile until it is listed here.
    let kind = |i: &TranscriptItem| match i {
        TranscriptItem::UserPrompt { .. } => "user_prompt",
        TranscriptItem::AgentText { .. } => "agent_text",
        TranscriptItem::ToolCall { .. } => "tool_call",
        TranscriptItem::Plan { .. } => "plan",
        TranscriptItem::Notice { .. } => "notice",
        TranscriptItem::Approval { .. } => "approval",
    };
    let page = sample_page();
    let kinds: BTreeSet<&str> = page.items.iter().map(kind).collect();
    let want = strings(&fixture["item_kinds"]);
    assert_eq!(
        kinds,
        want.iter().copied().collect(),
        "the page has every kind"
    );
    assert_eq!(want.len(), 6, "one per TranscriptItem variant");
    let delivery = |d: Delivery| match d {
        Delivery::Sent | Delivery::AgentResponded | Delivery::NoResponse => {
            serde_json::to_value(d).unwrap()
        }
    };
    let all = [
        Delivery::Sent,
        Delivery::AgentResponded,
        Delivery::NoResponse,
    ];
    assert_eq!(
        all.map(delivery).to_vec(),
        fixture["deliveries"].as_array().unwrap().clone()
    );
    let notice = |c: NoticeCode| match c {
        NoticeCode::OutputLimited
        | NoticeCode::SessionClosed
        | NoticeCode::SessionFailed
        | NoticeCode::SessionDisconnected => serde_json::to_value(c).unwrap(),
    };
    let all = [
        NoticeCode::OutputLimited,
        NoticeCode::SessionClosed,
        NoticeCode::SessionFailed,
        NoticeCode::SessionDisconnected,
    ];
    assert_eq!(
        all.map(notice).to_vec(),
        fixture["notice_codes"].as_array().unwrap().clone()
    );
}

#[test]
fn deltas_merged_per_turn_and_channel() {
    let events = [
        prompt(1, T1),
        delta(2, Some(T1), "agent_message", "a"),
        delta(3, Some(T1), "agent_message", "b"),
        delta(4, Some(T1), "agent_message", "c"),
        delta(5, Some(T1), "agent_thought", "hmm"),
    ];
    let items = build_items(&events, nothing_more);
    let texts: Vec<(u64, u64, String)> = items
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::AgentText {
                first_seq,
                last_seq,
                text,
                ..
            } => Some((*first_seq, *last_seq, text.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(texts, [(2, 4, "abc".to_owned()), (5, 5, "hmm".to_owned())]);
    // No turn id: the key is left out, never `null`.
    let no_turn = build_items(&[delta(1, None, "agent_message", "x")], nothing_more);
    let json = serde_json::to_value(&no_turn[0]).unwrap();
    assert_eq!(json["kind"], "agent_text");
    assert!(json.get("turn_id").is_none(), "{json}");
}

#[test]
fn delivery_follows_agent_output_of_the_turn() {
    // prompt_without_agent_output_is_sent
    assert_eq!(
        deliveries(&build_items(&[prompt(1, T1)], nothing_more)),
        [Delivery::Sent]
    );
    // A thought, another turn's text or the user's own echo is no evidence.
    let no_evidence = [
        prompt(1, T1),
        delta(2, Some(T1), "agent_thought", "thinking"),
        delta(3, Some(T2), "agent_message", "old turn"),
        delta(4, Some(T1), "user_message", "echo"),
    ];
    assert_eq!(
        deliveries(&build_items(&no_evidence, nothing_more)),
        [Delivery::Sent]
    );
    // prompt_with_agent_text_is_responded (also a delta without turn id inside the turn)
    for turn in [Some(T1), None] {
        let events = [prompt(1, T1), delta(2, turn, "agent_message", "ok")];
        assert_eq!(
            deliveries(&build_items(&events, nothing_more)),
            [Delivery::AgentResponded]
        );
    }
    // turn_ended_without_output_is_no_response; output after the end does not count.
    let ended = [
        prompt(1, T1),
        turn_ended(2, T1),
        delta(3, None, "agent_message", "late"),
    ];
    assert_eq!(
        deliveries(&build_items(&ended, nothing_more)),
        [Delivery::NoResponse]
    );
}

#[test]
fn delivery_looks_past_the_page_once() {
    let calls = std::cell::Cell::new(0);
    let items = build_items(
        &[delta(1, Some(T1), "agent_message", "x"), prompt(2, T1)],
        || {
            calls.set(calls.get() + 1);
            vec![delta(3, Some(T1), "agent_thought", "t"), tool(4, T1)]
        },
    );
    assert_eq!(deliveries(&items), [Delivery::AgentResponded]);
    assert_eq!(calls.get(), 1);
    let settled = build_items(&[prompt(1, T1), turn_ended(2, T1)], || {
        panic!("a settled page reads nothing more")
    });
    assert_eq!(deliveries(&settled), [Delivery::NoResponse]);
}

#[test]
fn tool_output_only_as_reference() {
    let items = build_items(&[tool(1, T1)], nothing_more);
    let json = serde_json::to_string(&items).unwrap();
    assert!(!json.contains("sha256/aa/"), "no artifact path: {json}");
    assert!(!json.contains("\"path\""));
    let TranscriptItem::ToolCall {
        artifacts,
        locations,
        ..
    } = &items[0]
    else {
        panic!("{items:?}")
    };
    assert_eq!(
        serde_json::to_value(artifacts).unwrap(),
        json!([{"sha256": SHA, "bytes": 12288}])
    );
    assert_eq!(locations, &["src/lib.rs"]);
}

#[test]
fn tool_call_updates_merge_into_one_item() {
    let update = json!({"turn_id": T1, "tool_call_id": "call-1", "status": "failed"});
    let other = json!({"turn_id": T1, "tool_call_id": "call-2", "status": "pending"});
    let events = [
        tool(1, T1),
        ev(2, S1, "session.tool_call", update),
        ev(3, S1, "session.tool_call", other),
    ];
    let items = build_items(&events, nothing_more);
    let calls: Vec<(String, Value, Option<String>)> = items
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::ToolCall {
                tool_call_id,
                status,
                title,
                ..
            } => Some((
                tool_call_id.clone(),
                serde_json::to_value(status).unwrap(),
                title.clone(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        calls,
        [
            ("call-1".into(), json!("failed"), Some("Run tests".into())),
            ("call-2".into(), json!("pending"), None),
        ],
        "an update keeps the first item and its earlier fields"
    );
    // Unknown fields are left out, never `null`.
    let bare = serde_json::to_value(&items[1]).unwrap();
    assert_eq!(bare["tool_call_id"], "call-2", "{bare}");
    for key in ["title", "tool_kind", "approval_id"] {
        assert!(bare.get(key).is_none(), "{key}: {bare}");
    }
}

#[test]
fn session_end_is_a_notice() {
    let failed = json!({"from": "active", "to": "failed", "trigger": "process_exited",
        "outcome": "failed",
        "error": {"code": "adapter_crashed", "message": "agent exited with code 3"}});
    let items = build_items(
        &[prompt(1, T1), ev(2, S1, "session.state_changed", failed)],
        nothing_more,
    );
    assert_eq!(deliveries(&items), [Delivery::NoResponse]);
    assert_eq!(
        serde_json::to_value(&items[1]).unwrap(),
        json!({"kind": "notice", "seq": 2, "code": "session_failed",
            "text": "agent exited with code 3"})
    );
}

#[test]
fn long_text_is_shortened_once() {
    let big = "語".repeat(MAX_ITEM_TEXT);
    let events = [
        delta(1, Some(T1), "agent_message", &big),
        delta(2, Some(T1), "agent_message", "more"),
    ];
    let items = build_items(&events, nothing_more);
    let TranscriptItem::AgentText { text, last_seq, .. } = &items[0] else {
        panic!("{items:?}")
    };
    assert!(text.ends_with(SHORTENED) && text.matches(SHORTENED).count() == 1);
    assert!(text.len() <= MAX_ITEM_TEXT + SHORTENED.len());
    assert_eq!(*last_seq, 2);
}

fn agent_texts(items: &[TranscriptItem]) -> Vec<(u64, u64, String)> {
    items
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::AgentText {
                first_seq,
                last_seq,
                text,
                ..
            } => Some((*first_seq, *last_seq, text.clone())),
            _ => None,
        })
        .collect()
}

fn tool_call(seq: u64) -> EventEnvelope {
    let p = json!({"tool_call_id": "tc1", "title": "Read", "kind": "read", "status": "pending"});
    ev(seq, S1, "session.tool_call", p)
}

#[test]
fn forged_shortened_marker_does_not_swallow_later_deltas() {
    let forged = format!("abc{SHORTENED}");
    let events = [
        delta(1, Some(T1), "agent_message", &forged),
        delta(2, Some(T1), "agent_message", "def"),
    ];
    let texts = agent_texts(&build_items(&events, nothing_more));
    assert_eq!(texts, [(1, 2, format!("abc{SHORTENED}def"))]);
}

#[test]
fn single_delta_at_the_text_limit_is_shortened_only_above_it() {
    let run = |len: usize| {
        let events = [delta(1, Some(T1), "agent_message", &"a".repeat(len))];
        agent_texts(&build_items(&events, nothing_more))[0]
            .2
            .clone()
    };
    assert_eq!(run(MAX_ITEM_TEXT - 1), "a".repeat(MAX_ITEM_TEXT - 1));
    assert_eq!(
        run(MAX_ITEM_TEXT),
        "a".repeat(MAX_ITEM_TEXT),
        "no marker at MAX"
    );
    let above = run(MAX_ITEM_TEXT + 1);
    assert_eq!(above, format!("{}{SHORTENED}", "a".repeat(MAX_ITEM_TEXT)));
    assert_eq!(above.matches(SHORTENED).count(), 1);
}

#[test]
fn merging_up_to_the_text_limit_adds_the_marker_only_past_it() {
    let events = [
        delta(1, Some(T1), "agent_message", &"a".repeat(MAX_ITEM_TEXT - 1)),
        delta(2, Some(T1), "agent_message", "b"),
        delta(3, Some(T1), "agent_message", "c"),
    ];
    let at_max = agent_texts(&build_items(&events[..2], nothing_more));
    assert_eq!(at_max[0].2, format!("{}b", "a".repeat(MAX_ITEM_TEXT - 1)));
    let past = agent_texts(&build_items(&events, nothing_more));
    assert_eq!(past[0].1, 3);
    assert_eq!(
        past[0].2,
        format!("{}b{SHORTENED}", "a".repeat(MAX_ITEM_TEXT - 1))
    );
}

#[test]
fn delta_of_exactly_the_limit_ending_in_a_forged_marker_still_takes_later_deltas() {
    let head = format!("{}{SHORTENED}", "a".repeat(MAX_ITEM_TEXT - SHORTENED.len()));
    assert_eq!(head.len(), MAX_ITEM_TEXT);
    let only = [delta(1, Some(T1), "agent_message", &head)];
    assert_eq!(agent_texts(&build_items(&only, nothing_more))[0].2, head);
    let events = [
        delta(1, Some(T1), "agent_message", &head),
        delta(2, Some(T1), "agent_message", "x"),
    ];
    let texts = agent_texts(&build_items(&events, nothing_more));
    assert_eq!(texts, [(1, 2, format!("{head}{SHORTENED}"))]);
    assert_eq!(texts[0].2.matches(SHORTENED).count(), 2);
    assert!(texts[0].2.len() > MAX_ITEM_TEXT);
}

#[test]
fn text_after_a_real_cut_is_dropped_with_one_marker_on_a_char_boundary() {
    let big = "語".repeat(30_000);
    let events = [
        delta(1, Some(T1), "agent_message", &big),
        delta(2, Some(T1), "agent_message", "more"),
        delta(3, Some(T1), "agent_message", "語"),
    ];
    let texts = agent_texts(&build_items(&events, nothing_more));
    assert_eq!(texts.len(), 1);
    let (first, last, text) = &texts[0];
    assert_eq!((*first, *last), (1, 3), "last_seq still advances");
    assert_eq!(text.matches(SHORTENED).count(), 1);
    let kept = text.strip_suffix(SHORTENED).expect("ends with the marker");
    assert!(kept.chars().all(|c| c == '語'), "no split character");
    assert_eq!(kept.len(), MAX_ITEM_TEXT - 1, "cut back to a boundary");
}

#[test]
fn deltas_of_another_turn_or_without_turn_do_not_merge() {
    let two_turns = [
        delta(1, Some(T1), "agent_message", "a"),
        delta(2, Some(T2), "agent_message", "b"),
    ];
    assert_eq!(
        agent_texts(&build_items(&two_turns, nothing_more)),
        [(1, 1, "a".to_owned()), (2, 2, "b".to_owned())]
    );
    for (a, b) in [(None, Some(T1)), (Some(T1), None)] {
        let events = [
            delta(1, a, "agent_message", "a"),
            delta(2, b, "agent_message", "b"),
        ];
        assert_eq!(
            build_items(&events, nothing_more).len(),
            2,
            "{a:?} then {b:?}"
        );
    }
    let same_none = [
        delta(1, None, "agent_message", "a"),
        delta(2, None, "agent_message", "b"),
    ];
    assert_eq!(agent_texts(&build_items(&same_none, nothing_more)).len(), 1);
}

#[test]
fn any_event_between_deltas_ends_the_merge() {
    for between in [tool_call(2), turn_ended(2, T1), prompt(2, T2)] {
        let events = [
            delta(1, Some(T1), "agent_message", "a"),
            between,
            delta(3, Some(T1), "agent_message", "b"),
        ];
        let texts = agent_texts(&build_items(&events, nothing_more));
        assert_eq!(texts, [(1, 1, "a".to_owned()), (3, 3, "b".to_owned())]);
    }
}

#[test]
fn undecodable_events_are_skipped_and_still_separate_deltas() {
    let mut newer = delta(2, Some(T1), "agent_message", "from a newer schema");
    newer.schema_version = SCHEMA_VERSION + 1;
    let cases = [
        (
            "unknown type",
            ev(2, S1, "session.from_the_future", json!({})),
        ),
        (
            "missing fields",
            ev(
                2,
                S1,
                "session.message_delta",
                json!({"channel": "agent_message"}),
            ),
        ),
        ("newer schema", newer),
    ];
    for (name, skipped) in cases {
        let events = [
            delta(1, Some(T1), "agent_message", "a"),
            skipped,
            delta(3, Some(T1), "agent_message", "b"),
        ];
        let texts = agent_texts(&build_items(&events, nothing_more));
        assert_eq!(
            texts,
            [(1, 1, "a".to_owned()), (3, 3, "b".to_owned())],
            "{name}"
        );
    }
}

/// A review session of fixture 06's task, moved through `states` with `session.state_changed`.
fn session_in(store: &Store, session: &str, states: &[(&str, &str, &str)]) {
    let repair = "ses_01JDQ006000000000000000002";
    append(store, review_created("006", session, repair));
    let mut caps = fixture_lines("06-crash-unknown-push")
        .into_iter()
        .find(|l| l["type"] == "session.capabilities_detected" && l["session_id"] == repair)
        .expect("fixture 06 has the repair session's capability snapshot");
    caps["session_id"] = json!(session);
    append(store, caps);
    for (from, to, trigger) in states {
        if *trigger == "prompt_submitted" {
            let mut submitted = serde_json::to_value(prompt(0, T1)).unwrap();
            submitted["session_id"] = json!(session);
            append(store, submitted);
        }
        let approval = format!("apr_{}", &session[4..]);
        if *trigger == "permission_requested" {
            let requested = json!({"approval_id": approval, "source": "acp_permission",
                "operation_kind": "tool_call", "classified_kind": "destructive_command",
                "operation_fingerprint": "175a17650db940c9ae1b09f688d5b4f7ab769855a56f537c677581e49c283fd6",
                "title": "rm -rf ../shared-cache", "scope": "once",
                "acp": {"tool_call_id": "call-9", "options": [{"option_id": "allow", "kind": "allow_once"}]},
                "return_state": "running"});
            let event = ev(0, session, "approval.requested", requested);
            append(store, serde_json::to_value(event).unwrap());
        }
        if *trigger == "permission_resolved" {
            let resolved = json!({"approval_id": approval, "state": "denied", "scope": "once",
                "acp_outcome": {"outcome": "selected", "option_id": "reject"}});
            let mut event =
                serde_json::to_value(ev(0, session, "approval.resolved", resolved)).unwrap();
            event["actor"] = json!({"kind": "user", "id": "local-user"});
            append(store, event);
        }
        let mut p = json!({"from": from, "to": to, "trigger": trigger});
        if trigger.starts_with("permission_") {
            p["approval_id"] = json!(approval);
        }
        if *trigger == "prompt_submitted" || *trigger == "turn_ended" {
            p["turn_id"] = json!(T1);
        }
        if *trigger == "session_closed" {
            p["outcome"] = json!("succeeded");
        }
        if *trigger == "turn_ended" {
            p["stop_reason"] = json!("end_turn");
        }
        if *trigger == "session_ready" {
            p["external_session_id"] = json!("acp-x");
        }
        let event = ev(0, session, "session.state_changed", p);
        let mut event = serde_json::to_value(event).unwrap();
        if matches!(*trigger, "prompt_submitted" | "session_closed") {
            event["actor"] = json!({"kind": "orchestrator"});
        } else if *trigger == "permission_resolved" {
            event["actor"] = json!({"kind": "user", "id": "local-user"});
        }
        append(store, event);
    }
}

#[test]
fn turn_running_follows_the_session_state() {
    let temp = Temp::new("running");
    let store = replay(&temp, "06-crash-unknown-push");
    let ready = ("starting", "idle", "session_ready");
    let start = ("idle", "active", "prompt_submitted");
    let ask = ("active", "awaiting_permission", "permission_requested");
    let end = ("active", "idle", "turn_ended");
    let cases = [
        ("ses_01JDQ006000000000000000011", vec![], false),
        ("ses_01JDQ006000000000000000012", vec![ready], false),
        ("ses_01JDQ006000000000000000013", vec![ready, start], true),
        (
            "ses_01JDQ006000000000000000016",
            vec![ready, start, end],
            false,
        ),
    ];
    for (session, steps, running) in cases {
        session_in(&store, session, &steps);
        let page = transcript_page_of(&store, session, None, None, 10).unwrap();
        assert_eq!(page.turn_running, running, "{session} after {steps:?}");
    }
    let closed = "ses_01JDQ006000000000000000017";
    session_in(
        &store,
        closed,
        &[ready, ("idle", "closed", "session_closed")],
    );
    let page = transcript_page_of(&store, closed, None, None, 10).unwrap();
    assert!(!page.turn_running, "closed");
    // Last: a task has one blocking approval at a time, and this one stays pending.
    let waiting = "ses_01JDQ006000000000000000014";
    session_in(&store, waiting, &[ready, start, ask]);
    let page = transcript_page_of(&store, waiting, None, None, 10).unwrap();
    assert!(page.turn_running, "awaiting_permission");
}

#[test]
fn limit_zero_returns_one_event() {
    let temp = Temp::new("limit0");
    let store = replay(&temp, "01-happy-path-pr");
    let page = transcript_page_of(&store, S1, None, None, 0).unwrap();
    assert_eq!(page.first_seq, page.last_seq, "exactly one event");
    let newest = transcript_page_of(&store, S1, None, None, 500)
        .unwrap()
        .last_seq;
    assert_eq!(page.last_seq, newest);
    let after = transcript_page_of(&store, S1, Some(0), None, 0).unwrap();
    assert_eq!(after.first_seq, after.last_seq, "after_seq: one event too");
    assert!(after.first_seq > 0);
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
    let events = fixture_lines(name).into_iter();
    store
        .replay_fixture_events(events.map(|line| serde_json::from_value(line).unwrap()))
        .unwrap();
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
    // The replaced session's transcript is still readable.
    let old =
        transcript_page_of(&store, "ses_01JDQ006000000000000000001", None, None, 500).unwrap();
    assert!(old
        .items
        .iter()
        .any(|i| matches!(i, TranscriptItem::UserPrompt { .. })));
    assert!(!old.turn_running);
    for bad in ["tsk_01JDQ006000000000000000009", "not-a-task"] {
        assert_eq!(
            task_sessions_of(&store, bad).unwrap_err().code,
            "unknown_task"
        );
    }
}

/// Only the live session can hold a waiting prompt, and the field is sent only when it is true.
#[test]
fn waiting_prompt_marks_the_live_session() {
    let temp = Temp::new("waiting");
    let store = replay(&temp, "06-crash-unknown-push");
    let task = "tsk_01JDQ006000000000000000001";
    let views = || task_sessions_of(&store, task).unwrap();
    let live = views().iter().position(|v| v.live).unwrap();
    let marked = task_sessions_waiting(&store, task, |_| true).unwrap();
    for (i, view) in marked.iter().enumerate() {
        let json = serde_json::to_value(view).unwrap();
        let want = (i == live).then_some(&serde_json::Value::Bool(true));
        assert_eq!(json.get("prompt_waiting"), want, "{json}");
    }
    let none = task_sessions_waiting(&store, task, |_| false).unwrap();
    assert_eq!(none, views());
}

/// The waiting turn starts while the view is read: the session is shown waiting or `active`, never
/// as idle with nothing on its way.
#[test]
fn a_turn_that_starts_during_the_read_is_never_shown_as_idle() {
    let temp = Temp::new("waiting-race");
    let store = Store::open(temp.opts()).unwrap();
    let mut events = fixture_lines("01-happy-path-pr").into_iter();
    // Up to the idle session of the running task; the next two events start its turn.
    for line in events.by_ref().take(6) {
        store
            .replay_fixture_event(serde_json::from_value(line).unwrap())
            .unwrap();
    }
    let turn: Vec<Value> = events.take(2).collect();
    let task = turn[0]["task_id"].as_str().unwrap().to_owned();
    let idle = &task_sessions_of(&store, &task).unwrap()[0];
    assert_eq!((idle.live, idle.state), (true, SessionState::Idle));
    // The answer after the turn started, as `TaskService::prompt_waiting` gives it.
    let started = |_: &SessionId| {
        for line in &turn {
            store
                .replay_fixture_event(serde_json::from_value(line.clone()).unwrap())
                .unwrap();
        }
        false
    };
    let view = task_sessions_waiting(&store, &task, started)
        .unwrap()
        .remove(0);
    assert_eq!(
        (view.prompt_waiting, view.state),
        (false, SessionState::Active)
    );
}

#[test]
fn redacted_text_is_returned_as_stored() {
    let temp = Temp::new("redacted");
    let store = replay(&temp, "01-happy-path-pr");
    let page = transcript_page_of(&store, S1, None, None, 500).unwrap();
    let json = serde_json::to_string(&page).unwrap();
    assert!(json.contains("Config uses token [REDACTED:api_key] from env; not logged."));
    assert_eq!(deliveries(&page.items), [Delivery::AgentResponded]);
}

#[test]
fn page_before_returns_earlier_and_limit_is_capped() {
    let temp = Temp::new("pages");
    let store = replay(&temp, "06-crash-unknown-push");
    let session = "ses_01JDQ006000000000000000002";
    store
        .transact(|tx| {
            for n in 0..1200 {
                let p = json!({"channel": "agent_message", "content": {"text": format!("{n} ")}});
                tx.append(NewEvent {
                    envelope: ev(0, session, "session.message_delta", p),
                })?;
            }
            Ok(())
        })
        .unwrap();
    let count = |p: &TranscriptPage| p.last_seq - p.first_seq + 1;
    let latest = transcript_page_of(&store, session, None, None, 10_000).unwrap();
    assert_eq!(count(&latest), 500, "limit is capped at 500 events");
    assert!(latest.has_earlier);
    let earlier = transcript_page_of(&store, session, None, Some(latest.first_seq), 500).unwrap();
    assert_eq!(earlier.last_seq + 1, latest.first_seq);
    assert!(earlier.has_earlier);
    let first = transcript_page_of(&store, session, None, Some(earlier.first_seq), 500).unwrap();
    assert!(!first.has_earlier);
    assert_eq!(first.first_seq, 45, "the session's first event");
    let newer = transcript_page_of(&store, session, Some(latest.last_seq), None, 500).unwrap();
    assert!(newer.items.is_empty());
    assert_eq!(newer.last_seq, latest.last_seq, "the refetch cursor stays");
}

#[test]
fn page_holding_the_first_session_event_has_no_earlier_and_empty_after_page_anchors_the_cursor() {
    // The store never lets a session event take seq 1 (task.created comes first), so the
    // session's own first event is the lowest `seq` it holds.
    let temp = Temp::new("first-seq");
    let store = replay(&temp, "01-happy-path-pr");
    let seqs: Vec<u64> = fixture_lines("01-happy-path-pr")
        .iter()
        .filter(|l| l["session_id"] == S1)
        .map(|l| l["seq"].as_u64().unwrap())
        .collect();
    let (lowest, highest) = (*seqs.iter().min().unwrap(), *seqs.iter().max().unwrap());
    let page = transcript_page_of(&store, S1, None, None, 500).unwrap();
    assert_eq!((page.first_seq, page.last_seq), (lowest, highest));
    assert!(!page.items.is_empty(), "the page has items");
    assert!(!page.has_earlier);
    let tail = transcript_page_of(&store, S1, None, None, 1).unwrap();
    assert_eq!(tail.first_seq, highest);
    assert!(
        tail.has_earlier,
        "the session's earlier events are before the page"
    );
    let empty = transcript_page_of(&store, S1, Some(highest), None, 500).unwrap();
    assert!(empty.items.is_empty());
    assert_eq!((empty.first_seq, empty.last_seq), (highest + 1, highest));
    let between = transcript_page_of(&store, S1, Some(highest - 1), None, 500).unwrap();
    assert_eq!(between.first_seq, highest);
}

#[test]
fn cursor_and_id_errors() {
    let temp = Temp::new("errors");
    let store = replay(&temp, "01-happy-path-pr");
    let both = transcript_page_of(&store, S1, Some(1), Some(9), 10).unwrap_err();
    assert_eq!(both.code, "bad_cursor");
    for bad in ["ses_01JDQ001000000000000000009", "x"] {
        assert_eq!(
            transcript_page_of(&store, bad, None, None, 10)
                .unwrap_err()
                .code,
            "not_found"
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
    let first = lines[..14].iter().cloned();
    store
        .replay_fixture_events(first.map(|line| serde_json::from_value(line).unwrap()))
        .unwrap();
    append(
        &store,
        review_created("004", "ses_01JDQ004000000000000000002", primary),
    );
    for line in &lines[14..17] {
        append(&store, line.clone());
    }
    let task = agentdock_core::TaskId::parse("tsk_01JDQ004000000000000000001").unwrap();
    let reattached = |store: &Store| {
        let rows = store.task_sessions(&task).unwrap();
        let launch = |id: &str| {
            rows.iter()
                .find(|r| r.session_id.as_str() == id)
                .unwrap()
                .launch_seq
        };
        launch(primary) > launch("ses_01JDQ004000000000000000002")
    };
    assert!(
        reattached(&store),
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
    assert!(reattached(&store), "precondition after rebuild_projections");
    assert_eq!(order(&store), expected, "after rebuild_projections");
    drop(store);
    let reopened = Store::open(temp.opts()).unwrap();
    assert!(reattached(&reopened), "precondition after reopening");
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
