# P3-12: Antigravity CLI (`agy acp`) adapter, experimental (minimum version, forced `default` mode, one-time terms confirmation)

> **繁中摘要**：擁有者 2026-12-08 決定：Google 的 agent 改走 Antigravity CLI 的 `agy acp`，列為**實驗性** adapter，不擋 alpha、不列入 alpha 必測。**擁有者 2026-12-23 修改（以此為準）**：最低版本改為 **1.5.30**（1.5.30 才修正 `agy acp` 忽略 settings.json 的 allow／deny／ask 規則）；取消帳號類型宣告（`account_kind`）與「個人方案不能派工」，改成**一次性的條款確認**，不分方案。硬條件全部在 Rust 後端強制：(1) 版本取自 `initialize` 的 `agentInfo.version`，低於 1.5.30 或無法判讀都拒絕啟動（fail closed）。(2) 建立 session 後不是 `default` 模式就切回 `default` 並記錄原本的模式；agent 沒提供 `default` 就拒絕啟動；`permission_mode` 對這個 adapter 只能是 `default`；名稱含 `dangerously` 的參數一律拒絕。(3) 第一次使用前，畫面說明條款重點與實驗性風險，使用者確認後才寫入 `terms_ack_version`；沒確認（或確認的是舊版說明）時，建立、續跑、重試、**每一次** session 啟動、**每一次** orchestrator 送 prompt 都由後端拒絕；執行中的 task 以既有的 `auth_required` 中斷暫停，確認後可續跑或取消。(4) agent 的 `_meta.antigravity.autoReview` 只記錄、顯示，**絕不**當成人類核准。session 進行中回報非 `default` 模式時每次都切回；第 4 次或切回失敗就以 `agent_mode_reset_failed` 結束。**不能靠改名繞過**：`antigravity` 與 `antigravity-<數字>`（自動偵測到多個安裝時的 id）都算內建項目、全部規則都適用；其他 id 執行 agy 會被拒絕（存檔時看檔名，啟動後看 `agentInfo.name`）。設定檔裡已經存在的不合規項目不影響其他 adapter 讀檔與存檔，但啟動時會被拒絕，設定畫面顯示原因與「修正這個項目」按鈕。使用者自己輸入的 prompt 不屬於 orchestrator 派工。**擁有者 2026-12-23 另外決定**：agy 對系統暫存資料夾的讀寫不詢問，接受並寫明，不做偵測或停止；內建項目的啟動參數只能剛好是一個 `acp`，多任何參數都拒絕（所以也不能用 `node_script` 啟動）。拆成四個 PR：PR 1（設定、版本、驗證規則、連線測試、設定畫面的原因與修正）、PR 2（orchestrator、條款確認畫面、runtime 測試）、PR 3（寫明暫存資料夾例外、內建項目的第一個參數必須是 `acp`、模式切回的邊界情況）與 PR 4（只准 `acp` 一個參數）。PR 1 與 PR 2 都合併之後，才合併自動偵測 Antigravity 的 PR #265。模型等級：一般模型實作＋強模型審查。

Issues: #6, #42 | Gate (#51): none (experimental; not an alpha gate, not part of the alpha walkthrough) | Model tier: **S/R**

Owner decisions: 2026-12-08 (experimental, forced `default`, minimum version, no bypass by renaming), **changed 2026-12-23**: minimum version 1.5.30 (was 1.5.24); the account type declaration and the refusal of personal plans are gone, replaced by a one-time confirmation of the terms and risks for every plan; PR #265 (discovery of `agy`) merges only after PR 1 and PR 2. Also 2026-12-23: that agy reads and writes the system temp folder without asking is **accepted and written down**; AgentDock neither detects nor stops it. And: a built-in entry has **exactly one argument, `acp`**; every other argument is refused (PR 4; PR 3 fixed only the first one).

Size (CONVENTIONS §0 rule 5): **four PRs**.

- **PR 1** (`feat/p3-12-1-antigravity-config-rules`): `agentdock-acp` (version parse, `terms_ack_version`, launch rules, `check_agent_info`, connection-test verdict), the launch-rule gate at the orchestrator's two launch sites and at `create`, IPC codes and fixtures, the reason and the "Fix this entry" button in `AdapterSettings`, mock scenario `agy-like`.
- **PR 2** (orchestrator and UI): runtime version and name check, mode handling, `dispatch_allowed`, the `auth_required` exit, the terms confirmation, the fixed-mode text, `ApprovalCard` / `InterruptedTaskNotice` text, the runtime tests.
- **PR 3** (`feat/p3-12-3-antigravity-disclosure`, from the reviews of PR 1 and PR 2): the temp folder in the confirmation and the docs, the fixed first argument `acp`, the launch rules on the real file names, a prompt that waits for a mode reset (Implementation done, Stop), one switch reported in two ways.
- **PR 4** (`feat/p3-12-4-antigravity-only-acp`): `acp` is the only argument of a built-in entry.

All are alpha.2 scope and do not merge before `v0.1.0-alpha.1` is tagged. Line numbers are from main `30ea8a1` (2026-12-08) unless marked; use the names. External facts were checked on **2026-12-23**; each has its source in §8. They change often: re-check them before implementing PR 2 and write the date in the PR.

## 1. Goal and non-goals

Goals:

- **Registry entry**: PR #265 (`feat/a2-detect-antigravity-cli`), not this packet: `KNOWN` entry id `antigravity`, `Source::Binary { name: "agy" }`, args `["acp"]`, `auth_env_names: ["GEMINI_API_KEY"]`, `permission_mode: "default"`, looked for on `PATH`, in `~/.gemini/bin` and in `%LOCALAPPDATA%\agy\bin`. Every rule below holds without it (a user can add the entry by hand). Its note text must name 1.5.30 when it merges.
- **Built-in ids** (PR 1): `is_antigravity_id(id)` is true for `antigravity` and `antigravity-<digits>`. Discovery and the settings screen number a second install `antigravity-2`, `antigravity-3`, …; binding the rules to the literal id `antigravity` would refuse to save it. Every rule of this packet applies to the whole family, so another number bypasses nothing; any other id is a custom adapter.
- **Minimum version 1.5.30** (hard): after `initialize`, parse `agentInfo.version` as `MAJOR.MINOR.PATCH` plus whether it has a pre-release suffix (a build suffix `+…` is ignored); a pre-release of exactly 1.5.30 (`1.5.30-rc.1`) is **below** the minimum, a pre-release of a higher version (`1.5.31-beta.1`) passes; `< 1.5.30`, missing or unparsable → the launch fails with `agent_version_unsupported` and nothing else is sent. PR 1: the P3-11 connection test stops there too. PR 2: every session launch.
- **Forced `default` mode** (hard): for a built-in id `AdapterConfig.permission_mode` must be `Some("default")` (`adapter_mode_fixed` otherwise). P3-10's launch path then always calls `session/set_mode("default")` after `session/new`; before that call, the runtime (PR 2) reads the current mode from the `session/new` answer and, when it is not `default`, writes one `tracing::warn!` line with the adapter id and the original mode id (an id, never user data). If `default` is not among the reported modes → `permission_mode_unavailable` (P3-10, fail closed). Background: agy defaults to `auto` where auto is available.
- **Mode kept at `default` during the session** (PR 2; owner decision 2026-12-08): it uses only ACP `session/set_mode`, applies only to Antigravity sessions, and leaves P3-10's shared mode handling for every other adapter unchanged (record + `mode_drifted`). **Changed by the owner on 2026-12-26**: the same mechanism also keeps every review session, of any adapter, in the mode AgentDock set for it (P3-10 §1); what follows applies to those sessions too, with that mode in place of `default`. Whenever an Antigravity session reports a current mode other than `default` (`current_mode_update`, or a mode `config_option_update`; P3-10 records it as `session.config_reported{agent_update}` and the badge shows the drift), the runtime sends `session/set_mode("default")` once for that update, writes one `tracing::warn!` line (adapter id and the reported mode id only), and P3-10 records the result like any `set_mode`. The running turn is not cancelled. Reports that arrive while a reset is unanswered are answered by one more reset after it. One switch reported by both `current_mode_update` and `config_option_update` counts once, in either order; while a reset is unanswered, only the first such repeat is taken for the same switch, and it still asks for one more reset (PR 3). A prompt that arrives while the agent is in another mode waits until the reset is accepted. While it waits, "Implementation done" and a second prompt are refused with `not_idle`, and Stop withdraws it (nothing written or sent; PR 3). Stop also withdraws a waiting prompt of the orchestrator; the task stays `running` and the user goes on from there. A waiting prompt is in no event, so a withdrawn one, and one that waits when the task is paused or cancelled or the reset fails, is discarded; the composer says so for as long as it waits. If the call fails, or the agent reports a non-default mode a fourth time in the same session (three resets at most), the session ends with `agent_mode_reset_failed` (`failed` from `active`, `idle` or `awaiting_permission`) and its connection is closed, so nothing more is sent in a mode the user did not choose; the task becomes `interrupted{session_unavailable}` like after any other protocol failure, with "Resume task" and "Cancel task". It is visible, not hidden: the switch, the re-set and any failure are events and log lines.
- **Custom adapters that run agy are refused**: `adapter_requires_builtin` when the id is not a built-in one and the program, Node or script file name up to its first dot is `agy` or `antigravity` (case-insensitive, NTFS stream and trailing dots or spaces ignored; the ACP Registry's macOS / Linux binary is named `antigravity`; the real name of a local path is checked too, so a symlink or a Windows 8.3 short name (`ANTIGR~1.EXE`) does not hide it: on save since PR 1, wherever the rules run since PR 3; a UNC path and a path that cannot be resolved are judged by their text, and saving refuses both). The ACP Registry's Windows binaries are `cli_windows_x64.exe` / `cli_windows_arm64.exe`, which a file-name check cannot recognize, so after `initialize` a session whose `agentInfo.name` or `title` (trimmed, case-insensitive) contains `antigravity` or equals `agy` and whose adapter id is not built-in fails with `agent_requires_builtin_entry` before `session/new` (PR 1: connection test; PR 2: every session launch). The runtime keys the forced mode on the adapter id, whatever `SessionConfig.permission_mode` says, so a launch path that sets no mode (the P8-3b reviewer) is covered too. So the version, mode and terms checks cannot be skipped by renaming the adapter.
- **No bypass flag** (PR 1): an argument that starts with `-` and whose name (up to `=`, case-insensitive) contains `dangerously` is refused for **every** adapter (`adapter_forbidden_arg`): `--dangerously-skip-permissions`, its single-dash and `=true` spellings, `--dangerously-bypass-…`, `--allow-dangerously-…`.
- **The only argument is `acp`** (first argument PR 3, only argument PR 4; owner decision 2026-12-23): for a built-in id `args` must be exactly `["acp"]`, byte for byte: no argument, a second `acp`, another case, spaces around it and an empty string are all refused (`adapter_first_arg_fixed`; the code and the Rust variant keep the name PR 3 gave them, only their meaning and text changed). The entry must be an `executable`: a `node_script` is refused with the same code, because `to_command` puts `script` in front of `args` and the launch paths do not run the path checks, so a hand-edited `script` could be `--gemini-dir=x`; the option rule looks at `script` too, for every adapter. "Fix this entry" turns a `node_script` whose `node` is `agy` or `antigravity` into an `executable`, and is not offered for any other `node`. The launch preview lists the arguments a change drops. Reasons: agy has options that skip permissions, move its settings directory or widen its access (§8), and `cmd.exe` with `acp`, `/c`, `agy --dangerously-skip-permissions acp` passed the PR 3 rule and ran the inner command. **What it does not do**: the program is not checked, because a user may keep `agy` under another name. A program that adds options by itself (a wrapper executable), or one that gives `acp` a meaning of its own (`powershell.exe acp` runs a command named `acp`), still passes; after `initialize` only what `agentInfo` says is checked.
- **A custom entry can still start agy through another program**: the rule above and the file-name rule do not look at what a custom entry's arguments mean. `cmd.exe` with `/c`, `agy --dangerously-skip-permissions acp` under the id `my-agent` can be saved and is started; the flag rule sees no argument that starts with `-`. What stops it is `agentInfo` after `initialize` (`agent_requires_builtin_entry`), in the connection test and at every session launch: no `session/new` and no prompt, but the program has already run with those options up to that point. A wrapper that changes or removes the name in `agentInfo` is not recognized at all and is then an ordinary custom adapter without the version, mode and terms rules.
- **Entries that already break the rules** (PR 1): `adapters.json` may hold a hand-added custom entry that runs agy, or an old `antigravity` entry without a mode or with `account_kind` (an unknown field, ignored on read and dropped on the next save). The launch rules (three in PR 1, four since PR 3) are therefore **not** part of `load_adapter_file`: one such entry never makes the other adapters unusable. They are checked (a) by `adapter_launch_preview` and `adapters_save` for every new or changed entry (an entry that is already on disk unchanged may stay, otherwise the user could not save anything else, not even the fix of a second broken entry), (b) by the connection test, (c) by the orchestrator at `create` and right before every session launch (PR 1: `adapter_unavailable`; PR 2: `dispatch_allowed` below, `adapter_not_allowed`, and a refused launch interrupts the task instead of failing it). `adapters_list` returns `issues` (adapter id → IPC code), and the settings screen shows that code's text on the row with **"Fix this entry"**: it changes the id to the next free `antigravity[-N]`, removes the forbidden arguments, replaces all arguments of an Antigravity entry by the single `acp` and sets the mode to `default`, then goes through the normal launch preview and save.
- **One-time terms confirmation** (hard; owner decision 2026-12-23, replaces the account type): new optional field `AdapterConfig.terms_ack_version` (PR 1). An Antigravity entry counts as confirmed only when it equals `ANTIGRAVITY_TERMS_VERSION` (1); missing, unreadable, older or newer means **not confirmed**. Raise the constant whenever the meaning of the explanation changes; every user is then asked again. PR 2 shows the explanation before the first use, for every plan, and writes the field only when the user confirms (through `adapters_save`, with the launch preview digest like any change of an entry). Explanation version 1 (zh-TW and en-US) says:
  1. Google allows a third-party tool to start the unmodified official `agy` over ACP, on personal and business plans; use only the unmodified official program.
  2. Do not share or resell a personal plan's entitlements, and do not use them outside the official runtime (OAuth tokens, raw model proxy).
  3. Google does not say whether automated multi-turn dispatch (AgentDock sends the first prompt, repair and review prompts by itself) has further limits; breaking the terms can get the account's Antigravity access disabled.
  4. The adapter is experimental. AgentDock governs only the permission requests agy sends: if the user's own agy `settings.json` sets `toolPermission` to `always-proceed`, agy does not ask, which equals skipping permissions; AgentDock does not read `~/.gemini` and cannot detect it.
  5. agy can use the system temp folder without asking: measured with agy 1.5.30 on Windows 11 in `default` mode (§8), not for other versions. AgentDock cannot see or stop it, so no secrets belong there; it does not mean that agy asks everywhere else. (Added by PR 3; the version stays 1 because no release has shown the text yet.)
  6. Links as text: https://antigravity.google/docs/faq and https://antigravity.google/terms .

  Each entry is confirmed on its own (`antigravity-2` asks again), and "Withdraw the confirmation" on a confirmed entry removes the field (same preview and save); the next dispatch is then refused. The connection test does not need the confirmation: it sends no prompt, and it is how the user sees the version before deciding. Other adapters ignore the field.
- **Checked at every dispatch, not only at create** (PR 2): P8-3a launches repair and reviewer sessions and sends repair / review / handoff prompts on its own (T22, T27, T38, the reviewer launch), without going through `create` / `resume` / `retry`, and the entry may change while a task runs. So one function `dispatch_allowed(adapter_id) -> Result<AdapterConfig, TaskError>` reads the current `AdapterConfig` from the registry each time, refuses when `check_launch_rules()` fails (`TaskError::AdapterNotAllowed`, IPC `adapter_not_allowed`) or when `!terms_acknowledged()` (`TaskError::AdapterTermsUnconfirmed`, IPC `adapter_terms_unconfirmed`), and is called at `create` / `resume` / `retry` and before the preparation of a launch (it replaces PR 1's gate there). The two last checks do not depend on the caller: every `SessionConfig` carries the same check for its adapter as `dispatch_gate`, and it runs (a) in the one shared launch function, as the last step before `SessionRuntime::launch`, and (b) in the session's own event loop, right before every prompt whose origin is not `user` (first prompt, handoff, repair, review, commit draft of P8-5b). So a new caller cannot forget it (planned as a call in `prompts.rs`; changed in PR 2). The gate answers with `OrchestratorError::DispatchRefused`. A refusal at create / resume / retry writes nothing; a refusal inside a running task neither launches nor sends and goes through `phase_exit(SafetyPause { reason: auth_required, .. })` (an existing `InterruptionReason`, no contract change; if the transition table refuses `auth_required` for actor `orchestrator` in that state, stop and report), with the code of the refusal in `Interruption.detail` (`TaskView.interruption.detail`). An entry that no longer exists is `adapter_unavailable` before a launch as before; before a prompt to a session that already runs it reads as "not confirmed" for an Antigravity id and is no reason to stop for any other adapter. Exit (CONVENTIONS §0 rule 10 (c)): the task is `interrupted`; `InterruptedTaskNotice` shows "Antigravity needs your confirmation before AgentDock can send it work. Confirm it in Settings → Agents, then resume, or cancel the task." (en + zh-TW; for `adapter_not_allowed`: "This agent's settings are not allowed. Fix them in Settings → Agents, then resume, or cancel the task."); "Resume task" re-checks, "Cancel task" always works.

  | State | What the user sees | What the user presses | Command | Result |
  | --- | --- | --- | --- | --- |
  | `interrupted{auth_required}`, terms still not confirmed | the notice above, "Resume task", "Cancel task" | "Resume task" | `task_resume` | refused `adapter_terms_unconfirmed`, nothing written; the notice stays and says why |
  | same, terms confirmed in Settings → Agents | the same notice | "Resume task" | `task_resume` | `dispatch_allowed` passes; P8-3a's resume (T44) relaunches or re-sends |
  | same, the entry breaks a launch rule | the `adapter_not_allowed` notice | "Resume task" after "Fix this entry" (a fix that changes the id leaves the task without its adapter: `adapter_unavailable`, cancel it and create a new one) | `task_resume` | passes, or refused with nothing written |
  | same, app closed and started again | the same notice after recovery (the state is in the event log) | either button | `task_resume` / `task_cancel` | as the rows above / `cancelled` |
  | the confirmation is no longer valid between "Resume" and the next launch or prompt (entry replaced, or an app update raised the terms version) | the task returns to the notice | "Resume task" or "Cancel task" | as above | the next `dispatch_allowed` refuses → `interrupted{auth_required}` again, nothing launched or sent |
  | any of the above | — | "Cancel task" | `task_cancel` | `cancelled`, always allowed |

  User prompts typed in the composer (`origin: user`) are not orchestrator dispatch and are not blocked.
- **autoReview is never an approval** (PR 2): agy adds `agentCapabilities._meta.antigravity.autoReview` (since 1.5.25) and the same metadata on tool calls and permission requests in auto / accept-edits modes. AgentDock shows it as text on the approval card ("Agent's own review (not an approval): <value>"; the tool call's `_meta` first, then the request's; redacted, at most 200 characters), and the approval still waits for the user or a policy rule. The value lives in memory with the pending approval: it is not in the operation fingerprint, not in a decision, and not in the approval events, whose contract has no field for it (planned as "recorded"; changed in PR 2). In `default` mode the metadata should not appear; the test covers it anyway.
- **Process and file access**: `client_fs` stays `false` (P4-6 default); the Job Object ends the process tree (P3-2); AgentDock does not call `session/list`, and a `cwd` reported by the agent is never used as a path.

Non-goals: making agy an alpha requirement; Google sign-in inside AgentDock (the user signs in with `agy` itself, e.g. `agy acp --login` per the CLI ACP page); finding out or recording the user's plan (the sign-in method does not tell it: `oauth-business` was removed); detecting `toolPermission` or anything else in `~/.gemini`; stopping agy from touching files without asking (the temp folder of point 5, and the open report in `docs/compatibility/acp-agents.md`); Gemini CLI changes (P3-8, see its 2026-12-08 note).

## 2. Prerequisites and parallel work

- Prerequisites: P3-8 (third-party registry pattern), P3-10a (mode switch after `session/new`, fail closed), P3-11 (connection test and settings screen), P8-3a (`TaskService::create` / `resume` / `retry`, the launch and prompt paths). All are merged.
- PR 2 starts from main with PR 1 merged. PR #265 merges after both. PR 3 is stacked on PR 2, PR 4 on PR 3.
- Not on the alpha critical path; the release does not wait for it.

## 3. Files

PR 1, new:

- `crates/agentdock-acp/tests/antigravity_adapter.rs` (config, parsing and connection test: what `agentdock-acp` can test without the orchestrator)
- `crates/agentdock-acp/src/adapters/version.rs` (`AgentVersion`, `parse_agent_version`, `meets_minimum`)
- `crates/agentdock-acp/src/adapters/antigravity.rs` (`is_antigravity_id`, `is_antigravity_agent_name`, `check_agent_info`, `AgentRefusal`, `ANTIGRAVITY_MIN_VERSION`, `ANTIGRAVITY_TERMS_VERSION`, the file-name check)

PR 1, modified:

- `crates/agentdock-acp/src/adapters.rs` (`terms_ack_version`, `check_launch_rules`, `terms_acknowledged`, three `AdapterError` variants, save rule for unchanged entries), `crates/agentdock-acp/src/adapters/probe.rs` (two `ProbeFailure` variants, the check after `initialize`), `crates/agentdock-acp/src/adapters/discover.rs` (struct literal only), `crates/agentdock-orchestrator/src/tasks/mod.rs` (`validate`), `crates/agentdock-orchestrator/src/tasks/scheduler.rs` and `crates/agentdock-orchestrator/src/tasks/repair.rs` (one shared helper at the two launch sites), `crates/agentdock-orchestrator/tests/task_flow.rs`, `src-tauri/src/commands.rs` (three IPC codes, `adapters_list` returns `issues`), `src-tauri/src/commands/adapter_test.rs`, `src-tauri/src/commands/tasks.rs` (test literal), `src-tauri/tests/fixtures/ipc/adapter_report.json`, `src-tauri/tests/fixtures/ipc/launch_preview.json`, `src/ipc/adapters.ts`, `src/components/AdapterSettings.tsx`, `src/components/AdapterSettings.test.tsx`, `src/i18n/messages.ts`, `crates/agentdock-mock-agent/src/scenarios.rs`, `crates/agentdock-mock-agent/src/main.rs` (doc comment), `crates/agentdock-mock-agent/README.md` (scenario `agy-like`: `agentInfo.name` "Antigravity ACP Server", `agentInfo.version` from `--arg`, no `agentInfo` without `--arg`, modes `default` / `accept-edits` / `auto` / `plan` with current `auto`), `docs/compatibility/acp-agents.md`.

PR 2, new:

- `crates/agentdock-orchestrator/src/mode_guard.rs` (when to reset the mode and when to give up; pure)
- `crates/agentdock-orchestrator/tests/antigravity_runtime.rs` (the runtime hard conditions; `agentdock-acp` does not depend on the orchestrator, so they cannot be tested there)

PR 2, modified:

- `crates/agentdock-orchestrator/src/session_runtime.rs` (`check_agent_info` after `initialize`; original-mode warning before the P3-10 `set_mode`; the mid-session mode reset and its cap), `crates/agentdock-orchestrator/src/tasks/mod.rs` (`create`, `resume`, `retry`; `TaskError::AdapterNotAllowed`, `TaskError::AdapterTermsUnconfirmed`; `dispatch_allowed`), `crates/agentdock-orchestrator/src/tasks/scheduler.rs`, `crates/agentdock-orchestrator/src/tasks/repair.rs` and `crates/agentdock-orchestrator/src/tasks/phase_exit.rs` (`dispatch_allowed`, `dispatch_gate`, the refusal's exit), `crates/agentdock-orchestrator/src/approvals.rs`, `crates/agentdock-orchestrator/src/config_snapshot.rs`, `crates/agentdock-orchestrator/src/error.rs`, `crates/agentdock-orchestrator/src/lib.rs`, `crates/agentdock-orchestrator/tests/task_flow.rs`, `crates/agentdock-orchestrator/tests/approvals_adversarial.rs`, `crates/agentdock-orchestrator/tests/common/mod.rs`, `crates/agentdock-acp/src/adapters.rs`, `crates/agentdock-acp/src/adapters/antigravity.rs`, `crates/agentdock-acp/src/client.rs`, `crates/agentdock-acp/src/client/events.rs` and `crates/agentdock-acp/src/client/permissions.rs` (a permission request's own `_meta`), `src-tauri/src/commands/approvals.rs`, `src-tauri/src/commands/checks.rs`, `src-tauri/src/commands/review.rs`, `src-tauri/tests/approval_view_fixture.rs`, `src-tauri/tests/fixtures/ipc/approval_view.json`, `src/ipc/approvals.ts`, `src/components/CreateTaskForm.tsx`, `src/styles.css`, the test files next to the changed components, `src-tauri/src/commands/tasks.rs`, `src-tauri/tests/fixtures/ipc/task_view.json` and `src/ipc/tasks.ts` (`adapter_not_allowed`, `adapter_terms_unconfirmed`, `interruption.detail`), `src/components/AdapterSettings.tsx` (the confirmation, the fixed mode text instead of the mode selector), `src/components/ApprovalCard.tsx` (the self-review text line), `src/components/InterruptedTaskNotice.tsx` (the two notice texts), `src/i18n/messages.ts`, `crates/agentdock-mock-agent/src/scenarios.rs` and `crates/agentdock-mock-agent/README.md` (`agy-like` learns: another start mode, `current_mode_update{auto}` N times during or after a turn, `session/set_mode` answered, answered late or refused with an error, a permission request carrying `_meta.antigravity.autoReview`), `crates/agentdock-mock-agent/tests/scenarios.rs`, `docs/compatibility/acp-agents.md` (the "not yet" column of the AgentDock rules).

PR 3, modified:

- `crates/agentdock-acp/src/adapters.rs`, `crates/agentdock-acp/src/adapters/antigravity.rs`, `crates/agentdock-acp/src/adapters/discover.rs`, `crates/agentdock-acp/tests/antigravity_adapter.rs`, `crates/agentdock-orchestrator/src/mode_guard.rs`, `crates/agentdock-orchestrator/src/session_runtime.rs`, `crates/agentdock-orchestrator/src/error.rs` (`Withdrawn`), `crates/agentdock-orchestrator/src/tasks/mod.rs`, `crates/agentdock-orchestrator/src/tasks/scheduler.rs`, `crates/agentdock-orchestrator/src/tasks/verify.rs`, `crates/agentdock-orchestrator/tests/antigravity_runtime.rs`, `crates/agentdock-mock-agent/README.md`, `crates/agentdock-mock-agent/src/main.rs` (a first argument `acp` is ignored), `crates/agentdock-mock-agent/src/scenarios.rs`, `crates/agentdock-mock-agent/tests/scenarios.rs`, `src-tauri/src/commands.rs`, `src-tauri/src/commands/adapter_test.rs`, `src-tauri/src/commands/transcript.rs` (`prompt_waiting`), `src-tauri/tests/transcript.rs`, `src-tauri/tests/fixtures/ipc/adapter_report.json`, `src-tauri/tests/fixtures/ipc/launch_preview.json`, `src/ipc/transcript.ts`, `src/ipc/transcript.test.ts`, `src/components/AdapterSettings.tsx`, `src/components/AdapterSettings.test.tsx`, `src/components/Composer.tsx`, `src/components/Composer.test.tsx`, `src/components/TaskSessionPane.tsx`, `src/components/TaskSessionPane.test.tsx`, `src/components/TaskSessionTabs.tsx`, `src/i18n/messages.ts`, `docs/compatibility/acp-agents.md`, `docs/release/known-limitations.md`.

PR 4, modified:

- `crates/agentdock-acp/src/adapters.rs`, `crates/agentdock-acp/tests/antigravity_adapter.rs`, `crates/agentdock-mock-agent/README.md`, `crates/agentdock-orchestrator/tests/antigravity_runtime.rs`, `src-tauri/src/commands.rs` (test), `src-tauri/src/commands/adapter_test.rs` (test), `src/components/AdapterSettings.tsx`, `src/components/AdapterSettings.test.tsx`, `src/i18n/messages.ts`, `docs/compatibility/acp-agents.md`.

Ripple (search-driven, CONVENTIONS §0 rule 6):

- `AdapterConfig.terms_ack_version` → `rg -n "AdapterConfig \{" crates src-tauri` (every struct literal).
- New `AdapterError` variants → `rg -n "AdapterError::" crates src-tauri` (every exhaustive `match`, including the IPC mapping in `src-tauri/src/commands.rs`) and `rg -n "adapter_forbidden_mode" src src-tauri` (`ADAPTER_ERRORS`, both fixtures' `error_codes`, both message tables).
- New `ProbeFailure` variants → `rg -n "ProbeFailure::|session_failed" crates src-tauri src` (`report_error_codes` of `adapter_report.json`, `REPORT_ERROR_CODES`, `REPORT_ERRORS`).
- `TaskError::AdapterNotAllowed`, `TaskError::AdapterTermsUnconfirmed` (PR 2) → `rg -n "TaskError::|TASK_ERROR_CODES|error_codes" crates src-tauri src`.
- `Scenario::` → `rg -n "Scenario::|every_listed_scenario_parses" crates/agentdock-mock-agent`.

Crate deps used: agentdock-acp: serde, serde_json, thiserror; agentdock-orchestrator: agentdock-acp, agentdock-core, tracing; src-tauri: agentdock-orchestrator, serde, tauri; agentdock-mock-agent: serde_json

## 4. Public types and signatures

```rust
// crates/agentdock-acp/src/adapters/version.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentVersion { pub major: u32, pub minor: u32, pub patch: u32, pub pre: bool }   // pre = has a `-…` suffix
/// "1.5.30", "v1.5.30", "1.5.31-beta.1", "1.5.30+build" → Some; anything else → None. Pure.
pub fn parse_agent_version(raw: &str) -> Option<AgentVersion>;
/// Pure: (major, minor, patch) above `min`'s, or equal and `!self.pre`. No `Ord` derive (it would rank a pre-release above the release).
pub fn meets_minimum(v: &AgentVersion, min: &AgentVersion) -> bool;

// crates/agentdock-acp/src/adapters/antigravity.rs (re-exported by `adapters`)
pub const ANTIGRAVITY_MIN_VERSION: AgentVersion = AgentVersion { major: 1, minor: 5, patch: 30, pre: false };
pub const ANTIGRAVITY_TERMS_VERSION: u32 = 1;
pub fn is_antigravity_id(id: &str) -> bool;                 // "antigravity" | "antigravity-<digits>"
pub fn is_antigravity_agent_name(name: &str) -> bool;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentRefusal { VersionUnsupported, RequiresBuiltinEntry }   // code(): agent_version_unsupported | agent_requires_builtin_entry
/// After `initialize`, before `session/new`; `agent_info` is `InitializeInfo::agent_info`. The connection test and PR 2's runtime both call it.
pub fn check_agent_info(adapter_id: &str, agent_info: Option<&serde_json::Value>) -> Result<(), AgentRefusal>;

// crates/agentdock-acp/src/adapters.rs — AdapterConfig gains (adds a field to P3-6's struct; adapters.json format, a non-integer reads as None):
//     #[serde(default, skip_serializing_if = "Option::is_none", ..)] pub terms_ack_version: Option<u32>,
impl AdapterConfig {
    pub fn check_launch_rules(&self) -> Result<(), AdapterError>;   // RequiresBuiltin, ForbiddenArg, FirstArgFixed, ModeFixed; resolves local launch paths since PR 3
    pub fn terms_acknowledged(&self) -> bool;                       // true for every other adapter
}
// AdapterError gains (adds variants to P3-6's enum): RequiresBuiltin, ForbiddenArg(String), ModeFixed { required: &'static str }
//     → IPC adapter_requires_builtin, adapter_forbidden_arg, adapter_mode_fixed
// PR 3: pub const ANTIGRAVITY_FIRST_ARG: &str = "acp"; AdapterError gains FirstArgFixed { required: &'static str } → adapter_first_arg_fixed
// PR 4: ANTIGRAVITY_FIRST_ARG is renamed to ANTIGRAVITY_ONLY_ARG; FirstArgFixed and its code now mean "args is not exactly [required], or the launch is a NodeScript"
// ProbeFailure gains (adds variants to P3-11's enum): AgentVersionUnsupported, AgentRequiresBuiltinEntry

// PR 2: crates/agentdock-orchestrator/src/tasks/mod.rs — TaskError gains (adds variants to P8-3a's enum):
//     #[error("this agent's settings are not allowed")] AdapterNotAllowed,
//     #[error("the terms and risks of this agent are not confirmed")] AdapterTermsUnconfirmed,
// PR 2: crates/agentdock-orchestrator/src/error.rs
//     pub enum DispatchRefusal { AdapterNotAllowed, TermsUnconfirmed }   // code(): adapter_not_allowed | adapter_terms_unconfirmed
//     OrchestratorError gains DispatchRefused(DispatchRefusal)
// PR 2: crates/agentdock-orchestrator/src/session_runtime.rs
//     pub type DispatchGate = Arc<dyn Fn() -> Result<(), DispatchRefusal> + Send + Sync>;   // SessionConfig.dispatch_gate: Option<DispatchGate>
// PR 3: crates/agentdock-orchestrator/src/session_runtime.rs — SessionRuntime gains:
//     pub fn prompt_waiting(&self) -> bool; pub async fn withdraw_waiting(&self) -> Result<bool, OrchestratorError>;   // the prompt answers Err(Withdrawn); a turn it started meanwhile is cancelled, any other runs on; false: none waited
// PR 3: src-tauri/src/commands/transcript.rs — TaskSessionView gains prompt_waiting: bool (IPC only, left out when false)
```

## 5. Implementation steps

PR 1:

1. Write the PR 1 tests of §6.
2. `version.rs`, `antigravity.rs`.
3. `check_launch_rules`, called by `validate` (with the canonical paths), `launch_preview`, and not by `validate_static` / `load_adapter_file`; `save_adapter_file` skips it for an entry that is on disk unchanged.
4. `connection_test`: `check_agent_info` after `initialize`; a refusal is reported at stage `initialize`, `session/new` is not sent.
5. The orchestrator gate (`create`, the two launch sites), the IPC codes, `issues`, the settings row.

PR 2:

6. Re-check the facts of §8 (release notes and docs pages); if the minimum version, the mode ids or the terms changed, stop and report.
7. Runtime: `check_agent_info(cfg.adapter_id, info.agent_info)` after `initialize`; a refusal ends the session `failed` with its `code()` exactly like P3-10's `permission_mode_unavailable` path and nothing else is sent. After `session/new`, log the original mode when it is not `default`, then P3-10's `set_mode` runs as for any adapter with a configured mode. During the session, the mode reset of §1 with a per-session counter (4th non-default report or a failed `set_mode` → `failed` with `agent_mode_reset_failed`).
8. `dispatch_allowed(adapter_id)` as in §1: load the adapter config from the registry (not a copy cached at task creation). `TaskService::create` / `resume` / `retry` call it before any event is written. The shared launch function and the session's event loop (before a prompt that is not the user's) call it as `SessionConfig.dispatch_gate` before acting; inside a running task a refusal → `phase_exit(SafetyPause { reason: auth_required, .. })`, nothing launched or sent.
9. UI: the confirmation of §1 for an Antigravity entry that is not confirmed (`terms_ack_version !== ANTIGRAVITY_TERMS_VERSION`); the mode shown as "default (fixed for this agent)" instead of the mode selector; `ApprovalCard` shows the self-review metadata as a text line under the request.
10. Update `docs/compatibility/acp-agents.md` (the rules that PR 2 now enforces, and any fact that changed in step 6).

PR 3:

11. Write the PR 3 tests of §6.
12. `check_launch_rules`: the first argument, and the real names of the launch paths, so all enforcement points get both.
13. `mode_guard.rs`: remember in which way the current switch was reported. The event loop handles the reports that arrived before the answer of a reset before it counts the reset as accepted.
14. A prompt counts as waiting from the hand-over (under the task lock) until its S05 is committed or it is refused. `implementation_done` checks it before the commit of the user's changes and inside the T13 transaction; `prompt` refuses a second one; `stop_turn` withdraws it, and it no longer waits when `stop_turn` returns. `task_sessions` reports it (read before the session states), so the composer offers Stop.
15. The confirmation text, `docs/compatibility/acp-agents.md`, `docs/release/known-limitations.md`.

PR 4:

16. Write the PR 4 tests of §6; then `check_launch_rules` compares the whole argument list, "Fix this entry" writes `["acp"]`, and the reason says what is allowed, why, and how to fix it.

## 6. Tests to write first

PR 1: `crates/agentdock-acp/tests/antigravity_adapter.rs`, and unit tests in `version.rs` / `antigravity.rs`:

| Test | Expected |
| --- | --- |
| `version_parse_table` | `1.5.30`, `v1.5.30`, `1.6.2`, `1.5.30+b` ok; `1.5.31-beta.1` → `pre`; `1.5`, `1.5.30.1`, `abc`, ``, `+1.5.30`, `1.5.+30`, `1.05.30`, `1.5.30-` → None; `meets_minimum`: `1.5.29`, `1.5.30-rc.1` → refused, `1.5.30`, `1.5.31-beta.1`, `2.0.0` → passes |
| `antigravity_id_family` | `antigravity`, `antigravity-2`, `antigravity-10` → true; `antigravity-`, `antigravity-x`, `antigravity-2-3`, `my-agy` → false |
| `antigravity_agent_names` | `Antigravity ACP Server`, ` agy ` → true; `agyle`, `gemini` → false |
| `mode_other_than_default_rejected` | `permission_mode` `"auto"`, `"Default"` or `None` for `antigravity` and `antigravity-2` → `ModeFixed`; `"default"` passes |
| `dangerous_flag_refused_for_every_adapter` | `--dangerously-skip-permissions` in its spellings → `ForbiddenArg` for `antigravity` and for `claude`; `acp`, `dangerously` (no dash) pass |
| `custom_adapter_running_agy_refused_at_save` | id `my-agy` with program `C:\x\AGY.EXE`, `/opt/agy`, `antigravity`, `agy.exe.`, `agy.exe:s` → `RequiresBuiltin`; `agyle`, `my-agy.exe` pass; on Unix a symlink to `agy` → `RequiresBuiltin` |
| `broken_entry_does_not_block_the_others` | a file with a custom agy entry, an `antigravity` entry without a mode but with `account_kind`, and `claude` loads; `claude` can be changed and saved; changing a broken entry without fixing it is refused |
| `terms_ack_version_rules` | missing, `null`, `"1"`, `-1`, 0, 2 → not acknowledged and the file loads; 1 → acknowledged; not serialized when unset; other adapters are always acknowledged |
| `probe_refuses_old_or_unknown_version`, `probe_refuses_custom_adapter_running_agy`, `probe_accepts_supported_version` | mock `agy-like`: stage `initialize`, the failure code, and the record file holds `initialize` only; with `1.5.30` stage `done` |

PR 1 also: `create_and_launch_refuse_an_adapter_that_breaks_the_rules` (`task_flow.rs`: `create` refused with nothing written; the entry changed after `create` → `failed`, no session row), `adapters_list_reports_issues` (`src-tauri`), the two fixtures, `AdapterSettings.test.tsx` (the reason and the fix, both languages).

PR 2: `crates/agentdock-orchestrator/tests/antigravity_runtime.rs` (mock scenario `agy-like`, `SessionRuntime` and `ApprovalService` as in P3-10's and P4-3's tests):

| Test | Expected |
| --- | --- |
| `old_or_unknown_version_refused` | `agy-like 1.5.29` → the session ends `failed` with `agent_version_unsupported`; the mock's request log contains no `session/new`; missing `agentInfo` → same |
| `auto_mode_switched_to_default` | `agy-like 1.5.30` (current `auto`) → `session/set_mode("default")` in the mock's request log before any `session/prompt`; one warn log line names `auto`; snapshot `permission_mode: default` |
| `mid_session_auto_is_reset` | `agy-like 1.5.30` started in `default`; during a turn the mock sends `current_mode_update{auto}` → the mock's log has a second `session/set_mode("default")` after it; the turn is not cancelled; one warn line names `auto`; the config snapshot ends at `default` |
| `prompt_waits_for_the_reset_between_turns` | the mock reports `auto` after the turn and answers the reset late; a prompt sent meanwhile is submitted only after the snapshot is back at `default` |
| `repeated_mode_switch_fails_session` | the mock reports `auto` four times, in a turn or after it (or answers the reset `set_mode` with an error) → the session ends `failed` with `agent_mode_reset_failed`; no `session/prompt` after it |
| `other_adapters_keep_their_mode`, `dispatch_gate_spares_user_prompts` | another adapter's mode drift sends no `set_mode`; a refusing gate stops `orchestrator` and `handoff` prompts, and a `user` prompt is sent |
| `custom_adapter_running_agy_gets_same_rules` | id `my-agent` with an ordinary program running scenario `agy-like` (`agentInfo.name` "Antigravity ACP Server") → `agent_requires_builtin_entry`, no `session/new` in the mock's log; id `antigravity-2` → the version and mode rules apply |
| `autoreview_is_not_approval` | the scenario's permission request with `_meta.antigravity.autoReview` → the approval stays `pending` until the simulated user answers; no `approval.resolved` with actor `policy` |
| `unconfirmed_terms_cannot_create_task` | `terms_ack_version` `None`, 0 and 2 → `AdapterTermsUnconfirmed`, no event; 1 → created |
| `unconfirmed_terms_block_resume` | an `interrupted` task, the confirmation removed → `resume` → `AdapterTermsUnconfirmed`, nothing written |
| `unconfirmed_terms_block_retry` | a `failed` task, the confirmation removed → `retry` → `AdapterTermsUnconfirmed`, nothing written |
| `confirmation_removed_blocks_repair_relaunch` | confirmed task in `running`; the implementation session is killed (P3-2 helper); the confirmation removed; a failing check needs a repair relaunch → no `SessionRuntime::launch`, no repair prompt in the mock's log; the task is `interrupted{auth_required}` with detail `adapter_terms_unconfirmed` (`adapter_not_allowed` when the entry breaks a rule instead); after confirming again, "Resume task" relaunches |
| `confirmation_removed_blocks_first_launch`, `confirmation_removed_right_before_the_launch` | the confirmation is removed after `create`, before the trust check or after the launch path read the entry → no session row, no process, `interrupted{auth_required}`; "Resume task" works after confirming |
| `confirmation_removed_blocks_orchestrator_prompt` | the same with a live session: no repair prompt is sent; a user prompt (`origin: user`) in the same state is sent |

PR 2 also: the two PR 1 tests in `task_flow.rs` expect `adapter_not_allowed` and `interrupted{auth_required}`; the task error fixture gains the two codes; `AdapterSettings.test.tsx`: the confirmation is shown only for an unconfirmed Antigravity entry, nothing is saved before the user confirms, and the saved entry carries `terms_ack_version: 1`.

PR 3:

| Test | Expected |
| --- | --- |
| `first_argument_of_the_builtin_entry_is_acp` | replaced in PR 4 by `builtin_entry_takes_only_the_argument_acp` |
| `custom_adapter_with_the_short_name_of_antigravity_refused` (Windows), `custom_adapter_linking_to_agy_refused` (Unix) | `ANTIGR~1.EXE` or a link → `RequiresBuiltin` on save, in the preview and from `check_launch_rules` alone (what a launch asks) |
| `a_switch_reported_in_both_ways_counts_once_in_either_order`, `repeated_options_during_resets_exhaust_the_guard`, `another_switch_counts_however_it_is_reported`, `switch_reported_twice_counts_once` | the counting of §1 |
| `waiting_prompt_blocks_implementation_done`, `prompt_handed_over_before_t13_blocks_it` | `NotIdle`, the task stays `running`; after the turn it can enter `verifying` |
| `prompt_waits_until_its_turn_is_written` | the event loop held right before S05: the prompt still counts as waiting and the session is `idle` |
| `stop_withdraws_the_opening_prompt`, `a_prompt_withdrawn_while_it_starts_waits_until_its_turn_is_written` | nothing waits when Stop returns, although the withdrawn prompt has not reached the event loop; a prompt the loop had already accepted waits until its S05 and its turn is cancelled |
| `review_flow.rs`: `antigravity_reviewer_is_in_default_mode_before_its_brief`, `an_old_antigravity_reviewer_is_refused_before_session_new`, `an_antigravity_reviewer_that_keeps_leaving_default_mode_is_closed` | the same rules for a reviewer: `set_mode(default)` before the brief; an old version → no `session/new`, `launch_failed` with both versions, the task stays in `review`; the fourth switch → T30, no verdict, no process left |
| `stop_withdraws_the_waiting_prompt`, `withdrawn_prompts_never_reach_the_agent` | the withdrawn text is not in the mock's log; a second Stop → `NoLiveTurn`; a later prompt is sent |
| `refused_reset_closes_the_pending_approval`, `task_can_be_resumed_after_a_failed_reset`, `refused_prompt_pauses_only_the_run_of_its_session` | the approval is `cancelled`, the session `failed` with `agent_mode_reset_failed`, the task `interrupted{session_unavailable}` and resumable; a refusal for a replaced session does not pause the task |
| `AdapterSettings.test.tsx`, `TaskSessionPane.test.tsx`, `waiting_prompt_marks_the_live_session` | the reason, the fix and the temp folder point in both languages; Stop is offered while a sent prompt waits |

PR 4:

| Test | Expected |
| --- | --- |
| `builtin_entry_takes_only_the_argument_acp` | no argument, an empty one, `ACP`, `acp ` and ` acp`, `acp` twice, any second argument, `/c "agy …"` and `acp /c "agy …"` → `FirstArgFixed` from the rules, `validate`, the preview and the save; only `acp` passes |
| `builtin_entry_is_never_a_node_script` | a hand-edited `script` of `--dangerously-skip-permissions` → `ForbiddenArg`; `--gemini-dir=x`, `acp`, an empty one, `/c agy …` and a real `.js` in `node_modules` → `FirstArgFixed`, from the rules, `validate`, the preview and the save; `claude` keeps its Node script but not an option in its place |
| `hand_edited_extra_argument_is_refused_and_left_alone` | the file loads and is not rewritten, other entries can be saved, the entry itself only once it is fixed |
| `arguments_of_a_custom_entry_are_not_fixed`, `probe_refuses_agy_wrapped_in_a_shell_after_it_started` (Windows) | the documented limit: the rules pass, the process starts, `agentInfo` refuses it at `initialize` |
| `extra_arguments_of_a_hand_edited_antigravity_entry_are_refused`, `adapters_list_reports_issues`, `adapters_list_reports_antigravity_node_scripts` | the connection test and the preview answer `adapter_first_arg_fixed` and start nothing; the list names the entry |
| `unconfirmed_terms_cannot_create_task`, `unconfirmed_terms_block_resume`, `unconfirmed_terms_block_retry`, `confirmation_removed_blocks_repair_relaunch` | also with `acp --debug` in the entry, or an option as the `script` of a `node_script` → `AdapterNotAllowed` with nothing written, or `interrupted{auth_required}` with detail `adapter_not_allowed` |
| `AdapterSettings.test.tsx` | the reason in both languages; nothing changes before the button is pressed; the fix is `["acp"]` and keeps the environment names, `client_fs` and the confirmation; a `node_script` entry is fixed only when its `node` is agy; the preview lists the dropped arguments |

## 7. Acceptance commands and expected results

```bash
# PR 1
cargo test -p agentdock-acp                                       # antigravity_adapter, version and antigravity unit tests pass
cargo test -p agentdock-orchestrator --test task_flow
cargo test -p agentdock-desktop --lib
# PR 2
cargo test -p agentdock-orchestrator --test antigravity_runtime
# PR 3: also the unit tests, the mock agent and the desktop crate
cargo test -p agentdock-acp && cargo test -p agentdock-orchestrator --lib && cargo test -p agentdock-mock-agent && cargo test -p agentdock-desktop
# all
cargo clippy --workspace --all-targets -- -D warnings
npm run typecheck && npm test
```

Manual (owner, optional, not an alpha gate): with agy >= 1.5.30 installed and signed in, the P3-11 connection test reaches `done`, shows the version and the reported modes, and after the confirmation a test task starts in `default` mode.

## 8. Spec references and porting sources

Checked 2026-12-23 unless a date is given.

- Antigravity ACP docs: https://antigravity.google/docs/ide/extensions/acp/ (command `agy` with argument `acp`, ACP v1; mode ids `default`, `accept-edits`, `auto`, `plan`, switchable with `session/set_mode`; the CLI defaults to `auto` where it is available; `--dangerously-skip-permissions`, default false) and https://antigravity.google/docs/cli/acp/ (`agy acp --login`, checked 2026-12-08). `agentInfo.name` is "Antigravity ACP Server"; the version is plain `MAJOR.MINOR.PATCH`. The sign-in id `oauth-business` was removed, so the sign-in method does not tell the plan.
- Install: https://antigravity.google/docs/cli/install (checked 2026-12-08: credentials in the OS keyring, `.env` not loaded, API key only from `GEMINI_API_KEY`); `install.ps1` installs to `%LOCALAPPDATA%\agy\bin\agy.exe`; on the owner's machine agy 1.5.30 is at `%USERPROFILE%\.gemini\bin\agy.exe`. The ACP Registry build is `cli_windows_x64.exe` / `cli_windows_arm64.exe` on Windows and `antigravity` on macOS / Linux.
- Terms: https://antigravity.google/docs/faq and https://antigravity.google/terms : a third-party tool may start the unmodified `agy` over ACP, and agy may be called from another harness, on personal and business plans alike; using OAuth tokens or plan entitlements outside the official runtime, a raw model proxy, and sharing or reselling entitlements are forbidden. Whether automated multi-turn dispatch has further limits is not stated.
- Release history: 1.5.0 (2026-11-04) first `agy acp`, modes default / accept-edits / plan; 1.5.4 adds auto; 1.5.7 Auto becomes the default Agent Mode where supported; 1.5.24 (2026-12-04) fixes non-strict modes (default / accept-edits / auto) bypassing the `.env`, `.git`, `.vscode`, `~/.gemini` protections, Ask rules and `force_ask` hooks; 1.5.25 (2026-12-05) adds `_meta.antigravity.autoReview`; **1.5.30** fixes `agy acp` ignoring the allow / deny / ask rules of settings.json (https://github.com/google-antigravity/antigravity-cli/releases/tag/1.5.30), which is why it is the minimum; latest 1.6.3 (2026-12-23, https://github.com/google-antigravity/antigravity-cli/releases ).
- `agy acp --help` of agy 1.5.30 (run by the coordinator on 2026-12-23): no `--settings` (that is an option of the plain `agy` command), but `--gemini-dir`, `--app-data-dir`, `--cli_dir_name` and others that can move the settings directory. `--dangerously-skip-permissions`, `--agent` and `--add-dir` are accepted too (reported with the owner decision of 2026-12-23). A built-in entry can pass none of them (PR 4).
- Permission requests of agy 1.5.30, measured by the coordinator on 2026-12-23 (Windows 11, `default` mode, the real CLI): in the system temp folder (`%TEMP%`) reading, creating and changing a file sent **no** permission request; on drive D: reading, creating and changing outside the project, and creating and changing inside it, all asked. Not tested: 1.6.x, the home directory, links.
- Gemini CLI transition: https://developers.googleblog.com/an-important-update-transitioning-gemini-cli-to-antigravity-cli/ (2026-05-19).
- No porting source; Antigravity is closed source (`docs/sources.md`).

## 9. Dependencies

None new.

## 10. Model tier

Standard model implements; strong model reviews (fail-closed paths, approval semantics of the metadata).

## 11. Common mistakes and pitfalls

- Treating an unknown version as "probably new enough".
- Trusting the mode the agent starts in, or skipping `set_mode` when the agent says it is already `default` (send it anyway; it is idempotent).
- Resetting the mode only at session start: the agent (or a slash command typed by the user) can switch it during the session.
- Keying the rules only on the literal id `antigravity`: a second install (`antigravity-2`) could not be saved, and a custom entry pointing at `agy` would skip all of them.
- Putting the launch rules into `load_adapter_file` or `validate_static`: one old entry would disable every adapter.
- Refusing the whole save because of a broken entry the user did not touch: the user could then not repair the file from the app.
- Treating a confirmation with another version number as valid, or writing `terms_ack_version` anywhere but in the confirmation (discovery, "Fix this entry" and the manual form never set it).
- Turning `autoReview: approved` into a policy approval.
- Letting the orchestrator relaunch a repair or reviewer session, or send a repair / review prompt, without a valid confirmation because the task was created before the entry changed: `dispatch_allowed` runs before every launch and every orchestrator prompt, not only in create / resume / retry.
- Testing runtime behaviour in `agentdock-acp` (it cannot see the orchestrator).
- Passing the user's whole environment so agy reads a different key (P3-6 allowlist only).
- Claiming that AgentDock stops what agy does without asking, or that agy asks everywhere except in the temp folder: only the cases of §8 were measured.
- Reading the session state before `prompt_waiting`: the turn's S05 may be committed in between, and both look idle.

## 12. Reviewer checklist

PR 1:

- [ ] Do the rules hold for every id of the family, and is every other id that runs agy refused (at save by file name, in the connection test by `agentInfo`)?
- [ ] Does an entry that breaks the rules leave the other adapters usable (load, list, save, launch), is it refused at every launch path, and does the user see the reason and a way to fix it?
- [ ] Is an unknown, older or missing version refused, and a missing or other `terms_ack_version` read as "not confirmed"?
- [ ] Does `docs/compatibility/acp-agents.md` say only what is enforced on that commit?

PR 2:

- [ ] Are all hard conditions enforced in Rust, with runtime tests in the orchestrator?
- [ ] Is `dispatch_allowed` called before every launch (including repair and reviewer relaunches) and every orchestrator prompt, and does a refusal inside a task leave an exit (resume after confirming, or cancel)?
- [ ] Is the original mode logged without user data, and is every later non-default mode reset (with the cap and the failure path tested)?
- [ ] Is the self-review metadata only displayed?
- [ ] Does the confirmation say all points of §1, in both languages, before anything runs?
- [ ] Do the external facts carry their check date and URL?
- [ ] Is agy absent from every alpha gate and from P9-2b's required steps?

PR 3:

- [ ] Does every text about the temp folder stay within what was measured (agy 1.5.30, Windows 11, `default` mode)?
- [ ] Can any prompt start a turn after T13, whoever sent it?
- [ ] Can an agent that keeps leaving `default` avoid the cap of three resets?

PR 4:

- [ ] Is there any way to save or start a built-in entry with arguments other than exactly `["acp"]`?
- [ ] Do the texts say what is not stopped: the program of a built-in entry, and a custom entry that wraps agy?
