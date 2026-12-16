//! Prompt templates the orchestrator sends (P8-3 §1 "Run", §5 steps 5.5 and 7).
//!
//! Pure text building: no I/O. The objective and issue are user input and are passed through
//! as they are (the session runtime redacts every prompt before it is stored). What is sent to
//! the agent is not redacted by the runtime, so [`repair_section`] redacts the logs it quotes.

use agentdock_core::redact::Redactor;

/// The fixed instruction block of every orchestrator prompt to a coding session.
pub const BOUNDARIES: &str = "Rules for this task:\n\
- Work only inside the current directory (this task's own worktree).\n\
- Do not push, do not merge and do not open pull requests: AgentDock does those after the user approves.\n\
- When you are done, say so. The user decides when the implementation is done; checks run after that.";

/// The first prompt of a new task (`origin: orchestrator`): the objective, the issue title and
/// URL when there is one, and [`BOUNDARIES`].
pub fn first_prompt(objective: &str, issue: Option<(&str, &str)>) -> String {
    let mut out = String::with_capacity(objective.len() + BOUNDARIES.len() + 128);
    out.push_str(objective);
    out.push_str("\n\n");
    if let Some((title, url)) = issue {
        out.push_str("GitHub issue: ");
        out.push_str(title);
        if !url.is_empty() {
            out.push_str(" (");
            out.push_str(url);
            out.push(')');
        }
        out.push_str("\n\n");
    }
    out.push_str(BOUNDARIES);
    out
}

/// The first prompt of a session that replaces an earlier one after a pause, crash, agent exit
/// or retry (`origin: handoff`): the objective again, a note that earlier work is already in the
/// worktree, and [`BOUNDARIES`].
pub fn handoff_prompt(objective: &str, issue_url: Option<&str>) -> String {
    let mut out = String::with_capacity(objective.len() + BOUNDARIES.len() + 256);
    out.push_str("This task is being continued in a new session. Earlier work is already in the current directory: inspect it before changing anything.\n\nObjective:\n");
    out.push_str(objective);
    out.push_str("\n\n");
    if let Some(url) = issue_url.filter(|u| !u.is_empty()) {
        out.push_str("GitHub issue: ");
        out.push_str(url);
        out.push_str("\n\n");
    }
    out.push_str(BOUNDARIES);
    out
}

/// Bytes of a check's log that [`repair_section`] quotes: the last ones (P8-3 §1 "Repair loop").
pub const REPAIR_LOG_TAIL_BYTES: usize = 8 * 1024;

/// One failed check of a verifying round, as the repair prompt names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FailedCheck {
    pub name: String,
    pub exit_code: Option<i64>,
    /// The check's stored log (already redacted when it was stored); `None` when it cannot be
    /// read. Only its last [`REPAIR_LOG_TAIL_BYTES`] bytes are quoted.
    pub log: Option<Vec<u8>>,
}

/// The last [`REPAIR_LOG_TAIL_BYTES`] bytes of `log` as text, starting at a character boundary,
/// and whether anything was cut.
fn log_tail(log: &[u8]) -> (String, bool) {
    let cut = log.len().saturating_sub(REPAIR_LOG_TAIL_BYTES);
    let mut start = cut;
    while start < log.len() && log.get(start).is_some_and(|b| b & 0xC0 == 0x80) {
        start += 1;
    }
    let tail = log.get(start..).unwrap_or_default();
    (String::from_utf8_lossy(tail).replace("\r\n", "\n"), cut > 0)
}

