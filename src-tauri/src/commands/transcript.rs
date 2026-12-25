//! `task_sessions` and `transcript_page` (P8-6a): read-only views of a task's sessions and of one
//! session's events. Text is returned as stored; it was redacted before it was written (P2-7).
//! Raw tool I/O stays an artifact: only its `sha256` and size reach the frontend.

use std::collections::{HashMap, HashSet};

use agentdock_core::payload::session::{MessageChannel, PromptOrigin, ToolKind, ToolStatus};
use agentdock_core::{
    AdapterId, ApprovalId, EventBody, EventEnvelope, SessionId, SessionOutcome, SessionRole,
    SessionState, Sha256Hex, TaskId, TurnId, SCHEMA_VERSION,
};
use agentdock_store::{Store, TaskSessionRow};
use serde::Serialize;

use super::{when_ready, IpcError};
use crate::state::AppState;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskSessionView {
    pub session_id: SessionId,
    pub role: SessionRole,
    pub state: SessionState,
    pub adapter_id: AdapterId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes_session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<SessionOutcome>,
    pub live: bool,
    /// A prompt was handed over whose turn has not started; `task_stop_turn` withdraws it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prompt_waiting: bool,
}

/// Every error code of this module's commands. IPC-only: the authority is this
/// enum (and `AppState::ready` / `join_error` for the first three); the TS mirror is
/// `TRANSCRIPT_ERROR_CODES`, checked by `transcript_page.json` `error_codes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscriptError {
    Starting,
    StartupFailed,
    Internal,
    NotFound,
    BadCursor,
    UnknownTask,
    StoreError,
}

impl TranscriptError {
    pub const ALL: [TranscriptError; 7] = [
        Self::Starting,
        Self::StartupFailed,
        Self::Internal,
        Self::NotFound,
        Self::BadCursor,
        Self::UnknownTask,
        Self::StoreError,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::StartupFailed => "startup_failed",
            Self::Internal => "internal",
            Self::NotFound => "not_found",
            Self::BadCursor => "bad_cursor",
            Self::UnknownTask => "unknown_task",
            Self::StoreError => "store_error",
        }
    }

    fn ipc(self, message: &str) -> IpcError {
        IpcError {
            code: self.code().to_string(),
            message: message.to_string(),
        }
    }
}

/// The store error text may quote stored values: only the kind is returned.
fn store_error<E>(_: E) -> IpcError {
    TranscriptError::StoreError.ipc("the event store could not be read")
}

#[tauri::command]
pub async fn task_sessions(
    state: tauri::State<'_, AppState>,
    task_id: String,
) -> Result<Vec<TaskSessionView>, IpcError> {
    let ready = state.ready()?;
    when_ready(&state, move || {
        task_sessions_waiting(&ready.store, &task_id, |id| ready.tasks.prompt_waiting(id))
    })
    .await
}

/// [`task_sessions_of`] with `prompt_waiting` of the live session, which is not in the store and is
/// read before the states: the other way round, a prompt whose turn starts in between is neither
/// waiting nor `active`.
pub fn task_sessions_waiting(
    store: &Store,
    task_id: &str,
    waiting: impl Fn(&SessionId) -> bool,
) -> Result<Vec<TaskSessionView>, IpcError> {
    let waits = task_sessions_of(store, task_id)?
        .into_iter()
        .find(|view| view.live)
        .map(|view| view.session_id)
        .filter(waiting);
    let mut views = task_sessions_of(store, task_id)?;
    for view in views.iter_mut().filter(|view| view.live) {
        view.prompt_waiting = waits.as_ref() == Some(&view.session_id);
    }
    Ok(views)
}

pub fn task_sessions_of(store: &Store, task_id: &str) -> Result<Vec<TaskSessionView>, IpcError> {
    let unknown = || TranscriptError::UnknownTask.ipc("no such task");
    let task = TaskId::parse(task_id).map_err(|_| unknown())?;
    store
        .task(&task)
        .map_err(store_error)?
        .ok_or_else(unknown)?;
    Ok(session_views(
        store.task_sessions(&task).map_err(store_error)?,
    ))
}

