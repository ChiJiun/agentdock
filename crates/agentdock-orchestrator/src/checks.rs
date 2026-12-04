//! Check service (P6-1b, issue #10): runs the user's configured checks in the task worktree and
//! is the only writer of `check.started` / `check.finished`.
//!
//! One [`CheckService::run`]:
//!
//! 1. The task is `verifying` and the check is configured for its project and this platform.
//!    `checks.json` is read from the app data directory on every run (never from a repository or
//!    worktree); an invalid file is refused as a whole.
//! 2. One check per task at a time, at most [`MAX_PARALLEL`] over all tasks.
//! 3. The task's worktree plan is derived again from the task id and
//!    [`WorktreeManager::task_scope`] probes it again (P5-3: never cached).
//! 4. `check.started` is committed, in a transaction that re-reads the task state, **before** the
//!    process is spawned (global invariant 2).
//! 5. [`run_check`] (P6-1a) runs it; the result comes only from the exit code and the runner's
//!    own observations.
//! 6. The log (header, stdout, stderr) passes the [`Redactor`] and is stored as an artifact.
//! 7. `check.finished` is written on every path after step 4: nothing between steps 4 and 7 can
//!    return early, and a failed artifact write ends the check as `errored`. Only a failure of
//!    the store write itself leaves the check `running`; crash recovery (P2-6) then ends it as
//!    `outcome_unknown` on the next start.
//!
//! Each run executes detached from the caller, so dropping the future of [`CheckService::run`]
//! does not stop a check half way (the check still gets its `check.finished`).
//!
//! There is no method that accepts a check result: results come only from [`run_check`], and the
//! store's projector refuses a result from any actor other than `orchestrator` / `integration`.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use agentdock_core::payload::check::CheckFinishState;
use agentdock_core::payload::common::ArtifactRef;
use agentdock_core::payload::{CheckFinishedPayload, CheckStartedPayload};
use agentdock_core::redact::{RedactionRule, Redactor, REDACTION_POLICY_VERSION};
use agentdock_core::{
    Actor, ActorKind, CheckId, CheckOrigin, EventBody, EventEnvelope, ProjectId, Redaction, TaskId,
    TaskState, Timestamp,
};
use agentdock_integrations::checks::{
    run_check, CheckConfigError, CheckContext, CheckDef, CheckFile, CheckRun, ErrorReason, RunState,
};
use agentdock_integrations::git::Git;
use agentdock_integrations::worktree::{WorktreeManager, WorktreeStatus};
use agentdock_store::{ArtifactStore, NewEvent, Store, TaskRow};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

/// The repository (a path inside an approved source root) of a project. The project →
/// repository mapping is owned by the app (P8-3); no event carries it yet.
pub type RepoLookup = Arc<dyn Fn(&ProjectId) -> Option<String> + Send + Sync>;

/// Checks running at the same time over all tasks.
pub const MAX_PARALLEL: usize = 2;
/// Characters of stdout / stderr kept in the log artifact (the last ones, see [`keep_tail`]).
/// Together with the header they stay below `MAX_TEXT_CHARS` (65,536), so the one
/// `Redactor::redact_text` call over the whole log does not cut it.
const STDOUT_LOG_CHARS: usize = 40_000;
const STDERR_LOG_CHARS: usize = 20_000;

