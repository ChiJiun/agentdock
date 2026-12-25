//! One review round (P8-3 §5 P8-3b steps 1–4): a fresh read-only reviewer session, its single
//! turn, and what that turn becomes (a verdict event, or nothing). A `blocking` verdict goes on
//! in `review_exits.rs` (T27 / T31).
//!
//! Locking (P4-3 §5A rule 6): the round is registered in `reviews_in_flight` under the task lock
//! that wrote T23 / T06 ([`TaskService::start_review_locked`]); the launch and the reviewer's
//! turn run without it; the turn's result is handled under the lock again, where the decision
//! comes from the stored state of the task and the reviewer session, never from the error type
//! `prompt` returned (`plan_turn`). Every end of a round removes its own registration under the
//! lock and only if it still holds this round's generation, so a late driver never removes a
//! newer round.

use std::sync::Arc;
use std::time::Duration;

use agentdock_acp::StopReason;
use agentdock_core::payload::common::Interruption;
use agentdock_core::payload::session::{ReviewVerdict, ReviewVerdictError};
use agentdock_core::{
    ActorKind, AdapterId, GitSha, InterruptionReason, SessionId, SessionOutcome, SessionRole,
    SessionState, TaskId, TaskState, TaskTrigger, TurnId,
};
use agentdock_integrations::git::diff::change_set;
use agentdock_store::{TaskRow, Tx};

use super::prompts::{review_brief, ReviewBrief};
use super::review_events::{write_verdict, VerdictContext, VerdictRecorded};
use super::review_exits::SendBack;
use super::review_view::ReviewFailureCode;
use super::scheduler::{outcome_after, session_failure, Prep};
use super::turn_text::turn_agent_text;
use super::verdict::new_nonce;
use super::verify::shown_path;
use super::{
    blocking, change, lock, phase_left, run_tx, transition_with_rules, PhaseExit, ProjectServices,
    ReviewFault, ShutdownSite, TaskError, TaskFailureCode, TaskGuard, TaskService,
};
use crate::approvals::CancelActor;
use crate::publish::tested_checkpoint;
use crate::session_runtime::{PromptOrigin, SessionConfig, SessionRuntime};
use crate::{DispatchRefusal, OrchestratorError};

/// Changed files the brief lists at most.
const DIFF_LINES_MAX: usize = 200;

/// Longest turn of a reviewer, waits for the user's answer to a permission request included.
/// After it the turn is cancelled, and closed when the agent ignores the cancel.
const REVIEWER_TURN_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// One task's review round, from T23 / T06 until its reviewer's turn is handled.
pub(crate) struct ReviewInFlight {
    /// The `launch_aborts` generation the round was registered with: the round's identity.
    pub(crate) generation: u64,
    pub(crate) nonce: String,
    /// The tested commit the reviewer is briefed with.
    pub(crate) head_sha: GitSha,
    /// Notified by [`TaskService::note_reviewer_denial_trip`]; the permit is kept while step 2 is
    /// not waiting yet.
    pub(crate) denial_trip: Arc<tokio::sync::Notify>,
    /// The round's reviewer; `None` until its launch is prepared.
    pub(crate) reviewer: Option<SessionId>,
}

/// What `prompt` returned, reduced to what the decision may look at besides the stored state:
/// whether the turn ended normally, and which kind of error otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Prompted {
    Ok,
    Closed,
    NotIdle,
    /// `WriteFailed`, `Internal` or `Store`: the turn's output or its end could not be stored.
    NotStored,
    /// `DispatchRefused` (P3-12): nothing was written or sent, the session is still idle.
    Refused,
    Other,
    /// It has not returned: the turn was cancelled and `cancel_ack` elapsed (step 2 (d)).
    Silent,
}

/// The stored facts step 2 decides on, read under the task lock.
#[derive(Debug, Clone)]
struct Facts {
    task: TaskState,
    /// `None`: no such session.
    session: Option<SessionState>,
    /// The round's entry in `reviews_in_flight` is this generation's.
    registered: bool,
    /// A newer review session exists.
    newer: bool,
    has_verdict: bool,
    has_denial: bool,
}

