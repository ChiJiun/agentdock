//! The repair loop (P8-3 §5 P8-3a step 7, sub-PR a2-2) and what P8-3b (T27) and P8-4 (T38) share
//! with it: the round history, and the way a message reaches the implementation session even
//! when that session is gone.
//!
//! Locking (P4-3 §5A rule 6): T22 / T25 are written under the task lock; the relaunch and the
//! prompt run after it is released. A relaunch registers a `launch_aborts` entry under the lock
//! that read the task, so a cancel or pause during the launch flips it (row H7).
//!
//! Interface for P8-3b / P8-4 (both `pub(crate)`):
//!
//! - [`round_history`]: one [`Round`] per T22 / T27 / T38 of the task, in `seq` order. A caller
//!   about to write another such transition appends its own current round and asks
//!   [`stop_reason`](super::stop_reason) with the result, under the lock, before it writes.
//! - [`TaskService::send_to_implementation`]: after the caller wrote T27 / T38 (task `running`)
//!   and released the lock, hands `body` to the implementation session, relaunching it first
//!   when needed ([`TaskService::ensure_implementation_session`]); it passes the `seq` of the
//!   transition it wrote, and sends nothing once the task changed state after it. Never call
//!   either while holding a [`TaskGuard`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};
use std::sync::Arc;

use agentdock_core::payload::check::CheckFinishState;
use agentdock_core::payload::common::ArtifactRef;
use agentdock_core::payload::CheckFinishedPayload;
use agentdock_core::redact::Redactor;
use agentdock_core::{
    ActorKind, CheckOrigin, SessionId, SessionOutcome, SessionRole, SessionState, TaskId,
    TaskState, TaskTrigger,
};
use agentdock_policy::path_scope::{PathIntent, ScopeDecision, WorkspaceScope};
use agentdock_store::Tx;

use super::ci_exits::stored_ci_send_back;
use super::prompts::{self, CiFailure, FailedCheck, REPAIR_LOG_TAIL_BYTES};
use super::review_exits::stored_send_back;
use super::stop::{stop_reason, RepairStopReason, Round};
use super::verify::verifying_round;
use super::{
    blocking, change, lock, run_tx, transition, PhaseExit, TaskError, TaskFailure, TaskFailureCode,
    TaskService,
};
use crate::session_runtime::{PromptOrigin, SessionRuntime};

/// What [`TaskService::ensure_implementation_session`] found or did.
pub(crate) enum Ensured {
    /// The task's current coding session is registered and idle.
    Live(Arc<SessionRuntime>),
    /// The task had no usable one: every old session was closed first (outcome `superseded`),
    /// the trust gate passed, and a new `repair` session was launched and registered.
    Relaunched(Arc<SessionRuntime>),
    /// Nothing to use and nothing left to do: the task is no longer in the expected state, a
    /// phase exit aborted the launch, the trust gate or `dispatch_allowed` refused (the
    /// `workspace_trust_required` / `auth_required` safety pause is written), or the launch failed (the task is failed).
    Stopped,
}

// ---- round history ----------------------------------------------------------------------------

/// One `task.state_changed` of a task: what the round scan needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StateChange {
    pub seq: i64,
    pub trigger: String,
    pub from: String,
    pub to: String,
}

/// One repair round found in the events: T22 (`Verifying`), T27 (`Review`) or T38 (`Ci`), with
/// the `seq` of the entry into the phase it left (0: unknown), which bounds the checks or the
/// verdict that caused it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RoundEvent {
    pub seq: i64,
    pub phase: TaskState,
    pub window_start: i64,
}

fn phase_of(trigger: &str) -> Option<TaskState> {
    match trigger {
        t if t == TaskTrigger::ChecksFailed.as_str() => Some(TaskState::Verifying),
        t if t == TaskTrigger::ReviewBlockingFindings.as_str() => Some(TaskState::Review),
        t if t == TaskTrigger::CiFailed.as_str() => Some(TaskState::Ci),
        _ => None,
    }
}

/// The `seq` of the latest `trigger` (0: none).
fn last_seq_of(changes: &[StateChange], trigger: TaskTrigger) -> i64 {
    changes
        .iter()
        .filter(|c| c.trigger == trigger.as_str())
        .map(|c| c.seq)
        .max()
        .unwrap_or(0)
}

/// The rounds that count: those after the last "Retry" (T47, `retry_requested`), which starts the
/// count again (owner decision, #227).
pub(crate) fn round_events(changes: &[StateChange]) -> Vec<RoundEvent> {
    let retried = last_seq_of(changes, TaskTrigger::RetryRequested);
    let mut rounds = all_rounds(changes);
    rounds.retain(|r| r.seq > retried);
    rounds
}

/// The latest T27 or T38 whose text the agent still needs when it never got it: unlike the count,
/// it outlives a "Retry" (the relaunch that was to carry the user's note may be what failed), but
/// not a later T28, with which the user accepted the work.
fn last_send_back(changes: &[StateChange]) -> Option<RoundEvent> {
    let accepted = last_seq_of(changes, TaskTrigger::ReviewPassed);
    all_rounds(changes)
        .into_iter()
        .rfind(|r| matches!(r.phase, TaskState::Review | TaskState::Ci) && r.seq > accepted)
}

