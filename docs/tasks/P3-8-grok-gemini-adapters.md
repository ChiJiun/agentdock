# P3-8: Grok Build and Gemini CLI adapters (registry entries, discovery, opt-in E2E)

> **繁中摘要**：使用者提出「希望也能串接 grok、gemini 等 LLM」。已決定：**不直接呼叫 LLM API、不自建 agent loop**，而是沿用 P3-6 的 adapter registry，透過兩家各自官方 CLI 的 ACP 模式接入。Gemini CLI 以 `gemini --acp` 啟動（npm 套件 `@google/gemini-cli`，入口 `bundle/gemini.js`，用 `node_script`，不經 `.cmd` shim）；Grok Build 以 `grok agent stdio` 啟動（獨立執行檔，用 `executable`）。本包新增兩者的內建建議設定（啟動參數、候選偵測、`auth_env_names` 只放名稱）、設定測試、opt-in 的真實 E2E（預設 `#[ignore]`，設定缺漏時**失敗並說明**而非靜默跳過，與 ADR-0002 X-4 一致）、相容性矩陣與手動 E2E 步驟。會變動的事實（旗標、安裝方式、登入、Windows 支援）皆於 2026-12-03 查證並附來源；查不到的明寫「未驗證」。不改 src-tauri、不動 orchestrator/policy crate、不實際登入、不安裝全域套件。模型等級：一般模型可（E2E 由擁有者本人執行）。

Issues: #6, #42 | Gate (#51): G2 extension (agents beyond Claude Code and Codex; not an alpha gate item) | Model tier: **standard model** (E2E run by a human)

