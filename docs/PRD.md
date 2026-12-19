# AgentDock Product Requirements (PRD)

Status: Proposed · 2026-11-17 · Owner: ChiJiun

## 1. Problem

Coding agents can already implement code. The friction is managing many projects and sessions, reviewing changes, comparing models, controlling permissions, dealing with quota failures, and keeping long-running work reliable. Switching among Claude Code, Codex, GitHub, terminals and a remote Linux machine fragments the workflow.

## 2. Product vision

An original desktop workbench with **Claude Code Desktop-inspired interaction patterns**: choose a repository, spawn or resume an isolated session, steer an agent through a clear streaming timeline, inspect diffs and test evidence, and safely promote changes through a PR.

This product is not a Claude/Anthropic clone and should not copy protected assets or branding.

## 3. Primary persona & environments

- Developer with concurrent research, backend and open-source projects.
- Windows 10/11 desktop and WSL; occasional Linux VM. Linux Desktop and macOS can come later.
- Existing agent subscriptions may be used through their native CLIs. An API-key-driven native agent is optional.
- Remote VM is resource-constrained and also hosts other services: conservative concurrency and isolation are required.

## 4. Jobs to be done

1. Start a coding task from a local Git repository or GitHub Issue in <=3 deliberate actions after initial setup.
2. See all running, blocked, completed and interrupted sessions in a unified sidebar.
3. Prevent parallel sessions from accidentally editing the same workspace: prefer worktree-per-task.
4. See tool calls, diffs, tests, approvals and PR/CI states without losing chat context.
5. Assign separate agents for implementation and independent review.
6. Continue remote work after the desktop UI disconnects, without replaying non-idempotent operations.
7. Track per-task API cost where measurable; indicate subscription quota as unknown when the provider does not expose it.

## 5. UX information architecture

- **Home**: recent repositories, active/awaiting-approval tasks, recent failures and resumable work.
- **Project**: repository metadata, branches, worktrees, tasks and sessions.
- **Session**: model/agent label, conversation stream, tool events, plan, approval prompts, task status, steer/cancel.
- **Review drawer**: changed file list, diff, tests, reviewer findings, comment-to-agent.
- **GitHub**: Issue/PR links, checks, remote status; do not auto-merge. *Note 2026-12-18: "do not auto-merge" holds by default; in the `skip_confirmations` approval mode a merge is approved in advance by the user and recorded per request ([ADR-0007](decisions/0007-approval-modes.md)). Approving a merge in skip mode is P4-8 D10, a coordinator decision the owner can overturn; alpha implements no merge.*
- **Settings**: agent adapters, accounts, providers, workspace scopes, budget, optional SSH targets.
- **Session Sentinel (navigation bell)**: cross-project attention inbox with concise event-derived summaries, decision prompts, and navigation to the relevant session. Inspired by the existing Acpira fork's notification bell / Ctrl+K switcher PR #7, expanded into an evidence-driven Monitor; see [Issue #15](https://github.com/ChiJiun/agentdock/issues/15).

Design pattern: left sidebar / primary session / collapsible right evidence panel. Terminal and editor are embedded or delegated to the developer's IDE; do not build a full IDE in MVP.

## 6. Functional requirements and versions

### All versions — full-workflow language control (zh-TW / en-US)

