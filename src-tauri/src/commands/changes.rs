//! `changes_summary` and `changes_file_diff` (P7-1a, issue #9; WT-7, UX-64): the Changes tab's
//! read-only view of a task's worktree. Nothing is written: no Git write, no event, no log of the
//! diff content (it may contain secrets; it is returned to the window only).
//!
//! Every call re-confirms the worktree (P5-3: never cache a scope): the task's projection row
//! gives the recorded `worktree_path` and `branch`, its project's `local_path` is the only source
//! root, the P5-2 plan for the task must name exactly that path and branch, and
//! `WorktreeManager::task_scope` must say `Ready`; the worktree then passes
//! `PathIntent::Cwd` before Git runs in it. Anything else is `worktree_not_ready`.
//!
//! The worktree root is P5-2's `WorktreeManager::default_root` of the project repository (WT-1).
//! P8-3 (`TaskService`) owns the `WorktreeManager` once it exists; it should hand its manager to
//! these bodies instead of the per-call one built here (a different root makes every task
//! `worktree_not_ready`, never another folder).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use agentdock_core::{EventBody, EventEnvelope, TaskId};
use agentdock_integrations::git::diff::{change_set, file_diff, ChangeSet, DiffError, FileDiff};
use agentdock_integrations::git::status::{status_counts, WorktreeStatusCounts};
use agentdock_integrations::git::{Git, GitError};
use agentdock_integrations::worktree::WorktreeManager;
use agentdock_policy::path_scope::{PathIntent, ScopeDecision, ScopedPath, WorkspaceScope};
use agentdock_store::Store;
use serde::Serialize;

use super::{when_ready, IpcError};
use crate::state::AppState;

/// The empty hooks directory the P5-1 wrapper points `core.hooksPath` at, under the app data dir.
const HOOKS_DIR: &str = "git-empty-hooks";
/// Events read per page while looking for the task's first worktree checkpoint.
const PAGE: usize = 500;

/// What `changes_summary` returns (shared fixture `tests/fixtures/ipc/changes_summary.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChangesSummary {
    pub status: WorktreeStatusCounts,
    pub changes: ChangeSet,
}

#[tauri::command]
pub async fn changes_summary(
    state: tauri::State<'_, AppState>,
    task_id: String,
) -> Result<ChangesSummary, IpcError> {
    changes_summary_in(&state, &task_id, &host_path_dirs()).await
}

#[tauri::command]
pub async fn changes_file_diff(
    state: tauri::State<'_, AppState>,
    task_id: String,
    path: String,
) -> Result<FileDiff, IpcError> {
    changes_file_diff_in(&state, &task_id, &path, &host_path_dirs()).await
}

/// AgentDock has no git path setting yet; P5-1's discovery then uses PATH only (as P5-4 does).
fn host_path_dirs() -> Vec<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect()
}

/// Body of `changes_summary`. `path_dirs` is where git is looked for (injected by tests).
pub(crate) async fn changes_summary_in(
    state: &AppState,
    task_id: &str,
    path_dirs: &[PathBuf],
) -> Result<ChangesSummary, IpcError> {
    let t = open_task(state, task_id, path_dirs).await?;
    let status = status_counts(&t.git, &t.worktree)
        .await
        .map_err(git_error)?;
    let changes = change_set(&t.git, &t.worktree, t.base_sha.as_deref())
        .await
        .map_err(git_error)?;
    Ok(ChangesSummary { status, changes })
}

/// Body of `changes_file_diff`: `path` must be one of the paths `changes_summary` lists (checked
/// against a fresh change set by `file_diff`).
pub(crate) async fn changes_file_diff_in(
    state: &AppState,
    task_id: &str,
    path: &str,
    path_dirs: &[PathBuf],
) -> Result<FileDiff, IpcError> {
    let t = open_task(state, task_id, path_dirs).await?;
    file_diff(&t.git, &t.worktree, t.base_sha.as_deref(), path)
        .await
        .map_err(diff_error)
}

/// A task's worktree, confirmed for this one call.
struct OpenTask {
    git: Git,
    worktree: ScopedPath,
    base_sha: Option<String>,
}

/// What the projections say about the task.
struct TaskRecord {
    repo: String,
    branch: Option<String>,
    worktree_path: Option<String>,
    base_sha: Option<String>,
}

