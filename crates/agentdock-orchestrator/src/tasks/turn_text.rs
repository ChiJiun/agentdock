//! The text an agent said in one turn (P8-3b step 2; P8-5b reads the same way): the stored
//! `session.message_delta` events of the `agent_message` channel with that turn's id, joined in
//! `seq` order. Thoughts (`agent_thought`), the user's echo (`user_message`), tool output and
//! other turns of the session are never part of it: a reviewer cannot make its reasoning, or a
//! quoted earlier turn, count as its verdict.

use agentdock_acp::StopReason;
use agentdock_core::payload::session::{MessageChannel, ReviewVerdictError};
use agentdock_core::{AuthorityId, EventBody, EventEnvelope, SessionId, TurnId};
use agentdock_store::Tx;

use super::verdict::{parse_verdict, Verdict};
use super::TaskError;

/// The agent's text of one turn.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TurnAgentText {
    /// The inline texts of the turn's `agent_message` deltas, concatenated in `seq` order.
    pub text: String,
    /// A delta of the turn holds a reference (`text_ref`) instead of text, so `text` lacks a
    /// part of what the agent said.
    pub compacted: bool,
}

impl TurnAgentText {
    /// [`parse_verdict`] of this text. A turn that did not end normally is `TurnNotEnded` first
    /// (as in [`parse_verdict`]); text that is not complete cannot hold a trustworthy block, so
    /// it is `BadJson`.
    pub fn parse(&self, nonce: &str, stop: StopReason) -> Result<Verdict, ReviewVerdictError> {
        if stop != StopReason::EndTurn {
            return Err(ReviewVerdictError::TurnNotEnded);
        }
        if self.compacted {
            return Err(ReviewVerdictError::BadJson);
        }
        parse_verdict(&self.text, nonce, stop)
    }
}

/// Reads the agent text of `turn` of `session` in the caller's transaction.
pub fn turn_agent_text(
    tx: &Tx<'_>,
    authority: &AuthorityId,
    session: &SessionId,
    turn: &TurnId,
) -> Result<TurnAgentText, TaskError> {
    let sqlite = |e| TaskError::Store(agentdock_store::Error::Sqlite(e));
    let mut stmt = tx
        .sql()
        .prepare(
            "SELECT envelope_json FROM events WHERE authority_id = ?1 AND session_id = ?2 \
             AND type = 'session.message_delta' ORDER BY seq",
        )
        .map_err(sqlite)?;
    let rows = stmt
        .query_map([authority.as_str(), session.as_str()], |r| {
            r.get::<_, String>(0)
        })
        .map_err(sqlite)?;
    let mut out = TurnAgentText::default();
    for json in rows {
        let json = json.map_err(sqlite)?;
        let envelope: EventEnvelope = serde_json::from_str(&json).map_err(|e| {
            TaskError::Store(agentdock_store::Error::Rejected(format!(
                "stored event does not decode: {e}"
            )))
        })?;
        let Ok(EventBody::SessionMessageDelta(delta)) = envelope.body() else {
            continue;
        };
        if delta.channel != MessageChannel::AgentMessage || delta.turn_id.as_ref() != Some(turn) {
            continue;
        }
        match delta.content.text {
            Some(text) => out.text.push_str(&text),
            None => out.compacted = true,
        }
    }
    Ok(out)
}
