//! P8-4 PR publish gate skeleton.
//!
//! This module is deliberately pure: it decides whether the evidence already
//! gathered by P7-2/P7-3 is strong enough to enter the CI phase. It does not
//! write task transitions itself; `pr_ci_flow` routes a passing gate into P8-3.

use agentdock_integrations::github::read::{pr_head, PrRef, PrState};
use agentdock_integrations::github::{Gh, GhError, GitHubRepo};
use agentdock_policy::path_scope::ScopedPath;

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
        blockers.push(PublishBlocker::NoPr);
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
    fn gate_passes_only_with_bound_head() {
        let ev = evidence(Some(pr(
            PrState::Open,
            SHA_A,
            "https://github.com/ACME/WIDGET/pull/7",
        )));
        assert_eq!(publish_gate(&ev), Ok(()));
    }
}