#[derive(Debug, thiserror::Error)]
pub enum CheckServiceError {
    #[error("task is not in verifying")]
    WrongState,
    #[error("unknown check name")]
    UnknownCheck,
    #[error("a check is already running for this task")]
    Busy,
    #[error("worktree not ready: {0:?}")]
    WorktreeNotReady(WorktreeStatus),
    /// `checks.json` could not be loaded (nothing of it is used).
    #[error("checks.json: {0}")]
    Config(CheckConfigError),
    /// The run's task panicked or was cancelled by a runtime shutdown.
    #[error("check task failed: {0}")]
    Internal(String),
    #[error(transparent)]
    Store(#[from] agentdock_store::Error),
}

type Result<T> = std::result::Result<T, CheckServiceError>;
type Rules = BTreeSet<RedactionRule>;

/// Cheap to clone (one `Arc`).
#[derive(Clone)]
pub struct CheckService {
    inner: Arc<Inner>,
}

struct Inner {
    store: Arc<Store>,
    artifacts: Arc<ArtifactStore>,
    redactor: Arc<Redactor>,
    worktrees: Arc<WorktreeManager>,
    git: Git,
    /// `<app data>/checks.json`.
    checks_file: PathBuf,
    repo_of: RepoLookup,
    running: Mutex<HashSet<TaskId>>,
    slots: Arc<Semaphore>,
}

impl CheckService {
    /// `checks_file` must be in the app data directory, never in a repository or worktree.
    pub fn new(
        store: Arc<Store>,
        artifacts: Arc<ArtifactStore>,
        redactor: Arc<Redactor>,
        worktrees: Arc<WorktreeManager>,
        git: Git,
        checks_file: PathBuf,
        repo_of: RepoLookup,
    ) -> Self {
        CheckService {
            inner: Arc::new(Inner {
                store,
                artifacts,
                redactor,
                worktrees,
                git,
                checks_file,
                repo_of,
                running: Mutex::new(HashSet::new()),
                slots: Arc::new(Semaphore::new(MAX_PARALLEL)),
            }),
        }
    }

    /// Writes check.started, runs, writes check.finished. Returns the finished payload.
    /// Only orchestrator code and the user-facing "Run checks" command call this; there is
    /// no API that accepts a check result from the frontend or an agent.
    pub async fn run(
        &self,
        task_id: &TaskId,
        check_name: &str,
        cancel: CancellationToken,
    ) -> Result<CheckFinishedPayload> {
        let inner = Arc::clone(&self.inner);
        let (task, name) = (task_id.clone(), check_name.to_owned());
        let handle = tokio::runtime::Handle::try_current()
            .map_err(|e| CheckServiceError::Internal(e.to_string()))?;
        // Detached, so dropping this future does not stop a check half way. A blocking thread
        // drives it because the P5-1 `Git` futures inside are not `Send` (`tokio::spawn` would
        // need them to be); the future returned here stays `Send`.
        tokio::task::spawn_blocking(move || handle.block_on(inner.run_one(&task, &name, cancel)))
            .await
            .map_err(|e| CheckServiceError::Internal(e.to_string()))?
    }

    /// Runs every configured check of the task's project that runs on this platform, in order.
    /// Stops after a `cancelled` check, and after any other non-passed one if
    /// `stop_on_failure`. No runnable check → `Ok(vec![])` and nothing is written (BLOCKED,
    /// never a pass: `local_checks_passed` needs at least one started check).
    pub async fn run_all(
        &self,
        task_id: &TaskId,
        stop_on_failure: bool,
        cancel: CancellationToken,
    ) -> Result<Vec<CheckFinishedPayload>> {
        let (row, file) = self.inner.task_and_config(task_id).await?;
        let names: Vec<String> = file
            .runnable_for_project(row.project_id.as_str())
            .into_iter()
            .map(|d| d.name.clone())
            .collect();
        let mut out = Vec::with_capacity(names.len());
        for name in names {
            let done = self.run(task_id, &name, cancel.clone()).await?;
            let stop = done.state == CheckFinishState::Cancelled
                || (stop_on_failure && done.state != CheckFinishState::Passed);
            out.push(done);
            if stop {
                break;
            }
        }
        Ok(out)
    }
}

/// Removes the task from the running set when the run ends (also on early return or panic).
struct BusyGuard<'a> {
    set: &'a Mutex<HashSet<TaskId>>,
    task: TaskId,
}

fn lock(set: &Mutex<HashSet<TaskId>>) -> MutexGuard<'_, HashSet<TaskId>> {
    set.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<'a> BusyGuard<'a> {
    fn claim(set: &'a Mutex<HashSet<TaskId>>, task: &TaskId) -> Result<Self> {
        if !lock(set).insert(task.clone()) {
            return Err(CheckServiceError::Busy);
        }
        Ok(BusyGuard {
            set,
            task: task.clone(),
        })
    }
}

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        lock(self.set).remove(&self.task);
    }
}

fn unavailable(reason: &str) -> CheckServiceError {
    CheckServiceError::WorktreeNotReady(WorktreeStatus::RepositoryUnavailable {
        reason: reason.to_owned(),
    })
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| CheckServiceError::Internal(e.to_string()))
}

