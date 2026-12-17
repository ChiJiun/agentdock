import { useEffect, useId, useRef, useState } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { reviewAcceptWithoutPr, unverifiedIdsOf } from '../ipc/review';
import { ipcErrorCode } from '../ipc/trust';
import { TASK_ERROR_CODES, taskCancel, taskPause, taskRetry, type TaskView } from '../ipc/tasks';
import type { TaskState } from '../ipc/contract';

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
            ? tr(`tasks.error.${code}` as MessageKey)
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
  return { busy, error, run, alertEl };
}

/** Moves focus once the button is enabled again, unless the user already moved it elsewhere. */
function refocus(trigger: HTMLElement | null | undefined, target: () => HTMLElement | null) {
  if (!trigger) return;
  setTimeout(() => {
    const active = document.activeElement;
    if (active !== null && active !== document.body && active !== trigger) return;
    const el = target();
    if (el?.isConnected) el.focus();
  }, 0);
}

interface ShownItem { id: string; description: string }

/** The unverified items of the task's checklist (not `passed`), in checklist order. */
function unverifiedOf(task: TaskView): ShownItem[] {
  return (task.acceptance?.items ?? []).filter(i => i.status !== 'passed').map(i => ({ id: i.item_id, description: i.description }));
}

/**
 * "Pause", "Cancel task" and "Retry task" for the selected task (P8-3 §4), and in `review` "Complete without PR" (P8-3c):
 * a click opens a confirm with one checkbox per unverified acceptance item (the button stays disabled until all are ticked),
 * and sends exactly the ids shown. `unverified_items` shows the confirm again with the current ids. Mounted by P8-5a.
 */
export function TaskActions({ task, onChanged }: { task: TaskView; onChanged: () => void }) {
  const tr = useT();
  const { busy, error, run, alertEl } = useTaskActionRunner(task.task_id, onChanged);
  const [confirm, setConfirm] = useState<{ items: ShownItem[]; ticked: ShownItem[] } | null>(null);
  const completeBtn = useRef<HTMLButtonElement>(null);
  const confirmBtn = useRef<HTMLButtonElement>(null);
  const firstBox = useRef<HTMLInputElement>(null);
  const groupEl = useRef<HTMLDivElement>(null);
  const acceptance = useRef(task.acceptance);
  acceptance.current = task.acceptance;
  const titleId = useId();
  const bodyId = useId();
  const [focusTick, setFocusTick] = useState(0);
  const currentTask = useRef(task.task_id);
  currentTask.current = task.task_id;
  const inReview = task.state === 'review';
  useEffect(() => { setConfirm(null); }, [task.task_id, inReview]);
  // Focus never lands on the button that ends the task: the first checkbox, or the group itself when there is nothing to tick.
  useEffect(() => {
    if (focusTick === 0) return;
    // Like `refocus`: leave the focus alone when the user has already moved it somewhere else that still exists.
    const active = document.activeElement;
    if (active === null || active === document.body || active === completeBtn.current || active === confirmBtn.current || !document.contains(active)) (firstBox.current ?? groupEl.current)?.focus();
  }, [focusTick]);
  const pause = PAUSABLE.includes(task.state);
  const cancel = !NOT_CANCELLABLE.includes(task.state);
  const retry = task.state === 'failed';
  const accept = inReview;
  if (!pause && !cancel && !retry) return null;
  // A ticked item counts only while its description is still the one the user ticked: a rewritten description needs a new tick.
  const descriptionOf = (item: ShownItem) => task.acceptance?.items.find(i => i.item_id === item.id)?.description ?? item.description;
  const isTicked = (item: ShownItem) => confirm?.ticked.some(t => t.id === item.id && t.description === descriptionOf(item)) ?? false;
  const send = (e: { currentTarget: HTMLElement }) => {
    if (confirm === null) return;
    const started = task.task_id;
    const shown = confirm.items;
    const describe = (err: unknown) => {
      const ids = unverifiedIdsOf(err);
      if (ids === undefined) return undefined;
      // Called by the runner only while this task is still the current one.
      setConfirm({ items: ids.map(id => shown.find(i => i.id === id) ?? { id, description: acceptance.current?.items.find(i => i.item_id === id)?.description ?? id }), ticked: [] });
      setFocusTick(n => n + 1);
      try {
        onChanged();
      } catch (e) {
        console.error('onChanged failed after unverified_items', e);
      }
      return tr('tasks.error.unverified_items');
    };
    void run(() => reviewAcceptWithoutPr(started, shown.map(i => i.id)), e.currentTarget, describe).then(ok => {
      if (ok && currentTask.current === started) setConfirm(null);
    });
  };
  return <div className="task-actions">
    <div className="composer-buttons">
      {pause && <button type="button" className="secondary-button" disabled={busy} onClick={e => void run(() => taskPause(task.task_id), e.currentTarget)}>{tr('tasks.action.pause')}</button>}
      {accept && <button type="button" className="secondary-button" ref={completeBtn} disabled={busy || confirm !== null} onClick={() => { setConfirm({ items: unverifiedOf(task), ticked: [] }); setFocusTick(n => n + 1); }}>{tr('tasks.action.acceptWithoutPr')}</button>}
      {retry && <button type="button" className="secondary-button" disabled={busy} onClick={e => void run(() => taskRetry(task.task_id), e.currentTarget)}>{tr('tasks.action.retry')}</button>}
      {cancel && <button type="button" className="secondary-button" disabled={busy} onClick={e => void run(() => taskCancel(task.task_id), e.currentTarget)}>{tr('tasks.action.cancel')}</button>}
    </div>
    {error !== null && <p role="alert" tabIndex={-1} ref={alertEl}>{error}</p>}
    {accept && confirm !== null && <div role="group" ref={groupEl} tabIndex={-1} aria-labelledby={titleId} aria-describedby={bodyId} className="accept-confirm">
      <p id={titleId}><strong>{tr('tasks.action.acceptWithoutPr')}</strong></p>
      <p id={bodyId}>{tr('tasks.acceptWithoutPr.body')}</p>
      {confirm.items.length > 0 && <>
        <p>{tr('tasks.acceptWithoutPr.unverified')}</p>
        <ul>
          {confirm.items.map((item, n) => <li key={item.id}><label>
            <input type="checkbox" ref={n === 0 ? firstBox : undefined} disabled={busy} checked={isTicked(item)}
              onChange={ev => setConfirm({ ...confirm, ticked: ev.target.checked ? [...confirm.ticked.filter(t => t.id !== item.id), { id: item.id, description: descriptionOf(item) }] : confirm.ticked.filter(t => t.id !== item.id) })}/>
            {' '}{descriptionOf(item)}
          </label></li>)}
        </ul>
      </>}
      <div className="composer-buttons">
        <button type="button" className="primary-button" ref={confirmBtn} onKeyDown={e => { if (e.repeat) e.preventDefault(); }} disabled={busy || confirm.items.some(i => !isTicked(i))} onClick={send}>{tr('tasks.acceptWithoutPr.confirm')}</button>
        <button type="button" className="secondary-button" disabled={busy} onClick={e => { setConfirm(null); refocus(e.currentTarget, () => completeBtn.current); }}>{tr('tasks.acceptWithoutPr.back')}</button>
      </div>
    </div>}
  </div>;
}
