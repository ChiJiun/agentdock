# P8-4: PR and CI phases (pr → ci, CI checks as `origin: ci` events, CI-failure repair, user acceptance, no merge)

> **繁中摘要**：接在 P8-3 之後。task 在 `pr` 時，UI 提供「推送」與「建立 PR」（都走 P7-2 與核准）；兩者都成功、且 GitHub 上 PR 的 head 等於 AgentDock 推送且測過的 commit 時，才以 integration 身分寫 T34 進入 `ci`。在 `ci` 期間定時用 P7-3 讀 CI，每個 CI check 寫成 `check.started/finished{origin: ci}`；CI 失敗就送回 agent 修（同一套次數上限），CI 全部通過時只顯示，由使用者按「接受」寫 T39 完成。PR head 在外部被改動時停止並請使用者決定。alpha 不做 merge。沒有任何 CI check 的 repo 依契約無法走完 PR 流程，列為待擁有者討論。模型等級：強模型實作＋強模型審查。

Issues: #10, #15 | Gate (#51): G5 (PR after human confirmation; merge stays authorized-only), G6 (real CI evidence, not agent claims), G8 | Model tier: **strong model implements, strong model reviews**

### Relationship to PR #145 (added 2026-12-08)

> **繁中摘要**：PR #145（main `30ea8a1`）已經完成本包的「純邏輯」部分：PR 發布條件（`publish_gate` 自由函式、`PublishBlocker` 8 種）、CI 快照比對（`diff_ci_checks`）、輪詢退避、CI 狀態與「每個 head 只送回一次」、事件批次規劃（`event_append.rs`，但 `src/` 裡沒有任何 `EventAppendSink` 實作）與 PR／CI 畫面的投影（`projection.rs`），並有 13 個 `ci_phase` 單元測試與 13 個 `pr_ci_flow` 整合測試（純規劃層）。**還沒做的**：真正寫入 store、`CiWatcher` 背景輪詢迴圈、`TaskService` 上的 async 方法（`publish_gate`、`accept_ci`、`ci_send_back`、`fail_pr`）、Tauri 指令 `commands/ci.rs`、`PrPhasePanel`，以及需要 store／session 的測試。本包接著做這些，**不重寫** #145 的判斷邏輯；store 層的測試放進新檔 `tests/pr_ci_store_flow.rs`，避免和既有測試名稱衝突。#145 的 `TaskService`／`PhaseExit` 會在 P8-3a 第 0 步改名為 `PhasePlanner`／`PlannedExit`。

