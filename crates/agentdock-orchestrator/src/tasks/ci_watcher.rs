//! Reading the CI of a task in `ci` (P8-4): one watch per stay in `ci`.
//!
//! - [`TaskService::sync_ci_watches`], called by every `tick`, is what starts a watch, so entering
//!   `ci` (T34), resuming into it (T08) and a restart need nothing of their own. It ends a watch
//!   only once the store says that its stay is over: while the stay goes on, a second watch would
//!   record the same checks again (`store_sink.rs`, "One poll at a time"). A watch whose loop is
//!   gone without that (it panicked) gets a new loop, not a second watch.
//! - GitHub is read without the task lock. A poll that ends after the task left `ci` is refused by
//!   [`StoreSink`], so leaving `ci` waits for no watch.
//! - A poll writes `check.*` and nothing else. What follows from it (T38, T42) is decided anew
//!   from the store, once the poll is over (`ci_exits.rs`).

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
    /// Held for a whole poll, from the read of GitHub until its events are written.
    flow: tokio::sync::Mutex<CiFlowState>,
    /// What the last poll found; `None`: not read yet.
    live: Mutex<Option<CiStatus>>,
    /// `live` was changed by somebody else than the loop, which then waits anew.
    wake: Notify,
    /// The loop holds the only receiver: without one the loop is gone.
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
    /// The failed checks are recorded and nothing is still running: reason enough to ask
    /// [`TaskService::after_ci_failure`]. The task may have left `ci` already.
    pub(crate) send_back: bool,
}

fn not_in_ci() -> TaskError {
    TaskError::Transition("the task is not in ci".into())
}

