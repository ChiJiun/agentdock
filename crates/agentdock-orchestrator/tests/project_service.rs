//! P2-9b §6 `project_service.rs`: `ProjectService` against a temp store and real repositories made
//! with plain git (outside the wrapper under test). Paths contain a space and CJK characters
//! (CONVENTIONS §5); every store is replayed through the projector again (`assert_replays`).

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

use agentdock_core::payload::project::PolicyTier;
use agentdock_core::payload::TaskCreatedPayload;
use agentdock_core::redact::Redactor;
use agentdock_core::{
    ActorKind, AuthorityId, EventBody, ProjectId, TaskId, TaskState, TaskTrigger,
};
use agentdock_integrations::git::GitError;
use agentdock_orchestrator::project_tier::{ProjectTierService, TierError};
use agentdock_orchestrator::projects::{ProjectError, ProjectService, RegisterProject};
use agentdock_orchestrator::TrustGate;
use agentdock_policy::path_scope::lexical::{lexical_check, LexicalResult};
use agentdock_store::{OpenOptions, ProjectRow, Store};
use common::{all_events, append_to, assert_replays, task_change, TempDir};

static GIT_HOME: OnceLock<PathBuf> = OnceLock::new();
/// The global config rewrites `agentdock-test-gh:` to a URL with this password.
const INSTEAD_OF_SECRET: &str = "s3cr3tPassw0rdXYZ";

/// Points git's user configuration at a private directory, once per test process. Nothing writes
/// it afterwards: git of parallel tests reads it.
fn isolate_git_env() {
    GIT_HOME.get_or_init(|| {
        let home = TempDir::new("home");
        let path = home.path().to_path_buf();
        std::mem::forget(home);
        let global = path.join(".gitconfig");
        std::fs::write(
            &global,
            format!(
                "[url \"https:///someone:{INSTEAD_OF_SECRET}@h.example/\"]\n\
                 \tinsteadOf = \"agentdock-test-gh:\"\n"
            ),
        )
        .unwrap();
        for key in ["HOME", "USERPROFILE", "XDG_CONFIG_HOME", "GNUPGHOME"] {
            std::env::set_var(key, &path);
        }
        std::env::set_var("GIT_CONFIG_GLOBAL", &global);
        path
    });
}

fn path_dirs() -> Vec<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect()
}