impl Facts {
    fn current_in_review(&self) -> bool {
        self.task == TaskState::Review && self.registered && !self.newer
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Plan {
    /// Rows (a), (a'), (a''), (v), (x): write nothing, close nothing.
    Skip,
    /// Row (d) without its conditions: `prompt` is still the one that ends this turn.
    Wait,
    /// Row (b): close the reviewer, write no verdict.
    Stale { cancel_first: bool },
    /// Row (r): the brief may not be sent; T30 (`auth_required`), whose exit closes the reviewer.
    Refused,
    /// Rows (c1), (c2), (a2), (n): steps 3 / 4. `fixed`: the error kind recorded without
    /// parsing; `None`: parse the turn's text.
    Verdict {
        fixed: Option<ReviewVerdictError>,
        cancel_first: bool,
    },
}

/// The decision table of step 2, first matching row wins. `prompted` only tells which path the
/// session runtime took; the rows are chosen by the stored `facts`.
fn plan_turn(prompted: Prompted, f: &Facts) -> Plan {
    use SessionState as S;
    // (d) a reviewer that ignores `session/cancel`.
    if prompted == Prompted::Silent {
        let stuck = matches!(f.session, Some(S::Active | S::AwaitingPermission));
        return if stuck && f.current_in_review() && !f.has_verdict {
            Plan::Verdict {
                fixed: Some(if f.has_denial {
                    ReviewVerdictError::DenialLimit
                } else {
                    ReviewVerdictError::TurnNotEnded
                }),
                cancel_first: true,
            }
        } else {
            Plan::Wait
        };
    }
    let Some(live) = f.session else {
        return Plan::Skip;
    };
    // (a) whatever `prompt` returned: the exit or break is the watcher's to record (T30).
    if matches!(live, S::Disconnected | S::Closed | S::Failed) {
        return Plan::Skip;
    }
    // (v) one verdict per reviewer session.
    if f.has_verdict {
        return Plan::Skip;
    }
    let in_review = f.current_in_review();
    let or_denial = |kind| {
        if f.has_denial {
            ReviewVerdictError::DenialLimit
        } else {
            kind
        }
    };
    match prompted {
        // (a'), (a''): a `shutdown` of this session owns it.
        Prompted::Closed => Plan::Skip,
        Prompted::Ok if live != S::Idle => Plan::Skip,
        Prompted::Ok if !in_review => Plan::Stale {
            cancel_first: false,
        },
        // (c1) the denial limit wins and the text is not parsed.
        Prompted::Ok if f.has_denial => Plan::Verdict {
            fixed: Some(ReviewVerdictError::DenialLimit),
            cancel_first: false,
        },
        // (c2)
        Prompted::Ok => Plan::Verdict {
            fixed: None,
            cancel_first: false,
        },
        // (a2)
        Prompted::NotStored if matches!(live, S::Idle | S::Active) => {
            if in_review {
                Plan::Verdict {
                    fixed: Some(or_denial(ReviewVerdictError::TurnNotEnded)),
                    cancel_first: false,
                }
            } else {
                Plan::Stale {
                    cancel_first: false,
                }
            }
        }
        // (n)
        Prompted::NotIdle => {
            if in_review {
                Plan::Verdict {
                    fixed: Some(or_denial(ReviewVerdictError::TurnNotEnded)),
                    cancel_first: true,
                }
            } else {
                Plan::Stale { cancel_first: true }
            }
        }
        // (r)
        Prompted::Refused if in_review => Plan::Refused,
        Prompted::Refused => Plan::Stale {
            cancel_first: false,
        },
        // (x)
        Prompted::NotStored | Prompted::Other | Prompted::Silent => Plan::Skip,
    }
}

/// A reviewer's `SessionConfig`: the coding config of `base` with the review role and the parent.
/// Destructured completely on purpose: a field added to `SessionConfig` (P4-5a's
/// `question_requests`) stops this function from compiling until it is decided here.
///
/// The reviewer never takes the adapter's `permission_mode`: a mode that accepts edits by itself
/// (`acceptEdits`) would let it write without the request ever reaching `decide_reviewer`. `None`
/// leaves the agent in its default asking mode; an adapter-chosen read-only mode is a follow-up.
fn reviewer_config(base: SessionConfig, parent: SessionId) -> SessionConfig {
    let SessionConfig {
        task_id,
        session_id,
        adapter_id,
        role: _,
        parent_session_id: _,
        command,
        cwd,
        limits,
        on_limit,
        redactor,
        known_secrets,
        timeouts,
        supersedes_session_id: _,
        permission_mode: _,
        client_fs,
        agent_config_paths,
        dispatch_gate,
    } = base;
    SessionConfig {
        task_id,
        session_id,
        adapter_id,
        role: SessionRole::Review,
        parent_session_id: Some(parent),
        command,
        cwd,
        limits,
        on_limit,
        redactor,
        known_secrets,
        timeouts,
        supersedes_session_id: None,
        permission_mode: None,
        client_fs,
        agent_config_paths,
        dispatch_gate,
    }
}

fn sqlite<E: Into<agentdock_store::Error>>(e: E) -> TaskError {
    TaskError::Store(e.into())
}

/// What a round needs from its preparation (no lock held while it is built).
struct Prepared {
    cfg: SessionConfig,
    brief: String,
    adapter_id: AdapterId,
    /// The adapter's label.
    agent: String,
    secrets: Vec<String>,
}

/// One round's identity and handles while its turn is handled.
struct Round<'a> {
    task: &'a TaskId,
    session: &'a SessionId,
    adapter: &'a AdapterId,
    rt: &'a Arc<SessionRuntime>,
    generation: u64,
    secrets: &'a [String],
}

/// The outcome of one reviewer turn, as `prompt` returned it.
type TurnResult = Result<(TurnId, StopReason), OrchestratorError>;

/// How `drive_turn` left the turn for step 2.
struct TurnEnd {
    /// `None`: `prompt` has not returned, [`Prompted::Silent`].
    result: Option<TurnResult>,
    /// The turn was cancelled because of [`REVIEWER_TURN_TIMEOUT`].
    timed_out: bool,
}

/// What step 2 did under the task lock.
enum Handled {
    /// [`Plan::Wait`]: nothing.
    Wait,
    /// The round is over; `Some`: T27 was written and its prompt is due.
    Done(Option<SendBack>),
}

impl TaskService {
    /// P8-3b step 1, under the lock that wrote T23 (or T06): registers the round in
    /// `reviews_in_flight` (replacing an older one) with a fresh nonce and the tested commit, and
    /// a fresh `launch_aborts` generation, so a cancel or pause flips the launch (row H7).
    /// `None` (logged, and shown as the round's failure) when the tested commit cannot be read;
    /// the task then waits in `review` without a reviewer. The caller releases the lock, then calls
    /// [`TaskService::spawn_reviewer`].
    pub(crate) async fn start_review_locked(
        &self,
        guard: &TaskGuard,
        task: &TaskId,
    ) -> Option<Prep> {
        debug_assert_eq!(&guard.task, task);
        if let Some(hook) = &self.inner.hooks.review_before_register {
            hook().await;
        }
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        let tested = blocking(move || Ok(store.transact(|tx| tested_checkpoint(tx, &id))?)).await;
        let head = match tested {
            Ok(Some((Some(sha), _))) => GitSha::parse(&sha.to_ascii_lowercase()).ok(),
            Ok(_) => None,
            Err(e) => {
                tracing::error!(task_id = %task.as_str(), error = %e, "tested commit not read");
                None
            }
        };
        let Some(head_sha) = head else {
            tracing::error!(task_id = %task.as_str(), "no tested commit recorded; no reviewer starts");
            self.set_review_failure(guard, ReviewFailureCode::NoTestedCommit, None);
            return None;
        };
        self.clear_review_failure(guard);
        let prep = self.register_launch(task);
        lock(&self.inner.reviews_in_flight).insert(
            task.clone(),
            ReviewInFlight {
                generation: prep.generation,
                nonce: new_nonce(),
                head_sha,
                denial_trip: Arc::new(tokio::sync::Notify::new()),
                reviewer: None,
            },
        );
        Some(prep)
    }

    /// Runs the round on its own task, without the lock.
    pub(crate) fn spawn_reviewer(&self, task: TaskId, prep: Prep) {
        let this = self.clone();
        tokio::spawn(async move {
            if let Err(e) = this.review_round(&task, prep).await {
                tracing::warn!(task_id = %task.as_str(), error = %e, "review round ended with an error");
            }
        });
    }

