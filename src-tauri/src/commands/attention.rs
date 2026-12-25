//! `attention_list` (P8-1b): the inbox ("needs reply / needs review / background") derived from
//! the projections on every call (`docs/contracts/attention.md`). Nothing is stored: the items are
//! `derive_attention` of `Store::attention_input`, so after a restart the list is the same.

use std::sync::Arc;

use agentdock_core::attention::{counts, derive_attention, AttentionItem, InboxCounts};
use agentdock_store::Store;
use serde::Serialize;

use super::{when_ready, IpcError};
use crate::state::AppState;

/// What `attention_list` returns. `items` are in inbox order (`needs_reply`, `needs_review`,
/// `background`; newest first inside a section) and archived entities are already filtered (UX
/// rule 2; `needs_reply` is never hidden). `counts.badge()` is the badge number; the UI shows
/// `99+`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AttentionView {
    pub items: Vec<AttentionItem>,
    pub counts: InboxCounts,
    /// The store's head `seq` read before the items: the items reflect at least this event. An
    /// event with a greater `seq` means the list may be out of date (P8-2 refreshes then).
    pub head_seq: u64,
}

#[tauri::command]
pub async fn attention_list(state: tauri::State<'_, AppState>) -> Result<AttentionView, IpcError> {
    attention_list_in(&state).await
}

/// Body of `attention_list`: refused with `starting` / `startup_failed` until Ready (so it never
/// reads projections from before recovery), then reads the store off the async runtime.
pub(crate) async fn attention_list_in(state: &AppState) -> Result<AttentionView, IpcError> {
    let ready = state.ready()?;
    let store = Arc::clone(&ready.store);
    when_ready(state, move || attention_view(&store)).await
}

pub fn attention_view(store: &Store) -> Result<AttentionView, IpcError> {
    // Head first: a write between the two reads only makes head_seq older than the items, which
    // makes the caller refresh once more; never the other way round.
    let head_seq = store.head_seq(store.authority()).map_err(read_error)?;
    let input = store.attention_input().map_err(read_error)?;
    let items = derive_attention(&input, true);
    Ok(AttentionView {
        counts: counts(&items),
        items,
        head_seq,
    })
}

