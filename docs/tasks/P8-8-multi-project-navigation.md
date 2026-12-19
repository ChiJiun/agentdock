# P8-8: Multi-project navigation, aligned with Google Antigravity's interaction patterns — project tree, quick switching, cross-project inbox, project page

> **繁中摘要**：多專案切換（P8-8，依擁有者 12-18「UI 設計與界面功能盡量先以對齊 Antigravity 為路線」）：側欄改成專案樹（專案底下依狀態分組的 task、收合時顯示數量、Pinned 與手動排序）、Ctrl+K／Ctrl+Shift+K／Alt+↑↓ 快速切換、側欄的跨專案「需要你」Inbox 模式、專案頁；每個 PR 附 Antigravity 官方來源，只對齊互動模式、版面與功能，不複製 Google／Antigravity 的品牌、圖示、配色、素材或程式碼；有意不同處（核准較嚴、無核准快捷鍵、不做雲端 Remote Agents、只走 ACP 等）列在 §1「Deviations from Antigravity」，未查證的 Antigravity 細節列在 §11「Unverified」、不當規格。擁有者兩段需求原文已逐字引用於 §1。擁有者 2026-12-18 定案（全部照建議）：OQ-11 三個解讀都確認；OQ-12 A 保留「Deviations from Antigravity」草稿第 1–14 列的偏離；第 15 列（review 中的 task 一律在「需要你」群組，alpha.2 不對齊「子 agent 執行時父對話仍顯示 working」）是第 1 輪 review 後新增，擁有者 2026-12-19 核可「alpha.2 先接受」；OQ-8 排程：alpha.2 做 C1、C2a、C2b、C3（P8-8a），C4、C5（P8-8b）在 V1。本包共 6 個 PR（C1、C2a、C2b、C3、C4、C5），分成 P8-8a（C1、C2a、C2b、C3，`v0.1.0-alpha.2`）與 P8-8b（C4、C5，V1）。

Issues: #51, new issue to open: "Multi-project navigation" | Gate (#51): none (UI and one backend field) | Model tier: **C1: S/R; C2a, C2b, C4, C5: S; C3: S with a strong review of focus and keyboard rules**

Status: Accepted for implementation 2026-12-18 (docs only so far; nothing here is implemented). Split from the same draft as P2-11 and P3-14; the owner answered OQ-8, OQ-11 and OQ-12 with "全部照建議" (Owner decision 2026-12-18) and accepted deviation row 15 for alpha.2 on 2026-12-19 ("alpha.2 先接受"). Line numbers refer to `origin/main` `ec321a4`. The Antigravity sources were collected on 2026-12-17 against App v2.41.2 (no App installed) and were not re-fetched. Re-run the CONVENTIONS §0 rule 6 searches before implementing.

| Sub-packet | PRs | Release | Needs |
| --- | --- | --- | --- |
| P8-8a | C1 (project on attention items), C2a (project tree, status groups), C2b (Pinned, manual order), C3 (quick switching shortcuts) | `v0.1.0-alpha.2` (Owner decision 2026-12-18, OQ-8) | P8-5a |
| P8-8b | C4 (cross-project Inbox mode), C5 (Project page) | V1 | P8-8a, P8-2, P2-11 |

## 1. Goal and non-goals