    /// Steps 1 (launch) and 2 (the turn). Every path ends with the round's registration and
    /// launch entry removed.
    async fn review_round(&self, task: &TaskId, prep: Prep) -> Result<(), TaskError> {
        let generation = prep.generation;
        let prepared = match self.prepare_review(task, generation).await {
            Ok(Some(prepared)) => prepared,
            Ok(None) => return Ok(()),
            Err(e) => {
                self.fail_round(task, generation, ReviewFailureCode::PrepareFailed, &e, None)
                    .await;
                return Err(e);
            }
        };
        let Prepared {
            cfg,
            brief,
            adapter_id,
            agent,
            secrets,
        } = prepared;
        let session = cfg.session_id.clone();
        if let Some(entry) = lock(&self.inner.reviews_in_flight)
            .get_mut(task)
            .filter(|e| e.generation == generation)
        {
            entry.reviewer = Some(session.clone());
        }
        let rt = match self.launch(cfg, prep.abort).await {
            Ok(rt) => rt,
            Err(e) => {
                // Aborted (a cancel or pause owns the task; the runtime wrote S03) or failed: no
                // verdict, and the task stays in `review` (the user can rerun).
                if matches!(e, OrchestratorError::Aborted) {
                    self.drop_round(task, generation).await;
                    return Ok(());
                }
                let failed = self.launch_failure(session, &e).await.failure.code;
                let e = match e {
                    OrchestratorError::DispatchRefused(refusal) => {
                        let paused = self
                            .pause_refused(task, generation, TaskState::Review, refusal)
                            .await;
                        match paused {
                            Ok(()) => {
                                self.drop_round(task, generation).await;
                                return Ok(());
                            }
                            Err(e) => e,
                        }
                    }
                    e => TaskError::Session(e),
                };
                let (code, agent) = if failed == TaskFailureCode::AuthRequired.as_str() {
                    (ReviewFailureCode::AuthRequired, Some(agent))
                } else {
                    (ReviewFailureCode::LaunchFailed, None)
                };
                self.fail_round(task, generation, code, &e, agent).await;
                return Err(e);
            }
        };
        if let Some(hook) = &self.inner.hooks.after_launch_ok {
            hook().await;
        }
        {
            let guard = self.lock_task(task).await;
            let row = if self.review_fault(ReviewFault::RowAfterLaunch) {
                Err(TaskError::Session(OrchestratorError::Internal(
                    "injected row read failure".into(),
                )))
            } else {
                self.row(task).await
            };
            let state = match row {
                Ok(row) => row.state,
                Err(e) => {
                    // Not provably the current round: leave nothing of it behind.
                    if self.round_registered(task, generation) {
                        self.set_review_failure(&guard, ReviewFailureCode::LaunchFailed, Some(&e));
                    }
                    self.remove_round(&guard, generation);
                    self.unregister_launch(task, generation);
                    drop(guard);
                    if let Err(shut) = self
                        .shutdown_session(ShutdownSite::Stale, &rt, SessionOutcome::Failed)
                        .await
                    {
                        tracing::warn!(session_id = %session.as_str(), error = %shut, "shutdown of an unused reviewer failed");
                    }
                    return Err(e);
                }
            };
            if state == TaskState::Review
                && self.round_registered(task, generation)
                && self.is_current_launch(&guard, generation)
            {
                self.register_session(task, &rt);
                self.unregister_launch(task, generation);
            } else {
                self.remove_round(&guard, generation);
                self.unregister_launch(task, generation);
                // `Superseded` unless the task moved on (H8 of the event that moved it).
                let outcome = if state == TaskState::Review {
                    SessionOutcome::Superseded
                } else {
                    outcome_after(state)
                };
                drop(guard);
                if let Err(e) = self
                    .shutdown_session(ShutdownSite::Stale, &rt, outcome)
                    .await
                {
                    tracing::warn!(session_id = %session.as_str(), error = %e, "shutdown of an unused reviewer failed");
                }
                return Ok(());
            }
        }
        let round = Round {
            task,
            session: &session,
            adapter: &adapter_id,
            rt: &rt,
            generation,
            secrets: &secrets,
        };
        if let Some(back) = self.run_turn(&round, &brief).await {
            self.deliver_send_back(task, back).await;
        }
        Ok(())
    }

    /// Step 2: the reviewer's one turn, bounded. A denial trip (P4-5b cancelled the turn already)
    /// or the time limit gives `prompt` another `cancel_ack` to return; an agent that ignores the
    /// cancel is closed under the task lock ([`Plan::Verdict`] of row (d)), and `prompt` is
    /// dropped, because it could only return `Closed` now. While row (d)'s conditions do not hold,
    /// `prompt` keeps being awaited.
    async fn run_turn(&self, r: &Round<'_>, brief: &str) -> Option<SendBack> {
        let trip = lock(&self.inner.reviews_in_flight)
            .get(r.task)
            .filter(|e| e.generation == r.generation)
            .map(|e| Arc::clone(&e.denial_trip))
            .unwrap_or_default();
        let limit = self
            .inner
            .hooks
            .review_turn_timeout
            .unwrap_or(REVIEWER_TURN_TIMEOUT);
        let mut prompt = std::pin::pin!(r.rt.prompt(brief, PromptOrigin::Orchestrator));
        let timed_out = tokio::select! {
            biased;
            result = &mut prompt => {
                return self.end_turn(r, Some(result), false).await;
            }
            () = trip.notified() => false,
            () = tokio::time::sleep(limit) => true,
        };
        let stopped = tokio::time::timeout(r.rt.cancel_ack(), async {
            if timed_out {
                tracing::warn!(session_id = %r.session.as_str(), "the reviewer's turn reached its time limit");
                // Nobody answered the request: its cancellation is the orchestrator's, while
                // `cancel` alone would record it as the user's (P4-3 §5A row C2).
                if let Err(e) = self
                    .inner
                    .deps
                    .approvals
                    .cancel_for_session(r.session, CancelActor::Orchestrator)
                    .await
                {
                    tracing::warn!(session_id = %r.session.as_str(), error = %e, "the reviewer's pending approval was not cancelled");
                }
                if let Err(e) = r.rt.cancel().await {
                    tracing::warn!(session_id = %r.session.as_str(), error = %e, "the reviewer's turn was not cancelled");
                }
            }
            (&mut prompt).await
        })
        .await;
        if let Ok(result) = stopped {
            return self.end_turn(r, Some(result), timed_out).await;
        }
        let silent = TurnEnd {
            result: None,
            timed_out,
        };
        match self.handle_turn(r, silent).await {
            Handled::Done(back) => back,
            Handled::Wait => {
                let result = prompt.await;
                self.end_turn(r, Some(result), timed_out).await
            }
        }
    }

    async fn end_turn(
        &self,
        r: &Round<'_>,
        result: Option<TurnResult>,
        timed_out: bool,
    ) -> Option<SendBack> {
        match self.handle_turn(r, TurnEnd { result, timed_out }).await {
            Handled::Done(back) => back,
            Handled::Wait => None,
        }
    }

