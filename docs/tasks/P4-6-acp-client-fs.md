# P4-6: ACP client file system (`fs/read_text_file`, `fs/write_text_file`) executed by the Rust backend inside the workspace scope

> **繁中摘要**：兩個 PR。**P4-6a**（先做 spike）：用真實的 `claude-agent-acp` 與 `codex-acp` 實測「AgentDock 宣告 `fs` client capability 之後，agent 是否真的改走 `fs/read_text_file`／`fs/write_text_file`」，結果寫進 PR 描述與 adapter 範本註解；再讓 P3-4 的 facade 依 adapter 設定 `client_fs`（預設 `false`）宣告能力，並把 agent 的 fs 請求像 permission 一樣排進佇列、以 `AcpEvent::FsRequested` 交出去（SDK callback 內不做檔案 I/O）。**P4-6b**：orchestrator 的 `ClientFsService` 先拒絕 role `review` 的 session 送來的寫入（`read_only_session`，排在所有檢查之前），再用 P4-1 `WorkspaceScope` 檢查每個路徑，`Allow` 才由 Rust 讀寫（寫入用同目錄暫存檔＋rename），`Ask`／`Deny`、敏感檔讀取、受保護路徑寫入、超過 4 MiB、非 UTF-8 一律拒絕並回 JSON-RPC 錯誤；在 turn 內且通過 facade 參數檢查的請求，每次處理都寫 `session.client_method_handled`（P2-8a）；不留紀錄的七種情況列在 §11。UI 明白揭露涵蓋範圍：「只有 agent 透過 ACP fs 送來的讀寫受 AgentDock 檢查；agent 用自己的 shell 或內建工具讀寫的檔案不經過 AgentDock」。`terminal/*` 留在 V1。模型等級：強模型實作＋強模型審查。

Issues: #8 | Gate (#51): G7 (host policy) | Model tier: **St**

Line numbers refer to main `3584f3a` unless a line names another commit (README "Status" line). Lines first checked at `bc75159` lie in files that did not change between `bc75159` and `3584f3a`, so they are the same at `3584f3a`.

## 1. Goal and non-goals

Goals:

- **P4-6a**
  - Spike (manual, recorded): with `client_fs` advertised, does `claude-agent-acp` / `codex-acp` send `fs/read_text_file` / `fs/write_text_file`, for which of its tools, and does it still read or write files on its own? Record version, date, OS, tools observed and a redacted request sample.
  - `AdapterConfig.client_fs: bool` (`#[serde(default)]`, default `false`). `start` advertises `fs.readTextFile` / `fs.writeTextFile` only when it is `true`; `terminal` stays `false`.
  - The facade registers handlers for both methods only when advertised (otherwise the SDK keeps answering `-32601`, `client.rs` lines 18–20). Each request is queued with its responder and emitted as `AcpEvent::FsRequested`; the callback returns immediately (same rule as permissions, `client.rs` lines 13–16).
  - `AcpConnection::respond_fs(ticket, FsResponse)`.
- **P4-6b**
  - `ClientFsService` (orchestrator) decides and executes each request in Rust, records `session.client_method_handled`, then answers.
  - Pure guards in `agentdock-policy`: secret-file reads and protected-path writes are refused.
  - UI: per session, "File access through AgentDock: on / off" with the coverage note, and a list of the session's handled requests (method, workspace-relative path, allowed/denied, reason), both next to P3-10b's `SessionConfigBadge` and fed by P3-10b's `session_config` command (no new command).

Non-goals: ACP `terminal/*` (V1); routing `Ask` to an approval card (alpha refuses, see §5 and the owner decision in README); intercepting the agent's own file tools or shell (never: AGENTS.md "no hidden model or tool interception"); line-ending or encoding conversion; partial writes; diff previews before a write (the agent's `session/request_permission` already covers that, P4-3/P4-4).

## 2. Prerequisites and parallel work

- P4-6a: P3-4, P3-3, P3-6 (adapter templates for the spike), P3-5b (merged at `3584f3a`: its `on_event` match and `ClientOptions` call get the arm and the field, §3).
- P4-6b: P4-6a, P4-1, P4-2 (`classify.rs` `is_policy_file`, the protected-configuration list `is_protected_write` reuses, §4), P3-5b (`SessionRuntime` routes the event), P2-8a (`session.client_method_handled`), P3-9 (trust rules give the agent-config paths, §5 step 3), P3-10b (the `session_config` command and `SessionConfigView` that P4-6b extends, §5 step 6).
- Parallel: P3-10a, P4-5, P5-4, P6-3.

## 3. Files

P4-6a:

