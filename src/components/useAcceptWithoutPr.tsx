import { useEffect, useId, useRef, useState, type ReactElement } from 'react';
import { useT } from '../i18n/context';
import { reviewAcceptWithoutPr, unverifiedIdsOf } from '../ipc/review';
import type { TaskView } from '../ipc/tasks';
import { refocus, type useTaskActionRunner } from './TaskActions';

interface ShownItem { id: string; description: string }

/** The unverified items of the task's checklist (not `passed`), in checklist order. */
function unverifiedOf(task: TaskView): ShownItem[] {
  return (task.acceptance?.items ?? []).filter(i => i.status !== 'passed').map(i => ({ id: i.item_id, description: i.description }));
}

/**
 * "Complete without PR" (P8-3c), shared by `TaskActions` and `FindingsPanel`: a click opens a confirm with one checkbox
 * per unverified acceptance item (the button stays disabled until all are ticked), and sends exactly the ids shown.
 * `unverified_items` shows the confirm again with the current ids. `describeOther` words every other rejection.
 */
export function useAcceptWithoutPr({ task, busy, disabled = false, run, onChanged, describeOther, onAccepted }: {
  task: TaskView;
  busy: boolean;
  disabled?: boolean;
  run: ReturnType<typeof useTaskActionRunner>['run'];
  onChanged: () => void;
  describeOther?: (err: unknown) => string | undefined;
  onAccepted?: () => void;
}): { trigger: ReactElement | false; panel: ReactElement | false } {
  const tr = useT();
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
  // A ticked item counts only while its description is still the one the user ticked: a rewritten description needs a new tick.
  const descriptionOf = (item: ShownItem) => task.acceptance?.items.find(i => i.item_id === item.id)?.description ?? item.description;
  const isTicked = (item: ShownItem) => confirm?.ticked.some(t => t.id === item.id && t.description === descriptionOf(item)) ?? false;
  const send = (e: { currentTarget: HTMLElement }) => {
    if (confirm === null) return;
    const started = task.task_id;
    const shown = confirm.items;
    const describe = (err: unknown) => {
      const ids = unverifiedIdsOf(err);
      if (ids === undefined) return describeOther?.(err);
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
      if (!ok || currentTask.current !== started) return;
      setConfirm(null);
      onAccepted?.();
    });
  };
  const trigger = inReview && <button type="button" className="secondary-button" ref={completeBtn} disabled={busy || disabled || confirm !== null} onClick={() => { setConfirm({ items: unverifiedOf(task), ticked: [] }); setFocusTick(n => n + 1); }}>{tr('tasks.action.acceptWithoutPr')}</button>;
  const panel = inReview && confirm !== null && <div role="group" ref={groupEl} tabIndex={-1} aria-labelledby={titleId} aria-describedby={bodyId} className="accept-confirm">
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
      <button type="button" className="primary-button" ref={confirmBtn} onKeyDown={e => { if (e.repeat) e.preventDefault(); }} disabled={busy || disabled || confirm.items.some(i => !isTicked(i))} onClick={send}>{tr('tasks.acceptWithoutPr.confirm')}</button>
      <button type="button" className="secondary-button" disabled={busy} onClick={e => { setConfirm(null); refocus(e.currentTarget, () => completeBtn.current); }}>{tr('tasks.acceptWithoutPr.back')}</button>
    </div>
  </div>;
  return { trigger, panel };
}
