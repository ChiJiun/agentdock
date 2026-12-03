//! `SessionRuntime` (P3-5b): one ACP connection → session events in the store, in contract
//! order (`docs/tasks/P3-5-session-runtime.md` §5 P3-5b).
//!
//! # Tasks and threads
//!
//! - **Event loop** (one tokio task per session) owns the [`OutputGovernor`], the current turn and
//!   the in-flight `session/prompt` request. It consumes the facade's event channel, drives the
//!   prompt future, and runs a 50 ms flush timer. Every governor call and every store write runs
//!   on a blocking thread (`spawn_blocking`): the store blocks on SQLite and the governor can
//!   take long on pathological input (`agentdock_core::output` module docs).
//! - The loop never awaits a [`PermissionHandler::on_permission`]: it is spawned, so later
//!   updates of the session (including the agent's cancel acknowledgement) keep flowing.
//! - Public methods (`prompt`, `cancel`, `shutdown`) run on the caller's task and talk to the
//!   loop through a command channel.
//!
//! # Ordering
//!
//! - The prompt future is driven inside the loop and polled before the event channel
//!   (`biased`). When it completes, every event already queued (the facade guarantees that the
//!   agent's updates sent before its response are queued by then) is processed first, then the
//!   turn ends (`S09` / `S15`). A `Closed` met while draining is handled after the turn end.
//! - Every session transition is chosen from the state read **inside** the transaction that
//!   appends it (`Tx::session_info`, P4-3 §5A rule 7), so a concurrent writer (P4-3, `shutdown`)
//!   cannot make the runtime write from a stale state.
//! - Text is flushed (`before_other_event`) before every tool call, plan, usage or permission.
//!
//! # Cancel, shutdown and close
//!
//! Only the rows of P4-3 §5A owned by `SessionRuntime` are implemented here: C1, C2 step 3 and 4,
//! H1–H6 (with `closing`), H7, A1, A3, A5, and the hand-over to the handler for every close of a
//! session that is `awaiting_permission` (C3, C4, A2, A4, H3 timeout).

use std::collections::BTreeSet;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agentdock_acp::{
    AcpConnection, AcpError, AcpEvent, AcpSessionId, AcpTimeouts, CloseReason, PermissionDecision,
    PermissionOptionView, PermissionTicket, StopReason,
};
use agentdock_core::output::{GovernorOutput, LimitAction, OutputGovernor, OutputLimits};
use agentdock_core::payload::common::{
    ArtifactRef, ContextWindow, Cost, CostBasis, Failure, TextOrRef, Usage, UsageReporter,
    UsageScope, UsageSource,
};
use agentdock_core::payload::session::{
    OutputLimit, OutputLimitAction, PlanEntry, PromptOrigin as WireOrigin,
};
use agentdock_core::payload::{
    SessionCapabilitiesDetectedPayload, SessionCreatedPayload, SessionMessageDeltaPayload,
    SessionOutputLimitedPayload, SessionPlanUpdatedPayload, SessionPromptSubmittedPayload,
    SessionStateChangedPayload, SessionToolCallPayload, UsageReportedPayload,
};
use agentdock_core::redact::{
    bound_text, RedactionRule, Redactor, MAX_TEXT_CHARS, REDACTION_POLICY_VERSION,
};
use agentdock_core::{
    Actor, ActorKind, AdapterId, EventBody, EventEnvelope, LaunchMethod, ProjectId, Redaction,
    SessionId, SessionOutcome, SessionRole, SessionState, SessionTrigger, TaskId, Timestamp,
    TurnId, UsageId,
};
use agentdock_process::AgentCommand;
use agentdock_store::{ArtifactStore, NewEvent, SessionInfo, Store, Tx};
use serde_json::{Map, Value};
use tokio::sync::{mpsc, oneshot, watch, Mutex as AsyncMutex};

use crate::acp_map::{self, Mapped};
use crate::error::OrchestratorError;

/// Flush timer of the event loop (`governor.tick`).
const TICK: Duration = Duration::from_millis(50);
/// Consecutive `session/update`s handled in one blocking call.
const UPDATE_BATCH: usize = 256;
/// Bounds (characters) of stored agent strings; schema limits are 256 (`tool_call_id`), 4096
/// (`locations[]`) and 512 (`external_session_id`); the truncation marker adds at most ~30.
const MAX_ID_CHARS: usize = 200;
const MAX_LOCATION_CHARS: usize = 4000;
const MAX_EXTERNAL_ID_CHARS: usize = 480;
const MAX_ERROR_CHARS: usize = 2000;
const MAX_SHORT_CHARS: usize = 64;

pub type BoxFut<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

/// Implemented by P4-3 (`ApprovalService`). Object-safe on purpose (native `async fn` in traits
/// is not usable as `dyn`); no async-trait crate.
pub trait PermissionHandler: Send + Sync {
    /// Called (spawned, never awaited by the event loop) for each forwarded permission. P4-3
    /// persists `approval.requested` + S10 (only when the session is `active`, else it refuses,
    /// §5A row C5), later persists `approval.resolved` (+ S14 when approved/denied/expired), and
    /// only then calls `AcpConnection::respond_permission`. S15 is written by this runtime.
    fn on_permission(&self, ctx: PermissionContext) -> BoxFut<'_>;
    /// Called by [`SessionRuntime::cancel`] **before** `session/cancel` is sent: §5A row C2 steps
    /// 1–2. Resolves when the cancelled approval is persisted and its ticket answered.
    fn on_turn_cancel(&self, session_id: SessionId) -> BoxFut<'_>;
    /// Called for every close of the connection while the session is `awaiting_permission`
    /// (approval pending or already resolved by a turn cancel), and with
    /// `CloseReason::ShutDown` on the shutdown-timeout path. P4-3 writes S16 / S23 and the
    /// approval events (§5A rows C3, C4, A2, A4, H3). If the session is no longer
    /// `awaiting_permission` it writes nothing, and the runtime re-reads and writes S12 / S13.
    fn on_session_closed(&self, session_id: SessionId, reason: CloseReason) -> BoxFut<'_>;
}

/// What a forwarded permission carries to the handler.
pub struct PermissionContext {
    pub task_id: TaskId,
    pub session_id: SessionId,
    pub turn_id: TurnId,
    pub ticket: PermissionTicket,
    /// Raw `toolCall`, untrusted.
    pub tool_call: Value,
    pub options: Vec<PermissionOptionView>,
    pub connection: Arc<AcpConnection>,
}

/// Everything one session launch needs.
pub struct SessionConfig {
    pub task_id: TaskId,
    pub session_id: SessionId,
    pub adapter_id: AdapterId,
    /// Schema `SessionRole`: `Primary` / `Repair` for coding sessions, `Review` for reviewers.
    pub role: SessionRole,
    /// `Some(coding session)` for reviewer sessions.
    pub parent_session_id: Option<SessionId>,
    pub command: AgentCommand,
    /// Already checked by P4-1.
    pub cwd: PathBuf,
    pub limits: OutputLimits,
    pub on_limit: LimitAction,
    /// Auth environment values of this adapter; scrubbed from everything stored, never logged.
    pub known_secrets: Vec<String>,
    /// `AcpTimeouts::default()` in the product (30 s, 30 s, 10 s); tests shorten `cancel_ack`.
    pub timeouts: AcpTimeouts,
    /// The session this one replaces after a pause, crash or agent exit (§5A row H9).
    pub supersedes_session_id: Option<SessionId>,
}

/// Who submitted a prompt; the actor of `session.prompt_submitted` and S05.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptOrigin {
    User,
    Orchestrator,
}

