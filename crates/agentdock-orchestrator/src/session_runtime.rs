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
//! - Only the event loop sends `session/prompt` and `session/cancel`. It handles one command at
//!   a time: a prompt command checks `stopping`, writes S05 and sends the request (the first poll
//!   of the prompt future queues it on the connection) before the next command is looked at, so
//!   a `session/cancel` (user, governor limit, or `shutdown`'s H2) is always queued after the
//!   prompt it cancels, and no prompt is sent once `shutdown` set `stopping`.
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
use std::sync::{Arc, OnceLock};
use std::task::Poll;
use std::time::{Duration, Instant};

use agentdock_acp::{
    adapters::{check_agent_info, is_antigravity_id, ANTIGRAVITY_PERMISSION_MODE},
    AcpConnection, AcpError, AcpEvent, AcpSessionId, AcpTimeouts, ClientOptions, CloseReason,
    PermissionDecision, PermissionOptionView, PermissionTicket, StopReason,
};
use agentdock_core::output::{GovernorOutput, LimitAction, OutputGovernor, OutputLimits};
use agentdock_core::payload::common::{
    ArtifactRef, ContextWindow, Cost, CostBasis, Failure, TextOrRef, Usage, UsageReporter,
    UsageScope, UsageSource,
};
use agentdock_core::payload::session::{
    ConfigValue, ConfigValueStatus, OutputLimit, OutputLimitAction, PlanEntry,
    PromptOrigin as WireOrigin,
};
use agentdock_core::payload::{
    SessionCapabilitiesDetectedPayload, SessionConfigReportedPayload, SessionCreatedPayload,
    SessionMessageDeltaPayload, SessionOutputLimitedPayload, SessionPlanUpdatedPayload,
    SessionPromptSubmittedPayload, SessionStateChangedPayload, SessionToolCallPayload,
    UsageReportedPayload,
};
use agentdock_core::redact::{Redacted, RedactionRule, Redactor, REDACTION_POLICY_VERSION};
use agentdock_core::{
    Actor, ActorKind, AdapterId, EventBody, EventEnvelope, LaunchMethod, ProjectId, Redaction,
    SessionId, SessionOutcome, SessionRole, SessionState, SessionTrigger, TaskId, Timestamp,
    TurnId, UsageId,
};
use agentdock_policy::path_scope::WorkspaceScope;
use agentdock_process::AgentCommand;
use agentdock_store::{ArtifactStore, NewEvent, SessionInfo, Store, Tx};
use serde_json::{Map, Value};
use tokio::sync::{mpsc, oneshot, watch, Mutex as AsyncMutex};

use crate::acp_map::{self, Mapped};
use crate::bound::{self, bound_within};
use crate::client_fs::{ClientFsService, FsHook};
use crate::config_snapshot;
use crate::error::{DispatchRefusal, OrchestratorError};
use crate::mode_guard::ModeGuard;
use crate::reported_changes::{ReportedCall, ReportedCalls};

/// Flush timer of the event loop (`governor.tick`).
const TICK: Duration = Duration::from_millis(50);
/// Consecutive `session/update`s handled in one blocking call.
const UPDATE_BATCH: usize = 256;
/// ACP `auth_required` (JSON-RPC error code) as the answer to a prompt.
const ACP_AUTH_REQUIRED: i64 = -32000;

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
    /// `_meta` of the request, untrusted.
    pub meta: Option<Value>,
    /// The changes earlier updates of this tool call reported, untrusted and for display only: it
    /// must never reach the classifier or a policy rule (#253).
    pub reported: Option<ReportedCall>,
    pub connection: Arc<AcpConnection>,
}

/// Asked right before every prompt that is not the user's (P3-12 `dispatch_allowed`); runs on a
/// blocking thread.
pub type DispatchGate = Arc<dyn Fn() -> Result<(), DispatchRefusal> + Send + Sync>;

/// Failure code of a session that could not be kept in its required mode, and the text of its
/// `CloseReason::ProtocolError`.
pub(crate) const MODE_RESET_FAILED: &str = "agent_mode_reset_failed";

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
    /// The app's redactor. The session redacts with it plus `known_secrets`, as one redactor.
    pub redactor: Arc<Redactor>,
    /// Auth environment values of this adapter (8 characters or more), never logged. Scrubbed
    /// from the stored text and from the string values of stored JSON (`Redactor::redact_json`,
    /// P2-7); JSON object keys are stored as they are (not redacted).
    pub known_secrets: Vec<String>,
    /// `AcpTimeouts::default()` in the product (30 s, 30 s, 10 s); tests shorten `cancel_ack`.
    pub timeouts: AcpTimeouts,
    /// The session this one replaces after a pause, crash or agent exit (§5A row H9).
    pub supersedes_session_id: Option<SessionId>,
    /// `AdapterConfig::permission_mode` (P3-10): set with `session/set_mode` (or the agent's
    /// `mode` config option) before the session is ready; a mode the agent does not offer fails
    /// the launch. `None`: AgentDock sets no mode (the agent's own default applies). Two kinds of
    /// session ignore it: those of a built-in Antigravity id always run in `default` mode (P3-12),
    /// other review sessions in `read-only` or `default`, whichever the agent offers.
    pub permission_mode: Option<String>,
    /// `AdapterConfig::client_fs` (P4-6a): passed to `AcpConnection::start`; the requests are
    /// handled by [`ClientFsService`] (P4-6b).
    pub client_fs: bool,
    /// Workspace-relative paths an ACP fs write may never change, besides the fixed list of
    /// `agentdock_policy::is_protected_write`: the effective P3-9 trust rules of this launch
    /// ([`crate::client_fs::agent_config_paths`]). Resolved values, never a rules file the
    /// runtime would read later. Empty: only the fixed list (agent config directories,
    /// `is_policy_file`, `.gitmodules`) is protected.
    pub agent_config_paths: Vec<String>,
    /// `None` only where nothing but the user sends prompts (tests).
    pub dispatch_gate: Option<DispatchGate>,
}

/// Who submitted a prompt; the actor of `session.prompt_submitted` and S05.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptOrigin {
    User,
    Orchestrator,
    /// The first prompt of a session that replaces an earlier one (actor `orchestrator`,
    /// `origin: handoff`).
    Handoff,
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
    /// `Shared::closing` (the same flag): once it is set, event-loop output is only written while
    /// a turn is still running (see `write_all`).
    closing: Arc<AtomicBool>,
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

    /// Redacts and bounds one agent string to `max_chars` (the schema `maxLength` of its field,
    /// see [`crate::bound`]; the truncation marker counts); the rules that fired go to `rules`,
    /// which the caller must put into the `redaction.applied_rules` of the event it writes.
    fn clean(&self, text: &str, max_chars: usize, rules: &mut Rules) -> String {
        clean_with(&self.redactor, text, max_chars, rules)
    }

    /// [`Self::clean`] for an error of the connection, the reason in the agent's `error.data`
    /// included.
    fn clean_error(&self, e: &AcpError, rules: &mut Rules) -> String {
        bounded(e.redacted_text(&self.redactor), bound::ERROR_MESSAGE, rules)
    }

    /// One transaction with the event-loop output `items` in order; nothing for an empty list.
    /// Nothing is written (late agent output must not follow the end of its turn or the final
    /// state) when the session, read in the same transaction, is `closed` / `failed`, or when
    /// `shutdown` set `closing` and no turn is running any more (`suspended` after S11, `idle`
    /// before S06). While `shutdown` waits for a running turn (H2), its text is still written.
    /// The dropped events are counted in a warning (no agent text in it).
    fn write_all(&self, items: Vec<(ActorKind, EventBody, Rules)>) -> StoreResult<()> {
        self.write_all_counted(items).map(|_| ())
    }

    /// [`Self::write_all`], and whether every item was written (`false`: the whole list was
    /// dropped, or a `session.config_reported` was left out).
    fn write_all_counted(&self, items: Vec<(ActorKind, EventBody, Rules)>) -> StoreResult<bool> {
        if items.is_empty() {
            return Ok(true);
        }
        let count = items.len();
        let (dropped, all_written) = self.store.transact(|tx| {
            let state = self.info(tx)?.state;
            let in_turn = matches!(
                state,
                SessionState::Active | SessionState::AwaitingPermission
            );
            if matches!(state, SessionState::Closed | SessionState::Failed)
                || (self.closing.load(Ordering::SeqCst) && !in_turn)
            {
                return Ok((true, false));
            }
            let mut all_written = true;
            for (actor, body, rules) in items {
                // `session.config_reported{agent_update}` is accepted only while the session is
                // idle, active or awaiting_permission (P2-8 §5); otherwise it is left out alone.
                let live = matches!(state, SessionState::Idle) || in_turn;
                if matches!(body, EventBody::SessionConfigReported(_)) && !live {
                    all_written = false;
                    continue;
                }
                self.append(tx, actor, body, &rules)?;
            }
            Ok((false, all_written))
        })?;
        if dropped {
            tracing::warn!(
                session_id = %self.session.as_str(),
                events = count,
                "agent output after the session was closed was not written"
            );
        }
        Ok(all_written)
    }
}

/// [`Ctx::clean`] without a `Ctx`.
fn clean_with(redactor: &Redactor, text: &str, max_chars: usize, rules: &mut Rules) -> String {
    bounded(redactor.redact_text(text), max_chars, rules)
}

fn bounded(red: Redacted<String>, max_chars: usize, rules: &mut Rules) -> String {
    rules.extend(red.applied);
    let (bounded, cut) = bound_within(&red.value, max_chars);
    if cut {
        rules.insert(RedactionRule::Truncated);
    }
    bounded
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

/// The kind of a store error, for logs (store messages can quote refused payload details).
fn store_error_kind(e: &agentdock_store::Error) -> &'static str {
    use agentdock_store::Error as E;
    match e {
        E::Rejected(_) => "rejected",
        E::Busy => "busy",
        E::Sqlite(_) => "sqlite",
        E::Io(_) => "io",
        _ => "other",
    }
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
                // Outside a turn there is nothing to cancel: the governor only stops storing
                // text until the next turn starts, which is a truncation.
                let action = match (turn, action) {
                    (None, LimitAction::TurnCancelled) => OutputLimitAction::Truncated,
                    (_, a) => acp_map::limit_action(a),
                };
                let body = EventBody::SessionOutputLimited(SessionOutputLimitedPayload {
                    turn_id: turn.cloned(),
                    limit: acp_map::limit(limit),
                    action,
                    dropped_bytes: Some(dropped_bytes),
                });
                Some((ActorKind::Orchestrator, body, no_rules()))
            }
        })
        .collect()
}

/// Starts a new turn on `g`: flushes the text received between turns and clears every per-turn
/// state (limits fired, stopped, cancel requested), so a limit that fired between turns does
/// not stop or cancel the new turn. The outputs carry no turn.
fn reset_for_turn(g: &mut OutputGovernor, redactor: &Redactor) -> Vec<GovernorOutput> {
    g.end_turn(redactor)
}

