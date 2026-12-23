//! `PublishService::create_pr` and the `pr_create` reconciliation (P7-2b-2, issues #10 / #9 / #8;
//! `docs/tasks/P7-2-commit-push-pr.md` §5 P7-2b; `checkpoint-and-replay.md` Rules 1–11).
//!
//! * A PR is created only through `ApprovalService::execute_guarded` after the **user** approved
//!   it (no policy rule approves `pr_write`, P4-7 Q1), with the user's own `gh` and the one write
//!   shape P7-3 has (`GhRequest::PrCreate`).
//! * Never a second PR: after the approval the effect first looks for an open PR of the head
//!   branch and returns it; when that lookup fails, nothing is created. A creation whose result
//!   is not known is `outcome_unknown` and blocks a new attempt until
//!   [`PublishService::reconcile`] decided it. That gate is read in the transaction that records
//!   the operation: before it, `create_pr` waits for GitHub, and another request can get ahead.
//! * Only the github.com repository `origin` names; it is read again after the approval.
//! * "No pull request" counts only when it was looked for in the right place. A repository that
//!   was renamed or transferred while `origin` keeps the old name is refused before the approval;
//!   later, and in a reconciliation, it is never read as "none" (P7-3 `pr_lookup_by_head`).
//! * The title and body are sent as the user wrote them or not at all: text that `Redactor` would
//!   change is refused before anything is recorded. The body goes through a temporary file, never
//!   the command line.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use agentdock_core::payload::operation::{FailureEffect, OperationTarget, ReconcileFinding};
use agentdock_core::{
    ApprovalReturnState, OperationId, OperationKind, ReconcileStrategy, TaskId, TaskState,
};
use agentdock_integrations::git::write::{remote_exists, remote_url, WriteError};
use agentdock_integrations::git::Git;
use agentdock_integrations::github::read::{
    check_repo_name, default_branch, parse_created_pr_url, pr_lookup_by_head, PrState,
};
use agentdock_integrations::github::shapes::GhRequest;
use agentdock_integrations::github::{Gh, GhError, GitHubRepo};
use agentdock_policy::path_scope::ScopedPath;
use agentdock_store::Tx;
use serde_json::{json, Value};

use crate::approvals::{store_error, ApprovalError};
use crate::guarded::{EffectOutcome, GuardError, OperationRequest, RecordGate};
use crate::publish::{
    blocking, previous_attempt, EffectPoint, Previous, PublishError, PublishService, REMOTE,
};

/// GitHub's own limit of a pull request body, in characters; not above
/// `redact::MAX_TEXT_CHARS`, so the redaction check never cuts a body that is allowed.
const MAX_BODY_CHARS: usize = 65_536;
const _: () = assert!(MAX_BODY_CHARS <= agentdock_core::redact::MAX_TEXT_CHARS);
/// Characters of the title shown on the approval card (`target.description`).
const CARD_TITLE_CHARS: usize = 80;

/// The user's `gh` and what its calls need. No `Debug`: `host_env` can hold `GH_TOKEN`.
pub struct GitHubAccess {
    pub gh: Gh,
    /// The host environment; `Gh` passes on only its allow-list.
    pub host_env: Vec<(String, String)>,
    /// Absolute directory under app data for the temporary body file (created when missing).
    pub body_dir: PathBuf,
}

/// What the user confirmed in the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrRequest {
    /// 1..=256 characters, one line, not blank.
    pub title: String,
    /// At most 65,536 characters; may be empty.
    pub body: String,
    /// `None`: the repository's default branch.
    pub base: Option<String>,
    pub draft: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedPr {
    pub number: u64,
    pub url: String,
    /// The PR was there before this call: found by head branch, or recorded by an earlier
    /// operation. Its title, body and base are then not the ones of this request. `false` also
    /// when `gh pr create` gave no URL and the PR appeared between the lookups around it: almost
    /// always the one just created, but it cannot be told from one somebody else opened then.
    pub reused_existing: bool,
}