/// The session transitions a connection close can write here (§5A rows A1, A3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionTransitionId {
    S08,
    S12,
    S13,
    S19,
    S22,
    S24,
}

impl SessionTransitionId {
    fn edge(self) -> (SessionState, SessionState, SessionTrigger) {
        use SessionState as S;
        use SessionTrigger as T;
        match self {
            Self::S08 => (S::Idle, S::Disconnected, T::ProcessExited),
            Self::S12 => (S::Active, S::Disconnected, T::ProcessExited),
            Self::S19 => (S::Suspended, S::Disconnected, T::ProcessExited),
            Self::S22 => (S::Idle, S::Failed, T::ProtocolError),
            Self::S13 => (S::Active, S::Failed, T::ProtocolError),
            Self::S24 => (S::Suspended, S::Failed, T::ProtocolError),
        }
    }
}

/// What the event loop does for `Closed{reason}` when `closing` is false.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CloseAction {
    Write(SessionTransitionId),
    CallHandler,
    Nothing,
}

/// Pure, table-driven: §5A rows A1, A3 (write here), A2, A4, C3, C4 (hand to the handler).
/// `ShutDown` with `closing` unset (the connection was shut down by someone else) is treated
/// like a process exit: the agent is gone either way.
pub(crate) fn close_transition(state: SessionState, reason: &CloseReason) -> CloseAction {
    use SessionState as S;
    use SessionTransitionId as Id;
    let protocol = matches!(
        reason,
        CloseReason::ProtocolError(_) | CloseReason::LineTooLong
    );
    match (state, protocol) {
        (S::Idle, false) => CloseAction::Write(Id::S08),
        (S::Active, false) => CloseAction::Write(Id::S12),
        (S::Suspended, false) => CloseAction::Write(Id::S19),
        (S::Idle, true) => CloseAction::Write(Id::S22),
        (S::Active, true) => CloseAction::Write(Id::S13),
        (S::Suspended, true) => CloseAction::Write(Id::S24),
        (S::AwaitingPermission, _) => CloseAction::CallHandler,
        (S::Starting | S::Disconnected | S::Closed | S::Failed, _) => CloseAction::Nothing,
    }
}

type Rules = BTreeSet<RedactionRule>;
type StoreResult<T> = agentdock_store::Result<T>;

/// Everything the blocking writers need. Cheap to clone (`Arc`s and ids).
#[derive(Clone)]
struct Ctx {
    store: Arc<Store>,
    artifacts: Arc<ArtifactStore>,
    redactor: Arc<Redactor>,
    project: ProjectId,
    task: TaskId,
    session: SessionId,
    adapter: AdapterId,
}

/// One envelope for this store; the store assigns `seq` and `recorded_at`.
#[allow(clippy::too_many_arguments)]
fn new_event(
    store: &Store,
    project: &ProjectId,
    task: &TaskId,
    session: &SessionId,
    actor: ActorKind,
    adapter: Option<&AdapterId>,
    body: &EventBody,
    rules: &Rules,
) -> NewEvent {
    let id = match actor {
        ActorKind::Adapter => adapter.map(|a| a.as_str().to_owned()),
        _ => None,
    };
    let now = Timestamp::now();
    NewEvent {
        envelope: EventEnvelope::new_live(
            store.authority().clone(),
            Some(project.clone()),
            Some(task.clone()),
            Some(session.clone()),
            Actor { kind: actor, id },
            body,
            Redaction {
                policy_version: REDACTION_POLICY_VERSION,
                applied_rules: rules.iter().map(|r| r.as_str().to_owned()).collect(),
            },
            now,
            now,
        ),
    }
}

impl Ctx {
    fn append(
        &self,
        tx: &mut Tx<'_>,
        actor: ActorKind,
        body: EventBody,
        rules: &Rules,
    ) -> StoreResult<()> {
        let ev = new_event(
            &self.store,
            &self.project,
            &self.task,
            &self.session,
            actor,
            Some(&self.adapter),
            &body,
            rules,
        );
        tx.append(ev).map(|_| ())
    }

    fn info(&self, tx: &Tx<'_>) -> StoreResult<SessionInfo> {
        tx.session_info(&self.session)?
            .ok_or_else(|| agentdock_store::Error::Rejected("session not found".to_owned()))
    }

    /// Redacts and bounds one agent string; the rules that fired go to `rules`.
    fn clean(&self, text: &str, max_chars: usize, rules: &mut Rules) -> String {
        let red = self.redactor.redact_text(text);
        rules.extend(red.applied);
        let (bounded, cut) = bound_text(&red.value, max_chars);
        if cut {
            rules.insert(RedactionRule::Truncated);
        }
        bounded
    }

    /// One transaction with `items` in order; nothing for an empty list.
    fn write_all(&self, items: Vec<(ActorKind, EventBody, Rules)>) -> StoreResult<()> {
        if items.is_empty() {
            return Ok(());
        }
        self.store.transact(|tx| {
            for (actor, body, rules) in items {
                self.append(tx, actor, body, &rules)?;
            }
            Ok(())
        })
    }
}

fn change(
    from: SessionState,
    to: SessionState,
    trigger: SessionTrigger,
) -> SessionStateChangedPayload {
    SessionStateChangedPayload {
        from,
        to,
        trigger,
        turn_id: None,
        stop_reason: None,
        external_session_id: None,
        launch_method: None,
        approval_id: None,
        outcome: None,
        error: None,
    }
}

fn state_body(p: SessionStateChangedPayload) -> EventBody {
    EventBody::SessionStateChanged(p)
}

fn no_rules() -> Rules {
    Rules::new()
}

/// Runs blocking store / file work off the async workers.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, OrchestratorError> + Send + 'static,
) -> Result<T, OrchestratorError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| OrchestratorError::Internal(format!("blocking task failed: {e}")))?
}

/// Governor outputs → `session.message_delta` (adapter) / `session.output_limited`
/// (orchestrator, fixture 12).
///
/// `GovernorOutput::Suppressed` (cross-chunk redaction found no safe cut point; the rest of that
/// message on that channel is dropped, fail closed) → `session.output_limited { limit:
/// redaction_fallback, action: truncated }`, so the UI can show that the remainder of the message
/// is hidden. `Suppressed` carries no byte count, and the bytes of that message are not known yet
/// when it is emitted (they are dropped afterwards), so `dropped_bytes` is `turn_dropped_bytes`:
/// the governor's **turn-wide cumulative** `dropped_bytes()` snapshot taken right after the call
/// that produced `outs`. It is not the size of the hidden remainder. The preceding `Delta`
/// (`[REDACTED:truncated]` when the whole window was dropped, unmarked text when a prefix was
/// kept) is stored as is.
///
/// The `match` is exhaustive on purpose (no `_` arm): a new `GovernorOutput` variant must fail to
/// compile here and be mapped to a stored, traceable event, not dropped.
fn output_items(
    turn: Option<&TurnId>,
    outs: Vec<GovernorOutput>,
    turn_dropped_bytes: u64,
) -> Vec<(ActorKind, EventBody, Rules)> {
    outs.into_iter()
        .filter_map(|out| match out {
            GovernorOutput::Delta {
                channel,
                text,
                coalesced_chunks,
                applied,
            } => (!text.is_empty()).then(|| {
                let body = EventBody::SessionMessageDelta(SessionMessageDeltaPayload {
                    turn_id: turn.cloned(),
                    channel: acp_map::channel(channel),
                    content: TextOrRef {
                        text: Some(text),
                        text_ref: None,
                    },
                    coalesced_chunks: (coalesced_chunks > 0).then_some(u64::from(coalesced_chunks)),
                });
                (ActorKind::Adapter, body, applied)
            }),
            GovernorOutput::Suppressed { channel: _ } => {
                let body = EventBody::SessionOutputLimited(SessionOutputLimitedPayload {
                    turn_id: turn.cloned(),
                    limit: OutputLimit::RedactionFallback,
                    action: OutputLimitAction::Truncated,
                    dropped_bytes: Some(turn_dropped_bytes),
                });
                Some((ActorKind::Orchestrator, body, no_rules()))
            }
            GovernorOutput::Limited {
                limit,
                action,
                dropped_bytes,
            } => {
                let body = EventBody::SessionOutputLimited(SessionOutputLimitedPayload {
                    turn_id: turn.cloned(),
                    limit: acp_map::limit(limit),
                    action: acp_map::limit_action(action),
                    dropped_bytes: Some(dropped_bytes),
                });
                Some((ActorKind::Orchestrator, body, no_rules()))
            }
        })
        .collect()
}

