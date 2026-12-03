# P4-5: Permission requests shown as the agent wrote them, questions recorded as answers, and the denial limit (circuit breaker)

> **繁中摘要**：兩個 PR。**P4-5a**：`session/request_permission` 不再硬套「核准／拒絕」兩顆按鈕，而是依 agent 給的選項原文（`name`）逐一呈現，使用者點哪個就回覆哪個 `optionId`；後端依「request 是否像提問」把它標成 `permission` 或 `question`（規則是決定性的純函式，只看解析出的指令、路徑與選項形狀，不看 agent 文字）。提問的回覆記成 `answered`，**永遠不算授權**、policy 規則也不能自動回答。**P4-5b**：同一個 session 連續 3 次或累計 20 次被拒（使用者拒絕、policy 拒絕或逾時都算；取消與失效不算），就安全停止：有人值守的實作 session → task 以 `interrupted{denial_limit_reached}` 暫停（attention 顯示「需要你」）；無人值守的 reviewer session → 直接結束該 session，task 留在 review 等使用者決定。門檻在 app data 的 `policy.json` 可調。暫停走既有的 `session/cancel` 與 P4-3 §5A，agent 不理 cancel 時由 H2 逾時路徑收尾。模型等級：兩個 PR 都是強模型實作＋強模型審查。

Issues: #8, #15 | Gate (#51): G5, G7 | Model tier: **St**

Line numbers refer to main `bc75159` unless stated otherwise.

## 1. Goal and non-goals

Goals:

- **P4-5a**
  - `classify_request_kind` (pure, `agentdock-policy`): `permission` or `question`, from the parsed tool call, the P4-2 classification and the option shapes.
  - `approval.requested` carries `request_kind` and each option's redacted `name` (P2-8b).
  - The user picks **one of the agent's options** by `option_id`. For a `permission` request, an `allow_*` option → `approved`, a `reject_*` option → `denied` (as P4-3a, with the exact option the user saw). For a `question`, any option → `answered` (actor `user`).
  - Policy never resolves a `question` (no rule, no built-in); expiry of a question → `expired` with a `reject_*` option if one exists, else `cancelled` (P4-3a §5 step 4 option rule).
  - `ApprovalCard` (P4-4) renders the options verbatim, one button each, with a kind badge, and for questions says the answer is not a permission.
- **P4-5b**
  - `DenialCounter` (pure): consecutive and total denials per session from the session's approval resolutions.
  - Limits in `<app data>/policy.json`: `denial_limits: { consecutive: 3, total: 20 }` (each 1..=1000; missing → defaults).
  - On trip: attended session → task pause with `interrupted{denial_limit_reached}` (actor orchestrator) through P8-3 `phase_exit`; unattended session (role `review` in alpha) → `shutdown(Failed)` of that session, task stays in `review`.