    /// P4-5b's hook calls this after it cancelled the turn of `reviewer` at the denial limit:
    /// step 2 then waits only `cancel_ack` more for that turn. Does nothing unless `reviewer` is
    /// the reviewer of the task's round in flight, so a late call never stops a newer one.
    #[doc(hidden)]
    pub fn note_reviewer_denial_trip(&self, task: &TaskId, reviewer: &SessionId) {
        if let Some(round) = lock(&self.inner.reviews_in_flight)
            .get(task)
            .filter(|e| e.reviewer.as_ref() == Some(reviewer))
        {
            round.denial_trip.notify_one();
        }
    }

    /// Tests only: `SessionRuntime::cancel` on the runtime of `session`, as P4-5b's hook does.
    #[doc(hidden)]
    pub async fn cancel_session_turn_for_tests(&self, session: &SessionId) {
        let rt = lock(&self.inner.sessions).get(session).cloned();
        if let Some(rt) = rt {
            if let Err(e) = rt.cancel().await {
                tracing::warn!(session_id = %session.as_str(), error = %e, "test cancel failed");
            }
        }
    }

    /// Everything before the launch: the brief, the workspace trust check and the reviewer's
    /// `SessionConfig`. `Ok(None)`: nothing to launch (the round ended, the lock was never held
    /// across anything slow).
    async fn prepare_review(
        &self,
        task: &TaskId,
        generation: u64,
    ) -> Result<Option<Prepared>, TaskError> {
        let row = self.row(task).await?;
        let entry = lock(&self.inner.reviews_in_flight)
            .get(task)
            .filter(|e| e.generation == generation)
            .map(|e| (e.nonce.clone(), e.head_sha.clone()));
        let (Some((nonce, head_sha)), TaskState::Review) = (entry, row.state) else {
            self.drop_round(task, generation).await;
            return Ok(None);
        };
        if self.review_fault(ReviewFault::Prepare) {
            return Err(TaskError::Session(OrchestratorError::Internal(
                "injected preparation failure".into(),
            )));
        }
        let project = (self.inner.deps.projects)(&row.project_id)?;
        let plan = project.worktrees.plan(&project.repo, task).await?;
        let cwd = self
            .task_cwd(&project, &plan)
            .await
            .map_err(|e| TaskError::Session(OrchestratorError::Internal(e)))?;
        let brief = self
            .collect_brief(&project, &row, &plan.branch, &nonce, &head_sha)
            .await?;

        // Fail closed, as the coding launch does; a refusal that a newer round overtook writes
        // nothing.
        let Some(agent_config_paths) = self
            .trusted_agent_config(
                task,
                generation,
                TaskState::Review,
                plan.repo.as_path().to_path_buf(),
                cwd.clone(),
            )
            .await?
        else {
            self.drop_round(task, generation).await;
            return Ok(None);
        };

        let adapter_id = self
            .adapter_of(task)
            .await?
            .ok_or(TaskError::AdapterUnavailable)?;
        let adapter = match self.dispatch_allowed(&adapter_id) {
            Ok(adapter) => adapter,
            Err(e) => {
                let refusal = match e {
                    TaskError::AdapterNotAllowed => DispatchRefusal::AdapterNotAllowed,
                    TaskError::AdapterTermsUnconfirmed => DispatchRefusal::TermsUnconfirmed,
                    e => return Err(e),
                };
                self.pause_refused(task, generation, TaskState::Review, refusal)
                    .await?;
                self.drop_round(task, generation).await;
                return Ok(None);
            }
        };
        let parent = self
            .current_coding_session(task)
            .await?
            .map(|(id, _)| id)
            .ok_or_else(|| {
                TaskError::Session(OrchestratorError::Internal(
                    "no implementation session to review".into(),
                ))
            })?;
        let base = self.session_config(
            task,
            &adapter_id,
            &adapter,
            SessionRole::Review,
            None,
            cwd,
            agent_config_paths,
        );
        let cfg = reviewer_config(base, parent);
        let secrets = cfg.known_secrets.clone();
        Ok(Some(Prepared {
            cfg,
            brief,
            adapter_id,
            agent: adapter.label,
            secrets,
        }))
    }

    /// The reviewer's brief (§1): objective, issue, branch, tested commit, diff summary and the
    /// latest result of each check. Nothing of the implementation session is read.
    async fn collect_brief(
        &self,
        project: &ProjectServices,
        row: &TaskRow,
        branch: &str,
        nonce: &str,
        head_sha: &GitSha,
    ) -> Result<String, TaskError> {
        let (cwd, _) = self.cwd_of(project, row).await?;
        let (store, id) = (Arc::clone(&self.inner.deps.store), row.id.clone());
        let (base, checks) = blocking(move || {
            let base = store.transact(|tx| {
                let mut stmt = tx.sql().prepare(
                    "SELECT json_extract(envelope_json, '$.payload.worktree.head_sha') FROM events \
                     WHERE task_id = ?1 AND type = 'task.checkpoint_recorded' \
                     AND json_extract(envelope_json, '$.payload.worktree') IS NOT NULL \
                     ORDER BY seq LIMIT 1",
                )?;
                let base: Option<Option<String>> = stmt
                    .query_map([id.as_str()], |r| r.get(0))?
                    .next()
                    .transpose()?;
                Ok(base.flatten())
            })?;
            Ok((base, store.checks_of(&id)?))
        })
        .await?;
        let set = if self.review_fault(ReviewFault::ChangeSet) {
            None
        } else {
            change_set(&project.git, &cwd, base.as_deref()).await.ok()
        };
        let diff_unreadable = set.is_none();
        if diff_unreadable {
            tracing::warn!(task_id = %row.id.as_str(), "the reviewer's changed-file list could not be read");
        }
        let (diff, capped) = set.map_or((Vec::new(), false), |set| {
            let capped = set.files_capped || set.files.len() > DIFF_LINES_MAX;
            let lines = set
                .files
                .iter()
                .take(DIFF_LINES_MAX)
                .map(|f| {
                    let counts = match (f.added, f.removed) {
                        (Some(a), Some(r)) => format!(" (+{a} -{r})"),
                        _ if f.binary => " (binary)".to_owned(),
                        _ => String::new(),
                    };
                    let note = if f.sensitive {
                        " (content not shown)"
                    } else {
                        ""
                    };
                    format!("{:?} {}{counts}{note}", f.kind, shown_path(&f.path))
                })
                .collect();
            (lines, capped)
        });
        // The latest run of each check name.
        let mut latest: Vec<&agentdock_store::CheckRow> = Vec::new();
        for c in &checks {
            match latest.iter_mut().find(|l| l.name == c.name) {
                Some(l) => *l = c,
                None => latest.push(c),
            }
        }
        // What is sent to an agent is not redacted by the runtime (as `prompts::repair_section`).
        let redactor = &self.inner.deps.redactor;
        let check_lines: Vec<String> = latest
            .iter()
            .map(|c| {
                let name = redactor.redact_text(&c.name).value;
                match c.exit_code {
                    Some(code) => format!("{name}: {:?} (exit {code})", c.state),
                    None => format!("{name}: {:?}", c.state),
                }
            })
            .collect();
        let moved = self
            .head(project, row)
            .await
            .ok()
            .map(|h| h.sha)
            .filter(|sha| !sha.eq_ignore_ascii_case(head_sha.as_str()));
        let issue_title = lock(&self.inner.meta)
            .get(&row.id)
            .and_then(|m| m.issue_title.clone());
        let issue_url = self.issue_url(&row.id).await?;
        let issue = issue_url
            .as_deref()
            .map(|url| (issue_title.as_deref().unwrap_or(""), url));
        Ok(review_brief(&ReviewBrief {
            objective: &row.objective,
            issue,
            branch,
            head_sha: head_sha.as_str(),
            moved_head: moved.as_deref(),
            diff: &diff,
            diff_capped: capped,
            diff_unreadable,
            checks: &check_lines,
            nonce,
        }))
    }

