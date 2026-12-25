# ACP adapter capability detection and compatibility

Status: Proposed with [ADR-0003](../decisions/0003-task-session-event-contracts.md). Schema: `CapabilitySnapshot`, `LaunchMethod`, `Provenance`.

## Verified sources

Field and method names below were checked against the official artifacts, not written from memory:

| Source | Revision checked (2026-11-17) | What was read |
| --- | --- | --- |
| [agent-client-protocol](https://github.com/agentclientprotocol/agent-client-protocol) | `4aab69b4e6bcb53965ff5b1141d2f04a62a25c6c` (2026-11-16) | `schema/v1/schema.json` and `schema/v1/meta.json` (`meta.json` only says `"version": 1`; the v1 schema release `1.32.0` comes from `schema/v1/Cargo.toml` and `CHANGELOG.md`), `schema/v2/schema.json` + `meta.json` (`2.0.0-alpha.16`), `agent-client-protocol-schema/src/v1/agent.rs` (Rust crate `agent-client-protocol-schema` `1.18.0`), `docs/announcements/acp-v2-draft.mdx` |
| [ACP v1 Session Setup](https://agentclientprotocol.com/protocol/v1/session-setup) | page as served on 2026-11-17 | semantics of `session/load`, `session/resume`, `session/close` |
| [ACP Rust SDK](https://github.com/agentclientprotocol/rust-sdk) | `6a4a95cabed1b5307651a19771c20b91bb6566ea` (same commit as `docs/sources.md`) | workspace `Cargo.toml` (crate `agent-client-protocol` `5.3.0`, pins `agent-client-protocol-schema = "=1.18.0"`), `README.md` (`Client.v1()` / `.v2()`, `agent_client_protocol::v1` / `::v2`, `unstable_protocol_v2` feature) |

Re-verify these before implementing #4/#M2; ACP v1 keeps adding optional capabilities (it is at schema 1.32 with many `unstable_*` features).

## ACP v1 facts the contract depends on

- `initialize` request: `protocolVersion` (uint16), `clientCapabilities`, `clientInfo?`. Response: `protocolVersion`, `agentCapabilities`, `authMethods`, `agentInfo?`. If the agent answers a version the client does not support, the client should disconnect.
- `agentCapabilities` (v1): `loadSession` (bool, default false), `promptCapabilities {image, audio, embeddedContext}`, `mcpCapabilities {http, sse}`, `sessionCapabilities {list, delete, additionalDirectories, systemPrompt, resume, close}` (each optional object; omitted or `null` = not supported, `{}` = supported), `auth {logout}`.
- Baseline every v1 agent must support: `session/new`, `session/prompt`, `session/cancel`, `session/update`.
- `session/load` (only if `loadSession: true`): the agent **replays the whole conversation** as `session/update` notifications and responds only after the replay. Live-only `notice` updates are not replayed.
- `session/resume` (only if `sessionCapabilities.resume`): restores context **without** replaying history.
- `session/close` (only if `sessionCapabilities.close`): cancels ongoing work and frees resources; idempotent — clients should treat error `-32002` as a successful close.
- Clients MUST NOT call `session/load`, `session/resume`, `session/close` (or send `additionalDirectories` / `systemPrompt`) unless advertised.
- `session/prompt` response: `stopReason` ∈ `end_turn`, `max_tokens`, `max_turn_requests`, `refusal`, `cancelled`. After `session/cancel` the agent MUST return `cancelled`, and the client MUST answer every pending `session/request_permission` with outcome `cancelled`.
- `session/request_permission`: `sessionId`, `toolCall`, `options[] {optionId, name, kind}`; `kind` ∈ `allow_once`, `allow_always`, `reject_once`, `reject_always`; outcome `selected {optionId}` or `cancelled`.
- `usage_update` session update: `used`, `size` (context window tokens), optional `cost {amount, currency}` where `currency` may be an ISO 4217 code or another unit such as `credits`. There is no quota or remaining-allowance field in ACP v1.
- `McpServerStdio.env` and `McpServerHttp.headers` carry secrets; ToolCall `rawInput` / `rawOutput` are arbitrary agent data.

## Detection algorithm

For every agent **process** (initial launch and every reattach):

1. Spawn with a sanitized environment (allowlist) in the task worktree.
2. Send `initialize` with `protocolVersion: 1` (or `2` only when the adapter's `acp_v2_draft` flag is on — see below) and AgentDock's `clientCapabilities`.
3. Record `session.capabilities_detected` with a `CapabilitySnapshot` **before** using any optional method:
   - `acp_agent_capabilities`: the raw object minus every `_meta` key (diagnostics only; logic never reads it).
   - `features`: booleans derived *only* from advertised fields (table below). Missing, `null`, malformed → `false`. Never inferred from `agentInfo.name`, adapter id, version strings or documentation.
   - `client_advertised`: what AgentDock offered (`fs`, `terminal`, ...).
   - `unstable_opt_ins`: unstable ACP features explicitly enabled for this adapter in settings (empty by default; no unstable feature is required by this contract).
4. Gate every optional call on the snapshot of the **current** process. A snapshot from a previous process only decides whether a reattach is worth *attempting*; the new process's snapshot decides whether it is allowed.

| `features.*` | ACP v1 source |
| --- | --- |
| `load_session` | `agentCapabilities.loadSession == true` |
| `resume_session` | `agentCapabilities.sessionCapabilities.resume` is an object |
| `close_session` | `sessionCapabilities.close` is an object |
| `list_sessions` | `sessionCapabilities.list` is an object |
| `delete_session` | `sessionCapabilities.delete` is an object |
| `additional_directories` | `sessionCapabilities.additionalDirectories` is an object |
| `system_prompt` | `sessionCapabilities.systemPrompt` is an object |
| `prompt_image` / `prompt_audio` / `prompt_embedded_context` | `promptCapabilities.image` / `.audio` / `.embeddedContext` |
| `mcp_http` / `mcp_sse` | `mcpCapabilities.http` / `.sse` |
| `logout` | `agentCapabilities.auth.logout` is an object |

`validate_fixtures.py` accepts only `track: v1_stable` snapshots and rejects `track: v2_draft` outright (the v2 derivation below is a plan, not a checked rule). For `v1_stable` it re-derives every `features.*` value from `acp_agent_capabilities` with exactly this table and rejects a snapshot that disagrees or that still contains a `_meta` key. A snapshot can therefore not claim `resume_session` (and unlock `S20` with `launch_method: resume`) unless the raw capabilities advertise it.

## What the UI may claim

| UI claim | Allowed only if |
| --- | --- |
| "History available" (timeline) | Always — this is local history restoration from AgentDock's own event log, not the agent's memory. |
| "Reconnect to agent session (with history replay)" | `features.load_session` and an `external_session_id` is stored. |
| "Reconnect to agent session" | `features.resume_session` and an `external_session_id` is stored. |
| "Agent session cannot be reconnected; restart with summary" | Neither of the above. This is the default. |
| Close agent session | `features.close_session`; otherwise AgentDock cancels the turn and terminates the process. |
| Attach images / audio / embedded resources | Corresponding `prompt_*` feature. |
| Permission mode set by AgentDock | The session's latest `session.config_reported` carries `requested_permission_mode` and it equals the reported `permission_mode` value. |

A reattach can still fail (the agent's own storage may be gone). That is `S03 starting → failed (attach_rejected)`; AgentDock then offers task-level restart. It never pretends the reattach worked.

## Launch methods

| `LaunchMethod` | ACP call | Notes |
| --- | --- | --- |
| `new` | `session/new` | Always available. Used for first launch and for task-level restart (new `session_id`, `supersedes_session_id`, optional `handoff_summary_id`). |
| `load` | `session/load` | Same AgentDock `session_id`, new process. Notifications received before the response are written with `provenance: acp_replay`. If AgentDock already has that history locally, it may store only a count; it never re-executes or re-approves anything seen in a replay. |
| `resume` | `session/resume` | Same AgentDock `session_id`, new process, no replay. |

## ACP v1 to AgentDock event mapping

| ACP v1 | AgentDock |
| --- | --- |
| `initialize` response | `session.capabilities_detected` |
| `session/new` / `load` / `resume` success | `session.state_changed starting → idle (session_ready)` with `external_session_id` |
| `session/new` / `load` / `resume` `modes` / `configOptions` and `initialize` `agentInfo` | `session.config_reported{trigger: session_ready}` (permission mode, model, effort, agent version; a value the agent does not report is `unknown`), written in the same transaction as, and immediately before, `starting → idle (session_ready)` |
| `session/prompt` request | `session.prompt_submitted` then `idle → active` |
| `session/prompt` response `stopReason` | `active → idle (turn_ended, stop_reason)` |
| `session/cancel` | Caused by a user/orchestrator command; result arrives as `stop_reason: cancelled` |
| `session/update` `agent_message_chunk` / `agent_thought_chunk` / `user_message_chunk` | `session.message_delta` (coalesced; channel `agent_message` / `agent_thought` / `user_message`) |
| `tool_call` / `tool_call_update` | `session.tool_call` (`rawInput`/`rawOutput` → redacted artifact only) |
| `plan` | `session.plan_updated` |
| `usage_update` | `usage.reported` with `source: provider_reported`, `reporter: acp_usage_update`; `used/size` → `context_window`, `cost` → `cost{amount, unit, basis: reported}`; scope `cumulative` |
| `session/request_permission` | `approval.requested{source: acp_permission, operation_kind: tool_call, classified_kind}` → `active → awaiting_permission` → task `running → awaiting_approval`. `classified_kind` (`PolicyClass`) is computed by the Rust backend from the unwrapped command, path or URL, never from agent text; user-only classes cannot be approved by policy ([checkpoint-and-replay.md](checkpoint-and-replay.md)). Each option's `name` is kept, redacted. A request the backend treats as a question (P4-5a: `read_only` or `unclassified`, at least two options, all `allow_once`) carries `request_kind: question` and is resolved `answered` by the user. *Note 2026-12-18: "user-only classes cannot be approved by policy" holds in `ask` and `auto` modes; see [ADR-0007](../decisions/0007-approval-modes.md). After P4-8 PR 1a (store rule Q1) a question request is not closed by policy with `approved`, `denied` or `refusal: denied` in any mode; on main the store still accepts a policy `approved` of a `read_only` question.* |
| permission answer | `approval.resolved` (with `acp_outcome`) persisted **before** the JSON-RPC response is sent |
| `current_mode_update` / `config_option_update` | `session.config_reported{trigger: agent_update}` when one of the four values changes |
| `available_commands_update`, `session_info_update`, `notice`, `compaction_*` | Not part of the v1 contract. May be stored later as new event types (additive). `notice` is live-only and never part of history. |
| `fs/read_text_file`, `fs/write_text_file` client methods | Only `fs/read_text_file` and `fs/write_text_file`, and only for an adapter whose `client_fs` is on: executed by AgentDock in Rust inside the task's workspace scope, never silently. A path outside the scope or one that would need confirmation, a secret-file read and a protected-path write are refused (alpha has no approval card for them). A request that reaches AgentDock's handler while the session is in a prompt turn is normally recorded once as `session.client_method_handled`, allowed or refused. These are not recorded: (1) a write over 4 MiB, refused `-32602` by the ACP client before AgentDock's handler sees it; (2) requests still queued when the connection closes, answered `-32603` by the ACP client; (3) a request whose turn has already ended when it is handled (refused, nothing executed); (4) a request whose session leaves its turn before its record is appended (refused; a write already renamed in that window stays on disk and is logged); (5) a request whose record cannot be stored because the event store fails (refused; a write already renamed stays on disk and is logged); (6) every later request of that session after such a store failure (refused, nothing executed); (7) a write whose host process crashes after the rename and before the record is stored. Enforcement is issue #8; fixture 14 exercises both decisions. |
| `terminal/*` client methods (V1; not advertised in alpha) | Executed by AgentDock under host policy (path checks, approvals), never silently. A request whose class maps to an operation kind (`git_push`, `pr_merge`, `branch_delete`, `worktree_remove`, `destructive_command`, `external_write`; `pr_write` → `pr_create`/`pr_update`/`pr_comment`; `force_push` → `destructive_command`) runs only as an `Operation` with its own host-policy approval; other classes are recorded as `session.tool_call`. |
| JSON-RPC protocol error / malformed message | Session: `S13` `active → failed`, `S22` from `idle`, `S23` from `awaiting_permission`, `S24` from `suspended`, all with trigger `protocol_error`; while `starting` it is `S03 starting → failed` with `launch_failed` (no `protocol_error` edge). Task: if it is `running`, `T14 → interrupted{session_unavailable}` (`T09` while `preparing`). |
| process exit | `* → disconnected (process_exited)` |

**Honest scope (ADR-0002 APR-11).** An agent running in its own bypass or full-access mode (for example Claude Code `bypassPermissions`, Codex full access) sends no `session/request_permission` and executes its own tools; AgentDock cannot intercept or approve those, and the UI must label such a session as not policy-enforced (issue #26). The approval guarantees in this contract cover only what reaches AgentDock.

`allow_always` / `reject_always`: AgentDock records the selected option, but its own scope (`ApprovalScope`) is decided by host policy; selecting `allow_always` never creates a persistent AgentDock rule without a separate, explicit settings change. When a request offers no `reject_*` option, a refusal by the user or a rule, or its expiry, can only be answered with outcome `cancelled`; AgentDock then records `approval.resolved{state: cancelled, refusal: denied | expired}` so that the denial limit (P4-5b) counts it and does not take it for a turn cancel.

## v2 draft compatibility strategy

ACP v2 was published as a **draft** (2026-07-20; schema `2.0.0-alpha.16` at the checked commit). The announcement asks implementers to gate v2 behind version negotiation **and** feature flags, and to keep supporting v1 side by side. AgentDock follows that:

1. **Default is v1.** Every adapter starts with `protocolVersion: 1`. If the agent answers anything other than 1, AgentDock disconnects and reports "unsupported protocol version" (no guessing).
2. **Opt-in per adapter** (`acp_v2_draft` setting, off by default, not available in release builds until v2 is stable). With it on, AgentDock proposes `2`; if the agent answers `1`, the v1 path is used. `CapabilitySnapshot.track` records which one was used. Until the v2 mapping below is designed and checked, a `v2_draft` snapshot is not a valid fixture: the validator rejects it, and nothing in this PR claims that a v2 snapshot's `features` are trustworthy.
3. **The AgentDock contract is protocol-neutral.** Task/session states, `LaunchMethod`, `features.*`, `provenance` and approvals do not mention v1-only wire shapes. The v2 adapter is planned to map into the same events (none of this is checked by the validator):
   - v2 has no `session/load`; `agentCapabilities.session` (`{}`) makes `session/new`, `list`, `resume`, `close` baseline. Mapping: `features.load_session = false`, `resume_session = list_sessions = close_session = true` when `session` is advertised.
   - v2 `session/resume` with `replayFrom` replays history and ends with a `replay_complete` update. Updates before it are written with `provenance: acp_replay`; a resume without `replay_complete` is a truncated replay and must be flagged.
   - v2 `session/prompt` returns a `messageId`, not the end of the turn; completion comes from `state_update` (`idle` / `running` / `requires_action`). Mapping: `running` → `active`, `idle` → `idle (turn_ended)`, `requires_action` → attention `needs_reply`.
   - v2 permission requests carry their own `title`/`description` and a `subject`; they still map to `approval.requested{source: acp_permission}`.
4. **Known gap (not designed yet):** v2 `IdleStateUpdate.stopReason` is optional, but `session.state_changed` currently *requires* `stop_reason` on `turn_ended` (v1 always has one). Supporting v2 will need an additive schema change (e.g. allow omission or an explicit "not reported" value). Tracked as an open question in the ADR; nothing in v1 depends on it.
5. Enum values with a leading `_` (v2 extension convention) are not accepted by the v1 contract. A v2 adapter maps unknown values to the closest documented value or drops them, and logs a diagnostic.
