//! `ClientFsService` (P4-6b, `docs/tasks/P4-6-acp-client-fs.md` §5): executes or refuses one
//! ACP client `fs/read_text_file` / `fs/write_text_file` request in Rust, inside the session's
//! [`WorkspaceScope`], records `session.client_method_handled`, then answers the agent.
//!
//! Only requests the agent sends through ACP fs are covered; files the agent reads or writes with
//! its own tools or shell never reach AgentDock (AGENTS.md: no hidden tool interception).
//!
//! File contents never go into an event or a log: an event carries the workspace-relative path
//! and the byte count only.
//!
//! Known gaps (the same as `agentdock_policy::fs_guard`'s caller duties name): a link swapped in
//! and out again around the read's two opens is not seen, because the handle's own final path is
//! not judged; links deeper than the workspace root's protected names are not followed for write
//! protection; a temp file whose directory was swapped meanwhile stays behind.

use std::future::Future;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use agentdock_acp::{AcpConnection, FsRequest, FsResponse, FsTicket};
use agentdock_core::payload::session::{
    ClientFsMethod, ClientMethodDecision, SessionClientMethodHandledPayload,
};
use agentdock_core::redact::{RedactionRule, Redactor, REDACTION_POLICY_VERSION};
use agentdock_core::{
    Actor, ActorKind, EventBody, EventEnvelope, ProjectId, Redaction, SessionId, SessionRole,
    SessionState, TaskId, Timestamp, TurnId,
};
use agentdock_policy::path_scope::lexical::{lexical_check, LexicalResult};
use agentdock_policy::path_scope::{
    DenyReason, PathIntent, ScopeDecision, ScopedPath, WorkspaceScope,
};
use agentdock_policy::trust::rules::TrustRules;
use agentdock_policy::{is_protected_write, is_secret_read};
use agentdock_store::{NewEvent, Store};

use crate::bound::bound_within;

/// P2-8a's payload enum (P4-6 §4): a new reason is a contract change first.
pub use agentdock_core::payload::session::ClientFsDenyReason as FsDenyReason;

/// `SessionClientMethodHandledPayload.path` `maxLength` (checked by
/// `tests::path_limit_matches_the_schema`).
const PATH_MAX_CHARS: usize = 4096;
/// Recorded instead of a path that is not inside the scope (never the agent's string).
const OUTSIDE: &str = "[outside workspace]";
/// Largest file AgentDock reads for an agent (same cap as a write, P4-6a).
const MAX_READ_BYTES: u64 = agentdock_acp::MAX_FS_WRITE_BYTES as u64;
const REFUSED_CODE: i32 = -32603;
const FAILED: &str = "file operation failed";
/// Protected names at the workspace root whose link target is protected too
/// ([`ClientFsService::under_linked_protection`]).
const LINKED_LOCATIONS: &[&str] = &[
    ".claude",
    ".gemini",
    ".codex",
    ".grok",
    ".git",
    ".github",
    ".gitmodules",
];
/// Prefix of the temp file a write goes through, next to its target.
#[doc(hidden)]
pub const TEMP_PREFIX: &str = ".agentdock-write-";

/// Where a test hook runs inside [`ClientFsService::handle`] (tests only).
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsHookPoint {
    /// After the decision (and the execution of an allowed request), before the record.
    BeforeAppend(ClientFsMethod),
    /// After a write's temp file is complete, before the re-check and the rename.
    BeforeRename,
    /// After a read opened its file, before the re-check and the second open.
    BetweenReadOpens,
}

/// What [`ClientFsService::handle`] does after a hook (tests only).
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsHookAction {
    Continue,
    /// At [`FsHookPoint::BeforeAppend`]: the append fails as a store failure (`Busy`).
    FailAppend,
}

#[doc(hidden)]
pub type FsHook =
    Arc<dyn Fn(FsHookPoint) -> Pin<Box<dyn Future<Output = FsHookAction> + Send>> + Send + Sync>;

