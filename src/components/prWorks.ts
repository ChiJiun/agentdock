import type { PublishBlocker } from '../ipc/ci';
import type { ReconcileFinding, TaskState } from '../ipc/contract';
import type { PrPreview, PrState, PrText } from '../ipc/publish';
import type { TaskFailureCode, TaskView } from '../ipc/tasks';
import type { PublishFamily } from './publishProblem';

/** How the last command of a task ended, when the task's own status does not show it. */
export type PrOutcome =
  | { kind: 'failed'; family: PublishFamily; err: unknown }
  | { kind: 'already_pushed' }
  /** `key`: the status the blockers belong to (`statusKey`). */
  | { kind: 'checked'; key: string; blockers: PublishBlocker[] }
  | { kind: 'reconciled'; finding: ReconcileFinding; evidence: string }
  /** No `state`: it could not be read. */
  | { kind: 'created'; reused: boolean; state?: PrState };

/** What the user writes. An empty `base`: the repository's default branch. */
export interface PrForm { title: string; body: string; base: string; draft: boolean }

export interface PrWork {
  /** The state last listed. */
  state: TaskState;
  /** The command in progress. `done` never rejects: it ends after `outcome` is written. */
  sending?: { kind: 'push' | 'check' | 'reconcile' | 'preview' | 'create' | 'accept' | 'send_back' | 'give_up'; done: Promise<void> };
  outcome?: PrOutcome;
  /** The note of "Send back" in `ci`, until it was sent. */
  note?: string;
  form?: PrForm;
  /** What the user was shown, and the very request it was made from: only these two are sent. */
  preview?: { text: PrText; shown: PrPreview };
}

/**
 * The tasks known to be in the PR part of the workflow, by id. Kept in memory by `DesktopWorkspace`, because a push
 * outlives the panel: it settles only after the user decided its approval and the push ended.
 */
export type PrWorks = Map<string, PrWork>;

/** `undefined`: the state alone does not tell, an approval, a failure or an end belongs to any phase. */
function inPrPart(task: TaskView): boolean | undefined {
  switch (task.state) {
    case 'pr': case 'ci': return true;
    case 'interrupted': return task.interruption?.phase === 'pr' || task.interruption?.phase === 'ci';
    case 'awaiting_approval': case 'failed': case 'completed': case 'cancelled': return undefined;
    default: return false;
  }
}

/**
 * T36 and T45, the failures that can leave an operation with an unknown outcome behind: only `pr` starts one, and `ci` is
 * entered only without one. Such a task cannot be retried until the user checks it, also after a restart.
 */
const FAILED_FROM_PR: readonly TaskFailureCode[] = ['operation_failed', 'abandoned_by_user'];

/** One approval round trip (T19): why it ended must survive the way back to `pr`. */
const APPROVAL_LOOP: readonly TaskState[] = ['pr', 'awaiting_approval'];

/** `created` also outlives the step to `ci`, which the backend takes by itself as soon as the pull request is there. */
function outcomeStays({ outcome, state }: PrWork, next: TaskState): boolean {
  return state === next || (APPROVAL_LOOP.includes(state) && (APPROVAL_LOOP.includes(next) || (outcome?.kind === 'created' && next === 'ci')));
}

/** Call it with every task list, before the list is rendered. */
export function notePrTasks(works: PrWorks, tasks: readonly TaskView[]): void {
  for (const task of tasks) {
    const work = works.get(task.task_id);
    const inside = inPrPart(task);
    if (work === undefined) {
      if (inside) works.set(task.task_id, { state: task.state });
    } else if (inside === false && work.sending === undefined) {
      works.delete(task.task_id);
    } else {
      if (!outcomeStays(work, task.state)) work.outcome = undefined;
      work.state = task.state;
    }
  }
}

/**
 * Only then is `task_pr_status` read: every other task has nothing to show and must not depend on that command. A completed
 * or cancelled task is always asked, because only the answer tells whether it has a pull request, or an operation with an
 * unknown outcome that keeps it in the inbox until the user checks it. So is a task that failed out of the PR part.
 */
export function showsPrPanel(works: PrWorks, task: TaskView): boolean {
  const failedFromPr = task.state === 'failed' && FAILED_FROM_PR.some(code => code === task.failure?.code);
  return task.state === 'completed' || task.state === 'cancelled' || failedFromPr || (inPrPart(task) !== false && works.has(task.task_id));
}

/** Starts `action` unless a command of this task runs. The outcome is written even when no panel is mounted any more. */
export function startPrCommand(
  works: PrWorks, taskId: string, command: { kind: NonNullable<PrWork['sending']>['kind']; family: PublishFamily },
  action: () => Promise<PrOutcome | undefined>, onChanged: () => void,
): void {
  const work = works.get(taskId);
  if (work === undefined || work.sending !== undefined) return;
  work.outcome = undefined;
  const done = action()
    .catch((err: unknown): PrOutcome => ({ kind: 'failed', family: command.family, err }))
    .then(outcome => {
      work.sending = undefined;
      work.outcome = outcome;
      onChanged();
    });
  work.sending = { kind: command.kind, done };
}
