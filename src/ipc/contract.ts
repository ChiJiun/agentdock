/**
 * Schema enums the frontend needs as literal types, mirrored once (CONVENTIONS §0 rule 10 (a)).
 * Authority: `docs/contracts/schema/agentdock.schema.json`; `contract.test.ts` checks every array
 * here against its JSON pointer, and that no array is left unchecked.
 */

/** `/$defs/ConfigValue/properties/status` (P2-8a). */
export const CONFIG_VALUE_STATUSES = ['reported', 'unknown'] as const;
export type ConfigValueStatus = typeof CONFIG_VALUE_STATUSES[number];

/** `/$defs/ConfigValue/properties/source` (P2-8a). */
export const CONFIG_VALUE_SOURCES = ['acp_session_modes', 'acp_config_options', 'acp_agent_info'] as const;
export type ConfigValueSource = typeof CONFIG_VALUE_SOURCES[number];

/** `/$defs/AcceptanceItem/properties/status` (P2-8c). */
export const ACCEPTANCE_STATUSES = ['failing', 'claimed', 'passed'] as const;
export type AcceptanceStatus = typeof ACCEPTANCE_STATUSES[number];

/** The `kind` consts of `/$defs/AcceptanceItem/properties/verification/oneOf` (P2-8c). */
export const VERIFICATION_KINDS = ['check', 'manual'] as const;
export type VerificationKind = typeof VERIFICATION_KINDS[number];

/** `/$defs/PolicyClass` (P4-4). */
export const POLICY_CLASSES = [
  'read_only', 'workspace_edit', 'command', 'config_write', 'git_push', 'pr_write', 'external_write',
  'pr_merge', 'force_push', 'branch_delete', 'worktree_remove', 'destructive_command', 'unclassified',
] as const;
export type PolicyClass = typeof POLICY_CLASSES[number];

/** `/$defs/ApprovalSource` (P4-4). */
export const APPROVAL_SOURCES = ['acp_permission', 'host_policy'] as const;
export type ApprovalSource = typeof APPROVAL_SOURCES[number];

/** `/$defs/ApprovalState` (P4-4). */
export const APPROVAL_STATES = ['pending', 'approved', 'denied', 'expired', 'cancelled', 'invalidated', 'answered'] as const;
export type ApprovalState = typeof APPROVAL_STATES[number];

/** `/$defs/CheckState` (P6-2). */
export const CHECK_STATES = ['running', 'passed', 'failed', 'errored', 'cancelled', 'outcome_unknown'] as const;
export type CheckState = typeof CHECK_STATES[number];

/** `/$defs/SessionRole` (P8-6a). */
export const SESSION_ROLES = ['primary', 'implementation', 'review', 'repair', 'explore', 'subtask'] as const;
export type SessionRole = typeof SESSION_ROLES[number];

/** `/$defs/SessionState` (P8-6a). */
export const SESSION_STATES = [
  'starting', 'idle', 'active', 'awaiting_permission', 'suspended', 'disconnected', 'closed', 'failed',
] as const;
export type SessionState = typeof SESSION_STATES[number];

/** `/$defs/SessionReviewVerdictRecordedPayload/properties/verdict` (P8-3b). */
export const REVIEW_VERDICTS = ['mergeable', 'blocking', 'unparseable'] as const;
export type ReviewVerdict = typeof REVIEW_VERDICTS[number];

/** `/$defs/SessionReviewVerdictRecordedPayload/properties/error` (P8-3b). */
export const REVIEW_VERDICT_ERRORS = [
  'no_block', 'multiple_blocks', 'wrong_nonce', 'bad_json', 'inconsistent', 'too_large', 'turn_not_ended', 'denial_limit',
] as const;
export type ReviewVerdictError = typeof REVIEW_VERDICT_ERRORS[number];

/** `/$defs/CheckOrigin` (P6-2). */
export const CHECK_ORIGINS = ['local', 'ci'] as const;
export type CheckOrigin = typeof CHECK_ORIGINS[number];

/** `/$defs/TaskState` (P8-3a). */
export const TASK_STATES = [
  'queued', 'preparing', 'running', 'awaiting_approval', 'verifying', 'review', 'pr', 'ci', 'completed',
  'interrupted', 'failed', 'cancelled',
] as const;
export type TaskState = typeof TASK_STATES[number];

/** `/$defs/ResumePhase` (P8-3a; `TaskView.interruption.phase`, never a `TaskState`). */
export const RESUME_PHASES = ['running', 'verifying', 'review', 'pr', 'ci'] as const;
export type ResumePhase = typeof RESUME_PHASES[number];

/** `/$defs/InterruptionReason` (P8-3a). */
export const INTERRUPTION_REASONS = [
  'quota_exhausted', 'rate_limited', 'adapter_disconnected', 'process_crashed', 'host_crashed', 'auth_required',
  'user_paused', 'remote_unreachable', 'integration_unavailable', 'session_unavailable', 'denial_limit_reached',
  'workspace_trust_required',
] as const;
export type InterruptionReason = typeof INTERRUPTION_REASONS[number];

/** `/$defs/AttentionKind` (P8-2). */
export const ATTENTION_KINDS = ['needs_reply', 'needs_review', 'background'] as const;
export type AttentionKind = typeof ATTENTION_KINDS[number];

/** `/$defs/AttentionReason` (P8-3a; `TaskView.attention_reason`). */
export const ATTENTION_REASONS = [
  'approval_pending', 'agent_turn_ended', 'output_limited', 'session_unavailable', 'phase_decision_pending',
  'reconcile_needed', 'interruption_needs_decision', 'failure_needs_decision', 'child_result_unviewed',
  'task_outcome_unviewed', 'agent_working', 'workflow_step', 'queued', 'paused', 'waiting_for_reset', 'safety_stop',
] as const;
export type AttentionReason = typeof ATTENTION_REASONS[number];

/** `/$defs/OperationReconciledPayload/properties/finding` (P7-2b). */
export const RECONCILE_FINDINGS = ['applied', 'not_applied', 'undeterminable'] as const;
export type ReconcileFinding = typeof RECONCILE_FINDINGS[number];

/** `/$defs/OperationKind` (P8-4). */
export const OPERATION_KINDS = [
  'git_push', 'pr_create', 'pr_update', 'pr_comment', 'pr_merge', 'branch_delete', 'worktree_remove', 'destructive_command',
  'external_write',
] as const;
export type OperationKind = typeof OPERATION_KINDS[number];

/** `/$defs/DeclarationState/properties/status` (P2-10b). */
export const DECLARATION_STATUSES = ['absent', 'not_read_untrusted', 'valid', 'invalid', 'too_large'] as const;
export type DeclarationStatus = typeof DECLARATION_STATUSES[number];

/** `/$defs/TierEvidence/properties/signal` (P2-10b). */
export const TIER_SIGNAL_KINDS = ['file_name', 'file_extension', 'dir_has_files', 'only_docs', 'dependency', 'declaration'] as const;
export type TierSignalKind = typeof TIER_SIGNAL_KINDS[number];
