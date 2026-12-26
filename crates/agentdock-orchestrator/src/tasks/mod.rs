//! Tasks: [`TaskService`] (P8-3a) runs a task through its local phases, and the pure PR/CI
//! planning code of #145 (P8-4) lives beside it.
//!
//! [`TaskService`] (`docs/tasks/P8-3-orchestrator-local-phases.md` §5 P8-3a):
//!
//! - Every `task.state_changed` it writes goes through one helper ([`transition`]) that
//!   appends it with the actor the transition table allows; the store's `ContractProjector`
//!   runs `check_task_transition` with the facts of the same transaction, so a transition the
//!   table does not list is never committed.
//! - Scheduling and preparation ([`scheduler`]): T02 for free slots, worktree, base
//!   checkpoint, workspace trust, session launch without the task lock (abortable through
//!   `launch_aborts`), T04 / T05–T08, and the watcher of unexpected session closes.
//! - Every task end (pause, cancel, fail, abandon) goes through [`TaskService::phase_exit`]
//!   ([`phase_exit`]), which follows P4-3 §5A row H0 and defines no order of its own.
//!
//! - Checks that failed send the task back (`repair`, T22) with the redacted tail of each log,
//!   up to `max_repair_rounds` or the same failure twice (T25); the round history is read from
//!   the events ([`repair`]), never kept in memory.
//!
//! The planner of #145 (`PhasePlanner`, `PlannedExit`) only plans PR/CI transitions; repair and
//! stop decisions of `TaskService` never use its in-memory history.

mod ci_exits;
pub mod ci_phase;
mod ci_view;
mod ci_watcher;
mod denial;
pub mod event_append;
mod phase_exit;
pub mod phase_plan;
pub mod pr_ci_flow;
pub mod pr_phase;
pub mod projection;
pub mod prompts;
mod repair;
mod review;
pub mod review_events;
mod review_exits;
mod review_view;
mod scheduler;
pub mod stop;
pub mod store_sink;
pub mod turn_text;
pub mod verdict;
mod verify;

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use agentdock_acp::AdapterConfig;
use agentdock_core::payload::common::Failure;
use agentdock_core::payload::task::{AutoResumePolicy, TaskStateChangedPayload};
use agentdock_core::payload::TaskCreatedPayload;
use agentdock_core::redact::{Redactor, REDACTION_POLICY_VERSION};
use agentdock_core::{
    Actor, ActorKind, AdapterId, EventBody, EventEnvelope, InterruptionReason, ProjectId,
    Redaction, ResumePhase, SessionId, SessionState, TaskId, TaskState, TaskTrigger, Timestamp,
};
use agentdock_integrations::worktree::WorktreeManager;
use agentdock_store::{ArtifactStore, NewEvent, Store, TaskRow, Tx};
use tokio::sync::{watch, Notify, OwnedMutexGuard};

use crate::approvals::ApprovalService;
use crate::checks::CheckService;
use crate::publish::PublishService;
use crate::publish_pr::publish_basis;
use crate::session_runtime::{PromptOrigin, SeenPrompts, SessionConfig, SessionRuntime};
use crate::trust_gate::TrustGate;
use crate::{DispatchRefusal, OrchestratorError};

pub use ci_phase::{
    diff_ci_checks, next_poll_delay, read_ci_snapshot, wants_repair, CiDecision, CiEventPlan,
    CiFlowState, CiObservation, CiStatus, KnownCheck, CI_POLL, CI_POLL_MAX,
};
pub use ci_view::{OpenOperation, PrCiStatusView, RecordedPr};
pub use ci_watcher::CiWatchState;
pub use event_append::{
    batch_for_accept_result, batch_for_ci_integration, batch_for_phase_outcome,
    batch_for_publish_outcome, execute_batch, AdapterError, AppendBatch, AppendDisposition,
    AppendExecution, EventAppendContext, EventAppendSink, NoEventReason,
};
pub use phase_plan::{
    CiObservationKind, PhaseError, PhaseOutcome, PhasePlan, PhasePlanner, PlannedExit, StayReason,
};
pub use pr_ci_flow::{CiIntegrationOutcome, PrCiFlow, PublishOutcome};
pub use pr_phase::{publish_gate, read_pr_for_publish, PublishBlocker, PublishEvidence};
pub use projection::{
    accept_event, accept_refusal, project_phase, ActionActor, ActionReason, ActionView,
    CiCheckView, PhaseActions, PhaseInputs, PhaseView, PrCiPhaseView,
};
pub use review_view::{
    FindingView, FindingsView, ReviewFailure, ReviewFailureCode, ReviewerStatus, VerdictView,
};
pub use stop::{stop_reason, RepairStopReason, Round};
pub use store_sink::{ci_round, known_ci_checks, StoreSink};
pub use verify::{hidden_in_path, VerifyHold, HOLD_FILES_MAX, WORKTREE_CHANGED_AFTER_CHECKS};

/// Longest objective and user prompt, in characters (§1 "Create").
pub const MAX_OBJECTIVE_CHARS: usize = 20_000;

/// An objective or a prompt: 1..=[`MAX_OBJECTIVE_CHARS`] characters, not only whitespace.
fn valid_text(text: &str) -> bool {
    text.chars().count() <= MAX_OBJECTIVE_CHARS && !text.trim().is_empty()
}

/// User settings of the scheduler and the repair loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskSettings {
    /// Tasks in `preparing` … `ci` at once: 1..=4, default 2.
    pub max_parallel_tasks: u8,
    /// Repair rounds before a task fails: 1..=10, default 3.
    pub max_repair_rounds: u8,
}

impl Default for TaskSettings {
    fn default() -> Self {
        Self {
            max_parallel_tasks: 2,
            max_repair_rounds: 3,
        }
    }
}

