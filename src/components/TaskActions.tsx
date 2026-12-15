import { useEffect, useRef, useState } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { ipcErrorCode } from '../ipc/trust';
import { TASK_ERROR_CODES, taskCancel, taskPause, taskRetry, type TaskView } from '../ipc/tasks';
import type { TaskState } from '../ipc/contract';

const PAUSABLE: readonly TaskState[] = ['preparing', 'running', 'awaiting_approval', 'verifying', 'review', 'pr', 'ci'];
const NOT_CANCELLABLE: readonly TaskState[] = ['completed', 'failed', 'cancelled', 'interrupted'];

const ERROR_TEXT_CODES: readonly string[] = [...TASK_ERROR_CODES, 'starting', 'startup_failed'];

/**
 * Runs one task command at a time. A rejection is shown (its code's text, else the raw message),
 * never swallowed. State resets when `taskId` changes; mount with `key={task.task_id}` as well.
 */
export function useTaskActionRunner(taskId: string, onChanged: () => void) {
  const tr = useT();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const alive = useRef(true);
  const inFlight = useRef(false);
  useEffect(() => {
    inFlight.current = false;
    setBusy(false);
    setError(null);
  }, [taskId]);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);

  const run = async (action: () => Promise<void>, returnFocus?: HTMLElement | null): Promise<boolean> => {
    if (inFlight.current) return false;
    inFlight.current = true;
    setBusy(true);
    setError(null);
    try {
      await action();
      inFlight.current = false;
      if (alive.current) setBusy(false);
      onChanged();
      refocus(returnFocus);
      return true;
    } catch (err) {
      if (alive.current) {
        const code = ipcErrorCode(err);
        const message = typeof err === 'object' && err !== null && typeof (err as { message?: unknown }).message === 'string'
          ? (err as { message: string }).message
          : String(err);
        setError(code !== undefined && ERROR_TEXT_CODES.includes(code)
          ? tr(`tasks.error.${code}` as MessageKey)
          : tr('tasks.error.unknown', { message }));
        setBusy(false);
      }
      inFlight.current = false;
      refocus(returnFocus);
      return false;
    }
  };
  return { busy, error, run };
}

/** Gives focus back once the button is enabled again (it is disabled while the request runs). */
function refocus(el: HTMLElement | null | undefined) {
  if (el) setTimeout(() => el.isConnected && el.focus(), 0);
}

/** "Pause", "Cancel task" and "Retry task" for the selected task (P8-3 §4). Mounted by P8-5a. */
export function TaskActions({ task, onChanged }: { task: TaskView; onChanged: () => void }) {
  const tr = useT();
  const { busy, error, run } = useTaskActionRunner(task.task_id, onChanged);
  const pause = PAUSABLE.includes(task.state);
  const cancel = !NOT_CANCELLABLE.includes(task.state);
  const retry = task.state === 'failed';
  if (!pause && !cancel && !retry) return null;
  return <div className="task-actions">
    <div className="composer-buttons">
      {pause && <button type="button" disabled={busy} onClick={e => void run(() => taskPause(task.task_id), e.currentTarget)}>{tr('tasks.action.pause')}</button>}
      {retry && <button type="button" disabled={busy} onClick={e => void run(() => taskRetry(task.task_id), e.currentTarget)}>{tr('tasks.action.retry')}</button>}
      {cancel && <button type="button" disabled={busy} onClick={e => void run(() => taskCancel(task.task_id), e.currentTarget)}>{tr('tasks.action.cancel')}</button>}
    </div>
    {error !== null && <p role="alert">{error}</p>}
  </div>;
}
