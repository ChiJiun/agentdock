import { invoke } from '@tauri-apps/api/core';
import { isTauri } from './commands';

// In-app update (P9-4). The Rust `UpdateStatus` and error codes in
// `src-tauri/src/commands/update.rs` are the authority; `UPDATE_ERROR_CODES` is checked against
// `src-tauri/tests/fixtures/ipc/update.json` (`error_codes`) by `update.test.ts`.

export const UPDATE_ERROR_CODES = [
  'gh_not_found', 'gh_not_authenticated', 'update_check_failed', 'update_download_failed', 'update_verify_failed',
  'update_launch_failed', 'update_bad_tag', 'update_not_latest', 'update_tasks_active', 'update_in_progress',
] as const;
export type UpdateErrorCode = typeof UPDATE_ERROR_CODES[number];

/** `latest` and `tag` are present exactly when `available` (Rust never emits `null`). */
export interface UpdateStatus { current: string; latest?: string; tag?: string; available: boolean; }
export interface UpdateSettings { update_auto_check: boolean; }

export function isUpdateStatus(v: unknown): v is UpdateStatus {
  if (typeof v !== 'object' || v === null) return false;
  const o = v as Record<string, unknown>;
  if (typeof o.current !== 'string' || typeof o.available !== 'boolean') return false;
  if (o.available) return typeof o.latest === 'string' && typeof o.tag === 'string';
  return o.latest === undefined && o.tag === undefined;
}

export function isUpdateSettings(v: unknown): v is UpdateSettings {
  return typeof v === 'object' && v !== null && typeof (v as Record<string, unknown>).update_auto_check === 'boolean';
}

function requireTauri(command: string): void {
  if (!isTauri()) throw new Error(`${command} unavailable: not running inside Tauri`);
}

/** Asks the user's `gh` for a newer alpha release. Rejects with `{ code }` (`UPDATE_ERROR_CODES`). */
export async function updateCheck(): Promise<UpdateStatus> {
  requireTauri('update_check');
  const result: unknown = await invoke('update_check');
  if (!isUpdateStatus(result)) throw new Error('update_check returned an unexpected shape');
  return result;
}

/**
 * Downloads, verifies and starts the installer of `tag`, then AgentDock exits. Resolves only
 * when it failed to exit; rejects with `{ code }` (`UPDATE_ERROR_CODES`). `tag` must be the
 * `tag` of the latest `updateCheck` result; Rust checks it again and takes no other value.
 */
export async function updateInstall(tag: string): Promise<void> {
  requireTauri('update_install');
  await invoke('update_install', { tag });
}

export async function updateSettingsGet(): Promise<UpdateSettings> {
  requireTauri('update_settings_get');
  const result: unknown = await invoke('update_settings_get');
  if (!isUpdateSettings(result)) throw new Error('update_settings_get returned an unexpected shape');
  return result;
}

export async function updateSettingsSet(updateAutoCheck: boolean): Promise<UpdateSettings> {
  requireTauri('update_settings_set');
  const result: unknown = await invoke('update_settings_set', { updateAutoCheck });
  if (!isUpdateSettings(result)) throw new Error('update_settings_set returned an unexpected shape');
  return result;
}
