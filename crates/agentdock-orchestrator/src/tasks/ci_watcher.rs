//! Reading the CI of a task in `ci` (P8-4): one watch per stay in `ci`.
//!
//! - [`TaskService::sync_ci_watches`], called by every `tick`, is what starts a watch, so entering
//!   `ci` (T34), resuming into it (T08) and a restart need nothing of their own. It ends a watch
//!   only once the store says that its stay is over: while the stay goes on, a second watch would
//!   record the same checks again (`store_sink.rs`, "One poll at a time").
//! - GitHub is read without the task lock. A poll that ends after the task left `ci` is refused by
//!   [`StoreSink`], so leaving `ci` waits for no watch.
//! - A poll writes `check.*` and nothing else. A transition would skip `phase_exit`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use agentdock_core::redact::REDACTION_POLICY_VERSION;
use agentdock_core::{Redaction, TaskId, TaskState, Timestamp};
use agentdock_store::TaskRow;
use tokio::sync::{watch, Notify};

use super::ci_phase::{
    next_poll_delay, redacted_snapshot, wants_repair, CiFlowState, CiStatus, CI_POLL,
};
use super::event_append::{
    batch_for_ci_integration, execute_batch, AppendExecution, EventAppendContext,
};
use super::phase_plan::{PhaseOutcome, StayReason};
use super::pr_ci_flow::CiIntegrationOutcome;
use super::store_sink::{ci_round, known_ci_checks, stay, Stay, StoreSink};
use super::{blocking, lock, TaskError, TaskService};
use crate::publish_pr::{publish_basis, CiRead};
use crate::OrchestratorError;

/// The watch of one stay in `ci`.
pub(crate) struct CiWatch {
    /// The `entered_ci_seq` of the stay.
    round: i64,
    /// Held for a whole poll, from the read of GitHub until its events are accounted for.
    flow: tokio::sync::Mutex<CiFlowState>,
    /// What the last poll found; `None`: not read yet.
    live: Mutex<Option<CiStatus>>,
    /// `live` was changed by somebody else than the loop, which then waits anew.
    wake: Notify,
    stop: watch::Sender<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CiWatchState {
    /// The task has no watch.
    None,
    /// CI was not read yet in this stay in `ci`.
    Starting,
    Polling,
    /// The head of the pull request changed outside AgentDock: read again only when asked to.
    Stopped,
}

/// What one poll found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CiPoll {
    pub(crate) round: i64,
    pub(crate) status: CiStatus,
    /// The failed checks are recorded and nothing is still running: the task can go back to the
    /// agent.
    pub(crate) send_back: bool,
}

fn not_in_ci() -> TaskError {
    TaskError::Transition("the task is not in ci".into())
}

fn left_ci() -> TaskError {
    TaskError::Transition("the task left ci meanwhile".into())
}

impl TaskService {
    /// One watch per task in `ci`; none for a stay that is over. Errors are logged: they must not
    /// stop the scheduler, and the next tick tries again.
    pub(crate) async fn sync_ci_watches(&self, rows: &[TaskRow]) {
        for row in rows.iter().filter(|r| r.state == TaskState::Ci) {
            match self.ci_watch_of(&row.id).await {
                // `Transition`: it left `ci` after `rows` was read.
                Ok(_) | Err(TaskError::Transition(_)) => {}
                Err(e) => {
                    tracing::warn!(task_id = %row.id.as_str(), error = %e, "CI is not watched");
                }
            }
        }
        let watched: Vec<(TaskId, i64)> = lock(&self.inner.ci_watches)
            .iter()
            .map(|(task, w)| (task.clone(), w.round))
            .collect();
        if watched.is_empty() {
            return;
        }
        let store = Arc::clone(&self.inner.deps.store);
        let over = blocking(move || {
            Ok(store.transact(|tx| {
                let mut over = Vec::new();
                for (task, round) in watched {
                    if matches!(stay(tx, &task, round)?, Stay::Over) {
                        over.push((task, round));
                    }
                }
                Ok(over)
            })?)
        })
        .await;
        match over {
            Ok(over) => {
                let mut watches = lock(&self.inner.ci_watches);
                for (task, round) in over {
                    if watches.get(&task).is_some_and(|w| w.round == round) {
                        if let Some(ended) = watches.remove(&task) {
                            ended.stop.send_replace(true);
                        }
                    }
                }
            }
            Err(e) => tracing::warn!(error = %e, "ended CI watches were not removed"),
        }
    }