/// One session's ACP fs handling. Built once per launch by `SessionRuntime`.
pub struct ClientFsService {
    store: Arc<Store>,
    redactor: Arc<Redactor>,
    project: ProjectId,
    /// The session cwd as configured (the scope's root may be its canonical form): an agent
    /// names files below the path it was given.
    cwd: PathBuf,
    /// Workspace-relative paths of the session's effective trust rules ([`agent_config_paths`]).
    agent_config: Vec<String>,
    client_fs: bool,
    /// Set by a store failure (P4-6 §5 step 4): every later request is answered `IoError`
    /// without being executed or recorded.
    store_failed: AtomicBool,
    hook: Option<FsHook>,
}

/// The P3-9 trust-rule paths `is_protected_write` protects (P4-6 §4): every effective rule
/// except the built-in instruction rules.
pub fn agent_config_paths(rules: &TrustRules) -> Vec<String> {
    rules
        .rules
        .iter()
        .filter(|r| !r.id.starts_with("builtin.instructions."))
        .map(|r| r.path.clone())
        .collect()
}

/// The outcome of the decision and, when allowed, of the execution.
enum Outcome {
    Read {
        content: String,
    },
    Written {
        bytes: u64,
    },
    Denied(FsDenyReason),
    /// The session left its turn before an allowed request was executed: refused, not recorded.
    NotInTurn,
}

impl ClientFsService {
    pub fn new(
        store: Arc<Store>,
        redactor: Arc<Redactor>,
        project: ProjectId,
        cwd: PathBuf,
        agent_config: Vec<String>,
        client_fs: bool,
    ) -> Self {
        Self {
            store,
            redactor,
            project,
            cwd,
            agent_config,
            client_fs,
            store_failed: AtomicBool::new(false),
            hook: None,
        }
    }

    #[doc(hidden)]
    #[must_use]
    pub fn with_hook_for_tests(mut self, hook: Option<FsHook>) -> Self {
        self.hook = hook;
        self
    }