/// `live`: the newest `primary` / `repair` session that is not closed or failed and that no
/// other session supersedes (at most one per task).
pub fn session_views(rows: Vec<TaskSessionRow>) -> Vec<TaskSessionView> {
    let replaced: HashSet<SessionId> = rows
        .iter()
        .filter_map(|r| r.supersedes_session_id.clone())
        .collect();
    let live = rows
        .iter()
        .rposition(|r| {
            matches!(r.role, SessionRole::Primary | SessionRole::Repair)
                && !r.state.is_terminal()
                && !replaced.contains(&r.session_id)
        })
        .map(|i| rows[i].session_id.clone());
    rows.into_iter()
        .map(|r| TaskSessionView {
            live: live.as_ref() == Some(&r.session_id),
            prompt_waiting: false,
            session_id: r.session_id,
            role: r.role,
            state: r.state,
            adapter_id: r.adapter_id,
            supersedes_session_id: r.supersedes_session_id,
            outcome: r.outcome,
        })
        .collect()
}

pub const MAX_PAGE_EVENTS: u32 = 500;
/// Events read past the page to settle the delivery of its last prompt.
const LOOKAHEAD_EVENTS: usize = 500;
pub const MAX_ITEM_TEXT: usize = 64 * 1024;
pub const SHORTENED: &str = "…(shortened)";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    Sent,
    AgentResponded,
    NoResponse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeCode {
    OutputLimited,
    SessionClosed,
    SessionFailed,
    SessionDisconnected,
}

