//! Contract fixture replay (P2-5; tests and the `fixture-replay` feature only).

use agentdock_core::EventEnvelope;

use crate::append::Stamp;
use crate::{Result, Store};

impl Store {
    /// Appends a fixture event keeping its `seq` / `recorded_at`; still requires
    /// `seq == head + 1` and runs every check of [`crate::Tx::append`] and the projector.
    pub fn replay_fixture_event(&self, env: EventEnvelope) -> Result<()> {
        self.transact(|tx| tx.append_stamped(env, Stamp::Keep).map(|_| ()))
    }
}