    /// Step 2 after `prompt` returned (or did not, row (d)): under the task lock, decide from the
    /// stored state ([`plan_turn`]), write steps 3 / 4 and close the reviewer inside the same lock,
    /// send the task back or stop it for a `blocking` verdict, remove this round's registration,
    /// then (after the lock) tell a waiting test.
    async fn handle_turn(&self, r: &Round<'_>, end: TurnEnd) -> Handled {
        if let Some(hold) = &self.inner.hooks.review_turn_before_lock {
            hold.notified().await;
        }
        let guard = self.lock_task(r.task).await;
        let back = match self.act_on_turn(&guard, r, end).await {
            Ok(Handled::Wait) => return Handled::Wait,
            Ok(Handled::Done(back)) => back,
            Err(e) => {
                tracing::error!(session_id = %r.session.as_str(), error = %e, "reviewer turn not recorded");
                if self.round_registered(r.task, r.generation) {
                    self.set_review_failure(&guard, ReviewFailureCode::NotRecorded, Some(&e));
                }
                // The session may still be alive and nothing was written for it: close it, as a
                // stale reviewer is, so that it does not outlive its round.
                self.close_reviewer(ShutdownSite::Stale, r, SessionOutcome::Failed, true)
                    .await;
                None
            }
        };
        self.remove_round(&guard, r.generation);
        drop(guard);
        if let Some(done) = &self.inner.hooks.review_turn_after_unlock {
            done.notify_one();
        }
        Handled::Done(back)
    }

    async fn act_on_turn(
        &self,
        guard: &TaskGuard,
        r: &Round<'_>,
        end: TurnEnd,
    ) -> Result<Handled, TaskError> {
        let prompted = match &end.result {
            None => Prompted::Silent,
            Some(Ok(_)) => Prompted::Ok,
            Some(Err(OrchestratorError::Closed)) => Prompted::Closed,
            Some(Err(OrchestratorError::NotIdle(_))) => Prompted::NotIdle,
            Some(Err(
                OrchestratorError::WriteFailed(_)
                | OrchestratorError::Internal(_)
                | OrchestratorError::Store(_),
            )) => Prompted::NotStored,
            Some(Err(OrchestratorError::DispatchRefused(_))) => Prompted::Refused,
            Some(Err(_)) => Prompted::Other,
        };
        let facts = self.review_facts(r).await?;
        match plan_turn(prompted, &facts) {
            Plan::Wait => Ok(Handled::Wait),
            Plan::Skip => {
                if facts.has_verdict && prompted != Prompted::Closed {
                    tracing::error!(session_id = %r.session.as_str(), "the reviewer already has a verdict");
                }
                Ok(Handled::Done(None))
            }
            Plan::Stale { cancel_first } => {
                let outcome = if facts.newer {
                    SessionOutcome::Superseded
                } else {
                    outcome_after(facts.task)
                };
                self.close_reviewer(ShutdownSite::Stale, r, outcome, cancel_first)
                    .await;
                Ok(Handled::Done(None))
            }
            Plan::Refused => {
                if let Some(Err(OrchestratorError::DispatchRefused(refusal))) = end.result {
                    tracing::warn!(session_id = %r.session.as_str(), code = refusal.code(), "review brief refused");
                    let exit = PhaseExit::SafetyPause {
                        reason: InterruptionReason::AuthRequired,
                        expected: TaskState::Review,
                        launch: None,
                        refusal: Some(refusal),
                    };
                    self.phase_exit_locked(guard, r.task, exit).await?;
                }
                Ok(Handled::Done(None))
            }
            Plan::Verdict {
                fixed,
                cancel_first,
            } => {
                if prompted == Prompted::NotIdle {
                    tracing::error!(session_id = %r.session.as_str(), "the reviewer's turn was refused as not idle");
                }
                let turn = end.result.and_then(Result::ok);
                let recorded = self.record_verdict(r, fixed, turn).await?;
                if end.timed_out && recorded.error == Some(ReviewVerdictError::TurnNotEnded) {
                    self.set_review_failure(guard, ReviewFailureCode::TurnTimeout, None);
                }
                let outcome = if recorded.verdict == ReviewVerdict::Unparseable {
                    SessionOutcome::Failed
                } else {
                    SessionOutcome::Succeeded
                };
                self.close_reviewer(ShutdownSite::AfterVerdict, r, outcome, cancel_first)
                    .await;
                if recorded.verdict != ReviewVerdict::Blocking {
                    return Ok(Handled::Done(None));
                }
                // The verdict is stored and the reviewer handled: an error here only means that
                // the task stays in `review`, where the user can send it back.
                match self.after_blocking_verdict(guard, r.task).await {
                    Ok(back) => Ok(Handled::Done(back)),
                    Err(e) => {
                        tracing::error!(task_id = %r.task.as_str(), error = %e, "blocking verdict recorded, but the task was not sent back");
                        self.set_review_failure(guard, ReviewFailureCode::NotSentBack, Some(&e));
                        Ok(Handled::Done(None))
                    }
                }
            }
        }
    }

