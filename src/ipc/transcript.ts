import { invoke } from '@tauri-apps/api/core';
import { isTauri } from './commands';
import { SESSION_ROLES, SESSION_STATES, type SessionRole, type SessionState } from './contract';
import type { MessageKey } from '../i18n/messages';

/**
 * IPC-only values of `src-tauri/src/commands/transcript.rs` (`TranscriptError`); mirrored by
 * `transcript_page.json`.
 */
export const TRANSCRIPT_ERROR_CODES = ['starting', 'startup_failed', 'internal', 'unknown_task', 'store_error'] as const;
export type TranscriptErrorCode = typeof TRANSCRIPT_ERROR_CODES[number];

export interface TaskSessionView {
  session_id: string;
  role: SessionRole;
  state: SessionState;
  adapter_id: string;
  supersedes_session_id?: string;
  outcome?: string;
  live: boolean;
}

export function transcriptErrorKey(code: TranscriptErrorCode): MessageKey {
  return `transcript.error.${code}`;
}

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null;
const includes = (list: readonly string[], v: unknown) => typeof v === 'string' && list.includes(v);
const optionalString = (v: unknown) => v === undefined || typeof v === 'string';

export function isTaskSessionView(v: unknown): v is TaskSessionView {
  return isObject(v) && typeof v.session_id === 'string' && includes(SESSION_ROLES, v.role) &&
    includes(SESSION_STATES, v.state) && typeof v.adapter_id === 'string' && typeof v.live === 'boolean' &&
    optionalString(v.supersedes_session_id) && optionalString(v.outcome);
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
