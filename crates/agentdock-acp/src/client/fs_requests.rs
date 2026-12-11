//! ACP client fs ticket queue (P4-6a). Unlike permissions there is no per-session FIFO: every
//! request is forwarded at once; the registry only keeps each responder until it is answered.
//!
//! The registry never awaits and never emits; responders are called after the lock is released.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::events::{FsResponse, FsTicket};
use super::AcpError;

/// JSON-RPC code and message every queued request gets when the connection ends.
pub(crate) const CLOSING: FsResponse = FsResponse::Refused {
    code: -32603,
    message: "connection closing",
};

/// Answers one agent fs request. The SDK `Responder` in production, a fake in unit tests.
/// Implementations must not block: they only queue the JSON-RPC response. A response of the
/// other kind is answered `-32603` and returned as `Err(FsResponseMismatch)`.
pub(crate) trait FsResponder: Send {
    fn respond(self: Box<Self>, response: FsResponse) -> Result<(), AcpError>;
}

#[derive(Default)]
struct Inner {
    /// Last ticket handed out; tickets start at 1.
    last_ticket: u64,
    pending: HashMap<FsTicket, Box<dyn FsResponder>>,
    /// Set when the connection ended or is shutting down; nothing is queued afterwards.
    closed: bool,
}

#[derive(Default)]
pub(crate) struct FsRegistry {
    inner: Mutex<Inner>,
}

impl FsRegistry {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        // The lock only guards plain data; a panic elsewhere must not stop answering the agent.
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues a request and returns its ticket. After `close` the request is answered
    /// [`CLOSING`] at once and `None` is returned.
    pub(crate) fn enqueue(&self, responder: Box<dyn FsResponder>) -> Option<FsTicket> {
        let mut inner = self.lock();
        if inner.closed {
            drop(inner);
            let _ = responder.respond(CLOSING);
            return None;
        }
        inner.last_ticket += 1;
        let ticket = FsTicket(inner.last_ticket);
        inner.pending.insert(ticket, responder);
        Some(ticket)
    }

    /// Answers `ticket`. `UnknownTicket` when it was never queued, is already answered, or the
    /// registry is closed (its requests were answered by `close`). `FsResponseMismatch` when
    /// `response` is of the other kind (the ticket is used up all the same).
    pub(crate) fn respond(&self, ticket: FsTicket, response: FsResponse) -> Result<(), AcpError> {
        let responder = self
            .lock()
            .pending
            .remove(&ticket)
            .ok_or(AcpError::UnknownTicket)?;
        responder.respond(response)
    }

    /// Marks the registry closed and answers every queued request [`CLOSING`]. Idempotent.
    pub(crate) fn close(&self) {
        let pending = {
            let mut inner = self.lock();
            inner.closed = true;
            std::mem::take(&mut inner.pending)
        };
        for responder in pending.into_values() {
            let _ = responder.respond(CLOSING);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;

    use super::*;

    type Log = Arc<Mutex<Vec<(u32, String)>>>;

    struct Fake {
        id: u32,
        log: Log,
    }

    impl FsResponder for Fake {
        fn respond(self: Box<Self>, response: FsResponse) -> Result<(), AcpError> {
            self.log
                .lock()
                .unwrap()
                .push((self.id, format!("{response:?}")));
            Ok(())
        }
    }

    fn fake(id: u32, log: &Log) -> Box<dyn FsResponder> {
        Box::new(Fake {
            id,
            log: log.clone(),
        })
    }

    #[test]
    fn answered_once_then_unknown_and_close_answers_the_rest() {
        let reg = FsRegistry::default();
        let log = Log::default();
        let first = reg.enqueue(fake(1, &log)).unwrap();
        let second = reg.enqueue(fake(2, &log)).unwrap();
        assert!(second > first);
        reg.respond(first, FsResponse::WriteOk).unwrap();
        assert!(matches!(
            reg.respond(first, FsResponse::WriteOk),
            Err(AcpError::UnknownTicket)
        ));
        reg.close();
        reg.close();
        assert!(matches!(
            reg.respond(second, FsResponse::WriteOk),
            Err(AcpError::UnknownTicket)
        ));
        assert!(reg.enqueue(fake(3, &log)).is_none());
        let closing = format!("{CLOSING:?}");
        assert_eq!(
            *log.lock().unwrap(),
            vec![
                (1, "WriteOk".to_owned()),
                (2, closing.clone()),
                (3, closing)
            ]
        );
    }
}
