# P5-4: Windows environment check (Git for Windows, Git Bash and other shells, platform-limited checks; read-only, never installs)

> **繁中摘要**：一個 PR。新增唯讀的環境檢查：找出 Git for Windows（`git.exe` 路徑與版本，沿用 P5-1 的 `Git::discover` 規則）、Git Bash（`<git 安裝根目錄>\bin\bash.exe`，以及使用者環境變數 `CLAUDE_CODE_GIT_BASH_PATH` 指到的檔案是否存在）、PowerShell 7（`pwsh.exe`）與 Windows PowerShell、`node`（給 `node_script` adapter）、`wsl.exe` 是否存在（只看檔案，不啟動 WSL）。結果在設定頁「環境」面板與 adapter 啟動前顯示：AgentDock 自己需要的（git）缺了就標「阻擋」，agent 才需要的（例如 Claude Code 的 Bash 工具需要 Git Bash，沒有時它改用 PowerShell）只標「提醒」並附官方文件連結。P6-1 的 check 可以標 `platforms`（例如只在 Linux 跑），本包在面板與 task 的 check 清單明白標出「此平台不執行」。**永遠不自動安裝、不改 PATH、不寫任何系統或使用者設定**，只顯示安裝說明連結。模型等級：一般模型可。

Issues: #6, #10 | Gate (#51): G1 (Windows usability) | Model tier: **S**

Line numbers refer to main `3584f3a` unless a line names another commit (README "Status" line). Lines first checked at `bc75159` lie in files that did not change between `bc75159` and `3584f3a`, so they are the same at `3584f3a`.

## 1. Goal and non-goals

Goals:

- `env_check::run(inputs) -> EnvReport`: read-only probes, each with a status `found` / `missing` / `unusable` and a short fixed reason.
- Probes (Windows; on Linux/macOS only `git`, `node`, `bash` from absolute `PATH` entries):

  | Probe | How | Needed by | Severity when missing |
  | --- | --- | --- | --- |
  | `git` | P5-1 `Git::discover` rules (settings path, else absolute `PATH` entries), `git --version` ≥ `MIN_GIT`; `.windows.` in the version → `distribution: git_for_windows` | AgentDock (worktrees, P5) | `blocking` |
  | `git_bash` | `<git root>\bin\bash.exe`, where `<git root>` is the parent of the `cmd` or `bin` directory holding `git.exe` | Claude Code Bash tool (optional) | `advisory` |
  | `claude_git_bash_path` | only when the user's environment has `CLAUDE_CODE_GIT_BASH_PATH`: does the file exist and end in `bash.exe` | Claude Code | `advisory` |
  | `pwsh` | absolute `PATH` entries, then `%ProgramFiles%\PowerShell\7\pwsh.exe` | user checks that run `pwsh` | `info` |
  | `windows_powershell` | `%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe` | user checks | `info` |
  | `node` | absolute `PATH` entries; `node --version` | `node_script` adapters (P3-6) | `blocking` only if an adapter uses `node_script`, else `info` |
  | `wsl` | `%SystemRoot%\System32\wsl.exe` exists (never run) | information for Linux-only checks | `info` |

- Platform-limited checks: list every P6-1 check whose `platforms` excludes the current OS, as "not run on this platform". The field is P6-1 §4 `CheckDef.platforms`; its gate effect (not run, not counted, and BLOCKED in `verifying` when no check is runnable on this OS) is P6-1 §5 P6-1b step 3 and P8-3 §1 "Verify".
- UI: an "Environment" panel in settings and a one-line warning (`EnvironmentWarning`) in the composer dock when a `blocking` probe failed or the chosen adapter has an `advisory` probe failed; both link to the vendor's install page (opened in the system browser by the user's click).
- `docs/dev/windows-environment.md`: what each probe means and where to install it.

Non-goals: installing, upgrading or repairing anything (no `winget`, no `npm -g`, no PATH edits); writing `CLAUDE_CODE_GIT_BASH_PATH` or any agent setting (the agent owns its config); starting WSL or running Linux checks inside WSL (V1); shell probes for agents not in alpha (Kimi `KIMI_SHELL_PATH` and others are added with that adapter, research report line 132); running the probes from the agent process.

## 2. Prerequisites and parallel work

