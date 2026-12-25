//! PR-phase commands (P7-2b-3): push the task branch, show and create its pull request, and look
//! up an operation whose outcome is unknown. Each maps to one `PublishService` method; the push
//! and the PR creation go through `ApprovalService::execute_guarded` there, so nothing is sent
//! before the user approves the card. Their promise resolves after the decision, the effect and
//! one try to move the task on to `ci` (T34, P8-4).
//!
//! There is no `task_commit`: `task_done` commits and records the checkpoint before the checks. A
//! commit made in `pr` would only turn the next push into `untested_commit`.
//!
//! IPC-only values (CONVENTIONS §0 rule 10 (a)): the error codes and the views below, mirrored to
//! TS by `tests/fixtures/ipc/publish_view.json` (`src/ipc/publish.ts`). `message` is one fixed
//! text: wrapped errors can quote Git, the store or a path, so the data a user needs is in fields.

use std::path::PathBuf;
use std::sync::Arc;

use agentdock_core::payload::operation::ReconcileFinding;
use agentdock_core::{OperationId, Sha256Hex, TaskId};
use agentdock_integrations::git::write::WriteError;
use agentdock_integrations::git::GitError;
use agentdock_integrations::github::GhError;
use agentdock_orchestrator::tasks::hidden_in_path;
use agentdock_orchestrator::{
    GuardError, PrPreview, PrRequest, PublishError, PublishedPr, TaskError,
};
use serde::Serialize;

use super::checks::host_path_dirs;
use super::tasks::{task_error_code, task_id, task_services};
use super::IpcError;
use crate::state::{AppState, Ready};

/// Codes of the lookups before `PublishService` is reached.
pub const PUBLISH_SETUP_CODES: [&str; 5] = [
    "starting",
    "startup_failed",
    "task_not_found",
    "project_unavailable",
    "git_unavailable",
];

/// `$code` is an exhaustive `match`: a new variant fails to compile until it has a row, and every
/// row gives the tests a sample.
macro_rules! error_codes {
    ($code:ident, $samples:ident, $ty:ty, { $($pat:pat => $value:expr, $sample:expr;)+ }) => {
        pub(crate) fn $code(e: &$ty) -> &'static str {
            match e {
                $($pat => $value,)+
            }
        }

        #[cfg(test)]
        pub(crate) fn $samples() -> Vec<$ty> {
            vec![$($sample,)+]
        }
    };
}

error_codes!(publish_error_code, publish_error_samples, PublishError, {
    PublishError::WrongState(..) => "wrong_task_state",
        PublishError::WrongState("running".into(), "pr");
    PublishError::NotFound => "operation_not_found", PublishError::NotFound;
    PublishError::WorktreeNotReady => "worktree_not_ready", PublishError::WorktreeNotReady;
    PublishError::Dirty => "worktree_dirty", PublishError::Dirty;
    PublishError::UntestedCommit => "untested_commit", PublishError::UntestedCommit;
    PublishError::NoRemote => "no_remote", PublishError::NoRemote;
    PublishError::MirrorRemote => "mirror_remote", PublishError::MirrorRemote;
    PublishError::PushUrlDiffers => "push_url_differs", PublishError::PushUrlDiffers;
    PublishError::NoBase => "no_base", PublishError::NoBase;
    PublishError::SensitiveFilesInRange(_) => "sensitive_files_in_range",
        PublishError::SensitiveFilesInRange(vec![]);
    PublishError::UnsupportedRemote => "unsupported_remote", PublishError::UnsupportedRemote;
    PublishError::SecretInText => "secret_in_text", PublishError::SecretInText;
    PublishError::NotPushed => "not_pushed", PublishError::NotPushed;
    PublishError::PreviewChanged => "pr_preview_changed", PublishError::PreviewChanged;
    PublishError::OriginChanged => "origin_changed", PublishError::OriginChanged;
    PublishError::EarlierPrUnreadable => "earlier_pr_unreadable",
        PublishError::EarlierPrUnreadable;
    PublishError::EarlierPrElsewhere => "earlier_pr_elsewhere", PublishError::EarlierPrElsewhere;
    PublishError::BodyFile => "body_file_failed", PublishError::BodyFile;
    PublishError::NeedsReconcile => "needs_reconcile", PublishError::NeedsReconcile;
    PublishError::BaseLocked { .. } => "pr_base_locked",
        PublishError::BaseLocked { base: "main".into() };
    PublishError::InProgress => "operation_in_progress", PublishError::InProgress;
    PublishError::CommittedWithoutCheckpoint { .. } => "committed_without_checkpoint",
        PublishError::CommittedWithoutCheckpoint {
            committed: agentdock_integrations::git::write::Committed {
                head_sha: "a".repeat(40),
                branch: "agentdock/task".into(),
            },
            reason: SECRET.into(),
        };
    PublishError::AlreadyDone { .. } => "already_pushed",
        PublishError::AlreadyDone { remote_sha: "b".repeat(40) };
    PublishError::NotReconcilable => "not_reconcilable", PublishError::NotReconcilable;
    PublishError::Write(e) => write_error_code(e), PublishError::Write(WriteError::Rejected);
    PublishError::Gh(e) => gh_error_code(e), PublishError::Gh(GhError::Failed);
    PublishError::Guard(e) => guard_error_code(e), PublishError::Guard(GuardError::Denied);
    PublishError::Store(_) => "internal",
        PublishError::Store(agentdock_store::Error::Corrupt { backup: SECRET.into() });
});

error_codes!(write_error_code, write_error_samples, WriteError, {
    WriteError::NothingToCommit => "nothing_to_commit", WriteError::NothingToCommit;
    WriteError::SensitiveFiles(_) => "sensitive_files", WriteError::SensitiveFiles(vec![]);
    WriteError::BadMessage => "bad_message", WriteError::BadMessage;
    WriteError::NotTaskBranch(_) => "not_task_branch",
        WriteError::NotTaskBranch("main".into());
    WriteError::BadArgument => "bad_git_argument", WriteError::BadArgument;
    WriteError::Rejected => "push_rejected", WriteError::Rejected;
    WriteError::Unconfirmed(_) => "push_unconfirmed", WriteError::Unconfirmed(SECRET.into());
    WriteError::IdentityMissing => "commit_identity_missing", WriteError::IdentityMissing;
    WriteError::Git(e) => git_error_code(e), WriteError::Git(GitError::NotFound);
});

error_codes!(git_error_code, git_error_samples, GitError, {
    GitError::NotFound => "git_unavailable", GitError::NotFound;
    GitError::TooOld { .. } => "git_unavailable", GitError::TooOld { found: "2.1".into() };
    GitError::Timeout(_) => "git_timeout",
        GitError::Timeout(std::time::Duration::from_secs(1));
    GitError::OutputTooLarge => "git_failed", GitError::OutputTooLarge;
    GitError::Failed { .. } => "git_failed",
        GitError::Failed { status: 128, stderr: SECRET.into() };
    GitError::BadArgument => "bad_git_argument", GitError::BadArgument;
    GitError::UnsupportedSubcommand(_) => "git_failed",
        GitError::UnsupportedSubcommand(SECRET.into());
    GitError::UntrustedRepoConfig(_) => "untrusted_repo_config",
        GitError::UntrustedRepoConfig(vec![]);
    GitError::ConfigChangedDuringRun(_) => "untrusted_repo_config",
        GitError::ConfigChangedDuringRun(vec![]);
    GitError::UnsafeRepoLayout(_) => "unsafe_repo_layout", GitError::UnsafeRepoLayout("x");
    GitError::SubmoduleLimit => "submodule_limit", GitError::SubmoduleLimit;
    GitError::Io(_) => "git_failed", GitError::Io(std::io::ErrorKind::Other);
});

