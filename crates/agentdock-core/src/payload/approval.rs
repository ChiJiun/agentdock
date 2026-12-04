//! `approval.*` payloads.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::common::{is_snake_name, AcpPermissionContext};
use super::PayloadRules;
use crate::enums::{
    ApprovalReturnState, ApprovalScope, ApprovalSource, OperationKind, PolicyClass,
};
use crate::ids::{ApprovalId, OperationId, Sha256Hex};
use crate::time::Timestamp;

pub mod rule {
    pub const OPERATION_KIND_SHAPE: &str =
        "approval.requested: operation_kind must match ^[a-z][a-z0-9_]{0,63}$";
    pub const ACP_SHAPE: &str =
        "approval.requested: source acp_permission requires operation_kind tool_call, acp and classified_kind";
    pub const HOST_POLICY_SHAPE: &str =
        "approval.requested: source host_policy requires operation_id and an OperationKind operation_kind, and forbids acp and classified_kind";
    pub const ACP_OPTION: &str = "approval.resolved: acp_outcome selected requires option_id";
    pub const REQUEST_KIND_SOURCE: &str =
        "approval.requested: request_kind is only for source acp_permission";
    pub const ANSWERED_OUTCOME: &str =
        "approval.resolved: state answered requires acp_outcome selected";
    pub const REFUSAL_SHAPE: &str =
        "approval.resolved: refusal requires state cancelled and acp_outcome cancelled";
}

string_enum!(RequestKind {
    Permission,
    Question
});
string_enum!(Refusal { Denied, Expired });

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequestedPayload {
    pub approval_id: ApprovalId,
    pub source: ApprovalSource,
    /// `tool_call` for ACP permissions, an `OperationKind` for host-policy approvals.
    pub operation_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classified_kind: Option<PolicyClass>,
    pub operation_fingerprint: Sha256Hex,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<OperationId>,
    pub title: String,
    pub scope: ApprovalScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub return_state: Option<ApprovalReturnState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp: Option<AcpPermissionContext>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<Timestamp>,
    /// `question`: the agent asks the user to pick one of its options (P4-5a). Absent =
    /// `permission`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_kind: Option<RequestKind>,
}

impl PayloadRules for ApprovalRequestedPayload {
    /// Schema `ApprovalRequestedPayload.allOf` (an if/then/else on `source`, and `request_kind`
    /// only with `source: acp_permission`) plus the `operation_kind` pattern.
    fn validate(&self) -> Result<(), &'static str> {
        if !is_snake_name(&self.operation_kind) {
            return Err(rule::OPERATION_KIND_SHAPE);
        }
        match self.source {
            ApprovalSource::AcpPermission => {
                if self.operation_kind != "tool_call"
                    || self.acp.is_none()
                    || self.classified_kind.is_none()
                {
                    return Err(rule::ACP_SHAPE);
                }
            }
            ApprovalSource::HostPolicy => {
                let kind_ok = serde_json::from_value::<OperationKind>(Value::String(
                    self.operation_kind.clone(),
                ))
                .is_ok();
                if self.operation_id.is_none()
                    || self.acp.is_some()
                    || self.classified_kind.is_some()
                    || !kind_ok
                {
                    return Err(rule::HOST_POLICY_SHAPE);
                }
            }
        }
        if self.request_kind.is_some() && self.source != ApprovalSource::AcpPermission {
            return Err(rule::REQUEST_KIND_SOURCE);
        }
        if let Some(acp) = &self.acp {
            acp.validate()?;
        }
        Ok(())
    }
}

string_enum!(ResolvedState {
    Approved,
    Denied,
    Expired,
    Cancelled,
    Invalidated,
    Answered
});
string_enum!(AcpOutcomeKind {
    Selected,
    Cancelled
});

/// What AgentDock answered to `session/request_permission`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpOutcome {
    pub outcome: AcpOutcomeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalResolvedPayload {
    pub approval_id: ApprovalId,
    pub state: ResolvedState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<ApprovalScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_rule_id: Option<String>,
    /// A refusal of a permission request that offered no `reject_*` option, answered
    /// `cancelled` (P4-5b counts it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<Refusal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_outcome: Option<AcpOutcome>,
}

impl PayloadRules for ApprovalResolvedPayload {
    /// Schema `ApprovalResolvedPayload.allOf` (`answered` selects an option; `refusal` is a
    /// `cancelled` answer) plus the `acp_outcome` clause.
    fn validate(&self) -> Result<(), &'static str> {
        let outcome = self.acp_outcome.as_ref().map(|o| o.outcome);
        if self.state == ResolvedState::Answered && outcome != Some(AcpOutcomeKind::Selected) {
            return Err(rule::ANSWERED_OUTCOME);
        }
        if self.refusal.is_some()
            && (self.state != ResolvedState::Cancelled
                || outcome != Some(AcpOutcomeKind::Cancelled))
        {
            return Err(rule::REFUSAL_SHAPE);
        }
        if let Some(outcome) = &self.acp_outcome {
            if outcome.outcome == AcpOutcomeKind::Selected && outcome.option_id.is_none() {
                return Err(rule::ACP_OPTION);
            }
        }
        Ok(())
    }
}
