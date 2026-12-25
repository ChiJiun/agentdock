import { invoke } from '@tauri-apps/api/core';
import { documentDir } from '@tauri-apps/api/path';
import { isTauri } from './commands';
import { ipcErrorCode } from './trust';

// Settings → Dogfood (P9-2a): `dogfood_summary` and `dogfood_export` (src-tauri/src/commands/dogfood.rs). The shared
// fixture src-tauri/tests/fixtures/ipc/dogfood.json checks the lists below on both sides.

/** IPC-only: authority = Rust `Format::wire`; fixture `formats`. */
export const DOGFOOD_FORMATS = ['markdown', 'csv'] as const;
export type DogfoodFormat = typeof DOGFOOD_FORMATS[number];
/** IPC-only: authority = Rust `DogfoodError::code` plus the codes of `AppState::ready` and `when_ready`; fixture `error_codes`. */
export const DOGFOOD_ERROR_CODES = [
  'starting', 'startup_failed', 'internal', 'dogfood_bad_format', 'dogfood_bad_path', 'dogfood_folder_missing',
  'dogfood_inside_repo', 'dogfood_file_exists', 'dogfood_write_failed', 'dogfood_read_failed',
] as const;
export type DogfoodErrorCode = typeof DOGFOOD_ERROR_CODES[number];

/** Rust `Gate8`: the checklist of issue #51 that the log can answer. */
export const GATE8_ITEMS = ['ten_completed', 'two_concurrent', 'two_test_repairs', 'one_app_recovery', 'no_integrity_errors'] as const;
export type Gate8Item = typeof GATE8_ITEMS[number];

/** Rust `RunSummary`; an optional field is absent when there is nothing to compute it from. */
export interface RunSummary {
  tasks: number;
  completed: number;
  failed: number;
  cancelled: number;
  failure_rate: number;
  median_wall_clock_ms?: number;
  p90_wall_clock_ms?: number;
  mean_interventions: number;
  recovery_success_rate?: number;
  concurrent_peak: number;
  gate8: Record<Gate8Item, boolean>;
}

const REQUIRED = ['tasks', 'completed', 'failed', 'cancelled', 'failure_rate', 'mean_interventions', 'concurrent_peak'] as const;
const OPTIONAL = ['median_wall_clock_ms', 'p90_wall_clock_ms', 'recovery_success_rate'] as const;

export function isRunSummary(v: unknown): v is RunSummary {
  if (typeof v !== 'object' || v === null) return false;
  const o = v as Record<string, unknown>;
  if (!REQUIRED.every(k => Number.isFinite(o[k]))) return false;
  if (!OPTIONAL.every(k => o[k] === undefined || Number.isFinite(o[k]))) return false;
  if (typeof o.gate8 !== 'object' || o.gate8 === null) return false;
  const gate = o.gate8 as Record<string, unknown>;
  return GATE8_ITEMS.every(k => typeof gate[k] === 'boolean');
}

function requireTauri(command: string): void {
  if (!isTauri()) throw new Error(`${command} unavailable: not running inside Tauri`);
}

/** The summary over every task of this data folder. Rejects with `{ code }` (`DOGFOOD_ERROR_CODES`). */
export async function dogfoodSummary(): Promise<RunSummary> {
  requireTauri('dogfood_summary');
  const result: unknown = await invoke('dogfood_summary');
  if (!isRunSummary(result)) throw new Error('dogfood_summary returned an unexpected shape');
  return result;
}

/** Writes a new file; the backend decides whether the path is inside a repository (`dogfood_inside_repo`). */
export async function dogfoodExport(format: DogfoodFormat, path: string, confirmInsideRepo: boolean): Promise<void> {
  requireTauri('dogfood_export');
  await invoke('dogfood_export', { format, path, confirmInsideRepo });
}

export function dogfoodErrorCode(err: unknown): DogfoodErrorCode {
  const code = ipcErrorCode(err);
  return DOGFOOD_ERROR_CODES.find(c => c === code) ?? 'internal';
}

/** The user's Documents folder as the default export folder; empty when it is unknown, so the user types one. */
export async function defaultExportFolder(): Promise<string> {
  try {
    return await documentDir();
  } catch {
    return '';
  }
}
