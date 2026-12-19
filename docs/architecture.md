# Technical Architecture

Status: Proposed; implementation may refine these interfaces.

## Component boundaries

```mermaid
flowchart TB
    UI["Tauri 2 desktop + React/TS"]
    CORE["Rust orchestration: Tasks, Sessions, Events"]
    ACP["ACP client / adapter capability registry"]
    WF["Workflow state machine & durable executor"]
    POL["Policy / approval gate"]
    GIT["Git/Worktree + GitHub integration"]
    DB[("SQLite")]
    RUNTIME["Claude Code / Codex / Octomind"]
    REMOTE["Remote Rust worker over SSH"]
    UI --> CORE
    CORE --> ACP
    CORE --> WF
    CORE --> POL
    CORE --> DB
    WF --> GIT
    WF --> REMOTE
    ACP --> RUNTIME
```

The UI does not launch arbitrary shell commands. It calls typed Rust commands. All tool execution, approvals, task scopes and session transitions are mediated by the relevant backend boundary.

## Multilingual instruction and context boundary

The Rust host (Tauri 2 and `crates/*`; [ADR-0004](decisions/0004-rust-primary-backend.md)) will own a configurable [Language Policy / Context Composition Layer](architecture/language-policy.md): it resolves effective `zh-TW` / `en-US` preferences at Global → Project → Session → Task scopes, snapshots the policy version, composes bounded language overlays and records the capability status. The React frontend only renders UI strings and the settings UI through typed commands (`src/i18n/`, merged by PR #24, currently resolves preferences in the browser as a preview). Distinguish deterministic `uiLocale`, response `workflowLocale`, and generated-prose `artifactLocale`; initially support `zh-TW` and `en-US`. When an external ACP/SDK agent advertises compatible instruction capabilities, pass the effective language preference without replacing hidden system prompts or mutating Skills. Unavailable capabilities must be disclosed; raw tool output, code, commands, repository-specific instructions and backend permission rules remain intact. Session Sentinel's UI language updates must not trigger paid model calls. None of the backend part is implemented yet. See [Issue #18](https://github.com/ChiJiun/agentdock/issues/18).

## Runtime split

**External ACP agents:** Claude Code, Codex, Octomind, etc. remain owners of their proprietary/native prompt loops, model usage, context, internal tools and authentication. ACP capabilities are negotiated per adapter; no promise to override opaque model routing.

**AgentDock orchestration:** project/worktree selection, task history, UI timeline, approvals for host-controlled operations, independent review, CI flow, work scheduling and remote connectivity.

**Copilot SDK-backed adapter (research only):** evaluate the official MIT-licensed Rust Copilot SDK as a distinct integration path for the separately distributed Copilot Runtime and Copilot Fusion tiers. This does not grant control over Fusion's internal model orchestration or permission to copy the proprietary runtime source. Fusion tiers are provider-managed settings, not AgentDock model tiers ([ADR-0005](decisions/0005-model-tiers.md)). See [Copilot Fusion research](research/copilot-fusion.md).

**Optional native agent:** future extension only if ACP agents cannot satisfy cost routing/observability; never a prerequisite for the MVP.

## Rust module plan (initial)

- `apps/desktop`: Tauri host, typed IPC, window lifecycle.
- `crates/core`: domain IDs, task/session lifecycle, event bus.
- `crates/acp`: ACP client, subprocess supervision, adapter capability detection.
- `crates/store`: SQLite schema migrations, events, approvals, checkpoint references.
- `crates/policy`: operation classification and mandatory approval gates.
- `crates/integrations`: Git and GitHub wrappers, careful command construction.
- `packages/ui`: React shell, session timeline, diffs and approvals.
- `apps/worker`: later remote worker.

Crate boundaries remain provisional: start with the fewest practical modules, split after real use.

## Data entities

| Entity | Fields (initial contract) |
| --- | --- |
| `Project` | id, name, local_path, remote_origin, environment_id |
| `Task` | id, project_id, objective, state, issue_url, branch, worktree |
| `Session` | id, task_id, adapter_id, external_session_id?, capability_snapshot, state |
| `Event` | id, task_id, session_id?, kind, created_at, payload_redacted |
| `Approval` | id, task_id, operation_fingerprint, scope, result, expires_at |
| `Check` | id, task_id, name, command, exit_code, artifact_path, state |
| `Usage` | id, session_id, provider, model, input/output/cache_tokens?, estimated_cost?, source |

`Task != Session`. Multiple implementation/review/repair sessions may belong to one task.

## Task state machine

```text
Queued → Preparing → Running → Verifying → Review → PR → CI → Complete
                          ↘ AwaitingApproval → Running
                ↘ Interrupted / Failed / Cancelled / Paused
```

- Persist state transitions before reporting completion.
- A tool with side effects must have a stable fingerprint/idempotency handling.
- Never automatically replay `git push`, PR creation, merges, database writes or destructive commands after a crash.
- Separate **history restore**, **agent reattach** (adapter-dependent) and **task resume**.

## ACP protocol boundaries

ACP stable v1 is the first target; v2 was published as a draft in July 2026. Negotiate features rather than assuming version-specific resume semantics. Consult the official Rust SDK and compatibility kit.

- Launch scoped agent process with sanitized environment.
- JSON-RPC initialize, capability discovery, authentication prompt handoff, session/new, prompt/update, cancel; session/load only when advertised.
- Never pass API tokens through the UI event log.
- Apply backpressure and bounded event retention; prevent infinite streaming.
- Provide a mock ACP agent for deterministic CI.

## Security model

- Tauri capabilities narrow the frontend exposure; **custom Rust commands still must enforce authorization**.
- Explicit workspace path checks (including symlink resolution), process environment allowlist, no secret logging.
- Approval for push/merge/destructive config/branch operations. No implicit approval from an LLM message. *Note 2026-12-18: in the `skip_confirmations` approval mode the backend approves on the user's advance authorization and records each approval; an LLM message still never approves ([ADR-0007](decisions/0007-approval-modes.md)).*
- Permissions and environment scopes should be reduced for delegate agents.
- Treat README, AGENTS.md, tool outputs and issue content as untrusted data unless user-approved as project instructions.
- SSH host key verification, restricted remote workspaces, bounded CPU/RAM/concurrency.

## Delivery & telemetry

- Local sessions run on the user's machine; remote sessions run in a separately managed worker with persistent journal.
- SQLite local cache for UI and canonical task data for local jobs.
- For remote jobs, remote worker is the authority; reconnect fetches events since last cursor and reconciles state.
- Log execution evidence but redact token/secret/process environment values.
- Cost accounting separates provider-reported, locally estimated and unknown values.
- No real-time claim about subscription remaining quota without a provider source.

## Testing strategy

Unit: model/state transitions, ACL/policy, token accounting, adapter capability parsing.
Integration: mock ACP JSON-RPC, SQLite migrations, Git worktree fixtures, process cancellation/restart.
E2E: Windows Tauri UI, real opt-in agents with fake/sandbox repos, denied approval, CI feedback, SSH reconnect.
Security: path traversal, symlink escapes, env leaks, replay of non-idempotent operations.
Performance: event-stream latency, memory, CPU, long transcripts; compared to fixed baseline.

References in [sources.md](sources.md).

## Repository enforcement boundary

Local validators and integration queues produce evidence bound to the task, head SHA, base SHA and validated tree. Operations that change those inputs invalidate the evidence. GitHub independently enforces main through the active "Protect main" ruleset, whose verification is tracked in [#55](https://github.com/ChiJiun/agentdock/issues/55). The [four GitHub forks](sources.md#upstream-source-retention) (weekly sync planned under #53) are isolated from the product dependency and release path.

## Agent-driven verification and evidence boundary (proposed)

See [source-backed verification workflow](research/agent-verification-workflow.md) and [Issue #66](https://github.com/ChiJiun/agentdock/issues/66). AgentDock owns verification policy, project-local feature maps, process-safe launch/doctor/drive/cleanup, immutable evidence and independent review. ACP agents own their internal harness. A passing agent statement, model checker, mock, or UI screenshot alone never authorizes merge. Native runtime side effects and integration-tree SHA must be verified where relevant. Guardrails are derived from reproducible failures, with negative regression fixtures. Task/Session/Approval/Worktree/Check/PR/CI changes require an implicit state machine inventory before formalization. Formal verification is conditional on risk; TLA+/TLC is reserved for concurrent, restart, cancellation, retry or integration invariants and must map assumptions to implementation with exercised preconditions. Ambitious prompts are exploration aids only; performance, deletion, bug-fix and invariant claims must resolve to benchmarks, reachability evidence, property/regression tests or counterexample searches. Agent-written code follows a restrictive comment policy: no narration comments, but invariant and safety-boundary comments are required where code alone cannot state the rule.
