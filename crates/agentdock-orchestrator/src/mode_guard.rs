//! Keeps a session in the mode AgentDock requires: `default` for Antigravity (P3-12 §1), an asking
//! mode for every review session (P3-10 §1). Which `session/update`s count as leaving it, how
//! often that is allowed, and when a reset is due. Pure; the event loop of `session_runtime` sends
//! the reset and ends the session.

use serde_json::Value;

/// Switches per session that are undone; the one after the last ends the session.
pub(crate) const MAX_MODE_RESETS: u32 = 3;

#[derive(Debug)]
pub(crate) struct ModeGuard {
    required: &'static str,
    reports: u32,
    /// The last switch to another mode; cleared when the agent is back.
    away: Option<Away>,
    wanted: bool,
    in_flight: bool,
}

/// One switch may be reported in both ways, in either order; each way is one report of it.
#[derive(Debug)]
struct Away {
    mode: String,
    by_update: bool,
    by_option: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    /// `current_mode_update`.
    Update,
    /// The `mode` option of a `config_option_update`. ACP repeats every option on any change.
    Option,
}

fn report_of(update: &Value) -> Option<(Way, &str)> {
    match update.get("sessionUpdate").and_then(Value::as_str)? {
        "current_mode_update" => {
            let id = update.get("currentModeId").and_then(Value::as_str)?;
            Some((Way::Update, id))
        }
        "config_option_update" => {
            let options = update.get("configOptions").and_then(Value::as_array)?;
            let mode = options
                .iter()
                .find(|o| o.get("category").and_then(Value::as_str) == Some("mode"))?;
            let value = mode.get("currentValue").and_then(Value::as_str)?;
            Some((Way::Option, value))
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

    /// The other mode `update` reports, unless it only repeats the last switch; a reset is due
    /// then. While a reset is unanswered a repeat may also be a new switch to the same mode, so
    /// it asks for one more reset although it does not count.
    pub(crate) fn observe(&mut self, update: &Value) -> Option<String> {
        let (way, mode) = report_of(update)?;
        if mode == self.required {
            self.away = None;
            return None;
        }
        if let Some(away) = self.away.as_mut().filter(|a| a.mode == mode) {
            let seen = match way {
                Way::Update => &mut away.by_update,
                Way::Option => &mut away.by_option,
            };
            let first = !std::mem::replace(seen, true);
            if first || (way == Way::Option && !self.in_flight) {
                self.wanted = true;
                return None;
            }
        }
        self.reports += 1;
        self.wanted = true;
        self.away = Some(Away {
            mode: mode.to_owned(),
            by_update: way == Way::Update,
            by_option: way == Way::Option,
        });
        Some(mode.to_owned())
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
    fn a_switch_reported_in_both_ways_counts_once_in_either_order() {
        for [first, second] in [
            [mode("auto"), option("auto")],
            [option("auto"), mode("auto")],
        ] {
            // Both before the reset is sent.
            let mut g = guard();
            assert_eq!(g.observe(&first).as_deref(), Some("auto"));
            assert_eq!(g.observe(&second), None, "{second}");
            assert_eq!(g.observe(&option("auto")), None, "the options are repeated");
            assert_eq!(g.reports, 1);
            assert!(g.start() && g.accepted(), "one reset is enough");

            // The second one while the reset is unanswered: one report, but one more reset.
            let mut g = guard();
            g.observe(&first);
            assert!(g.start());
            assert_eq!(g.observe(&second), None, "{second}");
            assert_eq!(g.reports, 1);
            assert!(!g.accepted(), "the agent may have switched again: {second}");
            assert!(g.away() && g.start());
            assert!(g.accepted() && !g.away());
        }
    }

    /// Only the first repeat may be the same switch: an agent that answers every reset with
    /// another report must run out of resets.
    #[test]
    fn repeated_options_during_resets_exhaust_the_guard() {
        let mut g = guard();
        g.observe(&mode("auto"));
        g.observe(&option("auto"));
        for reports in 2..=MAX_MODE_RESETS + 1 {
            assert!(g.start() && !g.exhausted());
            assert_eq!(g.observe(&option("auto")).as_deref(), Some("auto"));
            assert_eq!(g.reports, reports);
            assert!(!g.accepted());
        }
        assert!(g.exhausted());
    }

    #[test]
    fn another_switch_counts_however_it_is_reported() {
        // To another mode, by the option only.
        let mut g = guard();
        g.observe(&mode("auto"));
        assert_eq!(g.observe(&option("plan")).as_deref(), Some("plan"));
        // To the same mode after the reset was accepted.
        assert!(g.start() && g.accepted());
        assert_eq!(g.observe(&option("plan")).as_deref(), Some("plan"));
        assert_eq!(g.reports, 3);
        // To the same mode after the agent reported `default` while the reset is unanswered.
        for (back, again) in [
            (mode("default"), option("auto")),
            (option("default"), mode("auto")),
        ] {
            let mut g = guard();
            g.observe(&mode("auto"));
            assert!(g.start());
            assert_eq!(g.observe(&back), None);
            assert_eq!(g.observe(&again).as_deref(), Some("auto"), "{again}");
            assert_eq!(g.reports, 2);
            assert!(!g.accepted());
        }
    }
}
