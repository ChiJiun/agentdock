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

    /// [`Self::new`] with the checks this stay in `ci` already recorded (after a restart).
    pub fn with_known(
        expected_head: impl Into<String>,
        known: BTreeMap<String, KnownCheck>,
    ) -> Self {
        Self {
            known,
            ..Self::new(expected_head)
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
    for (key, check) in merged(&snapshot.checks) {
        if check.bucket == CiBucket::Skipping {
            continue;
        }
        let finish = terminal_state(check.bucket);
        let start = |key: &str| CiEventPlan::Start {
            key: key.to_owned(),
            name: key.to_owned(),
            url: check.link.clone(),
        };
        match known.get(&key) {
            None => {
                plans.push(start(&key));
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
                    plans.push(start(&key));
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

fn terminal_state(bucket: CiBucket) -> Option<CheckFinishState> {
    match bucket {
        CiBucket::Pass => Some(CheckFinishState::Passed),
        CiBucket::Fail => Some(CheckFinishState::Failed),
        CiBucket::Cancel => Some(CheckFinishState::Cancelled),
        CiBucket::Pending | CiBucket::Skipping => None,
    }
}

/// Longest `CheckStartedPayload.name` in `agentdock.schema.json`.
const MAX_LABEL_CHARS: usize = 256;

/// `workflow / name`, or the name alone: both the key of a check and its recorded name, so the
/// known checks can be rebuilt from the store. Labels that become equal (cut, or a `/` in a name)
/// are one check, whose worst row counts.
pub(crate) fn check_label(check: &CiCheck) -> String {
    let label = match &check.workflow {
        Some(workflow) if !workflow.is_empty() => format!("{workflow} / {}", check.name),
        _ => check.name.clone(),
    };
    label.chars().take(MAX_LABEL_CHARS).collect()
}

/// One row per label, the worst bucket wins. `gh` lists a workflow triggered by both `push` and
/// `pull_request` twice.
fn merged(checks: &[CiCheck]) -> BTreeMap<String, CiCheck> {
    let mut rows: BTreeMap<String, CiCheck> = BTreeMap::new();
    for check in checks {
        let worst = rows
            .entry(check_label(check))
            .or_insert_with(|| check.clone());
        if severity(check.bucket) > severity(worst.bucket) {
            *worst = check.clone();
        }
    }
    rows
}

fn severity(bucket: CiBucket) -> u8 {
    match bucket {
        CiBucket::Skipping => 0,
        CiBucket::Pass => 1,
        CiBucket::Pending => 2,
        CiBucket::Cancel => 3,
        CiBucket::Fail => 4,
    }
}

fn failed_names(snapshot: &CiSnapshot) -> Vec<String> {
    merged(&snapshot.checks)
        .into_iter()
        .filter(|(_, c)| matches!(c.bucket, CiBucket::Fail | CiBucket::Cancel))
        .map(|(label, _)| label)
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
            "ci / build".to_owned(),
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

    fn started_names(plans: &[CiEventPlan]) -> Vec<&str> {
        plans
            .iter()
            .filter_map(|p| match p {
                CiEventPlan::Start { name, .. } => Some(name.as_str()),
                CiEventPlan::Finish { .. } => None,
            })
            .collect()
    }

    #[test]
    fn same_name_in_two_workflows_keeps_both_names() {
        let plans = diff_ci_checks(
            &BTreeMap::new(),
            &snapshot(
                vec![
                    check("build", Some("A"), CiBucket::Pending),
                    check("build", Some("B"), CiBucket::Pending),
                    check("build", None, CiBucket::Pending),
                ],
                CiVerdict::Pending,
            ),
        );
        assert_eq!(started_names(&plans), ["A / build", "B / build", "build"]);
    }

    /// A workflow triggered by both `push` and `pull_request` gives two rows with one label.
    #[test]
    fn two_rows_of_one_label_make_one_check() {
        let mut flow = CiFlowState::new(SHA_A);
        let rows = |a, b, verdict| {
            snapshot(
                vec![check("build", Some("ci"), a), check("build", Some("ci"), b)],
                verdict,
            )
        };
        let first = flow.observe_snapshot(&rows(
            CiBucket::Pending,
            CiBucket::Pending,
            CiVerdict::Pending,
        ));
        assert_eq!(started_names(&first.plans), ["ci / build"]);
        assert_eq!(first.plans.len(), 1);
        flow.record_started("ci / build", CheckId::generate());

        let half =
            flow.observe_snapshot(&rows(CiBucket::Pass, CiBucket::Pending, CiVerdict::Pending));
        assert!(half.plans.is_empty(), "{:?}", half.plans);

        for (a, b) in [
            (CiBucket::Pass, CiBucket::Fail),
            (CiBucket::Fail, CiBucket::Pass),
            (CiBucket::Fail, CiBucket::Fail),
        ] {
            let done = flow
                .clone()
                .observe_snapshot(&rows(a, b, CiVerdict::Failure));
            assert_eq!(
                done.plans,
                [CiEventPlan::Finish {
                    key: "ci / build".to_owned(),
                    state: CheckFinishState::Failed,
                }]
            );
            assert_eq!(
                done.status,
                CiStatus::Failure {
                    failed: vec!["ci / build".to_owned()]
                }
            );
        }
    }

    #[test]
    fn the_worst_bucket_of_a_label_wins() {
        use CiBucket::*;
        let worst_first = [Fail, Cancel, Pending, Pass, Skipping];
        for (i, worse) in worst_first.into_iter().enumerate() {
            for better in worst_first.into_iter().skip(i) {
                for pair in [[worse, better], [better, worse]] {
                    let rows = pair.map(|b| check("build", Some("ci"), b));
                    assert_eq!(merged(&rows)["ci / build"].bucket, worse, "{pair:?}");
                }
            }
        }
    }

    /// `CheckStartedPayload.name` is at most 256 characters in the event schema; `gh` rows are
    /// cut to 200 for the workflow and 200 for the name.
    #[test]
    fn a_long_label_fits_the_event_schema() {
        let long = check(&"檢".repeat(200), Some(&"w".repeat(200)), CiBucket::Fail);
        let plans = diff_ci_checks(&BTreeMap::new(), &snapshot(vec![long], CiVerdict::Failure));
        assert_eq!(started_names(&plans)[0].chars().count(), 256);
        let [CiEventPlan::Start { key: started, .. }, CiEventPlan::Finish { key: finished, .. }] =
            plans.as_slice()
        else {
            panic!("{plans:?}");
        };
        assert_eq!(started, finished);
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
