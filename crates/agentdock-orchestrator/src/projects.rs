//! Project registry service (P2-9b): registers a Git working tree's top level as a project and
//! forgets it again, only through `project.registered` / `project.removed` events (actor `user`).
//! Nothing on disk is created, changed or deleted.
//!
//! A registration records the policy tier the user confirmed ([`RegisterProject::tier`]). Without
//! one, a path whose removed project had a tier above the default keeps that tier (P2-10b).
//!
//! The folder is canonicalized as P5-2 does (`WorktreeManager::top_level`): the typed path and
//! `git rev-parse --show-toplevel` are both resolved with `dunce::canonicalize` (through
//! [`WorkspaceScope::new`]) and must be the same path, so `c:\Repo\`, `C:\repo` and an 8.3 name
//! of one folder are one project.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use agentdock_core::payload::project::{
    recordable_remote, EmptyPayload, PolicyTier, ProjectRegisteredPayload,
};
use agentdock_core::redact::{Redactor, REDACTION_POLICY_VERSION};
use agentdock_core::{
    Actor, ActorKind, EventBody, EventEnvelope, ProjectId, Redaction, TaskState, Timestamp,
};
use agentdock_integrations::git::{Git, GitError, TIMEOUT_DEFAULT};
use agentdock_policy::path_scope::lexical::{lexical_check, LexicalResult};
use agentdock_policy::path_scope::{PathIntent, ScopeDecision, ScopedPath, WorkspaceScope};
use agentdock_store::{NewEvent, ProjectRow, Store, Tx};

use crate::project_tier::{
    check_lowering, registration_floor, ConfirmedTier, ProjectTierService, RecordedBasis, TierError,
};

/// The empty hooks directory the P5-1 wrapper points `core.hooksPath` at (as the desktop
/// commands use), under the app data directory.
const HOOKS_DIR: &str = "git-empty-hooks";
const MAX_PATH_BYTES: usize = 4096;
const MAX_NAME_CHARS: usize = 200;
/// Payload limits of `ProjectRegisteredPayload`; a longer value is not recorded.
const MAX_REMOTE_CHARS: usize = 2048;
const MAX_BRANCH_CHARS: usize = 256;

pub struct RegisterProject {
    pub path: String,
    pub name: Option<String>,
    /// The tier the user chose after [`ProjectTierService::preview`] of the same folder.
    pub tier: Option<ConfirmedTier>,
}

#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error("the folder does not exist or cannot be read")]
    NotFound,
    #[error("the folder is not the top level of a Git working tree")]
    NotRepoRoot,
    #[error("this folder is already registered")]
    AlreadyRegistered,
    #[error("the folder is inside the app data directory or another registered project")]
    NestedPath,
    #[error("project not found")]
    UnknownProject,
    #[error("the project still has tasks that are not finished")]
    HasOpenTasks,
    #[error("invalid name")]
    BadName,
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    Store(#[from] agentdock_store::Error),
}

pub struct ProjectService {
    store: Arc<Store>,
    redactor: Arc<Redactor>,
    data_dir: PathBuf,
    /// Where git is looked for on each registration (P5-1 discovery, no git path setting yet).
    path_dirs: Vec<PathBuf>,
    tiers: Arc<ProjectTierService>,
}

/// A folder as typed, resolved to what a registration records.
pub(crate) struct Folder {
    pub(crate) path: PathBuf,
    scoped: ScopedPath,
    /// `path` as text.
    pub(crate) local_path: String,
}

/// Blocking file I/O; reads no Git data.
pub(crate) fn resolve_folder(input: &str) -> Result<Folder, ProjectError> {
    let typed = input.trim();
    if typed.is_empty() || typed.len() > MAX_PATH_BYTES {
        return Err(ProjectError::NotFound);
    }
    // Safety boundary: `canonicalize` opens a UNC or device path (SMB with NTLM credentials,
    // named pipes) before any later check could refuse it.
    if matches!(lexical_check(typed, cfg!(windows)), LexicalResult::Deny(_)) {
        return Err(ProjectError::NotFound);
    }
    let (path, scoped) = canonical_dir(typed).ok_or(ProjectError::NotFound)?;
    let local_path = path.to_str().ok_or(ProjectError::NotFound)?.to_owned();
    if local_path.len() > MAX_PATH_BYTES {
        return Err(ProjectError::NotFound);
    }
    Ok(Folder {
        path,
        scoped,
        local_path,
    })
}