impl Inner {
    async fn run_one(
        &self,
        task: &TaskId,
        name: &str,
        cancel: CancellationToken,
    ) -> Result<CheckFinishedPayload> {
        // 1. State and configuration (nothing written on refusal).
        let (row, file) = self.task_and_config(task).await?;
        let def: CheckDef = file
            .runnable_for_project(row.project_id.as_str())
            .into_iter()
            .find(|d| d.name == name)
            .cloned()
            .ok_or(CheckServiceError::UnknownCheck)?;

        // 2. One check per task; at most MAX_PARALLEL overall. A cancel while waiting for a slot
        //    goes on without one: the runner sees the cancelled token and starts nothing.
        let _busy = BusyGuard::claim(&self.running, task)?;
        let _slot = tokio::select! {
            slot = Arc::clone(&self.slots).acquire_owned() => slot.ok(),
            () = cancel.cancelled() => None,
        };

        // 3. The worktree, probed again right now.
        let scope = self.ready_scope(&row).await?;
        let root = scope
            .roots()
            .first()
            .cloned()
            .ok_or(CheckServiceError::WorktreeNotReady(
                WorktreeStatus::Relocated,
            ))?;

        // 4. check.started, committed before anything is spawned.
        let check_id = CheckId::generate();
        let mut rules = Rules::new();
        let mut command = vec![self.clean(&def.program.to_string_lossy(), &mut rules)];
        command.extend(def.args.iter().map(|a| self.clean(a, &mut rules)));
        let started = EventBody::CheckStarted(CheckStartedPayload {
            check_id: check_id.clone(),
            name: def.name.clone(),
            origin: CheckOrigin::Local,
            command: Some(command),
            cwd: Some(def.cwd.clone().unwrap_or_else(|| ".".to_owned())),
            external_url: None,
        });
        if !self.append(&row, started, rules, true).await? {
            return Err(CheckServiceError::WrongState);
        }

        // From here on every path writes check.finished (no early return until step 7).
        // 5. Run.
        let run = run_check(
            &def,
            CheckContext {
                worktree_root: &root,
                scope: &scope,
                git: &self.git,
                cancel,
            },
        )
        .await;
        let mut state = finish_state(run.state);
        let exit_code = run.exit_code.map(i64::from);
        let duration_ms = u64::try_from(run.duration.as_millis()).unwrap_or(u64::MAX);

        // 6. Redacted log artifact; without it the result cannot be shown, so it is `errored`.
        let (artifact, rules) = match self.store_log(run).await {
            Some((artifact, rules)) => (Some(artifact), rules),
            None => {
                state = CheckFinishState::Errored;
                (None, Rules::new())
            }
        };

        // 7. check.finished.
        let payload = CheckFinishedPayload {
            check_id,
            state,
            exit_code,
            duration_ms: Some(duration_ms),
            artifact,
        };
        self.append(
            &row,
            EventBody::CheckFinished(payload.clone()),
            rules,
            false,
        )
        .await?;
        Ok(payload)
    }

    /// The task row (must be `verifying`) and `checks.json`.
    async fn task_and_config(&self, task: &TaskId) -> Result<(TaskRow, CheckFile)> {
        let store = Arc::clone(&self.store);
        let path = self.checks_file.clone();
        let task = task.clone();
        let (row, file) = blocking(move || (store.task(&task), CheckFile::load(&path))).await?;
        let row = row?
            .filter(|r| r.state == TaskState::Verifying)
            .ok_or(CheckServiceError::WrongState)?;
        let file = file.map_err(CheckServiceError::Config)?;
        Ok((row, file))
    }

    /// Derives the task's plan again (names come from the task id only) and probes it.
    async fn ready_scope(
        &self,
        row: &TaskRow,
    ) -> Result<agentdock_policy::path_scope::WorkspaceScope> {
        let repo = (self.repo_of)(&row.project_id)
            .ok_or_else(|| unavailable("the project's repository is not known"))?;
        let plan = self
            .worktrees
            .plan(&repo, &row.id)
            .await
            .map_err(|_| unavailable("the task's worktree plan could not be derived"))?;
        let branch_ok = row.branch.as_deref().is_none_or(|b| b == plan.branch);
        let path_ok = row
            .worktree_path
            .as_deref()
            .is_none_or(|p| Path::new(p) == plan.path);
        if !branch_ok || !path_ok {
            return Err(unavailable(
                "the task's recorded worktree is not the one derived for it",
            ));
        }
        self.worktrees
            .task_scope(&plan)
            .await
            .map_err(CheckServiceError::WorktreeNotReady)
    }

