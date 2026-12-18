# ADR-0007: Approval modes — ask, auto and skip confirmations, decided by the AgentDock backend

Date: 2026-12-18
Status: Accepted by the owner on 2026-12-18 ("全部照建議", Owner decision 2026-12-18); takes effect when the PR that adds it is merged. Nothing here is implemented: the work is the ten PRs of [P4-8](../tasks/P4-8-approval-modes.md), scheduled for `v0.1.0-alpha.2`. Until those PRs merge, the code and the contracts behave as described in ADR-0002 and ADR-0003.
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

- **Question cards are never answered by policy.** A request that is a question stays a card in every mode. Because nothing on main produces question cards yet (P4-5a is not built), a request whose recorded options look like a choice (two or more allow options, or the store's question shape, or an ACP `switch_mode` kind) also stays a card (fail closed). Owner decision O5: this transition is accepted; if the S0 measurement finds a clarification question that the shape test misses, P4-5a is built before skip mode ships. The store gains the rule that policy cannot close a question card with `approved` or `denied`.
- **A request that offers only `allow_always`** still shows a card (O4).
- **Structural path denials** (`DeleteRoot`, UNC, alternate data streams, NUL bytes, device paths, reserved device names, too-long paths, trailing dot or space, non-absolute paths, a missing root), **the user's own hand-written Deny rules**, and **the reviewer read-only denial** stay denied (O3).
- **AgentDock's own protections are unchanged** (O1, O2b): refusing a commit that contains likely secret files, the pre-push `SensitiveFilesInRange` check, and the ACP client-fs refusals `WorkspaceScope` and `SecretPath` still apply, because they are not approval cards. The UI copy says so.
- A **`secret_read` card** is approved in skip mode (O2a); it is a card, and the owner chose "everything".
- The checks that bind a host operation do not change: head and fingerprint binding, consumption at `operation.started`, checks must have passed before a push, an operation with an unknown result is never reconciled automatically, nothing is replayed after a crash, and pending approvals are invalidated by crash recovery, never approved after a restart.
- Programs the agent runs inside its own process were never intercepted by AgentDock, in any mode; the UI says so.

### 5. Tier and loosening rules

- A project of tier 3 or 4 caps the effective mode at `auto`; a tier read error counts as tier 4. A tier still only tightens.
- Loosening (a looser mode at task creation, when changing the project default, or while a task runs) needs a confirmation flag that the **backend** checks; the UI also shows a dialog with Cancel as the default button for `skip_confirmations`. Tightening needs no confirmation and invalidates unused host grants that the new mode would not approve; already-resolved requests are not withdrawn.
- The mode is read inside the same transaction that records the request, so a switch between preparing and recording a request is honoured. A single function in the orchestrator writes the mode-change event.

### 6. Store rules (the contract change)

The store accepts a policy `approved` for a human-only kind or class only when all of these hold: the task's projected mode is `skip_confirmations`; the project tier is not 3 or 4; the rule id is `builtin.mode.skip_confirmations`; the chosen option is `allow_once`; the `approval_mode` field equals the projected mode. Policy may not approve when the task's mode is `ask`. A projected mode that is NULL or unparseable counts as "not skip". These rules read only the projection at the time of application, so replay stays deterministic. The exact rule table (Q1, M0–M6) is in P4-8 §5.

## What this ADR supersedes (annotations, nothing is deleted)

- **ADR-0002 APR-1** ("an extension may tighten but never approve"): now true for extensions only; the AgentDock backend may approve under the rules above.
- **ADR-0002 APR-10** (the default ask set): applies to `ask` and `auto` modes; in `skip_confirmations` the listed categories are approved except for §4.
- **ADR-0002 PRL-1** and PRD lines 38, 58 and 99 ("do not auto-merge", "no automatic push", "autonomous merge to default branches"): a merge or push needs a human **by default**; in skip mode it is the user's advance authorization, recorded per request. A merge still has to be started by a person or flow and keeps its evidence checks. APR-11 and PRL-4 (tightening applies immediately, relaxing needs confirmation) still hold and are applied to the mode.
- **ADR-0003 §6** and the user-only table: "user only" means user-only in `ask` and `auto` modes; skip mode is the only path for policy. Open question 7 (which host-policy approvals a policy rule may grant without a human) is closed by this ADR.
- **P4-7** non-goal "no skip-confirmations switch": the three modes come from P4-8; P4-7 itself still has no bypass switch and its code invariants are unchanged.
- **CONVENTIONS §6 item 8** ("no automatic merge ... these are single operations a user explicitly approves"): in skip mode the explicit approval is given in advance by the mode; the per-operation record remains.
- **G5 and G7 of issue #51**: G5 is verified in `ask` and `auto` modes, and in skip mode by the recorded `approval.resolved{actor: policy, approval_mode}` per request; G7 lists P4-8.

## Guarantees and limits

| Claim the UI may make | Mechanism | What it does not cover |
| --- | --- | --- |
| The current mode is always shown, and every switch is in the event log | Store projection; `task.approval_mode_changed`; a persistent chip | The `ui.auto.*` switches have no event, so an `auto` approval cannot reconstruct their state |
| In skip mode every permission request is answered by AgentDock and recorded | `approval.resolved{policy, builtin.mode.skip_confirmations, approval_mode}` committed before the answer | Requests that never reach AgentDock (the agent's own tools and child processes) |
| The agent is not put into its own bypass mode | `FORBIDDEN_PERMISSION_MODES`; no `session/set_mode` in skip | An agent whose native mode the user sets in the agent itself |
| Questions, choice-shaped requests and `allow_always`-only requests still wait for the user | Store rule (policy cannot close a question card), Q-shape, Q5 | An agent that asks in plain conversation text (it simply stops in the transcript) |
| Unsafe path forms, the user's own Deny rules and reviewer read-only are still refused | Structural path `Deny` and policy rules before the mode layer | Nothing else |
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
- Cross-packet: P2-11 (workflow profiles) requires that `default_branch_push` is never approved by skip mode (X1) and that class `git_push` is never auto-approved when the effective delivery is `pr_required` (X2); P4-8 applies both.

## Sources

- Owner request and answers, 2026-12-18 (conversation record; summarized in the P4-8 packet §1).
- [P4-8](../tasks/P4-8-approval-modes.md) §1, §5 and the adversarial-review notes in its §8; ADR-0002 and ADR-0003 as cited above.