pub(super) fn left_ci() -> TaskError {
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
                Ok(Some(Some((round, head.unwrap_or_default()))))
            })?)
        })
        .await?;
        let (round, head) = match (fresh, have) {
            (None, _) => return Err(not_in_ci()),
            (Some(Some(fresh)), _) => fresh,
            (Some(None), Some(have)) => {
                self.restart_ended_loop(task, &have);
                return Ok(have);
            }
            (Some(None), None) => return Err(not_in_ci()),
        };
        let (watch, stopped) = {
            let mut watches = lock(&self.inner.ci_watches);
            // Another caller was faster, or this one read the store before the task came back.
            if let Some(current) = watches.get(task).filter(|w| w.round >= round) {
                return Ok(Arc::clone(current));
            }
            let (stop, stopped) = watch::channel(false);
            let watch = Arc::new(CiWatch {
                round,
                flow: tokio::sync::Mutex::new(CiFlowState::new(head)),
                live: Mutex::new(None),
                wake: Notify::new(),
                stop,
            });
            if let Some(older) = watches.insert(task.clone(), Arc::clone(&watch)) {
                older.stop.send_replace(true);
            }
            (watch, stopped)
        };
        let run = self.clone();
        tokio::spawn(run.run_ci_watch(task.clone(), Arc::clone(&watch), stopped, true));
        Ok(watch)
    }

    /// A new loop for a watch whose loop ended although the stay goes on. It waits before it
    /// polls: a loop that panics in every poll must not run as often as `tick` does.
    fn restart_ended_loop(&self, task: &TaskId, watch: &Arc<CiWatch>) {
        let stopped = {
            // Whoever else sees that the loop is gone waits here, and then finds the new one.
            let _watches = lock(&self.inner.ci_watches);
            if watch.stop.receiver_count() > 0 {
                return;
            }
            watch.stop.subscribe()
        };
        tracing::error!(task_id = %task.as_str(), "the CI watch ended by itself and starts again");
        let run = self.clone();
        tokio::spawn(run.run_ci_watch(task.clone(), Arc::clone(watch), stopped, false));
    }

    async fn run_ci_watch(
        self,
        task: TaskId,
        watch: Arc<CiWatch>,
        mut stop: watch::Receiver<bool>,
        mut poll_now: bool,
    ) {
        loop {
            if *stop.borrow_and_update() {
                return;
            }
            if std::mem::replace(&mut poll_now, true) {
                let mut flow = watch.flow.lock().await;
                let polled = match flow.is_stopped() {
                    true => None,
                    false => Some(self.poll_watch(&task, &watch, &mut flow).await),
                };
                drop(flow);
                match polled {
                    Some(Ok(poll)) => self.send_back_after(&task, &poll).await,
                    Some(Err(e)) => {
                        tracing::warn!(task_id = %task.as_str(), error = %e, "CI poll failed");
                    }
                    None => {}
                }
            }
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

    /// Acts on what a poll found. Only after its flow lock was released: the task lock is never
    /// waited for with it. An error is logged; the next poll finds the same and tries again.
    async fn send_back_after(&self, task: &TaskId, poll: &CiPoll) {
        if !poll.send_back {
            return;
        }
        if let Err(e) = self.after_ci_failure(task, poll.round).await {
            tracing::warn!(task_id = %task.as_str(), error = %e, "the task did not leave ci after a CI failure");
        }
    }

    /// Reads GitHub once, now, records what is new and sends the task back when CI failed. A watch
    /// that a changed head stopped reads again and goes on when the head is the pushed commit. The
    /// next poll of the loop comes a whole interval later. `Transition` when the task is not in
    /// `ci`, or left it before the events were written.
    pub(crate) async fn poll_ci(&self, task: &TaskId) -> Result<CiPoll, TaskError> {
        let watch = self.ci_watch_of(task).await?;
        let mut flow = watch.flow.lock().await;
        flow.resume();
        let polled = self.poll_watch(task, &watch, &mut flow).await;
        drop(flow);
        watch.wake.notify_one();
        let poll = polled?;
        self.send_back_after(task, &poll).await;
        Ok(poll)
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
                // From the store every time: a poll that panicked after its append must not make
                // the next one record the same checks again.
                let (store, id, round) = (
                    Arc::clone(&self.inner.deps.store),
                    task.clone(),
                    watch.round,
                );
                let known =
                    blocking(move || Ok(store.transact(|tx| known_ci_checks(tx, &id, round))?));
                flow.set_known(known.await?);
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
            AppendExecution::Appended { .. } | AppendExecution::NoEvent(_) => {}
            AppendExecution::Refused { .. } if left => {
                watch.stop.send_replace(true);
                return Err(left_ci());
            }
            // Nothing was written: the next poll writes it.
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
        self.ci_watch_where(task, |_| true)
    }

    /// [`TaskService::ci_watch`] of the stay in `ci` that began at `round`: the watch of an earlier
    /// stay, kept until the next `tick`, says nothing about it.
    pub(super) fn ci_watch_in(
        &self,
        task: &TaskId,
        round: i64,
    ) -> (CiWatchState, Option<CiStatus>) {
        self.ci_watch_where(task, |w| w.round == round)
    }

    fn ci_watch_where(
        &self,
        task: &TaskId,
        wanted: impl Fn(&CiWatch) -> bool,
    ) -> (CiWatchState, Option<CiStatus>) {
        let watch = lock(&self.inner.ci_watches).get(task).cloned();
        let Some(watch) = watch.filter(|w| wanted(w)) else {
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Instant;

    use agentdock_core::payload::check::CheckFinishState;
    use agentdock_core::payload::{CheckFinishedPayload, CheckStartedPayload};
    use agentdock_core::redact::Redactor;
    use agentdock_core::{
        ActorKind, AdapterId, AuthorityId, CheckId, CheckOrigin, EventBody, EventEnvelope,
        ProjectId,
    };
    use agentdock_store::{ArtifactStore, OpenOptions, Store};

    use super::*;
    use crate::approvals::{ApprovalService, SystemClock, DEFAULT_ACP_TTL};
    use crate::tasks::{
        append_task_event, ProjectServices, ProjectUnavailable, TaskDeps, TaskSettings,
        TaskTestHooks,
    };
    use crate::trust_gate::TrustGate;

    async fn wait_for(what: &str, holds: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(120);
        while !holds() {
            assert!(Instant::now() < deadline, "never saw {what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// A service over a new store with one task, which is in `ci`, and the store's directory.
    fn task_in_ci(
        projects: impl Fn(&ProjectId) -> Result<Arc<ProjectServices>, ProjectUnavailable>
            + Send
            + Sync
            + 'static,
    ) -> (TaskService, Arc<Store>, TaskId, std::path::PathBuf) {
        const HAPPY: &str =
            include_str!("../../../../docs/contracts/fixtures/01-happy-path-pr.jsonl");
        let dir = std::env::temp_dir().join(format!(
            "agentdock-orch-unit-ci-watch 測試-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(OpenOptions {
            path: dir.join("store.db"),
            authority: AuthorityId::local(),
        });
        let store = Arc::new(store.unwrap());
        // Up to T34: the task is in `ci`.
        let mut task = None;
        for line in HAPPY.lines().take(52) {
            let event: EventEnvelope = serde_json::from_str(line).unwrap();
            task = event.task_id.clone();
            store.replay_fixture_event(event).unwrap();
        }
        let svc = TaskService::new(
            TaskDeps {
                store: Arc::clone(&store),
                artifacts: Arc::new(ArtifactStore::open(&dir.join("artifacts")).unwrap()),
                redactor: Arc::new(Redactor::new(&[], &[])),
                approvals: Arc::new(ApprovalService::new(
                    Arc::clone(&store),
                    dir.join("policy.json"),
                    Arc::new(SystemClock),
                    DEFAULT_ACP_TTL,
                )),
                trust: Arc::new(TrustGate::new(
                    dir.join("trust.json"),
                    dir.join("rules.json"),
                )),
                projects: Arc::new(projects),
                adapters: Arc::new(|_: &AdapterId| None),
            },
            TaskSettings::default(),
        );
        (svc, store, task.unwrap(), dir)
    }

    fn ci_event(store: &Store, task: &TaskId, body: EventBody) {
        let project = store.task(task).unwrap().unwrap().project_id;
        let (ids, actor) = ((&project, task), ActorKind::Integration);
        store
            .transact(|tx| append_task_event(tx, store, ids, actor, None, body))
            .unwrap();
    }

    fn started(store: &Store, task: &TaskId, name: &str) -> CheckId {
        let check_id = CheckId::generate();
        let payload = CheckStartedPayload {
            check_id: check_id.clone(),
            name: name.into(),
            origin: CheckOrigin::Ci,
            command: None,
            cwd: None,
            external_url: None,
        };
        ci_event(store, task, EventBody::CheckStarted(payload));
        check_id
    }

    fn finished(store: &Store, task: &TaskId, check_id: CheckId, state: CheckFinishState) {
        let payload = CheckFinishedPayload {
            check_id,
            state,
            exit_code: None,
            duration_ms: None,
            artifact: None,
        };
        ci_event(store, task, EventBody::CheckFinished(payload));
    }

    /// GitHub started a check again after the poll that asked for the send-back: T38 would end
    /// that run as `cancelled`.
    #[tokio::test]
    async fn a_failed_ci_waits_for_a_check_that_runs_again() {
        let (svc, store, task, dir) = task_in_ci(|_| Err(ProjectUnavailable::NotReady));
        let round = store.transact(|tx| ci_round(tx, &task)).unwrap().unwrap();
        let state = || store.task(&task).unwrap().unwrap().state;
        let lint = started(&store, &task, "ci / lint");
        finished(&store, &task, lint, CheckFinishState::Failed);
        let build = started(&store, &task, "ci / build");
        svc.after_ci_failure(&task, round).await.unwrap();
        assert_eq!(state(), TaskState::Ci);

        finished(&store, &task, build, CheckFinishState::Passed);
        svc.after_ci_failure(&task, round).await.unwrap();
        assert_ne!(state(), TaskState::Ci);
        drop(svc);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_ci_without_a_recorded_failure_is_logged() {
        let (svc, store, task, dir) = task_in_ci(|_| Err(ProjectUnavailable::NotReady));
        let round = store.transact(|tx| ci_round(tx, &task)).unwrap().unwrap();
        let build = started(&store, &task, "ci / build");
        finished(&store, &task, build, CheckFinishState::Passed);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let failure = || runtime.block_on(svc.after_ci_failure(&task, round));
        let (done, events) = crate::approvals::tests::logged(failure);
        done.unwrap();
        let named = |e: &&String| e.contains("not sent back") && e.contains(task.as_str());
        assert_eq!(events.iter().filter(named).count(), 1, "{events:?}");
        assert_eq!(store.task(&task).unwrap().unwrap().state, TaskState::Ci);
        drop((svc, store));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The first poll panics: the next tick gives the watch one new loop, which waits before it
    /// polls. Without it nothing would read CI again for as long as the stay lasts.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_watch_whose_loop_panicked_goes_on_after_a_tick() {
        let polls = Arc::new(AtomicU32::new(0));
        let seen = Arc::clone(&polls);
        let (svc, store, task, dir) = task_in_ci(move |_| {
            assert!(seen.fetch_add(1, Ordering::SeqCst) > 0, "simulated panic");
            Err(ProjectUnavailable::NotReady)
        });
        // Longer than a loaded host needs for the ticks below.
        let interval = Duration::from_secs(2);
        let svc = svc.with_test_hooks(TaskTestHooks {
            ci_poll: Some(interval),
            ..TaskTestHooks::default()
        });
        svc.tick().await.unwrap();
        let watch = Arc::clone(&lock(&svc.inner.ci_watches)[&task]);
        wait_for("the end of the loop", || watch.stop.receiver_count() == 0).await;
        assert_eq!(polls.load(Ordering::SeqCst), 1);
        assert_eq!(svc.ci_watch(&task), (CiWatchState::Starting, None));

        let since = Instant::now();
        for _ in 0..5 {
            svc.tick().await.unwrap();
            assert_eq!(watch.stop.receiver_count(), 1, "one loop, not one per tick");
        }
        let failures = CiStatus::Unavailable {
            consecutive_failures: 1,
        };
        let polled = (CiWatchState::Polling, Some(failures));
        wait_for("the next poll", || svc.ci_watch(&task) == polled).await;
        assert!(since.elapsed() >= interval, "{:?}", since.elapsed());
        assert_eq!(polls.load(Ordering::SeqCst), 2);
        let same = lock(&svc.inner.ci_watches).get(&task).cloned();
        assert!(same.is_some_and(|w| Arc::ptr_eq(&w, &watch)));

        // The end of the stay ends the new loop too.
        svc.cancel(&task).await.unwrap();
        wait_for("the end of the watch", || {
            watch.stop.receiver_count() == 0 && svc.ci_watch(&task).0 == CiWatchState::None
        })
        .await;
        drop((svc, store));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
