# ACP agent compatibility matrix

Status: living document (P3-6). A row is filled **only** from a run someone actually did. `not run` means nobody has run it; it does not mean "probably works". Real agent rows are filled by the owner after running [`docs/dev/real-agent-e2e.md`](../dev/real-agent-e2e.md); a model never fills them.

## Results

| Agent | Version | Launch | OS / version | initialize | session/new | prompt streaming | cancel | permission forwarding | behavior when login is needed | test date | AgentDock commit | notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| mock (`agentdock-mock-agent`) | workspace 0.1.0 | executable (debug build) | Windows 11 Pro 10.0.26300 | pass | pass | pass | pass | pass | n/a | 2026-11-29 | base `05ef93b` + P3-6 branch | `cargo test -p agentdock-acp --test client_mock` on the implementer's machine; Linux and `windows-latest` results are the CI jobs of the PR |
| claude-agent-acp | 0.109.1 (npm, checked 2026-11-22) | node_script | Windows 11 | not run | not run | not run | not run | not run | not run | not run | not run | needs Node >= 22 |
| claude-agent-acp | 0.109.1 | node_script | Linux (Ubuntu 24.04) | not run | not run | not run | not run | not run | not run | not run | not run | needs Node >= 22 |
| claude-agent-acp | standalone release binary | executable | Windows 11 x64 | not run | not run | not run | not run | not run | not run | not run | not run | no Node.js needed (claude-agent-acp README "Standalone executables") |
| codex-acp | 2.9.0 (npm, checked 2026-11-22) | node_script | Windows 11 | not run | not run | not run | not run | not run | not run | not run | not run | package `@agentclientprotocol/codex-acp`, not `@zed-industries/codex-acp` |
| codex-acp | 2.9.0 | node_script | Linux (Ubuntu 24.04) | not run | not run | not run | not run | not run | not run | not run | not run | |

Cell values: `pass`, `fail (<short reason>)`, `not run`, `n/a`. Put the exact `claude-agent-acp` / `codex-acp` version that `package.json` reports, the Node version and the OS build in the row, and the AgentDock commit the E2E ran at.

## Launch methods

| Method | When | What AgentDock starts | Windows notes |
| --- | --- | --- | --- |
| `executable` | A real binary exists (claude-agent-acp standalone release, a Rust build) | `program args...` | Must be the real `.exe`. `.cmd`, `.bat` and `.ps1` are rejected case-insensitively (also `x.cmd.` and `x.cmd:stream`), and so are UNC paths. |
| `node_script` | npm global install | `node <package>/dist/index.js args...` | `node` is `node.exe` found in an **absolute** `PATH` entry; the script must be a `.js`, `.mjs` or `.cjs` file inside a `node_modules` package. Replaces npm's `.cmd` shim. |

### Why not the npm `.cmd` shim

- AgentDock never goes through `cmd.exe` (CONVENTIONS section 7; argument-escaping bugs of the BatBadBut class), so `%APPDATA%\npm\claude-agent-acp.cmd` cannot be started at all (P3-2 rejects it).
- P3-4 closes the connection 2 seconds after the **direct child** exits (`EXIT_GRACE` in `crates/agentdock-acp/src/client.rs`). A wrapper that exits or hands over to another process would make AgentDock see a dead agent. With `node_script` the direct child is the `node` process that owns stdin and stdout, so the connection lives exactly as long as the agent does.
- On Linux the npm bin entry is a symlink; the adapter stores the real script path from `package.json` (`bin`), not the symlink.

## Child environment

The child starts from an empty environment (P3-2 `ENV_ALLOWLIST`). Besides `PATH`, `SystemRoot`, `HOME` and friends, P3-6 added three Windows variables that an adapter cannot supply itself (`extra_env` names must be upper-case, and these are not): `SystemDrive`, `ProgramFiles` and `NUMBER_OF_PROCESSORS`. Whether a given agent really needs them is **not verified** until the owner runs the E2E on Windows; if a real run shows another missing variable, add it to the allow-list in `crates/agentdock-process/src/env.rs`, not to `extra_env`.

`extra_env` refuses (case-insensitive): program lookup and shell variables (`PATH`, `PATHEXT`, `COMSPEC`, `SystemRoot`, `WINDIR`, `SHELL`, `BASH_ENV`, `ENV`), home and temp locations (`HOME`, `USERPROFILE`, `APPDATA`, `LOCALAPPDATA`, `TEMP`, ...), `CODEX_PATH`, `CODEX_HOME`, `CLAUDE_CODE_EXECUTABLE`, `CLAUDE_CONFIG_DIR`, `INITIAL_AGENT_MODE`, proxy and certificate variables, and every `NODE_*`, `LD_*`, `DYLD_*`, `GIT_*`, `XDG_*` name, plus names ending in `_KEY`, `_TOKEN`, `_SECRET`, `_PASSWORD`, `_PASSWD`, `_CREDENTIALS`, and values that start like a known credential. `XDG_CONFIG_HOME` is refused because it makes git, gh and other tools read different settings. Secrets go in `auth_env_names` (names only; values come from the host environment).

## Known limits

- AgentDock only governs permission requests the agent sends (ADR-0002 APR-11). If the user turns on a bypass or full-access mode in the agent's own configuration, AgentDock cannot detect it.
- Login is the agent's own business. AgentDock never touches credentials; when an agent needs a login the message is "log in to `<agent>` in a terminal".
- Discovery runs no program, so it cannot check the Node version; claude-agent-acp needs Node >= 22 and reports older versions on stderr, which P3-5's `launch_failed` must show (redacted).