/// A non-text update → its event. Raw tool I/O is redacted and stored only as an artifact.
fn other_item(
    ctx: &Ctx,
    turn: Option<&TurnId>,
    mapped: Mapped,
) -> StoreResult<Option<(ActorKind, EventBody, Rules)>> {
    let mut rules = Rules::new();
    let body = match mapped {
        Mapped::ToolCall(t) => {
            let raw_io = raw_io_artifact(ctx, t.raw_input, t.raw_output, &mut rules)?;
            EventBody::SessionToolCall(SessionToolCallPayload {
                turn_id: turn.cloned(),
                tool_call_id: ctx.clean(&t.tool_call_id, MAX_ID_CHARS, &mut rules),
                title: t.title.map(|s| ctx.clean(&s, MAX_TEXT_CHARS, &mut rules)),
                kind: t.kind,
                status: t.status,
                locations: t.locations.map(|paths| {
                    paths
                        .iter()
                        .map(|p| ctx.clean(p, MAX_LOCATION_CHARS, &mut rules))
                        .collect()
                }),
                approval_id: None,
                raw_io,
            })
        }
        Mapped::Plan(entries) => EventBody::SessionPlanUpdated(SessionPlanUpdatedPayload {
            entries: entries
                .into_iter()
                .map(|e| PlanEntry {
                    content: ctx.clean(&e.content, MAX_TEXT_CHARS, &mut rules),
                    priority: e.priority,
                    status: e.status,
                })
                .collect(),
        }),
        Mapped::Usage(u) => EventBody::UsageReported(UsageReportedPayload {
            usage: Usage {
                usage_id: UsageId::generate(),
                task_id: ctx.task.clone(),
                session_id: ctx.session.clone(),
                source: UsageSource::ProviderReported,
                reporter: UsageReporter::AcpUsageUpdate,
                measured_at: Timestamp::now(),
                scope: UsageScope::Cumulative,
                turn_id: turn.cloned(),
                provider: None,
                model: None,
                tokens: None,
                context_window: Some(ContextWindow {
                    used: u.used,
                    size: u.size,
                }),
                cost: u.cost.map(|(amount, currency)| Cost {
                    amount,
                    unit: ctx.clean(&currency, MAX_SHORT_CHARS, &mut rules),
                    basis: CostBasis::Reported,
                }),
                estimator: None,
            },
        }),
        Mapped::Text { .. } | Mapped::Ignored => return Ok(None),
    };
    Ok(Some((ActorKind::Adapter, body, rules)))
}

/// `{"rawInput": .., "rawOutput": ..}` (only the present keys, `_meta` already gone), redacted,
/// written content-addressed under the app data directory.
fn raw_io_artifact(
    ctx: &Ctx,
    input: Option<Value>,
    output: Option<Value>,
    rules: &mut Rules,
) -> StoreResult<Option<ArtifactRef>> {
    if input.is_none() && output.is_none() {
        return Ok(None);
    }
    let mut raw = Map::new();
    if let Some(v) = input {
        raw.insert("rawInput".to_owned(), v);
    }
    if let Some(v) = output {
        raw.insert("rawOutput".to_owned(), v);
    }
    let red = ctx.redactor.redact_json(&Value::Object(raw));
    rules.extend(red.applied);
    let bytes = serde_json::to_vec(&red.value)
        .map_err(|e| agentdock_store::Error::Rejected(format!("raw I/O: {e}")))?;
    ctx.artifacts.put(&bytes, "json").map(Some)
}

/// Shared by the runtime object and its event loop.
struct Shared {
    ctx: Ctx,
    conn: Arc<AcpConnection>,
    acp_session: AcpSessionId,
    handler: Arc<dyn PermissionHandler>,
    /// Set by `shutdown` before its first final-state write (§5 step 9.3).
    closing: Arc<AtomicBool>,
    cancel_ack: Duration,
    unexpected: watch::Sender<Option<CloseReason>>,
    /// True once the event loop ended.
    loop_done: watch::Sender<bool>,
    shutdown_lock: AsyncMutex<()>,
}

impl Shared {
    async fn info(&self) -> Result<SessionInfo, OrchestratorError> {
        let ctx = self.ctx.clone();
        blocking(move || {
            ctx.store
                .session_info(&ctx.session)?
                .ok_or(OrchestratorError::SessionNotFound)
        })
        .await
    }

    /// §5A rows C1 / C2 (steps 2–3 here): handler first, then `session/cancel`.
    async fn cancel_turn(&self) -> Result<(), OrchestratorError> {
        if self.closing.load(Ordering::SeqCst) {
            return Ok(());
        }
        let info = self.info().await?;
        if !matches!(
            info.state,
            SessionState::Active | SessionState::AwaitingPermission
        ) {
            return Ok(());
        }
        self.handler.on_turn_cancel(self.ctx.session.clone()).await;
        match self.conn.cancel(&self.acp_session).await {
            Ok(()) | Err(AcpError::Closed) => Ok(()),
            Err(e) => Err(OrchestratorError::Agent(self.redacted(&e.to_string()))),
        }
    }

    fn redacted(&self, text: &str) -> String {
        let mut rules = Rules::new();
        self.ctx.clean(text, MAX_ERROR_CHARS, &mut rules)
    }
}

enum LoopCmd {
    Prompt {
        turn: TurnId,
        text: String,
        reply: oneshot::Sender<Result<StopReason, OrchestratorError>>,
    },
}

type PromptFut = Pin<Box<dyn Future<Output = Result<StopReason, AcpError>> + Send>>;

struct InFlight {
    reply: oneshot::Sender<Result<StopReason, OrchestratorError>>,
    fut: PromptFut,
}

/// The session's event loop (see the module docs).
struct EventLoop {
    shared: Arc<Shared>,
    governor: Option<OutputGovernor>,
    limits: OutputLimits,
    on_limit: LimitAction,
    started: Instant,
    turn: Option<TurnId>,
    /// Text was pushed since the last full flush (the timer has something to do).
    dirty: bool,
    /// `session/cancel` was requested for the governor's `TurnCancelled` limit in this turn.
    cancel_sent: bool,
    /// First failed store write of the current turn.
    write_error: Option<String>,
    prompt: Option<InFlight>,
    /// A close was handled; later `Closed` events are ignored.
    close_handled: bool,
}

enum Next {
    Turn(Result<StopReason, AcpError>),
    Event(Option<AcpEvent>),
    Cmd(Option<LoopCmd>),
    Tick,
}

