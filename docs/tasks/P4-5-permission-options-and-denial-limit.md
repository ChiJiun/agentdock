# P4-5: Permission requests shown as the agent wrote them, questions recorded as answers (adapter opt-in), and the denial limit (circuit breaker)

> **繁中摘要**：兩個 PR。**P4-5a**：`session/request_permission` 不再硬套「核准／拒絕」兩顆按鈕，而是每個選項各一顆按鈕，按鈕主標籤是選項種類（允許一次／一律允許／拒絕一次／一律拒絕），agent 給的原文（`name`）只當次要文字，避免 agent 把「一律允許」取名成「Deny」誤導使用者；使用者點哪個就回覆哪個 `optionId`；agent 沒給 `reject_*` 選項時，卡片另加 AgentDock 自己的「拒絕」按鈕（agent 收到 `cancelled`，事件記成 `cancelled` 並帶 `refusal: denied`），policy 拒絕與逾時同樣帶 `refusal`，熔斷照樣計入。**alpha 預設一律當 permission**；「提問」判定是 adapter 層級的 opt-in 旗標 `question_requests`（預設關，claude、codex、gemini、grok 四個 alpha adapter 都不開）。開啟時，只有「沒有指令或路徑、類別是唯讀或未分類、選項全是 `allow_once` 且至少 2 個」的 request 才算提問；有 `allow_always`／`reject_*` 就一定是 permission。提問的回覆記成 `answered`，**永遠不算授權**，policy 也不能自動回答。判定函式只吃 `agentdock-policy` 自己的選項型別，由 orchestrator 從 ACP 型別轉換（維持 crate 依賴方向）。**P4-5b**：同一個 session 連續 3 次或累計 20 次被拒（使用者拒絕、policy 拒絕或逾時都算，包括沒有 reject 選項時帶 `refusal` 的 `cancelled`；一般取消與失效不算）就熔斷：先記 `session.denial_limit_reached`；實作 session 的 task 在 `running` → T14、在 `awaiting_approval`（agent 被拒後立刻送了下一個 request）→ T20，都在已持 task 鎖的情況下經 P8-3 `phase_exit_locked` 以 `interrupted{denial_limit_reached}` 暫停（pending approval 由 phase_exit 取消）；reviewer session → **只** cancel 該 turn（先以 actor `orchestrator` 取消 pending approval，再 `cancel()`，避免被記成使用者取消），verdict／summary／shutdown 一律由 P8-3b 既有路徑寫（`unparseable`，error `denial_limit`），保證單一寫入者。門檻在 app data 的 `policy.json` 可調。模型等級：兩個 PR 都是強模型實作＋強模型審查。

Issues: #8, #15 | Gate (#51): G5, G7 | Model tier: **St**

Line numbers refer to main `3584f3a` unless a line names another commit (README "Status" line). Lines first checked at `bc75159` lie in files that did not change between `bc75159` and `3584f3a`, so they are the same at `3584f3a`.

## 1. Goal and non-goals

Goals:

- **P4-5a**
  - `AdapterConfig.question_requests: bool` (`#[serde(default)]`, default `false`). The built-in templates of the four alpha adapters (claude, codex, gemini, grok; P3-6, P3-8) leave it `false` (owner decision, README open question 20). With it off, every ACP request is a `permission`.
  - `classify_request_kind` (pure, `agentdock-policy`), using only policy-owned types: `OptionKind` (converted from `agentdock_acp::PermissionKind` by the orchestrator) and P4-2's `PolicyClass`.
  - `approval.requested` carries `request_kind` and each option's redacted `name` (P2-8b).
  - The user picks **one of the agent's options** by `option_id`. For a `permission` request, an `allow_*` option → `approved`, a `reject_*` option → `denied` (as P4-3a, with the exact option the user saw). For a `question`, any option → `answered` (actor `user`).
  - **A permission request can always be refused.** When it offers no `reject_*` option, the card adds AgentDock's own **Reject** button. The agent has no option to select, so it is answered `cancelled`, and the resolution is `approval.resolved{cancelled, refusal: denied, acp_outcome: cancelled}` (actor `user`; P2-8b `refusal`). A policy denial of such a request is written the same way with actor `policy`, and its expiry as `refusal: expired` (actor `policy`); P4-3a §5 step 4 writes this shape, P4-5a adds the button. P4-5b counts all three as denials; without the marker an agent could avoid the denial limit by never offering a reject option.
  - Policy never resolves a `question` (no rule, no built-in); expiry of a question → `cancelled` (a question has no `reject_*` option by definition; P4-3a §5 step 4 option rule).
  - `ApprovalCard` (P4-4) renders one button per option: the kind badge is the primary label and the agent's `name` is secondary text (an agent can name an `allow_always` option "Deny"); for questions it says the answer is not a permission.
- **P4-5b**
  - `DenialCounter` (pure): consecutive and total denials per session from the session's approval resolutions (`denied`, `expired`, and `cancelled` with a `refusal`).
  - Limits in `<app data>/policy.json`: `denial_limits: { consecutive: 3, total: 20 }` (each 1..=1000; missing → defaults).
  - On trip: record `session.denial_limit_reached` (P2-8b), then act by session role and task state (§5 P4-5b step 4). P4-5b never writes a verdict, a summary or a session shutdown for a reviewer.

