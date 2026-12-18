# ADR-0007: Approval modes — ask, auto and skip confirmations, decided by the AgentDock backend

Date: 2026-12-18
Status: Accepted by the owner on 2026-12-18 ("全部照建議", Owner decision 2026-12-18); takes effect when the PR that adds it is merged. Nothing here is implemented: the work is the ten PRs of [P4-8](../tasks/P4-8-approval-modes.md), scheduled for `v0.1.0-alpha.2`. Until those PRs merge, the code and the contracts behave as described in ADR-0002 and ADR-0003.

**What the owner decided and what the coordinator decided.** The owner's own decisions are the requirement and its decisions 1 to 4 (P4-8 §1), the answers O1 to O7, and OQ-7 (`default_branch_push` is human-only in every mode, X1). The following are **coordinator decisions that the owner can overturn** (P4-8 D1 to D11 and X2): D1 old data reads as `auto`; D2 a project default affects only later tasks; D3 tier 3 and 4 cap the mode at `auto`; D4 a switch to skip approves pending cards in the same transaction; D5 tightening invalidates unused grants; D8 a superseded retry is approved too; D9 loosening needs a backend confirmation flag; D10 `pr_merge` is approved in skip (alpha has no merge); D11 terminal-task cleanup approvals still show a card; and X2 (an agent's own `git push` in a `pr_required` project shows a card in skip mode instead of being approved; open question 43 in `docs/tasks/README.md`). The Q-shape rule of §4 is also a coordinator design. Overturning one of them changes that point and its packet rows, not the owner's decisions.
Related: [ADR-0002](0002-source-reuse.md) (APR-1, APR-10, APR-11, PRL-1, PRL-4), [ADR-0003](0003-task-session-event-contracts.md) (§6, open question 7), [ADR-0006](0006-session-tool-toggles-and-knowledge-sources.md), task packets [P4-8](../tasks/P4-8-approval-modes.md), [P4-7](../tasks/P4-7-policy-auto-approve-settings.md), [P4-5](../tasks/P4-5-permission-options-and-denial-limit.md), [P4-6](../tasks/P4-6-acp-client-fs.md), [`checkpoint-and-replay.md`](../contracts/checkpoint-and-replay.md), [`acp-capabilities.md`](../contracts/acp-capabilities.md)

> This ADR records a decision and the rules it adds. It changes no code, schema or contract file; the contract and code changes are in the P4-8 PRs.

## Context

- On 2026-12-18 the owner asked for permissions that work like Claude Code's: the user can choose "automatic" or "skip confirmations" and have the whole task run without being asked (verbatim in the P4-8 packet, §1).
- Before this ADR AgentDock had one approval behaviour: ADR-0002 APR-1 says an extension may tighten but never approve, APR-10 fixes a default "ask" set, PRL-1 and the PRD say a merge needs a human, and ADR-0003 §6 makes `pr_merge`, `branch_delete`, `worktree_remove`, `destructive_command` (and force push) approvable only by the user. P4-7 added three auto-approve switches (`read_only`, `workspace_edit`, `command`) inside those limits and listed "no skip-confirmations switch" as a non-goal.
- The owner's wish cannot be met inside those rules, so those rules have to change on purpose, in one place, instead of through scattered exceptions.

## Decision

### 1. Three approval modes, owned by AgentDock

`ApprovalMode` has three values, from strict to loose: `ask` < `auto` < `skip_confirmations`.

- `ask`: every permission request waits for the user (an auto-approve rule never approves).
- `auto`: today's P4-7 behaviour, unchanged: the three switched-on categories are approved, everything else asks.
- `skip_confirmations`: the AgentDock backend approves every permission request on the user's behalf, except the cases of §4 and §5, and records each one.

The mode is task state. A project has a default (`project.approval_mode_changed`); a task takes a mode at creation (`task.created.approval_mode`); the user can change it while the task runs (`task.approval_mode_changed`). All three events can be written only by actor `user`. The default for a project that never chose is `auto`; a value that cannot be read is `ask`. A change to the project default affects only tasks created afterwards.

