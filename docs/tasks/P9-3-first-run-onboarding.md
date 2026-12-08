# P9-3: First-run onboarding (environment check → agent setup → add a project → first task)

> **繁中摘要**：第一次開啟 App（或還沒有專案、agent 或 task 時）顯示四步驟引導：(1) 環境檢查：直接用 P5-4 的 `environment_report` 與既有的 `EnvironmentPanel`，有 `blocking` 項目時說明怎麼處理（AgentDock 不安裝任何東西）；(2) agent 設定：嵌入 P3-11 的 `AdapterSettings`，至少一個 adapter 連線測試到 `done` 才算完成（未登入時照 P3-11 的提示到 agent 自己的終端機登入）；(3) 加入專案：嵌入 P2-9b 的 `AddProjectForm`，可選擇接著用 P6-4 設定 checks；(4) 建立第一個 task：嵌入 P8-5a 的 `CreateTaskForm`。每一步是否完成都從真實資料推導（環境報告、adapter 測試結果、`projects_list`、`tasks_list`），不另外存一份「引導進度」；使用者可以「先略過」（只記在前端 `localStorage`，不影響後端）。引導不會替使用者做任何有副作用的事（不建立 task、不改設定），每一步都要使用者自己按。模型等級：一般模型。

Issues: #2, #51 | Gate (#51): G1 (a new user can reach a first task) | Model tier: **S**

Size (CONVENTIONS §0 rule 5): about 300 changed lines (pure step logic ~60, `Onboarding` ~150, tests ~90), one PR.

Line numbers refer to main `30ea8a1` (2026-12-08).

Review round 2 (2026-12-09): step 2 no longer depends only on a test in the current run (the guide covered the main pane after every restart), and the project step names the GitHub CLI sign-in that the PR and CI phases need (AgentDock has no `gh` probe in alpha; README "Not yet covered").

## 1. Goal and non-goals

Goals:

- `Onboarding` panel shown in the main pane when, after startup is `ready` (P3-7; after P1-4's `legacy_data` choice if any), any step below is not done and the user has not chosen "Skip for now" in this profile.
- Steps, each done-state derived from data (no new backend state):
  1. **Environment**: `environment_report` (P5-4, `src-tauri/src/commands/environment.rs` line 19) has no `blocking` item. Rendered with the existing `EnvironmentPanel`; "Check again" re-runs it. A blocking item shows its P5-4 text; nothing is installed.
  2. **Agent**: `adapters_list` has at least one adapter, **and** either at least one report in P3-11's `lastAdapterReports()` reached `done` (written by every `adapterTest`, also one started in Settings → Agents; the embedded `AdapterSettings` passes `onReport` so the step updates at once) or `tasks_list` is non-empty (an adapter already ran a task, so after a restart the step stays done without a new test). Rendered with `AdapterSettings`; a report with `auth_required` shows P3-11's sign-in hint.
  3. **Project**: `projects_list` (P2-9b) is non-empty. Rendered with `AddProjectForm`; below it a fixed text (en + zh-TW, no probe, not a done-condition): "Creating a pull request later needs the GitHub CLI signed in: run `gh auth login` in a terminal."; after success an optional "Set up checks" link opens Settings → Checks (`SettingsView initialSection='checks'`, P3-11; `CheckSettings initialProjectId={the new project}`, P6-4) for that project (skippable; P8-3 blocks verification without a runnable check and says so later, README open question 25).
  4. **First task**: `tasks_list` is non-empty. Rendered with P8-5a's `CreateTaskForm` (`projects` from `projects_list`, `initialProjectId` = the project of step 3, `initialAdapterId` = the adapter of the last `done` report of step 2, `onCreated` selects the task in the workspace).
- A step can be opened in any order; the next undone step is highlighted. When all four are done the panel disappears for good (the derived state stays done as long as data exists).
- "Skip for now" stores `agentdock.onboarding.skipped = true` in `localStorage` (UI preference only); a "Show setup guide" button in P3-11's `SettingsView` (below the sections) clears it and closes Settings ([ui-mount-map.md](ui-mount-map.md)).

Non-goals: installing Git, Node or agents; signing in to agents; creating a sample repository; telemetry; storing onboarding progress in the backend.

## 2. Prerequisites and parallel work

- Prerequisites: P5-4 (`environment_report`, `EnvironmentPanel`), P3-11 (`AdapterSettings`, `adapterTest`, `SettingsView`), P2-9b (`AddProjectForm`, `projects_list`), P6-4 (`CheckSettings` behind the "Set up checks" link; review round 2), P8-5a (`CreateTaskForm`, the desktop workspace).
- Parallel: P8-5b, P8-6b (all three edit `src/App.tsx` after P8-5a; adjacent-line conflicts only).
- Dependant: P9-2b (the walkthrough starts with this guide on a clean account).

## 3. Files

New:

- `src/components/Onboarding.tsx`, `src/components/Onboarding.test.tsx`
- `src/lib/onboardingSteps.ts`, `src/lib/onboardingSteps.test.ts` (`onboardingSteps`, pure)

Modified: `src/App.tsx` (render `Onboarding` in the desktop workspace when not done and not skipped), `src/components/SettingsView.tsx` (created by P3-11; the "Show setup guide" button), `src/i18n/messages.ts`, `src/styles.css`.

Uses (not modified): `src/components/EnvironmentPanel.tsx`, `src/ipc/environment.ts` (P5-4); `src/components/AdapterSettings.tsx`, `src/ipc/adapters.ts` (created by P3-11); `src/components/AddProjectForm.tsx`, `src/ipc/projects.ts` (created by P2-9b); `src/components/CheckSettings.tsx` (created by P6-4, reached through the "Set up checks" link); `src/components/CreateTaskForm.tsx` (created by P8-5a).

No Rust crate changes (frontend only), so there is no `Crate deps used` line.

## 4. Public types and signatures

```ts
// src/lib/onboardingSteps.ts
export const ONBOARDING_STEPS = ['environment', 'agent', 'project', 'first_task'] as const;   // UI-only, not IPC
export type OnboardingStep = typeof ONBOARDING_STEPS[number];
export interface OnboardingInputs { blockingEnvItems: number; adapters: number; adaptersTestedOk: number; projects: number; tasks: number }
export function onboardingSteps(i: OnboardingInputs): Record<OnboardingStep, boolean>;   // true = done
export function nextStep(done: Record<OnboardingStep, boolean>): OnboardingStep | null;
```

## 5. Implementation steps

1. Write the §6 tests.
2. `onboardingSteps` / `nextStep` (pure).
3. `Onboarding`: loads the four inputs (environment report once, adapters, projects, tasks; refetch on `useStoreChanges` and after each embedded form's success callback), renders a step list with done marks as text ("Done" / "To do") and the selected step's embedded component.
4. `App.tsx` wiring and the "Show setup guide" button in `SettingsView`.

## 6. Tests to write first

`src/lib/onboardingSteps.test.ts`: all zero → nothing done, next `environment`; blocking 0 and no adapters → next `agent`; an adapter without a successful test is not done; all done → `nextStep` `null`; restart case `{ blockingEnvItems: 0, adapters: 1, adaptersTestedOk: 0, projects: 1, tasks: 1 }` → all done (the guide does not reappear after a restart); `{ adapters: 1, adaptersTestedOk: 0, tasks: 0 }` → `agent` not done. `src/components/Onboarding.test.tsx` (IPC mocked): steps render in order; the embedded forms' success callbacks refresh the inputs; "Skip for now" hides the panel and writes the `localStorage` key; no IPC call with a side effect (`project_register`, `task_create`, `adapters_save`) happens without a click inside the embedded form; "Show setup guide" in `SettingsView` clears the key and the panel returns; "Set up checks" opens `SettingsView` on the Checks section with the new project preselected; after the embedded `AdapterSettings` reports a test at stage `done` (its `onReport`), step 2 shows "Done" without a reload (review round 4).

## 7. Acceptance commands and expected results

```bash
npm run typecheck && npm test && npm run build    # onboarding tests pass
```

Manual (owner, P9-2b steps 3–6): on a clean Windows account, the guide appears after the first start and leads to a first task without editing any JSON file.

## 8. Spec references and porting sources

- P5-4 §1 (severities), P3-11 §1, P2-9 §1, P6-4 §1, P8-5 §1; `docs/ux/flows.md` (first-run flow, if present).
- No porting source.

## 9. Dependencies

None new.

## 10. Model tier

Standard model.

## 11. Common mistakes and pitfalls

- Storing "onboarding completed" in the backend (it would disagree with the real data).
- Auto-running a connection test or creating a task for the user.
- Treating `advisory` environment items as blocking.
- Making a done-state depend only on something that resets every run (a test result in memory): the guide would cover the main pane after each restart.
- Running `gh` from the frontend to check the sign-in (no new probe in this packet; the text is static).

## 12. Reviewer checklist

- [ ] Is every done-state derived from real data?
- [ ] Does every side effect need the user's click in the embedded form?
- [ ] Can the user skip and bring the guide back?
