use agentdock_core::SessionState;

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
    /// The agent connection is closed (the session state says why).
    #[error("agent connection closed")]
    Closed,
    /// The agent answered with an error (redacted).
    #[error("agent error: {0}")]
    Agent(String),
    /// A background task of the runtime failed (panic or cancellation).
    #[error("internal: {0}")]
    Internal(String),
}
