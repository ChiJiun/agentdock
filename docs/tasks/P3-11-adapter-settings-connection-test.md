# P3-11: Adapter settings screen and one-click connection test (installed agents, version, sign-in state, honest permission modes)

> **繁中摘要**：alpha 要讓使用者不用手改 `adapters.json` 就能設定 Claude Code／Codex。後端新增「連線測試」：用 adapter 設定啟動 agent，只做 ACP `initialize` 與 `session/new`（cwd 是 app 資料夾下的空白暫存目錄，不送 prompt、不寫任何事件），回報 agent 名稱與版本（取自 `initialize` 的 `agentInfo`，沒有就寫「未回報」）、`authMethods`、可用模式與目前模式，然後關閉程序。**`authenticate` 的決策**：alpha 不呼叫 ACP `authenticate`；`session/new` 回 `auth_required` 時，畫面原樣列出 agent 回報的登入方式，提示「請在 agent 自己的終端機登入（例如 `claude` 的 `/login`、`codex login`）後再測一次」；是否需要由 AgentDock 代為 `authenticate`，等擁有者 P9-2b 實測後再決定（README 開放問題 30）。**權限誠實**（借鏡 T3 Code 報告）：模式下拉選單只列這次連線測試中 agent 實際回報、且不在禁止清單內的模式；已存的模式若 agent 沒有回報，標成「此 agent 不提供這個模式」，提議改成「不設定」（AgentDock 不送 `session/set_mode`），由使用者確認才存，不會靜默改掉；啟動時 P3-10 本來就會以 `permission_mode_unavailable` 拒絕（fail closed）。npm 的 `.cmd` shim 一律不啟動（repo 既有規則，和 T3 報告「用 shell 啟動 `.cmd`」不同，以 repo 為準），畫面說明改用 discovery 找到的 `node` + script。前端新增 `AdapterSettings` 畫面（目前 `adapters_list`／`adapters_discover`／`adapters_save` 沒有任何前端呼叫）。第 3 輪 review 起本包也負責：(1) **Settings 畫面** `SettingsView`，啟用 `App.tsx` 第 111 行停用中的 Settings 按鈕，之後 P6-4（Checks）、P8-5a（Projects）、P9-2a（Dogfood）、P9-3（重新顯示引導）在這裡加分頁（見 `docs/tasks/ui-mount-map.md`）；(2) **手動新增 adapter**，偵測不到時顯示需要自行安裝的套件名稱與 Node ≥ 22 需求；(3) **P3-6 遺留的「第一次啟動前由使用者確認 program／args」**：存檔前顯示實際會執行的程式、完整參數與環境變數名稱，`adapters_save` 在 Rust 比對顯示時的 digest，不同就拒絕；(4) 連線測試失敗時附上遮蔽過的 stderr 末段（≤ 2 KiB）。預設拆成兩個 PR：Rust 與前端。模型等級：一般模型實作＋強模型審查。

Issues: #6, #42, #51 | Gate (#51): G2 (real agents connect), G1 (usable install) | Model tier: **S/R**

Line numbers refer to main `30ea8a1` (2026-12-08).

Size (CONVENTIONS §0 rule 5): about 650 changed lines in total, so it is **two PRs by default**, merged in this order: PR 1 (Rust: `probe.rs` with `stderr_tail` ~200, `adapter_test` and `adapter_launch_preview` commands ~80, `adapters_save` digest check ~30, tests ~100) and PR 2 (frontend: `src/ipc/adapters.ts`, `SettingsView`, `AdapterSettings` with manual add ~250). Each stays under ~400.

Review round 3 (2026-12-09): this packet now also owns the **Settings view** that later packets add sections to (P6-4 Checks, P8-5a Projects, P9-2a Dogfood, P9-3 "Show setup guide"; [ui-mount-map.md](ui-mount-map.md)), adds **manual adapter entry** and a help text when nothing is detected (a clean account otherwise gets stuck), the **user's confirmation of program and arguments** that P3-6 left open (`docs/compatibility/acp-agents.md` "Known limits"), and a redacted **stderr tail** in failed connection tests.

## 1. Goal and non-goals

Goals:

- **Connection test** `adapter_test(adapter)`: launch the configured adapter exactly as a task would (`AdapterConfig::to_command`, `crates/agentdock-acp/src/adapters.rs` line 338; P3-2 process rules), `AcpConnection::start` → `initialize` → `session/new` with `cwd` = `<data_dir>/adapter-test/` (created empty; never a repository, so no project-level agent config is read and the P3-9 trust gate is not involved) → read the reported modes → shut the process down. **No prompt**, no event, no session row; 30 s overall timeout; the process tree is gone when the command returns (Job Object, P3-2).
- **What it reports** (`AdapterReport`): stage reached (`spawn` / `initialize` / `new_session` / `done`), `agentInfo.name` and `agentInfo.version` verbatim (`InitializeInfo.agent_info`, `crates/agentdock-acp/src/client.rs` lines 66–78; absent → `null`, shown as "not reported", never guessed), ACP protocol version, `authMethods` ids and names verbatim, the reported mode ids minus `FORBIDDEN_PERMISSION_MODES` (`adapters.rs` line 110), the current mode id (shown, never preselected; `current_mode_forbidden` when it is a forbidden mode, shown as "Policy not enforced"), and the status of the saved `permission_mode` (meaningful only when the test reached `done`): `not_set`, `available`, `unavailable` (not reported this time), `forbidden`.
- **Sign-in** (ACP `authenticate` decision, recorded here): alpha does **not** call `authenticate`. An `auth_required` error from `session/new` (JSON-RPC `-32000`, the mock agent's `auth-required` scenario) → stage `initialize` (the last stage that completed), `error_code: "auth_required"`, the reported methods listed verbatim, and the text "Sign in with the agent's own CLI in a terminal, then test again" with the known commands for Claude Code and Codex. Whether AgentDock should call `authenticate` for some method is decided after the owner's walkthrough (P9-2b step 4; README open question 30).
- **Honest permission modes** (T3 Code report, interaction pattern only): the mode selector lists only the ids of the latest successful test; forbidden ids are never listed; a saved mode with status `unavailable` is shown with "This agent did not offer this mode" and one proposal, "Do not set a mode" (AgentDock sends no `session/set_mode`, P3-10 / README open question 23), applied only when the user confirms. There is no automatic fallback to a guessed "strictest" mode: no mode id per adapter is verified before the owner's E2E (P3-10 §11), so none is proposed.
- **`.cmd` shims**: a configured `.cmd` / `.bat` / `.ps1` launch is already refused by validation (`AdapterError` at `adapters.rs` line 237); the screen shows that message and the "Use the detected Node script" action from `adapters_discover`. AgentDock never starts a shim through a shell (repo rule; the T3 report's "launch `.cmd` via the shell" is not adopted, PR description lists the difference).
- **Settings view** `SettingsView` (new, this packet): an overlay page opened by the sidebar footer "Settings" button (`src/App.tsx` line 111, disabled on main; enabled in desktop mode, still disabled in the browser preview). It renders a list of sections from a typed array `SETTINGS_SECTIONS` (UI-only) and the selected section; this packet ships the **Agents** section. Later packets add sections by extending the array and the switch: P6-4 "Checks", P8-5a "Projects", P9-2a "Dogfood", P9-3 the "Show setup guide" button. Closing returns to the previous screen. P8-5a keeps the button in its `DesktopWorkspace`.
- **Agents section** `AdapterSettings`: configured adapters (label, launch target, version from the last test, status chip), "Test connection", the mode selector, "Save" (`adapters_save`), and a "Detected on this computer" list from `adapters_discover` with "Add". The last report per adapter is kept in memory only (re-test after restart).
- **Add manually**: a form for `kind` (`executable` or `node_script`), the absolute program or script path (and the Node path for `node_script`), `args` one per line, and a label; it builds an `AdapterConfig` and goes through the same confirmation and `adapters_save` as a detected entry (P3-6 validation runs in Rust; a `.cmd` / `.bat` / `.ps1` path shows the existing refusal). **Nothing detected**: when `adapters_discover` returns no candidate, a fixed text (en + zh-TW) says that AgentDock installs nothing, that Claude Code needs the `@agentclientprotocol/claude-agent-acp` package and Codex `@agentclientprotocol/codex-acp` (both with Node ≥ 22; install commands in `docs/dev/real-agent-e2e.md` lines 12–13) plus the agent's own CLI for sign-in, and offers "Add manually" and "Search again".
- **Confirm program and arguments before the first launch** (P3-6 known limit; enforced in Rust): `adapter_launch_preview(config)` returns exactly what a launch would run — the resolved program path, the full argument list, the working-directory rule and the names (never values) of the environment variables passed — plus `digest` = SHA-256 of the canonical JSON of that preview. `AdapterSettings` shows it as text before "Save"; `adapters_save` gains `shown_digests` (adapter id → digest) and recomputes the preview of the config it is about to write; a different digest → `launch_preview_changed`, nothing written. So every adapter saved through AgentDock was shown to the user exactly as it will run. A hand-edited `adapters.json` is not re-confirmed (README "Not yet covered"; the file is the user's, see `acp-agents.md` "Known limits").
- **stderr tail** (`AdapterReport.stderr_tail`): for `spawn_failed`, `exited`, `init_timeout` and `protocol_error`, the last ≤ 2 KiB of the agent's stderr, passed through the redactor (P2-7) together with the values of the adapter's `auth_env_names` in one pass, invalid UTF-8 replaced, shown as text under the error ("The agent printed:"). An old Node version, a missing package or a sign-in message then shows up instead of only "exited". `stderr_tail` is `None` when nothing but whitespace is left after redaction, and when an `auth_env_names` value is shorter than 8 characters or not UTF-8 (it could not be redacted reliably); in the latter case `stderr_withheld` is `true` and the screen says the output was withheld, never "the agent printed nothing".

Non-goals: calling `authenticate`; storing credentials or reading token files; installing or updating agents (the help text only names the packages); re-confirming a hand-edited `adapters.json`; showing quota or plan information (CONVENTIONS §6 invariant 7); the Antigravity adapter (P3-12); per-project adapter settings.

## 2. Prerequisites and parallel work

- Prerequisites: P3-6 (`AdapterConfig`, `adapters_*` commands, discovery), P3-10a (mode reading, `FORBIDDEN_PERMISSION_MODES`), P3-7 (`AppState`, data dir).
- Parallel: P1-4, P2-9, P5-5.
- Overlap with open PRs: #147 (P6-2) also edits `src-tauri/src/commands.rs`, `src-tauri/src/lib.rs`, `src-tauri/build.rs`, `src-tauri/capabilities/default.json`, `src-tauri/tests/command_registration.rs`, `src/App.tsx` and `src/i18n/messages.ts`; P3-11 starts after #147 is merged and rebases on it (adjacent entries only).
- Dependants: P3-12 (extends the screen with the Antigravity fields), P6-4 (adds the Checks section to `SettingsView`), P8-5a (create-task form lists adapters with their last test status; adds the Projects section), P9-2a (adds the Dogfood section), P9-3 (onboarding step 2; "Show setup guide"), P9-2b.

## 3. Files

New:

- `crates/agentdock-acp/src/adapters/probe.rs` (`AdapterReport`, `ProbeStage`, `ModeStatus`, `connection_test`)
- `crates/agentdock-acp/tests/adapter_probe.rs` (mock agent scenarios `echo`, `modes`, `modes-locked`, `no-modes`, `auth-required`, `hang-init`, `exit-early`)
- `src-tauri/src/commands/adapter_test.rs` (`adapter_test`, `adapter_launch_preview`; §4)
- `src-tauri/tests/fixtures/ipc/adapter_report.json` (`{ "report": <one AdapterReport at stage done>, "stages": [<every ProbeStage>], "mode_statuses": [<every ModeStatus>], "report_error_codes": [<every ProbeFailure>], "error_codes": [<every code adapter_test returns>] }`; Rust tests `adapter_report_matches_fixture` and `probe_enums_match_fixture` (exhaustive `match`) in `commands/adapter_test.rs`; TS test in `AdapterSettings.test.tsx`; CONVENTIONS §0 rule 10 (a))
- `src/ipc/adapters.ts` (wrappers for the existing `adapters_list`, `adapters_discover`, `adapters_save` and the new `adapter_test`; `AdapterReport`)
- `src/components/AdapterSettings.tsx`, `src/components/AdapterSettings.test.tsx`
- `src/components/SettingsView.tsx`, `src/components/SettingsView.test.tsx` (`SETTINGS_SECTIONS`, UI-only)
- `src-tauri/tests/fixtures/ipc/launch_preview.json` (`{ "preview": <one LaunchPreview>, "error_codes": ["launch_preview_changed", …] }`; Rust test `launch_preview_matches_fixture`; TS test in `AdapterSettings.test.tsx`; CONVENTIONS §0 rule 10 (a))

Modified: `crates/agentdock-acp/Cargo.toml` (`agentdock-core` path dependency, an allowed edge (CONVENTIONS crate graph): `Redactor` for `stderr_tail` and `canonical_sha256` for the preview digest; no new `Cargo.lock` package), `crates/agentdock-acp/src/adapters.rs` (`pub mod probe;` and re-exports; `launch_preview(&AdapterConfig) -> LaunchPreview`), `src-tauri/src/commands.rs` (`adapters_save`, line 182, takes the whole `AdapterFile`; it gains `shown_digests: BTreeMap<String, String>` (adapter id → digest) for the configs that are new or changed against the file on disk, and the digest check; error code `launch_preview_changed`), the registration of `adapter_test` and `adapter_launch_preview` (CONVENTIONS §0 rule 8): `src-tauri/src/commands.rs` (module root, `pub mod adapter_test;`), `src-tauri/src/lib.rs` (`generate_handler!`), `src-tauri/build.rs`, `src-tauri/capabilities/default.json` (`allow-adapter-test`, `allow-adapter-launch-preview`), `src-tauri/tests/command_registration.rs` (`COMMANDS`); `src/App.tsx` (line 111: the Settings button is enabled in desktop mode and opens `SettingsView`), `src/i18n/messages.ts`, `src/styles.css`.
- Ripple (CONVENTIONS §0 rule 6): `rg -n "adapters_save|adaptersSave" src-tauri src crates` (known at `30ea8a1`: `src-tauri/src/commands.rs`, `src-tauri/src/lib.rs`, `src-tauri/tests/command_registration.rs`; no frontend caller yet, so this packet's new `adapters.ts` wrapper (§3 New) is the first).

Crate deps used: agentdock-acp: +agentdock-core, agentdock-process, serde, serde_json, thiserror, tokio; src-tauri: agentdock-acp, agentdock-core, serde, tauri

## 4. Public types and signatures

```rust
// crates/agentdock-acp/src/adapters/probe.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeStage { Spawn, Initialize, NewSession, Done }        // IPC-only: adapter_report.json `stages`
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModeStatus { NotSet, Available, Unavailable, Forbidden }  // IPC-only: adapter_report.json `mode_statuses`
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeFailure { SpawnFailed, InitTimeout, ProtocolError, AuthRequired, Exited, SessionFailed }  // IPC-only: adapter_report.json `report_error_codes`
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AdapterReport {
    pub adapter_id: String,
    pub stage: ProbeStage,                       // the last stage that completed
    pub error_code: Option<ProbeFailure>,        // IPC-only: adapter_report.json `report_error_codes`: spawn_failed | init_timeout | protocol_error | auth_required | exited | session_failed
    pub agent_name: Option<String>, pub agent_version: Option<String>,   // verbatim from agentInfo, bounded to 200 chars
    pub protocol_version: Option<u16>,
    pub auth_methods: Vec<AuthMethodView>,       // verbatim id and name, bounded
    pub modes: Vec<String>,                      // reported ids minus FORBIDDEN_PERMISSION_MODES
    pub current_mode: Option<String>,            // verbatim; never preselected
    pub current_mode_forbidden: bool,            // current_mode is in FORBIDDEN_PERMISSION_MODES → "Policy not enforced"
    pub saved_mode: Option<String>, pub saved_mode_status: ModeStatus,   // status meaningful only at stage done
    pub stderr_tail: Option<String>,             // ≤ 2 KiB, redacted (P2-7 plus the auth_env_names values), only for spawn_failed / exited / init_timeout / protocol_error; None if only whitespace is left, or if an auth value is < 8 chars or not UTF-8
    pub stderr_withheld: bool,                   // the failure shows stderr but an auth value could not be redacted (stderr_tail is then None)
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct LaunchPreview { pub program: String, pub args: Vec<String>, pub cwd_rule: String /* "task worktree" */, pub env_names: Vec<String>, pub digest: String }
/// Pure: what `to_command` would run for this config; `digest` = `agentdock_core::canonical_sha256` of the canonical JSON of the other fields.
pub fn launch_preview(cfg: &AdapterConfig) -> Result<LaunchPreview, AdapterError>;
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AuthMethodView { pub id: String, pub name: Option<String> }
/// Starts the adapter, runs initialize + session/new in `scratch_cwd`, never prompts, always shuts down.
pub async fn connection_test(cfg: &AdapterConfig, scratch_cwd: &std::path::Path,
    timeout: std::time::Duration, redactor: &agentdock_core::redact::Redactor) -> AdapterReport;   // redactor: the app's (P2-7); the auth_env_names values are read from the process environment

// src-tauri/src/commands/adapter_test.rs (P3-11); registered as rule 8 requires (§3)
#[tauri::command] pub async fn adapter_test(app: tauri::AppHandle, state: tauri::State<'_, AppState>, adapter_id: String) -> Result<AdapterReport, IpcError>;
#[tauri::command] pub async fn adapter_launch_preview(state: tauri::State<'_, AppState>, config: AdapterConfig) -> Result<LaunchPreview, IpcError>;   // pure; no spawn; refused before Ready
```

```ts
// src/ipc/adapters.ts — mirrors of P3-11's AdapterReport / ProbeStage / ModeStatus (checked by adapter_report.json)
export const PROBE_STAGES = ['spawn', 'initialize', 'new_session', 'done'] as const;   // = fixture `stages`
export const MODE_STATUSES = ['not_set', 'available', 'unavailable', 'forbidden'] as const; // = fixture `mode_statuses`
export const REPORT_ERROR_CODES = ['spawn_failed', 'init_timeout', 'protocol_error', 'auth_required', 'exited', 'session_failed'] as const; // = fixture `report_error_codes`
export type ReportErrorCode = typeof REPORT_ERROR_CODES[number];
export interface AdapterReportView { adapter_id: string; stage: typeof PROBE_STAGES[number]; error_code: ReportErrorCode | null;
  agent_name: string | null; agent_version: string | null; protocol_version: number | null;
  auth_methods: { id: string; name: string | null }[]; modes: string[]; current_mode: string | null;
  current_mode_forbidden: boolean; saved_mode: string | null; saved_mode_status: typeof MODE_STATUSES[number]; stderr_tail: string | null;
  stderr_withheld: boolean }
export async function adapterTest(adapterId: string): Promise<AdapterReportView>;
export async function adapterLaunchPreview(config: AdapterConfig): Promise<LaunchPreview>;   // { program, args, cwd_rule, env_names, digest }
export async function adaptersSave(file: AdapterFile, shownDigests: Record<string, string>): Promise<void>;
// In-memory only (not persisted): the last report per adapter id, written by adapterTest. Read by P8-5a's
// CreateTaskForm (agent picker status) and P9-3's onboarding step 2 (review round 4).
export function lastAdapterReports(): ReadonlyMap<string, AdapterReportView>;

// src/components/SettingsView.tsx — UI-only section ids; later packets append theirs
export const SETTINGS_SECTIONS = ['agents'] as const;   // P6-4 'checks', P8-5a 'projects', P9-2a 'dogfood'
// Opened by the shell's Settings button (no initialSection → 'agents'), by P8-5a's "Manage projects" ('projects') and by
// P9-3's "Set up checks" ('checks'); onClose returns to the workspace.
export function SettingsView(props: { initialSection?: string; onClose: () => void }): JSX.Element;
// src/components/AdapterSettings.tsx — loads its own data (adapters_list, adapters_discover); onReport is called after
// every adapter_test with its report (P9-3 marks step 2 done on a report at stage `done`)
export function AdapterSettings(props: { onReport?: (report: AdapterReportView) => void }): JSX.Element;
```

## 5. Implementation steps

1. Write the §6 tests.
2. `connection_test`: build the command with `to_command(scratch_cwd)`; spawn; `initialize` (ACP v1; the probe never advertises `fs`, whatever the adapter's `client_fs` says; reason at `PROBE_CLIENT_OPTIONS` in `crates/agentdock-acp/src/adapters/probe.rs`); `new_session_info(scratch_cwd)`; collect; `shutdown`. Map failures: spawn error → `spawn_failed`; timeout → `init_timeout`; JSON-RPC `-32000` on `session/new` or a message containing the ACP `auth_required` code → `auth_required`; EOF → `exited`; other → `protocol_error` / `session_failed`. stderr is read concurrently (so a full pipe never blocks the agent) and its last 64 KiB are kept (`AgentProcess::stderr_tail`); on the four failure codes of §1 the last 8 KiB of that are redacted in one pass (`Redactor::with_extra_known_secrets` with the `auth_env_names` values; never two redactors in sequence), a window that starts inside a line skips to the next line break found in its first 6 KiB or else drops its first token, and the result is cut to its last 2 KiB for `stderr_tail` (`stderr_for_report` in `probe.rs`). Strings from the agent are length-bounded and passed through as text; no field is parsed for meaning except the mode ids.
3. Saved mode status: `None` → `NotSet`; forbidden (case-insensitive) → `Forbidden`; in the reported ids → `Available`; else `Unavailable`.
4. `adapter_test` command: look up the adapter in `adapters.json` (the path from P1-4's resolver once it is merged, `adapter_file_path` before); remove and recreate `<data_dir>/adapter-test/` (AgentDock's own folder inside its data dir, so it is always empty when the agent starts; never a path the user chose); host env from the process (secrets only by `auth_env_names`, P3-6 rules); one test per adapter at a time (a second call while one runs → `test_running`).
5. `AdapterSettings`: list from `adaptersList()`; each row's "Test connection" → `adapterTest`; the report shows stage, version ("not reported" when null), sign-in methods, modes. Mode selector disabled until a test reached `done`; options = `report.modes` plus "Do not set a mode"; `current_mode` is shown as text and never preselected. `current_mode_forbidden` → the "Policy not enforced" warning (`docs/ux/states-and-indicators.md`). Only a report at stage `done` drives the `saved_mode_status` warning (earlier stages listed no modes). `init_timeout` at stage `initialize` means `session/new` did not answer. `Unavailable` / `Forbidden` saved modes show the warning and the "Do not set a mode" proposal button; saving goes through `adaptersSave` with the edited `AdapterConfig` (P3-6 validation still runs in Rust). Detected list from `adaptersDiscover()` with "Add"; empty list → the "nothing detected" text of §1. "Add manually" as §1. Every save (detected, manual or edited) first calls `adapterLaunchPreview`, shows program, arguments and environment variable names as text with "Save and allow this launch", and sends the preview's `digest` with `adaptersSave`. All agent-provided strings (including `stderr_tail`) rendered as text nodes.
6. `SettingsView` and the `App.tsx` button as §1; a section switch typed over `SETTINGS_SECTIONS`.
7. `adapters_save` digest check: for each config that is new or changed against the file on disk, `launch_preview` must give the digest sent for its id in `shown_digests` (a missing entry counts as different); otherwise `launch_preview_changed` and nothing is written. Unchanged configs need no digest.

## 6. Tests to write first

`crates/agentdock-acp/tests/adapter_probe.rs` (mock agent, P3-3):

| Test | Expected |
| --- | --- |
| `echo_reaches_done_without_prompt` | stage `done`; the mock agent's log shows `initialize` and `session/new` and no `session/prompt` |
| `modes_reported_minus_forbidden` | scenario `modes` with a `bypassPermissions` entry added → `modes` excludes it; `current_mode` verbatim |
| `saved_mode_statuses` | saved `null` / reported id / unreported id / `bypassPermissions` → `not_set` / `available` / `unavailable` / `forbidden` |
| `auth_required_listed_verbatim` | scenario `auth-required` → stage `initialize`, `error_code: auth_required`, `auth_methods` equal the scenario's list; no `authenticate` call in the mock log |
| `hang_init_times_out_and_kills` | scenario `hang-init`, timeout 2 s → `init_timeout`; the process (and its child) is gone (P3-2 helper) |
| `exit_early_reported` | scenario `exit-early` → `exited` |
| `no_agent_info_is_null` | `agent_version: null`, never a guessed value |
| `exit_early_carries_stderr_tail` | scenario `exit-early` writing a line with a fake token to stderr → `stderr_tail` contains the line with the token redacted; ≤ 2 KiB |
| `launch_preview_is_exact` | `node_script` config → `program` is the Node path, `args` start with the script path then the configured args; `env_names` has no values; same config → same digest, one arg changed → different digest |

`src-tauri`: `adapter_report_matches_fixture`, `probe_enums_match_fixture`, `launch_preview_matches_fixture`, `save_requires_shown_digest` (save with a digest of a different config → `launch_preview_changed`, file unchanged); `command_registration.rs` gains `adapter_test` and `adapter_launch_preview`. `src/components/AdapterSettings.test.tsx`: after "Test connection", `onReport` is called once with the report and `lastAdapterReports().get(id)` equals it; mode selector lists exactly `report.modes` plus "Do not set a mode"; an `unavailable` saved mode shows the warning and saving the proposal sends `permission_mode: null`; `auth_required` shows each method name as text and the terminal hint; `PROBE_STAGES` / `MODE_STATUSES` equal the fixture arrays; nothing is saved without a click on "Save"; the preview (program and every argument) is shown before saving and `adaptersSave` receives its digest; an empty detected list shows the help text and "Add manually"; the manual form for `node_script` builds the config and goes through the same preview; `stderr_tail` renders as text; an `auth_required` report (stage `initialize`) shows no mode warning; `current_mode_forbidden` shows "Policy not enforced" and the selector does not preselect `current_mode`. `SettingsView.test.tsx`: the Settings button opens it in desktop mode (mocked `isTauri`), stays disabled in the preview, and the Agents section renders `AdapterSettings`.

## 7. Acceptance commands and expected results

```bash
cargo test -p agentdock-acp --test adapter_probe                 # 13 pass
cargo test -p agentdock-desktop --test command_registration      # adapter_test, adapter_launch_preview registered
cargo clippy --workspace --all-targets -- -D warnings
npm run typecheck && npm test
```

Windows-only (CI): `adapter_probe` runs in `rust-windows` (`hang_init_times_out_and_kills` proves the Job Object ends the tree).

Manual (owner, P9-2b step 4): Claude Code and Codex adapters each reach `done` on Windows; record the reported versions, mode ids and whether `auth_required` appeared before signing in.

## 8. Spec references and porting sources

- ACP initialization and `authenticate`: https://agentclientprotocol.com/protocol/initialization ; session modes: https://agentclientprotocol.com/protocol/session-modes (checked 2026-12-08).
- P3-6 §1 (adapter file, discovery), P3-10 §1 and §11 (modes, forbidden ids, fail closed), `crates/agentdock-acp/src/adapters/discover.rs` lines 41–107 (`Known`).
- T3 Code (`pingdotgg/t3code` at `09c12722`, MIT, `docs/sources.md`): interaction pattern only — show only the permission modes the runtime really supports and fall back to the strictest choice instead of pretending. No code is copied.

## 9. Dependencies

None new.

## 10. Model tier

Standard model implements; strong model reviews (process lifetime of the probe, honesty of the mode list).

## 11. Common mistakes and pitfalls

- Sending a prompt "to check the agent works": it spends the user's subscription and is not needed.
- Running the probe in a project folder: the agent then reads that project's `CLAUDE.md` / `.claude` before the trust gate.
- Listing a mode because it is in a hard-coded table instead of in the agent's answer.
- Switching the saved mode automatically.
- Calling `authenticate` or reading the agent's token files.
- Showing "Connected" when only `initialize` succeeded.

## 12. Reviewer checklist

- [ ] Does the probe send no prompt, write no event and leave no process behind?
- [ ] Is `authenticate` never called, and is the decision written in the code comment?
- [ ] Does the mode selector list only reported, non-forbidden ids?
- [ ] Is a saved mode changed only on the user's confirmation?
- [ ] Are agent-provided strings bounded and rendered as text?
