# P2-10: Project policy tier (a: read-only detector, declaration file and `tighten`; b: confirmation, enforcement wiring and UI)

> **繁中摘要**：擁有者 2026-12-08 要求「專案 policy 分級」，並補充「最好要抽象化到未來各個專案都有辦法被輕鬆辨識分級」。等級 0 個人網站／筆記、1 個人工具、2 團隊產品（預設）、3 碰錢／權限／個資、4 分散式／協定核心。事件與投影在 P2-9a（`project.policy_tier_changed` 只能由 user 寫入；舊資料視為 2）；本包負責三層來源與執行點：(a) **自動辨識器**：只列檔名、只讀 manifest 與依賴宣告，**不執行 repo 內任何東西**，檔案數／深度／大小都有上限，規則是 app 內建、有版本號的 JSON 規則表（訊號類型、對應等級、zh-TW 與 en-US 說明），多條規則同時符合取最嚴格、證據全列；(b) **repo 宣告檔** `.agentdock/policy.json`（`schema_version`、`tier`、`reason`；格式與替代方案見 [docs/architecture/project-policy-file.md](../architecture/project-policy-file.md)），視為不受信任的輸入，P3-9 workspace trust 確認後才讀；(c) **使用者確認**：生效等級只來自 user 事件，事件記下建議等級、證據、規則表版本與宣告檔 hash。合併規則保守：建議等級取兩者較嚴格者；宣告檔較寬鬆時不生效、UI 顯示衝突與證據；變嚴格只作預選值。專案開啟或建 task 前會重跑辨識器，建議更嚴格時在「需要你」提示升級，**不自動升級、也不自動降級**；降低等級要再確認一次。執行點在 Rust 後端：`tighten` 包在既有 `decide` 之後，等級 3、4 時 policy 規則不能再自動核准 `git_push`／`pr_write`／`external_write`（改問使用者），**永遠不會讓核准變寬鬆**；所有等級都維持 P7-2a 推送不變式；「等級 0 直接 push 預設分支」排到 V1。**P2-10a**：`agentdock-policy::tier`（純函式庫）。**P2-10b**：orchestrator `ProjectTierService`、兩個 `decide` 呼叫點的接線、三個 Tauri 指令、確認對話框、徽章、升級提示。模型等級：a 強模型實作＋審查；b 一般模型實作＋強模型審查。

Issues: #51 | Gate (#51): G7 (host policy: a tier only makes approvals stricter) | Model tier: **a: St; b: S/R**

Line numbers refer to main `30ea8a1` (2026-12-08) unless a line names another commit.

Two PRs:

- **P2-10a**: `crates/agentdock-policy/src/tier*` — the versioned rule table, the bounded read-only listing and manifest reader, the declaration reader (only for a trusted root), `combine` and `tighten`. Pure library, no IPC, no process.
- **P2-10b**: `ProjectTierService` (preview, assess, set), `tighten` at the two `decide` call sites, the tier choice at registration, three Tauri commands, `PolicyTierDialog`, `PolicyTierBadge`, `TierUpgradeNotice`.

This packet is separate from P2-9 because P2-10b edits P2-9b's files and must name P2-9b as a §2 prerequisite (CONVENTIONS §0 rule 9).

## 1. Goal and non-goals

Goals:

- **Three sources, the user decides.** (a) The detector proposes a tier with evidence (which file, which signal, which rule). (b) The declaration file proposes a tier and a reason. (c) Only a user command appends `project.policy_tier_changed` (P2-9a; the store rejects any other actor), recording the suggested tier, the detector tier, the evidence (≤ 32), the rule-table version and the declaration's state and SHA-256 that the user saw.
- **Conservative merge.** Suggested tier = the stricter of detector and a valid declaration. A declaration looser than the detector is never applied or preselected; the dialog shows both tiers and the evidence. A stricter suggestion is only preselected; it is written when the user confirms. Lowering the tier needs a second confirmation in the UI and `confirm_lower` in the backend.
- **Extensible detector.** Rules are data (`builtin_tier_rules.json`, `version` 1): each has an id, a tier, `when` / `unless` signals (file name, file extension, directory with files, docs-only repository, dependency name per ecosystem, author count) and en-US + zh-TW text. Adding a rule is a JSON change plus a test; adding a signal type or ecosystem is a code change.
- **Bounded and inert.** Only `read_dir`, `symlink_metadata` and reads of named manifests and the declaration; at most 20 000 files, depth 12, 64 manifests of ≤ 1 MiB, declaration ≤ 16 KiB; no symlink or junction followed; every directory through P4-1's scope check. Nothing from the repository is executed, built or installed. The author count comes from `git log` through P5-1's wrapper, whose `safe_config` disables hooks and fsmonitor.
- **Re-assessment.** On opening a project in the sidebar and in the create-task form; a stricter suggestion shows `TierUpgradeNotice` above the "Needs you" tasks; nothing is written until the user confirms; a looser suggestion produces no notice.
- **Enforcement in Rust.** `tighten(decide(..), class, tier)` at both `decide` call sites (`approvals.rs` 948, `guarded.rs` 581). Tier 3–4: a policy `Approve` for `git_push`, `pr_write` or `external_write` becomes `AskUser`. `Deny` and `AskUser` never change; tiers 0–2 change nothing; a tier read error counts as tier 4. Allowed target branches are P7-2a's for every tier.
- **Portability.** The declaration format and an `AGENTS.md` snippet are in [docs/architecture/project-policy-file.md](../architecture/project-policy-file.md) (added with this packet), so other repositories and tools can adopt it.

