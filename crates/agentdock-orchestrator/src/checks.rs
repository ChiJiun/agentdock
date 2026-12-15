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
//!    process is spawned (global invariant 2). A run whose cancellation token is already
//!    cancelled writes nothing and ends with [`CheckServiceError::Cancelled`].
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
/// Characters of stdout / stderr kept in the log artifact, at most (the last ones, redacted; see
/// [`redact_tail`]). Together with the header the log stays below `MAX_TEXT_CHARS`.
const STDOUT_LOG_CHARS: usize = 40_000;
const STDERR_LOG_CHARS: usize = 20_000;
/// Characters redacted together with the kept part of a stream, in front of it, then dropped
/// (P2-7 asks for at least 256 characters of overlap when a stream is cut).
const REDACT_MARGIN: usize = 8_192;
/// [`redact_tail`] stops halving its window here.
const MIN_KEEP_CHARS: usize = 1_024;

#[derive(Debug, thiserror::Error)]
pub enum CheckServiceError {
    #[error("task is not in verifying")]
    WrongState,
    #[error("unknown check name")]
    UnknownCheck,
    #[error("a check is already running for this task")]
    Busy,
    /// The run was cancelled before `check.started` was written; nothing was written.
    #[error("the check run was cancelled before it started")]
    Cancelled,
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

