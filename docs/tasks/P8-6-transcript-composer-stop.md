# P8-6: Transcript and live output, Composer, Stop (a: store-changed events, task session list, per-session transcript read and stop command; b: session tabs, transcript view, composer and docked approval card)

> **繁中摘要**：alpha 要能在 App 裡看到 agent 的對話與即時輸出、送出訊息、按 Stop。**P8-6a（後端）**：(1) 把 P8-2 的 store-changed 段提前到這裡做（`src-tauri/src/events.rs` 的 `spawn_store_change_emitter`，100 ms 合併一次；前端 `useStoreChanges`）；P8-2 之後只負責把其他面板的輪詢換掉與收件匣（P8-2 已加註記）。(2) 依 session 篩選的讀取 API `Store::session_events_after`（用既有的 `events_session` 索引）與 IPC `transcript_page`，把 `session.prompt_submitted`／`message_delta`／`tool_call`／`plan_updated`／狀態變化整理成對話項目；大型工具輸出本來就存成 artifact，對話只顯示參照，點開才用 `artifact_preview` 讀前 64 KiB。(3) `task_sessions(task_id)`：列出 task 的所有 session（角色、狀態、取代關係、是否為目前的 live session），前端才拿得到 session id；repair 重啟後舊 session 的對話仍可唯讀查看（2026-12-09 第 2 輪 review B1）。(4) `task_stop_turn`：只取消目前這一輪（ACP `session/cancel`），不暫停也不取消 task。**證據規則（T3 報告，alpha 驗收）**：使用者的 prompt 只有在同一個 turn 出現 agent 的輸出（訊息、工具呼叫或計畫）後才標為「agent 已回應」，之前一律是「已送出，等待 agent」；turn 結束卻沒有任何 agent 輸出就標「agent 沒有回應」。T3 報告建議「即時輸出不寫進 event store」，但 repo 的契約已經把 `session.message_delta` 寫進 store（P3-5a 有合併與上限），以 repo 為準，PR 描述列出這個差異。`transcript_page` 支援往後讀（`after_seq`）與往前翻頁（`before_seq`），沒有游標時回最新一頁。**P8-6b（UI）**：`TaskSessionTabs`（session 切換，預設目前的 live session）、`TranscriptView`、把現有 `Composer` 接到 P8-3a 的 `task_prompt`、Stop 按鈕、核准卡停靠在輸入框上方（直接用 P4-4 的 `ApprovalCard`；顯示完整指令與 fingerprint 綁定由進行中的 P4-4 修正 PR 負責，本包不改 `ApprovalCard`）。第 3 輪 review 修正：可輸入的 live session 以 role `primary` 或 `repair` 判斷（P8-3a 第一個 session 的 role 是 `primary`，不是 `implementation`；只有一個 primary session 時它就是 live，會顯示 Composer）；session 標頭掛上 P3-10b 的 `SessionConfigBadge`；`ApprovalDock` 直接沿用既有的 `ApprovalsView`，把主畫面原本那一處搬過來，不重複顯示；`artifact_preview` 改用 session id 加 artifact 的 sha256，讀檔前確認路徑仍在 artifacts 目錄內。擁有者 2026-12-10「核心版先出 exe」決定：P8-6a 的兩個 PR 內容對調，PR 1（emitter、session 讀取、`transcript_page`、`task_sessions`）不碰 P8-3a 的檔案，可以在 P8-3a 合併前先開工；PR 2 是 `task_stop_turn` 與 `artifact_preview`。P8-6b 補兩點：Stop 只取消這一輪、不結束 agent 程序，按下後 10 秒 agent 仍未結束這一輪就提示可以按 Pause（Pause／Cancel 才會透過 shutdown 與 Job Object 結束整個程序樹）；task 在 `awaiting_approval` 時只停用輸入框與送出鍵，Stop 與 10 秒後的 Pause 提示仍可使用。模型等級：a 一般模型實作＋強模型審查；b 一般模型。

Issues: #6, #7, #2, #51 | Gate (#51): G2 (prompt, stream, cancel with a real agent), G3 | Model tier: **a: S/R; b: S**

Line numbers refer to main `30ea8a1` (2026-12-08).

Size (CONVENTIONS §0 rule 5): P8-6a is about 450 changed lines since review round 3, so it is **two PRs by default** (swapped on 2026-12-10 so that PR 1 touches no file of P8-3a): PR 1 (emitter and `useStoreChanges`, `Store::session_events_after` / `session_events_before` / `task_sessions`, the `transcript_page` and `task_sessions` commands, the `SESSION_ROLES` / `SESSION_STATES` contract mirrors, `transcript_page.json`; ~300) and PR 2 (`task_stop_turn` with `no_live_turn`, `artifact_preview` with the containment check; ~150). P8-6b is about 380 (`TaskSessionTabs` ~60, `TranscriptView` ~140, `Composer` / `ApprovalDock` ~60, `App.tsx` ~40, tests ~80); fallback split: `TranscriptView` first, then tabs, dock and composer.

