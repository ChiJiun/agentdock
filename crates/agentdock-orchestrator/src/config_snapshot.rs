//! P3-10b: what the agent reports it runs with → `session.config_reported` payloads (pure
//! mapping, `docs/tasks/P3-10-session-config-snapshot.md` §4 "Value mapping").
//!
//! Every value comes from the agent's own answers (`initialize` `agentInfo`, `session/new`
//! `modes` / `configOptions`, later `current_mode_update` / `config_option_update`), or, for the
//! permission mode only, from the mode AgentDock set with `session/set_mode` /
//! `session/set_config_option` and the agent accepted. Nothing is derived from the adapter id,
//! the executable, files on disk, the environment or documentation: what is not reported is
//! `unknown`. Values are raw agent data here; the caller redacts and bounds them before storing.

use agentdock_acp::{ConfigOptionView, InitializeInfo, NewSessionInfo};
use agentdock_core::payload::session::{
    ConfigTrigger, ConfigValue, ConfigValueSource, ConfigValueStatus,
};
use agentdock_core::payload::SessionConfigReportedPayload;
use serde_json::Value;

// not IPC: ACP wire values of `SessionConfigOption.category` (exact, case-sensitive).
const MODE: &str = "mode";
const MODEL: &str = "model";
const THOUGHT_LEVEL: &str = "thought_level";

/// `{status: unknown}`.
pub(crate) fn unknown() -> ConfigValue {
    ConfigValue {
        status: ConfigValueStatus::Unknown,
        value: None,
        source: None,
    }
}

/// `{status: reported, value, source}`; an empty value is not a report (`unknown`).
fn reported(value: &str, source: ConfigValueSource) -> ConfigValue {
    if value.is_empty() {
        return unknown();
    }
    ConfigValue {
        status: ConfigValueStatus::Reported,
        value: Some(value.to_owned()),
        source: Some(source),
    }
}

/// The first `configOptions` entry whose category is exactly `mode` and that offers `value`:
/// the only option `SessionRuntime` may set (P3-10 §5 P3-10b step 2).
pub(crate) fn mode_option<'a>(
    info: &'a NewSessionInfo,
    value: &str,
) -> Option<&'a ConfigOptionView> {
    info.config_options
        .iter()
        .filter(|o| o.category.as_deref() == Some(MODE))
        .find(|o| o.values.iter().any(|v| v == value))
}

/// The modes a review session may run in, best first: Codex's `read-only`, then the `default` of
/// Claude Code, both of which ask before they change anything. Exact ids, whatever the adapter is
/// called: a user names adapters freely.
const REVIEWER_MODES: [&str; 2] = ["read-only", "default"];

/// The mode AgentDock sets for a review session, out of what `session/new` offers (`modes` or a
/// `mode` config option). `None`: the agent offers none of them and must not review.
pub(crate) fn reviewer_mode(info: &NewSessionInfo) -> Option<&'static str> {
    REVIEWER_MODES.into_iter().find(|mode| {
        info.available_modes.iter().any(|m| m.id == *mode) || mode_option(info, mode).is_some()
    })
}

/// `currentValue` of the first `session/new` option of `category`; `unknown` when there is no
/// such option or it has no current select value.
fn option_value(options: &[ConfigOptionView], category: &str) -> ConfigValue {
    options
        .iter()
        .find(|o| o.category.as_deref() == Some(category))
        .and_then(|o| o.current_value.as_deref())
        .map_or_else(unknown, |v| {
            reported(v, ConfigValueSource::AcpConfigOptions)
        })
}

/// The `session_ready` snapshot. `requested`: the mode AgentDock set successfully before the
/// session became ready (`None` when it set none). It is recorded with the source of the
/// mechanism that set it (`acp_session_modes` for `session/set_mode`, `acp_config_options` for a
/// `mode` config option); otherwise `modes.currentModeId` wins over a `mode` config option.
pub fn snapshot_at_ready(
    init: &InitializeInfo,
    info: &NewSessionInfo,
    requested: Option<&str>,
) -> SessionConfigReportedPayload {
    let permission_mode = match requested {
        Some(m) if info.available_modes.iter().any(|x| x.id == m) => {
            reported(m, ConfigValueSource::AcpSessionModes)
        }
        Some(m) if mode_option(info, m).is_some() => {
            reported(m, ConfigValueSource::AcpConfigOptions)
        }
        _ => match &info.current_mode {
            Some(id) => reported(id, ConfigValueSource::AcpSessionModes),
            None => option_value(&info.config_options, MODE),
        },
    };
    let agent_version = init
        .agent_info
        .as_ref()
        .and_then(|a| a.get("version"))
        .and_then(Value::as_str)
        .map_or_else(unknown, |v| reported(v, ConfigValueSource::AcpAgentInfo));
    SessionConfigReportedPayload {
        trigger: ConfigTrigger::SessionReady,
        permission_mode,
        model: option_value(&info.config_options, MODEL),
        effort: option_value(&info.config_options, THOUGHT_LEVEL),
        agent_version,
        requested_permission_mode: requested.map(str::to_owned),
    }
}