/// A non-text update → its event. Raw tool I/O is redacted and stored only as an artifact. If
/// the artifact cannot be written, the tool call is still recorded (without `raw_io`, so the
/// state of the tool call is never lost) and the artifact error is returned next to it.
fn other_item(
    ctx: &Ctx,
    turn: Option<&TurnId>,
    mapped: Mapped,
) -> (Option<(ActorKind, EventBody, Rules)>, Option<String>) {
    let mut rules = Rules::new();
    let mut error = None;
    let body = match mapped {
        Mapped::ToolCall(t) => {
            let mut io_rules = Rules::new();
            let raw_io = match raw_io_artifact(ctx, t.raw_input, t.raw_output, &mut io_rules) {
                Ok(r) => {
                    rules.extend(io_rules);
                    r
                }
                Err(e) => {
                    error = Some(format!("raw I/O artifact: {e}"));
                    None
                }
            };
            EventBody::SessionToolCall(SessionToolCallPayload {
                turn_id: turn.cloned(),
                tool_call_id: ctx.clean(&t.tool_call_id, bound::TOOL_CALL_ID, &mut rules),
                title: t.title.map(|s| ctx.clean(&s, bound::TEXT, &mut rules)),
                kind: t.kind,
                status: t.status,
                locations: t.locations.map(|paths| {
                    paths
                        .iter()
                        .map(|p| ctx.clean(p, bound::LOCATION, &mut rules))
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
                    content: ctx.clean(&e.content, bound::TEXT, &mut rules),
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
                    unit: ctx.clean(&currency, bound::COST_UNIT, &mut rules),
                    basis: CostBasis::Reported,
                }),
                estimator: None,
            },
        }),
        // `Config` is handled by `on_updates` (it needs the previous snapshot).
        Mapped::Text { .. } | Mapped::Config(_) | Mapped::Ignored => return (None, None),
    };
    (Some((ActorKind::Adapter, body, rules)), error)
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
    role: SessionRole,
    fs: Arc<ClientFsService>,
    /// The session cwd (P4-6 §5 step 1b); `None` when it vanished before the launch finished.
    fs_scope: Option<Arc<WorkspaceScope>>,
    /// Set by `shutdown` before its first final-state write (§5 step 9.3).
    closing: Arc<AtomicBool>,
    /// Set by `shutdown` first: from then on the event loop sends no `session/prompt` (a prompt
    /// command is refused with `Closed`, nothing written) and forwards no permission request.
    /// Never cleared, also not after `Err(ApprovalPending)`.
    stopping: Arc<AtomicBool>,
    /// The turn the event loop is running (set when its prompt starts, cleared when it ends or
    /// the connection closes). Read before the handler is called for a cancel; the event loop
    /// checks its own turn again before it sends `session/cancel`.
    current_turn: std::sync::Mutex<Option<TurnId>>,
    waiting: Arc<WaitingPrompts>,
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

    fn current_turn(&self) -> Option<TurnId> {
        self.current_turn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn set_current_turn(&self, turn: Option<TurnId>) {
        *self
            .current_turn
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = turn;
    }

    /// §5A rows C1 / C2 step 2: the checks and the handler before `session/cancel`. True when
    /// the event loop should now send `session/cancel` for `target` (it checks the turn again).
    /// `target`: only that turn (a governor cancel must not hit a later turn). `closing` and the
    /// target are checked again after every await.
    async fn before_cancel(&self, target: Option<&TurnId>) -> Result<bool, OrchestratorError> {
        let gone = || {
            self.closing.load(Ordering::SeqCst)
                || target.is_some_and(|t| self.current_turn().as_ref() != Some(t))
        };
        if gone() {
            return Ok(false);
        }
        let info = self.info().await?;
        if gone()
            || !matches!(
                info.state,
                SessionState::Active | SessionState::AwaitingPermission
            )
        {
            return Ok(false);
        }
        self.handler.on_turn_cancel(self.ctx.session.clone()).await;
        Ok(!gone())
    }

    /// Redacted and bounded error text; the rules that fired go to `rules` (put them into the
    /// event that stores the text; for text that is only returned, they can be dropped).
    fn redacted(&self, text: &str, rules: &mut Rules) -> String {
        self.ctx.clean(text, bound::ERROR_MESSAGE, rules)
    }
}

#[derive(Default)]
struct WaitState {
    withdrawn: AtomicBool,
    /// Set once the S05 is committed, before the prompt stops waiting.
    turn: OnceLock<TurnId>,
}

/// The prompts whose turn has not started.
#[derive(Default)]
struct WaitingPrompts(std::sync::Mutex<Vec<Arc<WaitState>>>);

impl WaitingPrompts {
    fn list(&self) -> std::sync::MutexGuard<'_, Vec<Arc<WaitState>>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// The prompts that waited at one look ([`SessionRuntime::waiting_prompts`]).
#[derive(Default)]
pub(crate) struct SeenPrompts(Vec<Arc<WaitState>>);

impl SeenPrompts {
    pub(crate) fn any(&self) -> bool {
        !self.0.is_empty()
    }
}

/// A prompt on its way ([`SessionRuntime::announce_prompt`]). It stops waiting only after its S05
/// is committed, it is refused or it can only be refused ([`SessionRuntime::withdraw_waiting`]):
/// whoever sees no waiting prompt and *then* reads an idle session knows that no earlier prompt can
/// still start a turn.
pub(crate) struct WaitingPrompt {
    all: Arc<WaitingPrompts>,
    state: Arc<WaitState>,
}

impl WaitingPrompt {
    fn withdrawn(&self) -> bool {
        self.state.withdrawn.load(Ordering::SeqCst)
    }
}

impl Drop for WaitingPrompt {
    fn drop(&mut self) {
        self.all
            .list()
            .retain(|state| !Arc::ptr_eq(state, &self.state));
    }
}

/// A prompt as the event loop gets it.
struct PromptJob {
    turn: TurnId,
    text: String,
    origin: PromptOrigin,
    waiting: WaitingPrompt,
    reply: oneshot::Sender<Result<StopReason, OrchestratorError>>,
}

impl PromptJob {
    fn refuse(self, why: OrchestratorError) {
        drop(self.waiting);
        let _ = self.reply.send(Err(why));
    }
}

enum LoopCmd {
    /// S05 + `session/prompt`, or `Closed` once `stopping` is set.
    Prompt(PromptJob),
    /// Refuses the deferred prompt if it is withdrawn.
    Withdraw { reply: oneshot::Sender<()> },
    /// `session/cancel` for the running turn (`target`: only if it is that turn), after
    /// [`Shared::before_cancel`].
    Cancel {
        target: Option<TurnId>,
        reply: oneshot::Sender<Result<(), OrchestratorError>>,
    },
    /// `shutdown` (after `stopping` is set): a running turn gets `session/cancel` (H2 / H3);
    /// between turns the governor's buffered text is flushed (the session ends). Answers whether
    /// a turn was running.
    Stop { reply: oneshot::Sender<bool> },
}

type PromptFut = Pin<Box<dyn Future<Output = Result<StopReason, AcpError>> + Send>>;
type ModeFut = Pin<Box<dyn Future<Output = Result<(), AcpError>> + Send>>;

/// Polls `fut` once, which queues its request on the connection's outgoing channel (FIFO) before
/// the caller does anything else.
async fn queued<T: Send + 'static>(
    mut fut: Pin<Box<dyn Future<Output = T> + Send>>,
) -> Pin<Box<dyn Future<Output = T> + Send>> {
    match std::future::poll_fn(|cx| Poll::Ready(fut.as_mut().poll(cx))).await {
        Poll::Ready(res) => Box::pin(std::future::ready(res)),
        Poll::Pending => fut,
    }
}

/// Sets the session mode `mode`: `session/set_mode`, or the agent's `mode` config option `option`.
async fn set_session_mode(
    conn: &AcpConnection,
    session: &AcpSessionId,
    option: Option<&str>,
    mode: &str,
) -> Result<(), AcpError> {
    match option {
        None => conn.set_mode(session, mode).await,
        Some(id) => conn.set_mode_config_option(session, id, mode).await,
    }
}

struct InFlight {
    reply: oneshot::Sender<Result<StopReason, OrchestratorError>>,
    fut: PromptFut,
}

/// Keeps an Antigravity session (P3-12) or a review session in `mode`.
struct KeepMode {
    guard: ModeGuard,
    mode: &'static str,
    /// The `mode` config option that sets it; `None`: `session/set_mode`.
    option: Option<String>,
    reset: Option<ModeFut>,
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
    /// Governor cancels whose handler step is done: send `session/cancel` for that turn.
    governor_cancel_tx: mpsc::UnboundedSender<TurnId>,
    /// The latest config snapshot as the agent reported it (raw, before redaction; P3-10b).
    config: Option<SessionConfigReportedPayload>,
    dispatch_gate: Option<DispatchGate>,
    keep_mode: Option<KeepMode>,
    /// Waits until the session is back in its required mode.
    deferred: Option<PromptJob>,
    /// Of the running turn only (#253).
    reported: ReportedCalls,
}

enum Next {
    Turn(Result<StopReason, AcpError>),
    ModeReset(Result<(), AcpError>),
    Deferred,
    Event(Option<AcpEvent>),
    Cmd(Option<LoopCmd>),
    GovernorCancel(TurnId),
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
        mut governor_cancels: mpsc::UnboundedReceiver<TurnId>,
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
            let start_deferred = self.deferred.is_some() && !self.away_from_mode();
            let next = {
                let prompt = &mut self.prompt;
                let reset = self.keep_mode.as_mut().and_then(|k| k.reset.as_mut());
                let has_reset = reset.is_some();
                tokio::select! {
                    biased;
                    res = async {
                        match prompt.as_mut() {
                            Some(p) => p.fut.as_mut().await,
                            None => std::future::pending().await,
                        }
                    }, if has_prompt => Next::Turn(res),
                    res = async {
                        match reset {
                            Some(fut) => fut.as_mut().await,
                            None => std::future::pending().await,
                        }
                    }, if has_reset => Next::ModeReset(res),
                    ev = rx.recv() => Next::Event(ev),
                    // After the events: a mode report that is already queued comes first.
                    () = std::future::ready(()), if start_deferred => Next::Deferred,
                    cmd = cmds.recv() => Next::Cmd(cmd),
                    Some(turn) = governor_cancels.recv() => Next::GovernorCancel(turn),
                    _ = tick.tick() => Next::Tick,
                }
            };
            match next {
                Next::Turn(res) => {
                    if self.on_turn_result(res, &mut rx, &mut stashed).await {
                        break;
                    }
                }
                Next::ModeReset(res) => {
                    // The reports sent before the answer belong to the reset it answers.
                    self.drain_events(&mut rx, &mut stashed).await;
                    self.on_mode_reset(res).await;
                }
                Next::Deferred => {
                    if let Some(job) = self.deferred.take() {
                        self.start_prompt(job).await;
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
                Next::Cmd(Some(LoopCmd::Prompt(job))) => {
                    // Refusals need no mode: `start_prompt` answers them at once.
                    let refused = self.close_handled
                        || self.prompt.is_some()
                        || job.waiting.withdrawn()
                        || self.shared.stopping.load(Ordering::SeqCst);
                    if refused || !self.away_from_mode() {
                        self.start_prompt(job).await;
                    } else if self.deferred.is_some() {
                        // Only after a dropped `prompt`: its turn is still to run.
                        job.refuse(OrchestratorError::NotIdle(SessionState::Active));
                    } else {
                        self.deferred = Some(job);
                    }
                }
                Next::Cmd(Some(LoopCmd::Withdraw { reply })) => {
                    if let Some(job) = self.deferred.take_if(|job| job.waiting.withdrawn()) {
                        job.refuse(OrchestratorError::Withdrawn);
                    }
                    let _ = reply.send(());
                }
                Next::Cmd(Some(LoopCmd::Cancel { target, reply })) => {
                    let _ = reply.send(self.send_cancel(target.as_ref()).await);
                }
                Next::Cmd(Some(LoopCmd::Stop { reply })) => {
                    let running = self.on_stop().await;
                    let _ = reply.send(running);
                }
                Next::GovernorCancel(turn) => {
                    let _ = self.send_cancel(Some(&turn)).await;
                }
                // The runtime object was dropped: stop; dropping the connection ends the
                // process tree (like a host exit; recovery fixes the stored state).
                Next::Cmd(None) => break,
                Next::Tick => self.on_tick().await,
            }
        }
        self.answer_prompt_closed();
        self.shared.loop_done.send_replace(true);
    }

    /// Handles every event that is already queued. A queued `Closed` is left in `stashed`: it
    /// happened after the answer the caller is about to handle.
    async fn drain_events(
        &mut self,
        rx: &mut mpsc::Receiver<AcpEvent>,
        stashed: &mut Option<AcpEvent>,
    ) {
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
                meta,
                ..
            } => {
                self.on_permission(ticket, tool_call, options, meta).await;
                false
            }
            // Spawned, never awaited here: file I/O and the store write must not hold up the
            // session's other updates.
            AcpEvent::FsRequested {
                ticket, request, ..
            } => {
                let shared = Arc::clone(&self.shared);
                let turn = self.turn.clone();
                tokio::spawn(async move {
                    shared
                        .fs
                        .handle(
                            &shared.ctx.task,
                            &shared.ctx.session,
                            shared.role,
                            turn.as_ref(),
                            shared.fs_scope.clone(),
                            &shared.conn,
                            ticket,
                            request,
                        )
                        .await;
                });
                false
            }
            AcpEvent::Closed { reason } => {
                self.on_closed(reason, None).await;
                true
            }
        }
    }

    async fn on_updates(&mut self, batch: Vec<Value>) {
        let other_modes: Vec<String> = match &mut self.keep_mode {
            Some(k) => batch.iter().filter_map(|u| k.guard.observe(u)).collect(),
            None => Vec::new(),
        };
        for update in &batch {
            self.reported.observe(update);
        }
        let turn = self.turn.clone();
        let now = self.now_ms();
        // `config` is the last snapshot written to the store: a snapshot that was not written
        // (write error, or left out by `write_all_counted`) must not become the base of the next
        // comparison, or the change it carried would never be recorded.
        let written = self.config.clone();
        let mut config = self.config.clone();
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
                        // P3-10b: a new snapshot only when one of the four values changed (also
                        // after redaction and bounding).
                        Mapped::Config(raw) => {
                            let Some(prev) = config.as_ref() else {
                                continue;
                            };
                            let Some(next) = config_snapshot::apply_update(prev, &raw) else {
                                continue;
                            };
                            let (old, _) = clean_config(&ctx.redactor, prev);
                            let (new, rules) = clean_config(&ctx.redactor, &next);
                            config = Some(next);
                            let changed = new.permission_mode != old.permission_mode
                                || new.model != old.model
                                || new.effort != old.effort
                                || new.agent_version != old.agent_version;
                            if changed {
                                // Text first, so the order of the agent's updates is kept.
                                let outs = g.before_other_event(now, &ctx.redactor);
                                pending.extend(output_items(
                                    turn.as_ref(),
                                    outs,
                                    g.dropped_bytes(),
                                ));
                                let body = EventBody::SessionConfigReported(new);
                                pending.push((ActorKind::Adapter, body, rules));
                            }
                        }
                        other => {
                            // Text first, so the order of the agent's updates is kept.
                            let outs = g.before_other_event(now, &ctx.redactor);
                            pending.extend(output_items(turn.as_ref(), outs, g.dropped_bytes()));
                            let (item, error) = other_item(ctx, turn.as_ref(), other);
                            pending.extend(item);
                            if let Some(e) = error {
                                first_error.get_or_insert(e);
                            }
                        }
                    }
                }
                let config = match ctx.write_all_counted(pending) {
                    Ok(true) => config,
                    Ok(false) => written,
                    Err(e) => {
                        first_error.get_or_insert(e.to_string());
                        written
                    }
                };
                (first_error, pushed, g.cancel_requested(), config)
            })
            .await;
        if let Some((error, pushed, cancel, config)) = result {
            self.config = config;
            if let Some(e) = error {
                self.note_error(e);
            }
            self.dirty |= pushed;

            self.after_governor(cancel);
        }
        if !other_modes.is_empty() && !self.close_handled {
            self.back_to_mode(&other_modes).await;
        }
    }

    fn away_from_mode(&self) -> bool {
        self.keep_mode.as_ref().is_some_and(|k| k.guard.away())
    }

    /// The agent reported `modes` other than the required one. Sends the reset, or ends the
    /// session once the resets are used up.
    async fn back_to_mode(&mut self, modes: &[String]) {
        let Some(keep) = &self.keep_mode else {
            return;
        };
        for mode in modes {
            tracing::warn!(
                adapter_id = %self.shared.ctx.adapter.as_str(),
                session_id = %self.shared.ctx.session.as_str(),
                mode = ?self.shared.ctx.clean(mode, bound::CONFIG_VALUE, &mut Rules::new()),
                required = keep.mode,
                "the agent left the required mode"
            );
        }
        if keep.guard.exhausted() {
            let why = format!(
                "the agent keeps switching to a mode other than {}",
                keep.mode
            );
            self.fail_mode(&why).await;
        } else {
            self.send_mode_reset().await;
        }
    }

    async fn send_mode_reset(&mut self) {
        let Some(keep) = self.keep_mode.as_mut() else {
            return;
        };
        if !keep.guard.start() {
            return;
        }
        let conn = Arc::clone(&self.shared.conn);
        let session = self.shared.acp_session.clone();
        let (option, mode) = (keep.option.clone(), keep.mode);
        // Never awaited here: while this loop waits, the agent's updates and the answer itself
        // would back up.
        let reset: ModeFut =
            Box::pin(
                async move { set_session_mode(&conn, &session, option.as_deref(), mode).await },
            );
        keep.reset = Some(queued(reset).await);
    }

    async fn on_mode_reset(&mut self, res: Result<(), AcpError>) {
        let Some(keep) = self.keep_mode.as_mut() else {
            return;
        };
        keep.reset = None;
        if self.close_handled {
            return;
        }
        match res {
            Ok(()) if keep.guard.accepted() => {
                let (mode, by_option) = (keep.mode, keep.option.is_some());
                self.record_required_mode(mode, by_option).await;
            }
            Ok(()) => self.send_mode_reset().await,
            // The `Closed` event follows.
            Err(AcpError::Closed) => {}
            Err(e) => self.fail_mode(&e.to_string()).await,
        }
    }

    /// The agent accepted the reset: the stored snapshot says `mode` again.
    async fn record_required_mode(&mut self, mode: &str, by_option: bool) {
        let Some(prev) = &self.config else {
            return;
        };
        let Some(next) = config_snapshot::mode_was_set(prev, mode, by_option) else {
            return;
        };
        let turn = self.turn.clone();
        let now = self.now_ms();
        let raw = next.clone();
        let result = self
            .with_governor(move |g, ctx| {
                let outs = g.before_other_event(now, &ctx.redactor);
                let mut items = output_items(turn.as_ref(), outs, g.dropped_bytes());
                let (clean, rules) = clean_config(&ctx.redactor, &raw);
                let body = EventBody::SessionConfigReported(clean);
                items.push((ActorKind::Adapter, body, rules));
                (ctx.write_all_counted(items), g.cancel_requested())
            })
            .await;
        if let Some((written, cancel)) = result {
            match written {
                Ok(true) => self.config = Some(next),
                Ok(false) => {}
                Err(e) => self.note_error(e.to_string()),
            }
            self.after_governor(cancel);
        }
    }

    /// The session cannot be kept in its required mode: it ends like any protocol error (S13 / S22 /
    /// S23, then the process is stopped), so nothing runs in a mode the user did not choose.
    async fn fail_mode(&mut self, why: &str) {
        let mut rules = Rules::new();
        let failure = Failure {
            code: MODE_RESET_FAILED.to_owned(),
            message: Some(self.shared.redacted(why, &mut rules)),
        };
        let reason = CloseReason::ProtocolError(MODE_RESET_FAILED.to_owned());
        self.on_closed(reason, Some((failure, rules))).await;
    }

    async fn on_permission(
        &mut self,
        ticket: PermissionTicket,
        tool_call: Value,
        options: Vec<PermissionOptionView>,
        meta: Option<Value>,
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
        if shared.stopping.load(Ordering::SeqCst) {
            // `shutdown` began: no approval may be created any more. The agent asked after the
            // turn's `session/cancel` was queued (or is about to be); refused like §5A row C5.
            let answered = shared
                .conn
                .respond_permission(ticket, PermissionDecision::Cancelled);
            tracing::warn!(
                session_id = %shared.ctx.session.as_str(),
                answered = answered.is_ok(),
                "permission request after shutdown began answered cancelled, nothing recorded"
            );
            return;
        }
        match self.turn.clone() {
            Some(turn_id) => {
                let reported = tool_call
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .and_then(|id| self.reported.for_call(id));
                let ctx = PermissionContext {
                    task_id: shared.ctx.task.clone(),
                    session_id: shared.ctx.session.clone(),
                    turn_id,
                    ticket,
                    tool_call,
                    options,
                    meta,
                    reported,
                    connection: Arc::clone(&shared.conn),
                };
                let handler = Arc::clone(&shared.handler);
                // Never awaited here: the user may take minutes to decide.
                tokio::spawn(async move { handler.on_permission(ctx).await });
            }
            // Outside a turn nothing can be approved; nothing is recorded (§5A row C5).
            None => {
                let answered = shared
                    .conn
                    .respond_permission(ticket, PermissionDecision::Cancelled);
                tracing::warn!(
                    session_id = %shared.ctx.session.as_str(),
                    answered = answered.is_ok(),
                    "permission request outside a turn answered cancelled, nothing recorded (P4-3 §5A row C5)"
                );
            }
        }
    }

    /// Timer: flushes buffers older than `flush_interval_ms`. The governor keeps its carried tail
    /// (`carry_chars`), also between turns: it is flushed when the next turn starts or the
    /// session ends (`on_stop`, `on_closed`), so a secret split across chunks with a pause in
    /// between is still redacted, and the text between two turns shares one budget.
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
    /// same path as a user cancel (handler first, then `session/cancel` sent by this loop),
    /// without waiting here. Outside a turn there is nothing to cancel (the limit was stored as
    /// `truncated`); the cancel names its turn and does nothing once another turn runs.
    fn after_governor(&mut self, cancel_requested: bool) {
        let Some(turn) = self.turn.clone() else {
            return;
        };
        if cancel_requested && !self.cancel_sent {
            self.cancel_sent = true;
            let shared = Arc::clone(&self.shared);
            let tx = self.governor_cancel_tx.clone();
            tokio::spawn(async move {
                if matches!(shared.before_cancel(Some(&turn)).await, Ok(true)) {
                    let _ = tx.send(turn);
                }
            });
        }
    }

    fn set_turn(&mut self, turn: Option<TurnId>) {
        self.reported.clear();
        self.shared.set_current_turn(turn.clone());
        self.turn = turn;
    }

    /// The only place `session/cancel` is sent for a running turn (user cancel, governor limit;
    /// `on_stop` for `shutdown`). Nothing is sent when no turn runs, `target` names another
    /// turn, or `closing` is set.
    async fn send_cancel(&mut self, target: Option<&TurnId>) -> Result<(), OrchestratorError> {
        let running = self.prompt.is_some() && self.turn.is_some();
        if !running
            || self.shared.closing.load(Ordering::SeqCst)
            || target.is_some_and(|t| self.turn.as_ref() != Some(t))
        {
            return Ok(());
        }
        match self.shared.conn.cancel(&self.shared.acp_session).await {
            Ok(()) | Err(AcpError::Closed) => Ok(()),
            Err(e) => Err(OrchestratorError::Agent(
                self.shared.ctx.clean_error(&e, &mut Rules::new()),
            )),
        }
    }

    /// `LoopCmd::Stop` (`stopping` is already set, so no prompt is sent any more). A running
    /// turn gets `session/cancel` (§5A H2 / H3), queued after its `session/prompt`; returns
    /// true. Between turns the session ends: the governor's buffered text, the carried tail
    /// included, is flushed without `turn_id`; returns false.
    async fn on_stop(&mut self) -> bool {
        if self.prompt.is_some() && self.turn.is_some() {
            let _ = self.shared.conn.cancel(&self.shared.acp_session).await;
            return true;
        }
        if self.close_handled {
            return false;
        }
        let flushed = self
            .with_governor(|g, ctx| {
                let outs = g.end_turn(&ctx.redactor);
                ctx.write_all(output_items(None, outs, g.dropped_bytes()))
                    .err()
                    .map(|e| store_error_kind(&e))
            })
            .await;
        if let Some(Some(kind)) = flushed {
            tracing::warn!(
                session_id = %self.shared.ctx.session.as_str(),
                error = kind,
                "text received after the last turn could not be written"
            );
        }
        self.dirty = false;
        false
    }

    /// `LoopCmd::Prompt`: the only place a turn starts and `session/prompt` is sent.
    ///
    /// Refused with `Closed`, nothing written, once `stopping` / `closing` is set or a close was
    /// handled; `Withdrawn` once it is withdrawn; `NotIdle` while a turn runs (for example the
    /// turn of a dropped `prompt`).
    /// Otherwise, in order: the text received between turns is flushed (no `turn_id`) and the
    /// governor's per-turn state is reset; a prompt that is not the user's asks the dispatch
    /// gate (`DispatchRefused`: nothing written or sent); S05 + `prompt_submitted` in one transaction (state and
    /// `stopping` read inside: persist_then_act); then the prompt future is polled once, which
    /// queues `session/prompt` on the connection before this loop looks at its next command.
    async fn start_prompt(&mut self, job: PromptJob) {
        if self.close_handled
            || self.shared.stopping.load(Ordering::SeqCst)
            || self.shared.closing.load(Ordering::SeqCst)
        {
            job.refuse(OrchestratorError::Closed);
            return;
        }
        if job.waiting.withdrawn() {
            job.refuse(OrchestratorError::Withdrawn);
            return;
        }
        if self.prompt.is_some() {
            let state = self
                .shared
                .info()
                .await
                .map_or(SessionState::Active, |i| i.state);
            job.refuse(OrchestratorError::NotIdle(state));
            return;
        }
        let stopping = Arc::clone(&self.shared.stopping);
        let (t, raw, origin) = (job.turn.clone(), job.text.clone(), job.origin);
        let gate = self
            .dispatch_gate
            .clone()
            .filter(|_| origin != PromptOrigin::User);
        let result = self
            .with_governor(move |g, ctx| {
                let outs = reset_for_turn(g, &ctx.redactor);
                let flushed = ctx
                    .write_all(output_items(None, outs, g.dropped_bytes()))
                    .err()
                    .map(|e| store_error_kind(&e));
                let submitted = match gate.map_or(Ok(()), |gate| gate()) {
                    Ok(()) => write_prompt_submitted(ctx, &stopping, &t, &raw, origin),
                    Err(refusal) => Ok(Some(OrchestratorError::DispatchRefused(refusal))),
                };
                (flushed, submitted)
            })
            .await;
        self.dirty = false;
        let submitted = match result {
            Some((flushed, submitted)) => {
                if let Some(kind) = flushed {
                    tracing::warn!(
                        session_id = %self.shared.ctx.session.as_str(),
                        error = kind,
                        "text received between turns could not be written"
                    );
                }
                submitted.map_err(OrchestratorError::from)
            }
            None => Err(OrchestratorError::Internal("governor task failed".into())),
        };
        match submitted {
            Ok(None) => {}
            Ok(Some(refused)) | Err(refused) => {
                job.refuse(refused);
                return;
            }
        }
        let PromptJob {
            turn,
            text,
            waiting,
            reply,
            ..
        } = job;
        let _ = waiting.state.turn.set(turn.clone());
        self.set_turn(Some(turn));
        drop(waiting);
        self.cancel_sent = false;
        self.write_error = None;
        let conn = Arc::clone(&self.shared.conn);
        let session = self.shared.acp_session.clone();
        let fut: PromptFut = Box::pin(async move { conn.prompt(&session, &text).await });
        // The outgoing channel is shared with `session/cancel`: a later cancel follows it.
        let fut = queued(fut).await;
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
                // Every update sent before the response is queued: handle it first.
                self.drain_events(rx, stashed).await;
                // One of those updates ended the session (`fail_mode`).
                if self.close_handled {
                    let _ = reply.send(Err(OrchestratorError::Closed));
                    return false;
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
                // `on_closed` stops the process after writing.
                let mut rules = Rules::new();
                let message = self.shared.ctx.clean_error(&e, &mut rules);
                let reason = CloseReason::ProtocolError(
                    "agent answered session/prompt with an error".into(),
                );
                // ACP `auth_required`: the task is interrupted for a sign-in (attention.md rule 5).
                let code = match &e {
                    AcpError::Agent {
                        code: ACP_AUTH_REQUIRED,
                        ..
                    } => "auth_required",
                    _ => "prompt_failed",
                };
                let failure = Failure {
                    code: code.into(),
                    message: Some(message.clone()),
                };
                self.on_closed(reason, Some((failure, rules))).await;
                let _ = reply.send(Err(OrchestratorError::Agent(message)));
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
        let Some(turn) = self.turn.clone() else {
            return Err(OrchestratorError::Internal(
                "turn ended without a turn".into(),
            ));
        };
        self.set_turn(None);
        let t = turn.clone();
        let result = self
            .with_governor(move |g, ctx| {
                let outs = g.end_turn(&ctx.redactor);
                let flushed = ctx.write_all(output_items(Some(&t), outs, g.dropped_bytes()));
                let wrote = write_turn_end(ctx, &t, stop);
                (flushed.err().map(|e| e.to_string()), wrote)
            })
            .await;
        self.dirty = false;
        self.cancel_sent = false;
        let mut write_error = self.write_error.take();
        let wrote = match result {
            Some((flush_error, Ok(wrote))) => {
                if let Some(e) = flush_error {
                    write_error.get_or_insert(e);
                }
                Ok(wrote)
            }
            // The governor task failed (its buffered text is lost) or the S09 / S15 write
            // failed: write the turn end again without the governor, re-reading the state
            // (rule 7), so the session never stays `active` with no turn running.
            other => {
                let first = match other {
                    Some((_, Err(e))) => e.to_string(),
                    _ => "governor task failed".to_owned(),
                };
                write_error.get_or_insert(first);
                let ctx = self.shared.ctx.clone();
                blocking(move || write_turn_end(&ctx, &turn, stop).map_err(OrchestratorError::from))
                    .await
            }
        };
        match wrote {
            Ok(Ok(())) => match write_error {
                Some(e) => Err(OrchestratorError::WriteFailed(e)),
                None => Ok(stop),
            },
            // The session left the turn meanwhile (closed by a concurrent writer).
            Ok(Err(_state)) => Err(OrchestratorError::Closed),
            Err(e) => Err(OrchestratorError::WriteFailed(e.to_string())),
        }
    }

    /// `Closed{reason}` with `closing` unset: §5A rows A1, A3 here, A2/A4/C3/C4 through the
    /// handler; then `unexpected_close`. `error` overrides the stored failure (prompt error).
    /// After a protocol error (`ProtocolError`, `LineTooLong`, prompt error) the process is
    /// stopped: the agent may still be running behind a connection nobody reads any more.
    async fn on_closed(&mut self, reason: CloseReason, error: Option<(Failure, Rules)>) {
        if self.close_handled || self.shared.closing.load(Ordering::SeqCst) {
            self.close_handled = true;
            self.answer_prompt_closed();
            return;
        }
        self.close_handled = true;
        let turn = self.turn.clone();
        self.set_turn(None);
        let closing = Arc::clone(&self.shared.closing);
        let (failure, rules) = error.unwrap_or_else(|| close_failure(&reason, &self.shared));
        let (f, rs, r) = (failure.clone(), rules.clone(), reason.clone());
        let action = self
            .with_governor(move |g, ctx| {
                let outs = g.end_turn(&ctx.redactor);
                let flushed = ctx.write_all(output_items(turn.as_ref(), outs, g.dropped_bytes()));
                (
                    flushed.err().map(|e| store_error_kind(&e)),
                    close_write(ctx, &closing, &r, &f, &rs, true),
                )
            })
            .await;
        // The flushed text is lost; nobody waits for this turn any more, so only a warning
        // (no agent text in it).
        if let Some((Some(kind), _)) = &action {
            tracing::warn!(
                session_id = %self.shared.ctx.session.as_str(),
                error = kind,
                "text of the closed turn could not be written"
            );
        }
        // The governor task or the store write failed: re-read the state and try once more.
        let action = match action {
            Some((_, Ok(a))) => Some(a),
            _ => close_write_blocking(&self.shared, &reason, &failure, &rules, true)
                .await
                .ok(),
        };
        let reported = match action {
            Some(Some(CloseAction::Write(_))) => true,
            Some(Some(CloseAction::CallHandler)) => {
                let shared = Arc::clone(&self.shared);
                shared
                    .handler
                    .on_session_closed(shared.ctx.session.clone(), reason.clone())
                    .await;
                // The user's S14 may have committed first (rule 7): re-read, write S12 / S13.
                if close_write_blocking(&shared, &reason, &failure, &rules, false)
                    .await
                    .is_err()
                {
                    let _ = close_write_blocking(&shared, &reason, &failure, &rules, false).await;
                }
                true
            }
            // `closing` was set meanwhile, or the state needs no close write.
            Some(Some(CloseAction::Nothing) | None) => false,
            // Still failing: the stored state may be stale, the owner must hear of the close.
            None => true,
        };
        // Not reported once `shutdown` began (`stopping`): the host is closing the session and
        // finishes it with H5 (S21).
        if reported
            && !self.shared.closing.load(Ordering::SeqCst)
            && !self.shared.stopping.load(Ordering::SeqCst)
        {
            self.shared.unexpected.send_replace(Some(reason.clone()));
        }
        if matches!(
            reason,
            CloseReason::ProtocolError(_) | CloseReason::LineTooLong
        ) {
            let conn = Arc::clone(&self.shared.conn);
            tokio::spawn(async move {
                conn.shutdown().await;
            });
        }
        self.answer_prompt_closed();
    }

    fn answer_prompt_closed(&mut self) {
        if let Some(p) = self.prompt.take() {
            let _ = p.reply.send(Err(OrchestratorError::Closed));
        }
        if let Some(job) = self.deferred.take() {
            job.refuse(OrchestratorError::Closed);
        }
        self.set_turn(None);
    }
}

