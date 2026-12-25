import { useCallback, useEffect, useRef, useState } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { ipcErrorCode } from '../ipc/trust';
import { TASK_ERROR_CODES, taskCancel, taskPause, taskRetry, type TaskView } from '../ipc/tasks';
import type { TaskState } from '../ipc/contract';
import { useAcceptWithoutPr } from './useAcceptWithoutPr';

const PAUSABLE: readonly TaskState[] = ['preparing', 'running', 'awaiting_approval', 'verifying', 'review', 'pr', 'ci'];
const NOT_CANCELLABLE: readonly TaskState[] = ['completed', 'failed', 'cancelled', 'interrupted'];

const ERROR_TEXT_CODES: readonly string[] = [...TASK_ERROR_CODES, 'starting', 'startup_failed'];

/**
 * Runs one task command at a time. A rejection is shown (its code's text, else the raw message),
 * never swallowed. State resets when `taskId` changes and a request that started under another
 * `taskId` never writes busy, error, in-flight or focus afterwards; mount with `key={task.task_id}` as well.
 */
export function useTaskActionRunner(taskId: string, onChanged: () => void) {
  const tr = useT();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const alive = useRef(true);
  const inFlight = useRef(false);
  const generation = useRef(0);
  const alertEl = useRef<HTMLParagraphElement>(null);
  useEffect(() => {
    generation.current += 1;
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

  /** `describe` (P8-5b) may give a more specific text for a rejection; `undefined` falls back to the code's task text. */
  const run = async (action: () => Promise<void>, returnFocus?: HTMLElement | null, describe?: (err: unknown) => string | undefined): Promise<boolean> => {
    if (inFlight.current) return false;
    inFlight.current = true;
    const started = generation.current;
    setBusy(true);
    setError(null);
    try {
      await action();
    } catch (err) {
      if (started === generation.current) {
        inFlight.current = false;
        if (alive.current) {
          const code = ipcErrorCode(err);
          const message = typeof err === 'object' && err !== null && typeof (err as { message?: unknown }).message === 'string'
            ? (err as { message: string }).message
            : String(err);
          setError(describe?.(err) ?? (code !== undefined && ERROR_TEXT_CODES.includes(code)
            ? tr(`tasks.error.${code}` as MessageKey, { message })
            : tr('tasks.error.unknown', { message })));
          setBusy(false);
        }
        refocus(returnFocus, () => alertEl.current);
      }
      return false;
    }
    const current = started === generation.current;
    if (current) {
      inFlight.current = false;
      if (alive.current) setBusy(false);
    }
    try {
      onChanged();
    } catch (err) {
      console.error('onChanged failed after a task action', err);
    }
    if (current) refocus(returnFocus, () => returnFocus ?? null);
    return true;
  };
  const clearError = useCallback(() => setError(null), []);
  return { busy, error, run, alertEl, clearError };
}

/** Moves focus once the button is enabled again, unless the user already moved it elsewhere. */
export function refocus(trigger: HTMLElement | null | undefined, target: () => HTMLElement | null) {
  if (!trigger) return;
  setTimeout(() => {
    const active = document.activeElement;
    if (active !== null && active !== document.body && active !== trigger) return;
    const el = target();
    if (el?.isConnected) el.focus();
  }, 0);
}

/**
 * "Pause", "Cancel task" and "Retry task" for the selected task (P8-3 §4), and in `review` "Complete without PR" (P8-3c):
 * a click opens a confirm with one checkbox per unverified acceptance item (the button stays disabled until all are ticked),
 * and sends exactly the ids shown. `unverified_items` shows the confirm again with the current ids. Mounted by P8-5a.
 */
export function TaskActions({ task, onChanged }: { task: TaskView; onChanged: () => void }) {
  const tr = useT();
  const { busy, error, run, alertEl } = useTaskActionRunner(task.task_id, onChanged);
  const accept = useAcceptWithoutPr({ task, busy, run, onChanged });
  const pause = PAUSABLE.includes(task.state);
  const cancel = !NOT_CANCELLABLE.includes(task.state);
  const retry = task.state === 'failed';
  if (!pause && !cancel && !retry) return null;
  return <div className="task-actions">
    <div className="composer-buttons">
      {pause && <button type="button" className="secondary-button" disabled={busy} onClick={e => void run(() => taskPause(task.task_id), e.currentTarget)}>{tr('tasks.action.pause')}</button>}
      {accept.trigger}
      {retry && <button type="button" className="secondary-button" disabled={busy} onClick={e => void run(() => taskRetry(task.task_id), e.currentTarget)}>{tr('tasks.action.retry')}</button>}
      {cancel && <button type="button" className="secondary-button" disabled={busy} onClick={e => void run(() => taskCancel(task.task_id), e.currentTarget)}>{tr('tasks.action.cancel')}</button>}
    </div>
    {error !== null && <p role="alert" tabIndex={-1} ref={alertEl}>{error}</p>}
    {accept.panel}
  </div>;
}