/// The snapshot after AgentDock set `mode` again during the session (`ModeGuard`), with the source of
/// the mechanism that set it; `None` when it already says so.
pub(crate) fn mode_was_set(
    prev: &SessionConfigReportedPayload,
    mode: &str,
    by_config_option: bool,
) -> Option<SessionConfigReportedPayload> {
    let source = if by_config_option {
        ConfigValueSource::AcpConfigOptions
    } else {
        ConfigValueSource::AcpSessionModes
    };
    let mut next = prev.clone();
    next.trigger = ConfigTrigger::AgentUpdate;
    next.permission_mode = reported(mode, source);
    (next.permission_mode != prev.permission_mode).then_some(next)
}

/// The mode the agent starts a session in, as `session/new` answered it.
pub(crate) fn current_mode(info: &NewSessionInfo) -> Option<&str> {
    info.current_mode.as_deref().or_else(|| {
        info.config_options
            .iter()
            .find(|o| o.category.as_deref() == Some(MODE))
            .and_then(|o| o.current_value.as_deref())
    })
}

/// Applies one raw `session/update` object; returns Some(new payload) only when one of the four
/// values changed.
///
/// - `current_mode_update{currentModeId}` → `permission_mode` (`acp_session_modes`).
/// - `config_option_update{configOptions}` → the first option of each category `mode`, `model`,
///   `thought_level` the update lists (a category it does not list keeps its value; a listed one
///   without a string `currentValue` becomes `unknown`). The `mode` option is ignored while the
///   permission mode comes from `modes` (`acp_session_modes`), the same precedence as at ready.
///
/// `requested_permission_mode` is carried over unchanged; `trigger` is `agent_update`.
pub fn apply_update(
    prev: &SessionConfigReportedPayload,
    update: &Value,
) -> Option<SessionConfigReportedPayload> {
    let mut next = prev.clone();
    next.trigger = ConfigTrigger::AgentUpdate;
    match update.get("sessionUpdate").and_then(Value::as_str)? {
        "current_mode_update" => {
            let id = update.get("currentModeId").and_then(Value::as_str)?;
            next.permission_mode = reported(id, ConfigValueSource::AcpSessionModes);
        }
        "config_option_update" => {
            let options = update.get("configOptions").and_then(Value::as_array)?;
            let current = |category: &str| {
                options
                    .iter()
                    .find(|o| o.get("category").and_then(Value::as_str) == Some(category))
                    .map(|o| {
                        o.get("currentValue")
                            .and_then(Value::as_str)
                            .map_or_else(unknown, |v| {
                                reported(v, ConfigValueSource::AcpConfigOptions)
                            })
                    })
            };
            if prev.permission_mode.source != Some(ConfigValueSource::AcpSessionModes) {
                if let Some(v) = current(MODE) {
                    next.permission_mode = v;
                }
            }
            if let Some(v) = current(MODEL) {
                next.model = v;
            }
            if let Some(v) = current(THOUGHT_LEVEL) {
                next.effort = v;
            }
        }
        _ => return None,
    }
    let same = next.permission_mode == prev.permission_mode
        && next.model == prev.model
        && next.effort == prev.effort
        && next.agent_version == prev.agent_version;
    (!same).then_some(next)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agentdock_acp::{AcpSessionId, ModeView};
    use serde_json::json;

    fn init(agent_info: Option<Value>) -> InitializeInfo {
        InitializeInfo {
            protocol_version: 1,
            agent_capabilities: json!({}),
            auth_methods: vec![],
            agent_info,
            client_advertised: json!({}),
        }
    }

    fn option(id: &str, category: &str, current: &str, values: &[&str]) -> ConfigOptionView {
        ConfigOptionView {
            id: id.into(),
            category: Some(category.into()),
            current_value: Some(current.into()),
            values: values.iter().map(|v| (*v).to_owned()).collect(),
        }
    }

    fn info(modes: bool, options: Vec<ConfigOptionView>) -> NewSessionInfo {
        NewSessionInfo {
            id: AcpSessionId("s".into()),
            current_mode: modes.then(|| "ask".to_owned()),
            available_modes: if modes {
                vec![
                    ModeView {
                        id: "ask".into(),
                        name: "Ask".into(),
                    },
                    ModeView {
                        id: "code".into(),
                        name: "Code".into(),
                    },
                ]
            } else {
                vec![]
            },
            config_options: options,
        }
    }

    fn value(v: &ConfigValue) -> (ConfigValueStatus, Option<&str>, Option<ConfigValueSource>) {
        (v.status, v.value.as_deref(), v.source)
    }

    fn offering(modes: &[&str], options: Vec<ConfigOptionView>) -> NewSessionInfo {
        let mut i = info(false, options);
        i.available_modes = modes
            .iter()
            .map(|id| ModeView {
                id: (*id).into(),
                name: (*id).into(),
            })
            .collect();
        i
    }

    #[test]
    fn a_reviewer_gets_an_asking_mode_the_agent_offers() {
        let claude = [
            "auto",
            "default",
            "acceptEdits",
            "plan",
            "bypassPermissions",
        ];
        let codex = ["agent", "workspace-write", "read-only", "agent-full-access"];
        assert_eq!(reviewer_mode(&offering(&claude, vec![])), Some("default"));
        assert_eq!(reviewer_mode(&offering(&codex, vec![])), Some("read-only"));
        assert_eq!(
            reviewer_mode(&offering(&["default", "read-only"], vec![])),
            Some("read-only")
        );
        // Offered by the `mode` config option only.
        let by_option = |values: &[&str]| offering(&[], vec![option("m", "mode", "auto", values)]);
        assert_eq!(reviewer_mode(&by_option(&claude)), Some("default"));
        assert_eq!(reviewer_mode(&by_option(&codex)), Some("read-only"));
    }

    #[test]
    fn a_reviewer_gets_no_other_mode() {
        for modes in [
            &[][..],
            &["ask", "code"],
            &["Default", "Read-Only", "readonly", "default ", ""],
            &["auto", "agent", "workspace-write", "plan", "acceptEdits"],
        ] {
            assert_eq!(reviewer_mode(&offering(modes, vec![])), None, "{modes:?}");
            let by_option = vec![option("m", "mode", "auto", modes)];
            assert_eq!(reviewer_mode(&offering(&[], by_option)), None, "{modes:?}");
        }
        for category in ["Mode", "model", "speed"] {
            let other = vec![option("mode", category, "x", &["default", "read-only"])];
            assert_eq!(reviewer_mode(&offering(&[], other)), None, "{category}");
        }
    }

    #[test]
    fn modes_win_over_config_option_mode() {
        let i = info(true, vec![option("m", "mode", "code", &["ask", "code"])]);
        let p = snapshot_at_ready(
            &init(Some(json!({"name": "a", "version": "1.2.3"}))),
            &i,
            None,
        );
        assert_eq!(
            value(&p.permission_mode),
            (
                ConfigValueStatus::Reported,
                Some("ask"),
                Some(ConfigValueSource::AcpSessionModes)
            )
        );
        assert_eq!(
            value(&p.agent_version),
            (
                ConfigValueStatus::Reported,
                Some("1.2.3"),
                Some(ConfigValueSource::AcpAgentInfo)
            )
        );
        assert_eq!(p.trigger, ConfigTrigger::SessionReady);
        assert_eq!(p.requested_permission_mode, None);
    }

    #[test]
    fn config_option_mode_used_without_modes() {
        let i = info(
            false,
            vec![
                option("legacy", "Mode", "x", &["x"]),
                option("m", "mode", "ask", &["ask", "code"]),
                option("model", "model", "mock-model-a", &["mock-model-a"]),
                option("effort", "thought_level", "medium", &["low", "medium"]),
            ],
        );
        let p = snapshot_at_ready(&init(None), &i, None);
        let opt = Some(ConfigValueSource::AcpConfigOptions);
        assert_eq!(
            value(&p.permission_mode),
            (ConfigValueStatus::Reported, Some("ask"), opt)
        );
        assert_eq!(
            value(&p.model),
            (ConfigValueStatus::Reported, Some("mock-model-a"), opt)
        );
        assert_eq!(
            value(&p.effort),
            (ConfigValueStatus::Reported, Some("medium"), opt)
        );
        assert_eq!(p.agent_version, unknown());
        // A mode set through the config option keeps the source of that mechanism.
        let set = snapshot_at_ready(&init(None), &i, Some("code"));
        assert_eq!(
            value(&set.permission_mode),
            (ConfigValueStatus::Reported, Some("code"), opt)
        );
        assert_eq!(set.requested_permission_mode.as_deref(), Some("code"));
    }

    #[test]
    fn apply_update_ignores_identical_values() {
        let prev = snapshot_at_ready(&init(None), &info(true, vec![]), None);
        let same = json!({"sessionUpdate": "current_mode_update", "currentModeId": "ask"});
        assert_eq!(apply_update(&prev, &same), None);
        let other = json!({"sessionUpdate": "available_commands_update", "availableCommands": []});
        assert_eq!(apply_update(&prev, &other), None);
        let changed = json!({"sessionUpdate": "current_mode_update", "currentModeId": "code"});
        let next = apply_update(&prev, &changed).expect("a changed mode is reported");
        assert_eq!(next.trigger, ConfigTrigger::AgentUpdate);
        assert_eq!(next.permission_mode.value.as_deref(), Some("code"));
        assert_eq!(apply_update(&next, &changed), None);
        // A config option update that names no tracked category changes nothing.
        let speed = json!({"sessionUpdate": "config_option_update", "configOptions": [
            {"id": "speed", "category": "speed", "type": "select", "currentValue": "fast"}]});
        assert_eq!(apply_update(&next, &speed), None);
    }
}
