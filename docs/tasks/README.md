# AgentDock alpha task packets

> **繁中摘要**：這裡是 v0.1.0-alpha（P1–P9）的實作任務包，目標是讓能力較弱的模型（通常是透過 MCP 操作擁有者 Linux VM 的模型）照著做就能一次完成，再由 Codex／Claude Code 依每包的 §12 檢查清單 review。先讀 [CONVENTIONS.md](CONVENTIONS.md)（共用規則、12 節格式、Linux 前置套件、Windows CI 判讀）與 [ADR-0004](../decisions/0004-rust-primary-backend.md)（後端全 Rust、Node PR 只當行為參考）。本檔列出：任務包總覽與模型等級、依賴圖與平行化建議、#51 alpha gate 對照、尚未涵蓋的項目、待擁有者決定的問題、既有文件問題，以及 V1 待寫清單。行號：2026-12-03 harness PR 新增與修改的內容一律以 main `3584f3a` 為準（先前在 `bc75159` 查到的行號，所在檔案到 `3584f3a` 都沒變動，所以相同），其餘原始任務包以 main `c9e33cf` 為準；引用其他 commit（如 #112 head）的行會在旁邊標明。

Status: Proposed. Date: 2026-11-22. Scope: alpha only (issue #51 gates). Line numbers: the packets and edits of the 2026-12-03 harness PR (P2-8, P3-9, P3-10, P4-5, P4-6, P5-4, P6-3 and the harness edits of P4-3, P4-4, P6-1, P8-3, P9-2, CONVENTIONS and this file) refer to main `3584f3a` (lines first checked at `bc75159` lie in files that did not change between `bc75159` and `3584f3a`, so they are the same; `git diff --stat bc75159 3584f3a` lists only P3-5b's files and the store's `lib.rs`, whose `MIGRATIONS` line is cited at `3584f3a`); the rest of the original packets refer to main `c9e33cf`; a line that cites another commit (e.g. #112's head) says so next to it.

## How to use

1. Read [CONVENTIONS.md](CONVENTIONS.md) first: fixed 12-section format, repo layout, safety invariants, Linux prerequisites (ask the owner before installing system packages), how to read Windows CI results.
2. Pick a packet whose prerequisites are merged (see the graph below). One packet (or named sub-PR such as P3-5a) = one PR.
3. Implement test-first; run every §7 command yourself. Windows-only items are satisfied only by a passing `windows-latest` job that actually ran the named test.
4. Reviewers (Codex / Claude Code) use the packet's §12 checklist plus CONVENTIONS §6 invariants.
5. If a packet contradicts an ADR or contract, the ADR/contract wins; write the contradiction in the PR.
6. After editing any packet or this README, run `python -B -I docs/tasks/lint_packets.py`; it must report 0 violations (CONVENTIONS §0 rule 11). It is not in CI yet.

## Packet index

Tier: **S** = standard model is enough; **S/R** = standard model implements, strong model reviews; **St** = strong model implements and reviews.

| Packet | Title | Issues | Gates | Tier |
| --- | --- | --- | --- | --- |
| [P1-1](P1-1-cargo-workspace.md) | Cargo workspace, toolchain, lints | #4 | G1 | S |
| [P1-2](P1-2-tauri-shell-ipc.md) | Tauri 2 shell, CSP, capability, typed IPC | #4 | G1 | S (CSP/capability reviewed once by strong) |
| [P1-3](P1-3-windows-ci.md) | Rust CI on Linux and Windows, cargo-deny | #4, #41, #55 | G1 | S |
| [P2-1](P2-1-core-ids-envelope.md) | Core IDs, enums, canonical hash, envelope | #7, #3 | G3 | S |
| [P2-2](P2-2-core-payloads.md) | Typed payloads and schema rules | #7, #3 | G3 | S (rule table reviewed by strong) |
| [P2-3](P2-3-state-machine-guards.md) | Task/session state machines | #7, #3 | G3, G8 | S/R |
| [P2-4](P2-4-sqlite-event-store.md) | SQLite event store | #7 | G3, G8 | St |
| [P2-5](P2-5-projections-conformance.md) | Projections, invariants, fixture conformance | #7, #3, #8 | G3, G7, G8 | St |
| [P2-6](P2-6-crash-recovery.md) | Startup crash recovery | #7, #8 | G3, G8 | St |
| [P2-7](P2-7-redaction-bounds.md) | Redaction and length bounds | #7, #8 | G3, G2 | S (rule table reviewed by strong) |
| [P2-8](P2-8-contract-harness-additions.md) | Contract additions for the harness borrowings (a: config snapshot + fs record, b: questions + safety stops, c: review verdict + T28 user-only + acceptance) | #7, #8, #10 | G3, G7 | St |
| [P3-1](P3-1-acp-line-framing.md) | ACP crate, line framing, spike S1 | #6 | G2 | S |
| [P3-2](P3-2-process-supervisor-windows.md) | Process supervision (Job Object / process group) | #6, #8 | G2, G8 | St |
| [P3-3](P3-3-mock-acp-agent.md) | Mock ACP agent | #6 | G2, G8 | S |
| [P3-4](P3-4-acp-client-facade.md) | ACP client facade | #6 | G2 | St |
| [P3-5](P3-5-session-runtime.md) | Session runtime (a: output governance, b: runtime) | #6, #7 | G2, G3 | a: S; b: St |
| [P3-6](P3-6-adapter-registry-real-agents.md) | Adapter config, Claude/Codex, opt-in E2E | #6, #42 | G2 | S (E2E by a human) |
| [P3-7](P3-7-desktop-app-state.md) | Desktop app state, recovery before commands | #14, #15 | G1, G3, G8 | S/R |
| [P3-8](P3-8-grok-gemini-adapters.md) | Grok Build and Gemini CLI adapters (registry entries, discovery, opt-in E2E) | #6, #42 | G2 (extension) | S (E2E by a human) |
| [P3-9](P3-9-workspace-trust-gate.md) | Workspace trust gate before launching agents on project-level agent config | #8, #6 | G7 | St |
| [P3-10](P3-10-session-config-snapshot.md) | Session launch snapshot and explicit permission mode (a: ACP modes/config options, b: snapshot events and badge) | #6, #7 | G2, G3, G7 | a: S; b: S/R |
| [P4-1](P4-1-workspace-path-scope.md) | Workspace path scope | #8 | G7 | St |
| [P4-2](P4-2-operation-classification.md) | Operation classification | #8 | G7 | St |
| [P4-3](P4-3-approval-engine.md) | Approval engine (a: ACP permissions, b: `execute_guarded`) | #8, #10 | G5, G7, G8 | St |
| [P4-4](P4-4-approval-ui.md) | Approval UI | #8, #9 | G5, G7 | S |
| [P4-5](P4-5-permission-options-and-denial-limit.md) | Permission options verbatim, questions recorded as answers (a), denial limit circuit breaker (b) | #8, #15 | G5, G7 | St |
| [P4-6](P4-6-acp-client-fs.md) | ACP client `fs/*` executed in Rust inside the workspace scope (a: spike + facade, b: execution + record + disclosure) | #8 | G7 | St |
| [P5-1](P5-1-git-cli-wrapper.md) | Git CLI wrapper | #9 | G4, G5 | S |
| [P5-2](P5-2-worktree-create.md) | Create task worktree | #9 | G4 | St |
| [P5-3](P5-3-worktree-reconcile-scope.md) | Worktree probe and per-task scope | #9, #8 | G4, G7, G3 | St |
| [P5-4](P5-4-windows-environment-check.md) | Windows environment check (Git for Windows, shells, platform-limited checks; read-only) | #6, #10 | G1 | S |
| [P6-1](P6-1-check-runner.md) | Controlled check runner (a: runner, b: events) | #10, #47 | G6, G8 | a: S; b: S/R |
| [P6-2](P6-2-check-ui.md) | Checks tab | #10, #2 | G6 | S |
| [P6-3](P6-3-acceptance-checklist.md) | Acceptance checklist (JSON, items start failing, user flips in alpha) | #10, #47 | G6 | S/R |
| [P7-1](P7-1-git-status-diff.md) | Git status and diff (a: backend, b: Changes tab) | #9, #2 | G5 | S |
| [P7-2](P7-2-commit-push-pr.md) | Commit, push, create PR (a: commit/push, b: PR) | #10, #9, #8 | G5, G7, G8 | St |
| [P7-3](P7-3-github-readonly-evidence.md) | GitHub CLI wrapper, read-only evidence | #10, #15 | G5, G6 | S/R |
| [P8-1](P8-1-attention.md) | Attention items | #7, #36, #15 | G3, G8 | S |
| [P8-2](P8-2-sentinel-ui.md) | Session Sentinel UI | #7, #36, #2 | G3, G8 | S |
| [P8-3](P8-3-orchestrator-local-phases.md) | Orchestrator, local phases | #10, #9, #6, #15 | G2, G3, G4, G6, G8 | St |
| [P8-4](P8-4-pr-ci-gates.md) | PR and CI phases, no merge | #10, #15 | G5, G6, G8 | St |
| [P9-1](P9-1-release-packaging.md) | v0.1.0-alpha release packaging | #51, #41, #55 | G1, G9 | S |
| [P9-2](P9-2-alpha-dogfood-log.md) | Alpha dogfood log | #51 | G8, self-hosting | S |

Honest note on tiers: "S" means the packet's rules are fully tabulated, not that the area is trivial. Every packet touching process lifetime, event ordering, approvals or Git writes is **St**; do not downgrade it to save cost.

### Harness borrowings added to alpha (owner decision, 2026-12-03)

Eight items from the owner's research report (untracked `reports/大廠內部 coding harness 設計.md`, lines 112–119) joined the alpha scope. Packets that are merged or in progress were not edited; the work went into new packets, plus small edits to packets that have not started (P4-3, P4-4, P6-1, P8-3). Every contract change is in P2-8 (same pattern as PR #108: schema, Rust payload rule, validator mutation, fixture, store rejection test).

| # | Item | Packets |
| --- | --- | --- |
| 1 | Workspace trust gate before an agent reads project-level agent config | P3-9 (gate), P8-3a (called before every launch; refusal = safety pause), P2-8b (`workspace_trust_required`) |
| 2 | Session launch snapshot; explicit permission mode; unknown recorded as unknown; never touch effort | P3-10, P2-8a (`session.config_reported`) |
| 3 | A permission request may be a question; options shown verbatim; an answer is never recorded as approval | P4-5a (options verbatim for every adapter; question detection is an adapter opt-in, off for all alpha adapters), P2-8b (`request_kind`, option `name`, `answered`), P4-4 (button row kept swappable) |
| 4 | Denial limit: 3 consecutive / 20 total → pause and "needs you"; unattended session ends | P4-5b, P2-8b (`session.denial_limit_reached`, `denial_limit_reached`, `safety_stop`), P8-3a (`PhaseExit::SafetyPause`), P8-3b (single writer of a tripped reviewer's verdict) |
| 5 | AI review verdict and human approval are different event types; AI "mergeable" never satisfies approval | P2-8c (`session.review_verdict_recorded`, T28 user-only), P8-3b (writes it; UI never shows it as approval) |
| 6 | ACP `fs` executed by the Rust backend inside the workspace scope; coverage disclosed; adapter usage verified by a spike | P4-6 (`terminal/*` stays V1), P2-8a (`session.client_method_handled`), P4-3 (non-goal updated) |
| 7 | Windows environment check; Linux-only verifiers marked; never install anything | P5-4, P6-1 (`CheckDef.platforms`) |
| 8 | Acceptance checklist JSON, items start failing, only AgentDock checks or a human flip them, agents only claim | P6-3 (format, rules, user flips), P2-8c (`task.acceptance_recorded`), P8-3b (T28/T29 guard); automatic verification is V1 |

## Dependency graph

Arrows point from prerequisite to dependent. Sub-PRs (a/b) are shown where they matter.

```mermaid
graph LR
  P1_1[P1-1] --> P1_2[P1-2]
  P1_1 --> P1_3[P1-3]
  P1_1 --> P2_1[P2-1]
  P1_1 --> P3_1[P3-1]
  P1_1 --> P3_2[P3-2]
  P1_1 --> P3_3[P3-3]
  P1_1 --> P4_1[P4-1]
  P2_1 --> P2_2[P2-2]
  P2_1 --> P2_3[P2-3]
  P2_1 --> P2_7[P2-7]
  P2_2 --> P2_4[P2-4]
  P2_2 --> P2_5[P2-5]
  P2_3 --> P2_5
  P2_4 --> P2_5
  P2_5 --> P2_6[P2-6]
  P3_1 --> P3_4[P3-4]
  P3_2 --> P3_4
  P3_3 --> P3_4
  P2_7 --> P3_5a[P3-5a]
  P3_5a --> P3_5b[P3-5b]
  P3_4 --> P3_5b
  P2_5 --> P3_5b
  P3_4 --> P3_6[P3-6]
  P3_6 --> P3_8[P3-8]
  P1_2 --> P3_7[P3-7]
  P2_6 --> P3_7
  P3_5b --> P3_7
  P4_1 --> P4_2[P4-2]
  P4_2 --> P4_3a[P4-3a]
  P3_7 --> P4_3a
  P2_8b --> P4_3a
  P4_3a --> P4_3b[P4-3b]
  P4_3a --> P4_4[P4-4]
  P4_1 --> P5_1[P5-1]
  P2_7 --> P5_1
  P5_1 --> P5_2[P5-2]
  P5_2 --> P5_3[P5-3]
  P3_2 --> P6_1a[P6-1a]
  P5_1 --> P6_1a
  P6_1a --> P6_1b[P6-1b]
  P5_3 --> P6_1b
  P6_1b --> P6_2[P6-2]
  P5_3 --> P7_1a[P7-1a]
  P3_7 --> P7_1a
  P7_1a --> P7_1b[P7-1b]
  P3_2 --> P7_3[P7-3]
  P5_1 --> P7_3
  P4_3b --> P7_2a[P7-2a]
  P7_1a --> P7_2a
  P7_2a --> P7_2b[P7-2b]
  P7_3 --> P7_2b
  P2_5 --> P8_1[P8-1]
  P3_7 --> P8_1
  P8_1 --> P8_2[P8-2]
  P4_4 --> P8_2
  P6_2 --> P8_2
  P7_1b --> P8_2
  P3_6 --> P8_3[P8-3]
  P4_3a --> P8_3
  P6_1b --> P8_3
  P7_2a --> P8_3
  P7_3 --> P8_3
  P8_3 --> P8_4[P8-4]
  P7_2b --> P8_4
  P1_3 --> P9_1[P9-1]
  P3_7 --> P9_1
  P8_3 --> P9_2[P9-2]
  P2_5 --> P2_8a[P2-8a]
  P2_8a --> P2_8b[P2-8b]
  P2_8b --> P2_8c[P2-8c]
  P4_1 --> P3_9[P3-9]
  P3_7 --> P3_9
  P3_4 --> P3_10a[P3-10a]
  P3_8 --> P3_10a
  P3_10a --> P3_10b[P3-10b]
  P3_5b --> P3_10b
  P2_8a --> P3_10b
  P3_7 --> P3_10b
  P4_3a --> P4_5a[P4-5a]
  P4_4 --> P4_5a
  P2_8b --> P4_5a
  P4_5a --> P4_5b[P4-5b]
  P8_3 --> P4_5b
  P3_6 --> P4_6a[P4-6a]
  P4_6a --> P4_6b[P4-6b]
  P3_5b --> P4_6b
  P3_5b --> P4_6a
  P2_8a --> P4_6b
  P3_9 --> P4_6b
  P3_10b --> P4_6b
  P5_1 --> P5_4[P5-4]
  P3_7 --> P5_4
  P6_1a --> P5_4
  P2_8c --> P6_3[P6-3]
  P6_1a --> P6_3
  P3_7 --> P6_3
  P3_9 --> P8_3
  P2_8b --> P8_3
  P2_8c --> P8_3
  P6_3 --> P8_3
  P2_2 --> P2_8a
  P2_3 --> P2_8a
  P3_3 --> P3_10a
  P2_5 --> P3_10b
  P2_5 --> P4_3a
  P2_6 --> P4_3a
  P3_5b --> P4_3a
  P1_2 --> P4_4
  P4_2 --> P4_5a
  P2_8b --> P4_5b
  P3_3 --> P4_6a
  P3_4 --> P4_6a
  P4_1 --> P4_6b
  P4_2 --> P4_6b
  P4_1 --> P5_3
  P3_6 --> P5_4
  P4_1 --> P6_1a
  P2_4 --> P6_1b
  P2_6 --> P6_1b
  P2_7 --> P6_1b
  P3_5b --> P6_1b
  P1_2 --> P6_2
  P2_5 --> P6_2
  P3_7 --> P6_2
  P5_1 --> P7_1a
  P1_2 --> P7_1b
  P2_5 --> P7_2a
  P5_1 --> P7_2a
  P5_3 --> P7_2a
  P2_3 --> P8_3
  P2_5 --> P8_3
  P2_6 --> P8_3
  P3_5b --> P8_3
  P3_7 --> P8_3
  P5_2 --> P8_3
  P5_3 --> P8_3
  P7_1a --> P8_3
  P6_1b --> P8_4
  P6_2 --> P8_4
  P7_2a --> P8_4
  P7_3 --> P8_4
  P1_2 --> P9_1
  P2_2 --> P9_2
  P2_4 --> P9_2
  P3_7 --> P9_2
```

The graph has exactly one edge per prerequisite in each packet's §2 (`docs/tasks/lint_packets.py` check `graph`, CONVENTIONS §0 rule 11): when a §2 changes, the graph changes in the same PR. `P8_3` stands for both sub-PRs: P3-9 and P2-8b gate P8-3a; P2-8c and P6-3 gate P8-3b; P4-5b needs P8-3a.

## Parallelization

Waves of packets that can be worked on at the same time once the previous wave is merged. Within a wave, packets touch different crates or files; where two touch the same frontend files (`App.tsx`, `messages.ts`), the later PR resolves adjacent-line conflicts only.

| Wave | Packets | Notes |
| --- | --- | --- |
| 1 | P1-1 | everything depends on the workspace |
| 2 | P1-2, P1-3, P2-1, P3-1, P3-2, P3-3, P4-1 | seven independent tracks |
| 3 | P2-2, P2-3, P2-7, P3-4 (after P3-1..3), P4-2 | |
| 4 | P2-4, P3-5a, P3-6, P5-1 | P5-1 needs P2-7 |
| 5 | P2-5, P5-2, P6-1a, P7-3, P3-8 | P2-5 is the bottleneck for the store side; P3-8 needs only P3-6 and runs in parallel with P3-5, P3-7 and P4-* |
| 6 | P2-6, P3-5b, P5-3, P3-10a | |
| 6a | P2-8a | the three P2-8 sub-PRs are **sequential** (rows 6a → 6b → 6c): each edits the schema, the validator and fixture 14 on top of the previous one, so each starts only after the previous one is merged; they run beside waves 6–7 |
| 6b | P2-8b | after P2-8a is merged |
| 6c | P2-8c | after P2-8b is merged |
| 7 | P3-7, P4-6a | P3-7 joins store, recovery and runtime in the desktop app; P4-6a starts with the real-agent spike and needs P3-5b (merged at `3584f3a`) for the `on_event` arm and `ClientOptions` |
| 8 | P4-3a, P6-1b, P7-1a, P8-1, P3-9, P5-4, P6-3, P3-10b | P3-10b needs P3-7 for its `session_config` command |
| 9 | P4-3b, P4-4, P6-2, P7-1b, P4-6b | |
| 10 | P7-2a, P8-2 (partial), P4-5a | |
| 11 | P7-2b, P8-3a | P8-3a also needs P3-9 and P2-8b |
| 12 | P8-3b, P8-4, P9-2, P4-5b | P8-3b also needs P2-8c and P6-3. P4-5b and P8-3b both edit `crates/agentdock-orchestrator/src/tasks/mod.rs`: merge one, rebase the other; the second to merge also adds the end-to-end test `reviewer_denial_limit_through_hook` (P8-3 §6) |
| 13 | P9-1 (workflow can land earlier; release after P8) | |

Critical path: P1-1 → P2-1 → P2-2 → P2-4 → P2-5 → P2-6 → P3-7 → P4-3a → P4-3b → P7-2a → P7-2b → P8-4 → P9-1. Strong-model capacity should go here first.

The 2026-12-03 additions do not lengthen it: each new packet has at least one wave of slack (P3-9 wave 8 → P8-3a wave 11; P6-3 wave 8 → P8-3b wave 12; P4-5b in wave 12 runs beside P8-4). Two can still become critical if they slip: the P2-8 contract sub-PRs are sequential and gate P8-3a (P2-8b) and P8-3b (P2-8c), and P3-9 gates P8-3a. Schedule them early, with strong-model capacity. The release (P9-1) now also waits for P3-10b, P4-5b, P4-6b, P5-4 and P6-3.

### Shared files

**Search-driven §3 (harness packets, 2026-12-03; CONVENTIONS §0 rule 6).** P2-8, P3-9, P3-10, P4-5, P4-6, P5-4, P6-1, P6-3 and P8-3 give every ripple change (a new field, enum variant, event type, error variant, hard-coded count or migration) as a search command plus the hits known when the packet was written (line numbers at main `3584f3a`, see "Status" at the top). The hand-written hit lists are not complete and go stale while several PRs run in parallel: re-run each command on the current main before implementing and before opening the PR, over `crates`, `src-tauri` and every other workspace member, and update every hit. `src-tauri` is a workspace member on main and is searched like the crates; a value the frontend sees (IPC error code, schema enum shown in the UI) is also searched in `src/` and checked with `npm run typecheck`. Acceptance always includes `cargo clippy --workspace --all-targets -- -D warnings`, which checks only the code compiled for the OS it runs on (`cfg(windows)` code: the `rust-windows` CI clippy step). Projector rules that query the `events` table read only events before the one being applied (`seq < ?`, CONVENTIONS §0 rule 7).

Files more than one packet changes (merge one, rebase the other; re-run the searches after the rebase):

- **Store migrations**: P2-8b (`approvals.request_kind` and `approvals.refusal`, one migration), P3-10b (session snapshot columns) and P6-3 (`tasks.acceptance_json`), and P8-1b (attention columns; its §3 still names the wrong directory, see "Existing document issues"), each add `crates/agentdock-store/src/migrations/000N_*.sql` and a row in `MIGRATIONS` (`crates/agentdock-store/src/lib.rs` line 93 on main `3584f3a`), taking the next free number when they merge. The **first** of them also makes the tests that assume the newest version is 1 version-agnostic: `rg -n "MIGRATIONS\[0\]|user_version|version, 2|pre-v2|supported, 1" crates src-tauri` (known: `crates/agentdock-store/tests/lock_and_migrate.rs` 114–121 `v1_v2`, 212 `pre-v2`, 214, 217, 226, 254, 270 version asserts, 293 `supported == 1`; `src/projector/lifecycle.rs` 1388, the unit-test helper that builds the schema from `MIGRATIONS[0]` only).
- **`AdapterConfig`** (`crates/agentdock-acp/src/adapters.rs` line 144): P3-10a (`permission_mode`), P4-5a (`question_requests`) and P4-6a (`client_fs`) each add a field. `rg -n "AdapterConfig \{" crates src-tauri`: every struct literal gets the new field (known: `adapters.rs` 328 and 527, `adapters/discover.rs` 187, `tests/adapters_config.rs` 44, `src-tauri/src/commands.rs` 220 and 242 on main `bba2620`).
- **`AdapterError`** (`adapters.rs` line 205): P3-10a adds `ForbiddenMode`. `rg -n "AdapterError::" crates src-tauri`: every exhaustive `match` gets an arm (known: `src-tauri/src/commands.rs` 75–87 on main `bba2620`, `adapter_error`, which maps each variant to a stable IPC error code).
- **`crates/agentdock-store/src/projector/apply.rs`**: P2-8 puts the five new event types in the "no projection row" arm; P3-10b and P6-3 move theirs into their own arms (`rg -n "EventBody::" crates/agentdock-store/src/projector/apply.rs`).
- **Mock agent** (`crates/agentdock-mock-agent/src/scenarios.rs`, `README.md`): P3-10a, P4-3a (`ASK-QUESTION`), P4-5a, P4-5b, P4-6a (and the second of P4-5b / P8-3b, and the second of P4-5a / P8-3b for `REVIEWER-ASK-QUESTION`) add scenarios or `scripted` directives. `rg -n "Scenario::|every_listed_scenario_parses" crates/agentdock-mock-agent`: a new scenario needs the `Scenario` enum, `parse`, `dispatch`, `main.rs` when it exits early, and the `every_listed_scenario_parses` list.
- **`crates/agentdock-orchestrator/src/tasks/mod.rs`**: P4-5b and P8-3b (wave 12).
- **Crate manifests** (CONVENTIONS §0 rule 11; each packet's §3 `Crate deps used` line, `+` = added by that packet; the line is a planning reference, and a workspace path crate or a crate already in `Cargo.lock` that a packet missed is added under CONVENTIONS §0 rule 2's exception, within its conditions (allowed edges, no new `Cargo.lock` package or version, §2's per-crate limits), and listed in the PR). On main `bba2620` `crates/agentdock-orchestrator/Cargo.toml` has neither `agentdock-policy`, `agentdock-integrations` nor `serde`, `src-tauri/Cargo.toml` has neither `agentdock-orchestrator`, `agentdock-policy` nor `agentdock-integrations`, and `crates/agentdock-integrations/Cargo.toml` has no `serde`, `serde_json`, `tokio-util` or `dunce`. The packets that need one each add it **only if no earlier packet has** (the first to merge adds it; the others then change nothing in that manifest):
  - `agentdock-orchestrator` → `agentdock-policy`: P3-9, P4-3a (P4-5, P4-6b, P7-2a and P8-3 reach it through those prerequisites); → `agentdock-integrations`: P6-1b, P6-3, P7-2a (P8-3, P8-4 through P6-1); → `serde`: P3-9 (P8-3b, P8-4 through it); → `tokio-util`: P6-1b; → `tempfile`: P4-6b, P7-2b; → `rand`: P8-3b.
  - `src-tauri` → `agentdock-orchestrator`: P3-9, P4-3a, P6-2, P6-3 (P4-4, P4-5a, P7-2, P8-3, P8-4 through prerequisites); → `agentdock-policy`: P3-9; → `agentdock-integrations`: P5-4, P7-1a; → `tokio-util`: P6-2.
  - `agentdock-integrations` → `serde`: P6-1a, P7-1a (P5-4 through P6-1); → `serde_json`, `tokio-util`: P6-1a; → `dunce`: P5-3 (unless P5-2, #28, adds it first).
  - `agentdock-policy` → `agentdock-core`, `serde`, `serde_json`: P4-2 (#112 head `cdaa2b4` already has them, with `base64`) or P3-9, whichever merges first.
- **Tauri command registration** (CONVENTIONS §0 rules 8 and 9): P3-9, P3-10b, P4-3a, P4-5a, P5-4, P6-3, P8-3a, P8-3b and P9-2 each add commands, and so do the original packets P6-2, P7-1b, P7-2, P8-1, P8-2 and P8-4 (their §3 already lists `build.rs` and the capability; they predate rule 8, so whoever picks one up also adds its commands to `COMMANDS` in `command_registration.rs`). Each of them edits `src-tauri/build.rs`, `src-tauri/capabilities/default.json`, `src-tauri/src/lib.rs` (`generate_handler!`), the module root `src-tauri/src/commands.rs` (P3-7, PR #116, keeps this file and adds `commands/startup.rs`; no packet creates `commands/mod.rs`, and older packets that name it mean `commands.rs`) and `src-tauri/tests/command_registration.rs`, which the first of them to merge creates (with every command already on main) and every later one extends. Conflicts are adjacent-line only. P4-6b adds no command: it extends P3-10b's `session_config`.
- **`src/ipc/contract.ts` and `src/ipc/contract.test.ts`** (CONVENTIONS §0 rule 10 (a)): P3-10b, P4-4, P4-5a, P4-6b, P6-3, P8-3a and P8-3b mirror schema enums there (P4-5b extends P8-3a's notice, not these files); the first of them to merge creates both files, later ones add arrays and table rows. Each lists both files in its §3 (CONVENTIONS §0 rule 2: rule 10 wins). IPC-only value sets are not mirrored here; each has its own fixture under `src-tauri/tests/fixtures/ipc/` (P3-9 `trust_view.json`, P3-10b `session_config_view.json`, P4-4 `approval_values.json`, P5-4 `env_report.json`, P6-3 `acceptance_view.json`, P8-3a `task_view.json`, P8-3b `findings_view.json`). Conflicts are adjacent-line only.
- **P3-5b's runtime, on main since `3584f3a`** (merged from `feat/p3-5b-session-runtime`; the line numbers below are at `3584f3a` and equal those first checked at `21ecf02`) already contains uses that harness packets change. **The harness sub-PR that changes the type updates them**:
  - `crates/agentdock-orchestrator/src/session_runtime.rs` `on_event`: an exhaustive `match ev` over `AcpEvent` (line 826 on main) → P4-6a's `AcpEvent::FsRequested` needs an arm (`rg -n "match ev|AcpEvent::" crates src-tauri`).
  - `crates/agentdock-orchestrator/tests/common/mod.rs` struct literals on main: line 361 `TaskStateChangedPayload` (P2-8c `acceptance_ack: None`), 664 `AcpPermissionOption` (P2-8b `name: None`), 670 `ApprovalRequestedPayload` (P2-8b `request_kind: None`), 721 and 762 `ApprovalResolvedPayload` (P2-8b `refusal: None`) (`rg -n "(TaskStateChangedPayload|AcpPermissionOption|ApprovalRequestedPayload|ApprovalResolvedPayload) \{" crates src-tauri`).
  - **`SessionConfig`** (`session_runtime.rs` line 118 on main) carries the per-adapter values the runtime needs, copied from `AdapterConfig` by the launcher (P8-3): `permission_mode: Option<String>` (P3-10b, used between `new_session` and S02), `question_requests: bool` (P4-5a, copied into each `PermissionContext`) and `client_fs: bool` (P4-6a, passed to `AcpConnection::start`). `rg -n "SessionConfig \{" crates src-tauri`: every literal adds the fields (known on main: `tests/common/mod.rs` 299; P8-3's launches when they exist).
  - **`AcpConnection::start`** (`crates/agentdock-acp/src/client.rs` line 155 on main) gains a third argument from P4-6a, `opts: ClientOptions` (`#[derive(Default)] pub struct ClientOptions { pub client_fs: bool }`). `rg -n "AcpConnection::start\(" crates src-tauri`: every call adds it (known on main: `crates/agentdock-acp/tests/client_mock.rs` 32, 100, 124, 142 and `tests/real_agent_e2e.rs` 111 → `ClientOptions::default()`; on main: `session_runtime.rs` 1773 → `ClientOptions { client_fs: cfg.client_fs }`).

## Issue #51 gate tracking

Gate numbering used in every packet header. "Proven by" lists the packets whose tests or manual steps produce the evidence; a gate is met only when all of them are merged **and** the owner's dogfood (P9-2) confirms it on a real repository.

| Gate | Meaning (summary of #51) | Proven by | Status |
| --- | --- | --- | --- |
| G1 | Reproducible build; install, start, close, reopen | P1-1, P1-2, P1-3, P3-7, P5-4, P9-1 | not started |
| G2 | Real agents (Claude Code, Codex) through ACP: session, prompt, stream, cancel | P3-1..P3-6, P3-10, P8-3 | not started |
| G3 | Event log persists; real state after interruption and reopen | P2-1..P2-8, P3-5, P3-7, P3-10, P5-3, P8-1, P8-2, P8-3 | not started |
| G4 | Each task in its own worktree; two tasks in parallel without interference | P5-1, P5-2, P5-3, P8-3 | not started |
| G5 | Git status/diff shown; commits; human confirmation before PR | P2-8c, P4-3, P4-4, P4-5, P5-1, P7-1, P7-2, P7-3, P8-3b, P8-4 | not started |
| G6 | Controlled runner runs tests; PASS/FAIL/BLOCKED with logs; no agent self-reported PASS; real CI evidence | P6-1, P6-2, P6-3, P7-3, P8-3, P8-4 | not started |
| G7 | Host policy and path escape: denied operations never run; no cross-task access | P2-5, P2-8, P3-9, P3-10, P4-1, P4-2, P4-3, P4-4, P4-5, P4-6, P5-3, P7-2 | not started |
| G8 | 10 real tasks with the required mix; recovery without data loss; no orphan processes | P2-3, P2-4, P2-6, P3-2, P3-3, P6-1, P8-*, P9-2 | not started |
| G9 | Release: traceable commit, release notes, known limits, installer checksum | P9-1 | not started |

## Not yet covered (alpha gaps, intentionally out of these packets)

- Nested Job Objects and CPU/priority caps for agent processes (ADR-0002 line 37).
- Unix parent-death handling (`PR_SET_PDEATHSIG`): on Linux a SIGKILLed AgentDock does not take the agent's process group down (P3-2 known gap).
- Agents running inside WSL; WSL path interop (ADR-0002 WT-11).
- TOCTOU between path check and use: re-check before use mitigates it; handle-level protection is not implemented (P4-1).
- Detecting working-tree content changes during a check run (only HEAD is compared; P6-1).
- Transcript compaction and retention; session reattach (S20).
- Worktree removal (#37) and branch cleanup.
- Detecting agents' native bypass/"yolo" modes (#26).
- ACP `terminal/*` (not advertised in alpha). ACP `fs/*` is advertised per adapter (`client_fs`, default off, P4-6); files the agent reads or writes with its own tools or shell are **not** checked by AgentDock, and the UI says so.
- ACP fs paths that need confirmation (`Ask`: 8.3 short names, a missing parent chain) are refused, not sent to an approval card (P4-6).
- Automatic acceptance verification (flipping items from check results) and an agent channel for "claimed" items (P6-3; the contract already allows both).
- Running Linux-only checks inside WSL on Windows (P5-4 only reports them as not run).
- Task deletion and tombstones.
- Automatic resume after crash (alpha shows state; the user resumes).
- "Mark all as read" in the Sentinel inbox.
- `.gitattributes` for line endings in the repo itself.
- Check settings screen and policy rule settings screen (alpha uses hand-written JSON in app data).
- **Cancel / close / recovery races verified during implementation** (tracked in one GitHub issue, see the line below; each packet's "Verified during implementation" paragraph lists them). The normal paths of P4-3 §5A are specified and must match the contract; these cases are confirmed by tests while implementing, and a race is only a blocking finding in a review if it causes a contract violation or two packets contradicting each other:
  - H0 steps 1–3 are not atomic (a new permission or `operation.started` between the steps; the user's next cancel succeeds): P8-3 `task_flow` and P4-3 adversarial tests.
  - A permission forwarded by P3-4 but not yet committed by P4-3 meets `cancel()`: P4-3 adversarial test, P3-4 `client_mock`.
  - Cancel or pause while `preparing` before S01 (`launch_aborts` is only flipped while `starting`): P8-3 `task_flow`.
  - A user approval racing with a session close (S14 against S16/S12/S23), rule 7 re-read: P4-3 adversarial tests.
  - Relaunching the implementation session for T27 / T38 / repair after a restart or a reviewer-triggered close (one `ensure_implementation_session` helper): P8-3b `review_flow`, P8-4 `pr_ci_flow`.
  - T15 (`running` → `failed`) has no writer in alpha: P4-3 / P8-3 write none.
  - No graceful session shutdown on app exit (the Job Object ends the processes; recovery marks the sessions `disconnected`): P3-7 and P2-6.
  - `close_disconnected` takes `Arc<Store>` and must run its store work in `spawn_blocking`: P3-5 `session_runtime_mock`.
  - GitHub issue: [ChiJiun/agentdock#83](https://github.com/ChiJiun/agentdock/issues/83)

## Open questions for the owner

Packets pick a default so work is not blocked; each needs confirmation.

1. **ACP permission TTL**: packets default to 10 minutes (P4-3); PR #25 used 90 s.
2. **Crash during recovery** (bracket left open): the contract does not define it; P2-6 continues inside the open bracket and writes one `system.recovery_completed` covering both runs.
3. **Disabling repo hooks** for AgentDock's own Git commands (P5-1 `core.hooksPath` → empty dir): safer, but the user's pre-commit hooks do not run on AgentDock commits.
4. **Approvals after restart**: the contract invalidates pending approvals (`checkpoint-and-replay.md` crash recovery step 3); UX-62 and F2 Rules say they are restored as pending. Packets follow the contract (P2-6, P4-4).
5. **UX F5 step 4** ("pending approvals are restored as pending", `docs/ux/flows.md` lines 55–61) conflicts with the same contract rule.
6. **Output limits** 8 MiB / 20,000 events per turn (ADR-0003 open question 6; P3-5).
7. **Tauri `identifier`** `dev.agentdock.desktop` is provisional; it fixes the app data path (P1-2).
8. **Repos without CI**: `NoChecks` cannot complete through the PR path; P8-4 shows a message and makes no transition.
9. **Code signing** for the installer (P9-1 ships unsigned).
10. **Quota-name deny-list** in payloads (P2-2) — confirm the word list (`remaining`, `_left`, `balance`, `allowance`, `percent`, `pct`, `quota` …).
11. **ADR-0004 open questions** 1–3: keep `validate_fixtures.py` in CI; ADR-0003's 12 states vs PR #29's 16; frontend/backend type sync approach.
12. **Unix PDEATHSIG gap** (see "Not yet covered"): accept for alpha or add a packet.
13. **ADR-0003 open questions the packets assume**: Q3 `auto_resume_policy` both off (P8-3 never arms auto-resume); Q7 policy may approve `pr_create`/`pr_update`/`pr_comment`/`external_write`, and `git_push` only through a user-created rule (P4-3); Q8/Q14 one forwarded permission per session at a time, later requests are held in a per-session FIFO that exists only in P3-4 (P4-3 has no queue; a second blocking approval of one task is refused, never queued).
14. **Node reference PRs are not drafts**: #25, #27, #28, #29, #33 are open and not marked draft on GitHub (checked 2026-11-22). ADR-0004 treats them as "open, never merged, reference only"; converting them to draft is the owner's call.
15. **Interruption reasons** (P8-3): an agent that exits on its own → `adapter_disconnected` (actor adapter); a protocol error or oversized line → `session_unavailable` (actor orchestrator, `acp-capabilities.md` line 97). A user pause while `preparing` is written by `orchestrator`, because T09 does not allow actor `user`.
16. **ACP permission requests while the task is in `pr` / `ci`** (P4-3): T33/T40 allow only actor `policy`, so such requests are answered `cancelled` and nothing is recorded (only a `tracing` warning).
17. **Cancel, shutdown and close** — one state table in P4-3 §5A (who writes which event, in what order, with which actor and which session `outcome`); P3-4, P3-5 and P8-3 only refer to it. Host-initiated close waits up to 10 s for the turn to end after `session/cancel`; if the agent never ends it, the session is closed via S11 → S18 (active) or killed and recorded as S16 → S21 (awaiting permission). Tests assert the partial order of §5A, not a fixed order of `S15` and `T21`.
18. **Session `outcome` when a task is paused** (P4-3 §5A row H8): a paused task's session is closed with `abandoned` (cancel → `cancelled`, task failed → `failed`, accepted without PR → `succeeded`, replaced after a crash → `superseded`). The contract allows any outcome on `closed`; `abandoned` for pause is the packets' choice and needs confirmation.
19. **Task ends and who closes the session** (P8-3, P8-4): every task end (cancel, pause, T10/T25/T29/T31/T36/T39/T42, T45 abandon, T46 cancel of an `interrupted` task) goes through P8-3 `phase_exit` = P4-3 §5A row H0. T36 (`pr` → `failed`) is only written by the user's "Give up" after a failed push or PR creation (never automatically, P8-4); T45 closes the sessions with `abandoned`, T46 with `cancelled`; a session left `disconnected` by a restart is closed through `SessionRuntime::close_disconnected`. T30 (review interrupted by a closing session) is written only for a session with role `review`. Owner to confirm the T36 policy and these outcomes.
Items 20–28 (harness borrowings, 2026-12-03) are **alpha defaults already adopted by the packets; the owner can still change them**. Where the owner has decided, the item says so.

20. **Question detection** (P4-5a) — owner decision: alpha treats every ACP request as a `permission`. Question detection is an adapter-level opt-in flag `question_requests` (default off; off for claude, codex, gemini and grok). When enabled, a request is a question only when it names no command or path, is `read_only`/`unclassified`, and every option is `allow_once` with at least two of them (any `allow_always` / `reject_*` → permission). Kimi documents that questions fall back to `session/request_permission` but not their option shape. **What turning it on means**: `unclassified` (P4-2 could not tell what the request does) is included, and to the agent an answer is the same as `allow_once` (it receives the selected `allow_once` option id); only AgentDock's record differs (`answered`, never counted as an authorization). So an adapter should be opted in only when its questions are known to come through this shape. Refusing a permission request that offers no `reject_*` option is handled separately (P4-5a step 3c: AgentDock's own Reject button, `refusal`).
21. **Denial limit** (P4-5b) — adopted as proposed: 3 consecutive / 20 total (from Anthropic's auto mode, where a classifier denies; here users and policy rules deny). Expired requests count as denials; a `cancelled` resolution with a `refusal` marker (P2-8b: a refusal or expiry of a request that offered no `reject_*` option) counts too; a plain cancelled and invalidated do not; per session. A coding session pauses the task (T14, or T20 when the agent already sent its next request). A reviewer: P4-5b only cancels the turn; P8-3b records one `unparseable` verdict with `error: denial_limit` and closes the reviewer; the task stays in `review`.
22. **Workspace trust scope** (P3-9) — owner decision: scan the task worktree and the main checkout; `AGENTS.md` / `CLAUDE.md` / `GEMINI.md` are listed and compared only in the main checkout (worktree edits do not block a repair relaunch); `.claude` is hashed only for `settings*.json`, `hooks/`, `agents/`, `commands/` (not `skills/`, to avoid `TooManyEntries`).
23. **Permission mode per adapter** (P3-10) — owner decision: not mandatory. Unset → AgentDock sends no `session/set_mode` and the badge says "Mode not set by AgentDock". The mode id for each real adapter waits for the owner's E2E. Bypass ids are refused.
24. **ACP fs defaults** (P4-6) — adopted as proposed: `client_fs` off by default, turned on per adapter only after the spike shows the adapter routes its file tools through ACP; `Ask` paths are refused; the secret-read list and the protected-write list (`.git/**`, `.github/workflows/**`, agent config from P3-9) are the packets' proposal.
25. **Platform-limited checks** (P6-1, P5-4, P8-3) — owner decision: a check whose `platforms` excludes the current OS is not run and not counted; if no check at all is runnable on this platform, the task is BLOCKED in `verifying` (attention `phase_decision_pending`), never passed automatically.
26. **Unverified acceptance items at T28/T29** (P6-3, P8-3b) — owner decision: the user may proceed after acknowledging the list, and the acknowledgement is recorded on the transition as `acceptance_ack` (contract change in P2-8c).
27. **T28 narrowed to `user`** (P2-8c) — adopted as proposed: `transitions.json` currently allows `orchestrator`; no packet writes T28 as orchestrator; fixture 01 line 36 changes to `user`; `transitions_exhaustive.rs` is adjusted in P2-8c.
28. **Attention for safety stops** (P2-8b) — adopted as proposed: `needs_reply / safety_stop` (instead of `needs_review / interruption_needs_decision`) for `denial_limit_reached` and `workspace_trust_required`.

## Existing document issues

Found while writing the packets; not fixed here (ADRs and contracts are not edited by packets).

- ADR-0002 §3 says `pnpm audit`; the repo uses npm (`package-lock.json`). Packets use `npm audit`.
- UX-62 / F2 Rules / F5 step 4 vs `checkpoint-and-replay.md` crash recovery step 3 on pending approvals (see open questions 4–5).
- ADR-0002 lines 52 and 99 pin `agent-client-protocol =5.3.0` pending #504; crates.io has `5.5.1` and `v5.4.0+` contain #504 (checked 2026-11-22; see ADR-0004). The pin is chosen in P3-1.
- PR #29's 16-state workflow doc differs from ADR-0003's 12 states (ADR-0004 open question 2).
- `checkpoint-and-replay.md` line 54 says recovery writes "one transaction per entity", while line 65 says the completed list is written "in the recovery transaction" (singular). P2-6 follows line 54.
- P8-1 §3 (line 35) names `crates/agentdock-store/migrations/000N_attention_columns.sql`; the store's migrations live in `crates/agentdock-store/src/migrations/` (P2-4) and also need a row in `MIGRATIONS`. P8-1 is not edited by the harness PR; fix the path when P8-1b is picked up (the rules of "Shared files" apply to its migration too).
- P8-1 says "13 fixtures" (lines 153, 182 and 197, including the test name `all_13_fixtures_match_expected_attention`); after P2-8a there are 14 (fixture 14 also carries the `safety_stop` attention item of P2-8b). Fix it when P8-1b is picked up; if that test is already merged by then, P2-8a's search (P2-8 §3 R3) finds it and P2-8a updates it.
- `operation.failed{effect: unknown}` is a dead end in the contract: it can be neither reconciled (`validate_fixtures.py` line 1063 accepts only `outcome_unknown`) nor superseded (lines 969–971). Packets therefore never write it: every effect with an unknown result is `outcome_unknown{cause: killed}` (P4-3b `EffectOutcome::Unknown`, P7-2).

## V1 packets still to write (after alpha)

Not written yet; listed so the scope is visible.

- Worktree removal and branch cleanup with approval (#37; WT-5, WT-6).
- `pr_update`, `pr_comment` and user-approved `pr_merge` execution (merge stays user-only).
- Bypass-mode detection and indicator (#26, UX F8 / §9).
- Policy rules settings screen and check settings screen.
- Event-stream subscription replacing all polling (generic; P8-2 covers the first part).
- Transcript compaction, retention and export.
- Session reattach (S20) and automatic resume policy.
- ACP `terminal/*` capability with Rust-side scope enforcement (`fs/*` moved to alpha, P4-6); an approval card for `fs` paths that need confirmation.
- Automatic acceptance verification and the agent "claimed" channel (P6-3 follow-up).
- OS-level sandbox for agents (#62).
- Nested job / CPU caps; Unix parent-death handling.
- Code signing and auto-update; MSI / winget.
- Remote or cached check execution (#47, #48).
- Inline review comments (UX-66).
- Multi-repo / fork push support.
