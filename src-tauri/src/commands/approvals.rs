//! Approval commands (P4-3a). The frontend sends only ids, the decision and the fingerprint it
//! showed; the backend fixes the actor to `user` (`ApprovalService::resolve_by_user`). Policy
//! decisions never come from here.
//!
//! IPC-only values (CONVENTIONS §0 rule 10 (a); P4-4 mirrors them to TS through
//! `src-tauri/tests/fixtures/ipc/approval_values.json`): the error codes of
//! [`approval_error_code`], the `decision` parameter ([`Decision`]), [`PolicyHint`], the `kind`
//! of a [`Segment`] and the `effect` of a [`ReportedChange`]. A
//! malformed task or approval id is `not_found`, like an unknown one; a malformed fingerprint is
//! `fingerprint_mismatch` (it cannot be the one shown).

use agentdock_core::{ApprovalId, ApprovalSource, PolicyClass, Sha256Hex, TaskId, Timestamp};
use agentdock_orchestrator::{
    ApprovalError, PendingApproval, ReportedChange, Revealed, Segment, UserDecision,
};
use serde::{Deserialize, Serialize};

use crate::commands::IpcError;
use crate::state::AppState;

/// What the approval card may say about the policy (IPC-only). A pending approval always waits
/// for the user, so `approvals_pending` returns `ask_user`; the other two describe resolutions
/// a policy made (P4-4 shows them in the card's history).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyHint {
    AskUser,
    PolicyDenied,
    PolicyApproved,
}

/// The `decision` parameter of `approval_resolve` (IPC-only): `"approve"` or `"deny"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Approve,
    Deny,
}

impl From<Decision> for UserDecision {
    fn from(d: Decision) -> Self {
        match d {
            Decision::Approve => UserDecision::Approve,
            Decision::Deny => UserDecision::Deny,
        }
    }
}

/// One pending approval as the approval card shows it. `Debug` prints sizes and flags only: the
/// display form of `command` and `locations` may hold a secret.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct ApprovalView {
    pub approval_id: ApprovalId,
    pub task_id: TaskId,
    pub source: ApprovalSource,
    /// `acp_permission` only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub classified_kind: Option<PolicyClass>,
    /// `tool_call` or an `OperationKind`.
    pub operation_kind: String,
    /// Redacted by the backend when it was requested; render as text, never as HTML. Written by
    /// the agent: a description, never the command (#135 review B1).
    pub title: String,
    /// ACP permissions: the input the classifier read (`rawInput`); host-policy approvals: the
    /// operation's target. Redacted for display; absent when the backend has none. Segments: a
    /// marker AgentDock wrote is a segment the card draws as an element, and text is always text
    /// (#176 round 2 review).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<Vec<Segment>>,
    /// `command` was longer than the bound and was cut (it ends with a truncation segment).
    pub command_truncated: bool,
    /// A redaction rule replaced part of `command`: approving needs `approval_reveal` first
    /// (#149 round 2 review).
    pub command_redacted: bool,
    /// `toolCall.locations[].path`, redacted for display, as segments.
    pub locations: Vec<Vec<Segment>>,
    /// A redaction rule replaced part of a location or of a reported path; like
    /// `command_redacted`.
    pub locations_redacted: bool,
    /// What the agent reported about this tool call before it asked, unverified (#253): only for
    /// a request that shows neither input nor content.
    pub reported_changes: Vec<ReportedChange>,
    /// The agent reported more changes than `reported_changes` lists.
    pub reported_more: bool,
    /// A file change that shows neither input nor content, and nothing was reported either.
    pub changes_unseen: bool,
    /// Text of `command`, a location or a reported path looks like a marker: a warning, never a reason to refuse.
    pub marker_lookalike: bool,
    /// The card cannot show all of what runs (a length bound cut the command, its original or a
    /// location): approving is `incomplete`, only denying is possible (#149 round 3 review).
    pub incomplete: bool,
    /// The agent's own review of this request (`_meta.antigravity.autoReview`), redacted and cut:
    /// a remark of the agent, never a decision, and not part of the fingerprint (P3-12).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_review: Option<String>,
    /// What the user approves; sent back unchanged with the decision. For ACP permissions this is
    /// **not** the `operation_fingerprint` of the stored event: a per-process keyed hash that also
    /// binds the raw input, `command`, its flags and `locations`.
    pub operation_fingerprint: Sha256Hex,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<Timestamp>,
    /// No policy may approve this class (`agentdock_policy::requires_user`).
    pub user_only: bool,
    pub policy_hint: PolicyHint,
}

