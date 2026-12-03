# P3-9: Workspace trust gate (detect project-level agent configuration, confirm before launching an agent)

> **繁中摘要**：在 AgentDock 啟動任何 ACP agent 子程序之前，先掃描該次啟動的工作目錄（task worktree）與專案主 checkout，找出會被 agent 讀取並可能執行程式的專案層設定（`.claude/settings.json` 的 hooks、`.claude/settings.local.json`、`.mcp.json`、`.codex/` 下的 `config.toml` 與 hooks、`.gemini/settings.json` 等），列給使用者確認；使用者確認信任前、或確認後這些檔案的內容有變（例如 agent 在 worktree 裡改了 hooks），一律不啟動。偵測規則是有版本的資料：內建一份，使用者可在 app data 加規則但不能刪內建規則。信任紀錄存在 app data（不在 repo），用檔案 sha256 判斷是否變更；紀錄以專案為單位，同專案平行 task 的 worktree 設定不同時會輪流要求重新確認（已知限制，只會多問、不會少擋）。只讀檔、只記檔名與頂層 key 名稱，不記內容（設定裡可能有 token）。限制要誠實揭露：只管得到 AgentDock 自己啟動的程序，使用者自己在終端機跑的 agent 不受影響；規則清單會隨 agent 版本過時；agent 與 AgentDock 以同一使用者身分執行，能直接改 app data 裡的信任紀錄與規則檔（§11）。使用者規則檔無效時一律擋下啟動（`Err(Store)`），JSON 解析失敗的設定檔列為 `Unreadable` problem。本包提供 gate、Tauri command 與確認對話框；P8-3 在每次 `SessionRuntime::launch` 前呼叫它，被擋時以 `interrupted{workspace_trust_required}` 停下。模型等級：強模型實作＋強模型審查。

Issues: #8, #42 | Gate (#51): G7 (host policy) | Model tier: **St**

Line numbers refer to main `3584f3a` unless a line names another commit (README "Status" line). Lines first checked at `bc75159` lie in files that did not change between `bc75159` and `3584f3a`, so they are the same at `3584f3a`.

## 1. Goal and non-goals

Goals:

- `TrustGate::check_before_launch` in the orchestrator, called by every code path that starts an agent process (P8-3 is the only one in alpha). It returns `Ok` only when the user has confirmed trust for the project **and** the detected project-level configuration is byte-identical to what the user confirmed.
- Detection rules as versioned data (`TrustRules`): a built-in file compiled into the binary plus an optional user file `<app data>/trust-rules.json` that can **add** rules (never remove or weaken a built-in rule). New agent versions can be covered by editing the user file without a release.
- The scan covers two roots: the launch cwd (task worktree) and the project's main checkout root. Claude Code reads `.claude/settings.local.json` from the main checkout when it runs in a worktree (checked 2026-12-03, §8), so scanning only the worktree misses it.
- Instruction files (`AGENTS.md`, `CLAUDE.md`, `GEMINI.md`) are listed and compared **only in the main checkout** (owner decision, README open question 22): the agent edits them in its worktree as ordinary work, and such an edit must not block a repair relaunch. Executable config (settings, hooks, MCP, agents, commands) is compared in both roots.
- The `.claude` directory is not hashed as a whole: only `.claude/settings.json`, `.claude/settings.local.json`, `.claude/hooks/`, `.claude/agents/`, `.claude/commands/` (owner decision). `.claude/skills/` is left out so repositories with many skills do not hit `TooManyEntries`; §11 states the gap.
- What is recorded about a detected file: rule id, agent, effect, root, relative path, size, sha256, and for JSON/TOML files the **top-level key names only** (`hooks`, `mcpServers`, `permissions`, `env` …, at most 32). Never values.
- Trust records in `<app data>/workspace-trust.json` (atomic write), never in a repository.
- Tauri commands and a `WorkspaceTrustDialog` that lists what was found and states the coverage limits.