async fn open_task(
    state: &AppState,
    task_id: &str,
    path_dirs: &[PathBuf],
) -> Result<OpenTask, IpcError> {
    let ready = state.ready()?;
    let task = TaskId::parse(task_id).map_err(|_| not_found())?;
    let store = Arc::clone(&ready.store);
    let id = task.clone();
    let record = when_ready(state, move || task_record(&store, &id)).await?;
    let git = Git::discover(
        None,
        path_dirs,
        ready.data_dir.join(HOOKS_DIR),
        Arc::clone(&ready.redactor),
    )
    .await
    .map_err(git_error)?;
    let worktree = confirm_worktree(&git, &record, &task).await?;
    Ok(OpenTask {
        git,
        worktree,
        base_sha: record.base_sha,
    })
}

/// The task row, its project's `local_path` and the base commit. The store has no read API for
/// `projects` yet, so that one query runs inside `Store::transact` (as `workspace_trust_status`
/// does; nothing is appended).
fn task_record(store: &Store, task: &TaskId) -> Result<TaskRecord, IpcError> {
    let row = store
        .task(task)
        .map_err(read_error)?
        .ok_or_else(not_found)?;
    let repo: Option<String> = store
        .transact(|tx| {
            Ok(tx.sql().query_row(
                "SELECT (SELECT local_path FROM projects WHERE project_id = ?1 \
                 AND removed_at IS NULL)",
                [row.project_id.as_str()],
                |r| r.get(0),
            )?)
        })
        .map_err(read_error)?;
    Ok(TaskRecord {
        repo: repo.ok_or_else(not_ready)?,
        branch: row.branch,
        worktree_path: row.worktree_path,
        base_sha: base_sha(store, task)?,
    })
}

/// `head_sha` of the task's **first** `task.checkpoint_recorded` that carries a `worktree` (P8-3
/// writes it right after creating the worktree, so it is the task's starting point); `None`
/// when there is none. The projection keeps only the latest checkpoint, so the log is read.
fn base_sha(store: &Store, task: &TaskId) -> Result<Option<String>, IpcError> {
    let authority = store.authority().clone();
    let mut after = 0;
    loop {
        let page = store
            .events_after(&authority, after, PAGE)
            .map_err(read_error)?;
        if let Some(sha) = first_worktree_checkpoint(&page, task) {
            return Ok(Some(sha));
        }
        match page.last() {
            Some(last) if page.len() == PAGE => after = last.seq,
            _ => return Ok(None),
        }
    }
}

pub(crate) fn first_worktree_checkpoint(events: &[EventEnvelope], task: &TaskId) -> Option<String> {
    events
        .iter()
        .filter(|e| e.task_id.as_ref() == Some(task))
        .find_map(|e| match e.body() {
            Ok(EventBody::TaskCheckpointRecorded(p)) => {
                p.worktree.map(|w| w.head_sha.as_str().to_string())
            }
            _ => None,
        })
}

/// The P5-2 plan of the task must be the recorded one, and P5-3 must say `Ready`.
async fn confirm_worktree(
    git: &Git,
    record: &TaskRecord,
    task: &TaskId,
) -> Result<ScopedPath, IpcError> {
    let recorded = record.worktree_path.as_deref().ok_or_else(not_ready)?;
    let sources = WorkspaceScope::new(&[PathBuf::from(&record.repo)]).map_err(|_| not_ready())?;
    let repo_top = sources.roots().first().cloned().ok_or_else(not_ready)?;
    let manager = WorktreeManager::new(
        git.clone(),
        sources,
        WorktreeManager::default_root(&repo_top),
    )
    .map_err(|_| not_ready())?;
    let repo = repo_top.to_str().ok_or_else(not_ready)?;
    let plan = manager.plan(repo, task).await.map_err(|_| not_ready())?;
    let branch_ok = record.branch.as_deref().is_none_or(|b| b == plan.branch);
    if !branch_ok || !same_path(Path::new(recorded), &plan.path) {
        return Err(not_ready());
    }
    let scope = manager.task_scope(&plan).await.map_err(|_| not_ready())?;
    let path = plan.path.to_str().ok_or_else(not_ready)?;
    match scope.check(path, None, PathIntent::Cwd) {
        ScopeDecision::Allow(p) => Ok(p),
        _ => Err(not_ready()),
    }
}

/// Component comparison; case-insensitive on Windows (WT-9).
fn same_path(a: &Path, b: &Path) -> bool {
    let key = |p: &Path| -> Vec<String> {
        p.components()
            .map(|c| {
                let s = c.as_os_str().to_string_lossy();
                if cfg!(windows) {
                    s.to_lowercase()
                } else {
                    s.into_owned()
                }
            })
            .collect()
    };
    key(a) == key(b)
}