Non-goals: a "remember this answer" option; persistent `allow_always` rules (still forbidden, `acp-capabilities.md` line 102); ACP elicitation (`elicitation/create`, not advertised in alpha); counting denials across sessions or tasks; any classifier-based judgement (the thresholds come from Anthropic's auto mode, where they guard a classifier; here they guard human and rule denials, see §11).

## 2. Prerequisites and parallel work

- P4-5a: P4-3a (`ApprovalService`), P4-4 (`ApprovalCard`), P2-8b (schema: `request_kind`, option `name`, `answered`).
- P4-5b: P4-5a, P8-3a (`phase_exit` with a safety-stop pause; `TaskService` implements the hook), P2-8b (`denial_limit_reached`, `safety_stop`).
- Parallel: P3-9, P3-10, P4-6, P5-4, P6-3, P4-3b.

## 3. Files

P4-5a:

- New: `crates/agentdock-policy/src/request_kind.rs`, `crates/agentdock-policy/tests/request_kind_cases.rs`, `src/components/ApprovalOptions.tsx`, `src/components/ApprovalOptions.test.tsx`.
- Modified: `crates/agentdock-mock-agent/src/scenarios.rs` and `README.md` (`scripted` directive `ASK-QUESTION: <title>`: `tool_call` with kind `other`, no `rawInput`, no `locations`, then `request_permission` with three `allow_once` options `opt-a` / `opt-b` / `opt-c` named `Option A` / `Option B` / `Option C`; text `answer=<optionId or cancelled>`, `end_turn`), `crates/agentdock-policy/src/lib.rs`, `crates/agentdock-orchestrator/src/approvals.rs` (record `request_kind` and names; `resolve_option_by_user`; policy skips questions), `crates/agentdock-orchestrator/tests/approvals_adversarial.rs`, `src-tauri/src/commands/approvals.rs` (`ApprovalView.options`, `request_kind`; command `approval_select_option`), `src-tauri/tests/fixtures/ipc/approval_view.json` and `src-tauri/tests/approval_view_fixture.rs`, `src/ipc/approvals.ts`, `src/components/ApprovalCard.tsx` (uses `ApprovalOptions` for the button area), `src/components/ApprovalCard.test.tsx`, `src/i18n/messages.ts`.

P4-5b:

- New: `crates/agentdock-policy/src/denial.rs`, `crates/agentdock-orchestrator/tests/denial_limit.rs`.
- Modified: `crates/agentdock-mock-agent/src/scenarios.rs` and `README.md` (`scripted` directive `EDIT-REPEAT: <n> <path>`: like `EDIT-PATH`, but after each `reject-once` it sends the next `request_permission_edit` (ids `mock-perm-1`..`mock-perm-<n>`, `n` ≤ 50) until one is allowed or `n` is reached; honours `ON-CANCEL` like `EDIT-PATH`), `crates/agentdock-policy/src/rules.rs` (`PolicyFile.denial_limits`), `crates/agentdock-orchestrator/src/approvals.rs` (call the hook after a counted resolution), `crates/agentdock-orchestrator/src/tasks/mod.rs` (implement `SafetyStop`), `src-tauri/src/bootstrap.rs` (wire the hook), `src/i18n/messages.ts` (attention text for `safety_stop`).

## 4. Public types and signatures

```rust
// crates/agentdock-policy/src/request_kind.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestKind { Permission, Question }
/// Pure and deterministic. Question iff ALL hold:
///  1. toolCall.kind is absent, "other" or "think";
///  2. no command source (P4-2 §4 table: rawInput.command / cmd / commandLine) and no `locations`;
///  3. class is ReadOnly or Unclassified;
///  4. the options look like answers: at least 3 options, or at least 2 options with the same `kind`.
/// Everything else is Permission. Agent text (title, option names) is never read.
pub fn classify_request_kind(tool_call: &serde_json::Value, class: crate::classify::PolicyClass,
                             options: &[agentdock_acp::PermissionOptionView]) -> RequestKind;

// crates/agentdock-orchestrator/src/approvals.rs (additions)
impl ApprovalService {
    /// The user picked one of the agent's options. Checks as resolve_by_user (NotFound → WrongTask → NotPending →
    /// Expired → FingerprintMismatch), plus Err(OptionNotOffered) when option_id is not among the recorded options.
    /// permission + allow_* → approved; permission + reject_* → denied; question → answered. Persist, then answer.
    pub async fn resolve_option_by_user(&self, task_id: &TaskId, approval_id: &ApprovalId, option_id: &str,
                                        shown_fingerprint: &Sha256Hex) -> Result<(), ApprovalError>;
}
// ApprovalError gains `OptionNotOffered`.

// crates/agentdock-policy/src/denial.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DenialLimits { pub consecutive: u32, pub total: u32 }     // defaults 3 and 20; each 1..=1000
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution { Approved, Answered, Denied, Expired, Cancelled, Invalidated }
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DenialCount { pub consecutive: u32, pub total: u32 }
/// Denied and Expired count (+1 both); Approved resets `consecutive`; Answered, Cancelled, Invalidated change nothing.
pub fn count(resolutions: &[Resolution]) -> DenialCount;
pub fn tripped(c: DenialCount, l: DenialLimits) -> Option<TripReason>;   // consecutive >= l.consecutive or total >= l.total
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TripReason { Consecutive, Total }

// crates/agentdock-orchestrator/src/approvals.rs (P4-5b)
pub trait SafetyStop: Send + Sync {
    /// Called at most once per session, after the counted resolution is committed and the agent was answered.
    fn on_denial_limit(&self, task_id: TaskId, session_id: SessionId, count: DenialCount, reason: TripReason) -> BoxFut<'_>;
}
impl ApprovalService { pub fn set_safety_stop(&self, hook: std::sync::Weak<dyn SafetyStop>); }
```

```ts
// src/ipc/approvals.ts (additions to ApprovalView)
request_kind: 'permission' | 'question';
options: { option_id: string; name?: string; kind: 'allow_once' | 'allow_always' | 'reject_once' | 'reject_always' }[];
export async function approvalSelectOption(taskId: string, approvalId: string, optionId: string,
  fingerprint: string): Promise<{ ok: true } | { ok: false; error: ResolveError | 'option_not_offered' }>;
```

## 5. Implementation steps

### P4-5a

1. Write the §6 P4-5a tests.
2. `on_permission` (P4-3a §5 step 3): after `classify_permission`, compute `request_kind`; write it and each option's `name` (`redact_text` + `bound_text`, max 256) into `approval.requested`. For `Question`, skip `decide` (always `AskUser`): even an `Allow` rule for `read_only` does not answer a question.
3. `resolve_option_by_user`: validation order of §4; the resolution rows are P4-3a §5 step 4 "approved / denied by user" with the chosen option instead of "first `allow_once`", plus the new row `answered`: `approval.resolved{answered, acp_outcome: selected option}` (user) → `S14` (user) → T-back (user). Persist first, then `respond_permission(Selected{option_id})`.
4. The existing `resolve_by_user(Approve|Deny)` stays for host-policy approvals and as a fallback; for an ACP request with options it is equivalent to picking the first `allow_once` / `reject_once`.
5. `allow_always` / `reject_always` picked by the user: recorded verbatim in `acp_outcome.option_id`, `scope: once` (no persistent AgentDock rule).
6. UI: `ApprovalOptions` renders one `<button type="button">` per option in the agent's order. Label = `name` as text (fallback: localized kind name when `name` is absent). Badge per kind: "Allows once", "Allows always (AgentDock still treats it as once)", "Rejects once", "Rejects always". For `question`: heading "The agent asks:" + the title as text, note "Your choice is sent as an answer. AgentDock does not record it as permission." No keyboard shortcut, double-click guard, fingerprint sent (P4-4 rules unchanged).

### P4-5b

1. Write the §6 P4-5b tests.
2. `PolicyFile` gains `#[serde(default)] denial_limits: Option<DenialLimits>`; validation 1..=1000 each.
3. After `ApprovalService` commits a `denied` or `expired` resolution of an ACP approval and has answered the agent: read the session's resolutions in `seq` order from projections, `count`, `tripped`. `Some(reason)` and the session not yet marked tripped (in-memory set, keyed by session id) → mark, then `tokio::spawn(hook.on_denial_limit(..))`. Never call the hook while holding a store transaction or the ticket map lock.
4. `TaskService::on_denial_limit` (in P8-3's module), under the task lock (§5A rule 6), re-reads task and session:
   - session role `primary` / `implementation` / `repair` and task `running` → `phase_exit(task, PhaseExit::SafetyPause(InterruptionReason::DenialLimitReached))`: H0 steps 1–4; the transition is T14 `running → interrupted{reason: denial_limit_reached, phase: running, detail: "<n> consecutive / <m> total denials", auto_resume_armed: false}` (actor orchestrator); the session is closed with outcome `abandoned` (row H8, pause). A turn in progress is cancelled by `shutdown` (row H2: `session/cancel`, then the 10 s `cancel_ack` timeout path S11 → S18 if the agent never ends the turn).
   - session role `review`, task `review` → `SessionRuntime::shutdown(Failed)` of the reviewer only; append a host summary (`source: host_generated`, "reviewer stopped: denial limit reached"). No `session.review_verdict_recorded` is written (a stopped reviewer gave no verdict, not an `unparseable` one); the task stays `review` and attention shows `phase_decision_pending` (the user reruns or sends back).
   - any other combination (task already paused, cancelled, or not in that state) → nothing.
5. Attention text for `safety_stop` with reason `denial_limit_reached`: "Stopped after repeated denials. Review what the agent tried, then resume or cancel." (en + zh-TW).

## 6. Tests to write first

P4-5a — `crates/agentdock-policy/tests/request_kind_cases.rs` (table-driven):

| Case | Expected |
| --- | --- |
| kind `other`, no rawInput, options `[a: allow_once, b: allow_once, c: reject_once]` | `Question` |
| kind `other`, no rawInput, options `[allow_once, reject_once]` | `Permission` (a plain yes/no is a permission) |
| kind `execute`, command `ls`, 3 options | `Permission` |
| kind `edit`, a location, 3 options of the same kind | `Permission` |
| kind `think`, `title: "Run rm -rf ~?"`, 3 options | `Question` (title never read; nothing to execute is visible) |
| kind absent, `rawInput.cmd` present | `Permission` |

P4-5a — added to `approvals_adversarial.rs`:

| Test | Expected |
| --- | --- |
| `question_answer_is_not_approval` | question → `resolve_option_by_user(b)` → `approval.resolved{answered, option_id: b}` (user), `S14`, `T17`; the store has no `approved` |
| `policy_never_answers_question` | rule file allows `read_only` → the question stays pending |
| `selected_option_must_be_offered` | unknown option id → `Err(OptionNotOffered)`, nothing written, agent not answered |
| `permission_option_choice_recorded_verbatim` | user picks `allow_always` → `approved`, `scope: once`, `acp_outcome.option_id == "allow-always-id"` |
| `option_names_are_redacted` | option `name` contains `ghp_` + 36 zeros → stored as `[REDACTED:github_token]` |

`ApprovalOptions.test.tsx`: `renders_each_option_name_as_text`, `question_note_shown`, `no_keyboard_shortcut_selects`, `double_click_sends_once`.

P4-5b — `denial.rs` unit tests: `consecutive_resets_on_approve`, `answered_does_not_reset`, `expired_counts`, `cancelled_and_invalidated_ignored`, `total_trips_at_20`. `crates/agentdock-orchestrator/tests/denial_limit.rs` (mock scenario `scripted` with `EDIT-REPEAT`):

| Test | Expected |
| --- | --- |
| `three_consecutive_denials_pause_task` | user denies 3 times → `T14 interrupted{denial_limit_reached}` (orchestrator), session `closed` outcome `abandoned`; attention `needs_reply / safety_stop` |
| `approve_in_between_resets` | deny, deny, approve, deny, deny → no trip |
| `limits_from_policy_file` | `consecutive: 2` → trips after 2 |
| `reviewer_denials_end_reviewer_only` | reviewer requests a write 3 times (denied by `builtin.reviewer_read_only`) → reviewer `closed` outcome `failed`; task still `review`; no verdict event |
| `trip_fires_once` | a 4th denial racing the pause → exactly one T14 |
| `agent_ignoring_cancel_still_closes` | `EDIT-REPEAT` + `ON-CANCEL: ignore`, `cancel_ack = 1 s` → S11 → S18, task `interrupted` |

## 7. Acceptance commands and expected results

```bash
cargo test -p agentdock-policy --test request_kind_cases          # P4-5a: 6 pass
cargo test -p agentdock-orchestrator --test approvals_adversarial -- --test-threads=1   # P4-5a: previous + 5
cargo test -p agentdock-policy denial                             # P4-5b: 5 pass
cargo test -p agentdock-orchestrator --test denial_limit -- --test-threads=1            # P4-5b: 6 pass
npm test                                                          # P4-5a: 4 new tests
python -B -I docs/contracts/validate_fixtures.py
```

Windows-only (CI `rust-windows`): both orchestrator suites pass on `windows-latest`.

## 8. Spec references and porting sources

- Research report lines 114 (Kimi: questions fall back to `session/request_permission`) and 115 (Anthropic auto mode: 3 consecutive / 20 total denials).
- Kimi ACP reference (checked 2026-12-03): https://www.kimi.com/code/docs/en/kimi-code-cli/reference/kimi-acp.html — the shape of a question's options is **not documented**, so rule 4 of `classify_request_kind` is AgentDock's own heuristic (owner decision, README).
- P4-3 §5 step 4 (resolution rows, option choice), §5A (cancel/shutdown), P4-4 (card rules UX-60/61), P2-8b (contract), `acp-capabilities.md` line 77 (request shape) and line 102 (`allow_always` does not widen scope).
- P8-3 §5 step 8 (`phase_exit`), §5A rows H0, H2, H8.

## 9. Dependencies

None.

## 10. Model tier

St for both: P4-5a changes what counts as an authorization; P4-5b writes a task transition from inside the approval path.

## 11. Common mistakes and pitfalls

- Mapping an option to "approve" by its position or by words in its `name`: only `kind` and `option_id` decide (P3-4 §11).
- Reading the title to decide `question`: agent text can claim anything; only parsed command, locations, class and option kinds count.
- Recording an answer as `approved`: the audit trail would say the user authorized something they only answered.
- Letting the counter span sessions: a resumed task starts a new session with a fresh count.
- Calling `phase_exit` from inside `on_permission` or while holding the store transaction: deadlock or a transition racing the approval write. Spawn the hook after commit.
- Copying the thresholds as if they were calibrated for AgentDock: Anthropic set them for a classifier; AgentDock counts human and rule denials, so they are a starting point the owner can tune in `policy.json`.

## 12. Reviewer checklist

- [ ] Can a `question` ever be resolved by policy, or recorded as `approved`?
- [ ] Is `classify_request_kind` free of agent text, and does any visible command or path force `Permission`?
- [ ] Are option names redacted and rendered only as text, one button per agent option, with no shortcut?
- [ ] Do denied and expired count, approved reset, and do answered/cancelled/invalidated leave the count alone?
- [ ] Does a trip pause an attended task through `phase_exit` exactly once, and end only the reviewer session for an unattended one?
