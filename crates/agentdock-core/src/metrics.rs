//! Dogfood metrics (P9-2a, issue #51), derived from events only: nothing here is stored, so the
//! numbers cannot drift from the log. Durations use `occurred_at` (`recorded_at` is clamped by the
//! store). There is no quota or cost estimate: `reported_cost` only adds what the provider
//! reported. The definitions are repeated for the owner in `docs/dogfood/README.md`.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::event::EventEnvelope;
use crate::payload::approval::{Refusal, ResolvedState};
use crate::payload::check::CheckFinishState;
use crate::payload::common::{SummaryPurpose, SummarySource, UsageScope, UsageSource};
use crate::payload::session::PromptOrigin;
use crate::payload::{ApprovalResolvedPayload, EventBody};
use crate::redact::Redactor;
use crate::text::is_hidden;
use crate::{
    ActorKind, CheckOrigin, EventType, InterruptionReason, TaskId, TaskState, TaskTrigger,
    Timestamp,
};

/// From `approval.resolved`: `approved` / `denied` by user → user_approved / user_denied; by
/// policy → policy_decided; `expired` / `invalidated` → expired_or_invalidated. A `cancelled` with
/// `refusal` (P2-8b) counts as the refusal it is. A plain `cancelled` and an `answered` (a
/// question, never a permission) count in none of the four. `requested` counts every
/// `approval.requested`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct ApprovalCounts {
    pub requested: u32,
    pub user_approved: u32,
    pub user_denied: u32,
    pub policy_decided: u32,
    pub expired_or_invalidated: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TaskMetrics {
    pub task_id: TaskId,
    /// First 80 characters of the objective as one line ([`one_line`]).
    pub objective_preview: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_url: Option<String>,
    pub outcome: TaskState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wall_clock_ms: Option<u64>,
    pub active_ms: u64,
    pub human_interventions: u32,
    pub acceptances: u32,
    pub repair_rounds_checks: u32,
    pub repair_rounds_review: u32,
    pub repair_rounds_ci: u32,
    pub interruptions: BTreeMap<String, u32>,
    pub resumed_after_interruption: u32,
    pub recovered_after_host_crash: bool,
    pub checks_failed_then_passed: bool,
    pub approvals: ApprovalCounts,
    pub adapters: Vec<String>,
    /// Provider-reported cost per unit (e.g. `{"USD": 0.42}`); empty when nothing was reported.
    pub reported_cost: BTreeMap<String, f64>,
    /// Closed spans in `preparing` … `ci`, for run-level concurrency.
    pub active_intervals: Vec<(Timestamp, Timestamp)>,
    /// Events of a known type whose payload does not decode, and state changes that do not start
    /// from the state the log was in.
    pub integrity_errors: u32,
}

/// The gate-8 checklist of issue #51, computed from the log.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct Gate8 {
    pub ten_completed: bool,
    pub two_concurrent: bool,
    pub two_test_repairs: bool,
    pub one_app_recovery: bool,
    pub no_integrity_errors: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct RunSummary {
    pub tasks: u32,
    pub completed: u32,
    pub failed: u32,
    pub cancelled: u32,
    pub failure_rate: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_wall_clock_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p90_wall_clock_ms: Option<u64>,
    pub mean_interventions: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_success_rate: Option<f64>,
    pub concurrent_peak: u32,
    pub gate8: Gate8,
}

/// Decodes for [`task_metrics`]. A payload that does not decode becomes [`EventBody::Opaque`], so the
/// event is counted in `integrity_errors` instead of being dropped.
pub fn decode_events(events: Vec<EventEnvelope>) -> Vec<(EventEnvelope, EventBody)> {
    events
        .into_iter()
        .map(|env| {
            let body = env.body().unwrap_or_else(|_| EventBody::Opaque {
                event_type: env.event_type.as_str().to_owned(),
                payload: env.payload.clone(),
            });
            (env, body)
        })
        .collect()
}

/// `text` on one line: every run of whitespace and control characters becomes a space, or
/// `break_as` when it holds anything but plain spaces. The other [`is_hidden`] characters go.
fn flat(text: &str, break_as: char) -> String {
    let mut out = String::with_capacity(text.len());
    let mut gap = None;
    for c in text.chars() {
        if c == ' ' {
            gap = gap.or(Some(' '));
        } else if c.is_whitespace() || c.is_control() {
            gap = Some(break_as);
        } else if !is_hidden(c) {
            if let (Some(space), false) = (gap.take(), out.is_empty()) {
                out.push(space);
            }
            out.push(c);
        }
    }
    out
}

/// `text` as one line: whitespace and control characters become single spaces; the other
/// characters that could hide or reorder what the owner reads ([`is_hidden`]) are removed.
pub fn one_line(text: &str) -> String {
    flat(text, ' ')
}

/// [`one_line`] of the redacted `text`. A hidden character can split a secret, and it can also be
/// the boundary a rule needs in front of one, so the text is redacted both as one line and as it
/// was written; where the two results differ, the line ends with a marker. Best effort, like
/// [`Redactor`]: a secret in a format no rule knows, or split by plain spaces, stays.
pub fn one_line_redacted(text: &str, redactor: &Redactor) -> String {
    let as_written = redactor.redact_text(text).value;
    agreed(
        &flat_redacted(text, redactor),
        &flat_redacted(&as_written, redactor),
    )
}

/// `text` on one line, then redacted. A secret can also be split by a line break or a control
/// character, so the line is redacted again with those breaks left out; where the two results
/// differ, a secret may touch a break.
fn flat_redacted(text: &str, redactor: &Redactor) -> String {
    // The rules read a tab like a space, so it can stand for a break.
    let line = flat(text, '\t');
    let shown = redactor.redact_text(&line).value;
    if !line.contains('\t') {
        return shown;
    }
    let joined = redactor.redact_text(&line.replace('\t', "")).value;
    agreed(&shown, &joined)
}

/// `shown` up to where `other` differs, then a marker. A tab of `shown` is a break that `other`
/// does not have; it becomes a space.
fn agreed(shown: &str, other: &str) -> String {
    let mut rest = other.chars();
    let mut out = String::with_capacity(shown.len());
    for c in shown.chars() {
        if c == '\t' {
            out.push(' ');
        } else if rest.next() == Some(c) {
            out.push(c);
        } else {
            // Two different markers: no half of one stays in front of the new one.
            if let Some(at) = out
                .rfind("[REDACTED")
                .filter(|at| !out[*at..].contains(']'))
            {
                out.truncate(at);
            }
            return out + "[REDACTED]";
        }
    }
    out
}

const PREVIEW_CHARS: usize = 80;

fn is_active(state: TaskState) -> bool {
    matches!(
        state,
        TaskState::Preparing
            | TaskState::Running
            | TaskState::Verifying
            | TaskState::Review
            | TaskState::Pr
            | TaskState::Ci
    )
}

fn millis(from: Timestamp, to: Timestamp) -> u64 {
    u64::try_from(to.unix_millis() - from.unix_millis()).unwrap_or(0)
}

/// The wire name (`host_crashed`), as in the contracts.
fn reason_name(reason: InterruptionReason) -> String {
    match serde_json::to_value(reason) {
        Ok(serde_json::Value::String(name)) => name,
        _ => format!("{reason:?}"),
    }
}

