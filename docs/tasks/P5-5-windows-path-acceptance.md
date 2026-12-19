# P5-5: Windows and path acceptance tests from the T3 Code review (worktree release after cancel, symlink permission errors, `.cmd` shims, link escapes never auto-approved)

> **繁中摘要**：T3 Code 研究報告把幾個 Windows 與路徑情境標為 alpha 驗收條件；相關的包（P3-2、P3-6、P4-1、P4-3、P5-2）都已合併，正文不改，改由本包補驗收測試（只有一處小型錯誤分類需要改程式）。(1) **程序還在 worktree 內時 worktree 刪不掉**：AgentDock alpha 不刪 worktree（#37），但要保證取消或關閉 session 後，AgentDock 啟動的整個程序樹都已結束、沒有程序把 worktree 當 cwd，使用者能自行刪除；Windows CI 實測 `shutdown` 後 `remove_dir_all(worktree)` 成功。(2) **沒開 Developer Mode 時建立 symlink 回 EPERM**：AgentDock 自己不建立 symlink；Git 依 `core.symlinks=true` 在 worktree 裡建 symlink 失敗時，P5-2 目前只回籠統的 `GitFailed`，本包加一個 `WorktreeError::SymlinkNotPermitted`，畫面說明可開 Developer Mode 或改 `core.symlinks=false`（不替使用者改設定）。(3) **`.cmd` shim**：T3 報告說「用 shell 啟動」；repo 規則是永不啟動 `.cmd`、改用 `node` + script（以 repo 為準），既有測試 `cmd_shim_rejected_case_insensitive`、`grok_and_gemini_npm_cmd_shims_rejected` 就是證據，本包在 Windows CI 確認它們有跑。(4) **ACP 路徑先解析 realpath、判斷不了就不自動核准**：policy 層已有測試，本包補一個走完整 `ApprovalService` 的端到端測試：worktree 內的 junction／symlink 指向外部時，即使有允許規則也不自動核准。模型等級：一般模型實作＋強模型審查。

Issues: #8, #9, #6 | Gate (#51): G4 (worktrees), G7 (path escape), G8 (no orphan processes) | Model tier: **S/R**

Size (CONVENTIONS §0 rule 5): about 280 changed lines, mostly tests (`worktree_release.rs` ~120, the classification and adversarial tests ~80, one enum variant with its mapping ~30, the mock scenario ~40, messages ~10), one PR.

Line numbers refer to main `30ea8a1` (2026-12-08).

## 1. Goal and non-goals

Goals (each item is an alpha acceptance condition from the T3 Code report, `pingdotgg/t3code` at `09c12722`, used as a design reference only):

