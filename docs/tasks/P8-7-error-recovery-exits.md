# P8-7: Error recovery exits (beta): every error the task workspace can show names what to do next

> **繁中摘要**：**beta 階段**，不擋 v0.1.0-alpha。alpha 各包已經為每個暫停狀態寫了出口（CONVENTIONS §0 rule 10 (c)，例如 P8-3 §5 step 11 的表），但使用者在真實使用中還會碰到很多「只有錯誤代碼」的情況：task `failed` 的 `Failure.code`（`preparation_failed`、`repair_limit`、`operation_failed`、`worktree_symlink_not_permitted` …）、IPC 錯誤（`checks_invalid`、`adapter_forbidden_mode`、`permission_mode_unavailable`、`trust_store_unavailable`、`not_repo_root` …）、session 意外結束、GitHub CLI 不可用。本包建立一張**錯誤出口表**：每個代碼對應一句說明（en＋zh-TW）與一個動作（開設定畫面、重試、重新測試 adapter、開啟資料夾位置、複製診斷資訊），由一個元件 `ErrorExit` 統一顯示；並加一個測試確保每個 IPC 錯誤代碼與 failure code 都在表裡（新增代碼卻沒寫出口會讓測試失敗）。「複製診斷資訊」只包含版本、代碼、時間與事件 id，不含路徑內容、環境變數或任何秘密。模型等級：一般模型實作＋強模型審查。

Issues: #15, #2 | Gate (#51): none (beta) | Model tier: **S/R**

Line numbers refer to main `30ea8a1` (2026-12-08).

## 1. Goal and non-goals

Goals:

- **One table** `ERROR_EXITS` in `src/lib/errorExits.ts`: key = an IPC error code or a task `Failure.code`, value = message key and one `ExitAction`: `open_adapter_settings` (P3-11), `open_check_settings` (P6-4), `open_project_settings` (P2-9b), `retry_task` (P8-3a `task_retry`, T47), `resume_task` (T44), `retest_adapter`, `copy_diagnostics`, `none_contact` (text only, with the reason).
- **Completeness test**: the union of every `*_ERROR_CODES` array the IPC modules export (`src/ipc/*.ts`, each mirrored from its Rust enum by an IPC fixture) and the failure codes the orchestrator writes (`rg -n "Failure \{ code: \"" crates/agentdock-orchestrator`, collected into `src-tauri/tests/fixtures/ipc/failure_codes.json` by a Rust test with the same list the code uses) equals the keys of `ERROR_EXITS`.
- **`ErrorExit` component**: used by `TaskActions` / the task header for a `failed` task (shows `Failure.code` and message and the action), and by the forms of P2-9b, P3-11, P6-4, P8-5 instead of their ad-hoc error text.
- **Diagnostics**: `diagnostics_snapshot()` command returns app version, OS version, the startup status, the last 20 error codes with timestamps and event ids from this run (kept in memory), and nothing else; "Copy diagnostics" puts it on the clipboard as text.

Non-goals: automatic retries; sending diagnostics anywhere; new pause states (they belong to the packet that writes them); localizing agent-provided error text.

## 2. Prerequisites and parallel work

- Prerequisites: P8-5b (task workspace, commit dialog codes), P8-6b (transcript and composer codes), P6-4 (`CheckSettings`).
- Parallel: any beta packet. Runs after the alpha release.

## 3. Files

New:

- `src/lib/errorExits.ts`, `src/lib/errorExits.test.ts` (`ERROR_EXITS`, `ExitAction`, completeness test)
- `src/components/ErrorExit.tsx`, `src/components/ErrorExit.test.tsx`
- `src-tauri/src/commands/diagnostics.rs` (`diagnostics_snapshot`), `src-tauri/tests/fixtures/ipc/failure_codes.json`

