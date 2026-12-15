import { useEffect, useRef, useState } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { ipcErrorCode } from '../ipc/trust';
import { TASK_ERROR_CODES, taskCancel, taskPause, taskRetry, type TaskView } from '../ipc/tasks';
import type { TaskState } from '../ipc/contract';

const PAUSABLE: readonly TaskState[] = ['preparing', 'running', 'awaiting_approval', 'verifying', 'review', 'pr', 'ci'];
const NOT_CANCELLABLE: readonly TaskState[] = ['completed', 'failed', 'cancelled', 'interrupted'];

/** The text of a rejected task command: the code's own message, else the raw message. Never swallowed. */
export function useTaskActionRunner(onChanged: () => void) {
  const tr = useT();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);

  const run = async (action: () => Promise<void>): Promise<boolean> => {
    setBusy(true);
    setError(null);
    try {
      await action();
      if (alive.current) setBusy(false);
      onChanged();
      return true;
    } catch (err) {
      if (alive.current) {
        const code = ipcErrorCode(err);
        const message = typeof err === 'object' && err !== null && typeof (err as { message?: unknown }).message === 'string'
          ? (err as { message: string }).message
          : String(err);
        setError(code !== undefined && (TASK_ERROR_CODES as readonly string[]).includes(code)
          ? tr(`tasks.error.${code}` as MessageKey)
          : tr('tasks.error.unknown', { message }));
        setBusy(false);
      }
      return false;
    }
  };
  return { busy, error, run };
}

/** "Pause", "Cancel task" and "Retry task" for the selected task (P8-3 §4). Mounted by P8-5a. */
export function TaskActions({ task, onChanged }: { task: TaskView; onChanged: () => void }) {
  const tr = useT();
  const { busy, error, run } = useTaskActionRunner(onChanged);
  const pause = PAUSABLE.includes(task.state);
  const cancel = !NOT_CANCELLABLE.includes(task.state);
  const retry = task.state === 'failed';
  if (!pause && !cancel && !retry) return null;
  return <div className="task-actions">
    <div className="composer-buttons">
      {pause && <button type="button" disabled={busy} onClick={() => void run(() => taskPause(task.task_id))}>{tr('tasks.action.pause')}</button>}
      {retry && <button type="button" disabled={busy} onClick={() => void run(() => taskRetry(task.task_id))}>{tr('tasks.action.retry')}</button>}
      {cancel && <button type="button" disabled={busy} onClick={() => void run(() => taskCancel(task.task_id))}>{tr('tasks.action.cancel')}</button>}
    </div>
    {error !== null && <p role="alert">{error}</p>}
  </div>;
}
