//! Helpers for the P3-5b session runtime tests: the mock agent binary, a store in a temporary
//! directory, a task to attach sessions to, a fake `PermissionHandler` and event assertions.
//! Every process these helpers kill is one the test started.
#![allow(dead_code)]

use std::cell::Cell;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use agentdock_acp::{
    AcpConnection, AcpTimeouts, CloseReason, PermissionDecision, PermissionKind, PermissionTicket,
};
use agentdock_core::output::{LimitAction, OutputLimits};
use agentdock_core::payload::approval::{AcpOutcome, AcpOutcomeKind, ResolvedState};
use agentdock_core::payload::common::{
    AcpPermissionContext, AcpPermissionOption, AcpPermissionOptionKind, Interruption,
};
use agentdock_core::payload::project::{
    DeclarationState, DeclarationStatus, PolicyTier, ProjectPolicyTierChangedPayload,
    ProjectRegisteredPayload, TierBasis,
};
use agentdock_core::payload::{
    ApprovalRequestedPayload, ApprovalResolvedPayload, SessionStateChangedPayload,
    TaskCreatedPayload, TaskStateChangedPayload,
};
use agentdock_core::redact::Redactor;
use agentdock_core::{
    acp_permission_fingerprint, Actor, ActorKind, AdapterId, ApprovalId, ApprovalReturnState,
    ApprovalScope, ApprovalSource, AuthorityId, EventBody, EventEnvelope, InterruptionReason,
    PolicyClass, ProjectId, Redaction, ResumePhase, SessionId, SessionOutcome, SessionRole,
    SessionState, SessionTrigger, TaskId, TaskState, TaskTrigger, Timestamp,
};
use agentdock_orchestrator::{BoxFut, PermissionContext, PermissionHandler, SessionConfig};
use agentdock_process::AgentCommand;
use agentdock_store::{ArtifactStore, NewEvent, OpenOptions, Store};
use tokio::sync::watch;

// ---- mock agent and processes (same approach as agentdock-acp/tests/common) ---------------

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

/// Path of the `agentdock-mock-agent` debug binary, built once per test process.
pub fn mock_agent() -> PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| build_bin("agentdock-mock-agent", "agentdock-mock-agent"))
        .clone()
}

/// Path of P7-3's fake `gh` (`agentdock-test-fake-gh`), built once per test process.
pub fn fake_gh_bin() -> PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| build_bin("agentdock-integrations", "agentdock-test-fake-gh"))
        .clone()
}

/// Cargo finds its registry and toolchain through the home directory: under a test's isolated one
/// it downloads both again (only `cargo test` hides that, by passing `CARGO_HOME`).
fn build_bin(package: &str, bin: &str) -> PathBuf {
    for key in ["HOME", "USERPROFILE"] {
        let moved = std::env::var_os(key)
            .is_some_and(|h| Path::new(&h).starts_with(env!("CARGO_TARGET_TMPDIR")));
        assert!(!moved, "build {bin} before the test moves {key}");
    }
    let root = workspace_root();
    let status = std::process::Command::new(env!("CARGO"))
        .args(["build", "-q", "-p", package, "--bin", bin])
        .current_dir(&root)
        .status()
        .expect("run cargo build");
    assert!(status.success(), "building {bin} failed");
    let target = match std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from) {
        Some(dir) if dir.is_absolute() => dir,
        Some(dir) => root.join(dir),
        None => root.join("target"),
    };
    let mut path = target.join("debug").join(bin);
    if cfg!(windows) {
        path.set_extension("exe");
    }
    assert!(path.is_file(), "{bin} not found at {}", path.display());
    path
}