    /// Decide → execute (only on Allow) → persist `session.client_method_handled` →
    /// `respond_fs`. `scope` is `None` when the session's cwd vanished (`RootMissing`): every
    /// request is then denied `IoError`. Never panics on agent input.
    #[allow(clippy::too_many_arguments)]
    pub async fn handle(
        &self,
        task_id: &TaskId,
        session_id: &SessionId,
        role: SessionRole,
        turn_id: Option<&TurnId>,
        scope: Option<Arc<WorkspaceScope>>,
        conn: &AcpConnection,
        ticket: FsTicket,
        request: FsRequest,
    ) {
        if self.store_failed.load(Ordering::SeqCst) {
            answer(conn, ticket, refused(FsDenyReason::IoError));
            return;
        }
        let method = match &request {
            FsRequest::Read { .. } => ClientFsMethod::FsReadTextFile,
            FsRequest::Write { .. } => ClientFsMethod::FsWriteTextFile,
        };
        let (outcome, rel) = self.decide_and_run(session_id, role, scope, request).await;
        let (decision, deny_reason, bytes, response) = match outcome {
            Outcome::NotInTurn => {
                answer(conn, ticket, refused(FsDenyReason::IoError));
                return;
            }
            Outcome::Read { content } => {
                let bytes = content.len() as u64;
                let r = FsResponse::ReadOk { content };
                (ClientMethodDecision::Allowed, None, Some(bytes), r)
            }
            Outcome::Written { bytes } => (
                ClientMethodDecision::Allowed,
                None,
                Some(bytes),
                FsResponse::WriteOk,
            ),
            Outcome::Denied(reason) => (
                ClientMethodDecision::Denied,
                Some(reason),
                None,
                refused(reason),
            ),
        };
        let written = method == ClientFsMethod::FsWriteTextFile && bytes.is_some();
        let shown = rel.as_deref().unwrap_or(OUTSIDE);
        let mut rules = std::collections::BTreeSet::new();
        let red = self.redactor.redact_text(shown);
        rules.extend(red.applied);
        let (path, cut) = bound_within(&red.value, PATH_MAX_CHARS);
        if cut {
            rules.insert(RedactionRule::Truncated);
        }
        let payload = SessionClientMethodHandledPayload {
            method,
            decision,
            deny_reason,
            path,
            bytes,
            turn_id: turn_id.cloned(),
        };
        let fail = match &self.hook {
            Some(hook) => hook(FsHookPoint::BeforeAppend(method)).await == FsHookAction::FailAppend,
            None => false,
        };
        let appended = if fail {
            Err(agentdock_store::Error::Busy)
        } else {
            let (store, project, task, session) = (
                Arc::clone(&self.store),
                self.project.clone(),
                task_id.clone(),
                session_id.clone(),
            );
            let body = EventBody::SessionClientMethodHandled(payload);
            let applied: Vec<String> = rules.iter().map(|r| r.as_str().to_owned()).collect();
            run_blocking(move || {
                let ev = envelope(&store, project, task, session, &body, applied);
                store.transact(|tx| tx.append(ev).map(|_| ()))
            })
            .await
            .unwrap_or_else(|| Err(agentdock_store::Error::Rejected("internal".into())))
        };
        match appended {
            Ok(()) => answer(conn, ticket, response),
            Err(e) => {
                let in_turn = self.in_turn(session_id).await == Some(true);
                let race = matches!(e, agentdock_store::Error::Rejected(_)) && !in_turn;
                if race {
                    tracing::info!(
                        session_id = %session_id.as_str(),
                        "fs request answered refused: the turn ended before it was recorded"
                    );
                    if written {
                        tracing::warn!(
                            session_id = %session_id.as_str(),
                            path = %shown,
                            "file written through ACP fs without a record (turn ended meanwhile)"
                        );
                    }
                    answer(conn, ticket, refused(FsDenyReason::IoError));
                } else {
                    self.store_failed.store(true, Ordering::SeqCst);
                    tracing::error!(
                        session_id = %session_id.as_str(),
                        error = store_error_kind(&e),
                        written,
                        path = %if written { shown } else { "" },
                        "fs request could not be recorded; later fs requests of this session are refused"
                    );
                    answer(conn, ticket, refused(FsDenyReason::IoError));
                }
            }
        }
    }

    /// The decision of P4-6 §5 step 2 and, when allowed, the read or write. Also returns the
    /// workspace-relative path to record (`None`: outside the scope).
    async fn decide_and_run(
        &self,
        session_id: &SessionId,
        role: SessionRole,
        scope: Option<Arc<WorkspaceScope>>,
        request: FsRequest,
    ) -> (Outcome, Option<String>) {
        let (raw, intent) = match &request {
            FsRequest::Read { path, .. } => (path.clone(), PathIntent::Read),
            FsRequest::Write { path, .. } => (path.clone(), PathIntent::Write),
        };
        let is_write = intent == PathIntent::Write;
        // Only for the recorded path: the decisions before the scope check never look at it.
        let checked = match &scope {
            Some(scope) => check(scope, &raw, intent).await,
            None => ScopeDecision::Deny(DenyReason::RootMissing),
        };
        let rel = match (&scope, &checked) {
            (Some(scope), ScopeDecision::Allow(p)) => relative(scope, p),
            _ => None,
        };
        if role == SessionRole::Review && is_write {
            return (Outcome::Denied(FsDenyReason::ReadOnlySession), rel);
        }
        if !self.client_fs {
            return (Outcome::Denied(FsDenyReason::ClientFsDisabled), rel);
        }
        let Some(scope) = scope else {
            return (Outcome::Denied(FsDenyReason::IoError), None);
        };
        let scoped = match checked {
            ScopeDecision::Allow(p) => p,
            other => return (Outcome::Denied(scope_reason(&other)), None),
        };
        let Some(rel) = rel else {
            return (Outcome::Denied(FsDenyReason::OutsideScope), None);
        };
        // fs_guard caller duty 1: a link inside the workspace gives a file two relative forms,
        // and both are judged. No lexical form (no root prefix, not UTF-8) is "", which the
        // guards refuse.
        let named = lexical_relative(&raw, &self.cwd, scope.roots()).unwrap_or_default();
        if !is_write && (is_secret_read(&rel) || is_secret_read(&named)) {
            return (Outcome::Denied(FsDenyReason::SecretPath), Some(rel));
        }
        if is_write
            && (is_protected_write(&rel, &self.agent_config)
                || is_protected_write(&named, &self.agent_config)
                || self.under_linked_protection(&scope, &scoped).await)
        {
            return (Outcome::Denied(FsDenyReason::ProtectedPath), Some(rel));
        }
        if self.in_turn(session_id).await != Some(true) {
            return (Outcome::NotInTurn, Some(rel));
        }
        let outcome = match request {
            FsRequest::Read { line, limit, .. } => {
                self.read(&scope, &raw, &scoped, line, limit).await
            }
            FsRequest::Write { content, .. } => self.write(&scope, &raw, &scoped, content).await,
        };
        (outcome, Some(rel))
    }