/// Every T22, T27 and T38 in `seq` order (the input order does not matter), each with the `seq` at
/// which the task last entered the phase it left.
fn all_rounds(changes: &[StateChange]) -> Vec<RoundEvent> {
    let mut sorted: Vec<&StateChange> = changes.iter().collect();
    sorted.sort_by_key(|c| c.seq);
    let mut entered: BTreeMap<&str, i64> = BTreeMap::new();
    let mut out = Vec::new();
    for c in sorted {
        if let Some(phase) = phase_of(&c.trigger) {
            let window_start = entered.get(c.from.as_str()).copied().unwrap_or(0);
            out.push(RoundEvent {
                seq: c.seq,
                phase,
                window_start,
            });
        }
        // An approval detour (T40, T19) is no new stay in the phase, as for `entered_ci_seq`.
        if c.trigger != TaskTrigger::ApprovalResolved.as_str() {
            entered.insert(c.to.as_str(), c.seq);
        }
    }
    out
}

macro_rules! sqlite {
    () => {
        |e| TaskError::Store(agentdock_store::Error::Sqlite(e))
    };
}

fn state_changes(tx: &Tx<'_>, task: &TaskId) -> Result<Vec<StateChange>, TaskError> {
    let mut stmt = tx
        .sql()
        .prepare(
            "SELECT seq, json_extract(envelope_json, '$.payload.trigger'), \
             json_extract(envelope_json, '$.payload.from'), \
             json_extract(envelope_json, '$.payload.to') FROM events \
             WHERE task_id = ?1 AND type = 'task.state_changed' ORDER BY seq",
        )
        .map_err(sqlite!())?;
    let rows = stmt
        .query_map([task.as_str()], |r| {
            Ok(StateChange {
                seq: r.get(0)?,
                trigger: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
                from: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                to: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
            })
        })
        .map_err(sqlite!())?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(sqlite!())?);
    }
    Ok(out)
}

/// The latest run of one check name: what a repair prompt quotes of it.
struct LatestRun {
    state: String,
    external_url: Option<String>,
    exit_code: Option<i64>,
    artifact: Option<ArtifactRef>,
    command: Option<Vec<String>>,
    cwd: Option<String>,
}

/// The latest run of each check name of `origin` started in `(after, before)` (the same "latest
/// run of each name" `local_checks_passed` uses).
fn latest_runs(
    tx: &Tx<'_>,
    task: &TaskId,
    origin: CheckOrigin,
    after: i64,
    before: i64,
) -> Result<BTreeMap<String, LatestRun>, TaskError> {
    let origin = match origin {
        CheckOrigin::Local => "local",
        CheckOrigin::Ci => "ci",
    };
    let mut stmt = tx
        .sql()
        .prepare(
            "SELECT name, state, exit_code, artifact_json, external_url, command_json, cwd \
             FROM checks WHERE task_id = ?1 AND origin = ?2 \
             AND started_seq > CAST(?3 AS INTEGER) AND started_seq < CAST(?4 AS INTEGER) \
             ORDER BY started_seq",
        )
        .map_err(sqlite!())?;
    let bounds = (after.to_string(), before.to_string());
    let rows = stmt
        .query_map([task.as_str(), origin, &bounds.0, &bounds.1], |r| {
            let artifact: Option<String> = r.get(3)?;
            Ok((
                r.get::<_, String>(0)?,
                LatestRun {
                    state: r.get(1)?,
                    external_url: r.get(4)?,
                    exit_code: r.get(2)?,
                    artifact: artifact.and_then(|a| serde_json::from_str(&a).ok()),
                    command: recorded_command(r.get(5)?),
                    cwd: r.get(6)?,
                },
            ))
        })
        .map_err(sqlite!())?;
    let mut latest = BTreeMap::new();
    for row in rows {
        let (name, run) = row.map_err(sqlite!())?;
        latest.insert(name, run);
    }
    Ok(latest)
}

/// The argument vector in a `command_json` column.
fn recorded_command(json: Option<String>) -> Option<Vec<String>> {
    json.and_then(|c| serde_json::from_str(&c).ok())
}

/// What `check.started` recorded of one run.
struct RecordedRun {
    name: String,
    command: Option<Vec<String>>,
    cwd: Option<String>,
}

/// The [`RecordedRun`] of each check of the task, by check id.
fn recorded_runs(tx: &Tx<'_>, task: &TaskId) -> Result<BTreeMap<String, RecordedRun>, TaskError> {
    let mut stmt = tx
        .sql()
        .prepare("SELECT check_id, name, command_json, cwd FROM checks WHERE task_id = ?1")
        .map_err(sqlite!())?;
    let rows = stmt
        .query_map([task.as_str()], |r| {
            Ok((
                r.get(0)?,
                RecordedRun {
                    name: r.get(1)?,
                    command: recorded_command(r.get(2)?),
                    cwd: r.get(3)?,
                },
            ))
        })
        .map_err(sqlite!())?;
    rows.collect::<Result<_, _>>().map_err(sqlite!())
}

/// The names of the checks of `origin` whose **latest** run started in `(after, before)` is
/// `failed`.
pub(crate) fn failed_check_names(
    tx: &Tx<'_>,
    task: &TaskId,
    origin: CheckOrigin,
    after: i64,
    before: i64,
) -> Result<BTreeSet<String>, TaskError> {
    Ok(latest_runs(tx, task, origin, after, before)?
        .into_iter()
        .filter(|(_, run)| run.state == "failed")
        .map(|(name, _)| name)
        .collect())
}

/// The checks [`failed_check_names`] names for `CheckOrigin::Ci`, with their links.
pub(super) fn failed_ci_checks(
    tx: &Tx<'_>,
    task: &TaskId,
    after: i64,
    before: i64,
) -> Result<Vec<CiFailure>, TaskError> {
    Ok(latest_runs(tx, task, CheckOrigin::Ci, after, before)?
        .into_iter()
        .filter(|(_, run)| run.state == "failed")
        .map(|(name, run)| CiFailure {
            name,
            url: run.external_url,
        })
        .collect())
}