/// A directory whose name contains a space and CJK characters (CONVENTIONS §5).
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or_default();
        let dir = std::env::temp_dir().join(format!(
            "agent dock 測試-{tag}-{}-{n}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Where [`install_exe`] puts executables for this directory: a directory of the same
    /// (unique) name under `CARGO_TARGET_TMPDIR`, removed together with this one.
    pub fn exe_dir(&self) -> PathBuf {
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(self.0.file_name().unwrap())
    }
}

impl Drop for TempDir {
    /// On Windows a file still open elsewhere (an agent process that is still exiting, the store
    /// of a task that ends only with the test's runtime, after this drop) cannot be removed: a
    /// thread retries for up to 10 s, so the test does not wait for something that waits for it.
    fn drop(&mut self) {
        let dirs = [self.0.clone(), self.exe_dir()];
        let removed = move || {
            let left = dirs
                .iter()
                .filter(|dir| std::fs::remove_dir_all(dir).is_err() && dir.exists());
            left.count() == 0
        };
        if removed() {
            return;
        }
        std::thread::spawn(move || {
            for _ in 0..200 {
                std::thread::sleep(Duration::from_millis(50));
                if removed() {
                    break;
                }
            }
        });
    }
}

/// Makes the built `src` runnable as `name` (plus `.exe` on Windows) in [`TempDir::exe_dir`].
///
/// Unix: a hard link, never a copy, and no fallback to one (a failed link, e.g. across file
/// systems, panics). Copying opens the file for writing in the test process; a child that another
/// test thread forks meanwhile keeps that descriptor until its own exec, and Linux refuses to exec
/// a file open for writing (ETXTBSY), so the copy's first start fails at random (#163;
/// agentdock-integrations `github_read.rs` shows the mechanism). `CARGO_TARGET_TMPDIR` is inside
/// the target directory `src` was built in. Windows: a copy (std handles are not inheritable).
pub fn install_exe(dir: &TempDir, src: &Path, name: &str) -> PathBuf {
    let bin = dir.exe_dir();
    std::fs::create_dir_all(&bin).expect("create exe dir");
    let mut name = name.to_owned();
    if cfg!(windows) {
        name.push_str(".exe");
    }
    let path = bin.join(name);
    #[cfg(unix)]
    std::fs::hard_link(src, &path).unwrap_or_else(|e| {
        panic!(
            "hard link {} -> {}: {e} (must be on the target directory's file system)",
            src.display(),
            path.display()
        )
    });
    #[cfg(not(unix))]
    std::fs::copy(src, &path)
        .unwrap_or_else(|e| panic!("copy {} -> {}: {e}", src.display(), path.display()));
    path
}

/// The mock agent under a unique file name ([`install_exe`]), so a test can prove that no
/// process of this run is left (the connection exposes no pid).
pub fn unique_mock_copy(dir: &TempDir, tag: &str) -> PathBuf {
    install_exe(
        dir,
        &mock_agent(),
        &format!("agentdock-mock-agent-{tag}-{}", std::process::id()),
    )
}

/// Writes `body` to `path` (created or replaced) as an executable script that git runs later.
/// Unix: a `sh` child writes it from stdin and sets mode 755, so this process holds only the
/// pipe, never a writable descriptor to the script (ETXTBSY, see [`install_exe`]; a link cannot
/// help because the test writes this file itself). Other platforms: `fs::write`.
pub fn write_exec_script(path: &Path, body: &str) {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut child = Command::new("sh")
            .args(["-c", r#"cat > "$0" && chmod 755 "$0""#])
            .arg(path)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(body.as_bytes())
            .unwrap();
        let status = child.wait().unwrap();
        assert!(status.success(), "writing {}: {status}", path.display());
    }
    #[cfg(not(unix))]
    std::fs::write(path, body).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
}

#[cfg(windows)]
fn system32(exe: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").expect("SystemRoot");
    Path::new(&root).join("System32").join(exe)
}

#[cfg(unix)]
fn proc_cmdlines() -> Vec<(u32, String)> {
    let mut out = vec![];
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return out;
    };
    for entry in dir.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let path = entry.path();
        let stat = std::fs::read_to_string(path.join("stat")).unwrap_or_default();
        let zombie = stat
            .rsplit_once(')')
            .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z'));
        if zombie {
            continue;
        }
        let cmdline = std::fs::read(path.join("cmdline")).unwrap_or_default();
        out.push((pid, String::from_utf8_lossy(&cmdline).into_owned()));
    }
    out
}

/// True while any process runs the executable at `path` (a [`unique_mock_copy`]).
pub fn image_running(path: &Path) -> bool {
    image_count(path) > 0
}

/// How many processes run the executable at `path` (a [`unique_mock_copy`]).
pub fn image_count(path: &Path) -> usize {
    #[cfg(windows)]
    {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let out = std::process::Command::new(system32("tasklist.exe"))
            .args(["/FI", &format!("IMAGENAME eq {name}"), "/NH", "/FO", "CSV"])
            .output()
            .expect("run tasklist");
        let want = format!("\"{name}\"");
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|row| row.split(',').next() == Some(want.as_str()))
            .count()
    }
    #[cfg(unix)]
    {
        let needle = path.to_string_lossy().into_owned();
        proc_cmdlines()
            .iter()
            .filter(|(_, c)| c.contains(&needle))
            .count()
    }
}

/// Last-resort cleanup for a [`unique_mock_copy`] after a failed assertion.
pub fn force_kill_image(path: &Path) {
    #[cfg(windows)]
    {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let _ = std::process::Command::new(system32("taskkill.exe"))
            .args(["/IM", &name, "/F"])
            .output();
    }
    #[cfg(unix)]
    {
        let needle = path.to_string_lossy().into_owned();
        for (pid, cmdline) in proc_cmdlines() {
            if cmdline.contains(&needle) {
                let _ = std::process::Command::new("/bin/kill")
                    .args(["-9", &pid.to_string()])
                    .output();
            }
        }
    }
}

