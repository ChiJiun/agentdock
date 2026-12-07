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
fn secret_shape_split_fixtures_count_exercised_preconditions() {
    let mut exercised: std::collections::BTreeMap<&'static str, usize> =
        std::collections::BTreeMap::new();
    let mut total_cases = 0usize;

    for (name, secret, token) in secrets() {
        let token_start = secret.find(&token).expect("fixture token is in secret");
        for split in [
            token_start + 1,
            token_start + token.len() / 2,
            token_start + token.len() - 1,
        ] {
            let (a, b) = split_at_char(&secret, split);
            let combined = format!("lead {a}{b} tail");
            assert!(
                combined.contains(&token),
                "{name} split {split}: precondition token missing"
            );
            assert!(
                !a.contains(&token) && !b.contains(&token),
                "{name} split {split}: token was not actually split"
            );

            let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
            let mut out = g.push_chunk(Channel::AgentMessage, &format!("lead {a}"), 0, &red());
            out.extend(g.tick(200, &red()));
            out.extend(g.push_chunk(Channel::AgentMessage, &format!("{b} tail"), 300, &red()));
            out.extend(g.end_turn(&red()));

            let all = texts(&out);
            assert_no_window(&all, &token, &format!("{name} split {split}"));
            assert!(
                all.contains("[REDACTED:"),
                "{name} split {split}: no redaction marker in {all:?}"
            );
            *exercised.entry(name).or_default() += 1;
            total_cases += 1;
        }
    }

    assert_eq!(total_cases, secrets().len() * 3);
    for (name, _, _) in secrets() {
        assert_eq!(
            exercised.get(name).copied().unwrap_or_default(),
            3,
            "{name} split fixtures were not all exercised: {exercised:?}"
        );
    }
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
            dropped_bytes: 1256
        }
    ));
    assert!(texts(&out).len() <= 1000);
    assert_eq!(texts(&out).len(), 1000 - 256);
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
            dropped_bytes: 2256,
            ..
        }
    ));
    g.push_chunk(Channel::AgentMessage, &"z".repeat(500), 1, &red());
    assert_eq!(g.dropped_bytes(), 2756);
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
    assert_eq!(t.chars().count(), 333 - 256);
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

// ----- Regression tests for the review of 4484cde (B1, B2 and follow-ups) -----

/// (name, full secret text, the part that must never show up: 8-character windows of it).
fn secrets() -> Vec<(&'static str, String, String)> {
    let sk = format!("sk-ant-api03-{}", "Ab1".repeat(30));
    let pat = format!("github_pat_{}", "A1b2C3d4E5".repeat(8));
    let bearer_tok = "FAKEtok12345678SECRETTAILXYZ0123456789".to_string();
    // Built from parts so that the source file holds no literal token shape (push protection).
    let slack = format!(
        "{}-1234567890-FAKESLACKTAILabcdefghijklmnop",
        ["xo", "xb"].concat()
    );
    vec![
        ("sk", sk.clone(), sk),
        ("github_pat", pat.clone(), pat),
        ("bearer", format!("Bearer {bearer_tok}"), bearer_tok),
        ("slack", slack.clone(), slack),
    ]
}

fn assert_no_window(all: &str, token: &str, what: &str) {
    let chars: Vec<char> = token.chars().collect();
    for w in chars.windows(8) {
        let s: String = w.iter().collect();
        assert!(!all.contains(&s), "{what}: leaked {s:?} in {all:?}");
    }
}

fn split_at_char(s: &str, n: usize) -> (&str, &str) {
    let i = s.char_indices().nth(n).map_or(s.len(), |(i, _)| i);
    s.split_at(i)
}

#[test]
fn b1_secret_cut_at_flush_points_never_leaks() {
    for (name, secret, token) in secrets() {
        let (a, b) = split_at_char(&secret, 40.min(secret.len() - 1));
        // 1. coalescing window (no flush before the end)
        let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
        let mut out = g.push_chunk(Channel::AgentMessage, "hello ", 0, &red());
        out.extend(g.push_chunk(Channel::AgentMessage, a, 100, &red()));
        out.extend(g.push_chunk(Channel::AgentMessage, b, 110, &red()));
        out.extend(g.end_turn(&red()));
        assert_no_window(&texts(&out), &token, &format!("{name}/interval"));
        assert!(texts(&out).contains("[REDACTED:"), "{name}/interval");

        // 2. tick flush between the halves
        let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
        let mut out = g.push_chunk(Channel::AgentMessage, a, 0, &red());
        out.extend(g.tick(100, &red()));
        out.extend(g.push_chunk(Channel::AgentMessage, b, 120, &red()));
        out.extend(g.end_turn(&red()));
        assert_no_window(&texts(&out), &token, &format!("{name}/tick"));

        // 3. one big chunk, secret starts before a segment boundary (and other offsets)
        for pad in [32_738usize, 8_192 - 30, 8_192 - 1, 100] {
            let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
            let input = format!("{} {} end", "a".repeat(pad), secret);
            let mut out = g.push_chunk(Channel::AgentMessage, &input, 0, &red());
            out.extend(g.end_turn(&red()));
            let all = texts(&out);
            assert_no_window(&all, &token, &format!("{name}/segment pad {pad}"));
            assert!(all.ends_with(" end"), "{name}/segment pad {pad}");
            assert!(all.starts_with(&"a".repeat(pad)), "{name}/segment");
        }

        // 4. flush_bytes tiny: every push flushes
        let mut g = gov(
            OutputLimits {
                flush_bytes: 1,
                ..Default::default()
            },
            LimitAction::Truncated,
        );
        let mut out = vec![];
        for (i, ch) in format!("zzz {secret} yyy").chars().enumerate() {
            out.extend(g.push_chunk(Channel::AgentMessage, &ch.to_string(), i as u64, &red()));
        }
        out.extend(g.end_turn(&red()));
        assert_no_window(&texts(&out), &token, &format!("{name}/char by char"));
    }
}