/// The stored failure of a close (no agent data: the facade's `ProtocolError` text holds the SDK
/// code and message only; it is redacted anyway) and the redaction rules of its message.
fn close_failure(reason: &CloseReason, shared: &Shared) -> (Failure, Rules) {
    let mut rules = Rules::new();
    let failure = match reason {
        CloseReason::LineTooLong => Failure {
            code: "line_too_long".into(),
            message: None,
        },
        CloseReason::ProtocolError(text) => Failure {
            code: "protocol_error".into(),
            message: Some(shared.redacted(text, &mut rules)),
        },
        CloseReason::ProcessExited { code } => Failure {
            code: "process_exited".into(),
            message: code.map(|c| format!("exit code {c}")),
        },
        CloseReason::ShutDown => Failure {
            code: "shut_down".into(),
            message: None,
        },
    };
    (failure, rules)
}

/// One transaction: reads the state, writes the A1 / A3 transition if the table says so.
/// `first`: the first look (may answer `CallHandler`); otherwise only a `Write` is applied.
/// `rules` are the redaction rules of `failure.message`, stored with it (S13 / S22 / S24 only).
fn close_write(
    ctx: &Ctx,
    closing: &AtomicBool,
    reason: &CloseReason,
    failure: &Failure,
    rules: &Rules,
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
                let mut applied = Rules::new();
                if to == SessionState::Failed {
                    p.outcome = Some(SessionOutcome::Failed);
                    p.error = Some(failure.clone());
                    applied.clone_from(rules);
                }
                ctx.append(tx, ActorKind::Adapter, state_body(p), &applied)?;
                Ok(Some(action))
            }
            CloseAction::CallHandler if first => Ok(Some(action)),
            _ => Ok(None),
        }
    })
}

