//! AgentDock-owned types the facade emits and accepts (P3-4 §4). No SDK type is public.

use agent_client_protocol::v1::schema::{
    NewSessionResponse, PermissionOption, PermissionOptionKind, SessionConfigKind,
    SessionConfigOption, SessionConfigSelectOptions, StopReason as SdkStopReason,
};

/// The agent's `sessionId` (contract: `external_session_id`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AcpSessionId(pub String);

/// Facade-local permission handle: monotonically increasing per connection, never reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PermissionTicket(pub u64);

#[derive(Debug, Clone, PartialEq)]
pub struct PermissionOptionView {
    /// The agent's `optionId`; the only value `respond_permission` accepts.
    pub option_id: String,
    /// Agent-chosen label; untrusted, never used to decide anything.
    pub name: String,
    pub kind: PermissionKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
    /// A kind this SDK version does not know (the schema enum is `#[non_exhaustive]`).
    Unknown,
}

/// One entry of `modes.availableModes` in the `session/new` response (P3-10). Agent data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeView {
    pub id: String,
    /// Agent-chosen label; untrusted, never used to decide anything.
    pub name: String,
}

/// One entry of `configOptions` in the `session/new` response (P3-10). Agent data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigOptionView {
    pub id: String,
    // not IPC: ACP wire value ("mode" | "model" | "model_config" | "thought_level" | any other
    // string the agent sends); `None` when absent or not a string.
    pub category: Option<String>,
    /// `currentValue` of a `select` option; `None` for a boolean option.
    pub current_value: Option<String>,
    /// The `select` values, flattened from groups in wire order; empty for a boolean option.
    pub values: Vec<String>,
}

/// `session/new` and the optional `modes` / `configOptions` of its response (P3-10). Both are
/// optional in ACP: absent means empty, never an error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSessionInfo {
    pub id: AcpSessionId,
    /// `modes.currentModeId`.
    pub current_mode: Option<String>,
    /// `modes.availableModes`.
    pub available_modes: Vec<ModeView>,
    /// `configOptions`.
    pub config_options: Vec<ConfigOptionView>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AcpEvent {
    /// Raw `params.update` object of a `session/update` notification, re-serialized from the
    /// SDK type. Untrusted agent data.
    SessionUpdate {
        session: AcpSessionId,
        update: serde_json::Value,
    },
    /// The session's one forwarded permission request. Answer it with
    /// `AcpConnection::respond_permission` only after `approval.resolved` is persisted.
    PermissionRequested {
        ticket: PermissionTicket,
        session: AcpSessionId,
        /// Raw `toolCall`, re-serialized from the SDK type; untrusted agent data.
        tool_call: serde_json::Value,
        options: Vec<PermissionOptionView>,
        /// `_meta` of the request itself (the tool call keeps its own); untrusted agent data.
        meta: Option<serde_json::Value>,
    },
    /// An `fs/read_text_file` or `fs/write_text_file` request (only when
    /// `ClientOptions::client_fs` advertised them). Answer it with `AcpConnection::respond_fs`.
    FsRequested {
        ticket: FsTicket,
        session: AcpSessionId,
        request: FsRequest,
    },
    /// Emitted exactly once per connection, as the last event.
    Closed { reason: CloseReason },
}

/// Facade-local fs request handle: monotonically increasing per connection, never reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FsTicket(pub u64);

/// One ACP client fs request. Every field is agent data (untrusted); `path` is as sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FsRequest {
    Read {
        path: String,
        line: Option<u32>,
        limit: Option<u32>,
    },
    /// `content` is at most [`MAX_FS_WRITE_BYTES`]; larger writes are answered `-32602` by
    /// the facade and never emitted.
    Write { path: String, content: String },
}

/// The answer to one [`FsRequest`].
#[derive(Debug)]
pub enum FsResponse {
    ReadOk {
        content: String,
    },
    WriteOk,
    /// A JSON-RPC error. `message` is a fixed AgentDock string: never the path or agent text.
    Refused {
        code: i32,
        message: &'static str,
    },
}

