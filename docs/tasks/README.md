# AgentDock alpha task packets

> **繁中摘要**：這裡是 v0.1.0-alpha（P1–P9）的實作任務包，目標是讓能力較弱的模型（通常是透過 MCP 操作擁有者 Linux VM 的模型）照著做就能一次完成，再由 Codex／Claude Code 依每包的 §12 檢查清單 review。先讀 [CONVENTIONS.md](CONVENTIONS.md)（共用規則、12 節格式、Linux 前置套件、Windows CI 判讀）與 [ADR-0004](../decisions/0004-rust-primary-backend.md)（後端全 Rust、Node PR 只當行為參考）。擁有者 2026-12-10 決定先出核心版安裝檔（tag `v0.1.0-alpha.0`，不等 P9-2b 走查的一次性例外），範圍、往後排的包、Stop 語意與打包方式見「Core preview slice」；為此 P8-5a 拆出 P8-5c、新增 P8-3c、P8-5b 拆兩個 PR、P8-6a 的 PR 1 可提早開工。本檔列出：任務包總覽與模型等級、依賴圖與平行化建議、#51 alpha gate 對照、尚未涵蓋的項目、待擁有者決定的問題、既有文件問題，以及 V1 待寫清單。行號：2026-12-03 harness PR 新增與修改的內容一律以 main `3584f3a` 為準（先前在 `bc75159` 查到的行號，所在檔案到 `3584f3a` 都沒變動，所以相同），其餘原始任務包以 main `c9e33cf` 為準；引用其他 commit（如 #112 head）的行會在旁邊標明。

