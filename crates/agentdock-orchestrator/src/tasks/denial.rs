//! The denial limit of a coding session (P4-5b): after each refusal of a permission request the
//! session's refusals are counted from the projection; at the limit the task is paused as
//! `interrupted{denial_limit_reached}`. A reviewer session has no limit.

use std::sync::{Arc, Weak};

use agentdock_core::payload::session::SessionDenialLimitReachedPayload;
use agentdock_core::{
    ActorKind, ApprovalReturnState, EventBody, InterruptionReason, SessionId, SessionState, TaskId,
    TaskState,
};
use agentdock_policy::denial::{count, tripped, DEFAULT_DENIAL_LIMITS};
use agentdock_store::{TaskRow, Tx};

use super::{blocking, run_tx, Inner, PhaseExit, TaskError, TaskGuard, TaskService};
use crate::approvals::{session_resolutions, RefusalObserver, Writer};

/// The agent's next request (T12) and the user's answer (T17) move the task without its lock, so
/// one pause can find another state than the one it was planned for.
const PAUSE_ATTEMPTS: usize = 3;

/// Weak: the service owns the approval service, which owns this observer.
struct Watch(Weak<Inner>);

impl RefusalObserver for Watch {
    fn on_refusal(&self, task: &TaskId, session: &SessionId) {
        let Some(inner) = self.0.upgrade() else {
            return;
        };
        let svc = TaskService { inner };
        let (task, session) = (task.clone(), session.clone());
        tokio::spawn(async move {
            if let Err(e) = svc.on_refusal(&task, &session).await {
                tracing::error!(
                    task_id = %task.as_str(),
                    session_id = %session.as_str(),
                    error = %e,
                    "the denial limit could not be checked"
                );
            }
            if let Some(hook) = &svc.inner.hooks.refusal_ended {
                hook().await;
            }
        });
    }
}

/// The states a coding session's permission requests are asked in.
fn pausable(row: &TaskRow) -> bool {
    match row.state {
        TaskState::Running => true,
        TaskState::AwaitingApproval => {
            matches!(row.awaiting, Some((_, ApprovalReturnState::Running)))
        }
        _ => false,
    }
}

fn already_recorded(tx: &Tx<'_>, session: &SessionId) -> Result<bool, TaskError> {
    tx.sql()
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM events WHERE session_id = ?1 \
             AND type = 'session.denial_limit_reached')",
            [session.as_str()],
            |r| r.get(0),
        )
        .map_err(|e| TaskError::Store(e.into()))
}

impl TaskService {
    /// Starts watching the refusals of this service's approval service. Called once, after
    /// [`TaskService::with_test_hooks`], which changes nothing any more afterwards.
    pub fn watch_refusals(&self) {
        let watch = Watch(Arc::downgrade(&self.inner));
        self.inner
            .deps
            .approvals
            .set_refusal_observer(Arc::new(watch));
    }

    async fn on_refusal(&self, task: &TaskId, session: &SessionId) -> Result<(), TaskError> {
        if let Some(hook) = &self.inner.hooks.refusal_before_lock {
            hook().await;
        }
        let guard = self.lock_task(task).await;
        let current = self.current_coding_session(task).await?;
        if current.is_none_or(|(id, _)| id != *session) {
            return Ok(());
        }
        let store = Arc::clone(&self.inner.deps.store);
        let (id, sid) = (task.clone(), session.clone());
        let limit_reached = blocking(move || {
            run_tx(&store, |tx| {
                let row = tx.task(&id)?.ok_or(TaskError::NotFound)?;
                let state = tx.session_info(&sid)?.map(|i| i.state);
                let open = matches!(
                    state,
                    Some(
                        SessionState::Idle
                            | SessionState::Active
                            | SessionState::AwaitingPermission
                    )
                );
                if !pausable(&row) || !open {
                    return Ok(false);
                }
                // Recorded, and still running: an earlier pause failed. Only pause again.
                if already_recorded(tx, &sid)? {
                    return Ok(true);
                }
                let c = count(session_resolutions(tx, &sid)?);
                let Some(trip) = tripped(c, &DEFAULT_DENIAL_LIMITS) else {
                    return Ok(false);
                };
                let writer = Writer {
                    store: &store,
                    project: &row.project_id,
                    task: &id,
                    adapter: None,
                };
                let body = EventBody::SessionDenialLimitReached(SessionDenialLimitReachedPayload {
                    trip,
                    consecutive: c.consecutive,
                    total: c.total,
                    limits: DEFAULT_DENIAL_LIMITS,
                });
                writer.append(
                    tx,
                    Some(&sid),
                    ActorKind::Orchestrator,
                    body,
                    &Default::default(),
                )?;
                Ok(true)
            })
        })
        .await?;
        if limit_reached {
            self.pause_denied(guard, task, session).await?;
        }
        Ok(())
    }

    async fn pause_denied(
        &self,
        guard: TaskGuard,
        task: &TaskId,
        session: &SessionId,
    ) -> Result<(), TaskError> {
        let mut error = None;
        for _ in 0..PAUSE_ATTEMPTS {
            match self.try_pause_denied(&guard, task).await {
                Ok(true) => return Ok(()),
                Ok(false) => error = None,
                Err(e) => error = Some(e.to_string()),
            }
        }
        tracing::error!(
            task_id = %task.as_str(),
            session_id = %session.as_str(),
            error,
            "the denial limit was reached but the task could not be paused"
        );
        // `cancel` waits for the approval service and the agent: not under the task lock.
        drop(guard);
        let (store, id) = (Arc::clone(&self.inner.deps.store), session.clone());
        let info = blocking(move || Ok(store.session_info(&id)?)).await?;
        // With an approval pending the agent already waits, and `cancel` would record that
        // approval as cancelled by the user.
        if info.is_some_and(|i| i.pending_approval.is_none()) {
            if let Some(rt) = self.session_runtime(session) {
                rt.cancel().await?;
            }
        }
        Ok(())
    }

    /// Whether the task has left the states [`pausable`] names.
    async fn try_pause_denied(&self, guard: &TaskGuard, task: &TaskId) -> Result<bool, TaskError> {
        let row = self.row(task).await?;
        if !pausable(&row) {
            return Ok(true);
        }
        if let Some(hook) = &self.inner.hooks.refusal_before_pause {
            hook().await;
        }
        let pause = PhaseExit::SafetyPause {
            reason: InterruptionReason::DenialLimitReached,
            expected: row.state,
            launch: None,
            refusal: None,
        };
        // `Ok` also when the task was no longer in `expected` and nothing was written.
        self.phase_exit_locked(guard, task, pause).await?;
        Ok(!pausable(&self.row(task).await?))
    }
}
