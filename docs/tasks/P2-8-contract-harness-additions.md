# P2-8: Contract additions for the alpha harness borrowings (session config snapshot, client fs record, permission questions, safety stops, review verdict, acceptance checklist)

> **繁中摘要**：擁有者在 2026-12-03 決定把研究報告「大廠內部 coding harness 設計」中 8 個 alpha 借鏡項目加進 v0.1.0-alpha。其中需要改事件契約的部分全部集中在本包，沿用 PR #108 的做法：同一個 PR 同時改 schema、`agentdock-core` 的 Rust payload 與規則、`validate_fixtures.py`（語意規則＋mutation）、fixture、`events.md`／`attention.md`／`README.md` 的 Enforcement boundary 與 ADR-0003 的鏡像段落。分三個子 PR：**P2-8a**（`session.config_reported` 啟動與模式快照、`session.client_method_handled` 檔案操作紀錄）、**P2-8b**（permission 請求可標為「提問」、選項原文 `name`、新的 approval 狀態 `answered`、兩個安全停止的中斷原因、熔斷事件 `session.denial_limit_reached` 與 attention 原因 `safety_stop`）、**P2-8c**（`session.review_verdict_recorded`、T28 只允許 `user`、驗收清單 `task.acceptance_recorded`、T28／T29 帶未驗證項目確認 `acceptance_ack`）。三個子 PR 必須依序合併（a → b → c）。新事件只放進新的 fixture 14，不在既有 fixture 前段插入（避免 store mutation 測試的硬編索引位移）；fixture 01 只改 T28 那一行的 actor。P2-8b 另加一個 store migration（`approvals.request_kind`），讓 store 端也能拒絕把非提問記成 `answered`。§3 是逐一 `rg` 稽核後的完整清單（含 match 窮舉、struct literal、硬編計數）。本包只定契約，行為由 P3-9、P3-10、P4-5、P4-6、P6-3、P8-3 實作。全部是 additive 變更（`schema_version` 不變），唯一的收窄是 T28 的 actor。模型等級：強模型實作＋強模型審查。

Issues: #7, #8, #10 | Gate (#51): G3 (event log), G7 (host policy) | Model tier: **St** (strong model implements and reviews)

Line numbers refer to main `bc75159` unless stated otherwise.

**This is a contract packet.** CONVENTIONS §0 rule 4 ("do not edit ADRs or contracts") does not apply to it: like PR #108 it edits `docs/contracts/` and the "Enforcement boundary" section that ADR-0003 mirrors (the validator requires both copies to be identical). It must not change anything else in ADR-0003.

## 1. Goal and non-goals

Goals (all additive unless marked):

| Sub-PR | Change | Used by |
| --- | --- | --- |
| P2-8a | New event `session.config_reported` (D): permission mode, model, effort, agent version, each `reported` or `unknown` | P3-10 |
| P2-8a | New event `session.client_method_handled` (T): one ACP client `fs/*` request AgentDock executed or refused | P4-6 |
| P2-8b | `approval.requested.request_kind` (`permission` default, `question`); optional `name` on each `acp.options[]` item; `ApprovalState` / `approval.resolved.state` value `answered`; store column `approvals.request_kind` (migration) so the projector can enforce `answered` | P4-5a |
| P2-8b | `InterruptionReason` values `denial_limit_reached`, `workspace_trust_required`; `AttentionReason` value `safety_stop` and its rule | P4-5b, P8-3a (for P3-9) |
| P2-8b | New event `session.denial_limit_reached` (D): the circuit breaker tripped for this session | P4-5b, P8-3b |
| P2-8c | New event `session.review_verdict_recorded` (D) on the reviewer session | P8-3b |
| P2-8c | **Narrowing**: `T28 review → pr` actors `["user"]` (was `["user", "orchestrator"]`) | P8-3b |
| P2-8c | New event `task.acceptance_recorded` (D) and `$defs` `AcceptanceChecklist`, `AcceptanceItem` | P6-3 |
| P2-8c | Optional `acceptance_ack` on `task.state_changed` (T28/T29 only): the unverified item ids the user acknowledged | P8-3b |

Non-goals: any behaviour (launching, approving, executing fs requests, pausing, UI); ACP `terminal/*` (V1); automatic acceptance verification (V1); an agent-facing channel for "claimed" acceptance items (V1); `schema_version` bump.

## 2. Prerequisites and parallel work

