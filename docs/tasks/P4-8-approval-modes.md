# P4-8: Approval modes — ask / auto / skip confirmations (per project and per task, switchable mid-task)

> **繁中摘要**：擁有者（2026-12-18）要求權限設計比照 Claude Code，能選自動，或略過確認而自動執行一切任務、不必逐一確認（原文逐字引用在 §1）。本包新增 AgentDock 自己的三段「核准模式」：`ask`（每次詢問）、`auto`（自動，依類別；即現行 P4-7 行為）、`skip_confirmations`（略過確認）。模式是 task 的一級狀態：專案有預設值、建立 task 時可改、task 執行中可切換，每次設定與切換都寫成事件，畫面持續顯示目前模式。略過確認由 **AgentDock 後端** 代為核准每個權限請求並逐筆寫 `approval.resolved{actor: policy, policy_rule_id: builtin.mode.skip_confirmations, approval_mode: skip_confirmations}`；agent 仍以一般模式啟動，`FORBIDDEN_PERMISSION_MODES` 不變。這會推翻 ADR-0002 APR-1／APR-10／PRL-1、ADR-0003 的 user-only 規則與 P4-7 non-goal（:55），所以 **PR 0 是 ADR-0007**（擁有者已於 2026-12-18 核可，隨本 PR 合併生效），其後才動契約、引擎與 UI。提問卡（`request_kind: question`）在略過模式下照樣出卡、policy 永不代答；但 main 上沒有任何程式產生提問卡（P4-5a 未做），所以本包另加「形狀像選擇題就 fail closed 出卡」的保護，並把 store 補上「policy 不得以 approved／denied 結案提問卡」。所有模式讀取失敗一律當 `ask`。擁有者 2026-12-18 對 O1–O7 全部「照建議」：略過模式下 AgentDock 自己的 commit／push 機密檔檢查與 client fs 的 `SecretPath`／`WorkspaceScope` 拒絕都保留；`secret_read` 這張卡在略過模式自動核准；D7 的自動拒絕清單接受；只提供 `allow_always` 的請求照樣出卡；接受 Q-shape 過渡（S0 實測若漏判，改成 P4-5a 先完成）；**排進 `v0.1.0-alpha.2`**；ADR-0007 核可。共 10 個 PR（PR 0、1a、1b、1c、2、3a、3b、4、5a、5b；PR 1a 與模式無關，可獨立先行），每個約 400 行以內。

Issues: #8, #51 (new issue to open: "Three-level approval modes") | Gate (#51): G5, G7 (host policy); this packet amends the definitions of G5 and G7, see "Documents changed by PR 0" in §1 | Model tier: **PR 1a, 1b, 1c, 2, 3a, 3b: St; PR 0, 4, 5a, 5b: S/R**

Status: Accepted for implementation 2026-12-18. The owner answered O1–O7 on 2026-12-18 ("全部照建議", "Owner decision 2026-12-18" below); D1–D11 are still coordinator defaults that the owner can overturn, and so is **X2 in its "ask instead of refuse" form** (see §2 "Cross-packet requirements"). Round-1 review fixes were applied on 2026-12-18. Line numbers refer to `origin/main` `ec321a4`; `lifecycle.rs` 1490–1545 was read directly, the rest come from the 2026-12-18 inventory and adversarial review. Re-run the searches of §3 before implementing (CONVENTIONS §0 rule 6).

Release target (Owner decision 2026-12-18, O6): **`v0.1.0-alpha.2`**. PR 3a must not merge before the S0 measurement of §2 is done.

| PR | Branch | Content | After | Size |
| --- | --- | --- | --- | --- |
| PR 0 | `docs/p4-8-approval-modes` | ADR-0007, this packet, the document revisions and notes listed in §1 (this PR) | — | docs |
| PR 1a | `feat/p4-8-1a-question-closure` | store and validator: approved / denied / refusal-denied of a question card may be written only by `user` (adversarial review B1); independent of modes, may land first | — | ~150 |
| PR 1b | `feat/p4-8-1b-mode-events` | contract: `ApprovalMode`, `task.created.approval_mode(+_source)`, `task.approval_mode_changed`, `project.approval_mode_changed`, `approval.requested` recompute fields (`path_verdict`, `auto_exclusions`, `question_shaped`, `source`, `delivery_pr_required`), migration 0007, projector (including `project.registered` writing `auto`), fixtures 16 and 17. Re-estimate the size when the PR starts; if it exceeds about 400 lines it splits into 1b-1 (events, projector, migration) and 1b-2 (`approval.requested` fields) | PR 0 | ~400 (may split) |
| PR 1c | `feat/p4-8-1c-skip-acceptance` | contract: store rules M1–M6 (the only legal path for policy to approve a human-only kind in skip mode), `approval.resolved.approval_mode` | PR 1a, PR 1b | ~350 |
| PR 2 | `feat/p4-8-2-apply-mode` | `agentdock-policy`: `apply_mode` in `mode.rs`, `FinalDecision`, `PathVerdict.deny_scope_only`, `DenyReason` classification | PR 1b | ~380 |
| PR 3a | `feat/p4-8-3a-engine-mode` | orchestrator: read the mode inside the `record()` tx, apply `apply_mode` at both call sites, fail closed, feed `FinalDecision` into `resolve_locked` | PR 1c, PR 2, S0 (and P4-5a first if S0 finds a missed question, O5) | ~400 |
| PR 3b | `feat/p4-8-3b-set-mode` | orchestrator: `ApprovalService::set_mode` (single writer, batch approval of pending cards only when switching to skip, invalidate unused grants on tightening), task creation carries the mode | PR 3a | ~400 |
| PR 4 | `feat/p4-8-4-ipc` | `task_create` requires a mode, `task_set_approval_mode`, `project_set_approval_mode`, `TaskView` / `ProjectView` fields, backend loosening confirmation | PR 3b | ~350 |
| PR 5a | `feat/p4-8-5a-mode-ui` | create form, header chip and switch control, skip-mode banner, confirmation dialog, i18n | PR 4 | ~400 |
| PR 5b | `feat/p4-8-5b-project-default-and-log` | project default in Settings → Projects, transcript auto-approval row and mode-change row, #257 wording fix | PR 5a, #257 merged | ~350 |

## 1. Goal and non-goals

### Requirement (owner, 2026-12-18, verbatim)

「實際上我希望如權限可以設計的跟claude code類似，能選自動或是略過確認就自動執行一切任務不像我確認」

### Decisions the owner already made

1. Three modes: "ask every time", "auto" (approve by category, high-risk still asks), "skip confirmations" (run everything automatically). The screen shows the current mode at all times.
2. In skip confirmations: no approval card at all, except question cards that offer choices or doubts when the requirement is unclear. Force push, remote branch deletion and writes outside the worktree are no exception.
3. AgentDock approves every permission request on the user's behalf and records each one; the agent still starts in its normal mode (never the agent's own `bypassPermissions` / full-auto). The user can switch back at any time.
4. Scope: a project default mode, a mode chosen when a task is created, and a switch while the task runs (the switch is written to the event log).

### Owner decision 2026-12-18 (O1–O7, "全部照建議")

| ID | Decision (Owner decision 2026-12-18) |
| --- | --- |
| O1 | **Keep** AgentDock's own refusal of a commit that contains likely secret files (`commit_all`) and the pre-push `SensitiveFilesInRange` check. Skip mode does not relax them. |
| O2 | (a) The `secret_read` card (turned into "ask" by `exclude_from_auto`) is **auto-approved** in skip mode. (b) The ACP client-fs refusals `SecretPath` and `WorkspaceScope` are **kept**; the UI copy says so (banner text in §5). |
| O3 | The auto-deny list of D7 is accepted: structural path denials (`DeleteRoot`, UNC and the other structural reasons), user-written Deny rules, and reviewer read-only denial stay denied in skip mode. |
| O4 | A request that offers only `allow_always` (no `allow_once`) still shows a card in skip mode (option A). |
| O5 | The Q-shape transition is accepted (option A, §5): until P4-5a exists, choice-shaped requests ask. If the S0 measurement of §2 shows that Claude Code or Codex clarification questions go through `request_permission` and the shape test misses them, the answer becomes B automatically: P4-5a is completed first, before skip mode ships. |
| O6 | **P4-8 is scheduled into `v0.1.0-alpha.2`** (the draft recommended "after alpha"; the owner decision wins). G5 is rewritten as in "Documents changed by PR 0" below. |
| O7 | ADR-0007 is approved (it overturns APR-1 / APR-10 / PRL-1, the user-only rule of ADR-0003 and PRD lines 38 and 58). |