Status: Proposed. Date: 2026-11-22. Scope: alpha only (issue #51 gates). Line numbers: the packets and edits of the 2026-12-03 harness PR (P2-8, P3-9, P3-10, P4-5, P4-6, P5-4, P6-3 and the harness edits of P4-3, P4-4, P6-1, P8-3, P9-2, CONVENTIONS and this file) refer to main `3584f3a` (lines first checked at `bc75159` lie in files that did not change between `bc75159` and `3584f3a`, so they are the same; `git diff --stat bc75159 3584f3a` lists only P3-5b's files and the store's `lib.rs`, whose `MIGRATIONS` line is cited at `3584f3a`); the rest of the original packets refer to main `c9e33cf`; a line that cites another commit (e.g. #112's head) says so next to it. The 2026-12-08 real-use alpha packets and edits (P1-4, P2-9, P2-10, P3-11, P3-12, P5-5, P6-4, P8-5, P8-6, P8-7, P9-3, and the dated notes or sections added to P3-8, P8-2, P8-3, P8-4 and P9-2) refer to main `30ea8a1`.

## How to use

1. Read [CONVENTIONS.md](CONVENTIONS.md) first: fixed 12-section format, repo layout, safety invariants, Linux prerequisites (ask the owner before installing system packages), how to read Windows CI results.
2. Pick a packet whose prerequisites are merged (see the graph below). One packet (or named sub-PR such as P3-5a) = one PR.
3. Implement test-first; run every §7 command yourself. Windows-only items are satisfied only by a passing `windows-latest` job that actually ran the named test.
4. Reviewers (Codex / Claude Code) use the packet's §12 checklist plus CONVENTIONS §6 invariants.
5. If a packet contradicts an ADR or contract, the ADR/contract wins; write the contradiction in the PR.
6. After editing any packet or this README, run `python -B -I docs/tasks/lint_packets.py`; it must report 0 violations (CONVENTIONS §0 rule 11). It is not in CI yet.
7. A packet that creates or moves a UI component also updates [ui-mount-map.md](ui-mount-map.md): every component has a packet that mounts it (screen, condition, entry), or a named later phase and a line in "Not yet covered". The same file maps each P9-2b walkthrough step to its packet, component and IPC command (review round 3 of PR #148).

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
| [P9-2](P9-2-alpha-dogfood-log.md) | Alpha dogfood log (a: metrics and export, b: real-agent walkthrough on Windows, owner-run) | #51 | G8, self-hosting | a: S; b: S (owner runs it) |
| [P1-4](P1-4-app-data-local.md) | App data in `%LOCALAPPDATA%`, user-confirmed copy of the old Roaming data | #4, #51 | G1 | S/R |
| [P2-9](P2-9-project-registry.md) | Project registry (a: `project.*` contract incl. the user-only `project.policy_tier_changed`, projection; b: service, IPC, add-project form) | #7, #51 | G1, G3, G7 | a: St; b: S/R |
| [P2-10](P2-10-project-policy-tier.md) | Project policy tier (a: read-only bounded detector with a versioned rule table, `.agentdock/policy.json` reader after workspace trust, `combine`, `tighten`; b: confirmation service, `tighten` at both `decide` call sites, dialog, badge, upgrade notice) | #51 | G7 | a: St; b: S/R |
| [P3-11](P3-11-adapter-settings-connection-test.md) | Adapter settings screen and connection test (version, sign-in state, honest modes) | #6, #42, #51 | G1, G2 | S/R |
| [P3-12](P3-12-antigravity-adapter-experimental.md) | Antigravity CLI (`agy acp`) adapter, **experimental** (not an alpha gate) | #6, #42 | — | S/R |
| [P5-5](P5-5-windows-path-acceptance.md) | Windows and path acceptance tests from the T3 Code review | #8, #9, #6 | G4, G7, G8 | S/R |
| [P6-4](P6-4-check-templates-editor.md) | `checks.json` templates and per-project editor | #10, #47, #51 | G6 | S/R |
| [P8-5](P8-5-task-workspace-ui.md) | Task workspace UI (a: real data, create form, "Needs you" inbox, inspector task id; b: Done → checks, commit dialog, then the agent draft; c: Findings and PR panels; the Acceptance tab is part of a) | #2, #10, #51 | G1, G5, G6 | a: S/R; b: S/R; c: S/R |
| [P8-6](P8-6-transcript-composer-stop.md) | Transcript and live output, composer, Stop (a: store-changed, transcript read, stop; b: UI) | #6, #7, #2, #51 | G2, G3 | a: S/R; b: S |
| [P8-7](P8-7-error-recovery-exits.md) | Error recovery exits (**beta**, not an alpha gate) | #15, #2 | — | S/R |
| [P9-3](P9-3-first-run-onboarding.md) | First-run onboarding (environment → agent → project → first task) | #2, #51 | G1 | S |
| [P9-4](P9-4-in-app-update-check.md) | In-app update check (the user's `gh`, SHA-256 check, NSIS installer; owner decision 2026-12-16, not the Tauri updater) | #51 | G9 | S/R |
| [P4-7](P4-7-policy-auto-approve-settings.md) | Auto-approve settings by class (Settings → Approvals: `read_only`, `workspace_edit`, `command` only), engine allow-list, tier wiring split out of P2-10b (owner decision 2026-12-17, moved from V1) | #8, #51 | G7 | PR 1–3c: St; PR 4–5b: S/R |
| [P4-8](P4-8-approval-modes.md) | Approval modes: ask / auto / skip confirmations, per project and per task, switchable mid-task (PR 1a question-card closure rule; 1b-1 / 1b-2 mode events and contract; 1c skip acceptance rules; 2a–2d `apply_mode`, `effective_mode`, control files, `paths_unchecked`; 3a ACP engine, 3d guarded path and deny rules, 3c `policy.json` acknowledgement, 3e `paths_unchecked` wiring, 3b `set_mode`; 4 IPC; 5a–5b UI; 17 PRs, each about 400 lines with its tests; owner decision 2026-12-18, [ADR-0007](../decisions/0007-approval-modes.md), target `v0.1.0-alpha.2`) | #8, #51 | G5, G7 | PR 1a–3e: St; PR 0, 4–5b: S/R |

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

### Real-use alpha additions (owner decisions, 2026-12-08)

The alpha is done when it can be **really used on Windows with real agents** (Claude Code and Codex), not only when the earlier packets are merged. The project's agents drive every remaining packet. Gaps between "all packets merged" and that goal, and where each one is covered:

| # | Decision or gap | Packets |
| --- | --- | --- |
| 1 | Projects are event-sourced (`project.registered` / `project.removed`, migration, list IPC); prerequisite of per-project checks | P2-9a (contract, store), P2-9b (service, IPC, form) |
| 1a | Project policy tier 0–4 (default 2), owner request 2026-12-08: read-only bounded detector with a versioned rule table, repository declaration `.agentdock/policy.json` read only after workspace trust ([format](../architecture/project-policy-file.md)), stricter of the two suggested, effective tier only from a user event that records suggestion, evidence, rule version and declaration hash; alpha only makes approvals stricter (tier 3–4: no policy auto-approval of push, PR writes, external writes); P7-2a push invariants for every tier | P2-9a (events), P2-10a (detector, declaration, `tighten`), P2-10b (confirmation, wiring, UI) |
| 2 | Configure and test adapters without editing JSON; version and sign-in state; ACP `authenticate` not called in alpha; only modes the agent reports are offered (T3 Code pattern) | P3-11 |
| 3 | Google agent through `agy acp`, experimental: minimum 1.5.30, forced `default` mode, one-time terms confirmation for every plan (owner decision 2026-12-23; before that: minimum 1.5.24, no orchestrator work on a personal plan); Gemini CLI only for paid API keys / organization licenses | P3-12, P3-8 (dated correction), `docs/compatibility/acp-agents.md` |
| 4 | App data in `%LOCALAPPDATA%` (not Roaming), old data detected and copied only after the user confirms | P1-4 |
| 5 | Check templates and a simple editor instead of hand-written `checks.json` | P6-4 |
| 6 | No demo in the desktop app; create-task form; "Needs you" inbox grouped by state (Antigravity pattern); Done → checks; agent-drafted, human-confirmed commit message; inspector bound to the task | P8-5a, P8-5b, P8-5c (review and PR surfaces, split off on 2026-12-10) |
| 7 | Transcript and live output, composer, Stop; approval card docked above the composer; a prompt counts as delivered only when the agent's turn shows output (T3 Code) | P8-6a, P8-6b (store-changed moved here from P8-2) |
| 8 | First-run onboarding | P9-3 |
| 9 | T3 Code alpha cases: worktree released after cancel, symlink permission errors, `.cmd` shims never started, link escapes never auto-approved (in `ask` / `auto`; skip mode approves scope-only path denials per ADR-0007, and its structural denials are best effort) | P5-5 (tests on merged packets), P8-6 (delivery evidence) |
| 10 | Manual real-agent walkthrough with owner-only steps marked | P9-2b |
| 11 | #145 built P8-4's pure planning code early, with a planner named `TaskService` | P8-3 and P8-4 "Relationship to PR #145" (P8-3a step 0 renames it to `PhasePlanner`) |
| 12 | Error messages that say what to do next | P8-7 (beta) |
| 13 | A task summary written by AgentDock from its own records (checks, changes, approvals, acceptance; the agent's self-report not trusted), item 4 of the Antigravity report's first five | **deferred to V1** (review round 4): in alpha the same facts are in the Inspector tabs (Changes, Checks, Acceptance, Findings) and the PR panel; README "Not yet covered" and the V1 list |

Where the research reports and the repository disagree, the repository wins: `.cmd` shims are never started through a shell (P3-6 / P3-2 rule; T3 Code starts them via the shell); `session.message_delta` stays in the event store (contract; T3 Code keeps live output out of its store); the full-command approval card is the in-progress P4-4 follow-up PR, not a new packet.

### Core preview slice (owner decision 2026-12-10)

The owner decided to ship an installer of the core workflow first, before the review, PR and CI phases. When the six items below work on Windows with Claude Code and Codex, the release workflow (P9-1) builds it from tag **`v0.1.0-alpha.0`** as a GitHub pre-release. That tag does **not** wait for the P9-2b walkthrough: a one-time exception the owner made for this tag (P9-2 §2); `v0.1.0-alpha.1` and later alpha tags still wait for P9-2b.

| # | Core item | Packets |
| --- | --- | --- |
| 1 | Add a project (path field) and confirm workspace trust | P2-9b (`ProjectList` shows `project_id` with "Copy", for the hand-written `checks.json`), P8-5a (Settings → Projects, project switcher), P3-9 (on main) through P8-3a |
| 2 | Create a task: choose Claude Code or Codex; the task runs in its own worktree | P8-3a (a1 #169, a3-1, a3-2), P8-5a (`CreateTaskForm`), P3-11 (adapter settings and connection test) |
| 3 | Conversation: live output and Stop | P8-6a (PR 1 transcript and store-changed, PR 2 `task_stop_turn`), P8-6b |
| 4 | Approval cards | P4-4 (on main) and its hardening PR #176, which merges before packaging; P8-6b `ApprovalDock` (does not edit `ApprovalCard.tsx`) |
| 5 | See the diff, run checks | P7-1 (on main) bound by P8-5a; P8-3a a2-1 (`implementation_done` → T13 → `run_all` → T23); P8-5b PR 1 ("Re-run checks"); `checks.json` written by hand |
| 6 | Commit to the task's local branch | P8-5b PR 1 (`CommitDialog`, message typed by the user) → P8-3a `implementation_done` → P7-2a `commit_all`; P8-3c "Complete without PR" ends a task that reached `review` |

**Deferred** (they follow in the order of the wave table; none of them blocks `v0.1.0-alpha.0`): P8-3b (review phase), P7-2b and P8-4 (push, PR, CI), P8-5c (Findings and PR panels), P8-5b PR 2 (agent-drafted commit message), P4-5 (option list, denial limit), P4-6b (ACP `fs` in Rust: until then the agent reads and writes files with its own permissions and tools, and AgentDock does not check them; its cwd is the worktree), P5-5, P6-4 (checks editor), P9-3 (onboarding), P2-10b (policy tier dialog), P9-2a and P9-2b, P8-2 (Sentinel inbox), P3-12, P8-7. The release notes list these as known limits.

**Stop**: Stop cancels only the current turn (ACP `session/cancel`, P8-6a `task_stop_turn`); the agent process keeps running and the task stays in its state. Ending the agent's whole process tree is Pause or Cancel: `phase_exit` calls `SessionRuntime::shutdown`, and the Job Object (P3-2) ends every child. P8-6b offers Pause when the turn has not ended 10 s after Stop.

**Why the commit does not go through `execute_guarded`**: this keeps P7-2a's design. A commit is a local operation on the task's own branch, not an external effect, and it is guarded by: (1) the message comes only from the user (no agent draft in the core preview; P8-5b PR 2's draft only fills the field); (2) HEAD must be on the task branch; (3) a staged sensitive path refuses the commit; (4) a checkpoint is written after the commit (P8-3a, the verifying checkpoint that binds the tested commit). `execute_guarded` stays the path for push and PR writes (P7-2, P8-4), which the core preview does not ship.

**Packaging**: the P9-1 workflow (on main). First a `workflow_dispatch` dry run on the commit to be tagged, then bump the version to `0.1.0-alpha.0` in `package.json`, the root `Cargo.toml`'s `[workspace.package] version` (`src-tauri/Cargo.toml` inherits it with `version.workspace = true`, which `check-version.mjs` resolves) and `src-tauri/tauri.conf.json`; `Cargo.lock` is updated with it (the workspace members' versions change), write the release notes and known limits, and the owner pushes the tag; the workflow creates a **draft** pre-release (NSIS installer, unsigned, `SHA256SUMS.txt`) that the owner checks and publishes. The owner's manual check follows the core-preview script (install, add a project, create a task with each agent, approve and deny, Stop, Pause / Resume, Done with a commit, two tasks in parallel, restart during a task, uninstall), not P9-2b.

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
  P3_7 --> P8_2
  P1_2 --> P8_2
  P3_6 --> P8_3[P8-3]
  P4_3a --> P8_3
  P6_1b --> P8_3
  P7_2a --> P8_3
  P7_3 --> P8_3
  P8_3 --> P8_4[P8-4]
  P7_2b --> P8_4
  P1_3 --> P9_1[P9-1]
  P3_7 --> P9_1
  P8_3 --> P9_2a[P9-2a]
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
  P2_2 --> P9_2a
  P2_4 --> P9_2a
  P3_7 --> P9_2a
  P3_11 --> P9_2a
  P3_7 --> P1_4[P1-4]
  P1_2 --> P1_4
  P2_8c --> P2_9a[P2-9a]
  P2_5 --> P2_9a
  P2_9a --> P2_9b[P2-9b]
  P3_7 --> P2_9b
  P5_1 --> P2_9b
  P2_9a --> P2_10a[P2-10a]
  P3_9 --> P2_10a
  P4_3a --> P2_10a
  P2_9b --> P2_10b[P2-10b]
  P2_10a --> P2_10b
  P7_2a --> P2_10b
  P8_5a --> P2_10b
  P3_6 --> P3_11[P3-11]
  P3_10a --> P3_11
  P3_7 --> P3_11
  P3_8 --> P3_12[P3-12]
  P3_10a --> P3_12
  P3_11 --> P3_12
  P8_3 --> P3_12
  P3_2 --> P5_5[P5-5]
  P3_5b --> P5_5
  P4_3a --> P5_5
  P5_2 --> P5_5
  P6_1a --> P6_4[P6-4]
  P3_11 --> P6_4
  P2_9b --> P6_4
  P3_7 --> P6_4
  P8_3 --> P8_6a[P8-6a]
  P2_4 --> P8_6a
  P3_7 --> P8_6a
  P8_6a --> P8_2
  P8_3 --> P8_5a[P8-5a]
  P2_9b --> P8_5a
  P3_11 --> P8_5a
  P8_6a --> P8_5a
  P8_5a --> P8_5b[P8-5b]
  P7_1b --> P8_5b
  P6_2 --> P8_5b
  P8_6a --> P8_5b
  P8_5a --> P8_5c[P8-5c]
  P8_3 --> P8_5c
  P8_4 --> P8_5c
  P6_3 --> P8_5a
  P8_6a --> P8_6b[P8-6b]
  P8_5a --> P8_6b
  P4_4 --> P8_6b
  P5_4 --> P9_3[P9-3]
  P6_4 --> P9_3
  P3_11 --> P9_3
  P2_9b --> P9_3
  P8_5a --> P9_3
  P9_2a --> P9_2b[P9-2b]
  P9_3 --> P9_2b
  P8_4 --> P9_2b
  P8_5b --> P9_2b
  P8_5c --> P9_2b
  P8_6b --> P9_2b
  P6_4 --> P9_2b
  P1_4 --> P9_2b
  P5_5 --> P9_2b
  P2_10b --> P9_2b
  P7_3 --> P9_4[P9-4]
  P8_3 --> P9_4
  P9_1 --> P9_4
  P3_11 --> P9_4
  P8_5a --> P9_4
  P8_5b --> P8_7[P8-7]
  P8_6b --> P8_7
  P6_4 --> P8_7
  P4_3a --> P4_7[P4-7]
  P4_3b --> P4_7
  P2_9a --> P4_7
  P2_10a --> P4_7
  P3_11 --> P4_7
  P4_7 --> P4_8[P4-8]
```

The graph has exactly one edge per prerequisite in each packet's §2 (`docs/tasks/lint_packets.py` check `graph`, CONVENTIONS §0 rule 11): when a §2 changes, the graph changes in the same PR. `P8_3` stands for all three sub-PRs: P3-9 and P2-8b gate P8-3a; P2-8c and P6-3 gate P8-3c and P8-3b (P6-3 also gates P8-5a); P8-3c (added 2026-12-10) comes before P8-3b, which extends its review IPC files (inside one packet, so the graph has no separate node); P4-5b needs P8-3a. Of the 2026-12-08 packets, P3-12 and P8-6a need only P8-3a (the edge is drawn from `P8_3`; P8-6a PR 1 may even start before P8-3a merges, P8-6 §2 "Early start"). **Since 2026-12-10 (core preview split)** P8-5a needs only P8-3a (the `P8_3` edge), P2-9b, P3-11, P8-6a and, since 2026-12-15, P6-3 (`AcceptanceChecklist` moved back from P8-5c): the `P8_4 --> P8_5a` edge is gone, and the surfaces that needed P8-3b and P8-4 moved to the new **P8-5c**, which needs P8-5a, P8-3b (`FindingsPanel`, through the `P8_3` edge), P8-4 (`PrPhasePanel`, review round 2), and which P9-2b needs for its review / PR / CI step; `P8_6a --> P8_2` records that P8-2's store-changed part moved to P8-6a (P8-2 is still in the lint script's `FROZEN` table, so its §2 is not compared with the graph; README open question 31).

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
| 7 | P3-7, P4-6a, P2-9a | P3-7 joins store, recovery and runtime in the desktop app; P4-6a starts with the real-agent spike and needs P3-5b (merged at `3584f3a`) for the `on_event` arm and `ClientOptions`; P2-9a is a contract packet and starts only after P2-8c is merged |
| 8 | P4-3a, P6-1b, P7-1a, P8-1, P3-9, P5-4, P6-3, P3-10b, P1-4, P2-9b, P3-11 | P3-10b needs P3-7 for its `session_config` command |
| 9 | P4-3b, P4-4, P6-2, P7-1b, P4-6b, P5-5, P6-4, P2-10a | P2-10a is a pure `agentdock-policy` module (no IPC) |
| 10 | P7-2a, P4-5a, P4-7 | P4-7 (2026-12-17) needs only packets already on main; its PR 1 (tier wiring) targets `v0.1.0-alpha.1`, PR 2a–5b `v0.1.0-alpha.2`; it edits `approvals.rs` / `guarded.rs` (P2-10b step 5 moved here) and `SettingsView.tsx` beside P6-4 (adjacent-line conflicts only) |
| 11 | P7-2b, P8-3a | P8-3a also needs P3-9 and P2-8b; its step 0 renames #145's planner (P8-3 "Relationship to PR #145") |
| 11a | P4-8 | owner decision 2026-12-18 (O6): target `v0.1.0-alpha.2`. PR 3a needs the S0 measurement, and P4-5a first if S0 finds a missed question (O5). Needs P4-7, whose PR 5a (#257) and PR 5b are still open; PR 1a is independent of modes and may land in any wave, PR 2d is independent of modes and may land in any wave before PR 3a, PR 3a waits for the S0 measurement with real agents, PR 5b waits for #257. Order inside the packet: 1b-1 → 1b-2 → 1c (with 1a); 2a → 2b → 2c; 3a after 1c, 2b and 2d; 3d after 3a; 3c after 3d; 3e after 3a, 2c and 2d; 3b after 3c and 3e; 4 → 5a → 5b. P2-11 PR 8a (PR #263) writes the X1 arm of `apply_mode` and needs P4-8 PR 1c, 2a, 3a and 3d. Edits `approvals.rs` / `guarded.rs` (after P4-7 PR 3c), `lifecycle.rs`, `CreateTaskForm.tsx`, `ProjectList.tsx` (adjacent-line conflicts with P2-10b and P4-7 only) |
| 12 | P8-3c, P8-3b, P8-4, P9-2a, P4-5b, P8-6a, P3-12 | P8-3c (2026-12-10, core preview: `review_accept_without_pr` → T29, "Complete without PR" in `TaskActions`) needs P8-3a, P2-8c and P6-3 and merges **before** P8-3b, which extends its `commands/review.rs`, `src/ipc/review.ts` and `findings_view.json`. P8-6a PR 1 may start before P8-3a merges (P8-6 §2 "Early start"); only its PR 2 waits for P8-3a. P8-3b also needs P2-8c and P6-3. P4-5b and P8-3b both edit `crates/agentdock-orchestrator/src/tasks/mod.rs`: merge one, rebase the other; the second to merge also adds the end-to-end test `reviewer_denial_limit_through_hook` (P8-3 §6). P8-6a and P3-12 also edit that file and P8-3a's `commands/tasks.rs`; adjacent-line conflicts only. P3-12 is experimental and never blocks the release |
| 13 | P8-5a, P8-2 | P8-2 moved here from wave 10 because its store-changed part moved to P8-6a (2026-12-08). Both edit the desktop shell: whichever merges second keeps the other's bell wiring (`attention_list`, `InboxBadge` on the bell; P8-5a §1) |
| 14 | P8-5b, P8-6b, P9-3, P8-5c, P2-10b | the first four edit `src/App.tsx` after P8-5a; P8-5c (2026-12-10) mounts `FindingsPanel` and `PrPhasePanel` and also needs P8-3b and P8-4 (wave 12) (`AcceptanceChecklist` moved back to P8-5a on 2026-12-15, which then also needs P6-3, wave 8); P8-5b is two PRs (PR 1 manual commit, PR 2 agent draft); P2-10b edits P8-5a's `TaskSidebar` / `CreateTaskForm`, P2-9b's form and list, and `approvals.rs` / `guarded.rs` after P7-2a (adjacent-line conflicts only) |
| 15 | P9-2b | the owner runs the real-agent walkthrough on Windows |
| 16 | P9-1 | the workflow can land earlier; the v0.1.0-alpha tag waits for P9-2b. Exception: the core preview tag `v0.1.0-alpha.0` (owner decision 2026-12-10, "Core preview slice") |
| 17 | P8-7, P9-4 | beta; after the alpha release. P9-4 (owner decision 2026-12-16) is in-app update; it needs P9-1 (wave 16) and the UI of wave 13, and is not an alpha gate |

Critical path (2026-12-08, revised 2026-12-09 and 2026-12-10): P1-1 → P2-1 → P2-2 → P2-4 → P2-5 → P2-6 → P3-7 → P4-3a → P4-3b → P7-2a → P8-3a → P8-6a (or P8-3b, P8-4; same wave) → P8-5a (or, for P8-5c, P8-3b and P8-4 directly) → P8-6b (or P8-5b, P8-5c, P9-3, P2-10b; same wave) → P9-2b → P9-1 (tag). Strong-model capacity should go here first. Before 2026-12-08 the path ended P7-2a → P7-2b → P8-4 → P9-1; from review round 2 until 2026-12-10 P8-5a mounted P8-3b's `FindingsPanel` and P8-4's `PrPhasePanel`, so P8-3b and P8-4 had no slack. Since the 2026-12-10 split P8-5a no longer waits for them: they feed only P8-5c (wave 14), so P8-3b, P8-4 and P7-2b (wave 11, before P8-4) gain one wave of slack, while P8-6a (needed by P8-5a in wave 13) keeps none. Every wave-14 packet is needed by P9-2b in wave 15, so P8-5c and P2-10b have no slack either. **Core preview path** (tag `v0.1.0-alpha.0`, "Core preview slice" below): P8-3a sub-PR a1 (#169) → a3-1 → a3-2 → P8-5a PR 1 → P8-6b or P8-5b PR 1 → packaging → the owner's check; P2-9b, P8-6a PR 1 and P8-3a a2-1 run beside it, P8-6a PR 2 follows a3-1, and P8-3c follows a2-1 and a3-2 (optional for the tag: without it a task that reaches `review` can only be paused or cancelled). The new alpha packets outside the path have slack (the wave table gives the earliest wave; this is the latest before a later packet waits): P1-4 and P5-5 are needed only by P9-2b (wave 15); P3-11 (wave 8) by P6-4 (wave 9), P9-2a (wave 12) and P8-5a (wave 13), so in practice by wave 12 as long as P6-4 keeps its own slack; P2-9b (wave 8) by P6-4 (wave 9) and P8-5a (wave 13); P6-4 (wave 9) by P9-3 (wave 14, its "Set up checks" step, review round 3); P2-10a (wave 9) by P2-10b (wave 14). P2-9a (wave 7) gates P2-9b → P8-5a, so a slipping contract PR can become critical.

The 2026-12-03 additions do not lengthen it: each new packet has at least one wave of slack (P3-9 wave 8 → P8-3a wave 11; P6-3 wave 8 → P8-3b wave 12; P4-5b in wave 12 runs beside P8-4). Two can still become critical if they slip: the P2-8 contract sub-PRs are sequential and gate P8-3a (P2-8b) and P8-3b (P2-8c), and P3-9 gates P8-3a. Schedule them early, with strong-model capacity. The release (P9-1) now also waits for P3-10b, P4-5b, P4-6b, P5-4 and P6-3, except the core preview tag `v0.1.0-alpha.0` (see "Core preview slice").

### Shared files

**Search-driven §3 (harness packets, 2026-12-03; CONVENTIONS §0 rule 6).** P2-8, P3-9, P3-10, P4-5, P4-6, P5-4, P6-1, P6-3 and P8-3 give every ripple change (a new field, enum variant, event type, error variant, hard-coded count or migration) as a search command plus the hits known when the packet was written (line numbers at main `3584f3a`, see "Status" at the top). The hand-written hit lists are not complete and go stale while several PRs run in parallel: re-run each command on the current main before implementing and before opening the PR, over `crates`, `src-tauri` and every other workspace member, and update every hit. `src-tauri` is a workspace member on main and is searched like the crates; a value the frontend sees (IPC error code, schema enum shown in the UI) is also searched in `src/` and checked with `npm run typecheck`. Acceptance always includes `cargo clippy --workspace --all-targets -- -D warnings`, which checks only the code compiled for the OS it runs on (`cfg(windows)` code: the `rust-windows` CI clippy step). Projector rules that query the `events` table read only events before the one being applied (`seq < ?`, CONVENTIONS §0 rule 7).

Files more than one packet changes (merge one, rebase the other; re-run the searches after the rebase):

- **Store migrations**: P2-8b (`approvals.request_kind` and `approvals.refusal`, one migration), P3-10b (session snapshot columns) and P6-3 (`tasks.acceptance_json`), and P8-1b (attention columns; its §3 still names the wrong directory, see "Existing document issues"), each add `crates/agentdock-store/src/migrations/000N_*.sql` and a row in `MIGRATIONS` (`crates/agentdock-store/src/lib.rs` line 93 on main `3584f3a`), taking the next free number when they merge. The **first** of them also makes the tests that assume the newest version is 1 version-agnostic: `rg -n "MIGRATIONS\[0\]|user_version|version, 2|pre-v2|supported, 1" crates src-tauri` (known: `crates/agentdock-store/tests/lock_and_migrate.rs` 114–121 `v1_v2`, 212 `pre-v2`, 214, 217, 226, 254, 270 version asserts, 293 `supported == 1`; `src/projector/lifecycle.rs` 1388, the unit-test helper that builds the schema from `MIGRATIONS[0]` only).
- **`AdapterConfig`** (`crates/agentdock-acp/src/adapters.rs` line 144): P3-10a (`permission_mode`), P4-5a (`question_requests`) and P4-6a (`client_fs`) each add a field. `rg -n "AdapterConfig \{" crates src-tauri`: every struct literal gets the new field (known: `adapters.rs` 328 and 527, `adapters/discover.rs` 187, `tests/adapters_config.rs` 44, `src-tauri/src/commands.rs` 220 and 242 on main `bba2620`).
- **`AdapterError`** (`adapters.rs` line 205): P3-10a adds `ForbiddenMode`. `rg -n "AdapterError::" crates src-tauri`: every exhaustive `match` gets an arm (known: `src-tauri/src/commands.rs` 75–87 on main `bba2620`, `adapter_error`, which maps each variant to a stable IPC error code).
- **`crates/agentdock-store/src/projector/apply.rs`**: P2-8 puts the five new event types in the "no projection row" arm; P3-10b and P6-3 move theirs into their own arms (`rg -n "EventBody::" crates/agentdock-store/src/projector/apply.rs`).
- **Mock agent** (`crates/agentdock-mock-agent/src/scenarios.rs`, `README.md`): P3-10a, P4-3a (`ASK-QUESTION`), P4-5a, P4-5b, P4-6a (and the second of P4-5b / P8-3b, and the second of P4-5a / P8-3b for `REVIEWER-ASK-QUESTION`) add scenarios or `scripted` directives. `rg -n "Scenario::|every_listed_scenario_parses" crates/agentdock-mock-agent`: a new scenario needs the `Scenario` enum, `parse`, `dispatch`, `main.rs` when it exits early, and the `every_listed_scenario_parses` list.
- **`crates/agentdock-orchestrator/src/tasks/mod.rs`**: P4-5b and P8-3b (wave 12); also P8-6a (`stop_turn`), P3-12 (`dispatch_allowed`) and P8-5b (`draft_commit_message`). The file exists since #145; P8-3a step 0 renames #145's `TaskService` / `PhaseExit` first.
- **P8-3a's task IPC** (`src-tauri/src/commands/tasks.rs`, `src-tauri/tests/fixtures/ipc/task_view.json` `error_codes`, `src/ipc/tasks.ts` `TASK_ERROR_CODES`): P8-6a (`task_stop_turn`, `no_live_turn`), P8-5b (`task_commit_draft`, `draft_unparseable`, `draft_busy`), P3-12 (`adapter_not_allowed`, `adapter_terms_unconfirmed`) each add a command or code after P8-3a; `rg -n "TaskError::|TASK_ERROR_CODES" crates src-tauri src`.
- **`src/App.tsx` after 2026-12-08**: P3-11 enables the Settings button (line 111 at `30ea8a1`) and opens its new `SettingsView`; P8-5a rewrites the desktop shell and keeps the Settings, environment, language and bell entries (P8-2 also edits the bell in wave 13: the later of the two keeps the other's bell wiring, and P8-5a's App test checks that `InboxBadge` is on the bell when P8-2 merged first); P8-5b, P8-6b, P8-5c and P9-3 (wave 14) add to it. Adjacent-line conflicts only; the later PR rebases.
- **`src/components/SettingsView.tsx`** (created by P3-11): P6-4 (Checks), P9-2a (Dogfood), P8-5a (Projects), P4-7 (Approvals, 2026-12-17) and P9-3 ("Show setup guide") each add one `SETTINGS_SECTIONS` entry or button. Adjacent-line conflicts only. Which component is mounted where: [ui-mount-map.md](ui-mount-map.md).
- **`src-tauri/src/events.rs` and `src/hooks/useStoreChanges.ts`**: created by P8-6a (moved from P8-2); P8-2 modifies them.
- **`AdapterConfig.terms_ack_version`** (P3-12) and **`WorktreeError::SymlinkNotPermitted`** (P5-5): search-driven like the other `AdapterConfig` / error additions above. **Mock agent scenarios**: P3-12 `agy-like`, P5-5 `child-in-cwd`. **Store migration**: P2-9a (`projects.removed_at` and `projects.policy_tier`, next free number; `0006` at `30ea8a1`). **`KnownEventType`**: P2-9a adds three (37 → 40 at `30ea8a1`). **`decide` call sites**: P2-10b wraps both (`approvals.rs`, `guarded.rs`) in `tighten`; a later packet that adds a `decide` call adds the same wrapper. Since 2026-12-17 P4-7 PR 1 does this wiring (P2-10b step 5 split out, P4-7 Q3; the calls are `approvals.rs` 1480 `decide_for_role` and `guarded.rs` 581 at `b8a8e37`) and adds `every_decide_call_site_is_tightened`; P2-10b keeps its service, commands and UI and must not add a second wrapper.
- **Crate manifests** (CONVENTIONS §0 rule 11; each packet's §3 `Crate deps used` line, `+` = added by that packet; the line is a planning reference, and a workspace path crate or a crate already in `Cargo.lock` that a packet missed is added under CONVENTIONS §0 rule 2's exception, within its conditions (allowed edges, no new `Cargo.lock` package or version, §2's per-crate limits), and listed in the PR). On main `bba2620` `crates/agentdock-orchestrator/Cargo.toml` has neither `agentdock-policy`, `agentdock-integrations` nor `serde`, `src-tauri/Cargo.toml` has neither `agentdock-orchestrator`, `agentdock-policy` nor `agentdock-integrations`, and `crates/agentdock-integrations/Cargo.toml` has no `serde`, `serde_json`, `tokio-util` or `dunce`. The packets that need one each add it **only if no earlier packet has** (the first to merge adds it; the others then change nothing in that manifest):
  - `agentdock-orchestrator` → `agentdock-policy`: P3-9, P4-3a (P4-5, P4-6b, P7-2a and P8-3 reach it through those prerequisites); → `agentdock-integrations`: P6-1b, P6-3, P7-2a (P8-3, P8-4 through P6-1); → `serde`: P3-9 (P8-3b, P8-4 through it); → `tokio-util`: P6-1b; → `tempfile`: P4-6b, P7-2b; → `rand`: P8-3b.
  - `src-tauri` → `agentdock-orchestrator`: P3-9, P4-3a, P6-2, P6-3 (P4-4, P4-5a, P7-2, P8-3, P8-4 through prerequisites); → `agentdock-policy`: P3-9; → `agentdock-integrations`: P5-4, P7-1a; → `tokio-util`: P6-2.
  - `agentdock-integrations` → `serde`: P6-1a, P7-1a (P5-4 through P6-1); → `serde_json`, `tokio-util`: P6-1a; → `dunce`: P5-3 (unless P5-2, #28, adds it first).
  - `agentdock-policy` → `agentdock-core`, `serde`, `serde_json`: P4-2 (#112 head `cdaa2b4` already has them, with `base64`) or P3-9, whichever merges first.
- **Tauri command registration** (CONVENTIONS §0 rules 8 and 9): P3-9, P3-10b, P4-3a, P4-5a, P4-8 (PR 4: `task_set_approval_mode`, `project_set_approval_mode`, `policy_file_acknowledge`), P5-4, P6-3, P8-3a, P8-3c, P8-3b and P9-2 each add commands, and so do the original packets P6-2, P7-1b, P7-2, P8-1, P8-2 and P8-4 (their §3 already lists `build.rs` and the capability; they predate rule 8, so whoever picks one up also adds its commands to `COMMANDS` in `command_registration.rs`). Each of them edits `src-tauri/build.rs`, `src-tauri/capabilities/default.json`, `src-tauri/src/lib.rs` (`generate_handler!`), the module root `src-tauri/src/commands.rs` (P3-7, PR #116, keeps this file and adds `commands/startup.rs`; no packet creates `commands/mod.rs`, and older packets that name it mean `commands.rs`) and `src-tauri/tests/command_registration.rs`, which the first of them to merge creates (with every command already on main) and every later one extends. Conflicts are adjacent-line only. P4-6b adds no command: it extends P3-10b's `session_config`. The 2026-12-08 packets P1-4, P2-9b, P3-11, P6-4, P8-5b, P8-6a and P8-7 add commands the same way (`command_registration.rs` exists on main `30ea8a1`), and so does P4-7 PR 4 (`policy_settings_load`, `policy_settings_save`, 2026-12-17).
- **`src/ipc/contract.ts` and `src/ipc/contract.test.ts`** (CONVENTIONS §0 rule 10 (a)): P3-10b, P4-4, P4-5a, P4-6b, P4-8 (PR 4: `ApprovalMode`, `ModeDowngrade`), P6-3, P8-3a and P8-3b mirror schema enums there (P4-5b extends P8-3a's notice, not these files); the first of them to merge creates both files, later ones add arrays and table rows. Each lists both files in its §3 (CONVENTIONS §0 rule 2: rule 10 wins). IPC-only value sets are not mirrored here; each has its own fixture under `src-tauri/tests/fixtures/ipc/` (P3-9 `trust_view.json`, P3-10b `session_config_view.json`, P4-4 `approval_values.json`, P5-4 `env_report.json`, P6-3 `acceptance_view.json`, P8-3a `task_view.json`, P8-3c `findings_view.json`, extended by P8-3b; P4-7 `policy_settings_view.json`). Conflicts are adjacent-line only.
- **P3-5b's runtime, on main since `3584f3a`** (merged from `feat/p3-5b-session-runtime`; the line numbers below are at `3584f3a` and equal those first checked at `21ecf02`) already contains uses that harness packets change. **The harness sub-PR that changes the type updates them**:
  - `crates/agentdock-orchestrator/src/session_runtime.rs` `on_event`: an exhaustive `match ev` over `AcpEvent` (line 826 on main) → P4-6a's `AcpEvent::FsRequested` needs an arm (`rg -n "match ev|AcpEvent::" crates src-tauri`).
  - `crates/agentdock-orchestrator/tests/common/mod.rs` struct literals on main: line 361 `TaskStateChangedPayload` (P2-8c `acceptance_ack: None`), 664 `AcpPermissionOption` (P2-8b `name: None`), 670 `ApprovalRequestedPayload` (P2-8b `request_kind: None`), 721 and 762 `ApprovalResolvedPayload` (P2-8b `refusal: None`) (`rg -n "(TaskStateChangedPayload|AcpPermissionOption|ApprovalRequestedPayload|ApprovalResolvedPayload) \{" crates src-tauri`).
  - **`SessionConfig`** (`session_runtime.rs` line 118 on main) carries the per-adapter values the runtime needs, copied from `AdapterConfig` by the launcher (P8-3): `permission_mode: Option<String>` (P3-10b, used between `new_session` and S02), `question_requests: bool` (P4-5a, copied into each `PermissionContext`) and `client_fs: bool` (P4-6a, passed to `AcpConnection::start`). `rg -n "SessionConfig \{" crates src-tauri`: every literal adds the fields (known on main: `tests/common/mod.rs` 299; P8-3's launches when they exist).
  - **`AcpConnection::start`** (`crates/agentdock-acp/src/client.rs` line 155 on main) gains a third argument from P4-6a, `opts: ClientOptions` (`#[derive(Default)] pub struct ClientOptions { pub client_fs: bool }`). `rg -n "AcpConnection::start\(" crates src-tauri`: every call adds it (known on main: `crates/agentdock-acp/tests/client_mock.rs` 32, 100, 124, 142 and `tests/real_agent_e2e.rs` 111 → `ClientOptions::default()`; on main: `session_runtime.rs` 1773 → `ClientOptions { client_fs: cfg.client_fs }`).

## Issue #51 gate tracking

Gate numbering used in every packet header. "Proven by" lists the packets whose tests or manual steps produce the evidence; a gate is met only when all of them are merged **and** the owner's dogfood (P9-2) confirms it on a real repository.

| Gate | Meaning (summary of #51) | Proven by | Status |
| --- | --- | --- | --- |
| G1 | Reproducible build; install, start, close, reopen | P1-1, P1-2, P1-3, P1-4, P2-9, P3-7, P3-11, P5-4, P8-5, P9-1, P9-3 | not started |
| G2 | Real agents (Claude Code, Codex) through ACP: session, prompt, stream, cancel | P3-1..P3-6, P3-10, P3-11, P8-3, P8-6 | not started |
| G3 | Event log persists; real state after interruption and reopen | P2-1..P2-9, P3-5, P3-7, P3-10, P5-3, P8-1, P8-2, P8-3, P8-6 | not started |
| G4 | Each task in its own worktree; two tasks in parallel without interference | P5-1, P5-2, P5-3, P5-5, P8-3 | not started |
| G5 | Git status/diff shown; commits; human confirmation before PR (*Note 2026-12-18, [ADR-0007](../decisions/0007-approval-modes.md): verified in `ask` and `auto` modes; in `skip_confirmations` the user's advance authorization replaces the per-request card and every approval is recorded as `approval.resolved{actor: policy, approval_mode}`*) | P2-8c, P4-3, P4-4, P4-5, P5-1, P7-1, P7-2, P7-3, P8-3b, P8-4, P8-5 | not started |
| G6 | Controlled runner runs tests; PASS/FAIL/BLOCKED with logs; no agent self-reported PASS; real CI evidence | P6-1, P6-2, P6-3, P6-4, P7-3, P8-3, P8-4, P8-5 | not started |
| G7 | Host policy and path escape: denied operations never run; no cross-task access | P2-5, P2-8, P2-9, P2-10, P3-9, P3-10, P4-1, P4-2, P4-3, P4-4, P4-5, P4-6, P4-7, P4-8, P5-3, P5-5, P7-2 | not started |
| G8 | 10 real tasks with the required mix; recovery without data loss; no orphan processes | P2-3, P2-4, P2-6, P3-2, P3-3, P5-5, P6-1, P8-1..P8-6, P9-2 (P9-2b walkthrough first) | not started |
| G9 | Release: traceable commit, release notes, known limits, installer checksum | P9-1 | not started |

*Note 2026-12-18 on G7 ([ADR-0007](../decisions/0007-approval-modes.md)): G7's "no cross-task access" and "link escapes never auto-approved" are verified in the `ask` and `auto` approval modes. In `skip_confirmations` policy approves scope-only path denials (including into other tasks' worktrees), the agent's own force push and commands AgentDock cannot recognize (P4-8 O12). In skip mode the agent can do anything its runtime can do. AgentDock's refusal rules (structural denials, control files, the user's hand-written Deny rules, a card when AgentDock cannot see clearly, `policy.json` change detection) are best effort and are not guaranteed to stop any particular operation. (Owner direction O16, ADR-0007 §4.)*

## Not yet covered (alpha gaps, intentionally out of these packets)

- P8-3b PR 2 without PR 3: the reviewer starts by itself and its verdict is recorded, but nothing shows it and a blocking verdict does not send the task back (ui-mount-map "Transitional state"); PR 2 and PR 3 ship in the same release. PR 3a adds the backend (T27 / T31, the user's review commands, the time limit of the reviewer's turn, `review_findings`); PR 3b shows it in the Inspector "Findings" tab; "Proceed to PR" has no button until P8-5c.
- Nested Job Objects and CPU/priority caps for agent processes (ADR-0002 line 37).
- Unix parent-death handling (`PR_SET_PDEATHSIG`): on Linux a SIGKILLed AgentDock does not take the agent's process group down (P3-2 known gap).
- Agents running inside WSL; WSL path interop (ADR-0002 WT-11).
- TOCTOU between path check and use: re-check before use mitigates it; handle-level protection is not implemented (P4-1).
- Detecting working-tree content changes during a check run (only HEAD is compared; P6-1).
- Transcript compaction and retention; session reattach (S20).
- Worktree removal (#37) and branch cleanup.
- Detecting agents' native bypass/"yolo" modes (#26).
- **Approval modes (P4-8, owner decision 2026-12-18, [ADR-0007](../decisions/0007-approval-modes.md))**: until P4-8's PRs merge there is no ask / skip switch and P4-7's "no skip-confirmations switch" still describes the code. After it merges, skip mode guarantees only five things AgentDock does itself (owner direction O16, 2026-12-19; ADR-0007 §4): AgentDock's own guarded `default_branch_push` needs a person (X1, OQ-7); question cards stay cards, and choice-shaped requests stay cards when the effective mode is skip (Q-shape, until P4-5a: two or more `allow_once` options, one allow kind twice, or ACP kind `switch_mode`; the standard `[allow_once, allow_always, reject_once]` is approved); the task header shows the current mode and the reason for a downgrade (the skip banner appears only when the effective mode is skip); every automatic approval is recorded as `approval.resolved{actor: policy, approval_mode}` (rule id `builtin.mode.skip_confirmations` or the `ui.auto.*` / user-written Allow rule that approved it); after a switch back to ask, later requests are handled as ask. In skip mode the agent can do anything its runtime can do. AgentDock's refusal rules (structural denials, control files, the user's hand-written Deny rules, a card when AgentDock cannot see clearly, `policy.json` change detection) are best effort and are not guaranteed to stop any particular operation. The rules stay as the owner decided them, and AgentDock tries them: a card for `allow_always`-only requests (O4), for requests whose paths could not be checked (`paths_unchecked`, O10, O13: no usable worktree; a `~` or braces path, in a location, a read / search `rawInput` glob or path, an ACP `content` diff, a working directory field (`cwd`, `workdir`, `dir_path`) or a command string AgentDock does not tokenize; a delete target not resolved, readable or found; a location without a path, an edit / move / delete that names no path and whose command (if any) yields none, or a malformed path field; a read or search path that cannot be inspected or missing; too many, too long or too deep paths, diff paths included), for an agent's own ordinary `git push` in a `pr_required` project (X2, O9; in alpha.2 every agent push that the classifier recognizes as `git_push`, because every project counts as `pr_required`) and for AgentDock's own terminal-task cleanup (D11); structural path denials (`DeleteRoot` only for the task's worktree root itself), the control-file denial for app data files such as `policy.json` and the event database (O11), the user's Deny rules for the class or base class and reviewer read-only (O3); and `policy.json` change detection, which evaluates skip as `auto` and says why in the task header until the user confirms on screen or a Settings → Approvals save over an acknowledged file updates the acknowledged digest (O10, O14, O15; a command that rewrites `policy.json` and `policy.ack.json` together is not detected). Known ways around them include commands AgentDock cannot recognize, relative paths with `..`, 8.3 short names, links, and running outside the worktree. Other `unclassified` reasons (a program or `rawInput` field outside the known lists, interpreter code) count as unrecognized (O12) and are approved in skip; that boundary is the coordinator's reading in P4-8 §4. Skip mode approves writes and link escapes outside the worktree (also into other tasks' worktrees), deleting a folder above the worktree root or the user's project folder (`local_path`), the agent's own force push, the agent's own push to the default branch in a tier-0 `direct` project (owner decision O8; from V1), branch deletion, `worktree_remove`, `destructive_command`, `config_write`, `external_write`, `pr_write`, merge (V1), `secret_read` and `unclassified` requests that are not `paths_unchecked`; such a command can rewrite or delete `policy.json`, the event database or the user's project folder (`local_path`) (owner decision O12: a stated limit). AgentDock's own commit and push secret-file checks and the client-fs `SecretPath` / `WorkspaceScope` refusals keep running for AgentDock's own operations; what the agent runs inside its own process is never intercepted (P4-8 §1 Known limitations).
- ACP `terminal/*` (not advertised in alpha). ACP `fs/*` is advertised per adapter (`client_fs`, default off, P4-6); files the agent reads or writes with its own tools or shell are **not** checked by AgentDock, and the UI says so.
- ACP fs paths that need confirmation (`Ask`: 8.3 short names, a missing parent chain) are refused, not sent to an approval card (P4-6).
- Automatic acceptance verification (flipping items from check results) and an agent channel for "claimed" items (P6-3; the contract already allows both).
- Running Linux-only checks inside WSL on Windows (P5-4 only reports them as not run).
- Task deletion and tombstones.
- Automatic resume after crash (alpha shows state; the user resumes).
- "Mark all as read" in the Sentinel inbox.
- `.gitattributes` for line endings in the repo itself.
- Policy rules beyond P4-7's three auto-approve switches: editing Deny rules, per-project rules, resetting a broken `policy.json`, a `system.*` event for rule changes and a per-task snapshot of the rules (P4-7 non-goals and Deviations; V1 list). P4-7's rule-change log goes nowhere in alpha: no `tracing` subscriber is installed.
- Folder picker for "Add project" (needs `tauri-plugin-dialog`, not audited; P2-9b uses a path text field; open question 29).
- ACP `authenticate` (alpha never calls it; P3-11 shows the agent's sign-in methods; open question 30).
- Removing the unused `worktrees` directory that `bootstrap` creates in the data folder (task worktrees live next to each repository, WT-1, so the move to Local does not touch them; P1-4 does not copy the empty directory).
- A GitHub CLI check (`gh` installed and signed in): the environment check (P5-4) has no `gh` probe; onboarding (P9-3) shows a fixed `gh auth login` hint and the P9-2b walkthrough signs in by hand (step 4). A missing or signed-out `gh` shows up only when the PR phase (P8-4) fails.
- Antigravity (`agy acp`) is experimental (P3-12) and not part of any alpha gate or the P9-2b walkthrough.
- Highlight-and-comment on a plan or diff (V1; see the V1 list).
- A task summary page built by AgentDock from its own records (V1; the facts are already in the Inspector tabs and the PR panel in alpha).
- Opening a task's folder in Explorer from an error (`reveal_path`): alpha has no opener plugin; P8-7 dropped it (review round 4).
- `SessionSwitcher` and `ProgressRail` (on main, mounted only in the browser preview, `src/App.tsx` 295 and 306 at `30ea8a1`) stay out of the desktop shell in alpha: P8-6b's session tabs and P8-5a's task list replace them; V1 decides whether to remove or reuse them ([ui-mount-map.md](ui-mount-map.md)).
- `adapters.json` edited by hand outside the app: P3-11's program / args confirmation (`adapter_launch_preview`, `shown_digests`) only guards saves through the Settings screen; a hand-edited entry is launched without a new confirmation (the file is in the user's own app data folder).
- P2-10's manifest reads on Windows: the canonical-path check before and after opening a file narrows, but does not close, the window in which a parent directory is swapped for a junction (no handle-based `GetFinalPathNameByHandleW` check in alpha); the same limit as P4-1's TOCTOU line above. A wrong read can only change a tier **suggestion** the user still has to accept.
- Error messages that name the next action for every code (P8-7, beta).
- **Policy tier effects beyond stricter approvals** (P2-10): tier 0 pushing directly to the default branch and per-tier allowed target branches. Both need a new guarded operation kind (for example `default_branch_push`) in `execute_guarded` (P7-2a), a matching `OperationKind` / `PolicyClass` contract change, and tests that it is refused for tiers 1–4, refused without a user-created rule, and never replayed after a crash. In alpha every tier keeps P7-2a's push invariants.
- A user-editable tier rule file and more detector ecosystems (Go, `pyproject.toml`, Maven); alpha ships the built-in table only (P2-10a).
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
13. **ADR-0003 open questions the packets assume**: Q3 `auto_resume_policy` both off (P8-3 never arms auto-resume); Q7 policy may approve `pr_create`/`pr_update`/`pr_comment`/`external_write`, and `git_push` only through a user-created rule (P4-3); Q8/Q14 one forwarded permission per session at a time, later requests are held in a per-session FIFO that exists only in P3-4 (P4-3 has no queue; a second blocking approval of one task is refused, never queued). 2026-12-17 (P4-7 Q1, 協調者代決，待擁有者確認): Q7 is narrowed: after P4-7 PR 3a no policy rule approves `git_push`, `pr_write` or `external_write`; only `read_only`, `workspace_edit` and `command` can be policy-approved. *Note 2026-12-18: Q7 is closed by [ADR-0007](../decisions/0007-approval-modes.md): in `skip_confirmations` a policy may approve every host-policy approval except the cases that ADR keeps.*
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

Items 29–39 (real-use alpha, 2026-12-08 and 2026-12-09) are defaults the packets adopt; the owner can change them.

29. **Folder picker** (P2-9b, P9-2a): adding `tauri-plugin-dialog` needs a dependency audit; until then "Add project" is a path text field and the dogfood export path is typed or defaulted.
30. **ACP `authenticate`** (P3-11): never called in alpha; the connection test lists the agent's sign-in methods and the user signs in with the agent's own CLI. Revisit after the owner's walkthrough (P9-2b step 4) shows whether Claude Code or Codex need it.
31. **Stale `FROZEN` table in `lint_packets.py`**: it says P4-2 is "open implementation PR #112" (merged) and P8-2 is "open implementation PR #27" (#27 is a Node reference PR, ADR-0004), and it does not list packets merged since (for example P2-8, P3-9, P3-10, P4-3, P4-4, P5-2..P5-4, P6-1, P6-3, P7-1, P7-3, P8-1). This PR does not change the script; P8-2 and P3-8 only received dated notes. Owner to decide whether a follow-up PR updates the table (which would make lint check P8-2's §2 against the graph).
32. **Demo data** (P8-5a): removed from the desktop (Tauri) path; kept only for the non-Tauri browser preview. Alternative: delete it entirely.
33. **Antigravity terms** (P3-12; owner decision 2026-12-23, replaces the self-declared account type): the user confirms the terms and risks once, whatever the plan; not confirmed, or confirmed for another version of the text, fails closed. An unreadable agy version also fails closed.
34. **Commit-message draft** (P8-5b): asked from the implementation session with an orchestrator prompt; the user always edits or confirms. Alternative: no agent draft at all.
35. **"Needs you" grouping** (P8-5a): `failed` stays in "Needs you" until opened (P8-2's acknowledgement once merged, before that only within the current run).
36. **Declaration file format** (P2-10a): `.agentdock/policy.json` (JSON, `schema_version` / `tier` / `reason`) was chosen over `.agentdock/policy.toml` (needs a TOML parser as a new direct dependency) and a fixed `AGENTS.md` section (free-form, agent-edited prose); see `docs/architecture/project-policy-file.md`. Owner to confirm.
37. **Declaration changes and workspace trust** (P2-10a): the declaration is read only for a trusted root, but a later edit of `.agentdock/policy.json` does not revoke trust (P3-9's rule table does not list it); the change is visible only through its hash in the next assessment. Alternative: add it to P3-9's built-in trust rules so any edit asks for trust again.
38. **Detector rule set** (P2-10a): the alpha table (static-site files, unless a language manifest or source file is present, and docs-only → 0; CI workflow files → 2, evidence only; payment / auth / exchange SDKs → 3; TLA+ files and Raft crates → 4; none → 2) is the packets' proposal; owner to confirm the lists. There is no tier-1 rule and no author-count signal in alpha: the P5-1 Git wrapper refuses `git log` (review round 2); counting authors needs a new read-only `log` shape with its own safety tests (V1 list). A global CLAUDE.md reference to the declaration format is the owner's decision and outside this repository.
39. **Command Allow rules at tier 3–4** (P2-10b): `tighten` turns a policy `Approve` into `AskUser` only for `git_push`, `pr_write` and `external_write`; a user-created Allow rule for `command` still auto-approves at tier 3 and 4 in alpha (the rule is the user's own explicit choice, and commands run inside the task worktree). Alternative: tier 3–4 also ask for every command, which makes rules for commands useless there. Either way the tier only affects requests that reach AgentDock (ADR-0002 APR-11). 2026-12-17 (P4-7 Q2, 協調者代決，待擁有者確認): tier 4 also asks for `command` even with an Allow rule; tier 3 is unchanged and its `command` Allow rules still auto-approve (open question 40). Wired by P4-7 PR 1 (PR #235); `docs/architecture/project-policy-file.md` and P2-10 (§1, §5 step 6, as notes) say so. Until P2-10b merges nothing writes a tier, so every project is tier 2 and neither tier row triggers in alpha. P2-10b to-do: when tier writes go live, re-read the tier inside the transaction that records the approval, or re-read and `tighten` again before recording (P2-10 §11). *Note 2026-12-18: P4-8 D3 caps the approval mode of a tier 3 / 4 project at `auto`, so `skip_confirmations` never reaches this case.*

Item 40 (2026-12-17) records decisions the coordinator made while the owner was away (協調者代決，待擁有者確認); the owner can overturn each one.

40. **P4-7 auto-approve settings, Q1–Q12** (協調者代決，待擁有者確認; Q10–Q12 added 2026-12-17 after review round 1 of #230): Q1 the engine allow-list is `read_only`, `workspace_edit`, `command`; Allow rules for any other class are ignored and logged, the file is not refused (a deviation from P4-3's `created_by_user` push rule). Q2 tier 4 also asks for `command`, tier 3 unchanged (supersedes the default of item 39 for tier 4); fact: no production path records a tier before P2-10b (wave 14), so every project is tier 2 and Q2 does not fire in alpha, PR 1 is a safeguard. Q3 the tier wiring is split out of P2-10b as P4-7 PR 1. Q4 no event for rule changes, a log with digests only (no subscriber in alpha, so it is not visible); an event is V1. Q5 policy answers `allow_once` only; a request whose recorded options hold `allow_always` but no `allow_once` asks the user. Q6 `read_only` auto-approval excludes git commands. Q7 global rules only. Q8 no "Reset" for a broken file; "Copy path" instead of "Open folder", because alpha has no opener plugin. Q9 agent-native auto modes are explained in the UI, `FORBIDDEN_PERMISSION_MODES` is not extended; opencode's `--auto` is refused by the opencode adapter's own packet. Q10 `command` auto-approval excludes ACP `kind: fetch` (any URL) and any command whose program is git; they always ask; it does not reach what a repository script or build run by `command` (`npm|pnpm|yarn run <script>`, `make <target>`) does itself, and the screen says so (round 2). Q11 `read_only` auto-approval excludes reads that name a path matched by `fs_guard::is_secret_read` (`.env`, keys), judged on root-relative forms; round 2 decision (a): folder searches and listings are not covered and the screen says so, the stricter design is a V1 candidate. Q12 `workspace_edit` auto-approval excludes every delete and move, derived from the checked paths and move fields (Codex patches included), not from the kind (ADR-0002 APR-10). Round 2 (N5): an ACP kind allow-list (`read_only`: read, search, think, execute; `workspace_edit`: edit; `command`: execute); an absent or unknown kind asks. Before P4-7 PR 3c, hand-written Allow rules on main approve fetches, deletes, moves and secret reads; the `v0.1.0-alpha.1` release notes list it. Not implemented: a snapshot per task (ADR-0002 PRL-4 is read as a review/PR/CI loop requirement; P4-7 Deviations). Round 3 follow-ups (協調者代決，待擁有者確認): read-tool wildcard reads (`**/.env`, `keys/*.pem`) and the worktree root itself are also not covered by Q11, and the screen says so; the lexical form uses the canonical working directory (no new classifier parameter), so a worktree reached through a junction or an 8.3 name never auto-approves absolute-path reads (Known limitation; passing the configured cwd is a V1 candidate); PR 5b merges only with PR 3c's per-switch record of the kinds each adapter sends. *Note 2026-12-18: P4-7's non-goal "no skip-confirmations switch" is lifted for the AgentDock approval mode by [P4-8](P4-8-approval-modes.md); P4-7 itself is unchanged.*

Item 41 records the owner's answers (O1–O7 "全部照建議" and O8–O11 of round 2 on 2026-12-18, O12–O15 of round 3 and the direction O16 of round 4 on 2026-12-19); these are decisions, not defaults.

41. **P4-8 approval modes, O1–O16** (Owner decisions 2026-12-18 and 2026-12-19; 42 is added by P2-11 (#263)): O1 AgentDock's commit and push secret-file checks are kept in skip mode; O2 the `secret_read` card is auto-approved in skip mode, the client-fs `SecretPath` and `WorkspaceScope` refusals are kept and the UI copy says so; O3 the auto-deny list (structural path denials, user-written Deny rules, reviewer read-only) is accepted; O4 a request that offers only `allow_always` still shows a card; O5 the Q-shape transition is accepted, and P4-5a is done first if the S0 measurement finds a missed question; O6 P4-8 is scheduled into `v0.1.0-alpha.2` (the draft first said after alpha; the last open question recommended alpha.2 and the owner followed the recommendation); O7 ADR-0007 is approved; O8 an agent's own force push and an agent's own push to the default branch in a tier-0 project are auto-approved in skip mode; O9 X2 is final (see item 43); O10 `paths_unchecked` shows a card and a `policy.json` in status `Ignored` lowers skip to `auto`; O11 an agent's writes to AgentDock's own control files are a structural denial; round 3 (2026-12-19): O12 the limit is stated (skip approves unrecognized commands, which can rewrite or delete `policy.json`, the event database and the project root); O13 a complete definition of `paths_unchecked`; O14 change detection of `policy.json` by its digest lowers skip to `auto` until the user confirms on screen (best effort); O15 `TaskView.effective_approval_mode` and `approval_mode_downgrade` show the downgrade; round 4 (2026-12-19): O16 "改成『略過模式沒有保證』": the documents guarantee only five things AgentDock does itself (X1, question cards and Q-shape, the mode chip with the downgrade reason, the per-request record, switching back to ask), and the earlier refusal and card rules (O3, O9, O10, O11, O13, O14) are best effort. The coordinator decisions P4-8 D1–D11 (listed in ADR-0007 Status and P4-8 §1 "Coordinator decisions"; D4 batch approval on a switch to skip, D10 merge in skip mode and D11 the terminal-task cleanup card change what the owner sees) and the mechanisms of the packet remain defaults the owner can overturn (see also item 43 (c)).

43. **Skip-mode scope of agent pushes, X1 and X2; items the coordinator added** (X1, X2 and O8 are owner decisions of 2026-12-18; round-2 to round-4 reviews of PR #262 / #263; both PRs carry this item with the same text): (a) in skip mode an agent's own force push (class `force_push`, which includes a `gh api` ref update with `force` and a GraphQL `updateRef`) and an agent's own push to the default branch in a tier-0 `direct` project (from V1, because every project counts as `pr_required` before P2-11 PR 4a) are auto-approved (owner decision O8). Also auto-approved, by the owner's decision 2 ("no exception", P4-8 §1 "What skip mode approves") and not by O8: an agent's own push to another branch in a `direct` project (X2 does not apply there), an agent's own `gh api` write to GitHub (class `external_write`, for example a `git/refs` PATCH without `force` or a `contents` PUT with `branch` set to the default branch, which update the default branch directly), an agent's own branch or ref deletion (`branch_delete`), `pr_merge` and `destructive_command`; and, by O12, a `git push` with git options or arguments AgentDock does not parse, which the classifier turns into `unclassified` whatever directory it names (`git -C`, the worktree itself included, `git -c`, `--git-dir`, `--work-tree`, a push to a URL or a path, `--`, a wildcard refspec; `classify/rules.rs` 2045–2054, 2518–2528, 2542–2544), an ordinary `git push` whose working directory (`rawInput` `cwd` / `workdir` / `dir_path`, or a `cd` in the command) or a location of the request lies outside the worktree, for example in the user's project folder or another task's worktree (the classifier raises it to `unclassified`, `classify.rs` 1863–1867 and 2335–2341, and X2 matches only class `git_push`), and a push or ref deletion through a program the classifier cannot recognize (`unclassified` that is not `paths_unchecked`); AgentDock's own guarded `default_branch_push` is human-approved in every mode (OQ-7 = A, X1). No document may say that pushing to the default branch always needs the user. In skip mode the agent can do anything its runtime can do. AgentDock's refusal rules (structural denials, control files, the user's hand-written Deny rules, a card when AgentDock cannot see clearly, `policy.json` change detection) are best effort and are not guaranteed to stop any particular operation. (Owner direction O16, 2026-12-19.) (b) X2 (a best-effort rule, ADR-0007 §4): when the effective delivery is `pr_required`, an agent's own ordinary `git push` shows a card in skip mode, and AgentDock's own push of the task branch is approved; the draft's X2 "asks when `pr_required`" was approved with OQ-3, and the owner confirmed the card in round 2 (O9). Fail closed: Legacy, unreadable and pre-P2-11 projects count as `pr_required`, so in alpha.2 every agent push that the classifier recognizes as `git_push` shows a card in skip mode. (c) Coordinator decisions listed here for the owner (defaults the owner can overturn): reading the owner's "an agent's own ordinary `git push`" as source `acp_permission` and class `git_push` (X2); reading O8's "tier 0 project" as a tier-0 project whose effective delivery is `direct_push_allowed` (a tier-0 project on `solo` or `team`, both `pr_required`, shows a card for an agent's push under X2, O9); a project-level workflow tightening not reaching a running task (deviation from ADR-0002 PRL-4, P2-11 D31; P4-8 D2 is the same kind of deviation for the approval-mode default); the exact W6 definition of "two failed reviewer rounds" (P2-11 D30); the P3-14 D19 mechanism (hide Claude in the Rust view model); P4-8's two deviations from Antigravity (no global approval-mode level, which stays inside the owner's decision 4: a project default and a per-task choice; the mode selector is a chip in the task header, not in the composer); and the mechanisms of P4-8 O13–O15 (the `paths_unchecked` site table and its boundary with O12, that is which `unclassified` reasons count as unrecognized; the `policy.ack.json` file; the `policy_file_acknowledge` IPC). The P8-8 deviation row 15 (review group) is not on this list: the owner accepted it for alpha.2 on 2026-12-19 ("alpha.2 先接受"). Sync note: whoever merges second keeps this text unchanged.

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
- **`pr_published_this_round` vs Rule 5 (found in PR #152 review)**: `state-machines.md` line 175 requires a `git_push` that `succeeded` (or `reconciled_applied`) *in the current PR round* for T34 / T08, and says a second round needs a new push. `checkpoint-and-replay.md` line 104 (Rule 5) forbids a second operation with the same `idempotency_key` once one `succeeded` ("the work is done and must not be redone"), and the `git_push` key is `remote`, `ref`, `expected_sha` (lines 71–83). So when a later round pushes the same HEAD, P7-2a's `push` returns `AlreadyDone` without events and `pr_published_this_round` never becomes true: T34 is unreachable for that round. Owner decision needed: either the round fact accepts a successful push of the same sha from an earlier round, or the push identity includes the round. Until then P7-2b and P8-3 must not rely on T34 firing after a same-sha `AlreadyDone`.
- **Left for P7-2b (from PR #152 review; not in P7-2a)**: items (1) and (2) are done in P7-2b-1 (`range_sensitive_files`, `sole_url`; P7-2 §5 step 5.2); `create_pr` and its reconciliation are done in P7-2b-2; (3) is done in P7-2b-3, without `task_commit` (`task_done` commits) and with the read-only `task_pr_preview`. (1) highest priority: before a push, check the file names in `base..expected_sha` with `is_sensitive_path` (P7-1 change set) — `commit_all` checks only the commit it makes, so a commit made outside AgentDock is pushed unchecked; (2) `remote.origin.pushurl` different from `url`: the push goes to the push URL while `ls-remote` (effect fallback and `reconcile`) reads the fetch URL, so evidence can name the wrong remote — refused when they differ (`PushUrlDiffers`; the config is read again inside the effect right before git runs: a change after approval ends `failed{none}`); (3) the Tauri commands of §3 (`task_commit`, `task_push`, `task_create_pr`, `operation_reconcile`), registered in `build.rs`, `capabilities/default.json`, `generate_handler!` and the `COMMANDS` list of `src-tauri/tests/command_registration.rs` (CONVENTIONS §0 rule 8), with an IPC error code for every `PublishError` variant and its `contract.ts` mirror.
- PR #152 changed `docs/tasks/P5-1-git-cli-wrapper.md` line 136 (the `push` flags) although P5-1 is frozen: `git.rs`'s `the_task_doc_and_the_subcommand_allowlist_agree_both_ways` requires the document to match the wrapper allowlist, so a packet that changes a subcommand's flags also changes that line (a linked change, not a P5-1 revision).
- `docs/tasks/P5-1-git-cli-wrapper.md` (frozen) says `config` is never run; since PR #159 the wrapper itself runs one fixed read-only `git config --type=bool --get remote.<name>.mirror` (`Git::remote_is_mirror`, after the same preflight), outside the caller allowlist. The `git.rs` module documentation lists this exception; the P5-1 surface text does not.
- Done in P7-2b-3 of the next two entries: (a) of both; (b) of P7-2b-2 through `task_pr_preview` and its digest (`PublishError::PreviewChanged`; the UI must show the text, `ui-mount-map.md`); the state for (d) of P7-2b-2 (`PublishedPr.state`); for (b) of P7-2b-1, P8-3a's base checkpoint right after the worktree exists (`tasks/scheduler.rs`, `prepare`) is on main; (g) of P7-2b-2: the push card and its recorded `description` name the github.com repository, the effect pushes only to the URL read before the card, and `reconcile` answers `undeterminable` when `origin` names another repository (an operation recorded without one keeps the old rule). Open for the owner: a commit pushed to one repository counts as pushed (`AlreadyDone`, nothing is sent) after `origin` was pointed at another one, because the `git_push` key has no repository; a second PR of the same branch and base after the first was closed (d); `failed{none}` or `outcome_unknown` (i); a recorded PR that can no longer be read, or is still open in the repository `origin` named before, keeps every new PR of the task refused; the user-approved exception for `.env.example`. Decided by the owner on 2026-12-23 and done in P7-2b-4: after a PR creation with an unknown outcome, also when it was reconciled `not_applied` or `undeterminable`, only the same base can be used again until a PR is recorded (`PublishError::BaseLocked`, `pr_base_locked`; P7-2 §5 step 2.11). Until P8-3b brings T28 to the UI no task reaches `pr`, so these commands answer `wrong_task_state`.
- Hand-over from P7-2b-2 (`PublishService::create_pr`, `reconcile` for `pr_create`; backend only) to P7-2b-3 and P8-4: (a) wire `with_github(GitHubAccess)` with an absolute `body_dir` under app data (a hard kill of the host can leave a `pr-body-*.md` there; nothing sweeps it yet) and add IPC error codes for `UnsupportedRemote`, `SecretInText` (also a home directory path in the text), `NotPushed`, `NoRemote`, `InProgress`, `NeedsReconcile` and `Gh(..)`. (b) The approval card shows the title (80 characters), branches and repository, not the body: the target of `pr_create` has no field for it, so the UI must show the whole body before `task_create_pr` is called, or the contract gets a field. (c) `reused_existing: true` means the title, body and base sent now were not used (`false` is not proof that they were, when `gh` printed no URL: see `PublishedPr`); an open PR of the branch into another base is returned as it is. (d) When the recorded PR was closed on GitHub, `create_pr` with the same base keeps returning it (Rule 5: the same work is never redone); a new PR of the same branch and base needs an owner decision. (e) `pr_create` has no repository in its identity; `reconcile` compares `origin` with the repository at the end of the recorded `target.description` and answers `undeterminable` when they differ. Do not reword that end without changing `recorded_in`. (f) A repository renamed or transferred on GitHub while `origin` keeps the old name is `Gh(RepoMoved)`: the UI tells the user to run `git remote set-url origin` with the current name. Not detected: the old name was given to a new repository afterwards (no repository id is recorded), then `reconcile` can say `not_applied`. (g) The same question for `git_push` (P7-2a) is open: its target records only the remote name, so when the user points `origin` at another repository while a push is `outcome_unknown`, `ls-remote` finds no ref there and `reconcile` says `not_applied`. A renamed repository is fine (`ls-remote` follows the redirect), and a repeated push of the same sha to the same ref publishes nothing twice. (h) When the recorded PR belongs to the repository `origin` named before and `origin` names another one now, `create_pr` with the same base still returns the old PR (the key has no repository): the UI shows the PR's repository. (i) `gh pr create` ending with a positive status, no URL and an empty lookup is `failed{none}` (P7-2 §5), although a dropped connection after GitHub created the PR ends the same way; owner decision whether that becomes `outcome_unknown`.
- Hand-over from the P7-2b-1 review (PR #172) to P7-2b-3 and P8-3: (a) the IPC error codes must tell `MirrorRemote`, `PushUrlDiffers`, `NoBase` and `SensitiveFilesInRange` apart (the file names travel as structured data, not inside the message) and carry a fix hint in zh-TW and en-US: for `PushUrlDiffers` check `remote.origin.pushurl`, `url.*.pushInsteadOf` and a second `url` (never show the URL itself, it may carry credentials); for `SensitiveFilesInRange` say which commit brought which file and that the history must be rewritten and verified again. `is_sensitive_path` also flags `.env.example` and test `.pem` fixtures, also when merged in from upstream: whether the owner wants a user-approved exception is open. (b) The first `task.checkpoint_recorded` with a worktree is the range base; until P8-3 writes its base checkpoint right after creating the worktree, that is `commit`'s own checkpoint and the agent's earlier commits are not in the range: P8-3's base checkpoint is a hard prerequisite for P7-2b-3 exposing `task_push`. (c) `PublishService::commit` returning `Write(Git(_))` means "may have committed": P8-3's `implementation_done` flow must read HEAD again and not assume nothing was committed. (d) `publish::base_sha` and `src-tauri/src/commands/changes.rs` hold the same "first worktree checkpoint" rule twice; share one function when either changes.

## V1 packets still to write (after alpha)

Not written yet; listed so the scope is visible.

- Worktree removal and branch cleanup with approval (#37; WT-5, WT-6).
- `pr_update`, `pr_comment` and user-approved `pr_merge` execution (merge stays user-only). *Note 2026-12-18 ([ADR-0007](../decisions/0007-approval-modes.md)): "user-only" holds in the `ask` and `auto` approval modes; in skip mode the merge approval is given in advance and recorded per request.*
- Bypass-mode detection and indicator (#26, UX F8 / §9).
- Policy rules beyond P4-7 (the three auto-approve switches moved to alpha on 2026-12-17): Deny rule editing, per-project rules, reset of a broken file, a rule-change event (P4-7 Q4), a per-task snapshot (ADR-0002 PRL-4 reading), an "Open folder" button once an opener is audited. Approval modes (ask / auto / skip confirmations) are not on this list: they are P4-8, scheduled for `v0.1.0-alpha.2` (owner decision 2026-12-18).
- Event-stream subscription replacing all polling (generic; P8-2 covers the first part).
- Transcript compaction, retention and export.
- Session reattach (S20) and automatic resume policy.
- ACP `terminal/*` capability with Rust-side scope enforcement (`fs/*` moved to alpha, P4-6); an approval card for `fs` paths that need confirmation.
- Automatic acceptance verification and the agent "claimed" channel (P6-3 follow-up).
- OS-level sandbox for agents (#62).
- Nested job / CPU caps; Unix parent-death handling.
- Code signing and auto-update; MSI / winget.
- Remote or cached check execution (#47, #48).
- A task summary page from AgentDock's own records (checks, changes, approvals, acceptance; never the agent's self-report), item 4 of the Antigravity report's first five (review round 4).
- Inline review comments (UX-66), including highlight-and-comment on an agent's plan or diff that is sent back to the agent as a prompt (interaction pattern seen in Antigravity's review flow; 2026-12-08).
- Multi-repo / fork push support.
- Policy tier V1: tier 0 direct push to the default branch and per-tier target branches as a new guarded operation (see "Not yet covered"); user-editable detector rules; a read-only `git log` shape in the P5-1 wrapper (with safety tests) and an author-count signal for tier 1 (README open question 38).