#[test]
fn b2_cap_inside_a_secret_removes_the_whole_secret() {
    let known = "FAKEKNOWNSECRETVALUE";
    let r = Redactor::new(&[known.to_string()], &[]);
    let mut g = gov(
        OutputLimits {
            max_turn_bytes: 20,
            ..Default::default()
        },
        LimitAction::Truncated,
    );
    let mut out = g.push_chunk(
        Channel::AgentMessage,
        "0123456789FAKEKNOWNSECRETVALUE tail",
        0,
        &r,
    );
    out.extend(g.end_turn(&r));
    assert!(!texts(&out).contains("FAKE"));

    for (name, secret, token) in secrets() {
        for cap in [25usize, 30, 40, 60] {
            let mut g = gov(
                OutputLimits {
                    max_turn_bytes: cap,
                    ..Default::default()
                },
                LimitAction::Truncated,
            );
            let mut out =
                g.push_chunk(Channel::AgentMessage, &format!("hello {secret}"), 0, &red());
            out.extend(g.end_turn(&red()));
            assert_no_window(&texts(&out), &token, &format!("{name}/cap {cap}"));
        }
        // text before the cut still comes out, the secret does not
        let mut g = gov(
            OutputLimits {
                max_turn_bytes: 950,
                ..Default::default()
            },
            LimitAction::Truncated,
        );
        let mut out = g.push_chunk(
            Channel::AgentMessage,
            &format!("{} {secret}", "z".repeat(900)),
            0,
            &red(),
        );
        out.extend(g.end_turn(&red()));
        assert_no_window(&texts(&out), &token, &format!("{name}/cap 950"));
        assert!(texts(&out).starts_with("zzzz"));
    }
}

#[test]
fn long_marker_expansion_is_not_truncated_and_stays_within_schema() {
    // 9 chars become ~30: well over 3x.
    let n = 30_000 / 9 + 1;
    let input = "cookie=x\n".repeat(n);
    let mut g = gov(
        OutputLimits {
            flush_bytes: 1024 * 1024,
            ..Default::default()
        },
        LimitAction::Truncated,
    );
    let mut out = g.push_chunk(Channel::AgentMessage, &input, 0, &red());
    out.extend(g.end_turn(&red()));
    for o in &out {
        if let GovernorOutput::Delta { text, .. } = o {
            assert!(text.chars().count() <= 65_536);
        }
    }
    let all = texts(&out);
    assert!(!all.contains("truncated"));
    assert_eq!(all.matches("cookie=[REDACTED:auth_header]").count(), n);
}

