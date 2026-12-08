# P3-11: Adapter settings screen and one-click connection test (installed agents, version, sign-in state, honest permission modes)

> **繁中摘要**：alpha 要讓使用者不用手改 `adapters.json` 就能設定 Claude Code／Codex。後端新增「連線測試」：用 adapter 設定啟動 agent，只做 ACP `initialize` 與 `session/new`（cwd 是 app 資料夾下的空白暫存目錄，不送 prompt、不寫任何事件），回報 agent 名稱與版本（取自 `initialize` 的 `agentInfo`，沒有就寫「未回報」）、`authMethods`、可用模式與目前模式，然後關閉程序。**`authenticate` 的決策**：alpha 不呼叫 ACP `authenticate`；`session/new` 回 `auth_required` 時，畫面原樣列出 agent 回報的登入方式，提示「請在 agent 自己的終端機登入（例如 `claude` 的 `/login`、`codex login`）後再測一次」；是否需要由 AgentDock 代為 `authenticate`，等擁有者 P9-2b 實測後再決定（README 開放問題 30）。**權限誠實**（借鏡 T3 Code 報告）：模式下拉選單只列這次連線測試中 agent 實際回報、且不在禁止清單內的模式；已存的模式若 agent 沒有回報，標成「此 agent 不提供這個模式」，提議改成「不設定」（AgentDock 不送 `session/set_mode`），由使用者確認才存，不會靜默改掉；啟動時 P3-10 本來就會以 `permission_mode_unavailable` 拒絕（fail closed）。npm 的 `.cmd` shim 一律不啟動（repo 既有規則，和 T3 報告「用 shell 啟動 `.cmd`」不同，以 repo 為準），畫面說明改用 discovery 找到的 `node` + script。前端新增 `AdapterSettings` 畫面（目前 `adapters_list`／`adapters_discover`／`adapters_save` 沒有任何前端呼叫）。模型等級：一般模型實作＋強模型審查。

Issues: #6, #42, #51 | Gate (#51): G2 (real agents connect), G1 (usable install) | Model tier: **S/R**

Line numbers refer to main `30ea8a1` (2026-12-08).

Size (CONVENTIONS §0 rule 5): about 450 changed lines (`probe.rs` ~180, command ~40, `AdapterSettings` ~150, tests ~80 without the mock scenarios). If it grows past 500, split the frontend (`src/ipc/adapters.ts`, `AdapterSettings`) into a second PR after the Rust part.

## 1. Goal and non-goals

Goals:

- **Connection test** `adapter_test(adapter)`: launch the configured adapter exactly as a task would (`AdapterConfig::to_command`, `crates/agentdock-acp/src/adapters.rs` line 338; P3-2 process rules), `AcpConnection::start` → `initialize` → `session/new` with `cwd` = `<data_dir>/adapter-test/` (created empty; never a repository, so no project-level agent config is read and the P3-9 trust gate is not involved) → read the reported modes → shut the process down. **No prompt**, no event, no session row; 30 s overall timeout; the process tree is gone when the command returns (Job Object, P3-2).
- **What it reports** (`AdapterReport`): stage reached (`spawn` / `initialize` / `new_session` / `done`), `agentInfo.name` and `agentInfo.version` verbatim (`InitializeInfo.agent_info`, `crates/agentdock-acp/src/client.rs` lines 66–78; absent → `null`, shown as "not reported", never guessed), ACP protocol version, `authMethods` ids and names verbatim, the reported mode ids minus `FORBIDDEN_PERMISSION_MODES` (`adapters.rs` line 110), the current mode id, and the status of the saved `permission_mode`: `not_set`, `available`, `unavailable` (not reported this time), `forbidden`.
- **Sign-in** (ACP `authenticate` decision, recorded here): alpha does **not** call `authenticate`. An `auth_required` error from `session/new` (JSON-RPC `-32000`, the mock agent's `auth-required` scenario) → stage `initialize` (the last stage that completed), `error_code: "auth_required"`, the reported methods listed verbatim, and the text "Sign in with the agent's own CLI in a terminal, then test again" with the known commands for Claude Code and Codex. Whether AgentDock should call `authenticate` for some method is decided after the owner's walkthrough (P9-2b step 4; README open question 30).
- **Honest permission modes** (T3 Code report, interaction pattern only): the mode selector lists only the ids of the latest successful test; forbidden ids are never listed; a saved mode with status `unavailable` is shown with "This agent did not offer this mode" and one proposal, "Do not set a mode" (AgentDock sends no `session/set_mode`, P3-10 / README open question 23), applied only when the user confirms. There is no automatic fallback to a guessed "strictest" mode: no mode id per adapter is verified before the owner's E2E (P3-10 §11), so none is proposed.
- **`.cmd` shims**: a configured `.cmd` / `.bat` / `.ps1` launch is already refused by validation (`AdapterError` at `adapters.rs` line 237); the screen shows that message and the "Use the detected Node script" action from `adapters_discover`. AgentDock never starts a shim through a shell (repo rule; the T3 report's "launch `.cmd` via the shell" is not adopted, PR description lists the difference).
- **Settings screen** `AdapterSettings`: configured adapters (label, launch target, version from the last test, status chip), "Test connection", the mode selector, "Save" (`adapters_save`), and a "Detected on this computer" list from `adapters_discover` with "Add". The last report per adapter is kept in memory only (re-test after restart).

Non-goals: calling `authenticate`; storing credentials or reading token files; installing or updating agents; showing quota or plan information (CONVENTIONS §6 invariant 7); the Antigravity adapter (P3-12); per-project adapter settings.

## 2. Prerequisites and parallel work

- Prerequisites: P3-6 (`AdapterConfig`, `adapters_*` commands, discovery), P3-10a (mode reading, `FORBIDDEN_PERMISSION_MODES`), P3-7 (`AppState`, data dir).
- Parallel: P1-4, P2-9, P5-5, P6-4.
- Dependants: P3-12 (extends the screen with the Antigravity fields), P8-5a (create-task form lists adapters with their last test status), P9-3 (onboarding step 2), P9-2b.

## 3. Files

New:

- `crates/agentdock-acp/src/adapters/probe.rs` (`AdapterReport`, `ProbeStage`, `ModeStatus`, `connection_test`)
- `crates/agentdock-acp/tests/adapter_probe.rs` (mock agent scenarios `echo`, `modes`, `modes-locked`, `no-modes`, `auth-required`, `hang-init`, `exit-early`)
- `src-tauri/src/commands/adapter_test.rs` (`adapter_test`)
- `src-tauri/tests/fixtures/ipc/adapter_report.json` (`{ "report": <one AdapterReport at stage done>, "stages": [<every ProbeStage>], "mode_statuses": [<every ModeStatus>], "error_codes": [<every code adapter_test returns>] }`; Rust tests `adapter_report_matches_fixture` and `probe_enums_match_fixture` (exhaustive `match`) in `commands/adapter_test.rs`; TS test in `AdapterSettings.test.tsx`; CONVENTIONS §0 rule 10 (a))
- `src/ipc/adapters.ts` (wrappers for the existing `adapters_list`, `adapters_discover`, `adapters_save` and the new `adapter_test`; `AdapterReport`)
- `src/components/AdapterSettings.tsx`, `src/components/AdapterSettings.test.tsx`

Modified: `crates/agentdock-acp/src/adapters.rs` (`pub mod probe;` and re-exports), the registration of `adapter_test` (CONVENTIONS §0 rule 8): `src-tauri/src/commands.rs` (module root, `pub mod adapter_test;`), `src-tauri/src/lib.rs` (`generate_handler!`), `src-tauri/build.rs`, `src-tauri/capabilities/default.json` (`allow-adapter-test`), `src-tauri/tests/command_registration.rs` (`COMMANDS`); `src/App.tsx` (a "Settings → Agents" entry that opens `AdapterSettings`), `src/i18n/messages.ts`.

Crate deps used: agentdock-acp: agentdock-process, serde, serde_json, thiserror, tokio; src-tauri: agentdock-acp, serde, tauri

## 4. Public types and signatures

```rust
// crates/agentdock-acp/src/adapters/probe.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeStage { Spawn, Initialize, NewSession, Done }        // IPC-only: adapter_report.json `stages`
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModeStatus { NotSet, Available, Unavailable, Forbidden }  // IPC-only: adapter_report.json `mode_statuses`
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AdapterReport {
    pub adapter_id: String,
    pub stage: ProbeStage,                       // the last stage that completed
    pub error_code: Option<String>,              // spawn_failed | init_timeout | protocol_error | auth_required | exited | session_failed
    pub agent_name: Option<String>, pub agent_version: Option<String>,   // verbatim from agentInfo, bounded to 200 chars
    pub protocol_version: Option<u16>,
    pub auth_methods: Vec<AuthMethodView>,       // verbatim id and name, bounded
    pub modes: Vec<String>,                      // reported ids minus FORBIDDEN_PERMISSION_MODES
    pub current_mode: Option<String>,
    pub saved_mode: Option<String>, pub saved_mode_status: ModeStatus,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AuthMethodView { pub id: String, pub name: Option<String> }
/// Starts the adapter, runs initialize + session/new in `scratch_cwd`, never prompts, always shuts down.
pub async fn connection_test(cfg: &AdapterConfig, scratch_cwd: &std::path::Path, host_env: &[(String, String)],
    timeout: std::time::Duration) -> AdapterReport;
```

```ts
// src/ipc/adapters.ts — mirrors of P3-11's AdapterReport / ProbeStage / ModeStatus (checked by adapter_report.json)
export const PROBE_STAGES = ['spawn', 'initialize', 'new_session', 'done'] as const;   // = fixture `stages`
export const MODE_STATUSES = ['not_set', 'available', 'unavailable', 'forbidden'] as const; // = fixture `mode_statuses`
export interface AdapterReportView { adapter_id: string; stage: typeof PROBE_STAGES[number]; error_code: string | null;
  agent_name: string | null; agent_version: string | null; protocol_version: number | null;
  auth_methods: { id: string; name: string | null }[]; modes: string[]; current_mode: string | null;
  saved_mode: string | null; saved_mode_status: typeof MODE_STATUSES[number] }
export async function adapterTest(adapterId: string): Promise<AdapterReportView>;
```

## 5. Implementation steps

1. Write the §6 tests.
2. `connection_test`: build the command with `to_command(scratch_cwd)`; spawn; `initialize` (ACP v1; the client capabilities are exactly the ones a task launch would advertise, `client_fs` off); `new_session_info(scratch_cwd)`; collect; `shutdown`. Map failures: spawn error → `spawn_failed`; timeout → `init_timeout`; JSON-RPC `-32000` on `session/new` or a message containing the ACP `auth_required` code → `auth_required`; EOF → `exited`; other → `protocol_error` / `session_failed`. Strings from the agent are length-bounded and passed through as text; no field is parsed for meaning except the mode ids.
3. Saved mode status: `None` → `NotSet`; forbidden (case-insensitive) → `Forbidden`; in the reported ids → `Available`; else `Unavailable`.
4. `adapter_test` command: look up the adapter in `adapters.json` (the path from P1-4's resolver once it is merged, `adapter_file_path` before); remove and recreate `<data_dir>/adapter-test/` (AgentDock's own folder inside its data dir, so it is always empty when the agent starts; never a path the user chose); host env from the process (secrets only by `auth_env_names`, P3-6 rules); one test per adapter at a time (a second call while one runs → `test_running`).
5. `AdapterSettings`: list from `adaptersList()`; each row's "Test connection" → `adapterTest`; the report shows stage, version ("not reported" when null), sign-in methods, modes. Mode selector disabled until a test reached `done`; options = `report.modes` plus "Do not set a mode". `Unavailable` / `Forbidden` saved modes show the warning and the "Do not set a mode" proposal button; saving goes through `adaptersSave` with the edited `AdapterConfig` (P3-6 validation still runs in Rust). Detected list from `adaptersDiscover()` with "Add". All agent-provided strings rendered as text nodes.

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

`src-tauri`: `adapter_report_matches_fixture`, `probe_enums_match_fixture`; `command_registration.rs` gains `adapter_test`. `src/components/AdapterSettings.test.tsx`: mode selector lists exactly `report.modes` plus "Do not set a mode"; an `unavailable` saved mode shows the warning and saving the proposal sends `permission_mode: null`; `auth_required` shows each method name as text and the terminal hint; `PROBE_STAGES` / `MODE_STATUSES` equal the fixture arrays; nothing is saved without a click on "Save".

## 7. Acceptance commands and expected results

```bash
cargo test -p agentdock-acp --test adapter_probe                 # 7 pass
cargo test -p agentdock-desktop --test command_registration      # adapter_test registered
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
