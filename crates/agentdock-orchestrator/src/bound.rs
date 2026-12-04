//! Schema length limits of the agent strings this crate stores, and a bounding function whose
//! result, truncation marker included, never exceeds the limit.
//!
//! Every limit below is the `maxLength` of `docs/contracts/schema/agentdock.schema.json`
//! (checked by `tests::limits_match_the_schema`).

use agentdock_core::redact::MAX_TEXT_CHARS;

/// `SessionToolCallPayload.tool_call_id`.
pub(crate) const TOOL_CALL_ID: usize = 256;
/// `SessionToolCallPayload.locations[]`.
pub(crate) const LOCATION: usize = 4096;
/// `Cost.unit`.
pub(crate) const COST_UNIT: usize = 32;
/// `CapabilitySnapshot.agent_info.name`.
pub(crate) const AGENT_NAME: usize = 256;
/// `CapabilitySnapshot.agent_info.title`.
pub(crate) const AGENT_TITLE: usize = 256;
/// `CapabilitySnapshot.agent_info.version`.
pub(crate) const AGENT_VERSION: usize = 128;
/// `CapabilitySnapshot.auth_method_ids[]`.
pub(crate) const AUTH_METHOD_ID: usize = 128;
/// `session.state_changed.external_session_id` (and `session.created`).
pub(crate) const EXTERNAL_SESSION_ID: usize = 512;
/// `ConfigValue.value` and `SessionConfigReportedPayload.requested_permission_mode` (P3-10b).
pub(crate) const CONFIG_VALUE: usize = 128;
/// `RedactedText` (titles, plan entries, `Failure.message`, prompt and message text).
pub(crate) const TEXT: usize = MAX_TEXT_CHARS;
/// This crate's own, tighter bound of `Failure.message` (a `RedactedText`).
pub(crate) const ERROR_MESSAGE: usize = 2000;
const _: () = assert!(ERROR_MESSAGE <= TEXT);

const MARKER_OPEN: &str = "[REDACTED:";

/// Cuts `input` to at most `max_chars` characters **including** the `…[truncated N chars]`
/// marker (unlike `agentdock_core::redact::bound_text`, which appends the marker after
/// `max_chars`). Never cuts inside a `[REDACTED:…]` marker: a half marker would be read as data.
/// When `max_chars` is too small for the marker, the text is cut without one. Returns the text
/// and whether it was cut.
pub(crate) fn bound_within(input: &str, max_chars: usize) -> (String, bool) {
    let total = input.chars().count();
    if total <= max_chars {
        return (input.to_owned(), false);
    }
    // `digits(total)` is an upper bound for the digits of the removed count.
    let marker_len = "…[truncated  chars]".chars().count() + total.to_string().len();
    if max_chars > marker_len {
        let keep = before_marker(input, max_chars - marker_len);
        let kept: String = input.chars().take(keep).collect();
        let out = format!("{kept}…[truncated {} chars]", total - keep);
        if out.chars().count() <= max_chars {
            return (out, true);
        }
    }
    let keep = before_marker(input, max_chars);
    (input.chars().take(keep).collect(), true)
}

/// `keep`, or less so that the first `keep` characters do not end inside a `[REDACTED:…]`
/// marker.
fn before_marker(input: &str, keep: usize) -> usize {
    let Some((byte, _)) = input.char_indices().nth(keep) else {
        return keep;
    };
    let head = input.get(..byte).unwrap_or_default();
    match head.rfind('[') {
        Some(open)
            if !head.get(open..).unwrap_or_default().contains(']')
                && input
                    .get(open..)
                    .unwrap_or_default()
                    .starts_with(MARKER_OPEN) =>
        {
            head.get(..open).unwrap_or_default().chars().count()
        }
        _ => keep,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bound_within_counts_the_marker() {
        for max in [1_usize, 5, 10, 21, 25, 32, 128, 256] {
            for len in [max - 1, max, max + 1, max * 3, 10_000] {
                let input = "é".repeat(len);
                let (out, cut) = bound_within(&input, max);
                assert!(out.chars().count() <= max, "max {max} len {len}: {out}");
                assert_eq!(cut, len > max);
                if !cut {
                    assert_eq!(out, input);
                }
            }
        }
        let (out, cut) = bound_within(&"x".repeat(40), 32);
        assert!(cut);
        assert_eq!(out, format!("{}…[truncated 29 chars]", "x".repeat(11)));
        assert_eq!(out.chars().count(), 32);
    }

    #[test]
    fn bound_within_never_splits_a_redaction_marker() {
        let input = format!("abc{}{}", "[REDACTED:known_secret]", "z".repeat(200));
        for max in 3..60 {
            let (out, _) = bound_within(&input, max);
            assert!(out.chars().count() <= max);
            if let Some(i) = out.find('[') {
                let rest = &out[i..];
                assert!(
                    !rest.starts_with("[RED") || rest.starts_with("[REDACTED:known_secret]"),
                    "max {max}: {out}"
                );
            }
        }
    }

    /// The limits above are the schema's `maxLength`s.
    ///
    /// Coverage: every agent-provided string this crate writes, by event —
    /// `session.tool_call` (`tool_call_id`, `title`, `locations[]`), `session.plan_updated`
    /// (`entries[].content`), `usage.reported` (`cost.unit`), `session.capabilities_detected`
    /// (`agent_info.{name,title,version}`, `auth_method_ids[]`), `session.state_changed` /
    /// `session.created` (`external_session_id`), `session.config_reported` (`ConfigValue.value`,
    /// `requested_permission_mode`), every `Failure.message` and the prompt text (`RedactedText`). Not listed: `session.message_delta` text (bounded by the P3-5a
    /// governor), `Usage.provider` / `model` (never written here: `None`),
    /// `acp_agent_capabilities` (an object without `maxLength`; its strings are redacted),
    /// `Failure.code` (fixed codes of this crate, not agent data).
    #[test]
    fn limits_match_the_schema() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/contracts/schema/agentdock.schema.json"
        );
        let schema: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let defs = &schema["$defs"];
        let max = |ptr: &str| {
            defs.pointer(ptr)
                .and_then(|v| v["maxLength"].as_u64())
                .unwrap()
        };
        let want = [
            (
                "/SessionToolCallPayload/properties/tool_call_id",
                TOOL_CALL_ID,
            ),
            (
                "/SessionToolCallPayload/properties/locations/items",
                LOCATION,
            ),
            ("/Cost/properties/unit", COST_UNIT),
            (
                "/CapabilitySnapshot/properties/agent_info/properties/name",
                AGENT_NAME,
            ),
            (
                "/CapabilitySnapshot/properties/agent_info/properties/title",
                AGENT_TITLE,
            ),
            (
                "/CapabilitySnapshot/properties/agent_info/properties/version",
                AGENT_VERSION,
            ),
            (
                "/CapabilitySnapshot/properties/auth_method_ids/items",
                AUTH_METHOD_ID,
            ),
            (
                "/SessionStateChangedPayload/properties/external_session_id",
                EXTERNAL_SESSION_ID,
            ),
            (
                "/SessionCreatedPayload/properties/external_session_id",
                EXTERNAL_SESSION_ID,
            ),
            ("/RedactedText", TEXT),
            ("/ConfigValue/properties/value", CONFIG_VALUE),
            (
                "/SessionConfigReportedPayload/properties/requested_permission_mode",
                CONFIG_VALUE,
            ),
        ];
        for (ptr, limit) in want {
            assert_eq!(max(ptr), limit as u64, "{ptr}");
        }
    }
}
