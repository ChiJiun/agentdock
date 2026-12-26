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

    /// [`Store::replay_fixture_event`] for each of `events`, in one transaction: a refused event
    /// rolls the whole stream back and is the last one taken from the iterator. For tests whose
    /// subject is not the commit of each event (every commit waits for the disk).
    pub fn replay_fixture_events(
        &self,
        events: impl IntoIterator<Item = EventEnvelope>,
    ) -> Result<()> {
        self.transact(|tx| {
            for env in events {
                tx.append_stamped(env, Stamp::Keep)?;
            }
            Ok(())
        })
    }
}