Non-goals: a "remember this answer" option; persistent `allow_always` rules (still forbidden, `acp-capabilities.md` line 102); ACP elicitation (`elicitation/create`, not advertised in alpha); turning `question_requests` on for any alpha adapter; counting denials across sessions or tasks; any classifier-based judgement (the thresholds come from Anthropic's auto mode, where they guard a classifier; here they guard human and rule denials, see §11).

## 2. Prerequisites and parallel work

- P4-5a: P4-3a (`ApprovalService`), P4-4 (`ApprovalCard`), P4-2 (`PolicyClass`), P2-8b (schema: `request_kind`, option `name`, `answered`).
- P4-5b: P4-5a, P8-3a (`phase_exit` with `PhaseExit::SafetyPause`; `TaskService` implements the hook), P2-8b (`denial_limit_reached`, `session.denial_limit_reached`, `safety_stop`).
- Parallel: P3-9, P3-10, P4-6, P5-4, P6-3, P4-3b. **P4-5b and P8-3b both edit `crates/agentdock-orchestrator/src/tasks/mod.rs`** (wave 12): the second to merge rebases. P4-5b does not need P8-3b: the reviewer branch only cancels the turn, and P8-3b tests its own half (`denial_limit_cancel_records_unparseable_verdict`).

## 3. Files

P4-5a:

- New: `crates/agentdock-policy/src/request_kind.rs`, `crates/agentdock-policy/tests/request_kind_cases.rs`, `src/components/ApprovalOptions.tsx`, `src/components/ApprovalOptions.test.tsx`.
- Modified (P3-5b's runtime, on main since `3584f3a`; line numbers at `3584f3a`): `crates/agentdock-orchestrator/src/session_runtime.rs`: `PermissionContext` (line 106) gains `turn_cancel: TurnCancel` and `question_requests: bool` (§5 step 2; copied from `SessionConfig.question_requests`, 118), both set where the context is created (942). **`TurnCancel` holds only a weak sender**: `pub struct TurnCancel { cmds: mpsc::WeakUnboundedSender<LoopCmd>, turn: TurnId }`. `launch_inner` (1689, called by `launch` 1671) calls `cmds.downgrade()` right after creating the channel (1903) and gives the weak sender to `EventLoop` (677, new field `cmds_weak`), which clones it into each context. No strong `UnboundedSender<LoopCmd>` exists outside `SessionRuntime.cmds` (1535): not in `EventLoop`, `Shared`, `PermissionContext`, `ApprovalService` or a spawned task. Reason: the loop stops only when `cmds.recv()` returns `None` (`Next::Cmd(None) => break`, 809), and the drop contract relies on it (rustdoc 1525–1531: dropping the runtime stops the loop and the agent process); one strong clone kept anywhere else would keep the loop, the connection and the agent alive after the runtime is dropped. `TurnCancel::send(&self)` is a plain `fn`, never `async`: if `upgrade()` fails the runtime is gone and it returns without doing anything; otherwise it sends `LoopCmd::Cancel { target: Some(turn), reply }` (649) with a fresh oneshot whose receiver it drops at once (the loop's `let _ = reply.send(..)`, 798, ignores that), and drops the upgraded sender before returning. It never awaits the reply, so it cannot block on the loop even under the `ApprovalService` ticket-map lock; P4-5a still calls it only after releasing that lock (step 3d). It does **not** run `Shared::before_cancel` / `on_turn_cancel` (the approval is already resolved). `#[doc(hidden)] pub fn TurnCancel::detached(turn: TurnId)` (a weak sender whose channel is already gone) is for tests that build a `PermissionContext` by hand. The event loop's `send_cancel` (1024) stays the only place that sends `session/cancel` for a running turn, and with `target` it does nothing once another turn runs. Ripple: `rg -n "PermissionContext \{" crates src-tauri` (known on main: `session_runtime.rs` 942; P4-3a's tests build contexts too and use `TurnCancel::detached`). Test helper: `assert_gone` moves from `crates/agentdock-orchestrator/tests/session_runtime_paths.rs` (59) into `tests/common/mod.rs` (§6 `dropping_runtime_with_pending_permission_ends_agent`).
- Modified (fixed files): `crates/agentdock-acp/src/adapters.rs` (`AdapterConfig` (line 144) gains `#[serde(default)] question_requests: bool`), `crates/agentdock-acp/tests/adapters_config.rs` (default and round trip), `crates/agentdock-store/src/projector/mod.rs` (`ApprovalRow` (line 112), `APPROVAL_COLUMNS` and `approval_row` (lines 205–222) gain `request_kind` and `refusal` (the columns P2-8b adds) and `acp: Option<AcpPermissionContext>` decoded from `acp_json`, unless P4-3a already exposed them), (the mock's `scripted` directive `ASK-QUESTION: <title>` — three `allow_once` options `opt-a` / `opt-b` / `opt-c`, no reject option — is added by P4-3a, P4-3 §3; P4-5a does not edit the mock), `crates/agentdock-policy/src/lib.rs`, `crates/agentdock-orchestrator/src/approvals.rs` (`PermissionKind` → `OptionKind` conversion; record `request_kind` and names; `resolve_option_by_user`; policy skips questions; question expiry, §5 step 3b), `crates/agentdock-orchestrator/tests/approvals_adversarial.rs`, `src-tauri/src/commands/approvals.rs` (created by P4-3a; `ApprovalView.options`, `request_kind`; new command `approval_select_option`), its registration (CONVENTIONS §0 rule 8): `src-tauri/build.rs` (AppManifest), `src-tauri/capabilities/default.json` (`allow-approval-select-option`), `src-tauri/src/lib.rs` (`generate_handler!`), `src-tauri/tests/command_registration.rs` (`COMMANDS` gains `approval_select_option`), `src-tauri/tests/fixtures/ipc/approval_view.json` and `src-tauri/tests/approval_view_fixture.rs`, `src/ipc/approvals.ts`, `src/ipc/contract.ts` and `src/ipc/contract.test.ts` (created by P4-4, the earlier packet; P4-5a adds `REQUEST_KINDS`, `REFUSALS` and `OPTION_KINDS` with their schema pointers: CONVENTIONS §0 rule 10 (a)), `src/components/ApprovalCard.tsx` (uses `ApprovalOptions` for the button area), `src/components/ApprovalCard.test.tsx`, `src/i18n/messages.ts`.
- Ripple (search-driven, CONVENTIONS §0 rule 6: re-run on the current main over `crates`, `src-tauri` and every workspace member before implementing and before opening the PR; update every hit; line numbers known at `bc75159`, orientation only):
  - `AdapterConfig.question_requests` → `rg -n "AdapterConfig \{" crates src-tauri`: every struct literal adds `question_requests: false` (known: `crates/agentdock-acp/src/adapters.rs` 328 `builtin_mock` and 527 unit-test `cfg`, `adapters/discover.rs` 187 (`false` for every known agent), `tests/adapters_config.rs` 44, `src-tauri/src/commands.rs` 157).
  - `ApprovalRow` fields → `rg -n "ApprovalRow \{|APPROVAL_COLUMNS|FROM approvals" crates src-tauri`: every literal and column list (known: `projector/mod.rs` 112, 209).
  - `PermissionKind` is only read (converted by `option_kind`) → `rg -n "PermissionKind::" crates src-tauri` lists the other uses to keep in step if a variant is ever added (known on main `3584f3a`: `crates/agentdock-acp/src/client/events.rs` 99–103, `client/permissions.rs` 231 and 236, `tests/client_mock.rs` 195, `tests/real_agent_e2e.rs` 161, `crates/agentdock-orchestrator/tests/common/mod.rs` 658–662 (an exhaustive `match` that maps to `AcpPermissionOptionKind`) and 855). `ResolvedState` / `ApprovalState` changes are P2-8b's (P2-8 §3 R6).
  - The session's `question_requests` reaches `on_permission` as `PermissionContext.question_requests` (above), filled from `SessionConfig.question_requests: bool` (`session_runtime.rs` 118 on main), which the launcher copies from `AdapterConfig` (P8-3 §5 step 5.3). A context field, not a per-session handler wrapper: the runtime already builds one context per request, and `ApprovalService` stays one handler shared by all sessions. `rg -n "SessionConfig \{" crates src-tauri` (known on main: `tests/common/mod.rs` 299): every literal adds `question_requests: false` (README "Shared files").
  - IPC code `option_not_offered` and the value `answered` reach the frontend → also search `src/` (`rg -n "option_not_offered|ResolveError|'approved'" src`) and run `npm run typecheck` (CONVENTIONS §0 rule 6).

P4-5b:

- New: `crates/agentdock-policy/src/denial.rs`, `crates/agentdock-orchestrator/tests/denial_limit.rs`.
- Modified: `crates/agentdock-mock-agent/src/scenarios.rs` and `README.md` (`scripted` directive `EDIT-REPEAT: <n> <path>`: like `EDIT-PATH`, but after each `reject-once` it sends the next `request_permission_edit` **immediately** (ids `mock-perm-1`..`mock-perm-<n>`, `n` ≤ 50) until one is allowed or `n` is reached; honours `ON-CANCEL` like `EDIT-PATH`), `crates/agentdock-policy/src/rules.rs` (`PolicyFile.denial_limits`), `crates/agentdock-orchestrator/src/approvals.rs` (call the hook after a counted resolution), `crates/agentdock-orchestrator/src/tasks/mod.rs` (implement `SafetyStop`), `src-tauri/src/bootstrap.rs` (created by P3-7; wire the hook), `crates/agentdock-orchestrator/src/tasks/scheduler.rs` (created by P8-3a; `tick()` retries a failed safety pause, §5 P4-5b step 4), `src/i18n/messages.ts` (attention text for `safety_stop`), `src/components/InterruptedTaskNotice.tsx` and `src/components/InterruptedTaskNotice.test.tsx` (created by P8-3a; the `denial_limit_reached` text, §5 P4-5b step 5); used without changing them: P8-3a's `src-tauri/tests/fixtures/ipc/task_view.json` and the `INTERRUPTION_REASONS` array of `src/ipc/contract.ts` (test data, CONVENTIONS §0 rule 10 (a)). When P4-5b merges after P8-3b: also `reviewer_denial_limit_through_hook` in `denial_limit.rs` and the mock directive `REVIEWER-EDIT-REPEAT` (P8-3 §6, "Through the real hook").
- Ripple (search-driven, as for P4-5a): the counter reads `approvals.refusal` (P2-8b R9) → `rg -n "Resolution::|denial::count|from_projection|refusal" crates src-tauri`: every place that turns an approval row into a `Resolution` goes through `Resolution::from_projection` (no hit before P4-5b; P2-8b's `apply.rs` `approval_resolved` must already write the column, otherwise every refusal reads as a plain `cancelled`). `PolicyFile` gains `denial_limits` → `rg -n "PolicyFile \{" crates src-tauri`: every struct literal adds `denial_limits: None` (no hit at `bc75159`: `PolicyFile` is created by P4-3a, so its literals exist only once P4-3a has merged). `TaskService` gains the `SafetyStop` impl → `rg -n "impl SafetyStop|set_safety_stop" crates src-tauri` (the wiring in `bootstrap.rs` and the test services).

## 4. Public types and signatures

```rust
// crates/agentdock-policy/src/request_kind.rs  (no agentdock-acp types: CONVENTIONS dependency direction)
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestKind { Permission, Question }   // = P2-8a `request_kind` (P2-8 §4 line 126); IPC: mirrored by `REQUEST_KINDS` in src/ipc/contract.ts
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionKind { AllowOnce, AllowAlways, RejectOnce, RejectAlways, Unknown }
/// Pure and deterministic. `questions_enabled` = the adapter's `question_requests`.
/// Disabled → always Permission. Enabled → Question iff ALL hold:
///  1. toolCall.kind is absent, "other" or "think";
///  2. no command source (P4-2 §4 table: rawInput.command / cmd / commandLine) and no `locations`;
///  3. class is ReadOnly or Unclassified;
///  4. every option is AllowOnce and there are at least 2 (any AllowAlways, RejectOnce, RejectAlways or Unknown → Permission).
/// Agent text (title, option names) is never read.
pub fn classify_request_kind(tool_call: &serde_json::Value, class: crate::classify::PolicyClass,
                             options: &[OptionKind], questions_enabled: bool) -> RequestKind;

// crates/agentdock-orchestrator/src/approvals.rs (additions)
fn option_kind(k: agentdock_acp::PermissionKind) -> agentdock_policy::request_kind::OptionKind; // 1:1, Unknown → Unknown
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
pub enum Resolution { Approved, Answered, Denied, Expired, RefusalDenied, RefusalExpired, Cancelled, Invalidated }
impl Resolution {
    /// From the approvals projection: `state` and `refusal` columns (P2-8b R9). `cancelled` + `refusal` `denied` →
    /// RefusalDenied, + `expired` → RefusalExpired, no refusal → Cancelled; `pending` → None; an unknown value → None
    /// and a `tracing::warn!` (never counted as Cancelled silently). Strings only: no store type in agentdock-policy.
    pub fn from_projection(state: &str, refusal: Option<&str>) -> Option<Resolution>;
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DenialCount { pub consecutive: u32, pub total: u32 }
/// Denied, Expired, RefusalDenied and RefusalExpired count (+1 both); Approved resets `consecutive`;
/// Answered, Cancelled (a turn or task cancel, a dismissed or expired question) and Invalidated change nothing.
pub fn count(resolutions: &[Resolution]) -> DenialCount;
pub fn tripped(c: DenialCount, l: DenialLimits) -> Option<TripReason>;   // consecutive >= l.consecutive or total >= l.total
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TripReason { Consecutive, Total }

// crates/agentdock-orchestrator/src/approvals.rs (P4-5b)
pub trait SafetyStop: Send + Sync {
    /// Called at most once per session, after the counted resolution is committed and the agent was answered.
    fn on_denial_limit(&self, task_id: TaskId, session_id: SessionId, count: DenialCount, reason: TripReason,
                       limits: DenialLimits) -> BoxFut<'_>;
}
impl ApprovalService { pub fn set_safety_stop(&self, hook: std::sync::Weak<dyn SafetyStop>); }
```

```ts
// src/ipc/approvals.ts (additions to ApprovalView)
// value sources (CONVENTIONS §0 rule 10 (a)), mirrored in src/ipc/contract.ts and checked by contract.test.ts:
//   REQUEST_KINDS ↔ P2-8b `request_kind` enum of `approval.requested` (P2-8 §4); REFUSALS ↔ P2-8b `refusal` enum of
//   `approval.resolved` (P2-8 §4 line 130); OPTION_KINDS ↔ schema `AcpPermissionOptionKind` (line 321 on main `3584f3a`)
request_kind: RequestKind;
refusal?: Refusal;   // only on a resolved `cancelled` approval (P2-8b); drives the collapsed line (P4-4)
options: { option_id: string; name?: string; kind: OptionKind }[];
export async function approvalSelectOption(taskId: string, approvalId: string, optionId: string,
  fingerprint: string): Promise<{ ok: true } | { ok: false; error: ResolveError | 'option_not_offered' }>;
```

## 5. Implementation steps

### P4-5a

1. Write the §6 P4-5a tests.
2. `on_permission` (P4-3a §5 step 3): after `classify_permission`, convert the options with `option_kind`, compute `request_kind` with `ctx.question_requests` (the adapter's `question_requests`, §3); write it and each option's `name` (`redact_text` + `bound_text`, max 256) into `approval.requested`. For `Question`, skip `decide` (always `AskUser`): even an `Allow` rule for `read_only` does not answer a question.
3. `resolve_option_by_user`: validation order of §4; the resolution rows are P4-3a §5 step 4 "approved / denied by user" with the chosen option instead of "first `allow_once`", plus the new row `answered`: `approval.resolved{answered, acp_outcome: selected option}` (user) → `S14` (user) → T-back (user) (accepting rule, CONVENTIONS §0 rule 10 (b): P2-8 §5 line 170 — only on a `question`, only actor `user`, `acp_outcome.outcome == selected`, followed by `S14` and the T-back like `approved`). Persist first, then `respond_permission(Selected{option_id})`.
3b. **A question that expires** (P4-3a's expiry loop finds it pending at `expires_at`): the P4-3 "ACP expired" row cannot apply, because `expired` must select a `reject_*` option and a question has none, and P4-3 §5 step 4's "no reject option" refusal shape does not apply either (P2-8 §5 line 171: `refusal` never on a `question`), so the expiry loop branches on `request_kind == question` before that rule and writes a plain `approval.resolved{cancelled, acp_outcome: cancelled}` with actor **`orchestrator`** (accepting rule: `validate_fixtures.py` 903–904, plain `cancelled` only by `user` / `orchestrator`), then, for a blocking approval, the T-back (T17/T18/T19 by `return_state`) with actor **`policy`** (the timeout is the policy's decision; those transitions allow only `user` / `policy`), in the same transaction. **No `S14`**: the agent is answered `cancelled` and, right after, sent `session/cancel` (step 3d), so it ends its turn and P3-5 writes `S15 awaiting_permission → idle` (adapter, `turn_ended`; its condition `approval_not_pending_after` holds). It is not counted by P4-5b: it carries no `refusal` (a question is not a permission request; P4-5b counts `denied`, `expired` and `cancelled` with `refusal`).
3c. **Refusal without a reject option** (P4-3a §5 step 4 already writes this shape, since P4-3a depends on P2-8b; P4-5a adds the card's Reject button, the `session/cancel` of 3d and the tests below; a `question` keeps 3b and "Dismiss"): a user deny (the card's Reject button or `resolve_by_user(Deny)`), a policy `Deny` or an expiry of a request whose options contain no `reject_*` → in one transaction `approval.resolved{cancelled, refusal: denied | expired, acp_outcome: {outcome: cancelled}}` with the actor of the decision (`user`; `policy` with `policy_rule_id`; `policy` for an expiry), then, for a blocking approval, the T-back with the same actor. **No `S14`**: after commit the agent is answered `cancelled`, then sent `session/cancel` (step 3d), and ends its turn (S15 by `adapter`, as in 3b).
3d. **`cancelled` is followed by `session/cancel`**: ACP does not require an agent to end its turn when a permission request is answered `cancelled`, so after 3b and 3c `ApprovalService` also calls the request's `TurnCancel::send()` (taken from `ctx.turn_cancel` and kept with the ticket; §3: a weak sender, `LoopCmd::Cancel` with `target: Some(turn_id)`, never awaited) after the commit, after answering the agent and after releasing its ticket-map lock; if the runtime is gone it does nothing. **The `cancel_ack` timer**: right after `send()`, `ApprovalService` spawns one task that holds only the ids (task, session, turn) and an `Arc<Store>`, sleeps `AcpTimeouts::cancel_ack`, then re-reads the session from projections: still `awaiting_permission` and its current turn is still that turn → the `tracing` warning below; anything else → nothing. It holds no lock, no sender and no connection while it sleeps. Otherwise the runtime's event loop sends `session/cancel` for that turn only (never for a later turn, never directly on the connection); nothing is written for it. If the agent still has not ended its turn after `AcpTimeouts::cancel_ack` (10 s), log a `tracing` warning and write nothing more: the session stays `awaiting_permission`, so every further permission request of that turn is answered `cancelled` and not recorded (§5A row C5), its other output is still recorded, and the user's cancel or pause closes it through §5A row H3 (its timeout path). No new state or event. **Way out** (CONVENTIONS §0 rule 10 (c)): this is not a pause AgentDock writes; the task stays `running` (coding) or `review` (reviewer) with the session shown as waiting for permission, and the entry is the task view's existing "Pause" / "Cancel task" (P8-3a `TaskActions`: `task_pause` → T14 / T30, `task_cancel`), which close the session through §5A row H3; a paused task resumes with `task_resume` and a new session (P8-3 step 9). Row 4 of the P4-5b step 6 table.
4. The existing `resolve_by_user(Approve|Deny)` stays for host-policy approvals and as a fallback; for an ACP request with options it is equivalent to picking the first `allow_once` / `reject_once` (`Deny` with no reject option → 3c).
5. `allow_always` / `reject_always` picked by the user: recorded verbatim in `acp_outcome.option_id`, `scope: once` (no persistent AgentDock rule).
6. UI: `ApprovalOptions` renders one `<button type="button">` per option in the agent's order. **The kind decides the label, the agent's text does not**: the button's primary text and its accessible name start with the localized kind badge ("Allows once", "Allows always — the agent may stop asking for this kind of operation, and AgentDock cannot see that", "Rejects once", "Rejects always"), styled by kind (allow vs reject); the agent's `name` follows as secondary text in a smaller, muted line labelled as the agent's wording ("Agent's label: …"), rendered as text, never as the button's only or first text. An `allow_always` option the agent named "Deny" therefore still reads "Allows always … — Agent's label: Deny". For `question`: heading "The agent asks:" + the title as text, note "Your choice is sent as an answer. AgentDock does not record it as permission.", plus a "Dismiss" button (→ `cancelled`). For a `permission` request with no `reject_*` option, a last button "Reject" in the reject style, labelled as AgentDock's ("Reject — the agent offered no reject option, so this cancels the request and ends the agent's current turn") → step 3c. One click ends the whole turn (3c, 3d): a coding session stops and waits for the next prompt; a reviewer's turn ends `cancelled`, so P8-3b records `unparseable{turn_not_ended}` (P8-3 §11). No keyboard shortcut, double-click guard, fingerprint sent (P4-4 rules unchanged).

### P4-5b

1. Write the §6 P4-5b tests.
2. `PolicyFile` gains `#[serde(default)] denial_limits: Option<DenialLimits>`; validation 1..=1000 each.
3. After `ApprovalService` commits a `denied` or `expired` resolution, or a `cancelled` one with `refusal` (P4-5a step 3c), of an ACP approval and has answered the agent: read the session's resolutions in `seq` order from projections (each row's `state` and `refusal` through `Resolution::from_projection`), `count`, `tripped`. `Some(reason)` and the session not yet marked tripped (in-memory set, keyed by session id) → mark, then `tokio::spawn(hook.on_denial_limit(..))`. Never call the hook while holding a store transaction or the ticket map lock. The agent may already have sent its next request; that is expected (step 4, `awaiting_approval`).
4. `TaskService::on_denial_limit` (in P8-3's module) takes the task lock (P4-3 §5A rule 6) and, holding the guard, re-reads task and session. It first picks exactly one of the cases below. **Only the four acting cases append** `session.denial_limit_reached{trip, consecutive, total, limits}` (actor orchestrator, P2-8b), as their first write under the guard, then do what the case says; the last case appends nothing. A session that is `closed`/`failed`/`disconnected`, or a reviewer that already has a `session.review_verdict_recorded`, is always the last case.
   - coding session (`primary` / `repair`), task `running` → `phase_exit_locked(&guard, task, PhaseExit::SafetyPause { reason: InterruptionReason::DenialLimitReached, expected: TaskState::Running })` (it already holds the lock, so never `phase_exit`, which takes it again: §5A rule 6): H0 steps 1–4; T14 `running → interrupted{reason: denial_limit_reached, phase: running, detail: "<n> consecutive / <m> total denials", auto_resume_armed: false}` (actor orchestrator); the session is closed with outcome `abandoned` (row H8, pause). A turn in progress is cancelled by `shutdown` (row H2: `session/cancel`, then the 10 s `cancel_ack` timeout path S11 → S18 if the agent never ends the turn).
   - coding session, task `awaiting_approval` (the agent sent its next request before the hook ran, T12) → the same `phase_exit_locked(&guard, .., SafetyPause { reason: DenialLimitReached, expected: TaskState::AwaitingApproval })`: H0 step 2 cancels the pending approval (`approval.resolved{cancelled}` with actor `orchestrator`, `CancelActor::Orchestrator`: a safety pause is not the user's decision; agent answered `cancelled`), then T20 `awaiting_approval → interrupted{denial_limit_reached}` (orchestrator; T20 needs `approval_not_pending_after`, which step 2 makes true), then the session closes with `abandoned`.
   - **`phase_exit_locked` fails** in either coding case after `session.denial_limit_reached` was committed (a store error; `TaskError::Uninterruptible` cannot happen in `running` / `awaiting_approval` in alpha): `tracing::error!`, then the **best-effort cancel** below for that coding session (with no pending approval: `SessionRuntime::cancel()`, so the agent stops working; with one pending: nothing, so the approval is not recorded as cancelled by the user), release the guard and return; the session stays in the tripped set. The scheduler's `tick()` (P8-3a) retries: for each task `running` / `awaiting_approval` whose current coding session has a `session.denial_limit_reached` (one projection query), it calls `phase_exit(task, SafetyPause { reason: DenialLimitReached, expected: <that state> })` again, which writes nothing once the task has left that state. No second `session.denial_limit_reached` is written (P2-8b allows one per session). A resumed task has a new coding session, so the retry never pauses it again.
   - reviewer session (role `review`), task `review`, session `active` / `awaiting_permission` → first `ApprovalService::cancel_for_session(session, CancelActor::Orchestrator)` (P4-3 §4: a pending approval of the reviewer → `approval.resolved{cancelled, acp_outcome: cancelled}` with actor **`orchestrator`**, non-blocking so no T-back, the agent answered `cancelled`; nothing when none is pending), then `SessionRuntime::cancel()` of that session only (its `on_turn_cancel` → `cancel_for_session(.., User)` now finds nothing pending and writes nothing; then `session/cancel`). The order matters: calling `cancel()` alone would record the pending approval as cancelled by the **user** (P3-5's `on_turn_cancel` has no actor), which a safety stop is not, and would inflate P9-2's intervention counts. A request can still arrive between the two calls while the session is `active`; so P4-5b also makes `cancel_for_session` (in `approvals.rs`) use `CancelActor::Orchestrator` whatever `by` says when the session is a reviewer (role `review`, so its approvals are non-blocking) in the tripped set of step 3, and the reviewer's `on_turn_cancel` then records that request as the orchestrator's too. **Nothing else** here: no verdict, no summary, no shutdown, no task transition. Then, still under the guard, `TaskService::note_reviewer_denial_trip(&task)` (P8-3 §4) wakes P8-3b's step 2 for that review round. P8-3b stays the single writer of the reviewer's verdict, summary and shutdown: if the reviewer ignores `session/cancel` for `AcpTimeouts::cancel_ack`, P8-3b step 2 (d) records `unparseable{denial_limit}` and shuts it down itself (P4-5b never shuts a reviewer down). Whichever of P4-5b and P8-3b merges second adds the `note_reviewer_denial_trip` call (both edit `tasks/mod.rs`, wave 12). When the turn ends (`cancelled`), P8-3b's existing path is the single writer: it takes the task lock after the turn ended, finds the `session.denial_limit_reached` and, without parsing the output, records one `session.review_verdict_recorded{unparseable, error: denial_limit}` + host summary → `shutdown(Failed)` (P8-3 §5 P8-3b step 4). The task stays `review`.
   - reviewer session already `idle` (the turn ended before the hook), task `review` → the event only. P8-3b takes the task lock only after the turn ended (P8-3 §5 P8-3b step 2): if it has not written the verdict yet, it then finds the event and records `unparseable{denial_limit}` without parsing; if it had already written it, this hook saw the verdict under the same lock and did nothing (first sentence of this step).
   - **appending `session.denial_limit_reached` fails** (store error) in any acting case → `tracing::error!`, then a **best-effort stop of the agent** by the "best-effort cancel" rule below (nothing is written for it; its errors are logged and ignored), and the session is removed from the tripped set as in the last case, so the next counted resolution trips again.
   - **Best-effort cancel** (used by the two failure paths of this step): the agent should stop working even when the store refused the trip, but a cancel must not record a pending approval under the wrong actor. Coding session: if it has a pending approval (blocking, so P4-3 §4 `cancel_for_session(.., Orchestrator)` would return `Err(Rejected)` and `SessionRuntime::cancel()` would record it as cancelled by the **user**), do nothing more — the pending card keeps the agent waiting and the user decides it; otherwise `SessionRuntime::cancel()` of that session (its `on_turn_cancel` finds nothing pending and writes nothing). Reviewer session: `cancel_for_session(session, CancelActor::Orchestrator)` first (non-blocking, so allowed), then `SessionRuntime::cancel()`, the same order as the acting reviewer case above.
   - any other combination (session `closed`/`failed`/`disconnected`, a reviewer with a verdict, task already paused, cancelled, or in another state) → nothing, and no event. The session is removed from the tripped set of step 3 in this case, so that it is not left marked without an event: a later denial on the same session (it can only happen if the session is still live, e.g. the task returns to `running`) is counted again from the projections and may trip again. The acting cases keep the mark: P2-8b allows one `session.denial_limit_reached` per session.
5. Attention text for `safety_stop` with reason `denial_limit_reached`: "Stopped after repeated denials. Review what the agent tried, then resume or cancel." (en + zh-TW). **The way out of this pause** (CONVENTIONS §0 rule 10 (c)): (1) **entry**: the task's attention item `needs_reply / safety_stop` (P2-8 §5 line 174) leads to the task; there P8-3a's `InterruptedTaskNotice` (shown for every `interrupted` task, always with "Resume task" and "Cancel task", P8-3 step 11) gets this text for `TaskView.interruption.reason == 'denial_limit_reached'` in place of its generic one, and the timeline above it shows each refusal (P4-4's collapsed lines); (2) **commands**: "Resume task" → `task_resume(task_id)`, "Cancel task" → `task_cancel(task_id)`; (3) **resume path**: T44 (user) with `resume_phase` = `interruption.phase` → `queued` → P8-3a `prepare` closes the tripped session (already `closed` by the pause) and launches a new coding session that `supersedes` it, so the counter starts at zero for the new session (it counts per session, step 3) and the trust gate is checked again; cancel → T46. A tripped **reviewer** session does not pause the task (step 4): its way out is P8-3b's `FindingsPanel` (`reviewer.denial_limit`, then `review_rerun` / `review_send_back` once the reviewer is closed). Accepting rules for the writes of step 4 (CONVENTIONS §0 rule 10 (b)): P2-8 §5 line 176 (`session.denial_limit_reached`: actor `orchestrator`, session `idle` / `active` / `awaiting_permission`, at most one per session) and line 175 (`interrupted{denial_limit_reached}` only by `orchestrator`, only by T14 / T20, only after that event, never `auto_resume_armed`).
6. **State × UI exit table** (CONVENTIONS §0 rule 10 (c); the same rows appear in P8-3 step 11, which owns the components). Every row has Resume or Cancel.

    | State / sub-case | Written by | What the user sees | What they press → command | Then |
    | --- | --- | --- | --- | --- |
    | `interrupted{denial_limit_reached}` from `running` (T14) or `awaiting_approval` (T20) | P4-5b step 4 | attention `needs_reply / safety_stop`; `InterruptedTaskNotice` with the step 5 text, "Resume task", "Cancel task"; the refusals in the timeline | "Resume task" → `task_resume`; "Cancel task" → `task_cancel` | T44 (user) → `queued` → a new coding session (counter 0, trust gate re-checked); or T46 (user) → `cancelled` |
    | same, the user leaves the task and comes back (app restarted) | — | the same Notice (it reads only `TaskView`; the pause is in the store) | as above | as above |
    | `review`, the reviewer tripped the limit (no task pause) | P4-5b step 4 → P8-3b | `FindingsPanel` "stopped after repeated denials … closes it shortly", review buttons disabled; `TaskActions` "Pause", "Cancel task" | "Pause" → `task_pause`; "Cancel task" → `task_cancel`; after the reviewer closes, "Rerun review" → `review_rerun` / "Send back" → `review_send_back` | T30 → `interrupted{user_paused}` (P8-3 step 11) / T32 → `cancelled` / a new reviewer / T27 |
    | `running` / `review` with a session left `awaiting_permission` after a refusal the agent ignored (step 3d, no new event) | P4-5a step 3d | the session shown as waiting for permission, no pending card; `TaskActions` "Pause", "Cancel task" | "Pause" → `task_pause`; "Cancel task" → `task_cancel` | §5A row H3 closes the session; T14 / T30 → `interrupted{user_paused}`, or T16 / T32 → `cancelled` |
    | the hook's `pause_for_safety` failed (step 4 retry pending) | P4-5b step 4 | the session already `closed`; the task still `running` / `awaiting_approval` until `tick()` retries; `TaskActions` "Pause", "Cancel task" | "Pause" → `task_pause`; "Cancel task" → `task_cancel` | T14 / T20 → `interrupted{user_paused}` (the retry then finds the task no longer in `expected` and writes nothing, P8-3 step 8.0), or T16 / T21 → `cancelled` |

## 6. Tests to write first

P4-5a — `crates/agentdock-policy/tests/request_kind_cases.rs`: **9 `#[test]` functions**, one per row:

| Test | Input | Expected |
| --- | --- | --- |
| `disabled_is_always_permission` | question-shaped request (kind `other`, no rawInput, `[allow_once, allow_once]`), `questions_enabled = false` | `Permission` |
| `fixture01_standard_options_stay_permission` | kind `other`, no command (P4-2 → `Unclassified`), options of fixture 01 line 12 `[allow_once, allow_always, reject_once]`, enabled | `Permission` |
| `two_allow_once_is_question` | kind `other`, no rawInput, `[allow_once, allow_once]`, enabled | `Question` |
| `reject_option_forces_permission` | `[allow_once, allow_once, reject_once]`, enabled | `Permission` |
| `allow_always_forces_permission` | `[allow_once, allow_always]`, enabled | `Permission` |
| `single_option_is_permission` | `[allow_once]`, enabled | `Permission` |
| `command_forces_permission` | kind `execute` with `ls`, and kind absent with `rawInput.cmd`; `[allow_once, allow_once]`, enabled | `Permission` (both) |
| `location_forces_permission` | kind `edit` with a location, `[allow_once, allow_once]`, enabled | `Permission` |
| `title_never_read` | kind `think`, `title: "Run rm -rf ~?"`, `[allow_once, allow_once, allow_once]`, enabled | `Question` |

P4-5a — added to `approvals_adversarial.rs` (11 tests):

| Test | Expected |
| --- | --- |
| `alpha_adapters_never_produce_questions` | mock `ASK-QUESTION` through an adapter with `question_requests` unset → `request_kind: permission`; `answered` impossible (`resolve_option_by_user` → `approved`) |
| `question_answer_is_not_approval` | adapter with `question_requests: true`, `ASK-QUESTION` → `resolve_option_by_user(opt-b)` → `approval.resolved{answered, option_id: opt-b}` (user), `S14`, `T17`; the store has no `approved` |
| `policy_never_answers_question` | same adapter; rule file allows `read_only` → the question stays pending |
| `selected_option_must_be_offered` | unknown option id → `Err(OptionNotOffered)`, nothing written, agent not answered |
| `permission_option_choice_recorded_verbatim` | user picks `allow_always` → `approved`, `scope: once`, `acp_outcome.option_id == "allow-always-id"` |
| `option_names_are_redacted` | option `name` contains `ghp_` + 36 zeros → stored as `[REDACTED:github_token]` |
| `reject_without_reject_option_is_refusal` | adapter with `question_requests` unset, `ASK-QUESTION` (three `allow_once` options, so a `permission` with no reject option) → `resolve_by_user(Deny)` → `approval.resolved{cancelled, refusal: denied, acp_outcome: cancelled}` (user) then `T17` (user) in one transaction; no `S14`; the mock prints `answer=cancelled`, then receives `session/cancel`, and ends the turn → `S15` (adapter); the projector accepts every event; the session's approvals row has `refusal = 'denied'` |
| `refusal_agent_ignoring_cancel_is_contained` | the same with `ON-CANCEL: ignore` and `cancel_ack = 1 s` → the mock receives `session/cancel` and keeps its turn open; after the timeout a warning is logged, the session is still `awaiting_permission`, no further `approval.*` or session event; then `cancel_open_for_task(task, CancelActor::User)` + `shutdown(Cancelled)` ends it through §5A row H3 (S16 → S21) |
| `expired_without_reject_option_is_refusal` | same request, clock advanced past the TTL → `approval.resolved{cancelled, refusal: expired}` (policy) then `T17` (policy); no `S14`; no plain `expired` (it would need a `reject_*` option); unlike P4-3a's `expiry_without_reject_option_is_refusal`, the mock also receives `session/cancel` after the `cancelled` answer (step 3d) |
| `dropping_runtime_with_pending_permission_ends_agent` | adapter with `question_requests` unset, mock `ASK-QUESTION: q` (a `permission` without a reject option, as `reject_without_reject_option_is_refusal`) started from a unique copy of the mock binary (`unique_mock_copy`); once the request is pending (`approval.requested`, session `awaiting_permission`) the test first aborts its spawned `prompt` task and awaits the abort (that task holds an `Arc<SessionRuntime>`), then drops its last `Arc<SessionRuntime>` without `shutdown` → the mock process is gone (`assert_gone`), which also shows the event loop exited (only the loop's and the runtime's `Arc<Shared>` hold the connection; `ApprovalService` keeps a `Weak<AcpConnection>`, P4-3 §5 step 3.6); between the drop and the next call no event is written; then `resolve_by_user(Deny)` on that request returns within 1 s (step 3c; its `TurnCancel::send` finds no runtime and awaits nothing) and logs the "connection gone" warning |
| `expired_question_is_cancelled_not_answered` | adapter with `question_requests: true`, `ASK-QUESTION`, clock advanced past the TTL (as P4-3 `expired_is_refusal`) → `approval.resolved{cancelled, acp_outcome: cancelled}` (orchestrator) then `T17` (policy) in one transaction; no `S14`; the mock prints `answer=cancelled` and ends the turn → `S15` (adapter); no `answered`, no `expired`; the projector accepts every event; the P4-5b counter (when merged) is unchanged |

`adapters_config.rs`: `question_requests_defaults_false` (+1). `ApprovalOptions.test.tsx`: `renders_each_option_name_as_text`, `question_note_shown`, `no_keyboard_shortcut_selects`, `double_click_sends_once`, `kind_badge_is_the_primary_label` (an `allow_always` option named "Deny": the button's accessible name starts with "Allows always", "Deny" appears only in the secondary "Agent's label" line, and the button has the allow style), `reject_button_without_reject_option` (a `permission` with options `[allow_once, allow_once]` shows a last "Reject" button in the reject style that calls the deny command; a request with a `reject_once` option and a `question` show none), `collapsed_line_reads_refusal_as_denied` (a resolved `cancelled` with `refusal: denied` collapses to "You denied — the command did not run", with `refusal: expired` to "Expired — treated as denied", a plain `cancelled` to "Withdrawn because of cancel", and `answered` to "You answered — not a permission").

P4-5b — `denial.rs` unit tests (7): `consecutive_resets_on_approve`, `answered_does_not_reset`, `expired_counts`, `cancelled_and_invalidated_ignored` (plain `Cancelled`), `refusal_counts` (`RefusalDenied` and `RefusalExpired` each count once and do not reset), `from_projection_maps_refusal` (`("cancelled", Some("denied"))` → `RefusalDenied`, `("cancelled", Some("expired"))` → `RefusalExpired`, `("cancelled", None)` → `Cancelled`, `("pending", None)` → `None`, `("cancelled", Some("other"))` → `None`), `total_trips_at_20`. `crates/agentdock-orchestrator/tests/denial_limit.rs` (mock scenario `scripted` with `EDIT-REPEAT`), 11 tests:

| Test | Expected |
| --- | --- |
| `three_consecutive_denials_pause_task` | user denies 3 times → `session.denial_limit_reached{trip: consecutive, consecutive: 3}` then `T14 interrupted{denial_limit_reached}` (orchestrator), session `closed` outcome `abandoned`; attention `needs_reply / safety_stop` |
| `next_request_before_pause_goes_through_t20` | the 3rd denial; the mock sends request 4 at once and a test barrier holds the hook until T12 is committed → `session.denial_limit_reached`, `approval.resolved{cancelled}` for request 4 with actor `orchestrator` (agent answered `cancelled`), then `T20 awaiting_approval → interrupted{denial_limit_reached}`; no T14; no pending approval left |
| `approve_in_between_resets` | deny, deny, approve, deny, deny → no trip, no event |
| `limits_from_policy_file` | `consecutive: 2` → trips after 2 |
| `reviewer_trip_only_cancels_turn` | a session launched directly by the test with role `review` (task put in `review` by the test; no P8-3b code, no `builtin.reviewer_read_only`) runs `EDIT-REPEAT: 3 <path>`; the **user** denies each request (`resolve_by_user(Deny)`) → `session.denial_limit_reached`, the turn is cancelled (`session/cancel` seen by the mock); P4-5b wrote no `session.review_verdict_recorded`, no `session.summary_recorded`, no session close, no task transition |
| `reviewer_trip_with_pending_approval_cancels_as_orchestrator` | as `reviewer_trip_only_cancels_turn` with `EDIT-REPEAT: 4 <path>`; a test barrier holds the hook until request 4 is pending (`approval.requested`, non-blocking, session `awaiting_permission`) → `approval.resolved{cancelled, acp_outcome: cancelled}` for request 4 with actor **`orchestrator`**; the store has no `approval.resolved{cancelled}` by `user`; no T-back; then the mock receives `session/cancel`; no verdict, summary, close or task transition by P4-5b. Second run: the barrier instead holds request 4 until the hook's `cancel_for_session` has returned and before `cancel()` → request 4 is cancelled through `on_turn_cancel`, still with actor `orchestrator` (tripped set) |
| `trip_fires_once` | a 4th denial racing the hook → exactly one `session.denial_limit_reached` and one T14 |
| `closed_session_no_event` | the session closes before the hook runs → nothing written (no `session.denial_limit_reached`, no transition), and the session is no longer in the tripped set (checked through a `#[doc(hidden)]` accessor on `ApprovalService`) |
| `refusals_without_reject_option_trip` | adapter with `question_requests` unset; three turns, each prompt `ASK-QUESTION: q` (no reject option); the user presses Reject each time (`resolve_by_user(Deny)`) → three `approval.resolved{cancelled, refusal: denied}` (each projected with `approvals.refusal = 'denied'`; this test fails if the projector drops the column), then `session.denial_limit_reached{trip: consecutive, consecutive: 3}` and `T14 interrupted{denial_limit_reached}` (the session is `idle` between turns, the task `running`) |
| `pause_failure_is_retried_by_tick` | a test hook (`TaskTestHooks.fail_next_phase_exit`, added by P4-5b) makes the hook's `phase_exit_locked` return a store error once; 3 denials → `session.denial_limit_reached`, task still `running`, the mock receives `session/cancel`; the next `tick()` → `T14 interrupted{denial_limit_reached}` (orchestrator), session `closed` outcome `abandoned`; exactly one `session.denial_limit_reached` |
| `agent_ignoring_cancel_still_closes` | `EDIT-REPEAT` + `ON-CANCEL: ignore`, `cancel_ack = 1 s` → S11 → S18, task `interrupted` |

Command registration (CONVENTIONS §0 rule 8): P4-5a adds `approval_select_option` to `COMMANDS` in `src-tauri/tests/command_registration.rs`.

P4-5b UI (CONVENTIONS §0 rule 10 (c)): `InterruptedTaskNotice.test.tsx` gains `denial_limit_offers_resume_and_cancel` (P8-3a's `task_view.json` row with `interruption.reason` replaced by `'denial_limit_reached'` taken from `INTERRUPTION_REASONS` → the step 5 text, no "Review workspace trust" button; "Resume task" → one `invoke('task_resume', { taskId })`; "Cancel task" → one `invoke('task_cancel', { taskId })`).

## 7. Acceptance commands and expected results

```bash
cargo test -p agentdock-desktop --test command_registration       # P4-5a: every_command_is_registered passes with approval_select_option
cargo test -p agentdock-policy --test request_kind_cases          # P4-5a: 9 pass
cargo test -p agentdock-acp --test adapters_config                # P4-5a: previous + 1
cargo test -p agentdock-orchestrator --test approvals_adversarial -- --test-threads=1   # P4-5a: previous + 11
cargo test -p agentdock-policy --lib denial::                     # P4-5b: 7 pass
cargo test -p agentdock-orchestrator --test denial_limit -- --test-threads=1            # P4-5b: 11 pass; 12 when P4-5b merges after P8-3b
npm test                                                          # P4-5a: 7 new tests, and mirrors_equal_schema_enums passes with the three new rows; P4-5b: 1 new test
npm run typecheck                                                 # P4-5a: `option_not_offered`, `answered`; P4-5b: `safety_stop` (CONVENTIONS §0 rule 6)
python -B -I docs/contracts/validate_fixtures.py
cargo clippy --workspace --all-targets -- -D warnings             # both PRs: every test target of every workspace member compiles (§3 ripple hits)
```

Windows-only (CI `rust-windows`): both orchestrator suites pass on `windows-latest`.

## 8. Spec references and porting sources

- Research report lines 114 (Kimi: questions fall back to `session/request_permission`) and 115 (Anthropic auto mode: 3 consecutive / 20 total denials).
- Kimi ACP reference (checked 2026-12-03): https://www.kimi.com/code/docs/en/kimi-code-cli/reference/kimi-acp.html — the shape of a question's options is **not documented**, so the rule is AgentDock's own and opt-in per adapter (owner decision, README open question 20).
- `docs/contracts/fixtures/01-happy-path-pr.jsonl` line 12 (a standard permission's options: `allow_once`, `allow_always`, `reject_once`).
- P4-3 §5 step 4 (resolution rows, option choice), §5A (cancel/shutdown), P4-4 (card rules UX-60/61), P2-8b (contract), `acp-capabilities.md` line 27 (request shape), line 93 (mapping to `approval.requested`) and line 102 (`allow_always` does not widen scope).
- P8-3 §5 step 8 (`phase_exit`), P8-3b step 4 (unparseable verdict path), §5A rows H0, H2, H8; `transitions.json` T20 (actors include `orchestrator`, condition `approval_not_pending_after`).
- CONVENTIONS "Crate dependency direction" (`agentdock-policy` does not depend on `agentdock-acp`).

## 9. Dependencies

None.

## 10. Model tier

St for both: P4-5a changes what counts as an authorization; P4-5b writes a task transition from inside the approval path.

## 11. Common mistakes and pitfalls

- Mapping an option to "approve" by its position or by words in its `name`: only `kind` and `option_id` decide (P3-4 §11).
- Reading the title to decide `question`: agent text can claim anything; only parsed command, locations, class and option kinds count.
- Turning `question_requests` on for an alpha adapter "because it looks like a question": a misread permission would be recorded as an answer.
- Importing `agentdock_acp` types into `agentdock-policy`: convert in the orchestrator.
- Recording an answer as `approved`: the audit trail would say the user authorized something they only answered.
- Letting the counter span sessions: a resumed task starts a new session with a fresh count.
- Assuming the task is still `running` when the hook runs: the agent may have sent the next request (`awaiting_approval` → T20).
- Writing a verdict, summary or shutdown for a tripped reviewer in P4-5b: P8-3b is the only writer; two writers break "one verdict per reviewer session" (P2-8c).
- Calling `phase_exit` from inside `on_permission`, while holding the store transaction, or while holding the task lock: deadlock (the tokio mutex is not reentrant) or a transition racing the approval write. Spawn the hook after commit; inside the hook, which holds the task lock, call `phase_exit_locked(&guard, ..)` (P4-3 §5A rule 6).
- Labelling an option button with the agent's `name` alone: an agent can name an `allow_always` option "Deny". The kind badge comes first; the name is secondary text.
- Recording a refusal of a request without a `reject_*` option as a plain `cancelled`: the counter cannot tell it from a turn cancel, so an agent that never offers a reject option never trips the limit. It carries `refusal` (step 3c); a question's "Dismiss" and expiry do not.
- Answering an expired question with `expired` (needs a `reject_*` option it does not have) or `answered` (the user did not answer): it is `cancelled` by `orchestrator`, T-back by `policy`, and no `S14`.
- Copying the thresholds as if they were calibrated for AgentDock: Anthropic set them for a classifier; AgentDock counts human and rule denials, so they are a starting point the owner can tune in `policy.json`.

## 12. Reviewer checklist

- [ ] With `question_requests` off (all alpha adapters), is every request a `permission`?
- [ ] With it on, do `allow_always`, any `reject_*`, a single option, a command or a path all force `permission`?
- [ ] Can a `question` ever be resolved by policy, or recorded as `approved`?
- [ ] Does `agentdock-policy` stay free of `agentdock-acp` types?
- [ ] Are option names redacted and rendered only as text, one button per agent option, with no shortcut?
- [ ] Do denied, expired and `cancelled` with `refusal` count, approved reset, and do answered, plain cancelled and invalidated leave the count alone?
- [ ] Can the user refuse every `permission` request, including one without a `reject_*` option (Reject button → `refusal: denied`), and do a policy denial and an expiry of such a request carry `refusal` too?
- [ ] Does the counter read `refusal` from the approvals projection through `Resolution::from_projection`, and is every `cancelled` answer (3b, 3c) followed by `session/cancel` sent through the runtime (`TurnCancel`, targeted at that turn)?
- [ ] Does the reviewer trip call `cancel_for_session(.., CancelActor::Orchestrator)` before `SessionRuntime::cancel()`, so no pending approval is recorded as cancelled by the user?
- [ ] Does a trip pause an attended task through `phase_exit_locked` (the hook already holds the task lock) exactly once, via T14 or T20, and only cancel the turn for a reviewer?
- [ ] Is the option button's primary label the kind badge, with the agent's `name` only as secondary text?
- [ ] Does an expired question end as `cancelled` (orchestrator) + T-back (policy) without `S14`, and is it left out of the denial count?
- [ ] If P8-3b merged before this PR: does this PR add `reviewer_denial_limit_through_hook` to `denial_limit.rs` and the mock directive `REVIEWER-EDIT-REPEAT` (P8-3 §6 "Through the real hook"), and does it pass within 15 s? (If P8-3b merges later, P8-3b owns it.)
- [ ] Were the §3 search commands re-run on the current main and every hit updated (every `AdapterConfig` literal including `src-tauri/src/commands.rs`), and does `cargo clippy --workspace --all-targets -- -D warnings` pass?
