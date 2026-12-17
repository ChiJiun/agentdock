# Real agent E2E (owner steps)

These tests start the real Claude Code, Codex, Gemini CLI and Grok Build ACP adapters and need accounts, network and a logged-in machine, so only the owner runs them. A model must never claim they passed. They are `#[ignore]`d, and when the configuration is missing they **fail** (a skipped test looks like a passed one, ADR-0002 X-4).

Tests live in `crates/agentdock-acp/tests/real_agent_e2e.rs` (the packet names `agentdock-orchestrator`, which does not exist yet; see the file header).

## 1. Install the agents (your decision)

Global npm installs change your machine; AgentDock never downloads or bundles agents (ADR-0002 decision 4), and an implementer must ask before installing anything.

```bash
npm install -g @agentclientprotocol/claude-agent-acp   # needs Node >= 22
npm install -g @agentclientprotocol/codex-acp
```

Gemini CLI and Grok Build (P3-8) are started through their own official CLI in ACP mode; AgentDock never calls their model APIs. Facts checked 2026-12-03 (sources and caveats: `docs/compatibility/acp-agents.md`):

```bash
# Gemini CLI: npm package, needs Node >= 20. Started as `node <...>/@google/gemini-cli/bundle/gemini.js --acp`.
npm install -g @google/gemini-cli
# Grok Build (macOS/Linux): standalone binary. Started as `grok agent stdio`.
curl -fsSL https://x.ai/cli/unified/install.sh | bash
```

```powershell
# Grok Build on Windows (PowerShell; the docs say "use PowerShell or WSL"; WSL cannot be launched by AgentDock on Windows).
irm https://x.ai/cli/unified/install.ps1 | iex
```

Read those install scripts yourself first; they are the vendor's, not AgentDock's. Find the real binary afterwards with `Get-Command grok` (PowerShell) or `command -v grok`; the adapter needs the absolute path to the real `grok.exe` / `grok`, never a `.cmd` shim.

Use these package names. `@zed-industries/codex-acp` is a different repository. For Claude you can instead download the standalone release binary of claude-agent-acp (no Node.js needed) and use the `executable` launch method.

## 2. Log in

Log in with each agent's own tool in a terminal (Claude Code login; Codex login or `CODEX_API_KEY` / `OPENAI_API_KEY`; `ANTHROPIC_API_KEY` for Claude; Gemini CLI: run `gemini` once and sign in, or set `GEMINI_API_KEY`; Grok Build: `grok login` (`grok login --device-auth` on a remote machine) or set `XAI_API_KEY`). Gemini CLI no longer serves free and Google AI Pro/Ultra accounts (replaced by Antigravity CLI on 2026-06-18, per Google's notice in the Gemini CLI README), so a personal free login may not work; an API key or an organization Code Assist license is the supported route. AgentDock does not touch credentials. Keep both agents in their normal permission mode: if an agent runs in bypass or full-access mode the permission test fails on purpose (ADR-0002 APR-11).

## 3. Create the adapters file for the test

Either use the app's discovery (it only suggests, and it also looks in nvm-windows installs and the npm `prefix` setting: `docs/compatibility/acp-agents.md` "Where discovery looks for npm packages"; you confirm and it writes `adapters.json` in the app data directory) and copy that file, or write one by hand. Paths must be absolute and exist. Windows example (adjust the user name and versions):

```json
{
  "version": 1,
  "adapters": [
    {
      "id": "claude",
      "label": "Claude Code (claude-agent-acp)",
      "launch": {
        "type": "node_script",
        "node": "C:\\Program Files\\nodejs\\node.exe",
        "script": "C:\\Users\\you\\AppData\\Roaming\\npm\\node_modules\\@agentclientprotocol\\claude-agent-acp\\dist\\index.js"
      },
      "auth_env_names": ["ANTHROPIC_API_KEY"]
    },
    {
      "id": "codex",
      "label": "Codex (codex-acp)",
      "launch": {
        "type": "node_script",
        "node": "C:\\Program Files\\nodejs\\node.exe",
        "script": "C:\\Users\\you\\AppData\\Roaming\\npm\\node_modules\\@agentclientprotocol\\codex-acp\\dist\\index.js"
      },
      "auth_env_names": ["CODEX_API_KEY", "OPENAI_API_KEY"]
    }
  ]
}
```

Gemini CLI (Windows paths; adjust versions) and Grok Build entries, to add to the same `adapters` array. `args` are the ACP switches and must be exactly as shown:

```json
{
  "id": "gemini",
  "label": "Gemini CLI (@google/gemini-cli)",
  "launch": {
    "type": "node_script",
    "node": "C:\\Program Files\\nodejs\\node.exe",
    "script": "C:\\Users\\you\\AppData\\Roaming\\npm\\node_modules\\@google\\gemini-cli\\bundle\\gemini.js"
  },
  "args": ["--acp"],
  "auth_env_names": ["GEMINI_API_KEY"]
},
{
  "id": "grok",
  "label": "Grok Build (grok)",
  "launch": { "type": "executable", "program": "C:\\Users\\you\\.grok\\bin\\grok.exe" },
  "args": ["agent", "stdio"],
  "auth_env_names": ["XAI_API_KEY"]
}
```