fn git_ok(dir: &Path, args: &[&str]) {
    let exe = path_dirs()
        .into_iter()
        .map(|d| d.join(if cfg!(windows) { "git.exe" } else { "git" }))
        .find(|c| c.is_absolute() && c.is_file())
        .expect("no git on PATH");
    let out = Command::new(exe)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A repository with one commit on `main`.
fn repo(path: &Path) -> PathBuf {
    std::fs::create_dir_all(path).unwrap();
    git_ok(path, &["init", "-q", "-b", "main"]);
    std::fs::write(path.join("a.txt"), "1\n").unwrap();
    git_ok(path, &["add", "-A"]);
    git_ok(path, &["commit", "-q", "--no-verify", "-m", "init"]);
    path.to_path_buf()
}

fn text(p: &Path) -> String {
    p.to_str().unwrap().to_string()
}

struct Fx {
    service: ProjectService,
    store: Arc<Store>,
    app_data: PathBuf,
    /// Canonical; repositories go here.
    root: PathBuf,
    _dir: TempDir,
}

fn fx(tag: &str) -> Fx {
    isolate_git_env();
    let dir = TempDir::new(tag);
    let root = dunce::canonicalize(dir.path()).unwrap();
    let app_data = root.join("app data");
    std::fs::create_dir_all(&app_data).unwrap();
    let store = Arc::new(
        Store::open(OpenOptions {
            path: app_data.join("事件 store.db"),
            authority: AuthorityId::local(),
        })
        .unwrap(),
    );
    let redactor = Arc::new(Redactor::new(&[], &[]));
    let trust = TrustGate::new(
        app_data.join("workspace-trust.json"),
        app_data.join("trust-rules.json"),
    );
    let tiers = ProjectTierService::new(Arc::clone(&store), Arc::new(trust));
    let service = ProjectService::new(
        Arc::clone(&store),
        redactor,
        app_data.clone(),
        path_dirs(),
        Arc::new(tiers),
    );
    Fx {
        service,
        store,
        app_data,
        root,
        _dir: dir,
    }
}

impl Fx {
    async fn register(&self, path: &str, name: Option<&str>) -> Result<ProjectId, ProjectError> {
        self.service
            .register(RegisterProject {
                path: path.to_string(),
                name: name.map(str::to_string),
                tier: None,
            })
            .await
            .map_err(|e| match e {
                TierError::Project(e) => e,
                other => panic!("no tier was chosen: {other:?}"),
            })
    }

    fn row(&self, id: &ProjectId) -> ProjectRow {
        self.store.project(id).unwrap().unwrap()
    }
}

#[tokio::test]
async fn registers_repo_root_canonical() {
    let f = fx("canonical");
    let repo = repo(&f.root.join("repo 專案"));
    let canonical = text(&repo);
    // Untrimmed, trailing separator, and on Windows a lower-case drive letter.
    let mut typed = format!("  {canonical}{}  ", std::path::MAIN_SEPARATOR);
    if cfg!(windows) {
        typed = typed.replacen(&canonical[..1], &canonical[..1].to_ascii_lowercase(), 1);
    }
    let id = f.register(&typed, None).await.unwrap();

    let row = f.row(&id);
    assert_eq!(row.local_path, canonical);
    assert!(!row.local_path.starts_with(r"\\?\"), "{}", row.local_path);
    assert_eq!(row.name, "repo 專案");
    assert_eq!(row.environment_id, "local");
    assert_eq!(row.policy_tier, PolicyTier::Tier2);
    assert_eq!(row.removed_at, None);
    assert_eq!(f.service.list().unwrap(), vec![row]);

    let evs = all_events(&f.store);
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0].event_type.as_str(), "project.registered");
    assert_eq!(evs[0].actor.kind, ActorKind::User);
    assert_eq!(evs[0].project_id.as_ref(), Some(&id));
    assert_eq!(evs[0].task_id, None);
    assert!(evs[0].payload.get("policy_tier").is_none());

    // The drive letter in another case (Windows) or the same path again is the same project.
    let upper = if cfg!(windows) {
        canonical.replacen(&canonical[..1], &canonical[..1].to_ascii_uppercase(), 1)
    } else {
        canonical.clone()
    };
    let again = f.register(&upper, Some("other")).await;
    assert!(
        matches!(again, Err(ProjectError::AlreadyRegistered)),
        "{again:?}"
    );
    assert_eq!(f.service.list().unwrap().len(), 1);
    assert_replays(&f.store);
}

#[tokio::test]
async fn subfolder_is_not_repo_root() {
    let f = fx("subfolder");
    let repo = repo(&f.root.join("repo"));
    let sub = repo.join("子 dir");
    std::fs::create_dir_all(&sub).unwrap();
    let got = f.register(&text(&sub), None).await;
    assert!(matches!(got, Err(ProjectError::NotRepoRoot)), "{got:?}");
    assert!(all_events(&f.store).is_empty());
}

#[tokio::test]
async fn not_a_repo() {
    let f = fx("not-a-repo");
    let plain = f.root.join("plain 資料夾");
    std::fs::create_dir_all(&plain).unwrap();
    let got = f.register(&text(&plain), None).await;
    assert!(matches!(got, Err(ProjectError::NotRepoRoot)), "{got:?}");
    assert!(all_events(&f.store).is_empty());
}

#[tokio::test]
async fn missing_folder() {
    let f = fx("missing");
    let file = f.root.join("file.txt");
    std::fs::write(&file, "x").unwrap();
    let too_long = format!("{}{}", text(&f.root), "a".repeat(4097));
    for input in [
        text(&f.root.join("沒有 this")),
        text(&file),
        String::new(),
        "   ".to_string(),
        "relative/repo".to_string(),
        too_long,
    ] {
        let got = f.register(&input, None).await;
        assert!(
            matches!(got, Err(ProjectError::NotFound)),
            "{input:?}: {got:?}"
        );
    }
    assert!(all_events(&f.store).is_empty());
}

/// UNC and device inputs must be refused by the lexical rules before `canonicalize` opens them
/// (SMB connection with NTLM credentials, named pipes). None of these needs the network here.
#[tokio::test]
async fn unc_and_device_paths_refused_before_filesystem() {
    let f = fx("unc");
    for input in [
        r"\\server\share\x",
        "//server/share/x",
        r"\\?\UNC\server\share",
        r"\\.\pipe\x",
    ] {
        assert!(
            matches!(lexical_check(input, true), LexicalResult::Deny(_)),
            "{input}"
        );
        let got = f.register(input, None).await;
        assert!(
            matches!(got, Err(ProjectError::NotFound)),
            "{input:?}: {got:?}"
        );
    }

    // Inputs `canonicalize` resolves to a real repository but the lexical rules refuse: only a
    // lexical check that runs first turns them into `NotFound`.
    let repo = text(&repo(&f.root.join("repo")));
    let mut refused = vec![if cfg!(windows) {
        format!(r"{}\..\{}", &repo[..2], &repo[3..])
    } else {
        format!("/..{repo}")
    }];
    if cfg!(windows) {
        refused.push(format!(r"\\?\{repo}"));
    }
    for input in &refused {
        assert_eq!(
            dunce::canonicalize(input).unwrap(),
            Path::new(&repo),
            "{input}"
        );
        assert!(
            matches!(lexical_check(input, cfg!(windows)), LexicalResult::Deny(_)),
            "{input}"
        );
        let got = f.register(input, None).await;
        assert!(
            matches!(got, Err(ProjectError::NotFound)),
            "{input:?}: {got:?}"
        );
    }
    assert!(all_events(&f.store).is_empty());
    f.register(&repo, None).await.unwrap();
}

#[tokio::test]
async fn bad_name_refused() {
    let f = fx("bad-name");
    let repo = text(&repo(&f.root.join("repo")));
    for name in [
        "",
        "   ",
        &"n".repeat(201),
        "a\u{7}b",
        "a\nb",
        "x\u{202E}gpj.exe",
        "\u{2066}x\u{2069}",
        "x\u{200F}",
        "x\u{200E}",
        "x\u{061C}",
        "x\u{7F}",
    ] {
        let got = f.register(&repo, Some(name)).await;
        assert!(
            matches!(got, Err(ProjectError::BadName)),
            "{name:?}: {got:?}"
        );
    }
    let id = f.register(&repo, Some(&"名".repeat(200))).await.unwrap();
    assert_eq!(f.row(&id).name, "名".repeat(200));
}

#[tokio::test]
async fn bidi_folder_name_needs_a_name() {
    let f = fx("bidi-folder");
    let repo = text(&repo(&f.root.join("repo\u{202E}txt.exe")));
    let got = f.register(&repo, None).await;
    assert!(matches!(got, Err(ProjectError::BadName)), "{got:?}");
    let id = f.register(&repo, Some("repo")).await.unwrap();
    assert_eq!(f.row(&id).name, "repo");
}

#[tokio::test]
async fn bare_and_git_dir_shaped_are_not_repo_root() {
    let f = fx("bare");
    let bare = f.root.join("bare.git");
    std::fs::create_dir_all(&bare).unwrap();
    git_ok(&bare, &["init", "-q", "--bare", "-b", "main"]);
    let shaped = f.root.join("shaped");
    std::fs::create_dir_all(&shaped).unwrap();
    std::fs::write(shaped.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    for dir in [&bare, &shaped] {
        let got = f.register(&text(dir), None).await;
        assert!(
            matches!(got, Err(ProjectError::NotRepoRoot)),
            "{dir:?}: {got:?}"
        );
    }
    assert!(all_events(&f.store).is_empty());
}

/// A linked worktree (the shape of AgentDock's own task worktrees, `<repo>.worktrees/<task>`) is
/// not a project of its own.
#[tokio::test]
async fn linked_worktree_is_not_repo_root() {
    let f = fx("linked");
    let repo = repo(&f.root.join("repo"));
    let linked = f.root.join("repo.worktrees").join("t1");
    git_ok(
        &repo,
        &["worktree", "add", "-q", "-b", "t1", &text(&linked)],
    );
    assert!(linked.join(".git").is_file());
    let got = f.register(&text(&linked), None).await;
    assert!(matches!(got, Err(ProjectError::NotRepoRoot)), "{got:?}");
    assert!(all_events(&f.store).is_empty());
    f.register(&text(&repo), None).await.unwrap();
}

#[tokio::test]
async fn default_branch_from_origin_head() {
    let f = fx("origin-head");
    let bare = f.root.join("origin.git");
    std::fs::create_dir_all(&bare).unwrap();
    git_ok(&bare, &["init", "-q", "--bare", "-b", "main"]);
    let seed = repo(&f.root.join("seed"));
    git_ok(&seed, &["push", "-q", &text(&bare), "main"]);
    git_ok(&f.root, &["clone", "-q", &text(&bare), "clone 副本"]);
    let clone = f.root.join("clone 副本");
    // The P5-1 wrapper refuses a repository whose remote is a local path (`UnsafeUrl`).
    let local = f.register(&text(&clone), None).await;
    assert!(
        matches!(
            local,
            Err(ProjectError::Git(GitError::UntrustedRepoConfig(_)))
        ),
        "{local:?}"
    );
    let url = "https://example.invalid/owner/repo.git";
    git_ok(&clone, &["remote", "set-url", "origin", url]);
    let id = f.register(&text(&clone), None).await.unwrap();
    let row = f.row(&id);
    assert_eq!(row.default_branch.as_deref(), Some("main"));
    assert_eq!(row.remote_origin.as_deref(), Some(url));
}

#[tokio::test]
async fn default_branch_absent_without_origin_head() {
    let f = fx("no-origin");
    let repo = text(&repo(&f.root.join("repo")));
    let id = f.register(&repo, None).await.unwrap();
    let row = f.row(&id);
    assert_eq!(row.default_branch, None);
    assert_eq!(row.remote_origin, None);
}

#[tokio::test]
async fn remote_userinfo_stripped() {
    let f = fx("userinfo");
    let repo = repo(&f.root.join("repo"));
    let token = "ghp_0123456789abcdefTOKEN";
    let url = format!("https://someone:{token}@example.invalid/owner/repo.git");
    git_ok(&repo, &["remote", "add", "origin", &url]);
    let id = f.register(&text(&repo), None).await.unwrap();
    assert_eq!(
        f.row(&id).remote_origin.as_deref(),
        Some("https://example.invalid/owner/repo.git")
    );
    for ev in all_events(&f.store) {
        let json = serde_json::to_string(&ev).unwrap();
        assert!(!json.contains(token), "{json}");
        assert!(!json.contains("someone"), "{json}");
    }

    // Only the allow-listed shapes are recorded; anything else is not recorded at all.
    for (n, (remote, want)) in [
        ("https://example.invalid?tok@en/o/r.git", None),
        ("https://evil.example?x@github.com/v/r.git", None),
        ("https://evil.example#@github.com/v/r.git", None),
        ("https://a@b@example.invalid/o/r.git", None),
        ("https://h.example/o/r.git?private_token=abc", None),
        (
            "git@example.invalid:owner/repo.git",
            Some("example.invalid:owner/repo.git"),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let other = self::repo(&f.root.join(format!("other {n}")));
        git_ok(&other, &["remote", "add", "origin", remote]);
        let id = f.register(&text(&other), None).await.unwrap();
        assert_eq!(f.row(&id).remote_origin.as_deref(), want, "{remote}");
    }
}

/// The user's global `insteadOf` rewrites the remote after the repository config was checked;
/// `get-url` returns the rewritten URL, which curl reads as `user:password@host`.
#[tokio::test]
async fn insteadof_rewrite_never_records_credentials() {
    let f = fx("insteadof");
    let repo = repo(&f.root.join("repo"));
    let key = format!("url.https:///someone:{INSTEAD_OF_SECRET}@h.example/.insteadOf");
    git_ok(&repo, &["config", "--global", "--get", &key]);
    git_ok(
        &repo,
        &["remote", "add", "origin", "agentdock-test-gh:o/r.git"],
    );
    let id = f.register(&text(&repo), None).await.unwrap();
    assert_eq!(f.row(&id).remote_origin, None);
    let evs = all_events(&f.store);
    assert_eq!(evs.len(), 1);
    for ev in evs {
        let json = serde_json::to_string(&ev).unwrap();
        assert!(!json.contains(INSTEAD_OF_SECRET), "{json}");
        assert!(!json.contains("someone"), "{json}");
    }
}

#[tokio::test]
async fn nested_and_duplicate_refused() {
    let f = fx("nested");
    let outer = repo(&f.root.join("outer"));
    let inner = repo(&outer.join("inner 內層"));
    let id = f.register(&text(&inner), None).await.unwrap();

    let dup = f.register(&text(&inner), None).await;
    assert!(
        matches!(dup, Err(ProjectError::AlreadyRegistered)),
        "{dup:?}"
    );
    let above = f.register(&text(&outer), None).await;
    assert!(matches!(above, Err(ProjectError::NestedPath)), "{above:?}");
    let below = repo(&inner.join("deeper"));
    let got = f.register(&text(&below), None).await;
    assert!(matches!(got, Err(ProjectError::NestedPath)), "{got:?}");
    let in_app_data = repo(&f.app_data.join("repo"));
    let got = f.register(&text(&in_app_data), None).await;
    assert!(matches!(got, Err(ProjectError::NestedPath)), "{got:?}");
    let app_data_itself = f.register(&text(&f.app_data), None).await;
    assert!(app_data_itself.is_err(), "{app_data_itself:?}");
    assert_eq!(all_events(&f.store).len(), 1);

    // After the project is removed, its parent and the same folder register again.
    f.service.remove(&id).await.unwrap();
    f.register(&text(&outer), None).await.unwrap();
    assert!(std::fs::metadata(inner.join("a.txt")).is_ok());
    assert_replays(&f.store);
}

#[tokio::test]
async fn remove_refused_with_open_task() {
    let f = fx("open-task");
    let repo = text(&repo(&f.root.join("repo")));
    let id = f.register(&repo, None).await.unwrap();
    let task = TaskId::generate();
    let created = EventBody::TaskCreated(TaskCreatedPayload {
        objective: "P2-9b open task".into(),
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
    append_to(&f.store, &id, &task, None, ActorKind::User, vec![created]).unwrap();

    let got = f.service.remove(&id).await;
    assert!(matches!(got, Err(ProjectError::HasOpenTasks)), "{got:?}");
    assert_eq!(f.service.list().unwrap().len(), 1);

    let cancel = EventBody::TaskStateChanged(task_change(
        TaskState::Queued,
        TaskState::Cancelled,
        TaskTrigger::UserCancel,
    ));
    append_to(&f.store, &id, &task, None, ActorKind::User, vec![cancel]).unwrap();
    f.service.remove(&id).await.unwrap();
    assert!(f.service.list().unwrap().is_empty());
    assert!(f.row(&id).removed_at.is_some());
    let last = all_events(&f.store).pop().unwrap();
    assert_eq!(last.event_type.as_str(), "project.removed");
    assert_eq!(last.actor.kind, ActorKind::User);
    assert!(
        Path::new(&repo).join("a.txt").is_file(),
        "remove touches no file"
    );

    let again = f.service.remove(&id).await;
    assert!(
        matches!(again, Err(ProjectError::UnknownProject)),
        "{again:?}"
    );
    let unknown = f.service.remove(&ProjectId::generate()).await;
    assert!(
        matches!(unknown, Err(ProjectError::UnknownProject)),
        "{unknown:?}"
    );
    assert_replays(&f.store);
}
