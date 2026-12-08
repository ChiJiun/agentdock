# UI mount map and walkthrough map (alpha)

> **繁中摘要**：PR #148 第 1、2 輪 review 連續兩次退回同一類問題：元件做好了，卻沒有任何任務包把它掛到畫面上（第 1 輪 FindingsPanel／PrPhasePanel，第 2 輪 ProjectList），UI 流程走不完。這份文件改成系統性對照，有兩張表。
>
> 1. **UI 掛載對照表**：alpha 範圍內每個前端元件一列，寫明建立它的包、掛載它的包、掛載點與顯示條件、使用者的入口。「掛載它的包」不能空白；不打算在 alpha 掛載的元件，要寫明延後到哪個階段，並登錄在 README「Not yet covered」。
> 2. **走查對照表**：P9-2b 的每一步，對應到哪個包、哪個元件、哪個 IPC 指令。
>
> 新增或修改任務包時要一起更新這兩張表。reviewer 會用它檢查「做了卻沒掛上」與「走查到不了」兩類問題。

Status: added 2026-12-09 (PR #148 review round 3). Line numbers refer to main `30ea8a1`. "Desktop" means Tauri mode (`isTauri()`); the browser preview keeps the demo shell and is out of scope here.

## How to use

- A packet that **creates** a component adds a row here in the same PR, with the mounting packet filled in. If no packet mounts it yet, the PR must name one (by adding the mount to that packet's §1 / §5 and §6) or defer the component explicitly (stage + README "Not yet covered").
- A packet that **mounts** a component lists it in its §3 as "Uses (not modified)" with "created by Pn-n", and its §6 has a test that the component renders under the stated condition.
- The shell owners: `src/App.tsx` on main (`30ea8a1`) is the demo shell with a disabled Settings button (line 111) and a disabled "Add project" button (line 79). **P3-11** creates the Settings view and enables the button; **P8-5a** replaces the desktop shell with `DesktopWorkspace` and must keep every entry point listed below (Settings button, environment button, language button, inbox bell).

## 1. UI mount map

| Component (file) | Created by | Mounted by | Mount point and condition | Entry (how the user gets there) |
| --- | --- | --- | --- | --- |
| `StartupGate` / `StartupBanner` (`StartupBanner.tsx`) | P3-7 (main); P1-4 adds `legacy_data` | main (`App.tsx` 310) | wraps the whole desktop window while startup is not `ready` | automatic at launch |
| `SettingsView` (`SettingsView.tsx`) | P3-11 | P3-11 (Settings button, `App.tsx` 111, enabled in desktop); P8-5a keeps the button in `DesktopWorkspace` | overlay page with sections: Agents (P3-11), Checks (P6-4), Projects (P8-5a), Dogfood (P9-2a), "Show setup guide" (P9-3) | sidebar footer "Settings" |
| `AdapterSettings` | P3-11 | P3-11 (Settings → Agents); P9-3 (onboarding step 2) | always in that section; "Add manually" form and the "nothing detected" help when `adapters_discover` is empty | Settings → Agents; onboarding |
| `CheckSettings` | P6-4 | P6-4 (Settings → Checks) | always in that section; project picker inside | Settings → Checks; onboarding step 3 link "Set up checks" (P9-3) |
| `ProjectList` | P2-9b | P8-5a (Settings → Projects) | always in that section; P2-10b adds the badge and "Change tier" to each row | Settings → Projects; sidebar project switcher "Manage projects" |
| `AddProjectForm` | P2-9b | P8-5a (dialog from the sidebar "Add project" button, the empty state and Settings → Projects); P9-3 (onboarding step 3); P8-5a `CreateTaskForm` link | dialog; always reachable, also when projects exist | sidebar "+" next to the project switcher |
| project switcher (part of `TaskSidebar`) | P8-5a | P8-5a | top of the sidebar: live projects from `projects_list`; the selection drives the task list | always in `DesktopWorkspace` |
| `PolicyTierBadge` | P2-10b | P2-10b (in `ProjectList` rows, the project switcher, `CreateTaskForm`) | wherever a project is shown | — |
| `PolicyTierDialog` | P2-10b | P2-10b | dialog from `ProjectList` "Change tier", from `AddProjectForm` "Next", from `TierUpgradeNotice` "Review" | those three buttons |
| `TierUpgradeNotice` | P2-10b | P2-10b (`TaskSidebar`, above "Needs you"; `CreateTaskForm`) | `project_tier_assess` returns `upgrade_suggested` | automatic on project selection |
| `TaskSidebar` | P8-5a | P8-5a (`DesktopWorkspace` left column) | always | — |
| `CreateTaskForm` | P8-5a | P8-5a (dialog from "New task" and the no-task empty state); P9-3 (onboarding step 4) | dialog | sidebar "New task" |
| `Onboarding` | P9-3 | P9-3 (main pane of `DesktopWorkspace`) | any step undone and not skipped | automatic; Settings → "Show setup guide" |
| `EnvironmentPanel` | P5-4 (main) | main (top bar button, `App.tsx` 289); P8-5a keeps it; P9-3 embeds it in onboarding step 1 | popover | top bar environment button; onboarding |
| `EnvironmentWarning` | P5-4 (main) | main (composer footer, `App.tsx` 301); P8-6b keeps it under `Composer` | report has an item for the adapter | automatic |
| `LanguageSettingsPanel` | main | main (top bar language button, `App.tsx` 289); P8-5a keeps it | popover | top bar language button |
| `MonitorInbox` | main (demo data) | main (top bar bell); P8-2 switches it to `attention_list`; P8-5a keeps the bell | popover | top bar bell |
| `InboxBadge` | P8-2 | P8-2 (on the bell) | counts > 0 | — |
| `TaskActions` | P8-3a | P8-5a (task header) | a task is selected | — |
| `InterruptedTaskNotice` | P8-3a | P8-5a (task header) | selected task is `interrupted` | — |
| `WorkspaceTrustDialog` | P3-9 (main) | P8-3a (opened from `InterruptedTaskNotice` for `workspace_trust_required`) | dialog | "Review workspace" in the notice |
| `PrPhasePanel` | P8-4 | P8-5a (between the task header and the main pane) | selected task is `pr` or `ci` | automatic |
| `FindingsPanel` | P8-3b | P8-5a (Inspector "Findings" tab; selected by default in `review`) | a task is selected | Inspector tab |
| `Inspector` (function in `App.tsx` 138) | main | main; P8-5a passes the selected `taskId` (and `taskState` for P6-2) | Inspector open and a task selected | top bar inspector button |
| `ChangesView` (`ChangesPanel.tsx`) | P7-1 (main) | main (Inspector "Changes", `App.tsx` 166); P8-5a passes `taskId` | Inspector open | Inspector tab |
| `ChecksTab` (`ChecksPanel.tsx`) | P6-2 (#147) | P6-2 (Inspector "Checks"); P8-5a passes `taskId`, `taskState` | Inspector open | Inspector tab |
| `AcceptanceChecklist` | P6-3 (main) | P8-5a (Inspector "Acceptance" tab) | Inspector open | Inspector tab |
| `ApprovalsView` with `ApprovalBanner`, `ApprovalCard` (`ApprovalCard.tsx`, `ApprovalBanner.tsx`) | P4-4 (main) | main (main pane, `App.tsx` 298, `taskId={undefined}`); P8-5a passes `taskId`; P8-6b moves that one placement into `ApprovalDock` above the composer (moved, not duplicated) | pending approvals of the selected task | automatic |
| `ApprovalOptions` | P4-5 | P4-5 (inside `ApprovalCard`) | the request offers options | — |
| `ApprovalDock` | P8-6b | P8-6b (main pane, directly above `Composer`) | a task is selected | automatic |
| `TaskSessionTabs` | P8-6b | P8-6b (main pane, above the transcript) | a task is selected | — |
| `TranscriptView` | P8-6b | P8-6b (main pane) | a session is selected | tab in `TaskSessionTabs` |
| `Composer` | main | main (demo); P8-6b (main pane, live session only) | selected session is `live` | — |
| `SessionConfigBadge` | P3-10b (main) | P8-6b (header of the selected session, data from `session_config`) | a session is selected | — |
| `FsCoverageNote`, `FsAccessList` | P4-6b | P4-6b (inside `SessionConfigBadge`), so visible once P8-6b mounts the badge | a session is selected | — |
| `CommitDialog` | P8-5b | P8-5b (dialog from the task header "Done — run checks") | worktree dirty when the button is pressed | "Done — run checks" |
| `DogfoodPanel` | P9-2a | P9-2a (Settings → Dogfood) | always in that section | Settings → Dogfood |
| `SessionSwitcher` | main (demo) | **not mounted in desktop**: browser preview only after P8-5a | — | deferred to V1 (a task switcher over real data); README "Not yet covered" |
| `ProgressRail` | main (demo) | **not mounted in desktop**: browser preview only after P8-5a (the state is shown by the sidebar groups and the task header) | — | deferred to V1; README "Not yet covered" |
| `ErrorExit` | P8-7 | P8-7 | beta | deferred to beta (P8-7, wave 17) |

## 2. Walkthrough map (P9-2b)

Each step of the P9-2b walkthrough (`docs/tasks/P9-2-alpha-dogfood-log.md` §1) with the packets, components and IPC commands it exercises. A step whose component or command has no packet is a gap and must be fixed before P9-2b runs.

| Step | Packets | Components | IPC commands |
| --- | --- | --- | --- |
| 1 build | P9-1 | — | — |
| 2 install, start, old data | P1-4, P3-7 | `StartupGate` / `StartupBanner` | `startup_status`, `legacy_data_copy`, `legacy_data_skip` |
| 3 install agents yourself; environment | owner (outside AgentDock); P5-4, P9-3 | `Onboarding` step 1, `EnvironmentPanel` | `environment_report` |
| 4 agents: add (detected or manually), confirm program and args, test, sign in; `gh auth login` | P3-6, P3-11, P9-3 | `SettingsView` → `AdapterSettings`, onboarding step 2 | `adapters_discover`, `adapters_list`, `adapter_launch_preview`, `adapters_save`, `adapter_test` |
| 5 project, tier, checks | P2-9b, P2-10b, P6-4, P8-5a | `AddProjectForm`, `PolicyTierDialog`, `ProjectList` (Settings → Projects), `CheckSettings` (Settings → Checks) | `projects_list`, `project_tier_preview`, `project_register`, `project_tier_assess`, `project_tier_set`, `check_templates`, `checks_load`, `checks_save` |
| 6 create a task, first prompt | P8-5a, P8-3a, P8-6b, P3-9, P3-10b | `CreateTaskForm`, `TaskSidebar`, `TaskSessionTabs`, `TranscriptView`, `Composer`, `SessionConfigBadge`, `InterruptedTaskNotice` → `WorkspaceTrustDialog` | `task_create`, `tasks_list`, `task_sessions`, `transcript_page`, `task_prompt`, `session_config`, `workspace_trust_status`, `workspace_trust_confirm`, `task_resume` |
| 7 approvals, Stop | P4-4 (+ follow-up #149), P4-5, P8-6b | `ApprovalDock` (`ApprovalsView`, `ApprovalBanner`, `ApprovalCard`), `Composer` Stop | `approvals_pending`, `approval_resolve`, `task_stop_turn` |
| 8 done, commit, checks, repair | P8-5b, P8-3a, P7-1, P6-2 | `TaskActions`, `CommitDialog`, Inspector `ChangesView`, `ChecksTab` | `changes_summary`, `task_commit_draft`, `task_done`, `checks_list`, `check_log`, `task_rerun_checks` |
| 9 review, PR, CI, accept | P8-3b, P8-4, P7-2 | Inspector `FindingsPanel`, `PrPhasePanel` | `review_findings`, `review_proceed_to_pr`, `task_push`, `task_create_pr`, `task_pr_status`, `task_accept_ci`, `task_ci_send_back` |
| 10 repeat with Codex | as 6–9 | as 6–9 | as 6–9 |
| 11 interruption and resume | P2-6, P3-7, P8-3a | `InterruptedTaskNotice`, `TaskActions` | `tasks_list`, `task_resume` |
| 12 Windows cases | P5-5, P8-3a | `TaskActions` (Cancel), error text by code | `task_cancel` |
| 13 two tasks in parallel | P8-5a, P5-2 | `TaskSidebar`, Inspector `ChangesView` | `task_create`, `changes_summary` |
| 14 export the log | P9-2a | `DogfoodPanel` (Settings → Dogfood) | `dogfood_summary`, `dogfood_export` |
