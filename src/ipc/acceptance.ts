import { invoke } from '@tauri-apps/api/core';
import { isTauri } from './commands';
import { ACCEPTANCE_STATUSES, type AcceptanceStatus, type VerificationKind } from './contract';

// Acceptance checklist (P6-3). The shape is P2-8c's `AcceptanceChecklist`; enum values come from
// `contract.ts`. Every call is the user's own action; the backend writes it with actor `user`.

export interface ChecklistItem {
  item_id: string;
  description: string;
  verification: { kind: Extract<VerificationKind, 'check'>; check_name: string } | { kind: Extract<VerificationKind, 'manual'> };
  status: AcceptanceStatus;
  evidence?: { check_id: string } | { user_confirmed_at: string };
}

export interface Checklist {
  version: 1;
  items: ChecklistItem[];
}

// IPC-only: authority = the AcceptanceError → code mapping in src-tauri/src/commands/acceptance.rs;
// mirrored by src-tauri/tests/fixtures/ipc/acceptance_view.json `error_codes`.
export const ACCEPTANCE_ERROR_CODES = [
  'not_found', 'acceptance_wrong_state', 'acceptance_invalid', 'acceptance_unknown_check',
  'acceptance_no_such_item', 'acceptance_stale', 'acceptance_store_error',
] as const;
export type AcceptanceErrorCode = typeof ACCEPTANCE_ERROR_CODES[number];

function isItem(v: unknown): v is ChecklistItem {
  if (typeof v !== 'object' || v === null) return false;
  const o = v as Record<string, unknown>;
  const ver = o.verification as Record<string, unknown> | null | undefined;
  const ev = o.evidence as Record<string, unknown> | null | undefined;
  return typeof o.item_id === 'string' && typeof o.description === 'string' &&
    typeof ver === 'object' && ver !== null &&
    (ver.kind === 'manual' || (ver.kind === 'check' && typeof ver.check_name === 'string')) &&
    (ACCEPTANCE_STATUSES as readonly unknown[]).includes(o.status) &&
    (ev === undefined || (typeof ev === 'object' && ev !== null &&
      (typeof ev.check_id === 'string' || typeof ev.user_confirmed_at === 'string')));
}

export function isChecklist(v: unknown): v is Checklist {
  if (typeof v !== 'object' || v === null) return false;
  const o = v as Record<string, unknown>;
  return o.version === 1 && Array.isArray(o.items) && o.items.every(isItem);
}

function requireTauri(command: string) {
  if (!isTauri()) throw new Error(`${command} unavailable: not running inside Tauri`);
}

/** Sets (or replaces) the task's checklist; every item starts `failing`. */
export async function acceptanceDefine(taskId: string, input: { lines: string } | { json: string }): Promise<Checklist> {
  requireTauri('acceptance_define');
  const result: unknown = await invoke('acceptance_define', { taskId, input });
  if (!isChecklist(result)) throw new Error('acceptance_define returned an unexpected shape');
  return result;
}

/** The user marks one item verified; `shownStatus` is the status the inspector displayed. */
export async function acceptanceConfirm(taskId: string, itemId: string, shownStatus: AcceptanceStatus): Promise<void> {
  requireTauri('acceptance_confirm');
  await invoke('acceptance_confirm', { taskId, itemId, shownStatus });
}

/** The user marks one item not verified again. */
export async function acceptanceReset(taskId: string, itemId: string): Promise<void> {
  requireTauri('acceptance_reset');
  await invoke('acceptance_reset', { taskId, itemId });
}
