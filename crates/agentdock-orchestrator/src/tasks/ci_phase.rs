//! P8-4 CI phase skeleton.
//!
//! The pure diff/decision logic lives here so it can be tested without a task
//! service. `pr_ci_flow` routes statuses into P8-3 phase-exit plans while [`CiEventPlan`]
//! values remain the later event writer's input; agent text never becomes CI evidence.

use std::collections::BTreeMap;
use std::time::Duration;

use agentdock_core::payload::check::CheckFinishState;
use agentdock_core::CheckId;
use agentdock_integrations::github::read::{ci_for_pr, CiBucket, CiCheck, CiSnapshot, CiVerdict};
use agentdock_integrations::github::{Gh, GhError, GitHubRepo};
use agentdock_policy::path_scope::ScopedPath;

pub const CI_POLL: Duration = Duration::from_secs(30);
pub const CI_POLL_MAX: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CiStatus {
    Pending,
    Success,
    Failure { failed: Vec<String> },
    NoChecks,
    HeadChanged { expected: String, found: String },
    Unavailable { consecutive_failures: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownCheck {
    pub check_id: CheckId,
    pub finished: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CiEventPlan {
    Start {
        key: String,
        name: String,
        url: Option<String>,
    },
    Finish {
        key: String,
        state: CheckFinishState,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CiDecision {
    None,
    Repair { failed: Vec<String> },
    AlreadyRepairedForHead,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiObservation {
    pub status: CiStatus,
    pub plans: Vec<CiEventPlan>,
    pub decision: CiDecision,
}

impl CiObservation {
    pub fn accept_allowed(&self) -> bool {
        matches!(self.status, CiStatus::Success)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiFlowState {
    expected_head: String,
    known: BTreeMap<String, KnownCheck>,
    repair_triggered_for_head: Option<String>,
    consecutive_failures: u32,
    stopped: bool,
}

impl CiFlowState {
    pub fn new(expected_head: impl Into<String>) -> Self {
        Self {
            expected_head: expected_head.into().to_ascii_lowercase(),
            known: BTreeMap::new(),
            repair_triggered_for_head: None,
            consecutive_failures: 0,
            stopped: false,
        }
    }

    pub fn expected_head(&self) -> &str {
        &self.expected_head
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    pub fn known(&self) -> &BTreeMap<String, KnownCheck> {
        &self.known
    }

    /// Records the check id allocated by the event writer for a `Start` plan.
    pub fn record_started(&mut self, key: impl Into<String>, check_id: CheckId) {
        self.known.insert(
            key.into(),
            KnownCheck {
                check_id,
                finished: false,
            },
        );
    }

    /// Clears the repair marker when the repair append was refused, so the
    /// next failure observation reports `Repair` again.
    pub fn rollback_repair(&mut self) {
        self.repair_triggered_for_head = None;
    }

    /// Marks a known check finished after the event writer commits the finish.
    pub fn record_finished(&mut self, key: &str) {
        if let Some(known) = self.known.get_mut(key) {
            known.finished = true;
        }
    }

    pub fn observe_snapshot(&mut self, snapshot: &CiSnapshot) -> CiObservation {
        if self.stopped {
            return CiObservation {
                status: CiStatus::HeadChanged {
                    expected: self.expected_head.clone(),
                    found: snapshot.head_sha.clone(),
                },
                plans: Vec::new(),
                decision: CiDecision::None,
            };
        }
        if !sha_eq(&self.expected_head, &snapshot.head_sha) {
            self.stopped = true;
            return CiObservation {
                status: CiStatus::HeadChanged {
                    expected: self.expected_head.clone(),
                    found: snapshot.head_sha.clone(),
                },
                plans: Vec::new(),
                decision: CiDecision::None,
            };
        }

        self.consecutive_failures = 0;
        let plans = diff_ci_checks(&self.known, snapshot);
        let (status, decision) = match snapshot.verdict {
            CiVerdict::Success => (CiStatus::Success, CiDecision::None),
            CiVerdict::Pending => (CiStatus::Pending, CiDecision::None),
            CiVerdict::NoChecks => (CiStatus::NoChecks, CiDecision::None),
            CiVerdict::Failure => {
                let failed = failed_names(snapshot);
                let decision = if self.repair_triggered_for_head.as_deref()
                    == Some(self.expected_head.as_str())
                {
                    CiDecision::AlreadyRepairedForHead
                } else {
                    self.repair_triggered_for_head = Some(self.expected_head.clone());
                    CiDecision::Repair {
                        failed: failed.clone(),
                    }
                };
                (CiStatus::Failure { failed }, decision)
            }
        };
        CiObservation {
            status,
            plans,
            decision,
        }
    }

    pub fn observe_head_changed(&mut self, found: impl Into<String>) -> CiObservation {
        self.stopped = true;
        CiObservation {
            status: CiStatus::HeadChanged {
                expected: self.expected_head.clone(),
                found: found.into(),
            },
            plans: Vec::new(),
            decision: CiDecision::None,
        }
    }

    pub fn observe_error(&mut self, error: &GhError) -> CiObservation {
        if matches!(error, GhError::HeadChanged) {
            self.stopped = true;
            return CiObservation {
                status: CiStatus::HeadChanged {
                    expected: self.expected_head.clone(),
                    found: String::new(),
                },
                plans: Vec::new(),
                decision: CiDecision::None,
            };
        }
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        CiObservation {
            status: CiStatus::Unavailable {
                consecutive_failures: self.consecutive_failures,
            },
            plans: Vec::new(),
            decision: CiDecision::None,
        }
    }

    pub fn next_poll_delay(&self) -> Duration {
        next_poll_delay(self.consecutive_failures)
    }
}

pub fn next_poll_delay(consecutive_failures: u32) -> Duration {
    if consecutive_failures == 0 {
        return CI_POLL;
    }
    let multiplier = 1u32.checked_shl(consecutive_failures).unwrap_or(u32::MAX);
    CI_POLL.saturating_mul(multiplier).min(CI_POLL_MAX)
}

/// Pure: given previous known checks and a snapshot, which check events to write.
pub fn diff_ci_checks(
    known: &BTreeMap<String, KnownCheck>,
    snapshot: &CiSnapshot,
) -> Vec<CiEventPlan> {
    let mut plans = Vec::new();
    for check in &snapshot.checks {
        if check.bucket == CiBucket::Skipping {
            continue;
        }
        let key = check_key(check);
        let finish = terminal_state(check.bucket);
        match known.get(&key) {
            None => {
                plans.push(start_plan(&key, check));
                if let Some(state) = finish {
                    plans.push(CiEventPlan::Finish { key, state });
                }
            }
            Some(known_check) if !known_check.finished => {
                if let Some(state) = finish {
                    plans.push(CiEventPlan::Finish { key, state });
                }
            }
            Some(_) => {
                // P8-4: a re-run starts a new id only when the bucket returns
                // to pending; a repeated terminal snapshot is idempotent.
                if finish.is_none() {
                    plans.push(start_plan(&key, check));
                }
            }
        }
    }
    plans
}

/// Reads one CI snapshot through P7-3. The scoped cwd is required before the
/// `gh` spawn; `ci_for_pr` re-reads the PR head before and after checks.
pub async fn read_ci_snapshot(
    gh: &Gh,
    cwd: &ScopedPath,
    repo: &GitHubRepo,
    number: u64,
    expected_head: &str,
    env: &[(String, String)],
) -> Result<CiSnapshot, GhError> {
    ci_for_pr(gh, cwd, repo, number, expected_head, env).await
}

fn start_plan(key: &str, check: &CiCheck) -> CiEventPlan {
    CiEventPlan::Start {
        key: key.to_string(),
        name: check.name.clone(),
        url: check.link.clone(),
    }
}

fn terminal_state(bucket: CiBucket) -> Option<CheckFinishState> {
    match bucket {
        CiBucket::Pass => Some(CheckFinishState::Passed),
        CiBucket::Fail => Some(CheckFinishState::Failed),
        CiBucket::Cancel => Some(CheckFinishState::Cancelled),
        CiBucket::Pending | CiBucket::Skipping => None,
    }
}

fn check_key(check: &CiCheck) -> String {
    format!(
        "{}\u{1f}{}",
        check.workflow.as_deref().unwrap_or_default(),
        check.name
    )
}

fn failed_names(snapshot: &CiSnapshot) -> Vec<String> {
    snapshot
        .checks
        .iter()
        .filter(|c| matches!(c.bucket, CiBucket::Fail | CiBucket::Cancel))
        .map(|c| match &c.workflow {
            Some(workflow) if !workflow.is_empty() => format!("{workflow} / {}", c.name),
            _ => c.name.clone(),
        })
        .collect()
}

fn sha_eq(a: &str, b: &str) -> bool {
    a.len() == 40 && b.len() == 40 && a.eq_ignore_ascii_case(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn check(name: &str, workflow: Option<&str>, bucket: CiBucket) -> CiCheck {
        CiCheck {
            name: name.into(),
            workflow: workflow.map(str::to_string),
            bucket,
            link: Some("https://github.com/acme/widget/actions/runs/1".into()),
        }
    }

    fn snapshot(checks: Vec<CiCheck>, verdict: CiVerdict) -> CiSnapshot {
        CiSnapshot {
            head_sha: SHA_A.into(),
            checks,
            verdict,
        }
    }

    fn known(finished: bool) -> BTreeMap<String, KnownCheck> {
        BTreeMap::from([(
            check_key(&check("build", Some("ci"), CiBucket::Pending)),
            KnownCheck {
                check_id: CheckId::generate(),
                finished,
            },
        )])
    }

    #[test]
    fn new_pending_check_starts() {
        let plans = diff_ci_checks(
            &BTreeMap::new(),
            &snapshot(
                vec![check("build", Some("ci"), CiBucket::Pending)],
                CiVerdict::Pending,
            ),
        );
        assert_eq!(plans.len(), 1);
        assert!(matches!(plans[0], CiEventPlan::Start { .. }));
    }

    #[test]
    fn new_finished_check_starts_and_finishes() {
        let plans = diff_ci_checks(
            &BTreeMap::new(),
            &snapshot(
                vec![check("build", Some("ci"), CiBucket::Pass)],
                CiVerdict::Success,
            ),
        );
        assert_eq!(plans.len(), 2);
        assert!(matches!(plans[0], CiEventPlan::Start { .. }));
        assert!(matches!(
            plans[1],
            CiEventPlan::Finish {
                state: CheckFinishState::Passed,
                ..
            }
        ));
    }

    #[test]
    fn known_running_check_finishes() {
        let plans = diff_ci_checks(
            &known(false),
            &snapshot(
                vec![check("build", Some("ci"), CiBucket::Fail)],
                CiVerdict::Failure,
            ),
        );
        assert_eq!(plans.len(), 1);
        assert!(matches!(
            plans[0],
            CiEventPlan::Finish {
                state: CheckFinishState::Failed,
                ..
            }
        ));
    }

    #[test]
    fn skipping_not_recorded() {
        let plans = diff_ci_checks(
            &BTreeMap::new(),
            &snapshot(
                vec![check("docs", Some("ci"), CiBucket::Skipping)],
                CiVerdict::NoChecks,
            ),
        );
        assert!(plans.is_empty());
    }

    #[test]
    fn rerun_after_finish_starts_new() {
        let plans = diff_ci_checks(
            &known(true),
            &snapshot(
                vec![check("build", Some("ci"), CiBucket::Pending)],
                CiVerdict::Pending,
            ),
        );
        assert_eq!(plans.len(), 1);
        assert!(matches!(plans[0], CiEventPlan::Start { .. }));
    }

    #[test]
    fn finished_terminal_check_is_not_restarted() {
        for bucket in [CiBucket::Pass, CiBucket::Fail, CiBucket::Cancel] {
            let plans = diff_ci_checks(
                &known(true),
                &snapshot(vec![check("build", Some("ci"), bucket)], CiVerdict::Success),
            );
            assert!(plans.is_empty());
        }
    }

    #[test]
    fn repeated_success_snapshot_yields_no_duplicate_plans() {
        let mut flow = CiFlowState::new(SHA_A);
        let snap = snapshot(
            vec![check("build", Some("ci"), CiBucket::Pass)],
            CiVerdict::Success,
        );
        let first = flow.observe_snapshot(&snap);
        assert_eq!(first.plans.len(), 2);
        for plan in &first.plans {
            match plan {
                CiEventPlan::Start { key, .. } => {
                    flow.record_started(key.clone(), CheckId::generate());
                }
                CiEventPlan::Finish { key, .. } => flow.record_finished(key),
            }
        }
        let second = flow.observe_snapshot(&snap);
        assert_eq!(second.status, CiStatus::Success);
        assert!(second.plans.is_empty());
    }

    #[test]
    fn cancel_maps_to_cancelled() {
        let plans = diff_ci_checks(
            &known(false),
            &snapshot(
                vec![check("build", Some("ci"), CiBucket::Cancel)],
                CiVerdict::Failure,
            ),
        );
        assert!(matches!(
            plans[0],
            CiEventPlan::Finish {
                state: CheckFinishState::Cancelled,
                ..
            }
        ));
    }

    #[test]
    fn same_name_different_workflow_distinct() {
        let plans = diff_ci_checks(
            &BTreeMap::new(),
            &snapshot(
                vec![
                    check("build", Some("ci"), CiBucket::Pending),
                    check("build", Some("release"), CiBucket::Pending),
                ],
                CiVerdict::Pending,
            ),
        );
        assert_eq!(plans.len(), 2);
        let keys: Vec<&str> = plans
            .iter()
            .map(|p| match p {
                CiEventPlan::Start { key, .. } => key.as_str(),
                CiEventPlan::Finish { key, .. } => key.as_str(),
            })
            .collect();
        assert_ne!(keys[0], keys[1]);
    }

    #[test]
    fn no_checks_is_not_acceptable() {
        let mut flow = CiFlowState::new(SHA_A);
        let obs = flow.observe_snapshot(&snapshot(Vec::new(), CiVerdict::NoChecks));
        assert_eq!(obs.status, CiStatus::NoChecks);
        assert!(!obs.accept_allowed());
        assert!(obs.plans.is_empty());
    }

    #[test]
    fn head_changed_stops_without_plans() {
        let mut flow = CiFlowState::new(SHA_A);
        let mut snap = snapshot(
            vec![check("build", Some("ci"), CiBucket::Pass)],
            CiVerdict::Success,
        );
        snap.head_sha = SHA_B.into();
        let obs = flow.observe_snapshot(&snap);
        assert_eq!(
            obs.status,
            CiStatus::HeadChanged {
                expected: SHA_A.into(),
                found: SHA_B.into(),
            }
        );
        assert!(obs.plans.is_empty());
        assert!(flow.is_stopped());
    }

    #[test]
    fn failure_repairs_once_per_head() {
        let mut flow = CiFlowState::new(SHA_A);
        let snap = snapshot(
            vec![check("build", Some("ci"), CiBucket::Fail)],
            CiVerdict::Failure,
        );
        let first = flow.observe_snapshot(&snap);
        assert!(matches!(first.decision, CiDecision::Repair { .. }));
        let second = flow.observe_snapshot(&snap);
        assert_eq!(second.decision, CiDecision::AlreadyRepairedForHead);
    }

    #[test]
    fn gh_outage_backs_off() {
        let mut flow = CiFlowState::new(SHA_A);
        for _ in 0..3 {
            let obs = flow.observe_error(&GhError::Failed);
            assert!(matches!(obs.status, CiStatus::Unavailable { .. }));
        }
        assert_eq!(flow.next_poll_delay(), Duration::from_secs(240));
    }
}