impl ProjectService {
    /// Reads nothing and writes no event at construction.
    pub fn new(
        store: Arc<Store>,
        redactor: Arc<Redactor>,
        data_dir: PathBuf,
        path_dirs: Vec<PathBuf>,
        tiers: Arc<ProjectTierService>,
    ) -> Self {
        Self {
            store,
            redactor,
            data_dir,
            path_dirs,
            tiers,
        }
    }

    /// Without `req.tier` only [`TierError::Project`] and [`TierError::Store`] can occur.
    pub async fn register(&self, req: RegisterProject) -> Result<ProjectId, TierError> {
        let Folder {
            path: folder,
            scoped,
            local_path,
        } = resolve_folder(&req.path)?;
        let name = match req.name.as_deref().map(str::trim) {
            Some(given) => given.to_owned(),
            None => folder
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default()
                .to_owned(),
        };
        let name = self.redactor.redact_text(&name);
        if !(1..=MAX_NAME_CHARS).contains(&name.value.chars().count())
            || name.value.chars().any(hidden_char)
        {
            return Err(ProjectError::BadName.into());
        }
        let data_dir = canonical_dir(&self.data_dir.to_string_lossy())
            .map_or_else(|| self.data_dir.clone(), |(p, _)| p);
        if folder.starts_with(&data_dir) {
            return Err(ProjectError::NestedPath.into());
        }

        let git = Git::discover(
            None,
            &self.path_dirs,
            self.data_dir.join(HOOKS_DIR),
            Arc::clone(&self.redactor),
        )
        .await
        .map_err(ProjectError::Git)?;
        let top = git
            .run(&scoped, &["rev-parse", "--show-toplevel"], TIMEOUT_DEFAULT)
            .await
            .map_err(not_repo_root)?;
        let top = (top.status == 0)
            .then(|| String::from_utf8(top.stdout).ok())
            .flatten()
            .and_then(|s| canonical_dir(s.trim_end_matches(['\r', '\n'])))
            .map(|(p, _)| p);
        if top.as_deref() != Some(folder.as_path()) {
            return Err(ProjectError::NotRepoRoot.into());
        }
        // A gitfile `.git` is a linked worktree or a submodule (the P5-1 wrapper accepts both
        // shapes): part of another repository, not a project of its own.
        if !std::fs::symlink_metadata(folder.join(".git")).is_ok_and(|m| m.is_dir()) {
            return Err(ProjectError::NotRepoRoot.into());
        }
        let remote = self
            .remote_origin(&git, &scoped)
            .await
            .map_err(not_repo_root)?;
        let default_branch = default_branch(&git, &scoped).await.map_err(not_repo_root)?;

        let mut rules = name.applied;
        let remote_origin = remote.map(|r| {
            rules.extend(r.applied);
            r.value
        });
        let payload = ProjectRegisteredPayload {
            name: name.value,
            local_path: local_path.clone(),
            remote_origin,
            environment_id: "local".to_owned(),
            default_branch,
            policy_tier: None,
            tier_basis: None,
        };
        let applied_rules: Vec<String> = rules.iter().map(|r| r.as_str().to_owned()).collect();
        let mut basis = match &req.tier {
            Some(choice) => Some(self.tiers.confirmed_preview(&local_path, choice).await?),
            None => None,
        };
        let id = ProjectId::generate();
        loop {
            let store = Arc::clone(&self.store);
            let (project, folder, choice) = (id.clone(), folder.clone(), req.tier.clone());
            let (payload, rules, known) = (payload.clone(), applied_rules.clone(), basis.clone());
            let registered = blocking(move || {
                store.transact(|tx| {
                    let choice = choice.as_ref();
                    let out = register_in_tx(
                        tx, &store, &project, &folder, payload, rules, choice, known,
                    );
                    Ok(out)
                })?
            })
            .await??;
            match registered {
                Registered::Done => return Ok(id),
                // At most once: the next round has a basis.
                Registered::NeedsBasis => basis = Some(self.tiers.fresh_basis(&local_path).await?),
            }
        }
    }