/// One pass over one task's decoded events in `seq` order; `None` without a `task.created`.
///
/// Human interventions, each counted once:
///
/// * `session.prompt_submitted` with `origin: user` after the first prompt AgentDock sent
///   (`origin: orchestrator`, or `handoff` for a session that starts from a summary);
/// * a send-back the user ordered (T27 / T38). Its state change and its prompt are the
///   orchestrator's, as for an automatic one; the user's note (`session.summary_recorded` by the
///   `user`, `user_written` for a `handoff`) written right before the state change tells them apart;
/// * `approval.resolved` with actor `user`;
/// * `task.state_changed` with actor `user`, except the acceptances T28, T29 and T39 (counted in
///   `acceptances`) and T17–T19, which the backend writes for the same click as the
///   `approval.resolved` before them.
///
/// `active_ms` and `active_intervals` of a task that is still active end at its last event. An
/// `interrupted{host_crashed}` is written by recovery at the next start, so there they end at the
/// last event that recovery did not write: the time AgentDock was closed is not active time.
pub fn task_metrics(events: &[(EventEnvelope, EventBody)]) -> Option<TaskMetrics> {
    let (first, created) = events.iter().find_map(|(env, body)| match body {
        EventBody::TaskCreated(p) => Some((env, p)),
        _ => None,
    })?;
    let mut m = TaskMetrics {
        task_id: first.task_id.clone()?,
        objective_preview: one_line(&created.objective)
            .chars()
            .take(PREVIEW_CHARS)
            .collect(),
        issue_url: created.issue_url.clone(),
        outcome: TaskState::Queued,
        wall_clock_ms: None,
        active_ms: 0,
        human_interventions: 0,
        acceptances: 0,
        repair_rounds_checks: 0,
        repair_rounds_review: 0,
        repair_rounds_ci: 0,
        interruptions: BTreeMap::new(),
        resumed_after_interruption: 0,
        recovered_after_host_crash: false,
        checks_failed_then_passed: false,
        approvals: ApprovalCounts::default(),
        adapters: Vec::new(),
        reported_cost: BTreeMap::new(),
        active_intervals: Vec::new(),
        integrity_errors: 0,
    };
    let mut entered = first.occurred_at;
    let mut active_since: Option<Timestamp> = None;
    let mut before_recovery = first.occurred_at;
    let mut agentdock_prompted = false;
    let mut user_note = false;
    let mut host_crashed = false;
    let mut local_checks: BTreeSet<&str> = BTreeSet::new();
    let mut local_check_failed = false;
    let mut round_follows_failure = false;
    let mut running_totals: BTreeMap<(&str, &str), f64> = BTreeMap::new();

    for (env, body) in events {
        let by_user = env.actor.kind == ActorKind::User;
        match body {
            EventBody::TaskStateChanged(p) => {
                use TaskState as S;
                if p.from != m.outcome {
                    m.integrity_errors += 1;
                }
                let crashed = p
                    .interruption
                    .as_ref()
                    .is_some_and(|i| i.reason == InterruptionReason::HostCrashed);
                let left = if crashed {
                    before_recovery
                } else {
                    env.occurred_at
                };
                if is_active(m.outcome) {
                    m.active_ms += millis(entered, left);
                }
                match (is_active(p.to), active_since) {
                    (true, None) => active_since = Some(env.occurred_at),
                    (false, Some(start)) => {
                        push_interval(&mut m, start, left);
                        active_since = None;
                    }
                    _ => {}
                }
                m.outcome = p.to;
                entered = env.occurred_at;
                m.wall_clock_ms = matches!(p.to, S::Completed | S::Failed | S::Cancelled)
                    .then(|| millis(first.occurred_at, env.occurred_at));

                match (p.from, p.to) {
                    (S::Verifying, S::Running) => m.repair_rounds_checks += 1,
                    (S::Review, S::Running) => m.repair_rounds_review += 1,
                    (S::Ci, S::Running) => m.repair_rounds_ci += 1,
                    (S::Interrupted, S::Queued) => m.resumed_after_interruption += 1,
                    // T23 is only written when every local check of the round passed.
                    (S::Verifying, S::Review) if round_follows_failure => {
                        m.checks_failed_then_passed = true;
                    }
                    _ => {}
                }
                if p.to == S::Verifying {
                    round_follows_failure = local_check_failed;
                }
                if p.to == S::Completed && host_crashed {
                    m.recovered_after_host_crash = true;
                }
                host_crashed |= crashed;
                if let Some(i) = &p.interruption {
                    *m.interruptions.entry(reason_name(i.reason)).or_default() += 1;
                }
                if by_user {
                    match (p.from, p.to) {
                        (S::Review, S::Pr | S::Completed) | (S::Ci, S::Completed) => {
                            m.acceptances += 1;
                        }
                        _ if p.trigger == TaskTrigger::ApprovalResolved => {}
                        _ => m.human_interventions += 1,
                    }
                } else if user_note && matches!((p.from, p.to), (S::Review | S::Ci, S::Running)) {
                    m.human_interventions += 1;
                }
                user_note = false;
            }
            EventBody::SessionSummaryRecorded(p) => {
                user_note |= by_user
                    && p.source == SummarySource::UserWritten
                    && p.purpose == SummaryPurpose::Handoff;
            }
            EventBody::SessionPromptSubmitted(p) => match p.origin {
                PromptOrigin::Orchestrator | PromptOrigin::Handoff => agentdock_prompted = true,
                PromptOrigin::User if agentdock_prompted => m.human_interventions += 1,
                PromptOrigin::User => {}
            },
            EventBody::ApprovalRequested(_) => m.approvals.requested += 1,
            EventBody::ApprovalResolved(p) => {
                m.human_interventions += u32::from(by_user);
                count_resolution(&mut m.approvals, p, env.actor.kind);
            }
            EventBody::SessionCreated(p) => {
                let adapter = p.adapter_id.as_str();
                if !m.adapters.iter().any(|a| a == adapter) {
                    m.adapters.push(adapter.to_owned());
                }
            }
            EventBody::CheckStarted(p) if p.origin == CheckOrigin::Local => {
                local_checks.insert(p.check_id.as_str());
            }
            EventBody::CheckFinished(p) => {
                local_check_failed |= p.state == CheckFinishState::Failed
                    && local_checks.contains(p.check_id.as_str());
            }
            EventBody::UsageReported(p) if p.usage.source == UsageSource::ProviderReported => {
                let cost = p.usage.cost.as_ref();
                if let Some((c, amount)) = cost.and_then(|c| Some((c, c.amount.as_f64()?))) {
                    if p.usage.scope == UsageScope::Increment {
                        *m.reported_cost.entry(c.unit.clone()).or_default() += amount;
                    } else {
                        // A running total of its session: only the latest one counts.
                        let key = (p.usage.session_id.as_str(), c.unit.as_str());
                        running_totals.insert(key, amount);
                    }
                }
            }
            EventBody::Opaque { .. } => {
                let known = matches!(env.event_type, EventType::Known(_));
                m.integrity_errors += u32::from(known && env.tombstone.is_none());
            }
            _ => {}
        }
        if env.actor.kind != ActorKind::Recovery {
            before_recovery = env.occurred_at;
        }
    }
    if let (Some(start), Some((last, _))) = (active_since, events.last()) {
        m.active_ms += millis(entered, last.occurred_at);
        push_interval(&mut m, start, last.occurred_at);
    }
    for ((_, unit), amount) in running_totals {
        *m.reported_cost.entry(unit.to_owned()).or_default() += amount;
    }
    Some(m)
}

fn push_interval(m: &mut TaskMetrics, start: Timestamp, end: Timestamp) {
    if end > start {
        m.active_intervals.push((start, end));
    }
}

fn count_resolution(c: &mut ApprovalCounts, p: &ApprovalResolvedPayload, actor: ActorKind) {
    let state = match (p.state, p.refusal) {
        (ResolvedState::Cancelled, Some(Refusal::Denied)) => ResolvedState::Denied,
        (ResolvedState::Cancelled, Some(Refusal::Expired)) => ResolvedState::Expired,
        (state, _) => state,
    };
    match (state, actor) {
        (ResolvedState::Approved, ActorKind::User) => c.user_approved += 1,
        (ResolvedState::Denied, ActorKind::User) => c.user_denied += 1,
        (ResolvedState::Approved | ResolvedState::Denied, ActorKind::Policy) => {
            c.policy_decided += 1;
        }
        (ResolvedState::Expired | ResolvedState::Invalidated, _) => c.expired_or_invalidated += 1,
        _ => {}
    }
}

/// The most tasks active at one instant. A task's own spans are joined first (a clock that went
/// backwards can make them overlap); a span that ends when another starts does not overlap it.
fn concurrent_peak<'a>(tasks: impl Iterator<Item = &'a TaskMetrics>) -> u32 {
    let mut points: Vec<(Timestamp, i32)> = Vec::new();
    for task in tasks {
        let mut spans = task.active_intervals.clone();
        spans.retain(|(start, end)| end > start);
        spans.sort_unstable();
        let mut open: Option<(Timestamp, Timestamp)> = None;
        for (start, end) in spans {
            match &mut open {
                Some((_, last)) if start <= *last => *last = end.max(*last),
                _ => {
                    points.extend(open.into_iter().flat_map(|(s, e)| [(s, 1), (e, -1)]));
                    open = Some((start, end));
                }
            }
        }
        points.extend(open.into_iter().flat_map(|(s, e)| [(s, 1), (e, -1)]));
    }
    points.sort_unstable();
    let (mut now, mut peak) = (0i32, 0i32);
    for (_, step) in points {
        now += step;
        peak = peak.max(now);
    }
    u32::try_from(peak).unwrap_or(0)
}

/// Nearest-rank percentile of sorted values.
fn percentile(sorted: &[u64], percent: usize) -> Option<u64> {
    let rank = (sorted.len() * percent).div_ceil(100);
    sorted.get(rank.checked_sub(1)?).copied()
}

fn ratio(part: u32, whole: u32) -> Option<f64> {
    (whole > 0).then(|| f64::from(part) / f64::from(whole))
}