/// The `seq` of the task's latest `task.state_changed` (0: none).
pub(super) fn last_change_seq(tx: &Tx<'_>, task: &TaskId) -> Result<i64, TaskError> {
    tx.sql()
        .query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM events \
             WHERE task_id = ?1 AND type = 'task.state_changed'",
            [task.as_str()],
            |r| r.get(0),
        )
        .map_err(sqlite!())
}

/// Whether the task's latest state change is a round (T22, T27, T38) written after `session` had
/// ended by itself: [`TaskService::send_to_implementation`] of that round replaces the session.
pub(super) fn relaunched_by_round(
    tx: &Tx<'_>,
    task: &TaskId,
    session: &SessionId,
) -> Result<bool, TaskError> {
    let ended: Option<i64> = tx
        .sql()
        .query_row(
            "SELECT MAX(seq) FROM events WHERE session_id = ?1 \
             AND type = 'session.state_changed' \
             AND json_extract(envelope_json, '$.payload.to') IN ('disconnected', 'failed')",
            [session.as_str()],
            |r| r.get(0),
        )
        .map_err(sqlite!())?;
    let changes = state_changes(tx, task)?;
    Ok(changes.last().is_some_and(|last| {
        phase_of(&last.trigger).is_some() && ended.is_some_and(|ended| ended < last.seq)
    }))
}

/// Whether a prompt of the orchestrator (`origin` `orchestrator` or `handoff`) was submitted to a
/// coding session after `seq`; without one, the prompt of a round written there never reached the
/// agent (the session was busy or closed, the task was paused, a launch failed, the app stopped).
/// A reviewer's brief is no delivery. Read from the events alone: an unsent prompt writes nothing,
/// a sent one is `session.prompt_submitted` (persist_then_act).
fn prompted_after(tx: &Tx<'_>, task: &TaskId, seq: i64) -> Result<bool, TaskError> {
    tx.sql()
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM events WHERE task_id = ?1 \
             AND type = 'session.prompt_submitted' AND seq > CAST(?2 AS INTEGER) \
             AND json_extract(envelope_json, '$.payload.origin') IN ('orchestrator', 'handoff') \
             AND session_id NOT IN (SELECT session_id FROM sessions WHERE role = 'review'))",
            [task.as_str(), &seq.to_string()],
            |r| r.get(0),
        )
        .map_err(sqlite!())
}

/// The latest round that counts ([`round_events`]) when its prompt never reached the agent.
pub(super) fn undelivered_round(
    tx: &Tx<'_>,
    task: &TaskId,
) -> Result<Option<RoundEvent>, TaskError> {
    let Some(round) = round_events(&state_changes(tx, task)?).pop() else {
        return Ok(None);
    };
    Ok((!prompted_after(tx, task, round.seq)?).then_some(round))
}

/// What never reached the implementation agent.
struct Undelivered {
    /// The latest T27 or T38 ([`last_send_back`]): the whole section, from the stored note and
    /// verdict or CI checks.
    send_back: Option<String>,
    /// The failed local checks of the latest round, a T22 after the last Retry (after a Retry the
    /// checks run again anyway).
    checks: Option<Vec<(String, LatestRun)>>,
}

fn undelivered(tx: &Tx<'_>, task: &TaskId, redactor: &Redactor) -> Result<Undelivered, TaskError> {
    let send_back = match last_send_back(&state_changes(tx, task)?) {
        Some(round) if !prompted_after(tx, task, round.seq)? => match round.phase {
            TaskState::Ci => stored_ci_send_back(tx, task, &round, redactor)?,
            _ => stored_send_back(tx, task, &round)?,
        },
        _ => None,
    };
    let checks = match undelivered_round(tx, task)? {
        Some(round) if round.phase == TaskState::Verifying => {
            let runs = latest_runs(tx, task, CheckOrigin::Local, round.window_start, round.seq)?;
            Some(
                runs.into_iter()
                    .filter(|(_, run)| run.state == "failed")
                    .collect(),
            )
        }
        _ => None,
    };
    Ok(Undelivered { send_back, checks })
}

/// One failed check as the repair prompt names it, its log read from the stored artifact.
fn failed_check(
    root: &Path,
    run: RecordedRun,
    exit_code: Option<i64>,
    artifact: Option<&ArtifactRef>,
) -> FailedCheck {
    let read = artifact.and_then(|a| read_log_tail(root, a).ok());
    FailedCheck {
        name: run.name,
        command: run.command,
        cwd: run.cwd,
        exit_code,
        truncated: read.as_ref().is_some_and(|(_, cut)| *cut),
        log: read.map(|(bytes, _)| bytes),
    }
}

/// The finding categories of a verdict summary (P8-3b writes the verdict's canonical JSON,
/// `{"blocking": [{"category": ..}, ..], ..}`, as the summary content). Anything else gives no
/// category: the round still counts, it just cannot repeat.
pub(crate) fn categories_of(summary: &str) -> BTreeSet<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(summary) else {
        return BTreeSet::new();
    };
    value["blocking"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f["category"].as_str().map(str::to_owned))
        .collect()
}