- New: `crates/agentdock-acp/src/client/fs_requests.rs` (ticket queue, like `permissions.rs`), `crates/agentdock-acp/tests/client_fs.rs`.
- Modified (fixed files): `crates/agentdock-acp/src/client.rs` (capabilities from config, handler registration, `respond_fs`), `crates/agentdock-acp/src/client/events.rs` (`AcpEvent::FsRequested`), `crates/agentdock-acp/src/lib.rs` (re-export the fs ticket and response types, lines 20–25), `crates/agentdock-acp/src/adapters.rs` (`AdapterConfig` (line 144) gains `#[serde(default)] client_fs: bool`), `crates/agentdock-acp/tests/adapters_config.rs` (default and round trip), `crates/agentdock-mock-agent/README.md`, adapter templates of P3-6 (comment with the spike result; the value stays `false` unless the spike shows the adapter uses ACP fs for its file tools). `crates/agentdock-acp/tests/client_mock.rs` lines 89–91 stay valid (the default still advertises `false`).
- Ripple (search-driven, CONVENTIONS §0 rule 6: re-run on the current main over `crates`, `src-tauri` and every workspace member before implementing and before opening the PR; update every hit; line numbers known at `bc75159`, orientation only):
  - `AdapterConfig.client_fs` → `rg -n "AdapterConfig \{" crates src-tauri`: every struct literal adds `client_fs: false` (known: `crates/agentdock-acp/src/adapters.rs` 328 and 527, `adapters/discover.rs` 187, `tests/adapters_config.rs` 44, `src-tauri/src/commands.rs` 220 and 242 on main `8fef41f`).
  - `AcpEvent::FsRequested` → `rg -n "match ev|match event|AcpEvent::" crates src-tauri`: every exhaustive `match` over `AcpEvent` gets an arm. Known on main: `crates/agentdock-acp/tests/real_agent_e2e.rs` 150–174 (no `_` arm: answer `denied`; it is never sent while `client_fs` is `false`). Known on main since P3-5b merged (`3584f3a`): `crates/agentdock-orchestrator/src/session_runtime.rs` `on_event` (line 826): P4-6a adds the arm (README "Shared files"); until P4-6b routes it, the arm answers the request `-32603` and logs it, it never executes it.
  - mock scenario `fs-client` → `rg -n "Scenario::|every_listed_scenario_parses" crates/agentdock-mock-agent`: `Scenario` enum (`scenarios.rs` 19), `parse` (44), `dispatch`, `every_listed_scenario_parses` (598 on main `3584f3a`).
  - `AcpConnection::start` gains `opts: ClientOptions` (§4) → `rg -n "AcpConnection::start\(" crates src-tauri`: every call adds it. Known on main: `crates/agentdock-acp/tests/client_mock.rs` 32, 100, 124, 142 and `tests/real_agent_e2e.rs` 111 (`ClientOptions::default()`). Known on main since P3-5b merged (`3584f3a`): `session_runtime.rs` 1773 (`ClientOptions { client_fs: cfg.client_fs }`), together with `SessionConfig.client_fs: bool` (line 118; `rg -n "SessionConfig \{" crates src-tauri`, known `tests/common/mod.rs` 299): P4-6a adds them (README "Shared files").

P4-6b:

- New: `crates/agentdock-policy/src/fs_guard.rs`, `crates/agentdock-policy/tests/fs_guard_cases.rs`, `crates/agentdock-orchestrator/src/client_fs.rs`, `crates/agentdock-orchestrator/tests/client_fs_flow.rs`, `src/components/FsCoverageNote.tsx`, `src/components/FsCoverageNote.test.tsx`, `src/components/FsAccessList.tsx`, `src/components/FsAccessList.test.tsx`.
- Modified: `crates/agentdock-policy/src/lib.rs` (re-exports `is_policy_file`), `crates/agentdock-policy/src/classify.rs` (created by P4-2; `is_policy_file` becomes `pub`, no behaviour change, §4), `crates/agentdock-orchestrator/src/session_runtime.rs` (route `FsRequested` to `ClientFsService` in a spawned task; never in the event loop), `crates/agentdock-orchestrator/src/lib.rs`, `crates/agentdock-orchestrator/Cargo.toml` (adds `tempfile = "3.27.0"` under `[dependencies]` for the atomic write; §9), `crates/agentdock-store/src/read.rs` (on main: `Store::client_method_records`, §4), `src-tauri/src/commands/session_config.rs` and `src/ipc/sessionConfig.ts` (both created by P3-10b: `SessionConfigView` gains `client_fs` and `fs_requests`, §4), `src-tauri/tests/fixtures/ipc/session_config_view.json` (created by P3-10b: its `view` gains `client_fs: true` and one allowed and one denied `fs_requests` entry, so P3-10b's `session_config_view_matches_fixture` and `ipc_fixture_matches_types` cover the new fields; CONVENTIONS §0 rule 10 (a)), `src/components/SessionConfigBadge.tsx` (created by P3-10b: renders `FsCoverageNote` and `FsAccessList` below the badge), `src/i18n/messages.ts`, `src/ipc/contract.ts` and `src/ipc/contract.test.ts` (CONVENTIONS §0 rule 10 (a): new if no earlier packet created them — README "Shared files" — otherwise extended with the three `FS_*` arrays). No new Tauri command, so no registration change (CONVENTIONS §0 rule 8).

Crate deps used: agentdock-acp: agent-client-protocol, serde, serde_json, tokio; agentdock-mock-agent: serde_json; agentdock-orchestrator: agentdock-acp, agentdock-core, agentdock-policy, agentdock-store, +tempfile, tokio, tracing; agentdock-policy: agentdock-core, dunce; agentdock-store: agentdock-core, rusqlite; src-tauri: agentdock-core, serde

## 4. Public types and signatures

```rust
// crates/agentdock-acp/src/client/events.rs (addition)
AcpEvent::FsRequested { ticket: FsTicket, session: AcpSessionId, request: FsRequest }
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FsRequest {
    Read { path: String, line: Option<u32>, limit: Option<u32> },   // path as sent (untrusted)
    Write { path: String, content: String },                         // content <= 4 MiB, else answered -32602 by the facade
}
#[derive(Debug)]
pub enum FsResponse { ReadOk { content: String }, WriteOk, Refused { code: i32, message: &'static str } }
// Refused messages are fixed English strings from AgentDock (never echo the path or agent text):
// "path is outside the workspace", "path needs your confirmation", "AgentDock does not read this file",
// "AgentDock does not write this path", "file too large", "file is not UTF-8 text", "file operation failed",
// "this session is read-only" (ReadOnlySession).

// crates/agentdock-acp/src/client.rs (addition)
/// What the client advertises in `initialize`. Default: nothing beyond today's capabilities.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClientOptions { pub client_fs: bool }
// `start(cmd, t)` becomes `start(cmd, t, opts: ClientOptions)`; the caller copies `client_fs` from the adapter.
impl AcpConnection {
    /// Answers one queued fs request. Err(UnknownTicket) when already answered or the connection is closed.
    pub fn respond_fs(&self, ticket: FsTicket, response: FsResponse) -> Result<(), AcpError>;
}

// crates/agentdock-policy/src/fs_guard.rs
/// Workspace-relative path with '/' separators, compared case-insensitively on Windows.
pub fn is_secret_read(rel: &str) -> bool;       // .env, .env.* except .env.example/.env.sample, *.pem, *.key, *.p12, *.pfx,
                                                // id_rsa*, id_ed25519*, id_ecdsa*, .ssh/**, .npmrc, .pypirc, .netrc,
                                                // .git-credentials, .git/config (remote URLs may embed a token), .docker/config.json,
                                                // .kube/config, .aws/**, .azure/**, .config/gh/**
/// `agent_config` = rel paths of every effective P3-9 TrustRule (file or dir), excluding the rules whose id starts with
/// `builtin.instructions.` (a prefix match on the built-in id; the three ids are listed in P3-9 §4). A user rule is never
/// excluded, whatever its id or effects (a user rule cannot use the `builtin.` prefix, P3-9 `load_rules`).
pub fn is_protected_write(rel: &str, agent_config: &[String]) -> bool;   // true when any of:
                                                // (1) `is_policy_file(rel)` — the one list of protected configuration, owned by
                                                // P4-2: `crates/agentdock-policy/src/classify.rs` `is_policy_file` (line 502 at
                                                // #112 head `1b7e94f`), which P4-6b makes `pub` and re-exports from `lib.rs`;
                                                // never copied or re-listed here, so a shell write P4-2 refuses and an ACP
                                                // `fs/write_text_file` P4-6 refuses use the same paths. At `1b7e94f` it covers
                                                // `.git` at any depth (`sub/.git`, `vendor/x/.git/hooks/y`; gitlink files of
                                                // worktrees and nested repositories alike), `.github` and anything under it,
                                                // a file named `policy.json` (P4-3's policy file), `config`, `HEAD` or
                                                // `commondir`, `.claude/settings*.json`, `.mcp.json`, `.vscode/{tasks,settings}.json`,
                                                // `.envrc`, `.cargo/config.toml`, `.npmrc`, `rust-toolchain(.toml)`; compared
                                                // case-insensitively on every platform, trailing dots, spaces and `:stream`
                                                // suffixes ignored;
                                                // (2) a path under the agent config directories `.claude/**`, `.gemini/**`,
                                                // `.codex/**` and `.grok/**` (first component, same comparison; whole trees,
                                                // not only the files the P3-9 rules hash: skills, plugins, commands and agents
                                                // there change what an agent runs), or `.gitmodules` (submodule URLs). `.gitmodules`
                                                // is a P4-6-only protection: this packet does not change #112; if the two lists
                                                // are unified later, it moves into P4-2's `is_policy_file`, not into a second list;
                                                // (3) an agent_config entry (dir → prefix)

// crates/agentdock-orchestrator/src/client_fs.rs
pub struct ClientFsService { /* Arc<Store>, Redactor, trust rules snapshot */ }
/// Not a new enum: P2-8a's `ClientFsDenyReason` (`agentdock-core` `payload/session.rs`; P2-8 §4 "Rust names"), the Rust form of
/// schema `SessionClientMethodHandledPayload.properties.deny_reason` (P2-8 §4 lines 117–118). P4-6 adds no variant;
/// a new reason is a contract change in a P2-8-style packet first.
pub use agentdock_core::payload::session::ClientFsDenyReason as FsDenyReason;
impl ClientFsService {
    /// Decide → execute (only on Allow) → persist session.client_method_handled → respond_fs. Never panics on agent input.
    pub async fn handle(&self, task_id: &TaskId, session_id: &SessionId, role: SessionRole /* agentdock-core */, turn_id: Option<&TurnId>,
                        scope: &agentdock_policy::path_scope::WorkspaceScope,
                        conn: &agentdock_acp::AcpConnection, ticket: agentdock_acp::FsTicket,
                        request: agentdock_acp::FsRequest);
}
```

```rust
// crates/agentdock-store/src/read.rs (P4-6b)
/// One `session.client_method_handled` event. The enum fields are P2-8a's own payload enums (no mapping, no copy):
/// authority = the P2-8a payload `SessionClientMethodHandledPayload` (P2-8 §4 lines 114–122; schema `$defs` added by P2-8a).
pub struct ClientMethodRecord { pub seq: i64,
                                pub occurred_at: String,   // the event envelope's `occurred_at` (when AgentDock handled it), not the read time
                                pub method: agentdock_core::payload::session::ClientFsMethod,          // P2-8a; TS: FS_METHODS (contract.ts)
                                pub path: String,
                                pub decision: agentdock_core::payload::session::ClientMethodDecision,  // P2-8a; TS: FS_DECISIONS (contract.ts)
                                pub deny_reason: Option<FsDenyReason> }                       // P2-8a; TS: FS_DENY_REASONS (contract.ts)
