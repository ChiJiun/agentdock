//! Runs one user-configured check (P6-1a §5 step 4).
//!
//! The result comes only from the exit code and what the runner itself observed (scope check,
//! HEAD before and after, timeout, cancel); nothing the program prints is interpreted.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agentdock_policy::path_scope::{PathIntent, ScopeDecision, ScopedPath, WorkspaceScope};
use agentdock_process::{AgentCommand, AgentProcess, ShutdownTimeouts};
use tokio::io::AsyncReadExt;
use tokio::process::ChildStdout;
use tokio_util::sync::CancellationToken;

use super::config::CheckDef;
use crate::git::Git;

/// Keep the LAST 1 MiB of stdout (failures are usually at the end).
/// stderr: `AgentProcess::stderr_tail()` already keeps the last 64 KiB.
pub const STDOUT_LIMIT: usize = 1024 * 1024;

/// Budget for reading HEAD before and after the run (P5-1 wrapper, one `rev-parse`).
const HEAD_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the stdout reader may still run after the process tree is gone.
const STDOUT_DRAIN: Duration = Duration::from_secs(2);
/// After exit, timeout or cancel: no stdin grace (stdin is already closed), kill the tree.
const KILL_NOW: ShutdownTimeouts = ShutdownTimeouts {
    stdin_grace: Duration::ZERO,
    term_grace: Duration::from_secs(3),
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    Passed,
    Failed,
    Errored,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorReason {
    /// `ProcessError` Display (never the command line). Also used, with a fixed text, when the
    /// definition fails [`CheckDef::validate`] or waiting for the process fails.
    Spawn(String),
    Timeout,
    /// `wait()` returned `Ok(None)` (killed by a signal).
    KilledWithoutCode,
    /// HEAD differs before/after the run, or could not be read after it.
    WorktreeChanged,
    /// The worktree root or the cwd failed `WorkspaceScope::check`.
    ScopeDenied,
    /// Could not read HEAD before the run.
    GitUnavailable,
}

#[derive(Debug, Clone)]
pub struct CheckRun {
    pub state: RunState,
    pub exit_code: Option<i32>,
    pub duration: Duration,
    pub error: Option<ErrorReason>,
    /// 40-hex (64-hex in a SHA-256 repository).
    pub head_before: Option<String>,
    pub head_after: Option<String>,
    /// NOT redacted. The caller must redact before storing or showing (P6-1b).
    pub stdout: Vec<u8>,
    pub stdout_truncated: bool,
    /// NOT redacted either.
    pub stderr_tail: String,
}

/// Where and how one check runs. P6-1a §4 also lists `host_env`; it is left out because
/// `AgentProcess::spawn` (P3-2) builds the child environment from the real process environment
/// and offers no way to pass another one, so the field would have no effect.
pub struct CheckContext<'a> {
    /// From `task_scope` (P5-3), already probed.
    pub worktree_root: &'a Path,
    /// Exactly that worktree.
    pub scope: &'a WorkspaceScope,
    /// P5-1; HEAD is read with cwd = worktree root.
    pub git: &'a Git,
    pub cancel: CancellationToken,
}

/// Never panics; every failure becomes a CheckRun with state Errored. Must run inside a Tokio
/// runtime with the time and process drivers enabled (as every AgentDock runtime has).
pub async fn run_check(def: &CheckDef, ctx: CheckContext<'_>) -> CheckRun {
    let started = Instant::now();
    let mut run = CheckRun {
        state: RunState::Errored,
        exit_code: None,
        duration: Duration::ZERO,
        error: None,
        head_before: None,
        head_after: None,
        stdout: Vec::new(),
        stdout_truncated: false,
        stderr_tail: String::new(),
    };
    run_inner(def, &ctx, &mut run).await;
    run.duration = started.elapsed();
    run
}

fn errored(run: &mut CheckRun, reason: ErrorReason) {
    run.state = RunState::Errored;
    run.error = Some(reason);
}

fn scoped(scope: &WorkspaceScope, path: &Path) -> Option<ScopedPath> {
    match scope.check(&path.to_string_lossy(), None, PathIntent::Cwd) {
        ScopeDecision::Allow(p) => Some(p),
        ScopeDecision::Ask(_) | ScopeDecision::Deny(_) => None,
    }
}

async fn read_head(git: &Git, root: &ScopedPath) -> Option<String> {
    let out = git
        .run_ok(root, &["rev-parse", "--verify", "HEAD"], HEAD_TIMEOUT)
        .await
        .ok()?;
    let head = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let well_formed = matches!(head.len(), 40 | 64) && head.bytes().all(|b| b.is_ascii_hexdigit());
    well_formed.then_some(head)
}

enum Ended {
    Exited(std::io::Result<Option<i32>>),
    TimedOut,
    Cancelled,
}

