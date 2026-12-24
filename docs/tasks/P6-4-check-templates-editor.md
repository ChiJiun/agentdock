# P6-4: `checks.json` templates and a simple per-project editor (no hand-written JSON for the first checks)

> **繁中摘要**：alpha 原本要求使用者自己在 app 資料夾手寫 `checks.json`（README「Not yet covered」）。本包讓使用者在 UI 裡替已登錄的專案（P2-9）設定 checks：選範本（Rust：`cargo test`；Node：`node` + `npm-cli.js test`，Windows 上不能直接用 `npm.cmd`；Python：`python -m pytest`），範本裡的程式路徑由後端在 PATH 上**唯讀**找出絕對路徑（找不到就標示，不安裝任何東西），使用者可以改名稱、參數、逾時與平台，按「儲存」才寫檔。寫入一律原子化（暫存檔＋rename），並用整份檔案的 digest 做樂觀鎖：使用者手動改過檔案後，舊畫面不能覆蓋，要重新載入。另修 `CheckFile::load`：檔頭有 UTF-8 BOM（記事本常見）時先去掉再解析，不再整份拒絕。不動 P6-2 進行中的檔案（`commands/checks.rs`、`ChecksPanel` 等）。驗證規則沿用 P6-1a 的 `CheckFile::validate`（每專案最多 16 個 check、禁止的環境變數、`.cmd` 程式等），前後端不重寫一份。第 3 輪 review 補充：畫面掛在 P3-11 建立的 Settings 畫面的「Checks」分頁（因此前置加 P3-11）；檔案裡有 AgentDock 不認得的欄位時拒絕儲存（`checks_unknown_fields`），不會在重新序列化時悄悄丟掉。模型等級：一般模型實作＋強模型審查。

Issues: #10, #47, #51 | Gate (#51): G6 (controlled runner is usable on a real repo) | Model tier: **S/R**

Size (CONVENTIONS §0 rule 5): about 750 changed lines, so it is **two PRs by default** (review round 4): PR 1 Rust (BOM strip, `templates.rs`, `edit.rs`, `check_settings.rs` commands and registration, `check_settings_view.json`, `check_edit.rs` tests; ~420) and PR 2 frontend (`checkSettings.ts`, `CheckSettings`, the Settings → Checks section and their tests; ~330). PR 2 starts after PR 1 is merged.

Line numbers refer to main `30ea8a1` (2026-12-08).

## 1. Goal and non-goals

Goals:

- **Read and edit one project's checks** in `<data_dir>/checks.json` (format of P6-1a: `CheckFile { version: 1, projects: { <project_id>: [CheckDef] } }`, `crates/agentdock-integrations/src/checks/config.rs` lines 19–46; at most `MAX_CHECKS_PER_PROJECT` = 16, line 13). Other projects' entries are kept semantically (the file is re-serialized from the parsed `CheckFile`, so formatting changes; the PR says so). **Unknown fields are not silently dropped** (review round 2): `CheckFile` and `CheckDef` (config.rs 19–46) have no `deny_unknown_fields` and no catch-all field, so re-serializing would lose any key they do not know. `save_project_checks` therefore parses the file on disk also as `serde_json::Value` and refuses to save (`checks_unknown_fields`, nothing written, the key path in the message) when any object key at the file, project or check level is not a field name of `CheckFile` / `CheckDef`. The user edits such a file by hand or removes the key; version 1 has no other fields, so a file written by AgentDock never hits this.
- **Templates** (`CheckTemplate`): `rust_cargo_test` (`cargo` + `["test", "--workspace"]`), `node_npm_test` (`node` + `[<npm-cli.js>, "test"]`; on Windows npm is a `.cmd` shim that the runner refuses, CONVENTIONS §7, so the template resolves `npm-cli.js` next to `node.exe`: `<node dir>\node_modules\npm\bin\npm-cli.js`), `python_pytest` (`python` + `["-m", "pytest"]`), `custom` (empty). Program paths are resolved read-only (`which`-style search of the `PATH` entries for the executable; on Windows `.exe` only) and shown with "not found on PATH" when missing; nothing is installed.
- **Optimistic lock**: `checks_load(project_id)` returns the project's checks and `digest` = SHA-256 of the file bytes (or `"absent"`); `checks_save(project_id, checks, digest)` re-reads the file, compares the digest (mismatch → `checks_changed_on_disk`, nothing written), validates the whole new `CheckFile` with `CheckFile::validate` (`config.rs` line 137, private today: this packet makes it `pub(crate)`; it calls `CheckDef::validate`, line 185, per check and returns `CheckConfigError::Invalid { index, reason }`; the same rules the runner uses), writes `checks.json.tmp` in the same folder, flushes and renames over `checks.json`.
- **UTF-8 BOM**: `CheckFile::load` (line 124) strips a leading `EF BB BF` before `serde_json::from_slice` (line 131); today such a file is rejected as `CheckConfigError::Json`.
- **UI** `CheckSettings`, mounted as the **Checks** section of P3-11's `SettingsView` (`SETTINGS_SECTIONS` gains `'checks'`; [ui-mount-map.md](ui-mount-map.md)): project picker (`projects_list`, P2-9b), the project's checks as rows (name, program, args, timeout, platforms), "Add from template", "Remove", "Save", and the validation error text by code. The runner re-reads the file on every run (`crates/agentdock-orchestrator/src/checks.rs` 331–335), so a save takes effect on the next run without a restart.

