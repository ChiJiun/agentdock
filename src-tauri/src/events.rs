//! `store-changed` (P8-6a, moved from P8-2 §4): tells the window that the event store grew, so
//! views refetch instead of polling. Coalesced to at most one emit per [`EMIT_WINDOW`]; a
//! subscriber that fell behind (`Lagged`) emits once and subscribes again.

use std::sync::Arc;
use std::time::Duration;

use agentdock_store::{Store, StreamItem, Subscription};
use serde::Serialize;
use tauri::Emitter;
use tokio::time::{sleep_until, Instant};

pub const STORE_CHANGED_EVENT: &str = "store-changed";
pub const EMIT_WINDOW: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct StoreChanged {
    pub head_seq: u64,
}

/// Spawned once, after bootstrap reached Ready.
pub fn spawn_store_change_emitter(app: tauri::AppHandle, store: Arc<Store>) {
    let sub = store.subscribe();
    tauri::async_runtime::spawn(emit_changes(store, sub, move |head_seq| {
        let _ = app.emit(STORE_CHANGED_EVENT, StoreChanged { head_seq });
    }));
}

/// Calls `emit` with the newest `seq` at most once per [`EMIT_WINDOW`] (the first change of a
/// quiet period at once, later ones at the end of the window). Ends when the store is dropped.
pub async fn emit_changes(store: Arc<Store>, mut sub: Subscription, mut emit: impl FnMut(u64)) {
    let mut pending: Option<u64> = None;
    let mut next_allowed = Instant::now();
    let mut sent = 0;
    let mut send = |head: u64| {
        if newer(&mut sent, head) {
            emit(head);
        }
    };
    loop {
        let item = tokio::select! {
            item = sub.next() => item,
            () = sleep_until(next_allowed), if pending.is_some() => {
                if let Some(head) = pending.take() {
                    send(head);
                }
                next_allowed = Instant::now() + EMIT_WINDOW;
                continue;
            }
        };
        let head = match item {
            Some(StreamItem::Events(batch)) => batch.last().map_or(0, |e| e.seq),
            // The live stream ended: subscribe again first, then read the head, so no commit
            // falls between the two.
            Some(StreamItem::Lagged { resume_after_seq }) => {
                let again = Arc::clone(&store);
                let fresh = tauri::async_runtime::spawn_blocking(move || {
                    let sub = again.subscribe();
                    let head = again.head_seq(again.authority());
                    (sub, head)
                })
                .await;
                let (fresh, head) = match fresh {
                    Ok(fresh) => fresh,
                    Err(err) => {
                        if let Some(head) = pending {
                            send(head);
                        }
                        let kind = match err {
                            tauri::Error::JoinError(e) if e.is_panic() => "panicked",
                            tauri::Error::JoinError(_) => "was cancelled",
                            _ => "failed",
                        };
                        eprintln!("agentdock: store-changed re-subscribe {kind}; emitter stopped");
                        return;
                    }
                };
                sub = fresh;
                head.unwrap_or(resume_after_seq)
            }
            None => {
                if let Some(head) = pending {
                    send(head);
                }
                return;
            }
        };
        if pending.is_none() && Instant::now() >= next_allowed {
            send(head);
            next_allowed = Instant::now() + EMIT_WINDOW;
        } else {
            pending = Some(head.max(pending.unwrap_or(0)));
        }
    }
}

/// A commit between the re-subscribe and the head read after `Lagged` arrives later with a
/// `seq` at or below the head already sent: drop it so `head_seq` never goes back.
fn newer(sent: &mut u64, head: u64) -> bool {
    if head > *sent {
        *sent = head;
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::newer;

    #[test]
    fn sent_heads_only_grow() {
        let mut sent = 0;
        let kept: Vec<bool> = [0, 5, 3, 5, 6]
            .iter()
            .map(|&h| newer(&mut sent, h))
            .collect();
        assert_eq!(kept, [false, true, false, false, true]);
        assert_eq!(sent, 6);
    }
}
