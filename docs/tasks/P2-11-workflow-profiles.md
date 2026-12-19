# P2-11: Project workflow profiles — review level, required gates (incl. TLA+), delivery (PR or direct push), agent roles

> **繁中摘要**（第 3 版：依 2026-12-18 對抗審查第 1 輪的 8 個 blocking 項目與第 2 輪的修正（D29–D31 與本輪新增項目）修訂；擁有者 2026-12-18 對 OQ-1～OQ-12 全部「照建議」）：本包新增 **workflow profile**：每個專案一份「review 等級（`none`／`ai_review`／`independent_review`／`formal_model`）、必過關卡、交付方式（必經 PR 或允許直接 push 預設分支）、角色（實作 agent、review agent、可選的第二意見 agent）」設定。內建 5 個 profile（`direct`、`solo`、`team`、`sensitive`、`formal`），以 P2-10 的 tier 為骨幹，每個 tier 有一組下限（floor），寫入時拒絕、讀取時逐維度 clamp。**舊資料不再假裝是 `team`**：新事件 `workflow.epoch_started` 是分界，分界前沒有快照的 task 是 `legacy`（完全沿用 main 現行條件，可重播 alpha.0「T29 但沒有 verdict」的紀錄，既有表與欄位與 golden dump 逐位元組相同）；分界後 `task.created` 必須帶 `workflow`（建構子必填＋store 拒收），讀到解析失敗或未知 profile／版本一律當最嚴（`formal_model`＋`pr_required`），專案層亦同。`team` 比現行嚴（T28／T29 需要目前 head 上的 mergeable verdict），reviewer 一直失敗時的出口：重跑、換 reviewer、退回、取消，另加 user 專用的 `task.review_gate_waived`（擁有者定案 OQ-9 = B，條件見 §1）。**AI 判定永遠不算核准**；store 的新條件 `workflow_gates_satisfied` 只對有快照或讀不懂的 task 生效，floor 表與 `gates_satisfied` 放在 `agentdock-core`（store 只能依賴 core）。**TLA+ 是檢查關卡**：`checks.json` v2 加 `gate`、`expect_exit_codes`、`expect_output`（輸出比對，witness 要出現違反行、conformance 要求測試數 > 0）、`inputs`（宣告 check 讀的 worktree 檔案；宣告的 `inputs` 與 argv 中指向 worktree 既有檔案的 root-relative 路徑必須落在 `formal_paths` 內；check 讀了但沒宣告的檔案（腳本自己開的檔、`bash -c`、`./` 或絕對路徑的 argv、Cargo manifest 等建置輸入）不檢查，改動它們不需要確認），另加 `formal_code_paths`（模型描述的程式改了但模型沒改，要使用者確認）；取消「witness／mutation 不得預期 exit 0」的規則。改動偵測改用 P7-1 既有的 `change_set`，不需要 wrapper 未允許的 `ls-tree`／`cat-file -p`。**直接 push**：新 kind `default_branch_push` 列入 `HUMAN_ONLY_KINDS`，store 在 `operation.started` 時獨立檢查狀態、有效 delivery、乾淨 checkpoint head、目標 ref 與核准者是 user；P4-8 的 M3 例外不涵蓋它（擁有者定案 OQ-7 = A；注意這只管 AgentDock 自己的守衛操作，不管 agent 自己執行的 push）；開始前比對正規化的 `remote get-url origin` 與註冊的 `remote_origin`，並用 `ls-remote --symref`（PR 8b 要擴充 P5-1 wrapper 的旗標清單）確認預設分支沒變。**delivery 的界線**明寫：AgentDock 自己執行的 push 由 store 擋；agent 自己執行、classifier 認得的一般 `git push`（`acp_permission`），在 `pr_required` 專案於略過模式出卡（X2：出卡由擁有者 2026-12-18 定案（O9），限縮到 classifier 認得的 `git_push`、source `acp_permission` 是協調者解讀；AgentDock 自己推 task 分支不受影響；alpha.2 因為本包的 PR 4a 是 V1，所有專案都視為 `pr_required`）；**略過模式下以下情況會被自動核准、本包擋不住**：依擁有者 2026-12-18 定案 O8，agent 自己的 force push（class `force_push`，含帶 `force` 的 `gh api` ref 更新），以及 `direct` 專案中 agent 自己推送預設分支（V1 起，alpha.2 所有專案都算 `pr_required`）；依擁有者決定 2（「沒有例外」，P4-8 §1 第 117 行），`direct` 專案中 agent 推到其他分支（X2 不適用）、agent 自己用 `gh api` 寫入 GitHub（class `external_write`，例如不帶 `force` 的 `git/refs` PATCH、`contents` PUT，可以直接更新預設分支）、agent 自己的 PR merge（`pr_merge`）與刪除遠端分支（`branch_delete`）；依擁有者 2026-12-19 定案 O12，classifier 認不得的程式的 push，以及帶有 AgentDock 不解析的 git 選項或參數、被 classifier 判成 `unclassified` 的 `git push`（`git -C`、`git -c`、`--git-dir`、`--work-tree`、推到網址或路徑、`--`、萬用字元 refspec；`-C` 不論指向哪個目錄都一樣，包含 worktree 本身），以及在 worktree 以外的資料夾（例如專案資料夾或其他 task 的 worktree）執行的一般 git push（同樣被判成 `unclassified`）（P4-8 的 `paths_unchecked` 除外；policy.json 被刪除、改動或讀不到時降成 auto，屬盡力而為，不保證擋住：一起改寫 policy.json 與 policy.ack.json 就偵測不到，偵測前已核准的請求也不會撤回）。workflow 關卡只約束 AgentDock 自己的 T28／T29：略過模式下 agent 可以自己 force push、開 PR、merge，不經 reviewer verdict 或 TLC 就把變更併進預設分支。ADR-0008 與 profile 對話框（PR 5，有 zh-TW／en-US 文案與命名測試）寫明這些限制，並建議開 server 端 branch protection（含 required reviews）。手動驗收改用擁有者建立的拋棄式 GitHub repo（wrapper 禁止 `file` 傳輸），CI 用 fake git recorder。 擁有者定案（Owner decision 2026-12-18）：OQ-1 A 只有 tier 0 可直接 push 預設分支（落實為：AgentDock 只在 tier 0 提供 `default_branch_push`；略過模式下 agent 自己的指令在任何 tier 都可能推到預設分支，見 ADR-0008 §6）；OQ-2 A 下限照草稿；OQ-3 核可 ADR-0008；OQ-7 A AgentDock 自己執行、受 store 守衛的 `default_branch_push` 在三種核准模式都只能由人核准（機制：`HUMAN_ONLY_KINDS`、P4-8 的 store 規則 M3 排除它；測試見 §6，P4-8 PR 3a）；OQ-9 B 加 user 專用的 `task.review_gate_waived`；OQ-10 A worktree 不是 profile 維度；OQ-11 三個解讀都確認；排程見 §2（ADR 文件與 P3-14／P8-8 的 alpha.2 部分）。本包只含 Part A（原草稿的 PR 0–8b，共 12 個 PR）；額度顯示在 `P3-14-provider-usage-quota.md`，多專案導覽在 `P8-8-multi-project-navigation.md`。跨包要求 X1／X2（X1：P4-8 的 M3 不涵蓋 `default_branch_push`；X2：`pr_required` 時 agent 自己執行的 `git_push` 在略過模式出卡，AgentDock 推 task 分支不受影響；限縮到 `git_push` 是協調者解讀）已寫進 P4-8 任務包（PR #262）與本包 §2。OQ-3 核可的是草稿的 X2「asks」；出卡的形狀由擁有者在第 2 輪定案（O9），限縮到 agent 自己執行的 `git_push`（source `acp_permission`）是協調者解讀、擁有者可以推翻（README 第 43 項 (c)）。

Issues: #51 (gate tracking), new issue to open: "Workflow profiles" | Gate (#51): none for alpha.1; G7 (host policy) is amended by ADR-0008 | Model tier: **PR 0, 5: S/R; PR 1, 2, 3, 4a, 4b, 6a, 6b, 7, 8a, 8b: St** (4a writes the epoch, the snapshot and the constructor change, which touches event ordering and a safety gate)

Status: Accepted for implementation 2026-12-18 (docs only so far; nothing here is implemented). Draft rev 2 was reviewed by an adversarial round (8 blocking items, table below); on 2026-12-18 the owner answered OQ-1 to OQ-12 with "全部照建議" ("Owner decision 2026-12-18" below) and approved ADR-0008 and ADR-0009. **Implementation gate:** PR 1 onward start when this docs PR is merged; PR 4a also needs P2-10b PR 1 and P8-3b-2 / PR #233 (§2). Line numbers refer to `origin/main` `ec321a4` unless marked; lines in `crates/agentdock-orchestrator/src/tasks/review.rs` and `scheduler.rs` refer to `origin/feat/p8-3b-2-review-round` (PR #233, open, draft). Re-run the CONVENTIONS §0 rule 6 searches before implementing.
## 修訂紀錄（對抗審查第 1 輪 → 第 2 版）

| Blocking | 審查重點 | 本版處理（位置） | 狀態 |
| --- | --- | --- | --- |
| 1 | 舊資料視為 `team` 會讓 alpha.0「T29 無 verdict」重播失敗，reviewer 一直失敗時任務卡死 | 拆出 `legacy`（§1 "Workflow origin"、D4 改寫）；W5 只對 `Snapshot`／`Unreadable` 生效（§5 PR 2）；新 fixture `legacy_t29_without_verdict_replays_identically`（§6）；`team` 不再宣稱等於現行行為；reviewer 失敗出口列 OQ-9 | 包內處理＋OQ-9 |
| 2 | 快照缺漏或讀不懂時放寬成 `team` | `workflow.epoch_started` 分界事件；`TaskCreatedPayload::new(.., workflow)` 必填；store W0（分界後缺 `workflow` 拒收）、W0b（分界前帶 `workflow` 拒收）；讀到 NULL／解析失敗／未知 id 或版本 → `Unreadable` = 最嚴；專案層同規則（§1、§4、§5 PR 2、§6 負向測試） | 包內處理 |
| 3 | 直接 push 沒有 store 獨立防線；與 P4-8 M3 交互後被自動核准 | PR 8a store 規則 DP1–DP6（§5 step 8）；`default_branch_push` 加入 `HUMAN_ONLY_KINDS`（`lifecycle.rs` 66–71 與 `validate_fixtures.py`）；明文 P4-8 M3 例外不涵蓋它；OQ-7 建議改 A | 包內處理＋OQ-7＋跨包同步 X1 |
| 4 | 沒有比對註冊的 remote；`default_branch` 可能過時 | start 前比對正規化的 `remote get-url origin` 與 `remote_origin`（`RemoteChanged`）；`ls-remote --symref origin HEAD` 確認預設分支（`DefaultBranchChanged`），PR 8b 擴充 wrapper 的 `ls-remote` 旗標（已查證目前只允許 `--refs`）；spawn 前再讀一次 URL；負向測試 `direct_push_remote_url_changed_refused`、`direct_push_default_branch_changed_refused` | 包內處理（殘餘競態列 Risks） |
| 5 | TLA+ 關卡會空洞通過、規則與範例矛盾 | `expect_output`（regex＋`min_matches`，formal check 必填）；取消「不得預期 `[0]`」規則；`inputs` 必須落在 `formal_paths`，否則載入拒絕；新增 `formal_code_paths`；conformance 以輸出要求測試數 > 0（§5 step 6a/6b、§6） | 包內處理 |
| 6 | `pr_required` 擋不住 agent 自己 push | 兩者都做：P4-8 `apply_mode` 在有效 delivery 為 `pr_required` 時 `git_push` 類別不自動核准（跨包同步 X2）＋UI／ADR-0008 明寫無法辨識的程式擋不住（§1 "Delivery scope"、D23） | 包內處理＋跨包同步 X2 |
| 7 | B2 漏了 runtime quota 黑名單；`agentCapabilities` 的 `quota` 可能讓今天的事件被拒 | 新增 B0（實測＋必要時修 `acp_map.rs`）；B2 檔案補 `payload/common.rs`、`payload/mod.rs`、`tests/payload_rules.rs`，例外只限 `$defs/ProviderQuotaObservation` 與一個 capability 旗標（P3-14） | 包內處理（實測待做） |
| 8 | 手動驗收用本機 bare remote，wrapper 禁止 `file` 傳輸 | 改為擁有者建立的拋棄式 GitHub repo＋CI fake git recorder；驗收證據列出 SHA 與指令輸出（§7） | 包內處理 |

建議項目採納：1（採納，已查證 store 只依賴 core、store dev-deps 已有 `proptest`）、2（採納，改定義）、3（採納，改名為「不同 adapter」）、4（採納）、5（採納，`direct_push_allowed` 永不預選）、6（併入 blocking 4）、7（採納，改用 `change_set` 免讀 git 物件）、8（採納，拆 4a／4b、6a／6b；README 註明 PR 1–3 無實際效果）、9（採納，改組合維度）、10（採納，寫進 `checks.md`）、11（採納，§2 "Coordination with P4-8"）、12（採納，`used_percent` 改選填）、13（採納，§0 與 OQ-10、OQ-11）、14（採納，C3 列 view 清單）。

審查引用的 T28／T29 行號（128–129）與本次在 `ec321a4` 讀到的不同：`state-machines.md` 122–123 才是 T28／T29，本版保留 122–123。