| Item of this packet | On main `30ea8a1` (#145) | Still to do here |
| --- | --- | --- |
| `PublishBlocker`, the gate rules (§1 T34 conditions) | `tasks/pr_phase.rs` 13–22 (`PublishBlocker`, 8 variants), 37 (`pub fn publish_gate(&PublishEvidence)`), 83 (`read_pr_for_publish`) | done (second PR): `TaskService::publish_gate(&TaskId)` in `tasks/pr_phase.rs`. `PublishService::publish_evidence` reads the store (`PublishBasis`: the round's latest applied push, the latest recorded PR of any round, every open operation) and then that PR on GitHub, without the task lock; the free function decides; T34 is written through P8-3's transition helper (actor `integration`) in a transaction that reads the basis again and writes nothing when it changed meanwhile. The free function no longer adds `NoPr` to `GitHubUnavailable`: a recorded PR that cannot be read is not a missing one. `TaskService::publish_blockers` returns what the last gate of the current PR round found (`None`: not evaluated, also after a restart) while the task is in `pr`: of two gates at once the one that ends last keeps its blockers, although the other may already have written T34. Its callers are done (seventh PR): `task_pr_check`, and `task_push`, `task_create_pr` and an `operation_reconcile` that found `applied` (`enter_ci_if_published` in `src-tauri/src/commands/publish.rs`; an error there is logged and never reported as a failure of the step that already succeeded) |
| `CiStatus`, `KnownCheck`, `CiEventPlan`, `diff_ci_checks`, `next_poll_delay`, `CI_POLL`, `CI_POLL_MAX` | `tasks/ci_phase.rs` (`diff_ci_checks` 224, `CiFlowState` 70, `read_ci_snapshot` 261; `CiEventPlan::Finish` carries a `CheckFinishState`) | use them as they are. Since the first PR of this packet the key of a check is also its recorded `name` (`workflow / name`, or the name alone; at most 256 characters, the schema limit), rows with the same key count as one check with the worst bucket, and `CiFlowState::set_known` gives the state what the store recorded (`known_ci_checks`), before every snapshot since the fifth PR. Since the fourth PR a snapshot goes through `redacted_snapshot` before any of it is compared, recorded or shown: each row is reduced to its redacted label (cut to 256 characters without cutting a marker; a blank name becomes `(unnamed)`), so the key stays the name the store holds; a link that contained a secret is dropped |
| Repair once per head, repair limit, accept refusal, phase-exit plans | `tasks/phase_plan.rs` (#145's `tasks/phase_exit.rs`, renamed by P8-3a step 0; `PhasePlanner`, `PlannedExit`), `tasks/pr_ci_flow.rs` (`PrCiFlow`: `publish`, `observe_ci`, `accept`, `fail_operation`) | drive them from real events: the repair history comes from events (P8-3 "Relationship to PR #145"), not from the planner's memory. `PrCiFlow::observe_ci` (`pr_ci_flow.rs:97`) is used for the CI snapshot diff and the check plans only; **the repair / stop decision it returns is not used** (it is computed from the planner's in-memory history). On `Failure` `TaskService` (orchestrator; §5 step 3) builds `Vec<Round>` from the task's events (P8-3a) and calls `stop_reason` itself → T38 or T42 |
| Phase view and actions for the UI | `tasks/projection.rs`: `PhaseInputs` (32), `PrCiPhaseView` (48), `PhaseActions` (81), `project_phase` (117), `accept_refusal` (162), `accept_event` (174) | backend done (sixth PR): `TaskService::pr_status` (`tasks/ci_view.rs`) returns `PrCiStatusView`: `project_phase(..)` flattened, plus `pull_request`, `pushed_sha`, `open_operations`, `can_give_up` and `ci_watch` (mirrored by `src/ipc/ci.ts`), from the store and memory only, in every task state. While an approval is open the phase stays the one the task returns to (`PhaseInputs::return_state`) and `task_state` is `awaiting_approval`. The live CI status counts only when the watch belongs to the current stay in `ci`. `PrPhasePanel` shows buttons from `PhaseActions` only; `accept_ci` decides with `accept_refusal` too (§5 step 4), so the UI and the backend refuse for the same reason. `accept` is available only when the recorded checks **and** the live status are green: a failed run of this stay in `ci` keeps blocking after a green rerun (`ActionReason::EarlierFailure`), as `ci_checks_passed` does |
| Event writing | `tasks/event_append.rs`: batches (`batch_for_*`), `trait EventAppendSink` (line 119), `execute_batch`; no implementation of the trait in `src/` | done (first PR): `StoreSink` in `crates/agentdock-orchestrator/src/tasks/store_sink.rs`, one `Store::transact` that appends the batch only while the task is in the same stay in `ci` (`entered_ci_seq`); it takes `check.*` of its own task and nothing else. Its caller (actor `integration`) is the CI watch (fourth PR). The sink does **not** deduplicate: only one poll of a task may run at a time, which the lock of `CiWatch::flow` guarantees (held from the read of GitHub until the append is done). T34 is written by `publish_gate` (second PR) through the transition helper, never through the sink. **`execute_batch` with `StoreSink` is used only for `check.*`**; T39, T42 and T36 end the task and always go through P8-3's `phase_exit` (which also closes sessions), never through `execute_batch` or a bare transition (§11) |
| Two dead ends before `pr` / `ci` | none | done (third PR). T28: `review_proceed_to_pr` refuses a commit this task already pushed in any round (`TaskError::CommitAlreadyPushed`): `push` would answer `AlreadyDone`, so T34 would stay out of reach (README, "`pr_published_this_round` vs Rule 5"). T44: `resume` into `pr` or `ci` refuses while an operation is `recorded`, `started` or `outcome_unknown` (`TaskError::OperationUnreconciled`): T07 / T08 would be refused after the relaunch and the task would end `failed`, where T47 is refused for the same reason. The task stays `interrupted`; `operation_reconcile` works there, then `task_resume` |
| `CiWatcher`, async `accept_ci`, `ci_send_back`, `fail_pr` | none | the watcher is done (fourth PR): `CiWatch` in `tasks/ci_watcher.rs`, one per stay in `ci` (`entered_ci_seq`). `tick` starts and ends the watches (`sync_ci_watches`), so T34, T08 and a restart need no call of their own. A poll reads the PR recorded in the store for the SHA of this round's push (`PublishService::read_ci`), without the task lock, and writes `check.*` only. `TaskService::pr_check` is "check again" (`pr`: the publish gate; `ci`: read now, also after a changed head stopped the watch); `TaskService::ci_watch` returns the live status. The automatic T38 / T42 and `ci_send_back` are done (fifth PR, `tasks/ci_exits.rs`): `CiPoll::send_back` only says when to look (every check has ended and one failed); the transaction that writes T38 compares the stay, waits when a check of the stay is recorded as running, and reads the failed checks from the store. An unsent T38 prompt is resent like a T27. Leaving `ci` by T38 or by a phase exit first ends the checks still `running` as `cancelled` (orchestrator, same transaction): nobody would read them again, and one left running hides the later decision from the inbox. A watch whose loop panicked gets a new loop from the next `tick`. `accept_ci` and `fail_pr` are done (sixth PR, also in `tasks/ci_exits.rs`; §5 steps 4, 4b), and their commands in `commands/ci.rs` (seventh PR) |
| `src-tauri/src/commands/ci.rs`, `PrPhasePanel` | none | the commands are done (seventh PR), with `tests/fixtures/ipc/pr_status_view.json` as the fixture of every IPC value; the panel is mounted by P8-4 UI PR 2 (`ui-mount-map.md`) |
| Tests | `ci_phase` unit tests: 13 (§6's seven plus `finished_terminal_check_is_not_restarted`, `repeated_success_snapshot_yields_no_duplicate_plans`, `no_checks_is_not_acceptable`, `head_changed_stops_without_plans`, `failure_repairs_once_per_head`, `gh_outage_backs_off`); `tests/pr_ci_flow.rs`: 13 planner-level tests (some share names with §6, e.g. `ci_failure_sends_back_once_per_head`, `head_changed_outside_stops_polling`, `no_checks_cannot_complete`) | §6's store-level table goes into the new `tests/pr_ci_store_flow.rs`; the existing 13 + 13 stay and must keep passing |

## 1. Goal and non-goals

Goals:

- **`pr` phase UI flow**: "Push" (P7-2a `push`) then "Create PR" (P7-2b `create_pr`, title/body edited by the user; the body may be prefilled from the objective and the review summary, never sent without the approval card).
- **T34 `pr_published`** (actor `integration`): only when, in this PR round, a `git_push` succeeded (or reconciled applied), a PR exists (`pr_create` succeeded in any round), no operation is unreconciled, **and** a live read of the PR (P7-3 `pr_head`) shows `state = open`, not draft, `head_sha == expected_sha` of that push, and the PR belongs to the task repository (PRL-1; PR #29 test line 470). Otherwise stay in `pr` and show why.
- **CI polling in `ci`**: every 30 s (backoff to 5 min after consecutive `GhError`s), `ci_for_pr(repo, number, expected_head)`.
  - Each CI check (keyed by `workflow + name`) gets `check.started{origin: ci, name: "workflow / name", external_url}` when first seen and `check.finished{state}` when its bucket becomes terminal: `pass` → `passed`, `fail` → `failed`, `cancel` → `cancelled`. `skipping` checks are not recorded (they are neither evidence nor failure), except that a check already recorded as running ends as `cancelled`: the contract has no state for "skipped", `passed` would be evidence GitHub never gave, and without an end the check would stay `running` for good. A check recorded as running that GitHub no longer lists ends the same way, once something is listed and nothing listed is pending: the store would refuse T39 for good while GitHub says success. `cancelled` blocks T39 for the rest of this stay in `ci` (`ci_checks_passed` counts every run) but is not a failure for the repair; pausing and resuming starts a new stay, in which the skipped check is not recorded. Actor `integration`. A re-run on GitHub after a finished result starts a new `check_id`. So does a `fail` of a check whose latest run ended otherwise, although no poll saw it pending (a commit status such as `codecov/patch` goes straight from pass to fail; of two rows with one label the first can be cancelled while the second still runs): `check.started` and `check.finished{failed}` in one batch. Any other change between two results is not recorded.
  - `HeadChanged` → stop polling, record nothing, show "The PR head changed outside AgentDock (expected X, found Y)"; the user may send the task back (T38) or cancel.
  - Verdict `Failure` → repair round (`Round{phase: Ci, failing: failed check names}` with P8-3's `stop_reason`) → T38 `ci_failed` (orchestrator) → `running` with a repair prompt containing failed check names and links; or T42 `repair_limit_reached` → `failed`, written through P8-3 `phase_exit(Fail)` (P4-3 §5A row H0), so the live sessions are closed with outcome `failed` (row H8).
  - Verdict `Success` → no transition; attention shows `phase_decision_pending`; the user clicks "Accept" → T39 `ci_passed_accepted` (actor `user`; guard `ci_checks_passed`, `no_unreconciled_operations`), written through P8-3 `phase_exit(Complete)` (§5A row H0), so the live sessions are closed with outcome `succeeded` (row H8).
  - Verdict `NoChecks` → no transition; show "No CI checks were reported for this PR. The contract needs CI evidence to complete through the PR path" (owner decision pending, README).
- **T36 `operation_failed`** (`pr` → `failed`, actor `orchestrator`): never automatic (a failed push or PR creation can be retried). Only the user's "Give up" button in `pr`, offered when the most recent `git_push` or `pr_create` operation of this PR round ended `failed`, writes it through `TaskService::fail_pr` → P8-3 `phase_exit(Fail(Failure{code: "operation_failed", message}))`; the live sessions are closed with outcome `failed`. `fail_pr` itself refuses (nothing written, nothing aborted) while any operation of the task is `started` or `outcome_unknown`: the user reconciles it first. P7-2 does not write T36.
- After T38 the next round needs a new push (and the existing PR is reused by P7-2b's lookup), per `pr_published_this_round`.
- On restart: `check.finished{outcome_unknown}` for running CI checks is written by recovery (P2-6); after resume into `ci` (T08) polling starts again and records fresh checks.

Non-goals: merge (`pr_merge`) — not in alpha; the UI shows "Merge on GitHub yourself" with the PR link; branch deletion and worktree removal after completion (#37); PR comments; required-check configuration of the repository (GitHub ruleset #55 is the remote protection); CI log download.

## 2. Prerequisites and parallel work

- Prerequisites: P8-3a (task phases, `stop_reason`), P7-2a/b, P7-3, P6-1b (check event writing helpers), P6-2 (Checks tab shows `origin: ci` rows).
- Parallel: P8-3b, P8-6a, P9-2a, P4-5b (wave 12). P8-2 moved to wave 13 (after P8-6a) and is no longer parallel; P9-1's workflow can land earlier (README waves).

## 3. Files

New:

- `crates/agentdock-orchestrator/src/tasks/ci_watcher.rs` (`CiWatch`: the polling loop around #145's `ci_phase` functions; T38/T42 decisions handed to `TaskService`)
- `crates/agentdock-orchestrator/src/tasks/ci_view.rs` (`PrCiStatusView`)
- `crates/agentdock-orchestrator/src/tasks/store_sink.rs` (`EventAppendSink` over `Store::transact`)
- `crates/agentdock-orchestrator/tests/pr_ci_store_flow.rs` (§6's store-level table)
- `src-tauri/src/commands/ci.rs` (`task_pr_status`, `task_pr_check`, `task_accept_ci`, `task_ci_send_back`, `task_fail_pr`)
- `src-tauri/tests/fixtures/ipc/pr_status_view.json`, `src/ipc/ci.ts`, `src/ipc/ci.test.ts`
- `src/components/PrPhasePanel.tsx`, `src/components/PrPhasePanel.test.tsx`

Modified (on main since #145, see "Relationship to PR #145"; logic reused, not rewritten): `crates/agentdock-orchestrator/src/tasks/pr_phase.rs` (only if the async gate needs a helper there), `crates/agentdock-orchestrator/src/tasks/ci_phase.rs` (only if the watcher needs a helper there), `crates/agentdock-orchestrator/tests/pr_ci_flow.rs` (unchanged unless P8-3a step 0's rename touched it).

Modified: `crates/agentdock-orchestrator/src/tasks/mod.rs` (on main since #145; P8-3a, a prerequisite, adds `TaskService`; here: start/stop the watcher on entering/leaving `ci`, the async methods of §4), `crates/agentdock-orchestrator/src/checks.rs` (created by P6-1b; shared `append_check_started/finished` helpers accepting `origin` and actor), `src-tauri/src/commands.rs` (module root on main), `src-tauri/src/commands/publish.rs` (the gate after a publish step), `src-tauri/src/lib.rs`, `src-tauri/build.rs`, `src-tauri/capabilities/default.json`, `src-tauri/tests/command_registration.rs`, `src/App.tsx`, `src/i18n/messages.ts`.

Crate deps used: agentdock-orchestrator: agentdock-core, agentdock-integrations, agentdock-store, serde, thiserror, tokio; src-tauri: agentdock-orchestrator, serde, tauri

## 4. Public types and signatures

Since #145 (`30ea8a1`) `PublishBlocker`, `CiStatus`, `KnownCheck`, `CiEventPlan`, `diff_ci_checks`, `CI_POLL` and `CI_POLL_MAX` exist in `tasks/pr_phase.rs` / `tasks/ci_phase.rs`; where they differ from the block below (8 blocker variants, `CiEventPlan::Finish` with `CheckFinishState`, the free function `publish_gate(&PublishEvidence) -> Result<(), Vec<PublishBlocker>>`), **main wins** and this block is the intent. What this packet adds are the `TaskService` methods (the async `publish_gate(&TaskId)` wraps the free function) and `CiWatcher` (in the new `tasks/ci_watcher.rs`, not `ci_phase.rs`).

```rust
// crates/agentdock-orchestrator/src/tasks/pr_phase.rs
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PublishBlocker {
    NotPushedThisRound, NoPr, UnreconciledOperation { operation_id: String },
    PrNotOpen, PrIsDraft, PrHeadMismatch { expected: String, found: String }, PrOtherRepository,
    GitHubUnavailable,
}
impl TaskService {
    /// Called after create_pr succeeds and by the "Check again" button. Writes T34 or returns the blockers.
    pub async fn publish_gate(&self, task: &TaskId) -> Result<Result<(), Vec<PublishBlocker>>, TaskError>;
}

// crates/agentdock-orchestrator/src/tasks/ci_phase.rs
pub const CI_POLL: std::time::Duration = std::time::Duration::from_secs(30);
pub const CI_POLL_MAX: std::time::Duration = std::time::Duration::from_secs(300);

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CiStatus {
    Pending, Success, Failure { failed: Vec<String> }, NoChecks,
    HeadChanged { expected: String, found: String }, Unavailable { consecutive_failures: u32 },
}

/// None: no watch; Starting: not read yet; Stopped: the PR head changed outside AgentDock.
pub enum CiWatchState { None, Starting, Polling, Stopped }
/// Pure: given previous known checks and a snapshot, which check events to write.
pub fn diff_ci_checks(known: &std::collections::BTreeMap<String, KnownCheck>,
    snapshot: &agentdock_integrations::github::read::CiSnapshot) -> Vec<CiEventPlan>;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownCheck { pub check_id: CheckId, pub finished: bool }
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CiEventPlan { Start { key: String, name: String, url: Option<String> }, Finish { key: String, state: CheckState } }

impl TaskService {
    pub async fn pr_check(&self, task: &TaskId) -> Result<(), TaskError>;             // "check again" in `pr` and `ci`
    pub fn ci_watch(&self, task: &TaskId) -> (CiWatchState, Option<CiStatus>);
    pub async fn accept_ci(&self, task: &TaskId) -> Result<(), TaskError>;            // T39 user
    pub async fn ci_send_back(&self, task: &TaskId, note: &str) -> Result<(), TaskError>; // T38 orchestrator on user command
    pub async fn fail_pr(&self, task: &TaskId) -> Result<(), TaskError>;              // T36 via P8-3 phase_exit(Fail); user "Give up"
    pub async fn pr_status(&self, task: &TaskId) -> Result<PrCiStatusView, TaskError>; // never reads GitHub
}

// src-tauri/src/commands/ci.rs (the views, values and errors: tests/fixtures/ipc/pr_status_view.json)
/// The task commands' codes; `reason` only with `ci_not_accepted`.
pub struct CiIpcError { pub code: String, pub message: String, pub reason: Option<ActionReason> }
pub async fn task_pr_status(task_id: String) -> Result<PrCiStatusView, CiIpcError>;
pub async fn task_pr_check(task_id: String) -> Result<PrCiStatusView, CiIpcError>; // pr_check, then pr_status
pub async fn task_accept_ci(task_id: String) -> Result<(), CiIpcError>;
pub async fn task_ci_send_back(task_id: String, note: String) -> Result<(), CiIpcError>;
pub async fn task_fail_pr(task_id: String) -> Result<(), CiIpcError>; // also without the project's services
```

## 5. Implementation steps

1. Write the §6 tests (fake `gh` from P7-3 with scripted `pulls/{n}` and `pr checks` responses; bare local origin for pushes).
2. `publish_gate`:
   1. From projections: latest T28 seq = round start; a `git_push` after it that `succeeded`/`reconciled_applied` (take the last one's `expected_sha`); a `pr_create` `succeeded` in any round (take `pr_number`, `url`); no `recorded`/`started`/`outcome_unknown` operation.
   2. `GitHubRepo` of `origin`; the PR URL's owner/name must equal it (case-insensitive) → else `PrOtherRepository`.
   3. `pr_head(number)` → state, draft, head SHA checks.
   4. All good → T34 (actor `integration`, trigger `pr_published`) via the P8-3 transition helper; the next `tick` starts the CI watch.
3. The CI watch (`CiWatch`) runs in a task of its own, started by `tick` and ended by the first `tick` after the stay in `ci` is over (pause/cancel/T38/T39); a poll still running then is refused by the store. A poll:
   1. `ci_for_pr(.., expected_head)`; `HeadChanged` → stop and expose the status (`found` from one more read of the PR; when that read shows the expected head again the poll counts as `Unavailable`); `GhError` → increment failures, back off (×2 up to `CI_POLL_MAX`), status `Unavailable`.
   2. `diff_ci_checks` → append events in one transaction (actor `integration`); a check whose bucket went back to pending after finishing (GitHub re-run) → `Start` with a new id; one that failed after another result → `Start` and `Finish{failed}` with a new id.
   3. Verdict → status as in §1. On `Failure`, compute the round, then return the decision to `TaskService`, which executes it outside the watcher's own task (so `phase_exit` can stop and join the watcher without joining itself): T42 (`phase_exit(Fail(Failure{code: "repair_limit", message}))`) or T38 + repair prompt (P8-3 prompt helper; if the implementation session is gone, relaunch it as in P8-3 step 5.3: close every old session that is not `closed` / `failed` first, then launch with `supersedes_session_id`) — only once per head: T38 ends the stay in `ci`, and the next one needs a new push. The failed checks are those recorded in the store for this stay; only `cancelled` ones do not send the task back by themselves. While a check of the stay is recorded as running (it was started again after the poll) nothing is decided: a later poll does. A `Failure` without a recorded failed check is logged.
4. `accept_ci`: first one read of CI, now (`poll_ci`, without the task lock). Anything but `Success` → `Err(TaskError::CiNotAccepted { reason })`, also when GitHub cannot be read. The store alone is not enough: it does not have what changed since the last poll, and a check that went from passed to cancelled records no event, so it still says passed. Then, under the task lock and in one transaction, the same stay in `ci`, no unreconciled operation (`OperationUnreconciled`) and `accept_refusal` over the recorded checks (`EarlierFailure` after a rerun: pausing and resuming starts a new stay). A refusal cancels and closes nothing and leaves the watch running; the read itself is an ordinary poll, which records checks and sends a failed CI back (T38). Then `phase_exit(Complete)` = §5A row H0 with T39 as the task transition (by `user`; the projector checks `ci_checks_passed`), then `shutdown(Succeeded)` of every live session of the task; task `completed`. The UI then shows the PR link and "Merge on GitHub yourself; AgentDock alpha does not merge".
4b. `fail_pr`, checked **before** `phase_exit` so that a refusal writes nothing and aborts nothing: the task is in `pr`; **no operation of the task is `recorded`, `started` or `outcome_unknown`**, otherwise `Err(TaskError::OperationUnreconciled)` (in `failed` the user could not reconcile it from the panel, and T47 would be refused); and the most recent `git_push` or `pr_create` operation of this PR round (recorded after `pr_round_start_seq`) ended `failed`, otherwise `Transition`. `can_give_up` of the view is the same function (`may_give_up`). Then `phase_exit(Fail(Failure{code: "operation_failed", message}))` with a fixed message (T36, actor orchestrator): after the check above H0 step 1 has nothing to abort, and `no_open_operations` holds after H0 step 2.
5. `PrPhasePanel` (props `{ taskId, onChanged }`: the selected task, mounted by P8-5c since 2026-12-10; it loads `task_pr_status(taskId)` itself and refetches on `useStoreChanges().version`; `onChanged` → refetch `tasks_list`): push button (disabled with reasons from P7-2 errors), create-PR form (title/body, base, draft; then the complete title and body returned by `taskPrPreview` as plain text, invisible characters made visible, and only from that view the button that calls `taskCreatePr` with this preview; an edit, or `pr_preview_changed`, needs a new preview), errors as `publish.error.<code>` + `publish.fix.<code>` with the `data` fields (P7-2b-3, `src/ipc/publish.ts`), "Check result" (`operationReconcile`) for an `outcome_unknown` push or PR creation, with the returned `evidence` as plain text when the finding is `undeterminable` (contract Rule 7; afterwards a new attempt is possible, for a PR creation only into the same base, so say that the user decides); on `pr_base_locked` (P7-2 §5 step 2.11; `taskPrPreview` already answers it) show `data.base` as plain text and put it back into the base field: another base is chosen on GitHub after the PR exists, a returned PR whose `state` is `closed` / `merged` / absent shown as such, blockers list from `publish_gate`, CI status (pending/success/failure/no checks/head changed/unavailable), "Accept" (enabled only on `Success`), "Send back", "Give up" (only in `pr` after a failed push or PR creation). All text as text nodes.

## 6. Tests to write first

`ci_phase.rs` unit tests (`diff_ci_checks`, pure):

| Test | Expected |
| --- | --- |
| `new_pending_check_starts` | unknown key, bucket pending → `Start` only |
| `new_finished_check_starts_and_finishes` | unknown key, bucket pass → `Start` then `Finish{passed}` |
| `known_running_check_finishes` | known unfinished, bucket fail → `Finish{failed}` |
| `skipping_not_recorded` | bucket skipping → no plan |
| `a_running_check_that_is_skipped_ends_but_never_as_passed` | known unfinished, bucket skipping → `Finish{cancelled}`; known finished → no plan |
| `rerun_after_finish_starts_new` | known finished, bucket pending → `Start` (new id later) |
| `a_failure_after_another_result_is_a_new_run` | known finished but not failed, bucket fail → `Start`, `Finish{failed}`; known failed → no plan |
| `a_running_check_that_is_no_longer_listed_ends_once_nothing_is_pending` | known unfinished, not in the snapshot → `Finish{cancelled}`; not while a row is pending or nothing is listed |
| `cancel_maps_to_cancelled` | bucket cancel → `Finish{cancelled}` |
| `same_name_different_workflow_distinct` | two checks named `build` in different workflows → two keys |

(All but the skipped running check, the late failure and the check that is no longer listed are on main since #145, together with six more; see "Relationship to PR #145".)

`crates/agentdock-orchestrator/tests/pr_ci_store_flow.rs` (new; the planner-level `tests/pr_ci_flow.rs` of #145 stays as it is; task driven to `pr` via P8-3 helpers, approvals resolved by a simulated user):

| Test | Expected |
| --- | --- |
| `gate_blocks_without_push` | `publish_gate` → `[NotPushedThisRound, NoPr]`, no T34 |
| `gate_blocks_head_mismatch` | fake PR head ≠ pushed SHA → `PrHeadMismatch`, no T34 |
| `gate_blocks_draft_and_closed` | draft → `PrIsDraft`; closed → `PrNotOpen` |
| `gate_blocks_other_repository` | PR URL of another repo → `PrOtherRepository` |
| `gate_passes_writes_t34_as_integration` | all good → `task.state_changed pr→ci`, actor `integration`, trigger `pr_published` |
| `ci_checks_recorded_as_ci_origin` | snapshot pending → `check.started{origin: ci, external_url}`; next poll pass → `check.finished{passed}`; actor `integration` |
| `agent_cannot_accept_ci` | T39 by `adapter`, `policy` or `orchestrator` with green checks recorded → refused by the store; by `user` → `completed` |
| `ci_failure_sends_back_once_per_head` | fail → T38, repair prompt contains failed check names and links; another poll with the same head does not send back twice |
| `ci_repair_limit` | failures repeated → T42 `failed`, then the implementation session `idle→closed` with `outcome: failed` (actor orchestrator); no process left |
| `ci_success_waits_for_user_then_accept_closes_the_session` | all pass → state stays `ci`; `accept_ci` → T39 (`user`) → `completed`, then the implementation session `idle→closed (session_closed, outcome: succeeded)`; no watch and no process left (§5A rows H0, H8) |
| `accept_reads_github_again`, `accept_sees_a_failure_that_the_store_does_not_have`, `accept_of_a_failed_ci_sends_the_task_back`, `accept_needs_the_pushed_head_and_a_readable_github` | the last poll was green, GitHub now says something else → `CiNotAccepted` with that reason, no T39 |
| `accept_after_a_rerun_is_refused_then_pause_and_resume_allow_it`, `accept_with_an_unknown_operation_leaves_the_session_alone` | `EarlierFailure`; `OperationUnreconciled`: no event, the session stays open; accepted afterwards |
| `give_up_after_failed_push_writes_t36` | a `git_push` that ended `failed` → `fail_pr` → `T36 pr→failed` (orchestrator, `operation_failed`), session closed with `outcome: failed`; Retry works |
| `give_up_needs_a_failed_latest_publish` | no operation, or the latest push or PR creation succeeded, or the task is in `ci` → `Transition`, no event, `can_give_up` false |
| `give_up_waits_for_an_unknown_operation`, `give_up_does_not_touch_a_running_push` | an `outcome_unknown` or `started` operation → `Err(TaskError::OperationUnreconciled)` from `fail_pr` itself: no event written, the running push ends as if nothing happened |
| `status_keeps_the_phase_while_an_approval_is_open`, `status_after_restart_names_the_pull_request_and_open_operations`, `status_does_not_show_the_watch_of_an_earlier_stay` | `pr_status`: the phase of the return state, every action `wrong_state`; the recorded PR and the unknown operation after a crash; nothing of an old watch |
| `a_late_gate_leaves_no_blockers_in_ci` | two gates at once, the late one found a draft → no blockers in `ci` |
| `gate_passes_with_reconciled_operations`, `gate_names_an_operation_lost_while_it_read` | a push and a PR creation reconciled applied (URL from the evidence) → T34; an operation lost during the read → `UnreconciledOperation`, no T34 |
| `new_round_needs_new_push` | after T38 → … → back in `pr`: `publish_gate` without a new push → `NotPushedThisRound` |
| `resume_into_pr_with_an_unknown_operation_is_refused`, `resume_into_ci_with_an_unknown_operation_is_refused` | `resume` → `OperationUnreconciled`, no event, still `interrupted` (also for the service of the next start) |
| `resume_after_reconcile_works` | the same task after `operation.reconciled` → T44, T07, the same PR round |
| `resume_into_running_is_not_blocked` | an unknown operation and `phase: running` → T44, T04 |
| `proceeding_with_a_pushed_commit_is_refused`, `proceeding_with_a_new_commit_is_allowed`, `a_failed_push_does_not_block_proceeding` (in `tests/review_flow.rs`, next to the other tests of T28) | the pushed commit → `CommitAlreadyPushed`, no event, still `review`; a new commit, or a commit whose push failed → T28 |
| `a_passed_check_that_fails_later_sends_back`, `a_failure_after_a_cancelled_row_of_the_same_label_sends_back` | passed → failed without a pending, and `[cancel, pending]` → `[cancel, fail]` of one label → one new failed run, T38 |
| `a_running_check_that_github_no_longer_lists_ends` | ends as `cancelled`; `EarlierFailure` instead of `CiPending`, accepted after pause and resume |
| `accept_of_an_earlier_stay_is_refused` | the task was paused and resumed while `accept_ci` read GitHub → `Transition`, no T39 |
| `give_up_ignores_a_failure_of_an_earlier_round`, `status_links_the_checks_of_this_stay` | only the operations of this PR round, only the links of this stay in `ci` |
| `head_changed_outside_stops_polling` | fake PR head changes mid-read → status `HeadChanged`, no check events for that poll, watcher stopped |
| `no_checks_cannot_complete` | `NoChecks` → `accept_ci` returns `CiNotAccepted { reason: no_checks }`; the watcher is still running afterwards |
| `gh_outage_backs_off` | consecutive `GhError`s → `Unavailable{n}`; the polls are 2, 4 and 8 intervals apart; "check again" does not wait |
| `one_watch_per_stay_in_ci`, `resume_into_ci_starts_a_fresh_watch` | many ticks → one poll; a new stay → a new watch, and the failed check of the stay before does not block accepting |
| `pause_during_a_ci_read_writes_nothing`, `refused_append_is_tried_again` | the pause does not wait for GitHub, and the late answer is refused; an approval open in `ci` refuses the events, which are written once it is resolved |
| `two_polls_at_once_record_one_set` | two "check again" at once → the second reads after the first has recorded; one `check.started` |
| `secrets_in_check_names_and_links_are_not_stored` | tokens and the adapter's known secrets in a workflow, name or link → markers in the events, no link; a watch rebuilt from the store records nothing twice |
| `restart_in_ci_marks_unknown_then_repolls` | crash with a running CI check → recovery `outcome_unknown`; resume (T44 → T08) → new `check.started` for the same key with a new id |
| `ci_round_history_from_real_events` | acceptance for the T38 part of `round_history`: failed CI checks recorded through the real CI path (`check.started{origin: ci}` / `check.finished{failed}`, then T38) → `round_history` has a `Ci` round whose `failing` is those check names, and a second identical failure makes `stop_reason` return `SameFailureTwice` (one test with `ci_repair_limit`, whose T42 message names the check read from the events); P8-3a only tests the pure scan of T38 events, which would pass vacuously |
| `repair_count_survives_restart` | two failed rounds recorded (one verifying failure in `verifying` and one CI failure), then the store is reopened and a new `TaskService` / `CiWatcher` built: the next CI failure counts as round 3 (rounds from `verifying` and `review` included), so with `max_repair_rounds: 2` it writes T42 (more than 2 rounds), not T38 |
| `a_check_running_at_a_pause_does_not_hide_the_next_green_ci` | a check pending at a pause ends as `cancelled` with the pause; after the resume and a green CI `derive_attention` asks for the decision |
| `a_failure_of_an_earlier_stay_does_not_send_back` | a poll that began in the stay before and has nothing new to write does not send the new stay back |
| `undelivered_ci_failure_is_sent_on_resume`, `undelivered_ci_note_survives_a_retry`, `an_undelivered_round_is_not_the_same_failure_twice` | a T38 whose prompt was never sent is handed over once by the next session, and is no repeat |
| `ci_send_back_stores_the_note_with_t38`, `ci_send_back_ignores_the_repair_limit`, `user_and_watcher_send_back_at_once_write_one_t38` | the user's send-back |
| `stale_ci_from_previous_round_ignored` | checks finished before the latest entry into `ci` do not count for `ci_checks_passed` (port of PR #29 line 164) |

`src-tauri` (seventh PR; the commands against the fake `gh`, in `commands/publish.rs` and `commands/ci.rs`):

| Test | Expected |
| --- | --- |
| `pr_status_view_matches_fixture`, `ci_errors_keep_the_task_codes`; `fixture_matches_every_view_value_and_error` (`ci.test.ts`) | every view, blocker, status, watch state, actor, reason and error shape is the same in Rust, the fixture and TS |
| `every_command_is_registered` | the five commands in `build.rs`, the capability and `generate_handler!` |
| `create_pr_moves_the_task_to_ci`, `a_push_moves_the_task_to_ci_when_its_pull_request_exists`, `commands_refuse_other_states_and_other_tasks` | T34 after a PR creation, a push, and a reconciliation that found `applied` |
| `gate_error_does_not_fail_create_pr` | `origin` changes while `gh pr create` runs → the gate fails, the command still returns the PR, the task stays in `pr` |
| `check_again_builds_the_project_services` | `task_pr_check` in `pr` and in `ci` when the project's services were not built yet |
| `check_again_moves_on_and_only_green_ci_is_accepted`, `send_back_needs_a_note_and_leaves_ci`, `giving_up_needs_a_failed_publish_but_no_project_services` | each command reaches its `TaskService` method, with its refusal codes |

`src/components/PrPhasePanel.test.tsx`: blockers rendered as text; "Accept" disabled unless status is `success`; CI link rendered only for `https://github.com/` URLs; body textarea content never rendered as HTML.

## 7. Acceptance commands and expected results

```bash
cargo test -p agentdock-orchestrator ci_phase::                             # 23 unit tests pass (13 on main since #145)
cargo test -p agentdock-orchestrator --test pr_ci_flow                      # 13 planner-level tests pass (on main since #145)
cargo test -p agentdock-orchestrator --test pr_ci_store_flow -- --test-threads=1  # 84 pass
cargo test -p agentdock-orchestrator --test p8_event_append                  # on main since #145; must keep passing
cargo test -p agentdock-orchestrator --test p8_projection                    # on main since #145; must keep passing
npm test                                                                    # PrPhasePanel tests pass
```

Windows-only (CI): `pr_ci_flow` and `pr_ci_store_flow` run in the `windows-latest` job as well.

Manual (owner, with a test GitHub repository that has a CI workflow): run a task through review → push → PR → CI; make CI fail once and confirm the task returns to `running`; then green → Accept → `completed`; confirm on GitHub that the PR is still open and unmerged.

## 8. Spec references and porting sources

- `docs/contracts/state-machines.md` lines 127–138 (T33–T43), 175 (`pr_published_this_round`), `ci_checks_passed` and `merge_evidence_if_integration` rows (lines 160–180).
- `docs/contracts/events.md` line 73 (check events; results by orchestrator/integration).
- `docs/contracts/schema/agentdock.schema.json` lines 412–416, 631–650, 1093–1116 (check states, `origin: ci`, `external_url`).
- ADR-0002 lines 150 (PRL-1 reviewed SHA = PR head), 152 (PRL-3 stop conditions: same CI check failing twice), 155 (PRL-6 CI only from `gh pr checks` buckets), 160 (PRL-11 known gaps: base changes, merge queues, fork PRs).
- Issue #10 Requirements items 6–8; Issue #51 gate 5; Issue #55 (remote ruleset is the final protection).
- Porting sources (scenarios only): PR #29, branch `feat/durable-task-workflow`, SHA `c57b824ddcdc2355fbc10bded265db4b99cf9e80`, `apps/runtime/task-workflow.test.mjs` lines 132 (no implicit merge), 164 (earlier-round evidence does not count), 195 (reviewed commit, PR head and CI commit must be the tested commit), 327 (cancel with open PR or running CI), 470 (PR URL must belong to the task repository), 530 (final gate uses only server-owned GitHub proof).

## 9. Dependencies

None new.

## 10. Model tier

Strong model implements and reviews: this is the evidence gate that #51 says must not accept agent-reported PASS.

## 11. Common mistakes and pitfalls

- Treating the agent's "CI passed" message or a local check as CI evidence: only `ci_for_pr` results become `origin: ci` checks.
- Writing T34 right after `create_pr` without reading the PR head: a force push by someone else would attach the wrong commit.
- Counting `skipping` checks as passed, or `NoChecks` as success.
- Sending back on every poll while CI stays red: one repair per head.
- Keeping the watcher alive after leaving `ci`: it would write check events for a task in `running`.
- Offering a merge button: alpha has none; the user merges on GitHub.
- Writing T39 / T42 / T36 straight through the transition helper: the task ends but the session stays `idle` and the agent process lives on. Always `phase_exit` (P8-3 §5 step 8).

## 12. Reviewer checklist

- [ ] Does T34 require a live PR read with head = pushed SHA, open, non-draft, same repository?
- [ ] Are CI checks recorded only from `ci_for_pr` with actor `integration`, and never from agent text?
- [ ] Is T39 only reachable by the user, and does `NoChecks` stay blocked?
- [ ] Is a repair triggered at most once per head, with PRL-3 limits?
- [ ] Is the watcher cancelled on every exit from `ci`?
- [ ] Do T36, T39 and T42 all go through `phase_exit` (sessions closed with `failed`, `succeeded`, `failed`), and is T36 written only by the user's "Give up" after a failed operation?
- [ ] Is there any code path that runs `gh pr merge`? There must not be.
