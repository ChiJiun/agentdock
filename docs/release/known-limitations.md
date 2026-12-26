# Known limitations of v0.1.0-alpha

AgentDock `v0.1.0-alpha` is an early alpha. This list is meant to be honest, not complete: if something is not described as working in the release notes, assume it does not work yet. Release gate: [#51](https://github.com/ChiJiun/agentdock/issues/51) (the alpha does not claim remote execution, a general CI cache or a fully autonomous agent).

## Installer and platform

- **The installer is not code-signed.** Windows SmartScreen will show "Windows protected your PC". Choose **More info**, then **Run anyway**, only after you have verified the SHA-256 checksum (see the release notes). The same holds for the installer the in-app update runs. Code signing needs a certificate and is an open owner decision.
- Windows 10/11 x64 only. No macOS or Linux build, no MSI.
- The app can check for updates (Settings → Updates, from `v0.1.0-alpha.1` on), but it never installs one by itself: you press "Update now" and confirm. It needs the GitHub CLI (`gh`), installed and signed in. A real download inside the app has not been checked by hand yet. You can also install the newer installer over the old version.
- The installer installs for the current user (no administrator prompt). If the WebView2 runtime is missing, the installer downloads it, so a machine without internet access needs WebView2 installed beforehand.
- AgentDock does not bundle Node.js or any agent adapter. You install the adapters you want yourself (for example `claude-agent-acp` needs Node 22, `codex-acp` needs the Codex CLI), and you need Git 2.36 or newer and, for the in-app update, pull requests and CI, the GitHub CLI.
- Uninstalling removes the program but **keeps your data** (see "Data location" below), unless you tick "Delete the application data" in the uninstaller. That option has not been checked by hand yet; you can also delete the data folder yourself.
- Builds are rebuildable from the tagged commit with the pinned toolchain and lockfiles. They are not byte-for-byte reproducible.

## Data location (may change)

- Data is kept under Local: `%LOCALAPPDATA%\dev.agentdock.desktop` (owner decision 2026-12-08, task packet P1-4). The folder name is the provisional app identifier and may still change.
- Earlier builds kept it under Roaming (`%APPDATA%\dev.agentdock.desktop`). The first start of a newer build that finds a database only in that old folder asks once: **Copy old data and restart** or **Start with empty data**. The choice is stored in `legacy-data.json` in the new folder and is not asked again; closing the app without choosing asks again on the next start. If an older AgentDock still has the old folder open, the copy is refused until you close it.
- The AgentDock app itself never moves, changes or deletes the old Roaming folder (only the uninstaller's "Delete the application data" option deletes it). After a copy, the next start names it once; delete it yourself after checking that your tasks are there. Task worktrees are next to each repository, not in the data folder, so they stay where they are.

## Git and workflow

- No merge from the app, no force push, and no deletion of branches or worktrees from the app (one exception: a branch AgentDock has just created for a task whose worktree could not be created, before any commit). Merging and deployment stay manual and need your own authorization.
- **The pull request and CI flow has never been walked through on a real GitHub repository** (it is in the app from the first build after `v0.1.0-alpha.1` that includes it, planned as `v0.1.0-alpha.2`). Its automated tests use a fake GitHub CLI. It needs an `origin` on github.com, a signed-in `gh`, and git credentials that work without a prompt.
- After "Proceed to PR", AgentDock cannot send the task back to the agent until it waits for CI. In the "Pull request" state you can cancel the task, or, after a push or a pull request creation that failed, give up and retry it.
- A repository without CI cannot complete a task through the pull request: a task that waits for CI can only be sent back or cancelled (or paused). After a send-back, once it has passed checks and review again, "Complete without PR" works.
- "Accept" needs every recorded CI check to be successful. A cancelled check does not send the task back by itself. A draft pull request is not tracked until it is marked ready on GitHub. AgentDock never merges the pull request and does not open it in a browser; it offers "Copy link".
- Checks run only the commands you configured yourself, in Settings → Checks (from `v0.1.0-alpha.2` on) or by hand in `checks.json` in the data directory. A project without checks cannot get past "Checking". The app never reads check commands from a repository or worktree, and an agent saying "tests passed" is never a check result.

## Agents and policy

- No remote execution, no CI cache, and AgentDock is not a fully autonomous agent: a human approves risky operations (except requests an Allow rule in `policy.json` approves, written by hand or created by a switch in Settings → Approvals) and each push and pull request.
- The AI review after the checks (from `v0.1.0-alpha.2` on) runs by itself with the agent of the task and cannot be turned off. Its verdict is not an approval, but it can stop a task: with blocking findings the task goes back to the agent by itself, or ends as "Failed" when the rounds are used up or the same kinds of findings come twice in a row. "Complete without PR" and "Proceed to PR" are possible only while the task is "In review" with no reviewer running (pausing the task, or closing or restarting AgentDock, does not skip the review, even after a verdict: "Resume task" starts a new reviewer and uses credit again), and no button overrules a verdict with blocking findings; the commits stay on the task's local branch. AgentDock refuses what the reviewer asks for beyond reading, but it cannot stop a reviewer that acts without asking. If the reviewer disconnects or its agent reports an error during the review, or you close AgentDock, that round leaves no result and the task becomes "Interrupted".
- Repeated denials pause a task (from `v0.1.0-alpha.2` on): 3 refused requests in a row, or 20 in total, in one agent session. Requests that expire unanswered count too, and so do requests AgentDock refuses by itself because of a path in them, for example one outside the task's worktree, and approvals answered as a denial because the agent offers no allow option. The numbers cannot be changed, and the limit does not apply to the reviewer.
- **The auto-approve switches (Settings → Approvals) apply to every project, including tasks that are already running**, until you turn them off. They cover reading files, editing files in the task worktree, and a fixed set of build and test commands; with editing and commands both on, an agent can write a program and run it without asking. A project of tier 4 asks for the build and test commands anyway.
- The "edit files" switch has **no effect for Codex** (codex-acp 2.9.0): its edit requests do not show AgentDock what they change, so they always ask. Whether the "build and test commands" switch has any effect for Gemini CLI has not been verified with a real agent.
- The reviewer session does not use the permission mode saved for its agent in Settings → Agents; the agent starts it in its own default mode. AgentDock refuses what the reviewer asks for beyond reading, but a mode in the agent's own configuration that skips requests is not seen.
- The approval card for a Codex file change shows what the agent reported before it asked, marked as unverified, or says that AgentDock cannot see the change. The report is the agent's own: it may be incomplete or differ from what is done, and it has not been checked with a real codex-acp.
- An agent's own bypass / full-access modes are **not** policy-enforced by AgentDock. The "Policy not enforced" indicator appears only in the report of a connection test in Settings → Agents, when the agent starts in such a mode; a running task does not show it yet ([#26](https://github.com/ChiJiun/agentdock/issues/26)); do not rely on AgentDock to block an agent that you run in such a mode.
- **Antigravity CLI (experimental, detected from `v0.1.0-alpha.2` on): files in the system temp folder.** agy can read and write there without a permission request. Measured with agy 1.5.30 on Windows 11 in `default` mode; other versions were not tested, and other places may not ask either. AgentDock cannot see or stop it, so do not keep secrets in the temp folder. Details: [Antigravity CLI](../compatibility/acp-agents.md#antigravity-cli-agy-acp-experimental-p3-12).
- External sessions cannot be reattached. After a restart AgentDock shows the real recorded state and does not claim that a session which cannot be resumed was resumed.
- No subscription quota or usage display; the Dogfood export only repeats a cost the agent itself reported. This is by design: the external agent owns its runtime, and AgentDock does not invent quota numbers.
- Agents running inside WSL are not supported (ADR-0002 WT-11).

## Reporting issues

Open an issue at <https://github.com/ChiJiun/agentdock/issues> and include the app version, the installer checksum and what you did. Do not paste tokens or secrets.