/// Median and p90 are over completed tasks; the failure rate is over tasks that ended; the
/// recovery rate is over tasks that had a host crash. Gate 8 reads completed tasks only.
pub fn run_metrics(tasks: &[TaskMetrics]) -> RunSummary {
    let count = |pred: &dyn Fn(&TaskMetrics) -> bool| {
        u32::try_from(tasks.iter().filter(|t| pred(t)).count()).unwrap_or(u32::MAX)
    };
    let done = |t: &TaskMetrics| t.outcome == TaskState::Completed;
    let completed = count(&done);
    let failed = count(&|t| t.outcome == TaskState::Failed);
    let cancelled = count(&|t| t.outcome == TaskState::Cancelled);
    let total = count(&|_| true);
    let mut wall: Vec<u64> = tasks
        .iter()
        .filter(|t| done(t))
        .filter_map(|t| t.wall_clock_ms)
        .collect();
    wall.sort_unstable();
    let crashed = reason_name(InterruptionReason::HostCrashed);
    RunSummary {
        tasks: total,
        completed,
        failed,
        cancelled,
        failure_rate: ratio(failed, completed + failed + cancelled).unwrap_or(0.0),
        median_wall_clock_ms: percentile(&wall, 50),
        p90_wall_clock_ms: percentile(&wall, 90),
        mean_interventions: ratio(tasks.iter().map(|t| t.human_interventions).sum(), total)
            .unwrap_or(0.0),
        recovery_success_rate: ratio(
            count(&|t| t.recovered_after_host_crash),
            count(&|t| t.interruptions.contains_key(&crashed)),
        ),
        concurrent_peak: concurrent_peak(tasks.iter()),
        gate8: Gate8 {
            ten_completed: completed >= 10,
            two_concurrent: concurrent_peak(tasks.iter().filter(|t| done(t))) >= 2,
            two_test_repairs: count(&|t| done(t) && t.checks_failed_then_passed) >= 2,
            one_app_recovery: count(&|t| done(t) && t.recovered_after_host_crash) >= 1,
            no_integrity_errors: tasks.iter().all(|t| t.integrity_errors == 0),
        },
    }
}