fn not_found() -> IpcError {
    IpcError {
        code: "not_found".to_string(),
        message: "unknown task".to_string(),
    }
}

fn not_ready() -> IpcError {
    IpcError {
        code: "worktree_not_ready".to_string(),
        message: "the task's worktree is not ready".to_string(),
    }
}

/// The store error itself is not shown (it may name the database path).
fn read_error(_: agentdock_store::Error) -> IpcError {
    IpcError {
        code: "internal".to_string(),
        message: "the task could not be read".to_string(),
    }
}

/// The wrapper's messages are redacted (secrets, the home folder) and never contain config values.
/// Other absolute paths are cut here: a user name can be in them too.
pub(crate) fn git_message(e: &GitError) -> String {
    cut_absolute_paths(&e.to_string())
}

/// `D:/a b/.git/index.lock` -> `…/.git/index.lock`, `/srv/a/b` -> `…/b`. An unquoted path with
/// spaces is cut up to its last separator before the next `: `, `; ` or `, ` and another absolute
/// path: any other comma or parenthesis can be part of a folder name.
fn cut_absolute_paths(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let before = out.chars().next_back();
        let quote = before.filter(|b| matches!(b, '\'' | '"' | '`'));
        let boundary = quote.is_some()
            || matches!(before, None | Some(' ' | '(' | '='))
            || out.ends_with("file:");
        if !boundary || !starts_absolute(rest) {
            out.push(c);
            rest = &rest[c.len_utf8()..];
            continue;
        }
        let end = match quote {
            Some(q) => closing_quote(rest, q),
            None => {
                let hard = [": ", "; "].iter().filter_map(|stop| rest.find(stop)).min();
                let text = &rest[..hard.unwrap_or(rest.len())];
                text.match_indices(", ")
                    .map(|(i, _)| i)
                    .find(|i| starts_absolute(&text[i + 2..]))
                    .or(hard)
            }
        }
        .unwrap_or(rest.len());
        let path = rest[..end].replace('\\', "/");
        out.push_str("…/");
        match path.rfind("/.git/") {
            // Another path can follow. The kept text has no `/.git/`, so this is one level deep.
            Some(i) => out.push_str(&cut_absolute_paths(&path[i + 1..])),
            None => {
                let keep = path.trim_end_matches('/').rfind('/').map_or(0, |i| i + 1);
                out.push_str(&path[keep..]);
            }
        }
        rest = &rest[end..];
    }
    out
}

/// The end of a quoted path: the last closing quote before the next quoted word. A folder name can
/// hold the quote character too (`'D:/O'Brien/a.txt'`).
fn closing_quote(text: &str, quote: char) -> Option<usize> {
    let mut end = None;
    for (i, _) in text.match_indices(quote) {
        let opens = text[..i].ends_with(|c: char| c.is_whitespace() || matches!(c, '(' | '='));
        if opens && end.is_some() {
            break;
        }
        if !text[i + quote.len_utf8()..].starts_with(char::is_alphanumeric) {
            end = Some(i);
        }
    }
    end
}

fn starts_absolute(text: &str) -> bool {
    let separator = |b: &u8| matches!(b, b'/' | b'\\');
    match text.as_bytes() {
        [drive, b':', s, ..] if drive.is_ascii_alphabetic() => separator(s),
        [s, next, ..] => separator(s) && *next != b' ',
        _ => false,
    }
}

fn git_code(e: &GitError) -> &'static str {
    match e {
        GitError::UntrustedRepoConfig(_) | GitError::ConfigChangedDuringRun(_) => {
            "untrusted_repo_config"
        }
        _ => "git_failed",
    }
}

fn git_error(e: GitError) -> IpcError {
    IpcError {
        code: git_code(&e).to_string(),
        message: git_message(&e),
    }
}

/// IPC-only codes: every one is listed in `changes_summary.json` `error_codes`.
pub(crate) fn diff_error_code(e: &DiffError) -> &'static str {
    match e {
        DiffError::NotChanged => "path_not_changed",
        DiffError::Sensitive => "sensitive_file",
        DiffError::Binary => "binary_file",
        DiffError::NotReadable => "file_not_readable",
        DiffError::Git(e) => git_code(e),
    }
}

fn diff_error(e: DiffError) -> IpcError {
    if let DiffError::Git(e) = e {
        return git_error(e);
    }
    IpcError {
        code: diff_error_code(&e).to_string(),
        message: e.to_string(),
    }
}