impl EventLoop {
    fn now_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Runs `f` with the governor on a blocking thread. A panic there loses the governor's
    /// buffered text; a fresh governor replaces it.
    async fn with_governor<R: Send + 'static>(
        &mut self,
        f: impl FnOnce(&mut OutputGovernor, &Ctx) -> R + Send + 'static,
    ) -> Option<R> {
        let (limits, on_limit) = (self.limits, self.on_limit);
        let mut governor = self
            .governor
            .take()
            .unwrap_or_else(|| OutputGovernor::new(limits, on_limit));
        let ctx = self.shared.ctx.clone();
        match tokio::task::spawn_blocking(move || {
            let r = f(&mut governor, &ctx);
            (governor, r)
        })
        .await
        {
            Ok((governor, r)) => {
                self.governor = Some(governor);
                Some(r)
            }
            Err(e) => {
                self.governor = Some(OutputGovernor::new(limits, on_limit));
                self.note_error(format!("governor task failed: {e}"));
                None
            }
        }
    }

    fn note_error(&mut self, e: String) {
        self.write_error.get_or_insert(e);
    }

    async fn run(
        mut self,
        mut rx: mpsc::Receiver<AcpEvent>,
        mut cmds: mpsc::UnboundedReceiver<LoopCmd>,
    ) {
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut stashed: Option<AcpEvent> = None;
        loop {
            if let Some(ev) = stashed.take() {
                if self.on_event(ev, &mut rx, &mut stashed).await {
                    break;
                }
                continue;
            }
            let has_prompt = self.prompt.is_some();
            let next = {
                let prompt = &mut self.prompt;
                tokio::select! {
                    biased;
                    res = async {
                        match prompt.as_mut() {
                            Some(p) => p.fut.as_mut().await,
                            None => std::future::pending().await,
                        }
                    }, if has_prompt => Next::Turn(res),
                    ev = rx.recv() => Next::Event(ev),
                    cmd = cmds.recv() => Next::Cmd(cmd),
                    _ = tick.tick() => Next::Tick,
                }
            };
            match next {
                Next::Turn(res) => {
                    if self.on_turn_result(res, &mut rx, &mut stashed).await {
                        break;
                    }
                }
                Next::Event(Some(ev)) => {
                    if self.on_event(ev, &mut rx, &mut stashed).await {
                        break;
                    }
                }
                // The facade always sends `Closed` last; a channel that ends without it means
                // the connection is gone.
                Next::Event(None) => break,
                Next::Cmd(Some(LoopCmd::Prompt { turn, text, reply })) => {
                    self.start_prompt(turn, text, reply)
                }
                // The runtime object was dropped: stop; dropping the connection ends the
                // process tree (like a host exit; recovery fixes the stored state).
                Next::Cmd(None) => break,
                Next::Tick => self.on_tick().await,
            }
        }
        if let Some(p) = self.prompt.take() {
            let _ = p.reply.send(Err(OrchestratorError::Closed));
        }
        self.shared.loop_done.send_replace(true);
    }

    /// Returns true when the loop must stop (after a `Closed`).
    async fn on_event(
        &mut self,
        ev: AcpEvent,
        rx: &mut mpsc::Receiver<AcpEvent>,
        stashed: &mut Option<AcpEvent>,
    ) -> bool {
        match ev {
            AcpEvent::SessionUpdate { update, .. } => {
                let mut batch = vec![update];
                while batch.len() < UPDATE_BATCH {
                    match rx.try_recv() {
                        Ok(AcpEvent::SessionUpdate { update, .. }) => batch.push(update),
                        Ok(other) => {
                            *stashed = Some(other);
                            break;
                        }
                        Err(_) => break,
                    }
                }
                self.on_updates(batch).await;
                false
            }
            AcpEvent::PermissionRequested {
                ticket,
                tool_call,
                options,
                ..
            } => {
                self.on_permission(ticket, tool_call, options).await;
                false
            }
            AcpEvent::Closed { reason } => {
                self.on_closed(reason, None).await;
                true
            }
        }
    }

    async fn on_updates(&mut self, batch: Vec<Value>) {
        let turn = self.turn.clone();
        let now = self.now_ms();
        let result = self
            .with_governor(move |g, ctx| {
                let mut pending: Vec<(ActorKind, EventBody, Rules)> = vec![];
                let mut first_error = None;
                let mut pushed = false;
                for update in batch {
                    match acp_map::map_update(&update) {
                        Mapped::Text { channel, text } => {
                            pushed = true;
                            let outs = g.push_chunk(channel, &text, now, &ctx.redactor);
                            pending.extend(output_items(turn.as_ref(), outs, g.dropped_bytes()));
                        }
                        Mapped::Ignored => {}
                        other => {
                            // Text first, so the order of the agent's updates is kept.
                            let outs = g.before_other_event(now, &ctx.redactor);
                            pending.extend(output_items(turn.as_ref(), outs, g.dropped_bytes()));
                            match other_item(ctx, turn.as_ref(), other) {
                                Ok(Some(item)) => pending.push(item),
                                Ok(None) => {}
                                Err(e) => {
                                    first_error.get_or_insert(e.to_string());
                                }
                            }
                        }
                    }
                }
                if let Err(e) = ctx.write_all(pending) {
                    first_error.get_or_insert(e.to_string());
                }
                (first_error, pushed, g.cancel_requested())
            })
            .await;
        if let Some((error, pushed, cancel)) = result {
            if let Some(e) = error {
                self.note_error(e);
            }
            self.dirty |= pushed;
            self.after_governor(cancel);
        }
    }

    async fn on_permission(
        &mut self,
        ticket: PermissionTicket,
        tool_call: Value,
        options: Vec<PermissionOptionView>,
    ) {
        let turn = self.turn.clone();
        let now = self.now_ms();
        let result = self
            .with_governor(move |g, ctx| {
                let outs = g.before_other_event(now, &ctx.redactor);
                let error = ctx
                    .write_all(output_items(turn.as_ref(), outs, g.dropped_bytes()))
                    .err();
                (error.map(|e| e.to_string()), g.cancel_requested())
            })
            .await;
        if let Some((error, cancel)) = result {
            if let Some(e) = error {
                self.note_error(e);
            }
            self.dirty = false;
            self.after_governor(cancel);
        }
        let shared = &self.shared;
        match self.turn.clone() {
            Some(turn_id) => {
                let ctx = PermissionContext {
                    task_id: shared.ctx.task.clone(),
                    session_id: shared.ctx.session.clone(),
                    turn_id,
                    ticket,
                    tool_call,
                    options,
                    connection: Arc::clone(&shared.conn),
                };
                let handler = Arc::clone(&shared.handler);
                // Never awaited here: the user may take minutes to decide.
                tokio::spawn(async move { handler.on_permission(ctx).await });
            }
            // Outside a turn nothing can be approved; nothing was recorded either.
            None => {
                let _ = shared
                    .conn
                    .respond_permission(ticket, PermissionDecision::Cancelled);
            }
        }
    }

    async fn on_tick(&mut self) {
        if !self.dirty {
            return;
        }
        let turn = self.turn.clone();
        let now = self.now_ms();
        let result = self
            .with_governor(move |g, ctx| {
                let outs = g.tick(now, &ctx.redactor);
                let error = ctx
                    .write_all(output_items(turn.as_ref(), outs, g.dropped_bytes()))
                    .err();
                (error.map(|e| e.to_string()), g.cancel_requested())
            })
            .await;
        if let Some((error, cancel)) = result {
            if let Some(e) = error {
                self.note_error(e);
            }
            self.after_governor(cancel);
        }
    }

    /// The governor's `TurnCancelled` limit fired: cancel the turn exactly once, through the
    /// same path as a user cancel (handler first, then `session/cancel`), without waiting here.
    fn after_governor(&mut self, cancel_requested: bool) {
        if cancel_requested && !self.cancel_sent {
            self.cancel_sent = true;
            let shared = Arc::clone(&self.shared);
            tokio::spawn(async move {
                let _ = shared.cancel_turn().await;
            });
        }
    }

    fn start_prompt(
        &mut self,
        turn: TurnId,
        text: String,
        reply: oneshot::Sender<Result<StopReason, OrchestratorError>>,
    ) {
        if self.close_handled {
            let _ = reply.send(Err(OrchestratorError::Closed));
            return;
        }
        self.turn = Some(turn);
        self.cancel_sent = false;
        self.write_error = None;
        let conn = Arc::clone(&self.shared.conn);
        let session = self.shared.acp_session.clone();
        let fut: PromptFut = Box::pin(async move { conn.prompt(&session, &text).await });
        self.prompt = Some(InFlight { reply, fut });
    }

    /// The `session/prompt` request completed. Returns true when the loop must stop.
    async fn on_turn_result(
        &mut self,
        res: Result<StopReason, AcpError>,
        rx: &mut mpsc::Receiver<AcpEvent>,
        stashed: &mut Option<AcpEvent>,
    ) -> bool {
        let Some(InFlight { reply, .. }) = self.prompt.take() else {
            return false;
        };
        match res {
            Ok(stop) => {
                // Every update sent before the response is queued: handle it first. A `Closed`
                // that is already queued happened after the response; it waits for the turn end.
                loop {
                    let ev = match stashed.take() {
                        Some(ev) => ev,
                        None => match rx.try_recv() {
                            Ok(ev) => ev,
                            Err(_) => break,
                        },
                    };
                    if matches!(ev, AcpEvent::Closed { .. }) {
                        *stashed = Some(ev);
                        break;
                    }
                    self.on_event(ev, rx, stashed).await;
                }
                let result = self.end_turn(stop).await;
                let _ = reply.send(result);
                false
            }
            Err(AcpError::Closed) => {
                // The `Closed` event follows (always the last event); answer after handling it.
                self.pending_close_reply(reply);
                false
            }
            Err(e) => {
                // The agent answered `session/prompt` with an error: the turn has no stop reason
                // and the session cannot go on. Treated as a protocol error (§5A row A3 /
                // `acp-capabilities.md` line 97), then the process is stopped.
                let message = self.shared.redacted(&e.to_string());
                let reason = CloseReason::ProtocolError(
                    "agent answered session/prompt with an error".into(),
                );
                self.on_closed(
                    reason,
                    Some(Failure {
                        code: "prompt_failed".into(),
                        message: Some(message.clone()),
                    }),
                )
                .await;
                let _ = reply.send(Err(OrchestratorError::Agent(message)));
                let conn = Arc::clone(&self.shared.conn);
                tokio::spawn(async move {
                    conn.shutdown().await;
                });
                false
            }
        }
    }

    fn pending_close_reply(
        &mut self,
        reply: oneshot::Sender<Result<StopReason, OrchestratorError>>,
    ) {
        // Re-armed as an in-flight prompt that never completes: `on_closed` answers it.
        self.prompt = Some(InFlight {
            reply,
            fut: Box::pin(std::future::pending()),
        });
    }

    /// End of turn: flush everything (own transaction), then S09 / S15 chosen inside the
    /// transaction that writes it.
    async fn end_turn(&mut self, stop: StopReason) -> Result<StopReason, OrchestratorError> {
        let Some(turn) = self.turn.take() else {
            return Err(OrchestratorError::Internal(
                "turn ended without a turn".into(),
            ));
        };
        let result = self
            .with_governor(move |g, ctx| {
                let outs = g.end_turn(&ctx.redactor);
                let flushed = ctx.write_all(output_items(Some(&turn), outs, g.dropped_bytes()));
                let wrote = ctx.store.transact(|tx| {
                    let from = match ctx.info(tx)?.state {
                        s @ (SessionState::Active | SessionState::AwaitingPermission) => s,
                        other => return Ok(Err(other)),
                    };
                    let mut p = change(from, SessionState::Idle, SessionTrigger::TurnEnded);
                    p.turn_id = Some(turn.clone());
                    p.stop_reason = Some(acp_map::stop_reason(stop));
                    ctx.append(tx, ActorKind::Adapter, state_body(p), &no_rules())?;
                    Ok(Ok(()))
                });
                (flushed.err().map(|e| e.to_string()), wrote)
            })
            .await;
        self.dirty = false;
        self.cancel_sent = false;
        let write_error = self.write_error.take();
        match result {
            None => Err(OrchestratorError::Internal("turn end failed".into())),
            Some((flush_error, wrote)) => match wrote {
                Ok(Ok(())) => match write_error.or(flush_error) {
                    Some(e) => Err(OrchestratorError::WriteFailed(e)),
                    None => Ok(stop),
                },
                // The session left the turn meanwhile (closed by a concurrent writer).
                Ok(Err(_state)) => Err(OrchestratorError::Closed),
                Err(e) => Err(OrchestratorError::WriteFailed(e.to_string())),
            },
        }
    }

    /// `Closed{reason}` with `closing` unset: §5A rows A1, A3 here, A2/A4/C3/C4 through the
    /// handler; then `unexpected_close`. `error` overrides the stored failure (prompt error).
    async fn on_closed(&mut self, reason: CloseReason, error: Option<Failure>) {
        if self.close_handled || self.shared.closing.load(Ordering::SeqCst) {
            self.close_handled = true;
            self.answer_prompt_closed();
            return;
        }
        self.close_handled = true;
        let turn = self.turn.take();
        let closing = Arc::clone(&self.shared.closing);
        let failure = error.unwrap_or_else(|| close_failure(&reason, &self.shared));
        let r = reason.clone();
        let action = self
            .with_governor(move |g, ctx| {
                let outs = g.end_turn(&ctx.redactor);
                let _ = ctx.write_all(output_items(turn.as_ref(), outs, g.dropped_bytes()));
                close_write(ctx, &closing, &r, &failure, true)
            })
            .await;
        let reported = match action {
            Some(Ok(Some(CloseAction::Write(_)))) => true,
            Some(Ok(Some(CloseAction::CallHandler))) => {
                let shared = Arc::clone(&self.shared);
                shared
                    .handler
                    .on_session_closed(shared.ctx.session.clone(), reason.clone())
                    .await;
                // The user's S14 may have committed first (rule 7): re-read, write S12 / S13.
                let closing = Arc::clone(&shared.closing);
                let failure = close_failure(&reason, &shared);
                let r = reason.clone();
                let ctx = shared.ctx.clone();
                let _ = blocking(move || {
                    close_write(&ctx, &closing, &r, &failure, false)
                        .map_err(OrchestratorError::from)
                })
                .await;
                true
            }
            _ => false,
        };
        if reported && !self.shared.closing.load(Ordering::SeqCst) {
            self.shared.unexpected.send_replace(Some(reason));
        }
        self.answer_prompt_closed();
    }

    fn answer_prompt_closed(&mut self) {
        if let Some(p) = self.prompt.take() {
            let _ = p.reply.send(Err(OrchestratorError::Closed));
        }
        self.turn = None;
    }
}