impl ApprovalView {
    fn of(task_id: &TaskId, p: PendingApproval) -> Self {
        ApprovalView {
            approval_id: p.approval_id,
            task_id: task_id.clone(),
            source: p.source,
            classified_kind: p.classified_kind,
            operation_kind: p.operation_kind,
            title: p.title,
            command: p.command,
            command_truncated: p.command_truncated,
            command_redacted: p.command_redacted,
            locations: p.locations,
            locations_redacted: p.locations_redacted,
            reported_changes: p.reported_changes,
            reported_more: p.reported_more,
            changes_unseen: p.changes_unseen,
            marker_lookalike: p.marker_lookalike,
            incomplete: p.incomplete,
            agent_review: p.agent_review,
            operation_fingerprint: p.operation_fingerprint,
            expires_at: p.expires_at,
            user_only: p.user_only,
            policy_hint: PolicyHint::AskUser,
        }
    }
}

impl std::fmt::Debug for ApprovalView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApprovalView")
            .field("approval_id", &self.approval_id)
            .field("task_id", &self.task_id)
            .field("source", &self.source)
            .field("classified_kind", &self.classified_kind)
            .field("operation_kind", &self.operation_kind)
            .field("title_chars", &self.title.len())
            .field("command_segments", &self.command.as_ref().map(Vec::len))
            .field("command_truncated", &self.command_truncated)
            .field("command_redacted", &self.command_redacted)
            .field("locations", &self.locations.len())
            .field("locations_redacted", &self.locations_redacted)
            .field("reported_changes", &self.reported_changes.len())
            .field("reported_more", &self.reported_more)
            .field("changes_unseen", &self.changes_unseen)
            .field("marker_lookalike", &self.marker_lookalike)
            .field("incomplete", &self.incomplete)
            .field("has_agent_review", &self.agent_review.is_some())
            .field("operation_fingerprint", &self.operation_fingerprint)
            .field("expires_at", &self.expires_at)
            .field("user_only", &self.user_only)
            .field("policy_hint", &self.policy_hint)
            .finish()
    }
}

/// The stable IPC code of every `ApprovalError` variant.
pub fn approval_error_code(err: &ApprovalError) -> &'static str {
    match err {
        ApprovalError::NotFound => "not_found",
        ApprovalError::NotPending => "not_pending",
        ApprovalError::Expired => "expired",
        ApprovalError::WrongTask => "wrong_task",
        ApprovalError::FingerprintMismatch => "fingerprint_mismatch",
        ApprovalError::RevealRequired => "reveal_required",
        ApprovalError::Incomplete => "incomplete",
        ApprovalError::Rejected(_) => "rejected",
    }
}

/// The original input of one approval card (`approval_reveal`). Unredacted: the frontend keeps it
/// in component state only and drops it with the card; nothing here logs or stores it.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct ApprovalRevealView {
    /// Absent when the card has no command.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    pub locations: Vec<String>,
    /// The paths of `ApprovalView::reported_changes`, in the same order.
    pub reported: Vec<String>,
}

impl std::fmt::Debug for ApprovalRevealView {
    // Never print the unredacted input.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApprovalRevealView").finish_non_exhaustive()
    }
}

impl From<Revealed> for ApprovalRevealView {
    fn from(r: Revealed) -> Self {
        ApprovalRevealView {
            command: r.command,
            locations: r.locations,
            reported: r.reported,
        }
    }
}

fn approval_error(err: ApprovalError) -> IpcError {
    let message = match &err {
        // The store's text may name internal details; the code says enough.
        ApprovalError::Rejected(_) => "the approval could not be recorded".to_string(),
        other => other.to_string(),
    };
    IpcError {
        code: approval_error_code(&err).to_string(),
        message,
    }
}

fn task_id(id: &str) -> Result<TaskId, IpcError> {
    TaskId::parse(id).map_err(|_| approval_error(ApprovalError::NotFound))
}

/// The task's pending approvals, oldest first.
#[tauri::command]
pub async fn approvals_pending(
    state: tauri::State<'_, AppState>,
    task_id: String,
) -> Result<Vec<ApprovalView>, IpcError> {
    approvals_pending_in(&state, task_id).await
}