/// The gate of one `create_pr`, read in one transaction; see [`record_gate`] for the one that
/// counts.
enum Gate {
    /// The PR URL an earlier operation with this key recorded (Rule 5: never redone).
    Done(Option<String>),
    Go(Option<OperationId>),
}

fn gate(
    tx: &Tx<'_>,
    task: &TaskId,
    key: &str,
) -> agentdock_store::Result<Result<Gate, PublishError>> {
    if !pushed_this_round(tx, task)? {
        return Ok(Err(PublishError::NotPushed));
    }
    let op = match previous_attempt(tx, task, "pr_create", key)? {
        Ok(Previous::Go(supersedes)) => return Ok(Ok(Gate::Go(supersedes))),
        Ok(Previous::Done(op)) => op,
        Err(e) => return Ok(Err(e)),
    };
    // `succeeded` carries the URL in its result, `reconciled{applied}` in its evidence.
    let mut stmt = tx.sql().prepare(
        "SELECT COALESCE(json_extract(envelope_json, '$.payload.result.url'), \
         json_extract(envelope_json, '$.payload.evidence')) FROM events \
         WHERE task_id = ?1 AND type IN ('operation.succeeded', 'operation.reconciled') \
         AND json_extract(envelope_json, '$.payload.operation_id') = ?2 \
         ORDER BY seq DESC LIMIT 1",
    )?;
    let url = stmt
        .query_map([task.as_str(), op.as_str()], |r| {
            r.get::<_, Option<String>>(0)
        })?
        .next()
        .transpose()?
        .flatten();
    Ok(Ok(Gate::Done(url)))
}

/// Why [`record_gate`] refused.
enum Late {
    Refused(PublishError),
    /// Another request created the PR meanwhile.
    Done(Option<String>),
}

/// [`gate`] again, inside the transaction that records the operation. From then on this operation
/// is itself the open one, so no other `pr_create` of the task can be recorded before it ends.
/// The reason of a refusal goes to `late`.
fn record_gate(task: TaskId, key: String, late: Arc<Mutex<Option<Late>>>) -> RecordGate {
    Box::new(move |tx| {
        let why = match gate(tx, &task, &key).map_err(store_error)? {
            Ok(Gate::Go(supersedes)) => return Ok(supersedes),
            Ok(Gate::Done(url)) => Late::Done(url),
            Err(e) => Late::Refused(e),
        };
        *late.lock().unwrap_or_else(PoisonError::into_inner) = Some(why);
        Err(ApprovalError::Rejected("another attempt came first".into()))
    })
}

/// A `git_push` recorded since the task last went `review → pr` succeeded or was reconciled
/// applied: the push half of `pr_published_this_round` (`agentdock-store` `projector/facts.rs`,
/// not exposed to this crate).
fn pushed_this_round(tx: &Tx<'_>, task: &TaskId) -> agentdock_store::Result<bool> {
    let pushes: i64 = tx.sql().query_row(
        "SELECT COUNT(*) FROM operations WHERE task_id = ?1 AND kind = 'git_push' \
         AND state IN ('succeeded', 'reconciled_applied') \
         AND recorded_seq > (SELECT pr_round_start_seq FROM tasks WHERE task_id = ?1)",
        [task.as_str()],
        |r| r.get(0),
    )?;
    Ok(pushes > 0)
}

/// The PR of [`Gate::Done`]: `https://github.com/<o>/<r>/pull/<n>` as this module recorded it.
fn recorded_pr(url: Option<&str>) -> Result<PublishedPr, PublishError> {
    let parse = |url: &str| {
        let repo = GitHubRepo::from_remote_url(url.rsplit_once("/pull/")?.0)?;
        parse_created_pr_url(url, &repo)
    };
    let (number, url) = url
        .and_then(parse)
        .ok_or_else(|| GuardError::Rejected("the recorded pull request is unreadable".into()))?;
    Ok(PublishedPr {
        number,
        url,
        reused_existing: true,
    })
}