/// The part of a repair prompt that names the failed checks (T22; P8-3b's T27 and P8-4's T38
/// prompts add their own text through the same relaunch path). Each check: its name, exit code
/// and the redacted last [`REPAIR_LOG_TAIL_BYTES`] bytes of its log. The tail is cut first (the
/// stored log was redacted whole when it was written, so a cut cannot split a secret) and
/// redacted again here: what reaches the agent is never the raw log.
pub fn repair_section(redactor: &Redactor, failed: &[FailedCheck]) -> String {
    let mut out = String::from(
        "These checks failed on your last change. Fix the cause in the current directory and say \
         when you are done again; do not disable, skip or weaken a check.",
    );
    for check in failed {
        out.push_str("\n\nCheck: ");
        out.push_str(&redactor.redact_text(&check.name).value);
        out.push_str("\nExit code: ");
        match check.exit_code {
            Some(code) => out.push_str(&code.to_string()),
            None => out.push_str("unknown"),
        }
        match &check.log {
            Some(log) => {
                let (tail, cut) = log_tail(log);
                out.push_str(if cut {
                    "\nLast part of its log (redacted, cut to the last 8192 bytes):\n--- log ---\n"
                } else {
                    "\nIts log (redacted):\n--- log ---\n"
                });
                out.push_str(&redactor.redact_text(&tail).value);
                out.push_str("\n--- end of log ---");
            }
            None => out.push_str("\nIts log is not available."),
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn first_prompt_has_objective_issue_and_boundaries() {
        let p = first_prompt(
            "Fix the parser",
            Some(("Parser crash", "https://github.com/o/r/issues/7")),
        );
        assert!(p.starts_with("Fix the parser\n"));
        assert!(p.contains("Parser crash (https://github.com/o/r/issues/7)"));
        assert!(p.contains("Do not push, do not merge and do not open pull requests"));
        assert!(p.contains("Work only inside the current directory"));
        let p = first_prompt("x", None);
        assert!(!p.contains("GitHub issue"));
    }

    #[test]
    fn handoff_prompt_repeats_objective_and_boundaries() {
        let p = handoff_prompt("Fix the parser", Some("https://github.com/o/r/issues/7"));
        assert!(p.contains("continued in a new session"));
        assert!(p.contains("Fix the parser"));
        assert!(p.contains("https://github.com/o/r/issues/7"));
        assert!(p.ends_with(BOUNDARIES));
    }

    fn check(name: &str, log: Option<Vec<u8>>) -> FailedCheck {
        FailedCheck {
            name: name.into(),
            exit_code: Some(3),
            log,
        }
    }

    #[test]
    fn repair_section_quotes_only_the_redacted_tail() {
        let secret = format!("ghp_{}", "0".repeat(36));
        let mut log = b"HEAD-MARK ".to_vec();
        log.extend(std::iter::repeat_n(b'x', 20_000));
        log.extend(format!(" token={secret} END-MARK").bytes());
        let text = repair_section(&Redactor::new(&[], &[]), &[check("unit", Some(log))]);
        assert!(text.contains("Check: unit\nExit code: 3\n"));
        assert!(text.contains("END-MARK"), "the end of the log is kept");
        assert!(!text.contains("HEAD-MARK"), "the head of a long log is cut");
        assert!(!text.contains(&secret), "{text}");
        assert!(text.contains("[REDACTED"), "{text}");
        let quoted = text.split("--- log ---\n").nth(1).unwrap();
        assert!(
            quoted.len() < REPAIR_LOG_TAIL_BYTES + 128,
            "{}",
            quoted.len()
        );
    }

    #[test]
    fn repair_section_redacts_the_name_and_survives_a_missing_log() {
        let secret = format!("ghp_{}", "0".repeat(36));
        let mut unknown = check(&format!("lint {secret}"), None);
        unknown.exit_code = None;
        let text = repair_section(&Redactor::new(&[], &[]), &[unknown]);
        assert!(!text.contains(&secret), "{text}");
        assert!(text.contains("Exit code: unknown"));
        assert!(text.contains("Its log is not available."));
    }

    #[test]
    fn repair_log_tail_starts_on_a_character_boundary() {
        let log: Vec<u8> = "你好".repeat(5_000).into_bytes();
        let (tail, cut) = log_tail(&log);
        assert!(cut);
        assert!(!tail.contains('\u{FFFD}'));
        assert!(tail.len() <= REPAIR_LOG_TAIL_BYTES);
        assert!(tail.len() > REPAIR_LOG_TAIL_BYTES - 3);
        let (short, cut) = log_tail(b"short");
        assert_eq!((short.as_str(), cut), ("short", false));
    }
}