    /// The read of P4-6 §5 step 2.6, through the opened handle (fs_guard caller duty 2): a file
    /// with another hard link is refused (another name may be a secret), and the opened file
    /// must be the one `scoped` names after a fresh scope check. With a single link, `scoped` is
    /// then its only name, and that name was judged.
    async fn read(
        &self,
        scope: &Arc<WorkspaceScope>,
        raw: &str,
        scoped: &ScopedPath,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Outcome {
        let path = scoped.as_path().to_path_buf();
        let file = match run_blocking(move || open_single_link(&path)).await {
            Some(Ok(file)) => file,
            Some(Err(reason)) => return Outcome::Denied(reason),
            None => return Outcome::Denied(FsDenyReason::IoError),
        };
        if let Some(hook) = &self.hook {
            hook(FsHookPoint::BetweenReadOpens).await;
        }
        let (scope, raw, scoped) = (Arc::clone(scope), raw.to_owned(), scoped.clone());
        match run_blocking(move || read_opened(file, &scope, &raw, &scoped, line, limit)).await {
            Some(Ok(content)) => Outcome::Read { content },
            Some(Err(reason)) => Outcome::Denied(reason),
            None => Outcome::Denied(FsDenyReason::IoError),
        }
    }

    /// Temp file in the target's directory, re-check, rename (P4-6 §5 steps 2.6–2.7).
    async fn write(
        &self,
        scope: &Arc<WorkspaceScope>,
        raw: &str,
        scoped: &ScopedPath,
        content: String,
    ) -> Outcome {
        // fs_guard caller duty 3: the rename below replaces the name only; still, a target with
        // another hard link is not rewritten for an agent.
        let existing = scoped.as_path().to_path_buf();
        match run_blocking(move || existing_links(&existing)).await {
            Some(Ok(links)) if links <= 1 => {}
            Some(Ok(_)) => return Outcome::Denied(FsDenyReason::ProtectedPath),
            _ => return Outcome::Denied(FsDenyReason::IoError),
        }
        let target = scoped.as_path().to_path_buf();
        let bytes = content.len() as u64;
        let temp = match run_blocking(move || write_temp(&target, &content)).await {
            Some(Ok(temp)) => temp,
            _ => return Outcome::Denied(FsDenyReason::IoError),
        };
        if let Some(hook) = &self.hook {
            hook(FsHookPoint::BeforeRename).await;
        }
        // Re-check with the raw input (a `\\?\` canonical form would be denied as a device path).
        let again = check(scope, raw, PathIntent::Write).await;
        match again {
            ScopeDecision::Allow(p) if &p == scoped => {}
            other => {
                remove_temp(temp);
                let reason = match other {
                    ScopeDecision::Allow(_) => FsDenyReason::OutsideScope,
                    other => scope_reason(&other),
                };
                return Outcome::Denied(reason);
            }
        }
        let target = scoped.as_path().to_path_buf();
        match run_blocking(move || temp.persist(&target).map_err(|e| e.error)).await {
            Some(Ok(())) => Outcome::Written { bytes },
            _ => Outcome::Denied(FsDenyReason::IoError),
        }
    }

    /// fs_guard caller duty 4: a protected location at the workspace root ([`LINKED_LOCATIONS`]
    /// and the trust-rule paths) that is or goes through a link protects its target too, so the
    /// target cannot be written under its own name (`docs/cfg/x` for `.claude -> docs/cfg`).
    /// A write through the protected name itself is already refused by the name.
    async fn under_linked_protection(
        &self,
        scope: &Arc<WorkspaceScope>,
        scoped: &ScopedPath,
    ) -> bool {
        let Some(root) = scope.roots().get(scoped.root_index()).cloned() else {
            return true;
        };
        let names: Vec<String> = LINKED_LOCATIONS
            .iter()
            .map(|n| (*n).to_owned())
            .chain(
                self.agent_config
                    .iter()
                    .map(|r| r.trim_start_matches(['/', '\\']).to_owned()),
            )
            .filter(|n| !n.is_empty())
            .collect();
        let (scope, target) = (Arc::clone(scope), scoped.as_path().to_path_buf());
        run_blocking(move || {
            names.iter().any(|name| {
                let location = root.join(name);
                if std::fs::symlink_metadata(&location).is_err() {
                    return false;
                }
                let Some(raw) = location.to_str() else {
                    return true;
                };
                match scope.check(raw, None, PathIntent::Read) {
                    ScopeDecision::Allow(p) => {
                        p.as_path() != location && target.starts_with(p.as_path())
                    }
                    _ => false,
                }
            })
        })
        .await
        .unwrap_or(true)
    }

    /// `Some(true)` while the session is `active` / `awaiting_permission`; `None` when the
    /// state cannot be read.
    async fn in_turn(&self, session: &SessionId) -> Option<bool> {
        let (store, session) = (Arc::clone(&self.store), session.clone());
        let info = run_blocking(move || store.session_info(&session).ok().flatten()).await??;
        Some(matches!(
            info.state,
            SessionState::Active | SessionState::AwaitingPermission
        ))
    }
}

/// `std::fs::remove_file` by path: when the directory was swapped meanwhile, the temp file moved
/// with it and is out of reach (known gap, no handle-level delete).
fn remove_temp(temp: tempfile::TempPath) {
    if let Err(e) = temp.close() {
        tracing::warn!(error = ?e.kind(), "temp file of a refused fs write was not removed");
    }
}

/// `WorkspaceScope::check` touches the filesystem: off the async workers. A failed blocking task
/// fails closed.
async fn check(scope: &Arc<WorkspaceScope>, raw: &str, intent: PathIntent) -> ScopeDecision {
    let (scope, raw) = (Arc::clone(scope), raw.to_owned());
    run_blocking(move || scope.check(&raw, None, intent))
        .await
        .unwrap_or(ScopeDecision::Deny(DenyReason::ResolvesOutsideRoots))
}

fn scope_reason(decision: &ScopeDecision) -> FsDenyReason {
    match decision {
        ScopeDecision::Deny(DenyReason::NotAbsolute) => FsDenyReason::NotAbsolute,
        ScopeDecision::Ask(_) => FsDenyReason::NeedsConfirmation,
        _ => FsDenyReason::OutsideScope,
    }
}

/// `scoped` relative to its root, `/`-separated; `None` when it is not below the root (fails
/// closed).
fn relative(scope: &WorkspaceScope, scoped: &ScopedPath) -> Option<String> {
    let root = scope.roots().get(scoped.root_index())?;
    let rel = scoped.as_path().strip_prefix(root).ok()?;
    let parts: Option<Vec<&str>> = rel.components().map(|c| c.as_os_str().to_str()).collect();
    let rel = parts?.join("/");
    (!rel.is_empty()).then_some(rel)
}

/// `raw` relative to the root it names as written (before any link is followed),
/// `/`-separated: P4-1's lexical components minus those of the session cwd as configured or of
/// a canonical root (case-folded on Windows). `None` (refused by the caller) when `raw` does not
/// parse or is below no root as written (it reaches the scope through a link outside it).
fn lexical_relative(raw: &str, cwd: &Path, roots: &[PathBuf]) -> Option<String> {
    let LexicalResult::Ok(input) = lexical_check(raw, cfg!(windows)) else {
        return None;
    };
    let fold = |c: &String| {
        if cfg!(windows) {
            c.to_uppercase().to_lowercase()
        } else {
            c.clone()
        }
    };
    let keys: Vec<String> = input.iter().map(fold).collect();
    let skip = std::iter::once(cwd)
        .chain(roots.iter().map(PathBuf::as_path))
        .filter_map(|root| match lexical_check(root.to_str()?, cfg!(windows)) {
            LexicalResult::Ok(c) => Some(c.iter().map(fold).collect::<Vec<_>>()),
            _ => None,
        })
        .filter(|root| keys.starts_with(root))
        .map(|root| root.len())
        .max()?;
    Some(input.get(skip..)?.join("/"))
}

/// A regular file at `path` with no other hard link ([`ClientFsService::read`]).
fn open_single_link(path: &Path) -> Result<std::fs::File, FsDenyReason> {
    // Before the open: opening a FIFO blocks until a writer appears. The handle is checked again
    // below, so a swap in between is the same gap as any other swap (module docs, Known gaps).
    if !std::fs::metadata(path).is_ok_and(|m| m.is_file()) {
        return Err(FsDenyReason::IoError);
    }
    let file = std::fs::File::open(path).map_err(|_| FsDenyReason::IoError)?;
    let meta = file.metadata().map_err(|_| FsDenyReason::IoError)?;
    if !meta.is_file() {
        return Err(FsDenyReason::IoError);
    }
    if link_count(&file).map_err(|_| FsDenyReason::IoError)? > 1 {
        return Err(FsDenyReason::SecretPath);
    }
    Ok(file)
}

/// The rest of [`ClientFsService::read`]: re-check, confirm the identity, read.
fn read_opened(
    file: std::fs::File,
    scope: &WorkspaceScope,
    raw: &str,
    scoped: &ScopedPath,
    line: Option<u32>,
    limit: Option<u32>,
) -> Result<String, FsDenyReason> {
    match scope.check(raw, None, PathIntent::Read) {
        ScopeDecision::Allow(p) if &p == scoped => {}
        _ => return Err(FsDenyReason::OutsideScope),
    }
    let named = std::fs::File::open(scoped.as_path()).map_err(|_| FsDenyReason::IoError)?;
    if !matches!((file_id(&file), file_id(&named)), (Ok(a), Ok(b)) if a == b) {
        return Err(FsDenyReason::IoError);
    }
    let meta = file.metadata().map_err(|_| FsDenyReason::IoError)?;
    if meta.len() > MAX_READ_BYTES {
        return Err(FsDenyReason::TooLarge);
    }
    let mut buf = Vec::new();
    file.take(MAX_READ_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|_| FsDenyReason::IoError)?;
    if buf.len() as u64 > MAX_READ_BYTES {
        return Err(FsDenyReason::TooLarge);
    }
    let text = String::from_utf8(buf).map_err(|_| FsDenyReason::NotUtf8)?;
    Ok(lines(&text, line, limit))
}

/// Hard links of the file at `path`; 0 when there is none.
fn existing_links(path: &Path) -> std::io::Result<u64> {
    match std::fs::File::open(path) {
        Ok(file) => link_count(&file),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(e),
    }
}

#[cfg(unix)]
fn link_count(file: &std::fs::File) -> std::io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    Ok(file.metadata()?.nlink())
}