impl Store {
    /// The session's `session.client_method_handled` events, newest first, at most `limit` (the view asks for 200).
    pub fn client_method_records(&self, session: &SessionId, limit: usize) -> Result<Vec<ClientMethodRecord>>;
}
// src-tauri/src/commands/session_config.rs (P3-10b's view; P4-6b adds two fields)
//   SessionConfigView { .., client_fs: bool /* the session's latest `session.capabilities_detected` has
//                         `client_advertised.fs_read_text_file || client_advertised.fs_write_text_file` (the stored field names:
//                         schema 286–287, `agentdock-core/src/payload/common.rs` 261–262, mapped in
//                         `agentdock-orchestrator/src/acp_map.rs` 258–259, all on main `3584f3a`); false when there is none */,
//                       fs_requests: Vec<ClientMethodRecord> /* newest first, max 200 */ }
```

```ts
// src/ipc/contract.ts (CONVENTIONS §0 rule 10 (a); create it if no earlier packet did) — mirrors of P2-8a's
// SessionClientMethodHandledPayload enums, checked against the schema JSON by src/ipc/contract.test.ts
export const FS_METHODS = ['fs_read_text_file', 'fs_write_text_file'] as const;
export type FsMethod = typeof FS_METHODS[number];
export const FS_DECISIONS = ['allowed', 'denied'] as const;
export type FsDecision = typeof FS_DECISIONS[number];
export const FS_DENY_REASONS = ['read_only_session', 'not_absolute', 'outside_scope', 'needs_confirmation', 'protected_path',
  'secret_path', 'too_large', 'not_utf8', 'io_error', 'client_fs_disabled'] as const;
export type FsDenyReason = typeof FS_DENY_REASONS[number];

// src/ipc/sessionConfig.ts (P4-6b additions to SessionConfigView)
client_fs: boolean;
fs_requests: { seq: number; occurred_at: string; method: FsMethod; path: string;
               decision: FsDecision; deny_reason?: FsDenyReason }[];

