import { invoke } from '@tauri-apps/api/core';
import { isTauri } from './commands';
import { CONFIG_VALUE_SOURCES, type ConfigValueSource, type ConfigValueStatus } from './contract';

/** Mirror of P2-8a's Rust `ConfigValue` (P2-8 §4); checked by `session_config_view.json`. */
export type ConfigValue =
  | { status: Extract<ConfigValueStatus, 'reported'>; value: string; source: ConfigValueSource }
  | { status: Extract<ConfigValueStatus, 'unknown'> };

/** Mirror of `SessionConfigView` in `src-tauri/src/commands/session_config.rs`. */
export interface SessionConfigView {
  permission_mode: ConfigValue;
  model: ConfigValue;
  effort: ConfigValue;
  agent_version: ConfigValue;
  requested_permission_mode?: string;
  mode_drifted: boolean;
  permission_requests_received: number;
  edits_without_permission: boolean;
}

/**
 * IPC-only: authority = the error → code mapping of `session_config`
 * (`SessionConfigError` in `src-tauri/src/commands/session_config.rs`); mirrored by
 * `session_config_view.json` `error_codes`.
 */
export const SESSION_CONFIG_ERROR_CODES = [
  'starting', 'startup_failed', 'internal', 'invalid_session_id', 'session_not_found', 'store_error',
] as const;
export type SessionConfigErrorCode = typeof SESSION_CONFIG_ERROR_CODES[number];

function isConfigValue(v: unknown): v is ConfigValue {
  if (typeof v !== 'object' || v === null) return false;
  const o = v as Record<string, unknown>;
  const keys = Object.keys(o).sort().join(',');
  if (o.status === 'unknown') return keys === 'status';
  return o.status === 'reported' && keys === 'source,status,value' &&
    typeof o.value === 'string' && o.value.length > 0 &&
    (CONFIG_VALUE_SOURCES as readonly unknown[]).includes(o.source);
}

export function isSessionConfigView(v: unknown): v is SessionConfigView {
  if (typeof v !== 'object' || v === null) return false;
  const o = v as Record<string, unknown>;
  const count = o.permission_requests_received;
  return isConfigValue(o.permission_mode) && isConfigValue(o.model) && isConfigValue(o.effort) &&
    isConfigValue(o.agent_version) &&
    (o.requested_permission_mode === undefined || typeof o.requested_permission_mode === 'string') &&
    typeof o.mode_drifted === 'boolean' && typeof o.edits_without_permission === 'boolean' &&
    typeof count === 'number' && Number.isInteger(count) && count >= 0;
}

export async function sessionConfig(sessionId: string): Promise<SessionConfigView> {
  if (!isTauri()) {
    throw new Error('session_config unavailable: not running inside Tauri');
  }
  const result: unknown = await invoke('session_config', { sessionId });
  if (!isSessionConfigView(result)) {
    throw new Error('session_config returned an unexpected shape');
  }
  return result;
}