/// The categories of the latest `blocking` verdict recorded in `(after, before)`.
fn blocking_categories(
    tx: &Tx<'_>,
    task: &TaskId,
    after: i64,
    before: i64,
) -> Result<BTreeSet<String>, TaskError> {
    let bounds = (after.to_string(), before.to_string());
    let mut stmt = tx
        .sql()
        .prepare(
            "SELECT json_extract(envelope_json, '$.payload.verdict'), \
             json_extract(envelope_json, '$.payload.summary_id') FROM events \
             WHERE task_id = ?1 AND type = 'session.review_verdict_recorded' \
             AND seq > CAST(?2 AS INTEGER) AND seq < CAST(?3 AS INTEGER) \
             ORDER BY seq DESC LIMIT 1",
        )
        .map_err(sqlite!())?;
    let verdict: Option<(Option<String>, Option<String>)> = stmt
        .query_map([task.as_str(), &bounds.0, &bounds.1], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .map_err(sqlite!())?
        .next()
        .transpose()
        .map_err(sqlite!())?;
    let Some((Some(verdict), Some(summary_id))) = verdict else {
        return Ok(BTreeSet::new());
    };
    if verdict != "blocking" {
        return Ok(BTreeSet::new());
    }
    let mut stmt = tx
        .sql()
        .prepare(
            "SELECT json_extract(envelope_json, '$.payload.content.text') FROM events \
             WHERE task_id = ?1 AND type = 'session.summary_recorded' \
             AND json_extract(envelope_json, '$.payload.summary_id') = ?2 LIMIT 1",
        )
        .map_err(sqlite!())?;
    let text: Option<Option<String>> = stmt
        .query_map([task.as_str(), summary_id.as_str()], |r| r.get(0))
        .map_err(sqlite!())?
        .next()
        .transpose()
        .map_err(sqlite!())?;
    Ok(text
        .flatten()
        .map(|t| categories_of(&t))
        .unwrap_or_default())
}

/// One [`Round`] per T22 / T27 / T38 in the task's events after the last Retry (T47), in `seq`
/// order: the repair history `stop_reason` needs (one history for the verify, review and CI
/// rounds, so a Retry resets all of them). Built from the store each time, so a restart never resets it. The
/// failing set is the failed local checks of the verifying round (T22), the categories of the
/// blocking verdict (T27) or the failed CI checks (T38).
pub(crate) fn round_history(tx: &Tx<'_>, task: &TaskId) -> Result<Vec<Round>, TaskError> {
    let mut rounds = Vec::new();
    for event in round_events(&state_changes(tx, task)?) {
        let failing = match event.phase {
            TaskState::Verifying => {
                failed_check_names(tx, task, CheckOrigin::Local, event.window_start, event.seq)?
            }
            TaskState::Ci => {
                failed_check_names(tx, task, CheckOrigin::Ci, event.window_start, event.seq)?
            }
            _ => blocking_categories(tx, task, event.window_start, event.seq)?,
        };
        rounds.push(Round {
            phase: event.phase,
            failing,
        });
    }
    Ok(rounds)
}

/// `what`: the failure that repeated, as the start of a sentence.
pub(super) fn stop_message(
    reason: RepairStopReason,
    max: u8,
    what: &str,
    failing: &BTreeSet<String>,
) -> String {
    match reason {
        RepairStopReason::MaxRounds => format!("more than {max} repair rounds"),
        RepairStopReason::SameFailureTwice => format!(
            "{what} twice in a row: {}",
            failing.iter().cloned().collect::<Vec<_>>().join(", ")
        ),
    }
}

// ---- reading a check's log ----------------------------------------------------------------------

/// The last [`REPAIR_LOG_TAIL_BYTES`] bytes of a stored check log and whether the log is longer.
/// The artifact path must be relative and made of plain components, and `agentdock-policy`'s
/// scope check (CONVENTIONS §6 rule 4, as `read_log` of the Checks tab) must allow reading it
/// under the artifact root; the opened file must be a regular file. A link swapped in between
/// the scope check and the open is not detected (a known gap: only a writer of the artifact
/// directory could do it, and the root is the app's own data).
fn read_log_tail(root: &Path, artifact: &ArtifactRef) -> std::io::Result<(Vec<u8>, bool)> {
    use std::io::{Read, Seek, SeekFrom};
    let invalid = || std::io::Error::from(std::io::ErrorKind::InvalidInput);
    let relative = Path::new(&artifact.path);
    let plain = relative
        .components()
        .all(|c| matches!(c, Component::Normal(_)));
    if !plain || artifact.path.is_empty() {
        return Err(invalid());
    }
    let scope = WorkspaceScope::new(&[root.to_path_buf()]).map_err(|_| invalid())?;
    // The scope's canonical root, not the configured one (8.3 names and junctions on Windows).
    let canonical = scope.roots().first().ok_or_else(invalid)?;
    let joined = canonical.join(relative);
    let target = joined.to_str().ok_or_else(invalid)?;
    let ScopeDecision::Allow(path) = scope.check(target, None, PathIntent::Read) else {
        return Err(invalid());
    };
    let mut file = std::fs::File::open(path.as_path())?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(invalid());
    }
    let len = meta.len();
    let tail = u64::try_from(REPAIR_LOG_TAIL_BYTES).unwrap_or(u64::MAX);
    file.seek(SeekFrom::Start(len.saturating_sub(tail)))?;
    let mut bytes = Vec::new();
    file.take(tail).read_to_end(&mut bytes)?;
    Ok((bytes, len > tail))
}

// ---- the service -------------------------------------------------------------------------------

