# P2-10: Project policy tier (a: read-only detector, declaration file and `tighten`; b: confirmation, enforcement wiring and UI)

> **繁中摘要**：擁有者 2026-12-08 要求「專案 policy 分級」，並補充「最好要抽象化到未來各個專案都有辦法被輕鬆辨識分級」。等級 0 個人網站／筆記、1 個人工具、2 團隊產品（預設）、3 碰錢／權限／個資、4 分散式／協定核心。事件與投影在 P2-9a（`project.policy_tier_changed` 只能由 user 寫入；舊資料視為 2）；本包負責三層來源與執行點：(a) **自動辨識器**：只列檔名、只讀 manifest 與依賴宣告，**不執行 repo 內任何東西**（alpha 不跑 `git log`，作者數訊號延到 V1），檔案數／目錄項目數／深度／大小／時間都有上限、每層排序讓結果固定，規則是 app 內建、有版本號的 JSON 規則表（訊號類型、對應等級、zh-TW 與 en-US 說明），多條規則同時符合取最嚴格、證據全列；(b) **repo 宣告檔** `.agentdock/policy.json`（`schema_version`、`tier`、`reason`；格式與替代方案見 [docs/architecture/project-policy-file.md](../architecture/project-policy-file.md)），視為不受信任的輸入，P3-9 workspace trust 確認後才讀；(c) **使用者確認**：生效等級只來自 user 事件，事件記下建議等級、證據、規則表版本與宣告檔 hash。合併規則保守：建議等級取兩者較嚴格者；宣告檔較寬鬆時不生效、UI 顯示衝突與證據；變嚴格只作預選值。專案開啟或建 task 前會重跑辨識器，建議更嚴格時在「需要你」提示升級，**不自動升級、也不自動降級**；降低等級要再確認一次；移除後重新登錄同一路徑，先前的等級當作目前等級，選更低一樣要再確認。執行點在 Rust 後端：`tighten` 包在既有 `decide` 之後，等級 3、4 時 policy 規則不能再自動核准 `git_push`／`pr_write`／`external_write`（改問使用者），**永遠不會讓核准變寬鬆**；所有等級都維持 P7-2a 推送不變式；「等級 0 直接 push 預設分支」排到 V1。**P2-10a**：`agentdock-policy::tier`（純函式庫）。**P2-10b**：orchestrator `ProjectTierService`、兩個 `decide` 呼叫點的接線、三個 Tauri 指令、確認對話框、徽章、升級提示。第 3 輪 review 補充：`only_docs` 在列表為空或被截斷時不成立（否則讀不到內容的 repo 會被建議成等級 0）；單一目錄有大量項目時，邊讀邊計數並每 1 000 筆檢查 deadline；manifest 與宣告檔在開檔前後各做一次 canonical 路徑檢查，擋下中間目錄被換成 symlink／junction 的情況（換回去的短暫空窗列為殘餘風險，與 P4-1 的 TOCTOU 限制相同）；`ProjectTierService::with_budget` 讓測試可以注入評估時間；前端的宣告檔狀態與訊號種類改用 `contract.ts` 的鏡像列舉。P2-10b 的變更等級入口是 P8-5a 在 Settings → Projects 掛上的 `ProjectList`。兩個子包預設各拆兩個 PR。模型等級：a 強模型實作＋審查；b 一般模型實作＋強模型審查。

Issues: #51 | Gate (#51): G7 (host policy: a tier only makes approvals stricter) | Model tier: **a: St; b: S/R**

Line numbers refer to main `30ea8a1` (2026-12-08) unless a line names another commit.

Two PRs:

- **P2-10a**: `crates/agentdock-policy/src/tier*` — the versioned rule table, the bounded read-only listing and manifest reader, the declaration reader (only for a trusted root), `combine` and `tighten`. Pure library, no IPC, no process.
- **P2-10b**: `ProjectTierService` (preview, assess, set), `tighten` at the two `decide` call sites, the tier choice at registration, three Tauri commands, `PolicyTierDialog`, `PolicyTierBadge`, `TierUpgradeNotice`.

This packet is separate from P2-9 because the lint's rule 9 does not accept a sub-packet of the same packet file as the creator of a file (`prerequisite_closure` excludes the packet's own id), so a packet that modifies files P2-9b creates must be another packet file that names P2-9b in its §2. P2-10a also needs prerequisites outside P2-9's scope (P3-9, P4-3a).

Size (CONVENTIONS §0 rule 5): both sub-packets are about 450 changed lines, so each is **two PRs by default**, merged in order: P2-10a PR 1 (rule table, `collect_facts`, `detect`, their tests; ~250) and PR 2 (declaration reader, `combine`, `tighten`, their tests; ~200); P2-10b PR 1 (service, enforcement wiring, commands, fixture; ~260) and PR 2 (contract mirrors, `projectTier.ts`, UI; ~200).

## 1. Goal and non-goals

Goals:

- **Three sources, the user decides.** (a) The detector proposes a tier with evidence (which file, which signal, which rule). (b) The declaration file proposes a tier and a reason. (c) Only a user command appends `project.policy_tier_changed` (P2-9a; the store rejects any other actor), recording the suggested tier, the detector tier, the evidence (≤ 32), the rule-table version and the declaration's state and SHA-256 that the user saw.
- **Conservative merge.** Suggested tier = the stricter of detector and a valid declaration. A declaration looser than the detector is never applied or preselected; the dialog shows both tiers and the evidence. A stricter suggestion is only preselected; it is written when the user confirms. Lowering the tier needs a second confirmation in the UI and `confirm_lower` in the backend.
- **Extensible detector.** Rules are data (`builtin_tier_rules.json`, `version` 2): each has an id, a tier, `when` / `unless` signals (file name, file extension, directory with files, docs-only repository, dependency name per ecosystem) and en-US + zh-TW text. Adding a rule is a JSON change plus a test; adding a signal type or ecosystem is a code change.
- **Bounded and inert.** Only `read_dir`, `symlink_metadata` and no-follow opens of named manifests and the declaration; at most 20 000 files, 50 000 visited entries (files and directories), depth 12, 64 manifests of ≤ 1 MiB, declaration ≤ 16 KiB, and a deadline (10 s from P2-10b) checked before every `read_dir`; entries of each directory are counted while they are read (the limits and the deadline apply inside a single large directory too) and sorted by name before use, so a limit cuts the same files every time except in the one directory where the cap was hit; no symlink or junction followed; every directory through P4-1's scope check. Nothing from the repository is executed, built or installed, and no Git command runs.
- **No author-count signal in alpha (review round 2 B6).** The P5-1 wrapper refuses `git log` (`crates/agentdock-integrations/src/git.rs` module docs lines 50–56 and `COMMANDS` from line 2435; a test asserts `log` is `UnsupportedSubcommand`), and widening its allow-list would widen the wrapper's safety guarantee. So the proposed rules "one author and no deploy files → 1" and "CI and several authors → 2" are not in the alpha table; a CI workflow alone is evidence for tier 2 (the default anyway). Tier 1 has no detector rule in alpha: the user picks it (with the lowering confirmation) or a declaration proposes it. V1: a read-only `log` shape in the wrapper (only `-n <N> --format=%aE --no-mailmap HEAD`) with its own security tests, then the author signal.
- **Re-registration keeps the tier.** `preview` and `register` look up `Store::last_removed_tier(path)` (P2-9a); a removed project's tier above 2 becomes `current` for the new registration, so choosing a lower tier needs the lowering confirmation; the dialog says "Previously tier N".
- **Re-assessment.** On opening a project in the sidebar and in the create-task form; a stricter suggestion shows `TierUpgradeNotice` above the "Needs you" tasks; nothing is written until the user confirms; a looser suggestion produces no notice.
- **Enforcement in Rust.** `tighten(decide(..), class, tier)` at both `decide` call sites (`approvals.rs` 948, `guarded.rs` 581). Tier 3–4: a policy `Approve` for `git_push`, `pr_write` or `external_write` becomes `AskUser`. `Deny` and `AskUser` never change; tiers 0–2 change nothing; a tier read error counts as tier 4. Allowed target branches are P7-2a's for every tier. A user Allow rule for `command` still auto-approves at tier 3–4 in alpha (README open question 39). *Note 2026-12-17: superseded for tier 4 by P4-7 Q2 (協調者代決，待擁有者確認): at tier 4 `command` also asks; tier 3 is unchanged. Implemented by P4-7 PR 1 (PR #235); the text above is kept as it was merged.* The tier only affects approval requests that reach AgentDock and operations AgentDock runs itself; it does not change the agent runtime's own permission settings (ADR-0002 APR-11).
- **Portability.** The declaration format and an `AGENTS.md` snippet are in [docs/architecture/project-policy-file.md](../architecture/project-policy-file.md) (added with this packet), so other repositories and tools can adopt it.

