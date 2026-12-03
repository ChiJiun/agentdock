# P2-8: Contract additions for the alpha harness borrowings (session config snapshot, client fs record, permission questions, safety stops, review verdict, acceptance checklist)

> **繁中摘要**：擁有者在 2026-12-03 決定把研究報告「大廠內部 coding harness 設計」中 8 個 alpha 借鏡項目加進 v0.1.0-alpha。其中需要改事件契約的部分全部集中在本包，沿用 PR #108 的做法：同一個 PR 同時改 schema、`agentdock-core` 的 Rust payload 與規則、`validate_fixtures.py`（語意規則＋mutation）、fixture、`events.md`／`attention.md`／`README.md` 的 Enforcement boundary 與 ADR-0003 的鏡像段落。分三個子 PR：**P2-8a**（`session.config_reported` 啟動與模式快照、`session.client_method_handled` 檔案操作紀錄）、**P2-8b**（permission 請求可標為「提問」、選項原文 `name`、新的 approval 狀態 `answered`、沒有 `reject_*` 選項時的拒絕標記 `approval.resolved.refusal`（讓熔斷能計入）、兩個安全停止的中斷原因、熔斷事件 `session.denial_limit_reached` 與 attention 原因 `safety_stop`）、**P2-8c**（`session.review_verdict_recorded`、T28 只允許 `user`、驗收清單 `task.acceptance_recorded`、T28／T29 帶未驗證項目確認 `acceptance_ack`）。三個子 PR 必須依序合併（a → b → c）。新事件只放進新的 fixture 14，不在既有 fixture 前段插入（避免 store mutation 測試的硬編索引位移）；fixture 01 只改 T28 那一行的 actor。P2-8b 另加一個 store migration（`approvals.request_kind` 與 `approvals.refusal`），讓 store 端也能拒絕把非提問記成 `answered`，並讓 P4-5b 從 projection 讀到 refusal。§3 改成搜尋指令驅動：每項連動（新欄位、enum 值、事件型別、硬編計數、migration）都附可重跑的 `rg` 指令，列出的行號只供參考；每個子 PR 實作前與開 PR 前都要重跑、更新所有命中處，驗收含 workspace 層級的 `cargo clippy --all-targets`。store 端規則查 `events` 表一律限定 `authority_id = ? AND seq < ev.seq`（store 先 insert 再 project，重建 projection 時表內已有未來事件），並以「每個 fixture 重建後 projection 與 append 時一致」的 store 測試把關。reviewer session 的寫入一律記為 `denied/read_only_session`。本包只定契約，行為由 P3-9、P3-10、P4-5、P4-6、P6-3、P8-3 實作。全部是 additive 變更（`schema_version` 不變），唯一的收窄是 T28 的 actor。模型等級：強模型實作＋強模型審查。

Issues: #7, #8, #10 | Gate (#51): G3 (event log), G7 (host policy) | Model tier: **St** (strong model implements and reviews)

Line numbers refer to main `3584f3a` unless a line names another commit (README "Status" line). Lines first checked at `bc75159` lie in files that did not change between `bc75159` and `3584f3a`, so they are the same at `3584f3a`.

**This is a contract packet.** CONVENTIONS §0 rule 4 ("do not edit ADRs or contracts") does not apply to it: like PR #108 it edits `docs/contracts/` and the "Enforcement boundary" section that ADR-0003 mirrors (the validator requires both copies to be identical). It must not change anything else in ADR-0003.

## 1. Goal and non-goals

Goals (all additive unless marked):

| Sub-PR | Change | Used by |
| --- | --- | --- |
| P2-8a | New event `session.config_reported` (D): permission mode, model, effort, agent version, each `reported` or `unknown` | P3-10 |
| P2-8a | New event `session.client_method_handled` (T): one ACP client `fs/*` request AgentDock executed or refused | P4-6 |
| P2-8b | `approval.requested.request_kind` (`permission` default, `question`); optional `name` on each `acp.options[]` item; `ApprovalState` / `approval.resolved.state` value `answered`; optional `approval.resolved.refusal` (`denied` / `expired`) that marks a refusal of a permission request offering no `reject_*` option, so that P4-5b can count it; store columns `approvals.request_kind` (so the projector can enforce `answered`) and `approvals.refusal` (so P4-5b can read the marker from the projection), one migration | P4-5a, P4-5b |
| P2-8b | `InterruptionReason` values `denial_limit_reached`, `workspace_trust_required`; `AttentionReason` value `safety_stop` and its rule | P4-5b, P8-3a (for P3-9) |
| P2-8b | New event `session.denial_limit_reached` (D): the circuit breaker tripped for this session | P4-5b, P8-3b |
| P2-8c | New event `session.review_verdict_recorded` (D) on the reviewer session | P8-3b |
| P2-8c | **Narrowing**: `T28 review → pr` actors `["user"]` (was `["user", "orchestrator"]`) | P8-3b |
| P2-8c | New event `task.acceptance_recorded` (D) and `$defs` `AcceptanceChecklist`, `AcceptanceItem` | P6-3 |
| P2-8c | Optional `acceptance_ack` on `task.state_changed` (T28/T29 only): the unverified item ids the user acknowledged | P8-3b |

Non-goals: any behaviour (launching, approving, executing fs requests, pausing, UI); ACP `terminal/*` (V1); automatic acceptance verification (V1); an agent-facing channel for "claimed" acceptance items (V1); `schema_version` bump.

## 2. Prerequisites and parallel work

