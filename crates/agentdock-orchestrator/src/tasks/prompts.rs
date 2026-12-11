//! Prompt templates the orchestrator sends (P8-3 §1 "Run", §5 steps 5.5 and 7).
//!
//! Pure text building: no I/O. The objective and issue are user input and are passed through
//! as they are (the session runtime redacts every prompt before it is stored).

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
}
