//! `task.*` payloads.

use serde::{Deserialize, Serialize};

use super::common::{AcknowledgementMethod, Failure, Interruption};
use super::PayloadRules;
use crate::enums::{ApprovalReturnState, ResumePhase, TaskState, TaskTrigger};
use crate::ids::{AdapterId, ApprovalId, CheckId, CheckpointId, GitSha, OperationId, Sha256Hex};
use crate::time::Timestamp;

pub mod rule {
    pub const CREATED_STATE: &str = "task.created: state must be queued";
    pub const INTERRUPTION: &str =
        "task.state_changed: interruption is required exactly when to is interrupted";
    pub const FAILURE: &str = "task.state_changed: failure is required exactly when to is failed";
    pub const AWAITING_APPROVAL_TO: &str =
        "task.state_changed: entering awaiting_approval requires return_state and approval_id";
    pub const AWAITING_APPROVAL_FROM: &str =
        "task.state_changed: leaving awaiting_approval requires approval_id";
    pub const PREPARING_RESUME_PHASE: &str =
        "task.state_changed: preparing to verifying/review/pr/ci requires resume_phase";
    pub const RESUME_REQUIRES_PHASE: &str =
        "task.state_changed: interrupted to queued requires resume_phase";
    pub const RETRY_WITH_RESUME_PHASE: &str =
        "task.state_changed: failed to queued (retry) must not carry resume_phase";
    pub const ACCEPTANCE_ACK_TRANSITION: &str =
        "task.state_changed: acceptance_ack only on review to pr/completed (T28/T29)";
    pub const ACCEPTANCE_ACK_ITEMS: &str =
        "task.state_changed: acceptance_ack.unverified_item_ids holds 1 to 64 item ids";
    pub const ACCEPTANCE_ITEM_ID: &str =
        "task.acceptance_recorded: item_id is required exactly when change is item_changed";
    pub const CHECKLIST_VERSION: &str = "task.acceptance_recorded: checklist version must be 1";
    pub const CHECKLIST_ITEMS: &str =
        "task.acceptance_recorded: a checklist holds 1 to 64 items with unique item_id";
    pub const ACCEPTANCE_ITEM_ID_SHAPE: &str = "acceptance item ids match ^ac_[a-z0-9_]{1,40}$";
}

/// Most items of one acceptance checklist, and of one `acceptance_ack` (schema `maxItems`).
pub const MAX_ACCEPTANCE_ITEMS: usize = 64;

/// Schema `AcceptanceItemId`: `ac_` and 1 to 40 of `[a-z0-9_]`.
pub fn is_acceptance_item_id(s: &str) -> bool {
    s.strip_prefix("ac_").is_some_and(|rest| {
        (1..=40).contains(&rest.len())
            && rest
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    })
}

/// User opt-in for unattended resume. Crash-related interruptions are never auto-resumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoResumePolicy {
    pub on_quota_reset: bool,
    pub on_rate_limit: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskCreatedPayload {
    pub objective: String,
    /// Must be `Queued` (schema `const`), enforced by `validate()`.
    pub state: TaskState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    /// Absent in events written before the field existed (#169); replay must keep reading them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_id: Option<AdapterId>,
    pub auto_resume_policy: AutoResumePolicy,
}

