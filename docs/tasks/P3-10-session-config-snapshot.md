# P3-10: Session launch snapshot and explicit permission mode (mode, model, effort, agent version, "ever asked for permission")

> **繁中摘要**：每個 session 啟動時，把「這個 agent 實際用什麼設定在跑」寫成事件：permission mode、model、effort、agent 版本，拿不到的值一律記 `unknown`，不猜、不從文件推。若使用者在 adapter 設定指定了 permission mode，AgentDock 在 `session/new` 之後用 ACP `session/set_mode` 明確設定；agent 沒提供該 mode 就啟動失敗（`launch_failed`），不默默用 agent 的預設值跑。**AgentDock 不呼叫任何改 model 或 effort 的方法**，只讀 agent 回報的值。agent 中途回報 mode／設定變更（`current_mode_update`、`config_option_update`）時再記一筆。另外由事件推導「本 session 收到幾次 permission request」，UI 在「有編輯動作卻從沒問過權限」時提示「agent 可能在自己的 auto／bypass 模式下執行，AgentDock 看不到」。分兩個 PR：**P3-10a**（ACP facade 讀 `modes`／`configOptions`、`set_mode`、mock agent 情境、adapter 設定欄位）、**P3-10b**（SessionRuntime 寫 `session.config_reported`、store 投影、Tauri command 與小型 UI）。模型等級：a 一般模型、b 一般模型實作＋強模型審查。

Issues: #6, #7, #26 | Gate (#51): G2 (real agents), G3 (event log) | Model tier: **a: S; b: S/R**

Line numbers refer to main `3584f3a` unless a line names another commit (README "Status" line). Lines first checked at `bc75159` lie in files that did not change between `bc75159` and `3584f3a`, so they are the same at `3584f3a`.

## 1. Goal and non-goals

Goals:

- After `session/new`, capture what the agent advertised: `modes {currentModeId, availableModes}` and/or `configOptions` (categories `mode`, `model`, `thought_level`). Both are optional in ACP; absent → `unknown`.
- `AdapterConfig.permission_mode: Option<String>`: when set, AgentDock sends `session/set_mode` (or, if the agent exposes the mode only as a `configOptions` entry with category `mode`, `session/set_config_option` for **that entry only**) before the session is reported ready. The value must be one the agent offered; otherwise the launch fails with `Failure{code: "permission_mode_unavailable"}`.
- **Review sessions** (owner decision 2026-12-26): AgentDock picks the mode itself and ignores `AdapterConfig.permission_mode`. It sets `read-only` if the agent offers it, else `default` (exact ids, in `modes` or in a category `mode` config option, whatever the adapter is called), before the brief is sent. An agent that offers neither, or that refuses the switch, gets no brief: the launch fails (`permission_mode_unavailable`, `permission_mode_rejected` or `auth_required`), the task stays in `review` and shows the reason, and "Complete without PR" and "Send back" still work. When the agent leaves that mode, `ModeGuard` (P3-12) sets it again, three times at most; after that, or when the agent refuses, the session ends with `agent_mode_reset_failed`. Reason: left alone, `claude-agent-acp` starts in `auto` and `codex-acp` in `agent`; neither asks before every write, so `decide_reviewer` never saw the reviewer's writes. What stays open: `default` is not read-only, so whatever the agent's own settings allow (allow rules, hooks) still runs without a request, and AgentDock knows the mode only from what the agent reports. A reviewer that asks may also have to wait: a read that no rule allows shows an approval card, and without an answer the request expires or the round reaches its time limit.
- One `session.config_reported{trigger: session_ready}` (P2-8a) in the same transaction as `S02 starting → idle`, and `session.config_reported{trigger: agent_update}` whenever a later `current_mode_update` / `config_option_update` changes one of the four values.
- Session projection: latest snapshot plus `permission_requests_received` (count of `approval.requested{source: acp_permission}` of the session); a Tauri command and a `SessionConfigBadge`.
- Owner-run E2E records, per real agent, which of `modes` / `configOptions` it exposes (compatibility matrix columns).

Non-goals: choosing a default permission mode for the user's implementation and repair sessions (none is chosen; unset = AgentDock does not set one and the badge says so); calling `session/set_config_option` for `model`, `thought_level`, `model_config` or `speed` (never); detecting bypass modes the agent enables by itself (#26, V1); an ACP `authenticate` call.