/// [`close_write`] on a blocking thread, without the governor.
async fn close_write_blocking(
    shared: &Shared,
    reason: &CloseReason,
    failure: &Failure,
    rules: &Rules,
    first: bool,
) -> Result<Option<CloseAction>, OrchestratorError> {
    let ctx = shared.ctx.clone();
    let closing = Arc::clone(&shared.closing);
    let (r, f, rs) = (reason.clone(), failure.clone(), rules.clone());
    blocking(move || {
        close_write(&ctx, &closing, &r, &f, &rs, first).map_err(OrchestratorError::from)
    })
    .await
}

/// S09 / S15 `→ idle (turn_ended)`, the state read inside the transaction (rule 7).
/// `Ok(Err(state))`: the session left the turn meanwhile; nothing written.
fn write_turn_end(
    ctx: &Ctx,
    turn: &TurnId,
    stop: StopReason,
) -> StoreResult<Result<(), SessionState>> {
    ctx.store.transact(|tx| {
        let from = match ctx.info(tx)?.state {
            s @ (SessionState::Active | SessionState::AwaitingPermission) => s,
            other => return Ok(Err(other)),
        };
        let mut p = change(from, SessionState::Idle, SessionTrigger::TurnEnded);
        p.turn_id = Some(turn.clone());
        p.stop_reason = Some(acp_map::stop_reason(stop));
        ctx.append(tx, ActorKind::Adapter, state_body(p), &no_rules())?;
        Ok(Ok(()))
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
/// `active` here means H2's wait timed out: `shutdown` set `stopping` and waited for every turn
/// the event loop had started before it got here (no new turn starts after `stopping`).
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
///
/// Call [`SessionRuntime::shutdown`] before dropping it. Dropping it without a shutdown stops the
/// event loop and the agent process (the connection is dropped), but writes nothing: the session
/// stays in its last stored state (for example `active`) until recovery fixes it. A warning is
/// logged then. A dropped `prompt` future does not end its turn: the turn runs on, and a
/// `prompt` issued before it ends gets `NotIdle`.
pub struct SessionRuntime {
    shared: Arc<Shared>,
    cmds: mpsc::UnboundedSender<LoopCmd>,
    /// One turn at a time.
    turn_lock: AsyncMutex<()>,
}

impl Drop for SessionRuntime {
    fn drop(&mut self) {
        if !self.shared.closing.load(Ordering::SeqCst) {
            tracing::warn!(
                session_id = %self.shared.ctx.session.as_str(),
                connection_closed = *self.shared.loop_done.borrow(),
                "SessionRuntime dropped without shutdown; the stored session state is left to recovery"
            );
        }
    }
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
        e if e.is_auth_required() => "auth_required",
        AcpError::Agent { .. } => "agent_error",
        AcpError::Closed => "connection_closed",
        AcpError::Process(_) => "spawn_failed",
        AcpError::UnknownTicket | AcpError::OptionNotOffered(_) | AcpError::FsResponseMismatch => {
            "launch_failed"
        }
    }
}

/// S03 `starting → failed (launch_failed)`, actor orchestrator (§5A rows A5, H7). Written only
/// if the session is still `starting` (read in the same transaction). `error` carries the
/// redaction rules of its message.
fn write_launch_failed(
    ctx: &Ctx,
    outcome: SessionOutcome,
    error: Option<(Failure, Rules)>,
) -> StoreResult<()> {
    let (error, rules) = match error {
        Some((f, r)) => (Some(f), r),
        None => (None, Rules::new()),
    };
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
        ctx.append(tx, ActorKind::Orchestrator, state_body(p), &rules)
    })
}

