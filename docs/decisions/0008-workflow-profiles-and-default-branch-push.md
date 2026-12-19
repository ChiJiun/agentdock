# ADR-0008: Workflow profiles, reviewer from another adapter, and default-branch push as a human-only operation

Date: 2026-12-18
Status: Accepted by the owner on 2026-12-18 ("全部照建議", Owner decision 2026-12-18; answers OQ-1, OQ-2, OQ-3, OQ-7, OQ-9, OQ-10, OQ-11, and the round-2 decisions O8 and O9 recorded in ADR-0007 and README item 43); takes effect when the PR that adds it is merged. **What the owner decided and what is a coordinator decision:** the owner decided OQ-1, OQ-2, OQ-3 (this ADR's approval covers: the P8-3 non-goal superseded for review sessions, the amended P7-2a push invariant, and the delivery scope of D23 as the draft stated it: "a recognized agent git push asks when `pr_required`"), OQ-7, OQ-9 = B and OQ-10. Round 2 (owner, 2026-12-18): X2 is final in the shape of §6 (a card in skip mode), and an agent's own force push and an agent's own push to the default branch in a `direct` project are auto-approved in skip mode (O8). The restriction of X2 to class `git_push` with source `acp_permission` is the coordinator's reading after review round 1. The remaining points are **coordinator decisions the owner can overturn** (P2-11 D1 to D31): independence means a different adapter (D13), a second opinion is advisory (D14), `direct` is never suggested (D22), refusing `independent_review` and `formal_model` tasks with fewer than two trusted adapters (D27), the TLA+ gate rules of §4 (D7, D8, D25), the epoch design (D24), the exact definition of "two failed reviewer rounds" in §3 (D30), the deviation from PRL-4 in §2 (D31), and the limit of X2 to source `acp_permission`. Nothing here is implemented: the work is the PRs of [P2-11](../tasks/P2-11-workflow-profiles.md). Until they merge, the code and the contracts behave as described in ADR-0002, ADR-0003 and the P7-2 / P8-3 packets.
Related: [ADR-0002](0002-source-reuse.md) (PRL-1, PRL-4, APR-11), [ADR-0003](0003-task-session-event-contracts.md) (§6), ADR-0007 (approval modes, added by PR #262), [P2-10](../tasks/P2-10-project-policy-tier.md), [P2-11](../tasks/P2-11-workflow-profiles.md), [P7-2](../tasks/P7-2-commit-push-pr.md), [P8-3](../tasks/P8-3-orchestrator-local-phases.md), [P6-1](../tasks/P6-1-check-runner.md), [`state-machines.md`](../contracts/state-machines.md), [`checkpoint-and-replay.md`](../contracts/checkpoint-and-replay.md), [`project-policy-file.md`](../architecture/project-policy-file.md)

> This ADR records decisions and the rules they add. It changes no code, schema or contract file; those changes are in the P2-11 PRs. Approval modes (ask / auto / skip confirmations) are a separate decision, ADR-0007 (P4-8, added by PR #262); this ADR never writes or decides an approval mode.

## Context

- On 2026-12-18 the owner asked for workflows that fit different kinds of projects: "automatically design a policy per project type, for example some may need TLA+ review and some may just push directly" (verbatim in P2-11 §0), plus several agents collaborating in one project.
- Today there is one workflow for every project (P8-3 / P7-2): the task works on its own branch, a fresh reviewer session of the **same adapter** may review (P8-3 non-goal "review by a different adapter than the user picks"), the user decides T28 / T29, and a push only goes to the task's own branch (P7-2a). P2-10 gives a project a tier 0 to 4 that only tightens approvals.
- A project that handles money or a protocol core wants stricter gates (an independent reviewer, a TLA+ model check); a personal site may want to push straight to its default branch. Both need rules in the backend, not in prompts.

## Decision

### 1. A profile is a value per dimension; the tier gives a floor

A project selects one of five built-in profiles (`direct`, `solo`, `team`, `sensitive`, `formal`; data, versioned, en-US and zh-TW text). A profile fixes `review` (`none` < `ai_review` < `independent_review` < `formal_model`) and `delivery` (`direct_push_allowed` < `pr_required`), and the project adds only `required_checks`, roles (implementer default, reviewer, optional second opinion), `formal_paths` and `formal_code_paths`. Every dimension is monotone: the effective value is never looser than the floor of the project's effective tier, enforced when the selection is written (rejected) **and** every time a decision is made (clamped). A tier read error counts as tier 4.

Tier floors (Owner decision 2026-12-18, OQ-2 = A): tier 0 `none` / `direct_push_allowed`; tier 1 `none` / `pr_required`; tiers 2, 3, 4 `ai_review` / `pr_required`. Floors are lower than the suggested profiles on purpose, so a tier-3 or tier-4 project with one installed adapter can still finish a task. Only **tier 0** may push directly (OQ-1 = A); a tier-1 project never can.

Selection is suggestion plus user confirmation: AgentDock suggests the stricter of the tier's profile and a valid repository declaration (`.agentdock/policy.json` v2, which can only make things stricter); only a user event writes the selection; choosing a looser profile needs the same second confirmation as lowering a tier; `direct` is never suggested and needs an explicit checkbox naming the remote and branch. A project with no selection uses `team` clamped by the floor.

### 2. Three origins of a task, and an epoch event

**Deviation from ADR-0002 PRL-4** ("Policy is snapshotted when a loop starts; relaxing needs confirmation, tightening applies immediately"): a project-level tightening does not reach a task that is already running, because the task keeps its snapshot; the user can tighten that task by hand (`task.workflow_tightened`) and the tier floor is re-applied at every decision, so a tier raise does apply at once. PRL-4 carries a note pointing here. Reason: gates must not change under a review already in progress. The alternative of computing `max(snapshot, tightened, current project selection, floor)` was considered and not chosen for V1.

A task is `Legacy` when it was created before the log's `workflow.epoch_started` event (every alpha.0 / alpha.1 log): it keeps exactly today's T28 / T29 conditions, replays to the same rows as a golden dump taken on the base commit (existing tables and columns only), and can never push to the default branch. A task created after the epoch carries a `workflow` snapshot (`Snapshot`); if that snapshot cannot be read (missing column, parse failure, unknown profile, version or enum value, digest mismatch) the task is `Unreadable` and is read as the strictest values (`formal_model`, `pr_required`). A missing or unreadable value is never read as `team`. The snapshot is taken at creation; a project change affects only later tasks; a running task can only be tightened, by a user event.

### 3. An AI verdict never approves

Review levels only decide what must exist before the **user's** T28 / T29 is accepted. An AI verdict never approves: a primary `mergeable` verdict only satisfies a precondition of the user's T28 / T29; agent messages and a second-opinion verdict never satisfy any gate. The store enforces the condition `workflow_gates_satisfied` for non-`Legacy` tasks (the gates live in `agentdock-core`; the orchestrator pre-checks and returns a typed error, but the store is the authority).

- **Reviewer failure exits (OQ-9 = B).** When the reviewer cannot produce a parsed verdict the task offers Rerun review, Pick another reviewer, Send back and Cancel. In addition the user may waive the `ai_review` gate for that head with the user-only event `task.review_gate_waived{head_sha, reason}`, accepted only when the effective review is exactly `ai_review` and at least two `session.review_verdict_recorded{verdict: unparseable}` events from distinct review sessions of the task carry that head (main's event, written by P8-3b; a session closed by pause, cancel or replacement leaves none and does not count). The waiver clears only the verdict condition at that head, is shown on the task and in the PR body, and never applies to `independent_review` or `formal_model`.
- **Independent review** means a primary verdict at the current head from a session of a **different adapter** than every implementation and repair session of the task ("different agent program", not "different provider"). A second opinion is advisory and never satisfies a gate.
- This **supersedes the P8-3 non-goal "review by a different adapter than the user picks"** (P8-3 line 80) for review sessions only. Reviewer sessions keep the P8-3b rules: fresh, read-only, no inherited permission mode, never an agent bypass mode. Sending the brief to another adapter is a data-sharing decision the profile dialog states.

### 4. TLA+ is a check gate, not a certificate

`formal_model` adds four gate categories of configured checks (proof, witness, mutation, conformance). Each needs at least one run on this platform at the current head whose exit code **and output** met the configured expectation (a missing category blocks, never passes); every file a formal check reads must lie under `formal_paths`, so changing it needs the user's acknowledgement; a change to the modelled code (`formal_code_paths`) without a model change also needs acknowledgement. `checks.json` stays in app data, not in the repository (P6-1's existing location; P2-11 PR 6a test `checks_v2_not_read_from_worktree`; in skip mode an agent's write to app data is refused only when AgentDock can see the target path, and a command the classifier cannot recognize is approved and can change it: P4-8 O11, O12; P2-11 adds no repository-side check file, the repository side is `.agentdock/policy.json` Declaration v2, which can only tighten: `declaration_v2_cannot_loosen`). AgentDock does not run TLC for the user, does not certify that a model is correct, and the UI says "TLC checks passed" (the word "verified" is not used; test `formal_gate_label_says_checks_passed_not_verified`, P2-11 PR 6b).

### 5. Direct push is a new human-only kind

A new guarded operation kind `default_branch_push` is added to the human-only kinds. It is a fast-forward push of the tested commit only, to the registered remote (URL re-checked before the start transaction and again before spawning) and its current default branch (symref re-checked), only from state `pr`, only when the task's effective `delivery` is `direct_push_allowed`, with no force flag, never replayed after a crash, reconciled read-only. The store enforces this independently at `operation.started` (rules DP1–DP6); the approver must be actor `user`. Success moves the task `pr → completed`. This **amends the P7-2a invariant** "pushes only the task's own branch" to "the task branch, or, only for the human-only `default_branch_push` under a `direct_push_allowed` effective workflow, the registered remote's current default branch, fast-forward only". The old function that pushes the task branch keeps refusing every other ref.

**AgentDock's own guarded `default_branch_push` is never approved by policy in any approval mode** (Owner decision 2026-12-18, OQ-7 = A). Mechanism: it is in `HUMAN_ONLY_KINDS`, and ADR-0007's skip-confirmations store exception (rule M3) excludes it; the P4-8 packet records this as X1 and tests it in PR 3a once the kind exists (`skip_default_branch_push_asks`; P2-11 PR 8a `default_branch_push_is_human_only`, `default_branch_push_started_policy_approval_rejected`). It does **not** say that an agent's own push to the default branch needs the user: see §6.

### 6. Delivery scope: what is and is not enforced (D23)

`delivery` binds (a) every push AgentDock executes (enforced by the store) and (b) a `git push` command that the agent runs itself and the classifier recognizes as class `git_push` (request source `acp_permission`): with an effective `pr_required`, P4-8's `apply_mode` does not auto-approve it in any mode, and in skip mode it shows a card (cross-packet change X2). **X2 is an owner decision** (README item 43, 2026-12-18): the draft's X2 ("asks when `pr_required`") was approved with OQ-3, and the owner confirmed in round 2 that it shows a card in skip mode. The restriction to `source == acp_permission` and class `git_push` is the coordinator's reading after review round 1. X2 does not affect AgentDock's own push of the task branch (source `host_policy`), which skip mode approves. The input is fail closed: `effective_delivery` returns `pr_required` for `Legacy`, `Unreadable`, a read error, a missing epoch and every project before P2-11 PR 4a.

X2 is **not total**, and this ADR and the profile dialog say so (P2-11 PR 5, keys `workflow.limits.*`, test `profile_dialog_shows_delivery_limits_both_locales`):

- It does not cover class `force_push` or a `gh api` ref update: owner decisions 2 and O8 approve those in skip mode, so in a `pr_required` project an agent's `git push --force origin HEAD:main` is auto-approved in skip mode.
- It does not apply to a `direct_push_allowed` project: an agent's own `git push origin HEAD:main` is approved in skip mode (owner decision O8; from V1, because every project counts as `pr_required` before P2-11 PR 4a). `default_branch_push` is the only way **AgentDock itself** offers to reach the default branch (human-approved, tested commit, fast-forward only); in skip mode an agent has other ways, and the owner accepted that. Server-side branch protection is the only complete wall.
- It cannot stop an agent in `skip_confirmations` mode from pushing through a program the classifier does not recognize (`unclassified` is approved there, except the P4-8 O10, O13 and O14 cases: `paths_unchecked` shows a card, and an unreadable or changed `policy.json` lowers skip to auto).
- It does not cover an agent's own PR merge (`gh pr merge`, a `gh api` merge call; class `pr_merge`) or an agent's own ref deletion (`git push --delete`, `git push origin :<branch>`; class `branch_delete`): skip mode approves both (ADR-0007 D10, owner decision O8).
- **Workflow gates bind only AgentDock's own T28 / T29** (store rule W5). In skip mode an agent can force-push its branch, open a PR and merge it with its own commands, so a change can reach the default branch with no reviewer verdict and no TLC run, whatever the profile. Server-side branch protection with required reviews is the only wall against that.

### 7. Other consequences

- CONVENTIONS §6 item 8: the default stays per-operation human approval. `default_branch_push` (tier 0, `direct_push_allowed`) can be approved only by a human in any approval mode, and it is neither a merge nor a force push. In `ask` and `auto`, AgentDock's own merge, branch deletion and worktree deletion are human-approved; in `skip_confirmations` they follow ADR-0007 D10 (approved in advance and recorded), except the cleanup of a terminal task, which needs a human in every mode (ADR-0007 D11). An agent's own commands, including a force push or a merge request, follow ADR-0007 and §6.
- G7 is extended to "every workflow dimension only tightens relative to the tier floor".
- An `independent_review` or `formal_model` task cannot be created when fewer than two installed adapters pass the trust gate; the dialog offers lowering the project profile to the floor, with confirmation.
- The worktree is not a profile dimension (OQ-10 = A): one worktree and branch per task as today; worktree removal (#37) stays V1.
- Max repair rounds and max parallel tasks stay global.

## What this ADR supersedes (annotations, nothing is deleted)

- P8-3 non-goal line 80 (reviewer by a different adapter), for review sessions only.
- ADR-0002 PRL-4 ("tightening applies immediately"): deviated from for a project-level tightening of a running task, see §2.
- P7-2a push invariant (P7-2 lines 17–18) and its non-goal "pushing any ref other than the task branch" (P7-2 line 27), for the human-only `default_branch_push` only.
- README "Not yet covered" and V1 lines about "tier 0 direct push" are now planned as P2-11 PR 8a / 8b.
- CONVENTIONS §6 item 8 gets a note (above): the default is unchanged, and the exception for `default_branch_push` and for skip mode is stated.

## Guarantees and limits

| Claim the UI may make | Mechanism | What it does not cover |
| --- | --- | --- |
| A task's gates are never looser than its tier floor | write-time rejection and read-time clamp in `agentdock-core`; store rule W2; `resolve_never_below_floor`, `tighten_sequences_never_loosen`, `profile_below_floor_rejected`, `tier_raised_after_creation_clamps_gate` | A tier lowered later does not lower an explicit stricter selection; `Legacy` tasks (created before the epoch) keep main's conditions; the gates bind only AgentDock's T28 / T29, and in skip mode an agent can merge with its own commands without them (§6) |
| Existing logs replay unchanged | `Legacy` origin before the epoch; replay equal to a golden dump on the base commit (existing tables and columns only); `legacy_t29_without_verdict_replays_identically` | New tasks after the epoch are stricter than today (`team` needs a verdict) |
| An AI verdict never approves | gates only precondition the user's T28 / T29 (actor `user` on T28 / T29, store W5); `t28_with_second_opinion_only_rejected`, `t28_with_waiver_still_needs_required_checks` | The user can waive the `ai_review` verdict condition after two failed rounds (OQ-9 = B), visibly; in skip mode an agent's own merge is approved without any verdict (§6) |
| Independent review used a different agent program | `adapter_id` comparison over every implementation / repair session; `t28_with_same_adapter_verdict_rejected_when_independent` | Two adapters running the same model vendor still count as independent |
| Formal checks passed at this head | exit code and output expectations, inputs under `formal_paths`, acknowledgement of changes; `formal_category_missing_blocks`, `formal_input_outside_formal_paths_refused_at_load`, `formal_change_requires_ack` | That the model matches the code or is correct; a change merged by an agent's own commands in skip mode (§6); a `checks.json` changed by a command the classifier cannot recognize in skip mode (§4) |
| A default-branch push is human-approved, fast-forward only, to the registered remote and branch | `default_branch_push` human-only, DP1–DP6, URL and symref re-check; `default_branch_push_is_human_only`, `direct_push_remote_url_changed_refused`, `direct_push_default_branch_changed_refused`, `direct_push_never_uses_force_flags` | A remote changed by another process between the last check and the push (the window is narrowed, not closed); server-side rules are the only complete wall |
| AgentDock's own pushes follow `delivery` | store enforcement (DP2); `default_branch_push_started_when_pr_required_rejected`, `direct_push_refused_when_profile_pr_required`, `push_ref_still_refuses_default_branch` | An agent in skip mode: an unrecognized program, a force push, any push in a `direct` project, a PR merge or a ref deletion |
| An agent's own recognized `git push` asks in a `pr_required` project in skip mode | X2 (owner decision O9; limit to `acp_permission` and `git_push` is the coordinator's), fail-closed `effective_delivery`; P4-8 PR 3a tests `skip_acp_git_push_pr_required_asks`, `skip_host_policy_task_branch_push_approves` | `force_push`, `direct` projects (owner decision O8, from V1), `pr_merge`, `branch_delete`, unrecognized programs: these are auto-approved in skip mode |
| A project tightening reaches running tasks | Not claimed: a running task keeps its snapshot (deviation from PRL-4) | Use `task.workflow_tightened`; a tier raise does apply |

## Alternatives considered

1. **Treat old data as `team`.** Rejected: `team` is stricter than today, so alpha.0 logs that reached T29 without a verdict would fail replay.
2. **Read a missing or unreadable snapshot as `team`.** Rejected: it would loosen tier-3 and tier-4 tasks after a downgrade or a bad row; the strictest value is used instead.
3. **Let `pr_required` be enforced only by the profile dialog.** Rejected: an agent-run `git push` and a skip-mode agent need backend rules and honest disclosure (§6).
4. **Allow direct push through `push_ref` by loosening the task-branch check.** Rejected: it would remove the old guarantee and its regression test; a separate function keeps both.
5. **Let policy approve `default_branch_push` in skip mode (OQ-7 B).** Rejected by the owner: it would create an auto-approval path to the default branch.
6. **A profile dimension for worktree behaviour (OQ-10 B).** Not chosen: per-task isolation already exists.
7. **Projects without an explicit selection keep today's behaviour, no gate (OQ-9 option C).** Rejected: it would make the tier-2 floor meaningless for unselected projects. The waiver is limited to `ai_review`; `independent_review` and `formal_model` exist to be stricter than that.

## Consequences

- P2-11 PR 1 to 8b (contract, store, policy library, service and snapshot, commands, UI, `checks.json` v2, formal gate, reviewer roles, direct-push contract and execution). PR 1 to 3 have no runtime effect until PR 4a, which needs P2-10b PR 1 and the reviewer launch of P8-3b-2 (PR #233).
- `team` is stricter than today for projects that never choose a profile once PR 4a ships; release notes must say so.
- A downgrade after PR 4a marks newer snapshots `Unreadable` (strictest); those tasks can be sent back or cancelled, or finished after upgrading again.
- The P4-8 packet applies X1 and X2.

## Sources

- Owner requests and answers, 2026-12-18 (conversation record; summarized in P2-11 §0 and "Owner decisions").
- [P2-11](../tasks/P2-11-workflow-profiles.md) §1, §4, §5 and its adversarial-review table; ADR-0002 and ADR-0003 as cited above.
