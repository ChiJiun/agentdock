# P8-5: Task workspace UI (a: real data instead of the demo, create-task form, "Needs you" inbox in the sidebar, inspector bound to the task; b: "Done → run checks" and the commit dialog, then the agent-drafted message; c: the review and PR / CI surfaces)

> **繁中摘要**：目前桌面版的主畫面仍是 demo（`src/App.tsx` 第 193–196 行用 `demoProjects`／`demoSessions`，第 272–281 行送出訊息只寫進 demo 時間軸，第 298 行 `ApprovalsView taskId={undefined}`，第 305 行 `Inspector` 沒傳 taskId，第 306 行 `SessionSwitcher` 也是 demo 資料）。**P8-5a**：Tauri 模式下完全不顯示 demo（demo 只留給非 Tauri 的瀏覽器預覽）；側欄依專案列出 task，並有依狀態分組的「需要你」收件匣（借鏡 Antigravity 的互動模式：需要你／執行中／排隊中／已結束）；建立 task 的表單（選專案、選 agent、輸入目標）；Inspector 的 Changes、Checks 與主畫面的 Approvals 都接上選取中 task 的 `taskId`。**擁有者 2026-12-10「核心版先出 exe」決定**：原本也由 P8-5a 掛載的 Findings 分頁（P8-3b 的 `FindingsPanel`，review 時自動打開）、`pr`／`ci` 時主畫面上方的 P8-4 `PrPhasePanel`（2026-12-09 第 2 輪 review B2）一律移到新的 **P8-5c**（驗收清單分頁 P6-3 的 `AcceptanceChecklist` 於 2026-12-15 #199 第 1 輪 review 改回由 P8-5a 掛載，因為它不依賴 P8-3b、P8-4），所以 P8-5a 不再等 P8-3b、P8-4；核心版裡 task 停在 review 時，出口是 P8-3c 在 `TaskActions` 加的「完成（不開 PR）」。第 3 輪 review 起，P8-5a 也負責專案管理與設定入口：側欄頂端的**專案切換器**（列出 `projects_list`，切換後 task 清單跟著換，旁邊的「+」開 `AddProjectForm`，有專案時也能新增）；在 P3-11 的 Settings 畫面加「Projects」分頁，掛上 P2-9b 的 `ProjectList`（移除專案、P2-10b 的變更等級都從這裡進）；新的桌面外殼要保留 Settings、環境檢查、語言、通知鈴與 Inspector 這些入口。哪個元件由哪個包掛載，一律以 `docs/tasks/ui-mount-map.md` 為準。**P8-5b** 拆成兩個 PR（2026-12-10）。**PR 1**：running 時的「完成 → 跑 checks」：worktree 有變更就先開 commit 對話框，訊息只由使用者輸入，確認後呼叫 P8-3a 的 `task_done`（commit → verifying → 自動跑 checks）；verifying 時提供「重跑 checks」。**PR 2**：對話框加「請 agent 擬稿」（`task_commit_draft`；只是草稿，一定由使用者確認或修改後才 commit，agent 的文字不會自動被用來 commit），草稿 prompt 要求使用目前的 UI 語言（zh-TW 或 en-US），不翻譯。**P8-5c**：Inspector 的 Findings 分頁與 `PrPhasePanel` 的掛載（內容同上，原屬 P8-5a）。模型等級：a、b、c 都是一般模型實作＋強模型審查。

Issues: #2, #10, #51 | Gate (#51): G1 (usable app), G5 (commit after human confirmation), G6 | Model tier: **a: S/R; b: S/R; c: S/R**

Line numbers refer to main `30ea8a1` (2026-12-08).

**Core preview split (owner decision 2026-12-10; README "Core preview slice")**: the first installer (`v0.1.0-alpha.0`) ships before P8-3b and P8-4. P8-5a therefore no longer mounts P8-3b's `FindingsPanel` or P8-4's `PrPhasePanel`; those two placements, the automatic opening of Findings in `review` and the "Review results" header button moved unchanged to **P8-5c**, which depends on P8-3b and P8-4. P6-3's `AcceptanceChecklist` depends on neither, so P8-5a mounts the Acceptance tab (coordinator-approved change in the review of #199, 2026-12-15). Until P8-5c merges, a task in `review` leaves through P8-3c's "Complete without PR" in `TaskActions` (or Pause / Cancel), and nothing in the desktop shell reaches `pr` or `ci`.