- Prerequisites: P2-2, P2-3, P2-5 (core payloads, transition guard and projector are merged; this packet extends them).
- Parallel: everything that does not edit `crates/agentdock-core/src/payload/*`, `docs/contracts/*`, `crates/agentdock-store/src/projector/*`. P3-5a merged as `b500ee4` (PR #102) after `bc75159`: it only adds `crates/agentdock-core/src/output.rs` and `tests/output_governor.rs`, and the §3 audit found no use of a type this packet changes in either. P2-8b's migration and those of P3-10b and P6-3 take the next free number when they merge (README "Shared files").
- Order: **sequential**, P2-8a → P2-8b → P2-8c. Each one rebases on the previous (they all touch the schema, the validator, fixture 14 and the `README.md`/ADR-0003 mutation tables; P2-8c's verdict rule also reads P2-8b's `session.denial_limit_reached`).
- Dependants: P3-10 (a), P4-5 (b), P4-6 (a), P6-3 (c), P8-3a (b: the trust-gate pause), P8-3b (c). P3-9 writes no events; P8-3a records its refusals.

## 3. Files

Every sub-PR modifies the same set (only what its rows need). This list is the result of the **§3 completeness audit** (README "Shared files"): every type, enum value, event name, field, count and fixture this packet changes was searched with `rg` in `crates/` and `docs/contracts/` (main `bc75159` plus the P3-5a files of `b500ee4`); each hit that must change is listed with what changes, and the hits that need no change are listed at the end with the reason.

Contracts and docs:

- `docs/contracts/schema/agentdock.schema.json`: `EventType`, new `*Payload` defs, an envelope `allOf` arm per new type; `InterruptionReason` (line 115), `ApprovalState` (line 302), `AttentionReason` (line 657), `AcpPermissionContext` options (line 326), `TaskStateChangedPayload` (line 730), `ApprovalRequestedPayload` (line 975), `ApprovalResolvedPayload.state`
- `docs/contracts/validate_fixtures.py`: `Replay` handlers for the new types; `approval_resolved` actor table (line 903) and the `allow_`/`reject_` option check (line 930) gain `answered`; interruption rules (near line 474); `Replay.attention` (near line 1271, P2-8b); new `_m_*` functions and their `MUTATIONS` rows
- `docs/contracts/generate_fixtures.py`: new `fixture_14`; line 448 `fx.tr(t, "pr", "review_passed")` gets actor `USER` (P2-8c); regenerated `fixtures/14-harness-additions.jsonl` / `.expected.json` and `fixtures/01-happy-path-pr.jsonl` line 36
- `docs/contracts/events.md` (catalog rows), `docs/contracts/acp-capabilities.md` (lines 93, 95, 96), `docs/contracts/attention.md` (P2-8b), `docs/contracts/checkpoint-and-replay.md` (P2-8b: `answered` never authorizes an operation)
- `docs/contracts/transitions.json` and `docs/contracts/state-machines.md` (P2-8c, T28 only; the validator checks they are equal)
- `docs/contracts/README.md`: the "Enforcement boundary" section (new mutation names, the count, and the fixture count "13 committed fixtures" line 52 / "each of the 13 fixtures" line 72 → 14) and the summary bullet on line 32 ("104 negative mutations"; outside the section, so the validator does not check it: keep it in step by hand)
- `docs/decisions/0003-task-session-event-contracts.md`: the mirrored "Enforcement boundary" section (lines 89 and 109: fixture count; names; count) and the two count sentences outside it, line 24 ("104 negative mutations") and line 153 ("13 streams, … 104 negative mutations"). Updating these counts follows PR #108; nothing else in the ADR changes.

`agentdock-core`:

- `src/enums.rs`: `KnownEventType` gains 2 (a), 1 (b) and 2 (c) names; `InterruptionReason` (line 116) gains `DenialLimitReached`, `WorkspaceTrustRequired` (b); `ApprovalState` (line 144) gains `Answered` (b). Test `enums_match_schema`: line 581 `assert_eq!(KnownEventType::ALL.len(), 32)` → 34 (a), 35 (b), 37 (c), with the comment on line 575. Payload enums stay inline in their payload (as `OperationFailedPayload.properties.effect` does); if one is added as a top-level `$defs` enum instead, it must also go into `deferred_to_p2_2` (line 586) or the `check!` list, or the `uncovered` assertion (line 609) fails.
- `src/payload/mod.rs`: the `event_bodies!` invocation (new `EventBody` variants) and the `pub use` lists (lines 42–60).
- `src/payload/session.rs` (a, b, c: the new session payloads).
- `src/payload/task.rs` (c): `TaskAcceptanceRecordedPayload`, `AcceptanceChecklist`, `AcceptanceItem`, `AcceptanceAck`; `TaskStateChangedPayload` (line 58) gains `acceptance_ack: Option<AcceptanceAck>` and one `validate` arm; its doc comment (line 77, "7 clauses") becomes 8.
- `src/payload/approval.rs` (b): `ApprovalRequestedPayload` (line 25) gains `request_kind: Option<RequestKind>` with the rule "only with `source: acp_permission`"; `ResolvedState` (line 82) gains `Answered`; `ApprovalResolvedPayload` (line 103) `validate`: `answered` requires `acp_outcome.outcome == selected`.
- `src/payload/common.rs` (b): `AcpPermissionOption` (line 204) gains `name: Option<String>` (skipped when `None`). `Interruption::validate` (lines 122–140) needs no change: it already rejects `auto_resume_armed` for every reason except `quota_exhausted` / `rate_limited`, so the mutation `safety_stop_auto_resume_armed` expects that existing message.
- `src/attention.rs` (b, the Rust port of `Replay.attention`, P8-1a): `AttentionReason::SafetyStop` (enum, `ALL` at line 60, `as_str`); the `TaskState::Interrupted` branch (lines 299–310): `denial_limit_reached` / `workspace_trust_required` → `needs_reply / safety_stop`, before the `unviewed` case; test `interrupted_variants` (line 690) gains both reasons; `enums_match_the_json_schema` then requires the schema value. Rule-for-rule identical to the validator.
- Struct literals that must add `acceptance_ack: None` (c; a missing field does not compile): `tests/transitions_exhaustive.rs` line 48 (`task_payload`) and `crates/agentdock-store/src/recovery.rs` line 352. `AcpPermissionOption`, `ApprovalRequestedPayload` and `ApprovalResolvedPayload` are not built by a struct literal outside their module, except `recovery.rs` line 89 (`ApprovalResolvedPayload`, whose fields do not change).
- `tests/payload_schema_sync.rs`: `payload_enums_match_schema` gains the new payload enums (its `ResolvedState` check, line 150, then requires `answered`); `allof_clause_counts_match_the_transcription` (lines 189–199): `TaskStateChangedPayload` 7 → 8 (c), `ApprovalRequestedPayload` 1 → 2 (b), new rows for `ApprovalResolvedPayload` (b) and each new payload with an `allOf`.
- `tests/fixtures_payload.rs`: the assertion at lines 34–38 compares the decoded types with `KnownEventType::ALL`, so fixture 14 must contain every new event type; the comment on line 33 ("all 32") → 37.
- `tests/payload_rules.rs` (one positive and one negative case per new rule); `tests/common/mod.rs` line 33 (message "13 fixtures" → 14).
- P2-8c `tests/transitions_exhaustive.rs`: `merge_is_not_reachable_from_review_without_reconcile` (lines 826–837) walks T28 with `A::Orchestrator` and expects `NoUnreconciledOperations`; after the narrowing the actor check (`transitions/mod.rs` line 401) fails first and the test panics. Change its actor to `A::User` (same expected condition) and add `t28_rejects_orchestrator` expecting `TransitionError::Actor { rule: "T28", actor: Orchestrator }`. The table needs no Rust change: `transitions/mod.rs` line 34 embeds `transitions.json`.

`agentdock-store`:

- `src/projector/apply.rs`: the `match body` in `apply` (lines 81–247) has no `_` arm, so each new `EventBody` variant fails to compile until handled: add the five new types to the "no projection row" arm (lines 236–243); P3-10b and P6-3 later move theirs into their own arms. (b) `approval_requested` (line 511) also writes `request_kind`.
- (b) `src/migrations/0002_approval_request_kind.sql` (the next free number when it merges): `ALTER TABLE approvals ADD COLUMN request_kind TEXT;` (NULL = `permission`), and `src/lib.rs` `MIGRATIONS` (line 88) gains it. Without it the projector cannot refuse `answered` on a permission request.
- `src/projector/lifecycle.rs` (the store-side copy of the validator's lifecycle rules):
  - (b) `approval_requested` (line 668): `request_kind: question` only with the question shape (`classified_kind` `read_only` / `unclassified`, every option `allow_once`, at least two). `approval()` (line 241) reads `request_kind`. `approval_resolved`: the actor table `match p.state` (lines 810–815) is exhaustive, so `Answered` must be added (`&[ActorKind::User]`); `answered` only when the request's `request_kind` is `question`; the option-kind check (lines 873–881) lets only `Approved` pick an `allow_*` option today, so an `answered` with `allow_once` would be rejected: `answered` must also require `allow_*`.
  - (b) `task_transition`, next to the existing interruption rules (lines 1270–1290): `denial_limit_reached` / `workspace_trust_required` only by `orchestrator` and only from their source states; `denial_limit_reached` needs a `session.denial_limit_reached` of one of the task's sessions (query `events` by `type` and `task_id`, index `events_task`).
  - (a, b, c) `before()` (lines 379–461) gains one arm per new event type with the §5 rules, reading projection state (session state and role, task state, `entered_verifying_seq`, `checks`) or the `events` table (index `events_session`: "at most one per session", the order of denial event and verdict, the latest `task.acceptance_recorded` of the task). (c) `task_transition` checks `acceptance_ack` on T28 / T29 against that latest checklist.
  - The unit-test helper (line 1388) creates the schema from `MIGRATIONS[0]` only; with the new column it must apply every migration, or the approval rows it inserts no longer match `approval()`'s `SELECT`.
- `tests/contract_fixtures.rs` lines 12–15: `all_13_fixtures_replay_and_match_expected_states` and `assert_eq!(fixtures.len(), 13)` → 14 (rename the test).
- `tests/contract_mutations.rs` (one store-side rejection per sub-PR, as PR #110 did).
- `tests/lock_and_migrate.rs`, if P2-8b is the first packet to add a migration (README "Shared files"): `v1_v2` (lines 114–121), the version asserts (lines 214, 217, 226) and `supported == 1` (line 293) assume the newest version is 1; derive them from `MIGRATIONS.len()`.

Audit hits that need no change: `recovery_rules.rs` lines 70, 80, 180 and `recovery.rs` line 91 (only `invalidated` / `host_crashed`); `facts.rs` lines 97–106 and 239 (`answered` is not `pending`, so it already counts as resolved); `lifecycle.rs` lines 1246–1249 (a question has no operation); `apply.rs` lines 88–93 and `tests/contract_fixtures.rs` lines 131–138 (`_ => false` disarms the new reasons); `tests/contract_mutations.rs` line 757 (T28 already by `user`); fixtures 06, 09, 11 (their T28 events are already by `user`); `crates/agentdock-acp`, `-policy`, `-process`, `-mock-agent` (no use of these types); `output.rs` and `output_governor.rs` of P3-5a (none).

Fixture edits (excluded from the ~400-line budget, CONVENTIONS §0 rule 5). **No event is inserted into an existing fixture**: `crates/agentdock-store/tests/contract_mutations.rs` addresses fixture events by hard-coded index (e.g. lines 1317–1525), so every insertion would shift them. Instead P2-8a creates `docs/contracts/fixtures/14-harness-additions.jsonl` (+ `.expected.json`, generator function `fixture_14`) and each later sub-PR appends to it:
- P2-8a: one task whose session writes `session.config_reported{trigger: session_ready}` immediately before its S02 (same transaction, session still `starting`), one `agent_update`, and two `session.client_method_handled` (one allowed, one denied).
- P2-8b: one `approval.requested{request_kind: question}` (options all `allow_once`) answered by the user; one session with `session.denial_limit_reached` followed by `T14 interrupted{denial_limit_reached}`; one `T09 interrupted{workspace_trust_required}`.
- P2-8c: one reviewer session with `session.review_verdict_recorded{mergeable}` then T28 by `user` with `acceptance_ack`; one reviewer with `session.denial_limit_reached` then `review_verdict_recorded{unparseable, error: denial_limit}`; one `task.acceptance_recorded` sequence. The only edit to an existing fixture is fixture 01 line 36 (T28 by `orchestrator`, generator line 448) → actor `user`: one field, no index shift.
The validator's fixture count (13 → 14) changes in its output and wherever `docs/contracts/README.md` states it.

## 4. Public types and signatures

Schema (JSON), shown compactly. All new strings are bounded; all optional keys are omitted, never `null`.

```text
ConfigValue = { status: "reported" | "unknown",
                value?: string (1..128),
                source?: "acp_session_modes" | "acp_config_options" | "acp_agent_info" }
  allOf: status=reported → required [value, source]; status=unknown → value and source absent

SessionConfigReportedPayload (actor: adapter) = {
  trigger: "session_ready" | "agent_update",
  permission_mode: ConfigValue, model: ConfigValue, effort: ConfigValue, agent_version: ConfigValue,
  requested_permission_mode?: string (1..128)   // what AgentDock asked with session/set_mode; absent = AgentDock did not set one
}

SessionClientMethodHandledPayload (actor: orchestrator) = {
  method: "fs_read_text_file" | "fs_write_text_file",
  decision: "allowed" | "denied",
  deny_reason?: "not_absolute" | "outside_scope" | "needs_confirmation" | "protected_path" | "secret_path"
              | "too_large" | "not_utf8" | "io_error" | "client_fs_disabled",
  path: RedactedText (max 4096),   // workspace-relative with '/' when inside the scope; otherwise "[outside workspace]"
  bytes?: integer >= 0,            // bytes returned (read) or written (write); allowed only
  turn_id?: TurnId
}
  allOf: decision=denied → required [deny_reason], bytes absent; decision=allowed → deny_reason absent

ApprovalRequestedPayload  += request_kind?: "permission" | "question"   // only when source=acp_permission
AcpPermissionContext.options[] += name?: RedactedText (max 256)       // the agent's option text, redacted
ApprovalState, approval.resolved.state += "answered"
  allOf (resolved): state=answered → required [acp_outcome] and acp_outcome.outcome="selected"
InterruptionReason += "denial_limit_reached", "workspace_trust_required"
AttentionReason    += "safety_stop"
SessionDenialLimitReachedPayload (actor: orchestrator) = {
  trip: "consecutive" | "total", consecutive: integer >= 0, total: integer >= 0,
  limits: { consecutive: integer 1..1000, total: integer 1..1000 }
}

SessionReviewVerdictRecordedPayload (actor: orchestrator; session_id = the reviewer session) = {
  verdict: "mergeable" | "blocking" | "unparseable",
  head_sha: GitSha,                 // the commit the reviewer was briefed with
  blocking_count: integer 0..50, suggestion_count: integer 0..50,
  summary_id?: SummaryId,           // the session.summary_recorded that holds the findings
  error?: "no_block" | "multiple_blocks" | "wrong_nonce" | "bad_json" | "inconsistent" | "too_large" | "turn_not_ended"
        | "denial_limit"                // the turn was cancelled by the circuit breaker (P4-5b, P8-3b)
}
  allOf: verdict=unparseable → required [error], counts = 0; otherwise error absent

AcceptanceItem = { item_id: "^ac_[a-z0-9_]{1,40}$", description: RedactedText (max 2000),
                   verification: { kind: "check", check_name: string (1..256) } | { kind: "manual" },
                   status: "failing" | "claimed" | "passed",
                   evidence?: { check_id: CheckId } | { user_confirmed_at: Timestamp } }
AcceptanceChecklist = { version: 1, items: AcceptanceItem[1..64] }   // item_id unique
TaskAcceptanceRecordedPayload (actor: user | orchestrator | adapter) = {
  change: "defined" | "item_changed",
  checklist: AcceptanceChecklist,    // the full checklist after the change (small, ≤ 64 items)
  item_id?: string                   // required for item_changed, absent for defined
}
TaskStateChangedPayload += acceptance_ack?: { unverified_item_ids: string[1..64] }   // T28 / T29 only
```

Rust (`agentdock-core`): one struct per payload with the `if/then` rules as `PayloadRules::validate` arms (same style as `SessionOutputLimitedPayload`), enum variants added in `enums.rs`, `EventBody` variants `SessionConfigReported`, `SessionClientMethodHandled`, `SessionDenialLimitReached`, `SessionReviewVerdictRecorded`, `TaskAcceptanceRecorded`.

## 5. Implementation steps

1. Write the §6 checks first (mutations fail before the rules exist).
2. **Semantic rules** in `validate_fixtures.py` `Replay`, and the same rules in the store projector (§3 `lifecycle.rs`) except the one marked *validator-only*:
   - P2-8a `session.config_reported`: the session exists and is not `closed`/`failed`/`disconnected`; `trigger: session_ready` only **before S02, in the same transaction, while the session is still `starting`** — the validator checks that the session is `starting` and that the very next event of the log is that session's `S02 starting → idle` (P3-10b writes both in one transaction; the "next event" part is *validator-only*: the store sees one event at a time and checks only `starting`); `trigger: agent_update` only when the session is `idle`, `active` or `awaiting_permission`.
   - P2-8a `session.client_method_handled`: the session is `active` or `awaiting_permission` (fs requests belong to a prompt turn); actor `orchestrator`.
   - P2-8b `answered`: only for an approval whose `approval.requested` has `request_kind: question`; only actor `user` (never `policy`, `orchestrator`, `recovery`); `acp_outcome.outcome` must be `selected`; the session and task follow-ups are the same as for `approved` (`S14` with the same actor, then T-back). `request_kind: question` is accepted only with `source: acp_permission`, only when `classified_kind` is `read_only` or `unclassified`, and only when every option has kind `allow_once` and there are at least two (the P4-5a rule; a request that names a command or a path, or offers `allow_always` / `reject_*`, is never a question).
   - P2-8b `checkpoint-and-replay.md`: add one sentence to the approval rules: an `answered` approval never authorizes an operation and never counts as `approved` for Rule 3 or for any host-policy grant.
   - P2-8b attention: a task `interrupted` with reason `denial_limit_reached` or `workspace_trust_required` and `auto_resume_armed: false` → `needs_reply / safety_stop` (instead of `needs_review / interruption_needs_decision`); it is not cleared by viewing, only by leaving `interrupted`. Update `attention.md` "Rules" and "Kinds" tables and `Replay.attention` (around line 1269).
   - P2-8b interruptions: `denial_limit_reached` only with actor `orchestrator`, only from `running` (T14) or `awaiting_approval` (T20), and only after a `session.denial_limit_reached` of one of the task's sessions; `workspace_trust_required` only with actor `orchestrator` and only from `preparing` (T09), `running` (T14) or `review` (T30). Neither may be `auto_resume_armed`.
   - P2-8b `session.denial_limit_reached`: actor `orchestrator`; session `idle`, `active` or `awaiting_permission` (the agent may have ended its turn after the last denial); at most one per session.
   - P2-8c `session.review_verdict_recorded`: session role is `review`; at most one per reviewer session; actor `orchestrator`; written while the session is not yet `closed`/`failed`; `error: denial_limit` only when that session has a `session.denial_limit_reached`; once a reviewer session has a `session.denial_limit_reached`, its verdict can only be `unparseable` with `error: denial_limit` (P8-3b does not parse the reviewer's output then); a `session.denial_limit_reached` of a reviewer session after its verdict is rejected (P2-8c adds this check to the P2-8b rule, since the verdict type is P2-8c's). T27 (send back, the safe direction) is not constrained by verdicts.
   - P2-8c T28: actors `["user"]` in `transitions.json` and `state-machines.md`. Nothing derived from a verdict may satisfy it.
   - P2-8c `acceptance_ack`: only on T28 / T29; its `unverified_item_ids` must equal, as a set, the items of the task's latest checklist whose status is not `passed`. A T28 / T29 of a task whose latest checklist has a non-`passed` item **must** carry it (the user's acknowledgement is recorded on the transition itself, P6-3 / P8-3b).
   - P2-8c `task.acceptance_recorded`: `defined` only by `user`, every item `failing`, no `evidence`, no `item_id`; `defined` (first or replacing) is allowed only while the task is `queued`, `preparing` or `running`. `item_changed` requires `item_id`, changes exactly that one item (all other items equal the previous checklist) and only these moves are legal:

     | From → to | Actor | Evidence |
     | --- | --- | --- |
     | `failing` → `claimed` | `adapter` | none (alpha has no writer; V1 adds an agent channel) |
     | `failing`/`claimed` → `passed` | `user` | `user_confirmed_at` |
     | `failing`/`claimed` → `passed` | `orchestrator` | `check_id` of a `check.finished{passed}` of the same task whose `name` equals the item's `check_name`, recorded after the task last entered `verifying` |
     | any → `failing` | `user` or `orchestrator` | none |

     `adapter` can never write `passed`; `claimed` never satisfies anything.
3. Schema: add the definitions and the envelope `allOf` arms (`session.*` types require `session_id`, `task.*` forbid it as today).
4. Rust: payload structs, `PayloadRules::validate` arms, `EventBody` variants, `payload_schema_sync` entries; projector `apply.rs` accepts the new types (no projection columns except `approvals.request_kind`) and treats `answered` as a resolution; `lifecycle.rs` as listed in §3.
5. Regenerate fixtures with `generate_fixtures.py`, hand-check the new events, write `14-harness-additions.expected.json` (its attention items include `needs_reply / safety_stop`). No other `*.expected.json` changes: nothing is inserted into fixtures 01–13, and the T28 actor of fixture 01 does not affect attention.
6. Docs: catalog rows in `events.md` (`session.config_reported` D, `session.client_method_handled` T, `session.review_verdict_recorded` D, `task.acceptance_recorded` D); `acp-capabilities.md` mapping table: `current_mode_update` / `config_option_update` → `session.config_reported{trigger: agent_update}`; `fs/read_text_file`, `fs/write_text_file` → `session.client_method_handled` (line 96: "other classes are recorded as `session.tool_call`" becomes "`fs/*` requests are recorded as `session.client_method_handled`; `terminal/*` is not advertised in alpha", and "the fixtures do not exercise client-method execution" is replaced with the new fixture rows); the "UI may claim" table gains "Permission mode set by AgentDock" (only when `requested_permission_mode` equals the reported `permission_mode`).
7. Enforcement boundary: add the new mutations to the right rows in **both** `docs/contracts/README.md` and ADR-0003 (identical text), update the mutation count (104 + new).

## 6. Tests to write first

Mutations in `validate_fixtures.py` (each asserts its own error text):

| Sub-PR | Mutation | Rejected because |
| --- | --- | --- |
| a | `config_reported_after_close` | `session.config_reported` after the session is `closed` |
| a | `config_unknown_with_value` | schema: `status: unknown` with a `value` |
| a | `client_fs_by_adapter` | `session.client_method_handled` with actor `adapter` |
| a | `client_fs_while_idle` | session is `idle` |
| a | `client_fs_denied_without_reason` | schema |
| a | `config_reported_without_value` | schema: `status: reported` without `value` / `source` |
| a | `config_session_ready_after_s02` | `trigger: session_ready` when the session is already `idle` |
| a | `client_fs_allowed_with_deny_reason` | schema: `decision: allowed` with `deny_reason` |
| a | `client_fs_denied_with_bytes` | schema: `decision: denied` with `bytes` |
| b | `answered_permission_request` | `answered` on a `request_kind: permission` approval |
| b | `policy_answers_question` | `answered` by actor `policy` |
| b | `question_with_command_class` | `request_kind: question` with `classified_kind: git_push` |
| b | `denial_limit_by_user` | `interrupted{denial_limit_reached}` by actor `user` |
| b | `trust_required_from_pr` | `interrupted{workspace_trust_required}` from `pr` |
| b | `answered_without_selected_outcome` | `answered` with `acp_outcome.outcome: cancelled` |
| b | `question_on_host_policy_approval` | `request_kind: question` with `source: host_policy` |
| b | `question_with_reject_option` | `request_kind: question` whose options include `reject_once` |
| b | `trust_required_by_user` | `interrupted{workspace_trust_required}` by actor `user` |
| b | `safety_stop_auto_resume_armed` | `interrupted{denial_limit_reached, auto_resume_armed: true}` |
| b | `denial_limit_from_review` | `interrupted{denial_limit_reached}` from `review` (T30) |
| b | `denial_limit_interrupt_without_event` | `interrupted{denial_limit_reached}` with no `session.denial_limit_reached` |
| b | `second_denial_limit_event` | two `session.denial_limit_reached` on one session |
| b | `denial_event_by_adapter` | `session.denial_limit_reached` with actor `adapter` |
| c | `orchestrator_moves_review_to_pr` | T28 by `orchestrator` right after a `mergeable` verdict |
| c | `verdict_on_primary_session` | verdict on a session whose role is not `review` |
| c | `second_verdict_same_reviewer` | two verdicts on one reviewer session |
| c | `adapter_marks_item_passed` | `item_changed` to `passed` by `adapter` |
| c | `check_evidence_of_failed_check` | `passed` by `orchestrator` citing a `check.finished{failed}` |
| c | `defined_with_passed_item` | `defined` containing a `passed` item |
| c | `verdict_by_adapter` | verdict with actor `adapter` |
| c | `verdict_after_reviewer_closed` | verdict after the reviewer session is `closed` |
| c | `unparseable_without_error` | schema: `verdict: unparseable` without `error` |
| c | `unparseable_with_counts` | schema: `verdict: unparseable` with `blocking_count: 1` |
| c | `mergeable_with_error` | schema: `verdict: mergeable` with `error` |
| c | `verdict_denial_limit_without_event` | `error: denial_limit` on a session without `session.denial_limit_reached` |
| c | `defined_by_orchestrator` | `defined` by actor `orchestrator` |
| c | `defined_in_review` | `defined` while the task is `review` |
| c | `item_changed_without_item_id` | schema: `change: item_changed` without `item_id` |
| c | `item_changed_two_items` | `item_changed` that changes two items |
| c | `check_evidence_before_verifying` | `passed` by `orchestrator` citing a check finished before the task last entered `verifying` |
| c | `user_passed_without_evidence` | `passed` by `user` without `user_confirmed_at` |
| c | `ack_on_other_transition` | `acceptance_ack` on T23 |
| c | `ack_items_mismatch` | `acceptance_ack` listing a `passed` item |
| c | `t28_unverified_without_ack` | T28 while an item is `failing`, without `acceptance_ack` |
| c | `denial_after_verdict` | `session.denial_limit_reached` on a reviewer session after its verdict |
| c | `mergeable_after_denial` | `verdict: mergeable` on a reviewer session that has a `session.denial_limit_reached` |

Counts: a 9, b 14, c 23. Each mutation breaks one rule and asserts that rule's message; `safety_stop_auto_resume_armed` asserts the existing `auto_resume_armed` message (§3 `common.rs`). Not every rule has its own mutation. These §5 rules are covered only by fixture 14 passing and by the Rust and store tests: `session_ready` followed by the session's S02 (validator-only, see above); `agent_update` only while `idle`/`active`/`awaiting_permission`; the S14 / T-back follow-ups of `answered`; the session states allowed for `session.denial_limit_reached`; `claimed` only by `adapter`; the actors of `any → failing`; `defined` without `evidence` and `item_id`. Rust: `payload_rules.rs` one positive and one negative case per new `if/then`; `payload_schema_sync.rs` covers the new defs; `attention.rs` unit test for `safety_stop` (P2-8b); `transitions_exhaustive.rs` as in §3 (P2-8c); `contract_mutations.rs` one store-side rejection per sub-PR (config snapshot after close; `answered` by policy; adapter `passed`), each built from fixture 14 or from an inline event list, never by inserting into fixture 01.

## 7. Acceptance commands and expected results

```bash
python -B -I docs/contracts/validate_fixtures.py      # exit 0; 14 fixtures; mutations 104 → 113 (P2-8a) → 127 (P2-8b) → 150 (P2-8c)
cargo test -p agentdock-core                           # payload_rules, payload_schema_sync, fixtures_payload, transitions_exhaustive, attention unit tests pass
cargo test -p agentdock-store                          # all suites: contract_fixtures (14), contract_mutations, lock_and_migrate, projector unit tests
```

Plus the CONVENTIONS §8 baseline. No Windows-only item.

## 8. Spec references and porting sources

- ADR-0003 (event store is the source of truth; additive changes keep `schema_version`), `docs/contracts/README.md` lines 129–133 (compatibility), lines 50–73 (Enforcement boundary), "Naming rules".
- PR #108 / #110 (the pattern: schema + core payload rule + validator mutation + store rejection test).
- ACP v1 Session Modes (`session/new` `modes`, `session/set_mode`, `current_mode_update`) and Session Config Options (`configOptions`, categories `mode`, `model`, `thought_level`, `config_option_update`): https://agentclientprotocol.com/protocol/v1/session-modes, https://agentclientprotocol.com/protocol/v1/session-config-options (checked 2026-12-03; the modes page says the dedicated mode methods will be removed in a future version).
- ACP v1 File System (`fs/read_text_file`, `fs/write_text_file`, absolute paths, client SHOULD ask before writing agent config / hooks / MCP config): https://agentclientprotocol.com/protocol/v1/file-system (checked 2026-12-03).
- Kimi ACP reference: `session/request_permission` is the shared channel for tool approval and question prompts when `elicitation/create` fails: https://www.kimi.com/code/docs/en/kimi-code-cli/reference/kimi-acp.html (checked 2026-12-03; the option shape of a question is **not documented**).
- Research report (owner's untracked file, not committed): `reports/大廠內部 coding harness 設計.md` lines 108–148.

## 9. Dependencies

None.

## 10. Model tier

St. Contract rules decide what every later packet may write; a wrong `if/then` or a missing mutation silently weakens G7.

## 11. Common mistakes and pitfalls

- Adding `answered` but letting the projector count it as `approved` for an operation grant: Rule 3 must stay "one approval, one execution", and a question has no operation.
- Making `request_kind` required: old events (and every existing fixture) have none. Absent = `permission`.
- Copying ACP option text into the store unredacted: `name` is agent text; it goes through P2-7 and `bound_text` like `title`.
- Recording `effort` or `model` "as configured by the user": the contract records only what the agent reported; AgentDock never sets them (P3-10).
- Putting a `remaining`/`quota`-like key into `ConfigValue` (the deny-list rejects it, and P3-10 must not invent one).
- Editing other ADR-0003 sections: only the mirrored Enforcement boundary section and its count.
- Forgetting `state-machines.md` when narrowing T28: the validator compares it with `transitions.json`.
- Inserting events into fixture 01 or another existing fixture: the store's mutation tests address events by index.
- Trusting the compiler to find every use: it finds exhaustive matches (`apply.rs` `apply`, `lifecycle.rs` line 811) and struct literals, but not hard-coded counts (`enums.rs` line 581, `contract_fixtures.rs` line 15, `payload_schema_sync.rs` clause counts) or rules that silently reject a new value (`lifecycle.rs` lines 873–881). Work from the §3 list.

## 12. Reviewer checklist

- [ ] Is every change additive except T28, and is `schema_version` unchanged?
- [ ] Does every new `if/then` have a schema rule, a Rust rule and a mutation?
- [ ] Can any actor other than `user` write `answered`, any non-`orchestrator` actor write a safety-stop interruption, or `adapter` mark an acceptance item `passed`?
- [ ] Does `crates/agentdock-core/src/attention.rs` implement the `safety_stop` rule exactly like `Replay.attention`, and does `transitions_exhaustive.rs` pass with T28 user-only?
- [ ] Was every new event added to fixture 14 (none inserted into earlier positions of existing fixtures)?
- [ ] Is every §3 audit hit handled: exhaustive matches, struct literals, hard-coded counts (32 → 37, 13 → 14, clause counts, 104 → 150), the `answered` option-kind check, the migration and `lock_and_migrate.rs`?
- [ ] Can a `mergeable` verdict (or anything written by `orchestrator`) move a task from `review` to `pr`?
- [ ] Are the Enforcement boundary sections in `docs/contracts/README.md` and ADR-0003 identical, with the new mutation names and count?
- [ ] Do the regenerated fixtures still exercise every transition, and did only the intended `*.expected.json` items change?