impl TaskService {
    /// §1 "Repair loop": some check of the run `failed`. Under the task lock, in one transaction:
    /// the task must still be in the `verifying` round the run belongs to; the round history
    /// from the events plus this round goes to `stop_reason`; a stop is T25 through
    /// `phase_exit_locked`, otherwise T22. After the lock is released the repair prompt (each
    /// failed check's recorded command and the redacted last 8 KiB of its log) goes to the
    /// implementation session, relaunched first when it is gone.
    pub(crate) async fn repair(
        &self,
        slot: super::verify::CheckRunSlot,
        round: i64,
        results: &[CheckFinishedPayload],
    ) -> Result<(), TaskError> {
        let task = slot.task_id().clone();
        let cancel = slot.cancel_token();
        let failed = self.failed_checks_of(&task, results).await?;
        let guard = self.lock_task(&task).await;
        let max = self.inner.settings.max_repair_rounds;
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        let decided = blocking(move || {
            run_tx(&store, |tx| {
                let row = tx.task(&id)?.ok_or(TaskError::NotFound)?;
                // "Cancel" of the Checks tab writes nothing for the run, decided here so that a
                // cancel before T22 always wins (#227 review round 3): the task stays
                // `verifying` and the user runs the checks again (`rerun_checks`).
                if cancel.is_cancelled()
                    || row.state != TaskState::Verifying
                    || verifying_round(tx, &id)? != Some(round)
                {
                    return Ok(None);
                }
                let failing = failed_check_names(tx, &id, CheckOrigin::Local, round, i64::MAX)?;
                let mut history = round_history(tx, &id)?;
                history.push(Round {
                    phase: TaskState::Verifying,
                    failing: failing.clone(),
                });
                if let Some(reason) = stop_reason(&history, max) {
                    return Ok(Some(Err(stop_message(
                        reason,
                        max,
                        "the same checks failed",
                        &failing,
                    ))));
                }
                let p = change(
                    TaskState::Verifying,
                    TaskState::Running,
                    TaskTrigger::ChecksFailed,
                );
                transition(tx, &store, &id, p, ActorKind::Orchestrator, None)?;
                Ok(Some(Ok(last_change_seq(tx, &id)?)))
            })
        })
        .await?;
        // `None`: the run belongs to a round the task has left. `Some(Err)`: the stop condition
        // holds, T25 goes through the phase exit. `Some(Ok(seq))`: T22 was written at `seq`.
        let repaired = match decided {
            None => None,
            Some(Err(message)) => {
                let exit = PhaseExit::Fail {
                    failure: self.failure(TaskFailureCode::RepairLimit, &message),
                    launch: None,
                };
                self.phase_exit_locked(&guard, &task, exit).await?;
                None
            }
            Some(Ok(seq)) => Some(seq),
        };
        drop(guard);
        // The run is decided: a later "Done" must be able to claim the task's check slot.
        drop(slot);
        self.kick();
        if let Some(seq) = repaired {
            let body = prompts::repair_section(&self.inner.deps.redactor, &failed);
            self.send_to_implementation(&task, TaskState::Running, seq, &body)
                .await?;
        }
        Ok(())
    }

    /// Owner decision (#227, "resend the failures"): what the first prompt of a session launched
    /// by a resume or a Retry adds when a round's prompt never reached an agent ([`undelivered`]).
    /// The T27 comes from the stored note and verdict ([`stored_send_back`]), the T38 from the
    /// stored note and CI checks ([`stored_ci_send_back`]); the T22 is built as
    /// [`TaskService::repair`] builds it: each log read again from its artifact, cut to its last
    /// 8 KiB and redacted with the app's redactor. It writes nothing, so the round count is
    /// unchanged. A store error is logged and the handoff goes alone; that handoff then counts as
    /// the delivery (a known limit, P8-3 "PR 3c").
    pub(crate) async fn undelivered_repair(&self, task: &TaskId) -> Option<String> {
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        let root = self.inner.deps.artifacts.root().to_path_buf();
        let redactor = Arc::clone(&self.inner.deps.redactor);
        let read = blocking(move || {
            let Undelivered { send_back, checks } =
                run_tx(&store, |tx| undelivered(tx, &id, &redactor))?;
            let checks = checks.map(|runs| {
                let failed: Vec<_> = runs
                    .into_iter()
                    .map(|(name, run)| {
                        let recorded = RecordedRun {
                            name,
                            command: run.command,
                            cwd: run.cwd,
                        };
                        failed_check(&root, recorded, run.exit_code, run.artifact.as_ref())
                    })
                    .collect();
                prompts::repair_section(&redactor, &failed)
            });
            let sections: Vec<String> = send_back.into_iter().chain(checks).collect();
            Ok((!sections.is_empty()).then(|| sections.join("\n\n")))
        })
        .await;
        match read {
            Ok(body) => body,
            Err(e) => {
                tracing::warn!(task_id = %task.as_str(), error = %e, "undelivered repair prompt not read");
                None
            }
        }
    }

    /// The failed checks of `results` with name, command, cwd, exit code and the tail of their
    /// stored log.
    async fn failed_checks_of(
        &self,
        task: &TaskId,
        results: &[CheckFinishedPayload],
    ) -> Result<Vec<FailedCheck>, TaskError> {
        let failed: Vec<CheckFinishedPayload> = results
            .iter()
            .filter(|r| r.state == CheckFinishState::Failed)
            .cloned()
            .collect();
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        let root = self.inner.deps.artifacts.root().to_path_buf();
        blocking(move || {
            // A store error here must not leave the task in `verifying` with no reason: the
            // prompt then names the checks by their id and leaves the command out (the logs are
            // still read from the run's artifacts).
            let mut runs = run_tx(&store, |tx| recorded_runs(tx, &id)).unwrap_or_else(|e| {
                tracing::warn!(task_id = %id.as_str(), error = %e, "check rows unreadable for a repair prompt");
                BTreeMap::new()
            });
            Ok(failed
                .into_iter()
                .map(|r| {
                    let run = runs
                        .remove(r.check_id.as_str())
                        .unwrap_or_else(|| RecordedRun {
                            name: r.check_id.as_str().to_owned(),
                            command: None,
                            cwd: None,
                        });
                    failed_check(&root, run, r.exit_code, r.artifact.as_ref())
                })
                .collect())
        })
        .await
    }