/// `(device, inode)` of an open file.
#[cfg(unix)]
fn file_id(file: &std::fs::File) -> std::io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino()))
}

/// `GetFileInformationByHandle` on the open handle (std's `number_of_links` is unstable).
#[cfg(windows)]
fn link_count(file: &std::fs::File) -> std::io::Result<u64> {
    Ok(winapi_util::file::information(file)?.number_of_links())
}

/// `(volume serial, file index)` of an open file.
#[cfg(windows)]
fn file_id(file: &std::fs::File) -> std::io::Result<(u64, u64)> {
    let info = winapi_util::file::information(file)?;
    Ok((info.volume_serial_number(), info.file_index()))
}

#[cfg(not(any(unix, windows)))]
fn link_count(_: &std::fs::File) -> std::io::Result<u64> {
    Err(std::io::Error::other("link count unavailable"))
}

#[cfg(not(any(unix, windows)))]
fn file_id(_: &std::fs::File) -> std::io::Result<(u64, u64)> {
    Err(std::io::Error::other("file id unavailable"))
}

/// ACP `line` (1-based) and `limit` (line count), on `\n` boundaries, line endings kept.
fn lines(text: &str, line: Option<u32>, limit: Option<u32>) -> String {
    if line.is_none() && limit.is_none() {
        return text.to_owned();
    }
    let skip = line.map_or(0, |l| l.max(1) as usize - 1);
    let rest = text.split_inclusive('\n').skip(skip);
    match limit {
        Some(n) => rest.take(n as usize).collect(),
        None => rest.collect(),
    }
}