/// Fixed values shared with the TS fixture (`tests/fixtures/ipc/changes_summary.json`).
pub fn sample_changes_summary() -> ChangesSummary {
    use agentdock_integrations::git::diff::{ChangeKind, ChangedFile};
    use agentdock_integrations::git::status::UpstreamState;
    let file = |path: &str, kind, added, removed| ChangedFile {
        path: path.to_string(),
        old_path: None,
        kind,
        added,
        removed,
        binary: false,
        sensitive: false,
    };
    ChangesSummary {
        status: WorktreeStatusCounts {
            head_sha: Some("0123456789abcdef0123456789abcdef01234567".to_string()),
            branch: Some("agentdock/task-0123456789ab".to_string()),
            upstream: UpstreamState::Tracking {
                upstream: "origin/agentdock/task-0123456789ab".to_string(),
                ahead: 2,
                behind: 0,
            },
            staged: 1,
            unstaged: 2,
            untracked: 2,
            conflicted: 0,
            ignored: 3,
            ignored_capped: false,
        },
        changes: ChangeSet {
            base_sha: Some("89abcdef0123456789abcdef0123456789abcdef".to_string()),
            files: vec![
                ChangedFile {
                    sensitive: true,
                    ..file(".env", ChangeKind::Untracked, None, None)
                },
                file(
                    "<script>alert(1)</script>.md",
                    ChangeKind::Added,
                    Some(3),
                    Some(0),
                ),
                ChangedFile {
                    binary: true,
                    ..file("logo.png", ChangeKind::Modified, None, None)
                },
                ChangedFile {
                    old_path: Some("src/old name.ts".to_string()),
                    ..file("src/新 名稱.ts", ChangeKind::Renamed, Some(1), Some(1))
                },
            ],
            files_capped: false,
            added: 4,
            removed: 1,
        },
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use std::collections::BTreeSet;

    use agentdock_core::payload::task::{CheckpointWorktree, TaskCheckpointRecordedPayload};
    use agentdock_core::{
        Actor, ActorKind, CheckpointId, GitSha, ProjectId, Redaction, TaskState, Timestamp,
    };
    use agentdock_integrations::git::diff::ChangeKind;
    use agentdock_integrations::git::status::UpstreamState;
    use tauri::async_runtime::block_on;

    use super::*;

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!(
            "../../tests/fixtures/ipc/changes_summary.json"
        ))
        .unwrap()
    }

    fn fixture_set(key: &str) -> BTreeSet<String> {
        fixture()["values"][key]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn summary_serializes_exactly_like_shared_fixture() {
        let actual = serde_json::to_value(sample_changes_summary()).unwrap();
        assert_eq!(
            actual,
            fixture()["summary"],
            "Rust drifted from the TS fixture"
        );
    }

    /// Every `UpstreamState` kind and `ChangeKind` value; a new variant fails to compile here
    /// until it is listed (and then fails until the fixture lists it too).
    #[test]
    fn enum_values_match_fixture() {
        let upstream = |u: &UpstreamState| match u {
            UpstreamState::NoRemote
            | UpstreamState::NoUpstream
            | UpstreamState::Tracking { .. }
            | UpstreamState::Gone { .. } => serde_json::to_value(u).unwrap()["kind"]
                .as_str()
                .unwrap()
                .to_string(),
        };
        let upstreams = [
            UpstreamState::NoRemote,
            UpstreamState::NoUpstream,
            UpstreamState::Tracking {
                upstream: "o/x".into(),
                ahead: 0,
                behind: 0,
            },
            UpstreamState::Gone {
                upstream: "o/x".into(),
            },
        ];
        let got: BTreeSet<String> = upstreams.iter().map(upstream).collect();
        assert_eq!(got.len(), 4);
        assert_eq!(got, fixture_set("upstream_kinds"));

        let kind = |k: ChangeKind| match k {
            ChangeKind::Added
            | ChangeKind::Modified
            | ChangeKind::Deleted
            | ChangeKind::Renamed
            | ChangeKind::Untracked
            | ChangeKind::TypeChanged
            | ChangeKind::Conflicted => serde_json::to_value(k)
                .unwrap()
                .as_str()
                .unwrap()
                .to_string(),
        };
        let kinds: BTreeSet<String> = [
            ChangeKind::Added,
            ChangeKind::Modified,
            ChangeKind::Deleted,
            ChangeKind::Renamed,
            ChangeKind::Untracked,
            ChangeKind::TypeChanged,
            ChangeKind::Conflicted,
        ]
        .into_iter()
        .map(kind)
        .collect();
        assert_eq!(kinds.len(), 7);
        assert_eq!(kinds, fixture_set("change_kinds"));
    }

    /// The codes these two commands can return besides `starting` / `startup_failed`.
    #[test]
    fn error_codes_match_fixture() {
        let mut codes: BTreeSet<String> = [
            DiffError::NotChanged,
            DiffError::Sensitive,
            DiffError::Binary,
            DiffError::NotReadable,
            DiffError::Git(GitError::BadArgument),
            DiffError::Git(GitError::UntrustedRepoConfig(vec![])),
        ]
        .iter()
        .map(|e| diff_error_code(e).to_string())
        .collect();
        codes.extend([not_found().code, not_ready().code, read_error_code()]);
        let fixture: BTreeSet<String> = fixture()["error_codes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert_eq!(codes, fixture);
    }

    #[test]
    fn untrusted_repo_config_has_its_own_code() {
        for (e, code) in [
            (
                GitError::UntrustedRepoConfig(vec![]),
                "untrusted_repo_config",
            ),
            (
                GitError::ConfigChangedDuringRun(vec![]),
                "untrusted_repo_config",
            ),
            (GitError::SubmoduleLimit, "git_failed"),
        ] {
            assert_eq!(diff_error_code(&DiffError::Git(e)), code);
        }
        let ipc = git_error(GitError::UntrustedRepoConfig(vec![]));
        assert_eq!(ipc.code, "untrusted_repo_config");
        assert!(ipc.message.contains("does not allow"), "{}", ipc.message);
    }

    #[test]
    fn git_message_has_no_absolute_path() {
        for (raw, shown) in [
            (
                "fatal: Unable to create 'D:/Code/some one/repo/.git/index.lock': File exists.",
                "fatal: Unable to create '…/.git/index.lock': File exists.",
            ),
            (
                r"error: open(C:\Users\some one\a.txt): Permission denied",
                "error: open(…/a.txt): Permission denied",
            ),
            (
                "core.hookspath (file:/srv/some one/repo/.git/config): can run a program",
                "core.hookspath (file:…/.git/config): can run a program",
            ),
            (
                "fatal: not a git repository: /srv/some one/repo",
                "fatal: not a git repository: …/repo",
            ),
            (
                "error: open(D:/Doe, John/repo/a.txt): Permission denied",
                "error: open(…/a.txt): Permission denied",
            ),
            (
                r"cannot open C:\Work, B, C\some one\a.txt; giving up",
                "cannot open …/a.txt; giving up",
            ),
            (
                "error: open(C:/Work (Doe)/repo/a.txt): Permission denied",
                "error: open(…/a.txt): Permission denied",
            ),
            (
                "cannot open /srv/some one/x, /srv/Doe, John/y, giving up",
                "cannot open …/x, …/y, giving up",
            ),
            (
                "error: /srv/some one/x: see a/b; /srv/some one/y; see c/d",
                "error: …/x: see a/b; …/y; see c/d",
            ),
            (
                "error: /srv/some one/x: see a/b, /srv/some one/y",
                "error: …/x: see a/b, …/y",
            ),
            (
                "fatal: Unable to create 'D:/O'Brien/repo/.git/index.lock': File exists.",
                "fatal: Unable to create '…/.git/index.lock': File exists.",
            ),
            (
                "cannot open '/srv/the Does' files/repo/a.txt'",
                "cannot open '…/a.txt'",
            ),
            (
                "cannot rename '/srv/O'Brien/a/x' to '/srv/O'Brien/b/y': can't see 'src/a.rs'",
                "cannot rename '…/x' to '…/y': can't see 'src/a.rs'",
            ),
            (
                "dubious ownership at 'D:/O'Brien/repo'\n'D:/O'Brien/repo' is owned by:\n\t'S-1/5'",
                "dubious ownership at '…/repo'\n'…/repo' is owned by:\n\t'S-1/5'",
            ),
            (
                "cannot open 'D:/Work 'old/repo/a.txt': see c/d",
                "cannot open '…/a.txt': see c/d",
            ),
            (
                "cannot link /srv/some one/.git/x to /srv/some one/y",
                "cannot link …/.git/x to …/y",
            ),
            ("cannot open 'D:/O'Brien/repo/a", "cannot open '…/a"),
            (
                "detected dubious ownership in repository at 'D:/'",
                "detected dubious ownership in repository at '…/D:/'",
            ),
            ("cannot open D:/", "cannot open …/D:/"),
            ("cannot open D:\\", "cannot open …/D:/"),
            (
                "cannot open D:/: Permission denied",
                "cannot open …/D:/: Permission denied",
            ),
            ("see //: x", "see …///: x"),
            ("see \\\\", "see …///"),
            (
                "cannot link /srv/some one/.git/x to D:/",
                "cannot link …/.git/x to …/D:/",
            ),
            (
                "see ~/repo, https://example.invalid/a/b and src/a.rs / b",
                "see ~/repo, https://example.invalid/a/b and src/a.rs / b",
            ),
        ] {
            assert_eq!(cut_absolute_paths(raw), shown);
        }
        let failed = || GitError::Failed {
            status: 128,
            stderr: "cannot open /srv/someone/x".into(),
        };
        for ipc in [git_error(failed()), diff_error(DiffError::Git(failed()))] {
            assert!(ipc.message.contains("…/x"), "{}", ipc.message);
            assert!(!ipc.message.contains("someone"), "{}", ipc.message);
        }
    }

    fn read_error_code() -> String {
        IpcError {
            code: "internal".into(),
            message: String::new(),
        }
        .code
    }

    fn checkpoint(task: &TaskId, head: Option<&str>) -> EventEnvelope {
        let now = Timestamp::now();
        let body = EventBody::TaskCheckpointRecorded(TaskCheckpointRecordedPayload {
            checkpoint_id: CheckpointId::generate(),
            phase: TaskState::Preparing,
            through_seq: 1,
            worktree: head.map(|h| CheckpointWorktree {
                head_sha: GitSha::parse(h).unwrap(),
                branch: "agentdock/task-0123456789ab".into(),
                dirty: false,
                diff_sha256: None,
            }),
            open_operation_ids: vec![],
            pending_approval_ids: vec![],
        });
        EventEnvelope::new_live(
            agentdock_core::AuthorityId::local(),
            Some(ProjectId::generate()),
            Some(task.clone()),
            None,
            Actor {
                kind: ActorKind::Orchestrator,
                id: None,
            },
            &body,
            Redaction {
                policy_version: 1,
                applied_rules: vec![],
            },
            now,
            now,
        )
    }

    /// The first checkpoint **with a worktree** of **this** task; later ones (after the agent
    /// committed) never move the base.
    #[test]
    fn base_is_first_worktree_checkpoint_of_the_task() {
        let task = TaskId::generate();
        let other = TaskId::generate();
        let (a, b, c) = ("a".repeat(40), "b".repeat(40), "c".repeat(40));
        let events = vec![
            checkpoint(&other, Some(&a)),
            checkpoint(&task, None),
            checkpoint(&task, Some(&b)),
            checkpoint(&task, Some(&c)),
        ];
        assert_eq!(first_worktree_checkpoint(&events, &task), Some(b));
        assert_eq!(first_worktree_checkpoint(&events[..2], &task), None);
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent dock 測試-changes-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ready_state(dir: &Path) -> AppState {
        let state = AppState::default();
        let boot = crate::bootstrap::bootstrap(crate::bootstrap::BootstrapInput {
            data_dir: dir.join("app data"),
            host_env: &[],
            home_dirs: vec![],
            now: Timestamp::now(),
        })
        .unwrap();
        state.set(Ok(Arc::new(boot)));
        state
    }

    #[test]
    fn refused_until_ready_and_unknown_task_not_found() {
        let starting = AppState::default();
        let task = TaskId::generate().to_string();
        let dirs = host_path_dirs();
        let err = block_on(changes_summary_in(&starting, &task, &dirs)).unwrap_err();
        assert_eq!(err.code, "starting");
        let err = block_on(changes_file_diff_in(&starting, &task, "a", &dirs)).unwrap_err();
        assert_eq!(err.code, "starting");

        let dir = temp_dir("ids");
        let state = ready_state(&dir);
        for id in [task.as_str(), "../etc", ""] {
            let err = block_on(changes_summary_in(&state, id, &dirs)).unwrap_err();
            assert_eq!(err.code, "not_found", "{id}");
            let err = block_on(changes_file_diff_in(&state, id, "a", &dirs)).unwrap_err();
            assert_eq!(err.code, "not_found", "{id}");
        }
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn git_ok(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.autocrlf=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn record_task(
        store: &Store,
        repo: &Path,
        task: &TaskId,
        branch: Option<&str>,
        worktree: Option<&Path>,
    ) {
        use agentdock_core::payload::task::AutoResumePolicy;
        use agentdock_core::payload::TaskCreatedPayload;
        use agentdock_store::NewEvent;
        let now = Timestamp::now();
        // One live project per folder (P2-9a `projects_live_path`): later tasks of the same
        // repo reuse its project.
        let project = store
            .transact(|tx| {
                let existing: Option<String> = tx.sql().query_row(
                    "SELECT (SELECT project_id FROM projects WHERE local_path = ?1 \
                     AND removed_at IS NULL)",
                    [repo.to_str().unwrap()],
                    |r| r.get(0),
                )?;
                if let Some(id) = existing {
                    return Ok(ProjectId::parse(&id).unwrap());
                }
                let project = ProjectId::generate();
                tx.sql().execute(
                    "INSERT INTO projects (project_id, name, local_path, environment_id, \
                     created_at) VALUES (?1, 'p', ?2, 'env_x', ?3)",
                    [
                        project.as_str(),
                        repo.to_str().unwrap(),
                        now.to_string().as_str(),
                    ],
                )?;
                Ok(project)
            })
            .unwrap();
        let body = EventBody::TaskCreated(TaskCreatedPayload {
            objective: "x".to_owned(),
            state: TaskState::Queued,
            issue_url: None,
            branch: branch.map(str::to_string),
            worktree_path: worktree.map(|w| w.to_str().unwrap().to_string()),
            adapter_id: None,
            auto_resume_policy: AutoResumePolicy {
                on_quota_reset: false,
                on_rate_limit: false,
            },
        });
        let envelope = EventEnvelope::new_live(
            store.authority().clone(),
            Some(project),
            Some(task.clone()),
            None,
            Actor {
                kind: ActorKind::User,
                id: None,
            },
            &body,
            Redaction {
                policy_version: 1,
                applied_rules: vec![],
            },
            now,
            now,
        );
        store
            .transact(|tx| tx.append(NewEvent { envelope }))
            .unwrap();
    }

    /// End to end through the store and a real P5-2 worktree: listed changes, a listed path's
    /// diff, an unlisted path refused, and `worktree_not_ready` for a task without a worktree,
    /// for a recorded path that is not the task's own plan, and after the folder is gone.
    #[test]
    fn summary_and_diff_of_a_real_task_worktree() {
        // Canonical (the Windows runner's TEMP is an 8.3 short name; the worktree root must be).
        let dir = WorkspaceScope::new(&[temp_dir("e2e")]).unwrap().roots()[0].clone();
        let state = ready_state(&dir);
        let ready = state.ready().unwrap();
        let repo = dir.join("repo 倉庫");
        std::fs::create_dir_all(&repo).unwrap();
        git_ok(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "1\n").unwrap();
        git_ok(&repo, &["add", "-A"]);
        git_ok(&repo, &["commit", "-q", "--no-verify", "-m", "init"]);
        let dirs = host_path_dirs();
        let summary = |task: &TaskId| block_on(changes_summary_in(&state, task.as_str(), &dirs));

        let no_worktree = TaskId::generate();
        record_task(&ready.store, &repo, &no_worktree, None, None);
        assert_eq!(
            summary(&no_worktree).unwrap_err().code,
            "worktree_not_ready"
        );

        let task = TaskId::generate();
        let plan = block_on(async {
            let git = Git::discover(None, &dirs, dir.join("hooks"), Arc::clone(&ready.redactor))
                .await
                .unwrap();
            let sources = WorkspaceScope::new(std::slice::from_ref(&repo)).unwrap();
            let mgr =
                WorktreeManager::new(git, sources, WorktreeManager::default_root(&repo)).unwrap();
            let plan = mgr.plan(repo.to_str().unwrap(), &task).await.unwrap();
            mgr.create(&plan).await.unwrap();
            plan
        });
        // Another task that records this task's worktree is not given it.
        let other = TaskId::generate();
        record_task(
            &ready.store,
            &repo,
            &other,
            Some(&plan.branch),
            Some(&plan.path),
        );
        assert_eq!(summary(&other).unwrap_err().code, "worktree_not_ready");

        record_task(
            &ready.store,
            &repo,
            &task,
            Some(&plan.branch),
            Some(&plan.path),
        );
        std::fs::write(plan.path.join("a.txt"), "1\n2\n").unwrap();
        std::fs::write(plan.path.join("new.txt"), "n\n").unwrap();
        // The source checkout is not the task's worktree: its files are never listed.
        std::fs::write(repo.join("main-only.txt"), "m\n").unwrap();
        let s = summary(&task).unwrap();
        let listed: Vec<&str> = s.changes.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(listed, ["a.txt", "new.txt"]);
        assert_eq!(s.changes.base_sha, None, "no checkpoint recorded");
        assert_eq!(s.status.untracked, 1);
        assert_eq!(s.status.upstream, UpstreamState::NoRemote);
        let diff = block_on(changes_file_diff_in(&state, task.as_str(), "a.txt", &dirs)).unwrap();
        assert!(diff.hunks_text.contains("+2"), "{diff:?}");
        for unlisted in ["../a.txt", "main-only.txt", "*"] {
            let err =
                block_on(changes_file_diff_in(&state, task.as_str(), unlisted, &dirs)).unwrap_err();
            assert_eq!(err.code, "path_not_changed", "{unlisted}");
        }

        // Same recorded path, different registered branch: store finalization must not revive
        // the old task scope, and the changes command must not auto-create or repair it.
        git_ok(
            &repo,
            &["worktree", "remove", "--force", plan.path.to_str().unwrap()],
        );
        git_ok(&repo, &["branch", "other"]);
        git_ok(
            &repo,
            &["worktree", "add", plan.path.to_str().unwrap(), "other"],
        );
        assert_eq!(summary(&task).unwrap_err().code, "worktree_not_ready");
        assert_eq!(
            git_ok(&plan.path, &["symbolic-ref", "--short", "HEAD"]),
            "other"
        );

        std::fs::remove_dir_all(&plan.path).unwrap();
        assert_eq!(summary(&task).unwrap_err().code, "worktree_not_ready");
        drop(ready);
        drop(state);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn same_path_compares_components() {
        assert!(same_path(Path::new("/a/b"), Path::new("/a/b/")));
        assert!(!same_path(Path::new("/a/b"), Path::new("/a/bc")));
        assert_eq!(
            same_path(Path::new("/a/B"), Path::new("/a/b")),
            cfg!(windows)
        );
    }
    /// P2-9a: a removed project's tasks have no repository to open (`AND removed_at IS NULL`).
    #[test]
    fn task_record_refuses_a_removed_project() {
        use agentdock_core::payload::task::AutoResumePolicy;
        use agentdock_core::payload::{EmptyPayload, ProjectRegisteredPayload, TaskCreatedPayload};
        use agentdock_core::AuthorityId;
        use agentdock_store::{NewEvent, OpenOptions};
        let dir = temp_dir("removed");
        let store = Store::open(OpenOptions {
            path: dir.join("events.db"),
            authority: AuthorityId::local(),
        })
        .unwrap();
        let (project, task) = (ProjectId::generate(), TaskId::generate());
        let append = |task: Option<&TaskId>, body: EventBody| {
            let now = Timestamp::now();
            let envelope = EventEnvelope::new_live(
                AuthorityId::local(),
                Some(project.clone()),
                task.cloned(),
                None,
                Actor {
                    kind: ActorKind::User,
                    id: None,
                },
                &body,
                Redaction {
                    policy_version: 1,
                    applied_rules: vec![],
                },
                now,
                now,
            );
            store
                .transact(|tx| tx.append(NewEvent { envelope }))
                .unwrap();
        };
        let repo = dir.join("repo").to_string_lossy().into_owned();
        append(
            None,
            EventBody::ProjectRegistered(ProjectRegisteredPayload {
                name: "p".into(),
                local_path: repo.clone(),
                remote_origin: None,
                environment_id: "local".into(),
                default_branch: None,
                policy_tier: None,
                tier_basis: None,
            }),
        );
        append(
            Some(&task),
            EventBody::TaskCreated(TaskCreatedPayload {
                objective: "x".to_owned(),
                state: TaskState::Queued,
                issue_url: None,
                branch: None,
                worktree_path: None,
                adapter_id: None,
                auto_resume_policy: AutoResumePolicy {
                    on_quota_reset: false,
                    on_rate_limit: false,
                },
            }),
        );
        assert_eq!(task_record(&store, &task).ok().unwrap().repo, repo);
        append(None, EventBody::ProjectRemoved(EmptyPayload {}));
        let err = task_record(&store, &task).err().unwrap();
        assert_eq!(err.code, "worktree_not_ready");
        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }
}
