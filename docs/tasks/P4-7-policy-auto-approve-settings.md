# P4-7: Auto-approve settings by class (Settings → Approvals), engine allow-list and tier wiring

> **繁中摘要**：擁有者決定把「依類別自動核准的設定畫面」從 V1 提前到 alpha。本包只開放三個類別的「自動核准」開關：讀檔（`read_only`）、修改 worktree 內檔案（`workspace_edit`）、執行建置／測試指令（`command`）。其餘 10 個類別在畫面上只列為「一定會問你」，不畫開關。後端先補兩個缺口，畫面才上線：(1) **tier 接線**：`tighten` 在 `tier.rs` 已存在，但兩個 `decide` 呼叫點都沒有呼叫它，所以「tier 3／4 會收緊」目前在執行期不成立；PR 1 從 P2-10b step 5 單獨拆出來補上，並依代決 Q2 讓 tier 4 的 `command` 也要問；(2) **引擎白名單**：依代決 Q1，`decide` 只接受上述三類的 Allow 規則，`git_push`／`pr_write`／`external_write` 的手寫 Allow 規則一律忽略（不拒絕整份檔），這偏離 P4-3 原本「`git_push` 可由 `created_by_user` 規則核准」。另依 Q5，policy 只回答 `allow_once`，agent 只提供 `allow_always` 時改成問使用者；依 Q6，`read_only` 的自動核准排除 git 子指令。寫檔一律原子化（暫存檔＋rename），用整份檔案的 digest 做樂觀鎖，只動 `ui.auto.<class>` 這三條規則，手寫規則原樣保留；檔案損壞時不覆蓋、不提供「重設」。放寬一定要在後端確認（`confirm_loosen` 必須剛好等於這次被放寬的類別），收緊立即生效。規則變更不新增事件（Q4），只寫 log（只記 digest）；**但 app 目前沒有安裝任何 tracing subscriber，所以這個 log 在 alpha 實際上看不到**，持久的稽核只有每筆 `approval.resolved{actor policy, policy_rule_id: ui.auto.<class>}`。已知限制：agent 原生的自動模式（例如 Claude Code `acceptEdits`）根本不送權限請求，會整個繞過這份設定。拆成 6 個 PR（PR 1、2、3a、3b、4、5）；PR 1 目標 `v0.1.0-alpha.1`（來得及的話），其餘目標 `v0.1.0-alpha.2`。Q1–Q9 是協調者代決，待擁有者確認。模型等級：PR 1–3b 強模型實作＋審查；PR 4、5 一般模型實作＋強模型審查。

Issues: #8, #51 | Gate (#51): G7 (host policy: a rule never widens past the allow-list; tiers only tighten) | Model tier: **PR 1, 2, 3a, 3b: St; PR 4, 5: S/R**

Status: Proposed 2026-12-17 (owner decision to move the settings screen from V1 to alpha; Q1–Q9 decided by the coordinator, **pending owner confirmation**, README open question 40). Line numbers refer to main `b8a8e37` (2026-12-17).

Release targets: PR 1 → `v0.1.0-alpha.1` if it is merged in time, otherwise `v0.1.0-alpha.2`; PR 2, 3a, 3b, 4 and 5 → `v0.1.0-alpha.2`. The settings screen (PR 5) never ships without PR 1 and PR 3b (merge order below).

Six PRs, merged in this order (CONVENTIONS §0 rule 5, ~400 changed lines each):

| PR | Branch | Content | After | Size |
| --- | --- | --- | --- | --- |
| PR 1 | `feat/p4-7-1-tier-wiring` | `tighten` at both decision call sites, tier read error = tier 4, Q2 (tier 4 also asks for `command`); P2-10b step 5 split out | — | ~180 |
| PR 2 | `feat/p4-7-2-policy-edit` | `agentdock-policy` only: allow-list constant, settings view, `save_toggles` (atomic write, digest lock, loosen confirmation) | — | ~400 |
| PR 3a | `feat/p4-7-3a-engine-allow-list` | Q1: `decide` ignores Allow rules outside the allow-list; log of ignored rule ids; existing tests that relied on policy-approved push / PR writes approve as the user | PR 1, PR 2 | ~250 |
| PR 3b | `feat/p4-7-3b-engine-hardening` | Q5 (`allow_once` only), Q6 (git excluded from `read_only` auto-approval), end-to-end tests | PR 3a | ~300 |
| PR 4 | `feat/p4-7-4-ipc` | `ApprovalService` load/save wrapper (serialized, digest log), two Tauri commands, IPC fixture, registration | PR 2, PR 3a | ~300 |
| PR 5 | `feat/p4-7-5-settings-ui` | `PolicySettings` in Settings → Approvals, confirmation dialog, wording, zh-TW and en-US | PR 1, PR 3b, PR 4 | ~380 |

PR 1 and PR 2 can run in parallel; PR 3b and PR 4 can run in parallel.

## 1. Goal and non-goals

Goals:

- **Three switches, nothing more.** Settings → Approvals shows one switch each for `read_only` ("Read files"), `workspace_edit` ("Edit files in the task worktree") and `command` ("Run build and test commands"). Turning one on writes the rule `{ "id": "ui.auto.<class>", "class": "<class>", "decision": "allow", "created_by_user": true }` into `<app data>/policy.json` (`src-tauri/src/bootstrap.rs` 38 `POLICY_FILE_NAME`; app data is `app_local_data_dir()`, P1-4). The other 10 `PolicyClass` values are listed read-only with the reason ("only you can approve this", or "AgentDock never auto-approves this"); they get no switch.
- **The engine enforces the same allow-list** (Q1): `AUTO_APPROVABLE = [ReadOnly, WorkspaceEdit, Command]`. `decide` (`crates/agentdock-policy/src/rules.rs` 117) ignores every Allow rule whose class is outside it, so a hand-written `git_push`, `pr_write` or `external_write` Allow rule no longer auto-approves anything. Such a rule does not make the file invalid (the other rules keep working); the view lists its id as ignored and the engine logs the id once per load (ids only, never content).
- **Tiers tighten at run time** (PR 1): both decision call sites (`crates/agentdock-orchestrator/src/approvals.rs` 1480 `decide_for_role`, `crates/agentdock-orchestrator/src/guarded.rs` 581 `decide`) become `tighten(.., class, tier)` with `tier = Store::policy_tier_for_task` (`crates/agentdock-store/src/projects.rs` 89) read in the same blocking section; a read error counts as `Tier4`. Q2: at tier 4, `tighten` also turns an `Approve` for `command` into `AskUser`; tier 3 is unchanged (`git_push`, `pr_write`, `external_write` only, which Q1 already keeps from being approved).
- **Policy answers `allow_once` only** (Q5): when the policy decision is `Approve` and the request offers `allow_always` but no `allow_once`, the request goes to the user (`AskUser`) instead of being answered with `allow_always`. A request with no allow option at all keeps today's behaviour (`builtin.no_allow_option`, `rules.rs` 29).
- **Git is never auto-approved as `read_only`** (Q6): a `read_only` command whose program is `git` (`git status|diff|log|show`) asks the user even with `ui.auto.read_only` on, because the configuration-hash check that `classify.rs` 92–98 relies on is not implemented.
- **Safe writes**: atomic (`policy.json.tmp` in the same folder, `sync_all`, `rename`, temp removed on failure; the pattern of `crates/agentdock-orchestrator/src/trust_gate.rs` 289–321), guarded by the SHA-256 digest of the file bytes (`"absent"` when there is no file), only the three `ui.auto.*` rules are added or removed, every other rule is kept in its order. A file that does not load cleanly (`PolicyStatus::DenyRulesOnly` or `Ignored`, `rules.rs` 261) or has a key AgentDock does not know is never overwritten.
- **Loosening is confirmed in the backend** (ADR-0002 PRL-4 second half): a save whose result turns any class from not-auto into auto needs `confirm_loosen` equal to exactly that set of classes; turning a switch off applies without confirmation.
- **Honest wording** (CONVENTIONS §6 invariant 7, ADR-0002 APR-11): the screen says the rules apply to every project, only to sessions AgentDock started in trusted workspaces, only to requests that reach AgentDock, and that an agent running in its own auto mode is not governed by them. The `command` switch says it equals running code from the worktree; turning on `workspace_edit` and `command` together says it equals letting the agent run any program (`classify.rs` 16–19, owner decision round 7).