    async fn review_facts(&self, r: &Round<'_>) -> Result<Facts, TaskError> {
        if self.review_fault(ReviewFault::Facts) {
            return Err(TaskError::Session(OrchestratorError::Internal(
                "injected facts failure".into(),
            )));
        }
        let (store, task, session) = (
            Arc::clone(&self.inner.deps.store),
            r.task.clone(),
            r.session.clone(),
        );
        let registered = self.round_registered(r.task, r.generation);
        blocking(move || {
            run_tx(&store, |tx| {
                let row = tx.task(&task)?.ok_or(TaskError::NotFound)?;
                let flag = |sql: &str, params: [&str; 2]| -> Result<bool, TaskError> {
                    tx.sql()
                        .query_row(sql, params, |r| r.get::<_, i64>(0))
                        .map(|n| n != 0)
                        .map_err(sqlite)
                };
                let newer = flag(
                    "SELECT EXISTS(SELECT 1 FROM sessions WHERE task_id = ?1 AND role = 'review' \
                     AND rowid > (SELECT rowid FROM sessions WHERE session_id = ?2))",
                    [task.as_str(), session.as_str()],
                )?;
                let authority = store.authority();
                let event = |kind: &str| {
                    tx.sql()
                        .query_row(
                            "SELECT EXISTS(SELECT 1 FROM events WHERE authority_id = ?1 \
                             AND session_id = ?2 AND type = ?3)",
                            [authority.as_str(), session.as_str(), kind],
                            |r| r.get::<_, i64>(0),
                        )
                        .map(|n| n != 0)
                        .map_err(sqlite)
                };
                Ok(Facts {
                    task: row.state,
                    session: tx.session_info(&session)?.map(|i| i.state),
                    registered,
                    newer,
                    has_verdict: event("session.review_verdict_recorded")?,
                    has_denial: event("session.denial_limit_reached")?,
                })
            })
        })
        .await
    }

    /// Steps 3 and 4 in one transaction: parse the turn's text (or take `fixed`), then
    /// `write_verdict` with the app redactor plus the adapter's known secrets.
    async fn record_verdict(
        &self,
        r: &Round<'_>,
        fixed: Option<ReviewVerdictError>,
        turn: Option<(TurnId, StopReason)>,
    ) -> Result<VerdictRecorded, TaskError> {
        if self.review_fault(ReviewFault::RecordVerdict) {
            return Err(TaskError::Session(OrchestratorError::Internal(
                "injected verdict failure".into(),
            )));
        }
        let entry = lock(&self.inner.reviews_in_flight)
            .get(r.task)
            .filter(|e| e.generation == r.generation)
            .map(|e| (e.nonce.clone(), e.head_sha.clone()));
        let Some((nonce, head_sha)) = entry else {
            return Err(TaskError::Transition("the review round is gone".into()));
        };
        let row = self.row(r.task).await?;
        let ctx = VerdictContext {
            project_id: row.project_id,
            task_id: r.task.clone(),
            session_id: r.session.clone(),
            adapter_id: r.adapter.clone(),
            head_sha,
        };
        let redactor = self.inner.deps.redactor.with_extra_known_secrets(r.secrets);
        let store = Arc::clone(&self.inner.deps.store);
        blocking(move || {
            run_tx(&store, |tx| {
                let parsed = match (fixed, turn) {
                    (Some(kind), _) => Err(kind),
                    (None, Some((turn, stop))) => {
                        turn_agent_text(tx, store.authority(), &ctx.session_id, &turn)?
                            .parse(&nonce, stop)
                    }
                    (None, None) => Err(ReviewVerdictError::TurnNotEnded),
                };
                write_verdict(tx, &store, &ctx, &redactor, parsed)
            })
        })
        .await
    }

    /// Closes the reviewer after its turn was handled. `shutdown` refuses while an approval of
    /// the session is pending (`ApprovalPending`): cancel it and retry once; a second failure is
    /// logged and leaves the session open (`reviewer_status` then says `close_failed`).
    async fn close_reviewer(
        &self,
        site: ShutdownSite,
        r: &Round<'_>,
        outcome: SessionOutcome,
        cancel_first: bool,
    ) {
        let cancel = || async {
            let approvals = &self.inner.deps.approvals;
            if let Err(e) = approvals
                .cancel_for_session(r.session, CancelActor::Orchestrator)
                .await
            {
                tracing::warn!(session_id = %r.session.as_str(), error = %e, "pending approval of the reviewer not cancelled");
            }
        };
        if cancel_first {
            cancel().await;
        }
        let mut closed = self.shutdown_session(site, r.rt, outcome).await;
        if matches!(closed, Err(OrchestratorError::ApprovalPending)) {
            cancel().await;
            closed = self.shutdown_session(site, r.rt, outcome).await;
        }
        match closed {
            Ok(()) => {
                lock(&self.inner.sessions).remove(r.session);
            }
            Err(e) => {
                tracing::warn!(session_id = %r.session.as_str(), error = %e, "reviewer session not closed")
            }
        }
    }

    fn review_fault(&self, at: ReviewFault) -> bool {
        self.inner
            .hooks
            .review_fault
            .as_ref()
            .is_some_and(|fault| fault(at))
    }

    /// `SessionRuntime::shutdown`, unless a test hook vetoes it (then it counts as failed).
    pub(crate) async fn shutdown_session(
        &self,
        site: ShutdownSite,
        rt: &SessionRuntime,
        outcome: SessionOutcome,
    ) -> Result<(), OrchestratorError> {
        let skipped = self
            .inner
            .hooks
            .skip_shutdown
            .as_ref()
            .is_some_and(|skip| skip(site, rt.session_id()));
        if skipped {
            return Err(OrchestratorError::Internal(
                "shutdown skipped by a test hook".into(),
            ));
        }
        rt.shutdown(outcome).await
    }

    /// Removes the round of `generation`, only if it is still the task's entry. The guard proves
    /// the task lock is held.
    pub(crate) fn remove_round(&self, guard: &TaskGuard, generation: u64) {
        let mut rounds = lock(&self.inner.reviews_in_flight);
        if rounds
            .get(&guard.task)
            .is_some_and(|e| e.generation == generation)
        {
            rounds.remove(&guard.task);
        }
    }

    /// Removes the task's round whatever its generation: H0 step 4 (a task end owns the task and
    /// has closed every session). The guard proves the task lock is held.
    pub(crate) fn end_review_round(&self, guard: &TaskGuard) {
        lock(&self.inner.reviews_in_flight).remove(&guard.task);
        self.clear_review_failure(guard);
    }