Owner direction, 2026-12-18 (verbatim): 「還有我希望UI設計與界面功能盡量先以對齊Antigravity為路線」, together with the earlier request for "UX layout that makes switching between many projects easy" (verbatim in P2-11 §0). This packet therefore uses the **Antigravity 2.x desktop App** (sidebar with Projects, conversations, side panel) as the interaction reference, not the 1.x "Agent Manager" view, which the current App no longer has (research note `compare-research/antigravity-ux.md` §0, owner's local research, not in the repo).

### Owner decision 2026-12-18

| ID | Decision |
| --- | --- |
| OQ-8 | Schedule as drafted: C1, C2a, C2b, C3 in `v0.1.0-alpha.2` (P8-8a); C4 and C5 in V1 (P8-8b). |
| OQ-11 | The owner's two requirement sentences are read as in P2-11 §0 (all three interpretations confirmed). The boundary that "align with Antigravity" means interaction patterns, layout and feature set and **not** its brand, assets, colours or typography is a **coordinator design** (conservative against trademark and trade-dress risk; AGENTS.md itself only bans Claude/Anthropic brand assets); visual style is left to the UX audit and AgentDock's own tokens. The owner can widen it. |
| OQ-12 | **A**: keep rows 1–14 of the table "Deviations from Antigravity" below (the draft's rows: no approve shortcut; P8-8 adds no Turbo-like picker or Remote Agents, and the per-task approval mode is P4-8's, whose `skip_confirmations` is the Turbo-like choice; ACP only, `Ctrl+J` / `Ctrl+/` / `Alt+1…9` kept, no Ctrl+Alt bindings); row 15 (review group: `review` tasks stay in the "needs you" group, and the changelog v2.28.0 state where a parent keeps showing "working" while a child or reviewer runs is not aligned in alpha.2; added after review round 1) accepted by the owner for alpha.2 on 2026-12-19 ("alpha.2 先接受"). Rows 1–4 are safety or architecture limits and stay in every option. |

### Goals

- One ARIA tree sidebar: projects, each with its tasks grouped by status, collapsed counts, Pinned and manual order (C2a, C2b).
- Keyboard switching across projects without leaving the keyboard: Ctrl+K, Ctrl+Shift+K, Alt+↑/↓ (C3), with focus and IME rules.
- A cross-project "Needs you" Inbox mode in the sidebar (C4) and a read-mostly Project page (C5).
- Every behaviour cites the official Antigravity page it aligns with; unverified details are never spec.

### Non-goals

- No Google or Antigravity brand, logo, icon, illustration, colour palette, typography, screenshot, UI copy or code (AGENTS.md).
- No approve or deny shortcut, no new way to loosen approvals, no per-conversation permission picker, no Remote Agents or SSH Host projects, no Antigravity-style orchestration (see the deviation table).
- No archive, Move to Project, Split view, Auto Pin, PR badges or unread filters (Related follow-ups below).
- No worktree removal (#37).
### Alignment boundary and sources

- **Aligned:** interaction patterns, layout (which region holds what), feature set, and keyboard bindings — except where §1 "Deviations from Antigravity" (Deviations) applies.
- **Never copied (AGENTS.md):** Google or Antigravity brand names as product terms, logos, icons, illustrations, colour palette, typography, screenshots, UI copy, or code. AgentDock keeps its own icon set (`lucide-react`, already imported by `TaskSidebar.tsx` line 2), its tokens (`docs/ux/tokens/tokens.css`), and its own zh-TW and en-US wording in `src/i18n/messages.ts` (written for AgentDock, not translated from Antigravity labels). Antigravity label names appear in this packet only to identify the referenced behaviour.
- **Sources:** each behaviour cites the official page recorded in the research note (collected 2026-12-17 against App v2.41.2; no App installed; pages not re-fetched for this revision). "changelog" = https://antigravity.google/docs/changelog ; "cheatsheet" = https://antigravity.google/docs/cheatsheet ; "features" = https://antigravity.google/docs/features .
- **未查證 (unverified) Antigravity details are not spec.** They are listed in §11 "Unverified"; where AgentDock needs a value there, it uses its own existing UX docs.
- AgentDock's UX docs already specify a project tree, a Pinned group, Ctrl+K and an inbox (`docs/ux/accessibility.md` §1–2, `docs/ux/information-architecture.md` §2–4, `docs/ux/flows.md` F2–F3). A P8-8 PR that changes one of these behaviours to match Antigravity edits that UX doc in the same PR.

### Today (`origin/main` `ec321a4`)

- `src/components/TaskSidebar.tsx` 67–80: flat list of project buttons; 81–97: tasks of the **selected project only**, in four fixed groups `needs_you` / `running` / `queued` / `done` (`src/lib/groupTasks.ts` 5, 17–38). No per-project counts, no Pinned, no tree semantics.
- `tasks_list` already returns every task with `project_id` and `attention_reason` (`src/ipc/tasks.ts` 22–31, 57–67); `src/DesktopApp.tsx` 185 filters it by the selected project.
- Ctrl+K exists only in the browser-preview demo shell (`src/App.tsx` 229–240, `SessionSwitcher` with demo data); the desktop shell has no switcher (`docs/tasks/ui-mount-map.md` 64).
- The desktop inbox bell renders `items={[]}` until P8-2 (`src/DesktopApp.tsx` 312; `ui-mount-map.md` 42).
- `AttentionItem` (`crates/agentdock-core/src/attention.rs` 187–195) has `task_id` but no `project_id`.
- Settings → Projects (`src/components/ProjectsSettings.tsx` 8–23, `src/components/ProjectList.tsx` 79–94) has no per-project page.

### Deviations from Antigravity (intentional)

Owner decision 2026-12-18, OQ-12 = A: rows 1–14 (the draft's table) are kept. Row 15 was added after review round 1; the owner accepted it for alpha.2 on 2026-12-19 ("alpha.2 先接受").

| # | Antigravity (source) | AgentDock | Reason |
| --- | --- | --- | --- |
| 1 | Approve / reject a waiting step with `Alt+Enter` / `Alt+Shift+Backspace` (cheatsheet) | No approve or deny shortcut; inbox rows and the switcher never approve | AgentDock's approvals are stricter: `accessibility.md` §1 and `flows.md` F2 forbid approving by a stray keystroke; human-only kinds and Rust policy decide |
| 2 | Permission presets including **Turbo** (no prompts) at global, project and conversation level, picker in the composer (https://antigravity.google/docs/permissions ) | The Project page only displays the approval mode P4-8 owns; no per-conversation picker in P8-8; P4-8 has no global level (a coordinator deviation, README item 43 (c)) | Approval modes and their limits belong to P4-8 and the Rust backend; P8-8 adds no new way to loosen approvals |
| 3 | **Remote Agents** in Google's cloud (default Turbo) and **SSH Host** projects (https://antigravity.google/docs/permissions , https://antigravity.google/docs/projects ) | Not offered; a project is a local Git repository | AgentDock runs external agents locally; no cloud runtime |
| 4 | Antigravity's own agent, model selector and orchestration (`/swarm`, Dynamic Workflows; https://antigravity.google/docs/swarm ) | ACP only: AgentDock shows the sessions it started (implementer, reviewer, second opinion) and what agents report over ACP | No hidden model or tool interception (AGENTS.md); agent-internal sub-agents are invisible unless reported |
| 5 | Conversations outside any project (Home chat, scratch folder), **Move to Project**, drag between projects (features, changelog v2.39.0) | Every task belongs to one project and its worktree; no move | A task's worktree and branch are bound to its repository |
| 6 | One project spanning several folders (https://antigravity.google/docs/projects ) | One repository per project | Worktree and scope rules assume one repo (alpha decision, Antigravity report) |
| 7 | `Ctrl+J` toggles the terminal; `Ctrl+/` opens the model selector; `Ctrl+Shift+/` lists shortcuts (cheatsheet) | `Ctrl+J` next item that needs you; `Ctrl+/` shortcuts dialog (existing) | AgentDock has no terminal panel or model selector; existing contract in `accessibility.md` §1 |
| 8 | `Ctrl+Alt+A` archive, `Ctrl+Alt+O` Overview (cheatsheet) | No Ctrl+Alt bindings | AltGr conflicts on some layouts (`accessibility.md` §1) |
| 9 | Holding Ctrl shows 1–9 quick-switch badges in the sidebar (changelog v2.39.0 fix entry) | `Alt+1…9` opens the n-th pinned item (existing) | The digit binding behind the badges is 未查證 (§11 "Unverified") |
| 10 | Status groups (names not published) | AgentDock's four groups from P8-5 | Group names 未查證 |
| 11 | No per-project counts documented | Counts on collapsed project rows | AgentDock addition for the owner's "easy switching between many projects" |
| 12 | Inbox Mode with Inbox / Resolved and 7-day auto-resolve (media only) | Items leave when their attention clears; no Resolved section, no time-based resolution | Details 未查證; attention is derived from events (P8-1) |
| 13 | No top-bar inbox documented in 2.x | P8-2's top-bar popover stays next to the sidebar Inbox mode | Already specified; reachable while the sidebar is collapsed (`information-architecture.md` §3) |
| 14 | Archive from the sidebar on hover (changelog v2.35.x, v2.28.2) | Not in P8-8 (V2) | Archive semantics (`states-and-indicators.md` §5) are not implemented |
| 15 (owner accepted for alpha.2, 2026-12-19) | A parent conversation keeps showing "working" while a child or reviewer runs | `review` is always in the "needs you" group in alpha.2 (`groupTasks.ts` `BY_STATE.review`); no rule change in C2a | Not changing grouping rules in this packet; revisit with P8-1's attention reasons |

### Related follow-ups (out of scope; one line each)

- Overview panel per task (diff, checks, sessions, PR index): https://antigravity.google/docs/side-panel
- Split Right / Down to show two tasks side by side: features.
- Review comments batched as a chip on the next message: https://antigravity.google/docs/implementation-plan , https://antigravity.google/docs/review-changes
- Walkthrough-style completion summary: https://antigravity.google/docs/walkthrough (README alpha item 13, V1).
- Fork a task into a new worktree: https://antigravity.google/docs/fork
- Sidebar extras: Auto Pin, PR badges, unread / archived filters, Mark All as Read (changelog v2.39.0, v2.26.0, v2.24.0).
- `Ctrl+N` new task and `Ctrl+L` focus Composer in the desktop shell (cheatsheet).
- Home view with a "Needs you" section reusing C4's list (`information-architecture.md` §4).
- System notifications when an agent needs the user: https://antigravity.google/docs/settings

## 2. Prerequisites and parallel work

- P8-8a: P8-5a.
- P8-8b: P8-8a, P8-2, P2-11.
- C1, C2a, C3: none. C2b: C2a. C4: C1, and P8-2 or its reason labels. C5: P2-11 PR 4a, P2-10b PR 1, C2b (row menu entry); the approval-mode row shows "not available" until P4-8 PR 5a.
- C2a rewrites `TaskSidebar.tsx`, which P2-10b PR 2 also edits (tier badge in the project switcher, `TierUpgradeNotice` above "Needs you"): the second to merge rebases and keeps both.
- Sizes: C1 ~250 (mostly the 15 expected fixtures), C2a ~380, C2b ~300, C3 ~350, C4 ~300, C5 ~300. alpha.2 (OQ-8): C1, C2a, C2b, C3; V1: C4, C5. A UX-audit pass before C2a and C4 merge.
- Model tier: C1 standard to implement, strong to review (contract). C2a–C5 standard to implement (UI wiring); C3 strong to review (focus and keyboard rules).

## 3. Files

C2a–C5 list their files below; each PR re-runs the ripple searches of CONVENTIONS rule 6 on the current main before it starts. C1 changes a contract type, so its search and known hits are listed here.

Crate deps used: agentdock-core: serde; agentdock-store: agentdock-core; src-tauri: agentdock-core, serde, tauri

C1 also touches `crates/agentdock-store/src/attention_input.rs` and `TaskFact` in `attention.rs` 126–135 (neither carries `project_id` today) and creates the attention IPC fixture (main has none; name it `src-tauri/tests/fixtures/ipc/attention_items.json`).

- C1 ripple search: `rg -n "AttentionItem|\"attention\"" crates src-tauri src docs/contracts`. Known hits on `ec321a4`: `crates/agentdock-core/src/attention.rs`; `crates/agentdock-store/src/attention_input.rs`; `crates/agentdock-store/tests/attention_fixtures.rs` (compares derived items with `expected.json`); the `attention` arrays of the 15 `docs/contracts/fixtures/*.expected.json`; `docs/contracts/validate_fixtures.py` (`Replay.attention` re-derives the items) and `docs/contracts/generate_fixtures.py`; `docs/contracts/attention.md`; `docs/contracts/schema/agentdock.schema.json` 682–694; `src-tauri/src/commands/attention.rs` and `src-tauri/src/commands/tasks.rs`.
- C1 files: all the hits above, plus `src-tauri/tests/fixtures/ipc/` attention fixture, `src/ipc/contract.ts`, `src/ipc/contract.test.ts`. `project_id` is **required** in the schema (like `task_id`; `AttentionItem` has `additionalProperties: false` and `required: [kind, reason, task_id]`), so the 15 expected fixtures, the Python re-derivation and the Rust derivation all add it in this PR. Reason: one meaning in every layer; an optional field would let the fixtures and the IPC disagree.
- C2a: `src/components/TaskSidebar.tsx` (+ test), `src/lib/groupTasks.ts` (per-project use only, no rule change), new `src/lib/sidebarPrefs.ts` (+ test), `src/DesktopApp.tsx`, `src/i18n/messages.ts`, `src/styles.css`, `docs/tasks/ui-mount-map.md` (rule 7), `docs/ux/information-architecture.md`.
- C2b: the same sidebar files, `docs/ux/accessibility.md` §1.
- C3: new `src/components/QuickSwitcher.tsx` (+ test; desktop data, not the demo `SessionSwitcher`), new `src/lib/shortcuts.ts` (+ test), `src/DesktopApp.tsx`, `src/i18n/messages.ts`, `docs/ux/accessibility.md` §1, `docs/ux/flows.md` F3, `docs/tasks/ui-mount-map.md`, `docs/tasks/README.md` ("Not yet covered" `SessionSwitcher` line).
- C4: new `src/components/SidebarInbox.tsx` (+ test), `TaskSidebar.tsx`, `src/i18n/messages.ts`, `ui-mount-map.md`.
- C5: new `src/components/ProjectPage.tsx` (+ test), `src/components/ProjectList.tsx`, `TaskSidebar.tsx`, `src/i18n/messages.ts`, `ui-mount-map.md`; read-only IPC for the worktree table if no existing command returns it (checked in C5).

## 4. Public types and signatures

- `AttentionItem` (`crates/agentdock-core/src/attention.rs` 187–195) gains a required `project_id` (C1); schema `$defs`, the contract fixtures, the IPC fixture and the `src/ipc/contract.ts` mirror follow. No other contract change.
- Sidebar preferences in `localStorage` key `agentdock.sidebar.v1` (C2a, C2b): expanded state per project, pinned ids, manual project order, project order mode (Manual / Registration order), "Show done tasks". An unreadable value falls back to defaults and never throws; pins of removed projects or tasks are dropped on load. The key holds only the fields listed here; approval state is not stored in it (`sidebar_prefs_hold_only_listed_fields`).
- `src/lib/shortcuts.ts` (C3): a table of `{ keys, action, ariaKeyshortcuts }` for Ctrl+K, Ctrl+Shift+K, Alt+↑/↓, Alt+Shift+P, Alt+Shift+↑/↓, Alt+1…9, Ctrl+J, Ctrl+Shift+J, Ctrl+/, Ctrl+B; each is also written to `aria-keyshortcuts` and the tooltip.
- No new Tauri command in C1–C4; C5 adds a read-only worktree-table command only if no existing command returns it.

## 5. Implementation steps

Each PR below states the Antigravity behaviour it aligns with, its scope and its named tests; the tests are written before the code.

### C1 — backend: project on attention items (~250 lines, mostly fixtures).
- Aligns with: one "needs you" list across projects — the 1.x Inbox that gathered conversations from every workspace and showed whether each waits for approval ((official, archived) https://web.archive.org/web/20251201153622/https://codelabs.developers.google.com/getting-started-google-antigravity ), and the 2.x sidebar **Inbox Mode** (name in a changelog fix entry). Each item must carry its project.
- Scope: `AttentionItem` gains a required `project_id` (`attention.rs`, `attention_input.rs`, schema `$defs`, the 15 contract fixtures and both fixture scripts, IPC fixture, `src/ipc/contract.ts` mirror; §3 lists the search). Rev 2's per-project count field on `project_list` is **dropped**: the sidebar derives counts from `tasks_list` with `groupTasks`, so a collapsed count always equals the size of the expanded group (one function, no second source).
- Tests: `attention_item_has_project_id` (Rust, one case per `AttentionReason`), `attention_fixtures` and `validate_fixtures.py` pass with `project_id` in every expected item (precondition: removing it from one expected item makes both fail), IPC fixture round trip, `contract.test.ts` mirror.

### C2a — sidebar: project tree, status groups, live status (~380 lines).
- Aligns with: 2.x sidebar **Projects** with each project's conversations nested below it ((official) https://codelabs.developers.google.com/getting-started-google-antigravity?hl=en ); conversations **grouped by status** (changelog v2.39.0, features); status icons that tell apart "agent working", "running a background command" and "waiting for you", with the parent staying "working" while a sub-agent still runs (changelog v2.28.0; not aligned in alpha.2, deviation row 15).
- Scope:
  - The sidebar becomes one ARIA `tree` (`accessibility.md` §2 "Sidebar tree"): level 1 projects (registration order until C2b), level 2 AgentDock's four status groups (names from P8-5; Antigravity's group names are 未查證), level 3 tasks. Several projects may be expanded at once; tasks of a collapsed project are not rendered. Expanded state is stored per project in `localStorage` key `agentdock.sidebar.v1`; an unreadable value falls back to defaults and never throws.
  - A collapsed project row shows non-zero counts for `needs_you`, `running`, `queued` (AgentDock addition, §1 "Deviations from Antigravity" row 11).
  - Each task row shows a glyph **and** status text (never colour alone): waiting for you (`needs_you` group); working (`running` group, `attention_reason` `agent_working` or null); background step (`workflow_step`, e.g. checks running); queued. Accessible name: title, status text, project name.
  - **Not aligned in alpha.2 (deviation, added to the table above as row 15):** `groupTasks.ts` maps `review` to `needs_you` by state (`BY_STATE.review`), and C2a changes no rule, so "parent stays working while its reviewer runs" cannot be shown; the row follows the state group. "Parent stays working while a child runs": the row follows `TaskView.attention_reason`. Whether P8-1 reports `agent_working` for a `review` task while its reviewer session runs is 未查證 on the AgentDock side (§11 "Unverified"); if it does not, C2a shows the group status and records the gap — no new IPC in C2a.
  - Selecting a task under another project also selects that project. "+" (add project) and "Manage projects" stay.
- Keyboard and focus (`accessibility.md` §2): roving tabindex (the sidebar is one Tab stop); ↑/↓, Home/End; → expands or enters, ← collapses or moves to the parent; Enter opens a task (focus to the task heading, current rule) or toggles a project; focus is restored by id across live updates.
- Tests (`TaskSidebar.test.tsx`): `tree_roles_levels_and_expanded`, `collapsed_project_renders_no_task_rows`, `collapsed_counts_equal_expanded_groups` (fixture with ≥ 3 projects, compared with `groupTasks`), `arrow_keys_move_expand_collapse`, `focus_kept_by_id_on_live_update`, `status_has_text_not_colour_only`, `expanded_state_persisted_and_bad_storage_ignored`, `sidebar_prefs_hold_only_listed_fields` (the stored JSON has exactly the listed keys; precondition: every listed key is written after a pin, a reorder and an expand), `labels_in_both_locales`.

### C2b — Pinned, manual order, "Customize sidebar" (~300 lines).
- Aligns with: a **Pinned** section holding pinned projects and conversations, and a **Customize Sidebar** menu including **Manual Order** (changelog v2.39.0, features); pin/unpin with `Alt+Shift+P` and reorder sidebar rows with `Alt+Shift+↑/↓` (cheatsheet).
- Scope: "Pinned" at the top of the tree holds pinned projects and tasks (the first nine are addressable by Alt+1…9, PR C3); pin and unpin from the row menu or Alt+Shift+P on the focused row; projects reorder with Alt+Shift+↑/↓ and with row-menu "Move up" / "Move down" (no drag-only path); "Customize sidebar" menu: project order (Manual / Registration order) and "Show done tasks" (default on). Stored under the same `localStorage` key family; pins of removed projects or tasks are dropped on load.
- Not in C2b: Auto Pin, Pull Request badges, unread/archived filters (Related follow-ups).
- Tests: `pin_task_and_project_by_keyboard`, `reorder_alt_shift_arrows_persists`, `reorder_has_non_drag_path`, `removed_project_pins_dropped`, `hide_done_hides_only_done_group`, `menu_items_labelled_both_locales`.

### C3 — quick switching shortcuts (~350 lines).
- Aligns with (cheatsheet): `Ctrl+K` search conversations, `Ctrl+Shift+K` search projects, `Alt+↑/↓` previous / next conversation, `Ctrl+B` toggle sidebar; Alt+Shift+P and Alt+Shift+↑/↓ come with C2b.
- Scope:
  - `Ctrl+K`: modal switcher (`accessibility.md` §2 combobox + listbox) over the tasks of **all** projects and the projects themselves; filter on task title and project name; empty-query groups as `information-architecture.md` §4 (Needs your reply, Recent, Pinned, Running). Enter on a task opens it with focus in its Composer; Enter on a project selects and expands it with focus on its tree row. Esc or Ctrl+K again closes and returns focus to the remembered element.
  - `Ctrl+Shift+K`: the same dialog restricted to projects.
  - `Alt+↑/↓`: previous / next task in sidebar visual order (Pinned first, then expanded projects; collapsed projects skipped); no wrap at the ends (AgentDock choice; Antigravity's end behaviour is not documented).
  - Kept AgentDock bindings (§1 "Deviations from Antigravity"): `Alt+1…9` n-th pinned item, `Ctrl+J` next item that needs you **across all projects**, `Ctrl+Shift+J` inbox popover (P8-2).
  - Not handled while a modal dialog is open (the dialog keeps focus; works again after it closes), during IME composition (`isComposing` / keyCode 229), or for Alt+↑/↓ while focus is in a `select` or an open listbox. Every binding is in `aria-keyshortcuts` and the tooltip; `accessibility.md` §1 gains the new rows.
  - Views where every C3 shortcut must work (each a test case): a task's TranscriptView with the Composer focused; TranscriptView with focus in the transcript; the sidebar tree; Settings → Projects; Settings → Adapters; the Project page (after C5); sidebar Inbox mode (after C4); Home once a Home view exists.
- Tests: the view × shortcut matrix above; `modal_dialog_blocks_switch_shortcuts`; `ime_composition_ignored`; `esc_restores_focus`; `ctrl_shift_k_lists_projects_only`; `alt_arrows_follow_sidebar_order_no_wrap`; `ctrl_j_crosses_projects`; `approval_dialog_keeps_task_id_after_switch`.

### C4 — cross-project "Needs you" Inbox mode in the sidebar (~300 lines).
- Aligns with: 2.x sidebar **Inbox Mode** (exists per changelog v2.36.0 fix entry; the 2026-12-08 report cites v2.37.0 — §11 "Unverified") and the 1.x Inbox across workspaces (Wayback codelab above). Background only, not spec: the community request for a cross-project action-required list ((community) https://discuss.ai.google.dev/t/feature-request-cross-project-action-required-inbox-quick-access-list/169962 ).
- Scope: a two-option switch "Projects | Inbox" at the top of the sidebar (state persisted, keyboard-operable as a radio group). Inbox view = one flat list of `attention_list` items of kind needs-reply and needs-review from all projects (C1 `project_id`), in P8-2's section order. Each row: project name, task title, reason text, and the exit P8-1 defines for that reason (CONVENTIONS rule 10 (c)); selecting a row switches project and task. Rows never approve (`flows.md` F2 rule). Background items stay in the Projects view. Empty state uses AgentDock's own text.
- With P8-2: same data and reason labels as the top-bar popover; whichever merges first owns the reason message keys and the other reuses them. The popover stays (§1 "Deviations from Antigravity" row 13).
- Not in C4: an Inbox / Resolved split or time-based auto-resolve (未查證, §11 "Unverified").
- Tests: `inbox_lists_items_from_two_projects`, `every_row_has_enabled_exit`, `row_select_switches_project_and_task`, `row_has_no_approve_control`, `empty_state_both_locales`, `view_switch_persisted_and_keyboard_operable`.

### C5 — Project page (~300 lines).
- Aligns with: a project as the unit of settings, with its own permission preset defaulting to **Inherit Global** ((official) https://antigravity.google/docs/projects , https://antigravity.google/docs/settings ); three scopes global / project / conversation (https://antigravity.google/docs/permissions ; P4-8 has no global level, deviation row 2); untrusted folders open in **Restricted Mode** until trusted (https://antigravity.google/docs/workspace-trust ).
- Scope (read-mostly; every value names its source): workflow profile (P2-11, effective values with source `selected` / `raised_by_tier` / `default_team` / `unreadable`); tier and its source; approval-mode default labelled "project setting" (after P4-8; values and writer stay P4-8's; P4-8 has no global level, a project that never chose reads `auto`); default implementer and reviewer; workspace trust (P3-9 `workspace_trust_status`); read-only worktree table (task, branch, state, path, dirty) (`information-architecture.md` 67–68). Entries: the sidebar project row menu "Project settings" and the Settings → Projects row. Changes go through the existing dialogs (tier, profile), never inline edits. Removal buttons are not shown until #37 (OQ-10).
- Tests: `project_page_shows_source_for_each_value`, `approval_mode_default_labelled_project_setting`, `worktree_table_read_only_no_remove`, `reachable_from_sidebar_and_settings`, `labels_in_both_locales`.

## 6. Tests to write first

The named tests of each PR in §5 are the minimum. Cross-PR: the view × shortcut matrix of C3 (every shortcut from every listed view), `modal_dialog_blocks_switch_shortcuts`, `ime_composition_ignored`, `approval_dialog_keeps_task_id_after_switch` (switching never changes which task an open approval dialog belongs to), and a test that fails on a missing zh-TW or en-US key for every new control.

## 7. Acceptance commands and expected results

Baseline (CONVENTIONS §8): `npm run typecheck`, `npm test`, `npm run build`, `python -B -I docs/tasks/lint_packets.py`; C1 also `cargo test -p agentdock-core` and `python -B -I docs/contracts/validate_fixtures.py` and the IPC fixture tests. The brand-boundary command below runs in every PR and its output is pasted in the description.

### Acceptance (observable)

- **Keyboard-only:** from each view listed in PR C3, a task in another project opens with Ctrl+K, typing, and ≤ 3 further key presses (Vitest + user-event, one case per view).
- **Focus:** each case asserts `document.activeElement` after the switch (Composer, tree row or task heading as specified) and after Esc (the remembered element).
- **Counts:** collapsed counts equal the expanded group sizes for a ≥ 3-project fixture.
- **Inbox:** items from ≥ 2 projects in one list; every row has an enabled exit; no row has an approve control.
- **zh-TW / en-US:** every new control has an accessible name and visible text in both locales (test iterates locales and fails on a missing key).
- **Approval integrity:** switching projects or tasks never changes which task an open approval dialog belongs to.
- **Brand boundary:** the PR adds no image, font or icon asset; new components import icons only from `lucide-react` and colours only from tokens. `rg -n -i "antigravity|google" src/` finds no new hit (command output pasted in the PR).
- **Windows manual (owner machine, Tauri build):** Ctrl+Shift+K, Alt+↑/↓, Alt+Shift+P, Alt+Shift+↑/↓ and Alt+1…9 reach the app in WebView2 with the zh-TW IME on and off, and Alt+Shift+key does not switch the input language. If one fails, C3 picks another binding and adds it to §1 "Deviations from Antigravity".

## 8. Spec references and porting sources

- The Antigravity pages named in each PR of §5 (changelog https://antigravity.google/docs/changelog, cheatsheet https://antigravity.google/docs/cheatsheet, features https://antigravity.google/docs/features, projects, permissions, settings, workspace-trust and side-panel pages under https://antigravity.google/docs/), collected 2026-12-17 against App v2.41.2 and not re-fetched; the owner's local research note `compare-research/antigravity-ux.md` (not in the repo).
- AgentDock UX docs: `docs/ux/accessibility.md` §1–2, `docs/ux/information-architecture.md` §2–4, `docs/ux/flows.md` F2–F3, `docs/ux/states-and-indicators.md` §5, `docs/tasks/ui-mount-map.md`.
- Code: `src/components/TaskSidebar.tsx` 67–97, `src/lib/groupTasks.ts` 5, 17–38, `src/ipc/tasks.ts` 22–31, 57–67, `src/DesktopApp.tsx` 185, 312, `src/App.tsx` 229–240, `crates/agentdock-core/src/attention.rs` 187–195, `src/components/ProjectsSettings.tsx` 8–23, `src/components/ProjectList.tsx` 79–94.
- No third-party source is ported.

## 9. Dependencies

None. Icons come from `lucide-react` (already imported by `TaskSidebar.tsx`), colours from `docs/ux/tokens/tokens.css`; the PRs add no image, font or icon asset.

## 10. Model tier (honest)

C1: standard model to implement, strong model to review (contract field). C2a, C2b, C4, C5: standard model to implement (UI wiring) with a UX-audit pass before C2a and C4 merge. C3: standard model to implement, strong model to review (focus and keyboard rules, IME, modal handling).

## 11. Common mistakes and pitfalls

- Copying an Antigravity label, icon, colour or sentence: only behaviour is aligned; `rg -n -i "antigravity|google" src/` must find no new hit.
- Implementing a detail listed under "Unverified" as if it were spec (status group names, Inbox / Resolved semantics, the hold-Ctrl digit badges).
- Adding a shortcut that approves, denies or loosens anything (deviation row 1); `accessibility.md` §1 forbids approving by a stray keystroke.
- Counting from a second source: collapsed counts come from `groupTasks` over `tasks_list`, the same function as the expanded groups, never from a separate backend count.
- Handling shortcuts during IME composition, while a modal dialog is open, or for Alt+↑/↓ inside a `select` or an open listbox.
- Merging C3 without the manual evidence: the WebView2 plus zh-TW IME check of Ctrl+Shift+K and the Alt / Alt+Shift bindings is a **merge condition for C3** (paste the build SHA and the result into the PR), not a follow-up.
- Assuming WebView2 delivers Ctrl+Shift+K and the Alt / Alt+Shift combinations, or that Alt+Shift+key does not switch the Windows input language: both are measured by hand on the owner's machine.
- Changing a UX doc's behaviour in code without editing that doc in the same PR.

### Unverified (未查證) — not spec

- Antigravity: the status group names; whether Inbox Mode is generally available, how items move between Inbox and Resolved, the 7-day auto-resolve and the empty-state wording (media only); which key the hold-Ctrl 1–9 badges trigger; what `Ctrl+;` "project selector" does beyond `Ctrl+Shift+K` (not adopted); the cheatsheet lists `Ctrl+D` for both cancel and Split Right on Windows; whether Inbox Mode first appears in v2.36.0 or v2.37.0. No Antigravity App was installed; everything comes from docs and changelog.
- AgentDock: whether `agent_working` is reported for a `review` task while its reviewer session runs; whether WebView2 delivers Ctrl+Shift+K and the Alt / Alt+Shift combinations; whether Alt+Shift+key switches the Windows input language; whether an existing command returns worktree rows for C5.

## 12. Reviewer checklist

- [ ] Each implemented behaviour cites its Antigravity source; nothing from §11 "Unverified" is implemented as spec.
- [ ] No Google or Antigravity asset, icon, colour, font, copy or code; `rg` output in the PR.
- [ ] Every §1 "Deviations from Antigravity" deviation is still honoured (no approve shortcut, no Ctrl+Alt binding, no new approval-loosening control).
- [ ] Focus and keyboard tests cover every view × shortcut listed in PR C3; IME composition and modal dialogs are tested.
- [ ] UX docs changed in the same PR as the behaviour they describe.

---

# Risks

- **Windows key delivery.** Ctrl+Shift+K, Alt+↑/↓, Alt+Shift+P and Alt+Shift+↑/↓ may not reach the app in WebView2 or may change the input language; the manual check of §7 decides, and a failing binding is replaced and added to the deviation table.
- **Sidebar rewrite conflicts.** C2a rewrites `TaskSidebar.tsx`, which P2-10b PR 2 also edits (tier badge, `TierUpgradeNotice`); the second to merge rebases and keeps both.
- **Unverified Antigravity behaviour** is listed under §11; if the owner later wants one of those details, it needs its own verification step first.

# Not verified in this draft

- Whether P8-1 reports `agent_working` for a `review` task while its reviewer session runs (C2a shows the group status and records the gap if not).
- Whether an existing command returns worktree rows for C5.
- The Antigravity sources were collected on 2026-12-17 and not re-fetched; no Antigravity App was installed.