Review round 3 (2026-12-09): the live session is keyed on role `primary` or `repair` (P8-3a never writes `implementation`); `SessionConfigBadge` (P3-10b, on main but mounted nowhere) is mounted by `TaskSessionTabs` under the tabs (its only mount point); `ApprovalDock` moves the existing `ApprovalsView` rather than adding a second list; `artifact_preview` takes the session id and the artifact's `sha256` and checks containment.

Two PRs:

- **P8-6a**: store-changed emitter and hook (moved here from P8-2), `Store::session_events_after` / `session_events_before` / `task_sessions`, the `task_sessions` command, `transcript_page`, `artifact_preview`, `task_stop_turn`.
- **P8-6b**: `TaskSessionTabs`, `TranscriptView`, `Composer` wiring, Stop button, approval dock.

## 1. Goal and non-goals

Goals:

- **Store change events (P8-6a, moved from P8-2 §1 goals 1–2)**: `spawn_store_change_emitter(app, store)` subscribes to `Store::subscribe()` (`crates/agentdock-store/src/subscribe.rs` line 53) after bootstrap reaches `Ready` and emits the Tauri event `store-changed { head_seq }`, at most one per 100 ms; on `StreamItem::Lagged` it emits too and subscribes again. `useStoreChanges()` subscribes once and exposes `headSeq` and `version`; components refetch on `version` (it also changes on the 10 s fallback and when the listener is registered, while `headSeq` may stay the same). P8-6 uses it for the transcript; P8-5a for the sidebar; P8-2 later replaces the polling of P4-4, P6-2 and P7-1 with it.
- **Per-session read (P8-6a)**: `Store::session_events_after(authority, session, after_seq, limit)` — the same contract as `events_after` (`crates/agentdock-store/src/read.rs` line 12) filtered by `session_id` (index `events_session`, `0001_init.sql` line 26). The transcript also needs the session's `approval.*` events, which carry the `session_id`. `Store::session_events_before(authority, session, before_seq, limit)` returns the `limit` events just before `before_seq`, in `seq` order (for "Load earlier").
- **Task sessions (P8-6a, review round 2 B1)**: P8-3a's `TaskView` carries no session id and a repair relaunch creates a new session (`supersedes_session_id`), so the frontend needs a list. `task_sessions(task_id) -> Vec<TaskSessionView>` reads the `sessions` projection (index `sessions_task`, `0001_init.sql` line 118) through `Store::task_sessions(&TaskId)`, in creation order (`rowid`, which follows the `seq` of `session.created`; not `launch_seq`, which a reattach rewrites): `session_id`, `role` (schema `SessionRole`; P8-3a launches the first coding session with role **`primary`** and relaunches with **`repair`** (P8-3 §1 **Prepare**, "role `primary` for the first session, `repair` for later ones", and the "A session that closes by itself" case of P8-3 §5; `session_runtime.rs` line 125 "Primary / Repair for coding sessions"), the reviewer with `review`), `state`, `adapter_id`, `supersedes_session_id`, `outcome`, and `live` = role is `primary` or `repair`, state is not `closed` / `failed`, and no other session of the task has this session as `supersedes_session_id` (at most one per task; a task with only its first session has that `primary` session live). Unknown task → `unknown_task`. (Review round 3 B3: an earlier draft keyed `live` on role `implementation`, which P8-3a never writes, so the first session would never get a composer.)
- **`transcript_page(session_id, after_seq?, before_seq?, limit ≤ 500)` (P8-6a)**: neither cursor → the latest `limit` events; `after_seq` → newer events (refetch); `before_seq` → older events ("Load earlier"); both → `bad_cursor`. Returns `TranscriptPage { items, first_seq, last_seq, has_earlier, turn_running }` (`has_earlier` is `false` when the session's first event (its lowest `seq`; the store itself never gives a session event `seq` 1) is on the page; an `after_seq` page with no events has `first_seq = after_seq + 1` and `last_seq = after_seq`), items built from events only:
  - `user_prompt` (`session.prompt_submitted`, `origin`, content, `turn_id`, `delivery`),
  - `agent_text` (`session.message_delta` events merged when the event right before is a delta of the same `turn_id` and channel (a missing `turn_id` equals only a missing one); any other event between two deltas, including one that produces no item and one that is skipped because it cannot be decoded, ends the merge; channel shown as a label, `thought` collapsed by default),
  - `tool_call` (`session.tool_call`: title, kind, status, locations as text, `approval_id`, and the `raw_io` artifact references with their sizes — never the raw content inline),
  - `plan` (`session.plan_updated`), `notice` (`session.output_limited`, `session.state_changed` to `failed` / `closed` / `disconnected` with its reason), `approval` (an `approval.requested` of this session, linked by id; the card itself comes from P4-4's view).
- **Delivery evidence (T3 report, alpha acceptance)**: `delivery` of a `user_prompt` is `agent_responded` when an event of the agent appears in the same turn after it (`session.message_delta` with channel agent message, `session.tool_call`, or `session.plan_updated` with that `turn_id`; when a delta has no `turn_id`, the first such event after the prompt and before the next `session.state_changed` that ends the turn); `no_response` when the turn ended (state change with a `stop_reason`) without one; otherwise `sent`. `session.plan_updated` has no `turn_id`, so it counts by position (after the prompt, before the turn ends). A session that ends (`closed` / `failed` / `disconnected`) before any output also gives `no_response`; `disconnected` is final for the prompt, so output of the same turn after a reconnect leaves it `no_response` (the turn was cut off, and the reconnect starts a new one), and a later prompt of another turn ends the search with `sent`. The look-ahead past the page reads at most 500 events; if none settles it the prompt stays `sent`. The UI never says "delivered" on the strength of the `session/prompt` request alone.
- **`artifact_preview(session_id, sha256, max_bytes ≤ 65536)` (P8-6a)**: the first bytes of an artifact as UTF-8 text (lossy), with `truncated: bool`. The id is the `sha256` of core's `ArtifactRef { path, sha256, bytes }` (`crates/agentdock-core/src/payload/common.rs` line 179); the backend looks it up only among the `raw_io` references of that session's `session.tool_call` events (never a path from the frontend), takes that event's `path`, joins it to `AppState.artifacts.root()` (`src-tauri/src/state.rs` line 22), canonicalizes the result and refuses it unless it is still inside the canonical root (containment check, as the schema's `RelativePath` asks of the backend) → `artifact_not_found`. Artifacts are already redacted when written (P2-7, P3-5a). The IPC reference type is named `ArtifactLink` so it does not shadow core's `ArtifactRef`.
- **Stop (P8-6a)**: `task_stop_turn(task_id)` → `TaskService::stop_turn(task)` → the task's live session (`primary` or `repair`) `SessionRuntime::cancel()` (`crates/agentdock-orchestrator/src/session_runtime.rs` line 2186: ACP `session/cancel`; pending approvals of that turn are cancelled by P4-3 §5A). The task stays in its state (`running` / `awaiting_approval` → `running` per P4-3); no pause, no cancel. Refused with `no_live_turn` when there is no running turn.
- **UI (P8-6b)**: `TaskSessionTabs` above the transcript lists the task's sessions from `task_sessions` ("Implementation", "Repair 1 (replaced)", "Reviewer" …, en + zh-TW), selects the `live` session by default and switches when a new live session appears; a non-live session is read-only (no composer, no Stop). `TaskSessionTabs` renders, under the tabs, P3-10b's `SessionConfigBadge` for the selected session (data from the existing `session_config` command; P4-6b's `FsCoverageNote` and `FsAccessList` are rendered inside it), so the reported mode, mode drift and the fs coverage note are visible for every session ([ui-mount-map.md](ui-mount-map.md)). `TranscriptView` for the selected session, newest at the bottom, "Load earlier" pages backwards with `before_seq`, refetch with `after_seq` on `useStoreChanges().version` change; `Composer` sends through `task_prompt` (P8-3a, `origin: user`), shows "Agent is working…" and a **Stop** button while a turn runs; **Stop only cancels the turn** (ACP `session/cancel`, P8-6a) and never ends the agent process, so when the turn is still running 10 s after Stop was pressed the composer shows "The agent has not stopped yet. Pause the task to end the agent process." with a **Pause** button (`task_pause`, P8-3a; Pause and Cancel end the whole process tree through `shutdown` and the Job Object) (owner decision 2026-12-10); while the task is `awaiting_approval` the composer's input and send button are disabled with "Answer the approval above first" (the agent's turn is blocked on that request, so a prompt could not be delivered), while Stop and the Pause hint stay available; the pending approval of the task is shown in a dock directly above the composer: `ApprovalDock` renders P4-4's `ApprovalsView taskId={task}` unchanged (its `ApprovalBanner` and `ApprovalCard`s), and the main-pane placement of `ApprovalsView` from `App.tsx` line 298 (bound to the task by P8-5a) moves into the dock, so approvals appear once, so the user reads the request (full command and fingerprint binding come from the P4-4 follow-up PR, which this packet does not touch) before typing anything else.

- **Known limits of `transcript_page` (P8-6a, review round 1 of PR 1d)**: (1) an event whose envelope cannot be parsed makes the whole page fail with `store_error` (`Store::session_events` collects all rows); only an event with any other `schema_version` (the code compares with `!=`), an unknown type or an undecodable payload is skipped per event. (2) An item whose `text` is `None` (retention compaction left only `text_ref`) is returned with an empty `text`; P8-6b decides how to show it. (3) A page boundary splits one run of deltas into two `agent_text` items, and every `after_seq` refetch of a streaming reply does so again, not only a rare page edge. joining them is left to P8-6b, see §5 P8-6b step 3.

Non-goals: writing live output outside the store or dropping `session.message_delta` events (the contract keeps them; see the 繁中摘要); transcript search, export or compaction (V1); editing or resending a prompt; markdown rendering of agent text (text nodes only in alpha); showing raw tool I/O inline.

## 2. Prerequisites and parallel work

- P8-6a prerequisites: P8-3a (`TaskService`, `task_prompt`, live sessions), P2-4 (`Store`, `subscribe`), P3-7 (`AppState`).
- Early start (owner decision 2026-12-10, README "Core preview slice"): P8-6a PR 1 edits none of the files P8-3a creates (its `tasks/*` modules, `commands/tasks.rs`, `task_view.json`, `ipc/tasks.ts`, `TaskActions`, `InterruptedTaskNotice`); the files on main that both edit (the registration files `lib.rs`, `build.rs`, `capabilities/default.json`, `commands.rs`, `command_registration.rs`, and the store's `read.rs` if P8-3a's PR touches it) conflict on adjacent lines only. Its store reads and fixtures need no `TaskService`, so it may start before P8-3a merges. PR 2 (`task_stop_turn` edits P8-3a's `TaskService`, `commands/tasks.rs`, `task_view.json` and `src/ipc/tasks.ts`; `artifact_preview`) waits for P8-3a sub-PR a3-1.
- P8-6b prerequisites: P8-6a, P8-5a (the task workspace layout and selected task), P4-4 (`ApprovalCard`, `approvals` IPC).
- Parallel: P8-3b, P8-4, P9-2a, P3-12.
- Dependants: P8-2 (uses the emitter and hook), P8-5a (uses the hook), P8-5b (transcript reader for the commit draft), P8-7, P9-2b.
- Overlap with open PRs: none of P8-6's files are edited by #147 (P6-2) or #149 (P4-4 follow-up); P8-6b uses `ApprovalCard` as #149 leaves it.

## 3. Files

P8-6a is split by PR as §"Size" says: PR 1 is every file below except the `task_stop_turn` parts (`TaskService::stop_turn` and its ripple into P8-3a's task IPC) and `artifact_preview` (its command, registration and the `artifact_not_found` code in `transcript_page.json`), which are PR 2.

P8-6a new:

- `src-tauri/src/events.rs` (`StoreChanged`, `spawn_store_change_emitter`; moved here from P8-2's §3 list)
- `src/hooks/useStoreChanges.ts` (moved here from P8-2's §3 list)
- `src-tauri/src/commands/transcript.rs` (`task_sessions`, `transcript_page`, `artifact_preview`; `TaskSessionView`, `TranscriptPage`, `TranscriptItem`, `Delivery`)
- `src-tauri/tests/transcript.rs` (store with fixture events plus hand-built sessions)
- `crates/agentdock-store/tests/session_reads.rs` (`session_events_after` / `session_events_before` on a replayed fixture: session filter, both paging directions, another authority)
- `src-tauri/tests/fixtures/ipc/transcript_page.json` (`{ "page": <one TranscriptPage with one item of every kind and every delivery value>, "sessions": [<a TaskSessionView list: primary (superseded), repair (live), review>], "single": [<one primary session, live>], "item_kinds": [...], "deliveries": [...], "error_codes": [...] }`; Rust tests `transcript_page_matches_fixture` and `transcript_enums_match_fixture` (exhaustive `match`) in `commands/transcript.rs`; TS test in `src/components/TranscriptView.test.tsx` (P8-6b) and `src/ipc/transcript.test.ts` (P8-6a); CONVENTIONS §0 rule 10 (a))
- `src/ipc/transcript.ts`, `src/ipc/transcript.test.ts`

P8-6a modified: `crates/agentdock-store/src/read.rs` (`session_events_after`, `session_events_before`, `task_sessions` and its row type `TaskSessionRow`), `crates/agentdock-orchestrator/src/tasks/mod.rs` (`TaskService::stop_turn`), `src-tauri/src/commands/tasks.rs` (created by P8-3a, a prerequisite; `task_stop_turn` and its error code `no_live_turn`), `src-tauri/tests/fixtures/ipc/task_view.json` (created by P8-3a; `error_codes` gains `no_live_turn`), `src/ipc/tasks.ts` (created by P8-3a; `taskStopTurn`, `TASK_ERROR_CODES`), `src-tauri/src/lib.rs` (spawn the emitter after `Ready`; `generate_handler!`), the registration of `task_sessions`, `transcript_page`, `artifact_preview` and `task_stop_turn` (CONVENTIONS §0 rule 8): `src-tauri/src/commands.rs` (module root, `pub mod transcript;`), `src-tauri/build.rs`, `src-tauri/capabilities/default.json` (`allow-task-sessions`, `allow-transcript-page`, `allow-artifact-preview`, `allow-task-stop-turn`, and the event permission that lets the window listen to `store-changed`), `src-tauri/tests/command_registration.rs`.
- Ripple (CONVENTIONS §0 rule 6; the new IPC code `no_live_turn` reaches the frontend): `rg -n "TaskError::|TASK_ERROR_CODES|error_codes" crates src-tauri src` (known: `src-tauri/src/commands/tasks.rs` (created by P8-3a), `task_view.json` and `src/ipc/tasks.ts` (created by P8-3a)); `npm run typecheck` is part of the acceptance.

P8-6b new: `src/components/TaskSessionTabs.tsx`, `src/components/TaskSessionTabs.test.tsx`, `src/components/TranscriptView.tsx`, `src/components/TranscriptView.test.tsx`, `src/components/ApprovalDock.tsx`, `src/components/ApprovalDock.test.tsx`, `src/components/TaskSessionPane.tsx`, `src/components/TaskSessionPane.test.tsx` (the main pane of one task: tabs, transcript slot, approval dock, composer and `EnvironmentWarning`, added by PR #209 so `DesktopApp.tsx` stays a thin mount).

P8-6b PR 1 (`TranscriptView` and its mount) also creates `src/lib/transcriptState.ts` and `src/lib/transcriptState.test.ts` (the join, tool and delivery rules of step 3) and `src/components/transcriptSim.ts` (a test-only model of `transcript_page`), and modifies `src/DesktopApp.tsx` (passes `TranscriptView` to the `transcript` slot of `TaskSessionPane`), `src/App.desktop.test.tsx`, `src/i18n/messages.ts` (`transcript.*`) and `src/styles.css`.

P8-6b modified: `src/components/Composer.tsx` (props: `onSubmit`, `busy`, `onStop`; the demo timeline write is removed), `src/components/Composer.test.tsx`, `src/DesktopApp.tsx` (not `src/App.tsx`, which since P8-5a only dispatches on `isTauri()`; main pane: `TaskSessionPane` replaces the former `ApprovalsView` placement, so `TaskSessionTabs` (which renders `SessionConfigBadge` itself) + `TranscriptView` (P8-6b PR A, passed as the `transcript` render prop of `TaskSessionPane`) + `ApprovalDock` + `Composer` for the selected task, with `EnvironmentWarning` kept under the composer (`report` from `useEnvironmentReport`, `adapterId` = the selected session's `TaskSessionView.adapter_id`); the `ApprovalsView` placement moves into `ApprovalDock` and the demo `submitMessage` path stays in `App.tsx` for preview only), `src/App.desktop.test.tsx`, `docs/tasks/ui-mount-map.md`, `src/i18n/messages.ts`, `src/styles.css`.

Uses (not modified): `src/components/ApprovalCard.tsx` (`ApprovalsView`, `ApprovalCard`), `src/components/ApprovalBanner.tsx` and `src/ipc/approvals.ts` (P4-4); `src/components/SessionConfigBadge.tsx` and `src/ipc/sessionConfig.ts` (P3-10b, main); `src/components/EnvironmentWarning.tsx` (P5-4, main).

P8-6a also modifies `src/ipc/contract.ts` and `src/ipc/contract.test.ts` (both on main): `SESSION_ROLES` (`/$defs/SessionRole`) and `SESSION_STATES` (`/$defs/SessionState`) mirrors (CONVENTIONS §0 rule 10 (a)); `TaskSessionView.role` / `state` in `src/ipc/transcript.ts` are typed with them, so `TaskSessionTabs` labels by a `Record<SessionRole, string>` and a new role fails `npm run typecheck`.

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
    /// The `limit` events of `session` just before `before_seq`, returned in ascending `seq` order.
    pub fn session_events_before(&self, authority: &AuthorityId, session: &SessionId, before_seq: u64, limit: usize)
        -> Result<Vec<EventEnvelope>>;
    /// The task's sessions from the `sessions` projection, in creation order (`rowid`).
    pub fn task_sessions(&self, task: &TaskId) -> Result<Vec<TaskSessionRow>>;
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSessionRow { pub session_id: SessionId, pub role: String, pub state: String, pub adapter_id: String,
    pub launch_seq: u64, pub supersedes_session_id: Option<SessionId>, pub outcome: Option<String> }

// crates/agentdock-orchestrator/src/tasks/mod.rs (P8-6a) — adds a method to P8-3a's TaskService:
//   pub async fn stop_turn(&self, task: &TaskId) -> Result<(), TaskError>;   // SessionRuntime::cancel of the live (primary or repair) session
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
               approval_id: Option<String>, artifacts: Vec<ArtifactLink> },
    Plan { seq: u64, entries: Vec<String> },
    Notice { seq: u64, code: String, text: String },
    Approval { seq: u64, approval_id: String },
}
#[derive(Debug, Clone, serde::Serialize)]
pub struct ArtifactLink { pub sha256: String, pub bytes: u64 }   // IPC-only; not core's ArtifactRef (no path is sent to the frontend)
#[derive(Debug, Clone, serde::Serialize)]
pub struct TranscriptPage { pub items: Vec<TranscriptItem>, pub first_seq: u64, pub last_seq: u64, pub has_earlier: bool, pub turn_running: bool }
#[derive(Debug, Clone, serde::Serialize)]
pub struct TaskSessionView { pub session_id: String, pub role: String, pub state: String, pub adapter_id: String,
    pub supersedes_session_id: Option<String>, pub outcome: Option<String>, pub live: bool }
#[tauri::command] pub async fn task_sessions(state: tauri::State<'_, AppState>, task_id: String) -> Result<Vec<TaskSessionView>, IpcError>;
#[tauri::command] pub async fn transcript_page(state: tauri::State<'_, AppState>, session_id: String, after_seq: Option<u64>,
    before_seq: Option<u64>, limit: u32) -> Result<TranscriptPage, IpcError>;
#[tauri::command] pub async fn artifact_preview(state: tauri::State<'_, AppState>, session_id: String, sha256: String, max_bytes: u32)
    -> Result<ArtifactPreview, IpcError>;
#[derive(Debug, Clone, serde::Serialize)]
pub struct ArtifactPreview { pub text: String, pub truncated: bool }
```

```ts
// src/ipc/transcript.ts (P8-6a) — mirrors of P8-6a's TranscriptItem kinds and Delivery (checked by transcript_page.json)
export const TRANSCRIPT_ITEM_KINDS = ['user_prompt', 'agent_text', 'tool_call', 'plan', 'notice', 'approval'] as const;
export const DELIVERIES = ['sent', 'agent_responded', 'no_response'] as const;
export async function taskSessions(taskId: string): Promise<unknown>;   // TaskSessionView[], checked against transcript_page.json `sessions`
export async function transcriptPage(sessionId: string, cursor: { afterSeq?: number; beforeSeq?: number }, limit: number): Promise<unknown>;
export async function artifactPreview(sessionId: string, sha256: string, maxBytes: number): Promise<{ text: string; truncated: boolean }>;
// TaskSessionView.role / .state use SESSION_ROLES / SESSION_STATES from src/ipc/contract.ts
```

## 5. Implementation steps

### P8-6a

1. Write the §6 tests.
2. `events.rs` exactly as P8-2 §4–§5 specify it (coalescing, `Lagged`, spawned once after `Ready`); `useStoreChanges` as P8-2 §4 specifies it, plus a 10 s fallback refetch.
3. `session_events_after`: `SELECT envelope_json FROM events WHERE authority_id = ?1 AND session_id = ?2 AND seq > ?3 ORDER BY seq LIMIT ?4`; `session_events_before`: the same with `seq < ?3 ORDER BY seq DESC LIMIT ?4`, reversed; `task_sessions`: `SELECT … FROM sessions WHERE task_id = ? ORDER BY rowid` (creation order). `task_sessions` (command) marks `live` as described in §1.
4. `transcript_page`: pick the query from the cursor (§1); `has_earlier` = an event of the session exists before `first_seq`; decode with the P2-2 bodies; build items in one pass; merge a delta into the item before it only when the previous event is a delta of the same (turn, channel); compute `delivery` with a second pass over the page plus, when the page ends inside a turn, a look-ahead query that reads at most the next 500 events; `turn_running` from the session projection. Unknown event types (future) are skipped, never an error. Text is passed as stored (already redacted) and bounded to 64 KiB per item with a "…(shortened)" marker.
5. `artifact_preview`: find `sha256` among the `raw_io` references of the `session.tool_call` events of `session_id` (P3-5a); take that reference's `path`; `root = canonicalize(state.artifacts.root())`, `full = canonicalize(root.join(path))`; `full` must start with `root` and be a regular file (else `artifact_not_found`, logged); read at most `max_bytes + 1` bytes. Not referenced by that session → `artifact_not_found`. No path from the frontend is ever used.
6. `TaskService::stop_turn`: under the task lock read the live session (`primary` or `repair`, as §1); no runtime or no running turn → `TaskError::Transition("no_live_turn")`; else release the lock and `cancel()` (the turn's end is recorded by P3-5b as for any cancel).

### P8-6b

1. Write the §6 tests.
2. `TaskSessionTabs` (props `{ taskId, selected, onSelect }`): `taskSessions(taskId)` on mount and on `useStoreChanges().version` change; selects the `live` session when nothing is selected or when the selected one was the previous live session and a new live session appeared (repair relaunch); labels by role (`Record<SessionRole, string>`: `primary` → "Implementation", `repair` → "Repair N", `review` → "Reviewer", other roles → their name; en + zh-TW) and order, "(replaced)" when superseded; renders `SessionConfigBadge` for the selected session (`session_config(session_id)`).
3. `TranscriptView` (props `{ sessionId }` = the session selected in `TaskSessionTabs`): initial `transcriptPage(session, {}, 500)` (the latest page), "Load earlier" while `has_earlier` → `transcriptPage(session, { beforeSeq: first_seq }, 500)`; refetch after `useStoreChanges().version` changes; each item kind rendered as text; tool artifacts as "Output (12 KiB)", with "Show" → `artifactPreview` only once P8-6a PR 2 provides the command (PR 1 of P8-6b shows the size and no button); `user_prompt` shows `Sent — waiting for the agent` / `Agent responded` / `The agent did not respond to this message` (en + zh-TW). **P8-6b PR 1 defines these rules (`src/lib/transcriptState.ts`, tests in `transcriptState.test.ts` and `TranscriptView.test.tsx`).** The items on screen are one list in seq order; pages are only ever added to it, never swapped for it.
   - **Follow.** `afterSeq` = the `last_seq` of what is held. A page that moved `last_seq` forward is followed at once by another read, until a page brings no new event (a page holds at most 500 events, so one read can stop short). One read runs at a time; a store change during a read schedules one more.
   - **Joining two `agent_text` items** (an `after_seq` page continues the last item, or a "Load earlier" page ends in front of the first item): joined only when both are `agent_text` with the same `turn_id` (a missing one equals only a missing one) and `channel`, and nothing of the session lies between them: for an `after_seq` page the held last item ends at the held `last_seq` and the page's first item starts at the page's `first_seq`; for a `before_seq` page the page's last item ends at the page's `last_seq` and the held first item starts at the held `first_seq`. Only structure and seq decide; the text never does, so an agent that writes the shortened marker changes nothing, and an event that made no item (skipped, or a state change) keeps two items apart because it moves `first_seq` / `last_seq`.
   - **Length.** The joined text follows `bounded()`: UTF-8 bytes (`TextEncoder`), cut on a code point boundary, never `string.length` or a grapheme. A held text longer than 64 KiB is already cut and takes nothing more; a later piece that is itself longer than 64 KiB (it carries the marker) is joined without its marker and the result is cut and marked again. Longer than 64 KiB is the only sign that a text was cut.
   - **`delivery`.** A prompt that is still `sent` is read again with `afterSeq` = its `seq` − 1 (the page then starts at the prompt, so the backend computes its delivery over that page and its look-ahead) when `last_seq` moved since the prompt was last settled, and the same prompt is read again at most once a second (a read that has to wait is scheduled, not dropped); a prompt that a later prompt of another turn follows (the backend's search for it ends at that prompt, so the answer may be `agent_responded`, `no_response` or `sent`) is read again until a read has covered that prompt's seq (`checked >= closing seq`), and not after, so a reply, the end of the turn and the next prompt that arrive together still settle the first prompt. Waiting prompts share one timer set to the shortest wait. `checked` records only the held `last_seq` at the moment a re-read request was sent (never a shortcut such as the page's own `last_seq` for a "Load earlier" page, whose `delivery` came from a look-ahead that may not reach the closing prompt); a re-read that fails is tried again after the wait instead of waiting for the next store change. Prompts already settled against the current `last_seq` are skipped before the per-pass cap is applied. Only the answer's `delivery` is used, and only from `sent` to a final value. It is a separate read from the follow, so a prompt followed by more than 1000 events that are no evidence cannot stall the view: the follow reads pages of 500 until caught up and the prompt keeps `sent` (the backend look-ahead is 500 events; this is the backend's limit, not the view's). At most 3 prompts are re-read per pass, and another pass follows at once while more are waiting. Known limit: only an `agent_message` delta, a tool call or a plan counts as evidence, so a turn that only produces a very long `thought` keeps `sent`; the view does not infer `agent_responded` itself.
   - **`tool_call`.** One row per `tool_call_id`, at the position of its first seq. `status` never goes back: ranks are `pending` 0 < `in_progress` 1 < `completed` = `failed` 2 and a new status is taken only when its rank is at least the held one's (the backend writes `pending` for an update without a status), so a final status can still replace another final one. `title`, `tool_kind`, `approval_id` and non-empty `locations` are overwritten only by a new value; `artifacts` are united.
   - **`plan`.** Only the newest plan item is rendered (a plan update replaces the plan); older ones stay in the list for the seq bookkeeping but are not shown.
   - **No duplicates, no gaps.** An item of an `after_seq` page that is not newer than the held `last_seq` is ignored, and a "Load earlier" page holds only events before the held `first_seq`, so no seq appears twice. A result that belongs to an earlier `sessionId` is dropped.
4. `Composer` (props `onSubmit` → `taskPrompt(taskId, text)`, `busy` = `TranscriptPage.turn_running` of the live session, `onStop` → `taskStopTurn(taskId)`, `onPause` → `taskPause(taskId)`, `awaitingApproval` = `TaskView.state === 'awaiting_approval'`): shown only for the `live` session; enabled only when the task is `running` and no turn is running; while `awaitingApproval` only the text input and the send button are disabled, with "Answer the approval above first" — **Stop and the 10 s Pause hint stay available** (the blocked turn is still running, so the user can still cancel it or pause the task); Enter sends `taskPrompt`; while a turn runs, the send button becomes **Stop** → `taskStopTurn`. After Stop, a 10 s timer starts; if `busy` is still true when it fires, the "has not stopped yet" text and the **Pause** button appear (§1); they disappear when `busy` becomes false. The timer lives in the component (no backend change).
5. `ApprovalDock` (props `{ taskId, taskName }` = the selected `TaskView`'s `task_id` and `title`): renders `ApprovalsView taskId={task}` (P4-4: banner and cards) directly above the composer, replacing the main-pane placement; while a card is pending or an error is shown it stays at the bottom of the visible pane, and Approve waits 500 ms after the cards change (P4-4 §14); the composer's input and send button below it are disabled while the task is `awaiting_approval` (step 4; Stop and the Pause hint stay available), so the user answers the card first.

## 6. Tests to write first

P8-6a — `src-tauri/tests/transcript.rs`:

| Test | Expected |
| --- | --- |
| `deltas_merged_per_turn_and_channel` | three agent deltas then one thought delta in turn 1 → two `agent_text` items |
| `prompt_without_agent_output_is_sent` | `prompt_submitted` and nothing else → `delivery: sent` |
| `prompt_with_agent_text_is_responded` | a later delta of the same turn → `agent_responded` |
| `turn_ended_without_output_is_no_response` | `state_changed` ending the turn with a `stop_reason` and no agent event → `no_response` |
| `tool_output_only_as_reference` | `tool_call` with a `raw_io` reference → one `ArtifactLink { sha256, bytes }`; the item contains none of the artifact's bytes and no path |
| `artifact_preview_requires_reference` | a `sha256` not referenced by that session (also: referenced only by another session) → `artifact_not_found` |
| `artifact_preview_contained` | an event whose `raw_io.path` is `../outside.txt` (hand-built), and one whose stored file was replaced by a link pointing outside the root → `artifact_not_found`, nothing read |
| `session_filter_uses_index` (unit test in `crates/agentdock-store/src/read.rs`, not in `tests/transcript.rs`) | `EXPLAIN QUERY PLAN` of `session_events_after` and `session_events_before` names `events_session` and has no `TEMP B-TREE` (no sort outside the index) |
| `emitter_coalesces` | 400 appends about 1 ms apart → the last head is emitted, consecutive emits are at least 100 ms apart (5 ms tolerance) with growing `head_seq`, and at most `elapsed / 100 ms + 2` emits; precondition: the appends span at least 3 windows. `emitter_lagged_emits_once_and_resubscribes`: `Lagged` → one emit, then still subscribed |
| `single_primary_session_is_live` | a task with only its first session (role `primary`, state `idle`) → one entry, `live: true` |
| `task_sessions_after_repair_relaunch` | a `primary` session closed `superseded` and a `repair` session that supersedes it, plus a `review` session → all three listed in creation order (`rowid`), only the repair one `live`; `transcript_page` of the old session still returns its items |
| `page_before_returns_earlier` | 1 200 events: no cursor → the last 500, `has_earlier`; `before_seq = first_seq` → the 500 before; the first page has `has_earlier = false` |
| `both_cursors_refused` | `after_seq` and `before_seq` together → `bad_cursor` |

Orchestrator (in `task_flow.rs` or a new `stop_turn.rs`): `stop_turn_cancels_turn_only` (mock `slow`: `stop_turn` → turn ends `cancelled`, task still `running`, no `task.state_changed` written); `stop_turn_without_turn_refused`.

P8-6b — `TaskSessionTabs.test.tsx` (fixture `single`): the only `primary` session is selected, labelled "Implementation", and the composer and Stop area render for it; (fixture `sessions`): the live repair session is selected by default; `SessionConfigBadge` renders for the selected session; selecting the replaced implementation session shows its transcript and hides the composer and Stop; a new live session in a refetch moves the selection. `TranscriptView.test.tsx`: every `TRANSCRIPT_ITEM_KINDS` and `DELIVERIES` value from the fixture renders as text; "Load earlier" sends `beforeSeq` = the page's `first_seq`; an agent text containing `<img src=x onerror=…>` renders literally; "Show" calls `artifact_preview` once with the session id and the `sha256`. `Composer` / `ApprovalDock` tests: Stop shown only while `turn_running`; send disabled while a turn runs; `stop_hint_after_10s` (fake timers: Stop pressed, `busy` still true after 10 s → the "has not stopped yet" text and a Pause button that calls `task_pause` once; `busy` false before 10 s → no hint); `composer_disabled_while_awaiting_approval` (task state `awaiting_approval` with `turn_running` → input and send disabled with the "Answer the approval above first" text, while the Stop button is enabled and calls `task_stop_turn` once, and with fake timers the Pause hint still appears 10 s after Stop and calls `task_pause` once); the dock renders the fixture approval above the composer, and `ApprovalsView` appears exactly once on the page.

## 7. Acceptance commands and expected results

```bash
cargo test -p agentdock-desktop --test transcript                  # 13 pass
cargo test -p agentdock-store                                      # session_events_after tests pass
cargo test -p agentdock-orchestrator stop_turn                     # 2 pass
cargo test -p agentdock-desktop --test command_registration        # task_sessions, transcript_page, artifact_preview, task_stop_turn
cargo clippy --workspace --all-targets -- -D warnings
npm run typecheck && npm test && npm run build
```

Manual (owner, P9-2b steps 6–7): with Claude Code and with Codex, send a prompt, watch the reply stream in, see the prompt change to "Agent responded" only when the reply starts, press Stop during a long turn, and confirm the task stays `running`.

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
- Making Stop pause or cancel the task, or kill the agent process (Stop is `session/cancel` only; ending the process tree is Pause / Cancel).
- Starting P8-6a PR 2 work (`task_stop_turn`) in PR 1: it edits P8-3a's files and loses the early start.
- Defining `StoreChanged` a second time when P8-2 is picked up (P8-2 now uses this packet's).
- Rendering agent text as HTML or markdown.

## 12. Reviewer checklist

- [ ] Does `delivery` depend only on agent events of the same turn?
- [ ] Is raw tool output only fetched on demand, through an id found in the events?
- [ ] Does Stop cancel only the turn, and does the UI offer Pause when the turn has not ended 10 s after Stop?
- [ ] While the task is `awaiting_approval`, are only the input and send button disabled, with Stop and the Pause hint still usable?
- [ ] Can the UI find every session of a task (including the one a repair relaunch replaced), and is only the live one writable?
- [ ] Is the approval card shown above the composer without changes to `ApprovalCard`?
- [ ] Is the store-changed code written once (here), with P8-2's note matching it?
