import { invoke } from '@tauri-apps/api/core';
import { isTauri } from './commands';

// Changes tab (P7-1b) over P7-1a's read-only `changes_summary` / `changes_file_diff`. The shapes
// mirror `ChangesSummary` / `FileDiff` in src-tauri/src/commands/changes.rs and
// crates/agentdock-integrations/src/git/{status,diff}.rs; the shared fixture
// src-tauri/tests/fixtures/ipc/changes_summary.json checks them on both sides.

/** IPC-only: authority = Rust `UpstreamState` (`kind` tag); mirrored by the fixture `values.upstream_kinds`. */
export const UPSTREAM_KINDS = ['no_remote', 'no_upstream', 'tracking', 'gone'] as const;
/** IPC-only: authority = Rust `ChangeKind`; mirrored by the fixture `values.change_kinds`. */
export const CHANGE_KINDS = ['added', 'modified', 'deleted', 'renamed', 'untracked', 'type_changed', 'conflicted'] as const;
/** IPC-only: authority = the error → code mapping in commands/changes.rs; mirrored by the fixture `error_codes`. */
export const CHANGES_ERROR_CODES = [
  'not_found', 'worktree_not_ready', 'internal', 'git_failed', 'untrusted_repo_config',
  'path_not_changed', 'sensitive_file', 'binary_file', 'file_not_readable',
] as const;
export type ChangeKind = typeof CHANGE_KINDS[number];
export type ChangesErrorCode = typeof CHANGES_ERROR_CODES[number];
/** IPC-only: the startup gate every command passes first (`when_ready` in src-tauri/src/commands.rs). */
export type StartupCode = 'starting' | 'startup_failed';

/** P7-1 §5: poll while the Changes tab is open. Each call re-scans the task's events, so not faster. */
export const CHANGES_POLL_MS = 3000;

export type UpstreamState =
  | { kind: 'no_remote' }
  | { kind: 'no_upstream' }
  | { kind: 'tracking'; upstream: string; ahead: number; behind: number }
  | { kind: 'gone'; upstream: string };

export interface WorktreeStatusCounts {
  head_sha?: string;
  branch?: string;
  upstream: UpstreamState;
  staged: number; unstaged: number; untracked: number; conflicted: number;
  ignored: number; ignored_capped: boolean;
}

export interface ChangedFile {
  path: string;
  old_path?: string;
  kind: ChangeKind;
  added?: number;
  removed?: number;
  binary: boolean;
  /** The backend never returns this file's content. */
  sensitive: boolean;
}

export interface ChangeSet {
  /** Absent = start point unknown; only uncommitted changes against HEAD are listed. */
  base_sha?: string;
  files: ChangedFile[];
  files_capped: boolean;
  added: number;
  removed: number;
}

export interface ChangesSummary { status: WorktreeStatusCounts; changes: ChangeSet }

export interface FileDiff { path: string; hunks_text: string; truncated: boolean }

type Obj = Record<string, unknown>;
const isObj = (v: unknown): v is Obj => typeof v === 'object' && v !== null;
const isCount = (v: unknown) => typeof v === 'number' && Number.isInteger(v) && v >= 0;
const optional = (v: unknown, check: (x: unknown) => boolean) => v === undefined || check(v);
const isString = (v: unknown) => typeof v === 'string';

function isUpstream(v: unknown): v is UpstreamState {
  if (!isObj(v)) return false;
  switch (v.kind) {
    case 'no_remote': case 'no_upstream': return true;
    case 'tracking': return isString(v.upstream) && isCount(v.ahead) && isCount(v.behind);
    case 'gone': return isString(v.upstream);
    default: return false;
  }
}

function isStatus(v: unknown): v is WorktreeStatusCounts {
  return isObj(v) && optional(v.head_sha, isString) && optional(v.branch, isString) && isUpstream(v.upstream) &&
    isCount(v.staged) && isCount(v.unstaged) && isCount(v.untracked) && isCount(v.conflicted) &&
    isCount(v.ignored) && typeof v.ignored_capped === 'boolean';
}

function isChangedFile(v: unknown): v is ChangedFile {
  return isObj(v) && isString(v.path) && optional(v.old_path, isString) &&
    (CHANGE_KINDS as readonly unknown[]).includes(v.kind) &&
    optional(v.added, isCount) && optional(v.removed, isCount) &&
    typeof v.binary === 'boolean' && typeof v.sensitive === 'boolean';
}

export function isChangesSummary(v: unknown): v is ChangesSummary {
  if (!isObj(v) || !isStatus(v.status) || !isObj(v.changes)) return false;
  const c = v.changes;
  return optional(c.base_sha, isString) && Array.isArray(c.files) && c.files.every(isChangedFile) &&
    typeof c.files_capped === 'boolean' && isCount(c.added) && isCount(c.removed);
}

export function isFileDiff(v: unknown): v is FileDiff {
  return isObj(v) && isString(v.path) && isString(v.hunks_text) && typeof v.truncated === 'boolean';
}

function requireTauri(command: string) {
  if (!isTauri()) throw new Error(`${command} unavailable: not running inside Tauri`);
}

export async function changesSummary(taskId: string): Promise<ChangesSummary> {
  requireTauri('changes_summary');
  const result: unknown = await invoke('changes_summary', { taskId });
  if (!isChangesSummary(result)) throw new Error('changes_summary returned an unexpected shape');
  return result;
}

/** `path` must be one `changesSummary` listed; the backend checks it against a fresh change set. */
export async function changesFileDiff(taskId: string, path: string): Promise<FileDiff> {
  requireTauri('changes_file_diff');
  const result: unknown = await invoke('changes_file_diff', { taskId, path });
  if (!isFileDiff(result)) throw new Error('changes_file_diff returned an unexpected shape');
  return result;
}