ADR numbers: ADR-0007 (`docs/decisions/0007-approval-modes.md`, added by PR #262) is P4-8 (approval modes, PR #262). This packet uses [ADR-0008](../decisions/0008-workflow-profiles-and-default-branch-push.md) (workflow profiles and default-branch push); the companion packet P3-14 uses ADR-0009 (provider-reported quota). The three packets were split from one draft: `P3-14-provider-usage-quota.md` (usage and quota display) and `P8-8-multi-project-navigation.md` (multi-project navigation) are independent of this one except where §2 says so.

## 0. Requirement source

Providers that can be used at the same time (claude, codex, gemini, grok and so on) are covered by P3-7, P3-8, P3-12 and `docs/compatibility/acp-agents.md`; this packet handles only the collaboration and review roles.

The owner's requests of 2026-12-18, verbatim (zh-TW, unedited):

> 「所以哪些是可以直接同時使用claude codex gemini grok 等多provider，甚至在一個專案讓它們協作，還要都能看到額度，另外一個重要要求就是workflow的調整(包含worktree、UX版面設計要方便多專案的切換、自動未不同類型專案設計各自的policy，像是有些可能需要TLA+的方式去review有些可能可以直接push)」

> 「還有我希望UI設計與界面功能盡量先以對齊Antigravity為路線」

The second request shapes P8-8 (multi-project navigation aligned with Antigravity's interaction patterns); this packet does not depend on it.

Interpretations this packet makes (Owner decision 2026-12-18, OQ-11: the owner confirmed all three):

- **"Automatically"** = AgentDock suggests a profile from the detected tier and the repo declaration; the user confirms. Nothing is applied without a user event (P2-10 pattern). Fully automatic application would let repo content loosen policy (D9).
- **"Collaborating inside one project"**: already possible today — several tasks of one project run in parallel with different adapters, each in its own worktree. This packet adds a reviewer from a different adapter and an advisory second opinion per task. Delegation between agents inside one task and hand-off of the implementer are V2.
- **"See the quota of all of them"**: V1 can show subscription quota only for agents that report it over ACP (today claude-agent-acp ≥ v0.117.0 and codex-acp ≥ v2.14.0, unverified by observation). Antigravity, Grok Build, opencode and Gemini CLI show "Not reported by this agent". Context/cost (`usage.reported`) is shown for every agent that sends it. This is a limitation, not a bug (OQ-6).
- **"Worktree"**: one worktree and branch per task already exists; the Project page lists them (C5). Whether a profile should change worktree behaviour, and when removal (#37) ships, was OQ-10: Owner decision 2026-12-18, A, no profile dimension; removal stays V1.

---

## 1. Goal and non-goals

Goals:

- **One profile per project, many dimensions, each monotone.** A profile is a value for each of four dimensions. Every dimension has a total order from looser to stricter; the effective value is never looser than the tier floor (§4 `floor`). The approval dimension stays with P4-8 (D15).

  | Dimension | Values, looser → stricter | Meaning |
  | --- | --- | --- |
  | `review` | `none` < `ai_review` < `independent_review` < `formal_model` | What must exist before the user's T28/T29 is accepted |
  | `delivery` | `direct_push_allowed` < `pr_required` | Whether a task may end with a fast-forward push to the default branch instead of a PR |
  | `required_checks` | subset < superset (by check name) | Check names that must have **actually run on this platform** at the current head and passed. T23 already requires the latest run of every configured check to pass; this dimension adds only that a listed check may not be skipped by its `platforms` filter (a skipped listed check is `RequiredCheckNotRunHere`) |
  | `roles` | not ordered; constrained by `review` | Implementer default adapter, reviewer adapter, optional second-opinion adapter |

- **Built-in profiles** (data, `builtin_workflow_profiles.json`, `version: 1`, en-US + zh-TW text, same pattern as `builtin_tier_rules.json`):

  | Profile | `review` | `delivery` | Formal gate | Suggested for |
  | --- | --- | --- | --- | --- |
  | `direct` | `none` | `direct_push_allowed` | no | never suggested; explicit choice only (D22) |
  | `solo` | `ai_review` | `pr_required` | no | tier 0 and tier 1 |
  | `team` | `ai_review` | `pr_required` | no | tier 2; default for a project with no selection. **Stricter than today**: T28/T29 need a parsed `mergeable` verdict at the current head (today's tasks are `legacy`, below) |
  | `sensitive` | `independent_review` | `pr_required` | no | tier 3 |
  | `formal` | `formal_model` | `pr_required` | yes | tier 4 with a `.tla` signal (`protocol_core`, `builtin_tier_rules.json` 74–84) |

- **Tier floors** (backend minimums, `agentdock-core` table `WORKFLOW_FLOORS`, version-checked; Owner decision 2026-12-18, OQ-2 = A: the table is confirmed as drafted):

  | Tier | Floor `review` | Floor `delivery` |
  | --- | --- | --- |
  | 0 | `none` | `direct_push_allowed` |
  | 1 | `none` | `pr_required` (Owner decision 2026-12-18, OQ-1 = A: only tier 0 may have `direct_push_allowed`) |
  | 2 | `ai_review` | `pr_required` |
  | 3 | `ai_review` | `pr_required` |
  | 4 | `ai_review` | `pr_required` |

  Floors are deliberately lower than the suggested profiles: a tier-3/4 project with only one adapter installed can still finish a task (with `ai_review`), and a tier-4 project without a TLA+ model is not blocked forever. The suggested profile is preselected; choosing a looser one (down to the floor) needs the same second confirmation as lowering a tier (P2-10 `confirm_lower`). `direct_push_allowed` is never preselected: choosing `direct` needs an explicit checkbox naming the remote and branch ("Allow pushing to `<remote>`/`<default_branch>`").

- **Selection = suggestion + user confirmation** (P2-10 pattern). Suggested profile = the stricter of (a) the built-in profile mapped from the suggested tier and (b) a valid declaration v2 `workflow.profile`. Only a user command writes `project.workflow_profile_changed`; the store rejects any other actor and any selection looser than the floor of the project's effective tier at that seq.
- **Read-time clamp.** `effective = clamp(selected, floor(effective_tier))` per dimension, every time a decision is made. A later tier raise does not rewrite the selection; it raises the effective value and the UI says "raised by tier N". A tier read error counts as tier 4 (P2-10b, `approvals.rs` 1527–1531).
- **Workflow origin of a task (three states, D4).** The store projects every task to exactly one of:
  - `Legacy`: `task.created` at a seq **before** the log's `workflow.epoch_started` event (or a log without that event, i.e. every alpha.0/alpha.1 log). T28/T29 keep exactly main's conditions (`no_unreconciled_operations`, `state-machines.md` 122–123); no W5, no floor clamp; effective `delivery` is `pr_required` (AgentDock never offers it `default_branch_push`; an agent's own commands in skip mode follow ADR-0008 §6). Replay of existing logs equals a committed golden dump of the pre-existing tables and columns (§6 `legacy_t29_without_verdict_replays_identically`).
  - `Snapshot(ResolvedWorkflow)`: `task.created.workflow` present and readable (known profile id and version, known enum values, digest matches).
  - `Unreadable`: `task.created` after the epoch whose stored snapshot cannot be read (projection column `NULL`, JSON parse failure, unknown `profile_id`/`profile_version`/enum value, digest mismatch — e.g. after a downgrade). Read as the strictest values (`formal_model`, `pr_required`) with gap `WorkflowUnreadable`; the task's exits are Send back and Cancel; upgrading back restores it.
- **Epoch and writer discipline.** `workflow.epoch_started{profile_table_version, floor_table_version}` (actor orchestrator) is written once, by PR 4a's bootstrap, before any task can be created by the new code. Store rule W0: after the epoch, `task.created` without `workflow` is rejected; W0b: before the epoch, `task.created` with `workflow` is rejected; at most one epoch event per log. **Constructor timing (round-1 fix):** the payload field is `workflow: Option<ResolvedWorkflow>` (old events have none). The field is `pub` and `TaskCreatedPayload` has no `Default`, so adding it breaks every struct literal: PR 1b therefore adds `workflow: None` to the 21 literal sites found by `rg -n "TaskCreatedPayload \{" crates src-tauri` (23 hits on `ec321a4`; the two in `payload/task.rs` are the struct definition and `impl PayloadRules`, not literals; src-tauri `attention.rs`, `changes.rs`, `checks.rs`, `update.rs`, `tests/check_view_fixture.rs`; store `bin/agentdock-store-append-loop.rs` and three tests; orchestrator `session_runtime.rs`, `tasks/mod.rs` and seven tests; re-run the search on the current main) and switches the one production writer, `TaskService::create` (`crates/agentdock-orchestrator/src/tasks/mod.rs`, line 545, literal at 556 on `ec321a4`), to a clearly named `TaskCreatedPayload::without_workflow(..)` (no epoch exists yet, so W0/W0b cannot trigger and main keeps creating tasks). PR 4a, which writes the epoch, **removes `without_workflow`**, changes its callers (the production writer and the test helpers) to `new(.., workflow)` and makes `TaskCreatedPayload::new(.., workflow: ResolvedWorkflow)` the only constructor (parameter required; no `Default`), so a missing epoch makes task creation fail loudly instead of silently producing `Legacy` tasks. A static test in PR 4a (`no_production_caller_of_without_workflow`) scans the workspace for `without_workflow` and for a `TaskCreatedPayload {` struct literal in non-test code, because the field is `pub` and a literal would bypass "the only constructor". Scan rule: the struct definition and `impl ... for TaskCreatedPayload` lines are not literals; files under a `tests/` directory and code inside a `#[cfg(test)]` module count as test code; a `src/bin/` file (the store's `agentdock-store-append-loop.rs`) is non-test code, so PR 4a switches it to `new(.., workflow)`. Legacy logs in tests come from raw JSON fixtures, not from a constructor.
- **Project selection read rules.** `projects.workflow_json` is `NULL` exactly when no `project.workflow_profile_changed` exists for the project (tested by replay); the effective selection is then `team` clamped by the floor (source `default_team`). A non-`NULL` value that cannot be read (as above) is read as strictest (source `unreadable`) and new tasks snapshot the strictest values; the Project page says why.
- **Per-task snapshot.** `task.created.workflow` records the resolved profile (id, version, the four dimension values after clamp, digest). Changing the project profile affects only tasks created afterwards (same rule as P4-8 D2). **Deviation from ADR-0002 PRL-4** ("tightening applies immediately", line 153): a project-level tightening does not reach a task that is already running, because the task keeps its snapshot; the user can tighten one running task with `task.workflow_tightened`, and the tier floor is still re-applied at every decision (so a tier raise does apply immediately). The deviation is recorded in ADR-0008, on PRL-4 itself, and in the Guarantees table; reason: a mid-task change of the gates would make T28/T29 depend on a project edit made after the review was started. A running task can only be tightened, by a user event `task.workflow_tightened`; the store rejects a looser one.
- **Enforcement in Rust, at the store.** T28 and T29 gain the condition `workflow_gates_satisfied` for `Snapshot` and `Unreadable` tasks only, evaluated by the projector from earlier events only (`seq < ev.seq`, CONVENTIONS §0): the task's snapshot (raised by `task.workflow_tightened` and by the tier floor at that seq), the latest check runs at the checkpointed head, review verdicts at that head, and the formal acknowledgements. `floor`, the floor table and `gates_satisfied` live in `agentdock-core` (pure), because the store may depend only on core (CONVENTIONS §2, `crates/agentdock-store/Cargo.toml`); `agentdock-policy` re-exports them. The orchestrator checks the same function before writing (typed error), but the store is the authority.
- **AI verdict never approves.** Every review level only decides what must exist before the **user's** T28/T29 is accepted (P8-3 line 77 unchanged). `none` launches no reviewer: the task waits in `review` for the user (P8-3c's path), so no new task state is needed.
- **Reviewer cannot produce a verdict (`ai_review` and up).** P8-3b offers Rerun review and Send back for an unparseable verdict (P8-3 line 77). With a gate, a reviewer adapter that never emits the nonce block leaves Rerun / Send back / Cancel, plus "Pick another reviewer" after PR 7. **Owner decision 2026-12-18, OQ-9 = B:** the user may also waive the `ai_review` gate for that head with the user-only event `task.review_gate_waived{head_sha, reason}`. The store accepts it only when the task's effective review is exactly `ai_review` and at least two reviewer rounds at this head failed, where a failed round is **one `session.review_verdict_recorded{verdict: unparseable, head_sha}` of a distinct review session of this task** (rule W6, §5 step 3; main's event, `agentdock.schema.json` 1114–1131, written by P8-3b, no dependency on #233); the waiver is shown on the task (`TaskView.review_gate_waiver {head_sha, reason}` rendered as a "Review gate waived" chip in the review header of `TaskActions.tsx`, PR 4b; PR 4b also creates `src/ipc/workflow.ts` and adds the mount row to `docs/tasks/ui-mount-map.md`) and in the PR body; `independent_review` and `formal_model` are never waivable. A waiver satisfies only the verdict condition of `gates_satisfied` at that head, never a required check and never the user's own T28/T29.
- **Formal gate (TLA+), §5 step 6.** `formal_model` = `independent_review` + four gate categories of checks (proof, witness, mutation, conformance), each with at least one run on this platform at the current head whose exit code **and output** met the configured expectation; a missing category is BLOCKED, never a pass. AgentDock does not and cannot certify that a model is correct; the gate proves only that the configured runs behaved as expected at this head, that the declared inputs and root-relative argv paths of those runs are under `formal_paths` (so changing those files needs the user's acknowledgement; files a check reads without declaring them are not covered, see Risks), and that a change to the modelled code without a model change was seen by the user.
- **Direct push, §5 step 8.** A new guarded operation kind `default_branch_push`, human-only: fast-forward only, only the tested commit, only to the registered remote (URL re-checked) and its current default branch (symref re-checked), only in state `pr`, only when the task's effective `delivery` is `direct_push_allowed`, enforced by the store at `operation.started` (DP1–DP6) and re-checked by the orchestrator. Success → new transition `pr → completed` (`default_branch_pushed`, actor integration). The task still works in its own worktree and branch (D12).
- **Delivery scope (D23).** `delivery` binds (a) every push AgentDock executes (store-enforced) and (b) a `git push` command that the agent runs itself and the classifier recognizes as class `git_push` (request source `acp_permission`): with effective `pr_required`, P4-8's `apply_mode` does not auto-approve it in any mode; in skip mode it shows a card (cross-packet change X2; **owner decision 2026-12-18**, README item 43, limited by the coordinator to class `git_push` with source `acp_permission`). X2 does **not** apply to AgentDock's own push of the task branch (source `host_policy`), which skip mode approves as P4-8's decision table says. X2 is **not total**: it does not cover `force_push`, including a `gh api` ref update with `force` (owner decision O8 approves it in skip mode), or an agent's `gh api` write to GitHub (class `external_write`, for example a `git/refs` PATCH without `force` or a `contents` PUT on the default branch, which update the default branch directly; owner decision 2, "no exception", approves it in skip mode), or a `git push` with git options or arguments AgentDock does not parse, which the classifier turns into `unclassified` whatever directory it names (`git -C`, `git -c`, `--git-dir`, `--work-tree`, a push to a URL or a path, `--`, a wildcard refspec; `classify/rules.rs` 2045–2054, 2518–2528, 2542–2544) (approved in skip mode as any `unclassified` request, P4-8 O12), or an ordinary `git push` whose working directory (`rawInput` `cwd` / `workdir` / `dir_path`, or a `cd` in the command) or a location of the request lies outside the worktree, for example in the user's project folder or another task's worktree (the classifier raises it to `unclassified`, `classify.rs` 1863–1867 and 2335–2341, and X2 matches only class `git_push`; approved in skip mode the same way), it does not apply when the effective delivery is `direct_push_allowed` (a tier-0 `direct` project: an agent's own `git push origin HEAD:main` is approved in skip mode as before (O8), and a push to another branch there is approved because X2 does not apply (owner decision 2), so `default_branch_push` is the only path to the default branch **that AgentDock itself offers**, not the only one in skip mode), and it **cannot** stop an agent in `skip_confirmations` mode from pushing through a program the classifier does not recognize (`unclassified` is approved there). Two of these limits are **owner decision O8 (2026-12-18)**: in skip mode an agent's own force push, and an agent's own push to the default branch in a `direct` project (from V1: before PR 4a every project counts as `pr_required`), are auto-approved; OQ-7 binds only AgentDock's own guarded `default_branch_push`. X2 also does not cover an agent's own PR merge (class `pr_merge`) or ref deletion (`git push --delete`, `:<branch>`; class `branch_delete`), which skip mode approves (owner decision 2, "no exception", P4-8 §1 line 117; ADR-0007 D10 covers only AgentDock's own `pr_merge` through `host_policy`). **The workflow gates bind only AgentDock's own T28 / T29**: in skip mode an agent can force-push, open a PR and merge it with its own commands, with no verdict and no TLC run. `unclassified` is approved in skip mode except the P4-8 O10, O13 and O14 cases (O14 is best effort: a command that rewrites `policy.json` and `policy.ack.json` together is not detected, and requests approved before the change is seen are not withdrawn). ADR-0008 §6 and the profile dialog (PR 5, keys `workflow.limits.*`, test `profile_dialog_shows_delivery_limits_both_locales`) state these limits and recommend server-side branch protection with required reviews.
- **Roles.** `roles.implementer` is a default for `CreateTaskForm` (the user can still pick another adapter; today `scheduler.rs` 420–436 on #233 uses the task's adapter). `roles.reviewer`: `same_as_implementer` | `adapter:<id>` | `other_than_implementer` (user picks at task creation). `roles.second_opinion`: `none` | `adapter:<id>`, advisory only (D14). "Independent" means a **different adapter** (different agent program), not a different model vendor: opencode can run a Claude model (D13).
- **Declaration v2.** `.agentdock/policy.json` gains `schema_version: 2` with an optional `workflow` object: `profile` (built-in id), `formal_paths` (≤ 32 root-relative globs naming model files and the files formal checks read) and `formal_code_paths` (≤ 32 globs naming the code the model describes). v1 files stay valid. A v2 file may only make things stricter (a stricter profile; more paths, which only add acknowledgement requirements); it can never name a program, a check, a reviewer adapter, a push target or an approval mode (D9).

Non-goals:

- User-defined custom profiles or editing built-in ones (V2). Per-dimension overrides are limited to `roles`, `required_checks`, `formal_paths`, `formal_code_paths`.
- Moving `max_repair_rounds` or `max_parallel_tasks` into the profile (they stay global, `P8-3…md` 151; D19).
- Approval mode values (P4-8 owns `project.approval_mode_changed`; this packet never writes it and decides none of P4-8 O1–O15). Cross-packet changes X1/X2 are requests to the P4-8 packet, not decisions of its open questions.
- More than one implementation session at a time per task, delegation to `explore`/`subtask` sessions, switching the implementer mid-task (UX F4/F6, `docs/ux/flows.md` 42–53, 66): V2.
- A required (blocking) second opinion: V2.
- Comparing reviewer and implementer by model vendor (needs provider/model from capabilities): V2 (D13).
- Waiting for CI after a direct push; merging PRs; pushing to any ref other than the task branch and (for `default_branch_push`) the default branch; force push; fork push.
- Running TLC inside AgentDock or shipping TLA+ tools; generating models; judging model quality; parsing TLC state counts or coverage.
- Worktree removal (#37) and any profile-dependent worktree behaviour (Owner decision 2026-12-18, OQ-10 = A: no profile dimension; one worktree per task as today).

## 2. Prerequisites and parallel work

- Prerequisites: P2-10b, P8-3, P6-1b, P7-2a (the PR-level detail follows).
- PR 0 (ADR-0008): none. Approved by the owner on 2026-12-18 (OQ-1, OQ-2, OQ-3, OQ-7, OQ-9 decided); the ADR merges with this docs PR.
- PR 1 (contract) → PR 2 (store) → PR 3 (policy library) → PR 4a (service, snapshot, epoch) → PR 4b (commands, T28/T29 pre-check) → PR 5 (UI).
- **PR 1–3 have no runtime effect on task creation** (no epoch is written, the production path writes `workflow: None` through `without_workflow`, so W0/W0b cannot trigger and main keeps creating tasks; tests that need an epoch append it as a raw event). PR 4a is what writes the epoch, makes the constructor's `workflow` parameter required and activates W5 for new tasks, so PR 4a needs **P2-10b PR 1** (`ProjectTierService`; without it the effective tier is always 2) and **P8-3b-2 / PR #233** (reviewer launch; without a reviewer every `team` task would wait for a verdict that never comes). The tasks README states "configured but inert until PR 4a" for PR 1–3.
- PR 5 needs **P2-10b PR 2** (`PolicyTierDialog`, tier badge in `ProjectList`): the profile control sits in the same `ProjectList` row (`ProjectList.tsx` 79–94) as "Change tier" and, after P4-8 PR 5a, the approval-mode default (P4-8 §5 UI, project default menu). The three controls are coordinated in one row layout decided in PR 5 (UX audit).
- PR 6a (checks v2) needs P6-1b (`CheckService`); PR 6b (formal gate) needs PR 4b and PR 6a.
- PR 7 (reviewer roles) needs PR 4b and #233 merged.
- PR 8a/8b (direct push) need PR 4b, P7-2a (on main) and P2-10b PR 2 (no project can be tier 0 without it).
- Parallel: P3-14 and P8-8 do not depend on P2-11, except P8-8 PR C5 (Project page shows the profile; needs PR 4a).
- **Coordination with P4-8 (`docs/tasks/P4-8-approval-modes.md`, PR #262; both packets have the same author):**
  - Merge order: P4-8 PR 1b first if both are approved; this packet's migration takes the next free number after P4-8's `0007_approval_mode.sql`.
  - Absent vs `NULL`: both packets emit no `null` (CONVENTIONS §3). P4-8 backfills and reads an unreadable mode as `ask`; this packet uses an epoch event instead of a backfill (D24) and reads an unreadable workflow as strictest. Both fail to the strictest value after their boundary.
  - Shared files: `ProjectList.tsx` row, `CreateTaskForm.tsx`, rule-8 registration files, `lifecycle.rs` human-only rules. Whichever merges second rebases and re-runs both packets' ripple searches.
  - **X1** (written into the P4-8 packet, §2 and store rule M3, in PR #262; Owner decision 2026-12-18, OQ-7 = A): M3 ("policy may approve human-only kinds in skip mode") excludes `default_branch_push`; that kind stays human-only in every mode.
  - **X2** (written into the P4-8 packet in PR #262 after round-1 review; owner decision 2026-12-18, README item 43; the limit to `source == acp_permission` is the coordinator's reading): `apply_mode` takes the inputs `source` and `delivery_pr_required`; when the request source is `acp_permission` and `delivery_pr_required` is true, class `git_push` is never auto-approved: a card in skip mode (not a refusal). AgentDock's own `host_policy` task-branch push is unaffected. `delivery_pr_required` is computed by **`effective_delivery`** (§4), which is **fail closed**: a `Legacy` task, an `Unreadable` workflow, a read error, a missing epoch and every project before PR 4a ships return `PrRequired`; so P4-8 in alpha.2, before this packet exists, passes `true` always. If PR #262 has not merged when this packet merges, P4-8's text and this section must be synced; the two packets were written to say the same thing.
- Schedule (Owner decision 2026-12-18, OQ-8 = A, accepted as proposed):

  | Release | Work |
  | --- | --- |
  | `v0.1.0-alpha.2` | ADR-0008 and ADR-0009 (docs; approved by the owner); P3-14 B0 (unconditional strip of deny-listed capability keys; the spike records evidence), B1 (context/cost display, no ADR); P8-8 C1, C2a, C2b, C3 (attention `project_id`; Antigravity-style project tree with status groups, counts and Pinned; Ctrl+K / Ctrl+Shift+K / Alt+↑↓) |
  | V1 | P2-11 PR 1–7; P2-11 PR 8a/8b (already on the README V1 list as "Policy tier V1: tier 0 direct push"); P3-14 B2–B4 (ADR-0009 is approved); P8-8 C4–C5 |
  | V2 | Custom profiles; required second opinion; vendor-level independence; delegation to sub-sessions and implementer hand-off; provider-specific quota readers outside ACP (OQ-6); CI observation after direct push |

## 3. Files

PR 0 new: `docs/decisions/0008-workflow-profiles-and-default-branch-push.md`. Modified: `docs/architecture/project-policy-file.md` (v2 format), `docs/tasks/README.md` (packet index, graph, V1 list, "Not yet covered" lines 470 and 588, "PR 1–3 inert until PR 4a"), `docs/tasks/P8-3-orchestrator-local-phases.md` (non-goal line 80: note superseded by ADR-0008), `docs/tasks/P7-2-commit-push-pr.md` (lines 17–18, 26–27: note the new kind), `docs/tasks/CONVENTIONS.md` §6 item 8 (wording: the default stays per-operation human approval; `default_branch_push` can only be human-approved in any mode and is not a merge; skip-mode approvals follow ADR-0007, added by PR #262; the Note text is shared with PR #262), `docs/PRD.md` (Note added in this PR at line 66).

PR 2 also adds as new files the golden dump script under `crates/agentdock-store/tests/` (run on base `ec321a4`, SHA recorded in the PR description) and `crates/agentdock-store/tests/golden/legacy-t29-no-verdict.dump.json`.
PR 1 new: `crates/agentdock-core/src/workflow.rs` (types of §4, `WORKFLOW_FLOORS`, `floor`, `effective`, `gates_satisfied`), `docs/contracts/fixtures/<next>-workflow-profile.jsonl`, `docs/contracts/fixtures/<next+1>-legacy-t29-no-verdict.jsonl` (+ mutations in `validate_fixtures.py`). Modified: `docs/contracts/schema/agentdock.schema.json` (`$defs` `WorkflowProfileId`, `ReviewLevel`, `DeliveryMode`, `ReviewerRole`, `ResolvedWorkflow`, `ProjectWorkflowProfileChangedPayload`, `TaskWorkflowTightenedPayload`, `WorkflowEpochStartedPayload`, `TaskReviewGateWaivedPayload`; optional `workflow` on `TaskCreatedPayload`; event names in the `type` enum near line 710), `docs/contracts/validate_fixtures.py` (actor table: profile change, tighten, **`task.review_gate_waived`** and later `task.formal_change_acknowledged` user-only, epoch orchestrator-only; no-loosen rules; W0/W0b; the W6 shape: `head_sha` required, one per head), `docs/contracts/events.md` (near line 83), `docs/contracts/state-machines.md` (T28/T29 condition for non-legacy tasks), `crates/agentdock-core/src/enums.rs`, `crates/agentdock-core/src/event.rs`, `crates/agentdock-core/src/payload/project.rs`, `crates/agentdock-core/src/payload/task.rs` (`TaskCreatedPayload.workflow: Option<ResolvedWorkflow>` and `without_workflow(..)`, PR 1b), and in PR 1b the 21 `TaskCreatedPayload { .. }` literal sites (each gets `workflow: None`) and `crates/agentdock-orchestrator/src/tasks/mod.rs` (`TaskService::create` calls `without_workflow`), `crates/agentdock-core/src/payload/mod.rs`, `crates/agentdock-core/src/lib.rs`, `src/ipc/contract.ts`, `src/ipc/contract.test.ts` (mirrors `REVIEW_LEVELS`, `DELIVERY_MODES`, `WORKFLOW_PROFILE_IDS`).

PR 2 new: `crates/agentdock-store/src/migrations/<next free>_workflow_profile.sql`, `crates/agentdock-store/tests/workflow_profile.rs`. Modified: `crates/agentdock-store/src/projector/lifecycle.rs` (actor rules next to 487 and 610–620; W0–W6), `crates/agentdock-store/src/projector/apply.rs`, `crates/agentdock-store/src/projector/facts.rs`, migrations registration.

PR 3 new: `crates/agentdock-policy/src/workflow.rs` (re-exports core; `builtin_profiles`, `resolve`, `is_looser`, `suggest`), `crates/agentdock-policy/src/workflow/builtin_workflow_profiles.json`, `crates/agentdock-policy/tests/workflow_profile.rs`. Modified: `crates/agentdock-policy/src/lib.rs`, `crates/agentdock-policy/src/tier/declaration.rs` (v2 parse; v1 unchanged).

PR 4a new: `crates/agentdock-orchestrator/src/workflow.rs` (`WorkflowProfileService::preview`, `set`; epoch writer), `crates/agentdock-orchestrator/tests/workflow_profile.rs`, `src-tauri/src/commands/workflow.rs` (`project_workflow_preview`, `project_workflow_set`), `src-tauri/tests/fixtures/ipc/workflow_view.json`. Modified: `crates/agentdock-core/src/payload/task.rs` (`new(.., workflow)` required, `without_workflow` removed), the 21 `TaskCreatedPayload { .. }` literal sites in src-tauri, store, orchestrator tests and the store bin (each switched to `new(.., workflow)` or a test helper), `crates/agentdock-orchestrator/src/lib.rs`, `crates/agentdock-orchestrator/src/tasks/mod.rs` (`TaskService::create`, line 545, struct literal at 556 on `ec321a4`: the real `task.created` writer; snapshot at create; refuse `independent_review`+ with < 2 trusted adapters; `scheduler.rs` line numbers in this packet come from #233's branch and are not the writer), `src-tauri/src/bootstrap.rs` (epoch), `src-tauri/src/state.rs`, rule-8 registration files (`src-tauri/src/commands.rs`, `src-tauri/src/lib.rs`, `src-tauri/build.rs`, `src-tauri/capabilities/default.json`, `src-tauri/tests/command_registration.rs`).

PR 4b new: `src/ipc/workflow.ts` (`taskReviewGateWaive` and the `TaskView` waiver field). PR 4b modified: `crates/agentdock-orchestrator/src/workflow.rs` (`tighten_task`, `waive_review_gate`), `crates/agentdock-orchestrator/src/tasks/pr_phase.rs` (waiver line in the PR body), `crates/agentdock-orchestrator/src/tasks/review_events.rs` and `tasks/mod.rs` (T28/T29 pre-check), `src-tauri/src/commands/workflow.rs` (`task_workflow_tighten`, **`task_review_gate_waive`**), `src-tauri/src/commands/tasks.rs`, `src-tauri/src/commands/review.rs`, rule-8 registration files (`src-tauri/src/commands.rs`, `src-tauri/src/lib.rs`, `src-tauri/build.rs`, `src-tauri/capabilities/default.json`, `src-tauri/tests/command_registration.rs`), `docs/tasks/ui-mount-map.md` (mount rows of the waiver button and chip), `src/components/TaskActions.tsx` ("Waive reviewer gate" button and `review_gate_waiver` chip), `src/ipc/contract.ts` and the `TaskView` IPC fixture (`review_gate_waiver`), error codes added to the lists named in the IPC-error ripple search below.

PR 5 new: `src/components/WorkflowProfileDialog.tsx`, `src/components/WorkflowProfileDialog.test.tsx`. Modified: `src/ipc/workflow.ts` (adds the profile commands), `src/components/ProjectList.tsx`, `src/components/ProjectList.test.tsx`, `src/components/CreateTaskForm.tsx`, `src/components/CreateTaskForm.test.tsx`, `src/components/TaskActions.tsx` (why T28/T29 is disabled, via the state × UI exit table of §5), `src/i18n/messages.ts` (keys `workflow.limits.*`, §5 "PR 5 — profile dialog limits"). The reviewer choice for `OtherThanImplementer` travels through `NewTask` / `task_create` as an optional `reviewer_adapter` field (`CreateTaskForm.tsx` sends it; PR 4a accepts and snapshots it).

PR 6a modified: `crates/agentdock-integrations/src/checks/config.rs` (v2: `gate`, `expect_exit_codes`, `expect_output`, `inputs`; v1 accepted; load-time rules of §5 step 6), `crates/agentdock-integrations/src/checks/runner.rs` (result `passed` = exit code in expectation **and** every `expect_output` entry met on the retained stdout; raw code and match counts recorded), `crates/agentdock-integrations/Cargo.toml` (`regex`, already in `Cargo.lock` via agentdock-core), `crates/agentdock-orchestrator/src/checks.rs`, `docs/contracts/schema/agentdock.schema.json` (`CheckGate`; `check.started.gate`; `check.finished.output_matches`), `docs/contracts/validate_fixtures.py`, `docs/dev/checks.md` (v2 fields, TLC cost note), new `crates/agentdock-integrations/tests/checks_v2.rs`.

PR 6b modified: `crates/agentdock-orchestrator/src/tasks/verify.rs` (formal change detection at the `verifying` checkpoint via P7-1 `change_set`), `docs/contracts/schema/agentdock.schema.json` (`task.formal_artifacts_recorded` (orchestrator); `task.formal_change_acknowledged` (user)), `docs/contracts/validate_fixtures.py`, `crates/agentdock-store/src/projector/lifecycle.rs`, `src/components/TaskActions.tsx` (acknowledge dialog), `src-tauri/src/commands/workflow.rs` (**`task_formal_ack`**) with the four rule-8 registration files and the `COMMANDS` test, `src/ipc/workflow.ts`, new `crates/agentdock-orchestrator/tests/formal_gate.rs`.

PR 7 modified: `crates/agentdock-orchestrator/src/tasks/review.rs` (created by #233; reviewer adapter from the snapshot, not only `adapter_of(task)` at 440–445), `crates/agentdock-orchestrator/src/tasks/verdict.rs`, `docs/contracts/schema/agentdock.schema.json` (`session.review_verdict_recorded.slot`: `primary` | `second_opinion`), `crates/agentdock-store/src/projector/lifecycle.rs` (line 877 rule extended: verdict slot and adapter recorded), `src/components/` review panel (file named after #233 merges), `src-tauri/src/commands/workflow.rs` (**`task_reviewer_set`**) with the four rule-8 registration files and the `COMMANDS` test, `src/ipc/workflow.ts`, new `crates/agentdock-orchestrator/tests/review_roles.rs`.

PR 8a modified: `crates/agentdock-orchestrator/src/approvals.rs` (X2 wiring: `ModeInputs.delivery_pr_required` is computed by `effective_delivery` instead of P4-8's alpha.2 constant `true`; ripple search `rg -n "delivery_pr_required" crates`; test `x2_agent_push_asks_host_push_approves`), `docs/contracts/schema/agentdock.schema.json` (`OperationKind` line 350 + `default_branch_push`; `OperationKindRules` non-repeatable and identity `{remote, ref, expected_old_sha, expected_sha}` (main's `OperationTarget`, `payload/operation.rs` 28–50, has only `expected_sha`, which for `git_push` is the pushed new head, `lifecycle.rs` 1740–1750; this PR adds the optional `expected_old_sha` and keeps `expected_sha` = the new head; `IDENTITY_FIELDS: [&str; 10]` is extended and is in the ripple search); `PolicyClass` description line 317 mapping), `docs/contracts/state-machines.md` (new T48 `pr → completed`, actor integration, conditions `no_unreconciled_operations`, `default_branch_push_succeeded_this_round`), `docs/contracts/checkpoint-and-replay.md` (reconcile rule), `docs/contracts/validate_fixtures.py` (`HUMAN_ONLY_KINDS` + `default_branch_push`; DP rules), fixtures, `crates/agentdock-core/src/enums.rs`, `crates/agentdock-core/src/payload/operation.rs`, `crates/agentdock-store/src/projector/lifecycle.rs` (`human_only_kind` 66–71 + `default_branch_push`; DP1–DP6 next to the `git_push` rule 1740–1750), `crates/agentdock-policy/src/classify.rs` (an agent-initiated push stays class `git_push`; D11).

PR 8b modified: `crates/agentdock-integrations/src/git.rs` (`ls-remote` flag allowlist + `--symref`, with validate-args tests; currently only `--refs`), `crates/agentdock-integrations/src/git/write.rs` (`push_default_branch`: separate function next to `push_ref` 411; `push_ref` keeps refusing non-task branches at 432; `remote_matches_registered`; `remote_default_branch`), `crates/agentdock-orchestrator/src/publish.rs`, `crates/agentdock-orchestrator/src/guarded.rs`, `crates/agentdock-orchestrator/src/tasks/pr_phase.rs`, `src-tauri/src/commands/tasks.rs` or a new `src-tauri/src/commands/delivery.rs` (+ rule-8 registration files), `src/components/TaskActions.tsx`, `src/i18n/messages.ts`, new `crates/agentdock-orchestrator/tests/default_branch_push.rs`.

Ripple searches (CONVENTIONS §0 rule 6), run before implementing and before each PR:

- `rg -n "OperationKind::|\"git_push\"|is_task_branch|NotTaskBranch|human_only_kind|HUMAN_ONLY_KINDS" crates src-tauri src docs/contracts`
- `rg -n "review_passed|accepted_without_pr|T28|T29" crates docs/contracts src`
- `rg -n "TaskCreatedPayload \{|TaskCreatedPayload::new|without_workflow" crates src-tauri`
- `rg -n "reviewer_running|unverified_items|REVIEW_ERROR_CODES" src src-tauri` (IPC error codes `workflow_gates`, `below_floor`, `stale_view`, `delivery_not_allowed`, `remote_changed`, `default_branch_changed`, `waiver_not_allowed`, `no_default_branch`, `mirror_remote`, `push_url_differs`, `untested_commit`, `remote_moved` are added to `src/ipc/tasks.ts` 17, `src/ipc/review.ts` 9, `src-tauri/src/commands.rs` 47 and `src/i18n/messages.ts`)
- `rg -n "IDENTITY_FIELDS|expected_sha" crates docs/contracts`
- `rg -n "policy_tier|tier_for_task|tighten\(" crates src-tauri src`
- `rg -n "adapter_of\(|role: .*Review|SessionRole::Review" crates`
- `rg -n "\"version\": 1|CHECKS_VERSION|ChecksConfig" crates docs/dev`
- `rg -n "\"ls-remote\"|remote_origin|push_url_is_fetch_url" crates`

Crate deps used: agentdock-core: serde, serde_json, thiserror, sha2; agentdock-policy: agentdock-core, serde, serde_json; agentdock-store: agentdock-core, rusqlite, serde_json, dev:proptest; agentdock-orchestrator: agentdock-core, agentdock-integrations, agentdock-policy, agentdock-store, serde_json, thiserror, tokio; agentdock-integrations: agentdock-core, agentdock-process, agentdock-policy, tokio, +regex; src-tauri: agentdock-orchestrator, agentdock-core, serde, tauri

(Verified on `ec321a4`: `agentdock-store` depends only on `agentdock-core` and already has `proptest = 1.12.0` as a dev-dependency; `globset` is not in `Cargo.lock`, so PR 3 hand-writes the glob matcher with the same rules as P2-10a's `file_name` signals; `regex = 1.13.2` is a dependency of `agentdock-core`, so adding it to integrations is covered by CONVENTIONS rule 2 (b).)

## 4. Public types and signatures

```rust
// agentdock-core::workflow — pure; schema $defs are the single source (CONVENTIONS rule 10 (a)).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewLevel { None, AiReview, IndependentReview, FormalModel } // Ord = strictness

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryMode { DirectPushAllowed, PrRequired } // Ord = strictness

pub enum ReviewerChoice { SameAsImplementer, Adapter(AdapterId), OtherThanImplementer }
pub enum SecondOpinion { None, Adapter(AdapterId) }

pub struct WorkflowSelection {            // what the user picked (project.workflow_profile_changed.to)
    pub profile_id: WorkflowProfileId,     // built-in id
    pub profile_version: u32,
    pub extra_required_checks: Vec<CheckName>,   // ≤ 16, names from checks.json
    pub implementer_default: Option<AdapterId>,
    pub reviewer: ReviewerChoice,
    pub second_opinion: SecondOpinion,
    pub formal_paths: Vec<RelGlob>,        // ≤ 32; model files and every file a formal check reads
    pub formal_code_paths: Vec<RelGlob>,   // ≤ 32; code the model describes
}

pub struct ResolvedWorkflow {             // task.created.workflow and every decision
    pub profile_id: WorkflowProfileId,
    pub profile_version: u32,
    pub review: ReviewLevel,               // after clamp
    pub delivery: DeliveryMode,            // after clamp
    pub required_checks: Vec<CheckName>,
    pub reviewer: ReviewerChoice,
    pub second_opinion: SecondOpinion,
    pub formal_paths: Vec<RelGlob>,
    pub formal_code_paths: Vec<RelGlob>,
    pub raised_by_tier: Option<PolicyTier>,
    pub digest: Sha256Hex,                 // over the canonical JSON of the fields above
}

pub enum TaskWorkflow {                   // projected per task (D4)
    Legacy,                                // created before workflow.epoch_started
    Snapshot(ResolvedWorkflow),
    Unreadable,                            // after the epoch, snapshot missing or not readable
}

pub const WORKFLOW_FLOORS: FloorTable;    // version-checked; tier → (ReviewLevel, DeliveryMode)
pub fn floor(tier: PolicyTier) -> (ReviewLevel, DeliveryMode);
/// Legacy → None (main's conditions only); Unreadable → strictest; Snapshot → clamp by
/// floor(tier_at_seq) and apply task.workflow_tightened.
pub fn effective(w: &TaskWorkflow, tier_at_seq: PolicyTier, tightened: Option<&ResolvedWorkflow>)
    -> Option<EffectiveWorkflow>;   // None = Legacy = no gate; never use it to derive a delivery decision
/// Fail closed. Legacy, Unreadable, any read failure, a missing epoch and every project before
/// PR 4a return PrRequired. Used by DP2 and by P4-8's X2 input `delivery_pr_required`.
pub fn effective_delivery(w: &TaskWorkflow, tier_at_seq: PolicyTier, tightened: Option<&ResolvedWorkflow>)
    -> DeliveryMode;
pub fn gates_satisfied(w: &EffectiveWorkflow, facts: &GateFacts) -> Result<(), Vec<GateGap>>;

pub enum GateGap {
    WorkflowUnreadable,
    ReviewerMissing,                       // ai_review+: no parsed primary mergeable verdict at head (a valid waiver clears it for ai_review only)
    ReviewerNotIndependent { adapter: AdapterId },
    VerdictStale { verdict_head: Sha, head: Sha },
    RequiredCheckMissing { name: CheckName },
    RequiredCheckNotRunHere { name: CheckName },   // excluded by `platforms`
    FormalCategoryMissing { gate: CheckGate },     // no run on this platform at head
    FormalExpectationNotMet { name: CheckName, exit_code: i32, unmet_output: Vec<usize> },
    FormalChangeUnacknowledged { digest: Sha256Hex },
    FormalCodeChangedWithoutModel { digest: Sha256Hex },
}

impl TaskCreatedPayload {
    pub fn without_workflow(/* existing fields */) -> Self; // PR 1-3 only (field is None); removed by PR 4a
    pub fn new(/* existing fields */, workflow: ResolvedWorkflow) -> Self; // PR 4a: the only constructor; no Default
}

// agentdock-policy::workflow (pure; re-exports the core items above)
pub fn builtin_profiles() -> &'static BuiltinProfiles;         // include_str!, version-checked
pub fn resolve(sel: &WorkflowSelection, tier: PolicyTier) -> ResolvedWorkflow; // clamp per dimension
pub fn is_looser(a: &ResolvedWorkflow, b: &ResolvedWorkflow) -> bool;          // any dimension looser
pub fn suggest(tier: &TierAssessment, decl: Option<&DeclarationV2>) -> WorkflowSuggestion; // never direct

// agentdock-orchestrator
impl WorkflowProfileService {
    pub async fn preview(&self, project: &ProjectId) -> Result<WorkflowPreview, WorkflowError>;
    pub async fn set(&self, project: &ProjectId, sel: WorkflowSelection,
                     shown_digest: Sha256Hex, confirm_loosen: bool,
                     confirm_direct_push: bool) -> Result<ResolvedWorkflow, WorkflowError>;
    pub async fn tighten_task(&self, task: &TaskId, sel: WorkflowSelection) -> Result<ResolvedWorkflow, WorkflowError>;
    pub async fn waive_review_gate(&self, task: &TaskId, head_sha: Sha, reason: String) -> Result<(), WorkflowError>;   // PR 4b
    pub async fn acknowledge_formal_change(&self, task: &TaskId, head_sha: Sha, digest: Sha256Hex,
                                           kind: FormalAckKind) -> Result<(), WorkflowError>;                // PR 6b
    pub async fn set_reviewer(&self, task: &TaskId, choice: ReviewerChoice) -> Result<ResolvedWorkflow, WorkflowError>; // PR 7
}
pub enum WorkflowError { BelowFloor { floor: (ReviewLevel, DeliveryMode) }, StaleView, LooserNeedsConfirm,
                         DirectPushNeedsConfirm, UnknownCheck(CheckName), UnknownAdapter(AdapterId),
                         IndependentReviewerUnavailable { trusted_adapters: u32 }, TaskTerminal,
                         WaiverNotAllowed { reason: WaiverRefusal }, FormalAckStale, ReviewerUnavailable { adapter: AdapterId }, Store(..) }
pub enum WaiverRefusal { Legacy, ReviewNotAiReview, NotInReview, StaleHead, FewerThanTwoFailedRounds, AlreadyWaivedAtHead }

// PR 8b, agentdock-integrations::git::write
pub async fn remote_matches_registered(git: &Git, worktree: &ScopedPath, remote: &str,
    registered: &str) -> Result<bool, WriteError>;     // normalized compare, never logs the URL
pub async fn remote_default_branch(git: &Git, worktree: &ScopedPath, remote: &str)
    -> Result<Option<String>, WriteError>;              // ls-remote --symref <remote> HEAD
pub async fn push_default_branch(git: &Git, worktree: &ScopedPath, remote: &str,
    default_branch: &str, expected_old: &str, new_sha: &str) -> Result<(), WriteError>;
// argv = push_argv(remote, "<new_sha>:refs/heads/<default_branch>"), never --force / --force-with-lease.
```

Events (all new writers named, CONVENTIONS rule 10 (b)):

| Event | Actor | Accepting rule | Must not follow / must precede |
| --- | --- | --- | --- |
| `workflow.epoch_started{profile_table_version, floor_table_version}` | orchestrator only | at most one per log | precedes every `task.created` carrying `workflow` (W0b) |
| `project.workflow_profile_changed{from?, to: WorkflowSelection, resolved, basis{suggested_profile, profile_table_version, tier_at_write, declaration_digest?}, loosened: bool, direct_push_confirmed: bool}` | user only | W1/W2; rejects `loosened: false` when looser than `from`; rejects `resolved.delivery: direct_push_allowed` with `direct_push_confirmed: false` | — |
| `task.created.workflow: ResolvedWorkflow` | as `task.created` | W0 (required after the epoch), W0b (forbidden before it) | — |
| `task.workflow_tightened{from_digest, to: ResolvedWorkflow}` | user only | W3 no loosening, W4 not terminal, not on `Legacy` tasks | — |
| `task.review_gate_waived{head_sha, reason}` | user only | W6: effective review exactly `ai_review`, not a `Legacy` task, task in `review`, `head_sha` is the current checkpointed head, and at least two `session.review_verdict_recorded{verdict: unparseable}` of distinct review sessions of this task at `head_sha` with `seq < ev.seq` (sessions closed by pause, cancel, a task transition or replacement leave no such event and do not count; every `error` value counts, `denial_limit` included) | at most one per head; satisfies only the `ReviewerMissing` gap of `ai_review` (OQ-9 = B) |
| `check.started.gate?: CheckGate`, `check.finished.output_matches?: [u32]` (PR 6a) | integration (as today) | gate and expectations copied from app-data `checks.json` v2, not from the repo (`checks_v2_not_read_from_worktree`) | — |
| `task.formal_artifacts_recorded{head_sha, changed_formal_paths, changed_code_paths, digest}` (PR 6b) | orchestrator | written with the `verifying` checkpoint | precedes any `task.formal_change_acknowledged` for that head |
| `task.formal_change_acknowledged{head_sha, digest, kind: model_changed \| code_without_model}` (PR 6b) | user only | digest must equal the latest recorded digest for that head | — |
| `session.review_verdict_recorded.slot` (PR 7) | as today | `second_opinion` verdicts never count for `workflow_gates_satisfied` | — |
| `operation.*` with kind `default_branch_push`, T48 (PR 8a) | orchestrator / integration; approval user only | DP1–DP6 (§5 step 8) | at most one per round; never replayed (CONVENTIONS §6 item 3) |

## 5. Implementation steps

1. **PR 0 — ADR-0008.** Records: the profile model and floors (OQ-2 = A); the three workflow origins (`Legacy`, `Snapshot`, `Unreadable`) and the epoch; "AI verdict never approves" restated; the reviewer-failure exits (Rerun, Pick another reviewer, Send back, Cancel, plus the user waiver of OQ-9 = B with its limits); supersedes P8-3 non-goal "review by a different adapter than the user picks" (line 80) for review sessions only; amends the P7-2a push invariant (lines 17–18) to "task branch, or — only for the human-only `default_branch_push` under a `direct_push_allowed` effective workflow — the registered remote's current default branch, fast-forward only"; the delivery scope of D23 (what is and is not enforced; branch protection recommended); CONVENTIONS §6 item 8 note: the default stays per-operation human approval; `default_branch_push` (tier 0, `direct_push_allowed`) can be approved only by a human in any mode and is neither a merge nor a force push; skip-mode approvals of AgentDock's own operations follow ADR-0007 §4 (merge: D10, a coordinator decision; branch and worktree deletion: owner decision 2) (ADR-0007 is added by PR #262); G7 extended to "every workflow dimension only tightens relative to the tier floor". The owner approved it on 2026-12-18 (OQ-3).
2. **PR 1 — contract.** Add the `$defs` and events of §4; `ReviewLevel`/`DeliveryMode` order is documented in the schema description and asserted by a Rust test over an exhaustive `match`. `TaskCreatedPayload` gains the optional `workflow` field and `without_workflow(..)`; PR 1b adds `workflow: None` at the 21 `TaskCreatedPayload { .. }` literal sites (ripple search in §3) and switches `TaskService::create` to `without_workflow(..)`; the required constructor parameter is PR 4a's, which also changes every `without_workflow` caller to `new(.., workflow)`. Fixtures: (a) epoch → register → profile changed (user) → task created with snapshot → tightened; (b) `legacy-t29-no-verdict`: an alpha.0-shaped log (no epoch) whose task reaches T29 without any `session.review_verdict_recorded` — built from the events P8-3c's own tests write (ripple search `accepted_without_pr` in fixtures and tests; reuse an existing fixture if one exists). Mutations (each must make `validate_fixtures.py` fail): actor `policy` on `project.workflow_profile_changed`; actor `orchestrator` on `task.workflow_tightened`; actor `user` on `workflow.epoch_started`; a second epoch; `task.created` without `workflow` after the epoch; `task.created` with `workflow` before the epoch; `task.workflow_tightened` to a looser review level; `resolved.review: none` with `tier_at_write: 2`; `loosened: false` on a looser change; `direct_push_allowed` with `direct_push_confirmed: false`; `formal_change_acknowledged` by `orchestrator`; `task.review_gate_waived` by actor `policy`, by `adapter` and by `orchestrator`; `task.review_gate_waived` while `resolved.review` is `independent_review`; two waivers at one head.
3. **PR 2 — store.** Migration adds `projects.workflow_json` (nullable; `NULL` ⇔ no selection event) and `tasks.workflow_origin` (`legacy` | `snapshot`) + `tasks.workflow_json` (nullable), and a single-row `workflow_epoch(seq)` projection. Projector rules:
   - W0 / W0b epoch discipline (above); W1 user-only for profile change and tighten; W2 floor check against the tier projected **before** this seq (`agentdock_core::workflow::floor`); W3 no task loosening; W4 terminal task and `Legacy` task refuse tighten.
   - W5: for T28/T29 of a non-`Legacy` task, `gates_satisfied(effective(..), facts)` over facts read with `seq < ev.seq`. A `Legacy` task keeps exactly `no_unreconciled_operations`.
   - Read rules: a snapshot row whose JSON fails to parse, names an unknown profile id/version or enum value, or whose digest does not match → `Unreadable` (strictest); `projects.workflow_json` unreadable → strictest selection.
   - W6 (Owner decision 2026-12-18, OQ-9 = B): `task.review_gate_waived` is accepted only from actor `user`, on a non-`Legacy` task whose effective review is exactly `ai_review`, in state `review`, with `head_sha` equal to the head of the latest clean `verifying` checkpoint, and only when at least two `session.review_verdict_recorded{verdict: unparseable}` events (main's event, P8-3b) from **distinct review sessions of this task** carry that `head_sha` (facts read with `seq < ev.seq`). A session closed by pause, cancel, a task transition or replacement writes no verdict event and does not count, so a user cannot manufacture the waiver by pausing twice; a reviewer that crashes inside its turn also leaves no event and so cannot reach the waiver (its exits stay Rerun, Send back, Cancel). Every `error` value counts, `denial_limit` included. W5 treats a valid waiver at the current head as satisfying only the verdict condition (`ReviewerMissing`) for `ai_review`; every other gap (required checks, a stale verdict) still blocks. A waiver for an older head, or under `independent_review` / `formal_model`, is rejected at write time and ignored by W5.
4. **PR 3 — policy library.** Built-in table and `resolve`/`is_looser`/`suggest` (re-exporting core's `floor`, `effective`, `gates_satisfied`); declaration v2 parser in `tier/declaration.rs` (same byte limit 16 KiB, same no-follow open and trust gating as v1; unknown keys still rejected; `formal_paths` and `formal_code_paths` validated as root-relative, no `..`, no absolute, ≤ 32 each). `suggest` maps `protocol_core` evidence with a `.tla` file to `formal`, other tier-4 evidence to `sensitive`, tier 0 and 1 to `solo`; it never returns `direct`.
5. **PR 4a — service, snapshot, epoch.** Bootstrap writes `workflow.epoch_started` once (idempotent: skipped when the projection has an epoch) before the task service accepts commands. `preview` runs P2-10b's assessment and returns suggestion, floor, current selection and effective values with their source (`selected` | `raised_by_tier` | `default_team` | `unreadable`). `set` refuses below floor, stale `shown_digest`, looser-than-current without `confirm_loosen`, and `direct_push_allowed` without `confirm_direct_push`. `TaskService::create` (`tasks/mod.rs`) writes the snapshot through `TaskCreatedPayload::new` (this PR removes `without_workflow` and updates the literal sites) and refuses to create a task whose effective review is `independent_review` or `formal_model` when fewer than two installed adapters pass P3-9 trust (`IndependentReviewerUnavailable`; the dialog offers lowering the project profile down to the floor, with confirmation).
6. **PR 4b — commands and guard.** `task_workflow_tighten` and `task_review_gate_waive` (user command; calls `WorkflowProfileService::waive_review_gate`, which writes `task.review_gate_waived` only when W6's conditions hold and otherwise returns `WaiverNotAllowed{reason}`; `TaskActions` offers "Waive reviewer gate" after two failed reviewer rounds, with a confirmation that names the head; the PR body written by `tasks/pr_phase.rs` lists the waiver as "Review gate waived by the user at `<head_sha>`: `<reason>`"). The `review_proceed_to_pr` (defined by P8-3 in #233, not on main yet) / `review_accept_without_pr` commands call `gates_satisfied` first and return `WorkflowGates { gaps }` without side effect; the store W5 rule is the second wall. With `review: none`, entering `review` launches no reviewer (P8-3c behaviour). `Legacy` tasks skip the pre-check.
7. **PR 6a — `checks.json` v2.**
   - Per check: `gate?: "formal_proof" | "formal_witness" | "formal_mutation" | "formal_conformance"`; `expect_exit_codes?: [i32]` (1..=8 items, default `[0]`); `expect_output?: [{regex, min_matches}]` (1..=8 items; `regex` ≤ 512 chars, Rust `regex` crate with a compiled-size limit, multi-line mode; `min_matches` 1..=10000); `inputs?: [RelGlob]` (≤ 32, worktree files the check reads).
   - Result `passed` iff the exit code is in `expect_exit_codes`, every `expect_output` entry has ≥ `min_matches` matches in the retained stdout, and no runner observation (timeout, cancel, HEAD moved) applies. The runner keeps the **last 1 MiB** of stdout (`runner.rs` 19); if `stdout_truncated` and a count falls short, the entry is unmet (fail closed). Raw exit code and match counts are recorded (`check.finished.output_matches`).
   - Load-time rules for checks with a `gate`: `expect_output` is required (exit codes alone never prove a counterexample or a test count: TLC also exits non-zero on parse and config errors, `run_mutations.sh` 7–11, and `cargo test --test x` exits 0 when a filter matches no test); `inputs` is required and non-empty; every `inputs` glob, and every argv element that is a root-relative path to an existing worktree file, must be covered by the project's effective `formal_paths`, otherwise the whole `checks.json` is refused with the uncovered path named. The rev-1 rule "witness/mutation expecting `[0]` is refused" is removed (the repo's own `run_mutations.sh` exits 0 when every mutant is killed, line 76).
   - Example mapping of the repo's pilot (`docs/verification/tla/README.md` 1–60), to be adjusted to the user's TLC version: `formal_proof` — TLC on `AgentDockApproval.cfg`, exit `[0]`, output contains TLC's "no error has been found" line; `formal_witness` — TLC on `AgentDockApprovalWitness.cfg`, exit codes as observed, output `Invariant \S+ is violated` ≥ 1; `formal_mutation` — `run_mutations.sh`, exit `[0]`, output `^mutation killed` ≥ 4 (the script prints one per mutant, line 40); `formal_conformance` — `cargo test -p agentdock-store --test tla_conformance`, exit `[0]`, output `test result: ok\. [1-9][0-9]* passed` ≥ 1. `inputs` for these: the `.tla`/`.cfg` files, `run_mutations.sh`, `crates/agentdock-store/tests/tla_conformance.rs`. The exact TLC exit codes and message texts are **not** assumed by this packet; `docs/dev/checks.md` says the user copies them from their own TLC output.
   - `docs/dev/checks.md` also states the cost: the pilot proof took 9 min 34 s; formal checks rerun on every `verifying` round and every repair round; the existing limits stay (≤ 16 checks per project, `timeout_secs` ≤ 3600, `checks.md` 40, 45).
8. **PR 6b — formal gate.**
   - Non-vacuity (AGENTS.md Verification): each of the four categories needs ≥ 1 check that **ran on this platform at the checkpointed head** with `passed`; a category whose only checks are excluded by `platforms` is `FormalCategoryMissing`; zero configured formal checks with `review: formal_model` → BLOCKED with "configure TLC checks in checks.json", visible in `TaskActions` with the exits Re-run checks (after the user edits `checks.json`), Send back and Cancel. Loosening a running task is not offered (D3).
   - Change detection at the `verifying` checkpoint uses P7-1's `change_set` against the base checkpoint (`diff.rs` 181; `--name-status`/`--numstat`, already on the wrapper allowlist) — no `ls-tree` or `cat-file -p` (not allowed by the wrapper; `cat-file` allows only `-e`). `changed_formal_paths` = changed paths matching `formal_paths` (renames count both names); `changed_code_paths` = changed paths matching `formal_code_paths`. `digest` = SHA-256 over the sorted list of (path, SHA-256 of the head file read from the clean worktree; bounded ≤ 256 files, ≤ 1 MiB each, no-follow, scope-checked; over the limit → `FormalCategoryMissing` with reason "formal paths too large").
   - Gate: `changed_formal_paths` non-empty → needs `task.formal_change_acknowledged{kind: model_changed}` for that head and digest; `changed_formal_paths` empty and `changed_code_paths` non-empty → needs `{kind: code_without_model}`. The acknowledge dialog shows the diff of the listed files (P7-1) and, for `code_without_model`, says "the code the model describes changed but the model did not". The reviewer brief (#233) includes the same lists.
9. **PR 7 — reviewer roles.** The reviewer adapter comes from the snapshot: `SameAsImplementer` → `adapter_of(task)`; `Adapter(id)` → that adapter (must be installed and pass P3-9 trust; otherwise attention `needs_reply` with exits "Pick another reviewer" (a sideways change is the user command `task_reviewer_set`; it writes `task.workflow_tightened` only if stricter, D13) / Send back / Cancel); `OtherThanImplementer` → the user picks at creation from installed adapters ≠ implementer. Reviewer sessions keep P8-3b rules: fresh, read-only (`builtin.reviewer_read_only`), `reviewer_config` does not inherit `permission_mode` (`review.rs` 170–172), never an agent bypass mode. `independent_review` is satisfied only by a `primary`-slot `mergeable` verdict at the current head from a session whose `adapter_id` differs from every implementation/repair session's `adapter_id` in the task. Second opinion: launched after the primary verdict is parsed, same brief, `slot: second_opinion`; shown next to the primary one; never triggers T27 or satisfies a gate (D14).
10. **PR 8a — direct push contract and store.**
    - `default_branch_push` is added to `HUMAN_ONLY_KINDS` (`lifecycle.rs` 66–71 and `validate_fixtures.py`). P4-8's M3 exception does not cover it, in any mode (Owner decision 2026-12-18, OQ-7 = A; X1).
    - Store rules at `operation.started` with kind `default_branch_push`, all read with `seq < ev.seq`:
      - DP1: the task is in state `pr`.
      - DP2: the task is not `Legacy`, and `effective_delivery(snapshot + task.workflow_tightened, floor(tier at this seq)) == DirectPushAllowed` (`Unreadable` → `pr_required` → refused).
      - DP3: `target.expected_sha` (the new head) equals the head of the task's latest clean `verifying` checkpoint (same pattern as the `git_push` rule, `lifecycle.rs` 1740–1750).
      - DP4: `target.ref == "refs/heads/" + default_branch` from `ProjectRegisteredPayload` (`payload/project.rs` 185–192).
      - DP5: the operation's approval was resolved `approved` by actor `user` (human-only; no policy rule id accepted).
      - DP6: no earlier `default_branch_push` operation in this round.
    - T48 `pr → completed` requires `default_branch_push_succeeded_this_round` and `no_unreconciled_operations`.
11. **PR 8b — direct push execution.**
    - Offered in `TaskActions` in state `pr` only when the effective `delivery` is `direct_push_allowed`, the project has `default_branch` and `remote_origin`, and the gates passed (T28 already happened).
    - `execute_guarded` sequence (P7-2a pattern): `remote_matches_registered(origin, remote_origin)` (normalize both: strip userinfo, lowercase scheme and host, drop a trailing `/` and `.git`, map `git@host:path` to `ssh://git@host/path`; never log either URL) → `push_url_is_fetch_url` (`write.rs` 254) → `remote_default_branch` (`ls-remote --symref origin HEAD`; must equal the registered `default_branch`) → `ls-remote --refs` of the default branch → record `operation.recorded{kind: default_branch_push, target{remote, ref, expected_old_sha, expected_sha}}` (`expected_sha` = the new head, `expected_old_sha` = the remote tip seen by `ls-remote`; the `push_default_branch` parameter `new_sha` maps to `expected_sha`) → host_policy approval (user only; D11) → in the start transaction re-read the snapshot, `task.workflow_tightened`, the current tier floor and the tested head → `operation.started` (store DP1–DP6) → re-run `remote_matches_registered` immediately before spawning push (a mismatch → `operation.failed{effect: none}`) → `push_default_branch` → `operation.succeeded` → T48.
    - Fast-forward: a plain push without `+` or force flags is refused by git when not a fast-forward; `merge-base --is-ancestor` is not on the wrapper allowlist and is not added. A non-FF rejection is recorded as `Rejected` with the hint "the default branch moved; open a PR instead" (also the expected result when two `direct` tasks of one project finish in turn).
    - Refusals (typed errors, no side effect): `DeliveryNotAllowed` (profile or tier raised since creation, legacy or unreadable task), `NoDefaultBranch`, `MirrorRemote`, `PushUrlDiffers`, `RemoteChanged` (origin URL ≠ registered), `DefaultBranchChanged` (remote HEAD symref ≠ registered branch), `UntestedCommit`, `RemoteMoved` (remote head ≠ `expected_old_sha`).
    - Server-side branch protection rejection → `operation.failed{effect: none}`, the task stays in `pr`; the user can still open a PR.
    - Crash after `started` → recovery writes `outcome_unknown`; reconcile is read-only `ls-remote`: remote == `new_sha` → applied; == `expected_old_sha` → not applied; anything else → undeterminable, user decides. Never re-pushed automatically.

### PR 5 — profile dialog limits

`WorkflowProfileDialog` always shows a limits block under the profile list, for every profile (including `direct`) and every approval mode, because the profile cannot see which tasks will run in skip mode. Copy (product text; zh-TW and en-US in `src/i18n/messages.ts`):

| key | zh-TW | en-US |
| --- | --- | --- |
| `workflow.limits.title` | 交付方式與關卡的限制 | Limits of delivery and gates |
| `workflow.limits.body` | 這些設定約束 AgentDock 自己執行的推送，以及「轉 PR」與「不經 PR 完成」。設定為「需要 PR」時，agent 自己執行、被 AgentDock 判定為一般推送的 git push 不會自動核准；強制推送、刪除分支，以及 AgentDock 無法辨識的 git push（例如帶有 -C、-c 等 AgentDock 不解析的 git 選項、推送到網址或路徑，或在任務的工作資料夾以外執行）不在此限。任務處於「略過確認」時，agent 自己執行的下列指令可能會自動核准：強制推送、刪除遠端分支、合併 PR、用 gh api 寫入 GitHub（可以直接更新預設分支）、在「direct」設定下推送到預設分支，以及 AgentDock 無法辨識的指令（包含它無法辨識的 git push）。因此 agent 可能不經 review 或 TLC 檢查，就把變更併進預設分支。 | These settings bind the pushes AgentDock runs itself, and moving a task to a PR or completing it without one. With "PR required", a git push that the agent runs and AgentDock classifies as an ordinary push is not approved automatically; force pushes, branch deletions and git pushes AgentDock cannot recognize (for example with git options AgentDock does not parse, such as -C or -c, to a URL or a path, or run outside the task's working folder) are not covered. While a task is in Skip confirmations, these commands the agent runs itself may be approved automatically: force push, deleting a remote branch, merging a PR, writing to GitHub with gh api (which can update the default branch directly), pushing to the default branch under "direct", and commands AgentDock cannot recognize (including a git push it cannot recognize). The agent can therefore merge a change into the default branch without a review or TLC checks. |
| `workflow.limits.protection` | 建議在 Git 伺服器上為預設分支開啟分支保護，並要求 review。 | Turn on branch protection with required reviews for the default branch on your Git server. |

The copy names only what has a mechanism: the X2 card for a push classified as class `git_push` with source `acp_permission` (P4-8 `skip_acp_git_push_pr_required_asks`; in ask and auto a `git_push` is never auto-approved, P4-7 `exclude_from_auto`), and AgentDock's own push rules (store DP1–DP6, P7-2a); the pushes X2 does not cover (class `force_push`, `branch_delete`, a push the classifier turns into `unclassified`) are named as exceptions in the same sentence, and everything else is written as a limit with "may". The limit tests of §6 (`x2_limit_force_push_and_git_global_option_push_not_covered`, `x2_limit_push_run_outside_worktree_not_covered`, `x2_limit_gh_api_ref_patch_is_external_write`) pin the exceptions. Antigravity: P8-8's sources record no Antigravity counterpart for a review-level or delivery setting (未查證 whether one exists), so the dialog follows P2-10's `PolicyTierDialog` pattern; the Antigravity alignment of this packet's UI is not claimed.

### State × UI exit table (CONVENTIONS §0 rule 10 (c))

Every pause this packet adds has an exit that the user can press; the table is the checklist for PR 4b, 5, 6b, 7 and 8b (all commands are listed in §3 with their rule-8 registrations).

| State / gap | User sees | User presses | Command | Result |
| --- | --- | --- | --- | --- |
| `review`, gap `ReviewerMissing` (no parsed verdict yet) | "Waiting for the reviewer" or the parse failure | Rerun review / Send back / Cancel (P8-3b) | existing review commands | new reviewer session or T-transition |
| `review`, `ai_review`, ≥ 2 failed rounds at this head | the above plus "Waive reviewer gate" | Waive (confirmation names the head and asks for a reason) | `task_review_gate_waive` | `task.review_gate_waived`; the verdict gap clears at that head only |
| `review`, waiver conditions not met (one round, other review level, old head) | no waive button; text says why (`WaiverRefusal`) | the exits above | — | — |
| `review`, `ReviewerNotIndependent`, `IndependentReviewerUnavailable`, reviewer adapter missing | which adapter is missing or not independent | Pick another reviewer / Send back / Cancel | `task_reviewer_set` (PR 7), existing commands | `task.workflow_tightened` only if stricter (D13), or a transition |
| `review`, `VerdictStale` | "The verdict is for an older head" | Rerun review / Send back / Cancel | existing review commands | new verdict or a transition |
| `review`, `RequiredCheckMissing` / `RequiredCheckNotRunHere` | the check and why | Re-run checks (after editing `checks.json`) / Send back / Cancel | existing check commands | new check run |
| `review`, `WorkflowUnreadable` | "This task's workflow cannot be read (downgrade?)" | Send back / Cancel (or upgrade) | existing commands | transition |
| `review`, `FormalCategoryMissing` / `FormalExpectationNotMet` | which of the four categories | Re-run checks / Send back / Cancel | existing commands | new run |
| `review`, `FormalChangeUnacknowledged` or `FormalCodeChangedWithoutModel` | the diff of the listed files | Acknowledge (names head and digest) / Send back / Cancel | `task_formal_ack`, existing commands | `task.formal_change_acknowledged`; if the head changes afterwards the ack no longer matches and the dialog returns for the new digest |
| `pr`, effective delivery `direct_push_allowed` | "Push to default branch" with remote and branch | Push (approval) / Open PR | `task_default_branch_push` (PR 8b) / existing PR command | `operation.*`, T48 |
| `pr`, refusals (`DeliveryNotAllowed`, `RemoteChanged`, `DefaultBranchChanged`, ...) | the typed reason | Open PR instead / Cancel | existing PR and cancel commands | — |

## 6. Tests to write first

Core and policy library (PR 1, PR 3), each a named test:

- `resolve_never_below_floor`: exhaustive over tier (5) × built-in profile (5) × tier read failure (yes/no: a failure is tier 4) × declaration (none or v2 with each of the 5 profiles = 6) — 300 combinations, `assert_eq!(count, 300)` (a passing `cargo test` does not show stdout); `resolve(..).review >= floor(tier).0` and `.delivery >= floor(tier).1`.
- `tighten_sequences_never_loosen` (proptest over sequences of tier changes, selections and `task.workflow_tightened`): the effective value is monotone under tightening and never below the floor of the tier at each step.
- `resolve_is_idempotent` and `resolve_monotone_in_tier`.
- `suggest_never_returns_direct` (every tier, every declaration).
- `declaration_v2_cannot_loosen`: v2 `profile: direct` with detector tier 2 → suggestion stays `team`, UI state "declaration looser, ignored".
- `declaration_v2_rejects_unknown_keys`: `workflow.checks`, `workflow.reviewer`, `workflow.push_target`, `workflow.approval_mode` → whole declaration invalid.
- `declaration_v2_formal_paths_escape`: `../x.tla`, `C:\x.tla`, `/abs.tla`, `a/**/../../b` → invalid (both path lists).
- `effective_legacy_is_none`, `effective_unreadable_is_strictest`.
- X2 input (fail closed): `effective_delivery_legacy_is_pr_required`, `x2_input_legacy_is_pr_required`, `x2_input_unreadable_is_pr_required`, `effective_delivery_read_failure_is_pr_required`, `effective_delivery_snapshot_direct_at_tier0_is_direct` (precondition for the others).
- X2 limits, stated as tests so that `workflow.limits.body` and ADR-0008 §6 stay true (PR 8a, real `classify` and `ApprovalService`, task in skip, `delivery_pr_required == true`): `x2_limit_force_push_and_git_global_option_push_not_covered` (precondition: `git push origin HEAD:main` run in the worktree is class `git_push` and shows a card; then `git push --force origin HEAD:main` is class `force_push` and is approved, `git push --delete origin b` is class `branch_delete` and is approved, `git -C <the worktree itself> push origin HEAD:main` is `unclassified` (reason "git selects another repository", `classify/rules.rs` 2045) with `paths_unchecked == false` and is approved, and `git -c k=v push origin HEAD:main` is `unclassified` (2046) with `paths_unchecked == false` and is approved); `x2_limit_push_run_outside_worktree_not_covered` (precondition: `git push origin HEAD:main` with `rawInput.cwd` set to the worktree is class `git_push` and shows a card; then the same command with `rawInput.cwd` set to a directory outside the worktree, the user's project folder, is `unclassified` ("path not allowed by the workspace scope", `classify.rs` 2335–2341) with `paths_unchecked == false` and is approved); `x2_limit_gh_api_ref_patch_is_external_write` (`gh api -X PATCH repos/o/r/git/refs/heads/main -f sha=<sha>` and `gh api -X PUT repos/o/r/contents/a -f branch=main` are class `external_write` and are approved; precondition: the same PATCH with `-F force=true` is class `force_push`).

Store (PR 2), adversarial:

- `legacy_t29_without_verdict_replays_identically` (executable form): a one-off dump script, run on base `ec321a4` (SHA written in the PR description), writes `crates/agentdock-store/tests/golden/legacy-t29-no-verdict.dump.json`: only tables and columns that exist on main, rows ordered by primary key, stable JSON, committed. The new test replays fixture `legacy-t29-no-verdict` on the new projector, dumps the **same tables and columns**, and compares the bytes with the golden file; it also asserts the new column `tasks.workflow_origin == 'legacy'`, that T29 is accepted, and that append and `rebuild_projections` give the same dump (precondition: the golden file is not empty and contains the T29 transition). New columns are excluded from the comparison by construction, so a migration cannot make the comparison impossible.
- `legacy_task_t28_keeps_main_conditions` (no verdict, no snapshot, before the epoch → accepted).
- `task_created_without_workflow_after_epoch_rejected`, `task_created_with_workflow_before_epoch_rejected`, `second_epoch_rejected`.
- `task_workflow_unparseable_reads_strictest`, `task_workflow_unknown_profile_version_reads_strictest`, `task_workflow_digest_mismatch_reads_strictest` (row edited in the test DB; T29 refused with `WorkflowUnreadable`).
- `project_workflow_unknown_profile_reads_strictest` (new task snapshots strictest values).
- `profile_change_by_policy_actor_rejected`, `profile_change_by_agent_text_rejected` (actor `adapter`).
- `profile_below_floor_rejected` at tier 2 (`review: none`), and at tier 1 (`direct_push_allowed`; only tier 0 may have `direct_push_allowed`, OQ-1 = A).
- `direct_profile_without_confirmation_rejected`.
- `task_tighten_looser_rejected`, `task_tighten_after_completed_rejected`, `task_tighten_on_legacy_rejected`.
- `t28_without_verdict_rejected_when_ai_review`, `t28_with_stale_verdict_rejected`, `t28_with_same_adapter_verdict_rejected_when_independent`, `t28_with_second_opinion_only_rejected`.
- `review_gate_waived_by_policy_actor_rejected`, `review_gate_waived_with_one_failed_round_rejected` (precondition: the same event after two `unparseable` verdicts from two distinct review sessions at the head is accepted), `review_gate_waived_with_two_paused_reviewers_rejected` (two review sessions closed by pause, no verdict events; precondition: the unparseable-verdict version of the same log is accepted), `second_verdict_from_same_review_session_rejected_by_store` (events.md allows one `session.review_verdict_recorded` per reviewer session, so a waiver cannot be built from one session twice; precondition: a verdict from a second session at the head is accepted), `review_gate_waived_under_independent_review_rejected`, `review_gate_waived_for_old_head_ignored_by_w5`, `t28_with_waiver_still_needs_required_checks`, `t28_with_waiver_accepted_when_only_verdict_missing`.
- `tier_raised_after_creation_clamps_gate`: task created at tier 0 with `direct`, user raises tier to 2 → T28 needs a verdict.

Orchestrator (PR 4a/4b): `epoch_written_once_before_first_task`, `no_production_caller_of_without_workflow` (precondition: a planted literal in a non-test file and in `src/bin/` makes it fail), `project_profile_change_does_not_alter_running_task` (PR 4a; D31: a running task keeps its snapshot; precondition: a task created after the change takes the new profile), `create_sensitive_task_with_one_trusted_adapter_refused`, `review_proceed_with_gap_has_no_side_effect`, `waive_review_gate_command_writes_event_only_when_w6_holds` and `task_review_gate_waive_registered` (rule-8 `COMMANDS` test); PR 6b `task_formal_ack_registered`; PR 7 `task_reviewer_set_registered`. Cross-packet pair with P4-8 (PR 8a, once both exist): skip mode with `pr_required` shows a card for an agent `git push` and approves AgentDock's own task-branch push (`x2_agent_push_asks_host_push_approves`; precondition: in a tier-0 `direct` project the same agent push is approved, which shows that the value comes from `effective_delivery` and not from the alpha.2 constant).

UI (PR 5, Vitest): `profile_dialog_shows_delivery_limits_both_locales` (the three `workflow.limits.*` keys render in zh-TW and en-US; precondition: they also render with `direct` selected), `looser_profile_needs_second_confirmation`, `direct_requires_checkbox_naming_remote_and_branch` (the checkbox label contains the registered remote and default branch; saving without it is disabled).

Checks v2 and formal gate (PR 6a/6b):

- `checks_v2_not_read_from_worktree` (PR 6a: a `checks.json` placed in the worktree and in the repository root is not read; precondition: the app-data file with the same check name is read).
- `formal_gate_label_says_checks_passed_not_verified` (PR 6b UI: the gate label is "TLC checks passed"; the string "verified" does not occur in the gate i18n keys; precondition: a failing gate renders "TLC checks failed").

- `formal_check_without_expect_output_refused_at_load`, `formal_check_without_inputs_refused_at_load`, `formal_input_outside_formal_paths_refused_at_load`, `formal_argv_path_outside_formal_paths_refused_at_load`.
- `witness_tlc_parse_error_not_counted` (exit in list, no violation line → not passed).
- `mutation_script_exit_zero_with_kills_passes` (rev-1 contradiction removed) and `mutation_script_exit_zero_without_kill_lines_fails`.
- `conformance_zero_tests_fails` (`running 0 tests` / `0 passed` → unmet).
- `truncated_stdout_short_count_fails`.
- `formal_category_missing_blocks` (each of the four removed in turn → BLOCKED; also the mutation evidence for the category check).
- `formal_platform_excluded_is_missing_not_passed`, `required_check_excluded_by_platform_is_gap`.
- `formal_change_requires_ack`, `formal_ack_for_old_head_not_accepted`, `code_changed_without_model_requires_ack`, `script_changed_requires_ack` (editing `run_mutations.sh` under `formal_paths` → ack needed).
- `formal_paths_symlink_not_followed` (Unix symlink; Windows junction, **Windows-only (CI)**).

Direct push (PR 8a store, PR 8b execution), adversarial:

- Store: `default_branch_push_started_in_review_rejected` (DP1), `default_branch_push_started_when_pr_required_rejected` (DP2), `default_branch_push_started_on_legacy_task_rejected`, `default_branch_push_started_on_unreadable_task_rejected`, `default_branch_push_started_new_sha_not_tested_head_rejected` (DP3), `default_branch_push_started_ref_not_default_branch_rejected` (DP4), `default_branch_push_started_policy_approval_rejected` (DP5; actor policy with any rule id, including P4-8's skip rule id), `default_branch_push_started_second_in_round_rejected` (DP6), `default_branch_push_is_human_only`.
- Execution: `direct_push_refused_when_profile_pr_required` (command called directly, UI bypassed); `direct_push_refused_after_tier_raised_between_approval_and_start` (assert no git process spawned with the fake git recorder); `direct_push_remote_url_changed_refused` (origin set to another URL after registration → `RemoteChanged`, no push spawned; both URLs in the fixture carry userinfo, and the captured log contains neither URL); `direct_push_remote_url_changed_after_started_fails_without_push`; `direct_push_default_branch_changed_refused` (`--symref` reports another branch); `direct_push_untested_commit_refused`, `direct_push_mirror_remote_refused`, `direct_push_push_url_differs_refused`, `direct_push_never_uses_force_flags` (argv assertion), `direct_push_remote_moved_refused`, `direct_push_non_ff_rejection_reported`.
- `direct_push_crash_after_started_not_replayed` (recovery → `outcome_unknown`; reconcile applied / not applied / undeterminable).
- `push_ref_still_refuses_default_branch` (regression: the old function keeps `NotTaskBranch`).
- Wrapper: `ls_remote_symref_allowed`, `ls_remote_other_flags_still_refused` (`--upload-pack`, `--exec`).

Reviewer roles (PR 7): `reviewer_other_adapter_launched_read_only`, `reviewer_adapter_missing_pauses_with_exits`, `second_opinion_blocking_does_not_send_back`.

Mutation evidence required in each PR description (script in the PR, results pasted): at least — remove the floor clamp in `resolve`; treat `Unreadable` as `team`; drop W0; apply W5 to `Legacy` tasks; remove W1 actor check; remove W5; accept `slot: second_opinion` in the independence check; ignore `expect_output` in `passed`; skip the `inputs ⊆ formal_paths` load check; drop DP2, DP4 or DP5; accept `task.review_gate_waived` under `independent_review`; remove `default_branch_push` from `human_only_kind`; drop the remote URL compare; let `push_default_branch` accept a non-default ref. Each mutant must be killed by a named test.

## 7. Acceptance commands and expected results

Baseline (CONVENTIONS §8): `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `npm run typecheck`, `npm test`, `npm run build`, `python -B -I docs/contracts/validate_fixtures.py`, `python -B -I docs/tasks/lint_packets.py`. Plus:

- `cargo test -p agentdock-core workflow` and `cargo test -p agentdock-policy --test workflow_profile` → all pass; the exhaustive floor test asserts `count == 300`.
- `cargo test -p agentdock-store --test workflow_profile` → all pass, including `legacy_t29_without_verdict_replays_identically` (equal to the golden dump).
- `cargo test -p agentdock-integrations --test checks_v2` and `cargo test -p agentdock-orchestrator --test formal_gate --test default_branch_push --test review_roles` → all pass; the test log shows a non-zero test count for each target.
- CI (Linux and `windows-latest`): `default_branch_push` tests run against the fake git recorder; argv, call order and "no push spawned" are asserted.
- Manual (owner machine, Windows; a local bare remote cannot be used because the P5-1 wrapper sets `protocol.file.allow=never`, `git.rs` 324): the owner creates a disposable private GitHub repo with a default branch and no branch protection; register it as a tier-0 project, choose `direct` (with the explicit checkbox), one check; finish a task; "Push to default branch" asks once. Evidence to paste into the PR: `git ls-remote <url> refs/heads/<default>` before and after (after = tested SHA), the event-log excerpt for the operation and T48, the AgentDock commit SHA and the git version. Then: (a) raise tier to 2 → the button is gone and the command refuses with `DeliveryNotAllowed`; (b) in another task, `git remote set-url origin <other repo>` in the worktree → `RemoteChanged`, `ls-remote` of the other repo unchanged; (c) change the repo's default branch on GitHub → `DefaultBranchChanged`. Delete the disposable repo afterwards (owner action).
- **Windows-only (CI)**: `formal_paths_symlink_not_followed` (junction variant), long-path formal file hashing.

## 8. Spec references and porting sources

- P2-10 (`docs/tasks/P2-10-project-policy-tier.md` 18–40), `docs/architecture/project-policy-file.md` 9–72, `crates/agentdock-policy/src/tier.rs` 80–107, `builtin_tier_rules.json` 6–84.
- P8-3 (`docs/tasks/P8-3-orchestrator-local-phases.md` 31–38, 67–80, 151, 390–); `docs/contracts/state-machines.md` 104–133; ADR-0002 PRL-1..4 (`docs/decisions/0002-source-reuse.md` 150–153).
- P7-2a (`docs/tasks/P7-2-commit-push-pr.md` 17–18, 26–27, 72, 125–128); `crates/agentdock-integrations/src/git/write.rs` 39, 247–275, 399–432; `crates/agentdock-integrations/src/git.rs` 48–70 (supported surface), 321–324 (`protocol.*.allow=never`), 2580–2597 (`cat-file -e`, `ls-remote --refs` only); `crates/agentdock-integrations/src/git/diff.rs` 181 (`change_set`).
- `crates/agentdock-store/src/projector/lifecycle.rs` 66–71 (`human_only_kind`), 1740–1750 (`git_push` checkpoint rule).
- `docs/dev/checks.md` 7–60; `crates/agentdock-integrations/src/checks/runner.rs` 19–20 (retained output); `docs/verification/tla/README.md` 1–60; `docs/verification/tla/run_mutations.sh` 7–11, 40, 76; `crates/agentdock-store/tests/tla_conformance.rs` 1–15; AGENTS.md "Verification and code quality".
- `docs/contracts/schema/agentdock.schema.json` 201–204 (`SessionRole`), 317 (`PolicyClass`), 350 (`OperationKind`).
- CONVENTIONS §2 (crate dependency direction).
- P4-8 (`docs/tasks/P4-8-approval-modes.md`, PR #262: D2, D3, D10, M3, decision table; O1–O15 decided 2026-12-18 and 2026-12-19) — referenced only; X1/X2 are already written into it.
- No third-party source is ported.

## 9. Dependencies

No new third-party crate. `regex` is added to `agentdock-integrations` (already a dependency of `agentdock-core`, version 1.13.2 in `Cargo.lock`; CONVENTIONS rule 2 (b)). `proptest` is already a dev-dependency of `agentdock-store`. `globset` is not used.

## 10. Model tier (honest)

PR 1, 2, 3, 4a, 4b, 6a, 6b, 7, 8a, 8b: strong model to implement and review (contract, store guard, legacy replay, event ordering, push safety, vacuity rules). PR 0, 5: standard model to implement, strong model to review. PR 2, 6a and 8a/8b are the highest-risk PRs.

## 11. Common mistakes and pitfalls

- Treating a `mergeable` verdict as approval. It only satisfies a precondition of the user's T28/T29.
- Treating `task.review_gate_waived` as a verdict or letting it clear any gap other than the `ai_review` verdict condition at its own head.
- Reading a task without a snapshot as `team`. Before the epoch it is `Legacy` (main's rules); after the epoch it is `Unreadable` (strictest). Never a default in between.
- Giving `TaskCreatedPayload` a `Default`, or leaving `without_workflow` in place after PR 4a (it exists only for PR 1b–3 and is removed by PR 4a); and a `TaskCreatedPayload { .. }` literal in non-test code (the field is `pub`). The payload **field** stays `Option` because old events have none.
- Deriving a delivery decision from `effective(..)` (it returns `None` for `Legacy`); use `effective_delivery`, which fails closed.
- Clamping only at write time. A tier raise after the write must still raise the effective value at read time (and a tier lowered later must not lower an explicit stricter selection).
- Reading the profile from the worktree or trusting the declaration's `profile` when it is looser.
- Letting `checks.json` v2 come from the repository. It stays in app data (`checks.md` 7–9). In skip mode this depends on P4-8 O11 (writes under AgentDock's data directory are refused when AgentDock can see the path, P4-8 M-21) and is limited by P4-8 O12 (a command the classifier cannot recognize is approved and can change the file); if O11's scope shrinks, re-check this gate. Formal model files, scripts and the conformance test are in the repo by nature; that is why their declared `inputs` and root-relative argv paths must be under `formal_paths` and changes to those files need the user's acknowledgement (files a check reads without declaring them are not covered, see Risks).
- Counting a check as passed on exit code alone, counting a `platforms`-excluded check, or counting a test target that ran zero tests.
- Reusing `push_ref` for the default branch by loosening `is_task_branch`. Add a separate function so the old guarantee keeps its regression test.
- Trusting `origin` because the push URL equals the fetch URL. Both can point at another repo; compare with the registered `remote_origin`.
- Using `--force-with-lease` "to be safe": it is a force flag and the grep test forbids it.
- Claiming `pr_required` stops every push, or that the gates stop every merge. In skip mode they do not stop an agent's unrecognized program, a `git push` the classifier turns into `unclassified` (for example one with `git -C`, `git -c` or `--git-dir`, whatever directory it names, or an ordinary one run from a directory outside the worktree), force push, `gh api` write to GitHub (`external_write`, which can update the default branch directly), PR merge, ref deletion, or (in a `direct` project) its own push (D23); the gates bind only AgentDock's T28 / T29.
- Forgetting that P2-10b and #233 are prerequisites of PR 4a: without them PR 1–3 are inert and `team` tasks would wait for a reviewer that never launches.
- Writing P4-8's `project.approval_mode_changed` from this packet. Never; at most preselect it in P4-8's own dialog after P4-8 merges (D15).

## 12. Reviewer checklist

- [ ] Every new event has a named actor rule, and the store rejects non-user writers for user events (tests named in §6).
- [ ] `Legacy` replay equals the committed golden dump (generated on the named base SHA, same tables and columns); W5 never applies to `Legacy`.
- [ ] After the epoch, a missing or unreadable snapshot is rejected (write) or strictest (read), never `team`.
- [ ] `resolve` cannot produce a value below `floor(tier)`; the exhaustive test reports 300 combinations.
- [ ] T28/T29 are refused by the store, not only by the command, when a gate is missing (a test appends the transition directly).
- [ ] No code path treats an agent verdict, agent text or a second-opinion verdict as satisfying a gate.
- [ ] `task.review_gate_waived` is user-only, `ai_review` only, needs two `unparseable` review verdicts from distinct sessions at the current head (paused sessions do not count), has a command, a `TaskView` field, a chip and a PR-body line, and appears in the state × UI exit table.
- [ ] Formal gate: four categories, each with a run at the checkpointed head on this platform; output expectations required; every input under `formal_paths`; code-without-model acknowledged per head.
- [ ] Direct push: human-only kind; DP1–DP6 in the store; registered remote URL and default branch re-checked; separate function; FF only; no force flags; no replay; reconcile read-only.
- [ ] The delivery-scope notice (D23: force push, `gh api` writes (`external_write`), `direct` projects, PR merge, ref deletion, unrecognized programs and pushes the classifier turns into `unclassified`, gates bind only T28 / T29) is in ADR-0008 §6 and in the profile dialog (`workflow.limits.*`, `profile_dialog_shows_delivery_limits_both_locales`); X1/X2 are reflected in the P4-8 packet (PR #262) or listed as pending sync; X2's input is fail closed (`effective_delivery`).
- [ ] Every user-facing pause of this packet has a row in the state × UI exit table, with a command and rule-8 registration.
- [ ] Mutation results are in the PR description and every listed mutant is killed.
- [ ] P4-8's owner decisions (O1–O15) are not decided anywhere in this packet.

---

# Owner decisions (2026-12-18, "全部照建議"; OQ-12 row 15 on 2026-12-19)

| ID | Decision (Owner decision 2026-12-18) | Where it lands |
| --- | --- | --- |
| OQ-1 | **A**: only tier 0 may push directly to the default branch; a tier-1 project never can. | §1 floor table (tier 1 `pr_required`), DP2, `profile_below_floor_rejected`; binds `delivery` and `default_branch_push`; agent commands: ADR-0008 §6 |
| OQ-2 | **A**: tier floors and suggested profiles as drafted; tier 3 / 4 floor is `ai_review`, suggested profiles are stricter. | §1 tables, `resolve_never_below_floor` |
| OQ-3 | ADR-0008 approved (supersedes P8-3's non-goal for review sessions; amends P7-2a's push invariant for the human-only `default_branch_push`; states the delivery scope of D23; with it the owner approved the draft's X2 "asks when `pr_required`"; the card shape was decided in round 2, O9, README item 43). | `docs/decisions/0008-workflow-profiles-and-default-branch-push.md` |
| OQ-4 | ADR-0009 approved, **A**: show used % only, never `remaining`. | `P3-14-provider-usage-quota.md` |
| OQ-5 | Hide Claude's quota until the terms are clarified. | `P3-14-provider-usage-quota.md` |
| OQ-6 | **A**: V1 shows "Not reported by this agent" for agents that do not report quota over ACP. | `P3-14-provider-usage-quota.md`, §0 interpretation (3) |
| OQ-7 | **A**: `default_branch_push` can only ever be approved by a human, in every approval mode. | HUMAN_ONLY_KINDS, DP5, X1 |
| OQ-8 | The schedule as drafted: alpha.2 = ADR-0008 / ADR-0009 docs, P3-14 B0–B1, P8-8 C1, C2a, C2b, C3; everything else V1. | §2 schedule table |
| OQ-9 | **B**: add the user-only `task.review_gate_waived{head_sha, reason}` with the drafted conditions (effective review exactly `ai_review`, ≥ 2 reviewer rounds at this head without a parsed verdict (the exact definition is D30, a coordinator decision); shown on the task and in the PR body; `independent_review` and `formal_model` stay unwaivable). | §1, §4 events, §5 steps 3 and 6, §6 tests |
| OQ-10 | **A**: no worktree dimension in the profile; one worktree per task as today; #37 stays V1. | §1 non-goals |
| OQ-11 | All three interpretations confirmed: "自動…設計各自的policy" = AgentDock suggests, the user confirms; "在一個專案讓它們協作" = parallel tasks with different adapters plus cross-adapter reviewer and advisory second opinion, delegation V2; "都能看到額度" = only agents that report quota over ACP in V1. | §0 |
| OQ-12 | **A**: keep every deviation from Antigravity of P8-8 §1 "Deviations": rows 1–14 (the draft's rows, 2026-12-18); row 15 (review group, added after review round 1) accepted for alpha.2 on 2026-12-19 ("alpha.2 先接受"). | `P8-8-multi-project-navigation.md` |
# Decisions taken by the coordinator (協調者代決，待擁有者確認; technical, can be overturned)

| ID | Decision | Reason |
| --- | --- | --- |
| D1 | Profiles are built-in presets plus per-project fields (`extra_required_checks`, roles, `formal_paths`, `formal_code_paths`); no user-defined profiles before V2 | Smallest monotone design |
| D2 | Effective = per-dimension max(selection, tier floor), enforced at write (reject) **and** at read (clamp) | A tier raise after the write must still tighten |
| D3 | Task snapshot at creation; project changes affect new tasks only; running tasks can only be tightened by a user event | Same as P4-8 D2; no surprise loosening mid-task |
| D4 | **(rev 2)** Three task origins: `Legacy` (before `workflow.epoch_started`; main's conditions only, byte-identical replay), `Snapshot`, `Unreadable` (strictest). A project without a selection uses `team` clamped by the floor; an unreadable project selection is strictest. Rev 1's "old data = `team`" is withdrawn | `team` is stricter than today; treating old data as `team` broke replay; reading gaps as `team` loosened tier-3/4 tasks |
| D5 | `review: none` reuses P8-3c's "no reviewer, user decides" path; no new task state | Avoids a state-machine change |
| D6 | Gate check lives in the store as T28/T29 condition `workflow_gates_satisfied` (non-legacy tasks); the command pre-checks for a typed error | Privileged decisions in Rust at the authority |
| D7 | TLA+ is a check gate with four categories, each needing a run at the head on this platform whose exit code **and output** met the expectation; missing = BLOCKED | AGENTS.md non-vacuity; exit codes alone are ambiguous |
| D8 | **(rev 2)** `checks.json` v2 adds `gate`, `expect_exit_codes`, `expect_output` (required for formal checks), `inputs` (required, ⊆ `formal_paths`); the rev-1 "never expect 0" rule is removed; TLC codes and texts are the user's to configure | Removes the contradiction with `run_mutations.sh`; closes the "agent edits the check script" gap |
| D9 | Declaration v2 may only add `profile` (stricter only), `formal_paths` and `formal_code_paths`; never commands, reviewers, push targets or approval modes | Repo content is untrusted; extra paths only add acknowledgements |
| D10 | Direct push: new human-only kind `default_branch_push`, separate `push_default_branch`, FF-only plain push, tested commit, `pr → completed` (T48) without waiting for CI | Keeps P7-2a's old guarantee and test intact |
| D11 | `default_branch_push` is host_policy, human-only (DP5, `HUMAN_ONLY_KINDS`), outside every auto-approve path; an agent-initiated push stays class `git_push` | No new auto-approval path |
| D12 | Worktree isolation is not a profile dimension in this draft (Owner decision 2026-12-18, OQ-10 = A) | Per-task isolation already exists |
| D13 | **(rev 2)** `independent_review` = `primary` verdict at head from a **different adapter** than every implementation/repair session; UI and docs say "different agent program", not "different provider"; vendor/model comparison is V2. A sideways reviewer change is its own user command | opencode can run Claude models; the implementation compares `adapter_id` |
| D14 | Second opinion is advisory in V1 (shown, never T27, never a gate) | A required second opinion needs a merge rule for conflicting verdicts |
| D15 | The profile never writes the approval mode; after P4-8 merges, the profile dialog may preselect P4-8's own dialog | One writer per value; P4-8 O1–O15 are decided by the owner (2026-12-18 and 2026-12-19) and not rewritten here |
| D19 | `max_repair_rounds` and `max_parallel_tasks` stay global | Keeps the profile small |
| D20 | Three packet files (P2-11, P3-14, P8-8); ADR-0008 and ADR-0009 | Independent schedules and reviewers |
| D21 | Packet body in English with a 繁中摘要 (CONVENTIONS line 28); the revision log is in zh-TW | Convention for packets |
| D22 | **(new)** `suggest` never returns `direct`; `direct_push_allowed` needs an explicit checkbox and the store rejects it without `direct_push_confirmed` | A docs-only repo detected as tier 0 must not enable direct push by clicking through |
| D23 | **(new)** Delivery scope: store-enforced for AgentDock's own pushes; an agent's own recognized `git push` shows a card in skip mode when `pr_required` (X2 to P4-8, fail-closed input, task-branch push by AgentDock unaffected); force push, `gh api` writes to GitHub (`external_write`), `direct` projects, an agent's PR merge and ref deletion, unrecognized programs and a `git push` the classifier turns into `unclassified` (for example one with `git -C`, `git -c` or `--git-dir`, whatever directory it names, or an ordinary one run from a directory outside the worktree) in skip mode are not stoppable (O8 for force push and for an agent's push to the default branch in a `direct` project; owner decision 2 for its push to another branch there, because X2 does not apply, and for `external_write`, PR merge and ref deletion; O12 for `unclassified`), and the gates bind only AgentDock's T28 / T29 — disclosed in ADR-0008 §6 and the profile dialog (PR 5) with a branch-protection recommendation. X2 (the card, not a refusal) is an owner decision (README item 43); the limit to `source == acp_permission` and class `git_push` is a coordinator reading | Both remedies of review item 6, because either alone leaves a gap |
| D24 | **(new)** The legacy boundary is an event (`workflow.epoch_started`) rather than a migration-time seq stored outside the log | Replay from the log alone stays deterministic; old fixtures without the event stay `Legacy`; a fresh DB gets the epoch before its first task |
| D25 | **(new)** Formal change detection uses P7-1 `change_set` plus head-file digests, not base-file hashing from git objects | The wrapper allows `cat-file -e` only and no `ls-tree`; no wrapper widening needed |
| D26 | **(new)** Remote checks: normalized origin URL equals registered `remote_origin` before the start transaction and again before spawning push; default branch confirmed by `ls-remote --symref` (wrapper gains that one flag) | Origin is in shared `.git/config`, writable by any agent of the project |
| D27 | **(new)** Creating an `independent_review`+ task with fewer than two trusted adapters is refused | Avoids tasks whose only exit is Cancel |
| D28 | **(new)** PR 4 split into 4a/4b and PR 6 into 6a/6b to stay near ~400 lines | Review size |
| D29 | **(round 1, corrected in round 2)** PR 1b adds the optional field, `workflow: None` at the 21 literal sites and the switch of `TaskService::create` to a named transitional constructor `without_workflow`; the required constructor, the epoch writer and the removal of `without_workflow` land together in PR 4a | Main must keep creating tasks between PR 2 and PR 4a |
| D30 | **(round 1)** W6 counts `session.review_verdict_recorded{verdict: unparseable}` from distinct review sessions at the head; paused or replaced sessions do not count | Uses main's event; the user cannot manufacture a waiver |
| D31 | **(round 1)** A project-level tightening does not reach a running task (deviation from ADR-0002 PRL-4, recorded in ADR-0008 and on PRL-4); the other direction considered: make the effective value `max(snapshot, tightened, current project selection, floor)` so a project tightening applies at once | Gates must not change under a review already in progress; the user can tighten a task by hand and a tier raise applies immediately |

# Risks

- **Prerequisite chain.** P2-11 has no runtime effect until PR 4a, which needs P2-10b PR 1–2 and #233; the README says so.
- **`team` is stricter than today** for projects that never choose a profile, once PR 4a ships. Tasks created after the upgrade need a parsed verdict for T28/T29 (exits in §1; OQ-9 = B). Release notes must say so.
- **Downgrade** after PR 4a: an older build reading newer snapshots marks those tasks `Unreadable` (strictest); they can be sent back or cancelled, or finished after upgrading again.
- **Formal gate gives false comfort.** Passing the four categories proves the configured runs behaved as expected at this head and that changes to their declared `inputs` and root-relative argv paths were acknowledged, not that the model matches the code. UI wording: "TLC checks passed", never "verified". Files a check reads but `inputs` does not list (e.g. Cargo manifests that affect the conformance test build) are outside the acknowledgement.
- **Remote race.** Between the last URL check and the push process, another task's agent could change `origin` in the shared `.git/config`. The second check narrows the window; it does not close it. Considered alternative: push to the registered URL directly instead of the remote name (needs wrapper support for URL remotes and re-validating `protocol.*` rules); not chosen for V1.
- **Delivery is not total** (D23): in skip mode an agent's force push, its push in a `direct` project, its `gh api` write to GitHub (`external_write`, which can update the default branch directly), its PR merge, its ref deletion, a `git push` the classifier turns into `unclassified` (for example one with `git -C`, `git -c` or `--git-dir`, whatever directory it names, or an ordinary one run from a directory outside the worktree) and a push through an unrecognized program are approved, and the gates bind only AgentDock's T28 / T29. Server-side branch protection with required reviews is the only complete wall.
- **Reviewer from another adapter sees the code.** Sending a diff to a second adapter (possibly another vendor) is a data-sharing decision per project; the profile dialog states which adapter receives the brief.
- **Direct push bypasses PR-based protections.** A misclassified tier-0 project is the main exposure; tier 0 needs user confirmation (P2-10), `direct` needs an explicit checkbox (D22), and the button disappears when the tier rises.
- **P4-8 coupling.** X1/X2 are written into the P4-8 packet (PR #262). If P4-8's code merges without them, skip mode could approve agent pushes under `pr_required`, and M3 could reach `default_branch_push` if PR 8a forgot the human-only kind (the DP5 test covers the latter). X2 shows a card instead of approving or refusing, and the limits of §1 apply (force push and an agent's push to the default branch in a `direct` project: owner decision O8; its push to another branch there: X2 does not apply, owner decision 2); X2 is owner decision O9 (2026-12-18); only the reading of X2 as source `acp_permission` and class `git_push` is the coordinator's (README item 43 (c)).
- **Known gaps of the formal gate (not adopted in this packet).** A `formal_witness` example runs one TLC invocation per config, and TLC stops at the first violated invariant (`docs/verification/tla/README.md` 58–60), so one invocation proves only that one of several witnesses is reachable; one check per witness is the recommended form, not enforced. An argv of the shape `bash -c <script>` is not covered by the `inputs ⊆ formal_paths` check; the rule "argv must not be a shell string" is not added here. Both are reviewer-checklist items for PR 6b.
- **Waiver confirmation (not adopted as a rule).** W6 counts `denial_limit` and every `unparseable` error as a failed round, so an implementer can plant a prompt injection that makes the reviewer produce no verdict; only the user can waive. The confirmation dialog should show the error kinds of the two failed rounds and say that a reviewer failure can be caused by an injection (PR 4b UI; no store rule).
- **Size.** PR 1 (schema, validator, events, core types, contract.ts, two fixtures) and PR 2, PR 6a and PR 8b are the most likely to exceed ~400 lines; **PR 1 is split (decided):** 1a contract (schema, validator, fixtures, `events.md`, `state-machines.md`, `contract.ts`) with no Rust change, then 1b (core types, the `workflow` field, the 21 literal sites and `TaskService::create`). PR 4a only replaces `without_workflow(..)` by `new(.., workflow)`; it is also large (epoch, snapshot, required constructor, W5, refusal at create), so it is marked St and is a split candidate (4a-1 epoch and constructor, 4a-2 service and refusal).


# Not verified in this draft

- Line numbers for `review.rs` / `scheduler.rs` come from PR #233's branch, which is behind main; they will move. The real `task.created` writer on main is `crates/agentdock-orchestrator/src/tasks/mod.rs` (`TaskService::create`, 545 and 556).
- Whether the store already forbids a `session.created{role: review}` whose `adapter_id` differs from the task's adapter was not checked; PR 7 must check `lifecycle.rs` and relax it for `role: review` only if needed.
- Whether an existing contract fixture already contains a P8-3c T29 without a verdict (PR 1 searches; otherwise builds one).
- The exact TLC exit codes and output texts for the user's TLC version (by design left to configuration).
- The wrapper change for `ls-remote --symref` has not been prototyped; whether `--symref` output parsing is stable across git versions on Windows needs the PR 8b test on `windows-latest`.
- Verified for this revision on `ec321a4` (read only, nothing run): CONVENTIONS §2 dependency direction and `agentdock-store/Cargo.toml` (core only; `proptest` dev-dep); `git.rs` supported surface (`cat-file -e`, `ls-remote --refs` only; no `ls-tree`, no `merge-base`; `protocol.file.allow=never` at 324); `lifecycle.rs` 66–71 and 1740–1750; `write.rs` 247–275; `run_mutations.sh` 7–11, 40, 76; `checks.md` 40, 45; `runner.rs` 19–20; T28/T29 at `state-machines.md` 122–123. The packet lint (`python -B -I docs/tasks/lint_packets.py`) is run in the PR that adds this file.