AgentDock must support **switching the language of the entire developer-facing workflow**: UI, agent explanations, task plans, advisor/subagent/reviewer prompts, skill output styles, GitHub PR/Issue narratives, CI explanations and Session Sentinel updates. This is separate from source code language, which should not change because a UI locale changed. Initial locales: Traditional Chinese (Taiwan, `zh-TW`) and English (`en-US`), with global/project/session overrides and an optional explicit per-task locale. Apply only through supported, trusted context APIs; do not silently rewrite external `SKILL.md`, `CLAUDE.md`, `AGENTS.md` or opaque vendor system prompts. Expose a capability-based `owned` / `confirmed` / `best-effort` / `unsupported` status per agent, and never report a language instruction as applied before the adapter confirms it. Resolution, policy snapshots, overlay composition and capability status belong in the Rust backend ([ADR-0004](decisions/0004-rust-primary-backend.md)); the React frontend only renders strings and the settings UI (PR #24 merged the UI part; the backend part is not implemented and has no task packet yet). Requirements and safety tests: [Language Policy](architecture/language-policy.md), [Issue #18](https://github.com/ChiJiun/agentdock/issues/18).


### MVP — usable, safe desktop client

- Project picker, persisted recent project list, git branch/status.
- Two working ACP adapter configurations, including support for a mocked adapter in CI.
- Live agent output + typed tool event timeline; start, cancel, recover persisted UI history.
- Capability-based feature display: never claim external agent session resume if unavailable.
- Approval prompt with deny/approve; enforcement on actions the workbench controls.
- Local Git diff and test results; no automatic push. *Note 2026-12-18: no automatic push by default; in the `skip_confirmations` approval mode a push is approved in advance by the user and recorded per request, except AgentDock's own `default_branch_push` (X1); for an agent's own ordinary `git push` in a `pr_required` project AgentDock tries to show a card (X2, best effort) ([ADR-0007](decisions/0007-approval-modes.md)).*
- SQLite schema with migrations for projects, tasks, sessions, events and approvals.
- Basic Windows installer/dev flow, logging, accessible keyboard navigation, dark/light themes.
- Session Sentinel preview UI: bell count represents **human-required decisions**, not ordinary active agents; grouped items navigate to sessions. In the MVP preview, summaries are deterministic and demo-labelled. Live summaries require trusted event sources and policy-controlled decisions.

### V1.0 — complete SDLC & remote execution

- Worktree-per-task, naming rules, safe cleanup with explicit confirmation.
- Issue → Plan → Branch/Worktree → Implementation → Verify → Independent Review → PR → CI.
- GitHub authenticated operations with least privilege and audit trail.
- Rust remote worker over authenticated SSH with durable task state and reconnect semantics.
- Clear distinction between view restoration, actual agent session reattach, task resume.
- Per-task usage metrics when exposed by adapters/providers.
- Opt-in OS notifications for approvals / completion.
- Task profile per-session tool toggles through ACP only, stored in AgentDock's local settings (a repo-supplied profile needs the trust gate and user confirmation): MCP subset, system prompt `append`, config options set only to values the user sets or a tier the user selected, including an ADR-0005 downgrade (through the ACP methods `session/set_config_option` and `session/set_mode`; launch arguments the user configures are passed as they are), and extra folders, each shown as available or unavailable from the agent's advertised capabilities. Knowledge folders (an Obsidian vault, graphify output) tell the agent where to read; they are **not a security boundary**: AgentDock cannot make an attached folder read-only, so a user who needs it protected should attach a read-only copy or use operating-system permissions or git. Attaching a folder outside the task's worktree does not change AgentDock's decision on any request that reaches it other than `fs/read_text_file`: permission path checks, terminals, check commands and the session working directory keep using only the task's worktree scope, and AgentDock itself uses the folder only for the pre-send scan and `fs/read_text_file`. Sending the folder can still widen what the agent does there without asking (Claude Code, for example, reads there without asking, and in `acceptEdits` mode edits there without asking); AgentDock cannot see or stop that. Every check on a knowledge folder compares canonical paths and is repeated on every use (each send and each `fs/read_text_file`; the best-effort checks B3–B5 excepted); on any mismatch the folder is refused and dropped. These checks cover the folder path itself; links already inside the folder are not checked, and whether the agent follows them depends on the agent. A folder inside the task's own worktree can be attached, but not the worktree itself or its parents. Registered project source roots (including the main checkout), other tasks' worktrees, AgentDock's app data (except inside the current task's worktree), agent settings folders such as `~/.claude` and credential folders such as `~/.ssh` cannot be attached, nor can a folder inside one of them, a parent of one, the home directory itself, any drive root, or a UNC or device path. So a knowledge folder that exists only in the main checkout and is not tracked by git (for example a git-ignored `graphify-out/`) has to be regenerated inside the worktree or kept outside the workspace. The agent runs as the same user as AgentDock and can still change AgentDock's own records with its own tools. Before a knowledge folder is sent to the agent, AgentDock lists the agent settings files inside it (for example `.claude/skills/`, `.claude/agents/`, `AGENTS.md`) and asks the user to confirm, because the agent may load settings from it that let tools run without asking; detection uses fixed rules and can miss files, so a confirmed folder can still contain settings the user was not shown. For a knowledge folder inside the worktree, best-effort checks only: AgentDock refuses its own `fs/write_text_file` into a knowledge folder, rejects a `terminal/create` whose working directory is inside one, and labels permission requests whose reported locations point into one; each can be bypassed. A knowledge MCP server (for example an Obsidian MCP server or `graphify-mcp`) is chosen by the user and run by the agent and may have write tools. No knowledge-source indexer. Agent-owned skills, memory files and subagents are shown read-only, not switched by AgentDock. Per-agent behaviour needs a spike first. What is and is not guaranteed, with the mechanism and test for each promise: [ADR-0006](decisions/0006-session-tool-toggles-and-knowledge-sources.md), "Guarantees and limits".
- Event-driven Session Sentinel summary store: classify actionable tasks, deduplicate repeated status events, concise next actions, stable evidence links, and revalidate decisions before execution. UI polling must not trigger model calls.

### V1.x — cost-aware autonomous orchestration

- Role-based executor/explorer/advisor/reviewer/progress model configuration.
- Manual advisor, then policy-constrained automatic escalation; no unbounded recursion or retries.
- Event-driven background status reporting; polls should not incur model fees.
- Token/cache statistics and controllable API budgets; subscription quotas marked unknown.
- Scheduler, bounded concurrency, resume on provider throttling, explicit task deadlines.
- Orchestration beyond `single` follows the orchestration axis of [ADR-0005](decisions/0005-model-tiers.md) (an explicit `parallel` switch with a visible cost warning; no hidden routing; automatic escalation only as the bounded V2 option). [Copilot Fusion research](research/copilot-fusion.md) (Single, Cascade, Critique) is background for that axis. Provider-owned Fusion tiers may be offered only through a supported SDK adapter and labelled provider-managed. Do not claim vendor internals are configurable.
- Objective benchmarks comparing baseline with orchestrated agent configurations.

## 7. Non-functional requirements

- No hidden tool execution or secret exfiltration. Scope tools to allowed workspaces.
- UI closure must not silently cancel *remote, explicitly persistent* work; local process lifecycle should be explicit.
- After crashes, task timeline remains readable and pending approvals are not silently bypassed.
- State transitions recorded to durable storage, with stable task IDs and structured event types.
- Adapter-specific capabilities and failure states exposed without misleading UX.
- Avoid runtime versions that unnecessarily require heavyweight system-wide modifications.
- Accessibility: keyboard-first navigation and labels, non-color-only status cues.

## 8. Product exclusions for MVP

- Reimplementing Claude Code, Codex, or Octomind internals.
- Full IDE or cross-platform mobile client.
- Autonomous merge to protected/default branches. *Note 2026-12-18 ([ADR-0007](decisions/0007-approval-modes.md)): in the user's explicit `skip_confirmations` mode AgentDock can merge a PR to the default branch without a per-request confirmation (recorded per request; alpha implements no merge, so this can only trigger from V1). AgentDock's own guarded push to the default branch (P2-11 `default_branch_push`) is human-approved in every mode (mechanism: `HUMAN_ONLY_KINDS` and the exclusion in store rule M3; the test arrives with P2-11 PR 8a, before then the kind does not exist); an agent's own force push and (from V1) its own push to the default branch in a tier-0 `direct` project are approved in skip mode (owner decision O8, ADR-0007 §4).*
- Guaranteed 24/7 cloud infrastructure or exact subscription quota measurement.
- Rebranding or copying proprietary Claude UI artwork/assets.

## 9. Success gates

- Two independently configured agents can complete a scripted task end-to-end.
- Concurrent tasks in distinct worktrees cannot accidentally overwrite each other. *Note 2026-12-18 ([ADR-0007](decisions/0007-approval-modes.md)): this guarantee holds in the `ask` and `auto` approval modes; in `skip_confirmations` a tool permission request that writes outside a task's worktree, including into another task's worktree, is approved and recorded.*
- Denied tool action does not execute, including after UI reload.
- Session timeline survives desktop restart; unavailable agent resumption is shown explicitly.
- One human-approved Issue → PR → CI demonstration with logs. *Note 2026-12-18: this demonstration is run in `ask` or `auto` mode; `skip_confirmations` ([ADR-0007](decisions/0007-approval-modes.md)) is recorded per request but is not the basis of the human-approval claim.*
- No unsupported claims about real remaining subscription quota.

See [roadmap.md](roadmap.md) for sequencing and concrete tests.

## Delivery and provenance

[The capability plan](research/agentdock-capability-map.md) tracks Alpha, V1, V2 and Later under [#52](https://github.com/ChiJiun/agentdock/issues/52). Alpha focuses on the Windows self-hosting gate in [#51](https://github.com/ChiJiun/agentdock/issues/51). Source retention uses the [four GitHub forks](sources.md#upstream-source-retention) (weekly sync planned under [#53](https://github.com/ChiJiun/agentdock/issues/53)).
