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

/// What a reviewer is told (P8-3b step 1, ADR-0002 PRL-2): the task's objective and issue, the
/// branch and the tested commit, a diff summary, the latest check results and fixed focus notes.
/// Never the implementer's transcript or self-assessment, and never [`BOUNDARIES`].
pub struct ReviewBrief<'a> {
    pub objective: &'a str,
    /// Issue title and URL.
    pub issue: Option<(&'a str, &'a str)>,
    pub branch: &'a str,
    /// The commit the checks tested.
    pub head_sha: &'a str,
    /// The worktree's HEAD when it is not `head_sha` (the review still runs, Q5).
    pub moved_head: Option<&'a str>,
    /// One line per changed file, already cut and cleaned by the caller.
    pub diff: &'a [String],
    pub diff_capped: bool,
    /// The changed-file list could not be read (not the same as an empty one).
    pub diff_unreadable: bool,
    /// One line per check (its latest run).
    pub checks: &'a [String],
    pub nonce: &'a str,
}

/// The reviewer's focus notes, the same for every task.
pub const REVIEW_FOCUS: &str = "Review focus:\n\
- Does the change do what the objective asks, and nothing unrelated?\n\
- Bugs, regressions and unhandled error paths in the changed code.\n\
- Missing or weak tests for the new behavior.\n\
- Security: untrusted input, secrets, permissions, destructive operations.\n\
You are read-only: inspect files, but do not edit, write, delete, run builds or run git commands that change anything. Requests to change anything are denied.";

/// The first prompt of a reviewer session (`origin: orchestrator`). The block format shows the
/// nonce as the placeholder `NONCE`, so an echo of the format is never a block; the one line that
/// starts with `Verdict nonce:` is the last one.
pub fn review_brief(b: &ReviewBrief<'_>) -> String {
    let mut out = String::with_capacity(b.objective.len() + 2048);
    out.push_str("You are the independent reviewer of a change another agent made for the objective below. Review the change in the current directory (the task's worktree) and give a verdict.\n\nObjective:\n");
    out.push_str(b.objective);
    out.push_str("\n\n");
    if let Some((title, url)) = b.issue {
        out.push_str("GitHub issue: ");
        out.push_str(title);
        if !url.is_empty() {
            out.push_str(" (");
            out.push_str(url);
            out.push(')');
        }
        out.push_str("\n\n");
    }
    out.push_str("Branch: ");
    out.push_str(b.branch);
    out.push_str("\nTested commit: ");
    out.push_str(b.head_sha);
    out.push('\n');
    if let Some(head) = b.moved_head {
        out.push_str("Note: the worktree HEAD is now ");
        out.push_str(head);
        out.push_str(", not the tested commit; review what the worktree holds and say so if the difference matters.\n");
    }
    out.push_str("\nChanged files:\n");
    if b.diff_unreadable {
        out.push_str("(the changed-file list could not be read; inspect the worktree)\n");
    } else if b.diff.is_empty() {
        out.push_str("(none listed)\n");
    }
    for line in b.diff {
        out.push_str(line);
        out.push('\n');
    }
    if b.diff_capped {
        out.push_str("(the list is cut; inspect the worktree for the rest)\n");
    }
    out.push_str("\nCheck results:\n");
    if b.checks.is_empty() {
        out.push_str("(none)\n");
    }
    for line in b.checks {
        out.push_str(line);
        out.push('\n');
    }
    out.push('\n');
    out.push_str(REVIEW_FOCUS);
    out.push_str("\n\nEnd your last reply with exactly one block, with the nonce given on the last line of this message in place of NONCE, and nothing after the end line:\n<<<AGENTDOCK-VERDICT NONCE>>>\n{\"verdict\": \"mergeable\" or \"blocking\", \"blocking\": [finding, ...], \"suggestions\": [finding, ...]}\n<<<END-AGENTDOCK-VERDICT NONCE>>>\nA finding is {\"title\": \"...\", \"category\": \"lowercase_letters_and_underscores\", \"file\": \"path\", \"line\": 1, \"detail\": \"...\"}; file, line and detail are optional. \"mergeable\" needs an empty blocking list; \"blocking\" needs at least one blocking finding.\n\nVerdict nonce: ");
    out.push_str(b.nonce);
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

    #[test]
    fn review_brief_has_the_allowed_parts_only() {
        let diff = ["modified a.rs (+1 -0)".to_owned()];
        let checks = ["unit: passed".to_owned()];
        let p = review_brief(&ReviewBrief {
            objective: "Fix the parser",
            issue: Some(("Parser crash", "https://github.com/o/r/issues/7")),
            branch: "agentdock/t1",
            head_sha: "0123456789abcdef0123456789abcdef01234567",
            moved_head: None,
            diff: &diff,
            diff_capped: false,
            diff_unreadable: false,
            checks: &checks,
            nonce: "0123456789abcdef",
        });
        for want in [
            "Fix the parser",
            "Parser crash (https://github.com/o/r/issues/7)",
            "Branch: agentdock/t1",
            "Tested commit: 0123456789abcdef0123456789abcdef01234567",
            "modified a.rs (+1 -0)",
            "unit: passed",
            "<<<AGENTDOCK-VERDICT NONCE>>>",
        ] {
            assert!(p.contains(want), "{want}");
        }
        assert!(!p.contains(BOUNDARIES));
        assert!(!p.contains("Do not push"));
        // One line starts with the nonce directive, and it is the last one.
        let lines: Vec<&str> = p
            .lines()
            .filter(|l| l.starts_with("Verdict nonce"))
            .collect();
        assert_eq!(lines, ["Verdict nonce: 0123456789abcdef"]);
        assert!(p.ends_with("Verdict nonce: 0123456789abcdef"));
        // The format example is no block of any nonce.
        assert!(!p.contains("<<<AGENTDOCK-VERDICT 0123456789abcdef>>>"));
    }
}
