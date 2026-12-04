# Windows environment check (P5-4)

> **繁中摘要**：設定區的「環境檢查」面板與 composer 下方的一行提醒，說明 AgentDock 在這台電腦上找到哪些工具。檢查是**唯讀**的：只會執行 `git --version` 與 `node --version`（絕對路徑、5 秒逾時），其餘只看檔案是否存在；**不安裝、不升級、不改 PATH、不寫任何系統或 agent 設定**。要不要安裝由使用者自己決定，面板只顯示官方安裝說明的網址（文字，可選取複製；目前 app 內點擊無法開啟系統瀏覽器，見「Install links」）。

Command: `environment_report` (Tauri, read-only). Code: `crates/agentdock-integrations/src/env_check.rs`, `src-tauri/src/commands/environment.rs`, `src/components/EnvironmentPanel.tsx`, `src/components/EnvironmentWarning.tsx`. The result is kept in memory only; it is not written to the event log.

## What is checked

| Probe | How it is found | Started? | Severity when not found |
| --- | --- | --- | --- |
| `git` | Absolute `PATH` entries only (relative and empty entries are skipped, the current directory is never searched), same rules as the P5-1 Git wrapper. `git --version` must be 2.36 or later; `.windows.` in the version means Git for Windows. | `git --version` | **Blocking**: AgentDock needs Git for worktrees. |
| `git_bash` (Windows) | `<Git folder>\bin\bash.exe`, where `<Git folder>` is the parent of the `cmd` or `bin` folder that holds `git.exe` (for `<Git folder>\mingw64\bin\git.exe`, also `mingw32` / `clangarm64`, one level higher). Any other location: `git_root_unknown`. | never | **Advisory** |
| `git_bash` (Linux, macOS) | `bash` in an absolute `PATH` entry (reported under the `git_bash` id; there is no separate value). | never | Info |
| `claude_git_bash_path` (Windows) | Only when the variable `CLAUDE_CODE_GIT_BASH_PATH` is set in **AgentDock's own process environment**: is it an absolute path to an existing file called `bash.exe`? A relative path is never resolved (`not_bash_exe`). | never | **Advisory** |
| `pwsh` (Windows) | Absolute `PATH` entries, then `%ProgramFiles%\PowerShell\7\pwsh.exe`. | never | Info |
| `windows_powershell` (Windows) | `%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe`. | never | Info |
| `node` | Absolute `PATH` entries. | `node --version` | **Blocking** only when a configured adapter launches a Node script (`node_script`), otherwise Info. |
| `wsl` (Windows) | `%SystemRoot%\System32\wsl.exe` exists. WSL is never started. | never | Info |

`git --version` and `node --version` run through the P3-2 process supervisor: empty environment plus an allowlist, no console window, the whole process tree is killed afterwards, 5 s timeout, at most 4 KiB of output read. A non-zero exit, more output, or no answer within 5 s is `unusable` / `version_unreadable`.

Paths are shown with the home folder (`USERPROFILE` on Windows, `HOME` elsewhere) replaced by `~`.

**Environment variables**: only AgentDock's own process environment is read. A `CLAUDE_CODE_GIT_BASH_PATH` written in Claude Code's `settings.json` (`env` key) is not visible here: AgentDock does not read agent configuration files. The probe then reports nothing for it, even though Claude Code may use it.

**Checks not run on this platform**: checks in `checks.json` whose `platforms` does not include this OS are listed in the panel (from every project; the list has no project names). They are not run and not counted as passed (P6-1).

**Unreadable settings files**: if `adapters.json` or `checks.json` in the app data folder exists but cannot be read, it is treated as empty and the panel says so. With an unreadable `adapters.json`, `node` may show as Info although a Node-script adapter needs it.

## Blocking vs advisory

- **Blocking** is what AgentDock itself needs (Git), or Node when an adapter is a Node script. The launch is stopped by the existing errors of the Git wrapper (P5-1) and the adapter launcher (P3-6); the panel explains why.
- **Advisory** is what an agent may use. Claude Code on native Windows works without Git for Windows: it then runs shell commands with its PowerShell tool. With Git for Windows it uses Git Bash for its Bash tool, and `CLAUDE_CODE_GIT_BASH_PATH` (set in Claude Code's own `settings.json`) tells it where `bash.exe` is. AgentDock never writes that setting; the agent owns its configuration.
- **Info** is shown for completeness only.

The composer warning shows the first failed blocking probe, or a failed advisory probe used by the chosen adapter (by any configured adapter while no adapter is chosen). It never blocks a launch.

## Where to install (the user's decision)

Addresses checked 2026-12-04. The panel and the composer warning show them as **selectable text, not links** (see "Install links" below).

- Git for Windows: https://git-scm.com/install/windows (`https://git-scm.com/downloads/win`, which the packet and the Claude Code docs name, now redirects here).
- Claude Code on Windows (Git Bash optional, PowerShell tool without it, `CLAUDE_CODE_GIT_BASH_PATH`): https://code.claude.com/docs/en/setup
- PowerShell 7 on Windows (Microsoft Learn): https://learn.microsoft.com/en-us/powershell/scripting/install/install-powershell-on-windows
- Node.js: https://nodejs.org/en/download

## Install links: deviation from the packet

P5-4 §1 says the install page is "opened in the system browser by the user's click". That does not work yet, so the addresses are plain text to copy:

- A `<a target="_blank">` click asks the webview for a new window. Without a new-window handler, Tauri 2 (2.12.7, `webview/mod.rs`) and wry (0.57.4, WebView2 `webview2/mod.rs`) drop that request on Windows, and `src-tauri` registers none (`on_new_window`).
- The opener plugin, the usual way to open the system browser, is not allowed: `src-tauri/tests/ipc_fixtures.rs` refuses any `opener:` permission in the capability.

Opening the browser needs an owner decision on the mechanism (for example a typed command that opens only the fixed install addresses above, or the opener plugin limited to those URLs); until then the user copies the address.

## Not covered

No install, upgrade or repair (no `winget`, no `npm -g`, no PATH edit). WSL is never started and no check runs inside WSL (V1). Shell variables of agents that are not in alpha (for example Kimi's `KIMI_SHELL_PATH`) are added with that adapter. AgentDock has no Git path setting yet, so `git` is looked up on `PATH` only.
