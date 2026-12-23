//! Scheduling and preparation (P8-3 §5 P8-3a steps 4, 5 and the unexpected-close watcher of
//! step 8).
//!
//! Locking (P4-3 §5A rule 6): every transition is written under the task lock, and a launch
//! never runs under it. A preparation is registered in `launch_aborts` (fresh generation, fresh
//! sender) under the lock that writes its T02, so a cancel or pause meanwhile flips it and
//! `SessionRuntime::launch` stops (row H7), and a later T02 replaces it. Each side effect of a
//! preparation re-takes the lock and first checks that it is still the current one; after
//! `launch` returns, the path re-takes the lock and re-reads the task before it uses the new
//! session.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use agentdock_acp::{adapters::is_antigravity_id, AcpTimeouts, AdapterConfig, CloseReason};
use agentdock_core::output::{LimitAction, OutputLimits};
use agentdock_core::payload::common::{Failure, Interruption};
use agentdock_core::payload::task::CheckpointWorktree;
use agentdock_core::payload::TaskCheckpointRecordedPayload;
use agentdock_core::{
    ActorKind, AdapterId, ApprovalId, CheckpointId, EventBody, GitSha, InterruptionReason,
    OperationId, ResumePhase, SessionId, SessionOutcome, SessionRole, SessionState, TaskId,
    TaskState, TaskTrigger,
};
use agentdock_integrations::worktree::{CreatedWorktree, WorktreePlan};
use agentdock_policy::path_scope::{PathIntent, ScopeDecision};
use agentdock_store::{SessionRow, Tx};
use tokio::sync::watch;

use super::{
    append_task_event, blocking, change, is_active, lock, phase_left, prompts, run_tx, transition,
    PhaseExit, ProjectServices, TaskError, TaskGuard, TaskService,
};
use crate::session_runtime::{
    DispatchGate, PermissionHandler, PromptOrigin, SessionConfig, SessionRuntime,
};
use crate::{DispatchRefusal, OrchestratorError};

/// Longest `Failure.message` this module writes (characters).
const FAILURE_MESSAGE_CHARS: usize = 500;

pub(crate) fn is_coding_role(role: SessionRole) -> bool {
    matches!(role, SessionRole::Primary | SessionRole::Repair)
}

pub(crate) fn failure(code: &str, message: impl Into<String>) -> Failure {
    let message: String = message.into().chars().take(FAILURE_MESSAGE_CHARS).collect();
    Failure {
        code: code.to_owned(),
        message: (!message.is_empty()).then_some(message),
    }
}

