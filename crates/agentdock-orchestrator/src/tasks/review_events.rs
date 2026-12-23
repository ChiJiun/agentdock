//! The events a reviewer's verdict becomes (P8-3b steps 3 and 4), written in one transaction:
//! a summary of the review session and the `session.review_verdict_recorded` that points at it.
//!
//! Who writes what (the store's projector enforces the first two):
//! - an `agent_generated` summary comes from the **adapter** (the text is the agent's, parsed);
//! - the host's own summary (`host_generated`) and the verdict come from the **orchestrator**;
//! - the verdict never moves the task: T28 stays the user's.

use agentdock_core::payload::common::{SummaryPurpose, SummarySource, TextOrRef};
use agentdock_core::payload::session::{
    ReviewVerdict, ReviewVerdictError, SessionReviewVerdictRecordedPayload,
    SessionSummaryRecordedPayload,
};
use std::collections::BTreeSet;

use agentdock_core::redact::{RedactionRule, Redactor, MAX_TEXT_CHARS, REDACTION_POLICY_VERSION};
use agentdock_core::{
    Actor, ActorKind, AdapterId, EventBody, EventEnvelope, GitSha, ProjectId, Redaction, SessionId,
    SummaryId, TaskId, Timestamp,
};
use agentdock_store::{NewEvent, Store, Tx};

use super::verdict::{Finding, Verdict};
use super::TaskError;

/// Which reviewer session the verdict belongs to and what it was briefed with.
#[derive(Debug, Clone)]
pub struct VerdictContext {
    pub project_id: ProjectId,
    pub task_id: TaskId,
    pub session_id: SessionId,
    /// The adapter of the review session: the actor id of the `agent_generated` summary.
    pub adapter_id: AdapterId,
    /// The commit the reviewer was briefed with.
    pub head_sha: GitSha,
}

/// What [`write_verdict`] recorded (after a canonical JSON that is too large became
/// `unparseable{too_large}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerdictRecorded {
    pub verdict: ReviewVerdict,
    pub error: Option<ReviewVerdictError>,
    pub blocking_count: u32,
    pub suggestion_count: u32,
    pub summary_id: SummaryId,
}

/// The stable name of an error kind: the P2-8c wire value, spelled out so that a new kind fails
/// to compile here, and compared with the serde name by a test.
pub fn error_kind(kind: ReviewVerdictError) -> &'static str {
    match kind {
        ReviewVerdictError::NoBlock => "no_block",
        ReviewVerdictError::MultipleBlocks => "multiple_blocks",
        ReviewVerdictError::WrongNonce => "wrong_nonce",
        ReviewVerdictError::BadJson => "bad_json",
        ReviewVerdictError::Inconsistent => "inconsistent",
        ReviewVerdictError::TooLarge => "too_large",
        ReviewVerdictError::TurnNotEnded => "turn_not_ended",
        ReviewVerdictError::DenialLimit => "denial_limit",
    }
}

/// The verdict as the summary stores it: the struct's JSON in field order, so equal verdicts
/// give equal text. It does not redact: the redactor sees the delta's raw text, but this JSON
/// holds the parsed strings, where a `\u0073k-ant-...` escape has become plain text. Callers
/// store [`redact_verdict`]'s result, which [`write_verdict`] does.
pub fn canonical_json(verdict: &Verdict) -> String {
    // A derived `Serialize` of strings, numbers and options does not fail.
    serde_json::to_string(verdict).unwrap_or_default()
}

/// The verdict with every string of every finding passed through `redactor`, and the rules that
/// fired. The strings are the decoded ones, so a JSON escape of a secret is caught here and not
/// by the redactor's pass over the delta's raw text.
pub fn redact_verdict(
    verdict: &Verdict,
    redactor: &Redactor,
) -> (Verdict, BTreeSet<RedactionRule>) {
    let mut rules = BTreeSet::new();
    let mut clean = |text: &str| {
        let red = redactor.redact_text(text);
        rules.extend(red.applied);
        red.value
    };
    let mut finding = |f: &Finding| Finding {
        title: clean(&f.title),
        category: clean(&f.category),
        file: f.file.as_deref().map(&mut clean),
        line: f.line,
        detail: clean(&f.detail),
    };
    let out = Verdict {
        verdict: verdict.verdict,
        blocking: verdict.blocking.iter().map(&mut finding).collect(),
        suggestions: verdict.suggestions.iter().map(&mut finding).collect(),
    };
    (out, rules)
}

