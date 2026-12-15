# P2-9: Project registry (a: `project.*` contract, including the user-only policy tier event, and projection; b: `ProjectService`, IPC and the add-project form)

> **繁中摘要**：擁有者 2026-12-08 決定：專案登錄改由事件產生（不再讓 `projects` 表永遠是空的），並加入「專案 policy 分級」（0 個人網站／筆記、1 個人工具、2 團隊產品〔預設〕、3 碰錢／權限／個資、4 分散式／協定核心）。本包只負責**事件與投影**；分級的辨識器、宣告檔、合併規則、核准收緊與 UI 在 [P2-10](P2-10-project-policy-tier.md)。**P2-9a** 是契約包（比照 P2-8／PR #108）：新增 `project.registered`（payload：`name`、`local_path`、選填 `remote_origin`、`environment_id`、選填 `default_branch`、選填初始 `policy_tier` 與 `tier_basis`）、`project.removed`（空 payload）與 `project.policy_tier_changed`（`from`、`to`、`basis`：當時的建議等級、證據摘要、規則表版本、宣告檔狀態與 SHA-256）三種事件，actor 只能是 `user`，**store 的 projector 會拒絕非 user 寫入**；**實際生效的等級只來自這些 user 事件，沒有等級（含舊資料）一律視為 2**；envelope 新增 `project.*` 專用路由（必須有 `project_id`、不得有 `task_id`／`session_id`）；migration 讓 `projects` 多 `removed_at` 與 `policy_tier` 兩欄，並對未移除專案的 `local_path` 建部分唯一索引；validator 加 V1–V8 與 mutation、新增 fixture 15；`rebuild_projections` 要一併清空 `projects`（不然重建時撞主鍵、App 開不起來），fixture 比對也要涵蓋 `projects`；actor 檢查放在 `lifecycle::before`，比照 `task.policy_updated`。**P2-9b**：orchestrator 的 `ProjectService`（用 P5-1 的 Git 確認是 repo 根目錄並取 canonical path、remote URL 去掉帳密、`default_branch` 用 wrapper 已允許的 `rev-parse --abbrev-ref refs/remotes/origin/HEAD` 取得（`symbolic-ref` 只允許讀 `HEAD`）、`environment_id` 固定 `local`、還有未結束的 task 時拒絕移除）、Tauri 指令 `projects_list`／`project_register`／`project_remove`、`src/ipc/projects.ts`、`AddProjectForm` 與 `ProjectList`（等級先以純文字顯示；資料夾選擇器需要 `tauri-plugin-dialog`，未經 audit，列為開放問題）。這是 P6-4、P8-5、P9-3 與 P2-10 的前置。擁有者 2026-12-10 核心版決定：`ProjectList` 每一列顯示 `project_id` 並附「複製」按鈕，因為核心版在 P6-4 之前要手寫 `checks.json`，需要正確的 id。模型等級：a 強模型實作＋強模型審查；b 一般模型實作＋強模型審查。

Issues: #7, #51 | Gate (#51): G1 (a usable install), G3 (project state survives restart), G7 (the user-only tier event that P2-10 enforces) | Model tier: **a: St; b: S/R**

Line numbers refer to main `30ea8a1` (2026-12-08) unless a line names another commit.

Size (CONVENTIONS §0 rule 5): P2-9a is about 450 changed lines without the generated fixture (schema ~120, validator and mutations ~150, core ~80, store ~100). So it is **two PRs by default**: P2-9a1 (schema, validator, mutations, fixture 15, core payloads and envelope; ~270) and P2-9a2 (migration, projector, `recovery.rs`, `projects.rs`; ~180), merged in that order. P2-9b is about 350. P2-9b does not mount `ProjectList` or `AddProjectForm` in `App.tsx`; P8-5a does (sidebar "+" and Settings → Projects), see [ui-mount-map.md](ui-mount-map.md).

**P2-9a is a contract packet.** CONVENTIONS §0 rule 4 ("do not edit ADRs or contracts") does not apply to it: like PR #108 and P2-8 it edits `docs/contracts/` and the "Enforcement boundary" section that ADR-0003 mirrors (the validator requires both copies to be identical). It changes nothing else in ADR-0003.

**P2-9b's V3 retry rule is a contract change.** CONVENTIONS §0 rule 4 does not apply to it either (decided by the coordinator, 2026-12-10, review round 1 of #180): `failed` has one exit, the T47 retry, and no cancel, so `project.removed` (which accepts `failed` tasks) can only be backed by refusing that retry in the store. The change is limited to that rule: the store check, the `validate_fixtures.py` rule and its mutation `retry_in_removed_project`, `events.md`, and the contracts README and ADR-0003 Enforcement boundary row and counts.

