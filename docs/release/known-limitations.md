# Known limitations of v0.1.0-alpha

AgentDock `v0.1.0-alpha` is an early alpha. This list is meant to be honest, not complete: if something is not described as working in the release notes, assume it does not work yet. Release gate: [#51](https://github.com/ChiJiun/agentdock/issues/51) (the alpha does not claim remote execution, a general CI cache or a fully autonomous agent).

## Installer and platform

- **The installer is not code-signed.** Windows SmartScreen will show "Windows protected your PC". Choose **More info**, then **Run anyway**, only after you have verified the SHA-256 checksum (see the release notes). Code signing needs a certificate and is an open owner decision.
- Windows 10/11 x64 only. No macOS or Linux build, no MSI, no auto-update; to upgrade, install the newer installer by hand.
- The installer installs for the current user (no administrator prompt). If the WebView2 runtime is missing, the installer downloads it, so a machine without internet access needs WebView2 installed beforehand.
- AgentDock does not bundle Node.js or any agent adapter. You install the adapters you want yourself (for example `claude-agent-acp` needs Node 22, `codex-acp` needs the Codex CLI), and you need Git 2.36 or newer and, for PR features, the GitHub CLI.
- Uninstalling removes the program but **keeps your data** (see "Data location" below). Delete the data folder by hand if you want a clean removal.
- Builds are rebuildable from the tagged commit with the pinned toolchain and lockfiles. They are not byte-for-byte reproducible.

## Data location (may change)

- Data is kept under Local: `%LOCALAPPDATA%\dev.agentdock.desktop` (owner decision 2026-12-08, task packet P1-4). The folder name is the provisional app identifier and may still change.
- Earlier builds kept it under Roaming (`%APPDATA%\dev.agentdock.desktop`). The first start of a newer build that finds a database only in that old folder asks once: **Copy old data and restart** or **Start with empty data**. The choice is stored in `legacy-data.json` in the new folder and is not asked again; closing the app without choosing asks again on the next start. If an older AgentDock still has the old folder open, the copy is refused until you close it.
- AgentDock never moves, changes or deletes the old Roaming folder. After a copy, the next start names it once; delete it yourself after checking that your tasks are there. Task worktrees are next to each repository, not in the data folder, so they stay where they are.

## Git and workflow

- No merge from the app, no force push, and no deletion of branches or worktrees from the app. Merging and deployment stay manual and need your own authorization.
- Repositories without CI cannot complete the pull-request path.
- Checks run only the commands you configured yourself (in `checks.json` in the data directory). The app never reads check commands from a repository or worktree, and an agent saying "tests passed" is never a check result.

## Agents and policy

- No remote execution, no CI cache, and AgentDock is not a fully autonomous agent: a human approves risky operations and the pull request.
- An agent's own bypass / full-access modes are **not** policy-enforced by AgentDock. The "Policy not enforced" indicator is not implemented yet ([#26](https://github.com/ChiJiun/agentdock/issues/26)); do not rely on AgentDock to block an agent that you run in such a mode.
- **Antigravity CLI (experimental, not in `v0.1.0-alpha.1`; planned for the next alpha): files in the system temp folder.** agy can read and write there without a permission request. Measured with agy 1.5.30 on Windows 11 in `default` mode; other versions were not tested, and other places may not ask either. AgentDock cannot see or stop it, so do not keep secrets in the temp folder. Details: [Antigravity CLI](../compatibility/acp-agents.md#antigravity-cli-agy-acp-experimental-p3-12).
- External sessions cannot be reattached. After a restart AgentDock shows the real recorded state and does not claim that a session which cannot be resumed was resumed.
- No subscription quota or usage display. This is by design: the external agent owns its runtime, and AgentDock does not invent quota numbers.
- Agents running inside WSL are not supported (ADR-0002 WT-11).

## Reporting issues

Open an issue at <https://github.com/ChiJiun/agentdock/issues> and include the app version, the installer checksum and what you did. Do not paste tokens or secrets.
