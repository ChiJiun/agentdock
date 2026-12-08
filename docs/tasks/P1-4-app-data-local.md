# P1-4: App data in `%LOCALAPPDATA%` instead of Roaming, with detection of the old folder and a user-confirmed copy

> **繁中摘要**：擁有者 2026-12-08 決定：App 資料（SQLite、artifacts、各種設定 JSON）改放 Local（Windows 的 `%LOCALAPPDATA%\dev.agentdock.desktop`），不放 Roaming（`%APPDATA%`）。目前決定路徑的程式只有兩處：`src-tauri/src/lib.rs` 第 57 行（`start()` 把 `app_data_dir()` 交給 `bootstrap`）與 `src-tauri/src/commands.rs` 第 104 行（`adapter_file_path` 的 `adapters.json`）；`bootstrap.rs` 第 20–34 行的檔名常數都相對於這個目錄。本包把兩處改成同一個函式 `resolve_data_dirs()`（用 `app_local_data_dir()`）。舊資料：啟動時若新位置沒有 `agentdock.sqlite3`、而舊的 Roaming 位置有，**不自動搬、不自動刪**，啟動畫面顯示新狀態 `legacy_data`，讓使用者選「複製舊資料並重新啟動」或「用空白資料開始」；選擇寫成新位置的 `legacy-data.json`，之後不再詢問。複製時不搬 `worktrees/`（目前是空目錄；task worktree 依 WT-1 在 repo 旁的 `<repo>.worktrees`，不受搬移影響）也不搬 `git-empty-hooks/` 與單一實例鎖；task worktree 本來就不在 App 資料夾（WT-1：`<repo 上層>/<repo 名>.worktrees`），App 資料夾裡的 `worktrees/` 只是 bootstrap 建立、目前沒有程式使用的空目錄。複製前先對舊資料夾的 `agentdock.sqlite3.lock` 取得鎖（只開既有檔、不建立），拿不到就回 `legacy_in_use`（舊版 AgentDock 還開著），請使用者關掉後再按（第 2 輪 review）；中斷後重試會先清掉自己的暫存資料夾再從頭複製。舊資料夾一律保留，畫面告訴使用者它在哪裡、確認沒問題後可自行刪除。Linux／macOS 上兩個路徑相同，不會詢問。同 PR 更新 `docs/release/known-limitations.md`、`docs/dev/release-process.md`、`docs/release/v0.1.0-alpha.md` 的路徑描述。模型等級：一般模型實作＋強模型審查。

Issues: #4, #51 | Gate (#51): G1 (install, start, close, reopen) | Model tier: **S/R**

Line numbers refer to main `30ea8a1` (2026-12-08).

Size (CONVENTIONS §0 rule 5): about 350 changed lines (`data_dir.rs` ~150, commands ~40, `StartupBanner` ~60, tests ~100). One PR.

## 1. Goal and non-goals

Goals:

- **One resolver.** Every place that decides the app data directory calls `resolve_data_dirs(app)`, which returns `app.path().app_local_data_dir()` as the data directory and, only when it differs, `app.path().app_data_dir()` as the legacy directory. Known call sites (search-driven, CONVENTIONS §0 rule 6): `rg -n "app_data_dir|app_local_data_dir|app_config_dir|app_cache_dir" src-tauri src` → `src-tauri/src/lib.rs` 57 (`start()`), `src-tauri/src/commands.rs` 104 (`adapter_file_path`), and the doc comment `src-tauri/src/bootstrap.rs` 41. Everything else derives from `Ready.data_dir` or `BootstrapInput.data_dir` (`bootstrap.rs` 20–34: `agentdock.sqlite3`, `artifacts`, `worktrees` (created empty at `bootstrap.rs` 74; no code uses it: task worktrees live at P5-2's `WorktreeManager::default_root` = `<repo parent>/<repo name>.worktrees`, WT-1, see `src-tauri/src/commands/changes.rs` 205), `workspace-trust.json`, `checks.json`, `trust-rules.json`, `policy.json`; `src-tauri/src/commands/environment.rs` 16 and `src-tauri/src/commands/changes.rs` 32 build on it).
- **Paths** (Tauri 2 `PathResolver`: `app_local_data_dir` = `{FOLDERID_LocalAppData}/<identifier>` on Windows, `app_data_dir` = `{FOLDERID_RoamingAppData}/<identifier>`; on Linux both are `$XDG_DATA_HOME/<identifier>`, on macOS both `~/Library/Application Support/<identifier>`; source: https://docs.rs/tauri/2.13.0/tauri/path/struct.PathResolver.html). The identifier stays `dev.agentdock.desktop` (`src-tauri/tauri.conf.json` line 5; README open question 7).
- **Legacy detection at startup** (before `bootstrap`, so nothing opens the old database): legacy dir exists and contains `agentdock.sqlite3`, the new dir has no `agentdock.sqlite3`, and the new dir has no `legacy-data.json` → `StartupStatus::LegacyData { legacy_dir, data_dir }`; bootstrap does not run and every other command keeps answering "not ready" (`AppState::ready`).
- **The way out** (CONVENTIONS §0 rule 10 (c)): `StartupBanner` shows, for `legacy_data`, both paths and two buttons. "Copy old data and restart" → `legacy_data_copy` → copy (step 4), write `legacy-data.json {decision: "copied"}`, `app.restart()`. "Start with empty data" → `legacy_data_skip` → remove what an earlier failed copy left (`skip_legacy`, step 4b), write `legacy-data.json {decision: "skipped"}`, `app.restart()`. A copy failure leaves the new dir without a database, shows the error and both buttons again. Closing the app instead of choosing shows the same banner on the next start.
- **Never destructive**: nothing under the legacy dir is written, moved or deleted. After a copy the banner of the next start (once) and the About/settings text say where the old folder is and that the user may delete it after checking the new one.
- Docs: `docs/release/known-limitations.md` 16–17, `docs/dev/release-process.md` 36 and `docs/release/v0.1.0-alpha.md` 42 describe the Local path and the one-time choice.

Non-goals: moving existing task worktrees (they are next to each repository, not in the app data dir, so the move does not touch them; their absolute paths are in `tasks.worktree_path` and in each repository's `.git/worktrees/*/gitdir`); removing the unused `worktrees` dir that `bootstrap` creates (a separate cleanup); a portable mode; changing the identifier; migrating WebView2 data (it is already under `app_local_data_dir`, `EBWebView`); deleting the old folder (always the user's job).

## 2. Prerequisites and parallel work

- Prerequisites: P3-7 (`start()`, `bootstrap`, `AppState`, `StartupStatus`, `StartupBanner`), P1-2 (command registration and capability).
- Parallel: P2-9, P3-11, P5-5 (different files; `src-tauri/src/lib.rs` and `src-tauri/src/commands.rs` conflicts are adjacent-line only). P6-2 (open PR #147) also edits `src-tauri/src/state.rs`, `src-tauri/src/bootstrap.rs` (`Ready.checks`), `src-tauri/src/lib.rs` and `src-tauri/src/commands.rs` (command registration), `src-tauri/tests/command_registration.rs` and `src/i18n/messages.ts`; P1-4 starts after #147 is merged and rebases on it (different items of the same files).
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
    #[error("an older AgentDock is still using the old folder")] LegacyInUse,   // IPC `legacy_in_use`
    #[error("copying failed: {0}")] Io(String),   // io::ErrorKind name only, never a path or file content
}
/// Copies into `<data_dir>/.legacy-import/`, then renames each top-level entry into place, the database files last.
/// Holds the legacy store's lock (`agentdock.sqlite3.lock`, opened without create) for the whole copy.
/// Skips `worktrees`, `git-empty-hooks` and the single-instance lock. Reads the legacy dir only.
pub fn copy_legacy(dirs: &DataDirs) -> Result<(), LegacyDataError>;
/// "Start with empty data": removes `<data_dir>/.legacy-import/` and every entry listed in `<data_dir>/.legacy-import.json`
/// (what an interrupted or failed copy already renamed into place), then that list, then writes the `skipped` marker.
/// Touches nothing it did not copy itself; never the legacy dir.
pub fn skip_legacy(dirs: &DataDirs) -> Result<(), LegacyDataError>;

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
4. `copy_legacy`: refuse when the new dir has `agentdock.sqlite3` (`TargetHasDatabase`); take the legacy store's lock: open `<legacy_dir>/agentdock.sqlite3.lock` **read-only without `create`** (the legacy dir is never written; a missing lock file means no AgentDock ever opened that store with a lock, so nothing holds it and the copy goes on without a lock) and `File::try_lock()` (the same std call `agentdock-store/src/open.rs` 62–80 `take_lock` uses, so an older build that still runs holds it); `WouldBlock` → `LegacyInUse`, nothing written; keep the handle until the copy and renames end (an older build started during the copy then fails with `AlreadyOpen` instead of writing the store being copied); remove a leftover `<data_dir>/.legacy-import/` (AgentDock's own staging dir, never the legacy dir); copy every entry of the legacy dir except `worktrees`, `git-empty-hooks` and the lock file into staging (files byte for byte, directories recursively, no symlink following: a link is skipped and listed in the log); rename each staged entry into `<data_dir>`, each name first appended to `<data_dir>/.legacy-import.json` (atomic temp + rename, before the rename it records) — JSON files and `artifacts` first, then `agentdock.sqlite3-wal`, `agentdock.sqlite3-shm` (if present) and `agentdock.sqlite3` last, so an interrupted copy leaves no database and the prompt returns; write `legacy-data.json` (`{ "decision": "copied", "legacy_dir": "...", "decided_at": "<RFC 3339>" }`, atomic temp + rename), then delete `.legacy-import.json`.
4b. `skip_legacy` (review round 4): remove `.legacy-import/` if present; for each name in `.legacy-import.json` (a plain top-level name, never a path; anything else in the list is ignored and logged) remove `<data_dir>/<name>` (file or directory); delete the list; write `legacy-data.json {decision: "skipped"}`. So a failed copy followed by "Start with empty data" does not keep the old `policy.json` Allow rules, `workspace-trust.json` or `adapters.json`.
   Retry after an interruption: the staging dir is AgentDock's own and is removed and rebuilt from scratch; entries already renamed into `<data_dir>` by the interrupted run are JSON files or `artifacts` (never the database, which is last), and the rename of the same staged entry replaces them (`std::fs::rename` over an existing file; for the `artifacts` directory, remove the target dir first, it holds only what the previous run copied because the new dir had no database and so no AgentDock run wrote there).
5. Commands: both refuse unless the current status is `LegacyData`; on success they call `app.restart()` after returning `Ok` to the frontend (spawned with a short delay so the response is delivered).
6. `StartupBanner`: `legacy_data` text (en + zh-TW): "AgentDock now keeps its data in <data_dir>. Data from an earlier version was found in <legacy_dir>." Buttons as §1; a progress text while copying; errors by code (`legacy_in_use`: "Close the other AgentDock window (an older version) and try again.").

   State × UI exit (CONVENTIONS §0 rule 10 (c)):

   | State | What the user sees | Way out |
   | --- | --- | --- |
   | first start with old data (`legacy_data`) | both paths, "Copy old data and restart", "Start with empty data" | either button |
   | copying | progress text, both buttons disabled | waits; the copy ends in restart or in an error row below |
   | copy failed (`Io`) | error text by code, both buttons again; new dir has no database | retry (step 4 retry rule) or "Start with empty data" |
   | old store in use (`LegacyInUse`) | "Close the other AgentDock window…", both buttons | close the old app, then either button |
   | old folder deleted before the click (`NothingToCopy`) | "The old data is no longer there.", only "Start with empty data" | that button |
   | new dir got a database meanwhile (`TargetHasDatabase`) | "The new folder already has data.", only "Start with empty data" (writes the marker; the existing database is kept) | that button |
   | app closed without choosing | the same `legacy_data` banner on the next start | either button | After a `copied` start, a one-time info line names the old folder ("You can delete it after checking that your tasks are here").
7. Docs: replace the Roaming wording with the Local path, the one-time choice and the fact that old worktrees stay where they were.

## 6. Tests to write first

`src-tauri/tests/legacy_data.rs` (temp dirs, no Tauri runtime; `DataDirs` built directly):

| Test | Expected |
| --- | --- |
| `same_dirs_never_pending` | `legacy_dir: None` → `LegacyState::None` |
| `pending_only_when_old_db_and_no_new_db` | old has DB, new empty → `Pending`; new has DB → `None`; new has `legacy-data.json` → `None`; old has no DB → `None` |
| `copy_moves_db_last_and_skips_worktrees` | old has DB, `-wal`, `policy.json`, `artifacts/a`, `worktrees/t1/x`, `git-empty-hooks/` → new has all but `worktrees` and `git-empty-hooks`; marker `copied`; old dir byte-identical before and after (hash every file) |
| `copy_refuses_when_target_has_db` | → `TargetHasDatabase`, nothing written |
| `copy_refuses_when_legacy_locked` | the test holds `try_lock` on `<legacy>/agentdock.sqlite3.lock` (as `Store::open` does) → `LegacyInUse`, new dir unchanged, legacy dir byte-identical; after the test drops the lock the copy succeeds; with no lock file in the legacy dir the copy succeeds and no lock file is created there |
| `interrupted_copy_leaves_no_db` | fault injected after the JSON renames → new dir has no `agentdock.sqlite3`; `legacy_state` is `Pending` again; a second `copy_legacy` succeeds |
| `skip_writes_marker_only` | the skip path writes only `legacy-data.json{skipped}` |
| `skip_after_failed_copy_leaves_no_partial_config` | a copy that fails after renaming `policy.json` and `adapters.json` into the new dir (injected I/O error before the database), then `skip_legacy` → neither file, nor `.legacy-import/` or `.legacy-import.json`, is left in the new dir; marker `skipped`; the legacy dir byte-identical |

`src-tauri/src/state.rs` unit test `startup_states_match_fixture`. `src/components/StartupBanner.test.tsx`: `legacy_data` renders both paths as text and both buttons; each button calls its command once; every `legacy_error_codes` value has a message; `nothing_to_copy` and `target_has_database` show only "Start with empty data".

## 7. Acceptance commands and expected results

```bash
cargo test -p agentdock-desktop --test legacy_data             # 7 pass
cargo test -p agentdock-desktop --test command_registration    # legacy_data_copy, legacy_data_skip registered
cargo clippy --workspace --all-targets -- -D warnings
npm run typecheck && npm test
```

Windows-only (CI): `legacy_data` runs in `rust-windows` with real `%LOCALAPPDATA%`-style temp paths containing spaces and non-ASCII characters.

Manual (owner, Windows, P9-2b step 2): with an existing Roaming install, start the new build → banner; copy → restart → tasks and adapters present; the old folder still exists; start again → no banner.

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
- Copying `worktrees/`: it is unused and empty today, and if a future packet puts worktrees there, Git worktree links are absolute; copied directories would be orphans.
- Creating the lock file in the legacy dir to test it (that writes the legacy dir); open it without `create`.
- Copying while an older AgentDock still has the old store open (WAL not checkpointed; the copy may be inconsistent).
- Deleting or renaming anything in Roaming.
- Comparing the two paths as raw strings on Linux (they are equal; never prompt there).
- Calling `app.restart()` before the command response is sent (the UI never learns the copy succeeded).
- Writing the marker before the database rename (a crash would then hide the prompt with no database copied).

## 12. Reviewer checklist

- [ ] Is every call site of the data directory going through `resolve_data_dirs` (re-run the §1 search)?
- [ ] Is the legacy dir only ever read (lock file opened without `create`)?
- [ ] Is the legacy lock held for the whole copy, and does a held lock give `legacy_in_use` with nothing written?
- [ ] Is the database renamed last and the marker written after it?
- [ ] Are `worktrees` and `git-empty-hooks` skipped?
- [ ] Does `legacy_data` offer both exits and come back after closing the app without choosing?
- [ ] Are the three release documents updated?