/// The complete temp file next to `target`, with the permissions of an existing target.
fn write_temp(target: &Path, content: &str) -> std::io::Result<tempfile::TempPath> {
    let parent = target
        .parent()
        .ok_or_else(|| std::io::Error::other("no parent"))?;
    let mut temp = tempfile::Builder::new()
        .prefix(TEMP_PREFIX)
        .tempfile_in(parent)?;
    temp.write_all(content.as_bytes())?;
    if let Ok(meta) = std::fs::metadata(target) {
        temp.as_file().set_permissions(meta.permissions())?;
    }
    temp.as_file().sync_all()?;
    Ok(temp.into_temp_path())
}

fn refused(reason: FsDenyReason) -> FsResponse {
    use FsDenyReason as R;
    let message = match reason {
        R::ReadOnlySession => "this session is read-only",
        R::NotAbsolute | R::OutsideScope => "path is outside the workspace",
        R::NeedsConfirmation => "path needs your confirmation",
        R::SecretPath => "AgentDock does not read this file",
        R::ProtectedPath => "AgentDock does not write this path",
        R::TooLarge => "file too large",
        R::NotUtf8 => "file is not UTF-8 text",
        R::IoError | R::ClientFsDisabled => FAILED,
    };
    FsResponse::Refused {
        code: REFUSED_CODE,
        message,
    }
}

