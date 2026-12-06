# Agent-driven development: executable verification workflow

Status: proposed; source-backed design, not a claim that AgentDock already implements it. Owner: [#66](https://github.com/ChiJiun/agentdock/issues/66).

## Sources and evidence boundaries

- Lauren Tan, [All Code Is Slop (Except Mine)](https://ai.engineer/talks/O_zcc6Xl12g-all-code-is-slop-except-mine), [community transcript](https://github.com/The-Focus-AI/2026-11-ai-engineer-code-summit/blob/main/talks/2026-11-11-all-code-is-slop-except-mine/transcript.md): engineering principles and examples, not a published full internal production deployment specification.
- [pstack create-verification-skill](https://github.com/backnotprop/pstack/blob/main/skills/create-verification-skill/SKILL.md): public implementation reference. Verify its repository ownership, version and license before code reuse. This document adapts the **workflow**, not the source code.
- The following contracts are **AgentDock proposals**, not verbatim statements from Lauren or evidence of Grok Bot's internal infrastructure.

## Original references (direct URLs)

These are the source pages and transcripts cited by this design. Secondary guides are identified as such; authorship and publication status must be verified before attributing claims to Lauren Tan.

| Source | URL | Role |
| --- | --- | --- |
| Lauren Tan — All Code Is Slop (Except Mine), talk page | https://ai.engineer/talks/O_zcc6Xl12g-all-code-is-slop-except-mine | Primary talk |
| All Code Is Slop (Except Mine), community transcript | https://github.com/The-Focus-AI/2026-11-ai-engineer-code-summit/blob/main/talks/2026-11-11-all-code-is-slop-except-mine/transcript.md | Transcript, third-party copy |
| Lauren Tan — How I Shipped 2000 PRs Last Month, video | https://www.youtube.com/watch?v=NjoZoUm85x0 | Primary talk video |
| How I Shipped 2000 PRs, third-party transcript | https://www.textpurr.com/transcript/how-i-shipped-2000-prs-last-month-trusting-ai-agentsgrok-botlauren-tan | Transcript, third-party copy |
| pstack, public plugin source | https://github.com/cursor/plugins/tree/main/pstack | Public implementation reference; confirm authorship/version |
| create-verification-skill, source SKILL.md | https://github.com/backnotprop/pstack/blob/main/skills/create-verification-skill/SKILL.md | Concrete skill specification; confirm provenance/license |
| How to be like @poteto | https://thoughtfulbits.ai/how-to-be-like-poteto | Third-party interpretation, not Lauren's original article |

**Source discipline:** Do not treat community transcripts, forks, or third-party guides as first-party articles. Cite exact URL and file commit SHA when adopting source code. No claim is made that Grok Bot's private production configuration is published here.

## Trust and ownership

AgentDock controls task state, local worktrees, policy, verification selection, review evidence and approval of host-controlled operations. External ACP coding agents retain their own internal harness, authentication and context. Neither a successful agent message nor a passing model-checker run is proof that production implementation works. Existing GitHub required checks and human approval policies remain authoritative.

## A. Turn repeated mistakes into executable guardrails

1. Collect actual CI/review/runtime failures with source commit, repro, affected boundary and fingerprint; redact secrets.
2. Cluster repeated root causes, not merely similar wording. Record baseline frequency and false positives.
3. Prefer, in order: safer API/type or architectural constraint; static analysis/lint; regression or property test; runtime check; skill/AGENTS.md instruction.
4. Every guardrail has a negative fixture that fails before the fix and passes afterward, owner, exception policy, affected paths and measured overhead.
5. Do not auto-promote an LLM suggestion into policy. Propose a reviewable PR; retain the original failure evidence.
6. Retire noisy or ineffective rules using tracked false positives and escaped defects.

Suggested machine-readable record: `failure_id, fingerprint, source_sha, affected_paths, reproduction, root_cause, guardrail_id, guardrail_type, negative_test, owner, exception_policy, introduced_sha, metrics`.

## B. Project-local verification skill and feature map

Before generating a skill, inspect actual repo commands, UI surfaces, existing tests, startup dependencies, profiles, ports and data directories. Do not invent selectors or claim a broken checkout is runnable.

Create a project-local skill in the repo's established skill location (select from existing conventions, do not create duplicates) with:

- **Launch**: exact existing command, empty-state initialization, usable-ready signal and owned teardown.
- **Doctor**: read-only identity/version/process/port/profile check; a responding port alone is insufficient.
- **Drive**: real user-visible path through stable selectors, commands or PTY; no internal state setter as substitute.
- **Evidence**: action trace, resulting UI, side effects, exit codes, logs and artifact location, all bound to commit/tree SHA and environment.
- **Cleanup**: terminate only processes created by this run; remove only owned scratch state, preserve evidence.
- **Helpers**: executable, documented commands and ownership of temporary resources.

Feature map: index plus 3–5 real features initially. Each file records entry path, preconditions, user actions, expected observable state, side effects, alternate paths and known pitfalls. A missing precondition is a failure, not permission to weaken the assertion.

Verification of the skill itself: launch → doctor → drive one real feature → capture evidence → cleanup → assert evidence still exists. Run again after any repair; label mock, headless, container stand-in and native Windows/Tauri evidence separately. Never touch an existing user session or unrelated service.

## C. Risk-based execution and evidence gate

Inputs: changed files, dependency graph, impacted feature map, previous failures, operation risk, policy version, base/head/tree SHA, dirty/untracked state and required checks.

Outputs: selected checks, skipped checks with machine-checkable reasons, runner identity/toolchain, commands, exit codes, log/artifact digests and observed side effects. A changed input invalidates stale evidence. Cache hits are not independent clean-build proofs. Security/release checks cannot be skipped for speed.

Flow: plan → isolated implementation → deterministic checks → real behavior verification where relevant → independent review → bounded fix/re-review → integration-tree verification → approval → merge. Persist checkpoints across process restarts. Do not auto-merge without policy authorization.

## D. Formal methods as targeted tools

Before selecting a formal tool, inventory implicit state machines in the changed flow. For Task, Session, Approval, Worktree, Check, PR, and CI, list boolean flags, status strings, event handlers, retry/cancel/timeout paths, restart recovery, and UI/backend projections. Convert each implicit machine into an explicit state/transition table with owner, allowed transitions, forbidden transitions, side effects, and evidence. Use property/stateful tests for local transitions. Use TLA+/TLC only for concurrent, restart, cancellation, retry, or integration invariants.

- **TLA+/TLC**: model task/worktree ownership, concurrent integration, cancellation, retry and restart. Check invariants such as at-most-one integration owner, no merge without valid evidence, no stale approval after head change, and no replay of completed side effects. Record state bounds, fairness assumptions, counterexample traces, exercised preconditions and model-to-runtime mapping. Treat a model whose precondition never fires as vacuous, not evidence.
- **Lean 4**: pilot one pure policy/state-transition theorem with explicit assumptions. Connect to production code through tested extraction or executable conformance tests; a theorem about a disconnected model does not prove Rust implementation.
- **Property/stateful tests**: exercise sequences, injected failures, replays and negative UI paths. Use deliberately faulty fixtures to measure whether checks detect defects.

Formal checks run when relevant risk/changed boundaries require them, not on every documentation-only PR.

## E. Metrics and rollout

P0: three observed recurring defects → three executable guardrails and regression fixtures. P1: one end-to-end native app journey and feature map with preserved evidence. P2: one implicit state machine inventory, one TLA+ race counterexample and one Lean policy pilot. P3: compare baseline and changed workflow on median/p90 time-to-verified-merge, human interventions, escaped defects, revert/fix-forward rates, false positives, CI minutes and token cost. Do not claim improvement without a comparable sample.

Existing owners: [#65](https://github.com/ChiJiun/agentdock/issues/65) task recovery; [#49](https://github.com/ChiJiun/agentdock/issues/49) integration/review; [#48](https://github.com/ChiJiun/agentdock/issues/48) evidence/cache; [#6](https://github.com/ChiJiun/agentdock/issues/6) ACP; [#66](https://github.com/ChiJiun/agentdock/issues/66) cross-cutting verification design. Do not duplicate their state machines.

## F. Ambitious prompts must resolve to verification work

Owner-provided screenshots of @poteto posts on 2026-12-06 suggested prompts that feel ambitious: make a flow much faster, delete a large part of a codebase without breaking behavior, turn fixed bugs into property tests, and find implicit invariants to prove or refute. AgentDock may use that style only as an exploration prompt. The accepted output is never the slogan itself; it must resolve to measurable verification work.

- **Performance claims** require a baseline, workload, environment, median/p90 result and regression gate. “100x faster” without a benchmark is not evidence.
- **Deletion claims** require dead-code or reachability evidence, impacted tests, rollback path and a smaller reviewed diff. Deleting code to meet a percentage target is not a quality goal.
- **Bug-fix claims** should, where the bug class is repeatable, add a regression, property or stateful test with a negative fixture that fails before the fix.
- **Invariant claims** must name the invariant, scope, assumptions and counterexample search. A model, proof sketch or passing test with no exercised cases is not sufficient; watch for vacuous truth. “Find all implicit state machines” is accepted only when it produces the inventory table and at least one counterexample search or stateful test for each safety-critical machine.

Preferred prompt shape: “Find the invariant, produce a counterexample or a test that would catch its violation, and bind the result to the changed SHA.” Avoid prompt shapes that ask an agent to assert speed, safety or completeness without an executable check.

## G. Quality vocabulary for task contracts

Use precise quality terms in issue acceptance criteria so agents optimize the intended property instead of a vague notion of “better”. For AgentDock, the most relevant terms are:

- **Liveness** and **deadlock-free**: task, approval and integration flows eventually progress or fail visibly; no owner waits forever on a stale session, worktree or approval.
- **Linearizability**: approval decisions, evidence binding and integration ownership have one authoritative order; stale approvals after a head change are invalid.
- **Vacuous truth**: a test or proof that passes because its precondition never occurs. Require exercised-case evidence for property and formal checks, including TLA+/property checks with unexercised preconditions.
- **Perceived latency**, **optimistic UI** and **progressive disclosure**: UI may show progress early, but must not present unverified agent claims as completed evidence.
- **Graceful degradation**: missing ACP capabilities, unavailable agents or failed checks degrade to explicit unsupported/blocked states, not silent permission widening.
- **Information scent**: status, diff, evidence and approval surfaces should make the next safe action obvious without hiding risk.

Each term used in an issue should map to an observable check, fixture, metric or explicit non-goal. Vocabulary is not a substitute for acceptance criteria.

## H. Comment policy for agent-written code

Do not impose a blanket “no comments” rule. Bad comments mislead later agents because agents often treat comments as current truth; good comments preserve invariants that code alone cannot state. AgentDock policy is therefore restrictive rather than absolute:

- Default to no comment. Prefer names, types, small functions, tests and linked ADRs/issues.
- Allow comments only for why, invariants, safety boundaries, protocol quirks, external bugs or non-obvious failure modes. Link the ADR, issue or test that makes the claim checkable.
- Ban comments that restate the code, narrate obvious steps, summarize a whole file, or carry TODOs without an owner and issue.
- Treat stale comments as defects. When behavior changes, update or delete the comment in the same diff; reviewers should challenge comments that cannot be verified.
- In policy, ACP, process and evidence code, high-value comments are expected where they state invariants such as “deny wins even under bypass”, “AgentDock session id is not the ACP session id”, or “side effects must not replay after crash”.
