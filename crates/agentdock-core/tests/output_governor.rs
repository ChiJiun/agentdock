use agentdock_core::redact::RedactionRule;
use agentdock_core::{output::*, redact::Redactor};

fn red() -> Redactor {
    Redactor::new(&[], &[])
}

fn texts(out: &[GovernorOutput]) -> String {
    out.iter()
        .filter_map(|o| match o {
            GovernorOutput::Delta { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn limited(out: &[GovernorOutput]) -> Vec<&GovernorOutput> {
    out.iter()
        .filter(|o| matches!(o, GovernorOutput::Limited { .. }))
        .collect()
}

fn gov(limits: OutputLimits, action: LimitAction) -> OutputGovernor {
    OutputGovernor::new(limits, action)
}

#[test]
fn coalesces_within_window() {
    let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
    let mut out = vec![];
    for i in 0..10 {
        out.extend(g.push_chunk(Channel::AgentMessage, "ab", i * 5, &red()));
    }
    out.extend(g.end_turn(&red()));
    assert_eq!(texts(&out), "ab".repeat(10));
    let deltas: Vec<_> = out
        .iter()
        .filter(|o| matches!(o, GovernorOutput::Delta { .. }))
        .collect();
    assert_eq!(deltas.len(), 1);
    assert!(matches!(
        deltas[0],
        GovernorOutput::Delta {
            coalesced_chunks: 10,
            ..
        }
    ));
}

#[test]
fn flushes_after_interval_but_keeps_carry() {
    let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
    g.push_chunk(Channel::AgentMessage, &"x".repeat(1000), 0, &red());
    let out = g.tick(150, &red());
    assert_eq!(texts(&out).chars().count(), 1000 - 256);
    assert_eq!(texts(&g.end_turn(&red())).chars().count(), 256);
}

#[test]
fn secret_split_across_chunks_is_redacted() {
    let tok = format!("ghp_{}", "0".repeat(36));
    let (a, b) = tok.split_at(10);
    let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
    let mut out = g.push_chunk(
        Channel::AgentMessage,
        &format!("{}{}", "y".repeat(16 * 1024), a),
        0,
        &red(),
    );
    out.extend(g.push_chunk(Channel::AgentMessage, &format!("{b} end"), 10, &red()));
    out.extend(g.end_turn(&red()));
    let all = texts(&out);
    assert!(!all.contains("ghp_0"), "token leaked");
    assert!(all.contains("[REDACTED:github_token] end"));
    let applied_ok = out.iter().any(|o| match o {
        GovernorOutput::Delta { applied, .. } => applied.contains(&RedactionRule::GithubToken),
        _ => false,
    });
    assert!(applied_ok, "applied rules must name github_token");
}

#[test]
fn private_key_body_in_later_chunks_is_dropped() {
    let mut g = gov(
        OutputLimits {
            flush_bytes: 64,
            ..Default::default()
        },
        LimitAction::Truncated,
    );
    let mut out = g.push_chunk(
        Channel::AgentMessage,
        &format!("-----BEGIN RSA PRIVATE KEY-----\n{}", "A".repeat(400)),
        0,
        &red(),
    );
    out.extend(g.push_chunk(
        Channel::AgentMessage,
        &format!("{}\n-----END RSA PRIVATE KEY-----\nafter", "B".repeat(400)),
        10,
        &red(),
    ));
    out.extend(g.end_turn(&red()));
    let all = texts(&out);
    assert!(!all.contains("AAAA") && !all.contains("BBBB"));
    assert!(all.contains("after"));
    assert!(all.contains("[REDACTED:private_key]"));
}

#[test]
fn turn_byte_cap_emits_limited_once_and_drops_rest() {
    let mut g = gov(
        OutputLimits {
            max_turn_bytes: 1000,
            ..Default::default()
        },
        LimitAction::Truncated,
    );
    let mut out = vec![];
    for i in 0..3 {
        out.extend(g.push_chunk(Channel::AgentMessage, &"z".repeat(1000), i, &red()));
    }
    out.extend(g.end_turn(&red()));
    let l = limited(&out);
    assert_eq!(l.len(), 1);
    assert!(matches!(
        l[0],
        GovernorOutput::Limited {
            limit: LimitKind::MaxTurnBytes,
            action: LimitAction::Truncated,
            dropped_bytes: 1000
        }
    ));
    assert!(texts(&out).len() <= 1000);
    assert_eq!(texts(&out).len(), 1000);
}

#[test]
fn turn_byte_cap_reports_dropped_bytes() {
    let mut g = gov(
        OutputLimits {
            max_turn_bytes: 1000,
            ..Default::default()
        },
        LimitAction::Truncated,
    );
    let out = g.push_chunk(Channel::AgentMessage, &"z".repeat(3000), 0, &red());
    assert!(matches!(
        limited(&out)[0],
        GovernorOutput::Limited {
            dropped_bytes: 2000,
            ..
        }
    ));
    g.push_chunk(Channel::AgentMessage, &"z".repeat(500), 1, &red());
    assert_eq!(g.dropped_bytes(), 2500);
}

#[test]
fn turn_event_cap_counts_other_events() {
    let mut g = gov(
        OutputLimits {
            max_turn_events: 3,
            ..Default::default()
        },
        LimitAction::Truncated,
    );
    for _ in 0..3 {
        assert!(g.before_other_event(0, &red()).is_empty());
    }
    let out = g.before_other_event(0, &red());
    assert_eq!(out.len(), 1);
    assert!(matches!(
        out[0],
        GovernorOutput::Limited {
            limit: LimitKind::MaxTurnEvents,
            action: LimitAction::Truncated,
            ..
        }
    ));
    assert!(g.before_other_event(0, &red()).is_empty(), "only once");
    assert!(g
        .push_chunk(Channel::AgentMessage, "late", 1, &red())
        .is_empty());
}

#[test]
fn cancel_action_sets_cancel_requested_once() {
    let mut g = gov(
        OutputLimits {
            max_turn_bytes: 100,
            ..Default::default()
        },
        LimitAction::TurnCancelled,
    );
    assert!(!g.cancel_requested());
    let out = g.push_chunk(Channel::AgentMessage, &"q".repeat(500), 0, &red());
    assert_eq!(limited(&out).len(), 1);
    assert!(matches!(
        limited(&out)[0],
        GovernorOutput::Limited {
            action: LimitAction::TurnCancelled,
            ..
        }
    ));
    assert!(g.cancel_requested());
    assert!(g
        .push_chunk(Channel::AgentMessage, "more", 1, &red())
        .is_empty());
    assert!(g.cancel_requested());
    g.end_turn(&red());
    assert!(!g.cancel_requested());
}

#[test]
fn delta_never_exceeds_schema_max() {
    let mut g = gov(
        OutputLimits {
            flush_bytes: 1024 * 1024,
            ..Default::default()
        },
        LimitAction::Truncated,
    );
    let mut out = g.push_chunk(Channel::AgentMessage, &"測".repeat(200_000), 0, &red());
    out.extend(g.end_turn(&red()));
    let mut total = 0;
    for o in &out {
        if let GovernorOutput::Delta { text, .. } = o {
            let n = text.chars().count();
            assert!(n <= 65_536, "delta of {n} chars");
            total += n;
        }
    }
    assert_eq!(total, 200_000, "nothing lost or truncated");
}

#[test]
fn channel_change_flushes_previous_channel_first() {
    let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
    let mut out = g.push_chunk(Channel::AgentThought, "thinking", 0, &red());
    out.extend(g.push_chunk(Channel::AgentMessage, "answer", 1, &red()));
    out.extend(g.end_turn(&red()));
    assert!(matches!(
        out[0],
        GovernorOutput::Delta {
            channel: Channel::AgentThought,
            ..
        }
    ));
    assert_eq!(texts(&out), "thinkinganswer");
}

#[test]
fn end_turn_resets_counters() {
    let mut g = gov(
        OutputLimits {
            max_turn_bytes: 100,
            ..Default::default()
        },
        LimitAction::Truncated,
    );
    let mut out = g.push_chunk(Channel::AgentMessage, &"a".repeat(300), 0, &red());
    out.extend(g.end_turn(&red()));
    assert_eq!(limited(&out).len(), 1);
    let mut out2 = g.push_chunk(Channel::AgentMessage, "turn two", 0, &red());
    out2.extend(g.end_turn(&red()));
    assert!(limited(&out2).is_empty());
    assert_eq!(texts(&out2), "turn two");
}

// ----- Extra adversarial / boundary tests (beyond the packet's ten) -----

#[test]
fn cap_cuts_on_a_utf8_boundary() {
    let mut g = gov(
        OutputLimits {
            max_turn_bytes: 1000,
            ..Default::default()
        },
        LimitAction::Truncated,
    );
    let mut out = g.push_chunk(Channel::AgentMessage, &"測".repeat(500), 0, &red());
    out.extend(g.end_turn(&red()));
    let t = texts(&out);
    assert!(t.len() <= 1000);
    assert_eq!(t.chars().count(), 333);
}

#[test]
fn exactly_at_the_cap_is_not_limited() {
    let mut g = gov(
        OutputLimits {
            max_turn_bytes: 1000,
            ..Default::default()
        },
        LimitAction::Truncated,
    );
    let mut out = g.push_chunk(Channel::AgentMessage, &"e".repeat(1000), 0, &red());
    out.extend(g.end_turn(&red()));
    assert!(limited(&out).is_empty());
    assert_eq!(texts(&out).len(), 1000);
}

#[test]
fn message_cap_applies_per_message_and_resets_on_other_event() {
    let limits = OutputLimits {
        max_message_bytes: 100,
        ..Default::default()
    };
    let mut g = gov(limits, LimitAction::Truncated);
    assert!(limited(&g.push_chunk(Channel::AgentMessage, &"m".repeat(100), 0, &red())).is_empty());
    g.before_other_event(1, &red());
    assert!(limited(&g.push_chunk(Channel::AgentMessage, &"m".repeat(100), 2, &red())).is_empty());
    let out = g.push_chunk(Channel::AgentMessage, "x", 3, &red());
    assert!(matches!(
        limited(&out)[0],
        GovernorOutput::Limited {
            limit: LimitKind::MaxMessageBytes,
            ..
        }
    ));
}

#[test]
fn time_going_backwards_does_not_flush_or_panic() {
    let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
    g.push_chunk(Channel::AgentMessage, "abc", 1_000, &red());
    assert!(g.tick(0, &red()).is_empty());
    assert!(g
        .push_chunk(Channel::AgentMessage, "def", 5, &red())
        .is_empty());
    assert_eq!(texts(&g.end_turn(&red())), "abcdef");
}

#[test]
fn key_end_line_split_between_chunks_closes_the_key() {
    let mut g = gov(
        OutputLimits {
            flush_bytes: 16,
            ..Default::default()
        },
        LimitAction::Truncated,
    );
    let mut out = g.push_chunk(
        Channel::AgentMessage,
        "-----BEGIN PRIVATE KEY-----\nSECRETBODY\n-----END PRIV",
        0,
        &red(),
    );
    out.extend(g.push_chunk(Channel::AgentMessage, "ATE KEY-----\nvisible", 1, &red()));
    out.extend(g.end_turn(&red()));
    let all = texts(&out);
    assert!(!all.contains("SECRETBODY"));
    assert!(all.contains("visible"));
}

#[test]
fn unterminated_key_is_dropped_until_turn_end_then_resets() {
    let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
    let mut out = g.push_chunk(
        Channel::AgentMessage,
        "-----BEGIN OPENSSH PRIVATE KEY-----\nKEYBODY",
        0,
        &red(),
    );
    out.extend(g.push_chunk(Channel::AgentMessage, "MOREBODY", 1, &red()));
    out.extend(g.end_turn(&red()));
    assert!(!texts(&out).contains("BODY"));
    let mut out2 = g.push_chunk(Channel::AgentMessage, "fresh turn", 0, &red());
    out2.extend(g.end_turn(&red()));
    assert_eq!(texts(&out2), "fresh turn");
}

#[test]
fn a_marker_is_never_split_across_deltas() {
    let tok = format!("ghp_{}", "0".repeat(36));
    let mut g = gov(
        OutputLimits {
            carry_chars: 10,
            flush_bytes: 1,
            ..Default::default()
        },
        LimitAction::Truncated,
    );
    let mut out = g.push_chunk(
        Channel::AgentMessage,
        &format!("{}{} tail text", "p".repeat(50), tok),
        0,
        &red(),
    );
    out.extend(g.end_turn(&red()));
    for o in &out {
        if let GovernorOutput::Delta { text, .. } = o {
            assert_eq!(text.matches('[').count(), text.matches(']').count());
        }
    }
    assert!(texts(&out).contains("[REDACTED:github_token]"));
}
