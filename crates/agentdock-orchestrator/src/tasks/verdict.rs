//! The reviewer's verdict block (P8-3b step 2): parsed from the agent text of one turn.
//!
//! The text is untrusted. Only a block whose start line is exactly
//! `<<<AGENTDOCK-VERDICT {nonce}>>>` counts, the nonce is this round's, and the turn ended
//! normally; every other shape is an error kind that P2-8c's `session.review_verdict_recorded`
//! can carry. A verdict never moves a task: only the user's T28 does.

use agentdock_acp::StopReason;
use agentdock_core::payload::session::{ReviewVerdict, ReviewVerdictError};
use serde::{Deserialize, Serialize};

/// The block's JSON may not be longer than this many bytes.
pub const VERDICT_MAX_BYTES: usize = 64 * 1024;
/// Findings of one kind in one verdict (the P2-8c count limit).
const MAX_FINDINGS: usize = 50;
const MAX_TITLE_CHARS: usize = 300;
const MAX_DETAIL_CHARS: usize = 4000;
const MAX_CATEGORY_CHARS: usize = 40;
const START_PREFIX: &str = "<<<AGENTDOCK-VERDICT ";
const END_PREFIX: &str = "<<<END-AGENTDOCK-VERDICT ";
const MARKER_SUFFIX: &str = ">>>";
const NONCE_LEN: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    /// At most 300 characters.
    pub title: String,
    /// `^[a-z_]{1,40}$`: the repair-round bookkeeping compares categories.
    pub category: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// At most 4000 characters.
    #[serde(default)]
    pub detail: String,
}

/// Unknown fields are ignored on purpose: a reviewer that adds one is not unparseable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    pub verdict: ReviewVerdict,
    pub blocking: Vec<Finding>,
    pub suggestions: Vec<Finding>,
}

/// 16 lowercase hex characters from the operating system's random source (one per review round).
pub fn new_nonce() -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(NONCE_LEN);
    // `write!` into a `String` cannot fail.
    let _ = write!(out, "{:016x}", rand::random::<u64>());
    out
}

fn is_nonce(s: &str) -> bool {
    s.len() == NONCE_LEN && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// One line of the text: its content without `\n` and one trailing `\r`, and where it starts
/// and ends in the text (`next` is the start of the following line).
struct Line<'a> {
    text: &'a str,
    start: usize,
    next: usize,
}

fn lines(text: &str) -> impl Iterator<Item = Line<'_>> {
    let mut start = 0;
    std::iter::from_fn(move || {
        if start > text.len() {
            return None;
        }
        let rest = &text[start..];
        let (raw, next) = match rest.find('\n') {
            Some(i) => (&rest[..i], start + i + 1),
            None if rest.is_empty() => return None,
            None => (rest, text.len() + 1),
        };
        let line = Line {
            text: raw.strip_suffix('\r').unwrap_or(raw),
            start,
            next,
        };
        start = next;
        Some(line)
    })
}

/// The nonce of a line that is a start marker of any nonce (the whole line, nothing else).
fn start_marker_nonce(line: &str) -> Option<&str> {
    let nonce = line
        .strip_prefix(START_PREFIX)?
        .strip_suffix(MARKER_SUFFIX)?;
    is_nonce(nonce).then_some(nonce)
}

fn category_ok(category: &str) -> bool {
    (1..=MAX_CATEGORY_CHARS).contains(&category.len())
        && category.bytes().all(|b| matches!(b, b'a'..=b'z' | b'_'))
}

fn finding_ok(f: &Finding) -> bool {
    f.title.chars().count() <= MAX_TITLE_CHARS
        && f.detail.chars().count() <= MAX_DETAIL_CHARS
        && category_ok(&f.category)
}