/// Polls every 100 ms until `alive` turns false or `limit` elapses.
pub async fn gone_within(limit: Duration, mut alive: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        if !alive() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

// ---- store, task and session configuration ------------------------------------------------

pub const ADAPTER: &str = "mock-agent";

/// The mock offers no modes by itself, and a review session starts only in an agent that offers
/// `read-only` or `default`.
pub const REVIEWER_MODES: [&str; 2] = ["--modes", "default,plan"];

thread_local! {
    static OWN_DB: Cell<bool> = const { Cell::new(false) };
}

/// First line of a test of crash recovery: the stores its thread opens create and migrate their
/// own database file.
pub fn migrate_own_db() {
    OWN_DB.set(true);
}

/// Writes the empty, fully migrated database to `path`, so opening the store commits nothing
/// (every commit waits for the disk). It is migrated once per test process and kept in memory.
/// Does nothing after [`migrate_own_db`].
pub fn seed_db(path: &Path) {
    if OWN_DB.get() {
        return;
    }
    static MIGRATED: OnceLock<Vec<u8>> = OnceLock::new();
    let bytes = MIGRATED.get_or_init(|| {
        let dir = TempDir::new("migrated");
        let path = dir.path().join("migrated.db");
        let authority = AuthorityId::local();
        drop(
            Store::open(OpenOptions {
                path: path.clone(),
                authority,
            })
            .unwrap(),
        );
        std::fs::read(path).unwrap()
    });
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// The directories of PATH, on Windows those of the real `git.exe` first: Git for Windows puts a
/// launcher on PATH (`<root>\cmd`, `<root>\bin`) that starts `<root>\mingw64\bin\git.exe`, so
/// each git call of a fixture would start two processes.
pub fn path_dirs() -> Vec<PathBuf> {
    let dirs: Vec<PathBuf> =
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
    if !cfg!(windows) {
        return dirs;
    }
    let real = dirs
        .iter()
        .filter(|d| d.join("git.exe").is_file())
        .filter_map(|d| Some(d.parent()?.join("mingw64").join("bin")))
        .find(|d| d.join("git.exe").is_file());
    real.into_iter().chain(dirs).collect()
}

/// A store and an artifact directory in one temporary "app data" directory, plus one task in
/// `preparing` (T01, T02) that sessions are launched for.
pub struct Env {
    pub store: Arc<Store>,
    pub artifacts: Arc<ArtifactStore>,
    pub project: ProjectId,
    pub task: TaskId,
    /// The agent's working directory (stands in for a worktree; never holds artifacts).
    pub workdir: PathBuf,
    /// Declared last: fields drop in order, so the store is closed before the directory is
    /// removed (an open SQLite file cannot be deleted on Windows).
    pub dir: TempDir,
}

impl Env {
    pub fn new(tag: &str) -> Env {
        let dir = TempDir::new(tag);
        let app_data = dir.path().join("app data");
        let path = app_data.join("事件 store.db");
        seed_db(&path);
        let store = Store::open(OpenOptions {
            path,
            authority: AuthorityId::local(),
        })
        .unwrap();
        let artifacts = ArtifactStore::open(&app_data.join("artifacts")).unwrap();
        let workdir = dir.path().join("工作 tree");
        std::fs::create_dir_all(&workdir).unwrap();
        let env = Env {
            dir,
            store: Arc::new(store),
            artifacts: Arc::new(artifacts),
            project: ProjectId::generate(),
            task: TaskId::generate(),
            workdir,
        };
        let created = EventBody::TaskCreated(TaskCreatedPayload {
            objective: "P3-5b session runtime test".into(),
            state: TaskState::Queued,
            issue_url: None,
            branch: None,
            worktree_path: None,
            adapter_id: None,
            auto_resume_policy: agentdock_core::payload::task::AutoResumePolicy {
                on_quota_reset: false,
                on_rate_limit: false,
            },
        });
        env.append(None, ActorKind::User, created);
        env.task_transition(
            TaskState::Queued,
            TaskState::Preparing,
            TaskTrigger::Scheduled,
            ActorKind::Orchestrator,
        );
        env
    }

    pub fn append(&self, session: Option<&SessionId>, actor: ActorKind, body: EventBody) {
        append_to(
            &self.store,
            &self.project,
            &self.task,
            session,
            actor,
            vec![body],
        )
        .unwrap();
    }

    pub fn task_transition(&self, from: TaskState, to: TaskState, t: TaskTrigger, a: ActorKind) {
        self.append(
            None,
            a,
            EventBody::TaskStateChanged(task_change(from, to, t)),
        );
    }

    /// T04 `preparing → running (session_ready)`: needed before an approval can be blocking.
    pub fn set_running(&self) {
        self.task_transition(
            TaskState::Preparing,
            TaskState::Running,
            TaskTrigger::SessionReady,
            ActorKind::Orchestrator,
        );
    }

    pub fn config(&self, program: PathBuf, scenario: &str, extra: &[&str]) -> SessionConfig {
        let mut args = vec!["--scenario".to_owned(), scenario.to_owned()];
        args.extend(extra.iter().map(|s| (*s).to_owned()));
        SessionConfig {
            task_id: self.task.clone(),
            session_id: SessionId::generate(),
            adapter_id: AdapterId::parse(ADAPTER).unwrap(),
            role: SessionRole::Primary,
            parent_session_id: None,
            command: AgentCommand {
                program,
                args,
                cwd: self.workdir.clone(),
                auth_env_names: vec![],
                extra_env: vec![],
            },
            cwd: self.workdir.clone(),
            limits: OutputLimits::default(),
            on_limit: LimitAction::Truncated,
            redactor: Arc::new(Redactor::new(&[], &[])),
            known_secrets: vec![],
            timeouts: AcpTimeouts {
                initialize: Duration::from_secs(20),
                new_session: Duration::from_secs(20),
                cancel_ack: Duration::from_secs(5),
            },
            supersedes_session_id: None,
            permission_mode: None,
            client_fs: false,
            agent_config_paths: vec![],
            dispatch_gate: None,
        }
    }

    pub fn events(&self) -> Vec<EventEnvelope> {
        all_events(&self.store)
    }

    pub fn session_state(&self, session: &SessionId) -> SessionState {
        self.store
            .sessions_of(&self.task)
            .unwrap()
            .into_iter()
            .find(|s| &s.id == session)
            .expect("session row")
            .state
    }

    /// Waits until the projected session state is `want`.
    pub async fn wait_state(&self, session: &SessionId, want: SessionState, limit: Duration) {
        let deadline = Instant::now() + limit;
        loop {
            let state = self.session_state(session);
            if state == want {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "session stayed {state:?}, wanted {want:?}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

pub fn task_change(
    from: TaskState,
    to: TaskState,
    trigger: TaskTrigger,
) -> TaskStateChangedPayload {
    TaskStateChangedPayload {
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
    }
}

pub fn session_change(
    from: SessionState,
    to: SessionState,
    trigger: SessionTrigger,
) -> SessionStateChangedPayload {
    SessionStateChangedPayload {
        from,
        to,
        trigger,
        turn_id: None,
        stop_reason: None,
        external_session_id: None,
        launch_method: None,
        approval_id: None,
        outcome: None,
        error: None,
    }
}

/// One transaction with `bodies` in order (all with the same actor).
pub fn append_to(
    store: &Store,
    project: &ProjectId,
    task: &TaskId,
    session: Option<&SessionId>,
    actor: ActorKind,
    bodies: Vec<EventBody>,
) -> agentdock_store::Result<()> {
    append_mixed(
        store,
        project,
        task,
        session,
        bodies.into_iter().map(|b| (actor, b)).collect(),
    )
}

/// One transaction with `(actor, body)` pairs in order.
pub fn append_mixed(
    store: &Store,
    project: &ProjectId,
    task: &TaskId,
    session: Option<&SessionId>,
    bodies: Vec<(ActorKind, EventBody)>,
) -> agentdock_store::Result<()> {
    store.transact(|tx| {
        for (kind, body) in &bodies {
            let id = (*kind == ActorKind::Adapter).then(|| ADAPTER.to_owned());
            let now = Timestamp::now();
            let env = EventEnvelope::new_live(
                store.authority().clone(),
                Some(project.clone()),
                Some(task.clone()),
                session.cloned(),
                Actor { kind: *kind, id },
                body,
                Redaction {
                    policy_version: 1,
                    applied_rules: vec![],
                },
                now,
                now,
            );
            tx.append(NewEvent { envelope: env })?;
        }
        Ok(())
    })
}

fn tier_basis(tier: PolicyTier) -> TierBasis {
    TierBasis {
        suggested_tier: tier,
        detector_tier: tier,
        rules_version: "test".into(),
        evidence: vec![],
        evidence_truncated: false,
        listing_truncated: false,
        declaration: DeclarationState {
            status: DeclarationStatus::Absent,
            tier: None,
            sha256: None,
        },
    }
}

/// One user event of a project (no task).
fn append_project_event(store: &Store, project: &ProjectId, body: EventBody) {
    store
        .transact(|tx| {
            let now = Timestamp::now();
            let env = EventEnvelope::new_live(
                store.authority().clone(),
                Some(project.clone()),
                None,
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
            tx.append(NewEvent { envelope: env })?;
            Ok(())
        })
        .unwrap();
}

/// P2-9a `project.registered`, with a confirmed `tier` or without one (which reads as tier 2):
/// what `Store::policy_tier_for_task` reads for the project's tasks.
pub fn register_project(store: &Store, project: &ProjectId, tier: Option<PolicyTier>) {
    let body = EventBody::ProjectRegistered(ProjectRegisteredPayload {
        name: "tier test".into(),
        local_path: format!("C:\\agentdock tier test\\{}", project.as_str()),
        remote_origin: None,
        environment_id: "local".into(),
        default_branch: None,
        policy_tier: tier,
        tier_basis: tier.map(tier_basis),
    });
    append_project_event(store, project, body);
}

/// P2-9a `project.policy_tier_changed` by the user.
pub fn change_tier(store: &Store, project: &ProjectId, from: PolicyTier, to: PolicyTier) {
    let body = EventBody::ProjectPolicyTierChanged(ProjectPolicyTierChangedPayload {
        from,
        to,
        basis: tier_basis(to),
    });
    append_project_event(store, project, body);
}

/// Writes `policy_tier = 9` through a second connection to the store file, past the column's
/// `CHECK (policy_tier BETWEEN 0 AND 4)`: the store's tier read then fails for the project's tasks.
pub fn corrupt_tier(db: &Path, project: &ProjectId) {
    let conn = rusqlite::Connection::open(db).unwrap();
    conn.busy_timeout(Duration::from_secs(10)).unwrap();
    conn.execute_batch("PRAGMA ignore_check_constraints = ON;")
        .unwrap();
    let changed = conn
        .execute(
            "UPDATE projects SET policy_tier = 9 WHERE project_id = ?1",
            [project.as_str()],
        )
        .unwrap();
    assert_eq!(changed, 1, "the project row exists");
}

pub fn all_events(store: &Store) -> Vec<EventEnvelope> {
    store
        .events_after(&AuthorityId::local(), 0, 1_000_000)
        .unwrap()
}

/// Every event the store holds passes the P2-5 projector again in a fresh store (fixture replay
/// keeps `seq` and `recorded_at`).
pub fn assert_replays(store: &Store) {
    let dir = TempDir::new("replay");
    let path = dir.path().join("replay.db");
    seed_db(&path);
    let fresh = Store::open(OpenOptions {
        path,
        authority: AuthorityId::local(),
    })
    .unwrap();
    let events = all_events(store);
    dump_events(&events);
    let (mut seq, mut ty) = (0, String::new());
    let stream = events.into_iter().inspect(|e| {
        seq = e.seq;
        ty = e.event_type.as_str().to_owned();
    });
    fresh
        .replay_fixture_events(stream)
        .unwrap_or_else(|e| panic!("replay of seq {seq} ({ty}) rejected: {e}"));
}

/// With `AGENTDOCK_EVENT_DUMP_DIR` set, writes the stream as one JSONL file there, for
/// `docs/contracts/validate_fixtures.py`'s `run_stream` (schema + transitions.json replay).
fn dump_events(events: &[EventEnvelope]) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let Some(dir) = std::env::var_os("AGENTDOCK_EVENT_DUMP_DIR") else {
        return;
    };
    let name = format!(
        "{}-{}-{}.jsonl",
        std::process::id(),
        N.fetch_add(1, Ordering::SeqCst),
        std::thread::current()
            .name()
            .unwrap_or("t")
            .replace("::", "-"),
    );
    let mut out = String::new();
    for e in events {
        out.push_str(&serde_json::to_string(e).unwrap());
        out.push('\n');
    }
    std::fs::write(std::path::Path::new(&dir).join(name), out).unwrap();
}

/// Session events of `session` only.
pub fn of_session<'a>(evs: &'a [EventEnvelope], session: &SessionId) -> Vec<&'a EventEnvelope> {
    evs.iter()
        .filter(|e| e.session_id.as_ref() == Some(session))
        .collect()
}

pub fn types(evs: &[&EventEnvelope]) -> Vec<String> {
    evs.iter()
        .map(|e| e.event_type.as_str().to_owned())
        .collect()
}

/// `(from, to, trigger)` of every `session.state_changed` in `evs`.
pub fn transitions(evs: &[&EventEnvelope]) -> Vec<(String, String, String)> {
    evs.iter()
        .filter(|e| e.event_type.as_str() == "session.state_changed")
        .map(|e| {
            let p = &e.payload;
            (
                p["from"].as_str().unwrap().to_owned(),
                p["to"].as_str().unwrap().to_owned(),
                p["trigger"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

pub fn last_transition<'a>(evs: &[&'a EventEnvelope]) -> &'a EventEnvelope {
    evs.iter()
        .rev()
        .find(|e| e.event_type.as_str() == "session.state_changed")
        .copied()
        .expect("a state change")
}

pub fn delta_text(evs: &[&EventEnvelope]) -> String {
    evs.iter()
        .filter(|e| e.event_type.as_str() == "session.message_delta")
        .map(|e| e.payload["content"]["text"].as_str().unwrap().to_owned())
        .collect()
}

pub fn t(from: &str, to: &str, trigger: &str) -> (String, String, String) {
    (from.to_owned(), to.to_owned(), trigger.to_owned())
}

// ---- fake permission handler --------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Records calls; writes nothing and never answers.
    Passive,
    /// Writes what P4-3 would (approval.requested + S10 + T12; approval.resolved{cancelled} +
    /// T17; S16 / S23 and the approval events of §5A rows A2, A4, C3, C4) so a real session can
    /// sit in `awaiting_permission`.
    Recording,
    /// Answers the first `allow_once` option at once, writing nothing (test shortcut only).
    Allow,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Call {
    Permission { tool_call: serde_json::Value },
    TurnCancel,
    SessionClosed(CloseReason),
}

pub struct FakeHandler {
    pub mode: Mode,
    store: Arc<Store>,
    pub calls: Mutex<Vec<Call>>,
    /// Sleep inside `on_turn_cancel` (between the two recorded instants).
    pub cancel_sleep: Duration,
    pub cancel_window: Mutex<Option<(Instant, Instant)>>,
    /// Sleep inside `on_session_closed` before it returns.
    pub close_delay: Duration,
    pub closed_returned_at: Mutex<Option<Instant>>,
    /// Set by the test after launch: `on_session_closed` records whether `unexpected_close` was
    /// still `None` when it returned.
    pub unexpected_probe: Mutex<Option<watch::Receiver<Option<CloseReason>>>>,
    pub unexpected_none_at_return: Mutex<Option<bool>>,
    /// What `on_turn_cancel` saw in the store: message deltas of the session when it started and
    /// when it finished, and whether a `turn_ended` was already written when it finished.
    pub cancel_probe: Mutex<Option<(usize, usize, bool)>>,
    open: Mutex<Option<(ApprovalId, PermissionTicket, Arc<AcpConnection>)>>,
}

impl FakeHandler {
    pub fn new(mode: Mode, store: &Arc<Store>) -> Arc<FakeHandler> {
        Self::with_delays(mode, store, Duration::ZERO, Duration::ZERO)
    }

    pub fn with_delays(
        mode: Mode,
        store: &Arc<Store>,
        cancel_sleep: Duration,
        close_delay: Duration,
    ) -> Arc<FakeHandler> {
        Arc::new(FakeHandler {
            mode,
            store: Arc::clone(store),
            calls: Mutex::new(vec![]),
            cancel_sleep,
            cancel_window: Mutex::new(None),
            close_delay,
            closed_returned_at: Mutex::new(None),
            unexpected_probe: Mutex::new(None),
            unexpected_none_at_return: Mutex::new(None),
            cancel_probe: Mutex::new(None),
            open: Mutex::new(None),
        })
    }

    pub fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    pub fn count(&self, f: impl Fn(&Call) -> bool) -> usize {
        self.calls().iter().filter(|c| f(c)).count()
    }

    fn record(&self, call: Call) {
        self.calls.lock().unwrap().push(call);
    }

    fn routing(&self, session: &SessionId) -> (ProjectId, TaskId) {
        let info = self.store.session_info(session).unwrap().unwrap();
        (info.project_id, info.task_id)
    }

    /// (deltas of the session, a `turn_ended` was written) as the store has them now.
    fn turn_probe(&self, session: &SessionId) -> (usize, bool) {
        let evs = all_events(&self.store);
        let ses = of_session(&evs, session);
        let deltas = ses
            .iter()
            .filter(|e| e.event_type.as_str() == "session.message_delta")
            .count();
        let ended = ses.iter().any(|e| e.payload["trigger"] == "turn_ended");
        (deltas, ended)
    }

    /// approval.requested + S10 + T12 (P4-3 §5 step 3.5), all actor adapter. Like P4-3's
    /// session guard (§5A row C5), a request for a session that is not `active` is refused.
    fn record_permission(&self, ctx: &PermissionContext) {
        let info = self.store.session_info(&ctx.session_id).unwrap().unwrap();
        if info.state != SessionState::Active {
            let _ = ctx
                .connection
                .respond_permission(ctx.ticket, PermissionDecision::Cancelled);
            return;
        }
        let (project, task) = (info.project_id, info.task_id);
        let tool_call_id = ctx.tool_call["toolCallId"]
            .as_str()
            .unwrap_or("call")
            .to_owned();
        let title = ctx.tool_call["title"].as_str().unwrap_or("tool").to_owned();
        let approval = ApprovalId::generate();
        let options = ctx
            .options
            .iter()
            .filter_map(|o| {
                let kind = match o.kind {
                    PermissionKind::AllowOnce => AcpPermissionOptionKind::AllowOnce,
                    PermissionKind::AllowAlways => AcpPermissionOptionKind::AllowAlways,
                    PermissionKind::RejectOnce => AcpPermissionOptionKind::RejectOnce,
                    PermissionKind::RejectAlways => AcpPermissionOptionKind::RejectAlways,
                    PermissionKind::Unknown => return None,
                };
                Some(AcpPermissionOption {
                    option_id: o.option_id.clone(),
                    kind,
                    name: None,
                })
            })
            .collect();
        let requested = EventBody::ApprovalRequested(ApprovalRequestedPayload {
            approval_id: approval.clone(),
            source: ApprovalSource::AcpPermission,
            operation_kind: "tool_call".into(),
            classified_kind: Some(PolicyClass::Command),
            operation_fingerprint: acp_permission_fingerprint(&tool_call_id, &title),
            operation_id: None,
            title,
            scope: ApprovalScope::Once,
            return_state: Some(ApprovalReturnState::Running),
            acp: Some(AcpPermissionContext {
                tool_call_id,
                options,
            }),
            expires_at: None,
            request_kind: None,
        });
        let mut s10 = session_change(
            SessionState::Active,
            SessionState::AwaitingPermission,
            SessionTrigger::PermissionRequested,
        );
        s10.approval_id = Some(approval.clone());
        let mut t12 = task_change(
            TaskState::Running,
            TaskState::AwaitingApproval,
            TaskTrigger::ApprovalRequested,
        );
        t12.approval_id = Some(approval.clone());
        t12.return_state = Some(ApprovalReturnState::Running);
        append_to(
            &self.store,
            &project,
            &task,
            Some(&ctx.session_id),
            ActorKind::Adapter,
            vec![
                requested,
                EventBody::SessionStateChanged(s10),
                EventBody::TaskStateChanged(t12),
            ],
        )
        .unwrap();
        *self.open.lock().unwrap() = Some((approval, ctx.ticket, Arc::clone(&ctx.connection)));
    }

    /// §5A row C2 steps 1–2: approval.resolved{cancelled} + T17 (actor user), then answer.
    fn cancel_open(&self, session: &SessionId) {
        let Some((approval, ticket, conn)) = self.open.lock().unwrap().take() else {
            return;
        };
        let (project, task) = self.routing(session);
        let resolved = EventBody::ApprovalResolved(ApprovalResolvedPayload {
            approval_id: approval.clone(),
            state: ResolvedState::Cancelled,
            scope: None,
            policy_rule_id: None,
            refusal: None,
            acp_outcome: Some(AcpOutcome {
                outcome: AcpOutcomeKind::Cancelled,
                option_id: None,
            }),
        });
        let mut t17 = task_change(
            TaskState::AwaitingApproval,
            TaskState::Running,
            TaskTrigger::ApprovalResolved,
        );
        t17.approval_id = Some(approval);
        append_to(
            &self.store,
            &project,
            &task,
            Some(session),
            ActorKind::User,
            vec![resolved, EventBody::TaskStateChanged(t17)],
        )
        .unwrap();
        let _ = conn.respond_permission(ticket, PermissionDecision::Cancelled);
    }

    /// §5A rows A2 / C3 (process exit, shutdown) and A4 / C4 (protocol error).
    fn record_close(&self, session: &SessionId, reason: &CloseReason) {
        let info = self.store.session_info(session).unwrap().unwrap();
        if info.state != SessionState::AwaitingPermission {
            return;
        }
        let protocol = matches!(
            reason,
            CloseReason::ProtocolError(_) | CloseReason::LineTooLong
        );
        let mut bodies: Vec<(ActorKind, EventBody)> = vec![];
        let pending = info.pending_approval.clone();
        let resolve = |state: ResolvedState, acp: Option<AcpOutcome>, id: &ApprovalId| {
            EventBody::ApprovalResolved(ApprovalResolvedPayload {
                approval_id: id.clone(),
                state,
                scope: None,
                policy_rule_id: None,
                refusal: None,
                acp_outcome: acp,
            })
        };
        let t20 = |reason: InterruptionReason, id: &ApprovalId| {
            let mut p = task_change(
                TaskState::AwaitingApproval,
                TaskState::Interrupted,
                TaskTrigger::Interruption,
            );
            p.approval_id = Some(id.clone());
            p.interruption = Some(Interruption {
                reason,
                phase: ResumePhase::Running,
                detail: None,
                retry_hint: None,
                auto_resume_armed: false,
                summary_id: None,
                open_operation_ids: None,
            });
            EventBody::TaskStateChanged(p)
        };
        if protocol {
            let cancelled = Some(AcpOutcome {
                outcome: AcpOutcomeKind::Cancelled,
                option_id: None,
            });
            if let Some(id) = &pending {
                bodies.push((
                    ActorKind::Orchestrator,
                    resolve(ResolvedState::Cancelled, cancelled, id),
                ));
            }
            let mut s23 = session_change(
                SessionState::AwaitingPermission,
                SessionState::Failed,
                SessionTrigger::ProtocolError,
            );
            s23.outcome = Some(SessionOutcome::Failed);
            bodies.push((ActorKind::Orchestrator, EventBody::SessionStateChanged(s23)));
            if let Some(id) = &pending {
                bodies.push((
                    ActorKind::Orchestrator,
                    t20(InterruptionReason::SessionUnavailable, id),
                ));
            }
        } else {
            let s16 = session_change(
                SessionState::AwaitingPermission,
                SessionState::Disconnected,
                SessionTrigger::ProcessExited,
            );
            bodies.push((ActorKind::Adapter, EventBody::SessionStateChanged(s16)));
            if let Some(id) = &pending {
                bodies.push((
                    ActorKind::Orchestrator,
                    resolve(ResolvedState::Invalidated, None, id),
                ));
                bodies.push((
                    ActorKind::Adapter,
                    t20(InterruptionReason::AdapterDisconnected, id),
                ));
            }
        }
        append_mixed(
            &self.store,
            &info.project_id,
            &info.task_id,
            Some(session),
            bodies,
        )
        .unwrap();
        self.open.lock().unwrap().take();
    }
}

impl PermissionHandler for FakeHandler {
    fn on_permission(&self, ctx: PermissionContext) -> BoxFut<'_> {
        Box::pin(async move {
            self.record(Call::Permission {
                tool_call: ctx.tool_call.clone(),
            });
            match self.mode {
                Mode::Passive => {}
                Mode::Recording => self.record_permission(&ctx),
                Mode::Allow => {
                    let allow = ctx
                        .options
                        .iter()
                        .find(|o| o.kind == PermissionKind::AllowOnce)
                        .map(|o| o.option_id.clone())
                        .expect("an allow_once option");
                    ctx.connection
                        .respond_permission(
                            ctx.ticket,
                            PermissionDecision::Selected { option_id: allow },
                        )
                        .unwrap();
                }
            }
        })
    }

    fn on_turn_cancel(&self, session_id: SessionId) -> BoxFut<'_> {
        Box::pin(async move {
            self.record(Call::TurnCancel);
            let start = Instant::now();
            let (before, _) = self.turn_probe(&session_id);
            if self.mode == Mode::Recording {
                self.cancel_open(&session_id);
            }
            tokio::time::sleep(self.cancel_sleep).await;
            let (after, ended) = self.turn_probe(&session_id);
            *self.cancel_probe.lock().unwrap() = Some((before, after, ended));
            *self.cancel_window.lock().unwrap() = Some((start, Instant::now()));
        })
    }

    fn on_session_closed(&self, session_id: SessionId, reason: CloseReason) -> BoxFut<'_> {
        Box::pin(async move {
            self.record(Call::SessionClosed(reason.clone()));
            if self.mode == Mode::Recording {
                self.record_close(&session_id, &reason);
            }
            tokio::time::sleep(self.close_delay).await;
            let probe = self.unexpected_probe.lock().unwrap().clone();
            if let Some(rx) = probe {
                *self.unexpected_none_at_return.lock().unwrap() = Some(rx.borrow().is_none());
            }
            *self.closed_returned_at.lock().unwrap() = Some(Instant::now());
        })
    }
}

/// Applied redaction rules of every event, as one set.
pub fn applied_rules(evs: &[&EventEnvelope]) -> BTreeSet<String> {
    evs.iter()
        .flat_map(|e| e.redaction.applied_rules.iter().cloned())
        .collect()
}
pub mod pr_fx;
pub mod task_fx;
