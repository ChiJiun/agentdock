import { invoke } from '@tauri-apps/api/core';
import { isTauri } from './commands';
import { isChecklist, type Checklist } from './acceptance';
import {
  ATTENTION_REASONS, INTERRUPTION_REASONS, RESUME_PHASES, TASK_STATES,
  type AttentionReason, type InterruptionReason, type ResumePhase, type TaskState,
} from './contract';

// Tasks (P8-3a a3-1). The Rust `TaskView` and the error code mapping in
// `src-tauri/src/commands/tasks.rs` are the authority; `TASK_ERROR_CODES` is checked against
// `src-tauri/tests/fixtures/ipc/task_view.json` (`error_codes`) by `tasks.test.ts`.

/** IPC-only: task_view.json `error_codes` (every `TaskError` code, then the project setup codes). */
export const TASK_ERROR_CODES = [
  'transition_refused', 'task_not_found', 'bad_objective', 'project_unavailable', 'adapter_unavailable',
  'commit_message_required', 'checks_running', 'uninterruptible', 'no_live_turn', 'worktree_failed', 'session_failed', 'checks_failed', 'publish_failed', 'internal',
  'approval_failed', 'guard_failed', 'commit_still_dirty', 'worktree_changed_after_checks', 'unverified_items', 'reviewer_running', 'no_mergeable_verdict', 'adapter_not_allowed', 'adapter_terms_unconfirmed', 'commit_already_pushed', 'operation_unreconciled', 'ci_not_accepted', 'checks_config_invalid', 'sensitive_files', 'bad_message',
  'commit_identity_missing', 'committed_without_checkpoint', 'git_timeout', 'git_failed', 'bad_git_argument', 'untrusted_repo_config', 'unsafe_repo_layout', 'submodule_limit',
  'git_unavailable', 'worktree_not_ready',
] as const;
export type TaskErrorCode = typeof TASK_ERROR_CODES[number];
/** IPC-only: task_view.json `dispatch_refusals`: as `interruption.detail` of `auth_required`, the adapter was refused (P3-12). */
export const DISPATCH_REFUSALS = ['adapter_not_allowed', 'adapter_terms_unconfirmed'] as const;
export type DispatchRefusal = typeof DISPATCH_REFUSALS[number];

/** IPC-only: task_view.json `failure_codes` (Rust `TaskFailureCode`). */
export const TASK_FAILURE_CODES = [
  'project_unavailable', 'git_unavailable', 'repository_unavailable', 'worktree', 'worktree_symlink_not_permitted', 'adapter_unavailable', 'launch_failed',
  'auth_required', 'preparation_failed', 'resume_refused', 'repair_limit', 'abandoned_by_user', 'operation_failed',
] as const;
export type TaskFailureCode = typeof TASK_FAILURE_CODES[number];

export interface TaskView {
  task_id: string;
  project_id: string;
  title: string;
  state: TaskState;
  /** Non-null exactly when `state` is `interrupted`. */
  interruption: { reason: InterruptionReason; phase: ResumePhase; detail?: string } | null;
  acceptance: Checklist | null;
  attention_reason: AttentionReason | null;
  /** Only when `state` is `failed`. `code` is normally a `TaskFailureCode`; an event of another writer may hold another. */
  failure?: { code: string; detail?: string };
}

function oneOf<T extends string>(list: readonly T[], v: unknown): v is T {
  return typeof v === 'string' && (list as readonly string[]).includes(v);
}

function isObj(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null;
}

export function isTaskView(v: unknown): v is TaskView {
  if (!isObj(v)) return false;
  const i = v.interruption;
  const interruptionOk = i === null
    ? v.state !== 'interrupted'
    : isObj(i) && v.state === 'interrupted' && oneOf(INTERRUPTION_REASONS, i.reason) && oneOf(RESUME_PHASES, i.phase) &&
      (i.detail === undefined || typeof i.detail === 'string');
  const f = v.failure;
  const failureOk = f === undefined ||
    (isObj(f) && v.state === 'failed' && typeof f.code === 'string' && (f.detail === undefined || typeof f.detail === 'string'));
  return typeof v.task_id === 'string' && typeof v.project_id === 'string' && typeof v.title === 'string' &&
    oneOf(TASK_STATES, v.state) && interruptionOk && failureOk &&
    (v.acceptance === null || isChecklist(v.acceptance)) &&
    (v.attention_reason === null || oneOf(ATTENTION_REASONS, v.attention_reason));
}

function requireTauri(command: string): void {
  if (!isTauri()) throw new Error(`${command} unavailable: not running inside Tauri`);
}

/** Every task. Invalid rows are dropped with a warning; bad data is never rendered. */
export async function tasksList(): Promise<TaskView[]> {
  requireTauri('tasks_list');
  const result: unknown = await invoke('tasks_list');
  if (!Array.isArray(result)) throw new Error('tasks_list returned an unexpected shape');
  return result.filter((item): item is TaskView => {
    if (isTaskView(item)) return true;
    console.warn('tasks_list: dropped an item that does not match TaskView');
    return false;
  });
}

/** Creates a queued task; resolves with its id. Rejects with `{ code }` (`TASK_ERROR_CODES`). */
export async function taskCreate(projectId: string, adapterId: string, objective: string): Promise<string> {
  requireTauri('task_create');
  const result: unknown = await invoke('task_create', { projectId, adapterId, objective });
  if (typeof result !== 'string') throw new Error('task_create returned an unexpected shape');
  return result;
}

/** A user prompt to the task's live implementation session. */
export async function taskPrompt(taskId: string, text: string): Promise<void> {
  requireTauri('task_prompt');
  await invoke('task_prompt', { taskId, text });
}

/** T13 "Done — run checks". `commitMessage` is the user's; required when the worktree has changes. */
export async function taskDone(taskId: string, commitMessage: string | null): Promise<void> {
  requireTauri('task_done');
  await invoke('task_done', { taskId, commitMessage });
}

export async function taskPause(taskId: string): Promise<void> {
  requireTauri('task_pause');
  await invoke('task_pause', { taskId });
}

/** Cancels only the current turn (ACP `session/cancel`); rejects with `no_live_turn` when none runs. */
export async function taskStopTurn(taskId: string): Promise<void> {
  requireTauri('task_stop_turn');
  await invoke('task_stop_turn', { taskId });
}

export async function taskCancel(taskId: string): Promise<void> {
  requireTauri('task_cancel');
  await invoke('task_cancel', { taskId });
}

export async function taskResume(taskId: string): Promise<void> {
  requireTauri('task_resume');
  await invoke('task_resume', { taskId });
}

/** `failed → queued`: restarts from `running` in the same worktree. */
export async function taskRetry(taskId: string): Promise<void> {
  requireTauri('task_retry');
  await invoke('task_retry', { taskId });
}