impl TaskSettings {
    /// Values outside the allowed ranges are clamped into them.
    pub fn clamped(self) -> Self {
        Self {
            max_parallel_tasks: self.max_parallel_tasks.clamp(1, 4),
            max_repair_rounds: self.max_repair_rounds.clamp(1, 10),
        }
    }
}

pub struct NewTask {
    pub project_id: ProjectId,
    pub objective: String,
    pub adapter_id: AdapterId,
    pub issue: Option<agentdock_integrations::github::read::IssueRow>,
}

#[derive(Debug, thiserror::Error)]
pub enum TaskError {
    /// The transition table (through the store's projector) or the current state refused it.
    #[error("transition not allowed: {0}")]
    Transition(String),
    #[error("task not found")]
    NotFound,
    #[error("objective must be 1..=20000 characters")]
    BadObjective,
    /// `create`: the project is not registered, or was removed.
    #[error("the project is not available")]
    ProjectUnavailable,
    /// `create`, `resume`, `retry`: the adapter is not configured.
    #[error("the adapter is not configured")]
    AdapterUnavailable,
    /// `create`, `resume`, `retry`: the adapter's entry breaks a launch rule (P3-12).
    #[error("this agent's settings are not allowed")]
    AdapterNotAllowed,
    /// `create`, `resume`, `retry`: the user has not confirmed the adapter's current terms (P3-12).
    #[error("the terms and risks of this agent are not confirmed")]
    AdapterTermsUnconfirmed,
    /// `implementation_done`: the worktree has changes and no (or a blank) commit message.
    #[error("the worktree has changes; a commit message is required")]
    CommitMessageRequired,
    /// `implementation_done`: the commit was made, but the worktree still has changes (files
    /// written after it, or ones git does not commit).
    #[error("the worktree still has changes after the commit")]
    CommittedStillDirty,
    /// A check run of the task is already in progress (one run per task).
    #[error("checks of this task are already running")]
    ChecksRunning,
    /// `rerun_checks`: the worktree has changes (or the checks passed on a commit that is no
    /// longer HEAD). The reason is `TaskService::verify_hold`.
    #[error("the worktree changed after the checks; remove, ignore or commit the changes, then run the checks again")]
    WorktreeChangedAfterChecks,
    /// `accept_without_pr` (P8-3c): the acknowledged items are not the task's current unverified
    /// acceptance items (as sets). `ids` are the current ones; nothing was written.
    #[error("the unverified acceptance items changed")]
    UnverifiedItems { ids: Vec<String> },
    /// A review command (P8-3b) while a reviewer session of the task is open. `close_failed`:
    /// no review round is in flight, but a review session is still open because its shutdown
    /// failed; only pause or cancel close it.
    #[error("the reviewer is still running")]
    ReviewerRunning { close_failed: bool },
    /// `review_proceed_to_pr` (P8-3b): the latest round has no `mergeable` verdict about the
    /// tested commit in this stay in `review` (blocking, unparseable, older, or none).
    #[error("no current review verdict allows a PR")]
    NoMergeableVerdict,
    /// `review_proceed_to_pr` (P8-4): the tested commit is one this task already pushed. `push`
    /// would answer `AlreadyDone`, so the new PR round would never have a push of its own and T34
    /// would stay out of reach.
    #[error("this commit was already pushed; a new pull request round needs a new commit")]
    CommitAlreadyPushed,
    /// An operation of the task is not reconciled (P8-4). `resume` into `pr` or `ci`: T07 and T08
    /// would be refused after the relaunch and the task would fail, where T47 is refused too.
    /// `fail_pr`: the task would be in `failed` with the same dead end. `accept_ci`: T39 needs it.
    #[error("an operation of this task has an unknown outcome")]
    OperationUnreconciled,
    /// `accept_ci` (P8-4): GitHub, read for this command, or the checks recorded in this stay in
    /// `ci` are not all green.
    #[error("CI does not allow completing the task now")]
    CiNotAccepted { reason: ActionReason },
    #[error("a started operation cannot be interrupted")]
    Uninterruptible,
    /// `stop_turn`: the task's coding session is not running a turn.
    #[error("the agent is not running a turn")]
    NoLiveTurn,
    #[error(transparent)]
    Worktree(#[from] agentdock_integrations::worktree::WorktreeError),
    #[error(transparent)]
    Session(#[from] OrchestratorError),
    #[error(transparent)]
    Checks(#[from] crate::checks::CheckServiceError),
    #[error(transparent)]
    Publish(#[from] crate::publish::PublishError),
    #[error(transparent)]
    Store(#[from] agentdock_store::Error),
    /// `cancel_open_for_task` failed (H0 step 2): nothing of the task transition was written.
    #[error(transparent)]
    Approval(#[from] crate::approvals::ApprovalError),
    /// Never `GuardError::Uninterruptible`: that one is [`TaskError::Uninterruptible`].
    #[error(transparent)]
    Guard(crate::guarded::GuardError),
}

impl From<DispatchRefusal> for TaskError {
    fn from(refusal: DispatchRefusal) -> Self {
        match refusal {
            DispatchRefusal::AdapterNotAllowed => TaskError::AdapterNotAllowed,
            DispatchRefusal::TermsUnconfirmed => TaskError::AdapterTermsUnconfirmed,
        }
    }
}

impl From<crate::guarded::GuardError> for TaskError {
    fn from(e: crate::guarded::GuardError) -> Self {
        match e {
            crate::guarded::GuardError::Uninterruptible => TaskError::Uninterruptible,
            other => TaskError::Guard(other),
        }
    }
}

/// One list generates the enum, `ALL` and `as_str`, so no code can be missing from `ALL`.
macro_rules! task_failure_codes {
    ($($variant:ident => $code:literal),+ $(,)?) => {
        /// Every `Failure.code` this service writes with `→ failed`. The contract fixes only the
        /// shape of a code, so this enum is the authority: the UI mirrors `ALL` through the IPC
        /// fixture `task_view.json` (`failure_codes`).
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum TaskFailureCode {
            $($variant),+
        }

        impl TaskFailureCode {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $code),+
                }
            }
        }
    };
}

task_failure_codes! {
    // Not registered, or removed. A registered project without services has its own codes.
    ProjectUnavailable => "project_unavailable",
    GitUnavailable => "git_unavailable",
    RepositoryUnavailable => "repository_unavailable",
    Worktree => "worktree",
    // Windows refused a symbolic link while Git checked out the new worktree (P5-5).
    WorktreeSymlinkNotPermitted => "worktree_symlink_not_permitted",
    AdapterUnavailable => "adapter_unavailable",
    LaunchFailed => "launch_failed",
    // The agent refused the launch with ACP `auth_required`: the user has to sign in first.
    AuthRequired => "auth_required",
    PreparationFailed => "preparation_failed",
    ResumeRefused => "resume_refused",
    RepairLimit => "repair_limit",
    AbandonedByUser => "abandoned_by_user",
    // T36, only on the user's command (`fail_pr`).
    OperationFailed => "operation_failed",
}

/// A `Failure` whose message is redacted and bounded, with the redaction rules that fired on it
/// (stored with the event).
#[derive(Debug, Clone)]
pub(crate) struct TaskFailure {
    pub(crate) failure: Failure,
    pub(crate) rules: Vec<String>,
}

/// What `phase_exit` writes as the task transition and which session outcome it passes
/// (P4-3 §5A row H8).
#[derive(Debug, Clone)]
pub(crate) enum PhaseExit {
    Cancel,
    Pause,
    /// `launch`: the preparation that failed; `Some` → nothing happens unless that preparation
    /// is still the task's current one (an older preparation never ends a newer run).
    Fail {
        failure: TaskFailure,
        launch: Option<u64>,
    },
    /// T39 (P8-4) only; never T29, never carries an acknowledgement.
    Complete,
    /// T29; `Some` exactly when unverified items were acknowledged (P2-8c).
    AcceptWithoutPr(Option<agentdock_core::payload::task::AcceptanceAck>),
    /// T45 with `Failure{code: "abandoned_by_user"}`.
    Abandon,
    /// A pause AgentDock imposes for safety (P2-8b reasons `workspace_trust_required`,
    /// `denial_limit_reached`; `auth_required` with a [`DispatchRefusal`], whose code becomes
    /// `Interruption.detail`): the steps and session outcome (`abandoned`) of `Pause`, but actor
    /// `orchestrator` and no auto-resume. `expected` = the task state the caller saw when it
    /// decided (possibly outside the lock): a task no longer in `expected` is left alone. `launch`
    /// as for `Fail`.
    SafetyPause {
        reason: InterruptionReason,
        expected: TaskState,
        launch: Option<u64>,
        refusal: Option<DispatchRefusal>,
    },
}

/// An async test hook (awaited at its pause point).
#[doc(hidden)]
pub type TestHookFn = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// A test hook that sees each launch's config.
#[doc(hidden)]
pub type LaunchHookFn = Arc<dyn Fn(&SessionConfig) + Send + Sync>;
/// A test hook that may change each launch's config.
#[doc(hidden)]
pub type EditLaunchFn = Arc<dyn Fn(&mut SessionConfig) + Send + Sync>;

/// Test-only pause points. Every field is `None` in the product, where each point is a no-op.
/// Set only through [`TaskService::with_test_hooks`] (callers: files under
/// `crates/agentdock-orchestrator/tests/` only).
#[doc(hidden)]
#[derive(Default, Clone)]
pub struct TaskTestHooks {
    /// P8-3b step 2: awaited after the reviewer's `prompt` returned and before `lock_task`.
    pub review_turn_before_lock: Option<Arc<Notify>>,
    /// P8-3b step 2: `notify_one` right after step 2 released the task lock.
    pub review_turn_after_unlock: Option<Arc<Notify>>,
    /// Unexpected-close watcher: awaited after `unexpected_close()` fired and before `lock_task`.
    pub watcher_before_lock: Option<Arc<Notify>>,
    /// Every launch: called with the `SessionConfig` the service built, right before
    /// `SessionRuntime::launch` (and before `edit_launch`).
    pub on_launch: Option<LaunchHookFn>,
    /// Every launch, after `on_launch`: may change the config (pick a mock scenario, shorten
    /// timeouts).
    pub edit_launch: Option<EditLaunchFn>,
    /// Awaited right before `TrustGate::check_before_launch` (hold the trust check).
    pub before_trust_check: Option<TestHookFn>,
    /// Awaited after `launch` returned `Ok` and before the launch path re-takes the task lock.
    pub after_launch_ok: Option<TestHookFn>,
    /// Awaited after the base checkpoint and before the earlier run's sessions are closed.
    pub before_close_sessions: Option<TestHookFn>,
    /// Awaited when a preparation has ended (its launch unregistered, any failure recorded).
    pub after_prepare: Option<TestHookFn>,
    /// Awaited in `phase_exit` after step 0 chose the transition and before step 1.
    pub phase_exit_after_plan: Option<TestHookFn>,
    /// Awaited after a check run's `run_all` returned and before its result takes the task lock.
    pub verify_before_lock: Option<TestHookFn>,
    /// Awaited in `implementation_done`, under the task lock, right before T13 is written.
    pub done_before_t13: Option<TestHookFn>,
    /// Awaited under the task lock at the start of `start_review_locked`, before the round is
    /// registered (the window L4 closes: a command that takes the lock meanwhile waits).
    pub review_before_register: Option<TestHookFn>,
    /// Asked before each `SessionRuntime::shutdown` of a task's session; `true` skips it and the
    /// shutdown counts as failed (logged, the session stays open), as when a real one fails.
    pub skip_shutdown: Option<ShutdownHookFn>,
    /// Asked at each [`ReviewFault`] point of a review round; `true` makes that step fail.
    pub review_fault: Option<ReviewFaultFn>,
    /// Replaces the time limit of a reviewer's turn (`review::REVIEWER_TURN_TIMEOUT`).
    pub review_turn_timeout: Option<std::time::Duration>,
    /// Awaited when `ensure_implementation_session` returns, whatever it found or did.
    pub ensure_ended: Option<TestHookFn>,
    /// Awaited when `ensure_implementation_session` starts, before it takes any lock.
    pub before_ensure: Option<TestHookFn>,
    /// Awaited in `coding_turn`, between its look at the waiting prompts and at the session state.
    pub coding_turn_between_reads: Option<TestHookFn>,
    /// Awaited in `stop_turn`, between its lookup and the withdrawal or cancel.
    pub stop_turn_after_lookup: Option<TestHookFn>,
    /// Awaited in `hand_over` right after it released the task lock, before the opening prompt is
    /// written.
    pub after_hand_over_unlock: Option<TestHookFn>,
    /// Replaces [`CI_POLL`]; the back-off keeps its factors.
    pub ci_poll: Option<std::time::Duration>,
    /// Awaited when a refusal is handled (`denial.rs`), before it takes the task lock.
    pub refusal_before_lock: Option<TestHookFn>,
    /// Awaited under the task lock before each attempt to pause at the denial limit, between the
    /// reading of the task state and `phase_exit_locked`.
    pub refusal_before_pause: Option<TestHookFn>,
    /// Awaited when a refusal has been handled, whatever it found or did.
    pub refusal_ended: Option<TestHookFn>,
}

/// Where a shutdown is about to run (the argument of [`TaskTestHooks::skip_shutdown`]).
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShutdownSite {
    /// H0 step 4 (`close_open_sessions`).
    PhaseExit,
    /// P8-3b step 3 / 4: after the reviewer's verdict was recorded.
    AfterVerdict,
    /// P8-3b step 2 (b): a reviewer that is no longer the task's current one.
    Stale,
}

/// The steps of a review round that a test can make fail (the store errors they stand for cannot
/// be provoked from outside).
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewFault {
    /// Re-reading the task after `launch` returned `Ok`.
    RowAfterLaunch,
    /// Step 2's reading of the stored facts.
    Facts,
    /// Step 3's verdict transaction.
    RecordVerdict,
    /// The brief's changed-file list.
    ChangeSet,
    /// The preparation before the launch.
    Prepare,
}

/// A test hook that may make one step of a review round fail.
#[doc(hidden)]
pub type ReviewFaultFn = Arc<dyn Fn(ReviewFault) -> bool + Send + Sync>;

/// A test hook that may veto one shutdown.
#[doc(hidden)]
pub type ShutdownHookFn = Arc<dyn Fn(ShutdownSite, &SessionId) -> bool + Send + Sync>;

/// Proof that the caller holds the task lock (§5A rule 6). Not `Clone`; dropping it releases
/// the lock.
pub(crate) struct TaskGuard {
    task: TaskId,
    _guard: OwnedMutexGuard<()>,
}

/// The per-repository services of a project (main keeps one `WorktreeManager` per repository:
/// its root and source scope belong to that repository).
pub struct ProjectServices {
    /// The repository (a path inside an approved source root) the task worktrees come from.
    pub repo: String,
    pub worktrees: Arc<WorktreeManager>,
    /// Reads the worktree's HEAD and changes before T13.
    pub git: agentdock_integrations::git::Git,
    pub checks: CheckService,
    pub publish: Arc<PublishService>,
}

/// Why a project has no services. `detail` is AgentDock's own text (it may quote a path); a task
/// failure redacts it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectUnavailable {
    /// Unknown, or removed from the registry.
    NotRegistered,
    /// Registered, but no usable Git was found.
    Git { detail: String },
    /// Registered, but its repository cannot be used (moved, on a missing drive, ...).
    Repository { detail: String },
    /// Registered (or the registry could not be read) and the reason is not known.
    NotReady,
}

impl From<ProjectUnavailable> for TaskError {
    fn from(_: ProjectUnavailable) -> Self {
        Self::ProjectUnavailable
    }
}

/// The project → services mapping is owned by the app.
pub type ProjectLookup =
    Arc<dyn Fn(&ProjectId) -> Result<Arc<ProjectServices>, ProjectUnavailable> + Send + Sync>;
/// Adapter id → its configuration (`None`: not configured, or the configuration cannot be read).
/// Already validated by the caller.
pub type AdapterLookup = Arc<dyn Fn(&AdapterId) -> Option<AdapterConfig> + Send + Sync>;

/// Everything a [`TaskService`] uses.
pub struct TaskDeps {
    pub store: Arc<Store>,
    pub artifacts: Arc<ArtifactStore>,
    pub approvals: Arc<ApprovalService>,
    pub trust: Arc<TrustGate>,
    pub projects: ProjectLookup,
    pub adapters: AdapterLookup,
    /// The app's redactor (known secrets, home directories): what leaves for an agent as a
    /// repair prompt is redacted with it, the same one the stored logs were redacted with. P8-3b
    /// writes a verdict through it plus the adapter's known secrets.
    pub redactor: Arc<Redactor>,
}

/// What `create` was given, kept for this process.
#[derive(Debug, Clone)]
pub(crate) struct TaskMeta {
    pub(crate) adapter: AdapterId,
    pub(crate) issue_title: Option<String>,
}

/// One task's launch in flight: its generation and the abort sender (§5A rule 6, row H7).
type LaunchAbort = (u64, watch::Sender<bool>);

pub(crate) struct Inner {
    pub(crate) deps: TaskDeps,
    pub(crate) settings: TaskSettings,
    pub(crate) sessions: Mutex<HashMap<SessionId, Arc<SessionRuntime>>>,
    task_locks: Mutex<HashMap<TaskId, Arc<tokio::sync::Mutex<()>>>>,
    /// Held by a preparation from the moment it closes the earlier run's sessions to its end, so
    /// a newer preparation of the task closes, supersedes and launches only after the older one
    /// has let go of its session (review #169 B1).
    pub(crate) prep_locks: Mutex<HashMap<TaskId, Arc<tokio::sync::Mutex<()>>>>,
    pub(crate) launch_aborts: Mutex<HashMap<TaskId, LaunchAbort>>,
    pub(crate) launch_generation: AtomicU64,
    /// The check run in progress per task (`verify`): one at a time, cancelled by phase exits.
    pub(crate) check_runs: Mutex<HashMap<TaskId, verify::CheckRun>>,
    /// Why a `verifying` task whose checks passed stays there, with the verifying round it
    /// belongs to (`verify_hold`).
    pub(crate) verify_holds: Mutex<HashMap<TaskId, (i64, verify::VerifyHold)>>,
    /// The task's review round from the reviewer launch until its turn is handled (P8-3b). Written
    /// and removed only under the task lock (`review.rs`).
    pub(crate) reviews_in_flight: Mutex<HashMap<TaskId, review::ReviewInFlight>>,
    /// Why the task's last review round ended without a usable verdict. Written and removed only
    /// under the task lock (`review_view.rs`).
    pub(crate) review_failures: Mutex<HashMap<TaskId, review_view::ReviewFailure>>,
    /// What the task's last `publish_gate` found, with the PR round (`pr_round_start_seq`) it
    /// was found in; no entry after one that passed (`pr_phase.rs`).
    pub(crate) publish_blockers: Mutex<HashMap<TaskId, (i64, Vec<PublishBlocker>)>>,
    /// The CI watch of each task in `ci` (`ci_watcher.rs`).
    pub(crate) ci_watches: Mutex<HashMap<TaskId, Arc<ci_watcher::CiWatch>>>,
    /// What the user chose at creation, kept for this process. After a restart the adapter comes
    /// from `task.created`, else (an event written before it carried one) from the task's latest
    /// session (`scheduler::adapter_of`); the issue title is not known.
    pub(crate) meta: Mutex<HashMap<TaskId, TaskMeta>>,
    /// Serializes `tick`, so two ticks never fill the same free slot.
    pub(crate) tick_lock: tokio::sync::Mutex<()>,
    /// `hold_scheduling` … `release_scheduling`: `tick` schedules nothing (review #189).
    pub(crate) scheduling_held: AtomicBool,
    pub(crate) hooks: TaskTestHooks,
}

/// Runs tasks through their local phases. Cheap to clone (one `Arc`).
#[derive(Clone)]
pub struct TaskService {
    pub(crate) inner: Arc<Inner>,
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, TaskError> + Send + 'static,
) -> Result<T, TaskError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| TaskError::Session(OrchestratorError::Internal(e.to_string())))?
}