Non-goals: running a check from this screen (P6-2 / P8-5b); detecting the project's language automatically; editing `extra_env` values that look like secrets (the existing validation refuses them); per-task check sets; a policy-rules editor (V1).

## 2. Prerequisites and parallel work

- Prerequisites: P6-1a (`CheckFile`, `CheckDef`, `validate`), P2-9b (`projects_list`, project ids), P3-7 (`AppState`, data dir), P3-11 (`SettingsView`, where the Checks section is added; review round 3).
- Parallel: P6-2 (open PR #147; this packet does not touch `src-tauri/src/commands/checks.rs` or `src/components/ChecksPanel.tsx`, but both edit the command registration files and `src/i18n/messages.ts`: P6-4 starts after #147 is merged), P5-5.
- Dependants: P9-3 (onboarding offers it after adding a project), P8-7 (`open_check_settings` exit), P9-2b.

## 3. Files

New:

- `crates/agentdock-integrations/src/checks/templates.rs` (`CheckTemplate`, `TemplateId`, `resolve_template`, `find_on_path`)
- `crates/agentdock-integrations/src/checks/edit.rs` (`load_project_checks`, `save_project_checks`, `FileDigest`, `CheckEditError`)
- `crates/agentdock-integrations/tests/check_edit.rs`
- `src-tauri/src/commands/check_settings.rs` (`checks_load`, `checks_save`, `check_templates`)
- `src-tauri/tests/fixtures/ipc/check_settings_view.json` (`{ "view": <one ProjectChecksView>, "templates": [<every TemplateId>], "error_codes": [<every CheckEditError code>] }`; Rust tests `check_settings_view_matches_fixture` and `check_edit_codes_match_fixture` (exhaustive `match`) in `commands/check_settings.rs`; TS test in `CheckSettings.test.tsx`; CONVENTIONS §0 rule 10 (a))
- `src/ipc/checkSettings.ts`, `src/components/CheckSettings.tsx`, `src/components/CheckSettings.test.tsx`

Modified: `crates/agentdock-integrations/src/checks/config.rs` (BOM strip in `load`; `CheckFile::validate` becomes `pub(crate)`), `crates/agentdock-integrations/src/checks/mod.rs` (module root: `pub mod templates; pub mod edit;`), the registration of the three commands (CONVENTIONS §0 rule 8): `src-tauri/src/commands.rs` (module root, `pub mod check_settings;`), `src-tauri/src/lib.rs`, `src-tauri/build.rs`, `src-tauri/capabilities/default.json` (`allow-checks-load`, `allow-checks-save`, `allow-check-templates`), `src-tauri/tests/command_registration.rs`; `src/components/SettingsView.tsx` (created by P3-11; the Checks section), `src/i18n/messages.ts`.

Note (PR 2): also modified: `src/DesktopApp.tsx` and `src/App.desktop.test.tsx` (the Checks panel's "Open Settings" link opens Settings → Checks on the task's project, the known gap in [ui-mount-map.md](ui-mount-map.md)), `src/components/SettingsView.test.tsx` (section list), `src/styles.css`. `CheckSettings` also takes `onStateChange?` so `SettingsView` can ask before unsaved edits are dropped; `SettingsView` takes `initialProjectId?` and passes it on.

Crate deps used: agentdock-integrations: serde, serde_json, sha2, thiserror; src-tauri: agentdock-integrations, serde, tauri

## 4. Public types and signatures

```rust
// crates/agentdock-integrations/src/checks/templates.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TemplateId { RustCargoTest, NodeNpmTest, PythonPytest, Custom }   // IPC-only: check_settings_view.json `templates`
#[derive(Debug, Clone, serde::Serialize)]
pub struct CheckTemplate { pub id: TemplateId, pub def: CheckDef /* reuse of P6-1a's CheckDef */, pub program_found: bool }
/// Read-only: searches `path_dirs` for the program; never runs it.
pub fn resolve_template(id: TemplateId, path_dirs: &[std::path::PathBuf]) -> CheckTemplate;
pub fn find_on_path(name: &str, path_dirs: &[std::path::PathBuf]) -> Option<std::path::PathBuf>;

// crates/agentdock-integrations/src/checks/edit.rs
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileDigest(pub String);   // lowercase hex SHA-256 of the file bytes, or "absent"
#[derive(Debug, thiserror::Error)]
pub enum CheckEditError {
    #[error("checks.json changed on disk; reload it")] ChangedOnDisk,
    #[error("invalid check {index}: {reason}")] Invalid { index: usize, reason: &'static str },   // from CheckFile::validate's CheckConfigError::Invalid
    #[error("checks.json cannot be read: {0}")] Config(#[from] super::config::CheckConfigError),
    #[error("checks.json cannot be written")] Io,
    #[error("checks.json has a field AgentDock does not know: {0}")] UnknownFields(String),   // IPC checks_unknown_fields; the key path only, never a value
}
pub fn load_project_checks(path: &std::path::Path, project_id: &str) -> Result<(Vec<CheckDef>, FileDigest), CheckEditError>;
pub fn save_project_checks(path: &std::path::Path, project_id: &str, checks: Vec<CheckDef>, expected: &FileDigest)
    -> Result<FileDigest, CheckEditError>;
```

```ts
// src/ipc/checkSettings.ts — mirrors of P6-4's TemplateId and the CheckEditError codes (checked by check_settings_view.json)
export const TEMPLATE_IDS = ['rust_cargo_test', 'node_npm_test', 'python_pytest', 'custom'] as const;
export const CHECK_EDIT_ERROR_CODES = [/* exactly the fixture's error_codes */] as const;
export async function checksLoad(projectId: string): Promise<{ checks: unknown[]; digest: string }>;
export async function checksSave(projectId: string, checks: unknown[], digest: string): Promise<{ digest: string }>;
export async function checkTemplates(): Promise<unknown[]>;
// src/components/CheckSettings.tsx — loads projects_list itself; initialProjectId preselects the picker
// (P9-3's "Set up checks" passes the project just added; no value → the first live project)
export function CheckSettings(props: { initialProjectId?: string }): JSX.Element;
```

## 5. Implementation steps

1. Write the §6 tests.
2. BOM strip in `CheckFile::load` (one `strip_prefix`), with a unit test.
3. `find_on_path`: absolute `PATH` entries only (relative entries skipped, as P3-6 discovery does); Windows: `<name>.exe`, never `.cmd`/`.bat`; result canonicalized. `NodeNpmTest`: `node` found → `npm-cli.js` at `<node dir>/node_modules/npm/bin/npm-cli.js` if it exists, else `program_found: false`.
4. `save_project_checks`: read bytes (absent → empty `CheckFile { version: 1, .. }`), digest compare, replace the project's entry (an empty list removes the key), `validate`, write temp, `sync_all`, rename (Windows: `std::fs::rename` replaces an existing file); return the new digest.
5. Commands: `checks_load(project_id)` refuses an unknown or removed project (`unknown_project`); `checks_save` likewise; codes `checks_changed_on_disk`, `checks_invalid`, `checks_unknown_fields`, `checks_unreadable`, `checks_write_failed`, `unknown_project`.
6. `CheckSettings` UI as §1; on `checks_changed_on_disk` it shows "checks.json was changed outside AgentDock. Reload to see the current checks." with a "Reload" button (the edits on screen are discarded only after a confirm).

## 6. Tests to write first

`crates/agentdock-integrations/tests/check_edit.rs`:

| Test | Expected |
| --- | --- |
| `bom_file_loads` | a valid file with a UTF-8 BOM → loads (today: `Json` error) |
| `save_keeps_other_projects` | two projects; save one → the other's checks unchanged |
| `stale_digest_refused` | load, modify the file on disk, save with the old digest → `ChangedOnDisk`, file unchanged |
| `invalid_rejected_nothing_written` | 17 checks, or a `.cmd` program → `Invalid`, file unchanged, no `.tmp` left |
| `absent_file_created` | no file, digest `absent` → file created with `version: 1` |
| `unknown_field_refused` | a file with `"note": "x"` at the top level, and one with `"retries": 2` inside a check → `UnknownFields` naming the key path, file byte-identical |
| `templates_resolve_read_only` | fake PATH dir with `cargo`(`.exe`) → `program_found`; `npm.cmd` only → `NodeNpmTest` not found; nothing executed |

`src-tauri`: `check_settings_view_matches_fixture`, `check_edit_codes_match_fixture`; `command_registration.rs` gains the three names. `src/components/CheckSettings.test.tsx`: `TEMPLATE_IDS` equals the fixture; adding a template fills a row; "Save" sends the digest it loaded; `checks_changed_on_disk` shows the reload text; `SettingsView` with the Checks section selected renders `CheckSettings`; `initialProjectId` preselects that project and loads its checks with `checks_load`.

## 7. Acceptance commands and expected results

```bash
cargo test -p agentdock-integrations --test check_edit             # 7 pass
cargo test -p agentdock-integrations checks::                       # existing P6-1a tests still pass
cargo test -p agentdock-desktop --test command_registration
cargo clippy --workspace --all-targets -- -D warnings
npm run typecheck && npm test
```

Windows-only (CI): `templates_resolve_read_only` with a `node.exe` + `npm-cli.js` layout; `std::fs::rename` over an existing file.

## 8. Spec references and porting sources

- P6-1 §1 (format, `platforms`, Windows npm rule), P6-1a `CheckFile::validate`; README "Not yet covered" (check settings screen) and open question 25.
- No porting source.

## 9. Dependencies

None new (`sha2` is already a dependency of `agentdock-integrations` on main).

## 10. Model tier

Standard model implements; strong model reviews (atomic write, lock, validation reuse).

## 11. Common mistakes and pitfalls

- Writing `checks.json` directly (a crash leaves half a file that blocks every check run).
- Re-implementing validation in TypeScript instead of returning `CheckFile::validate`'s result.
- Suggesting `npm.cmd` or `npx.cmd` on Windows.
- Running a program to "test" the template.
- Touching P6-2's files.

## 12. Reviewer checklist

- [ ] Is the write atomic and guarded by the digest?
- [ ] Are other projects' entries preserved?
- [ ] Is a BOM accepted and nothing else loosened?
- [ ] Are program paths found read-only, with no `.cmd` suggestion?