/// Largest `fs/write_text_file` content the facade forwards (4 MiB).
pub const MAX_FS_WRITE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseReason {
    /// The agent process exited (`code` is `None` when it was ended by a signal).
    ProcessExited { code: Option<i32> },
    /// The connection ended for another reason: a transport or protocol failure, or the agent
    /// closed stdout without exiting. Holds the SDK error code and message, never agent data.
    ProtocolError(String),
    /// The agent wrote a line above the framing cap (P3-1).
    LineTooLong,
    /// `AcpConnection::shutdown` (or dropping the connection) ended it.
    ShutDown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionDecision {
    /// Must be one of the request's `optionId`s.
    Selected {
        option_id: String,
    },
    Cancelled,
}

pub(crate) fn stop_reason_from_sdk(reason: SdkStopReason) -> Option<StopReason> {
    match reason {
        SdkStopReason::EndTurn => Some(StopReason::EndTurn),
        SdkStopReason::MaxTokens => Some(StopReason::MaxTokens),
        SdkStopReason::MaxTurnRequests => Some(StopReason::MaxTurnRequests),
        SdkStopReason::Refusal => Some(StopReason::Refusal),
        SdkStopReason::Cancelled => Some(StopReason::Cancelled),
        _ => None,
    }
}

/// Reads the stable v1 `modes` and `configOptions` fields of the SDK response (no `unstable_*`
/// feature is needed for them in the pinned SDK). The SDK already drops malformed entries
/// (`VecSkipError`) and a malformed `modes` object (`DefaultOnError`).
pub(crate) fn new_session_info(response: NewSessionResponse) -> NewSessionInfo {
    let (current_mode, available_modes) = match response.modes {
        Some(modes) => (
            Some(modes.current_mode_id.0.to_string()),
            modes
                .available_modes
                .iter()
                .map(|m| ModeView {
                    id: m.id.0.to_string(),
                    name: m.name.clone(),
                })
                .collect(),
        ),
        None => (None, Vec::new()),
    };
    NewSessionInfo {
        id: AcpSessionId(response.session_id.0.to_string()),
        current_mode,
        available_modes,
        config_options: response
            .config_options
            .unwrap_or_default()
            .iter()
            .map(config_option_view)
            .collect(),
    }
}

fn config_option_view(option: &SessionConfigOption) -> ConfigOptionView {
    // The wire string, whichever SDK variant it parsed into (`Other` keeps unknown names).
    let category = option
        .category
        .as_ref()
        .and_then(|c| serde_json::to_value(c).ok())
        .and_then(|v| v.as_str().map(str::to_owned));
    let (current_value, values) = match &option.kind {
        SessionConfigKind::Select(select) => {
            let values = match &select.options {
                SessionConfigSelectOptions::Ungrouped(options) => {
                    options.iter().map(|o| o.value.0.to_string()).collect()
                }
                SessionConfigSelectOptions::Grouped(groups) => groups
                    .iter()
                    .flat_map(|g| g.options.iter().map(|o| o.value.0.to_string()))
                    .collect(),
                // A shape this SDK version does not know: nothing can be offered.
                _ => Vec::new(),
            };
            (Some(select.current_value.0.to_string()), values)
        }
        // Boolean, or a kind this SDK version does not know.
        _ => (None, Vec::new()),
    };
    ConfigOptionView {
        id: option.id.0.to_string(),
        category,
        current_value,
        values,
    }
}

pub(crate) fn option_view(option: &PermissionOption) -> PermissionOptionView {
    let kind = match option.kind {
        PermissionOptionKind::AllowOnce => PermissionKind::AllowOnce,
        PermissionOptionKind::AllowAlways => PermissionKind::AllowAlways,
        PermissionOptionKind::RejectOnce => PermissionKind::RejectOnce,
        PermissionOptionKind::RejectAlways => PermissionKind::RejectAlways,
        _ => PermissionKind::Unknown,
    };
    PermissionOptionView {
        option_id: option.option_id.0.to_string(),
        name: option.name.clone(),
        kind,
    }
}