    /// The watch of the task's current stay in `ci`, started when there is none. `Transition` when
    /// the task is not in `ci` (`awaiting_approval` included).
    async fn ci_watch_of(&self, task: &TaskId) -> Result<Arc<CiWatch>, TaskError> {
        let have = lock(&self.inner.ci_watches).get(task).cloned();
        let have_round = have.as_ref().map(|w| w.round);
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        let fresh = blocking(move || {
            Ok(store.transact(|tx| {
                let Some(round) = ci_round(tx, &id)? else {
                    return Ok(None);
                };
                if have_round == Some(round) {
                    return Ok(Some(None));
                }
                // Without a push of this round `read_ci` fails, whatever the head says here.
                let head = publish_basis(tx, &id)?.push.map(|(_, sha)| sha);
                let known = known_ci_checks(tx, &id, round)?;
                let flow = CiFlowState::with_known(head.unwrap_or_default(), known);
                Ok(Some(Some((round, flow))))
            })?)
        })
        .await?;
        let (round, flow) = match (fresh, have) {
            (None, _) => return Err(not_in_ci()),
            (Some(Some(fresh)), _) => fresh,
            (Some(None), Some(have)) => return Ok(have),
            (Some(None), None) => return Err(not_in_ci()),
        };
        let watch = {
            let mut watches = lock(&self.inner.ci_watches);
            // Another caller was faster, or this one read the store before the task came back.
            if let Some(current) = watches.get(task).filter(|w| w.round >= round) {
                return Ok(Arc::clone(current));
            }
            let watch = Arc::new(CiWatch {
                round,
                flow: tokio::sync::Mutex::new(flow),
                live: Mutex::new(None),
                wake: Notify::new(),
                stop: watch::Sender::new(false),
            });
            if let Some(older) = watches.insert(task.clone(), Arc::clone(&watch)) {
                older.stop.send_replace(true);
            }
            watch
        };
        tokio::spawn(self.clone().run_ci_watch(task.clone(), Arc::clone(&watch)));
        Ok(watch)
    }

    async fn run_ci_watch(self, task: TaskId, watch: Arc<CiWatch>) {
        let mut stop = watch.stop.subscribe();
        loop {
            if *stop.borrow_and_update() {
                return;
            }
            let mut flow = watch.flow.lock().await;
            if !flow.is_stopped() {
                if let Err(e) = self.poll_watch(&task, &watch, &mut flow).await {
                    tracing::warn!(task_id = %task.as_str(), error = %e, "CI poll failed");
                }
            }
            drop(flow);
            loop {
                let next = self.next_ci_poll(&watch);
                let due = async {
                    match next {
                        Some(delay) => tokio::time::sleep(delay).await,
                        None => std::future::pending().await,
                    }
                };
                tokio::select! {
                    _ = stop.changed() => return,
                    () = watch.wake.notified() => {}
                    () = due => break,
                }
            }
        }
    }

    /// How long the loop waits after what was found last; `None`: until it is asked.
    fn next_ci_poll(&self, watch: &CiWatch) -> Option<Duration> {
        let failures = match &*lock(&watch.live) {
            Some(CiStatus::HeadChanged { .. }) => return None,
            Some(CiStatus::Unavailable {
                consecutive_failures,
            }) => *consecutive_failures,
            _ => 0,
        };
        let delay = next_poll_delay(failures);
        Some(match self.inner.hooks.ci_poll {
            Some(base) => base.mul_f64(delay.as_secs_f64() / CI_POLL.as_secs_f64()),
            None => delay,
        })
    }

    /// Reads GitHub once, now, and records what is new. A watch that a changed head stopped reads
    /// again and goes on when the head is the pushed commit. The next poll of the loop comes a
    /// whole interval later. `Transition` when the task is not in `ci`, or left it before the
    /// events were written.
    pub(crate) async fn poll_ci(&self, task: &TaskId) -> Result<CiPoll, TaskError> {
        let watch = self.ci_watch_of(task).await?;
        let mut flow = watch.flow.lock().await;
        flow.resume();
        let polled = self.poll_watch(task, &watch, &mut flow).await;
        drop(flow);
        watch.wake.notify_one();
        polled
    }