/// The task states the scheduler counts against `max_parallel_tasks` (`preparing` … `ci`).
pub(crate) fn is_active(state: TaskState) -> bool {
    matches!(
        state,
        TaskState::Preparing
            | TaskState::Running
            | TaskState::AwaitingApproval
            | TaskState::Verifying
            | TaskState::Review
            | TaskState::Pr
            | TaskState::Ci
    )
}

/// A plain `task.state_changed` payload; callers set the extra fields.
pub(crate) fn change(
    from: TaskState,
    to: TaskState,
    trigger: TaskTrigger,
) -> TaskStateChangedPayload {
    TaskStateChangedPayload {
        from,
        to,
        trigger,
        resume_phase: None,
        return_state: None,
        approval_id: None,
        interruption: None,
        failure: None,
        checkpoint_id: None,
        acceptance_ack: None,
    }
}

/// Appends one task event (no session) with the given actor. `adapter` is the actor id of an
/// `adapter` actor.
pub(crate) fn append_task_event(
    tx: &mut Tx<'_>,
    store: &Store,
    ids: (&ProjectId, &TaskId),
    actor: ActorKind,
    adapter: Option<&AdapterId>,
    body: EventBody,
) -> agentdock_store::Result<()> {
    append_ruled(tx, store, ids, (actor, adapter), body, vec![])
}