## 2. Prerequisites and parallel work

- P3-10a: P3-4 (merged facade), P3-3 (mock agent), P3-8 (merged as `30f7ece`, PR #103; the line numbers of `adapters_config.rs` and `adapters/discover.rs` at `bc75159` already include it).
- P3-10b: P3-10a, P3-5b (`SessionRuntime`), P2-8a (event type), P2-5 (projector), P3-7 (`AppState` / `state.ready()` for the `session_config` command, and the registration files it edits).
- Parallel: P3-9, P4-*, P5-4, P6-*.

## 3. Files

Ripple changes are search-driven (CONVENTIONS §0 rule 6): re-run each command below on the current main over `crates`, `src-tauri` and every other workspace member before implementing and before opening the PR, and update every hit; the line numbers are the hits known at `bc75159`, for orientation only.

P3-10a:

- Modified (fixed files): `crates/agentdock-acp/src/client.rs` (`new_session_info`, `set_mode`, `set_mode_config_option`), `crates/agentdock-acp/src/client/events.rs` (view types), `crates/agentdock-acp/src/lib.rs` (re-export the new view types next to `PermissionOptionView`, lines 20–25), `crates/agentdock-acp/src/adapters.rs` (`AdapterConfig` (line 144) gains `#[serde(default)] permission_mode: Option<String>` + validation; `AdapterError` (line 205) gains `ForbiddenMode`), `crates/agentdock-acp/tests/client_mock.rs`, `crates/agentdock-acp/tests/adapters_config.rs`, `crates/agentdock-mock-agent/README.md` (the three scenarios), `docs/compatibility/acp-agents.md` (two new columns, all `not run`).
- Ripple: `AdapterConfig.permission_mode` → `rg -n "AdapterConfig \{" crates src-tauri`: every struct literal adds `permission_mode: None` (known: `crates/agentdock-acp/src/adapters.rs` 328 `builtin_mock` and 527 unit-test `cfg`, `adapters/discover.rs` 187 suggested config, `tests/adapters_config.rs` 44 `adapter()`, `src-tauri/src/commands.rs` 220 test `save_rejects_forbidden_env_and_writes_nothing` and 242 `one_adapter`, on main `bba2620`).
- Ripple: `AdapterError::ForbiddenMode` → `rg -n "AdapterError::" crates src-tauri`: every exhaustive `match` gets an arm (known: `src-tauri/src/commands.rs` 75–87 on main `bba2620` `adapter_error`: `AdapterError::ForbiddenMode => "adapter_forbidden_mode"`, a stable snake_case IPC code like the others; extend its test `error_codes_are_stable_snake_case` (line 175) with it). The other hits are constructors and test assertions.
- Ripple: mock scenarios `modes`, `config-options`, `no-modes` → `rg -n "Scenario::|every_listed_scenario_parses" crates/agentdock-mock-agent`: `Scenario` enum (`scenarios.rs` 19), `parse` (44), `dispatch`, the list in `every_listed_scenario_parses` (598 on main `3584f3a`).

P3-10b:

- New: `crates/agentdock-orchestrator/src/config_snapshot.rs` (pure mapping), `crates/agentdock-store/src/migrations/000N_session_config.sql` (next free number when it merges), `src-tauri/src/commands/session_config.rs`, `src/ipc/sessionConfig.ts`, `src/components/SessionConfigBadge.tsx`, `src/components/SessionConfigBadge.test.tsx`, `src-tauri/tests/fixtures/ipc/session_config_view.json` (`{ "view": <a SessionConfigView with one `reported` and three `unknown` values and `mode_drifted: true`>, "error_codes": [<every IPC code `session_config` returns>] }`; Rust test `session_config_view_matches_fixture` in `commands/session_config.rs`, TS test in `SessionConfigBadge.test.tsx`; P4-6b extends `view` with its fields; CONVENTIONS §0 rule 10 (a)).
- Modified (fixed files): `crates/agentdock-orchestrator/src/session_runtime.rs` (launch step and update mapping), `crates/agentdock-orchestrator/src/acp_map.rs` (`current_mode_update`, `config_option_update` no longer `Ignored`), `crates/agentdock-orchestrator/tests/session_runtime_mock.rs`, `crates/agentdock-store/src/lib.rs` (`MIGRATIONS`, line 93 on main `3584f3a`, gains the migration), `crates/agentdock-store/src/projector/apply.rs` (move `session.config_reported` out of the "no projection row" arm P2-8a put it in, into its own arm), `crates/agentdock-store/src/projector/mod.rs` (the read model: `SessionRow` (line 100), `session_row` (line 188) and the column list of `sessions_of` (line 274) gain the snapshot columns; `read.rs` only reads events), `crates/agentdock-acp/tests/real_agent_e2e.rs` (on main; P3-6 / P3-8 put it there, not in the orchestrator: one `#[ignore]` test per agent), the registration of `session_config` (CONVENTIONS §0 rule 8): `src-tauri/src/commands.rs` (module root, `pub mod session_config;`), `src-tauri/src/lib.rs` (`generate_handler!`), `src-tauri/build.rs` (AppManifest), `src-tauri/capabilities/default.json` (`allow-session-config`), `src-tauri/tests/command_registration.rs` (new if no earlier packet created it, README "Shared files"; `COMMANDS` gains `session_config`), `src/i18n/messages.ts`, `src/ipc/contract.ts` and `src/ipc/contract.test.ts` (P3-10b; new if no earlier packet created them, README "Shared files": `CONFIG_VALUE_STATUSES` ↔ `/$defs/ConfigValue/properties/status` and `CONFIG_VALUE_SOURCES` ↔ `/$defs/ConfigValue/properties/source`, both added by P2-8a, P2-8 §4 lines 103–106; CONVENTIONS §0 rule 10 (a)).
- Ripple: `SessionRow` gains columns → `rg -n "SessionRow \{|FROM sessions" crates src-tauri`: every literal and column list (known: `projector/mod.rs` 100, 189, 275).
- Ripple: `SessionConfig.permission_mode: Option<String>` (P3-5b's type, `session_runtime.rs` 118 on main since `3584f3a`) → `rg -n "SessionConfig \{" crates src-tauri`: every literal adds it (README "Shared files", P3-5b item).
- Ripple: the migration, if it is the first to land (README "Shared files") → `rg -n "MIGRATIONS\[0\]|user_version|version, 2|pre-v2|supported, 1" crates src-tauri` (known: `crates/agentdock-store/tests/lock_and_migrate.rs` 114–121, 212, 214, 217, 226, 254, 270, 293; `src/projector/lifecycle.rs` 1388).

Crate deps used: agentdock-acp: agent-client-protocol, serde, serde_json; agentdock-mock-agent: serde_json; agentdock-orchestrator: agentdock-acp, agentdock-core, serde_json; agentdock-store: agentdock-core, rusqlite; src-tauri: agentdock-core, agentdock-store, serde, tauri

## 4. Public types and signatures

```rust
// crates/agentdock-acp/src/client/events.rs
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeView { pub id: String, pub name: String }
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigOptionView {
    pub id: String, pub category: Option<String>,   // not IPC: ACP wire values ("mode" | "model" | "thought_level" | other | None)
    pub current_value: Option<String>,               // select options only; boolean options → None
    pub values: Vec<String>,                         // select values, flattened from groups
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSessionInfo {
    pub id: AcpSessionId,
    pub current_mode: Option<String>, pub available_modes: Vec<ModeView>,   // from `modes`
    pub config_options: Vec<ConfigOptionView>,                              // from `configOptions`
}

// crates/agentdock-acp/src/client.rs
impl AcpConnection {
    /// session/new and the optional `modes` / `configOptions` of its response. `new_session` stays as a thin wrapper
    /// returning only the id (P3-5b keeps compiling).
    pub async fn new_session_info(&self, cwd: &Path) -> Result<NewSessionInfo, AcpError>;
    /// session/set_mode. Caller must pass an id from `available_modes` (Err(OptionNotOffered) otherwise, nothing sent).
    pub async fn set_mode(&self, session: &AcpSessionId, mode_id: &str) -> Result<(), AcpError>;
    /// session/set_config_option for an option whose category is "mode". Any other category → Err(OptionNotOffered).
    pub async fn set_mode_config_option(&self, session: &AcpSessionId, config_id: &str, value: &str) -> Result<(), AcpError>;
}

// crates/agentdock-acp/src/adapters.rs (on main, line 144)
pub struct AdapterConfig { /* existing fields */   // extends P3-6's struct: one field added, not a new type
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,   // 1..=128 chars; see validation below
}

// crates/agentdock-orchestrator/src/config_snapshot.rs  (pure)
pub fn snapshot_at_ready(init: &agentdock_acp::InitializeInfo, info: &agentdock_acp::NewSessionInfo,
                         requested: Option<&str>) -> agentdock_core::payload::SessionConfigReportedPayload;
/// Applies one raw `session/update` object; returns Some(new payload) only when one of the four values changed.
pub fn apply_update(prev: &SessionConfigReportedPayload, update: &serde_json::Value) -> Option<SessionConfigReportedPayload>;
```

```ts
// src/ipc/sessionConfig.ts (P3-10b) — enum values from src/ipc/contract.ts (CONVENTIONS §0 rule 10 (a)), never retyped here
import { type ConfigValueStatus, type ConfigValueSource } from './contract';
// checked by session_config_view.json (CONVENTIONS §0 rule 10 (a)); the one Rust definition is P2-8 §4 "Rust names"
export type ConfigValue = { status: Extract<ConfigValueStatus, 'reported'>; value: string; source: ConfigValueSource } // mirror of P2-8a's Rust `ConfigValue`
                        | { status: Extract<ConfigValueStatus, 'unknown'> };          // = P2-8a `ConfigValue` (P2-8 §4 lines 103–106)
export interface SessionConfigView { permission_mode: ConfigValue; model: ConfigValue; effort: ConfigValue; agent_version: ConfigValue;
  requested_permission_mode?: string; mode_drifted: boolean; permission_requests_received: number; edits_without_permission: boolean; }
// IPC-only: authority = the error → code mapping of `session_config` (step 6); mirrored by session_config_view.json `error_codes`
export const SESSION_CONFIG_ERROR_CODES = [/* exactly the fixture's error_codes */] as const;
export function isSessionConfigView(v: unknown): v is SessionConfigView;
export async function sessionConfig(sessionId: string): Promise<SessionConfigView>;
```

Value mapping (`ConfigValue` of P2-8a):

| Field | Source, in order | Otherwise |
| --- | --- | --- |
| `permission_mode` | `modes.currentModeId` (`acp_session_modes`); else the `configOptions` entry with category `mode` (`acp_config_options`) | `unknown` |
| `model` | `configOptions` entry with category `model`, `currentValue` | `unknown` |
| `effort` | `configOptions` entry with category `thought_level`, `currentValue` | `unknown` |
| `agent_version` | `initialize` `agentInfo.version` (`acp_agent_info`) | `unknown` |

Never derived from adapter id, executable name, package version on disk, environment variables or documentation.

## 5. Implementation steps

### P3-10a

1. Write the §6 P3-10a tests.
2. `new_session_info`: parse `modes` and `configOptions` from the `session/new` response. If the pinned SDK (P3-1) exposes them only behind an `unstable_*` feature, **do not enable it**: read them from the raw response JSON with the same tap technique `initialize` uses (`InitTap`, `struct InitTap` at client.rs ~line 677). If neither works, stop and report (do not guess).
3. `set_mode` / `set_mode_config_option`: validate against the last `NewSessionInfo` of that session, send, await the response (timeout = `AcpTimeouts::new_session`).
4. `AdapterConfig::validate`: `permission_mode` 1..=128 chars, no control characters; reject (case-insensitive) the bypass ids already named in P3-6 §11 — `bypassPermissions`, `agent-full-access` — with a new `AdapterError::ForbiddenMode` (alpha keeps APR-11 honest: AgentDock never itself puts an agent into a mode where it stops asking).
5. Mock agent scenarios: `modes` (`session/new` returns `modes{currentModeId:"ask", availableModes:[ask, code]}`, accepts `session/set_mode`, then on the first prompt sends `current_mode_update{currentModeId:"code"}`); `config-options` (returns `configOptions` with categories `mode`, `model`, `thought_level`; records every `session/set_config_option` call and prints them in its final message so tests can assert none touched `model`/`thought_level`); `no-modes` (neither field).
6. Compatibility matrix: add columns `session modes` and `config options` (`not run` for real agents).

### P3-10b

1. Write the §6 P3-10b tests.
2. `SessionRuntime::launch`, between `new_session` and S02 (P3-5 §5 step 4.5): call `new_session_info`; if `cfg.permission_mode` (copied from the adapter; for a review session `config_snapshot::reviewer_mode` instead, and for a built-in Antigravity id always `default`) is `Some(m)`: `m` in `available_modes` → `set_mode`; else a `configOptions` mode entry offering `m` → `set_mode_config_option`; else → S03 `launch_failed` with `Failure{code: "permission_mode_unavailable", message: "<adapter> does not offer mode <m>"}` (§5A row A5, outcome `failed`). A `set_mode` error → the same S03 with code `permission_mode_rejected`, or `auth_required` when the agent asks for a sign-in.
3. One transaction: `session.config_reported{trigger: session_ready, requested_permission_mode}` (actor adapter) then `S02` (P3-5 unchanged otherwise). After a successful `set_mode(m)` the snapshot records `permission_mode = reported m (acp_session_modes)`; after a successful `set_mode_config_option(mode_id, m)` it records `permission_mode = reported m (acp_config_options)` (the source names the mechanism that set the value, never `acp_session_modes` for a config option); the agent's own later `current_mode_update` / `config_option_update` wins over it. Known limitation (kept for alpha): the value recorded after a successful set is the one AgentDock asked for and the agent accepted without error, not one the agent reported back, because the `session/set_mode` response carries no mode and an agent is not required to send `current_mode_update` afterwards (waiting for one could leave the snapshot without a mode). An agent that accepts the request but runs in another mode shows its real mode only through a later update, and `mode_drifted` (step 6) shows the difference to `requested_permission_mode` then.
4. Event loop: `current_mode_update` / `config_option_update` → `config_snapshot::apply_update` → `Some` → write `session.config_reported{trigger: agent_update}` (flush text first, like any non-text event). `available_commands_update`, `session_info_update`, `notice` stay ignored.
5. Store: migration adds `sessions.config_snapshot_json` (latest payload) and `sessions.permission_requests_received` (incremented by the projector on `approval.requested{source: acp_permission}` of the session). `Store::session_config(session_id)`.
6. Tauri `session_config(session_id) -> SessionConfigView { permission_mode, model, effort, agent_version (each the P2-8a `ConfigValue` of the latest snapshot, serialized unchanged: `{ status: "reported", value, source }` or `{ status: "unknown" }`; the TS type is in §4), requested_permission_mode?, mode_drifted: bool, permission_requests_received, edits_without_permission: bool }`. `mode_drifted` = requested is set and the latest reported mode differs. `edits_without_permission` = the session has at least one `session.tool_call` with kind `edit`/`delete`/`move` and `permission_requests_received == 0`.
7. `SessionConfigBadge`: one line "Mode · Model · Effort · Agent version" with `unknown` shown as "Unknown" / 「未知」; when `requested_permission_mode` is absent, "Mode not set by AgentDock"; when `mode_drifted`, "The agent changed its mode"; when `edits_without_permission`, "This session edited files without ever asking for permission. The agent may be running in its own auto or bypass mode; AgentDock cannot see or enforce that." (en + zh-TW, text nodes only).

**Accepting rules for this packet's writes** (CONVENTIONS §0 rule 10 (b)): `session.config_reported` — P2-8 §5 line 168: `trigger: session_ready` only while the session is `starting` and immediately followed, in the same transaction, by that session's `S02 starting → idle` (the validator checks the next event; the store checks `starting`); `trigger: agent_update` only while the session is `idle`, `active` or `awaiting_permission`; the payload shape is P2-8 §4. Nothing else must follow it.

## 6. Tests to write first

P3-10a (`client_mock.rs` / `adapters_config.rs`):

| Test | Expected |
| --- | --- |
| `new_session_info_reads_modes` | scenario `modes` → `current_mode == Some("ask")`, two modes |
| `new_session_info_reads_config_options` | scenario `config-options` → three options with their categories and current values |
| `no_modes_is_empty_not_error` | scenario `no-modes` → `current_mode == None`, empty lists |
| `set_mode_rejects_unoffered_id` | `set_mode(.., "yolo")` → `Err(OptionNotOffered)`; mock saw no `session/set_mode` |
| `set_mode_config_option_refuses_model_category` | → `Err(OptionNotOffered)` for a `model` option |
| `permission_mode_validation` | `bypassPermissions`, `AGENT-FULL-ACCESS` → `ForbiddenMode`; 129 chars → error; `default` ok |

P3-10b (`session_runtime_mock.rs`; `config_snapshot` unit tests):

| Test | Expected |
| --- | --- |
| `snapshot_written_with_s02_in_one_tx` | scenario `modes`, no requested mode → `session.config_reported{session_ready, permission_mode: reported "ask"}` at seq n, S02 at n+1; no `requested_permission_mode` |
| `requested_mode_is_set_before_ready` | adapter `permission_mode: "code"` → mock saw `session/set_mode{code}` before S02; snapshot `requested_permission_mode: "code"`, `permission_mode: "code"` |
| `requested_mode_via_config_option_reports_its_source` | scenario `config-options` (no `modes`; its `mode` entry offers the requested value), adapter `permission_mode` set to that value → mock saw `session/set_config_option` for the `mode` id before S02, no `session/set_mode`; snapshot `requested_permission_mode` = the value, `permission_mode` = reported value with `source: acp_config_options` |
| `unoffered_mode_fails_launch` | `permission_mode: "plan"` with scenario `modes` → S03 `launch_failed`, `error.code == "permission_mode_unavailable"`; no S02 |
| `unknown_values_recorded_as_unknown` | scenario `no-modes` and an `initialize` without `agentInfo` → all four `status: unknown`, no `value` keys |
| `never_sets_model_or_effort` | scenario `config-options` → mock's recorded `set_config_option` calls contain no `model` / `thought_level` id |
| `agent_mode_change_recorded_once` | `modes` scenario sends `current_mode_update{code}` → one `trigger: agent_update` event; a repeated identical update writes nothing |
| `permission_request_count_projected` | scenario `permission` → `permission_requests_received == 1` |
| `edits_without_permission_flag` | scripted edit tool call without a permission request → `edits_without_permission == true` |

P3-10b — `config_snapshot` unit tests in `crates/agentdock-orchestrator/src/config_snapshot.rs` (`#[cfg(test)] mod tests`, 3 tests): `modes_win_over_config_option_mode` (both present → `source: acp_session_modes`), `config_option_mode_used_without_modes` (→ `acp_config_options`), `apply_update_ignores_identical_values` (same mode again → `None`).

`SessionConfigBadge.test.tsx` (data from `session_config_view.json`'s `view`, fields overridden with values from `CONFIG_VALUE_STATUSES` / `CONFIG_VALUE_SOURCES`): `unknown_values_say_unknown`, `mode_not_set_notice`, `drift_and_bypass_warnings_are_text`, `ipc_fixture_matches_types` (the fixture `view` satisfies the `SessionConfigView` type guard; the error codes `src/ipc/sessionConfig.ts` exports equal the fixture's `error_codes` as a set). `contract.test.ts` gains the `CONFIG_VALUE_STATUSES` and `CONFIG_VALUE_SOURCES` rows.

Command registration (CONVENTIONS §0 rule 8): P3-10b adds `session_config` to `COMMANDS` in `src-tauri/tests/command_registration.rs`.

## 7. Acceptance commands and expected results

```bash
cargo test -p agentdock-desktop --test command_registration       # P3-10b: every_command_is_registered passes with session_config
cargo test -p agentdock-acp --test client_mock -- --test-threads=1        # P3-10a: previous count + 5
cargo test -p agentdock-acp --test adapters_config                        # P3-10a: + 1
cargo test -p agentdock-orchestrator --test session_runtime_mock -- --test-threads=1   # P3-10b: previous count + 9
cargo test -p agentdock-orchestrator --lib config_snapshot::             # P3-10b: the 3 unit tests above (the 9 runtime tests run in the session_runtime_mock line)
npm test                                                                  # 4 new tests (plus mirrors_equal_schema_enums if P3-10b creates contract.test.ts)
cargo test -p agentdock-desktop session_config_view_matches_fixture       # P3-10b: 1 pass
npm run typecheck                                                         # the IPC code `adapter_forbidden_mode` is typed (CONVENTIONS §0 rule 6)
python -B -I docs/contracts/validate_fixtures.py
cargo clippy --workspace --all-targets -- -D warnings                     # every test target of every workspace member compiles (§3 ripple hits)
```

Owner only: `*_reports_config_snapshot` (`#[ignore]`) for claude, codex, gemini, grok; fill the two matrix columns. No model may claim these ran.

## 8. Spec references and porting sources

- P2-8a (`session.config_reported`, `ConfigValue`), P3-5 §5 step 4 (launch order), P4-3 §5A row A5 (S03 with outcome `failed`).
- ACP v1 Session Modes and Session Config Options (checked 2026-12-03): https://agentclientprotocol.com/protocol/v1/session-modes, https://agentclientprotocol.com/protocol/v1/session-config-options. Whether the pinned Rust SDK exposes `configOptions` as stable is **not verified**; step P3-10a.2 handles both cases.
- Research report line 113 (Qwen #11887: an unset mode ran in auto and never sent permission requests; Anthropic postmortem: version needed to compare regressions).
- P3-6 §11 (bypass ids `bypassPermissions`, `agent-full-access`; `INITIAL_AGENT_MODE` already forbidden in `extra_env`); ADR-0002 APR-11.
- Mode ids, read from the source of the installed packages on 2026-12-26 (other versions not read): `claude-agent-acp` 0.107.0 offers `default`, `acceptEdits`, `plan` and, where available, `auto` and `bypassPermissions`, and starts in `auto` when the user's settings name no mode and `auto` is available; `codex-acp` 2.6.0 offers `read-only`, `workspace-write`, `agent` and `agent-full-access`, starts in `agent`, and reports a later change with `config_option_update` only (so `ModeGuard` sees it, but the snapshot, whose mode came from `modes`, does not show it). The owner-run E2E is still to record both.

## 9. Dependencies

None.

## 10. Model tier

P3-10a S. P3-10b S/R: the launch-order change touches P3-5's persist-then-act ordering.

## 11. Common mistakes and pitfalls

- Guessing values: `model` from the adapter id, `effort` "default", version from `package.json` on disk. Everything not reported is `unknown`.
- Calling `set_config_option` to "normalize" effort or model: forbidden by the owner's rule ("do not change the agent's default effort").
- Setting the mode after S02: the first prompt could run in the agent's default mode. Set it before the session is ready.
- Falling back silently when the requested mode is missing: the user asked for a specific mode; fail the launch.
- Writing a new snapshot for every `config_option_update` even when nothing of the four values changed: event noise.
- Believing `ForbiddenMode` blocks every bypass mode. **Known limitation**: it rejects only the two ids P3-6 §11 verified (`bypassPermissions`, `agent-full-access`). The bypass or auto-approve mode ids of Gemini, Grok and other adapters are not verified, so a user can still configure one of them as `permission_mode`. Extend the list only after the owner's E2E records each adapter's mode ids (README open question 23, the PR #113 item "permission mode id per adapter"); do not add guessed ids.
- Treating `permission_requests_received == 0` as proof of a bypass mode: it is a hint shown only together with file edits, worded as "may".

## 12. Reviewer checklist

- [ ] Is `session.config_reported{session_ready}` committed in the same transaction as S02, after any `set_mode`?
- [ ] Is there any call path that sets `model`, `thought_level` or any non-`mode` config option?
- [ ] Is every unreported value `unknown`, never inferred?
- [ ] Does an unoffered or rejected requested mode end in S03 with the documented failure code?
- [ ] Are the bypass ids rejected in adapter validation, and is the badge wording a hint, not a claim?
- [ ] Were the §3 search commands re-run on the current main (scope `crates`, `src-tauri` and every workspace member) and every hit updated, including `src-tauri/src/commands.rs`, and does `cargo clippy --workspace --all-targets -- -D warnings` pass?