/// The github.com repository `origin` fetches from. The URL itself is never shown.
async fn origin_repo(git: &Git, wt: &ScopedPath) -> Result<GitHubRepo, PublishError> {
    if !remote_exists(git, wt, REMOTE)
        .await
        .map_err(WriteError::from)?
    {
        return Err(PublishError::NoRemote);
    }
    GitHubRepo::from_remote_url(&remote_url(git, wt, REMOTE).await?)
        .ok_or(PublishError::UnsupportedRemote)
}

/// How the card, and with it `target.description`, names the repository: last, and nothing the
/// user wrote can follow it. The contract gives `pr_create` no identity field for it.
fn in_repo(repo: &GitHubRepo) -> String {
    format!(" in {}", repo.slug())
}

/// The attempt with this target went to `repo`. False also when the text was cut or redacted.
fn recorded_in(target: &OperationTarget, repo: &GitHubRepo) -> bool {
    target
        .description
        .to_ascii_lowercase()
        .ends_with(&in_repo(repo).to_ascii_lowercase())
}

/// The body in a new file only this user can read (Unix: mode 600), closed so that `gh` can open
/// it on Windows; deleted when the returned path is dropped, also when the effect is aborted.
fn write_body(dir: &Path, body: &str) -> std::io::Result<tempfile::TempPath> {
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::Builder::new()
        .prefix("pr-body-")
        .suffix(".md")
        .tempfile_in(dir)?;
    file.write_all(body.as_bytes())?;
    Ok(file.into_temp_path())
}

fn created(number: u64, url: String, reused_existing: bool) -> EffectOutcome {
    EffectOutcome::Succeeded {
        result: json!({ "pr_number": number, "url": url, "reused_existing": reused_existing }),
    }
}

/// Rule 5: only while no `gh pr create` can have reached GitHub.
fn not_created(error: impl ToString) -> EffectOutcome {
    EffectOutcome::Failed {
        effect: FailureEffect::None,
        error: error.to_string(),
    }
}

/// Everything the approved effect needs; owned, because it outlives the caller.
struct Creation {
    access: Arc<GitHubAccess>,
    git: Git,
    wt: ScopedPath,
    repo: GitHubRepo,
    branch: String,
    base: String,
    title: String,
    body: String,
    draft: bool,
}

impl Creation {
    fn request(&self, body_file: PathBuf) -> GhRequest {
        GhRequest::PrCreate {
            repo: self.repo.clone(),
            head: self.branch.clone(),
            base: self.base.clone(),
            title: self.title.clone(),
            body_file,
            draft: self.draft,
        }
    }

    /// `pr_create` target: `ref` and `base` are the identity, the description is what the
    /// approval card shows (which repository, too: it is not an identity field).
    fn target(&self) -> Value {
        let mut title: String = self.title.chars().take(CARD_TITLE_CHARS).collect();
        if title.len() < self.title.len() {
            title.push('…');
        }
        let kind = if self.draft { "draft PR" } else { "PR" };
        json!({
            "description": format!(
                "create {kind} \"{title}\" {} → {}{}",
                self.branch, self.base, in_repo(&self.repo)
            ),
            "ref": self.branch,
            "base": self.base,
        })
    }

    /// The newest PR of the head branch in this repository, open ones first.
    async fn lookup(&self) -> Result<Option<(u64, String, bool)>, GhError> {
        let a = &self.access;
        let found =
            pr_lookup_by_head(&a.gh, &self.wt, &self.repo, &self.branch, &a.host_env).await?;
        Ok(found.map(|p| {
            let open = matches!(p.state, PrState::Open | PrState::Draft);
            (p.number, p.url, open)
        }))
    }

