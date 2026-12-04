//! ACP v1 JSON → AgentDock payload parts (pure functions; `acp-capabilities.md` lines 80–98).
//!
//! Everything here is untrusted agent data. Values outside the schema enums are mapped to a safe
//! default (tool `kind` → `other`, tool `status` → `pending`, plan `priority` → `medium`, plan
//! `status` → `pending`) so agents cannot invent values in the store. `_meta` keys are dropped
//! without being interpreted (`events.md` line 119). Text is redacted by the caller.

use agentdock_acp::{InitializeInfo, StopReason};
use agentdock_core::output::{Channel, LimitAction, LimitKind};
use agentdock_core::payload::common::{
    AcpStopReason, AgentInfo, CapabilityProtocol, CapabilitySnapshot, CapabilityTrack,
    ClientAdvertised,
};
use agentdock_core::payload::derive_features;
use agentdock_core::payload::session::{
    MessageChannel, OutputLimit, OutputLimitAction, PlanPriority, PlanStatus, ToolKind, ToolStatus,
};
use agentdock_core::Timestamp;
use serde_json::{Map, Number, Value};

use crate::bound;

/// One `session/update` after mapping.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Mapped {
    /// `agent_message_chunk` / `agent_thought_chunk` / `user_message_chunk`.
    Text { channel: Channel, text: String },
    /// `tool_call` / `tool_call_update`.
    ToolCall(ToolCallMapped),
    /// `plan`.
    Plan(Vec<PlanEntryMapped>),
    /// `usage_update`.
    Usage(UsageMapped),
    /// `current_mode_update` / `config_option_update` (P3-10b): the raw update, for
    /// `config_snapshot::apply_update`.
    Config(Value),
    /// Not part of the v1 contract (`available_commands_update`, `session_info_update`,
    /// `notice`, ...; contract line 95) or malformed: nothing is written.
    Ignored,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ToolCallMapped {
    pub tool_call_id: String,
    pub title: Option<String>,
    pub kind: Option<ToolKind>,
    pub status: ToolStatus,
    pub locations: Option<Vec<String>>,
    /// `_meta` already removed; still unredacted.
    pub raw_input: Option<Value>,
    pub raw_output: Option<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PlanEntryMapped {
    pub content: String,
    pub priority: PlanPriority,
    pub status: PlanStatus,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct UsageMapped {
    pub used: u64,
    pub size: u64,
    /// `(amount, currency)`; only a finite, non-negative amount is kept.
    pub cost: Option<(Number, String)>,
}

/// Maps the raw `params.update` object of a `session/update` notification.
pub(crate) fn map_update(update: &Value) -> Mapped {
    let Some(kind) = update.get("sessionUpdate").and_then(Value::as_str) else {
        return Mapped::Ignored;
    };
    match kind {
        "agent_message_chunk" => text(update, Channel::AgentMessage),
        "agent_thought_chunk" => text(update, Channel::AgentThought),
        "user_message_chunk" => text(update, Channel::UserMessage),
        "tool_call" | "tool_call_update" => tool_call(update),
        "plan" => plan(update),
        "usage_update" => usage(update),
        "current_mode_update" | "config_option_update" => Mapped::Config(update.clone()),
        _ => Mapped::Ignored,
    }
}

fn text(update: &Value, channel: Channel) -> Mapped {
    let content = update.get("content");
    let kind = content
        .and_then(|c| c.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let text = if kind == "text" {
        content
            .and_then(|c| c.get("text"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    } else {
        // The type name is agent data too: keep it short and plain.
        let name: String = kind
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
            .take(32)
            .collect();
        format!("[non-text content: {name}]")
    };
    Mapped::Text { channel, text }
}

/// The wire name of a contract enum (`snake_case`) → the enum; anything else → `fallback`.
macro_rules! wire_or {
    ($v:expr, $fallback:expr) => {
        $v.and_then(Value::as_str)
            .and_then(|s| serde_json::from_value(Value::String(s.to_owned())).ok())
            .unwrap_or($fallback)
    };
}

fn tool_call(update: &Value) -> Mapped {
    let Some(id) = update.get("toolCallId").and_then(Value::as_str) else {
        return Mapped::Ignored;
    };
    let locations = update
        .get("locations")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|l| l.get("path").and_then(Value::as_str).map(str::to_owned))
                .collect()
        });
    let raw = |key: &str| {
        update.get(key).cloned().map(|mut v| {
            strip_meta(&mut v);
            v
        })
    };
    Mapped::ToolCall(ToolCallMapped {
        tool_call_id: id.to_owned(),
        title: update
            .get("title")
            .and_then(Value::as_str)
            .map(str::to_owned),
        kind: update
            .get("kind")
            .map(|k| wire_or!(Some(k), ToolKind::Other)),
        status: wire_or!(update.get("status"), ToolStatus::Pending),
        locations,
        raw_input: raw("rawInput"),
        raw_output: raw("rawOutput"),
    })
}

fn plan(update: &Value) -> Mapped {
    let Some(entries) = update.get("entries").and_then(Value::as_array) else {
        return Mapped::Ignored;
    };
    Mapped::Plan(
        entries
            .iter()
            .map(|e| PlanEntryMapped {
                content: e
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                priority: wire_or!(e.get("priority"), PlanPriority::Medium),
                status: wire_or!(e.get("status"), PlanStatus::Pending),
            })
            .collect(),
    )
}

fn usage(update: &Value) -> Mapped {
    let (Some(used), Some(size)) = (
        update.get("used").and_then(Value::as_u64),
        update.get("size").and_then(Value::as_u64),
    ) else {
        return Mapped::Ignored;
    };
    let cost = update.get("cost").and_then(|c| {
        let amount = c.get("amount").and_then(Value::as_number)?;
        let ok = amount.as_f64().is_some_and(|a| a.is_finite() && a >= 0.0);
        let currency = c.get("currency").and_then(Value::as_str)?;
        ok.then(|| (amount.clone(), currency.to_owned()))
    });
    Mapped::Usage(UsageMapped { used, size, cost })
}

/// Removes every `_meta` key at any depth, in place (iterative: no recursion limit needed).
pub(crate) fn strip_meta(value: &mut Value) {
    let mut stack: Vec<&mut Value> = vec![value];
    while let Some(v) = stack.pop() {
        match v {
            Value::Object(map) => {
                map.remove("_meta");
                stack.extend(map.values_mut());
            }
            Value::Array(items) => stack.extend(items.iter_mut()),
            _ => {}
        }
    }
}

/// The `CapabilitySnapshot` of one `initialize` (P2-2 `derive_features`; `_meta` stripped).
/// `clean(text, max_chars)` scrubs agent-provided strings (name, title, version, auth method ids)
/// and bounds each to its schema `maxLength` ([`crate::bound`]). `redact_caps` scrubs every string
/// value of `agentCapabilities` (after `features` is derived: the features only read booleans and
/// whether `sessionCapabilities.*`, `auth.logout` are objects, which redaction never changes for
/// those keys).
pub(crate) fn snapshot(
    info: &InitializeInfo,
    detected_at: Timestamp,
    clean: impl Fn(&str, usize) -> String,
    redact_caps: impl FnOnce(&Value) -> Value,
) -> CapabilitySnapshot {
    let mut caps = info.agent_capabilities.clone();
    strip_meta(&mut caps);
    let caps = match caps {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    let caps = Value::Object(caps);
    let features = derive_features(&caps);
    let caps = match redact_caps(&caps) {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    let agent_info = info.agent_info.as_ref().and_then(|a| {
        let name = a.get("name").and_then(Value::as_str)?;
        let version = a.get("version").and_then(Value::as_str)?;
        Some(AgentInfo {
            name: clean(name, bound::AGENT_NAME),
            title: a
                .get("title")
                .and_then(Value::as_str)
                .map(|t| clean(t, bound::AGENT_TITLE)),
            version: clean(version, bound::AGENT_VERSION),
        })
    });
    let auth_method_ids = info
        .auth_methods
        .iter()
        .filter_map(|m| {
            m.get("id")
                .and_then(Value::as_str)
                .map(|id| clean(id, bound::AUTH_METHOD_ID))
        })
        .collect();
    let adv = &info.client_advertised;
    let flag = |v: Option<&Value>| v.and_then(Value::as_bool).unwrap_or(false);
    CapabilitySnapshot {
        protocol: CapabilityProtocol::Acp,
        protocol_version: info.protocol_version,
        track: CapabilityTrack::V1Stable,
        detected_at,
        agent_info,
        auth_method_ids: Some(auth_method_ids),
        acp_agent_capabilities: caps,
        features,
        client_advertised: ClientAdvertised {
            fs_read_text_file: flag(adv.get("fs").and_then(|f| f.get("readTextFile"))),
            fs_write_text_file: flag(adv.get("fs").and_then(|f| f.get("writeTextFile"))),
            terminal: flag(adv.get("terminal")),
            elicitation: None,
            notices: None,
            compaction: None,
        },
        unstable_opt_ins: None,
    }
}

pub(crate) fn stop_reason(reason: StopReason) -> AcpStopReason {
    match reason {
        StopReason::EndTurn => AcpStopReason::EndTurn,
        StopReason::MaxTokens => AcpStopReason::MaxTokens,
        StopReason::MaxTurnRequests => AcpStopReason::MaxTurnRequests,
        StopReason::Refusal => AcpStopReason::Refusal,
        StopReason::Cancelled => AcpStopReason::Cancelled,
    }
}

pub(crate) fn channel(c: Channel) -> MessageChannel {
    match c {
        Channel::AgentMessage => MessageChannel::AgentMessage,
        Channel::AgentThought => MessageChannel::AgentThought,
        Channel::UserMessage => MessageChannel::UserMessage,
    }
}

pub(crate) fn limit(kind: LimitKind) -> OutputLimit {
    match kind {
        LimitKind::MaxTurnBytes => OutputLimit::MaxTurnBytes,
        LimitKind::MaxTurnEvents => OutputLimit::MaxTurnEvents,
        LimitKind::MaxMessageBytes => OutputLimit::MaxMessageBytes,
    }
}

pub(crate) fn limit_action(action: LimitAction) -> OutputLimitAction {
    match action {
        LimitAction::Truncated => OutputLimitAction::Truncated,
        LimitAction::TurnCancelled => OutputLimitAction::TurnCancelled,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn text_chunks_map_to_channels() {
        let u = json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "hm"},
                       "_meta": {"x": 1}});
        assert_eq!(
            map_update(&u),
            Mapped::Text {
                channel: Channel::AgentThought,
                text: "hm".into()
            }
        );
        let img = json!({"sessionUpdate": "user_message_chunk", "content": {"type": "image", "data": "AAAA"}});
        assert_eq!(
            map_update(&img),
            Mapped::Text {
                channel: Channel::UserMessage,
                text: "[non-text content: image]".into()
            }
        );
        let odd = json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "a b\n[x]"}});
        assert_eq!(
            map_update(&odd),
            Mapped::Text {
                channel: Channel::AgentMessage,
                text: "[non-text content: abx]".into()
            }
        );
    }

    #[test]
    fn tool_call_maps_and_strips_meta_but_keeps_raw_io_apart() {
        let u = json!({"sessionUpdate": "tool_call", "toolCallId": "call_1", "title": "Run",
            "kind": "execute", "status": "in_progress",
            "locations": [{"path": "/w/a.rs", "line": 3}, {"line": 4}],
            "rawInput": {"command": "x", "_meta": {"secret": 1}, "nested": [{"_meta": 2, "k": 1}]},
            "_meta": {"v": 1}});
        let Mapped::ToolCall(t) = map_update(&u) else {
            panic!("tool call")
        };
        assert_eq!(t.tool_call_id, "call_1");
        assert_eq!(t.title.as_deref(), Some("Run"));
        assert_eq!(t.kind, Some(ToolKind::Execute));
        assert_eq!(t.status, ToolStatus::InProgress);
        assert_eq!(t.locations, Some(vec!["/w/a.rs".to_owned()]));
        assert_eq!(
            t.raw_input,
            Some(json!({"command": "x", "nested": [{"k": 1}]}))
        );
        assert_eq!(t.raw_output, None);
    }

    #[test]
    fn invented_enum_values_fall_back() {
        let u = json!({"sessionUpdate": "tool_call_update", "toolCallId": "c", "kind": "launch_missiles",
                       "status": "exploded"});
        let Mapped::ToolCall(t) = map_update(&u) else {
            panic!("tool call")
        };
        assert_eq!(t.kind, Some(ToolKind::Other));
        assert_eq!(t.status, ToolStatus::Pending);
        // No kind given: none stored; no status given: pending (schema requires one).
        let u = json!({"sessionUpdate": "tool_call_update", "toolCallId": "c"});
        let Mapped::ToolCall(t) = map_update(&u) else {
            panic!("tool call")
        };
        assert_eq!((t.kind, t.status), (None, ToolStatus::Pending));
        let p = json!({"sessionUpdate": "plan", "entries": [
            {"content": "a", "priority": "urgent", "status": "done"},
            {"content": "b", "priority": "high", "status": "completed"}]});
        assert_eq!(
            map_update(&p),
            Mapped::Plan(vec![
                PlanEntryMapped {
                    content: "a".into(),
                    priority: PlanPriority::Medium,
                    status: PlanStatus::Pending
                },
                PlanEntryMapped {
                    content: "b".into(),
                    priority: PlanPriority::High,
                    status: PlanStatus::Completed
                },
            ])
        );
    }

    #[test]
    fn usage_update_maps_context_window_and_cost() {
        let u = json!({"sessionUpdate": "usage_update", "used": 48210, "size": 200000,
                       "cost": {"amount": 0.42, "currency": "USD"}});
        let Mapped::Usage(m) = map_update(&u) else {
            panic!("usage")
        };
        assert_eq!((m.used, m.size), (48210, 200000));
        assert_eq!(
            m.cost,
            Some((Number::from_f64(0.42).unwrap(), "USD".into()))
        );
        let negative = json!({"sessionUpdate": "usage_update", "used": 1, "size": 2,
                              "cost": {"amount": -1, "currency": "USD"}});
        let Mapped::Usage(m) = map_update(&negative) else {
            panic!("usage")
        };
        assert_eq!(m.cost, None);
        assert_eq!(
            map_update(&json!({"sessionUpdate": "usage_update", "used": 1})),
            Mapped::Ignored
        );
    }

    #[test]
    fn updates_outside_the_contract_are_ignored() {
        for kind in ["current_mode_update", "config_option_update"] {
            let update = json!({"sessionUpdate": kind});
            assert_eq!(
                map_update(&update),
                Mapped::Config(update.clone()),
                "{kind}"
            );
        }
        for kind in [
            "available_commands_update",
            "session_info_update",
            "notice",
            "compaction_started",
        ] {
            assert_eq!(
                map_update(&json!({"sessionUpdate": kind})),
                Mapped::Ignored,
                "{kind}"
            );
        }
        assert_eq!(map_update(&json!({"x": 1})), Mapped::Ignored);
        assert_eq!(
            map_update(&json!({"sessionUpdate": "tool_call"})),
            Mapped::Ignored
        );
    }

    #[test]
    fn snapshot_strips_meta_and_derives_features() {
        let info = InitializeInfo {
            protocol_version: 1,
            agent_capabilities: json!({"loadSession": true, "_meta": {"a": 1},
                "sessionCapabilities": {"close": {"_meta": {}}}}),
            auth_methods: vec![json!({"id": "login", "name": "Login"})],
            agent_info: Some(json!({"name": "mock", "version": "1.0", "_meta": {}})),
            client_advertised: json!({"fs": {"readTextFile": false, "writeTextFile": false},
                                      "terminal": false}),
        };
        let snap = snapshot(&info, Timestamp::now(), |s, _| s.to_owned(), Value::clone);
        assert!(!Value::Object(snap.acp_agent_capabilities.clone())
            .to_string()
            .contains("_meta"));
        assert!(snap.features.load_session && snap.features.close_session);
        assert_eq!(snap.auth_method_ids, Some(vec!["login".to_owned()]));
        assert_eq!(
            snap.agent_info.as_ref().map(|a| a.name.as_str()),
            Some("mock")
        );
        assert!(!snap.client_advertised.terminal);
        use agentdock_core::PayloadRules;
        assert_eq!(snap.validate(), Ok(()));
    }
}