    fn clean(&self, text: &str, rules: &mut Rules) -> String {
        let red = self.redactor.redact_text(text);
        rules.extend(red.applied);
        red.value
    }

    /// One transaction with one event, actor `orchestrator`. With `only_if_verifying`, the task
    /// state is read in the same transaction and nothing is written (`Ok(false)`) unless it is
    /// still `verifying`.
    async fn append(
        &self,
        row: &TaskRow,
        body: EventBody,
        rules: Rules,
        only_if_verifying: bool,
    ) -> Result<bool> {
        let store = Arc::clone(&self.store);
        let (project, task) = (row.project_id.clone(), row.id.clone());
        let written = blocking(move || {
            store.transact(|tx| {
                if only_if_verifying {
                    let state: String = tx.sql().query_row(
                        "SELECT state FROM tasks WHERE task_id = ?1",
                        [task.as_str()],
                        |r| r.get(0),
                    )?;
                    if state != TaskState::Verifying.as_str() {
                        return Ok(false);
                    }
                }
                let now = Timestamp::now();
                let envelope = EventEnvelope::new_live(
                    store.authority().clone(),
                    Some(project),
                    Some(task),
                    None,
                    Actor {
                        kind: ActorKind::Orchestrator,
                        id: None,
                    },
                    &body,
                    Redaction {
                        policy_version: REDACTION_POLICY_VERSION,
                        applied_rules: rules.iter().map(|r| r.as_str().to_owned()).collect(),
                    },
                    now,
                    now,
                );
                tx.append(NewEvent { envelope })?;
                Ok(true)
            })
        })
        .await??;
        Ok(written)
    }

    /// Redacts the whole log and stores it as `<sha256>.log`. `None` on any failure.
    async fn store_log(&self, run: CheckRun) -> Option<(ArtifactRef, Rules)> {
        let redactor = Arc::clone(&self.redactor);
        let artifacts = Arc::clone(&self.artifacts);
        blocking(move || {
            let red = redactor.redact_text(&log_text(&run));
            let artifact = artifacts.put(red.value.as_bytes(), "log").ok()?;
            Some((artifact, red.applied))
        })
        .await
        .ok()
        .flatten()
    }
}

fn finish_state(state: RunState) -> CheckFinishState {
    match state {
        RunState::Passed => CheckFinishState::Passed,
        RunState::Failed => CheckFinishState::Failed,
        RunState::Errored => CheckFinishState::Errored,
        RunState::Cancelled => CheckFinishState::Cancelled,
    }
}

fn describe(error: &ErrorReason) -> String {
    match error {
        ErrorReason::Spawn(msg) => format!("spawn: {msg}"),
        ErrorReason::Timeout => "timeout".to_owned(),
        ErrorReason::KilledWithoutCode => "killed_without_code".to_owned(),
        ErrorReason::WorktreeChanged => "worktree_changed".to_owned(),
        ErrorReason::ScopeDenied => "scope_denied".to_owned(),
        ErrorReason::GitUnavailable => "git_unavailable".to_owned(),
    }
}

/// Header, then stdout and stderr in separate sections (their relative order is unknown). Not
/// redacted yet: the caller redacts the whole text at once.
fn log_text(run: &CheckRun) -> String {
    let stdout = String::from_utf8_lossy(&run.stdout);
    let (stdout, out_cut) = keep_tail(&stdout, STDOUT_LOG_CHARS);
    let (stderr, err_cut) = keep_tail(&run.stderr_tail, STDERR_LOG_CHARS);
    let or_dash = |v: Option<String>| v.unwrap_or_else(|| "-".to_owned());
    format!(
        "# head_before: {}\n# head_after: {}\n# exit_code: {}\n# error: {}\n\
         # stdout_truncated: {}\n# stderr_truncated: {}\n## stdout\n{stdout}\n## stderr\n{stderr}\n",
        or_dash(run.head_before.clone()),
        or_dash(run.head_after.clone()),
        or_dash(run.exit_code.map(|c| c.to_string())),
        or_dash(run.error.as_ref().map(describe)),
        run.stdout_truncated || out_cut,
        err_cut,
    )
}

