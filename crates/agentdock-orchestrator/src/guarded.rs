//! `execute_guarded` (P4-3b): every non-repeatable operation AgentDock itself performs
//! (`docs/tasks/P4-3-approval-engine.md` §4, §5 P4-3b, §5A group O;
//! `docs/contracts/checkpoint-and-replay.md` Rules 1–11).
//!
//! # Order
//!
//! 1. One transaction: `operation.recorded` (orchestrator) + `approval.requested{host_policy}`
//!    (policy) + for a blocking request T12 / T33 / T40 (policy).
//! 2. The policy decides ([`decide`] with the operation kind's class; user-only kinds always go
//!    to the user), or the user, the expiry loop or a phase exit resolves the approval through
//!    the P4-3a paths. Anything but `approved` ends here. A policy approval re-reads the project
//!    tier in the transaction that records it (`ApprovalService::resolve_locked`).
//! 3. One transaction: `operation.started` (orchestrator). **Only after it committed** the effect
//!    is spawned. A refused start closes the unused grant (`invalidated` + `abandoned`).
//! 4. One transaction with the result: `operation.succeeded` / `operation.failed` (integration),
//!    or `operation.outcome_unknown{cause: killed}` (orchestrator) for an unknown outcome, a
//!    panic, an abort by [`ApprovalService::abort_started_operations_for_task`] or a dropped
//!    caller. A per-operation `settled` flag makes the first of these paths the only writer.
//!
//! A started `pr_merge` is never aborted and never gets `outcome_unknown{killed}` (Rule 8): an
//! abort request is refused, a dropped caller leaves it running and its result is still written,
//! and an unknown outcome leaves it `started` for recovery (`host_crash`) and reconciliation.

use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use agentdock_core::payload::approval::ResolvedState;
use agentdock_core::payload::common::Failure;
use agentdock_core::payload::operation::{
    AbandonReason, FailureEffect, OperationResult, OperationTarget, OutcomeUnknownCause,
};
use agentdock_core::payload::{
    ApprovalRequestedPayload, OperationAbandonedPayload, OperationFailedPayload,
    OperationOutcomeUnknownPayload, OperationRecordedPayload, OperationStartedPayload,
    OperationSucceededPayload,
};
use agentdock_core::redact::{RedactionRule, Redactor};
use agentdock_core::{
    ActorKind, ApprovalId, ApprovalReturnState, ApprovalScope, ApprovalSource, ApprovalState,
    EventBody, EventEnvelope, OperationId, OperationKind, OperationState, ProjectId,
    ReconcileStrategy, Repeatability, TaskId, TaskState, TaskTrigger,
};
use agentdock_policy::tier::tighten;
use agentdock_policy::{decide, PathVerdict, PolicyDecision};
use agentdock_store::{Store, StreamItem, Tx};
use serde_json::Value;
use tokio::sync::watch;
use tokio::task::{AbortHandle, JoinError, JoinHandle};

use crate::approvals::{
    back_state, blocking, operation_class, read_record, resolved, run_tx, store_error, task_change,
    tier_for_task, timestamp_after, ApprovalError, ApprovalService, Outcome, Writer,
};
use crate::bound::{bound_within, ERROR_MESSAGE, TEXT};

/// How long [`ApprovalService::abort_started_operations_for_task`] waits for the results.
const ABORT_WAIT: Duration = Duration::from_secs(15);
/// While waiting for a decision, the approval is re-read at least this often.
const RECHECK: Duration = Duration::from_secs(2);

pub struct OperationRequest {
    pub task_id: TaskId,
    /// P2-1 enum.
    pub kind: OperationKind,
    /// Identity fields per kind + `description` (`checkpoint-and-replay.md` table).
    pub target: Value,
    /// P2-1 enum.
    pub reconcile_strategy: ReconcileStrategy,
    /// `Some(running|pr|ci)` = blocking (task is in that state; T12/T33/T40 then T17/T18/T19).
    /// `None` = non-blocking (task in verifying/review, or cleanup in completed/cancelled/failed):
    /// no task transition. Any other task state → [`GuardError::Rejected`] before anything is
    /// written (`checkpoint-and-replay.md` line 96).
    pub return_state: Option<ApprovalReturnState>,
    pub supersedes_operation_id: Option<OperationId>,
}

