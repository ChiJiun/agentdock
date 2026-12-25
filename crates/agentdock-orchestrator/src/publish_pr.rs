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
//! * After such an unclear attempt only its own base is possible again (owner decision,
//!   2026-12-23), also when the reconciliation found nothing or could not tell: the PR may be
//!   there, and GitHub refuses a duplicate only for the same base. A PR that was created or found
//!   later ends this; an attempt that failed for certain does not.
//! * Only the github.com repository `origin` names; it is read again after the approval.
//! * "No pull request" counts only when it was looked for in the right place. A repository that
//!   was renamed or transferred while `origin` keeps the old name is refused before the approval;
//!   later, and in a reconciliation, it is never read as "none" (P7-3 `pr_lookup_by_head`).
//!   GitHub's list can also miss a PR, so the ones this task recorded are asked for by number.
//! * The title and body are sent as the user wrote them or not at all: text that `Redactor` would
//!   change is refused before anything is recorded. The body goes through a temporary file, never
//!   the command line.
//! * The approval card cannot show the body. [`PublishService::preview_pr`] returns the exact text
//!   and target with a digest, and `create_pr` refuses without the digest of what it is about to
//!   send. That proves the text was fetched for display, not that somebody read it.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use agentdock_core::payload::operation::{OperationTarget, ReconcileFinding};
use agentdock_core::{
    canonical_sha256, ApprovalReturnState, OperationId, OperationKind, ReconcileStrategy,
    Sha256Hex, TaskId,
};
use agentdock_integrations::git::write::{remote_exists, remote_url, WriteError};
use agentdock_integrations::git::Git;
use agentdock_integrations::github::read::{
    check_repo_name, ci_for_pr, default_branch, parse_created_pr_url, pr_head, pr_lookup_by_head,
    CiSnapshot, PrRef, PrState,
};
use agentdock_integrations::github::shapes::GhRequest;
use agentdock_integrations::github::{Gh, GhError, GitHubRepo};
use agentdock_policy::path_scope::ScopedPath;
use agentdock_store::{Store, Tx};
use serde_json::{json, Value};

use crate::approvals::{store_error, ApprovalError};
use crate::guarded::{EffectOutcome, GuardError, OperationRequest, RecordGate};
use crate::publish::{
    blocking, previous_attempt, EffectPoint, NotApplied, Previous, PublishError, PublishService,
    REMOTE,
};
use crate::tasks::pr_phase::PublishEvidence;

/// GitHub's own limit of a pull request body, in characters; not above
/// `redact::MAX_TEXT_CHARS`, so the redaction check never cuts a body that is allowed.
const MAX_BODY_CHARS: usize = 65_536;
const _: () = assert!(MAX_BODY_CHARS <= agentdock_core::redact::MAX_TEXT_CHARS);
/// Characters of the title shown on the approval card (`target.description`).
const CARD_TITLE_CHARS: usize = 80;
/// `pr-body-<6 random letters or digits>.md`: the temporary body files, and the only names
/// [`sweep_body_files`] removes.
const BODY_PREFIX: &str = "pr-body-";
const BODY_SUFFIX: &str = ".md";
const BODY_RANDOM: usize = 6;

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

