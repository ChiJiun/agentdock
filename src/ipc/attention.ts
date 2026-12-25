import { invoke } from '@tauri-apps/api/core';
import { isTauri } from './commands';
import { ATTENTION_KINDS, ATTENTION_REASONS, type AttentionKind, type AttentionReason } from './contract';

// The inbox (P8-2). `AttentionView` in `src-tauri/src/commands/attention.rs` and `AckResult` in
// `src-tauri/src/commands/acknowledge.rs` are the authority; `attention.test.ts` checks both
// against `src-tauri/tests/fixtures/ipc/attention_view.json`.

export interface AttentionItem {
  kind: AttentionKind;
  reason: AttentionReason;
  task_id: string;
  session_id?: string;
  /** An approval or operation id. */
  ref_id?: string;
}
export interface InboxCounts { needs_reply: number; needs_review: number; background: number }
/** `items` are in inbox order: the sections in the order of `ATTENTION_KINDS`, newest first in each. */
export interface AttentionView { items: AttentionItem[]; counts: InboxCounts; head_seq: number }

/** IPC-only: attention_view.json `ack_results`. */
export const ACK_RESULTS = ['written', 'already_acknowledged', 'not_terminal'] as const;
export type AckResult = typeof ACK_RESULTS[number];
export type AckTarget = { target: 'task'; task_id: string } | { target: 'session'; session_id: string };

const isObj = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null;
const isCount = (v: unknown) => typeof v === 'number' && Number.isInteger(v) && v >= 0;
const oneOf = (list: readonly string[], v: unknown) => typeof v === 'string' && list.includes(v);
const optionalString = (v: unknown) => v === undefined || typeof v === 'string';

function isItem(v: unknown): v is AttentionItem {
  return isObj(v) && oneOf(ATTENTION_KINDS, v.kind) && oneOf(ATTENTION_REASONS, v.reason) &&
    typeof v.task_id === 'string' && optionalString(v.session_id) && optionalString(v.ref_id);
}

export function isAttentionView(v: unknown): v is AttentionView {
  return isObj(v) && Array.isArray(v.items) && v.items.every(isItem) && isCount(v.head_seq) &&
    isObj(v.counts) && isCount(v.counts.needs_reply) && isCount(v.counts.needs_review) && isCount(v.counts.background);
}

function requireTauri(command: string): void {
  if (!isTauri()) throw new Error(`${command} unavailable: not running inside Tauri`);
}

export async function attentionList(): Promise<AttentionView> {
  requireTauri('attention_list');
  const result: unknown = await invoke('attention_list');
  if (!isAttentionView(result)) throw new Error('attention_list returned an unexpected shape');
  return result;
}

/** Only while the ended task's or session's result is rendered and the window has focus: it clears the item from the inbox. */
export async function acknowledgeOpened(target: AckTarget): Promise<AckResult> {
  requireTauri('acknowledge_opened');
  const result: unknown = await invoke('acknowledge_opened', { target });
  if (!oneOf(ACK_RESULTS, result)) throw new Error('acknowledge_opened returned an unexpected shape');
  return result as AckResult;
}

/** UX rule 3: the session on screen is listed only when it waits for the user. */
export function visibleItems(items: AttentionItem[], onScreenSessionId?: string): AttentionItem[] {
  return items.filter(i => i.kind === 'needs_reply' || i.session_id === undefined || i.session_id !== onScreenSessionId);
}
