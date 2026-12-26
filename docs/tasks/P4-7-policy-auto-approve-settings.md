# P4-7: Auto-approve settings by class (Settings → Approvals), engine allow-list and tier wiring

> **繁中摘要**：擁有者決定把「依類別自動核准的設定畫面」從 V1 提前到 alpha。本包只開放三個類別的「自動核准」開關：讀檔（`read_only`）、修改 worktree 內檔案（`workspace_edit`）、執行建置／測試指令（`command`）。其餘 10 個類別在畫面上只列為「一定會問你」，不畫開關。後端先補兩個缺口，畫面才上線：(1) **tier 接線**：`tighten` 在 `tier.rs` 已存在，但兩個 `decide` 呼叫點都沒有呼叫它，所以「tier 3／4 會收緊」目前在執行期不成立；PR 1 從 P2-10b step 5 單獨拆出來補上，並依代決 Q2 讓 tier 4 的 `command` 也要問；(2) **引擎白名單**：依代決 Q1，`decide` 只接受上述三類的 Allow 規則，`git_push`／`pr_write`／`external_write` 的手寫 Allow 規則一律忽略（不拒絕整份檔），這偏離 P4-3 原本「`git_push` 可由 `created_by_user` 規則核准」。另依 Q5，policy 只回答 `allow_once`，agent 只提供 `allow_always` 時改成問使用者（看的是 AgentDock 記錄下來的選項）。開關打開也一定會問的例外（只針對 AgentDock 收到的請求）：ACP `kind` 白名單（`read_only` 限 read／search／think／execute，`workspace_edit` 限 edit，`command` 限 execute；沒有 kind 或不認得的 kind 一律問）；依 Q6，`read_only` 排除 git；依 Q10，`command` 排除 ACP `kind: fetch`（任意網址）與程式名為 git 的指令；依 Q11，`read_only` 排除直接點名機密檔的讀取（`.env`、`*.pem`、`id_rsa`…，用 root-relative 的兩種形式判斷）；依 Q12，`workspace_edit` 排除刪除與搬移（從實際檢查的路徑與 move 欄位推導，Codex patch 也算，APR-10 預設詢問）。文案要誠實寫出兩個缺口：`command` 會執行 repo 定義的任何 `npm|pnpm|yarn run <script>` 與 `make <target>`，這些 script 自己連網、git push、部署，AgentDock 看不到也不會問；`read_only` 搜尋或列出整個資料夾時仍可能顯示機密檔內容（協調者選 (a) 只改文案，收緊列為 V1 候選）。PR 3c 合併前，main 上手寫的 Allow 規則就會核准 fetch、刪除、搬移與機密檔讀取，要列入 alpha.1 release notes。寫檔一律原子化（暫存檔＋rename），用整份檔案的 digest 做樂觀鎖，只動 `ui.auto.<class>` 這三條規則，手寫規則原樣保留；檔案損壞時不覆蓋、不提供「重設」。放寬一定要在後端確認（`confirm_loosen` 必須剛好等於這次被放寬的類別），收緊立即生效。規則變更不新增事件（Q4），只寫 log（只記 digest）；**但 app 目前沒有安裝任何 tracing subscriber，所以這個 log 在 alpha 實際上看不到**，持久的稽核只有每筆 `approval.resolved{actor policy, policy_rule_id: ui.auto.<class>}`。已知限制：agent 原生的自動模式（例如 Claude Code `acceptEdits`）根本不送權限請求，會整個繞過這份設定。另外 main 上還沒有任何正式路徑會寫入專案 tier（P2-10b 在 wave 14），所以 P2-10b 合併前所有專案都是 tier 2，Q2 的收緊在 alpha 不會觸發；PR 1 仍先做，當作 P2-10b 上線時的保護。依 CONVENTIONS rule 5（每個 PR 約 400 行）拆成 9 個 PR（PR 1、2a、2b、3a、3b、3c、4、5a、5b）；PR 1 目標 `v0.1.0-alpha.1`（來得及的話），其餘目標 `v0.1.0-alpha.2`。Q1–Q12 是協調者代決，待擁有者確認。第 3 輪 review 跟進：讀取工具用萬用字元樣式讀檔（例如 `**/.env`）與搜尋 worktree 根目錄也不在 Q11 範圍內，畫面會寫明；lexical 形式用 canonical 工作目錄，經過 junction 或 8.3 短檔名的 worktree 不會自動核准絕對路徑讀取（已知限制）；PR 5b 須附上 PR 3c 對三個開關記錄的 adapter kind 才能合併。模型等級：PR 1–3c 強模型實作＋審查；PR 4、5a、5b 一般模型實作＋強模型審查。

Issues: #8, #51 | Gate (#51): G7 (host policy: a rule never widens past the allow-list; tiers only tighten) | Model tier: **PR 1, 2a, 2b, 3a, 3b, 3c: St; PR 4, 5a, 5b: S/R**