#[test]
fn applied_reflects_only_the_text_of_each_delta() {
    let r = Redactor::new(&[], &[std::path::PathBuf::from("/home/alice")]);
    let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
    g.push_chunk(
        Channel::AgentMessage,
        &format!("{} /home/alice/file", "x".repeat(500)),
        0,
        &r,
    );
    let first = g.tick(100, &r);
    let last = g.end_turn(&r);
    assert!(texts(&first).starts_with("xxx") && !texts(&first).contains('~'));
    match &first[0] {
        GovernorOutput::Delta { applied, .. } => assert!(applied.is_empty(), "{applied:?}"),
        other => panic!("{other:?}"),
    }
    assert!(texts(&last).ends_with("~/file"));
    match &last[0] {
        GovernorOutput::Delta { applied, .. } => {
            assert!(applied.contains(&RedactionRule::HomePath), "{applied:?}")
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn dropped_bytes_stays_readable_after_end_turn_until_next_turn() {
    let mut g = gov(
        OutputLimits {
            max_turn_bytes: 100,
            ..Default::default()
        },
        LimitAction::Truncated,
    );
    g.push_chunk(Channel::AgentMessage, &"a".repeat(300), 0, &red());
    // 200 beyond the cap + the 100 admitted characters (all within the discarded tail).
    assert_eq!(g.dropped_bytes(), 300);
    g.end_turn(&red());
    assert_eq!(g.dropped_bytes(), 300);
    g.push_chunk(Channel::AgentMessage, "b", 0, &red());
    assert_eq!(g.dropped_bytes(), 0);
}

// ----- Round 3: fail closed when no safe cut exists -----

const COOKIE_SECRET: &str = "FAKECOOKIESECRET0123456789";
const ARRAY_SECRET: &str = "FAKEARRAYELEMNNNNx";

fn value_of(len: usize) -> String {
    let mut v = String::new();
    let mut i = 0;
    while v.len() < len {
        v.push_str(&format!("c{i}=v{i}; "));
        i += 1;
    }
    v.truncate(len);
    v
}

fn has_truncated(out: &[GovernorOutput]) -> bool {
    out.iter().any(|o| match o {
        GovernorOutput::Delta { applied, .. } => applied.contains(&RedactionRule::Truncated),
        _ => false,
    })
}

/// Runs `chunks` through a governor, ends the message with `before_other_event`, sends a
/// "resumed" message and ends the turn. Returns the output, the dropped bytes, and whether the
/// channel was in the dropping state before the boundary.
fn run_chunks(chunks: &[(String, u64)]) -> (Vec<GovernorOutput>, u64, bool) {
    let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
    let mut out = vec![];
    for (c, now) in chunks {
        out.extend(g.push_chunk(Channel::AgentMessage, c, *now, &red()));
    }
    let was_dropping = g.is_dropping(Channel::AgentMessage);
    out.extend(g.before_other_event(1_000_000, &red()));
    assert!(!g.is_dropping(Channel::AgentMessage), "boundary ends it");
    let dropped = g.dropped_bytes();
    out.extend(g.push_chunk(Channel::AgentMessage, "resumed", 1_000_001, &red()));
    out.extend(g.end_turn(&red()));
    (out, dropped, was_dropping)
}

#[test]
fn long_header_value_fails_closed_single_chunk() {
    for head in ["Cookie: ", "Authorization: Bearer ", "Set-Cookie: "] {
        for len in [4300usize, 8300, 16_500] {
            for pad in [0usize, 100, 4000, 6000, 8000] {
                let input = format!(
                    "{}\n{head}{}{COOKIE_SECRET}\nafter\n",
                    "p".repeat(pad),
                    value_of(len)
                );
                let (out, dropped, was_dropping) = run_chunks(&[(input.clone(), 0)]);
                let all = texts(&out);
                let what = format!("{head:?} len {len} pad {pad}");
                assert_no_window(&all, COOKIE_SECRET, &what);
                assert!(all.ends_with("resumed"), "{what}: text resumes");
                // The line start is in the first half of the first segment and the line goes
                // past its end: no safe cut exists there.
                if pad <= 4000 && pad + 1 + head.len() + len > 8192 {
                    assert!(dropped > 0, "{what}: dropped_bytes");
                    assert!(has_truncated(&out), "{what}: Truncated");
                    // (the state starts and ends inside the one flush of end of message here)
                    let _ = was_dropping;
                }
            }
        }
    }
}

#[test]
fn long_header_value_fails_closed_when_streamed() {
    for (head, len) in [("Cookie: ", 4200usize), ("Authorization: Bearer ", 9000)] {
        let input = format!("lead\n{head}{}{COOKIE_SECRET}\nafter\n", value_of(len));
        let chunks: Vec<(String, u64)> = input
            .as_bytes()
            .chunks(8)
            .enumerate()
            .map(|(i, c)| (String::from_utf8_lossy(c).into_owned(), i as u64 * 20))
            .collect();
        let (out, dropped, was_dropping) = run_chunks(&chunks);
        let all = texts(&out);
        assert_no_window(&all, COOKIE_SECRET, head);
        assert!(dropped > 0, "{head}: dropped_bytes");
        assert!(has_truncated(&out), "{head}: Truncated");
        assert!(was_dropping, "{head}: is_dropping");
        assert!(all.contains("lead") && all.ends_with("resumed"), "{head}");
    }
}

#[test]
fn long_structured_values_fail_closed() {
    let array_lines: String = (0..500)
        .map(|n| format!("'k{n}={ARRAY_SECRET}',\n"))
        .collect();
    let toml_lines: String = (0..500)
        .map(|n| format!("  \"k{n}={ARRAY_SECRET}\",\n"))
        .collect();
    let json_one_line = format!(
        "{{\"Cookie\": [{}]}}",
        (0..500)
            .map(|n| format!("\"k{n}={ARRAY_SECRET}\""))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let json_pretty = format!(
        "{{\n  \"Cookie\": [\n{}  ]\n}}",
        (0..500)
            .map(|n| format!("    \"k{n}={ARRAY_SECRET}\",\n"))
            .collect::<String>()
    );
    let cases = [
        (
            "python dict",
            format!("cfg = {{\n  'Cookie': [\n{array_lines}]\n}}\nafter\n"),
        ),
        ("toml", format!("Cookie = [\n{toml_lines}]\nafter\n")),
        ("json one line", format!("{json_one_line}\nafter\n")),
        ("json pretty", format!("{json_pretty}\nafter\n")),
        // never closed: everything to the end of the message is dropped, nothing leaks
        (
            "unclosed",
            format!("cfg = {{\n  'Cookie': [\n{array_lines}"),
        ),
    ];
    for (name, input) in cases {
        for streamed in [false, true] {
            let chunks: Vec<(String, u64)> = if streamed {
                input
                    .as_bytes()
                    .chunks(50)
                    .enumerate()
                    .map(|(i, c)| (String::from_utf8_lossy(c).into_owned(), i as u64 * 30))
                    .collect()
            } else {
                vec![(input.clone(), 0)]
            };
            let (out, dropped, was_dropping) = run_chunks(&chunks);
            let all = texts(&out);
            let what = format!("{name} streamed={streamed}");
            assert_no_window(&all, ARRAY_SECRET, &what);
            assert!(dropped > 0, "{what}: dropped_bytes");
            assert!(has_truncated(&out), "{what}: Truncated");
            if streamed {
                assert!(was_dropping, "{what}: is_dropping");
            }
            assert!(all.ends_with("resumed"), "{what}: text resumes");
        }
    }
}

#[test]
fn dropping_state_ends_on_other_event_channel_change_and_end_turn() {
    let long = format!("Cookie: {}", value_of(9000));
    // other event
    let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
    let mut out = g.push_chunk(Channel::AgentMessage, &long, 0, &red());
    out.extend(g.before_other_event(1, &red()));
    out.extend(g.push_chunk(Channel::AgentMessage, "next message", 2, &red()));
    out.extend(g.end_turn(&red()));
    assert!(texts(&out).ends_with("next message"));
    // channel change
    let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
    let mut out = g.push_chunk(Channel::AgentMessage, &long, 0, &red());
    out.extend(g.push_chunk(Channel::AgentThought, "thinking", 1, &red()));
    out.extend(g.push_chunk(Channel::AgentMessage, "back again", 2, &red()));
    out.extend(g.end_turn(&red()));
    assert!(texts(&out).contains("thinking") && texts(&out).ends_with("back again"));
    // end of turn, then a clean new turn
    let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
    g.push_chunk(Channel::AgentMessage, &long, 0, &red());
    g.end_turn(&red());
    let mut out = g.push_chunk(Channel::AgentMessage, "new turn", 0, &red());
    out.extend(g.end_turn(&red()));
    assert_eq!(texts(&out), "new turn");
}

#[test]
fn private_key_body_is_counted_as_dropped() {
    let mut g = gov(
        OutputLimits {
            flush_bytes: 64,
            ..Default::default()
        },
        LimitAction::Truncated,
    );
    g.push_chunk(
        Channel::AgentMessage,
        &format!("-----BEGIN RSA PRIVATE KEY-----\n{}", "A".repeat(80)),
        0,
        &red(),
    );
    g.push_chunk(Channel::AgentMessage, &"B".repeat(400), 1, &red());
    g.push_chunk(
        Channel::AgentMessage,
        "\n-----END RSA PRIVATE KEY-----\nafter",
        2,
        &red(),
    );
    g.end_turn(&red());
    assert!(g.dropped_bytes() >= 400, "{}", g.dropped_bytes());
}

#[test]
fn degenerate_limits_do_not_panic_or_leak() {
    // carry_chars == 0: flushes everything; the secret is whole inside one chunk.
    let mut g = gov(
        OutputLimits {
            carry_chars: 0,
            flush_bytes: 1,
            ..Default::default()
        },
        LimitAction::Truncated,
    );
    let tok = format!("ghp_{}", "0".repeat(36));
    let mut out = g.push_chunk(Channel::AgentMessage, &format!("a {tok} b"), 0, &red());
    out.extend(g.end_turn(&red()));
    assert_no_window(&texts(&out), &tok, "carry 0");

    // carry_chars far above the clamp: behaves like the maximum.
    let mut g = gov(
        OutputLimits {
            carry_chars: usize::MAX,
            flush_bytes: 1,
            ..Default::default()
        },
        LimitAction::Truncated,
    );
    let mut out = g.push_chunk(Channel::AgentMessage, &"x".repeat(20_000), 0, &red());
    out.extend(g.end_turn(&red()));
    assert_eq!(texts(&out).len(), 20_000);

    // max_turn_events == 0: the first event or delta fires the limit once.
    let mut g = gov(
        OutputLimits {
            max_turn_events: 0,
            ..Default::default()
        },
        LimitAction::Truncated,
    );
    let mut out = g.push_chunk(Channel::AgentMessage, "abc", 0, &red());
    out.extend(g.end_turn(&red()));
    assert_eq!(texts(&out), "");
    assert_eq!(limited(&out).len(), 1);
    let out = g.before_other_event(0, &red());
    assert_eq!(limited(&out).len(), 1);
}

// ----- Round 4: drop to the message boundary (inputs from the round 3 review) -----

fn chunked(input: &str, size: usize, step_ms: u64) -> Vec<(String, u64)> {
    input
        .as_bytes()
        .chunks(size)
        .enumerate()
        .map(|(i, c)| (String::from_utf8_lossy(c).into_owned(), i as u64 * step_ms))
        .collect()
}

fn assert_closed(input: &str, secrets: &[&str], what: &str) {
    for (mode, chunks) in [
        ("single", vec![(input.to_string(), 0u64)]),
        ("8 bytes / 20 ms", chunked(input, 8, 20)),
        ("64 bytes / 20 ms", chunked(input, 64, 20)),
    ] {
        let (out, dropped, was_dropping) = run_chunks(&chunks);
        let all = texts(&out);
        let what = format!("{what} [{mode}]");
        for secret in secrets {
            assert_no_window(&all, secret, &what);
        }
        assert!(dropped > 0, "{what}: dropped_bytes");
        assert!(has_truncated(&out), "{what}: Truncated");
        assert!(was_dropping, "{what}: is_dropping");
        assert!(
            all.ends_with("resumed"),
            "{what}: resumes after the boundary"
        );
    }
}

fn elements(n: usize, note_every: Option<usize>) -> String {
    let mut s = String::new();
    for i in 0..n {
        s.push_str(&format!(
            "    'k{i}=FAKEARRAYELEM{i:04}x',
"
        ));
        if note_every.is_some_and(|k| (i + 1) % k == 0) {
            s.push_str(
                "    \"'Cookie': note\",
",
            );
        }
    }
    s
}

#[test]
fn r4_array_after_other_headers_is_dropped_to_the_boundary() {
    let secrets: Vec<String> = (0..800).map(|i| format!("FAKEARRAYELEM{i:04}x")).collect();
    let refs: Vec<&str> = secrets.iter().step_by(37).map(String::as_str).collect();
    let body = elements(800, None);
    for lead in [
        "x = 1
auth Bearer abcdefghijklmnop; 'Cookie': [
"
        .to_string(),
        format!(
            "x = 1
key sk-ant-{} 'Cookie': [
",
            "A".repeat(28)
        ),
    ] {
        let input = format!(
            "{lead}{body}  ]
after
"
        );
        assert_closed(&input, &refs, "b1a");
    }
}

#[test]
fn r4_array_with_decoy_cookie_notes_is_dropped_to_the_boundary() {
    let secrets: Vec<String> = (0..800).map(|i| format!("FAKEARRAYELEM{i:04}x")).collect();
    let refs: Vec<&str> = secrets.iter().step_by(37).map(String::as_str).collect();
    let input = format!(
        "h = {{
  'Cookie': [
{}  ]
}}
after
",
        elements(800, Some(10))
    );
    assert_closed(&input, &refs, "b1b");
}

#[test]
fn r4_quote_confusion_does_not_end_the_dropping_early() {
    let y = "y".repeat(20_000);
    let reset = format!(
        "Cookie: [ 'x{y}
 ' ]
  'FAKERESETMODESECRET0123',
]
after
"
    );
    assert_closed(&reset, &["FAKERESETMODESECRET0123"], "b2 reset");
    let escape = format!(
        "Cookie: [ {y} \\\" ] \\\" 
  'FAKEESCAPEMODESECRET0123',
]
after
"
    );
    assert_closed(&escape, &["FAKEESCAPEMODESECRET0123"], "b2 escape");
}

#[test]
fn r4_dropping_state_is_visible_and_ends_at_every_boundary() {
    let long = format!("Cookie: {}", value_of(9000));
    for boundary in ["event", "channel", "end_turn"] {
        let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
        let mut out = g.push_chunk(Channel::AgentMessage, &long, 0, &red());
        out.extend(g.tick(500, &red()));
        assert!(g.is_dropping(Channel::AgentMessage), "{boundary}");
        assert!(!g.is_dropping(Channel::AgentThought), "{boundary}");
        // more text of the same message is dropped, and counted
        let before = g.dropped_bytes();
        out.extend(g.push_chunk(Channel::AgentMessage, "more of it", 501, &red()));
        assert_eq!(g.dropped_bytes(), before + 10, "{boundary}");
        match boundary {
            "event" => {
                out.extend(g.before_other_event(502, &red()));
                out.extend(g.push_chunk(Channel::AgentMessage, "fresh", 503, &red()));
            }
            "channel" => {
                out.extend(g.push_chunk(Channel::AgentThought, "other", 502, &red()));
                assert!(!g.is_dropping(Channel::AgentMessage), "{boundary}");
                out.extend(g.push_chunk(Channel::AgentMessage, "fresh", 503, &red()));
            }
            _ => {
                out.extend(g.end_turn(&red()));
                assert!(!g.is_dropping(Channel::AgentMessage), "{boundary}");
                out.extend(g.push_chunk(Channel::AgentMessage, "fresh", 503, &red()));
            }
        }
        out.extend(g.end_turn(&red()));
        assert!(texts(&out).ends_with("fresh"), "{boundary}");
        assert!(!texts(&out).contains("more of it"), "{boundary}");
    }
}

// ----- Round 5: a short secret behind a long match (front half at the end of the window) -----

fn has_suppressed(out: &[GovernorOutput]) -> bool {
    out.iter()
        .any(|o| matches!(o, GovernorOutput::Suppressed { .. }))
}

fn long_tokens() -> Vec<(&'static str, String)> {
    vec![
        ("bearer", format!("Bearer {}", "T".repeat(5000))),
        ("ghp", format!("Bearer ghp_{}", "0".repeat(5000))),
        ("sk", format!("Bearer sk-{}", "z".repeat(5000))),
    ]
}

/// (name, secret, length of the front half that no rule recognizes yet)
fn short_secrets() -> Vec<(&'static str, String, usize)> {
    let pat = format!("{}_{}", ["git", "hub_pat"].concat(), "A1b2C3d4E5".repeat(4));
    let akia = format!("AKIA{}", "IOSFODNN7EXAMPLE");
    vec![
        ("ant", format!("sk-ant-{}", "Q".repeat(40)), 19),
        ("pat", pat, 11 + 21),
        ("akia", akia, 4 + 15),
    ]
}

fn assert_hidden(out: &[GovernorOutput], dropped: u64, secret: &str, what: &str) {
    assert_ne!(
        red().redact_text(secret).value,
        secret,
        "{what}: a real secret"
    );
    assert_no_window(&texts(out), secret, what);
    assert!(dropped > 0, "{what}: dropped_bytes");
    assert!(has_suppressed(out), "{what}: Suppressed");
}

#[test]
fn r5_short_secret_after_a_long_token_with_tick_flush() {
    for (tname, long) in long_tokens() {
        for (sname, secret, k) in short_secrets() {
            let (a, b) = secret.split_at(k);
            let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
            let mut out = g.push_chunk(
                Channel::AgentMessage,
                &format!("lead {long} {a}"),
                0,
                &red(),
            );
            out.extend(g.tick(200, &red()));
            out.extend(g.push_chunk(Channel::AgentMessage, &format!("{b} tail\n"), 300, &red()));
            out.extend(g.end_turn(&red()));
            let what = format!("{tname}/{sname}/tick");
            assert_hidden(&out, g.dropped_bytes(), &secret, &what);
        }
    }
}

#[test]
fn r5_short_secret_after_a_long_token_at_the_segment_boundary() {
    for (sname, secret, k) in short_secrets() {
        let (a, b) = secret.split_at(k);
        // The first segment (8192 characters) ends right after the front half.
        let fill = 8192 - "lead Bearer ".len() - 1 - k;
        let input = format!(
            "lead Bearer {} {a}{b} tail\n{}",
            "T".repeat(fill),
            "w ".repeat(5000)
        );
        let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
        let mut out = g.push_chunk(Channel::AgentMessage, &input, 0, &red());
        out.extend(g.end_turn(&red()));
        let what = format!("{sname}/segment");
        assert_hidden(&out, g.dropped_bytes(), &secret, &what);
    }
}

#[test]
fn r5_short_secret_after_a_long_token_when_streamed() {
    for (sname, secret, k) in short_secrets() {
        let (a, b) = secret.split_at(k);
        let mut chunks = chunked(&format!("lead Bearer {}", "T".repeat(3990)), 10, 20);
        let t = chunks.len() as u64 * 20;
        chunks.push((format!("{} {a}", "T".repeat(4100)), t));
        let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
        let mut out = vec![];
        for (c, now) in &chunks {
            out.extend(g.push_chunk(Channel::AgentMessage, c, *now, &red()));
        }
        out.extend(g.tick(t + 200, &red()));
        out.extend(g.push_chunk(Channel::AgentMessage, b, t + 300, &red()));
        out.extend(g.end_turn(&red()));
        let what = format!("{sname}/streamed");
        assert_hidden(&out, g.dropped_bytes(), &secret, &what);
    }
}

#[test]
fn fuzz_long_token_then_short_secret_aligned_with_the_flush() {
    let mut rng = Rng(0xD1B5_4A32_D192_ED03);
    let secrets = short_secrets();
    let longs = ["Bearer T", "Bearer ghp_0", "Bearer sk-z", "Cookie: c"];
    for case in 0..150 {
        let (sname, secret, _) = &secrets[rng.below(secrets.len() as u64) as usize];
        let k = 1 + rng.below(secret.len() as u64 - 1) as usize;
        let (a, b) = secret.split_at(k);
        let long = longs[rng.below(longs.len() as u64) as usize];
        let (head, unit) = long.split_at(long.len() - 1);
        let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
        let mut out = vec![];
        match rng.below(3) {
            0 => {
                // single chunk, the first segment ends inside the secret
                let fill = 8192 - "lead ".len() - head.len() - 1 - k;
                let input = format!(
                    "lead {head}{} {a}{b} tail\n{}",
                    unit.repeat(fill),
                    "w ".repeat(2000)
                );
                out.extend(g.push_chunk(Channel::AgentMessage, &input, 0, &red()));
            }
            1 => {
                let n = 5000 + rng.below(4000) as usize;
                let first = format!("lead {head}{} {a}", unit.repeat(n));
                out.extend(g.push_chunk(Channel::AgentMessage, &first, 0, &red()));
                out.extend(g.tick(200, &red()));
                let rest = format!("{b} tail\n");
                out.extend(g.push_chunk(Channel::AgentMessage, &rest, 300, &red()));
            }
            _ => {
                let n = 5000 + rng.below(4000) as usize;
                let first = format!("lead {head}{} {a}", unit.repeat(n));
                let mut t = 0;
                for (c, now) in chunked(&first, 10 + rng.below(40) as usize, 20) {
                    t = now;
                    out.extend(g.push_chunk(Channel::AgentMessage, &c, now, &red()));
                }
                out.extend(g.tick(t + 200, &red()));
                out.extend(g.push_chunk(Channel::AgentMessage, b, t + 300, &red()));
            }
        }
        out.extend(g.end_turn(&red()));
        let what = format!("fuzz5 case {case} {sname}");
        assert_no_window(&texts(&out), secret, &what);
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

#[test]
fn fuzz_random_chunks_never_leak_fake_secrets() {
    let mut all_secrets = secrets();
    let ghp = format!("ghp_{}", "0".repeat(36));
    all_secrets.push(("ghp", ghp.clone(), ghp));
    let ghp_long = format!("ghp_{}", "1".repeat(60));
    all_secrets.push(("ghp_long", ghp_long.clone(), ghp_long));
    let words = ["lorem", "ipsum", "dolor", "sit", "amet", "tool", "result"];
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for case in 0..250 {
        // Build text and remember the byte spans of secrets (ASCII only).
        let mut text = String::new();
        let mut spans: Vec<(usize, usize)> = vec![];
        let mut tokens: Vec<String> = vec![];
        let parts = 1 + rng.below(40);
        for _ in 0..parts {
            if rng.below(15) == 0 {
                // A long header line (4K..20K) with a secret somewhere inside; a flush may
                // interrupt it, which must fail closed. The line start is kept at a line start.
                if !text.ends_with('\n') {
                    text.push('\n');
                }
                let start = text.len();
                let len = 4000 + rng.below(16_000) as usize;
                let mut value = value_of(len);
                let at = rng.below(value.len() as u64 - 30) as usize;
                value.replace_range(at..at + COOKIE_SECRET.len(), COOKIE_SECRET);
                let head =
                    ["Cookie: ", "Authorization: Bearer ", "Set-Cookie: "][rng.below(3) as usize];
                text.push_str(head);
                text.push_str(&value);
                text.push('\n');
                spans.push((start, text.len()));
                tokens.push(COOKIE_SECRET.to_string());
            } else if rng.below(6) == 0 {
                let (_, full, token) = &all_secrets[rng.below(all_secrets.len() as u64) as usize];
                text.push(' ');
                let start = text.len();
                text.push_str(full);
                spans.push((start, text.len()));
                tokens.push(token.clone());
                text.push(' ');
            } else {
                for _ in 0..(1 + rng.below(60)) {
                    text.push_str(words[rng.below(words.len() as u64) as usize]);
                    text.push(if rng.below(10) == 0 { '\n' } else { ' ' });
                }
            }
        }
        let limits = OutputLimits {
            flush_bytes: [1usize, 16, 300, 16 * 1024][rng.below(4) as usize],
            carry_chars: [256usize, 256, 64][rng.below(3) as usize],
            ..Default::default()
        };
        let mut g = gov(limits, LimitAction::Truncated);
        let mut out = vec![];
        let mut now = 0u64;
        let mut pos = 0;
        while pos < text.len() {
            let len = (1 + rng.below(400) as usize).min(text.len() - pos);
            let chunk = &text[pos..pos + len];
            pos += len;
            now = match rng.below(8) {
                0 => now.saturating_sub(rng.below(50)),
                1 => now + 150,
                _ => now + rng.below(20),
            };
            out.extend(g.push_chunk(Channel::AgentMessage, chunk, now, &red()));
            if rng.below(4) == 0 {
                now += rng.below(150);
                out.extend(g.tick(now, &red()));
            }
            // An event between the halves of a secret splits two different messages, which the
            // module documents as a limit; only call it at boundaries outside a secret.
            let inside = spans.iter().any(|&(s, e)| pos > s && pos < e);
            if !inside && rng.below(5) == 0 {
                out.extend(g.before_other_event(now, &red()));
            }
        }
        out.extend(g.end_turn(&red()));
        let all = texts(&out);
        for token in &tokens {
            assert_no_window(&all, token, &format!("fuzz case {case}"));
        }
    }
}

#[test]
#[ignore = "perf measurement; run with: cargo test --release -p agentdock-core --test output_governor -- --ignored --nocapture"]
fn perf_scales_linearly() {
    let ghp = format!("ghp_{}", "0".repeat(36));
    let plain = format!(
        "{} {} {ghp}
",
        "lorem ipsum dolor sit amet ".repeat(30),
        "Authorization: Bearer FAKEtok12345678SECRET",
    );
    let unlimited = || {
        gov(
            OutputLimits {
                max_turn_bytes: usize::MAX,
                max_message_bytes: usize::MAX,
                max_turn_events: u32::MAX,
                ..Default::default()
            },
            LimitAction::Truncated,
        )
    };
    let report = |name: &str, mib: usize, last: &mut f64, secs: f64, deltas: usize| {
        println!(
            "{name} {mib} MiB: {secs:.3}s ({:.2}x previous), {deltas} deltas",
            if *last > 0.0 { secs / *last } else { 1.0 },
        );
        *last = secs;
    };
    // One big chunk.
    let kinds: [(&str, String, String); 3] = [
        ("plain text", String::new(), plain),
        (
            "one huge Cookie line",
            "Cookie: ".to_string(),
            "c0=v0; ".to_string(),
        ),
        (
            "unclosed [",
            "Cookie: [
"
            .to_string(),
            "x
"
            .to_string(),
        ),
    ];
    for (name, head, unit) in kinds {
        let mut last = 0.0f64;
        for mib in [1usize, 2, 4, 8] {
            let input = format!("{head}{}", unit.repeat(mib * 1024 * 1024 / unit.len()));
            let mut g = unlimited();
            let t = std::time::Instant::now();
            let mut out = g.push_chunk(Channel::AgentMessage, &input, 0, &red());
            out.extend(g.end_turn(&red()));
            assert!(!texts(&out).contains("ghp_0000"));
            report(name, mib, &mut last, t.elapsed().as_secs_f64(), out.len());
        }
    }
    // Entering and leaving the dropping state again and again.
    let mut last = 0.0f64;
    for mib in [1usize, 2, 4, 8] {
        let line = format!(
            "Cookie: {}
",
            value_of(6000)
        );
        let mut g = unlimited();
        let t = std::time::Instant::now();
        let mut out = vec![];
        for i in 0..(mib * 1024 * 1024 / line.len()) {
            out.extend(g.push_chunk(Channel::AgentMessage, &line, i as u64, &red()));
            out.extend(g.tick(i as u64 + 1000, &red()));
            out.extend(g.before_other_event(i as u64 + 1000, &red()));
        }
        out.extend(g.end_turn(&red()));
        report(
            "re-entering drop state",
            mib,
            &mut last,
            t.elapsed().as_secs_f64(),
            out.len(),
        );
    }
    // One byte per chunk, carry close to 4096 (open header lines of 3900 characters).
    let mut last = 0.0f64;
    for mib in [1usize, 2, 4, 8] {
        let line = format!(
            "Cookie: {}
",
            "c".repeat(3900)
        );
        let input = line.repeat(mib * 1024 * 1024 / line.len());
        let mut g = unlimited();
        let t = std::time::Instant::now();
        let mut out = vec![];
        let mut buf = [0u8; 4];
        for (i, ch) in input.chars().enumerate() {
            out.extend(g.push_chunk(
                Channel::AgentMessage,
                ch.encode_utf8(&mut buf),
                i as u64 / 8,
                &red(),
            ));
        }
        out.extend(g.end_turn(&red()));
        report(
            "1-byte chunks, carry ~4K",
            mib,
            &mut last,
            t.elapsed().as_secs_f64(),
            out.len(),
        );
    }
}

// ---- round 6: nested secrets in the fallback, per-kind Limited, Suppressed vs Limited ----

const INNER_KNOWN: &str = "KNOWNINNERSECRET01";

fn known_red() -> Redactor {
    Redactor::new(&[INNER_KNOWN.to_string()], &[])
}

#[test]
fn r6_outer_secret_with_inner_known_secret_never_leaks_from_the_fallback() {
    let mut rng = Rng(0x6A09_E667_F3BC_C908);
    let outers = [
        ("Bearer ab", "cdefghijkl"),
        ("Bearer abcdefghijkl", "mnopqrstu"),
        ("Bearer x-", "-yzyzyzyzyz"),
    ];
    for case in 0..40 {
        let (pre, post) = outers[rng.below(outers.len() as u64) as usize];
        let outer = format!("{pre}{INNER_KNOWN}{post}");
        // Precondition: the plain redactor masks the whole outer secret in one piece.
        assert_no_window(
            &known_red().redact_text(&outer).value,
            &outer,
            &format!("oracle {outer}"),
        );
        let n = 8000 + rng.below(1500) as usize;
        let input = format!(
            "lead Bearer T{} {outer} tail\n{}",
            "T".repeat(n),
            "w ".repeat(500)
        );
        let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
        let mut out = vec![];
        match rng.below(3) {
            0 => out.extend(g.push_chunk(Channel::AgentMessage, &input, 0, &known_red())),
            1 => {
                let at = input.find(pre).unwrap() + rng.below(outer.len() as u64) as usize;
                let (a, b) = input.split_at(at);
                out.extend(g.push_chunk(Channel::AgentMessage, a, 0, &known_red()));
                out.extend(g.tick(200, &known_red()));
                out.extend(g.push_chunk(Channel::AgentMessage, b, 300, &known_red()));
            }
            _ => {
                let mut t = 0;
                for (c, now) in chunked(&input, 16 + rng.below(48) as usize, 20) {
                    t = now;
                    out.extend(g.push_chunk(Channel::AgentMessage, &c, now, &known_red()));
                }
                out.extend(g.tick(t + 200, &known_red()));
            }
        }
        out.extend(g.end_turn(&known_red()));
        assert_no_window(&texts(&out), &outer, &format!("r6 case {case} {outer}"));
    }
}

#[test]
fn r6_literal_redacted_prefix_in_input_does_not_confuse_the_cut() {
    let outer = format!("Bearer ab{INNER_KNOWN}cdefghijkl");
    let input = format!(
        "lead [REDACTED: Bearer T{} {outer} tail\n",
        "T".repeat(9000)
    );
    for chunks in [vec![(input.clone(), 0u64)], chunked(&input, 32, 20)] {
        let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
        let mut out = vec![];
        for (c, now) in &chunks {
            out.extend(g.push_chunk(Channel::AgentMessage, c, *now, &known_red()));
        }
        out.extend(g.end_turn(&known_red()));
        assert_no_window(&texts(&out), &outer, "r6 literal prefix");
    }
}

#[test]
fn r6_fallback_applied_lists_only_markers_present_in_the_kept_text() {
    let input = format!("a Bearer T{} sk-tail0123456789abcdef x\n", "T".repeat(9000));
    let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
    let mut out = g.push_chunk(Channel::AgentMessage, &input, 0, &red());
    out.extend(g.end_turn(&red()));
    for o in &out {
        if let GovernorOutput::Delta { text, applied, .. } = o {
            for rule in applied {
                if *rule != RedactionRule::Truncated {
                    assert!(
                        text.contains(&format!("[REDACTED:{}]", rule.as_str())),
                        "{rule:?} listed without its marker in {text:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn r6_events_keep_counting_after_a_text_limit_and_each_kind_fires_once() {
    let mut g = gov(
        OutputLimits {
            max_message_bytes: 100,
            max_turn_events: 10,
            ..Default::default()
        },
        LimitAction::Truncated,
    );
    let mut out = g.push_chunk(Channel::AgentMessage, &"x".repeat(200), 0, &red());
    for _ in 0..1000 {
        out.extend(g.before_other_event(0, &red()));
    }
    out.extend(g.push_chunk(Channel::AgentMessage, &"y".repeat(200), 1, &red()));
    out.extend(g.end_turn(&red()));
    let kinds: Vec<LimitKind> = out
        .iter()
        .filter_map(|o| match o {
            GovernorOutput::Limited { limit, .. } => Some(*limit),
            _ => None,
        })
        .collect();
    let count = |k: LimitKind| kinds.iter().filter(|x| **x == k).count();
    assert_eq!(count(LimitKind::MaxMessageBytes), 1, "{kinds:?}");
    assert_eq!(count(LimitKind::MaxTurnEvents), 1, "{kinds:?}");
}

#[test]
fn r6_no_suppressed_when_a_limit_already_stopped_the_text() {
    let mut g = gov(
        OutputLimits {
            max_turn_events: 0,
            ..Default::default()
        },
        LimitAction::Truncated,
    );
    let mut out = g.before_other_event(0, &red());
    let long = format!("Cookie: {}", value_of(9000));
    out.extend(g.push_chunk(Channel::AgentMessage, &long, 1, &red()));
    out.extend(g.end_turn(&red()));
    assert!(out.iter().any(|o| matches!(
        o,
        GovernorOutput::Limited {
            limit: LimitKind::MaxTurnEvents,
            ..
        }
    )));
    assert!(
        !out.iter()
            .any(|o| matches!(o, GovernorOutput::Suppressed { .. })),
        "{out:?}"
    );
}

// ---- round 7: provable fallback cut; secrets that contain whitespace ----

const SPACED_KNOWN: &str = "correct horse battery staple";
const SPACED_HOME: &str = "C:\\Users\\Johnathan Smithers";

/// A long token that forces the fallback, then `secret` split at char index `cut`, flushed
/// between the halves. `mode` 0: tick between the halves; 1: single chunk; 2: streamed.
fn run_fallback_split(r: &Redactor, secret: &str, cut: usize, mode: u8, n: usize) -> String {
    let (a, b) = split_at_char(secret, cut);
    let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
    let mut out = vec![];
    let first = format!("lead Bearer {} {a}", "T".repeat(n));
    let rest = format!("{b} tail\n");
    match mode {
        0 => {
            out.extend(g.push_chunk(Channel::AgentMessage, &first, 0, r));
            out.extend(g.tick(200, r));
            out.extend(g.push_chunk(Channel::AgentMessage, &rest, 300, r));
        }
        1 => {
            let all = format!("{first}{rest}");
            out.extend(g.push_chunk(Channel::AgentMessage, &all, 0, r));
        }
        _ => {
            let mut t = 0;
            for (c, now) in chunked(&first, 40, 20) {
                t = now;
                out.extend(g.push_chunk(Channel::AgentMessage, &c, now, r));
            }
            out.extend(g.tick(t + 200, r));
            out.extend(g.push_chunk(Channel::AgentMessage, &rest, t + 300, r));
        }
    }
    out.extend(g.end_turn(r));
    texts(&out)
}

fn spaced_redactors() -> Vec<(&'static str, Redactor, String)> {
    let home = std::path::PathBuf::from(SPACED_HOME);
    vec![
        (
            "known with spaces",
            Redactor::new(&[SPACED_KNOWN.to_string()], &[]),
            SPACED_KNOWN.to_string(),
        ),
        (
            "home path with space",
            Redactor::new(&[], &[home]),
            format!("{SPACED_HOME}\\proj"),
        ),
        (
            "password then sk-",
            Redactor::new(&["MyDbPassw0rd!sk-0123456789abcdefghij".to_string()], &[]),
            "MyDbPassw0rd!sk-0123456789abcdefghij".to_string(),
        ),
        (
            "ghp_ with embedded AKIA",
            Redactor::new(
                &["ghp_AKIAIOSFODNN7EXAMPLEabcdefghijklmnop".to_string()],
                &[],
            ),
            "ghp_AKIAIOSFODNN7EXAMPLEabcdefghijklmnop".to_string(),
        ),
        (
            "github_pat_ known",
            Redactor::new(&["github_pat_11ABCDEFG0abcdefghijkl_xyz".to_string()], &[]),
            "github_pat_11ABCDEFG0abcdefghijkl_xyz".to_string(),
        ),
        (
            "multi-word password",
            Redactor::new(&["my pass phrase with spaces 42".to_string()], &[]),
            "my pass phrase with spaces 42".to_string(),
        ),
    ]
}

#[test]
fn r7_secrets_with_whitespace_never_leak_at_any_cut_of_the_fallback() {
    for (name, r, secret) in spaced_redactors() {
        let chars = secret.chars().count();
        for cut in 1..chars {
            for mode in 0..3u8 {
                let all = run_fallback_split(&r, &secret, cut, mode, 5000);
                assert_no_window(&all, &secret, &format!("r7 {name} cut={cut} mode={mode}"));
            }
        }
    }
}

#[test]
fn r7_fallback_enters_the_dropping_state_and_reports_it() {
    let r = Redactor::new(&[SPACED_KNOWN.to_string()], &[]);
    let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
    let first = format!("lead Bearer {} correct ho", "T".repeat(5000));
    let mut out = g.push_chunk(Channel::AgentMessage, &first, 0, &r);
    out.extend(g.tick(200, &r));
    assert!(g.is_dropping(Channel::AgentMessage));
    assert!(has_truncated(&out));
    assert!(out
        .iter()
        .any(|o| matches!(o, GovernorOutput::Suppressed { .. })));
    assert!(g.dropped_bytes() > 0);
}

#[test]
fn r7_fuzz_secrets_with_whitespace_across_modes_and_cuts() {
    let mut rng = Rng(0x3C6E_F372_FE94_F82B);
    let reds = spaced_redactors();
    for case in 0..60 {
        let (name, r, secret) = &reds[rng.below(reds.len() as u64) as usize];
        let chars = secret.chars().count() as u64;
        let cut = 1 + rng.below(chars - 1) as usize;
        let mode = rng.below(3) as u8;
        let n = 4300 + rng.below(6000) as usize;
        let all = run_fallback_split(r, secret, cut, mode, n);
        assert_no_window(&all, secret, &format!("r7 fuzz {case} {name} cut={cut}"));
    }
}

// ---- round 8: the newline last resort of `safe_cut` needs `carry_chars` characters after it ----

const NL_SECRET: &str = "PASSWORD_LINE_ONE\nPASSWORD_LINE_TWO";

fn nl_red() -> Redactor {
    Redactor::new(&[NL_SECRET.to_string()], &[])
}

fn nl_leads() -> [String; 2] {
    [
        format!("Cookie: {}\n", "v".repeat(5000)),
        format!("lead Bearer {} ", "T".repeat(5000)),
    ]
}

fn nl_run(lead: &str, cut: usize, mode: u8, limit_at_first: bool) -> String {
    let r = nl_red();
    let (a, b) = split_at_char(NL_SECRET, cut);
    let first = format!("{lead}{a}");
    let rest = format!("{b} done\n");
    let limits = if limit_at_first {
        OutputLimits {
            max_message_bytes: first.len(),
            ..Default::default()
        }
    } else {
        OutputLimits::default()
    };
    let mut g = gov(limits, LimitAction::Truncated);
    let mut out = vec![];
    match mode {
        0 => {
            out.extend(g.push_chunk(Channel::AgentMessage, &first, 0, &r));
            out.extend(g.tick(200, &r));
            out.extend(g.push_chunk(Channel::AgentMessage, &rest, 300, &r));
        }
        1 => {
            let all = format!("{first}{rest}");
            out.extend(g.push_chunk(Channel::AgentMessage, &all, 0, &r));
        }
        _ => {
            let all = format!("{first}{rest}");
            for (c, now) in chunked(&all, 37, 20) {
                out.extend(g.push_chunk(Channel::AgentMessage, &c, now, &r));
            }
        }
    }
    out.extend(g.end_turn(&r));
    texts(&out)
}

#[test]
fn r8_secret_with_newline_never_leaks_through_the_newline_last_resort() {
    for lead in &nl_leads() {
        for cut in 1..NL_SECRET.chars().count() {
            for mode in 0..3u8 {
                let all = nl_run(lead, cut, mode, false);
                assert_no_window(&all, NL_SECRET, &format!("r8 cut={cut} mode={mode}"));
            }
        }
    }
}

#[test]
fn r8_secret_with_newline_never_leaks_in_limit_mode() {
    for lead in &nl_leads() {
        for cut in 1..NL_SECRET.chars().count() {
            for mode in 0..3u8 {
                let all = nl_run(lead, cut, mode, true);
                assert_no_window(&all, NL_SECRET, &format!("r8 limit cut={cut} mode={mode}"));
            }
        }
    }
}

#[test]
fn r8_reviewer_repro_exact_inputs() {
    let r = nl_red();
    let mut g = gov(OutputLimits::default(), LimitAction::Truncated);
    let first = format!("Cookie: {}\nPASSWORD_LINE_ONE\nPASS", "v".repeat(5000));
    let mut out = g.push_chunk(Channel::AgentMessage, &first, 0, &r);
    out.extend(g.tick(200, &r));
    out.extend(g.push_chunk(Channel::AgentMessage, "WORD_LINE_TWO done\n", 300, &r));
    out.extend(g.end_turn(&r));
    assert_no_window(&texts(&out), NL_SECRET, "r8 repro");
}
