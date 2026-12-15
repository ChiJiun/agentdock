import type { AttentionReason, TaskState } from '../ipc/contract';
import type { TaskView } from '../ipc/tasks';

/** UI-only grouping, not IPC. The array order is the order the sidebar shows. */
export const TASK_GROUPS = ['needs_you', 'running', 'queued', 'done'] as const;
export type TaskGroup = typeof TASK_GROUPS[number];

/** `docs/contracts/attention.md`: the reasons of kind `background`; every other reason waits for the user. */
const BACKGROUND_REASONS: ReadonlySet<AttentionReason> = new Set<AttentionReason>([
  'queued', 'workflow_step', 'agent_working', 'paused', 'waiting_for_reset',
]);

/**
 * `review` is always `needs_you` until P8-5c mounts the findings panel: nothing else moves it on
 * (P8-5 §1 "Core preview rule"). A new `TaskState` without an entry fails `npm run typecheck`.
 */
const BY_STATE: Record<TaskState, TaskGroup | 'attention'> = {
  queued: 'attention',
  preparing: 'attention',
  running: 'attention',
  awaiting_approval: 'needs_you',
  verifying: 'attention',
  review: 'needs_you',
  pr: 'attention',
  ci: 'attention',
  completed: 'done',
  interrupted: 'needs_you',
  failed: 'needs_you',
  cancelled: 'done',
};

function groupOf(task: TaskView, openedFailed: ReadonlySet<string>): TaskGroup {
  if (task.state === 'failed') return openedFailed.has(task.task_id) ? 'done' : 'needs_you';
  const fixed = BY_STATE[task.state];
  if (fixed !== 'attention') return fixed;
  if (task.attention_reason !== null && !BACKGROUND_REASONS.has(task.attention_reason)) return 'needs_you';
  return task.state === 'queued' ? 'queued' : 'running';
}

/** Every task lands in exactly one group; the order inside a group is the input order. */
export function groupTasks(views: TaskView[], openedFailed: ReadonlySet<string>): Record<TaskGroup, TaskView[]> {
  const groups: Record<TaskGroup, TaskView[]> = { needs_you: [], running: [], queued: [], done: [] };
  for (const view of views) groups[groupOf(view, openedFailed)].push(view);
  return groups;
}