    /// Lookup, then at most one `gh pr create`.
    async fn run(self, after_create: impl std::future::Future<Output = ()>) -> EffectOutcome {
        // The approval may have waited long: the repository is read again. Nothing ran yet.
        if !matches!(origin_repo(&self.git, &self.wt).await, Ok(r) if r.eq_ignore_case(&self.repo))
        {
            return not_created("origin changed after approval; no pull request was created");
        }
        let before = match self.lookup().await {
            Ok(Some((number, url, true))) => return created(number, url, true),
            Ok(found) => found.map(|(number, ..)| number),
            Err(e) => return not_created(format!("looking for an existing pull request: {e}")),
        };
        let (dir, body) = (self.access.body_dir.clone(), self.body.clone());
        let file = tokio::task::spawn_blocking(move || write_body(&dir, &body)).await;
        let Ok(Ok(file)) = file else {
            return not_created("the pull request body could not be written to a temporary file");
        };
        let a = &self.access;
        let request = self.request(file.to_path_buf());
        let ran =
            a.gh.request_with_status(&self.wt, &request, &a.host_env)
                .await;
        drop(file);
        after_create.await;
        // `gh` reported an error itself. Not so with a negative status: a signal (Unix) or a crash
        // (Windows). A process killed on Windows (`TerminateProcess`) has whatever status the
        // killer chose, usually 1, and cannot be told from one that failed: hence the lookup.
        let refused = match ran {
            // The URL counts whatever the status: `gh` prints it once the PR exists, and can
            // still fail in a later step.
            Ok((status, stdout)) => {
                let stdout = String::from_utf8_lossy(&stdout);
                if let Some((number, url)) = parse_created_pr_url(&stdout, &self.repo) {
                    return created(number, url, false);
                }
                status > 0
            }
            // No process was started.
            Err(e @ (GhError::NotFound | GhError::BadArgument)) => return not_created(e),
            // Killed: it may still land, so a lookup now proves nothing.
            Err(e @ GhError::Timeout) => {
                return EffectOutcome::Unknown {
                    error: e.to_string(),
                }
            }
            Err(_) => false,
        };
        match self.lookup().await {
            // One that was not there before the call, whatever its state is by now.
            Ok(Some((number, url, _))) if Some(number) != before => created(number, url, false),
            Ok(_) if refused => not_created(GhError::Failed),
            _ => EffectOutcome::Unknown {
                error: "gh pr create gave no usable answer".into(),
            },
        }
    }
}

impl PublishService {
    fn github(&self) -> Result<Arc<GitHubAccess>, PublishError> {
        self.github
            .clone()
            .ok_or(PublishError::Gh(GhError::NotFound))
    }