Two PRs:

- **P2-9a**: contract (schema, validator rules and mutations, fixture 15, `events.md`), core payloads and envelope routing, store migration and projector, including the tier columns and the user-only tier event.
- **P2-9b**: `ProjectService`, three Tauri commands, the TS wrappers and the add-project form (no tier choice: a project registered here has no `policy_tier`, which reads as 2; P2-10b adds the choice). It shipped as two PRs: b1 (#180: the service, the commands, `src/ipc/projects.ts` and the fixture) and b2 (`AddProjectForm`, `ProjectList`, `messages.ts`, and the remote-recording follow-ups of #180's review rounds 3 and 4).

The tier's sources, merge rule, enforcement and UI are [P2-10](P2-10-project-policy-tier.md) (two more PRs). They are a separate packet so that P2-10b, which edits P2-9b's files, can name P2-9b as a §2 prerequisite (CONVENTIONS §0 rule 9).

## 1. Goal and non-goals

Goals:

- **Event-sourced projects** (owner decision 2026-12-08). Today `crates/agentdock-store/src/projector/mod.rs` line 13 says "`projects` has no event and stays empty", while `src-tauri/src/commands/trust.rs` line 103 and `src-tauri/src/commands/changes.rs` line 147 already read `projects.local_path`. After this packet the table is filled only by events, so a rebuild from the log gives the same list.
- **`project.registered`** (actor `user` only): payload `{ name, local_path, remote_origin?, environment_id, default_branch?, policy_tier?, tier_basis? }` (`policy_tier` and `tier_basis` both or neither; absent = tier 2).
- **`project.removed`** (actor `user` only): empty payload. It hides the project from lists and new tasks; it deletes nothing on disk, keeps the project's events and tasks, and is not reversible in alpha.
- **`project.policy_tier_changed`** (actor `user` only; the store's projector rejects every other actor): `{ from, to, basis }`, `from != to`, `from` equals the current tier. `basis` (`TierBasis`) records what the user saw: suggested tier, detector tier, rule-table version, evidence (≤ 32 entries), whether the listing was truncated, and the declaration file's state and SHA-256. **The effective tier is only ever the latest of these user events (or 2).**
- **Envelope routing for `project.*`**: `project_id` required, `task_id` and `session_id` forbidden (schema lines 1354–1361 and `EventEnvelope::validate`, `crates/agentdock-core/src/event.rs` 148–189, today require a `task_id` for every non-system event).
- **Who uses the tier**: P2-10 (detector, declaration file, confirmation dialog, `tighten` after `decide`). P2-9 only stores and projects it; nothing in P2-9 changes an approval.

Non-goals: everything about how a tier is suggested, confirmed or enforced (P2-10); a folder picker (needs `tauri-plugin-dialog`, **needs audit**; README open question 29); renaming or un-removing a project; remote-only projects; per-project settings other than `checks.json` (P6-4) and the tier; any change to how tasks pick their repository (P8-3a already takes `project_id`).

## 2. Prerequisites and parallel work

- P2-9a prerequisites: P2-8c (the contract sub-PRs are sequential; P2-9a edits the same schema, validator and generator after them), P2-5 (projector and fixture conformance tests).
- P2-9b prerequisites: P2-9a, P3-7 (`AppState`, command bodies `*_in`), P5-1 (`Git` wrapper).
- Parallel: P1-4, P3-11, P5-5. P2-9a must not run at the same time as another contract packet.
- Overlap with open PRs: #147 (P6-2) edits the command registration files (`src-tauri/src/commands.rs`, `src-tauri/src/lib.rs`, `src-tauri/build.rs`, `src-tauri/capabilities/default.json`, `src-tauri/tests/command_registration.rs`), `src-tauri/src/state.rs`, `src-tauri/src/bootstrap.rs` and `src/i18n/messages.ts`, and adds a reader of `projects` (R4); P2-9b starts after #147 is merged and rebases on it. #152 (P7-2a) also edits `crates/agentdock-orchestrator/src/lib.rs` (module declarations): adjacent-line conflicts only, the later of the two rebases (review round 4).
- Dependants: P6-4 (project picker), P8-5a (create task), P9-3 (onboarding), P2-10 (policy tier), P9-2b (walkthrough).

## 3. Files

P2-9a new:

- `crates/agentdock-store/src/migrations/000N_project_registry.sql` (`0006` at `30ea8a1`; the next free number when it merges): `ALTER TABLE projects ADD COLUMN removed_at TEXT;`, `ALTER TABLE projects ADD COLUMN policy_tier INTEGER CHECK (policy_tier BETWEEN 0 AND 4);` (NULL reads as 2) and `CREATE UNIQUE INDEX projects_live_path ON projects(local_path) WHERE removed_at IS NULL;`
- `docs/contracts/fixtures/15-project-registry.jsonl` and `15-project-registry.expected.json` (generated: register two projects, one with `policy_tier` 1; raise the first to 3; create and complete one task in it; remove the second)
- `crates/agentdock-store/tests/project_registry.rs`
- `crates/agentdock-core/src/payload/project.rs` (`ProjectRegisteredPayload`, `ProjectPolicyTierChangedPayload`, `PolicyTier`, `TierBasis`, `TierEvidence`, `TierSignalKind`, `DeclarationState`, `DeclarationStatus`)
- `crates/agentdock-store/src/projects.rs` (`ProjectRow`, `Store::projects`, `Store::project`, `Store::policy_tier_for_task`)

P2-9a modified:

- `docs/contracts/schema/agentdock.schema.json`: `EventType` (line 694) gains `project.registered`, `project.removed`, `project.policy_tier_changed`; new `$defs` `PolicyTier` (integer 0..=4), `TierEvidence`, `DeclarationState`, `TierBasis`, `ProjectRegisteredPayload`, `ProjectPolicyTierChangedPayload`; `$defs/Project` (521–533) gains optional `removed_at` and `policy_tier`; the envelope `allOf` (1354–1361) gains the `project.*` branch and the non-system branch excludes `project.*`; the payload `allOf` (from line 1363) maps the three types.
- `docs/contracts/validate_fixtures.py` (rules V1–V8 of §5 and one mutation each, `MUTATIONS` line 3021), `docs/contracts/generate_fixtures.py` (fixture 15), `docs/contracts/events.md`, `docs/contracts/README.md` (count line 32 and the Enforcement boundary section) and `docs/decisions/0003-task-session-event-contracts.md` (the mirrored section and the counts on lines 24 and 156 only).
- `crates/agentdock-store/src/recovery.rs` (review round 2 B4: `rebuild_projections` lines 278–282 gain `DELETE FROM projects;` after `DELETE FROM tasks;`, and the doc comment's table list at line 268 names `projects`; without it the replayed `project.registered` hits the primary key, the rebuild is rejected and opening a store with stale projections fails), `crates/agentdock-store/tests/contract_fixtures.rs` (`dump_projections`, lines 252–262, gains `("projects", "project_id")` so the rebuild comparison covers the table; the fixture counts of R5), `crates/agentdock-store/src/projector/lifecycle.rs` (`before`, line 401 pattern: three arms `ensure(actor(ev) == ActorKind::User, …)` for the `project.*` events).
- `crates/agentdock-core/src/event.rs` (routing branch, `EnvelopeError::ProjectRouting`), `crates/agentdock-core/src/enums.rs` (`KnownEventType`, three variants), `crates/agentdock-core/src/payload/mod.rs` (`pub mod project;`, `EventBody` arms), `crates/agentdock-store/src/lib.rs` (`MIGRATIONS`, lines 100–123; `mod projects;` and the `ProjectRow` re-export), `crates/agentdock-store/src/projector/apply.rs` (three arms), `crates/agentdock-store/src/projector/mod.rs` (line 13 comment).
- Ripple (search-driven, CONVENTIONS §0 rule 6; re-run on the current main over `crates`, `src-tauri` and every workspace member before implementing and before opening the PR; line numbers at `30ea8a1`, orientation only):
  - R1 event-type count → `rg -n "KnownEventType|ALL\.len\(\)|== 37|37 event|37 known" crates src-tauri` (known: `crates/agentdock-core/src/enums.rs` 583 and 589 assert 37 → 40; `crates/agentdock-core/tests/fixtures_payload.rs` 33, a comment).
  - R2 envelope routing → `rg -n "EnvelopeError::|MissingRouting|SystemRouting|MissingSession" crates src-tauri` (every exhaustive `match` gets the new variant).
  - R3 projector arms → `rg -n "EventBody::" crates/agentdock-store/src/projector/apply.rs` (the new bodies get their own arms).
  - R4 readers of `projects` → `rg -n "FROM projects|INTO projects|projects \(" crates src-tauri` (known: `src-tauri/src/commands/trust.rs` 103 and `src-tauri/src/commands/changes.rs` 147 add `AND removed_at IS NULL`; after #147 (P6-2) is merged also its `commands/checks.rs` under `src-tauri/src/` (`SELECT local_path FROM projects WHERE project_id = ?1`), same change; the `rg` finds it only if #147 merged first; test helpers that insert rows directly keep working because both new columns are nullable).
  - R5 fixture and mutation counts → `rg -n "14 fixtures|14 streams|fixtures_match|155 negative|negative mutations|fixtures\.len\(\), 14|all_14_fixtures" docs crates src-tauri` (known: contracts README 32, ADR-0003 24 and 156, `crates/agentdock-store/tests/contract_fixtures.rs` 13, 15 and 287, `crates/agentdock-store/tests/attention_fixtures.rs` 60 and 62; the test names `all_14_fixtures_*` are renamed).
  - R6 migration version → `rg -n "MIGRATIONS\[|user_version|supported, " crates src-tauri`.
  - R7 schema enum mirrors → `rg -n "EVENT_TYPES|event_types" src src-tauri` (none on `30ea8a1`).

P2-9b new:

- `crates/agentdock-orchestrator/src/projects.rs` (`ProjectService`), `crates/agentdock-orchestrator/tests/project_service.rs`
- `src-tauri/src/commands/projects.rs` (`projects_list`, `project_register`, `project_remove`; `ProjectView`), `src-tauri/tests/fixtures/ipc/project_view.json` (`{ "view": <one ProjectView>, "error_codes": [<every ProjectError IPC code>] }`; Rust tests `project_view_matches_fixture` and `project_error_codes_match_fixture`, exhaustive `match`; CONVENTIONS §0 rule 10 (a))
- `src/ipc/projects.ts`, `src/ipc/projects.test.ts` (the TS half of CONVENTIONS §0 rule 10 (a): `PROJECT_ERROR_CODES` equals the fixture's `error_codes`, `isProjectView` accepts the fixture view), `src/components/AddProjectForm.tsx`, `src/components/AddProjectForm.test.tsx`, `src/components/ProjectList.tsx`, `src/components/ProjectList.test.tsx`

P2-9b modified: `crates/agentdock-orchestrator/src/lib.rs` (`pub mod projects;`), `crates/agentdock-core/src/payload/project.rs` (`pub fn recordable_remote`, an allow-list of remote shapes safe to record; review rounds 1-3 of #180), the V3 retry rule (review round 1 of #180: `project.removed` accepts `failed` tasks and `failed` → `queued` is the only way out of `failed`, so a removed project refuses it): `crates/agentdock-store/src/projector/lifecycle.rs` (`task_transition`), `crates/agentdock-store/tests/project_registry.rs`, `docs/contracts/validate_fixtures.py` (`task_state_changed`, mutation `retry_in_removed_project`), `docs/contracts/events.md`, `docs/contracts/README.md` and `docs/decisions/0003-task-session-event-contracts.md` (count and the mirrored Enforcement boundary row), `src-tauri/src/state.rs` (`Ready` gains `project_registry: Arc<ProjectService>`), `src-tauri/src/bootstrap.rs`, the registration of the three commands (CONVENTIONS §0 rule 8): `src-tauri/src/commands.rs`, `src-tauri/src/lib.rs`, `src-tauri/build.rs`, `src-tauri/capabilities/default.json` (`allow-projects-list`, `allow-project-register`, `allow-project-remove`), `src-tauri/tests/command_registration.rs`; `src/i18n/messages.ts`.

Crate deps used: agentdock-core: serde, serde_json; agentdock-store: agentdock-core, rusqlite, serde_json; agentdock-orchestrator: agentdock-core, agentdock-integrations, agentdock-policy, agentdock-store, thiserror, tokio; src-tauri: agentdock-orchestrator, agentdock-core, serde, tauri

## 4. Public types and signatures

```rust
// crates/agentdock-core/src/payload/project.rs (P2-9a)
/// 0 static site / notes, 1 personal tool, 2 team product (default), 3 money / permissions / personal data, 4 distributed / protocol core.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub enum PolicyTier { Tier0 = 0, Tier1 = 1, Tier2 = 2, Tier3 = 3, Tier4 = 4 }
impl Default for PolicyTier { fn default() -> Self { PolicyTier::Tier2 } }
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TierSignalKind { FileName, FileExtension, DirHasFiles, OnlyDocs, Dependency, Declaration }   // no author count in alpha (P2-10 §1)
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TierEvidence { pub rule_id: String, pub signal: TierSignalKind, pub tier: PolicyTier,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub path: Option<String>,    // repo-relative, '/', <= 1024 bytes
    #[serde(default, skip_serializing_if = "Option::is_none")] pub detail: Option<String> } // e.g. "npm: stripe", <= 200 chars
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeclarationStatus { Absent, NotReadUntrusted, Valid, Invalid, TooLarge }
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeclarationState { pub status: DeclarationStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub tier: Option<PolicyTier>,      // Some iff Valid
    #[serde(default, skip_serializing_if = "Option::is_none")] pub sha256: Option<Sha256Hex> }    // Some iff Valid, or Invalid after the file was read
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TierBasis { pub suggested_tier: PolicyTier, pub detector_tier: PolicyTier, pub rules_version: String,
    pub evidence: Vec<TierEvidence> /* <= 32 */, pub evidence_truncated: bool, pub listing_truncated: bool, pub declaration: DeclarationState }
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectRegisteredPayload {
    pub name: String,                       // 1..=200 chars, redacted like other user text
    pub local_path: String,                 // absolute, canonical (P2-9b), <= 4096 bytes
    #[serde(default, skip_serializing_if = "Option::is_none")] pub remote_origin: Option<String>, // no userinfo
    pub environment_id: String,             // "local" in alpha
    #[serde(default, skip_serializing_if = "Option::is_none")] pub default_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub policy_tier: Option<PolicyTier>, // None = Tier2
    #[serde(default, skip_serializing_if = "Option::is_none")] pub tier_basis: Option<TierBasis>,  // Some iff policy_tier is Some
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectPolicyTierChangedPayload { pub from: PolicyTier, pub to: PolicyTier, pub basis: TierBasis }
// `project.removed` uses the existing EmptyPayload (reuse of the schema's `$defs/EmptyPayload`, no new type).

// crates/agentdock-store/src/projects.rs (P2-9a)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRow { pub project_id: ProjectId, pub name: String, pub local_path: String, pub remote_origin: Option<String>,
    pub environment_id: String, pub default_branch: Option<String>, pub policy_tier: PolicyTier /* NULL → Tier2 */,
    pub created_at: Timestamp, pub removed_at: Option<Timestamp> }
impl Store {
    pub fn projects(&self) -> Result<Vec<ProjectRow>>;                       // live rows (removed_at IS NULL), ordered by name
    pub fn project(&self, id: &ProjectId) -> Result<Option<ProjectRow>>;       // live or removed
    pub fn policy_tier_for_task(&self, task: &TaskId) -> Result<PolicyTier>;   // task's project; no project row or NULL → Tier2
    /// The tier of the most recently removed project with exactly this `local_path` (NULL → Tier2), if any.
    /// P2-10b uses it so that remove + register again cannot drop a tier without the lowering confirmation.
    pub fn last_removed_tier(&self, local_path: &str) -> Result<Option<PolicyTier>>;
}
// crates/agentdock-core/src/event.rs (P2-9a): EnvelopeError gains one variant (adds a variant to P2-1's enum)
//     #[error("project events require project_id and forbid task_id and session_id")] ProjectRouting,
```

```rust
// crates/agentdock-orchestrator/src/projects.rs (P2-9b; P2-10b adds an optional confirmed tier)
pub struct RegisterProject { pub path: String, pub name: Option<String> }
#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error("the folder does not exist or cannot be read")] NotFound,
    #[error("the folder is not the top level of a Git working tree")] NotRepoRoot,
    #[error("this folder is already registered")] AlreadyRegistered,
    #[error("the folder is inside the app data directory or another registered project")] NestedPath,
    #[error("project not found")] UnknownProject,
    #[error("the project still has tasks that are not finished")] HasOpenTasks,
    #[error("invalid name")] BadName,
    #[error(transparent)] Git(#[from] agentdock_integrations::git::GitError),
    #[error(transparent)] Store(#[from] agentdock_store::Error),
}
pub struct ProjectService { /* Arc<Store>, app data dir, Git wrapper */ }
impl ProjectService {
    pub async fn register(&self, req: RegisterProject) -> Result<ProjectId, ProjectError>;   // project.registered, actor user
    pub fn list(&self) -> Result<Vec<agentdock_store::ProjectRow>, ProjectError>;
    pub async fn remove(&self, project: &ProjectId) -> Result<(), ProjectError>;          // project.removed, actor user
}
```

```rust
// src-tauri/src/commands/projects.rs (P2-9b) — IPC-only view; codes: the ProjectError → code mapping in this file
#[derive(Debug, Clone, serde::Serialize)]
pub struct ProjectView { pub project_id: String, pub name: String, pub local_path: String,
    pub remote_origin: Option<String>, pub default_branch: Option<String>, pub policy_tier: u8, pub created_at: String }
#[tauri::command] pub async fn projects_list(state: tauri::State<'_, AppState>) -> Result<Vec<ProjectView>, IpcError>;
#[tauri::command] pub async fn project_register(state: tauri::State<'_, AppState>, path: String, name: Option<String>) -> Result<ProjectView, IpcError>;
#[tauri::command] pub async fn project_remove(state: tauri::State<'_, AppState>, project_id: String) -> Result<(), IpcError>;
```

```ts
// src/ipc/projects.ts (P2-9b) — mirror of the Rust ProjectView in src-tauri/src/commands/projects.rs; checked by project_view.json
export interface ProjectView { project_id: string; name: string; local_path: string;
  remote_origin: string | null; default_branch: string | null; policy_tier: number; created_at: string }
export const PROJECT_ERROR_CODES = [/* exactly project_view.json `error_codes` */] as const;
export async function projectsList(): Promise<ProjectView[]>;
export async function projectRegister(path: string, name?: string): Promise<ProjectView>;
export async function projectRemove(projectId: string): Promise<void>;
// src/components/AddProjectForm.tsx (P2-9b) — calls project_register itself; onAdded gets the registered view
export function AddProjectForm(props: { onAdded: (view: ProjectView) => void; onCancel?: () => void }): JSX.Element;
// src/components/ProjectList.tsx (P2-9b) — the caller passes projects_list's result and refetches after onRemoved;
// "Remove" calls project_remove itself (after its confirm dialog); each row shows project_id with a "Copy" button
export function ProjectList(props: { projects: ProjectView[]; onRemoved: (projectId: string) => void }): JSX.Element;
```

## 5. Implementation steps

### P2-9a

1. Write the §6 tests (they fail).
2. Schema: the three event types and the `$defs` of §4 (`additionalProperties: false` everywhere; `PolicyTier` `{"type":"integer","minimum":0,"maximum":4}`; `rules_version` 1..=64; `evidence` `maxItems: 32`; `ProjectRegisteredPayload` `dependentRequired` both ways between `policy_tier` and `tier_basis`; `DeclarationState`: `tier` required iff `status` = `valid`, `sha256` required for `valid`, optional for `invalid`, forbidden for `absent`, `not_read_untrusted` and `too_large`). Envelope `allOf`: `type ∈ project.*` → required `project_id`, none of `task_id`, `session_id`; the existing non-system branch excludes `project.*`.
3. Validator rules, each with one mutation that asserts its message (CONVENTIONS §0 rule 10 (b)):
   - V1 `project.registered` at most once per `project_id`.
   - V2 `project.removed` only after a `project.registered` of the same `project_id`, at most once.
   - V3 no `task.created` for a project removed earlier in the stream (a `task.created` for a never-registered project is still accepted: fixtures 01–14).
   - V4 among live projects `local_path` is unique.
   - V5 all three `project.*` events: actor `user`.
   - V6 `project.policy_tier_changed` only for a registered, not removed project.
   - V7 its `from` equals the current tier (the registered `policy_tier`, else 2, then the latest earlier change).
   - V8 its `from != to`.
   Update `MUTATIONS` (155 + 8 at `30ea8a1`), the count lines (R5) and both Enforcement boundary copies.
4. `generate_fixtures.py`: fixture 15 only (fixtures 01–14 unchanged).
5. Core: `KnownEventType::{ProjectRegistered, ProjectRemoved, ProjectPolicyTierChanged}`, payload module, `EventBody` arms, envelope branch (`ProjectRouting`). `PolicyTier::try_from(u8)` rejects 5..=255.
6. Store: migration, `MIGRATIONS` row, projector arms. The actor rule lives in `lifecycle::before` like `task.policy_updated` (line 401): for each `project.*` body `ensure(actor(ev) == ActorKind::User, …)` — an allow-list of exactly `User`, never a deny-list of other kinds — so a non-user event is a projector error and the append is rolled back (the store's own rejection, independent of the validator). `registered` → `INSERT` with `policy_tier` = payload value or NULL; `removed` → `removed_at`; `policy_tier_changed` → reads the row's current tier (NULL → 2, a projection read, CONVENTIONS §0 rule 7), refuses a `from` mismatch, a removed or unknown project, then `UPDATE projects SET policy_tier = ?`. `policy_tier_for_task`: `SELECT p.policy_tier FROM tasks t LEFT JOIN projects p ON p.project_id = t.project_id WHERE t.task_id = ?`, NULL or no project row → `Tier2`, no task row → `Error`.
7. `recovery.rs`: `DELETE FROM projects;` in `rebuild_projections` and the doc comment; `contract_fixtures.rs`: `dump_projections` gains `projects`. `last_removed_tier`: `SELECT policy_tier FROM projects WHERE local_path = ? AND removed_at IS NOT NULL ORDER BY removed_at DESC, rowid DESC LIMIT 1`.
8. R4 and every R search again.

### P2-9b

1. Write the §6 tests.
2. `register`: trim; reject empty or > 4096 bytes; canonicalize exactly the way P5-2 does (`crates/agentdock-integrations/src/worktree.rs` 465–477); the folder must equal its canonical top level → else `NotRepoRoot`; refuse a path equal to or below `Ready.data_dir` or equal to / below / above a live project (`NestedPath`); remote from `git remote get-url origin` without `user:pass@`, run through the redactor (P2-7); `default_branch` from `git rev-parse --abbrev-ref refs/remotes/origin/HEAD` (review round 2 B6: the P5-1 wrapper allows `rev-parse` with `--abbrev-ref` and any positional, `crates/agentdock-integrations/src/git.rs` 2437–2445, but `symbolic_ref_shape` at 2342 accepts only `HEAD`), output `origin/<name>` stripped of `origin/`, any error or an output that is not `origin/<name>` → `None`; `name` = given or folder name (1..=200 chars, else `BadName`); append `project.registered` (actor `user`, `environment_id: "local"`, no `policy_tier`) in one `Store::transact` that re-checks uniqueness.
3. `remove`: inside one transaction, the project is live and has no task outside `completed` / `failed` / `cancelled` (else `UnknownProject` / `HasOpenTasks`); append `project.removed` (actor `user`).
4. Commands map 1:1; IPC codes `not_found`, `not_repo_root`, `already_registered`, `nested_path`, `unknown_project`, `has_open_tasks`, `bad_name`, `git_failed`, `store_failed` (messages never contain the remote URL or file contents).
5. `AddProjectForm` (path field with the example `C:\src\my-repo`, optional name, en + zh-TW message per code, `onAdded(view)`); `ProjectList` (name, path, remote host only, the tier as plain text "Tier 2", the `project_id` as selectable monospace text with a "Copy" button (`navigator.clipboard.writeText`; when the clipboard refuses, the id is selected and "Press Ctrl+C to copy" is shown; no clipboard plugin), "Remove" with a confirm dialog: "AgentDock forgets this project; files and Git data are not touched"). The id is shown because the core preview (owner decision 2026-12-10, README "Core preview slice") has no check editor before P6-4: the user writes the project's entry in `checks.json` by hand and needs the exact id.

## 6. Tests to write first

P2-9a — `crates/agentdock-store/tests/project_registry.rs`:

| Test | Expected |
| --- | --- |
| `register_inserts_live_row` | one `projects` row, `created_at` = `occurred_at`, `removed_at` NULL |
| `registered_without_tier_defaults_to_2` | no `policy_tier` → `ProjectRow.policy_tier == Tier2`; `policy_tier_for_task` of its task → `Tier2` |
| `legacy_project_tier_is_2` | a `projects` row inserted directly without `policy_tier` (pre-migration data) and a task whose project has no row both read `Tier2` |
| `remove_marks_removed_at` | `removed_at` set; `Store::projects` no longer lists it |
| `live_path_unique` | second live registration of the same path rejected, nothing committed; after remove the path registers again |
| `routing_rejects_task_id` | `project.*` with a `task_id`, or without `project_id` → `EnvelopeError::ProjectRouting` |
| `actor_must_be_user` | for each of the three event types and **every** `ActorKind::ALL` value other than `User` → rejected, nothing committed (the list comes from `ALL`, so a new actor kind is covered automatically) |
| `tier_change_actor_must_be_user` | `project.policy_tier_changed` by every non-user `ActorKind` → rejected by the projector even when the envelope and payload are otherwise valid; the row's tier is unchanged |
| `rebuild_restores_projects` | register two projects, change one tier, remove one; `rebuild_projections` succeeds and `dump_projections` before and after are equal (also covers the removed row) |
| `last_removed_tier_found` | register at tier 3, remove → `last_removed_tier(path) == Some(Tier3)`; never-registered path → `None` |
| `tier_change_from_must_match` | `from` 1 while current is 2 → rejected; after a valid 2 → 3, the row reads 3 |
| `rebuild_matches_append_for_fixture_15` | rebuild equals append-time projection, `projects` included |

Validator: one mutation per V1–V8, each asserting its message. Core: payload `deny_unknown_fields`; `PolicyTier` 5 rejected; `KnownEventType::ALL.len() == 40`.

P2-9b — `crates/agentdock-orchestrator/tests/project_service.rs`: `default_branch_from_origin_head` (a clone of a temp bare repository whose `origin/HEAD` points to `main` → `default_branch == Some("main")`), `default_branch_absent_without_origin_head` (no remote → `None`, registration still succeeds), `registers_repo_root_canonical`, `subfolder_is_not_repo_root`, `not_a_repo` / `missing_folder`, `remote_userinfo_stripped` (the token appears in no event), `nested_and_duplicate_refused`, `remove_refused_with_open_task`; `src-tauri`: `project_view_matches_fixture`, `project_error_codes_match_fixture`, `command_registration.rs` gains three names; `AddProjectForm.test.tsx` (every error code has a message; path sent unchanged), `ProjectList.test.tsx` (remote host only; remove confirms first; each row shows its `project_id` from the fixture view as text, and "Copy" calls `navigator.clipboard.writeText` once with exactly that id; a rejected `writeText` shows the "Press Ctrl+C" text).

## 7. Acceptance commands and expected results

```bash
python -B -I docs/contracts/validate_fixtures.py                  # P2-9a: 15 fixtures, every mutation rejected with its message
cargo test -p agentdock-core                                      # payload and envelope tests pass
cargo test -p agentdock-store --test project_registry             # 12 pass
cargo test -p agentdock-store                                     # fixture conformance (15 fixtures) passes
cargo test -p agentdock-orchestrator --test project_service       # P2-9b
cargo test -p agentdock-desktop --test command_registration       # P2-9b: three new commands registered
cargo clippy --workspace --all-targets -- -D warnings
npm run typecheck && npm test
```

Windows-only (CI): `project_service` checks that the stored path has no `\\?\` prefix and that a drive-letter case difference does not create a second project.

## 8. Spec references and porting sources

- `docs/contracts/schema/agentdock.schema.json` lines 8, 521–533, 694–709, 1354–1361; `docs/contracts/events.md`; `crates/agentdock-store/src/migrations/0001_init.sql` lines 52–60.
- [docs/architecture/project-policy-file.md](../architecture/project-policy-file.md) (tier meanings; the `TierBasis` fields mirror what P2-10 shows the user).
- Pattern: P2-8 §3 R1–R11 and §5 (PR #108). No porting source.

## 9. Dependencies

None new. Canonicalization goes through `agentdock-integrations` (P5-3); the orchestrator adds no path crate. A folder picker would need `tauri-plugin-dialog` (**needs audit**); it is not part of this packet.

## 10. Model tier

P2-9a: strong model implements and reviews (contract, envelope, store invariants, the user-only tier event). P2-9b: standard model implements, strong model reviews (path canonicalization, nested-path checks).

## 11. Common mistakes and pitfalls

- Inserting into `projects` from the service instead of through an event: the rebuild would lose the project.
- Accepting `project.policy_tier_changed` from any actor but `user` in the store (the validator rule alone is not enough: the store must refuse it on append).
- Forgetting `DELETE FROM projects` in `rebuild_projections`: the first rebuild after this packet fails on the primary key and the app does not open. Because the rebuild now empties `projects`, any test that inserts a `projects` row directly and then calls `rebuild_projections` loses that row: such tests register projects through `project.registered` events instead.
- Reading the default branch with `symbolic-ref` on another ref than `HEAD` (the P5-1 wrapper refuses it, and `default_branch` would silently stay `None`).
- Reading a NULL `policy_tier` as anything but 2.
- Requiring `project.registered` before every `task.created`: breaks fixtures 01–14 and existing user data.
- Comparing paths as strings before canonicalization (`C:\Repo` vs `c:\repo\`, `\\?\` prefixes, 8.3 names).
- Storing a remote URL with credentials, or showing the full remote in the UI; deleting anything on disk on remove.

## 12. Reviewer checklist

- [ ] Do schema, validator, Rust envelope and store agree on `project.*` routing and on "actor user only", and does the projector reject a non-user tier change on its own?
- [ ] Are there exactly eight new mutations, each asserting its own message, and are both Enforcement boundary copies identical? Are fixtures 01–14 unchanged?
- [ ] Do `ProjectRow.policy_tier` and `policy_tier_for_task` read NULL and a missing project row as 2?
- [ ] Does `rebuild_projections` empty `projects`, and does `dump_projections` compare it?
- [ ] Do the two existing readers ignore removed projects?
- [ ] Is the stored path canonical and the remote free of credentials? Is remove refused while a task is open, and does it touch no file?