### 2. The agent stays in its normal mode

Skip confirmations is AgentDock's decision, not the agent's. AgentDock does not call `session/set_mode` to put the agent into `bypassPermissions` or full-auto, and `FORBIDDEN_PERMISSION_MODES` is not shortened (APR-11). The agent keeps asking; AgentDock answers. This keeps every request visible in the event log and the user's "switch back at any time" real.

### 3. Every automatic approval is recorded, by `policy`

Each request still writes `approval.requested` first. The automatic answer is `approval.resolved{actor: policy, policy_rule_id: builtin.mode.skip_confirmations, approval_mode: skip_confirmations}`, committed before the agent is answered, choosing only `allow_once` (never `allow_always`, which would leave a permanent grant in the agent). Actor `user` is never used for an automatic approval, and no new `ActorKind` is added. When a switch to skip confirmations happens, the task's pending approvable cards are approved in the same transaction as the mode event (`mode_change_seq` links them).

### 4. What skip confirmations still shows or refuses

These stay in skip mode (final answers to the packet's open questions, Owner decision 2026-12-18):

- **Question cards are never answered by policy.** A request that is a question stays a card in every mode. Because nothing on main produces question cards yet (P4-5a is not built), a request whose recorded options look like a choice also stays a card (fail closed): two or more `allow_once` options, or the same allow kind twice, or the store's question shape, or an ACP `switch_mode` kind. The standard permission shape `[allow_once, allow_always, reject_once]` is **not** a choice: it is approved in skip mode. Owner decision O5: this transition is accepted; if the S0 measurement finds a clarification question that the shape test misses, P4-5a is built before skip mode ships. The store gains the rule that policy cannot close a question card with `approved` or `denied`.
- **A request that offers only `allow_always`** still shows a card (O4).
- **Structural path denials** (`DeleteRoot`, UNC, alternate data streams, NUL bytes, device paths, reserved device names, too-long paths, trailing dot or space, non-absolute paths, a missing root), **the user's own hand-written Deny rules**, and **the reviewer read-only denial** stay denied (O3).
- **AgentDock's own protections are unchanged** (O1, O2b): refusing a commit that contains likely secret files, the pre-push `SensitiveFilesInRange` check, and the ACP client-fs refusals `WorkspaceScope` and `SecretPath` still apply, because they are not approval cards. The UI copy says so.
- A **`secret_read` card** is approved in skip mode (O2a); it is a card, and the owner chose "everything". So the agent's own file-read requests, including `.env` and keys, are approved; only the reads that go through AgentDock's own file interface (`SecretPath`) are still refused.
- **Two cases that are not questions still show a card in skip mode:** `default_branch_push` is never approved by policy (X1, OQ-7), and a `git push` command that the agent runs itself (source `acp_permission`) when the project's effective delivery is `pr_required` (X2, a coordinator decision pending owner confirmation; fail closed: a Legacy task, an unreadable workflow and every project before P2-11 PR 4a count as `pr_required`). AgentDock's own push of the task branch to open a PR is not affected and is approved. Force push and the other classes are not covered by X2.
- **A user's own Deny rule stays denied even when the request is also a scope-only path denial**: the backend computes the user rule separately from the path verdict (`user_deny_rule`), because the policy engine returns the path denial first.
- **Terminal-task cleanup** (`branch_delete`, `worktree_remove` after a task ended) always shows a card (D11), since a finished task can no longer switch back.
- The checks that bind a host operation do not change: head and fingerprint binding, consumption at `operation.started`, checks must have passed before a push, an operation with an unknown result is never reconciled automatically, nothing is replayed after a crash, and pending approvals are invalidated by crash recovery, never approved after a restart.
- Programs the agent runs inside its own process were never intercepted by AgentDock, in any mode; the UI says so.

**What skip mode approves** (stated here so that nobody reads only the list above): per request and recorded, AgentDock approves writes outside the worktree and link escapes (junction or symbolic link), including into other tasks' worktrees, when they arrive as agent tool permission requests (scope-only path denials and path `Ask`); force push and branch deletion that the agent requests; merge of a PR (D10; alpha implements no merge); and `secret_read`. This is the owner's decision 2 ("no exception"). Guarantees written for `ask` / `auto` (P5-5 D "link escapes are never auto-approved", the alpha table row, G7 "no cross-task access", PRD line 106, UX-76 and `states-and-indicators.md` §9) carry a note that they hold in those two modes.

### 5. Tier and loosening rules

- A project of tier 3 or 4 caps the effective mode at `auto`; a tier read error counts as tier 4. A tier still only tightens.
- Loosening (a looser mode at task creation, when changing the project default, or while a task runs) needs a confirmation flag that the **backend** checks; the UI also shows a dialog with Cancel as the default button for `skip_confirmations`. Tightening needs no confirmation and invalidates unused host grants that the new mode would not approve; already-resolved requests are not withdrawn.
- The mode is read inside the same transaction that records the request, so a switch between preparing and recording a request is honoured. A single function in the orchestrator writes the mode-change event.

### 6. Store rules (the contract change)

The store accepts a policy `approved` for a human-only kind or class only when all of these hold: the task's projected mode is `skip_confirmations`; the project tier is not 3 or 4; the rule id is `builtin.mode.skip_confirmations`; for an ACP request the chosen option's kind is `allow_once` (for a host-policy operation, which has no ACP outcome, the scope is `once`); the `approval_mode` field equals the projected mode; and the kind is not `default_branch_push`. Policy may not approve when the task's mode is `ask`. `approval_mode` is required on a policy decision when the task was created with a mode, or when the rule id is the skip rule; tasks created before this ADR (read as `auto`) may omit it, so existing databases replay and rebuild unchanged. A projected mode that is NULL or unparseable counts as "not skip". These rules read only the projection at the time of application, so replay stays deterministic. The exact rule table (Q1, M0–M6) is in P4-8 §5.

## What this ADR supersedes (annotations, nothing is deleted)

- **ADR-0002 APR-1** ("an extension may tighten but never approve"): now true for extensions only; the AgentDock backend may approve under the rules above.
- **ADR-0002 APR-10** (the default ask set): applies to `ask` and `auto` modes; in `skip_confirmations` the listed categories are approved except for §4.
- **ADR-0002 PRL-1** and PRD lines 38, 58 and 99 ("do not auto-merge", "no automatic push", "autonomous merge to default branches"): a merge or push needs a human **by default**; in skip mode AgentDock can merge a PR to the default branch without a per-request confirmation, recorded per request (alpha has no merge). Pushing straight to the default branch is not covered: it stays human-approved in every mode (X1). A merge still has to be started by a person or flow and keeps its evidence checks. APR-11 and PRL-4 (tightening applies immediately, relaxing needs confirmation) still hold and are applied to the mode.
- **ADR-0003 §6** and the user-only table: "user only" means user-only in `ask` and `auto` modes; skip mode is the only path for policy. Open question 7 (which host-policy approvals a policy rule may grant without a human) is closed by this ADR.
- **`docs/ux/states-and-indicators.md` §9** (lines 145, 176, 183) and UX-76: the sentence "AgentDock still asks before the operations it performs itself" holds in `ask` and `auto`; in skip mode the screen says AgentDock approves them on the user's behalf and records each one (UX-96).
- **P5-5 D, README alpha table row 9, G7 and PRD line 106**: link-escape and cross-task guarantees hold in `ask` and `auto`; skip mode follows this ADR (approves scope-only denials), structural denials still refuse.
- **P4-7** non-goal "no skip-confirmations switch": the three modes come from P4-8; P4-7 itself still has no bypass switch and its code invariants are unchanged.
- **CONVENTIONS §6 item 8** ("no automatic merge ... these are single operations a user explicitly approves"): in skip mode the explicit approval is given in advance by the mode; the per-operation record remains.
- **G5 and G7 of issue #51**: G5 is verified in `ask` and `auto` modes, and in skip mode by the recorded `approval.resolved{actor: policy, approval_mode}` per request; G7 lists P4-8.

## Guarantees and limits

| Claim the UI may make | Mechanism | What it does not cover |
| --- | --- | --- |
| The current mode is always shown, and every switch is in the event log | Store projection; `task.approval_mode_changed`; a persistent chip | The `ui.auto.*` switches have no event, so an `auto` approval cannot reconstruct their state |
| In skip mode every permission request is answered by AgentDock and recorded | `approval.resolved{policy, builtin.mode.skip_confirmations, approval_mode}` committed before the answer | Requests that never reach AgentDock (the agent's own tools and child processes) |
| The agent is not put into its own bypass mode | `FORBIDDEN_PERMISSION_MODES`; no `session/set_mode` in skip | An agent whose native mode the user sets in the agent itself |
| Questions, choice-shaped requests (not the standard `[allow_once, allow_always, reject_once]` shape), `allow_always`-only requests, `default_branch_push` (X1) and an agent's own `git push` in a `pr_required` project (X2) still wait for the user | Store rule (policy cannot close a question card), Q-shape, Q5 | An agent that asks in plain conversation text (it simply stops in the transcript) |
| Unsafe path forms, the user's own Deny rules (also when the request is a scope-only path denial) and reviewer read-only are still refused | Structural path `Deny` and policy rules before the mode layer | Nothing else |
| Skip mode approves writes and link escapes outside the worktree (also into other tasks' worktrees), force push, branch deletion, merge and `secret_read` requested by the agent, each recorded | `approval.resolved{policy, builtin.mode.skip_confirmations, approval_mode}` | Structural path denials and the rows above |
| Commits and pushes with likely secrets, and client-fs writes outside the worktree or reads of secret paths, are still refused | `commit_all`, `SensitiveFilesInRange`, `WorkspaceScope`, `SecretPath` (O1, O2b) | Files the agent reads or writes with its own tools |

## Alternatives considered

1. **Let the agent run in its own bypass mode.** Rejected: AgentDock would see no request, the log would be empty, and "switch back" would depend on the agent's session.
2. **A new `ActorKind::Mode` for automatic approvals.** Rejected: it touches every actor allow-table; `policy` plus a reserved rule id and an `approval_mode` field carries the same information.
3. **Skip mode as an extra rule in `tighten` or `decide`.** Rejected: it would break `tighten_never_loosens` and the call-site test; the mode is a separate outer layer (`apply_mode`).
4. **Auto-approve questions too.** Rejected by the owner's decision 2: questions are the one thing skip mode still asks.
5. **Relax the secret-file checks in skip mode.** Rejected (O1, O2b): a push cannot be undone, and these checks are not approval cards.
6. **A TLA+ model of mode switching.** Not done: the existing `GrantApproval` action does not separate actor or mode, so a green run would be vacuous; the table at `docs/verification/tla/README.md` line 101 says so instead.

## Consequences

- Ten PRs (P4-8 PR 0–5b). The contract changes (three events, `approval.resolved.approval_mode`, store rules Q1 and M0–M6, migration 0007) come in PR 1a–1c; the decision function in PR 2; the orchestrator in PR 3a–3b; IPC and UI in PR 4–5b.
- UX criteria UX-76 and UX-78 are reworded from "in every mode" to "in ask and auto modes"; UX-96, UX-97 and UX-98 are added.
- Release notes and the banner must say what skip mode does not do (§4), in zh-TW and en-US, without the words "full access" or "bypass".
- Cross-packet: P2-11 (workflow profiles) requires that `default_branch_push` is never approved by skip mode (X1) and that an agent's own `git push` (source `acp_permission`) is not auto-approved when the effective delivery is `pr_required` (X2, a coordinator decision; AgentDock's own task-branch push is not affected); P4-8 applies both.

## Sources

- Owner request and answers, 2026-12-18 (conversation record; summarized in the P4-8 packet §1).
- [P4-8](../tasks/P4-8-approval-modes.md) §1, §5 and the adversarial-review notes in its §8; ADR-0002 and ADR-0003 as cited above.
