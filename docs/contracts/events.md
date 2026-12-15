# Event log: envelope, cursor, backpressure, retention

Status: Proposed with [ADR-0003](../decisions/0003-task-session-event-contracts.md). Schema: [`EventEnvelope`](schema/agentdock.schema.json) and the `*Payload` definitions.

## Commands vs events

The UI never writes events. It calls typed Rust commands (`create_task`, `resolve_approval`, `resume_task`, ...). The backend validates the command against policy and the state machine, then appends one or more **events** — immutable facts — in one SQLite transaction together with the projection update. Events are the only durable record of what happened; projections (`tasks`, `sessions`, `approvals`, ...) can be rebuilt from them.

## Envelope

```json
{
  "schema_version": 1,
  "id": "evt_01JDQ001000000000000000007",
  "authority_id": "local",
  "seq": 7,
  "occurred_at": "2026-11-17T02:00:07.000Z",
  "recorded_at": "2026-11-17T02:00:07.000Z",
  "project_id": "prj_…",
  "task_id": "tsk_…",
  "session_id": "ses_…",
  "type": "session.message_delta",
  "actor": { "kind": "adapter", "id": "claude-code" },
  "provenance": "live",
  "causation_id": "evt_…",
  "correlation_id": "op_… or trn_…",
  "redaction": { "policy_version": 1, "applied_rules": ["api_key"] },
  "payload": { "channel": "agent_message", "content": { "text": "… [REDACTED:api_key] …" } }
}
```

| Field | Rule |
| --- | --- |
| `id` | Prefixed ULID (`evt_` + 26 Crockford base32). Globally unique, stable across sync. |
| `authority_id` | The store that minted `seq`: `local`, or `remote:<name>` for a remote worker journal. |
| `seq` | The cursor. See below. |
| `occurred_at` / `recorded_at` | RFC 3339 UTC, millisecond precision. `occurred_at` ≤ `recorded_at`; `recorded_at` is non-decreasing in `seq` order. Ordering is by `seq`, never by timestamp. |
| `project_id`, `task_id` | Required for every event except `system.*` and `project.*`. `system.*` events carry neither (nor a `session_id`); `project.*` events carry `project_id` only (no `task_id`, no `session_id`, P2-9a); the schema rejects the others there. |
| `session_id` | Required for `session.*` and `usage.*`; optional for `approval.*` (host-policy approvals are task-scoped). |
| `type` | `<entity>.<past_tense_verb>`; closed enum per `schema_version`. |
| `actor` | Who caused it (`user`, `orchestrator`, `policy`, `adapter`, `integration`, `recovery`). `recovery` ⇔ `provenance: recovery`. |
| `provenance` | `live`; `acp_replay` (history re-sent by an agent during `session/load` — only `session.message_delta`, `session.tool_call`, `session.plan_updated`, only while that load is in progress, and only after a `session.capabilities_detected` of the process started for this load advertises `loadSession`); `recovery` (written by crash recovery). |
| `causation_id`, `correlation_id` | Optional links (the event that caused this one; the turn/operation it belongs to). |
| `redaction` | Always present. Payloads are redacted **before** they are written; there is no unredacted copy in the event store. |
| `tombstone` | Only on events of a deleted task, rewritten in place after `task.deleted` (`{reason: task_deleted, at}`); the payload is then `{}`. See Retention. |
| `payload` | Shape fixed by `type` (see catalog). Optional fields are omitted, never `null`. |

## Event catalog