/// IPC-only; not core's `ArtifactRef` (no path is sent to the frontend).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArtifactLink {
    pub sha256: Sha256Hex,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TranscriptItem {
    UserPrompt {
        seq: u64,
        turn_id: TurnId,
        origin: PromptOrigin,
        text: String,
        delivery: Delivery,
    },
    AgentText {
        first_seq: u64,
        last_seq: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn_id: Option<TurnId>,
        channel: MessageChannel,
        text: String,
    },
    ToolCall {
        seq: u64,
        tool_call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        /// Not `kind`: that key is the item tag.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_kind: Option<ToolKind>,
        status: ToolStatus,
        locations: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approval_id: Option<ApprovalId>,
        artifacts: Vec<ArtifactLink>,
    },
    Plan {
        seq: u64,
        entries: Vec<String>,
    },
    Notice {
        seq: u64,
        code: NoticeCode,
        text: String,
    },
    Approval {
        seq: u64,
        approval_id: ApprovalId,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TranscriptPage {
    pub items: Vec<TranscriptItem>,
    pub first_seq: u64,
    pub last_seq: u64,
    pub has_earlier: bool,
    pub turn_running: bool,
}

#[tauri::command]
pub async fn transcript_page(
    state: tauri::State<'_, AppState>,
    session_id: String,
    after_seq: Option<u64>,
    before_seq: Option<u64>,
    limit: u32,
) -> Result<TranscriptPage, IpcError> {
    let ready = state.ready()?;
    when_ready(&state, move || {
        transcript_page_of(&ready.store, &session_id, after_seq, before_seq, limit)
    })
    .await
}

/// Neither cursor: the latest page; `after_seq`: newer events; `before_seq`: older events.
pub fn transcript_page_of(
    store: &Store,
    session_id: &str,
    after_seq: Option<u64>,
    before_seq: Option<u64>,
    limit: u32,
) -> Result<TranscriptPage, IpcError> {
    if after_seq.is_some() && before_seq.is_some() {
        return Err(TranscriptError::BadCursor.ipc("give after_seq or before_seq, not both"));
    }
    let not_found = || TranscriptError::NotFound.ipc("no such session");
    let id = SessionId::parse(session_id).map_err(|_| not_found())?;
    let info = store
        .session_info(&id)
        .map_err(store_error)?
        .ok_or_else(not_found)?;
    let limit = limit.clamp(1, MAX_PAGE_EVENTS) as usize;
    let auth = store.authority();
    let events = match (after_seq, before_seq) {
        (Some(after), _) => store.session_events_after(auth, &id, after, limit),
        (_, Some(before)) => store.session_events_before(auth, &id, before, limit),
        (None, None) => store.session_events_before(auth, &id, u64::MAX, limit),
    }
    .map_err(store_error)?;
    let anchor = after_seq.map(|a| a.saturating_add(1)).or(before_seq);
    let first_seq = events.first().map(|e| e.seq).or(anchor).unwrap_or(0);
    let last_seq = events
        .last()
        .map(|e| e.seq)
        .or(after_seq)
        .unwrap_or(first_seq);
    let has_earlier = first_seq > 1
        && !store
            .session_events_before(auth, &id, first_seq, 1)
            .map_err(store_error)?
            .is_empty();
    let items = build_items(&events, || {
        // A failed look-ahead leaves the prompt `sent`: never claims a response.
        store
            .session_events_after(auth, &id, last_seq, LOOKAHEAD_EVENTS)
            .unwrap_or_default()
    });
    Ok(TranscriptPage {
        items,
        first_seq,
        last_seq,
        has_earlier,
        turn_running: matches!(
            info.state,
            SessionState::Active | SessionState::AwaitingPermission
        ),
    })
}

/// `None` for an event that is skipped (a newer schema, an unknown type or an undecodable
/// payload): it stays in place so that it still separates two deltas.
fn decoded(events: &[EventEnvelope]) -> Vec<(u64, Option<EventBody>)> {
    events
        .iter()
        .map(|e| {
            let body = if e.schema_version == SCHEMA_VERSION {
                e.body().ok()
            } else {
                None
            };
            (e.seq, body)
        })
        .collect()
}

/// One pass over the page's events. A delta merges into the item before it only when the
/// event right before it was a delta of the same turn and channel. `more` is called at most
/// once, only when a prompt's delivery is still open at the end of the page.
pub fn build_items(
    page: &[EventEnvelope],
    more: impl FnOnce() -> Vec<EventEnvelope>,
) -> Vec<TranscriptItem> {
    let bodies = decoded(page);
    let mut items: Vec<TranscriptItem> = Vec::new();
    let mut tools: HashMap<String, usize> = HashMap::new();
    let mut prev_was_delta = false;
    for (seq, body) in bodies.iter().cloned() {
        let was_delta = std::mem::replace(&mut prev_was_delta, false);
        match body {
            Some(EventBody::SessionPromptSubmitted(p)) => items.push(TranscriptItem::UserPrompt {
                seq,
                turn_id: p.turn_id.clone(),
                origin: p.origin,
                text: bounded("", p.content.text.as_deref().unwrap_or("")),
                delivery: Delivery::Sent,
            }),
            Some(EventBody::SessionMessageDelta(p)) => {
                prev_was_delta = true;
                let add = p.content.text.as_deref().unwrap_or("");
                if was_delta {
                    if let Some(TranscriptItem::AgentText {
                        last_seq,
                        turn_id,
                        channel,
                        text,
                        ..
                    }) = items.last_mut()
                    {
                        if *turn_id == p.turn_id && *channel == p.channel {
                            *last_seq = seq;
                            *text = bounded(text, add);
                            continue;
                        }
                    }
                }
                items.push(TranscriptItem::AgentText {
                    first_seq: seq,
                    last_seq: seq,
                    turn_id: p.turn_id.clone(),
                    channel: p.channel,
                    text: bounded("", add),
                });
            }
            Some(EventBody::SessionToolCall(p)) => {
                let link = p.raw_io.as_ref().map(|r| ArtifactLink {
                    sha256: r.sha256.clone(),
                    bytes: r.bytes,
                });
                if let Some(TranscriptItem::ToolCall {
                    title,
                    tool_kind,
                    status,
                    locations,
                    approval_id,
                    artifacts,
                    ..
                }) = tools.get(&p.tool_call_id).and_then(|&i| items.get_mut(i))
                {
                    *status = p.status;
                    *title = p.title.clone().or(title.take());
                    *tool_kind = p.kind.or(*tool_kind);
                    *approval_id = p.approval_id.clone().or(approval_id.take());
                    if let Some(l) = &p.locations {
                        *locations = l.clone();
                    }
                    if let Some(l) = link.filter(|l| !artifacts.contains(l)) {
                        artifacts.push(l);
                    }
                    continue;
                }
                tools.insert(p.tool_call_id.clone(), items.len());
                items.push(TranscriptItem::ToolCall {
                    seq,
                    tool_call_id: p.tool_call_id.clone(),
                    title: p.title.clone(),
                    tool_kind: p.kind,
                    status: p.status,
                    locations: p.locations.clone().unwrap_or_default(),
                    approval_id: p.approval_id.clone(),
                    artifacts: link.into_iter().collect(),
                });
            }
            Some(EventBody::SessionPlanUpdated(p)) => items.push(TranscriptItem::Plan {
                seq,
                entries: p.entries.iter().map(|e| bounded("", &e.content)).collect(),
            }),
            Some(EventBody::SessionOutputLimited(p)) => items.push(TranscriptItem::Notice {
                seq,
                code: NoticeCode::OutputLimited,
                text: format!("{}: {}", wire_name(&p.limit), wire_name(&p.action)),
            }),
            Some(EventBody::SessionStateChanged(p)) => {
                let code = match p.to {
                    SessionState::Closed => NoticeCode::SessionClosed,
                    SessionState::Failed => NoticeCode::SessionFailed,
                    SessionState::Disconnected => NoticeCode::SessionDisconnected,
                    _ => continue,
                };
                let reason = match (&p.error, &p.outcome) {
                    (Some(e), _) => e.message.clone().unwrap_or_else(|| e.code.clone()),
                    (None, Some(o)) => wire_name(o),
                    (None, None) => String::new(),
                };
                items.push(TranscriptItem::Notice {
                    seq,
                    code,
                    text: bounded("", &reason),
                });
            }
            Some(EventBody::ApprovalRequested(p)) => items.push(TranscriptItem::Approval {
                seq,
                approval_id: p.approval_id.clone(),
            }),
            _ => {}
        }
    }
    set_deliveries(&mut items, &bodies, more);
    items
}

/// T3 evidence rule: `agent_responded` only on agent output of the prompt's turn after it,
/// `no_response` when the turn (or the session) ended first, otherwise `sent`.
fn set_deliveries(
    items: &mut [TranscriptItem],
    bodies: &[(u64, Option<EventBody>)],
    more: impl FnOnce() -> Vec<EventEnvelope>,
) {
    let mut more = Some(more);
    let mut extra: Vec<(u64, Option<EventBody>)> = Vec::new();
    for item in items.iter_mut() {
        let TranscriptItem::UserPrompt {
            seq,
            turn_id,
            delivery,
            ..
        } = item
        else {
            continue;
        };
        let after = bodies.iter().filter(|(s, _)| *s > *seq);
        let mut verdict = verdict_of(after, turn_id);
        if verdict.is_none() {
            if let Some(fetch) = more.take() {
                extra = decoded(&fetch());
            }
            verdict = verdict_of(extra.iter(), turn_id);
        }
        *delivery = verdict.unwrap_or(Delivery::Sent);
    }
}

/// `None` while the turn is still open at the end of `events`; skipped events (`None`
/// bodies) are not evidence.
fn verdict_of<'a>(
    events: impl Iterator<Item = &'a (u64, Option<EventBody>)>,
    turn: &TurnId,
) -> Option<Delivery> {
    let same = |t: &Option<TurnId>| t.as_ref().is_none_or(|t| t == turn);
    for (_, body) in events {
        match body {
            Some(EventBody::SessionMessageDelta(p))
                if p.channel == MessageChannel::AgentMessage && same(&p.turn_id) =>
            {
                return Some(Delivery::AgentResponded)
            }
            Some(EventBody::SessionToolCall(p)) if same(&p.turn_id) => {
                return Some(Delivery::AgentResponded)
            }
            Some(EventBody::SessionPlanUpdated(_)) => return Some(Delivery::AgentResponded),
            Some(EventBody::SessionStateChanged(p))
                if (p.stop_reason.is_some() && same(&p.turn_id))
                    || p.to.is_terminal()
                    || p.to == SessionState::Disconnected =>
            {
                return Some(Delivery::NoResponse)
            }
            Some(EventBody::SessionPromptSubmitted(p)) if p.turn_id != *turn => {
                return Some(Delivery::Sent)
            }
            _ => {}
        }
    }
    None
}

/// `head + add`, cut at [`MAX_ITEM_TEXT`] bytes (on a char boundary) with [`SHORTENED`].
fn bounded(head: &str, add: &str) -> String {
    // Invariant: an uncut text is <= MAX_ITEM_TEXT and a cut one is >= MAX_ITEM_TEXT - 3 plus the marker, so > MAX_ITEM_TEXT.
    if head.len() > MAX_ITEM_TEXT {
        return head.to_owned();
    }
    let mut text = format!("{head}{add}");
    if text.len() > MAX_ITEM_TEXT {
        let mut cut = MAX_ITEM_TEXT;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
        text.push_str(SHORTENED);
    }
    text
}

fn wire_name<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(s)) => s,
        _ => String::new(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::state::StartupStatus;

    #[test]
    fn gate_and_join_codes_are_the_listed_ones() {
        let state = AppState::default();
        let code = |s: &AppState| s.ready().err().map(|e| e.code);
        assert_eq!(
            code(&state).as_deref(),
            Some(TranscriptError::Starting.code())
        );
        state.set(Err(StartupStatus::Failed {
            code: "database_corrupt".to_string(),
            message: "m".to_string(),
            backup: None,
            data_dir: None,
        }));
        assert_eq!(
            code(&state).as_deref(),
            Some(TranscriptError::StartupFailed.code())
        );
        assert_eq!(
            super::super::join_error(tauri::Error::FailedToReceiveMessage).code,
            TranscriptError::Internal.code()
        );
    }
}
