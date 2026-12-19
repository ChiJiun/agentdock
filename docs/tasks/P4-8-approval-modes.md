# P4-8: Approval modes — ask / auto / skip confirmations (per project and per task, switchable mid-task)

> **繁中摘要**：擁有者（2026-12-18）要求權限設計比照 Claude Code，能選自動，或略過確認而自動執行一切任務、不必逐一確認（原文逐字引用在 §1）。本包新增 AgentDock 自己的三段「核准模式」：`ask`（每次詢問）、`auto`（自動，依類別；即現行 P4-7 行為）、`skip_confirmations`（略過確認）。模式是 task 的一級狀態：專案有預設值、建立 task 時可改、task 執行中可切換，每次設定與切換都寫成事件。略過確認由 **AgentDock 後端** 代為核准權限請求；agent 仍以一般模式啟動，`FORBIDDEN_PERMISSION_MODES` 不變。這會推翻 ADR-0002 APR-1／APR-10／PRL-1、ADR-0003 的 user-only 規則與 P4-7 non-goal（:55），所以 **PR 0 是 ADR-0007**（擁有者已於 2026-12-18 核可，隨本 PR 合併生效；核可後依各輪 review 修訂的機制標為協調者設計），其後才動契約、引擎與 UI。讀取模式失敗、讀到 NULL 或無法解析時一律當 `ask`。
>
> **略過模式沒有保證（擁有者 2026-12-19 第 4 輪方向，O16）。** 本包只保證 AgentDock 自己做得到的五件事，每件都有機制與命名測試（§1「What AgentDock guarantees in skip mode」）：(1) AgentDock 自己的 `default_branch_push` 一定要人核准（X1；store 規則 M3 排除它；`apply_mode` 的 X1 分支與兩個測試由 P2-11 PR 8a（PR #263）實作，因為這個 kind 在那之前不存在）；(2) 提問卡照樣出卡、policy 不代答；形狀像選擇題的請求（Q-shape）在有效模式為略過確認時出卡（store 規則 Q1；main 上還沒有程式產生提問卡，P4-5a 未做，S0 實測若漏判就先做 P4-5a）；(3) 標頭 chip 隨時顯示目前模式，暫時降成 `auto` 時顯示原因（`approval_mode_downgrade`）；(4) 每一筆自動核准都寫成 `approval.resolved{actor: policy, approval_mode}`，`policy_rule_id` 是 `builtin.mode.skip_confirmations`，或核准它的 `ui.auto.*`／使用者 Allow 規則，寫入後才回覆 agent；(5) 切回「每次詢問」後，之後的請求照每次詢問處理（已核准的不撤回）。
>
> 略過模式下，agent 可以做它的 runtime 做得到的任何事。AgentDock 的拒絕規則（結構型拒絕、控制檔、你手寫的 Deny、看不清楚時跳卡、policy.json 變更偵測）都是盡力而為，不保證擋住任何特定操作。
>
> 擁有者先前的決定都保留，規則照設計寫，但只寫成「AgentDock 會嘗試拒絕或出卡（盡力而為）」：看不清楚就出卡（`paths_unchecked`，O10、O13；§4 的表逐一對到 main 的程式位置）；`policy.json` 讀不到、被刪除或在 AgentDock 外被改動時降成 `auto`，等你在畫面確認才恢復（O10、O14、O15）；拒絕寫入或刪除 app data 底下的控制檔，例如 `policy.json`、事件資料庫（O11）；結構型路徑拒絕與你手寫的 Deny（O3、D7；`DeleteRoot` 只擋刪除這個 task 的 worktree 根目錄本身，main 的 `path_scope.rs` 先做範圍檢查，所以刪除它的上層資料夾或使用者的專案資料夾屬於 scope-only，會被核准）；`pr_required` 專案中 agent 自己的一般 `git push` 出卡（X2、O9）；只提供「一律允許」的請求出卡（O4）；已結束 task 的清理出卡（D11）。已知繞法：無法辨識的指令、相對路徑 ..、短檔名、連結、在 worktree 外執行等。
>
> 略過模式會自動核准：agent 自己的 force push，以及 tier 0（`direct`）專案中 agent 自己推到預設分支（O8；V1 起）；AgentDock 無法辨識的指令（`unclassified`，O12；這類指令可以改寫或刪除 `policy.json`、事件資料庫或使用者的專案資料夾）；worktree 外與其他 task worktree 的寫入請求；`secret_read`、`destructive_command` 等。擁有者 2026-12-18 對 O1–O7 全部「照建議」：AgentDock 自己的 commit／push 機密檔檢查與 client fs 的 `SecretPath`／`WorkspaceScope` 照舊執行（只管 AgentDock 自己的操作）；`secret_read` 這張卡在略過模式自動核准；D7 的自動拒絕清單接受（O16 起標為盡力而為）；只提供 `allow_always` 的請求出卡；接受 Q-shape 過渡；**排進 `v0.1.0-alpha.2`**；ADR-0007 核可。共 17 個 PR（PR 0、1a、1b-1、1b-2、1c、2a、2b、2c、2d、3a、3c、3d、3e、3b、4、5a、5b；PR 1a 與 2d 不依賴模式事件，可先行），每個約 400 行以內（含測試），測試與實作在同一個 PR、先寫測試。

Issues: #8, #51 (new issue to open: "Three-level approval modes") | Gate (#51): G5, G7 (host policy); this packet amends the definitions of G5 and G7, see "Documents changed by PR 0" in §1 | Model tier: **PR 1a, 1b-1, 1b-2, 1c, 2a–2d, 3a–3e: St; PR 0, 4, 5a, 5b: S/R**

Status: Accepted for implementation 2026-12-18. The owner answered O1–O7 on 2026-12-18 ("全部照建議", "Owner decision 2026-12-18" below), O8–O11 in round 2 (2026-12-18; X2 in its "card instead of refusal" form is final, O9) and O12–O15 in round 3 (2026-12-19), and set the direction O16 in round 4 (2026-12-19: skip mode has no guarantees beyond the five of §1). D1–D11 and the mechanisms marked as coordinator design are defaults that the owner can overturn. Review fixes of rounds 1–4 were applied on 2026-12-18 and 2026-12-19. Line numbers refer to `origin/main` `ec321a4`; `lifecycle.rs` 1490–1545 was read directly, the rest come from the 2026-12-18 inventory and adversarial review. Re-run the searches of §3 before implementing (CONVENTIONS §0 rule 6).

Release target (Owner decision 2026-12-18, O6): **`v0.1.0-alpha.2`**. PR 3a must not merge before the S0 measurement of §2 is done.

| PR | Branch | Content | After | Size |
| --- | --- | --- | --- | --- |
| PR 0 | `docs/p4-8-approval-modes` | ADR-0007, this packet, the document revisions and notes listed in §1 (this PR) | — | docs |
| PR 1a | `feat/p4-8-1a-question-closure` | store and validator: approved / denied / refusal-denied of a question card may be written only by `user` (adversarial review B1); independent of modes, may land first | — | ~150 |
| PR 1b-1 | `feat/p4-8-1b1-mode-events` | contract: `ApprovalMode`, `ApprovalModeSource`, `task.created.approval_mode(+_source)` with `TaskCreatedPayload::new(.., approval_mode, source)`, `task.approval_mode_changed`, `project.approval_mode_changed`, store rule M0, migration 0007, projector (including `project.registered` writing `auto`), fixtures 16 and 17. The two new fields break every `TaskCreatedPayload { .. }` struct literal, so this PR gives the 21 literal sites of §3 `approval_mode: None, approval_mode_source: None` (the old format: no mode, `approval_mode_source` NULL, exempt from M4); `TaskService::create` keeps writing the old format until PR 3b-2; the new `TaskRow` / `ProjectRow` columns also go into their struct literals (`projector/mod.rs` 214, `projects.rs` 47, and the `#[cfg(test)]` `TaskRow` literal `src-tauri/src/commands/update.rs` 583) | PR 0 | ~335 (about 47 are the literal sites) |
| PR 1b-2 | `feat/p4-8-1b2-recompute-fields` | contract: `approval.requested.recompute` (`ApprovalRecomputeInputs`, `PathVerdictSummary`, `AutoExclusionsRecord`, `ModeDowngrade`; `source` and `operation_kind` are the existing payload fields) and `supersedes_operation_id`. The two new fields break every `ApprovalRequestedPayload { .. }` struct literal, so this PR gives the three literal sites of §3 `recompute: None, supersedes_operation_id: None` (`approvals.rs` 1659, `guarded.rs` 511, `tests/common/mod.rs` 829); PR 3a and PR 3d fill them | PR 1b-1 | ~160 (about 10 are the literal sites) |
| PR 1c | `feat/p4-8-1c-skip-acceptance` | contract: store rules M1–M6 (the only legal path for policy to approve a human-only kind in skip mode), `approval.resolved.approval_mode`, the cross-PR test `old_format_task_policy_decisions_accepted_after_m4`. The two new fields break every `ApprovalResolvedPayload { .. }` struct literal, so this PR gives the four literal sites of §3 `approval_mode: None, mode_change_seq: None` (`approvals.rs` 1217, the `resolved()` helper; `agentdock-store/src/recovery.rs` 89; `tests/common/mod.rs` 881 and 923); PR 3a fills the ACP path | PR 1a, PR 1b-2 | ~395 (about 12 are the literal sites); if it exceeds about 400 lines it splits at one seam: PR 1c-1 the two fields (schema, core payload, the four literal sites), PR 1c-2 M1–M6 with their paired tests and the cross-PR test |
| PR 2a | `feat/p4-8-2a-apply-mode` | `agentdock-policy` `mode.rs`: `BUILTIN_MODE_SKIP`, `ModeInputs` (including `operation_kind`, used here for D11; the X1 arm on `DefaultBranchPush` is written by P2-11 PR 8a, §2), `FinalDecision`, `apply_mode` with the evaluation order and decision table of §5 (Q5 moved inside) | PR 1b-2 | ~400 (code ~170, tests ~230) |
| PR 2b | `feat/p4-8-2b-effective-mode` | `effective_mode`, `PolicyFileHealth` and `policy_file_health` (`rules_edit.rs`), `PathVerdict.deny_scope_only`, `DenyReason::is_scope_reason`. The new field breaks every `PathVerdict { .. }` struct literal: `approvals.rs` 1444 (`classify_checked`'s `None` branch, given `deny_scope_only: false`; PR 3e owns that branch's logic) and the `#[cfg(test)]` literals of `rules.rs` 696, 776, 800, 903, 1090, 1094 and 1139 | PR 2a | ~260 |
| PR 2c | `feat/p4-8-2c-control-file` | `path_scope.rs`: structural `DenyReason::ControlFile` and the scope's protected roots, set through a new builder (for example `WorkspaceScope::with_protected_roots`) so the other `WorkspaceScope::new` callers stay unchanged; no orchestrator call site sets them before PR 3e; `rules.rs`: `PathVerdict.deny_control_file`, set by `PathVerdict::of` from `DenyReason::ControlFile`, so the same `PathVerdict` literal sites as PR 2b (`approvals.rs` 1444 and `rules.rs` 696, 776, 800, 903, 1090, 1094, 1139) get `deny_control_file: false` | PR 2b | ~265 |
| PR 2d | `feat/p4-8-2d-paths-unchecked` | `classify.rs`: `Classification.paths_unchecked` through one helper at every `classify.rs` site of the §4 table (the `approvals.rs` row is PR 3e), the condition change at 2269, `Classification.base_class`; the `Classification { .. }` struct literals are all in `classify.rs` (2282, 2297, 2439), none outside the file | PR 0 | ~400 (code ~100, tests ~300) |
| PR 3a | `feat/p4-8-3a-engine-mode` | orchestrator, ACP path: a Tx-level read of the task mode, the tier and the terminal state inside the `record()` tx, fail closed, `prepare` builds `ModeInputs`, `record()` applies `effective_mode` (tier and `PolicyStatus::Ignored`; the digest comparison is PR 3c) and `apply_mode`, writes `recompute`, passes `FinalDecision::decision()` to the existing `resolve_locked(.., outcome, ActorKind::Policy, rule)` signature (`guarded.rs` gets only PR 1b-2's literal fields, its logic is not touched here; the signature change is PR 3d); from this PR on every policy `approved` / `denied` of the ACP path carries `approval_mode` (the guarded path from PR 3d; both come before PR 3b-2, the first PR that creates tasks in the new format, for which M4 requires the field) | PR 1c, PR 2b, PR 2d (`recompute.base_class`), S0 (and P4-5a first if S0 finds a missed question, O5) | ~400 (code ~200, tests ~200) |
| PR 3d | `feat/p4-8-3d-guarded-and-deny-rules` | orchestrator: the guarded call site (`execute_guarded` applies `effective_mode` and `apply_mode` with `source = HostPolicy`, `operation_kind` and `task_terminal`), `user_deny_rule` for both classes, `delivery_pr_required` (the constant `true`); once both call sites go through `apply_mode`, `resolve_locked(.., ActorKind::Policy, ..)` and `resolve_in_tx` take only a `FinalDecision` (expiry and `builtin.no_allow_option` use the named constructors), with the compile-time negative fixture and the `decide_call_sites.rs` assertion of §6 | PR 3a (which needs PR 2d) | ~400 |
| PR 3c | `feat/p4-8-3c-policy-ack` | orchestrator, O14: `prepare` and `execute_guarded` read `policy.json` once with `load_with_digest`, `record()` and the guarded tx read `policy.ack.json`, `policy_file_health` with the digest, `save_policy_settings` writes the ack file, `acknowledge_policy_file` | PR 3d | ~300 |
| PR 3e | `feat/p4-8-3e-unchecked-and-control-files` | orchestrator: `classify_checked`'s `None` branch sets `paths_unchecked`; `scope_of` sets the app data root as protected root; `prepare` passes `Classification.paths_unchecked` and `path_deny_control_file` into `ModeInputs` (both `false` before this PR) | PR 3a, PR 2c, PR 2d | ~350 (the end-to-end tests share one helper) |
| PR 3b | `feat/p4-8-3b-set-mode` | orchestrator: `ApprovalService::set_mode` (single writer, batch approval of pending cards only when switching to skip, invalidate unused grants on tightening), task creation carries the mode (`TaskService::create` and the store bin call `TaskCreatedPayload::new`; `NewTask` (`tasks/mod.rs` 122) gets an optional mode, given `None` at its four literal sites of §3, and without one the project default is used with source `project_default` until PR 4 makes the IPC pass it), the static scan `task_created_payload_built_only_by_new` | PR 3c, PR 3e | ~400 (split below) |
| PR 3b split | — | PR 3b splits at the named seams when it exceeds about 400 lines (CONVENTIONS rule 5 counts tests): 3b-1 `set_mode` and the batch resolve; 3b-2 the tightening and grant invalidation, task creation with the mode, the store bin and the static scan | — | — |
| Intermediate states | — | No task can be in skip mode outside tests before PR 4 (no IPC sets a mode before it, and PR 4 comes after every PR 3x), so a `ModeInputs` field that a later PR 3x wires is `false` until then. `ask` and `auto` results never become looser in between: `auto` is the base except rows that are cards in every mode. Every PR carries its own tests, written first (CONVENTIONS rules 3 and 5) | — | — |
| PR 4 | `feat/p4-8-4-ipc` | `task_create` requires a mode, `task_set_approval_mode` (with `dry_run`), `project_set_approval_mode`, `policy_file_acknowledge` (O14), `TaskView` / `ProjectView` fields (including `approval_mode_downgrade`, O15), backend loosening confirmation | PR 3b | ~350 |
| PR 5a | `feat/p4-8-5a-mode-ui` | create form, header chip with the downgrade label and switch control, the `policy.json` confirmation dialog, skip-mode banner, confirmation dialog, i18n | PR 4 | ~400 |
| PR 5b | `feat/p4-8-5b-project-default-and-log` | project default in Settings → Projects, transcript auto-approval row and mode-change row, #257 wording fix | PR 5a, #257 merged | ~350 |

## 1. Goal and non-goals

### Requirement (owner, 2026-12-18, verbatim)

「實際上我希望如權限可以設計的跟claude code類似，能選自動或是略過確認就自動執行一切任務不像我確認」

### Decisions the owner already made

1. Three modes: "ask every time", "auto" (approve by category, high-risk still asks), "skip confirmations" (run everything automatically). The screen shows the current mode at all times.
2. In skip confirmations: no approval card at all, except question cards that offer choices or doubts when the requirement is unclear. Force push, remote branch deletion and writes outside the worktree are no exception.
3. AgentDock approves every permission request on the user's behalf and records each one; the agent still starts in its normal mode (never the agent's own `bypassPermissions` / full-auto). The user can switch back at any time.
4. Scope: a project default mode, a mode chosen when a task is created, and a switch while the task runs (the switch is written to the event log).

### Owner decisions (O1–O7 2026-12-18, "全部照建議"; O8–O11 round 2, 2026-12-18; O12–O15 round 3, 2026-12-19; O16 round 4, 2026-12-19)