- Prerequisites: P5-1 (`Git::discover`, `parse_version`, `MIN_GIT`), P3-6 (adapter file: which adapters use `node_script`), P3-7 (Tauri state and settings route), P6-1a (`CheckDef.platforms`).
- Parallel: P3-9, P3-10, P4-5, P4-6, P6-3.

## 3. Files

- New: `crates/agentdock-integrations/src/env_check.rs`, `crates/agentdock-integrations/tests/env_check.rs`, `src-tauri/src/commands/environment.rs`, `src/ipc/environment.ts`, `src/components/EnvironmentPanel.tsx`, `src/components/EnvironmentPanel.test.tsx`, `src/components/EnvironmentWarning.tsx` (the one-line launch warning), `src-tauri/tests/fixtures/ipc/env_report.json` (`{ "report": <an EnvReport with one blocking and one advisory probe>, "probes": [..], "statuses": [..], "severities": [..], "reasons": [..] }`: the IPC fixture for the IPC-only enums `Probe`, `ProbeStatus`, `Severity` and the `REASONS` keys, CONVENTIONS §0 rule 10 (a); same pattern as P1-2's `app_info.json`), `docs/dev/windows-environment.md`.
- Modified: `crates/agentdock-integrations/src/lib.rs` (created by P5-1, a prerequisite), the registration of `environment_report` (CONVENTIONS §0 rule 8): `src-tauri/src/commands.rs` (module root, `pub mod environment;`), `src-tauri/src/lib.rs` (`generate_handler!`), `src-tauri/build.rs` (AppManifest), `src-tauri/capabilities/default.json` (`allow-environment-report`), `src-tauri/tests/command_registration.rs` (new if no earlier packet created it, README "Shared files"; `COMMANDS` gains `environment_report`), `src/App.tsx` (renders `EnvironmentWarning` in the composer dock next to `compose-footnote`, App.tsx line 288 on main `bba2620`; there is no separate task launch form yet), `src/i18n/messages.ts`.
- Ripple (search-driven, CONVENTIONS §0 rule 6: re-run on the current main over `crates`, `src-tauri` and every workspace member before implementing and before opening the PR; update every hit): this packet adds no field or variant to a type that exists on main. The new command is registered where the existing ones are: `rg -n "generate_handler|commands::" src-tauri` (known on main `bba2620`: `src-tauri/src/lib.rs` 21–27).

Modified (manifests, the `+` entries below, §9): `src-tauri/Cargo.toml`.

Crate deps used: agentdock-integrations: agentdock-core, serde, thiserror, tokio; src-tauri: +agentdock-integrations, serde, tauri

## 4. Public types and signatures

```rust
// crates/agentdock-integrations/src/env_check.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Probe { Git, GitBash, ClaudeGitBashPath, Pwsh, WindowsPowershell, Node, Wsl }   // IPC-only: env_report.json `probes`
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeStatus { Found, Missing, Unusable }   // IPC-only: env_report.json `statuses`
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity { Blocking, Advisory, Info }   // IPC-only: env_report.json `severities`
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ProbeResult {
    pub probe: Probe, pub status: ProbeStatus, pub severity: Severity,
    pub path: Option<String>,            // shown to the user; home directory replaced by "~"
    pub version: Option<String>,         // parsed, e.g. "2.45.0"
    pub distribution: Option<String>,    // "git_for_windows" when the version string says so
    pub reason: Option<&'static str>,    // one of REASONS (fixed English key, localized in the UI)
    pub used_by: Vec<String>,            // adapter ids / "agentdock"
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct EnvReport { pub os: &'static str /* std::env::consts::OS, shown as text: not a closed value set */, pub probes: Vec<ProbeResult>, pub platform_skipped_checks: Vec<String> }
/// Every `reason` key `run` can produce (IPC-only: env_report.json `reasons`); `run` takes reasons only from here.
pub const REASONS: &[&str] = &[/* fixed while writing step 3, e.g. "not_found_on_path", "version_below_minimum" */];
/// Only what the probes need, so `agentdock-integrations` does not depend on `agentdock-acp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterUse { pub id: String, pub node_script: bool, pub launch_path: String }
pub struct EnvInputs<'a> {
    pub path_dirs: Vec<std::path::PathBuf>,                 // from PATH; relative and empty entries are skipped
    pub env: &'a dyn Fn(&str) -> Option<std::ffi::OsString>, // injected for tests (SystemRoot, ProgramFiles, CLAUDE_CODE_GIT_BASH_PATH)
    pub git_setting: Option<std::path::PathBuf>,
    pub adapters: &'a [AdapterUse],                         // filled by the Tauri command from the adapter file
    pub checks: &'a [crate::checks::config::CheckDef],
}
/// Read-only. Runs at most `git --version` and `node --version` (absolute path, env_clear + allowlist, CREATE_NO_WINDOW,
/// 5 s timeout each, via P3-2). Never runs bash, pwsh, powershell or wsl.
pub async fn run(inputs: EnvInputs<'_>) -> EnvReport;
```

```ts
// src/ipc/environment.ts — IPC-only value lists, each checked against src-tauri/tests/fixtures/ipc/env_report.json (§6)
export const PROBES = ['git', 'git_bash', 'claude_git_bash_path', 'pwsh', 'windows_powershell', 'node', 'wsl'] as const; // probes
export const PROBE_STATUSES = ['found', 'missing', 'unusable'] as const;   // statuses
export const SEVERITIES = ['blocking', 'advisory', 'info'] as const;        // severities
export const ENV_REASONS = [/* exactly REASONS */] as const;                // reasons; messages.ts is typed Record<EnvReason, string>
export type EnvReason = typeof ENV_REASONS[number];
export interface ProbeResult { probe: typeof PROBES[number]; status: typeof PROBE_STATUSES[number]; severity: typeof SEVERITIES[number];
  path: string | null; version: string | null; distribution: string | null; reason: EnvReason | null; used_by: string[]; }
export interface EnvReport { os: string; probes: ProbeResult[]; platform_skipped_checks: string[]; }
export async function environmentReport(): Promise<EnvReport>;   // Tauri command `environment_report`, read-only
```

## 5. Implementation steps

1. Write the §6 tests (fake executables in temp dirs; `env` injected).
2. Discovery helpers reuse P5-1's rules: absolute `PATH` entries only, `git.exe` / `node.exe` on Windows, never the current directory (P5-1 line 106).
3. Severity is computed from inputs, not hard-coded per probe: `node` is `blocking` iff an `AdapterUse` has `node_script` (the Tauri command maps P3-6 `Launch::NodeScript`); `git_bash` and `claude_git_bash_path` list the adapters whose id or launch path contains `claude` in `used_by` (only for display; no behaviour depends on it).
4. `platform_skipped_checks`: names of the project's checks whose `platforms` does not contain the current OS.
5. Tauri command runs `run` off the main thread; the panel has a "Check again" button; results are not stored in the event log (environment state is not task history).
6. `EnvironmentWarning`: show the warning, never block the launch for `advisory`; for `blocking` the existing errors of P5-1 / P3-6 already stop the launch, the panel explains why.
7. `docs/dev/windows-environment.md`: links (checked 2026-12-03): Git for Windows https://git-scm.com/downloads/win; Claude Code Windows setup https://code.claude.com/docs/en/setup (Git Bash optional; without it Claude Code uses PowerShell; `CLAUDE_CODE_GIT_BASH_PATH`); PowerShell 7 install page from Microsoft Learn. State that installs are the user's decision.

## 6. Tests to write first

`crates/agentdock-integrations/tests/env_check.rs`:

| Test | Platform | Expected |
| --- | --- | --- |
| `git_for_windows_detected` | Windows-only | fake `git.exe` printing `git version 2.45.0.windows.1` under `<tmp>\Git\cmd` → `found`, `distribution: git_for_windows`, version `2.45.0` |
| `git_bash_from_git_root` | Windows-only | `<tmp>\Git\bin\bash.exe` exists → `git_bash` `found`, path under `<tmp>\Git` |
| `git_bash_missing_is_advisory` | Windows-only | no `bash.exe` → `missing`, severity `advisory` |
| `claude_git_bash_path_points_nowhere` | Windows-only | env `CLAUDE_CODE_GIT_BASH_PATH=<tmp>\nope\bash.exe` → `unusable`, reason `path_not_found` |
| `claude_git_bash_path_absent_not_reported` | all | env unset → no `claude_git_bash_path` result |
| `relative_path_entries_skipped` | all | `path_dirs = ["."]` with a fake git in cwd → `git` `missing`, the fake never ran |
| `node_blocking_only_with_node_script_adapter` | all | no adapter → `info`; one `node_script` adapter → `blocking` |
| `old_git_unusable` | all | `git version 2.20.0` → `unusable`, reason `version_too_old` |
| `platform_skipped_checks_listed` | all | a check with `platforms: ["linux"]` on Windows (or `["windows"]` on Linux) → listed |
| `never_runs_shells` | all | fake `bash`/`pwsh`/`wsl` that create a marker file when run → markers absent |

`EnvironmentPanel.test.tsx`: `blocking_shown_first`, `install_links_are_plain_links_no_auto_open`, `zh_tw_labels`; `EnvironmentWarning` is covered by `warning_only_for_blocking_or_adapter_advisory` in the same file; `ipc_fixture_matches_types` (`PROBES`, `PROBE_STATUSES`, `SEVERITIES` and `ENV_REASONS` each equal the matching fixture array as a set; the fixture `report` renders). Panel test data starts from the fixture's `report` and overrides fields with values from those arrays. Rust unit tests in `src-tauri/src/commands/environment.rs`: `env_report_matches_fixture` (an `EnvReport` built in the test serializes to exactly `report`) and `env_values_match_fixture` (lists built by an exhaustive `match` over `Probe`, `ProbeStatus` and `Severity`, and `REASONS`, equal the fixture arrays as sets).

Command registration (CONVENTIONS §0 rule 8): adds `environment_report` to `COMMANDS` in `src-tauri/tests/command_registration.rs`.

## 7. Acceptance commands and expected results

```bash
cargo test -p agentdock-desktop --test command_registration       # every_command_is_registered passes with environment_report
cargo test -p agentdock-integrations --test env_check     # Linux: 6 pass; Windows: 10 pass
npm test                                                  # 5 new tests
cargo test -p agentdock-desktop env_                      # env_report_matches_fixture and env_values_match_fixture pass
```

Windows-only (CI `rust-windows`): the four Windows-only tests pass on `windows-latest`. Manual (owner, Windows): open the panel on a machine with Git for Windows and one without `pwsh`; screenshot in the PR.

## 8. Spec references and porting sources

- Claude Code setup, native Windows: https://code.claude.com/docs/en/setup (checked 2026-12-03): Git for Windows is optional; it provides Git Bash for the Bash tool; without it Claude Code runs shell commands with the PowerShell tool; `CLAUDE_CODE_GIT_BASH_PATH` points Claude Code at `bash.exe`.
- P5-1 §4–§5 (`Git::discover`, `MIN_GIT`, relative PATH entries), P3-6 (adapter launch kinds, npm roots), P3-2 (spawning with `CREATE_NO_WINDOW`, env allowlist).
- Research report line 118 (the owner's untracked file): detect Git for Windows and shell paths, mark verifiers that only run on Linux.

## 9. Dependencies

None.

Crate dependencies added (`+` in §3 `Crate deps used`): `src-tauri` gains `agentdock-integrations` (path) for `environment_report` (each only if no earlier packet added it, README "Shared files"). `agentdock-integrations`' `serde` comes from P6-1a, a prerequisite.

## 10. Model tier

S. Read-only probes with injected inputs; the only risk is running something, which `never_runs_shells` guards.

## 11. Common mistakes and pitfalls

- Searching the current directory or relative `PATH` entries (Windows `CreateProcess` would run a planted `git.exe`).
- "Fixing" the environment: no install, no PATH edit, no `settings.json` write for the agent.
- Claiming an agent needs Git Bash: Claude Code works without it (PowerShell tool); say "advisory" and link the doc.
- Showing full home paths in screenshots or logs: replace the user profile prefix with `~`.
- Treating a Linux-only check as passed on Windows: it is not run and not counted; with no runnable check at all the task is BLOCKED in `verifying` (P6-1b step 3).

## 12. Reviewer checklist

- [ ] Does the code run only `git --version` and `node --version`, through absolute paths, never shells or WSL?
- [ ] Are relative and empty `PATH` entries skipped?
- [ ] Is anything written outside the app's own memory (settings, PATH, agent config)? It must not be.
- [ ] Are `blocking` / `advisory` / `info` derived from AgentDock's own needs and the configured adapters, with doc links for the agent ones?
- [ ] Are platform-limited checks visibly marked as not run?
