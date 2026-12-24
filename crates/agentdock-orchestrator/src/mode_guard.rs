//! Keeps an Antigravity session in `default` mode (P3-12 §1): which `session/update`s count as
//! leaving it, how often that is allowed, and when a reset is due. Pure; the event loop of
//! `session_runtime` sends the reset and ends the session.

use serde_json::Value;

/// Resets per session; the report after the last one ends the session.
pub(crate) const MAX_MODE_RESETS: u32 = 3;

#[derive(Debug)]
pub(crate) struct ModeGuard {
    required: &'static str,
    reports: u32,
    /// The other mode the agent is known to be in; cleared when it is back.
    away: Option<String>,
    wanted: bool,
    in_flight: bool,
}

enum Report {
    /// `current_mode_update`.
    Mode(String),
    /// The `mode` option of a `config_option_update`. ACP repeats every option on any change, so
    /// it may only mirror a mode already reported.
    Option(String),
}

fn report_of(update: &Value) -> Option<Report> {
    match update.get("sessionUpdate").and_then(Value::as_str)? {
        "current_mode_update" => {
            let id = update.get("currentModeId").and_then(Value::as_str)?;
            Some(Report::Mode(id.to_owned()))
        }
        "config_option_update" => {
            let options = update.get("configOptions").and_then(Value::as_array)?;
            let mode = options
                .iter()
                .find(|o| o.get("category").and_then(Value::as_str) == Some("mode"))?;
            let value = mode.get("currentValue").and_then(Value::as_str)?;
            Some(Report::Option(value.to_owned()))
        }
        _ => None,
    }
}

impl ModeGuard {
    pub(crate) fn new(required: &'static str) -> Self {
        Self {
            required,
            reports: 0,
            away: None,
            wanted: false,
            in_flight: false,
        }
    }

    /// The other mode `update` reports, if any; a reset is due then.
    pub(crate) fn observe(&mut self, update: &Value) -> Option<String> {
        let (mode, mirror) = match report_of(update)? {
            Report::Mode(mode) => (mode, false),
            Report::Option(mode) => {
                let mirror = self.away.as_deref() == Some(mode.as_str());
                (mode, mirror)
            }
        };
        if mode == self.required {
            self.away = None;
            return None;
        }
        if mirror {
            return None;
        }
        self.reports += 1;
        self.wanted = true;
        self.away = Some(mode.clone());
        Some(mode)
    }

    pub(crate) fn exhausted(&self) -> bool {
        self.reports > MAX_MODE_RESETS
    }

    /// The agent is, or may be, in another mode: no prompt may be sent.
    pub(crate) fn away(&self) -> bool {
        self.wanted || self.in_flight
    }

    /// True when a reset must be sent now. One at a time: reports that arrive while one is
    /// unanswered share the next one.
    pub(crate) fn start(&mut self) -> bool {
        let start = self.wanted && !self.in_flight;
        if start {
            self.wanted = false;
            self.in_flight = true;
        }
        start
    }

    /// The agent accepted the reset. True when it reported no other mode since it was sent.
    pub(crate) fn accepted(&mut self) -> bool {
        self.in_flight = false;
        if self.wanted {
            return false;
        }
        self.away = None;
        true
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use serde_json::json;

    fn mode(id: &str) -> Value {
        json!({"sessionUpdate": "current_mode_update", "currentModeId": id})
    }

    fn option(value: &str) -> Value {
        json!({"sessionUpdate": "config_option_update", "configOptions": [
            {"id": "model", "category": "model", "currentValue": "m"},
            {"id": "x", "category": "mode", "currentValue": value}]})
    }

    fn guard() -> ModeGuard {
        ModeGuard::new("default")
    }

    #[test]
    fn default_and_other_updates_are_not_reports() {
        let mut g = guard();
        for update in [
            mode("default"),
            option("default"),
            json!({"sessionUpdate": "agent_message_chunk", "currentModeId": "auto"}),
            json!({"sessionUpdate": "config_option_update", "configOptions": [
                {"id": "mode", "category": "Mode", "currentValue": "auto"}]}),
        ] {
            assert_eq!(g.observe(&update), None, "{update}");
        }
        assert!(!g.away() && !g.start());
    }

    #[test]
    fn the_fourth_report_exhausts_the_guard() {
        let mut g = guard();
        for _ in 0..MAX_MODE_RESETS {
            assert_eq!(g.observe(&mode("auto")).as_deref(), Some("auto"));
            assert!(g.start() && !g.exhausted());
            assert!(g.accepted() && !g.away());
        }
        g.observe(&mode("plan"));
        assert!(g.exhausted());
    }

    #[test]
    fn a_report_during_a_reset_needs_one_more() {
        let mut g = guard();
        g.observe(&mode("auto"));
        assert!(g.start());
        g.observe(&mode("plan"));
        g.observe(&mode("auto"));
        assert!(!g.start(), "one reset at a time");
        assert!(!g.accepted(), "the agent switched again meanwhile");
        assert!(g.away() && g.start());
        assert!(g.accepted() && !g.away());
    }

    #[test]
    fn a_mirrored_option_counts_once_but_a_new_one_counts() {
        let mut g = guard();
        g.observe(&mode("auto"));
        assert_eq!(g.observe(&option("auto")), None);
        assert_eq!(g.reports, 1);
        assert_eq!(g.observe(&option("plan")).as_deref(), Some("plan"));
        assert!(g.start());
        g.accepted();
        assert_eq!(g.observe(&option("plan")).as_deref(), Some("plan"));
        assert_eq!(g.reports, 3);
    }
}
