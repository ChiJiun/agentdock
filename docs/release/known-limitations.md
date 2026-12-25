# Known limitations of v0.1.0-alpha

AgentDock `v0.1.0-alpha` is an early alpha. This list is meant to be honest, not complete: if something is not described as working in the release notes, assume it does not work yet. Release gate: [#51](https://github.com/ChiJiun/agentdock/issues/51) (the alpha does not claim remote execution, a general CI cache or a fully autonomous agent).

## Installer and platform

- **The installer is not code-signed.** Windows SmartScreen will show "Windows protected your PC". Choose **More info**, then **Run anyway**, only after you have verified the SHA-256 checksum (see the release notes). The same holds for the installer the in-app update runs. Code signing needs a certificate and is an open owner decision.
- Windows 10/11 x64 only. No macOS or Linux build, no MSI.
- The app can check for updates (Settings → Updates, from `v0.1.0-alpha.1` on), but it never installs one by itself: you press "Update now" and confirm. It needs the GitHub CLI (`gh`), installed and signed in. A real download inside the app has not been checked by hand yet. You can also install the newer installer over the old version.
- The installer installs for the current user (no administrator prompt). If the WebView2 runtime is missing, the installer downloads it, so a machine without internet access needs WebView2 installed beforehand.
- AgentDock does not bundle Node.js or any agent adapter. You install the adapters you want yourself (for example `claude-agent-acp` needs Node 22, `codex-acp` needs the Codex CLI), and you need Git 2.36 or newer and, for the in-app update (and later for PR features), the GitHub CLI.
- Uninstalling removes the program but **keeps your data** (see "Data location" below), unless you tick "Delete the application data" in the uninstaller. That option has not been checked by hand yet; you can also delete the data folder yourself.
- Builds are rebuildable from the tagged commit with the pinned toolchain and lockfiles. They are not byte-for-byte reproducible.

## Data location (may change)

- Data is kept under Local: `%LOCALAPPDATA%\dev.agentdock.desktop` (owner decision 2026-12-08, task packet P1-4). The folder name is the provisional app identifier and may still change.
- Earlier builds kept it under Roaming (`%APPDATA%\dev.agentdock.desktop`). The first start of a newer build that finds a database only in that old folder asks once: **Copy old data and restart** or **Start with empty data**. The choice is stored in `legacy-data.json` in the new folder and is not asked again; closing the app without choosing asks again on the next start. If an older AgentDock still has the old folder open, the copy is refused until you close it.
- The AgentDock app itself never moves, changes or deletes the old Roaming folder (only the uninstaller's "Delete the application data" option deletes it). After a copy, the next start names it once; delete it yourself after checking that your tasks are there. Task worktrees are next to each repository, not in the data folder, so they stay where they are.

## Git and workflow

- No merge from the app, no force push, and no deletion of branches or worktrees from the app (one exception: a branch AgentDock has just created for a task whose worktree could not be created, before any commit). Merging and deployment stay manual and need your own authorization.
- **No push, no pull request and no CI evidence in the app yet** (as of `v0.1.0-alpha.2`). The code that pushes and creates a pull request after your approval is merged, but no button takes a task to that step. A task ends with "Complete without PR".
- Repositories without CI will not be able to complete the pull-request path once it exists; "Complete without PR" stays the way to finish there.
- Checks run only the commands you configured yourself, in Settings → Checks (from `v0.1.0-alpha.2` on) or by hand in `checks.json` in the data directory. A project without checks cannot get past "Checking". The app never reads check commands from a repository or worktree, and an agent saying "tests passed" is never a check result.

## Agents and policy

- No remote execution, no CI cache, and AgentDock is not a fully autonomous agent: a human approves risky operations (except requests a hand-written Allow rule in `policy.json` approves) and the pull request.
- The AI review after the checks (from `v0.1.0-alpha.2` on) runs by itself with the agent of the task and cannot be turned off. Its verdict is not an approval, but it can stop a task: with blocking findings the task goes back to the agent by itself, or ends as "Failed" when the rounds are used up or the same kinds of findings come twice in a row. "Complete without PR" is possible only while the task is "In review" with no reviewer running (pausing the task, or closing or restarting AgentDock, does not skip the review, even after a verdict: "Resume task" starts a new reviewer and uses credit again), and no button overrules a verdict with blocking findings; the commits stay on the task's local branch. AgentDock refuses what the reviewer asks for beyond reading, but it cannot stop a reviewer that acts without asking. If the reviewer disconnects or its agent reports an error during the review, or you close AgentDock, that round leaves no result and the task becomes "Interrupted".
- Repeated denials pause a task (from `v0.1.0-alpha.2` on): 3 refused requests in a row, or 20 in total, in one agent session. Requests that expire unanswered count too, and so do requests AgentDock refuses by itself because of a path in them, for example one outside the task's worktree, and approvals answered as a denial because the agent offers no allow option. The numbers cannot be changed, and the limit does not apply to the reviewer.
- An agent's own bypass / full-access modes are **not** policy-enforced by AgentDock. The "Policy not enforced" indicator appears only in the report of a connection test in Settings → Agents, when the agent starts in such a mode; a running task does not show it yet ([#26](https://github.com/ChiJiun/agentdock/issues/26)); do not rely on AgentDock to block an agent that you run in such a mode.
- **Antigravity CLI (experimental, detected from `v0.1.0-alpha.2` on): files in the system temp folder.** agy can read and write there without a permission request. Measured with agy 1.5.30 on Windows 11 in `default` mode; other versions were not tested, and other places may not ask either. AgentDock cannot see or stop it, so do not keep secrets in the temp folder. Details: [Antigravity CLI](../compatibility/acp-agents.md#antigravity-cli-agy-acp-experimental-p3-12).
- External sessions cannot be reattached. After a restart AgentDock shows the real recorded state and does not claim that a session which cannot be resumed was resumed.
- No subscription quota or usage display; the Dogfood export only repeats a cost the agent itself reported. This is by design: the external agent owns its runtime, and AgentDock does not invent quota numbers.
- Agents running inside WSL are not supported (ADR-0002 WT-11).

## Reporting issues

Open an issue at <https://github.com/ChiJiun/agentdock/issues> and include the app version, the installer checksum and what you did. Do not paste tokens or secrets.