Non-goals:

- No "auto-approve everything", "skip confirmations" or bypass switch, no wildcard argument in IPC, no fourth class. `FORBIDDEN_PERMISSION_MODES` (`crates/agentdock-acp/src/adapters.rs` 116) is not shortened and not extended here (Q9).
- No per-project rules (Q7): rules are global, as today. Tier and workspace trust stay the per-project controls.
- No Deny rule editing: hand-written Deny rules are kept, shown, and disable the switch of their class.
- No "Reset" of a broken file (Q8): resetting would delete the user's hand-written Deny rules.
- No new event type for rule changes (Q4): the contract is not changed (CONVENTIONS §0 rule 4).
- No snapshot of the rules per task or per loop (see Deviations).
- No change to `requires_user` (`rules.rs` 85) or to `PolicyClass::user_only` (`crates/agentdock-policy/src/classify.rs` 343).

### Coordinator decisions Q1–Q9 (2026-12-17, 協調者代決，待擁有者確認)

| Q | Decision | Where |
| --- | --- | --- |
| Q1 | (a) The engine allow-list is `read_only`, `workspace_edit`, `command`; any other Allow rule is ignored and logged, the file is not refused | PR 2 (constant), PR 3a (`decide`) |
| Q2 | Tier 4 also asks for `command`; tier 3 unchanged | PR 1 |
| Q3 | Tier wiring is split out of P2-10b as PR 1 | PR 1 |
| Q4 | (a) No event; a log with digests only, never file content; an event is V1 | PR 4 |
| Q5 | Policy answers `allow_once` only; `allow_always`-only requests ask the user | PR 3b |
| Q6 | (a) `read_only` auto-approval excludes git; git always asks | PR 3b |
| Q7 | Global rules only in alpha | non-goal |
| Q8 | No "Reset"; the decision's "Open folder" is replaced by "Copy path", see Deviations | PR 5 |
| Q9 | Wording only; `FORBIDDEN_PERMISSION_MODES` unchanged; opencode `--auto` is refused by the opencode adapter's own packet | PR 5 |

### Deviations (frozen packets and ADRs are not edited; recorded here)

