//! P8-4 PR publish gate.
//!
//! [`publish_gate`] is pure: it decides whether the evidence already gathered by P7-2/P7-3 is
//! strong enough to enter the CI phase. `TaskService::publish_gate` gathers that evidence and
//! writes T34 when it passes.

use std::sync::Arc;

use agentdock_core::{ActorKind, TaskId, TaskState, TaskTrigger};
use agentdock_integrations::github::read::{pr_head, PrRef, PrState};
use agentdock_integrations::github::{Gh, GhError, GitHubRepo};
use agentdock_policy::path_scope::ScopedPath;
use agentdock_store::{TaskRow, Tx};

use super::projection::shown_state;
use super::{blocking, change, lock, run_tx, transition, TaskError, TaskService};
use crate::publish_pr::{pr_round, publish_basis};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PublishBlocker {
    NotPushedThisRound,
    NoPr,
    UnreconciledOperation { operation_id: String },
    PrNotOpen,
    PrIsDraft,
    PrHeadMismatch { expected: String, found: String },
    PrOtherRepository,
    GitHubUnavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishEvidence {
    pub task_repo: GitHubRepo,
    /// `expected_sha` of the last successful/reconciled push in this PR round.
    pub pushed_expected_sha: Option<String>,
    pub pr: Option<PrRef>,
    pub unreconciled_operation_ids: Vec<String>,
    pub github_unavailable: bool,
}

/// Returns `Ok(())` only when the PR evidence binds the tested push to an open,
/// non-draft PR in the task repository. Every other outcome is a blocker list;
/// `NoPr` and head mismatch are negative evidence, never a pass.
pub fn publish_gate(evidence: &PublishEvidence) -> Result<(), Vec<PublishBlocker>> {
    let mut blockers = Vec::new();

    if evidence.pushed_expected_sha.is_none() {
        blockers.push(PublishBlocker::NotPushedThisRound);
    }
    for operation_id in &evidence.unreconciled_operation_ids {
        blockers.push(PublishBlocker::UnreconciledOperation {
            operation_id: operation_id.clone(),
        });
    }
    if evidence.github_unavailable {
        blockers.push(PublishBlocker::GitHubUnavailable);
    }

    let Some(pr) = &evidence.pr else {
        // GitHub is asked only for a recorded PR: one that could not be read is not "no PR".
        if !evidence.github_unavailable {
            blockers.push(PublishBlocker::NoPr);
        }
        return Err(blockers);
    };

    if !pr_url_belongs_to_repo(&pr.url, &evidence.task_repo) {
        blockers.push(PublishBlocker::PrOtherRepository);
    }
    match pr.state {
        PrState::Open => {}
        PrState::Draft => blockers.push(PublishBlocker::PrIsDraft),
        PrState::Closed | PrState::Merged => blockers.push(PublishBlocker::PrNotOpen),
    }
    if let Some(expected) = &evidence.pushed_expected_sha {
        if !sha_eq(expected, &pr.head_sha) {
            blockers.push(PublishBlocker::PrHeadMismatch {
                expected: expected.to_ascii_lowercase(),
                found: pr.head_sha.clone(),
            });
        }
    }

    if blockers.is_empty() {
        Ok(())
    } else {
        Err(blockers)
    }
}

/// Reads the live PR through P7-3. The `ScopedPath` is required before any
/// `gh` spawn; the repository is still explicit in the request shape.
pub async fn read_pr_for_publish(
    gh: &Gh,
    cwd: &ScopedPath,
    repo: &GitHubRepo,
    number: u64,
    env: &[(String, String)],
) -> Result<PrRef, GhError> {
    pr_head(gh, cwd, repo, number, env).await
}

fn not_in_pr(state: TaskState) -> TaskError {
    TaskError::Transition(format!(
        "task is {}, the publish check needs pr",
        state.as_str()
    ))
}

/// What a gate found last, with the PR round (`tasks.pr_round_start_seq`) it looked at.
pub(super) type KeptBlockers = (i64, Vec<PublishBlocker>);

/// `kept` while the task is in the `pr` phase of that round. Two gates can run at once: the one that
/// ends last keeps its blockers although the other already moved the task to `ci`.
pub(super) fn current_blockers(
    tx: &Tx<'_>,
    row: &TaskRow,
    kept: Option<KeptBlockers>,
) -> agentdock_store::Result<Option<Vec<PublishBlocker>>> {
    let return_state = row.awaiting.as_ref().map(|(_, state)| *state);
    if shown_state(row.state, return_state) != TaskState::Pr {
        return Ok(None);
    }
    let now = pr_round(tx, &row.id)?;
    Ok(kept
        .filter(|(round, _)| now == Some(*round))
        .map(|(_, blockers)| blockers))
}

impl TaskService {
    /// T34 (`pr → ci`, actor `integration`) when the store and GitHub, read now, agree: this
    /// round's latest push is the head of the task's open, non-draft pull request in `origin`'s
    /// repository, and no operation is open. Otherwise `Ok(Err(blockers))` and nothing is written.
    /// `Transition` when the task is not in `pr` (`awaiting_approval` included).
    ///
    /// GitHub is read without the task lock. The store is read again in the transaction that
    /// writes T34: a push, a PR creation or an open operation recorded meanwhile is not what
    /// GitHub was asked about, so nothing is written for it.
    pub async fn publish_gate(
        &self,
        task: &TaskId,
    ) -> Result<Result<(), Vec<PublishBlocker>>, TaskError> {
        let row = self.row(task).await?;
        if row.state != TaskState::Pr {
            return Err(not_in_pr(row.state));
        }
        let project = (self.inner.deps.projects)(&row.project_id)?;
        let (seen, evidence) = project.publish.publish_evidence(task).await?;
        let mut round = seen.round;
        let mut found = publish_gate(&evidence);
        if found.is_ok() {
            let guard = self.lock_task(task).await;
            let (store, id, basis) = (
                Arc::clone(&self.inner.deps.store),
                task.clone(),
                seen.clone(),
            );
            let now = blocking(move || {
                run_tx(&store, |tx| {
                    let row = tx.task(&id)?.ok_or(TaskError::NotFound)?;
                    if row.state != TaskState::Pr {
                        return Err(not_in_pr(row.state));
                    }
                    let now = publish_basis(tx, &id)?;
                    if now != basis {
                        return Ok(Some(now));
                    }
                    let p = change(TaskState::Pr, TaskState::Ci, TaskTrigger::PrPublished);
                    transition(tx, &store, &id, p, ActorKind::Integration, None)?;
                    Ok(None)
                })
            })
            .await?;
            drop(guard);
            if let Some(now) = now {
                let changed = || TaskError::Transition("changed while checking".into());
                // The PR that was read says nothing about another one.
                if now.pr_url != seen.pr_url {
                    return Err(changed());
                }
                round = now.round;
                found = publish_gate(&now.evidence(evidence.task_repo, evidence.pr, false));
                if found.is_ok() {
                    return Err(changed());
                }
            }
        }
        match (&found, round) {
            (Err(blockers), Some(round)) => {
                lock(&self.inner.publish_blockers).insert(task.clone(), (round, blockers.clone()));
            }
            _ => {
                lock(&self.inner.publish_blockers).remove(task);
            }
        }
        if found.is_ok() {
            self.kick();
        }
        Ok(found)
    }

    pub(super) fn kept_blockers(&self, task: &TaskId) -> Option<KeptBlockers> {
        lock(&self.inner.publish_blockers).get(task).cloned()
    }

    /// What the latest [`TaskService::publish_gate`] of the task's current PR round found, while
    /// the task is in `pr` (or awaits an approval there). `None`: not evaluated in this round by
    /// this process, which never means that it passed.
    pub async fn publish_blockers(
        &self,
        task: &TaskId,
    ) -> Result<Option<Vec<PublishBlocker>>, TaskError> {
        let kept = self.kept_blockers(task);
        let (store, id) = (Arc::clone(&self.inner.deps.store), task.clone());
        blocking(move || {
            run_tx(&store, |tx| {
                let row = tx.task(&id)?.ok_or(TaskError::NotFound)?;
                Ok(current_blockers(tx, &row, kept)?)
            })
        })
        .await
    }
}

fn sha_eq(a: &str, b: &str) -> bool {
    a.len() == 40 && b.len() == 40 && a.eq_ignore_ascii_case(b)
}

fn pr_url_belongs_to_repo(url: &str, repo: &GitHubRepo) -> bool {
    let Some(rest) = url.strip_prefix("https://github.com/") else {
        return false;
    };
    let mut parts = rest.split('/');
    let (Some(owner), Some(name), Some("pull"), Some(_number)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    let found = GitHubRepo {
        owner: owner.to_string(),
        name: name.to_string(),
    };
    found.eq_ignore_case(repo)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn repo() -> GitHubRepo {
        GitHubRepo {
            owner: "acme".into(),
            name: "widget".into(),
        }
    }

    fn pr(state: PrState, head_sha: &str, url: &str) -> PrRef {
        PrRef {
            number: 7,
            url: url.into(),
            state,
            head_sha: head_sha.into(),
            head_ref: "agentdock/task-1".into(),
            base_ref: "main".into(),
            author: "chi".into(),
        }
    }

    fn evidence(pr: Option<PrRef>) -> PublishEvidence {
        PublishEvidence {
            task_repo: repo(),
            pushed_expected_sha: Some(SHA_A.into()),
            pr,
            unreconciled_operation_ids: Vec::new(),
            github_unavailable: false,
        }
    }

    #[test]
    fn gate_blocks_without_push_and_pr() {
        let mut ev = evidence(None);
        ev.pushed_expected_sha = None;
        assert_eq!(
            publish_gate(&ev),
            Err(vec![
                PublishBlocker::NotPushedThisRound,
                PublishBlocker::NoPr
            ])
        );
    }

    #[test]
    fn gate_blocks_head_mismatch() {
        let ev = evidence(Some(pr(
            PrState::Open,
            SHA_B,
            "https://github.com/acme/widget/pull/7",
        )));
        assert_eq!(
            publish_gate(&ev),
            Err(vec![PublishBlocker::PrHeadMismatch {
                expected: SHA_A.into(),
                found: SHA_B.into(),
            }])
        );
    }

    #[test]
    fn gate_blocks_draft_closed_and_other_repo() {
        let draft = evidence(Some(pr(
            PrState::Draft,
            SHA_A,
            "https://github.com/acme/widget/pull/7",
        )));
        assert_eq!(publish_gate(&draft), Err(vec![PublishBlocker::PrIsDraft]));

        let closed = evidence(Some(pr(
            PrState::Closed,
            SHA_A,
            "https://github.com/acme/widget/pull/7",
        )));
        assert_eq!(publish_gate(&closed), Err(vec![PublishBlocker::PrNotOpen]));

        let other = evidence(Some(pr(
            PrState::Open,
            SHA_A,
            "https://github.com/other/widget/pull/7",
        )));
        assert_eq!(
            publish_gate(&other),
            Err(vec![PublishBlocker::PrOtherRepository])
        );
    }

    #[test]
    fn an_unreadable_pr_is_not_a_missing_one() {
        let mut ev = evidence(None);
        ev.github_unavailable = true;
        assert_eq!(
            publish_gate(&ev),
            Err(vec![PublishBlocker::GitHubUnavailable])
        );
        ev.pushed_expected_sha = None;
        assert_eq!(
            publish_gate(&ev),
            Err(vec![
                PublishBlocker::NotPushedThisRound,
                PublishBlocker::GitHubUnavailable
            ])
        );
    }

    #[test]
    fn gate_passes_only_with_bound_head() {
        let ev = evidence(Some(pr(
            PrState::Open,
            SHA_A,
            "https://github.com/ACME/WIDGET/pull/7",
        )));
        assert_eq!(publish_gate(&ev), Ok(()));
    }
}