/// The `CapabilitySnapshot` of `info` with every agent string redacted (`agent_info`,
/// `auth_method_ids` also bounded to their schema limits; every string value of
/// `acp_agent_capabilities` through `redact_json`), and the redaction rules that fired (stored
/// with `session.capabilities_detected`). `events.md`: values matching secret patterns are never
/// stored.
fn clean_snapshot(
    redactor: &Redactor,
    info: &agentdock_acp::InitializeInfo,
) -> (agentdock_core::payload::common::CapabilitySnapshot, Rules) {
    let rules = std::cell::RefCell::new(Rules::new());
    let snapshot = acp_map::snapshot(
        info,
        Timestamp::now(),
        |s, max| clean_with(redactor, s, max, &mut rules.borrow_mut()),
        |caps| {
            let red = redactor.redact_json(caps);
            rules.borrow_mut().extend(red.applied);
            red.value
        },
    );
    (snapshot, rules.into_inner())
}

/// A config snapshot with every agent string redacted (P3-10b), and the redaction rules that
/// fired (stored with `session.config_reported`). A value longer than the schema's 128
/// characters after redaction is not stored at all (`unknown`): a cut value would name another
/// mode or model.
fn clean_config(
    redactor: &Redactor,
    raw: &SessionConfigReportedPayload,
) -> (SessionConfigReportedPayload, Rules) {
    let mut rules = Rules::new();
    let mut clean_str = |s: &str| {
        let red = redactor.redact_text(s);
        let fits = !red.value.is_empty() && red.value.chars().count() <= bound::CONFIG_VALUE;
        fits.then(|| {
            rules.extend(red.applied);
            red.value
        })
    };
    let requested_permission_mode = raw
        .requested_permission_mode
        .as_deref()
        .and_then(&mut clean_str);
    let mut clean = |v: &ConfigValue| match (v.status, v.value.as_deref()) {
        (ConfigValueStatus::Reported, Some(value)) => match clean_str(value) {
            Some(value) => ConfigValue {
                value: Some(value),
                ..v.clone()
            },
            None => config_snapshot::unknown(),
        },
        _ => v.clone(),
    };
    let p = SessionConfigReportedPayload {
        trigger: raw.trigger,
        permission_mode: clean(&raw.permission_mode),
        model: clean(&raw.model),
        effort: clean(&raw.effort),
        agent_version: clean(&raw.agent_version),
        requested_permission_mode,
    };
    (p, rules)
}

/// Refuses an artifact directory inside the agent's working directory: the agent could read the
/// raw tool I/O there and it could be committed (`events.md` line 113, P3-5 "never inside a user
/// repo"). Only the working directory is known here, not the repository root.
/// Both paths are canonicalized when they exist (the artifact root may not exist yet: then its
/// nearest existing ancestor is used).
fn check_artifact_root(root: &std::path::Path, cwd: &std::path::Path) -> Result<(), String> {
    fn canonical(p: &std::path::Path) -> PathBuf {
        let mut missing = Vec::new();
        let mut cur = p;
        loop {
            if let Ok(c) = std::fs::canonicalize(cur) {
                return missing
                    .iter()
                    .rev()
                    .fold(c, |acc: PathBuf, part| acc.join(part));
            }
            match (cur.parent(), cur.file_name()) {
                (Some(parent), Some(name)) => {
                    missing.push(name.to_owned());
                    cur = parent;
                }
                _ => return p.to_path_buf(),
            }
        }
    }
    let (root, cwd) = (canonical(root), canonical(cwd));
    if root.starts_with(&cwd) {
        return Err("the artifact directory is inside the agent working directory".to_owned());
    }
    Ok(())
}