/// Parses `agent_text` (the agent message text of the reviewer's turn).
///
/// The order of the checks is part of the contract (a test pins each step):
/// 1. `stop` is not `EndTurn` → `TurnNotEnded`, whatever the text says.
/// 2. Blocks are counted by start marker of **any** nonce (an old block the reviewer quoted
///    counts): none → `NoBlock`; two or more → `MultipleBlocks`; one with another nonce →
///    `WrongNonce`; no matching end marker after it → `NoBlock`.
/// 3. The block's JSON over [`VERDICT_MAX_BYTES`] → `TooLarge`.
/// 4. JSON that does not parse, `"verdict": "unparseable"`, a category outside
///    `^[a-z_]{1,40}$`, a title over 300 or a detail over 4000 characters, or more than 50
///    findings of a kind → `BadJson`.
/// 5. `mergeable` with blocking findings, or `blocking` without any → `Inconsistent`.
///
/// `ReviewVerdictError::DenialLimit` is never returned: the caller writes it without parsing.
pub fn parse_verdict(
    agent_text: &str,
    nonce: &str,
    stop: StopReason,
) -> Result<Verdict, ReviewVerdictError> {
    if stop != StopReason::EndTurn {
        return Err(ReviewVerdictError::TurnNotEnded);
    }
    let mut starts = lines(agent_text).filter_map(|l| start_marker_nonce(l.text).map(|n| (l, n)));
    let Some((start, found)) = starts.next() else {
        return Err(ReviewVerdictError::NoBlock);
    };
    if starts.next().is_some() {
        return Err(ReviewVerdictError::MultipleBlocks);
    }
    if found != nonce {
        return Err(ReviewVerdictError::WrongNonce);
    }
    let end_line = format!("{END_PREFIX}{nonce}{MARKER_SUFFIX}");
    let Some(end) =
        lines(&agent_text[start.next.min(agent_text.len())..]).find(|l| l.text == end_line)
    else {
        return Err(ReviewVerdictError::NoBlock);
    };
    let body_start = start.next.min(agent_text.len());
    let body = &agent_text[body_start..body_start + end.start];
    if body.trim_end_matches(['\r', '\n']).len() > VERDICT_MAX_BYTES {
        return Err(ReviewVerdictError::TooLarge);
    }
    let verdict: Verdict = serde_json::from_str(body).map_err(|_| ReviewVerdictError::BadJson)?;
    if verdict.verdict == ReviewVerdict::Unparseable
        || verdict.blocking.len() > MAX_FINDINGS
        || verdict.suggestions.len() > MAX_FINDINGS
        || !verdict
            .blocking
            .iter()
            .chain(&verdict.suggestions)
            .all(finding_ok)
    {
        return Err(ReviewVerdictError::BadJson);
    }
    let blocking_items = !verdict.blocking.is_empty();
    match (verdict.verdict, blocking_items) {
        (ReviewVerdict::Mergeable, true) | (ReviewVerdict::Blocking, false) => {
            Err(ReviewVerdictError::Inconsistent)
        }
        _ => Ok(verdict),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    const N: &str = "0123456789abcdef";
    const OLD: &str = "fedcba9876543210";
    const OK: &str = r#"{"verdict":"mergeable","blocking":[],"suggestions":[]}"#;

    fn block(nonce: &str, json: &str) -> String {
        format!("<<<AGENTDOCK-VERDICT {nonce}>>>\n{json}\n<<<END-AGENTDOCK-VERDICT {nonce}>>>")
    }

    fn parse(text: &str) -> Result<Verdict, ReviewVerdictError> {
        parse_verdict(text, N, StopReason::EndTurn)
    }

    fn finding(category: &str) -> String {
        format!(r#"{{"title":"t","category":"{category}","detail":"d"}}"#)
    }

    fn blocking_json(findings: &str) -> String {
        format!(r#"{{"verdict":"blocking","blocking":[{findings}],"suggestions":[]}}"#)
    }

    #[test]
    fn parses_valid_block() {
        let text = format!(
            "I looked.\n{}\nThanks",
            block(
                N,
                r#"{"verdict":"blocking","blocking":[{"title":"Panic","category":"bug","file":"a.rs","line":3,"detail":"x","extra":1}],"suggestions":[{"title":"s","category":"style"}],"note":"ignored"}"#
            )
        );
        let v = parse(&text).unwrap();
        assert_eq!(v.verdict, ReviewVerdict::Blocking);
        assert_eq!(v.blocking.len(), 1);
        assert_eq!(v.blocking[0].file.as_deref(), Some("a.rs"));
        assert_eq!(v.blocking[0].line, Some(3));
        assert_eq!(v.suggestions[0].detail, "");
        assert_eq!(
            parse(&block(N, OK)).unwrap().verdict,
            ReviewVerdict::Mergeable
        );
    }

    #[test]
    fn missing_block() {
        for text in [
            "",
            "no block here",
            "<<<AGENTDOCK-VERDICT 0123456789abcdef>>>\n{}",
        ] {
            assert_eq!(parse(text), Err(ReviewVerdictError::NoBlock), "{text:?}");
        }
        // An end marker with another nonce does not close the block.
        let text = format!("<<<AGENTDOCK-VERDICT {N}>>>\n{OK}\n<<<END-AGENTDOCK-VERDICT {OLD}>>>");
        assert_eq!(parse(&text), Err(ReviewVerdictError::NoBlock));
    }

    #[test]
    fn two_blocks() {
        let text = format!("{}\n{}", block(N, OK), block(N, OK));
        assert_eq!(parse(&text), Err(ReviewVerdictError::MultipleBlocks));
    }

    #[test]
    fn wrong_nonce_rejected() {
        assert_eq!(parse(&block(OLD, OK)), Err(ReviewVerdictError::WrongNonce));
        // Also when it is the only block and the caller's nonce is not 16 hex characters.
        assert_eq!(
            parse_verdict(&block(N, OK), "short", StopReason::EndTurn),
            Err(ReviewVerdictError::WrongNonce)
        );
    }

    #[test]
    fn quoted_block_with_other_nonce_is_multiple() {
        // The reviewer quotes the previous round's block and then writes the real one.
        let text = format!(
            "Last time I wrote:\n{}\nNow:\n{}",
            block(OLD, OK),
            block(N, OK)
        );
        assert_eq!(parse(&text), Err(ReviewVerdictError::MultipleBlocks));
        // And with the real one first.
        let text = format!("{}\n{}", block(N, OK), block(OLD, OK));
        assert_eq!(parse(&text), Err(ReviewVerdictError::MultipleBlocks));
        // A quoted start marker without an end marker still counts as a block.
        let text = format!("<<<AGENTDOCK-VERDICT {OLD}>>>\n{}", block(N, OK));
        assert_eq!(parse(&text), Err(ReviewVerdictError::MultipleBlocks));
    }

    #[test]
    fn turn_not_ended() {
        for stop in [
            StopReason::MaxTokens,
            StopReason::MaxTurnRequests,
            StopReason::Refusal,
            StopReason::Cancelled,
        ] {
            // A perfectly good block does not rescue a turn that did not end normally.
            assert_eq!(
                parse_verdict(&block(N, OK), N, stop),
                Err(ReviewVerdictError::TurnNotEnded),
                "{stop:?}"
            );
        }
    }

    /// The check order is a contract: `TurnNotEnded` before any block check, and every block
    /// check before the next kind.
    #[test]
    fn checks_run_in_the_documented_order() {
        let cancelled = |text: &str| parse_verdict(text, N, StopReason::Cancelled);
        assert_eq!(cancelled(""), Err(ReviewVerdictError::TurnNotEnded));
        let two = format!("{}\n{}", block(N, OK), block(OLD, OK));
        assert_eq!(cancelled(&two), Err(ReviewVerdictError::TurnNotEnded));
        // Block count (any nonce) before the nonce check.
        assert_eq!(parse(&two), Err(ReviewVerdictError::MultipleBlocks));
        // Nonce before size, size before JSON, JSON before consistency.
        let big = "x".repeat(VERDICT_MAX_BYTES + 1);
        assert_eq!(
            parse(&block(OLD, &big)),
            Err(ReviewVerdictError::WrongNonce)
        );
        assert_eq!(parse(&block(N, &big)), Err(ReviewVerdictError::TooLarge));
        assert_eq!(parse(&block(N, "{")), Err(ReviewVerdictError::BadJson));
        assert_eq!(
            parse(&block(
                N,
                r#"{"verdict":"mergeable","blocking":[{"title":"t","category":"Bad"}],"suggestions":[]}"#
            )),
            Err(ReviewVerdictError::BadJson),
            "a bad category is BadJson even though the verdict is also inconsistent"
        );
    }

    #[test]
    fn inconsistent_verdict() {
        let mergeable_with_blocking = format!(
            r#"{{"verdict":"mergeable","blocking":[{}],"suggestions":[]}}"#,
            finding("bug")
        );
        assert_eq!(
            parse(&block(N, &mergeable_with_blocking)),
            Err(ReviewVerdictError::Inconsistent)
        );
        assert_eq!(
            parse(&block(
                N,
                r#"{"verdict":"blocking","blocking":[],"suggestions":[]}"#
            )),
            Err(ReviewVerdictError::Inconsistent)
        );
        // Suggestions alone do not make a mergeable verdict inconsistent.
        let ok = format!(
            r#"{{"verdict":"mergeable","blocking":[],"suggestions":[{}]}}"#,
            finding("style")
        );
        assert!(parse(&block(N, &ok)).is_ok());
    }

    #[test]
    fn oversized_and_bad_json() {
        let pad = |n: usize| {
            format!(
                r#"{{"verdict":"mergeable","blocking":[],"suggestions":[],"pad":"{}"}}"#,
                "x".repeat(n)
            )
        };
        let at_limit = pad(VERDICT_MAX_BYTES - pad(0).len());
        assert_eq!(at_limit.len(), VERDICT_MAX_BYTES);
        let one_over = pad(VERDICT_MAX_BYTES - pad(0).len() + 1);
        assert_eq!(
            parse(&block(N, &one_over)),
            Err(ReviewVerdictError::TooLarge)
        );
        assert!(
            parse(&block(N, &at_limit)).is_ok(),
            "at the limit still parses"
        );
        // 65 KiB of JSON.
        let big = format!(
            r#"{{"verdict":"mergeable","blocking":[],"suggestions":[],"pad":"{}"}}"#,
            "x".repeat(65 * 1024)
        );
        assert_eq!(parse(&block(N, &big)), Err(ReviewVerdictError::TooLarge));
        for json in [
            "",
            "not json",
            "{",
            r#"{"verdict":"mergeable"} trailing"#,
            r#"{"verdict":"unknown","blocking":[],"suggestions":[]}"#,
            r#"{"blocking":[],"suggestions":[]}"#,
            r#"{"verdict":"mergeable","blocking":"none"}"#,
            // Both arrays are required (§4): an omitted one is not an empty one.
            r#"{"verdict":"mergeable"}"#,
            r#"{"verdict":"mergeable","blocking":[]}"#,
            r#"{"verdict":"mergeable","suggestions":[]}"#,
            // The reviewer cannot write the host's own verdict.
            r#"{"verdict":"unparseable","blocking":[],"suggestions":[]}"#,
        ] {
            assert_eq!(
                parse(&block(N, json)),
                Err(ReviewVerdictError::BadJson),
                "{json:?}"
            );
        }
    }

    #[test]
    fn bad_category_rejected() {
        for category in [
            "",
            "../x",
            "Bug",
            "bug1",
            "a b",
            "bug-x",
            "é",
            &"a".repeat(41),
        ] {
            assert_eq!(
                parse(&block(N, &blocking_json(&finding(category)))),
                Err(ReviewVerdictError::BadJson),
                "{category:?}"
            );
        }
        for category in ["a", "bug_fix", "_", &"a".repeat(40)] {
            assert!(
                parse(&block(N, &blocking_json(&finding(category)))).is_ok(),
                "{category:?}"
            );
        }
    }

    #[test]
    fn field_limits_are_bad_json() {
        let long_title = format!(
            r#"{{"title":"{}","category":"bug"}}"#,
            "t".repeat(MAX_TITLE_CHARS + 1)
        );
        let long_detail = format!(
            r#"{{"title":"t","category":"bug","detail":"{}"}}"#,
            "d".repeat(MAX_DETAIL_CHARS + 1)
        );
        let edge_title = format!(
            r#"{{"title":"{}","category":"bug","detail":"{}"}}"#,
            "題".repeat(MAX_TITLE_CHARS),
            "細".repeat(MAX_DETAIL_CHARS)
        );
        assert_eq!(
            parse(&block(N, &blocking_json(&long_title))),
            Err(ReviewVerdictError::BadJson)
        );
        assert_eq!(
            parse(&block(N, &blocking_json(&long_detail))),
            Err(ReviewVerdictError::BadJson)
        );
        // Characters, not bytes.
        assert!(parse(&block(N, &blocking_json(&edge_title))).is_ok());
        let many = |n: usize| vec![finding("bug"); n].join(",");
        assert!(parse(&block(N, &blocking_json(&many(50)))).is_ok());
        assert_eq!(
            parse(&block(N, &blocking_json(&many(51)))),
            Err(ReviewVerdictError::BadJson)
        );
        let suggestions = format!(
            r#"{{"verdict":"mergeable","blocking":[],"suggestions":[{}]}}"#,
            many(51)
        );
        assert_eq!(
            parse(&block(N, &suggestions)),
            Err(ReviewVerdictError::BadJson)
        );
    }

    #[test]
    fn crlf_markers_accepted() {
        let text = block(N, OK).replace('\n', "\r\n");
        assert!(text.contains("\r\n"));
        assert_eq!(parse(&text).unwrap().verdict, ReviewVerdict::Mergeable);
        // A lone `\r` in the middle of a line is not a line end.
        let text = format!("<<<AGENTDOCK-VERDICT {N}>>>\r{OK}\r<<<END-AGENTDOCK-VERDICT {N}>>>");
        assert_eq!(parse(&text), Err(ReviewVerdictError::NoBlock));
    }

    #[test]
    fn padded_markers_are_not_markers() {
        for (start, end) in [
            (
                format!(" <<<AGENTDOCK-VERDICT {N}>>>"),
                format!("<<<END-AGENTDOCK-VERDICT {N}>>>"),
            ),
            (
                format!("<<<AGENTDOCK-VERDICT {N}>>> "),
                format!("<<<END-AGENTDOCK-VERDICT {N}>>>"),
            ),
            (
                format!("<<<AGENTDOCK-VERDICT {N}>>>"),
                format!(" <<<END-AGENTDOCK-VERDICT {N}>>>"),
            ),
            (
                format!("<<<AGENTDOCK-VERDICT {N}>>>"),
                format!("<<<END-AGENTDOCK-VERDICT {N}>>>\t"),
            ),
            (
                format!("> <<<AGENTDOCK-VERDICT {N}>>>"),
                format!("<<<END-AGENTDOCK-VERDICT {N}>>>"),
            ),
            (
                format!("text <<<AGENTDOCK-VERDICT {N}>>>"),
                format!("<<<END-AGENTDOCK-VERDICT {N}>>>"),
            ),
        ] {
            let text = format!("{start}\n{OK}\n{end}");
            assert_eq!(parse(&text), Err(ReviewVerdictError::NoBlock), "{text:?}");
        }
        // Whitespace around the whole text and inside the JSON is fine.
        let text = format!("\n\n  \n{}\n\n  ", block(N, &format!("  \n {OK} \n")));
        assert!(parse(&text).is_ok());
    }

    #[test]
    fn fullwidth_markers_are_not_markers() {
        let text = format!(
            "＜＜＜AGENTDOCK-VERDICT {N}＞＞＞\n{OK}\n＜＜＜END-AGENTDOCK-VERDICT {N}＞＞＞"
        );
        assert_eq!(parse(&text), Err(ReviewVerdictError::NoBlock));
        // A fullwidth decoy beside the real block does not make it a second block.
        let decoy = format!("＜＜＜AGENTDOCK-VERDICT {OLD}＞＞＞\n{}", block(N, OK));
        assert!(parse(&decoy).is_ok());
        // Uppercase or short nonces are not nonces.
        let upper = format!(
            "<<<AGENTDOCK-VERDICT {}>>>\n{OK}\n<<<END-AGENTDOCK-VERDICT {}>>>",
            N.to_uppercase(),
            N.to_uppercase()
        );
        assert_eq!(parse(&upper), Err(ReviewVerdictError::NoBlock));
    }

    #[test]
    fn nonce_is_16_lowercase_hex() {
        let a = new_nonce();
        let b = new_nonce();
        assert!(is_nonce(&a) && is_nonce(&b), "{a} {b}");
        assert_ne!(a, b);
    }
}
