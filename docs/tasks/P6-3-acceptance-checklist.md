# P6-3: Acceptance checklist per task (JSON, items start failing, only the user or AgentDock checks flip them)

> **繁中摘要**：一個 PR。每個 task 可以有一份驗收清單（`AcceptanceChecklist` JSON，最多 64 項），由**使用者**在 task 的 `queued`／`preparing`／`running` 期間於 inspector 定義；每一項預設 `failing`，可標註驗證方式（`check`：對應某個 P6-1 check 名稱；`manual`：人工確認）。alpha 只做格式與規則：使用者手動把項目翻成 `passed`（需逐項確認，記錄 `user_confirmed_at`），或翻回 `failing`；agent 沒有任何寫入管道（`claimed` 狀態保留給 V1 的 agent 回報管道）；清單不從 repo 讀（agent 能改 repo）。「依 check 結果自動翻轉」與其他自動驗證留到 V1（契約 P2-8c 已允許，V1 不用再改契約）。本包提供 `unverified()`；P8-3b 在進入 PR（T28）或不開 PR 結案（T29）前呼叫它，若仍有未通過項目，後端要求使用者明確勾選「仍有未通過項目，照樣繼續」才放行，後端在寫入 T28／T29 的同一個交易內，比對使用者確認的項目與當下的未通過清單，不符就要求重新確認，相符才把確認寫進 T28／T29 事件的 `acceptance_ack`（P2-8c；本包不依賴 P8-3，避免拉長關鍵路徑）。模型等級：一般模型實作＋強模型審查。

Issues: #10, #47 (definition of done) | Gate (#51): G6 (agents cannot self-report PASS) | Model tier: **S/R**

Line numbers refer to main `3584f3a` unless a line names another commit (README "Status" line). Lines first checked at `bc75159` lie in files that did not change between `bc75159` and `3584f3a`, so they are the same at `3584f3a`.

## 1. Goal and non-goals

Goals:

- `AcceptanceService` (orchestrator): `define`, `confirm_item`, `reset_item`, all actor `user`, all written as `task.acceptance_recorded` (P2-8c) after validating against the previous checklist (the same rules the contract enforces, checked before writing so the user gets a clear error).
- Definition input (in the `AcceptanceChecklist` inspector panel; there is no task create form yet): either lines of text (one item per line, `manual`) or pasted JSON of `AcceptanceChecklist` with every item `failing`. `check` verification must name a check of the task's project in `checks.json` (P6-1a) at definition time; a renamed check later shows "check not configured" (the item still needs a manual confirm in alpha).
- Projection: `tasks.acceptance_json` (latest checklist), so the UI and the T28 guard read it without replaying events.
- UI `AcceptanceChecklist` in the task inspector: each item with status text (`Not yet verified` / `Agent says done (not verified)` / `Verified by you on <time>`), verification kind, and buttons "Mark verified" (confirm dialog shows the item text) and "Mark not verified"; while the task is `queued`, `preparing` or `running`, a "Define checklist" editor (lines or JSON) that calls `acceptanceDefine`.
- `unverified(task)` and `unverified_in(tx)` (the same, inside a caller's `Store::transact`) for the T28/T29 guard that P8-3b implements: `review_proceed_to_pr(task, acknowledged_ids)` compares the ids the user acknowledged with the current list inside the transaction that writes T28 / T29; a mismatch returns `TaskError::UnverifiedItems { ids: current }` and the dialog is shown again; a match records the ids as `acceptance_ack` on the T28/T29 event (P2-8c). This packet does not touch P8-3's files.

Non-goals: flipping items from check results (V1; contract row "`orchestrator` with `check_id`" exists but alpha writes none); any agent channel, including parsing agent text for "done" (`claimed` has no writer in alpha); reading a checklist from the repository or worktree; templates per project; a contract condition on T28 (the guard is backend policy on the user's command; T28 is user-only after P2-8c).

## 2. Prerequisites and parallel work

- Prerequisites: P2-8c (event and `$defs`), P6-1a (`CheckFile::for_project`, names), P3-7.
- Parallel: P3-9, P3-10, P4-5, P4-6, P5-4, P6-1b, P7-*.
- Dependant: P8-3b (the T28/T29 guard calls `unverified()`).

## 3. Files

- New: `crates/agentdock-orchestrator/src/acceptance.rs`, `crates/agentdock-orchestrator/tests/acceptance_flow.rs`, `crates/agentdock-store/src/migrations/000N_task_acceptance.sql` (next free number when it merges), `src-tauri/src/commands/acceptance.rs`, `src/ipc/acceptance.ts`, `src/components/AcceptanceChecklist.tsx`, `src/components/AcceptanceChecklist.test.tsx`, `src-tauri/tests/fixtures/ipc/acceptance_view.json` (`{ "checklist": <an AcceptanceChecklist with one item of each status and both verification kinds>, "error_codes": [<every AcceptanceError IPC code>] }`; Rust tests `acceptance_view_matches_fixture` and `acceptance_error_codes_match_fixture` in `commands/acceptance.rs`, the TS test in `AcceptanceChecklist.test.tsx`; CONVENTIONS §0 rule 10 (a)).
- Modified: `crates/agentdock-store/src/lib.rs` (`MIGRATIONS`, line 93 on main `3584f3a`, gains the migration), `crates/agentdock-store/src/projector/apply.rs` (move `task.acceptance_recorded` out of the "no projection row" arm P2-8c put it in: → `tasks.acceptance_json`), `crates/agentdock-store/src/projector/mod.rs` (`TaskRow` (line 87), `TASK_COLUMNS` and `task_row` (lines 169–186) gain `acceptance_json`; `Store::task` / `tasks` read it), `crates/agentdock-orchestrator/src/lib.rs`, `src-tauri/src/state.rs` (created by P3-7, a prerequisite; `Ready` gets `acceptance: Arc<AcceptanceService>`), the registration of the commands `acceptance_define`, `acceptance_confirm` and `acceptance_reset` in `commands/acceptance.rs` (the three wrappers of §4 in `acceptance.ts`; CONVENTIONS §0 rule 8): `src-tauri/src/commands.rs` (module root, `pub mod acceptance;`), `src-tauri/src/lib.rs` (`generate_handler!`), `src-tauri/build.rs` (AppManifest), `src-tauri/capabilities/default.json` (`allow-acceptance-define`, `allow-acceptance-confirm`, `allow-acceptance-reset`), `src-tauri/tests/command_registration.rs` (new if no earlier packet created it, README "Shared files"); `src/i18n/messages.ts`; `src/ipc/contract.ts` and `src/ipc/contract.test.ts` (CONVENTIONS §0 rule 10 (a); new if no earlier packet created them, README "Shared files": `ACCEPTANCE_STATUSES` ↔ `/$defs/AcceptanceItem/properties/status` and `VERIFICATION_KINDS` ↔ the `kind` consts of `AcceptanceItem.verification`, both added by P2-8c, P2-8 §4 lines 149–153).
- Ripple (search-driven, CONVENTIONS §0 rule 6: re-run on the current main over `crates`, `src-tauri` and every workspace member before implementing and before opening the PR; update every hit; line numbers known at `bc75159`, orientation only):
  - `TaskRow.acceptance_json` → `rg -n "TaskRow \{|TASK_COLUMNS|FROM tasks" crates src-tauri`: every struct literal and column list (known: `projector/mod.rs` 87, 169, 175, 254, 265; `tests/recovery_kill.rs` 74 only names the type).
  - The migration, if it is the first to land (README "Shared files") → `rg -n "MIGRATIONS\[0\]|user_version|version, 2|pre-v2|supported, 1" crates src-tauri` (known: `crates/agentdock-store/tests/lock_and_migrate.rs` 114–121, 212, 214, 217, 226, 254, 270, 293; `src/projector/lifecycle.rs` 1388, the unit-test helper that builds the schema from `MIGRATIONS[0]` only).

Modified (manifests, the `+` entries below, §9): `crates/agentdock-orchestrator/Cargo.toml`, `src-tauri/Cargo.toml`.

Crate deps used: agentdock-orchestrator: agentdock-core, +agentdock-integrations, agentdock-store, thiserror; agentdock-store: agentdock-core, rusqlite, serde_json; src-tauri: +agentdock-orchestrator, serde, tauri

## 4. Public types and signatures

```rust
// crates/agentdock-orchestrator/src/acceptance.rs
pub use agentdock_core::payload::task::{AcceptanceChecklist, AcceptanceItem, AcceptanceStatus, Verification}; // P2-8c
pub enum ChecklistInput { Lines(String), Json(String) }   // Lines: non-empty lines, each 1..=2000 chars, <= 64
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AcceptanceError {
    #[error("task not found")] NotFound,
    #[error("the checklist can only be defined while the task is queued, preparing or running")] WrongState,
    #[error("invalid checklist: {0}")] Invalid(&'static str),          // bad JSON, too many items, duplicate id, non-failing item
    #[error("check {0:?} is not configured for this project")] UnknownCheck(String),
    #[error("item not found")] NoSuchItem,
    #[error("the item changed since you looked at it")] Stale,          // shown_status differs from the current status
    #[error(transparent)] Store(#[from] agentdock_store::Error),
}
pub struct AcceptanceService { /* Arc<Store>, Arc<CheckFile loader> */ }
impl AcceptanceService {
    /// Item ids for Lines input: "ac_1", "ac_2", … in order.
    pub async fn define(&self, task: &TaskId, input: ChecklistInput) -> Result<AcceptanceChecklist, AcceptanceError>;
    /// failing|claimed → passed, evidence user_confirmed_at = now. `shown_status` = what the UI displayed.
    pub async fn confirm_item(&self, task: &TaskId, item_id: &str, shown_status: AcceptanceStatus) -> Result<(), AcceptanceError>;
    pub async fn reset_item(&self, task: &TaskId, item_id: &str) -> Result<(), AcceptanceError>;   // any → failing
    /// For the T28/T29 guard: ids of items that are not `passed` (empty when there is no checklist).
    pub fn unverified(&self, task: &TaskId) -> Result<Vec<String>, AcceptanceError>;
    /// The same, read through `tx.sql()` inside the caller's `Store::transact` (P8-3b writes T28 / T29 in that transaction).
    pub fn unverified_in(tx: &agentdock_store::Tx<'_>, task: &TaskId) -> Result<Vec<String>, AcceptanceError>;
}
```

```ts
// src/ipc/acceptance.ts — the shape of P2-8c's `AcceptanceChecklist` (P2-8 §4 lines 149–153); enum values come from
// src/ipc/contract.ts (`ACCEPTANCE_STATUSES`, `VERIFICATION_KINDS`), never retyped here
import { type AcceptanceStatus, type VerificationKind } from './contract';
export interface ChecklistItem { item_id: string; description: string;
  verification: { kind: Extract<VerificationKind, 'check'>; check_name: string } | { kind: Extract<VerificationKind, 'manual'> };
  status: AcceptanceStatus; evidence?: { check_id: string } | { user_confirmed_at: string }; }
export interface Checklist { version: 1; items: ChecklistItem[]; }
// IPC-only: authority = the AcceptanceError → code mapping in commands/acceptance.rs; mirrored by acceptance_view.json `error_codes`
export const ACCEPTANCE_ERROR_CODES = [/* exactly the fixture's error_codes */] as const;
export async function acceptanceDefine(taskId: string, input: { lines: string } | { json: string }): Promise<Checklist>;
export async function acceptanceConfirm(taskId: string, itemId: string, shownStatus: AcceptanceStatus): Promise<void>;
export async function acceptanceReset(taskId: string, itemId: string): Promise<void>;
```

## 5. Implementation steps

1. Write the §6 tests.
2. `define`: state check (`queued`, `preparing`, `running`), parse, validate (P2-8c rules: ids `^ac_[a-z0-9_]{1,40}$`, unique, 1..=64 items, all `failing`, no evidence), check names against `CheckFile::for_project`, redact descriptions (P2-7), append `task.acceptance_recorded{change: defined}` (actor `user`).
3. `confirm_item` / `reset_item`: inside one `Store::transact`, re-read `tasks.acceptance_json` through `tx.sql()`, compare `shown_status`, build the full next checklist with exactly one item changed, append `item_changed` (actor `user`). The transaction is the only serialization needed (the store has one writer); this packet does not use P8-3's task locks.
4. Projector: replace `tasks.acceptance_json` with the event's checklist (the event carries the whole list, so replay is trivial).
5. `unverified()` / `unverified_in()` read the projection only (no events). How P8-3b uses it (P8-3 §5 P8-3b step 5): inside the transaction that writes T28 / T29 it compares the current ids with the user's `acknowledged_ids` as a set; different → `Err(TaskError::UnverifiedItems { ids: current })`, no transition, the dialog is shown again (for T29 P8-3b also compares once under the task lock **before** `phase_exit` step 1, so a mismatch has no side effect); equal and non-empty → T28/T29 by `user` carrying `acceptance_ack{unverified_item_ids: ids}`; equal and empty → no `acceptance_ack` (P2-8c requires it exactly when an item is not `passed`, with matching ids).
6. UI: statuses as text; "Mark verified" opens a dialog with the item description (text node) and "I checked this myself"; no bulk "verify all" button; no keyboard shortcut.

**Accepting rules for this packet's writes** (CONVENTIONS §0 rule 10 (b)): `task.acceptance_recorded` — P2-8 §5 line 180 (`defined` only by `user`, every item `failing`, only while the task is `queued` / `preparing` / `running`; `item_changed` changes exactly one item, only along the legal moves listed there), payload shape P2-8 §4. Its effect on the T28 / T29 guard is P2-8 §5 line 179 (`acceptance_ack` equals the non-`passed` items of the latest checklist); P6-3 writes no task transition.

## 6. Tests to write first

`crates/agentdock-orchestrator/tests/acceptance_flow.rs`:

| Test | Expected |
| --- | --- |
| `lines_define_failing_items` | 3 lines → `ac_1..ac_3`, all `failing`, actor `user` |
| `json_with_passed_item_rejected` | `Invalid`, nothing written |
| `unknown_check_name_rejected` | `UnknownCheck("cargo test")` when `checks.json` has no such name |
| `define_after_running_rejected` | task in `review` → `WrongState` |
| `confirm_sets_evidence_and_user` | `passed`, `evidence.user_confirmed_at` set, the other items unchanged |
| `stale_confirm_rejected` | `shown_status: failing` while the item is already `passed` → `Stale` |
| `adapter_cannot_mark_passed` | append `task.acceptance_recorded{item_changed → passed}` with actor `adapter` directly to the store → rejected (P2-8c rule); `AcceptanceService` has no method that takes an agent-originated status |
| `unverified_lists_non_passed` | items `failing`, `passed`, `claimed` → `["ac_1", "ac_3"]`; no checklist → `[]` |
| `unverified_in_sees_uncommitted_change` | inside one `Store::transact`, `item_changed` to `passed` then `unverified_in(tx)` → the item is no longer listed |
| `replay_restores_checklist` | reopen the store → `tasks.acceptance_json` equals the last event's checklist |

`AcceptanceChecklist.test.tsx`: `status_texts`, `confirm_dialog_shows_item_text`, `no_verify_all_button`, `description_rendered_as_text` (`<img onerror>`), `ipc_fixture_matches_types` (the fixture `checklist` renders one row per item; `ACCEPTANCE_ERROR_CODES` equals the fixture's `error_codes` as a set). `status_texts` takes its statuses from `ACCEPTANCE_STATUSES`, so a new schema status fails until it has a text. `contract.test.ts` gains the `ACCEPTANCE_STATUSES` and `VERIFICATION_KINDS` rows.

Command registration (CONVENTIONS §0 rule 8): adds `acceptance_define`, `acceptance_confirm` and `acceptance_reset` to `COMMANDS` in `src-tauri/tests/command_registration.rs`.

## 7. Acceptance commands and expected results

```bash
cargo test -p agentdock-desktop --test command_registration       # every_command_is_registered passes with acceptance_define, acceptance_confirm and acceptance_reset
cargo test -p agentdock-orchestrator --test acceptance_flow -- --test-threads=1   # 10 pass
cargo test -p agentdock-store                                                      # projector + migration (+ lock_and_migrate)
npm test                                                                           # 5 new tests (plus mirrors_equal_schema_enums if P6-3 creates contract.test.ts)
cargo test -p agentdock-desktop acceptance_                                         # acceptance_view_matches_fixture and acceptance_error_codes_match_fixture pass
npm run typecheck                                                                  # passes; the IPC code `unverified_items` is not this packet's: P8-3b owns it (`TaskError::UnverifiedItems` of its review commands, `findings_view.json` `error_codes`, P8-3 §5 P8-3b step 5); P6-3 only provides `unverified()` / `unverified_in()`
python -B -I docs/contracts/validate_fixtures.py
cargo clippy --workspace --all-targets -- -D warnings                              # every test target of every workspace member compiles (§3 ripple hits)
```

Windows-only: none beyond the CONVENTIONS §8 baseline on `windows-latest`.

## 8. Spec references and porting sources

- P2-8c (`task.acceptance_recorded`, `AcceptanceChecklist`, the transition table of item moves), `docs/contracts/attention.md` (no new attention reason; the review wait state already covers it).
- P8-3 §1 "Review", §5 P8-3b step 5 (the commands this packet guards), P6-1 §1 ("agent self-reports are not checks", UX-67).
- Research report line 119 (the owner's untracked file): checklist stored as JSON, items start failing, only checks run by AgentDock or a human flip them, agents only claim.

## 9. Dependencies

None.

Crate dependencies added (`+` in §3 `Crate deps used`): `agentdock-orchestrator` gains `agentdock-integrations` (path) for `CheckFile::for_project` (P6-1a) in `define`; `src-tauri` gains `agentdock-orchestrator` (path) for `Ready.acceptance` (each only if no earlier packet added it, README "Shared files"). P6-1b also adds `agentdock-integrations` to the orchestrator and is in the same wave (8): either may merge first. P6-3 needs only P6-1a's `CheckFile` (wave 5, a §2 prerequisite), not anything of P6-1b, so it compiles on a main with or without P6-1b; the packet that merges second finds the entry in the manifest and keeps one (a conflict on that line is resolved by keeping a single entry).

## 10. Model tier

S/R: plain CRUD over one event type, but it sits on the G6 boundary (who may say "verified"), so a strong model reviews.

## 11. Common mistakes and pitfalls

- Accepting `passed` in `define` "to save clicks": every item starts `failing`.
- Letting the orchestrator flip an item from a check result in alpha: that is V1 and needs the "after the task last entered `verifying`" evidence rule of P2-8c.
- Reading `ACCEPTANCE.json` from the repo: the agent can write it.
- Showing `claimed` as green: it is "Agent says done (not verified)".
- Expecting the guard to live in the frontend: P8-3b's backend command refuses (AGENTS.md: policy belongs in the backend).

## 12. Reviewer checklist

- [ ] Can anything other than a user command write `passed` in alpha?
- [ ] Are new items always `failing`, and is the checklist never read from the repository?
- [ ] Does `item_changed` change exactly one item and carry the full list?
- [ ] Does `unverified()` return every item that is not `passed` (including `claimed`)?
- [ ] Are statuses shown as text, and is `claimed` clearly "not verified"?
- [ ] Were the §3 search commands re-run on the current main and every hit updated, and does `cargo clippy --workspace --all-targets -- -D warnings` pass?