/// Body of `approvals_pending`.
pub(crate) async fn approvals_pending_in(
    state: &AppState,
    task: String,
) -> Result<Vec<ApprovalView>, IpcError> {
    let ready = state.ready()?;
    let task = task_id(&task)?;
    let pending = ready
        .approvals
        .pending(&task)
        .await
        .map_err(approval_error)?;
    Ok(pending
        .into_iter()
        .map(|p| ApprovalView::of(&task, p))
        .collect())
}

/// The user's decision on one approval card. `fingerprint` is the `operation_fingerprint` the
/// card showed.
#[tauri::command]
pub async fn approval_resolve(
    state: tauri::State<'_, AppState>,
    task_id: String,
    approval_id: String,
    decision: Decision,
    fingerprint: String,
) -> Result<(), IpcError> {
    approval_resolve_in(&state, task_id, approval_id, decision, fingerprint).await
}

/// Body of `approval_resolve`.
pub(crate) async fn approval_resolve_in(
    state: &AppState,
    task: String,
    approval: String,
    decision: Decision,
    fingerprint: String,
) -> Result<(), IpcError> {
    let ready = state.ready()?;
    let task = task_id(&task)?;
    let approval =
        ApprovalId::parse(&approval).map_err(|_| approval_error(ApprovalError::NotFound))?;
    let shown = Sha256Hex::parse(&fingerprint)
        .map_err(|_| approval_error(ApprovalError::FingerprintMismatch))?;
    ready
        .approvals
        .resolve_by_user(&task, &approval, decision.into(), &shown)
        .await
        .map_err(approval_error)
}

/// The original input of a card that hid part of it (#149 round 2 review). The backend records
/// the reveal; approving such a card without it is `reveal_required`. Same errors as
/// `approval_resolve` for the ids.
#[tauri::command]
pub async fn approval_reveal(
    state: tauri::State<'_, AppState>,
    task_id: String,
    approval_id: String,
) -> Result<ApprovalRevealView, IpcError> {
    approval_reveal_in(&state, task_id, approval_id).await
}

