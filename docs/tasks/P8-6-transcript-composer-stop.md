# P8-6: Transcript and live output, Composer, Stop (a: store-changed events, per-session transcript read and stop command; b: transcript view, composer and docked approval card)

> **繁中摘要**：alpha 要能在 App 裡看到 agent 的對話與即時輸出、送出訊息、按 Stop。**P8-6a（後端）**：(1) 把 P8-2 的 store-changed 段提前到這裡做（`src-tauri/src/events.rs` 的 `spawn_store_change_emitter`，100 ms 合併一次；前端 `useStoreChanges`）；P8-2 之後只負責把其他面板的輪詢換掉與收件匣（P8-2 已加註記）。(2) 依 session 篩選的讀取 API `Store::session_events_after`（用既有的 `events_session` 索引）與 IPC `transcript_page`，把 `session.prompt_submitted`／`message_delta`／`tool_call`／`plan_updated`／狀態變化整理成對話項目；大型工具輸出本來就存成 artifact，對話只顯示參照，點開才用 `artifact_preview` 讀前 64 KiB。(3) `task_stop_turn`：只取消目前這一輪（ACP `session/cancel`），不暫停也不取消 task。**證據規則（T3 報告，alpha 驗收）**：使用者的 prompt 只有在同一個 turn 出現 agent 的輸出（訊息、工具呼叫或計畫）後才標為「agent 已回應」，之前一律是「已送出，等待 agent」；turn 結束卻沒有任何 agent 輸出就標「agent 沒有回應」。T3 報告建議「即時輸出不寫進 event store」，但 repo 的契約已經把 `session.message_delta` 寫進 store（P3-5a 有合併與上限），以 repo 為準，PR 描述列出這個差異。**P8-6b（UI）**：`TranscriptView`、把現有 `Composer` 接到 P8-3a 的 `task_prompt`、Stop 按鈕、核准卡停靠在輸入框上方（直接用 P4-4 的 `ApprovalCard`；顯示完整指令與 fingerprint 綁定由進行中的 P4-4 修正 PR 負責，本包不改 `ApprovalCard`）。模型等級：a 一般模型實作＋強模型審查；b 一般模型。

Issues: #6, #7, #2, #51 | Gate (#51): G2 (prompt, stream, cancel with a real agent), G3 | Model tier: **a: S/R; b: S**

Line numbers refer to main `30ea8a1` (2026-12-08).

Two PRs:

- **P8-6a**: store-changed emitter and hook (moved here from P8-2), `Store::session_events_after`, `transcript_page`, `artifact_preview`, `task_stop_turn`.
- **P8-6b**: `TranscriptView`, `Composer` wiring, Stop button, approval dock.

## 1. Goal and non-goals

Goals:

- **Store change events (P8-6a, moved from P8-2 §1 goals 1–2)**: `spawn_store_change_emitter(app, store)` subscribes to `Store::subscribe()` (`crates/agentdock-store/src/subscribe.rs` line 53) after bootstrap reaches `Ready` and emits the Tauri event `store-changed { head_seq }`, at most one per 100 ms; on `StreamItem::Lagged` it emits too. `useStoreChanges()` subscribes once and exposes `headSeq`. P8-6 uses it for the transcript; P8-5a for the sidebar; P8-2 later replaces the polling of P4-4, P6-2 and P7-1 with it.
- **Per-session read (P8-6a)**: `Store::session_events_after(authority, session, after_seq, limit)` — the same contract as `events_after` (`crates/agentdock-store/src/read.rs` line 12) filtered by `session_id` (index `events_session`, `0001_init.sql` line 26). The transcript also needs the session's `approval.*` events, which carry the `session_id`.
- **`transcript_page(session_id, after_seq, limit ≤ 500)` (P8-6a)** returns `TranscriptPage { items, last_seq, turn }`, items built from events only:
  - `user_prompt` (`session.prompt_submitted`, `origin`, content, `turn_id`, `delivery`),
  - `agent_text` (consecutive `session.message_delta` of one turn and channel merged; channel shown as a label, `thought` collapsed by default),
  - `tool_call` (`session.tool_call`: title, kind, status, locations as text, `approval_id`, and the `raw_io` artifact references with their sizes — never the raw content inline),
  - `plan` (`session.plan_updated`), `notice` (`session.output_limited`, `session.state_changed` to `failed` / `closed` / `disconnected` with its reason), `approval` (an `approval.requested` of this session, linked by id; the card itself comes from P4-4's view).
- **Delivery evidence (T3 report, alpha acceptance)**: `delivery` of a `user_prompt` is `agent_responded` when an event of the agent appears in the same turn after it (`session.message_delta` with channel agent message, `session.tool_call`, or `session.plan_updated` with that `turn_id`; when a delta has no `turn_id`, the first such event after the prompt and before the next `session.state_changed` that ends the turn); `no_response` when the turn ended (state change with a `stop_reason`) without one; otherwise `sent`. The UI never says "delivered" on the strength of the `session/prompt` request alone.
- **`artifact_preview(artifact_id, max_bytes ≤ 65536)` (P8-6a)**: the first bytes of an artifact as UTF-8 text (lossy), only for artifacts referenced by an event of a session or task (looked up in the events, never a path from the frontend), with `truncated: bool`. Artifacts are already redacted when written (P2-7, P3-5a).
- **Stop (P8-6a)**: `task_stop_turn(task_id)` → `TaskService::stop_turn(task)` → the task's live implementation session `SessionRuntime::cancel()` (`crates/agentdock-orchestrator/src/session_runtime.rs` line 2186: ACP `session/cancel`; pending approvals of that turn are cancelled by P4-3 §5A). The task stays in its state (`running` / `awaiting_approval` → `running` per P4-3); no pause, no cancel. Refused with `no_live_turn` when there is no running turn.
- **UI (P8-6b)**: `TranscriptView` for the selected task's implementation session (and, read-only, for its reviewer sessions), newest at the bottom, "Load earlier" pages backwards, refetch on `headSeq` change; `Composer` sends through `task_prompt` (P8-3a, `origin: user`), shows "Agent is working…" and a **Stop** button while a turn runs; the pending approval of the task is shown in a dock directly above the composer using P4-4's `ApprovalCard` unchanged, so the user reads the request (full command and fingerprint binding come from the P4-4 follow-up PR, which this packet does not touch) before typing anything else.

Non-goals: writing live output outside the store or dropping `session.message_delta` events (the contract keeps them; see the 繁中摘要); transcript search, export or compaction (V1); editing or resending a prompt; markdown rendering of agent text (text nodes only in alpha); showing raw tool I/O inline.

## 2. Prerequisites and parallel work

- P8-6a prerequisites: P8-3a (`TaskService`, `task_prompt`, live sessions), P2-4 (`Store`, `subscribe`), P3-7 (`AppState`).
- P8-6b prerequisites: P8-6a, P8-5a (the task workspace layout and selected task), P4-4 (`ApprovalCard`, `approvals` IPC).
- Parallel: P8-3b, P8-4, P9-2a, P3-12.
- Dependants: P8-2 (uses the emitter and hook), P8-5a (uses the hook), P8-7, P9-2b.

## 3. Files

P8-6a new:

- `src-tauri/src/events.rs` (`StoreChanged`, `spawn_store_change_emitter`; moved here from P8-2's §3 list)
- `src/hooks/useStoreChanges.ts` (moved here from P8-2's §3 list)
- `src-tauri/src/commands/transcript.rs` (`transcript_page`, `artifact_preview`; `TranscriptPage`, `TranscriptItem`, `Delivery`)
- `src-tauri/tests/transcript.rs` (store with fixture events plus hand-built sessions)
- `src-tauri/tests/fixtures/ipc/transcript_page.json` (`{ "page": <one TranscriptPage with one item of every kind and every delivery value>, "item_kinds": [...], "deliveries": [...], "error_codes": [...] }`; Rust tests `transcript_page_matches_fixture` and `transcript_enums_match_fixture` (exhaustive `match`) in `commands/transcript.rs`; TS test in `src/components/TranscriptView.test.tsx` (P8-6b) and `src/ipc/transcript.test.ts` (P8-6a); CONVENTIONS §0 rule 10 (a))
- `src/ipc/transcript.ts`, `src/ipc/transcript.test.ts`

P8-6a modified: `crates/agentdock-store/src/read.rs` (`session_events_after`), `crates/agentdock-orchestrator/src/tasks/mod.rs` (`TaskService::stop_turn`), `src-tauri/src/commands/tasks.rs` (created by P8-3a, a prerequisite; `task_stop_turn` and its error code `no_live_turn`), `src-tauri/tests/fixtures/ipc/task_view.json` (created by P8-3a; `error_codes` gains `no_live_turn`), `src/ipc/tasks.ts` (created by P8-3a; `taskStopTurn`, `TASK_ERROR_CODES`), `src-tauri/src/lib.rs` (spawn the emitter after `Ready`; `generate_handler!`), the registration of `transcript_page`, `artifact_preview` and `task_stop_turn` (CONVENTIONS §0 rule 8): `src-tauri/src/commands.rs` (module root, `pub mod transcript;`), `src-tauri/build.rs`, `src-tauri/capabilities/default.json` (`allow-transcript-page`, `allow-artifact-preview`, `allow-task-stop-turn`, and the event permission that lets the window listen to `store-changed`), `src-tauri/tests/command_registration.rs`.

P8-6b new: `src/components/TranscriptView.tsx`, `src/components/TranscriptView.test.tsx`, `src/components/ApprovalDock.tsx`, `src/components/ApprovalDock.test.tsx`.

P8-6b modified: `src/components/Composer.tsx` (props: `onSubmit`, `busy`, `onStop`; the demo timeline write is removed), `src/App.tsx` (main pane: `TranscriptView` + `ApprovalDock` + `Composer` for the selected task; `App.tsx` line 272–281 `submitMessage` demo path removed), `src/i18n/messages.ts`, `src/styles.css`.

Uses (not modified): `src/components/ApprovalCard.tsx` and `src/ipc/approvals.ts` (P4-4).

Crate deps used: agentdock-store: agentdock-core, rusqlite, serde_json; agentdock-orchestrator: agentdock-core, agentdock-store, tokio; src-tauri: agentdock-core, agentdock-orchestrator, agentdock-store, serde, serde_json, tauri

## 4. Public types and signatures

```rust
// src-tauri/src/events.rs (P8-6a) — the types defined in P8-2 §4, moved to P8-6a unchanged:
//   pub struct StoreChanged { pub head_seq: u64 }
//   pub fn spawn_store_change_emitter(app: tauri::AppHandle, store: std::sync::Arc<agentdock_store::Store>);

// crates/agentdock-store/src/read.rs (P8-6a)
impl Store {
    /// Events of `session` with `seq > after_seq`, in `seq` order, at most `limit` (index `events_session`).
    pub fn session_events_after(&self, authority: &AuthorityId, session: &SessionId, after_seq: u64, limit: usize)
        -> Result<Vec<EventEnvelope>>;
}

// crates/agentdock-orchestrator/src/tasks/mod.rs (P8-6a) — adds a method to P8-3a's TaskService:
//   pub async fn stop_turn(&self, task: &TaskId) -> Result<(), TaskError>;   // SessionRuntime::cancel of the live implementation session
```

```rust
// src-tauri/src/commands/transcript.rs (P8-6a) — IPC-only; fixture transcript_page.json
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery { Sent, AgentResponded, NoResponse }
#[derive(Debug, Clone, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TranscriptItem {
    UserPrompt { seq: u64, turn_id: String, origin: String, text: String, delivery: Delivery },
    AgentText { first_seq: u64, last_seq: u64, turn_id: Option<String>, channel: String, text: String },
    ToolCall { seq: u64, tool_call_id: String, title: Option<String>, kind: Option<String>, status: String,
               approval_id: Option<String>, artifacts: Vec<ArtifactRef> },
    Plan { seq: u64, entries: Vec<String> },
    Notice { seq: u64, code: String, text: String },
    Approval { seq: u64, approval_id: String },
}
#[derive(Debug, Clone, serde::Serialize)]
pub struct ArtifactRef { pub artifact_id: String, pub bytes: u64 }
#[derive(Debug, Clone, serde::Serialize)]
pub struct TranscriptPage { pub items: Vec<TranscriptItem>, pub last_seq: u64, pub turn_running: bool }
#[tauri::command] pub async fn transcript_page(state: tauri::State<'_, AppState>, session_id: String, after_seq: u64, limit: u32)
    -> Result<TranscriptPage, IpcError>;
#[tauri::command] pub async fn artifact_preview(state: tauri::State<'_, AppState>, artifact_id: String, max_bytes: u32)
    -> Result<ArtifactPreview, IpcError>;
#[derive(Debug, Clone, serde::Serialize)]
pub struct ArtifactPreview { pub text: String, pub truncated: bool }
```

```ts
// src/ipc/transcript.ts (P8-6a) — mirrors of P8-6a's TranscriptItem kinds and Delivery (checked by transcript_page.json)
export const TRANSCRIPT_ITEM_KINDS = ['user_prompt', 'agent_text', 'tool_call', 'plan', 'notice', 'approval'] as const;
export const DELIVERIES = ['sent', 'agent_responded', 'no_response'] as const;
export async function transcriptPage(sessionId: string, afterSeq: number, limit: number): Promise<unknown>;
export async function artifactPreview(artifactId: string, maxBytes: number): Promise<{ text: string; truncated: boolean }>;
```

## 5. Implementation steps

### P8-6a

1. Write the §6 tests.
2. `events.rs` exactly as P8-2 §4–§5 specify it (coalescing, `Lagged`, spawned once after `Ready`); `useStoreChanges` as P8-2 §4 specifies it, plus a 10 s fallback refetch.
3. `session_events_after`: `SELECT envelope_json FROM events WHERE authority_id = ?1 AND session_id = ?2 AND seq > ?3 ORDER BY seq LIMIT ?4`.
4. `transcript_page`: decode with the P2-2 bodies; build items in one pass; merge deltas per (turn, channel) while consecutive; compute `delivery` with a second pass over the page plus, when the page ends inside a turn, a look-ahead query limited to the rest of that turn; `turn_running` from the session projection. Unknown event types (future) are skipped, never an error. Text is passed as stored (already redacted) and bounded to 64 KiB per item with a "…(shortened)" marker.
5. `artifact_preview`: find the artifact id in the events of the session or task first (`raw_io` references, P3-5a), then read through `ArtifactStore`; unknown id → `artifact_not_found`.
6. `TaskService::stop_turn`: under the task lock read the live implementation session; no runtime or no running turn → `TaskError::Transition("no_live_turn")`; else release the lock and `cancel()` (the turn's end is recorded by P3-5b as for any cancel).

### P8-6b

1. Write the §6 tests.
2. `TranscriptView`: initial `transcriptPage(session, 0, 500)` for short sessions, else the last 500 (a `head` query), "Load earlier"; refetch after `headSeq` changes; each item kind rendered as text; tool artifacts as "Output (12 KiB) — Show" → `artifactPreview`; `user_prompt` shows `Sent — waiting for the agent` / `Agent responded` / `The agent did not respond to this message` (en + zh-TW).
3. `Composer`: enabled when the task is `running` or `awaiting_approval` and no turn is running; Enter sends `taskPrompt`; while a turn runs, the send button becomes **Stop** → `taskStopTurn`.
4. `ApprovalDock`: pending approvals of the selected task (P4-4's list call), rendered with `ApprovalCard` directly above the composer; the composer stays usable (an answer to the agent does not approve anything).

## 6. Tests to write first

P8-6a — `src-tauri/tests/transcript.rs`:

| Test | Expected |
| --- | --- |
| `deltas_merged_per_turn_and_channel` | three agent deltas then one thought delta in turn 1 → two `agent_text` items |
| `prompt_without_agent_output_is_sent` | `prompt_submitted` and nothing else → `delivery: sent` |
| `prompt_with_agent_text_is_responded` | a later delta of the same turn → `agent_responded` |
| `turn_ended_without_output_is_no_response` | `state_changed` ending the turn with a `stop_reason` and no agent event → `no_response` |
| `tool_output_only_as_reference` | `tool_call` with `raw_io` artifact ids → `ArtifactRef`s; the item contains none of the artifact's bytes |
| `artifact_preview_requires_reference` | an artifact id not referenced by any event → `artifact_not_found` |
| `session_filter_uses_index` | `EXPLAIN QUERY PLAN` of `session_events_after` names `events_session` |
| `emitter_coalesces` | 50 appends within 100 ms → at most 2 emits; `Lagged` → one emit |

Orchestrator (in `task_flow.rs` or a new `stop_turn.rs`): `stop_turn_cancels_turn_only` (mock `slow`: `stop_turn` → turn ends `cancelled`, task still `running`, no `task.state_changed` written); `stop_turn_without_turn_refused`.

P8-6b — `TranscriptView.test.tsx`: every `TRANSCRIPT_ITEM_KINDS` and `DELIVERIES` value from the fixture renders as text; an agent text containing `<img src=x onerror=…>` renders literally; "Show" calls `artifact_preview` once. `Composer` / `ApprovalDock` tests: Stop shown only while `turn_running`; send disabled while a turn runs; the dock renders the fixture approval above the composer.

## 7. Acceptance commands and expected results

```bash
cargo test -p agentdock-desktop --test transcript                  # 8 pass
cargo test -p agentdock-store                                      # session_events_after tests pass
cargo test -p agentdock-orchestrator stop_turn                     # 2 pass
cargo test -p agentdock-desktop --test command_registration        # transcript_page, artifact_preview, task_stop_turn
cargo clippy --workspace --all-targets -- -D warnings
npm run typecheck && npm test && npm run build
```

Manual (owner, P9-2b steps 5–6): with Claude Code and with Codex, send a prompt, watch the reply stream in, see the prompt change to "Agent responded" only when the reply starts, press Stop during a long turn, and confirm the task stays `running`.

## 8. Spec references and porting sources

- P8-2 §1 goals 1–2, §4 and §5 (the emitter and hook, moved); `docs/contracts/events.md` (session events); P3-5a (output governance, artifacts for raw tool I/O); P4-3 §5A (cancel of a turn and its approvals).
- T3 Code report (design reference, `docs/sources.md`): "only a turn by the agent proves the prompt arrived" (adopted); "live output not in the event store, only an artifact reference afterwards" (not adopted for message deltas, which the contract stores; adopted for raw tool output, which is already an artifact).
- No porting source.

## 9. Dependencies

None new.

## 10. Model tier

P8-6a: standard model implements, strong model reviews (delivery rule, read limits). P8-6b: standard model.

## 11. Common mistakes and pitfalls

- Marking a prompt "delivered" when `session/prompt` returned or when the event `prompt_submitted` was written.
- Sending the artifact's content to the frontend inline in every page.
- Accepting a file path or artifact path from the frontend.
- Making Stop pause or cancel the task.
- Defining `StoreChanged` a second time when P8-2 is picked up (P8-2 now uses this packet's).
- Rendering agent text as HTML or markdown.

## 12. Reviewer checklist

- [ ] Does `delivery` depend only on agent events of the same turn?
- [ ] Is raw tool output only fetched on demand, through an id found in the events?
- [ ] Does Stop cancel only the turn?
- [ ] Is the approval card shown above the composer without changes to `ApprovalCard`?
- [ ] Is the store-changed code written once (here), with P8-2's note matching it?