pub enum EffectOutcome {
    Succeeded {
        result: Value,
    },
    /// Only when the executor KNOWS the remote state: `effect: None` means "rejected before any
    /// remote effect" (Rule 5). Never use `Failed` for a killed / timed-out / unanswered effect.
    Failed {
        effect: FailureEffect,
        error: String,
    },
    /// Killed, timed out, or no answer: written as `operation.outcome_unknown{cause: killed}`;
    /// reconcile later.
    Unknown {
        error: String,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum GuardError {
    /// By the user.
    #[error("approval denied")]
    Denied,
    /// By a `deny` rule of `policy.json`; the user was not asked.
    #[error("denied by a policy rule")]
    DeniedByPolicy,
    #[error("approval expired")]
    Expired,
    #[error("approval cancelled")]
    Cancelled,
    #[error("store rejected: {0}")]
    Rejected(String),
    #[error("effect outcome unknown")]
    OutcomeUnknown,
    #[error("operation failed: {0}")]
    Failed(String),
    /// The effect succeeded, but the store refused its result: the operation stays `started`
    /// until recovery makes it `outcome_unknown`.
    #[error("the operation was done, but its result was not recorded: {0}")]
    NotRecorded(String),
    #[error("a started pr_merge cannot be aborted")]
    Uninterruptible,
}

fn rejected(e: ApprovalError) -> GuardError {
    match e {
        ApprovalError::Rejected(m) => GuardError::Rejected(m),
        other => GuardError::Rejected(other.to_string()),
    }
}

/// One operation `execute_guarded` has started and not finished.
struct InFlight {
    task: TaskId,
    kind: OperationKind,
    abort: AbortHandle,
    /// `true` once the operation's single terminal event is committed (or none will be).
    done: watch::Receiver<bool>,
}

/// The in-flight registry of one [`ApprovalService`].
#[derive(Clone, Default)]
pub(crate) struct Registry(Arc<Mutex<HashMap<OperationId, InFlight>>>);

impl Registry {
    fn map(&self) -> MutexGuard<'_, HashMap<OperationId, InFlight>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// How an operation that reached `started` ends.
enum Terminal {
    Succeeded(Option<OperationResult>),
    Failed {
        effect: FailureEffect,
        message: String,
    },
    Killed,
    /// The caller went away before the effect was spawned (see [`StartGuard`]).
    NotStarted,
}

/// Writes the single terminal event of one operation (the first caller wins).
#[derive(Clone)]
struct Finisher {
    store: Arc<Store>,
    redactor: Arc<Redactor>,
    registry: Registry,
    settled: Arc<AtomicBool>,
    done: Arc<watch::Sender<bool>>,
    project: ProjectId,
    task: TaskId,
    op: OperationId,
    approval: ApprovalId,
    kind: OperationKind,
}

impl Finisher {
    /// Blocking. Only the first call writes; every later call returns `Ok(())` at once.
    fn finish(&self, t: Terminal) -> Result<(), ApprovalError> {
        if self.settled.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let written = self.write(t);
        self.registry.map().remove(&self.op);
        self.done.send_replace(true);
        written
    }

    fn finish_logged(&self, t: Terminal) {
        if let Err(e) = self.finish(t) {
            tracing::warn!(operation_id = %self.op.as_str(), error = %e, "operation result not recorded");
        }
    }

    fn writer(&self) -> Writer<'_> {
        Writer {
            store: &self.store,
            project: &self.project,
            task: &self.task,
            adapter: None,
        }
    }

    fn write(&self, t: Terminal) -> Result<(), ApprovalError> {
        let mut rules = BTreeSet::new();
        let (actor, body) = match t {
            Terminal::Succeeded(result) => (
                ActorKind::Integration,
                EventBody::OperationSucceeded(OperationSucceededPayload {
                    operation_id: self.op.clone(),
                    result,
                }),
            ),
            Terminal::Failed { effect, message } => {
                let red = self.redactor.redact_text(&message);
                rules.extend(red.applied);
                let (message, cut) = bound_within(&red.value, ERROR_MESSAGE);
                if cut {
                    rules.insert(RedactionRule::Truncated);
                }
                (
                    ActorKind::Integration,
                    EventBody::OperationFailed(OperationFailedPayload {
                        operation_id: self.op.clone(),
                        error: Failure {
                            code: "operation_failed".into(),
                            message: Some(message),
                        },
                        effect,
                    }),
                )
            }
            Terminal::Killed if self.kind == OperationKind::PrMerge => {
                // Rule 8 / mutation `b5_kill_started_merge`: left `started`; only recovery
                // (`host_crash`) and reconciliation settle it.
                tracing::warn!(operation_id = %self.op.as_str(), "pr_merge outcome unknown; left started");
                return Ok(());
            }
            Terminal::Killed => (
                ActorKind::Orchestrator,
                EventBody::OperationOutcomeUnknown(OperationOutcomeUnknownPayload {
                    operation_id: self.op.clone(),
                    cause: OutcomeUnknownCause::Killed,
                }),
            ),
            Terminal::NotStarted => {
                return run_tx(&self.store, |tx| self.close_unstarted(tx).map(|_| ()));
            }
        };
        run_tx(&self.store, |tx| {
            self.writer().append(tx, None, actor, body, &rules)
        })
    }

    /// The effect never ran. A `started` operation → `failed{effect: none}` (orchestrator: it
    /// knows nothing was done); a `recorded` one with an approved, unused grant →
    /// `approval.resolved{invalidated}` + `operation.abandoned{approval_invalidated}`
    /// (orchestrator). Returns whether it wrote anything.
    fn close_unstarted(&self, tx: &mut Tx<'_>) -> Result<bool, ApprovalError> {
        let none = BTreeSet::new();
        let state: Option<String> = tx
            .sql()
            .query_row(
                "SELECT (SELECT state FROM operations WHERE operation_id = ?1)",
                [self.op.as_str()],
                |r| r.get(0),
            )
            .map_err(|e| store_error(e.into()))?;
        let state =
            state.and_then(|s| serde_json::from_value::<OperationState>(Value::String(s)).ok());
        if state == Some(OperationState::Started) {
            self.writer().append(
                tx,
                None,
                ActorKind::Orchestrator,
                EventBody::OperationFailed(OperationFailedPayload {
                    operation_id: self.op.clone(),
                    error: Failure {
                        code: "effect_not_started".into(),
                        message: None,
                    },
                    effect: FailureEffect::None,
                }),
                &none,
            )?;
            return Ok(true);
        }
        let Some(rec) = read_record(tx, &self.approval)? else {
            return Ok(false);
        };
        if state != Some(OperationState::Recorded)
            || rec.state != ApprovalState::Approved
            || rec.consumed
        {
            return Ok(false);
        }
        let w = self.writer();
        w.append(
            tx,
            None,
            ActorKind::Orchestrator,
            resolved(&rec, ResolvedState::Invalidated, None, None, None),
            &none,
        )?;
        w.append(
            tx,
            None,
            ActorKind::Orchestrator,
            EventBody::OperationAbandoned(OperationAbandonedPayload {
                operation_id: self.op.clone(),
                reason: AbandonReason::ApprovalInvalidated,
            }),
            &none,
        )?;
        Ok(true)
    }
}

/// Spawns `f` on the blocking pool, or on a plain thread outside a runtime (Drop cannot await).
fn in_background(f: impl FnOnce() + Send + 'static) {
    match tokio::runtime::Handle::try_current() {
        Ok(rt) => {
            rt.spawn_blocking(f);
        }
        Err(_) => {
            std::thread::spawn(f);
        }
    }
}

/// Armed from the `operation.started` commit until the effect is spawned: a caller dropped in
/// between leaves no `started` operation behind ([`Finisher::close_unstarted`]).
struct StartGuard(Option<Finisher>);

impl Drop for StartGuard {
    fn drop(&mut self) {
        if let Some(fin) = self.0.take() {
            in_background(move || fin.finish_logged(Terminal::NotStarted));
        }
    }
}

/// The running effect. Dropped while the effect runs (the caller dropped `execute_guarded`,
/// §5A row O3): the effect is aborted (its processes die with it: `kill_on_drop`) and
/// `outcome_unknown{killed}` is written unless another path already settled the operation.
struct Running {
    handle: Option<JoinHandle<EffectOutcome>>,
    fin: Finisher,
}

impl Drop for Running {
    fn drop(&mut self) {
        let Some(handle) = self.handle.take() else {
            return;
        };
        let fin = self.fin.clone();
        if fin.kind == OperationKind::PrMerge {
            // Uninterruptible: keep it running and still record its result.
            if let Ok(rt) = tokio::runtime::Handle::try_current() {
                rt.spawn(async move {
                    let (terminal, _) = settle(outcome_of(handle.await));
                    in_background(move || fin.finish_logged(terminal));
                });
            }
            return;
        }
        handle.abort();
        in_background(move || fin.finish_logged(Terminal::Killed));
    }
}

fn outcome_of(joined: Result<EffectOutcome, JoinError>) -> EffectOutcome {
    match joined {
        Ok(outcome) => outcome,
        Err(e) if e.is_panic() => EffectOutcome::Unknown {
            error: "the effect panicked".into(),
        },
        Err(_) => EffectOutcome::Unknown {
            error: "the effect was aborted".into(),
        },
    }
}

/// The terminal event of an outcome and what `execute_guarded` returns for it.
fn settle(outcome: EffectOutcome) -> (Terminal, Result<Value, GuardError>) {
    match outcome {
        EffectOutcome::Succeeded { result } => {
            let recorded = serde_json::from_value::<OperationResult>(result.clone())
                .ok()
                .filter(|r| r.remote_sha.is_some() || r.pr_number.is_some() || r.url.is_some());
            (Terminal::Succeeded(recorded), Ok(result))
        }
        EffectOutcome::Failed { effect, error } => (
            Terminal::Failed {
                effect,
                message: error.clone(),
            },
            Err(GuardError::Failed(error)),
        ),
        EffectOutcome::Unknown { .. } => (Terminal::Killed, Err(GuardError::OutcomeUnknown)),
    }
}

/// Read by the caller inside the transaction of step 1, before anything is written: what the new
/// operation supersedes, or a refusal. Unlike a check before `execute_guarded`, it cannot be out
/// of date when the operation is recorded.
pub(crate) type RecordGate =
    Box<dyn FnOnce(&Tx<'_>) -> Result<Option<OperationId>, ApprovalError> + Send>;

/// The events of step 1, built before the transaction.
struct Planned {
    task: TaskId,
    return_state: Option<ApprovalReturnState>,
    recorded: OperationRecordedPayload,
    requested: ApprovalRequestedPayload,
    rules: BTreeSet<RedactionRule>,
}

/// Step 1 inside one transaction; checks the task first so that a refusal writes nothing.
fn record_in_tx(tx: &mut Tx<'_>, store: &Store, p: &Planned) -> Result<ProjectId, ApprovalError> {
    let reject = |m: String| Err(ApprovalError::Rejected(m));
    let Some(task) = tx.task(&p.task).map_err(store_error)? else {
        return reject("unknown task".into());
    };
    let count = |sql: &str, arg: &str| -> Result<i64, ApprovalError> {
        tx.sql()
            .query_row(sql, [arg], |r| r.get(0))
            .map_err(|e| store_error(e.into()))
    };
    // Rule 5: non-repeatable work is not redone; a second attempt must name the first.
    let key = p.recorded.idempotency_key.as_str();
    if p.recorded.supersedes_operation_id.is_none()
        && count(
            "SELECT COUNT(*) FROM operations WHERE idempotency_key = ?1",
            key,
        )? > 0
    {
        return reject(
            "an operation with the same idempotency_key exists; it is not redone without \
             supersedes_operation_id (Rule 5)"
                .into(),
        );
    }
    if p.return_state.is_some()
        && count(
            "SELECT COUNT(*) FROM approvals WHERE task_id = ?1 AND state = 'pending' \
             AND return_state IS NOT NULL",
            p.task.as_str(),
        )? > 0
    {
        return reject("task has a pending blocking approval".into());
    }
    let allowed = match p.return_state {
        Some(rs) => task.state == back_state(rs),
        None => matches!(
            task.state,
            TaskState::Verifying
                | TaskState::Review
                | TaskState::Completed
                | TaskState::Cancelled
                | TaskState::Failed
        ),
    };
    if !allowed {
        return reject(format!(
            "return_state {:?} does not fit a task in {}",
            p.return_state.map(|r| r.as_str()),
            task.state.as_str()
        ));
    }
    let w = Writer {
        store,
        project: &task.project_id,
        task: &p.task,
        adapter: None,
    };
    let recorded = EventBody::OperationRecorded(p.recorded.clone());
    w.append(tx, None, ActorKind::Orchestrator, recorded, &p.rules)?;
    let requested = EventBody::ApprovalRequested(p.requested.clone());
    w.append(tx, None, ActorKind::Policy, requested, &p.rules)?;
    if let Some(rs) = p.return_state {
        let mut t = task_change(
            task.state,
            TaskState::AwaitingApproval,
            TaskTrigger::ApprovalRequested,
            &p.requested.approval_id,
        );
        t.return_state = Some(rs);
        let body = EventBody::TaskStateChanged(t);
        w.append(tx, None, ActorKind::Policy, body, &BTreeSet::new())?;
    }
    Ok(task.project_id)
}

fn resolves(e: &EventEnvelope, id: &ApprovalId) -> bool {
    e.event_type.as_str() == "approval.resolved"
        && e.payload.get("approval_id").and_then(Value::as_str) == Some(id.as_str())
}

impl ApprovalService {
    fn plan(&self, req: OperationRequest) -> Result<Planned, GuardError> {
        let mut target: OperationTarget = serde_json::from_value(req.target)
            .map_err(|e| GuardError::Rejected(format!("target does not decode: {e}")))?;
        let red = self.redactor.redact_text(&target.description);
        let mut rules = red.applied;
        let (description, cut) = bound_within(&red.value, TEXT);
        if cut {
            rules.insert(RedactionRule::Truncated);
        }
        target.description = description.clone();
        // Rule 2: the fingerprint of the approval is the idempotency key.
        let key = target.idempotency_key(req.kind);
        let (op, approval) = (OperationId::generate(), ApprovalId::generate());
        Ok(Planned {
            task: req.task_id,
            return_state: req.return_state,
            recorded: OperationRecordedPayload {
                operation_id: op.clone(),
                kind: req.kind,
                repeatability: Repeatability::NonRepeatable,
                idempotency_key: key.clone(),
                target,
                approval_id: approval.clone(),
                reconcile_strategy: req.reconcile_strategy,
                supersedes_operation_id: req.supersedes_operation_id,
            },
            requested: ApprovalRequestedPayload {
                approval_id: approval,
                source: ApprovalSource::HostPolicy,
                operation_kind: match serde_json::to_value(req.kind) {
                    Ok(Value::String(name)) => name,
                    _ => return Err(GuardError::Rejected("operation kind has no name".into())),
                },
                classified_kind: None,
                operation_fingerprint: key,
                operation_id: Some(op),
                title: description,
                scope: ApprovalScope::Once,
                return_state: req.return_state,
                acp: None,
                expires_at: timestamp_after(self.clock.now(), self.acp_ttl),
                request_kind: None,
            },
            rules,
        })
    }

    /// Waits until the approval is no longer `pending` (user, policy, expiry or phase exit).
    async fn wait_resolution(&self, id: &ApprovalId) -> Result<ApprovalState, GuardError> {
        loop {
            let (store, approval) = (Arc::clone(&self.store), id.clone());
            // Subscribed before the read: a resolution committed after it is delivered.
            let (mut sub, state) = blocking(move || {
                let sub = store.subscribe();
                let state = run_tx(&store, |tx| read_record(tx, &approval));
                (sub, state.map(|r| r.map(|r| r.state)))
            })
            .await
            .map_err(rejected)?;
            match state.map_err(rejected)? {
                None => return Err(GuardError::Rejected("the approval is gone".into())),
                Some(ApprovalState::Pending) => {}
                Some(other) => return Ok(other),
            }
            let deadline = tokio::time::Instant::now() + RECHECK;
            while let Ok(Some(StreamItem::Events(evs))) =
                tokio::time::timeout_at(deadline, sub.next()).await
            {
                if evs.iter().any(|e| resolves(e, id)) {
                    break;
                }
            }
        }
    }

    /// Record intent → host-policy approval → `operation.started` → effect → result (module
    /// docs). The effect runs only after the `operation.started` commit; this call is the only
    /// writer of `operation.outcome_unknown{cause: killed}` for its operation.
    pub async fn execute_guarded<F, Fut>(
        &self,
        req: OperationRequest,
        effect: F,
    ) -> Result<Value, GuardError>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = EffectOutcome> + Send + 'static,
    {
        self.execute_guarded_if(req, None, effect).await
    }

    /// [`Self::execute_guarded`] with a [`RecordGate`], whose answer replaces
    /// `req.supersedes_operation_id`.
    pub(crate) async fn execute_guarded_if<F, Fut>(
        &self,
        req: OperationRequest,
        gate: Option<RecordGate>,
        effect: F,
    ) -> Result<Value, GuardError>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = EffectOutcome> + Send + 'static,
    {
        let mut p = self.plan(req)?;
        let (task, kind) = (p.task.clone(), p.recorded.kind);
        let op = p.recorded.operation_id.clone();
        let approval = p.requested.approval_id.clone();

        // 1. Intent + approval request (+ T12/T33/T40), then the policy's decision.
        let (project, policy_denied) = {
            let _serial = self.lock.lock().await;
            let (store, rules) = (Arc::clone(&self.store), Arc::clone(&self.rules));
            let task = task.clone();
            #[cfg(test)]
            let forced = self.guarded_decision.clone();
            let (project, decision) = blocking(move || {
                let class = operation_class(kind);
                let decision = tighten(
                    decide(class, PathVerdict::default(), &rules.load().file),
                    class,
                    tier_for_task(&store, &task),
                );
                #[cfg(test)]
                let decision = forced.unwrap_or(decision);
                run_tx(&store, |tx| {
                    if let Some(gate) = gate {
                        p.recorded.supersedes_operation_id = gate(tx)?;
                    }
                    record_in_tx(tx, &store, &p)
                })
                .map(|project| (project, decision))
            })
            .await
            .and_then(|r| r)
            .map_err(rejected)?;
            let decided = match decision {
                PolicyDecision::Approve { rule_id } => Some((Outcome::Approved, rule_id)),
                PolicyDecision::Deny { rule_id } => Some((Outcome::Denied, rule_id)),
                PolicyDecision::AskUser => None,
            };
            let mut policy_denied = false;
            if let Some((outcome, rule)) = decided {
                match self
                    .resolve_locked(&approval, outcome, ActorKind::Policy, Some(rule))
                    .await
                {
                    Ok(()) => policy_denied = outcome == Outcome::Denied,
                    // Still pending: whoever resolves it now is not the policy.
                    Err(e) => {
                        tracing::warn!(approval_id = %approval.as_str(), error = %e, "policy decision not recorded");
                    }
                }
            }
            (project, policy_denied)
        };

        // 2. Only an approved grant goes on.
        match self.wait_resolution(&approval).await? {
            ApprovalState::Approved => {}
            ApprovalState::Denied if policy_denied => return Err(GuardError::DeniedByPolicy),
            ApprovalState::Denied => return Err(GuardError::Denied),
            ApprovalState::Expired => return Err(GuardError::Expired),
            ApprovalState::Cancelled | ApprovalState::Invalidated => {
                return Err(GuardError::Cancelled)
            }
            ApprovalState::Pending | ApprovalState::Answered => {
                return Err(GuardError::Rejected("unexpected approval state".into()))
            }
        }

        // 3. operation.started; the projector checks Rules 3, 9 and 10.
        let (done, done_rx) = watch::channel(false);
        let fin = Finisher {
            store: Arc::clone(&self.store),
            redactor: Arc::clone(&self.redactor),
            registry: self.in_flight.clone(),
            settled: Arc::new(AtomicBool::new(false)),
            done: Arc::new(done),
            project,
            task: task.clone(),
            op: op.clone(),
            approval: approval.clone(),
            kind,
        };
        let serial = self.lock.lock().await;
        let mut start_guard = StartGuard(Some(fin.clone()));
        let started = {
            let fin = fin.clone();
            blocking(move || {
                run_tx(&fin.store, |tx| {
                    fin.writer().append(
                        tx,
                        None,
                        ActorKind::Orchestrator,
                        EventBody::OperationStarted(OperationStartedPayload {
                            operation_id: fin.op.clone(),
                            approval_id: fin.approval.clone(),
                        }),
                        &BTreeSet::new(),
                    )
                })
            })
            .await
            .and_then(|r| r)
        };
        if let Err(e) = started {
            start_guard.0 = None;
            let closer = fin.clone();
            let closed = blocking(move || run_tx(&closer.store, |tx| closer.close_unstarted(tx)))
                .await
                .and_then(|r| r);
            return Err(match closed {
                // Rule 9 / 10 refusal: the grant is closed here.
                Ok(true) => rejected(e),
                // A phase exit already invalidated the grant and abandoned the operation.
                Ok(false) => GuardError::Cancelled,
                Err(e2) => GuardError::Rejected(format!("{e}; closing the grant failed: {e2}")),
            });
        }

        // 4. Only now the effect runs.
        let handle = tokio::spawn(async move { effect().await });
        self.in_flight.map().insert(
            op.clone(),
            InFlight {
                task,
                kind,
                abort: handle.abort_handle(),
                done: done_rx,
            },
        );
        let mut running = Running {
            handle: Some(handle),
            fin: fin.clone(),
        };
        start_guard.0 = None;
        drop(serial);

        let outcome = match running.handle.as_mut() {
            Some(h) => outcome_of(h.await),
            None => EffectOutcome::Unknown {
                error: "internal: no effect".into(),
            },
        };
        running.handle = None;
        let (terminal, result) = settle(outcome);
        let written = tokio::task::spawn_blocking(move || fin.finish(terminal)).await;
        let lost = match written {
            Ok(Ok(())) => return result,
            Ok(Err(e)) => e.to_string(),
            Err(e) => format!("internal: {e}"),
        };
        tracing::warn!(operation_id = %op.as_str(), error = %lost, "operation result not recorded");
        result.and(Err(GuardError::NotRecorded(lost)))
    }

    /// Phase-exit step 1 (§5A rows H0, O1). For every operation of the task that
    /// `execute_guarded` has started and not finished: a `pr_merge` among them →
    /// `Err(Uninterruptible)` and nothing is aborted or written; otherwise each effect is
    /// aborted and this waits (at most 15 s, else `Err(Rejected)`) until the owning
    /// `execute_guarded` committed its single `outcome_unknown{cause: killed}`. Writes no event
    /// itself. Returns the operation ids.
    pub async fn abort_started_operations_for_task(
        &self,
        task_id: &TaskId,
    ) -> Result<Vec<OperationId>, GuardError> {
        let targets: Vec<(OperationId, AbortHandle, watch::Receiver<bool>)> = {
            // No `operation.started` commit is between its write and its registration.
            let _serial = self.lock.lock().await;
            let map = self.in_flight.map();
            let mine: Vec<_> = map.iter().filter(|(_, f)| &f.task == task_id).collect();
            if mine.iter().any(|(_, f)| f.kind == OperationKind::PrMerge) {
                return Err(GuardError::Uninterruptible);
            }
            mine.into_iter()
                .map(|(id, f)| (id.clone(), f.abort.clone(), f.done.clone()))
                .collect()
        };
        for (_, abort, _) in &targets {
            abort.abort();
        }
        let ids = targets.iter().map(|(id, _, _)| id.clone()).collect();
        let waited = tokio::time::timeout(ABORT_WAIT, async move {
            for (_, _, mut done) in targets {
                // A dropped sender also means no write is coming any more.
                let _ = done.wait_for(|d| *d).await;
            }
        })
        .await;
        match waited {
            Ok(()) => Ok(ids),
            Err(_) => Err(GuardError::Rejected(
                "aborted operations did not record their outcome within 15 s".into(),
            )),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agentdock_core::payload::project::{
        DeclarationState, DeclarationStatus, PolicyTier, ProjectPolicyTierChangedPayload,
        ProjectRegisteredPayload, TierBasis,
    };
    use agentdock_core::AuthorityId;

    use crate::approvals::{SystemClock, UserDecision, DEFAULT_ACP_TTL};

    /// Task in `pr` with a clean checkpoint (as `IN_PR` of `tests/guarded_operations.rs`).
    const IN_PR: usize = 37;

    fn basis(tier: PolicyTier) -> TierBasis {
        TierBasis {
            suggested_tier: tier,
            detector_tier: tier,
            rules_version: "test".into(),
            evidence: vec![],
            evidence_truncated: false,
            listing_truncated: false,
            declaration: DeclarationState {
                status: DeclarationStatus::Absent,
                tier: None,
                sha256: None,
            },
        }
    }

    fn project_event(store: &Store, project: &ProjectId, body: &EventBody) {
        store
            .transact(|tx| crate::projects::append(store, tx, project, body, vec![]))
            .unwrap();
    }

    /// P2-10 §11: the user raises the tier after the policy decided and before its approval of a
    /// guarded operation is recorded. The decision itself is forced (`guarded_decision`); the
    /// first round shows that such an approval is recorded and runs the effect at tier 2.
    #[tokio::test(flavor = "multi_thread")]
    async fn tier_raised_between_decide_and_record_asks_user() {
        for raised in [false, true] {
            let dir = tempfile::Builder::new()
                .prefix("agent dock 測試-guarded-tier-")
                .tempdir()
                .unwrap();
            let store = Arc::new(
                Store::open(agentdock_store::OpenOptions {
                    path: dir.path().join("事件 store.db"),
                    authority: AuthorityId::local(),
                })
                .unwrap(),
            );
            let fixture = include_str!("../../../docs/contracts/fixtures/01-happy-path-pr.jsonl");
            let mut last = None;
            for line in fixture.lines().take(IN_PR) {
                let env: EventEnvelope = serde_json::from_str(line).unwrap();
                last = Some(env.clone());
                store.replay_fixture_event(env).unwrap();
            }
            let last = last.unwrap();
            let (task, project) = (last.task_id.unwrap(), last.project_id.unwrap());
            let body = EventBody::ProjectRegistered(ProjectRegisteredPayload {
                name: "tier test".into(),
                local_path: "C:\\agentdock tier test".into(),
                remote_origin: None,
                environment_id: "local".into(),
                default_branch: None,
                policy_tier: Some(PolicyTier::Tier2),
                tier_basis: Some(basis(PolicyTier::Tier2)),
            });
            project_event(&store, &project, &body);

            let mut svc = ApprovalService::new(
                Arc::clone(&store),
                dir.path().join("policy.json"),
                Arc::new(SystemClock),
                DEFAULT_ACP_TTL,
            );
            svc.guarded_decision = Some(PolicyDecision::Approve {
                rule_id: "forced".into(),
            });
            if raised {
                let (store, project) = (Arc::clone(&store), project.clone());
                svc.set_before_policy_approval_for_tests(Arc::new(move || {
                    let body =
                        EventBody::ProjectPolicyTierChanged(ProjectPolicyTierChangedPayload {
                            from: PolicyTier::Tier2,
                            to: PolicyTier::Tier3,
                            basis: basis(PolicyTier::Tier3),
                        });
                    project_event(&store, &project, &body);
                }));
            }
            let svc = Arc::new(svc);
            let ran = Arc::new(AtomicBool::new(false));
            let req = OperationRequest {
                task_id: task.clone(),
                kind: OperationKind::PrCreate,
                target: serde_json::json!({
                    "description": "open PR", "ref": "agentdock/0001", "base": "main"
                }),
                reconcile_strategy: ReconcileStrategy::PrLookupByHead,
                return_state: Some(ApprovalReturnState::Pr),
                supersedes_operation_id: None,
            };
            let run = {
                let (svc, ran) = (Arc::clone(&svc), Arc::clone(&ran));
                tokio::spawn(async move {
                    let effect = move || {
                        ran.store(true, Ordering::SeqCst);
                        std::future::ready(EffectOutcome::Succeeded {
                            result: serde_json::json!({"pr_number": 7}),
                        })
                    };
                    svc.execute_guarded(req, effect).await
                })
            };
            if raised {
                let card = loop {
                    if let Some(p) = svc.pending(&task).await.unwrap().pop() {
                        break p;
                    }
                    assert!(!run.is_finished(), "nobody was asked");
                    tokio::time::sleep(Duration::from_millis(10)).await;
                };
                // Waits for the service lock, so after the policy's attempt.
                svc.resolve_by_user(
                    &task,
                    &card.approval_id,
                    UserDecision::Deny,
                    &card.operation_fingerprint,
                )
                .await
                .expect("the approval still waits for the user");
            }
            let result = tokio::time::timeout(Duration::from_secs(20), run)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(ran.load(Ordering::SeqCst), !raised, "{result:?}");
            let resolved: Vec<_> = store
                .events_after(&AuthorityId::local(), last.seq, 1_000)
                .unwrap()
                .into_iter()
                .filter(|e| e.event_type.as_str() == "approval.resolved")
                .collect();
            assert_eq!(resolved.len(), 1);
            if raised {
                assert!(matches!(result, Err(GuardError::Denied)), "{result:?}");
                assert_eq!(resolved[0].actor.kind, ActorKind::User);
            } else {
                assert!(result.is_ok(), "{result:?}");
                assert_eq!(resolved[0].actor.kind, ActorKind::Policy);
                assert_eq!(resolved[0].payload["policy_rule_id"], "forced");
            }
        }
    }
}