Non-goals: tier 0 pushing to the default branch and per-tier target branches (V1: a new guarded operation kind in `execute_guarded`, contract enum changes and tests; README "Not yet covered"); any tier loosening an approval; a user-editable rule file and more ecosystems (Go, `pyproject.toml`, Maven); reading the declaration from a task worktree; adding the declaration to P3-9's trust rules (README open question 37); a reference from the owner's global CLAUDE.md (owner's decision, outside this repository).

## 2. Prerequisites and parallel work

- P2-10a prerequisites: P2-9a (`PolicyTier`, `TierBasis` and the other tier types in `agentdock-core`), P3-9 (trust scan limits and `WorkspaceScope` use as in `trust/scan.rs`; P2-10b adds `TrustGate::main_checkout_trusted`), P4-3a (`PolicyDecision`, `decide`).
- P2-10b prerequisites: P2-9b (`ProjectService`, `ProjectView`, `AddProjectForm`, `ProjectList`), P2-10a, P7-2a (so that tier tightening and P7-2a's push invariant are tested together on the same `execute_guarded` path; P7-2 §3 does not list `guarded.rs`, so this is about the tested path, not a file conflict), P8-5a (`TaskSidebar`, `CreateTaskForm`, and the Settings → Projects section where `ProjectList` and its "Change tier" button are mounted; [ui-mount-map.md](ui-mount-map.md)).
- Parallel: P2-10a with P5-5, P6-4 (wave 9); P2-10b with P8-5b, P8-6b, P9-3 (wave 14; adjacent-line conflicts in `messages.ts` only).
- Dependants: P9-2b (the walkthrough records the suggested tier and its evidence).
- Overlap with open PRs: #149 (P4-4 follow-up) edits `crates/agentdock-orchestrator/src/approvals.rs`, so the line numbers of the `decide` call sites move; P2-10b starts after #149 is merged and re-runs the ripple search below.

## 3. Files

P2-10a new:

- `crates/agentdock-policy/src/tier.rs` (module root: `pub mod detect; pub mod declaration;`, `tighten`, `combine`), `crates/agentdock-policy/src/tier/detect.rs`, `crates/agentdock-policy/src/tier/declaration.rs`, `crates/agentdock-policy/src/tier/builtin_tier_rules.json` (`include_str!`, `"version": 2`)
- `crates/agentdock-policy/tests/tier_detect.rs`, `crates/agentdock-policy/tests/tier_declaration.rs`

P2-10a modified: `crates/agentdock-policy/src/lib.rs` (`pub mod tier;`), `crates/agentdock-policy/Cargo.toml` (`libc` for Unix only, §9), `Cargo.lock` (no new package).

P2-10b new:

- `crates/agentdock-orchestrator/src/project_tier.rs` (`ProjectTierService`, `TierAssessment`, `TierError`), `crates/agentdock-orchestrator/tests/project_tier.rs`
- `src-tauri/src/commands/project_tier.rs` (`project_tier_preview`, `project_tier_assess`, `project_tier_set`; `TierAssessmentView`), `src-tauri/tests/fixtures/ipc/project_tier_view.json`
- `src/ipc/projectTier.ts`, `src/components/PolicyTierBadge.tsx`, `src/components/PolicyTierDialog.tsx`, `src/components/PolicyTierDialog.test.tsx`, `src/components/TierUpgradeNotice.tsx`

P2-10b modified: `crates/agentdock-orchestrator/src/approvals.rs` (line 948: `tighten` after `decide`), `crates/agentdock-orchestrator/src/guarded.rs` (line 581, same), `crates/agentdock-orchestrator/src/lib.rs` (`pub mod project_tier;`), `crates/agentdock-orchestrator/src/projects.rs` (created by P2-9b; `register` takes an optional confirmed tier), `src-tauri/src/commands/projects.rs` (created by P2-9b; `project_register` gains `policy_tier`, `shown_digest`, `confirm_lower`), `src-tauri/tests/fixtures/ipc/project_view.json` (created by P2-9b; new error codes), `src/ipc/projects.ts` (created by P2-9b), `src/components/AddProjectForm.tsx` and `src/components/ProjectList.tsx` (created by P2-9b), `src/components/TaskSidebar.tsx` and `src/components/CreateTaskForm.tsx` (created by P8-5a), the mount tests `src/components/ProjectList.test.tsx` and `src/components/AddProjectForm.test.tsx` (created by P2-9b), `src/components/TaskSidebar.test.tsx` and `src/components/CreateTaskForm.test.tsx` (created by P8-5a), `crates/agentdock-orchestrator/src/trust_gate.rs` (on main; adds a method to P3-9's `TrustGate`: `main_checkout_trusted`, §4), `src-tauri/src/state.rs`, `src-tauri/src/bootstrap.rs`, `src/ipc/contract.ts` and `src/ipc/contract.test.ts` (on main; `DECLARATION_STATUSES` → `/$defs/DeclarationState/properties/status` and `TIER_SIGNAL_KINDS` → `/$defs/TierEvidence/properties/signal`, the `$defs` P2-9a adds; CONVENTIONS §0 rule 10 (a)), the command registration files of rule 8 (`src-tauri/src/commands.rs`, `src-tauri/src/lib.rs`, `src-tauri/build.rs`, `src-tauri/capabilities/default.json` with `allow-project-tier-preview`, `allow-project-tier-assess`, `allow-project-tier-set`, `src-tauri/tests/command_registration.rs`), `src/i18n/messages.ts`.
- Ripple (CONVENTIONS §0 rule 6): `rg -n "decide\(" crates/agentdock-orchestrator/src` (known at `30ea8a1`: `approvals.rs` 948 and `guarded.rs` 581; every hit outside tests gets `tighten`); `rg -n "ProjectError::|PROJECT_ERROR_CODES|TIER_ERROR_CODES|error_codes" crates src-tauri src` (the new IPC codes of `project_register` and the tier commands reach the frontend; `npm run typecheck` is part of the acceptance).

Crate deps used: agentdock-policy: agentdock-core, serde, serde_json, dunce, +libc, dev:tempfile, dev:nix; agentdock-orchestrator: agentdock-core, agentdock-integrations, agentdock-policy, agentdock-store, serde_json, thiserror, tokio; src-tauri: agentdock-orchestrator, agentdock-core, agentdock-policy, serde, tauri

## 4. Public types and signatures

```rust
// crates/agentdock-policy/src/tier.rs (P2-10a)
pub use agentdock_core::payload::project::{PolicyTier, TierBasis, TierEvidence, TierSignalKind, DeclarationState, DeclarationStatus}; // re-export of P2-9a types
pub fn tighten(decision: crate::PolicyDecision, class: crate::PolicyClass, tier: PolicyTier) -> crate::PolicyDecision;
pub fn combine(detection: &detect::Detection, declaration: &DeclarationState) -> TierSuggestion;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TierSuggestion { pub basis: TierBasis, pub conflict: bool /* declaration Valid and looser than the detector */ }

// crates/agentdock-policy/src/tier/detect.rs (P2-10a)
pub const MAX_LISTED_FILES: usize = 20_000; pub const MAX_VISITED_ENTRIES: usize = 50_000; pub const MAX_DEPTH: usize = 12; pub const MAX_MANIFESTS: usize = 64;
pub const MAX_MANIFEST_BYTES: u64 = 1024 * 1024; pub const MAX_EVIDENCE: usize = 32;
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)] #[serde(deny_unknown_fields)]
pub struct TierRules { pub version: u32, pub skip_dirs: Vec<String>, pub rules: Vec<TierRule> }
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)] #[serde(deny_unknown_fields)]
pub struct TierRule { pub id: String, pub tier: PolicyTier, pub when: Vec<TierSignal>, #[serde(default)] pub unless: Vec<TierSignal>, pub message: LocalizedText }
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)] #[serde(tag = "signal", rename_all = "snake_case", deny_unknown_fields)]
pub enum TierSignal { FileName { paths: Vec<String> }, FileExtension { ext: String }, DirHasFiles { dir: String }, OnlyDocs { extensions: Vec<String> },
    Dependency { ecosystem: Ecosystem, names: Vec<String> } }   // no author count in alpha (§1)
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)] #[serde(rename_all = "snake_case")]
pub enum Ecosystem { Npm, Cargo, Pip }
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)] #[serde(deny_unknown_fields)]
pub struct LocalizedText { pub en_us: String, pub zh_tw: String }
pub fn builtin_tier_rules() -> TierRules;           // parses the embedded JSON; a test asserts it is valid
pub fn rules_version(rules: &TierRules) -> String;  // "builtin-<version>"
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoFacts { pub files: Vec<String> /* repo-relative, '/' */, pub listing_truncated: bool,
    pub dependencies: Vec<(Ecosystem, String /* manifest path */, String /* normalized name */)>, pub stopped_by_deadline: bool }
/// Stops at the first limit or when `deadline` has passed (checked before every `read_dir` and manifest read); sorted walk.
pub fn collect_facts(scope: &crate::path_scope::WorkspaceScope, root: &std::path::Path, rules: &TierRules, deadline: std::time::Instant) -> RepoFacts;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection { pub tier: PolicyTier, pub evidence: Vec<TierEvidence>, pub evidence_truncated: bool, pub listing_truncated: bool, pub rules_version: String }
pub fn detect(facts: &RepoFacts, rules: &TierRules) -> Detection;   // pure

// crates/agentdock-policy/src/tier/declaration.rs (P2-10a)
pub const DECLARATION_PATH: &str = ".agentdock/policy.json"; pub const MAX_DECLARATION_BYTES: u64 = 16 * 1024;
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)] #[serde(deny_unknown_fields)]
pub struct Declaration { pub schema_version: u32 /* == 1 */, pub tier: PolicyTier, pub reason: String /* 1..=500 chars */ }
/// `main_checkout_trusted`: P2-10b passes `TrustGate::main_checkout_trusted(root)` (the declaration is read from the main checkout only).
pub fn read_declaration(scope: &crate::path_scope::WorkspaceScope, root: &std::path::Path, main_checkout_trusted: bool) -> (DeclarationState, Option<Declaration>);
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
// crates/agentdock-orchestrator/src/trust_gate.rs — adds a method to P3-9's TrustGate (P2-10b, review round 4 B2):
// true iff the project's record exists, its rules_version equals the current one, the scan of the main checkout alone
// (`scan(root, None)`) has no entry with a problem, and the record's entries filtered to `ScanRoot::MainCheckout`
// equal that scan's (root, rel_path, digest) set. Worktree entries of the record are ignored, never written.
//   impl TrustGate { pub fn main_checkout_trusted(&self, project_root: &Path) -> Result<bool, TrustError>; }
pub struct ProjectTierService { /* Arc<Store>, Arc<TrustGate>, TierRules, shown: Mutex<shown-assessment cache> */ }
pub const SHOWN_CACHE_ENTRIES: usize = 16; pub const SHOWN_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(600);
pub const ASSESS_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);
impl ProjectTierService {
    pub fn new(store: std::sync::Arc<agentdock_store::Store>, trust: std::sync::Arc<crate::trust_gate::TrustGate>) -> Self;   // budget = ASSESS_BUDGET
    /// Same as `new` with another assessment budget (tests use `Duration::ZERO` to get a deadline-truncated listing).
    pub fn with_budget(store: std::sync::Arc<agentdock_store::Store>, trust: std::sync::Arc<crate::trust_gate::TrustGate>, budget: std::time::Duration) -> Self;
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
import { DECLARATION_STATUSES, TIER_SIGNAL_KINDS } from './contract';   // mirrors of P2-9a's $defs (contract.test.ts checks them)
export type DeclarationStatus = typeof DECLARATION_STATUSES[number];   // mirror of P2-9a's enum (contract.test.ts)
export type TierSignalKind = typeof TIER_SIGNAL_KINDS[number];         // mirror of P2-9a's enum (contract.test.ts)
export interface TierAssessmentView { current: number; suggested: number; detector: number; conflict: boolean; upgrade_suggested: boolean;
  rules_version: string; evidence: { rule_id: string; signal: TierSignalKind; tier: number; path?: string; detail?: string }[];
  evidence_truncated: boolean; listing_truncated: boolean; declaration: { status: DeclarationStatus; tier?: number; sha256?: string };
  declaration_reason: string | null; digest: string }
export const TIER_ERROR_CODES = [/* exactly project_tier_view.json `error_codes` */] as const;
// src/components/PolicyTierBadge.tsx — tier from ProjectView.policy_tier (P2-9b)
export function PolicyTierBadge(props: { tier: number }): JSX.Element;
// src/components/PolicyTierDialog.tsx — assessment from project_tier_assess (registered project) or project_tier_preview
// (AddProjectForm); onConfirm → project_tier_set (registered) or AddProjectForm's register call with the tier (preview);
// an `assessment_changed` error from onConfirm makes the dialog re-assess
export function PolicyTierDialog(props: { assessment: TierAssessmentView; onConfirm: (tier: number, confirmLower: boolean) => Promise<void>;
  onClose: () => void }): JSX.Element;
// src/components/TierUpgradeNotice.tsx — rendered only when assessment.upgrade_suggested; onReview opens PolicyTierDialog
export function TierUpgradeNotice(props: { projectName: string; assessment: TierAssessmentView; onReview: () => void }): JSX.Element;
```

## 5. Implementation steps

### P2-10a

1. Write the §6 tests.
2. `builtin_tier_rules.json` (version 2). `skip_dirs`: `.git`, `node_modules`, `target`, `vendor`, `dist`, `build`, `.venv`. Rules (each with en-US and zh-TW `message`):
   - `builtin.static_site` tier 0: `file_name` `hugo.toml`, `hugo.yaml`, `_config.yml`, `mkdocs.yml`, **`unless`** any `file_name` `package.json`, `Cargo.toml`, `go.mod`, `pyproject.toml`, `requirements.txt`, `pom.xml`, `build.gradle` or any `file_extension` `rs`, `py`, `ts`, `tsx`, `js`, `go`, `java`, `cs`, `c`, `cpp` (a code repository with documentation built by MkDocs or Jekyll is not a static site; review round 4); `builtin.docs_only` tier 0: `only_docs` (every listed file has one of the signal's `extensions`: `md`, `rst`, `txt`, `adoc`, `png`, `jpg`, `svg`, `gif`; a manifest the detector reads and a `.txt` named like a requirements or constraints file never counts as documentation), **`unless`** `file_name` `CMakeLists.txt`, `constraints.txt` (rules table version 2, P2-10a PR 3). `only_docs` is **false** when `files` is empty or `listing_truncated` is true (an empty, unreadable or cut-off listing is not evidence of a docs-only repository; review round 2).
   - `builtin.ci` tier 2: `dir_has_files` `.github/workflows`; `builtin.ci_gitlab` tier 2: `file_name` `.gitlab-ci.yml` (evidence only: 2 is the default).
   - No tier-1 rule in alpha (§1, "No author-count signal").
   - `builtin.payments_auth` tier 3: `dependency` npm `stripe`, `@stripe/stripe-js`, `ccxt`, `next-auth`, `passport`; pip `stripe`, `ccxt`; cargo `async-stripe`.
   - `builtin.protocol_core` tier 4: `file_extension` `tla`; `dependency` cargo `openraft`, `raft`.
   No rule matched → tier 2 with no evidence. Several matched → the highest tier; every matching rule contributes evidence (sorted by tier descending, then rule id; truncated at 32 with `evidence_truncated`). A rule's `unless` matching cancels that rule only.
3. `collect_facts`: depth-first walk with `std::fs::read_dir` and `symlink_metadata` only; while the iterator of one directory is read, every entry counts toward `MAX_VISITED_ENTRIES` immediately and the deadline is checked every 1 000 entries, so one directory with millions of entries cannot exceed the limits; when a limit or the deadline is hit inside a directory, reading stops there (`listing_truncated`; that directory's partial entries keep the order the OS returned them, which does not matter because `set_tier` never re-runs the detector); otherwise the directory's entries are sorted by file name (byte order of the UTF-8 / lossy name) and then processed, so truncation by a count limit at a directory boundary is deterministic; never follow a symlink or junction (`FILE_ATTRIBUTE_REPARSE_POINT` entries are skipped, like P3-9's scan); every directory goes through `scope.check` (P4-1) before it is read; skip `skip_dirs` at any depth; every entry seen (file or directory, skipped or not) counts toward `MAX_VISITED_ENTRIES`; stop at `MAX_LISTED_FILES`, `MAX_VISITED_ENTRIES` or `MAX_DEPTH` → `listing_truncated = true`; before every `read_dir` and every manifest read compare `Instant::now()` with `deadline`, and when it has passed stop and return what was collected with `listing_truncated = true` and `stopped_by_deadline = true` (no thread keeps running after the function returns). Manifests: listed files named `package.json`, `Cargo.toml`, `requirements.txt` or `requirements-*.txt`, at most `MAX_MANIFESTS`, each opened without following links (Windows: `OpenOptionsExt::custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)`, the constant `0x0020_0000`; Unix: `O_NOFOLLOW` from `libc`), then `metadata()` on the open handle must say a regular file of ≤ `MAX_MANIFEST_BYTES` (else skipped, `listing_truncated`), then read at most that many bytes + 1. **Intermediate directories**: the no-follow open protects only the last path component; a directory higher up could be swapped for a link or junction between the walk and the open. So right before the open the path is canonicalized (`dunce::canonicalize`) and must still be under the canonical root, and after the read it is canonicalized again and must give the same path (on Unix additionally `(dev, ino)` of the open handle must equal those of the canonical path's metadata); a mismatch skips the manifest. A swap and swap-back between those checks is the residual window, the same TOCTOU limit P4-1 documents (README "Not yet covered"); Windows has no stable std API to read the handle's final path, and adding `windows-sys` for `GetFinalPathNameByHandleW` is not done in alpha. npm: JSON keys of `dependencies`, `devDependencies`, `peerDependencies`, `optionalDependencies`. Cargo: a line scanner, not a TOML parser (no new crate): keys at the start of a line inside a section whose header ends in `dependencies]` (`[dependencies]`, `[dev-dependencies]`, `[build-dependencies]`, `[workspace.dependencies]`, `[target.'…'.dependencies]`), plus headers `[dependencies.<name>]`. pip: the name before the first of ``[<>=!~;@ `` on lines that are not empty, comments or `-` options; lowercased, `_` → `-`. The module contains no `std::process` use and runs no Git command.
4. `read_declaration`: if `main_checkout_trusted` is false → `(NotReadUntrusted, None)` without opening the file. Otherwise `scope.check` the path; missing → `Absent`; open without following links and with the same before/after canonical-path check as the manifests in step 3 (so a symlink swapped in at the last component cannot redirect the read, Windows opens the reparse point itself, Unix fails with `ELOOP`; a swapped intermediate directory is caught by the path check except in the residual window of step 3), then `metadata()` on the handle: a reparse point, symlink or non-file → `Invalid`; size > 16 KiB → `TooLarge` (no `sha256`); read at most 16 KiB + 1 from the handle; read, `sha256_bytes`, parse with `deny_unknown_fields`, `schema_version == 1`, `reason` 1..=500 chars after trim (the published JSON Schema states the same with `"pattern": "\\S"`) → `Valid` with `tier`; anything else → `Invalid` with `sha256`.
5. `combine`: `suggested = max(detector, declared)` when `Valid`, else `detector`; `conflict = Valid && declared < detector`; a `Valid` declaration adds evidence `{ rule_id: "declaration", signal: declaration, tier, path: ".agentdock/policy.json" }`; `Invalid` / `TooLarge` add the same entry without changing the tier.
6. `tighten`: `match (decision, tier >= Tier3, class)`: `Approve` with class `GitPush`, `PrWrite` or `ExternalWrite` and tier ≥ 3 → `AskUser`; everything else unchanged. *Note 2026-12-17: P4-7 Q2 (協調者代決，待擁有者確認) adds `Approve` with class `Command` and tier 4 → `AskUser` (P4-7 PR 1, PR #235); the step above is kept as it was merged.*

### P2-10b

1. Write the §6 tests.
2. `ProjectTierService::assess`: load the project (`UnknownProject` for missing or removed); `TrustGate::main_checkout_trusted(project_root)` (review round 4 B2: **not** `status(project_root, None)`, which compares a main-checkout-only scan with a record that a task launch confirmed together with its worktree — `confirm(root, Some(worktree))` stores `ScanRoot::Worktree` entries — so it would never be `Trusted` for a repository with a tracked `AGENTS.md` / `CLAUDE.md` / `.claude/*`); `collect_facts` (with `deadline = now + budget`, `ASSESS_BUDGET` unless built with `with_budget`, so the blocking call ends by itself) + `detect` + `read_declaration` + `combine` inside one `spawn_blocking` (no `tokio::time::timeout` around it: a timeout cannot stop a blocking thread or return its partial result). When `stopped_by_deadline`, the dialog says "The repository is large; only part of it was checked." (en + zh-TW). Evidence `path` and `detail` and the declaration `reason` go through the redactor (P2-7) and are truncated to their limits. `digest` = `sha256_bytes` of the canonical JSON of `basis` (`agentdock_core::canonical`). The assessment is put in the shown cache (key `(project or canonical path, digest)`, at most `SHOWN_CACHE_ENTRIES`, oldest evicted, entries older than `SHOWN_CACHE_TTL` ignored). `preview` does the same for an unregistered path after P2-9b's canonicalization, with `current = last_removed_tier(path)` when that is above `Tier2`, else `Tier2`.
3. `set_tier`: look up `shown_digest` in the shown cache (missing or expired → `AssessmentChanged`, the UI re-assesses); re-read only the declaration (same `main_checkout_trusted` + `read_declaration`, cheap and bounded) and compare its state and `sha256` with the cached basis (different → `AssessmentChanged`). The detector is **not** re-run, so a deadline-truncated listing cannot make the digest differ between the assessment and the confirmation; a repository change after the dialog was shown is picked up by the next re-assessment as an upgrade notice. Re-read the current tier from the store; `tier == current` → `Unchanged`; `tier < current && !confirm_lower` → `LowerNotConfirmed`; append `project.policy_tier_changed { from: current, to, basis }` (the cached basis the user saw) with actor `user` in one transaction that re-reads the current tier. No other code path appends this event; P2-10b adds no orchestrator call to `set_tier`.
4. `ProjectService::register` gains `tier: Option<ConfirmedTier>`: when given, the same cache, declaration and lowering checks against the previewed basis (lowering relative to `last_removed_tier(path)` when above 2, else 2), and write `policy_tier` + `tier_basis`. Without `tier`, a path whose `last_removed_tier` is above 2 is registered with that tier and the previous basis is not reused: `policy_tier` = that tier and `tier_basis` = a fresh `preview` basis, so remove + register never lowers a tier silently. *As implemented (P2-10b PR 1):* the choice is the field `RegisterProject.tier`, `register` returns `TierError`, and `ProjectService::new` takes the `ProjectTierService`; when the trust file cannot be read, this basis is made without the declaration instead of refusing the registration.
5. Enforcement: `approvals.rs` line 948 becomes `tighten(decide(class, verdict, &policy.load().file), class, tier)` with `tier = store.policy_tier_for_task(&task_id)` read in the same blocking section (if that function has no store handle, read it in its caller and pass it in); `guarded.rs` line 581 the same inside its existing blocking closure, with `operation_class(kind)`. A tier read error is treated as `Tier4` (fail closed: the request waits for the user) and logged.
6. Commands: `project_tier_preview(path)`, `project_tier_assess(project_id)`, `project_tier_set(project_id, tier, shown_digest, confirm_lower)`; `project_register` gains the optional `policy_tier`, `shown_digest`, `confirm_lower`. IPC codes: `unknown_project`, `assessment_changed`, `lower_not_confirmed`, `tier_unchanged`, `bad_tier`, `trust_failed`, `store_failed`. *As implemented (P2-10b PR 2):* the tier commands also return `not_found` (the folder is gone or unreadable), and `declaration_reason` is omitted, not `null`, when there is none (CONVENTIONS §3).
7. UI (all repository-derived text as text nodes; no keyboard shortcut confirms): `PolicyTierDialog` shows current and suggested tier, the evidence list (path, rule message in the UI language), "listing truncated" when set, the declaration state ("not read: trust this workspace first" for `not_read_untrusted`, the reason for `valid`), and on `conflict` a highlighted block "The repository's declaration asks for tier N, looser than the detector's M. It is not applied." Radio 0–4 preselects `suggested` when it is stricter than `current`, else `current`, never a looser value. Choosing a lower tier than `current` opens a second confirmation (en + zh-TW: "Lowering the tier lets policy rules approve more without asking you.") before sending `confirm_lower: true`. `assessment_changed` reloads the assessment. `PolicyTierBadge`: number and short name; tier 4 adds "Distributed / protocol core: get a design review before merging" (shown on the badge and in `CreateTaskForm`; the PR panel does not show it in alpha). `AddProjectForm`: after the path is entered, "Next" calls `project_tier_preview` and shows the dialog inline; "Add project" sends the chosen tier. `ProjectList`: badge + "Change tier". The project switcher of P8-5a's `TaskSidebar`: a `PolicyTierBadge` next to each project name. `TaskSidebar`: on mount and when the selected project changes, `project_tier_assess`; `upgrade_suggested` → a `TierUpgradeNotice` above the "Needs you" tasks ("Project X looks like tier N (was M). Review") that opens the dialog; nothing is written until the user confirms there. `CreateTaskForm`: re-assesses the selected project; shows the tier 4 review hint and, when `upgrade_suggested`, the same notice (it does not block creating the task). *As implemented (P2-10b PR 3):* the evidence, declaration and radio list are `PolicyTierChoice`, which `AddProjectForm` shows inline as its second step; `PolicyTierDialog` wraps it for a registered project and calls `project_tier_assess` itself when it opens (props `projectId`, `projectName`, `onChanged`, `onClose`), so "Review" never sends an expired digest. Lowering from tier 3 or below says that approvals do not change in this version, because they do not: no Allow rule approves `git_push`, `pr_write` or `external_write` at any tier (P4-7 Q1), so only leaving tier 4 lets a rule approve more (`command`). A declaration that is `invalid` or `too_large` is shown in the declaration line only, not in the evidence list.

## 6. Tests to write first

P2-10a — `crates/agentdock-policy/tests/tier_detect.rs` and `tier_declaration.rs`, plus unit tests in `tier.rs`:

| Test | Expected |
| --- | --- |
| `detector_never_executes_repo_files` | a temp repo with `package.json` `"postinstall"`/`"prepare"` scripts, `build.rs`, `Makefile`, `setup.py` and `.git/hooks/post-checkout`, each of which would create `marker.txt` → after `collect_facts` + `detect`, no `marker.txt` exists anywhere |
| `tier_module_spawns_no_process` | the sources of `tier.rs`, `tier/detect.rs`, `tier/declaration.rs` (`include_str!`) contain no `std::process`, `Command::new` or `tokio::process` |
| `listing_stops_at_max_files` | 20 001 files → `files.len() == MAX_LISTED_FILES`, `listing_truncated`; two runs return the same file list (sorted walk) |
| `many_empty_dirs_bounded` | 60 000 empty directories **all in one directory** (the root) → returns after `MAX_VISITED_ENTRIES` entries, `listing_truncated`, no file listed beyond the limit; the same with the 60 000 entries spread over 300 directories |
| `only_docs_false_when_empty_or_truncated` | an empty repository → no `builtin.docs_only` evidence, tier 2; only `.md` files but a listing cut by `MAX_LISTED_FILES` (or by a passed deadline) → no `builtin.docs_only` evidence; only `.md` files, not truncated → tier 0 |
| `manifest_behind_swapped_dir_skipped` (Unix, and Windows with a junction) | the walk lists `a/package.json`; before the read a test hook replaces directory `a` with a link to a folder outside the root containing a `package.json` with `stripe` → the manifest is skipped, no `builtin.payments_auth` evidence |
| `deadline_returns_partial_truncated` | `deadline` already in the past → returns immediately with no `read_dir` beyond the root check, `listing_truncated` and `stopped_by_deadline` |
| `depth_limit` | a file at depth 13 is not listed; `listing_truncated` |
| `manifest_over_limit_skipped` | a 1 MiB + 1 `package.json` with `stripe` → no dependency evidence, `listing_truncated` |
| `symlink_not_followed` | a symlink (Unix) / junction (Windows) to a folder containing `x.tla` → no tier 4 |
| `strictest_rule_wins_all_evidence_listed` | `mkdocs.yml` + `stripe` + `spec.tla` → tier 4; evidence holds all three rule ids, tier-descending |
| `no_rule_matched_suggests_2` | an empty repo with one `.rs` file → tier 2, no evidence |
| `static_site_with_manifest_not_tier0` | `mkdocs.yml` and `package.json` (or a `.rs` file) at the root → `builtin.static_site` does not match, tier 2; `mkdocs.yml` with only `.md` files → tier 0 (review round 4) |
| `unless_cancels_rule` | a test rule table with `when: file_name mkdocs.yml`, `unless: file_name Dockerfile` and both files present → the rule does not match |
| `cargo_line_scanner` | `[dependencies]` `openraft = "0.9"`, `[dependencies.raft]`, a `raft` key under `[package]` (ignored) → exactly two matches |
| `rule_table_valid_and_versioned` | `builtin_tier_rules()` parses; ids unique; every message has non-empty `en_us` and `zh_tw`; `rules_version` = `builtin-2` |
| `untrusted_declaration_not_read` | valid `.agentdock/policy.json` with tier 4, `main_checkout_trusted = false` → `NotReadUntrusted`, `sha256` None |
| `declaration_states` | absent / valid / unknown field / `schema_version` 2 / 16 KiB + 1 / symlink → `Absent` / `Valid` / `Invalid` / `Invalid` / `TooLarge` / `Invalid` |
| `declaration_open_does_not_follow_link` | the declaration path is a symlink (Unix) / junction-backed reparse point (Windows) to a valid tier-0 file outside the root → `Invalid`, no `tier`, the target's content never read |
| `looser_declaration_flags_conflict` | detector 3, declaration 0 → suggested 3, `conflict` true |
| `stricter_declaration_raises_suggestion` | detector 1, declaration 3 → suggested 3, `conflict` false |
| `tighten_never_loosens` | for every `PolicyClass` × every `PolicyTier` × {`Approve`, `Deny`, `AskUser`}: the result equals the input or is `AskUser`; tiers 0–2 return the input; `Deny` and `AskUser` are never changed |
| `tighten_tier3_asks_for_push_pr_external` | tier 3 and 4: `Approve` for `GitPush`, `PrWrite`, `ExternalWrite` → `AskUser`; for `WorkspaceEdit` → unchanged |

P2-10b — `crates/agentdock-orchestrator/tests/project_tier.rs`:

| Test | Expected |
| --- | --- |
| `set_tier_writes_user_event_with_basis` | event actor `user`, `from`/`to`, `basis.rules_version == "builtin-2"`, declaration `sha256` equals the file's digest |
| `lower_requires_confirm` | 3 → 1 without `confirm_lower` → `LowerNotConfirmed`, no event; with it → event |
| `assessment_changed_rejected` | an unknown or expired digest (cache cleared) → `AssessmentChanged`; the declaration's content changed between `assess` and `set_tier` → `AssessmentChanged` |
| `truncated_assessment_can_be_confirmed` | service built with `ProjectTierService::with_budget(.., Duration::ZERO)` → the assessment is truncated; `set_tier` with its digest succeeds and the event's basis has `listing_truncated: true` |
| `reregister_keeps_lowering_confirmation` | register at tier 3, remove, `preview` the same path → `current == Tier3`; register at tier 2 without `confirm_lower` → `LowerNotConfirmed`; register without a tier → `policy_tier == 3` |
| `upgrade_suggested_never_applies_itself` | current 2, detector 3 → `upgrade_suggested`; no event appended by `assess`, tier still 2 |
| `declaration_looser_not_applied` | current 3, trust confirmed with `confirm(root, Some(worktree), ..)` as a task launch does, declaration 0 → `conflict`, no event, tier still 3 |
| `untrusted_workspace_ignores_declaration` | not trusted, declaration 4 → `not_read_untrusted`, suggested = detector tier |
| `declaration_read_after_launch_time_trust` | repository with a tracked `AGENTS.md` and a tier-3 declaration, a task worktree of it; trust confirmed with `confirm(root, Some(worktree), digest)` → `assess` gives declaration `valid` and `suggested == 3`; then the main checkout's `AGENTS.md` is edited → `not_read_untrusted`; editing only the worktree's copy does not change the result (review round 4 B2) |
| `tier3_allow_rule_asks_user` | a user Allow rule for `pr_write`; project tier 2 → the ACP request is approved by policy; tier 3 → pending for the user |
| `guarded_tier3_asks` | same through `execute_guarded` for `pr_create` |
| `tier_read_error_fails_closed` | `policy_tier_for_task` fails → treated as tier 4 (pending for the user) |
| `register_with_tier_records_basis` | `project.registered` carries `policy_tier` and `tier_basis`; tier 1 needs `confirm_lower` |

`src-tauri`: `project_tier_view_matches_fixture`, `tier_error_codes_match_fixture`; `command_registration.rs` gains three names. `src/ipc/contract.test.ts`: `DECLARATION_STATUSES` and `TIER_SIGNAL_KINDS` equal their schema nodes. Mount tests (review round 4; [ui-mount-map.md](ui-mount-map.md)): `ProjectList.test.tsx` — "Change tier" opens `PolicyTierDialog` for that project; `AddProjectForm.test.tsx` — "Next" calls `project_tier_preview` with the entered path and shows the dialog inline; `TaskSidebar.test.tsx` — `project_tier_assess` returning `upgrade_suggested` shows `TierUpgradeNotice` above "Needs you" and "Review" opens the dialog, each project in the switcher has a badge; `CreateTaskForm.test.tsx` — a tier-4 project shows the design-review hint. `PolicyTierDialog.test.tsx`: the declaration text is a `Record<DeclarationStatus, string>` (a missing status fails typecheck); evidence paths render as text (`<img>` in a file name stays text); a looser value is never preselected; lowering shows the second confirmation before `invoke('project_tier_set', …)` with `confirm_lower: true`; `conflict` shows both tiers; no keyboard confirm.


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
- Rule-table and limits pattern: P3-9's `crates/agentdock-policy/src/trust/builtin_rules.json` and `trust/scan.rs` (`MAX_FILE_BYTES`, `MAX_DIR_FILES`, `MAX_DIR_DEPTH`). Decision point: `crates/agentdock-policy/src/rules.rs` 80–82 (`requires_user`) and 112–137 (`decide`). Git wrapper surface: `crates/agentdock-integrations/src/git.rs` 50–56 and `COMMANDS` from 2435. Call sites: `crates/agentdock-orchestrator/src/approvals.rs` 948, `crates/agentdock-orchestrator/src/guarded.rs` 581.
- README open question 13 (ADR-0003 Q7: which classes policy may approve today). No porting source.

## 9. Dependencies

None new. The declaration and the rule table are JSON (`serde_json`, already in `agentdock-policy`); Cargo manifests are scanned line by line, so no TOML crate is added (`toml` is in `Cargo.lock` only through build tools; using it directly would go through CONVENTIONS §0 rule 2 (b) or an audit). Hashes use `agentdock_core::sha256_bytes`. `O_NOFOLLOW` on Unix comes from `libc` (already in `Cargo.lock` through `tokio` and others; added to `agentdock-policy`'s `Cargo.toml` under `[target.'cfg(unix)'.dependencies]` under CONVENTIONS §0 rule 2 (b) only if the PR's `Cargo.lock` diff adds no package; otherwise stop and report). Windows needs no crate: the flag is a constant passed to `custom_flags`.

## 10. Model tier

P2-10a: strong model implements and reviews (untrusted-input reader, limits, the monotonic `tighten`). P2-10b: standard model implements, strong model reviews (the two `decide` call sites, the digest check, the lowering confirmation).

## 11. Common mistakes and pitfalls

- Applying a suggestion or a declaration without a user confirmation, or preselecting a looser tier.
- Letting a tier loosen anything: `tighten` only maps `Approve` → `AskUser`; tiers 0–2 must equal today's behaviour exactly.
- Reading the declaration before trust, from a task worktree, or through a symlink; showing its `reason` as HTML.
- Deciding trust with `TrustGate::status(root, None)`: the record of a launch-time confirmation contains worktree entries, so that comparison is never `Trusted` for a repository with a tracked `AGENTS.md` or `CLAUDE.md`; use `main_checkout_trusted` (review round 4 B2), and build test trust with `confirm(root, Some(worktree), ..)`, not `confirm(root, None, ..)`.
- Treating an empty or truncated listing as "only docs" (it would suggest tier 0 for a repository the detector could not read).
- Collecting a whole directory before counting it: a directory with millions of entries would ignore `MAX_VISITED_ENTRIES` and the deadline.
- Believing the no-follow open protects the whole path: it covers the last component only; the canonical-path check covers intermediate directories except for a short swap window (§5 step 3).
- Running anything from the repository to learn about it (`npm ls`, `cargo metadata`, `pip`, build scripts). `cargo metadata` resolves the workspace and may use the network, so it is not used either.
- Following junctions or symlinks while listing, or opening a manifest / the declaration with a follow-link open after a metadata check (race); unbounded walks of `node_modules` or of many empty directories.
- Wrapping the blocking walk in `tokio::time::timeout` instead of passing a deadline (the thread keeps running and the partial result is lost).
- Re-running the detector in `set_tier` (a truncated or changed listing makes the digest differ forever).
- Adding `git log` (or any Git command) to the detector without a wrapper shape and its security tests.
- Calling `set_tier` from orchestrator code (only the user command may append the event).
- Forgetting one of the two `decide` call sites, or adding a new `decide` call without `tighten`.
- *Added 2026-12-17 (P2-10b to-do):* once `project_tier_set` can write a tier, a tier raised between the tier read and the approval record must not be missed: re-read the tier inside the transaction that records the decision, or re-read it and `tighten` again just before recording. Until then nothing writes a tier and every project reads as tier 2. *Done in P2-10b PR 1:* `ApprovalService::resolve_locked` re-reads the tier inside the transaction that records a policy approval and tightens again; both `decide` call sites record through it, and an approval the new tier does not allow stays pending for the user.

## 12. Reviewer checklist

- [ ] Is `tighten` monotonic (never `Approve` from `AskUser` / `Deny`), identity for tiers 0–2, and called at both `decide` sites, with a read error counted as tier 4?
- [ ] Does the detector stay inside its limits, follow no link, spawn no process, and read the declaration only when `main_checkout_trusted` is true, including after a trust confirmed at task launch (with a worktree)?
- [ ] Do the mount tests show every tier component where ui-mount-map.md says (Change tier, Next, upgrade notice, switcher badge, tier-4 hint)?
- [ ] Is the rule table data (versioned JSON with en-US and zh-TW text), and does the event record its version?
- [ ] Does the event record the suggested tier, evidence and declaration hash the user saw (digest check), and is it appended only from the user command?
- [ ] Does the UI never preselect a looser tier, ask twice before lowering, and show a looser declaration as a conflict instead of applying it?