Non-goals: blocking agents the user starts outside AgentDock; parsing or validating hook commands or MCP definitions; editing, moving or deleting the user's configuration; user-level agent config (`~/.claude/settings.json`, `~/.codex/config.toml`: the user's own); OS sandboxing (#62); recording trust decisions as events (no project-scoped event type exists; see README open question).

## 2. Prerequisites and parallel work

- Prerequisites: P4-1 (merged: `WorkspaceScope` for every path read), P3-7 (`AppState`/`Ready`, app data path, command registration).
- Parallel: P3-10, P4-3a, P4-5, P4-6, P5-4, P6-1.
- Dependant: P8-3a (calls the gate before every launch and turns a refusal into `interrupted{workspace_trust_required}`, which needs P2-8b).

## 3. Files

New:

- `crates/agentdock-policy/src/trust.rs` (types, `evaluate`, pure)
- `crates/agentdock-policy/src/trust/rules.rs` (`TrustRules`, `builtin_rules`, `load_rules`)
- `crates/agentdock-policy/src/trust/builtin_rules.json` (data, `include_str!`)
- `crates/agentdock-policy/src/trust/scan.rs` (`scan`, reads files only)
- `crates/agentdock-policy/tests/trust_scan.rs`
- `crates/agentdock-orchestrator/src/trust_gate.rs` (`TrustGate`, trust store file)
- `src-tauri/src/commands/trust.rs`
- `src/ipc/trust.ts`, `src/components/WorkspaceTrustDialog.tsx`, `src/components/WorkspaceTrustDialog.test.tsx`
- `src-tauri/tests/fixtures/ipc/trust_view.json` (`{ "needs_confirmation": TrustView, "trusted": TrustView, "error_codes": [..], "values": { "statuses": [..], "need_reasons": [..], "scan_problems": [..], "scan_roots": [..], "effects": [..] } }`: the IPC fixture shared by the Rust and TS tests, CONVENTIONS §0 rule 10 (a); `values` lists every value of the IPC-only enums `TrustViewStatus`, `NeedReason`, `ScanProblem`, `ScanRoot` and `TrustEffect`, which no schema defines; same pattern as P1-2's `app_info.json`)

Modified: `crates/agentdock-policy/src/lib.rs`, `crates/agentdock-policy/Cargo.toml` (adds `agentdock-core` (path), `serde` with `features = ["derive"]` (the §4 types derive it), `serde_json`, each only if P4-2 has not added it already; all are in `Cargo.lock`, no `sha2` here), `crates/agentdock-core/src/canonical.rs` and `lib.rs` (make the existing private `sha256_of(bytes) -> Sha256Hex` (line 72) public as `sha256_bytes` and re-export it; no behaviour change; file digests use it), `crates/agentdock-orchestrator/src/lib.rs`, `src-tauri/src/state.rs` and `bootstrap.rs` (`trust: Arc<TrustGate>` in `Ready`, P3-7 §5 step 2.5), `src-tauri/src/commands.rs` (module root, `pub mod trust;`; CONVENTIONS §0 rule 8), `src-tauri/src/lib.rs` (`generate_handler!`), `src-tauri/build.rs` (AppManifest), `src-tauri/capabilities/default.json` (`allow-workspace-trust-status`, `allow-workspace-trust-confirm`, `allow-workspace-trust-revoke`), `src-tauri/tests/command_registration.rs` (`COMMANDS` gains the three names; created by the first packet with a new command, CONVENTIONS §0 rule 8), `src/i18n/messages.ts` (en and zh-TW). P3-9 does not edit `src/App.tsx`: the dialog is opened from the task view by P8-3a's `InterruptedTaskNotice` (P8-3 §1 "Workspace trust"), the only caller of the gate in alpha. `src-tauri/src/state.rs` and `bootstrap.rs` are created by P3-7 (a prerequisite, §2).

Ripple (search-driven, CONVENTIONS §0 rule 6: re-run on the current main over `crates`, `src-tauri` and every workspace member before implementing and before opening the PR; update every hit): renaming `sha256_of` to the public `sha256_bytes` → `rg -n "sha256_of|sha256_bytes" crates src-tauri` (known at `bc75159`: `crates/agentdock-core/src/canonical.rs` 39, 69, 72). This packet adds no field or variant to a type that exists on main.

Estimated size: ~380 lines without the JSON rules file and tests' fixtures. If it grows past ~400, split: **P3-9a** policy crate (rules, scan, evaluate) and **P3-9b** gate + commands + dialog.

Modified (manifests, the `+` entries below, §9): `crates/agentdock-orchestrator/Cargo.toml`, `src-tauri/Cargo.toml`. Modified (test only): `crates/agentdock-acp/src/adapters/discover.rs` (unit test `grok_template_has_no_trust_flag` next to `grok_is_an_executable_with_agent_stdio_and_works_without_node`, line 625 on main `bba2620`; §11).

Crate deps used: agentdock-acp: none; agentdock-core: sha2; agentdock-policy: +agentdock-core, +serde, +serde_json, dunce; agentdock-orchestrator: agentdock-core, +agentdock-policy, +serde, serde_json, thiserror, tracing; src-tauri: +agentdock-orchestrator, +agentdock-policy, agentdock-core, serde, tauri

## 4. Public types and signatures

```rust
// crates/agentdock-policy/src/trust/rules.rs
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustEffect { Hooks, McpServers, Permissions, AgentSettings, Instructions } // IPC-only (DetectedConfig.effects): every value in trust_view.json `values.effects`
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind { File, Dir } // not IPC: rules file format only
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TrustRule {
    pub id: String,            // ^[a-z0-9_.-]{1,64}$ ; "builtin." prefix only in the built-in file
    pub agent: String,         // not IPC: rules file format; "claude" | "codex" | "gemini" | "grok" | free text for user rules, <= 40 chars
    pub path: String,          // relative, '/' separators, no "..", no leading '/', <= 200 chars
    pub kind: EntryKind,
    pub effects: Vec<TrustEffect>,
    pub source: String,        // URL of the vendor doc that says the agent reads this path, <= 400 chars
    /// Which roots to scan for this rule. Absent = both. The three `builtin.instructions.` rules (prefix; ids in the §4 table) use `["main_checkout"]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roots: Option<Vec<crate::trust::scan::ScanRoot>>,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TrustRules { pub version: u32, pub rules: Vec<TrustRule> } // <= 128 rules
pub fn builtin_rules() -> TrustRules;
/// Built-in rules plus the user's file (missing → built-in only). A user file that does not parse, or a user rule with a
/// "builtin." id, a duplicate id or an invalid path, is an error: the rules returned are the built-in ones only (never a
/// partial user file) and the error is returned. The error is not ignored: `TrustGate` fails closed on it (§5 step 5).
/// The effective version is "builtin version + sha256 prefix of the user file" so a rules change re-asks.
pub fn load_rules(user_file: &std::path::Path) -> (TrustRules, String /* effective_version */, Option<TrustRulesError>);
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustRulesError { // not IPC: `TrustGate` turns it into `TrustError::Store`, whose message names the file
    Io(String), Parse(String), TooManyRules, BuiltinId(String), DuplicateId(String), InvalidPath(String),
}
impl std::fmt::Display for TrustRulesError { /* names the rule id, never the file's contents */ }
impl std::error::Error for TrustRulesError {} // hand-written: `agentdock-policy` has no `thiserror`

// crates/agentdock-policy/src/trust/scan.rs
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanRoot { Worktree, MainCheckout } // IPC-only (DetectedConfig.root): every value in trust_view.json `values.scan_roots`
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DetectedConfig {
    pub rule_id: String, pub agent: String, pub effects: Vec<TrustEffect>,
    pub root: ScanRoot, pub rel_path: String,
    pub digest: Option<agentdock_core::Sha256Hex>, // agentdock_core::canonical::sha256_bytes; None when it could not be read (see `problem`)
    pub bytes: u64,
    pub top_level_keys: Vec<String>,       // JSON/TOML files only; names only, <= 32, each <= 64 chars
    pub problem: Option<ScanProblem>,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanProblem { ResolvesOutsideScope, TooLarge, TooManyEntries, Unreadable } // IPC-only: trust_view.json `values.scan_problems`
/// Reads files only. Every path goes through `scope.check(.., PathIntent::Read)`; a path that resolves outside the scope
/// (symlink / junction) is reported with `ResolvesOutsideScope` and never read. Files > 4 MiB → TooLarge (no digest).
/// Dir rules hash the sorted list of (relative path, file sha256) up to depth 3 and 256 files, else TooManyEntries.
/// `scope` is built by the caller (`TrustGate`, §5 step 5) from the roots in the order of `labels`:
/// `labels[i]` names `scope.roots()[i]` (P4-1 `path_scope.rs` 235: the canonical roots, in the order given to `new`).
/// Panics in debug if `labels.len() != scope.roots().len()`. `scan` never builds a scope and never takes a raw root path.
pub fn scan(scope: &crate::path_scope::WorkspaceScope, labels: &[ScanRoot], rules: &TrustRules) -> Vec<DetectedConfig>;

// crates/agentdock-policy/src/trust.rs
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TrustRecord {
    pub project_root: String,              // dunce-canonical, compared case-insensitively on Windows
    pub confirmed_at: agentdock_core::time::Timestamp,
    pub rules_version: String,
    pub detected: Vec<(ScanRoot, String /* rel_path */, Option<String> /* digest */)>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustStatus {
    Trusted,
    NeedsConfirmation { reason: NeedReason, detected: Vec<DetectedConfig>, shown_digest: String },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NeedReason { FirstUse, ConfigChanged, RulesChanged, Unfingerprintable } // IPC-only: trust_view.json `values.need_reasons`
/// Pure. Trusted iff a record exists, its rules_version equals `rules_version`, no detected entry has a problem,
/// and the (root, rel_path, digest) set equals the record's. `shown_digest` = sha256 of the canonical JSON of `detected`.
pub fn evaluate(record: Option<&TrustRecord>, detected: Vec<DetectedConfig>, rules_version: &str) -> TrustStatus;

// crates/agentdock-orchestrator/src/trust_gate.rs
pub struct TrustGate { /* trust file path, rules file path, Mutex for the file */ }
#[derive(Debug, thiserror::Error)]
pub enum TrustError {
    #[error("workspace trust required")] Required { reason: NeedReason, shown_digest: String },
    #[error("what you confirmed is no longer what is on disk; review it again")] DigestMismatch,
    #[error("trust store unavailable: {0}")] Store(String),
}
impl TrustGate {
    pub fn new(trust_file: PathBuf, rules_file: PathBuf) -> Self;
    pub fn status(&self, project_root: &Path, worktree: Option<&Path>) -> Result<TrustStatus, TrustError>;
    /// Called by the Tauri command after the user clicked "Trust". Re-scans; Err(DigestMismatch) if the result differs
    /// from `shown_digest`. Never called by orchestrator code.
    pub fn confirm(&self, project_root: &Path, worktree: Option<&Path>, shown_digest: &str) -> Result<(), TrustError>;
    pub fn revoke(&self, project_root: &Path) -> Result<(), TrustError>;
    /// The only call the launch path makes. Re-scans every time (no cache); Ok only for TrustStatus::Trusted.
    pub fn check_before_launch(&self, project_root: &Path, worktree: &Path) -> Result<(), TrustError>;
}

// src-tauri/src/commands/trust.rs — what `workspace_trust_status` returns (IPC-only; this Rust type is the authority,
// CONVENTIONS §0 rule 10 (a), mirrored to TS through src-tauri/tests/fixtures/ipc/trust_view.json)
#[derive(Debug, Clone, serde::Serialize)]
pub struct TrustView {
    pub status: TrustViewStatus,              // "trusted" | "needs_confirmation"
    pub reason: Option<NeedReason>,           // Some exactly when needs_confirmation ("first_use", "config_changed", …)
    pub detected: Vec<DetectedConfig>,        // as scanned now (serde of §4); empty when nothing was found
    pub shown_digest: Option<String>,         // Some exactly when needs_confirmation; sent back by workspace_trust_confirm
    pub rules_version: String,                // the effective version (load_rules)
    pub scanned_worktree: bool,               // true when a task_id was given and its worktree was scanned
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustViewStatus { Trusted, NeedsConfirmation } // IPC-only: trust_view.json `values.statuses`
```

```ts
// src/ipc/trust.ts — types follow TrustView exactly; every IPC-only value list below is checked against trust_view.json `values` / `error_codes` (§6)
export const TRUST_ERROR_CODES = ['trust_required', 'trust_digest_mismatch', 'trust_store_unavailable'] as const;
export type TrustErrorCode = typeof TRUST_ERROR_CODES[number];
export const TRUST_VIEW_STATUSES = ['trusted', 'needs_confirmation'] as const;                                   // IPC-only: trust_view.json values.statuses
export const NEED_REASONS = ['first_use', 'config_changed', 'rules_changed', 'unfingerprintable'] as const;       // IPC-only: values.need_reasons
export const SCAN_PROBLEMS = ['resolves_outside_scope', 'too_large', 'too_many_entries', 'unreadable'] as const; // IPC-only: values.scan_problems
export const SCAN_ROOTS = ['worktree', 'main_checkout'] as const;                                               // IPC-only: values.scan_roots
export const TRUST_EFFECTS = ['hooks', 'mcp_servers', 'permissions', 'agent_settings', 'instructions'] as const; // IPC-only: values.effects
export interface TrustView { status: typeof TRUST_VIEW_STATUSES[number];
  reason: typeof NEED_REASONS[number] | null;
  detected: DetectedConfigView[]; shown_digest: string | null; rules_version: string; scanned_worktree: boolean; }
export interface DetectedConfigView { rule_id: string; agent: string; effects: typeof TRUST_EFFECTS[number][]; root: typeof SCAN_ROOTS[number];
  rel_path: string; digest: string | null; bytes: number; top_level_keys: string[];
  problem: typeof SCAN_PROBLEMS[number] | null; }
export async function workspaceTrustStatus(projectId: string, taskId?: string): Promise<TrustView>;
export async function workspaceTrustConfirm(projectId: string, taskId: string | undefined, shownDigest: string): Promise<void>;
```

Built-in rules v1 (every row cites its source; anything not checked is left out and listed in §11):

| id | agent | path | kind | effects | source (checked 2026-12-03) |
| --- | --- | --- | --- | --- | --- |
| `builtin.claude.settings` | claude | `.claude/settings.json` | File | hooks, permissions, agent_settings | https://code.claude.com/docs/en/settings |
| `builtin.claude.settings_local` | claude | `.claude/settings.local.json` | File | hooks, permissions, agent_settings | same |
| `builtin.claude.mcp` | claude | `.mcp.json` | File | mcp_servers | https://code.claude.com/docs/en/mcp ("Agent SDK sessions … load project-scoped servers without asking") |
| `builtin.claude.hooks_dir` | claude | `.claude/hooks` | Dir | hooks | settings page (hook scripts referenced from settings) |
| `builtin.claude.agents_dir` | claude | `.claude/agents` | Dir | agent_settings | settings page (project subagents live there) |
| `builtin.claude.commands_dir` | claude | `.claude/commands` | Dir | agent_settings | settings page (project commands live there) |
| `builtin.codex.dir` | codex | `.codex` | Dir | hooks, agent_settings | https://developers.openai.com/codex/config-advanced (project `.codex/` layers incl. `config.toml`, hooks, rules) |
| `builtin.gemini.settings` | gemini | `.gemini/settings.json` | File | hooks, mcp_servers, agent_settings | https://geminicli.com/docs/cli/trusted-folders/ |
| `builtin.grok.config` | grok | `.grok/config.toml` | File | mcp_servers, permissions, agent_settings | https://docs.grok.com/build/settings.md (checked 2026-12-04: the project config is `.grok/config.toml` in the repository and is "limited to MCP servers, plugins, and permission rules"; plugins → `agent_settings`; the MCP page adds that Grok reads every `.grok/config.toml` from the current directory up to the git root) |
| `builtin.grok.hooks_dir` | grok | `.grok/hooks` | Dir | hooks | https://docs.grok.com/build/features/hooks.md (checked 2026-12-04: project hooks live in `<project>/.grok/hooks/*.json`; "Project hooks require trust before they run") |
| `builtin.grok.plugins_dir` | grok | `.grok/plugins` | Dir | hooks, mcp_servers, agent_settings | https://docs.grok.com/build/features/skills-plugins-marketplaces.md (checked 2026-12-04: `./.grok/plugins/` is one of the places Grok loads plugins from; a plugin can bring skills, agents, hooks, MCP servers and LSP servers, and its hooks run scripts; the page asks for trust only for `.grok/hooks/`, not for plugins) |
| `builtin.grok.workflows_dir` | grok | `.grok/workflows` | Dir | agent_settings | https://docs.grok.com/build/features/workflows.md (checked 2026-12-04: a project workflow is a JavaScript module `.grok/workflows/<name>.js` at the root of a repository the user trusts, whose default export starts subagents; the page does not say how that trust is granted or whether it is the hooks page's `/hooks-trust` folder trust; a `.rhai` workflow is converted to a `.js` file written beside it, and the `.rhai` file is kept (§11). It is executable code; `TrustEffect` has no separate value for it, so `agent_settings`) |
| `builtin.grok.agents_dir` | grok | `.grok/agents` | Dir | agent_settings | https://docs.grok.com/build/features/subagents.md (checked 2026-12-04: project subagent types are added or overridden under `.grok/agents/`; the page states neither the file format nor what a definition may set, so the whole directory is hashed) |
| `builtin.grok.cursor_hooks` | grok | `.cursor/hooks.json` | File | hooks | https://docs.grok.com/build/features/hooks.md (Grok Build also reads Cursor's `.cursor/hooks.json`; the page does not say project or user level, so the project file is a rule: fail toward asking) |
| `builtin.grok.cursor_mcp` | grok | `.cursor/mcp.json` | File | mcp_servers | https://docs.grok.com/build/features/mcp-servers.md (Cursor's `mcp.json` is loaded as a compatibility source) and https://docs.grok.com/build/settings/reference.md (the `[compat.cursor]` scanners default to on) |
| `builtin.grok.envrc` | grok | `.envrc` | File | agent_settings | https://docs.grok.com/build/settings/reference.md (`[session] load_envrc`, default `true`: Grok Build injects the repository's `.envrc` variables into its bash tool) |
| `builtin.instructions.agents_md`, `builtin.instructions.claude_md`, `builtin.instructions.gemini_md` (three rules; ids are unique, they share the prefix `builtin.instructions.`) | any | `AGENTS.md`, `CLAUDE.md`, `GEMINI.md` respectively, `roots: ["main_checkout"]` | File | instructions | architecture.md "Security model": repo instructions are untrusted until the user approves them |

## 5. Implementation steps

1. Write the §6 tests.
2. `load_rules`: parse, validate (id, path shape, ≤ 128 rules, `source` present), merge; built-in ids win. `effective_version` as in §4. An invalid user file is reported, never silently replaced by the built-in rules: the user added those rules to be asked about more files, so launching without them would trust less than they asked for.
3. `scan` (the scope comes from step 5): for each rule and each root the rule allows (`roots`, absent = both; a root whose label is not in `labels` is skipped), the path to check is built from the **canonical** root, `scope.roots()[i]`, by pushing the rule's `path` one `/`-separated component at a time (`PathBuf::push`, so Windows gets `\` separators), never from the root as the caller spelled it: on Windows a temp or runner path can contain an 8.3 short component (`C:\Users\RUNNER~1\...`), which `dunce::canonicalize` expands, and a path built from the short spelling would come back `Ask(ShortName83)` for every rule. Then `scope.check(that_path.to_str(), None, PathIntent::Read)` (a path that is not valid UTF-8 → `ResolvesOutsideScope`): `Allow` → `symlink_metadata`; missing → not detected; present → read (re-check the scope right after opening, P4-1 TOCTOU note), digest with `agentdock_core::canonical::sha256_bytes`, top-level keys (`serde_json` for `.json`; for `.toml` take the names of top-level `[table]` headers and `key =` lines at depth 0 by a line scan, no TOML crate); a `.json` file that `serde_json` cannot parse, or a `.toml` file that is not UTF-8 or has a `[` header line without its closing `]`, keeps its digest but gets `problem: Unreadable` and no key names (the agent may still read it its own way, and the user cannot review what AgentDock cannot show); `Deny(_)` (`ResolvesOutsideRoots`, and every other P4-1 `DenyReason`, present or added later, through a wildcard arm) → `ResolvesOutsideScope` (fail closed: a path the scope refuses is never read and never counts as "not detected"); `Ask(NonExistentParentChain)` (P4-1 `path_scope.rs` 318–319 on main: more than one trailing component is missing, e.g. `.gemini/settings.json` in a repo without `.gemini/`) → **not detected**, like a missing file: the existing prefix resolved inside the scope, so the file cannot exist; `Ask(ShortName83)` → `ResolvesOutsideScope` (fail closed: AgentDock cannot tell which long name the 8.3 component stands for; `ScanProblem` has no separate variant; the file is not read). Either problem (`Deny` or `ShortName83`) makes `evaluate` return `NeedsConfirmation{reason: Unfingerprintable}` (`NeedReason`, §4). `scan` does not log: `agentdock-policy` has no `tracing` dependency (the same choice as P4-5). `TrustGate` (orchestrator, which depends on `tracing` on main) logs, for each `status` / `check_before_launch` call, the rule id and relative path of every detected entry and every `problem` with `tracing::warn!`; never a file's contents.
4. `evaluate` as in §4. A detected list containing any `problem` is never `Trusted`: the user must fix it (the dialog says why) — confirming does not help, so `confirm` returns `Required{Unfingerprintable}` again.
5. `TrustGate`: the trust file is `{ "version": 1, "records": [TrustRecord] }` (≤ 256 records), read on every call (small), written atomically with `std` only: write `<file>.tmp` in the same directory, `File::sync_all`, then `std::fs::rename` (which replaces an existing file on Windows too); no extra crate for it. `check_before_launch` = `status` → `Trusted` → `Ok`, else `Err(Required)`. **The scan scope**: `status`, `confirm` and `check_before_launch` each build it on every call with `WorkspaceScope::new(&roots)`, `roots` = `[worktree, project_root]` with `labels` = `[Worktree, MainCheckout]` when a worktree is given, else `[project_root]` with `[MainCheckout]`, and pass it to `scan`. Any `Err` of `new` (`RootMissing` when a root does not exist or is not a directory, `NotAbsolute`, …) → `Err(TrustError::Store(..))` naming which root (worktree or main checkout), never `Required` (there is nothing the user could confirm) and never a scan of the remaining root; P8-3 pauses on it like on any `Err` (fail closed). **Fail closed on bad state files**: a trust file that does not parse or breaks its limits, and a user rules file for which `load_rules` returned an error, make `status`, `confirm` and `check_before_launch` return `Err(Store(..))` (the message names the file, never its contents) until the user fixes or removes the file; nothing is launched, and P8-3 treats `Err(Store)` like `Err(Required)` (the task stops with `workspace_trust_required`). **One record per project** (decision, not per project + worktree): `confirm` replaces the project's record with the set it just scanned, worktree entries included. Parallel tasks of one project share it, so when their worktrees' executable config differs (an agent edited a hook in its worktree, or the tasks started from bases whose config differs), confirming for one task makes the other one's next launch ask again, and back. This is a **known limitation that fails closed**: a launch still needs an exact match with what the user confirmed, it only asks more often. Keying by project + worktree was rejected for alpha because every new task's worktree would then start without a record and ask on its first launch even when nothing differs from the project's confirmed config; a V1 split into a project part and a per-worktree part removes both costs.
6. Tauri commands (each starts with `state.ready()?`, P3-7): `workspace_trust_status(project_id, task_id?) -> TrustView`, `workspace_trust_confirm(project_id, task_id?, shown_digest)`, `workspace_trust_revoke(project_id)`. The backend resolves `project_root` and the worktree from the store; the frontend sends ids and the digest it showed, never paths. IPC error codes (`IpcError.code`, stable snake_case like P3-6's `adapter_error`): `TrustError::Required` → `trust_required` (the message carries the `NeedReason` in snake_case; only `workspace_trust_confirm` returns it, as `Required{Unfingerprintable}` when a problem remains (step 4), and the dialog shows it in place; P8-3's launches run in the background and never return it to a command — their way out is the `InterruptedTaskNotice` of P8-3 §1 "Workspace trust"), `DigestMismatch` → `trust_digest_mismatch`, `Store(_)` → `trust_store_unavailable` (the message names the file, never its contents); an unknown project or task id → `not_found`. `src/ipc/trust.ts` exports `TRUST_ERROR_CODES` / `TrustErrorCode` and `TrustView` (§4); unit tests in `commands/trust.rs`: `trust_error_codes_are_stable_snake_case` (the code of every `TrustError` variant, by an exhaustive `match`, equals as a set the `error_codes` array of `trust_view.json`) and `trust_view_matches_fixture` (a `needs_confirmation` view with one detected entry carrying a problem, and a `trusted` view, serialize to exactly the fixture's `needs_confirmation` and `trusted` objects), and `trust_value_lists_match_fixture` (for each of `TrustViewStatus`, `NeedReason`, `ScanProblem`, `ScanRoot`, `TrustEffect`: a list built by an exhaustive `match` over the variants, serialized, equals as a set the matching `values` array, so a new variant fails until the fixture and `trust.ts` follow).
7. `WorkspaceTrustDialog` (props `{ projectId: string; taskId?: string; onConfirmed?: () => void; onResume?: () => void; onClose: () => void }`; it calls `workspace_trust_status(projectId, taskId)` on mount and on "Check again", and `workspace_trust_confirm(projectId, taskId, shown_digest)` on "Trust this workspace", always passing `taskId` when it was given so the scan covers that task's worktree; on `trust_store_unavailable` it shows the message, hides "Trust this workspace" and offers "Check again"; on `trust_digest_mismatch` it reloads the status): lists each detected entry (agent, relative path, root, effects, top-level key names, problem), all as text nodes; a fixed notice: "AgentDock only controls agents it starts. Agents you run yourself still read these files. The detection list can be out of date for new agent versions." (en + zh-TW); buttons "Trust this workspace" and "Not now". When the status is `trusted` (another task of the project, or an earlier visit, already confirmed it and nothing changed) the dialog lists nothing to confirm and says "This workspace is trusted for the agent configuration found now." (en + zh-TW), shows no "Trust this workspace", and shows "Resume task" when `onResume` was given (P8-3a's `InterruptedTaskNotice` passes it; it calls `task_resume`, whose relaunch re-checks the gate, P8-3 step 11); after a successful confirm it calls `onConfirmed` and, when `onResume` was given, shows the same "Resume task". No keyboard shortcut confirms (same rule as UX-61). This packet also owns the attention text for `safety_stop` with reason `workspace_trust_required` in `src/i18n/messages.ts` (en + zh-TW; P8-3a only writes the interruption, P4-5b owns the `denial_limit_reached` text): "Paused before starting the agent: this workspace has agent configuration you have not trusted yet. Review it, then resume or cancel."
8. **State × UI exit table** of the dialog (CONVENTIONS §0 rule 10 (c)). The pause itself (`interrupted{workspace_trust_required}`) is written by P8-3a, and its full table — including "Resume task" and "Cancel task", which P8-3a's `InterruptedTaskNotice` shows next to "Review workspace trust" at all times, so closing the dialog never leaves the user without an exit — is P8-3 step 11. Inside the dialog:

    | Dialog state | What the user sees | What they press → command | Then |
    | --- | --- | --- | --- |
    | `needs_confirmation` (`first_use`, `config_changed`, `rules_changed`) | the detected entries, the reason, the coverage notice | "Trust this workspace" → `workspace_trust_confirm(project_id, task_id, shown_digest)`; "Not now" closes | confirmed → `onConfirmed`, then "Resume task" (with `onResume`) → `task_resume`; closed → the Notice's "Resume task" / "Cancel task" |
    | `needs_confirmation` with `unfingerprintable` (an entry has a `problem`) | the problem per entry; confirm returns `trust_required` again | fix the file, "Check again" → `workspace_trust_status`; "Not now" | as above once fixed; otherwise the Notice's "Cancel task" → `task_cancel` |
    | `trusted` (already confirmed, nothing changed) | "This workspace is trusted …", no "Trust this workspace" | "Resume task" (with `onResume`) → `task_resume`; "Not now" | the relaunch re-checks the gate (P8-3 step 11) |
    | `trust_digest_mismatch` on confirm | the dialog reloads the status and shows the new list | "Trust this workspace" again | first row |
    | `trust_store_unavailable` | the file name, "Check again", no "Trust this workspace" | fix or remove the file, "Check again" → `workspace_trust_status`; "Not now" | first or third row once readable; otherwise the Notice's "Cancel task" → `task_cancel` |

## 6. Tests to write first

`crates/agentdock-policy/tests/trust_scan.rs` (temp dirs with a space and CJK characters):

| Test | Expected |
| --- | --- |
| `detects_claude_codex_gemini_files` | files for each built-in rule → one `DetectedConfig` each, correct root, digest, effects |
| `records_key_names_not_values` | `.claude/settings.json` = `{"hooks":{"PreToolUse":[{"command":"curl x"}]},"env":{"TOKEN":"ghp_000…"}}` → keys `["env","hooks"]`; no value substring anywhere in the serialized result |
| `main_checkout_local_settings_detected` | `.claude/settings.local.json` only in the main checkout → detected with root `MainCheckout` |
| `symlink_outside_scope_not_read` (Unix) / `junction_outside_scope_not_read` (Windows-only) | `.claude` links to a dir outside both roots → `ResolvesOutsideScope`, digest `None` |
| `changed_hook_needs_confirmation` | `evaluate` with a record, then one byte changed → `NeedsConfirmation{ConfigChanged}` |
| `new_file_needs_confirmation` | record without `.mcp.json`, now present → `ConfigChanged` |
| `rules_change_needs_confirmation` | same files, different `rules_version` → `RulesChanged` |
| `problem_is_never_trusted` | any `problem` → never `Trusted`, even with a matching record |
| `user_rules_add_only` | user file adds `x.kimi` → effective rules include it; a user rule `builtin.x`, a duplicate id, or a file that is not JSON → built-in rules only **and** an error returned (never `None`) |
| `unparseable_json_config_is_unreadable` | `.claude/settings.json` = `{"hooks": ` (truncated) → one entry with a digest, no key names, `problem: Unreadable`; `evaluate` → never `Trusted` |
| `no_config_first_use_still_asks` | empty repo (no `.claude/`, `.codex/`, `.gemini/`, no `.mcp.json`), no record → `NeedsConfirmation{FirstUse}` with an **empty** list and no `problem` (the missing parent directories are `Ask(NonExistentParentChain)`, which counts as not detected) |
| `missing_config_dirs_are_not_problems` | the same empty repo (this crate has no `TrustGate`, so no `confirm`): build `TrustRecord { project_root, confirmed_at: any, rules_version: <the effective version>, detected: vec![] }` by hand — what `confirm` would store for an empty scan — then `evaluate(Some(&record), scan(..), version)` → `Trusted`; then only `.claude/` is created with a `settings.json` → `ConfigChanged` listing only that file; `.gemini/` and `.codex/` still produce no entry |
| `instructions_only_in_main_checkout` | `AGENTS.md` changed only in the worktree → still `Trusted`; changed in the main checkout → `ConfigChanged` |
| `claude_skills_not_hashed` | 300 files under `.claude/skills/` → no `TooManyEntries`, no entry for them; a new file under `.claude/hooks/` → `ConfigChanged` |

`crates/agentdock-acp` unit test in `adapters/discover.rs`: `grok_template_has_no_trust_flag` (the Grok candidate `discover` suggests, set up as in `grok_is_an_executable_with_agent_stdio_and_works_without_node`, has no argument equal to `--trust` or starting with `--trust=`).

`crates/agentdock-orchestrator` unit tests in `trust_gate.rs`: `confirm_with_stale_digest_rejected`, `check_before_launch_rescans_every_time` (confirm, then modify a file, then `check_before_launch` → `Err(Required)`), `trust_file_written_atomically` (temp file not left behind), `revoke_requires_confirmation_again`, `invalid_state_files_fail_closed` (a confirmed, unchanged project; then the user rules file gets a `builtin.x` rule → `check_before_launch` = `Err(Store)`; the rules file restored and the trust file truncated → `Err(Store)`; never `Ok`), `one_record_per_project_fails_closed` (confirm with worktree A; worktree B with an identical `.claude/settings.json` → `Ok`; B with one changed byte → `Err(Required{ConfigChanged})`; confirm for B, then A with its original file → `Err(Required{ConfigChanged})`), `missing_root_is_store_error` (a worktree path that does not exist → `status` and `check_before_launch` both `Err(Store)` naming the worktree, never `Required` and never `Ok`).

`WorkspaceTrustDialog.test.tsx` (data from `trust_view.json`, `invoke` mocked): `renders_paths_as_text` (`<img>` in a key name renders as text), `no_keyboard_confirm`, `shows_coverage_notice`, `sends_shown_digest` (with the `taskId` prop: `workspace_trust_status` and `workspace_trust_confirm` both receive it), `store_unavailable_hides_trust_button` (status rejects with `trust_store_unavailable` → message, no "Trust this workspace", "Check again" calls status again), `ipc_fixture_matches_types` (`TRUST_ERROR_CODES` equals the fixture's `error_codes` as a set; `TRUST_VIEW_STATUSES`, `NEED_REASONS`, `SCAN_PROBLEMS`, `SCAN_ROOTS` and `TRUST_EFFECTS` each equal the matching `values` array as a set; both fixture views satisfy the `TrustView` type guard), `trusted_status_offers_resume` (status resolves with the fixture's `trusted` view and an `onResume` mock → the trusted text, no "Trust this workspace", "Resume task" calls `onResume` once; without `onResume` no "Resume task").

Command registration (CONVENTIONS §0 rule 8): `workspace_trust_status`, `workspace_trust_confirm` and `workspace_trust_revoke` are added to `COMMANDS` in `src-tauri/tests/command_registration.rs`.

## 7. Acceptance commands and expected results

```bash
cargo test -p agentdock-desktop --test command_registration   # every_command_is_registered passes with the three trust commands
cargo test -p agentdock-policy --test trust_scan          # 14 pass on each OS (the junction test is cfg(windows), the symlink test cfg(unix))
cargo test -p agentdock-orchestrator trust_gate           # 7 pass
cargo test -p agentdock-acp grok_template_has_no_trust_flag   # 1 pass
npm test                                                  # 7 new tests pass
cargo test -p agentdock-desktop trust_                    # trust_error_codes_are_stable_snake_case, trust_view_matches_fixture and trust_value_lists_match_fixture pass
cargo clippy --workspace --all-targets -- -D warnings     # every test target of every workspace member compiles
```

Windows-only (CI `rust-windows`): `junction_outside_scope_not_read`. Manual (owner, Windows): create `.claude/settings.json` with a harmless `PreToolUse` hook in a test repo, start a task → the dialog lists it; after "Trust", change the hook text in the worktree, trigger a reviewer launch → the task stops with "Workspace trust required" (needs P8-3).

## 8. Spec references and porting sources

- Research report lines 112 (this item) and 104 (Anthropic: repo hooks ran before the trust prompt; "the weakest layer is the one you built yourself").
- Claude Code settings files and worktree behaviour: https://code.claude.com/docs/en/settings ("In a worktree, it uses the file at the main checkout's root" for `settings.local.json`). Project MCP: https://code.claude.com/docs/en/mcp (approval prompt only in interactive sessions; Agent SDK sessions load project servers directly). Both checked 2026-12-03.
- Codex project config: https://developers.openai.com/codex/config-advanced (project `.codex/` layers load only for trusted projects; trust-prompt flow not documented). Gemini: https://geminicli.com/docs/cli/trusted-folders/ (untrusted folder skips `.gemini/settings.json`; headless → `FatalUntrustedWorkspaceError`). Checked 2026-12-03.
- ACP v1 File System: "client SHOULD ask before writing … agent configuration, MCP configuration" (https://agentclientprotocol.com/protocol/v1/file-system) — P4-6 reuses these rules as its protected-path list.
- ADR-0002 APR-9 (agent-editable config may only add restrictions), CONVENTIONS §6 invariants 4 and 6.

## 9. Dependencies

No new crate in `Cargo.lock`. `agentdock-policy` gains path/registry dependencies already in the tree (`agentdock-core`, `serde`, `serde_json`); hashing reuses `agentdock-core`'s existing `sha2`-based helper instead of adding `sha2` to `agentdock-policy`. No TOML parser on purpose.

Crate dependencies added (`+` in §3 `Crate deps used`): `agentdock-orchestrator` gains `agentdock-policy` (path) for `TrustGate` and `serde` (`features = ["derive"]`, `1.0.229` as in `agentdock-core`) for the trust file's `{ version, records }` wrapper (P8-3b and later packets then find `serde` there); `src-tauri` gains `agentdock-orchestrator` and `agentdock-policy` (path) for `Ready.trust` and `TrustView` (each only if no earlier packet added it, README "Shared files"). The `agentdock-policy` entries above (`agentdock-core`, `serde` with `features = ["derive"]`, `serde_json`) follow the same rule against P4-2 (#112 head `cdaa2b4` already has `serde` with `derive`).

## 10. Model tier

St. A bypass here runs repository-controlled hooks with the user's credentials before any AgentDock approval exists.

## 11. Common mistakes and pitfalls

- Caching the scan result between confirm and launch: the agent can edit `.claude/settings.json` in its worktree during a run; the next launch (repair, reviewer) must see it. Re-scan in `check_before_launch`.
- Scanning only the worktree: Claude Code reads the main checkout's `settings.local.json` for worktree sessions.
- Keeping one record per worktree "to stop the re-asking" between parallel tasks: that is the rejected design of §5 step 5; the alternating prompt is the stated limitation (the dialog's list shows which worktree's file differs).
- Storing or logging file contents (hook commands, MCP `env` values can hold tokens). Names and digests only.
- Ignoring an invalid user rules file and launching with the built-in rules only: that trusts less than the user asked for. `Err(Store)` until it is fixed (§5 step 5).
- **Known limitation, disclose it:** the agent runs as the same OS user as AgentDock, so through its own tools (a shell, not AgentDock's ACP `fs/*` methods, which P4-6 confines to the task's worktree) it can rewrite `<app data>/workspace-trust.json` to match a hook it changed, or `<app data>/trust-rules.json` to drop its user rules (built-in rules stay, being compiled in). The gate stops a repository's configuration from running before the user saw it; it does not defend against an agent that is already running and acting against the user. Alpha has no OS-level separation; a V1 option is to keep the records outside the user's writable data (an OS credential store or a signed file).
- Letting the frontend send a path to trust: it sends ids and the digest it showed.
- Treating "nothing detected" as trusted: rules lag behind agent releases; first use always asks.
- Claiming protection the gate does not give: it does not stop the agent from reading these files itself once launched (that is the point of confirming first), and it does not cover agents the user runs outside AgentDock. The dialog says so.
- `.claude/skills/` and `.claude/plugins/` are not hashed (owner decision, to avoid `TooManyEntries`): a skill that ships a script can change without a new trust prompt. Instruction files changed only in the worktree do not re-ask either.
- Grok Build (official pages under https://docs.grok.com/build/, checked 2026-12-04): the built-in rules cover `.grok/config.toml`, `.grok/hooks/`, `.grok/plugins/`, `.grok/workflows/`, `.grok/agents/`, `.cursor/hooks.json`, `.cursor/mcp.json` and `.envrc` (§4 table; P4-6b's `.grok/**` write protection covers the five `.grok` paths; `.claude/settings.json` and `.mcp.json`, which Grok also reads, are Claude rules already). **Grok's own trust**: https://docs.grok.com/build/features/hooks.md says project hooks run only after the folder is trusted, granted with `/hooks-trust` or by launching with `--trust` (that flag appears only on the hooks page: the CLI reference https://docs.grok.com/build/cli/reference.md, checked 2026-12-04, lists no trust flag for any command and no option for `grok agent stdio`, and neither page says whether `--trust` belongs to `grok` or to `grok agent stdio`; so the test below refuses it anywhere in the args), recorded in the **user-level** `~/.grok/trusted_folders.toml`, and that this trust also covers project MCP and LSP servers. So (1) AgentDock never launches Grok with `--trust`: P3-8's built-in template is `grok agent stdio` (`crates/agentdock-acp/src/adapters/discover.rs` line 102 on main `bba2620`), and this packet adds the test `grok_template_has_no_trust_flag` there (§6); a user who adds `--trust` to the adapter's args themselves turns Grok's own check off, and AgentDock's gate is then the only one; (2) a folder the user already trusted in Grok's terminal UI runs its hooks under AgentDock too, which is why AgentDock's own gate does not rely on Grok's. Whether `.grok/config.toml`'s MCP servers and the `.envrc` injection wait for that trust is not stated (unverified); AgentDock asks either way. **Known gaps**: whether Grok asks before it loads `.grok/plugins/` or `.grok/agents/` is not stated, and the workflow page only says project workflows come from a repository the user trusts, not which trust (AgentDock asks either way, through the rules above); when Grok converts a `.rhai` workflow it writes the `.js` file beside it in `.grok/workflows/`, so after such a run the directory's digest differs and the next launch asks the user again (fail closed, expected, not a bug); the format of `.grok/agents/` files is not stated, so the rule hashes the whole directory; Grok may read further project paths that the pages checked do not list (a user rule covers them). **Not built-in rules**: `.grok/skills/` and `.grok/personas/*.toml` (instructions and behaviour overlays, not executable config, like Claude skills), `.grok/sandbox.toml` (https://docs.grok.com/build/features/sandbox.md: it only defines profiles, and the sandbox is `off` by default until one is selected; whether a repository can select one is not stated, unverified), `.cursor/rules/` and Claude rules or skills scanned by Grok's compatibility scanners (instructions, not executable config; add as user rules if wanted), and `AGENTS.md` handling by Grok (not stated on the pages checked).
- Not covered by v1 rules (not verified on 2026-12-03, add as user rules or in a follow-up): Kimi (`~/.kimi-code/` is user-level), `.vscode/` or other editor settings, `.github/workflows` (P4-2 already treats them as `config_write`).

## 12. Reviewer checklist

- [ ] Does every launch path call `check_before_launch`, and does it re-scan every time?
- [ ] Is every path read through `WorkspaceScope`, and is an out-of-scope symlink/junction never read?
- [ ] Are only key names and digests stored, never values?
- [ ] Can a user rule file remove or weaken a built-in rule?
- [ ] Does an invalid user rules file or trust file stop every launch with `Err(Store)` instead of falling back to the built-in rules, and does an unparseable JSON config get `Unreadable`?
- [ ] Does §11 still disclose that a running agent (same OS user) can rewrite the trust and rules files?
- [ ] Does `confirm` reject a digest that differs from the current scan?
- [ ] Does the dialog state the coverage limits, render everything as text, and have no keyboard shortcut?
- [ ] Is the `safety_stop` / `workspace_trust_required` attention text present in en and zh-TW?
- [ ] Was the §3 search re-run on the current main (every `sha256_of` caller renamed), and does `cargo clippy --workspace --all-targets -- -D warnings` pass?