1. **P4-3 `git_push` rule (Q1).** P4-3 §5 step 2 (its line 76) and its test `git_push_allow_requires_created_by_user` (line 344) let a `created_by_user` Allow rule approve `git_push`; ADR-0003 open question 7 proposes that policy may approve `pr_create`, `pr_update`, `pr_comment` and `external_write`. After PR 3a no policy rule approves `git_push`, `pr_write` or `external_write`. This is stricter than both, never looser; README open question 13 gets a dated note. The `created_by_user` flag stays in the format and is still written by the UI.
2. **P2-10 `tighten` scope (Q2).** P2-10 §1 and §5 step 6 gate only `git_push`, `pr_write`, `external_write` at tier ≥ 3 and README open question 39 keeps `command` auto-approved at tiers 3–4. After PR 1, tier 4 also turns `command` into `AskUser`. P2-10b step 5 (the wiring) is done by PR 1; P2-10b then keeps only its service, commands and UI, and must not add a second `tighten` around the same call.
3. **ADR-0002 PRL-4, no snapshot.** PRL-4 (ADR-0002 line 153, in §4 "Review/PR/CI loop", requirements carried over from Acpira PR #4) says "Policy is snapshotted when a loop starts; relaxing settings needs confirmation, tightening applies immediately". The engine reads `policy.json` for every request (`approvals.rs` 1395–1422 `RuleSource::load`), so a loosening also reaches tasks that are already running, right after the backend-checked confirmation. This packet implements the second half (A6) and not the snapshot. Reading: PRL-4 is a requirement of the review/PR/CI loop (P8-3b, P8-4), which this packet does not change; if the owner reads it as binding for approval rules too, the ADR wins (CONVENTIONS §0 rule 4) and a per-task snapshot at launch is V1 work. ADR-0002 is not edited.
4. **Q8 "Open folder".** Alpha has no opener plugin (README "Not yet covered", `reveal_path`; `src/ipc/environment.ts` 62), so the screen cannot open Explorer. It shows the file's full path with "Copy path" (`navigator.clipboard.writeText`, the P2-9b `ProjectList` pattern) instead. The substance of Q8 (no Reset) is unchanged.
5. **P4-4 and P6-4 non-goals.** P4-4 §1 (line 18) and P6-4 §1 (line 21) put the policy rules screen after alpha. This packet moves the three switches to alpha by owner decision; Deny editing, per-project rules and Reset stay V1.

### Known limitations (the screen and the release notes say them)

- **Agent-native auto modes bypass these settings.** An agent in its own auto or bypass mode (Claude Code `acceptEdits` or `auto`, Codex full access, Gemini or Grok auto modes) does not send `session/request_permission` for what it does on its own, so AgentDock never sees those actions and these switches neither allow nor stop them (ADR-0002 APR-11). `FORBIDDEN_PERMISSION_MODES` refuses only `bypassPermissions` and `agent-full-access` when AgentDock itself sets the mode (P3-10); other adapters' mode ids are not verified (P3-10 §11), and a mode set in the agent's own configuration or CLI is not seen.
- **No visible audit log in alpha.** The save log (Q4) and the "ignored rule" log (Q1) are `tracing` calls in `agentdock-orchestrator`, but no crate installs a `tracing` subscriber (`rg -n "tracing_subscriber|tracing-subscriber"` has no hit; `Cargo.lock` has no `tracing-subscriber` package), so nothing is written anywhere. What persists is each auto-approval's `approval.resolved{actor: policy, policy_rule_id}`; a rule id `ui.auto.<class>` says the screen created the rule, not what the whole file held at that time.
- **`command` with `workspace_edit` is arbitrary code.** Code run that way can also rewrite `policy.json` (it runs as the same OS user). The engine allow-list caps what any file can approve to the same three classes; user-only classes, push, PR writes and external writes still ask.
- Rules are global; the view's "auto" is what a rule allows, not a promise: path `Ask` / `Deny`, the reviewer's read-only rule, tier 4 for `command` and the git exclusion still ask or deny per request.
- An editor that saves `policy.json` between AgentDock's digest check and its rename is overwritten (the same residual window as P6-4); AgentDock's own saves are serialized.
- Windows: an antivirus or indexer holding the file can make the rename fail (`policy_write_failed`, nothing changed); not covered by a test.

## 2. Prerequisites and parallel work

- Prerequisites: P4-3a (`decide`, `RuleSource`, `prepare`, `resolve_locked`), P4-3b (`execute_guarded`), P2-9a (`policy_tier_for_task`, `PolicyTier`), P2-10a (`tighten`), P3-11 (`SettingsView`). All are on main `b8a8e37`.
- Already on main and used as is, not a graph edge: `decide_for_role` and `decide_reviewer` from P8-3b PR 1 (#226), the only role-aware decision call (`approvals.rs` 1480; the reviewer path has no call site of its own); `SETTINGS_SECTIONS` with `projects` and `updates` (P8-5a, P9-4).
- Parallel: P6-4 (adds `checks` to `SETTINGS_SECTIONS`, a command module and the registration files: adjacent-line conflicts only, the later PR rebases); P2-10b (P4-7 PR 1 does its step 5: whichever merges second re-runs the §3 search and keeps exactly one `tighten` per call site); open PR #175 (P2-10a PR 3, tier detector) touches `crates/agentdock-policy/src/tier*`: PR 1 edits only `tighten` and its tests in `tier.rs`.
- Dependants: none in alpha.1. P9-2b may add a walkthrough step for Settings → Approvals when PR 5 is merged.

## 3. Files

New (PR 1):

- `crates/agentdock-orchestrator/tests/decide_call_sites.rs` (`every_decide_call_site_is_tightened`)

New (PR 2):

- `crates/agentdock-policy/src/rules_edit.rs` (`PolicySettingsView`, `ClassSetting`, `ClassState`, `PolicyFileState`, `PolicyFileErrorKind`, `PolicyDigest`, `PolicyEditError`, `policy_settings_view`, `save_toggles`)
- `crates/agentdock-policy/tests/policy_edit.rs`

New (PR 4):

- `src-tauri/src/commands/policy_settings.rs` (`policy_settings_load`, `policy_settings_save`, error codes)
- `src-tauri/tests/fixtures/ipc/policy_settings_view.json` (`{ "view": <one PolicySettingsView>, "states": [<every ClassState>], "file_states": [<every PolicyFileState>], "file_errors": [<every PolicyFileErrorKind>], "error_codes": [<every IPC code>] }`; Rust tests `policy_settings_view_matches_fixture` and `policy_settings_codes_match_fixture` with exhaustive `match`es in `commands/policy_settings.rs`; TS test in `PolicySettings.test.tsx`; CONVENTIONS §0 rule 10 (a))

New (PR 5):

- `src/ipc/policySettings.ts`, `src/components/PolicySettings.tsx`, `src/components/PolicySettings.test.tsx`

Modified (PR 1): `crates/agentdock-orchestrator/src/approvals.rs` (`prepare`: tier read and `tighten`), `crates/agentdock-orchestrator/src/guarded.rs` (581: tier read and `tighten`), `crates/agentdock-policy/src/tier.rs` (`tighten` gates `Command` at `Tier4`; its doc comment; tests `tighten_tier3_asks_for_push_pr_external` and the line-200 assertion), `crates/agentdock-orchestrator/tests/approvals_adversarial.rs` and `crates/agentdock-orchestrator/tests/guarded_operations.rs` (the §6 PR 1 tests).

Modified (PR 2): `crates/agentdock-policy/src/rules.rs` (`AUTO_APPROVABLE`, `auto_approvable`), `crates/agentdock-policy/src/lib.rs` (`pub mod rules_edit;` and re-exports).

Modified (PR 3a): `crates/agentdock-policy/src/rules.rs` (`decide`; module docs lines 7–11; unit test `git_push_allow_requires_created_by_user` becomes `allow_outside_allow_list_never_approves`), `crates/agentdock-orchestrator/src/approvals.rs` (`RuleSource::load` logs ignored rule ids), and the tests that today rely on a policy-approved `git_push` or `pr_write` (they approve as the user instead, or assert `AskUser`): `crates/agentdock-orchestrator/tests/guarded_operations.rs` (lines 575, 633, 659, 684, 716, 739, 820, 884, 925), `crates/agentdock-orchestrator/tests/publish_push.rs` (1290, the crash child), `crates/agentdock-orchestrator/tests/task_flow.rs` (3614).

Modified (PR 3b): `crates/agentdock-policy/src/classify.rs` (`Classification.runs_git`), `crates/agentdock-policy/src/rules.rs` (`ask_for_git_read_only`), `crates/agentdock-orchestrator/src/approvals.rs` (`classify_checked` 1368, `prepare`: Q5 and Q6), `crates/agentdock-orchestrator/tests/approvals_adversarial.rs` (end-to-end tests).

Modified (PR 4): `crates/agentdock-orchestrator/src/approvals.rs` (`ApprovalService::policy_settings`, `save_policy_settings`), the registration of the two commands (CONVENTIONS §0 rule 8): `src-tauri/src/commands.rs` (`pub mod policy_settings;`), `src-tauri/src/lib.rs`, `src-tauri/build.rs`, `src-tauri/capabilities/default.json` (`allow-policy-settings-load`, `allow-policy-settings-save`), `src-tauri/tests/command_registration.rs`.

Modified (PR 5): `src/components/SettingsView.tsx` (`SETTINGS_SECTIONS` gains `'approvals'`, label, section body), `src/components/SettingsView.test.tsx` (line 63 lists the sections), `src/i18n/messages.ts` (zh-TW and en-US).

Ripple (CONVENTIONS §0 rule 6; re-run on the current main before each PR and before opening it):

- `rg -n "decide\(|decide_for_role\(|decide_reviewer\(|tighten\(" crates src-tauri` (known at `b8a8e37`: non-test calls `approvals.rs` 1480, `guarded.rs` 581; `tighten` only in `tier.rs`). Every non-test call gets `tighten` (PR 1).
- `rg -n "PolicyClass::(GitPush|PrWrite|ExternalWrite)|created_by_user" crates src-tauri` (known: the PR 3a test lines above, `approvals_adversarial.rs` 443, `approvals.rs` 2438): every test whose expected outcome depends on a policy-approved push, PR write or external write is changed in PR 3a.
- `rg -n "Classification \{|classify_checked\(" crates src-tauri` (known: `classify.rs` 430, 2091, 2105, 2182; `approvals.rs` 1368 and its callers): PR 3b adds `runs_git`.
- `rg -n "SETTINGS_SECTIONS|settings\.section\." src` (known: `SettingsView.tsx` 10–14, `SettingsView.test.tsx` 63, `messages.ts`): PR 5.
- `rg -n "error_codes|POLICY_SETTINGS_ERROR_CODES" src-tauri src`: the new IPC codes reach the frontend; `npm run typecheck` is part of PR 4 and PR 5 acceptance.

Crate deps used: agentdock-policy: agentdock-core, serde, serde_json, dev:tempfile; agentdock-orchestrator: agentdock-core, agentdock-policy, agentdock-store, tokio, tracing, dev:rusqlite; src-tauri: agentdock-orchestrator, agentdock-policy, serde, serde_json, tauri

## 4. Public types and signatures

```rust
// crates/agentdock-policy/src/rules.rs (PR 2)
/// The only classes a policy Allow rule can approve (Q1). Order is display order.
pub const AUTO_APPROVABLE: [PolicyClass; 3] = [PolicyClass::ReadOnly, PolicyClass::WorkspaceEdit, PolicyClass::Command];
/// A `match` with no wildcard arm: a new `PolicyClass` fails to compile here until it is placed.
pub fn auto_approvable(class: PolicyClass) -> bool;
// PR 3b: non-loosening like `tighten`; `Approve` + `ReadOnly` + `runs_git` → `AskUser`, everything else unchanged.
pub fn ask_for_git_read_only(decision: PolicyDecision, class: PolicyClass, runs_git: bool) -> PolicyDecision;

// crates/agentdock-policy/src/classify.rs (PR 3b): extends P4-2's Classification with one field
//   pub runs_git: bool,   // some segment's program is git (the lookup that picks `git_rule`, classify/rules.rs 785)

// crates/agentdock-policy/src/rules_edit.rs (PR 2)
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

/// `Display` written by hand like `PolicyFileError` (`rules.rs` 211): `agentdock-policy` has no `thiserror`.
/// Messages name a key path, a rule id or a class, never a value or the file content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyEditError {
    ChangedOnDisk,                 // "policy.json changed on disk; reload it"
    FileInvalid,                   // the file does not load cleanly (DenyRulesOnly / Ignored)
    UnknownFields(String),         // key path only, e.g. "rules[2].scope"
    NotAutoApprovable(PolicyClass),
    HandWrittenRule(PolicyClass),  // a hand Deny blocks "on", a hand Allow blocks "off"
    ReservedId(String),            // a `ui.auto.*` id that is not the settings screen's rule
    LoosenNotConfirmed,
    TooManyRules,
    Write,                         // I/O kind only
}

/// Pure: what the screen shows for `load` (from `load_policy`) and the bytes' digest.
pub fn policy_settings_view(path: &std::path::Path, load: &PolicyLoad, digest: &PolicyDigest) -> PolicySettingsView;
/// Reads `path` again, checks, writes atomically, returns the view of the new file (§5 PR 2).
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
    /// Reads the file now (like every request) and builds the view.
    pub fn policy_settings(&self) -> PolicySettingsView;
    /// Serialized by a `tokio::sync::Mutex<()>` of the service; logs `before`/`after` digests and the
    /// loosened / tightened classes with `tracing::info!`, never file content.
    pub async fn save_policy_settings(&self, toggles: Vec<(PolicyClass, bool)>, expected: PolicyDigest,
        confirm_loosen: Vec<PolicyClass>) -> Result<PolicySettingsView, PolicyEditError>;
}
// RuleSource::Fixed (tests) → policy_settings returns file_state Loaded with an empty path;
// save_policy_settings returns Err(Write) and writes nothing.
```

```rust
// src-tauri/src/commands/policy_settings.rs (PR 4)
#[tauri::command] pub async fn policy_settings_load(state: tauri::State<'_, AppState>) -> Result<PolicySettingsView, IpcError>;
#[tauri::command] pub async fn policy_settings_save(state: tauri::State<'_, AppState>, toggles: Vec<ClassToggle>,
    digest: String, confirm_loosen: Vec<PolicyClass>) -> Result<PolicySettingsView, IpcError>;
#[derive(serde::Deserialize)] pub struct ClassToggle { pub class: PolicyClass, pub auto: bool }
// codes: policy_changed_on_disk, policy_file_invalid, policy_unknown_fields, class_not_auto_approvable,
//        class_has_hand_written_rule, policy_reserved_id, loosen_not_confirmed, policy_too_many_rules,
//        policy_write_failed; plus `starting` / `startup_failed` from AppState::ready() (src-tauri/src/state.rs 112), shared by every command
```

```ts
// src/ipc/policySettings.ts (PR 5) — mirrors of the IPC-only enums above (checked against policy_settings_view.json)
export const POLICY_CLASS_STATES = ['auto', 'ask', 'denied_by_rule', 'user_only', 'not_offered'] as const;
export const POLICY_FILE_STATES = ['absent', 'loaded', 'deny_rules_only', 'ignored'] as const;
export const POLICY_FILE_ERROR_KINDS = ['io', 'parse', 'version', 'too_many_rules', 'bad_id', 'duplicate_id', 'reserved_prefix', 'allow_for_user_only_class'] as const;
export const POLICY_SETTINGS_ERROR_CODES = [/* exactly the fixture's error_codes */] as const;
export async function policySettingsLoad(): Promise<PolicySettingsView>;
export async function policySettingsSave(toggles: { class: PolicyClass; auto: boolean }[], digest: string, confirmLoosen: PolicyClass[]): Promise<PolicySettingsView>;
// src/components/PolicySettings.tsx — no props; loads its own data
export function PolicySettings(): JSX.Element;
```

## 5. Implementation steps

### PR 1 — tier wiring (P2-10b step 5, Q2, Q3)

1. Write the §6 PR 1 tests.
2. `tier.rs` `tighten`: replace the class-only `gated` with a `match (class, tier)` that has no wildcard arm: `GitPush | PrWrite | ExternalWrite` gated at `Tier3 | Tier4`; `Command` gated at `Tier4` only; every other class at every tier not gated. `Deny` and `AskUser` never change; tiers 0–2 change nothing. Update the doc comment and `tighten_tier3_asks_for_push_pr_external` (tier 4 now also lists `Command`; the assertion at line 200 stays `WorkspaceEdit` → unchanged).
3. `approvals.rs` `prepare` (1437): read `store.policy_tier_for_task(task)` next to the other store reads; on `Err` log `tracing::warn!(task_id, error kind)` and use `PolicyTier::Tier4`. The decision becomes `tighten(decide_for_role(..)?, class, tier)`. One call covers both roles: `decide_for_role` already picks `decide_reviewer` (`rules.rs` 169–186), so the reviewer path has no call site of its own.
4. `guarded.rs` 581: inside the existing `blocking` closure, read the tier the same way (error → `Tier4`) and wrap: `tighten(decide(operation_class(kind), PathVerdict::default(), &rules.load().file), operation_class(kind), tier)`.
5. README "Shared files", `decide` call sites line: P4-7 PR 1 wraps both (this packet's README edit already says so).

### PR 2 — allow-list and editing (policy crate only)

1. Write the §6 PR 2 tests.
2. `AUTO_APPROVABLE`, `auto_approvable` (no wildcard arm) in `rules.rs`. Nothing calls them in `decide` yet (PR 3a).
3. `policy_settings_view`: for each of the 13 classes, in the order `decide` uses (`rules.rs` 117–143: user Deny rules come before `requires_user`): any Deny rule of the class in `load.file` → `DeniedByRule` (its ids in `rule_ids`), for every class; `requires_user` → `UserOnly`; `!auto_approvable` → `NotOffered`; any Allow rule → `Auto` (`ui_managed` when `ui.auto.<class>` is one of them, other Allow ids in `rule_ids`); else `Ask`. `ignored_rule_ids` = Allow rules whose class is outside `AUTO_APPROVABLE` (from the parsed file; empty for `DenyRulesOnly` / `Ignored`, whose `load.file` holds no Allow rule). `file_state` from `load.status` and `digest == "absent"`.
4. `save_toggles`, in this order (each failure writes nothing):
   1. Read the bytes (the same 256 KiB cap as `read_policy_bytes`), digest (`"absent"` if missing); `!= expected` → `ChangedOnDisk`.
   2. `load_policy(path).status` not `Loaded` → `FileInvalid` (fail closed: a broken file is never overwritten).
   3. Parse the bytes as `serde_json::Value`: a top-level key other than `version` / `rules`, or a rule key other than `id` / `class` / `decision` / `created_by_user` → `UnknownFields("<path>")` (the P6-4 rule: re-serializing would drop it).
   4. Any toggle class with `!auto_approvable` → `NotAutoApprovable(class)`.
   5. A rule whose id starts with `ui.auto.` but is not exactly `{ id: "ui.auto.<its class>", decision: allow }` with that class in `AUTO_APPROVABLE` → `ReservedId(id)`.
   6. For each toggle: `true` on a class with a Deny rule, or `false` on a class with a hand-written Allow rule (not `ui.auto.*`) → `HandWrittenRule(class)`. Otherwise add (`created_by_user: true`) or remove `ui.auto.<class>`; other rules keep their order, new rules are appended.
   7. Loosened = classes in `Auto` after and not before. `confirm_loosen` as a set must equal it exactly (empty when nothing loosens) → else `LoosenNotConfirmed`.
   8. `validate` the new file (`TooManyRules` from the 64-rule limit maps to `TooManyRules`).
   9. No change → return the current view, write nothing. Else `serde_json::to_vec_pretty` + `\n`, write `policy.json.tmp` (create the parent folder), `sync_all`, `rename`; on any error remove the temp file → `Write`. Return the view of the new bytes.

### PR 3a — engine allow-list (Q1)

1. Write the §6 PR 3a tests; change the tests listed in §3 first so they fail for the right reason: each test that needs a push or PR write to run approves it as the user (`guarded_operations.rs` already has `decide(UserDecision::Approve)`; the `publish_push.rs` crash child approves through the service before the effect point) or, where the test is about the policy itself, asserts `AskUser`.
2. `decide`: the Allow lookup becomes `of_class(Allow).filter(|_| auto_approvable(class)).next()`; the `GitPush`/`created_by_user` condition (line 136) is removed because `GitPush` is no longer reachable. Deny rules still apply to every class. Update the module docs (lines 7–11).
3. `RuleSource::load` (`approvals.rs` 1395): after a load, `tracing::warn!(rule_ids = ?ids, "allow rules outside the auto-approvable classes are ignored")` when any exist (ids only).
4. After this PR `execute_guarded` can no longer be policy-approved: every `operation_class` (`approvals.rs` 787–799) is outside the allow-list. Its `tighten` stays (defense in depth); from here on only `every_decide_call_site_is_tightened` notices its removal (see §11).

### PR 3b — `allow_once` only (Q5), git (Q6), end to end

1. Write the §6 PR 3b tests.
2. `Classification.runs_git`: set where a segment's program resolves to `git` (`classify/rules.rs` 785); every struct literal of the ripple search sets it.
3. `classify_checked` returns `runs_git` too; `prepare` computes `ask_for_git_read_only(tighten(decide_for_role(..)?, class, tier), class, runs_git)` (`tighten` stays the innermost wrapper of the decision call).
4. Q5, in `prepare` before the payload is built: if the decision is `Approve` and `options` contain an `AllowAlways` but no `AllowOnce`, the decision becomes `AskUser`. Nothing changes in `resolve_locked` (`approvals.rs` 1218): user decisions keep `[AllowOnce, AllowAlways]`, and a request with no allow option keeps `builtin.no_allow_option`.

### PR 4 — IPC

1. Write the §6 PR 4 tests.
2. `ApprovalService::policy_settings` / `save_policy_settings` (§4): the path comes from `RuleSource::File`; the save runs in `spawn_blocking` while holding the service's new `tokio::sync::Mutex<()>`; on success `tracing::info!(before, after, loosened, tightened)`.
3. `commands/policy_settings.rs`: both commands call `AppState::ready()` first (`src-tauri/src/state.rs` 112: `starting` / `startup_failed`, the codes every command already returns; the fixture's `error_codes` lists the nine `PolicyEditError` codes and these two); `toggles` is a list of `{ class, auto }` only (no "all", no wildcard); each `PolicyEditError` variant maps to its code in an exhaustive `match`; messages never contain file content.
4. Registration in the five places of CONVENTIONS §0 rule 8.

### PR 5 — Settings → Approvals

1. Write the §6 PR 5 tests.
2. `SETTINGS_SECTIONS` becomes `['agents', 'projects', 'approvals', 'updates']` (P6-4 adds `checks` next to it); `LABELS.approvals = 'settings.section.approvals'`.
3. `PolicySettings`: loads `policy_settings_load` on mount. Three switch rows for `state` `auto` / `ask` (a `denied_by_rule` row shows the switch off and disabled with the rule ids; an `auto` row with hand-written `rule_ids` shows it on and disabled: "Allowed by your rule <id>; edit policy.json to change it"). The other ten rows are a read-only list: `user_only` → "Only you can approve this", `not_offered` → "AgentDock never auto-approves this", `denied_by_rule` → "Always denied by your rule <id>". `ignored_rule_ids` non-empty → a note that those hand-written rules are ignored. The UI never decides a state itself; it shows `state` (P4-4 §11).
4. Turning a switch on opens a confirm dialog (focus on Cancel, Escape closes only the dialog, the Settings overlay's Escape handler does not fire, no keyboard shortcut confirms); "Allow" sends `policy_settings_save` with that class in `confirm_loosen`. When the result would have both `workspace_edit` and `command` on, the same dialog adds the arbitrary-program warning and needs a second "I understand" check before "Allow" is enabled (wording only: the backend already requires the confirmation). Turning a switch off saves at once.
5. Wording (both languages): the `command` switch: "Equals running code from the task worktree. Only fixed forms such as `cargo test` or `npm test` are covered; pipelines, `&&` and unknown programs always ask." Section text: applies to every project; only to sessions AgentDock started in trusted workspaces and to requests that reach AgentDock; an agent in its own auto or bypass mode is not governed by these switches; in tier 4 projects commands still ask; git commands and anything outside the worktree always ask. No text says "full access", "skip confirmations" or that AgentDock controls the agent's own modes.
6. `file_state` `deny_rules_only` / `ignored`: a banner ("policy.json could not be read: only its Deny rules apply" / "…: every request asks you"), the `file_error` kind, the file path with "Copy path", every switch disabled, no Reset button.
7. State × UI exit table (CONVENTIONS §0 rule 10 (c), for the screen's own states):

| State | What the user sees | What they press | Command | Result |
| --- | --- | --- | --- | --- |
| loaded / absent | switches | a switch on → dialog → Allow | `policy_settings_save` (with `confirm_loosen`) | new view; or a code below |
| confirm dialog open | warning text | Cancel or Escape | — | switch unchanged |
| switch off | — | a switch off | `policy_settings_save` | new view |
| `policy_changed_on_disk` | "policy.json was changed outside AgentDock. Reload to see the current rules." | Reload | `policy_settings_load` | current view; nothing was written |
| `policy_unknown_fields` / `policy_reserved_id` / `class_has_hand_written_rule` | the message by code, with the key path or rule id | Copy path, then edit the file by hand; Reload | `policy_settings_load` | current view |
| deny_rules_only / ignored | banner, switches disabled | Copy path; Reload after fixing the file | `policy_settings_load` | current view |
| `policy_write_failed` / `starting` | the message by code | Retry (the same request) or Reload | `policy_settings_save` / `policy_settings_load` | as above |
| closed Settings during a save | — | reopen Settings → Approvals | `policy_settings_load` | the file's real state |

## 6. Tests to write first

Every invariant row of the table at the end of this section names its precondition assertion (so a test cannot pass because its setup never happened) and a mutation that must make a test fail. Temp directories contain a space and CJK characters (CONVENTIONS §5).

PR 1 (`approvals_adversarial.rs`, `guarded_operations.rs`, `decide_call_sites.rs`, `tier.rs` unit tests):

| Test | Expected |
| --- | --- |
| `every_decide_call_site_is_tightened` | walks `crates/agentdock-orchestrator/src` (`env!("CARGO_MANIFEST_DIR")`), cuts each file at its first `#[cfg(test)]`; every `\b(decide|decide_for_role|decide_reviewer)\(` that is not a `fn` definition or a `use` line is immediately preceded, ignoring whitespace, by `tighten(`. Precondition: at least 2 hits found, one in `approvals.rs` and one in `guarded.rs` |
| `tier4_command_allow_rule_asks_user` | a project at tier 4 (`project.registered` + `project.policy_tier_changed`), a `command` Allow rule (file), `cargo test` request → `approval.requested`, no policy `approval.resolved`, pending card. Precondition: the same request with the project at tier 3 is approved by policy in the same test |
| `tier3_push_allow_rule_asks_user_guarded` | tier 3, `git_push` Allow rule (`created_by_user`), `execute_guarded` → pending, no policy resolution. Precondition: at tier 2 the same rule approves (this precondition is replaced in PR 3a, see A2) |
| `tier_read_error_is_tier4` | `projects.policy_tier` set to an invalid value through a second `rusqlite` connection; precondition `store.policy_tier_for_task(task).is_err()`; a `command` request with a `command` Allow rule → asks |
| `tier2_unchanged` | tier 2 and a project without a recorded tier: the `command` rule approves as before |
| `tighten_tier3_asks_for_push_pr_external` (updated), `tighten_tier4_asks_for_command`, `tighten_never_loosens` (unchanged) | tier 3: only push / PR / external gated; tier 4: those and `Command`; `WorkspaceEdit` and `ReadOnly` never |

PR 2 (`crates/agentdock-policy/tests/policy_edit.rs`):

| Test | Expected |
| --- | --- |
| `auto_approvable_is_exactly_three` | over an exhaustive list of all 13 classes (built from a no-wildcard `match`; precondition: the list has 13 distinct entries) the set where `auto_approvable` is true equals `AUTO_APPROVABLE` = {`read_only`, `workspace_edit`, `command`} |
| `user_only_class_cannot_be_set_auto` | for every class outside `AUTO_APPROVABLE`: `save_toggles(.., [(class, true)], .., [class])` → `NotAutoApprovable`; file bytes unchanged, no `.tmp` left. Precondition: the same call with `command` succeeds on a copy of the file |
| `invalid_file_refuses_save_and_stays_unchanged` | a `DenyRulesOnly` file (valid JSON, a `pr_merge` Allow) and an `Ignored` file (not JSON): `FileInvalid`, bytes unchanged. Precondition: `load_policy` reports that status |
| `changed_on_disk_refused` | view, change the file, save with the old digest → `ChangedOnDisk`, file as changed |
| `unknown_field_refused` | `"note": "x"` at the top level and `"scope": "x"` inside a rule → `UnknownFields` naming the path, bytes unchanged |
| `loosen_needs_confirm_tighten_does_not` | on without `confirm_loosen` → `LoosenNotConfirmed`; on with `[command]` → ok; on with `[command, read_only]` while only `command` loosens → `LoosenNotConfirmed`; off with an empty list → ok |
| `hand_written_rules_preserved` | a hand Deny (`external_write`), a hand Allow (`workspace_edit`, id `mine`) and a hand `git_push` Allow, in that order: toggling `command` on keeps them in order and appends `ui.auto.command` |
| `hand_written_rule_blocks_toggle` | `command` on while a hand Deny for `command` exists → `HandWrittenRule`; `workspace_edit` off while `mine` allows it → `HandWrittenRule` |
| `reserved_id_misuse_refused` | a hand rule `ui.auto.command` with class `git_push` → `ReservedId` |
| `hand_deny_beats_ui_allow_in_view` | `ui.auto.command` and a hand Deny for `command` → view state `DeniedByRule`; a hand Deny for `pr_merge` → `DeniedByRule`, not `UserOnly` (the order of `decide`) |
| `absent_file_save_creates_v1` | no file, digest `absent`, `command` on → file with `version: 1` and exactly `ui.auto.command` |
| `no_change_writes_nothing` | toggling an already-on class on → same digest, file mtime and bytes unchanged |
| `view_lists_ignored_allow_rules` | a hand `git_push` Allow → its id in `ignored_rule_ids`, `git_push` state `NotOffered` |
| `rename_over_existing_file` | a second save over an existing file succeeds (Windows CI runs it too) |

PR 3a:

| Test | Expected |
| --- | --- |
| `allow_outside_allow_list_never_approves` (`rules.rs`, replaces `git_push_allow_requires_created_by_user`) | `git_push`, `pr_write`, `external_write` Allow rules with `created_by_user: true` → `AskUser`; their Deny rules → `Deny`. Precondition: the same file shape with class `command` → `Approve` |
| `push_allow_rule_never_auto_approves_guarded` (`guarded_operations.rs`, replaces PR 1's tier-3 test) | tiers 0–4: a `git_push` Allow rule leaves the operation pending; the user's approval then runs it. Precondition: the guarded path still writes `approval.requested` (the request reached the decision) |
| the tests changed by the §3 PR 3a list | still pass, now with user approvals |

PR 3b (end to end, `approvals_adversarial.rs`, real `policy.json` through `Rules::File`):

| Test | Expected |
| --- | --- |
| `ui_auto_command_writes_policy_actor` | a file written by `save_toggles` with `command` on; `cargo test` request → `approval.requested` then `approval.resolved{approved}` with `actor.kind == policy`, `policy_rule_id == "ui.auto.command"`; no `approval.*` event with actor `user`; the mock receives the `allow_once` option id. Precondition: exactly one `approval.resolved` |
| `policy_approval_persists_before_answer` | the delayed-commit projector of `approve_flow_persists_before_answer`, with a policy approval: the agent is answered only after the commit. Precondition: the resolution's actor is `policy` |
| `corrupt_policy_file_asks` | after the previous setup, truncate the file to non-JSON → request pending, no resolution. Precondition: the same request was auto-approved before the truncation |
| `reviewer_ignores_ui_auto_edit` | role `review`, `ui.auto.workspace_edit` on, an edit request → `denied{builtin.reviewer_read_only}`. Precondition: the same request in an implementation session is auto-approved |
| `allow_always_only_asks_user` | policy approves `command`, the agent offers `allow_always` and `reject_once` only → pending card. Precondition: with `allow_once` also offered, the same request is auto-approved with `allow_once` |
| `git_status_not_auto_with_read_only` | `ui.auto.read_only` on, `git status` → pending. Precondition: a `read` kind request on a worktree file is auto-approved, and `git status` classifies as `read_only` with `runs_git` |
| `switch_mode_never_auto` | `ui.auto.read_only` on, a `switch_mode` request → pending (it is `unclassified`, `classify.rs` 1845). Precondition: the `read` request above is auto-approved |
| `path_ask_still_asks_with_ui_allow` | `ui.auto.workspace_edit` on, an edit whose path P4-1 answers `Ask` → pending (the `path_ask_never_auto_approved` pattern, `rules.rs` 538) |
| `tier4_ui_auto_command_asks` | Q2 through a file written by `save_toggles`. Precondition: tier 2 auto-approves |

PR 4: `every_command_is_registered` (two new names), `policy_settings_view_matches_fixture`, `policy_settings_codes_match_fixture`, `save_rejects_user_only_class_over_ipc` (`pr_merge` toggle → `class_not_auto_approvable`, file unchanged), `save_log_has_no_content` (orchestrator unit test: a minimal `tracing::Subscriber` written in the test and installed with `tracing::subscriber::with_default` around a current-thread runtime, because `tracing-subscriber` is not in `Cargo.lock`; the `info!` runs on the calling task after the blocking write returns; it sees the two digests and the class names, and no rule id or file text. Precondition: the subscriber recorded exactly one event).

PR 5 (`PolicySettings.test.tsx`, `SettingsView.test.tsx`): the fixture's arrays equal the `as const` arrays; exactly three switches, and no switch for any class whose fixture state is `user_only` / `not_offered`; turning `command` on opens the dialog and nothing is sent before "Allow"; "Allow" sends `confirm_loosen: ['command']`; Enter with the dialog just opened does not confirm (focus on Cancel); `workspace_edit` + `command` shows the second check and "Allow" stays disabled until it is ticked; turning off sends at once with `confirm_loosen: []`; `deny_rules_only` shows the banner, disabled switches, "Copy path" and no button named Reset; `policy_changed_on_disk` shows the reload text; the wording assertions of §5 PR 5 step 5 (the `command` text, all projects, native auto modes not governed, tier 4) in both languages; no rendered text matches /full access|skip confirm|完全權限|略過確認/i; `SettingsView` with `initialSection="approvals"` renders `PolicySettings`.

### Invariants that block merge

| ID | Invariant | Test and precondition assertion | Mutation that must fail a test |
| --- | --- | --- | --- |
| A1 | A `requires_user` class (the six user-only classes and `config_write`) or any class outside the allow-list can never be set to auto: IPC refuses, the engine ignores, the UI draws no switch | `user_only_class_cannot_be_set_auto` (all 10, bytes unchanged; precondition: `command` succeeds), `save_rejects_user_only_class_over_ipc`, `allow_outside_allow_list_never_approves`, existing `user_only_classes_never_auto_approved` (`rules.rs` 484), PR 5 switch-count test | remove the `auto_approvable` check in `save_toggles`; add a wildcard arm `_ => true` to `auto_approvable`; drop the filter in `decide` |
| A2 | Tiers tighten at run time: every decision call is wrapped in `tighten`; a tier read error is tier 4; tier 4 asks for `command` | `every_decide_call_site_is_tightened` (precondition: ≥ 2 hits, both files), `tier4_command_allow_rule_asks_user` (precondition: tier 3 approves), `tier_read_error_is_tier4` (precondition: the read fails), `tier3_push_allow_rule_asks_user_guarded` until PR 3a | remove `tighten` at either call site; map a read error to `Tier2`; drop `Command` from the tier-4 arm. After PR 3a the guarded-path removal is caught by the source scan only (§11) |
| A3 | A broken file fails closed: the engine never loosens, the screen never overwrites it | `corrupt_policy_file_asks` (precondition: approved before truncation), `invalid_file_refuses_save_and_stays_unchanged` (precondition: `load_policy` status) | treat `Ignored` as `Loaded` in `RuleSource::load`; skip step 2 of `save_toggles` |
| A4 | Every auto-approval writes approval events with actor `policy` and `policy_rule_id`; no settings path produces an actor-`user` approval event | `ui_auto_command_writes_policy_actor` (precondition: exactly one resolution); store / validator rule `validate_fixtures.py` 1166–1178 (policy decisions must name `policy_rule_id`) | `ActorKind::Policy` → `ActorKind::User` at `approvals.rs` 1737; skip `approval.requested` |
| A5 | Persist before answering the agent, also for policy decisions | `policy_approval_persists_before_answer` (precondition: actor `policy`), existing `approve_flow_persists_before_answer` | answer the connection before the `approval.resolved` commit in `resolve_locked` |
| A6 | Loosening needs a backend confirmation that names exactly the loosened classes; tightening applies at once | `loosen_needs_confirm_tighten_does_not` | check `confirm_loosen` only in the frontend; accept a superset; accept a non-empty list as "confirmed" |
| A7 | Atomic write with the digest lock; hand-written rules kept; no change → no write | `changed_on_disk_refused`, `hand_written_rules_preserved`, `no_change_writes_nothing`, `rename_over_existing_file` | `fs::write` straight to `policy.json`; drop the digest compare; rebuild `rules` from the toggles only |
| A8 | No "everything" switch or bypass: `AUTO_APPROVABLE` has exactly 3 classes, IPC has no wildcard, `FORBIDDEN_PERMISSION_MODES` is not shortened | `auto_approvable_is_exactly_three` (precondition: 13 distinct classes enumerated), existing `forbidden_modes_are_refused_even_when_offered` (`crates/agentdock-acp/src/client.rs` 1180), PR 5 wording test | add a fourth class; remove an entry from `FORBIDDEN_PERMISSION_MODES` |
| A9 | Path `Ask` / `Deny` and the reviewer's read-only rule are not changed by UI rules | `path_ask_still_asks_with_ui_allow`, `reviewer_ignores_ui_auto_edit` (precondition: the implementation session is approved) | move the Allow lookup in `decide` before the `paths.any_ask` check; call `decide` instead of `decide_for_role` |
| A10 | Policy answers only `allow_once` (Q5) | `allow_always_only_asks_user` (precondition: with `allow_once` offered it is approved) | remove the Q5 check in `prepare` |
| A11 | Git and mode switches are never auto-approved as `read_only` (Q6) | `git_status_not_auto_with_read_only`, `switch_mode_never_auto` (precondition for both: a plain `read` is auto-approved) | drop `ask_for_git_read_only`; set `runs_git` to `false`; classify `switch_mode` as `read_only` |

Not testable here, written as not verified: the Windows rename failing while an antivirus or indexer holds `policy.json`.

## 7. Acceptance commands and expected results

Rust builds use the target directory `D:\cargo-target\agentdock` on the owner's Windows machine (`CARGO_TARGET_DIR`); Linux uses the default.

```bash
cargo test -p agentdock-policy                                        # tier, rules, policy_edit pass
cargo test -p agentdock-orchestrator --test decide_call_sites
cargo test -p agentdock-orchestrator --test approvals_adversarial
cargo test -p agentdock-orchestrator --test guarded_operations --test publish_push --test task_flow
cargo test -p agentdock-desktop --test command_registration            # PR 4
cargo test -p agentdock-desktop policy_settings                        # PR 4 fixture tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
npm run typecheck && npm test && npm run build                         # PR 4, PR 5
python -B -I docs/tasks/lint_packets.py                                 # 0 violations
```

Before each PR: the §3 ripple searches on the current main, with every hit updated. Windows-only (CI): `rename_over_existing_file` and `policy_edit` run on `windows-latest`; the job must have run them (a skipped job is not a pass).

## 8. Spec references and porting sources

- Owner decision (2026-12-17) and coordinator plan with decisions Q1–Q9 (untracked; summarized in §1 and README open question 40).
- P4-3 §5 step 2 (rule format, `decide` order), §6 tests; P4-4 §11 (UI shows backend state only); P2-10 §1, §5 step 5 (P2-10b wiring done here), §5 step 6 (`tighten`); P6-4 §1 (digest lock, unknown fields, atomic write); P3-10 §11 (`ForbiddenMode` scope); P3-11 (`SettingsView`).
- ADR-0002 APR-1 (policy in Rust before any auto-approve), APR-9 (only user-level config relaxes), APR-10 (default ask set), APR-11 (honest scope), PRL-4 (see Deviations); ADR-0003 open question 7; CONVENTIONS §6 invariants 1, 2, 7, 8.
- Code at `b8a8e37`: `rules.rs` 29, 33–35, 39–75, 85, 117–143, 149–186, 261–336, 374–400, 484, 538, 576; `tier.rs` 79–103, 160–204; `classify.rs` 16–19, 92–98, 323–353, 430–440, 1845; `approvals.rs` 787–799, 1218, 1368–1422, 1437–1488, 1599, 1715–1740; `guarded.rs` 577–604; `projects.rs` 87–98; `trust_gate.rs` 289–321; `adapters.rs` 116; `SettingsView.tsx` 10–14; `validate_fixtures.py` 1151–1178.
- No porting source.

## 9. Dependencies

None new. `agentdock-policy` already has `agentdock-core` (`sha256_bytes`), `serde`, `serde_json` and dev `tempfile`; `agentdock-orchestrator` already has `tracing` and `tokio`.

`PolicyEditError` gets a hand-written `Display` like `PolicyFileError` (`rules.rs` 211): `agentdock-policy` has no `thiserror` on main and this packet does not add it. <!-- lint: not a dependency -->

## 10. Model tier (honest)

PR 1, 2, 3a, 3b: strong model implements and reviews (decision call sites, fail-closed reads, atomic write, the allow-list that bounds every rule file). PR 4, 5: standard model implements; strong model reviews the error mapping, the confirmation path and every user-visible sentence.

## 11. Common mistakes and pitfalls

- Wrapping only one of the two decision calls, or adding a third without `tighten`. After PR 3a the guarded path can never be approved, so removing its `tighten` changes no behaviour test: only `every_decide_call_site_is_tightened` catches it. Keep the wrapper anyway (a later allow-list change would otherwise silently skip tiers there).
- Treating a tier read error as tier 2 ("the default").
- Putting the allow-list only in the UI or only in `save_toggles`: a hand-written file must not get past `decide` either.
- Refusing the whole file for an Allow rule outside the allow-list (Q1 says ignore; refusing would also drop every other Allow rule through `DenyRulesOnly`).
- Overwriting a `DenyRulesOnly` or `Ignored` file "to fix it": that deletes the user's Deny rules.
- Accepting `confirm_loosen: true`-style flags; the list must equal the loosened set.
- Writing `policy.json` directly; leaving `policy.json.tmp` behind on failure.
- Answering `allow_always` from a policy decision; or changing the no-allow-option path while doing Q5.
- Deciding "auto" in the frontend from the class name.
- Escape in the confirm dialog closing the whole Settings overlay (`SettingsView.tsx` listens on `window`).
- Logging rule content, the file text or `PolicyFileError`'s message with the file content in it (`PolicyFileError` already prints ids and positions only).
- Claiming in the UI or the release notes that AgentDock enforces these rules in an agent's own auto mode.
- Assuming the `tracing` log is an audit trail: no subscriber is installed in alpha.

## 12. Reviewer checklist

- [ ] Do both decision calls (and any new one) sit directly inside `tighten`, with a read error counted as tier 4 and tier 4 gating `command`?
- [ ] Does `decide` ignore Allow rules outside `AUTO_APPROVABLE` without refusing the file, and does `auto_approvable` have no wildcard arm?
- [ ] Is every A1–A11 precondition actually asserted, and does each listed mutation fail a test (try at least A1, A2, A3, A6)?
- [ ] Does `save_toggles` refuse, without writing, a changed, invalid or unknown-field file, and keep hand-written rules in order?
- [ ] Is `confirm_loosen` checked in Rust against the exact loosened set?
- [ ] Is the write atomic, the temp file removed on failure, and are saves serialized?
- [ ] Does policy answer only `allow_once`, and does `git status` with `ui.auto.read_only` still ask?
- [ ] Do the end-to-end tests show no actor-`user` approval event for policy decisions?
- [ ] Does the screen say the rules are global, do not govern agent-native auto modes, and avoid "full access" / "skip confirmations"?
- [ ] Is there no Reset button, no fourth switch and no IPC parameter that means "all"?