impl PayloadRules for TaskCreatedPayload {
    fn validate(&self) -> Result<(), &'static str> {
        if self.state != TaskState::Queued {
            return Err(rule::CREATED_STATE);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskStateChangedPayload {
    pub from: TaskState,
    pub to: TaskState,
    pub trigger: TaskTrigger,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_phase: Option<ResumePhase>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_state: Option<ApprovalReturnState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<ApprovalId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interruption: Option<Interruption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<Failure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_id: Option<CheckpointId>,
    /// T28 / T29 only: the items of the latest checklist that are not passed (P2-8c).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance_ack: Option<AcceptanceAck>,
}

impl PayloadRules for TaskStateChangedPayload {
    /// Schema `TaskStateChangedPayload.allOf`: 8 clauses (count pinned by `payload_schema_sync::allof_clause_counts_match_the_transcription`).
    fn validate(&self) -> Result<(), &'static str> {
        use TaskState as S;
        // 1. interruption <=> to == interrupted
        if (self.to == S::Interrupted) != self.interruption.is_some() {
            return Err(rule::INTERRUPTION);
        }
        // 2. failure <=> to == failed
        if (self.to == S::Failed) != self.failure.is_some() {
            return Err(rule::FAILURE);
        }
        // 3. to == awaiting_approval => return_state and approval_id
        if self.to == S::AwaitingApproval
            && (self.return_state.is_none() || self.approval_id.is_none())
        {
            return Err(rule::AWAITING_APPROVAL_TO);
        }
        // 4. from == awaiting_approval => approval_id
        if self.from == S::AwaitingApproval && self.approval_id.is_none() {
            return Err(rule::AWAITING_APPROVAL_FROM);
        }
        // 5. preparing -> verifying/review/pr/ci => resume_phase
        if self.from == S::Preparing
            && matches!(self.to, S::Verifying | S::Review | S::Pr | S::Ci)
            && self.resume_phase.is_none()
        {
            return Err(rule::PREPARING_RESUME_PHASE);
        }
        // 6. interrupted -> queued => resume_phase
        if self.from == S::Interrupted && self.to == S::Queued && self.resume_phase.is_none() {
            return Err(rule::RESUME_REQUIRES_PHASE);
        }
        // 7. failed -> queued (retry) => no resume_phase (mutation r4_retry_with_resume_phase)
        if self.from == S::Failed && self.to == S::Queued && self.resume_phase.is_some() {
            return Err(rule::RETRY_WITH_RESUME_PHASE);
        }
        // 8. acceptance_ack => review -> pr/completed (T28 / T29)
        if let Some(ack) = &self.acceptance_ack {
            if !(self.from == S::Review && matches!(self.to, S::Pr | S::Completed)) {
                return Err(rule::ACCEPTANCE_ACK_TRANSITION);
            }
            ack.validate()?;
        }
        if let Some(interruption) = &self.interruption {
            interruption.validate()?;
        }
        if let Some(failure) = &self.failure {
            failure.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointWorktree {
    pub head_sha: GitSha,
    pub branch: String,
    pub dirty: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_sha256: Option<Sha256Hex>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskCheckpointRecordedPayload {
    pub checkpoint_id: CheckpointId,
    pub phase: TaskState,
    pub through_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<CheckpointWorktree>,
    pub open_operation_ids: Vec<OperationId>,
    pub pending_approval_ids: Vec<ApprovalId>,
}

impl PayloadRules for TaskCheckpointRecordedPayload {}

/// The user viewed the task's result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskOutcomeAcknowledgedPayload {
    pub acknowledged_state: TaskState,
    pub method: AcknowledgementMethod,
}

impl PayloadRules for TaskOutcomeAcknowledgedPayload {}

/// The user changed the task's `auto_resume_policy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskPolicyUpdatedPayload {
    pub auto_resume_policy: AutoResumePolicy,
}

impl PayloadRules for TaskPolicyUpdatedPayload {}

string_enum!(TaskDeletedFinalState {
    Completed,
    Cancelled,
    Failed
});

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskDeletedPayload {
    pub final_state: TaskDeletedFinalState,
    pub events_tombstoned: u64,
}

impl PayloadRules for TaskDeletedPayload {}

string_enum!(AcceptanceStatus {
    Failing,
    Claimed,
    Passed
});
string_enum!(AcceptanceChange {
    Defined,
    ItemChanged
});

/// How an acceptance item is verified (schema `AcceptanceItem.verification`, tagged by `kind`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Verification {
    /// A passed `check.finished` of this name verifies it.
    Check { check_name: String },
    /// Only the user confirms it.
    Manual,
}

/// Why an item is `passed` (schema `AcceptanceItem.evidence`, one of two shapes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AcceptanceEvidence {
    /// A passed `check.finished` of the task, cited by the orchestrator.
    Check { check_id: CheckId },
    /// The user confirmed the item.
    UserConfirmed { user_confirmed_at: Timestamp },
}

/// One acceptance criterion of a task (P6-3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptanceItem {
    pub item_id: String,
    /// Redacted.
    pub description: String,
    pub verification: Verification,
    pub status: AcceptanceStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<AcceptanceEvidence>,
}

/// A task's acceptance checklist: version 1, 1 to 64 items, unique `item_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptanceChecklist {
    pub version: u8,
    pub items: Vec<AcceptanceItem>,
}

impl PayloadRules for AcceptanceChecklist {
    fn validate(&self) -> Result<(), &'static str> {
        if self.version != 1 {
            return Err(rule::CHECKLIST_VERSION);
        }
        if !(1..=MAX_ACCEPTANCE_ITEMS).contains(&self.items.len()) {
            return Err(rule::CHECKLIST_ITEMS);
        }
        let mut seen = std::collections::BTreeSet::new();
        for item in &self.items {
            if !is_acceptance_item_id(&item.item_id) {
                return Err(rule::ACCEPTANCE_ITEM_ID_SHAPE);
            }
            if !seen.insert(item.item_id.as_str()) {
                return Err(rule::CHECKLIST_ITEMS);
            }
        }
        Ok(())
    }
}

/// The task's acceptance checklist after a change (P2-8c; written by P6-3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskAcceptanceRecordedPayload {
    pub change: AcceptanceChange,
    pub checklist: AcceptanceChecklist,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
}

impl PayloadRules for TaskAcceptanceRecordedPayload {
    /// Schema `TaskAcceptanceRecordedPayload.allOf`: 1 clause.
    fn validate(&self) -> Result<(), &'static str> {
        if (self.change == AcceptanceChange::ItemChanged) != self.item_id.is_some() {
            return Err(rule::ACCEPTANCE_ITEM_ID);
        }
        if let Some(id) = &self.item_id {
            if !is_acceptance_item_id(id) {
                return Err(rule::ACCEPTANCE_ITEM_ID_SHAPE);
            }
        }
        self.checklist.validate()
    }
}

/// T28 / T29: the user moves the task on although these items are not passed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptanceAck {
    pub unverified_item_ids: Vec<String>,
}

impl PayloadRules for AcceptanceAck {
    fn validate(&self) -> Result<(), &'static str> {
        if !(1..=MAX_ACCEPTANCE_ITEMS).contains(&self.unverified_item_ids.len()) {
            return Err(rule::ACCEPTANCE_ACK_ITEMS);
        }
        if !self
            .unverified_item_ids
            .iter()
            .all(|id| is_acceptance_item_id(id))
        {
            return Err(rule::ACCEPTANCE_ITEM_ID_SHAPE);
        }
        Ok(())
    }
}