    async fn poll_watch(
        &self,
        task: &TaskId,
        watch: &CiWatch,
        flow: &mut CiFlowState,
    ) -> Result<CiPoll, TaskError> {
        let row = self.row(task).await?;
        let read = match (self.inner.deps.projects)(&row.project_id) {
            Ok(project) => project.publish.read_ci(task).await.map_err(TaskError::from),
            Err(e) => Err(e.into()),
        };
        let mut rules = Vec::new();
        let mut send_back = false;
        let observation = match read {
            Ok(CiRead::Snapshot(snapshot)) => {
                let redactor = self.task_redactor(task).await?;
                let (snapshot, fired) = redacted_snapshot(&snapshot, &redactor);
                rules.extend(fired);
                send_back = wants_repair(&snapshot);
                flow.observe_snapshot(&snapshot)
            }
            Ok(CiRead::HeadChanged { found }) => flow.observe_head_changed(found),
            Err(e) => {
                tracing::warn!(task_id = %task.as_str(), error = %e, "CI could not be read");
                flow.observe_unavailable()
            }
        };
        let status = observation.status.clone();
        let now = Timestamp::now();
        let store = Arc::clone(&self.inner.deps.store);
        let ctx = EventAppendContext {
            authority: store.authority().clone(),
            project_id: row.project_id,
            task_id: task.clone(),
            redaction: Redaction {
                policy_version: REDACTION_POLICY_VERSION,
                applied_rules: rules,
            },
            now,
        };
        // Always `CiPending`: `AlreadyRepairedForHead` would drop the check events, and a
        // `Transition` would be written without `phase_exit`.
        let outcome = CiIntegrationOutcome {
            observation,
            phase: PhaseOutcome::Stay {
                reason: StayReason::CiPending,
            },
        };
        let batch = batch_for_ci_integration(&ctx, &outcome, flow.known())
            .map_err(|e| TaskError::Session(OrchestratorError::Internal(e.to_string())))?;
        let mut sink = StoreSink::new(store, task.clone(), watch.round);
        let (done, left) = blocking(move || {
            let done = execute_batch(batch, &mut sink);
            Ok((done, sink.left_round()))
        })
        .await?;
        match done {
            AppendExecution::Appended {
                started_checks,
                finished_checks,
                ..
            } => {
                for (key, id) in started_checks {
                    flow.record_started(key, id);
                }
                for key in finished_checks {
                    flow.record_finished(&key);
                }
            }
            AppendExecution::NoEvent(_) => {}
            AppendExecution::Refused { .. } if left => {
                watch.stop.send_replace(true);
                return Err(left_ci());
            }
            // Nothing was written and `flow` still lacks it: the next poll writes it.
            AppendExecution::Refused { reason, .. } => {
                tracing::warn!(task_id = %task.as_str(), %reason, "CI checks not recorded yet");
                send_back = false;
            }
        }
        *lock(&watch.live) = Some(status.clone());
        let poll = CiPoll {
            round: watch.round,
            status,
            send_back,
        };
        tracing::debug!(
            task_id = %task.as_str(), round = poll.round, status = ?poll.status,
            send_back = poll.send_back, "CI read"
        );
        Ok(poll)
    }

    /// "Check again": in `pr` the publish gate ([`TaskService::publish_gate`], whose blockers
    /// [`TaskService::publish_blockers`] returns), in `ci` one read of CI now, also when a changed
    /// head had stopped the watch. That GitHub cannot be read is no error: [`TaskService::ci_watch`]
    /// tells. `Transition` in every other state.
    pub async fn pr_check(&self, task: &TaskId) -> Result<(), TaskError> {
        match self.row(task).await?.state {
            TaskState::Pr => self.publish_gate(task).await.map(drop),
            TaskState::Ci => self.poll_ci(task).await.map(drop),
            state => Err(TaskError::Transition(format!(
                "task is {}, checking again needs pr or ci",
                state.as_str()
            ))),
        }
    }

    /// The task's CI watch and what its last read found. Only `Polling` and `Stopped` come with a
    /// status; without one nothing is known about CI, which is not "no checks".
    pub fn ci_watch(&self, task: &TaskId) -> (CiWatchState, Option<CiStatus>) {
        let watch = lock(&self.inner.ci_watches).get(task).cloned();
        let Some(watch) = watch else {
            return (CiWatchState::None, None);
        };
        let live = lock(&watch.live).clone();
        let state = match &live {
            None => CiWatchState::Starting,
            Some(CiStatus::HeadChanged { .. }) => CiWatchState::Stopped,
            Some(_) => CiWatchState::Polling,
        };
        (state, live)
    }
}
