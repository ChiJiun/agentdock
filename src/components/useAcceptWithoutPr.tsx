import { useEffect, useId, useRef, useState, type ReactElement } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { reviewAcceptWithoutPr, reviewProceedToPr, unverifiedIdsOf } from '../ipc/review';
import type { TaskView } from '../ipc/tasks';
import { refocus, type useTaskActionRunner } from './TaskActions';

interface ShownItem { id: string; description: string }

/** The unverified items of the task's checklist (not `passed`), in checklist order. */
function unverifiedOf(task: TaskView): ShownItem[] {
  return (task.acceptance?.items ?? []).filter(i => i.status !== 'passed').map(i => ({ id: i.item_id, description: i.description }));
}

interface ExitProps {
  task: TaskView;
  busy: boolean;
  disabled?: boolean;
  run: ReturnType<typeof useTaskActionRunner>['run'];
  onChanged: () => void;
  describeOther?: (err: unknown) => string | undefined;
  onDone?: () => void;
  /** The confirm was opened: the caller closes the other one it shows. */
  onOpen?: () => void;
}
interface AcknowledgedExit { trigger: ReactElement | false; panel: ReactElement | false; close: () => void }

/**
 * One of the user's two decisions that end a review, both with the unverified acceptance items acknowledged: a click opens
 * a confirm with one checkbox per unverified item (the button stays disabled until all are ticked), and sends exactly the
 * ids shown. `unverified_items` shows the confirm again with the current ids. `describeOther` words every other rejection.
 */
function useAcknowledgedExit({ task, busy, disabled = false, available = true, primary = false, run, onChanged, describeOther, onDone, onOpen, send: command, texts }: ExitProps & {
  /** `false` hides the button and drops an open confirm. */
  available?: boolean;
  /** The next step, not one of several choices. */
  primary?: boolean;
  send: (taskId: string, acknowledgedIds: string[]) => Promise<void>;
  texts: Record<'trigger' | 'body' | 'unverified' | 'confirm' | 'unverifiedChanged', MessageKey>;
}): AcknowledgedExit {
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
  const offered = task.state === 'review' && available;
  useEffect(() => { setConfirm(null); }, [task.task_id, offered]);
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
      return tr(texts.unverifiedChanged);
    };
    void run(() => command(started, shown.map(i => i.id)), e.currentTarget, describe).then(ok => {
      if (!ok || currentTask.current !== started) return;
      setConfirm(null);
      onDone?.();
    });
  };
  const trigger = offered && <button type="button" className={primary && confirm === null ? 'primary-button' : 'secondary-button'} ref={completeBtn} disabled={busy || disabled || confirm !== null} onClick={() => { setConfirm({ items: unverifiedOf(task), ticked: [] }); setFocusTick(n => n + 1); onOpen?.(); }}>{tr(texts.trigger)}</button>;
  const panel = offered && confirm !== null && <div role="group" ref={groupEl} tabIndex={-1} aria-labelledby={titleId} aria-describedby={bodyId} className="accept-confirm">
    <p id={titleId}><strong>{tr(texts.trigger)}</strong></p>
    <p id={bodyId}>{tr(texts.body)}</p>
    {confirm.items.length > 0 && <>
      <p>{tr(texts.unverified)}</p>
      <ul>
        {confirm.items.map((item, n) => <li key={item.id}><label>
          <input type="checkbox" ref={n === 0 ? firstBox : undefined} disabled={busy} checked={isTicked(item)}
            onChange={ev => setConfirm({ ...confirm, ticked: ev.target.checked ? [...confirm.ticked.filter(t => t.id !== item.id), { id: item.id, description: descriptionOf(item) }] : confirm.ticked.filter(t => t.id !== item.id) })}/>
          {' '}{descriptionOf(item)}
        </label></li>)}
      </ul>
    </>}
    <div className="composer-buttons">
      <button type="button" className="primary-button" ref={confirmBtn} onKeyDown={e => { if (e.repeat) e.preventDefault(); }} disabled={busy || disabled || confirm.items.some(i => !isTicked(i))} onClick={send}>{tr(texts.confirm)}</button>
      <button type="button" className="secondary-button" disabled={busy} onClick={e => { setConfirm(null); refocus(e.currentTarget, () => completeBtn.current); }}>{tr('tasks.acceptWithoutPr.back')}</button>
    </div>
  </div>;
  return { trigger, panel, close: () => setConfirm(null) };
}

const ACCEPT_TEXTS = {
  trigger: 'tasks.action.acceptWithoutPr', body: 'tasks.acceptWithoutPr.body', unverified: 'tasks.acceptWithoutPr.unverified',
  confirm: 'tasks.acceptWithoutPr.confirm', unverifiedChanged: 'tasks.error.unverified_items',
} as const;
const PROCEED_TEXTS = {
  trigger: 'review.proceed', body: 'review.proceed.body', unverified: 'review.proceed.unverified',
  confirm: 'review.proceed.confirm', unverifiedChanged: 'review.proceed.unverifiedChanged',
} as const;

/** "Complete without PR" (P8-3c), shared by `TaskActions` and `FindingsPanel`. */
export function useAcceptWithoutPr(props: ExitProps): AcknowledgedExit {
  return useAcknowledgedExit({ ...props, send: reviewAcceptWithoutPr, texts: ACCEPT_TEXTS });
}

/** "Proceed to PR" (P8-5c): the user's own approval, which an AI verdict only makes `available`. */
export function useProceedToPr(props: ExitProps & { available: boolean }): AcknowledgedExit {
  return useAcknowledgedExit({ ...props, primary: true, send: reviewProceedToPr, texts: PROCEED_TEXTS });
}
