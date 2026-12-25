//! What the review phase shows (P8-3b step 6): the latest review session's verdict and findings,
//! the reviewer that is still open, and why the last round ended without a verdict.
//!
//! Every read of a stored verdict goes through [`latest_verdict`], so the view, the repair prompt
//! and "Proceed to PR" never disagree about which verdict counts.

use std::sync::Arc;

use agentdock_core::payload::session::{
    ReviewVerdict, ReviewVerdictError, SessionReviewVerdictRecordedPayload,
};
use agentdock_core::{TaskId, TaskState};
use agentdock_store::{TaskRow, Tx};
use serde::Serialize;

use super::verdict::{Finding, Verdict};
use super::verify::{hidden_in_path, shown_path};
use super::{blocking, lock, run_tx, TaskError, TaskGuard, TaskService};
use crate::publish::tested_checkpoint;
use crate::OrchestratorError;

/// Longest [`ReviewFailure::detail`], in characters.
const DETAIL_CHARS: usize = 500;

/// `review_findings`: what the Findings panel renders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FindingsView {
    /// The verdict of the task's latest review session; `None` when it has none.
    pub verdict: Option<VerdictView>,
    /// `None` exactly when the review commands would not refuse with `ReviewerRunning`.
    pub reviewer: Option<ReviewerStatus>,
    /// Why the task's last round ended without a usable verdict, while the task is in `review`.
    pub failure: Option<ReviewFailure>,
}

/// An AI verdict: never an approval (only the user's T28 is one).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerdictView {
    pub verdict: ReviewVerdict,
    /// Why the output was `unparseable`; `None` for the other verdicts.
    pub error: Option<ReviewVerdictError>,
    /// The commit the reviewer was briefed with.
    pub head_sha: String,
    /// The verdict belongs to the current stay in `review` and to the latest round, and its
    /// commit is the tested one. "Proceed to PR" needs `mergeable` and `current` (and checks the
    /// worktree itself, which this view does not read).
    pub current: bool,
    pub blocking: Vec<FindingView>,
    pub suggestions: Vec<FindingView>,
}

/// One finding as text to show. `file` is what the reviewer wrote: a label, never a path to open
/// without a scope check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FindingView {
    pub title: String,
    pub category: String,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ReviewerStatus {
    /// No round is in flight, but the reviewer session is still open (its shutdown failed): only
    /// pause or cancel closes it.
    pub close_failed: bool,
    /// The open reviewer reached the denial limit and is being stopped.
    pub denial_limit: bool,
    /// The round in flight is over (its verdict is stored, or it failed) and its reviewer is being
    /// closed: the view's `failure`, and its `verdict` if the round recorded one, are that round's
    /// own. Always `false` with `close_failed`.
    pub closing: bool,
}

/// Kept in memory, like [`VerifyHold`](super::VerifyHold): a failed launch or preparation writes
/// no task event, and a restart interrupts the task anyway. Cleared when a round starts or the
/// task leaves `review`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReviewFailure {
    pub code: ReviewFailureCode,
    /// The error's own text, redacted and cut; `None` when the code says it all.
    pub detail: Option<String>,
    /// The label of the agent to sign in to; `Some` exactly for `AuthRequired`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

/// IPC-only (mirrored by `findings_view.json` `failure_codes`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewFailureCode {
    /// No tested commit is recorded, so there is nothing to brief a reviewer with.
    NoTestedCommit,
    /// The brief, the worktree or the adapter was not available.
    PrepareFailed,
    /// The reviewer session did not start.
    LaunchFailed,
    /// The agent refused the launch with ACP `auth_required`: the user has to sign in first.
    AuthRequired,
    /// The reviewer did not end its turn in time and was stopped.
    TurnTimeout,
    /// The reviewer's result could not be stored.
    NotRecorded,
    /// The blocking verdict is stored, but the task could not be sent back.
    NotSentBack,
}

impl ReviewFailureCode {
    pub const ALL: [Self; 7] = [
        Self::NoTestedCommit,
        Self::PrepareFailed,
        Self::LaunchFailed,
        Self::AuthRequired,
        Self::TurnTimeout,
        Self::NotRecorded,
        Self::NotSentBack,
    ];
}

impl ReviewFailureCode {
    /// The round that failed recorded a verdict of its own; for the others, the latest stored
    /// verdict is an earlier round's.
    fn has_own_verdict(self) -> bool {
        match self {
            Self::TurnTimeout | Self::NotSentBack => true,
            Self::NoTestedCommit
            | Self::PrepareFailed
            | Self::LaunchFailed
            | Self::AuthRequired
            | Self::NotRecorded => false,
        }
    }
}