/// The `resume_phase` recorded by the T44 that queued the task last (`None` after a retry, T47,
/// or before any resume): the latest `task.state_changed` into `queued` decides.
pub(crate) fn recorded_resume_phase(
    tx: &Tx<'_>,
    task: &TaskId,
) -> Result<Option<ResumePhase>, TaskError> {
    let sqlite = |e| TaskError::Store(agentdock_store::Error::Sqlite(e));
    let mut stmt = tx
        .sql()
        .prepare(
            "SELECT json_extract(envelope_json, '$.payload.from'), \
             json_extract(envelope_json, '$.payload.resume_phase') FROM events \
             WHERE task_id = ?1 AND type = 'task.state_changed' \
             AND json_extract(envelope_json, '$.payload.to') = 'queued' \
             ORDER BY seq DESC LIMIT 1",
        )
        .map_err(sqlite)?;
    let row: Option<(Option<String>, Option<String>)> = stmt
        .query_map([task.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(sqlite)?
        .next()
        .transpose()
        .map_err(sqlite)?;
    Ok(match row {
        Some((Some(from), Some(phase))) if from == TaskState::Interrupted.as_str() => {
            serde_json::from_value(serde_json::Value::String(phase)).ok()
        }
        _ => None,
    })
}

/// The session outcome for a session that a launch path still holds after the task moved on
/// (§5A row H8 of the event that moved it).
pub(crate) fn outcome_after(state: TaskState) -> SessionOutcome {
    match state {
        TaskState::Cancelled => SessionOutcome::Cancelled,
        TaskState::Interrupted => SessionOutcome::Abandoned,
        TaskState::Failed => SessionOutcome::Failed,
        TaskState::Completed => SessionOutcome::Succeeded,
        _ => SessionOutcome::Superseded,
    }
}

/// The task state a resume restores instead of `running` (T05–T08).
fn restored_state(phase: ResumePhase) -> Option<TaskState> {
    match phase {
        ResumePhase::Running => None,
        ResumePhase::Verifying => Some(TaskState::Verifying),
        ResumePhase::Review => Some(TaskState::Review),
        ResumePhase::Pr => Some(TaskState::Pr),
        ResumePhase::Ci => Some(TaskState::Ci),
    }
}

/// Auth values of the adapter (at least 8 characters), scrubbed from what the session stores.
fn known_secrets(adapter: &AdapterConfig) -> Vec<String> {
    adapter
        .auth_env_names
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .filter(|v| v.chars().count() >= 8)
        .collect()
}

fn dispatch_refusal(id: &AdapterId, adapter: &AdapterConfig) -> Result<(), DispatchRefusal> {
    if let Err(e) = adapter.check_launch_rules() {
        tracing::warn!(adapter_id = %id.as_str(), error = %e, "adapter entry not allowed");
        return Err(DispatchRefusal::AdapterNotAllowed);
    }
    if !adapter.terms_acknowledged() {
        return Err(DispatchRefusal::TermsUnconfirmed);
    }
    Ok(())
}

/// One preparation of a task: its `launch_aborts` generation and the receiver of its abort flag.
pub(crate) struct Prep {
    pub(super) generation: u64,
    pub(super) abort: watch::Receiver<bool>,
}

/// What the launch path does after `launch` returned.
enum Prompt {
    First,
    Handoff,
    None,
}

impl TaskService {
    /// Until [`TaskService::release_scheduling`], [`TaskService::tick`] schedules nothing. The
    /// app holds scheduling while it builds the services of its projects at startup: a queued
    /// task of a project that is registered but not built yet would otherwise fail preparation
    /// with `project_unavailable`, for good (review #189).
    pub fn hold_scheduling(&self) {
        self.inner.scheduling_held.store(true, Ordering::SeqCst);
    }

    /// Ends [`TaskService::hold_scheduling`] and runs a scheduler step.
    pub fn release_scheduling(&self) {
        self.inner.scheduling_held.store(false, Ordering::SeqCst);
        self.kick();
    }

    /// Background loop of the app (P8-3a §5 step 4): [`TaskService::tick`] every `every`. A
    /// failed tick is logged and the next one tries again.
    pub async fn run_scheduler(self, every: std::time::Duration) {
        let mut ticks = tokio::time::interval(every);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            if let Err(e) = self.tick().await {
                tracing::warn!(error = %e, "task scheduler tick failed");
            }
        }
    }

    /// One scheduler step: counts the tasks in `preparing` … `ci` and, for each free slot of
    /// `max_parallel_tasks`, moves the oldest `queued` task to `preparing` (T02, orchestrator,
    /// committed before anything is prepared) and starts its preparation.
    pub async fn tick(&self) -> Result<(), TaskError> {
        let _serial = self.inner.tick_lock.lock().await;
        if self.inner.scheduling_held.load(Ordering::SeqCst) {
            return Ok(());
        }
        let store = Arc::clone(&self.inner.deps.store);
        let rows = blocking(move || Ok(store.tasks()?)).await?;
        let active = rows.iter().filter(|r| is_active(r.state)).count();
        let free = usize::from(self.inner.settings.max_parallel_tasks).saturating_sub(active);
        let queued = rows.into_iter().filter(|r| r.state == TaskState::Queued);
        for row in queued.take(free) {
            let guard = self.lock_task(&row.id).await;
            let (store, id) = (Arc::clone(&self.inner.deps.store), row.id.clone());
            let scheduled = blocking(move || {
                run_tx(&store, |tx| {
                    let p = change(
                        TaskState::Queued,
                        TaskState::Preparing,
                        TaskTrigger::Scheduled,
                    );
                    transition(tx, &store, &id, p, ActorKind::Orchestrator, None)
                })
            })
            .await;
            match scheduled {
                Ok(()) => {
                    // Registered under the lock that wrote T02: a pause, resume and tick after
                    // this point always see this preparation as the one to stop or replace.
                    let prep = self.register_launch(&row.id);
                    drop(guard);
                    self.spawn_prepare(row.id, prep);
                }
                // Cancelled meanwhile: the slot stays free for the next tick.
                Err(e) => tracing::warn!(task_id = %row.id.as_str(), error = %e, "T02 not written"),
            }
        }
        Ok(())
    }

    fn spawn_prepare(&self, task: TaskId, prep: Prep) {
        let this = self.clone();
        tokio::spawn(async move {
            let generation = prep.generation;
            let result = this.prepare(&task, prep).await;
            if let Err(e) = result {
                // No task may stay in `preparing` without a preparation running for it.
                tracing::warn!(task_id = %task.as_str(), error = %e, "preparation stopped");
                let failed = failure("preparation_failed", e.to_string());
                if let Err(e) = this.fail_preparing(&task, generation, failed).await {
                    tracing::error!(task_id = %task.as_str(), error = %e, "T10 not written");
                }
            }
            this.unregister_launch(&task, generation);
            if let Some(hook) = &this.inner.hooks.after_prepare {
                hook().await;
            }
            this.kick();
        });
    }

    /// A fresh `launch_aborts` entry for the task (next generation, new sender). The preparation
    /// it replaces is aborted, so its launch stops instead of running to its end.
    pub(crate) fn register_launch(&self, task: &TaskId) -> Prep {
        let generation = self.inner.launch_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, abort) = watch::channel(false);
        let replaced = lock(&self.inner.launch_aborts).insert(task.clone(), (generation, tx));
        if let Some((_, old)) = replaced {
            old.send_replace(true);
        }
        Prep { generation, abort }
    }

    /// Whether `generation` is still the task's current preparation: registered and not aborted.
    /// Asked under the task lock, where pause, cancel and the next T02 also run, so the answer
    /// holds until the lock is released.
    pub(crate) fn is_current_launch(&self, guard: &TaskGuard, generation: u64) -> bool {
        lock(&self.inner.launch_aborts)
            .get(&guard.task)
            .is_some_and(|(g, abort)| *g == generation && !*abort.borrow())
    }

    /// The trust gate of every launch path (`prepare`, the repair relaunch): `before_trust_check`,
    /// then `check_before_launch` and the agent-config paths (P4-6b) read in one step, so the
    /// paths ACP fs writes may never change are the rules the user just trusted. Any `Err` (also
    /// an unreadable trust store) fails closed: the task pauses (`SafetyPause`,
    /// `workspace_trust_required`, `expected`) and `None` comes back, so the caller launches
    /// nothing.
    pub(super) async fn trusted_agent_config(
        &self,
        task: &TaskId,
        generation: u64,
        expected: TaskState,
        root: std::path::PathBuf,
        wt: std::path::PathBuf,
    ) -> Result<Option<Vec<String>>, TaskError> {
        if let Some(hook) = &self.inner.hooks.before_trust_check {
            hook().await;
        }
        let trust = Arc::clone(&self.inner.deps.trust);
        let checked = blocking(move || {
            Ok(trust
                .check_before_launch(&root, &wt)
                .and_then(|()| trust.agent_config_paths()))
        })
        .await?;
        match checked {
            Ok(paths) => Ok(Some(paths)),
            Err(e) => {
                tracing::error!(task_id = %task.as_str(), error = %e, "workspace trust refused the launch");
                self.phase_exit(
                    task,
                    PhaseExit::SafetyPause {
                        reason: InterruptionReason::WorkspaceTrustRequired,
                        expected,
                        launch: Some(generation),
                        refusal: None,
                    },
                )
                .await?;
                Ok(None)
            }
        }
    }

    /// Takes the task lock for one side effect of preparation `generation`; `None` when that
    /// preparation is no longer the current one (it then stops without touching the task).
    pub(super) async fn lock_current(&self, task: &TaskId, generation: u64) -> Option<TaskGuard> {
        let guard = self.lock_task(task).await;
        self.is_current_launch(&guard, generation).then_some(guard)
    }

    /// The task's preparation slot: held from the moment a launch path closes the earlier run's
    /// sessions to its end (`prepare`, `ensure_implementation_session`), taken before the task
    /// lock.
    pub(super) fn prep_slot(&self, task: &TaskId) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(
            lock(&self.inner.prep_locks)
                .entry(task.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    /// Removes the entry only if it still holds `generation`.
    pub(crate) fn unregister_launch(&self, task: &TaskId, generation: u64) {
        let mut aborts = lock(&self.inner.launch_aborts);
        if aborts.get(task).is_some_and(|(g, _)| *g == generation) {
            aborts.remove(task);
        }
    }

    /// §5 step 5: worktree, base checkpoint, close old sessions, scope, trust, launch, T04 /
    /// T05–T08, first or handoff prompt.
    ///
    /// Every side effect (checkpoint, closing the earlier run's sessions, T10, the safety pause,
    /// T04 / T05–T08) happens under the task lock and only while `prep` is the task's current
    /// preparation: one that a pause or cancel stopped, or that a later T02 replaced, ends
    /// without touching the task (review #169 B1 / B2).
    async fn prepare(&self, task: &TaskId, prep: Prep) -> Result<(), TaskError> {
        let generation = prep.generation;
        let row = self.row(task).await?;
        if row.state != TaskState::Preparing {
            return Ok(());
        }
        let Some(project) = (self.inner.deps.projects)(&row.project_id) else {
            let failed = failure("project_unavailable", "unknown project");
            return self.fail_preparing(task, generation, failed).await;
        };
        let created = match self.create_worktree(&project, task).await {
            Ok(created) => created,
            Err(e) => {
                return self
                    .fail_preparing(task, generation, failure("worktree", e.to_string()))
                    .await
            }
        };
        self.base_checkpoint(task, generation, &created).await?;
        if let Some(hook) = &self.inner.hooks.before_close_sessions {
            hook().await;
        }
        // An older preparation that is still running may hold a launched session it has not
        // handed over (it closes that session itself once it sees it was replaced). Superseding
        // it before then would be refused by the store, so wait for it to end.
        let _prep_slot = self.prep_slot(task).lock_owned().await;
        {
            let Some(_guard) = self.lock_current(task, generation).await else {
                return Ok(());
            };
            // §5A row H9: every session of the earlier run is closed before the replacement
            // starts.
            self.close_open_sessions(task, SessionOutcome::Superseded)
                .await;
        }
        let previous = self.current_coding_session(task).await?.map(|(id, _)| id);

        let cwd = match self.task_cwd(&project, &created.plan).await {
            Ok(cwd) => cwd,
            Err(e) => {
                return self
                    .fail_preparing(task, generation, failure("worktree", e))
                    .await
            }
        };
        let Some(agent_config_paths) = self
            .trusted_agent_config(
                task,
                generation,
                TaskState::Preparing,
                created.plan.repo.as_path().to_path_buf(),
                cwd.clone(),
            )
            .await?
        else {
            return Ok(());
        };

        let Some(adapter_id) = self.adapter_of(task).await? else {
            return self
                .fail_preparing(
                    task,
                    generation,
                    failure("adapter_unavailable", "no adapter recorded for the task"),
                )
                .await;
        };
        let Some(adapter) = self
            .adapter_to_launch(task, &adapter_id, generation, TaskState::Preparing)
            .await?
        else {
            return Ok(());
        };
        let role = if previous.is_some() {
            SessionRole::Repair
        } else {
            SessionRole::Primary
        };
        if *prep.abort.borrow() {
            // Cancelled or paused during the preparation: that phase exit owns the task now.
            return Ok(());
        }
        let cfg = self.session_config(
            task,
            &adapter_id,
            &adapter,
            role,
            previous.clone(),
            cwd,
            agent_config_paths,
        );
        match self.launch(cfg, prep.abort).await {
            Err(OrchestratorError::Aborted) => Ok(()),
            Err(OrchestratorError::DispatchRefused(refusal)) => {
                self.pause_refused(task, generation, TaskState::Preparing, refusal)
                    .await
            }
            Err(e) => {
                self.fail_preparing(task, generation, failure("launch_failed", e.to_string()))
                    .await
            }
            Ok(rt) => {
                self.hand_over(task, generation, rt, previous.is_some())
                    .await
            }
        }
    }

    async fn create_worktree(
        &self,
        project: &ProjectServices,
        task: &TaskId,
    ) -> Result<CreatedWorktree, agentdock_integrations::worktree::WorktreeError> {
        let plan = project.worktrees.plan(&project.repo, task).await?;
        project.worktrees.create(&plan).await
    }

    /// The worktree as a checked `Cwd` (P5-3 `task_scope`, probed again now).
    pub(super) async fn task_cwd(
        &self,
        project: &ProjectServices,
        plan: &WorktreePlan,
    ) -> Result<std::path::PathBuf, String> {
        let scope = project
            .worktrees
            .task_scope(plan)
            .await
            .map_err(|status| format!("worktree not ready: {status:?}"))?;
        let path = plan.path.to_str().ok_or("worktree path is not UTF-8")?;
        match scope.check(path, None, PathIntent::Cwd) {
            ScopeDecision::Allow(p) => Ok(p.as_path().to_path_buf()),
            other => Err(format!("worktree refused by the scope: {other:?}")),
        }
    }

    /// The adapter the user chose: kept in memory since `create`, else recorded in `task.created`
    /// (after a restart; it wins over a different adapter of a later session), else, for a
    /// `task.created` written before that field existed, the adapter of the task's latest session.
    /// A `task.created` that does not decode is an error, not a reason to fall back.
    pub(super) async fn adapter_of(&self, task: &TaskId) -> Result<Option<AdapterId>, TaskError> {
        if let Some(meta) = lock(&self.inner.meta).get(task) {
            return Ok(Some(meta.adapter.clone()));
        }
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        blocking(move || {
            if let Some(adapter) = store.task_created_adapter(&id)? {
                return Ok(Some(adapter));
            }
            Ok(store.sessions_of(&id)?.last().map(|s| s.adapter_id.clone()))
        })
        .await
    }

    /// The adapter's configuration as saved now, if AgentDock may start it and send it prompts
    /// (P3-12). `adapters.json` may hold an entry that breaks the launch rules (loading keeps
    /// it) and changes while tasks run, so this is asked before every `create`, `resume`, `retry`,
    /// launch ([`TaskService::launch`]) and orchestrator prompt ([`TaskService::dispatch_gate`]).
    pub(crate) fn dispatch_allowed(&self, id: &AdapterId) -> Result<AdapterConfig, TaskError> {
        let adapter = (self.inner.deps.adapters)(id).ok_or(TaskError::AdapterUnavailable)?;
        dispatch_refusal(id, &adapter)?;
        Ok(adapter)
    }

    /// The gate every session carries for its prompts. An adapter removed while its session runs
    /// stops nothing, as before P3-12, except Antigravity's: its confirmation is gone with it.
    fn dispatch_gate(&self, id: &AdapterId) -> DispatchGate {
        let (adapters, id) = (Arc::clone(&self.inner.deps.adapters), id.clone());
        Arc::new(move || match adapters(&id) {
            Some(adapter) => dispatch_refusal(&id, &adapter),
            None if is_antigravity_id(id.as_str()) => Err(DispatchRefusal::TermsUnconfirmed),
            None => Ok(()),
        })
    }

    /// [`TaskService::dispatch_allowed`] for launch path `generation`; `None` when it was refused
    /// and the task is paused (`auth_required`) or, without a configured adapter, failed.
    pub(super) async fn adapter_to_launch(
        &self,
        task: &TaskId,
        id: &AdapterId,
        generation: u64,
        expected: TaskState,
    ) -> Result<Option<AdapterConfig>, TaskError> {
        let refusal = match self.dispatch_allowed(id) {
            Ok(adapter) => return Ok(Some(adapter)),
            Err(TaskError::AdapterNotAllowed) => DispatchRefusal::AdapterNotAllowed,
            Err(TaskError::AdapterTermsUnconfirmed) => DispatchRefusal::TermsUnconfirmed,
            Err(e) => {
                let failure = failure("adapter_unavailable", e.to_string());
                let launch = Some(generation);
                self.phase_exit(task, PhaseExit::Fail { failure, launch })
                    .await?;
                return Ok(None);
            }
        };
        self.pause_refused(task, generation, expected, refusal)
            .await?;
        Ok(None)
    }

    /// Pauses the task because launch path `generation` was refused; the user confirms or fixes
    /// the adapter and resumes, or cancels.
    pub(super) async fn pause_refused(
        &self,
        task: &TaskId,
        generation: u64,
        expected: TaskState,
        refusal: DispatchRefusal,
    ) -> Result<(), TaskError> {
        tracing::warn!(task_id = %task.as_str(), code = refusal.code(), "launch refused");
        self.phase_exit(
            task,
            PhaseExit::SafetyPause {
                reason: InterruptionReason::AuthRequired,
                expected,
                launch: Some(generation),
                refusal: Some(refusal),
            },
        )
        .await
    }

    /// Sends a prompt of the orchestrator to the `running` task's session in the background. A
    /// refused dispatch pauses the task (`auth_required`): the resumed session's handoff brings
    /// the text again.
    pub(super) fn send_orchestrator_prompt(
        &self,
        task: &TaskId,
        rt: Arc<SessionRuntime>,
        text: String,
        origin: PromptOrigin,
    ) {
        let (this, task) = (self.clone(), task.clone());
        let waiting = rt.announce_prompt();
        tokio::spawn(async move {
            let session = rt.session_id().clone();
            match rt.prompt_announced(&text, origin, waiting).await {
                Ok(_) => {}
                Err(OrchestratorError::DispatchRefused(refusal)) => {
                    tracing::warn!(session_id = %session.as_str(), code = refusal.code(), "prompt refused");
                    if let Err(e) = this.pause_refused_prompt(&task, &session, refusal).await {
                        tracing::error!(task_id = %task.as_str(), error = %e, "refused prompt: the task was not paused");
                    }
                }
                Err(e) => {
                    tracing::warn!(session_id = %session.as_str(), error = %e, "orchestrator prompt ended with an error");
                }
            }
        });
    }

    /// Only while `session` is still the task's coding session: a later run asks the gate itself.
    async fn pause_refused_prompt(
        &self,
        task: &TaskId,
        session: &SessionId,
        refusal: DispatchRefusal,
    ) -> Result<(), TaskError> {
        let guard = self.lock_task(task).await;
        let current = self.current_coding_session(task).await?;
        if current.is_none_or(|(id, _)| id != *session) {
            return Ok(());
        }
        let exit = PhaseExit::SafetyPause {
            reason: InterruptionReason::AuthRequired,
            expected: TaskState::Running,
            launch: None,
            refusal: Some(refusal),
        };
        self.phase_exit_locked(&guard, task, exit).await
    }

    /// One helper builds every launch's `SessionConfig` (primary, repair; P8-3b's reviewer):
    /// the per-adapter values are copied from the adapter's configuration.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn session_config(
        &self,
        task: &TaskId,
        adapter_id: &AdapterId,
        adapter: &AdapterConfig,
        role: SessionRole,
        supersedes: Option<SessionId>,
        cwd: std::path::PathBuf,
        agent_config_paths: Vec<String>,
    ) -> SessionConfig {
        SessionConfig {
            task_id: task.clone(),
            session_id: SessionId::generate(),
            adapter_id: adapter_id.clone(),
            role,
            parent_session_id: None,
            command: adapter.to_command(cwd.clone()),
            cwd,
            limits: OutputLimits::default(),
            on_limit: LimitAction::Truncated,
            known_secrets: known_secrets(adapter),
            timeouts: AcpTimeouts::default(),
            supersedes_session_id: supersedes,
            permission_mode: adapter.permission_mode.clone(),
            client_fs: adapter.client_fs,
            agent_config_paths,
            dispatch_gate: Some(self.dispatch_gate(adapter_id)),
        }
    }

    /// `SessionRuntime::launch` with the test hooks; never called under the task lock. Asks
    /// [`TaskService::dispatch_allowed`] last, so no launch path can leave it out:
    /// `DispatchRefused`, nothing written or started.
    pub(crate) async fn launch(
        &self,
        mut cfg: SessionConfig,
        abort: watch::Receiver<bool>,
    ) -> Result<Arc<SessionRuntime>, OrchestratorError> {
        if let Some(on_launch) = &self.inner.hooks.on_launch {
            on_launch(&cfg);
        }
        if let Some(edit) = &self.inner.hooks.edit_launch {
            edit(&mut cfg);
        }
        if let Some(gate) = &cfg.dispatch_gate {
            gate().map_err(OrchestratorError::DispatchRefused)?;
        }
        let deps = &self.inner.deps;
        let handler: Arc<dyn PermissionHandler> = Arc::clone(&deps.approvals) as _;
        SessionRuntime::launch(
            Arc::clone(&deps.store),
            Arc::clone(&deps.artifacts),
            cfg,
            handler,
            abort,
        )
        .await
        .map(Arc::new)
    }

    /// After `launch` returned `Ok`: re-take the lock and re-read the task. Still `preparing` →
    /// T04 (or T05–T08 on resume), register the session and its watcher; otherwise shut the new
    /// session down with the outcome of the event that moved the task.
    async fn hand_over(
        &self,
        task: &TaskId,
        generation: u64,
        rt: Arc<SessionRuntime>,
        had_previous: bool,
    ) -> Result<(), TaskError> {
        if let Some(hook) = &self.inner.hooks.after_launch_ok {
            hook().await;
        }
        let guard = self.lock_task(task).await;
        let current = self.is_current_launch(&guard, generation);
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        let entered = blocking(move || {
            run_tx(&store, |tx| {
                let row = tx.task(&id)?.ok_or(TaskError::NotFound)?;
                // A replaced preparation's session is never handed over, also while a newer run
                // of the task is `preparing` (outcome `superseded`).
                if row.state != TaskState::Preparing || !current {
                    return Ok(Err(row.state));
                }
                let restored =
                    recorded_resume_phase(tx, &id)?.and_then(|p| restored_state(p).map(|s| (p, s)));
                let p = match restored {
                    Some((phase, to)) => {
                        let mut p =
                            change(TaskState::Preparing, to, TaskTrigger::ResumePhaseRestored);
                        p.resume_phase = Some(phase);
                        p
                    }
                    None => change(
                        TaskState::Preparing,
                        TaskState::Running,
                        TaskTrigger::SessionReady,
                    ),
                };
                let to = p.to;
                transition(tx, &store, &id, p, ActorKind::Orchestrator, None)?;
                Ok(Ok(to))
            })
        })
        .await;
        let to = match entered {
            Ok(Ok(to)) => to,
            Ok(Err(moved)) => {
                drop(guard);
                if let Err(e) = rt.shutdown(outcome_after(moved)).await {
                    tracing::warn!(session_id = %rt.session_id().as_str(), error = %e, "shutdown of an unused session failed");
                }
                return Ok(());
            }
            Err(e) => {
                // T04–T08 refused (e.g. an unreconciled operation before T07): the task fails
                // here, and the new session is closed by the phase exit.
                self.register_session(task, &rt);
                let message = e.to_string();
                let exit = PhaseExit::Fail {
                    failure: failure("resume_refused", message),
                    launch: Some(generation),
                };
                self.phase_exit_locked(&guard, task, exit).await?;
                return Ok(());
            }
        };
        self.register_session(task, &rt);
        drop(guard);
        self.kick();
        let prompt = match (to, had_previous) {
            (TaskState::Running, false) => Prompt::First,
            (TaskState::Running, true) => Prompt::Handoff,
            _ => Prompt::None,
        };
        self.send_opening_prompt(task, rt, prompt).await
    }

    async fn send_opening_prompt(
        &self,
        task: &TaskId,
        rt: Arc<SessionRuntime>,
        prompt: Prompt,
    ) -> Result<(), TaskError> {
        let row = self.row(task).await?;
        let issue_title = lock(&self.inner.meta)
            .get(task)
            .and_then(|m| m.issue_title.clone());
        let issue_url = self.issue_url(task).await?;
        let (text, origin) = match prompt {
            Prompt::None => return Ok(()),
            Prompt::First => {
                let issue = issue_url
                    .as_deref()
                    .map(|url| (issue_title.as_deref().unwrap_or(""), url));
                (
                    prompts::first_prompt(&row.objective, issue),
                    PromptOrigin::Orchestrator,
                )
            }
            Prompt::Handoff => {
                let handoff = prompts::handoff_prompt(&row.objective, issue_url.as_deref());
                // Owner decision (#227): a repair prompt that never reached an agent goes with
                // the handoff, as the repair relaunch sends it.
                let text = match self.undelivered_repair(task).await {
                    Some(body) => format!("{handoff}\n\n{body}"),
                    None => handoff,
                };
                (text, PromptOrigin::Handoff)
            }
        };
        self.send_orchestrator_prompt(task, rt, text, origin);
        Ok(())
    }

    pub(super) async fn issue_url(&self, task: &TaskId) -> Result<Option<String>, TaskError> {
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        blocking(move || {
            Ok(store.transact(|tx| {
                Ok(tx.sql().query_row(
                    "SELECT (SELECT json_extract(envelope_json, '$.payload.issue_url') FROM events \
                     WHERE task_id = ?1 AND type = 'task.created' LIMIT 1)",
                    [id.as_str()],
                    |r| r.get::<_, Option<String>>(0),
                )?)
            })?)
        })
        .await
    }

    /// Adds the runtime to `sessions` and starts its unexpected-close watcher. Called under the
    /// task lock, so a phase exit sees the session as registered.
    pub(super) fn register_session(&self, task: &TaskId, rt: &Arc<SessionRuntime>) {
        lock(&self.inner.sessions).insert(rt.session_id().clone(), Arc::clone(rt));
        self.spawn_watcher(task.clone(), rt);
    }

    /// T10 through the phase exit, only while the task is still `preparing` (a cancel or pause
    /// meanwhile already moved it) and preparation `generation` is still its current one.
    async fn fail_preparing(
        &self,
        task: &TaskId,
        generation: u64,
        f: Failure,
    ) -> Result<(), TaskError> {
        let guard = self.lock_task(task).await;
        let row = self.row(task).await?;
        if row.state != TaskState::Preparing {
            return Ok(());
        }
        let exit = PhaseExit::Fail {
            failure: f,
            launch: Some(generation),
        };
        self.phase_exit_locked(&guard, task, exit).await
    }

    /// §5 step 5.2: `task.checkpoint_recorded{phase: preparing, worktree{base}}` when the task has
    /// no checkpoint with a worktree yet (P7-1 uses the first one as the diff base).
    async fn base_checkpoint(
        &self,
        task: &TaskId,
        generation: u64,
        created: &CreatedWorktree,
    ) -> Result<(), TaskError> {
        let head = GitSha::parse(&created.base_sha).map_err(|e| {
            TaskError::Session(OrchestratorError::Internal(format!("base sha: {e}")))
        })?;
        let Some(_guard) = self.lock_current(task, generation).await else {
            return Ok(());
        };
        let (store, id, branch) = (
            Arc::clone(&self.inner.deps.store),
            task.clone(),
            created.plan.branch.clone(),
        );
        blocking(move || {
            run_tx(&store, |tx| {
                let row = tx.task(&id)?.ok_or(TaskError::NotFound)?;
                if row.state != TaskState::Preparing {
                    return Ok(());
                }
                let existing: i64 = tx
                    .sql()
                    .query_row(
                        "SELECT COUNT(*) FROM events WHERE task_id = ?1 \
                         AND type = 'task.checkpoint_recorded' \
                         AND json_extract(envelope_json, '$.payload.worktree') IS NOT NULL",
                        [id.as_str()],
                        |r| r.get(0),
                    )
                    .map_err(|e| TaskError::Store(agentdock_store::Error::Sqlite(e)))?;
                if existing > 0 {
                    return Ok(());
                }
                let body = EventBody::TaskCheckpointRecorded(TaskCheckpointRecordedPayload {
                    checkpoint_id: CheckpointId::generate(),
                    phase: TaskState::Preparing,
                    through_seq: row.last_seq,
                    worktree: Some(CheckpointWorktree {
                        head_sha: head.clone(),
                        branch: branch.clone(),
                        dirty: false,
                        diff_sha256: None,
                    }),
                    open_operation_ids: open_operations(tx, &id)?,
                    pending_approval_ids: pending_approvals(tx, &id)?,
                });
                append_task_event(
                    tx,
                    &store,
                    (&row.project_id, &row.id),
                    ActorKind::Orchestrator,
                    None,
                    body,
                )?;
                Ok(())
            })
        })
        .await
    }

    /// Closes every session of the task that is neither `closed` nor `failed` (§5A rows H5, H9):
    /// a registered runtime → `shutdown(outcome)`; an unregistered `disconnected` session (the
    /// host restarted) → `close_disconnected(outcome)`; any other unregistered session belongs to
    /// a launch that has not handed it over yet and is left to that launch. Errors are logged.
    pub(crate) async fn close_open_sessions(&self, task: &TaskId, outcome: SessionOutcome) {
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        let rows: Vec<SessionRow> = match blocking(move || Ok(store.sessions_of(&id)?)).await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(task_id = %task.as_str(), error = %e, "sessions not read");
                return;
            }
        };
        for row in rows {
            if matches!(row.state, SessionState::Closed | SessionState::Failed) {
                continue;
            }
            let rt = lock(&self.inner.sessions).get(&row.id).cloned();
            let closed = match rt {
                Some(rt) => rt.shutdown(outcome).await,
                None if row.state == SessionState::Disconnected => {
                    SessionRuntime::close_disconnected(
                        Arc::clone(&self.inner.deps.store),
                        &row.id,
                        outcome,
                    )
                    .await
                }
                None => continue,
            };
            match closed {
                Ok(()) => {
                    lock(&self.inner.sessions).remove(&row.id);
                }
                Err(e) => {
                    tracing::warn!(session_id = %row.id.as_str(), error = %e, "session not closed")
                }
            }
        }
    }

    /// §5 step 8 "A session that closes by itself": one watcher per launched session. It takes
    /// the task lock, re-reads, and writes only §5A group A's task effect for the task's
    /// current coding session: `running` → T14, `preparing` → T09 (`adapter_disconnected` by the
    /// adapter for an exit, `session_unavailable` by the orchestrator for a protocol error).
    fn spawn_watcher(&self, task: TaskId, rt: &SessionRuntime) {
        let mut closed = rt.unexpected_close();
        let session = rt.session_id().clone();
        let this = self.clone();
        tokio::spawn(async move {
            let reason = match closed.wait_for(Option::is_some).await {
                Ok(reason) => reason.clone(),
                Err(_) => return,
            };
            let Some(reason) = reason else { return };
            if let Some(hold) = &this.inner.hooks.watcher_before_lock {
                hold.notified().await;
            }
            if let Err(e) = this.on_unexpected_close(&task, &session, reason).await {
                tracing::warn!(task_id = %task.as_str(), error = %e, "unexpected close not recorded");
            }
            this.kick();
        });
    }

    async fn on_unexpected_close(
        &self,
        task: &TaskId,
        session: &SessionId,
        reason: CloseReason,
    ) -> Result<(), TaskError> {
        let (interruption, actor) = match reason {
            CloseReason::ProcessExited { .. } => {
                (InterruptionReason::AdapterDisconnected, ActorKind::Adapter)
            }
            CloseReason::ProtocolError(_) | CloseReason::LineTooLong => (
                InterruptionReason::SessionUnavailable,
                ActorKind::Orchestrator,
            ),
            CloseReason::ShutDown => return Ok(()),
        };
        let _guard = self.lock_task(task).await;
        let current = self.current_coding_session(task).await?;
        let Some((current, _)) = current.filter(|(id, _)| id == session) else {
            return Ok(());
        };
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        let adapter = {
            let store = Arc::clone(&store);
            let current = current.clone();
            let id = id.clone();
            blocking(move || {
                Ok(store
                    .sessions_of(&id)?
                    .into_iter()
                    .find(|s| s.id == current)
                    .map(|s| s.adapter_id))
            })
            .await?
        };
        blocking(move || {
            run_tx(&store, |tx| {
                let row = tx.task(&id)?.ok_or(TaskError::NotFound)?;
                if !matches!(row.state, TaskState::Running | TaskState::Preparing) {
                    return Ok(());
                }
                let Some(phase) = phase_left(tx, &row)? else {
                    return Ok(());
                };
                let mut p = change(row.state, TaskState::Interrupted, TaskTrigger::Interruption);
                p.interruption = Some(Interruption {
                    reason: interruption,
                    phase,
                    detail: None,
                    retry_hint: None,
                    auto_resume_armed: false,
                    summary_id: None,
                    open_operation_ids: None,
                });
                transition(tx, &store, &id, p, actor, adapter.as_ref())
            })
        })
        .await
    }
}