/// The stored failure of a close (no agent data: the facade's `ProtocolError` text holds the SDK
/// code and message only; it is redacted anyway).
fn close_failure(reason: &CloseReason, shared: &Shared) -> Failure {
    match reason {
        CloseReason::LineTooLong => Failure {
            code: "line_too_long".into(),
            message: None,
        },
        CloseReason::ProtocolError(text) => Failure {
            code: "protocol_error".into(),
            message: Some(shared.redacted(text)),
        },
        CloseReason::ProcessExited { code } => Failure {
            code: "process_exited".into(),
            message: code.map(|c| format!("exit code {c}")),
        },
        CloseReason::ShutDown => Failure {
            code: "shut_down".into(),
            message: None,
        },
    }
}

/// One transaction: reads the state, writes the A1 / A3 transition if the table says so.
/// `first`: the first look (may answer `CallHandler`); otherwise only a `Write` is applied.
fn close_write(
    ctx: &Ctx,
    closing: &AtomicBool,
    reason: &CloseReason,
    failure: &Failure,
    first: bool,
) -> StoreResult<Option<CloseAction>> {
    ctx.store.transact(|tx| {
        if closing.load(Ordering::SeqCst) {
            return Ok(None);
        }
        let action = close_transition(ctx.info(tx)?.state, reason);
        match action {
            CloseAction::Write(id) => {
                let (from, to, trigger) = id.edge();
                let mut p = change(from, to, trigger);
                if to == SessionState::Failed {
                    p.outcome = Some(SessionOutcome::Failed);
                    p.error = Some(failure.clone());
                }
                ctx.append(tx, ActorKind::Adapter, state_body(p), &no_rules())?;
                Ok(Some(action))
            }
            CloseAction::CallHandler if first => Ok(Some(action)),
            _ => Ok(None),
        }
    })
}