/// Body of `approval_reveal`.
pub(crate) async fn approval_reveal_in(
    state: &AppState,
    task: String,
    approval: String,
) -> Result<ApprovalRevealView, IpcError> {
    let ready = state.ready()?;
    let task = task_id(&task)?;
    let approval =
        ApprovalId::parse(&approval).map_err(|_| approval_error(ApprovalError::NotFound))?;
    ready
        .approvals
        .reveal(&task, &approval)
        .await
        .map(ApprovalRevealView::from)
        .map_err(approval_error)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agentdock_orchestrator::ReportedEffect;
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use tauri::async_runtime::block_on;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent dock 測試-approvals-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ready_state(dir: &Path) -> AppState {
        let state = AppState::default();
        let boot = crate::bootstrap::bootstrap(crate::bootstrap::BootstrapInput {
            data_dir: dir.join("app data"),
            host_env: &[],
            home_dirs: vec![],
            now: Timestamp::now(),
        })
        .unwrap();
        state.set(Ok(Arc::new(boot)));
        state
    }

    fn fingerprint() -> String {
        "a".repeat(64)
    }

    #[test]
    fn error_codes_are_distinct_snake_case() {
        let all = [
            ApprovalError::NotFound,
            ApprovalError::NotPending,
            ApprovalError::Expired,
            ApprovalError::WrongTask,
            ApprovalError::FingerprintMismatch,
            ApprovalError::RevealRequired,
            ApprovalError::Incomplete,
            ApprovalError::Rejected("x".into()),
        ];
        // A new variant fails to compile here until it is listed above.
        for err in &all {
            match err {
                ApprovalError::NotFound
                | ApprovalError::NotPending
                | ApprovalError::Expired
                | ApprovalError::WrongTask
                | ApprovalError::FingerprintMismatch
                | ApprovalError::RevealRequired
                | ApprovalError::Incomplete
                | ApprovalError::Rejected(_) => {}
            }
        }
        let codes: BTreeSet<&str> = all.iter().map(approval_error_code).collect();
        assert_eq!(codes.len(), all.len(), "two variants share a code");
        for code in codes {
            assert!(code.chars().all(|c| c.is_ascii_lowercase() || c == '_'));
        }
        let rejected = approval_error(ApprovalError::Rejected("SQL detail".into()));
        assert!(!rejected.message.contains("SQL"), "{rejected:?}");
    }

    #[test]
    fn decision_and_hint_wire_values() {
        for (text, want) in [
            ("approve", UserDecision::Approve),
            ("deny", UserDecision::Deny),
        ] {
            let d: Decision = serde_json::from_value(serde_json::json!(text)).unwrap();
            assert_eq!(UserDecision::from(d), want);
        }
        // The actor or a state can never be sent instead of a decision.
        for bad in ["approved", "user", "policy", "Approve", ""] {
            assert!(serde_json::from_value::<Decision>(serde_json::json!(bad)).is_err());
        }
        for (hint, want) in [
            (PolicyHint::AskUser, "ask_user"),
            (PolicyHint::PolicyDenied, "policy_denied"),
            (PolicyHint::PolicyApproved, "policy_approved"),
        ] {
            match hint {
                PolicyHint::AskUser | PolicyHint::PolicyDenied | PolicyHint::PolicyApproved => {}
            }
            assert_eq!(serde_json::to_value(hint).unwrap(), want);
        }
    }

    #[test]
    fn approval_view_shape() {
        let view = ApprovalView {
            approval_id: ApprovalId::parse("apr_01JD0000000000000000000000").unwrap(),
            task_id: TaskId::parse("tsk_01JD0000000000000000000000").unwrap(),
            source: ApprovalSource::AcpPermission,
            classified_kind: Some(PolicyClass::Command),
            operation_kind: "tool_call".into(),
            title: "<b>Run tests</b>".into(),
            command: None,
            command_truncated: false,
            command_redacted: false,
            locations: vec![],
            locations_redacted: false,
            reported_changes: vec![],
            reported_more: false,
            changes_unseen: false,
            marker_lookalike: false,
            incomplete: false,
            agent_review: None,
            operation_fingerprint: Sha256Hex::parse(&fingerprint()).unwrap(),
            expires_at: Some(Timestamp::parse("2026-12-04T02:10:00.000Z").unwrap()),
            user_only: false,
            policy_hint: PolicyHint::AskUser,
        };
        // Without a command the field is absent (the card says so; the title never stands in).
        assert_eq!(
            serde_json::to_value(&view).unwrap(),
            serde_json::json!({
                "approval_id": "apr_01JD0000000000000000000000",
                "task_id": "tsk_01JD0000000000000000000000",
                "source": "acp_permission",
                "classified_kind": "command",
                "operation_kind": "tool_call",
                "title": "<b>Run tests</b>",
                "command_truncated": false,
                "command_redacted": false,
                "locations": [],
                "locations_redacted": false,
                "reported_changes": [],
                "reported_more": false,
                "changes_unseen": false,
                "marker_lookalike": false,
                "incomplete": false,
                "operation_fingerprint": fingerprint(),
                "expires_at": "2026-12-04T02:10:00.000Z",
                "user_only": false,
                "policy_hint": "ask_user"
            })
        );
        // `Debug` never prints what the card shows.
        let shown = ApprovalView {
            command: Some(vec![Segment::Text {
                text: "curl -H 'Authorization: Bearer s3cr3t' x".into(),
            }]),
            locations: vec![vec![Segment::Text {
                text: "src/s3cr3t".into(),
            }]],
            reported_changes: vec![ReportedChange {
                path: vec![Segment::Text {
                    text: "to/s3cr3t".into(),
                }],
                effect: ReportedEffect::Edited,
                listed: false,
            }],
            agent_review: Some("s3cr3t".into()),
            ..view
        };
        assert!(!format!("{shown:?}").contains("s3cr3t"), "{shown:?}");
    }

    /// The view and the reveal say what the service says, field by field.
    #[test]
    fn the_report_reaches_the_ipc_views() {
        let text = |t: &str| vec![Segment::Text { text: t.into() }];
        let task = TaskId::generate();
        let view = |reported_more, changes_unseen| {
            let pending = PendingApproval {
                approval_id: ApprovalId::generate(),
                source: ApprovalSource::AcpPermission,
                operation_kind: "tool_call".into(),
                classified_kind: Some(PolicyClass::WorkspaceEdit),
                title: "Edit files".into(),
                command: None,
                command_truncated: false,
                command_redacted: false,
                locations: vec![text("old.rs")],
                locations_redacted: false,
                reported_changes: vec![ReportedChange {
                    path: text("new.rs"),
                    effect: ReportedEffect::Edited,
                    listed: false,
                }],
                reported_more,
                changes_unseen,
                marker_lookalike: false,
                incomplete: false,
                agent_review: None,
                operation_fingerprint: Sha256Hex::parse(&fingerprint()).unwrap(),
                expires_at: None,
                user_only: false,
            };
            let changes = pending.reported_changes.clone();
            let view = ApprovalView::of(&task, pending);
            assert_eq!(view.reported_changes, changes);
            assert_eq!(view.locations, [text("old.rs")]);
            (view.reported_more, view.changes_unseen)
        };
        for flags in [(false, false), (true, false), (false, true)] {
            assert_eq!(view(flags.0, flags.1), flags);
        }
        let reveal = ApprovalRevealView::from(Revealed {
            command: Some("ls".into()),
            locations: vec!["old.rs".into()],
            reported: vec!["new.rs".into()],
        });
        assert_eq!(reveal.command.as_deref(), Some("ls"));
        assert_eq!(reveal.locations, ["old.rs"]);
        assert_eq!(reveal.reported, ["new.rs"]);
    }

    /// The reveal shape; its `Debug` never prints the unredacted input.
    #[test]
    fn reveal_view_shape() {
        let view = ApprovalRevealView {
            command: Some("curl -H 'Cookie: s3cr3t' x".into()),
            locations: vec!["src/s3cr3t".into()],
            reported: vec!["to/s3cr3t".into()],
        };
        assert_eq!(
            serde_json::to_value(&view).unwrap(),
            serde_json::json!({
                "command": "curl -H 'Cookie: s3cr3t' x",
                "locations": ["src/s3cr3t"],
                "reported": ["to/s3cr3t"]
            })
        );
        assert!(!format!("{view:?}").contains("s3cr3t"));
        let none = ApprovalRevealView {
            command: None,
            locations: vec![],
            reported: vec![],
        };
        assert_eq!(
            serde_json::to_value(&none).unwrap(),
            serde_json::json!({"locations": [], "reported": []})
        );
    }

    /// Every body refuses before Ready (`starting`) and writes nothing.
    #[test]
    fn approval_commands_are_refused_until_ready() {
        let state = AppState::default();
        let task = TaskId::generate().to_string();
        let err = block_on(approvals_pending_in(&state, task.clone())).unwrap_err();
        assert_eq!(err.code, "starting");
        let err = block_on(approval_reveal_in(
            &state,
            task.clone(),
            ApprovalId::generate().to_string(),
        ))
        .unwrap_err();
        assert_eq!(err.code, "starting");
        let err = block_on(approval_resolve_in(
            &state,
            task,
            ApprovalId::generate().to_string(),
            Decision::Approve,
            fingerprint(),
        ))
        .unwrap_err();
        assert_eq!(err.code, "starting");
    }

    #[test]
    fn malformed_and_unknown_ids_are_not_found() {
        let dir = temp_dir("ids");
        let state = ready_state(&dir);
        let task = TaskId::generate().to_string();
        assert!(block_on(approvals_pending_in(&state, task.clone()))
            .unwrap()
            .is_empty());
        let code = |task: &str, approval: &str, fp: &str| {
            block_on(approval_resolve_in(
                &state,
                task.into(),
                approval.into(),
                Decision::Approve,
                fp.into(),
            ))
            .unwrap_err()
            .code
        };
        let approval = ApprovalId::generate().to_string();
        assert_eq!(code("not-a-task", &approval, &fingerprint()), "not_found");
        assert_eq!(code(&task, "apr_bad", &fingerprint()), "not_found");
        assert_eq!(code(&task, &approval, &fingerprint()), "not_found");
        assert_eq!(code(&task, &approval, "xyz"), "fingerprint_mismatch");
        let reveal = |task: &str, approval: &str| {
            block_on(approval_reveal_in(&state, task.into(), approval.into()))
                .unwrap_err()
                .code
        };
        assert_eq!(reveal("not-a-task", &approval), "not_found");
        assert_eq!(reveal(&task, "apr_bad"), "not_found");
        assert_eq!(reveal(&task, &approval), "not_found");
        assert_eq!(
            block_on(approvals_pending_in(&state, "bad".into()))
                .unwrap_err()
                .code,
            "not_found"
        );
        drop(state);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