async fn run_inner(def: &CheckDef, ctx: &CheckContext<'_>, run: &mut CheckRun) {
    // A definition from `CheckFile::load` is already valid; one built elsewhere is checked
    // again, because P3-2 does not refuse every name the packet forbids (`LD_PRELOAD`, ...).
    if def.validate().is_err() {
        return errored(run, ErrorReason::Spawn("invalid check definition".into()));
    }

    // 1. Scope: the worktree root and the cwd, both resolved by P4-1. Nothing starts otherwise.
    let Some(root) = scoped(ctx.scope, ctx.worktree_root) else {
        return errored(run, ErrorReason::ScopeDenied);
    };
    let rel = def.cwd.as_deref().unwrap_or(".");
    let Some(cwd) = scoped(ctx.scope, &root.as_path().join(rel)) else {
        return errored(run, ErrorReason::ScopeDenied);
    };

    // 2. HEAD before.
    let Some(head_before) = read_head(ctx.git, &root).await else {
        return errored(run, ErrorReason::GitUnavailable);
    };
    run.head_before = Some(head_before.clone());

    if ctx.cancel.is_cancelled() {
        run.state = RunState::Cancelled;
        return;
    }

    // 3. Absolute program + argv, no credential variables, colour off.
    let mut extra_env = def.extra_env.clone();
    extra_env.push(("NO_COLOR".into(), "1".into()));
    let cmd = AgentCommand {
        program: def.program.clone(),
        args: def.args.clone(),
        cwd: cwd.as_path().to_path_buf(),
        auth_env_names: vec![],
        extra_env,
    };

    // 4. Spawn under P3-2 supervision (Job Object / process group).
    let mut proc = match AgentProcess::spawn(&cmd) {
        Ok(p) => p,
        Err(e) => return errored(run, ErrorReason::Spawn(e.to_string())),
    };

    // 5. stdin closed at once (a test waiting for input cannot hang); stdout into a ring buffer.
    let stdout_buf = Arc::new(Mutex::new(TailBuf::default()));
    let reader = match proc.take_stdio() {
        Some((stdin, stdout)) => {
            drop(stdin);
            Some(tokio::spawn(read_stdout(stdout, Arc::clone(&stdout_buf))))
        }
        None => None,
    };

    // 6. Exit, timeout or cancel; the whole tree is killed in every case, also after a normal
    //    exit (test runners often leave watchers behind).
    let ended = tokio::select! {
        r = proc.wait() => Ended::Exited(r),
        () = tokio::time::sleep(def.timeout()) => Ended::TimedOut,
        () = ctx.cancel.cancelled() => Ended::Cancelled,
    };
    proc.shutdown(KILL_NOW).await;
    run.stderr_tail = proc.stderr_tail();
    drop(proc);

    // 7. Remaining stdout, at most STDOUT_DRAIN; past that the rest is dropped.
    let mut drained = true;
    if let Some(mut reader) = reader {
        if tokio::time::timeout(STDOUT_DRAIN, &mut reader)
            .await
            .is_err()
        {
            reader.abort();
            drained = false;
        }
    }
    let tail = std::mem::take(&mut *lock(&stdout_buf));
    run.stdout_truncated = tail.truncated || !drained;
    run.stdout = tail.into_bytes();

    // 8. HEAD after: a commit during the run means the result belongs to no single commit.
    let head_after = read_head(ctx.git, &root).await;
    let head_changed = head_after.as_deref() != Some(head_before.as_str());
    run.head_after = head_after;

    // 9. Classification.
    match ended {
        Ended::Cancelled => run.state = RunState::Cancelled,
        Ended::TimedOut => errored(run, ErrorReason::Timeout),
        Ended::Exited(Err(e)) => errored(
            run,
            ErrorReason::Spawn(format!("waiting for the check failed: {:?}", e.kind())),
        ),
        Ended::Exited(Ok(code)) => {
            run.exit_code = code;
            match code {
                _ if head_changed => errored(run, ErrorReason::WorktreeChanged),
                Some(0) => run.state = RunState::Passed,
                Some(_) => run.state = RunState::Failed,
                None => errored(run, ErrorReason::KilledWithoutCode),
            }
        }
    }
}

/// The last [`STDOUT_LIMIT`] bytes. Grows to twice the limit before trimming, so trimming costs
/// one copy per [`STDOUT_LIMIT`] bytes read, not one per read.
#[derive(Default)]
struct TailBuf {
    buf: Vec<u8>,
    truncated: bool,
}

impl TailBuf {
    fn push(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
        if self.buf.len() > 2 * STDOUT_LIMIT {
            self.trim();
        }
    }

    fn trim(&mut self) {
        if self.buf.len() > STDOUT_LIMIT {
            let excess = self.buf.len() - STDOUT_LIMIT;
            self.buf.drain(..excess);
            self.truncated = true;
        }
    }

    fn into_bytes(mut self) -> Vec<u8> {
        self.trim();
        self.buf
    }
}

/// A poisoned lock only means a reader task panicked mid-push; the bytes are still usable.
fn lock(m: &Mutex<TailBuf>) -> std::sync::MutexGuard<'_, TailBuf> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

async fn read_stdout(mut stdout: ChildStdout, buf: Arc<Mutex<TailBuf>>) {
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        match stdout.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => lock(&buf).push(&chunk[..n]),
        }
    }
}