fn answer(conn: &AcpConnection, ticket: FsTicket, response: FsResponse) {
    if let Err(e) = conn.respond_fs(ticket, response) {
        tracing::warn!(error = %e, "fs request could not be answered");
    }
}

fn store_error_kind(e: &agentdock_store::Error) -> &'static str {
    use agentdock_store::Error as E;
    match e {
        E::Rejected(_) => "rejected",
        E::Busy => "busy",
        E::Sqlite(_) => "sqlite",
        E::Io(_) => "io",
        _ => "other",
    }
}

fn envelope(
    store: &Store,
    project: ProjectId,
    task: TaskId,
    session: SessionId,
    body: &EventBody,
    applied_rules: Vec<String>,
) -> NewEvent {
    let now = Timestamp::now();
    NewEvent {
        envelope: EventEnvelope::new_live(
            store.authority().clone(),
            Some(project),
            Some(task),
            Some(session),
            Actor {
                kind: ActorKind::Orchestrator,
                id: None,
            },
            body,
            Redaction {
                policy_version: REDACTION_POLICY_VERSION,
                applied_rules,
            },
            now,
            now,
        ),
    }
}

/// `None` when the blocking task panicked or was cancelled.
async fn run_blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(f).await.ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_one_based_and_keep_endings() {
        let text = "a\r\nb\nc";
        assert_eq!(lines(text, None, None), text);
        assert_eq!(lines(text, Some(2), None), "b\nc");
        assert_eq!(lines(text, Some(1), Some(1)), "a\r\n");
        assert_eq!(lines(text, Some(0), Some(2)), "a\r\nb\n");
        assert_eq!(lines(text, Some(9), None), "");
        assert_eq!(lines(text, None, Some(0)), "");
    }

    #[test]
    fn lexical_relative_strips_the_root_as_written() {
        let (cwd, canonical, sep) = if cfg!(windows) {
            (r"C:\link\ws", r"D:\real\ws", '\\')
        } else {
            ("/link/ws", "/real/ws", '/')
        };
        let roots = [PathBuf::from(canonical)];
        let rel = |raw: String| lexical_relative(&raw, Path::new(cwd), &roots);
        let below =
            |root: &str, rest: &str| format!("{root}{sep}{}", rest.replace('/', &sep.to_string()));
        assert_eq!(rel(below(cwd, ".ssh/x")).as_deref(), Some(".ssh/x"));
        assert_eq!(rel(below(canonical, "a/b")).as_deref(), Some("a/b"));
        assert_eq!(rel(below(cwd, "a/../.env")).as_deref(), Some(".env"));
        // Below no root as written (reached through a link outside the scope): refused.
        let other = if cfg!(windows) { r"E:\other" } else { "/other" };
        assert_eq!(rel(below(other, ".ssh/x")), None);
        // The root itself is "", which the guards refuse.
        assert_eq!(rel(cwd.to_owned()).as_deref(), Some(""));
        assert_eq!(rel("a\0b".to_owned()), None);
        if cfg!(windows) {
            assert_eq!(
                rel(r"c:\LINK\WS\.SSH\x".to_owned()).as_deref(),
                Some(".SSH/x")
            );
        }
    }

    #[test]
    fn path_limit_matches_the_schema() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/contracts/schema/agentdock.schema.json"
        );
        let schema: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let max = schema
            .pointer("/$defs/SessionClientMethodHandledPayload/properties/path/maxLength")
            .and_then(serde_json::Value::as_u64);
        assert_eq!(max, Some(PATH_MAX_CHARS as u64));
    }

    #[test]
    fn every_refusal_uses_a_fixed_message() {
        use FsDenyReason as R;
        for (r, want) in [
            (R::ReadOnlySession, "this session is read-only"),
            (R::NotAbsolute, "path is outside the workspace"),
            (R::OutsideScope, "path is outside the workspace"),
            (R::NeedsConfirmation, "path needs your confirmation"),
            (R::ProtectedPath, "AgentDock does not write this path"),
            (R::SecretPath, "AgentDock does not read this file"),
            (R::TooLarge, "file too large"),
            (R::NotUtf8, "file is not UTF-8 text"),
            (R::IoError, "file operation failed"),
            (R::ClientFsDisabled, "file operation failed"),
        ] {
            let FsResponse::Refused { code, message } = refused(r) else {
                panic!("{r:?} not refused");
            };
            assert_eq!(code, REFUSED_CODE);
            assert_eq!(message, want, "{r:?}");
        }
    }
}
