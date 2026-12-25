# P9-2: Alpha dogfood log (a: per-task metrics derived from events, export, gate-8 tracking; b: real-agent walkthrough on Windows and the dogfood run)

> **繁中摘要**：#51 要求連續完成至少 10 個真實開發任務（含 2 個併發、2 個測試失敗修復、1 個 App 中斷恢復），之後 20–30 個任務要記錄完成時間、人工介入、失敗率與恢復成功率。**P9-2a**（原本的內容）用事件推導每個 task 的指標（純函式，不另存資料、不估算任何額度），提供匯出成 Markdown／CSV 的 command 與按鈕，並在 `docs/dogfood/` 放記錄範本與 gate 8 的勾選表。人工介入的定義寫死在程式與文件中，避免各自解讀。**P9-2b**（2026-12-08 新增）：在 Windows 上用真實 Claude Code 與 Codex 走完整流程的手動步驟文件 `docs/dogfood/real-agent-walkthrough.md`，以及依此執行的第一輪 dogfood；每一步標明 **[擁有者]**（必須由擁有者本人操作：登入 agent、使用自己的訂閱、對自己的 GitHub repo 推送與建立 PR、在乾淨的 Windows 帳號安裝、判斷結果）或 **[agent]**（專案 agent 可以自己做：建置、跑自動測試、整理紀錄）。Antigravity（P3-12）不在必做步驟內。第 3 輪 review 補充：匯出原本沒有任何畫面可以呼叫，改由 P9-2a 在 P3-11 的 Settings 畫面加「Dogfood」分頁（手動輸入路徑，不用未經 audit 的 dialog plugin）；走查第 3 步加上「自行安裝 Node、agent CLI 與兩個 ACP adapter 套件」，第 4 步加上「偵測不到時手動新增」與「存檔前確認程式與參數」。每一步對應的包、元件與 IPC 指令見 `docs/tasks/ui-mount-map.md`。P9-2b 另需 P8-5c（Findings、PR 面板）。**例外**：擁有者 2026-12-10 決定核心版用 tag `v0.1.0-alpha.0` 發 GitHub 預發布，不等 P9-2b 走查；這個例外只適用該 tag，之後的 alpha tag 仍要先通過 P9-2b。模型等級：a 一般模型可；b 文件由一般模型撰寫，執行由擁有者。

Issues: #51 | Gate (#51): G8 (10 real tasks with the required mix), self-hosting gate (20–30 tasks with metrics), and the owner confirmation every gate needs (README "Issue #51 gate tracking") | Model tier: **a: standard model; b: standard model writes the document, the owner runs it**

Two PRs (split on 2026-12-08):

- **P9-2a**: everything in §1–§12 that is not marked P9-2b (metrics, export, `docs/dogfood/README.md`, `log-template.md`).
- **P9-2b**: `docs/dogfood/real-agent-walkthrough.md` (the manual end-to-end steps below) and the owner's first run of it, recorded in the log.

## 1. Goal and non-goals

Goals:

- `task_metrics(events_of_task) -> TaskMetrics`: a pure function in `agentdock-core` over one task's events (already decoded bodies), returning:
  - `outcome` (current task state; `completed` / `cancelled` / `failed` / other),
  - `wall_clock_ms` (first `task.created` → the event that entered the current terminal state; `None` if not terminal),
  - `active_ms` (sum of time in `preparing`…`ci`, excluding `interrupted`, `queued`, `awaiting_approval`),
  - `human_interventions` (exact definition below),
  - `repair_rounds_checks` (T22 count), `repair_rounds_review` (T27), `repair_rounds_ci` (T38),
  - `interruptions` (entries into `interrupted`, by reason) and `resumed_after_interruption` (T44 count) and `recovered_after_host_crash` (an `interrupted{host_crashed}` later followed by `completed`),
  - `concurrent_peak` is computed across tasks (see `run_metrics`),
  - `approvals` (requested / approved by user / denied by user / decided by policy),
  - `adapters` used (adapter ids of the task's sessions),
  - `checks_failed_then_passed` (at least one local `failed` check followed later by an all-passed verifying round).
- **Human intervention** (fixed definition): each of the following counts as 1: a `session.prompt_submitted` with `origin: user` after the first orchestrator prompt; an `approval.resolved` with actor `user`; a user-actor `task.state_changed` other than T01 (create) and T39/T28/T29 (the expected acceptance clicks are counted separately as `acceptances`); a `review_send_back`/`ci_send_back` (T27/T38 written on a user command; recognized by the user's note, `session.summary_recorded{source: user_written, purpose: handoff}` with actor `user`, stored right before the state change. Its prompt has `origin: orchestrator` or `handoff`, like that of an automatic send-back).
- `run_metrics(all tasks) -> RunSummary`: number of tasks, completed/failed/cancelled counts, failure rate, median and p90 `wall_clock_ms`, mean interventions, recovery success rate (`recovered_after_host_crash` / tasks that had a host crash), `concurrent_peak` (max number of tasks simultaneously in `preparing`…`ci`, from transition timestamps), and the **gate-8 checklist** booleans: ≥10 completed real tasks, ≥2 overlapped in time, ≥2 had `checks_failed_then_passed`, ≥1 recovered after an app interruption (`host_crashed` or user-closed app → `interrupted` → `completed`), and no task has an event-store integrity error.
- Tauri command `dogfood_export(format: "markdown" | "csv", path, confirm_inside_repo)`: writes the table to a path the user typed (default `Documents\AgentDock-dogfood-<date>.md`; there is no save dialog in alpha because `tauri-plugin-dialog` is not audited, README open question 29), never inside a repository unless the user confirmed it.
- **UI (review round 3)**: `DogfoodPanel`, the **Dogfood** section of P3-11's `SettingsView` (`SETTINGS_SECTIONS` gains `'dogfood'`; [ui-mount-map.md](ui-mount-map.md)): the `dogfood_summary` numbers and gate-8 checklist as text, a format choice, the path field with the default, and "Export"; a path inside a registered repository asks once more and then sends `confirm_inside_repo: true`. Without it the export command had no caller, and step 14 below could not be run.
- `docs/dogfood/README.md`: how to run the dogfood period, what counts as a "real development task", the intervention definition, the gate-8 checklist, and a template `docs/dogfood/log-template.md` with columns for the owner's manual notes (task link, what went wrong, unexpected overwrite or data loss yes/no).

P9-2b goals — the walkthrough document, one numbered step per line, each marked **[owner]** (only the owner can do it: it uses the owner's agent sign-in, subscription or API key, GitHub push rights, a Windows account, or the owner's judgment) or **[agent]** (a project agent can do it without the owner). Every step names the packet it exercises and what to record:

1. **[agent]** Build the installer from the commit under test (P9-1 workflow artifact, or `npm run tauri build` on Windows); record the commit SHA and the installer checksum.
2. **[owner]** On a clean Windows user account, install and start. On an account that ran an older build, the P1-4 banner appears: choose "Copy old data", restart, check the tasks and adapters are there and the old Roaming folder still exists. Record the data folder (`%LOCALAPPDATA%\dev.agentdock.desktop`).
3. **[owner]** Install the tools yourself (AgentDock installs nothing): Git for Windows, Node ≥ 22, the Claude Code CLI and the Codex CLI (each from its vendor's instructions), and the two ACP adapter packages `@agentclientprotocol/claude-agent-acp` and `@agentclientprotocol/codex-acp` (`npm install -g`, `docs/dev/real-agent-e2e.md` lines 12–13). Record each version. Then onboarding (P9-3) step 1: the environment check shows no blocking item. Record any advisory item.
4. **[owner]** Sign in to Claude Code (`claude`, then `/login`) and to Codex (`codex login`) in their own terminals; AgentDock never sees the credentials. In Settings → Agents (P3-11) add both from "Detected on this computer"; if one is not detected, use "Add manually" with the adapter's script path and record that discovery missed it. Before each save the screen shows the exact program, arguments and environment variable names: check them and record any surprise. Press "Test connection" before and after signing in; both reach `done` (a failure shows the agent's stderr tail; record it). Record the reported agent versions, the mode ids, whether `auth_required` appeared before sign-in (answers README open question 30) and the mode chosen for each adapter (README open question 23). Also run `gh auth login` in a terminal (GitHub CLI, needed by step 9; AgentDock has no `gh` check in alpha) and record `gh --version`.
5. **[owner]** Add a real repository the owner controls, with a CI workflow and push rights (P2-9b); in the tier dialog (P2-10b) record the suggested tier and its evidence, confirm a tier (lowering asks twice), and note whether the suggestion matched the repository (the declaration file shows "not read" at this point because the folder is not trusted yet; after the first task's workspace trust prompt is confirmed — it covers the task's worktree too — open the project again: when the repository has `.agentdock/policy.json`, its state is now "valid" (P2-10b `main_checkout_trusted`, review round 4), and check whether a raise suggestion appears); set up one check from a template (P6-4) and one check that can be made to fail.
6. **[owner]** Switch the UI language to zh-TW (language button) for steps 6–8 and check that the sidebar groups, the delivery status, the approval card and the commit dialog (including the language of the agent's draft) are in Traditional Chinese; record every untranslated text with its message key (AGENTS.md: zh-TW and en-US). Create a task with Claude Code (P8-5a) with a small objective. In the transcript (P8-6b) the first prompt shows "Sent — waiting for the agent" and changes to "Agent responded" only when the reply starts (T3 delivery evidence). Record the time to the first reply.
7. **[owner]** When the agent asks to run a command, the approval card sits above the composer and shows the full command (P4-4 follow-up); approve one request, deny another. During a long turn press **Stop**: the turn ends, the task stays `running` (P8-6a).
8. **[owner]** "Done — run checks" (P8-5b): ask for a draft commit message, edit it, commit; the checks run; make the failing check fail once and see the repair round, then pass.
9. **[owner]** Review → "Proceed to PR" (the user's click, P8-3b) → push and create the PR through approval cards (P7-2, P8-4) → CI runs → "Accept". On GitHub the PR is open and **not merged**.
10. **[owner]** Repeat steps 6–8 with Codex (step 9 optional).
11. **[owner]** Interruption: end AgentDock in Task Manager during a running turn; start it again; the task is `interrupted` (`host_crashed`); "Resume task"; it completes. After closing AgentDock, Task Manager shows no agent process left (`node.exe` of the adapter, `claude`, `codex`).
12. **[owner]** Windows cases (P5-5): cancel a task, then delete its worktree folder in Explorer — it deletes. Optional, only when Developer Mode is off: a repository with a symbolic link and `core.symlinks=true` shows the named symlink error, not a generic Git failure.
13. **[owner]** Two tasks of the same project in parallel (G4): both reach `verifying` without touching each other's worktree.
14. **[owner]** Export the dogfood log in Settings → Dogfood (P9-2a `DogfoodPanel`, `dogfood_export`) to a path outside the repositories. **[agent]** Fill `log-template.md` from the exported file and the owner's notes and write the summary into the dogfood log under `docs/dogfood/` (or a PR description draft); the agent posts nothing to GitHub. **[owner]** Paste the summary into issue #51 yourself (review round 4).

Non-goals: telemetry or any network upload; quota or cost estimates (only `usage.reported` values the provider reported may be summed, and only as "reported cost" with its unit; no remaining-quota numbers — CONVENTIONS invariant 7); dashboards; editing events.

## 2. Prerequisites and parallel work

- P9-2a prerequisites: P2-2 (decoded bodies), P2-4 (`events_after`), P3-7 (`AppState`), P8-3 (the triggers it counts exist), P3-11 (`SettingsView`, where the Dogfood section is added; review round 3).
- P9-2b prerequisites: P9-2a (export), P9-3 (onboarding), P8-4 (PR and CI), P8-5b (task workspace and commit dialog), P8-5c (Findings and PR panels, step 9), P8-6b (transcript, composer, Stop), P6-4 (check templates), P1-4 (data folder), P5-5 (Windows cases), P2-10b (policy tier dialog and enforcement). The P4-4 follow-up PR (full command on the approval card) is assumed merged before step 7; if it is not, step 7 records that the command was not fully shown.
- Parallel: P9-1 (the release is tagged only after the P9-2b walkthrough passed).
- **Exception (owner decision 2026-12-10)**: the core preview is tagged `v0.1.0-alpha.0` and published as a GitHub pre-release **without** waiting for the P9-2b walkthrough (README "Core preview slice"). It is a one-time exception the owner made for that tag only: the owner checks it with the shorter core-preview script instead, and the rule above still holds for `v0.1.0-alpha.1` and every later alpha tag.

## 3. Files

New:

- `crates/agentdock-core/src/metrics.rs`
- `crates/agentdock-core/tests/metrics_fixtures.rs`
- `crates/agentdock-core/src/text.rs` (`is_hidden`, moved from `verify.rs` so that the metrics and the worktree hold share one list)
- `crates/agentdock-store/src/events_of_task.rs` (`Store::events_of_task`)
- `src-tauri/src/commands/dogfood.rs`
- `src/ipc/dogfood.ts`, `src/ipc/dogfood.test.ts`, `src/components/DogfoodPanel.tsx`, `src/components/DogfoodPanel.test.tsx`
- `src-tauri/tests/fixtures/ipc/dogfood.json` (shared by the Rust and TS tests: the summary view, the format names and the error codes; CONVENTIONS, IPC-only values)
- `docs/dogfood/README.md`
- `docs/dogfood/log-template.md`
- P9-2b: `docs/dogfood/real-agent-walkthrough.md` (§1 P9-2b steps, en with a zh-TW summary, each step's marker, packet and what to record)

Modified: `crates/agentdock-core/src/lib.rs`, `crates/agentdock-orchestrator/src/tasks/verify.rs` (`hidden_in_path` re-exports `is_hidden`), `crates/agentdock-store/src/lib.rs`, `src-tauri/src/commands.rs` (module root, `pub mod dogfood;`; CONVENTIONS §0 rule 8), `src-tauri/src/lib.rs` (`generate_handler!`), `src-tauri/build.rs` (AppManifest: `dogfood_summary`, `dogfood_export`), `src-tauri/capabilities/default.json` (`allow-dogfood-summary`, `allow-dogfood-export`; no dialog permission, the path is typed), `src-tauri/tests/command_registration.rs` (new if no earlier packet created it, README "Shared files"; `COMMANDS` gains both), `src/components/SettingsView.tsx` and its test (created by P3-11; the Dogfood section), `src/i18n/messages.ts`, `src/styles.css`.

Crate deps used: agentdock-core: serde, serde_json; agentdock-orchestrator: agentdock-core; agentdock-store: agentdock-core, rusqlite; src-tauri: agentdock-core, agentdock-store, serde, tauri

## 4. Public types and signatures

```rust
// crates/agentdock-core/src/metrics.rs
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize)]
/// From `approval.resolved`: `approved` / `denied` by user → user_approved / user_denied; by policy → policy_decided;
/// `expired` / `invalidated` → expired_or_invalidated. A `cancelled` with `refusal` (P2-8b) counts as the refusal it is:
/// `refusal: denied` by user → user_denied, by policy → policy_decided; `refusal: expired` → expired_or_invalidated.
/// A plain `cancelled` and an `answered` (a question, never a permission) count in none of the four.
pub struct ApprovalCounts { pub requested: u32, pub user_approved: u32, pub user_denied: u32, pub policy_decided: u32, pub expired_or_invalidated: u32 }

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct TaskMetrics {
    pub task_id: TaskId, pub objective_preview: String /* first 80 chars, single line */,
    pub issue_url: Option<String>, pub outcome: TaskState,
    pub wall_clock_ms: Option<u64>, pub active_ms: u64,
    pub human_interventions: u32, pub acceptances: u32,
    pub repair_rounds_checks: u32, pub repair_rounds_review: u32, pub repair_rounds_ci: u32,
    pub interruptions: std::collections::BTreeMap<String, u32>, pub resumed_after_interruption: u32,
    pub recovered_after_host_crash: bool, pub checks_failed_then_passed: bool,
    pub approvals: ApprovalCounts, pub adapters: Vec<String>,
    /// Sum of provider-reported cost per unit (e.g. {"USD": 0.42}); empty when nothing was reported.
    pub reported_cost: std::collections::BTreeMap<String, f64>,
    pub active_intervals: Vec<(Timestamp, Timestamp)>,   // for run-level concurrency
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Gate8 { pub ten_completed: bool, pub two_concurrent: bool, pub two_test_repairs: bool, pub one_app_recovery: bool }

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct RunSummary {
    pub tasks: u32, pub completed: u32, pub failed: u32, pub cancelled: u32, pub failure_rate: f64,
    pub median_wall_clock_ms: Option<u64>, pub p90_wall_clock_ms: Option<u64>,
    pub mean_interventions: f64, pub recovery_success_rate: Option<f64>, pub concurrent_peak: u32,
    pub gate8: Gate8,
}

pub fn task_metrics(events: &[(EventEnvelope, EventBody)]) -> Option<TaskMetrics>;   // None if no task.created
pub fn run_metrics(tasks: &[TaskMetrics]) -> RunSummary;
pub fn to_markdown(tasks: &[TaskMetrics], summary: &RunSummary) -> String;
pub fn to_csv(tasks: &[TaskMetrics]) -> String;   // RFC 4180 quoting; formula-leading cells (=,+,-,@) prefixed with '
```

```rust
// crates/agentdock-store/src/events_of_task.rs
impl Store { pub fn events_of_task(&self, task: &TaskId) -> Result<Vec<EventEnvelope>>; }   // ordered by seq, tombstones skipped

// src-tauri/src/commands/dogfood.rs
#[tauri::command] pub async fn dogfood_summary(state: tauri::State<'_, AppState>) -> Result<RunSummary, IpcError>;
#[tauri::command] pub async fn dogfood_export(state: tauri::State<'_, AppState>, format: String, path: String, confirm_inside_repo: bool) -> Result<(), IpcError>;
```

Implementation notes (P9-2a, where the code differs from the text above; the code is the authority):

- `Gate8` also has `no_integrity_errors` (§1 asks for it) and `TaskMetrics` also has `integrity_errors`: known event types that do not decode, plus state changes that do not start from the current state. `decode_events` turns an undecodable payload into `EventBody::Opaque` so that it is counted.
- T17–T19 with actor `user` are not a second intervention: the backend writes them for the same click as the `approval.resolved` before them (§6 `interventions_counted_by_definition` expects 1 for one approval).
- `reported_cost` adds `increment` amounts and takes the last amount per session and unit of `cumulative` / `snapshot` ones: every adapter reports running totals today, and adding them would count the same money many times.
- `dogfood_export` also asks when the target is below any folder that has a `.git` (task worktrees, repositories AgentDock does not know), requires the extension of the format, and never overwrites a file.
- `interrupted{host_crashed}` is written by recovery at the next start of the app, so `active_ms` and `active_intervals` end at the task's last event that recovery did not write (recovery also writes the session, approval and check events before it, with the same late time). Work between that event and the crash is not counted.
- A `handoff` prompt also starts the intervention count: it is the first prompt AgentDock sends in a session that starts from a summary.
- The formula guard of the CSV also applies after a `;`, comma or tab inside a cell, because Excel splits at the list separator of the region.
- Redaction reads each text as it was written, as one line without its hidden characters, and with its line breaks left out: a hidden character can split a secret, and it can be the boundary a rule needs in front of one. Where the results differ, the text ends there with `[REDACTED]`.

## 5. Implementation steps

1. Write the §6 tests.
2. `task_metrics`: single pass over events in seq order, tracking current state and the timestamp it was entered (`occurred_at`). Use `occurred_at` for durations; clamp negative intervals to 0. Apply the intervention definition exactly as §1; document each counted event type in the function's doc comment.
3. `run_metrics`: failure rate = failed / (completed + failed + cancelled), `0.0` when the denominator is 0; median/p90 over completed tasks only (nearest-rank); concurrency by sweeping interval start/end points (an end at the same instant as a start does not overlap).
4. Gate 8: `ten_completed` = completed ≥ 10; `two_concurrent` = at least two completed tasks whose active intervals overlap; `two_test_repairs` = ≥2 completed tasks with `checks_failed_then_passed`; `one_app_recovery` = ≥1 completed task with `recovered_after_host_crash` (closing or killing the app while a task is in flight is recorded as `interrupted{host_crashed}` by recovery on the next start; `user_paused` does not count).
5. Export: markdown table with one row per task plus the summary and the gate-8 checklist (`[x]`/`[ ]`); CSV with the per-task columns. Objective preview and issue URL are already user text; still run them through the `Redactor` before writing a file.
6. `dogfood_export`: the path is the one typed in `DogfoodPanel` (absolute, an existing parent folder; no save dialog in alpha); the backend refuses paths inside any registered project repository unless the dialog result is explicitly confirmed (`confirm_inside_repo: true` parameter, default false) — avoids committing the log by accident.
7. `docs/dogfood/README.md` and `log-template.md` per §1.
8. P9-2b: write `real-agent-walkthrough.md` from §1's list (re-check each step against the merged packets; a step whose packet changed gets the new button names); the owner runs it on Windows; the project agent records the results (pass / fail / not run with the reason, per step) in the log and opens issues for failures. A failed **[owner]** step is never marked passed by an agent.

## 6. Tests to write first

`crates/agentdock-core/src/metrics.rs` unit tests (events built with test helpers):

| Test | Expected |
| --- | --- |
| `wall_clock_and_active_time` | created 00:00, preparing 00:01, running 00:02, awaiting_approval 00:10–00:15, verifying 00:20, completed 00:30 → wall 30 min, active 24 min |
| `interventions_counted_by_definition` | 2 user prompts after the first orchestrator prompt, 1 user approval, 1 user pause, T28 by user → interventions 4, acceptances 1 |
| `orchestrator_prompts_not_counted` | repair prompts with `origin: orchestrator` → 0 interventions |
| `repair_rounds_by_phase` | T22 ×2, T27 ×1, T38 ×1 → 2/1/1 |
| `host_crash_recovery_detected` | `interrupted{host_crashed}` → resume → completed → `recovered_after_host_crash` |
| `checks_failed_then_passed` | local check failed, later round all passed → true; failed and never passed → false |
| `reported_cost_only_from_usage_reported` | two `usage.reported` with `cost{amount, unit: USD, basis: reported}` → summed; no other numbers invented |
| `no_task_created_is_none` | events without `task.created` → `None` |
| `failure_rate_and_percentiles` | 8 completed, 1 failed, 1 cancelled with known durations → rate 0.1, nearest-rank median and p90 |
| `concurrency_peak` | three intervals with two overlapping → peak 2; touching intervals → no overlap |
| `gate8_all_true_and_each_false` | constructed sets flip each boolean independently |
| `csv_quotes_and_neutralizes_formulas` | objective `=HYPERLINK("x")` and a comma → cell starts with `'` and is quoted |
| `approval_refusal_counts_as_denied` | `approval.resolved{cancelled, refusal: denied}` by user → `user_denied` +1; by policy → `policy_decided` +1; `refusal: expired` → `expired_or_invalidated` +1; a plain `cancelled` and an `answered` → no counter changes |
| `markdown_escapes_pipes` | objective containing `|` does not break the table |

`crates/agentdock-core/tests/metrics_fixtures.rs`: run `task_metrics` over each contract fixture (`docs/contracts/fixtures/*.jsonl`, grouped by task) → never panics; fixture 01 → `outcome: completed`, `approvals.user_approved >= 1`; fixture 05 → interruption reason `quota_exhausted` counted.

`src-tauri` (`cargo test -p agentdock-desktop dogfood`): export refuses a path inside a registered repository without `confirm_inside_repo`; writes the file otherwise; the file content contains no `ghp_` fake token placed in an objective. `src/components/DogfoodPanel.test.tsx`: the summary renders as text; "Export" sends the typed path and format once; `SettingsView` with the Dogfood section selected renders the panel.

Command registration (CONVENTIONS §0 rule 8): adds `dogfood_summary` and `dogfood_export` to `COMMANDS` in `src-tauri/tests/command_registration.rs`.

## 7. Acceptance commands and expected results

```bash
cargo test -p agentdock-desktop --test command_registration       # every_command_is_registered passes with dogfood_summary and dogfood_export
cargo test -p agentdock-core metrics::                     # 14 pass
cargo test -p agentdock-core --test metrics_fixtures       # passes over all fixtures (14 once P2-8 lands)
cargo test -p agentdock-desktop dogfood                    # export tests pass
npm run typecheck && npm test && npm run build
```

No Windows-only items (the export path is exercised manually on Windows by the owner in P9-2b step 14).

P9-2b: no automated command. Done when the log records every step of the walkthrough with its result, every **[owner]** step was run by the owner (agents only fill in the record), and the failures have issues. Antigravity (P3-12) is not part of it.

## 8. Spec references and porting sources

- Issue #51: Release Gate item 8 (10 real tasks: 2 concurrent, 2 test-failure repairs, 1 app interruption recovery; no data loss or unexpected overwrite) and the Self-hosting gate (20–30 tasks with completion time, human intervention, failure rate, recovery success rate; keep the old tools as fallback).
- `docs/contracts/events.md` (event types counted), `docs/contracts/state-machines.md` lines 92–143 (transition ids used in the definitions).
- `docs/contracts/schema/agentdock.schema.json` `UsageReportedPayload` and `Usage` (`cost.basis: reported`); CONVENTIONS §6 invariant 7 (no quota display).
- No porting source.

## 9. Dependencies

None new. No `tauri-plugin-dialog`: the export path is typed (README open question 29; the plugin needs an audit first).

## 10. Model tier

P9-2a: standard model. P9-2b: standard model writes the document and the record; the owner runs the steps.

## 11. Common mistakes and pitfalls

- Storing metrics in new tables: derive them from events so they cannot drift.
- Counting orchestrator repair prompts or policy decisions as human interventions.
- Using `recorded_at` instead of `occurred_at` for durations (recorded time is clamped monotonic by the store).
- Estimating cost or quota: only sum provider-reported cost with its unit.
- Writing the export into the repository by default: it could be committed with task objectives in it.
- CSV formula injection when the owner opens the file in Excel.

## 12. Reviewer checklist

- [ ] Does the intervention count match the written definition exactly, and is it documented in code and in `docs/dogfood/README.md`?
- [ ] Are all durations from `occurred_at`, with interruptions and approvals excluded from `active_ms`?
- [ ] Is the gate-8 checklist computed from data, not entered by hand?
- [ ] Are there no quota/remaining numbers anywhere?
- [ ] Are CSV and Markdown outputs injection-safe and redacted?
- [ ] Is the default export location outside repositories?
- [ ] P9-2b: is every step marked [owner] or [agent], and does nothing that needs the owner's sign-in, subscription or GitHub rights carry [agent]?