- **A. Worktree released after cancel / close (Windows).** After `SessionRuntime::shutdown(..)` returns for a session whose agent started a child process with the worktree as its cwd, no process started by AgentDock remains, and `std::fs::remove_dir_all(worktree)` succeeds within 5 s on Windows (where a process cwd or open handle blocks deletion). AgentDock itself still never deletes a worktree in alpha (#37); the test deletes it to prove nothing holds it.
- **B. Symlink permission errors are named.** When `git worktree add` or the checkout inside it fails because Windows refused to create a symbolic link (no Developer Mode and no `SeCreateSymbolicLinkPrivilege`), P5-2's `create` returns `WorktreeError::SymlinkNotPermitted` instead of `GitFailed`, with the same rollback as `GitFailed` (`undo` text), and the UI text says: "Git could not create a symbolic link in the new worktree. Turn on Windows Developer Mode, or set `core.symlinks` to `false` for this repository, then retry." AgentDock changes no setting. Detection is by Git's message on stderr; the exact text is confirmed on Windows during implementation (step 3).
- **C. `.cmd` shims are never started.** Repo rule (P3-2, P3-6, CONVENTIONS §7): a `.cmd` / `.bat` / `.ps1` launch target is refused and discovery offers `node` + script. Evidence already on main: `crates/agentdock-acp/tests/adapters_config.rs` 91 (`cmd_shim_rejected_case_insensitive`) and 524 (`grok_and_gemini_npm_cmd_shims_rejected`), `crates/agentdock-process/src/lib.rs` 120 (`shell_shim_ext`). This packet only makes sure the `rust-windows` CI job runs them (§7) and adds nothing else. The T3 report's alternative (start the shim through `cmd.exe`) is not adopted.
- **D. Link escapes are never auto-approved, end to end.** An ACP permission request for a path inside the worktree that is a junction (Windows) or symbolic link (Unix) to a directory outside the worktree, with a user policy rule that would allow the operation inside the worktree, is not approved by policy: it is denied (outside scope) or waits for the user (`Ask`), never `approved` by actor `policy`. The policy layer already resolves real paths (`crates/agentdock-policy/src/path_scope.rs`, `ScopeDecision::Ask` line 59; tests `crates/agentdock-policy/tests/path_scope_fs.rs` 103–123 and `classify_hostile.rs` 1427); this test goes through `ApprovalService` like `ask_path_waits_for_user_despite_allow_rule` (`crates/agentdock-orchestrator/tests/approvals_adversarial.rs` 993). *Note 2026-12-18 ([ADR-0007](../decisions/0007-approval-modes.md)): this holds in the `ask` and `auto` approval modes. In `skip_confirmations` mode policy approves scope-only path denials and path `Ask`, which includes link escapes and other tasks' worktrees; structural denials (DeleteRoot, UNC and the rest of the P4-8 D7 list) still refuse for a path AgentDock can see, and a command AgentDock cannot recognize is approved (P4-8 O12). The end-to-end tests of this item run in `auto` mode.*

Non-goals: deleting worktrees (#37); enabling Developer Mode or editing Git config for the user; starting shims through a shell; new policy rules.

## 2. Prerequisites and parallel work

- Prerequisites: P3-2 (Job Object), P3-5b (`SessionRuntime::shutdown`), P4-3a (`ApprovalService`), P5-2 (`WorktreeError`, `create`).
- Parallel: P1-4, P2-9, P3-11, P6-4.
- Overlap with open PRs: #149 (P4-4 follow-up) edits `crates/agentdock-orchestrator/tests/approvals_adversarial.rs` (part D adds tests there) and `src/i18n/messages.ts`; P5-5 starts after #149 is merged and rebases on it. #147 (P6-2) also edits `src/i18n/messages.ts` (adjacent entries only).
- Dependant: P9-2b (the walkthrough repeats A and B by hand on the owner's machine).

## 3. Files

New:

- `crates/agentdock-orchestrator/tests/worktree_release.rs` (A)

Modified:

- `crates/agentdock-integrations/src/worktree.rs` (B: `WorktreeError::SymlinkNotPermitted { undo: String }`, adds a variant to P5-2's enum; the stderr classification next to the existing `GitFailed` mapping)
- `crates/agentdock-integrations/tests/worktree_create.rs` (B: classification test)
- `crates/agentdock-orchestrator/tests/approvals_adversarial.rs` (D)
- `crates/agentdock-mock-agent/src/scenarios.rs`, `crates/agentdock-mock-agent/README.md` (A: scenario `child-in-cwd`: on `session/new` start one child process of itself in `sleep-forever` mode with the session cwd as its working directory, then behave like `echo`; README "Shared files" rules for scenarios)
- `src/i18n/messages.ts` (B: the message, en + zh-TW)
- Ripple (search-driven, CONVENTIONS §0 rule 6): `rg -n "WorktreeError::" crates src-tauri src` (every exhaustive `match` and every IPC mapping gets `SymlinkNotPermitted`; at `30ea8a1` there is **no hit outside `agentdock-integrations`** (`src/lib.rs`, `src/worktree.rs`, `src/worktree/probe.rs`, `tests/worktree_create.rs`), so on today's main the change stays inside that crate); the IPC / failure code is `worktree_symlink_not_permitted`. The user sees that code only once P8-3a's `TaskError::Worktree` (P8-3 §4) is mapped to IPC codes: if P8-3a has merged when this packet starts, the `rg` above finds that mapping and this packet adds the arm; if not, P8-3a's exhaustive match must map `SymlinkNotPermitted` to `worktree_symlink_not_permitted` (the UI part of B is then verified in P8-3a, not here).

Crate deps used: agentdock-integrations: thiserror; agentdock-orchestrator: agentdock-acp, agentdock-core, agentdock-policy, agentdock-store, tokio; agentdock-mock-agent: serde_json

## 4. Public types and signatures

```rust
// crates/agentdock-integrations/src/worktree.rs — WorktreeError gains (adds a variant to P5-2's enum):
//     #[error("Git could not create a symbolic link in the worktree; {undo}")] SymlinkNotPermitted { undo: String },
/// Pure: true when Git's stderr says a symbolic link could not be created for lack of permission.
pub(crate) fn is_symlink_permission_error(stderr: &str) -> bool;
```

No new public type otherwise.

## 5. Implementation steps

1. Write the §6 tests.
2. A: add the `child-in-cwd` scenario; the test launches a session through `SessionRuntime` with `cwd` = a temp worktree (P5-2 test helper), waits until the child exists, calls `shutdown(Cancelled)`, then retries `remove_dir_all` for up to 5 s. On Unix the test also asserts that no process with that cwd remains (`/proc/*/cwd` on Linux; skipped on macOS).
3. B: on a Windows machine without Developer Mode (the owner's, or a CI runner if its policy matches), reproduce with a repository that contains a symbolic link and `core.symlinks=true`; copy the exact stderr line into the unit test as a constant with the Git for Windows version in a comment. If the machine cannot reproduce it, keep the classifier to the line documented by Git for Windows' source and say so in the PR (it is then "implemented, not reproduced").
4. B: `create` maps a failed `git worktree add` whose stderr matches to `SymlinkNotPermitted` with the same rollback and `undo` text as `GitFailed`.
5. D: in `approvals_adversarial.rs`, create `<worktree>/escape` as a junction (Windows, `mklink /J` equivalent through the test helper of `path_scope_fs.rs`, no privilege needed) or a symlink (Unix) to a temp directory outside; user policy file with a rule allowing `write` inside the worktree; the mock agent requests a write to `escape/file.txt` → the approval is denied by scope or left pending for the user; it is never `approved` by `policy`.

## 6. Tests to write first

| Test | File | Expected |
| --- | --- | --- |
| `cancel_releases_worktree` | `tests/worktree_release.rs` | after `shutdown(Cancelled)`, `remove_dir_all(worktree)` succeeds within 5 s; no child process remains (Windows: Job Object; Linux: `/proc` scan) |
| `close_succeeded_releases_worktree` | same | the same after `shutdown(Succeeded)` |
| `symlink_permission_stderr_classified` | `worktree_create.rs` | the recorded stderr line → `true`; an unrelated `GitFailed` stderr → `false` |
| `symlink_error_rolls_back` | `worktree_create.rs` | a fake `git` that fails `worktree add` with that line → `SymlinkNotPermitted`, branch and folder rolled back exactly like `GitFailed` |
| `link_escape_never_auto_approved` | `approvals_adversarial.rs` | junction / symlink escape with an allow rule → no `approval.resolved{approved}` by `policy`; the request is denied by scope or pending for the user |

## 7. Acceptance commands and expected results

```bash
cargo test -p agentdock-orchestrator --test worktree_release -- --test-threads=1   # 2 pass
cargo test -p agentdock-integrations --test worktree_create                         # passes, incl. the 2 new tests
cargo test -p agentdock-orchestrator --test approvals_adversarial                   # passes, incl. link_escape_never_auto_approved
cargo test -p agentdock-acp --test adapters_config                                  # the existing shim tests pass (C)
cargo clippy --workspace --all-targets -- -D warnings
```

Windows-only (CI, `rust-windows`): `worktree_release` (the deletion is only meaningful on Windows), `link_escape_never_auto_approved` with a junction, and `adapters_config`'s two shim tests must appear as run in the job log; the PR links the job.

## 8. Spec references and porting sources

- T3 Code report (owner's research notes, not in the repository): the alpha items "process inside the worktree blocks deletion", "symlink creation fails with EPERM without Developer Mode", "`.cmd` shims", "resolve the real path first; when it cannot be decided, do not auto-approve". T3 Code is listed in `docs/sources.md` (design reference only, no code copied).
- CONVENTIONS §6 invariants 4 and 5, §7 (Windows pitfalls); P4-1 §1 (path scope), P4-3 §5A (shutdown), P5-2 §5 (rollback).

## 9. Dependencies

None new.

## 10. Model tier

Standard model implements; strong model reviews (process lifetime on Windows; scope semantics).

## 11. Common mistakes and pitfalls

- Making the product delete the worktree to "prove" A: alpha never deletes worktrees.
- Matching any Git error that contains "symlink" (a `RootIsLink` case is different and already handled).
- Creating a directory symlink on Windows in the test (needs the privilege the test is about); use a junction.
- Counting a policy `denied` as a failure of D: denied is an accepted outcome; only `approved` by `policy` fails the test.

## 12. Reviewer checklist

- [ ] Does A run on `windows-latest` and actually delete the directory?
- [ ] Is the B stderr text taken from a real Windows run (or is the PR honest that it was not reproduced)?
- [ ] Does B keep P5-2's rollback unchanged?
- [ ] Does D go through `ApprovalService`, not only `WorkspaceScope`?
- [ ] Is no shell launch of a shim introduced anywhere?
