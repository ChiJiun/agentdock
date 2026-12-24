//! ACP client facade (P3-4, ADR-0002 decision 1). The only code in AgentDock that touches the
//! ACP SDK; every public item is an AgentDock type.
//!
//! Wiring: [`AgentProcess`] (P3-2) → stdout through [`framed_lines`] / stdin through
//! [`line_sink`] (P3-1) → `agent_client_protocol::Lines` → `Client.v1()`.
//!
//! Tasks (none of them ever holds a `std::sync::Mutex` across `.await`):
//! - the connection task runs the SDK's `connect_with` and emits [`AcpEvent::Closed`] when it
//!   ends for any reason;
//! - the process task owns the [`AgentProcess`]: it reports the direct child's exit and runs
//!   `AgentProcess::shutdown` on request.
//!
//! SDK callbacks run inside the SDK dispatch loop. They never wait for the user and never call
//! `block_task` (SDK `concepts/ordering.rs`): the notification callback awaits only free space
//! in the bounded event channel (deliberate backpressure), and the permission and fs callbacks
//! store the responder in the [`permissions`] / [`fs_requests`] queue and return (no file I/O).
//!
//! Client methods this facade does not register (`terminal/*`, `fs/*` unless
//! [`ClientOptions::client_fs`], anything else) are answered `-32601` method not found by the
//! SDK's unhandled-request fallback (`jsonrpc/incoming_actor.rs`, `reject_unhandled`).

mod events;
mod fs_requests;
mod permissions;

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{
    CancelNotification, ClientCapabilities, ContentBlock, FileSystemCapabilities,
    InitializeRequest, NewSessionRequest, PromptRequest, ReadTextFileRequest, ReadTextFileResponse,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SelectedPermissionOutcome, SessionConfigOptionValue, SessionNotification,
    SetSessionConfigOptionRequest, SetSessionModeRequest, TextContent, WriteTextFileRequest,
    WriteTextFileResponse,
};
use agent_client_protocol::v1::{ConnectionTo, Responder};
use agent_client_protocol::{
    is_connection_terminated, is_incoming_transport_closed, Agent, ErrorCode,
};
use agentdock_core::redact::{Redacted, Redactor};
use agentdock_process::{AgentCommand, AgentProcess, ExitKind, ProcessError, ShutdownTimeouts};
use futures::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::framing::{framed_lines, line_sink, FrameError, FramingStats, DEFAULT_MAX_LINE_BYTES};
pub use events::{
    AcpEvent, AcpSessionId, CloseReason, ConfigOptionView, FsRequest, FsResponse, FsTicket,
    ModeView, NewSessionInfo, PermissionDecision, PermissionKind, PermissionOptionView,
    PermissionTicket, StopReason, MAX_FS_WRITE_BYTES,
};
use fs_requests::{FsRegistry, FsResponder};
use permissions::{Outcome, PermissionRegistry, PermissionResponder};

/// Capacity of the event channel returned by [`AcpConnection::start`]. A full channel stops
/// the SDK from reading agent stdout (ADR-0002 S3: backpressure lives in AgentDock).
pub const EVENT_CHANNEL_CAPACITY: usize = 1024;

/// How long to wait for the missing half of "stdout closed" / "process exited" before deciding
/// the close reason, and how long an exited agent's remaining stdout may still be read.
const EXIT_GRACE: Duration = Duration::from_secs(2);

/// How long `shutdown` lets the connection task flush queued output (the `cancelled` answers)
/// before it is aborted.
const DRAIN_GRACE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub struct InitializeInfo {
    /// Always 1 on success.
    pub protocol_version: u16,
    /// Raw `agentCapabilities` object as received on the wire (`{}` when absent). P2-2 strips
    /// `_meta` and derives features; the facade derives nothing.
    pub agent_capabilities: Value,
    /// Raw `authMethods` entries as received.
    pub auth_methods: Vec<Value>,
    /// Raw `agentInfo`, if present and not `null`.
    pub agent_info: Option<Value>,
    /// Exactly the `clientCapabilities` object written to the agent.
    pub client_advertised: Value,
}

/// What the client advertises in `initialize`. Default: nothing beyond today's capabilities.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClientOptions {
    /// Advertise `fs.readTextFile` / `fs.writeTextFile` and forward those requests as
    /// [`AcpEvent::FsRequested`]. Copied from `AdapterConfig::client_fs`.
    pub client_fs: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct AcpTimeouts {
    /// Spawn to `initialize` response (PR #25 `initTimeoutMs`; Windows cold starts, X-1).
    pub initialize: Duration,
    pub new_session: Duration,
    /// Not used by the facade (`session/cancel` is a notification). P3-5 waits this long for
    /// the turn to end after `cancel` (P4-3 §5A row H2).
    pub cancel_ack: Duration,
}