/// The store error itself is not shown (it may name the database path).
fn read_error(_: agentdock_store::Error) -> IpcError {
    IpcError {
        code: "internal".to_string(),
        message: "the attention list could not be read".to_string(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agentdock_core::attention::{AttentionKind, AttentionReason};
    use agentdock_core::payload::task::AutoResumePolicy;
    use agentdock_core::payload::TaskCreatedPayload;
    use agentdock_core::{
        Actor, ActorKind, EventBody, EventEnvelope, ProjectId, Redaction, TaskId, TaskState,
        Timestamp,
    };
    use agentdock_store::NewEvent;
    use std::path::PathBuf;
    use tauri::async_runtime::block_on;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent dock 測試-attention-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ready_state(dir: &std::path::Path) -> AppState {
        let state = AppState::default();
        let boot = crate::bootstrap::bootstrap(crate::bootstrap::BootstrapInput {
            data_dir: dir.join("app data"),
            host_env: &[],
            home_dirs: vec![],
            now: Timestamp::now(),
        })
        .unwrap();
        state.set(Ok(Arc::new(boot)));
        state
    }

    fn task_created(store: &Store) -> TaskId {
        let task = TaskId::generate();
        let now = Timestamp::now();
        let body = EventBody::TaskCreated(TaskCreatedPayload {
            objective: "x".to_owned(),
            state: TaskState::Queued,
            issue_url: None,
            branch: None,
            worktree_path: None,
            adapter_id: None,
            auto_resume_policy: AutoResumePolicy {
                on_quota_reset: false,
                on_rate_limit: false,
            },
        });
        let envelope = EventEnvelope::new_live(
            store.authority().clone(),
            Some(ProjectId::generate()),
            Some(task.clone()),
            None,
            Actor {
                kind: ActorKind::User,
                id: None,
            },
            &body,
            Redaction {
                policy_version: 1,
                applied_rules: vec![],
            },
            now,
            now,
        );
        store
            .transact(|tx| tx.append(NewEvent { envelope }))
            .unwrap();
        task
    }

    #[test]
    fn refused_until_ready() {
        let starting = AppState::default();
        assert_eq!(
            block_on(attention_list_in(&starting)).unwrap_err().code,
            "starting"
        );
        let failed = AppState::default();
        failed.set(Err(crate::state::StartupStatus::Failed {
            code: "already_running".into(),
            message: "already open".into(),
            backup: None,
            data_dir: None,
        }));
        assert_eq!(
            block_on(attention_list_in(&failed)).unwrap_err().code,
            "startup_failed"
        );
    }

    #[test]
    fn lists_derived_items_counts_and_head() {
        let dir = temp_dir("list");
        let state = ready_state(&dir);
        let empty = block_on(attention_list_in(&state)).unwrap();
        assert!(empty.items.is_empty());
        assert_eq!(empty.counts, InboxCounts::default());

        let store = Arc::clone(&state.ready().unwrap().store);
        let task = task_created(&store);
        let view = block_on(attention_list_in(&state)).unwrap();
        assert_eq!(view.head_seq, store.head_seq(store.authority()).unwrap());
        assert_eq!(view.items.len(), 1);
        let item = &view.items[0];
        assert_eq!(
            (item.kind, item.reason, &item.task_id),
            (AttentionKind::Background, AttentionReason::Queued, &task)
        );
        assert_eq!(view.counts.background, 1);
        assert_eq!(view.counts.badge(), 0, "background never counts");

        // JSON shape the frontend reads: snake_case keys, absent optional ids (never null).
        let json = serde_json::to_value(&view).unwrap();
        assert_eq!(json["head_seq"], serde_json::json!(view.head_seq));
        assert_eq!(
            json["counts"],
            serde_json::json!({"needs_reply": 0, "needs_review": 0, "background": 1})
        );
        assert_eq!(
            json["items"][0],
            serde_json::json!({"kind": "background", "reason": "queued", "task_id": task.as_str()})
        );
        drop((store, state));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// UX rule 2 through the command: a non-`needs_reply` item of an archived session is not
    /// listed (the command filters archived entities), while the same facts unfiltered contain
    /// it. Events: contract fixture 08 up to seq 29 (the review child `..003` closed with an
    /// unviewed result), then the user archives that child.
    #[test]
    fn archived_session_items_are_hidden_except_needs_reply() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../docs/contracts/fixtures/08-review-loop-pause-children.jsonl");
        let text = std::fs::read_to_string(path).unwrap();
        let mut lines: Vec<serde_json::Value> = text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let archived_child = "ses_01JDQ008000000000000000003";
        let other_child = "ses_01JDQ008000000000000000002";
        // Seq 31 is `session.archived{by: auto}` of ..003; here the user archives it instead,
        // before opening its result.
        let mut archive = lines[30].clone();
        assert_eq!(archive["type"], "session.archived");
        archive["actor"] = serde_json::json!({"kind": "user", "id": "local-user"});
        archive["payload"] = serde_json::json!({"by": "user"});
        lines.truncate(29);
        lines.push(archive);

        let dir = temp_dir("archived");
        let state = ready_state(&dir);
        let store = Arc::clone(&state.ready().unwrap().store);
        for mut v in lines {
            // The store assigns seq / recorded_at (Tx::append).
            v["seq"] = 0.into();
            let envelope: EventEnvelope = serde_json::from_value(v).unwrap();
            store
                .transact(|tx| tx.append(NewEvent { envelope }))
                .unwrap();
        }

        let unfiltered = derive_attention(&store.attention_input().unwrap(), false);
        assert!(
            unfiltered
                .iter()
                .any(|i| i.session_id.as_ref().map(|s| s.as_str()) == Some(archived_child)),
            "the archived child has an item before filtering: {unfiltered:?}"
        );
        let view = block_on(attention_list_in(&state)).unwrap();
        assert!(
            !view
                .items
                .iter()
                .any(|i| i.session_id.as_ref().map(|s| s.as_str()) == Some(archived_child)),
            "archived session's review item is hidden: {:?}",
            view.items
        );
        let reasons: Vec<_> = view.items.iter().map(|i| i.reason).collect();
        assert!(
            view.items.iter().any(|i| {
                i.reason == AttentionReason::ChildResultUnviewed
                    && i.session_id.as_ref().map(|s| s.as_str()) == Some(other_child)
            }),
            "the unarchived child stays listed: {reasons:?}"
        );
        assert!(
            view.items
                .iter()
                .any(|i| i.kind == AttentionKind::NeedsReply),
            "needs_reply is never hidden: {reasons:?}"
        );
        assert_eq!(view.counts, counts(&view.items));
        drop((store, state));
        let _ = std::fs::remove_dir_all(dir);
    }
}