> **Correction (2026-12-08; this packet is merged, its text below is not rewritten).** 繁中：(1) 非目標中「Antigravity CLI（`agy`）是否支援 ACP 沒有查證」已過時：`agy acp` 從 1.5.0（2026-11-04）起提供 ACP server，擁有者 2026-12-08 決定把它列為**實驗性** adapter，見 P3-12（最低版本 1.5.24、強制 `default` 模式、個人方案不由 orchestrator 派工；2026-12-23 改為最低版本 1.5.30、一次性條款確認，不分方案）。(2) Gemini CLI 降為次要選項，只建議給付費 API key 或企業授權（Code Assist Standard／Enterprise、Agent Platform）使用。(3) 停止服務的對象兩個官方來源說法不同：Google Developers Blog（2026-05-19）寫 2026-06-18 起 Google AI Pro／Ultra 與免費的 Gemini Code Assist for individuals 不再能用 Gemini CLI；geminicli.com 的 ACP 頁寫「Unpaid tier and Google One users」。本包第 105 與 127 行的描述以這兩個來源為準重新理解，`docs/compatibility/acp-agents.md` 已同步。English: `agy acp` exists since agy 1.5.0 and is now an experimental adapter (P3-12); Gemini CLI is a secondary option for paid API keys and organization licenses only; the two official sources word the 2026-06-18 cut-off differently (https://developers.googleblog.com/an-important-update-transitioning-gemini-cli-to-antigravity-cli/ : Google AI Pro / Ultra and free Gemini Code Assist for individuals; https://geminicli.com/docs/cli/acp-mode/ : "Unpaid tier and Google One users"). Also `--acp` is the current flag and `--experimental-acp` is deprecated, although the CLI reference page still lists only the old flag (checked 2026-12-08).

## 1. Goal and non-goals

Goals:

- `gemini` and `grok` become known agents of the P3-6 registry: discovery suggests them (suggestions only, written after the user confirms), with the ACP switch already in `args` and credential **names** in `auth_env_names`.
- Gemini CLI: `node_script` (absolute `node` + `<npm root>/@google/gemini-cli/bundle/gemini.js`) with `args: ["--acp"]`.
- Grok Build: `executable` (absolute path of the real `grok` / `grok.exe`) with `args: ["agent", "stdio"]`.
- Opt-in E2E tests for both (same four scenarios as Claude and Codex), `#[ignore]`, never run in CI.
- Compatibility matrix rows (all `not run`), install, login and manual E2E steps, with official sources and the check date.

Non-goals: calling the Gemini or xAI API directly, an agent loop of our own, installing or logging in to anything, an ACP `authenticate` call (a P3-4 change; see section 11), Antigravity CLI (`agy`) support (whether it speaks ACP was not checked), Vertex AI wizard, settings UI, any change to `src-tauri` (P3-7 owns it), `agentdock-orchestrator` (P3-5) or `agentdock-policy` (P4-1).

## 2. Prerequisites and parallel work

- Prerequisite: P3-6 (merged).
- Parallel: P3-5, P3-7, P4-*. No shared files: this packet touches only `crates/agentdock-acp/src/adapters/discover.rs`, tests and docs.

## 3. Files

New:

- `docs/tasks/P3-8-grok-gemini-adapters.md` (this file)

Modified:

- `crates/agentdock-acp/src/adapters/discover.rs` (known agents table, `Source::{Npm, Binary}`, `DiscoverEnv::agent_bin_dirs`, unit tests)
- `crates/agentdock-acp/tests/adapters_config.rs` (gemini / grok configuration and discovery tests)
- `crates/agentdock-acp/tests/real_agent_e2e.rs` (eight `#[ignore]` tests, per-agent login hints)
- `docs/compatibility/acp-agents.md` (rows, verified facts with sources, risks)
- `docs/dev/real-agent-e2e.md` (install, login, adapters file entries, commands)
- `docs/tasks/README.md` (index row and dependency graph)

`src-tauri` is not modified: `adapters_discover` calls `DiscoverEnv::from_host()`, whose signature is unchanged (a new public field `agent_bin_dirs` was added to `DiscoverEnv`; only struct-literal constructors in tests are affected).

## 4. Public types and signatures

```rust
// crates/agentdock-acp/src/adapters/discover.rs
pub struct DiscoverEnv {
    pub npm_global_roots: Vec<PathBuf>,
    pub path_dirs: Vec<PathBuf>,
    /// NEW. Vendor install dirs searched for standalone agent binaries besides `path_dirs`.
    /// Production: `%USERPROFILE%\.grok\bin` (Windows) / `$HOME/.grok/bin` (Unix).
    pub agent_bin_dirs: Vec<PathBuf>,
}
// discover() now also returns ids `gemini` (NodeScript, args ["--acp"], auth ["GEMINI_API_KEY"])
// and `grok` (Executable, args ["agent","stdio"], auth ["XAI_API_KEY"]).
```

`AdapterConfig`, `Launch`, validation and the `extra_env` allowlist are unchanged on purpose: the new agents need no new rule, which is also what the tests prove.

## 5. Implementation steps

1. Write the section 6 tests (they fail to compile until `agent_bin_dirs` exists).
2. Generalize the known-agent table in `discover.rs`: `Known { id, label, source, args, auth_env_names, note }` with `Source::Npm { package: "@scope/name", bin }` and `Source::Binary { name }`. `read_package` takes the full package name and the `bin` key (Gemini's key is `gemini`, not the package name). It keeps every P3-6 check (name must match, `bin` stays inside the package, canonical script, sanitized version).
3. npm agents need a `node` on an absolute `PATH` entry; binary agents do not. Binary lookup is `<dir>/grok.exe` (Windows) or `<dir>/grok` in absolute `path_dirs` and `agent_bin_dirs`, canonicalized, de-duplicated by file; a second file gets id `grok-2`. Relative and empty entries are skipped (they resolve against a directory an agent can influence). A `.cmd` shim is never looked up.
4. Every candidate must pass `AdapterConfig::validate()`; discovery runs no program and writes no file.
5. Suggested `auth_env_names`: Gemini `GEMINI_API_KEY` only (Vertex names are the user's explicit choice, see the compatibility doc); Grok `XAI_API_KEY`. No `extra_env` value is invented.
6. E2E: add `gemini_*` and `grok_*` tests that call the shared helpers; `login_hint(id)` gives per-agent help in the failure message (names only).
7. Docs: matrix rows, facts table with sources and dates, risks; owner steps for install, login, adapters file entries and the commands.

## 6. Tests to write first

`tests/adapters_config.rs` (all inside temp directories with a space and CJK characters, fake files only):

| Test | Expected |
| --- | --- |
| `gemini_node_script_with_acp_flag_validates_and_builds_the_command` | `validate()` Ok; command is `node <script> --acp`; auth name `GEMINI_API_KEY`; no extra env |
| `grok_executable_with_agent_stdio_validates_and_builds_the_command` | command args `["agent","stdio"]`; auth name `XAI_API_KEY` |
| `grok_and_gemini_npm_cmd_shims_rejected` (Windows-only) | `grok.CMD`, `gemini.cmd`, `grok.ps1` -> `Shim { field: "program" }` |
| `gemini_and_grok_credential_variables_are_names_only` | the credential names are accepted in `auth_env_names`; the same names (and `GOOGLE_APPLICATION_CREDENTIALS`, `GEMINI_CLI_HOME`, `GROK_HOME`) are `ForbiddenEnv` in `extra_env`; a value starting `AIza` is refused |
| `discover_finds_gemini_and_grok_with_their_acp_arguments` | ids `gemini`, `grok`; launch kinds, canonical paths, args, auth names; nothing written |
| `discover_suggests_nothing_when_the_agents_are_not_installed` | empty |
| `gemini_and_grok_candidates_survive_a_save_load_roundtrip` | file stores names only; reload is equal |

Unit tests in `discover.rs`: Gemini package found and `bin` escaping the package ignored; Grok found without any `node`; one entry per file with `grok-2` for a second location; relative binary dirs ignored; `from_vars` fills `agent_bin_dirs` for Unix and Windows.

`tests/real_agent_e2e.rs`: `gemini_` and `grok_` times `prompt_roundtrip`, `cancel_midturn`, `permission_forwarded`, `shutdown_reaps_tree`, all `#[ignore = "needs real agent; set AGENTDOCK_REAL_AGENT_E2E=1"]`. A missing variable, adapter, install or login **fails with an explanation**. This is a deliberate reading of "skip explicitly": an early return would show as `ok`, which ADR-0002 X-4 forbids; the `#[ignore]` attribute is the explicit skip and `-- --ignored gemini_` selects one agent.

## 7. Acceptance commands and expected results

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p agentdock-acp                                  # adapters_config 22 pass on Windows (20 on Linux: the two shim tests are Windows-only); real_agent_e2e 16 ignored + 1 pass
python -B -I docs/contracts/validate_fixtures.py
# Owner only, on a machine with the agents installed and logged in:
AGENTDOCK_REAL_AGENT_E2E=1 AGENTDOCK_E2E_ADAPTERS=/path/to/adapters.json \
  cargo test -p agentdock-acp --test real_agent_e2e -- --ignored --test-threads=1 gemini_
```

Windows-only: `grok_and_gemini_npm_cmd_shims_rejected` runs in CI `rust-windows`. Real E2E is an owner action; record the OS in the matrix. No model may claim the E2E passed.

## 8. Spec references and porting sources

Facts checked **2026-12-03** (no code copied from any of them):

- Gemini CLI ACP mode: https://geminicli.com/docs/cli/acp-mode/ (`gemini --acp`, `--debug`; no mention of `--experimental-acp`; Core methods include `authenticate` ("Authenticates the user.") with no description of the auth flow; no Windows text).
- Gemini CLI install, auth and notice: https://github.com/google-gemini/gemini-cli (`npm install -g @google/gemini-cli`; Google sign-in, `GEMINI_API_KEY`, Vertex `GOOGLE_API_KEY` + `GOOGLE_GENAI_USE_VERTEXAI`, `GOOGLE_CLOUD_PROJECT`; free individual and Google AI Pro/Ultra access moved to Antigravity CLI on 2026-06-18).
- npm metadata: https://registry.npmjs.org/@google/gemini-cli/latest (0.72.0, `bin.gemini = bundle/gemini.js`, `engines.node >= 20`).
- Grok Build ACP and auth: https://docs.grok.com/build/cli/headless-scripting (`grok agent stdio`; `grok login` or `XAI_API_KEY`; `--no-auto-update` for scripts). The old host https://docs.x.ai/build/cli/headless-scripting redirects here (HTTP 301).
- Grok Build install and Windows: https://docs.grok.com/build/overview (PowerShell `irm https://x.ai/cli/unified/install.ps1 | iex`, Unix `curl ... install.sh | bash`; "On Windows, use PowerShell or WSL"; `grok login --device-auth` for remote machines).
- npm metadata: https://registry.npmjs.org/@xai-official/grok/latest (1.0.100, `bin.grok = bin/grok`, `postinstall`, per-platform optional packages).
- Not verified (third-party guides only): Grok installer directory `%USERPROFILE%\.grok\bin`; `GOOGLE_API_KEY` taking precedence over `GEMINI_API_KEY`.
- Repo context: `docs/research/coding-harness-comparison.md` (Gemini CLI and Grok Build rows; Grok Build Windows build recorded as best-effort), `docs/decisions/0002-source-reuse.md` lines 54 and 67 (Grok vendor extensions), ADR-0002 APR-9, APR-11, X-4; Issue #42 (support of other agents such as Grok Build).

## 9. Dependencies

None. No crate is added.

## 10. Model tier

Standard model. The owner runs the real E2E; the matrix rows stay `not run` until then.

## 11. Common mistakes and pitfalls

- Starting `%APPDATA%\npm\gemini.cmd`: rejected by P3-2/P3-6 (BatBadBut class). Use `node_script` with `bundle/gemini.js`, resolved from `package.json` `bin`.
- Passing `--experimental-acp` to a current Gemini CLI, or `--acp` to an old one: the documented flag today is `--acp`. A version mismatch shows up as a start-up failure; edit `args` by hand and record it in the matrix.
- Putting `GEMINI_API_KEY`, `XAI_API_KEY`, `GOOGLE_APPLICATION_CREDENTIALS` or any key in `extra_env`: refused. Names go in `auth_env_names`, values are copied from the host environment at launch.
- Adding `GOOGLE_API_KEY` to the Gemini suggestion: if the host has it set, the CLI may prefer it over the login the user intended. It is an explicit user choice.
- Assuming a personal free Google login works with Gemini CLI: since 2026-06-18 it does not (Antigravity CLI replaced it); use an API key or an organization license.
- Installing Grok through WSL and pointing AgentDock at it on Windows: that is a Linux binary. Use the PowerShell installer's `grok.exe`.
- The P3-4 facade does not call ACP `authenticate`. Grok's own example client does (`xai.api_key` / `cached_token`), so Grok may refuse `session/new` until authenticated. The E2E reports it; the fix belongs to a P3-4 follow-up, not here.
- Letting an agent's own permission mode hide approvals: AgentDock only governs requests the agent sends (APR-11); `*_permission_forwarded` fails on purpose if the file is written without asking.
- Claiming a quota or subscription state for either vendor: never (CONVENTIONS section 6 invariant 7).
- Returning early in E2E when a variable is missing: shows as passed (X-4); the helpers panic with an explanation.

## 12. Reviewer checklist

- [ ] Do Gemini and Grok start only through an absolute `node` + `.js` inside `node_modules`, or an absolute real executable (never a `.cmd`/`.ps1` shim, never a shell)?
- [ ] Are the ACP switches (`--acp`, `agent stdio`) in `args` of the suggestion, matching the cited official pages?
- [ ] Do `auth_env_names` hold names only, with no value invented, and do the same names stay refused in `extra_env`?
- [ ] Does discovery still only read files (the npm roots, in the order of `docs/compatibility/acp-agents.md` "Where discovery looks for npm packages", the `prefix` line of an npmrc and nvm version directory names), skip relative `PATH` and vendor entries, and run no program (`npm prefix -g` is not called)?
- [ ] Are the eight new E2E tests `#[ignore]`, failing (not passing) when configuration is missing, and absent from CI?
- [ ] Are all new matrix rows `not run`, with every volatile fact carrying a source URL and the 2026-12-03 check date, and unverified facts marked as such?
- [ ] Is `src-tauri`, `agentdock-orchestrator` and `agentdock-policy` untouched?