    /// Live projects, ordered by name.
    pub fn list(&self) -> Result<Vec<ProjectRow>, ProjectError> {
        Ok(self.store.projects()?)
    }

    /// Forgets the project. Refused while it has a task outside `completed` / `failed` /
    /// `cancelled`. No file or Git data is touched.
    pub async fn remove(&self, project: &ProjectId) -> Result<(), ProjectError> {
        let store = Arc::clone(&self.store);
        let project = project.clone();
        blocking(move || -> Result<(), ProjectError> {
            store.transact(|tx| {
                let live: i64 = tx.sql().query_row(
                    "SELECT COUNT(*) FROM projects WHERE project_id = ?1 AND removed_at IS NULL",
                    [project.as_str()],
                    |r| r.get(0),
                )?;
                if live == 0 {
                    return Ok(Err(ProjectError::UnknownProject));
                }
                let open: i64 = tx.sql().query_row(
                    "SELECT COUNT(*) FROM tasks WHERE project_id = ?1 \
                     AND state NOT IN (?2, ?3, ?4)",
                    [
                        project.as_str(),
                        TaskState::Completed.as_str(),
                        TaskState::Failed.as_str(),
                        TaskState::Cancelled.as_str(),
                    ],
                    |r| r.get(0),
                )?;
                if open > 0 {
                    return Ok(Err(ProjectError::HasOpenTasks));
                }
                let body = EventBody::ProjectRemoved(EmptyPayload {});
                append(&store, tx, &project, &body, Vec::new())?;
                Ok(Ok(()))
            })?
        })
        .await?
    }

    /// `git remote get-url origin` without userinfo, redacted; `None` without an `origin` or when
    /// the URL git resolved (`insteadOf` applied) is not a shape [`recordable_remote`] accepts.
    async fn remote_origin(
        &self,
        git: &Git,
        repo: &ScopedPath,
    ) -> Result<Option<agentdock_core::redact::Redacted<String>>, GitError> {
        let out = git
            .run(repo, &["remote", "get-url", "origin"], TIMEOUT_DEFAULT)
            .await?;
        let Some(url) = first_line(out.status, out.stdout).and_then(|u| recordable_remote(&u))
        else {
            return Ok(None);
        };
        let redacted = self.redactor.redact_text(&url);
        Ok((redacted.value.chars().count() <= MAX_REMOTE_CHARS).then_some(redacted))
    }
}

/// `origin/<name>` of `refs/remotes/origin/HEAD` (never `symbolic-ref`: the P5-1 wrapper allows
/// it for `HEAD` only). Anything else is `None`.
async fn default_branch(git: &Git, repo: &ScopedPath) -> Result<Option<String>, GitError> {
    let out = git
        .run(
            repo,
            &["rev-parse", "--abbrev-ref", "refs/remotes/origin/HEAD"],
            TIMEOUT_DEFAULT,
        )
        .await?;
    Ok(first_line(out.status, out.stdout)
        .and_then(|s| s.strip_prefix("origin/").map(str::to_owned))
        .filter(|b| !b.is_empty() && b.chars().count() <= MAX_BRANCH_CHARS))
}

fn first_line(status: i32, stdout: Vec<u8>) -> Option<String> {
    let text = String::from_utf8(stdout).ok().filter(|_| status == 0)?;
    let line = text.trim_end_matches(['\r', '\n']);
    (!line.is_empty() && !line.contains('\n')).then(|| line.to_owned())
}

/// The P5-1 wrapper refuses bare repositories and git-dir-shaped folders as unsafe layouts.
fn not_repo_root(e: GitError) -> ProjectError {
    match e {
        GitError::UnsafeRepoLayout(_) => ProjectError::NotRepoRoot,
        e => ProjectError::Git(e),
    }
}

