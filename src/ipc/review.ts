import { invoke } from '@tauri-apps/api/core';
import { isTauri } from './commands';

// Review phase commands (P8-3c; P8-3b adds the rest). The Rust mapping in
// `src-tauri/src/commands/review.rs` is the authority; `REVIEW_ERROR_CODES` is checked against
// `src-tauri/tests/fixtures/ipc/findings_view.json` (`error_codes`) by `TaskActions.test.tsx`.

/** IPC-only: the codes of `review.rs` that the task commands do not already list (`unverified_items` carries `ids`, `reviewer_running` carries `close_failed`). */
export const REVIEW_ERROR_CODES = ['reviewer_running', 'unverified_items'] as const;

function requireTauri(command: string): void {
  if (!isTauri()) throw new Error(`${command} unavailable: not running inside Tauri`);
}

/**
 * T29 "Complete without PR". `acknowledgedIds` are the unverified acceptance items the user was shown and ticked
 * (empty when none were shown). Rejects with `{ code: 'unverified_items', ids }` when they differ from the current ones.
 */
export async function reviewAcceptWithoutPr(taskId: string, acknowledgedIds: string[]): Promise<void> {
  requireTauri('review_accept_without_pr');
  await invoke('review_accept_without_pr', { taskId, acknowledgedIds });
}

/** The current unverified ids of an `unverified_items` rejection; `undefined` for any other error. */
export function unverifiedIdsOf(err: unknown): string[] | undefined {
  if (typeof err !== 'object' || err === null) return undefined;
  const { code, ids } = err as { code?: unknown; ids?: unknown };
  if (code !== 'unverified_items' || !Array.isArray(ids) || !ids.every(i => typeof i === 'string')) return undefined;
  return ids as string[];
}
