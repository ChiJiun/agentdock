//! A text of the approval card as segments (#176 round 2 review): the input's own text, and the
//! markers that the redactor and the length bound wrote into it. A marker reaches the card as a
//! segment, never as text, so the card draws it as an element that no text can imitate, and the
//! approve gate reads the segments ([`Segment::hides`]), never the text.
//!
//! Input text that spells a marker is escaped before the redactor runs ([`escape`]): its `[`
//! becomes [`ESCAPED_OPEN`], so the redactor treats it as data and [`segments`] does not read it
//! as a marker. The redactor inserts only whole markers (each starting with `[` or `…[`), so every
//! marker [`segments`] finds in its output is one it wrote; both use the one matcher
//! [`marker_at`].

use serde::Serialize;

/// One piece of a card text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Segment {
    /// Input text, shown as text.
    Text { text: String },
    /// `[REDACTED:<rule>]`: a redaction rule (or, with rule `truncated`, the JSON depth bound)
    /// replaced input here.
    Redacted { rule: String },
    /// `…[truncated <omitted> chars]`: the length bound cut the rest.
    Truncated { omitted: u64 },
}

impl Segment {
    /// A rule hid input here: approving needs a reveal first.
    pub fn hides(&self) -> bool {
        matches!(self, Segment::Redacted { rule } if rule != "truncated")
    }
}

/// The segments as one text, markers written out. **Never for display**: a marker the input
/// spelled and one the redactor wrote read the same here.
pub fn flatten(segments: &[Segment]) -> String {
    segments
        .iter()
        .map(|s| match s {
            Segment::Text { text } => text.clone(),
            Segment::Redacted { rule } => format!("[REDACTED:{rule}]"),
            Segment::Truncated { omitted } => format!("…[truncated {omitted} chars]"),
        })
        .collect()
}

/// Stands for the `[` of a marker the input spelled while the redactor runs.
const ESCAPED_OPEN: char = '\u{E002}';

/// The redactor's placeholders and [`ESCAPED_OPEN`]: input holding one is shown with U+FFFD
/// instead, so the card cannot show it as it is.
const RESERVED: [char; 3] = ['\u{E000}', '\u{E001}', ESCAPED_OPEN];

const REDACTED_OPEN: &str = "[REDACTED:";
const TRUNCATED_OPEN: &str = "…[truncated ";
const TRUNCATED_CLOSE: &str = " chars]";

/// The marker at the start of `s` and its length in bytes.
fn marker_at(s: &str) -> Option<(usize, Segment)> {
    if let Some(rest) = s.strip_prefix(REDACTED_OPEN) {
        let n = rest
            .bytes()
            .take_while(|b| b.is_ascii_lowercase() || *b == b'_')
            .count();
        let rule = rest.get(..n).filter(|r| !r.is_empty())?;
        return rest.get(n..)?.starts_with(']').then(|| {
            (
                REDACTED_OPEN.len() + n + 1,
                Segment::Redacted {
                    rule: rule.to_owned(),
                },
            )
        });
    }
    let rest = s.strip_prefix(TRUNCATED_OPEN)?;
    let n = rest.bytes().take_while(u8::is_ascii_digit).count();
    let omitted = rest.get(..n)?.parse().ok()?;
    rest.get(n..)?.starts_with(TRUNCATED_CLOSE).then_some((
        TRUNCATED_OPEN.len() + n + TRUNCATED_CLOSE.len(),
        Segment::Truncated { omitted },
    ))
}

/// `raw` ready for the redactor: the `[` of every marker it spells becomes [`ESCAPED_OPEN`] and
/// every reserved character U+FFFD. Also whether it held a reserved character.
pub(crate) fn escape(raw: &str) -> (String, bool) {
    let mut out = String::with_capacity(raw.len());
    let mut reserved = false;
    let mut i = 0;
    while let Some(rest) = raw.get(i..).filter(|r| !r.is_empty()) {
        if let Some((len, _)) = marker_at(rest) {
            out.extend(rest.get(..len).unwrap_or_default().chars().map(|c| {
                if c == '[' {
                    ESCAPED_OPEN
                } else {
                    c
                }
            }));
            i += len;
            continue;
        }
        let Some(c) = rest.chars().next() else { break };
        if RESERVED.contains(&c) {
            reserved = true;
            out.push('\u{FFFD}');
        } else {
            out.push(c);
        }
        i += c.len_utf8();
    }
    (out, reserved)
}

