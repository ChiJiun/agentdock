# Task packet conventions (read this before any packet)

> **繁中摘要**：所有任務包共用的規則。實作者通常是在擁有者 Linux VM 上操作的模型（能讀 repo、能跑指令），偶爾由 Codex／Claude Code 做 review。本檔規定：任務包 §3 以搜尋指令列出連動修改（實作前與開 PR 前重跑、更新所有命中處；前端可見的值也搜 `src/` 並跑 `npm run typecheck`；clippy 只檢查當前 OS 會編譯的程式碼）、projector 規則查 `events` 表時只看本事件之前的事件（`seq < ev.seq`）、repo 佈局與 crate 依賴方向、Rust 慣例、依賴稽核、測試慣例（Linux 優先，Windows-only 測試交給 `windows-latest` CI）、全域安全不變式、Windows 共通陷阱、基本驗收指令、PR 規則，以及每包固定的 12 節格式。任務包與 ADR／契約矛盾時以 ADR／契約為準。

Status: Proposed (reviewed together with `docs/tasks/`). Date: 2026-11-22. Decisions behind these rules: [ADR-0004](../decisions/0004-rust-primary-backend.md).

A packet only states what is specific to it. Every rule here applies even when a packet does not repeat it.

## 0. How to use a packet

1. Read this file, then the whole packet, then the spec sections listed in the packet's §8.
2. Change only the files listed in §3. If you need to touch anything else, **stop and report**; do not widen the scope. **Rule 10 wins over this rule**: the files rule 10 (a) needs — `src/ipc/contract.ts`, `src/ipc/contract.test.ts` and the IPC fixtures under `src-tauri/tests/fixtures/ipc/` with their Rust and TS tests — are part of the packet's scope and must be listed in §3 (new, or modified with the packet that created them); a packet that finds it needs one that its §3 does not list adds it to §3 in the same PR and says so in the PR description, instead of stopping. **Exception for crate dependencies**: a dependency that the implementation turns out to need may be added to that crate's `Cargo.toml` (and the manifest to the PR's files) without stopping **only** when it is (a) or (b) below **and** breaks none of §2's limits on that crate; otherwise stop and report. Those limits are, in particular: `agentdock-core` does no I/O (no `tokio`, file, network or process crate); `agentdock-process` depends only on `process-wrap`, `windows`, `tokio` and `thiserror`; `agentdock-mock-agent` depends only on `serde_json` (no SDK such as `agent-client-protocol`, no other `agentdock-*` crate). (a) A workspace `agentdock-*` path crate along an edge §2 allows: an edge drawn in §2's "Crate dependency direction" block, or `agentdock-desktop` (`src-tauri`) or `agentdock-orchestrator` depending on any crate drawn below it there. Every other edge (for example `agentdock-core` → anything, `agentdock-store` → `agentdock-acp`, anything → `agentdock-mock-agent`) is a stop-and-report. (b) A third-party crate that main's `Cargo.lock` already resolves, added at a version already in the lock. The PR attaches the `Cargo.lock` diff, and that diff adds no `[[package]]` and no second version of any crate (so a feature that pulls in a new package is not covered; `deny.toml` only warns on `multiple-versions`); `cargo deny check` passes; and the crate is not one that passes only through a per-crate license exception in `deny.toml` (`cssparser`, `cssparser-macros`, `selectors`, `dtoa-short`, `option-ext`, MPL-2.0): such a crate, used directly, always goes through a §9 audit. The PR description lists every addition made under this exception. Any other new third-party crate is still added only from a §9 row marked **needs audit**, with its dependency audit (§4).
3. Write the §6 tests first (they fail), then implement until every §7 command gives the expected result. Run the tests yourself, repeatedly; do not stop at "should pass".
4. If a packet contradicts an ADR or a contract, **the ADR/contract wins**; write the contradiction in the PR description. Do not edit ADRs or contracts.
5. One packet ≈ one PR ≈ at most ~400 changed lines (excluding `Cargo.lock`, `package-lock.json` and test fixtures). Split larger work into the sub-PRs the packet names.
6. **Search-driven §3.** When a packet adds a field, enum variant, event type or error variant to a type that already exists, or changes a hard-coded count, its §3 gives a search command (`rg -n …`) with the hits known when the packet was written; those line numbers are for orientation only and the list is not complete. Re-run every such command on the current main before implementing and again before opening the PR, and update **every** hit (rule 2 covers them). The search scope is always `crates` and `src-tauri` plus every other workspace member on main at that time (`[workspace] members` in the root `Cargo.toml`). When the new value reaches the frontend (an IPC error code, or a schema enum value the UI shows), the scope also includes `src/`, every TS union, `switch` or message table that lists the codes or values of that type gets the new one, and `npm run typecheck` (`tsc --noEmit`, root `package.json`) is part of the acceptance. Values of this kind added by the alpha packets: IPC codes `adapter_forbidden_mode` (P3-10), `option_not_offered` (P4-5a), `reviewer_running` and `unverified_items` (P8-3b, P6-3); schema values `answered` (`ApprovalState`, P2-8b, shown by P4-5a), `safety_stop` (`AttentionReason`, P2-8b) and `read_only_session` (`deny_reason`, P2-8a, shown by P4-6b). The workspace-level `cargo clippy --workspace --all-targets -- -D warnings` of §8 is part of every such packet's acceptance: it compiles every test target and finds missed struct literals and exhaustive `match`es, **but only in the code compiled for the OS it runs on**: `#[cfg(windows)]` code is checked only by the clippy step of the `rust-windows` CI job, so a packet whose hits include `cfg(windows)` code says so in its PR and does not count a Linux clippy run as covering it. Hard-coded counts, string assertions and rules that silently reject a new value are found only by the search.
7. **Projector rules read only the past.** The store inserts an event first and projects it afterwards in the same transaction (`crates/agentdock-store/src/append.rs` 203–226), and `rebuild_projections` (`src/recovery.rs` 263–290) replays into empty projections while the `events` table already holds every later event. So every query a projector rule (`src/projector/*`) runs against the `events` table is bounded by `authority_id = ?` **and** `seq < ?` (the `seq` of the event being applied); "the latest X" is the row with the greatest `seq` inside that bound, never the latest row of the whole table, and "at most one per session" counts only earlier rows. Projection tables need no bound: when `lifecycle::before()` runs they hold the state before the event, except the stamps `route()` has already written for this event (`crates/agentdock-store/src/projector/apply.rs` 79–80 and 252: `tasks.last_seq` / `updated_at`, `sessions.last_seq`), which a rule must not read as "the previous event". A packet that adds such a rule keeps `rebuild_matches_append_for_every_fixture` (P2-8a) passing.
8. **A new Tauri command is registered in three places, and a test checks it.** A packet that adds a `#[tauri::command]` lists in §3: `src-tauri/build.rs` (the name in the `AppManifest` command list), `src-tauri/capabilities/default.json` (`allow-<name with _ replaced by ->`) and the handler registration (`tauri::generate_handler!` in `src-tauri/src/lib.rs`, plus `pub mod <file>;` in the module root `src-tauri/src/commands.rs` for a new `commands/<file>.rs`). If one is missing, Tauri refuses the call at run time and `cargo test` does not notice (P1-2 §11, P3-7 §11). Its §6 adds the name to `COMMANDS` in `src-tauri/tests/command_registration.rs`, whose test `every_command_is_registered` reads the three files with `include_str!` and asserts three set equalities, never a substring search: (1) the quoted names inside `build.rs`'s `.commands(&[..])` equal `COMMANDS`; (2) the `allow-*` entries of the capability's `permissions` array (parsed with `serde_json`), with the `allow-` prefix removed and `-` replaced by `_`, equal `COMMANDS` (other permission entries such as `core:default` are ignored); (3) the items of `generate_handler![..]` in `lib.rs`, split on `,`, trimmed, empty items dropped, each reduced to its last `::` path segment (`commands::startup::startup_status` → `startup_status`), equal `COMMANDS`. The first packet that merges with a new command creates that file, with every command already on main in `COMMANDS`. The module root is `src-tauri/src/commands.rs` (P1-2; P3-7, PR #116, keeps it and adds `commands/startup.rs`): where an older packet writes `src-tauri/src/commands/mod.rs`, it means that file.
9. **Every file §3 modifies exists before the packet starts.** A file listed as modified exists on main, or is created by a packet earlier in the README dependency graph (name that packet next to the path). Otherwise list it as new and define its content (types, commands and their registration, rule 8).
10. **Cross-boundary values, write paths and pauses each name their authority.**
   (a) **One source per value.** A value that crosses a boundary (an IPC string union, an event field value, an error code) names its single authority: a schema `$defs` entry with its line in `docs/contracts/schema/agentdock.schema.json`, or a validator line in `docs/contracts/validate_fixtures.py`; a value that exists only in IPC names the Rust type that serializes it. Rust, TS and test data take the value from that source and never keep a second hand-written list. TS needs literal types, so a schema enum is mirrored once in `src/ipc/contract.ts` as an `as const` array (`export const FS_METHODS = ['fs_read_text_file', 'fs_write_text_file'] as const; export type FsMethod = typeof FS_METHODS[number];`), and `src/ipc/contract.test.ts` reads the schema JSON and asserts set equality for every row of its table (array ↔ JSON pointer into the schema), **and the reverse**: every array `contract.ts` exports appears in that table (the test imports the module namespace and compares its exported array names with the table, so a mirror added without a schema check fails); the first packet that needs a mirrored enum creates both files (new, listed in its §3), later packets add to them. An IPC-only value is mirrored through a shared IPC fixture under `src-tauri/tests/fixtures/ipc/` that the Rust test serializes and the TS test parses (the P1-2 `app_info.json` pattern): for an IPC-only enum the fixture lists every value, the Rust test produces that list through an exhaustive `match` over the enum (a new variant fails to compile until it is listed) and the TS test asserts set equality with its `as const` array. A field whose schema property has a `$ref` uses exactly that definition (e.g. `Interruption.phase` is `ResumePhase`, not `TaskState`). A value that is not IPC (a config-file format, an ACP wire value, a parser's internal type) says so next to it (`// not IPC: …`). Frontend test data uses these arrays, those fixtures or events copied from `docs/contracts/fixtures/*.jsonl`, never a literal typed into the test.
   (b) **Every new event write path names the rule that accepts it**: the validator lines (actor table, required fields) or the lifecycle transition id, and what may or must follow it (an event that is forbidden after it, such as `S14` after a `cancelled` approval). For the alpha harness events these rules are P2-8 §5 (lines 168–180).
   (c) **Every pause that waits for the user names its way out**: the UI entry that shows it (component, and the attention reason or projection field it reads), the command that entry calls, and the resume path (which command, which transition, and what is checked again). The packet that writes the pause has a **"state × UI exit" table**: one row per state or sub-case the user can be in (including "closed the dialog and came back", "the condition was cleared elsewhere" and "the condition changed again"), with columns *what the user sees*, *what they press*, *command*, *resulting transition / state*. Every row offers at least Resume or Cancel; a row without an exit is a blocking defect.
11. **After editing packets, run `python -B -I docs/tasks/lint_packets.py` and fix every violation before committing.** The script (standard library only, compares against `origin/main`, or `--base <ref>`) checks rule 9 (a modified path not on main names a creator whose §3 lists it as new and that is a transitive §2 prerequisite), rule 10 (a) (a Rust `pub enum|struct|type` or TS `export type|enum|interface|const` defined in two packets; a re-export, reuse, extension or mirror marked as such **on the same line** is not a definition, and the few names that may repeat are allow-listed in the script with a reason), the README dependency graph (no cycle, every edge to a later wave, one edge per §2 prerequisite), relative links, and the crate dependency line. **`Crate deps used`**: §3 ends with one line `Crate deps used: <crate>: dep, +dep, dev:dep; <crate>: ...` (`none` for a crate that uses none; `+` = this packet adds it to that crate's `Cargo.toml`, which §3 then lists, only if no earlier packet has; `dev:` = a dev-dependency). The line is a **planning reference, not a complete list**: rule 2's exception lets the implementer add a workspace path crate or a crate already in `Cargo.lock` without stopping, so a packet does not have to list dependencies that are already on main. Only three dependency findings are violations: a third-party crate marked `+` that §9 does not name; one that rule 2 (b) does not cover (not in main's `Cargo.lock`, or one of `deny.toml`'s per-crate license exceptions) and that no §9 line names together with **needs audit** (a line that also says `no separate audit` does not count); and a `+agentdock-*` edge that rule 2 (a) does not allow. A malformed line, or a second one in §3, is an error. Every other dependency finding (a crate §3 changes that the line omits, an entry that is neither on main nor added by this packet or a prerequisite, and the reverse scan for `agentdock_*::` paths and known crate names that the line does not list; a prose line marked `<!-- lint: not a dependency -->` is skipped) is printed as a `warning:` and does not change the exit code. The script prints `<file>:<line>: [<check>] <message>` and exits 1 on any violation or error. Packets that are merged or owned by an open implementation PR are listed in the script's `FROZEN` table and are only read as sources. The script does not replace a reviewer: it checks names and paths, not meaning.

### Packet format (fixed)

Every packet starts with a short **繁中摘要** (Traditional Chinese summary) and then has these sections, in English:

1. Goal and non-goals
2. Prerequisites and parallel work
3. Files
4. Public types and signatures
5. Implementation steps
6. Tests to write first (security-relevant packets include adversarial tests)
7. Acceptance commands and expected results (Linux first; Windows-only items marked)
8. Spec references and porting sources (PR / branch / file / line / SHA)
9. Dependencies (new crates marked **needs audit**)
10. Model tier (honest)
11. Common mistakes and pitfalls
12. Reviewer checklist (for Codex / Claude Code)

## 1. Implementer environment

- **Primary**: Linux VM (Ubuntu 24.04 assumed) with shell, files and git, driven by a model through an MCP. All Rust crates must compile and their cross-platform tests must pass on Linux.
- **Windows**: behaviour that only exists on Windows (Job Objects, `.cmd` shims, junctions, 8.3 names, case-insensitive paths, WebView2, the Tauri installer) is verified by the `windows-latest` job in GitHub Actions (P1-3) or on the owner's Windows machine. Such tests are `#[cfg(windows)]`; the packet marks them **Windows-only** and says how to read the CI result.
- Platform code is split with `#[cfg(windows)]` / `#[cfg(unix)]`. Pure logic that encodes Windows rules (for example lexical path checks) takes the platform as a parameter so Linux runs those tests too.

### Linux VM prerequisites

**Ask the owner before installing any system package.** Proposed commands:

```bash
# Rust (user-level, no sudo)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
# Node.js 22 LTS: use the distribution the owner prefers (nvm, fnm or NodeSource)
# Tauri 2 build dependencies on Ubuntu/Debian (needs sudo; ask first).
# Source: https://v2.tauri.app/start/prerequisites/ (re-check the list before installing)
sudo apt-get update && sudo apt-get install -y \
  libwebkit2gtk-4.1-dev build-essential curl wget file libxdo-dev \
  libssl-dev libayatana-appindicator3-dev librsvg2-dev
# Git >= 2.36 and the GitHub CLI (gh) for P5/P7 packets
git --version; gh --version
```

Packets that only touch crates other than `agentdock-desktop` do not need the Tauri packages.

### Reading Windows CI results

```bash
gh pr checks <PR number> --repo ChiJiun/agentdock          # job list and state
gh run view <run id> --repo ChiJiun/agentdock --log-failed  # failed step logs
```

A Windows-only acceptance item is satisfied only when the `windows-latest` job ran the named test and it passed. A skipped or missing job is not a pass.

## 2. Repository layout (fixed after P1)

```text
Cargo.toml                 # [workspace]; members below
rust-toolchain.toml        # pinned toolchain (P1-1)
deny.toml                  # cargo-deny config (P1-3)
src/                       # existing React/TS frontend (not moved)
src/ipc/                   # typed wrappers for Tauri commands (from P1-2)
src-tauri/                 # Tauri 2 desktop host, package name agentdock-desktop (P1-2)
crates/agentdock-core/     # pure data types, state machine, canonical hash, attention, redaction (no I/O)
crates/agentdock-store/    # SQLite event store, migrations, projections, recovery, artifacts
crates/agentdock-process/  # child process supervision (Windows Job Object, env allow-list, stderr drain); used by agents and checks (P3-2)
crates/agentdock-acp/      # ACP facade, line framing, adapter config
crates/agentdock-mock-agent/  # mock ACP agent binary (tests only, never shipped)
crates/agentdock-policy/   # path scope, operation classification, approval rules
crates/agentdock-integrations/ # git, worktrees, read-only GitHub, controlled check runner
crates/agentdock-orchestrator/ # application layer wiring store/acp/policy/integrations
docs/contracts/            # ADR-0003 contracts (merged to main as c9e33cf)
```

Crate dependency direction (downwards only, no cycles):

```text
agentdock-desktop → agentdock-orchestrator → { agentdock-store, agentdock-acp, agentdock-policy, agentdock-integrations } → agentdock-core
agentdock-acp, agentdock-integrations → agentdock-process (depends only on process-wrap, windows, tokio, thiserror; callers redact stderr)
agentdock-integrations → agentdock-policy (ScopedPath)
agentdock-mock-agent → serde_json only (raw NDJSON; no SDK, no other agentdock crate; see P3-3)
```

`docs/architecture.md` lines 40–47 name modules `apps/desktop`, `crates/core` etc. The packets use Tauri's default `src-tauri/` and an `agentdock-*` prefix (avoids clashing with `std`/`core`, frontend stays in place). This deliberate deviation is listed under "Existing document issues" in `README.md`.

## 3. Rust conventions

- Edition 2021. Every crate root starts with `#![forbid(unsafe_code)]`. P3-2 uses `process-wrap` (unsafe stays inside that crate), so AgentDock code needs no unsafe. The only exception is if spike S2 rejects `process-wrap` and a custom spawner is written: that module then uses `#![deny(unsafe_code)]` with per-site `#[allow(unsafe_code)]` and `// SAFETY:` comments, and you must stop and report first.
- No `unwrap()` / `expect()` / `panic!()` in non-test code (`#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]` at non-test crate roots). Tests may use them.
- Errors: one `pub enum Error` per crate (`thiserror`), `pub type Result<T> = std::result::Result<T, Error>;`. Error messages never contain environment values, tokens or secrets from command lines.
- Serialization: JSON keys and enum values are `snake_case` (contracts README "Naming rules"). Optional fields are `Option<T>` + `#[serde(default, skip_serializing_if = "Option::is_none")]`; **never emit `null`**. Do not use `deny_unknown_fields` on read paths.
- IDs are newtypes (`TaskId(String)` …) validated as `<prefix>_` + 26 Crockford base32 chars; APIs never take a bare `String` id.
- Time: RFC 3339 UTC with exactly 3 fractional digits and `Z` (e.g. `2026-11-17T02:00:07.000Z`), via `agentdock_core::time::Timestamp` (P2-1).
- Async: `tokio`. Blocking SQLite calls run on a dedicated thread or `spawn_blocking`; never hold a `rusqlite::Connection` across long async work.
- Never run anything through a shell (`cmd /C`, `sh -c`, `powershell -Command`). Every external program is "absolute path + argument vector".

## 4. Dependency rules

- Only crates listed in a packet's §9 may be added, except those §0 rule 2's exception allows (a workspace path crate along an allowed edge, or a crate already in `Cargo.lock` under the conditions of rule 2 (b)), and only within §2's per-crate limits. **needs audit** means: you may add it to finish the task, but the PR must include a `cargo tree -e normal -p <crate>` summary, the license, and the `cargo deny check` result (after P1-3) for the owner to approve. Do not substitute other crates; stop and report instead.
- Exact versions (`=x.y.z`) only for crates ADR-0002 requires pinning (`agent-client-protocol`, `process-wrap`, `win32job`); others use normal semver locked by `Cargo.lock`. Always commit `Cargo.lock`.
- §9 versions are the latest stable on crates.io as of 2026-11-22. If a newer patch/minor exists when you implement, use it and say so in the PR.
- Never copy third-party source (AGENTS.md). If needed, follow ADR-0002 "Acceptance rules for future copy PRs" and stop and report first. No AGPL (Forge) code.

## 5. Test conventions

- Unit tests in `#[cfg(test)] mod tests`; tests needing the filesystem or child processes in `crates/<crate>/tests/*.rs`.
- Temporary directories must contain a space and CJK characters (ADR-0002 WT-4): `tempfile::Builder::new().prefix("agent dock 測試-")`.
- Windows-only tests: `#[cfg(windows)]` on the test function, listed in the packet's §7 under **Windows-only (CI)**.
- Tests that need a real Claude Code / Codex or the network: `#[ignore = "needs real agent; set AGENTDOCK_REAL_AGENT_E2E=1"]` and re-check the variable inside. **List every ignored test in the PR description with the commit where it last passed** (ADR-0002 X-4: skipped is not green).
- Security packets include adversarial tests (path escape, approval bypass, replay, crash recovery); §6 lists the minimum.
- Never put real secrets in tests or fixtures; use obvious fakes such as `ghp_` + 36 × `0` or `sk-ant-` + a fixed fake string.

## 6. Global safety invariants (no packet may break them)

1. **Agent text never authorizes anything.** Only `user` or `policy` actors approve/deny; only orchestrator/integration write operation or check results (ADR-0003 §6; `docs/contracts/checkpoint-and-replay.md` Rule 11). *Note 2026-12-18: automatic approvals of the `skip_confirmations` mode are actor `policy` with `approval_mode`, rule id `builtin.mode.skip_confirmations` or the `ui.auto.*` / user-written Allow rule that approved the request, never `user` ([ADR-0007](../decisions/0007-approval-modes.md) §3).*
2. **Persist before acting.** Events that authorize a side effect are committed before the effect (`persist_then_act`); state changes are committed before the UI is told (`persist_then_report`).
3. **No automatic replay of non-repeatable operations after a crash** (push, PR, merge, delete, destructive command).
4. **Every path goes through the `agentdock-policy` scope check** (P4-1) before it is read, written or used as a child cwd; no hand-written `starts_with` comparisons.
5. **Child process environments use an allow-list**; never inherit the whole environment. Variables that retarget Git/GitHub (`GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GH_HOST`, `GH_REPO` …) are removed. Exception (owner decision 2026-12-16, P9-4): the hash-verified AgentDock installer launched by `update_install` inherits AgentDock's own environment minus the Git/GitHub retargeting variables, because NSIS `/R` relaunches the app with the installer's environment; see P9-4 §11.
6. **Never read, log or return** `.env`, credentials, SSH private keys or tokens. Redact before writing events (P2-7).
7. **Never claim what is not true**: no subscription quota display; when an agent runs in its own bypass/full-access mode the UI says "Policy not enforced" (`docs/ux/states-and-indicators.md` §9); an external session is called reattachable only when its capability says so.
8. No automatic merge, force push, branch or worktree deletion; these are single operations a user explicitly approves, and alpha implements no merge. *Note 2026-12-18 (ADR-0007 approval modes, ADR-0008 workflow profiles; they are added by PR #262 and PR #263, and a reference to the one that is not merged yet points to that PR): the default is per-operation human approval. In the `skip_confirmations` approval mode the user's advance authorization stands in for the per-request card on AgentDock's own host operations (branch and worktree deletion: owner decision 2, "no exception", P4-8 §1; merge: P4-8 D10, a coordinator decision, and alpha has no merge) and on the agent's own permission requests for force push (owner decision O8), branch deletion and destructive commands (owner decision 2) (ADR-0007 §4); each is recorded as `approval.resolved{actor: policy, approval_mode}`. AgentDock's own guarded `default_branch_push` needs a person in every mode (X1), and AgentDock tries to show a card for its own cleanup of a terminal task (P4-8 D11, a coordinator decision, best effort). In skip mode the agent can do anything its runtime can do. AgentDock's refusal rules (structural denials, control files, the user's hand-written Deny rules, a card when AgentDock cannot see clearly, `policy.json` change detection) are best effort and are not guaranteed to stop any particular operation. (Owner direction 2026-12-19, ADR-0007 §4.) AgentDock's own pushes are fast-forward only (P7-2); the force push that skip mode approves is the agent's. `default_branch_push` (tier 0, `direct_push_allowed` only, ADR-0008) is a user-approved fast-forward push of the tested commit; it is neither a merge nor a force push.*

## 7. Windows pitfalls (check in every packet)

- Paths are case-insensitive: canonicalize, then compare case-insensitively (ADR-0002 WT-9). `std::fs::canonicalize` returns verbatim `\\?\C:\...`; use `dunce` for display and for external programs, but **compare** in one consistent form.
- `.cmd` / `.bat` shims (every npm-installed agent) cannot be started without `cmd.exe`, and going through `cmd.exe` brings argument-escaping bugs (BatBadBut class). Only P3-2/P3-6 decide how agents start; no other packet starts a `.cmd`.
- GUI processes must start children with `CREATE_NO_WINDOW` or a console window flashes.
- Open files cannot be deleted or renamed (antivirus, indexer, a running agent); on failure re-read the state and report it truthfully (ADR-0002 WT-6).
- Long paths: worktree paths may exceed 260 chars; cover it in tests.
- Line endings: Git may have `core.autocrlf`; tests that compare file contents pin `.gitattributes` or pass `-c core.autocrlf=false`.
- Junctions and symlinks are potential escapes. Creating symlinks on Windows needs Developer Mode or admin; tests fall back to junctions rather than silently skipping.
- Debug builds have a 1 MB main-thread stack (ADR-0002 X-2): recursive parsers and deep JSON need depth limits.
- `taskkill /T /F` misses grandchildren that left the tree; use Job Objects (P3-2).

## 8. Baseline acceptance commands (every packet; packets may add more)

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
npm run typecheck
npm test
npm run build
```

`cargo` commands apply from P1-1 on. Rust-only packets still run the three frontend commands to show nothing broke. Then push and confirm the required CI check `check` and the `windows-latest` job pass (§1).

## 9. PR rules

- Branch: `feat/<packet id in lower case>-<short name>`, e.g. `feat/p2-4-sqlite-store`. PRs target `main` only; never push to another PR's branch.
- `main` is protected ("Protect main"): squash merge only, linear history, required check `check`. If the branch falls behind `main`, sync with a normal merge (no force push).
- Commit messages, PR title and description in Traditional Chinese (Taiwan); code identifiers and comments in English.
- PR description sections:
  1. What changed and why (cite the packet id).
  2. Files and highlights.
  3. How it was verified, with real command output summaries (write "not run" and why when applicable), including the Windows CI job result.
  4. What is not verified (including `#[ignore]` tests and the commit where they last passed).
  5. New dependencies and audit data (§4).
  6. Reviewer focus notes (self-contained, ready to paste to another model: files and lines to inspect, uncertain decisions, edge cases, questions for the reviewer). Include the packet's §12 checklist.
- No auto-merge, no force push; merging follows the owner's review process.