/// Operations of the task in `recorded` / `started`, in recording order.
pub(crate) fn open_operations(tx: &Tx<'_>, task: &TaskId) -> Result<Vec<OperationId>, TaskError> {
    ids(
        tx,
        "SELECT operation_id FROM operations WHERE task_id = ?1 \
         AND state IN ('recorded', 'started') ORDER BY recorded_seq",
        task,
        |s| OperationId::parse(s).ok(),
    )
}

/// Pending approvals of the task, in request order.
pub(crate) fn pending_approvals(tx: &Tx<'_>, task: &TaskId) -> Result<Vec<ApprovalId>, TaskError> {
    ids(
        tx,
        "SELECT approval_id FROM approvals WHERE task_id = ?1 AND state = 'pending' \
         ORDER BY requested_seq",
        task,
        |s| ApprovalId::parse(s).ok(),
    )
}

fn ids<T>(
    tx: &Tx<'_>,
    sql: &str,
    task: &TaskId,
    parse: impl Fn(&str) -> Option<T>,
) -> Result<Vec<T>, TaskError> {
    let sqlite = |e| TaskError::Store(agentdock_store::Error::Sqlite(e));
    let mut stmt = tx.sql().prepare(sql).map_err(sqlite)?;
    let rows = stmt
        .query_map([task.as_str()], |r| r.get::<_, String>(0))
        .map_err(sqlite)?;
    let mut out = Vec::new();
    for row in rows {
        let row = row.map_err(sqlite)?;
        out.push(parse(&row).ok_or_else(|| {
            TaskError::Session(OrchestratorError::Internal(format!("bad id {row}")))
        })?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::{TaskDeps, TaskSettings};
    use crate::{ApprovalService, SystemClock, TrustGate, DEFAULT_ACP_TTL};
    use agentdock_store::{ArtifactStore, OpenOptions, Store};

    fn service(tag: &str) -> (TaskService, Arc<Store>, std::path::PathBuf) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "agentdock-orch-unit-{tag} 測試-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(
            Store::open(OpenOptions {
                path: dir.join("store.db"),
                authority: agentdock_core::AuthorityId::local(),
            })
            .unwrap(),
        );
        let svc = TaskService::new(
            TaskDeps {
                store: Arc::clone(&store),
                artifacts: Arc::new(ArtifactStore::open(&dir.join("artifacts")).unwrap()),
                redactor: Arc::new(agentdock_core::redact::Redactor::new(&[], &[])),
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
                projects: Arc::new(|_: &agentdock_core::ProjectId| None),
                adapters: Arc::new(|_: &AdapterId| None),
            },
            TaskSettings::default(),
        );
        (svc, store, dir)
    }

    /// A refusal that arrives after another session took over must not pause the later run.
    #[tokio::test(flavor = "multi_thread")]
    async fn refused_prompt_pauses_only_the_run_of_its_session() {
        const FIXTURE_01: &str =
            include_str!("../../../../docs/contracts/fixtures/01-happy-path-pr.jsonl");
        let (svc, store, dir) = service("refused");
        let (mut task, mut session) = (None, None);
        // Events 1-6: the task is `running`, its session idle.
        for line in FIXTURE_01.lines().take(6) {
            let env: agentdock_core::EventEnvelope = serde_json::from_str(line).unwrap();
            task = env.task_id.clone();
            session = session.or(env.session_id.clone());
            store.replay_fixture_event(env).unwrap();
        }
        let (task, session) = (task.unwrap(), session.unwrap());
        let refusal = DispatchRefusal::TermsUnconfirmed;
        let row = || store.task(&task).unwrap().unwrap();

        let replaced = SessionId::generate();
        svc.pause_refused_prompt(&task, &replaced, refusal)
            .await
            .unwrap();
        assert_eq!(row().state, TaskState::Running);

        svc.pause_refused_prompt(&task, &session, refusal)
            .await
            .unwrap();
        assert_eq!(row().state, TaskState::Interrupted);
        assert_eq!(
            row().interruption.unwrap().reason,
            InterruptionReason::AuthRequired
        );
        drop((svc, store));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn register_launch_aborts_the_replaced_preparation() {
        let (svc, store, dir) = service("register");
        let (task, other) = (TaskId::generate(), TaskId::generate());

        let old = svc.register_launch(&task);
        let elsewhere = svc.register_launch(&other);
        assert!(!*old.abort.borrow());
        let new = svc.register_launch(&task);
        assert!(*old.abort.borrow(), "the replaced preparation is aborted");
        assert!(!*new.abort.borrow());
        assert!(
            !*elsewhere.abort.borrow(),
            "another task's entry is untouched"
        );
        let current = lock(&svc.inner.launch_aborts).get(&task).map(|(g, _)| *g);
        assert_eq!(current, Some(new.generation));

        drop((svc, store));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
