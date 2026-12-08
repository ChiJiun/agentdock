# P3-12: Antigravity CLI (`agy acp`) adapter, experimental (minimum version, forced `default` mode, no orchestrator work on a personal plan)

> **繁中摘要**：擁有者 2026-12-08 決定：Google 的 agent 改走 Antigravity CLI 的 `agy acp`，列為**實驗性** adapter，不擋 alpha、不列入 alpha 必測；Gemini CLI 降為只給付費 API key／企業授權的次要選項（P3-8 已合併，正文不改，只加更正註記）。硬條件全部在 Rust 後端強制：(1) 最低版本 1.5.24（1.5.24 修正了非 strict 模式繞過 `.env`／`.git` 等保護與 Ask 規則的問題）；版本取自 `initialize` 的 `agentInfo.version`，低於 1.5.24 或無法判讀都拒絕啟動（fail closed）。(2) 建立 session 後讀目前模式，不是 `default` 就切回 `default`，並在 log 記錄原本的模式；agent 沒提供 `default` 就拒絕啟動；設定檔的 `permission_mode` 對這個 adapter 只能是 `default`，參數裡的 `--dangerously-skip-permissions` 一律拒絕。(3) 使用者要在設定畫面宣告帳號類型；宣告為個人方案或沒宣告時，後端拒絕用它建立、續跑或重試 task，而且在**每一次** session 啟動（implementation、repair、reviewer，含 resume／retry／repair 重啟）與每一次 orchestrator 送 prompt（repair、review、handoff）之前都再檢查一次，不符就以既有的 `auth_required` 中斷暫停 task，使用者改設定後可續跑或取消（2026-12-09 第 2 輪 review B9）（AgentDock 的每個 task 都由 orchestrator 自動派送 prompt、修復與 review，等同由 orchestrator 派工；官方 FAQ 允許用 ACP 等第三方 UI 包裝，但不允許在第三方軟體中直接使用方案權益或 OAuth token）。(4) agent 在 `_meta.antigravity.autoReview` 宣告的自動審查只記錄、顯示，**絕不**當成人類核准。版本與模式的 runtime 測試放在 orchestrator 的新測試檔 `tests/antigravity_runtime.rs`（acp crate 測不到 orchestrator 的行為，第 2 輪 review B8）。另外：`client_fs` 維持關閉、程序由 Job Object 回收、`session/list` 回報的 cwd 不可信（AgentDock 不使用它）。第 3 輪 review 補充：session 進行中 agy 回報切到非 default 模式時，每次都送 `set_mode("default")` 切回並記錄（不取消當前 turn）；第 4 次或切回失敗就讓 session 以 `agent_mode_reset_failed` 結束。用自訂 adapter id 執行 agy（程式檔名是 `agy`／`agy.exe`，或 `agentInfo.name` 是 Antigravity）會被拒絕，請使用者改用內建項目，硬條件不能靠改名繞過。另補上 `auth_required` 暫停的狀態與出口表，以及 P3-11 `adapter_report.json` 的錯誤碼。預設拆成兩個 PR。模型等級：一般模型實作＋強模型審查。

Issues: #6, #42 | Gate (#51): none (experimental; not an alpha gate, not part of the alpha walkthrough) | Model tier: **S/R**

Size (CONVENTIONS §0 rule 5): about 550 changed lines, so it is **two PRs by default**: PR 1 (`agentdock-acp`: registry entry, version parse, validation, Antigravity detection for custom adapters, probe verdict, the acp tests; ~250) and PR 2 (orchestrator and UI: runtime version and mode handling, `dispatch_allowed`, the `auth_required` exit, `AdapterSettings` / `ApprovalCard` / `InterruptedTaskNotice` text, the runtime tests; ~300).

Line numbers refer to main `30ea8a1` (2026-12-08). External facts were checked on 2026-12-08; each has its source in §8. They change often: re-check them before implementing and write the date in the PR.

## 1. Goal and non-goals

Goals:

- **Registry entry** in `crates/agentdock-acp/src/adapters/discover.rs` `KNOWN` (lines 63–107): id `antigravity`, label "Antigravity CLI (experimental)", `Source::Binary { name: "agy" }`, args `["acp"]`, `auth_env_names: ["GEMINI_API_KEY"]` (the install page says the API key is read only from that variable and that `.env` files are not loaded), note "experimental; needs agy >= 1.5.24". Discovery also looks in `%LOCALAPPDATA%\agy\bin` (the official `install.ps1` installs `agy.exe` there).
- **Minimum version 1.5.24** (hard): after `initialize`, parse `agentInfo.version` as `MAJOR.MINOR.PATCH` plus whether it has a pre-release suffix (a build suffix `+…` is ignored); a pre-release of exactly 1.5.24 (`1.5.24-rc.1`) is **below** the minimum, a pre-release of a higher version (`1.5.25-beta.1`) passes (review round 4); `< 1.5.24`, missing or unparsable → the launch fails with `agent_version_unsupported` and nothing else is sent. The P3-11 connection test shows the same result.
- **Forced `default` mode** (hard): for this adapter `AdapterConfig.permission_mode` must be `Some("default")` (validation error `adapter_mode_fixed` otherwise; the settings screen shows the mode as fixed). P3-10's launch path then always calls `session/set_mode("default")` after `session/new`; before that call, the runtime reads the current mode from the `session/new` answer and, when it is not `default`, writes one `tracing::warn!` line with the adapter id and the original mode id (an id, never user data). If `default` is not among the reported modes → `permission_mode_unavailable` (P3-10, fail closed). Background: 1.5.7 made Auto the default Agent Mode where Auto is supported.
- **Mode kept at `default` during the session (review round 3)**: this follows the owner's decision of 2026-12-08 (agy is experimental, forced back to `default`, version ≥ 1.5.24, no orchestrator dispatch on a personal plan); it uses only ACP `session/set_mode`, applies only to Antigravity sessions (agy), and leaves P3-10's shared mode handling for every other adapter unchanged (record + `mode_drifted`). Whenever an Antigravity session (see the next item for which sessions count) reports a current mode other than `default` (`current_mode_update`, or a mode `config_option_update`; P3-10 records it as `session.config_reported{agent_update}` and the badge shows the drift), the runtime sends `session/set_mode("default")` once for that update, writes one `tracing::warn!` line (adapter id and the reported mode id only), and P3-10 records the result like any `set_mode`. The running turn is not cancelled. If the call fails, or the agent reports a non-default mode a fourth time in the same session, the session ends `failed` with `agent_mode_reset_failed` through the same path as `permission_mode_unavailable` (`session_runtime.rs` 1955–2001), so nothing more is sent in a mode the user did not choose. This goes beyond the reference report (which only asked for the check after `session/new`) and is the Antigravity-only part of #26; other adapters keep P3-10's "record and show the drift" behaviour (#26, V1). It is visible, not hidden: the switch, the re-set and any failure are events and log lines.
- **Custom adapters that run agy get the same rules (review round 3)**: the rules of this packet apply to the built-in id `antigravity`. A config with another id is refused at `adapters_save` with `adapter_requires_builtin` when its program (or Node script) file name is `agy` / `agy.exe` (case-insensitive); and after `initialize`, a session whose `agentInfo.name` (trimmed, case-insensitive) contains `antigravity` or equals `agy` and whose adapter id is not `antigravity` fails with `agent_requires_builtin_entry` before `session/new` ("Use the built-in Antigravity entry in Settings → Agents"). So the version, mode and account-type checks cannot be skipped by renaming the adapter.
- **No bypass flag**: any argument equal to `--dangerously-skip-permissions` (or starting with `--dangerously`) is refused by validation for every adapter (`adapter_forbidden_arg`), not only this one.
- **Account type** (hard): new optional field `AdapterConfig.account_kind` (`personal` | `business` | `api_key` | `agent_platform`), set by the user in `AdapterSettings` with an explanation and the FAQ link. For `antigravity`, `None` or `personal` → `TaskService::create`, `resume` and `retry` refuse with `TaskError::AdapterNotAllowed` (IPC `adapter_not_allowed`): every AgentDock task sends orchestrator prompts and may relaunch repair and reviewer sessions on its own, which this packet treats as orchestrator dispatch. Other adapters ignore the field.
- **Checked at every dispatch, not only at create (review round 2 B9)**: P8-3a launches repair and reviewer sessions and sends repair / review / handoff prompts on its own (T22, T27, T38, the reviewer launch), without going through `create` / `resume` / `retry`; the user may change the account type while a task runs. So one function `dispatch_allowed(adapter_id) -> Result<(), TaskError>` reads the current `AdapterConfig` from the registry each time and is called (a) right before **every** `SessionRuntime::launch` of P8-3a, next to the `TrustGate::check_before_launch` call that P8-3 §1 "Workspace trust" already places before every launch (implementation, repair, reviewer), and (b) right before every prompt the orchestrator sends (`origin: orchestrator` or `handoff`: first prompt, repair, review, commit draft of P8-5b). A refusal at create / resume / retry is `AdapterNotAllowed` with nothing written; a refusal inside a running task neither launches nor sends and goes through `phase_exit(SafetyPause { reason: auth_required, .. })` (an existing `InterruptionReason`, no contract change; if the transition table refuses `auth_required` for actor `orchestrator` in that state, stop and report), with the host message code `adapter_not_allowed`. Exit (CONVENTIONS §0 rule 10 (c)): the task is `interrupted`; `InterruptedTaskNotice` shows "This agent's account type does not allow AgentDock to send it work. Change it in Settings → Agents, then resume, or cancel the task." (en + zh-TW); "Resume task" re-checks (refused again while still personal), "Cancel task" always works.

  | State | What the user sees | What the user presses | Command | Result |
  | --- | --- | --- | --- | --- |
  | `interrupted{auth_required}`, account still `personal` / unset | the notice above, "Resume task", "Cancel task" | "Resume task" | `task_resume` | refused `adapter_not_allowed`, nothing written; the notice stays and says why |
  | same, account changed to `business` / `api_key` / `agent_platform` in Settings → Agents | the same notice | "Resume task" | `task_resume` | `dispatch_allowed` passes; P8-3a's resume (T44) relaunches or re-sends |
  | same, app closed and started again | the same notice after recovery (the state is in the event log) | either button | `task_resume` / `task_cancel` | as the two rows above / `cancelled` |
  | account set back to `personal` between "Resume" and the next launch or prompt | the task returns to the notice | "Resume task" or "Cancel task" | as above | the next `dispatch_allowed` refuses → `interrupted{auth_required}` again, nothing launched or sent |
  | any of the above | — | "Cancel task" | `task_cancel` | `cancelled`, always allowed | User prompts typed in the composer (`origin: user`) are not orchestrator dispatch and are not blocked.