/// Appends, in the caller's transaction:
/// - `Ok(verdict)`: `session.summary_recorded{agent_generated, completion}` (actor adapter,
///   content = [`canonical_json`] of [`redact_verdict`]'s result, `applied_rules` = the rules
///   that fired) and `session.review_verdict_recorded` (actor orchestrator).
///   A canonical JSON over the 65,536-character text limit (checked after redaction, never
///   truncated) is recorded as `Err(TooLarge)`.
/// - `Err(kind)`: a host summary "verdict unparseable: <kind>" (actor orchestrator) and
///   `session.review_verdict_recorded{unparseable, error: kind}`.
///
/// A verdict whose category was changed by redaction (it held a secret) is recorded as
/// `Err(BadJson)`: the categories of a recorded verdict are the ones the parser accepted.
///
/// The store refuses a second verdict of the same reviewer, a verdict for a session that is
/// not a review session or is already closed, and an `agent_generated` summary of another
/// actor (`TaskError::Store(Rejected)`); the caller rolls the transaction back.
pub fn write_verdict(
    tx: &mut Tx<'_>,
    store: &Store,
    ctx: &VerdictContext,
    redactor: &Redactor,
    parsed: Result<Verdict, ReviewVerdictError>,
) -> Result<VerdictRecorded, TaskError> {
    let (parsed, canonical, rules) = match parsed {
        Ok(verdict) => {
            let original = verdict.clone();
            let (clean, rules) = redact_verdict(&verdict, redactor);
            let verdict = clean;
            let canonical = canonical_json(&verdict);
            if categories_masked(&original, &verdict) {
                // A category the redactor changed no longer matches `^[a-z_]{1,40}$`, and a
                // later round comparison on it would compare masked text: not a verdict.
                (
                    Err(ReviewVerdictError::BadJson),
                    String::new(),
                    BTreeSet::new(),
                )
            } else if canonical.chars().count() > MAX_TEXT_CHARS {
                (
                    Err(ReviewVerdictError::TooLarge),
                    String::new(),
                    BTreeSet::new(),
                )
            } else {
                (Ok(verdict), canonical, rules)
            }
        }
        err => (err, String::new(), BTreeSet::new()),
    };
    let ids = (&ctx.project_id, &ctx.task_id, &ctx.session_id);
    let through_seq = last_session_seq(tx, store, &ctx.session_id)?;
    let summary_id = SummaryId::generate();
    let (summary_actor, source, content, recorded) = match &parsed {
        Ok(verdict) => (
            Actor {
                kind: ActorKind::Adapter,
                id: Some(ctx.adapter_id.as_str().to_owned()),
            },
            SummarySource::AgentGenerated,
            canonical,
            VerdictRecorded {
                verdict: verdict.verdict,
                error: None,
                blocking_count: count(verdict.blocking.len()),
                suggestion_count: count(verdict.suggestions.len()),
                summary_id: summary_id.clone(),
            },
        ),
        Err(kind) => (
            orchestrator(),
            SummarySource::HostGenerated,
            format!("verdict unparseable: {}", error_kind(*kind)),
            VerdictRecorded {
                verdict: ReviewVerdict::Unparseable,
                error: Some(*kind),
                blocking_count: 0,
                suggestion_count: 0,
                summary_id: summary_id.clone(),
            },
        ),
    };
    append(
        tx,
        store,
        ids,
        summary_actor,
        &rules,
        EventBody::SessionSummaryRecorded(SessionSummaryRecordedPayload {
            summary_id: summary_id.clone(),
            source,
            purpose: SummaryPurpose::Completion,
            through_seq,
            content: TextOrRef {
                text: Some(content),
                text_ref: None,
            },
        }),
    )?;
    append(
        tx,
        store,
        ids,
        orchestrator(),
        &BTreeSet::new(),
        EventBody::SessionReviewVerdictRecorded(SessionReviewVerdictRecordedPayload {
            verdict: recorded.verdict,
            head_sha: ctx.head_sha.clone(),
            blocking_count: recorded.blocking_count,
            suggestion_count: recorded.suggestion_count,
            summary_id: Some(summary_id),
            error: recorded.error,
        }),
    )?;
    Ok(recorded)
}

