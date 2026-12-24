import { invoke } from '@tauri-apps/api/core';
import { isTauri } from './commands';

// Check settings (P6-4). `src-tauri/src/commands/check_settings.rs` is the authority; the value
// lists and the view shape are checked against
// `src-tauri/tests/fixtures/ipc/check_settings_view.json` by `CheckSettings.test.tsx`.

export const TEMPLATE_IDS = ['rust_cargo_test', 'node_npm_test', 'python_pytest', 'custom'] as const;
export type TemplateId = typeof TEMPLATE_IDS[number];

export const CHECK_EDIT_ERROR_CODES = [
  'checks_changed_on_disk', 'checks_invalid', 'checks_unreadable', 'checks_write_failed', 'checks_unknown_fields',
] as const;

/** Rust `CheckPlatform` (`checks/config.rs`); the fixture does not list every value. */
export const CHECK_PLATFORMS = ['linux', 'windows', 'macos'] as const;
export type CheckPlatform = typeof CHECK_PLATFORMS[number];

/** Rust `CheckDef`. Absent optional fields are omitted. */
export interface CheckDef {
  name: string;
  program: string;
  args: string[];
  cwd?: string;
  timeout_secs?: number;
  extra_env?: [string, string][];
  platforms?: CheckPlatform[];
}

export interface CheckTemplate {
  id: TemplateId;
  def: CheckDef;
  program_found: boolean;
}

const isStrings = (v: unknown): boolean => Array.isArray(v) && v.every(s => typeof s === 'string');
const optional = (v: unknown, is: (v: unknown) => boolean): boolean => v === undefined || is(v);

export function isCheckDef(v: unknown): v is CheckDef {
  if (typeof v !== 'object' || v === null) return false;
  const o = v as Record<string, unknown>;
  return typeof o.name === 'string' && typeof o.program === 'string' && isStrings(o.args)
    && optional(o.cwd, c => typeof c === 'string')
    && optional(o.timeout_secs, t => Number.isInteger(t))
    && optional(o.extra_env, e => Array.isArray(e) && e.every(pair => isStrings(pair) && (pair as unknown[]).length === 2))
    && optional(o.platforms, p => Array.isArray(p) && p.every(x => (CHECK_PLATFORMS as readonly unknown[]).includes(x)));
}

function isTemplate(v: unknown): v is CheckTemplate {
  if (typeof v !== 'object' || v === null) return false;
  const o = v as Record<string, unknown>;
  return (TEMPLATE_IDS as readonly unknown[]).includes(o.id) && typeof o.program_found === 'boolean' && isCheckDef(o.def);
}

function requireTauri(command: string) {
  if (!isTauri()) throw new Error(`${command} unavailable: not running inside Tauri`);
}

export async function checksLoad(projectId: string): Promise<{ checks: CheckDef[]; digest: string }> {
  requireTauri('checks_load');
  const result: unknown = await invoke('checks_load', { projectId });
  const o = result as { checks?: unknown; digest?: unknown } | null;
  if (!o || typeof o.digest !== 'string' || !Array.isArray(o.checks) || !o.checks.every(isCheckDef)) {
    throw new Error('checks_load returned an unexpected shape');
  }
  return { checks: o.checks, digest: o.digest };
}

export async function checksSave(projectId: string, checks: CheckDef[], digest: string): Promise<{ digest: string }> {
  requireTauri('checks_save');
  const result: unknown = await invoke('checks_save', { projectId, checks, digest });
  const o = result as { digest?: unknown } | null;
  if (!o || typeof o.digest !== 'string') throw new Error('checks_save returned an unexpected shape');
  return { digest: o.digest };
}

export async function checkTemplates(): Promise<CheckTemplate[]> {
  requireTauri('check_templates');
  const result: unknown = await invoke('check_templates');
  if (!Array.isArray(result) || !result.every(isTemplate)) throw new Error('check_templates returned an unexpected shape');
  return result;
}
