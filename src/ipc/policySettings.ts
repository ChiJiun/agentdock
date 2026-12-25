import { invoke } from '@tauri-apps/api/core';
import { POLICY_CLASSES, type PolicyClass } from './contract';
import { isTauri } from './commands';
import { ipcErrorCode } from './trust';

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

const isStringList = (v: unknown): v is string[] => Array.isArray(v) && v.every((x) => typeof x === 'string');
const has = <T extends string>(list: readonly T[], v: unknown): v is T => typeof v === 'string' && (list as readonly string[]).includes(v);

/**
 * Every class exactly once, and a state the file state allows: a view that contradicts the loader's rules (an Allow in a file
 * whose Allow rules are dropped, a denial without a rule id) would make the screen say two things at once, so it is refused.
 */
export function isPolicySettingsView(v: unknown): v is PolicySettingsView {
  if (typeof v !== 'object' || v === null) return false;
  const o = v as Record<string, unknown>;
  if (!has(POLICY_FILE_STATES, o.file_state)) return false;
  if (o.file_error !== undefined && !has(POLICY_FILE_ERROR_KINDS, o.file_error)) return false;
  if (typeof o.file_path !== 'string' || typeof o.digest !== 'string' || !isStringList(o.ignored_rule_ids)) return false;
  if (!Array.isArray(o.classes) || o.classes.length !== POLICY_CLASSES.length) return false;
  const seen = new Set<string>();
  for (const c of o.classes as unknown[]) {
    if (typeof c !== 'object' || c === null) return false;
    const r = c as Record<string, unknown>;
    if (!has(POLICY_CLASSES, r.class) || seen.has(r.class)) return false;
    seen.add(r.class);
    if (!has(POLICY_CLASS_STATES, r.state) || typeof r.ui_managed !== 'boolean' || !isStringList(r.rule_ids)) return false;
    if (!consistent(o.file_state, r.state, r.ui_managed, r.rule_ids)) return false;
  }
  return true;
}

/** `class_setting` in `rules_edit.rs`: the states a file state can produce. */
function consistent(file: PolicyFileState, state: PolicyClassState, uiManaged: boolean, ruleIds: string[]): boolean {
  if (state === 'denied_by_rule' && ruleIds.length === 0) return false;
  if ((state === 'user_only' || state === 'not_offered') && ruleIds.length > 0) return false;
  switch (file) {
    case 'absent': return state !== 'auto' && state !== 'denied_by_rule' && !uiManaged && ruleIds.length === 0;
    case 'deny_rules_only': return state !== 'auto';
    case 'ignored': return state !== 'auto' && state !== 'denied_by_rule';
    case 'loaded': return true;
  }
}

function requireTauri(command: string): void {
  if (!isTauri()) throw new Error(`${command} unavailable: not running inside Tauri`);
}

/** Reads the global `policy.json` as a view. No arguments. Rejects with `{ code }` (`POLICY_SETTINGS_ERROR_CODES`). */
export async function policySettingsLoad(): Promise<PolicySettingsView> {
  requireTauri('policy_settings_load');
  const result: unknown = await invoke('policy_settings_load');
  if (!isPolicySettingsView(result)) throw new Error('policy_settings_load returned an unexpected shape');
  return result;
}

/** `message` is `PolicyEditError`'s `Display`: a key path, a rule id or a class name, never file content. */
export type PolicySettingsSaveResult = { ok: true; value: PolicySettingsView } | { ok: false; error: PolicySettingsErrorCode; message?: string };

/**
 * Saves toggles against `digest`; `confirmLoosen` is camelCase on the wire (a snake_case key is refused). A code of
 * `POLICY_SETTINGS_ERROR_CODES` comes back as `{ ok: false }`, anything else throws (the `approvalResolve` pattern).
 */
export async function policySettingsSave(toggles: ClassToggle[], digest: string, confirmLoosen: PolicyClass[]): Promise<PolicySettingsSaveResult> {
  requireTauri('policy_settings_save');
  let result: unknown;
  try {
    result = await invoke('policy_settings_save', { toggles, digest, confirmLoosen });
  } catch (err) {
    const code = ipcErrorCode(err);
    if (has(POLICY_SETTINGS_ERROR_CODES, code)) {
      const message = (err as { message?: unknown }).message;
      return { ok: false, error: code, ...(typeof message === 'string' ? { message } : {}) };
    }
    throw err;
  }
  if (!isPolicySettingsView(result)) throw new Error('policy_settings_save returned an unexpected shape');
  return { ok: true, value: result };
}
