# P2-8: Contract additions for the alpha harness borrowings (session config snapshot, client fs record, permission questions, safety stops, review verdict, acceptance checklist)

> **繁中摘要**：擁有者在 2026-12-03 決定把研究報告「大廠內部 coding harness 設計」中 8 個 alpha 借鏡項目加進 v0.1.0-alpha。其中需要改事件契約的部分全部集中在本包，沿用 PR #108 的做法：同一個 PR 同時改 schema、`agentdock-core` 的 Rust payload 與規則、`validate_fixtures.py`（語意規則＋mutation）、fixture、`events.md`／`attention.md`／`README.md` 的 Enforcement boundary 與 ADR-0003 的鏡像段落。分三個子 PR：**P2-8a**（`session.config_reported` 啟動與模式快照、`session.client_method_handled` 檔案操作紀錄）、**P2-8b**（permission 請求可標為「提問」、選項原文 `name`、新的 approval 狀態 `answered`、兩個安全停止的中斷原因與 attention 原因 `safety_stop`）、**P2-8c**（`session.review_verdict_recorded`、T28 只允許 `user`、驗收清單 `task.acceptance_recorded`）。本包只定契約，行為由 P3-9、P3-10、P4-5、P4-6、P6-3、P8-3 實作。全部是 additive 變更（`schema_version` 不變），唯一的收窄是 T28 的 actor。模型等級：強模型實作＋強模型審查。

Issues: #7, #8, #10 | Gate (#51): G3 (event log), G7 (host policy) | Model tier: **St** (strong model implements and reviews)

Line numbers refer to main `bc75159` unless stated otherwise.

**This is a contract packet.** CONVENTIONS §0 rule 4 ("do not edit ADRs or contracts") does not apply to it: like PR #108 it edits `docs/contracts/` and the "Enforcement boundary" section that ADR-0003 mirrors (the validator requires both copies to be identical). It must not change anything else in ADR-0003.

## 1. Goal and non-goals

Goals (all additive unless marked):

| Sub-PR | Change | Used by |
| --- | --- | --- |
| P2-8a | New event `session.config_reported` (D): permission mode, model, effort, agent version, each `reported` or `unknown` | P3-10 |
| P2-8a | New event `session.client_method_handled` (T): one ACP client `fs/*` request AgentDock executed or refused | P4-6 |
| P2-8b | `approval.requested.request_kind` (`permission` default, `question`); optional `name` on each `acp.options[]` item; `ApprovalState` / `approval.resolved.state` value `answered` | P4-5a |
| P2-8b | `InterruptionReason` values `denial_limit_reached`, `workspace_trust_required`; `AttentionReason` value `safety_stop` and its rule | P4-5b, P8-3a (for P3-9) |
| P2-8c | New event `session.review_verdict_recorded` (D) on the reviewer session | P8-3b |
| P2-8c | **Narrowing**: `T28 review → pr` actors `["user"]` (was `["user", "orchestrator"]`) | P8-3b |
| P2-8c | New event `task.acceptance_recorded` (D) and `$defs` `AcceptanceChecklist`, `AcceptanceItem` | P6-3 |

Non-goals: any behaviour (launching, approving, executing fs requests, pausing, UI); ACP `terminal/*` (V1); automatic acceptance verification (V1); an agent-facing channel for "claimed" acceptance items (V1); `schema_version` bump.

## 2. Prerequisites and parallel work

