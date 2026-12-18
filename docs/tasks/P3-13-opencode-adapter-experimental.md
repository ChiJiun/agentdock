# P3-13: opencode (`opencode acp`) adapter, experimental (V2 only, minimum 2.6.0, arguments fixed to `acp`, AgentDock-injected "ask for every tool" config, forced `build` mode)

> **繁中摘要**：以實驗性 adapter 接入 opencode V2，只透過 `opencode acp` 的 stdio 驅動；不 fork、不嵌入 opencode 程式碼，AgentDock 自己不啟動 `opencode serve`／`service`／`web` 或任何 HTTP server（H10、CVE-2026-22812）。**注意**：opencode v2.6.0 的 `opencode acp` 內部會自己起一個私有 HTTP server（原始碼 `lib.rs` 第 1 行；帶每次隨機的 32 bytes 密碼），所以 §5 第 1 步要先實測它只聽 loopback、未帶密碼被拒、CORS 不寬鬆，任一項不成立就停下回報，不實作。不代管登入（使用者在終端機執行 `opencode auth login`），不顯示假的額度。硬條件全部在 Rust 強制：(1) 版本取自 `initialize` 的 `agentInfo.version`，低於 2.6.0（含 V1 的 1.x）或無法判讀就拒絕（沿用 P3-12 的 `agent_version_unsupported`）；(2) 參數只能是 `["acp"]`，`--auto`（P4-7 Q9 指定由本包拒絕）、`serve`、`--port` 等一律 `adapter_forbidden_arg`；(3) opencode V2 預設權限是「全部允許」（只有讀 `.env` 會問），不設定的話幾乎不會送 `session/request_permission`，所以 AgentDock 啟動時一律注入固定的 `OPENCODE_CONFIG_CONTENT`（所有工具都 ask），使用者不能用 `extra_env`／`auth_env_names` 傳任何 `OPENCODE_*` 變數；設定畫面與啟動預覽會明示這件事，不是隱藏攔截；(4) 模式固定為 `build`（實測只有 `build`／`plan`），session 中途被切走就切回（沿用 P3-12 的機制）；(5) 自訂 adapter 執行 opencode 會被拒絕，要用內建項目；(6) opencode session 的權限請求不提供「Always allow」（它會把規則存進 opencode 自己的設定，之後的請求就不會再到 AgentDock），這是對 P4-5a「選項原樣顯示」的刻意偏離。另外：`session/prompt` 回 `-32000`（ACP auth_required）時，session 以 `agent_auth_required` 結束、task 進入 `interrupted{auth_required}`（對所有 adapter 生效），提示使用者登入後按「繼續任務」。偵測涵蓋 npm `@opencode/cli`（V2；V1 是 `opencode-ai`，不提供）、nvm 全域目錄、`%APPDATA%\npm`、`NPM_CONFIG_PREFIX`、官方安裝腳本的 `%USERPROFILE%\.opencode\bin`。預設拆兩個 PR。放在 alpha 之後（V1 候選），**協調者代決，待擁有者確認**。模型等級：PR 1 一般模型實作＋強模型審查；PR 2 強模型。

Issues: #6, #42, #8 | Gate (#51): none (experimental; V1 candidate after the alpha release, not part of the alpha walkthrough) | Model tier: PR 1 **S/R**; PR 2 **St**

Size (CONVENTIONS §0 rule 5): about 650 changed lines without fixtures, so it is **two PRs by default**: PR 1 (`agentdock-acp` and `agentdock-policy` data: registry entry and discovery, argument and environment rules, injected config, version minimum, custom-adapter detection, trust rules, recorded fixtures, the acp tests and the opt-in E2E; ~330) and PR 2 (orchestrator and UI: runtime version and mode handling for `opencode`, the `auth_required` interruption, no `allow_always` for opencode sessions, mock scenario `opencode-like`, `AdapterSettings` / `InterruptedTaskNotice` text, the runtime tests, the ACP kind record; ~320).

Line numbers refer to main `a60a38a` (2026-12-18). External facts were checked on 2026-12-18; each has its source in §8. opencode released 2.6.0, 2.6.1 and 2.6.3 within one day (2026-12-17), so re-check them before implementing and write the date in the PR.

Coordinator decisions (協調者代決，待擁有者確認, 2026-12-18): this packet is experimental and placed after the alpha release; the "ask for every tool" config is injected by AgentDock; `allow_always` is not offered for opencode sessions; the prompt `auth_required` mapping applies to every adapter; the mode is fixed to `build` (no `plan`). The owner can overturn each one.

## 1. Goal and non-goals

Goals:

- **Registry entry** in `crates/agentdock-acp/src/adapters/discover.rs` `KNOWN` (lines 86–128): id `opencode`, label "opencode (experimental)", args `["acp"]`, `auth_env_names: []` (opencode signs in with `opencode auth login` and keeps its own credentials; the built-in `opencode/*` models answered `session/new` without any sign-in in the 2026-12-18 probe; a user who uses a provider key adds its name by hand), note "experimental; needs opencode V2 >= 2.6.0".
- **Detection** (new private `Source::NpmNative`, because the npm bin of `@opencode/cli` is a native executable, `bin/opencode.exe`, not a Node script; P3-8's `Source::Npm` would start it with `node`):
  - npm: every root of `DiscoverEnv::npm_global_roots` (lines 139–162; already covers `NPM_CONFIG_PREFIX`, the user and global npmrc `prefix`, the prefix of the `node` on `PATH`, `%NVM_SYMLINK%\node_modules`, `%NVM_HOME%\installs\<version>\node_modules`, the nvm `.shim` fallback and `%APPDATA%\npm\node_modules`); `<root>/@opencode/cli/package.json` must have `name` `@opencode/cli`, a `bin.opencode` that stays inside the package (same checks as `read_package`, lines 555–595) and a `version` that `parse_agent_version` reads and that meets `MIN_OPENCODE`; the candidate is `Launch::Executable { program: <canonical bin path> }` (no `node` needed).
  - binary: `opencode.exe` / `opencode` on an absolute `PATH` entry and in a new vendor directory `%USERPROFILE%\.opencode\bin` (`$HOME/.opencode/bin` on Unix; the V2 install script's `INSTALL_DIR`), added to `agent_bin_dirs` (lines 240–244). The version is unknown here; the candidate's label says "version checked when it starts" and the runtime check of §1 decides.
  - The same install is not offered twice: a `PATH` or vendor hit inside a prefix whose `@opencode/cli` package was already found (npm's link next to `node_modules`, e.g. the probe's `...\nvm\.nodejs\opencode.EXE`) is skipped; a second independent install becomes `opencode-2` (P3-8 numbering, one counter for both lookups).
  - **V1 vs V2**: V1 is the npm package `opencode-ai` (latest 1.19.6) and V2 is `@opencode/cli` (latest 2.6.3); both install a command named `opencode`. Discovery never offers `opencode-ai`; a V1 binary found on `PATH` is offered like any binary and refused at its first start by the version check (`agent_version_unsupported`, text "opencode 1.x is not supported. Install opencode V2 2.6.0 or later (`npm install -g @opencode/cli`)."; zh-TW 「不支援 opencode 1.x。請安裝 opencode V2 2.6.0 以上（`npm install -g @opencode/cli`）。」).
- **Minimum version 2.6.0** (hard; the version the 2026-12-18 probe ran): after `initialize`, `agentInfo.version` through P3-12's `parse_agent_version` / `meets_minimum` with `MIN_OPENCODE`; lower, pre-release of 2.6.0, missing or unparsable → the launch fails with `agent_version_unsupported` and nothing else is sent (P3-12's path, extended from one adapter id to the table `minimum_version`). The P3-11 connection test shows the same result.
- **Arguments fixed to `["acp"]`** (hard; P4-7 Q9 assigns opencode's `--auto` to this packet): for an opencode id (`opencode` or `opencode-<n>`), `AdapterConfig::validate_static` refuses any argument list other than exactly `["acp"]`: an extra or different argument → P3-12's `ForbiddenArg(<that argument>)` (IPC `adapter_forbidden_arg`), an empty list → `BadArg`. This refuses `--auto` / `--auto=…` (an allow-all switch of `opencode` and `opencode run`; `opencode acp` itself answers "Unrecognized flag: --auto" today, which may change), `run`, `serve`, `web`, `service`, `--port`, `--hostname`, `--server`, `--standalone`, `--login` and `--print-logs` (stderr logs are a debugging aid for the owner's spike, not a saved setting). An allow-list, not a deny-list, because the next allow-all flag would pass a deny-list.
- **Every tool asks: AgentDock injects a fixed opencode config** (hard): opencode V2 starts each agent with a policy that allows everything except reading `.env` / `.env.*` (permissions page), so without a config it sends almost no `session/request_permission`, and AgentDock cannot see its file and shell work otherwise (opencode does not use the client `fs/*` or `terminal/*` methods: no such call in `packages/cli-rs/crates/acp/src` at v2.6.0). For an opencode id, `AdapterConfig::to_command` appends `("OPENCODE_CONFIG_CONTENT", OPENCODE_FORCED_CONFIG)` as the **last** `extra_env` pair (P3-2's `child_env`, `crates/agentdock-process/src/env.rs` 86–113, lets the last entry win and starts the child from an empty environment). `OPENCODE_FORCED_CONFIG` is a constant: top-level `permissions` and `agents.build.permissions` both `[{"action": "*", "resource": "*", "effect": "ask"}]` (agent rules are evaluated after global rules, and a project file can set `agents.build.permissions`). In opencode's loader the `OPENCODE_CONFIG_CONTENT` document ranks above the global and every project file and below only managed settings (`packages/core/src/config.ts` 423–432 at v2.6.0); that the injected rules win over a project's `allow` rules is **not yet observed** and is the gate of §5 step 1. `launch_preview` (line 389) lists the name `OPENCODE_CONFIG_CONTENT` (never the value) so the change shows in the save confirmation; `AdapterSettings` says "AgentDock starts opencode with a setting that makes it ask before every tool, so its requests reach AgentDock's approval cards." (zh-TW 「AgentDock 啟動 opencode 時會加上一項設定，讓它每次使用工具前都先詢問，請求才會送到 AgentDock 的核准卡。」). This is visible configuration of the agent's own permission engine, not interception (AGENTS.md "no hidden model or tool interception").
- **No user `OPENCODE_*` variables** (hard): `FORBIDDEN_PREFIXES` (`crates/agentdock-acp/src/adapters.rs` 129) gains `OPENCODE_`, so `auth_env_names` and `extra_env` refuse every `OPENCODE_*` name for every adapter (`ForbiddenEnv`). opencode reads `OPENCODE_CONFIG`, `OPENCODE_CONFIG_DIR`, `OPENCODE_DISABLE_PROJECT_CONFIG`, `OPENCODE_PASSWORD`, `OPENCODE_DB` and more (`packages/cli/src/server-process.ts` 89–150 at v2.6.0; only `OPENCODE_DB` is documented), any of which could point it at another config.
- **Forced `build` mode** (hard): opencode reports its modes only as the `configOptions` entry of category `mode` (ids `build`, `plan`; no `modes` field). For an opencode id `permission_mode` must be `Some("build")` (P3-12's `ModeFixed { required: "build" }`, IPC `adapter_mode_fixed`, through the table `forced_mode`); P3-10's launch path sets it after `session/new`, and P3-12's mid-session reset (re-set on every reported drift, `agent_mode_reset_failed` on the 4th drift or a failed set) applies to opencode sessions too. `build` because a project can add primary agents (each one becomes a mode) with their own permission rules, and `plan` adds nothing AgentDock needs in alpha (P8-3b's reviewer is read-only through its own wrapper).
- **Custom adapters that run opencode get the same rules**: P3-12's `adapter_requires_builtin` (at `adapters_save`) also fires for a program whose file stem (case-insensitive, `.exe` removed) is `opencode` or `opencode2` (both are `bin` names of `@opencode/cli`) when the id is not an opencode id; P3-12's `agent_requires_builtin_entry` (after `initialize`) also fires when `agentInfo.name` trimmed equals `OpenCode` (ASCII case-insensitive) and the id is not an opencode id.
- **Permission requests always reach the approval card**: opencode offers `once` (`allow_once`), `always` (`allow_always`, only when its request carries save patterns) and `reject` (`reject_once`), and treats anything else as reject (`permission.rs` 42–88 at v2.6.0). An "Always allow" answer is saved by opencode as a project-scoped `allow` rule, so later matching requests would never reach AgentDock. For a session whose adapter id is an opencode id, `prepare` (`crates/agentdock-orchestrator/src/approvals.rs` 1549; the recorded options are built at 1620–1660) drops every option of kind `allow_always` before recording, so neither the user nor a policy rule can send it. This deviates from P4-5a's "options verbatim" for this adapter only (§11).
- **Sign-in needed during a prompt**: opencode signs nothing in through ACP (`authenticate` accepts `opencode-login` and collects no credentials) and returns JSON-RPC `-32000` "Authentication required" from `session/prompt` when a provider needs a sign-in (`error.rs` 37–38 and 172 at v2.6.0). Today such a prompt error ends the session with `prompt_failed` and the task becomes `interrupted{session_unavailable}` (`session_runtime.rs` 1300–1316, `tasks/scheduler.rs` 816–830). New, for every adapter (not only opencode): when `is_auth_required(&e)` (the check P3-11's probe already uses, `probe.rs` 254–267, made public) the close reason is the new `CloseReason::AuthRequired`, the session failure code is `agent_auth_required`, and the watcher writes the task's interruption with reason `auth_required`, actor `adapter` (a combination the contract fixtures already use: `docs/contracts/generate_fixtures.py` 617). If the transition table refuses it in a state, stop and report.

  | State | What the user sees | What the user presses | Command | Result |
  | --- | --- | --- | --- | --- |
  | `interrupted{auth_required}`, not signed in yet | `InterruptedTaskNotice`: "Interrupted: the agent needs you to sign in." plus the new hint "Sign in with the agent's own CLI in a terminal (for opencode: `opencode auth login`), then press Resume task." (zh-TW 「請在終端機用 agent 自己的 CLI 登入（opencode 是 `opencode auth login`），然後按「繼續任務」。」), "Resume task", "Cancel task" | "Resume task" | `task_resume` | P8-3a's resume (T44) relaunches; the next prompt fails the same way → `interrupted{auth_required}` again, nothing else written |
  | same, signed in in a terminal | the same notice | "Resume task" | `task_resume` | relaunch and re-send succeed → `running` |
  | same, app closed and started again | the same notice after recovery (state from the event log) | either button | `task_resume` / `task_cancel` | as the rows above / `cancelled` |
  | any of the above | — | "Cancel task" | `task_cancel` | `cancelled`, always allowed |

- **Connection test** (P3-11, unchanged code): `initialize` + `session/new` only. Because opencode answers `session/new` without a sign-in, a `done` report does not prove a sign-in; for an opencode id `AdapterSettings` adds "opencode's built-in free models work without signing in. Other providers ask at the first prompt: sign in with `opencode auth login` in a terminal." (zh-TW 「opencode 內建的免費模型不需要登入。其他供應商會在第一次送出 prompt 時要求登入：請在終端機執行 `opencode auth login`。」). If `session/new` itself returns `auth_required`, the existing report and `adapters.report.authHint` apply; that text gains "opencode auth login" next to the Claude and Codex examples (en + zh-TW, `src/i18n/messages.ts` 611 and 1393), and `adapters.nothingDetected` (645, 1427) gains "opencode needs the npm package @opencode/cli (V2) or its install script".
- **Process lifetime**: P3-2's Job Object holds the whole tree (`opencode acp`, its private server child started with `serve --stdio --port 0`, and the LSP / MCP servers that one starts); closing stdin ends `opencode acp` (probe: exit code 0 within 1.6 s, twice). The working directory is the task worktree (`LAUNCH_CWD_RULE`), already checked by P4-1; opencode requires an absolute `cwd` in `session/new`, which AgentDock always sends.
- **Language policy** (`docs/architecture/language-policy.md` 125–148): `initialize` reports no `systemPrompt` capability, so the language instruction is `unsupported` for opencode.
- **Trust gate**: `crates/agentdock-policy/src/trust/builtin_rules.json` gains `builtin.opencode.config` (`opencode.json`), `builtin.opencode.config_jsonc` (`opencode.jsonc`) and `builtin.opencode.dir` (`.opencode`, kind `dir`), effects `permissions`, `mcp_servers`, `agent_settings`, `hooks` (plugins run code), source `https://opencode.ai/docs/config/`, so P3-9 asks before an opencode session starts in a repository that ships them. `AGENTS.md` and `CLAUDE.md` are already instruction rules.

Non-goals: forking, vendoring or porting opencode code (MIT, but `docs/research/source-migration-candidates.md` 117 keeps it "Research only" and line 168 lists forking it as a non-goal); starting `opencode serve`, `opencode web`, `opencode service` or any HTTP / WebSocket listener from AgentDock; reading opencode's credential store or calling ACP `authenticate`; showing opencode Zen balances, quotas or prices (AgentDock shows only the `model` config option values the agent reports, P3-10); `session/list`, `session/load`, `session/fork` or `session/delete` (P3-11 and the task runtime use only `session/new`); `plan` mode; turning off opencode's loading of `~/.claude/CLAUDE.md` (`OPENCODE_DISABLE_CLAUDE_CODE*`; the user's own runtime, see Known limitations); a runtime check of the private server's sockets (V1, see Open items); making opencode an alpha requirement.

### Known limitations

- `opencode acp` starts a private HTTP server child on a port the OS picks (`serve --stdio --port 0` in the probe's logs; `standalone.rs` 40–86 at v2.6.0 gives it a random 32-byte password through `OPENCODE_PASSWORD` and reads its URL from a ready line). The official ACP page says "It opens no network port for ACP"; the source comment says it "starts a private HTTP server for the session". §5 step 1 checks the listener; AgentDock does not check it at run time.
- opencode executes files and shell commands itself. AgentDock sees only what reaches it: permission requests and `tool_call` updates. A tool that opencode's own config `deny`s, a saved `allow` rule from before AgentDock, a managed policy (`%ProgramData%\opencode`, `HKLM\SOFTWARE\Policies\opencode`) or a Console-managed policy can change what asks; managed settings outrank the injected config.
- With every tool asking, reads and searches also produce approval cards; P4-7's `read_only` switch is the intended relief.
- Every connection test creates an empty session in opencode's own database (`~\.local\share\opencode\opencode.db`; two such sessions are left from the 2026-12-18 probe). AgentDock does not delete them.
- opencode loads `AGENTS.md` / `CLAUDE.md` up the directory tree and `~/.claude/CLAUDE.md` (probe stderr with `--print-logs`), so the user's Claude instructions reach opencode. AgentDock does not change that and does not claim to (language policy line 20).
- opencode's V1 documentation recommends WSL on Windows; the V2 documentation has no Windows page and the install page says "Windows package managers are not supported". Native Windows ran in the probe.

### Open items (not confirmed on 2026-12-18)

1. Whether the injected `OPENCODE_CONFIG_CONTENT` rules win over a project's `allow` rules, over `agents.build.permissions` in a project file, and over a saved "Always allow" rule (§5 step 1 (b) and (c)).
2. Whether action `*` matches every tool (the permissions page documents wildcards for `resource`; for `action` it lists names such as `shell`, `read`, `edit`, `subagent`, `external_directory`).
3. The private server's bind address, password check and CORS behaviour (§5 step 1 (a)).
4. The real `session/request_permission`, `tool_call` and `-32000` frames of 2.6.x, and which `rawInput` fields each tool carries (no prompt was sent in the probe).
5. The values of the `effort` config option (absent for the probe's model).
6. Whether the `bin/opencode.exe` of `@opencode/cli` is a placeholder before its `postinstall` runs (`npm install --ignore-scripts`).
7. Whether P3-2's Job Object also ends the server child, which on Windows shares the console of `opencode acp` (§5 step 1 (d)).

## 2. Prerequisites and parallel work

- Prerequisites: P3-8 (third-party registry pattern, discovery roots), P3-11 (connection test, `AdapterSettings`), P3-12 (`parse_agent_version`, `meets_minimum`, `ForbiddenArg`, `ModeFixed`, the custom-adapter refusals, the runtime version check and the mid-session mode reset; PR 1 of this packet needs only P3-12 PR 1, PR 2 needs P3-12 PR 2), P4-7 (the kind allow-list and the switch wording the kind record feeds; Q9).
- Parallel: anything after the alpha release; not on the alpha critical path.
- Overlap: P3-12 edits the same functions (`validate_static`, the runtime check after `initialize`, the mode reset). If P3-12 is not merged when this packet is picked up, stop and report rather than define `ForbiddenArg`, `ModeFixed` or the version module a second time (CONVENTIONS §0 rule 10 (a)).

## 3. Files

New (PR 1):

- `crates/agentdock-acp/tests/opencode_adapter.rs` (registry, discovery, validation, injected config, fixtures)
- `crates/agentdock-acp/tests/fixtures/opencode/initialize-2.6.0.json` and `crates/agentdock-acp/tests/fixtures/opencode/session-new-2.6.0.json` (the 2026-12-18 probe frames of §8; the session id replaced by a fixed placeholder, the model list kept)
- `crates/agentdock-acp/tests/fixtures/opencode/permission-shell.json` and `crates/agentdock-acp/tests/fixtures/opencode/permission-edit.json` (recorded in §5 step 1; paths and user names replaced by placeholders)

New (PR 2):

- `crates/agentdock-orchestrator/tests/opencode_runtime.rs`

Modified (PR 1): `crates/agentdock-acp/src/adapters/discover.rs` (`Source::NpmNative`, `KNOWN` entry, `.opencode` vendor directory, the same-install rule), `crates/agentdock-acp/src/adapters.rs` (`OPENCODE_` in `FORBIDDEN_PREFIXES`, the argument rule, `OPENCODE_FORCED_CONFIG` in `to_command` and `launch_preview`, `forced_mode`, `is_opencode_id`, `is_opencode_program`, `is_opencode_agent_name`), `crates/agentdock-acp/src/adapters/version.rs` (created by P3-12; `MIN_OPENCODE`, `minimum_version`), `crates/agentdock-acp/src/adapters/probe.rs` (`is_auth_required` made public; the version verdict through `minimum_version`), `crates/agentdock-acp/tests/real_agent_e2e.rs` (opencode cases, `#[ignore]`), `crates/agentdock-policy/src/trust/builtin_rules.json` (three rules), `crates/agentdock-policy/src/trust/scan.rs` (the unit test `trust_rules_cover_opencode`), `docs/compatibility/acp-agents.md` (an "opencode (experimental, P3-13)" section with the facts of §8 and the kind record), `docs/dev/real-agent-e2e.md` (how to run the opencode cases).

Modified (PR 2): `crates/agentdock-acp/src/client/events.rs` (`CloseReason::AuthRequired`), `crates/agentdock-orchestrator/src/session_runtime.rs` (prompt error → `AuthRequired`, failure code `agent_auth_required`; the version, custom-adapter and mode rules through `minimum_version` / `forced_mode`), `crates/agentdock-orchestrator/src/tasks/scheduler.rs` (`on_unexpected_close`: `AuthRequired` → `InterruptionReason::AuthRequired`, actor adapter), `crates/agentdock-orchestrator/src/approvals.rs` (`prepare`: no `allow_always` for opencode sessions), `crates/agentdock-mock-agent/src/scenarios.rs` and `crates/agentdock-mock-agent/README.md` (scenario `opencode-like`: `agentInfo` name "OpenCode" and the version from the scenario argument, `authMethods` `opencode-login`, `session/new` with `configOptions` `model` and `mode` (`build`/`plan`, current from an argument) and no `modes`, an optional `config_option_update` of `mode` N times during a turn, a permission request with `once`/`always`/`reject` and kind from an argument, and `session/prompt` answered `-32000` when an argument says so; plus a plain scenario `prompt-auth-required` whose `session/prompt` is answered `-32000`), `src/components/AdapterSettings.tsx` and `src/components/AdapterSettings.test.tsx` (the injected-config and sign-in notes for opencode ids), `src/components/InterruptedTaskNotice.tsx` and `src/components/InterruptedTaskNotice.test.tsx` (the `auth_required` hint), `src/i18n/messages.ts` (en + zh-TW).

- Ripple (search-driven, CONVENTIONS §0 rule 6; line numbers at `a60a38a`, orientation only):
  - `CloseReason::AuthRequired` → `rg -n "CloseReason::" crates src-tauri` (every exhaustive `match`; `scheduler.rs` 822–830 is the known one).
  - `FORBIDDEN_PREFIXES` gains `OPENCODE_` → `rg -n "FORBIDDEN_PREFIXES|ForbiddenEnv" crates src-tauri` (tests that list the refused names).
  - `Source::NpmNative` → `rg -n "Source::" crates/agentdock-acp/src/adapters/discover.rs`.
  - Trust rules → `rg -n "builtin\.(claude|codex|gemini|grok)\.|builtin_rules|MAX_RULES" crates src-tauri src` (counts or id lists in tests and `trust_view.json`).
  - Failure code `agent_auth_required` and the reason change → `rg -n "prompt_failed|session_unavailable|SessionUnavailable" crates src-tauri src` (`tests/session_runtime_paths.rs` 143 uses `-32603` through scenario `prompt-error` and keeps `prompt_failed`).
  - `Scenario::` → `rg -n "Scenario::|every_listed_scenario_parses" crates/agentdock-mock-agent`.
  - `launch_preview` env names → `rg -n "env_names|launch_preview" src-tauri src` (`launch_preview.json` and its TS test, if they pin an opencode-free list).

Crate deps used: agentdock-acp: serde, serde_json, thiserror, dunce, dev:tokio; agentdock-orchestrator: agentdock-acp, agentdock-core, tracing, dev:tokio; agentdock-policy: none; agentdock-mock-agent: serde_json

## 4. Public types and signatures

```rust
// crates/agentdock-acp/src/adapters.rs — constants and pure helpers (no new type)
pub const OPENCODE_CONFIG_ENV: &str = "OPENCODE_CONFIG_CONTENT";
/// Injected for every opencode id as the last `extra_env` pair (P3-13 §1). Compact JSON, no secrets.
pub const OPENCODE_FORCED_CONFIG: &str = r#"{"permissions":[{"action":"*","resource":"*","effect":"ask"}],"agents":{"build":{"permissions":[{"action":"*","resource":"*","effect":"ask"}]}}}"#;
/// The only argument list an opencode id accepts.
pub const OPENCODE_ARGS: &[&str] = &["acp"];
/// `opencode` or `opencode-<digits>` (discovery numbers a second install `opencode-2`).
pub fn is_opencode_id(id: &str) -> bool;
/// File stem `opencode` or `opencode2`, ASCII case-insensitive, `.exe` removed. Pure, no file system.
pub fn is_opencode_program(path: &std::path::Path) -> bool;
/// `agentInfo.name` trimmed equals `OpenCode`, ASCII case-insensitive.
pub fn is_opencode_agent_name(name: &str) -> bool;
/// Extends P3-12's single-id `ModeFixed` rule to a table: antigravity → "default", opencode ids → "build".
pub fn forced_mode(adapter_id: &str) -> Option<&'static str>;

// crates/agentdock-acp/src/adapters/version.rs (created by P3-12) — extends P3-12's module
pub const MIN_OPENCODE: AgentVersion = AgentVersion { major: 2, minor: 6, patch: 0, pre: false };
/// Extends P3-12's check to a table: antigravity → MIN_ANTIGRAVITY, opencode ids → MIN_OPENCODE, others → None.
pub fn minimum_version(adapter_id: &str) -> Option<AgentVersion>;

// crates/agentdock-acp/src/adapters/probe.rs — the existing `session_failure` test, now shared
pub fn is_auth_required(e: &AcpError) -> bool;   // code -32000, or a message containing "auth_required"

// crates/agentdock-acp/src/client/events.rs — CloseReason gains a variant (extends P3-4's enum):
//     /// `session/prompt` was answered with ACP auth_required (-32000).
//     AuthRequired,

// crates/agentdock-acp/src/adapters/discover.rs — private `Source` gains (extends P3-8's enum):
//     NpmNative { package: &'static str, bin: &'static str, also_binary: &'static str },
```

No new error variant and no new IPC code: `ForbiddenArg`, `ModeFixed`, `RequiresBuiltin`, `agent_version_unsupported` and `agent_requires_builtin_entry` are P3-12's; `ForbiddenEnv`, `BadArg` are P3-6's; `auth_required` is an existing `InterruptionReason`. `agent_auth_required` is a session `Failure.code` value (schema pattern `^[a-z][a-z0-9_]{0,63}$`, `docs/contracts/schema/agentdock.schema.json` 177–185), not an enum.

## 5. Implementation steps

1. **Re-check and spike (before PR 1; stop and report on any failure).** Re-check §8 (latest release, the ACP, permissions, config and install pages). If `opencode acp` accepts a flag that skips permission requests, the mode ids differ from `build` / `plan`, or the V2 npm package name changed, stop and report. Then, on Windows, with opencode ≥ 2.6.0, a scratch directory, `OPENCODE_DB` pointing to a scratch database (so the user's own database gets no sessions), the injected config from §4, and a free `opencode/*` model (no sign-in), drive `opencode acp` over stdio (a small script or the E2E harness):
   (a) list the listening sockets of every process of the tree (`Get-NetTCPConnection -State Listen -OwningProcess <pid>` per pid): each one is `127.0.0.1` or `::1`; an HTTP request to it without the password is refused (401 or 403); an `OPTIONS` request with `Origin: https://example.invalid` gets neither `Access-Control-Allow-Origin: *` nor that origin back;
   (b) the scratch directory holds an `opencode.json` with `"permissions": [{"action": "*", "resource": "*", "effect": "allow"}]` and `"agents": {"build": {"permissions": [same]}}`; a prompt asking to run `echo hi`, read `a.txt` and edit `a.txt` produces a `session/request_permission` **before** each tool runs (answer `once`); record the frames as the PR 1 fixtures;
   (c) answer one request `always` (only in the spike), then trigger the same request again and record whether it still asks (the drop of `allow_always` stays either way; the result goes into `acp-agents.md`);
   (d) after closing stdin and after a P3-2 shutdown, no process of the tree is left (`Get-Process` by the recorded pids).
   Write the commands, versions and results into the PR 1 description. If (a) or (b) fails, stop and report: the packet does not proceed in this form (options for the owner: `OPENCODE_DISABLE_PROJECT_CONFIG`, which also drops legitimate project settings; or not shipping the adapter).
2. Write the §6 PR 1 tests.
3. `discover.rs`: `Source::NpmNative` (package lookup over `npm_global_roots`, then `also_binary` over `path_dirs` and `agent_bin_dirs`, one id counter, the same-install rule of §1); `.opencode\bin` in `agent_bin_dirs`; the `KNOWN` entry. An opencode candidate gets `permission_mode: forced_mode(id)` (`Some("build")`) instead of P3-8's `None`, because `discover_for` (lines 440–524) returns only candidates that pass `validate`, and §1 makes `build` mandatory.
4. `adapters.rs`: `OPENCODE_` prefix; in `validate_static`, for `is_opencode_id(id)`: the argument rule, then `forced_mode`; for any other id, `is_opencode_program(program)` → `RequiresBuiltin` (with P3-12's agy check); `to_command` and `launch_preview` add the injected pair for opencode ids.
5. `version.rs`: `MIN_OPENCODE`, `minimum_version`; `probe.rs`: use `minimum_version` for the version verdict and export `is_auth_required`. `builtin_rules.json`: the three rules. Opt-in E2E cases. Open PR 1.
6. PR 2: write the §6 PR 2 tests; `CloseReason::AuthRequired`; `session_runtime.rs`: the prompt error path (1300–1316) checks `is_auth_required` first (close reason `AuthRequired`, failure code `agent_auth_required`, the message redacted as today), and P3-12's after-`initialize` checks use `minimum_version`, `forced_mode` and `is_opencode_agent_name`; `scheduler.rs` `on_unexpected_close`: `AuthRequired` → `(InterruptionReason::AuthRequired, ActorKind::Adapter)`.
7. `approvals.rs` `prepare`: when the session's adapter (line 1586) `is_opencode_id`, skip options of kind `allow_always` while building the recorded options; nothing else changes (Q5 still applies; `once` is always offered by opencode).
8. UI: the `AdapterSettings` notes, the `InterruptedTaskNotice` hint, the `messages.ts` texts of §1 (en + zh-TW).
9. **ACP kind record** (P4-7 §5 PR 3c step 5 format, put in the PR 2 description and in `acp-agents.md`): for `read_only` (read, search, listing), `workspace_edit` (edit, write, patch), `command` (shell) and fetch, the `kind` opencode sends, with the version and the source. From the v2.6.0 source (`packages/cli-rs/crates/acp/src/tools.rs` 142–152): Shell → `execute`; WebFetch → `fetch`; Edit, Patch, Write → `edit`; Grep, Glob, Context → `search`; Read → `read`; Subagent → `think`; everything else (web search, `external_directory`, MCP tools) → `other`. Permission requests carry `rawInput` for a known tool (`tools.rs` 52–78 and 214) plus diff previews and `locations` (`permission.rs` 42–75). Confirm each row with the step 1 frames (a live session's `approval.requested` events), and state for each switch whether it has an effect for opencode; for every switch without one, add "No effect for opencode: …" to the P4-7 switch text in `src/i18n/messages.ts` (en + zh-TW), or hand the sentence to P4-7 PR 5b if that PR has not merged.
10. Update `docs/compatibility/acp-agents.md` if a fact changed in step 1.

## 6. Tests to write first

`crates/agentdock-acp/tests/opencode_adapter.rs` and unit tests (PR 1; temp directories, no real agent):

| Test | Expected |
| --- | --- |
| `registry_entry_shape` | the `opencode` entry: args `["acp"]`, empty `auth_env_names`, label contains "experimental" |
| `discovers_npm_native_package` | a root with `@opencode/cli/package.json` (`name` `@opencode/cli`, `version` `2.6.3`, `bin` `{ "opencode": "bin/opencode.exe" }`) and that file, and **no** `node` on `PATH` → one candidate `opencode`, `Launch::Executable` with the canonical bin path, `permission_mode` `build` |
| `v1_and_old_v2_packages_not_offered` | only `opencode-ai` 1.19.6 → no candidate; `@opencode/cli` `2.5.1` or `2.6.0-beta.1` → none; `2.6.0` → one; a `bin` that leaves the package (`../x.exe`) → none |
| `roots_and_vendor_dir` | `from_vars` with `NPM_CONFIG_PREFIX`, `NVM_SYMLINK`, `NVM_HOME` (two versions), `APPDATA` set (Windows layout) → the package is found under each; `USERPROFILE\.opencode\bin\opencode.exe` → a binary candidate; the npm link next to a found package's `node_modules` → not added again; a second independent install → `opencode-2` |
| `arguments_fixed_to_acp` | `["acp"]` ok; `["acp","--auto"]`, `["--auto","acp"]`, `["acp","--auto=true"]`, `["run","--auto"]`, `["serve"]`, `["acp","--port","4096"]`, `["acp","--print-logs"]`, `["acp","--login"]` → `ForbiddenArg` naming the offending argument; `[]` → `BadArg`; the same for id `opencode-2` |
| `custom_adapter_running_opencode_refused` | id `my-oc` with program `C:\x\OPENCODE.EXE`, `/opt/opencode` or `C:\x\opencode2.exe` → `RequiresBuiltin`; `is_opencode_agent_name`: `OpenCode`, ` opencode ` → true; `opencode-ai`, `open code`, `claude` → false |
| `mode_fixed_to_build` | `permission_mode` `None`, `plan`, `Build ` (with a space) or `yolo` → `ModeFixed { required: "build" }`; `build` → ok |
| `opencode_env_names_refused` | `auth_env_names: ["OPENCODE_CONFIG_CONTENT"]`, `["OPENCODE_DB"]` and `extra_env: [("OPENCODE_PERMISSION", "{}")]` → `ForbiddenEnv` for id `opencode` **and** for id `claude` |
| `forced_config_injected_last` | `to_command` for `opencode` → the last `extra_env` pair is `(OPENCODE_CONFIG_CONTENT, OPENCODE_FORCED_CONFIG)`; `child_env` with a host list holding `OPENCODE_CONFIG_CONTENT=x` → the child gets the forced value and exactly one entry of that name; `OPENCODE_FORCED_CONFIG` parses with `serde_json` and both rule lists are the single `ask` rule; `launch_preview` lists the name and not the value; `to_command` for `claude` has no such pair |
| `recorded_frames` | the fixtures: `initialize-2.6.0.json` → `agentInfo` name passes `is_opencode_agent_name`, version passes `minimum_version("opencode")`; `1.19.6`, `2.5.9`, `2.6.0-rc.1`, missing → refused; `session-new-2.6.0.json` → the mode ids read the way the probe reads them are `["build","plan"]` and there is no `modes` field; `permission-*.json` → `kind` is `execute` / `edit` and the options are `once`, (`always`,) `reject` |
| `auth_required_is_shared` | `is_auth_required`: `Agent { code: -32000, .. }` → true; `-32603` → false; a message containing `auth_required` → true; P3-11's `session_failure` still maps both to `AuthRequired` |

`crates/agentdock-orchestrator/tests/opencode_runtime.rs` (PR 2; mock scenario `opencode-like`, `SessionRuntime`, `ApprovalService` and the task service as in P3-12's and P4-3's tests):

| Test | Expected |
| --- | --- |
| `old_version_refused` | `opencode-like 1.19.6` → the session ends `failed` with `agent_version_unsupported`; the mock's request log has no `session/new` |
| `custom_adapter_running_opencode_refused` | id `my-agent`, scenario `opencode-like 2.6.0` → `agent_requires_builtin_entry`; no `session/new` |
| `mode_set_to_build` | `opencode-like 2.6.0` starting in `plan` → the mode is set to `build` (through the `mode` config option, since no `modes` field exists) before any `session/prompt`; snapshot `permission_mode: build` |
| `mode_drift_reset` | a `config_option_update` of `mode` to `plan` during a turn → a second set to `build` after it, the turn not cancelled; a 4th drift → `failed` with `agent_mode_reset_failed`, no `session/prompt` after it |
| `prompt_auth_required_interrupts_task` | `session/prompt` answered `-32000` → session `failed` with failure code `agent_auth_required`; task `interrupted{auth_required}` with actor `adapter`, no `task.failed`; with the mock switched to succeed, `task_resume` → relaunch, the prompt is re-sent, task `running` |
| `auth_required_mapping_is_generic` | adapter id `codex` over the new plain scenario `prompt-auth-required` (`session/prompt` answered `-32000`; `opencode-like` cannot be used under another id because of the custom-adapter rule) → `interrupted{auth_required}`, failure code `agent_auth_required`; scenario `prompt-error` (`-32603`) still → `prompt_failed` and `interrupted{session_unavailable}` |
| `no_allow_always_for_opencode` | an `opencode` session's request with `once`/`always`/`reject` → the recorded options are `once`, `reject`; a user answer can only pick those; the same request on a `codex` session records all three |
| `requests_wait_for_the_card` | an `opencode` request with kind `execute` and no matching Allow rule → the approval stays `pending` until the simulated user answers; with P4-7's `command` switch on and `rawInput` `{"command": "cargo test"}` → answered `once` by policy, never `always` |

`crates/agentdock-policy/src/trust/scan.rs` unit test (PR 1; `agentdock-acp` does not depend on `agentdock-policy`): `trust_rules_cover_opencode`: a scan of a temp repository with `opencode.json`, `opencode.jsonc` and `.opencode/agents/x.md` → each detected with its `builtin.opencode.*` id; a repository without them → none of these ids.

`src` tests: `AdapterSettings.test.tsx` shows the injected-config note and the sign-in note only for opencode ids; `InterruptedTaskNotice.test.tsx` shows the `auth_required` hint (en and zh-TW keys exist; `npm run typecheck` fails on a missing key).

`crates/agentdock-acp/tests/real_agent_e2e.rs` (PR 1, `#[ignore]`, owner-run on Windows, configuration missing → the test fails, it never returns early): `opencode_prompt_roundtrip`, `opencode_permission_forwarded` (the scratch worktree carries the allow-all `opencode.json` of §5 step 1 (b); a shell request still reaches the client), `opencode_shutdown_reaps_tree`, `opencode_listens_on_loopback_only` (Windows only: every listening socket of the tree's pids is loopback).

## 7. Acceptance commands and expected results

```bash
python -B -I docs/tasks/lint_packets.py                     # 0 violations
cargo test -p agentdock-acp --test opencode_adapter         # 11 pass
cargo test -p agentdock-acp version                         # P3-12's table plus the opencode rows pass
cargo test -p agentdock-policy trust                        # trust_rules_cover_opencode and the existing trust tests pass
cargo test -p agentdock-orchestrator --test opencode_runtime   # 8 pass (PR 2)
cargo test -p agentdock-orchestrator --test session_runtime_paths   # prompt_failed path unchanged
cargo clippy --workspace --all-targets -- -D warnings
npm run typecheck && npm test
```

Manual (owner, optional, not a gate): `AGENTDOCK_REAL_AGENT_E2E=1 AGENTDOCK_E2E_ADAPTERS=<file> cargo test -p agentdock-acp --test real_agent_e2e opencode -- --ignored` on Windows with opencode ≥ 2.6.0; then in the app, the P3-11 connection test reaches `done` with version `2.6.x` and modes `build`, `plan`, and a test task in a scratch repository shows an approval card before opencode's first tool runs.

Rollback: one PR that removes the `KNOWN` entry and the UI notes but **keeps** the refusals (an opencode program or `agentInfo.name` under any id → `adapter_requires_builtin` / `agent_requires_builtin_entry`, and the built-in id `opencode` refused with `RequiresBuiltin` too). A plain revert is not safe: an `adapters.json` that already holds an `opencode` entry is per-user and cannot be checked, and after a revert it would start opencode without the injected config (every tool allowed). The `OPENCODE_` prefix refusal, the generic `auth_required` mapping and the trust rules can stay.

## 8. Spec references and porting sources

All checked 2026-12-18.

- ACP: https://opencode.ai/docs/cli/acp/ (`opencode acp`; newline-delimited JSON-RPC over stdio, ACP v1, stdout carries only ACP; "starts a private OpenCode server for its own use", "opens no network port for ACP"; exits when stdin closes; methods `initialize`, `authenticate`, `session/new|load|resume|fork|list|close|delete`, `session/prompt`, `session/cancel`, `session/set_config_option`, `session/set_mode`; config options `model`, `effort` (only for models with variants), `mode`; permission options `allow_once`, `allow_always`, `reject_once`; `opencode-login` collects no credentials; a provider that needs auth during a prompt → `auth_required`; `opencode acp --login` for terminal login).
- Permissions: https://opencode.ai/docs/permissions/ (ordered `permissions` array of `action`, `resource`, `effect`; last matching rule wins; no match → `ask`; lower-priority config first, then global rules, then agent rules; every agent starts from allow-all plus `ask` for `*.env` / `*.env.*`; `external_directory` allowed by default; `plan` denies edits outside `~/.opencode/plan`; "Allow always" saves project-scoped `allow` rules that never override a `deny`). Policies: https://opencode.ai/docs/policies/ (tighten only; managed and Console policies outrank user and project files).
- Config: https://opencode.ai/docs/config/ (global `~/.config/opencode/opencode.json(c)`, project files from the root down to the cwd, `.opencode/opencode.json(c)`, system `%ProgramData%\opencode`, managed `HKLM\SOFTWARE\Policies\opencode` value `Config`). Undocumented variables read at v2.6.0: `packages/cli/src/server-process.ts` 89–150 (`OPENCODE_CONFIG`, `OPENCODE_CONFIG_CONTENT`, `OPENCODE_CONFIG_DIR`, `OPENCODE_DISABLE_PROJECT_CONFIG`, `OPENCODE_DISABLE_CLAUDE_CODE*`, `OPENCODE_PASSWORD`, …); load order `packages/core/src/config.ts` 347–360 and 423–432 (`OPENCODE_CONFIG_CONTENT` above every user and project document, below managed settings). CLI: https://opencode.ai/docs/cli/ (documents only `OPENCODE_DB`; `opencode service set disabled true`).
- Install and versions: https://opencode.ai/docs/ (`npm install -g @opencode/cli`, postinstall picks the native binary; `curl -fsSL https://opencode.ai/v2/install | bash`; "Windows package managers are not supported"); https://opencode.ai/v2/install line 70 (`INSTALL_DIR=$HOME/.opencode/bin`; `opencode.exe` under Git Bash / MSYS); https://registry.npmjs.org/@opencode%2fcli/latest (2.6.3; `bin` `opencode` and `opencode2` → `bin/opencode.exe`; MIT); https://registry.npmjs.org/opencode-ai/latest (V1, 1.19.6); https://opencode.ai/docs/migrate-v1/ (V1 and V2 both install `opencode`; `permission` map → `permissions` array; `bash` → `shell`, `task` → `subagent`; V2 reads V1 config); https://github.com/anomalyco/opencode/releases (v2.6.0, v2.6.1, v2.6.3 on 2026-12-17; tag v2.6.0 = `9399e28ed575268f8fedd04d790b7c32c0352b54`; MIT).
- Windows: https://opencode.ai/docs/windows-wsl (a V1 page: "we recommend using Windows Subsystem for Linux (WSL)"); https://opencode.ai/docs/llms.txt (the V2 index has no Windows page).
- Source at v2.6.0 (`packages/cli-rs/crates/acp/src/`): `lib.rs` 1 and 103–113 (private HTTP server per `opencode acp`), `../../service/src/standalone.rs` 40–86 (random password in `OPENCODE_PASSWORD`, URL from the ready line), `permission.rs` 42–88 (options and decisions), `tools.rs` 52–78, 142–152, 214 (`rawInput`, kind mapping), `capabilities.rs` (reads only `_meta["opencode/child-session-updates"]`, `elicitation.form`, `session.compaction`), `error.rs` 37–38 and 172 (`-32000` "Authentication required").
- Security background: https://nvd.nist.gov/vuln/detail/CVE-2026-22812 (before 1.0.216 opencode started an unauthenticated HTTP server that let any local process, or any website through permissive CORS, run shell commands; CVSS 3.1 8.8); `docs/research/coding-harness-comparison.md` 92 (OpenCode row), 120 (H10), 191 (NI-H3: stdio by default; any HTTP listener loopback-only, with a token, no permissive CORS).
- Probe on the owner's Windows machine (2026-12-18, opencode 2.6.0 installed through npm under nvm-windows, no sign-in, no prompt sent): `initialize` → `protocolVersion` 1, `agentInfo` `{ "name": "OpenCode", "version": "2.6.0" }`, `authMethods` `[{ "id": "opencode-login", … }]`, `loadSession` true, `mcpCapabilities` `{ "http": true, "sse": false }`; `session/new` → `sessionId` and `configOptions` `model` (11 `opencode/*` models, current `opencode/big-pickle`) and `mode` (`build` current, `plan`), no `modes`, no `effort`, then `available_commands_update`; cold start 5.7 s + 14.9 s, warm 1.9 s + 4.2 s; `opencode acp --auto` → "Unrecognized flag: --auto in command opencode acp"; `--print-logs` shows `serve --stdio --port 0` and watchers on `AGENTS.md` / `CLAUDE.md` including `~\.claude\CLAUDE.md`; `opencode service status` stopped before and after.
- Related packets: P3-12 (experimental adapter format, version module, refusals, mode reset), P3-11 (connection test), P4-7 Q9 and §5 PR 3c step 5 (kind record), P3-9 (trust rules), P3-2 (Job Object).
- No porting source: AgentDock talks to opencode only through ACP over stdio; no opencode file is copied or adapted (`docs/research/source-migration-candidates.md` 117).

## 9. Dependencies

None new.

## 10. Model tier

PR 1: standard model implements, strong model reviews (argument allow-list, environment rules, injected config, discovery of a native npm bin). PR 2: strong model implements and reviews (approval options, task interruption, session failure paths). The §5 step 1 spike and the opt-in E2E are run by the owner on Windows.

## 11. Common mistakes and pitfalls

- Treating "no `session/request_permission` arrived" as "opencode did nothing": without the injected config it allows almost everything on its own, and it never uses the client `fs/*` or `terminal/*` methods.
- Treating a `done` connection test as "signed in": the free `opencode/*` models answer `session/new` without a sign-in.
- Refusing `--auto` with a deny-list instead of allowing exactly `["acp"]`.
- Appending the injected variable before user pairs, or letting `auth_env_names` copy a host `OPENCODE_*` value: the forced pair must be last and every `OPENCODE_*` name refused.
- Showing the injected config's value in logs or the launch preview (names only, as for every variable).
- Starting `@opencode/cli`'s bin through `node` (it is a native executable) or through npm's `.cmd` shim.
- Keying the rules only on the id `opencode`: `opencode-2` and custom ids pointing at the program must get them too.
- Passing `allow_always` through for opencode because P4-5a says "verbatim": opencode saves it as its own rule, and later requests never reach AgentDock.
- Mapping every prompt error to `auth_required`: only `-32000` (or a message naming `auth_required`); `-32603` stays `prompt_failed`.
- Copying opencode source "because it is MIT": out of scope here (AGENTS.md; `source-migration-candidates.md` 117).
- Reverting the packet without keeping the refusals (§7 Rollback).

## 12. Reviewer checklist

- [ ] Did §5 step 1 run, with versions, commands and results in the PR 1 description, and did (a) loopback-only / password / CORS and (b) "asks before each tool despite an allow-all project file" pass?
- [ ] Is the argument rule an allow-list of exactly `["acp"]` for every opencode id, with `--auto` among the negative tests?
- [ ] Is `OPENCODE_CONFIG_CONTENT` always the last pair, its value a constant, its name shown in the preview, and every user `OPENCODE_*` name refused for every adapter?
- [ ] Are the version minimum, the `build` mode and the custom-adapter refusals enforced in Rust, with runtime tests in the orchestrator?
- [ ] Is `allow_always` dropped only for opencode sessions, and do other adapters keep all options?
- [ ] Does only `-32000` become `interrupted{auth_required}`, does that row table give Resume and Cancel, and does `prompt_failed` stay for other errors?
- [ ] Does the PR 2 description carry the kind record (version, source, per switch), and are the "No effect for opencode" texts added or handed to P4-7 PR 5b?
- [ ] Do the external facts carry their check date and URL, and is the private HTTP server described honestly (AgentDock starts none; opencode starts one)?
- [ ] Is opencode absent from every alpha gate and from P9-2b's required steps, and does the rollback keep the refusals?