- **autoReview is never an approval**: agy 1.5.25 adds `agentCapabilities._meta.antigravity.autoReview` and the same metadata on tool calls and permission requests in auto / accept-edits modes. AgentDock keeps the raw `_meta` in the recorded tool call / approval request (P2-2 already strips `_meta` from derived capabilities), shows "Agent self-review: <value>" as text on the approval card, and the approval still waits for the user or a policy rule. In `default` mode the metadata should not appear; the test covers it anyway.
- **Process and file access**: `client_fs` stays `false` (P4-6 default); the Job Object ends the process tree (P3-2); AgentDock does not call `session/list`, and a `cwd` reported by the agent is never used as a path.

Non-goals: making agy an alpha requirement; Google sign-in inside AgentDock (the user signs in with `agy` itself, e.g. `agy acp --login` per the CLI ACP page); a "user-only" mode in which a personal-plan user drives agy without orchestrator prompts (V1 if wanted); reading agy's keyring entries; Gemini CLI changes (P3-8, see its 2026-12-08 note).

## 2. Prerequisites and parallel work

- Prerequisites: P3-8 (third-party registry pattern), P3-10a (mode switch after `session/new`, fail closed), P3-11 (connection test and settings screen), P8-3a (`TaskService::create` / `resume` / `retry`, the launch and prompt paths).
- Parallel: P8-5, P8-6, P9-3. Not on the alpha critical path; the release does not wait for it.
- Overlap with open PRs: #149 (P4-4 follow-up) edits `src/components/ApprovalCard.tsx` and `crates/agentdock-orchestrator/tests/approvals_adversarial.rs`; P3-12 starts after #149 is merged and rebases its `ApprovalCard` line on it.