/// [`append_task_event`] with the redaction rules that fired on the payload's text.
fn append_ruled(
    tx: &mut Tx<'_>,
    store: &Store,
    (project, task): (&ProjectId, &TaskId),
    (actor, adapter): (ActorKind, Option<&AdapterId>),
    body: EventBody,
    applied_rules: Vec<String>,
) -> agentdock_store::Result<()> {
    let id = match actor {
        ActorKind::Adapter => adapter.map(|a| a.as_str().to_owned()),
        _ => None,
    };
    let now = Timestamp::now();
    let envelope = EventEnvelope::new_live(
        store.authority().clone(),
        Some(project.clone()),
        Some(task.clone()),
        None,
        Actor { kind: actor, id },
        &body,
        Redaction {
            policy_version: REDACTION_POLICY_VERSION,
            applied_rules,
        },
        now,
        now,
    );
    tx.append(NewEvent { envelope })?;
    Ok(())
}

/// The single transition helper (§5 step 2): re-reads the task inside `tx`, refuses when it is
/// no longer in `p.from`, and appends `task.state_changed` with `actor`. The store's projector
/// checks the rule (actor, trigger, conditions) with the facts of this same transaction and
/// rolls the whole transaction back on refusal.
pub(crate) fn transition(
    tx: &mut Tx<'_>,
    store: &Store,
    task: &TaskId,
    p: TaskStateChangedPayload,
    actor: ActorKind,
    adapter: Option<&AdapterId>,
) -> Result<(), TaskError> {
    transition_with_rules(tx, store, task, p, (actor, adapter), vec![])
}