/// Characters that can be part of a token the redactor looks for.
fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '+' | '/' | '=' | '~')
}

/// The first line of `text` that contains both `marker` and `PRIVATE KEY`: (start, end after
/// its newline).
fn key_line(text: &str, marker: &str) -> Option<(usize, usize)> {
    let mut from = 0;
    while let Some(found) = text.get(from..)?.find(marker) {
        let at = from + found;
        let start = text.get(..at)?.rfind('\n').map_or(0, |n| n + 1);
        let rest = text.get(at..)?;
        let end = rest.find('\n').map_or(text.len(), |n| at + n + 1);
        if text.get(start..end)?.contains("PRIVATE KEY") {
            return Some((start, end));
        }
        from = at + marker.len();
    }
    None
}

/// The last `max_chars` characters of `text`, cut so that redaction still sees whole secrets:
/// the kept part starts after the first newline (single-line secrets and header context stay
/// whole), or, without a newline, at the first character that cannot be part of a token; then a
/// private key block whose `BEGIN` line was cut off is dropped through its `END` line.
/// Returns whether anything was dropped.
fn keep_tail(text: &str, max_chars: usize) -> (&str, bool) {
    let total = text.chars().count();
    if total <= max_chars {
        return (text, false);
    }
    let start = text
        .char_indices()
        .nth(total - max_chars)
        .map_or(text.len(), |(i, _)| i);
    let mut kept = text.get(start..).unwrap_or_default();
    let skip = match kept.find('\n') {
        Some(n) => n + 1,
        None => kept.find(|c: char| !token_char(c)).unwrap_or(0),
    };
    kept = kept.get(skip..).unwrap_or_default();
    if let Some((end_start, end_end)) = key_line(kept, "-----END ") {
        let opened = key_line(kept, "-----BEGIN ").is_some_and(|(b, _)| b < end_start);
        if !opened {
            kept = kept.get(end_end..).unwrap_or_default();
        }
    }
    (kept, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_text_is_kept_whole() {
        assert_eq!(keep_tail("abc\ndef", 10), ("abc\ndef", false));
    }

    #[test]
    fn cut_starts_after_a_newline() {
        let text = format!("token=ghp_{}\nlast line", "0".repeat(36));
        let (kept, cut) = keep_tail(&text, 20);
        assert!(cut);
        assert_eq!(kept, "last line");
    }

    #[test]
    fn cut_without_newline_skips_the_partial_token() {
        let text = format!("x ghp_{} tail", "0".repeat(36));
        let (kept, cut) = keep_tail(&text, 20);
        assert!(cut);
        assert_eq!(kept, " tail");
    }

    #[test]
    fn orphan_private_key_end_is_dropped() {
        let text =
            "-----BEGIN RSA PRIVATE KEY-----\nAAAA\nBBBB\n-----END RSA PRIVATE KEY-----\nok\n";
        let (kept, cut) = keep_tail(text, 45);
        assert!(cut);
        assert_eq!(kept, "ok\n");
        let whole = "pre\n-----BEGIN RSA PRIVATE KEY-----\nAAAA\n-----END RSA PRIVATE KEY-----\n";
        let long = format!("{}\n{whole}", "y".repeat(50));
        let (kept, _) = keep_tail(&long, whole.chars().count() + 2);
        assert!(kept.contains("-----BEGIN RSA PRIVATE KEY-----"), "{kept}");
    }

    #[test]
    fn whole_log_redacted_once_stays_under_the_text_bound() {
        let run = CheckRun {
            state: RunState::Failed,
            exit_code: Some(1),
            duration: std::time::Duration::ZERO,
            error: None,
            head_before: Some("a".repeat(40)),
            head_after: Some("a".repeat(40)),
            stdout: format!("{}\nend ghp_{}\n", "x".repeat(200_000), "0".repeat(36)).into_bytes(),
            stdout_truncated: true,
            stderr_tail: "e\n".repeat(40_000),
        };
        let red = Redactor::new(&[], &[]).redact_text(&log_text(&run));
        assert!(!red.applied.contains(&RedactionRule::Truncated));
        assert!(red.value.contains("end [REDACTED:github_token]"));
        assert!(red
            .value
            .contains("# stdout_truncated: true\n# stderr_truncated: true"));
    }
}
