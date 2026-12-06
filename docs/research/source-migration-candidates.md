# Source migration candidate matrix

Status: proposed planning matrix, 2026-12-06. This document does not copy code,
add dependencies, or change ADR-0002. It turns the source-reuse rules in
[`docs/sources.md`](../sources.md) into an executable candidate queue for
[#52](https://github.com/ChiJiun/agentdock/issues/52),
[#66](https://github.com/ChiJiun/agentdock/issues/66), and future migration PRs.

## Decision rule

Do not plan every port first and then start a big-bang migration. Plan one
tranche, spike it, learn from the import tree and tests, then choose the next
tranche. A candidate may end in exactly one of these states:

- **Dependency**: consume a published package behind an AgentDock facade.
- **Protocol adapter**: run an external runtime through ACP or another public
  protocol; AgentDock does not own its model loop or subscription state.
- **Reuse**: copy specific files only through the migration PR template in
  `docs/sources.md`, with exact SHA/path, license/NOTICE review, dependency
  audit, tests, and an upstream tracking owner.
- **Reimplement**: write AgentDock code; upstream supplies mechanism, tests, or
  failure cases only.
- **Research only**: read for design, UX, or threat modeling; no implementation
  input until re-pinned and re-decided.
- **Excluded**: do not copy, adapt line-by-line, bundle, or use as implementation
  input.

Copying is an acceleration only when the boundary is already proven. If the
import tree pulls in a foreign trust model, UI framework, storage model, or
agent loop, the work is a reimplementation wearing a copy costume.

## Development principles for refactors and migrations

These principles adapt the Lauren Tan-inspired verification workflow in #66 to
source migration and codebase cleanup. They are gates, not slogans.

1. **Failure becomes a guardrail.** A repeated agent or migration failure must
   become the strongest practical guardrail: type/API/architecture constraint,
   lint/static check, regression or property test, runtime check, then an
   AGENTS.md reminder. Include a negative fixture where practical.
2. **Feature maps are executable.** Before moving code, name the user-visible
   feature, entry points, state transitions, side effects, and evidence that
   proves the feature still works. A screenshot or agent summary is not proof.
3. **Risk routes verification.** Low-risk docs or pure helpers need targeted
   checks. Process supervision, approvals, Git writes, credential handling,
   event-store replay, and update/install paths need negative tests and
   evidence bound to SHA/tree/toolchain/commands.
4. **Find implicit state machines before formalizing them.** Inventory boolean
   flags, status strings, event handlers, retry/cancel/timeout paths, restart
   recovery, and UI/backend projections for Task, Session, Approval, Worktree,
   Check, PR, and CI. Convert each implicit machine into an explicit
   state/transition table with owner, allowed transitions, forbidden
   transitions, side effects, and evidence. Use property tests for local
   transitions. Use TLA+/TLC only for concurrent, restart, cancellation, or
   integration invariants such as at-most-one integration owner, no merge
   without valid evidence, no stale approval after head change, and no replay
   of completed side effects. Every TLA+ model must record state bounds,
   fairness assumptions, counterexample traces, exercised preconditions, and
   the model-to-runtime mapping; a model whose precondition never fires is
   vacuous and is not evidence.
5. **Ambitious prompts resolve to evidence.** "Make it faster", "delete the
   duplicate code", "prove this invariant", and "port this module" are
   exploration prompts until they produce benchmarks, reachability evidence,
   tests, or counterexample searches.
6. **Quality vocabulary maps to observables.** Words such as clean, robust,
   simple, fast, and safe must name the check that would fail if the claim were
   false. Watch for vacuous truth: a proof or test whose precondition never
   fires is not evidence.
7. **Comments are exceptional.** Default to no comment. Keep only why,
   invariant, safety-boundary, protocol-quirk, or external-bug comments linked
   to an ADR, issue, or test. Delete stale comments in the same diff.
8. **Repair is evidence-gated.** Autonomous repair may propose a patch, but it
   must not widen scope, replay side effects, or claim completion without the
   same evidence a human PR would need.
9. **Merge requires clean-context review.** The reviewer session must not carry
   the implementation conversation's assumptions or conclusions. Give it only
   the PR diff, linked issue/ADR, repository rules, and evidence artifacts; it
   must independently pass or block the PR before merge. A same-context agent
   summary, CI green alone, or author self-review is not a substitute.

## Current-codebase refactor tranches

These tranches use the principles above on AgentDock itself before importing
more foreign code.

| Tranche | Problem to prove | First slice | Exit evidence |
| --- | --- | --- | --- |
| R0 quality baseline | The repo needs a repeatable quality signal, not vibes | Run `cargo fmt --all -- --check`, targeted clippy, and record production `unwrap`/`panic!` hotspots by crate | Baseline note in PR; no claim of cleanliness without command output |
| R1 panic/unwrap audit | Production paths should fail as typed errors or explicit invariants | Audit `agentdock-process`, `agentdock-policy`, `agentdock-store`, and Tauri command boundaries first | Each remaining production `unwrap`/`panic!` is justified, converted, or covered by a negative test |
| R2 vacuous-test sweep | Tests can pass while exercising nothing important | Search for tests with weak assertions, skipped setup, or mocks that replace the unit under test | At least one negative fixture or mutation-style check per critical workflow touched |
| R3 guardrail conversion | Repeated review findings should stop recurring | Convert the top repeated findings into clippy config, type constraints, or regression tests | Guardrail fails on the old pattern and passes on the fixed pattern |
| R4 feature-map pilot | UI/backend changes need executable maps | Map one flow end to end: create task -> prepare worktree -> run mock agent -> approval -> evidence -> review | Feature map names entry points, side effects, and evidence artifacts |
| R5 implicit state machines | Approval/no-replay/event ordering are safety-critical and partly implicit | Inventory Task/Session/Approval/Worktree/Check/PR/CI flags, handlers, retry/cancel/timeout/restart paths; publish state/transition tables; add property tests for local transitions and one TLA+/TLC model for integration ownership or stale-approval races | Inventory has no unowned status/flag; TLA+ counterexample search runs in CI or a documented targeted command with exercised preconditions |
| R6 comment cleanup | Comments should not become stale architecture | Remove narration comments in touched files; keep invariant comments with links | Diff shows comment deletions or link-backed invariant comments only |

## Candidate matrix

Pins marked "re-pin" are planning references only. A migration PR must refresh
the exact SHA/path and license files before any reuse decision becomes real.

| Candidate | Source / pin status | License | AgentDock need | Decision | Priority | Spike | Acceptance gate |
| --- | --- | --- | --- | --- | --- | --- | --- |
| ACP Rust SDK | `agentclientprotocol/rust-sdk` release `v5.3.0`; see `docs/sources.md` | Apache-2.0 | ACP client types, transport, schema | **Dependency** | P0 | Keep behind `agentdock-acp` facade; test invalid UTF-8 framing containment | Published crate only; no unreleased tip; schema pin recorded; ACP conformance/mock tests pass |
| Claude Code via `claude-agent-acp` | External adapter; re-pin before integration work | Apache-2.0 for adapter; Claude runtime remains external | Official Claude subscription/runtime path | **Protocol adapter** | P0 | Launch external adapter with user-authenticated runtime; capture ACP permission events only | No bundled Anthropic source/assets; no fake quota metrics; subscription auth stays in official runtime |
| Codex via `codex-acp` | External adapter; re-pin before integration work | Apache-2.0 text for adapter; Codex runtime remains external | Official Codex runtime path | **Protocol adapter** | P0 | Same ACP permission/evidence harness as Claude adapter | Adapter failure cannot approve tools locally; evidence binds adapter version and command |
| Octomind ACP | `Muvon/octomind` pinned in `docs/sources.md` | Apache-2.0 | Native ACP integration-test target | **Protocol adapter** | P1 | Use as external ACP agent in tests | No supervisor/session internals copied; test target only unless a new ADR changes it |
| Windows process tree crates | `process-wrap` 10.0.1 and `win32job` 2.1.0 candidates in `docs/sources.md` | MIT OR Apache-2.0 | Kill process trees, Job Object cleanup, no orphan agents | **Dependency candidate** | P0 | S2 spike: spawn child/grandchild, cancel, crash parent, verify no orphans on Windows | Dependency audit clean; Windows tests pass; fallback Acpira reuse only if spike fails |
| Acpira Windows process helpers | `hotic/acpira` pinned in `docs/sources.md`; specific files listed there | MIT | Fallback if process crates are insufficient | **Reuse candidate, deferred** | P2 | Extract only the listed near-standalone files in a throwaway spike | Migration PR explains why crates fail; headers/NOTICE retained; no Acpira host/session imports |
| Acpira UI/desktop/host | `hotic/acpira` pinned in `docs/sources.md` | MIT, with separate notices for some assets | UX reference only | **Reimplement** | P1 | Convert interaction patterns into AgentDock components and tests | No copied UI files, effects, CSS, media, icons, or brand assets; CSP and Tauri capabilities reviewed |
| Worktrunk | Retention fork pin in `docs/sources.md`; re-pin before work | MIT / Apache-2.0 | Worktree lifecycle, hooks, safety checks | **Reimplement, reuse tests only** | P0 | Port safety scenarios: dirty worktree, locked branch, missing upstream, hook failure | AgentDock worktree state machine owns decisions; copied tests, if any, follow migration template |
| Orca worktree/diff/review mechanisms | Retention fork pin in `docs/sources.md`; current upstream must be re-pinned | MIT | Parallel worktrees, diff annotations, review batching | **Reimplement** | P1 | Build AgentDock diff-comment batch model and status rollup without Electron/PTY authority | No auto-merge/full-autonomy defaults; review evidence is runner-observed; no Orca app code copied |
| Herdr attention/runtime mechanisms | Research pins from PR #137; re-pin before any implementation input | Apache-2.0 | Agent attention states, detach/reattach lessons, socket/plugin threat model | **Research only** | P1 | Compare state vocabulary against ACP events; test blocked/done/idle mapping as display only | Screen state never authorizes approvals; socket/plugin control excluded unless a new ADR accepts the trust model |
| AgentBridge | Retention fork pin in `docs/sources.md`; re-pin before work | MIT | Bridge/session concepts | **Research only** | P2 | Inventory exact modules and import tree before any decision | No reuse until module boundaries and tests are proven smaller than reimplementation |
| Orkestra | Retention fork pin in `docs/sources.md`; re-pin before work | Apache-2.0 | Orchestration concepts | **Research only** | P2 | Inventory workflow/state model and failure modes | No orchestration core import; AgentDock task state machine remains authoritative |
| Nx affected graph | Research pin in `docs/sources.md` | MIT | Affected project/test selection | **Reimplement** | P2 | Prototype affected-check selection from changed paths and task graph | Selection is advisory until evidence shows it cannot skip required safety checks |
| Jujutsu | Research pin in `docs/sources.md` | Apache-2.0 | Operation log, undo, conflict model lessons | **Research only** | P3 | Compare operation-log concepts with AgentDock event store | No VCS replacement; Git/GitHub compatibility remains the product boundary |
| OpenCode | Market harness candidate; re-pin before work | Open source; verify at pin | Provider-agnostic agent/server patterns | **Research only** | P2 | Study server/session boundaries and provider abstraction | No server/agent-loop import; ACP adapters remain the runtime boundary |
| Goose / Octos / Aether internals | Pinned research rows in `docs/sources.md` | Apache-2.0 / MIT | Native-agent, context, remote workflow lessons | **Research only** | P3 | Extract design notes only | No provider/context/agent internals copied without a native-agent ADR |
| Cline/Roo/Gemini checkpoint patterns | Market harness candidates; re-pin before work | Verify at pin | Checkpoint/rewind UX and failure cases | **Reimplement** | P2 | Design checkpoint evidence around Git/worktree state, not hidden file snapshots | Rewind cannot replay side effects; checkpoint restore shows diff and approval state |
| Aider repo-map/edit formats | Market harness candidate; re-pin before work | Verify at pin | Repo-map and edit-format lessons for future native agent | **Research only** | P3 | Compare edit failure modes against ACP runtime outputs | No native agent loop until product scope changes |
| Copilot SDK/runtime | `microsoft/copilot-sdk` research row in `docs/sources.md` | MIT for SDK source; bundled runtime terms not reviewed | Possible SDK-backed Copilot runtime | **Research only** | P2 | Complete Issue #17 licensing/redistribution review first | No dependency until runtime artifact terms, update channel, and auth boundary are documented |
| Claude/Codex/Cursor/Copilot proprietary internals | Closed or vendor-controlled surfaces | Proprietary / vendor terms | UX and safety expectations only | **Excluded** | P0 | Use public docs and observable behavior only | No source, assets, prompts, or internal protocol scraping copied into AgentDock |
| Forge | `Adulari/forge` pinned in `docs/sources.md` | AGPL-3.0-only | None under current licensing posture | **Excluded** | P0 | None | No code or line-by-line adaptation without explicit licensing decision |

## Scoring rubric for the next tranche

Score each candidate before a spike. A high score means "worth a spike", not
"approved to copy".

| Criterion | 0 | 1 | 2 |
| --- | --- | --- | --- |
| Boundary | Imports a foreign app/core | Imports a subsystem with adapters | Published package or small standalone module |
| License | Copyleft/proprietary/unknown | Permissive but NOTICE/runtime terms unclear | Permissive with clear files and notices |
| Tests | No portable tests | Tests exist but need heavy harness | Tests or fixtures port with the module |
| Security fit | Bypasses policy/evidence | Needs wrappers to restore policy | Preserves Rust policy, approvals, no-replay |
| Maintenance | Upstream inactive or huge | Active but fast-moving | Active, versioned, security fixes reachable |
| Product fit | Nice-to-have breadth | Helps a planned milestone | Blocks Alpha or a safety gate |

Spike rule: if Boundary + Security fit is below 3, do not copy. Reimplement,
use a protocol, or drop the candidate.

## Migration PR checklist

A migration PR must include the `docs/sources.md` template plus these
verification fields:

- Candidate row from this matrix and the score that justified the spike.
- Exact source SHA/path list, one row per copied file or dependency.
- Import-tree diff before/after, including transitive licenses.
- Feature map for the user-visible behavior being preserved or added.
- Negative tests for the failure mode the candidate is supposed to prevent.
- Implicit state machine inventory for any touched Task/Session/Approval/
  Worktree/Check/PR/CI flow, including forbidden transitions and restart or
  cancellation paths. If TLA+/TLC is used, include bounds, fairness
  assumptions, exercised preconditions, counterexample traces, and the
  model-to-runtime mapping.
- Evidence bound to SHA/tree/toolchain/commands; agent summaries are not
  evidence.
- Clean-context review result: reviewer session had no implementation-context
  pollution, reviewed the diff and evidence independently, and explicitly
  passed or blocked merge.
- Rollback path: feature flag, facade swap, dependency removal, or revert
  commit that does not replay side effects.
- Upstream tracking owner and cadence for security fixes.

## Non-goals

- Forking Herdr, Orca, OpenCode, or another harness as AgentDock's mainline.
- Copying a whole agent loop to avoid ACP adapter work.
- Treating terminal screen state, plugin output, or model self-report as
  approval authority.
- Importing AGPL or proprietary code under a permissive-looking wrapper.
- Claiming a refactor is cleaner, faster, or safer without the observable
  check named in the PR.