error_codes!(gh_error_code, gh_error_samples, GhError, {
    GhError::NotFound => "gh_not_found", GhError::NotFound;
    GhError::Failed => "gh_failed", GhError::Failed;
    GhError::Timeout => "gh_timeout", GhError::Timeout;
    GhError::BadResponse => "gh_bad_response", GhError::BadResponse;
    GhError::Incomplete => "gh_incomplete", GhError::Incomplete;
    GhError::HeadChanged => "gh_head_changed", GhError::HeadChanged;
    GhError::RepoMoved => "repo_moved", GhError::RepoMoved;
    GhError::BadArgument => "bad_pr_text", GhError::BadArgument;
});

error_codes!(guard_error_code, guard_error_samples, GuardError, {
    GuardError::Denied => "approval_denied", GuardError::Denied;
    GuardError::DeniedByPolicy => "denied_by_policy", GuardError::DeniedByPolicy;
    GuardError::Expired => "approval_expired", GuardError::Expired;
    GuardError::Cancelled => "approval_cancelled", GuardError::Cancelled;
    GuardError::Rejected(_) => "guard_rejected", GuardError::Rejected(SECRET.into());
    GuardError::OutcomeUnknown => "outcome_unknown", GuardError::OutcomeUnknown;
    // Only when an effect gave no reason of its own (`NotApplied`); none does today.
    GuardError::Failed(_) => "operation_failed", GuardError::Failed(SECRET.into());
    GuardError::NotRecorded(_) => "result_not_recorded", GuardError::NotRecorded(SECRET.into());
    GuardError::Uninterruptible => "uninterruptible", GuardError::Uninterruptible;
});

/// What wrapped errors may quote; no answer may contain it.
#[cfg(test)]
const SECRET: &str =
    "https://user:ghp_000000000000000000000000000000000000@github.com/o/r C:\\Users\\someone";

/// At most this many files of a refusal are listed (`files_omitted` counts the rest), each path
/// cut to [`PATH_CHARS`].
const FILES_SHOWN: usize = 50;
const PATH_CHARS: usize = 300;

/// A path relative to the repository. `commit`: the commit that brings it into the push.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PublishFile {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

/// A file or branch name is an agent's text: a control character could forge a line of a list, a
/// bidirectional one could make `.env` read as another name.
fn readable(name: &str) -> String {
    let shown = |c| if hidden_in_path(c) { '\u{FFFD}' } else { c };
    name.chars().take(PATH_CHARS).map(shown).collect()
}

impl PublishFile {
    fn new(path: &str, commit: Option<&str>) -> Self {
        Self {
            path: readable(path),
            commit: commit.map(str::to_owned),
        }
    }
}

/// The data of an error, each field only with the codes named.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PublishErrorData {
    /// `wrong_task_state`: the state the task is in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_state: Option<String>,
    /// `sensitive_files_in_range` (with `commit`) and `sensitive_files`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<PublishFile>>,
    /// How many more files there are; absent when `files` is complete.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files_omitted: Option<usize>,
    /// `not_task_branch` and `committed_without_checkpoint`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// `pr_base_locked`: the target branch of the earlier attempt, the only one possible now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// `committed_without_checkpoint` (the new commit) and `already_pushed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
}

/// [`IpcError`] plus `data`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PublishIpcError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Box<PublishErrorData>>,
}

impl From<IpcError> for PublishIpcError {
    fn from(e: IpcError) -> Self {
        Self {
            code: e.code,
            message: e.message,
            data: None,
        }
    }
}

fn files(all: impl ExactSizeIterator<Item = PublishFile>) -> PublishErrorData {
    let omitted = all.len().saturating_sub(FILES_SHOWN);
    PublishErrorData {
        files: Some(all.take(FILES_SHOWN).collect()),
        files_omitted: (omitted > 0).then_some(omitted),
        ..PublishErrorData::default()
    }
}

fn error_data(e: &PublishError) -> Option<PublishErrorData> {
    let data = match e {
        PublishError::WrongState(state, _) => PublishErrorData {
            task_state: Some(state.clone()),
            ..PublishErrorData::default()
        },
        PublishError::SensitiveFilesInRange(found) => files(
            found
                .iter()
                .map(|f| PublishFile::new(&f.path, Some(&f.commit))),
        ),
        PublishError::Write(WriteError::SensitiveFiles(found)) => {
            files(found.iter().map(|path| PublishFile::new(path, None)))
        }
        PublishError::Write(WriteError::NotTaskBranch(branch)) => PublishErrorData {
            branch: Some(readable(branch)),
            ..PublishErrorData::default()
        },
        PublishError::CommittedWithoutCheckpoint { committed, .. } => PublishErrorData {
            branch: Some(readable(&committed.branch)),
            sha: Some(committed.head_sha.clone()),
            ..PublishErrorData::default()
        },
        PublishError::BaseLocked { base } => PublishErrorData {
            base: Some(readable(base)),
            ..PublishErrorData::default()
        },
        PublishError::AlreadyDone { remote_sha } => PublishErrorData {
            sha: Some(remote_sha.clone()),
            ..PublishErrorData::default()
        },
        _ => return None,
    };
    Some(data)
}