/// Exactly what `create_pr` would send, for the user to read first. The strings are untrusted
/// text (an agent may have drafted them): render them as text, and make invisible characters of
/// the body visible.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PrPreview {
    /// `owner/name` on github.com.
    pub repository: String,
    pub head: String,
    /// The given base, or the repository's default branch read now.
    pub base: String,
    pub title: String,
    pub body: String,
    pub draft: bool,
    /// Of every field above; `create_pr` takes it back.
    pub digest: Sha256Hex,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PublishedPr {
    pub number: u64,
    pub url: String,
    /// The PR's state read during this call. A PR recorded by an earlier operation can be closed
    /// or merged by now and is still returned (Rule 5). `None`: it could not be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<PrState>,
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
    base: &str,
) -> agentdock_store::Result<Result<Gate, PublishError>> {
    if !pushed_this_round(tx, task)? {
        return Ok(Err(PublishError::NotPushed));
    }
    let previous = previous_attempt(tx, task, "pr_create", key)?;
    // Not for `Done`: that returns the recorded PR and creates nothing.
    if let Ok(Previous::Go(_)) | Err(PublishError::NeedsReconcile) = &previous {
        if let Some(original) = unclear_base(tx, task)?.filter(|b| b != base) {
            return Ok(Err(PublishError::BaseLocked { base: original }));
        }
    }
    let op = match previous {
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

/// The base of the task's latest `pr_create` that may have opened a PR nobody recorded, unless a
/// later one succeeded (or was reconciled applied). `failed{none}` and `abandoned` say nothing about
/// an earlier attempt. Bases are compared as recorded: no spelling is normalized anywhere.
fn unclear_base(tx: &Tx<'_>, task: &TaskId) -> agentdock_store::Result<Option<String>> {
    let mut stmt = tx.sql().prepare(
        "SELECT json_extract(target_json, '$.base') FROM operations \
         WHERE task_id = ?1 AND kind = 'pr_create' AND (state IN ('outcome_unknown', \
         'reconciled_not_applied', 'reconciled_undeterminable') \
         OR (state = 'failed' AND failure_effect <> 'none')) \
         AND recorded_seq > (SELECT COALESCE(MAX(recorded_seq), 0) FROM operations \
         WHERE task_id = ?1 AND kind = 'pr_create' AND state IN ('succeeded', 'reconciled_applied')) \
         ORDER BY recorded_seq DESC LIMIT 1",
    )?;
    let base = stmt.query_map([task.as_str()], |r| r.get(0))?.next();
    Ok(base.transpose()?)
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
fn record_gate(
    task: TaskId,
    key: String,
    base: String,
    late: Arc<Mutex<Option<Late>>>,
) -> RecordGate {
    Box::new(move |tx| {
        let why = match gate(tx, &task, &key, &base).map_err(store_error)? {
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

/// `https://github.com/<o>/<r>/pull/<n>` as this module recorded it.
pub(crate) fn parse_recorded(url: &str) -> Option<(GitHubRepo, u64)> {
    let repo = GitHubRepo::from_remote_url(url.rsplit_once("/pull/")?.0)?;
    let (number, _) = parse_created_pr_url(url, &repo)?;
    Some((repo, number))
}

/// SQL: the PR URL the `pr_create` operation `o` recorded. `succeeded` carries it in its result,
/// `reconciled{applied}` in its evidence.
const URL_OF_O: &str = "(SELECT COALESCE(json_extract(e.envelope_json, '$.payload.result.url'), \
     json_extract(e.envelope_json, '$.payload.evidence')) FROM events e \
     WHERE e.task_id = o.task_id AND e.type IN ('operation.succeeded', 'operation.reconciled') \
     AND json_extract(e.envelope_json, '$.payload.operation_id') = o.operation_id \
     ORDER BY e.seq DESC LIMIT 1)";

/// The URL of every PR this task created or found, whatever its base (`None`: none was recorded).
fn recorded_urls(tx: &Tx<'_>, task: &TaskId) -> agentdock_store::Result<Vec<Option<String>>> {
    let mut stmt = tx.sql().prepare(&format!(
        "SELECT DISTINCT {URL_OF_O} FROM operations o WHERE o.task_id = ?1 \
         AND o.kind = 'pr_create' AND o.state IN ('succeeded', 'reconciled_applied')"
    ))?;
    let urls = stmt
        .query_map([task.as_str()], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(urls)
}

/// What the store says about the task's PR round: what [`PublishService::publish_evidence`] read
/// GitHub for. `TaskService::publish_gate` compares it again in the transaction that writes T34.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PublishBasis {
    /// `tasks.pr_round_start_seq`.
    pub(crate) round: Option<i64>,
    /// The round's latest `git_push` that succeeded or was reconciled applied, with its
    /// `expected_sha`.
    pub(crate) push: Option<(OperationId, String)>,
    /// The URL of the latest `pr_create`, of any round, that succeeded or was reconciled applied.
    pub(crate) pr_url: Option<String>,
    /// Every operation that is `recorded`, `started` or `outcome_unknown`, whatever its kind.
    pub(crate) open: Vec<OperationId>,
}

impl PublishBasis {
    /// `pr`: the PR `pr_url` names as GitHub reports it now; `None` with `github_unavailable`
    /// when it could not be read.
    pub(crate) fn evidence(
        &self,
        task_repo: GitHubRepo,
        pr: Option<PrRef>,
        github_unavailable: bool,
    ) -> PublishEvidence {
        PublishEvidence {
            task_repo,
            pushed_expected_sha: self.push.as_ref().map(|(_, sha)| sha.clone()),
            pr,
            unreconciled_operation_ids: self.open.iter().map(|o| o.as_str().to_owned()).collect(),
            github_unavailable,
        }
    }
}

/// What one read of the pull request's CI found ([`PublishService::read_ci`]).
pub(crate) enum CiRead {
    Snapshot(CiSnapshot),
    /// The pull request is not at the pushed commit. `found` is empty when its head could not be
    /// read.
    HeadChanged {
        found: String,
    },
}

/// `tasks.pr_round_start_seq`: the `seq` of the task's latest T28. `None` also for no task.
pub(crate) fn pr_round(tx: &Tx<'_>, task: &TaskId) -> agentdock_store::Result<Option<i64>> {
    Ok(tx.sql().query_row(
        "SELECT (SELECT pr_round_start_seq FROM tasks WHERE task_id = ?1)",
        [task.as_str()],
        |r| r.get(0),
    )?)
}

fn operation_id(id: &str) -> agentdock_store::Result<OperationId> {
    OperationId::parse(id).map_err(|e| agentdock_store::Error::Rejected(e.to_string()))
}

pub(crate) fn publish_basis(tx: &Tx<'_>, task: &TaskId) -> agentdock_store::Result<PublishBasis> {
    let (sql, id) = (tx.sql(), [task.as_str()]);
    // The same rows as `pushed_this_round`; a push without a readable commit is no evidence.
    let mut stmt = sql.prepare(
        "SELECT operation_id, json_extract(target_json, '$.expected_sha') FROM operations \
         WHERE task_id = ?1 AND kind = 'git_push' AND state IN ('succeeded', 'reconciled_applied') \
         AND recorded_seq > (SELECT pr_round_start_seq FROM tasks WHERE task_id = ?1) \
         ORDER BY recorded_seq DESC LIMIT 1",
    )?;
    let push = stmt
        .query_map(id, |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })?
        .next()
        .transpose()?;
    let push = match push {
        Some((op, Some(sha))) => Some((operation_id(&op)?, sha)),
        _ => None,
    };
    let mut stmt = sql.prepare(&format!(
        "SELECT {URL_OF_O} FROM operations o WHERE o.task_id = ?1 AND o.kind = 'pr_create' \
         AND o.state IN ('succeeded', 'reconciled_applied') ORDER BY o.recorded_seq DESC LIMIT 1"
    ))?;
    let pr_url = stmt
        .query_map(id, |r| r.get::<_, Option<String>>(0))?
        .next()
        .transpose()?
        .flatten();
    let mut stmt = sql.prepare(
        "SELECT operation_id FROM operations WHERE task_id = ?1 \
         AND state IN ('recorded', 'started', 'outcome_unknown') ORDER BY recorded_seq, operation_id",
    )?;
    let open = stmt
        .query_map(id, |r| r.get::<_, String>(0))?
        .map(|op| operation_id(&op?))
        .collect::<agentdock_store::Result<_>>()?;
    Ok(PublishBasis {
        round: pr_round(tx, task)?,
        push,
        pr_url,
        open,
    })
}

/// The github.com repository `origin` fetches from. The URL itself is never shown.
pub(crate) async fn origin_repo(git: &Git, wt: &ScopedPath) -> Result<GitHubRepo, PublishError> {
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
/// user wrote can follow it. The contract gives `git_push` and `pr_create` no identity field for it.
pub(crate) fn in_repo(repo: &GitHubRepo) -> String {
    format!(" in {}", repo.slug())
}

/// The attempt with this target went to `repo`. False also when the text was cut or redacted.
pub(crate) fn recorded_in(target: &OperationTarget, repo: &GitHubRepo) -> bool {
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
        .prefix(BODY_PREFIX)
        .suffix(BODY_SUFFIX)
        .rand_bytes(BODY_RANDOM)
        .tempfile_in(dir)?;
    file.write_all(body.as_bytes())?;
    Ok(file.into_temp_path())
}

/// Startup, while this process holds the store lock (no other AgentDock uses `dir`): removes the
/// body files a killed host left behind. Only regular files directly in `dir` with exactly the
/// name [`write_body`] gives; a link or junction is neither followed nor removed, also when `dir`
/// itself is one. A file that cannot be removed stays for the next start.
pub fn sweep_body_files(dir: &Path) {
    if !std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let random = name
            .to_str()
            .and_then(|n| n.strip_prefix(BODY_PREFIX)?.strip_suffix(BODY_SUFFIX));
        let ours = random.is_some_and(|r| {
            r.len() == BODY_RANDOM && r.bytes().all(|b| b.is_ascii_alphanumeric())
        });
        // `DirEntry::file_type` does not follow links.
        if ours && entry.file_type().is_ok_and(|t| t.is_file()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn is_open(state: PrState) -> bool {
    matches!(state, PrState::Open | PrState::Draft)
}

/// `state` is for the caller; the store keeps the contract's fields only.
fn created(number: u64, url: String, state: PrState, reused_existing: bool) -> EffectOutcome {
    EffectOutcome::Succeeded {
        result: json!({ "pr_number": number, "url": url, "state": state,
                        "reused_existing": reused_existing }),
    }
}

/// Everything the approved effect needs; owned, because it outlives the caller.
struct Creation {
    store: Arc<Store>,
    task: TaskId,
    access: Arc<GitHubAccess>,
    git: Git,
    wt: ScopedPath,
    repo: GitHubRepo,
    branch: String,
    base: String,
    title: String,
    body: String,
    draft: bool,
    not_applied: NotApplied,
}

impl Creation {
    /// [`NotApplied::because`] with the text of the reason itself.
    fn not_created(&self, why: impl Into<PublishError>) -> EffectOutcome {
        let why = why.into();
        let text = why.to_string();
        self.not_applied.because(why, text)
    }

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

    fn preview(&self) -> Result<PrPreview, PublishError> {
        let repository = self.repo.slug();
        let digest = canonical_sha256(&json!({
            "repository": repository,
            "head": self.branch,
            "base": self.base,
            "title": self.title,
            "body": self.body,
            "draft": self.draft,
        }))
        .map_err(|e| GuardError::Rejected(e.to_string()))?;
        Ok(PrPreview {
            repository,
            head: self.branch.clone(),
            base: self.base.clone(),
            title: self.title.clone(),
            body: self.body.clone(),
            draft: self.draft,
            digest,
        })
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

    fn key(&self) -> Result<Sha256Hex, PublishError> {
        let target = serde_json::from_value::<OperationTarget>(self.target())
            .map_err(|e| GuardError::Rejected(e.to_string()))?;
        Ok(target.idempotency_key(OperationKind::PrCreate))
    }

    /// The newest PR of the head branch in this repository, open ones first.
    async fn lookup(&self) -> Result<Option<PrRef>, GhError> {
        let a = &self.access;
        pr_lookup_by_head(&a.gh, &self.wt, &self.repo, &self.branch, &a.host_env).await
    }

    /// A PR this task recorded earlier that is still open in this repository, each read by its
    /// own number; the closed ones are added to `known`. An error (and the text of the event) when
    /// one cannot be read or is open in another repository: a new PR could then be a second one.
    async fn recorded_open(
        &self,
        known: &mut Vec<u64>,
    ) -> Result<Option<PrRef>, (PublishError, String)> {
        let unreadable = |text: String| (PublishError::EarlierPrUnreadable, text);
        let (store, task) = (Arc::clone(&self.store), self.task.clone());
        let read = blocking(move || Ok(store.transact(|tx| recorded_urls(tx, &task))?)).await;
        let urls = read.map_err(|e| (e, "the recorded pull requests could not be read".into()))?;
        let a = &self.access;
        for url in urls {
            let (repo, number) = url
                .as_deref()
                .and_then(parse_recorded)
                .ok_or_else(|| unreadable("a recorded pull request is unreadable".into()))?;
            let pr = pr_head(&a.gh, &self.wt, &repo, number, &a.host_env)
                .await
                .map_err(|e| {
                    unreadable(format!("reading the pull request created earlier: {e}"))
                })?;
            // GitHub redirects a renamed repository, so its current name counts.
            let here = parse_created_pr_url(&pr.url, &self.repo).is_some();
            match (is_open(pr.state), here) {
                (true, true) => return Ok(Some(pr)),
                (true, false) => {
                    let e = PublishError::EarlierPrElsewhere;
                    let text = e.to_string();
                    return Err((e, text));
                }
                (false, true) => known.push(pr.number),
                (false, false) => {}
            }
        }
        Ok(None)
    }

    /// Lookup, then at most one `gh pr create`.
    async fn run(self, after_create: impl std::future::Future<Output = ()>) -> EffectOutcome {
        // The approval may have waited long: the repository is read again. Nothing ran yet.
        if !matches!(origin_repo(&self.git, &self.wt).await, Ok(r) if r.eq_ignore_case(&self.repo))
        {
            return self.not_applied.because(
                PublishError::OriginChanged,
                "origin changed after approval; no pull request was created",
            );
        }
        // PRs that were there before `gh pr create`: finding one later proves nothing.
        let mut known = Vec::new();
        match self.lookup().await {
            Ok(Some(pr)) if is_open(pr.state) => return created(pr.number, pr.url, pr.state, true),
            Ok(found) => known.extend(found.map(|pr| pr.number)),
            Err(e) => {
                let text = format!("looking for an existing pull request: {e}");
                return self.not_applied.because(e.into(), text);
            }
        }
        match self.recorded_open(&mut known).await {
            Ok(Some(pr)) => return created(pr.number, pr.url, pr.state, true),
            Ok(None) => {}
            Err((e, text)) => return self.not_applied.because(e, text),
        }
        let (dir, body) = (self.access.body_dir.clone(), self.body.clone());
        let file = tokio::task::spawn_blocking(move || write_body(&dir, &body)).await;
        let Ok(Ok(file)) = file else {
            return self.not_created(PublishError::BodyFile);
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
                    let state = if self.draft {
                        PrState::Draft
                    } else {
                        PrState::Open
                    };
                    return created(number, url, state, false);
                }
                status > 0
            }
            // No process was started.
            Err(e @ (GhError::NotFound | GhError::BadArgument)) => return self.not_created(e),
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
            Ok(Some(pr)) if !known.contains(&pr.number) => {
                created(pr.number, pr.url, pr.state, false)
            }
            Ok(_) if refused => self.not_created(GhError::Failed),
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

    /// The PR a Rule 5 gate says is done, with its state as GitHub reports it now.
    async fn recorded_pr(
        &self,
        access: &GitHubAccess,
        wt: &ScopedPath,
        url: Option<String>,
    ) -> Result<PublishedPr, PublishError> {
        let url = url.ok_or(PublishError::EarlierPrUnreadable)?;
        let (repo, number) = parse_recorded(&url).ok_or(PublishError::EarlierPrUnreadable)?;
        let now = pr_head(&access.gh, wt, &repo, number, &access.host_env).await;
        Ok(PublishedPr {
            number,
            url,
            state: now.ok().map(|pr| pr.state),
            reused_existing: true,
        })
    }

    /// The task's [`PublishBasis`] and what GitHub says now about the pull request it names, for
    /// the task's `origin`. Reads only (store, git, `gh`), in any task state, and holds no lock:
    /// the caller compares the basis again before it acts on the evidence. The PR is asked for in
    /// the repository its URL was recorded with, so one that belongs elsewhere is seen as such.
    /// Without a usable `gh`, GitHub counts as unavailable.
    pub(crate) async fn publish_evidence(
        &self,
        task: &TaskId,
    ) -> Result<(PublishBasis, PublishEvidence), PublishError> {
        let row = self.row(task).await?;
        let (_, wt) = self.worktree(&row).await?;
        let task_repo = origin_repo(&self.git, &wt).await?;
        let (store, id) = (Arc::clone(&self.store), task.clone());
        let basis = blocking(move || Ok(store.transact(|tx| publish_basis(tx, &id))?)).await?;
        let read = match basis.pr_url.as_deref() {
            None => Ok(None),
            Some(url) => {
                let (repo, number) =
                    parse_recorded(url).ok_or(PublishError::EarlierPrUnreadable)?;
                match &self.github {
                    Some(a) => pr_head(&a.gh, &wt, &repo, number, &a.host_env)
                        .await
                        .map(Some),
                    None => Err(GhError::NotFound),
                }
            }
        };
        let evidence = match read {
            Ok(pr) => basis.evidence(task_repo, pr, false),
            Err(_) => basis.evidence(task_repo, None, true),
        };
        Ok((basis, evidence))
    }

    /// The CI checks of the task's recorded pull request for the commit of this round's push:
    /// never for the head GitHub reports. Reads only (store, `gh`) and holds no lock. Any error
    /// means that CI could not be read now and says nothing about CI.
    pub(crate) async fn read_ci(&self, task: &TaskId) -> Result<CiRead, PublishError> {
        let access = self.github()?;
        let row = self.row(task).await?;
        let (_, wt) = self.worktree(&row).await?;
        let (store, id) = (Arc::clone(&self.store), task.clone());
        let basis = blocking(move || Ok(store.transact(|tx| publish_basis(tx, &id))?)).await?;
        let (_, head) = basis.push.ok_or(PublishError::NotPushed)?;
        let url = basis.pr_url.ok_or(PublishError::EarlierPrUnreadable)?;
        let (repo, number) = parse_recorded(&url).ok_or(PublishError::EarlierPrUnreadable)?;
        let (gh, env) = (&access.gh, &access.host_env);
        match ci_for_pr(gh, &wt, &repo, number, &head, env).await {
            Ok(snapshot) => Ok(CiRead::Snapshot(snapshot)),
            Err(GhError::HeadChanged) => match pr_head(gh, &wt, &repo, number, env).await {
                // Back at the pushed commit: the answers disagree, so nothing is known yet.
                Ok(pr) if pr.head_sha.eq_ignore_ascii_case(&head) => {
                    Err(GhError::HeadChanged.into())
                }
                Ok(pr) => Ok(CiRead::HeadChanged { found: pr.head_sha }),
                Err(_) => Ok(CiRead::HeadChanged {
                    found: String::new(),
                }),
            },
            Err(e) => Err(e.into()),
        }
    }

    /// Everything `create_pr` checks before the Rule 5 gate; writes nothing.
    async fn creation(&self, task: &TaskId, req: PrRequest) -> Result<Creation, PublishError> {
        let row = self.row_in_pr(task).await?;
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
            store: Arc::clone(&self.store),
            task: task.clone(),
            access,
            git: self.git.clone(),
            wt,
            repo,
            branch,
            base,
            title: req.title,
            body: req.body,
            draft: req.draft,
            not_applied: NotApplied::default(),
        };
        // The closed shape validates the title, the branches and that `body_dir` is absolute.
        creation
            .request(creation.access.body_dir.join("body"))
            .argv()?;
        Ok(creation)
    }

    /// [`gate`], in a transaction of its own.
    async fn gate_now(&self, creation: &Creation) -> Result<Gate, PublishError> {
        let key = creation.key()?;
        let (task, base) = (creation.task.clone(), creation.base.clone());
        let store = Arc::clone(&self.store);
        blocking(move || store.transact(|tx| gate(tx, &task, key.as_str(), &base))?).await
    }

    /// Read-only: exactly what [`PublishService::create_pr`] would send for `req` now, refused for
    /// the same reasons (state, push of this round, `origin`, text, another base after an unclear
    /// attempt). Nothing is recorded.
    pub async fn preview_pr(
        &self,
        task: &TaskId,
        req: PrRequest,
    ) -> Result<PrPreview, PublishError> {
        let creation = self.creation(task, req).await?;
        // The other refusals of the gate are not about what is shown: `create_pr` has them.
        if let Err(e @ PublishError::BaseLocked { .. }) = self.gate_now(&creation).await {
            return Err(e);
        }
        creation.preview()
    }

    /// Task in `pr`, with a successful push in this PR round. Creates the pull request of the
    /// task branch in `origin`'s repository through `execute_guarded` (module docs), or returns
    /// the one that exists. `shown` is the digest of the [`PrPreview`] the user read: any other
    /// text or target is `PreviewChanged`. Every refusal before the approval writes nothing.
    pub async fn create_pr(
        &self,
        task: &TaskId,
        req: PrRequest,
        shown: &Sha256Hex,
    ) -> Result<PublishedPr, PublishError> {
        let creation = self.creation(task, req).await?;
        if creation.preview()?.digest != *shown {
            return Err(PublishError::PreviewChanged);
        }
        let (access, wt) = (Arc::clone(&creation.access), creation.wt.clone());
        let target = creation.target();
        let (key, base) = (creation.key()?, creation.base.clone());
        // Refuses early, without asking GitHub; `record_gate` below is the one that counts.
        if let Gate::Done(url) = self.gate_now(&creation).await? {
            return self.recorded_pr(&access, &wt, url).await;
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
        let not_applied = creation.not_applied.clone();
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
        let key = key.as_str().to_owned();
        let gate = record_gate(task.clone(), key, base, Arc::clone(&late));
        let result = self
            .approvals
            .execute_guarded_if(request, Some(gate), effect)
            .await;
        let late = late.lock().unwrap_or_else(PoisonError::into_inner).take();
        let result = match late {
            Some(Late::Done(url)) => return self.recorded_pr(&access, &wt, url).await,
            Some(Late::Refused(e)) => return Err(e),
            None => result.map_err(|e| not_applied.explain(e))?,
        };
        match (result["pr_number"].as_u64(), result["url"].as_str()) {
            (Some(number), Some(url)) => Ok(PublishedPr {
                number,
                url: url.to_owned(),
                state: serde_json::from_value(result["state"].clone()).ok(),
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
                Ok(Some(pr)) if is_open(pr.state) => (ReconcileFinding::Applied, pr.url),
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
