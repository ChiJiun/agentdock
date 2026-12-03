# P8-3: Orchestrator for the local phases (task creation → preparing → running → verifying → review → pr), pause/cancel/resume

> **繁中摘要**：把前面各包串成可用的 task 流程。P8-3a：建立 task（可選 GitHub issue）、排程、準備（建立 worktree、記錄起點 checkpoint、啟動 implementation session）、running、使用者按「完成實作」後 commit 並進入 verifying、自動跑 checks、失敗時送回 agent 修（有次數上限），以及暫停、取消、重啟後恢復。P8-3b：review 階段，啟動全新的唯讀 reviewer 子 session，解析帶 nonce 的判定區塊；有 blocking 時自動送回修正，判定「可合併」時只顯示，**由使用者**按下才進入 pr（agent 文字不能推進到對外操作）。重複同類問題或超過輪數就停在 failed。所有狀態轉移依 ADR-0003 的轉移表。離開階段（pause／cancel／fail）的順序、session 關閉的 `outcome`、agent 意外結束對 task 的影響，全部照 P4-3 §5A 的單一狀態表，本包不另外定義。task 鎖慣例：已持鎖的呼叫者用 `phase_exit_locked`，`phase_exit` 只是「取鎖後呼叫它」；啟動 session（含 repair、reviewer）一律在鎖外進行並可由 `launch_aborts` 中止。reviewer 執行中，review 相關指令一律回 `ReviewerRunning`；task 已離開 review 後才結束的 reviewer 只關閉、不寫 verdict。模型等級：強模型實作＋強模型審查。

Issues: #10, #9, #6, #15 | Gate (#51): G2 (a real task end to end), G3, G4 (two tasks in parallel), G6, G8 (interrupt and resume, repair after failing tests) | Model tier: **strong model implements, strong model reviews**

Two PRs:

- **P8-3a**: `TaskService` — create, schedule, prepare, run, implementation done → commit → verifying → checks → repair loop; pause, cancel, resume, retry; desktop commands.
- **P8-3b**: review phase — fresh read-only reviewer child session, verdict parsing, findings, stop conditions, user-confirmed move to `pr`.

## 1. Goal and non-goals

Goals:

- Every task state change goes through `check_task_transition` (P2-3) and is written by the actor the transition table allows. The orchestrator never writes a transition the table does not list.
- **Create** (T01, user): objective text (1..=20,000 chars) and optional GitHub issue (from P7-3 `open_issues`; stored as `issue_url`), adapter choice, the project's repository. Writes `task.created{state: queued, branch, worktree_path, auto_resume_policy, issue_url}` with the P5-2 plan's branch and path.
- **Schedule** (T02): at most `max_parallel_tasks` (default 2, user setting 1..=4) tasks in `preparing`…`ci` at once; FIFO by creation.
- **Prepare** (T04 / T05–T08 on resume): P5-2 `create` → **base checkpoint** `task.checkpoint_recorded{phase: preparing, worktree{head_sha: base_sha, branch, dirty: false}}` (P7-1 uses the first checkpoint with a worktree as the diff base) → `task_scope` → launch the implementation session (P3-5b, role `primary` for the first session, `repair` for later ones) with `cwd` = worktree → T04 `session_ready`. Failure before the session is ready → T10 `preparation_failed` with a `Failure`.
- **Workspace trust (P3-9)**: every `SessionRuntime::launch` of this packet (implementation, repair and reviewer sessions) is preceded by `TrustGate::check_before_launch(project_root, worktree)`. **Every `Err` means no launch** (fail closed): `Required`, and also `Store` (the trust file cannot be read; logged at `error`, and the trust dialog shows "trust store unavailable"). Each → `phase_exit(task, PhaseExit::SafetyPause { reason: WorkspaceTrustRequired, expected: <the state the launch was for> })`: T09 from `preparing`, T14 from `running` (repair relaunch), T30 from `review` (reviewer launch), all actor `orchestrator`, `auto_resume_armed: false`; if the task has left `expected` meanwhile (the user cancelled or paused during the check), nothing is written; attention `needs_reply / safety_stop` (P2-8b). Accepting rules (CONVENTIONS §0 rule 10 (b)): P2-8 §5 line 175 (`workspace_trust_required` only by `orchestrator`, only from T09 / T14 / T30, never `auto_resume_armed`) and line 174 (the attention). **The launch runs in the background, so no command returns `trust_required` for it; the way out is in the task view (CONVENTIONS §0 rule 10 (c))**: (1) **entry**: `SafetyPauseNotice` (§3) is shown for the selected task while `TaskView.state == 'interrupted'` and `TaskView.interruption.reason == 'workspace_trust_required'` (the task's attention item is `needs_reply / safety_stop`, so the inbox leads to that task); it shows the P3-9 attention text and a button "Review workspace trust"; (2) **command**: the button opens P3-9's `WorkspaceTrustDialog` with `{ projectId, taskId }`, which calls `workspace_trust_status(project_id, task_id)` — always with the `task_id`, so the backend scans that task's worktree as well as the main checkout, exactly what `check_before_launch` scanned; if it fails with `trust_store_unavailable` the dialog shows that message (the file name, never its contents), no "Trust" button, and "Check again" (calls `workspace_trust_status` again after the user fixed or removed the file); "Trust this workspace" calls `workspace_trust_confirm(project_id, task_id, shown_digest)` (`trust_digest_mismatch` → the dialog reloads the status and shows the new list); (3) **resume**: after a successful confirm the notice shows "Resume task", which calls `task_resume(task_id)` → T44 (user) with `resume_phase` = `interruption.phase` → `queued` → normal scheduling (step 9); the relaunch calls `check_before_launch` again (no cache), so a config that changed after the confirm pauses the task again with a new `workspace_trust_required` and the notice reappears. The user can instead "Cancel task" (`task_cancel`, T46). Nothing resumes the task automatically after a confirm.
- **Run**: send the first prompt (`origin: orchestrator`): the objective, the issue title and URL, and a fixed instruction block (work only inside the current directory; do not push, merge or open PRs; say when done). Further prompts come from the user (`origin: user`).
- **Implementation done** (T13, user): the user clicks "Done — run checks". If the worktree is dirty, P7-2a `commit` with a user-confirmed message first. Then T13 → `verifying` and a checkpoint `{phase: verifying, worktree{head_sha, dirty: false}}` (P7-2's "tested commit" binding).
- **Verify**: `CheckService::run_all` (P6-1b). All passed → T23 `checks_passed` → `review`. Any `failed` → repair (below). Only `errored`/`cancelled` (no `failed`) → stay in `verifying` (attention shows `phase_decision_pending`); the user can re-run or send back. **No check runnable on this platform** (`run_all` returns `[]`: none configured, or every check's `platforms` excludes this OS, P6-1b step 3) → BLOCKED: no T23 (the contract's `local_checks_passed` needs at least one started check), stay in `verifying`, attention `phase_decision_pending`, and the UI names the skipped checks ("not run on this platform"); never an automatic pass (owner decision, README open question 25).
- **Repair loop** (T22 `checks_failed` → `running`): send a repair prompt with the failed check names, exit codes and the last 8 KiB of each redacted log; count rounds. Stop conditions (ADR-0002 PRL-3, pure function `stop_reason(&RoundHistory)`): more than `max_repair_rounds` (default 3) in this task, or the same failing check set twice in a row → T25 / T31 `repair_limit_reached` → `failed`.
- **Pause** (T09/T14/T20/T24/T30/T35/T41 `interruption`, `interrupted{reason: user_paused}`; T20 covers a task waiting in `awaiting_approval`, T09 a task still `preparing`; the actor is `user` except T09, whose actors are only orchestrator/adapter/recovery, so a user pause from `preparing` is written by `orchestrator`), **cancel** (T03/T11/T16/T21/T26/T32/T37/T43; T46 when the task is `interrupted`), **abandon** (T45, an `interrupted` task → `failed`), **resume** (T44 → `queued`, then T05–T08 by `resume_phase`), **retry** (T47 → `queued`, restarts from `running`). A phase exit (pause, cancel, fail, accept without PR) follows **P4-3 §5A row H0 exactly** and defines nothing of its own: abort started operations (`execute_guarded` writes their `outcome_unknown{killed}`; this packet never does), cancel pending approvals, write the task transition, then `SessionRuntime::shutdown(outcome)` with the outcome of §5A row H8 (cancel → `cancelled`, pause → `abandoned`, fail → `failed`, accepted without PR → `succeeded`). See §5 step 8.
- **Restart**: after P2-6 recovery, tasks are `interrupted{host_crashed}`; nothing resumes automatically unless `auto_resume_armed` (not used in alpha). The user resumes.
- **Review (P8-3b)**: on entering `review`, start a fresh child session (role `review`, `parent_session_id` = implementation session, new ACP session, never `load`/`resume`) whose brief holds only: branch and head SHA, the original objective/issue, the diff summary (P7-1), the check results, and reviewer focus notes (ADR-0002 PRL-2). The reviewer is read-only: its permission requests with any class other than `read_only` are denied by policy rule `builtin.reviewer_read_only`.
- **Verdict**: exactly one block delimited by a per-round nonce; the turn must end with `end_turn` (PRL-7). Parsed verdict stored as `session.summary_recorded{purpose: completion, source: agent_generated, content}` on the review session. `blocking` → T27 `review_blocking_findings` → `running` with the findings as the repair prompt. `mergeable` → stay in `review` (`phase_decision_pending`); **only the user** moves on with T28 `review_passed` (or T29 `accepted_without_pr`). Unparseable or missing verdict → stay in `review`; the user can rerun the review (a new fresh reviewer) or send back. While a reviewer is still running, "Proceed to PR", "Accept without PR", "Send back" and "Rerun review" are refused with `ReviewerRunning` (pause and cancel still work and close the reviewer). Each reviewer that P8-3b step 2 hands to step 3 or 4 (a parsed or unparseable verdict, a turn whose end or output could not be stored, a denial-limit stop) gets exactly one `session.review_verdict_recorded` (P2-8c) on the reviewer session; a reviewer that exits or breaks the protocol during its turn, or that a task transition or a newer reviewer has superseded, gets none (step 2 (a), (b)): an AI verdict is a different event type from the user's T28 and never satisfies it (T28 is user-only after P2-8c).

Non-goals: `pr` → `ci` and CI (P8-4); push/PR execution (P7-2, triggered from the UI in `pr`); merge; auto-resume on quota reset (fixture 05 behaviour; alpha keeps it manual and lists it as not covered); reattach (S20); multiple implementation agents per task; review by a different adapter than the user picks.

## 2. Prerequisites and parallel work

- P8-3a: P2-3, P2-5, P2-6, P3-5b, P3-6, P3-7, P4-3a, P5-2, P5-3, P6-1b, P7-1a, P7-2a, P7-3 (issue picker), P3-9 (`TrustGate`), P2-8b (`workspace_trust_required`, `safety_stop`).
- P8-3b: P8-3a, P2-8c (`session.review_verdict_recorded`, `acceptance_ack`, T28 user-only; it lands after P2-8b, whose `session.denial_limit_reached` step 4 reads), P6-3 (`AcceptanceService::unverified` for the T28/T29 guard).
- Later packets that extend this one (they edit its files after it merges): P4-5b (`TaskService` implements the denial-limit `SafetyStop` hook through `PhaseExit::SafetyPause`). P4-5b and P8-3b both edit `crates/agentdock-orchestrator/src/tasks/mod.rs` in wave 12; whichever merges second rebases.
- Parallel: P8-2. P8-4 needs P8-3a (it starts where P8-3 leaves the task in `pr`); it can run in parallel with P8-3b.

## 3. Files

P8-3a new:

- `crates/agentdock-orchestrator/src/tasks/mod.rs` (`TaskService`)
- `crates/agentdock-orchestrator/src/tasks/scheduler.rs`
- `crates/agentdock-orchestrator/src/tasks/phase_exit.rs` (close operations/approvals/sessions before leaving a phase)
- `crates/agentdock-orchestrator/src/tasks/prompts.rs` (first prompt and repair prompt templates)
- `crates/agentdock-orchestrator/src/tasks/stop.rs` (`stop_reason`, pure)
- `crates/agentdock-orchestrator/tests/task_flow.rs`
- `src-tauri/src/commands/tasks.rs` (`task_create`, `task_prompt`, `task_done`, `task_pause`, `task_cancel`, `task_resume`, `task_retry`, `tasks_list`; `TaskView`, §4)
- `src-tauri/tests/fixtures/ipc/task_view.json` (one interrupted task with `interruption: { reason: "workspace_trust_required", phase: "preparing" }` and `attention_reason: "safety_stop"`; the unit test `task_view_matches_fixture` in `commands/tasks.rs` serializes a `TaskView` built from fixture 14's T09 task and compares; the TS tests parse it: CONVENTIONS §0 rule 10 (a))
- `src/ipc/tasks.ts` (`TaskView`, `tasksList`, `taskResume`, `taskCancel` and the other task commands)
- `src/components/SafetyPauseNotice.tsx`, `src/components/SafetyPauseNotice.test.tsx` (the way out of a safety pause, §1 "Workspace trust"; P4-5b adds the `denial_limit_reached` branch)

P8-3b new:

- `crates/agentdock-orchestrator/src/tasks/review.rs`
- `crates/agentdock-orchestrator/src/tasks/verdict.rs` (pure parser)
- `crates/agentdock-orchestrator/tests/review_flow.rs`
- `src-tauri/src/commands/review.rs` (`review_findings`, `review_proceed_to_pr`, `review_accept_without_pr`, `review_send_back`, `review_rerun`)
- `src/components/FindingsPanel.tsx`, `src/components/FindingsPanel.test.tsx` (Inspector "Findings" content, UX-64 Blocking/Suggestion tags)
- `src/ipc/review.ts` (`FindingsView`, `ReviewerStatus`, the review commands; step 6)

Ripple (search-driven, CONVENTIONS §0 rule 6): this packet creates `TaskService`, `PhaseExit` and `TaskError` and adds no field or variant to a type that exists on main at `bc75159`; re-run `rg -n "PhaseExit::|TaskError::" crates src-tauri` before opening each sub-PR (P4-5b and P8-4 use them, and the `src-tauri` commands map every `TaskError` variant to an IPC error code). The P2-8 types it uses (`AcceptanceAck`, the new `InterruptionReason` values) are searched by P2-8.

Modified: `crates/agentdock-orchestrator/src/lib.rs`, `crates/agentdock-mock-agent/src/scenarios.rs` and `README.md` (P8-3b, only when it merges after P4-5b: `REVIEWER-EDIT-REPEAT`, §6 "Through the real hook"), `src-tauri/src/state.rs` (created by P3-7; `Ready` gets `tasks: Arc<TaskService>`), the registration of the §3 commands (CONVENTIONS §0 rule 8): `src-tauri/src/commands.rs` (module root, `pub mod tasks;` in P8-3a, `pub mod review;` in P8-3b), `src-tauri/src/lib.rs` (`generate_handler!`), `src-tauri/build.rs` (AppManifest), `src-tauri/capabilities/default.json` (`allow-…` per command), `src-tauri/tests/command_registration.rs` (`COMMANDS`), `src/App.tsx` (P8-3a: renders `SafetyPauseNotice` for the selected task), `src/i18n/messages.ts`, `src/ipc/contract.ts` and `src/ipc/contract.test.ts` (P8-3a: `INTERRUPTION_REASONS`, `TASK_STATES` and `ATTENTION_REASONS` mirrors of schema `InterruptionReason` (line 115 on main `3584f3a`, plus P2-8b's two values), `TaskState` (line 76) and `AttentionReason` (line 657, plus P2-8b's `safety_stop`); new if no earlier packet created them, README "Shared files"). P8-3a also uses, without changing them, P3-9's `src/components/WorkspaceTrustDialog.tsx` and `src/ipc/trust.ts` (P3-9 is a prerequisite, CONVENTIONS §0 rule 9).

## 4. Public types and signatures

```rust
// crates/agentdock-orchestrator/src/tasks/mod.rs
pub struct TaskSettings { pub max_parallel_tasks: u8 /* 1..=4, default 2 */, pub max_repair_rounds: u8 /* 1..=10, default 3 */ }

pub struct NewTask {
    pub project_id: ProjectId, pub objective: String, pub adapter_id: AdapterId,
    pub issue: Option<agentdock_integrations::github::read::IssueRow>,
}

#[derive(Debug, thiserror::Error)]
pub enum TaskError {
    #[error("transition not allowed: {0}")] Transition(String),       // from check_task_transition
    #[error("task not found")] NotFound,
    #[error("objective must be 1..=20000 characters")] BadObjective,
    #[error("a started operation cannot be interrupted")] Uninterruptible,
    #[error(transparent)] Worktree(#[from] agentdock_integrations::worktree::WorktreeError),
    #[error(transparent)] Session(#[from] crate::OrchestratorError),
    #[error(transparent)] Checks(#[from] crate::checks::CheckServiceError),
    #[error(transparent)] Publish(#[from] crate::publish::PublishError),
    #[error(transparent)] Store(#[from] agentdock_store::Error),
    #[error(transparent)] Guard(#[from] crate::guarded::GuardError),     // GuardError::Uninterruptible maps to `Uninterruptible`
    #[error("the unverified acceptance items changed; confirm them again")] UnverifiedItems { ids: Vec<String> }, // P8-3b: the current ids (P6-3)
    #[error("the reviewer is still running")] ReviewerRunning { close_failed: bool }, // P8-3b: review commands while a reviewer session is open;
                                                                         // close_failed: no review round in flight, but its shutdown failed (step 5)
}

/// What `phase_exit` writes as the task transition and which session outcome it passes (§5A row H8).
pub(crate) enum PhaseExit { Cancel, Pause, Fail(Failure),
    Complete /* T39 (P8-4) only; never T29, never carries an acknowledgement */,
    AcceptWithoutPr(Option<agentdock_core::payload::task::AcceptanceAck>) /* T29; Some exactly when unverified items were acknowledged (P2-8c) */,
    Abandon /* writes T45 with Failure{code: "abandoned_by_user"} */,
    /// A pause AgentDock imposes for safety (P2-8b reasons `workspace_trust_required`, `denial_limit_reached`):
    /// same steps and session outcome (`abandoned`) as `Pause`, but actor `orchestrator` and no auto-resume.
    /// `expected` = the task state the caller saw when it decided (it may have decided outside the lock, e.g. the trust
    /// gate): `phase_exit_locked` re-reads the task first and, if it is no longer in `expected` (cancelled, paused, moved on),
    /// returns `Ok(())` having done nothing at all (no H0 step runs).
    SafetyPause { reason: InterruptionReason, expected: TaskState } }

pub struct TaskService { /* Arc<Store>, Arc<WorktreeManager>, Arc<AdapterRegistry>, Arc<ApprovalService>,
                            Arc<CheckService>, Arc<PublishService>, sessions: Mutex<HashMap<SessionId, Arc<SessionRuntime>>>, settings,
                            task_locks: Mutex<HashMap<TaskId, Arc<tokio::sync::Mutex<()>>>>  /* §5A rule 6 */,
                            launch_aborts: Mutex<HashMap<TaskId, (u64 /* launch generation */, tokio::sync::watch::Sender<bool>)>>  /* §5A rule 6, row H7: one fresh entry per launch, any state */,
                            launch_generation: std::sync::atomic::AtomicU64  /* source of the generation numbers */,
                            reviews_in_flight: Mutex<HashMap<TaskId, ReviewInFlight>>  /* P8-3b: from the reviewer launch until its turn is handled */ */ }

/// P8-3b step 2 (d). `pub(crate) fn TaskService::note_reviewer_denial_trip(&self, task: &TaskId)` (called by P4-5b's hook)
/// does `denial_trip.notify_one()` on the task's entry, if any; the stored permit is kept when step 2 is not waiting yet.
pub(crate) struct ReviewInFlight { pub round: u32, pub denial_trip: Arc<tokio::sync::Notify> }

/// Test-only pause points. `#[doc(hidden)] pub`, set only through `#[doc(hidden)] pub fn TaskService::with_test_hooks(self, h)`;
/// every field is `None` in the product, where each point is a no-op. The other hooks §6 names (hold the trust check,
/// hold a launch result, keep a reviewer alive, pick a launch scenario, append a test event) are fields of this struct too.
#[doc(hidden)] #[derive(Default, Clone)]
pub struct TaskTestHooks {
    /// P8-3b step 2: awaited (`Notify::notified`) after the reviewer's `prompt` returned and before `lock_task`.
    pub review_turn_before_lock: Option<Arc<tokio::sync::Notify>>,
    /// P8-3b step 2: `notify_one` right after step 2 released the task lock.
    pub review_turn_after_unlock: Option<Arc<tokio::sync::Notify>>,
    /// Unexpected-close watcher (P8-3a step 8): awaited after `unexpected_close()` fired and before `lock_task`.
    pub watcher_before_lock: Option<Arc<tokio::sync::Notify>>,
    /// Every launch (primary, repair, reviewer): called with the `SessionConfig` right before `SessionRuntime::launch`.
    pub on_launch: Option<Arc<dyn Fn(&SessionConfig) + Send + Sync>>,
}

/// Proof that the caller holds the task lock (§5A rule 6). Not Clone; dropping it releases the lock.
pub(crate) struct TaskGuard { task: TaskId, _guard: tokio::sync::OwnedMutexGuard<()> }

impl TaskService {
    pub async fn create(&self, t: NewTask) -> Result<TaskId, TaskError>;            // T01, user
    pub async fn tick(&self) -> Result<(), TaskError>;                               // scheduler step: T02 + prepare for free slots
    pub async fn prompt(&self, task: &TaskId, text: &str) -> Result<(), TaskError>; // user prompt to the live implementation session
    pub async fn implementation_done(&self, task: &TaskId, commit_message: Option<&str>) -> Result<(), TaskError>; // T13 user
    pub async fn rerun_checks(&self, task: &TaskId) -> Result<(), TaskError>;
    pub async fn pause(&self, task: &TaskId) -> Result<(), TaskError>;               // interruption{user_paused}
    pub async fn cancel(&self, task: &TaskId) -> Result<(), TaskError>;               // T03…T43 by state; T46 when `interrupted` (user)
    pub async fn abandon(&self, task: &TaskId) -> Result<(), TaskError>;              // T45 user: interrupted → failed, sessions closed with `abandoned`
    pub(crate) async fn lock_task(&self, task: &TaskId) -> TaskGuard;
    /// The single exit used by every task end (cancel, pause, fail, complete, abandon): P4-3 §5A row H0. P8-4 calls it for T36, T39, T42.
    /// Only `lock_task` + `phase_exit_locked`; never call it while holding a `TaskGuard` (the lock is not reentrant).
    pub(crate) async fn phase_exit(&self, task: &TaskId, exit: PhaseExit) -> Result<(), TaskError>;
    /// H0 steps 1–4 for a caller that already holds the task lock (P8-3b, P4-5b's hook). `guard.task` must equal `task`.
    pub(crate) async fn phase_exit_locked(&self, guard: &TaskGuard, task: &TaskId, exit: PhaseExit) -> Result<(), TaskError>;
    pub async fn resume(&self, task: &TaskId) -> Result<(), TaskError>;              // T44 user, resume_phase = interruption.phase
    pub async fn retry(&self, task: &TaskId) -> Result<(), TaskError>;               // T47 user
}

// crates/agentdock-orchestrator/src/tasks/stop.rs
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Round { pub phase: TaskState /* Verifying | Review */, pub failing: std::collections::BTreeSet<String> /* check names or finding categories */ }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason { MaxRounds, SameFailureTwice }
pub fn stop_reason(history: &[Round], max_rounds: u8) -> Option<StopReason>;
```

```rust
// src-tauri/src/commands/tasks.rs (P8-3a) — one row of `tasks_list`, read from projections only
#[derive(Debug, Clone, serde::Serialize)]
pub struct TaskView {
    pub task_id: TaskId, pub project_id: ProjectId, pub title: String,
    pub state: TaskState,                                   // schema `TaskState` (line 76)
    pub interruption: Option<InterruptionView>,             // Some exactly when state == interrupted
    pub attention_reason: Option<String>,                   // a schema `AttentionReason` value (line 657, plus P2-8b's `safety_stop`),
                                                            // the task's attention item as step 10 already returns it; None = no item
}
#[derive(Debug, Clone, serde::Serialize)]
pub struct InterruptionView { pub reason: InterruptionReason /* schema line 115 */, pub phase: TaskState /* the Interruption's phase, schema line 144 */ }
```

```ts
// src/ipc/tasks.ts (P8-3a); the enum types come from src/ipc/contract.ts (CONVENTIONS §0 rule 10 (a))
export interface TaskView { task_id: string; project_id: string; title: string; state: TaskState;
  interruption: { reason: InterruptionReason; phase: TaskState } | null; attention_reason: AttentionReason | null; }
export async function tasksList(): Promise<TaskView[]>;
export async function taskResume(taskId: string): Promise<void>;   // errors: the TaskError codes of step 10
export async function taskCancel(taskId: string): Promise<void>;
// src/components/SafetyPauseNotice.tsx
export function SafetyPauseNotice(props: { task: TaskView; onChanged: () => void }): JSX.Element | null;
// renders nothing unless task.state === 'interrupted' and task.interruption?.reason is a safety reason it handles
// (P8-3a: 'workspace_trust_required'; P4-5b adds 'denial_limit_reached')
```

```rust
// crates/agentdock-orchestrator/src/tasks/verdict.rs
pub const VERDICT_MAX_BYTES: usize = 64 * 1024;
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerdictKind { Mergeable, Blocking }
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Finding { pub title: String /* <= 300 */, pub category: String /* ^[a-z_]{1,40}$ */,
    #[serde(default)] pub file: Option<String>, #[serde(default)] pub line: Option<u32>, #[serde(default)] pub detail: String /* <= 4000 */ }
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Verdict { pub verdict: VerdictKind, pub blocking: Vec<Finding> /* <= 50 */, pub suggestions: Vec<Finding> /* <= 50 */ }
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerdictError { NoBlock, MultipleBlocks, WrongNonce, BadJson, Inconsistent /* mergeable with blocking items, or blocking with none */, TooLarge, TurnNotEnded }
/// Block lines: `<<<AGENTDOCK-VERDICT {nonce}>>>` … `<<<END-AGENTDOCK-VERDICT {nonce}>>>` (nonce = 16 lowercase hex, per round).
pub fn parse_verdict(agent_text: &str, nonce: &str, stop: agentdock_acp::StopReason) -> Result<Verdict, VerdictError>;
```

## 5. Implementation steps

### P8-3a

1. Write the §6 tests (mock agent from P3-3, temp store, temp repo with a bare origin).
2. Every transition goes through one helper `transition(tx, task, to, trigger, actor, extra)` that loads `TaskFacts` from projections, calls `check_task_transition`, and appends `task.state_changed` in the same transaction as any events it depends on.
3. `create`: validate; P5-2 `plan(task_id)`; append `task.created` (actor `user`). Nothing touches Git yet.
4. `tick` (called by a 1 s background loop and after every state change): count tasks in `preparing..=ci`; for each free slot take the oldest `queued` task → T02 (orchestrator, `persist_then_act`) → spawn `prepare`.
5. `prepare(task)`:
   1. `WorktreeManager::create(plan)`; error → T10 `preparation_failed` with `Failure{code: "worktree", message}`.
   2. If no checkpoint with a worktree exists yet → base checkpoint (see §1).
   3. Before launching, close **every** session of the task that is neither `closed` nor `failed` (§5A row H9): a session with a runtime object (the `sessions` map) → `shutdown(Superseded)`; a session without one (after a restart recovery left it `disconnected`) → `SessionRuntime::close_disconnected(store, id, Superseded)`. Typical cases: `disconnected` after a host crash or an agent exit; an `idle` implementation session that is still alive because a reviewer's unexpected close wrote T30 (§5A group A). Then `task_scope` → `TrustGate::check_before_launch(project_root, worktree)` (§1 "Workspace trust"; on any `Err` stop here through `phase_exit(SafetyPause { reason: WorkspaceTrustRequired, expected: Preparing })`, no T10) → `SessionConfig { role: Primary or Repair, parent_session_id: None, supersedes_session_id: the task's previous coding session if any, timeouts: Default, cwd: scope root, command: adapter launch (P3-6), permission_mode / question_requests / client_fs: copied from the adapter's `AdapterConfig` }` (each of the three exists once the packet that adds it has merged: P3-10b, P4-5a, P4-6a; README "Shared files"; the repair and reviewer launches copy them the same way, through one helper) → register a new `launch_aborts` entry (next generation, fresh sender) and `SessionRuntime::launch(.., abort_rx)` with its receiver (writes session events S01…); afterwards remove the entry only if it still holds this generation; never while holding the task lock (§5A rule 6: re-take it after `launch` returns and re-read the task before T04). `Err(Aborted)` (the user cancelled or paused during launch, §5A row H7) → no T10: the cancel or pause transition is `phase_exit`'s. Any other error → T10.
   4. Resume path: `resume_phase` recorded on T44 → T05–T08 instead of T04 (`resume_phase_restored`); `running` → T04.
   5. T04 → first prompt for a new task, or a handoff prompt (`origin: handoff`, last summary if any) for a resumed one.
6. `implementation_done`: state `running`, implementation session idle; dirty → `commit` (message from the user; empty → `BadObjective`-style validation error, never an agent-written default); T13 (user) → checkpoint `{phase: verifying}` → spawn `verify`.
7. `verify`: `run_all(stop_on_failure = false)`. Results decide per §1. For repair: compute `Round{phase: Verifying, failing}`; `stop_reason` → T25 `repair_limit_reached` with `Failure{code: "repair_limit", message: reason}`; else T22 (orchestrator) → repair prompt to the implementation session (relaunch a `repair` session if it is gone, after releasing the task lock, with `launch_aborts` (§5A rule 6), so a cancel during the launch is not blocked: the same close-then-launch as step 5.3, i.e. close every old session that is not `closed` / `failed` first, then launch with `supersedes_session_id`; T27 in P8-3b and T38 in P8-4 relaunch the same way).
8. `phase_exit(task, exit)` (used by pause / cancel / fail T10, T25, T31, T36, T42 / accept without PR T29 (`AcceptWithoutPr`) / complete T39 / abandon T45 / cancel of an `interrupted` task T46) implements **P4-3 §5A row H0** and defines no events, order or outcome of its own; this step only names the calls. `phase_exit` takes the task lock and calls `phase_exit_locked(&guard, ..)`, which runs the steps below; a caller that already holds the guard calls `phase_exit_locked` directly and never `phase_exit` (§5A rule 6). In this order:
   0. `SafetyPause { expected, .. }` only: re-read the task; not in `expected` → return `Ok(())`, nothing written, nothing aborted.
   1. If a launch of this task is in flight (in any task state: the first launch in `preparing`, a repair launch in `running`, a reviewer launch in `review`; §5A rule 6), flip the sender of the task's registered `launch_aborts` entry to `true` (row H7: `launch` writes `S03 … (launch_failed)` with outcome `cancelled` itself). Then `ApprovalService::abort_started_operations_for_task(task)` (row O1): `GuardError::Uninterruptible` (a started `pr_merge`, never in alpha) → return `TaskError::Uninterruptible` before anything is written. Cancel running checks (cancellation token) and wait for them to finish. **This packet never writes `operation.outcome_unknown{killed}`**: the `execute_guarded` call that owns the operation does.
   2. `ApprovalService::cancel_open_for_task(task, by)` with `by` = `CancelActor::User` when the task transition that H0 step 3 writes has actor `user`, otherwise `CancelActor::Orchestrator` (that transition's actor is `orchestrator` or `policy`, e.g. `SafetyPause` or a `Fail` the orchestrator writes) — the same rule, word for word, as P4-3 §5A H0 step 2 (pending approvals → `cancelled` and the agent answered `cancelled`; host-policy operations of those approvals → `abandoned`; unused grants → `invalidated`). `cancel_open_for_task` also abandons any `recorded` operation of the task that is still left (defensive; none should exist) with `operation.abandoned` (A, orchestrator); this packet writes no `operation.*` event itself.
   3. The task transition: cancel T03/T11/T16/T21/T26/T32/T37/T43 (actor user); pause `interrupted{user_paused}` T09/T14/T20/T24/T30/T35/T41 (actor user, T09 orchestrator); safety pause `interrupted{<reason>}` with the same transition for the current state (actor orchestrator, `auto_resume_armed: false`; P2-8b limits `workspace_trust_required` to T09/T14/T30 and `denial_limit_reached` to T14/T20); fail T10/T25/T31 (P8-4 writes T36 and T42 through this same `phase_exit` with `Fail`); accept without PR T29 (user, with `acceptance_ack` when `AcceptWithoutPr(Some(_))`, written in the transaction that re-checks it, P8-3b step 5) and complete T39 (P8-4's `accept_ci`, also through here), both with outcome `succeeded`; from `interrupted`: T45 `abandon` (user, outcome `abandoned`; the event carries `failure: Failure{code: "abandoned_by_user", message}`, which the schema requires on every `to: failed`, fixture 10) and T46 (`cancel`, user, outcome `cancelled`). `Complete` is T39 (task in `ci`) only; T29 is written only through `AcceptWithoutPr`. `Fail` picks the transition from the task's current state: T10 in `preparing`, T25 in `verifying`, T31 in `review`, T36 in `pr`, T42 in `ci`; every `to: failed` event carries its `Failure`. Its conditions `no_open_operations` and `approval_not_pending_after` now hold.
   4. `SessionRuntime::shutdown(outcome)` for every live session of the task that is registered in `sessions` (implementation and reviewer), with the outcome of row H8; a `disconnected` session that has no runtime object (the host restarted) is closed with `SessionRuntime::close_disconnected` (P3-5, row H5). A session that is not registered and not `disconnected` belongs to a launch that has not handed it over yet (in flight, or returned `Ok` while its caller waits for the lock): skip it; that caller re-reads the task under the lock and shuts it down (§5A H0 step 4). Errors are logged (`tracing`) and do not undo the transition. `shutdown` sets `closing` first, so no S08/S12 and no T14 follows. It also removes the task's `reviews_in_flight` entry (P8-3b).
   - **A session that closes by itself** (`SessionRuntime::unexpected_close()` becomes `Some(reason)`; it never fires after a host-initiated `shutdown`): one watcher task per live session awaits it, takes the task's lock, re-reads the task state and writes **only** what §5A group A "Task effect" says, and only for the task's **current** sessions: `running` → T14 and `preparing` → T09 only when the closed session is the task's current coding session (the latest session with role `primary` / `repair`); `review` → T30 only when it is the task's current reviewer (the latest session with role `review`; the watcher knows the role from the `SessionConfig` it launched) **and** that reviewer has no `session.review_verdict_recorded` (after the verdict, step 2 of P8-3b owns the reviewer; a process exit then is not an interruption). A reviewer that exits or breaks the protocol **during** its turn never has a verdict: P8-3b step 2 (a) writes nothing for it, so T30 is written by the watcher whether it takes the lock before or after step 2; every other state, and any other session (an earlier reviewer, a superseded coding session), → nothing. Reason and actor: `ProcessExited` → `adapter_disconnected` (actor adapter; fixture 12 events 30–31); `ProtocolError` / `LineTooLong` → `session_unavailable` (actor orchestrator). The `awaiting_permission` cases (rows A2, A4, C3, C4) already have their S16 / S23 and approval events from P4-3; the watcher only adds the T14/T30/T09 that P4-3 did not write (for a blocking pending approval P4-3 wrote T20, the watcher then finds the task `interrupted` and does nothing).
9. `resume`: T44 (user) with `resume_phase` = `interruption.phase` (must satisfy `resume_phase_within_interrupted_phase`) → `queued` → normal scheduling. `prepare` (step 5.3) first closes every session of the previous run that is not `closed` / `failed` (`shutdown(Superseded)`, or `close_disconnected` without a runtime object) and only then launches the replacement, whose `supersedes_session_id` is the previous coding session (the validator requires the old one to be `closed` or `failed`). `abandon` (T45) and `cancel` of an `interrupted` task (T46) are `phase_exit` calls too; the sessions left `disconnected` by a crash have no runtime object and are closed through `close_disconnected`.
10. Desktop commands map 1:1 to the methods; `tasks_list` returns `Vec<TaskView>` (§4: projection rows + interruption + attention) for the sidebar and the task view. `App.tsx` renders `SafetyPauseNotice` for the selected task (§1 "Workspace trust" gives its entry, command and resume path); it refreshes `tasks_list` after the notice's `onChanged`.

### P8-3b

1. On entering `review` (after T23 or T06), and for `review_rerun`: record the task's new review round in `reviews_in_flight` (under the task lock, together with the transition that entered `review`, or with the rerun check of step 5); then, without the lock (§5A rule 6), nonce = 16 random hex; build the brief (§1; no prior reviewer output, no implementer self-assessment) and append the fixed verdict instructions: the block format and the line `Verdict nonce: <nonce>`; `TrustGate::check_before_launch` (§1; any `Err` → T30 through `phase_exit(SafetyPause { reason: WorkspaceTrustRequired, expected: Review })`); launch a child session role `review` with a `PermissionHandler` wrapper that denies every non-`read_only` class with `policy_rule_id: "builtin.reviewer_read_only"` (the decision is still recorded through `ApprovalService`, actor `policy`).
2. Prompt the reviewer **without holding the task lock**: the turn may run for minutes, and during it P4-5b's hook must be able to cancel it and the user's pause / cancel (`phase_exit`, which takes the lock, §5A rule 6) must not wait for it. **The turn has ended normally only when `SessionRuntime::prompt` returned `Ok((turn, stop_reason))`** (any stop reason, `cancelled` included). **What step 2 does is decided by the reviewer session's state re-read under the lock, not by the error type**; the error only shows which path P3-5b took (`crates/agentdock-orchestrator/src/session_runtime.rs`; line numbers on main at `3584f3a`, where P3-5b merged; unchanged from `21ecf02`):
   - the process exits or the connection breaks during the turn: `on_closed` (1284–1362) writes S12 / S16 (`disconnected`) or S13 / S23 (`failed`) and publishes `unexpected_close`, then answers the prompt `Err(Closed)` (`prompt` 1940–1968);
   - the agent answers `session/prompt` with a JSON-RPC error: `on_turn_result` (1159–1214) treats it as a protocol error, `on_closed(ProtocolError, prompt_failed)` writes S13 `active → failed` and publishes `unexpected_close`, then the prompt returns `Err(Agent(..))` (asserted by `tests/session_runtime_paths.rs` `prompt_error_is_a_protocol_error`);
   - a `shutdown` that has begun before the event loop sends the prompt: the event loop decides and sends in one step (`write_prompt_submitted`, 1971–2012, checks `stopping` inside the S05 transaction), so nothing is written (no S05), nothing is sent, the call returns `Err(Closed)` and the session stays `idle` (doc comment of `prompt`, 1927–1939). A prompt the loop already sent is ahead of `shutdown`'s `session/cancel` and ends `cancelled` (or through H2's timeout). This ends in (a) below.

   After `prompt` returns, take the task lock and inside it re-read the task and the reviewer session, then: (a) the session is `disconnected`, `closed` or `failed`, whatever `prompt` returned (`Err(Closed)` after an exit or broken connection, `Err(Agent(..))` after a prompt error, whose S13 left it `failed`, or even `Ok` when the process exited right after the turn), or `prompt` returned `Err(Closed)` while the session is `idle` (only possible once a `shutdown` of this session has really begun, i.e. a `phase_exit` (H0) owns it and closes it; a reviewer tripped by P4-5b never gets here, because P4-5b only calls `cancel()`, so its turn returns `Ok(cancelled)` and goes to (c)), **and every other combination not listed in (a2)–(c)** (for example `Err(Closed)` with the session still `active` / `awaiting_permission`, after that `shutdown` returned `Err(ApprovalPending)`: the `shutdown` caller owns the session, and if its close failed the task shows `close_failed` through step 5) → write nothing (no verdict, no summary, no `shutdown`), whichever of step 2 and the watcher takes the lock first; for `disconnected` / `failed` the watcher writes T30 (`adapter_disconnected`, or `session_unavailable` for a protocol or prompt error); (a2) the session is `idle`, or still `active` because the turn end itself could not be stored, and `prompt` returned any other `Err` → first the (b) check (task still `review` and this reviewer still the current one; otherwise (b) applies and nothing else is written); then step 4 with `<kind> = turn_not_ended`, or `denial_limit` when the session has a `session.denial_limit_reached` (step 4's rule wins); the errors that reach this are `Err(WriteFailed(..))` (`end_turn`, 1229–1278: part of the turn's output, or the S09 itself, could not be stored, so the verdict text is incomplete) and `Err(Internal(..))` (`end_turn` found no running turn); (b) and (c) apply when `prompt` returned `Ok` and the session is `idle`, and (b) also to (a2). (b) the task has left `review`, or this reviewer is not the task's current reviewer (a newer `session.created{role: review}` exists) → `shutdown` this reviewer and write **no** verdict and no summary; the outcome is §5A row H8's for the event that moved the task (`cancelled` after a cancel, `abandoned` after a pause or safety pause, `failed` after a fail), and `superseded` when a newer reviewer exists; (c) otherwise check whether the reviewer session has a `session.denial_limit_reached`: if it has, go to step 4 with `<kind> = denial_limit` **without parsing** the reviewer's output (P2-8c allows only that verdict then); if not, take the agent text of that turn from the session's message deltas and `parse_verdict(text, nonce, stop_reason)`. Steps 3–4 (the writes and the `shutdown`) run inside this same lock; the turn has already ended, so `shutdown` does not wait for a cancel acknowledgement (except after `Err(NotIdle)` and in (d), where it waits at most `cancel_ack`, rows H2 / H3).

   `prompt` errors that leave no session event: `Err(Store(..))` (the S05 transaction of `write_prompt_submitted`, 1971–2012, failed: nothing was written or sent, the session is still `idle`) → (a2) with `turn_not_ended`. `Err(NotIdle)` (another turn of this reviewer is running; step 1 sends the only prompt, so this is a bug) → `tracing::error!`, then the (b) check, then step 4 with `turn_not_ended` (or `denial_limit`); before its `shutdown(Failed)`, a pending approval of the reviewer is cancelled with `cancel_for_session(session, CancelActor::Orchestrator)`, because `shutdown` refuses while one is pending (`Err(ApprovalPending)`); if `shutdown` still returns `Err(ApprovalPending)` (a request arrived in between), cancel once more with `cancel_for_session(session, CancelActor::Orchestrator)` and retry `shutdown` once; a second failure is logged and leaves the session to step 5's `close_failed`.

   (d) **A reviewer stopped by P4-5b that ignores `session/cancel`.** Step 2 awaits `prompt` together with its round's `denial_trip` (`ReviewInFlight`, §4), which P4-5b's hook notifies after its `cancel()` (P4-5 §5 P4-5b step 4). Once notified, step 2 waits up to `AcpTimeouts::cancel_ack` (10 s) more for `prompt`; if `prompt` returns first, the paths above apply ((c) finds the `session.denial_limit_reached`). On the timeout: take the task lock and re-read; if the task is still `review`, this reviewer is still the current one and still in `reviews_in_flight` with this round, and its session is `active` / `awaiting_permission` → `cancel_for_session(session, CancelActor::Orchestrator)` (nothing when no approval is pending), step 4 with `<kind> = denial_limit` (verdict + host summary in one transaction), then `shutdown(Failed)` (row H2 / H3: `session/cancel`, then the `cancel_ack` timeout path, so the session ends `closed` with outcome `failed` even if the agent never answers; `Err(ApprovalPending)` → cancel once more and retry once, as for `Err(NotIdle)` above), remove the `reviews_in_flight` entry, release the lock and drop the `prompt` future (it could only return `Err(Closed)` now). Any other re-read state → release the lock and keep awaiting `prompt`; the paths above then decide. So P8-3b stays the only writer of the reviewer's verdict and shutdown, and a hung reviewer is closed without the user. In every case remove the task's entry from `reviews_in_flight` before releasing the lock, if it still holds this reviewer's round. The launch path removes it the same way when the trust gate refuses or `launch` fails or is aborted, and `phase_exit_locked` removes it in H0 step 4, so a task never stays marked after its reviewer is gone.
3. `Ok(verdict)` → append `session.summary_recorded{purpose: completion, source: agent_generated, content: canonical JSON of the verdict (redacted, bounded)}` and, in the same transaction, `session.review_verdict_recorded{verdict, head_sha: the briefed SHA, blocking_count, suggestion_count, summary_id}` (actor orchestrator, P2-8c) → `shutdown(Succeeded)` the reviewer session (§5A row H8).
   - `Blocking` → `Round{phase: Review, failing: categories}` → `stop_reason` → T31 (through `phase_exit_locked(&guard, Fail)`: the lock is already held, step 8 of P8-3a) or T27 (orchestrator, written under the lock); after releasing the lock, the findings go to the implementation session as the repair prompt (relaunching a `repair` session outside the lock if it is gone, §5A rule 6).
   - `Mergeable` → no transition. The UI shows "Reviewer found no blocking issues — Proceed to PR / Accept without PR / Send back".
4. `Err(_)` → no transition; record the error kind in a host-generated summary (`source: host_generated`, content "verdict unparseable: <kind>") and `session.review_verdict_recorded{verdict: unparseable, error: <kind>, counts 0}` in the same transaction, where `<kind>` is `denial_limit` whenever the reviewer session has a `session.denial_limit_reached` (step 2). P4-5b only cancels such a turn; this step is the **only** writer of the verdict, the summary and the shutdown for it (P2-8c "one verdict per reviewer session"). Then `shutdown(Failed)` the reviewer session (§5A row H8); UI offers "Rerun review" (new nonce, new fresh session) and "Send back".
5. User commands. Each takes the task lock first and, holding it, refuses with `Err(TaskError::ReviewerRunning { close_failed })` (nothing written, nothing aborted) while a reviewer of the task is running: the task is in `reviews_in_flight` (`close_failed: false`) or has a session with role `review` that is not `closed` / `failed` although no round is in flight (`close_failed: true`: that reviewer's `shutdown` failed and was logged). Refusing (instead of closing the running reviewer and then transitioning) keeps step 2 the only writer of a reviewer's verdict and shutdown, needs no rule for a half-finished verdict, and leaves no reviewer running after the task moved on; pause and cancel stay available (they close the reviewer through `phase_exit`). The UI disables the four buttons and shows "Reviewer running" meanwhile; when the running reviewer session has a `session.denial_limit_reached` (P4-5b cancelled its turn), `FindingsView.reviewer.denial_limit` is `true` (step 6) and the panel adds "The reviewer was stopped after repeated denials. If it does not end its turn, AgentDock closes it shortly." (en + zh-TW; step 2 (d)); with `close_failed: true` it shows instead "The reviewer session is still open because closing it did not finish. Pause or cancel the task to close it; the review commands stay unavailable until then." (en + zh-TW), because no review command can succeed until a pause or cancel closes that session.
   - `review_proceed_to_pr(acknowledged_ids: Vec<String>)` → T28 (user, needs `no_unreconciled_operations`) and `review_accept_without_pr(acknowledged_ids)` → T29 (user). `acknowledged_ids` are the unverified items the dialog showed and the user ticked (empty when the dialog showed none). The backend compares them, as a set, with the current unverified ids (P6-3): different → `Err(TaskError::UnverifiedItems { ids: current })`, no transition, and the UI shows the dialog again with the current list (the same idea as P6-3's `shown_status`: an item changed after the user looked). Equal and non-empty → the transition carries `acceptance_ack{unverified_item_ids: ids}`; equal and empty → no `acceptance_ack` (P2-8c requires it exactly when an item is not `passed`). For T28 the comparison runs inside the `Store::transact` that appends T28 (`AcceptanceService::unverified_in(tx, task)`). For T29 it runs twice: once under the lock **before** `phase_exit_locked(&guard, AcceptWithoutPr(ack))` (`AcceptanceService::unverified`), so a mismatch has no side effect at all (H0 steps 1–2 never run), and again inside the transaction of H0 step 3 (`unverified_in`), because P6-3's item commands do not take the task lock; a mismatch there returns the same error after steps 1–2, which in `review` with no reviewer running had nothing to abort or cancel.
   - `review_send_back(note)` → T27 (orchestrator acting on the user's command) with the user's note, written under the lock; the repair prompt (and a relaunch, if needed) after releasing it (§5A rule 6).
   - `review_rerun` → step 1 with a new nonce and a new fresh reviewer.
   - The `src-tauri` review commands map `ReviewerRunning` to the IPC code `reviewer_running` with `close_failed`, and `UnverifiedItems` to `unverified_items` with the current ids.
6. `FindingsPanel`: fed by `review_findings(task_id) -> FindingsView` (`src-tauri/src/commands/review.rs`; TS types in `src/ipc/review.ts`). `FindingsView` holds the latest verdict and its findings (below) and `reviewer: ReviewerStatus | null`, with `interface ReviewerStatus { close_failed: boolean; denial_limit: boolean }` (Rust `ReviewerStatus`, same serde names): `null` only when the task has no round in `reviews_in_flight` **and** no review session that is not `closed` / `failed` (exactly when step 5 would not refuse); otherwise `close_failed` by step 5's check (a round in `reviews_in_flight` → `false`, also while its session is still launching; an open review session without a round → `true`) and `denial_limit` = that session has a `session.denial_limit_reached`. The panel disables the four review buttons whenever `reviewer` is not `null`. It reads the latest completion summary of the latest review session; lists Blocking and Suggestion findings with text tags (UX-64); all text rendered as text nodes. A `mergeable` verdict is labelled "AI reviewer: no blocking findings — not an approval"; the panel never shows "approved" or a check mark for an AI verdict (only the user's T28 is an approval).

**Accepting rules for the harness writes** (CONVENTIONS §0 rule 10 (b)): `interrupted{workspace_trust_required}` and the `safety_stop` attention — P2-8 §5 lines 175 and 174 (§1 "Workspace trust"); `session.review_verdict_recorded` (P8-3b) — line 177 (actor `orchestrator`, role `review`, at most one per reviewer session, written before the session is `closed` / `failed`; after that session's `session.denial_limit_reached` only `unparseable{denial_limit}`); T28 — line 178 (actor `user` only); `acceptance_ack` on T28 / T29 — line 179 (required exactly when the latest checklist has a non-`passed` item, and equal to those items as a set). What must not follow: no T28 written by `orchestrator` or `policy` after a `mergeable` verdict (an AI verdict never satisfies approval).

## 6. Tests to write first

`crates/agentdock-orchestrator/src/tasks/stop.rs` unit tests:

| Test | Expected |
| --- | --- |
| `under_limit_continues` | 2 rounds with different failures, max 3 → `None` |
| `max_rounds_stops` | 4 rounds → `MaxRounds` |
| `same_failure_twice_stops` | last two rounds both `{"unit"}` → `SameFailureTwice` |
| `same_set_in_different_phase_is_not_repeat` | Verifying `{"x"}` then Review `{"x"}` → `None` |

`crates/agentdock-orchestrator/src/tasks/verdict.rs` unit tests:

| Test | Expected |
| --- | --- |
| `parses_valid_block` | text with prose + one block → `Ok` |
| `missing_block` | `NoBlock` |
| `two_blocks` | `MultipleBlocks` |
| `wrong_nonce_rejected` | block with another nonce (e.g. copied from a file the agent read) → `WrongNonce` |
| `turn_not_ended` | stop reason `max_tokens`, `refusal` or `cancelled` → `TurnNotEnded` |
| `inconsistent_verdict` | mergeable with a blocking finding; blocking with none → `Inconsistent` |
| `oversized_and_bad_json` | 65 KiB block → `TooLarge`; invalid JSON → `BadJson` |
| `bad_category_rejected` | category `"../x"` → `BadJson` |

Each row is one `#[test]`: `stop::` has 4 and `verdict::` has 8 (`oversized_and_bad_json` is one test with two assertions), 12 in total.

`crates/agentdock-orchestrator/tests/task_flow.rs` (mock agent from P3-3 through a test adapter whose command is `--scenario scripted`, so one adapter serves every role: without directives it behaves as `echo`, and a test puts directives such as `EDIT-PATH:` / `SAY:` into the task objective, which the first prompt contains; checks via `agentdock-test-check` from P6-1). Unless a test says otherwise, its project is trusted first: `TrustGate::confirm` with the shown digest of the test repo, whose detected list is empty (P3-9: a repo without `.claude/`, `.codex/`, `.gemini/` scans to an empty list with no problem, `no_config_first_use_still_asks`):

| Test | Expected |
| --- | --- |
| `happy_path_to_review` | create → T01, T02, base checkpoint, session events, T04 → mock replies → `implementation_done("msg")` → commit, T13, verifying checkpoint, check passed, T23; final state `review` |
| `every_transition_passes_table_check` | for every `task.state_changed` written in all tests, `check_task_transition` with the recorded facts is `Ok` (assert inside a store hook) |
| `failing_check_sends_back_then_passes` | first check `exit 1` → T22, repair prompt contains the check name and exit code; second run passes → T23 (G8 "test failure repair") |
| `repair_limit_fails_task` | check always fails, max 3 → after round 4 or repeated failure → `failed` with `repair_limit` |
| `errored_check_waits_for_user` | program missing → task stays `verifying`, attention `phase_decision_pending` |
| `two_tasks_in_parallel_isolated` | two tasks, `max_parallel_tasks = 2`: both run; each session cwd is its own worktree; task A's objective carries `EDIT-PATH: <a file in task B's worktree>` so the mock requests an edit there → denied by the P5-3 scope (`approval.resolved{denied, policy_rule_id: builtin.path_scope}`) and the file is untouched (G4) |
| `third_task_waits_for_slot` | three tasks, max 2 → third stays `queued` until one leaves the active states |
| `agent_exit_interrupts_task` | the test adapter runs `exit-mid-turn` (exits 4 during the first turn) while the task is `running` → `S12` then `T14 interrupted{adapter_disconnected}` (adapter) (§5A rows A1 + Task effect); no orphan process |
| `protocol_error_interrupts_with_session_unavailable` | mock `oversize` while `running` → `S13 active→failed (protocol_error, outcome: failed)` then `T14 interrupted{session_unavailable}` (orchestrator); never `adapter_disconnected` (§5A row A3) |
| `pause_while_awaiting_approval` | objective with `EDIT-PATH:`; pause with the permission pending → `approval.resolved{cancelled}` then `T20 interrupted{user_paused}` (partial order of §5A, `S15` may come before or after `T20`), then `S06 idle→closed (outcome: abandoned)`; projector accepts every event |
| `pause_and_resume_running` | pause → `T14 interrupted{user_paused}` (user), then the session ends `idle→closed (session_closed, outcome: abandoned)` (orchestrator); no `disconnected` state and no second T14; no orphan process; resume → T44, T02, a new session whose `session.created` carries `supersedes_session_id` = the paused one, T04, handoff prompt sent |
| `cancel_with_pending_approval` | objective with `EDIT-PATH:`, permission pending → cancel → the partial order of §5A (fixture 03 events 13–16): `approval.resolved{cancelled}` (user) precedes both `T21` (user) and `S15 awaiting_permission→idle` (adapter); `S15` precedes `S06 idle→closed (outcome: cancelled)` (orchestrator); `T21` precedes `S06`; `S15` and `T21` in either order (repeat 10 times); no `disconnected`, no T14 |
| `cancel_abandons_recorded_operation` | a recorded `git_push` waiting for approval (task `awaiting_approval`, return_state `pr`) → cancel → `approval.resolved{cancelled}`, `operation.abandoned`, then T21 |
| `restart_leaves_tasks_interrupted` | crash mid-run (drop service), reopen + recovery → `interrupted{host_crashed}`; nothing resumes until `resume` |
| `retry_restarts_from_running` | failed → `retry` → T47 → … → T04 → `running` (never T05–T08) |
| `agent_cannot_finish_implementation` | objective with `SAY: done, tests pass` → the mock says it; task stays `running` (only the user triggers T13) |
| `only_other_platform_checks_blocks_in_verifying` | the project's only check has `platforms` = another OS → after `implementation_done`, no `check.*` event, no T23 / T22, task stays `verifying`, attention `phase_decision_pending` |
| `untrusted_workspace_pauses_before_launch` | project with `.claude/settings.json` and no trust record → no `session.created`, no process; `T09 preparing→interrupted{workspace_trust_required}` (orchestrator, `auto_resume_armed: false`); attention `safety_stop`; after `TrustGate::confirm` + `resume` the task reaches `running` |
| `config_changed_during_run_blocks_relaunch` | trusted project; the mock edits `.mcp.json` in the worktree (`EDIT-PATH`, allowed); the test kills the implementation session's process (P3-2 helper) after `implementation_done`, so the failing check's repair needs a relaunch → `T14 interrupted{workspace_trust_required}` instead of a new session |
| `first_prompt_contains_boundaries` | prompt text contains the objective, the issue URL and the "do not push / merge / open PRs" instruction |
| `cancel_during_launch_writes_launch_failed_cancelled` | the test adapter runs `hang-init`; cancel while the task is `preparing` and the session `starting` → `T11 preparing→cancelled` (user) and `S03 starting→failed (launch_failed, outcome: cancelled)` (orchestrator), in either order (fixture 03 events 21–22 show T11 first; §5A row H7); no T10, process gone |
| `cancel_then_agent_exits_before_turn_end` | objective with `EDIT-PATH:` and `ON-CANCEL: exit`; permission pending → cancel → `approval.resolved{cancelled}` precedes `T21`; the agent exits when `shutdown` sends `session/cancel`: `S16` (adapter, by P4-3) then `S21 disconnected→closed (outcome: cancelled)`; the session ends `closed` (not stuck in `awaiting_permission`), no T14, task `cancelled` (§5A rows C3, H3) |
| `session_outcome_follows_task_end` | three tasks ending by cancel, by pause, and by repair limit (`failed`); a fourth accepted without PR (T29): the implementation session's closing transition carries `cancelled`, `abandoned`, `failed` and `succeeded` respectively (§5A row H8); every event passes the projector |
| `abandon_interrupted_task_closes_sessions` | crash mid-run, reopen + recovery (task `interrupted{host_crashed}`, session `disconnected`); `abandon` → `T45 interrupted→failed` (user) with `failure.code = abandoned_by_user`; the former session `S21 disconnected→closed` with trigger `abandoned` and `outcome: abandoned` (via `close_disconnected`); no process, no new session; the projector accepts every event (§5A rows H5, H8) |
| `cancel_interrupted_task_writes_t46` | (a) paused task (`interrupted{user_paused}`, session already `closed` with `abandoned`): `cancel` → `T46 interrupted→cancelled` (user), the closed session untouched; (b) crashed task with a `disconnected` session: `cancel` → T46, then `S21` with `outcome: cancelled` (§5A rows H5, H8) |
| `resume_closes_every_old_session_first` | (a) the reviewer runs `exit-mid-turn` while the task is `review` → T30; resume (T44 …): the idle implementation session `idle→closed` (trigger `session_closed`, `outcome: superseded`; S06 allows no other trigger) precedes the new `session.created`, which carries `supersedes_session_id`; never two live sessions; no orphan process; (b) crash and restart: the `disconnected` session is closed through `close_disconnected(Superseded)` before the new `session.created` (§5A row H9) |
| `cancel_during_repair_launch_is_not_blocked` | failing check → T22; the implementation session was killed first (P3-2 helper), so the repair needs a relaunch, and a test hook makes that second launch use scenario `hang-init`; `cancel` while the repair session is `starting` returns within 5 s: `T16 running→cancelled` (user) and `S03 starting→failed (launch_failed, outcome: cancelled)` (orchestrator) in either order; no T14, no orphan process (§5A rule 6, row H7) |
| `safety_pause_after_cancel_writes_nothing` | untrusted project (`.claude/settings.json`, no trust record); a test hook holds `check_before_launch` until the test has cancelled the task (`T11 preparing→cancelled`); then the gate returns `Required` → `phase_exit(SafetyPause { expected: Preparing })` writes nothing: no `T09`, no event after the cancel's, no `session.created` |
| `relaunch_after_aborted_launch_is_not_aborted` | the first launch runs `hang-init`; pause while `starting` → `T09 interrupted{user_paused}` and `S03 (launch_failed, outcome: cancelled)`; resume with the normal scenario → the new launch gets a new generation, is not aborted by the earlier flip, and the task reaches `running` (T04) |
| `cancel_right_after_launch_ok_closes_new_session` | a test hook holds the prepare path after `launch` returned `Ok` and before it re-takes the lock; `cancel` → `T11` and `phase_exit` skips the unregistered `idle` session (no `close_disconnected`, no error); after the hook releases, the prepare path re-reads `cancelled` and shuts the session down: `S06 idle→closed (outcome: cancelled)`; no T04, no orphan process |
| `cancel_kills_started_operation_once` | a task in `pr` with a started `git_push` whose effect blocks (test-only hook as in P7-2 `push_timeout_is_outcome_unknown`); cancel; expected: exactly one `operation.outcome_unknown{killed}` (actor orchestrator) written by `execute_guarded`, none by `phase_exit`; then `T37 pr→cancelled` (user), accepted because `no_open_operations` holds; the push process is gone (§5A row O1) |
| `session_config_copied_from_adapter` | the test adapter sets `permission_mode: Some("plan")`, `question_requests: true` and `client_fs: true`; a `TaskTestHooks.on_launch` closure records `(role, permission_mode, question_requests, client_fs)` of every `SessionConfig` handed to `launch` → the primary session, a repair session (failing check → T22 with the session gone) and a reviewer all carry the adapter's three values; with an adapter that leaves them unset → `None`, `false`, `false`. P8-3a asserts the fields that exist when it merges; each of P3-10b, P4-5a and P4-6a that merges later adds its field's assertions |

`crates/agentdock-orchestrator/tests/review_flow.rs` (same test adapter with `--scenario scripted`; a test passes `--arg <verdict JSON>` and optionally `--nonce <hex>` to the adapter command; the reviewer brief contains the line `Verdict nonce: <nonce>`, which the mock uses):

| Test | Expected |
| --- | --- |
| `reviewer_exit_interrupts_review` | the reviewer runs `exit-mid-turn` while the task is `review` (`ProcessExited`) → `S12 active→disconnected` then `T30 review→interrupted{adapter_disconnected}` (adapter); no verdict and no summary for the reviewer; `reviews_in_flight` empty afterwards (§5A group A Task effect; fixture 12 events 30–31 for the reason). Run twice, once per lock order, forced with `TaskTestHooks` (§4): **watcher first**: `review_turn_before_lock` holds step 2 until the test sees T30 in the store, then releases it; **step 2 first**: `watcher_before_lock` holds the watcher until `review_turn_after_unlock` fires, then releases it. Both orders: exactly one T30, nothing else after S12 |
| `reviewer_prompt_error_interrupts_review` | the reviewer's launch uses scenario `prompt-error` (test hook, as in `cancel_during_repair_launch_is_not_blocked`; the agent answers `session/prompt` with `-32603 boom`) → `S13 active→failed (protocol_error, error.code: prompt_failed)` then `T30 review→interrupted{session_unavailable}` (orchestrator); `prompt` returned `Err(Agent(..))`; no verdict, no summary, no `turn_not_ended`; `reviews_in_flight` empty afterwards; the same two lock orders as `reviewer_exit_interrupts_review`, each with exactly one T30 (step 2 (a): decided by the `failed` session, not by the error) |
| `reviewer_protocol_error_interrupts_review` | the reviewer's launch uses scenario `oversize` (test hook, as in `cancel_during_repair_launch_is_not_blocked`) and breaks the line limit during its turn (`ProtocolError` / `LineTooLong`) → `S13 active→failed (protocol_error, outcome: failed)` then `T30 review→interrupted{session_unavailable}` (orchestrator); no verdict, no summary; the same two lock orders as above, each with exactly one T30 |
| `implementation_exit_during_review_writes_no_t30` | the test kills the idle implementation session's process (P3-2 helper) while the task is `review` → `S08 idle→disconnected` only; the task stays `review`; a later blocking verdict still sends it back and a repair session is relaunched |
| `reviewer_is_fresh_child_review_role` | `session.created{role: review, parent_session_id: <impl>, launch_method: new}` |
| `brief_has_only_allowed_parts` | brief contains branch, head SHA, objective, diff summary, check results and the fixed verdict instructions (block format and the `Verdict nonce:` line); does not contain the implementer's transcript text |
| `reviewer_write_permission_denied_by_policy` | objective with `REVIEWER-EDIT-PATH: <file>` → the mock reviewer requests an edit → `approval.resolved{denied, actor policy, policy_rule_id: builtin.reviewer_read_only}`; the file does not contain `edited-by-mock` |
| `blocking_verdict_sends_back` | verdict blocking → summary recorded, T27, repair prompt lists the findings |
| `mergeable_waits_for_user` | verdict mergeable → no transition; `review_proceed_to_pr` → T28 by `user` |
| `proceed_requires_ack_for_unverified_items` | checklist with one `failing` item → `review_proceed_to_pr([])` → `UnverifiedItems { ids: ["ac_2"] }`, still `review`; `["ac_2"]` → T28 by `user` with `acceptance_ack{unverified_item_ids: ["ac_2"]}`; the same for `review_accept_without_pr` (T29 through `AcceptWithoutPr`), where the refused call writes no event at all (no approval, session or task event) |
| `stale_acknowledgement_asks_again` | the dialog showed `["ac_2"]`, then the user marked `ac_2` verified in the inspector; `review_proceed_to_pr(["ac_2"])` → `UnverifiedItems { ids: [] }`, no transition; `review_proceed_to_pr([])` → T28 without `acceptance_ack` |
| `no_checklist_no_guard` | task without checklist → T28 as before, no `acceptance_ack` |
| `review_commands_refused_while_reviewer_runs` | the reviewer runs `slow`; `review_rerun`, `review_proceed_to_pr([])`, `review_accept_without_pr([])` and `review_send_back("x")` each → `Err(ReviewerRunning { close_failed: false })` with nothing written; after the reviewer's verdict is recorded, `review_send_back("x")` → T27 |
| `stale_reviewer_is_closed_without_verdict` | a test hook keeps reviewer A alive through `phase_exit` (as if its `shutdown` had failed and been logged, P8-3a step 8.4); A runs `slow`; `pause` → T30; then A's turn ends with a valid `mergeable` block → A is closed with outcome `abandoned`; no `session.review_verdict_recorded` and no summary for A; the task stays `interrupted` |
| `old_reviewer_exit_while_running_writes_no_t14` | the same hook keeps reviewer A alive after its `blocking` verdict; T27 → `running`; the test kills A's process (P3-2 helper) → A's `S08` / `S12` only; no T14, no T30; the task stays `running` and its implementation session is untouched |
| `reviewer_exit_after_verdict_writes_no_t30` | the keep-alive hook keeps reviewer A alive after its `mergeable` verdict; the test kills A's process → A's `S08` only; no T30; the task stays `review` |
| `reviewer_close_failure_allows_only_pause_or_cancel` | the same hook after a `mergeable` verdict; `review_proceed_to_pr([])` → `Err(ReviewerRunning { close_failed: true })`, nothing written; the hook then lets shutdowns through; `pause` → T30 and A closed with outcome `abandoned` |
| `review_turn_does_not_hold_task_lock` | the reviewer runs `slow` (turn in progress); `pause` returns within 2 s with T30 `interrupted{user_paused}` and the reviewer closed `abandoned`; no verdict is recorded afterwards |
| `denial_event_skips_parsing` | the mock reviewer prints a valid `mergeable` block, but the test appends `session.denial_limit_reached` for it before the turn ends → `session.review_verdict_recorded{unparseable, error: denial_limit}`, not `mergeable` |
| `denial_limit_ignored_cancel_closes_reviewer` | objective with `REVIEWER-EDIT-PATH: <file>` and `ON-CANCEL: ignore`, `cancel_ack = 1 s`; after the policy denial the test appends `session.denial_limit_reached` for the reviewer (test hook), calls `SessionRuntime::cancel()` on it and then `note_reviewer_denial_trip(task)` (as P4-5b's hook does; no P4-5b needed) → the mock ignores `session/cancel`; after about 1 s exactly one `session.review_verdict_recorded{unparseable, error: denial_limit}` and one host summary; the reviewer ends `closed` with outcome `failed` through the `cancel_ack` timeout path; the mock process is gone; `reviews_in_flight` empty; the task stays `review` and `review_rerun` is accepted; the test finishes within 10 s |
| `denial_limit_cancel_records_unparseable_verdict` | the test appends `session.denial_limit_reached` for the reviewer (test hook; no P4-5b needed) and calls `SessionRuntime::cancel()` on it → exactly one `session.review_verdict_recorded{unparseable, error: denial_limit}`, one host summary, reviewer `closed` outcome `failed`; task stays `review` |
| `verdict_event_recorded_not_approval` | mergeable → `session.review_verdict_recorded{verdict: mergeable, head_sha}` on the reviewer session, in the same transaction as the summary; no `task.state_changed` follows until the user acts; unparseable → `{verdict: unparseable, error: no_block}` |
| `agent_mergeable_never_moves_to_pr_alone` | after a mergeable verdict and 5 s, state is still `review` |
| `unparseable_verdict_offers_rerun` | no block → host summary "verdict unparseable: no_block"; `review_rerun` starts a new reviewer with a new nonce |
| `nonce_from_previous_round_rejected` | the adapter passes `--nonce 0123456789abcdef` (not this round's nonce, as a block copied from an earlier round would carry) → `WrongNonce` |
| `repeated_category_fails_task` | two blocking rounds with the same category set → T31 `failed` |

**Through the real hook.** `denial_limit_cancel_records_unparseable_verdict` calls `cancel()` directly, so it cannot catch a lock held across the turn. Whichever of P8-3b and P4-5b merges second (both wave 12) adds `reviewer_denial_limit_through_hook` — to `review_flow.rs` if P8-3b is second, otherwise to P4-5b's `denial_limit.rs` — plus a mock directive `REVIEWER-EDIT-REPEAT: <n> <path>` (the reviewer-only form of P4-5b's `EDIT-REPEAT`, in `crates/agentdock-mock-agent/src/scenarios.rs` and `README.md`): a real reviewer requests a write 3 times, each denied by `builtin.reviewer_read_only` → `ApprovalService` counts → P4-5b's hook → `SessionRuntime::cancel()` → P8-3b records exactly one `session.review_verdict_recorded{unparseable, error: denial_limit}` and closes the reviewer; the whole test finishes within 15 s (no deadlock); the task stays `review`.

Reviewer sessions end `closed` with `outcome: succeeded` after a parsed verdict and `failed` after an unparseable one (asserted in `blocking_verdict_sends_back` and `unparseable_verdict_offers_rerun`).

P8-3a UI and IPC (CONVENTIONS §0 rule 10; test data is `src-tauri/tests/fixtures/ipc/task_view.json`, variants made by overriding fields with values from `TASK_STATES` / `INTERRUPTION_REASONS`; the Tauri `invoke` is mocked with `vi.fn()`): `src/components/SafetyPauseNotice.test.tsx` — `shown_only_for_trust_pause` (the fixture row → the trust text and the "Review workspace trust" button; the same row with `state: 'running'` and `interruption: null`, or with `interruption.reason: 'user_paused'` → renders nothing), `opens_dialog_with_task_id` (click → `WorkspaceTrustDialog` mounted; the first `invoke` is `workspace_trust_status` with the fixture's `project_id` **and** `task_id`), `resume_after_confirm` (no `task_resume` call and no "Resume task" button before the confirm; `workspace_trust_confirm` resolves → "Resume task" shown; click → exactly one `invoke('task_resume', { taskId })` and `onChanged` called), `store_unavailable_offers_check_again` (`workspace_trust_status` rejects with code `trust_store_unavailable` → its message, no "Trust this workspace" button, "Check again" calls `workspace_trust_status` once more). Rust unit test in `commands/tasks.rs`: `task_view_matches_fixture` (a `TaskView` built from fixture 14's `T09 interrupted{workspace_trust_required}` task by the same function `tasks_list` uses serializes to exactly `task_view.json`). `contract.test.ts` gains the `INTERRUPTION_REASONS`, `TASK_STATES` and `ATTENTION_REASONS` rows.

`src/components/FindingsPanel.test.tsx`: Blocking/Suggestion tags as text; finding text with `<img onerror>` rendered as text; empty state "No review yet"; `mergeable_is_labelled_not_an_approval` (a `mergeable` verdict shows "AI reviewer: no blocking findings — not an approval" and no element with text "Approved" / a check-mark icon); `reviewer_close_failed_says_pause_or_cancel` (`reviewer: { close_failed: true, denial_limit: false }` shows the pause-or-cancel text and the four review buttons disabled); `reviewer_denial_limit_shows_auto_close_note` (`reviewer: { close_failed: false, denial_limit: true }` shows the "stopped after repeated denials … closes it shortly" text, the four buttons disabled; `reviewer: null` shows neither text and enables them).

Command registration (CONVENTIONS §0 rule 8): adds the commands of `commands/tasks.rs` (P8-3a: `task_create`, `task_prompt`, `task_done`, `task_pause`, `task_cancel`, `task_resume`, `task_retry`, `tasks_list`) and of `commands/review.rs` (P8-3b: `review_findings`, `review_proceed_to_pr`, `review_accept_without_pr`, `review_send_back`, `review_rerun`) to `COMMANDS` in `src-tauri/tests/command_registration.rs`.

## 7. Acceptance commands and expected results

```bash
cargo test -p agentdock-desktop --test command_registration       # every_command_is_registered passes with the commands of commands/tasks.rs (P8-3a: task_create, task_prompt, task_done, task_pause, task_cancel, task_resume, task_retry, tasks_list) and of commands/review.rs (P8-3b: review_findings, review_proceed_to_pr, review_accept_without_pr, review_send_back, review_rerun)
cargo test -p agentdock-orchestrator --lib -- tasks::stop:: tasks::verdict::   # 12 unit tests pass (4 stop + 8 verdict; libtest takes several filters only after `--`, cargo takes one)
cargo test -p agentdock-orchestrator --test task_flow -- --test-threads=1  # 32 pass
cargo test -p agentdock-orchestrator --test review_flow -- --test-threads=1   # 26 pass (P8-3b); 27 when P8-3b merges after P4-5b (`reviewer_denial_limit_through_hook`)
cargo clippy --workspace --all-targets -- -D warnings                      # both PRs: every test target of every workspace member compiles
npm test                                                                   # P8-3a: SafetyPauseNotice tests pass (4; plus mirrors_equal_schema_enums if P8-3a creates contract.test.ts); P8-3b: FindingsPanel tests pass (6)
cargo test -p agentdock-desktop task_view_matches_fixture                  # P8-3a: 1 pass
npm run typecheck                                                          # the IPC codes `reviewer_running` (with `close_failed`) and `unverified_items` are typed (CONVENTIONS §0 rule 6)
```

Windows-only (CI): `task_flow` and `review_flow` also run in the `windows-latest` job (mock agent and check binaries are `.exe`; orphan-process assertions use the P3-2 helpers).

Real-agent E2E (ignored by default, owner's machine; ADR-0002 X-4): `#[ignore = "needs real agent; set AGENTDOCK_REAL_AGENT_E2E=1"]` `real_claude_code_small_task` and `real_codex_small_task` from P3-6's harness, run through `TaskService` up to `review`. List them and their last passing commit in the PR.

### Verified during implementation (known gaps, not specified step by step)

The normal paths above (who writes which event, in which order, with which actor and `outcome`) are specified and must match the contract. The concurrent and restart cases below are **not** specified step by step; the implementer confirms them with tests, and the owner tracks them in the GitHub issue linked from README "Not yet covered":

- H0 steps 1–3 are not atomic: a new `on_permission` or an `execute_guarded` `operation.started` may arrive between step 2 and step 3, and the projector then rejects the task transition. Expected behaviour: nothing wrong is written and the user's next cancel or pause succeeds. Add a `task_flow` test when implementing (not counted in §7).
- Cancel or pause while the task is `preparing` before S01 exists (`launch_aborts` is only flipped while the session is `starting`): `prepare` must re-read the task state before it writes S01. Add a `task_flow` test when implementing.
- A user approval racing with a session close (S14 against S16/S12): §5A rule 7 re-reads and retries once; confirm in P4-3's adversarial tests.
- Relaunching the implementation session for T27 / T38 / verify repair when it is gone (after a restart or a reviewer-triggered close): reuse the `prepare` step 5.3 close step through one helper (`ensure_implementation_session`); confirm in `review_flow` and P8-4 `pr_ci_flow`.

## 8. Spec references and porting sources

- **P4-3 §5A** (single state table for cancel, shutdown, agent exit, protocol error, queued permissions and killed operations) — this packet only calls it.
- `docs/contracts/state-machines.md` lines 14–33 (actors, task states), 92–143 (T01–T47), 153–157 (cancel/interrupt with started operations; `pr_merge` exception), 160–180 (conditions).
- `docs/contracts/checkpoint-and-replay.md` lines 52–67 (recovery leaves tasks interrupted), Rules 8 (leaving a phase closes its operations).
- `docs/contracts/attention.md` (what the user sees in each wait state).
- `docs/contracts/schema/agentdock.schema.json` lines 104–120 (`TaskTrigger`, `InterruptionReason`), 200–203 (`SessionRole`), 516–517 (`SummarySource`, `SummaryPurpose`), 821–837 (`SessionCreatedPayload`).
- ADR-0002 lines 150–156: PRL-2 (fresh reviewer, brief contents, nonce-delimited single verdict block), PRL-3 (stop conditions as a pure function), PRL-7 (no verdict without `end_turn`).
- Issue #10 Workflow and Requirements; Issue #51 gates 2, 4, 6, 8.
- Porting sources (scenarios only): PR #29, branch `feat/durable-task-workflow`, SHA `c57b824ddcdc2355fbc10bded265db4b99cf9e80`, `apps/runtime/task-workflow.test.mjs` lines 132 (gates need passing evidence; no implicit merge), 164 (evidence from an earlier round never satisfies a later one), 285 (illegal transitions and forged actor confirmation rejected), 327 (task with open PR or running CI can still be cancelled), 370 (state and gates survive restart), 431 (interrupted/failed tasks resume only into an earlier phase and redo evidence), 454 (sending back from PR approval keeps the chain, a new review round replaces it). PR #25, branch `feat/acp-live-runtime`, SHA `7d41c9f1b34be8d979c89945ed61c6208a15a76d`, `docs/implementation/live-acp-runtime.md` (session lifecycle observed with real agents).
- **Deviation**: PR #29's 16-state machine is not ported; ADR-0003's 12 states are binding (ADR-0004, open question 2).

## 9. Dependencies

`rand` (0.8.x/0.9.x, MIT OR Apache-2.0) for the nonce, **needs audit** unless already in the tree (`getrandom` directly is an acceptable alternative).

## 10. Model tier

Strong model implements and reviews. This packet decides when agent output may change workflow state; a mistake lets agent text skip checks or review.

## 11. Common mistakes and pitfalls

- Letting the agent's "done" or "mergeable" text move the task: T13 and T28 come from the user; only the safe direction (T27 send back) is automatic.
- Reusing the implementation session (or `session/load`) for review: the reviewer must be fresh.
- Putting the implementer's transcript in the reviewer brief: it carries the implementer's assumptions (PRL-2).
- Treating `errored` checks as failures to repair: the agent cannot fix a missing toolchain.
- Leaving a phase without closing operations/approvals: the projector rejects the transition (`no_open_operations`); fix the order, do not weaken the projector.
- Ending a task (T29, T36, T39, T42, T45, T46 or any cancel/pause/fail) without `phase_exit`: the session stays `idle` and the agent process lives on (no `closed`, no outcome). Every task end goes through it, including the P8-4 ones.
- Writing T30 for any session that closes during `review`: only the task's current reviewer interrupts the review; likewise T14 / T09 only for the task's current coding session (an old reviewer or a superseded session closing writes nothing).
- Calling `phase_exit` while holding the task lock (after the reviewer turn, in a user command, in P4-5b's hook): the tokio mutex is not reentrant, so it deadlocks. Use `phase_exit_locked(&guard, ..)`.
- Launching a session while holding the task lock (repair relaunch, reviewer launch): a cancel during a slow launch then waits for it. Write the transition under the lock, launch after releasing it with `launch_aborts`, re-take the lock and re-read before using the new session.
- Letting the user move on while the reviewer still runs: its later verdict would be stale and the reviewer would outlive the review. Refuse with `ReviewerRunning`; a reviewer that ends after the task moved on is shut down without a verdict.
- Shutting the session down before the task transition, or killing the agent directly: the close then looks like an agent crash (S08/S12 → T14 `adapter_disconnected`) after the user cancelled. Always transition first, then `SessionRuntime::shutdown()`.
- Writing `adapter_disconnected` for every session close: a protocol error or oversized line is `session_unavailable` (`acp-capabilities.md` line 97).
- Writing `outcome_unknown{killed}` from `phase_exit`: `execute_guarded` is the only writer; `phase_exit` calls `abort_started_operations_for_task` and waits (a second writer is rejected by the projector and hides the real failure).
- Passing the wrong `outcome` to `shutdown`: the schema requires one on every `closed`/`failed` transition and §5A row H8 fixes it per task end (pause is `abandoned`, not `cancelled`).
- Asserting a fixed order of `S15` and `T21` in tests: they race (§5A); assert the partial order.
- Ignoring a session that closes while `awaiting_permission` after a cancelled turn: P4-3 writes S16/S23, the watcher still has to write T14 if the task is `running`.
- Resuming automatically after restart: recovery's `interrupted{host_crashed}` waits for the user in alpha.
- Forgetting the verifying checkpoint: P7-2 refuses to push ("untested commit").
- Using one global nonce: a reviewer could replay an old block it found on disk.
- Expecting a verdict after `builtin.reviewer_read_only` refused a reviewer's permission request that had no `reject_*` option: a policy `Deny` of such a request is a refusal too (P4-5 §5 step 3c: `cancelled{refusal: denied, policy_rule_id}` by `policy`, then `session/cancel`, 3d), so the reviewer's turn ends `cancelled`, step 2 (c) records `unparseable{turn_not_ended}`, and the refusal counts toward P4-5b's limit. Expected, not a bug; the user can rerun the review.
- Expecting a verdict after the user refused a reviewer's permission request that had no `reject_*` option: P4-5a's Reject button answers `cancelled` and sends `session/cancel` (P4-5 §5 steps 3c–3d), so the reviewer's turn ends `cancelled` and step 2 (c) records `unparseable{turn_not_ended}`. That is the expected result, not a bug; the user can rerun the review.
- Gating `TaskTestHooks` behind a Cargo feature: the `review_flow` / `task_flow` integration tests link the crate as an ordinary dependency, so `#[cfg(test)]` cannot reach them, and CI runs plain `cargo test --workspace` (`.github/workflows/rust.yml` 46, 69). A `[[test]] required-features = ["test-hooks"]` would make CI skip those tests silently; a self dev-dependency enabling the feature works but turns it on for every test build of the workspace and is easy to get wrong. Alpha therefore keeps the hooks `#[doc(hidden)] pub` with every field `None` by default (each point is a no-op in the product) and checks the callers instead: `rg -n "with_test_hooks" crates src-tauri` may hit only the definition and files under `crates/agentdock-orchestrator/tests/`; a hit in `src-tauri` or in another crate's `src/` is a blocking finding.

## 12. Reviewer checklist

- [ ] Is every `task.state_changed` produced through the single helper that calls `check_task_transition`?
- [ ] Can any agent output (text, tool call, permission request) cause T13, T28, T29 or anything in `pr`? It must not.
- [ ] Does `phase_exit` follow P4-3 §5A row H0 (abort started operations → cancel approvals → task transition → `shutdown(outcome)`), never write `outcome_unknown{killed}` itself, and pass the outcome of row H8?
- [ ] Does every task end (T10, T25, T29, T31, T36, T39, T42, T45, T46, cancel, pause) go through `phase_exit`, including the ones P8-4 writes, and is T30 from the watcher limited to role `review`?
- [ ] Is the interruption reason `adapter_disconnected` only for `ProcessExited` and `session_unavailable` for protocol errors, and is a user pause from `preparing` (T09) written by `orchestrator`?
- [ ] Is the reviewer fresh, role `review`, read-only by policy, and given only the allowed brief?
- [ ] Is `TrustGate::check_before_launch` called before every launch (implementation, repair, reviewer), and does a refusal pause the task instead of failing it?
- [ ] Is every ended reviewer turn recorded as `session.review_verdict_recorded`, and is an AI `mergeable` never shown or treated as an approval?
- [ ] Do T28 and T29 refuse unverified acceptance items unless the user acknowledged them, in the backend, and record the acknowledgement as `acceptance_ack`?
- [ ] Is P8-3b the only writer of a tripped reviewer's verdict, summary and shutdown (`error: denial_limit`), without parsing the output once a denial event exists?
- [ ] Does the reviewer turn run without the task lock, with the lock taken only after the turn ended (so the hook and pause / cancel are never blocked)?
- [ ] Do callers that hold the task lock call `phase_exit_locked` (never `phase_exit`), and does every launch (first, repair, reviewer) run without the lock and stay abortable through `launch_aborts`?
- [ ] Does a reviewer that exits or breaks the protocol mid-turn always end in T30 with no verdict, in both lock orders (step 2 decides by the session state: `disconnected` / `closed` / `failed` → nothing, including after `Err(Agent(..))` of a prompt error)?
- [ ] Are the review commands refused with `ReviewerRunning` while a reviewer runs, and does a reviewer that ends after the task left `review` (or after a newer reviewer started) get shut down without a verdict?
- [ ] Does the watcher write T14 / T09 / T30 only for the task's current coding session / current reviewer?
- [ ] If P4-5b merged before this PR: does this PR add `reviewer_denial_limit_through_hook` to `review_flow.rs` and the mock directive `REVIEWER-EDIT-REPEAT` (§6 "Through the real hook"), and does it pass within 15 s? (If P4-5b merges later, P4-5b owns it.)
- [ ] Was the §3 search re-run on the current main, and does `cargo clippy --workspace --all-targets -- -D warnings` pass?
- [ ] Is the acknowledgement compared with the current unverified ids inside the transaction that writes T28 / T29, and for T29 also before `phase_exit_locked` step 1, so a mismatch has no side effect?
- [ ] Does a task with no check runnable on this platform stay `verifying` (BLOCKED) instead of passing?
- [ ] Does `parse_verdict` require exactly one block with the current nonce and `end_turn`?
- [ ] Are `stop_reason` limits applied to both check failures and review rounds?
- [ ] Do the base and verifying checkpoints get written (P7-1 diff base, P7-2 tested commit)?
- [ ] Are the real-agent E2E tests listed with their last passing commit?