fn publish_error(e: &PublishError) -> PublishIpcError {
    PublishIpcError {
        code: publish_error_code(e).to_owned(),
        message: "the publish operation did not complete".to_owned(),
        data: error_data(e).map(Box::new),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PushView {
    /// The commit the remote branch has.
    pub remote_sha: String,
    /// This commit had been pushed before: nothing was sent and no approval was asked.
    pub already_pushed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReconcileView {
    pub finding: ReconcileFinding,
    /// What was found, in English, as the event log has it: a sha, a PR URL, a repository name or
    /// a fixed text. For `undeterminable` the user decides by it (Rule 7).
    pub evidence: String,
}

/// What the user wrote; `base: None` is the repository's default branch.
#[derive(Debug)]
pub(crate) struct PrText {
    pub title: String,
    pub body: String,
    pub base: Option<String>,
    pub draft: bool,
}

impl From<PrText> for PrRequest {
    fn from(t: PrText) -> Self {
        PrRequest {
            title: t.title,
            body: t.body,
            base: t.base,
            draft: t.draft,
        }
    }
}

/// T34 when the publish step that just succeeded was the last thing missing; otherwise
/// `task_pr_status` tells what is. The step itself is done and must not be reported as failed, so
/// an error is only logged, by its code: wrapped errors can quote a path or a URL.
async fn enter_ci_if_published(ready: &Ready, task: &TaskId) {
    match ready.tasks.publish_gate(task).await {
        // `Transition`: not in `pr` (any more), or something changed while GitHub was read.
        Ok(_) | Err(TaskError::Transition(_)) => {}
        Err(e) => eprintln!(
            "agentdock: the check after a publish step failed ({})",
            task_error_code(&e)
        ),
    }
}

/// Pushes the task branch to `origin` after the user approves it (task in `pr`).
#[tauri::command]
pub async fn task_push(
    state: tauri::State<'_, AppState>,
    task_id: String,
) -> Result<PushView, PublishIpcError> {
    task_push_in(&state, &task_id, &host_path_dirs()).await
}

pub(crate) async fn task_push_in(
    state: &AppState,
    raw_task_id: &str,
    path_dirs: &[PathBuf],
) -> Result<PushView, PublishIpcError> {
    let ready = state.ready()?;
    let task = task_id(raw_task_id)?;
    let services = task_services(&ready, &task, path_dirs).await?;
    let view = match services.publish.push(&task).await {
        Ok(remote_sha) => PushView {
            remote_sha,
            already_pushed: false,
        },
        Err(PublishError::AlreadyDone { remote_sha }) => PushView {
            remote_sha,
            already_pushed: true,
        },
        Err(e) => return Err(publish_error(&e)),
    };
    enter_ci_if_published(&ready, &task).await;
    Ok(view)
}

/// Read-only: exactly what `task_create_pr` would send for the same arguments. The approval card
/// cannot show the body, so the UI shows this first and passes `digest` back.
#[tauri::command]
pub async fn task_pr_preview(
    state: tauri::State<'_, AppState>,
    task_id: String,
    title: String,
    body: String,
    base: Option<String>,
    draft: bool,
) -> Result<PrPreview, PublishIpcError> {
    let text = PrText {
        title,
        body,
        base,
        draft,
    };
    task_pr_preview_in(&state, &task_id, text, &host_path_dirs()).await
}

pub(crate) async fn task_pr_preview_in(
    state: &AppState,
    raw_task_id: &str,
    text: PrText,
    path_dirs: &[PathBuf],
) -> Result<PrPreview, PublishIpcError> {
    let ready = state.ready()?;
    let task = task_id(raw_task_id)?;
    let services = task_services(&ready, &task, path_dirs).await?;
    let preview = services.publish.preview_pr(&task, text.into()).await;
    preview.map_err(|e| publish_error(&e))
}

/// Creates the task's pull request after the user approves it, or returns the one that exists.
/// `shown_digest` is the `digest` of the preview the user was shown; anything else than that text
/// and target is `pr_preview_changed`, before an approval is asked.
#[tauri::command]
pub async fn task_create_pr(
    state: tauri::State<'_, AppState>,
    task_id: String,
    title: String,
    body: String,
    base: Option<String>,
    draft: bool,
    shown_digest: String,
) -> Result<PublishedPr, PublishIpcError> {
    let text = PrText {
        title,
        body,
        base,
        draft,
    };
    task_create_pr_in(&state, &task_id, text, &shown_digest, &host_path_dirs()).await
}

pub(crate) async fn task_create_pr_in(
    state: &AppState,
    raw_task_id: &str,
    text: PrText,
    shown_digest: &str,
    path_dirs: &[PathBuf],
) -> Result<PublishedPr, PublishIpcError> {
    let ready = state.ready()?;
    let task = task_id(raw_task_id)?;
    let shown =
        Sha256Hex::parse(shown_digest).map_err(|_| publish_error(&PublishError::PreviewChanged))?;
    let services = task_services(&ready, &task, path_dirs).await?;
    let created = services.publish.create_pr(&task, text.into(), &shown).await;
    let created = created.map_err(|e| publish_error(&e))?;
    enter_ci_if_published(&ready, &task).await;
    Ok(created)
}

/// Read-only lookup on the remote of one `outcome_unknown` operation of the task, and its
/// `operation.reconciled` event. Never pushes and never creates a pull request.
#[tauri::command]
pub async fn operation_reconcile(
    state: tauri::State<'_, AppState>,
    task_id: String,
    operation_id: String,
) -> Result<ReconcileView, PublishIpcError> {
    operation_reconcile_in(&state, &task_id, &operation_id, &host_path_dirs()).await
}

pub(crate) async fn operation_reconcile_in(
    state: &AppState,
    raw_task_id: &str,
    raw_operation_id: &str,
    path_dirs: &[PathBuf],
) -> Result<ReconcileView, PublishIpcError> {
    let ready = state.ready()?;
    let task = task_id(raw_task_id)?;
    let unknown = || publish_error(&PublishError::NotFound);
    let operation = OperationId::parse(raw_operation_id).map_err(|_| unknown())?;
    let services = task_services(&ready, &task, path_dirs).await?;
    // `PublishService` finds the task from the operation: another task's operation would be
    // probed with the services of this task's project.
    let (store, id) = (Arc::clone(&ready.store), task.clone());
    let operations = super::when_ready(state, move || {
        store.operations_of(&id).map_err(|_| IpcError {
            code: "internal".to_owned(),
            message: "the publish operation did not complete".to_owned(),
        })
    })
    .await?;
    if !operations.iter().any(|o| o.id == operation) {
        return Err(unknown());
    }
    let found = services.publish.reconcile(&operation).await;
    let found = found.map_err(|e| publish_error(&e))?;
    if found.finding == ReconcileFinding::Applied {
        enter_ci_if_published(&ready, &task).await;
    }
    Ok(ReconcileView {
        finding: found.finding,
        evidence: found.evidence,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::path::Path;
    use std::time::{Duration, Instant};

    use agentdock_core::payload::check::CheckFinishState;
    use agentdock_core::payload::project::ProjectRegisteredPayload;
    use agentdock_core::payload::task::{AutoResumePolicy, CheckpointWorktree};
    use agentdock_core::payload::{
        CheckFinishedPayload, CheckStartedPayload, EmptyPayload, TaskCheckpointRecordedPayload,
        TaskCreatedPayload, TaskStateChangedPayload,
    };
    use agentdock_core::{
        Actor, ActorKind, ApprovalReturnState, CheckId, CheckOrigin, CheckpointId, EventBody,
        EventEnvelope, GitSha, OperationKind, ProjectId, ReconcileStrategy, Redaction, TaskState,
        TaskTrigger, Timestamp,
    };
    use agentdock_integrations::git::write::{Committed, RangeFile};
    use agentdock_integrations::github::read::PrState;
    use agentdock_integrations::worktree::{WorktreeManager, WorktreePlan};
    use agentdock_orchestrator::{EffectOutcome, OperationRequest, UserDecision};
    use agentdock_store::NewEvent;
    use serde_json::{json, Value};
    use tauri::async_runtime::{block_on, spawn};

    use crate::bootstrap::PR_BODY_DIR;
    use crate::commands::tasks::{ensure_project, project_lookup};

    fn fixture() -> Value {
        serde_json::from_str(include_str!("../../tests/fixtures/ipc/publish_view.json")).unwrap()
    }

    /// One sample per variant of `PublishError` and of every error it wraps.
    fn samples() -> Vec<PublishError> {
        let mut all = publish_error_samples();
        all.extend(write_error_samples().into_iter().map(PublishError::Write));
        all.extend(
            git_error_samples()
                .into_iter()
                .map(|e| PublishError::Write(WriteError::Git(e))),
        );
        all.extend(gh_error_samples().into_iter().map(PublishError::Gh));
        all.extend(guard_error_samples().into_iter().map(PublishError::Guard));
        all
    }

    /// CONVENTIONS §0 rule 10 (a): the setup codes, then the code of every variant.
    #[test]
    fn publish_error_codes_match_fixture() {
        let mut codes: Vec<&str> = PUBLISH_SETUP_CODES.to_vec();
        for e in &samples() {
            let code = publish_error_code(e);
            if !codes.contains(&code) {
                codes.push(code);
            }
        }
        assert_eq!(fixture()["error_codes"], json!(codes));
        // Each `PublishError` variant has a code no other variant has.
        let own = publish_error_samples();
        let distinct: HashSet<&str> = own.iter().map(publish_error_code).collect();
        assert_eq!(distinct.len(), own.len());
        for code in codes {
            let snake = code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
            assert!(snake, "{code}");
        }
    }

    /// Wrapped errors quote Git, the store and paths: nothing of that leaves Rust.
    #[test]
    fn answers_never_quote_wrapped_errors() {
        for e in samples() {
            let text = serde_json::to_string(&publish_error(&e)).unwrap();
            for part in ["ghp_", "user:", "Users", "someone"] {
                assert!(!text.contains(part), "{e:?}: {text}");
            }
        }
    }

    #[test]
    fn views_and_errors_match_fixture() {
        let pr = |state, reused_existing| PublishedPr {
            number: 12,
            url: "https://github.com/o/r/pull/12".into(),
            state,
            reused_existing,
        };
        let digest = fixture()["views"]["preview"]["digest"].clone();
        let views = json!({
            "preview": PrPreview {
                repository: "o/r".into(),
                head: "agentdock/task-1".into(),
                base: "main".into(),
                title: "修正：fix the parser".into(),
                body: "Line one\n\n- 第二行\n".into(),
                draft: true,
                digest: Sha256Hex::parse(digest.as_str().unwrap()).unwrap(),
            },
            "pull_request": pr(Some(PrState::Draft), false),
            "pull_request_unread": pr(None, true),
            "push": PushView { remote_sha: "a".repeat(40), already_pushed: false },
            "reconcile": ReconcileView {
                finding: ReconcileFinding::Undeterminable,
                evidence: "only a closed or merged pull request was found: \
                           https://github.com/o/r/pull/7"
                    .into(),
            },
        });
        assert_eq!(views, fixture()["views"]);

        let found = |commit: &str, path: &str| RangeFile {
            commit: commit.repeat(40),
            path: path.into(),
        };
        let errors = json!({
            "plain": publish_error(&PublishError::UntestedCommit),
            "wrong_state": publish_error(&PublishError::WrongState("running".into(), "pr")),
            "sensitive_range": publish_error(&PublishError::SensitiveFilesInRange(vec![
                found("b", ".env"),
                found("c", "設定/key.pem"),
            ])),
            "committed": publish_error(&PublishError::CommittedWithoutCheckpoint {
                committed: Committed {
                    head_sha: "d".repeat(40),
                    branch: "agentdock/task-1".into(),
                },
                reason: SECRET.into(),
            }),
            "base_locked": publish_error(&PublishError::BaseLocked { base: "main".into() }),
        });
        assert_eq!(errors, fixture()["errors"]);

        let states = [
            PrState::Open,
            PrState::Draft,
            PrState::Closed,
            PrState::Merged,
        ];
        for s in states {
            // Exhaustive: a new state fails to compile until it is in the list above.
            match s {
                PrState::Open | PrState::Draft | PrState::Closed | PrState::Merged => {}
            }
        }
        assert_eq!(fixture()["pr_states"], json!(states));
    }

    #[test]
    fn listed_files_are_bounded_and_readable() {
        let many: Vec<String> = (0..FILES_SHOWN + 3).map(|i| format!("d/.env{i}")).collect();
        let e = publish_error(&PublishError::Write(WriteError::SensitiveFiles(many)));
        let data = e.data.unwrap();
        assert_eq!(data.files.as_ref().unwrap().len(), FILES_SHOWN);
        assert_eq!(data.files_omitted, Some(3));
        let odd = vec![format!("a\nb\u{202E}{}", "x".repeat(PATH_CHARS))];
        let e = publish_error(&PublishError::Write(WriteError::SensitiveFiles(odd)));
        let data = e.data.unwrap();
        let path = &data.files.as_ref().unwrap()[0].path;
        assert!(path.starts_with("a\u{FFFD}b\u{FFFD}x"), "{path}");
        assert_eq!(path.chars().count(), PATH_CHARS);
        assert_eq!(data.files_omitted, None);
        let odd = WriteError::NotTaskBranch("m\u{2066}ain".into());
        let data = publish_error(&PublishError::Write(odd)).data.unwrap();
        assert_eq!(data.branch.as_deref(), Some("m\u{FFFD}ain"));
        let odd = PublishError::BaseLocked {
            base: "m\u{200B}a\u{2066}in".into(),
        };
        let data = publish_error(&odd).data.unwrap();
        assert_eq!(data.base.as_deref(), Some("m\u{FFFD}a\u{FFFD}in"));
    }

    // ---- commands -------------------------------------------------------------------------------

    pub(crate) fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent dock 測試-publish-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub(crate) fn ready_state(dir: &Path) -> AppState {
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

    fn text() -> PrText {
        PrText {
            title: "修正：parser".into(),
            body: "Body with \"quotes\"\n第二行\n".into(),
            base: Some("main".into()),
            draft: false,
        }
    }

    /// The code of each command for the same task, no PATH: nothing can be started.
    fn codes(state: &AppState, task: &str) -> [String; 4] {
        let digest = "a".repeat(64);
        let operation = OperationId::generate();
        block_on(async {
            [
                task_push_in(state, task, &[]).await.unwrap_err().code,
                task_pr_preview_in(state, task, text(), &[])
                    .await
                    .unwrap_err()
                    .code,
                task_create_pr_in(state, task, text(), &digest, &[])
                    .await
                    .unwrap_err()
                    .code,
                operation_reconcile_in(state, task, operation.as_str(), &[])
                    .await
                    .unwrap_err()
                    .code,
            ]
        })
    }

    #[test]
    fn commands_need_ready_and_a_known_task() {
        assert_eq!(codes(&AppState::default(), "t"), ["starting"; 4]);
        let dir = temp_dir("ids");
        let state = ready_state(&dir);
        for task in ["bad", TaskId::generate().as_str()] {
            assert_eq!(codes(&state, task), ["task_not_found"; 4], "{task}");
        }
        drop(state);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `bootstrap` removes what a killed host left, and only that.
    #[test]
    fn startup_sweeps_body_files() {
        let dir = temp_dir("sweep");
        let bodies = dir.join("app data").join(PR_BODY_DIR);
        std::fs::create_dir_all(&bodies).unwrap();
        for name in ["pr-body-aB3xYz.md", "notes.md"] {
            std::fs::write(bodies.join(name), "x").unwrap();
        }
        // A second instance is refused before it could remove the first one's file.
        let first = ready_state(&dir);
        assert!(!bodies.join("pr-body-aB3xYz.md").exists());
        assert!(bodies.join("notes.md").exists());
        std::fs::write(bodies.join("pr-body-aB3xYz.md"), "in use").unwrap();
        let second = crate::bootstrap::bootstrap(crate::bootstrap::BootstrapInput {
            data_dir: dir.join("app data"),
            host_env: &[],
            home_dirs: vec![],
            now: Timestamp::now(),
        });
        assert!(second.is_err());
        assert!(bodies.join("pr-body-aB3xYz.md").exists());
        drop(first);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- a task in `pr` with a fake `gh` --------------------------------------------------------

    pub(crate) fn git_ok(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    /// P7-3's fake `gh` as `gh`, alone in a directory next to the built one (a hard link on Unix:
    /// a copy could still be open for writing when it is started).
    fn fake_gh_dir(tag: &str) -> PathBuf {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let status = std::process::Command::new(env!("CARGO"))
            .args(["build", "-q", "-p", "agentdock-integrations", "--bin"])
            .arg("agentdock-test-fake-gh")
            .current_dir(&root)
            .status()
            .unwrap();
        assert!(status.success());
        let target = match std::env::var_os("CARGO_TARGET_DIR") {
            Some(dir) => root.join(dir),
            None => root.join("target"),
        };
        let ext = std::env::consts::EXE_SUFFIX;
        let built = target
            .join("debug")
            .join(format!("agentdock-test-fake-gh{ext}"));
        let dir = target
            .join("debug")
            .join(format!("publish-gh-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join(format!("gh{ext}"));
        #[cfg(unix)]
        std::fs::hard_link(&built, &exe).unwrap();
        #[cfg(not(unix))]
        std::fs::copy(&built, &exe).unwrap();
        full_path(&dir)
    }

    async fn task_worktrees(ready: &Ready, project: &ProjectId) -> Arc<WorktreeManager> {
        let lookup = project_lookup(Arc::clone(&ready.store), Arc::clone(&ready.projects));
        Arc::clone(&lookup(project).unwrap().worktrees)
    }

    /// As a registered project's path is: no `..`, and not the short name (`RUNNER~1`) that
    /// `temp_dir` has on Windows runners.
    fn full_path(dir: &Path) -> PathBuf {
        let full = dir.canonicalize().unwrap();
        let text = full.to_str().unwrap();
        PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(text))
    }

    /// The commit of [`Fx::pushed`]; it names no commit.
    pub(crate) const PUSHED_SHA: &str = "0000000000000000000000000000000000000001";

    pub(crate) struct Fx {
        pub(crate) state: AppState,
        pub(crate) ready: Arc<Ready>,
        dir: PathBuf,
        repo: PathBuf,
        gh: PathBuf,
        pub(crate) project: ProjectId,
        pub(crate) task: TaskId,
        /// The fake `gh` first: the real one is never found.
        pub(crate) path_dirs: Vec<PathBuf>,
    }

    impl Drop for Fx {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.gh);
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Fx {
        /// A registered project whose services are built, and a task of it in `pr` with a worktree.
        pub(crate) fn new(tag: &str) -> Fx {
            Self::build(tag, true)
        }

        fn without_gh(tag: &str) -> Fx {
            Self::build(tag, false)
        }

        fn build(tag: &str, with_gh: bool) -> Fx {
            let dir = full_path(&temp_dir(tag));
            let repo = dir.join("repo");
            std::fs::create_dir_all(&repo).unwrap();
            git_ok(&repo, &["init", "-q", "-b", "main"]);
            std::fs::write(repo.join("a.txt"), "a").unwrap();
            git_ok(&repo, &["add", "a.txt"]);
            git_ok(&repo, &["commit", "-q", "-m", "init"]);
            // Text only: no test here runs a git network command.
            let url = "https://github.com/o/r.git";
            git_ok(&repo, &["remote", "add", "origin", url]);
            let gh_name = format!("gh{}", std::env::consts::EXE_SUFFIX);
            let mut path_dirs = host_path_dirs();
            let mut gh = dir.join("no gh");
            if with_gh {
                gh = fake_gh_dir(tag);
                assert!(gh.join(&gh_name).is_file());
                path_dirs.insert(0, gh.clone());
            } else {
                // Linux runners have both in /usr/bin: keep git, through a link of its own.
                #[cfg(unix)]
                {
                    let git = path_dirs.iter().map(|d| d.join("git"));
                    let git = git.into_iter().find(|p| p.is_file()).unwrap();
                    let bin = dir.join("bin");
                    std::fs::create_dir_all(&bin).unwrap();
                    std::os::unix::fs::symlink(git, bin.join("git")).unwrap();
                    path_dirs.push(bin);
                }
                path_dirs.retain(|d| !d.join(&gh_name).exists());
            }
            let state = ready_state(&dir);
            let ready = state.ready().unwrap();
            let fx = Fx {
                state,
                ready,
                dir,
                repo,
                gh,
                project: ProjectId::generate(),
                task: TaskId::generate(),
                path_dirs,
            };
            fx.append(
                None,
                ActorKind::User,
                EventBody::ProjectRegistered(ProjectRegisteredPayload {
                    name: "p".into(),
                    local_path: fx.repo.to_str().unwrap().into(),
                    remote_origin: None,
                    environment_id: "local".into(),
                    default_branch: None,
                    policy_tier: None,
                    tier_basis: None,
                }),
            );
            block_on(ensure_project(&fx.ready, &fx.project, &fx.path_dirs)).unwrap();
            fx.task_in_pr();
            fx
        }

        fn task_in_pr(&self) {
            let worktrees = block_on(task_worktrees(&self.ready, &self.project));
            let repo = self.repo.to_str().unwrap();
            let plan = block_on(worktrees.plan(repo, &self.task)).unwrap();
            block_on(worktrees.create(&plan)).unwrap();
            self.create_task(&self.task, Some(&plan));
            use TaskState::*;
            self.move_to(Queued, Preparing, TaskTrigger::Scheduled);
            self.move_to(Preparing, Running, TaskTrigger::SessionReady);
            // The base of the push range, then the commit the checks test.
            let head = git_ok(&plan.path, &["rev-parse", "HEAD"]);
            self.checkpoint(Running, &head);
            self.move_to(Running, Verifying, TaskTrigger::ImplementationDone);
            self.checkpoint(Verifying, &head);
            let check_id = CheckId::generate();
            self.append(
                Some(&self.task),
                ActorKind::Orchestrator,
                EventBody::CheckStarted(CheckStartedPayload {
                    check_id: check_id.clone(),
                    name: "unit".into(),
                    origin: CheckOrigin::Local,
                    command: Some(vec!["cargo".into(), "test".into()]),
                    cwd: Some(".".into()),
                    external_url: None,
                }),
            );
            self.append(
                Some(&self.task),
                ActorKind::Orchestrator,
                EventBody::CheckFinished(CheckFinishedPayload {
                    check_id,
                    state: CheckFinishState::Passed,
                    exit_code: Some(0),
                    duration_ms: Some(10),
                    artifact: None,
                }),
            );
            self.move_to(Verifying, Review, TaskTrigger::ChecksPassed);
            self.move_to(Review, Pr, TaskTrigger::ReviewPassed);
        }

        fn create_task(&self, task: &TaskId, plan: Option<&WorktreePlan>) {
            let created = TaskCreatedPayload {
                objective: "publish".into(),
                state: TaskState::Queued,
                issue_url: None,
                branch: plan.map(|p| p.branch.clone()),
                worktree_path: plan.map(|p| p.path.to_string_lossy().into_owned()),
                adapter_id: None,
                auto_resume_policy: AutoResumePolicy {
                    on_quota_reset: false,
                    on_rate_limit: false,
                },
            };
            self.append(Some(task), ActorKind::User, EventBody::TaskCreated(created));
        }

        fn move_to(&self, from: TaskState, to: TaskState, trigger: TaskTrigger) {
            let actor = match from {
                TaskState::Review => ActorKind::User,
                _ => ActorKind::Orchestrator,
            };
            let change = TaskStateChangedPayload {
                from,
                to,
                trigger,
                resume_phase: None,
                return_state: None,
                approval_id: None,
                interruption: None,
                failure: None,
                checkpoint_id: None,
                acceptance_ack: None,
            };
            self.append(Some(&self.task), actor, EventBody::TaskStateChanged(change));
        }

        fn branch(&self) -> String {
            let row = self.ready.store.task(&self.task).unwrap().unwrap();
            row.branch.unwrap()
        }

        fn checkpoint(&self, phase: TaskState, sha: &str) {
            let checkpoint = TaskCheckpointRecordedPayload {
                checkpoint_id: CheckpointId::generate(),
                phase,
                through_seq: self.head(),
                worktree: Some(CheckpointWorktree {
                    head_sha: GitSha::parse(sha).unwrap(),
                    branch: self.branch(),
                    dirty: false,
                    diff_sha256: None,
                }),
                open_operation_ids: vec![],
                pending_approval_ids: vec![],
            };
            self.append(
                Some(&self.task),
                ActorKind::Orchestrator,
                EventBody::TaskCheckpointRecorded(checkpoint),
            );
        }

        /// The events of an approved, successful `git_push` of this round; nothing is pushed.
        pub(crate) fn pushed(&self) {
            self.pushed_commit(PUSHED_SHA);
        }

        fn pushed_commit(&self, sha: &str) {
            self.checkpoint(TaskState::Pr, sha);
            let req = OperationRequest {
                task_id: self.task.clone(),
                kind: OperationKind::GitPush,
                target: json!({ "description": "push", "remote": "origin", "expected_sha": sha,
                    "ref": format!("refs/heads/{}", self.branch()) }),
                reconcile_strategy: ReconcileStrategy::RemoteRefCompare,
                return_state: Some(ApprovalReturnState::Pr),
                supersedes_operation_id: None,
            };
            let done = EffectOutcome::Succeeded {
                result: json!({ "remote_sha": sha }),
            };
            let approvals = Arc::clone(&self.ready.approvals);
            let push =
                spawn(async move { approvals.execute_guarded(req, move || async { done }).await });
            self.approve();
            block_on(push).unwrap().unwrap();
        }

        fn approve(&self) {
            self.approve_after(|| {});
        }

        /// Runs `first` while the card is open.
        fn approve_after(&self, first: impl FnOnce()) {
            let deadline = Instant::now() + Duration::from_secs(300);
            let approvals = &self.ready.approvals;
            let p = loop {
                if let Some(p) = block_on(approvals.pending(&self.task)).unwrap().pop() {
                    break p;
                }
                assert!(Instant::now() < deadline, "no approval was requested");
                std::thread::sleep(Duration::from_millis(20));
            };
            first();
            block_on(approvals.resolve_by_user(
                &self.task,
                &p.approval_id,
                UserDecision::Approve,
                &p.operation_fingerprint,
            ))
            .unwrap();
        }

        pub(crate) fn state_now(&self) -> TaskState {
            let row = self.ready.store.task(&self.task).unwrap();
            row.unwrap().state
        }

        /// Preview, `task_create_pr` with its digest, the user's approval, and the answer.
        pub(crate) fn create_pr(&self) -> Result<PublishedPr, PublishIpcError> {
            let (state, dirs) = (&self.state, &self.path_dirs);
            let task = self.task.as_str();
            let preview = block_on(task_pr_preview_in(state, task, text(), dirs)).unwrap();
            let digest = preview.digest.as_str();
            std::thread::scope(|s| {
                let created =
                    s.spawn(|| block_on(task_create_pr_in(state, task, text(), digest, dirs)));
                self.approve();
                created.join().unwrap()
            })
        }

        pub(crate) fn script(&self, rules: Value) {
            std::fs::write(
                self.gh.join("fake-gh.json"),
                json!({ "rules": rules }).to_string(),
            )
            .unwrap();
        }

        fn gh_calls(&self) -> Vec<Vec<String>> {
            std::fs::read_to_string(self.gh.join("fake-gh.log"))
                .unwrap_or_default()
                .lines()
                .map(|l| {
                    let v: Value = serde_json::from_str(l).unwrap();
                    serde_json::from_value(v["argv"].clone()).unwrap()
                })
                .collect()
        }

        fn head(&self) -> u64 {
            let store = &self.ready.store;
            store.head_seq(store.authority()).unwrap()
        }

        fn append(&self, task: Option<&TaskId>, actor: ActorKind, body: EventBody) {
            let store = &self.ready.store;
            let now = Timestamp::now();
            let envelope = EventEnvelope::new_live(
                store.authority().clone(),
                Some(self.project.clone()),
                task.cloned(),
                None,
                Actor {
                    kind: actor,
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
    }

    /// PR 12 with head `sha`, as `gh api` reads it. Before [`repo_rule`], which matches its path.
    pub(crate) fn pull_rule(sha: &str, draft: bool) -> Value {
        let pr = json!({ "number": 12, "html_url": "https://github.com/o/r/pull/12",
            "state": "open", "draft": draft, "merged_at": null,
            "head": { "ref": "task", "sha": sha, "repo": { "full_name": "o/r" } },
            "base": { "ref": "main" }, "user": { "login": "someone" } });
        json!({ "argv_prefix": ["api"], "contains": "repos/o/r/pulls/12",
                "stdout": pr.to_string() })
    }

    /// The one CI check of PR 12, in `bucket`.
    pub(crate) fn checks_rule(bucket: &str) -> Value {
        let rows = json!([{ "workflow": "CI", "name": "build", "bucket": bucket,
            "link": "https://github.com/o/r/actions/runs/7" }]);
        json!({ "argv_prefix": ["pr", "checks", "12"], "stdout": rows.to_string() })
    }

    pub(crate) fn create_rule() -> Value {
        json!({ "argv_prefix": ["pr", "create"], "stdout": "https://github.com/o/r/pull/12",
                "copy_body_file": "sent-body.md" })
    }

    pub(crate) fn repo_rule() -> Value {
        json!({ "argv_prefix": ["api"], "contains": "repos/o/r",
                "stdout": json!({ "full_name": "o/r", "default_branch": "main" }).to_string() })
    }

    pub(crate) fn no_pr_rule() -> Value {
        json!({ "argv_prefix": ["api"], "contains": "/pulls?state=all&head=o:", "stdout": "[]" })
    }

    /// Preview → approval → `gh pr create`: what was shown is what is sent, through a body file in
    /// the app data directory, and nothing is sent without the digest or without the approval.
    #[test]
    fn create_pr_sends_what_the_preview_showed() {
        let fx = Fx::new("create");
        fx.script(json!([no_pr_rule(), create_rule(), repo_rule()]));
        let task = fx.task.as_str().to_owned();
        let not_pushed = task_pr_preview_in(&fx.state, &task, text(), &fx.path_dirs);
        assert_eq!(block_on(not_pushed).unwrap_err().code, "not_pushed");
        fx.pushed();
        let before = fx.head();
        let preview = task_pr_preview_in(&fx.state, &task, text(), &fx.path_dirs);
        let preview = block_on(preview).unwrap();
        let shown = (preview.title.as_str(), preview.body.as_str());
        assert_eq!(shown, (text().title.as_str(), text().body.as_str()));
        assert_eq!(
            (preview.repository.as_str(), &preview.head),
            ("o/r", &fx.branch())
        );

        let mut other = text();
        other.body.push_str("one more line");
        for (sent, digest) in [
            (other, preview.digest.as_str().to_owned()),
            (text(), "a".repeat(64)),
            (text(), String::new()),
        ] {
            let r = task_create_pr_in(&fx.state, &task, sent, &digest, &fx.path_dirs);
            assert_eq!(block_on(r).unwrap_err().code, "pr_preview_changed");
        }
        assert_eq!(fx.head(), before, "nothing recorded, no card");

        let pr = std::thread::scope(|s| {
            let created = s.spawn(|| {
                let digest = preview.digest.as_str();
                let r = task_create_pr_in(&fx.state, &task, text(), digest, &fx.path_dirs);
                block_on(r)
            });
            fx.approve();
            created.join().unwrap().unwrap()
        });
        assert_eq!((pr.number, pr.state), (12, Some(PrState::Open)));
        let calls = fx.gh_calls();
        let sent = calls.iter().filter(|a| a[0] == "pr").collect::<Vec<_>>();
        assert_eq!(sent.len(), 1);
        assert!(sent[0].contains(&preview.title));
        let file = sent[0].iter().position(|a| a == "--body-file").unwrap();
        let body_file = PathBuf::from(&sent[0][file + 1]);
        let bodies = fx.ready.data_dir.join(PR_BODY_DIR);
        assert_eq!(body_file.parent(), Some(bodies.as_path()));
        assert!(body_file.is_absolute() && !body_file.exists());
        let received = std::fs::read_to_string(fx.gh.join("sent-body.md")).unwrap();
        assert_eq!(received, preview.body);
    }

    #[test]
    fn create_pr_moves_the_task_to_ci() {
        let fx = Fx::new("gate-create");
        fx.pushed();
        fx.script(json!([
            pull_rule(PUSHED_SHA, false),
            no_pr_rule(),
            create_rule(),
            repo_rule(),
        ]));
        assert_eq!(fx.create_pr().unwrap().number, 12);
        assert_eq!(fx.state_now(), TaskState::Ci);
    }

    /// A later round finds the pull request there: the push alone is what was missing.
    #[test]
    fn a_push_moves_the_task_to_ci_when_its_pull_request_exists() {
        let fx = Fx::new("gate-push");
        let branch = format!("refs/heads/{}", fx.branch());
        let head = git_ok(&fx.repo, &["rev-parse", &branch]);
        fx.pushed_commit(&head);
        let rules = |draft| {
            json!([
                pull_rule(&head, draft),
                no_pr_rule(),
                create_rule(),
                repo_rule()
            ])
        };
        fx.script(rules(true));
        fx.create_pr().unwrap();
        assert_eq!(fx.state_now(), TaskState::Pr, "still a draft");
        fx.script(rules(false));
        let push = task_push_in(&fx.state, fx.task.as_str(), &fx.path_dirs);
        assert!(block_on(push).unwrap().already_pushed);
        assert_eq!(fx.state_now(), TaskState::Ci);
    }

    /// The pull request exists although the check after it cannot even start.
    #[test]
    fn gate_error_does_not_fail_create_pr() {
        let fx = Fx::new("gate-error");
        fx.pushed();
        let mut create = create_rule();
        create["wait_for_file"] = json!("go");
        fx.script(json!([no_pr_rule(), create, repo_rule()]));
        let created = std::thread::scope(|s| {
            let created = s.spawn(|| fx.create_pr());
            let deadline = Instant::now() + Duration::from_secs(300);
            while fx.gh_calls().iter().all(|a| a[0] != "pr") {
                assert!(Instant::now() < deadline, "gh pr create was not started");
                std::thread::sleep(Duration::from_millis(20));
            }
            let elsewhere = "https://example.invalid/o/r.git";
            git_ok(&fx.repo, &["remote", "set-url", "origin", elsewhere]);
            std::fs::write(fx.gh.join("go"), "").unwrap();
            created.join().unwrap()
        });
        assert_eq!(created.unwrap().number, 12);
        assert_eq!(fx.state_now(), TaskState::Pr);
        let gate = block_on(fx.ready.tasks.publish_gate(&fx.task));
        assert!(gate.is_err(), "{gate:?}");
    }

    /// Only what the task's state allows, and only the task's own operations.
    #[test]
    fn commands_refuse_other_states_and_other_tasks() {
        let fx = Fx::new("states");
        fx.pushed();
        fx.script(json!([
            no_pr_rule(),
            { "argv_prefix": ["pr", "create"], "stdout": "?" },
            repo_rule(),
        ]));
        let (state, dirs) = (&fx.state, &fx.path_dirs);
        let task = fx.task.as_str();
        let preview = block_on(task_pr_preview_in(state, task, text(), dirs)).unwrap();
        let digest = preview.digest.as_str();
        let into_develop = || PrText {
            base: Some("develop".into()),
            ..text()
        };
        let develop = block_on(task_pr_preview_in(state, task, into_develop(), dirs)).unwrap();
        let unknown = std::thread::scope(|s| {
            let created =
                s.spawn(|| block_on(task_create_pr_in(state, task, text(), digest, dirs)));
            fx.approve();
            created.join().unwrap().unwrap_err()
        });
        assert_eq!(unknown.code, "outcome_unknown");
        let again = task_create_pr_in(state, task, text(), digest, dirs);
        assert_eq!(block_on(again).unwrap_err().code, "needs_reconcile");
        let shown = develop.digest.as_str();
        let another_base = [
            block_on(task_pr_preview_in(state, task, into_develop(), dirs)).unwrap_err(),
            block_on(task_create_pr_in(state, task, into_develop(), shown, dirs)).unwrap_err(),
        ];
        for e in another_base {
            assert_eq!(e.code, "pr_base_locked");
            assert_eq!(e.data.unwrap().base.as_deref(), Some("main"));
        }

        let mut operations = fx.ready.store.operations_of(&fx.task).unwrap();
        operations.retain(|o| o.kind == OperationKind::PrCreate);
        let operation = operations.remove(0).id;
        let other = TaskId::generate();
        fx.create_task(&other, None);
        let (events, calls) = (fx.head(), fx.gh_calls().len());
        for (task, operation) in [
            (other.as_str(), operation.as_str()),
            (task, OperationId::generate().as_str()),
            (task, "bad"),
        ] {
            let r = operation_reconcile_in(state, task, operation, dirs);
            assert_eq!(block_on(r).unwrap_err().code, "operation_not_found");
        }
        let refused = [
            block_on(task_push_in(state, other.as_str(), dirs)).unwrap_err(),
            block_on(task_pr_preview_in(state, other.as_str(), text(), dirs)).unwrap_err(),
            block_on(task_create_pr_in(
                state,
                other.as_str(),
                text(),
                digest,
                dirs,
            ))
            .unwrap_err(),
        ];
        for e in refused {
            assert_eq!(e.code, "wrong_task_state");
            assert_eq!(e.data.unwrap().task_state.as_deref(), Some("queued"));
        }
        assert_eq!((fx.head(), fx.gh_calls().len()), (events, calls));

        let found = json!([{ "number": 12, "html_url": "https://github.com/o/r/pull/12",
            "state": "open", "draft": false, "merged_at": null,
            "head": { "ref": fx.branch(), "sha": PUSHED_SHA, "repo": { "full_name": "o/r" } },
            "base": { "ref": "main" }, "user": { "login": "someone" } }]);
        let mut lookup = no_pr_rule();
        lookup["stdout"] = json!(found.to_string());
        fx.script(json!([lookup, pull_rule(PUSHED_SHA, false), repo_rule()]));
        let r = block_on(operation_reconcile_in(
            state,
            task,
            operation.as_str(),
            dirs,
        ))
        .unwrap();
        assert_eq!(r.finding, ReconcileFinding::Applied);
        assert_eq!(r.evidence, "https://github.com/o/r/pull/12");
        assert_eq!(fx.state_now(), TaskState::Ci, "nothing else was missing");
        let r = block_on(operation_reconcile_in(
            state,
            task,
            operation.as_str(),
            dirs,
        ));
        assert_eq!(r.unwrap_err().code, "not_reconcilable");
    }

    /// Review #283: what goes wrong after the approval keeps its own code, so the hint fits the
    /// cause. Each case ends `failed{none}`: the next one is a new attempt with a new approval.
    #[test]
    fn failures_after_the_approval_keep_their_code() {
        let fx = Fx::new("late");
        fx.pushed();
        let (state, dirs) = (&fx.state, &fx.path_dirs);
        let task = fx.task.as_str();
        let create = |while_open: &dyn Fn()| {
            let preview = block_on(task_pr_preview_in(state, task, text(), dirs)).unwrap();
            let digest = preview.digest.as_str();
            std::thread::scope(|s| {
                let created =
                    s.spawn(|| block_on(task_create_pr_in(state, task, text(), digest, dirs)));
                fx.approve_after(while_open);
                created.join().unwrap().unwrap_err().code
            })
        };
        let mut refused = create_rule();
        refused["exit"] = json!(1);
        refused["stdout"] = json!("");
        let mut named_once = repo_rule();
        named_once["max_uses"] = json!(1);
        let mut moved = repo_rule();
        moved["stdout"] = json!(json!({ "full_name": "o/new" }).to_string());

        fx.script(json!([no_pr_rule(), refused, named_once, moved]));
        assert_eq!(create(&|| {}), "repo_moved");
        fx.script(json!([no_pr_rule(), refused, repo_rule()]));
        assert_eq!(create(&|| {}), "gh_failed");
        let origin = |url: &str| git_ok(&fx.repo, &["remote", "set-url", "origin", url]);
        let changed = create(&|| {
            origin("https://github.com/evil/r.git");
        });
        assert_eq!(changed, "origin_changed");
        origin("https://github.com/o/r.git");
        let bodies = fx.ready.data_dir.join(PR_BODY_DIR);
        let blocked = create(&|| {
            // Another request while the card is open.
            let digest = "a".repeat(64);
            let again = [
                block_on(task_push_in(state, task, dirs)).unwrap_err(),
                block_on(task_create_pr_in(state, task, text(), &digest, dirs)).unwrap_err(),
            ];
            assert_eq!(again.map(|e| e.code), ["operation_in_progress"; 2]);
            let _ = std::fs::remove_dir_all(&bodies);
            std::fs::write(&bodies, "in the way").unwrap();
        });
        assert_eq!(blocked, "body_file_failed");
        let calls = fx.gh_calls();
        assert_eq!(calls.iter().filter(|a| a[0] == "pr").count(), 1);
    }

    /// Review #283 round 2: a `deny` rule of `policy.json` answers without asking the user, and
    /// trying again cannot help: not the code of the user's own refusal.
    #[test]
    fn a_policy_denial_is_not_the_users() {
        let fx = Fx::new("policy");
        fx.pushed();
        fx.script(json!([no_pr_rule(), repo_rule()]));
        let deny = |class: &str| json!({ "id": format!("no-{class}"), "class": class, "decision": "deny" });
        let policy = json!({ "version": 1, "rules": [deny("git_push"), deny("pr_write")] });
        let file = fx.ready.data_dir.join(crate::bootstrap::POLICY_FILE_NAME);
        std::fs::write(file, policy.to_string()).unwrap();
        let (state, dirs) = (&fx.state, &fx.path_dirs);
        let task = fx.task.as_str();
        let pushed = block_on(task_push_in(state, task, dirs));
        assert_eq!(pushed.unwrap_err().code, "denied_by_policy");
        let preview = block_on(task_pr_preview_in(state, task, text(), dirs)).unwrap();
        let digest = preview.digest.as_str();
        let created = block_on(task_create_pr_in(state, task, text(), digest, dirs));
        assert_eq!(created.unwrap_err().code, "denied_by_policy");
        assert!(fx.gh_calls().iter().all(|a| a[0] != "pr"));
    }

    const PUSH_CHILD: &str = "AGENTDOCK_P72B3_PUSH_CHILD";

    /// Review #283: from `task_push` to the code, a push the remote refuses is `push_rejected`.
    /// git reads its global config from HOME of the whole process, so this runs in a process of its
    /// own, whose config sends `https://github.com/` to a local bare repository (the remote helper
    /// of `publish_push.rs` in agentdock-orchestrator). Nothing leaves the machine.
    #[test]
    fn push_the_remote_refuses_is_push_rejected() {
        if let Some(bare) = std::env::var_os(PUSH_CHILD) {
            return refused_push(Path::new(&bare));
        }
        let home = full_path(&temp_dir("push-home"));
        let bare = home.join("origin.git");
        let fwd = |p: &Path| p.to_string_lossy().replace('\\', "/");
        git_ok(&home, &["init", "-q", "--bare", &fwd(&bare)]);
        std::fs::write(
            home.join(".gitconfig"),
            "[url \"agentdocktest::\"]\n\tinsteadOf = https://github.com/\n",
        )
        .unwrap();
        let bin = home.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let helper = bin.join("git-remote-agentdocktest");
        std::fs::write(
            &helper,
            format!(
                "#!/bin/sh\ndir=\"{}\"\n\
                 unset GIT_COMMON_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_CEILING_DIRECTORIES\n\
                 export GIT_DIR=\"$dir\"\n\
                 while read -r line; do\n  case \"$line\" in\n\
                 \x20   capabilities) printf 'connect\\n\\n' ;;\n\
                 \x20   'connect git-upload-pack') printf '\\n'; exec git upload-pack \"$dir\" ;;\n\
                 \x20   'connect git-receive-pack') printf '\\n'; exec git receive-pack \"$dir\" ;;\n\
                 \x20   *) exit 1 ;;\n  esac\ndone\n",
                fwd(&bare)
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = std::env::var_os("PATH").unwrap_or_default();
        let dirs = std::iter::once(bin).chain(std::env::split_paths(&path));
        let name = "commands::publish::tests::push_the_remote_refuses_is_push_rejected";
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        for key in ["HOME", "USERPROFILE", "XDG_CONFIG_HOME"] {
            child.env(key, &home);
        }
        let out = child
            .args(["--exact", name, "--nocapture"])
            .env("PATH", std::env::join_paths(dirs).unwrap())
            .env_remove("GIT_CONFIG_GLOBAL")
            .env(PUSH_CHILD, &bare)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&home);
        let text = String::from_utf8_lossy(&out.stdout);
        let ran = out.status.success() && text.contains("1 passed");
        assert!(ran, "{text}\n{}", String::from_utf8_lossy(&out.stderr));
    }

    /// The child: another commit is on the remote branch when the approved push runs.
    fn refused_push(bare: &Path) {
        let fx = Fx::without_gh("push-rejected");
        let other = git_ok(&fx.repo, &["commit-tree", "HEAD^{tree}", "-m", "other"]);
        let there = format!("refs/heads/{}", fx.branch());
        let refspec = format!("{other}:{there}");
        git_ok(&fx.repo, &["push", "-q", bare.to_str().unwrap(), &refspec]);
        let refused = std::thread::scope(|s| {
            let push = task_push_in(&fx.state, fx.task.as_str(), &fx.path_dirs);
            let pushed = s.spawn(|| block_on(push));
            fx.approve();
            pushed.join().unwrap().unwrap_err()
        });
        assert_eq!(
            (refused.code.as_str(), refused.data),
            ("push_rejected", None)
        );
        assert_eq!(git_ok(bare, &["rev-parse", &there]), other, "never forced");
    }

    /// Without `gh` on PATH the other commands work and the pull request ones say why.
    #[test]
    fn missing_gh_has_its_own_code() {
        let fx = Fx::without_gh("no-gh");
        fx.pushed();
        let r = task_pr_preview_in(&fx.state, fx.task.as_str(), text(), &fx.path_dirs);
        assert_eq!(block_on(r).unwrap_err().code, "gh_not_found");
    }

    /// The services of a removed project stay cached, but no command uses them.
    #[test]
    fn removed_project_is_unavailable() {
        let fx = Fx::new("removed");
        let removed = EventBody::ProjectRemoved(EmptyPayload {});
        fx.append(None, ActorKind::User, removed);
        assert_eq!(
            codes(&fx.state, fx.task.as_str()),
            ["project_unavailable"; 4]
        );
    }
}
