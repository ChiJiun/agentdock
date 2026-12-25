import { invoke } from '@tauri-apps/api/core';
import { isTauri } from './commands';
import { SESSION_ROLES, SESSION_STATES, type SessionRole, type SessionState } from './contract';
import type { MessageKey } from '../i18n/messages';

/**
 * IPC-only values of `src-tauri/src/commands/transcript.rs` (`TranscriptItem`, `Delivery`,
 * `NoticeCode`, `TranscriptError`); mirrored by `transcript_page.json`.
 */
export const TRANSCRIPT_ITEM_KINDS = ['user_prompt', 'agent_text', 'tool_call', 'plan', 'notice', 'approval'] as const;
export const DELIVERIES = ['sent', 'agent_responded', 'no_response'] as const;
export const NOTICE_CODES = ['output_limited', 'session_closed', 'session_failed', 'session_disconnected'] as const;
export const TRANSCRIPT_ERROR_CODES = [
  'starting', 'startup_failed', 'internal', 'not_found', 'bad_cursor', 'unknown_task', 'store_error',
] as const;
export type Delivery = typeof DELIVERIES[number];
export type NoticeCode = typeof NOTICE_CODES[number];
export type TranscriptErrorCode = typeof TRANSCRIPT_ERROR_CODES[number];

/** At most this many events per page (`MAX_PAGE_EVENTS`). */
export const MAX_PAGE_EVENTS = 500;

export interface ArtifactLink { sha256: string; bytes: number }

export type TranscriptItem =
  | { kind: 'user_prompt'; seq: number; turn_id: string; origin: string; text: string; delivery: Delivery }
  | { kind: 'agent_text'; first_seq: number; last_seq: number; turn_id?: string; channel: string; text: string }
  | {
    kind: 'tool_call'; seq: number; tool_call_id: string; title?: string; tool_kind?: string;
    status: string; locations: string[]; approval_id?: string; artifacts: ArtifactLink[];
  }
  | { kind: 'plan'; seq: number; entries: string[] }
  | { kind: 'notice'; seq: number; code: NoticeCode; text: string }
  | { kind: 'approval'; seq: number; approval_id: string };

/**
 * `has_earlier` is false when the session's first event (its lowest `seq`) is on the page. An
 * `after_seq` page without events has `first_seq` = `after_seq` + 1 and `last_seq` = `after_seq`.
 */
export interface TranscriptPage {
  items: TranscriptItem[];
  first_seq: number;
  last_seq: number;
  has_earlier: boolean;
  turn_running: boolean;
}

export interface TaskSessionView {
  session_id: string;
  role: SessionRole;
  state: SessionState;
  adapter_id: string;
  supersedes_session_id?: string;
  outcome?: string;
  live: boolean;
  /** A prompt was handed over whose turn has not started; `task_stop_turn` withdraws it. */
  prompt_waiting?: boolean;
}

export function transcriptErrorKey(code: TranscriptErrorCode): MessageKey {
  return `transcript.error.${code}`;
}

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null;
const isSeq = (v: unknown) => typeof v === 'number' && Number.isInteger(v) && v >= 0;
const includes = (list: readonly string[], v: unknown) => typeof v === 'string' && list.includes(v);
const optionalString = (v: unknown) => v === undefined || typeof v === 'string';

function isItem(v: unknown): v is TranscriptItem {
  if (!isObject(v) || !includes(TRANSCRIPT_ITEM_KINDS, v.kind)) return false;
  switch (v.kind) {
    case 'user_prompt': return isSeq(v.seq) && typeof v.turn_id === 'string' && typeof v.origin === 'string' &&
      typeof v.text === 'string' && includes(DELIVERIES, v.delivery);
    case 'agent_text': return isSeq(v.first_seq) && isSeq(v.last_seq) && typeof v.channel === 'string' &&
      typeof v.text === 'string' && optionalString(v.turn_id);
    case 'tool_call': return isSeq(v.seq) && Array.isArray(v.artifacts) && Array.isArray(v.locations) &&
      optionalString(v.title) && optionalString(v.tool_kind) && optionalString(v.approval_id);
    case 'plan': return isSeq(v.seq) && Array.isArray(v.entries);
    case 'notice': return isSeq(v.seq) && includes(NOTICE_CODES, v.code) && typeof v.text === 'string';
    default: return isSeq(v.seq) && typeof v.approval_id === 'string';
  }
}

export function isTranscriptPage(v: unknown): v is TranscriptPage {
  return isObject(v) && Array.isArray(v.items) && v.items.every(isItem) && isSeq(v.first_seq) &&
    isSeq(v.last_seq) && typeof v.has_earlier === 'boolean' && typeof v.turn_running === 'boolean';
}

export function isTaskSessionView(v: unknown): v is TaskSessionView {
  return isObject(v) && typeof v.session_id === 'string' && includes(SESSION_ROLES, v.role) &&
    includes(SESSION_STATES, v.state) && typeof v.adapter_id === 'string' && typeof v.live === 'boolean' &&
    optionalString(v.supersedes_session_id) && optionalString(v.outcome) &&
    (v.prompt_waiting === undefined || typeof v.prompt_waiting === 'boolean');
}

function requireTauri(command: string) {
  if (!isTauri()) throw new Error(`${command} unavailable: not running inside Tauri`);
}

export async function taskSessions(taskId: string): Promise<TaskSessionView[]> {
  requireTauri('task_sessions');
  const result: unknown = await invoke('task_sessions', { taskId });
  if (!Array.isArray(result) || !result.every(isTaskSessionView)) {
    throw new Error('task_sessions returned an unexpected shape');
  }
  return result;
}

/** No cursor: the latest page; `afterSeq`: newer events; `beforeSeq`: older ("Load earlier"). */
export async function transcriptPage(
  sessionId: string,
  cursor: { afterSeq?: number; beforeSeq?: number },
  limit: number,
): Promise<TranscriptPage> {
  requireTauri('transcript_page');
  const result: unknown = await invoke('transcript_page', {
    sessionId, afterSeq: cursor.afterSeq ?? null, beforeSeq: cursor.beforeSeq ?? null, limit,
  });
  if (!isTranscriptPage(result)) throw new Error('transcript_page returned an unexpected shape');
  return result;
}
