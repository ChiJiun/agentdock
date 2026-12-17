import { invoke } from '@tauri-apps/api/core';
import { isTauri } from './commands';
import { CHECK_ORIGINS, CHECK_STATES, type CheckOrigin, type CheckState } from './contract';

export type { CheckOrigin, CheckState };

// Checks tab (P6-2) over `checks_list` / `checks_run` / `checks_cancel` / `check_log`. The shapes
// mirror `CheckView` / `CheckLog` in src-tauri/src/commands/checks.rs; the shared fixture
// src-tauri/tests/fixtures/ipc/check_view.json checks them on both sides. `CheckState` and
// `CheckOrigin` are schema enums mirrored in ./contract.
//
// This module deliberately exports no function that sends a check result: results are written by
// the backend after it ran the command itself (UX-67). A test pins the exported names.

export type CheckBadge = 'running' | 'pass' | 'fail' | 'blocked';

export interface CheckView {
  check_id: string;
  name: string;
  origin: CheckOrigin;
  state: CheckState;
  /** Already redacted by the backend; display only. */
  command: string[];
  exit_code?: number;
  duration_ms?: number;
  started_at: string;
  has_log: boolean;
}

/**
 * Why the checks passed but the task did not move to review (IPC-only: `VerifyHold` in
 * `crates/agentdock-orchestrator/src/tasks/verify.rs`, fixture `check_view.json` `hold`).
 */
export interface ChecksHold {
  code: 'worktree_changed_after_checks';
  /** HEAD is not the commit the checks tested. */
  head_changed: boolean;
  /** The worktree has uncommitted changes. */
  dirty: boolean;
  /** Changed paths, already bounded and free of control characters; display only. */
  files: string[];
  files_capped: boolean;
  /** The worktree is not on the task branch (detached HEAD or another branch) or is not ready. */
  branch_changed: boolean;
  /** Short SHA of the commit the checks last tested, if one is recorded for this round. */
  tested_head: string | null;
  /** Short SHA of the current HEAD, if readable. */
  head: string | null;
}

type Obj = Record<string, unknown>;
const isObj = (v: unknown): v is Obj => typeof v === 'object' && v !== null;
const isString = (v: unknown): v is string => typeof v === 'string';
const optional = (v: unknown, check: (x: unknown) => boolean) => v === undefined || check(v);
const isCount = (v: unknown) => typeof v === 'number' && Number.isInteger(v) && v >= 0;
const isInt = (v: unknown) => typeof v === 'number' && Number.isInteger(v);

export function isCheckView(v: unknown): v is CheckView {
  return isObj(v) &&
    isString(v.check_id) && isString(v.name) &&
    (CHECK_ORIGINS as readonly unknown[]).includes(v.origin) &&
    (CHECK_STATES as readonly unknown[]).includes(v.state) &&
    Array.isArray(v.command) && v.command.every(isString) &&
    optional(v.exit_code, isInt) && optional(v.duration_ms, isCount) &&
    isString(v.started_at) && typeof v.has_log === 'boolean';
}

export function isChecksHold(v: unknown): v is ChecksHold {
  return isObj(v) && v.code === 'worktree_changed_after_checks' &&
    typeof v.head_changed === 'boolean' && typeof v.dirty === 'boolean' &&
    Array.isArray(v.files) && v.files.every(isString) && typeof v.files_capped === 'boolean' &&
    typeof v.branch_changed === 'boolean' &&
    (v.tested_head === null || isString(v.tested_head)) && (v.head === null || isString(v.head));
}

/** Icon and text group of a state. `errored`, `cancelled` and `outcome_unknown` all mean "did not give a result": BLOCKED, never FAIL. */
export function badgeOf(state: CheckState): CheckBadge {
  switch (state) {
    case 'running': return 'running';
    case 'passed': return 'pass';
    case 'failed': return 'fail';
    case 'errored':
    case 'cancelled':
    case 'outcome_unknown':
      return 'blocked';
  }
}

const NEEDS_QUOTES = /[\s"]/u;

/** For display only: joins argv, quoting elements that contain whitespace or quotes. Never executed. */
export function displayCommand(argv: string[]): string {
  return argv
    .map(arg => (arg === '' || NEEDS_QUOTES.test(arg) ? `"${arg.replace(/"/gu, '\\"')}"` : arg))
    .join(' ');
}

function requireTauri(command: string) {
  if (!isTauri()) throw new Error(`${command} unavailable: not running inside Tauri`);
}

/** Newest first. Invalid items are dropped with a warning; bad data is never rendered. */
export async function checksList(taskId: string): Promise<CheckView[]> {
  requireTauri('checks_list');
  const result: unknown = await invoke('checks_list', { taskId });
  if (!Array.isArray(result)) throw new Error('checks_list returned an unexpected shape');
  return result.filter((item): item is CheckView => {
    if (isCheckView(item)) return true;
    console.warn('checks_list: dropped an item that does not match CheckView');
    return false;
  });
}

/** Starts the configured checks in the background; rejects with `{ code }` (e.g. `conflict` when the task is not verifying). */
export async function checksRun(taskId: string): Promise<void> {
  requireTauri('checks_run');
  await invoke('checks_run', { taskId });
}

/** The reason the passed checks did not move the task to review, or `null` when there is none now. */
export async function checksHold(taskId: string): Promise<ChecksHold | null> {
  requireTauri('checks_hold');
  const result: unknown = await invoke('checks_hold', { taskId });
  if (result === null) return null;
  if (!isChecksHold(result)) throw new Error('checks_hold returned an unexpected shape');
  return result;
}

export async function checksCancel(taskId: string): Promise<void> {
  requireTauri('checks_cancel');
  await invoke('checks_cancel', { taskId });
}

/** The last 256 KiB of the redacted log as plain text. */
export async function checkLog(taskId: string, checkId: string): Promise<{ text: string; truncated: boolean }> {
  requireTauri('check_log');
  const result: unknown = await invoke('check_log', { taskId, checkId });
  if (!isObj(result) || !isString(result.text) || typeof result.truncated !== 'boolean') {
    throw new Error('check_log returned an unexpected shape');
  }
  return { text: result.text, truncated: result.truncated };
}
