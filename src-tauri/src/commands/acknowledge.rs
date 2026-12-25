//! `acknowledge_opened` (P8-2): the user saw the result of an ended task or child session, so its
//! `needs_review` item leaves the inbox. It is the only command that writes an acknowledgement,
//! always with `method: opened` and actor `user`; the frontend calls it only while that result is
//! rendered in the focused window (`docs/ux/states-and-indicators.md` §4).

use std::sync::Arc;

use agentdock_core::payload::common::AcknowledgementMethod;
use agentdock_core::payload::{SessionResultAcknowledgedPayload, TaskOutcomeAcknowledgedPayload};
use agentdock_core::redact::REDACTION_POLICY_VERSION;
use agentdock_core::{
    Actor, ActorKind, EventBody, EventEnvelope, ProjectId, Redaction, SessionId, SessionState,
    TaskId, TaskState, Timestamp,
};
use agentdock_store::{NewEvent, Store, Tx};
use serde::{Deserialize, Serialize};

use super::{when_ready, IpcError};
use crate::state::AppState;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "target", rename_all = "snake_case")]
pub enum AckTarget {
    Task { task_id: String },
    Session { session_id: String },
}

/// IPC-only; mirrored to TS by `tests/fixtures/ipc/attention_view.json` (`ack_results`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AckResult {
    Written,
    AlreadyAcknowledged,
    /// The task or session is not (or no longer) ended; nothing was written.
    NotTerminal,
}

#[tauri::command]
pub async fn acknowledge_opened(
    state: tauri::State<'_, AppState>,
    target: AckTarget,
) -> Result<AckResult, IpcError> {
    acknowledge_opened_in(&state, target).await
}

/// Body of `acknowledge_opened`.
pub(crate) async fn acknowledge_opened_in(
    state: &AppState,
    target: AckTarget,
) -> Result<AckResult, IpcError> {
    let ready = state.ready()?;
    let store = Arc::clone(&ready.store);
    when_ready(state, move || acknowledge(&store, &target)).await
}

/// Reads the state and the seqs and appends the event in one transaction: a task that runs again is
/// never acknowledged. `target` does not say which result was on screen, so when the task ran and
/// ended again before this call, that newer result is the one marked as opened.
pub fn acknowledge(store: &Store, target: &AckTarget) -> Result<AckResult, IpcError> {
    match target {
        AckTarget::Task { task_id } => {
            let id = TaskId::parse(task_id).map_err(|_| not_found())?;
            store.transact(|tx| ack_task(store, tx, &id))
        }
        AckTarget::Session { session_id } => {
            let id = SessionId::parse(session_id).map_err(|_| not_found())?;
            store.transact(|tx| ack_session(store, tx, &id))
        }
    }
    .map_err(store_error)?
    .ok_or_else(not_found)
}

/// `Ok(None)`: no such task.
fn ack_task(
    store: &Store,
    tx: &mut Tx<'_>,
    id: &TaskId,
) -> agentdock_store::Result<Option<AckResult>> {
    let facts = tx.attention_input()?;
    let (Some(fact), Some(row)) = (facts.tasks.iter().find(|t| &t.id == id), tx.task(id)?) else {
        return Ok(None);
    };
    if !matches!(
        fact.state,
        TaskState::Completed | TaskState::Cancelled | TaskState::Failed | TaskState::Interrupted
    ) {
        return Ok(Some(AckResult::NotTerminal));
    }
    if fact.ack_seq >= fact.entered_seq {
        return Ok(Some(AckResult::AlreadyAcknowledged));
    }
    let body = EventBody::TaskOutcomeAcknowledged(TaskOutcomeAcknowledgedPayload {
        acknowledged_state: fact.state,
        method: AcknowledgementMethod::Opened,
    });
    tx.append(user_event(store, row.project_id, id.clone(), None, &body))?;
    Ok(Some(AckResult::Written))
}

/// `Ok(None)`: no such session.
fn ack_session(
    store: &Store,
    tx: &mut Tx<'_>,
    id: &SessionId,
) -> agentdock_store::Result<Option<AckResult>> {
    let facts = tx.attention_input()?;
    let (Some(fact), Some(info)) = (
        facts.sessions.iter().find(|s| &s.id == id),
        tx.session_info(id)?,
    ) else {
        return Ok(None);
    };
    if !matches!(fact.state, SessionState::Closed | SessionState::Failed) || fact.outcome.is_none()
    {
        return Ok(Some(AckResult::NotTerminal));
    }
    if fact.ack_seq > fact.closed_seq {
        return Ok(Some(AckResult::AlreadyAcknowledged));
    }
    let body = EventBody::SessionResultAcknowledged(SessionResultAcknowledgedPayload {
        method: AcknowledgementMethod::Opened,
    });
    let session = Some(id.clone());
    tx.append(user_event(
        store,
        info.project_id,
        info.task_id,
        session,
        &body,
    ))?;
    Ok(Some(AckResult::Written))
}

fn user_event(
    store: &Store,
    project: ProjectId,
    task: TaskId,
    session: Option<SessionId>,
    body: &EventBody,
) -> NewEvent {
    let now = Timestamp::now();
    NewEvent {
        envelope: EventEnvelope::new_live(
            store.authority().clone(),
            Some(project),
            Some(task),
            session,
            Actor {
                kind: ActorKind::User,
                id: None,
            },
            body,
            Redaction {
                policy_version: REDACTION_POLICY_VERSION,
                applied_rules: vec![],
            },
            now,
            now,
        ),
    }
}

fn not_found() -> IpcError {
    IpcError {
        code: "not_found".to_string(),
        message: "no such task or session".to_string(),
    }
}

/// The store error itself is not shown (it may name the database path).
fn store_error(e: agentdock_store::Error) -> IpcError {
    let code = match e {
        agentdock_store::Error::Rejected(_) => "rejected",
        _ => "internal",
    };
    IpcError {
        code: code.to_string(),
        message: "the result could not be marked as opened".to_string(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn refused_until_ready() {
        let target = AckTarget::Task {
            task_id: TaskId::generate().as_str().to_owned(),
        };
        let err =
            tauri::async_runtime::block_on(acknowledge_opened_in(&AppState::default(), target))
                .unwrap_err();
        assert_eq!(err.code, "starting");
    }
}
