import { changesSummary } from '../ipc/changes';
import { checksRun, type CheckState } from '../ipc/checks';
import { taskDone, type TaskView } from '../ipc/tasks';
import { ipcErrorCode } from '../ipc/trust';
import { useT } from '../i18n/context';
import { useChecksPolling } from './ChecksPanel';
import { isDirty } from './CommitDialog';
import { useTaskActionRunner } from './TaskActions';

/** Results that did not finish a run properly (P8-5 §1 "Re-run checks"); a `passed` row is not a reason to run again. */
const RERUN_STATES: readonly CheckState[] = ['errored', 'cancelled', 'failed'];

/** `checks_run` answers `conflict` / `not_found`; the task error texts have the matching wording. */
async function asTaskError(action: () => Promise<void>): Promise<void> {
  try {
    await action();
  } catch (err) {
    const message = String((err as { message?: unknown } | null)?.message ?? '');
    const code = ipcErrorCode(err);
    if (code === 'conflict') throw { code: 'checks_running', message };
    if (code === 'not_found') throw { code: 'task_not_found', message };
    throw err;
  }
}

export interface TaskDoneActionsProps {
  task: TaskView;
  onChanged: () => void;
  /** The worktree is dirty: the shell opens `CommitDialog` for this task (and ignores it when another task is selected by now). */
  onNeedCommit: (taskId: string) => void;
}

/**
 * Task header buttons of P8-5b PR 1: "Done — run checks" (`running`) and "Re-run checks" (`verifying`).
 * "Done" reads the Changes summary at the click: dirty -> `onNeedCommit`; clean -> `task_done(task, null)`;
 * a failed read sends nothing. "Re-run checks" is the existing `checks_run`; there is no other re-run command.
 * Mount with `key={task.task_id}`; a request that started under another task never writes state afterwards.
 */
export function TaskDoneActions({ task, onChanged, onNeedCommit }: TaskDoneActionsProps) {
  const tr = useT();
  const { busy, error, run, alertEl } = useTaskActionRunner(task.task_id, onChanged);
  const verifying = task.state === 'verifying';
  const polled = useChecksPolling(task.task_id, verifying);
  const done = task.state === 'running';
  const rerun = verifying && polled.loaded && !polled.checks.some(c => c.state === 'running') &&
    (polled.checks.length === 0 || polled.checks.some(c => RERUN_STATES.includes(c.state)));
  if (!done && !rerun && error === null) return null;
  const id = task.task_id;
  return <div className="task-done-actions">
    <div className="composer-buttons">
      {done && <button type="button" className="primary-button" disabled={busy} onClick={e => void run(async () => {
        const summary = await changesSummary(id);
        if (isDirty(summary)) onNeedCommit(id);
        else await taskDone(id, null);
      }, e.currentTarget)}>{tr('tasks.action.done')}</button>}
      {rerun && <button type="button" disabled={busy} onClick={e => void run(() => asTaskError(() => checksRun(id)), e.currentTarget)}>{tr('tasks.action.rerunChecks')}</button>}
    </div>
    {error !== null && <p role="alert" tabIndex={-1} ref={alertEl}>{error}</p>}
  </div>;
}