impl Default for AcpTimeouts {
    /// 30 s, 30 s, 10 s.
    fn default() -> Self {
        Self {
            initialize: Duration::from_secs(30),
            new_session: Duration::from_secs(30),
            cancel_ack: Duration::from_secs(10),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AcpError {
    #[error("agent answered unsupported protocol version {0}")]
    UnsupportedProtocolVersion(u64),
    #[error("timed out waiting for {0}")]
    Timeout(&'static str),
    /// `message` and `data` (JSON-RPC `error.data`) are agent text (untrusted). `Display` leaves
    /// `data` out; callers store or show [`AcpError::redacted_text`].
    #[error("agent returned error {code}: {message}")]
    Agent {
        code: i64,
        message: String,
        data: Option<Value>,
    },
    #[error("connection closed")]
    Closed,
    #[error("unknown permission ticket")]
    UnknownTicket,
    #[error("option {0} was not offered")]
    OptionNotOffered(String),
    /// `respond_fs` got a response of the other kind (`WriteOk` to a read, `ReadOk` to a
    /// write): a caller bug. The ticket is used up and the agent was answered `-32603`.
    #[error("fs response does not match the request kind")]
    FsResponseMismatch,
    #[error(transparent)]
    Process(#[from] ProcessError),
}

/// ACP `auth_required` (JSON-RPC error code of `session/new`).
const AUTH_REQUIRED_CODE: i64 = -32000;

impl AcpError {
    /// The agent refused because the user has to sign in: by its code, or by name in the message
    /// (some agents answer with another code).
    pub fn is_auth_required(&self) -> bool {
        matches!(self, Self::Agent { code, message, .. }
            if *code == AUTH_REQUIRED_CODE || message.contains("auth_required"))
    }

    /// `Display` followed by the reason in the agent's `error.data`, redacted. ACP SDKs answer an
    /// unexpected failure with the message `Internal error` and the reason only in `data`: a
    /// string, or the `details` / `message` of an object; any other value is shown as JSON.
    ///
    /// Nothing is cut before the redaction, so the caller bounds the result, never the parts.
    pub fn redacted_text(&self, redactor: &Redactor) -> Redacted<String> {
        let mut text = self.to_string();
        let mut applied = BTreeSet::new();
        if let Self::Agent {
            message,
            data: Some(data),
            ..
        } = self
        {
            let named = ["details", "message"]
                .iter()
                .filter_map(|key| data.get(key)?.as_str())
                .find(|s| !s.is_empty());
            let reason = match (named.or(data.as_str()), data) {
                (Some(reason), _) => reason.to_owned(),
                (None, Value::Null) => String::new(),
                (None, data) => {
                    // As JSON text an escaped secret would not match, so its strings come first.
                    let red = redactor.redact_json(data);
                    applied = red.applied;
                    red.value.to_string()
                }
            };
            if !message.contains(&reason) {
                text = format!("{text}: {reason}");
            }
        }
        let mut red = redactor.redact_text(&text);
        red.applied.append(&mut applied);
        red
    }
}

/// A live ACP v1 connection to one supervised agent process.
///
/// Caller obligations:
/// - Drain the event receiver concurrently with [`prompt`](Self::prompt). While the channel is
///   full the SDK reads nothing from the agent, so a `prompt` awaited by the only task that
///   also reads the receiver can stall.
/// - Call [`respond_permission`](Self::respond_permission) only after `approval.resolved` is
///   persisted (contract `acp-capabilities.md` line 94).
/// - **Await [`shutdown`](Self::shutdown) before the app exits.** Dropping the connection kills
///   the process tree from `Drop`, but on Unix any exit that skips `Drop` (`std::process::exit`,
///   Tauri `app.exit()`, a signal) leaves the agent's process group running (spike S2
///   "Known gaps"). On Windows the Job Object is closed by the kernel in every case.
pub struct AcpConnection {
    cx: ConnectionTo<Agent>,
    events: mpsc::Sender<AcpEvent>,
    runtime: tokio::runtime::Handle,
    timeouts: AcpTimeouts,
    stats: Arc<Mutex<FramingStats>>,
    life: Lifecycle,
    /// The last [`NewSessionInfo`] of every session this connection opened; `set_mode` and
    /// `set_mode_config_option` only send what it offers (P3-10).
    sessions: Mutex<HashMap<AcpSessionId, NewSessionInfo>>,
}

impl std::fmt::Debug for AcpConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AcpConnection")
            .field("closed", &self.life.shared.closed.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

impl AcpConnection {
    /// Spawns the agent (P3-2), wires framing (P3-1) into `agent_client_protocol::Lines`, runs
    /// `initialize` with `protocolVersion: 1` and AgentDock's client capabilities (`fs` only
    /// when `opts.client_fs`, never `terminal`). Any answer other than version 1 ends the
    /// process and returns `UnsupportedProtocolVersion`; every other failure also ends the
    /// process tree before returning. Returns the connection and the bounded event receiver
    /// ([`EVENT_CHANNEL_CAPACITY`]). Must be called inside a Tokio runtime.
    pub async fn start(
        cmd: &AgentCommand,
        t: AcpTimeouts,
        opts: ClientOptions,
    ) -> Result<(Self, InitializeInfo, mpsc::Receiver<AcpEvent>), AcpError> {
        Self::start_with(cmd, t, opts, StartExtras::default()).await
    }

    async fn start_with(
        cmd: &AgentCommand,
        t: AcpTimeouts,
        opts: ClientOptions,
        extras: StartExtras,
    ) -> Result<(Self, InitializeInfo, mpsc::Receiver<AcpEvent>), AcpError> {
        let mut process = AgentProcess::spawn(cmd)?;
        let runtime = tokio::runtime::Handle::try_current()
            .map_err(|_| ProcessError::Supervision("a Tokio runtime is required".into()))?;
        let Some((stdin, stdout)) = process.take_stdio() else {
            process.shutdown(ShutdownTimeouts::default()).await;
            return Err(ProcessError::Supervision("agent stdio unavailable".into()).into());
        };

        let shared = Arc::new(Shared::default());
        let registry = Arc::new(PermissionRegistry::default());
        let fs = Arc::new(FsRegistry::default());
        let tap = Arc::new(InitTap::default());
        let (events_tx, events_rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);

        let (exit_tx, exit_rx) = watch::channel(None);
        let (proc_ctl_tx, proc_ctl_rx) = oneshot::channel();
        runtime.spawn(supervise(process, exit_tx, proc_ctl_rx, extras.stderr));

        let stats = Arc::new(Mutex::new(FramingStats::default()));
        let incoming = framed_lines(stdout, DEFAULT_MAX_LINE_BYTES, Arc::clone(&stats));
        // Backpressure gate (spike S3): the SDK reads every line into an unbounded queue
        // (`transport_incoming_lines_actor`), so a blocked callback alone does not stop reading
        // stdout. Before each line, wait until the event channel has room again.
        let incoming = futures::stream::unfold(
            (Box::pin(incoming), events_tx.clone()),
            |(mut lines, gate)| async move {
                // The permit is released at once; only "room exists" matters. An error means
                // the receiver is gone, and then nothing is gated any more.
                drop(gate.reserve().await);
                let item = lines.next().await?;
                Some((item, (lines, gate)))
            },
        );
        let incoming = incoming.inspect({
            let tap = Arc::clone(&tap);
            let shared = Arc::clone(&shared);
            move |item| match item {
                Ok(line) => tap.incoming(line),
                Err(e) => {
                    if e.get_ref()
                        .is_some_and(|inner| inner.downcast_ref::<FrameError>().is_some())
                    {
                        shared.line_too_long.store(true, Ordering::SeqCst);
                    }
                }
            }
        });
        let outgoing = line_sink(stdin).with({
            let tap = Arc::clone(&tap);
            move |line: String| {
                tap.outgoing(&line);
                futures::future::ready(Ok::<_, std::io::Error>(line))
            }
        });
        // Boxed so `run_connection`'s closures do not carry the full adapter type: with it,
        // their debug-info names hit the MSVC PDB limit (LNK4319) on the Windows CI runner.
        let outgoing: std::pin::Pin<Box<dyn futures::Sink<String, Error = std::io::Error> + Send>> =
            Box::pin(outgoing);
        let incoming: std::pin::Pin<
            Box<dyn futures::Stream<Item = std::io::Result<String>> + Send>,
        > = Box::pin(incoming);
        let transport = agent_client_protocol::Lines::new(outgoing, incoming);

        let (cx_tx, cx_rx) = oneshot::channel::<ConnectionTo<Agent>>();
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let conn_task = runtime.spawn(run_connection(
            transport,
            events_tx.clone(),
            Queues {
                permissions: Arc::clone(&registry),
                fs: opts.client_fs.then(|| Arc::clone(&fs)),
            },
            Arc::clone(&shared),
            cx_tx,
            stop_rx,
            exit_rx,
        ));

        let life = Lifecycle {
            shared,
            registry,
            fs,
            stop: Mutex::new(Some(stop_tx)),
            conn_task: Mutex::new(Some(conn_task)),
            proc_ctl: Mutex::new(Some(proc_ctl_tx)),
            outcome: tokio::sync::Mutex::new(None),
        };

        let handshake = async {
            let cx = cx_rx.await.map_err(|_| AcpError::Closed)?;
            let info = initialize(&cx, &tap, &life.shared, opts).await?;
            Ok::<_, AcpError>((cx, info))
        };
        let result = match tokio::time::timeout(t.initialize, handshake).await {
            Ok(result) => result,
            Err(_) => Err(AcpError::Timeout("initialize")),
        };
        match result {
            Ok((cx, info)) => Ok((
                Self {
                    cx,
                    events: events_tx,
                    runtime,
                    timeouts: t,
                    stats,
                    life,
                    sessions: Mutex::new(HashMap::new()),
                },
                info,
                events_rx,
            )),
            Err(e) => {
                life.shutdown().await;
                Err(e)
            }
        }
    }

    /// `session/new`, returning only the session id (see [`new_session_info`](Self::new_session_info)).
    pub async fn new_session(&self, cwd: &Path) -> Result<AcpSessionId, AcpError> {
        self.new_session_info(cwd).await.map(|info| info.id)
    }

    /// `session/new` and the optional `modes` / `configOptions` of its response (absent →
    /// `None` / empty, never an error). The result is also kept as the session's offer for
    /// [`set_mode`](Self::set_mode) and [`set_mode_config_option`](Self::set_mode_config_option).
    pub async fn new_session_info(&self, cwd: &Path) -> Result<NewSessionInfo, AcpError> {
        self.ensure_open()?;
        let request = self
            .cx
            .send_request(NewSessionRequest::new(cwd.to_path_buf()))
            .block_task();
        let response = match tokio::time::timeout(self.timeouts.new_session, request).await {
            Err(_) => return Err(AcpError::Timeout("session/new")),
            Ok(Ok(response)) => response,
            Ok(Err(e)) => return Err(self.life.shared.map_error(e)),
        };
        let info = events::new_session_info(response);
        lock(&self.sessions).insert(info.id.clone(), info.clone());
        Ok(info)
    }

    /// `session/set_mode`. `mode_id` must be one of the session's `available_modes` from its
    /// [`NewSessionInfo`] and not one of `adapters::FORBIDDEN_PERMISSION_MODES`; otherwise
    /// `Err(OptionNotOffered)` and nothing is sent. Waits for the agent's answer at most
    /// `AcpTimeouts::new_session`.
    ///
    /// The offer is the one recorded by [`new_session_info`](Self::new_session_info) when the
    /// session was opened. It is **not** updated by later `current_mode_update` /
    /// `config_option_update` notifications or by `session/set_config_option` answers.
    pub async fn set_mode(&self, session: &AcpSessionId, mode_id: &str) -> Result<(), AcpError> {
        check_set_mode(lock(&self.sessions).get(session), mode_id)?;
        self.ensure_open()?;
        let request = self
            .cx
            .send_request(SetSessionModeRequest::new(
                session.0.clone(),
                mode_id.to_owned(),
            ))
            .block_task();
        match tokio::time::timeout(self.timeouts.new_session, request).await {
            Err(_) => Err(AcpError::Timeout("session/set_mode")),
            Ok(Ok(_)) => Ok(()),
            Ok(Err(e)) => Err(self.life.shared.map_error(e)),
        }
    }

    /// `session/set_config_option` for a `select` option whose category is exactly `mode`, with
    /// a value that option offers (from the session's [`NewSessionInfo`]) and that is not one of
    /// `adapters::FORBIDDEN_PERMISSION_MODES`. Any other option (`model`, `thought_level`,
    /// `model_config`, no category, any other spelling, ...) or value → `Err(OptionNotOffered)`
    /// and nothing is sent: AgentDock never changes the agent's model or effort (P3-10 §1).
    /// Waits for the agent's answer at most `AcpTimeouts::new_session`.
    ///
    /// Like [`set_mode`](Self::set_mode), the offer is the one recorded when the session was
    /// opened; later notifications and answers do not update it.
    pub async fn set_mode_config_option(
        &self,
        session: &AcpSessionId,
        config_id: &str,
        value: &str,
    ) -> Result<(), AcpError> {
        check_set_mode_config_option(lock(&self.sessions).get(session), config_id, value)?;
        self.ensure_open()?;
        let request = SetSessionConfigOptionRequest::new(
            session.0.clone(),
            config_id.to_owned(),
            SessionConfigOptionValue::value_id(value.to_owned()),
        );
        let request = self.cx.send_request(request).block_task();
        match tokio::time::timeout(self.timeouts.new_session, request).await {
            Err(_) => Err(AcpError::Timeout("session/set_config_option")),
            Ok(Ok(_)) => Ok(()),
            Ok(Err(e)) => Err(self.life.shared.map_error(e)),
        }
    }

    /// Sends one text prompt and resolves at the end of the turn. Updates arrive on the event
    /// channel meanwhile; every update the agent sent before its response is already in the
    /// channel when this returns. No timeout: turns can be long; use [`cancel`](Self::cancel).
    pub async fn prompt(&self, session: &AcpSessionId, text: &str) -> Result<StopReason, AcpError> {
        self.ensure_open()?;
        let request = PromptRequest::new(
            session.0.clone(),
            vec![ContentBlock::Text(TextContent::new(text))],
        );
        let response = self
            .cx
            .send_request(request)
            .block_task()
            .await
            .map_err(|e| self.life.shared.map_error(e))?;
        events::stop_reason_from_sdk(response.stop_reason).ok_or_else(|| AcpError::Agent {
            code: 0,
            message: "unknown stop reason".into(),
            data: None,
        })
    }

    /// Sends `session/cancel` and answers every forwarded or queued permission of this session
    /// with `cancelled` (ACP v1, contract line 26). The permissions are answered even when the
    /// notification could not be sent (`Err(Closed)`).
    ///
    /// A `session/request_permission` the agent sends after this call is forwarded as usual;
    /// the caller refuses it (P4-3 §5A row C5).
    pub async fn cancel(&self, session: &AcpSessionId) -> Result<(), AcpError> {
        let sent = self.ensure_open().and_then(|()| {
            self.cx
                .send_notification(CancelNotification::new(session.0.clone()))
                .map_err(|e| self.life.shared.map_error(e))
        });
        self.life.registry.cancel_session(session);
        sent
    }

    /// Must be called only AFTER the caller has persisted `approval.resolved` (contract
    /// `acp-capabilities.md` line 94).
    ///
    /// `Selected` answers the ticket and promotes the session's next waiting request (emits its
    /// `PermissionRequested`). `Cancelled` answers the ticket, then answers every waiting request
    /// of the same session `cancelled` and drops them: nothing is promoted and no event is
    /// emitted. Errors (`UnknownTicket`, `OptionNotOffered`, `Closed`) send nothing to the agent.
    pub fn respond_permission(
        &self,
        ticket: PermissionTicket,
        decision: PermissionDecision,
    ) -> Result<(), AcpError> {
        if let Some(event) = self.life.registry.respond(ticket, decision)? {
            self.emit_detached(event);
        }
        Ok(())
    }

    /// Answers one queued fs request. `Err(UnknownTicket)` when it is already answered or the
    /// connection is closed (every queued request was then answered `-32603`). A response of
    /// the other kind (`WriteOk` to a read, `ReadOk` to a write) is answered `-32603` "file
    /// operation failed", uses up the ticket and returns `Err(FsResponseMismatch)`.
    pub fn respond_fs(&self, ticket: FsTicket, response: FsResponse) -> Result<(), AcpError> {
        self.life.fs.respond(ticket, response)
    }

    /// Answers every open permission `cancelled`, ends the connection, then
    /// `AgentProcess::shutdown` (stdin close, grace, kill the whole tree). Idempotent: later
    /// calls return the first result. Emits `Closed { ShutDown }` unless the connection had
    /// already closed.
    ///
    /// NOTE: this answers `cancelled` without persisting anything; P3-5 calls it only after
    /// every recorded approval of the session is resolved (P3-5 §5 step 9), so the only tickets
    /// answered here are ones that were never recorded.
    pub async fn shutdown(&self) -> ExitKind {
        self.life.shutdown().await
    }

    /// Line counters of the agent's stdout (P3-1), for diagnostics. Counts lines read from
    /// the pipe, which can be ahead of the events delivered so far.
    pub fn framing_stats(&self) -> FramingStats {
        *lock(&self.stats)
    }

    fn ensure_open(&self) -> Result<(), AcpError> {
        if self.life.shared.closed.load(Ordering::SeqCst) {
            Err(AcpError::Closed)
        } else {
            Ok(())
        }
    }

    /// Emits from synchronous code without waiting: `try_send`, and only if the channel is full
    /// a task that waits for space.
    fn emit_detached(&self, event: AcpEvent) {
        match self.events.try_send(event) {
            Ok(()) | Err(mpsc::error::TrySendError::Closed(_)) => {}
            Err(mpsc::error::TrySendError::Full(event)) => {
                let tx = self.events.clone();
                self.runtime.spawn(async move {
                    let _ = tx.send(event).await;
                });
            }
        }
    }
}

#[derive(Default)]
struct Shared {
    /// The connection task finished; nothing can be sent any more.
    closed: AtomicBool,
    shutting_down: AtomicBool,
    /// Set by the stdout inspector when framing reported `LineTooLong`.
    line_too_long: AtomicBool,
}

impl Shared {
    fn map_error(&self, e: agent_client_protocol::Error) -> AcpError {
        if self.closed.load(Ordering::SeqCst)
            || is_incoming_transport_closed(&e)
            || is_connection_terminated(&e)
        {
            AcpError::Closed
        } else {
            AcpError::Agent {
                code: i64::from(e.code.value()),
                message: e.message,
                data: e.data,
            }
        }
    }
}

/// Shutdown state shared by `start` failures and `AcpConnection::shutdown`.
struct Lifecycle {
    shared: Arc<Shared>,
    registry: Arc<PermissionRegistry>,
    fs: Arc<FsRegistry>,
    stop: Mutex<Option<oneshot::Sender<()>>>,
    conn_task: Mutex<Option<JoinHandle<()>>>,
    proc_ctl: Mutex<Option<oneshot::Sender<oneshot::Sender<ExitKind>>>>,
    /// Result of the first completed shutdown. A Tokio mutex: concurrent callers wait for it.
    outcome: tokio::sync::Mutex<Option<ExitKind>>,
}

impl Lifecycle {
    async fn shutdown(&self) -> ExitKind {
        let mut outcome = self.outcome.lock().await;
        if let Some(kind) = outcome.as_ref() {
            return kind.clone();
        }
        self.shared.shutting_down.store(true, Ordering::SeqCst);
        // Queue the `cancelled` / `-32603` answers before the connection stops, so they are
        // flushed.
        self.registry.close();
        self.fs.close();
        if let Some(stop) = take(&self.stop) {
            let _ = stop.send(());
        }
        if let Some(mut task) = take(&self.conn_task) {
            if tokio::time::timeout(DRAIN_GRACE, &mut task).await.is_err() {
                // The agent stopped reading stdin, or nobody drains the event channel.
                task.abort();
            }
        }
        let kind = match take(&self.proc_ctl) {
            Some(ctl) => {
                let (reply_tx, reply_rx) = oneshot::channel();
                if ctl.send(reply_tx).is_ok() {
                    reply_rx.await.unwrap_or(ExitKind::Terminated)
                } else {
                    ExitKind::Terminated
                }
            }
            None => ExitKind::Terminated,
        };
        *outcome = Some(kind.clone());
        kind
    }
}

/// What [`AcpConnection::set_mode`] may send: `mode_id` is offered by `info` (the session's
/// recorded offer; `None` = a session this connection did not open) and is not a forbidden
/// bypass id.
fn check_set_mode(info: Option<&NewSessionInfo>, mode_id: &str) -> Result<(), AcpError> {
    let offered = !crate::adapters::is_forbidden_permission_mode(mode_id)
        && info.is_some_and(|info| info.available_modes.iter().any(|m| m.id == mode_id));
    if offered {
        Ok(())
    } else {
        Err(AcpError::OptionNotOffered(mode_id.to_owned()))
    }
}

/// What [`AcpConnection::set_mode_config_option`] may send. An allow-list: only an option whose
/// category is exactly the wire string `mode`. `OptionNotOffered` names `config_id` when there is
/// no such `mode` option, else `value`.
fn check_set_mode_config_option(
    info: Option<&NewSessionInfo>,
    config_id: &str,
    value: &str,
) -> Result<(), AcpError> {
    let option = info.and_then(|info| {
        info.config_options
            .iter()
            .find(|o| o.id == config_id && o.category.as_deref() == Some("mode"))
    });
    let Some(option) = option else {
        return Err(AcpError::OptionNotOffered(config_id.to_owned()));
    };
    if crate::adapters::is_forbidden_permission_mode(value)
        || !option.values.iter().any(|v| v == value)
    {
        return Err(AcpError::OptionNotOffered(value.to_owned()));
    }
    Ok(())
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn take<T>(m: &Mutex<Option<T>>) -> Option<T> {
    lock(m).take()
}

// ---- stderr capture for the adapter connection test (P3-11) --------------------------------

/// Optional additions to [`AcpConnection::start`]; later options join this struct.
#[derive(Default)]
struct StartExtras {
    stderr: Option<StderrSnapshot>,
}

/// The agent's stderr tail (`AgentProcess::stderr_tail`, ≤ 64 KiB, lossy UTF-8) taken when the
/// process task shuts the tree down. Empty before that and when spawning failed. Not redacted:
/// the caller redacts (P2-7) before showing or storing it.
#[derive(Debug, Clone, Default)]
pub struct StderrSnapshot(Arc<Mutex<String>>);

impl StderrSnapshot {
    pub fn get(&self) -> String {
        lock(&self.0).clone()
    }

    fn set(&self, tail: String) {
        *lock(&self.0) = tail;
    }
}

impl AcpConnection {
    /// [`start`](Self::start) that also captures the agent's stderr. The snapshot is filled
    /// before a failed start returns, and by [`shutdown`](Self::shutdown) after a successful one.
    pub async fn start_capturing_stderr(
        cmd: &AgentCommand,
        t: AcpTimeouts,
        opts: ClientOptions,
    ) -> (
        StderrSnapshot,
        Result<(Self, InitializeInfo, mpsc::Receiver<AcpEvent>), AcpError>,
    ) {
        let stderr = StderrSnapshot::default();
        let extras = StartExtras {
            stderr: Some(stderr.clone()),
        };
        let result = Self::start_with(cmd, t, opts, extras).await;
        (stderr, result)
    }
}

/// Owns the agent process: reports the direct child's exit on `exit_tx` and runs the orderly
/// shutdown when asked. If the request side is dropped without asking (the connection was
/// dropped), dropping the `AgentProcess` kills the tree.
async fn supervise(
    mut process: AgentProcess,
    exit_tx: watch::Sender<Option<Option<i32>>>,
    mut ctl: oneshot::Receiver<oneshot::Sender<ExitKind>>,
    stderr: Option<StderrSnapshot>,
) {
    let mut exited = false;
    loop {
        tokio::select! {
            request = &mut ctl => {
                if let Ok(reply) = request {
                    let kind = process.shutdown(ShutdownTimeouts::default()).await;
                    if let Some(stderr) = &stderr {
                        stderr.set(process.stderr_tail());
                    }
                    let _ = reply.send(kind);
                }
                return;
            }
            code = process.wait(), if !exited => {
                exited = true;
                if let Ok(code) = code {
                    let _ = exit_tx.send(Some(code));
                }
            }
        }
    }
}

/// Resolves with the exit code once the process task has seen the direct child exit; never
/// resolves if it never will.
async fn exit_code(rx: &mut watch::Receiver<Option<Option<i32>>>) -> Option<i32> {
    let code = rx
        .wait_for(Option::is_some)
        .await
        .map(|code| code.flatten());
    match code {
        Ok(code) => code,
        Err(_) => std::future::pending().await,
    }
}

enum End {
    Stop,
    IncomingClosed,
    ProcessExited(Option<i32>),
}

/// The queues the SDK callbacks fill.
struct Queues {
    permissions: Arc<PermissionRegistry>,
    /// `Some` only when `ClientOptions::client_fs`: the fs handlers are registered then only.
    fs: Option<Arc<FsRegistry>>,
}

async fn run_connection<T>(
    transport: T,
    events: mpsc::Sender<AcpEvent>,
    queues: Queues,
    shared: Arc<Shared>,
    cx_tx: oneshot::Sender<ConnectionTo<Agent>>,
    mut stop: oneshot::Receiver<()>,
    exit_rx: watch::Receiver<Option<Option<i32>>>,
) where
    T: agent_client_protocol::ConnectTo<agent_client_protocol::Client> + 'static,
{
    let Queues {
        permissions: registry,
        fs,
    } = queues;
    let notification_tx = events.clone();
    let permission_tx = events.clone();
    let permission_registry = Arc::clone(&registry);
    let mut exit_main = exit_rx.clone();
    let main = async move |cx: ConnectionTo<Agent>| {
        let _ = cx_tx.send(cx.clone());
        let end = tokio::select! {
            _ = &mut stop => End::Stop,
            () = cx.incoming_closed() => End::IncomingClosed,
            code = exit_code(&mut exit_main) => {
                // Lines the agent wrote before exiting are still read, unless a grandchild
                // keeps stdout open: then stop waiting after EXIT_GRACE.
                tokio::select! {
                    _ = &mut stop => End::Stop,
                    () = cx.incoming_closed() => End::ProcessExited(code),
                    () = tokio::time::sleep(EXIT_GRACE) => End::ProcessExited(code),
                }
            }
        };
        Ok(end)
    };
    let builder = agent_client_protocol::Client
        .v1()
        .on_receive_notification(
            async move |n: SessionNotification, _cx| {
                if let Ok(update) = serde_json::to_value(&n.update) {
                    let session = AcpSessionId(n.session_id.0.to_string());
                    // Deliberate backpressure: while the channel is full the dispatch loop
                    // waits here, and the read gate in `start` stops reading agent stdout.
                    let _ = notification_tx
                        .send(AcpEvent::SessionUpdate { session, update })
                        .await;
                }
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |request: RequestPermissionRequest,
                        responder: Responder<RequestPermissionResponse>,
                        _cx| {
                let session = AcpSessionId(request.session_id.0.to_string());
                let tool_call = serde_json::to_value(&request.tool_call).unwrap_or(Value::Null);
                let options = request.options.iter().map(events::option_view).collect();
                let meta = request.meta.clone().map(Value::Object);
                // Never waits for the user: the responder is stored and answered later by
                // `respond_permission`. Only free channel space is awaited, as for updates,
                // which keeps this event behind the updates the agent sent before it.
                let event = permission_registry.enqueue(
                    session,
                    tool_call,
                    options,
                    meta,
                    Box::new(SdkResponder(responder)),
                );
                if let Some(event) = event {
                    let _ = permission_tx.send(event).await;
                }
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        );
    let result = match fs.clone() {
        // Not advertised: no handler, so the SDK keeps answering `fs/*` with `-32601`.
        None => builder.connect_with(transport, main).await,
        Some(fs) => {
            let (read_fs, read_tx) = (Arc::clone(&fs), events.clone());
            let write_tx = events.clone();
            builder
                .on_receive_request(
                    async move |request: ReadTextFileRequest,
                                responder: Responder<ReadTextFileResponse>,
                                _cx| {
                        let fs_request = FsRequest::Read {
                            path: request.path.to_string_lossy().into_owned(),
                            line: request.line,
                            limit: request.limit,
                        };
                        let session = AcpSessionId(request.session_id.0.to_string());
                        forward_fs(&read_fs, &read_tx, session, fs_request, SdkRead(responder))
                            .await;
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |request: WriteTextFileRequest,
                                responder: Responder<WriteTextFileResponse>,
                                _cx| {
                        if request.content.len() > MAX_FS_WRITE_BYTES {
                            // Answered here; never forwarded, never recorded (P4-6 §11 path 1).
                            let _ =
                                responder.respond_with_error(agent_client_protocol::Error::new(
                                    ErrorCode::INVALID_PARAMS,
                                    "file too large",
                                ));
                            return Ok(());
                        }
                        let fs_request = FsRequest::Write {
                            path: request.path.to_string_lossy().into_owned(),
                            content: request.content,
                        };
                        let session = AcpSessionId(request.session_id.0.to_string());
                        forward_fs(&fs, &write_tx, session, fs_request, SdkWrite(responder)).await;
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .connect_with(transport, main)
                .await
        }
    };

    let reason = close_reason(result, &shared, exit_rx).await;
    shared.closed.store(true, Ordering::SeqCst);
    registry.close();
    if let Some(fs) = &fs {
        fs.close();
    }
    let _ = events.send(AcpEvent::Closed { reason }).await;
}

/// Queues one fs request and emits its event. Never waits for the answer: only free channel
/// space is awaited, as for updates and permissions.
async fn forward_fs(
    fs: &FsRegistry,
    events: &mpsc::Sender<AcpEvent>,
    session: AcpSessionId,
    request: FsRequest,
    responder: impl FsResponder + 'static,
) {
    if let Some(ticket) = fs.enqueue(Box::new(responder)) {
        let _ = events
            .send(AcpEvent::FsRequested {
                ticket,
                session,
                request,
            })
            .await;
    }
}

async fn close_reason(
    result: Result<End, agent_client_protocol::Error>,
    shared: &Shared,
    mut exit_rx: watch::Receiver<Option<Option<i32>>>,
) -> CloseReason {
    if shared.shutting_down.load(Ordering::SeqCst) {
        return CloseReason::ShutDown;
    }
    match result {
        Ok(End::Stop) => CloseReason::ShutDown,
        Ok(End::ProcessExited(code)) => CloseReason::ProcessExited { code },
        Ok(End::IncomingClosed) => {
            match tokio::time::timeout(EXIT_GRACE, exit_code(&mut exit_rx)).await {
                Ok(code) => CloseReason::ProcessExited { code },
                Err(_) => CloseReason::ProtocolError("agent closed stdout without exiting".into()),
            }
        }
        Err(e) => {
            if shared.line_too_long.load(Ordering::SeqCst) {
                return CloseReason::LineTooLong;
            }
            // A write to an exited agent fails too; the exit is the real cause then.
            match tokio::time::timeout(EXIT_GRACE, exit_code(&mut exit_rx)).await {
                Ok(code) => CloseReason::ProcessExited { code },
                // SDK code and message only: `data` may echo agent bytes.
                Err(_) => CloseReason::ProtocolError(format!("{} ({})", e.message, e.code.value())),
            }
        }
    }
}

/// Sends `initialize` from `start`'s own task (not an SDK callback, so `block_task` is safe)
/// and checks the version. The SDK v1 client already rejects a non-1 answer with an error; the
/// version number for `UnsupportedProtocolVersion` comes from the raw response.
async fn initialize(
    cx: &ConnectionTo<Agent>,
    tap: &InitTap,
    shared: &Shared,
    opts: ClientOptions,
) -> Result<InitializeInfo, AcpError> {
    let capabilities = ClientCapabilities::new()
        .fs(FileSystemCapabilities::new()
            .read_text_file(opts.client_fs)
            .write_text_file(opts.client_fs))
        .terminal(false);
    let request =
        InitializeRequest::new(ProtocolVersion::V1).client_capabilities(capabilities.clone());
    let result = cx.send_request(request).block_task().await;
    let captured = tap.finish();
    let raw = captured
        .response
        .as_ref()
        .and_then(|r| r.get("result"))
        .filter(|r| r.is_object());
    let raw_version = raw
        .and_then(|r| r.get("protocolVersion"))
        .and_then(Value::as_u64);
    if let Some(version) = raw_version.filter(|v| *v != 1) {
        return Err(AcpError::UnsupportedProtocolVersion(version));
    }
    let response = result.map_err(|e| shared.map_error(e))?;
    let version = response.protocol_version.as_u16();
    if version != 1 {
        return Err(AcpError::UnsupportedProtocolVersion(u64::from(version)));
    }
    let agent_capabilities = match raw {
        Some(r) => r
            .get("agentCapabilities")
            .cloned()
            .unwrap_or_else(|| Value::Object(serde_json::Map::new())),
        // Not captured (should not happen): fall back to the SDK type.
        None => serde_json::to_value(&response.agent_capabilities)
            .unwrap_or_else(|_| Value::Object(serde_json::Map::new())),
    };
    let auth_methods = raw
        .and_then(|r| r.get("authMethods"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let agent_info = raw
        .and_then(|r| r.get("agentInfo"))
        .filter(|v| !v.is_null())
        .cloned();
    let client_advertised = match captured.client_capabilities {
        Some(sent) => sent,
        None => serde_json::to_value(&capabilities)
            .unwrap_or_else(|_| Value::Object(serde_json::Map::new())),
    };
    Ok(InitializeInfo {
        protocol_version: version,
        agent_capabilities,
        auth_methods,
        agent_info,
        client_advertised,
    })
}

/// Copies the `initialize` request and response from the wire, so `InitializeInfo` is the raw
/// JSON (not re-serialized SDK types) and the refused version number is known. Lines are only
/// parsed until `initialize` completes.
#[derive(Default)]
struct InitTap {
    state: Mutex<TapState>,
}

#[derive(Default)]
struct TapState {
    done: bool,
    request_id: Option<Value>,
    client_capabilities: Option<Value>,
    response: Option<Value>,
}

impl InitTap {
    fn outgoing(&self, line: &str) {
        let mut state = lock(&self.state);
        if state.done || state.request_id.is_some() {
            return;
        }
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if message.get("method").and_then(Value::as_str) == Some("initialize") {
            state.request_id = message.get("id").cloned();
            state.client_capabilities = message
                .get("params")
                .and_then(|p| p.get("clientCapabilities"))
                .cloned();
        }
    }

    fn incoming(&self, line: &str) {
        let id = {
            let state = lock(&self.state);
            if state.done || state.response.is_some() {
                return;
            }
            match &state.request_id {
                Some(id) => id.clone(),
                None => return,
            }
        };
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if message.get("method").is_none() && message.get("id") == Some(&id) {
            let mut state = lock(&self.state);
            if !state.done {
                state.response = Some(message);
            }
        }
    }

    /// Stops inspecting and returns what was captured.
    fn finish(&self) -> TapState {
        let mut state = lock(&self.state);
        state.done = true;
        TapState {
            done: true,
            request_id: state.request_id.take(),
            client_capabilities: state.client_capabilities.take(),
            response: state.response.take(),
        }
    }
}

struct SdkResponder(Responder<RequestPermissionResponse>);

impl PermissionResponder for SdkResponder {
    fn respond(self: Box<Self>, outcome: Outcome) {
        let outcome = match outcome {
            Outcome::Selected(option_id) => {
                RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option_id))
            }
            Outcome::Cancelled => RequestPermissionOutcome::Cancelled,
        };
        // Fails only when the connection is gone; there is nobody left to answer then.
        let _ = self.0.respond(RequestPermissionResponse::new(outcome));
    }
}

/// `-32603` "file operation failed": the answer to a response of the wrong kind.
fn fs_mismatch() -> agent_client_protocol::Error {
    agent_client_protocol::Error::new(ErrorCode::INTERNAL_ERROR, "file operation failed")
}

fn fs_refused(code: i32, message: &'static str) -> agent_client_protocol::Error {
    agent_client_protocol::Error::new(ErrorCode::new(code), message)
}

struct SdkRead(Responder<ReadTextFileResponse>);

impl FsResponder for SdkRead {
    fn respond(self: Box<Self>, response: FsResponse) -> Result<(), AcpError> {
        // The sends fail only when the connection is gone; nobody is left to answer then.
        let _ = match response {
            FsResponse::ReadOk { content } => self.0.respond(ReadTextFileResponse::new(content)),
            FsResponse::Refused { code, message } => {
                self.0.respond_with_error(fs_refused(code, message))
            }
            FsResponse::WriteOk => {
                let _ = self.0.respond_with_error(fs_mismatch());
                return Err(AcpError::FsResponseMismatch);
            }
        };
        Ok(())
    }
}

struct SdkWrite(Responder<WriteTextFileResponse>);

impl FsResponder for SdkWrite {
    fn respond(self: Box<Self>, response: FsResponse) -> Result<(), AcpError> {
        let _ = match response {
            FsResponse::WriteOk => self.0.respond(WriteTextFileResponse::new()),
            FsResponse::Refused { code, message } => {
                self.0.respond_with_error(fs_refused(code, message))
            }
            FsResponse::ReadOk { .. } => {
                let _ = self.0.respond_with_error(fs_mismatch());
                return Err(AcpError::FsResponseMismatch);
            }
        };
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    use serde_json::json;

    /// A response of the wrong kind reaches the agent as this error (P4-6 §4 fixed strings).
    #[test]
    fn fs_mismatch_is_internal_error_file_operation_failed() {
        let err = serde_json::to_value(fs_mismatch()).unwrap();
        assert_eq!(err["code"], -32603, "{err}");
        assert_eq!(err["message"], "file operation failed", "{err}");
    }

    fn option(id: &str, category: Option<&str>, values: &[&str]) -> ConfigOptionView {
        ConfigOptionView {
            id: id.into(),
            category: category.map(str::to_owned),
            current_value: values.first().map(|v| (*v).to_owned()),
            values: values.iter().map(|v| (*v).to_owned()).collect(),
        }
    }

    fn info(modes: &[&str], config_options: Vec<ConfigOptionView>) -> NewSessionInfo {
        NewSessionInfo {
            id: AcpSessionId("s".into()),
            current_mode: modes.first().map(|m| (*m).to_owned()),
            available_modes: modes
                .iter()
                .map(|m| ModeView {
                    id: (*m).to_owned(),
                    name: (*m).to_owned(),
                })
                .collect(),
            config_options,
        }
    }

    fn not_offered(result: Result<(), AcpError>) -> String {
        match result {
            Err(AcpError::OptionNotOffered(named)) => named,
            other => panic!("expected OptionNotOffered, got {other:?}"),
        }
    }

    #[test]
    fn redacted_text_adds_the_reason_in_error_data() {
        let secret = "abc\"def\\ghi!known";
        let redactor = Redactor::new(&[secret.to_owned()], &[]);
        let token = format!("ghp_{}", "0".repeat(36));
        let text = |data: Value| {
            let error = AcpError::Agent {
                code: -32603,
                message: "Internal error".into(),
                data: Some(data),
            };
            assert_eq!(
                error.to_string(),
                "agent returned error -32603: Internal error"
            );
            error.redacted_text(&redactor).value
        };
        let with = |reason: &str| format!("agent returned error -32603: Internal error{reason}");
        for (data, reason) in [
            (json!("refused"), ": refused"),
            (json!({"details": "refused", "message": "m"}), ": refused"),
            (json!({"details": "", "message": "m"}), ": m"),
            (json!({"details": {"n": 1}}), r#": {"details":{"n":1}}"#),
            (json!([1, true]), ": [1,true]"),
            (json!("Internal error"), ""),
            (json!(""), ""),
            (json!(null), ""),
            (json!({"details": token}), ": [REDACTED:github_token]"),
            (json!([secret]), r#": ["[REDACTED:known_secret]"]"#),
        ] {
            assert_eq!(text(data.clone()), with(reason), "{data}");
        }
        let long = text(json!([format!("{} {token}", "a".repeat(70_000))]));
        assert!(long.chars().count() <= agentdock_core::redact::MAX_TEXT_CHARS);
        assert!(!long.contains("ghp_0"));
    }

    /// Only category `mode` (exact wire string) is settable: an allow-list, not a deny-list of
    /// `model` / `thought_level`.
    #[test]
    fn only_mode_category_options_are_settable() {
        let mut options = vec![option("m", Some("mode"), &["code"])];
        let others = [
            None,
            Some("model"),
            Some("model_config"),
            Some("thought_level"),
            Some("speed"),
            Some("Mode"),
            Some("MODE"),
            Some(" mode"),
            Some("_mode"),
        ];
        for (i, category) in others.iter().enumerate() {
            options.push(option(&format!("o{i}"), *category, &["code"]));
        }
        let info = info(&[], options);
        assert!(check_set_mode_config_option(Some(&info), "m", "code").is_ok());
        for (i, category) in others.iter().enumerate() {
            let id = format!("o{i}");
            assert_eq!(
                not_offered(check_set_mode_config_option(Some(&info), &id, "code")),
                id,
                "{category:?}"
            );
        }
        assert_eq!(
            not_offered(check_set_mode_config_option(Some(&info), "m", "ask")),
            "ask"
        );
        assert_eq!(
            not_offered(check_set_mode_config_option(None, "m", "code")),
            "m"
        );
    }

    /// The bypass ids are refused by both methods even when the agent offers them.
    #[test]
    fn forbidden_modes_are_refused_even_when_offered() {
        let info = info(
            &["default", "bypassPermissions", "AGENT-FULL-ACCESS"],
            vec![option(
                "m",
                Some("mode"),
                &["default", "Agent-Full-Access", "bypasspermissions"],
            )],
        );
        assert!(check_set_mode(Some(&info), "default").is_ok());
        assert!(check_set_mode_config_option(Some(&info), "m", "default").is_ok());
        for id in ["bypassPermissions", "AGENT-FULL-ACCESS"] {
            assert_eq!(not_offered(check_set_mode(Some(&info), id)), id);
        }
        for value in ["Agent-Full-Access", "bypasspermissions"] {
            assert_eq!(
                not_offered(check_set_mode_config_option(Some(&info), "m", value)),
                value
            );
        }
        assert_eq!(not_offered(check_set_mode(None, "default")), "default");
    }
}