// src/components/FsCoverageNote.tsx
export function FsCoverageNote(props: { clientFs: boolean }): JSX.Element;
// src/components/FsAccessList.tsx
export function FsAccessList(props: { requests: SessionConfigView['fs_requests'] }): JSX.Element;
```

## 5. Implementation steps

### P4-6a

1. **Spike first** (no code merged from it): add `client_fs: true` locally to the `claude` and `codex` adapters, run one task each that reads and edits a file, capture the ACP traffic with the existing debug tap. Record in the PR description: adapter package and version, date, Windows version, which tools went through `fs/*`, which did not (shell, search, patch tools), and a redacted request sample. If an adapter never sends `fs/*`, say so; its template keeps `client_fs: false` and the UI note says "not used by this agent".
2. Write the §6 P4-6a tests.
3. `initialize` (`client.rs` around line 616): `FileSystemCapabilities::new().read_text_file(opts.client_fs).write_text_file(opts.client_fs)`. `InitializeInfo.client_advertised` already records exactly what was sent (`client.rs` line 76).
4. When `client_fs`: register the two request handlers. Each validates the params shape (SDK types), rejects `content` > 4 MiB with `-32602` itself, stores the responder in `fs_requests` keyed by a new `FsTicket`, sends `FsRequested` into the bounded event channel and returns. On connection close every queued fs request is answered `-32603` "connection closing" (same drain as permissions).
5. Mock `fs-client`: on prompt, sends `fs/read_text_file` for `--arg <abs path>`, then `fs/write_text_file` for `<abs path>.out` with content `mock-wrote`, then text `read=<ok|error code> write=<ok|error code>` and `end_turn`.

### P4-6b

1. Write the §6 P4-6b tests.
1b. **The scope**: `SessionRuntime` builds it once per launch, in `launch_inner` right after the session config is known, with `WorkspaceScope::new(&[cfg.cwd.clone()])` (P4-1, `path_scope.rs` 197 on main `3584f3a`: canonicalizes the root, so later checks compare canonical paths) and keeps it with the `ClientFsService` handle it passes to the spawned fs task. `cfg.cwd` is the session's worktree (the directory the agent was started in), so the scope is exactly that worktree; a reviewer's scope is its own `cwd` too. If `new` returns `Err` (the `cwd` vanished, `RootMissing`), the runtime keeps no scope and every fs request of that session is answered `IoError` and recorded `denied/io_error` without a path check (path `[outside workspace]`).
2. Decision for each request, in order (first match wins):
   1. **Write from a session whose role is `review`** → `ReadOnlySession`, before any other check and without looking at the path (a reviewer is read-only, P8-3b; this is the backend rule, not only the reviewer's `PermissionHandler` wrapper, which never sees `fs/*`). Reads of a reviewer go on to the next checks like any other read.
   2. `client_fs` off for this session (should not happen: no handler) → `ClientFsDisabled`.
   3. `scope.check(path, None, Read|Write)`: `Deny(NotAbsolute)` → `NotAbsolute`; any other `Deny` → `OutsideScope`; `Ask` → `NeedsConfirmation` (alpha never opens a card for it).
   4. Read and `is_secret_read(rel)` → `SecretPath`. Write and `is_protected_write(rel, agent_config)` → `ProtectedPath` (ACP: the client SHOULD ask before writing agent config, hooks or MCP config; alpha refuses instead of asking).
   5. Read: file size > 4 MiB → `TooLarge`; not valid UTF-8 → `NotUtf8`; apply `line` (1-based) and `limit` on `\n` boundaries, keep line endings as they are.
   6. Write: create or replace through a temp file in the same directory + rename (`ScopedPath` from step 2.3, never the raw string); create no directories (a missing parent chain is already `Ask`); keep the existing file's permissions; I/O error → `IoError`.
   7. **Re-check right before the rename**: call `scope.check(path, None, PathIntent::Write)` again after the temp file is written; anything other than `Allow` with a `ScopedPath` equal to step 2.3's → remove the temp file, deny with the new reason (`OutsideScope` / `NeedsConfirmation`), replace nothing. This narrows the TOCTOU window of a parent directory swapped for a junction or symlink during the write (P4-1 known gap: no handle-level protection).
   Right before executing an allowed read or write (2.5 / 2.6), re-read the session state: if it is no longer `active` / `awaiting_permission` (the user cancelled the turn, or the session closed, while the request waited), answer it refused with "file operation failed", execute nothing and record nothing (the contract only accepts the record during a turn, P2-8a; same as a late permission request, P4-3 §5A row C5).
3. `agent_config` = the effective P3-9 trust rules (built-in + user), loaded once per session start.
4. Persist `session.client_method_handled` (actor `orchestrator`; `path` = workspace-relative when inside the scope, else `[outside workspace]`; through P2-7 redaction), **then** `respond_fs`. Accepting rule (CONVENTIONS §0 rule 10 (b)): P2-8 §5 line 169 — the session is `active` or `awaiting_permission`, actor `orchestrator`, `read_only_session` only on a `fs_write_text_file` of a `review` session; the payload shape and the `decision`/`deny_reason`/`bytes` coupling are P2-8 §4 lines 114–122. Nothing has to follow it; it changes no session or task state. If the append fails, tell the two cases apart:
   - **Expected race**: `Err(Rejected)` and a re-read shows the session is no longer `active` / `awaiting_permission` (the turn was cancelled or the session closed between the state check and the append, so the projector refuses an fs record outside a turn). Not a store failure: answer the request refused ("file operation failed"), log at `info`, and **keep handling** the session's later fs requests (the next turn's are legal again). A write that was already renamed in this short window stays on disk without a record; log it at `warn` with the workspace-relative path (known gap, §11).
   - **Store failure**: any other error (I/O, `Busy`, or `Rejected` while the session is still in a turn, which means AgentDock built an event its own contract refuses) → answer `IoError`, log at `error`, and stop handling further fs requests of that session: each is answered `IoError` without executing (same "persist first" rule as approvals).
5. Nothing to change in P3-10b: its `edits_without_permission` flag reads `session.tool_call` events only; fs writes are listed separately from `session.client_method_handled`.
6. UI `FsCoverageNote`: on → "File reads and writes this agent sends through ACP are checked by AgentDock (workspace only, no secret files, no agent config). Files the agent reads or writes with its own tools or shell are not checked by AgentDock." Off → "AgentDock does not handle this agent's file access; the agent reads and writes files itself." Both locales.

## 6. Tests to write first

P4-6a — `crates/agentdock-acp/tests/client_fs.rs` (mock agent):

| Test | Expected |
| --- | --- |
| `fs_not_advertised_by_default` | `InitializeInfo.client_advertised["fs"]["readTextFile"] == false`; scenario `fs-client` gets `-32601` for both |
| `fs_advertised_when_enabled` | `client_fs: true` → both `true`; two `FsRequested` events in order |
| `respond_fs_answers_agent` | `ReadOk{"x"}`, `WriteOk` → mock text `read=ok write=ok` |
| `oversized_write_rejected_by_facade` | content 4 MiB + 1 → `-32602`, no event |
| `close_drains_fs_queue` | shutdown with an unanswered request → agent sees `-32603`; `respond_fs` afterwards → `Err(UnknownTicket)` |

P4-6b — `crates/agentdock-policy/tests/fs_guard_cases.rs`, **4 `#[test]` functions** (table-driven inside): `secret_reads` (`.env`, `config/.env.local`, `keys/id_rsa.pub`, `.git/config`, `.docker/config.json`, `.kube/config`, and `.SSH/known_hosts` under `cfg(windows)` → secret), `example_env_not_secret` (`.env.example`, `.env.sample`), `protected_writes` (`.git` (the gitlink file), `.git/hooks/pre-commit`, `sub/.git` (a nested gitlink), `vendor/lib/.git/hooks/post-checkout` (a nested repository), `.github/workflows/ci.yml`, `.claude/settings.json`, `.claude/skills/x/SKILL.md`, `.claude/commands/y.md`, `.gemini/settings.json`, `.gemini/extensions/z/gemini-extension.json`, `.codex/config.toml`, `.grok/config.toml`, `.mcp.json`, `.gitmodules`, `src/config` and `docs/HEAD` (the known false refusals of §11), `src/.GitHub/x.yml`, `.vscode/tasks.json`, and `.GIT/hooks/x`, `Sub/.Git/config` and `.Claude/agents/a.md` under `cfg(windows)` → protected), `ordinary_paths_not_protected` (`src/main.rs`, `AGENTS.md`, `.gitignore`, `.gitattributes`, `my.git/notes.txt`, `docs/.github-notes.md`, `docs/.claude-notes.md`, `src/.gemini.ts`: a component that only starts or ends with `.git` / `.claude` / `.gemini` is not that directory).

P4-6b — `crates/agentdock-orchestrator/tests/client_fs_flow.rs` (temp worktree, mock `fs-client`):

| Test | Expected |
| --- | --- |
| `read_and_write_inside_scope` | file read; `<path>.out` contains `mock-wrote`; two events `allowed` with `bytes` |
| `outside_scope_denied` | `--arg` outside the worktree → `denied/outside_scope`, path `[outside workspace]`, nothing written |
| `junction_escape_denied` (Windows-only) | path through a junction to outside → `denied/outside_scope` |
| `secret_read_denied` | `.env` → `denied/secret_path`; the agent gets the fixed message, no file content in events or logs |
| `protected_write_denied` | write `.git/hooks/pre-commit` → `denied/protected_path`, file absent |
| `new_dir_chain_needs_confirmation` | write `a/b/c.txt` with `a/` missing → `denied/needs_confirmation`, nothing created |
| `non_utf8_read_denied` | bytes `FF FE` → `denied/not_utf8` |
| `event_persisted_before_answer` | store write blocked → no answer until it fails; then `io_error` |
| `relative_path_denied` | `src/x.rs` → `denied/not_absolute` |
| `reviewer_write_denied` | a session launched with role `review` runs `fs-client` with a path inside the worktree → the write is `denied/read_only_session` and `<path>.out` does not exist; the read of the same session is `allowed`; the agent gets "this session is read-only" |
| `cancelled_turn_race_keeps_fs_running` | a test hook cancels the turn (session `active → idle`) after the decision and before the append → the request is answered refused, no `session.client_method_handled` for it, no `error` log; in the next turn an fs request is handled normally (`allowed`, recorded) |
| `path_swapped_before_rename_denied` | a test hook runs between the temp write and the rename and replaces the target's parent with a junction (Windows) / symlink (Unix) to a directory outside the worktree → `denied/outside_scope`; the outside file is unchanged; no temp file left behind |

`FsCoverageNote.test.tsx`: `on_text_mentions_own_tools_not_checked`, `off_text`. `FsAccessList.test.tsx` (test data per CONVENTIONS §0 rule 10 (a): the records are built from the `session.client_method_handled` events of `docs/contracts/fixtures/14-harness-additions.jsonl`, read with `node:fs` and mapped field by field — `seq`, `occurred_at`, and `method` / `path` / `decision` / `deny_reason` from the payload unchanged — never typed into the test): `lists_each_request_as_text` (fixture 14's three records — the coding session's `allowed` and `denied` ones and the reviewer's `fs_write_text_file` `denied/read_only_session` (P2-8 line 94); a render test, so mixing two sessions does not matter; method, path and a localized reason label per row, newest first; one extra record copied from the first with its `path` replaced by `<img onerror=alert(1)>` renders as text), `every_deny_reason_has_a_label` (each value of `FS_DENY_REASONS` has a non-empty label in both locales), `empty_list_says_none` ("No file access through AgentDock yet"). `contract.test.ts`: the table that pairs each `src/ipc/contract.ts` array with its JSON pointer into `docs/contracts/schema/agentdock.schema.json` (read with `node:fs`) gains `FS_METHODS`, `FS_DECISIONS` and `FS_DENY_REASONS` (the pointers to the `method`, `decision` and `deny_reason` enums of P2-8a's `SessionClientMethodHandledPayload`); its test `mirrors_equal_schema_enums` asserts set equality for every row (P4-6b writes that test if it creates the file). `client_fs_flow.rs` `session_view_lists_handled_requests`: after one allowed read and one denied write, `Store::client_method_records(session, 200)` returns both, newest first, with the stored `deny_reason` (the `session_config` command only maps these records into `SessionConfigView.fs_requests`).

## 7. Acceptance commands and expected results

```bash
cargo test -p agentdock-acp --test client_fs                      # P4-6a: 5 pass
cargo test -p agentdock-policy --test fs_guard_cases              # P4-6b: 4 pass
cargo test -p agentdock-orchestrator --test client_fs_flow -- --test-threads=1   # P4-6b: 13 pass on Windows, 12 elsewhere (`junction_escape_denied` is Windows-only)
npm test                                                          # P4-6b: 5 new tests (6 if P4-6b creates contract.test.ts); mirrors_equal_schema_enums passes with the three FS_* rows
npm run typecheck                                                 # P4-6b: `FsAccessList`'s label table is typed `Record<FsDenyReason, string>`, so a missing `read_only_session` fails (CONVENTIONS §0 rules 6 and 10)
python -B -I docs/contracts/validate_fixtures.py
cargo clippy --workspace --all-targets -- -D warnings             # every test target of every workspace member compiles (§3 ripple hits)
```

Windows-only (CI `rust-windows`): `junction_escape_denied` passes on `windows-latest`. P4-6a PR description: the spike table (manual; cannot run in CI because it needs the user's agent login).

## 8. Spec references and porting sources

- ACP v1 File System: https://agentclientprotocol.com/protocol/v1/file-system (checked 2026-12-03): absolute paths; `line` 1-based, `limit` line count; write creates the file if missing; the client SHOULD ask before writing agent configuration, hooks or MCP configuration.
- `docs/contracts/acp-capabilities.md` line 96 (the `fs/*` row as P2-8a rewrites it: executed in Rust inside the workspace scope, never silently, every request inside a turn that passes the facade checks recorded, with the §11 exceptions), line 40 (`client_advertised`).
- P4-1 (`WorkspaceScope`, `Ask` means "needs a user approval, never treat it as Allow", `path_scope.rs` line 59), P4-2 line 131 (policy, `.git/config`, `.git/hooks/*`, `.github/workflows/*` are config writes), P3-9 (agent config paths).
- Research report line 117 (the owner's untracked file; borrowing "the client executes fs under its own policy"; alpha takes `fs` only, `terminal` stays V1). No third-party source is copied.

## 9. Dependencies

No new crate. The atomic write uses `tempfile` (`NamedTempFile::new_in(parent)` + `persist`), already in `Cargo.lock` as a dev-dependency of `agentdock-policy` and `agentdock-store` (`3.27.0`); P4-6b adds it as a normal dependency of `agentdock-orchestrator` at the same version (CONVENTIONS dependency rule: say so in the PR).

## 10. Model tier

St: path handling on Windows and the "persist then answer" order decide whether an agent can write outside the workspace or into its own config.

## 11. Common mistakes and pitfalls

- Doing file I/O inside the SDK callback: blocks the dispatch loop (`client.rs` lines 13–16).
- Using the raw `path` string after the check instead of the `ScopedPath`: a junction swapped in between is the TOCTOU the scope check exists for; open the checked path, and re-check `Allow` for writes immediately before rename.
- Echoing the path or file content in the JSON-RPC error message: agent-visible text must be the fixed strings.
- Claiming "AgentDock controls all file access": it controls only what the agent sends through ACP fs. The UI note and the PR description must say so.
- Turning `client_fs` on for an adapter the spike did not confirm.
- Treating `Ask` as allowed because "the user is watching".
- **Known false refusals (fail closed, by design)**: `is_policy_file` refuses a write to any file whose last component is `config`, `HEAD` or `commondir` (a bare repository's files) or `policy.json`, wherever it is: `src/config`, `docs/HEAD` and `tools/policy.json` are refused `protected_path` although they are ordinary files. This is accepted for alpha (a refused write is reported to the agent and recorded; the user can make the change themselves) and fixed by `protected_writes` (§6) so that a later narrowing of P4-2's list is a visible, reviewed change, made in `classify.rs` for both shell and ACP writes.
- Checking the reviewer rule after the path checks, or only in the reviewer's `PermissionHandler`: `fs/*` never reaches that handler, so the role check in step 2.1 is the only thing that keeps a reviewer from writing through AgentDock.
- Treating a projector rejection after a turn cancel as a broken store: it is an expected race (step 4); stopping the session's fs handling there breaks the next turn.
- **Paths that leave no record** (the contract text P2-8a writes into `acp-capabilities.md` lists the same seven; change both together). Every other request that reaches `ClientFsService::handle`, allowed or refused, gets exactly one `session.client_method_handled`:
  1. A write whose `content` is over 4 MiB: the facade answers `-32602` itself (P4-6a step 4); `ClientFsService` never sees the request.
  2. Requests still queued in the facade when the connection closes: the facade answers each `-32603` "connection closing" (P4-6a step 4); `ClientFsService` never sees them.
  3. A request whose turn has already ended when it is handled (the re-read before executing, step 2): refused "file operation failed", nothing executed.
  4. The session leaves its turn between that re-read and the append (expected race, step 4): refused, nothing recorded; a write already renamed in this window stays on disk unrecorded and is logged at `warn` with its workspace-relative path.
  5. **Store failure** on the append (step 4, second case): refused `IoError`, nothing recorded; a write already renamed stays on disk unrecorded and is logged at `error` with its workspace-relative path.
  6. Every later fs request of that session after a store failure: answered `IoError` without executing and without recording (step 4).
  7. The host crashes (or is killed) after a write's rename and before its append commits: the file is changed and no event says so. Recovery cannot detect it (no record of an intent exists; alpha writes none). Known gap; the agent's own `session.tool_call` events and the worktree diff (P7-1) still show the change.
- With `client_fs` off nothing is advertised and the SDK answers `-32601`: those requests are not "handled" at all and are not recorded either.

## 12. Reviewer checklist

- [ ] Is fs advertised only when `client_fs` is true, and does the SDK still answer `-32601` otherwise?
- [ ] Were the §3 search commands re-run on the current main and every hit updated (every `AdapterConfig` literal including `src-tauri/src/commands.rs`, every exhaustive `match` over `AcpEvent` including P3-5b's `on_event` if it has merged), and does `cargo clippy --workspace --all-targets -- -D warnings` pass?
- [ ] Does every request go through `WorkspaceScope::check` and act only on the returned `ScopedPath`, and is the write re-checked right before the rename?
- [ ] Are secret reads, protected writes, `Ask`, oversize and non-UTF-8 all refused with fixed messages and recorded?
- [ ] Is the event persisted before the agent is answered?
- [ ] Is a write from a `review` session refused with `read_only_session` before any other check, and does a projector rejection caused by a cancelled turn leave later fs requests working?
- [ ] Does the UI state the coverage honestly (agent's own tools are not covered), and does the PR include the spike table?