/// Some finding's category differs after redaction (a secret in it was masked).
fn categories_masked(before: &Verdict, after: &Verdict) -> bool {
    let cats = |v: &Verdict| -> Vec<String> {
        v.blocking
            .iter()
            .chain(&v.suggestions)
            .map(|f| f.category.clone())
            .collect()
    };
    cats(before) != cats(after)
}

/// The user's send-back note, in the caller's transaction and before its T27, so that a T27
/// whose prompt was never sent can be handed over later: `session.summary_recorded{user_written,
/// handoff}` (actor user) on the implementation session, redacted with `redactor`.
pub(super) fn write_note(
    tx: &mut Tx<'_>,
    store: &Store,
    ids: Ids<'_>,
    redactor: &Redactor,
    note: &str,
) -> Result<(), TaskError> {
    let clean = redactor.redact_text(note);
    let through_seq = last_session_seq(tx, store, ids.2)?;
    let actor = Actor {
        kind: ActorKind::User,
        id: None,
    };
    append(
        tx,
        store,
        ids,
        actor,
        &clean.applied,
        EventBody::SessionSummaryRecorded(SessionSummaryRecordedPayload {
            summary_id: SummaryId::generate(),
            source: SummarySource::UserWritten,
            purpose: SummaryPurpose::Handoff,
            through_seq,
            content: TextOrRef {
                text: Some(clean.value),
                text_ref: None,
            },
        }),
    )
}

/// The routing ids of the events written here.
type Ids<'a> = (&'a ProjectId, &'a TaskId, &'a SessionId);

fn orchestrator() -> Actor {
    Actor {
        kind: ActorKind::Orchestrator,
        id: None,
    }
}

/// At most 50 after [`super::verdict::parse_verdict`]; saturates for any other caller (the
/// store then refuses the count).
fn count(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

fn last_session_seq(tx: &Tx<'_>, store: &Store, session: &SessionId) -> Result<u64, TaskError> {
    let max: Option<i64> = tx
        .sql()
        .query_row(
            "SELECT MAX(seq) FROM events WHERE authority_id = ?1 AND session_id = ?2",
            [store.authority().as_str(), session.as_str()],
            |r| r.get(0),
        )
        .map_err(|e| TaskError::Store(agentdock_store::Error::Sqlite(e)))?;
    Ok(max.and_then(|m| u64::try_from(m).ok()).unwrap_or(0))
}

fn append(
    tx: &mut Tx<'_>,
    store: &Store,
    (project, task, session): Ids<'_>,
    actor: Actor,
    rules: &BTreeSet<RedactionRule>,
    body: EventBody,
) -> Result<(), TaskError> {
    let now = Timestamp::now();
    let envelope = EventEnvelope::new_live(
        store.authority().clone(),
        Some(project.clone()),
        Some(task.clone()),
        Some(session.clone()),
        actor,
        &body,
        Redaction {
            policy_version: REDACTION_POLICY_VERSION,
            applied_rules: rules.iter().map(|r| r.as_str().to_owned()).collect(),
        },
        now,
        now,
    );
    tx.append(NewEvent { envelope })?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn error_kind_is_the_wire_name() {
        for kind in ReviewVerdictError::ALL {
            assert_eq!(
                serde_json::to_value(kind).unwrap(),
                serde_json::Value::String(error_kind(*kind).to_owned()),
                "{kind:?}"
            );
        }
    }

    /// The repair history (`repair::round_history`) reads the blocking categories of a T27 round
    /// from the summary text written here: both sides of that format in one test.
    #[test]
    fn the_repair_history_reads_the_categories_of_the_canonical_json() {
        let finding = |category: &str| Finding {
            title: "t".into(),
            category: category.into(),
            file: None,
            line: None,
            detail: String::new(),
        };
        let verdict = Verdict {
            verdict: ReviewVerdict::Blocking,
            blocking: vec![finding("security"), finding("tests"), finding("tests")],
            suggestions: vec![finding("style")],
        };
        let got = super::super::repair::categories_of(&canonical_json(&verdict));
        assert_eq!(got.into_iter().collect::<Vec<_>>(), ["security", "tests"]);
    }
}