/// Cc and Bidi_Control characters: they can make a name display as something else.
fn hidden_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        )
}

/// `input` resolved like a [`WorkspaceScope`] root (absolute, existing directory,
/// `dunce::canonicalize`), plus the [`ScopedPath`] git runs in.
fn canonical_dir(input: &str) -> Option<(PathBuf, ScopedPath)> {
    let scope = WorkspaceScope::new(&[PathBuf::from(input)]).ok()?;
    let root = scope.roots().first()?.clone();
    match scope.check(root.to_str()?, None, PathIntent::Read) {
        ScopeDecision::Allow(p) => Some((root, p)),
        ScopeDecision::Ask(_) | ScopeDecision::Deny(_) => None,
    }
}

enum Registered {
    Done,
    /// Nothing was written: the path keeps the tier of the project removed from it, and
    /// `project.registered` records a tier only together with a basis.
    NeedsBasis,
}

/// Every refusal is returned before anything is appended.
#[allow(clippy::too_many_arguments)]
fn register_in_tx(
    tx: &mut Tx<'_>,
    store: &Store,
    project: &ProjectId,
    folder: &Path,
    mut payload: ProjectRegisteredPayload,
    mut applied_rules: Vec<String>,
    choice: Option<&ConfirmedTier>,
    basis: Option<RecordedBasis>,
) -> Result<Registered, TierError> {
    check_free(tx, folder)?;
    let floor = registration_floor(tx.last_removed_tier(&payload.local_path)?);
    let tier = match choice {
        Some(choice) => {
            check_lowering(floor, choice)?;
            Some(choice.tier)
        }
        None => (floor > PolicyTier::default()).then_some(floor),
    };
    if let Some(tier) = tier {
        let Some(recorded) = basis else {
            return Ok(Registered::NeedsBasis);
        };
        payload.policy_tier = Some(tier);
        payload.tier_basis = Some(recorded.basis);
        applied_rules.extend(recorded.applied_rules);
        applied_rules.sort();
        applied_rules.dedup();
    }
    let body = EventBody::ProjectRegistered(payload);
    append(store, tx, project, &body, applied_rules)?;
    Ok(Registered::Done)
}

/// Inside the write transaction: no live project is this folder, inside it or above it.
fn check_free(tx: &Tx<'_>, folder: &Path) -> Result<(), ProjectError> {
    let mut stmt = tx
        .sql()
        .prepare("SELECT local_path FROM projects WHERE removed_at IS NULL")
        .map_err(agentdock_store::Error::from)?;
    let paths = stmt
        .query_map((), |r| r.get::<_, String>(0))
        .and_then(Iterator::collect::<Result<Vec<String>, _>>)
        .map_err(agentdock_store::Error::from)?;
    for path in paths {
        let live = Path::new(&path);
        if live == folder {
            return Err(ProjectError::AlreadyRegistered);
        }
        if folder.starts_with(live) || live.starts_with(folder) {
            return Err(ProjectError::NestedPath);
        }
    }
    Ok(())
}

/// One event of the user about `project`.
pub(crate) fn append(
    store: &Store,
    tx: &mut Tx<'_>,
    project: &ProjectId,
    body: &EventBody,
    applied_rules: Vec<String>,
) -> agentdock_store::Result<()> {
    let now = Timestamp::now();
    let envelope = EventEnvelope::new_live(
        store.authority().clone(),
        Some(project.clone()),
        None,
        None,
        Actor {
            kind: ActorKind::User,
            id: None,
        },
        body,
        Redaction {
            policy_version: REDACTION_POLICY_VERSION,
            applied_rules,
        },
        now,
        now,
    );
    tx.append(NewEvent { envelope })?;
    Ok(())
}

pub(crate) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ProjectError> {
    tokio::task::spawn_blocking(f).await.map_err(|e| {
        ProjectError::Store(agentdock_store::Error::Rejected(format!("internal: {e}")))
    })
}
