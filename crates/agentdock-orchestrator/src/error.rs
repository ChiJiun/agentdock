use agentdock_core::SessionState;

/// Why the orchestrator may not start an agent or send it a prompt (P3-12 `dispatch_allowed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchRefusal {
    /// The adapter's entry breaks a launch rule (`AdapterConfig::check_launch_rules`).
    AdapterNotAllowed,
    /// The user has not confirmed the adapter's current terms and risks.
    TermsUnconfirmed,
}

impl DispatchRefusal {
    /// `Interruption.detail` of the task it pauses.
    // IPC: task_view.json `dispatch_refusals`.
    pub fn code(self) -> &'static str {
        match self {
            Self::AdapterNotAllowed => "adapter_not_allowed",
            Self::TermsUnconfirmed => "adapter_terms_unconfirmed",
        }
    }
}

/// Errors of the orchestrator. Messages never contain event payloads, environment values or
/// unredacted agent text (agent messages pass the session's `Redactor` first).
#[derive(Debug, thiserror::Error)]
pub enum OrchestratorError {
    #[error(transparent)]
    Store(#[from] agentdock_store::Error),
    /// A store write of the event loop failed during the turn (the store's message, which
    /// never contains payloads).
    #[error("an event of this turn could not be written: {0}")]
    WriteFailed(String),
    #[error("task not found")]
    TaskNotFound,
    /// The `SessionConfig` / store combination is refused before anything is written.
    #[error("invalid session config: {0}")]
    InvalidConfig(String),
    #[error("session not found")]
    SessionNotFound,
    /// Redacted reason; `session.state_changed starting → failed (launch_failed)` is written.
    #[error("agent launch failed: {0}")]
    LaunchFailed(String),
    /// The launch was aborted through its `abort` receiver (P4-3 §5A row H7).
    #[error("launch aborted")]
    Aborted,
    /// `shutdown` refuses while an approval of the session is pending (P4-3 §5A row H3).
    #[error("an approval of this session is still pending")]
    ApprovalPending,
    /// `close_disconnected` on a session that is neither `disconnected`, `closed` nor `failed`.
    #[error("session is not disconnected")]
    NotDisconnected,
    #[error("session is {0:?}, not idle")]
    NotIdle(SessionState),
    /// The user withdrew the prompt before its turn started; nothing was written or sent.
    #[error("the waiting prompt was withdrawn")]
    Withdrawn,
    /// The agent connection is closed (the session state says why).
    #[error("agent connection closed")]
    Closed,
    /// The launch, or a prompt of the orchestrator, was refused before anything was written.
    #[error("dispatch refused: {}", .0.code())]
    DispatchRefused(DispatchRefusal),
    /// The agent answered with an error (redacted).
    #[error("agent error: {0}")]
    Agent(String),
    /// A background task of the runtime failed (panic or cancellation).
    #[error("internal: {0}")]
    Internal(String),
}