    /// Task in `pr`, with a successful push in this PR round. Creates the pull request of the
    /// task branch in `origin`'s repository through `execute_guarded` (module docs), or returns
    /// the one that exists. Every refusal before the approval writes nothing.
    pub async fn create_pr(
        &self,
        task: &TaskId,
        req: PrRequest,
    ) -> Result<PublishedPr, PublishError> {
        let row = self.row(task).await?;
        if row.state != TaskState::Pr {
            return Err(PublishError::WrongState(row.state.as_str().into(), "pr"));
        }
        let access = self.github()?;
        let (branch, wt) = self.worktree(&row).await?;
        let (store, id) = (Arc::clone(&self.store), task.clone());
        if !blocking(move || Ok(store.transact(|tx| pushed_this_round(tx, &id))?)).await? {
            return Err(PublishError::NotPushed);
        }
        let repo = origin_repo(&self.git, &wt).await?;
        if req.body.chars().count() > MAX_BODY_CHARS
            || req.body.contains('\0')
            || req.title.trim().is_empty()
        {
            return Err(GhError::BadArgument.into());
        }
        let texts = [Some(&req.title), Some(&req.body), req.base.as_ref()];
        let changed = |t: &String| self.redactor.redact_text(t).value != *t;
        if texts.into_iter().flatten().any(changed) {
            return Err(PublishError::SecretInText);
        }
        let base = match req.base {
            Some(base) => base,
            None => default_branch(&access.gh, &wt, &repo, &access.host_env).await?,
        };
        let creation = Creation {
            access,
            git: self.git.clone(),
            wt,
            repo,
            branch,
            base,
            title: req.title,
            body: req.body,
            draft: req.draft,
        };
        // The closed shape validates the title, the branches and that `body_dir` is absolute.
        creation
            .request(creation.access.body_dir.join("body"))
            .argv()?;

        let target = creation.target();
        let key = serde_json::from_value::<OperationTarget>(target.clone())
            .map_err(|e| GuardError::Rejected(e.to_string()))?
            .idempotency_key(OperationKind::PrCreate);
        // Refuses early, without asking GitHub; `record_gate` below is the one that counts.
        let (store, id, k) = (Arc::clone(&self.store), task.clone(), key.clone());
        let early = blocking(move || store.transact(|tx| gate(tx, &id, k.as_str()))?).await?;
        if let Gate::Done(url) = early {
            return recorded_pr(url.as_deref());
        }
        check_repo_name(
            &creation.access.gh,
            &creation.wt,
            &creation.repo,
            &creation.access.host_env,
        )
        .await?;
        let request = OperationRequest {
            task_id: task.clone(),
            kind: OperationKind::PrCreate,
            target,
            reconcile_strategy: ReconcileStrategy::PrLookupByHead,
            return_state: Some(ApprovalReturnState::Pr),
            // `record_gate` fills it in.
            supersedes_operation_id: None,
        };
        let hook = self.hook.clone();
        let effect = move || async move {
            let at = |point| {
                let hook = hook.clone();
                async move {
                    if let Some(h) = hook {
                        h(point).await;
                    }
                }
            };
            at(EffectPoint::BeforePrCreate).await;
            creation.run(at(EffectPoint::AfterPrCreate)).await
        };
        let late = Arc::new(Mutex::new(None));
        let gate = record_gate(task.clone(), key.as_str().to_owned(), Arc::clone(&late));
        let result = self
            .approvals
            .execute_guarded_if(request, Some(gate), effect)
            .await;
        let late = late.lock().unwrap_or_else(PoisonError::into_inner).take();
        let result = match late {
            Some(Late::Done(url)) => return recorded_pr(url.as_deref()),
            Some(Late::Refused(e)) => return Err(e),
            None => result?,
        };
        match (result["pr_number"].as_u64(), result["url"].as_str()) {
            (Some(number), Some(url)) => Ok(PublishedPr {
                number,
                url: url.to_owned(),
                reused_existing: result["reused_existing"] == true,
            }),
            _ => Err(GuardError::Rejected("the effect returned no pull request".into()).into()),
        }
    }

    /// The probe of [`PublishService::reconcile`] for a `pr_create`: the P7-3 lookup, read-only.
    /// An open PR of the head branch → `applied` (evidence = its URL); none in any state →
    /// `not_applied`. Only a closed or merged one → `undeterminable`: it can be an earlier PR of
    /// the same branch, and `applied` would forbid a new one for good (Rule 5), while the
    /// contract's strategy is "find an **open** PR whose head is the branch". Also
    /// `undeterminable`: `origin` is not the repository the attempt went to, or has another name
    /// on GitHub by now. Finding none there says nothing about the attempt.
    pub(crate) async fn reconcile_pr_create(
        &self,
        target: &OperationTarget,
        wt: &ScopedPath,
        branch: &str,
    ) -> Result<(ReconcileFinding, String), PublishError> {
        if target.r#ref.as_deref() != Some(branch) {
            return Err(PublishError::NotReconcilable);
        }
        let a = self.github()?;
        let repo = origin_repo(&self.git, wt).await?;
        if !recorded_in(target, &repo) {
            return Ok((
                ReconcileFinding::Undeterminable,
                format!(
                    "origin is {} now, not the repository of this attempt",
                    repo.slug()
                ),
            ));
        }
        Ok(
            match pr_lookup_by_head(&a.gh, wt, &repo, branch, &a.host_env).await {
                Ok(Some(pr)) if matches!(pr.state, PrState::Open | PrState::Draft) => {
                    (ReconcileFinding::Applied, pr.url)
                }
                Ok(Some(pr)) => (
                    ReconcileFinding::Undeterminable,
                    format!("only a closed or merged pull request was found: {}", pr.url),
                ),
                Ok(None) => (
                    ReconcileFinding::NotApplied,
                    format!("no pull request of {branch} in {}", repo.slug()),
                ),
                Err(e) => (ReconcileFinding::Undeterminable, e.to_string()),
            },
        )
    }
}