Non-goals: tier 0 pushing to the default branch and per-tier target branches (V1: a new guarded operation kind in `execute_guarded`, contract enum changes and tests; README "Not yet covered"); any tier loosening an approval; a user-editable rule file and more ecosystems (Go, `pyproject.toml`, Maven); reading the declaration from a task worktree; adding the declaration to P3-9's trust rules (README open question 37); a reference from the owner's global CLAUDE.md (owner's decision, outside this repository).

## 2. Prerequisites and parallel work

- P2-10a prerequisites: P2-9a (`PolicyTier`, `TierBasis` and the other tier types in `agentdock-core`), P3-9 (`TrustStatus`, scan limits and `WorkspaceScope` use as in `trust/scan.rs`), P4-3a (`PolicyDecision`, `decide`).
- P2-10b prerequisites: P2-9b (`ProjectService`, `ProjectView`, `AddProjectForm`, `ProjectList`), P2-10a, P7-2a (it edits `guarded.rs` after P7-2a's push invariant lands), P8-5a (`TaskSidebar`, `CreateTaskForm`).
- Parallel: P2-10a with P5-5, P6-4 (wave 9); P2-10b with P8-5b, P8-6b, P9-3 (wave 14; adjacent-line conflicts in `messages.ts` only).
- Dependants: P9-2b (the walkthrough records the suggested tier and its evidence).

## 3. Files

P2-10a new:

- `crates/agentdock-policy/src/tier.rs` (module root: `pub mod detect; pub mod declaration;`, `tighten`, `combine`), `crates/agentdock-policy/src/tier/detect.rs`, `crates/agentdock-policy/src/tier/declaration.rs`, `crates/agentdock-policy/src/tier/builtin_tier_rules.json` (`include_str!`, `"version": 1`)
- `crates/agentdock-policy/tests/tier_detect.rs`, `crates/agentdock-policy/tests/tier_declaration.rs`

P2-10a modified: `crates/agentdock-policy/src/lib.rs` (`pub mod tier;`).

P2-10b new:

- `crates/agentdock-orchestrator/src/project_tier.rs` (`ProjectTierService`, `TierAssessment`, `TierError`), `crates/agentdock-orchestrator/tests/project_tier.rs`
- `src-tauri/src/commands/project_tier.rs` (`project_tier_preview`, `project_tier_assess`, `project_tier_set`; `TierAssessmentView`), `src-tauri/tests/fixtures/ipc/project_tier_view.json`
- `src/ipc/projectTier.ts`, `src/components/PolicyTierBadge.tsx`, `src/components/PolicyTierDialog.tsx`, `src/components/PolicyTierDialog.test.tsx`, `src/components/TierUpgradeNotice.tsx`

P2-10b modified: `crates/agentdock-orchestrator/src/approvals.rs` (line 948: `tighten` after `decide`), `crates/agentdock-orchestrator/src/guarded.rs` (line 581, same; P7-2a edits this file first), `crates/agentdock-orchestrator/src/lib.rs` (`pub mod project_tier;`), `crates/agentdock-orchestrator/src/projects.rs` (created by P2-9b; `register` takes an optional confirmed tier), `src-tauri/src/commands/projects.rs` (created by P2-9b; `project_register` gains `policy_tier`, `shown_digest`, `confirm_lower`), `src-tauri/tests/fixtures/ipc/project_view.json` (created by P2-9b; new error codes), `src/ipc/projects.ts` (created by P2-9b), `src/components/AddProjectForm.tsx` and `src/components/ProjectList.tsx` (created by P2-9b), `src/components/TaskSidebar.tsx` and `src/components/CreateTaskForm.tsx` (created by P8-5a), `src-tauri/src/state.rs`, `src-tauri/src/bootstrap.rs`, the command registration files of rule 8 (`src-tauri/src/commands.rs`, `src-tauri/src/lib.rs`, `src-tauri/build.rs`, `src-tauri/capabilities/default.json` with `allow-project-tier-preview`, `allow-project-tier-assess`, `allow-project-tier-set`, `src-tauri/tests/command_registration.rs`), `src/i18n/messages.ts`.

Crate deps used: agentdock-policy: agentdock-core, serde, serde_json, dunce, dev:tempfile; agentdock-orchestrator: agentdock-core, agentdock-integrations, agentdock-policy, agentdock-store, serde_json, thiserror, tokio; src-tauri: agentdock-orchestrator, agentdock-core, agentdock-policy, serde, tauri

## 4. Public types and signatures

```rust
// crates/agentdock-policy/src/tier.rs (P2-10a)
pub use agentdock_core::payload::project::{PolicyTier, TierBasis, TierEvidence, TierSignalKind, DeclarationState, DeclarationStatus}; // re-export of P2-9a types
pub fn tighten(decision: crate::PolicyDecision, class: crate::PolicyClass, tier: PolicyTier) -> crate::PolicyDecision;
pub fn combine(detection: &detect::Detection, declaration: &DeclarationState) -> TierSuggestion;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TierSuggestion { pub basis: TierBasis, pub conflict: bool /* declaration Valid and looser than the detector */ }

// crates/agentdock-policy/src/tier/detect.rs (P2-10a)
pub const MAX_LISTED_FILES: usize = 20_000; pub const MAX_DEPTH: usize = 12; pub const MAX_MANIFESTS: usize = 64;
pub const MAX_MANIFEST_BYTES: u64 = 1024 * 1024; pub const MAX_EVIDENCE: usize = 32;
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)] #[serde(deny_unknown_fields)]
pub struct TierRules { pub version: u32, pub skip_dirs: Vec<String>, pub rules: Vec<TierRule> }
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)] #[serde(deny_unknown_fields)]
pub struct TierRule { pub id: String, pub tier: PolicyTier, pub when: Vec<TierSignal>, #[serde(default)] pub unless: Vec<TierSignal>, pub message: LocalizedText }
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)] #[serde(tag = "signal", rename_all = "snake_case", deny_unknown_fields)]
pub enum TierSignal { FileName { paths: Vec<String> }, FileExtension { ext: String }, DirHasFiles { dir: String }, OnlyDocs,
    Dependency { ecosystem: Ecosystem, names: Vec<String> }, AuthorCount { min: Option<u32>, max: Option<u32> } }
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)] #[serde(rename_all = "snake_case")]
pub enum Ecosystem { Npm, Cargo, Pip }
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)] #[serde(deny_unknown_fields)]
pub struct LocalizedText { pub en_us: String, pub zh_tw: String }
pub fn builtin_tier_rules() -> TierRules;           // parses the embedded JSON; a test asserts it is valid
pub fn rules_version(rules: &TierRules) -> String;  // "builtin-<version>"
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoFacts { pub files: Vec<String> /* repo-relative, '/' */, pub listing_truncated: bool,
    pub dependencies: Vec<(Ecosystem, String /* manifest path */, String /* normalized name */)>, pub author_count: Option<u32> }
pub fn collect_facts(scope: &crate::path_scope::WorkspaceScope, root: &std::path::Path, rules: &TierRules, author_count: Option<u32>) -> RepoFacts;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection { pub tier: PolicyTier, pub evidence: Vec<TierEvidence>, pub evidence_truncated: bool, pub listing_truncated: bool, pub rules_version: String }
pub fn detect(facts: &RepoFacts, rules: &TierRules) -> Detection;   // pure

// crates/agentdock-policy/src/tier/declaration.rs (P2-10a)
pub const DECLARATION_PATH: &str = ".agentdock/policy.json"; pub const MAX_DECLARATION_BYTES: u64 = 16 * 1024;
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)] #[serde(deny_unknown_fields)]
pub struct Declaration { pub schema_version: u32 /* == 1 */, pub tier: PolicyTier, pub reason: String /* 1..=500 chars */ }
pub fn read_declaration(scope: &crate::path_scope::WorkspaceScope, root: &std::path::Path, trust: &crate::trust::TrustStatus) -> (DeclarationState, Option<Declaration>);
```

```rust
// crates/agentdock-orchestrator/src/project_tier.rs (P2-10b)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TierAssessment { pub current: PolicyTier, pub basis: TierBasis, pub conflict: bool,
    pub upgrade_suggested: bool /* basis.suggested_tier > current */, pub declaration_reason: Option<String>, pub digest: String /* sha256 of canonical basis */ }
#[derive(Debug, thiserror::Error)]
pub enum TierError {
    #[error("project not found")] UnknownProject,
    #[error("the assessment changed since it was shown")] AssessmentChanged,
    #[error("lowering the tier needs a second confirmation")] LowerNotConfirmed,
    #[error("the tier is already set to this value")] Unchanged,
    #[error(transparent)] Project(#[from] crate::projects::ProjectError),
    #[error(transparent)] Trust(#[from] crate::trust_gate::TrustError),
    #[error(transparent)] Store(#[from] agentdock_store::Error),
}
pub struct ConfirmedTier { pub tier: PolicyTier, pub shown_digest: String, pub confirm_lower: bool }
pub struct ProjectTierService { /* Arc<Store>, Arc<TrustGate>, Git wrapper, TierRules */ }
impl ProjectTierService {
    pub async fn preview(&self, path: &str) -> Result<TierAssessment, TierError>;           // unregistered folder (current = Tier2)
    pub async fn assess(&self, project: &ProjectId) -> Result<TierAssessment, TierError>;
    pub async fn set_tier(&self, project: &ProjectId, choice: ConfirmedTier) -> Result<PolicyTier, TierError>; // project.policy_tier_changed, actor user
}
// src-tauri/src/commands/project_tier.rs (P2-10b) — IPC-only view
#[derive(Debug, Clone, serde::Serialize)]
pub struct TierAssessmentView { pub current: u8, pub suggested: u8, pub detector: u8, pub conflict: bool, pub upgrade_suggested: bool,
    pub rules_version: String, pub evidence: Vec<TierEvidence>, pub evidence_truncated: bool, pub listing_truncated: bool,
    pub declaration: DeclarationState, pub declaration_reason: Option<String>, pub digest: String }
```

```ts
// src/ipc/projectTier.ts (P2-10b) — mirror of TierAssessmentView in src-tauri/src/commands/project_tier.rs; checked by project_tier_view.json
export interface TierAssessmentView { current: number; suggested: number; detector: number; conflict: boolean; upgrade_suggested: boolean;
  rules_version: string; evidence: { rule_id: string; signal: string; tier: number; path?: string; detail?: string }[];
  evidence_truncated: boolean; listing_truncated: boolean; declaration: { status: string; tier?: number; sha256?: string };
  declaration_reason: string | null; digest: string }
export const TIER_ERROR_CODES = [/* exactly project_tier_view.json `error_codes` */] as const;
```

## 5. Implementation steps

### P2-10a

1. Write the §6 tests.
2. `builtin_tier_rules.json` (version 1). `skip_dirs`: `.git`, `node_modules`, `target`, `vendor`, `dist`, `build`, `.venv`. Rules (each with en-US and zh-TW `message`):
   - `builtin.static_site` tier 0: `file_name` `hugo.toml`, `hugo.yaml`, `_config.yml`, `mkdocs.yml`; `builtin.docs_only` tier 0: `only_docs` (every listed file has a doc or image extension: `md`, `rst`, `txt`, `adoc`, `png`, `jpg`, `svg`, `gif`).
   - `builtin.single_author` tier 1: `author_count` max 1, `unless` `file_name` `Dockerfile`, `vercel.json`, `netlify.toml`, `fly.toml`, `Procfile`, `app.yaml`.
   - `builtin.team_ci` tier 2: `dir_has_files` `.github/workflows` and `author_count` min 2 (also a second rule with `file_name` `.gitlab-ci.yml`).
   - `builtin.payments_auth` tier 3: `dependency` npm `stripe`, `@stripe/stripe-js`, `ccxt`, `next-auth`, `passport`; pip `stripe`, `ccxt`; cargo `async-stripe`.
   - `builtin.protocol_core` tier 4: `file_extension` `tla`; `dependency` cargo `openraft`, `raft`.
   No rule matched → tier 2 with no evidence. Several matched → the highest tier; every matching rule contributes evidence (sorted by tier descending, then rule id; truncated at 32 with `evidence_truncated`). A rule's `unless` matching cancels that rule only.
3. `collect_facts`: walk with `std::fs::read_dir` and `symlink_metadata` only; never follow a symlink or junction (`FILE_ATTRIBUTE_REPARSE_POINT` entries are skipped, like P3-9's scan); every directory goes through `scope.check` (P4-1) before it is read; skip `skip_dirs` at any depth; stop at `MAX_LISTED_FILES` or `MAX_DEPTH` → `listing_truncated = true`. Manifests: listed files named `package.json`, `Cargo.toml`, `requirements.txt` or `requirements-*.txt`, at most `MAX_MANIFESTS`, each read only when ≤ `MAX_MANIFEST_BYTES` (larger → skipped, `listing_truncated`). npm: JSON keys of `dependencies`, `devDependencies`, `peerDependencies`, `optionalDependencies`. Cargo: a line scanner, not a TOML parser (no new crate): keys at the start of a line inside a section whose header ends in `dependencies]` (`[dependencies]`, `[dev-dependencies]`, `[build-dependencies]`, `[workspace.dependencies]`, `[target.'…'.dependencies]`), plus headers `[dependencies.<name>]`. pip: the name before the first of ``[<>=!~;@ `` on lines that are not empty, comments or `-` options; lowercased, `_` → `-`. `author_count` is passed in (P2-10b computes it with Git); the module contains no `std::process` use.
4. `read_declaration`: if `trust` is not `TrustStatus::Trusted` → `(NotReadUntrusted, None)` without opening the file. Otherwise `scope.check` the path; missing → `Absent`; a symlink, junction or non-file → `Invalid`; size > 16 KiB → `TooLarge` (no `sha256`); read, `sha256_bytes`, parse with `deny_unknown_fields`, `schema_version == 1`, `reason` 1..=500 chars after trim → `Valid` with `tier`; anything else → `Invalid` with `sha256`.
5. `combine`: `suggested = max(detector, declared)` when `Valid`, else `detector`; `conflict = Valid && declared < detector`; a `Valid` declaration adds evidence `{ rule_id: "declaration", signal: declaration, tier, path: ".agentdock/policy.json" }`; `Invalid` / `TooLarge` add the same entry without changing the tier.
6. `tighten`: `match (decision, tier >= Tier3, class)`: `Approve` with class `GitPush`, `PrWrite` or `ExternalWrite` and tier ≥ 3 → `AskUser`; everything else unchanged.

### P2-10b

1. Write the §6 tests.
2. `ProjectTierService::assess`: load the project (`UnknownProject` for missing or removed); `author_count` through P5-1's `Git` wrapper (its `safe_config` already disables hooks and fsmonitor): `git log -n 500 --format=%aE HEAD`, distinct lowercased values, any failure → `None`; `TrustGate::status(project_root, None)`; `collect_facts` + `detect` + `read_declaration` + `combine` inside `spawn_blocking` with a 10 s timeout (timeout → the facts collected so far, `listing_truncated`). Evidence `path` and `detail` and the declaration `reason` go through the redactor (P2-7) and are truncated to their limits. `digest` = `sha256_bytes` of the canonical JSON of `basis` (`agentdock_core::canonical`). `preview` does the same for an unregistered path after P2-9b's canonicalization (`current = Tier2`).
3. `set_tier`: re-run `assess`; `digest != shown_digest` → `AssessmentChanged`; `tier == current` → `Unchanged`; `tier < current && !confirm_lower` → `LowerNotConfirmed`; append `project.policy_tier_changed { from: current, to, basis }` with actor `user` in one transaction that re-reads the current tier. No other code path appends this event; P2-10b adds no orchestrator call to `set_tier`.
4. `ProjectService::register` gains `tier: Option<ConfirmedTier>`: when given, `preview` the canonical path, the same digest and lowering checks (lowering relative to 2), and write `policy_tier` + `tier_basis`.
5. Enforcement: `approvals.rs` line 948 becomes `tighten(decide(class, verdict, &policy.load().file), class, tier)` with `tier = store.policy_tier_for_task(&task_id)` read in the same blocking section (if that function has no store handle, read it in its caller and pass it in); `guarded.rs` line 581 the same inside its existing blocking closure, with `operation_class(kind)`. A tier read error is treated as `Tier4` (fail closed: the request waits for the user) and logged.
6. Commands: `project_tier_preview(path)`, `project_tier_assess(project_id)`, `project_tier_set(project_id, tier, shown_digest, confirm_lower)`; `project_register` gains the optional `policy_tier`, `shown_digest`, `confirm_lower`. IPC codes: `unknown_project`, `assessment_changed`, `lower_not_confirmed`, `tier_unchanged`, `bad_tier`, `trust_failed`, `store_failed`.
7. UI (all repository-derived text as text nodes; no keyboard shortcut confirms): `PolicyTierDialog` shows current and suggested tier, the evidence list (path, rule message in the UI language), "listing truncated" when set, the declaration state ("not read: trust this workspace first" for `not_read_untrusted`, the reason for `valid`), and on `conflict` a highlighted block "The repository's declaration asks for tier N, looser than the detector's M. It is not applied." Radio 0–4 preselects `suggested` when it is stricter than `current`, else `current`, never a looser value. Choosing a lower tier than `current` opens a second confirmation (en + zh-TW: "Lowering the tier lets policy rules approve more without asking you.") before sending `confirm_lower: true`. `assessment_changed` reloads the assessment. `PolicyTierBadge`: number and short name; tier 4 adds "Distributed / protocol core: get a design review before merging". `AddProjectForm`: after the path is entered, "Next" calls `project_tier_preview` and shows the dialog inline; "Add project" sends the chosen tier. `ProjectList`: badge + "Change tier". `TaskSidebar`: on mount and when the selected project changes, `project_tier_assess`; `upgrade_suggested` → a `TierUpgradeNotice` above the "Needs you" tasks ("Project X looks like tier N (was M). Review") that opens the dialog; nothing is written until the user confirms there. `CreateTaskForm`: re-assesses the selected project; shows the tier 4 review hint and, when `upgrade_suggested`, the same notice (it does not block creating the task).

## 6. Tests to write first

P2-10a — `crates/agentdock-policy/tests/tier_detect.rs` and `tier_declaration.rs`, plus unit tests in `tier.rs`:

| Test | Expected |
| --- | --- |
| `detector_never_executes_repo_files` | a temp repo with `package.json` `"postinstall"`/`"prepare"` scripts, `build.rs`, `Makefile`, `setup.py` and `.git/hooks/post-checkout`, each of which would create `marker.txt` → after `collect_facts` + `detect`, no `marker.txt` exists anywhere |
| `tier_module_spawns_no_process` | the sources of `tier.rs`, `tier/detect.rs`, `tier/declaration.rs` (`include_str!`) contain no `std::process`, `Command::new` or `tokio::process` |
| `listing_stops_at_max_files` | 20 001 files → `files.len() == MAX_LISTED_FILES`, `listing_truncated` |
| `depth_limit` | a file at depth 13 is not listed; `listing_truncated` |
| `manifest_over_limit_skipped` | a 1 MiB + 1 `package.json` with `stripe` → no dependency evidence, `listing_truncated` |
| `symlink_not_followed` | a symlink (Unix) / junction (Windows) to a folder containing `x.tla` → no tier 4 |
| `strictest_rule_wins_all_evidence_listed` | `mkdocs.yml` + `stripe` + `spec.tla` → tier 4; evidence holds all three rule ids, tier-descending |
| `no_rule_matched_suggests_2` | an empty repo with one `.rs` file and `author_count = None` → tier 2, no evidence |
| `unless_cancels_rule` | one author + `Dockerfile` → `builtin.single_author` does not match |
| `cargo_line_scanner` | `[dependencies]` `openraft = "0.9"`, `[dependencies.raft]`, a `raft` key under `[package]` (ignored) → exactly two matches |
| `rule_table_valid_and_versioned` | `builtin_tier_rules()` parses; ids unique; every message has non-empty `en_us` and `zh_tw`; `rules_version` = `builtin-1` |
| `untrusted_declaration_not_read` | valid `.agentdock/policy.json` with tier 4, trust `NeedsConfirmation` → `NotReadUntrusted`, `sha256` None |
| `declaration_states` | absent / valid / unknown field / `schema_version` 2 / 16 KiB + 1 / symlink → `Absent` / `Valid` / `Invalid` / `Invalid` / `TooLarge` / `Invalid` |
| `looser_declaration_flags_conflict` | detector 3, declaration 0 → suggested 3, `conflict` true |
| `stricter_declaration_raises_suggestion` | detector 1, declaration 3 → suggested 3, `conflict` false |
| `tighten_never_loosens` | for every `PolicyClass` × every `PolicyTier` × {`Approve`, `Deny`, `AskUser`}: the result equals the input or is `AskUser`; tiers 0–2 return the input; `Deny` and `AskUser` are never changed |
| `tighten_tier3_asks_for_push_pr_external` | tier 3 and 4: `Approve` for `GitPush`, `PrWrite`, `ExternalWrite` → `AskUser`; for `WorkspaceEdit` → unchanged |

P2-10b — `crates/agentdock-orchestrator/tests/project_tier.rs`:

| Test | Expected |
| --- | --- |
| `set_tier_writes_user_event_with_basis` | event actor `user`, `from`/`to`, `basis.rules_version == "builtin-1"`, declaration `sha256` equals the file's digest |
| `lower_requires_confirm` | 3 → 1 without `confirm_lower` → `LowerNotConfirmed`, no event; with it → event |
| `assessment_changed_rejected` | add `stripe` to `package.json` between `assess` and `set_tier` → `AssessmentChanged` |
| `upgrade_suggested_never_applies_itself` | current 2, detector 3 → `upgrade_suggested`; no event appended by `assess`, tier still 2 |
| `declaration_looser_not_applied` | current 3, trusted workspace, declaration 0 → `conflict`, no event, tier still 3 |
| `untrusted_workspace_ignores_declaration` | not trusted, declaration 4 → `not_read_untrusted`, suggested = detector tier |
| `tier3_allow_rule_asks_user` | a user Allow rule for `pr_write`; project tier 2 → the ACP request is approved by policy; tier 3 → pending for the user |
| `guarded_tier3_asks` | same through `execute_guarded` for `pr_create` |
| `tier_read_error_fails_closed` | `policy_tier_for_task` fails → treated as tier 4 (pending for the user) |
| `register_with_tier_records_basis` | `project.registered` carries `policy_tier` and `tier_basis`; tier 1 needs `confirm_lower` |

`src-tauri`: `project_tier_view_matches_fixture`, `tier_error_codes_match_fixture`; `command_registration.rs` gains three names. `PolicyTierDialog.test.tsx`: evidence paths render as text (`<img>` in a file name stays text); a looser value is never preselected; lowering shows the second confirmation before `invoke('project_tier_set', …)` with `confirm_lower: true`; `conflict` shows both tiers; no keyboard confirm.


## 7. Acceptance commands and expected results

```bash
cargo test -p agentdock-policy --test tier_detect --test tier_declaration   # P2-10a: pass
cargo test -p agentdock-policy                                    # tighten unit tests pass
cargo test -p agentdock-orchestrator --test project_tier          # P2-10b: pass
cargo test -p agentdock-orchestrator                              # existing approval and guarded tests unchanged (tier 2 default)
cargo test -p agentdock-desktop --test command_registration       # P2-10b: three new commands registered
cargo clippy --workspace --all-targets -- -D warnings
npm run typecheck && npm test
```

Windows-only (CI): `symlink_not_followed` uses a junction in `rust-windows`; `detector_never_executes_repo_files` runs on both OSes.

## 8. Spec references and porting sources

- [docs/architecture/project-policy-file.md](../architecture/project-policy-file.md): tiers, declaration format and JSON Schema, alternatives, `AGENTS.md` snippet.
- P2-9 §4 (`PolicyTier`, `TierBasis`, `project.policy_tier_changed`, `Store::policy_tier_for_task`).
- Rule-table and limits pattern: P3-9's `crates/agentdock-policy/src/trust/builtin_rules.json` and `trust/scan.rs` (`MAX_FILE_BYTES`, `MAX_DIR_FILES`, `MAX_DIR_DEPTH`). Decision point: `crates/agentdock-policy/src/rules.rs` 108–137 (`decide`, `requires_user`). Call sites: `crates/agentdock-orchestrator/src/approvals.rs` 948, `crates/agentdock-orchestrator/src/guarded.rs` 581.
- README open question 13 (ADR-0003 Q7: which classes policy may approve today). No porting source.

## 9. Dependencies

None new. The declaration and the rule table are JSON (`serde_json`, already in `agentdock-policy`); Cargo manifests are scanned line by line, so no TOML crate is added (`toml` is in `Cargo.lock` only through build tools; using it directly would go through CONVENTIONS §0 rule 2 (b) or an audit). Hashes use `agentdock_core::sha256_bytes`.

## 10. Model tier

P2-10a: strong model implements and reviews (untrusted-input reader, limits, the monotonic `tighten`). P2-10b: standard model implements, strong model reviews (the two `decide` call sites, the digest check, the lowering confirmation).

## 11. Common mistakes and pitfalls

- Applying a suggestion or a declaration without a user confirmation, or preselecting a looser tier.
- Letting a tier loosen anything: `tighten` only maps `Approve` → `AskUser`; tiers 0–2 must equal today's behaviour exactly.
- Reading the declaration before trust, from a task worktree, or through a symlink; showing its `reason` as HTML.
- Running anything from the repository to learn about it (`npm ls`, `cargo metadata`, `pip`, build scripts). `cargo metadata` resolves the workspace and may use the network, so it is not used either.
- Following junctions or symlinks while listing; unbounded walks of `node_modules`.
- Calling `set_tier` from orchestrator code (only the user command may append the event).
- Forgetting one of the two `decide` call sites, or adding a new `decide` call without `tighten`.

## 12. Reviewer checklist

- [ ] Is `tighten` monotonic (never `Approve` from `AskUser` / `Deny`), identity for tiers 0–2, and called at both `decide` sites, with a read error counted as tier 4?
- [ ] Does the detector stay inside its limits, follow no link, spawn no process, and read the declaration only for a trusted root?
- [ ] Is the rule table data (versioned JSON with en-US and zh-TW text), and does the event record its version?
- [ ] Does the event record the suggested tier, evidence and declaration hash the user saw (digest check), and is it appended only from the user command?
- [ ] Does the UI never preselect a looser tier, ask twice before lowering, and show a looser declaration as a conflict instead of applying it?