/// What the final-state step of `shutdown` found.
enum Final {
    Done,
    Again,
    /// `awaiting_permission` (or `starting`): needs the handler path first.
    Unhandled(SessionState),
}

/// §5A rows H1, H2 (timeout: S11 then S18), H4, H5, H6; one transaction each, state read inside.
fn write_final(ctx: &Ctx, outcome: SessionOutcome) -> StoreResult<Option<SessionState>> {
    use SessionState as S;
    use SessionTrigger as T;
    let superseded = outcome == SessionOutcome::Superseded;
    for _ in 0..3 {
        let step = ctx.store.transact(|tx| {
            let state = ctx.info(tx)?.state;
            let (p, last) = match state {
                S::Idle => (change(S::Idle, S::Closed, T::SessionClosed), true),
                S::Suspended => {
                    let t = if superseded {
                        T::Superseded
                    } else {
                        T::SessionClosed
                    };
                    (change(S::Suspended, S::Closed, t), true)
                }
                S::Disconnected => {
                    let t = if superseded {
                        T::Superseded
                    } else {
                        T::Abandoned
                    };
                    (change(S::Disconnected, S::Closed, t), true)
                }
                S::Active => (change(S::Active, S::Suspended, T::TaskInterrupted), false),
                S::Closed | S::Failed => return Ok(Final::Done),
                S::AwaitingPermission | S::Starting => return Ok(Final::Unhandled(state)),
            };
            let mut p = p;
            if last {
                p.outcome = Some(outcome);
            }
            ctx.append(tx, ActorKind::Orchestrator, state_body(p), &no_rules())?;
            Ok(if last { Final::Done } else { Final::Again })
        })?;
        match step {
            Final::Done => return Ok(None),
            Final::Unhandled(state) => return Ok(Some(state)),
            Final::Again => {}
        }
    }
    Ok(None)
}

/// One live session: an agent process, its ACP connection and the event loop that writes its
/// events. See the module documentation.
pub struct SessionRuntime {
    shared: Arc<Shared>,
    cmds: mpsc::UnboundedSender<LoopCmd>,
    /// One turn at a time.
    turn_lock: AsyncMutex<()>,
}

impl std::fmt::Debug for SessionRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionRuntime")
            .field("session_id", &self.shared.ctx.session)
            .finish_non_exhaustive()
    }
}

/// Resolves when `abort` turns true; never if its sender is gone.
async fn aborted(abort: &mut watch::Receiver<bool>) {
    if abort.wait_for(|a| *a).await.is_err() {
        std::future::pending::<()>().await;
    }
}

fn launch_code(e: &AcpError) -> &'static str {
    match e {
        AcpError::UnsupportedProtocolVersion(_) => "unsupported_protocol_version",
        AcpError::Timeout(_) => "timeout",
        AcpError::Agent { .. } => "agent_error",
        AcpError::Closed => "connection_closed",
        AcpError::Process(_) => "spawn_failed",
        AcpError::UnknownTicket | AcpError::OptionNotOffered(_) => "launch_failed",
    }
}

/// S03 `starting → failed (launch_failed)`, actor orchestrator (§5A rows A5, H7). Written only
/// if the session is still `starting` (read in the same transaction).
fn write_launch_failed(
    ctx: &Ctx,
    outcome: SessionOutcome,
    error: Option<Failure>,
) -> StoreResult<()> {
    ctx.store.transact(|tx| {
        if ctx.info(tx)?.state != SessionState::Starting {
            return Ok(());
        }
        let mut p = change(
            SessionState::Starting,
            SessionState::Failed,
            SessionTrigger::LaunchFailed,
        );
        p.outcome = Some(outcome);
        p.error = error;
        ctx.append(tx, ActorKind::Orchestrator, state_body(p), &no_rules())
    })
}