fn duration(ms: u64) -> String {
    let s = ms / 1000;
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

/// `0.1 + 0.2` as `0.3`, not `0.30000000000000004`.
fn amount(value: f64) -> String {
    let text = format!("{value:.6}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

fn joined<K: AsRef<str>, V>(map: &BTreeMap<K, V>, show: impl Fn(&V) -> String) -> String {
    let parts: Vec<String> = map
        .iter()
        .map(|(k, v)| format!("{} {}", k.as_ref(), show(v)))
        .collect();
    parts.join("; ")
}

/// Untrusted text as one table cell. The markup characters become character references, so no
/// pipe, link, HTML or formatting survives; inside `<code>` GitHub also leaves `@name` and `#12`
/// alone, so pasting the table into an issue notifies nobody.
fn md_cell(text: &str) -> String {
    let text = one_line(text);
    if text.is_empty() {
        return String::new();
    }
    let mut out = String::from("<code>");
    for c in text.chars() {
        if "&<>|\\`*_[]~$".contains(c) {
            out.push_str(&format!("&#{};", u32::from(c)));
        } else {
            out.push(c);
        }
    }
    out + "</code>"
}

/// One row per task, the summary and the gate-8 checklist. The caller redacts the texts of
/// `tasks` first.
pub fn to_markdown(tasks: &[TaskMetrics], summary: &RunSummary) -> String {
    const HEADERS: [&str; 14] = [
        "Task",
        "Objective",
        "Issue",
        "Outcome",
        "Wall clock",
        "Active",
        "Interventions",
        "Acceptances",
        "Repairs (checks/review/CI)",
        "Interruptions",
        "Recovered after app interruption",
        "Checks failed, then passed",
        "Agents",
        "Reported cost",
    ];
    let yes = |b: bool| if b { "yes" } else { "no" }.to_owned();
    let row = |cells: &[String]| format!("| {} |\n", cells.join(" | "));
    let mut out = String::from("# AgentDock dogfood log\n\n");
    out += &row(&HEADERS.map(str::to_owned));
    out += &row(&HEADERS.map(|_| "---".to_owned()));
    for t in tasks {
        out += &row(&[
            md_cell(t.task_id.as_str()),
            md_cell(&t.objective_preview),
            md_cell(t.issue_url.as_deref().unwrap_or_default()),
            md_cell(t.outcome.as_str()),
            t.wall_clock_ms.map(duration).unwrap_or_default(),
            duration(t.active_ms),
            t.human_interventions.to_string(),
            t.acceptances.to_string(),
            format!(
                "{}/{}/{}",
                t.repair_rounds_checks, t.repair_rounds_review, t.repair_rounds_ci
            ),
            md_cell(&joined(&t.interruptions, u32::to_string)),
            yes(t.recovered_after_host_crash),
            yes(t.checks_failed_then_passed),
            md_cell(&t.adapters.join(", ")),
            md_cell(&joined(&t.reported_cost, |v| amount(*v))),
        ]);
    }

    let percent = |r: f64| format!("{:.0}%", r * 100.0);
    let or_dash = |v: Option<String>| v.unwrap_or_else(|| "-".to_owned());
    out += "\n## Summary\n\n";
    for (label, value) in [
        ("Tasks", summary.tasks.to_string()),
        ("Completed", summary.completed.to_string()),
        ("Failed", summary.failed.to_string()),
        ("Cancelled", summary.cancelled.to_string()),
        ("Failure rate", percent(summary.failure_rate)),
        (
            "Median wall clock (completed)",
            or_dash(summary.median_wall_clock_ms.map(duration)),
        ),
        (
            "90th percentile wall clock (completed)",
            or_dash(summary.p90_wall_clock_ms.map(duration)),
        ),
        (
            "Mean human interventions",
            format!("{:.1}", summary.mean_interventions),
        ),
        (
            "Recovery success rate after an app interruption",
            or_dash(summary.recovery_success_rate.map(percent)),
        ),
        (
            "Peak number of tasks active at the same time",
            summary.concurrent_peak.to_string(),
        ),
    ] {
        out += &format!("- {label}: {value}\n");
    }

    out += "\n## Gate 8 (issue #51)\n\n";
    let g = &summary.gate8;
    for (met, label) in [
        (g.ten_completed, "At least 10 completed tasks"),
        (g.two_concurrent, "At least 2 tasks active at the same time"),
        (
            g.two_test_repairs,
            "At least 2 tasks whose checks failed and later passed",
        ),
        (
            g.one_app_recovery,
            "At least 1 task completed after an app interruption",
        ),
        (g.no_integrity_errors, "No integrity error in the event log"),
    ] {
        out += &format!("- [{}] {label}\n", if met { 'x' } else { ' ' });
    }
    out
}

/// A quoted RFC 4180 field. Text that a spreadsheet would run as a formula gets a leading `'`;
/// the full-width forms count because East Asian Excel accepts them. The same goes for text after
/// a `;`, comma or tab: Excel splits a CSV at the list separator of the region (often `;`), and
/// then the quotes of this field do not hold it together.
fn csv_text(text: &str) -> String {
    let mut out = String::from("\"");
    for (i, part) in text
        .split_inclusive([';', ',', '\t', '\r', '\n'])
        .enumerate()
    {
        let formula = part
            .trim_start_matches(|c: char| c.is_whitespace() || c == '"')
            .starts_with(['=', '+', '-', '@', '＝', '＋', '－', '＠']);
        if formula || (i == 0 && part.starts_with(['\t', '\r', '\n'])) {
            out.push('\'');
        }
        out += &part.replace('"', "\"\"");
    }
    out + "\""
}

/// The per-task columns with a header, CRLF line ends. The caller redacts the texts of `tasks`
/// first.
pub fn to_csv(tasks: &[TaskMetrics]) -> String {
    let mut out = String::from(
        "task_id,objective,issue_url,outcome,wall_clock_ms,active_ms,human_interventions,\
         acceptances,repair_rounds_checks,repair_rounds_review,repair_rounds_ci,interruptions,\
         resumed_after_interruption,recovered_after_host_crash,checks_failed_then_passed,\
         approvals_requested,approvals_user_approved,approvals_user_denied,\
         approvals_policy_decided,approvals_expired_or_invalidated,adapters,reported_cost,\
         integrity_errors\r\n",
    );
    for t in tasks {
        let a = &t.approvals;
        let cells = [
            csv_text(t.task_id.as_str()),
            csv_text(&t.objective_preview),
            csv_text(t.issue_url.as_deref().unwrap_or_default()),
            csv_text(t.outcome.as_str()),
            t.wall_clock_ms.map(|v| v.to_string()).unwrap_or_default(),
            t.active_ms.to_string(),
            t.human_interventions.to_string(),
            t.acceptances.to_string(),
            t.repair_rounds_checks.to_string(),
            t.repair_rounds_review.to_string(),
            t.repair_rounds_ci.to_string(),
            csv_text(&joined(&t.interruptions, u32::to_string)),
            t.resumed_after_interruption.to_string(),
            t.recovered_after_host_crash.to_string(),
            t.checks_failed_then_passed.to_string(),
            a.requested.to_string(),
            a.user_approved.to_string(),
            a.user_denied.to_string(),
            a.policy_decided.to_string(),
            a.expired_or_invalidated.to_string(),
            csv_text(&t.adapters.join("; ")),
            csv_text(&joined(&t.reported_cost, |v| amount(*v))),
            t.integrity_errors.to_string(),
        ];
        out += &cells.join(",");
        out += "\r\n";
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    const T: &str = "tsk_01JDQ001000000000000000001";
    const S1: &str = "ses_01JDQ001000000000000000001";
    const S2: &str = "ses_01JDQ001000000000000000002";
    const APR: &str = "apr_01JDQ001000000000000000001";

    /// `minute` after 2026-11-17T02:00Z; `recorded_at` is a day later, so a duration taken from
    /// the wrong field shows.
    fn raw(minute: u32, actor: &str, session: &str, ty: &str, payload: Value) -> EventEnvelope {
        let clock = format!("{:02}:{:02}:00.000Z", 2 + minute / 60, minute % 60);
        let provenance = if actor == "recovery" {
            "recovery"
        } else {
            "live"
        };
        serde_json::from_value(json!({
            "schema_version": 1, "id": "evt_01JDQ001000000000000000001", "authority_id": "local",
            "seq": 1, "occurred_at": format!("2026-11-17T{clock}"),
            "recorded_at": "2026-11-18T09:00:00.000Z",
            "project_id": "prj_01JDQ001000000000000000001", "task_id": T, "session_id": session,
            "type": ty, "actor": {"kind": actor}, "provenance": provenance,
            "redaction": {"policy_version": 1, "applied_rules": []}, "payload": payload,
        }))
        .unwrap()
    }

    fn created(minute: u32, objective: &str) -> EventEnvelope {
        let p = json!({"objective": objective, "state": "queued",
            "auto_resume_policy": {"on_quota_reset": false, "on_rate_limit": false}});
        raw(minute, "user", S1, "task.created", p)
    }

    fn mv(minute: u32, actor: &str, from: &str, to: &str, trigger: &str) -> EventEnvelope {
        let mut p = json!({"from": from, "to": to, "trigger": trigger});
        if to == "awaiting_approval" {
            p["return_state"] = json!(from);
        }
        if to == "awaiting_approval" || from == "awaiting_approval" {
            p["approval_id"] = json!(APR);
        }
        if to == "failed" {
            p["failure"] = json!({"code": "x"});
        }
        if from == "interrupted" && to == "queued" {
            p["resume_phase"] = json!("running");
        }
        raw(minute, actor, S1, "task.state_changed", p)
    }

    fn interrupted(minute: u32, actor: &str, from: &str, reason: &str) -> EventEnvelope {
        let p = json!({"from": from, "to": "interrupted", "trigger": "interruption",
            "interruption": {"reason": reason, "phase": "running", "auto_resume_armed": false}});
        raw(minute, actor, S1, "task.state_changed", p)
    }

    fn prompt(minute: u32, origin: &str) -> EventEnvelope {
        let actor = if origin == "user" {
            "user"
        } else {
            "orchestrator"
        };
        let p = json!({"turn_id": "trn_01JDQ001000000000000000001", "origin": origin,
            "content": {"text": "x"}});
        raw(minute, actor, S1, "session.prompt_submitted", p)
    }

    fn resolved(actor: &str, payload: Value) -> EventEnvelope {
        let mut p = json!({"approval_id": APR});
        for (k, v) in payload.as_object().unwrap() {
            p[k] = v.clone();
        }
        raw(12, actor, S1, "approval.resolved", p)
    }

    fn check(minute: u32, n: u32, origin: &str, state: &str) -> [EventEnvelope; 2] {
        let id = format!("chk_01JDQ00100000000000000000{n}");
        [
            raw(
                minute,
                "orchestrator",
                S1,
                "check.started",
                json!({"check_id": id, "name": "t", "origin": origin}),
            ),
            raw(
                minute,
                "orchestrator",
                S1,
                "check.finished",
                json!({"check_id": id, "state": state}),
            ),
        ]
    }

    fn cost(session: &str, scope: &str, amount: Value, unit: &str) -> EventEnvelope {
        let p = json!({"usage": {"usage_id": "use_01JDQ001000000000000000001", "task_id": T,
            "session_id": session, "source": "provider_reported",
            "measured_at": "2026-11-17T02:00:00.000Z", "reporter": "acp_usage_update",
            "scope": scope, "context_window": {"used": 48210, "size": 200000},
            "cost": {"amount": amount, "unit": unit, "basis": "reported"}}});
        raw(5, "adapter", session, "usage.reported", p)
    }

    fn metrics(events: Vec<EventEnvelope>) -> TaskMetrics {
        let decoded = decode_events(events);
        let opaque = decoded.iter().find(|(_, b)| b.is_opaque());
        assert!(opaque.is_none(), "bad test event: {opaque:?}");
        let m = task_metrics(&decoded).unwrap();
        assert_eq!(m.integrity_errors, 0, "bad test sequence");
        m
    }

    /// created 0, preparing 1, running 2.
    fn started() -> Vec<EventEnvelope> {
        vec![
            created(0, "o"),
            mv(1, "orchestrator", "queued", "preparing", "scheduled"),
            mv(2, "orchestrator", "preparing", "running", "session_ready"),
        ]
    }

    fn verify(minute: u32) -> EventEnvelope {
        mv(
            minute,
            "orchestrator",
            "running",
            "verifying",
            "implementation_done",
        )
    }

    fn checks_failed(minute: u32) -> EventEnvelope {
        mv(
            minute,
            "orchestrator",
            "verifying",
            "running",
            "checks_failed",
        )
    }

    fn checks_passed(minute: u32) -> EventEnvelope {
        mv(
            minute,
            "orchestrator",
            "verifying",
            "review",
            "checks_passed",
        )
    }

    fn accept(minute: u32) -> EventEnvelope {
        mv(minute, "user", "review", "completed", "accepted_without_pr")
    }

    const MIN: u64 = 60_000;

    #[test]
    fn wall_clock_and_active_time() {
        let mut ev = started();
        ev.extend([
            mv(
                10,
                "adapter",
                "running",
                "awaiting_approval",
                "approval_requested",
            ),
            mv(
                15,
                "user",
                "awaiting_approval",
                "running",
                "approval_resolved",
            ),
            verify(20),
            checks_passed(20),
            accept(30),
        ]);
        let m = metrics(ev);
        assert_eq!(m.outcome, TaskState::Completed);
        assert_eq!(m.wall_clock_ms, Some(30 * MIN));
        assert_eq!(m.active_ms, 24 * MIN);
        let spans: Vec<u64> = m
            .active_intervals
            .iter()
            .map(|(s, e)| millis(*s, *e))
            .collect();
        assert_eq!(spans, [9 * MIN, 15 * MIN]);
    }

    #[test]
    fn an_unfinished_task_has_no_wall_clock_and_is_active_up_to_its_last_event() {
        let mut ev = started();
        ev.push(prompt(7, "orchestrator"));
        let m = metrics(ev);
        assert_eq!(m.outcome, TaskState::Running);
        assert_eq!(m.wall_clock_ms, None);
        assert_eq!(m.active_ms, 6 * MIN);
        assert_eq!(m.active_intervals, [(at(1), at(7))]);
    }

    #[test]
    fn a_crash_ends_the_active_time_at_the_last_event_before_it() {
        let mut ev = started();
        ev.push(prompt(5, "orchestrator"));
        // The app starts again hours later, and recovery disconnects the session first.
        ev.push(raw(
            500,
            "recovery",
            S1,
            "session.state_changed",
            json!({"from": "active", "to": "disconnected", "trigger": "host_recovery"}),
        ));
        ev.push(interrupted(500, "recovery", "running", "host_crashed"));
        let m = metrics(ev);
        assert_eq!(m.active_ms, 4 * MIN);
        assert_eq!(m.active_intervals, [(at(1), at(5))]);

        let mut ev = started();
        ev.push(interrupted(10, "adapter", "running", "process_crashed"));
        let agent_only = metrics(ev);
        assert_eq!(agent_only.active_ms, 9 * MIN, "the app was still open");
        assert_eq!(agent_only.active_intervals, [(at(1), at(10))]);
    }

    #[test]
    fn a_state_change_right_before_a_crash_ends_the_active_time() {
        let mut ev = started();
        ev.push(verify(10));
        ev.push(interrupted(500, "recovery", "verifying", "host_crashed"));
        let m = metrics(ev);
        assert_eq!(m.active_intervals, [(at(1), at(10))]);
        assert_eq!(m.active_ms, 9 * MIN);
    }

    #[test]
    fn a_clock_that_goes_backwards_clamps_to_zero() {
        let mut ev = started();
        ev.push(verify(1));
        ev.push(mv(0, "user", "verifying", "cancelled", "user_cancel"));
        let m = metrics(ev);
        assert_eq!(m.active_ms, MIN, "only preparing moved forward");
        assert_eq!(m.wall_clock_ms, Some(0));
        assert!(m.active_intervals.is_empty());
    }

    #[test]
    fn interventions_counted_by_definition() {
        let mut ev = started();
        ev.extend([
            prompt(2, "user"), // before the first orchestrator prompt: not counted
            prompt(3, "orchestrator"),
            prompt(4, "user"),
            prompt(5, "user"),
            mv(
                11,
                "adapter",
                "running",
                "awaiting_approval",
                "approval_requested",
            ),
            resolved("user", json!({"state": "approved"})),
            // The same click as the approval, so not a second intervention.
            mv(
                12,
                "user",
                "awaiting_approval",
                "running",
                "approval_resolved",
            ),
            interrupted(13, "user", "running", "user_paused"),
        ]);
        let paused = metrics(ev.clone());
        assert_eq!(paused.human_interventions, 4);
        assert_eq!(paused.acceptances, 0);
        ev.extend([
            mv(
                14,
                "orchestrator",
                "interrupted",
                "queued",
                "scheduled_resume",
            ),
            mv(15, "orchestrator", "queued", "preparing", "scheduled"),
            mv(16, "orchestrator", "preparing", "running", "session_ready"),
            verify(17),
            checks_passed(18),
            mv(19, "user", "review", "pr", "review_passed"),
        ]);
        let m = metrics(ev);
        assert_eq!(m.human_interventions, 4);
        assert_eq!(m.acceptances, 1);
    }

    #[test]
    fn user_resume_cancel_and_done_count_but_policy_decisions_do_not() {
        let mut ev = started();
        ev.extend([
            prompt(3, "orchestrator"),
            resolved("policy", json!({"state": "approved"})),
            interrupted(13, "recovery", "running", "host_crashed"),
            mv(14, "user", "interrupted", "queued", "resume_requested"),
            mv(15, "orchestrator", "queued", "preparing", "scheduled"),
            mv(16, "orchestrator", "preparing", "running", "session_ready"),
            mv(17, "user", "running", "verifying", "implementation_done"),
            mv(18, "user", "verifying", "cancelled", "user_cancel"),
        ]);
        assert_eq!(metrics(ev).human_interventions, 3);
    }

    #[test]
    fn orchestrator_prompts_not_counted() {
        let mut ev = started();
        ev.extend([
            prompt(3, "orchestrator"),
            verify(4),
            checks_failed(5),
            prompt(6, "orchestrator"),
            prompt(7, "handoff"),
        ]);
        assert_eq!(metrics(ev).human_interventions, 0);
    }

    fn summary(minute: u32, actor: &str, source: &str, purpose: &str) -> EventEnvelope {
        let p = json!({"summary_id": "sum_01JDQ001000000000000000001", "source": source,
            "purpose": purpose, "through_seq": 1, "content": {"text": "x"}});
        raw(minute, actor, S1, "session.summary_recorded", p)
    }

    #[test]
    fn a_send_back_counts_only_when_the_user_ordered_it() {
        let back = |minute: u32| {
            mv(
                minute,
                "orchestrator",
                "review",
                "running",
                "review_blocking_findings",
            )
        };
        let verdict =
            |minute: u32| summary(minute, "orchestrator", "agent_generated", "completion");
        let note = |minute: u32| summary(minute, "user", "user_written", "handoff");
        let mut ev = started();
        ev.extend([prompt(2, "orchestrator"), verify(3), checks_passed(4)]);
        ev.extend([verdict(5), back(5), prompt(5, "orchestrator")]);
        assert_eq!(metrics(ev.clone()).human_interventions, 0, "automatic");
        ev.extend([verify(6), checks_passed(7)]);
        ev.extend([verdict(8), note(9), back(9), prompt(9, "orchestrator")]);
        assert_eq!(metrics(ev.clone()).human_interventions, 1, "ordered");
        ev.extend([verify(10), checks_passed(11)]);
        ev.extend([verdict(12), back(12), prompt(12, "handoff")]);
        let m = metrics(ev);
        assert_eq!(m.human_interventions, 1, "the note is of an earlier one");
        assert_eq!(m.repair_rounds_review, 3);
    }

    #[test]
    fn only_the_users_own_handoff_note_makes_a_send_back_count() {
        let run = |actor: &str, source: &str, purpose: &str| {
            let mut ev = started();
            ev.extend([prompt(2, "orchestrator"), verify(3), checks_passed(4)]);
            ev.push(summary(5, actor, source, purpose));
            ev.push(mv(
                5,
                "orchestrator",
                "review",
                "running",
                "review_blocking_findings",
            ));
            let m = metrics(ev);
            assert_eq!((m.repair_rounds_review, m.integrity_errors), (1, 0));
            m.human_interventions
        };
        assert_eq!(run("user", "user_written", "handoff"), 1);
        assert_eq!(run("orchestrator", "user_written", "handoff"), 0, "actor");
        assert_eq!(run("user", "host_generated", "handoff"), 0, "source");
        assert_eq!(run("user", "user_written", "interruption"), 0, "purpose");
    }

    #[test]
    fn a_send_back_from_ci_counts_like_one_from_review() {
        let run = |with_note: bool| {
            let mut ev = started();
            ev.extend([verify(3), checks_passed(4)]);
            ev.extend([
                mv(5, "user", "review", "pr", "review_passed"),
                mv(6, "integration", "pr", "ci", "pr_published"),
            ]);
            if with_note {
                ev.push(summary(7, "user", "user_written", "handoff"));
            }
            ev.push(mv(7, "orchestrator", "ci", "running", "ci_failed"));
            metrics(ev).human_interventions
        };
        assert_eq!((run(false), run(true)), (0, 1));
    }

    #[test]
    fn a_user_note_that_sends_nothing_back_is_not_counted() {
        let note = || summary(3, "user", "user_written", "handoff");
        let mut ev = started();
        ev.extend([note(), verify(4), checks_passed(5)]);
        ev.push(mv(
            6,
            "orchestrator",
            "review",
            "running",
            "review_blocking_findings",
        ));
        assert_eq!(metrics(ev).human_interventions, 0);
        let mut ev = started();
        ev.extend([
            interrupted(3, "adapter", "running", "process_crashed"),
            note(),
            mv(4, "user", "interrupted", "queued", "resume_requested"),
        ]);
        assert_eq!(metrics(ev).human_interventions, 1, "the resume click");
    }

    #[test]
    fn a_handoff_is_a_first_prompt_too() {
        let run = |prompts: &[&str]| {
            let mut ev = started();
            ev.extend(
                (3..)
                    .zip(prompts)
                    .map(|(minute, origin)| prompt(minute, origin)),
            );
            metrics(ev).human_interventions
        };
        assert_eq!(run(&["handoff", "user"]), 1);
        assert_eq!(run(&["user", "handoff"]), 0);
        assert_eq!(run(&["user", "handoff", "user"]), 1);
    }

    #[test]
    fn the_acceptance_clicks_are_not_interventions() {
        let to_review = || {
            let mut ev = started();
            ev.extend([verify(3), checks_passed(4)]);
            ev
        };
        let mut without_pr = to_review();
        without_pr.push(accept(5));
        let m = metrics(without_pr);
        assert_eq!((m.acceptances, m.human_interventions), (1, 0), "T29");
        let mut with_pr = to_review();
        with_pr.extend([
            mv(5, "user", "review", "pr", "review_passed"),
            mv(6, "integration", "pr", "ci", "pr_published"),
            mv(7, "user", "ci", "completed", "ci_passed_accepted"),
        ]);
        let m = metrics(with_pr);
        assert_eq!((m.acceptances, m.human_interventions), (2, 0), "T28, T39");
    }

    #[test]
    fn the_pr_phase_is_active() {
        let mut ev = started();
        ev.extend([
            verify(3),
            checks_passed(4),
            mv(5, "user", "review", "pr", "review_passed"),
            mv(15, "integration", "pr", "ci", "pr_published"),
            mv(16, "user", "ci", "completed", "ci_passed_accepted"),
        ]);
        let m = metrics(ev);
        assert_eq!(m.active_ms, 15 * MIN);
        assert_eq!(m.active_intervals, [(at(1), at(16))]);
    }

    #[test]
    fn repair_rounds_by_phase() {
        let mut ev = started();
        ev.extend([
            verify(3),
            checks_failed(4),
            verify(5),
            checks_failed(6),
            verify(7),
            checks_passed(8),
            mv(
                9,
                "orchestrator",
                "review",
                "running",
                "review_blocking_findings",
            ),
            verify(10),
            checks_passed(11),
            mv(12, "user", "review", "pr", "review_passed"),
            mv(13, "integration", "pr", "ci", "pr_published"),
            mv(14, "orchestrator", "ci", "running", "ci_failed"),
        ]);
        let m = metrics(ev);
        assert_eq!(
            (
                m.repair_rounds_checks,
                m.repair_rounds_review,
                m.repair_rounds_ci
            ),
            (2, 1, 1)
        );
    }

    fn crashed_and_completed(reason: &str) -> Vec<EventEnvelope> {
        let mut ev = started();
        ev.extend([
            interrupted(3, "recovery", "running", reason),
            mv(4, "user", "interrupted", "queued", "resume_requested"),
            mv(5, "orchestrator", "queued", "preparing", "scheduled"),
            mv(6, "orchestrator", "preparing", "running", "session_ready"),
            verify(7),
            checks_passed(8),
            accept(9),
        ]);
        ev
    }

    #[test]
    fn host_crash_recovery_detected() {
        let ev = crashed_and_completed("host_crashed");
        let m = metrics(ev.clone());
        assert!(m.recovered_after_host_crash);
        assert_eq!(m.resumed_after_interruption, 1);
        assert_eq!(
            m.interruptions,
            BTreeMap::from([("host_crashed".into(), 1)])
        );
        // Nothing happened between `running` at 2 and the crash, so that span is empty.
        assert_eq!(m.active_ms, 5 * MIN, "interrupted and queued time excluded");
        let not_done = metrics(ev[..8].to_vec());
        assert!(!not_done.recovered_after_host_crash);
        let other = metrics(crashed_and_completed("process_crashed"));
        assert!(!other.recovered_after_host_crash);
    }

    #[test]
    fn checks_failed_then_passed() {
        let run = |failed_origin: &str, failed_state: &str, second_round: bool| {
            let mut ev = started();
            ev.push(verify(3));
            ev.extend(check(3, 1, failed_origin, failed_state));
            if second_round {
                ev.extend([checks_failed(4), verify(5)]);
            }
            ev.extend(check(6, 2, "local", "passed"));
            ev.push(checks_passed(7));
            metrics(ev).checks_failed_then_passed
        };
        assert!(run("local", "failed", true));
        assert!(!run("ci", "failed", true), "CI failures are not local");
        assert!(!run("local", "errored", true));
        assert!(
            !run("local", "failed", false),
            "a rerun inside the same round is not a repair"
        );
        let mut mixed = started();
        mixed.push(verify(3));
        mixed.extend(check(3, 1, "local", "failed"));
        mixed.extend(check(3, 2, "local", "passed"));
        mixed.extend([checks_failed(4), verify(5), checks_passed(7)]);
        assert!(
            metrics(mixed).checks_failed_then_passed,
            "a later pass in the same round does not hide the failure"
        );
        let mut never = started();
        never.push(verify(3));
        never.extend(check(3, 1, "local", "failed"));
        never.extend([checks_failed(4), verify(5)]);
        never.extend(check(5, 2, "local", "failed"));
        never.push(mv(
            6,
            "orchestrator",
            "verifying",
            "failed",
            "repair_limit_reached",
        ));
        assert!(!metrics(never).checks_failed_then_passed);
    }

    #[test]
    fn reported_cost_only_from_usage_reported() {
        let mut ev = started();
        ev.extend([
            cost(S1, "increment", json!(0.25), "USD"),
            cost(S1, "increment", json!(0.5), "USD"),
        ]);
        assert_eq!(
            metrics(ev).reported_cost,
            BTreeMap::from([("USD".into(), 0.75)])
        );

        let mut estimated = cost(S1, "increment", json!(9), "USD");
        let usage = &mut estimated.payload["usage"];
        usage["source"] = json!("locally_estimated");
        usage["reporter"] = json!("host_estimator");
        usage["estimator"] = json!({"id": "x", "version": "1"});
        usage["cost"]["basis"] = json!("estimated");
        let mut ev = started();
        ev.push(estimated);
        assert!(metrics(ev).reported_cost.is_empty(), "never an estimate");
        assert!(metrics(started()).reported_cost.is_empty());
    }

    #[test]
    fn a_running_total_is_not_added_to_itself() {
        let mut ev = started();
        ev.extend([
            cost(S1, "cumulative", json!(0.25), "USD"),
            cost(S1, "cumulative", json!(0.5), "USD"),
            cost(S2, "cumulative", json!(1), "USD"),
            cost(S2, "cumulative", json!(37), "credits"),
        ]);
        assert_eq!(
            metrics(ev).reported_cost,
            BTreeMap::from([("USD".into(), 1.5), ("credits".into(), 37.0)])
        );
    }

    #[test]
    fn no_task_created_is_none() {
        assert_eq!(task_metrics(&[]), None);
        let ev = decode_events(started()[1..].to_vec());
        assert_eq!(ev.len(), 2);
        assert_eq!(task_metrics(&ev), None);
    }

    #[test]
    fn undecodable_payloads_and_broken_state_chains_are_integrity_errors() {
        let count =
            |ev: Vec<EventEnvelope>| task_metrics(&decode_events(ev)).unwrap().integrity_errors;
        assert_eq!(count(started()), 0);
        let mut bad = started();
        bad.push(raw(3, "adapter", S1, "session.message_delta", json!({})));
        assert_eq!(count(bad), 1);
        let mut jump = started();
        jump.push(checks_passed(3));
        assert_eq!(count(jump), 1);
        let mut newer = started();
        newer.push(raw(3, "adapter", S1, "future.thing", json!({})));
        assert_eq!(count(newer), 0, "a newer writer's event is not corruption");
    }

    #[test]
    fn approval_refusal_counts_as_denied() {
        let counts = |actor: &str, p: Value| {
            let mut ev = started();
            ev.push(resolved(actor, p));
            let c = metrics(ev).approvals;
            [
                c.user_approved,
                c.user_denied,
                c.policy_decided,
                c.expired_or_invalidated,
            ]
        };
        let refused = |r: &str| json!({"state": "cancelled", "refusal": r, "acp_outcome": {"outcome": "cancelled"}});
        assert_eq!(counts("user", json!({"state": "approved"})), [1, 0, 0, 0]);
        assert_eq!(counts("user", json!({"state": "denied"})), [0, 1, 0, 0]);
        assert_eq!(counts("policy", json!({"state": "approved"})), [0, 0, 1, 0]);
        assert_eq!(counts("policy", json!({"state": "denied"})), [0, 0, 1, 0]);
        assert_eq!(counts("policy", json!({"state": "expired"})), [0, 0, 0, 1]);
        assert_eq!(
            counts("recovery", json!({"state": "invalidated"})),
            [0, 0, 0, 1]
        );
        assert_eq!(counts("user", refused("denied")), [0, 1, 0, 0]);
        assert_eq!(counts("policy", refused("denied")), [0, 0, 1, 0]);
        assert_eq!(counts("policy", refused("expired")), [0, 0, 0, 1]);
        assert_eq!(counts("user", json!({"state": "cancelled"})), [0; 4]);
        let answered = json!({"state": "answered",
            "acp_outcome": {"outcome": "selected", "option_id": "a"}});
        assert_eq!(counts("user", answered), [0; 4]);
    }

    fn at(minute: u32) -> Timestamp {
        Timestamp::parse(&format!(
            "2026-11-17T{:02}:{:02}:00.000Z",
            2 + minute / 60,
            minute % 60
        ))
        .unwrap()
    }

    /// A completed task that was active once, for one minute, in a slot of its own.
    fn done(slot: u32) -> TaskMetrics {
        TaskMetrics {
            task_id: TaskId::parse(T).unwrap(),
            objective_preview: "o".into(),
            issue_url: None,
            outcome: TaskState::Completed,
            wall_clock_ms: Some(u64::from(slot + 1) * MIN),
            active_ms: MIN,
            human_interventions: 0,
            acceptances: 0,
            repair_rounds_checks: 0,
            repair_rounds_review: 0,
            repair_rounds_ci: 0,
            interruptions: BTreeMap::new(),
            resumed_after_interruption: 0,
            recovered_after_host_crash: false,
            checks_failed_then_passed: false,
            approvals: ApprovalCounts::default(),
            adapters: vec!["claude-code".into()],
            reported_cost: BTreeMap::new(),
            active_intervals: vec![(at(slot * 2), at(slot * 2 + 1))],
            integrity_errors: 0,
        }
    }

    #[test]
    fn failure_rate_and_percentiles() {
        let mut tasks: Vec<_> = (0..8).rev().map(done).collect();
        let mut failed = done(20);
        failed.outcome = TaskState::Failed;
        failed.human_interventions = 5;
        let mut cancelled = done(21);
        cancelled.outcome = TaskState::Cancelled;
        let mut open = done(22);
        open.outcome = TaskState::Running;
        open.wall_clock_ms = None;
        tasks.extend([failed, cancelled]);
        let s = run_metrics(&tasks);
        assert_eq!((s.tasks, s.completed, s.failed, s.cancelled), (10, 8, 1, 1));
        assert!((s.failure_rate - 0.1).abs() < 1e-9);
        assert_eq!(s.median_wall_clock_ms, Some(4 * MIN));
        assert_eq!(s.p90_wall_clock_ms, Some(8 * MIN));
        assert!((s.mean_interventions - 0.5).abs() < 1e-9);
        tasks.push(open);
        let s = run_metrics(&tasks);
        assert_eq!(s.tasks, 11);
        assert!(
            (s.failure_rate - 0.1).abs() < 1e-9,
            "open tasks are not in the denominator"
        );
        let none = run_metrics(&[]);
        assert_eq!(none.failure_rate, 0.0);
        assert_eq!(none.median_wall_clock_ms, None);
        assert_eq!(none.recovery_success_rate, None);
    }

    #[test]
    fn recovery_rate_is_over_the_tasks_that_had_a_host_crash() {
        let mut ok = done(0);
        ok.interruptions.insert("host_crashed".into(), 2);
        ok.recovered_after_host_crash = true;
        let mut lost = done(1);
        lost.interruptions.insert("host_crashed".into(), 1);
        lost.outcome = TaskState::Cancelled;
        let mut paused = done(2);
        paused.interruptions.insert("user_paused".into(), 1);
        let s = run_metrics(&[ok, lost, paused]);
        assert_eq!(s.recovery_success_rate, Some(0.5));
    }

    #[test]
    fn concurrency_peak() {
        let span = |a, b| {
            let mut t = done(0);
            t.active_intervals = vec![(at(a), at(b))];
            t
        };
        let s = run_metrics(&[span(0, 10), span(5, 15), span(15, 20)]);
        assert_eq!(s.concurrent_peak, 2);
        let touching = run_metrics(&[span(0, 10), span(10, 20)]);
        assert_eq!(touching.concurrent_peak, 1);
        let mut skewed = done(0);
        skewed.active_intervals = vec![(at(0), at(10)), (at(5), at(15)), (at(3), at(3))];
        assert_eq!(
            run_metrics(&[skewed]).concurrent_peak,
            1,
            "one task never overlaps itself"
        );
        let mut nested = done(0);
        nested.active_intervals = vec![(at(0), at(20)), (at(5), at(10))];
        assert_eq!(
            run_metrics(&[nested, span(12, 18)]).concurrent_peak,
            2,
            "a span inside another does not shorten it"
        );
        assert_eq!(run_metrics(&[]).concurrent_peak, 0);
    }

    fn gate8_set() -> Vec<TaskMetrics> {
        let mut tasks: Vec<_> = (0..10).map(done).collect();
        tasks[1].active_intervals = tasks[0].active_intervals.clone();
        tasks[2].checks_failed_then_passed = true;
        tasks[3].checks_failed_then_passed = true;
        tasks[4].recovered_after_host_crash = true;
        tasks
    }

    #[test]
    fn gate8_all_true_and_each_false() {
        let all = Gate8 {
            ten_completed: true,
            two_concurrent: true,
            two_test_repairs: true,
            one_app_recovery: true,
            no_integrity_errors: true,
        };
        assert_eq!(run_metrics(&gate8_set()).gate8, all);

        let mut nine = gate8_set();
        nine[9].outcome = TaskState::Failed;
        let mut apart = gate8_set();
        apart[1] = done(1);
        let mut one_repair = gate8_set();
        one_repair[3].checks_failed_then_passed = false;
        let mut no_recovery = gate8_set();
        no_recovery[4].recovered_after_host_crash = false;
        let mut corrupt = gate8_set();
        corrupt[5].integrity_errors = 1;
        for (tasks, want) in [
            (
                nine,
                Gate8 {
                    ten_completed: false,
                    ..all.clone()
                },
            ),
            (
                apart,
                Gate8 {
                    two_concurrent: false,
                    ..all.clone()
                },
            ),
            (
                one_repair,
                Gate8 {
                    two_test_repairs: false,
                    ..all.clone()
                },
            ),
            (
                no_recovery,
                Gate8 {
                    one_app_recovery: false,
                    ..all.clone()
                },
            ),
            (
                corrupt,
                Gate8 {
                    no_integrity_errors: false,
                    ..all.clone()
                },
            ),
        ] {
            assert_eq!(run_metrics(&tasks).gate8, want);
        }
    }

    #[test]
    fn gate8_counts_only_completed_tasks() {
        let mut tasks = gate8_set();
        tasks.push(done(30));
        for i in [0, 2, 4] {
            tasks[i].outcome = TaskState::Cancelled;
        }
        let g = run_metrics(&tasks).gate8;
        assert!(!g.two_concurrent && !g.two_test_repairs && !g.one_app_recovery);
        assert_eq!(run_metrics(&tasks).concurrent_peak, 2);
    }

    #[test]
    fn objective_preview_is_one_bounded_line() {
        let text = format!("  a\u{202E}b\u{200B}c\r\n\td\u{2028}e {}", "測".repeat(100));
        let m = metrics(vec![created(0, &text)]);
        assert!(m.objective_preview.starts_with("abc d e 測"));
        assert_eq!(m.objective_preview.chars().count(), 80);
        assert_eq!(one_line(&m.objective_preview), m.objective_preview);
    }

    const BREAKS: [char; 12] = [
        '\n', '\r', '\t', '\u{0}', '\u{B}', '\u{C}', '\u{1B}', '\u{85}', '\u{200A}', '\u{2028}',
        '\u{2029}', '\u{3000}',
    ];

    #[test]
    fn hidden_characters_are_removed_and_breaks_become_one_space() {
        for c in [
            '\u{AD}',
            '\u{34F}',
            '\u{61C}',
            '\u{115F}',
            '\u{180E}',
            '\u{200B}',
            '\u{202E}',
            '\u{2060}',
            '\u{3164}',
            '\u{FE0F}',
            '\u{FEFF}',
            '\u{FFA0}',
            '\u{E0041}',
            '\u{E0100}',
        ] {
            assert_eq!(one_line(&format!("a{c}b")), "ab", "{c:?}");
        }
        for c in BREAKS {
            assert_eq!(one_line(&format!(" a {c}{c} b{c}")), "a b", "{c:?}");
        }
    }

    #[test]
    fn a_split_secret_is_redacted() {
        let token = format!("ghp_{}", "0".repeat(36));
        let key = format!("sk-ant-{}", "a1".repeat(40));
        let env_key = "tenant-0123456789".to_owned();
        let r = Redactor::new(&[env_key.clone(), key.clone()], &[]);
        let hidden = ['\u{200B}', '\u{34F}', '\u{180E}', '\u{FE0F}', '\u{E0100}'];
        for c in hidden.into_iter().chain(BREAKS) {
            for (secret, cut) in [(&token, 8), (&key, 5), (&key, 50), (&env_key, 6)] {
                let (a, b) = secret.split_at(cut);
                // Spaces next to a break wrap a line; a visible space alone splits nothing.
                let gap = if BREAKS.contains(&c) { " " } else { "" };
                for text in [
                    format!("fix {a}{c}{b} now"),
                    format!("{token} fix {a}{gap}{c}{gap}{b}{c}now"),
                ] {
                    let line = one_line_redacted(&text, &r);
                    assert!(line.contains("[REDACTED"), "{c:?} {line}");
                    for piece in [a, &b[b.len() - 6..], &token] {
                        assert!(!line.contains(piece), "{c:?} {piece}: {line}");
                    }
                }
            }
        }
    }

    /// A hidden character is the only boundary in front of the header name or `Bearer`.
    #[test]
    fn a_secret_behind_a_hidden_character_is_redacted() {
        let r = Redactor::new(&[], &[]);
        for c in ['\u{200B}', '\u{AD}', '\u{202E}', '\u{FEFF}', '\u{E0041}'] {
            for (text, want) in [
                (
                    format!("fix x{c}Authorization: Basic dXNlcjpwYXNzd29yZA=="),
                    "fix xAuthorization: [REDACTED]",
                ),
                (
                    format!("fix x{c}Bearer dXNlcjpwYXNz"),
                    "fix xBearer [REDACTED]",
                ),
            ] {
                assert_eq!(one_line_redacted(&text, &r), want, "{c:?}");
            }
        }
    }

    /// Each half matches a rule of its own, so redacting only the text as written would leave the
    /// other half.
    #[test]
    fn the_rest_of_a_secret_that_was_half_redacted_is_not_shown() {
        let r = Redactor::new(&["tenant-0123456789".to_owned()], &[]);
        for c in ['\u{200B}', '\n', '\u{1B}'] {
            for text in [
                format!("fix github_pat_{}{c}tail4567 now", "A1".repeat(15)),
                format!("fix Bearer tenant-01{c}23456789 now"),
            ] {
                let line = one_line_redacted(&text, &r);
                assert!(line.contains("[REDACTED"), "{c:?} {line}");
                for piece in ["A1A1", "tail", "tenant", "2345"] {
                    assert!(!line.contains(piece), "{c:?} {piece}: {line}");
                }
            }
        }
    }

    #[test]
    fn a_known_secret_with_line_breaks_or_double_spaces_is_redacted() {
        let r = Redactor::new(
            &["first-line\r\nsecond-line".into(), "two  words".into()],
            &[],
        );
        for (text, leaks) in [
            ("a first-line\r\nsecond-line b", ["first", "second"]),
            ("a two  words b", ["two", "words"]),
        ] {
            let line = one_line_redacted(text, &r);
            assert_eq!(line, "a [REDACTED]");
            assert!(leaks.iter().all(|l| !line.contains(l)), "{line}");
        }
    }

    #[test]
    fn a_line_never_shows_half_a_marker() {
        assert_eq!(
            agreed("a [REDACTED:api_key] b", "a [REDACTED:auth_header] b"),
            "a [REDACTED]"
        );
        assert_eq!(
            agreed("a [REDACTED:api_key]b", "a [REDACTED:api_key]c"),
            "a [REDACTED:api_key][REDACTED]"
        );
    }

    #[test]
    fn text_without_a_split_secret_keeps_its_words() {
        let token = format!("ghp_{}", "0".repeat(36));
        let r = Redactor::new(&[], &[]);
        for (text, want) in [
            (
                "Fix the login\n\n- keep the tests",
                "Fix the login - keep the tests".to_owned(),
            ),
            ("one\u{2028}two", "one two".to_owned()),
            (
                &format!("Rotate {token}, then\nrun the checks"),
                "Rotate [REDACTED:github_token], then run the checks".to_owned(),
            ),
            (
                "Call it\nBearer abcdefgh12345678 again",
                "Call it Bearer [REDACTED".to_owned(),
            ),
        ] {
            let line = one_line_redacted(text, &r);
            assert!(line.starts_with(&want), "{line}");
            assert!(!line.contains("abcdefgh"), "{line}");
        }
    }

    #[test]
    fn csv_quotes_and_neutralizes_formulas() {
        let mut t = done(0);
        t.objective_preview = r#"=HYPERLINK("x"), y"#.into();
        t.issue_url = Some("https://github.com/o/r/issues/1".into());
        t.reported_cost = BTreeMap::from([("@SUM".into(), 1.0)]);
        let csv = to_csv(&[t]);
        let mut lines = csv.split("\r\n");
        let header = lines.next().unwrap();
        let row = lines.next().unwrap();
        assert_eq!(lines.next(), Some(""), "every record ends with CRLF");
        assert!(
            row.contains(r#","'=HYPERLINK(""x""), y","https://github.com/"#),
            "{row}"
        );
        assert!(row.contains(r#""'@SUM 1""#), "{row}");
        assert!(header.starts_with("task_id,objective,issue_url,outcome,"));

        for lead in [
            "=", "+", "-", "@", "\t", "\r", "\n", " =", "＝", "＋", "－", "＠",
        ] {
            let mut t = done(0);
            t.objective_preview = format!("{lead}1");
            let csv = to_csv(&[t]);
            assert!(csv.contains(&format!("\"'{lead}1\"")), "{lead:?}: {csv}");
        }
    }

    #[test]
    fn csv_guards_a_formula_after_a_list_separator() {
        let cell = |text: &str| csv_text(text);
        // Excel splits at `;` where that is the list separator, and the quotes no longer hold.
        assert_eq!(cell("a;=1+1"), "\"a;'=1+1\"");
        assert_eq!(cell("a; @SUM(A1)"), "\"a;' @SUM(A1)\"");
        assert_eq!(cell("a,-1"), "\"a,'-1\"");
        assert_eq!(cell("a\t+1"), "\"a\t'+1\"");
        assert_eq!(cell("a;＝1"), "\"a;'＝1\"");
        assert_eq!(cell("a;;=1;=2"), "\"a;;'=1;'=2\"");
        assert_eq!(cell("a; \"=1\""), "\"a;' \"\"=1\"\"\"");
        for plain in [
            "a=b",
            "a - b",
            "a; b, c",
            "x;y=1",
            "a; \"b\" - c",
            "https://h/?a=1&b=-2",
            "測試；=1",
        ] {
            assert_eq!(
                cell(plain),
                format!("\"{}\"", plain.replace('"', "\"\"")),
                "{plain}"
            );
        }
        let mut t = done(0);
        t.reported_cost = BTreeMap::from([("=1+1".into(), 2.0), ("USD".into(), 1.0)]);
        t.adapters = vec!["codex".into(), "-x".into()];
        let csv = to_csv(&[t]);
        assert!(csv.contains("\"codex;' -x\",\"'=1+1 2; USD 1\""), "{csv}");
    }

    #[test]
    fn csv_rows_have_as_many_fields_as_the_header() {
        let csv = to_csv(&[done(0)]);
        let fields = |l: &str| l.split(',').count();
        let lines: Vec<_> = csv.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(fields(lines[0]), fields(lines[1]));
        assert_eq!(to_csv(&[]).lines().count(), 1);
    }

    fn table_rows(md: &str) -> Vec<&str> {
        md.lines().filter(|l| l.starts_with('|')).collect()
    }

    #[test]
    fn markdown_escapes_pipes() {
        let mut t = done(0);
        t.objective_preview = r"a | b \| `c` <img src=x> [l](u) **@someone** #12 &lt;".into();
        t.issue_url = Some("x|y".into());
        let tasks = [t, done(1)];
        let md = to_markdown(&tasks, &run_metrics(&tasks));
        let rows = table_rows(&md);
        assert_eq!(rows.len(), 4, "header, separator and one row per task");
        let pipes: Vec<_> = rows.iter().map(|r| r.matches('|').count()).collect();
        assert!(pipes.iter().all(|n| *n == pipes[0]), "{pipes:?}\n{md}");
        // `<code>`: GitHub does not turn `@name` or `#12` inside it into a mention or a link.
        let cell = rows[2].split('|').nth(2).unwrap().trim();
        assert!(cell.starts_with("<code>a &#124; b &#92;&#124; &#96;c&#96; &#60;img"));
        assert!(cell.contains("@someone") && cell.ends_with("&#38;lt;</code>"));
        assert_eq!(
            cell.matches('<').count(),
            2,
            "only the code element: {cell}"
        );
    }

    #[test]
    fn markdown_escapes_every_markup_character() {
        let special = r"&<>|\`*_[]~$";
        let want: String = special
            .chars()
            .map(|c| format!("&#{};", u32::from(c)))
            .collect();
        assert_eq!(md_cell(special), format!("<code>{want}</code>"));
    }

    #[test]
    fn markdown_has_the_summary_and_the_checklist() {
        let tasks = gate8_set();
        let md = to_markdown(&tasks, &run_metrics(&tasks));
        assert_eq!(md.matches("- [x] ").count(), 5);
        assert!(!md.contains("- [ ] "));
        let md = to_markdown(&tasks[..1], &run_metrics(&tasks[..1]));
        assert_eq!(md.matches("- [ ] ").count(), 4, "{md}");
        assert!(md.contains("- Completed: 1"));
        let lower = md.to_lowercase();
        for word in ["quota", "remaining", "estimate"] {
            assert!(!lower.contains(word), "{word}");
        }
    }
}