    /// Tests only: replaces the global limit of parallel checks (0 = no slot is ever free).
    /// Has no effect once the service has been cloned.
    #[doc(hidden)]
    #[must_use]
    pub fn with_max_parallel(mut self, n: usize) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.slots = Arc::new(Semaphore::new(n));
        }
        self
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
        // Detached, so dropping this future does not stop a check half way. When the runtime
        // shuts down the task is dropped: the check process tree is killed and the check stays
        // `running` until crash recovery ends it as `outcome_unknown`.
        handle
            .spawn(async move { inner.run_one(&task, &name, cancel).await })
            .await
            .map_err(|e| CheckServiceError::Internal(e.to_string()))?
    }

    /// Loads `checks.json` the way a run does and refuses an invalid file (nothing is run or
    /// written). The task service calls it before it starts a background run.
    pub async fn validate_config(&self) -> Result<()> {
        let path = self.inner.checks_file.clone();
        blocking(move || CheckFile::load(&path))
            .await?
            .map(|_| ())
            .map_err(CheckServiceError::Config)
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
        //    goes on without one and then writes nothing (step 4).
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

        // 4. check.started, committed before anything is spawned. A run whose token was already
        //    cancelled (a phase exit, or a cancel while it waited for a slot) writes nothing, so
        //    a run of an earlier round never starts a check in a newer `verifying` round. The
        //    token is read inside the transaction that re-reads the task state; a phase exit
        //    cancels it before it changes that state.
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
        if !self.append(&row, started, rules, Some(&cancel)).await? {
            return Err(if cancel.is_cancelled() {
                CheckServiceError::Cancelled
            } else {
                CheckServiceError::WrongState
            });
        }

        // From here on every path writes check.finished (no early return until step 7).
        // 5. Run.
        let run = run_check(
            &def,
            CheckContext {
                worktree_root: &root,
                scope: &scope,
                git: &self.git,
                cancel: cancel.clone(),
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
        self.append(&row, EventBody::CheckFinished(payload.clone()), rules, None)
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
            .is_none_or(|p| same_recorded_path(p, &plan.path));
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

    /// One transaction with one event, actor `orchestrator`. With `only_if_live`, the task state
    /// is read in the same transaction and nothing is written (`Ok(false)`) unless it is still
    /// `verifying` and the token is not cancelled.
    async fn append(
        &self,
        row: &TaskRow,
        body: EventBody,
        rules: Rules,
        only_if_live: Option<&CancellationToken>,
    ) -> Result<bool> {
        let live = only_if_live.cloned();
        let store = Arc::clone(&self.store);
        let (project, task) = (row.project_id.clone(), row.id.clone());
        let written = blocking(move || {
            store.transact(|tx| {
                if let Some(token) = &live {
                    if token.is_cancelled() {
                        return Ok(false);
                    }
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
            let (log, rules) = redacted_log(&redactor, &run);
            let artifact = artifacts.put(log.as_bytes(), "log").ok()?;
            Some((artifact, rules))
        })
        .await
        .ok()
        .flatten()
    }
}

/// The worktree path recorded in `task.created` names the plan's path. On Windows paths are
/// case-insensitive and accept `/` as a separator (ADR-0002 WT-9), so both sides are compared
/// folded; elsewhere exactly. A mismatch refuses the run (fail closed).
fn same_recorded_path(recorded: &str, plan: &Path) -> bool {
    if cfg!(windows) {
        let fold = |s: &str| s.replace('/', "\\").to_lowercase();
        fold(recorded) == fold(&plan.to_string_lossy())
    } else {
        Path::new(recorded) == plan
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

/// The redacted log: a header, then stdout and stderr in separate sections (their relative order
/// is unknown). Each part is redacted on its own **before** it is shortened ([`redact_tail`]).
fn redacted_log(redactor: &Redactor, run: &CheckRun) -> (String, Rules) {
    let mut rules = Rules::new();
    let stdout = String::from_utf8_lossy(&run.stdout);
    let (stdout, out_cut) = redact_tail(redactor, &stdout, STDOUT_LOG_CHARS, &mut rules);
    let (stderr, err_cut) = redact_tail(redactor, &run.stderr_tail, STDERR_LOG_CHARS, &mut rules);
    let or_dash = |v: Option<String>| v.unwrap_or_else(|| "-".to_owned());
    let header = format!(
        "# head_before: {}\n# head_after: {}\n# exit_code: {}\n# error: {}\n\
         # stdout_truncated: {}\n# stderr_truncated: {}\n",
        or_dash(run.head_before.clone()),
        or_dash(run.head_after.clone()),
        or_dash(run.exit_code.map(|c| c.to_string())),
        or_dash(run.error.as_ref().map(describe)),
        run.stdout_truncated || out_cut,
        err_cut,
    );
    let header = redactor.redact_text(&header);
    rules.extend(header.applied);
    let log = format!("{}## stdout\n{stdout}\n## stderr\n{stderr}\n", header.value);
    (log, rules)
}

/// The end of `text`, redacted, at most `limit` characters. Returns whether anything was dropped.
///
/// P2-7 (`agentdock_core::redact` module docs): redaction is single-chunk, so a secret cut in
/// half is not recognized, and a caller that cuts must keep at least 256 characters of overlap.
/// So the text is never cut before it is redacted except at the start of a window that is
/// [`REDACT_MARGIN`] characters longer than what is kept: the window is redacted as a whole,
/// then the first [`REDACT_MARGIN`] characters of the redacted window (where a secret cut at the
/// window start would be, unrecognized) are dropped, and the rest is cut to `limit`. A cut after
/// redaction can only split a `[REDACTED:..]` marker, never a secret. Limit: a secret (or its
/// context, such as a header name) longer than [`REDACT_MARGIN`] characters that crosses the
/// window start can still be kept in part.
///
/// The redactor bounds its output to `MAX_TEXT_CHARS` and keeps the **head**; when redaction
/// grows the window past that bound, the window is halved until it fits, so the end of the
/// output (where failures are) is what remains.
fn redact_tail(redactor: &Redactor, text: &str, limit: usize, rules: &mut Rules) -> (String, bool) {
    let mut keep = limit;
    loop {
        let (out, cut, applied) = redact_window(redactor, text, keep);
        if !applied.contains(&RedactionRule::Truncated) || keep <= MIN_KEEP_CHARS {
            rules.extend(applied);
            return (out, cut);
        }
        keep /= 2;
    }
}

/// One attempt of [`redact_tail`] with `keep` characters.
fn redact_window(redactor: &Redactor, text: &str, keep: usize) -> (String, bool, Rules) {
    let total = text.chars().count();
    let window = keep + REDACT_MARGIN;
    let (src, from_middle) = if total <= window {
        (text, false)
    } else {
        let start = text
            .char_indices()
            .nth(total - window)
            .map_or(text.len(), |(i, _)| i);
        (text.get(start..).unwrap_or_default(), true)
    };
    let red = redactor.redact_text(src);
    let len = red.value.chars().count();
    let margin = if from_middle { REDACT_MARGIN } else { 0 };
    let skip = len - keep.min(len.saturating_sub(margin));
    let out: String = red.value.chars().skip(skip).collect();
    (out, from_middle || skip > 0, red.applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_with(stdout: String, stderr: String) -> CheckRun {
        CheckRun {
            state: RunState::Failed,
            exit_code: Some(1),
            duration: std::time::Duration::ZERO,
            error: None,
            head_before: Some("a".repeat(40)),
            head_after: Some("a".repeat(40)),
            stdout: stdout.into_bytes(),
            stdout_truncated: false,
            stderr_tail: stderr,
        }
    }

    /// `filler` repeated (and cut) to exactly `chars` characters (all fillers are ASCII).
    fn fill(filler: &str, chars: usize) -> String {
        filler.repeat(chars / filler.len() + 1)[..chars].to_owned()
    }

    /// One secret the redactor finds only with its context (`text`); `value` must never appear,
    /// not even in part (any 6 characters of it), whatever the cut point.
    struct Case {
        name: &'static str,
        text: &'static str,
        value: &'static str,
        filler: &'static str,
        redactor: Redactor,
    }

    fn cases() -> Vec<Case> {
        let plain = || Redactor::new(&[], &[]);
        vec![
            Case {
                name: "json header on one long line",
                text: r#""authorization":"Basic dXNlcjpzM2NyM3RQYXNzd29yZA==""#,
                value: "dXNlcjpzM2NyM3RQYXNzd29yZA==",
                filler: r#""k":"v","#,
                redactor: plain(),
            },
            Case {
                name: "bearer token on one long line",
                text: "Bearer abcdEFGH12345678ijklMNOPqrst",
                value: "abcdEFGH12345678ijklMNOPqrst",
                filler: ", ",
                redactor: plain(),
            },
            Case {
                name: "multi-line set-cookie header",
                text: "set-cookie: [\n  'sid=S3cr3tS3ss10nV4lu3; Path=/; HttpOnly'\n]\n",
                value: "S3cr3tS3ss10nV4lu3",
                filler: "log line\n",
                redactor: plain(),
            },
            Case {
                name: "carriage-return progress output",
                text: "\rAuthorization: Basic dXNlcjpwcm9ncmVzc1Bhc3M=\r",
                value: "dXNlcjpwcm9ncmVzc1Bhc3M=",
                filler: "\rprogress 42%",
                redactor: plain(),
            },
            Case {
                name: "known secret with spaces",
                text: " correct horse battery staple ",
                value: "correct horse battery staple",
                filler: " lorem",
                redactor: Redactor::new(&["correct horse battery staple".to_owned()], &[]),
            },
        ]
    }

    /// The first 6 characters of `value` found in `out`, if any.
    fn part_of(out: &str, value: &str) -> Option<String> {
        let chars: Vec<char> = value.chars().collect();
        chars
            .windows(6)
            .map(|w| w.iter().collect::<String>())
            .find(|part| out.contains(part.as_str()))
    }

    /// The stream is `<filler> text <filler>`, built so that the point `dist` characters before
    /// its end falls at every 3rd character of `text`: the cut points of a stream are at its
    /// limit and at its limit plus the redaction margin.
    /// Returns the first leak of this case (one line), if any.
    fn sweep(case: &Case, limit: usize, into_stderr: bool) -> Option<String> {
        // The secret is found when nothing is cut.
        let whole = case
            .redactor
            .redact_text(&format!("{0}{1}{0}", case.filler, case.text))
            .value;
        assert_eq!(
            part_of(&whole, case.value),
            None,
            "{}: not redacted at all",
            case.name
        );
        let len = case.text.chars().count();
        for dist in [limit, limit + REDACT_MARGIN] {
            for at in (1..len).step_by(3) {
                let post = fill(case.filler, dist - (len - at));
                let stream = format!("{}{}{post}", fill(case.filler, 70_000), case.text);
                let run = if into_stderr {
                    run_with(String::new(), stream)
                } else {
                    run_with(stream, String::new())
                };
                let (log, _) = redacted_log(&case.redactor, &run);
                if let Some(part) = part_of(&log, case.value) {
                    return Some(format!(
                        "{}: cut {dist} from the end at {at}: {part:?} is in the log",
                        case.name
                    ));
                }
            }
        }
        None
    }

    #[test]
    fn cut_secret_in_stdout_never_leaks() {
        let leaks: Vec<_> = cases()
            .iter()
            .filter_map(|c| sweep(c, STDOUT_LOG_CHARS, false))
            .collect();
        assert!(leaks.is_empty(), "{leaks:#?}");
    }

    #[test]
    fn cut_secret_in_stderr_never_leaks() {
        let leaks: Vec<_> = cases()
            .iter()
            .filter_map(|c| sweep(c, STDERR_LOG_CHARS, true))
            .collect();
        assert!(leaks.is_empty(), "{leaks:#?}");
    }

    #[test]
    fn shrinking_redaction_never_exposes_the_window_start() {
        // After the cut the stream is mostly a known secret that redaction shrinks to a short
        // marker: the redacted window is shorter than what is kept, and its start (where a
        // secret cut by the window start is, unrecognized) must still be dropped.
        let known = format!("known-{}", "Q".repeat(94));
        let redactor = Redactor::new(std::slice::from_ref(&known), &[]);
        let case = &cases()[1];
        let len = case.text.chars().count();
        let dist = STDOUT_LOG_CHARS + REDACT_MARGIN;
        for at in (1..len).step_by(3) {
            let post = fill(&format!("{known}\n"), dist - (len - at));
            let stream = format!("{}{}{post}", fill(case.filler, 70_000), case.text);
            let (log, _) = redacted_log(&redactor, &run_with(stream, String::new()));
            assert!(log.contains("[REDACTED:"), "the known secret is redacted");
            let part = part_of(&log, case.value);
            assert!(
                part.is_none(),
                "{} (cut at {at}): {part:?} leaked",
                case.name
            );
        }
    }

    #[test]
    fn tail_kept_when_redaction_grows_the_text() {
        // Every line grows from 9 to 30 characters: the redacted stream is far over the
        // redactor's own bound, which would keep its head and drop the end.
        let stream = format!("{}FINAL FAILURE LINE\n", "cookie:a\n".repeat(4_444));
        let (log, rules) =
            redacted_log(&Redactor::new(&[], &[]), &run_with(stream.clone(), stream));
        let stdout = log.split("## stderr").next().unwrap_or_default();
        assert!(stdout.contains("FINAL FAILURE LINE"), "stdout tail lost");
        assert!(
            log.trim_end().ends_with("FINAL FAILURE LINE"),
            "stderr tail lost"
        );
        assert!(log.contains("# stdout_truncated: true\n# stderr_truncated: true"));
        assert!(rules.contains(&RedactionRule::AuthHeader));
        assert!(log.chars().count() <= agentdock_core::redact::MAX_TEXT_CHARS);
    }

    #[test]
    fn short_output_is_kept_whole_and_redacted() {
        let run = run_with(
            format!("line one\ntoken=ghp_{}\nend\n", "0".repeat(36)),
            "warning\n".to_owned(),
        );
        let (log, rules) = redacted_log(&Redactor::new(&[], &[]), &run);
        assert!(log.contains("## stdout\nline one\ntoken=[REDACTED:github_token]\nend\n"));
        assert!(log.contains("## stderr\nwarning\n"));
        assert!(log.contains("# stdout_truncated: false\n# stderr_truncated: false"));
        assert!(rules.contains(&RedactionRule::GithubToken));
    }

    #[test]
    fn header_error_is_redacted() {
        let mut run = run_with(String::new(), String::new());
        run.error = Some(ErrorReason::Spawn(format!("bad ghp_{}", "0".repeat(36))));
        let (log, _) = redacted_log(&Redactor::new(&[], &[]), &run);
        assert!(
            log.contains("# error: spawn: bad [REDACTED:github_token]"),
            "{log}"
        );
    }

    #[test]
    fn recorded_path_comparison() {
        let plan = Path::new("C:\\wt\\Task-ABC");
        assert!(same_recorded_path("C:\\wt\\Task-ABC", plan));
        assert!(!same_recorded_path("C:\\wt\\Task-ABD", plan));
        assert_eq!(same_recorded_path("c:/WT/task-abc", plan), cfg!(windows));
    }
}