    /// Hands `body` to the task's implementation session: the live one (`origin: orchestrator`,
    /// `body` and the fixed boundaries), or, when it had to be relaunched, a new `repair` session
    /// whose first prompt (`origin: handoff`) repeats the objective before `body`. The turn
    /// runs in the background; this call never holds the task lock and returns once the prompt
    /// is handed to the runtime. `expected`: the state the caller left the task in (`running`);
    /// `round`: the `seq` of the T22 / T27 / T38 it wrote.
    pub(crate) async fn send_to_implementation(
        &self,
        task: &TaskId,
        expected: TaskState,
        round: i64,
        body: &str,
    ) -> Result<(), TaskError> {
        let ensured = self
            .ensure_implementation_session(task, expected, round)
            .await?;
        let (rt, relaunched) = match ensured {
            Ensured::Live(rt) => (rt, false),
            Ensured::Relaunched(rt) => (rt, true),
            Ensured::Stopped => return Ok(()),
        };
        let (text, origin) = if relaunched {
            let row = self.row(task).await?;
            let url = self.issue_url(task).await?;
            let handoff = prompts::handoff_prompt(&row.objective, url.as_deref());
            (format!("{handoff}\n\n{body}"), PromptOrigin::Handoff)
        } else {
            (
                format!("{body}\n\n{}", prompts::BOUNDARIES),
                PromptOrigin::Orchestrator,
            )
        };
        let waiting = rt.announce_prompt();
        self.send_orchestrator_prompt(task, rt, text, origin, waiting);
        Ok(())
    }

    /// The task's implementation session, relaunched when it is gone (§5 step 5.3 and step 7).
    /// Must be called **without** the task lock: the launch runs outside it and is abortable
    /// through `launch_aborts` (a cancel or pause meanwhile stops it, row H7).
    ///
    /// Under the lock the task must be in `expected` with no state change after `round` (a
    /// pause and resume since then hands the round's prompt to the resumed session's handoff,
    /// [`TaskService::undelivered_repair`], so it is never sent twice); a registered, idle
    /// coding session is returned as it is. Otherwise a `launch_aborts` entry is registered
    /// under that same lock, then, again under the lock and only while that entry is current:
    /// every session of the task that is neither closed nor failed is closed (`superseded`,
    /// §5A row H9). Only then,
    /// without the lock: `TrustGate::check_before_launch` (any `Err` is a `SafetyPause`
    /// `workspace_trust_required` with `expected`, the task is `interrupted`), then the launch
    /// of a `repair` session that supersedes the previous coding session. After it returned,
    /// the lock is taken again and the task re-read: a task that left `expected` meanwhile gets
    /// the new session shut down with the outcome of the event that moved it. A launch error
    /// other than an abort fails the task (T15, code `launch_failed` or `auth_required`).
    pub(crate) async fn ensure_implementation_session(
        &self,
        task: &TaskId,
        expected: TaskState,
        round: i64,
    ) -> Result<Ensured, TaskError> {
        if let Some(hook) = &self.inner.hooks.before_ensure {
            hook().await;
        }
        let result = self.ensure_inner(task, expected, round).await;
        if let Some(hook) = &self.inner.hooks.ensure_ended {
            hook().await;
        }
        result
    }

    async fn ensure_inner(
        &self,
        task: &TaskId,
        expected: TaskState,
        round: i64,
    ) -> Result<Ensured, TaskError> {
        // Lock order as in `prepare`: the preparation slot first, then the task lock.
        let _prep_slot = self.prep_slot(task).lock_owned().await;
        let prep = {
            let guard = self.lock_task(task).await;
            let row = self.row(task).await?;
            let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
            let last = blocking(move || run_tx(&store, |tx| last_change_seq(tx, &id))).await?;
            if row.state != expected || last != round {
                return Ok(Ensured::Stopped);
            }
            let current = self.current_coding_session(task).await?;
            match &current {
                Some((id, SessionState::Idle)) => {
                    if let Some(rt) = lock(&self.inner.sessions).get(id).cloned() {
                        return Ok(Ensured::Live(rt));
                    }
                }
                // A launch or a turn is in progress: not a session to replace.
                Some((
                    _,
                    state @ (SessionState::Starting
                    | SessionState::Active
                    | SessionState::AwaitingPermission),
                )) => {
                    return Err(TaskError::Session(crate::OrchestratorError::NotIdle(
                        *state,
                    )));
                }
                _ => {}
            }
            let prep = self.register_launch(task);
            drop(guard);
            prep
        };
        let generation = prep.generation;
        let result = self.relaunch(task, expected, prep).await;
        self.unregister_launch(task, generation);
        result
    }