    fn round_registered(&self, task: &TaskId, generation: u64) -> bool {
        lock(&self.inner.reviews_in_flight)
            .get(task)
            .is_some_and(|e| e.generation == generation)
    }

    /// [`TaskService::drop_round`] for a round that failed before its turn: the user sees why.
    async fn fail_round(
        &self,
        task: &TaskId,
        generation: u64,
        code: ReviewFailureCode,
        error: &TaskError,
        agent: Option<String>,
    ) {
        let guard = self.lock_task(task).await;
        if self.round_registered(task, generation) {
            self.set_review_failure_of(&guard, code, Some(error), agent);
        }
        self.remove_round(&guard, generation);
        self.unregister_launch(task, generation);
    }

    /// The end of a round that never reached its turn: its registration (if still this
    /// generation's) and its launch entry.
    async fn drop_round(&self, task: &TaskId, generation: u64) {
        let guard = self.lock_task(task).await;
        self.remove_round(&guard, generation);
        self.unregister_launch(task, generation);
    }

    /// P8-3b step 5 / 6: `Some(false)` while a round is in flight; `Some(true)` when no round is
    /// but a review session is still open (its shutdown failed); `None` otherwise. Inside `tx`,
    /// so a command reads it under the lock it holds.
    pub(crate) fn reviewer_status_in(
        &self,
        tx: &Tx<'_>,
        task: &TaskId,
    ) -> Result<Option<bool>, TaskError> {
        if lock(&self.inner.reviews_in_flight).contains_key(task) {
            return Ok(Some(false));
        }
        let open: i64 = tx
            .sql()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sessions WHERE task_id = ?1 AND role = 'review' \
                 AND state NOT IN ('closed', 'failed'))",
                [task.as_str()],
                |r| r.get(0),
            )
            .map_err(sqlite)?;
        Ok((open != 0).then_some(true))
    }

    /// [`TaskService::reviewer_status_in`] on its own (the findings view and tests).
    /// Takes the task lock, so it never reads while a step 2 is half done.
    #[doc(hidden)]
    pub async fn reviewer_status(&self, task: &TaskId) -> Result<Option<bool>, TaskError> {
        let _guard = self.lock_task(task).await;
        let (store, id, this) = (
            Arc::clone(&self.inner.deps.store),
            task.clone(),
            self.clone(),
        );
        blocking(move || run_tx(&store, |tx| this.reviewer_status_in(tx, &id))).await
    }

    /// The unexpected-close watcher for a reviewer session (P8-3a step 8): T30 only when the task
    /// is in `review`, this is its latest review session and it has no verdict yet (after one,
    /// step 2 owns the reviewer and an exit is no interruption). A failed reviewer's code and
    /// message reach the interruption as a coding session's do. Under the task lock.
    pub(crate) async fn reviewer_closed(
        &self,
        guard: &TaskGuard,
        task: &TaskId,
        session: &SessionId,
        adapter: &AdapterId,
        reason: InterruptionReason,
        actor: ActorKind,
    ) -> Result<(), TaskError> {
        debug_assert_eq!(&guard.task, task);
        let (store, id, session) = (
            Arc::clone(&self.inner.deps.store),
            task.clone(),
            session.clone(),
        );
        let adapter = adapter.clone();
        blocking(move || {
            run_tx(&store, |tx| {
                let row = tx.task(&id)?.ok_or(TaskError::NotFound)?;
                if row.state != TaskState::Review {
                    return Ok(());
                }
                let newer: i64 = tx
                    .sql()
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM sessions WHERE task_id = ?1 AND role = 'review' \
                         AND rowid > (SELECT rowid FROM sessions WHERE session_id = ?2))",
                        [id.as_str(), session.as_str()],
                        |r| r.get(0),
                    )
                    .map_err(sqlite)?;
                let verdict: i64 = tx
                    .sql()
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM events WHERE authority_id = ?1 \
                         AND session_id = ?2 AND type = 'session.review_verdict_recorded')",
                        [store.authority().as_str(), session.as_str()],
                        |r| r.get(0),
                    )
                    .map_err(sqlite)?;
                if newer != 0 || verdict != 0 {
                    return Ok(());
                }
                let Some(phase) = phase_left(tx, &row)? else {
                    return Ok(());
                };
                let failure = session_failure(tx, &session)?.unwrap_or_default();
                let (reason, actor) = failure.cause((reason, actor));
                let mut p = change(TaskState::Review, TaskState::Interrupted, TaskTrigger::Interruption);
                p.interruption = Some(Interruption {
                    reason,
                    phase,
                    detail: failure.detail,
                    retry_hint: None,
                    auto_resume_armed: false,
                    summary_id: None,
                    open_operation_ids: None,
                });
                let by = (actor, Some(&adapter));
                transition_with_rules(tx, &store, &id, p, by, failure.rules)
            })
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SessionState as S;

    fn facts(task: TaskState, session: S) -> Facts {
        Facts {
            task,
            session: Some(session),
            registered: true,
            newer: false,
            has_verdict: false,
            has_denial: false,
        }
    }

    fn parse() -> Plan {
        Plan::Verdict {
            fixed: None,
            cancel_first: false,
        }
    }

    #[test]
    fn ended_turn_of_the_current_reviewer_is_parsed() {
        let f = facts(TaskState::Review, S::Idle);
        assert_eq!(plan_turn(Prompted::Ok, &f), parse());
    }

    /// Row (a) alone: `prompt` did not return `Ok`, so only (a) keeps a session that is gone from
    /// being acted on (without it `NotIdle` + `Disconnected` would cancel and record a verdict).
    #[test]
    fn a_session_that_is_gone_is_the_watchers_whatever_prompt_failed_with() {
        for live in [S::Disconnected, S::Closed, S::Failed] {
            for prompted in [
                Prompted::Closed,
                Prompted::NotIdle,
                Prompted::NotStored,
                Prompted::Refused,
                Prompted::Other,
            ] {
                let f = facts(TaskState::Review, live);
                assert_eq!(plan_turn(prompted, &f), Plan::Skip, "{live:?} {prompted:?}");
            }
        }
        let mut f = facts(TaskState::Review, S::Idle);
        f.session = None;
        assert_eq!(plan_turn(Prompted::Ok, &f), Plan::Skip);
    }

    /// Row (a'') alone: `prompt` returned `Ok` but the stored session is live and not idle. (a)
    /// does not cover these states, only the `Ok` guard does.
    #[test]
    fn an_ok_turn_on_a_live_session_that_is_not_idle_is_not_parsed() {
        for live in [S::Active, S::AwaitingPermission] {
            let f = facts(TaskState::Review, live);
            assert_eq!(plan_turn(Prompted::Ok, &f), Plan::Skip, "{live:?}");
        }
    }

    /// `Ok` on a gone session is answered by (a) and by the `Ok` guard: the two overlap here on
    /// purpose, and the two tests above are what tells them apart.
    #[test]
    fn an_ok_turn_on_a_session_that_is_gone_is_not_parsed() {
        for live in [S::Disconnected, S::Closed, S::Failed] {
            let f = facts(TaskState::Review, live);
            assert_eq!(plan_turn(Prompted::Ok, &f), Plan::Skip, "{live:?}");
        }
    }

    #[test]
    fn closed_error_with_a_live_session_writes_nothing() {
        // Rows (a') and (a''): a `shutdown` of this session owns it.
        for live in [S::Idle, S::Active, S::AwaitingPermission] {
            let f = facts(TaskState::Review, live);
            assert_eq!(plan_turn(Prompted::Closed, &f), Plan::Skip, "{live:?}");
        }
    }

    #[test]
    fn an_existing_verdict_is_never_written_again() {
        let mut f = facts(TaskState::Review, S::Idle);
        f.has_verdict = true;
        for prompted in [Prompted::Ok, Prompted::NotStored, Prompted::NotIdle] {
            assert_eq!(plan_turn(prompted, &f), Plan::Skip, "{prompted:?}");
        }
    }

    #[test]
    fn a_reviewer_the_task_left_or_that_a_newer_one_replaced_is_closed_without_a_verdict() {
        let left = facts(TaskState::Interrupted, S::Idle);
        let mut replaced = facts(TaskState::Review, S::Idle);
        replaced.newer = true;
        let mut unregistered = facts(TaskState::Review, S::Idle);
        unregistered.registered = false;
        for f in [left, replaced, unregistered] {
            assert_eq!(
                plan_turn(Prompted::Ok, &f),
                Plan::Stale {
                    cancel_first: false
                },
                "{f:?}"
            );
            assert_eq!(
                plan_turn(Prompted::NotStored, &f),
                Plan::Stale {
                    cancel_first: false
                }
            );
        }
    }

    #[test]
    fn denial_limit_wins_over_parsing_and_over_turn_not_ended() {
        let mut f = facts(TaskState::Review, S::Idle);
        f.has_denial = true;
        let denial = |cancel_first| Plan::Verdict {
            fixed: Some(ReviewVerdictError::DenialLimit),
            cancel_first,
        };
        assert_eq!(plan_turn(Prompted::Ok, &f), denial(false));
        assert_eq!(plan_turn(Prompted::NotStored, &f), denial(false));
        assert_eq!(plan_turn(Prompted::NotIdle, &f), denial(true));
    }

    #[test]
    fn a_turn_whose_end_was_not_stored_is_turn_not_ended() {
        for live in [S::Idle, S::Active] {
            let f = facts(TaskState::Review, live);
            assert_eq!(
                plan_turn(Prompted::NotStored, &f),
                Plan::Verdict {
                    fixed: Some(ReviewVerdictError::TurnNotEnded),
                    cancel_first: false
                },
                "{live:?}"
            );
        }
        let f = facts(TaskState::Review, S::AwaitingPermission);
        assert_eq!(plan_turn(Prompted::NotStored, &f), Plan::Skip);
    }

    #[test]
    fn not_idle_cancels_before_it_closes() {
        let f = facts(TaskState::Review, S::Active);
        assert_eq!(
            plan_turn(Prompted::NotIdle, &f),
            Plan::Verdict {
                fixed: Some(ReviewVerdictError::TurnNotEnded),
                cancel_first: true
            }
        );
        let f = facts(TaskState::Running, S::Active);
        assert_eq!(
            plan_turn(Prompted::NotIdle, &f),
            Plan::Stale { cancel_first: true }
        );
    }

    /// Row (r): only the current round's refusal pauses the task.
    #[test]
    fn a_refused_brief_pauses_only_the_current_round() {
        let f = facts(TaskState::Review, S::Idle);
        assert_eq!(plan_turn(Prompted::Refused, &f), Plan::Refused);
        let left = facts(TaskState::Interrupted, S::Idle);
        let mut replaced = facts(TaskState::Review, S::Idle);
        replaced.newer = true;
        for f in [left, replaced] {
            let stale = Plan::Stale {
                cancel_first: false,
            };
            assert_eq!(plan_turn(Prompted::Refused, &f), stale, "{f:?}");
        }
    }

    /// Row (d): only a reviewer that still has its turn, of the task's current round, is closed
    /// while `prompt` has not returned; the kind follows `session.denial_limit_reached`.
    #[test]
    fn a_silent_reviewer_is_closed_only_as_the_current_one_with_a_live_turn() {
        for live in [S::Active, S::AwaitingPermission] {
            for (has_denial, kind) in [
                (true, ReviewVerdictError::DenialLimit),
                (false, ReviewVerdictError::TurnNotEnded),
            ] {
                let mut f = facts(TaskState::Review, live);
                f.has_denial = has_denial;
                assert_eq!(
                    plan_turn(Prompted::Silent, &f),
                    Plan::Verdict {
                        fixed: Some(kind),
                        cancel_first: true
                    }
                );
            }
        }
        let wait = |f: Facts| assert_eq!(plan_turn(Prompted::Silent, &f), Plan::Wait, "{f:?}");
        for gone in [S::Starting, S::Idle, S::Disconnected, S::Closed, S::Failed] {
            wait(facts(TaskState::Review, gone));
        }
        wait(facts(TaskState::Interrupted, S::Active));
        for change in [
            |f: &mut Facts| f.newer = true,
            |f: &mut Facts| f.registered = false,
            |f: &mut Facts| f.has_verdict = true,
            |f: &mut Facts| f.session = None,
        ] {
            let mut f = facts(TaskState::Review, S::Active);
            change(&mut f);
            wait(f);
        }
    }

    #[test]
    fn other_errors_and_an_ok_that_is_not_idle_write_nothing() {
        let f = facts(TaskState::Review, S::Idle);
        assert_eq!(plan_turn(Prompted::Other, &f), Plan::Skip);
        let f = facts(TaskState::Review, S::Active);
        assert_eq!(plan_turn(Prompted::Ok, &f), Plan::Skip);
    }
}