### Goals

- **Three modes**: `ApprovalMode { Ask, Auto, SkipConfirmations }`, wire values `ask | auto | skip_confirmations`, looseness `ask(0) < auto(1) < skip_confirmations(2)`. The word `bypass` is not used, to avoid confusion with the agent's native `bypassPermissions` (`crates/agentdock-acp/src/adapters.rs:116`).
  - `ask`: every `Approve` becomes `AskUser` (including `ui.auto.*` rules).
  - `auto`: identity, i.e. today's P4-7 pipeline (the `ui.auto.<class>` switches stay in the global `policy.json`, P4-7 Q7).
  - `skip_confirmations`: everything in the decision table of §5 becomes `Approve{builtin.mode.skip_confirmations}` except the listed exceptions; only `allow_once` is ever selected.
- **The mode is task state and every change is an event**: project default (`project.approval_mode_changed`), at creation (`task.created.approval_mode`), switch while running (`task.approval_mode_changed`). The actor of all three can only be `user`.
- **Backend decision**: the mode is applied at the outermost layer of the Rust decision chain, read inside the same tx as `record()`; the frontend only displays backend state (AGENTS.md line 12, P4-4 §11).
- **Per-request record**: every automatic approval still writes `approval.requested` first, then `approval.resolved{actor: policy, policy_rule_id, approval_mode}`, and only after commit is the agent answered (P4-7 A5).
- **Fail closed**: a mode read error, an unparseable value or a NULL column is treated as `ask`, with one warn written.
- **Honest wording**: the screen states only protections that really hold and the exceptions (CONVENTIONS §6 item 7, `docs/tasks/CONVENTIONS.md` line 143).

### Non-goals

- Never put the agent into its own skip mode; never call `session/set_mode` to change a permission mode; `FORBIDDEN_PERMISSION_MODES` is not shortened (APR-11, P3-10 line 123).
- `AUTO_APPROVABLE` (still 3 classes), `requires_user`, `tighten`, `exclude_from_auto` and `decide*` are not changed; `auto_approvable_is_exactly_three`, `tighten_never_loosens` and `decide_call_sites.rs` pass unchanged. Skip mode is a separate outer layer, not a loosening of existing functions.
- `actor: user` is never used for an automatic approval (P4-7 A4, CONVENTIONS line 137).
- AgentDock's own protections stay as they are, by owner decision O1 and O2(b): the `commit_all` refusal of secret files (`crates/agentdock-integrations/src/git/write.rs`), the pre-push `range_sensitive_files` / `SensitiveFilesInRange`, and the ACP client fs `WorkspaceScope` / `SecretPath` (`client_fs.rs`). They are not approval cards.
- Policy never answers a question card (P4-5 lines 19–20).
- No new `ActorKind` (coordinator decision: keep `policy` + a reserved rule id + the `approval_mode` field; the alternative `ActorKind::Mode` would touch every actor allow-table).
- P4-5a (`classify_request_kind`, `ApprovalOptions`, the answer IPC) and P4-5b (denial limit) are not built here; only the interfaces to them are defined.
- The TLA model is not extended (coordinator decision, reason in §11); only the mapping table at `docs/verification/tla/README.md` line 101 is updated.
- `approval.requested` and `approval.resolved` are not merged into one tx (adversarial review C1: both are already written under the same `self.lock`, and `set_mode` takes the same lock, so it cannot slip between them).

### Coordinator decisions (2026-12-18; defaults the owner can overturn)