Retention class: **D** = durable (kept for the task's lifetime, never compacted), **T** = transcript (payload may be compacted to an artifact), **E** = ephemeral (not stored; live stream only — none defined in v1).

| Type | Class | Notes |
| --- | --- | --- |
| `task.created` | D | First state `queued` (T01). Optional `adapter_id`: the adapter the user chose, so a restart relaunches the same one; events written before the field existed have none. |
| `task.state_changed` | D | `from`, `to`, `trigger`; `interruption` iff `to=interrupted`; `failure` iff `to=failed`; `return_state` + `approval_id` when entering `awaiting_approval`; `resume_phase` on resume paths (`T44` and `T05`–`T08`); never on a retry (`T47`), which restarts from `running`. `acceptance_ack{unverified_item_ids}` only on `T28` / `T29`, and required there, equal as a set to the items of the task's latest checklist that are not `passed`, whenever there is one: the user moves the task on knowing those items are unverified. `T28` (`review → pr`) is written by the user only. |
| `task.checkpoint_recorded` | D | See [checkpoint-and-replay.md](checkpoint-and-replay.md#checkpoints). |
| `task.outcome_acknowledged` | D | User viewed a `completed`/`cancelled`/`failed`/`interrupted` result; `method` = `opened`, `marked_reviewed` or `bulk_marked_reviewed` (bulk only for `completed`/`cancelled`, UX section 4). Drives attention. |
| `task.policy_updated` | D | User changed `auto_resume_policy`. Turning a flag off disarms an armed interruption; turning it on never arms one retroactively. |
| `task.deleted` | D | User deleted a `completed`/`cancelled`/`failed` task: `final_state`, `events_tombstoned`. See Retention. |
| `task.acceptance_recorded` | D | The task's acceptance checklist (`AcceptanceChecklist`, at most 64 items, unique `item_id`) after a change (P6-3). `change: defined`: the user sets or replaces the whole checklist while the task is `queued`, `preparing` or `running`, every item `failing` without `evidence`. `change: item_changed`: exactly the item `item_id` changes status, all other items stay as they were; the legal moves are `failing → claimed` by the `adapter` (no evidence; `claimed` satisfies nothing), `failing`/`claimed` → `passed` by the `user` (`evidence.user_confirmed_at`) or by the `orchestrator` (`evidence.check_id`: a `check.finished{passed}` of the task whose `name` equals the item's `check_name`, finished after the task last entered `verifying`), and any status → `failing` by the `user` or the `orchestrator` (no evidence). The `adapter` never marks an item `passed`. |
| `session.created` | D | `role`, `parent_session_id?`, `adapter_id`, `launch_method`, `supersedes_session_id?`, `handoff_summary_id?`. |
| `session.capabilities_detected` | D | `CapabilitySnapshot` for this process (after every `initialize`). |
| `session.state_changed` | D | See state machine. Carries ACP `stop_reason` on `turn_ended`; `outcome` when entering `closed`/`failed` (`failed` only with outcome `failed` or `cancelled`). |
| `session.prompt_submitted` | T | Turn start; `origin` = `user`, `orchestrator` or `handoff` (summary-seeded restart). |
| `session.message_delta` | T | Coalesced ACP `agent_message_chunk` / `agent_thought_chunk` / `user_message_chunk`. |
| `session.tool_call` | T | ACP `tool_call` / `tool_call_update` (status, kind, title, locations). `rawInput`/`rawOutput` never inline; only a redacted `raw_io` artifact. |
| `session.plan_updated` | T | ACP `plan` entries. |
| `session.summary_recorded` | D | Interruption / handoff / completion summary; `source` = `agent_generated`, `host_generated`, `user_written`. |
| `session.output_limited` | D | A per-turn output cap was hit; content truncated or turn cancelled (`turn_cancelled` requires `turn_id`; attention shows `output_limited`). `limit` is `max_turn_bytes`, `max_turn_events`, `max_message_bytes` or `redaction_fallback`; the last is not a size cap: cross-chunk redaction found no safe cut point, so the rest of that message was dropped (fail closed) and the event always carries `action: truncated`. The UI shows that the remainder of the message is hidden. |
| `session.result_acknowledged` | D | User viewed a finished session's result; `method` as above (bulk only for a `closed` session with outcome `succeeded`/`cancelled`). Only `opened` counts as seen for auto-archive. |
| `session.archived` / `session.unarchived` | D | UX archive (`docs/ux/states-and-indicators.md` section 5). `archived{by: auto}` and `unarchived{by: system}` only under the rules in [state-machines.md](state-machines.md#archiving-sessions); `unarchived{by: user}` marks the session restored. |
| `session.config_reported` | D | What the session's agent reports it runs with: `permission_mode`, `model`, `effort` and `agent_version`, each a `ConfigValue` (`reported` with `value` and `source`, or `unknown` with neither; never guessed), plus `requested_permission_mode?` (the mode AgentDock asked for with `session/set_mode`). Actor `adapter`. `trigger: session_ready` is written in the same transaction as, and immediately before, the session's `S02 starting → idle`; `trigger: agent_update` when a later `current_mode_update` / `config_option_update` changes a value, only while the session is `idle`, `active` or `awaiting_permission`. AgentDock never sets `model` or `effort`. |
| `session.client_method_handled` | T | One ACP client `fs/read_text_file` / `fs/write_text_file` request AgentDock executed (`decision: allowed`, `bytes?`) or refused (`decision: denied`, `deny_reason`), only while the session is `active` or `awaiting_permission`. Actor `orchestrator`. `path` is workspace-relative with `/`, or `[outside workspace]`, redacted. A write from a session whose role is `review` is always `denied` with `deny_reason: read_only_session`, and that reason appears on nothing else. The requests that leave no record are listed in [acp-capabilities.md](acp-capabilities.md#acp-v1-to-agentdock-event-mapping). |
| `session.denial_limit_reached` | D | The approval circuit breaker tripped for this session (P4-5b): `trip` (`consecutive` / `total`) names the limit reached, `consecutive` and `total` are the session's refusal counts then, `limits` the configured limits. Actor `orchestrator`; the session is `idle`, `active` or `awaiting_permission`; at most one per session. The task then moves to `interrupted{reason: denial_limit_reached}` (only from `running` or `awaiting_approval`, only by the orchestrator, never armed). A reviewer session's breaker trips only before its verdict. |
| `session.review_verdict_recorded` | D | The verdict the orchestrator parsed from a reviewer session's output (P8-3b): `verdict` (`mergeable` / `blocking` / `unparseable`), the `head_sha` the reviewer was briefed with, `blocking_count` and `suggestion_count` (0–50), `summary_id?` of the findings, `error` (why the output was `unparseable`; then both counts are 0). Actor `orchestrator`; `session_id` is a session whose role is `review`, not yet `closed` or `failed`; at most one per reviewer session. After that session's `session.denial_limit_reached` the verdict is only `unparseable` with `error: denial_limit`, and `error: denial_limit` needs one. A verdict never moves the task: `T28` is the user's. |
| `approval.requested` / `approval.resolved` | D | See ADR "Approvals". `return_state` only on blocking approvals; at most one blocking approval per task is pending. ACP permissions carry `operation_kind: tool_call` and the backend's `classified_kind`; each option may carry the agent's `name` (redacted). An approved but unused host-policy grant may later be `invalidated`. `request_kind: question` (ACP only, `classified_kind` `read_only` or `unclassified`, at least two options, all `allow_once`) marks the agent asking the user to pick an answer; only the user resolves it, as `answered` with the selected `allow_once` option, which authorizes nothing ([checkpoint-and-replay.md](checkpoint-and-replay.md)). `refusal` (`denied` by the user or a rule, `expired` by a timeout) marks a `cancelled` resolution of a permission request that offered no `reject_*` option, with the actors of the state it stands for, so the denial limit can count it. |
| `operation.recorded` / `.started` / `.succeeded` / `.failed` / `.outcome_unknown` / `.reconciled` / `.abandoned` | D | Non-repeatable side effects. `succeeded`/`failed` are written only by the `orchestrator` or `integration` that ran the operation (never by `adapter`, `policy`, `user` or `recovery`). `outcome_unknown` carries `cause` (`host_crash` by recovery, `killed` by the orchestrator; a started `pr_merge` is never killed). `abandoned` ends a never-started operation. See [checkpoint-and-replay.md](checkpoint-and-replay.md#non-repeatable-operations). |
| `check.started` / `check.finished` | D | Local or CI checks; logs go to an artifact. A result is written by `orchestrator` or `integration`; `outcome_unknown` only by `recovery`. |
| `usage.reported` | D | One `Usage` observation with its `source`. |
| `system.recovery_started` / `system.recovery_completed` | D | Bracket crash recovery; both are written by the `recovery` actor, which writes nothing outside the bracket. |
| `project.registered` | D | The user added a project (P2-9): `name`, `local_path` (absolute, canonical), `remote_origin?` (no userinfo), `environment_id` (`local` in alpha), `default_branch?`, and optionally `policy_tier` (`PolicyTier`, 0..4) together with `tier_basis` (`TierBasis`). Actor `user` only; at most once per `project_id`; among live projects `local_path` is unique. No `policy_tier` reads as tier 2. |
| `project.removed` | D | The user removed a project: empty payload. It hides the project from lists and new tasks (no `task.created` for it afterwards, and no retry of its `failed` tasks), deletes nothing on disk, keeps its events and tasks, and is not reversible in alpha. Actor `user` only; at most once, after its `project.registered`. |
| `project.policy_tier_changed` | D | The user changed a live project's tier: `from` (the current tier: the registered `policy_tier`, else 2, then the latest change), `to` (differs from `from`), `basis` (`TierBasis`: suggested and detector tier, `rules_version`, at most 32 evidence entries, truncation flags and the declaration file's `DeclarationState`). Actor `user` only: the store refuses every other actor on append. The effective tier is only ever the latest of these user events (or 2). |

Mapping from ACP v1 (`session/update` variants and methods) is in [acp-capabilities.md](acp-capabilities.md#acp-v1-to-agentdock-event-mapping).

## Cursor

- `seq` is assigned inside the same transaction that appends the event: `seq = last_seq + 1` under SQLite's single writer. It is **strictly increasing and gap-free per `authority_id`**. A gap therefore always means data loss or a bug, and a subscriber can detect it.
- `seq` fits in 53 bits (`≤ 2^53 − 1`) so TypeScript `number` stays exact. Rust uses `u64`.
- The cursor a client holds is the pair `(authority_id, seq)`; "give me everything after `seq`" is the only read-position API.
- Retention never removes a row from the sequence (see Retention), so `seq` stays gap-free even after compaction or task deletion (tombstones).
- Remote work: the remote worker is the authority and mints its own `seq`. The desktop stores a mirror keyed by `(authority_id, seq)` and never mints `seq` for a remote authority. Reconnect = request `after_seq` = last mirrored `seq`. User actions on remote tasks are commands sent to the worker, not locally appended events.

## Subscriptions and backpressure

Subscribers (UI windows, a future remote client) receive `StreamMessage`s (schema `StreamMessage`, not stored):

| `kind` | Meaning |
| --- | --- |
| `events` | A batch of envelopes in `seq` order plus `next_after_seq`. Batches are capped (proposal: 256 events or 512 KiB). |
| `heartbeat` | `head_seq` of the authority (proposal: every 15 s when idle) so a client can notice it is behind. |
| `lagged` | The subscriber's bounded buffer overflowed (proposal: 2,048 events). The live stream for it was dropped; it must page from the store from `resume_after_seq` and then resubscribe. Never silently skips events. |
| `retention_gap` | The requested cursor is older than what the store can serve in full (compacted transcript beyond `oldest_available_seq`). Durable events are still served; the client shows "earlier transcript archived". |

Producer side (ACP → store), in order of preference:

1. **Coalesce** streaming chunks: `agent_message_chunk` / `agent_thought_chunk` for the same turn and channel are merged into one `session.message_delta` per flush window (proposal: 100 ms or 16 KiB, whichever first). `coalesced_chunks` records how many were merged. State-changing events (`*.state_changed`, approvals, operations, checks, usage) are **never** coalesced or dropped.
2. **Cap** runaway output: per turn (proposal: 8 MiB of text or 20,000 events) and per message (1 MiB). On hitting a cap AgentDock records `session.output_limited` and either truncates (keeps reading, stores a marker) or sends `session/cancel` (configurable per adapter). The `redaction_fallback` limit value is written when cross-chunk redaction finds no safe cut point: the rest of that message is dropped (fail closed), always with `action: truncated`.
3. **Pipe backpressure**: if the writer queue is still full, AgentDock stops reading the agent's stdout. ACP has no flow control, so the OS pipe blocks the agent. This is acceptable because nothing is lost; `session/request_permission` answers are delayed, never auto-answered.

The UI never blocks the writer: slow UI subscribers get `lagged`, the store keeps going.

## Retention

| Class | Policy (proposal; configurable) |
| --- | --- |
| Durable | Kept as long as the task exists. |
| Task deletion | An explicit, confirmed user action on a `completed`/`cancelled`/`failed` task with nothing open: no operation `recorded`, `started` or `outcome_unknown` (reconcile first), no `pending` or approved-but-unused approval, and no live session. AgentDock appends `task.deleted{final_state, events_tombstoned}` and, in the same transaction, rewrites every earlier event of that task (including its sessions' events) into a **tombstone**: `id`, `seq`, `type`, `authority_id`, timestamps, `actor`, `provenance`, routing ids and `redaction` stay; the payload becomes `{}` and `tombstone: {reason: task_deleted, at}` is added (`at` = the `task.deleted` `recorded_at`). Artifacts of the task are deleted. Rows are never removed, so `seq` stays gap-free and a subscriber holding an old cursor still sees a contiguous sequence; projections skip tombstones. No event may reference the task after `task.deleted`. Tombstoning is the only in-place rewrite of an event, and it only ever removes content. `system.*` events are never tombstoned and keep listing the ids of a deleted task's entities (for example `system.recovery_completed.tasks_interrupted`); those ids are opaque references to deleted entities, carry no content, and a reader must not expect to resolve them. Because a tombstoned stream cannot show the deleted task's state, every fixture that deletes a task also has `fixtures/predelete/<name>.jsonl` (the stream as it was right before `task.deleted`), against which `validate_fixtures.py` checks the preconditions above. One copy can show the state before one deletion only, so such a fixture contains exactly one `task.deleted`; the validator rejects a second one. |
| Transcript | Inline until the task's transcript exceeds 64 MiB or the task has been terminal for 30 days; then payload `content.text` is moved to a content-addressed artifact and replaced by `content.text_ref` (`ArtifactRef` with `sha256`, `bytes`). The row, `seq`, `type` and metadata stay. If the artifact is later pruned, the store reports `retention_gap`. |
| Artifacts | Check logs, raw tool I/O (redacted), compacted transcript. Relative paths under the app data directory; never inside the user's repository. |

## Redaction

Redaction happens in the Rust ingestion path before persistence and before any event reaches a subscriber.

- Never stored: process environment values, MCP server `env` values and `headers` values (ACP `McpServerStdio.env`, `McpServerHttp.headers`), `Authorization`/cookie headers, values matching configured secret patterns (API keys, GitHub tokens, private keys), ACP `_meta` contents (dropped, not interpreted).
- Replaced inline by `[REDACTED:<rule>]`; `redaction.applied_rules` lists the rules that fired so a reviewer knows something was removed.
- `rawInput`/`rawOutput` of tool calls are stored only as a redacted artifact (`raw_io`), never inline.
- Paths outside the task's workspace may be generalized (`home_path` rule) in titles/locations.
- `redaction.policy_version` lets a later stricter policy be applied by re-compacting, never by "un-redacting".
- Fixtures contain no real secrets (roadmap CI rule).
- The fixed acceptance checklist for `Authorization`/`Cookie`/`Bearer` redaction (names, spellings, invariants, and what is out of scope) is `docs/contracts/redaction-acceptance.md`.
