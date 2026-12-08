# P1-4: App data in `%LOCALAPPDATA%` instead of Roaming, with detection of the old folder and a user-confirmed copy

> **繁中摘要**：擁有者 2026-12-08 決定：App 資料（SQLite、artifacts、各種設定 JSON、預設 worktree 目錄）改放 Local（Windows 的 `%LOCALAPPDATA%\dev.agentdock.desktop`），不放 Roaming（`%APPDATA%`）。目前決定路徑的程式只有兩處：`src-tauri/src/lib.rs` 第 57 行（`start()` 把 `app_data_dir()` 交給 `bootstrap`）與 `src-tauri/src/commands.rs` 第 104 行（`adapter_file_path` 的 `adapters.json`）；`bootstrap.rs` 第 20–34 行的檔名常數都相對於這個目錄。本包把兩處改成同一個函式 `resolve_data_dirs()`（用 `app_local_data_dir()`）。舊資料：啟動時若新位置沒有 `agentdock.sqlite3`、而舊的 Roaming 位置有，**不自動搬、不自動刪**，啟動畫面顯示新狀態 `legacy_data`，讓使用者選「複製舊資料並重新啟動」或「用空白資料開始」；選擇寫成新位置的 `legacy-data.json`，之後不再詢問。複製時不搬 `worktrees/`（Git 的 worktree 連結是絕對路徑，既有 task 繼續用舊路徑）也不搬 `git-empty-hooks/` 與單一實例鎖；舊資料夾一律保留，畫面告訴使用者它在哪裡、確認沒問題後可自行刪除。Linux／macOS 上兩個路徑相同，不會詢問。同 PR 更新 `docs/release/known-limitations.md`、`docs/dev/release-process.md`、`docs/release/v0.1.0-alpha.md` 的路徑描述。模型等級：一般模型實作＋強模型審查。

Issues: #4, #51 | Gate (#51): G1 (install, start, close, reopen) | Model tier: **S/R**

Line numbers refer to main `30ea8a1` (2026-12-08).

## 1. Goal and non-goals

Goals:

- **One resolver.** Every place that decides the app data directory calls `resolve_data_dirs(app)`, which returns `app.path().app_local_data_dir()` as the data directory and, only when it differs, `app.path().app_data_dir()` as the legacy directory. Known call sites (search-driven, CONVENTIONS §0 rule 6): `rg -n "app_data_dir|app_local_data_dir|app_config_dir|app_cache_dir" src-tauri src` → `src-tauri/src/lib.rs` 57 (`start()`), `src-tauri/src/commands.rs` 104 (`adapter_file_path`), and the doc comment `src-tauri/src/bootstrap.rs` 41. Everything else derives from `Ready.data_dir` or `BootstrapInput.data_dir` (`bootstrap.rs` 20–34: `agentdock.sqlite3`, `artifacts`, `worktrees`, `workspace-trust.json`, `checks.json`, `trust-rules.json`, `policy.json`; `src-tauri/src/commands/environment.rs` 16 and `src-tauri/src/commands/changes.rs` 32 build on it).
- **Paths** (Tauri 2 `PathResolver`: `app_local_data_dir` = `{FOLDERID_LocalAppData}/<identifier>` on Windows, `app_data_dir` = `{FOLDERID_RoamingAppData}/<identifier>`; on Linux both are `$XDG_DATA_HOME/<identifier>`, on macOS both `~/Library/Application Support/<identifier>`; source: https://docs.rs/tauri/2.13.0/tauri/path/struct.PathResolver.html). The identifier stays `dev.agentdock.desktop` (`src-tauri/tauri.conf.json` line 5; README open question 7).
- **Legacy detection at startup** (before `bootstrap`, so nothing opens the old database): legacy dir exists and contains `agentdock.sqlite3`, the new dir has no `agentdock.sqlite3`, and the new dir has no `legacy-data.json` → `StartupStatus::LegacyData { legacy_dir, data_dir }`; bootstrap does not run and every other command keeps answering "not ready" (`AppState::ready`).
- **The way out** (CONVENTIONS §0 rule 10 (c)): `StartupBanner` shows, for `legacy_data`, both paths and two buttons. "Copy old data and restart" → `legacy_data_copy` → copy (step 4), write `legacy-data.json {decision: "copied"}`, `app.restart()`. "Start with empty data" → `legacy_data_skip` → write `legacy-data.json {decision: "skipped"}`, `app.restart()`. A copy failure leaves the new dir without a database, shows the error and both buttons again. Closing the app instead of choosing shows the same banner on the next start.
- **Never destructive**: nothing under the legacy dir is written, moved or deleted. After a copy the banner of the next start (once) and the About/settings text say where the old folder is and that the user may delete it after checking the new one.
- Docs: `docs/release/known-limitations.md` 16–17, `docs/dev/release-process.md` 36 and `docs/release/v0.1.0-alpha.md` 42 describe the Local path and the one-time choice.

Non-goals: moving existing task worktrees (their absolute paths are in `tasks.worktree_path` and in each repository's `.git/worktrees/*/gitdir`; moving them breaks Git); a portable mode; changing the identifier; migrating WebView2 data (it is already under `app_local_data_dir`, `EBWebView`); deleting the old folder (always the user's job).

## 2. Prerequisites and parallel work

- Prerequisites: P3-7 (`start()`, `bootstrap`, `AppState`, `StartupStatus`, `StartupBanner`), P1-2 (command registration and capability).
- Parallel: P2-9, P3-11, P5-5 (different files; `src-tauri/src/lib.rs` and `src-tauri/src/commands.rs` conflicts are adjacent-line only).
- Dependant: P9-2b (the walkthrough checks the path on a clean Windows account).

## 3. Files

New:

- `src-tauri/src/data_dir.rs` (`DataDirs`, `resolve_data_dirs`, `legacy_state`, `copy_legacy`; `LEGACY_MARKER = "legacy-data.json"`)
- `src-tauri/src/commands/legacy_data.rs` (`legacy_data_copy`, `legacy_data_skip`)
- `src-tauri/tests/legacy_data.rs`
- `src-tauri/tests/fixtures/ipc/startup_states.json` (`{ "states": [<every StartupStatus tag>], "legacy_error_codes": [<every LegacyDataError code>] }`; Rust test `startup_states_match_fixture` in `src-tauri/src/state.rs` (exhaustive `match`) and the TS test in `src/components/StartupBanner.test.tsx`; CONVENTIONS §0 rule 10 (a))

Modified:

- `src-tauri/src/lib.rs` (57: `start()` calls `resolve_data_dirs` and `legacy_state` before `bootstrap`; `generate_handler!` gains the two commands), `src-tauri/src/commands.rs` (104: `adapter_file_path` uses `resolve_data_dirs`; `pub mod legacy_data;`), `src-tauri/src/bootstrap.rs` (41 doc comment), `src-tauri/src/state.rs` (`StartupStatus::LegacyData`, adds a variant to P3-7's enum; `AppState` can hold the legacy state without `Ready`), `src-tauri/build.rs`, `src-tauri/capabilities/default.json` (`allow-legacy-data-copy`, `allow-legacy-data-skip`), `src-tauri/tests/command_registration.rs` (`COMMANDS`), `src/ipc/startup.ts` (the `legacy_data` member of `StartupStatus`, `legacyDataCopy`, `legacyDataSkip`), `src/components/StartupBanner.tsx`, `src/components/StartupBanner.test.tsx`, `src/i18n/messages.ts`.
- `docs/release/known-limitations.md`, `docs/dev/release-process.md`, `docs/release/v0.1.0-alpha.md`.
- Ripple: `rg -n "StartupStatus::|state: 'failed'|'starting'|'ready'" src-tauri src` (every exhaustive `match` and every TS switch over the startup state gets `legacy_data`; known: `src-tauri/src/state.rs` 102 `status`, `src/ipc/startup.ts` 6–46, `src/components/StartupBanner.tsx`).

Modified (manifest, the `+` entry below, §9): `src-tauri/Cargo.toml`.

Crate deps used: src-tauri: serde, serde_json, tauri, +thiserror

## 4. Public types and signatures

```rust
// src-tauri/src/data_dir.rs
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataDirs { pub data_dir: std::path::PathBuf, pub legacy_dir: Option<std::path::PathBuf> /* None when equal */ }
pub fn resolve_data_dirs(app: &tauri::AppHandle) -> Result<DataDirs, IpcError>;
/// Pure over the file system state; never writes.
pub fn legacy_state(dirs: &DataDirs) -> LegacyState;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LegacyState { None, Pending { legacy_dir: std::path::PathBuf } }
#[derive(Debug, thiserror::Error)]
pub enum LegacyDataError {
    #[error("there is no old data to copy")] NothingToCopy,
    #[error("the new folder already has a database")] TargetHasDatabase,
    #[error("copying failed: {0}")] Io(String),   // io::ErrorKind name only, never a path or file content
}
/// Copies into `<data_dir>/.legacy-import/`, then renames each top-level entry into place, the database files last.
/// Skips `worktrees`, `git-empty-hooks` and the single-instance lock. Reads the legacy dir only.
pub fn copy_legacy(dirs: &DataDirs) -> Result<(), LegacyDataError>;

// src-tauri/src/state.rs — StartupStatus gains (adds a variant to P3-7's enum):
//     LegacyData { legacy_dir: String, data_dir: String },
```

```ts
// src/ipc/startup.ts — the TS mirror of P3-7's StartupStatus gains (adds a member to P3-7's union):
//   | { state: 'legacy_data'; legacy_dir: string; data_dir: string }
export async function legacyDataCopy(): Promise<void>;   // resolves just before the app restarts
export async function legacyDataSkip(): Promise<void>;
```

## 5. Implementation steps

1. Write the §6 tests.
2. `resolve_data_dirs`: both resolver calls; `legacy_dir = Some(roaming)` only when the two paths differ after canonicalization of their existing prefix (on Linux and macOS they are equal → `None`).
3. `start()`: resolve; `legacy_state`; `Pending` → `AppState` stores `StartupStatus::LegacyData` and emits `startup-status`; nothing else runs (no bootstrap, no expiry loop). `None` → unchanged path into `bootstrap` with the Local dir.
4. `copy_legacy`: refuse when the new dir has `agentdock.sqlite3` (`TargetHasDatabase`); remove a leftover `<data_dir>/.legacy-import/` (AgentDock's own staging dir, never the legacy dir); copy every entry of the legacy dir except `worktrees`, `git-empty-hooks` and the lock file into staging (files byte for byte, directories recursively, no symlink following: a link is skipped and listed in the log); rename each staged entry into `<data_dir>` — JSON files and `artifacts` first, then `agentdock.sqlite3-wal`, `agentdock.sqlite3-shm` (if present) and `agentdock.sqlite3` last, so an interrupted copy leaves no database and the prompt returns; write `legacy-data.json` (`{ "decision": "copied", "legacy_dir": "...", "decided_at": "<RFC 3339>" }`, atomic temp + rename).
5. Commands: both refuse unless the current status is `LegacyData`; on success they call `app.restart()` after returning `Ok` to the frontend (spawned with a short delay so the response is delivered).
6. `StartupBanner`: `legacy_data` text (en + zh-TW): "AgentDock now keeps its data in <data_dir>. Data from an earlier version was found in <legacy_dir>." Buttons as §1; a progress text while copying; errors by code. After a `copied` start, a one-time info line names the old folder ("You can delete it after checking that your tasks are here").
7. Docs: replace the Roaming wording with the Local path, the one-time choice and the fact that old worktrees stay where they were.

## 6. Tests to write first

`src-tauri/tests/legacy_data.rs` (temp dirs, no Tauri runtime; `DataDirs` built directly):

| Test | Expected |
| --- | --- |
| `same_dirs_never_pending` | `legacy_dir: None` → `LegacyState::None` |
| `pending_only_when_old_db_and_no_new_db` | old has DB, new empty → `Pending`; new has DB → `None`; new has `legacy-data.json` → `None`; old has no DB → `None` |
| `copy_moves_db_last_and_skips_worktrees` | old has DB, `-wal`, `policy.json`, `artifacts/a`, `worktrees/t1/x`, `git-empty-hooks/` → new has all but `worktrees` and `git-empty-hooks`; marker `copied`; old dir byte-identical before and after (hash every file) |
| `copy_refuses_when_target_has_db` | → `TargetHasDatabase`, nothing written |
| `interrupted_copy_leaves_no_db` | fault injected after the JSON renames → new dir has no `agentdock.sqlite3`; `legacy_state` is `Pending` again; a second `copy_legacy` succeeds |
| `skip_writes_marker_only` | the skip path writes only `legacy-data.json{skipped}` |

`src-tauri/src/state.rs` unit test `startup_states_match_fixture`. `src/components/StartupBanner.test.tsx`: `legacy_data` renders both paths as text and both buttons; each button calls its command once; every `legacy_error_codes` value has a message.

## 7. Acceptance commands and expected results

```bash
cargo test -p agentdock-desktop --test legacy_data             # 6 pass
cargo test -p agentdock-desktop --test command_registration    # legacy_data_copy, legacy_data_skip registered
cargo clippy --workspace --all-targets -- -D warnings
npm run typecheck && npm test
```

Windows-only (CI): `legacy_data` runs in `rust-windows` with real `%LOCALAPPDATA%`-style temp paths containing spaces and non-ASCII characters.

Manual (owner, Windows, P9-2b step 1): with an existing Roaming install, start the new build → banner; copy → restart → tasks and adapters present; the old folder still exists; start again → no banner.

## 8. Spec references and porting sources

- Tauri 2 `PathResolver` (`app_data_dir`, `app_local_data_dir`, `appDirectoriesOverride`): https://docs.rs/tauri/2.13.0/tauri/path/struct.PathResolver.html (checked 2026-12-08).
- `docs/release/known-limitations.md` 16–17 (the open decision this packet closes), README open question 7 (identifier).
- No porting source.

## 9. Dependencies

`thiserror` for `src-tauri` (already in `Cargo.lock` at the version the other crates use; CONVENTIONS §0 rule 2 (b), no new package). No other dependency.

## 10. Model tier

Standard model implements; strong model reviews (file moves on the user's machine, crash in the middle of a copy).

## 11. Common mistakes and pitfalls

- Opening the old database "just to check": it can start recovery and write events into the old store.
- Copying `worktrees/`: Git worktree links are absolute; the copied directories would be orphans and the originals would still be used.
- Deleting or renaming anything in Roaming.
- Comparing the two paths as raw strings on Linux (they are equal; never prompt there).
- Calling `app.restart()` before the command response is sent (the UI never learns the copy succeeded).
- Writing the marker before the database rename (a crash would then hide the prompt with no database copied).

## 12. Reviewer checklist

- [ ] Is every call site of the data directory going through `resolve_data_dirs` (re-run the §1 search)?
- [ ] Is the legacy dir only ever read?
- [ ] Is the database renamed last and the marker written after it?
- [ ] Are `worktrees` and `git-empty-hooks` skipped?
- [ ] Does `legacy_data` offer both exits and come back after closing the app without choosing?
- [ ] Are the three release documents updated?