    async fn relaunch(
        &self,
        task: &TaskId,
        expected: TaskState,
        prep: super::scheduler::Prep,
    ) -> Result<Ensured, TaskError> {
        let generation = prep.generation;
        let fail = |failure: TaskFailure| {
            self.phase_exit(
                task,
                PhaseExit::Fail {
                    failure,
                    launch: Some(generation),
                },
            )
        };
        {
            let Some(_guard) = self.lock_current(task, generation).await else {
                return Ok(Ensured::Stopped);
            };
            if self.row(task).await?.state != expected {
                return Ok(Ensured::Stopped);
            }
            // §5A row H9: no live session of the earlier run survives next to the new one.
            self.close_open_sessions(task, SessionOutcome::Superseded)
                .await;
        }
        let previous = self.current_coding_session(task).await?.map(|(id, _)| id);
        let row = self.row(task).await?;
        let project = match (self.inner.deps.projects)(&row.project_id) {
            Ok(project) => project,
            Err(e) => {
                fail(self.project_failure(&e)).await?;
                return Ok(Ensured::Stopped);
            }
        };
        let plan = match project.worktrees.plan(&project.repo, task).await {
            Ok(plan) => plan,
            Err(e) => {
                fail(self.failure(TaskFailureCode::Worktree, &e.to_string())).await?;
                return Ok(Ensured::Stopped);
            }
        };
        let cwd = match self.task_cwd(&project, &plan).await {
            Ok(cwd) => cwd,
            Err(e) => {
                fail(self.failure(TaskFailureCode::Worktree, &e)).await?;
                return Ok(Ensured::Stopped);
            }
        };
        let Some(agent_config_paths) = self
            .trusted_agent_config(
                task,
                generation,
                expected,
                plan.repo.as_path().to_path_buf(),
                cwd.clone(),
            )
            .await?
        else {
            return Ok(Ensured::Stopped);
        };
        let Some(adapter_id) = self.adapter_of(task).await? else {
            fail(self.failure(
                TaskFailureCode::AdapterUnavailable,
                "no adapter recorded for the task",
            ))
            .await?;
            return Ok(Ensured::Stopped);
        };
        let Some(adapter) = self
            .adapter_to_launch(task, &adapter_id, generation, expected)
            .await?
        else {
            return Ok(Ensured::Stopped);
        };
        if *prep.abort.borrow() {
            // Cancelled or paused meanwhile: that phase exit owns the task now.
            return Ok(Ensured::Stopped);
        }
        let role = if previous.is_some() {
            SessionRole::Repair
        } else {
            SessionRole::Primary
        };
        let cfg = self.session_config(
            task,
            &adapter_id,
            &adapter,
            role,
            previous,
            cwd,
            agent_config_paths,
        );
        let session = cfg.session_id.clone();
        let rt = match self.launch(cfg, prep.abort).await {
            Ok(rt) => rt,
            Err(crate::OrchestratorError::Aborted) => return Ok(Ensured::Stopped),
            Err(crate::OrchestratorError::DispatchRefused(refusal)) => {
                self.pause_refused(task, generation, expected, refusal)
                    .await?;
                return Ok(Ensured::Stopped);
            }
            Err(e) => {
                fail(self.launch_failure(session, &e).await).await?;
                return Ok(Ensured::Stopped);
            }
        };
        if let Some(hook) = &self.inner.hooks.after_launch_ok {
            hook().await;
        }
        let guard = self.lock_task(task).await;
        let state = self.row(task).await?.state;
        if state != expected || !self.is_current_launch(&guard, generation) {
            drop(guard);
            if let Err(e) = rt.shutdown(super::scheduler::outcome_after(state)).await {
                tracing::warn!(session_id = %rt.session_id().as_str(), error = %e, "shutdown of an unused session failed");
            }
            return Ok(Ensured::Stopped);
        }
        self.register_session(task, &rt);
        drop(guard);
        Ok(Ensured::Relaunched(rt))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(seq: i64, trigger: &str, from: &str, to: &str) -> StateChange {
        StateChange {
            seq,
            trigger: trigger.into(),
            from: from.into(),
            to: to.into(),
        }
    }

    /// A task that went through every kind of round, entries into the phases included.
    fn history() -> Vec<StateChange> {
        vec![
            change(1, "session_ready", "preparing", "running"),
            change(2, "implementation_done", "running", "verifying"),
            change(3, "checks_failed", "verifying", "running"),
            change(4, "implementation_done", "running", "verifying"),
            change(5, "checks_passed", "verifying", "review"),
            change(6, "review_blocking_findings", "review", "running"),
            change(7, "implementation_done", "running", "verifying"),
            change(8, "checks_passed", "verifying", "review"),
            change(9, "review_passed", "review", "pr"),
            change(10, "pr_published", "pr", "ci"),
            change(11, "ci_failed", "ci", "running"),
        ]
    }

    #[test]
    fn t22_t27_and_t38_each_count_one_round_in_seq_order() {
        let rounds = round_events(&history());
        let got: Vec<(i64, TaskState, i64)> = rounds
            .iter()
            .map(|r| (r.seq, r.phase, r.window_start))
            .collect();
        assert_eq!(
            got,
            [
                (3, TaskState::Verifying, 2),
                (6, TaskState::Review, 5),
                (11, TaskState::Ci, 10),
            ]
        );
    }

    #[test]
    fn round_scan_does_not_depend_on_input_order() {
        let mut shuffled = history();
        shuffled.reverse();
        assert_eq!(round_events(&shuffled), round_events(&history()));
    }

    #[test]
    fn other_transitions_are_not_rounds() {
        let none = [
            change(1, "session_ready", "preparing", "running"),
            change(2, "implementation_done", "running", "verifying"),
            change(3, "interruption", "verifying", "interrupted"),
            change(4, "resume_requested", "interrupted", "queued"),
            change(5, "resume_phase_restored", "preparing", "verifying"),
        ];
        assert!(round_events(&none).is_empty());
    }

    #[test]
    fn a_round_after_a_resume_is_bounded_by_the_restored_entry() {
        let changes = [
            change(2, "implementation_done", "running", "verifying"),
            change(3, "interruption", "verifying", "interrupted"),
            change(6, "resume_phase_restored", "preparing", "verifying"),
            change(8, "checks_failed", "verifying", "running"),
        ];
        let rounds = round_events(&changes);
        assert_eq!(rounds.len(), 1);
        assert_eq!(rounds[0].window_start, 6);
    }

    /// The checks recorded before the approval still belong to the round.
    #[test]
    fn an_approval_inside_ci_does_not_shorten_its_round() {
        let changes = [
            change(10, "pr_published", "pr", "ci"),
            change(12, "approval_requested", "ci", "awaiting_approval"),
            change(13, "approval_resolved", "awaiting_approval", "ci"),
            change(15, "ci_failed", "ci", "running"),
        ];
        let rounds = round_events(&changes);
        assert_eq!(rounds.len(), 1);
        assert_eq!(rounds[0].window_start, 10);
    }

    #[test]
    fn categories_come_from_the_blocking_findings_only() {
        let text = r#"{"verdict":"blocking","blocking":[{"title":"a","category":"security"},
            {"title":"b","category":"tests"},{"title":"c","category":"tests"}],
            "suggestions":[{"title":"d","category":"style"}]}"#;
        let got: Vec<String> = categories_of(text).into_iter().collect();
        assert_eq!(got, ["security", "tests"]);
        assert!(categories_of("not json").is_empty());
        assert!(categories_of(r#"{"blocking":[{"title":"x"}]}"#).is_empty());
    }

    #[test]
    fn a_retry_starts_the_round_count_again() {
        let changes = [
            change(1, "task_scheduled", "queued", "preparing"),
            change(5, "implementation_done", "running", "verifying"),
            change(6, "checks_failed", "verifying", "running"),
            change(7, "implementation_done", "running", "verifying"),
            change(8, "repair_limit_reached", "verifying", "failed"),
            change(9, "retry_requested", "failed", "queued"),
            change(12, "implementation_done", "running", "verifying"),
            change(13, "checks_failed", "verifying", "running"),
        ];
        let rounds = round_events(&changes);
        assert_eq!(rounds.len(), 1, "{rounds:?}");
        assert_eq!((rounds[0].seq, rounds[0].window_start), (13, 12));
        assert_eq!(round_events(&changes[..5]).len(), 1, "before the retry");
    }

    #[test]
    fn the_last_send_back_outlives_a_retry_but_not_a_passed_review() {
        let seq =
            |changes: &[StateChange]| last_send_back(changes).map(|r| (r.seq, r.window_start));
        let mut changes = vec![
            change(5, "checks_passed", "verifying", "review"),
            change(6, "review_blocking_findings", "review", "running"),
            change(7, "unrecoverable_error", "running", "failed"),
            change(8, "retry_requested", "failed", "queued"),
        ];
        assert_eq!(seq(&changes), Some((6, 5)));
        assert!(round_events(&changes).is_empty(), "it no longer counts");
        changes.push(change(12, "checks_failed", "verifying", "running"));
        assert_eq!(
            seq(&changes),
            Some((6, 5)),
            "a later T22 does not replace it"
        );
        changes.push(change(14, "checks_passed", "verifying", "review"));
        changes.push(change(15, "review_blocking_findings", "review", "running"));
        assert_eq!(seq(&changes), Some((15, 14)), "a later T27 does");
        changes.push(change(18, "review_passed", "review", "pr"));
        assert_eq!(seq(&changes), None);
        assert_eq!(seq(&history()), Some((11, 10)), "a T38 after that T28");
        assert_eq!(seq(&history()[..8]), Some((6, 5)));
        assert_eq!(seq(&[]), None);
    }

    #[test]
    fn log_tail_reads_only_the_last_bytes_and_refuses_paths_outside_the_root() {
        let dir = std::env::temp_dir().join(format!(
            "agentdock-orch-unit-repair-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(dir.join("sha256")).unwrap();
        let mut big = b"HEAD".to_vec();
        big.extend(std::iter::repeat_n(b'x', REPAIR_LOG_TAIL_BYTES * 2));
        big.extend_from_slice(b"TAIL");
        std::fs::write(dir.join("sha256").join("a.log"), &big).unwrap();
        std::fs::write(dir.join("outside.log"), b"secret").unwrap();
        let artifact = |path: &str| ArtifactRef {
            path: path.into(),
            sha256: agentdock_core::Sha256Hex::parse(&"0".repeat(64)).unwrap(),
            bytes: 0,
        };
        let root = dir.join("sha256");
        let (tail, cut) = read_log_tail(&dir, &artifact("sha256/a.log")).unwrap();
        assert!(cut);
        assert_eq!(tail.len(), REPAIR_LOG_TAIL_BYTES);
        assert!(tail.ends_with(b"TAIL") && !tail.starts_with(b"HEAD"));
        for bad in ["../outside.log", "sha256/../outside.log", "", "/etc/hosts"] {
            assert!(read_log_tail(&root, &artifact(bad)).is_err(), "{bad}");
        }
        std::fs::write(dir.join("sha256").join("short.log"), b"tiny").unwrap();
        let (short, cut) = read_log_tail(&dir, &artifact("sha256/short.log")).unwrap();
        assert_eq!((short.as_slice(), cut), (&b"tiny"[..], false));
        // A link inside the root that points outside it is not followed.
        std::fs::create_dir_all(dir.join("elsewhere")).unwrap();
        std::fs::write(dir.join("elsewhere").join("x.log"), b"outside").unwrap();
        if link_dir(&dir.join("elsewhere"), &dir.join("sha256").join("jump")) {
            let err = read_log_tail(&root, &artifact("jump/x.log")).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        } else {
            // P4-1 convention: never a silent pass; a skip is asked for, and never in CI.
            assert!(
                std::env::var("AGENTDOCK_ALLOW_SYMLINK_SKIP").as_deref() == Ok("1")
                    && std::env::var_os("CI").is_none(),
                "cannot create a directory link; set AGENTDOCK_ALLOW_SYMLINK_SKIP=1 (not in CI)"
            );
            eprintln!("SKIPPED (directory link): AGENTDOCK_ALLOW_SYMLINK_SKIP=1");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A directory link (a junction when symbolic links are not allowed on Windows).
    fn link_dir(target: &Path, link: &Path) -> bool {
        #[cfg(windows)]
        {
            let junction = std::process::Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(link)
                .arg(target)
                .output()
                .is_ok_and(|o| o.status.success());
            junction || std::os::windows::fs::symlink_dir(target, link).is_ok()
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
    }
}
