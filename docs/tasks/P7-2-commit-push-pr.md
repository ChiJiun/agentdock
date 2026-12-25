# P7-2: Commit, push and create PR (checkpoint, `execute_guarded`, reconciliation)

> **繁中摘要**：分兩個 PR。**P7-2a**：`commit_all`（暫存區有敏感檔案就拒絕並只還原 index）、commit 後寫 checkpoint；`push` 只推 task 自己的 branch、只 fast-forward，**只能推通過 local checks 的那個 commit**，依契約經 P4-3b `execute_guarded`（先記錄意圖、核准、started、再執行）；push 失敗先用 `ls-remote` 判斷是否已生效；當機後只做唯讀對帳，不自動重推。**P7-2b**：用 P7-3 的 `Gh::request(GhRequest::PrCreate{..})` 建 PR，effect 先依 head branch 查既有 PR（不會重複開），內文用 `--body-file` 傳、不放命令列；標題或內文被 redaction 改變就拒絕送出。模型等級：強模型實作＋強模型審查。

Issues: #10, #9, #8 | Gate (#51): G5 (can create commits; human confirmation before PR), G7 (denied operations never run), G8 (no duplicate push/PR after restart) | Model tier: **strong model implements and reviews**

Two PRs:

- **P7-2a**: commit (with sensitive-file blocking), checkpoint, `git_push` (through P4-3b `execute_guarded`) and push reconciliation.
- **P7-2b**: `pr_create` (through `execute_guarded`, using P7-3's `Gh`) and PR reconciliation. Delivered in four parts: **P7-2b-1** (push range and push URL checks, PR #172), **P7-2b-2** (`create_pr` and `reconcile` for `pr_create`, backend only), **P7-2b-3** (Tauri commands and TS types without screens, IPC error codes, wiring of `with_github`, the PR text preview, recorded PRs checked by number), **P7-2b-4** (no other base after an attempt with an unknown outcome, §5 step 2.11).

## 1. Goal and non-goals

Goals:

- `commit_all`: in the task worktree, `git add -A` + `git commit`, with a commit message the user confirmed or edited in the UI. If sensitive files (P7-1 `is_sensitive_path`) are staged, refuse and reset the index (index only; the working tree is untouched). After the commit, write `task.checkpoint_recorded` (with `worktree{head_sha, branch, dirty}`, `dirty` probed with `status_counts` after the commit).
- `push`: pushes only the task's own branch (`agentdock/task-*`, P5-2), fast-forward only (no `+` in the refspec, no `--force`), in contract order through `execute_guarded`: `operation.recorded` → `approval.requested(host_policy)` → T33 → user approval → T18 → `operation.started` → push → `operation.succeeded` / `failed` (fixture 01 events 38–44).
- **Only the tested commit may be pushed**: HEAD must equal the `head_sha` of the checkpoint recorded when the task last entered `verifying`, and every local check after that must have passed; otherwise refuse with "content changed after checks; go back to running and verify again" (matches PR #29: "reviewed commit, PR head and CI commit must be the tested commit"). *Note 2026-12-18: the "task branch only" push invariant is amended by [ADR-0008](../decisions/0008-workflow-profiles-and-default-branch-push.md): AgentDock itself pushes to the registered default branch only through the human-only `default_branch_push` of a tier-0 project with `direct_push_allowed`, the tested commit, fast-forward only (P2-11 PR 8a / 8b); an agent's own commands in skip mode follow ADR-0008 §6.*
- `create_pr`: after a successful push, create a PR through `execute_guarded`. The effect first looks up an open PR for the head branch and returns it if found (a retry after a crash never opens a second PR).
- Reconciliation (read-only): `reconcile_push` (`git ls-remote` vs `expected_sha`) and `reconcile_pr_create` (PR lookup by head) write `operation.reconciled{finding, evidence}`.
- PR title and body go through `Redactor` before sending; **if redaction changes the text, refuse to send** (never silently rewrite text the user approved) and ask the user to edit it.

Non-goals:

- `pr_update`, `pr_comment`, `pr_merge` (P8-4; merge is only ever approved by the user).
- Force push (a `destructive_command`, not offered in alpha), rebase, squash, history rewriting.
- Pushing any ref other than the task branch; pushing to forks (alpha only pushes to `origin`, the same GitHub repo). *Note 2026-12-18: see [ADR-0008](../decisions/0008-workflow-profiles-and-default-branch-push.md); AgentDock itself pushes the default branch only through `default_branch_push`; an agent's own commands in skip mode follow ADR-0008 §6.*
- Auto-generating commit messages or PR bodies (the agent may draft them, but they must be shown to the user and confirmed on the approval card).
- State transitions T28/T34 (P8-3; this packet only returns results).

## 2. Prerequisites and parallel work

- P7-2a prerequisites: P4-3b (`execute_guarded`), P5-1, P5-3, P7-1 (`status_counts`, `is_sensitive_path`), P2-5 (Rule 9: `git_push`'s `operation.started` requires the latest checkpoint's `head_sha == expected_sha` and `dirty=false`).
- P7-2b prerequisites: P7-2a, P7-3 (`Gh`, `GhRequest::PrCreate`, `GitHubRepo`, `pr_lookup_by_head`, `default_branch`, `parse_created_pr_url`).
- Parallel: P6-2, P8-1. P8-3 and P8-4 use this packet.

## 3. Files

P7-2a new:

- `crates/agentdock-integrations/src/git/write.rs` (`commit_all`, `push_ref`, `remote_ref_sha`)
- `crates/agentdock-orchestrator/src/publish.rs` (`PublishService::commit`, `push`, `reconcile` for `git_push`)
- `crates/agentdock-integrations/tests/git_write.rs`
- `crates/agentdock-orchestrator/tests/publish_push.rs`

P7-2b new:

- `crates/agentdock-orchestrator/src/publish_pr.rs` (`PublishService::create_pr`, `reconcile` for `pr_create`)
- `crates/agentdock-orchestrator/tests/publish_pr.rs`

P7-2b-2 modified: `crates/agentdock-integrations/src/git/write.rs` (`remote_url`), `crates/agentdock-integrations/src/bin/agentdock-test-fake-gh.rs` (rule keys `copy_body_file`: the tests compare the body `gh` really read; `crash`; `remove_self`: the next `gh` cannot start; `wait_for_file`: an answer the test holds back), `crates/agentdock-integrations/src/github/mod.rs` (`GhError::RepoMoved`), `crates/agentdock-integrations/src/github/read.rs` (`check_repo_name`; `pr_lookup_by_head` calls it before it reports that there is no open PR) and `crates/agentdock-integrations/tests/github_read.rs`, `crates/agentdock-orchestrator/tests/common/mod.rs` (`fake_gh_bin`), `crates/agentdock-orchestrator/src/publish.rs` (Rule 5 gate and `reconcile` shared by both kinds), `crates/agentdock-orchestrator/src/guarded.rs` (`execute_guarded_if`: a gate read in the recording transaction).

P7-2b-3 new: `src-tauri/src/commands/publish.rs`, `src-tauri/tests/fixtures/ipc/publish_view.json`, `src/ipc/publish.ts`, `src/ipc/publish.test.ts`.

P7-2b-3 modified: `src-tauri/src/commands/tasks.rs` (`ensure_project` wires `with_github`; `task_services`), `src-tauri/src/commands/update.rs` (`host_env` shared), `src-tauri/src/bootstrap.rs` (`PR_BODY_DIR`, `sweep_body_files` at startup), the four command lists (CONVENTIONS §0 rule 8), `src/ipc/contract.ts` and its test (`RECONCILE_FINDINGS`), `src/i18n/messages.ts` (`publish.error.*`, `publish.fix.*`), `publish_pr.rs` (`preview_pr`, `sweep_body_files`, recorded PRs read by number), `publish.rs` (`PreviewChanged`, `RangeFile`, the typed reasons of a failed effect, `Reconciliation`, the approved `Destination`), `guarded.rs` (`GuardError::NotRecorded`, `DeniedByPolicy`), `tasks/verify.rs` (`hidden_in_path` shared), `git/write.rs` (`range_sensitive_files` names the commits; `push_url_is_fetch_url` became `sole_url`), `github/shapes.rs` (`Bidi_Control` characters refused in a title).

P7-2b-4 modified: `publish_pr.rs` (`unclear_base` in the gate of `create_pr`; `preview_pr` refuses early) and its tests, `publish.rs` (`BaseLocked`), `src-tauri/src/commands/publish.rs` (`pr_base_locked` with `data.base`), `publish_view.json`, `src/ipc/publish.ts` and its test, `src/i18n/messages.ts`.

Modified: `crates/agentdock-integrations/src/git.rs` (or `git/mod.rs`), `crates/agentdock-integrations/src/git/diff.rs` and `crates/agentdock-integrations/tests/git_status_diff.rs` (P7-1 files, changed together: `is_sensitive_path` also matches Windows aliases of a name), `crates/agentdock-orchestrator/src/lib.rs`, `src-tauri/src/commands/` (P7-2b-3: new `publish.rs`: `task_push`, `task_pr_preview`, `task_create_pr`, `operation_reconcile`; no `task_commit`: `task_done` (P8-3a) commits and records the checkpoint before the checks, and a commit made in `pr` would only turn the next push into `UntestedCommit`).

Open items found in the P7-2a reviews (pushed-this-round contract gap, what is left for P7-2b): README "Existing document issues".

Modified (manifests, the `+` entries below, §9): `crates/agentdock-orchestrator/Cargo.toml`.

Crate deps used: agentdock-integrations: agentdock-policy, thiserror, tokio, dev:tempfile; agentdock-orchestrator: +agentdock-integrations, agentdock-policy, agentdock-store, +tempfile, thiserror, tokio; src-tauri: agentdock-orchestrator, tauri

## 4. Public types and signatures

```rust
// crates/agentdock-integrations/src/git/write.rs
use agentdock_policy::path_scope::ScopedPath;

pub const MAX_COMMIT_MESSAGE_CHARS: usize = 8_000;   // passed as argv; well below the 32,767-char Windows limit

#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    #[error("nothing to commit")] NothingToCommit,
    #[error("sensitive files would be committed: {0:?}")] SensitiveFiles(Vec<String>),  // index already restored
    #[error("invalid commit message")] BadMessage,
    #[error("branch {0} is not an AgentDock task branch")] NotTaskBranch(String),
    #[error("invalid remote or sha")] BadArgument,
    #[error("push rejected by remote (non-fast-forward or protected)")] Rejected,   // §5 step 7: the only push result that is "nothing happened"
    #[error("push outcome not confirmed: {0}")] Unconfirmed(String),                 // may have landed: ls-remote decides
    #[error(transparent)] Git(#[from] crate::git::GitError),
}

pub struct Committed { pub head_sha: String, pub branch: String }

/// git add -A; check staged names; git commit -m <message>. Uses the user's own user.name/user.email.
pub async fn commit_all(git: &crate::git::Git, worktree: &ScopedPath, message: &str) -> Result<Committed, WriteError>;

/// git push --porcelain --no-follow-tags --recurse-submodules=no <remote> <sha>:refs/heads/<branch>.
/// Never force, never other refs (the two flags override push.followTags / push.recurseSubmodules).
pub async fn push_ref(git: &crate::git::Git, worktree: &ScopedPath, remote: &str, branch: &str, sha: &str)
    -> Result<(), WriteError>;

/// Sensitive names (`is_sensitive_path`) added or modified by any commit of `base..sha`, also when a later commit
/// removed them (the history is pushed as it is); rename / copy: the new path; deletions are not blocked.
/// `git log --name-status -z -M --format=%H --no-ext-diff --no-textconv --no-show-signature --diff-merges=first-parent
/// --no-color --root <base>..<sha>`; both ids full hex (else BadArgument).
pub async fn range_sensitive_files(git: &crate::git::Git, worktree: &ScopedPath, base: &str, sha: &str)
    -> Result<Vec<String>, WriteError>;

/// The URL git pushes to, when it is exactly one and the fetch URL `ls-remote` reads (else None):
/// `remote get-url --push --all <remote>` is one line equal to `remote get-url <remote>` (after insteadOf / pushInsteadOf).
/// May carry credentials: compare or parse it, never log, show or store it.
pub async fn sole_url(git: &crate::git::Git, worktree: &ScopedPath, remote: &str) -> Result<Option<String>, WriteError>;

/// `git remote get-url <remote>`, read-only (P7-2b-2). May carry credentials: never log or show it.
pub async fn remote_url(git: &crate::git::Git, worktree: &ScopedPath, remote: &str) -> Result<String, WriteError>;

/// `git remote` lists `name` (read-only).
pub async fn remote_exists(git: &crate::git::Git, worktree: &ScopedPath, name: &str) -> Result<bool, crate::git::GitError>;

// crates/agentdock-integrations/src/git.rs: internal fixed read of remote.<remote>.mirror (`config` stays
// outside the caller allowlist).
impl Git { pub async fn remote_is_mirror(&self, cwd: &ScopedPath, remote: &str) -> Result<bool, GitError>; }

/// First parent of `sha` (None for a root commit); read-only (`commit`'s "did git commit run" check).
pub async fn first_parent(git: &crate::git::Git, worktree: &ScopedPath, sha: &str) -> Result<Option<String>, WriteError>;

/// git ls-remote --refs <remote> refs/heads/<branch>. Ok(None) = ref absent on the remote.
pub async fn remote_ref_sha(git: &crate::git::Git, worktree: &ScopedPath, remote: &str, branch: &str)
    -> Result<Option<String>, crate::git::GitError>;
```

```rust
// crates/agentdock-orchestrator/src/publish.rs
pub struct PublishService { /* Arc<Store>, Arc<ApprovalService>, Arc<WorktreeManager>, Arc<Git>, Redactor, Option<Arc<GitHubAccess>> */ }

#[derive(Debug, thiserror::Error)]
pub enum PublishError {
    #[error("task is in {0}, expected {1}")] WrongState(String, &'static str),
    #[error("unknown task or operation")] NotFound,
    #[error("worktree not ready")] WorktreeNotReady,                // also: HEAD is not the task branch (commit, push)
    #[error("worktree has uncommitted changes")] Dirty,
    #[error("HEAD differs from the commit that passed local checks")] UntestedCommit,
    #[error("repository has no `origin` remote")] NoRemote,
    #[error("`origin` is a mirror remote (remote.origin.mirror); AgentDock pushes only the task branch")] MirrorRemote,
    #[error("`origin` pushes to a different URL than it fetches from; AgentDock pushes only where it can check the result")] PushUrlDiffers,
    #[error("the task has no recorded starting commit; the push range cannot be checked")] NoBase,
    #[error("commits to be pushed contain sensitive files: {0:?}")] SensitiveFilesInRange(Vec<RangeFile>),   // RangeFile { commit, path }
    #[error("remote is not a supported GitHub repository")] UnsupportedRemote,   // P7-2b
    #[error("text contains what looks like a secret; edit it before sending")] SecretInText,   // P7-2b
    #[error("no successful push in this PR round")] NotPushed,      // P7-2b
    #[error("the pull request text or target is not the one that was shown; review it again")] PreviewChanged,   // P7-2b-3
    // After the approval, both effects (P7-2b-3). Each ends `failed{none}`; so do Write(..) and Gh(..) from an effect.
    #[error("origin changed after approval; nothing was sent")] OriginChanged,
    #[error("a pull request recorded for this task cannot be read")] EarlierPrUnreadable,
    #[error("an earlier pull request of this task is still open in another repository")] EarlierPrElsewhere,
    #[error("the pull request body could not be written to a temporary file")] BodyFile,
    #[error("a previous attempt has an unknown outcome; reconcile it first")] NeedsReconcile,
    #[error("an earlier attempt of this task to create a pull request has no certain result; only its target branch can be used again")]
    BaseLocked { base: String },                                    // P7-2b-4: §5 P7-2b step 2.11
    #[error("a push or pull request of this task is already waiting for approval or running")] InProgress,
    #[error("committed {} but no checkpoint was recorded: {reason}", committed.head_sha)]
    CommittedWithoutCheckpoint { committed: agentdock_integrations::git::Committed, reason: String },   // the commit exists
    #[error("already pushed")] AlreadyDone { remote_sha: String },
    #[error("operation is not in a reconcilable state")] NotReconcilable,
    #[error(transparent)] Write(#[from] agentdock_integrations::git::WriteError),
    #[error(transparent)] Gh(#[from] agentdock_integrations::github::GhError),   // P7-2b
    #[error(transparent)] Guard(#[from] crate::guarded::GuardError),
    #[error(transparent)] Store(#[from] agentdock_store::Error),
}

// crates/agentdock-orchestrator/src/publish_pr.rs (P7-2b-2). No Debug: host_env can hold GH_TOKEN.
pub struct GitHubAccess { pub gh: Gh, pub host_env: Vec<(String, String)>, pub body_dir: PathBuf /* absolute, under app data */ }
pub struct PrRequest { pub title: String /* 1..=256, single line, not blank */, pub body: String /* <= 65_536 */, pub base: Option<String>, pub draft: bool }
/// `state`: read from GitHub during the call; None: it could not be read.
pub struct PublishedPr { pub number: u64, pub url: String, pub state: Option<PrState>, pub reused_existing: bool }
/// Exactly what create_pr would send (P7-2b-3). `digest`: canonical_sha256 of the other fields.
pub struct PrPreview { pub repository: String, pub head: String, pub base: String, pub title: String, pub body: String, pub draft: bool, pub digest: Sha256Hex }
/// publish.rs. `evidence`: the text of `operation.reconciled` (Rule 7: shown to the user for `undeterminable`).
pub struct Reconciliation { pub finding: ReconcileFinding, pub evidence: String }
/// P7-2b-3, at startup while the store lock is held: removes left-behind `pr-body-<6 alphanumerics>.md` regular files.
pub fn sweep_body_files(dir: &Path);

impl PublishService {
    /// P7-2b-2: enables create_pr and the pr_create probe; without it both are Gh(NotFound).
    pub fn with_github(self, access: GitHubAccess) -> Self;
    /// Task state must be running (before verifying) or pr. Writes task.checkpoint_recorded after the commit.
    pub async fn commit(&self, task: &TaskId, message: &str) -> Result<agentdock_integrations::git::Committed, PublishError>;
    /// Task state must be pr. Returns remote_sha.
    pub async fn push(&self, task: &TaskId) -> Result<String, PublishError>;
    /// Read-only, same refusals as create_pr's steps 1-4 (P7-2b-3), and BaseLocked (P7-2b-4); nothing is recorded.
    pub async fn preview_pr(&self, task: &TaskId, req: PrRequest) -> Result<PrPreview, PublishError>;
    /// `shown`: the digest of the preview the user read; another text or target is PreviewChanged.
    pub async fn create_pr(&self, task: &TaskId, req: PrRequest, shown: &Sha256Hex) -> Result<PublishedPr, PublishError>;   // P7-2b
    /// Read-only probe for an operation in outcome_unknown; writes operation.reconciled. (failed{effect: unknown} cannot
    /// be reconciled in the contract; see §5 — it returns NeedsReconcile and is shown to the user.)
    pub async fn reconcile(&self, operation: &OperationId) -> Result<Reconciliation, PublishError>;
}

// src-tauri/src/commands/publish.rs (P7-2b-3). task_push and task_create_pr settle after the user decided the
// approval card and the effect ended. Codes, data fields and views: tests/fixtures/ipc/publish_view.json.
pub async fn task_push(task_id: String) -> Result<PushView /* remote_sha, already_pushed */, PublishIpcError>;
pub async fn task_pr_preview(task_id: String, title: String, body: String, base: Option<String>, draft: bool) -> Result<PrPreview, PublishIpcError>;
pub async fn task_create_pr(task_id: String, title: String, body: String, base: Option<String>, draft: bool, shown_digest: String) -> Result<PublishedPr, PublishIpcError>;
pub async fn operation_reconcile(task_id: String, operation_id: String) -> Result<ReconcileView /* finding, evidence */, PublishIpcError>;
/// `message` is one fixed text; what the user needs is in `data` (task_state, files with commits, files_omitted, branch, base, sha).
pub struct PublishIpcError { pub code: String, pub message: String, pub data: Option<Box<PublishErrorData>> }
```

## 5. Implementation steps

### P7-2a

1. Write the §6 tests.
2. `commit_all`:
   1. Message: after trimming trailing whitespace, 1..=8,000 chars, no NUL → else `BadMessage`.
   2. `git add -A`; `git diff --cached --name-status -z` for the staged list; empty → `NothingToCommit`.
   3. Any staged `is_sensitive_path` file → `git reset -q` (index only) → `SensitiveFiles(list)`. A deletion (`D`) is not blocked (it removes the file from the next commit); for a rename or copy (`R` / `C`) the new path is checked.
   4. `git commit -m <message>` (hooks are already disabled by P5-1; do not change `user.*` or disable the user's commit-signing config).
   5. `rev-parse HEAD` and `symbolic-ref --short HEAD` → `Committed`.
3. `push_ref`:
   - `branch` must match `^agentdock/task-[0-9a-f]{12}$` → else `NotTaskBranch` (blocks `main`, `refs/heads/main`, `+x` and the like).
   - `sha` must be 40/64 lowercase hex; `remote` must be a name from `git remote` (no URLs) → else `BadArgument`.
   - Command: `git push --porcelain --no-follow-tags --recurse-submodules=no <remote> <sha>:refs/heads/<branch>`, timeout 120 s (P5-1).
   - The porcelain output is read as step 5.7 describes: only the single line for `refs/heads/<branch>` with `!` and `[rejected]` / `[remote rejected]` is `Rejected`; any other outcome that is not a confirmed update is `Unconfirmed`.
4. `PublishService::commit`: task in `running` or `pr`; re-probe `task_scope`; `status_counts`: HEAD must be on the plan's task branch (a detached HEAD or another branch → `WorktreeNotReady`, before anything is committed); `commit_all`; the commit must be on the plan's task branch (`Committed.branch`; otherwise `CommittedWithoutCheckpoint` with the real branch, no checkpoint); `status_counts` again for `dirty`; one transaction writes `task.checkpoint_recorded{phase: <current state>, through_seq, worktree{head_sha, branch, dirty}, open_operation_ids, pending_approval_ids}` (actor `orchestrator`); a failure to write it is `CommittedWithoutCheckpoint{committed, reason}`. When `commit_all` fails: `NothingToCommit`, `SensitiveFiles` and `BadMessage` are refusals before `git commit` ran and are returned as they are; a `Git(_)` error may come after `git commit` ran, so HEAD is read again: when it can be read, moved, and its parent is the HEAD from before (none for a first commit), the result is `CommittedWithoutCheckpoint` (`branch` is the real one, `HEAD` when detached; a heuristic: a commit made by someone else at that moment cannot be told apart); when HEAD cannot be read again, the `Git(_)` error is returned and the caller must treat `Write(Git(_))` from `commit` as "may have committed".
5. `PublishService::push`:
   1. State must be `pr`.
   2. `task_scope`; `status_counts`: any staged/unstaged/untracked → `Dirty`; `upstream == NoRemote` or `origin` not listed by `git remote` → `NoRemote`; `remote.origin.mirror` true → `MirrorRemote` (git refuses a refspec push to a mirror remote: `fatal: --mirror can't be combined with refspecs`); `sole_url` `None` → `PushUrlDiffers` (git would push where `ls-remote` does not look, or to several URLs); the URL read here is the approved destination, kept in memory only (never in an event, a log or an error); the range base is the `head_sha` of the task's **first** `task.checkpoint_recorded` with a `worktree` (P8-3 writes it right after creating the worktree; the Changes tab uses the same rule) → none → `NoBase`; `range_sensitive_files(base, HEAD)` not empty → `SensitiveFilesInRange(names)` (every commit counts: a sensitive file added and deleted again is still pushed); all before any event.
   3. **Tested commit**: from the projection, find the **latest** `task.checkpoint_recorded` with `phase = verifying` written after the latest `→ verifying` transition (P8-3 writes one on entering verifying, and its `rerun_checks` writes another, actor `user`, when HEAD moved while `verifying`; the latest one is what the checks last tested; one shared query, `publish::tested_checkpoint`, also used by the T23 gate); it must have `worktree.dirty == false` and its `head_sha` must equal the current HEAD, and the `local_checks` fact must be `{started ≥ 1, all_passed}` → else `UntestedCommit`.
   4. Idempotency (Rule 5). First, across the whole task (any `idempotency_key`, since a push of an earlier HEAD may still land): a `git_push` in `recorded` / `started` → `InProgress`; one in `outcome_unknown` or `failed{effect ≠ none}` → `NeedsReconcile`. Then by the previous operation with the same `idempotency_key`:
      - `succeeded` or `reconciled_applied` → return `AlreadyDone { remote_sha }` with no new events (documented choice; the Tauri command maps it to success).
      - `outcome_unknown` → `NeedsReconcile`. (`failed{effect: unknown}` is never written by this packet; if one exists it is a dead end in the contract — it can be neither reconciled nor superseded — so return `NeedsReconcile` and surface it to the user; listed in README "Existing document issues".)
      - `abandoned` / `failed{none}` / `reconciled_not_applied` / `reconciled_undeterminable` → set `supersedes_operation_id` to it.
   5. Write a new checkpoint (`phase: pr`, `dirty: false`, `head_sha`) — Rule 9 checks "the latest checkpoint", so write one before every push.
   6. `execute_guarded(OperationRequest { kind: git_push, target: {description: "push <branch> to <remote>[ in <owner/repo>]", remote, ref: "refs/heads/<branch>", expected_sha: head}, reconcile_strategy: remote_ref_compare, return_state: Some(pr), supersedes_operation_id })`. The repository is named when the approved URL of 5.2 is a github.com repository (`GitHubRepo::from_remote_url`); otherwise only the remote name, never the address. `description` is no identity field, so the `idempotency_key` stays the same.
   7. effect: read the mirror flag and `sole_url` again; anything but the approved URL of 5.2, or a read error → `Failed { effect: None }`, `OriginChanged`, no push. Otherwise `push_ref`, and afterwards the URL once more: when `origin` is another one by then, neither the push nor `ls-remote` proves anything → `Unknown`.
      **Not closed**: `push_ref` starts a few git processes (remote name, preflight, push) after the comparison, and git resolves `origin` itself. A change in that window (tenths of a second, more with submodules or a loaded machine) sends the branch to the new URL. git offers no way to pin the URL without putting it, with its credentials, on the command line. The read afterwards reports such a push as `outcome_unknown` instead of success, unless `origin` was also changed back by then.
      With `origin` unchanged, `push_ref` →
      - `Ok` → `Succeeded { result: {"remote_sha": head} }`.
      - `Err(Rejected)` (the porcelain output has exactly one ref line, for `refs/heads/<branch>`, with flag `!` and summary `[rejected]` or `[remote rejected]`: the remote refused the update), or a refusal before the push process started (argument checks, the wrapper's preflight refusals, git not found; `WriteError::push_not_applied`) → `Failed { effect: None, error }`. A `!` line with any other summary (e.g. `[remote failure]`: sent, no report), a line for any other ref, or no line for the branch is **not** a rejection and goes to the next bullet. The push always runs with `--no-follow-tags --recurse-submodules=no` so config cannot add other refs. These are the **only** cases that may claim "nothing happened" (Rule 5, `checkpoint-and-replay.md` line 104).
      - Any other `Err` (timeout, kill, network error, unparseable output) → `remote_ref_sha`: equals `head` → `Succeeded` (the push landed); anything else (different, absent, or the query fails) → `EffectOutcome::Unknown { error }` → `operation.outcome_unknown{cause: killed}`. Do **not** write `failed` here: a killed push may still land later.
      - Redact `error` and cut it to 240 chars.
6. `reconcile` (kind `git_push`): `remote_ref_sha == expected_sha` → `applied`; readable and different or absent → `not_applied`; read failure → `undeterminable`. When the recorded `description` names a repository (step 5.6) and `origin` is not that one now (or is not on github.com, or cannot be read) → `undeterminable` without looking: another repository says nothing about the attempt. An operation recorded without a repository (before P7-2b-3, or `origin` not on github.com) cannot be compared and keeps the rule above: after `origin` was pointed elsewhere it can still be reported `not_applied`. Write `operation.reconciled{finding, evidence: "remote ref = <sha or absent>"}`, actor `integration`. Only for operations in `outcome_unknown` (validator line 1063); other states → `NotReconcilable`. **Reconciliation never re-runs the push.**

### P7-2b

1. Write the §6 tests.
2. `create_pr`:
   1. State `pr`; this round (after the latest T28) has a `git_push` that is `succeeded` or `reconciled_applied` → else `NotPushed`.
   2. No `origin` → `NoRemote`; `GitHubRepo::from_remote_url(<origin URL from git remote get-url origin>)` (P7-3) → `None` → `UnsupportedRemote`.
   3. Title, body and a given base: if `Redactor::redact_text` changes one of them (a secret, but also a path of the home directory) → `SecretInText`; length limits per `PrRequest`. A title with a newline, NUL or a `Bidi_Control` character (U+061C, U+200E, U+200F, U+202A–U+202E, U+2066–U+2069: it could read differently on the approval card than on GitHub) is rejected by `GhRequest::argv` validation and surfaces as `Gh(BadArgument)`; check it before `execute_guarded` so no operation is recorded.
   4. `base`: if not given, P7-3 `default_branch(gh, cwd, repo, env)`.
      Then the digest of repository, branch, base, title, body and draft must be the `shown` one → else `PreviewChanged`, nothing recorded (P7-2b-3): the approval card cannot show the body, so **the UI must show the complete title and body of `preview_pr` as plain text before it calls `create_pr`** (`ui-mount-map.md`). The digest proves that the text was fetched for display and has not changed, not that anybody read it.
   5. Previous operation with the same key: same rules as push step 4 (`succeeded`/`reconciled_applied` → return the recorded PR, with its state read now by number so the UI can tell a closed one, `None` when unreadable; unknown → `NeedsReconcile`), and the base rule of step 11. This only refuses early: step 7 decides.
   6. P7-3 `check_repo_name`: `GET repos/{o}/{r}` must name the same repository (case-insensitively); renamed or transferred → `Gh(RepoMoved)`, unreadable → `Gh(..)`; no operation is recorded. git and gh both follow GitHub's redirect of the old name, but PR URLs and `head.repo.full_name` carry the new one and `head=<old owner>:<branch>` finds nothing after a transfer: the PR would be created and then read as "none".
   7. `execute_guarded(kind: pr_create, target: {description: "create PR \"<first 80 chars of title>\" <branch> → <base> in <owner/repo>", ref: <branch>, base}, reconcile_strategy: pr_lookup_by_head, return_state: Some(pr))`, with step 1's push fact and step 5 read again **in the transaction that writes `operation.recorded`** (`execute_guarded_if`). Steps 4 and 6 wait for GitHub (up to 60 s each); meanwhile another request of the task, into another base for example, can be recorded, approved and run. From the recording on, this operation itself blocks every other `pr_create` of the task.
   8. effect:
      0. The approval may have waited long: read `origin` again; another repository → `Failed { effect: None }`, `gh` not run.
      1. `pr_lookup_by_head(gh, cwd, repo, branch, env)`; an `Open`/`Draft` PR → `Succeeded { result: {pr_number, url, reused_existing: true} }`. The lookup fails → `Failed { effect: None }`: without a trustworthy "no open PR" nothing is created. The lookup checks the repository name again before it says "none" (`RepoMoved` is a failed lookup).
         No open PR in that list (P7-2b-3): every PR this task recorded (`pr_create` in `succeeded` / `reconciled_applied`, any base) is read by its number (`GET pulls/{n}`), because the list can lag or miss it. Still open in this repository → `Succeeded { reused_existing: true }`; unreadable, or open in another repository → `Failed { effect: None }`; all closed or merged → go on, and none of them counts as the new PR in 4.
      2. Otherwise write the body to a temp file under app data (`tempfile::NamedTempFile`, deleted after the call; **never on the command line**) and call `gh.request(cwd, &GhRequest::PrCreate { repo, head: branch, base, title, body_file, draft }, env)`.
      3. `gh` ended, whatever its status: `parse_created_pr_url(stdout, repo)` → `Some((number, url))` → `Succeeded` (`gh` prints the URL once the PR exists and can still fail in a later step); `None` → go to 4.
      4. `Err(GhError::Timeout)` → `Unknown` (never `Failed`; a timed-out create may still land). `gh` never started (`NotFound`, `BadArgument`) → `Failed { effect: None }`. Any other `Err` or unparseable output → lookup again: a PR that step 1 had not seen → `Succeeded`; none (`gh` exited with a positive status and the lookup succeeded) → `Failed { effect: None }`; the lookup fails, or `gh` exited 0 without a readable URL and none is found → `Unknown`.
   9. **The reason survives the approval (P7-2b-3, both effects).** `GuardError::Failed` carries only the text of the event, so every effect also leaves a typed reason (`NotApplied`) and the caller gets that: `Write(Rejected)` for a refused push, `Gh(RepoMoved)` / `Gh(Timeout)` for the lookup, `Gh(Failed)` for a refused `gh pr create`, `OriginChanged`, `EarlierPrUnreadable`, `EarlierPrElsewhere`, `BodyFile`. The events are unchanged. A `deny` rule of `policy.json` is `Guard(DeniedByPolicy)`, not the user's `Guard(Denied)`: trying again cannot help. An effect that succeeded while the store refused its result is `Guard(NotRecorded)`, never "not started".
   10. **State.** While the card of a push or PR creation is open the task is `awaiting_approval`; `push`, `preview_pr` and `create_pr` then answer `InProgress`, not `WrongState`.
   11. **No other base after an unclear attempt (owner decision 2026-12-23, P7-2b-4).** An attempt with an unknown outcome has no PR number to read. If it did create a PR that GitHub's list still misses, `reconcile` says `not_applied` (or `undeterminable`, for example when the lookup fails), and a creation into another base would open a second PR. So the gate (steps 5 and 7, in the transaction that writes `operation.recorded`) and `preview_pr` refuse with `BaseLocked { base }`, without a card or an event, when the base is not the one of the task's latest `pr_create` in `outcome_unknown`, `failed{effect ≠ none}`, `reconciled_not_applied` or `reconciled_undeterminable`.
       - Only a later `pr_create` in `succeeded` / `reconciled_applied` ends this. A later `failed{none}` or `abandoned` says nothing about the unclear attempt.
       - The same base keeps the rules of step 5 (`NeedsReconcile` while unknown, then a superseding attempt). There GitHub should refuse a duplicate itself (inference, not checked against the real GitHub).
       - A `failed{none}` with no unclear attempt before it locks nothing, and a base whose PR is already recorded still returns that PR (`Done`, nothing is created).
       - Bases are compared as they are recorded and sent: nothing normalizes them, so `refs/heads/main` or `Main` is another base than `main`, and an omitted base is the default branch read now.
       - To change the base, the user edits the PR on GitHub after it was created. An open PR of the branch that the user opens on GitHub is found by step 8.1 whatever its base is.
       - **Not covered**: `gh pr create` that ends with a positive status although GitHub created the PR, while the list misses it, is `failed{none}` (8.4), so another base stays possible (README "Existing document issues", hand-over from P7-2b-2, item (i): open owner decision).
3. `reconcile` (kind `pr_create`): lookup finds an **open** PR (draft included) with that head in this repo → `applied` (evidence = PR URL); none in any state → `not_applied`; only a closed or merged one, a gh failure, a repository with another name by now (`RepoMoved`), or an `origin` that is not the repository named at the end of the recorded `target.description` → `undeterminable` (looking in another place proves nothing). (`checkpoint-and-replay.md`: the strategy is "find an open PR whose head is the branch"; a closed PR may be an older one of the same branch, and `applied` would forbid a new one for good under Rule 5.)

## 6. Tests to write first

`crates/agentdock-integrations/tests/git_write.rs` (temp repo + local bare repo as `origin`; paths with a space and CJK):

| Test | Expected |
| --- | --- |
| `commit_creates_commit_with_message` | modify a file → the commit at `Committed.head_sha` has the input message |
| `nothing_to_commit` | clean worktree → `NothingToCommit` |
| `sensitive_file_blocks_and_restores_index` | add `.env` and `a.txt` → `SensitiveFiles([".env"])`; afterwards `git diff --cached` is empty and both files remain in the working tree |
| `bad_message_rejected` | empty, whitespace only, contains NUL, 8,001 chars → `BadMessage` |
| `hooks_not_run_on_commit` | `.git/hooks/pre-commit` writes a marker (as in P5-1, executable bit set on Unix) → no marker after commit |
| `push_fast_forward_ok` | commit then `push_ref` → bare repo ref equals sha |
| `push_non_fast_forward_rejected_not_forced` | first point the branch in the bare repo at another commit → `Rejected`; bare repo ref unchanged |
| `push_refuses_non_task_branch` | `main`, `refs/heads/main`, `+agentdock/task-aaaaaaaaaaaa`, `agentdock/task-AAAAAAAAAAAA` → `NotTaskBranch`, git not run |
| `push_refuses_url_remote` | `remote = "https://example.invalid/x.git"` → `BadArgument`, git not run |
| `remote_ref_sha_absent_and_present` | before push `None`; after push `Some(sha)` |
| `push_never_pushes_tags_with_follow_tags_config` | repo config `push.followTags=true` and an annotated tag on HEAD → after `push_ref` the bare repo has only `refs/heads/<branch>` |
| `deleting_tracked_sensitive_file_is_allowed` | a tracked `.env` deleted → `commit_all` commits the deletion |
| `renaming_tracked_file_to_sensitive_name_blocks` | tracked `notes.txt` renamed to `.env` → `SensitiveFiles([".env"])`, index restored, no commit |
| `remote_is_mirror_reads_the_config` | unset / `false` → `false`; `yes` → `true`; a URL or an empty name → error (an exit other than 0 / 1, e.g. 128 for an unreadable value, is an error: unit test `mirror_value_trusts_only_exit_0_and_1` in `git.rs`, because writing such a value to the shared test global config breaks every fixture running alongside) |
| `range_sensitive_files_reads_every_commit` | `.env` added then deleted in the range → `[".env"]`; a range with only the deletion → `[]`; `a.txt` renamed to `.env` → `[".env"]`; empty range → `[]`; a non-sha id → `BadArgument` |
| `range_sensitive_files_ignores_replace_refs_and_grafts` | `.env` added then deleted, the adding commit replaced (`git replace`) by one without it → still `[".env"]` (push's pack-objects ignores replace refs); same with a `.git/info/grafts` that skips the adding commit → `[".env"]`. Every wrapper call pins `GIT_NO_REPLACE_OBJECTS=1` and `GIT_GRAFT_FILE=<git exe>/grafts` (never exists), and the log also passes `--no-replace-objects` |
| `range_sensitive_files_sees_root_commits_despite_show_root_false` | an unrelated history whose root commit adds `.env` and the next commit deletes it; global `log.showRoot=false` (precondition: a plain `git log` shows no file of the root) → still `[".env"]` (`--root`) |
| `range_sensitive_files_sees_through_a_forged_commit_graph` / `…_and_bitmap` | a `commit-graph` patched so the tip's parent is the base (hiding a commit that added `.env`; control: plain `git log` shows no `.env`), also after `repack -adb`: → `[".env"]`, and `push_ref` sends the real history (the bare repo has the hidden commit), so what `log` checks is what `push` sends |
| `push_url_must_be_the_fetch_url` | default → the URL as git resolves it (after `insteadOf`); `pushurl` elsewhere → `None`; a second `url` → `None`; a URL as the remote → `BadArgument` |
| `first_parent_of_child_and_root` | child → its parent; root commit → `None`; `HEAD` (not a full sha) → `BadArgument` |

`crates/agentdock-orchestrator/tests/publish_push.rs` (temp store + repo + bare origin; task advanced to `pr` with fixture-01-style events, including one `passed` local check and the checkpoint written on entering verifying; approval simulated with P4-3 `resolve_by_user`):

| Test | Expected |
| --- | --- |
| `push_event_order_matches_fixture_01` | after approval, event types and actors in order: `task.checkpoint_recorded`(orchestrator), `operation.recorded`(orchestrator), `approval.requested`(policy), `task.state_changed pr→awaiting_approval`, `approval.resolved`(user), `task.state_changed awaiting_approval→pr`, `operation.started`(orchestrator), `operation.succeeded`(integration) |
| `denied_push_never_runs` | user denies → `operation.abandoned`; bare repo has no such ref |
| `dirty_worktree_refused` | uncommitted file → `Dirty`, no events |
| `untested_commit_refused` | another commit after checks passed → `UntestedCommit`, no `operation.recorded` |
| `failed_check_refused` | latest local check `failed` → `UntestedCommit` |
| `wrong_state_refused` | task in `running` → `WrongState` |
| `same_push_twice_does_not_duplicate` | second `push` after success (same HEAD) → `AlreadyDone`, no new `operation.recorded` |
| `crash_after_started_then_reconcile_applied` | simulate a crash right after the push lands inside the effect (drop the service, run P2-6 recovery) → `outcome_unknown{host_crash}`; `reconcile` → `applied`; the bare repo was pushed once (its reflog for the ref has one entry; enable `core.logAllRefUpdates=true` on the bare repo in setup) |
| `crash_before_push_reconcile_not_applied` | crash after `operation.started`, before push → `reconcile` → `not_applied`; no automatic re-push |
| `new_push_blocked_while_outcome_unknown` | `push` while a push is `outcome_unknown` → `NeedsReconcile` |
| `superseding_push_after_not_applied` | `push` after `not_applied` → new `operation.recorded` with `supersedes_operation_id`, and a new approval is required |
| `push_timeout_is_outcome_unknown` | push to the local bare origin with a 1 ms push timeout (test-only constructor on `PublishService`) so git is killed → `operation.outcome_unknown{killed}`, never `operation.failed`; a later `reconcile` decides |
| `push_error_text_redacted` | origin URL `https://user:ghp_000…@127.0.0.1:1/x.git`, push fails → `operation.outcome_unknown` (never `operation.failed`: a network failure may have landed) and no event or error text has the token |
| `undecided_push_of_other_head_blocks` | a `git_push` of another HEAD (other key): while it is `started` → `InProgress`; once `outcome_unknown` → `NeedsReconcile`; nothing written |
| `push_while_another_runs_is_in_progress` | second `push` while the first one's effect runs → `InProgress`, nothing written |
| `push_without_origin_is_no_remote` | `origin` renamed → `NoRemote`, no events |
| `push_to_mirror_remote_is_refused` | `remote.origin.mirror=true` → `MirrorRemote`, no events |
| `push_with_sensitive_file_in_history_refused` | `.env` committed and deleted again after the starting checkpoint → `SensitiveFilesInRange([".env"])`, no events |
| `push_with_npmrc_in_range_refused` | `.npmrc` committed in the push range (credential-file list from `is_sensitive_path`, P7-1) → `SensitiveFilesInRange([".npmrc"])`, no events; there is no per-file approval |
| `push_url_differing_from_fetch_url_refused` | `remote set-url --push origin <other>` → `PushUrlDiffers`, no events |
| `push_the_remote_refuses_says_so` | another commit is on the remote branch when the approved push runs → `Write(Rejected)` to the caller, `operation.failed{effect: none}`, ref unchanged |
| `done_but_not_recorded_push_says_so` | the push landed but the store refuses the result → `Guard(NotRecorded)`; the next push is refused |
| `config_changed_after_approval_is_failed_none` | `remote.origin.pushurl` set, or `remote.origin.mirror=true`, between the approval and the push (effect hook `BeforePush`) → `operation.failed{effect: none}` (no push process started), no `outcome_unknown`, the bare repo has no ref and no reflog entry |
| `origin_repointed_after_approval_pushes_nothing` | between the approval and the push `origin` gets another URL (`remote set-url`, fetch and push together, also between two github.com addresses), or only a global `insteadOf` changes, or `origin` is removed → `OriginChanged`, `operation.failed{effect: none}`, neither bare repo has the ref, no event has an address |
| `origin_changed_while_the_push_ran_is_unknown` | `origin` is pointed at a repository that has the commit right after the push ended (landed, or killed) → `operation.outcome_unknown`, never `succeeded` |
| `the_card_names_the_github_repository` | github.com `origin` → the card ends with ` in <owner/repo>`, same `idempotency_key` as without it, and the push succeeds; an address with credentials or another host → only `to origin`, no event has the address |
| `reconcile_push_after_origin_changed_is_undeterminable` | recorded repository ≠ `origin` now (another one, or not on github.com) → `undeterminable`; the same repository in another spelling, or no recorded repository → `not_applied` |
| `push_without_base_checkpoint_refused` | a task in `pr` with no checkpoint carrying a worktree → `NoBase`, no events |
| `commit_on_detached_head_refused` | detached HEAD in the task worktree → `WorktreeNotReady`, HEAD unchanged, no events (the P4-2 probe answers `Orphan` first) |
| `commit_after_branch_switch_past_the_probe_refused` | test-only commit hook detaches HEAD after the probe → `WorktreeNotReady` from the step 4 branch check, HEAD unchanged, no events |
| `commit_landing_on_another_branch_has_no_checkpoint` | hook switches to branch `other` right before `commit_all` → `CommittedWithoutCheckpoint{committed.branch: "other"}`, no checkpoint |
| `refusal_before_git_commit_is_not_reported_as_committed` | hook makes another commit (HEAD moves), nothing to commit → `Write(NothingToCommit)`, not `CommittedWithoutCheckpoint` |

`crates/agentdock-orchestrator/tests/publish_pr.rs` (P7-3's fake `gh` binary and script, built by `tests/common` `fake_gh_bin` and installed with `install_exe`; origin URL is `https://github.com/o/r.git` — no real push happens in these tests: the store is seeded with a `git_push` operation that `succeeded` in this round):

| Test | Expected |
| --- | --- |
| `pr_requires_push_this_round` | no successful push → `NotPushed` |
| `pr_create_event_order` | after approval: `operation.recorded(pr_create, target{ref, base})` … `operation.succeeded{result{pr_number, url}}` |
| `existing_pr_reused_not_duplicated` | fake gh `pulls?head=` returns one open PR → `reused_existing`; `fake-gh.log` has no `pr create` call |
| `retry_after_crash_finds_pr` | crash after `pr create` → `reconcile` → `applied`; `pr create` is not called again |
| `body_passed_by_file_not_argv` | `fake-gh.log` argv has no body text and has `--body-file <path>`; the file no longer exists after the call |
| `secret_in_body_refused` | body contains `ghp_` + 36 `0`s → `SecretInText`, no events |
| `unsupported_remote_refused` | origin `https://gitlab.example/x.git` → `UnsupportedRemote` |
| `denied_pr_never_created` | user denies → no `pr create` in `fake-gh.log` |
| `gh_timeout_is_outcome_unknown` | fake gh sleeps past the timeout on `pr create` → `operation.outcome_unknown{killed}` |
| `gh_failure_then_lookup_empty_is_failed_none` | `pr create` exits non-zero, lookup empty → `operation.failed{effect: none}`; a retry is a superseding operation with its own approval |
| `wrong_state_refused`, `bad_text_refused` | task not in `pr` → `WrongState`; title with a newline / NUL / 257 chars / blank, body over 65,536 chars or with NUL, base starting with `-` → `Gh(BadArgument)`; no events |
| `closed_pr_is_not_reused` | only a closed PR of the branch → a new PR is created |
| `failed_lookup_creates_nothing` | lookup exits non-zero → `operation.failed{effect: none}`, no `pr create` |
| `origin_changed_after_approval_creates_nothing` | `origin` points at another repository between the approval and the effect → `OriginChanged`, `gh` not run again |
| `lookup_timeout_after_approval_is_not_unknown`, `unwritable_body_file_has_its_own_reason` | `Gh(Timeout)`; `BodyFile`; both `operation.failed{effect: none}`, no `pr create` |
| `a_second_request_while_the_card_is_open_is_in_progress` | push and PR creation while the card waits → `InProgress`, no events |
| `draft_pr_is_reused` | the open PR of the branch is a draft → `reused_existing`, no `pr create` |
| `renamed_repo_refused_before_approval` | `GET repos/o/r` names `o/renamed` or `n/r` → `Gh(RepoMoved)`; no readable name → `Gh(BadResponse)`; no events |
| `another_spelling_is_not_a_rename` | `full_name` is `O/R` → created as usual |
| `repo_transferred_while_waiting_creates_nothing` | transferred between the card and the effect, lookup empty → `operation.failed{effect: none}`, no `pr create` |
| `rename_during_create_never_opens_a_second_pr` | renamed right before `pr create` (exit 0 with the new URL, or exit 1) → `outcome_unknown`; `reconcile` → `undeterminable`; another base → `BaseLocked`, the same one → `Gh(RepoMoved)`; after `origin` is updated the PR is found; `pr create` ran once |
| `crashed_gh_is_outcome_unknown` | `pr create` ends by a signal (Unix) or a crash status (Windows), lookup empty → `operation.outcome_unknown` |
| `gh_that_cannot_start_is_failed_none` | the executable is gone when `pr create` starts → `operation.failed{effect: none}` |
| `failed_create_that_landed_is_succeeded` | `pr create` exits non-zero, the lookup finds a new PR → `operation.succeeded` |
| `unreadable_answers_are_outcome_unknown` | exit 0 with a URL of another repository and an empty lookup; exit non-zero and the lookup fails → `operation.outcome_unknown` |
| `reconcile_findings` | none → `not_applied`; closed / merged / lookup failure / renamed / transferred / no readable name → `undeterminable`; open draft → `applied`; never a `pr create` |
| `reconcile_after_origin_changed_is_undeterminable` | `origin` names another repository than the attempt → `undeterminable` without `gh`; only another spelling → looked up as usual |
| `reconcile_of_another_head_branch_refused` | the recorded `ref` is not the task branch → `NotReconcilable`, no events |
| `superseding_create_after_not_applied` | new `operation.recorded` with `supersedes_operation_id` and a new approval |
| `unknown_attempt_blocks_a_request_that_passed_the_gate_before` | a request waits in the name check while one into `main` ends `outcome_unknown` → into `main`: `NeedsReconcile`; into `develop`: `BaseLocked`, also when the other one was reconciled `not_applied` meanwhile; no card, no events; `pr create` ran once |
| `another_base_is_refused_after_an_unclear_attempt` | the list misses the PR all along: unknown → `not_applied` → same base `failed{none}` → denied card → failed lookup; after each step another base is `BaseLocked` in the preview and in the creation (with a preview shown earlier), no card, no events, no `pr create`; once the PR is found, another base follows step 8.1 |
| `another_base_is_refused_after_undeterminable`, `another_base_is_refused_after_a_restart` | the same after `undeterminable`, and after the store was closed, recovered and the task resumed; the same base then creates |
| `another_base_is_possible_after_applied`, `another_base_is_possible_after_a_certain_failure` | the unclear attempt was reconciled `applied`, or there is only a `failed{none}` → another base as before |
| `the_base_of_the_unclear_attempt_counts` | the PR into `main` is recorded and closed, the one into `develop` is unclear → `trunk` is `BaseLocked { develop }`; `main` returns the recorded PR |
| `another_spelling_of_the_base_is_another_base` | `refs/heads/main`, `heads/main`, `Main`, `MAIN` after `main` → `BaseLocked`; no base → allowed while the default branch is `main` |
| `another_task_keeps_its_own_choice_of_base` | a second task creates into `develop`; the first one stays `BaseLocked`, also after that success |
| `running_attempt_blocks_a_request_that_passed_the_gate_before` | the same while the other request is `started` → `InProgress`, no card; `pr create` ran once |
| `a_request_that_waited_follows_the_latest_attempt` | same base: the other request succeeded → its PR is returned; it ended `failed{none}` → the waiting one supersedes it |
| `a_new_round_while_waiting_needs_its_own_push` | the task went through another round meanwhile → `NotPushed`, no card |
| `printed_url_counts_whatever_the_exit_status` | the PR URL on stdout, then exit 1 or a crash, lookup empty → `operation.succeeded`; a URL of another repository does not count |
| `only_what_was_previewed_is_created` | the preview holds the exact text and target and records nothing; another title, body, base, draft flag, repository or default branch → `PreviewChanged` without a card; the shown one is created as shown |
| `recorded_open_pr_missing_from_the_lookup_is_reused` | the lookup shows none, or only an older closed one, and the recorded PR is open or draft → reused, no `pr create` |
| `recorded_pr_of_a_renamed_repository_is_reused` | `origin` updated after a rename; the recorded number answers under the new name → reused |
| `undecidable_recorded_pr_creates_nothing` | the recorded PR cannot be read, answers with another number, or is open in the repository `origin` named before → `EarlierPrUnreadable` / `EarlierPrElsewhere`, `operation.failed{effect: none}`, no `pr create` |
| `recorded_closed_pr_does_not_block_a_new_one` | closed → a new PR into another base; a closed PR that the list shows only after a refused `pr create` is not taken for the new one |
| `sweep_removes_only_left_behind_body_files`, `sweep_leaves_file_links` | only regular files with the exact name go; other names, folders, links and a linked directory stay |
| `second_round_needs_a_push_and_keeps_the_pr` | second PR round: `NotPushed` until a push of that round; then the recorded PR, no new operation |

## 7. Acceptance commands and expected results

```bash
cargo test -p agentdock-integrations --test git_write -- --test-threads=1        # 22 pass
cargo test -p agentdock-orchestrator --test publish_push -- --test-threads=1     # 34 pass (P7-2b-3)
cargo test -p agentdock-orchestrator --test publish_pr -- --test-threads=1       # 52 pass (P7-2b-4)
cargo test -p agentdock-desktop --lib commands::publish                           # 13 pass (P7-2b-3)
npx vitest run src/ipc/publish.test.ts                                           # 8 pass (P7-2b-3)
```

Windows-only (CI `rust-windows`): the same three suites pass on `windows-latest` (fake gh copied with `.exe`).

Manual (owner, after P7-2b, against a throwaway GitHub test repo — **never** `ChiJiun/agentdock`): approve push and PR in the UI → a PR appears on GitHub; close and reopen AgentDock → no second PR.

## 8. Spec references and porting sources

All line numbers refer to main `c9e33cf`.

- `docs/contracts/checkpoint-and-replay.md` lines 71–83 (Classification: `git_push` identity is `remote`, `ref`, `expected_sha`; `pr_create` is `ref`, `base`; force push is `destructive_command`), lines 98–113 (Rules 1–11: record intent first, one approval one execution, no duplicate keys, read-only reconciliation; line 111 Rule 9: push bound to a checkpoint).
- `docs/contracts/fixtures/01-happy-path-pr.jsonl` events 38–44 (push event order and target example).
- `docs/contracts/state-machines.md` lines 127–128 (T33, T34), line 175 (`pr_published_this_round`).
- `docs/tasks/P2-5-projections-conformance.md` §4 (Rule 9: checkpoint conditions for `git_push`).
- ADR-0002 line 130 APR-10 (push asks by default), line 150 PRL-1 (reviewed SHA must equal PR head), line 159 PRL-10 (`gh` argument allowlist).
- Issue #10 Requirements items 5 and 8 (explicit approval before push/PR; replay after crash creates no duplicate PR).
- Scenario references (do not copy code): PR #29, SHA `c57b824`, `apps/runtime/task-workflow.test.mjs` line 195 (reviewed commit, PR head and CI commit must be the tested commit), line 340 (retried requests are idempotent: no duplicate tasks/evidence/transitions), line 470 (PR URL must belong to the task's repo).

## 9. Dependencies

| crate | Version | Status |
| --- | --- | --- |
| `tempfile` | `3.27.0` (MIT OR Apache-2.0), the version in main `Cargo.lock` | P7-2b adds it to `[dependencies]` of `crates/agentdock-orchestrator/Cargo.toml` (on main `bba2620` the orchestrator has no `tempfile` at all) for the PR body file of §5 (`tempfile::NamedTempFile`); CONVENTIONS §0 rule 2 (b): already in main `Cargo.lock`, same version, `cargo deny check` passes, no separate audit; only if no earlier packet added it (P4-6b adds the same entry, README "Shared files") |

Crate dependencies added (`+` in §3 `Crate deps used`): `agentdock-orchestrator` gains `agentdock-integrations` (path) for `PublishService` (each only if no earlier packet added it, README "Shared files").

## 10. Model tier

Strong model implements and reviews. This is AgentDock's first feature with irreversible external effects; a mistake in order, idempotency or reconciliation causes duplicate PRs or unapproved pushes.

## 11. Common mistakes and pitfalls

- `git push origin HEAD`: the agent may move HEAD before the push; always push `<expected_sha>:refs/heads/<branch>`.
- Adding `--force-with-lease` "for safety": it still rewrites remote history, a `destructive_command`; not in this packet.
- Marking push failure as `failed{effect: none}`: after a timeout or network drop the push may have landed (or land later). Only a remote rejection (the single porcelain line for the task ref with `[rejected]` / `[remote rejected]`) or a refusal before the push process started is `none`; everything else is `outcome_unknown` and goes through reconciliation.
- Committing during `pr` (allowed by `commit`) makes the next push fail with `UntestedCommit` by design: new content must go back through verifying.
- "Pushing again to be safe" after a crash: violates Rule 4; only reconcile. A second push needs a new operation and a new approval.
- PR body on the command line: Windows caps the command line at 32,767 chars and the text shows in process listings; use `--body-file`.
- Sending the PR body after redaction changed it: the user approved the original; sending a rewrite means sending unapproved content. Refuse instead.
- `git add .` plus `.gitignore` exceptions missing sensitive files: checking the staged list after `add -A` is the reliable way.
- Skipping the pre-push checkpoint: the projector rejects `operation.started` under Rule 9 and `execute_guarded` returns `Rejected`. That is intended protection; do not loosen the projector to make tests pass.
- Reading the sensitive-file check as a guarantee. Threat model (owner decision, P7-2b-1): it protects against an agent that **pushes a file like `.env` by mistake**. It does not stop an agent that forges git internals on purpose. `safe_config` turns off `core.commitGraph`, `pack.useBitmaps` and `push.useBitmaps`, and the wrapper sets `GIT_NO_REPLACE_OBJECTS` / `GIT_GRAFT_FILE`, so `log` and `push` read the same history in the cases found so far. **Residual risk, not handled** (P5-1 residual risk): a rewritten `shallow` file, `objects/info/alternates`, a forged `multi-pack-index`, edited or planted object files, and a secret committed under an ordinary file name. The commit sha is immutable, but how it is read depends on files the agent can write (`shallow`, object and pack files), so "checked against the immutable `expected_sha`" is not a guarantee. Sensitive files get no user-approved exception (owner decision); widening the name list is a separate PR after #172.

## 12. Reviewer checklist

- [ ] Is the pushed refspec always `<expected_sha>:refs/heads/agentdock/task-<12 hex>`, never forced, never another ref?
- [ ] Does the effect push only while `origin` still resolves to the URL that was read before the card, and is that URL never written or shown?
- [ ] Is "only the tested commit" enforced from projection facts, not from the frontend?
- [ ] Does every push/PR go through `execute_guarded`, with the effect only after `operation.started`?
- [ ] Is `failed{effect: none}` written only for a remote rejection (the single porcelain line for `refs/heads/<branch>` with `!` and `[rejected]` / `[remote rejected]`) or a refusal before the push process started, and every timeout/kill, `[remote failure]`, other-ref line or missing line written as `outcome_unknown` (after `ls-remote`)?
- [ ] Is reconciliation read-only, and are repeat requests idempotent (`AlreadyDone`, `NeedsReconcile`, `supersedes_operation_id`)?
- [ ] Does P7-2b use only `GhRequest::PrCreate` (closed enum), pass the body by file, and refuse redaction-altered text?