- P2-8a: P2-2, P2-3, P2-5 (core payloads, transition guard and projector are merged; this packet extends them).
- P2-8b: P2-8a (it builds on P2-8a's schema, validator and fixture 14, see "Order").
- P2-8c: P2-8b (its verdict rule reads P2-8b's `session.denial_limit_reached`).
- Parallel: everything that does not edit `crates/agentdock-core/src/payload/*`, `docs/contracts/*`, `crates/agentdock-store/src/projector/*`. P3-5a merged as `b500ee4` (PR #102) after `bc75159`: it only adds `crates/agentdock-core/src/output.rs` and `tests/output_governor.rs`, and the §3 searches had no hit in either when this packet was written. P2-8b's migration and those of P3-10b and P6-3 take the next free number when they merge (README "Shared files").
- Order: **sequential**, P2-8a → P2-8b → P2-8c. Each one rebases on the previous (they all touch the schema, the validator, fixture 14 and the `README.md`/ADR-0003 mutation tables; P2-8c's verdict rule also reads P2-8b's `session.denial_limit_reached`).
- Dependants: P3-10 (a), P4-5 (b), P4-6 (a), P6-3 (c), P8-3a (b: the trust-gate pause), P8-3b (c). P3-9 writes no events; P8-3a records its refusals.

## 3. Files

**This section is search-driven, not a complete list** (CONVENTIONS §0 rule 6). Every change that ripples into existing code (a new field, enum value, event type, hard-coded count or migration) is given with a search command. Before implementing each sub-PR, and again before opening it, re-run each command on the current main over `crates`, `src-tauri` and every other workspace member (plus `docs/contracts` / `docs/decisions` where the command names them) and update **every** hit, whether listed below or not. The line numbers are the hits known when the packet was written, at main `3584f3a` (see the line-number note at the top), for orientation only. `cargo clippy --workspace --all-targets -- -D warnings` (§7) finds missed struct literals and exhaustive `match`es; hard-coded counts, string assertions and rules that silently reject a new value are found only by the searches.

Contracts and docs (fixed files):

- `docs/contracts/schema/agentdock.schema.json`: `EventType`, new `*Payload` defs, an envelope `allOf` arm per new type; `InterruptionReason` (line 115), `ApprovalState` (line 302), `AttentionReason` (line 657), `AcpPermissionContext` options (line 326), `TaskStateChangedPayload` (line 730), `ApprovalRequestedPayload` (line 975), `ApprovalResolvedPayload.state`
- `docs/contracts/validate_fixtures.py`: `Replay` handlers for the new types; `approval_resolved` actor table (line 903) and the `allow_`/`reject_` option check (line 930) gain `answered`; the actor table's `cancelled` entry depends on `refusal`: absent → `user` / `orchestrator` (unchanged), `denied` → `user` / `policy`, `expired` → `policy` / `orchestrator` (the actor check runs before the option check, so the table itself must change, not a later branch); the `policy_rule_id` check (`actor == policy` and state `approved` / `denied`) also covers `cancelled` with `refusal: denied` by `policy` (`refusal: expired` needs none, like `expired`) (line 912); the `cancelled` branch (line 926) gains the `refusal` option rule; interruption rules (near line 474); `Replay.attention` (near line 1271, P2-8b); new `_m_*` functions and their `MUTATIONS` rows
- `docs/contracts/generate_fixtures.py`: new `f14`; regenerated `fixtures/14-harness-additions.jsonl` / `.expected.json` (and fixture 01, R8)
- `docs/contracts/events.md` (catalog rows), `docs/contracts/acp-capabilities.md` (lines 93, 95, 96; §5 step 6), `docs/contracts/attention.md` (P2-8b), `docs/contracts/checkpoint-and-replay.md` (P2-8b: `answered` never authorizes an operation)
- `docs/contracts/transitions.json` and `docs/contracts/state-machines.md` (P2-8c, T28 only; the validator checks they are equal)
- `docs/contracts/README.md` "Enforcement boundary" and `docs/decisions/0003-task-session-event-contracts.md` (the mirrored section and the counts of R3 / R4 only; updating these counts follows PR #108; nothing else in the ADR changes)

New code (fixed files): `crates/agentdock-core/src/payload/session.rs` (a, b, c: the new session payloads) and `src/payload/task.rs` (c: `TaskAcceptanceRecordedPayload`, `AcceptanceChecklist`, `AcceptanceItem`, `AcceptanceAck`); `src/payload/approval.rs` (b: `RequestKind`, `Refusal`; `ApprovalResolvedPayload` (line 103) gains `refusal: Option<Refusal>`; `validate`: `answered` requires `acp_outcome.outcome == selected`; `refusal` requires `state: cancelled` and `acp_outcome.outcome == cancelled`); `tests/payload_rules.rs` (one positive and one negative case per new rule); `crates/agentdock-store/tests/contract_mutations.rs` (one store-side rejection per sub-PR, as PR #110 did).

Ripple changes (search command → known hits → what every hit needs):

- **R1 New event types** (a: 2, b: 1, c: 2; `EventBody` variants `SessionConfigReported`, `SessionClientMethodHandled`, `SessionDenialLimitReached`, `SessionReviewVerdictRecorded`, `TaskAcceptanceRecorded`).
  `rg -n "event_bodies!|match .*body|EventBody::" crates src-tauri`
  Every exhaustive `match` on `EventBody` handles the new variants. Known: `crates/agentdock-core/src/payload/mod.rs` (`event_bodies!`, the `pub use` lists at lines 42–60, the generated matches at 108 and 115); `crates/agentdock-store/src/projector/apply.rs` `apply` (lines 81–247, no `_` arm: add the new types to the "no projection row" arm at lines 236–243; P3-10b and P6-3 later move theirs into their own arms); `crates/agentdock-store/src/projector/lifecycle.rs` `before()` (lines 379–461, it has a `_` arm, so it compiles unchanged: add one arm per new type with the §5 rules, R10). Also check `recovery_rules.rs` 69 / 175, `tests/append_seq.rs` 282 and `tests/contract_fixtures.rs` 42 / 109 for a rule the new type needs.
- **R2 Known event-type count** (32 → 34 (a) → 35 (b) → 37 (c)).
  `rg -n "KnownEventType::ALL|all [0-9]+ known event types|exactly [0-9]+ of them" crates src-tauri`
  The number in the hits is the count **before** this sub-PR: 32 for P2-8a, 34 for P2-8b, 35 for P2-8c; each sub-PR sets it to its own result. Known at `bc75159` (P2-8a): `crates/agentdock-core/src/enums.rs` 575 (comment "exactly 32 of them") and 581 (`assert_eq!(KnownEventType::ALL.len(), 32)`), `tests/fixtures_payload.rs` 33 (comment); its assertion at lines 34–38 compares the decoded types with `KnownEventType::ALL`, so fixture 14 must contain every new type. Payload enums stay inline in their payload (as `OperationFailedPayload.properties.effect` does); a new top-level `$defs` enum must also go into `deferred_to_p2_2` (`enums.rs` 586) or the `check!` list, or the `uncovered` assertion (609) fails.
- **R3 Fixture count** (13 → 14, a).
  `rg -n "13 fixtures|all_13|len\(\), 13" crates src-tauri` and `rg -n "13 committed|each of the 13|13 streams" docs/contracts docs/decisions`
  Known: `crates/agentdock-core/tests/common/mod.rs` 33 (message); `crates/agentdock-store/tests/contract_fixtures.rs` 13 and 15 (rename the test, assert 14); `docs/contracts/README.md` 52 and 72; ADR-0003 89, 109 and 153. P8-1 also says "13" (README "Existing document issues").
- **R4 Mutation count** (104 → 114 (a) → 132 (b) → 155 (c)).
  `rg -n "negative mutations" docs/contracts docs/decisions` (not the number: it differs per sub-PR and other numbers match it by accident)
  Known at `bc75159`: contracts README line 32, ADR-0003 lines 24 and 153, and `validate_fixtures.py` (the check itself and its summary line). `check_enforcement_docs` (`validate_fixtures.py` line 2544; its summary line is 1411) requires each of the two files to contain `"<current count> negative mutations"`; the Enforcement boundary section itself names the mutations, not the count (add the new names to both copies).
- **R5 Payload fields** (b: `ApprovalRequestedPayload.request_kind`, `AcpPermissionOption.name`, `ApprovalResolvedPayload.refusal`; c: `TaskStateChangedPayload.acceptance_ack`).
  `rg -n "(ApprovalRequestedPayload|AcpPermissionOption|TaskStateChangedPayload|ApprovalResolvedPayload) \{" crates src-tauri`
  Every struct literal adds the new field as `None`. Known on main (b): `crates/agentdock-store/src/recovery.rs` 89 (`ApprovalResolvedPayload`, the recovery `invalidate` builder). Known (c): `crates/agentdock-core/tests/transitions_exhaustive.rs` 48 (`task_payload`), `crates/agentdock-store/src/recovery.rs` 352. Known on main since P3-5b merged (`3584f3a`): `crates/agentdock-orchestrator/tests/common/mod.rs` 361 (`TaskStateChangedPayload`), 664 (`AcpPermissionOption`), 670 (`ApprovalRequestedPayload`), 721 and 762 (`ApprovalResolvedPayload`): the P2-8 sub-PR updates them (README "Shared files"). The definitions: `src/payload/approval.rs` 25 (`request_kind: Option<RequestKind>`, rule "only with `source: acp_permission`"), `src/payload/common.rs` 204 (`name: Option<String>`, skipped when `None`), `src/payload/task.rs` 58 (`acceptance_ack: Option<AcceptanceAck>` and one `validate` arm; its doc comment at line 77, "7 clauses", becomes 8). A literal written without the space before `{` escapes the pattern; clippy (§7) catches it.
- **R6 Enum values** (b: `InterruptionReason::{DenialLimitReached, WorkspaceTrustRequired}`, `ApprovalState::Answered` / `ResolvedState::Answered`, `AttentionReason::SafetyStop`).
  `rg -n "InterruptionReason::|ApprovalState::|ResolvedState::|AttentionReason::|match p\.state" crates src-tauri`
  Decide per hit: an exhaustive `match` fails to compile until handled; a rule may silently reject or mis-handle the new value. Known hits that change: `crates/agentdock-core/src/enums.rs` 116 and 144 (the enums), `src/payload/approval.rs` 82 (`ResolvedState`); `src/attention.rs` (P8-1a's port of `Replay.attention`): `ALL` (line 60) and `as_str`, the `TaskState::Interrupted` branch (lines 299–310: both new reasons → `needs_reply / safety_stop`, before the `unviewed` case; rule-for-rule identical to the validator), test `interrupted_variants` (line 690), and `enums_match_the_json_schema` then requires the schema value; `tests/payload_schema_sync.rs` 150 (`ResolvedState` then requires `answered`); `crates/agentdock-store/src/projector/lifecycle.rs` 810–815 and 873–881 (R10). `Interruption::validate` (`common.rs` 122–140) already rejects `auto_resume_armed` for every reason except `quota_exhausted` / `rate_limited`, like the schema. Known hits checked as needing no change at `bc75159` (re-check them): `recovery_rules.rs` 70, 80, 180 and `recovery.rs` 91 (only `invalidated` / `host_crashed`); `facts.rs` 97–106 and 239 (`answered` is not `pending`); `lifecycle.rs` 1246–1249 (a question has no operation); `apply.rs` 88–93 and `tests/contract_fixtures.rs` 131–138 (`_ => false` disarms the new reasons). Frontend (CONVENTIONS §0 rule 6): `rg -n "interruption_needs_decision|needs_review|user_paused|approved|deny_reason" src` finds TS unions or labels that list these values (no hit at `bc75159`; P8-1b, P4-4 and P4-6b may add them before this lands): each gets `safety_stop`, `answered`, the new interruption reasons or `read_only_session`.
- **R7 Schema `allOf` transcription**.
  `rg -n "allof_clause_counts|payload_enums_match_schema" crates/agentdock-core/tests`
  Known: `tests/payload_schema_sync.rs` 189–199: `TaskStateChangedPayload` 7 → 8 (c), `ApprovalRequestedPayload` 1 → 2 (b), new rows for `ApprovalResolvedPayload` (b: 2 clauses, `answered` and `refusal`) and each new payload with an `allOf`; `payload_enums_match_schema` gains the new payload enums. Both lists are allow-lists today: a new `$defs` entry with an `allOf`, or a new payload enum, that nobody adds is never checked. P2-8a adds the reverse check to the same file: `every_allof_def_is_listed` walks `/$defs/*/allOf` and fails for any definition missing from the `allof_clause_counts_match_the_transcription` table, and `every_property_enum_is_checked` walks every `enum` under `properties` (and `items`) of **every** `$defs` entry, not only `*Payload` (nested objects included, e.g. `acp_outcome/properties/outcome`; this covers the new `ConfigValue.status` / `source` and `AcceptanceItem.status`), and fails for any JSON pointer that `payload_enums_match_schema` does not `check` (move the pointers into one shared `const` list so both tests read it). `AcceptanceItem.verification` is a `oneOf` of two shapes whose `kind` is a `const`, which the walk does not see: `payload_enums_match_schema` checks the set of those `const`s (`check`, `manual`) against the Rust enum explicitly. Top-level `$defs` enums stay covered by `enums.rs` `enums_match_schema` (R2). Write them first. At `bc75159` two property enums are unchecked (`Session/properties/archived_by`, `StreamMessage/properties/kind`; each gets a `check` or a `NOT_TRANSCRIBED` entry with a reason), and five `$defs` have an `allOf` and no row: `Approval` (1), `Operation` (1, a `$ref` to `OperationKindRules`), `OperationRecordedPayload` (1, the same `$ref`), `EventEnvelope` (4) and `StreamMessage` (4). Each gets a row with its count if Rust transcribes it, otherwise it goes into an explicit `NOT_TRANSCRIBED` list in the test with a one-line reason the implementer verified; the reverse check fails for any definition in neither list.
- **R7b Schema keyword subset** (c: `AcceptanceChecklist.items` and `acceptance_ack.unverified_item_ids` are bounded with `maxItems: 64`).
  `rg -n "VALUE_KEYS|minItems|^Allowed:" docs/contracts`
  Known: `validate_fixtures.py` 80–83 (`VALUE_KEYS`: add `maxItems`, otherwise `check_keywords` rejects the schema) and 168–169 (the `minItems` check: add the matching `maxItems` check, "more than N items"); `docs/contracts/README.md` line 46 (the "Allowed:" keyword list gains `maxItems`). "`item_id` unique" is not a schema keyword (`uniqueItems` compares whole objects): it is a `Replay` rule and a Rust `validate` rule.
- **R8 T28 actors → `["user"]`** (c).
  `rg -n "T28|review_passed" crates src-tauri docs/contracts`
  Known: `crates/agentdock-core/tests/transitions_exhaustive.rs` 826–837 (`merge_is_not_reachable_from_review_without_reconcile` walks T28 with `A::Orchestrator` and expects `NoUnreconciledOperations`; after the narrowing the actor check (`transitions/mod.rs` 401) fails first, so change its actor to `A::User` and add `t28_rejects_orchestrator` expecting `TransitionError::Actor { rule: "T28", actor: Orchestrator }`); `transitions/mod.rs` 34 embeds `transitions.json` (no Rust table change); `docs/contracts/generate_fixtures.py` 448 (`fx.tr(t, "pr", "review_passed")` gets actor `USER`) and `fixtures/01-happy-path-pr.jsonl` line 36. Already `user`: `tests/contract_mutations.rs` 757; fixtures 06, 09, 11.
- **R9 Migration `approvals.request_kind` and `approvals.refusal`** (b).
  `rg -n "MIGRATIONS\[0\]|user_version|version, 2|pre-v2|supported, 1" crates src-tauri` and `rg -n "FROM approvals|INTO approvals|APPROVAL_COLUMNS" crates src-tauri`
  New `crates/agentdock-store/src/migrations/000N_approval_request_kind.sql` (the next free number when it merges): `ALTER TABLE approvals ADD COLUMN request_kind TEXT;` (NULL = `permission`) and `ALTER TABLE approvals ADD COLUMN refusal TEXT;` (NULL = no refusal marker; `denied` / `expired`), and a row in `MIGRATIONS` (`src/lib.rs` 93 on main `3584f3a`). Without `request_kind` the projector cannot refuse `answered` on a permission request; without `refusal` P4-5b, which counts from the projection, cannot tell a refusal from a turn cancel (both are `state = cancelled`). Known: `src/projector/apply.rs` 511 (`approval_requested` writes `request_kind`) and 538–559 (`approval_resolved`: its `UPDATE approvals SET …` also sets `refusal = ?` from `p.refusal`, NULL when absent), `lifecycle.rs` 241 (`approval()` reads it) and 1388 (the unit-test helper builds the schema from `MIGRATIONS[0]` only: apply every migration); if this is the first migration to land (README "Shared files"), `tests/lock_and_migrate.rs` 114–121 (`v1_v2`), 212 (`pre-v2`), 214, 217, 226, 254, 270 (version asserts) and 293 (`supported == 1`): derive them from `MIGRATIONS.len()`. `src/projector/mod.rs` 205–222 (`approval_row`) is exposed by P4-5a.
- **R10 Store-side rules** (`lifecycle.rs`, the store copy of the validator's lifecycle rules; not found by a search, implement each). **Every query these rules run against the `events` table is bounded by `authority_id = ?` and `seq < ?` (the `seq` of the event being applied; CONVENTIONS §0 rule 7)**: `insert_and_project` (`append.rs` 203–226) inserts the event before the projector runs, so an unbounded "at most one per session" counts the event itself, and `rebuild_projections` (`recovery.rs` 263–290) replays with every later event already in the table, so an unbounded rule sees a future verdict or checklist, rejects valid history and rolls the whole rebuild back (the store then does not open). "The latest" means the greatest `seq` inside that bound. Projection tables need no bound. Projection rows hold the state before the event **except** the stamps `route()` writes first (`apply.rs` 79–80 call `route` before `lifecycle::before`; `route`, line 252, sets `tasks.last_seq` / `updated_at` and `sessions.last_seq` to this event): a rule must not read those columns as "the previous event". P2-8a makes `rebuild_projections` callable from the store tests as `#[doc(hidden)] pub` (not product API), with a doc comment stating its preconditions: it takes the store mutex itself (never call it while holding it, e.g. inside `transact`), deletes every projection row and the `recovery_open` bracket in `meta` and rebuilds them from the events, and on any refusal rolls everything back (fail closed):
  - (a) `session.client_method_handled`: a `fs_write_text_file` on a session whose role is `review` must be `denied` with `deny_reason: read_only_session`, and `read_only_session` is legal only there (session role from the `sessions` projection).
  - (b) `approval_requested` (line 668): `request_kind: question` only with the question shape (`classified_kind` `read_only` / `unclassified`, every option `allow_once`, at least two). `approval_resolved`: the actor table `match p.state` (lines 810–815) gains `Answered` (`&[ActorKind::User]`), and its `Cancelled` arm becomes `match p.refusal` — the actor table's `cancelled` entry depends on `refusal`: absent → `user` / `orchestrator` (unchanged), `denied` → `user` / `policy`, `expired` → `policy` / `orchestrator` (the actor check runs before the option check, so the table itself must change, not a later branch); the `policy_rule_id` check (`actor == policy` and state `approved` / `denied`) also covers `cancelled` with `refusal: denied` by `policy` (`refusal: expired` needs none, like `expired`); `answered` only when the request's `request_kind` is `question`; the option-kind check (lines 873–881) lets only `Approved` pick an `allow_*` option today, so `answered` must also require `allow_*`. Next to that check, the `refusal` rule of §5 step 2 (no `reject_*` option offered; actors of the refusal value).
  - (b) `task_transition`, next to the existing interruption rules (lines 1270–1290): `denial_limit_reached` / `workspace_trust_required` only by `orchestrator` and only from their source states; `denial_limit_reached` needs an earlier `session.denial_limit_reached` of one of the task's sessions (query `events` by `type` and `task_id` with the `seq < ?` bound, index `events_task`).
  - (a, b, c) `before()` (lines 379–461): one arm per new event type with the §5 rules, reading projection state (session state and role, task state, `entered_verifying_seq`, `checks`) or the `events` table with the `seq < ?` bound (index `events_session`: "at most one per session" counts earlier rows only; "denial after verdict" looks for an earlier verdict; the latest `task.acceptance_recorded` of the task is the greatest earlier `seq`). (c) `task_transition` checks `acceptance_ack` on T28 / T29 against that latest earlier checklist.

- **R11 Read-model `$defs`** (`Task`, `Session`, `Approval`: `additionalProperties: false`; `0001_init.sql` lines 46–49 say the projection columns follow them, and `models.sample.json` is validated against them). Later packets cannot edit contracts (CONVENTIONS §0 rule 4), so the model fields for the projection columns of this contract go in here, all optional (absent in `models.sample.json`, which stays valid):
  `rg -n "\"(Task|Session|Approval)\": \{" docs/contracts/schema/agentdock.schema.json` and `rg -n "Columns follow the schema" crates/agentdock-store/src/migrations`
  (a) `Session.config_snapshot?: SessionConfigReportedPayload` and `Session.permission_requests_received?: integer >= 0` (P3-10b's columns `config_snapshot_json`, `permission_requests_received`); (b) `Approval.request_kind?: "permission" | "question"` and `Approval.refusal?: "denied" | "expired"` (R9's columns); (c) `Task.acceptance?: AcceptanceChecklist` (P6-3's column `acceptance_json`). Each migration that adds such a column says in its SQL comment which model property it stores.

Fixture edits (excluded from the ~400-line budget, CONVENTIONS §0 rule 5). **No event is inserted into an existing fixture**: `crates/agentdock-store/tests/contract_mutations.rs` addresses fixture events by hard-coded index (e.g. lines 1317–1525), so every insertion would shift them. Instead P2-8a creates `docs/contracts/fixtures/14-harness-additions.jsonl` (+ `.expected.json`, generator function `f14`, named like `f01`…`f13`, and added to the tuple of the `__main__` loop, `generate_fixtures.py` lines 1191–1194, before `samples`) and each later sub-PR appends to it:
- P2-8a: one task whose session writes `session.config_reported{trigger: session_ready}` immediately before its S02 (same transaction, session still `starting`), one `agent_update`, and two `session.client_method_handled` (one allowed, one denied); one child session with role `review` whose turn has one `session.client_method_handled{fs_write_text_file, denied, read_only_session}`.
- P2-8b: one `approval.requested{request_kind: question}` (options all `allow_once`) answered by the user; one `approval.requested{request_kind: permission}` offering only `allow_once` options that the user refuses: `approval.resolved{cancelled, refusal: denied, acp_outcome: cancelled}` (user) → T17 (user), no S14, then the agent ends its turn (S15, adapter); two more such requests in later turns of the same session, one refused by a rule — `approval.resolved{cancelled, refusal: denied, policy_rule_id}` (policy) → T17 (policy) — and one that expires — `approval.resolved{cancelled, refusal: expired}` (policy) → T17 (policy), each followed by S15, with one ordinary request approved by the user between them (it resets the consecutive count, so the session matches what P4-5b would write: no `session.denial_limit_reached`) (these two are the positive cases of the `policy` actor rows and add no mutation; the `refusal` `if/then` gets its own, `refusal_on_denied_state`, and the `policy` row's `policy_rule_id` requirement gets `policy_refusal_without_rule_id`, so b has 18); one session with `session.denial_limit_reached` followed by `T14 interrupted{denial_limit_reached}`; one `T09 interrupted{workspace_trust_required}`.
- P2-8c: one reviewer session with `session.review_verdict_recorded{mergeable}` then T28 by `user` with `acceptance_ack`; one reviewer with `session.denial_limit_reached` then `review_verdict_recorded{unparseable, error: denial_limit}`; one `task.acceptance_recorded` sequence that ends with an `item_changed` (`failing` → `passed` by `user`) **after** the T28 that carries `acceptance_ack` (so a rule that reads a later checklist fails the rebuild test of §6). The only edit to an existing fixture is fixture 01 line 36 (R8): one field, no index shift.

Crate deps used: agentdock-core: serde, serde_json, thiserror; agentdock-store: agentdock-core, rusqlite, serde_json; agentdock-orchestrator: agentdock-core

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
  deny_reason?: "read_only_session" | "not_absolute" | "outside_scope" | "needs_confirmation" | "protected_path"
              | "secret_path" | "too_large" | "not_utf8" | "io_error" | "client_fs_disabled",
              // read_only_session: a write from a session whose role is review (P4-6b, checked first)
  path: RedactedText (max 4096),   // workspace-relative with '/' when inside the scope; otherwise "[outside workspace]"
  bytes?: integer >= 0,            // bytes returned (read) or written (write); allowed only
  turn_id?: TurnId
}
  allOf: decision=denied → required [deny_reason], bytes absent; decision=allowed → deny_reason absent

ApprovalRequestedPayload  += request_kind?: "permission" | "question"   // only when source=acp_permission
AcpPermissionContext.options[] += name?: RedactedText (max 256)       // the agent's option text, redacted
ApprovalState, approval.resolved.state += "answered"
  allOf (resolved): state=answered → required [acp_outcome] and acp_outcome.outcome="selected"
ApprovalResolvedPayload += refusal?: "denied" | "expired"   // a refusal answered `cancelled` because no reject_* option was offered
  allOf (resolved): refusal present → state="cancelled", required [acp_outcome] and acp_outcome.outcome="cancelled"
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

Rust (`agentdock-core`): one struct per payload with the `if/then` rules as `PayloadRules::validate` arms (same style as `SessionOutputLimitedPayload`), enum variants added in `enums.rs`; inline payload enums become named Rust enums in the payload module, as `OperationFailedPayload.effect` is `FailureEffect` (`crates/agentdock-core/src/payload/operation.rs` 235 on main `3584f3a`) — for `session.client_method_handled` (P2-8a) they are `ClientFsMethod`, `ClientMethodDecision` and `ClientFsDenyReason` in `payload/session.rs` (public as `agentdock_core::payload::session::*`; serde `snake_case`, checked by `payload_enums_match_schema`), which P4-6 uses directly instead of declaring copies; `EventBody` variants `SessionConfigReported`, `SessionClientMethodHandled`, `SessionDenialLimitReached`, `SessionReviewVerdictRecorded`, `TaskAcceptanceRecorded`.

**Rust names** (CONVENTIONS §0 rule 10 (a): each new schema value set has exactly one Rust definition, here in `agentdock-core`; later packets `use` / `pub use` these and never declare their own copy — P4-5 `RequestKind` / `DenialLimits` / `TripReason`, P4-6 `FsDenyReason`, P6-3 `AcceptanceStatus` / `Verification`, P8-3 `parse_verdict`). Derives and serde attributes follow the existing payload types (`string_enum!` for plain string enums, `snake_case`); the variants are the schema values above.

```rust
// crates/agentdock-core/src/payload/session.rs
pub struct ConfigValue { pub status: ConfigValueStatus, pub value: Option<String>, pub source: Option<ConfigValueSource> } // P2-8a
pub enum ConfigValueStatus { Reported, Unknown }                                                     // P2-8a
pub enum ConfigValueSource { AcpSessionModes, AcpConfigOptions, AcpAgentInfo }                       // P2-8a
pub enum ConfigTrigger { SessionReady, AgentUpdate }                                                 // P2-8a
pub enum ClientFsMethod { FsReadTextFile, FsWriteTextFile }                                          // P2-8a
pub enum ClientMethodDecision { Allowed, Denied }                                                    // P2-8a
pub enum ClientFsDenyReason { ReadOnlySession, NotAbsolute, OutsideScope, NeedsConfirmation, ProtectedPath,
                              SecretPath, TooLarge, NotUtf8, IoError, ClientFsDisabled }             // P2-8a
pub enum DenialTrip { Consecutive, Total }                                                           // P2-8b
pub struct DenialLimits { pub consecutive: u32, pub total: u32 }                                     // P2-8b, the `limits` object
pub enum ReviewVerdict { Mergeable, Blocking, Unparseable }                                          // P2-8c
pub enum ReviewVerdictError { NoBlock, MultipleBlocks, WrongNonce, BadJson, Inconsistent, TooLarge,
                              TurnNotEnded, DenialLimit }                                            // P2-8c
// crates/agentdock-core/src/payload/approval.rs
pub enum RequestKind { Permission, Question }                                                        // P2-8b
pub enum Refusal { Denied, Expired }                                                                 // P2-8b
// crates/agentdock-core/src/payload/task.rs
pub struct AcceptanceChecklist { pub version: u8, pub items: Vec<AcceptanceItem> }                   // P2-8c
pub struct AcceptanceItem { pub item_id: String, pub description: String, pub verification: Verification,
                            pub status: AcceptanceStatus, pub evidence: Option<AcceptanceEvidence> } // P2-8c
pub enum AcceptanceStatus { Failing, Claimed, Passed }                                               // P2-8c
pub enum Verification { Check { check_name: String }, Manual }                                       // P2-8c, tagged by `kind`
pub enum AcceptanceEvidence { Check { check_id: CheckId }, UserConfirmed { user_confirmed_at: Timestamp } } // P2-8c, untagged
pub enum AcceptanceChange { Defined, ItemChanged }                                                   // P2-8c
pub struct AcceptanceAck { pub unverified_item_ids: Vec<String> }                                    // P2-8c
```

## 5. Implementation steps

1. Write the §6 checks first (mutations fail before the rules exist).
2. **Semantic rules** in `validate_fixtures.py` `Replay`, and the same rules in the store projector (§3 `lifecycle.rs`) except the one marked *validator-only*. Every "earlier", "at most one" and "latest" below means among the events **before** the one being checked (`Replay` sees only those; the store bounds its `events` queries with `seq < ?`, R10):
   - P2-8a `session.config_reported`: the session exists and is not `closed`/`failed`/`disconnected`; `trigger: session_ready` only **before S02, in the same transaction, while the session is still `starting`** — the validator checks that the session is `starting` and that the very next event of the log is that session's `S02 starting → idle` (P3-10b writes both in one transaction; the "next event" part is *validator-only*: the store sees one event at a time and checks only `starting`); `trigger: agent_update` only when the session is `idle`, `active` or `awaiting_permission`.
   - P2-8a `session.client_method_handled`: the session is `active` or `awaiting_permission` (fs requests belong to a prompt turn); actor `orchestrator`. A `fs_write_text_file` on a session whose role is `review` is `denied` with `deny_reason: read_only_session`; `read_only_session` appears on nothing else (a reviewer never writes through AgentDock, P4-6b).
   - P2-8b `answered`: only for an approval whose `approval.requested` has `request_kind: question`; only actor `user` (never `policy`, `orchestrator`, `recovery`); `acp_outcome.outcome` must be `selected`; the session and task follow-ups are the same as for `approved` (`S14` with the same actor, then T-back). `request_kind: question` is accepted only with `source: acp_permission`, only when `classified_kind` is `read_only` or `unclassified`, and only when every option has kind `allow_once` and there are at least two (the P4-5a rule; a request that names a command or a path, or offers `allow_always` / `reject_*`, is never a question).
   - P2-8b `refusal`: only on a `cancelled` resolution of an `acp_permission` approval whose `request_kind` is not `question` and whose `approval.requested` options contain **no** `reject_*` option (with one, a refusal must select it as `denied` / `expired`). The actors are those of the state it stands for, not of `cancelled`: `refusal: denied` → `user` or `policy` (`policy` must name `policy_rule_id`, as for `denied`); `refusal: expired` → `policy` or `orchestrator` (no `policy_rule_id`, as for `expired`). Both the validator and the store change the **actor table** itself (§3 line 43, R10 (b)): the actor check runs before any option check. Follow-ups as for `cancelled`: no `S14` (the agent is answered `cancelled` and ends its turn, S15 by `adapter`), T-back for a blocking approval with the resolution's actor (`orchestrator` → T-back by `policy`, as the P4-5a question expiry). Why: an agent that offers no reject option would otherwise turn every human, rule or timeout refusal into a plain `cancelled` that P4-5b cannot tell from a turn cancel, and so never trip the denial limit. `acp-capabilities.md` line 102's paragraph gains one sentence saying this.
   - P2-8b `checkpoint-and-replay.md`: add one sentence to the approval rules: an `answered` approval never authorizes an operation and never counts as `approved` for Rule 3 or for any host-policy grant.
   - P2-8b attention, refusals: **unchanged** (decision). A refusal that ends a coding session's turn (P4-5a steps 3c–3d) leaves the task `running` with an `idle` session whose last turn was `cancelled`, which `Replay.attention` already shows as `background / workflow_step` (line 1262–1266, the same as a user's turn cancel). Kept because: the user pressed Reject themself, or saw the request as `needs_reply / approval_pending` for its whole TTL before it expired, or configured the rule that refused it; three refusals in a row trip `safety_stop` (P4-5b); and a new rule would be one more contract change and mutation for a case dogfood (P9-2) has not shown yet. The task timeline shows each refusal (P4-4's collapsed line). Revisit in V1 if dogfood shows users miss it.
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
4. Rust: payload structs, `PayloadRules::validate` arms, `EventBody` variants, `payload_schema_sync` entries; projector `apply.rs` accepts the new types (no projection columns except `approvals.request_kind` and `approvals.refusal`, R9: `approval_resolved` writes `refusal`) and treats `answered` as a resolution; `lifecycle.rs` as in §3 R10.
5. Regenerate fixtures with `generate_fixtures.py`, hand-check the new events, write `14-harness-additions.expected.json` (its attention items include `needs_reply / safety_stop`). No other `*.expected.json` changes: nothing is inserted into fixtures 01–13, and the T28 actor of fixture 01 does not affect attention.
6. Docs: catalog rows in `events.md` (`session.config_reported` D, `session.client_method_handled` T, `session.review_verdict_recorded` D, `task.acceptance_recorded` D); `acp-capabilities.md` mapping table: `current_mode_update` / `config_option_update` → `session.config_reported{trigger: agent_update}`; `fs/read_text_file`, `fs/write_text_file` → `session.client_method_handled` (the whole line 96 row, so that it says what P4-6 does: "Only `fs/read_text_file` and `fs/write_text_file`, and only for an adapter whose `client_fs` is on: executed by AgentDock in Rust inside the task's workspace scope, never silently. A path outside the scope or one that would need confirmation, a secret-file read and a protected-path write are refused (alpha has no approval card for them). A request that reaches AgentDock's handler while the session is in a prompt turn is normally recorded once as `session.client_method_handled`, allowed or refused. These are not recorded: (1) a write over 4 MiB, refused `-32602` by the ACP client before AgentDock's handler sees it; (2) requests still queued when the connection closes, answered `-32603` by the ACP client; (3) a request whose turn has already ended when it is handled (refused, nothing executed); (4) a request whose session leaves its turn before its record is appended (refused; a write already renamed in that window stays on disk and is logged); (5) a request whose record cannot be stored because the event store fails (refused; a write already renamed stays on disk and is logged); (6) every later request of that session after such a store failure (refused, nothing executed); (7) a write whose host process crashes after the rename and before the record is stored. Enforcement is issue #8; fixture 14 exercises both decisions." The "These are not recorded" list is the same as P4-6 §11 "Paths that leave no record"; a change to one changes both. **The `terminal/*` part of the row is kept**, as its own row "`terminal/*` client methods (V1; not advertised in alpha)" with the existing text unchanged: "Executed by AgentDock under host policy (path checks, approvals), never silently." and the operation-kind sentence (a class that maps to an operation kind runs only as an `Operation` with its own host-policy approval; other classes are recorded as `session.tool_call`), so V1 keeps that rule); the "UI may claim" table gains "Permission mode set by AgentDock" (only when `requested_permission_mode` equals the reported `permission_mode`).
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
| a | `client_fs_write_allowed_on_reviewer` | the reviewer's `fs_write_text_file` turned into `decision: allowed` (no `deny_reason`, `bytes: 1`) |
| b | `answered_permission_request` | `answered` on a `request_kind: permission` approval |
| b | `policy_answers_question` | `answered` by actor `policy` |
| b | `question_with_command_class` | `request_kind: question` with `classified_kind: git_push` |
| b | `denial_limit_by_user` | `interrupted{denial_limit_reached}` by actor `user` |
| b | `trust_required_from_pr` | `interrupted{workspace_trust_required}` from `pr` |
| b | `answered_without_selected_outcome` | `answered` with `acp_outcome.outcome: cancelled` |
| b | `question_on_host_policy_approval` | `request_kind: question` with `source: host_policy` |
| b | `question_with_reject_option` | `request_kind: question` whose options include `reject_once` |
| b | `refusal_with_reject_offered` | `cancelled` with `refusal: denied` on an approval whose options include `reject_once` |
| b | `expired_refusal_by_user` | `cancelled` with `refusal: expired` by actor `user` |
| b | `refusal_on_denied_state` | schema: `approval.resolved{state: denied, refusal: denied}` (the `refusal` `if/then`, §4: `refusal` present → `state: cancelled`) |
| b | `policy_refusal_without_rule_id` | `approval.resolved{cancelled, refusal: denied}` by actor `policy` without `policy_rule_id` (§5 line 171: a policy refusal names its rule, as a policy `denied`) |
| b | `trust_required_by_user` | `interrupted{workspace_trust_required}` by actor `user` |
| b | `safety_stop_auto_resume_armed` | schema: `interrupted{denial_limit_reached, auto_resume_armed: true}` (the existing `Interruption` `if/then`, schema line 165) |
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

Counts: a 10, b 18, c 23. Each mutation breaks one rule and asserts that rule's message; `safety_stop_auto_resume_armed` is a schema mutation: the existing `Interruption` `if/then` (schema line 165, mirrored by `Interruption::validate`) rejects it before replay reaches the interruption rules, so it asserts that schema error, and no replay rule is added for it. Not every rule has its own mutation. These §5 rules are covered only by fixture 14 passing and by the Rust and store tests: `session_ready` followed by the session's S02 (validator-only, see above); `agent_update` only while `idle`/`active`/`awaiting_permission`; the S14 / T-back follow-ups of `answered`; the session states allowed for `session.denial_limit_reached`; `claimed` only by `adapter`; the actors of `any → failing`; `defined` without `evidence` and `item_id`. Rust: `payload_rules.rs` one positive and one negative case per new `if/then`; `payload_schema_sync.rs` covers the new defs; `attention.rs` unit test for `safety_stop` (P2-8b); `transitions_exhaustive.rs` as in §3 (P2-8c); `contract_mutations.rs` one store-side rejection per sub-PR (config snapshot after close and a reviewer write `allowed`; `answered` by policy, and `approval.resolved{cancelled, refusal: denied}` by `policy` without `policy_rule_id` (`Err(Rejected)`, the store side of `policy_refusal_without_rule_id`); adapter `passed`), each built from fixture 14 or from an inline event list, never by inserting into fixture 01. P2-8b also adds `refusal_is_projected` to `crates/agentdock-store/tests/contract_fixtures.rs`: after fixture 14 replays, its three refused approvals have `approvals.refusal` = `'denied'` (the user's), `'denied'` (the rule's) and `'expired'` (the expiry), and every other approval `NULL`, and `rebuild_projections` gives the same values (the comparison at lines 85–92 checks only id, state and consumed).

Store tests for "rules read only the past" (R10, CONVENTIONS §0 rule 7), in `crates/agentdock-store/tests/contract_fixtures.rs`:

| Sub-PR | Test | Expected |
| --- | --- | --- |
| a | `rebuild_matches_append_for_every_fixture` | for each of the 14 fixtures: append every event, dump the projection tables (`tasks`, `sessions`, `turns`, `approvals`, `operations`, `checks`; every column, rows ordered by primary key) through a raw `rusqlite` connection, call `Store::rebuild_projections()` → `Ok`, dump again → identical. Later sub-PRs extend fixture 14, so this covers their rules too. |
| b | `denial_limit_event_not_counted_against_itself` | inline events: one session, one `session.denial_limit_reached` → appended (`Ok`); a second one on the same session → `Err(Rejected)`. |
| c | `rebuild_ignores_later_verdict_and_checklist` | inline events: reviewer session, `session.denial_limit_reached`, then `review_verdict_recorded{unparseable, error: denial_limit}`; a checklist, T28 with `acceptance_ack`, then an `item_changed` that leaves no unverified item → all appended; `rebuild_projections()` → `Ok`. |

Mutation check of the bound (manual, results in the PR description): remove `seq < ?` from the "at most one" query → `denial_limit_event_not_counted_against_itself` and the fixture replay fail at append; remove it from the "denial after verdict" query or from the latest-checklist query → `rebuild_matches_append_for_every_fixture` (fixture 14) and `rebuild_ignores_later_verdict_and_checklist` fail with "projection rebuild at seq …". Restore the bound afterwards.

## 7. Acceptance commands and expected results

```bash
python -B -I docs/contracts/validate_fixtures.py      # exit 0; 14 fixtures; mutations 104 → 114 (P2-8a) → 132 (P2-8b) → 155 (P2-8c)
cargo test -p agentdock-core                           # payload_rules, payload_schema_sync, fixtures_payload, transitions_exhaustive, attention unit tests pass
cargo test -p agentdock-store                          # all suites: contract_fixtures (14, rebuild_matches_append_for_every_fixture), contract_mutations, lock_and_migrate, projector unit tests
cargo clippy --workspace --all-targets -- -D warnings  # every test target of every workspace member compiles (struct literals, exhaustive matches)
npm run typecheck                                      # only matters when the R6 `src/` search has hits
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
- Trusting the compiler to find every use: it finds exhaustive matches (`apply.rs` `apply`, `lifecycle.rs` line 811) and struct literals, but not hard-coded counts (`enums.rs` line 581, `contract_fixtures.rs` line 15, `payload_schema_sync.rs` clause counts) or rules that silently reject a new value (`lifecycle.rs` lines 873–881). Re-run the §3 search commands on the current main (another PR may have added a hit since this packet was written) and handle every hit.

## 12. Reviewer checklist

- [ ] Is every change additive except T28, and is `schema_version` unchanged?
- [ ] Does every new `if/then` have a schema rule, a Rust rule and a mutation?
- [ ] Can any actor other than `user` write `answered`, any non-`orchestrator` actor write a safety-stop interruption, or `adapter` mark an acceptance item `passed`?
- [ ] Does `crates/agentdock-core/src/attention.rs` implement the `safety_stop` rule exactly like `Replay.attention`, and does `transitions_exhaustive.rs` pass with T28 user-only?
- [ ] Was every new event added to fixture 14 (none inserted into earlier positions of existing fixtures)?
- [ ] Were the §3 search commands re-run on the main the PR is based on, and is every hit handled (exhaustive matches, struct literals, hard-coded counts 32 → 37, 13 → 14, clause counts, 104 → 155, the `answered` option-kind check and the `refusal` rule, the migration and `lock_and_migrate.rs`)? Does `cargo clippy --workspace --all-targets -- -D warnings` pass?
- [ ] Can a `mergeable` verdict (or anything written by `orchestrator`) move a task from `review` to `pr`?
- [ ] Are the Enforcement boundary sections in `docs/contracts/README.md` and ADR-0003 identical, with the new mutation names and count?
- [ ] Do the regenerated fixtures still exercise every transition, and did only the intended `*.expected.json` items change?
