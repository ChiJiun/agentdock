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

/** `/$defs/CheckOrigin` (P6-2). */
export const CHECK_ORIGINS = ['local', 'ci'] as const;
export type CheckOrigin = typeof CHECK_ORIGINS[number];