impl SessionRuntime {
    /// S01 `session.created` (committed before the spawn) → spawn + `initialize` →
    /// `session.capabilities_detected` → `session/new` → S02 `starting → idle`. Any failure after
    /// S01 writes S03 `starting → failed (launch_failed)` with outcome `failed` (row A5). When
    /// `abort` turns true during the launch (row H7) the process is stopped and S03 is written
    /// with outcome `cancelled`; before S01 nothing is written. Returns `Err(Aborted)` then.
    pub async fn launch(
        store: Arc<Store>,
        artifacts: Arc<ArtifactStore>,
        cfg: SessionConfig,
        handler: Arc<dyn PermissionHandler>,
        mut abort: watch::Receiver<bool>,
    ) -> Result<Self, OrchestratorError> {
        if *abort.borrow() {
            return Err(OrchestratorError::Aborted);
        }
        let task_id = cfg.task_id.clone();
        let project = {
            let store = Arc::clone(&store);
            blocking(move || {
                store
                    .task(&task_id)?
                    .map(|t| t.project_id)
                    .ok_or(OrchestratorError::TaskNotFound)
            })
            .await?
        };
        let ctx = Ctx {
            store,
            artifacts,
            redactor: Arc::new(Redactor::new(&cfg.known_secrets, &[])),
            project,
            task: cfg.task_id.clone(),
            session: cfg.session_id.clone(),
            adapter: cfg.adapter_id.clone(),
        };

        // S01, persist_then_act: committed before anything is spawned.
        let created = EventBody::SessionCreated(SessionCreatedPayload {
            role: cfg.role,
            parent_session_id: cfg.parent_session_id.clone(),
            adapter_id: cfg.adapter_id.clone(),
            launch_method: LaunchMethod::New,
            external_session_id: None,
            supersedes_session_id: cfg.supersedes_session_id.clone(),
            handoff_summary_id: None,
        });
        {
            let ctx = ctx.clone();
            blocking(move || {
                ctx.store
                    .transact(|tx| ctx.append(tx, ActorKind::Orchestrator, created, &no_rules()))
                    .map_err(OrchestratorError::from)
            })
            .await?;
        }

        let fail = |outcome: SessionOutcome, error: Option<Failure>| {
            let ctx = ctx.clone();
            async move {
                blocking(move || {
                    write_launch_failed(&ctx, outcome, error).map_err(OrchestratorError::from)
                })
                .await
            }
        };
        let failure = |code: &str, message: &str| {
            let mut rules = Rules::new();
            Failure {
                code: code.to_owned(),
                message: Some(ctx.clean(message, MAX_ERROR_CHARS, &mut rules)),
            }
        };

        // Spawn + initialize. Dropping the `start` future on abort ends the process tree
        // (its supervisor's control channel closes and the `AgentProcess` is dropped).
        let started = tokio::select! {
            biased;
            () = aborted(&mut abort) => None,
            r = AcpConnection::start(&cfg.command, cfg.timeouts) => Some(r),
        };
        let (conn, info, rx) = match started {
            None => {
                fail(SessionOutcome::Cancelled, None).await?;
                return Err(OrchestratorError::Aborted);
            }
            Some(Err(e)) => {
                let f = failure(launch_code(&e), &e.to_string());
                let message = f.message.clone().unwrap_or_default();
                fail(SessionOutcome::Failed, Some(f)).await?;
                return Err(OrchestratorError::LaunchFailed(message));
            }
            Some(Ok(started)) => started,
        };
        let conn = Arc::new(conn);

        // Stops the process, then S03.
        let give_up = |outcome: SessionOutcome, error: Option<Failure>| {
            let conn = Arc::clone(&conn);
            async move {
                conn.shutdown().await;
                fail(outcome, error).await
            }
        };

        // session.capabilities_detected (adapter).
        let snapshot = {
            let ctx = ctx.clone();
            acp_map::snapshot(&info, Timestamp::now(), move |s| {
                let mut rules = Rules::new();
                ctx.clean(s, MAX_SHORT_CHARS * 4, &mut rules)
            })
        };
        let written = {
            let ctx = ctx.clone();
            let body = EventBody::SessionCapabilitiesDetected(SessionCapabilitiesDetectedPayload {
                snapshot,
            });
            blocking(move || {
                ctx.store
                    .transact(|tx| ctx.append(tx, ActorKind::Adapter, body, &no_rules()))
                    .map_err(OrchestratorError::from)
            })
            .await
        };
        if let Err(e) = written {
            let f = failure("invalid_capabilities", &e.to_string());
            give_up(SessionOutcome::Failed, Some(f)).await?;
            return Err(OrchestratorError::LaunchFailed(e.to_string()));
        }

        // session/new.
        let new_session = tokio::select! {
            biased;
            () = aborted(&mut abort) => None,
            r = conn.new_session(&cfg.cwd) => Some(r),
        };
        let acp_session = match new_session {
            None => {
                give_up(SessionOutcome::Cancelled, None).await?;
                return Err(OrchestratorError::Aborted);
            }
            Some(Err(e)) => {
                let f = failure(launch_code(&e), &e.to_string());
                let message = f.message.clone().unwrap_or_default();
                give_up(SessionOutcome::Failed, Some(f)).await?;
                return Err(OrchestratorError::LaunchFailed(message));
            }
            Some(Ok(id)) => id,
        };
        if *abort.borrow() {
            give_up(SessionOutcome::Cancelled, None).await?;
            return Err(OrchestratorError::Aborted);
        }

        // S02 starting → idle (adapter), state read in the same transaction.
        let ready = {
            let ctx = ctx.clone();
            let mut rules = Rules::new();
            let external = (acp_session.0.chars().count() <= MAX_EXTERNAL_ID_CHARS)
                .then(|| ctx.clean(&acp_session.0, MAX_EXTERNAL_ID_CHARS, &mut rules));
            blocking(move || {
                ctx.store
                    .transact(|tx| {
                        let state = ctx.info(tx)?.state;
                        if state != SessionState::Starting {
                            return Ok(Some(state));
                        }
                        let mut p = change(
                            SessionState::Starting,
                            SessionState::Idle,
                            SessionTrigger::SessionReady,
                        );
                        p.external_session_id = external;
                        p.launch_method = Some(LaunchMethod::New);
                        ctx.append(tx, ActorKind::Adapter, state_body(p), &rules)?;
                        Ok(None)
                    })
                    .map_err(OrchestratorError::from)
            })
            .await
        };
        match ready {
            Ok(None) => {}
            Ok(Some(state)) => {
                conn.shutdown().await;
                return Err(OrchestratorError::NotIdle(state));
            }
            Err(e) => {
                let f = failure("launch_failed", &e.to_string());
                give_up(SessionOutcome::Failed, Some(f)).await?;
                return Err(e);
            }
        }

        let (unexpected, _) = watch::channel(None);
        let (loop_done, _) = watch::channel(false);
        let shared = Arc::new(Shared {
            ctx,
            conn,
            acp_session,
            handler,
            closing: Arc::new(AtomicBool::new(false)),
            cancel_ack: cfg.timeouts.cancel_ack,
            unexpected,
            loop_done,
            shutdown_lock: AsyncMutex::new(()),
        });
        let (cmds, cmd_rx) = mpsc::unbounded_channel();
        let event_loop = EventLoop {
            shared: Arc::clone(&shared),
            governor: Some(OutputGovernor::new(cfg.limits, cfg.on_limit)),
            limits: cfg.limits,
            on_limit: cfg.on_limit,
            started: Instant::now(),
            turn: None,
            dirty: false,
            cancel_sent: false,
            write_error: None,
            prompt: None,
            close_handled: false,
        };
        tokio::spawn(event_loop.run(rx, cmd_rx));
        Ok(SessionRuntime {
            shared,
            cmds,
            turn_lock: AsyncMutex::new(()),
        })
    }

    /// S05 `idle → active` + `session.prompt_submitted` (one transaction, persist_then_act), then
    /// the ACP prompt. Resolves after S09 / S15 (`turn_ended`) is committed.
    pub async fn prompt(
        &self,
        text: &str,
        origin: PromptOrigin,
    ) -> Result<(TurnId, StopReason), OrchestratorError> {
        let _turn = self.turn_lock.lock().await;
        if self.shared.closing.load(Ordering::SeqCst) || *self.shared.loop_done.borrow() {
            return Err(OrchestratorError::Closed);
        }
        let turn = TurnId::generate();
        let (actor, wire) = match origin {
            PromptOrigin::User => (ActorKind::User, WireOrigin::User),
            PromptOrigin::Orchestrator => (ActorKind::Orchestrator, WireOrigin::Orchestrator),
        };
        let not_idle = {
            let ctx = self.shared.ctx.clone();
            let raw = text.to_owned();
            let turn = turn.clone();
            blocking(move || {
                let red = ctx.redactor.redact_text(&raw);
                ctx.store
                    .transact(|tx| {
                        let state = ctx.info(tx)?.state;
                        if state != SessionState::Idle {
                            return Ok(Some(state));
                        }
                        let submitted =
                            EventBody::SessionPromptSubmitted(SessionPromptSubmittedPayload {
                                turn_id: turn.clone(),
                                origin: wire,
                                content: TextOrRef {
                                    text: Some(red.value.clone()),
                                    text_ref: None,
                                },
                                handoff_summary_id: None,
                            });
                        ctx.append(tx, actor, submitted, &red.applied)?;
                        let mut p = change(
                            SessionState::Idle,
                            SessionState::Active,
                            SessionTrigger::PromptSubmitted,
                        );
                        p.turn_id = Some(turn.clone());
                        ctx.append(tx, actor, state_body(p), &no_rules())?;
                        Ok(None)
                    })
                    .map_err(OrchestratorError::from)
            })
            .await?
        };
        if let Some(state) = not_idle {
            return Err(OrchestratorError::NotIdle(state));
        }
        let (reply, answer) = oneshot::channel();
        let cmd = LoopCmd::Prompt {
            turn: turn.clone(),
            text: text.to_owned(),
            reply,
        };
        if self.cmds.send(cmd).is_err() {
            return Err(OrchestratorError::Closed);
        }
        match answer.await {
            Ok(Ok(stop)) => Ok((turn, stop)),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(OrchestratorError::Closed),
        }
    }

