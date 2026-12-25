//! Dogfood metrics (P9-2a, issue #51): a read-only summary of the event log and an export to a
//! file the user names. IPC-only values: `format` and the codes of [`DogfoodError`] plus
//! `starting` / `startup_failed` / `internal` (`src-tauri/tests/fixtures/ipc/dogfood.json`).
//! Argument keys are camelCase (`confirmInsideRepo`).
//!
//! Safety boundary, decided here and not in the screen: the export never overwrites a file, and a
//! target inside a repository needs `confirm_inside_repo`. The metrics hold untrusted text, so
//! they are redacted once more and escaped (`agentdock_core::metrics`) before they are written.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use agentdock_core::metrics::{
    decode_events, one_line_redacted, run_metrics, task_metrics, to_csv, to_markdown, RunSummary,
    TaskMetrics,
};
use agentdock_core::redact::Redactor;
use agentdock_core::{EventBody, EventEnvelope};
use agentdock_policy::path_scope::lexical::{lexical_check, LexicalResult};
use agentdock_policy::path_scope::{DenyReason, PathIntent, ScopeDecision, WorkspaceScope};
use agentdock_store::Store;

use crate::commands::{when_ready, IpcError};
use crate::state::AppState;

const MAX_PATH_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DogfoodError {
    #[error("the export format must be markdown or csv")]
    BadFormat,
    #[error("the export needs the full path of a new .md or .csv file")]
    BadPath,
    #[error("the folder of the export file does not exist")]
    FolderMissing,
    #[error("the export file would be inside a repository")]
    InsideRepo,
    #[error("a file or folder with this name already exists")]
    FileExists,
    #[error("the export file could not be written")]
    WriteFailed,
    #[error("the event log could not be read")]
    ReadFailed,
}

impl DogfoodError {
    /// The stable IPC code (exhaustive `match`).
    pub fn code(self) -> &'static str {
        match self {
            Self::BadFormat => "dogfood_bad_format",
            Self::BadPath => "dogfood_bad_path",
            Self::FolderMissing => "dogfood_folder_missing",
            Self::InsideRepo => "dogfood_inside_repo",
            Self::FileExists => "dogfood_file_exists",
            Self::WriteFailed => "dogfood_write_failed",
            Self::ReadFailed => "dogfood_read_failed",
        }
    }
}

impl From<DogfoodError> for IpcError {
    fn from(err: DogfoodError) -> Self {
        Self {
            code: err.code().to_owned(),
            message: err.to_string(),
        }
    }
}

/// `format` as the frontend sends it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Markdown,
    Csv,
}

impl Format {
    const ALL: [Self; 2] = [Self::Markdown, Self::Csv];

    fn wire(self) -> &'static str {
        match self {
            Self::Markdown => "markdown",
            Self::Csv => "csv",
        }
    }

    fn extension(self) -> &'static str {
        match self {
            Self::Markdown => "md",
            Self::Csv => "csv",
        }
    }
}

/// The run summary over every task of this data directory.
#[tauri::command]
pub async fn dogfood_summary(state: tauri::State<'_, AppState>) -> Result<RunSummary, IpcError> {
    dogfood_summary_in(&state).await
}

/// Body of `dogfood_summary`.
pub(crate) async fn dogfood_summary_in(state: &AppState) -> Result<RunSummary, IpcError> {
    let ready = state.ready()?;
    when_ready(state, move || {
        let (tasks, unmeasured) = collect(&ready.store, &ready.redactor)?;
        Ok(summarize(&tasks, unmeasured))
    })
    .await
}

/// Writes the metrics to a new file at `path`. `confirm_inside_repo` is the user's answer after
/// `dogfood_inside_repo`.
#[tauri::command]
pub async fn dogfood_export(
    state: tauri::State<'_, AppState>,
    format: String,
    path: String,
    confirm_inside_repo: bool,
) -> Result<(), IpcError> {
    dogfood_export_in(&state, format, path, confirm_inside_repo).await
}

