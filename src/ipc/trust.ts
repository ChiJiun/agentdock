import { invoke } from '@tauri-apps/api/core';
import { isTauri, type IpcError } from './commands';

// Workspace trust (P3-9). The Rust `TrustView` in `src-tauri/src/commands/trust.rs` is the
// authority; every IPC-only value list below is checked against
// `src-tauri/tests/fixtures/ipc/trust_view.json` (`values` / `error_codes`) by the dialog tests.

export const TRUST_ERROR_CODES = ['trust_required', 'trust_digest_mismatch', 'trust_store_unavailable'] as const;
export type TrustErrorCode = typeof TRUST_ERROR_CODES[number];
export const TRUST_VIEW_STATUSES = ['trusted', 'needs_confirmation'] as const; // IPC-only: trust_view.json values.statuses
export const NEED_REASONS = ['first_use', 'config_changed', 'rules_changed', 'unfingerprintable'] as const; // IPC-only: values.need_reasons
export const SCAN_PROBLEMS = ['resolves_outside_scope', 'too_large', 'too_many_entries', 'unreadable'] as const; // IPC-only: values.scan_problems
export const SCAN_ROOTS = ['worktree', 'main_checkout'] as const; // IPC-only: values.scan_roots
export const TRUST_EFFECTS = ['hooks', 'mcp_servers', 'permissions', 'agent_settings', 'instructions'] as const; // IPC-only: values.effects

export type TrustViewStatus = typeof TRUST_VIEW_STATUSES[number];
export type NeedReason = typeof NEED_REASONS[number];
export type ScanProblem = typeof SCAN_PROBLEMS[number];
export type ScanRoot = typeof SCAN_ROOTS[number];
export type TrustEffect = typeof TRUST_EFFECTS[number];

/** Absent optional fields are omitted by Rust (never `null`, CONVENTIONS §3). */
export interface DetectedConfigView {
  rule_id: string;
  agent: string;
  effects: TrustEffect[];
  root: ScanRoot;
  rel_path: string;
  digest?: string;
  bytes: number;
  top_level_keys: string[];
  problem?: ScanProblem;
}

export interface TrustView {
  status: TrustViewStatus;
  /** Present exactly when `needs_confirmation`. */
  reason?: NeedReason;
  detected: DetectedConfigView[];
  /** Present exactly when `needs_confirmation`; sent back by `workspaceTrustConfirm`. */
  shown_digest?: string;
  rules_version: string;
  scanned_worktree: boolean;
}

function oneOf<T extends string>(list: readonly T[], v: unknown): v is T {
  return typeof v === 'string' && (list as readonly string[]).includes(v);
}

function isStringArray(v: unknown): v is string[] {
  return Array.isArray(v) && v.every(s => typeof s === 'string');
}

export function isDetectedConfigView(v: unknown): v is DetectedConfigView {
  if (typeof v !== 'object' || v === null) return false;
  const o = v as Record<string, unknown>;
  return typeof o.rule_id === 'string' && typeof o.agent === 'string' &&
    Array.isArray(o.effects) && o.effects.every(e => oneOf(TRUST_EFFECTS, e)) &&
    oneOf(SCAN_ROOTS, o.root) && typeof o.rel_path === 'string' &&
    (o.digest === undefined || typeof o.digest === 'string') &&
    typeof o.bytes === 'number' && isStringArray(o.top_level_keys) &&
    (o.problem === undefined || oneOf(SCAN_PROBLEMS, o.problem));
}

export function isTrustView(v: unknown): v is TrustView {
  if (typeof v !== 'object' || v === null) return false;
  const o = v as Record<string, unknown>;
  if (!oneOf(TRUST_VIEW_STATUSES, o.status)) return false;
  const needs = o.status === 'needs_confirmation';
  return (needs ? oneOf(NEED_REASONS, o.reason) : o.reason === undefined) &&
    (needs ? typeof o.shown_digest === 'string' : o.shown_digest === undefined) &&
    Array.isArray(o.detected) && o.detected.every(isDetectedConfigView) &&
    typeof o.rules_version === 'string' && typeof o.scanned_worktree === 'boolean';
}

/** The `IpcError.code` of a rejected command, if it has one. */
export function ipcErrorCode(err: unknown): string | undefined {
  if (typeof err !== 'object' || err === null) return undefined;
  const code = (err as Partial<IpcError>).code;
  return typeof code === 'string' ? code : undefined;
}

function requireTauri(command: string) {
  if (!isTauri()) throw new Error(`${command} unavailable: not running inside Tauri`);
}

/** Scans the project's main checkout (and the task's worktree when `taskId` is given). */
export async function workspaceTrustStatus(projectId: string, taskId?: string): Promise<TrustView> {
  requireTauri('workspace_trust_status');
  const result: unknown = await invoke('workspace_trust_status', { projectId, taskId: taskId ?? null });
  if (!isTrustView(result)) throw new Error('workspace_trust_status returned an unexpected shape');
  return result;
}

/** Records the trust for exactly what the dialog showed (`shownDigest`); the backend re-scans. */
export async function workspaceTrustConfirm(projectId: string, taskId: string | undefined, shownDigest: string): Promise<void> {
  requireTauri('workspace_trust_confirm');
  await invoke('workspace_trust_confirm', { projectId, taskId: taskId ?? null, shownDigest });
}