`C:\Users\you\.grok\bin\grok.exe` is only where a third-party guide says the Windows installer puts the binary; use the path `Get-Command grok` prints. On Linux use the absolute path of `grok` and of `@google/gemini-cli/bundle/gemini.js` below your npm global `lib/node_modules`. If you use Gemini with Vertex AI or an organization license, add `GOOGLE_API_KEY`, `GOOGLE_GENAI_USE_VERTEXAI` and `GOOGLE_CLOUD_PROJECT` to that adapter's `auth_env_names` yourself (names only).

Do not put API keys in this file: `auth_env_names` lists names only, and the values are copied from your environment at launch. The file is validated like the app does (no `.cmd` shims, no relative paths, script inside `node_modules`, no forbidden `extra_env`).

## 4. Run

Linux (Bash):

```bash
AGENTDOCK_REAL_AGENT_E2E=1 AGENTDOCK_E2E_ADAPTERS=/path/to/adapters.json \
  cargo test -p agentdock-acp --test real_agent_e2e -- --ignored --test-threads=1
```

Windows (PowerShell):

```powershell
$env:AGENTDOCK_REAL_AGENT_E2E = "1"
$env:AGENTDOCK_E2E_ADAPTERS = "C:\path\to\adapters.json"
cargo test -p agentdock-acp --test real_agent_e2e -- --ignored --test-threads=1
```

`git` must be on `PATH` (each test makes a temporary repository). Run a single agent with a name filter, for example `-- --ignored claude_`.

Expected: 16 tests pass when all four agents are configured (`claude_`, `codex_`, `gemini_` and `grok_` times `prompt_roundtrip`, `cancel_midturn`, `permission_forwarded`, `shutdown_reaps_tree`). With the variables unset the same command fails with a message saying what is missing. An agent that is not in your adapters file, or is not installed or logged in, **fails** its tests with an explanation (it is never silently skipped, ADR-0002 X-4): run only the agents you set up, for example `-- --ignored gemini_` or `-- --ignored grok_`. CI never runs any of them.

Before a manual Grok run, turn off its background self-update so the binary does not change mid-test: put `auto_update = false` under `[cli]` in `~/.grok/config.toml` (https://docs.grok.com/build/cli/headless-scripting , checked 2026-12-03; the page also offers `--no-auto-update` for a single run, but the built-in adapter settings do not pass it). Record the Grok version in the matrix.

Ignored E2E tests (all in `crates/agentdock-acp/tests/real_agent_e2e.rs`; last passing commit: **none yet**, skipped is not green):

- `claude_prompt_roundtrip`, `claude_cancel_midturn`, `claude_permission_forwarded`, `claude_shutdown_reaps_tree`
- `codex_prompt_roundtrip`, `codex_cancel_midturn`, `codex_permission_forwarded`, `codex_shutdown_reaps_tree`
- `gemini_prompt_roundtrip`, `gemini_cancel_midturn`, `gemini_permission_forwarded`, `gemini_shutdown_reaps_tree`
- `grok_prompt_roundtrip`, `grok_cancel_midturn`, `grok_permission_forwarded`, `grok_shutdown_reaps_tree`

Gemini and Grok specifics: the first run can be slow (cold Node start, token refresh). If `session/new` fails with an authentication message, record it in the matrix instead of working around it: AgentDock's ACP facade does not call `authenticate` yet (P3-4), and Grok's own example client does.

| Test | What it proves | If it fails |
| --- | --- | --- |
| `*_prompt_roundtrip` | initialize, `session/new`, a streamed reply containing `pong`, stop reason `EndTurn` | Check the login and the Node version (stderr is not shown by this test; run the adapter by hand to read it). |
| `*_cancel_midturn` | `session/cancel` after the first streamed text ends the turn as `Cancelled` within 10 s | Record the agent version in the matrix. |
| `*_permission_forwarded` | at least one permission request arrives, every one is rejected, and `agentdock-e2e.txt` does not exist | "may be in bypass/full-access mode": check the agent's own settings. |
| `*_shutdown_reaps_tree` | `shutdown` returns within 5 s and the last event is `Closed(ShutDown)` | While it runs, check Task Manager (`ps` on Linux): no `node` or agent child may remain afterwards. The test cannot see the agent's pid, so this last step is manual. |

Not covered because P3-5b (`SessionRuntime`, store) is not merged: the session being `idle` in the store and the closing transition carrying `outcome: cancelled`.

## 5. Fill the matrix

Edit `docs/compatibility/acp-agents.md`: one row per agent, launch method and OS, with the exact agent version (`package.json` `version`), Node version, OS build, date and the AgentDock commit. Write `fail (<reason>)` rather than leaving `not run` when a test failed. Commit the matrix change in a PR.