Status: Proposed 2026-12-17 (owner decision to move the settings screen from V1 to alpha; Q1–Q12 decided by the coordinator, **pending owner confirmation**, README open question 40). Line numbers refer to main `b8a8e37` (2026-12-17); main `8f3a5f7` (#175, #232) changes none of the Rust files cited here, and the frontend lines are re-checked against it. Revised 2026-12-17 after review round 1 of #230 (Q10–Q12, PR split by size) and round 2 (wording of what `command` and `read_only` cover, kind allow-list, Codex patches, secret path forms, `ModalDialog`). Follow-ups of review round 3 (non-blocking, after #230 merged at `1489494`): glob reads, the scope root form, the lexical cwd, Codex delete and `new_path` rows, the kind record for all three switches, link rows on Linux, `ModalDialog` after #234 (`75777bb`), focus after a failed save, wording details.

Release targets: PR 1 → `v0.1.0-alpha.1` if it is merged in time, otherwise `v0.1.0-alpha.2`; every other PR → `v0.1.0-alpha.2`. The screen (PR 5a, PR 5b) never ships without PR 1 and PR 3c (merge order below), and no IPC or UI PR merges before the protections it relies on. If PR 3a–3c make `v0.1.0-alpha.1`, the hand-written-rule gap of Known limitations closes there; otherwise the `v0.1.0-alpha.1` release notes list it.

Nine PRs, merged in this order (CONVENTIONS §0 rule 5, ~400 changed lines each; sizes are estimates that include tests):

| PR | Branch | Content | After | Size |
| --- | --- | --- | --- | --- |
| PR 1 | `feat/p4-7-1-tier-wiring` | `tighten` at both decision call sites, tier read error = tier 4, Q2 (tier 4 also asks for `command`); P2-10b step 5 split out | — | ~250 |
| PR 2a | `feat/p4-7-2a-policy-view` | `agentdock-policy` only: allow-list constant, one-read loader with digest, settings view | — | ~250 |
| PR 2b | `feat/p4-7-2b-policy-save` | `agentdock-policy` only: `save_toggles` (atomic write, digest lock, loosen confirmation, duplicate toggles) | PR 2a | ~380 |
| PR 3a | `feat/p4-7-3a-engine-allow-list` | Q1: `decide` ignores Allow rules outside the allow-list; log of ignored rule ids; existing tests that relied on policy-approved push / PR writes approve as the user | PR 1, PR 2a | ~250 |
| PR 3b | `feat/p4-7-3b-auto-exclusions` | `agentdock-policy` (plus `client_fs.rs` using the moved `lexical_relative`): `AutoKind` and `AutoExclusions` facts in `Classification` (kind allow-list, Q6, Q10, Q11, Q12) and the pure `exclude_from_auto` | PR 3a | ~400 |
| PR 3c | `feat/p4-7-3c-engine-wiring` | `prepare` applies `exclude_from_auto` and Q5 (recorded options); end-to-end tests | PR 3b | ~380 |
| PR 4 | `feat/p4-7-4-ipc` | `ApprovalService` load/save wrapper (serialized, digest log), two Tauri commands with `*_in` bodies, IPC fixture, registration | PR 1, PR 2b, PR 3a, PR 3c | ~350 |
| PR 5a | `feat/p4-7-5a-settings-view` | `policySettings.ts`, `PolicySettings` read-only (states, banners, Copy path, section wording) in Settings → Approvals | PR 4 | ~380 |
| PR 5b | `feat/p4-7-5b-settings-edit` | switches that save, confirmation dialog, error codes and exits | PR 5a | ~380 |

PR 1 and PR 2a can run in parallel; PR 2b can run in parallel with PR 3a, PR 3b and PR 3c. PR 4 waits for PR 1 and PR 3c so that the IPC that lets a user turn a switch on never merges before the tier wiring and the exclusions (review round 1, N4).

## 1. Goal and non-goals

Goals:

- **Three switches, nothing more.** Settings → Approvals shows one switch each for `read_only` ("Read files"), `workspace_edit` ("Edit files in the task worktree") and `command` ("Run build and test commands"). Turning one on writes the rule `{ "id": "ui.auto.<class>", "class": "<class>", "decision": "allow", "created_by_user": true }` into `<app data>/policy.json` (`src-tauri/src/bootstrap.rs` 38 `POLICY_FILE_NAME`; app data is `app_local_data_dir()`, P1-4). The other 10 `PolicyClass` values are listed read-only with the reason ("only you can approve this", or "AgentDock never auto-approves this"); they get no switch.
- **The engine enforces the same allow-list** (Q1): `AUTO_APPROVABLE = [ReadOnly, WorkspaceEdit, Command]`. `decide` (`crates/agentdock-policy/src/rules.rs` 117) ignores every Allow rule whose class is outside it, so a hand-written `git_push`, `pr_write` or `external_write` Allow rule no longer auto-approves anything. Such a rule does not make the file invalid (the other rules keep working); the view lists its id as ignored and the engine logs the ids each time it loads the file. The engine loads the file for every request (`RuleSource::load`, `approvals.rs` 1395–1422), so the log repeats per permission request and per guarded operation (ids only, never content; no subscriber in alpha, see Known limitations).
- **Tiers tighten at run time** (PR 1): both decision call sites (`crates/agentdock-orchestrator/src/approvals.rs` 1480 `decide_for_role`, `crates/agentdock-orchestrator/src/guarded.rs` 581 `decide`) become `tighten(.., class, tier)` with `tier = Store::policy_tier_for_task` (`crates/agentdock-store/src/projects.rs` 89) read in the same blocking section; a read error counts as `Tier4`. Q2: at tier 4, `tighten` also turns an `Approve` for `command` into `AskUser`; tier 3 is unchanged (`git_push`, `pr_write`, `external_write` only, which Q1 already keeps from being approved). Main has no production path that records a tier yet (project registration writes `policy_tier: None`, `crates/agentdock-orchestrator/src/projects.rs` 159; the writer is P2-10b, wave 14), so every project reads as tier 2 until P2-10b merges and Q2 never fires in alpha (Known limitations). PR 1 still lands first so that P2-10b cannot ship a tier without the wiring.
- **Policy answers `allow_once` only** (Q5): when the policy decision is `Approve` and the options AgentDock **recorded** for the request (`prepare`, `approvals.rs` 1502–1521, which drops an option whose kind is unknown or whose `option_id` is longer than `OPTION_TEXT` = 256 characters, line 76; `first_option` at 1169 reads only these) hold an `allow_always` but no `allow_once`, the request goes to the user (`AskUser`) instead of being answered with `allow_always`. A request with no recorded allow option keeps today's behaviour (`builtin.no_allow_option`, `rules.rs` 29).
- **Requests that always ask, even with their class switched on** (`AutoExclusions`, PR 3b and PR 3c). The class stays as P4-2 classifies it; only a policy `Approve` becomes `AskUser`. These are exceptions for requests AgentDock receives; they say nothing about what a program that `command` runs does on its own (Known limitations):
  - Note (2026-12-18, #254 and branch `fix/auto-approve-diff-followups`): #254 (`99db940`) put the `path` of every `content` diff among the checked paths as `PathIntent::Write`, so a diff path P4-1 did not `Allow` made the class `unclassified` (a `Deny` was refused as `builtin.path_scope`). That let a user's `workspace_edit` Deny rule miss: a request it denied before #254 asked instead (review of #254). The branch withdraws that deviation. A string diff path is still checked by P4-1 as `PathIntent::Write` and its decision is still in `Classification.paths` (a `Deny` is refused as `builtin.path_scope`, an `Ask` asks after the user's Deny rules), but it never changes the class (so a user Deny rule of `workspace_edit` still matches; a user Deny rule of `unclassified` or `destructive_command` does not match these requests, as it did after #254): a diff path that P4-1 does not `Allow`, that is protected configuration or has a leading `~` or braces, or that P4-1 is not asked about (too long, too deep, or more diff paths than the room `MAX_CHECKED_PATHS` leaves) sets the new `AutoExclusions::diff_not_allowed`, which turns an `Approve` of every class into `AskUser` (`rules.rs` `auto_stands`). A diff whose `path` is not a string does not count as a diff of a location and is not checked. Review of #256: any `content` diff under a kind other than `edit` sets `diff_not_allowed` (the diff loop does not scan directories as the location loop does for reads and searches), and `decide_reviewer` (now given the exclusions) denies a reviewer's `read_only` request with `diff_not_allowed` as `builtin.reviewer_read_only`, as after #254. `has_diff` runs after the path cap and compares against a `HashSet`. Known limitation (not closed): a Codex-shaped request (`kind: edit`, no `rawInput`) that carries a diff of any one of its locations counts as a visible edit and is approved by a `workspace_edit` Allow rule, even when the file it deletes or moves is another one; the move destination is not in the request, so it may be outside the worktree. AgentDock trusts the diff the adapter reports. codex-acp 2.9.0 sends no diff with its permission request. Locked by the rows "known limitation: codex patch with a diff of its location" and "known limitation: codex patch of two files with a diff of one" of `classify_cases.rs` (`opaque_requests_never_auto`).
  - Note (2026-12-18, branch `docs/p4-7-followups`; review of #256 and #260; reading of `classify.rs`, locked by a test row): (1) This corrects the sentence of the #254 Note above that says `decide_reviewer` denies a reviewer's `read_only` request with `diff_not_allowed` "as after #254". After #254 (`99db940`) a diff path went through every location check, so any reason that makes a location unclassified (for example P4-1 not allowing it, protected configuration, a leading `~` or braces, a path too long or too deep, too many paths, or for read and search a path that cannot be inspected) made such a request `unclassified`, so denied; now any diff under a kind other than edit is denied, which is stricter. Since #256 a reviewer's `read_only` request with `diff_not_allowed` is denied as `builtin.reviewer_read_only`. (2) Known limitation, not closed: a request of kind `edit`, `delete` or `move` that carries a `content` diff but no `locations` entry is `unclassified` (reason "edit, delete or move without locations", which `classify.rs` raises whatever `rawInput` holds), and a user's `workspace_edit` Deny rule does not match it: the request asks instead of being denied (a diff path P4-1 denies is still refused as `builtin.path_scope`). A diff path never changes the class (the Note above). The rule is older than #252 (P4-2, #112, `4b388df`), so #254 and #256 did not change this outcome. It is never auto-approved. Locked by the row "known limitation: edit with a diff and no location" of `classify_cases.rs` (`opaque_requests_never_auto`: the auto decision and the decision under a `workspace_edit` Deny rule are both `AskUser`).
  - **Kind allow-list** (review round 2, N5; chosen over an exhaustive test alone, because a test can only list the kinds known today): a policy `Approve` stands only for these (class, ACP `kind`) pairs: `read_only` with `read`, `search`, `think` or `execute`; `workspace_edit` with `edit`; `command` with `execute`. Every other kind asks: an absent kind (ACP's default is `other`), `other`, `fetch`, `delete`, `move`, `switch_mode` and any kind string AgentDock does not list. A new ACP kind therefore asks until a PR adds it here with tests.
  - Q6, `read_only`: a command whose program is git (`git status|diff|log|show`, the only git forms that classify `read_only`), because the configuration-hash check that `classify.rs` 92–98 relies on is not implemented.
  - Q10, `command`: an ACP `kind: fetch` request (any one http or https URL; `classify.rs` 1832–1842 raises it to `command`; the kind allow-list asks for it), and any command whose program is git (`runs_git`, recorded at the entry of `git_rule`, `classify/rules.rs` 2014, for every git invocation whatever its class). On main no git command classifies `command` (`git_rule_inner` maps every subcommand outside `status|diff|log|show`, `config` and the push / ref-deletion classes to `unclassified`, `classify/rules.rs` 2097–2112; `git fetch` → `unclassified`, `classify_hostile.rs` 306–321 and 838–852), so the git half of Q10 is defense in depth for a later classifier change. Shell network programs (`curl`, `wget`, `irm`, `iwr`, `Invoke-WebRequest`, `Invoke-RestMethod`) are `unclassified` today only because they are outside the exact tables (`program_rule`, `classify/rules.rs` 742–764: `COMMAND_TABLE` 730–732, `READ_TABLE` 699–724); a PR that adds a program to either table re-checks Q10 (§11). Q10 does not reach inside a build or script that `command` runs.
  - Q11, `read_only`: a request that **names** a path that `fs_guard::is_secret_read` (`crates/agentdock-policy/src/fs_guard.rs` 102: `.env*` except examples, `*.pem`, `*.key`, `id_rsa*`, `.ssh/`, `.aws/`, `.npmrc`, Git config files…) matches. Both forms are root-relative, like `client_fs.rs` 321–326: (a) the canonical form of an `Allow`ed path relative to the root that holds it; (b) the lexical form, from `lexical_relative` (moved from `crates/agentdock-orchestrator/src/client_fs.rs` 516 into `crates/agentdock-policy/src/path_scope/lexical.rs` and shared). A path with no lexical form counts as secret. A checked path that is a scope root itself (empty root-relative form) is not judged: the root's contents are the folder-search gap below, and `is_secret_read` would fail closed on the empty form (`fs_guard.rs` 186–197), which would make every search of the worktree root ask. `PathIntent::Cwd` entries are not judged. The lexical form uses the canonical working directory `base` as its cwd (decision, review round 3: the classifier keeps its signature; see Known limitations for junctions and 8.3 names). The raw string is never passed to `is_secret_read` (it fails closed on every absolute path, `fs_guard.rs` 186–197, so `read_only` would never auto-approve an agent that sends absolute paths). **Not covered** (it can show secret file contents without asking; Known limitations; V1 candidates in §11):
    - a search or listing of a whole folder: `grep -r KEY .` checks only `.`, `grep -r KEY sub` only `sub`, `rg -uu KEY` no path at all; `rg --hidden --no-ignore`, `find`, `ls`, or a search tool given a folder (an absolute path of the worktree root with `kind: search` → `read_only`, the root only);
    - a read tool given a wildcard pattern: `kind: read` with `{"paths": ["keys/*.pem"]}`, `sub/**/.env`, `**/.env`, `*.env`, a glob in `file_path`, or an `include` glob field. `read_like_fields` (`classify.rs` 1377–1450) checks only the literal prefix of a glob (`glob_prefix` 1354; `GLOB_FIELDS` 1340), so `keys`, `sub` or `.` is checked and the secret name in the last segment is never seen.

    Checked with temporary classifier probes (`8f3a5f7`, `75777bb`; review round 3 at `9247f0e`): `grep -r KEY .` → `read_only`, path `.`; `grep -r KEY sub` → `read_only`, path `sub`; `rg -uu KEY` → `read_only`, no path; `kind: read` `{"paths": ["keys/*.pem"]}` → `read_only`, path `keys`; `{"paths": ["sub/**/.env"]}` → `read_only`, path `sub`; `kind: search` with the root's absolute path → `read_only`. Only a `kind: search` with a pattern and a glob and **no** path is `unclassified` ("read or search without a path to check") and asks; the same glob under `kind: read` `paths` does not.
  - Q12, `workspace_edit`: any request that deletes or moves a file, derived from the checks, not from the kind: a `PathIntent::Delete` among the checked paths, or any move field (`changes[*].move_path`, `changes[*].update.move_path`, `new_path`, `MOVE_DESTINATIONS` = `destination`, `newPath`, `new_path`, `target`; `classify.rs` 1235, 1983, 2020–2068). A Codex patch is `kind: edit` with `type: delete` or `move_path` in `changes`, so a kind-only rule would miss it. ADR-0002 APR-10 puts deleting files in the default ask set, and APR-9 lets only user-level settings relax it: this screen does not offer that. A delete of a directory is already `destructive_command` (`classify.rs` 2174–2178).
    - Note (PR 3c, 2026-12-18; review of #247; the sentence above, §4 and A14 are not rewritten): since #247 (`0ddc5a2`) the move fields are every non-null `move_path` of a `changes` entry, at its top level and inside `add`, `update` and `delete`, plus the `MOVE_DESTINATIONS` keys; each destination is checked as `PathIntent::Write`, a destination on `add` or `delete` is `unclassified`, and `delete_or_move` covers all of them.
    - Note (PR 3c, 2026-12-18): codex-acp 2.9.0 (tag `v2.9.0`, `e3a679f`, `src/tool-calls/reporters/FileChangeReporter.ts` 60–67, `src/tool-calls/AcpToolCallRenderer.ts` 164–186) sends a file-change permission request with `kind: edit`, a title and the changed paths in `locations` only: no `rawInput`, no `changes`, no diff and no move destination (the diff is in the earlier `tool_call` update, which AgentDock does not merge). The classifier therefore sees a plain edit: Q12 cannot see a delete or move by that Codex version, and a `workspace_edit` Allow rule approves it. Open decision recorded in the PR 3c description; not changed by PR 3c.
    - Correction (#253): since #252 such a request always asks: a `workspace_edit` Allow rule no longer approves an edit that shows neither `rawInput` nor a diff (`opaque_edit_asks_with_edit_allow`). The diff of the earlier `tool_call` update is now kept in memory for the approval card only (paths and what the diffs' structure says, marked as the agent's own unverified report); it never reaches the classifier (`a_reported_diff_never_enables_auto_approval`).
- **Safe writes**: atomic (`policy.json.tmp` in the same folder, `sync_all`, `rename`, temp removed on failure; the pattern of `crates/agentdock-orchestrator/src/trust_gate.rs` 289–321), guarded by the SHA-256 digest of the file bytes (`"absent"` when there is no file), only the three `ui.auto.*` rules are added or removed, every other rule is kept in its order. A file that does not load cleanly (`PolicyStatus::DenyRulesOnly` or `Ignored`, `rules.rs` 261) or has a key AgentDock does not know is never overwritten.
- **Loosening is confirmed in the backend** (ADR-0002 PRL-4 second half): a save whose result turns any class from not-auto into auto needs `confirm_loosen` equal, as a set, to exactly that set of classes (not a count, not a superset); turning a switch off applies without confirmation.
- **Honest wording** (CONVENTIONS §6 invariant 7, ADR-0002 APR-11): the screen says the rules apply to every project, only to sessions AgentDock started in trusted workspaces, only to requests that reach AgentDock, and that an agent running in its own auto mode is not governed by them. The `command` switch says it equals running code from the worktree, that it covers any `npm|pnpm|yarn run <script>` and any `make <target>` of the repository, and that what this code (scripts, builds and tests) does itself (network, git push, deploy) is neither seen nor asked about; of the requests the agent sends directly, web fetches and git commands still ask. The `workspace_edit` switch says deleting and moving files still ask. The `read_only` switch says git and reads that name a secret file directly still ask, and that searching, listing or reading a whole folder or a wildcard pattern can still show secret file contents; turning on `workspace_edit` and `command` together says it equals letting the agent run any program (`classify.rs` 16–19, owner decision round 7). Until P2-10b merges, the screen says nothing about tiers (every project is tier 2).

Non-goals:

- No "auto-approve everything", "skip confirmations" or bypass switch, no wildcard argument in IPC, no fourth class. `FORBIDDEN_PERMISSION_MODES` (`crates/agentdock-acp/src/adapters.rs` 116) is not shortened and not extended here (Q9).
- No per-project rules (Q7): rules are global, as today. Tier and workspace trust stay the per-project controls.
- No Deny rule editing: hand-written Deny rules are kept, shown, and disable the switch of their class.
- No "Reset" of a broken file (Q8): resetting would delete the user's hand-written Deny rules.
- No new event type for rule changes (Q4): the contract is not changed (CONVENTIONS §0 rule 4).
- No snapshot of the rules per task or per loop (see Deviations).
- No change to `requires_user` (`rules.rs` 85) or to `PolicyClass::user_only` (`crates/agentdock-policy/src/classify.rs` 343).

### Coordinator decisions Q1–Q12 (2026-12-17, 協調者代決，待擁有者確認)

| Q | Decision | Where |
| --- | --- | --- |
| Q1 | (a) The engine allow-list is `read_only`, `workspace_edit`, `command`; any other Allow rule is ignored and logged, the file is not refused | PR 2a (constant), PR 3a (`decide`) |
| Q2 | Tier 4 also asks for `command`; tier 3 unchanged. Fact (review round 1): no production path writes a tier before P2-10b, so this is a safeguard that does not fire in alpha | PR 1 |
| Q3 | Tier wiring is split out of P2-10b as PR 1 | PR 1 |
| Q4 | (a) No event; a log with digests only, never file content; an event is V1 | PR 4 |
| Q5 | Policy answers `allow_once` only; a request whose recorded options hold `allow_always` but no `allow_once` asks the user | PR 3c |
| Q6 | (a) `read_only` auto-approval excludes git; git always asks | PR 3b, PR 3c |
| Q7 | Global rules only in alpha | non-goal |
| Q8 | No "Reset"; the decision's "Open folder" is replaced by "Copy path", see Deviations | PR 5a |
| Q9 | Wording only; `FORBIDDEN_PERMISSION_MODES` unchanged; opencode `--auto` is refused by the opencode adapter's own packet | PR 5a |
| Q10 | `command` auto-approval excludes ACP `kind: fetch` and every command whose program is git; they always ask (review round 1, B1). It does not cover what a script or build run by `command` does (review round 2, B1: wording) | PR 3b, PR 3c |
| Q11 | `read_only` auto-approval excludes requests that name a path `fs_guard::is_secret_read` matches; they always ask (review round 1). Round 2 (B2), option (a): wording only for folder searches and listings, which are not covered; the stricter design is a V1 candidate | PR 3b, PR 3c |
| Q12 | `workspace_edit` auto-approval excludes every delete and move, derived from the checked paths and move fields, not from the kind (APR-10; review rounds 1 and 2) | PR 3b, PR 3c |

### Deviations (frozen packets and ADRs are not edited; recorded here)

1. **P4-3 `git_push` rule (Q1).** P4-3 §5 step 2 (its line 76) and its test `git_push_allow_requires_created_by_user` (line 344) let a `created_by_user` Allow rule approve `git_push`; ADR-0003 open question 7 proposes that policy may approve `pr_create`, `pr_update`, `pr_comment` and `external_write`. After PR 3a no policy rule approves `git_push`, `pr_write` or `external_write`. This is stricter than both, never looser; README open question 13 gets a dated note. The `created_by_user` flag stays in the format and is still written by the UI.
2. **P2-10 `tighten` scope (Q2).** P2-10 §1 and §5 step 6 gate only `git_push`, `pr_write`, `external_write` at tier ≥ 3 and README open question 39 keeps `command` auto-approved at tiers 3–4. After PR 1, tier 4 also turns `command` into `AskUser`. P2-10b step 5 (the wiring) is done by PR 1; P2-10b then keeps only its service, commands and UI, and must not add a second `tighten` around the same call.
3. **ADR-0002 PRL-4, no snapshot.** PRL-4 (ADR-0002 line 153, in §4 "Review/PR/CI loop", requirements carried over from Acpira PR #4) says "Policy is snapshotted when a loop starts; relaxing settings needs confirmation, tightening applies immediately". The engine reads `policy.json` for every request (`approvals.rs` 1395–1422 `RuleSource::load`), so a loosening also reaches tasks that are already running, right after the backend-checked confirmation. This packet implements the second half (A6) and not the snapshot. Reading: PRL-4 is a requirement of the review/PR/CI loop (P8-3b, P8-4), which this packet does not change; if the owner reads it as binding for approval rules too, the ADR wins (CONVENTIONS §0 rule 4) and a per-task snapshot at launch is V1 work. ADR-0002 is not edited.
4. **Q8 "Open folder".** Alpha has no opener plugin (README "Not yet covered", `reveal_path`; `src/ipc/environment.ts` 62), so the screen cannot open Explorer. It shows the file's full path with "Copy path" (`navigator.clipboard.writeText`, the P2-9b `ProjectList` pattern) instead. The substance of Q8 (no Reset) is unchanged.
5. **P4-4 and P6-4 non-goals.** P4-4 §1 (line 18) and P6-4 §1 (line 21) put the policy rules screen after alpha. This packet moves the three switches to alpha by owner decision; Deny editing, per-project rules and Reset stay V1.
6. **ADR-0006 on `switch_mode`.** ADR-0006 (`docs/decisions/0006-session-tool-toggles-and-knowledge-sources.md` line 151) says P4-2 classifies `switch_mode` as `read_only`; the code raises it to `unclassified` (`classify.rs` 1845, round 9 B6). The ADR sentence is out of date; this packet relies on the stricter code and locks it with `switch_mode_never_auto` (A11). ADR-0006 is not edited.
7. **Q10–Q12 narrow what a class switch covers.** P4-3 lets an Allow rule approve every request of its class (subject to path checks). After PR 3c, a `read_only`, `command` or `workspace_edit` Allow rule (hand-written or `ui.auto.*`) no longer approves the excluded requests of §1. Stricter, never looser; ADR-0002 APR-9 and APR-10 are followed, not changed.

### Known limitations (the screen and the release notes say them)

- **Agent-native auto modes bypass these settings.** An agent in its own auto or bypass mode (Claude Code `acceptEdits` or `auto`, Codex full access, Gemini or Grok auto modes) does not send `session/request_permission` for what it does on its own, so AgentDock never sees those actions and these switches neither allow nor stop them (ADR-0002 APR-11). `FORBIDDEN_PERMISSION_MODES` refuses only `bypassPermissions` and `agent-full-access` when AgentDock itself sets the mode (P3-10); other adapters' mode ids are not verified (P3-10 §11), and a mode set in the agent's own configuration or CLI is not seen.
- **No visible audit log in alpha.** The save log (Q4) and the "ignored rule" log (Q1) are `tracing` calls in `agentdock-orchestrator`, but no crate installs a `tracing` subscriber (`rg -n "tracing_subscriber|tracing-subscriber"` has no hit; `Cargo.lock` has no `tracing-subscriber` package), so nothing is written anywhere. What persists is each auto-approval's `approval.resolved{actor: policy, policy_rule_id}`; a rule id `ui.auto.<class>` says the screen created the rule, not what the whole file held at that time.
- **`command` runs whatever the repository defines.** `command` covers any `npm|pnpm|yarn run <script>` (`js_runner_rule`, `classify/rules.rs` 5280–5333) and any `make <target>` (`make_rule` 5562–5582), besides the fixed `cargo`, `go test`, `dotnet`, `pytest` forms. Turning it on lets the agent run the repository's existing deploy, release and publish scripts without asking. What a script or build does on its own (network access, `git push`, publishing) does not reach AgentDock as a request, so nothing of it is asked about.
- **`command` with `workspace_edit` is arbitrary code.** The agent can write a script and then run it. Code run that way can also rewrite `policy.json` (it runs as the same OS user). The engine allow-list caps what any file can approve to the same three classes; **requests** that AgentDock classifies as user-only, push, PR write or external write still ask, but code run through `command` can push or reach the network itself.
- Rules are global; the view's "auto" is what a rule allows, not a promise: path `Ask` / `Deny`, the reviewer's read-only rule, tier 4 for `command` and the exclusions of Q6, Q10, Q11 and Q12 still ask or deny per request.
- **Tier tightening does not fire in alpha** (Q2). Project registration records no tier (`projects.rs` 159, `policy_tier: None` → tier 2) and the only writer of `project.policy_tier_changed` is P2-10b (wave 14), so every project is tier 2 until P2-10b merges. PR 1 is a safeguard for that day; the screen does not mention tier 4 until then (PR 5a wording).
- **Q11 covers only reads that name a secret file.** Searching or listing a whole folder (`grep -r`, `rg`, `find`, `ls`, an agent's search tool with a glob), and a read tool given a wildcard pattern (for example `**/.env` or `keys/*.pem` in `paths`, `file_path` or `include`), check only the folder or the pattern's literal prefix, so with `read_only` on it can show the contents of `.env` or key files without asking; only a read that names a secret file directly asks (review round 2, B2, option (a)). `is_secret_read` is also a name list: a secret in a file with an ordinary name (`config.json`, `notes.txt`) is read without asking. The `read_only` switch's text says both.
- **An agent that sends no ACP `kind` gets no auto-approval** (kind allow-list), for any of the three switches. Which kinds the Claude Code, Codex and Gemini adapters send for their read, search, edit, patch, shell and fetch tools is not verified in this packet; PR 3c records it for all three switches (§5 PR 3c step 5) and PR 5b may not merge without that record.
- **Worktree paths through a junction, a symlink, an 8.3 short name, or longer than `MAX_PATH`.** The lexical form of Q11 is computed against the canonical working directory (decision, review round 3: no new classifier parameter). An agent that writes absolute paths through another spelling of the worktree (a junction, a symlinked parent, `C:\PROGRA~1`-style short names), or a worktree longer than `MAX_PATH` whose canonical form carries the verbatim `\\?\` prefix while the agent writes the plain form, yields no lexical form, so the read counts as secret and asks: `read_only` does not auto-approve its absolute-path reads. Fail closed; PR 3c records whether the alpha session cwd is the canonical path (the session runtime's `cwd`, "already checked by P4-1", `session_runtime.rs` 133), and whether a long worktree path reaches the classifier with the verbatim prefix. If it is not, a follow-up passes the configured cwd into `classify_checked`.
  - Note (PR 3c, 2026-12-18; code reading at `0ddc5a2`, not run): the session cwd is the canonical path. `task_cwd` (`crates/agentdock-orchestrator/src/tasks/scheduler.rs` 433–447) passes the `ScopedPath` of `WorkspaceScope::check(worktree, None, PathIntent::Cwd)` to the session, and `prepare` builds the classifier's `base` the same way (`scope_of`, `approvals.rs` 1357–1364), so an agent that writes absolute paths from the cwd it was given gets a lexical form. Long paths: roots and resolved paths come from `dunce::canonicalize`, and `dunce` 1.0.5 (`Cargo.lock`) keeps the `\\?\` prefix for a path longer than 260 characters (`is_safe_to_strip_unc`). Inference: such a worktree gives the agent a `\\?\` cwd, and P4-1 denies every input with that prefix (`DevicePath`, `path_scope/lexical.rs` 75–85), so its absolute-path requests are denied or ask, not only `read_only` auto-approval. Not tested with a real worktree longer than `MAX_PATH`. <!-- lint: not a dependency -->
- **Hand-written Allow rules on main today (before PR 3c).** `decide` has no exclusions yet, so a hand-written `command` Allow rule approves `kind: fetch`, a `workspace_edit` rule approves deletes and moves (Codex patches included), and a `read_only` rule approves reads of `.env` and key files. This is true on main and in `v0.1.0-alpha.0` / `v0.1.0-alpha.1`; **the `v0.1.0-alpha.1` release notes must list it** (the coordinator writes them). PR 3c removes it.
  - Note (2026-12-18, branch `fix/auto-approve-opaque-requests`, after PR 3c #250): PR 3c did not remove it for two request shapes, which the classifier could not see; that follow-up PR closes both. (1) codex-acp 2.9.0's patch request (`kind: edit`, a title and `locations`; no `rawInput`, no diff) was approved by a `workspace_edit` Allow rule as an edit, deletes and moves included, and a move's destination was never checked. (2) Gemini CLI 0.72's `Kind.Agent` (remote agent calls) arrives as `think` without `rawInput` and was approved by a `read_only` Allow rule. After the follow-up both ask. Until it merges, main after #250 still approves both, so the release notes keep listing them.
- An editor that saves `policy.json` between AgentDock's digest check and its rename is overwritten (the same residual window as P6-4); AgentDock's own saves are serialized.
- Windows: an antivirus or indexer holding the file can make the rename fail (`policy_write_failed`, nothing changed); not covered by a test.

## 2. Prerequisites and parallel work

- Prerequisites: P4-3a (`decide`, `RuleSource`, `prepare`, `resolve_locked`), P4-3b (`execute_guarded`), P2-9a (`policy_tier_for_task`, `PolicyTier`), P2-10a (`tighten`), P3-11 (`SettingsView`). All are on main `b8a8e37`.
- Already on main and used as is, not a graph edge: `decide_for_role` and `decide_reviewer` from P8-3b PR 1 (#226), the only role-aware decision call (`approvals.rs` 1480; the reviewer path has no call site of its own); `SETTINGS_SECTIONS` with `projects` and `updates` (P8-5a, P9-4).
- Parallel: P6-4 (adds `checks` to `SETTINGS_SECTIONS`, a command module and the registration files: adjacent-line conflicts only, the later PR rebases); P2-10b (P4-7 PR 1 does its step 5: whichever merges second re-runs the §3 search and keeps exactly one `tighten` per call site); #175 (P2-10a PR 3, tier detector) merged at `494b0a4` and changed only `tier/detect.rs`, `tier/builtin_tier_rules.json` and their tests: `tier.rs`, where PR 1 edits `tighten`, is unchanged. #232 (`8f3a5f7`) added `ModalDialog`, which PR 5b uses.
- Dependants: none in alpha.1. P9-2b may add a walkthrough step for Settings → Approvals when PR 5b is merged.

## 3. Files

New (PR 1):

- `crates/agentdock-orchestrator/tests/decide_call_sites.rs` (`every_decide_call_site_is_tightened` and the scanner's negative-fixture test `scanner_flags_hidden_calls`)

New (PR 2a):

- `crates/agentdock-policy/src/rules_edit.rs` (`PolicySettingsView`, `ClassSetting`, `ClassState`, `PolicyFileState`, `PolicyFileErrorKind`, `PolicyDigest`, `load_with_digest`, `policy_settings_view`; PR 2b adds `PolicyEditError` and `save_toggles` to it)
- `crates/agentdock-policy/tests/policy_edit.rs` (view tests; PR 2b adds the save tests)

New (PR 4):

- `src-tauri/src/commands/policy_settings.rs` (`policy_settings_load`, `policy_settings_save`, their `policy_settings_load_in` / `policy_settings_save_in` bodies, error codes)
- `src-tauri/tests/fixtures/ipc/policy_settings_view.json` (`{ "view": <one PolicySettingsView>, "states": [<every ClassState>], "file_states": [<every PolicyFileState>], "file_errors": [<every PolicyFileErrorKind>], "error_codes": [<every IPC code>] }`; Rust tests `policy_settings_view_matches_fixture` and `policy_settings_codes_match_fixture` with exhaustive `match`es in `commands/policy_settings.rs`; TS test in `PolicySettings.test.tsx` (PR 5a); CONVENTIONS §0 rule 10 (a))

New (PR 5a):

- `src/ipc/policySettings.ts`, `src/components/PolicySettings.tsx`, `src/components/PolicySettings.test.tsx` (read-only screen; PR 5b adds the switches that save, the confirm dialog, the error exits and their tests to the last two)

Modified (PR 1): `crates/agentdock-orchestrator/src/approvals.rs` (`prepare`: tier read and `tighten`), `crates/agentdock-orchestrator/src/guarded.rs` (581: tier read and `tighten`), `crates/agentdock-policy/src/tier.rs` (`tighten` gates `Command` at `Tier4`; its doc comment; test `tighten_tier3_asks_for_push_pr_external` and its closing `WorkspaceEdit` / `Tier4` assertion at lines 201–204), `crates/agentdock-orchestrator/tests/approvals_adversarial.rs` and `crates/agentdock-orchestrator/tests/guarded_operations.rs` (the §6 PR 1 tests).

Modified (PR 2a): `crates/agentdock-policy/src/rules.rs` (`AUTO_APPROVABLE`, `auto_approvable`; `load_policy` split into `read_policy_bytes` (now `pub(crate)`) and a new `pub(crate) fn load_policy_bytes(bytes: Option<&[u8]>) -> PolicyLoad`, so one read feeds both the digest and the load), `crates/agentdock-policy/src/lib.rs` (`pub mod rules_edit;` and re-exports).

Modified (PR 3a): `crates/agentdock-policy/src/rules.rs` (`decide`; module docs lines 7–11; unit test `git_push_allow_requires_created_by_user` becomes `allow_outside_allow_list_never_approves`), `crates/agentdock-orchestrator/src/approvals.rs` (`RuleSource::load` logs ignored rule ids), and the tests that today rely on a policy-approved `git_push` or `pr_write` (they approve as the user instead, or assert `AskUser`): `crates/agentdock-orchestrator/tests/guarded_operations.rs` (lines 575, 633, 659, 684, 716, 739, 820, 884, 925), `crates/agentdock-orchestrator/tests/publish_push.rs` (1290, the crash child), `crates/agentdock-orchestrator/tests/task_flow.rs` (3614).

Modified (PR 3b): `crates/agentdock-policy/src/classify.rs` (`AutoKind`, `AutoExclusions` and `Classification.exclusions`; `Out.runs_git` and its merge next to `git_checks` at 768–771; `kind` from the `kind` match (1799–1858); `delete_or_move` from the checks (a `PathIntent::Delete`) and the move fields (1983, 2020–2068); `secret_read` in the loop that checks each path (2118–2180), skipping `PathIntent::Cwd`; the three `Classification` literals 2091, 2105, 2182), `crates/agentdock-policy/src/classify/rules.rs` (`git_rule` 2014 sets `out.runs_git = true` on entry, for every git invocation), `crates/agentdock-policy/src/path_scope/lexical.rs` (`pub fn lexical_relative(raw, cwd, roots, windows) -> Option<String>`, moved from `client_fs.rs` 516–538 with its test `lexical_relative_strips_the_root_as_written`, `client_fs.rs` 750), `crates/agentdock-orchestrator/src/client_fs.rs` (calls the shared `lexical_relative`; behaviour unchanged, its tests pass as they are), `crates/agentdock-policy/src/rules.rs` (`exclude_from_auto` and its unit tests), `crates/agentdock-policy/tests/classify_cases.rs` (exclusion facts).

Modified (PR 3c): `crates/agentdock-orchestrator/src/approvals.rs` (`classify_checked` 1368 returns the exclusions, and its test callers 2461, 2472, 2481; `prepare`: `exclude_from_auto` and Q5 on the recorded options), `crates/agentdock-orchestrator/tests/approvals_adversarial.rs` (end-to-end tests).

Note (PR 3c, 2026-12-18): PR 3c also changes `crates/agentdock-policy/src/classify.rs` and `crates/agentdock-policy/tests/classify_cases.rs` (review of #246: a `pattern`, `glob` or `include` value without a wildcard that names a secret file sets `secret_read`), `approvals.rs` `policy_status` (review of #243: `load_unlogged`), and adds notes to this packet. Review of #246: PR 3b also changed `approvals.rs` (tests only).

Note (2026-12-18, #252 and branch `fix/auto-approve-diff-binding`): #252 (`eef0632`) changes `crates/agentdock-policy/src/classify.rs` (`shows_raw_input`, `has_diff`, `names_think_field` and the two conditions that use them), `crates/agentdock-policy/tests/classify_cases.rs` (rows of `exclusions_never_change_class`, `opaque_requests_never_auto`), `crates/agentdock-orchestrator/tests/approvals_adversarial.rs` (`policy_decision_persists_before_answer` sends Gemini's edit through `rewrite`; `opaque_edit_asks_with_edit_allow`, `opaque_think_asks_with_read_allow`) and adds notes to this packet. Branch `fix/auto-approve-diff-binding` changes `classify.rs` (`has_diff` takes the scope and compares lexical forms; new `diff_paths`), `classify_cases.rs` (rows and `opaque_requests_never_auto`), `approvals_adversarial.rs` (`fake_diff_asks_with_edit_allow`), this packet's notes, `docs/release/v0.1.0-alpha.md` and `docs/release/v0.1.0-alpha.1-walkthrough.md`.

Note (2026-12-18, branch `fix/auto-approve-diff-followups`, reviews of #252 and #254): changes `crates/agentdock-policy/src/classify.rs` (`AutoExclusions::diff_not_allowed`, diff paths checked apart from `checks`, `has_diff` after the path cap), `crates/agentdock-policy/src/rules.rs` (`auto_stands`, `exclude_from_auto_table`; review of #256: `decide_reviewer` and `decide_for_role` take `&AutoExclusions`, `reviewer_denies_diff_not_allowed`), `crates/agentdock-orchestrator/src/approvals.rs` (`prepare` passes `&exclusions` to `decide_for_role`), `crates/agentdock-policy/tests/classify_cases.rs` (rows, `opaque_requests_never_auto`, `user_deny_wins_over_diff_path_checks`, `fake_diffs_never_auto`), `crates/agentdock-orchestrator/tests/approvals_adversarial.rs` (`fake_diff_asks_with_edit_allow`, `user_deny_wins_over_ask_diff_path`), this packet's notes, `docs/release/v0.1.0-alpha.md` and `docs/release/v0.1.0-alpha.1-walkthrough.md`.

Modified (PR 4): `crates/agentdock-orchestrator/src/approvals.rs` (`ApprovalService::policy_settings`, `save_policy_settings`), the registration of the two commands (CONVENTIONS §0 rule 8): `src-tauri/src/commands.rs` (`pub mod policy_settings;`), `src-tauri/src/lib.rs`, `src-tauri/build.rs`, `src-tauri/capabilities/default.json` (`allow-policy-settings-load`, `allow-policy-settings-save`), `src-tauri/tests/command_registration.rs`.

Modified (PR 5a): `src/components/SettingsView.tsx` (`SETTINGS_SECTIONS` gains `'approvals'`, label, section body), `src/components/SettingsView.test.tsx` (line 63 lists the sections), `src/i18n/messages.ts` (zh-TW and en-US: states, banners, section wording).

Note (PR 5a, 2026-12-18): `src/ipc/policySettings.ts` and `src/ipc/policySettings.test.ts` were already created by PR 4 (#255, `f536ada`: types, value sets and the fixture test), so PR 5a modifies them instead of creating them: it adds `isPolicySettingsView`, `policySettingsLoad` and `policySettingsSave` (argument keys `toggles`, `digest`, `confirmLoosen`) and their tests. PR 5a creates only the component and its test listed under "New (PR 5a)"; the fixture-array test stays in the PR 4 test file.

Modified (PR 5b): `src/i18n/messages.ts` (dialog and error-code texts); PR 5b also extends the two files PR 5a creates (above).

Ripple (CONVENTIONS §0 rule 6; re-run on the current main before each PR and before opening it):

- `rg -n "decide\(|decide_for_role\(|decide_reviewer\(|tighten\(" crates src-tauri` (known at `b8a8e37`: non-test calls `approvals.rs` 1480, `guarded.rs` 581; `tighten` only in `tier.rs`). Every non-test call gets `tighten` (PR 1).
- `rg -n "PolicyClass::(GitPush|PrWrite|ExternalWrite)|created_by_user" crates src-tauri` (known: the PR 3a test lines above, `approvals_adversarial.rs` 443, `approvals.rs` 2438): every test whose expected outcome depends on a policy-approved push, PR write or external write is changed in PR 3a.
- `rg -n "Classification \{|classify_checked\(" crates src-tauri` (known: `classify.rs` 430, 2091, 2105, 2182; `approvals.rs` 1368, 1477, 2461, 2472, 2481): PR 3b adds `exclusions`, PR 3c the return value.
- `rg -n "\"kind\": \"(fetch|delete|move)\"|is_secret_read|\.env|id_rsa|move_path" crates/agentdock-orchestrator/tests` (known at `b8a8e37`: no end-to-end test auto-approves a fetch, delete, move or secret read): any hit that expects a policy approval is changed in PR 3c.
- `rg -n '"kind"' crates/agentdock-orchestrator/tests crates/agentdock-acp/tests` and the mock agent's scenarios: every request a test expects to be auto-approved carries a kind of the allow-list (§1); a test whose request has no kind and expects a policy approval is changed in PR 3c.
- `rg -n "lexical_relative" crates` (known: `client_fs.rs` 324, 516, 750–): PR 3b moves it.
- `rg -n "SETTINGS_SECTIONS|settings\.section\." src` (known: `SettingsView.tsx` 10–14, `SettingsView.test.tsx` 63, `messages.ts`): PR 5a.
- `rg -n "error_codes|POLICY_SETTINGS_ERROR_CODES" src-tauri src`: the new IPC codes reach the frontend; `npm run typecheck` is part of PR 4, PR 5a and PR 5b acceptance.

Crate deps used: agentdock-policy: agentdock-core, serde, serde_json, dev:tempfile; agentdock-orchestrator: agentdock-core, agentdock-policy, agentdock-store, tokio, tracing, dev:rusqlite; src-tauri: agentdock-orchestrator, agentdock-policy, serde, serde_json, tauri

## 4. Public types and signatures

```rust
// crates/agentdock-policy/src/rules.rs (PR 2a)
/// The only classes a policy Allow rule can approve (Q1). Order is display order.
pub const AUTO_APPROVABLE: [PolicyClass; 3] = [PolicyClass::ReadOnly, PolicyClass::WorkspaceEdit, PolicyClass::Command];
/// A `match` with no wildcard arm: a new `PolicyClass` fails to compile here until it is placed.
pub fn auto_approvable(class: PolicyClass) -> bool;
/// `load_policy` minus the read: `None` = no file. `load_policy(path)` becomes
/// `read_policy_bytes(path)` + this; an `Err` from the read stays `Ignored { Io }`.
pub(crate) fn load_policy_bytes(bytes: Option<&[u8]>) -> PolicyLoad;

// rules.rs (PR 3b). Non-loosening like `tighten`: only `Approve` can change, and only to `AskUser`.
// `Approve` stands only when (class, ex.kind) is one of (ReadOnly, Read|Search|Think|Execute),
// (WorkspaceEdit, Edit), (Command, Execute) and the class has no flag: ReadOnly needs !runs_git && !secret_read
// (Q6, Q11); Command needs !runs_git (Q10; `kind: fetch` is `AutoKind::Other`); WorkspaceEdit needs
// !delete_or_move (Q12). `match`es on the class and on `AutoKind` with no wildcard arm.
pub fn exclude_from_auto(decision: PolicyDecision, class: PolicyClass, ex: &AutoExclusions) -> PolicyDecision;

// crates/agentdock-policy/src/classify.rs (PR 3b): facts for exclude_from_auto only; they never change `class`.
/// The ACP `kind` as the auto-approval path lists it. `Other` = absent, `other`, `fetch`, `delete`, `move`,
/// `switch_mode` and every string not listed here (fail closed for kinds added to ACP later).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AutoKind { Read, Search, Think, Edit, Execute, #[default] Other }
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AutoExclusions {
    pub kind: AutoKind,
    pub runs_git: bool,        // `git_rule` was entered for some segment (any git invocation, any class)
    pub delete_or_move: bool,  // a checked path with PathIntent::Delete, or a move field (move_path, update.move_path,
                               // new_path, MOVE_DESTINATIONS); never from the kind alone
    pub secret_read: bool,     // `is_secret_read` on a root-relative form (canonical or lexical) of a non-Cwd checked
                               // path; no lexical form → true
}
// Classification gains `pub exclusions: AutoExclusions` (`default()`, i.e. kind `Other`, on the early-return
// literals 2091, 2105, which are `unclassified` anyway).

// crates/agentdock-policy/src/rules_edit.rs (PR 2a: view; PR 2b: save)
/// Lowercase hex SHA-256 of the file bytes (`agentdock_core::sha256_bytes`), or "absent".
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PolicyDigest(pub String);

/// IPC-only (policy_settings_view.json `states`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClassState { Auto, Ask, DeniedByRule, UserOnly, NotOffered }

/// IPC-only (`file_states`). `Absent` and `Loaded` are `PolicyStatus::Loaded` split by the digest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyFileState { Absent, Loaded, DenyRulesOnly, Ignored }

/// IPC-only (`file_errors`): the variant of P4-3's `PolicyFileError`, never its text or the file content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyFileErrorKind { Io, Parse, Version, TooManyRules, BadId, DuplicateId, ReservedPrefix, AllowForUserOnlyClass }

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ClassSetting {
    pub class: PolicyClass,          // schema PolicyClass (TS: POLICY_CLASSES of src/ipc/contract.ts, reuse)
    pub state: ClassState,
    pub ui_managed: bool,            // `ui.auto.<class>` is present and well-formed
    pub rule_ids: Vec<String>,       // the hand-written rules that decide `state` (Deny, or an Allow not made by the UI)
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PolicySettingsView {
    pub file_state: PolicyFileState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_error: Option<PolicyFileErrorKind>,
    pub file_path: String,           // dunce display form, for "Copy path"
    pub digest: PolicyDigest,
    pub classes: Vec<ClassSetting>,  // all 13, AUTO_APPROVABLE first, then the PolicyClass declaration order
    pub ignored_rule_ids: Vec<String>, // Allow rules outside AUTO_APPROVABLE (Q1), never applied
}

/// One read of `path` (`read_policy_bytes`) feeds both: the digest of those bytes and
/// `load_policy_bytes` of the same bytes. A read error → (`Ignored { Io }`, `"unreadable"`).
pub fn load_with_digest(path: &std::path::Path) -> (PolicyLoad, PolicyDigest);

/// PR 2b. `Display` written by hand like `PolicyFileError` (`rules.rs` 211): `agentdock-policy` has no `thiserror`.
/// Messages name a key path, a rule id or a class, never a value or the file content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyEditError {
    ChangedOnDisk,                 // "policy.json changed on disk; reload it"
    FileInvalid,                   // the file does not load cleanly (DenyRulesOnly / Ignored), cannot be read, or the new file fails a `validate` check other than the rule count
    UnknownFields(String),         // key path only, e.g. "rules[2].scope"
    NotAutoApprovable(PolicyClass),
    DuplicateToggle(PolicyClass),  // the same class twice in `toggles` (same or opposite value)
    HandWrittenRule(PolicyClass),  // a hand Deny blocks "on", a hand Allow blocks "off"
    ReservedId(String),            // a `ui.auto.*` id that is not the settings screen's rule
    LoosenNotConfirmed,
    TooManyRules,
    Write,                         // I/O kind only
}

/// Pure: what the screen shows for `load` and the digest of the same bytes (from `load_with_digest`).
pub fn policy_settings_view(path: &std::path::Path, load: &PolicyLoad, digest: &PolicyDigest) -> PolicySettingsView;
/// PR 2b. Reads `path` once, checks, writes atomically, returns the view of the new file (§5 PR 2b).
pub fn save_toggles(
    path: &std::path::Path,
    toggles: &[(PolicyClass, bool)],
    expected: &PolicyDigest,
    confirm_loosen: &[PolicyClass],
) -> Result<PolicySettingsView, PolicyEditError>;
```

```rust
// crates/agentdock-orchestrator/src/approvals.rs (PR 4)
impl ApprovalService {
    /// `load_with_digest` now (like every request) and builds the view.
    pub fn policy_settings(&self) -> PolicySettingsView;
    /// Serialized by a `tokio::sync::Mutex<()>` of the service; logs `before`/`after` digests and the
    /// loosened / tightened classes with `tracing::info!`, never file content.
    pub async fn save_policy_settings(&self, toggles: Vec<(PolicyClass, bool)>, expected: PolicyDigest,
        confirm_loosen: Vec<PolicyClass>) -> Result<PolicySettingsView, PolicyEditError>;
}
// RuleSource::Fixed (tests) → policy_settings returns file_state Loaded with an empty path;
// save_policy_settings returns Err(Write) and writes nothing.
```

Note (2026-12-18, branch `docs/p4-7-followups`; review of #258): the `tracing::info!` field `tightened` is named `requested_off` in `save_policy_settings` (`approvals.rs`, #258). It lists the classes the request turned off (`auto: false`), taken from the request and not from the file, so a class that was not auto before is listed too: the meaning is weaker than "tightened". Reason: §11 allows one read of `policy.json` per save, and a tightened set would need a second read, as long as `save_toggles` keeps its return type. `loosened` is the `confirm_loosen` set. The text above is not rewritten.

```rust
// src-tauri/src/commands/policy_settings.rs (PR 4)
#[tauri::command] pub async fn policy_settings_load(state: tauri::State<'_, AppState>) -> Result<PolicySettingsView, IpcError>;
#[tauri::command] pub async fn policy_settings_save(state: tauri::State<'_, AppState>, toggles: Vec<ClassToggle>,
    digest: String, confirm_loosen: Vec<PolicyClass>) -> Result<PolicySettingsView, IpcError>;
// Bodies testable without a Tauri runtime, the `*_in` convention of commands/update.rs 123–306 and trust.rs 164–190:
pub(crate) async fn policy_settings_load_in(state: &AppState) -> Result<PolicySettingsView, IpcError>;
pub(crate) async fn policy_settings_save_in(state: &AppState, toggles: Vec<ClassToggle>, digest: String,
    confirm_loosen: Vec<PolicyClass>) -> Result<PolicySettingsView, IpcError>;
#[derive(serde::Deserialize)] pub struct ClassToggle { pub class: PolicyClass, pub auto: bool }
// IPC argument keys are Tauri's default camelCase: `toggles`, `digest`, `confirmLoosen` (no `rename_all` on the
// command; the existing convention, src/ipc/approvals.ts 313 `{ taskId, approvalId, ... }`).
// codes: policy_changed_on_disk, policy_file_invalid, policy_unknown_fields, class_not_auto_approvable,
//        policy_duplicate_toggle, class_has_hand_written_rule, policy_reserved_id, loosen_not_confirmed,
//        policy_too_many_rules, policy_write_failed; plus `starting` / `startup_failed` from AppState::ready()
//        (src-tauri/src/state.rs 112), shared by every command
```

```ts
// src/ipc/policySettings.ts (PR 5a) — mirrors of the IPC-only enums above (checked against policy_settings_view.json)
export const POLICY_CLASS_STATES = ['auto', 'ask', 'denied_by_rule', 'user_only', 'not_offered'] as const;
export const POLICY_FILE_STATES = ['absent', 'loaded', 'deny_rules_only', 'ignored'] as const;
export const POLICY_FILE_ERROR_KINDS = ['io', 'parse', 'version', 'too_many_rules', 'bad_id', 'duplicate_id', 'reserved_prefix', 'allow_for_user_only_class'] as const;
export const POLICY_SETTINGS_ERROR_CODES = [/* exactly the fixture's error_codes, 12 */] as const;
export type PolicySettingsErrorCode = (typeof POLICY_SETTINGS_ERROR_CODES)[number];
export interface ClassSetting { class: PolicyClass; state: (typeof POLICY_CLASS_STATES)[number]; ui_managed: boolean; rule_ids: string[] }
export interface PolicySettingsView {
  file_state: (typeof POLICY_FILE_STATES)[number];
  file_error?: (typeof POLICY_FILE_ERROR_KINDS)[number];   // absent when the Rust side skips it
  file_path: string; digest: string; classes: ClassSetting[]; ignored_rule_ids: string[];
}
export function isPolicySettingsView(v: unknown): v is PolicySettingsView;   // shape check, like isApprovalReveal
export async function policySettingsLoad(): Promise<PolicySettingsView>;
// invoke('policy_settings_save', { toggles, digest, confirmLoosen }); a code in POLICY_SETTINGS_ERROR_CODES is
// returned as { ok: false, error }, anything else is thrown (the approvalResolve pattern, approvals.ts 308–321).
export async function policySettingsSave(toggles: { class: PolicyClass; auto: boolean }[], digest: string,
  confirmLoosen: PolicyClass[]): Promise<{ ok: true; value: PolicySettingsView } | { ok: false; error: PolicySettingsErrorCode }>;
// src/components/PolicySettings.tsx — no props; loads its own data
export function PolicySettings(): JSX.Element;
```

## 5. Implementation steps

### PR 1 — tier wiring (P2-10b step 5, Q2, Q3)

1. Write the §6 PR 1 tests.
2. `tier.rs` `tighten`: replace the class-only `gated` with a `match (class, tier)` that has no wildcard arm: `GitPush | PrWrite | ExternalWrite` gated at `Tier3 | Tier4`; `Command` gated at `Tier4` only; every other class at every tier not gated. `Deny` and `AskUser` never change; tiers 0–2 change nothing. Update the doc comment and `tighten_tier3_asks_for_push_pr_external` (tier 4 now also lists `Command`; its closing assertion, lines 201–204, stays `WorkspaceEdit` at `Tier4` → unchanged).
3. `approvals.rs` `prepare` (1437): read `store.policy_tier_for_task(task)` next to the other store reads; on `Err` log `tracing::warn!(task_id, error kind)` and use `PolicyTier::Tier4`. The decision becomes `tighten(decide_for_role(..)?, class, tier)`. One call covers both roles: `decide_for_role` already picks `decide_reviewer` (`rules.rs` 169–186), so the reviewer path has no call site of its own.
4. `guarded.rs` 581: inside the existing `blocking` closure, read the tier the same way (error → `Tier4`) and wrap: `tighten(decide(operation_class(kind), PathVerdict::default(), &rules.load().file), operation_class(kind), tier)`.
5. README "Shared files", `decide` call sites line: P4-7 PR 1 wraps both (this packet's README edit already says so).

### PR 2a — allow-list, one-read loader, view (policy crate only)

1. Write the §6 PR 2a tests.
2. `AUTO_APPROVABLE`, `auto_approvable` (no wildcard arm) in `rules.rs`. Nothing calls them in `decide` yet (PR 3a).
3. Split `load_policy` (`rules.rs` 285–335) into `read_policy_bytes` (337, made `pub(crate)`) and `load_policy_bytes`; `load_policy` keeps its signature and behaviour (the existing `rules.rs` tests, among them `invalid_policy_keeps_only_usable_deny_rules` at 701, pass unchanged). `load_with_digest` reads once and passes the same bytes to the digest and to `load_policy_bytes` (review round 1, N14: no second read between digest and parse).
4. `policy_settings_view`: for each of the 13 classes, in the order `decide` uses (`rules.rs` 117–143: user Deny rules come before `requires_user`): any Deny rule of the class in `load.file` → `DeniedByRule` (its ids in `rule_ids`), for every class; `requires_user` → `UserOnly`; `!auto_approvable` → `NotOffered`; any Allow rule → `Auto` (`ui_managed` when `ui.auto.<class>` is one of them, other Allow ids in `rule_ids`); else `Ask`. `ignored_rule_ids` = Allow rules whose class is outside `AUTO_APPROVABLE` (from the parsed file; empty for `DenyRulesOnly` / `Ignored`, whose `load.file` holds no Allow rule). `file_state` from `load.status` and `digest == "absent"`.

### PR 2b — `save_toggles` (policy crate only)

1. Write the §6 PR 2b tests.
2. `save_toggles`, in this order (each failure writes nothing):
   1. `toggles` holds a class twice (same or opposite value) → `DuplicateToggle(class)`.
   2. One read: `read_policy_bytes` (the 256 KiB cap); a read error → `FileInvalid`. Digest of those bytes (`"absent"` if missing); `!= expected` → `ChangedOnDisk`.
   3. `load_policy_bytes` of **the same bytes**: status not `Loaded` → `FileInvalid` (fail closed: a broken file is never overwritten).
   4. Parse the same bytes as `serde_json::Value`: a top-level key other than `version` / `rules`, or a rule key other than `id` / `class` / `decision` / `created_by_user` → `UnknownFields("<path>")` (the P6-4 rule: re-serializing would drop it).
   5. Any toggle class with `!auto_approvable` → `NotAutoApprovable(class)`.
   6. A rule whose id starts with `ui.auto.` but is not exactly `{ id: "ui.auto.<its class>", decision: allow }` with that class in `AUTO_APPROVABLE` → `ReservedId(id)`.
   7. For each toggle: `true` on a class with a Deny rule, or `false` on a class with a hand-written Allow rule (not `ui.auto.*`) → `HandWrittenRule(class)`. Otherwise add (`created_by_user: true`) or remove `ui.auto.<class>`; other rules keep their order, new rules are appended.
   8. Loosened = the set of classes in `Auto` after and not before. `confirm_loosen`, as a set, must equal it exactly (empty when nothing loosens): same members, not the same count → else `LoosenNotConfirmed`. Duplicates inside `confirm_loosen` are folded before the compare.
   9. `validate` the new file: `TooManyRules` from the 64-rule limit → `TooManyRules`; any other `validate` error (it cannot happen for a file that loaded cleanly plus `ui.auto.*` rules, but is not assumed) → `FileInvalid`.
   10. No change → return the current view, write nothing. Else `serde_json::to_vec_pretty` + `\n`, write `policy.json.tmp` (create the parent folder), `sync_all`, `rename`; on any error remove the temp file (ignore a removal error) → `Write`. Return the view of the new bytes (with their digest).

### PR 3a — engine allow-list (Q1)

1. Write the §6 PR 3a tests; change the tests listed in §3 first so they fail for the right reason: each test that needs a push or PR write to run approves it as the user (`guarded_operations.rs` already has `decide(UserDecision::Approve)`; the `publish_push.rs` crash child approves through the service before the effect point) or, where the test is about the policy itself, asserts `AskUser`.
2. `decide`: the Allow lookup becomes `of_class(Allow).filter(|_| auto_approvable(class)).next()`; the `GitPush`/`created_by_user` condition (line 136) is removed because `GitPush` is no longer reachable. Deny rules still apply to every class. Update the module docs (lines 7–11).
3. `RuleSource::load` (`approvals.rs` 1395): after each load, `tracing::warn!(rule_ids = ?ids, "allow rules outside the auto-approvable classes are ignored")` when any exist (ids only). The load runs per request, so the line repeats per request; it is not deduplicated (no subscriber in alpha, Known limitations).
4. After this PR `execute_guarded` can no longer be policy-approved: every `operation_class` (`approvals.rs` 787–799) is outside the allow-list. Its `tighten` stays (defense in depth); from here on the source scan (A2) is what notices its removal, see §11.

### PR 3b — exclusion facts and `exclude_from_auto` (policy crate, plus `client_fs.rs` switching to the shared `lexical_relative`; Q6, Q10, Q11, Q12, kind allow-list)

1. Write the §6 PR 3b tests.
2. Move `lexical_relative` to `path_scope/lexical.rs` (a platform flag parameter instead of the compile-time target check, so the classifier passes its `Platform`); `client_fs.rs` passes the compile-time value, so its behaviour is unchanged.
3. `classify_permission_scanned` (`classify.rs` 1670–2188, behind `classify_permission`) fills `Classification.exclusions`:
   - `kind`: from the `kind` string (1799): `read`, `search`, `think`, `edit`, `execute` map to their variant; anything else, or no kind, is `Other`.
   - `runs_git`: `git_rule` (`classify/rules.rs` 2014) sets `out.runs_git = true` before it decides anything, so `git fetch origin` (`unclassified`) also sets it; the sub-command merge (768–771) ORs it like `git_checks`. Nothing reads `git_checks` for this.
   - `delete_or_move`: true when any entry of `checks` has `PathIntent::Delete` (Codex `type: delete` or a `delete` key, 2045–2051; `kind: delete` locations), or the request has a move field: `changes[*].move_path` or `changes[*].update.move_path` (2053–2066), or a `rawInput` key in `MOVE_DESTINATIONS` (1235, 1983; `new_path` included). The kind is not consulted.
   - `secret_read`: in the path loop (2118–2180), for every entry whose intent is not `PathIntent::Cwd`: `is_secret_read` on (a) the canonical form of an `Allow`ed path, relative to the scope root that holds it, with `/` separators, and (b) the lexical root-relative form: `lexical_relative(raw, base, roots, windows)` for an absolute `raw` (`base` = the canonical working directory, the classifier's existing parameter), and for a relative `raw` (after `cd` handling) the lexical join of `base`'s root-relative form and `raw`. A form that is empty because the checked path **is** a scope root is not passed to `is_secret_read` (no flag from it). If the lexical form cannot be derived at all (`lexical_relative` returns `None`), `secret_read = true`. The raw string itself is never judged.
   - The early-return literals (2091, 2105) use `AutoExclusions::default()`. `class` is never changed by these facts.
4. `exclude_from_auto` in `rules.rs` (§4).

### PR 3c — engine wiring, `allow_once` only (Q5), end to end

1. Write the §6 PR 3c tests.
2. `classify_checked` (`approvals.rs` 1368) also returns `c.exclusions` (`AutoExclusions::default()` when there is no scope: that branch already returns `unclassified` with `any_ask`, `approvals.rs` 1377–1383, so nothing is approved there); update its test callers 2461, 2472, 2481.
3. `prepare` computes `exclude_from_auto(tighten(decide_for_role(..)?, class, tier), class, &exclusions)` (`tighten` stays the innermost wrapper of the decision call, so the source scan of A2 still matches).
4. Q5, in `prepare` after the `recorded` options are built (1502–1521) and before the payload: if the decision is `Approve` and `recorded` holds an `AllowAlways` but no `AllowOnce`, the decision becomes `AskUser`. The check reads `recorded`, never the raw `options`: an `allow_once` that `prepare` dropped (unknown kind, or `option_id` longer than `OPTION_TEXT` = 256, line 76) does not count, because `first_option` (1169, used by `resolve_locked` at 1218) can only answer with a recorded option. Nothing changes in `resolve_locked`: user decisions keep `[AllowOnce, AllowAlways]`, and a request with no recorded allow option keeps `builtin.no_allow_option`.
5. The PR description records, for each of the three switches, which ACP `kind` the Claude Code, Codex and Gemini adapters send: `read_only` (their read, search and listing tools), `workspace_edit` (edit, write and patch tools), `command` (shell tools), plus fetch; each entry names the adapter version and the source (a live session's `approval.requested` events, or the adapter's published source at a commit). For every (agent, switch) pair where the agent sends no kind or a kind outside the allow-list, PR 5b's wording of that switch adds "No effect for <agent>: it does not tell AgentDock what kind of request it sends." (zh-TW 「對 <agent> 沒有作用：它沒有告訴 AgentDock 請求的種類。」). PR 5b links this record in its description; without it PR 5b does not merge.

### PR 4 — IPC

1. Write the §6 PR 4 tests.
2. `ApprovalService::policy_settings` / `save_policy_settings` (§4): the path comes from `RuleSource::File`; the view uses `load_with_digest` (one read); the save runs in `spawn_blocking` while holding the service's new `tokio::sync::Mutex<()>`; on success `tracing::info!(before, after, loosened, tightened)`.
   - Note (2026-12-18, branch `docs/p4-7-followups`; review of #258): the `tracing::info!` field `tightened` is named `requested_off` in `save_policy_settings` (`approvals.rs`, #258). It lists the classes the request turned off (`auto: false`), taken from the request and not from the file, so a class that was not auto before is listed too: the meaning is weaker than "tightened". Reason: §11 allows one read of `policy.json` per save, and a tightened set would need a second read, as long as `save_toggles` keeps its return type. `loosened` is the `confirm_loosen` set. The text above is not rewritten.
3. `commands/policy_settings.rs`: each command is a one-line wrapper of its `*_in` body; both bodies call `AppState::ready()` first (`src-tauri/src/state.rs` 112: `starting` / `startup_failed`, the codes every command already returns; the fixture's `error_codes` lists the ten `PolicyEditError` codes and these two); `toggles` is a list of `{ class, auto }` only (no "all", no wildcard); the IPC keys are camelCase (`confirmLoosen`, §4); each `PolicyEditError` variant maps to its code in an exhaustive `match`; messages never contain file content.
4. Registration in the five places of CONVENTIONS §0 rule 8.

### PR 5a — Settings → Approvals, read-only

1. Write the §6 PR 5a tests.
2. `SETTINGS_SECTIONS` becomes `['agents', 'projects', 'approvals', 'updates']` (P6-4 adds `checks` next to it); `LABELS.approvals = 'settings.section.approvals'`.
3. `PolicySettings`: loads `policy_settings_load` on mount. Three rows for the `AUTO_APPROVABLE` classes show their `state` as a switch that is **disabled in PR 5a** (PR 5b enables it): `auto` on, `ask` off; a `denied_by_rule` row shows it off with the rule ids; an `auto` row with hand-written `rule_ids` shows it on with "Allowed by your rule <id>; edit policy.json to change it". The switch is `<input type="checkbox" role="switch">` with its label, `checked` = `state == auto`, and a visible state text next to it ("Auto-approved" / "Asks you"), so the state does not depend on colour. The rule that PR 5b uses to enable a switch is fixed here: enabled only when `file_state ∈ {loaded, absent}` **and** (`state == ask`, or `state == auto && ui_managed && rule_ids.length == 0`); in every other case it is disabled and `aria-describedby` points at the visible reason (broken file, your Deny rule, your Allow rule, save in progress; during a save the switch is `aria-disabled`, not `disabled`, §5 PR 5b step 2). The other ten rows are a read-only list: `user_only` → "Only you can approve this", `not_offered` → "AgentDock never auto-approves this", `denied_by_rule` → "Always denied by your rule <id>". `ignored_rule_ids` non-empty → a note that those hand-written rules are ignored. The UI never decides a state itself; it shows `state` (P4-4 §11). Each disabled switch has `aria-describedby` pointing at the text that says why.
4. Wording (both languages):
   - `read_only` row: "Reading files inside the task worktree. Git commands and reads that name a secret file directly (`.env`, private keys) still ask. Searching, listing or reading a whole folder or a wildcard pattern (`grep -r`, `rg`, a search tool, a read tool with a pattern such as `**/.env`) can still show the contents of secret files without asking; only a read that names a secret file directly asks. A secret in a file with an ordinary name is not recognised." zh-TW: 「讀取 task worktree 內的檔案。git 指令與直接點名機密檔（`.env`、私鑰）的讀取仍會問。搜尋、列出或讀取整個資料夾或萬用字元樣式（grep -r、rg、搜尋工具、讀取工具用 `**/.env` 這類樣式讀檔）時，仍可能顯示機密檔內容而不會問；只有直接點名機密檔的讀取才會問。名稱普通的檔案裡的機密無法辨識。」
   - `workspace_edit` row: "Creating and changing files inside the task worktree. Deleting and moving files still ask." zh-TW: 「建立與修改 task worktree 內的檔案。刪除與搬移檔案仍會問。」
   - `command` row: "Equals running code from the task worktree. Covers fixed build and test forms (`cargo build|check|test|clippy`, `cargo fmt --check`, `npm|pnpm|yarn test`, `go test`, `dotnet build|test`, `pytest`, `python -m pytest`) and also any `npm|pnpm|yarn run <script>` and any `make <target>` the repository defines, including existing deploy or release scripts. What this code (scripts, builds and tests) does itself (network access, git push, deploy) AgentDock cannot see and does not ask about again. Of the requests the agent sends directly, web fetches and git commands still ask. Pipelines, `&&` and unknown programs always ask." zh-TW: 「等於執行 task worktree 裡的程式碼。涵蓋固定的建置與測試形式（`cargo build|check|test|clippy`、`cargo fmt --check`、`npm|pnpm|yarn test`、`go test`、`dotnet build|test`、`pytest`、`python -m pytest`），也涵蓋 repo 定義的任何 `npm|pnpm|yarn run <script>` 與 `make <target>`，包括既有的部署或發布 script。這些程式碼（script、建置與測試）自己做的事（連網、git push、部署），AgentDock 看不到也不會再問。agent 直接送出的請求中，web fetch 與 git 指令仍會問。管線、`&&` 和不認得的程式一律會問。」 Sentences tested verbatim (both languages), compared as plain text with the backticks removed: the "What this code…" sentence, the "Searching, listing or reading…" sentence and the outside-the-worktree sentence of the section text.
   - Section text: applies to every project; only to sessions AgentDock started in trusted workspaces and to requests that reach AgentDock; an agent in its own auto or bypass mode is not governed by these switches; "Requests sent to AgentDock that name a path outside the worktree always ask or are refused." (zh-TW 「送到 AgentDock、而且點名 worktree 外路徑的請求，一律會問或被拒絕。」; what code run by `command` touches is not such a request). No tier sentence until P2-10b merges (Known limitations); P2-10b adds "in tier 4 projects commands still ask" with its tier UI.
   - No text says "full access", "skip confirmations" or that AgentDock controls the agent's own modes.
5. `file_state` `deny_rules_only` / `ignored`: a banner ("policy.json could not be read: only its Deny rules apply" / "…: every request asks you"), the `file_error` kind, the file path with "Copy path", no Reset button. "Reload" calls `policy_settings_load`.

### PR 5b — switches that save

1. Write the §6 PR 5b tests.
2. The three switches are enabled by exactly the rule of §5 PR 5a step 3 (`file_state ∈ {loaded, absent}` and (`state == ask`, or `state == auto && ui_managed && rule_ids.length == 0`)). While a save is in flight every switch is `aria-disabled="true"` and ignores clicks and keys, with "Saving…" as the `aria-describedby` reason. It does not get the `disabled` attribute during a save: a focused element that becomes `disabled` loses focus to `<body>` in Chromium (WebView2), and jsdom does not reproduce that. Switches that can never change (step 3 of PR 5a) keep `disabled`. After each successful save the returned view replaces the current one, **including its `digest`**; the next save sends that digest, never the one loaded at mount (review round 1, N13).
3. Turning a switch on opens a confirm dialog built on `ModalDialog` (`src/components/ModalDialog.tsx`, #232): `titleId` on the dialog heading, `canClose={!saving}` (Escape does nothing while the save runs), outside inert, Tab kept inside, and focus back on the opener (the switch) on close. `ModalDialog` focuses its own section in its effect; `PolicySettings`, its parent, moves focus to Cancel in an effect that runs when the dialog opens (a parent's effect runs after the child's), so focus starts on Cancel. `ModalDialog`'s `onKeyDown` stops Escape from bubbling, so the Settings overlay's `window` listener (`SettingsView.tsx` 32) does not fire; since #234 (`75777bb`, `ModalDialog.tsx` 33–50) its fallback for focus on `<body>` also listens on `window` in the capture phase with `stopImmediatePropagation` and honours `canClose`, so Escape with focus on `<body>` closes only the dialog, and not while saving. The error text still takes focus after a failed "Allow" (below), for screen readers: it announces the failure where the user is, instead of leaving focus on a dialog section with no visible change. No keyboard shortcut confirms. "Allow" sends `policy_settings_save` with `confirmLoosen: [<that class>]`. When the result would have both `workspace_edit` and `command` on, the same dialog adds the arbitrary-program warning and needs a second "I understand" check before "Allow" is enabled (wording only: the backend already requires the confirmation). Turning a switch off saves at once with `confirmLoosen: []`.
4. Error texts: a `Record<PolicySettingsErrorCode, MessageKey>` in `PolicySettings.tsx`, so `npm run typecheck` fails when a code has no text; zh-TW and en-US for each. An error is shown in an element with `role="alert"`. When "Allow" fails, the dialog stays open, shows the error inside it and moves focus to the error text (`tabIndex={-1}`); a failed switch-off (no dialog) shows the alert under the switches and moves focus to it (`tabIndex={-1}`). Tests assert `document.activeElement` after the failure and that the component called `focus()` on the alert (jsdom does not blur an element that becomes disabled, so a test cannot rely on the browser's own focus loss).
5. Merge condition of PR 5b: the PR description links PR 3c's kind record (§5 PR 3c step 5, adapter versions and sources) and lists the "No effect for <agent>" notes it added, or states that none was needed.
   - Note (2026-12-18, branch `fix/auto-approve-opaque-requests`): the `workspace_edit` switch has no effect for Codex (codex-acp 2.9.0). Codex sends `kind: edit`, but its patch requests show neither `rawInput` nor a diff, so every one of them asks whatever the switch says (`opaque_edit_asks_with_edit_allow`). PR 5b's wording of that row adds a "No effect for Codex" note; the reason differs from the template above (Codex does send a kind): for example "No effect for Codex: its edit requests do not show AgentDock what they change, so they always ask." (zh-TW 「對 Codex 沒有作用：它的修改請求沒有讓 AgentDock 看到要改什麼，所以一律會問。」).
   - Note (2026-12-18, branch `fix/auto-approve-diff-binding`, review of #252): a diff counts only when its `path` has the same lexical form as a `locations[].path` (`lexical_form`, the root-relative form of Q11), and every diff `path` is checked by P4-1 as `PathIntent::Write`. A Codex-shaped request with a diff of another file still asks; one with a diff path outside the worktree, or an empty one, is `unclassified` and P4-1 denies or asks. Gemini CLI 0.72 sends the same string in both (v0.72.0, `6b254d0`: `packages/cli/src/acp/acpSession.ts` 756–758 and 795–801 take the diff path from `confirmationDetails.filePath` and the locations from `invocation.toolLocations()`; both are `this.resolvedPath` in `packages/core/src/tools/edit.ts` 542–543 and 865 and `write-file.ts` 287–288 and 348), so its edits are still approved.
   - Note (2026-12-18, branch `fix/auto-approve-diff-followups`, reviews of #254 and #256): the sentence above that a request with a diff path outside the worktree or an empty one "is `unclassified`" no longer holds. The class no longer changes; P4-1 still denies (`builtin.path_scope`) or asks, and `AutoExclusions::diff_not_allowed` keeps it from auto-approval (§1 AutoExclusions Note).
   - Note (2026-12-18, same branch; inference from source, not run with a live session): the `command` switch has no effect for Gemini CLI 0.72. Its permission requests carry no `rawInput` for any tool (`packages/cli/src/acp/acpSession.ts` 795–801 at v0.72.0), so a shell request has no command and is `unclassified` ("execute or unknown kind without a command"). PR 5b checks this with a live Gemini session (an `approval.requested` event) before it adds a "No effect for Gemini" note to the `command` row.
   - Note (PR 5b, 2026-12-25): the kind record of §5 PR 3c step 5 is in the description of #250, read from adapter sources (claude-agent-acp 0.109.1, codex-acp 2.9.0, Gemini CLI 0.72.0), not from live sessions. The Codex note of the `workspace_edit` row is on screen since PR 5a. No "No effect for Gemini" note is added: the live check above has not been run. PR 5b also changes `src/ipc/policySettings.ts` (not listed in §3): `policySettingsSave` returns the IPC `message` next to the code, because only it names the key path or the rule id that the step 6 table shows for `policy_unknown_fields` and `policy_reserved_id`. After a failure that needs a Reload, "Allow" in the open dialog is disabled, so the stale digest is not sent again.
6. State × UI exit table (CONVENTIONS §0 rule 10 (c)); every code of `POLICY_SETTINGS_ERROR_CODES` has a row:

| State | What the user sees | What they press | Command | Result |
| --- | --- | --- | --- | --- |
| loaded / absent | switches | a switch on → dialog → Allow | `policy_settings_save` (`confirmLoosen` = that class) | new view and digest; or a code below |
| confirm dialog open | warning text | Cancel or Escape | — | switch unchanged, focus back on it |
| loading on mount | "Loading…" | — | `policy_settings_load` | the view; or the next row |
| initial load failed (any error, a code of `starting` / `startup_failed` or an exception) | a `role="alert"` error, no switches | Reload | `policy_settings_load` | the view |
| Allow failed | the dialog stays open with a `role="alert"` error, focus on it | Cancel / Escape, then Reload | `policy_settings_load` | the row below for that code |
| exception that is not an IPC code (`policySettingsSave` throws) | a generic `role="alert"` error ("Could not save. Reload to see the current rules."), in the dialog if it is open | Cancel / Escape, then Reload | `policy_settings_load` | current view |
| saving | switches `aria-disabled`, focus kept | — | — | the result of the save |
| switch off | — | a switch off | `policy_settings_save` (`confirmLoosen: []`) | new view and digest |
| `policy_changed_on_disk` | "policy.json was changed outside AgentDock. Reload to see the current rules." | Reload | `policy_settings_load` | current view; nothing was written |
| `policy_file_invalid` | "policy.json cannot be changed here because it does not load cleanly." | Copy path; Reload after fixing the file | `policy_settings_load` | current view (banner) |
| `policy_unknown_fields` / `policy_reserved_id` / `class_has_hand_written_rule` | the message by code, with the key path, rule id or class | Copy path, then edit the file by hand; Reload | `policy_settings_load` | current view |
| `policy_too_many_rules` | "policy.json already has 64 rules; remove rules by hand to add this one." | Copy path; Reload | `policy_settings_load` | current view |
| `class_not_auto_approvable` / `policy_duplicate_toggle` / `loosen_not_confirmed` | "AgentDock could not apply this change." (the UI never sends these; seeing one is a bug) | Reload | `policy_settings_load` | current view |
| `policy_write_failed` / `starting` / `startup_failed` | the message by code | Retry (the same request) or Reload | `policy_settings_save` / `policy_settings_load` | as above |
| deny_rules_only / ignored | banner, switches disabled | Copy path; Reload after fixing the file | `policy_settings_load` | current view |
| closed Settings during a save | — | reopen Settings → Approvals | `policy_settings_load` | the file's real state |

## 6. Tests to write first

Every invariant row of the table at the end of this section names its precondition assertion (so a test cannot pass because its setup never happened) and a mutation that must make a test fail. Temp directories contain a space and CJK characters (CONVENTIONS §5).

PR 1 (`approvals_adversarial.rs`, `guarded_operations.rs`, `decide_call_sites.rs`, `tier.rs` unit tests):

| Test | Expected |
| --- | --- |
| `every_decide_call_site_is_tightened` | walks `crates/agentdock-orchestrator/src/**/*.rs` recursively (`env!("CARGO_MANIFEST_DIR")`). Per file: strip comments, string and char literals; remove each `#[cfg(test)]` that is followed by any number of further `#[...]` attributes and then `mod <name> {`, together with that module's braces (only those blocks; code after them is still scanned; `approvals.rs` 2379–2381 has `#[cfg(test)]`, `#[allow(clippy::unwrap_used, …)]`, `mod tests {`, and its `decide(` calls at 2462–2484 must not be reported). Then: every `\b(decide|decide_for_role|decide_reviewer)\s*\(` (the `(` may be on the next line) that is not a `fn` definition is immediately preceded, ignoring whitespace and newlines, by `tighten(`; no `use` line renames one of the three names (`\b(decide|decide_for_role|decide_reviewer)\b\s+as\b`); no bare use of the three names that is not a call, a `fn` definition or a plain `use` import (a function pointer would escape the scan). Precondition: at least 2 calls found, one in `approvals.rs` and one in `guarded.rs` |
| `scanner_flags_hidden_calls` | the scanner of the test above, on fixture strings: a call split over lines without `tighten` → flagged; `use agentdock_policy::rules::decide as d;` → flagged; `let v = vec![decide(c, p, f)];` (inside a macro) → flagged; `map(decide_for_role)` (a function pointer) → flagged; `tighten(\n decide(c, p, f), c, t)` → accepted; `decide(` inside a comment or a string → not seen; a call inside `#[cfg(test)] mod t { .. }` → not seen, and a call after that module → flagged; `#[cfg(test)] #[allow(x)] mod t { decide(c, p, f) }` and the same with the attributes on separate lines → not seen; `#[cfg(test)] fn helper() { decide(c, p, f) }` (not a module) → flagged. Precondition: the fixture of the accepted form yields exactly one call |
| `tier4_command_allow_rule_asks_user` | a project at tier 4 (`project.registered` + `project.policy_tier_changed`), a `command` Allow rule (file), `cargo test` request → `approval.requested`, no policy `approval.resolved`, pending card. Precondition: the same request with the project at tier 3 is approved by policy in the same test |
| `tier3_push_allow_rule_asks_user_guarded` | tier 3, `git_push` Allow rule (`created_by_user`), `execute_guarded` → pending, no policy resolution. Precondition: at tier 2 the same rule approves (this precondition is replaced in PR 3a, see A2) |
| `tier_read_error_is_tier4` | a task of a registered project; a second `rusqlite` connection to the harness store file (`事件 store.db`) runs `PRAGMA ignore_check_constraints = ON` and sets `projects.policy_tier = 9`, which the `CHECK (policy_tier BETWEEN 0 AND 4)` of migration `0006_project_registry.sql` line 8 would otherwise refuse; `tier_column` (`crates/agentdock-store/src/projects.rs` 35–43) then fails on `PolicyTier::try_from`. Precondition: `store.policy_tier_for_task(task).is_err()`, and the same request was auto-approved by the `command` rule before the write. Then a `command` request → pending, no policy resolution. Deleting the project row is not an injection: no row reads as `Tier2` (`projects.rs` 87–88) |
| `tier2_unchanged` | tier 2 and a project without a recorded tier: the `command` rule approves as before |
| `tighten_tier3_asks_for_push_pr_external` (updated), `tighten_tier4_asks_for_command`, `tighten_never_loosens` (unchanged) | tier 3: only push / PR / external gated; tier 4: those and `Command`; `WorkspaceEdit` and `ReadOnly` never |

The source scan is auxiliary. The behaviour tests (`tier4_command_allow_rule_asks_user`, `tier_read_error_is_tier4`, `tier3_push_allow_rule_asks_user_guarded` until PR 3a) are the main protection; the scan exists because after PR 3a nothing else notices a removed `tighten` on the guarded path (§11). It is a text scan, not a parser: a call reached through a trait object or a re-export from another crate is out of its reach, and the review of each PR still checks call sites by hand (§12).

PR 2a (`crates/agentdock-policy/tests/policy_edit.rs`, `rules.rs` unit tests):

| Test | Expected |
| --- | --- |
| `auto_approvable_is_exactly_three` | over an exhaustive list of all 13 classes (built from a no-wildcard `match`; precondition: the list has 13 distinct entries) the set where `auto_approvable` is true equals `AUTO_APPROVABLE` = {`read_only`, `workspace_edit`, `command`} |
| `load_policy_bytes_matches_load_policy` | for an absent file, a valid file, a `DenyRulesOnly` file and an `Ignored` file: `load_policy(path)` equals `load_policy_bytes(read_policy_bytes(path))`. Precondition: the four statuses are the four expected ones |
| `view_digest_and_load_share_one_read` | `load_with_digest` on a file: the digest equals `sha256_bytes` of the bytes the load parsed (the test replaces the file between two calls and checks each result pair is consistent with one version, never mixed) |
| `hand_deny_beats_ui_allow_in_view` | `ui.auto.command` and a hand Deny for `command` → view state `DeniedByRule`; a hand Deny for `pr_merge` → `DeniedByRule`, not `UserOnly` (the order of `decide`) |
| `view_lists_ignored_allow_rules` | a hand `git_push` Allow → its id in `ignored_rule_ids`, `git_push` state `NotOffered` |
| `view_states_cover_every_class` | an empty file → 3 rows `Ask`, the user-only classes and `config_write` `UserOnly`, the rest `NotOffered`; 13 rows in the documented order |

PR 2b (`crates/agentdock-policy/tests/policy_edit.rs`):

| Test | Expected |
| --- | --- |
| `user_only_class_cannot_be_set_auto` | for every class outside `AUTO_APPROVABLE`: `save_toggles(.., [(class, true)], .., [class])` → `NotAutoApprovable`; file bytes unchanged, no `.tmp` left. Precondition: the same call with `command` succeeds on a copy of the file |
| `invalid_file_refuses_save_and_stays_unchanged` | a `DenyRulesOnly` file (valid JSON, a `pr_merge` Allow) and an `Ignored` file (not JSON): `FileInvalid`, bytes unchanged. Precondition: `load_policy` reports that status |
| `changed_on_disk_refused` | view, change the file, save with the old digest → `ChangedOnDisk`, file as changed |
| `unknown_field_refused` | `"note": "x"` at the top level and `"scope": "x"` inside a rule → `UnknownFields` naming the path, bytes unchanged |
| `duplicate_toggle_refused` | `[(command, true), (command, true)]` and `[(command, true), (command, false)]` → `DuplicateToggle(command)`, bytes unchanged. Precondition: `[(command, true)]` alone succeeds on a copy |
| `loosen_needs_exact_confirm_set` | `command` on with `[]` → `LoosenNotConfirmed`; with `[read_only]` (right count, wrong class) → `LoosenNotConfirmed`; with `[command, read_only]` (superset) → `LoosenNotConfirmed`; with `[command]` → ok. `command` and `read_only` on together with `[command]` only (one of two) → `LoosenNotConfirmed`; with `[command, read_only]` → ok. Each refused call leaves the bytes unchanged |
| `tighten_needs_no_confirm` | with `ui.auto.command` present (precondition: `load_policy` shows the rule), `command` off with `[]` → ok and the rule is gone |
| `hand_written_rules_preserved` | a hand Deny (`external_write`), a hand Allow (`workspace_edit`, id `mine`) and a hand `git_push` Allow, in that order: toggling `command` on keeps them in order and appends `ui.auto.command` |
| `hand_written_rule_blocks_toggle` | `command` on while a hand Deny for `command` exists → `HandWrittenRule`; `workspace_edit` off while `mine` allows it → `HandWrittenRule` |
| `reserved_id_misuse_refused` | a hand rule `ui.auto.command` with class `git_push` → `ReservedId` |
| `too_many_rules_refused` | a file with 64 valid rules, `command` on → `TooManyRules`, bytes unchanged |
| `absent_file_save_creates_v1` | no file, digest `absent`, `command` on → file with `version: 1` and exactly `ui.auto.command` |
| `no_change_writes_nothing` | toggling an already-on class on → same digest, file mtime and bytes unchanged |
| `rename_over_existing_file` | a second save over an existing file succeeds (Windows CI runs it too) |
| `failed_write_leaves_file_and_no_tmp` | `policy.json.tmp` is created as a **directory** before the save, so creating the temp file fails → `Write`; `policy.json` bytes unchanged. A second case, a unit test in `rules_edit.rs` (integration tests cannot see `#[cfg(test)]` code), makes the failure happen after the temp file exists (a `#[cfg(test)]` fault hook between `sync_all` and `rename`): `Write`, `policy.json` unchanged, and no `policy.json.tmp` file left. Precondition: the same save without the fault succeeds |

PR 3a:

| Test | Expected |
| --- | --- |
| `allow_outside_allow_list_never_approves` (`rules.rs`, replaces `git_push_allow_requires_created_by_user`) | `git_push`, `pr_write`, `external_write` Allow rules with `created_by_user: true` → `AskUser`; their Deny rules → `Deny`. Precondition: the same file shape with class `command` → `Approve` |
| `push_allow_rule_never_auto_approves_guarded` (`guarded_operations.rs`, replaces PR 1's tier-3 test) | tiers 0–4: a `git_push` Allow rule leaves the operation pending; the user's approval then runs it. Precondition: the guarded path still writes `approval.requested` (the request reached the decision) |
| the tests changed by the §3 PR 3a list | still pass, now with user approvals |

PR 3b (`rules.rs` unit tests, `classify_cases.rs`):

| Test | Expected |
| --- | --- |
| `exclude_from_auto_table` | for every class (exhaustive list) × every `AutoKind` × each single flag × `Approve` / `Deny` / `AskUser`: `Approve` stands only for the (class, kind) pairs of §4 with no flag of that class; `Deny` and `AskUser` never change. Rows that must hold: (`Command`, `Execute`, `runs_git`) → `AskUser`; (`Command`, `Other`) → `AskUser`; (`WorkspaceEdit`, `Edit`, `delete_or_move`) → `AskUser`; (`ReadOnly`, `Execute`, no flag) → `Approve`. Precondition: the lists have 13 classes and 6 kinds, and at least one combination per auto-approvable class yields `Approve` |
| `exclusion_facts_from_classifier` | each row asserts the class first (precondition: the flag is not checked on a request that classifies elsewhere). The test creates the files it names in a temp worktree (`README.md`, `.env`, `.env.example`, `sub/.env.local`, `keys/id_rsa`, `k.pem`, `plain.txt`, `a.txt`) before classifying. Rows: `kind: fetch` with `{"url": "https://example.com"}` → `command`, kind `Other`; `kind: delete` of `a.txt` and `kind: move` → `workspace_edit`, `delete_or_move`; Codex `kind: edit` with `changes: {"a.txt": {"type": "delete"}}` → `workspace_edit`, `delete_or_move`; the single-key Codex form `changes: {"a.txt": {"delete": {"content": "x"}}}` (no `type`) → `workspace_edit`, `delete_or_move`; `kind: edit` with `{"file_path": "a.txt", "new_path": "b.txt"}` → `workspace_edit`, `delete_or_move`; `kind: edit` with `{"file_path": "a.txt", "destination": "b.txt"}` → `unclassified` with a reason containing "edit rawInput field not in the known list" (precondition: the same request without `destination` classifies `workspace_edit`, so the row fails for the right reason). Every `kind: edit` row (the Codex `changes` rows included) carries `locations: [{"path": <absolute a.txt>}]`, as the adapters send it; Codex `kind: edit` with `changes: {"a.txt": {"type": "update", "move_path": "b.txt", …}}` and the same with `update.move_path` → `workspace_edit`, `delete_or_move`; a plain `kind: edit` of `a.txt` → `workspace_edit`, no `delete_or_move`; `kind: read` of the relative `.env`, `sub/.env.local`, `keys/id_rsa`, `k.pem` → `read_only`, `secret_read`; `kind: read` of the **absolute** path of `README.md` → `read_only`, no `secret_read`; of the absolute path of `.env` → `secret_read`; `.env.example` → no `secret_read`; `kind: execute` `cat .env` (Unix platform) and `Get-Content .env` (Windows platform) → `read_only`, `secret_read`; `grep -r KEY .`, `grep -r KEY sub` and `rg -uu KEY` → `read_only`, no `secret_read`; `kind: read` with `{"paths": ["keys/*.pem"]}` and with `{"paths": ["sub/**/.env"]}` → `read_only`, no `secret_read`; `kind: search` with the **absolute path of the worktree root** → `read_only`, no `secret_read` (the empty root-relative form is not judged) (these rows pin the gaps of §1 Q11; a PR that closes one flips its rows); a `kind: search` with only `{"pattern": "KEY", "glob": "**/.env"}` → `unclassified`; `git status` in a repository root → `read_only`, `runs_git`; `git fetch origin` → `unclassified`, `runs_git` (so `git_rule` really ran); `cargo test` → `command`, kind `Execute`, no flag. Links (`.env` → `plain.txt`, and `notes.txt` → `.env`): both requests → `read_only` with `secret_read`; precondition: the scope answers `Allow` for both. Link rows may be skipped only on Windows, and only when `std::os::windows::fs::symlink_file` fails with OS error 1314 (no Developer Mode or `SeCreateSymbolicLinkPrivilege`): the test prints `SKIPPED link rows: OS error 1314` and the PR description records which runs skipped. Under `cfg(unix)` there is no skip path: a failed `std::os::unix::fs::symlink` fails the test, so the Linux CI job always exercises both rows. Any other Windows error also fails |
| `exclusions_never_change_class` | for the inputs above, `class` equals what `classify_permission` returned before PR 3b (a table frozen from main) |
| `every_kind_is_listed_or_asks` | for each ACP kind of the schema (`read`, `edit`, `delete`, `move`, `search`, `execute`, `think`, `fetch`, `switch_mode`, `other`), no kind, and an unknown `"future_kind"`, a representative request (a command, a location, or both) is classified and passed to `exclude_from_auto(Approve, ..)`: the result is `Approve` only for the pairs of §4. Precondition: `read`, `edit` and `execute` each produce at least one `Approve` (the test is not vacuous), and `"future_kind"` with `cargo test` classifies `command` |
| `lexical_relative_strips_the_root_as_written` (moved to `path_scope/lexical.rs`) | unchanged assertions; `client_fs` tests still pass |

PR 3c (end to end, `approvals_adversarial.rs`, real `policy.json` through `Rules::File`):

| Test | Expected |
| --- | --- |
| `ui_auto_command_writes_policy_actor` | a file written by `save_toggles` with `command` on; `cargo test` request → `approval.requested` then `approval.resolved{approved}` with `actor.kind == policy`, `policy_rule_id == "ui.auto.command"`; no `approval.*` event with actor `user`; the mock receives the `allow_once` option id. Precondition: exactly one `approval.resolved` |
| `policy_approval_persists_before_answer` | the delayed-commit projector of `approve_flow_persists_before_answer`, with a policy approval: the agent is answered only after the commit. Precondition: the resolution's actor is `policy` |
| `corrupt_policy_file_asks` | after the previous setup, truncate the file to non-JSON → request pending, no resolution. Precondition: the same request was auto-approved before the truncation |
| `reviewer_ignores_ui_auto_edit` | role `review`, `ui.auto.workspace_edit` on, an edit request → `denied{builtin.reviewer_read_only}`. Precondition: the same request in an implementation session is auto-approved |
| `allow_always_only_asks_user` | policy approves `command`, the agent offers `allow_always` and `reject_once` only → pending card. Precondition: with `allow_once` also offered, the same request is auto-approved with `allow_once` |
| `dropped_allow_once_asks_user` | the agent offers an `allow_once` whose `option_id` has 257 characters, a normal `allow_always` and `reject_once` → pending card; the recorded `approval.requested` options hold no `allow_once`. Precondition: the same request with a 256-character `allow_once` id is auto-approved with that id |
| `fetch_not_auto_with_command` | `ui.auto.command` on; a `kind: fetch` request with one https URL → pending, no policy resolution. Preconditions, in the same test and rule file: a `cargo test` request (`kind: execute`) is auto-approved, and `classify_permission` of the fetch request returns `command` with kind `Other` |
| `irm_not_auto_with_command` | `ui.auto.command` on; `kind: execute` `irm https://example.invalid` → pending, no policy resolution (it is `unclassified` only because `irm` is outside the exact tables). Precondition: `cargo test` is auto-approved under the same file |
| `unlisted_kind_asks` | `ui.auto.command` on: `cargo test` with no kind, with `kind: other` and with `kind: "future_kind"` → pending. Precondition: the same command with `kind: execute` is auto-approved |
| `git_fetch_not_auto_with_command` | `ui.auto.command` on; `git fetch origin` → pending, no policy resolution. Preconditions: a `cargo test` request under the same file is auto-approved; `git fetch origin` classifies `unclassified` on main (`classify_hostile.rs` 306–321), so this test pins today's behaviour and the git half of Q10 is covered as a unit by `exclude_from_auto_table` (`Command` + `runs_git`): no git command classifies `command` on main to run end to end (checked on `b8a8e37`: `cargo test && git status` and `cargo test && git fetch origin` are `unclassified`, `&&` is outside the allowlist) |
| `git_status_not_auto_with_read_only` | `ui.auto.read_only` on, `git status` → pending. Precondition: a `read` kind request on a worktree file is auto-approved, and `git status` classifies as `read_only` with `runs_git` |
| `secret_read_not_auto_with_read_only` | `ui.auto.read_only` on; the files exist in the worktree; `kind: read` of the absolute path of `.env`, of `keys/id_rsa`, and `kind: execute` `cat .env` → pending. Precondition: `kind: read` of the **absolute** path of `README.md` in the same worktree is auto-approved (an agent such as Claude Code sends absolute paths), and the three secret requests classify `read_only` with `secret_read` |
| `delete_and_move_not_auto_with_edit` | `ui.auto.workspace_edit` on: `kind: delete` of a worktree file, `kind: move`, a Codex `kind: edit` patch with `type: delete`, the single-key `{"delete": {…}}` patch, one with `move_path`, and a `kind: edit` with `new_path` → pending. Precondition: a plain `kind: edit` of a worktree file (and a Codex `kind: edit` patch with `type: update` and no `move_path`) is auto-approved, and all six requests classify `workspace_edit` with `delete_or_move` |
| `switch_mode_never_auto` | `ui.auto.read_only` on, a `switch_mode` request → pending (it is `unclassified`, `classify.rs` 1845). Precondition: the `read` request above is auto-approved |
| `path_ask_still_asks_with_ui_allow` | `ui.auto.workspace_edit` on, an edit whose path P4-1 answers `Ask` → pending (the `path_ask_never_auto_approved` pattern, `rules.rs` 538) |
| `tier4_ui_auto_command_asks` | Q2 through a file written by `save_toggles`. Precondition: tier 2 auto-approves |

PR 4: `every_command_is_registered` (two new names), `policy_settings_view_matches_fixture`, `policy_settings_codes_match_fixture` (12 codes), `save_rejects_user_only_class_over_ipc` (through `policy_settings_save_in`: `pr_merge` toggle → `class_not_auto_approvable`, file unchanged), `save_reads_camel_case_keys` (the command's arguments deserialize from `{ "toggles": [..], "digest": "..", "confirmLoosen": ["command"] }`; `confirm_loosen` as a key is not accepted), `load_before_ready_is_starting` (`policy_settings_load_in` on a starting `AppState` → `starting`), `save_log_has_no_content` (orchestrator unit test: a minimal `tracing::Subscriber` written in the test and installed with `tracing::subscriber::with_default` around a current-thread runtime, because `tracing-subscriber` is not in `Cargo.lock`; the `info!` runs on the calling task after the blocking write returns; it sees the two digests and the class names, and no rule id or file text. Precondition: the subscriber recorded exactly one event), `saves_are_serialized` (two concurrent saves with the same digest: one succeeds, the other gets `ChangedOnDisk`; precondition: both started before either finished).

PR 5a (`PolicySettings.test.tsx`, `SettingsView.test.tsx`): the fixture's arrays equal the `as const` arrays and the fixture's `view` passes `isPolicySettingsView`; exactly three switches, all disabled in PR 5a, and no switch for any class whose fixture state is `user_only` / `not_offered`; each disabled switch's `aria-describedby` points at visible text; `deny_rules_only` shows the banner, "Copy path" and no button named Reset; the wording assertions of §5 PR 5a step 4 in both languages: the three row texts, all projects, native auto modes not governed, and verbatim (plain text, backticks removed before comparing) the three sentences of §5 PR 5a step 4 in both languages: "What this code (scripts, builds and tests) does itself (network access, git push, deploy) AgentDock cannot see and does not ask about again." / 「這些程式碼（script、建置與測試）自己做的事（連網、git push、部署），AgentDock 看不到也不會再問。」, the "Searching, listing or reading a whole folder or a wildcard pattern…" sentence / its zh-TW text, and "Requests sent to AgentDock that name a path outside the worktree always ask or are refused." / 「送到 AgentDock、而且點名 worktree 外路徑的請求，一律會問或被拒絕。」; no tier sentence; each switch is a `role="switch"` with a visible state text; no rendered text matches /full access|skip confirm|完全權限|略過確認/i, run in both languages after asserting that the section and its rows are rendered; `SettingsView` with `initialSection="approvals"` renders `PolicySettings`.

PR 5b (`PolicySettings.test.tsx`): the enabling rule of §5 PR 5a step 3 over a fixture table (`loaded`/`absent` × `ask` → enabled; `auto` + `ui_managed` + no `rule_ids` → enabled; `auto` with hand-written `rule_ids`, `denied_by_rule`, `deny_rules_only`, `ignored` → disabled with an `aria-describedby` reason); turning `command` on opens the `ModalDialog` (`role="dialog"`, `aria-modal`) and nothing is sent before "Allow"; "Allow" sends `invoke('policy_settings_save', { toggles: [{ class: 'command', auto: true }], digest, confirmLoosen: ['command'] })` (the key is asserted); Enter with the dialog just opened does not confirm (focus on Cancel); Escape closes the dialog, Settings is still open and `document.activeElement` is the switch that opened it; Escape while the save is pending does nothing (`canClose` false); a failed "Allow" keeps the dialog open with a `role="alert"` error that has focus; a failed switch-off moves focus to its `role="alert"` (assert `document.activeElement` and that `focus()` was called on the alert); Escape with focus on `<body>` while the dialog is open closes only the dialog (Settings stays open; #234 behaviour) and does nothing while saving; a mount load that fails shows the alert and Reload; a non-code exception from `policySettingsSave` shows the generic error; `workspace_edit` + `command` shows the second check and "Allow" stays disabled until it is ticked; turning off sends at once with `confirmLoosen: []`; while a save is pending every switch has `aria-disabled="true"` (not the `disabled` attribute) and a click on one sends nothing; with PR 3c's kind record showing an agent with no kind for a switch, that switch's "No effect for <agent>" note renders (fixture); two switches in a row: the second save sends the digest returned by the first; every code of `POLICY_SETTINGS_ERROR_CODES` renders its own text in zh-TW and en-US (precondition: the list has 12 codes); `policy_changed_on_disk` shows the reload text and Reload calls `policy_settings_load`; the forbidden-words check again with the dialog and the double warning open (precondition: both are rendered), in both languages.

### Invariants that block merge

| ID | Invariant | Test and precondition assertion | Mutation that must fail a test |
| --- | --- | --- | --- |
| A1 | A `requires_user` class (the six user-only classes and `config_write`) or any class outside the allow-list can never be set to auto: IPC refuses, the engine ignores, the UI draws no switch | `user_only_class_cannot_be_set_auto` (all 10, bytes unchanged; precondition: `command` succeeds), `save_rejects_user_only_class_over_ipc`, `allow_outside_allow_list_never_approves` (precondition: `command` approves), existing `user_only_classes_never_auto_approved` (`rules.rs` 484), PR 5a switch-count test | remove the `auto_approvable` check in `save_toggles`; add a wildcard arm `_ => true` to `auto_approvable`; drop the filter in `decide` |
| A2 | Tiers tighten at run time: every decision call is wrapped in `tighten`; a tier read error is tier 4; tier 4 asks for `command` | behaviour first: `tier4_command_allow_rule_asks_user` (precondition: tier 3 approves), `tier_read_error_is_tier4` (precondition: the read fails and the request was approved before), `tier3_push_allow_rule_asks_user_guarded` until PR 3a; auxiliary: `every_decide_call_site_is_tightened` (precondition: ≥ 2 calls, both files) with `scanner_flags_hidden_calls` (precondition: the accepted fixture yields one call) | remove `tighten` at either call site; map a read error to `Tier2`; drop `Command` from the tier-4 arm; make the scanner cut each file at its first `#[cfg(test)]` or ignore calls split over lines (the negative fixtures fail). After PR 3a the guarded-path removal is caught by the source scan only (§11) |
| A3 | A broken file fails closed: the engine never loosens, the screen never overwrites it | `corrupt_policy_file_asks` (precondition: approved before truncation), existing `invalid_policy_keeps_only_usable_deny_rules` (`rules.rs` 701) and `invalid_policy_file_keeps_only_deny_rules` (`approvals_adversarial.rs` 2586), `invalid_file_refuses_save_and_stays_unchanged` (precondition: `load_policy` status), `load_policy_bytes_matches_load_policy` | in `load_policy_bytes`, keep Allow rules in the `DenyRulesOnly` branch (drop the `RuleDecision::Deny` filter, `rules.rs` 322); parse leniently in the `Ignored` branch (return the rules of a file that failed to parse); skip step 3 of `save_toggles` |
| A4 | Every auto-approval writes approval events with actor `policy` and `policy_rule_id`; no settings path produces an actor-`user` approval event | `ui_auto_command_writes_policy_actor` (precondition: exactly one resolution); store / validator rule `validate_fixtures.py` 1166–1178 (policy decisions must name `policy_rule_id`) | `ActorKind::Policy` → `ActorKind::User` at `approvals.rs` 1737; skip `approval.requested` |
| A5 | Persist before answering the agent, also for policy decisions | `policy_approval_persists_before_answer` (precondition: actor `policy`), existing `approve_flow_persists_before_answer` | answer the connection before the `approval.resolved` commit in `resolve_locked` |
| A6 | Loosening needs a backend confirmation whose set equals the loosened classes exactly; tightening applies at once | `loosen_needs_exact_confirm_set` (wrong class with the right count, one of two, superset, empty: all refused, bytes unchanged), `tighten_needs_no_confirm` (precondition: `ui.auto.command` exists before the call) | check `confirm_loosen` only in the frontend; compare only the count (`confirm.len() == loosened.len()`); accept a superset; accept any non-empty list as "confirmed"; check only that each confirmed class is auto after the save |
| A7 | Atomic write with the digest lock; hand-written rules kept; no change → no write; a failed write leaves the file as it was and no temp file | `changed_on_disk_refused`, `hand_written_rules_preserved`, `no_change_writes_nothing`, `rename_over_existing_file`, `failed_write_leaves_file_and_no_tmp` (precondition: the save without the fault succeeds) | `fs::write` straight to `policy.json` (caught by `failed_write_leaves_file_and_no_tmp`: with `policy.json.tmp` a directory, a direct write succeeds instead of returning `Write`); keep the temp file on failure (the fault-hook case); drop the digest compare; rebuild `rules` from the toggles only |
| A8 | No "everything" switch or bypass: `AUTO_APPROVABLE` has exactly 3 classes, IPC has no wildcard, `FORBIDDEN_PERMISSION_MODES` is not shortened | `auto_approvable_is_exactly_three` (precondition: 13 distinct classes enumerated), `duplicate_toggle_refused` (precondition: the single toggle succeeds), existing `forbidden_modes_are_refused_even_when_offered` (`crates/agentdock-acp/src/client.rs` 1180), PR 5a wording test | add a fourth class; remove an entry from `FORBIDDEN_PERMISSION_MODES`; let the last of two duplicate toggles win |
| A9 | Path `Ask` / `Deny` and the reviewer's read-only rule are not changed by UI rules | `path_ask_still_asks_with_ui_allow`, `reviewer_ignores_ui_auto_edit` (precondition: the implementation session is approved) | move the Allow lookup in `decide` before the `paths.any_ask` check; call `decide` instead of `decide_for_role` |
| A10 | Policy answers only `allow_once`, judged on the **recorded** options (Q5) | `allow_always_only_asks_user` (precondition: with `allow_once` offered it is approved), `dropped_allow_once_asks_user` (precondition: a 256-character id is approved) | remove the Q5 check in `prepare`; run it on the raw `options` instead of `recorded` (the 257-character `allow_once` then counts and the request is approved with `allow_always`) |
| A11 | Git and mode switches are never auto-approved as `read_only` (Q6) | `git_status_not_auto_with_read_only`, `switch_mode_never_auto` (precondition for both: a plain `read` is auto-approved), `exclude_from_auto_table` | drop the `runs_git` arm of `exclude_from_auto`; set `runs_git` only in the `read_only` git branch (the `git fetch origin` row fails); classify `switch_mode` as `read_only` |
| A12 | `command` auto-approval never covers a web fetch or a command whose program is git (Q10); a shell network program stays out (exact tables) | `fetch_not_auto_with_command` (preconditions: `cargo test` approved under the same file; the fetch request classifies `command` with kind `Other`), `irm_not_auto_with_command` (precondition: `cargo test` approved), `git_fetch_not_auto_with_command` (preconditions: `cargo test` approved; `git fetch origin` is `unclassified`), `exclude_from_auto_table` (`Command` + `runs_git`) | allow `AutoKind::Other` for `Command` (the fetch test and the table fail); drop the `runs_git` check for `Command` (the table fails); add `irm` to `COMMAND_TABLE` (the irm test fails) |
| A13 | `read_only` auto-approval never covers a read that **names** a secret path (Q11). Not covered, by decision (review round 2, B2 (a); round 3): folder searches and listings (`grep -r`, `rg -uu`, `find`, `ls`, a search glob, the worktree root itself), and a read tool given a wildcard pattern (`kind: read` `paths`, `file_path` or `include` with `**/.env`, `keys/*.pem`), which the wording discloses | `secret_read_not_auto_with_read_only` (preconditions: the absolute `README.md` approved; the three requests classify `read_only` with `secret_read`), `exclusion_facts_from_classifier` (absolute paths, `kind: execute` reads, the two link rows) | drop the `secret_read` arm; pass the raw string to `is_secret_read` (the absolute `README.md` row fails, and so does the precondition of the end-to-end test); judge only the canonical form (the `.env` → `plain.txt` link row fails); judge only the lexical form (the `notes.txt` → `.env` link row fails); set `secret_read` only for `kind: read` locations (the `cat .env` rows fail); call `is_protected_write` instead of `is_secret_read`; judge the empty form of the root (the root-search row gets `secret_read`) |
| A14 | `workspace_edit` auto-approval never covers a delete or move, whatever the kind (Q12) | `delete_and_move_not_auto_with_edit` (preconditions: a plain edit and a Codex update patch approved; all six requests classify `workspace_edit` with `delete_or_move`), `exclusion_facts_from_classifier` | drop the `WorkspaceEdit` check; derive `delete_or_move` from the kind only (the Codex rows fail); look only at the `type` field of a Codex change (the single-key `delete` row fails); ignore `update.move_path` (its row fails); check `MOVE_DESTINATIONS` only when the kind is `move`, or ignore `new_path` (the `kind: edit` + `new_path` row fails) |
| A15 | The screen saves with the digest of the last view it received, never with stale state, and never sends while a save is pending | PR 5b tests: two switches in a row (the second save carries the first response's digest), switches `aria-disabled` while pending and a click on one sends nothing (precondition: the first save is still unresolved in the mock) | keep the mount-time digest; leave switches enabled during a save; let a click on an `aria-disabled` switch send |
| A16 | A kind AgentDock does not list never gets an auto-approval (fail closed for new ACP kinds) | `every_kind_is_listed_or_asks` (precondition: `read`, `edit`, `execute` each approve once), `unlisted_kind_asks` (precondition: `kind: execute` approved), `exclude_from_auto_table` | add a wildcard arm to the `AutoKind` mapping or to `exclude_from_auto`; map an absent kind to `Execute` |

Note (A9; 2026-12-18, branch `docs/p4-7-followups`; review of #256): a reviewer's `read_only` request with `AutoExclusions::diff_not_allowed` is denied as `builtin.reviewer_read_only` (`decide_reviewer`, `rules.rs`), even though it would be `read_only`; any `content` diff under a kind other than `edit` sets `diff_not_allowed`, so this is stricter than after #254. Tests: `reviewer_denies_reads_with_diffs` (`classify_cases.rs`) and `reviewer_read_with_diff_is_denied` (`approvals_adversarial.rs`).

Not testable here, written as not verified: the Windows rename failing while an antivirus or indexer holds `policy.json`.

## 7. Acceptance commands and expected results

Rust builds use the target directory `D:\cargo-target\agentdock` on the owner's Windows machine (`CARGO_TARGET_DIR`); Linux uses the default.

```bash
cargo test -p agentdock-policy                                        # tier, rules, classify, policy_edit pass
cargo test -p agentdock-orchestrator --test decide_call_sites
cargo test -p agentdock-orchestrator --test approvals_adversarial
cargo test -p agentdock-orchestrator --test guarded_operations --test publish_push --test task_flow
cargo test -p agentdock-desktop --test command_registration            # PR 4
cargo test -p agentdock-desktop policy_settings                        # PR 4 fixture tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
npm run typecheck && npm test && npm run build                         # PR 4, PR 5a, PR 5b
python -B -I docs/tasks/lint_packets.py                                 # 0 violations
```

Before each PR: the §3 ripple searches on the current main, with every hit updated. Windows-only (CI): `rename_over_existing_file` and `policy_edit` run on `windows-latest`; the job must have run them (a skipped job is not a pass).

## 8. Spec references and porting sources

- Owner decision (2026-12-17) and coordinator plan with decisions Q1–Q9, plus Q10–Q12 from review round 1 of #230 (untracked; summarized in §1 and README open question 40).
- P4-3 §5 step 2 (rule format, `decide` order), §6 tests; P4-4 §11 (UI shows backend state only); P2-10 §1, §5 step 5 (P2-10b wiring done here), §5 step 6 (`tighten`); P6-4 §1 (digest lock, unknown fields, atomic write); P3-10 §11 (`ForbiddenMode` scope); P3-11 (`SettingsView`).
- ADR-0002 APR-1 (policy in Rust before any auto-approve), APR-9 (only user-level config relaxes), APR-10 (default ask set), APR-11 (honest scope), PRL-4 (see Deviations); ADR-0003 open question 7; CONVENTIONS §6 invariants 1, 2, 7, 8.
- Code at `b8a8e37`: `rules.rs` 29, 33–35, 39–75, 85, 117–143, 149–186, 261–336, 337–355, 374–400, 484, 538, 576, 701; `tier.rs` 79–103, 160–204; `classify.rs` 16–19, 92–98, 323–353, 430–440, 475–537, 1022–1032, 1539–1560, 1670–2188 (1802–1842 kinds, 1845, 2091, 2105, 2114, 2118–2180, 2182); `classify/rules.rs` 2097–2112, 2501–2513; `fs_guard.rs` 95–104; `client_fs.rs` 321–326; `approvals.rs` 76, 787–799, 1169–1180, 1218, 1368–1422, 1437–1488, 1502–1521, 1599, 1715–1740, 2443–2481; `approvals_adversarial.rs` 2586; `guarded.rs` 577–604; `projects.rs` (store) 35–43, 87–98; `projects.rs` (orchestrator) 159; migration `0006_project_registry.sql` 8; `trust_gate.rs` 289–321; `adapters.rs` 116; `commands/update.rs` 123–306; `classify.rs` 1235, 1983, 2020–2068 (Codex patches); `classify/rules.rs` 699–764 (exact tables, `program_rule`), 2014 (`git_rule`), 5280–5333 (`js_runner_rule`), 5562–5582 (`make_rule`); `fs_guard.rs` 186–197; `client_fs.rs` 516–538, 750; `approvals.rs` 2379–2381; `SettingsView.tsx` 10–14, 32; at `75777bb` (#234): `src/components/ModalDialog.tsx` 1–85 (33–50 the `window` capture-phase fallback with `canClose`) and `src/lib/modal.ts` (#232); `classify.rs` 1340 (`GLOB_FIELDS`), 1354 (`glob_prefix`), 1377–1450 (`read_like_fields`), 1929 (edit `new_path`), 2045–2046 (Codex single-key delete); `session_runtime.rs` 133 (session `cwd`); `approvals.rs` 1356–1363 (`scope_of`); `src/ipc/approvals.ts` 308–321; `validate_fixtures.py` 1151–1178.
- No porting source.

## 9. Dependencies

None new. `agentdock-policy` already has `agentdock-core` (`sha256_bytes`), `serde`, `serde_json` and dev `tempfile`; `agentdock-orchestrator` already has `tracing` and `tokio`.

`PolicyEditError` gets a hand-written `Display` like `PolicyFileError` (`rules.rs` 211): `agentdock-policy` has no `thiserror` on main and this packet does not add it. <!-- lint: not a dependency -->

## 10. Model tier (honest)

PR 1, 2a, 2b, 3a, 3b, 3c: strong model implements and reviews (decision call sites, fail-closed reads, atomic write, the allow-list that bounds every rule file, the exclusions). PR 4, 5a, 5b: standard model implements; strong model reviews the error mapping, the confirmation path and every user-visible sentence.

## 11. Common mistakes and pitfalls

- Wrapping only one of the two decision calls, or adding a third without `tighten`. After PR 3a the guarded path can never be approved, so removing its `tighten` changes no behaviour test: only `every_decide_call_site_is_tightened` catches it. Keep the wrapper anyway (a later allow-list change would otherwise silently skip tiers there).
- Treating a tier read error as tier 2 ("the default").
- Putting the allow-list only in the UI or only in `save_toggles`: a hand-written file must not get past `decide` either.
- Refusing the whole file for an Allow rule outside the allow-list (Q1 says ignore; refusing would also drop every other Allow rule through `DenyRulesOnly`).
- Overwriting a `DenyRulesOnly` or `Ignored` file "to fix it": that deletes the user's Deny rules.
- Accepting `confirm_loosen: true`-style flags; the list must equal the loosened set.
- Writing `policy.json` directly; leaving `policy.json.tmp` behind on failure.
- Answering `allow_always` from a policy decision; checking Q5 on the raw `options` instead of `recorded`; or changing the no-allow-option path while doing Q5.
- Recording `runs_git` only in the `read_only` git branch (where `git_checks` is filled): then `git fetch origin` and any future `command` git form would not set it. It is set at the entry of `git_rule`.
- Changing `class` for an excluded request: the exclusions only turn a policy `Approve` into `AskUser`; the card, the fingerprint and the reviewer path keep P4-2's class.
  - Note (2026-12-18, branch `docs/p4-7-followups`; review of #256): a reviewer's `read_only` request with `AutoExclusions::diff_not_allowed` is denied as `builtin.reviewer_read_only` (`decide_reviewer`, `rules.rs`), even though it would be `read_only`; any `content` diff under a kind other than `edit` sets `diff_not_allowed`, so this is stricter than after #254. Tests: `reviewer_denies_reads_with_diffs` (`classify_cases.rs`) and `reviewer_read_with_diff_is_denied` (`approvals_adversarial.rs`).
- Reading `policy.json` twice in one save or view (digest from one read, rules from another).
- Sending `confirm_loosen` as an IPC key: Tauri expects `confirmLoosen`.
- Keeping the digest from the first load after a successful save.
- Deciding "auto" in the frontend from the class name.
- Escape in the confirm dialog closing the whole Settings overlay (`SettingsView.tsx` listens on `window`).
- Logging rule content, the file text or `PolicyFileError`'s message with the file content in it (`PolicyFileError` already prints ids and positions only).
- Claiming in the UI or the release notes that AgentDock enforces these rules in an agent's own auto mode.
- Assuming the `tracing` log is an audit trail: no subscriber is installed in alpha.
- Showing a tier 4 sentence before P2-10b: no project can be tier 4 yet.
- Promising more than the exclusions do: `command` runs repository scripts and builds whose own network access, pushes and deploys AgentDock never sees; `read_only` folder searches and wildcard reads can show secret files. The wording says both (§5 PR 5a step 4).
- Adding a program to `COMMAND_TABLE` or `READ_TABLE` (`classify/rules.rs` 699–732) without re-checking Q10 and Q11: a network program or a recursive reader that becomes `command` or `read_only` is auto-approved by the switches. Such a PR adds a row to `exclusion_facts_from_classifier` and `irm_not_auto_with_command`-style end-to-end test.
- Adding an ACP kind to `AutoKind` without tests: an unlisted kind asks on purpose (A16).
- Passing the raw path string to `is_secret_read`: it fails closed on every absolute path, and `read_only` would never auto-approve.
- Note (2026-12-18, review of #252): the mock agent's `EDIT-PATH` request (`crates/agentdock-mock-agent/src/wire.rs` `request_permission_edit`: `kind: edit` and `locations`, no `rawInput`, no diff) asks under every Allow rule since #252, as a Codex patch does. An end-to-end test that needs a `workspace_edit` auto-approval sends Gemini's or Claude's shape through `rewrite` instead (as `policy_decision_persists_before_answer` does).
- V1 candidate (review round 3, not in alpha): a read whose glob's last segment is a literal secret name or a pattern that can match one (`**/.env`, `*.env`, `keys/*.pem`, `id_rsa*`) sets `secret_read`; flips the `keys/*.pem` and `sub/**/.env` rows of `exclusion_facts_from_classifier`.
  - Note (PR 3c, 2026-12-18): the literal case without a wildcard (`"glob": ".env"`, `"include": "keys/id_rsa"`) is done in PR 3c; patterns with a wildcard stay V1.
- V1 candidate (review round 3): pass the session's configured cwd into `classify_checked`, so a worktree reached through a junction or an 8.3 name gets a lexical form (Known limitations).
- V1 candidate (review round 2, B2 option (b), not in alpha): a `read_only` request with a folder or recursive target (`grep -r`/`-R`, `rg -u`/`--hidden`/`--no-ignore`, `find`, `ls`, a search glob, a checked path that is a directory) sets `secret_read` (fail closed), or uses the link scan's walk to look for secret names in the subtree.

## 12. Reviewer checklist

- [ ] Do both decision calls (and any new one) sit directly inside `tighten`, with a read error counted as tier 4 and tier 4 gating `command`? Check the call sites by hand too; the source scan is auxiliary.
- [ ] Does `decide` ignore Allow rules outside `AUTO_APPROVABLE` without refusing the file, and does `auto_approvable` have no wildcard arm?
- [ ] Is every A1–A16 precondition actually asserted, and does each listed mutation fail a test (try at least A1, A2, A3, A6, A7, A10, A12, A13, A14, A16)?
- [ ] Does `save_toggles` refuse, without writing, a changed, invalid or unknown-field file, and keep hand-written rules in order?
- [ ] Is `confirm_loosen` checked in Rust against the exact loosened set (a count-only or wrong-class confirm refused)?
- [ ] Are duplicate toggles refused, and does one read feed both the digest and the rules?
- [ ] Is the write atomic, the temp file removed on failure, and are saves serialized?
- [ ] Does policy answer only `allow_once` (on the recorded options), and do `git status`, `.env` reads, fetches, deletes and moves still ask with their class switched on?
- [ ] Do the end-to-end tests show no actor-`user` approval event for policy decisions?
- [ ] Does the screen say the rules are global, do not govern agent-native auto modes, name the exclusions per switch, avoid a tier sentence before P2-10b, and avoid "full access" / "skip confirmations"?
- [ ] Is the dialog a `ModalDialog` (#232, #234) with initial focus on Cancel, `canClose` false while saving, focus back to the switch, and a `role="alert"` error that takes focus when "Allow" or a switch-off fails? Are switches `aria-disabled` (not `disabled`) during a save? Does the PR link PR 3c's kind record and add the "No effect for <agent>" notes it requires? Does every IPC code have a text and an exit, and is a switch enabled only by the rule of §5 PR 5a step 3?
- [ ] (PR 3b) Do link rows skip only on Windows OS error 1314, and never under `cfg(unix)`? Is the scope root's empty form left unjudged while a path with no lexical form still counts as secret?
- [ ] Does an unlisted or absent ACP kind ask (A16), does `delete_or_move` come from the checks (Codex patches), and are both secret forms root-relative (no raw string)?
- [ ] Does the wording say that `command` runs repository scripts whose own network access, pushes and deploys are not asked about, and that folder searches can show secret files?
- [ ] Is there no Reset button, no fourth switch and no IPC parameter that means "all"?