/// A stored verdict. `findings`: the verdict's canonical JSON read back; `None` for an
/// `unparseable` verdict.
pub(crate) struct RecordedVerdict {
    pub(crate) seq: i64,
    /// The review session it is of.
    pub(crate) session: String,
    pub(crate) payload: SessionReviewVerdictRecordedPayload,
    pub(crate) findings: Option<Verdict>,
}

fn sqlite(e: impl Into<agentdock_store::Error>) -> TaskError {
    TaskError::Store(e.into())
}

fn unreadable(what: &str) -> TaskError {
    TaskError::Session(OrchestratorError::Internal(format!(
        "stored {what} is not readable"
    )))
}

/// The verdict of the task's latest review session (`None`: it has none, whatever an earlier
/// reviewer said).
pub(crate) fn latest_verdict(
    tx: &Tx<'_>,
    task: &TaskId,
) -> Result<Option<RecordedVerdict>, TaskError> {
    verdict_before(tx, task, i64::MAX)
}

/// What [`latest_verdict`] was just before the event `before`.
pub(super) fn verdict_before(
    tx: &Tx<'_>,
    task: &TaskId,
    before: i64,
) -> Result<Option<RecordedVerdict>, TaskError> {
    let mut stmt = tx
        .sql()
        .prepare(
            "SELECT seq, json_extract(envelope_json, '$.payload'), session_id FROM events \
             WHERE task_id = ?1 AND type = 'session.review_verdict_recorded' \
             AND seq < CAST(?2 AS INTEGER) \
             AND session_id = (SELECT e.session_id FROM events e JOIN sessions s \
             ON s.session_id = e.session_id WHERE e.task_id = ?1 AND s.role = 'review' \
             AND e.type = 'session.created' AND e.seq < CAST(?2 AS INTEGER) \
             ORDER BY e.seq DESC LIMIT 1) ORDER BY seq DESC LIMIT 1",
        )
        .map_err(sqlite)?;
    let row: Option<(i64, String, String)> = stmt
        .query_map([task.as_str(), &before.to_string()], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .map_err(sqlite)?
        .next()
        .transpose()
        .map_err(sqlite)?;
    let Some((seq, payload, session)) = row else {
        return Ok(None);
    };
    let payload: SessionReviewVerdictRecordedPayload =
        serde_json::from_str(&payload).map_err(|_| unreadable("verdict"))?;
    let findings = match (payload.verdict, &payload.summary_id) {
        (ReviewVerdict::Unparseable, _) => None,
        (_, None) => return Err(unreadable("verdict summary")),
        (_, Some(summary)) => {
            let text: Option<String> = tx
                .sql()
                .query_row(
                    "SELECT (SELECT json_extract(envelope_json, '$.payload.content.text') \
                     FROM events WHERE task_id = ?1 AND type = 'session.summary_recorded' \
                     AND json_extract(envelope_json, '$.payload.summary_id') = ?2 LIMIT 1)",
                    [task.as_str(), summary.as_str()],
                    |r| r.get(0),
                )
                .map_err(sqlite)?;
            let parsed = text.and_then(|t| serde_json::from_str(&t).ok());
            Some(parsed.ok_or_else(|| unreadable("verdict summary"))?)
        }
    };
    Ok(Some(RecordedVerdict {
        seq,
        session,
        payload,
        findings,
    }))
}

/// Whether `verdict` was recorded in the task's current stay in `review`.
pub(crate) fn in_current_review(
    tx: &Tx<'_>,
    row: &TaskRow,
    verdict: &RecordedVerdict,
) -> Result<bool, TaskError> {
    let entered: i64 = tx
        .sql()
        .query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM events WHERE task_id = ?1 \
             AND type = 'task.state_changed' \
             AND json_extract(envelope_json, '$.payload.to') = 'review'",
            [row.id.as_str()],
            |r| r.get(0),
        )
        .map_err(sqlite)?;
    Ok(row.state == TaskState::Review && verdict.seq > entered)
}

/// The reviewer's text without control, bidi and invisible characters (line breaks and tabs
/// stay).
pub(super) fn clean_text(text: &str) -> String {
    text.chars()
        .filter(|c| matches!(c, '\n' | '\t') || !hidden_in_path(*c))
        .collect()
}

fn finding_view(f: &Finding) -> FindingView {
    FindingView {
        title: clean_text(&f.title),
        category: f.category.clone(),
        file: f.file.as_deref().map(shown_path),
        line: f.line,
        detail: clean_text(&f.detail),
    }
}