- Prerequisites: P2-2, P2-3, P2-5 (core payloads, transition guard and projector are merged; this packet extends them).
- Parallel: everything that does not edit `crates/agentdock-core/src/payload/*`, `docs/contracts/*`, `crates/agentdock-store/src/projector/*`. **P3-5a** (open PR #102) touches `agentdock-core` but not `payload/`; rebase whichever lands second.
- Order: P2-8a, P2-8b, P2-8c are independent of each other; merge one at a time and rebase (they all touch the schema, the validator and `README.md`/ADR-0003 mutation tables).
- Dependants: P3-10 (a), P4-5 (b), P4-6 (a), P6-3 (c), P8-3a (b: the trust-gate pause), P8-3b (c). P3-9 writes no events; P8-3a records its refusals.

## 3. Files

Every sub-PR modifies the same set (only what its rows need):

- `docs/contracts/schema/agentdock.schema.json` (`EventType`, new `*Payload` defs, envelope `allOf` arm per new type, enums)
- `docs/contracts/validate_fixtures.py` (`Replay` handlers, `Replay.attention` for P2-8b, new `_m_*` mutations, the mutation count in the README text it checks)
- `docs/contracts/generate_fixtures.py` and the regenerated `docs/contracts/fixtures/*.jsonl` / `*.expected.json` that gain the new events
- `docs/contracts/events.md` (catalog rows), `docs/contracts/acp-capabilities.md` (mapping rows: `current_mode_update`, `config_option_update`, `fs/*`), `docs/contracts/attention.md` (P2-8b), `docs/contracts/checkpoint-and-replay.md` (P2-8b: `answered` never authorizes an operation)
- `docs/contracts/transitions.json` and `docs/contracts/state-machines.md` (P2-8c, T28 only; the validator checks they are equal)
- `docs/contracts/README.md` and `docs/decisions/0003-task-session-event-contracts.md`: **only** the "Enforcement boundary" table (new mutation names) and the mutation count
- `crates/agentdock-core/src/payload/{session,approval,task,common}.rs`, `crates/agentdock-core/src/enums.rs` (new enum values), `crates/agentdock-core/src/event.rs` (new `EventBody` variants)
- `crates/agentdock-core/tests/{payload_schema_sync,fixtures_payload,payload_rules}.rs`
- `crates/agentdock-store/src/projector/apply.rs` (accept the new event types; P2-8a/c: no projection columns, those belong to P3-10 / P6-3; P2-8b: `answered` resolves the approval like `approved` for the pending/blocking bookkeeping)
- `crates/agentdock-store/tests/contract_mutations.rs` (one store-side rejection per new rule, as PR #110 did)

Fixture edits (excluded from the ~400-line budget, CONVENTIONS §0 rule 5): P2-8a adds `session.config_reported` after S02 to fixtures 01 and 12, and two `session.client_method_handled` (one allowed, one denied) to fixture 01; P2-8b adds one question request answered by the user to fixture 12 and one `interrupted{denial_limit_reached}` task to fixture 10; P2-8c adds `session.review_verdict_recorded` before every T27/T28 that has a reviewer, changes fixture 01 line 36 (T28 by `orchestrator`, generator line 448) to actor `user`, and adds one `task.acceptance_recorded` sequence to fixture 01.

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

SessionReviewVerdictRecordedPayload (actor: orchestrator; session_id = the reviewer session) = {
  verdict: "mergeable" | "blocking" | "unparseable",
  head_sha: GitSha,                 // the commit the reviewer was briefed with
  blocking_count: integer 0..50, suggestion_count: integer 0..50,
  summary_id?: SummaryId,           // the session.summary_recorded that holds the findings
  error?: "no_block" | "multiple_blocks" | "wrong_nonce" | "bad_json" | "inconsistent" | "too_large" | "turn_not_ended"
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
  item_id?: string                   // required for item_changed
}
```

Rust (`agentdock-core`): one struct per payload with the `if/then` rules as `PayloadRules::validate` arms (same style as `SessionOutputLimitedPayload`), enum variants added in `enums.rs`, `EventBody` variants `SessionConfigReported`, `SessionClientMethodHandled`, `SessionReviewVerdictRecorded`, `TaskAcceptanceRecorded`.

## 5. Implementation steps

1. Write the §6 checks first (mutations fail before the rules exist).
2. **Semantic rules** in `validate_fixtures.py` `Replay` (and the same in `agentdock-core` / the store projector where the projector already enforces rules of that kind):
   - P2-8a `session.config_reported`: the session exists and is not `closed`/`failed`/`disconnected`; `trigger: session_ready` only in the same position as P3-10 writes it (immediately before `S02 starting → idle`, so the session is still `starting`); `trigger: agent_update` only when the session is `idle`, `active` or `awaiting_permission`.
   - P2-8a `session.client_method_handled`: the session is `active` or `awaiting_permission` (fs requests belong to a prompt turn); actor `orchestrator`.
   - P2-8b `answered`: only for an approval whose `approval.requested` has `request_kind: question`; only actor `user` (never `policy`, `orchestrator`, `recovery`); the session and task follow-ups are the same as for `approved` (`S14` with the same actor, then T-back). `request_kind: question` is accepted only with `source: acp_permission` and only when `classified_kind` is `read_only` or `unclassified` (a request that names a command or a path is never a question; P4-5a decides the rest).
   - P2-8b `checkpoint-and-replay.md`: add one sentence to the approval rules: an `answered` approval never authorizes an operation and never counts as `approved` for Rule 3 or for any host-policy grant.
   - P2-8b attention: a task `interrupted` with reason `denial_limit_reached` or `workspace_trust_required` and `auto_resume_armed: false` → `needs_reply / safety_stop` (instead of `needs_review / interruption_needs_decision`); it is not cleared by viewing, only by leaving `interrupted`. Update `attention.md` "Rules" and "Kinds" tables and `Replay.attention` (around line 1269).
   - P2-8b interruptions: `denial_limit_reached` only with actor `orchestrator`; `workspace_trust_required` only with actor `orchestrator` and only from `preparing` (T09), `running` (T14) or `review` (T30). Neither may be `auto_resume_armed` (already implied by the existing `if/then`, add a mutation anyway).
   - P2-8c `session.review_verdict_recorded`: session role is `review`; at most one per reviewer session; actor `orchestrator`; written before that session is closed. T27 (send back, the safe direction) is not constrained by verdicts.
   - P2-8c T28: actors `["user"]` in `transitions.json` and `state-machines.md`. Nothing derived from a verdict may satisfy it.
   - P2-8c `task.acceptance_recorded`: `defined` only by `user`, every item `failing`, no `evidence`; a second `defined` replaces the list and is allowed only while the task is `queued`, `preparing` or `running`. `item_changed` changes exactly one item (all other items equal the previous checklist) and only these moves are legal:

     | From → to | Actor | Evidence |
     | --- | --- | --- |
     | `failing` → `claimed` | `adapter` | none (alpha has no writer; V1 adds an agent channel) |
     | `failing`/`claimed` → `passed` | `user` | `user_confirmed_at` |
     | `failing`/`claimed` → `passed` | `orchestrator` | `check_id` of a `check.finished{passed}` of the same task whose `name` equals the item's `check_name`, recorded after the task last entered `verifying` |
     | any → `failing` | `user` or `orchestrator` | none |

     `adapter` can never write `passed`; `claimed` never satisfies anything.
3. Schema: add the definitions and the envelope `allOf` arms (`session.*` types require `session_id`, `task.*` forbid it as today).
4. Rust: payload structs, `PayloadRules::validate` arms, `EventBody` variants, `payload_schema_sync` entries; projector `apply.rs` accepts the new types (no columns) and treats `answered` as a resolution.
5. Regenerate fixtures with `generate_fixtures.py`, hand-check the new events, update each `*.expected.json` (only attention items may change: fixture 10 gains `needs_reply / safety_stop`).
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
| b | `answered_permission_request` | `answered` on a `request_kind: permission` approval |
| b | `policy_answers_question` | `answered` by actor `policy` |
| b | `question_with_command_class` | `request_kind: question` with `classified_kind: git_push` |
| b | `denial_limit_by_user` | `interrupted{denial_limit_reached}` by actor `user` |
| b | `trust_required_from_pr` | `interrupted{workspace_trust_required}` from `pr` |
| c | `orchestrator_moves_review_to_pr` | T28 by `orchestrator` right after a `mergeable` verdict |
| c | `verdict_on_primary_session` | verdict on a session whose role is not `review` |
| c | `second_verdict_same_reviewer` | two verdicts on one reviewer session |
| c | `adapter_marks_item_passed` | `item_changed` to `passed` by `adapter` |
| c | `check_evidence_of_failed_check` | `passed` by `orchestrator` citing a `check.finished{failed}` |
| c | `defined_with_passed_item` | `defined` containing a `passed` item |

Rust: `payload_rules.rs` one positive and one negative case per new `if/then`; `payload_schema_sync.rs` covers the new defs; `contract_mutations.rs` one store-side rejection per sub-PR (`answered` by policy; adapter `passed`; config snapshot after close).

## 7. Acceptance commands and expected results

```bash
python -B -I docs/contracts/validate_fixtures.py      # exit 0; prints the new mutation count (104 + 5 / + 5 / + 6 per sub-PR)
cargo test -p agentdock-core                           # payload_rules, payload_schema_sync, fixtures_payload pass
cargo test -p agentdock-store --test contract_fixtures --test contract_mutations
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

## 12. Reviewer checklist

- [ ] Is every change additive except T28, and is `schema_version` unchanged?
- [ ] Does every new `if/then` have a schema rule, a Rust rule and a mutation?
- [ ] Can any actor other than `user` write `answered`, any non-`orchestrator` actor write a safety-stop interruption, or `adapter` mark an acceptance item `passed`?
- [ ] Can a `mergeable` verdict (or anything written by `orchestrator`) move a task from `review` to `pr`?
- [ ] Are the Enforcement boundary sections in `docs/contracts/README.md` and ADR-0003 identical, with the new mutation names and count?
- [ ] Do the regenerated fixtures still exercise every transition, and did only the intended `*.expected.json` items change?
