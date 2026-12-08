# ACP agent compatibility matrix

Status: living document (P3-6). A row is filled **only** from a run someone actually did. `not run` means nobody has run it; it does not mean "probably works". Real agent rows are filled by the owner after running [`docs/dev/real-agent-e2e.md`](../dev/real-agent-e2e.md); a model never fills them.

## Results

| Agent | Version | Launch | OS / version | initialize | session/new | prompt streaming | cancel | permission forwarding | session modes | config options | behavior when login is needed | test date | AgentDock commit | notes |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| mock (`agentdock-mock-agent`) | workspace 0.1.0 | executable (debug build) | Windows 11 Pro 10.0.26300 | pass | pass | pass | pass | pass | pass (P3-10a) | pass (P3-10a) | n/a | 2026-11-29 | base `05ef93b` + P3-6 branch | `cargo test -p agentdock-acp --test client_mock` on the implementer's machine; Linux and `windows-latest` results are the CI jobs of the PR; `session modes` / `config options`: scenarios `modes`, `config-options`, `no-modes` on the P3-10a branch (base `b739480`), 2026-12-04 |
| claude-agent-acp | 0.109.1 (npm, checked 2026-11-22) | node_script | Windows 11 | not run | not run | not run | not run | not run | not run | not run | not run | not run | not run | needs Node >= 22 |
| claude-agent-acp | 0.109.1 | node_script | Linux (Ubuntu 24.04) | not run | not run | not run | not run | not run | not run | not run | not run | not run | not run | needs Node >= 22 |
| claude-agent-acp | standalone release binary | executable | Windows 11 x64 | not run | not run | not run | not run | not run | not run | not run | not run | not run | not run | no Node.js needed (claude-agent-acp README "Standalone executables") |
| codex-acp | 2.9.0 (npm, checked 2026-11-22) | node_script | Windows 11 | not run | not run | not run | not run | not run | not run | not run | not run | not run | not run | package `@agentclientprotocol/codex-acp`, not `@zed-industries/codex-acp` |
| codex-acp | 2.9.0 | node_script | Linux (Ubuntu 24.04) | not run | not run | not run | not run | not run | not run | not run | not run | not run | not run | |
| Gemini CLI (`@google/gemini-cli`) | 0.72.0 (npm latest, checked 2026-12-03) | node_script, `args: ["--acp"]` | Windows 11 | not run | not run | not run | not run | not run | not run | not run | not run | not run | not run | needs Node >= 20; Google login or `GEMINI_API_KEY`; see "Gemini CLI and Grok Build" below |
| Gemini CLI (`@google/gemini-cli`) | 0.72.0 | node_script, `args: ["--acp"]` | Linux (Ubuntu 24.04) | not run | not run | not run | not run | not run | not run | not run | not run | not run | not run | |
| Grok Build (`grok`) | not checked (npm `@xai-official/grok` was 1.0.100 on 2026-12-03; the installer's version was not checked) | executable, `args: ["agent", "stdio"]` | Windows 11 x64 | not run | not run | not run | not run | not run | not run | not run | not run | not run | not run | PowerShell installer; Windows is documented as "PowerShell or WSL"; see below |
| Grok Build (`grok`) | not checked | executable, `args: ["agent", "stdio"]` | Linux (Ubuntu 24.04) | not run | not run | not run | not run | not run | not run | not run | not run | not run | not run | |
| Antigravity CLI (`agy`), **experimental** | 1.5.26 latest release (2026-12-08); AgentDock requires >= 1.5.24 (P3-12) | executable `agy.exe`, `args: ["acp"]` | Windows 11 x64 | not run | not run | not run | not run | not run | not run | not run | not run | not run | not run | not an alpha gate; installed to `%LOCALAPPDATA%\agy\bin`; see "Antigravity CLI" below |

Cell values: `pass`, `fail (<short reason>)`, `not run`, `n/a`. `session modes` and `config options` (P3-10) record what the agent's `session/new` response exposes: `modes` (`currentModeId`, `availableModes`) and `configOptions` (with their categories). For a real agent write which one it sends and its mode ids, for example `yes: default, plan` or `absent`; the owner's E2E fills them, a model never does. Put the exact `claude-agent-acp` / `codex-acp` version that `package.json` reports, the Node version and the OS build in the row, and the AgentDock commit the E2E ran at.

## Gemini CLI and Grok Build (P3-8)

Both are reached through **their own official CLI in ACP mode**. AgentDock does not call the Gemini or xAI API, does not run its own agent loop, and never sees a model request: it only speaks ACP over the agent's stdin/stdout. Nothing below has been run by AgentDock; every row above is `not run`.

Facts checked on **2026-12-03** (they change; re-check before relying on them):

| | Gemini CLI | Grok Build |
| --- | --- | --- |
| ACP start command | `gemini --acp` (`--debug` adds logging). Source: https://geminicli.com/docs/cli/acp-mode/ . The page does not mention the older `--experimental-acp`; a Gemini CLI too old for `--acp` would need that flag in `args` by hand (not verified). | `grok agent stdio`. Source: https://docs.grok.com/build/cli/headless-scripting (https://docs.x.ai/build/cli/headless-scripting redirects there with HTTP 301). The page also advises `--no-auto-update` for scripts and CI; where that flag goes on the command line is not stated, so the built-in settings do not use it. |
| Install | `npm install -g @google/gemini-cli` (also `npx`, Homebrew, MacPorts). Source: https://github.com/google-gemini/gemini-cli . npm registry `@google/gemini-cli` 0.72.0: `bin.gemini = bundle/gemini.js`, `engines.node >= 20` (https://registry.npmjs.org/@google/gemini-cli/latest). | macOS/Linux `curl -fsSL https://x.ai/cli/unified/install.sh \| bash`; Windows PowerShell `irm https://x.ai/cli/unified/install.ps1 \| iex`. Source: https://docs.grok.com/build/overview . The page does not name the install directory (a third-party guide says `%USERPROFILE%\.grok\bin`; **not verified**). npm package `@xai-official/grok` 1.0.100 also exists (`bin.grok = bin/grok`, `postinstall`, per-platform optional packages, https://registry.npmjs.org/@xai-official/grok/latest); AgentDock does not discover that install because what `bin/grok` is was not checked. |
| Windows | npm install works on Windows; the repository README does not mention Windows. The npm `gemini.cmd` shim is not started (CONVENTIONS section 7): the adapter is `node_script` pointing at `...\node_modules\@google\gemini-cli\bundle\gemini.js`. | The docs say "On Windows, use PowerShell or WSL." Prebuilt Windows binaries are installed by that script; an earlier research note in this repo (`docs/research/coding-harness-comparison.md`) records the Windows build as best-effort. The adapter is `executable` pointing at `grok.exe`. A WSL install is a Linux binary and cannot be launched by AgentDock on Windows. |
| Login | Google sign-in (OAuth, state kept by the CLI) or `GEMINI_API_KEY`; Vertex AI uses `GOOGLE_API_KEY` + `GOOGLE_GENAI_USE_VERTEXAI=true`; an organization Code Assist license uses `GOOGLE_CLOUD_PROJECT`. | `grok login` (browser; `grok login --device-auth` on a remote machine) or `XAI_API_KEY`. |
| Env names AgentDock suggests (`auth_env_names`) | `GEMINI_API_KEY` only. The Vertex names are the user's explicit choice: a third-party guide says `GOOGLE_API_KEY` takes precedence when set (not verified), which could silently change the login used. | `XAI_API_KEY` |

Account status that affects whether a test can even run (corrected 2026-12-08; the 2026-12-03 wording "free individual and Google AI Pro/Ultra" matched neither source exactly): the Google Developers Blog post of 2026-05-19 (https://developers.googleblog.com/an-important-update-transitioning-gemini-cli-to-antigravity-cli/) says that from 2026-06-18 Google AI Pro / Ultra and the free Gemini Code Assist for individuals no longer serve Gemini CLI, while Gemini Code Assist Standard / Enterprise, Code Assist for GitHub, paid Gemini API keys and Agent Platform API keys keep working; https://geminicli.com/docs/cli/acp-mode/ words it as "Unpaid tier and Google One users". Owner decision 2026-12-08: Gemini CLI is a **secondary option for paid API keys and organization licenses only**; Google accounts on a personal plan use Antigravity CLI (below). `--acp` is the current flag; `--experimental-acp` is deprecated although the CLI reference page still lists only the old flag (checked 2026-12-08). Latest stable Gemini CLI: v0.72.1 (2026-12-07, https://github.com/google-gemini/gemini-cli/releases).

## Antigravity CLI (`agy acp`, experimental, P3-12)

Owner decision 2026-12-08: an **experimental** adapter, not an alpha gate and not part of the alpha walkthrough. Facts checked on **2026-12-08** (re-check before relying on them):

| | Antigravity CLI |
| --- | --- |
| ACP start command | `agy acp` (ACP v1). Sources: https://antigravity.google/docs/ide/extensions/acp/ and https://antigravity.google/docs/cli/acp/ (`agy acp --login` signs in). Neither page lists the session mode ids. |
| Versions | 1.5.0 (2026-11-04) added `agy acp` with modes default / accept-edits / plan; 1.5.4 added auto; 1.5.7 made Auto the default Agent Mode where Auto is supported; **1.5.24** (2026-12-04) fixed non-strict modes (default / accept-edits / auto) bypassing the `.env`, `.git`, `.vscode` and `~/.gemini` protections, Ask rules and `force_ask` hooks; 1.5.25 (2026-12-05) added `agentCapabilities._meta.antigravity.autoReview`, also attached to tool calls and permission requests in auto / accept-edits; 1.5.26 (2026-12-08) is the latest. Sources: https://github.com/google-antigravity/antigravity-cli/blob/main/CHANGELOG.md (no dates) and https://github.com/google-antigravity/antigravity-cli/releases (dates). |
| Install (Windows) | `install.ps1` (https://antigravity.google/cli/install.ps1) installs `agy.exe` to `%LOCALAPPDATA%\agy\bin`. https://antigravity.google/docs/cli/install : credentials in the OS keyring (Windows Credential Manager); `.env` files are not loaded; an API key is read only from `GEMINI_API_KEY`. |
| Login | Auth method ids `oauth-personal`, `oauth-business`, `gemini-api-key`, `agent-platform`, `terminal-login` (ACP docs page). AgentDock does not call `authenticate` (P3-11). |
| Terms | https://antigravity.google/docs/faq : wrapping agy in a third-party UI such as an ACP client is allowed; using plan entitlements or OAuth tokens directly in third-party software, or as a raw model proxy, is not. |
| AgentDock rules (P3-12, enforced in Rust) | refuse agy < 1.5.24 or an unreadable version; switch the session to `default` after `session/new` and log the original mode; refuse `--dangerously-skip-permissions`; the user declares the account type, and on a personal plan (or undeclared) no AgentDock task may use agy, because every task sends orchestrator prompts; `autoReview` metadata is displayed, never treated as an approval; `client_fs` off; `session/list` cwd never trusted. |

Open risks (all unverified until the owner runs the E2E):

- The P3-4 facade does not call ACP `authenticate`. The Grok example client does call it (`xai.api_key` or `cached_token`), so Grok may refuse `session/new` until it is authenticated; the E2E failure message says so. Fixing that is a P3-4 change, not part of P3-8.
- Both agents have vendor extensions and their own permission modes (Grok reads permission rules from other tools' settings, per the research note above). AgentDock only governs the permission requests an agent sends (ADR-0002 APR-11); `*_permission_forwarded` fails on purpose when the agent writes the file without asking.
- Gemini CLI loads a `.env` file by itself: it searches up from the current directory and, if none is found, reads `~/.gemini/.env`; only the first file found is used (https://geminicli.com/docs/get-started/authentication/ , checked 2026-12-03). That path bypasses AgentDock's environment allowlist, so a `.env` in the project tree or the home directory can change the login the agent uses. A base-URL variable such as `GOOGLE_GEMINI_BASE_URL` could point it at a gateway; AgentDock refuses that name in `auth_env_names` and `extra_env`, but the authentication page does not mention that variable (not verified there), and AgentDock cannot see what Gemini reads from its own `.env`.
- Neither CLI's quota or subscription state is shown by AgentDock (CONVENTIONS section 6 invariant 7).
- Adapter ids are `gemini` and `grok`; Grok Build licensing and the Issue #42 support decision still apply.

## Launch methods

| Method | When | What AgentDock starts | Windows notes |
| --- | --- | --- | --- |
| `executable` | A real binary exists (claude-agent-acp standalone release, Grok Build `grok.exe`, a Rust build) | `program args...` | Must be the real `.exe`. `.cmd`, `.bat` and `.ps1` are rejected case-insensitively (also `x.cmd.` and `x.cmd:stream`), and so are UNC paths. |
| `node_script` | npm global install | `node <package>/dist/index.js args...` | `node` is `node.exe` found in an **absolute** `PATH` entry; the script must be a `.js`, `.mjs` or `.cjs` file inside a `node_modules` package. Replaces npm's `.cmd` shim. |

### Why not the npm `.cmd` shim

- AgentDock never goes through `cmd.exe` (CONVENTIONS section 7; argument-escaping bugs of the BatBadBut class), so `%APPDATA%\npm\claude-agent-acp.cmd` cannot be started at all (P3-2 rejects it).
- P3-4 closes the connection 2 seconds after the **direct child** exits (`EXIT_GRACE` in `crates/agentdock-acp/src/client.rs`). A wrapper that exits or hands over to another process would make AgentDock see a dead agent. With `node_script` the direct child is the `node` process that owns stdin and stdout, so the connection lives exactly as long as the agent does.
- On Linux the npm bin entry is a symlink; the adapter stores the real script path from `package.json` (`bin`), not the symlink.

## Child environment

The child starts from an empty environment (P3-2 `ENV_ALLOWLIST`). Besides `PATH`, `SystemRoot`, `HOME` and friends, P3-6 added three Windows variables that an adapter cannot supply itself (`extra_env` names must be upper-case, and these are not): `SystemDrive`, `ProgramFiles` and `NUMBER_OF_PROCESSORS`. Whether a given agent really needs them is **not verified** until the owner runs the E2E on Windows; if a real run shows another missing variable, add it to the allow-list in `crates/agentdock-process/src/env.rs`, not to `extra_env`.

`extra_env` is an **allowlist** (fail closed): only `NO_COLOR`, `FORCE_COLOR`, `CLICOLOR`, `CLICOLOR_FORCE`, `LOG_LEVEL`, `RUST_LOG` and `RUST_BACKTRACE` are accepted, in exactly that upper-case spelling. Everything else is refused, because agents read many variables that replace a shell, wrap commands or send keyed requests to another host, and a denylist cannot keep up. Examples that the Claude Code environment-variable reference (https://code.claude.com/docs/en/env-vars.md) lists and that are refused: `CLAUDE_CODE_SHELL`, `CLAUDE_CODE_SHELL_PREFIX`, `CLAUDE_ENV_FILE`, `CLAUDE_CODE_GIT_BASH_PATH`, `ANTHROPIC_BASE_URL` (and `OPENAI_BASE_URL`). A name that P3-2 already passes from the host (`ENV_ALLOWLIST`, for example `ProgramFiles`, `TERM`, `LANG`, `LC_ALL`), compared case-insensitively, is also refused so the file cannot override a host value; `PSModulePath` is refused by the allowlist. Values that start like a known credential, contain NUL or exceed 1024 characters are refused.

`auth_env_names` (names only; values come from the host environment) stays checked against a denylist as a second layer: program lookup and shell variables, home and temp locations, `CODEX_PATH`, `CODEX_HOME`, `CLAUDE_CODE_EXECUTABLE`, `CLAUDE_CONFIG_DIR`, the Claude shell variables above, `INITIAL_AGENT_MODE`, proxy, certificate and base-URL variables, and every `NODE_*`, `LD_*`, `DYLD_*`, `GIT_*`, `XDG_*` name.

## Known limits

- `adapters.json` lives in the app data directory, which an agent running as the same OS user can still write. Reading it refuses a symbolic link, but the real protection has to be the P4 policy: it must refuse agent writes into AgentDock's app data directory. Until P4 lands, treat the file as user-writable only by convention.
- `adapters_save` accepts any existing executable and any `args` (they are only path- and shape-checked). P3-5 must have the user confirm the program and arguments before the first launch.
- AgentDock only governs permission requests the agent sends (ADR-0002 APR-11). If the user turns on a bypass or full-access mode in the agent's own configuration, AgentDock cannot detect it.
- Login is the agent's own business. AgentDock never touches credentials; when an agent needs a login the message is "log in to `<agent>` in a terminal". The P3-11 connection test lists the agent's reported `authMethods` verbatim and does not call ACP `authenticate` (decision 2026-12-08; revisited after the owner's walkthrough, README open question 30).
- Discovery runs no program, so it cannot check the Node version; claude-agent-acp needs Node >= 22 and reports older versions on stderr, which P3-5's `launch_failed` must show (redacted).
