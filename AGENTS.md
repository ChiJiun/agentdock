# AgentDock project-specific agent instructions

- Read `README.md`, `docs/PRD.md`, `docs/architecture.md`, `docs/sources.md`, and the relevant open Issue before changing code.
- This is a **new independent product**, not an automatic rewrite of the entire Acpira fork.
- Prefer a minimal working vertical slice, with explicit acceptance tests and rollback.
- Prioritize Windows usability, Rust/Tauri process safety, ACP compatibility and event-sourced observability.
- **Do not copy** third-party source files without exact source commit/path, license/NOTICE review, dependency audit, and an Issue/PR explaining why protocol integration is insufficient.
- Never copy Claude/Anthropic proprietary source or brand assets. UX may be inspired by interaction patterns.
- Do not import AGPL-3.0 Forge source or adapt it into project files without explicit licensing decision.
- Respect ACP external agent runtime ownership: no fake subscription quota metrics, no hidden model or tool interception.
- Support `zh-TW` and `en-US` throughout agent-facing output where the chosen adapter allows it; read `docs/architecture/language-policy.md`. Do not rewrite raw Skill, CLAUDE.md or AGENTS.md content just to localize. Localizing prose must not alter code identifiers, logs, tool permissions or safety instructions.
- Privileged tool operations and scope restrictions belong in Rust/backend policy; do not rely only on Prompt or frontend control.
- No automatic merge, destructive Git operations, deployment or production side effects unless explicitly approved.
- Do not read or print `.env`, credentials, SSH private keys or access tokens.
- Working in an environment with other services: no system package upgrades, systemctl, firewall changes or unrelated container operations.
- After editing, inspect diff and run targeted tests/build/lint. Clearly distinguish implemented vs tested.
- Prefer feature branches + PRs; main should remain a stable documentation baseline.

## Verification and code quality

- Verification claims must bind evidence to SHA/tree, toolchain, commands and observed side effects. An agent statement, mock, model-checker run or screenshot alone is not merge proof.
- Ambitious prompts are exploration aids only. Speed, deletion, bug-fix and invariant claims must resolve to benchmarks, reachability evidence, property/regression tests or counterexample searches.
- Turn repeated failures into guardrails in this order: type/API/architecture constraint, lint/static check, regression or property test, runtime check, then AGENTS.md reminder. Include a negative fixture where practical.
- Quality terms in issues must map to observable checks. Watch for vacuous truth: a test or proof that passes because its precondition was never exercised is not evidence.
- For Task/Session/Approval/Worktree/Check/PR/CI changes, inventory implicit state machines before formalizing them; use TLA+/TLC only for concurrent, restart, cancellation, retry or integration invariants with exercised preconditions and model-to-runtime mapping.
- Comments default to none. Allow only why, invariant, safety-boundary, protocol-quirk or external-bug comments linked to an ADR, issue or test; delete stale comments in the same diff.
- Keep detailed rationale in docs/ADRs/issues. This file should stay short enough that agents actually follow it.