Modified: `src/components/TaskActions.tsx` (created by P8-3a), `src/components/CreateTaskForm.tsx` and `src/components/CommitDialog.tsx` (created by P8-5), `src/components/AddProjectForm.tsx` (created by P2-9b), `src/components/AdapterSettings.tsx` (created by P3-11), `src/components/CheckSettings.tsx` (created by P6-4), the registration of `diagnostics_snapshot` (CONVENTIONS §0 rule 8): `src-tauri/src/commands.rs`, `src-tauri/src/lib.rs`, `src-tauri/build.rs`, `src-tauri/capabilities/default.json`, `src-tauri/tests/command_registration.rs`; `src/i18n/messages.ts`.

Crate deps used: src-tauri: serde, serde_json, tauri

## 4. Public types and signatures

```ts
// src/lib/errorExits.ts
export const EXIT_ACTIONS = ['open_adapter_settings', 'open_check_settings', 'open_project_settings', 'retry_task',
  'resume_task', 'retest_adapter', 'copy_diagnostics', 'none_contact'] as const;   // UI-only
export type ExitAction = typeof EXIT_ACTIONS[number];
export const ERROR_EXITS: Readonly<Record<string, { message: string; action: ExitAction }>>;
```

```rust
// src-tauri/src/commands/diagnostics.rs
#[derive(Debug, Clone, serde::Serialize)]
pub struct DiagnosticsSnapshot { pub app_version: String, pub os: String, pub startup: String,
    pub recent_errors: Vec<RecentError> }
#[derive(Debug, Clone, serde::Serialize)]
pub struct RecentError { pub code: String, pub at: String, pub event_id: Option<String> }
#[tauri::command] pub fn diagnostics_snapshot(state: tauri::State<'_, AppState>) -> DiagnosticsSnapshot;
```

## 5. Implementation steps

1. Write the §6 tests.
2. Collect the codes (search on the current main): `rg -n "ERROR_CODES = " src/ipc` and `rg -n "Failure \{ code: \"" crates`; fill `failure_codes.json` from a Rust test that lists the orchestrator's failure codes through one `const` slice the code also uses.
3. Write `ERROR_EXITS` with en + zh-TW messages; pick one action per code; a code with no sensible action gets `none_contact` and says why.
4. `ErrorExit` component; replace the ad-hoc error texts in the listed components.
5. `diagnostics_snapshot` with an in-memory ring buffer of the last 20 IPC error codes (filled in the shared IPC error mapping).

## 6. Tests to write first

`src/lib/errorExits.test.ts`: `every_code_has_an_exit` (the union of every exported `*_ERROR_CODES` array and `failure_codes.json` equals the table keys, both ways); `every_message_localized` (en and zh-TW non-empty). `ErrorExit.test.tsx`: each action renders its button. Rust: `diagnostics_has_no_paths_or_env` (snapshot JSON contains no `\\`, `/home`, `C:` or environment variable names).

## 7. Acceptance commands and expected results

```bash
npm run typecheck && npm test
cargo test -p agentdock-desktop diagnostics
cargo test -p agentdock-desktop --test command_registration
```

## 8. Spec references and porting sources

- CONVENTIONS §0 rule 10 (c) (exits), P8-3 §5 step 11, P4-3 §5A; README "Not yet covered" (cancel / close / recovery races).
- No porting source.

## 9. Dependencies

None new. No Tauri plugin is added: there is no opener in the app (P1-2's capability forbids `opener:`), so a "show the folder" exit (`reveal_path`) is not in this packet (review round 4); if it is wanted later it is a custom command that takes a backend-issued id, never a path, and starts `explorer.exe /select,` without a shell.

## 10. Model tier

Standard model implements; strong model reviews (no secret in diagnostics, completeness).

## 11. Common mistakes and pitfalls

- Hand-typing the list of codes in the test instead of reading the exported arrays and the fixture.
- Including paths, environment variables or agent text in diagnostics.
- Adding a retry that repeats a non-repeatable operation (push, PR): retries go only through T47 / T44.

## 12. Reviewer checklist

- [ ] Does the completeness test fail when a new code is added without an exit?
- [ ] Is the diagnostics snapshot free of paths, environment and secrets?
- [ ] Does every action go through an existing, user-confirmed command?