| ID | Decision | Reason |
| --- | --- | --- |
| D1 | Old events and rows are always read as `auto` (migration backfill for existing rows; the projector writes `auto` explicitly for an old `task.created` and for **every `project.registered`**, so a rebuild gives the same result); new events always carry the mode. The projector also records whether the `task.created` carried the mode (`approval_mode_source` NULL means an old task); M4 uses that boundary | Old replays keep their behaviour; rebuild equals append |
| D2 | A project default affects only tasks created afterwards, never existing tasks | Same as changing Claude Code settings not affecting a running session |
| D3 | Tier 3 / 4 projects cap the effective mode at `auto` (`effective = tier∈{3,4} && mode==skip ? auto : mode`); store M3 checks the tier as well; a tier read error counts as tier 4 | Keeps "a tier only tightens"; alpha projects are tier 2 (`P4-7…md:97`), so it does not trigger in practice |
| D4 | Switching **to `skip_confirmations`** (effective mode skip, not capped by tier) approves the task's pending non-question, non-exception cards in the same tx; the confirmation dialog shows the count. A switch ask→auto does **not** approve pending cards (they stay pending) | The owner's "no approval card at all"; keeps M5 consistent |
| D5 | Tightening never withdraws already-resolved requests; host grants that the new mode would not approve and that have not Started are recorded `invalidated` in the same tx (adversarial review C5 unified the scope) | PRL-4 "tightening applies immediately" |
| D6 | The mode survives a restart; pending cards are still invalidated by recovery, never approved after a restart | The owner wants "switch back at any time", not "reset on restart"; a crash is never replayed |
| D7 | Denials that skip mode keeps: structural path Deny (`DeleteRoot`, `UncPath`, `AlternateDataStream`, `NulByte`, `DevicePath`, `ReservedDeviceName`, `TooLong`, `TrailingDotOrSpace`, `NotAbsolute`, `RootMissing`), user-written Deny rules, reviewer read-only Deny, no allow option | None of them is a card, so keeping them does not break "no cards"; `DeleteRoot` can delete the project root and UNC carries NTLM leakage risk. Accepted by the owner (O3) |
| D8 | In skip mode the second attempt of a superseded operation (checkpoint-and-replay Rule 5, `docs/contracts/checkpoint-and-replay.md:104`) is also auto-approved, but `approval.requested` carries `supersedes_operation_id` and the timeline marks it as a retry | The owner's decision 2 says "everything"; the evidence checks are unchanged |
| D9 | Any switch to a looser mode (including at task creation and when changing the project default) needs a backend confirmation flag; tightening does not | PRL-4, adversarial review A3 |
| D10 | `pr_merge` (host_policy) is auto-approved in skip mode (alpha implements no merge, CONVENTIONS §6 item 8, so D10 can only trigger once a merge exists, in V1) | The owner's decision 2 says "everything"; PRD line 38 "no auto-merge" is amended by ADR-0007 to "needs a human by default; skip mode lets AgentDock merge a PR to the default branch without a per-request confirmation"; a merge still needs someone or a flow to start it, and the evidence checks are unchanged |
| D11 | `branch_delete` and `worktree_remove` cleanup approvals raised after a task is terminal (`lifecycle.rs` about 1441–1452) always show a card: a terminal task cannot switch its mode, so "switch back at any time" would not hold for irreversible cleanup (#37 is V1; alpha does not reach it) | Keeps the owner's decision 3 true |

### Documents changed by PR 0

Rule for every edit: the merged text stays; add a "superseded by ADR-0007" or "Note 2026-12-18" annotation next to it (repo convention, nothing is deleted).

- **New** `docs/decisions/0007-approval-modes.md`: the three modes, `builtin.mode.skip_confirmations`, store rules M1–M6, the agent stays in its normal mode, the gates that still hold in skip mode (evidence, head binding, consume at Start, unknown is never auto-reconciled, a crash is never replayed, structural path Deny, AgentDock's own secret-file and fs-scope checks), and the final answers to O1–O7. Partially supersedes:
  - ADR-0002: APR-1 "never approve" now applies to extensions only; the APR-10 default ask set applies to `ask` / `auto` only; PRL-1 (line 150) becomes "needs a human by default; skip mode is the user's advance authorization". APR-11 and PRL-4 still hold and are restated.
  - ADR-0003: the user-only definition at line 69 becomes "user-only in `ask` / `auto` modes"; the table at line 98; open question 7 (line 143) is closed.
  - ADR-0007 states what skip mode **approves**, not only what it keeps: writes and link escapes outside the worktree (also into other tasks' worktrees) that arrive as agent permission requests, force push, branch deletion and merge (its §4).
- **Contracts** (text in PR 0, schema and validator in PR 1b / 1c): `docs/contracts/checkpoint-and-replay.md` lines 79–95, `docs/contracts/acp-capabilities.md` line 95, `docs/contracts/README.md` line 61.
- **Principles**: `docs/PRD.md` lines 38, 58, 99, 106, 109; `docs/architecture.md` line 98; `docs/tasks/CONVENTIONS.md` line 144 (and the line-137 cross-reference); `docs/tasks/P5-5-windows-path-acceptance.md` D (link escapes), `docs/tasks/README.md` real-use alpha table row 9 and G7 ("link escapes never auto-approved" and "no cross-task access" hold in `ask` / `auto`; skip follows ADR-0007); notes on `docs/contracts/state-machines.md` line 143, `docs/tasks/P7-2-commit-push-pr.md` line 17 and the README line "merge stays user-only"; `docs/architecture/project-policy-file.md` lines 22–25 (note: tier 3 / 4 cap the mode at `auto`).
- **UX**: `docs/ux/states-and-indicators.md` §9 lines 145, 176 and 183 (the persistent "AgentDock still asks before the operations it performs itself" text and rule 6 hold in `ask` / `auto`; in skip the text says AgentDock approves them on the user's behalf and records each one); `docs/ux/acceptance-criteria.md` UX-76 (the Policy-not-enforced indications must show in all three modes; only the sentence "AgentDock still asks before the operations it performs itself" is replaced in skip by the UX-96 wording) and UX-78 ("in every mode" becomes "in ask and auto modes"); three new criteria **UX-96, UX-97, UX-98** (the draft proposed UX-79–81, but UX-80 and UX-81 already exist on main and UX-79 is not used in the table; the new rows take the next free numbers after UX-95): UX-96 persistent mode chip and skip-mode banner, UX-97 loosening confirmation with Cancel as the default button, UX-98 mode switches and automatic approvals are written to the timeline; `docs/ux/README.md` line 69; one blanket note on `docs/contracts/checkpoint-and-replay.md` lines 80–82 and 93 and `docs/contracts/README.md` line 54 ("user only" holds in `ask` / `auto`).
- **P4-7**: lines 55 (non-goal), 549 (A8), 643 and 648 (reviewer checklist) get a note "three approval modes come from P4-8, not in P4-7's scope; P4-7 itself still has no bypass switch". P4-7's code invariants are unchanged.
- **Task index** `docs/tasks/README.md`: index row, dependency graph, wave table, "Not yet covered", open questions, G5 and G7 wording. G5 (human confirmation before a PR) now reads "verified in `ask` and `auto` modes; in `skip_confirmations` the user's advance authorization replaces the per-request card and every approval is recorded as `approval.resolved{actor: policy, approval_mode}`". G7's "Proven by" gains P4-8.
- **TLA**: `docs/verification/tla/README.md` line 101, the `GrantApproval` row, gets "mode-driven policy approval; the model does not separate actor, class or mode and does not cover mode switching".

### What skip mode approves (stated, not only what it keeps)

Because the owner's decision 2 says "no exception", a skip-mode task approves, per request and recorded: writes and link escapes (junction or symbolic link) outside the worktree, including into other tasks' worktrees, when they arrive as agent tool permission requests (scope-only path denials and path `Ask`, for example 8.3 short names); force push and branch deletion requested by the agent; merge (D10, V1); `secret_read` (O2a). Structural path denials (D7), the user's own Deny rules, reviewer read-only and AgentDock's own secret-file and fs-scope checks still refuse. Documents that claim otherwise (P5-5 D, README alpha table row 9 and G7, PRD line 106, `states-and-indicators.md` lines 145, 176, 183, UX-76) get a note: the claim holds in `ask` and `auto`.

Two cases still show a card in skip mode although they are not questions; both are written into the decision table, ADR-0007 §4 and the skip banner: **X1** `default_branch_push` is never approved by policy (OQ-7); **X2** an agent's own `git_push` command (source `acp_permission`) when the effective delivery is `pr_required` (a coordinator decision, pending owner confirmation).

### Known limitations (the screen and the release notes say so)

- Programs the agent runs inside its own process (npm scripts, shell child processes) were never intercepted by AgentDock, in any mode.
- In skip mode the P4-5b denial limit almost never triggers; the remaining denial sources (D7), when they repeat, still go to SafetyPause (`crates/agentdock-orchestrator/src/tasks/mod.rs:218–227`); that is a pause, not a card. Whether an expiry counts as a denial is defined by P4-5b.
- The `ui.auto.*` switches have no event (P4-7 Q4), so an `auto` approval cannot reconstruct the switch state at the time; only `policy_rule_id` remains.
- Before P4-5a there is no real question-card recognition (O5).
- A downgrade cannot misread the mode: the store refuses to open a database with a newer schema (`crates/agentdock-store/src/error.rs:10`, `open.rs:49`), and unknown event types are rejected (`apply.rs:315`).

## 2. Prerequisites and parallel work

- Prerequisites: P4-7 (PR 3c, the `exclude_from_auto` of Q5, is merged; #257 = P4-7 PR 5a and P4-7 PR 5b are not merged yet; P4-8 PR 5b waits for #257).
- **S0 measurement (must be done before PR 3a merges; the result goes into the PR 3a description)**: run the Claude Code and Codex adapters once each and trigger (1) a clarification question when the requirement is unclear (Claude Code AskUserQuestion, ExitPlanMode plan confirmation), (2) an ordinary edit / execute. Record whether each goes through `session/request_permission`, the `kind` and number of `options`, and whether `allow_once` is offered. Use the result to confirm that the Q-shape rule of §5 catches every question and does not catch ordinary edit or execute requests; if it misses a question, O5 becomes B (P4-5a first). For that branch: P4-5 keeps `question_requests` off for the four alpha adapters (claude, codex, gemini, grok), so finishing P4-5a alone does not make them produce `request_kind = question`; B therefore also needs `question_requests` turned on for the measured adapter (which overturns that P4-5 non-goal and is an owner decision) or another approach. Currently **unverified**.
- PR 0 is the owner-approved ADR (O7, done). PR 1a does not depend on PR 0 and can go at any time.
- PR 5b starts from a fresh main after #257 merges; it is not stacked on #257.
- Interface to P4-5a: when P4-5a ships, `request_kind == Question` replaces the Q-shape as the source of the question flag (Q-shape stays as a second line of defence); the store rule of PR 1a was already a prerequisite of P4-5a.
- Interaction with P2-10b (wave 14, writes the project tier): the tier cap of D3 only triggers after P2-10b merges.
- Cross-packet requirements from P2-11 (workflow profiles), applied by this packet (X1 is an owner decision; X2's shape is a coordinator decision):
  - **X1** (Owner decision 2026-12-18, OQ-7 = A): the M3 exception ("policy may approve human-only kinds in skip mode") excludes `default_branch_push`; that kind is human-only in every mode. See the decision-table row and store rule M3.
  - **X2** (coordinator decision 2026-12-18, **pending owner confirmation**; open question 43 in `docs/tasks/README.md`): a request whose source is `acp_permission` (a command the agent runs itself, classified as `git_push`) is never auto-approved when the effective delivery is `pr_required`; in skip mode it shows a card instead of being refused. It does **not** apply to `host_policy` pushes: AgentDock's own push of the task branch to open a PR is approved in skip as the decision table says. `ModeInputs` carries `source` and `delivery_pr_required`. **Fail closed:** a Legacy task, an unreadable workflow, a read error, and every project before P2-11 PR 4a ships (alpha.2) count as `pr_required`, so `delivery_pr_required` is true. Force push and other classes are not covered by X2 (owner decision 2, "no exception"); P2-11 and ADR-0008 state that limit.
  - If P2-11 merges first, these items are applied when PR 2 and PR 3a of this packet are written; if this packet merges first, P2-11 syncs to it.

## 3. Files

Per CONVENTIONS rule 6, re-run these searches on the current main before implementing and update every hit:

```bash
rg -n "TaskCreatedPayload|auto_resume_policy" crates docs/contracts
rg -n "policy_tier_changed|PolicyTierChanged" crates docs/contracts src src-tauri
rg -n "human_only_kind|human_only_class" crates docs/contracts
rg -n "request_kind" crates src docs/contracts
rg -n "resolve_locked\(|resolve_in_tx\(" crates/agentdock-orchestrator
rg -n "fn task_create|taskCreate\(" src-tauri src
rg -n "DenyReason::" crates
```

Crate deps used: agentdock-core: serde, serde_json; agentdock-policy: agentdock-core; agentdock-store: agentdock-core, rusqlite; agentdock-orchestrator: agentdock-core, agentdock-policy, agentdock-store; src-tauri: agentdock-orchestrator, agentdock-core, serde, tauri

**Contract and core** (PR 1a, 1b, 1c)

- Modified: `docs/contracts/schema/agentdock.schema.json` (`ApprovalMode` `$defs`, the event list near line 700, `task.created`, the two new events, `approval.resolved.approval_mode`, the if/then near line 1482), `docs/contracts/validate_fixtures.py` (around lines 266–269 and 1174–1177; new M1–M6 and Q1), `docs/contracts/generate_fixtures.py`.
- New: `docs/contracts/fixtures/16-approval-modes.jsonl` and `docs/contracts/fixtures/16-approval-modes.expected.json`.
- Modified: `crates/agentdock-core/src/enums.rs` (`ApprovalMode`, event types near line 406), `crates/agentdock-core/src/payload/task.rs` (lines 57–72, 191–197), `crates/agentdock-core/src/payload/project.rs`, `crates/agentdock-core/src/payload/approval.rs` (lines 36–59, 122–136), the `EventBody` registration, `crates/agentdock-core/tests/payload_rules.rs`, `crates/agentdock-core/tests/fixtures_payload.rs`.

**Store** (PR 1a, 1b, 1c)

- New: `crates/agentdock-store/src/migrations/0007_approval_mode.sql` (takes the next free number when it merges).
- Modified: `crates/agentdock-store/src/projector/apply.rs` (`task_created` line 350 writes `approval_mode` and `approval_mode_source`; `project_registered`, lines 272–288, writes `approval_mode = 'auto'` so rebuilds do not leave NULL; two new apply functions, lines 648–657), `crates/agentdock-store/src/projector/lifecycle.rs` (lines 67–85, new event rules near line 403, M1–M6 and Q1 at lines 1490–1545), `crates/agentdock-store/src/projector/mod.rs` (`TaskRow`, lines 91–103), `crates/agentdock-store/src/projects.rs` (`ProjectRow`, lines 14–25; plus a new **Tx-level** read of the task mode and project tier, because `Store::policy_tier_for_task` (`projects.rs` 89) takes the store lock itself and must not be called inside `record()`'s tx), `crates/agentdock-store/tests/contract_mutations.rs` (e13 line 207, b3a line 229, `policy_answers_question` near line 2450), `crates/agentdock-store/tests/contract_fixtures.rs`, `crates/agentdock-store/tests/project_registry.rs`.

**Policy** (PR 2)

- New: `crates/agentdock-policy/src/mode.rs`.
- Modified: `crates/agentdock-policy/src/rules.rs` (`PathVerdict`, lines 117–137), `crates/agentdock-policy/src/path_scope.rs` (`DenyReason::is_scope_reason`, lines 141–156), `crates/agentdock-policy/src/lib.rs` (export).

**Orchestrator** (PR 3a, 3b)

- Modified: `crates/agentdock-orchestrator/src/approvals.rs` (`prepare` lines 1549–1687 computes only the base decision and `ModeInputs`; `handle_permission` lines 1899–1980; `record` lines 2276–2341 reads the mode in the tx and applies it; `resolve_locked` (`approvals.rs` 1983) and `resolve_in_tx` accept `FinalDecision`; new `set_mode`), `crates/agentdock-orchestrator/src/guarded.rs` (lines 584–606), the task creation service (`crates/agentdock-orchestrator/src/tasks/mod.rs` near line 563), `crates/agentdock-orchestrator/src/projects.rs` (project service), `crates/agentdock-orchestrator/tests/decide_call_sites.rs`, `crates/agentdock-orchestrator/tests/approvals_adversarial.rs`.
- New: `crates/agentdock-orchestrator/tests/approval_modes.rs`.

**Tauri and frontend** (PR 4, 5a, 5b)

- Modified: `src-tauri/src/commands/tasks.rs` (lines 364–380: `task_create` requires the mode plus `confirm_loosening`; new `task_set_approval_mode`), `src-tauri/src/commands/projects.rs` (new `project_set_approval_mode`).
- Modified (CONVENTIONS rule 8, three registrations): `src-tauri/build.rs`, `src-tauri/capabilities/default.json`, `src-tauri/src/lib.rs`, `src-tauri/tests/command_registration.rs`; `src/ipc/contract.ts`, `src/ipc/contract.test.ts` and the IPC fixtures under `src-tauri/tests/fixtures/ipc/`.
- Modified: `src/ipc/tasks.ts` (lines 22–30, 70), `src/ipc/projects.ts` (lines 15–22), `src/components/CreateTaskForm.tsx` (lines 197–243), `src/DesktopApp.tsx` (lines 318–324), `src/components/ProjectList.tsx` (lines 81–84), `src/i18n/messages.ts` (en and zh), `src/styles.css`, and the matching `*.test.tsx`.
- New: `src/components/ApprovalModeControl.tsx`, `src/components/ApprovalModeBanner.tsx`.
- PR 5b: #257's `src/components/PolicySettings.tsx` wording `approvals.scope.global` / `approvals.scope.outside` (`messages.ts` lines 413, 416, 1249, 1252); the TranscriptView render points (whether approval / task events are already rendered is unverified; check before PR 5b starts).

## 4. Public types and signatures

```rust
// agentdock-core/src/enums.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode { Ask, Auto, SkipConfirmations } // Ord = looseness

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalModeSource { Explicit, ProjectDefault }

// payload/task.rs
pub struct TaskCreatedPayload { // adds two fields to P2-2's struct
    // ...existing fields
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_mode: Option<ApprovalMode>,          // only for serde reading old events; None = old event = auto (D1)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_mode_source: Option<ApprovalModeSource>,
}
impl TaskCreatedPayload {
    pub fn new(/* existing parameters */, approval_mode: ApprovalMode, source: ApprovalModeSource) -> Self; // the only constructor for new code; the mode is required (adversarial review A2)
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
// approval.requested gains an optional supersedes_operation_id (D8; host_policy only)

// agentdock-policy/src/mode.rs
pub const BUILTIN_MODE_SKIP: &str = "builtin.mode.skip_confirmations";

pub struct ModeInputs {
    pub class: PolicyClass,
    pub question: bool,            // request_kind == Question (always false before P4-5a)
    pub question_shaped: bool,     // §5 Q-shape
    pub source: RequestSource,     // AcpPermission | HostPolicy (X2 applies only to AcpPermission)
    pub delivery_pr_required: bool,// X2 input; true when delivery is pr_required or cannot be read (fail closed; always true before P2-11 PR 4a)
    pub user_deny_rule: Option<String>, // id of a user-written Deny rule for the class, computed ignoring the path verdict (§5 decision chain)
    pub allow_once_offered: bool,  // judged on the options that were recorded (P4-7 A10)
    pub path_deny_scope_only: bool,// every deny reason is scope-type (the same field as PathVerdict.deny_scope_only)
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

/// tier in {3,4}: skip becomes auto; the caller passes Tier4 when the tier read failed (D3).
pub fn effective_mode(mode: ApprovalMode, tier: PolicyTier) -> ApprovalMode;

// agentdock-policy/src/path_scope.rs
impl DenyReason { pub fn is_scope_reason(&self) -> bool; } // no wildcard arm: OutsideRoots | ResolvesOutsideRoots | ParentEscapesRoot -> true

// agentdock-orchestrator/src/approvals.rs
pub enum SetModeError { NotFound, Terminal, StaleFrom { current: ApprovalMode }, SameMode, LooseningNotConfirmed, Store(..) }
impl ApprovalService {
    pub async fn set_mode(&self, task: &TaskId, expected_from: ApprovalMode, to: ApprovalMode,
                          confirm_loosening: bool) -> Result<SetModeOutcome, SetModeError>;
}
pub struct SetModeOutcome { pub mode_change_seq: i64, pub auto_resolved: u32, pub invalidated_grants: u32 }
```

```rust
// src-tauri commands (PR 4)
#[tauri::command] pub async fn task_create(.., project_id, adapter_id, objective,
    approval_mode: ApprovalMode, confirm_loosening: bool) -> Result<TaskId, IpcError>; // the mode is required; the return type stays TaskId as on main (src-tauri/src/commands/tasks.rs 364–369)
#[tauri::command] pub async fn task_set_approval_mode(.., task_id, expected_from: ApprovalMode,
    to: ApprovalMode, confirm_loosening: bool) -> Result<TaskView, IpcError>;
#[tauri::command] pub async fn project_set_approval_mode(.., project_id, expected_from: ApprovalMode,
    to: ApprovalMode, confirm_loosening: bool) -> Result<ProjectView, IpcError>;
// TaskView gains approval_mode, effective_approval_mode, approval_mode_capped_by_tier; ProjectView gains approval_mode
// Error codes: approval_mode_stale, approval_mode_same, approval_mode_loosening_not_confirmed, task_terminal
```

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
mode  = effective_mode(read_mode_in_tx(task) /* failure -> Ask */, tier /* failure -> Tier4 */)
final = apply_mode(base, mode, &inputs)                                                    // FinalDecision
Q5    = if final is Approve and !allow_once_offered -> AskUser                              // existing approvals.rs:1647–1658, moved inside apply_mode
```

- ACP path: `prepare` (outside the lock) computes only `base` and `ModeInputs`; `record()` (inside the lock, in the `BEGIN IMMEDIATE` tx) reads the mode and tier, applies `apply_mode`, and writes `approval.requested` in the same tx; anything other than `AskUser` then goes to `resolve_locked`.
- Guarded path: the outer `tighten(decide(..))` at `guarded.rs:584` applies `apply_mode` inside the tx in the same way, with `source = HostPolicy`; the tier and mode are read inside that tx too.
- `user_deny_rule`: on main `decide` returns `Deny{builtin.path_scope}` as soon as `paths.any_deny` is set (`rules.rs` 142–169), before it looks at the user's Deny rules, so the base alone cannot show whether the user also wrote a Deny rule. `prepare` therefore computes `user_deny_rule` separately, with a helper that evaluates the class and file against the rules while ignoring the path verdict (for example `decide(class, PathVerdict::default(), file)` read for `Deny`). `apply_mode` checks it before it may turn a scope-only path Deny into an approval.
- `resolve_locked(.., ActorKind::Policy, ..)` accepts only a `FinalDecision`; expiry and `builtin.no_allow_option` use named constructors.

### Decision table (`apply_mode`)

"Card" = `AskUser`; "approve" = `Approve` (rule id in parentheses); "deny" = `Deny`.

| Request | ask | auto | skip_confirmations |
| --- | --- | --- | --- |
| Question card (`question == true`) | card | card | **card** (policy never answers) |
| Q-shape: `question_shaped == true` (below) | card | per base | **card** (fail closed) |
| read_only / workspace_edit / command with a `ui.auto.*` rule and `auto_stands` | card | approve (original rule id) | approve (original rule id kept) |
| the same three classes without an Allow rule | card | card | approve (skip) |
| `AutoExclusions`: git, fetch, delete or move, `diff_not_allowed` (including a Codex patch whose input cannot be seen) | card | card | approve (skip) |
| `secret_read` exclusion | card | card | approve (skip) — **Owner decision 2026-12-18 (O2a)** |
| config_write, external_write, pr_write, git_push **from `source == HostPolicy`** (AgentDock's own push of the task branch) | card | card | approve (skip) |
| **X2 (coordinator decision)**: class git_push with `source == AcpPermission` and `delivery_pr_required` | card | card | **card** (not a refusal; the banner and ADR-0007 §4 say so) |
| **X1 (OQ-7)**: `default_branch_push` (host_policy, human-only) | card | card | **card** (policy never approves it; store M3 excludes it) |
| pr_merge, force_push, branch_delete, worktree_remove, destructive_command, unclassified (not `default_branch_push`; terminal-task cleanup is the next row) | card | card | approve (skip), store M3 allows it |
| `branch_delete` / `worktree_remove` cleanup approvals of a terminal task (D11) | card | card | **card** |
| path `any_ask` (for example an 8.3 short name) | card | card | approve (skip) |
| path Deny whose reasons are **all** scope-type (`OutsideRoots`, `ResolvesOutsideRoots`, `ParentEscapesRoot`) and `user_deny_rule` is `None` | deny | deny | **approve (skip)** (owner decision 2): writes and link escapes outside the worktree, also into other tasks' worktrees, are approved |
| the same scope-only path Deny and `user_deny_rule` is `Some` (the user also wrote a Deny rule for the class) | deny | deny | **deny** (O3 / D7; `deny_rule_id` reports the user rule) |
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
3. the ACP `kind` is `switch_mode` (plan confirmation, for example ExitPlanMode); whether it actually occurs is decided by S0.

S0 records both directions: a clarification question that the shape test misses (O5 then makes P4-5a come first), and an ordinary edit or execute request that the shape test wrongly catches (the shape rule is fixed before PR 3a merges; the PR 3a description lists the Claude Code and Codex option sets that were seen).

Mode `ask`: every `Approve` becomes `AskUser` (including `ui.auto.*`). Mode `auto`: identity (Q-shape does not change auto behaviour, so today's P4-7 results do not change; auto only approves the three whitelisted classes, and P4-7 already has a kind whitelist).

### Switching (`set_mode`, PR 3b)

1. Take `ApprovalService.lock` (`approvals.rs:656–658`) and open a `BEGIN IMMEDIATE` tx.
2. Read the projection: the task exists and is not terminal; `expected_from == current`, else `StaleFrom`; `to != current`, else `SameMode`; `to > current && !confirm_loosening` gives `LooseningNotConfirmed`.
3. Write `task.approval_mode_changed{from, to}` (actor user) and obtain `mode_change_seq`.
4. **Switching to skip** (`effective(to) == skip_confirmations`; a switch ask→auto, or one capped by tier 3 / 4 to an effective `auto`, approves nothing and pending cards stay pending): list every pending `approval.requested` of the task; **from the committed payload** (class, options, `request_kind`, path verdict summary, source) recompute `ModeInputs` and base, and apply `apply_mode(.., effective(to), ..)`; every result that is Approve is resolved in the same tx with `resolve_in_tx(Approved, Policy, rule, approval_mode=to, mode_change_seq)`. It does not depend on the in-memory `Live` (adversarial review C3). The recompute uses the committed payload **and the current `policy.json`** (user Deny rules, `ui.auto.*`), read in the same tx; it is not "payload only". A request whose payload is insufficient to recompute (for example no path verdict) stays pending.
   - For this PR 1b makes `approval.requested` record the minimum fields needed to recompute: `path_verdict: {any_deny, any_ask, deny_scope_only}`, `auto_exclusions`, `question_shaped`, `source`, `delivery_pr_required` (written only by the orchestrator; listed in §4 and in the PR 1b row). These are contract fields and belong to PR 1b.
5. **Tightening**: pending cards stay as they are; unused host grants (not yet Started) that the new mode would not approve are recorded `invalidated` in the same tx (actor orchestrator, the `unused_grant` path).
6. Only after commit is each agent answered one by one (`approvals.rs:1863–1878`); a host op's `wait_resolution` (`guarded.rs:533–557`) wakes by itself.
7. **Single writer** (adversarial review C2): `TaskApprovalModeChanged` is built only in `set_mode` in `approvals.rs`; a static test scans the whole workspace.
8. No generation bump, no turn cancel. A request that is queued in `PermissionRegistry` and not yet recorded (`crates/agentdock-acp/src/client/permissions.rs:5–9`) naturally uses the new mode when it becomes active.
9. A card the user is looking at that was handled in the meantime returns `NotPending` on click; the UI poll (every second) makes it disappear.

`project_set_approval_mode`: takes the same lock and tx, writes only `project.approval_mode_changed`, and touches no task or pending card (D2).

### Store rules (PR 1a, 1b, 1c)

| ID | Rule | Where |
| --- | --- | --- |
| Q1 | When `a.question` is set, `approved`, `denied` and `refusal denied` may be written only by user; policy may write only `expired`, orchestrator only `cancelled` | `lifecycle.rs` near 1510 (PR 1a) |
| M0 | `task.approval_mode_changed` / `project.approval_mode_changed`: actor user only; `from` equals the current projected value (a project that was registered or rebuilt reads `auto`, never NULL); `from != to`; the task is not terminal, the project is not removed | `lifecycle.rs` near 403 and 610–620 (PR 1b) |
| M1 | When the task mode is `ask` (or NULL / unparseable, which counts as `ask`), policy may not write `approved` | PR 1c |
| M2 | `policy_rule_id == builtin.mode.skip_confirmations` implies the task mode is `skip_confirmations` and the project tier is not 3 / 4; when `source == acp_permission`, the chosen option's **kind** (judged from the recorded options, not the agent-supplied `option_id`) must be `allow_once`; for `host_policy` (no `acp_outcome`) the scope must be `once`. Store-side `policy_tier` NULL reads as 2 (0006: before P2-10b every project is tier 2); an unreadable tier counts as "not skip" | PR 1c |
| M3 | The human-only refusal at `lifecycle.rs:1514–1530` becomes: refuse as before unless actor == policy **and** rule == skip **and** M2 holds; **P2-11 X1 (OQ-7): `default_branch_push` is never covered by this exception** | PR 1c |
| M4 | A policy `approved` / `denied` must carry `approval_mode`, equal to the projected mode at the time of application, **only** when the task's `approval_mode_source` is not NULL (its `task.created` carried the mode) **or** `policy_rule_id == builtin.mode.skip_confirmations` (the second case has no exemption). An old task (`approval_mode_source` NULL, read as `auto`, D1) may omit it, so alpha.0 / alpha.1 databases (policy `denied` with `builtin.path_scope`, `builtin.no_allow_option`, `builtin.reviewer_read_only`, and approvals from hand-written Allow rules) replay and rebuild unchanged | PR 1c |
| M5 | When `mode_change_seq` is present it must be a `task.approval_mode_changed` of the same task with `to == skip_confirmations` (consistent with D4 and step 4 of Switching: only a switch to skip batch-approves) | PR 1c |
| M6 | When the projected mode is NULL or unparseable, M1 treats it as `ask` and M2 / M3 treat it as "not skip" | PR 1c |

All rules read only the projection "at the time of application" (CONVENTIONS rule 7), so replay is deterministic.

### UI (PR 5a, 5b)

- **Create form**: `CreateTaskForm.tsx` gets a three-way field between the agent (206–220) and the objective (221–235) (`adapter-field` layout), defaulting to the project default; `approval_mode_source` depends on whether the user changed it. Choosing `skip_confirmations` opens a `ModalDialog` before submit, with "Cancel" as the default button. The `{n}` of `approvalMode.confirm.body` comes from the backend: `task_set_approval_mode` accepts `dry_run: true` and returns the number of pending cards that would be approved (the frontend never recomputes Q-shape).
- **Header**: next to `session-summary` at `DesktopApp.tsx:318–322` a persistent chip (reusing `.mode-pill`); a new `ApprovalModeControl` does the switching (`useTaskActionRunner`, `TaskActions.tsx:19–80`). It is independent of `TaskActions`, which returns `null` for terminal states (`:133`); in a terminal state the chip is still shown but cannot be switched. The chip's shape and text carry the mode, not only colour; the sidebar row's accessible name includes the mode.
- **Skip-mode banner**: at the top of `.session-content`, in the `preview-banner` style, `role="status"`, not dismissible. `ApprovalBanner` is not used (it appears only when a card exists and holds the only assertive region).
- **Tier cap**: when `approval_mode_capped_by_tier`, the chip shows `approvalMode.capped` next to it.
- **Project default** (PR 5b): a menu next to `policy_tier` in each row of `ProjectList.tsx:81–84`; not on #257's Approvals page (that page is global).
- **Timeline** (PR 5b): one row per mode switch; an approval with `policy_rule_id == builtin.mode.skip_confirmations` shows a compact row "Approved automatically (Skip confirmations): {title}"; a supersede retry is marked "retry".
- **Policy-not-enforced note (PR 5a; `states-and-indicators.md` §9, UX-76):** the indications (chip, persistent note, sidebar glyph and the rest of rule 3) show in all three modes. When the AgentDock mode is `skip_confirmations`, the note's sentence "AgentDock still asks before the operations it performs itself" is replaced by the skip wording ("AgentDock approves the operations it performs itself on your behalf and records each one"). A Vitest covers: agent in bypass plus skip shows the replaced sentence and still shows the chip; agent in bypass plus ask or auto keeps the original sentence.
- The text is distinguished from `SessionConfigBadge` (the mode the agent itself reports): always written "AgentDock approval mode".
- The mode lives only in the store projection; the frontend writes no local settings (adversarial review A4).

Copy drafts (these are product strings, so the zh-TW column stays in Chinese; adjusted by the O1–O5 answers above; the banner now also names the refused secret-file reads of O2b):

| key | zh-TW | en-US |
| --- | --- | --- |
| `approvalMode.label` | AgentDock 核准模式（不是 agent 的權限模式） | AgentDock approval mode (not the agent's permission mode) |
| `approvalMode.ask` | 每次詢問 | Ask every time |
| `approvalMode.auto` | 自動（依類別） | Auto (by category) |
| `approvalMode.skip` | 略過確認 | Skip confirmations |
| `approvalMode.desc.ask` | 每個權限請求都等你決定。 | Every permission request waits for you. |
| `approvalMode.desc.auto` | 依「設定 → 核准」開啟的類別自動核准；推送、刪除、強制推送等其餘請求仍會詢問。 | Approves the categories turned on in Settings → Approvals; push, delete, force push and everything else still asks. |
| `approvalMode.desc.skip` | AgentDock 會自動核准這個任務的權限請求，包含強制推送、刪除分支、merge，並逐筆記在事件紀錄。 | AgentDock approves this task's permission requests, including force push, branch deletion and merge, and records each one. |
| `approvalMode.banner.skip` | 略過確認已開啟。仍會停下來問你：看起來像選擇題的請求、只提供「一律允許」的請求。仍會直接拒絕：刪除專案根目錄、網路路徑等格式不安全的路徑、你自己寫的拒絕規則。agent 透過 AgentDock 檔案介面寫檔仍限 worktree 內、讀取疑似機密檔仍會被拒；commit 或 push 含疑似機密檔仍會被擋。agent 自己發出的讀檔請求（包含 .env、金鑰）會自動核准。推送到預設分支永遠要你核准；agent 自己執行 git push 而專案要求走 PR 時，也會停下來問你。agent 自己執行的程式本來就不經 AgentDock 攔截。 | Skip confirmations is on. Still asks you: requests that look like a choice, and requests that only offer "always allow". Still refused: deleting the project root, network and other unsafe path forms, and your own deny rules. Writes through AgentDock's file interface stay inside the worktree and reads of likely secret files through it are still refused; commits or pushes with likely secrets are still blocked. File reads the agent requests itself (including .env and keys) are approved automatically. Pushing to the default branch always needs your approval; when the agent runs `git push` itself in a project that requires a pull request, it also stops and asks you. What the agent runs on its own was never intercepted by AgentDock. |
| `approvalMode.noQuestions` | 這個 agent 尚未支援提問卡；需求不明確時，它會直接在對話中問你，或以選擇題請求的形式停下來。 | This agent has no question cards yet; when unsure it asks in the conversation or stops on a choice-style request. |
| `approvalMode.confirm.title` | 切換為「略過確認」？ | Switch to "Skip confirmations"? |
| `approvalMode.confirm.body` | 之後的權限請求，以及目前 {n} 張待核准卡，會自動核准，效果可能無法復原。可隨時切回。 | Future requests and the {n} pending cards will be approved automatically; their effects may not be reversible. You can switch back at any time. |
| `approvalMode.tightened` | 已切換為「{mode}」。已核准的動作不會撤回。 | Switched to "{mode}". Actions already approved are not undone. |
| `approvalMode.capped` | 此專案為 Tier {tier}，略過確認不適用，依「自動」處理。 | This project is Tier {tier}; Skip confirmations does not apply and Auto is used. |
| `approvalMode.changed` | 核准模式已從「{from}」改為「{to}」 | Approval mode changed from "{from}" to "{to}" |
| `approvalMode.autoApproved` | 已自動核准（略過確認）：{title} | Approved automatically (Skip confirmations): {title} |

Forbidden wording: "全部存取", "full access", "bypass". #257's `approvals.scope.global` becomes "這些開關套用到所有專案的『自動』模式", and `approvals.scope.outside` gets a note "略過確認模式另有規則，見任務標頭".

## 6. Tests to write first

### PR 1a

- `policy_approves_question_ui_auto`, `policy_approves_question_skip`, `policy_denies_question`, `policy_refusal_denied_question` are all refused (precondition: the same question answered by user as `answered` is accepted; the same-shaped non-question read_only approved by policy is accepted).
- The same set of mutations in `validate_fixtures.py`.
- The existing `policy_answers_question` (`contract_mutations.rs:2450`) is still refused.

### PR 1b

- An old `task.created` (no field) replays as `auto`; fixtures 01–15 stay green. Fixtures 01–15 contain no policy `approved` / `denied`, so that alone would pass vacuously. The new regression fixture **17** is an old-format stream with a `project.registered` followed by `project.approval_mode_changed{from: auto}`, a policy `denied` (`builtin.path_scope`) and a policy `approved` from a hand-written Allow rule (neither with `approval_mode`); `rebuild_matches_append_for_every_fixture` must pass for it (precondition: the fixture really contains those events).
- `project_registered_projects_auto_after_rebuild`.
- Fixture 16 replays to the expected mode sequence.
- Negative: orchestrator writes `task.approval_mode_changed`; `from` not equal to the current value; `from == to`; changing the mode of a terminal task; changing the default of a removed project: all refused (precondition: the same event by user with the right `from` is accepted).
- `migration_0007_on_populated_db`: existing rows are backfilled to `auto`; writing an illegal value is refused by CHECK.
- Round trip (adversarial review A2): each of the three values goes payload → apply → `TaskRow` and reads back equal. Mutation: delete the apply line that writes the column → fails (no DEFAULT, so the read-back is NULL ≠ expected).

### PR 1c (paired tests, adversarial review E1)

- Old fixture 14 (`seq 59`, policy `approved` without `approval_mode`) still replays; a new task's policy `approved` without `approval_mode` is refused; `builtin.mode.skip_confirmations` without `approval_mode` is refused even on an old task (M4).
- `host_policy` `pr_merge` (e13): `approved{policy, skip}` after `mode_changed→skip` accepted, the same in `auto` refused (M2 uses scope `once`, not `acp_outcome`).
- `mode_change_seq` on an ask→auto switch is refused (M5).

The same human-only (force_push) `approved{policy, builtin.mode.skip_confirmations, approval_mode: skip, option allow_once}`:

- preceded by `mode_changed→skip`: accepted
- not preceded (auto): refused (corresponds to e13 / b3a)
- preceded by skip but the project is tier 3: refused
- chooses `allow_always`: refused
- the `approval_mode` field disagrees with the projection: refused
- in ask mode policy `approved` with `ui.auto.read_only`: refused (M1)
- insertion-order fixture (adversarial review C7): inserting `mode_changed` between `requested` and `resolved`, rebuilt from scratch, accepts and refuses exactly the same set as step-by-step application.

### PR 2

- A table test covers every row of the §5 decision table.
- Property test (13 classes × 3 base kinds × 3 modes × `ModeInputs` combinations): **for a request that is not a question and not Q-shaped, skip is never stricter than auto** (strictness Deny > AskUser > Approve; X1, X2, D11, `user_deny_rule` and structural denials apply to both modes, so they do not break it); ask never Approves; auto output == base (except Q5); skip never returns AskUser when the request is not a question, not Q-shape, has allow_once, and base is not a structural / hand-written / reviewer / no-allow Deny; a question is AskUser in every mode; structural Deny is Deny in every mode; Approve in any mode needs `allow_once_offered`.
- `apply_mode` level pair: `user_deny_rule: Some` turns the scope-only Deny row into deny in all three modes (precondition: `None` approves in skip).
- Mixed reasons (adversarial review E2): OutsideRoots + DeleteRoot, OutsideRoots + UNC, rename with source inside and target outside, a second path `RootMissing`: `deny_scope_only` is correct.
- `is_scope_reason` enumerates every `DenyReason`.
- `effective_mode`: tier 3 / 4 cap, tier 2 unchanged.
- The existing `auto_approvable_is_exactly_three`, `tighten_never_loosens`, `exclude_from_auto_table` are not changed and pass.

### PR 3a (adversarial)

- `mode_read_error_is_ask`, `mode_null_is_ask`, `mode_garbage_is_ask` (precondition: the same request is approved under auto + `ui.auto.command`).
- `prepare_then_switch_uses_new_mode`: switching to skip after prepare finishes and before record is recorded as a skip approval; the opposite direction shows a card.
- `skip_force_push_writes_policy_mode_event`: `approval.resolved{actor policy, builtin.mode.skip_confirmations, approval_mode skip}`, commit before answer.
- `skip_choice_shaped_asks`: an unclassified request `[allow_once, allow_once, reject_once]` shows a card in skip (precondition: a single allow_once of the same class is auto-approved).
- `skip_standard_options_approves`: the options of fixture `01-happy-path-pr.jsonl` line 12, `[allow_once, allow_always, reject_once]` (precondition: assert that these options were recorded on `approval.requested`), are approved in skip; paired with `skip_choice_shaped_asks`.
- `skip_scope_deny_with_user_deny_rule_denies`: a `{class: workspace_edit, decision: deny}` rule plus an OutsideRoots path is denied in skip (precondition: the same request without that rule is approved in skip).
- `skip_agent_git_push_pr_required_asks` (X2): an `acp_permission` `git push` with `delivery_pr_required` shows a card in skip; `skip_host_task_branch_push_approves` (the `host_policy` push of the task branch in the same setup is approved); `delivery_pr_required_defaults_true_when_unreadable` (Legacy, unreadable, and before P2-11).
- `skip_default_branch_push_asks` (X1).
- `skip_allow_always_only_asks` (O4 = A).
- `skip_scope_deny_approves`, `skip_delete_root_denies`, `skip_hand_deny_rule_denies`, `skip_reviewer_write_denies`.
- `skip_never_sends_set_mode`: skip never calls `session/set_mode`; `forbidden_modes_are_refused_even_when_offered` still passes.
- `skip_host_push_requires_checks`: Start does not happen when checks have not passed (precondition: with checks passed the same flow Starts, and `approval.resolved{policy, builtin.mode.skip_confirmations}` has been written in both runs).
- `commit_all_secret_refusal_unchanged_in_skip` and `range_sensitive_files_unchanged_in_skip` (O1 = keep).
- `client_fs_secret_and_scope_refusals_unchanged_in_skip` (O2b = keep).
- `skip_secret_read_card_approves` (O2a).
- `tier3_skip_capped_to_auto`.
- Compile-time negative fixture (trybuild or a static scan, adversarial review E3): calling `resolve_locked(.., Policy, ..)` with a bare `PolicyDecision` does not compile; `decide_call_sites.rs` gains "both call sites' Policy resolve go through `apply_mode`".

### PR 3b (adversarial)

- Switch ask→auto with a pending card: nothing is approved, the card stays pending and `set_mode` succeeds.
- Switch to skip: the mode event and the pending resolves are in the same tx; after an injected tx failure neither exists (precondition: at least one pending card existed before the switch, and the seq order is asserted).
- When switching to skip, Q-shape / question / allow_always-only pending cards stay pending.
- Recompute reads only committed payloads: the switch result is the same after clearing `Live`.
- A switch concurrent with a user click, expiry or cancel: only one side wins, the others get `NotPending`.
- Two parallel `set_mode`: one succeeds, the other `StaleFrom`.
- After tightening, unused skip grants and `ui.auto.*` grants are `invalidated` (precondition: the grant existed before tightening).
- Restart: the mode survives, pending cards are invalidated.
- `LooseningNotConfirmed` (precondition: the same call with true succeeds); tightening needs no flag.
- Single-writer static test.

### PR 4

- `task_create` without a mode fails to deserialize; mode > ask without `confirm_loosening` is refused; `project_set_approval_mode(skip)` without the flag is refused (adversarial review A3).
- IPC fixture and `command_registration`.
- Round trip: IPC `ask` → event → TaskRow → `apply_mode`, with `ui.auto.command` still showing a card (A2).

### PR 5a / 5b (Vitest)

- The chip shows in all three modes and a terminal state cannot be switched; in skip the banner appears and has no close button; ask / auto have no banner.
- The dialog for switching to skip has default focus on "Cancel"; after cancel no IPC is sent.
- en / zh keys are consistent (typecheck); no forbidden wording.
- The frontend writes no local mode setting.
- PR 5b: the project default menu, both new timeline rows, the #257 wording.

### Invariants that block merge

| ID | Invariant | Test and precondition assertion | Mutation that must fail a test |
| --- | --- | --- | --- |
| M-1 | A mode read failure, NULL or unparseable value is always `ask` | the three tests of PR 3a (precondition: approved under auto) | `unwrap_or_default()` or `serde(default)` returning `Auto` |
| M-2 | A new event's mode is required; an apply that forgets it is caught | round-trip tests (PR 1b, PR 4) | delete the apply line that writes the column; change the migration back to `DEFAULT 'auto'` |
| M-3 | Skip mode is the only path for policy to approve a human-only kind, and only when the projection is skip, tier <= 2 and `allow_once` is chosen | PR 1c paired tests | make the M3 mode check always true; always false (a test fails in each direction) |
| M-4 | Policy never closes a question card (approved / denied / refusal denied / answered) | the four mutations of PR 1a | delete Q1; check only the skip rule id |
| M-5 | In skip, a choice-shaped request always shows a card | `skip_choice_shaped_asks` (precondition: a single allow_once is auto-approved) | `question_shaped` always false |
| M-6 | The mode is read inside the `record()` tx | `prepare_then_switch_uses_new_mode` | read the mode in `prepare` |
| M-7 | Loosening needs backend confirmation (three IPCs) | PR 3b / PR 4 negative tests (precondition: success with the flag) | check only in the frontend |
| M-8 | A switch and its batch resolves are atomic; recompute reads only committed payloads | injected tx failure test; clear-`Live` test | split into two txs; take inputs from `Live` |
| M-9 | The mode events have a single writer | static scan + parallel `set_mode` | add a second writer in `TaskService` |
| M-10 | Structural path Deny is unchanged in every mode; `deny_scope_only` uses all, not any | PR 2 mixed-reason tests | `all` to `any`; add a wildcard to `is_scope_reason` |
| M-16 | A user-written Deny rule is never turned into an approval by the scope-only path Deny exception | `skip_scope_deny_with_user_deny_rule_denies` (precondition: approved without the rule) | `apply_mode` looks only at `deny_rule_id` / the base Deny reason; ignore `user_deny_rule` |
| M-17 | An agent's own `git_push` with `delivery_pr_required` is a card in skip, AgentDock's task-branch push is not; the input fails closed to true | PR 3a X2 pair and the default-true test | ignore `source`; default `delivery_pr_required` to false on read errors |
| M-11 | Only `allow_once` is chosen | `skip_allow_always_only_asks`; store rule M2 | move Q5 out of the skip branch |
| M-12 | The agent never enters its native skip mode | `skip_never_sends_set_mode`, the existing forbidden-modes test | send `bypassPermissions` in skip |
| M-13 | Persist before answering the agent | the existing `policy_decision_persists_before_answer` (`crates/agentdock-orchestrator/tests/approvals_adversarial.rs` 2419) extended to skip | move answer before commit |
| M-14 | The existing P4-7 invariants A1–A16 are unaffected | all P4-7 tests pass unchanged | edit `AUTO_APPROVABLE` / `tighten` / `exclude_from_auto` |
| M-15 | AgentDock's own secret-file and fs-scope checks are unchanged in skip (O1, O2b) | the three unchanged-in-skip tests of PR 3a | relax `commit_all`, `range_sensitive_files`, `SecretPath` or `WorkspaceScope` when the mode is skip |

## 7. Acceptance commands and expected results

On the owner's Windows machine the Rust build uses `CARGO_TARGET_DIR=D:\cargo-target\agentdock`; Linux uses the default.

```bash
python -B -I docs/contracts/validate_fixtures.py                       # PR 1a/1b/1c: 0 failures, including the new mutations
cargo test -p agentdock-core
cargo test -p agentdock-store --test contract_mutations --test contract_fixtures --test project_registry
cargo test -p agentdock-policy                                         # PR 2
cargo test -p agentdock-orchestrator --test approval_modes --test approvals_adversarial --test decide_call_sites
cargo test -p agentdock-orchestrator --test guarded_operations --test publish_push --test task_flow
cargo test -p agentdock-desktop --test command_registration            # PR 4
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
npm run typecheck && npm test && npm run build                         # PR 4, 5a, 5b
python -B -I docs/tasks/lint_packets.py                                 # 0 violations
```

Re-run the §3 searches on the current main before each PR. The PR 3a description must attach the S0 measurement record (adapter, version, the `request_permission` options captured). Before PR 5b merges, attach one manual run on a real machine: Claude Code and Codex each run one task in skip mode; export the events and confirm every permission request has an `approval.resolved{policy, approval_mode}`, and that after switching back to ask the next request shows a card.

## 8. Spec references and porting sources

- Owner requirement and decisions 1–4 (2026-12-18, conversation record, not in the repo; summarized in §1) and the owner answers O1–O7 (2026-12-18, "全部照建議").
- The 2026-12-18 inventories (policy / orchestrator / docs / ui), design A, design B and the adversarial review (not in the repo; this packet takes B as the body, grafts A's tier cap, contract split and non-merged tx, and handles the review's blocking items).
- ADR-0002 APR-1, APR-9, APR-10, APR-11, PRL-1, PRL-4; ADR-0003 line 69, line 98, open question 7; ADR-0006 line 135 G6; ADR-0007 (this PR).
- P4-3 §5, P4-5 line 14, lines 19–20, line 26, P4-6 line 182, P4-7 §1, Q1–Q12, A1–A16, P7-2 lines 16 and 130, P3-10 line 123.
- `docs/contracts/checkpoint-and-replay.md` lines 79–104, `docs/contracts/acp-capabilities.md` lines 95 and 104.
- Code (`ec321a4`): `rules.rs:33–54,104–168,176–237,477`; `tier.rs:80–107,166`; `classify.rs:334–364,455–503`; `path_scope.rs:141–156`; `approvals.rs:77,639–658,1250–1398,1433–1687,1863–1980,2276–2341`; `guarded.rs:526,533–557,584–606`; `lifecycle.rs:67–85,403,610–620,1403–1424,1490–1545`; `crates/agentdock-acp/src/client/permissions.rs:5–9`; `adapters.rs:116–124`; `AgentDockApproval.tla:86,208–242`.
- No porting source.

## 9. Dependencies

None added. If `trybuild` is used for the compile-time negative fixture it **needs audit**; the alternative is a static scan test (no new dependency), chosen by the implementer and explained in the PR 3a description.

## 10. Model tier (honest)

PR 1a, 1b, 1c, 2, 3a, 3b: strong model to implement and strong model to review (contract, store invariants, fail closed, races, atomicity). PR 0: strong model writes, owner approved. PR 4, 5a, 5b: standard model to implement and strong model to review (backend confirmation flag, honesty of the wording).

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

- [ ] ADR-0007 is merged; the answers to O1–O7 are written in the ADR and this packet and the behaviour matches the wording.
- [ ] `AUTO_APPROVABLE`, `requires_user`, `tighten`, `exclude_from_auto` and `FORBIDDEN_PERMISSION_MODES` are not modified.
- [ ] Every mode read point fails closed to `ask` and has a negative test.
- [ ] Both directions of the store M3 paired test exist, each with mutation evidence.
- [ ] Q1 (policy never closes a question card) and Q-shape both have tests whose preconditions are asserted.
- [ ] The mode is read inside the `record()` tx; `set_mode` is the only writer; the batch resolve recomputes from committed payloads.
- [ ] All three IPCs check `confirm_loosening` in the backend.
- [ ] Every automatic approval is `actor: policy` + `builtin.mode.skip_confirmations` + `approval_mode` and chooses only `allow_once`.
- [ ] `commit_all`, `SensitiveFilesInRange`, the client fs scope and `SecretPath` behave as before (O1, O2b); `secret_read` is approved in skip (O2a); an `allow_always`-only request shows a card (O4).
- [ ] The wording contains no forbidden term and states only protections that hold; en and zh are complete.
- [ ] The chip is persistent, the skip banner cannot be dismissed, the confirmation defaults to "Cancel".
- [ ] The S0 record is attached to PR 3a; the PR 5b description has the real-machine event export.
- [ ] X1 and X2 from P2-11 are reflected in `apply_mode`, M3 and the decision table; X2 is marked as a coordinator decision pending owner confirmation, not as owner-approved.
- [ ] Each PR is at most about 400 lines; the §3 searches were re-run on the current main.