/// [`transition`] whose payload carries redacted text: `rules` are stored with the event.
pub(crate) fn transition_with_rules(
    tx: &mut Tx<'_>,
    store: &Store,
    task: &TaskId,
    p: TaskStateChangedPayload,
    (actor, adapter): (ActorKind, Option<&AdapterId>),
    rules: Vec<String>,
) -> Result<(), TaskError> {
    let row = tx.task(task)?.ok_or(TaskError::NotFound)?;
    if row.state != p.from {
        return Err(TaskError::Transition(format!(
            "task is {}, not {}",
            row.state.as_str(),
            p.from.as_str()
        )));
    }
    let (from, to) = (p.from, p.to);
    append_ruled(
        tx,
        store,
        (&row.project_id, &row.id),
        (actor, adapter),
        EventBody::TaskStateChanged(p),
        rules,
    )
    .map_err(|e| match e {
        agentdock_store::Error::Rejected(reason) => {
            TaskError::Transition(format!("{} -> {}: {reason}", from.as_str(), to.as_str()))
        }
        other => TaskError::Store(other),
    })
}

/// Runs `f` in one store transaction; an `Err` from `f` rolls back everything it appended.
pub(crate) fn run_tx<T>(
    store: &Store,
    f: impl FnOnce(&mut Tx<'_>) -> Result<T, TaskError>,
) -> Result<T, TaskError> {
    let mut failed = None;
    let out = store.transact(|tx| match f(tx) {
        Ok(v) => Ok(v),
        Err(e) => {
            failed = Some(e);
            Err(agentdock_store::Error::Rejected("rolled back".into()))
        }
    });
    match (out, failed) {
        (Ok(v), _) => Ok(v),
        (Err(_), Some(e)) => Err(e),
        (Err(e), None) => Err(TaskError::Store(e)),
    }
}

impl TaskService {
    pub fn new(deps: TaskDeps, settings: TaskSettings) -> Self {
        Self {
            inner: Arc::new(Inner {
                deps,
                settings: settings.clamped(),
                sessions: Mutex::new(HashMap::new()),
                task_locks: Mutex::new(HashMap::new()),
                prep_locks: Mutex::new(HashMap::new()),
                launch_aborts: Mutex::new(HashMap::new()),
                launch_generation: AtomicU64::new(0),
                check_runs: Mutex::new(HashMap::new()),
                verify_holds: Mutex::new(HashMap::new()),
                reviews_in_flight: Mutex::new(HashMap::new()),
                review_failures: Mutex::new(HashMap::new()),
                publish_blockers: Mutex::new(HashMap::new()),
                ci_watches: Mutex::new(HashMap::new()),
                meta: Mutex::new(HashMap::new()),
                tick_lock: tokio::sync::Mutex::new(()),
                scheduling_held: AtomicBool::new(false),
                hooks: TaskTestHooks::default(),
            }),
        }
    }

    /// Tests only. Has no effect once the service has been cloned.
    #[doc(hidden)]
    #[must_use]
    pub fn with_test_hooks(mut self, hooks: TaskTestHooks) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.hooks = hooks;
        }
        self
    }

    pub fn settings(&self) -> TaskSettings {
        self.inner.settings
    }

    /// `create`'s checks that need no project: the objective (1..=[`MAX_OBJECTIVE_CHARS`]
    /// characters, not only whitespace), then the adapter. The IPC layer runs them before it
    /// builds the project's services, so their codes come first.
    pub fn validate(&self, t: &NewTask) -> Result<(), TaskError> {
        if !valid_text(&t.objective) {
            return Err(TaskError::BadObjective);
        }
        self.dispatch_allowed(&t.adapter_id).map(drop)
    }

    /// T01 (user): validates, plans the worktree (no Git write) and appends
    /// `task.created{state: queued, branch, worktree_path, issue_url}`. Then asks the scheduler.
    pub async fn create(&self, t: NewTask) -> Result<TaskId, TaskError> {
        self.validate(&t)?;
        let project = (self.inner.deps.projects)(&t.project_id)?;
        let task = TaskId::generate();
        let plan = project.worktrees.plan(&project.repo, &task).await?;
        let issue_url = t
            .issue
            .as_ref()
            .map(|i| i.url.clone())
            .filter(|u| !u.is_empty());
        let body = EventBody::TaskCreated(TaskCreatedPayload {
            objective: t.objective,
            state: TaskState::Queued,
            issue_url,
            branch: Some(plan.branch.clone()),
            worktree_path: Some(plan.path.to_string_lossy().into_owned()),
            adapter_id: Some(t.adapter_id.clone()),
            auto_resume_policy: AutoResumePolicy {
                on_quota_reset: false,
                on_rate_limit: false,
            },
        });
        let (store, id, project_id) = (
            Arc::clone(&self.inner.deps.store),
            task.clone(),
            t.project_id.clone(),
        );
        blocking(move || {
            Ok(store.transact(|tx| {
                append_task_event(tx, &store, (&project_id, &id), ActorKind::User, None, body)
            })?)
        })
        .await?;
        lock(&self.inner.meta).insert(
            task.clone(),
            TaskMeta {
                adapter: t.adapter_id,
                issue_title: t.issue.map(|i| i.title),
            },
        );
        self.kick();
        Ok(task)
    }

    /// A user prompt to the task's live implementation session (`origin: user`). Returns once
    /// the prompt was handed over; the turn runs in the background.
    pub async fn prompt(&self, task: &TaskId, text: &str) -> Result<(), TaskError> {
        if !valid_text(text) {
            return Err(TaskError::BadObjective);
        }
        // Under the task lock, so a prompt never lands between `implementation_done`'s read of
        // the worktree and its T13 (the `verifying` checkpoint records `dirty: false`). The turn
        // may start after the lock is released; `implementation_done` refuses while it waits.
        let _guard = self.lock_task(task).await;
        self.prompt_locked(task, text).await
    }

    /// Tests only: `prompt` without the task lock, to put a request of the agent into a window
    /// where a phase exit holds the lock (`cancel_overtaken_by_permission_request_*`); the
    /// agent's own requests never take the task lock either.
    #[doc(hidden)]
    pub async fn prompt_without_task_lock(
        &self,
        task: &TaskId,
        text: &str,
    ) -> Result<(), TaskError> {
        self.prompt_locked(task, text).await
    }

    async fn prompt_locked(&self, task: &TaskId, text: &str) -> Result<(), TaskError> {
        let row = self.row(task).await?;
        if row.state != TaskState::Running {
            return Err(TaskError::Transition(format!(
                "task is {}, prompts need running",
                row.state.as_str()
            )));
        }
        let turn = self.coding_turn(task).await?;
        let Some(CodingTurn {
            rt,
            waiting,
            state: SessionState::Idle,
            ..
        }) = turn
        else {
            return Err(TaskError::Session(OrchestratorError::NotIdle(
                turn.map_or(SessionState::Closed, |t| t.state),
            )));
        };
        let rt = rt.ok_or(TaskError::Session(OrchestratorError::Closed))?;
        if waiting {
            return Err(prompt_is_waiting());
        }
        let text = text.to_owned();
        let waiting = rt.announce_prompt();
        tokio::spawn(async move {
            let turn = rt.prompt_announced(&text, PromptOrigin::User, waiting);
            if let Err(e) = turn.await {
                tracing::warn!(session_id = %rt.session_id().as_str(), error = %e, "user prompt ended with an error");
            }
        });
        Ok(())
    }

    /// P8-6a: cancels only the current turn of the task's live coding session (`primary` or
    /// `repair`, session `active` or `awaiting_permission`; ACP `session/cancel`, a pending
    /// approval is cancelled by P4-3 §5A row C2). The task keeps its state (`awaiting_approval`
    /// returns to `running` through that row's T17), no session is closed and no process ends.
    /// A prompt whose turn has not started (the session waits for the agent's `default` mode)
    /// is withdrawn: it is never sent.
    ///
    /// The task lock covers only the lookup: `cancel` runs after it is released, so a
    /// concurrent pause or cancel (which holds the lock while it closes the session) cannot wait
    /// on this call. A turn that ended between the lookup and `cancel` makes `cancel` a no-op
    /// (it sends nothing unless the session is still `active` / `awaiting_permission`).
    /// `NoLiveTurn` when no turn is running and no prompt waits at the lookup.
    pub async fn stop_turn(&self, task: &TaskId) -> Result<(), TaskError> {
        let guard = self.lock_task(task).await;
        let row = self.row(task).await?;
        if !matches!(row.state, TaskState::Running | TaskState::AwaitingApproval) {
            return Err(TaskError::NoLiveTurn);
        }
        let turn = self.coding_turn(task).await?.ok_or(TaskError::NoLiveTurn)?;
        drop(guard);
        let rt = turn.rt.ok_or(TaskError::NoLiveTurn)?;
        if let Some(hook) = &self.inner.hooks.stop_turn_after_lookup {
            hook().await;
        }
        let running = matches!(
            turn.state,
            SessionState::Active | SessionState::AwaitingPermission
        );
        if !turn.waiting && !running {
            return Err(TaskError::NoLiveTurn);
        }
        // Nothing left to withdraw: the prompt seen at the lookup has started its turn since.
        let started = turn.waiting && !rt.withdraw_waiting().await?;
        if running || started {
            rt.cancel().await?;
        } else {
            // Another prompt was withdrawn: one seen at the lookup may still have started.
            rt.cancel_started(&turn.seen).await?;
        }
        Ok(())
    }

    fn session_runtime(&self, session: &SessionId) -> Option<Arc<SessionRuntime>> {
        lock(&self.inner.sessions).get(session).cloned()
    }

    /// Whether a prompt was handed to `session` whose turn has not started; `stop_turn`
    /// withdraws it.
    #[must_use]
    pub fn prompt_waiting(&self, session: &SessionId) -> bool {
        self.session_runtime(session)
            .is_some_and(|rt| rt.prompt_waiting())
    }

    /// `interrupted{user_paused}` (T09 by orchestrator from `preparing`, else by user).
    pub async fn pause(&self, task: &TaskId) -> Result<(), TaskError> {
        self.phase_exit(task, PhaseExit::Pause).await
    }

    /// T03 … T43 by state; T46 when `interrupted` (user).
    pub async fn cancel(&self, task: &TaskId) -> Result<(), TaskError> {
        self.phase_exit(task, PhaseExit::Cancel).await
    }

    /// T45 (user): `interrupted → failed`, sessions closed with `abandoned`.
    pub async fn abandon(&self, task: &TaskId) -> Result<(), TaskError> {
        self.phase_exit(task, PhaseExit::Abandon).await
    }

    /// T44 (user) with `resume_phase` = `interruption.phase`, then normal scheduling. Refused with
    /// nothing written when the task's adapter may not be dispatched to, and into `pr` or `ci` with
    /// `OperationUnreconciled` until every operation is reconciled.
    pub async fn resume(&self, task: &TaskId) -> Result<(), TaskError> {
        let guard = self.lock_task(task).await;
        self.recorded_adapter_allowed(task, TaskState::Interrupted)
            .await?;
        let store = Arc::clone(&self.inner.deps.store);
        let id = guard.task.clone();
        blocking(move || {
            run_tx(&store, |tx| {
                let row = tx.task(&id)?.ok_or(TaskError::NotFound)?;
                let Some(interruption) = row
                    .interruption
                    .filter(|_| row.state == TaskState::Interrupted)
                else {
                    return Err(TaskError::Transition(format!(
                        "task is {}, resume needs interrupted",
                        row.state.as_str()
                    )));
                };
                if matches!(interruption.phase, ResumePhase::Pr | ResumePhase::Ci)
                    && !publish_basis(tx, &id)?.open.is_empty()
                {
                    return Err(TaskError::OperationUnreconciled);
                }
                let mut p = change(
                    TaskState::Interrupted,
                    TaskState::Queued,
                    TaskTrigger::ResumeRequested,
                );
                p.resume_phase = Some(interruption.phase);
                transition(tx, &store, &id, p, ActorKind::User, None)
            })
        })
        .await?;
        drop(guard);
        self.kick();
        Ok(())
    }

    /// T47 (user): `failed → queued`; the task restarts from `running` in the same worktree.
    /// Refused like [`TaskService::resume`].
    pub async fn retry(&self, task: &TaskId) -> Result<(), TaskError> {
        let guard = self.lock_task(task).await;
        self.recorded_adapter_allowed(task, TaskState::Failed)
            .await?;
        let store = Arc::clone(&self.inner.deps.store);
        let id = guard.task.clone();
        blocking(move || {
            run_tx(&store, |tx| {
                let p = change(
                    TaskState::Failed,
                    TaskState::Queued,
                    TaskTrigger::RetryRequested,
                );
                transition(tx, &store, &id, p, ActorKind::User, None)
            })
        })
        .await?;
        drop(guard);
        self.kick();
        Ok(())
    }

    /// [`TaskService::dispatch_allowed`] for a task the user resumes or retries. In any other
    /// state than `from` the transition refuses by itself. An adapter that is not recorded, or
    /// that cannot be read, is left to the preparation: it launches nothing and fails the task.
    async fn recorded_adapter_allowed(
        &self,
        task: &TaskId,
        from: TaskState,
    ) -> Result<(), TaskError> {
        if self.row(task).await?.state != from {
            return Ok(());
        }
        match self.adapter_of(task).await {
            Ok(Some(adapter)) => self.dispatch_allowed(&adapter).map(drop),
            Ok(None) | Err(_) => Ok(()),
        }
    }

    /// Takes the task's lock (§5A rule 6). Not reentrant.
    pub(crate) async fn lock_task(&self, task: &TaskId) -> TaskGuard {
        let mutex = Arc::clone(
            lock(&self.inner.task_locks)
                .entry(task.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        );
        TaskGuard {
            task: task.clone(),
            _guard: mutex.lock_owned().await,
        }
    }

    pub(crate) async fn row(&self, task: &TaskId) -> Result<TaskRow, TaskError> {
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        blocking(move || store.task(&id)?.ok_or(TaskError::NotFound)).await
    }

    /// The task's current coding session (the latest with role `primary` / `repair`) and its
    /// projected state.
    pub(crate) async fn current_coding_session(
        &self,
        task: &TaskId,
    ) -> Result<Option<(SessionId, SessionState)>, TaskError> {
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        blocking(move || {
            Ok(store
                .sessions_of(&id)?
                .into_iter()
                .rev()
                .find(|s| scheduler::is_coding_role(s.role))
                .map(|s| (s.id, s.state)))
        })
        .await
    }

    /// The task's current coding session, read under the task lock (a new session takes it too).
    pub(crate) async fn coding_turn(&self, task: &TaskId) -> Result<Option<CodingTurn>, TaskError> {
        let Some((session, _)) = self.current_coding_session(task).await? else {
            return Ok(None);
        };
        let rt = self.session_runtime(&session);
        let seen = rt
            .as_ref()
            .map_or_else(SeenPrompts::default, |rt| rt.waiting_prompts());
        if let Some(hook) = &self.inner.hooks.coding_turn_between_reads {
            hook().await;
        }
        let (store, id) = (Arc::clone(&self.inner.deps.store), session.clone());
        let info = blocking(move || Ok(store.session_info(&id)?)).await?;
        Ok(Some(CodingTurn {
            session,
            rt,
            waiting: seen.any(),
            seen,
            state: info.map_or(SessionState::Closed, |i| i.state),
        }))
    }

    /// Runs a scheduler step in the background (after every state change).
    pub(crate) fn kick(&self) {
        let this = self.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Err(e) = this.tick().await {
                    tracing::warn!(error = %e, "scheduler step failed");
                }
            });
        }
    }
}