/// Body of `dogfood_export`.
pub(crate) async fn dogfood_export_in(
    state: &AppState,
    format: String,
    path: String,
    confirm_inside_repo: bool,
) -> Result<(), IpcError> {
    let ready = state.ready()?;
    when_ready(state, move || {
        let format = Format::ALL
            .into_iter()
            .find(|f| f.wire() == format)
            .ok_or(DogfoodError::BadFormat)?;
        let target = export_target(&path, format)?;
        if !confirm_inside_repo && inside_repository(&ready.store, &target)? {
            return Err(DogfoodError::InsideRepo.into());
        }
        let (tasks, unmeasured) = collect(&ready.store, &ready.redactor)?;
        let text = match format {
            Format::Markdown => to_markdown(&tasks, &summarize(&tasks, unmeasured)),
            // Without the byte order mark Excel reads the file in the local code page.
            Format::Csv => format!("\u{FEFF}{}", to_csv(&tasks)),
        };
        write_new(&target, &text)?;
        Ok(())
    })
    .await
}

/// The metrics of every task, and how many tasks have a log they cannot be derived from.
fn collect(store: &Store, redactor: &Redactor) -> Result<(Vec<TaskMetrics>, usize), DogfoodError> {
    let tasks = store.tasks().map_err(|_| DogfoodError::ReadFailed)?;
    measure(
        tasks.iter().map(|task| store.events_of_task(&task.id)),
        redactor,
    )
}

/// [`collect`] over the event log of each task.
fn measure(
    logs: impl IntoIterator<Item = agentdock_store::Result<Vec<EventEnvelope>>>,
    redactor: &Redactor,
) -> Result<(Vec<TaskMetrics>, usize), DogfoodError> {
    let mut metrics = Vec::new();
    let mut unmeasured = 0;
    for log in logs {
        let mut events = decode_events(log.map_err(|_| DogfoodError::ReadFailed)?);
        // Before `task_metrics` shortens the objective: half a token no longer matches a rule.
        for (_, body) in &mut events {
            redact_texts(body, redactor);
        }
        match task_metrics(&events) {
            Some(m) => metrics.push(m),
            None => unmeasured += 1,
        }
    }
    Ok((metrics, unmeasured))
}

/// Redacts again (older rules may have missed something) every free text the metrics copy.
fn redact_texts(body: &mut EventBody, redactor: &Redactor) {
    let clean = |text: &mut String| *text = one_line_redacted(text, redactor);
    match body {
        EventBody::TaskCreated(p) => {
            clean(&mut p.objective);
            p.issue_url.iter_mut().for_each(clean);
        }
        EventBody::UsageReported(p) => {
            p.usage.cost.iter_mut().for_each(|c| clean(&mut c.unit));
        }
        _ => {}
    }
}

fn summarize(tasks: &[TaskMetrics], unmeasured: usize) -> RunSummary {
    let mut summary = run_metrics(tasks);
    summary.gate8.no_integrity_errors &= unmeasured == 0;
    summary
}

/// The file to create: an absolute local path in an existing folder, with the extension of
/// `format` so untrusted text never lands in a file another program would run. The folder is
/// canonical, so a link or another spelling cannot hide a repository.
fn export_target(typed: &str, format: Format) -> Result<PathBuf, DogfoodError> {
    let typed = typed.trim();
    // Before any file system call: opening a UNC or device path could send credentials.
    if typed.len() > MAX_PATH_BYTES
        || matches!(lexical_check(typed, cfg!(windows)), LexicalResult::Deny(_))
    {
        return Err(DogfoodError::BadPath);
    }
    let path = Path::new(typed);
    let extension = path.extension().and_then(|e| e.to_str());
    if !path.is_absolute() || !extension.is_some_and(|e| e.eq_ignore_ascii_case(format.extension()))
    {
        return Err(DogfoodError::BadPath);
    }
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(DogfoodError::BadPath);
    };
    let scope = WorkspaceScope::new(&[parent.to_path_buf()]).map_err(|reason| match reason {
        DenyReason::RootMissing => DogfoodError::FolderMissing,
        _ => DogfoodError::BadPath,
    })?;
    let folder = scope.roots().first().ok_or(DogfoodError::BadPath)?;
    let file = folder.join(name);
    match scope.check(
        file.to_str().ok_or(DogfoodError::BadPath)?,
        None,
        PathIntent::Write,
    ) {
        ScopeDecision::Allow(p) => Ok(p.as_path().to_path_buf()),
        ScopeDecision::Ask(_) | ScopeDecision::Deny(_) => Err(DogfoodError::BadPath),
    }
}