impl SessionRuntime {
    /// S01 `session.created` (committed before the spawn) → spawn + `initialize` →
    /// `session.capabilities_detected` → `session/new` → the requested permission mode, if any
    /// (P3-10b: `session/set_mode`, or the agent's `mode` config option; always `default` for a
    /// built-in Antigravity id, P3-12, and always `read-only` or `default` for a review session) →
    /// `session.config_reported{session_ready}` + S02 `starting → idle` in one transaction. Any
    /// failure after S01 writes S03 `starting → failed (launch_failed)` with outcome `failed`
    /// (row A5; a requested mode the agent does not offer: `permission_mode_unavailable`, refused
    /// by the agent: `permission_mode_rejected`, or `auth_required` when it asks for a sign-in).
    /// When `abort` turns true during the launch (row H7) the process is stopped and S03 is written
    /// with outcome `cancelled`; before S01 nothing is written. Returns `Err(Aborted)` then.
    ///
    /// Cancel-safe: the launch runs in its own task, so dropping this future never leaves the
    /// session `starting`. If the caller is gone when the launch finishes, a launched session is
    /// shut down with outcome `cancelled` (S06) and a failed one already has its S03. To stop a
    /// launch early, use `abort`.
    pub async fn launch(
        store: Arc<Store>,
        artifacts: Arc<ArtifactStore>,
        cfg: SessionConfig,
        handler: Arc<dyn PermissionHandler>,
        abort: watch::Receiver<bool>,
    ) -> Result<Self, OrchestratorError> {
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            let launched = Self::launch_inner(store, artifacts, cfg, handler, abort, None).await;
            if let Err(Ok(rt)) = tx.send(launched) {
                let _ = rt.shutdown(SessionOutcome::Cancelled).await;
            }
        });
        rx.await
            .map_err(|_| OrchestratorError::Internal("launch task failed".into()))?
    }

    /// Tests only: [`Self::launch`] with a hook inside the session's `ClientFsService`.
    #[doc(hidden)]
    pub async fn launch_with_fs_hook_for_tests(
        store: Arc<Store>,
        artifacts: Arc<ArtifactStore>,
        cfg: SessionConfig,
        handler: Arc<dyn PermissionHandler>,
        abort: watch::Receiver<bool>,
        hook: FsHook,
    ) -> Result<Self, OrchestratorError> {
        Self::launch_inner(store, artifacts, cfg, handler, abort, Some(hook)).await
    }

    async fn launch_inner(
        store: Arc<Store>,
        artifacts: Arc<ArtifactStore>,
        cfg: SessionConfig,
        handler: Arc<dyn PermissionHandler>,
        mut abort: watch::Receiver<bool>,
        fs_hook: Option<FsHook>,
    ) -> Result<Self, OrchestratorError> {
        if *abort.borrow() {
            return Err(OrchestratorError::Aborted);
        }
        {
            let (root, cwd) = (artifacts.root().to_path_buf(), cfg.cwd.clone());
            blocking(move || {
                check_artifact_root(&root, &cwd).map_err(OrchestratorError::InvalidConfig)
            })
            .await?;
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
        let closing = Arc::new(AtomicBool::new(false));
        let ctx = Ctx {
            store,
            artifacts,
            redactor: Arc::new(cfg.redactor.with_extra_known_secrets(&cfg.known_secrets)),
            project,
            task: cfg.task_id.clone(),
            session: cfg.session_id.clone(),
            adapter: cfg.adapter_id.clone(),
            closing: Arc::clone(&closing),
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

        let fail = |outcome: SessionOutcome, error: Option<(Failure, Rules)>| {
            let ctx = ctx.clone();
            async move {
                blocking(move || {
                    write_launch_failed(&ctx, outcome, error).map_err(OrchestratorError::from)
                })
                .await
            }
        };
        // The failure and the redaction rules of its message (stored with S03).
        let failure = |code: &str, message: &str| {
            let mut rules = Rules::new();
            let f = Failure {
                code: code.to_owned(),
                message: Some(ctx.clean(message, bound::ERROR_MESSAGE, &mut rules)),
            };
            (f, rules)
        };
        let agent_failure = |code: &str, e: &AcpError| {
            let mut rules = Rules::new();
            let f = Failure {
                code: code.to_owned(),
                message: Some(ctx.clean_error(e, &mut rules)),
            };
            (f, rules)
        };

        // Spawn + initialize. Dropping the `start` future on abort ends the process tree
        // (its supervisor's control channel closes and the `AgentProcess` is dropped).
        let started = tokio::select! {
            biased;
            () = aborted(&mut abort) => None,
            r = AcpConnection::start(
                &cfg.command,
                cfg.timeouts,
                ClientOptions { client_fs: cfg.client_fs },
            ) => Some(r),
        };
        let (conn, info, rx) = match started {
            None => {
                fail(SessionOutcome::Cancelled, None).await?;
                return Err(OrchestratorError::Aborted);
            }
            Some(Err(e)) => {
                let f = agent_failure(launch_code(&e), &e);
                let message = f.0.message.clone().unwrap_or_default();
                fail(SessionOutcome::Failed, Some(f)).await?;
                return Err(OrchestratorError::LaunchFailed(message));
            }
            Some(Ok(started)) => started,
        };
        let conn = Arc::new(conn);

        // Stops the process, then S03.
        let give_up = |outcome: SessionOutcome, error: Option<(Failure, Rules)>| {
            let conn = Arc::clone(&conn);
            async move {
                conn.shutdown().await;
                fail(outcome, error).await
            }
        };

        // session.capabilities_detected (adapter).
        let (snapshot, snapshot_rules) = clean_snapshot(&ctx.redactor, &info);
        let written = {
            let ctx = ctx.clone();
            let body = EventBody::SessionCapabilitiesDetected(SessionCapabilitiesDetectedPayload {
                snapshot,
            });
            blocking(move || {
                ctx.store
                    .transact(|tx| ctx.append(tx, ActorKind::Adapter, body, &snapshot_rules))
                    .map_err(OrchestratorError::from)
            })
            .await
        };
        if let Err(e) = written {
            let f = failure("invalid_capabilities", &e.to_string());
            give_up(SessionOutcome::Failed, Some(f)).await?;
            return Err(OrchestratorError::LaunchFailed(e.to_string()));
        }

        // P3-12: before the agent gets a session or anything of the task.
        if let Err(refusal) = check_agent_info(cfg.adapter_id.as_str(), info.agent_info.as_ref()) {
            let f = failure(refusal.code(), &refusal.message(info.agent_info.as_ref()));
            let message = f.0.message.clone().unwrap_or_default();
            give_up(SessionOutcome::Failed, Some(f)).await?;
            return Err(OrchestratorError::LaunchFailed(message));
        }

        // session/new.
        let new_session = tokio::select! {
            biased;
            () = aborted(&mut abort) => None,
            r = conn.new_session_info(&cfg.cwd) => Some(r),
        };
        let session_info = match new_session {
            None => {
                give_up(SessionOutcome::Cancelled, None).await?;
                return Err(OrchestratorError::Aborted);
            }
            Some(Err(e)) => {
                let f = agent_failure(launch_code(&e), &e);
                let message = f.0.message.clone().unwrap_or_default();
                give_up(SessionOutcome::Failed, Some(f)).await?;
                return Err(OrchestratorError::LaunchFailed(message));
            }
            Some(Ok(info)) => info,
        };
        let acp_session = session_info.id.clone();
        if *abort.borrow() {
            give_up(SessionOutcome::Cancelled, None).await?;
            return Err(OrchestratorError::Aborted);
        }

        // P3-10b: the requested permission mode, before the session is ready (never after S02:
        // the first prompt would run in the agent's default mode). Only `mode` is ever set.
        let kept_mode = if is_antigravity_id(cfg.adapter_id.as_str()) {
            Some(ANTIGRAVITY_PERMISSION_MODE)
        } else if cfg.role == SessionRole::Review {
            // In a mode that does not ask, `decide_reviewer` never sees the reviewer's writes: no
            // such mode, no review (never `cfg.permission_mode` or the agent's own default).
            let Some(mode) = config_snapshot::reviewer_mode(&session_info) else {
                let message = format!(
                    "{} offers neither mode read-only nor mode default, so AgentDock cannot make \
                     it ask before it changes files; the review did not start",
                    cfg.adapter_id.as_str()
                );
                let f = failure("permission_mode_unavailable", &message);
                let message = f.0.message.clone().unwrap_or_default();
                give_up(SessionOutcome::Failed, Some(f)).await?;
                return Err(OrchestratorError::LaunchFailed(message));
            };
            Some(mode)
        } else {
            None
        };
        let requested_mode = kept_mode.or(cfg.permission_mode.as_deref());
        let original =
            config_snapshot::current_mode(&session_info).filter(|m| Some(*m) != requested_mode);
        if let Some((original, required)) = original.zip(kept_mode) {
            tracing::warn!(
                adapter_id = %cfg.adapter_id.as_str(),
                session_id = %cfg.session_id.as_str(),
                mode = ?ctx.clean(original, bound::CONFIG_VALUE, &mut Rules::new()),
                required,
                "the agent started in another mode; switching to the required one"
            );
        }
        let mut mode_target = None;
        if let Some(mode) = requested_mode {
            // `Some(None)`: `session/set_mode`; `Some(Some(id))`: the `mode` config option `id`.
            let target = if session_info.available_modes.iter().any(|m| m.id == mode) {
                Some(None)
            } else {
                config_snapshot::mode_option(&session_info, mode).map(|o| Some(o.id.clone()))
            };
            let Some(target) = target else {
                let message = format!("{} does not offer mode {mode}", cfg.adapter_id.as_str());
                let f = failure("permission_mode_unavailable", &message);
                let message = f.0.message.clone().unwrap_or_default();
                give_up(SessionOutcome::Failed, Some(f)).await?;
                return Err(OrchestratorError::LaunchFailed(message));
            };
            let set = set_session_mode(&conn, &acp_session, target.as_deref(), mode);
            let answered = tokio::select! {
                biased;
                () = aborted(&mut abort) => None,
                r = set => Some(r),
            };
            match answered {
                None => {
                    give_up(SessionOutcome::Cancelled, None).await?;
                    return Err(OrchestratorError::Aborted);
                }
                Some(Err(e)) => {
                    let code = if e.is_auth_required() {
                        "auth_required"
                    } else {
                        "permission_mode_rejected"
                    };
                    let f = agent_failure(code, &e);
                    let message = f.0.message.clone().unwrap_or_default();
                    give_up(SessionOutcome::Failed, Some(f)).await?;
                    return Err(OrchestratorError::LaunchFailed(message));
                }
                Some(Ok(())) => {}
            }
            mode_target = target;
            if *abort.borrow() {
                give_up(SessionOutcome::Cancelled, None).await?;
                return Err(OrchestratorError::Aborted);
            }
        }
        let config = config_snapshot::snapshot_at_ready(&info, &session_info, requested_mode);
        let (config_clean, config_rules) = clean_config(&ctx.redactor, &config);

        // `session.config_reported{session_ready}` then S02 starting → idle (both adapter), one
        // transaction, state read inside it (P2-8 §5: the snapshot is immediately followed by
        // the session's S02).
        let ready = {
            let ctx = ctx.clone();
            let mut rules = Rules::new();
            // An id over the schema limit after redaction is not stored at all: a cut id would
            // name another session.
            let red = ctx.redactor.redact_text(&acp_session.0);
            let external = (red.value.chars().count() <= bound::EXTERNAL_SESSION_ID).then(|| {
                rules.extend(red.applied);
                red.value
            });
            blocking(move || {
                ctx.store
                    .transact(|tx| {
                        let state = ctx.info(tx)?.state;
                        if state != SessionState::Starting {
                            return Ok(Some(state));
                        }
                        let body = EventBody::SessionConfigReported(config_clean);
                        ctx.append(tx, ActorKind::Adapter, body, &config_rules)?;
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

        // P4-6 §5 step 1b: the scope of ACP fs requests is exactly the session cwd.
        let fs_scope = {
            let cwd = cfg.cwd.clone();
            tokio::task::spawn_blocking(move || WorkspaceScope::new(&[cwd]).ok())
                .await
                .ok()
                .flatten()
                .map(Arc::new)
        };
        let fs = ClientFsService::new(
            Arc::clone(&ctx.store),
            Arc::clone(&ctx.redactor),
            ctx.project.clone(),
            cfg.cwd.clone(),
            cfg.agent_config_paths.clone(),
            cfg.client_fs,
        )
        .with_hook_for_tests(fs_hook);
        let (unexpected, _) = watch::channel(None);
        let (loop_done, _) = watch::channel(false);
        let shared = Arc::new(Shared {
            ctx,
            conn,
            acp_session,
            handler,
            role: cfg.role,
            fs: Arc::new(fs),
            fs_scope,
            closing,
            stopping: Arc::new(AtomicBool::new(false)),
            current_turn: std::sync::Mutex::new(None),
            waiting: Arc::default(),
            cancel_ack: cfg.timeouts.cancel_ack,
            unexpected,
            loop_done,
            shutdown_lock: AsyncMutex::new(()),
        });
        let (cmds, cmd_rx) = mpsc::unbounded_channel();
        let (governor_cancel_tx, governor_cancels) = mpsc::unbounded_channel();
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
            governor_cancel_tx,
            config: Some(config),
            dispatch_gate: cfg.dispatch_gate,
            keep_mode: kept_mode.map(|mode| KeepMode {
                guard: ModeGuard::new(mode),
                mode,
                option: mode_target,
                reset: None,
            }),
            deferred: None,
            reported: ReportedCalls::default(),
        };
        tokio::spawn(event_loop.run(rx, cmd_rx, governor_cancels));
        Ok(SessionRuntime {
            shared,
            cmds,
            turn_lock: AsyncMutex::new(()),
        })
    }

    /// One turn: the event loop writes S05 `idle → active` + `session.prompt_submitted` (one
    /// transaction, persist_then_act), then sends `session/prompt`. Resolves after S09 / S15
    /// (`turn_ended`) is committed.
    ///
    /// - `Err(Closed)` once `shutdown` began (`stopping`), or the connection is closed: nothing
    ///   is written and nothing is sent to the agent. The event loop decides this and sends the
    ///   prompt in one step, so a prompt that it sent is always ahead of `shutdown`'s
    ///   `session/cancel`; that turn then ends `cancelled` (or through H2's timeout).
    /// - `Err(NotIdle)` while another turn runs.
    /// - `Err(Withdrawn)` after [`withdraw_waiting`](Self::withdraw_waiting).
    /// - Cancel-safe: the prompt is handed to the event loop without an await, so dropping this
    ///   future never leaves the session `active` without a running turn. A dropped call's turn
    ///   still runs to its end (S09 / S15); only its answer is lost, and a `prompt` issued before
    ///   that turn ends gets `NotIdle`.
    pub async fn prompt(
        &self,
        text: &str,
        origin: PromptOrigin,
    ) -> Result<(TurnId, StopReason), OrchestratorError> {
        self.prompt_announced(text, origin, self.announce_prompt())
            .await
    }

    /// Counts a prompt as waiting before the task that sends it runs
    /// ([`prompt_announced`](Self::prompt_announced)).
    pub(crate) fn announce_prompt(&self) -> WaitingPrompt {
        let all = Arc::clone(&self.shared.waiting);
        let state = Arc::<WaitState>::default();
        all.list().push(Arc::clone(&state));
        WaitingPrompt { all, state }
    }

    /// Whether a prompt was handed over whose turn has not started, for example because the
    /// agent is not back in its required mode. Read it **before** the session state: S05 is
    /// committed before the prompt stops waiting.
    #[must_use]
    pub fn prompt_waiting(&self) -> bool {
        self.waiting_prompts().any()
    }

    pub(crate) fn waiting_prompts(&self) -> SeenPrompts {
        SeenPrompts(self.shared.waiting.list().clone())
    }

    /// Withdraws the prompts that wait now (`Err(Withdrawn)`, never written or sent): none of them
    /// waits any more when this returns. A turn that one of them started meanwhile is cancelled,
    /// any other turn runs on. False when no prompt waited.
    pub async fn withdraw_waiting(&self) -> Result<bool, OrchestratorError> {
        let withdrawn = self.shared.waiting.list().clone();
        for prompt in &withdrawn {
            prompt.withdrawn.store(true, Ordering::SeqCst);
        }
        let (reply, answer) = oneshot::channel();
        if self.cmds.send(LoopCmd::Withdraw { reply }).is_ok() {
            let _ = answer.await;
        }
        // Only after the loop answered: a prompt whose flag it had already read has written its
        // S05 by then, and one that has not reached the loop yet will be refused there.
        self.shared
            .waiting
            .list()
            .retain(|prompt| !withdrawn.iter().any(|w| Arc::ptr_eq(w, prompt)));
        if let Some(turn) = withdrawn.iter().find_map(|w| w.turn.get()) {
            self.cancel_turn(Some(turn.clone())).await?;
        }
        Ok(!withdrawn.is_empty())
    }

    /// Cancels the turn that a prompt of `seen` started before
    /// [`withdraw_waiting`](Self::withdraw_waiting) looked; that call cancels the others.
    pub(crate) async fn cancel_started(&self, seen: &SeenPrompts) -> Result<(), OrchestratorError> {
        for prompt in &seen.0 {
            let started = prompt.turn.get();
            if let Some(turn) = started.filter(|_| !prompt.withdrawn.load(Ordering::SeqCst)) {
                self.cancel_turn(Some(turn.clone())).await?;
            }
        }
        Ok(())
    }

    /// [`prompt`](Self::prompt) for a prompt that is already announced.
    pub(crate) async fn prompt_announced(
        &self,
        text: &str,
        origin: PromptOrigin,
        waiting: WaitingPrompt,
    ) -> Result<(TurnId, StopReason), OrchestratorError> {
        let _turn = self.turn_lock.lock().await;
        if self.shared.stopping.load(Ordering::SeqCst)
            || self.shared.closing.load(Ordering::SeqCst)
            || *self.shared.loop_done.borrow()
        {
            return Err(OrchestratorError::Closed);
        }
        let turn = TurnId::generate();
        let (reply, answer) = oneshot::channel();
        let cmd = LoopCmd::Prompt(PromptJob {
            turn: turn.clone(),
            text: text.to_owned(),
            origin,
            waiting,
            reply,
        });
        if self.cmds.send(cmd).is_err() {
            return Err(OrchestratorError::Closed);
        }
        match answer.await {
            Ok(Ok(stop)) => Ok((turn, stop)),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(OrchestratorError::Closed),
        }
    }
}

/// S05 + `prompt_submitted` (one transaction; the state and `stopping` are read inside it).
/// `Ok(Some(error))`: refused, nothing written.
fn write_prompt_submitted(
    ctx: &Ctx,
    stopping: &AtomicBool,
    turn: &TurnId,
    text: &str,
    origin: PromptOrigin,
) -> StoreResult<Option<OrchestratorError>> {
    let (actor, wire) = match origin {
        PromptOrigin::User => (ActorKind::User, WireOrigin::User),
        PromptOrigin::Orchestrator => (ActorKind::Orchestrator, WireOrigin::Orchestrator),
        PromptOrigin::Handoff => (ActorKind::Orchestrator, WireOrigin::Handoff),
    };
    let red = ctx.redactor.redact_text(text);
    ctx.store.transact(|tx| {
        if stopping.load(Ordering::SeqCst) {
            return Ok(Some(OrchestratorError::Closed));
        }
        let state = ctx.info(tx)?.state;
        if state != SessionState::Idle {
            return Ok(Some(OrchestratorError::NotIdle(state)));
        }
        let submitted = EventBody::SessionPromptSubmitted(SessionPromptSubmittedPayload {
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
}

impl SessionRuntime {
    /// User cancel of the current turn: `handler.on_turn_cancel` first (persist), then the event
    /// loop sends `session/cancel` (§5A rows C1, C2). Not `active` / `awaiting_permission`, or
    /// `shutdown` already writing the final state (`closing`) → `Ok`, nothing sent. The turn
    /// then ends through `prompt` (S09 or S15, `stop_reason: cancelled`).
    pub async fn cancel(&self) -> Result<(), OrchestratorError> {
        // The turn running now; `None` if the event loop has not started it yet (its S05 may
        // already be committed): then whatever turn runs when the loop gets the command.
        self.cancel_turn(self.shared.current_turn()).await
    }

    async fn cancel_turn(&self, target: Option<TurnId>) -> Result<(), OrchestratorError> {
        if !self.shared.before_cancel(target.as_ref()).await? {
            return Ok(());
        }
        let (reply, answer) = oneshot::channel();
        if self.cmds.send(LoopCmd::Cancel { target, reply }).is_err() {
            return Ok(());
        }
        answer.await.unwrap_or(Ok(()))
    }

    /// Asks the event loop to stop (`LoopCmd::Stop`). True when a turn was running (its
    /// `session/cancel` is sent). False when the loop has ended.
    async fn request_stop(&self) -> bool {
        let (reply, answer) = oneshot::channel();
        if self.cmds.send(LoopCmd::Stop { reply }).is_err() {
            return false;
        }
        answer.await.unwrap_or(false)
    }

    /// Host-initiated close (§5A rows H1–H6). `outcome` is carried by the closing transition.
    /// Ends in `closed`; never writes S08/S12 itself and never reports through
    /// `unexpected_close`. Idempotent.
    ///
    /// Order: `stopping` is set first, so the event loop sends no prompt and forwards no
    /// permission request from then on. Then the event loop is asked to stop: a running turn
    /// gets `session/cancel` from the loop (always after that turn's `session/prompt`) and is
    /// waited for up to `cancel_ack` (H2 / H3); between turns the governor's buffered text is
    /// flushed. If the agent exits during that wait, the event loop writes A1 (S12) and the
    /// final state is H5 (S21). Then `closing` is set and the final state written.
    ///
    /// `Err(ApprovalPending)` while an approval of this session is pending (nothing written,
    /// nothing sent when it was pending at the start). Caller convention (P8-3): `stopping`
    /// stays set, so the session takes no new prompt; resolve or cancel the approval (P4-3,
    /// for example through [`cancel`](Self::cancel)), then call `shutdown` again.
    ///
    /// `Err(Internal)` when the session could not be brought to a final state (still
    /// `starting`, or `awaiting_permission` after the handler's `on_session_closed` did not
    /// write S16); the process is stopped anyway.
    pub async fn shutdown(&self, outcome: SessionOutcome) -> Result<(), OrchestratorError> {
        let shared = &self.shared;
        let _serial = shared.shutdown_lock.lock().await;
        shared.stopping.store(true, Ordering::SeqCst);
        if shared.info().await?.pending_approval.is_some() {
            return Err(OrchestratorError::ApprovalPending);
        }
        if self.request_stop().await {
            // H2 / H3: wait for the turn end, the close, or `cancel_ack`.
            self.wait_turn_end().await;
        }
        let info = shared.info().await?;
        if info.pending_approval.is_some() {
            return Err(OrchestratorError::ApprovalPending);
        }
        // Step 3: before any final-state write and before anything is stopped.
        shared.closing.store(true, Ordering::SeqCst);
        let mut handler_called = false;
        if info.state == SessionState::AwaitingPermission {
            // H3 timeout: stop the process, the handler writes S16, then S21 below.
            shared.conn.shutdown().await;
            shared
                .handler
                .on_session_closed(shared.ctx.session.clone(), CloseReason::ShutDown)
                .await;
            handler_called = true;
        }
        let unhandled = loop {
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
                other => break other,
            }
        };
        // Step 5: after the final state (persist_then_act). Its `Closed` is ignored (`closing`).
        shared.conn.shutdown().await;
        match unhandled {
            None => Ok(()),
            Some(state) => {
                tracing::warn!(
                    session_id = %shared.ctx.session.as_str(),
                    state = ?state,
                    "shutdown could not write a final state"
                );
                Err(OrchestratorError::Internal(format!(
                    "shutdown left the session {state:?}"
                )))
            }
        }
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

    /// How long `shutdown` waits for a cancelled turn to end.
    pub(crate) fn cancel_ack(&self) -> Duration {
        self.shared.cancel_ack
    }

    pub fn session_id(&self) -> &SessionId {
        &self.shared.ctx.session
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentdock_core::payload::session::{ConfigTrigger, ConfigValueSource};
    use SessionState as S;
    use SessionTransitionId as Id;

    /// The launch and `Test connection` (`adapters/probe.rs`) agree on what needs a sign-in.
    #[test]
    fn launch_auth_error_is_recognized_by_code_or_text() {
        let code = |code, message: &str| {
            launch_code(&AcpError::Agent {
                code,
                message: message.into(),
                data: None,
            })
        };
        assert_eq!(code(-32000, "x"), "auth_required");
        assert_eq!(code(-32603, "auth_required: run login"), "auth_required");
        assert_eq!(code(-32603, "boom"), "agent_error");
        assert_eq!(launch_code(&AcpError::Closed), "connection_closed");
    }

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

    /// A store, an artifact directory and a `Ctx` in a fresh temporary directory.
    fn temp_ctx(tag: &str, secrets: &[&str]) -> (Ctx, PathBuf) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "agentdock-orch-unit-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(agentdock_store::OpenOptions {
            path: dir.join("store.db"),
            authority: agentdock_core::AuthorityId::local(),
        })
        .unwrap();
        let artifacts = ArtifactStore::open(&dir.join("artifacts")).unwrap();
        let secrets: Vec<String> = secrets.iter().map(|s| (*s).to_owned()).collect();
        let ctx = Ctx {
            store: Arc::new(store),
            artifacts: Arc::new(artifacts),
            redactor: Arc::new(Redactor::new(&secrets, &[])),
            project: ProjectId::generate(),
            task: TaskId::generate(),
            session: SessionId::generate(),
            adapter: AdapterId::parse("mock-agent").unwrap(),
            closing: Arc::new(AtomicBool::new(false)),
        };
        (ctx, dir)
    }

    fn chars(s: &str) -> usize {
        s.chars().count()
    }

    fn reported(value: &str) -> ConfigValue {
        ConfigValue {
            status: ConfigValueStatus::Reported,
            value: Some(value.to_owned()),
            source: Some(ConfigValueSource::AcpSessionModes),
        }
    }

    /// P3-10b #126 review: a value of at most 128 characters (counted as characters, not bytes)
    /// is kept as reported; a longer one becomes `unknown`, and an over-long requested mode is
    /// dropped, never cut.
    #[test]
    fn clean_config_keeps_128_chars_and_drops_longer() {
        let redactor = Redactor::new(&[], &[]);
        let ascii_128 = "m".repeat(128);
        let cjk_128 = "模".repeat(128);
        let ascii_129 = "m".repeat(129);
        let raw = SessionConfigReportedPayload {
            trigger: ConfigTrigger::SessionReady,
            permission_mode: reported(&ascii_128),
            model: reported(&cjk_128),
            effort: reported(&ascii_129),
            agent_version: config_snapshot::unknown(),
            requested_permission_mode: Some("r".repeat(129)),
        };
        let (clean, _) = clean_config(&redactor, &raw);
        assert_eq!(clean.permission_mode, reported(&ascii_128));
        assert_eq!(clean.model, reported(&cjk_128));
        assert_eq!(clean.effort, config_snapshot::unknown());
        assert_eq!(clean.agent_version, config_snapshot::unknown());
        assert_eq!(clean.requested_permission_mode, None);

        let raw = SessionConfigReportedPayload {
            requested_permission_mode: Some("r".repeat(128)),
            ..raw
        };
        let (clean, _) = clean_config(&redactor, &raw);
        assert_eq!(clean.requested_permission_mode, Some("r".repeat(128)));
    }

    /// P3-10b #126 review: `write_all_counted` reports `false` when a `session.config_reported`
    /// is left out (session not idle/active/awaiting_permission) or the whole list is dropped
    /// (closing), so `on_updates` does not advance the snapshot it compares against.
    #[test]
    fn write_all_counted_reports_what_was_left_out() {
        use agentdock_core::payload::task::{AutoResumePolicy, TaskCreatedPayload};
        use agentdock_core::payload::TaskStateChangedPayload;
        use agentdock_core::{TaskState, TaskTrigger};

        let (ctx, dir) = temp_ctx("counted", &[]);
        let task_event = |kind: ActorKind, body: EventBody| {
            let now = Timestamp::now();
            let envelope = EventEnvelope::new_live(
                ctx.store.authority().clone(),
                Some(ctx.project.clone()),
                Some(ctx.task.clone()),
                None,
                Actor { kind, id: None },
                &body,
                Redaction {
                    policy_version: REDACTION_POLICY_VERSION,
                    applied_rules: Vec::new(),
                },
                now,
                now,
            );
            ctx.store
                .transact(|tx| tx.append(NewEvent { envelope }).map(|_| ()))
                .unwrap();
        };
        task_event(
            ActorKind::User,
            EventBody::TaskCreated(TaskCreatedPayload {
                objective: "write_all_counted".into(),
                state: TaskState::Queued,
                issue_url: None,
                branch: None,
                worktree_path: None,
                adapter_id: None,
                auto_resume_policy: AutoResumePolicy {
                    on_quota_reset: false,
                    on_rate_limit: false,
                },
            }),
        );
        task_event(
            ActorKind::Orchestrator,
            EventBody::TaskStateChanged(TaskStateChangedPayload {
                from: TaskState::Queued,
                to: TaskState::Preparing,
                trigger: TaskTrigger::Scheduled,
                resume_phase: None,
                return_state: None,
                approval_id: None,
                interruption: None,
                failure: None,
                checkpoint_id: None,
                acceptance_ack: None,
            }),
        );
        let created = EventBody::SessionCreated(SessionCreatedPayload {
            role: SessionRole::Primary,
            parent_session_id: None,
            adapter_id: ctx.adapter.clone(),
            launch_method: LaunchMethod::New,
            external_session_id: None,
            supersedes_session_id: None,
            handoff_summary_id: None,
        });
        ctx.store
            .transact(|tx| ctx.append(tx, ActorKind::Orchestrator, created, &no_rules()))
            .unwrap();
        let update = || {
            let payload = SessionConfigReportedPayload {
                trigger: ConfigTrigger::AgentUpdate,
                permission_mode: reported("code"),
                model: config_snapshot::unknown(),
                effort: config_snapshot::unknown(),
                agent_version: config_snapshot::unknown(),
                requested_permission_mode: None,
            };
            vec![(
                ActorKind::Adapter,
                EventBody::SessionConfigReported(payload),
                no_rules(),
            )]
        };
        let configs = || {
            ctx.store
                .events_after(ctx.store.authority(), 0, 1000)
                .unwrap()
                .iter()
                .filter(|e| e.event_type.as_str() == "session.config_reported")
                .count()
        };

        // `starting`: left out alone.
        assert!(!ctx.write_all_counted(update()).unwrap());
        assert_eq!(configs(), 0);
        assert!(ctx.write_all_counted(Vec::new()).unwrap());

        // `idle`: written. (S02 needs the launch's capability snapshot first.)
        let info = agentdock_acp::InitializeInfo {
            protocol_version: 1,
            agent_capabilities: serde_json::json!({}),
            auth_methods: Vec::new(),
            agent_info: None,
            client_advertised: serde_json::json!({}),
        };
        let (snapshot, _) = clean_snapshot(&ctx.redactor, &info);
        let detected =
            EventBody::SessionCapabilitiesDetected(SessionCapabilitiesDetectedPayload { snapshot });
        ctx.store
            .transact(|tx| ctx.append(tx, ActorKind::Adapter, detected, &no_rules()))
            .unwrap();
        let mut ready = change(
            SessionState::Starting,
            SessionState::Idle,
            SessionTrigger::SessionReady,
        );
        ready.external_session_id = Some("mock-session-1".into());
        ready.launch_method = Some(LaunchMethod::New);
        ctx.store
            .transact(|tx| ctx.append(tx, ActorKind::Adapter, state_body(ready), &no_rules()))
            .unwrap();
        assert!(ctx.write_all_counted(update()).unwrap());
        assert_eq!(configs(), 1);

        // `closing` and no turn running: the whole list is dropped.
        ctx.closing.store(true, Ordering::SeqCst);
        assert!(!ctx.write_all_counted(update()).unwrap());
        assert_eq!(configs(), 1);

        drop(ctx);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// #115 review B1: `Cost.unit` (maxLength 32), `tool_call_id` (256) and `locations[]`
    /// (4096) stay within the schema, the truncation marker included.
    #[test]
    fn other_item_bounds_agent_strings_to_the_schema() {
        let (ctx, dir) = temp_ctx("bounds", &[]);
        let usage = acp_map::map_update(&serde_json::json!({
            "sessionUpdate": "usage_update", "used": 1, "size": 2,
            "cost": {"amount": 0.5, "currency": "C".repeat(40)}
        }));
        let (item, error) = other_item(&ctx, None, usage);
        assert!(error.is_none());
        let (_, body, rules) = item.unwrap();
        let EventBody::UsageReported(p) = &body else {
            panic!("usage event")
        };
        let unit = &p.usage.cost.as_ref().unwrap().unit;
        assert!(chars(unit) <= bound::COST_UNIT, "{unit}");
        assert!(unit.contains("…[truncated"), "{unit}");
        assert!(rules.contains(&RedactionRule::Truncated));

        let tool = acp_map::map_update(&serde_json::json!({
            "sessionUpdate": "tool_call", "toolCallId": "i".repeat(300), "title": "t",
            "kind": "edit", "status": "pending",
            "locations": [{"path": "p".repeat(5000)}]
        }));
        let (item, error) = other_item(&ctx, None, tool);
        assert!(error.is_none());
        let (_, body, _) = item.unwrap();
        let EventBody::SessionToolCall(p) = &body else {
            panic!("tool call event")
        };
        assert!(chars(&p.tool_call_id) <= bound::TOOL_CALL_ID);
        let locations = p.locations.as_ref().unwrap();
        assert!(chars(&locations[0]) <= bound::LOCATION);
        drop(ctx);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// #115 review B1 + B2: every `CapabilitySnapshot` agent string stays within its own schema
    /// limit, and the rules that fired are returned for `redaction.applied_rules`.
    #[test]
    fn snapshot_strings_are_bounded_and_report_their_rules() {
        let redactor = Redactor::new(&["mock-login".to_owned()], &[]);
        let info = agentdock_acp::InitializeInfo {
            protocol_version: 1,
            agent_capabilities: serde_json::json!({}),
            auth_methods: vec![
                serde_json::json!({"id": "mock-login", "name": "Mock login"}),
                serde_json::json!({"id": "a".repeat(200)}),
            ],
            agent_info: Some(serde_json::json!({
                "name": "n".repeat(300), "title": "t".repeat(300), "version": "v".repeat(200)
            })),
            client_advertised: serde_json::json!({}),
        };
        let (snap, rules) = clean_snapshot(&redactor, &info);
        let agent = snap.agent_info.as_ref().unwrap();
        assert!(chars(&agent.name) <= bound::AGENT_NAME);
        assert!(chars(agent.title.as_deref().unwrap()) <= bound::AGENT_TITLE);
        assert!(chars(&agent.version) <= bound::AGENT_VERSION);
        let ids = snap.auth_method_ids.as_ref().unwrap();
        assert!(
            ids.iter().all(|id| chars(id) <= bound::AUTH_METHOD_ID),
            "{ids:?}"
        );
        assert!(!ids.iter().any(|id| id.contains("mock-login")), "{ids:?}");
        assert!(rules.contains(&RedactionRule::KnownSecret), "{rules:?}");
        assert!(rules.contains(&RedactionRule::Truncated), "{rules:?}");
        use agentdock_core::PayloadRules;
        assert_eq!(snap.validate(), Ok(()));
    }

    /// #115 round 2 review B1: string values of `acp_agent_capabilities` are redacted too, and
    /// their rules are reported.
    #[test]
    fn capability_values_are_redacted() {
        let secret = "super-secret-key-123";
        let token = format!("ghp_{}", "0".repeat(36));
        let redactor = Redactor::new(&[secret.to_owned()], &[]);
        let info = agentdock_acp::InitializeInfo {
            protocol_version: 1,
            agent_capabilities: serde_json::json!({
                "loadSession": true,
                "sessionCapabilities": {"close": {}},
                "vendorExt": {"token": token, "k": secret}
            }),
            auth_methods: vec![],
            agent_info: None,
            client_advertised: serde_json::json!({}),
        };
        let (snap, rules) = clean_snapshot(&redactor, &info);
        let caps = Value::Object(snap.acp_agent_capabilities.clone()).to_string();
        assert!(!caps.contains(&token), "{caps}");
        assert!(!caps.contains(secret), "{caps}");
        assert!(!caps.contains("ghp_"), "{caps}");
        assert!(rules.contains(&RedactionRule::GithubToken), "{rules:?}");
        assert!(rules.contains(&RedactionRule::KnownSecret), "{rules:?}");
        // The features are unchanged and still match the stored capabilities.
        assert!(snap.features.load_session && snap.features.close_session);
        use agentdock_core::PayloadRules;
        assert_eq!(snap.validate(), Ok(()));
    }

    /// #115 round 2 review, suggestion 2: a `TurnCancelled` limit that fires between turns is
    /// stored as `truncated` (no turn to cancel), and the next turn starts from a clean
    /// governor (not stopped, no cancel requested).
    #[test]
    fn limit_between_turns_does_not_reach_the_next_turn() {
        use agentdock_core::output::Channel;
        let redactor = Redactor::new(&[], &[]);
        let limits = OutputLimits {
            max_turn_bytes: 8,
            ..OutputLimits::default()
        };
        let mut g = OutputGovernor::new(limits, LimitAction::TurnCancelled);
        let outs = g.push_chunk(Channel::AgentMessage, "early update", 0, &redactor);
        assert!(g.cancel_requested());
        let items = output_items(None, outs, g.dropped_bytes());
        let limited: Vec<_> = items
            .iter()
            .filter_map(|(_, body, _)| match body {
                EventBody::SessionOutputLimited(p) => Some(p),
                _ => None,
            })
            .collect();
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0].turn_id, None);
        assert_eq!(limited[0].limit, OutputLimit::MaxTurnBytes);
        assert_eq!(limited[0].action, OutputLimitAction::Truncated);

        let _ = reset_for_turn(&mut g, &redactor);
        assert!(!g.cancel_requested());
        let turn = TurnId::generate();
        let mut outs = g.push_chunk(Channel::AgentMessage, "hi", 10, &redactor);
        outs.extend(g.end_turn(&redactor));
        let items = output_items(Some(&turn), outs, g.dropped_bytes());
        assert!(
            items.iter().any(|(_, body, _)| matches!(
                body,
                EventBody::SessionMessageDelta(p)
                    if p.content.text.as_deref() == Some("hi") && p.turn_id == Some(turn.clone())
            )),
            "the new turn's text is stored"
        );
        assert!(!items
            .iter()
            .any(|(_, body, _)| matches!(body, EventBody::SessionOutputLimited(_))));
    }

    /// #115 review, suggestion 5.
    #[test]
    fn artifact_root_inside_the_working_directory_is_refused() {
        let base = std::env::temp_dir().join(format!("agentdock-orch-root-{}", std::process::id()));
        let cwd = base.join("work tree");
        std::fs::create_dir_all(&cwd).unwrap();
        assert!(check_artifact_root(&cwd.join("artifacts"), &cwd).is_err());
        assert!(check_artifact_root(&cwd.join("x").join("..").join("artifacts"), &cwd).is_err());
        assert!(check_artifact_root(&cwd, &cwd).is_err());
        assert!(check_artifact_root(&base.join("app data").join("artifacts"), &cwd).is_ok());
        // A sibling whose name starts with the working directory's name is not inside it.
        assert!(check_artifact_root(&base.join("work tree 2"), &cwd).is_ok());
        let _ = std::fs::remove_dir_all(base);
    }
}