Size (CONVENTIONS §0 rule 5): P8-5a is about 480 changed lines after the split, so it is **two PRs by default**, merged in this order: PR 1 (desktop shell, sidebar with the project switcher and groups, Settings → Projects section, Inspector binding of Changes, Checks and Acceptance, App tests; ~310) and PR 2 (`CreateTaskForm` and its tests; ~170). P8-5b is **two PRs**: PR 1 (manual commit dialog, "Done — run checks", "Re-run checks"; ~170) and PR 2 (the agent draft: `task_commit_draft`, `commit_draft.rs`, the draft button; ~180). P8-5c about 150.

Sub-packets:

- **P8-5a**: real-data shell, sidebar with the project switcher and the "Needs you" inbox, Settings → Projects, create-task form, inspector `taskId` (Changes, Checks and Acceptance), approvals bound to the task.
- **P8-5b**: PR 1 "Done → run checks", commit dialog with a message the user types, "Re-run checks"; PR 2 the optional agent draft in that dialog.
- **P8-5c**: Findings tab (opened automatically in `review`), `PrPhasePanel` in `pr` / `ci`.

## 1. Goal and non-goals

Goals:

- **No demo in the desktop app (P8-5a).** When `isTauri()` is true, `App.tsx` reads only IPC data: projects from `projects_list` (P2-9b), tasks from `tasks_list` (P8-3a `TaskView`, `docs/tasks/P8-3-orchestrator-local-phases.md` §4), adapters from `adapters_list` with the last P3-11 report. `demoProjects` / `demoSessions`, the demo `Timeline`, `submitMessage`'s demo path and the demo `SessionSwitcher` are used only when `isTauri()` is false (the browser preview). The "preview" banner and footer texts are shown only in that preview.
- **Sidebar "Needs you" inbox (P8-5a)**, interaction pattern taken from Antigravity's agent manager (closed source; pattern only, no assets or text copied): within the selected project, tasks in four groups, fixed order, each with a count:
  - **Needs you**: `awaiting_approval`; `interrupted` (any reason); any task whose `attention_reason` is set and is not `running_in_background` (e.g. `phase_decision_pending` after checks, a `mergeable` review waiting for "Proceed to PR", CI green waiting for "Accept", `safety_stop`); `failed` until the user opened it (P8-2's acknowledgement when merged; before that, until it was selected once in this run).
  - **Running**: `preparing`, `running`, `verifying`, `review`, `pr`, `ci` without such attention.
  - **Queued**: `queued`.
  - **Done**: `completed`, `cancelled`, and acknowledged `failed`.
  **Core preview rule (2026-12-10)**: until P8-5c merges (it needs P8-3b), every task in `review` is in **Needs you**, whatever its `attention_reason`: without a reviewer or a Findings tab nothing moves it on, and its exits are the user's ("Complete without PR" of P8-3c, Pause, Cancel). This is a grouping rule only; no attention event or attention reason is added. P8-5c removes the rule, so `review` then follows the attention-based rows above (a running reviewer → Running; a `mergeable` verdict waiting for "Proceed to PR" → Needs you).
  The grouping is one pure function `groupTasks(views)` over `TaskView.state` and `TaskView.attention_reason`, both mirrored from the schema (`TASK_STATES`, `ATTENTION_REASONS` in `src/ipc/contract.ts`, P8-3a). Refetch on `useStoreChanges` (P8-6a).
- **Projects and entry points (P8-5a, review round 3; [ui-mount-map.md](ui-mount-map.md))**: the top of `TaskSidebar` is a **project switcher**: the live projects of `projects_list`, the selected one highlighted, a click selects it (the task list, `TierUpgradeNotice` of P2-10b and the create-task form follow the selection; the selection is kept in `localStorage` as a UI preference and falls back to the first live project). Next to it a **"+" button opens `AddProjectForm`** in a dialog at any time (not only when there is no project); after registration the new project is selected. A "Manage projects" link opens Settings → **Projects**, a section this packet adds to P3-11's `SettingsView` (`SETTINGS_SECTIONS` gains `'projects'`) rendering P2-9b's `ProjectList` (remove, and P2-10b's "Change tier" once that merges) and an "Add project" button. `DesktopWorkspace` keeps every entry point of the main-branch shell: the Settings button (sidebar footer, enabled, opens `SettingsView`), the environment button (`EnvironmentPanel`), the language button (`LanguageSettingsPanel`), the inbox bell (`MonitorInbox`, P8-2) and the Inspector toggle. **Bell before P8-2 (review round 4)**: in desktop mode `MonitorInbox` gets `items={[]}` (never `demoMonitorItems`), the bell shows no count and the inbox says "No notifications yet"; P8-2 later feeds it from `attention_list`. Whichever of P8-2 and P8-5a merges second keeps the other's bell wiring (`attention_list`, `InboxBadge` on the bell). The header's session-search button (`header.switchSessions`, `App.tsx` 289, opens the demo `SessionSwitcher`) is rendered in the preview only.
- **Create task (P8-5a)**: "New task" opens `CreateTaskForm`: project (live projects only; none → link to "Add project", P2-9b), agent (configured adapters; each shows its last connection test result from P3-11 or "not tested"; an untested or failing adapter can still be chosen after a warning), objective (1..=20,000 chars, counter), "Create" → `taskCreate` (P8-3a `task_create`; T01 by `user`). The new task is selected; it appears under Queued / Running as the scheduler moves it.
- **Inspector bound to the task (P8-5a)**: `Inspector` receives `taskId` of the selected task; `ChangesView` (line 166), `ApprovalsView` (line 298, today `taskId={undefined}`) and the Checks tab (P6-2) get it; `TaskActions` and `InterruptedTaskNotice` (P8-3a; P8-3c adds "Complete without PR" to `TaskActions`) are rendered in the task header. The Acceptance tab is P8-5a's (next bullet); the Findings tab is P8-5c's. Every prop of every component this packet mounts, and its source, is in [ui-mount-map.md](ui-mount-map.md) §1.
- **Acceptance tab (P8-5a; split off to P8-5c on 2026-12-10, moved back on 2026-12-15)**: `AcceptanceChecklist` (P6-3) in an Inspector "Acceptance" tab. **Data (review round 4 B1)**: `taskId` = the selected task; `checklist` = `TaskView.acceptance` (P8-3a §4; the task's `tasks.acceptance_json`, `null` → `undefined`); `canDefine` = `TaskView.state` is `queued`, `preparing` or `running` (the backend checks again, `acceptance_wrong_state`); `configuredChecks` is **not passed** in alpha (no prerequisite of P8-5a lists a project's check names; an unknown check name is refused by `acceptance_define` with `acceptance_unknown_check`, shown by code); `onChanged` = refetch `tasks_list`.
- **Review → PR → CI exits (P8-5c; review round 2 B2, moved from P8-5a on 2026-12-10)**: the "Needs you" cases `mergeable` review and CI green need their buttons on screen. When the selected task is in `review`, the Inspector opens the Findings tab (`FindingsPanel`, P8-3b; its "Proceed to PR / Accept without PR / Send back" buttons are P8-3b's); this also happens when the Inspector was closed: selecting a task in `review`, or the selected task entering `review`, opens the Inspector on Findings, and the task header shows "Review results", which does the same after the user closed it (review round 4); when it is in `pr` or `ci`, `PrPhasePanel` (P8-4: push, create PR, blockers, CI status, "Accept", "Send back", "Give up") is rendered between the task header and the main pane, with the selected `taskId`. Both components are used unchanged. Before P8-5c merges (the core preview), a task in `review` shows only P8-3c's "Complete without PR", "Pause" and "Cancel task" in `TaskActions`.
- **Done → run checks (P8-5b PR 1)**: in `running` (implementation session idle), the header shows **"Done — run checks"**. If the Changes summary (P7-1) says the worktree is dirty, `CommitDialog` opens first; otherwise `taskDone(task, null)` directly (P8-3a `implementation_done`: T13 by `user` → `verifying` → checks run automatically).
- **Commit dialog (P8-5b PR 1)**: shows the changed files (P7-1 summary, as text) and a message field the user fills in; **only "Commit and run checks" commits**, with exactly the text in the field (empty → refused). The commit is P8-3a's `implementation_done` → P7-2a `commit_all`, which does not go through `execute_guarded` (a local operation; README "Core preview slice").
- **Agent draft (P8-5b PR 2)**: the dialog gains **"Ask the agent for a draft"** → `task_commit_draft(task)` → `TaskService::draft_commit_message`, which sends the implementation session a fixed prompt (origin `orchestrator`) asking for a message only between `COMMIT-MESSAGE <nonce>` and `END <nonce>` lines and for no file changes; the draft is parsed from that turn's agent text (P8-6a's transcript reader) and returned as text: subject ≤ 72 chars, body ≤ 2,000 chars, otherwise `draft_unparseable`. The draft only fills the field; the commit is still the user's "Commit and run checks". If the worktree changed during the draft turn (the agent edited files anyway), the dialog reloads the file list and says so before the user can commit.
- **Re-run checks (P8-5b PR 1)**: in `verifying` with `errored` / `cancelled` / `failed` results or the "no check runnable" block, the header's "Re-run checks" and `ChecksPanel`'s "Run again" both call the existing `checks_run`, which since P8-3a a2-1 (#191, plan B) goes through `TaskService::rerun_checks`. There is **no** `task_rerun_checks` command: `checks_run` is the only re-run path for a task in desktop mode, so every re-run goes through the phase decision of P8-3a (one run per task, T23 written only by that run). **Checks tab with no rows (P8-5b scope)**: in `verifying` with no check row at all (no check runnable here, or `checks.json` unusable), `ChecksPanel` shows the reason ("no check runs on this platform" / `checks_config_invalid`) and a link to Settings → Checks, instead of the bare empty text. "Done" lives in the P8-5b header and `CommitDialog` (above), not in P8-3a a3-2's `TaskActions`.

Non-goals: an issue picker in the form (P8-3a's `task_create` accepts an issue; the UI is V1); editing a task after creation; multiple agents per task; drag-and-drop; desktop notifications; the transcript and composer (P8-6b); the content of the findings and PR / CI panels (P8-3b, P8-4; P8-5c only places them); automatic commit message without the user's confirmation.

## 2. Prerequisites and parallel work

- P8-5a prerequisites: P8-3a (`tasks_list`, `task_create`, `TaskActions`, `InterruptedTaskNotice`), P2-9b (`projects_list`, `AddProjectForm`, `ProjectList`), P3-11 (`adapterTest` reports, `src/ipc/adapters.ts`, `SettingsView`), P6-3 (`AcceptanceChecklist`), P8-6a (`useStoreChanges`; PR 1 of P8-6a is enough).
- P8-5b prerequisites: P8-5a, P7-1b (Changes tab and summary), P6-2 (Checks tab), P8-6a (transcript reader for the draft turn; PR 2 only). PR 1 needs only P8-3a's `implementation_done` and `rerun_checks` (P8-3a sub-PR a2-1, after #169) and P8-5a, not P8-6a.
- P8-5c prerequisites: P8-5a, P8-3b (`FindingsPanel`), P8-4 (`PrPhasePanel`).
- Parallel: P3-12. P8-6b, P9-3, P8-5b, P8-5c and P2-10b all edit files of P8-5a after it: adjacent-line conflicts only; the later PR rebases.
- Overlap with open PRs: #147 (P6-2) creates the Checks tab that P8-5a binds; P8-5a starts after #147 is merged.
- Dependants: P8-6b, P9-3, P8-7, P9-2b (P8-5b and P8-5c), P2-10b.

## 3. Files

P8-5a new:

- `src/lib/groupTasks.ts`, `src/lib/groupTasks.test.ts` (`groupTasks`, `TaskGroup`)
- `src/components/TaskSidebar.tsx`, `src/components/TaskSidebar.test.tsx`
- `src/components/CreateTaskForm.tsx`, `src/components/CreateTaskForm.test.tsx` (PR 2)
- `src/DesktopApp.tsx` (`DesktopApp`, `DesktopWorkspace`, `DesktopInspector`: the desktop shell), `src/App.desktop.test.tsx`, `src/App.desktop.real.test.tsx` (App tests in Tauri mode; the second one mounts the real `ApprovalsView`, `ChangesView` and `AcceptanceChecklist`)
- `src/components/AddProjectDialog.tsx` (`AddProjectForm` in a modal), `src/components/ProjectsSettings.tsx` (Settings → Projects)

The desktop shell file, its two test files and the dialog / section files are an exception to CONVENTIONS §0 rule 2 that the coordinator approved in the review of #199 (2026-12-15): they keep `src/App.tsx` small and leave the browser preview untouched.

P8-5a modified: `src/App.tsx` (the default export dispatches on `isTauri()` to `DesktopApp` or the unchanged demo shell `PreviewApp`; the desktop branches of the demo shell are removed; lines 79 and 111, the disabled "Add project" and Settings buttons of the demo sidebar, stay as they are in the preview only), `src/App.test.tsx` (the preview keeps every monitor-panel text), `src/components/SettingsView.tsx` and `src/components/SettingsView.test.tsx` (created by P3-11; the Projects section), `src/components/MonitorInbox.tsx` (optional `live` prop: no preview wording, empty text `monitor.liveEmpty`; the bell is fed `items={[]}` until P8-2), `src/i18n/messages.ts`, `src/styles.css`. Uses (not modified): `src/components/ProjectList.tsx` and `src/components/AddProjectForm.tsx` (created by P2-9b), `src/components/EnvironmentPanel.tsx`, `src/components/LanguageSettingsPanel.tsx`, `src/components/AcceptanceChecklist.tsx` (main, P6-3). Uses (not modified): `src/ipc/tasks.ts` (created by P8-3a), `src/ipc/projects.ts` (created by P2-9b), `src/ipc/adapters.ts` (created by P3-11; `lastAdapterReports()` for the agent picker), `src/hooks/useStoreChanges.ts` (created by P8-6a).

P8-5b new (PR 1):

- `src/components/CommitDialog.tsx`, `src/components/CommitDialog.test.tsx` (message field and the commit; no draft button yet)
- `src/components/TaskDoneActions.tsx`, `src/components/TaskDoneActions.test.tsx` (the header buttons "Done — run checks" and "Re-run checks", split out of the shell so `DesktopApp.tsx` stays small; added in review round 1 of #206)

P8-5b modified (PR 1): `src/DesktopApp.tsx` (not `src/App.tsx`: the desktop shell of P8-5a lives there; it mounts `TaskDoneActions` and `CommitDialog` and owns the commit dialog's in-flight, `inert` and generation state), `src/App.desktop.test.tsx`, `src/components/TaskActions.tsx` (`run` gains an optional `describe` callback for a more specific error text; nothing else changes), `src/i18n/messages.ts`, `src/components/ChecksPanel.tsx` and `src/components/ChecksPanel.test.tsx` (created by P6-2, a prerequisite; "Run again" keeps calling `checks_run`, which a2-1 routes through `rerun_checks`; the no-rows reason of §1). No new IPC command in PR 1.

P8-5b new (PR 2):

- `crates/agentdock-orchestrator/src/tasks/commit_draft.rs` (`draft_commit_message`, the pure parser `parse_commit_draft`), `crates/agentdock-orchestrator/tests/commit_draft.rs`

P8-5b modified (PR 2): `crates/agentdock-orchestrator/src/tasks/mod.rs` (`pub mod commit_draft;`, `TaskService::draft_commit_message`), `crates/agentdock-orchestrator/src/tasks/prompts.rs` (created by P8-3a, a prerequisite of P8-5a; the commit-draft prompt template), `src-tauri/src/commands/tasks.rs` (created by P8-3a; `task_commit_draft`, codes `draft_unparseable`, `draft_busy`), `src-tauri/tests/fixtures/ipc/task_view.json` (created by P8-3a; `error_codes`), `src/ipc/tasks.ts` (created by P8-3a; `taskCommitDraft` and `TASK_ERROR_CODES`), ripple for the two new codes (CONVENTIONS §0 rule 6): `rg -n "TaskError::|TASK_ERROR_CODES|error_codes" crates src-tauri src` (known: the three files just named; `npm run typecheck` is part of the acceptance), the registration of `task_commit_draft` (CONVENTIONS §0 rule 8): `src-tauri/src/lib.rs`, `src-tauri/build.rs`, `src-tauri/capabilities/default.json` (`allow-task-commit-draft`), `src-tauri/tests/command_registration.rs`; PR 1's `CommitDialog` component and its test (the draft button), `src/i18n/messages.ts`.

P8-5c modified: P8-5a's `DesktopApp.tsx` (`DesktopInspector` gains the Findings tab if P8-3b has not added it, and opens Findings by default in `review` (both added by P8-3b PR 3b, 2026-12-23: left for P8-5c are "Review results", `PrPhasePanel`, the grouping rule and the "Proceed to PR" button of `FindingsPanel`); the "Review results" header button; `PrPhasePanel` placement between the task header and the main pane), P8-5a's `App.desktop.test.tsx`, `src/i18n/messages.ts`, and P8-5a's `groupTasks` module and its test (the core preview rule for `review` is removed, §1). Uses (not modified): `src/components/FindingsPanel.tsx` (created by P8-3b), `src/components/PrPhasePanel.tsx` (created by P8-4), `src/ipc/tasks.ts` (created by P8-3a).

Crate deps used: agentdock-orchestrator: agentdock-core, agentdock-store, rand, serde, thiserror, tokio; src-tauri: agentdock-orchestrator, serde, tauri

## 4. Public types and signatures

```ts
// src/lib/groupTasks.ts (P8-5a)
import { type TaskView } from '../ipc/tasks';        // reuse of P8-3a's TaskView
export const TASK_GROUPS = ['needs_you', 'running', 'queued', 'done'] as const;   // UI-only grouping, not IPC
export type TaskGroup = typeof TASK_GROUPS[number];
export function groupTasks(views: TaskView[], openedFailed: ReadonlySet<string>): Record<TaskGroup, TaskView[]>;

// src/components/TaskSidebar.tsx (P8-5a); data from DesktopWorkspace (projects_list, tasks_list)
export function TaskSidebar(props: { projects: ProjectView[]; selectedProjectId: string | null; tasks: TaskView[];
  selectedTaskId: string | null; openedFailed: ReadonlySet<string>; onSelectProject: (id: string) => void;
  onSelectTask: (id: string) => void; onAddProject: () => void; onManageProjects: () => void;
  onNewTask: () => void; onOpenSettings: () => void }): JSX.Element;
// src/components/CreateTaskForm.tsx (P8-5a); projects from projects_list, adapters from adapters_list,
// test results from lastAdapterReports() (P3-11); onCreated receives the new task id (selected by the caller)
export function CreateTaskForm(props: { projects: ProjectView[]; initialProjectId?: string; initialAdapterId?: string;
  onCreated: (taskId: string, projectId: string) => void; onAddProject: () => void; onCancel?: () => void;
  addProjectOpen?: boolean; onBusyChange?: (busy: boolean) => void }): JSX.Element;
// P8-5a: the shell opens it only through one function that refuses while a dialog is open or a request runs
// (onBusyChange), makes the rest of the shell `inert` while it is open, and ignores close requests while busy.
```

`ProjectView` is P2-9b's type from `src/ipc/projects.ts`, `TaskView` P8-3a's from `src/ipc/tasks.ts` (both reused, not redefined).

```rust
// crates/agentdock-orchestrator/src/tasks/commit_draft.rs (P8-5b PR 2)
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CommitDraft { pub subject: String, pub body: Option<String> }
/// Pure. `text` = the agent text of the draft turn; exactly one block between the nonce lines, else None.
pub fn parse_commit_draft(text: &str, nonce: &str) -> Option<CommitDraft>;
// TaskService gains (adds a method to P8-3a's TaskService):
//   pub async fn draft_commit_message(&self, task: &TaskId) -> Result<CommitDraft, TaskError>;
//   errors: TaskError::Transition("draft_busy") when a turn is running, ("draft_unparseable") when parsing fails
```

```ts
// src/ipc/tasks.ts gains (P8-5b; extends P8-3a's module)
export async function taskRerunChecks(taskId: string): Promise<void>;                                          // PR 1
export async function taskCommitDraft(taskId: string): Promise<{ subject: string; body: string | null }>;     // PR 2
```

## 5. Implementation steps

### P8-5a

1. Write the §6 tests.
2. `groupTasks` exactly as §1; a table test over every value of `TASK_STATES` × a set of `ATTENTION_REASONS` values (taken from the arrays, never typed in the test).
3. `App.tsx` dispatches to `DesktopApp` (`src/DesktopApp.tsx`, Tauri) or the existing preview (non-Tauri). `DesktopWorkspace` (in `DesktopApp.tsx`) loads projects and tasks, keeps the selected project and task, refetches on `useStoreChanges().version`, and renders the top bar (environment, language, inbox bell, Inspector toggle), `TaskSidebar` (project switcher with "+" → `AddProjectForm` dialog and "Manage projects" → Settings → Projects; the groups; "New task"; the Settings button in the footer → `SettingsView`), the task header (`TaskActions`, `InterruptedTaskNotice`), the main pane placeholder that P8-6b fills, and `Inspector taskId={selected}` (tabs Changes, Checks and Acceptance; P8-5c adds Findings; approvals are not an Inspector tab: `ApprovalsView taskId={selected}` stays in the main pane where line 298 puts it, and P8-6b moves that single placement into its `ApprovalDock`). Leave the slot between the task header and the main pane empty for P8-5c's `PrPhasePanel`.
4. `CreateTaskForm` as §1; errors by `TASK_ERROR_CODES` with messages.
5. Empty states: no project → "Add a project to start" with `AddProjectForm`; no task → "Create your first task".
6. `SettingsView` Projects section: `ProjectList` of all live projects and an "Add project" button (same dialog); after a removal the switcher drops the project and selects another one (or the empty state).

### P8-5b PR 1 (manual commit, Done, Re-run checks)

**Known gap (review round 1 of #206)**: the "Open Settings" link of the empty Checks tab opens `SettingsView` on its first section, because P6-4's Settings → Checks (`CheckSettings`) is not merged and `SETTINGS_SECTIONS` has no `checks`. P6-4 must add the section and change the link to `openSettings('checks')` with a test; until then the link text says "Open Settings", not "Settings → Checks".

1. Write the PR 1 tests of §6.
2. `CommitDialog` (props `{ taskId, onClose, onCommitted }`; it loads `changes_summary(taskId)` itself; `onCommitted` → refetch `tasks_list`) as §1, without the draft button; "Commit and run checks" → `taskDone(task, message)`; errors shown by code (`TASK_ERROR_CODES`).
3. Header button "Done — run checks" (→ `task_done`) and "Re-run checks" (→ `checks_run`, which a2-1 routes through `rerun_checks`) per §1; `ChecksPanel` shows the reason when `verifying` has no check rows. No `task_rerun_checks` command.

### P8-5b PR 2 (agent draft)

1. Write the PR 2 tests of §6.
2. `draft_commit_message(task, locale)`: under the task lock check `running` and the implementation session idle (else `draft_busy`); nonce 16 hex chars (`rand`, as P8-3b); release the lock; send the template prompt (origin `orchestrator`), which asks for the draft in the UI language passed by the command (`zh-TW` or `en-US`, from `uiLocale`; `docs/architecture/language-policy.md`) and is not translated by AgentDock; wait for the turn's end (2 min timeout → `draft_unparseable`); read the turn's agent text with P8-6a's transcript reader; `parse_commit_draft`; redact (P2-7).
3. `CommitDialog` gains "Ask the agent for a draft" → `taskCommitDraft`; the draft fills the field only (§1).

### P8-5c

1. Write the §6 tests. They replace two P8-5a tests: the App test `review_task_core_preview` (Inspector with exactly Changes, Checks and Acceptance) gives way to the four-tab and `FindingsPanel` assertions below, and `groupTasks.test.ts`'s `review_is_needs_you_before_p8_5c` gives way to the attention-based grouping of `review` (§1 "Core preview rule" is removed from `groupTasks`).
2. `DesktopInspector` gains the Findings tab (`FindingsPanel taskId={selected} onChanged={refetch}`); Findings is selected when the task enters `review`, opening the Inspector if it is closed; the task header gets "Review results".
3. `PrPhasePanel taskId={selected} onChanged={refetch}` in the slot P8-5a left between the task header and the main pane, rendered only in `pr` or `ci`.

## 6. Tests to write first

P8-5a — `src/lib/groupTasks.test.ts`: every `TASK_STATES` value lands in exactly one group; `awaiting_approval` and every `interrupted` → `needs_you`; `running` with `phase_decision_pending` → `needs_you`; `running` without attention → `running`; `failed` → `needs_you` until in `openedFailed`, then `done`; `review_is_needs_you_before_p8_5c` (`review` with no attention and with every `ATTENTION_REASONS` value, including `running_in_background` → `needs_you`; P8-5c replaces this test with the attention-based expectation). `TaskSidebar.test.tsx`: groups in fixed order with counts; titles rendered as text. `CreateTaskForm.test.tsx`: create disabled with an empty objective or no project; an adapter with a failed test shows the warning but can be chosen; submit sends `{ projectId, adapterId, objective }` exactly once. An `App` test: in Tauri mode (mocked `isTauri`), none of the demo project names appear; `ApprovalsView` and `ChangesView` receive the selected `taskId`; `review_task_core_preview` (a selected task in `review`: `TaskActions` is rendered for it — its "Complete without PR" is P8-3c's, tested there — and the Inspector has exactly three tabs, Changes, Checks and Acceptance; no `FindingsPanel` or `PrPhasePanel`). The Inspector Acceptance tab receives the selected `taskId` (review round 3); a task whose `TaskView.acceptance` has two items passes both to the tab, `canDefine` is true for `running` and false for `verifying`, and `configuredChecks` is not passed. Notification panel (review round 1 of #199): with `live`, `MonitorInbox` shows none of the preview texts and says `monitor.liveEmpty`; without it the preview is unchanged. Projects and entry points (review round 3): with two projects the switcher lists both and selecting the second shows only its tasks and passes its id to `CreateTaskForm`; with one project already registered the "+" button still opens `AddProjectForm`, and a successful registration selects the new project; "Manage projects" opens `SettingsView` on the Projects section with `ProjectList`; the Settings button is enabled (not `disabled`) in Tauri mode and opens `SettingsView`; the environment button, language button and bell are present in `DesktopWorkspace`. Review round 4: in Tauri mode the bell has no count and its inbox lists none of the demo monitor items, and the session-search button is absent; when P8-2 merged before this packet, `InboxBadge` is still rendered on the bell and the inbox is fed by `attention_list` (the test is written against whichever is on main when this PR opens).

P8-5b PR 1 — `ChecksPanel.test.tsx` (P8-5b addition): in `verifying`, "Run again" calls `checks_run` with the task id (never a `task_rerun_checks`, which does not exist); in `verifying` with no check rows the reason and the link to Settings → Checks are shown. `CommitDialog.test.tsx`: "Commit and run checks" sends exactly the field's text; an empty field disables it; no draft button exists and no `task_commit_draft` is invoked. An `App` test: "Done — run checks" on a clean worktree calls `task_done` with no message; on a dirty one it opens `CommitDialog` first.

P8-5b PR 2 — `crates/agentdock-orchestrator/tests/commit_draft.rs` and unit tests: `parse_commit_draft` table (one block → draft; two blocks, wrong nonce, subject > 72 chars, missing end line → `None`); `draft_never_commits` (mock `scripted` replies with a valid block → draft returned; `git status` unchanged, no commit, no `task.state_changed`); `draft_busy_while_turn_runs`. `CommitDialog.test.tsx`: the draft only fills the field; a changed file list after the draft shows the notice. `command_registration.rs` gains `task_commit_draft`.

P8-5c — `App` tests: a task in `review` shows `FindingsPanel` with that `taskId`; a task in `pr` and one in `ci` show `PrPhasePanel` with that `taskId`; a task in `running` shows neither panel; with the Inspector closed, selecting a task in `review` opens it on `FindingsPanel`, and "Review results" reopens it after it is closed (review round 4).

## 7. Acceptance commands and expected results

```bash
npm run typecheck && npm test && npm run build                   # P8-5a, P8-5b and P8-5c UI tests pass
cargo test -p agentdock-orchestrator --test commit_draft          # P8-5b PR 2
cargo test -p agentdock-desktop --test command_registration       # P8-5b: task_commit_draft (PR 2)
cargo clippy --workspace --all-targets -- -D warnings
```

Manual (owner, P9-2b steps 6, 8 and 9): create a task from the form, see it move Queued → Running → Needs you; press "Done — run checks", type a message (after PR 2: ask for a draft and edit it), commit, and see the checks run; after P8-5c, in `review` the Findings tab opens by itself and in `pr` / `ci` the PR panel is shown.

## 8. Spec references and porting sources

- P8-3 §1 (create, implementation done, verify), §4 (`TaskView`), §5 step 10–11 (UI exits), P8-3b step 6 (`FindingsPanel`), P8-3c ("Complete without PR"); P8-4 step 5 (`PrPhasePanel`); README "Core preview slice" (the 2026-12-10 split); P8-2 §1 (attention sections and acknowledgement); `docs/ux/states-and-indicators.md`; `docs/architecture/language-policy.md` (draft language).
- Antigravity (Google, closed source; `docs/sources.md`): the agent manager's inbox grouped by what needs the user — interaction pattern only.
- No porting source.

## 9. Dependencies

None new (`rand` is added to the orchestrator by P8-3b; if P8-5b PR 2 merges first it adds it under CONVENTIONS §0 rule 2 (b), and says so in the PR).

## 10. Model tier

P8-5a: standard model implements, strong model reviews (no demo leak, correct task binding). P8-5b: standard model implements, strong model reviews (only the user's text is committed; in PR 2 agent text never commits). P8-5c: standard model implements, strong model reviews (every review / PR / CI exit reachable for the selected task).

## 11. Common mistakes and pitfalls

- Leaving a demo array reachable in Tauri mode (it looks like real data).
- Grouping by hard-coded state strings instead of the mirrored arrays.
- Committing the agent's draft without the user's click, or with text other than the field's.
- Sending the draft prompt while a turn runs.
- Passing `taskId` to some inspector tabs and not others; leaving `FindingsPanel` or `PrPhasePanel` unmounted once P8-5c is due, so a `mergeable` review or a green CI has no button.
- Waiting for P8-3b or P8-4 before P8-5a: since 2026-12-10 P8-5a does not use them; the review exit of the core preview is P8-3c's "Complete without PR".
- Adding the agent draft to P8-5b PR 1, or letting any path fill and submit the message without the user's click.
- Offering "Add project" only in the empty state, or dropping an entry point of the old shell (Settings, environment, language, bell): the user could no longer add a second project or reach the settings. Check every row of [ui-mount-map.md](ui-mount-map.md) whose mounting packet is P8-5a or P8-5c.

## 12. Reviewer checklist

- [ ] In Tauri mode, is every visible item from IPC?
- [ ] Does each task land in exactly one group, and does every "needs you" case have an exit in the task view (P8-3 §5 step 11; in `review` before P8-5c: P8-3c's "Complete without PR", Pause, Cancel)?
- [ ] P8-5b PR 1: is the committed message exactly the user's text, with no draft path? PR 2: is the draft only a draft (no commit, no transition)?
- [ ] Do Changes, Checks and Acceptance receive the selected task id (P8-5a), and after P8-5c are `FindingsPanel` (review) and `PrPhasePanel` (pr / ci) reachable for the selected task?
- [ ] Can the user switch projects, add a project when one exists, open Settings → Projects (`ProjectList`) and Settings at all from the main screen?
- [ ] Is every row of `ui-mount-map.md` with mounting packet P8-5a (or P8-5c for that sub-PR) done?