    /// User cancel of the current turn: `handler.on_turn_cancel` first (persist), then
    /// `session/cancel` (§5A rows C1, C2). Not `active` / `awaiting_permission` → `Ok`, nothing
    /// sent. The turn then ends through `prompt` (S09 or S15, `stop_reason: cancelled`).
    pub async fn cancel(&self) -> Result<(), OrchestratorError> {
        self.shared.cancel_turn().await
    }

    /// Host-initiated close (§5A rows H1–H6). `outcome` is carried by the closing transition.
    /// Ends in `closed`; never writes S08/S12 and never reports through `unexpected_close`.
    /// `Err(ApprovalPending)` while an approval of this session is pending (nothing written).
    /// Idempotent.
    pub async fn shutdown(&self, outcome: SessionOutcome) -> Result<(), OrchestratorError> {
        let shared = &self.shared;
        let _serial = shared.shutdown_lock.lock().await;
        let info = shared.info().await?;
        if info.pending_approval.is_some() {
            return Err(OrchestratorError::ApprovalPending);
        }
        let mut state = info.state;
        if matches!(
            state,
            SessionState::Active | SessionState::AwaitingPermission
        ) {
            // H2 / H3: cancel, then wait for the turn end, the close, or `cancel_ack`.
            let _ = shared.conn.cancel(&shared.acp_session).await;
            self.wait_turn_end().await;
            let info = shared.info().await?;
            if info.pending_approval.is_some() {
                return Err(OrchestratorError::ApprovalPending);
            }
            state = info.state;
        }
        // Step 3: before any final-state write and before anything is stopped.
        shared.closing.store(true, Ordering::SeqCst);
        let mut handler_called = false;
        if state == SessionState::AwaitingPermission {
            // H3 timeout: stop the process, the handler writes S16, then S21 below.
            shared.conn.shutdown().await;
            shared
                .handler
                .on_session_closed(shared.ctx.session.clone(), CloseReason::ShutDown)
                .await;
            handler_called = true;
        }
        loop {
            let ctx = shared.ctx.clone();
            let unhandled =
                blocking(move || write_final(&ctx, outcome).map_err(OrchestratorError::from))
                    .await?;
            match unhandled {
                Some(SessionState::AwaitingPermission) if !handler_called => {
                    shared.conn.shutdown().await;
                    shared
                        .handler
                        .on_session_closed(shared.ctx.session.clone(), CloseReason::ShutDown)
                        .await;
                    handler_called = true;
                }
                _ => break,
            }
        }
        // Step 5: after the final state (persist_then_act). Its `Closed` is ignored (`closing`).
        shared.conn.shutdown().await;
        Ok(())
    }

    /// Waits until the session left `active` / `awaiting_permission`, the event loop ended (the
    /// connection closed), or `cancel_ack` elapsed.
    async fn wait_turn_end(&self) {
        let shared = &self.shared;
        let mut done = shared.loop_done.subscribe();
        let _ = tokio::time::timeout(shared.cancel_ack, async {
            loop {
                if *done.borrow_and_update() {
                    return;
                }
                match shared.info().await {
                    Ok(i)
                        if matches!(
                            i.state,
                            SessionState::Active | SessionState::AwaitingPermission
                        ) => {}
                    _ => return,
                }
                tokio::select! {
                    _ = done.changed() => {}
                    () = tokio::time::sleep(Duration::from_millis(25)) => {}
                }
            }
        })
        .await;
    }

    /// §5A row H5 without a runtime object (the host restarted; recovery left the session
    /// `disconnected`): S21 `disconnected → closed` (orchestrator; trigger `abandoned`, or
    /// `superseded` when `outcome == Superseded`) carrying `outcome`. `closed` / `failed` → `Ok`,
    /// nothing written; any other state → `Err(NotDisconnected)`. Idempotent. The store work
    /// runs on a blocking thread.
    pub async fn close_disconnected(
        store: Arc<Store>,
        session: &SessionId,
        outcome: SessionOutcome,
    ) -> Result<(), OrchestratorError> {
        let session = session.clone();
        blocking(move || {
            store
                .transact(|tx| {
                    let Some(info) = tx.session_info(&session)? else {
                        return Ok(Err(OrchestratorError::SessionNotFound));
                    };
                    match info.state {
                        SessionState::Disconnected => {}
                        SessionState::Closed | SessionState::Failed => return Ok(Ok(())),
                        _ => return Ok(Err(OrchestratorError::NotDisconnected)),
                    }
                    let trigger = if outcome == SessionOutcome::Superseded {
                        SessionTrigger::Superseded
                    } else {
                        SessionTrigger::Abandoned
                    };
                    let mut p = change(SessionState::Disconnected, SessionState::Closed, trigger);
                    p.outcome = Some(outcome);
                    let ev = new_event(
                        &store,
                        &info.project_id,
                        &info.task_id,
                        &session,
                        ActorKind::Orchestrator,
                        None,
                        &state_body(p),
                        &no_rules(),
                    );
                    tx.append(ev)?;
                    Ok(Ok(()))
                })
                .map_err(OrchestratorError::from)?
        })
        .await
    }

    /// `Some(reason)` after every close the event loop handled while `closing` was unset (after
    /// it wrote S08/S12/S19 or S13/S22/S24, or after `handler.on_session_closed` returned for an
    /// `awaiting_permission` session). Stays `None` after a host-initiated shutdown.
    pub fn unexpected_close(&self) -> watch::Receiver<Option<CloseReason>> {
        self.shared.unexpected.subscribe()
    }

    pub fn session_id(&self) -> &SessionId {
        &self.shared.ctx.session
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SessionState as S;
    use SessionTransitionId as Id;

    /// Every state × reason of §5A rows A1, A3 (written here) and A2, A4, C3, C4 (handler).
    #[test]
    fn close_transition_table() {
        let exited = CloseReason::ProcessExited { code: Some(4) };
        let killed = CloseReason::ProcessExited { code: None };
        let protocol = CloseReason::ProtocolError("x (-32700)".into());
        let too_long = CloseReason::LineTooLong;
        let shut = CloseReason::ShutDown;
        let expect = |state: SessionState, process: CloseAction, proto: CloseAction| {
            for r in [&exited, &killed, &shut] {
                assert_eq!(close_transition(state, r), process, "{state:?} {r:?}");
            }
            for r in [&protocol, &too_long] {
                assert_eq!(close_transition(state, r), proto, "{state:?} {r:?}");
            }
        };
        use CloseAction::{CallHandler, Nothing, Write};
        expect(S::Idle, Write(Id::S08), Write(Id::S22));
        expect(S::Active, Write(Id::S12), Write(Id::S13));
        expect(S::Suspended, Write(Id::S19), Write(Id::S24));
        expect(S::AwaitingPermission, CallHandler, CallHandler);
        for s in [S::Starting, S::Disconnected, S::Closed, S::Failed] {
            expect(s, Nothing, Nothing);
        }
        // Every state is covered above.
        assert_eq!(SessionState::ALL.len(), 8);
        // The edges are the transitions.json ones.
        assert_eq!(
            Id::S08.edge(),
            (S::Idle, S::Disconnected, SessionTrigger::ProcessExited)
        );
        assert_eq!(
            Id::S12.edge(),
            (S::Active, S::Disconnected, SessionTrigger::ProcessExited)
        );
        assert_eq!(
            Id::S19.edge(),
            (S::Suspended, S::Disconnected, SessionTrigger::ProcessExited)
        );
        assert_eq!(
            Id::S22.edge(),
            (S::Idle, S::Failed, SessionTrigger::ProtocolError)
        );
        assert_eq!(
            Id::S13.edge(),
            (S::Active, S::Failed, SessionTrigger::ProtocolError)
        );
        assert_eq!(
            Id::S24.edge(),
            (S::Suspended, S::Failed, SessionTrigger::ProtocolError)
        );
    }
}