## 3. Files

New:

- `crates/agentdock-acp/tests/antigravity_adapter.rs` (config and parsing only: what `agentdock-acp` can test without the orchestrator)
- `crates/agentdock-orchestrator/tests/antigravity_runtime.rs` (review round 2 B8: the runtime hard conditions; `agentdock-acp` does not depend on the orchestrator, so they cannot be tested there)
- `crates/agentdock-acp/src/adapters/version.rs` (`AgentVersion`, `parse_agent_version`, `meets_minimum`, `MIN_ANTIGRAVITY`)

Modified:

- `crates/agentdock-acp/src/adapters/discover.rs` (`KNOWN` entry, `%LOCALAPPDATA%\agy\bin` in `DiscoverEnv::from_host` `agent_bin_dirs`), `crates/agentdock-acp/src/adapters.rs` (`account_kind` field, `AccountKind`, validation rules `adapter_mode_fixed`, `adapter_forbidden_arg` and `adapter_requires_builtin`, `is_antigravity_agent_name`, `pub mod version;`), `crates/agentdock-acp/src/adapters/probe.rs` (created by P3-11, a prerequisite; version verdict and the custom-adapter detection in `AdapterReport`), `src-tauri/tests/fixtures/ipc/adapter_report.json` (created by P3-11; `error_codes` gains `agent_version_unsupported` and `agent_requires_builtin_entry`), `crates/agentdock-orchestrator/src/session_runtime.rs` (version check and custom-adapter detection after `initialize`; original-mode warning before the P3-10 `set_mode`; the mid-session mode reset and its cap), `crates/agentdock-orchestrator/src/tasks/mod.rs` (`create`, `resume`, `retry` check; `TaskError::AdapterNotAllowed`; `dispatch_allowed` called before every `SessionRuntime::launch` and every orchestrator prompt), `crates/agentdock-orchestrator/src/tasks/prompts.rs` (created by P8-3a; the prompt sender calls `dispatch_allowed` first), `src-tauri/src/commands/tasks.rs` (created by P8-3a, a prerequisite; IPC code `adapter_not_allowed`), `src-tauri/tests/fixtures/ipc/task_view.json` (created by P8-3a; `error_codes` gains `adapter_not_allowed`), `src/ipc/tasks.ts` (created by P8-3a; `TASK_ERROR_CODES`), `src/components/AdapterSettings.tsx` (created by P3-11; account kind selector, fixed mode text), `src/components/ApprovalCard.tsx` (the self-review text line), `src/components/InterruptedTaskNotice.tsx` (created by P8-3a; the `adapter_not_allowed` text for an `auth_required` interruption), `src/i18n/messages.ts`, `crates/agentdock-mock-agent/src/scenarios.rs` and `crates/agentdock-mock-agent/README.md` (scenario `agy-like`: `agentInfo.name` "Antigravity CLI" and `agentInfo.version` from the scenario argument, modes `default`/`accept-edits`/`auto` with current `auto` unless an argument sets another start mode, an optional argument that makes it send `current_mode_update{auto}` N times during a turn or answer `session/set_mode` with an error, and a permission request carrying `_meta.antigravity.autoReview`; README "Shared files" mock-agent rules).
- Ripple (search-driven, CONVENTIONS §0 rule 6; line numbers at `30ea8a1`, orientation only):
  - `AdapterConfig.account_kind` → `rg -n "AdapterConfig \{" crates src-tauri` (every struct literal; README "Shared files" names the known ones).
  - New `AdapterError` variants → `rg -n "AdapterError::" crates src-tauri` (every exhaustive `match`, including the IPC mapping in `src-tauri/src/commands.rs` 75–87) and `rg -n "adapter_forbidden_mode" src` (the TS list of adapter error codes, if one exists by then).
  - `TaskError::AdapterNotAllowed` → `rg -n "TaskError::|TASK_ERROR_CODES|error_codes" crates src-tauri src` (P8-3a's IPC mapping, `task_view.json` and `src/ipc/tasks.ts`, all created by P8-3a; `npm run typecheck` is part of the acceptance).
  - `Scenario::` → `rg -n "Scenario::|every_listed_scenario_parses" crates/agentdock-mock-agent`.
  - New `AdapterReport.error_code` values → `rg -n "agent_version_unsupported|error_code|ADAPTER_REPORT" src-tauri src` (P3-11's fixture `adapter_report.json` and its TS test; `npm run typecheck` and `npm test` are part of the acceptance).

Crate deps used: agentdock-acp: serde, serde_json, thiserror; agentdock-orchestrator: agentdock-acp, agentdock-core, tracing; src-tauri: agentdock-orchestrator, serde, tauri; agentdock-mock-agent: serde_json

## 4. Public types and signatures

```rust
// crates/agentdock-acp/src/adapters/version.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentVersion { pub major: u32, pub minor: u32, pub patch: u32, pub pre: bool }   // pre = has a `-…` suffix
pub const MIN_ANTIGRAVITY: AgentVersion = AgentVersion { major: 1, minor: 5, patch: 24, pre: false };
/// "1.5.26", "v1.5.26", "1.5.26-beta.1" → Some; anything else → None. Pure.
pub fn parse_agent_version(raw: &str) -> Option<AgentVersion>;
/// Pure: (major, minor, patch) above `min`'s, or equal and `!self.pre`. No `Ord` derive (it would rank a pre-release above the release).
pub fn meets_minimum(v: &AgentVersion, min: &AgentVersion) -> bool;

// crates/agentdock-acp/src/adapters.rs — AdapterConfig gains (adds a field to P3-6's struct):
//     #[serde(default, skip_serializing_if = "Option::is_none")] pub account_kind: Option<AccountKind>,
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountKind { Personal, Business, ApiKey, AgentPlatform }   // not IPC-only: part of adapters.json (config file format)
// AdapterError gains (adds variants to P3-6's enum): ModeFixed { required: &'static str }, ForbiddenArg(String),
//     AgentVersionUnsupported { found: Option<String> }

// crates/agentdock-orchestrator/src/tasks/mod.rs — TaskError gains (adds a variant to P8-3a's enum):
//     #[error("this agent cannot be used for AgentDock tasks with the declared account type")] AdapterNotAllowed,
```

## 5. Implementation steps

1. Re-check the facts of §8 (release notes and docs pages); if the minimum version or the mode ids changed, stop and report.
2. Write the §6 tests.
3. `parse_agent_version`, `meets_minimum` and `MIN_ANTIGRAVITY`.
4. Validation (`AdapterConfig::validate`): for id `antigravity`, `permission_mode` must be `Some("default")`; for every adapter, refuse `--dangerously*` arguments.
5. Runtime: after `initialize`, a non-`antigravity` adapter whose `agentInfo.name` matches → `agent_requires_builtin_entry`; for `antigravity`, compare the version → `agent_version_unsupported` (both: the session goes to `failed` exactly like P3-10's `permission_mode_unavailable` path, `session_runtime.rs` 1955–2001, and nothing else is sent); after `session/new`, log the original mode when it is not `default`, then P3-10's `set_mode` runs as for any adapter with a configured mode. During the session, the mode reset of §1 with a per-session counter (4th non-default report or a failed `set_mode` → `failed` with `agent_mode_reset_failed`).
6. `dispatch_allowed(adapter_id)`: load the adapter config from the registry (not a copy cached at task creation); `antigravity` with `account_kind` `None` or `Personal` → `Err(AdapterNotAllowed)`. `TaskService::create` / `resume` / `retry` call it before any event is written. The launch helper that P8-3a uses for every `SessionRuntime::launch` (the place of `TrustGate::check_before_launch`) and the orchestrator's prompt sender call it before acting; inside a running task a refusal → `phase_exit(SafetyPause { reason: auth_required, .. })` as in §1, nothing launched or sent.
7. UI: account kind selector (required for `antigravity`, hidden for others) with the FAQ link as text; the mode shown as "default (fixed for this agent)"; `ApprovalCard` shows the self-review metadata as a text line under the request.
8. Update `docs/compatibility/acp-agents.md` if any fact changed in step 1.

## 6. Tests to write first

`crates/agentdock-acp/tests/antigravity_adapter.rs` and unit tests (no runtime):

| Test | Expected |
| --- | --- |
| `version_parse_table` | `1.5.24` ok; `v1.5.26` ok; `1.5.26-beta.1` → 1.5.26 with `pre`; `1.5`, `abc`, `` → None; `meets_minimum`: `1.5.24-rc.1` → refused, `1.5.25-beta.1` → passes, `1.5.23` → refused |
| `mode_other_than_default_rejected` | config with `permission_mode: "auto"` or `None` for `antigravity` → `ModeFixed` |
| `dangerous_flag_refused_for_every_adapter` | args `["acp", "--dangerously-skip-permissions"]` → `ForbiddenArg` for `antigravity` and for `claude` |
| `custom_adapter_running_agy_refused_at_save` | id `my-agy` with program `C:\x\AGY.EXE` (and `/opt/agy`) → `RequiresBuiltin`; `is_antigravity_agent_name` table: `Antigravity CLI`, ` agy ` → true, `agyle`, `gemini` → false |

`crates/agentdock-orchestrator/tests/antigravity_runtime.rs` (mock scenario `agy-like`, `SessionRuntime` and `ApprovalService` as in P3-10's and P4-3's tests):

| Test | Expected |
| --- | --- |
| `old_or_unknown_version_refused` | `agy-like 1.5.23` → the session ends `failed` with `agent_version_unsupported`; the mock's request log contains no `session/new`; missing `agentInfo` → same |
| `auto_mode_switched_to_default` | `agy-like 1.5.26` (current `auto`) → `session/set_mode("default")` in the mock's request log before any `session/prompt`; one warn log line names `auto`; snapshot `permission_mode: default` |
| `mid_session_auto_is_reset` | `agy-like 1.5.26` started in `default`; during a turn the mock sends `current_mode_update{auto}` → the mock's log has a second `session/set_mode("default")` after it; the turn is not cancelled; one warn line names `auto`; the config snapshot ends at `default` |
| `repeated_mode_switch_fails_session` | the mock reports `auto` four times (or answers the reset `set_mode` with an error) → the session ends `failed` with `agent_mode_reset_failed`; no `session/prompt` after it |
| `custom_adapter_running_agy_gets_same_rules` | id `my-agent` with an ordinary program running scenario `agy-like` (`agentInfo.name` "Antigravity CLI") → `agent_requires_builtin_entry`, no `session/new` in the mock's log |
| `autoreview_is_not_approval` | the scenario's permission request with `_meta.antigravity.autoReview` → the approval stays `pending` until the simulated user answers; no `approval.resolved` with actor `policy` |
| `personal_plan_cannot_create_task` | `account_kind` `None` and `Personal` → `AdapterNotAllowed`, no event; `Business` → created |
| `personal_plan_blocks_resume` | an `interrupted` task, account changed to `Personal` → `resume` → `AdapterNotAllowed`, nothing written |
| `personal_plan_blocks_retry` | a `failed` task, account `Personal` → `retry` → `AdapterNotAllowed`, nothing written |
| `account_changed_to_personal_blocks_repair_relaunch` | `Business` task in `running`; the implementation session is killed (P3-2 helper); account changed to `Personal`; a failing check needs a repair relaunch → no `SessionRuntime::launch`, no repair prompt in the mock's log; the task is `interrupted{auth_required}` with message code `adapter_not_allowed`; after the account is set back to `Business`, "Resume task" relaunches 

`src-tauri`: the task error fixture gains `adapter_not_allowed`; `adapter_report.json` gains the two codes and P3-11's `adapter_report_matches_fixture` passes. `AdapterSettings.test.tsx`: the account selector is shown only for `antigravity`.

## 7. Acceptance commands and expected results

```bash
cargo test -p agentdock-acp --test antigravity_adapter     # 4 pass
cargo test -p agentdock-acp version                         # parse table passes
cargo test -p agentdock-orchestrator --test antigravity_runtime   # 10 pass
cargo clippy --workspace --all-targets -- -D warnings
npm run typecheck && npm test
```

Manual (owner, optional, not an alpha gate): with agy >= 1.5.24 installed and signed in with an account type that allows it, the P3-11 connection test reaches `done`, shows the version and the reported modes, and a test task starts in `default` mode.

## 8. Spec references and porting sources

- Antigravity ACP docs: https://antigravity.google/docs/ide/extensions/acp/ (command `agy` with argument `acp`, ACP v1, auth ids `oauth-personal`, `oauth-business`, `gemini-api-key`, `agent-platform`, `terminal-login`, the `--dangerously-skip-permissions` flag, default false) and https://antigravity.google/docs/cli/acp/ (`agy acp --login`); neither page lists the session modes (checked 2026-12-08).
- Install: https://antigravity.google/docs/cli/install (credentials in the OS keyring, `.env` not loaded, API key only from `GEMINI_API_KEY`); `install.ps1` installs to `%LOCALAPPDATA%\agy\bin\agy.exe`.
- Terms: https://antigravity.google/docs/faq (third-party UIs such as ACP wrappers are allowed; using plan entitlements or OAuth tokens directly in third-party software, or as a raw model proxy, is not).
- Release history (dates from the GitHub Releases API; the CHANGELOG itself has no dates): 1.5.0 (2026-11-04) first `agy acp`, modes default / accept-edits / plan; 1.5.4 adds auto; 1.5.7 Auto becomes the default Agent Mode where supported; 1.5.24 (2026-12-04) fixes non-strict modes (default / accept-edits / auto) bypassing the `.env`, `.git`, `.vscode`, `~/.gemini` protections, Ask rules and `force_ask` hooks; 1.5.25 (2026-12-05) adds `_meta.antigravity.autoReview`; 1.5.26 (2026-12-08) latest. The release URLs are listed in `docs/compatibility/acp-agents.md`.
- Gemini CLI transition: https://developers.googleblog.com/an-important-update-transitioning-gemini-cli-to-antigravity-cli/ (2026-05-19).
- No porting source; Antigravity is closed source (`docs/sources.md`).

## 9. Dependencies

None new.

## 10. Model tier

Standard model implements; strong model reviews (fail-closed paths, approval semantics of the metadata).

## 11. Common mistakes and pitfalls

- Treating an unknown version as "probably new enough".
- Trusting the mode the agent starts in, or skipping `set_mode` when the agent says it is already `default` (send it anyway; it is idempotent).
- Resetting the mode only at session start: the agent (or a slash command typed by the user) can switch it during the session.
- Keying the rules only on the adapter id: a custom entry pointing at `agy` would skip all of them.
- Turning `autoReview: approved` into a policy approval.
- Letting the orchestrator relaunch a repair or reviewer session, or send a repair / review prompt, on a personal plan because the task was created before the account type changed: `dispatch_allowed` runs before every launch and every orchestrator prompt, not only in create / resume / retry.
- Testing runtime behaviour in `agentdock-acp` (it cannot see the orchestrator).
- Passing the user's whole environment so agy reads a different key (P3-6 allowlist only).

## 12. Reviewer checklist

- [ ] Are all three hard conditions enforced in Rust, with runtime tests in the orchestrator?
- [ ] Is `dispatch_allowed` called before every launch (including repair and reviewer relaunches) and every orchestrator prompt, and does a refusal inside a task leave an exit (resume after fixing the setting, or cancel)?
- [ ] Is the original mode logged without user data, and is every later non-default mode reset (with the cap and the failure path tested)?
- [ ] Is a custom adapter that runs agy refused (at save by file name, at launch by `agentInfo.name`)?
- [ ] Is the self-review metadata only displayed?
- [ ] Do the external facts carry their check date and URL?
- [ ] Is agy absent from every alpha gate and from P9-2b's required steps?