/// A coding session as [`TaskService::coding_turn`] saw it. `waiting` was read before `state`
/// (see [`SessionRuntime::prompt_waiting`]): nothing waiting and `Idle` means no turn is on its way.
pub(crate) struct CodingTurn {
    pub session: SessionId,
    pub rt: Option<Arc<SessionRuntime>>,
    pub waiting: bool,
    pub seen: SeenPrompts,
    pub state: SessionState,
}

/// A prompt that waits is a turn to come: the session counts as active.
pub(crate) fn prompt_is_waiting() -> TaskError {
    TaskError::Session(OrchestratorError::NotIdle(SessionState::Active))
}

/// The phase a task leaves when it is interrupted now (`Interruption.phase`).
pub(crate) fn phase_left(tx: &Tx<'_>, row: &TaskRow) -> Result<Option<ResumePhase>, TaskError> {
    use agentdock_core::ApprovalReturnState as Rs;
    Ok(match row.state {
        TaskState::Running => Some(ResumePhase::Running),
        TaskState::Verifying => Some(ResumePhase::Verifying),
        TaskState::Review => Some(ResumePhase::Review),
        TaskState::Pr => Some(ResumePhase::Pr),
        TaskState::Ci => Some(ResumePhase::Ci),
        TaskState::AwaitingApproval => row.awaiting.as_ref().map(|(_, rs)| match rs {
            Rs::Running => ResumePhase::Running,
            Rs::Pr => ResumePhase::Pr,
            Rs::Ci => ResumePhase::Ci,
        }),
        TaskState::Preparing => {
            Some(scheduler::recorded_resume_phase(tx, &row.id)?.unwrap_or(ResumePhase::Running))
        }
        _ => None,
    })
}
