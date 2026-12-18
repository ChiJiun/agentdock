import type { PolicyClass } from './contract';

// Settings → Approvals (P4-7 PR 4): the types and IPC-only value sets of `policy_settings_load` and
// `policy_settings_save` (src-tauri/src/commands/policy_settings.rs). PR 5a adds the invoke wrappers
// and the screen. The shared fixture src-tauri/tests/fixtures/ipc/policy_settings_view.json checks
// every list below on both sides. Argument keys of `policy_settings_save` are `toggles`, `digest`
// and `confirmLoosen` (camelCase; a snake_case key is refused).

/** IPC-only: authority = Rust `ClassState`; fixture `states`. */
export const POLICY_CLASS_STATES = ['auto', 'ask', 'denied_by_rule', 'user_only', 'not_offered'] as const;
export type PolicyClassState = typeof POLICY_CLASS_STATES[number];
/** IPC-only: authority = Rust `PolicyFileState`; fixture `file_states`. */
export const POLICY_FILE_STATES = ['absent', 'loaded', 'deny_rules_only', 'ignored'] as const;
export type PolicyFileState = typeof POLICY_FILE_STATES[number];
/** IPC-only: authority = Rust `PolicyFileErrorKind`; fixture `file_errors`. */
export const POLICY_FILE_ERROR_KINDS = [
  'io', 'parse', 'version', 'too_many_rules', 'bad_id', 'duplicate_id', 'reserved_prefix', 'allow_for_user_only_class',
] as const;
export type PolicyFileErrorKind = typeof POLICY_FILE_ERROR_KINDS[number];
/** IPC-only: authority = `policy_edit_error_code` plus `starting` / `startup_failed`; fixture `error_codes`. */
export const POLICY_SETTINGS_ERROR_CODES = [
  'starting', 'startup_failed', 'policy_changed_on_disk', 'policy_file_invalid', 'policy_unknown_fields',
  'class_not_auto_approvable', 'policy_duplicate_toggle', 'class_has_hand_written_rule', 'policy_reserved_id',
  'loosen_not_confirmed', 'policy_too_many_rules', 'policy_write_failed',
] as const;
export type PolicySettingsErrorCode = typeof POLICY_SETTINGS_ERROR_CODES[number];

export interface ClassSetting {
  class: PolicyClass;
  state: PolicyClassState;
  ui_managed: boolean;
  rule_ids: string[];
}

export interface PolicySettingsView {
  file_state: PolicyFileState;
  file_error?: PolicyFileErrorKind;   // absent when there is no error
  file_path: string;
  digest: string;
  classes: ClassSetting[];
  ignored_rule_ids: string[];
}

/** One element of `toggles`; there is no "all" and no wildcard. */
export interface ClassToggle {
  class: PolicyClass;
  auto: boolean;
}