| ID | Decision (owner's words; O1–O11 2026-12-18, O12–O16 2026-12-19) |
| --- | --- |
| O1 | **Keep** AgentDock's own refusal of a commit that contains likely secret files (`commit_all`) and the pre-push `SensitiveFilesInRange` check. Skip mode does not relax them. |
| O2 | (a) The `secret_read` card (turned into "ask" by `exclude_from_auto`) is **auto-approved** in skip mode. (b) The ACP client-fs refusals `SecretPath` and `WorkspaceScope` are **kept**. |
| O3 | The auto-deny list of D7 is accepted: structural path denials (`DeleteRoot`, UNC and the other structural reasons), user-written Deny rules, and reviewer read-only denial stay denied in skip mode. (Best effort under O16.) |
| O4 | A request that offers only `allow_always` (no `allow_once`) still shows a card in skip mode (option A). |
| O5 | The Q-shape transition is accepted (option A, §5): until P4-5a exists, choice-shaped requests ask. If the S0 measurement of §2 shows that Claude Code or Codex clarification questions go through `request_permission` and the shape test misses them, the answer becomes B automatically: P4-5a is completed first, before skip mode ships. |
| O6 | **P4-8 is scheduled into `v0.1.0-alpha.2`** (the draft first said after alpha; the last open question recommended alpha.2 and the owner answered "all as recommended"). G5 is rewritten as in "Documents changed by PR 0" below. |
| O7 | ADR-0007 is approved (it overturns APR-1 / APR-10 / PRL-1, the user-only rule of ADR-0003 and PRD lines 38 and 58). |
| O8 | **Round-2 owner decision.** In skip mode an agent's own force push, and an agent's own push to the default branch in a tier-0 (`direct`) project, are auto-approved. Only AgentDock's own guarded `default_branch_push` is human-approved in every mode (OQ-7 = A). Nothing in the documents may say that pushing to the default branch always needs the user. |
| O9 | **Round-2 owner decision.** X2 is final: when the project's effective delivery is `pr_required`, an agent's own ordinary `git push` (source `acp_permission`) shows a card in skip mode. AgentDock's own push of the task branch is approved. (Best effort under O16.) |
| O10 | **Round-2 owner decision.** When AgentDock cannot see clearly, it shows a card: `paths_unchecked` (too many, too long or too deep paths, or paths that cannot be inspected) shows a card in all three modes; when `policy.json` is in status `Ignored` (unreadable, too large, not JSON) the effective mode drops from skip to `auto`. (Completed by O13 and O15; best effort under O16.) |
| O11 | **Round-2 owner decision.** An agent's write to AgentDock's own control files (files under the app data root: `policy.json`, the event database, other app data files) is refused in all three modes. (Best effort under O16.) |
| O12 | **Round-3 owner decision (2026-12-19).** Rewrite honestly and close the gaps: every "always refused", "refused in every mode" and "cannot be edited" becomes "for requests whose target path AgentDock can see". State the limit: skip mode approves commands AgentDock cannot recognize (`unclassified`), and such commands can rewrite or delete `policy.json`, the event database and the project root. (O16 replaces the first sentence: the refusals are best effort, not guarantees limited to visible paths; the stated limit stays.) |
| O13 | **Round-3 owner decision (2026-12-19).** `paths_unchecked` gets a complete definition, and every case where AgentDock cannot see clearly shows a card, in all three modes: no worktree, or `scope_of` returns `None`; a path that starts with `~` or contains braces; a delete target that is not resolved, not readable or not found; a location, or an edit / delete, without a path; a read / search path that cannot be inspected; and the earlier too many, too long or too deep paths. Each case maps to a line of `classify.rs` / `approvals.rs` at `ec321a4` and has a paired test whose precondition is that skip approves the normal case. (Best effort under O16.) |
| O14 | **Round-3 owner decision (2026-12-19).** Protection of `policy.json` is "state the limit, plus change detection": AgentDock remembers the content digest of `policy.json`; when it finds the file deleted (including the case where `load_policy_bytes(None)` reads as `Loaded` with no rules) or changed outside AgentDock, skip is temporarily lowered to `auto`; a TaskView field and a chip say so, and skip comes back only after the user confirms on screen. The packet defines where the digest is kept (app data, a control file), when it is compared, the event or field, the IPC and the tests. The documents say this is best effort and not guaranteed to stop anything. |
| O15 | **Round-3 owner decision (2026-12-19).** The downgrade is visible: `TaskView.effective_approval_mode` reflects the `Ignored` downgrade and the digest downgrade, the screen says why, with tests. The undefined "task notice" is removed. |
| O16 | **Round-4 owner direction (2026-12-19).** 「改成『略過模式沒有保證』」. The documents guarantee only what AgentDock itself can do, each with a mechanism and a named test: AgentDock's own `default_branch_push` needs a person (X1, a store rule with a test); question cards when the requirement is unclear (Q-shape); the current mode is shown at all times, with the reason for a downgrade (`approval_mode_downgrade`); every automatic approval is written as `approval.resolved{actor: policy, approval_mode}`; after a switch back to "ask every time", later requests are handled as ask. One sentence, with the same meaning everywhere: in skip mode the agent can do anything its runtime can do; AgentDock's refusal rules (structural denials, control files, the user's hand-written Deny rules, a card when AgentDock cannot see clearly, `policy.json` change detection) are best effort and are not guaranteed to stop any particular operation. The earlier decisions stay (O10, O13, O14, O11, O3, O8, O9 / X2, O12); their refusal and card rules are marked best effort. |

**Coordinator mechanisms for O2 and O10–O16** (coordinator design; the owner decided the rules above, not these details): the banner of §5 states O2(b); the batch recompute of a switch applies O10's `Ignored` rule; O11's refusal is the structural denial `ControlFile`; the user learns of an O10 / O14 downgrade through the field `TaskView.approval_mode_downgrade: none | tier | policy_file_ignored | policy_file_changed` (computed by the backend when the view is read) and the chip label (`approvalMode.downgrade.*`, §5, Vitest and backend tests), plus one warn log per request; there is no separate notice. O13's cases are the table "`paths_unchecked` sites" in §4, which also names where each case occurs in the code (locations, `rawInput` fields, ACP `content` diffs, command strings AgentDock does not tokenize); the list under that table of `unclassified` reasons that are not `paths_unchecked` (they count as unrecognized, O12) is the coordinator's reading of the boundary between O12 and O13, not the owner's. O14 keeps the acknowledged digest in `<app data>/policy.ack.json` (`{"version": 1, "digest": "<PolicyDigest>"}`, the existing SHA-256 / `absent` / `unreadable` digest of `crates/agentdock-policy/src/rules_edit.rs` 37–38 and 100–113); only `ApprovalService` writes it, in two places: `save_policy_settings`, after its own successful save of Settings → Approvals and only when the digest it saved over equals the acknowledged digest (so a change made outside AgentDock before the save is not acknowledged by the save), and the new IPC `policy_file_acknowledge`, after the user confirms on screen; a missing, unreadable or malformed ack file counts as "changed" (fail closed, so a first run asks once). O11's control files are the paths under the app data root (`data_dir`) for the intents Write and Delete and both paths of a move, judged on the path as the request names it; reads are not covered; main's `path_scope.rs` steps and their order are otherwise unchanged; the rule is best effort (O16); the repository's `.agentdock/policy.json` (tier declaration) is not a control file (coordinator reading of O11's "policy.json").

### Goals

- **Three modes**: `ApprovalMode { Ask, Auto, SkipConfirmations }`, wire values `ask | auto | skip_confirmations`, looseness `ask(0) < auto(1) < skip_confirmations(2)`. The word `bypass` is not used, to avoid confusion with the agent's native `bypassPermissions` (`crates/agentdock-acp/src/adapters.rs:116`).
  - `ask`: every `Approve` becomes `AskUser` (including `ui.auto.*` rules).
  - `auto`: identity, i.e. today's P4-7 pipeline (the `ui.auto.<class>` switches stay in the global `policy.json`, P4-7 Q7).
  - `skip_confirmations`: everything in the decision table of §5 becomes `Approve{builtin.mode.skip_confirmations}` except the listed exceptions; a request that a `ui.auto.*` or user-written Allow rule already approves keeps that rule id (decision-table row "with a `ui.auto.*` or user-written Allow rule"); only `allow_once` is ever selected.
- **The mode is task state and every change is an event**: project default (`project.approval_mode_changed`), at creation (`task.created.approval_mode`), switch while running (`task.approval_mode_changed`). The actor of all three can only be `user`.
- **Backend decision**: the mode is applied at the outermost layer of the Rust decision chain, read inside the same tx as `record()`; the frontend only displays backend state (AGENTS.md line 12, P4-4 §11).
- **Per-request record**: every automatic approval still writes `approval.requested` first, then `approval.resolved{actor: policy, policy_rule_id, approval_mode}`, and only after commit is the agent answered (P4-7 A5).
- **Fail closed**: a mode read error, an unparseable value or a NULL column is treated as `ask`, with one warn written.
- **Honest wording**: the screen states only protections that really hold and the exceptions (CONVENTIONS §6 item 7, `docs/tasks/CONVENTIONS.md` line 143).

### Non-goals

- Never put the agent into its own skip mode; never call `session/set_mode` to change a permission mode; `FORBIDDEN_PERMISSION_MODES` is not shortened (APR-11, P3-10 line 123).
- `AUTO_APPROVABLE` (still 3 classes), `requires_user`, `tighten`, `exclude_from_auto` and `decide*` are not changed; `auto_approvable_is_exactly_three`, `tighten_never_loosens` and `decide_call_sites.rs` pass unchanged. Skip mode is a separate outer layer, not a loosening of existing functions.
- `actor: user` is not used for an automatic approval: `resolve_locked(.., ActorKind::Policy, ..)` takes only a `FinalDecision` (§5, from PR 3d), and the store accepts a skip approval only from actor `policy` (M1); tests `skip_approval_is_written_by_policy_actor` (PR 3a) and the M1 pair of PR 1c (P4-7 A4, CONVENTIONS line 137).
- AgentDock's own protections stay as they are, by owner decision O1 and O2(b): the `commit_all` refusal of secret files (`crates/agentdock-integrations/src/git/write.rs`), the pre-push `range_sensitive_files` / `SensitiveFilesInRange`, and the ACP client fs `WorkspaceScope` / `SecretPath` (`client_fs.rs`). They are not approval cards.
- Policy never answers a question card (P4-5 lines 19–20).
- No new `ActorKind` (coordinator decision: keep `policy` + a reserved rule id + the `approval_mode` field; the alternative `ActorKind::Mode` would touch every actor allow-table).
- P4-5a (`classify_request_kind`, `ApprovalOptions`, the answer IPC) and P4-5b (denial limit) are not built here; only the interfaces to them are defined.
- The TLA model is not extended (coordinator decision, reason in §11); only the mapping table at `docs/verification/tla/README.md` line 101 is updated.
- `approval.requested` and `approval.resolved` are not merged into one tx (adversarial review C1: both are already written under the same `self.lock`, and `set_mode` takes the same lock, so it cannot slip between them).

### Coordinator decisions (2026-12-18; defaults the owner can overturn)

| ID | Decision | Reason |
| --- | --- | --- |
| D1 | Old events and rows are always read as `auto` (migration backfill for existing rows; the projector writes `auto` explicitly for an old `task.created` and for **every `project.registered`**, so a rebuild gives the same result); new events always carry the mode (from PR 3b-2 on; before it `TaskService::create` writes the old format). The projector also records whether the `task.created` carried the mode (`approval_mode_source` NULL means an old task); M4 uses that boundary | Old replays keep their behaviour; rebuild equals append |
| D2 | A project default affects only tasks created afterwards: the task mode is read from the task row, never from the project; test `project_default_change_leaves_existing_task_mode` (PR 3b) | Same as changing Claude Code settings not affecting a running session |
| D3 | Tier 3 / 4 projects cap the effective mode at `auto` (`effective = tier∈{3,4} && mode==skip ? auto : mode`); store M3 checks the tier as well; a tier read error counts as tier 4 | Keeps "a tier only tightens"; alpha projects are tier 2 (`P4-7…md:97`), so it does not trigger in practice |
| D4 | Switching **to `skip_confirmations`** (effective mode skip, not capped by tier) approves the task's pending non-question, non-exception cards in the same tx; the confirmation dialog shows the count. A switch ask→auto does **not** approve pending cards (they stay pending) | The owner's "no approval card at all"; keeps M5 consistent |
| D5 | (a tier raised to 3 / 4 after an approval and before Start does not invalidate an already approved skip grant; P2-10b is told in §11) Tightening never withdraws already-resolved requests; host grants that the new mode would not approve and that have not Started are recorded `invalidated` in the same tx (adversarial review C5 unified the scope) | PRL-4 "tightening applies immediately" |
| D6 | The mode survives a restart; pending cards are still invalidated by recovery, never approved after a restart | The owner wants "switch back at any time", not "reset on restart"; a crash is never replayed |
| D7 | Denials that skip mode tries to keep (best effort, O16): structural path Deny (`DeleteRoot`, `UncPath`, `AlternateDataStream`, `NulByte`, `DevicePath`, `ReservedDeviceName`, `TooLong`, `TrailingDotOrSpace`, `NotAbsolute`, `RootMissing`, and the new `ControlFile`, O11); user-written Deny rules for the request's class or base class; reviewer read-only Deny; no allow option | None of them is a card, so keeping them does not break "no cards"; `DeleteRoot` refuses deleting this task's worktree root itself (main's `path_scope.rs` checks containment first, so a folder above the root, or the user's project folder `local_path`, is scope-only and skip approves it, §1) and UNC carries NTLM leakage risk. Accepted by the owner (O3) |
| D8 | In skip mode the second attempt of a superseded operation (checkpoint-and-replay Rule 5, `docs/contracts/checkpoint-and-replay.md:104`) is also auto-approved, but `approval.requested` carries `supersedes_operation_id` and the timeline marks it as a retry | The owner's decision 2 says "everything"; the evidence checks are unchanged |
| D9 | Any switch to a looser mode (including at task creation and when changing the project default) needs a backend confirmation flag; tightening does not | PRL-4, adversarial review A3 |
| D10 | `pr_merge` (host_policy) is auto-approved in skip mode (alpha implements no merge, CONVENTIONS §6 item 8, so D10 can only trigger once a merge exists, in V1) | The owner's decision 2 says "everything"; PRD line 38 "no auto-merge" is amended by ADR-0007 to "needs a human by default; skip mode lets AgentDock merge a PR to the default branch without a per-request confirmation"; a merge still needs someone or a flow to start it, and the evidence checks are unchanged |
| D11 | `branch_delete` and `worktree_remove` cleanup approvals raised after a task is terminal (the store's ended-task branch, `crates/agentdock-store/src/projector/lifecycle.rs` about 1441–1458) show a card: a terminal task cannot switch its mode, so "switch back at any time" would not hold for irreversible cleanup (#37 is V1; alpha does not reach it). Mechanism: `ModeInputs.task_terminal` and `operation_kind` (read in the `record()` tx) for `apply_mode`, and store rule M2 (a skip approval is refused on a terminal task) as the second wall; tests `skip_terminal_cleanup_asks` and the M2 pair of PR 1c; mutation M-19 | Keeps the owner's decision 3 true |

### Documents changed by PR 0

Rule for every edit: the merged text stays; add a "superseded by ADR-0007" or "Note 2026-12-18" annotation next to it (repo convention, nothing is deleted).

- **New** `docs/decisions/0007-approval-modes.md`: the three modes, `builtin.mode.skip_confirmations`, store rules M1–M6, the agent stays in its normal mode, the five guarantees of skip mode and its best-effort rules (O16), the host-operation checks that do not change (evidence, head binding, consume at Start, unknown is never auto-reconciled, a crash is never replayed), and the final answers to O1–O16. Partially supersedes:
  - ADR-0002: APR-1 "never approve" now applies to extensions only; the APR-10 default ask set applies to `ask` / `auto` only; PRL-1 (line 150) becomes "needs a human by default; skip mode is the user's advance authorization". APR-11 still holds. PRL-4 holds for a task's own mode (tightening applies at once, loosening needs confirmation); the project default deviates from it (D2: a change reaches only tasks created afterwards; ADR-0002 PRL-4 Note added by P2-11, PR #263).
  - ADR-0003: the user-only definition at line 69 becomes "user-only in `ask` / `auto` modes"; the table at line 98; the "user-only approvals" guarantee sentence at line 91 gets the same note; open question 7 (line 143) is closed.
  - ADR-0007 states what skip mode **approves**, not only what it keeps: writes and link escapes outside the worktree (also into other tasks' worktrees) that arrive as agent permission requests, force push, branch deletion and merge (its §4).
- **Contracts** (text in PR 0, schema and validator in PR 1b / 1c): `docs/contracts/checkpoint-and-replay.md` lines 79–95, `docs/contracts/acp-capabilities.md` line 95, `docs/contracts/README.md` line 61.
- **Principles**: `docs/PRD.md` lines 38, 58, 99, 106, 109; `docs/architecture.md` line 98; `docs/tasks/CONVENTIONS.md` line 144 (and the line-137 cross-reference); `docs/tasks/P5-5-windows-path-acceptance.md` D (link escapes), `docs/tasks/README.md` real-use alpha table row 9 and G7 ("link escapes never auto-approved" and "no cross-task access" hold in `ask` / `auto`; skip follows ADR-0007); notes on `docs/contracts/state-machines.md` line 143, `docs/tasks/P7-2-commit-push-pr.md` line 17 and the README line "merge stays user-only"; `docs/architecture/project-policy-file.md` lines 22–25 (note: tier 3 / 4 cap the mode at `auto`).
- **UX**: `docs/ux/states-and-indicators.md` §9 lines 145, 176 and 183 (the persistent "AgentDock still asks before the operations it performs itself" text and rule 6 hold in `ask` / `auto`; in skip the text says AgentDock approves them on the user's behalf and records each one); `docs/ux/acceptance-criteria.md` UX-76 (the Policy-not-enforced indications must show in all three modes; only the sentence "AgentDock still asks before the operations it performs itself" is replaced in skip by the UX-96 wording) and UX-78 ("in every mode" becomes "in ask and auto modes"); three new criteria **UX-96, UX-97, UX-98** (the draft proposed UX-79–81, but UX-80 and UX-81 already exist on main and UX-79 is not used in the table; the new rows take the next free numbers after UX-95): UX-96 persistent mode chip and skip-mode banner, UX-97 loosening confirmation with Cancel as the default button, UX-98 mode switches and automatic approvals are written to the timeline; `docs/ux/README.md` line 69; one blanket note on `docs/contracts/checkpoint-and-replay.md` lines 80–82 and 93 and `docs/contracts/README.md` line 54 ("user only" holds in `ask` / `auto`).
- **P4-7**: lines 55 (non-goal), 549 (A8), 643 and 648 (reviewer checklist) get a note "three approval modes come from P4-8, not in P4-7's scope; P4-7 itself still has no bypass switch". P4-7's code invariants are unchanged.
- **Task index** `docs/tasks/README.md`: index row, dependency graph, wave table, "Not yet covered", open questions, G5 and G7 wording. G5 (human confirmation before a PR) now reads "verified in `ask` and `auto` modes; in `skip_confirmations` the user's advance authorization replaces the per-request card and every approval is recorded as `approval.resolved{actor: policy, approval_mode}`". G7's "Proven by" gains P4-8.
- **TLA**: `docs/verification/tla/README.md` line 101, the `GrantApproval` row, gets "mode-driven policy approval; the model does not separate actor, class or mode and does not cover mode switching".

### What AgentDock guarantees in skip mode (O16)

Only these five, each something AgentDock does itself, with a mechanism and a named test (ADR-0007 §4 and its Guarantees table):

1. **AgentDock's own guarded `default_branch_push` needs a person in every mode** (X1, OQ-7): `ModeInputs.operation_kind` (PR 2a adds the field, PR 3d passes it on the guarded path) and store rule M3 (PR 1c); the `apply_mode` arm `operation_kind == Some(OperationKind::DefaultBranchPush)` → card in every mode and the tests `skip_default_branch_push_asks` and `m3_skip_approval_of_default_branch_push_refused` are written by P2-11 PR 8a (PR #263), where the kind first exists (§2, §6 PR 1c and PR 3d).
2. **Question cards and choice-shaped requests stay cards** (owner decision 2, O5): a question is a card in every mode; a Q-shaped request is a card when the **effective** mode (after `effective_mode`) is skip; Q-shape (§5) and store rule Q1; tests `skip_choice_shaped_asks`, `skip_switch_mode_asks`, `policy_approves_question_skip`, `policy_approves_question_ui_auto`. Before P4-5a nothing produces question cards; if S0 finds a missed clarification question, P4-5a comes first.
3. **The current mode is always shown, with the reason for a downgrade** (O15): `TaskView.effective_approval_mode` and `approval_mode_downgrade`; tests `task_view_downgrade_values`, `approval_mode_chip_uses_agentdock_label`, `downgrade_chip_label_per_value`.
4. **Every automatic approval is recorded** as `approval.resolved{actor: policy, approval_mode}` before the agent is answered; `policy_rule_id` is `builtin.mode.skip_confirmations`, or the `ui.auto.*` / user-written Allow rule that approved it (decision table, unchanged from P4-7): tests `skip_approval_is_written_by_policy_actor`, `skip_force_push_writes_policy_mode_event`, `skip_ui_auto_approval_records_policy_and_mode`, M-13.
5. **After a switch back to `ask`, later requests are handled as `ask`**: the mode is read inside the `record()` transaction (M-6); tests `switch_back_to_ask_next_request_asks`, `prepare_then_switch_uses_new_mode`. Approved requests are not withdrawn.

In skip mode the agent can do anything its runtime can do. AgentDock's refusal rules (structural denials, control files, the user's hand-written Deny rules, a card when AgentDock cannot see clearly, `policy.json` change detection) are best effort and are not guaranteed to stop any particular operation.

### Best-effort rules (kept as designed, not guarantees)

AgentDock tries to refuse, or to show a card. Each rule below has a test that it works on normal input (§6); none is a guarantee, and §6 has no test that claims a rule stops a way around it. Known ways around them include commands AgentDock cannot recognize, relative paths with `..`, 8.3 short names, links, and running outside the worktree.

- **A card when AgentDock cannot see clearly** (`paths_unchecked`, O10, O13): every case of the §4 table, in all three modes.
- **`policy.json` change detection** (O10, O14, O15): `Ignored`, deleted or changed outside AgentDock lowers skip to `auto` until the user confirms on screen.
- **Control files** (O11): a write, delete or move path, as the request names it, under the app data root (`policy.json`, `policy.ack.json`, the event database) is the structural denial `ControlFile`.
- **Structural path denials** (O3, D7): `DeleteRoot` refuses deleting this task's worktree root itself; main's `path_scope.rs` checks containment first, so deleting a folder above the worktree root, or the user's project folder (`local_path`), is a scope-only `OutsideRoots` and is approved.
- **The user's hand-written Deny rules and reviewer read-only** (O3): `user_deny_rule` for the class or the base class comes before every skip approval (§5).
- **X2** (O9): an agent's own ordinary `git push` that the classifier recognizes as `git_push` shows a card in a `pr_required` project.
- **`allow_always`-only requests** (O4) and **AgentDock's own terminal-task cleanup** (D11) show a card.
- **AgentDock's own checks keep running** (O1, O2b): `commit_all`, `SensitiveFilesInRange`, `WorkspaceScope`, `SecretPath`; they bind only AgentDock's own commit, push and file interface.

### What skip mode approves (stated, not only what it keeps)

Because the owner's decision 2 says "no exception", a skip-mode task approves, per request and recorded: writes and link escapes (junction or symbolic link) outside the worktree, including into other tasks' worktrees, when they arrive as agent tool permission requests (scope-only path denials and path `Ask`, for example 8.3 short names); deleting a folder above this task's worktree root or the user's project folder (`local_path`), also when AgentDock can see the path (an ACP `delete` location or `rm -rf <project folder>`; both are scope-only); the agent's own force push (O8); in a tier-0 `direct` project the agent's own push to the default branch (O8, from V1); branch deletion and `worktree_remove` that the agent requests, `destructive_command` (for example `rm -rf`, `git reset --hard`, `git clean -fdx`), `config_write`, `external_write`, `pr_write`, a merge (D10, V1), `secret_read` (O2a) and any command the classifier cannot recognize (`unclassified` that is not `paths_unchecked`; such a command can rewrite or delete `policy.json`, the event database or the user's project folder (`local_path`), O12). It does not approve the five guarantees above, and it tries not to approve the best-effort rules above; it is evaluated as `auto` while `policy.json` is unreadable, deleted or changed outside AgentDock (O10, O14). Documents that claim otherwise (P5-5 D, README alpha table row 9 and G7, PRD line 106, `states-and-indicators.md` lines 145, 176, 183, UX-76) get a note: the claim holds in `ask` and `auto`.

An agent's push that the classifier does not recognize as `git_push` (an unrecognized program, or a path the scope only `Ask`s about or refuses with a scope-only reason such as `OutsideRoots`, for example a working directory or a location outside the worktree, which makes the request `unclassified`, `classify.rs` 1863–1867 and 2335–2341) is approved as any `unclassified` request that is not `paths_unchecked`; X2 applies only to a push the classifier recognizes.

### Known limitations (the screen and the release notes say so)

- Programs the agent runs inside its own process (npm scripts, shell child processes) were never intercepted by AgentDock, in any mode.
- **Unrecognized commands are approved in skip mode (O12).** A permission request that the classifier makes `unclassified` without `paths_unchecked` (a program not in its list, `python -c`, `cmd /c`, a command string with `%` or cmd special characters on Windows, a PowerShell subexpression, a wildcard write, a `rawInput` field outside the known list; `classify.rs` header lines 29–55 and `classify/rules.rs` 820; a command string that AgentDock does not tokenize and that contains `~` or braces is `paths_unchecked` instead, §4) carries no path that AgentDock checks. Skip mode approves it, and it can delete the user's project folder (`local_path`) or rewrite or delete `policy.json`, `policy.ack.json` and the event database (P4-7 line 95 says the same for `command`).
- **The `policy.json` change detection is best effort (O14).** It compares digests at each request, each batch recompute and each TaskView read; it does not watch the file. An unrecognized command can rewrite `policy.json` and `policy.ack.json` together so that the digests match, and then nothing is detected. Requests approved before a change is seen are not withdrawn.
- **The path rules see the path as the request names it.** A relative path with `..` above the working directory is a scope-only `ParentEscapesRoot` and is approved; an 8.3 short name is a path `Ask` and is approved; the control-file rule does not resolve links or short names into the app data root; a command run from a directory outside the worktree is `unclassified` and approved. Limitation tests: `skip_delete_worktree_parent_approved_limitation`, `unrecognized_program_is_not_paths_unchecked` (§6 PR 3e).
- **Agent settings in the worktree are not protected in skip mode.** A write to `.claude/settings.json` or another agent configuration file in the worktree (`unclassified`, "writes protected configuration", `classify.rs` 2344–2356) is approved in skip; a later session of that agent may start in its own bypass mode, whose requests no longer reach AgentDock.
- In skip mode the P4-5b denial limit almost never triggers; the remaining denial sources (D7), when they repeat, still go to SafetyPause (`crates/agentdock-orchestrator/src/tasks/mod.rs:218–227`); that is a pause, not a card. Whether an expiry counts as a denial is defined by P4-5b.
- The `ui.auto.*` switches have no event (P4-7 Q4), so an `auto` approval cannot reconstruct the switch state at the time; only `policy_rule_id` remains.
- Before P4-5a there is no real question-card recognition (O5).
- Installing an older AgentDock cannot misread the mode: the store refuses to open a database with a newer schema (`crates/agentdock-store/src/error.rs:10`, `open.rs:49`), and unknown event types are rejected (`apply.rs:315`).

## 2. Prerequisites and parallel work

- Prerequisites: P4-7 (PR 3c, the `exclude_from_auto` of Q5, is merged; #257 = P4-7 PR 5a and P4-7 PR 5b are not merged yet; P4-8 PR 5b waits for #257).
- **S0 measurement (must be done before PR 3a merges; the result goes into the PR 3a description)**: run the Claude Code and Codex adapters once each and trigger (1) a clarification question when the requirement is unclear (Claude Code AskUserQuestion, ExitPlanMode plan confirmation), (2) an ordinary edit / execute. Record whether each goes through `session/request_permission`, the `kind` and number of `options`, and whether `allow_once` is offered. Use the result to confirm that the Q-shape rule of §5 catches every question and does not catch ordinary edit or execute requests; if it misses a question, O5 becomes B (P4-5a first). For that branch: P4-5 keeps `question_requests` off for the four alpha adapters (claude, codex, gemini, grok), so finishing P4-5a alone does not make them produce `request_kind = question`; B therefore also needs `question_requests` turned on for the measured adapter (which overturns that P4-5 non-goal and is an owner decision) or another approach. Currently **unverified**.
- PR 0 is the owner-approved ADR (O7, done). PR 1a does not depend on PR 0 and can go at any time.
- PR 5b starts from a fresh main after #257 merges; it is not stacked on #257.
- Interface to P4-5a: when P4-5a ships, `request_kind == Question` replaces the Q-shape as the source of the question flag (Q-shape stays as a second line of defence); the store rule of PR 1a was already a prerequisite of P4-5a.
- Interaction with P2-10b (wave 14, writes the project tier): the tier cap of D3 only triggers after P2-10b merges.
- Cross-packet requirements from P2-11 (workflow profiles; packet added by PR #263, not on main yet; until it merges X1 has only store rule M3's text here and no test) (X1 is an owner decision, OQ-7; X2 is an owner decision, O9; its mapping to source `acp_permission` and class `git_push` is the coordinator's reading of the owner's "an agent's own ordinary `git push`", listed in README item 43):
  - **X1** (Owner decision 2026-12-18, OQ-7 = A): the M3 exception ("policy may approve human-only kinds in skip mode") excludes `default_branch_push`; that kind is human-only in every mode. See the decision-table row and store rule M3. **Who writes what:** this packet writes M3's exclusion (PR 1c), the field `ModeInputs.operation_kind` (PR 2a) and passes it on the guarded path (PR 3d); P2-11 PR 8a adds `OperationKind::DefaultBranchPush` and writes the `apply_mode` arm and both X1 tests. So P2-11 PR 8a needs P4-8 PR 1c, PR 2a, PR 3a and PR 3d; P2-11 §2 and the README wave table say the same.
  - **X2** (Owner decision 2026-12-18, O9): a request whose source is `acp_permission` (a command the agent runs itself, classified as `git_push`) is not auto-approved when the effective delivery is `pr_required`; in skip mode it shows a card (not a refusal; a best-effort rule, O16). It does **not** apply to `host_policy` pushes: AgentDock's own push of the task branch to open a PR is approved in skip as the decision table says. It applies only to a push the classifier recognizes as class `git_push`; a force push (class `force_push`, O8) and an unrecognized program are not covered. `ModeInputs` carries `source` and `delivery_pr_required`. **Fail closed:** a Legacy task, an unreadable workflow, a read error, and every project during alpha.2 (P2-11 PR 4a is V1, so no workflow exists yet) count as `pr_required`, so `delivery_pr_required` is the constant `true` in alpha.2: every `git push` the agent runs itself that the classifier recognizes as `git_push` shows a card in skip mode, including a push of the task branch. Alpha.2 tests only the constant `true`; Legacy and unreadable cases are tested by P2-11 PR 4a, where the read exists.
  - If P2-11 merges first, these items are applied when PR 2a, PR 3a and PR 3d of this packet are written; if this packet merges first, P2-11 syncs to it.
  - **`TaskCreatedPayload`**: both packets add a field (`approval_mode` here, `workflow` in P2-11) and a static scan of struct literals. The packet whose constructor change merges second makes the one required constructor take both fields, and the two scans become one test with one rule (the struct definition and `impl ... for TaskCreatedPayload` lines are not literals; files under a `tests/` directory and code inside a `#[cfg(test)]` module are test code; `src/bin/` is non-test code).

## 3. Files

Per CONVENTIONS rule 6, re-run these searches on the current main before implementing and update every hit:

```bash
rg -n "TaskCreatedPayload|auto_resume_policy" crates docs/contracts
rg -n "TaskCreatedPayload \{|TaskCreatedPayload::new" crates src-tauri
rg -n "ApprovalRequestedPayload \{|ApprovalResolvedPayload \{" crates src-tauri
rg -n "PathVerdict \{|Classification \{" crates src-tauri
rg -n "TaskRow \{|ProjectRow \{|NewTask \{|TaskView \{|ProjectView \{" crates src-tauri
rg -n "WorkspaceScope::new" crates src-tauri
rg -n "policy_tier_changed|PolicyTierChanged" crates docs/contracts src src-tauri
rg -n "human_only_kind|human_only_class" crates docs/contracts
rg -n "request_kind" crates src docs/contracts
rg -n "resolve_locked\(|resolve_in_tx\(" crates/agentdock-orchestrator
rg -n "fn task_create|taskCreate\(" src-tauri src
rg -n "DenyReason::" crates
rg -n "IpcErrorCode|_ERROR_CODES" src src-tauri
rg -n "approval_mode_stale|task_terminal" src src-tauri
```

Crate deps used: agentdock-core: serde, serde_json; agentdock-policy: agentdock-core; agentdock-store: agentdock-core, rusqlite; agentdock-orchestrator: agentdock-core, agentdock-policy, agentdock-store; src-tauri: agentdock-orchestrator, agentdock-core, serde, tauri

**Contract and core** (PR 1a, 1b-1, 1b-2, 1c)

- Modified: `docs/contracts/schema/agentdock.schema.json` (`ApprovalMode` `$defs`, the event list near line 700, `task.created`, the two new events, `approval.resolved.approval_mode`, the if/then near line 1482), `docs/contracts/validate_fixtures.py` (around lines 266–269 and 1174–1177; new M1–M6 and Q1), `docs/contracts/generate_fixtures.py`.
- New: `docs/contracts/fixtures/16-approval-modes.jsonl` and `docs/contracts/fixtures/16-approval-modes.expected.json`.
- Modified: `crates/agentdock-core/src/enums.rs` (`ApprovalMode`, event types near line 406), `crates/agentdock-core/src/payload/task.rs` (lines 57–72, 191–197), `crates/agentdock-core/src/payload/project.rs`, `crates/agentdock-core/src/payload/approval.rs` (lines 36–59, 122–136), the `EventBody` registration, `crates/agentdock-core/tests/payload_rules.rs`, `crates/agentdock-core/tests/fixtures_payload.rs`.
- PR 1b-1, the 21 `TaskCreatedPayload { .. }` struct literals of `ec321a4` (the search above gives 23 hits; the two in `payload/task.rs` are the struct definition and `impl PayloadRules`), each given `approval_mode: None, approval_mode_source: None`: the production writer `crates/agentdock-orchestrator/src/tasks/mod.rs` 556 and the store bin `crates/agentdock-store/src/bin/agentdock-store-append-loop.rs` 35 (both switched to `TaskCreatedPayload::new` by PR 3b-2); `#[cfg(test)]` code in `crates/agentdock-orchestrator/src/session_runtime.rs` 2627, `src-tauri/src/commands/attention.rs` 102, `src-tauri/src/commands/changes.rs` 632 and 824, `src-tauri/src/commands/checks.rs` 555, 709 and 829, `src-tauri/src/commands/update.rs` 379; integration tests `crates/agentdock-orchestrator/tests/approvals_adversarial.rs` 192, `crates/agentdock-orchestrator/tests/check_events.rs` 299, `crates/agentdock-orchestrator/tests/common/mod.rs` 313, `crates/agentdock-orchestrator/tests/project_service.rs` 491, `crates/agentdock-orchestrator/tests/publish_push.rs` 266, `crates/agentdock-orchestrator/tests/review_events.rs` 85, `crates/agentdock-orchestrator/tests/task_flow.rs` 1974, `crates/agentdock-store/tests/append_seq.rs` 59, `crates/agentdock-store/tests/lock_and_migrate.rs` 43, `crates/agentdock-store/tests/store_recovery_stateful.rs` 23, `src-tauri/tests/check_view_fixture.rs` 212. The test sites keep the old format for good (test code is exempt from the scan). Re-run the search on the current main.
- The other structs that a PR of this packet gives new `pub` fields, with their struct literals at `ec321a4` (the searches above; a literal outside the PR's own files is listed here so the PR compiles on its own, CONVENTIONS rule 2). Each site gets the new fields as `None` / `false` / the old value, with no logic change, unless the row says otherwise:
  - PR 1b-1, `TaskRow` and `ProjectRow` (the new mode columns): `crates/agentdock-store/src/projector/mod.rs` 214, `crates/agentdock-store/src/projects.rs` 47, and the `#[cfg(test)]` literal `src-tauri/src/commands/update.rs` 583.
  - PR 1b-2, `ApprovalRequestedPayload` (`recompute: None, supersedes_operation_id: None`): `crates/agentdock-orchestrator/src/approvals.rs` 1659 (`prepare`; PR 3a fills `recompute`), `crates/agentdock-orchestrator/src/guarded.rs` 511 (PR 3d fills `recompute`), `crates/agentdock-orchestrator/tests/common/mod.rs` 829.
  - PR 1c, `ApprovalResolvedPayload` (`approval_mode: None, mode_change_seq: None`): `crates/agentdock-orchestrator/src/approvals.rs` 1217 (the `resolved()` helper; PR 3a passes the mode on the ACP path, PR 3d on the guarded path, PR 3b `mode_change_seq`), `crates/agentdock-store/src/recovery.rs` 89 (recovery writes only `invalidated`, so it stays `None`), `crates/agentdock-orchestrator/tests/common/mod.rs` 881 and 923.
  - PR 2b, `PathVerdict.deny_scope_only`, and PR 2c, `PathVerdict.deny_control_file` (both `false` at these sites): `crates/agentdock-orchestrator/src/approvals.rs` 1444 (`classify_checked`'s `None` branch; PR 3e owns its logic) and the `#[cfg(test)]` literals of `crates/agentdock-policy/src/rules.rs` 696, 776, 800, 903, 1090, 1094, 1139.
  - PR 2d, `Classification.paths_unchecked` and `base_class`: the only literals are in `crates/agentdock-policy/src/classify.rs` (2282, 2297, 2439), the PR's own file.
  - PR 3b-2, `NewTask` (`crates/agentdock-orchestrator/src/tasks/mod.rs` 122; the packet's "optional mode", `approval_mode: None` at these sites): `src-tauri/src/commands/tasks.rs` 392 (`task_create`; PR 4 passes the mode) and `crates/agentdock-orchestrator/tests/task_flow.rs` 367, 683, 1050.
  - PR 4, `TaskView` and `ProjectView`: the literals are in the PR's own files, `src-tauri/src/commands/tasks.rs` 326 and 684 and `src-tauri/src/commands/projects.rs` 36, 164 and 174.
  - `ModeInputs` and `FinalDecision` are new in PR 2a and have no literal on main; `FinalDecision` has a private field, so it has no literal outside `mode.rs`.

**Store** (PR 1a, 1b-1, 1b-2, 1c)

- New: `crates/agentdock-store/src/migrations/0007_approval_mode.sql` (takes the next free number when it merges).
- Modified: `crates/agentdock-store/src/projector/apply.rs` (`task_created` line 350 writes `approval_mode` and `approval_mode_source`; `project_registered`, lines 272–288, writes `approval_mode = 'auto'` so rebuilds do not leave NULL; two new apply functions added next to the existing event arms; the `approval.resolved` UPDATE at lines 648–657 is not the place for them), `crates/agentdock-store/src/projector/lifecycle.rs` (lines 67–85, new event rules near line 403, M1–M6 and Q1 at lines 1490–1545), `crates/agentdock-store/src/projector/mod.rs` (`TaskRow`, lines 91–103), `crates/agentdock-store/src/projects.rs` (`ProjectRow`, lines 14–25; plus a new **Tx-level** read of the task mode and project tier, because `Store::policy_tier_for_task` (`projects.rs` 89) takes the store lock itself and must not be called inside `record()`'s tx), `crates/agentdock-store/tests/contract_mutations.rs` (e13 line 207, b3a line 229, `policy_answers_question` near line 2450), `crates/agentdock-store/tests/contract_fixtures.rs`, `crates/agentdock-store/tests/project_registry.rs`.

**Policy** (PR 2a–2d)

- New (PR 2a): `crates/agentdock-policy/src/mode.rs` (`apply_mode`, `FinalDecision`, `ModeInputs` and their unit tests; PR 2b adds `effective_mode`).
- Modified: `crates/agentdock-policy/src/rules.rs` (PR 2b: `PathVerdict`, lines 117–137), `crates/agentdock-policy/src/path_scope.rs` (PR 2b: `DenyReason::is_scope_reason`, lines 141–156; PR 2c: new structural `DenyReason::ControlFile` and the protected roots of the scope, set by a new builder so the other `WorkspaceScope::new` callers of the search above stay unchanged, checked between step 2 and step 3 of `decide`: the app data root (`data_dir`), checked for `PathIntent::Write` and `PathIntent::Delete` (move sources are deletes, `classify.rs` 72–74) and for both paths of a move, not for reads, on the lexically normalized path that step 2 of `decide` builds (lines 252–264); the other steps of `decide` and their order stay as on main (containment at step 4, then the `DeleteRoot` rule of step 5, which therefore refuses the root itself and a link whose target is a root or an ancestor of one, not a folder above the root). So `policy.json`, `policy.ack.json` and the event database are covered when the request names them. Best effort (O16): there is no resolved-path comparison, so 8.3 short names and links into `data_dir` are known ways around it, and a relative path with `..` above the working directory is refused at step 1 as a scope-only `ParentEscapesRoot`; tests `write_under_app_data_is_control_file`, `read_of_app_data_file_is_not_control_file`), `crates/agentdock-policy/src/classify.rs` (PR 2d: new `Classification.paths_unchecked`, set at every `classify.rs` site of the §4 table "`paths_unchecked` sites" through one helper, and `Classification.base_class`, the class before the path-check escalation at 2335–2341), `crates/agentdock-policy/tests/classify_cases.rs` (PR 2d: `paths_unchecked_cases`, `paths_unchecked_sites_match_table`, `base_class_is_class_before_path_escalation`), `crates/agentdock-policy/src/rules_edit.rs` (PR 2b: new `policy_file_health`, O14, next to `load_with_digest` at 100–113), `crates/agentdock-policy/src/lib.rs` (export).

**Orchestrator** (PR 1c test, PR 3a–3e)

PR split of these files (the struct-literal fields of PR 1b-2, 1c, 2b and 2c listed under "Contract and core" come first and change no logic): PR 3a `approvals.rs` `prepare` / `record` on the ACP path (the `resolve_locked` signature is unchanged; `guarded.rs` gets only PR 1b-2's literal fields, its logic is not touched before PR 3d), with tests in `approval_modes.rs` and `approvals_adversarial.rs`; PR 3d `guarded.rs` (mode, tier and terminal state in the tx, `apply_mode` with `source = HostPolicy`), `user_deny_rule` in `prepare`, and the `resolve_locked` / `resolve_in_tx` signature in `approvals.rs` (only `FinalDecision`, which `guarded.rs` 601 and `approvals.rs` 1975 and 2141 then pass), with the compile-time negative fixture and `decide_call_sites.rs`; PR 3c the `load_with_digest` reads, `policy.ack.json`, `save_policy_settings` and `acknowledge_policy_file`; PR 3e `classify_checked` / `scope_of`; PR 3b `set_mode`, `projects.rs` and `tasks/mod.rs`; PR 1c adds `old_format_task_policy_decisions_accepted_after_m4` to `approvals_adversarial.rs` and otherwise only the `ApprovalResolvedPayload` literal fields.

- Modified: `crates/agentdock-orchestrator/src/approvals.rs` (`prepare` lines 1549–1687 computes only the base decision and `ModeInputs`; `handle_permission` lines 1899–1980; `record` lines 2276–2341 reads the mode, the tier and `policy.ack.json` in the tx, computes the `policy.json` health from the digest `prepare` read, and applies them; `classify_checked` lines 1433–1452 sets `paths_unchecked` in its `None` branch (`scope_of`, 1419–1427); `prepare` reads `policy.json` once with `load_with_digest` (through `RuleSource::load`, lines 1461–1508, which on main calls `load_policy` at 1492 and is called by `prepare` at 1600) and keeps the rules, the `PolicyStatus` and the digest of that one read with its prepared request, so the base decision, `user_deny_rule` and the health all come from the same bytes; `record` does not read `policy.json` again (§5); `resolve_locked` (`approvals.rs` 1983) and `resolve_in_tx` accept `FinalDecision` (PR 3d); `save_policy_settings` (1762–1840) writes `policy.ack.json` after a successful save; new `set_mode` and `acknowledge_policy_file`), `crates/agentdock-orchestrator/src/guarded.rs` (lines 577–606: inside `self.lock` and before `run_tx`, `execute_guarded` reads `policy.json` once with `load_with_digest` through the rule source, in place of `rules.load()` at 587, and takes the rules, the `PolicyStatus` and the digest from that one read; inside the tx it reads the mode, the tier and `policy.ack.json`, then calls `policy_file_health`, `effective_mode` and `apply_mode` with `source = HostPolicy`; the decision is computed from that read and is not re-read), the task creation service (`crates/agentdock-orchestrator/src/tasks/mod.rs`, PR 3b-2: `TaskService::create`, literal at 556, calls `TaskCreatedPayload::new`; `NewTask` (`tasks/mod.rs` 122) gets an optional mode), `crates/agentdock-store/src/bin/agentdock-store-append-loop.rs` (PR 3b-2: `TaskCreatedPayload::new(.., ApprovalMode::Auto, ApprovalModeSource::Explicit)`; it writes only `task.created`), `crates/agentdock-orchestrator/src/projects.rs` (project service), `crates/agentdock-orchestrator/tests/decide_call_sites.rs`, `crates/agentdock-orchestrator/tests/approvals_adversarial.rs`.
- New: `crates/agentdock-orchestrator/tests/approval_modes.rs`.

**Tauri and frontend** (PR 4, 5a, 5b)

- Modified: `src-tauri/src/commands/tasks.rs` (lines 364–380: `task_create` requires the mode plus `confirm_loosening`; new `task_set_approval_mode` with `dry_run`; `TaskView` gains the mode fields), `src-tauri/src/commands/projects.rs` (new `project_set_approval_mode`), `src-tauri/src/commands/policy_settings.rs` (new `policy_file_acknowledge`, next to `policy_settings_save` at 65), `src-tauri/src/bootstrap.rs` (new `POLICY_ACK_FILE_NAME = "policy.ack.json"` next to `POLICY_FILE_NAME` at 38, passed to `ApprovalService` next to the policy path at 118).
- Modified (CONVENTIONS rule 8, three registrations): `src-tauri/build.rs`, `src-tauri/capabilities/default.json`, `src-tauri/src/lib.rs`, `src-tauri/tests/command_registration.rs`; `src/ipc/contract.ts`, `src/ipc/contract.test.ts` and the IPC fixtures under `src-tauri/tests/fixtures/ipc/`.
- Modified: `src/ipc/tasks.ts` (lines 22–30, 70), `src/ipc/projects.ts` (lines 15–22), `src/components/CreateTaskForm.tsx` (lines 197–243), `src/DesktopApp.tsx` (lines 318–324), `src/components/ProjectList.tsx` (lines 81–84), `src/i18n/messages.ts` (en and zh), `src/styles.css`, and the matching `*.test.tsx`.
- New: `src/components/ApprovalModeControl.tsx`, `src/components/ApprovalModeBanner.tsx`.
- PR 5a registers, in `docs/tasks/ui-mount-map.md` "Not yet covered", that the Policy-not-enforced note of #26 (UX F8, README V1 list) does not exist yet and must pick its sentence by AgentDock mode when it is built; PR 5a only adds the i18n key `approvalMode.policyNotEnforced.skipSentence` (en and zh).
- New (PR 5a): `src/components/PolicyFileConfirmDialog.tsx` (the O14 confirmation; it reads `policy_settings_load` and calls `policy_file_acknowledge`).
- PR 5b: #257's `src/components/PolicySettings.tsx` wording `approvals.scope.global` / `approvals.scope.outside` (`messages.ts` lines 413, 416, 1249, 1252 are line numbers on the #257 branch, not on `ec321a4`, where those lines hold other keys; re-find them after #257 merges); `src/components/TranscriptView.tsx` (on main since #208) and its test for the two new timeline rows (whether approval / task events are already rendered there is unverified; check before PR 5b starts).

## 4. Public types and signatures

```rust
// agentdock-core/src/enums.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode { Ask, Auto, SkipConfirmations } // Ord = looseness

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalModeSource { Explicit, ProjectDefault }

/// Why the effective mode is lower than the chosen one (O15); precedence Tier > PolicyFileIgnored > PolicyFileChanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModeDowngrade { None, Tier, PolicyFileIgnored, PolicyFileChanged }

// payload/task.rs
pub struct TaskCreatedPayload { // adds two fields to P2-2's struct
    // ...existing fields
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_mode: Option<ApprovalMode>,          // only for serde reading old events; None = old event = auto (D1)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_mode_source: Option<ApprovalModeSource>,
}
impl TaskCreatedPayload {
    pub fn new(/* existing parameters */, approval_mode: ApprovalMode, source: ApprovalModeSource) -> Self; // PR 1b-1; the constructor for new code; the mode is required (adversarial review A2). The fields stay `pub`, so the type does not enforce this: PR 3b-2, which switches `TaskService::create` and the store bin to `new`, adds the static scan `task_created_payload_built_only_by_new` (rule in §2 "`TaskCreatedPayload`": test code and the definition are exempt, `src/bin/` is not). Between PR 1b-1 and PR 3b-2 `TaskService::create` writes the old format (no mode, `approval_mode_source` NULL, exempt from M4)
}
pub struct TaskApprovalModeChangedPayload { pub from: ApprovalMode, pub to: ApprovalMode }

// payload/project.rs
pub struct ProjectApprovalModeChangedPayload { pub from: ApprovalMode, pub to: ApprovalMode }

// payload/approval.rs
pub struct ApprovalResolvedPayload {
    // ...existing fields
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_mode: Option<ApprovalMode>,   // required when the task's task.created carried approval_mode (approval_mode_source is not NULL) or the rule id is builtin.mode.skip_confirmations; an old task may omit it (M4); the store checks it equals the projected value
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_change_seq: Option<i64>,          // only present for a batch approval caused by a switch
}
// approval.requested gains an optional supersedes_operation_id (D8; host_policy only) and one optional object `recompute`
// (schema $defs ApprovalRecomputeInputs, the single source, CONVENTIONS rule 10 (a); written by the orchestrator's code, the event actor is unchanged:
// adapter for ACP requests, orchestrator for host operations). The existing ApprovalRequestedPayload.source: ApprovalSource (payload/approval.rs:39)
// and ApprovalRequestedPayload.operation_kind: String (payload/approval.rs:41, an OperationKind wire value for host_policy) are reused, not repeated here.
pub struct ApprovalRecomputeInputs {
    pub base_class: PolicyClass,          // class before the path-check escalation (user_deny_rule input)
    pub path_verdict: PathVerdictSummary, // host_policy requests carry PathVerdictSummary::default()
    pub paths_unchecked: bool,            // O13: any site of the §4 table below
    pub auto_exclusions: AutoExclusionsRecord,
    pub question_shaped: bool,
    pub acp_kind: Option<String>,         // the ACP tool kind (switch_mode is the Q-shape condition 3); AcpPermissionContext does not record it today
    pub delivery_pr_required: bool,
    pub mode_downgrade: ModeDowngrade,    // O15: why the effective mode was lowered when this request was recorded (informational; the batch recompute recomputes it)
}
/// Core mirror of agentdock-policy's PathVerdict (rules.rs 117–137) plus the two flags PR 2b and PR 2c add; agentdock-core cannot depend on agentdock-policy.
pub struct PathVerdictSummary { pub any_deny: bool, pub any_ask: bool, pub deny_scope_only: bool, pub deny_control_file: bool }
/// Core mirror of agentdock-policy's AutoExclusions (classify.rs 482–503); `kind` is the AutoKind wire name.
pub struct AutoExclusionsRecord { pub kind: String, pub runs_git: bool, pub delete_or_move: bool, pub secret_read: bool, pub diff_not_allowed: bool }

// agentdock-policy/src/mode.rs
pub const BUILTIN_MODE_SKIP: &str = "builtin.mode.skip_confirmations";

pub struct ModeInputs {
    pub class: PolicyClass,
    pub base_class: PolicyClass,   // see ApprovalRecomputeInputs
    pub question: bool,            // request_kind == Question (always false before P4-5a)
    pub question_shaped: bool,     // §5 Q-shape
    pub source: ApprovalSource,    // existing type; X2 applies only to the ACP source
    pub operation_kind: Option<OperationKind>, // host_policy only; D11 (BranchDelete / WorktreeRemove); X1 (DefaultBranchPush): variant and arm written by P2-11 PR 8a
    pub task_terminal: bool,       // read in the record() tx; D11
    pub delivery_pr_required: bool,// X2 input; true when delivery is pr_required or cannot be read (fail closed; the constant true in alpha.2)
    pub paths_unchecked: bool,     // O10, O13 (the sites of the table below)
    pub user_deny_rule: Option<String>, // first user-written Deny rule found for `class` OR `base_class`, evaluated ignoring the path verdict
    pub allow_once_offered: bool,  // AcpPermission: judged on the options that were recorded (P4-7 A10); HostPolicy: always true (scope `once`, no ACP options)
    pub path_deny_scope_only: bool,// every deny reason is scope-type (the same field as PathVerdict.deny_scope_only)
    pub path_deny_control_file: bool, // a path is ControlFile (§3: a write, delete or move path under data_dir, as named) (O11, best effort)
    pub deny_rule_id: Option<String>, // rule id when base is Deny
}

pub struct FinalDecision(PolicyDecision); // private field
impl FinalDecision {
    pub fn decision(&self) -> &PolicyDecision;
    pub fn expired() -> Self;              // for the expiry loop (no rule id)
    pub fn no_allow_option() -> Self;      // builtin.no_allow_option
}

/// The only function that produces a FinalDecision from an engine decision.
pub fn apply_mode(base: PolicyDecision, effective: ApprovalMode, inp: &ModeInputs) -> FinalDecision;

/// Lowers skip to auto: tier in {3,4} (the caller passes Tier4 when the tier read failed, D3), then policy.json Ignored, then changed (O10, O14).
/// Returns the reason as well (O15). ask and auto are returned unchanged with ModeDowngrade::None.
pub fn effective_mode(mode: ApprovalMode, tier: PolicyTier, policy_file: PolicyFileHealth) -> (ApprovalMode, ModeDowngrade);

// agentdock-policy/src/rules_edit.rs (O14)
pub enum PolicyFileHealth { Ok, Ignored, Changed }
/// Ignored when the load status is PolicyStatus::Ignored; Changed when `ack` is None (ack file missing, unreadable or malformed)
/// or differs from `current` (a deleted policy.json has digest "absent"); Ok otherwise. Pure.
pub fn policy_file_health(status: &PolicyStatus, current: &PolicyDigest, ack: Option<&PolicyDigest>) -> PolicyFileHealth;

// agentdock-policy/src/path_scope.rs
impl DenyReason { pub fn is_scope_reason(&self) -> bool; } // no wildcard arm: OutsideRoots | ResolvesOutsideRoots | ParentEscapesRoot -> true

// agentdock-orchestrator/src/approvals.rs
pub enum SetModeError { NotFound, Terminal, StaleFrom { current: ApprovalMode }, SameMode, LooseningNotConfirmed, Store(..) }
impl ApprovalService {
    pub async fn set_mode(&self, task: &TaskId, expected_from: ApprovalMode, to: ApprovalMode,
                          confirm_loosening: bool, dry_run: bool) -> Result<SetModeResult, SetModeError>; // dry_run writes no event and resolves nothing (step 2)
    /// O14: writes `policy.ack.json` with the current digest when it equals `expected`, else PolicyEditError::ChangedOnDisk. Single writer of that file
    /// together with save_policy_settings (static scan `policy_ack_single_writer`).
    pub async fn acknowledge_policy_file(&self, expected: PolicyDigest) -> Result<PolicySettingsView, PolicyEditError>;
}
pub enum SetModeResult { Applied(SetModeOutcome), Preview(SetModePreview) }
pub struct SetModeOutcome { pub mode_change_seq: i64, pub auto_resolved: u32, pub invalidated_grants: u32 }
pub struct SetModePreview { pub would_resolve: u32 } // fills the {n} of UX-97
// src-tauri (PR 4), IPC-only, serialized by this Rust type (CONVENTIONS rule 10 (a)); fixture src-tauri/tests/fixtures/ipc/set_mode_result.json
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SetModeIpcResult { Preview { would_resolve: u32 }, Applied { task: TaskView } }
```

```rust
// src-tauri commands (PR 4)
#[tauri::command] pub async fn task_create(.., project_id, adapter_id, objective,
    approval_mode: ApprovalMode, confirm_loosening: bool) -> Result<TaskId, IpcError>; // the mode is required; the return type stays TaskId as on main (src-tauri/src/commands/tasks.rs 364–369)
#[tauri::command] pub async fn task_set_approval_mode(.., task_id, expected_from: ApprovalMode,
    to: ApprovalMode, confirm_loosening: bool, dry_run: bool) -> Result<SetModeIpcResult, IpcError>; // dry_run: Preview {would_resolve}; otherwise the new TaskView
#[tauri::command] pub async fn project_set_approval_mode(.., project_id, expected_from: ApprovalMode,
    to: ApprovalMode, confirm_loosening: bool) -> Result<ProjectView, IpcError>;
#[tauri::command] pub async fn policy_file_acknowledge(.., digest: String) -> Result<PolicySettingsView, IpcError>; // O14; error `policy_changed_on_disk` (existing code, policy_settings.rs 27)
// TaskView gains approval_mode, effective_approval_mode and approval_mode_downgrade (ModeDowngrade; computed by the backend from the task mode,
// the project tier and policy_file_health when the view is read, O15); ProjectView gains approval_mode. src/ipc/contract.ts mirrors ModeDowngrade `as const`.
// Error codes: approval_mode_stale, approval_mode_same, approval_mode_loosening_not_confirmed, task_terminal
```

**`paths_unchecked` sites (O13; a best-effort rule, O16).** `paths_unchecked` is true when any of these is hit. Every case the owner listed in O13 is a row; the rows also name each place in the code where the case occurs. Line numbers are `origin/main` `ec321a4`. Each `classify.rs` row is a row of PR 2d's classify-level `paths_unchecked_cases` (flag true, and false for the normal form), written with the helper. Each named test of the table runs the real `classify` and `ApprovalService` (PR 3e), asserts the recorded `recompute.paths_unchecked == true`, and its precondition is that the same request in its normal form is approved in skip.

**Not `paths_unchecked`** (coordinator reading of the boundary between O12 and O13, not an owner decision): these reasons make a request `unclassified` and count as "AgentDock cannot recognize the request" (O12), so skip approves them unless another row of §5 applies: a program not in the known list (`classify/rules.rs` 820); interpreter code; a command string the tokenizer rejects for a character other than `~`, `{` and `}` (for example cmd special characters, quotes, `$`); a malformed `command` value (`classify.rs` 1912); a `rawInput` field outside the known list for its kind (`classify.rs` 1552, 1901, 2078, 2087, 2110, 2154, 2203: AgentDock does not know whether the field names a path); and the other command-shape reasons of `classify.rs` and `classify/rules.rs` (except an edit, move or delete that names no path and whose command yields no path, which is `paths_unchecked`, §4 table). Two reasons are paths AgentDock did see and checked, decided by the path verdict and `user_deny_rule` (§5): a path P4-1 answers with `Ask` or `Deny` (`classify.rs` 2333–2342) and protected configuration (2344–2356; for a diff, `is_policy_file` at 2420–2421).

| Case (O13) | Site at `ec321a4` | Test (PR 3e) |
| --- | --- | --- |
| no usable worktree: `scope_of` returns `None` and `classify_checked` returns `Unclassified` with an `Ask` verdict without checking any path | `approvals.rs` 1419–1427, 1442–1449 (the `None` branch sets `paths_unchecked`) | `skip_no_worktree_scope_asks` |
| a location that starts with `~` or contains braces | `classify.rs` 2322–2329 "path with a leading ~ or braces" | `skip_tilde_location_not_approved`, `skip_braces_location_not_approved` |
| an ACP `content` diff path (kind `edit`) that starts with `~` or contains braces: on main it only sets `diff_not_allowed` and the class stays | `classify.rs` 2419–2423 | `skip_diff_tilde_path_not_approved` (the diff path is `~/AppData/Roaming/dev.agentdock.desktop/policy.json` and the location `src/a.rs` is inside the worktree), `skip_diff_braces_path_not_approved` |
| a command string or an argv element that AgentDock does not tokenize and that contains `~`, `{` or `}`: the tokenizer's character allowlist rejects it (`classify/tokenize.rs` 111–113 and 127–132, raised at `classify.rs` 858–864 and 1929–1937), it is over 16 KiB (`classify.rs` 851, 1922) or nested deeper than the unwrap limit (855) | those sites; the check is on the text that was not tokenized | `skip_command_tilde_not_approved`, `skip_command_braces_not_approved`, `skip_argv_tilde_not_approved` (precondition: the same command with a plain relative path is approved in skip) |
| a working directory `rawInput.cwd`, `workdir` or `dir_path` that starts with `~` or contains braces: on main it is pushed with `is_location == false` (`classify.rs` 1867), so the check at 2323 skips it, and it is a JSON string, not command text, so the tokenizer row does not reach it. This row also covers a relative command path joined to that directory (`join`, 699–704; the command paths at 2276 and the directory, program and git checks are joined the same way and are pushed with `false` too): a command path cannot itself contain `~` or braces (the row above), so a joined path starts with `~` or has braces only when the working directory does | `classify.rs` 1862–1879 (the helper is called on the working directory value) | `skip_cwd_tilde_not_approved` (an `execute` with `rawInput` `{"command": ["rm", "policy.json"], "workdir": "~/AppData/Roaming/dev.agentdock.desktop"}`), `skip_cwd_braces_not_approved` (`workdir` `src/{a,b}`) (precondition: the same command with `workdir` `src`, a plain directory inside the worktree, is approved in skip) |
| a read / search `rawInput` glob or path with braces, a leading `~`, `..` or an absolute or drive prefix | `classify.rs` 1520–1525 | `skip_rawinput_glob_braces_not_approved` |
| a read or search with no path to check (no location and no named path field), or whose `rawInput` is not an object | `classify.rs` 2058–2062, 2049 | `skip_read_without_path_not_approved` |
| a malformed path field of `rawInput`, so its path is not checked: a read / search field (`rawInput field malformed`, 1559–1560), `new_path`, `file_path`, `path`, `notebook_path` or a move field (2093, 2138, 2161), `edits` (2102, 2121, 2128), `paths` (2174, 2179), `cwd` (1878), and a Codex `changes` value or entry (2194, 2242, 2258; an entry that is not an object is skipped with `continue` at 2189–2196, so its path is never handed to P4-1) | those lines | `skip_rawinput_path_malformed_not_approved`, `skip_changes_entry_malformed_not_approved` (precondition: the same `changes` entry as an object with `type: update` is approved in skip) |
| a delete target not resolved / not readable / not found | `classify.rs` 1259, 1269, 1278 | `skip_delete_target_unresolved_not_approved`, `skip_delete_target_unreadable_not_approved`, `skip_delete_target_not_found_not_approved` |
| a location without a path, or `locations` malformed | `classify.rs` 2031, 2035 | `skip_location_without_path_not_approved`, `skip_locations_malformed_not_approved` |
| an edit, move or delete with no named path (`named_paths == 0`) and no command path (`command_paths` empty), with or without a command: on main the raise at 2269 needs `!has_command`, and with a command only 1960–1964 ("edit, delete or move with a command") and 1971–1977 ("edit, delete or move without locations") raise `Unclassified`, without the flag | `classify.rs` 2269–2275 (the condition becomes `named_paths == 0 && command_paths.is_empty()`, evaluated before `command_paths` is added to `checks` at 2276, whatever `has_command`) and 1960–1977 (those two raises stay; they do not set the flag on their own) | `skip_edit_without_path_not_approved`, `skip_delete_with_unrecognized_command_without_path_not_approved` |
| a read or search path that cannot be inspected, or a directory below it that cannot be scanned (link scan over its bound, unreadable, a link below it) | `classify.rs` 2366–2375; link scan errors 1225–1244 raised at 2364 | `skip_read_path_uninspectable_not_approved`, `skip_read_link_scan_error_not_approved` |
| too many paths | `classify.rs` 883 (inside a command) and 2280–2289 | `skip_too_many_paths_with_delete_root_not_approved` |
| too many paths counting the `content` diffs: on main it only sets `diff_not_allowed` and no diff path is handed to P4-1 | `classify.rs` 2406–2408 | `skip_too_many_diffs_not_approved` |
| a path too long or too deep | `classify.rs` 2291–2303 | `skip_too_long_path_not_approved` |
| a `content` diff path too long or too deep: on main it only sets `diff_not_allowed` and the `continue` at 2413 skips P4-1 | `classify.rs` 2410–2413 | `skip_diff_path_too_long_not_approved` (a path over 4096 bytes that resolves to `policy.json`) |

Mechanism: one helper in `classify.rs` (for example `Out::raise_unchecked`) raises `Unclassified` and sets the flag at each site. At the three diff sites the helper sets the flag and records a reason (`diff path with a leading ~ or braces`, `diff path too long or too deep`, `too many paths with diffs`) **without** raising the class, and `diff_not_allowed` stays set as on main: a diff never changes the class (#254), so a user Deny rule of the class still matches; the `paths_unchecked` row of §5 makes the request a card in every mode. At the command sites the helper is called only when the text that was not tokenized contains `~`, `{` or `}`. At the working-directory site it is called when the `cwd`, `workdir` or `dir_path` value starts with `~` or contains braces, whatever `is_location` says. The static test `paths_unchecked_sites_match_table` (PR 2d) lists the reason strings of this table and fails when a listed site raises without the helper. Mutation M-18 includes "set `paths_unchecked` only for too many and too long paths", "set only `diff_not_allowed` at the diff sites", "drop the `~` / braces check of text that was not tokenized", "check `~` / braces only on paths with `is_location`" (which drops the working-directory row), "drop the malformed-field sites" and "keep the `!has_command` condition at 2269".

Loosening test for `task_create`: when `approval_mode > ask`, `confirm_loosening` must be true (`auto` also counts as loosening because it is looser than the strictest mode; the UI does not open a dialog for `auto` and sends true directly, and only opens a dialog for `skip_confirmations`; the backend still checks the flag).

Migration `0007_approval_mode.sql`:

```sql
ALTER TABLE projects ADD COLUMN approval_mode TEXT
  CHECK (approval_mode IS NULL OR approval_mode IN ('ask','auto','skip_confirmations'));
ALTER TABLE tasks ADD COLUMN approval_mode TEXT
  CHECK (approval_mode IS NULL OR approval_mode IN ('ask','auto','skip_confirmations'));
ALTER TABLE tasks ADD COLUMN approval_mode_source TEXT
  CHECK (approval_mode_source IS NULL OR approval_mode_source IN ('explicit','project_default'));  -- NULL = old task (no backfill)
UPDATE projects SET approval_mode = 'auto';
UPDATE tasks    SET approval_mode = 'auto';
```

No `NOT NULL DEFAULT 'auto'`: a default would hide a bug where apply forgets to write the column (adversarial review A2). The migration `UPDATE` runs once; the **projector** writes `auto` for every old `task.created` and every `project.registered`, so `rebuild_projections` (`recovery.rs` 272–299) yields the same values and NULL does not reappear. Reading NULL or an unparseable value is always `ask` (A1), including in store rule M1. The behaviour of `CHECK` on existing rows must be tested once on the SQLite version the project uses (`migration_0007_on_populated_db`).

## 5. Implementation steps

### Decision chain

```
base  = exclude_from_auto(tighten(decide_for_role(..), class, tier), class, &exclusions)   // unchanged
(mode, downgrade) = effective_mode(read_mode_in_tx(task) /* failure -> Ask */, tier /* failure -> Tier4 */,
                    policy_file_health(status, digest /* both from prepare's one read */, ack /* read in the tx */) /* Ignored or Changed -> skip becomes Auto, one warn */)
final = apply_mode(base, mode, &inputs)                                                    // FinalDecision
Q5    = if final is Approve and !allow_once_offered -> AskUser                              // existing approvals.rs:1647–1658, moved inside apply_mode; HostPolicy passes allow_once_offered = true
```

- ACP path: `prepare` (outside the lock) computes only `base` and `ModeInputs`; `record()` (inside the lock, in the `BEGIN IMMEDIATE` tx) reads the mode and tier, applies `apply_mode`, and writes `approval.requested` in the same tx; anything other than `AskUser` then goes to `resolve_locked`.
- Guarded path: `execute_guarded` (`guarded.rs` 577–606) reads `policy.json` once with `load_with_digest` inside `self.lock` and before `run_tx`, in place of `rules.load()` at 587; `decide` and `user_deny_rule` use the rules of that read, and its `PolicyStatus` and digest are kept for the tx. Inside the tx it reads the mode, the tier and `policy.ack.json`, computes `policy_file_health(status, digest of that read, ack)`, then `effective_mode` and `apply_mode` with `source = HostPolicy`, and records `mode_downgrade` in `approval.requested.recompute` as on the ACP path (test `skip_host_policy_policy_file_changed_lowers_to_auto`, §6).
- `user_deny_rule` (round-2 fix): on main `decide` returns `Deny{builtin.path_scope}` as soon as `paths.any_deny` is set (`rules.rs` 142–169), before it looks at the user's Deny rules, and the classifier raises the class of any request with a path P4-1 refuses to `Unclassified` (`classify.rs` 2335–2341; `Unclassified` is the largest class, 333–348, 570–579). So a user rule `{class: workspace_edit, decision: deny}` can never match the classified class of an out-of-worktree edit. `prepare` therefore evaluates the user's Deny rules (ignoring the path verdict) for **both** `class` and `Classification.base_class` and reports the first hit as `user_deny_rule`; In skip mode `apply_mode` denies when it is `Some`, before every "approve (skip)" row (evaluation order below), not only before the scope-only path Deny row: the classifier also raises a request with a path P4-1 answers with `Ask` (for example `NonExistentParentChain`, `path_scope.rs` 319, an edit in a new directory; or an 8.3 short name) to `Unclassified`. The tests run the real `classify` and `ApprovalService` and assert that the recorded `classified_kind` is `unclassified` (§6).
- `policy.json` health (O10, O14): on main an unreadable, too large or non-JSON `policy.json` is status `Ignored` and the engine uses `PolicyFile::default()`, which silently loses the user's Deny rules (`rules.rs` 348–351, 415–420); a deleted file is `load_policy_bytes(None)`, status `Loaded` with no rules (`rules.rs` 369–376), which loses them as well. So `prepare` reads `policy.json` once with `load_with_digest` (`rules_edit.rs` 100–108): the base decision and `user_deny_rule` use the rules of that read, and its `PolicyStatus` and digest travel with the prepared request. `record()` reads only `policy.ack.json` inside the tx, computes `policy_file_health(status, digest of prepare's read, ack)`, and `effective_mode` lowers skip to `auto` for that request when it is `Ignored` or `Changed`; the orchestrator writes one warn and records `mode_downgrade` in `approval.requested.recompute`. A change of `policy.json` between `prepare` and `record` is therefore judged on the digest of the read whose rules were used: when that digest is not the acknowledged one the request is evaluated as `auto`, whatever the file holds when `record` runs (test `skip_policy_file_changed_between_prepare_and_record_not_approved`, §6). The batch recompute of a switch to skip reads `policy.json` once with `load_with_digest` inside its tx and uses the rules and the digest of that read (those pending cards stay pending when it is not `Ok`), and the TaskView read computes `approval_mode_downgrade` from one `load_with_digest` and the ack file in the same way. `save_policy_settings` reads `policy.ack.json` under its `policy_save` lock before it calls `save_toggles`, and after a successful save writes the new digest to `policy.ack.json` (under the same lock) **only when** that ack digest equals `expected` (`save_toggles` checks that `expected` is the digest of the bytes it read before writing, `rules_edit.rs` 378–382). When the ack file is missing, unreadable or malformed, or its digest differs from `expected` (the file was deleted or changed outside AgentDock before the save, or was never acknowledged), the save leaves the ack file untouched and the health stays `Changed`. So a change made in Settings → Approvals over an acknowledged file does not lower the mode; any other change, a deletion, a missing ack file, or a save over a file that was not acknowledged lowers it until `acknowledge_policy_file` (IPC `policy_file_acknowledge`, called from the confirmation dialog of §5 UI, under the same `policy_save` lock) writes the digest the user saw. Best effort (§1 Known limitations).
- `resolve_locked(.., ActorKind::Policy, ..)` accepts only a `FinalDecision`; expiry and `builtin.no_allow_option` use named constructors. This signature lands in PR 3d, when the guarded call site (`guarded.rs` 601) also goes through `apply_mode`; in PR 3a the ACP path passes `FinalDecision::decision()` to the existing signature.

### Decision table (`apply_mode`)

"Card" = `AskUser`; "approve" = `Approve` (rule id in parentheses); "deny" = `Deny`.

**Evaluation order** (coordinator design, round-3 review): `effective_mode` has already lowered skip where it must (tier, `policy.json`). Then the first matching step decides:

1. question → card (before every deny step, so policy never produces a result that Q1 would refuse);
2. no allow option at all → deny (`builtin.no_allow_option`);
3. a structural path Deny, including `ControlFile` → deny;
4. reviewer that is not read_only → deny;
5. a user-written Deny rule that the base decision already applied → deny;
6. in skip only: `user_deny_rule` is `Some` → deny (`deny_rule_id` reports it); in `ask` and `auto` the base decision stands;
7. in skip: Q-shape → card;
8. in skip: X1, X2, D11, `paths_unchecked` → card; in any mode, a result that would be Approve without an `allow_once` option (Q5) → card;
9. otherwise the row of the table below for the mode (`ask`: an Approve becomes a card; `auto`: the base; skip: approve (skip), or the original rule id when a `ui.auto.*` or user-written Allow rule approved the base).

So a Q-shaped request with `DeleteRoot` is denied (step 3 before step 7), and a scope-only path Deny or a path `Ask` with a user Deny rule for its class or base class is denied in skip (step 6 before step 9). In skip mode only the question, Q-shape and X1 rows are guarantees (O16); every other deny or card row is a best-effort rule: it applies when the request reaches AgentDock in a form the row recognizes, and the agent can do anything its runtime can do.

| Request | ask | auto | skip_confirmations |
| --- | --- | --- | --- |
| Question card (`question == true`) | card | card | **card** (policy never answers) |
| Q-shape: `question_shaped == true` (below) | card | per base | **card** (fail closed) |
| read_only / workspace_edit / command with a `ui.auto.*` or user-written Allow rule and `auto_stands` (base Approve) | card | approve (original rule id) | approve (original rule id kept; recorded `approval.resolved{actor: policy, policy_rule_id: <that rule>, approval_mode: skip_confirmations}`, test `skip_ui_auto_approval_records_policy_and_mode`) |
| the same three classes without an Allow rule | card | card | approve (skip) |
| `AutoExclusions`: git, fetch, delete or move, `diff_not_allowed` (including a Codex patch whose input cannot be seen). A diff path that starts with `~`, has braces, is too long or too deep, or is over `MAX_CHECKED_PATHS` also sets `paths_unchecked` (§4 table) and takes the `paths_unchecked` row instead (step 8: card) | card | card | approve (skip) |
| `secret_read` exclusion | card | card | approve (skip) — **Owner decision 2026-12-18 (O2a)** |
| config_write, external_write, pr_write from either source; `git_push` from `source == HostPolicy` (AgentDock's own push of the task branch); `git_push` from `AcpPermission` when `delivery_pr_required` is false (a tier-0 `direct` project, V1; **Owner decision O8**) | card | card | approve (skip) |
| **X2 (Owner decision O9)**: class git_push with `source == AcpPermission` and `delivery_pr_required` (alpha.2: always) | card | card | **card** (not a refusal; the banner and ADR-0007 §4 say so) |
| **X1 (OQ-7)**: `operation_kind == DefaultBranchPush` (AgentDock's guarded push, host_policy, human-only) | card | card | **card** (policy never approves it; `ModeInputs.operation_kind`; store M3 excludes it; the kind, this arm of `apply_mode` and its tests are written by P2-11 PR 8a, PR #263) |
| pr_merge, force_push (**the agent's own force push is approved: Owner decision O8**), branch_delete, worktree_remove, destructive_command, unclassified (not `DefaultBranchPush`; terminal-task cleanup is the next row; not `paths_unchecked`, which is the row after) | card | card | approve (skip), store M3 allows it |
| `branch_delete` / `worktree_remove` cleanup approvals with `task_terminal == true` (D11; mechanism: `ModeInputs.task_terminal` + `operation_kind`, store M2) | card | card | **card** |
| `paths_unchecked == true` (every site of the §4 table, the diff sites included; **Owner decisions O10, O13**) | card | card | **card** |
| `path_deny_control_file == true` (a write, delete or move path, as the request names it, under the app data root, §3: `policy.json`, `policy.ack.json`, the event database, other app data files; **Owner decision O11**, best effort under O16) | deny (`builtin.control_file`) | deny | **deny** (structural, like D7) |
| `policy.json` `Ignored` or `Changed` (O10, O14) | as above | as above | evaluated as `auto` by `effective_mode`; `approval_mode_downgrade` is `policy_file_ignored` / `policy_file_changed` (O15) |
| path `any_ask` (for example an 8.3 short name, a new directory) and `user_deny_rule` is `None` | card | card | approve (skip) |
| path Deny whose reasons are **all** scope-type (`OutsideRoots`, `ResolvesOutsideRoots`, `ParentEscapesRoot`) and `user_deny_rule` is `None` | deny | deny | **approve (skip)** (owner decision 2): writes and link escapes outside the worktree, also into other tasks' worktrees, are approved (not control files, which are the structural row) |
| the same scope-only path Deny and `user_deny_rule` is `Some` (a user Deny rule for the classified class **or** the base class) | deny | deny | **deny** (O3 / D7; `deny_rule_id` reports the user rule) |
| path Deny with any structural reason (D7 list) | deny | deny | deny |
| user-written Deny rule (no path deny) | deny | deny | deny (D7) |
| reviewer that is not read_only (`builtin.reviewer_read_only`) | deny | deny | deny (D7) |
| only `allow_always` offered (Q5) | card | card | card — **Owner decision 2026-12-18 (O4 = A)** |
| no allow option at all | deny (`builtin.no_allow_option`) | same | same |
| tier 3 / 4 project | — | tighten applies | effective mode capped at auto (D3) |
| host_policy: push of the task branch, PR create/update/comment, merge, branch_delete, worktree_remove, destructive, external_write (X2 does not apply to these) | card | per rule / tier | approve (skip); still bound to head + fingerprint, consumed at Start, checks must pass before push, unknown is never auto-reconciled, a crash is never replayed (`AgentDockApproval.tla:213–231`) |
| ACP client fs writing outside the worktree, reading secret paths | — | — | **does not go through the approval engine**; `client_fs.rs` refuses as before (`WorkspaceScope`, `SecretPath`; **Owner decision 2026-12-18 (O2b)**). Note: if an adapter sends a permission request first and then uses fs, the log shows "approved, then fs refused"; the timeline must show the fs refusal reason |

**Q-shape (question protection before P4-5a, adversarial review B2)**, judged on the options AgentDock recorded; `question_shaped = true` when any of these holds:

1. **two or more `allow_once` options, or the same allow-type kind appearing two or more times** among the recorded options (coordinator decision after round-1 review B1). The standard permission shape `[allow_once, allow_always, reject_once]` (fixture `01-happy-path-pr.jsonl` line 12, P4-5 lines 182 and 251) is **not** Q-shaped: it has one `allow_once` and one `allow_always`, which P4-5's `allow_always_forces_permission` also treats as a permission request;
2. it matches the store's question shape (`lifecycle.rs:1403–1424`): class `read_only` or `unclassified`, two or more options, all `allow_once`;
3. the ACP `kind` is `switch_mode` (plan confirmation, for example ExitPlanMode); `AcpPermissionContext` does not record the ACP kind today (`payload/common.rs` 213–216), so `ApprovalRecomputeInputs.acp_kind` and `question_shaped` carry it and the batch recompute reads only those; whether the kind actually occurs is decided by S0.

S0 records both directions: a clarification question that the shape test misses (O5 then makes P4-5a come first), and an ordinary edit or execute request that the shape test wrongly catches (the shape rule is fixed before PR 3a merges; the PR 3a description lists the Claude Code and Codex option sets that were seen).

Mode `ask`: every `Approve` becomes `AskUser` (including `ui.auto.*`). Mode `auto`: identity (Q-shape does not change auto behaviour, so today's P4-7 results do not change; auto only approves the three whitelisted classes, and P4-7 already has a kind whitelist), except the rows that are cards in every mode and step 1: a question is a card even where the base denies it (this matters only after P4-5a; before it `question` is always false, and `answered` authorizes no operation).

### Switching (`set_mode`, PR 3b)

1. Take `ApprovalService.lock` (`approvals.rs:656–658`) and open a `BEGIN IMMEDIATE` tx.
2. Read the projection: the task exists and is not terminal; `expected_from == current`, else `StaleFrom`; `to != current`, else `SameMode`; `to > current && !confirm_loosening && !dry_run` gives `LooseningNotConfirmed`. **`dry_run`** (the preview the UI asks for before it opens the confirmation dialog) skips that confirmation check, runs the recompute of step 4 in the same tx to count `would_resolve`, then rolls the tx back: it writes no event, never calls `resolve_in_tx` and returns `Preview { would_resolve }`. Tests: `set_mode_dry_run_writes_no_event_and_resolves_nothing` (PR 3b) and the IPC test of the same name (PR 4).
3. Write `task.approval_mode_changed{from, to}` (actor user) and obtain `mode_change_seq`.
4. **Switching to skip** (`effective(to) == skip_confirmations`; a switch ask→auto, or one capped by tier 3 / 4 to an effective `auto`, approves nothing and pending cards stay pending): list every pending `approval.requested` of the task; **from the committed payload** (class, options, `request_kind`, path verdict summary, source) recompute `ModeInputs` and base, and apply `apply_mode(.., effective(to), ..)`; every result that is Approve is resolved in the same tx with `resolve_in_tx(Approved, Policy, rule, approval_mode=to, mode_change_seq)`. It does not depend on the in-memory `Live` (adversarial review C3). A `host_policy` card carries `PathVerdict::default()` in `ApprovalRecomputeInputs`, so it can be recomputed. The recompute uses the committed payload **and the current `policy.json`** (user Deny rules, `ui.auto.*`), read in the same tx; it is not "payload only". A request whose payload is insufficient to recompute (for example no path verdict) stays pending.
   - For this PR 1b-2 makes `approval.requested` record the minimum fields needed to recompute: `path_verdict: {any_deny, any_ask, deny_scope_only}`, `auto_exclusions`, `question_shaped`, `acp_kind`, `paths_unchecked`, `base_class`, `delivery_pr_required`, `operation_kind` (type `ApprovalRecomputeInputs`, §4; computed by the orchestrator's code, the event actor is unchanged: adapter for ACP requests, orchestrator for host operations; the validator must not add an actor rule for them). These are contract fields and belong to PR 1b-2.
5. **Tightening**: pending cards stay as they are; unused host grants (not yet Started) that the new mode would not approve are recorded `invalidated` in the same tx (actor orchestrator, the `unused_grant` path).
6. Only after commit is each agent answered one by one (`approvals.rs:1863–1878`); a host op's `wait_resolution` (`guarded.rs:533–557`) wakes by itself.
7. **Single writer** (adversarial review C2): `TaskApprovalModeChanged` is built only in `set_mode` in `approvals.rs`; a static test scans the whole workspace.
8. No generation bump, no turn cancel. A request that is queued in `PermissionRegistry` and not yet recorded (`crates/agentdock-acp/src/client/permissions.rs:5–9`) naturally uses the new mode when it becomes active.
9. A card the user is looking at that was handled in the meantime returns `NotPending` on click; the UI poll (every second) makes it disappear.

`project_set_approval_mode`: takes the same lock and tx, writes only `project.approval_mode_changed`, and touches no task or pending card (D2).

### Store rules (PR 1a, 1b, 1c)

| ID | Rule | Where |
| --- | --- | --- |
| Q1 | When `a.question` is set, `approved`, `denied` and `refusal denied` may be written only by user. Every other state keeps main's actor table (including the orchestrator's and recovery's `invalidated` when the session is gone, and the orchestrator's `expired`). On main `policy_denies_question` and `policy_refusal_denied_question` are already refused for other reasons, so they are regression tests, not evidence for Q1; Q1's evidence is `policy_approves_question_ui_auto` and `policy_approves_question_skip`, with a question of class `read_only` (on main the store accepts that policy `approved`, so the tests fail on main; after PR 1a it is refused; after the mutation "delete Q1" the tests fail again. An `unclassified` question would be refused by main's `human_only_class`, `lifecycle.rs` 75–85, even without Q1, so it would be vacuous) | `lifecycle.rs` near 1510 (PR 1a) |
| M0 | `task.approval_mode_changed` / `project.approval_mode_changed`: actor user only; `from` equals the current projected value (a project that was registered or rebuilt reads `auto`, never NULL); `from != to`; the task is not terminal, the project is not removed | `lifecycle.rs` near 403 and 610–620 (PR 1b-1) |
| M1 | When the task mode is `ask` (or NULL / unparseable, which counts as `ask`), policy may not write `approved` | PR 1c |
| M2 | `policy_rule_id == builtin.mode.skip_confirmations` implies the task mode is `skip_confirmations` and the project tier is not 3 / 4; when `source == acp_permission`, the chosen option's **kind** (judged from the recorded options, not the agent-supplied `option_id`) must be `allow_once`; for `host_policy` (no `acp_outcome`) the scope must be `once`; **the task must not be terminal** (D11, second wall). Store-side `policy_tier` NULL reads as 2 (0006: before P2-10b every project is tier 2); an unreadable tier counts as "not skip" | PR 1c |
| M3 | The human-only refusal at `lifecycle.rs:1514–1530` becomes: refuse as before unless actor == policy **and** rule == skip **and** M2 holds; **P2-11 X1 (OQ-7): the kind `default_branch_push` is never covered by this exception** | PR 1c |
| M4 | A policy `approved` / `denied` must carry `approval_mode`, equal to the projected mode at the time of application, **only** when the task's `approval_mode_source` is not NULL (its `task.created` carried the mode) **or** `policy_rule_id == builtin.mode.skip_confirmations` (the second case has no exemption); M4 applies to `approved` and `denied` only, not to `refusal denied` or `cancelled`. An old task (`approval_mode_source` NULL, read as `auto`, D1) may omit it, so alpha.0 / alpha.1 databases (policy `denied` with `builtin.path_scope`, `builtin.no_allow_option`, `builtin.reviewer_read_only`, and approvals from hand-written Allow rules) replay and rebuild unchanged | PR 1c |
| M5 | When `mode_change_seq` is present it must be a `task.approval_mode_changed` of the same task with `to == skip_confirmations` (consistent with D4 and step 4 of Switching: only a switch to skip batch-approves) | PR 1c |
| M6 | When the projected mode is NULL or unparseable, M1 treats it as `ask` and M2 / M3 treat it as "not skip" | PR 1c |

All rules read only the projection "at the time of application" (CONVENTIONS rule 7), so replay is deterministic.

### UI (PR 5a, 5b)

- **Create form**: `CreateTaskForm.tsx` gets a three-way field between the agent (206–220) and the objective (221–235) (`adapter-field` layout), defaulting to the project default; `approval_mode_source` depends on whether the user changed it. Choosing `skip_confirmations` opens a `ModalDialog` before submit, with "Cancel" as the default button and the text `approvalMode.confirm.bodyNew` (no count: a task that does not exist yet has no pending card). Switching a running task to skip uses `approvalMode.confirm.body`, whose `{n}` comes from the backend: `task_set_approval_mode` with `dry_run: true` (step 2 of Switching; tests `set_mode_dry_run_writes_no_event_and_resolves_nothing` in PR 3b and PR 4); the frontend never recomputes Q-shape. Changing a project default to skip (PR 5b) also uses `bodyNew`: by D2 it affects no existing task.
- **Header**: next to `session-summary` at `DesktopApp.tsx:318–322` a persistent chip (reusing `.mode-pill`); a new `ApprovalModeControl` does the switching (`useTaskActionRunner`, `TaskActions.tsx:19–80`). It is independent of `TaskActions`, which returns `null` for terminal states (`:133`); in a terminal state the chip is still shown but cannot be switched. The chip's shape and text carry the mode, not only colour; the sidebar row's accessible name includes the mode.
- **Skip-mode banner**: at the top of `.session-content`, in the `preview-banner` style, `role="status"`, not dismissible, shown **only when `TaskView.effective_approval_mode == skip_confirmations`**. When the effective mode is lower than the chosen skip mode (`approval_mode_downgrade` is `tier`, `policy_file_ignored` or `policy_file_changed`, the first-use state included) the banner is not shown; only the chip, its downgrade label and the reason show, because the banner's guarantee sentences (Q-shape) hold only when the effective mode is skip. Vitest `skip_banner_hidden_when_downgraded` (PR 5a). `ApprovalBanner` is not used (it appears only when a card exists and holds the only assertive region).
- **Downgrade label (O15)**: the chip shows `TaskView.effective_approval_mode`; when `approval_mode_downgrade` is not `none` it also shows the chosen mode and the label for the reason: `tier` → `approvalMode.capped`, `policy_file_ignored` → `approvalMode.downgrade.policyFileIgnored`, `policy_file_changed` → `approvalMode.downgrade.policyFileChanged` plus a button `approvalMode.policyFile.review`. The button opens `PolicyFileConfirmDialog` ("Cancel" is the default button): it loads `policy_settings_load` (file state and path), shows `approvalMode.policyFile.confirmBody`, and "Confirm" calls `policy_file_acknowledge` with the digest it loaded; `policy_changed_on_disk` reloads the dialog. The frontend only displays the backend value; it computes no downgrade. Vitest `downgrade_chip_label_per_value`, `policy_file_confirm_defaults_to_cancel_and_sends_loaded_digest` (PR 5a).
- **Project default** (PR 5b): a menu next to `policy_tier` in each row of `ProjectList.tsx:81–84`; not on #257's Approvals page (that page is global).
- **Timeline** (PR 5b): one row per mode switch; an approval with `approval_mode == skip_confirmations`, actor `policy` and state `approved` (whatever its `policy_rule_id`: `builtin.mode.skip_confirmations`, a `ui.auto.*` rule or a user-written Allow rule) shows a compact row "Approved automatically (Skip confirmations): {title}"; a supersede retry is marked "retry". Vitest `timeline_marks_skip_ui_auto_approval` (PR 5b).
- **Policy-not-enforced note:** the persistent note and chip of UX-76 (#26, UX F8 / §9) do not exist on main ("Policy not enforced" appears only in `AdapterSettings.tsx` 396). PR 5a therefore only adds the i18n key `approvalMode.policyNotEnforced.skipSentence` (zh-TW and en-US copy in the table below; the push it names is AgentDock's own `default_branch_push`, not an agent's push) and registers the open item in `docs/tasks/ui-mount-map.md` "Not yet covered"; the component and its Vitest belong to the #26 packet.
- Antigravity: the owner asked to align the UI with Antigravity where possible. Antigravity offers permission presets at global, project and conversation level (including a "Turbo" preset, selected in the composer), see P8-8 "Deviations from Antigravity" row 2 (PR #263); the round-4 review checked this against https://antigravity.google/docs/permissions on 2026-12-19 (Request Review / Auto / Turbo presets; Global, Project with Inherit Global, Conversation picker). This packet aligns the project and task levels (a project default and a per-task choice). Deviations, coordinator decisions pending the owner (README item 43; not in the 14 draft rows that OQ-12 approved): **no global level** (a project that never chose reads `auto`, D1, and there is no global default setting; the owner's decision 4 names only a project default and a per-task choice), and **the selector is a chip in the task header, not in the composer**; the exception list of skip mode (cards that stay) is AgentDock's own.
- The text is distinguished from `SessionConfigBadge` (the mode the agent itself reports): the label text is the i18n key `approvalMode.label` ("AgentDock approval mode"); Vitest `approval_mode_chip_uses_agentdock_label` (PR 5a).
- The mode lives only in the store projection; the frontend writes no local settings (adversarial review A4).

Copy drafts (these are product strings, so the zh-TW column stays in Chinese, and neither column carries decision ids, test names or other internal notes; the notes are below the table; adjusted by the O1–O16 answers above; the banner now also names the refused secret-file reads of O2b):

| key | zh-TW | en-US |
| --- | --- | --- |
| `approvalMode.label` | AgentDock 核准模式（不是 agent 的權限模式） | AgentDock approval mode (not the agent's permission mode) |
| `approvalMode.ask` | 每次詢問 | Ask every time |
| `approvalMode.auto` | 自動（依類別） | Auto (by category) |
| `approvalMode.skip` | 略過確認 | Skip confirmations |
| `approvalMode.desc.ask` | 每個沒有被拒絕的權限請求都等你決定。 | Every permission request that is not refused waits for you. |
| `approvalMode.desc.auto` | 依「設定 → 核准」開啟的類別自動核准；其餘請求不會自動核准，例如推送、強制推送、刪除與移動、git 指令、讀取疑似機密檔。 | Approves the categories turned on in Settings → Approvals; other requests are not approved automatically, for example pushes, force pushes, deletes and moves, git commands and reads of likely secret files. |
| `approvalMode.desc.skip` | AgentDock 會代你核准這個任務的權限請求並逐筆記在事件紀錄，包含強制推送與刪除分支；AgentDock 保證的事與盡力而為的規則見略過確認的說明。 | AgentDock approves this task's permission requests on your behalf and records each one, including force push and branch deletion; what AgentDock guarantees and which rules are only best effort are in the Skip confirmations notice. |
| `approvalMode.banner.skip` | 略過確認已開啟：AgentDock 會代你核准這個任務的權限請求，並逐筆記在事件紀錄。AgentDock 保證：AgentDock 自己推送到預設分支一定會問你；看起來像選擇題的請求不會被自動核准；標頭隨時顯示目前模式，暫時改用「自動」時會說明原因；你切回「每次詢問」後，之後沒有被拒絕的請求都會問你。略過模式下，agent 可以做它的 runtime 做得到的任何事。AgentDock 的拒絕規則（結構型拒絕、控制檔、你手寫的 Deny、看不清楚時跳卡、policy.json 變更偵測）都是盡力而為，不保證擋住任何特定操作。已知繞法：無法辨識的指令、相對路徑 ..、短檔名、連結、在 worktree 外執行等。會自動核准的例子：強制推送、worktree 外的寫入與刪除、讀取 .env 與金鑰、AgentDock 無法辨識的指令。AgentDock 自己的 commit、push 與檔案介面照舊檢查疑似機密檔，但只管 AgentDock 自己的操作。agent 自己執行的程式本來就不經 AgentDock 攔截。 | Skip confirmations is on: AgentDock approves this task's permission requests on your behalf and records each one in the event log. AgentDock guarantees: its own push to the default branch always asks you; requests that look like a choice are never approved automatically; the header always shows the current mode and says why when Auto is used for now; after you switch back to "Ask every time", later requests that are not refused ask you. In skip mode the agent can do anything its runtime can do. AgentDock's refusal rules (structural denials, control files, your hand-written Deny rules, a card when AgentDock cannot see clearly, policy.json change detection) are best effort and are not guaranteed to stop any particular operation. Known ways around them include commands AgentDock cannot recognize, relative paths with .., short file names, links, and running outside the worktree. Examples of what is approved automatically: force pushes, writes and deletes outside the worktree, reads of .env and keys, and commands AgentDock cannot recognize. AgentDock's own commits, pushes and file interface keep checking for likely secret files, but only for AgentDock's own operations. What the agent runs on its own was never intercepted by AgentDock. |
| `approvalMode.noQuestions` | 這個 agent 尚未支援提問卡；需求不明確時，它可能直接在對話中問你，或以選擇題請求的形式停下來。 | This agent has no question cards yet; when unsure it may ask in the conversation or stop on a choice-style request. |
| `approvalMode.confirm.title` | 切換為「略過確認」？ | Switch to "Skip confirmations"? |
| `approvalMode.confirm.body` | 之後的權限請求，以及目前 {n} 張待核准卡，會自動核准（說明中列出的例外除外），效果可能無法復原。可隨時切回。 | Future requests and the {n} pending cards will be approved automatically, except those listed in the notice; their effects may not be reversible. You can switch back at any time. |
| `approvalMode.confirm.bodyNew` | 之後的權限請求會自動核准（說明中列出的例外除外），效果可能無法復原。可隨時切回。 | Future requests will be approved automatically, except those listed in the notice; their effects may not be reversible. You can switch back at any time. |
| `approvalMode.tightened` | 已切換為「{mode}」。已執行的動作不會復原；已核准但尚未開始的 AgentDock 操作會取消。 | Switched to "{mode}". Actions already carried out are not undone; AgentDock operations that were approved but have not started are cancelled. |
| `approvalMode.capped` | 此專案為 Tier {tier}，略過確認不適用，依「自動」處理。 | This project is Tier {tier}; Skip confirmations does not apply and Auto is used. |
| `approvalMode.changed` | 核准模式已從「{from}」改為「{to}」 | Approval mode changed from "{from}" to "{to}" |
| `approvalMode.autoApproved` | 已自動核准（略過確認）：{title} | Approved automatically (Skip confirmations): {title} |
| `approvalMode.downgrade.policyFileIgnored` | 設定檔 policy.json 讀不到，略過確認暫停，改用「自動」。 | The policy.json file cannot be read; Skip confirmations is paused and Auto is used. |
| `approvalMode.downgrade.policyFileChanged` | 設定檔 policy.json 目前的內容尚未經你確認（例如第一次使用、檔案被刪除，或在 AgentDock 外被改動），略過確認暫停，改用「自動」。 | The current content of policy.json has not been confirmed by you (for example on first use, or after the file was deleted or changed outside AgentDock); Skip confirmations is paused and Auto is used. |
| `approvalMode.policyFile.review` | 檢查並確認 | Review and confirm |
| `approvalMode.policyFile.confirmTitle` | 改用目前的 policy.json？ | Use the current policy.json? |
| `approvalMode.policyFile.confirmBody` | 目前狀態：{state}。確認後，AgentDock 以這份檔案為準，略過確認恢復。如果這份內容不是你設定的，請先取消並檢查這個檔案：{path} | Current state: {state}. After you confirm, AgentDock uses this file and Skip confirmations resumes. If you did not set up this content, cancel and check the file first: {path} |
| `approvalMode.policyFile.state.absent` | 檔案不存在（沒有規則） | The file does not exist (no rules) |
| `approvalMode.policyFile.state.loaded` | 已載入 | Loaded |
| `approvalMode.policyFile.state.denyRulesOnly` | 檔案有錯誤，只套用其中的拒絕規則 | The file has an error; only its deny rules apply |
| `approvalMode.policyFile.state.ignored` | 無法讀取、過大或不是 JSON，所有規則都不套用 | Cannot be read, too large or not JSON; no rule applies |
| `approvalMode.policyFile.confirm` | 確認 | Confirm |
| `approvalMode.policyNotEnforced.skipSentence` | AgentDock 會代你核准它自己執行的操作並逐筆記錄；AgentDock 自己推送到預設分支仍會詢問；已結束任務的清理也會嘗試詢問（盡力而為）。 | AgentDock approves the operations it performs itself on your behalf and records each one; AgentDock's own push to the default branch still asks; it also tries to ask before cleaning up a finished task (best effort). |

Notes on the copy (not product text): `approvalMode.tightened` states D5 (tightening does not withdraw resolved requests, test `tighten_does_not_withdraw_resolved_approvals`; unused host grants that have not Started are invalidated, PR 3b test "After tightening, unused skip grants and `ui.auto.*` grants are `invalidated`"). The banner is shown only when the effective mode is skip (§5 UI), so its Q-shape sentence holds whenever it is on screen. It states as guarantees only the O16 guarantees of §1 (X1: AgentDock's own push to the default branch, whose kind and test arrive with P2-11 PR 8a, before that the push does not exist; Q-shape; the chip and its downgrade reason; the per-request record; switching back to ask), then the O16 sentence with the known ways around the best-effort rules, examples of what skip approves, and O1 / O2b limited to AgentDock's own operations. The D11 cleanup card, marked best effort, is in `approvalMode.policyNotEnforced.skipSentence`, not in the banner. It lists no best-effort rule as a guarantee. It has no sentence about an agent's push to the default branch in a tier-0 project: before P2-11 PR 4a every project counts as `pr_required`, so that approval cannot happen in alpha.2; P2-11 adds the sentence with its own test (V1). `{state}` of `confirmBody` is `PolicySettingsView.file_state` mapped to the four keys `approvalMode.policyFile.state.absent` / `loaded` / `denyRulesOnly` / `ignored` of the table above (wire values `absent`, `loaded`, `deny_rules_only`, `ignored`, `rules_edit.rs` 50–58); PR 5a adds these keys itself and does not depend on #257, whose file-state banner copy (P4-7 §5 PR 5a step 5) is not reused. The `policyFileChanged` label covers every cause of `Changed` (a missing, unreadable or malformed ack file included), so it states that the current content has not been confirmed and names first use, a deletion and an outside change only as examples.

Forbidden wording: "全部存取", "full access", "bypass". #257's `approvals.scope.global` becomes "這些開關套用到所有專案的『自動』模式", and `approvals.scope.outside` gets a note "略過確認模式另有規則，見任務標頭".

## 6. Tests to write first

### PR 1a

- `policy_approves_question_ui_auto` and `policy_approves_question_skip` are refused, with a question of class `read_only` (precondition: the same question answered by user as `answered` is accepted; the same-shaped non-question read_only approved by policy is accepted). These two are the evidence for Q1: on main the store accepts the event (the tests fail on main), after PR 1a it is refused, and after the mutation "delete Q1" the tests fail again. `policy_denies_question` and `policy_refusal_denied_question` are refused on main already (all options are `allow_once`; refusal is not allowed on a question) and are kept as regression tests only.
- `orchestrator_invalidates_question_when_session_gone_accepted` (precondition: the same event by policy is refused).
- The same set of mutations in `validate_fixtures.py`.
- The existing `policy_answers_question` (`contract_mutations.rs:2450`) is still refused.

### PR 1b (1b-1, then 1b-2)

- An old `task.created` (no field) replays as `auto`; fixtures 01–15 stay green. Fixtures 01–15 contain no policy `approved` / `denied`, so that alone would pass vacuously. The new regression fixture **17** is an old-format stream with a `project.registered` followed by `project.approval_mode_changed{from: auto}`, a policy `denied` (`builtin.path_scope`) and a policy `approved` from a hand-written Allow rule (neither with `approval_mode`); `rebuild_matches_append_for_every_fixture` must pass for it (precondition: the fixture really contains those events).
- `project_registered_projects_auto_after_rebuild`.
- Fixture 16 replays to the expected mode sequence.
- Negative: orchestrator writes `task.approval_mode_changed`; `from` not equal to the current value; `from == to`; changing the mode of a terminal task; changing the default of a removed project: all refused (precondition: the same event by user with the right `from` is accepted).
- `migration_0007_on_populated_db`: existing rows are backfilled to `auto`; writing an illegal value is refused by CHECK.
- Round trip (adversarial review A2): each of the three values goes payload → apply → `TaskRow` and reads back equal. Mutation: delete the apply line that writes the column → fails (no DEFAULT, so the read-back is NULL ≠ expected).
- PR 1b-1: the 21 literal sites of §3 compile with `approval_mode: None, approval_mode_source: None`, and a task created by `TaskService::create` still projects `approval_mode_source` NULL (`task_service_create_writes_old_format_until_3b`; precondition: a `task.created` written with `TaskCreatedPayload::new` projects a non-NULL source). The static scan is PR 3b-2's, not this PR's, because `TaskService::create` keeps its literal until then.
- `approval.requested` with `recompute.mode_downgrade` and `recompute.paths_unchecked` round-trips; the schema enum `ModeDowngrade` has exactly `none`, `tier`, `policy_file_ignored`, `policy_file_changed`.

### PR 1c (paired tests, adversarial review E1)

- Old fixture 14 (`seq 59` is `cancelled{refusal: denied}`, not an approval) still replays and M4 does not touch it; the evidence for M4's old-data boundary is fixture 17 (a policy `approved` and a policy `denied` without `approval_mode` on an old task); a new task's policy `approved` without `approval_mode` is refused; `builtin.mode.skip_confirmations` without `approval_mode` is refused even on an old task (M4).
- `host_policy` `pr_merge` (e13): `approved{policy, skip}` after `mode_changed→skip` accepted, the same in `auto` refused (M2 uses scope `once`, not `acp_outcome`).
- `mode_change_seq` on an ask→auto switch is refused (M5).
- `terminal_task_skip_approval_refused` (D11, M2): a policy `approved{builtin.mode.skip_confirmations, approval_mode: skip}` of a host_policy `branch_delete` on a skip task that has ended (`completed`) is refused. On main `op_states` records `branch_delete` / `worktree_remove` only on an ended task (`lifecycle.rs` 53–63), a host_policy approval must follow `operation.recorded` of the same task, and an ended task has no other approval (`lifecycle.rs` 1443–1457), so the control is a second task (precondition: in a second skip task of the same project in state `ci`, the same-shaped skip approval of the human-only kind `pr_merge` is accepted, and the ended task's projected mode is `skip_confirmations`, set while it was live because M0 refuses a switch on a terminal task).
- `m3_skip_approval_of_default_branch_push_refused` (X1, O16 guarantee 1): a policy `approved{builtin.mode.skip_confirmations, approval_mode: skip}` of a `default_branch_push` in a skip task is refused (precondition: the same approval of `pr_merge` on a skip task in state `ci` is accepted; `op_states` records `pr_merge` only in `ci` and DP1 records `default_branch_push` only in `pr`, so the two are not the same task state). The kind first exists in P2-11 PR 8a, so the test is written there, next to `default_branch_push_started_policy_approval_rejected`; this PR writes M3's exclusion.
- `task_created_with_mode_but_without_source_refused` and the reverse (the schema requires `approval_mode` and `approval_mode_source` together; mutation: allow one without the other).
- `old_format_task_policy_decisions_accepted_after_m4` (cross-PR invariant, `crates/agentdock-orchestrator/tests/approvals_adversarial.rs`): with the orchestrator as it is before PR 3a, a task created by `TaskService::create` (old format) gets one `ui.auto.command` approval and one `builtin.path_scope` denial, and the store accepts both after M1–M6 (precondition: the task row's `approval_mode_source` is NULL). Main keeps working between PR 1c and PR 3a.
- `policy_approves_question_skip` (PR 1a) is rewritten here: the question task is first switched to skip (`task.approval_mode_changed`, actor user) and the approval carries `approval_mode: skip_confirmations`, so that only Q1 refuses it (precondition: the same-shaped non-question `read_only` approval in that skip task is accepted). Without the rewrite M2 / M4 refuse it for another reason and "delete Q1" no longer fails it.

The same human-only (force_push) `approved{policy, builtin.mode.skip_confirmations, approval_mode: skip, option allow_once}`:

- preceded by `mode_changed→skip`: accepted
- not preceded (auto): refused (corresponds to e13 / b3a)
- preceded by skip but the project is tier 3: refused
- chooses `allow_always`: refused
- the `approval_mode` field disagrees with the projection: refused
- in ask mode policy `approved` with `ui.auto.read_only`: refused (M1)
- insertion-order fixture (adversarial review C7): inserting `mode_changed` between `requested` and `resolved`, rebuilt from scratch, accepts and refuses exactly the same set as step-by-step application.

### PR 2a (`apply_mode`)

- A table test covers every row of the §5 decision table except the X1 row (`OperationKind::DefaultBranchPush` does not exist before P2-11 PR 8a-2). The X1 row and the X1 case of the reverse property are added by P2-11 PR 8a-2.
- Property test (13 classes × 3 base kinds × 3 modes × `ModeInputs` combinations): **for a request that is not a question, not Q-shaped, not X2 (`AcpPermission` `git_push` with `delivery_pr_required`), not D11 (`task_terminal` cleanup), not `allow_always`-only, not `paths_unchecked`, not a control-file path and with `user_deny_rule` `None`, skip never returns AskUser and is never stricter than auto** (strictness Deny > AskUser > Approve; a request with `user_deny_rule` `Some` is excluded because skip denies it while auto may show a card, step 6 of the evaluation order); **reverse property:** X2, D11, `paths_unchecked` and `allow_always`-only are AskUser in skip (X1 is added by P2-11 PR 8a-2, which also adds `DefaultBranchPush` to the exclusions of the forward property), and the same request with `source = HostPolicy` (X2), `delivery_pr_required = false` (X2), `task_terminal = false` (D11) or a normal path count is Approve (precondition of each pair); a control-file path is Deny in every mode; `user_deny_rule` `Some` is Deny in skip for every base; ask never Approves; auto output == base (except Q5); a question is AskUser in every mode; structural Deny is Deny in every mode; Approve in any mode needs `allow_once_offered`.
- `apply_mode` level pairs: `user_deny_rule: Some` turns the scope-only Deny row and the path `any_ask` row into deny in skip (precondition: `None` approves in skip); the scope-only Deny row stays deny in ask and auto.
- Evaluation order: a table test for the overlapping cases of §5 (Q-shape + `DeleteRoot` → deny; question + `ControlFile` → card; `paths_unchecked` + `user_deny_rule` → deny; X2 + `user_deny_rule` → deny).
- The existing `auto_approvable_is_exactly_three`, `tighten_never_loosens`, `exclude_from_auto_table` are not changed and pass.

### PR 2b (`effective_mode`, `policy_file_health`, scope reasons)

- `effective_mode` with `PolicyFileHealth`: `Ignored` and `Changed` lower skip to auto with the matching `ModeDowngrade`; tier 3 / 4 wins over both; ask and auto are unchanged with `None`. `policy_file_health`: missing ack → `Changed`; equal digests → `Ok`; `absent` vs a recorded digest → `Changed`; `Ignored` status → `Ignored`.
- `effective_mode`: tier 3 / 4 cap, tier 2 unchanged.
- Mixed reasons (adversarial review E2): OutsideRoots + DeleteRoot, OutsideRoots + UNC, rename with source inside and target outside, a second path `RootMissing`: `deny_scope_only` is correct.
- `is_scope_reason` enumerates every `DenyReason`.

### PR 2c (`ControlFile`)

- `write_under_app_data_is_control_file` (a write to `data_dir/policy.json` named by an absolute path) and `read_of_app_data_file_is_not_control_file` (a read of the same path), each with the precondition that the same intent on an unrelated directory outside the roots is `OutsideRoots`. Limitation test (main's step order is unchanged): `delete_worktree_parent_stays_outside_roots` (deleting the folder above the worktree root is `OutsideRoots`, not `DeleteRoot`; precondition: deleting the worktree root itself is `DeleteRoot`).
- `is_scope_reason` still enumerates every `DenyReason`, and `ControlFile` is not a scope reason (M-21).

### PR 2d (`paths_unchecked` and `base_class` in `classify.rs`)

- `paths_unchecked_cases` (`crates/agentdock-policy/tests/classify_cases.rs`): one row per `classify.rs` site of the §4 table, each with the unchecked request and its normal form; it asserts `Classification.paths_unchecked == true` for the first and `false` for the second (the precondition of each row), and for the three diff rows also that the class is unchanged and `diff_not_allowed` stays set. Two rows for the coordinator boundary of §4 (a program not in the known list, a `rawInput` field outside the known list) assert `paths_unchecked == false`. Each M-18 mutation fails at least one row.
- `paths_unchecked_sites_match_table` (static): the reason strings of the §4 table are raised only through the helper.
- `base_class_is_class_before_path_escalation`: an edit outside the worktree has class `unclassified` and `base_class` `workspace_edit` (precondition: the same edit inside the worktree has both `workspace_edit`).

### PR 3a (adversarial, ACP path)

- `mode_read_error_is_ask`, `mode_null_is_ask`, `mode_garbage_is_ask` (precondition: the same request is approved under auto + `ui.auto.command`).
- `prepare_then_switch_uses_new_mode`: switching to skip after prepare finishes and before record is recorded as a skip approval; the opposite direction shows a card. Before PR 3b the test appends `task.approval_mode_changed` directly through the store as actor `user`.
- `skip_force_push_writes_policy_mode_event`: `approval.resolved{actor policy, builtin.mode.skip_confirmations, approval_mode skip}`, commit before answer.
- `skip_ui_auto_approval_records_policy_and_mode` (O16 guarantee 4): in a skip task with `ui.auto.command` on, an ordinary `execute` inside the worktree is approved and recorded as `approval.resolved{actor: policy, policy_rule_id: ui.auto.command, approval_mode: skip_confirmations}` (precondition: the same request in an `auto` task records the same `policy_rule_id`, `ui.auto.command`).
- `policy_decision_persists_before_answer` (`crates/agentdock-orchestrator/tests/approvals_adversarial.rs` 2419) extended to skip (M-13).
- `skip_choice_shaped_asks`: an unclassified request `[allow_once, allow_once, reject_once]` shows a card in skip (precondition: a single allow_once of the same class is auto-approved).
- `skip_switch_mode_asks`: ACP kind `switch_mode` with options `[allow_once, reject_once]` shows a card in skip (precondition: the same options with kind `execute` are approved in skip). Mutation "remove Q-shape condition 3" must fail it.
- `skip_policy_file_ignored_does_not_approve` (precondition: with a readable, acknowledged file the same scope-only request is approved in skip, and a user Deny rule denies it); the batch-recompute case is in PR 3b.
- `skip_standard_options_approves`: the options of fixture `01-happy-path-pr.jsonl` line 12, `[allow_once, allow_always, reject_once]` (precondition: assert that these options were recorded on `approval.requested`), are approved in skip; paired with `skip_choice_shaped_asks`.
- `skip_allow_always_only_asks` (O4 = A).
- `skip_approval_is_written_by_policy_actor`: the automatic approval event has actor `policy` (precondition: a user-resolved approval has actor `user`).
- `skip_never_sends_set_mode`: skip never calls `session/set_mode`; `forbidden_modes_are_refused_even_when_offered` still passes.
- `skip_secret_read_card_approves` (O2a).
- `tier3_skip_capped_to_auto`.

### PR 3d (adversarial, guarded path and deny rules)

- Compile-time negative fixture (trybuild or a static scan, adversarial review E3): calling `resolve_locked(.., Policy, ..)` with a bare `PolicyDecision` does not compile; `decide_call_sites.rs` gains "both call sites' Policy resolve go through `apply_mode`".
- `skip_terminal_cleanup_asks` (D11): AgentDock's host_policy `branch_delete` through `execute_guarded` on a skip task that has ended shows a card and is not approved with `builtin.mode.skip_confirmations`. `branch_delete` / `worktree_remove` are recorded only on an ended task (`op_states`, `lifecycle.rs` 53–63) and an ended task has no other approval (`lifecycle.rs` 1443–1457), so the control is a second task (precondition: in a second skip task of the same project in state `ci`, AgentDock's host_policy `pr_merge`, also human-only, is approved with `builtin.mode.skip_confirmations`, and the ended task's projected mode is `skip_confirmations`), so the card comes from the D11 arm (`task_terminal`) and not from the tier, the `policy.json` health or a task that is not in skip. Mutation M-19.
- `skip_acp_git_push_pr_required_asks` and `skip_host_policy_task_branch_push_approves` (X2 pair, M-17): an `acp_permission` `git_push` with `delivery_pr_required == true` shows a card in skip; the same request with `source = HostPolicy` is approved, and with `delivery_pr_required == false` it is approved. `delivery_pr_required_is_constant_true_in_alpha2`: the value passed to `ModeInputs` in alpha.2 is the constant `true` (there is no workflow read to fail yet; Legacy and unreadable workflows are P2-11 PR 4a's tests).
- `skip_force_push_approves` and `skip_tier0_direct_agent_push_approves` (O8; the second needs `delivery_pr_required == false`, a test input in alpha.2).
- `skip_scope_deny_with_user_deny_rule_denies`: a `{class: workspace_edit, decision: deny}` rule plus an edit outside the worktree is denied in skip. It runs the real `classify` and `ApprovalService` (not a hand-built `ModeInputs`) and asserts that the recorded `classified_kind` of the request is `unclassified`; precondition: the same request without that rule is approved in skip. Mutation: look up the rules by the classified class only (M-16) must fail it.
- `skip_new_dir_edit_with_user_deny_rule_denies` (an edit of `src/newdir/a.rs` where `newdir` does not exist: P4-1 `Ask(NonExistentParentChain)`) and `skip_short_name_edit_with_user_deny_rule_denies` (an 8.3 short name), with the same rule; each asserts `classified_kind == unclassified` and `path_verdict.any_ask == true`, and its precondition is that the same request without the rule is approved in skip. Mutation: check `user_deny_rule` only in the scope-only row (M-16) must fail them.
- `skip_default_branch_push_asks` (X1): this test and the `apply_mode` arm it checks are written by P2-11 PR 8a (PR #263), on top of this PR's guarded call site, when the `DefaultBranchPush` kind exists; until then X1 is stated in the packet and enforced by store rule M3's text only, which is a **Known limitation of alpha.2** (no kind, so nothing to approve).
- `skip_scope_deny_approves`, `skip_delete_root_denies`, `skip_hand_deny_rule_denies`, `skip_reviewer_write_denies`.
- `skip_host_push_requires_checks`: Start does not happen when checks have not passed (precondition: with checks passed the same flow Starts, and `approval.resolved{policy, builtin.mode.skip_confirmations}` has been written in both runs).
- `commit_all_secret_refusal_unchanged_in_skip` and `range_sensitive_files_unchanged_in_skip` (O1 = keep).
- `client_fs_secret_and_scope_refusals_unchanged_in_skip` (O2b = keep).

### PR 3c (adversarial, `policy.json` acknowledgement, O14)

- `skip_policy_file_changed_between_prepare_and_record_not_approved` (a unit test in `approvals.rs` that calls `prepare`, then deletes or rewrites `policy.json`, then calls `record`; and the reverse: `policy.json` deleted before `prepare` and restored before `record`, with an unrecognized command and a user Deny rule for `unclassified`; in both the request is not approved in skip and `recompute.mode_downgrade == policy_file_changed`; precondition: with the file unchanged between the two calls the same request is approved in skip, or denied by the rule).
- `skip_host_policy_policy_file_changed_lowers_to_auto`: a skip task, `policy.json` deleted (or a user Deny rule for `pr_write` removed by writing the file directly) after it was acknowledged, then AgentDock's own PR creation through `execute_guarded` (`host_policy` `pr_write`); the request is not approved with `builtin.mode.skip_confirmations`, gets the decision `auto` gives, and records `mode_downgrade: policy_file_changed` (precondition: with the acknowledged file the same host operation is approved in skip).
- O14: `skip_policy_file_deleted_lowers_to_auto` (delete `policy.json` after acknowledging it; the next scope-only request is denied as in auto and records `mode_downgrade: policy_file_changed`; precondition: before the deletion the same request is approved in skip), `skip_policy_file_changed_outside_lowers_to_auto` (write the file directly), `skip_missing_ack_file_lowers_to_auto`, `policy_save_through_agentdock_keeps_skip` (a save through `save_policy_settings` over the acknowledged file updates `policy.ack.json`; precondition: the same change written directly lowers the mode), `policy_save_after_outside_change_keeps_downgrade` (remove a user Deny rule by writing `policy.json` directly, then save a `command` toggle through `save_policy_settings` with the digest the settings page loaded; the save succeeds, `policy.ack.json` is unchanged and the next request records `mode_downgrade: policy_file_changed`; the same with the ack file missing; precondition: without the outside write the same save keeps skip), `acknowledge_policy_file_restores_skip` and `acknowledge_policy_file_stale_digest_refused` (`ChangedOnDisk`, the ack file unchanged), `policy_ack_single_writer` (static scan: only `save_policy_settings` and `acknowledge_policy_file` write `policy.ack.json`).

### PR 3e (adversarial, `paths_unchecked` and control files end to end)

- One helper builds the skip task, sends the request and its normal form, and asserts the recorded `recompute.paths_unchecked` and the result; each named test below is a call of it.
- `skip_too_many_paths_with_delete_root_not_approved`, `skip_too_long_path_not_approved` (precondition: the same DeleteRoot request with a normal number of paths is denied; the same request without the extra paths approves where it should), through the real `classify` and `ApprovalService`. Mutation M-18.
- The O13 tests of the §4 table "`paths_unchecked` sites": `skip_no_worktree_scope_asks` (precondition: with a usable worktree the same request is approved in skip), `skip_tilde_location_not_approved`, `skip_braces_location_not_approved`, `skip_rawinput_glob_braces_not_approved`, `skip_delete_target_unresolved_not_approved`, `skip_delete_target_unreadable_not_approved`, `skip_delete_target_not_found_not_approved`, `skip_location_without_path_not_approved`, `skip_locations_malformed_not_approved`, `skip_edit_without_path_not_approved`, `skip_delete_with_unrecognized_command_without_path_not_approved` (kind `delete`, no `locations`, no path field, `rawInput` `{"command": "python -c \"...\""}`; precondition: the same `delete` with one location inside the worktree is approved in skip), `skip_read_path_uninspectable_not_approved`, `skip_read_link_scan_error_not_approved`, `skip_read_without_path_not_approved`, `skip_rawinput_path_malformed_not_approved`, `skip_changes_entry_malformed_not_approved`, `skip_command_tilde_not_approved`, `skip_command_braces_not_approved`, `skip_argv_tilde_not_approved`, `skip_cwd_tilde_not_approved`, `skip_cwd_braces_not_approved` (precondition: the same command with a plain working directory inside the worktree is approved in skip); the diff sites `skip_diff_tilde_path_not_approved`, `skip_diff_braces_path_not_approved`, `skip_diff_path_too_long_not_approved`, `skip_too_many_diffs_not_approved` (precondition: the same `edit` with a diff path `src/a.rs` inside the worktree is approved in skip; each also asserts `classified_kind == workspace_edit` and `auto_exclusions.diff_not_allowed == true`, so the class did not change); each asserts the recorded `recompute.paths_unchecked == true`, and each precondition is the same request in its normal form approved in skip. Also `unrecognized_program_is_not_paths_unchecked` (a program not in the known list is `unclassified` with `paths_unchecked == false` and is approved in skip: the O12 limit, stated as a test so that the banner and this packet stay true) and `unknown_rawinput_field_is_not_paths_unchecked` (the coordinator boundary of §4).
- `skip_write_to_agentdock_policy_file_denies`, `skip_delete_agentdock_event_db_denies` and `control_files_denied_in_all_modes` (precondition: the same write to another path outside the worktree is approved in skip and denied in ask / auto), through the real `classify` and `ApprovalService`. Mutation M-21. Limitation test (a known way around the best-effort rules, O16): `skip_delete_worktree_parent_approved_limitation` (an ACP `delete` of the folder above the worktree root is a scope-only denial and is approved in skip; precondition: the same `delete` of the worktree root itself is denied).

### PR 3b (adversarial)

- `project_default_change_leaves_existing_task_mode` and `tighten_does_not_withdraw_resolved_approvals` (each with the opposite case as precondition: a task created after the change takes the new default).
- Switch ask→auto with a pending card: nothing is approved, the card stays pending and `set_mode` succeeds.
- Switch to skip: the mode event and the pending resolves are in the same tx; after an injected tx failure neither exists (precondition: at least one pending card existed before the switch, and the seq order is asserted).
- When switching to skip, Q-shape / question / allow_always-only pending cards stay pending.
- Recompute reads only committed payloads: the switch result is the same after clearing `Live`.
- A switch concurrent with a user click, expiry or cancel: only one side wins, the others get `NotPending`.
- Two parallel `set_mode`: one succeeds, the other `StaleFrom`.
- After tightening, unused skip grants and `ui.auto.*` grants are `invalidated` (precondition: the grant existed before tightening).
- Restart: the mode survives, pending cards are invalidated.
- `LooseningNotConfirmed` (precondition: the same call with true succeeds); tightening needs no flag.
- `set_mode_dry_run_writes_no_event_and_resolves_nothing`: with N pending approvable cards and `confirm_loosening = false`, a `dry_run` switch to skip returns `Preview { would_resolve: N }`, the event count is unchanged and every card is still pending (precondition: the same call without `dry_run` and with the flag approves the N cards).
- The batch recompute lowers skip to auto when `policy.json` is `Ignored` or `Changed`: the pending cards stay pending and `auto_resolved == 0` (precondition: with an acknowledged file the same switch approves them).
- `switch_back_to_ask_next_request_asks` (O16 guarantee 5): after a switch skip → ask, the next request of the same shape shows a card (precondition: before the switch the same request was approved in skip).
- Single-writer static test.
- `skip_policy_file_ignored_does_not_approve`, batch-recompute case: a switch to skip with an unreadable `policy.json` approves no pending card (precondition: with a readable, acknowledged file the same switch approves it).
- PR 3b-2: `task_created_payload_built_only_by_new`, a static scan with the rule of §2 "`TaskCreatedPayload`" (the definition and `impl ... for TaskCreatedPayload` are not literals; `tests/` directories and `#[cfg(test)]` modules are test code; `src/bin/` is not); precondition: a literal planted in a temporary non-test file and in a `src/bin/` file each fails the scan. `task_create_without_mode_uses_project_default`: a `NewTask` without a mode creates the task with the project default and source `project_default` (precondition: with an explicit mode the source is `explicit`).

### PR 4

- `task_create` without a mode fails to deserialize; mode > ask without `confirm_loosening` is refused; `project_set_approval_mode(skip)` without the flag is refused (adversarial review A3).
- IPC fixture and `command_registration`.
- Round trip: IPC `ask` → event → TaskRow → `apply_mode`, with `ui.auto.command` still showing a card (A2).
- `set_mode_dry_run_writes_no_event_and_resolves_nothing` at the IPC layer (`task_set_approval_mode` with `dry_run: true`, same precondition as PR 3b).
- `task_view_downgrade_values`: `approval_mode_downgrade` is `none`, `tier`, `policy_file_ignored` and `policy_file_changed` in the four setups, and `effective_approval_mode` is `auto` for the last three (precondition: tier 2 with an acknowledged readable file gives `none` and `skip_confirmations`); `policy_file_changed` also for an ack-missing setup (a fresh install with no `policy.json` and no `policy.ack.json`, so nothing was deleted or changed).
- `policy_file_acknowledge`: registration (three places), an IPC fixture, and `policy_changed_on_disk` for a stale digest.

### PR 5a / 5b (Vitest)

- `approval_mode_chip_uses_agentdock_label`: the chip text is the `approvalMode.label` string, not the agent's `SessionConfigBadge` text (precondition: the badge keeps its own text).

- The chip shows in all three modes and a terminal state cannot be switched; when `effective_approval_mode` is `skip_confirmations` the banner appears and has no close button; ask / auto have no banner.
- `skip_banner_hidden_when_downgraded`: a TaskView with `approval_mode` skip and `approval_mode_downgrade` `tier`, `policy_file_ignored` or `policy_file_changed` (effective `auto`) shows no banner, only the chip and its downgrade label (precondition: the same TaskView with `approval_mode_downgrade` `none` and effective skip shows the banner).
- `downgrade_chip_label_per_value`: each of `tier`, `policy_file_ignored`, `policy_file_changed` shows its label next to the chip and `none` shows none (precondition: the chip text is the effective mode); the review button appears only for `policy_file_changed`. One case uses the TaskView of the ack-missing setup of `task_view_downgrade_values` (a fresh install with no `policy.json` and no `policy.ack.json`): it shows the `policyFileChanged` label, whose text states that the current content has not been confirmed and names a deletion or an outside change only as examples.
- `policy_file_confirm_defaults_to_cancel_and_sends_loaded_digest`: the dialog has default focus on "Cancel"; after cancel no IPC is sent; "Confirm" sends the digest returned by `policy_settings_load`.
- `policy_file_confirm_state_is_localized`: for each of the four `file_state` values (`absent`, `loaded`, `deny_rules_only`, `ignored`) the dialog shows the `approvalMode.policyFile.state.*` text in zh-TW and en-US, and the wire value (for example `deny_rules_only`) does not appear in the dialog (precondition: the `{path}` of the same view is shown).
- The create form's confirmation for skip uses `confirm.bodyNew` and sends no `dry_run` (there is no task yet).
- The dialog for switching to skip has default focus on "Cancel"; after cancel no IPC is sent.
- en / zh keys are consistent (typecheck); no forbidden wording; `copy_has_no_internal_notes`: no product string contains a decision id pattern (`O\d+`, `D\d+`, `M-\d+`, `PR \d`) or a test name pattern (`_asks`, `_denies`, `_approves`, `skip_`).
- The frontend writes no local mode setting.
- PR 5b: the project default menu, both new timeline rows, the #257 wording.
- PR 5b `timeline_marks_skip_ui_auto_approval`: an `approval.resolved{actor: policy, policy_rule_id: ui.auto.command, approval_mode: skip_confirmations}` shows the row "Approved automatically (Skip confirmations): {title}" (precondition: the same approval with `approval_mode: auto` does not show that row, and one with `builtin.mode.skip_confirmations` does).

### Invariants that block merge

| ID | Invariant | Test and precondition assertion | Mutation that must fail a test |
| --- | --- | --- | --- |
| M-1 | A mode read failure, NULL or unparseable value is always `ask` | the three tests of PR 3a (precondition: approved under auto) | `unwrap_or_default()` or `serde(default)` returning `Auto` |
| M-2 | A new event's mode is required; an apply that forgets it is caught | round-trip tests (PR 1b, PR 4) | delete the apply line that writes the column; change the migration back to `DEFAULT 'auto'` |
| M-3 | Skip mode is the only path for policy to approve a human-only kind, and only when the projection is skip, tier <= 2 and `allow_once` is chosen | PR 1c paired tests | make the M3 mode check always true; always false (a test fails in each direction) |
| M-4 | Policy never closes a question card with approved / denied / refusal denied (Q1; `answered` is already user-only in main's actor table) | `policy_approves_question_ui_auto`, `policy_approves_question_skip` (PR 1a; `read_only` question) | delete Q1; check only the skip rule id |
| M-5 | In skip, a choice-shaped request shows a card | `skip_choice_shaped_asks`, `skip_switch_mode_asks`, and a PR 3b test (a pending `switch_mode` card stays pending after a switch to skip) | `question_shaped` always false; remove Q-shape condition 3 |
| M-6 | The mode is read inside the `record()` tx, so a switch back to ask applies to the next request | `prepare_then_switch_uses_new_mode`, `switch_back_to_ask_next_request_asks` | read the mode in `prepare` |
| M-7 | Loosening needs backend confirmation (three IPCs) | PR 3b / PR 4 negative tests (precondition: success with the flag) | check only in the frontend |
| M-8 | A switch and its batch resolves are atomic; recompute reads only committed payloads | injected tx failure test; clear-`Live` test | split into two txs; take inputs from `Live` |
| M-9 | The mode events have a single writer | static scan + parallel `set_mode` | add a second writer in `TaskService` |
| M-10 | Structural path Deny is unchanged in every mode; `deny_scope_only` uses all, not any | PR 2b mixed-reason tests | `all` to `any`; add a wildcard to `is_scope_reason` |
| M-16 | In skip, a user-written Deny rule for the request's class or base class comes before every skip approval (scope-only path Deny and path `Ask` included) | `skip_scope_deny_with_user_deny_rule_denies`, `skip_new_dir_edit_with_user_deny_rule_denies`, `skip_short_name_edit_with_user_deny_rule_denies` through the real classifier (precondition: approved without the rule; `classified_kind == unclassified`) | `apply_mode` looks only at `deny_rule_id`; ignore `user_deny_rule`; look up the rules by the classified class only; check `user_deny_rule` only in the scope-only row |
| M-18 | A request at any site of the §4 table "`paths_unchecked` sites" is not approved in skip | PR 2d `paths_unchecked_cases` rows and `paths_unchecked_sites_match_table`; the O13 tests of PR 3e (precondition: the normal form is approved in skip) | ignore `paths_unchecked`; set `paths_unchecked` only for too many and too long paths; drop it from the `classify_checked` `None` branch; set only `diff_not_allowed` at the diff sites; drop the `~` / braces check of text that was not tokenized; check `~` / braces only on paths with `is_location` (the working-directory row); drop the malformed-field sites; keep the `!has_command` condition at `classify.rs` 2269 |
| M-19 | Terminal-task cleanup is not approved in skip | `skip_terminal_cleanup_asks`, `terminal_task_skip_approval_refused` | drop `task_terminal` from `apply_mode`; drop the M2 terminal check |
| M-20 | An unreadable `policy.json` lowers skip to auto (O10) | `skip_policy_file_ignored_does_not_approve` | treat status `Ignored` like `Loaded` |
| M-22 | A deleted `policy.json`, a change outside AgentDock or a missing ack file lowers skip to auto until the user acknowledges it, on the ACP and the guarded path; AgentDock's own save over an acknowledged file does not, and a save over a file that was not acknowledged does not acknowledge it (O14, best effort); the TaskView reports the reason (O15) | `skip_policy_file_deleted_lowers_to_auto`, `skip_policy_file_changed_outside_lowers_to_auto`, `skip_missing_ack_file_lowers_to_auto`, `skip_host_policy_policy_file_changed_lowers_to_auto`, `policy_save_through_agentdock_keeps_skip`, `policy_save_after_outside_change_keeps_downgrade`, `acknowledge_policy_file_restores_skip`, `task_view_downgrade_values`, `downgrade_chip_label_per_value` | skip the digest comparison; skip it on the guarded path only; treat a missing ack file as unchanged; do not update the ack file in `save_policy_settings`; update the ack file in `save_policy_settings` unconditionally; compute the downgrade in the frontend |
| M-21 | A write, delete or move path under the app data root, as the request names it, is `ControlFile` in every mode (a best-effort rule, O16) | `skip_write_to_agentdock_policy_file_denies`, `skip_delete_agentdock_event_db_denies`, `control_files_denied_in_all_modes`, `write_under_app_data_is_control_file` | drop `protected_roots`; make `ControlFile` a scope reason; check reads too |
| M-17 | An agent's own `git_push` with `delivery_pr_required` is a card in skip, AgentDock's task-branch push is not; alpha.2 passes the constant true | PR 3d X2 pair and `delivery_pr_required_is_constant_true_in_alpha2` | ignore `source`; pass `false` |
| M-11 | Only `allow_once` is chosen | `skip_allow_always_only_asks`; store rule M2 | move Q5 out of the skip branch |
| M-12 | AgentDock never puts the agent into its native skip mode | `skip_never_sends_set_mode`, the existing forbidden-modes test | send `bypassPermissions` in skip |
| M-13 | Persist before answering the agent | the existing `policy_decision_persists_before_answer` (`crates/agentdock-orchestrator/tests/approvals_adversarial.rs` 2419) extended to skip (PR 3a) | move answer before commit |
| M-14 | The existing P4-7 invariants A1–A16 are unaffected | all P4-7 tests pass unchanged | edit `AUTO_APPROVABLE` / `tighten` / `exclude_from_auto` |
| M-15 | AgentDock's own secret-file and fs-scope checks are unchanged in skip (O1, O2b) | the three unchanged-in-skip tests of PR 3d | relax `commit_all`, `range_sensitive_files`, `SecretPath` or `WorkspaceScope` when the mode is skip |

## 7. Acceptance commands and expected results

On the owner's Windows machine the Rust build uses `CARGO_TARGET_DIR=D:\cargo-target\agentdock`; Linux uses the default.

```bash
python -B -I docs/contracts/validate_fixtures.py                       # PR 1a/1b/1c: 0 failures, including the new mutations
cargo test -p agentdock-core
cargo test -p agentdock-store --test contract_mutations --test contract_fixtures --test project_registry
cargo test -p agentdock-policy                                         # PR 2a–2d
cargo test -p agentdock-orchestrator --test approval_modes --test approvals_adversarial --test decide_call_sites
cargo test -p agentdock-orchestrator --test guarded_operations --test publish_push --test task_flow
cargo test -p agentdock-desktop --test command_registration            # PR 4
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
npm run typecheck && npm test && npm run build                         # PR 4, 5a, 5b
python -B -I docs/tasks/lint_packets.py                                 # 0 violations
```

Re-run the §3 searches on the current main before each PR. The PR 3a description must attach the S0 measurement record (adapter, version, the `request_permission` options captured). Before PR 5b merges, attach one manual run on a real machine: Claude Code and Codex each run one task in skip mode; export the events and confirm every automatic approval has an `approval.resolved{actor: policy, approval_mode}` (requests that end in a card, such as X2 or Q-shape, are resolved by the user), and that after switching back to ask the next request shows a card.

## 8. Spec references and porting sources

- Owner requirement and decisions 1–4 (2026-12-18, conversation record, not in the repo; summarized in §1) and the owner answers O1–O7 (2026-12-18, "全部照建議"), O8–O11 (round 2, 2026-12-18), O12–O15 (round 3, 2026-12-19) and the direction O16 (round 4, 2026-12-19).
- The 2026-12-18 inventories (policy / orchestrator / docs / ui), design A, design B and the adversarial review (not in the repo; this packet takes B as the body, grafts A's tier cap, contract split and non-merged tx, and handles the review's blocking items).
- ADR-0002 APR-1, APR-9, APR-10, APR-11, PRL-1, PRL-4; ADR-0003 line 69, line 98, open question 7; ADR-0006 line 135 G6; ADR-0007 (this PR).
- P4-3 §5, P4-5 line 14, lines 19–20, line 26, P4-6 line 182, P4-7 §1, Q1–Q12, A1–A16, P7-2 lines 16 and 130, P3-10 line 123.
- `docs/contracts/checkpoint-and-replay.md` lines 79–104, `docs/contracts/acp-capabilities.md` lines 95 and 104.
- Code (`ec321a4`): `rules.rs:33–54,104–168,176–237,477`; `tier.rs:80–107,166`; `classify.rs:334–364,455–503`; `path_scope.rs:141–156`; `approvals.rs:77,639–658,1250–1398,1433–1687,1863–1980,2276–2341`; `guarded.rs:526,533–557,584–606`; `lifecycle.rs:67–85,403,610–620,1403–1424,1490–1545`; `crates/agentdock-acp/src/client/permissions.rs:5–9`; `adapters.rs:116–124`; `AgentDockApproval.tla:86,208–242`.
- No porting source.

## 9. Dependencies

None added. If `trybuild` is used for the compile-time negative fixture it **needs audit**; the alternative is a static scan test (no new dependency), chosen by the implementer and explained in the PR 3d description.

## 10. Model tier (honest)

PR 1a, 1b-1, 1b-2, 1c, 2a–2d, 3a–3e: strong model to implement and strong model to review (contract, store invariants, fail closed, races, atomicity). PR 0: strong model writes, owner approved. PR 4, 5a, 5b: standard model to implement and strong model to review (backend confirmation flag, honesty of the wording).

## 11. Common mistakes and pitfalls

- Putting skip mode into `tighten` or `decide`: it breaks `tighten_never_loosens` and `decide_call_sites.rs`. It can only live in the outer `apply_mode`.
- Reading the mode in `prepare` (outside the lock): a request prepared before a switch keeps the old mode.
- Using `serde(default)` / `unwrap_or_default()` / `DEFAULT 'auto'`: it swallows errors as `auto`, which is a loosening for a user who chose "ask every time".
- Recording an automatic approval as `actor: user`: it violates P4-7 A4 and CONVENTIONS line 137.
- Choosing `allow_always`: the agent remembers a permanent grant and switching back no longer works.
- Assuming "no question card exists" means "skip may approve everything": before P4-5a the source of questions is unknown, so Q-shape must fail closed.
- Writing only the refusing half of a paired test: e13 / b3a passing unchanged can be vacuous (M3 broken into "always refuse" also passes).
- Using `any` for `deny_scope_only`: OutsideRoots + DeleteRoot would be approved.
- Writing the mode event directly from `TaskService` or the IPC layer: it bypasses `ApprovalService.lock`.
- Letting the batch resolve depend on `Live`: wrong after a restart or when pending cards are restored in future.
- Treating X2 as covering `host_policy` pushes: it applies only to `source == acp_permission`; AgentDock's own task-branch push is approved in skip.
- Reading `delivery_pr_required` as false when the workflow cannot be read: it fails closed to true.
- Calling `Store::policy_tier_for_task` inside `record()`'s tx: it takes the store lock again; use the Tx-level read of §3.
- Wording such as "only questions wait for you" or "writes outside the worktree are also approved": the first is false before P4-5a, and the second does not cover client fs.
- Treating "TLA invariants not broken" as evidence: `GrantApproval` does not separate actor or mode, so that conclusion is vacuous; this packet does not claim TLA covers switching.
- Relaxing `commit_all`, the pre-push sensitive-file check, `SecretPath` or `WorkspaceScope` "because the mode is skip": the owner decided to keep them (O1, O2b).

## 12. Reviewer checklist

- [ ] ADR-0007 is merged; the answers to O1–O16 are written in the ADR and this packet and the behaviour matches the wording.
- [ ] Every site of the §4 table "`paths_unchecked` sites" sets `paths_unchecked` and has its paired test; an unrecognized program is not `paths_unchecked` and the screen says it is approved (O12, O13).
- [ ] `policy.ack.json` has two writers only, the digest comparison runs at each request, batch recompute and TaskView read, and the chip shows `approval_mode_downgrade` (O14, O15).
- [ ] `AUTO_APPROVABLE`, `requires_user`, `tighten`, `exclude_from_auto` and `FORBIDDEN_PERMISSION_MODES` are not modified.
- [ ] Every mode read point fails closed to `ask` and has a negative test.
- [ ] Both directions of the store M3 paired test exist, each with mutation evidence.
- [ ] Q1 (policy never closes a question card) and Q-shape both have tests whose preconditions are asserted.
- [ ] The mode is read inside the `record()` tx; `set_mode` is the only writer; the batch resolve recomputes from committed payloads.
- [ ] All three IPCs check `confirm_loosening` in the backend.
- [ ] Every automatic approval is `actor: policy` + `approval_mode`, with rule id `builtin.mode.skip_confirmations` or the `ui.auto.*` / user-written Allow rule that approved it, and chooses only `allow_once`; the timeline row keys on `approval_mode == skip_confirmations`, actor `policy` and `approved`.
- [ ] `commit_all`, `SensitiveFilesInRange`, the client fs scope and `SecretPath` behave as before (O1, O2b); `secret_read` is approved in skip (O2a); an `allow_always`-only request shows a card (O4).
- [ ] The wording contains no forbidden term, states as guarantees only the five of §1 (O16), and calls every refusal rule best effort with the known ways around it; en and zh say the same and carry no internal notes or test names.
- [ ] The chip is persistent, the skip banner shows only when the effective mode is skip and cannot be dismissed, the confirmation defaults to "Cancel".
- [ ] The S0 record is attached to PR 3a (before it merges); the PR 5b description has the real-machine event export.
- [ ] X1 and X2 from P2-11 are reflected in `apply_mode`, M3 and the decision table (the X1 arm of `apply_mode` by P2-11 PR 8a); X2 is marked as an owner decision (O9) with the alpha.2 constant-true limit stated.
- [ ] Each PR is at most about 400 lines including its tests, its §6 tests were written first in the same PR, and the §3 searches were re-run on the current main; between PR 1b-1 and PR 3b-2 `TaskService::create` writes the old format and `old_format_task_policy_decisions_accepted_after_m4` passes.