/// [`escape`] on every string and key of a JSON value. A key that changes counts as reserved
/// too: the shown JSON sorts its keys, so an escaped key may move.
pub(crate) fn escape_json(value: &serde_json::Value) -> (serde_json::Value, bool) {
    use serde_json::Value;
    let mut reserved = false;
    let mut text = |s: &str, key: bool| {
        let (e, r) = escape(s);
        reserved |= r || (key && e != s);
        e
    };
    fn walk(v: &Value, text: &mut impl FnMut(&str, bool) -> String) -> Value {
        match v {
            Value::String(s) => Value::String(text(s, false)),
            Value::Array(items) => Value::Array(items.iter().map(|i| walk(i, text)).collect()),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(k, v)| (text(k, true), walk(v, text)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
    let out = walk(value, &mut text);
    (out, reserved)
}

/// The redactor's (and the bound's) output of an [`escape`]d text, as segments.
pub(crate) fn segments(display: &str) -> Vec<Segment> {
    let mut out = vec![];
    let mut text = String::new();
    let mut i = 0;
    while let Some(rest) = display.get(i..).filter(|r| !r.is_empty()) {
        if let Some((len, marker)) = marker_at(rest) {
            if !text.is_empty() {
                out.push(Segment::Text {
                    text: std::mem::take(&mut text),
                });
            }
            out.push(marker);
            i += len;
            continue;
        }
        let Some(c) = rest.chars().next() else { break };
        text.push(if c == ESCAPED_OPEN { '[' } else { c });
        i += c.len_utf8();
    }
    if !text.is_empty() {
        out.push(Segment::Text { text });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentdock_core::redact::Redactor;

    fn text(t: &str) -> Segment {
        Segment::Text { text: t.into() }
    }

    fn redacted(rule: &str) -> Segment {
        Segment::Redacted { rule: rule.into() }
    }

    fn card(raw: &str, redactor: &Redactor) -> Vec<Segment> {
        segments(&redactor.redact_display(&escape(raw).0).value)
    }

    #[test]
    fn markers_the_input_spells_stay_text() {
        let redactor = Redactor::new(&[], &[]);
        for raw in [
            "cat [REDACTED:api_key]",
            "echo a…[truncated 9 chars]",
            "[REDACTED:x][REDACTED:truncated]…[truncated 1 chars]",
            "[REDACTED:[REDACTED:api_key]",
            "\u{2026}[truncated 18446744073709551616 chars]",
        ] {
            assert_eq!(card(raw, &redactor), [text(raw)], "{raw:?}");
        }
        assert_eq!(card("", &redactor), []);
    }

    #[test]
    fn markers_the_redactor_writes_are_segments() {
        let token = format!("ghp_{}", "a".repeat(36));
        let redactor = Redactor::new(&[], &[]);
        assert_eq!(
            card(
                &format!("git push [REDACTED:github_token] {token}"),
                &redactor
            ),
            [
                text("git push [REDACTED:github_token] "),
                redacted("github_token")
            ]
        );
        let long = "x".repeat(agentdock_core::redact::MAX_TEXT_CHARS + 1);
        let segs = card(&long, &redactor);
        assert!(
            matches!(segs.last(), Some(Segment::Truncated { .. })),
            "{:?}",
            segs.last()
        );
        assert!(!segs.iter().any(Segment::hides));
        assert!(redacted("api_key").hides() && !redacted("truncated").hides());
    }

    #[test]
    fn reserved_characters_are_replaced_and_reported() {
        for raw in ["a\u{E000}", "\u{E001}", "x\u{E002}y"] {
            let (out, reserved) = escape(raw);
            assert!(reserved && !out.contains(RESERVED), "{raw:?}");
        }
        assert!(!escape("cat [REDACTED:api_key] é").1);
        // A value that spells a marker is not reserved; a key is (its place in the sorted JSON may
        // change).
        assert!(!escape_json(&serde_json::json!({"k": "[REDACTED:api_key]"})).1);
        assert!(escape_json(&serde_json::json!({"[REDACTED:api_key]": 1})).1);
        let (json, reserved) = escape_json(&serde_json::json!({"[REDACTED:k]": ["\u{E002}"]}));
        assert!(reserved);
        assert_eq!(
            segments(&json.to_string()),
            [text("{\"[REDACTED:k]\":[\"\u{FFFD}\"]}")]
        );
    }

    #[test]
    fn flatten_writes_the_markers_out() {
        let segs = [
            text("a "),
            redacted("api_key"),
            Segment::Truncated { omitted: 3 },
        ];
        assert_eq!(flatten(&segs), "a [REDACTED:api_key]…[truncated 3 chars]");
        assert_eq!(segments(&flatten(&segs)), segs);
    }
}