/// `true` inside a registered project, and below any folder with a `.git`: that covers the task
/// worktrees next to a project and repositories AgentDock does not know.
fn inside_repository(store: &Store, target: &Path) -> Result<bool, DogfoodError> {
    if target
        .ancestors()
        .any(|dir| std::fs::symlink_metadata(dir.join(".git")).is_ok())
    {
        return Ok(true);
    }
    let text = target.to_str().ok_or(DogfoodError::BadPath)?;
    let projects = store.projects().map_err(|_| DogfoodError::ReadFailed)?;
    Ok(projects.iter().any(|project| {
        let root = PathBuf::from(&project.local_path);
        match WorkspaceScope::new(std::slice::from_ref(&root)) {
            Ok(scope) => !matches!(
                scope.check(text, None, PathIntent::Write),
                ScopeDecision::Deny(DenyReason::OutsideRoots | DenyReason::ResolvesOutsideRoots)
            ),
            // A folder that is gone holds nothing; one that cannot be read might.
            Err(_) => !matches!(root.try_exists(), Ok(false)),
        }
    }))
}

/// `create_new`: never replaces a file and never follows a link at the target.
fn write_new(target: &Path, text: &str) -> Result<(), DogfoodError> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => DogfoodError::FileExists,
            // Windows reports an existing folder as "access denied".
            _ if target.symlink_metadata().is_ok() => DogfoodError::FileExists,
            _ => DogfoodError::WriteFailed,
        })?;
    let written = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    written.map_err(|_| {
        // Only this call created the file, so the half-written one is ours to remove.
        let _ = std::fs::remove_file(target);
        DogfoodError::WriteFailed
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agentdock_core::payload::task::AutoResumePolicy;
    use agentdock_core::payload::{EmptyPayload, ProjectRegisteredPayload, TaskCreatedPayload};
    use agentdock_core::{Actor, ActorKind, ProjectId, Redaction, TaskId, TaskState, Timestamp};
    use agentdock_store::NewEvent;
    use std::collections::BTreeSet;
    use std::sync::Arc;
    use tauri::async_runtime::block_on;

    const ALL_ERRORS: [DogfoodError; 7] = [
        DogfoodError::BadFormat,
        DogfoodError::BadPath,
        DogfoodError::FolderMissing,
        DogfoodError::InsideRepo,
        DogfoodError::FileExists,
        DogfoodError::WriteFailed,
        DogfoodError::ReadFailed,
    ];

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!("../../tests/fixtures/ipc/dogfood.json")).unwrap()
    }

    fn strings(value: &serde_json::Value) -> BTreeSet<&str> {
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect()
    }

    /// Removed on drop. Declare it before the state: the state then drops first and closes the
    /// database, which Windows would not delete while it is open.
    struct TempDir(PathBuf);

    impl std::ops::Deref for TempDir {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            // A virus scanner can hold a new file open for a moment.
            let removed = (0..50).any(|_| {
                std::fs::remove_dir_all(&self.0).is_ok() || {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    false
                }
            });
            assert!(
                removed || std::thread::panicking(),
                "left behind: {:?}",
                self.0
            );
        }
    }

    fn temp_dir(tag: &str) -> TempDir {
        let dir = std::env::temp_dir().join(format!(
            "agent dock 測試-dogfood-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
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

    fn append(state: &AppState, project: &ProjectId, task: Option<&TaskId>, body: &EventBody) {
        let store = &state.ready().unwrap().store;
        let now = Timestamp::now();
        let envelope = EventEnvelope::new_live(
            store.authority().clone(),
            Some(project.clone()),
            task.cloned(),
            None,
            Actor {
                kind: ActorKind::User,
                id: None,
            },
            body,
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

    fn register(state: &AppState, folder: &Path) -> ProjectId {
        let project = ProjectId::generate();
        let body = EventBody::ProjectRegistered(ProjectRegisteredPayload {
            name: "p".into(),
            local_path: folder.to_str().unwrap().to_owned(),
            remote_origin: None,
            environment_id: "local".into(),
            default_branch: None,
            policy_tier: None,
            tier_basis: None,
        });
        append(state, &project, None, &body);
        project
    }

    fn create_task(state: &AppState, objective: &str) {
        let body = EventBody::TaskCreated(TaskCreatedPayload {
            objective: objective.to_owned(),
            state: TaskState::Queued,
            issue_url: None,
            branch: None,
            worktree_path: None,
            adapter_id: None,
            auto_resume_policy: AutoResumePolicy {
                on_quota_reset: false,
                on_rate_limit: false,
            },
        });
        append(
            state,
            &ProjectId::generate(),
            Some(&TaskId::generate()),
            &body,
        );
    }

    fn export(state: &AppState, format: &str, path: &Path, confirm: bool) -> Result<(), String> {
        let path = path.to_str().unwrap().to_owned();
        block_on(dogfood_export_in(state, format.into(), path, confirm)).map_err(|e| e.code)
    }

    #[test]
    fn dogfood_values_match_the_fixture() {
        for err in ALL_ERRORS {
            // A new variant fails to compile here until it is listed in ALL_ERRORS.
            match err {
                DogfoodError::BadFormat
                | DogfoodError::BadPath
                | DogfoodError::FolderMissing
                | DogfoodError::InsideRepo
                | DogfoodError::FileExists
                | DogfoodError::WriteFailed
                | DogfoodError::ReadFailed => {}
            }
        }
        let mut codes: BTreeSet<&str> = ALL_ERRORS.iter().map(|e| e.code()).collect();
        assert_eq!(codes.len(), ALL_ERRORS.len());
        codes.extend(["starting", "startup_failed", "internal"]);
        let fixture = fixture();
        assert_eq!(codes, strings(&fixture["error_codes"]));
        let formats: BTreeSet<&str> = Format::ALL.iter().map(|f| f.wire()).collect();
        assert_eq!(formats, strings(&fixture["formats"]));

        let view = RunSummary {
            tasks: 12,
            completed: 10,
            failed: 1,
            cancelled: 1,
            failure_rate: 0.25,
            median_wall_clock_ms: Some(1_800_000),
            p90_wall_clock_ms: Some(5_400_000),
            mean_interventions: 2.5,
            recovery_success_rate: Some(0.5),
            concurrent_peak: 2,
            gate8: agentdock_core::metrics::Gate8 {
                ten_completed: true,
                two_concurrent: true,
                two_test_repairs: false,
                one_app_recovery: true,
                no_integrity_errors: true,
            },
        };
        assert_eq!(serde_json::to_value(view).unwrap(), fixture["view"]);
        let empty = serde_json::to_value(run_metrics(&[])).unwrap();
        assert_eq!(empty, fixture["empty_view"]);
    }

    #[test]
    fn dogfood_is_refused_until_ready() {
        let dir = temp_dir("starting");
        let state = AppState::default();
        let err = block_on(dogfood_summary_in(&state)).unwrap_err();
        assert_eq!(err.code, "starting");
        let file = dir.join("log.md");
        assert_eq!(
            export(&state, "markdown", &file, true),
            Err("starting".into())
        );
        assert!(!file.exists());
    }

    #[test]
    fn dogfood_export_refuses_a_registered_repository_until_confirmed() {
        let dir = temp_dir("repo");
        let state = ready_state(&dir);
        let (repo, sibling) = (dir.join("我的 repo"), dir.join("我的 repo 2"));
        std::fs::create_dir_all(repo.join("notes")).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        let project = register(&state, &repo);
        let refused = Err("dogfood_inside_repo".to_owned());

        let mut inside = vec![repo.join("notes").join("log.md"), repo.join("log.md")];
        inside.push(sibling.join("..").join("我的 repo").join("dots.md"));
        #[cfg(windows)]
        {
            let link = dir.join("link");
            junction::create(&repo, &link).unwrap();
            inside.push(link.join("link.md"));
            let upper = repo.to_str().unwrap().to_uppercase();
            inside.push(PathBuf::from(upper).join("upper.md"));
        }
        for file in &inside {
            assert_eq!(export(&state, "markdown", file, false), refused, "{file:?}");
            assert!(!file.exists(), "a refused export writes nothing: {file:?}");
        }
        assert_eq!(export(&state, "markdown", &inside[0], true), Ok(()));
        assert!(inside[0].exists());
        // Same prefix as the repository's name, but another folder.
        let outside = sibling.join("log.md");
        assert_eq!(export(&state, "markdown", &outside, false), Ok(()));

        // A folder that is gone holds nothing; removing the project lifts the rule.
        std::fs::create_dir_all(dir.join("gone")).unwrap();
        register(&state, &dir.join("gone"));
        std::fs::remove_dir(dir.join("gone")).unwrap();
        let second = sibling.join("second.md");
        assert_eq!(export(&state, "markdown", &second, false), Ok(()));
        // A root that exists but cannot be used as a folder might still be a repository.
        let odd = dir.join("not a folder");
        std::fs::write(&odd, "").unwrap();
        let unreadable = register(&state, &odd);
        let third = sibling.join("third.md");
        assert_eq!(export(&state, "markdown", &third, false), refused);
        assert!(!third.exists());
        assert_eq!(export(&state, "markdown", &third, true), Ok(()));
        let removed = EventBody::ProjectRemoved(EmptyPayload {});
        append(&state, &unreadable, None, &removed);
        let removed = EventBody::ProjectRemoved(EmptyPayload {});
        append(&state, &project, None, &removed);
        let freed = repo.join("freed.md");
        assert_eq!(export(&state, "markdown", &freed, false), Ok(()));
    }

    #[test]
    fn dogfood_export_treats_any_git_folder_as_a_repository() {
        let dir = temp_dir("git");
        let state = ready_state(&dir);
        let tree = dir.join("worktree");
        std::fs::create_dir_all(tree.join("notes")).unwrap();
        std::fs::write(tree.join(".git"), "gitdir: elsewhere").unwrap();
        let file = tree.join("notes").join("log.md");
        let refused = Err("dogfood_inside_repo".to_owned());
        assert_eq!(export(&state, "markdown", &file, false), refused);
        assert!(!file.exists());
        assert_eq!(export(&state, "markdown", &file, true), Ok(()));
    }

    #[test]
    fn dogfood_export_writes_redacted_text() {
        let dir = temp_dir("redacted");
        let state = ready_state(&dir);
        let token = format!("ghp_{}", "0".repeat(36));
        // Written past the redactor on purpose. The token crosses the 80-character cut, and in the
        // second objective an invisible character splits it.
        create_task(&state, &format!("{} {token}", "x".repeat(60)));
        create_task(
            &state,
            &format!("=1+1 {}\u{200B}{}", &token[..8], &token[8..]),
        );
        create_task(&state, &format!("{}\n{}", &token[..8], &token[8..]));
        for (format, name) in [("markdown", "log.md"), ("csv", "log.csv")] {
            let file = dir.join(name);
            assert_eq!(export(&state, format, &file, false), Ok(()));
            let text = std::fs::read_to_string(&file).unwrap();
            assert!(text.contains("xxxxxx"), "{text}");
            assert!(!text.contains("ghp_"), "{text}");
        }
        let csv = std::fs::read_to_string(dir.join("log.csv")).unwrap();
        assert!(
            csv.starts_with('\u{FEFF}'),
            "Excel needs the byte order mark"
        );
        assert!(csv.contains("\"'=1+1 "), "{csv}");
        let summary = block_on(dogfood_summary_in(&state)).unwrap();
        assert_eq!(summary.tasks, 3);
        assert!(summary.gate8.no_integrity_errors);
    }

    #[test]
    fn dogfood_export_never_overwrites_and_checks_the_path() {
        let dir = temp_dir("path");
        let state = ready_state(&dir);
        let taken = dir.join("taken.md");
        std::fs::write(&taken, "mine").unwrap();
        for confirm in [false, true] {
            let got = export(&state, "markdown", &taken, confirm);
            assert_eq!(got, Err("dogfood_file_exists".into()));
        }
        assert_eq!(std::fs::read_to_string(&taken).unwrap(), "mine");

        let folder = dir.join("folder.md");
        std::fs::create_dir(&folder).unwrap();
        let got = export(&state, "markdown", &folder, true);
        assert_eq!(
            got,
            Err("dogfood_file_exists".into()),
            "nothing to do with permissions"
        );

        let code = |format: &str, path: &str| {
            export(&state, format, Path::new(path), true)
                .err()
                .unwrap_or_default()
        };
        let missing = dir.join("nope").join("log.md");
        assert_eq!(
            code("markdown", missing.to_str().unwrap()),
            "dogfood_folder_missing"
        );
        assert!(!dir.join("nope").exists(), "no folder is created");
        let plain = dir.join("log.md");
        let plain = plain.to_str().unwrap();
        for bad in ["", "MARKDOWN", "html"] {
            assert_eq!(code(bad, plain), "dogfood_bad_format");
        }
        let mut bad_paths = vec![
            String::new(),
            "  ".into(),
            "log.md".into(),
            "a/log.md".into(),
        ];
        bad_paths.push(dir.to_str().unwrap().to_owned());
        bad_paths.push(dir.join("run.cmd").to_str().unwrap().to_owned());
        bad_paths.push(format!("{plain}\0"));
        if cfg!(windows) {
            for p in [
                r"\\server\share\log.md",
                r"\\?\C:\log.md",
                r"C:log.md",
                r"\log.md",
            ] {
                bad_paths.push(p.into());
            }
            bad_paths.push(format!("{plain}:stream.md"));
            bad_paths.push(dir.join("NUL.md").to_str().unwrap().to_owned());
        }
        for path in &bad_paths {
            assert_eq!(code("markdown", path), "dogfood_bad_path", "{path:?}");
        }
        assert_eq!(code("csv", plain), "dogfood_bad_path");
        assert!(!Path::new(plain).exists());
        assert_eq!(code("markdown", &format!("  {plain} ")), "");
        assert!(Path::new(plain).exists());
    }

    #[test]
    fn every_copied_text_is_redacted() {
        let redactor = Redactor::new(&[], &[]);
        let token = format!("ghp_{}", "0".repeat(36));
        let mut created = EventBody::TaskCreated(TaskCreatedPayload {
            objective: token.clone(),
            state: TaskState::Queued,
            issue_url: Some(format!("https://example.test/{token}")),
            branch: None,
            worktree_path: None,
            adapter_id: None,
            auto_resume_policy: AutoResumePolicy {
                on_quota_reset: false,
                on_rate_limit: false,
            },
        });
        redact_texts(&mut created, &redactor);
        let EventBody::TaskCreated(created) = created else {
            panic!("the same event type")
        };
        assert_eq!(created.objective, "[REDACTED:github_token]");
        assert_eq!(
            created.issue_url.as_deref(),
            Some("https://example.test/[REDACTED:github_token]")
        );

        let usage = serde_json::json!({"usage": {
            "usage_id": "use_01JDQ001000000000000000001",
            "task_id": "tsk_01JDQ001000000000000000001",
            "session_id": "ses_01JDQ001000000000000000001",
            "source": "provider_reported", "measured_at": "2026-11-17T02:00:00.000Z",
            "reporter": "acp_usage_update", "scope": "cumulative",
            "cost": {"amount": 1, "unit": token, "basis": "reported"}}});
        let mut usage = EventBody::UsageReported(serde_json::from_value(usage).unwrap());
        redact_texts(&mut usage, &redactor);
        let EventBody::UsageReported(usage) = usage else {
            panic!("the same event type")
        };
        assert_eq!(usage.usage.cost.unwrap().unit, "[REDACTED:github_token]");
    }

    #[test]
    fn a_task_without_a_readable_creation_is_counted_as_unmeasured() {
        let redactor = Redactor::new(&[], &[]);
        let (tasks, unmeasured) = measure([Ok(vec![]), Ok(vec![])], &redactor).unwrap();
        assert_eq!((tasks.len(), unmeasured), (0, 2));
    }

    #[test]
    fn a_task_whose_log_cannot_be_measured_is_an_integrity_error() {
        let mut summary = run_metrics(&[]);
        assert!(summary.gate8.no_integrity_errors);
        summary = summarize(&[], 1);
        assert!(!summary.gate8.no_integrity_errors);
    }
}