fn open_reviewer_tripped(tx: &Tx<'_>, task: &TaskId) -> Result<bool, TaskError> {
    tx.sql()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM events e JOIN sessions s ON s.session_id = e.session_id \
             WHERE s.task_id = ?1 AND s.role = 'review' AND s.state NOT IN ('closed', 'failed') \
             AND e.type = 'session.denial_limit_reached')",
            [task.as_str()],
            |r| r.get(0),
        )
        .map_err(sqlite)
}

impl TaskService {
    /// The Findings panel's data. Without the task lock: a step 2 that is closing a reviewer may
    /// hold it for seconds, and every review command checks again under it. A failed round may
    /// write no event, so the caller asks again while `reviewer` is not `None`.
    pub async fn review_findings(&self, task: &TaskId) -> Result<FindingsView, TaskError> {
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        let this = self.clone();
        blocking(move || {
            run_tx(&store, |tx| {
                let row = tx.task(&id)?.ok_or(TaskError::NotFound)?;
                // Before the status: a round that ends in between is then `None` or
                // `close_failed`, never one that still runs.
                let in_flight = lock(&this.inner.reviews_in_flight)
                    .get(&id)
                    .and_then(|r| r.reviewer.clone());
                let status = this.reviewer_status_in(tx, &id)?;
                let failure = lock(&this.inner.review_failures)
                    .get(&id)
                    .filter(|_| row.state == TaskState::Review)
                    .cloned();
                let recorded = latest_verdict(tx, &id)?;
                let own_verdict = recorded.as_ref().is_some_and(|v| {
                    in_flight
                        .as_ref()
                        .is_some_and(|s| s.as_str() == v.session.as_str())
                });
                let reviewer = match status {
                    None => None,
                    Some(close_failed) => Some(ReviewerStatus {
                        close_failed,
                        denial_limit: open_reviewer_tripped(tx, &id)?,
                        // A new round clears the failure before it is registered.
                        closing: !close_failed && (own_verdict || failure.is_some()),
                    }),
                };
                let verdict = match recorded {
                    None => None,
                    Some(v) => {
                        let current =
                            reviewer.is_none() && this.verdict_is_current(tx, &row, &v)?;
                        let found = v.findings.unwrap_or(Verdict {
                            verdict: v.payload.verdict,
                            blocking: Vec::new(),
                            suggestions: Vec::new(),
                        });
                        Some(VerdictView {
                            verdict: v.payload.verdict,
                            error: v.payload.error,
                            head_sha: v.payload.head_sha.as_str().to_owned(),
                            current,
                            blocking: found.blocking.iter().map(finding_view).collect(),
                            suggestions: found.suggestions.iter().map(finding_view).collect(),
                        })
                    }
                };
                Ok(FindingsView {
                    verdict,
                    reviewer,
                    failure,
                })
            })
        })
        .await
    }

    /// `verdict` is of the current stay in `review`, about the commit the checks tested, and no
    /// later round failed.
    pub(crate) fn verdict_is_current(
        &self,
        tx: &Tx<'_>,
        row: &TaskRow,
        verdict: &RecordedVerdict,
    ) -> Result<bool, TaskError> {
        let superseded = lock(&self.inner.review_failures)
            .get(&row.id)
            .is_some_and(|f| !f.code.has_own_verdict());
        if superseded {
            return Ok(false);
        }
        let tested = tested_checkpoint(tx, &row.id)?.and_then(|(sha, _)| sha);
        Ok(in_current_review(tx, row, verdict)?
            && tested.is_some_and(|t| t.eq_ignore_ascii_case(verdict.payload.head_sha.as_str())))
    }

    /// Records why the task's round ended without a usable verdict. The guard proves the task
    /// lock is held; the caller checked that the round is still the task's current one.
    pub(crate) fn set_review_failure(
        &self,
        guard: &TaskGuard,
        code: ReviewFailureCode,
        error: Option<&TaskError>,
    ) {
        self.set_review_failure_of(guard, code, error, None);
    }

    /// [`TaskService::set_review_failure`] with [`ReviewFailure::agent`].
    pub(super) fn set_review_failure_of(
        &self,
        guard: &TaskGuard,
        code: ReviewFailureCode,
        error: Option<&TaskError>,
        agent: Option<String>,
    ) {
        let detail = error.map(|e| {
            let text = self.inner.deps.redactor.redact_text(&e.to_string()).value;
            clean_text(&text).chars().take(DETAIL_CHARS).collect()
        });
        let failure = ReviewFailure {
            code,
            detail,
            agent,
        };
        lock(&self.inner.review_failures).insert(guard.task.clone(), failure);
    }

    pub(crate) fn clear_review_failure(&self, guard: &TaskGuard) {
        lock(&self.inner.review_failures).remove(&guard.task);
    }
}
