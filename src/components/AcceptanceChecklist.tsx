import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { acceptanceConfirm, acceptanceDefine, acceptanceReset, type Checklist, type ChecklistItem } from '../ipc/acceptance';
import type { AcceptanceStatus, TaskState } from '../ipc/contract';
import { ipcErrorCode } from '../ipc/trust';

export interface AcceptanceChecklistProps {
  taskId: string;
  /** The task's current checklist (`tasks.acceptance_json`), if any. */
  checklist?: Checklist;
  /** True while the task is `queued`, `preparing` or `running` (the backend checks it again). */
  canDefine: boolean;
  /** The task's state, for the reason shown while `canDefine` is false. */
  taskState?: TaskState;
  /** Names of the project's configured checks, when known; a missing name is shown as such. */
  configuredChecks?: readonly string[];
  /** Called after a change was recorded, so the parent re-reads the task. */
  onChanged?: () => void;
  /** True while the "Mark verified" dialog is open: it covers the page. */
  onConfirmingChange?: (open: boolean) => void;
}

/** Every status has a text (a new schema status fails `npm run typecheck` until it has one). */
const STATUS_KEYS: Record<Exclude<AcceptanceStatus, 'passed'>, MessageKey> = {
  failing: 'acceptance.status.failing',
  claimed: 'acceptance.status.claimed',
};

function errorMessage(err: unknown): string {
  if (typeof err === 'object' && err !== null && typeof (err as { message?: unknown }).message === 'string') {
    return (err as { message: string }).message;
  }
  return String(err);
}

/**
 * The task's acceptance checklist in the inspector (P6-3). Statuses are text, never only a color;
 * `claimed` reads "not verified". Items are marked verified one at a time through a dialog that
 * shows the item; there is no "verify all" and no keyboard shortcut.
 */
export function AcceptanceChecklist({ taskId, checklist, canDefine, taskState, configuredChecks, onChanged, onConfirmingChange }: AcceptanceChecklistProps) {
  const tr = useT();
  const [shown, setShown] = useState<Checklist | undefined>(checklist);
  const [confirming, setConfirming] = useState<ChecklistItem | undefined>();
  const [notice, setNotice] = useState<string | undefined>();
  const [mode, setMode] = useState<'lines' | 'json'>('lines');
  const [text, setText] = useState('');
  const active = useRef(true);
  useEffect(() => {
    active.current = true;
    return () => {
      active.current = false;
    };
  }, []);
  useEffect(() => setShown(checklist), [checklist]);
  const dialogOpen = confirming !== undefined;
  useLayoutEffect(() => {
    if (!dialogOpen) return;
    onConfirmingChange?.(true);
    return () => onConfirmingChange?.(false);
  }, [dialogOpen, onConfirmingChange]);

  const run = async (job: () => Promise<void>) => {
    setNotice(undefined);
    try {
      await job();
      if (active.current) onChanged?.();
    } catch (err) {
      if (!active.current) return;
      const code = ipcErrorCode(err);
      setNotice(code === 'acceptance_stale'
        ? tr('acceptance.stale')
        : code === 'acceptance_wrong_state'
          ? tr('acceptance.wrongState')
          : tr('acceptance.error', { message: errorMessage(err) }));
    }
  };

  const confirm = (item: ChecklistItem) => {
    setConfirming(undefined);
    void run(() => acceptanceConfirm(taskId, item.item_id, item.status));
  };
  const reset = (item: ChecklistItem) => void run(() => acceptanceReset(taskId, item.item_id));
  const define = () => void run(async () => {
    const next = await acceptanceDefine(taskId, mode === 'lines' ? { lines: text } : { json: text });
    if (!active.current) return;
    setShown(next);
    setText('');
  });

  return <section aria-labelledby="acceptance-title">
    <h3 id="acceptance-title">{tr('acceptance.title')}</h3>
    {notice !== undefined && <p role="alert">{notice}</p>}
    {shown === undefined
      ? <p>{tr('acceptance.empty')}</p>
      : <ul>{shown.items.map(item =>
        <ItemRow key={item.item_id} item={item} configuredChecks={configuredChecks}
          onVerify={() => setConfirming(item)} onReset={() => reset(item)}/>)}</ul>}
    {canDefine && <div className="adapter-manual">
      <p><small>{tr('acceptance.defineHint')}</small></p>
      <fieldset>
        <legend>{tr('acceptance.input.format')}</legend>
        <label><input type="radio" name="acceptance-mode" checked={mode === 'lines'} onChange={() => setMode('lines')}/>{tr('acceptance.input.lines')}</label>
        <label><input type="radio" name="acceptance-mode" checked={mode === 'json'} onChange={() => setMode('json')}/>{tr('acceptance.input.json')}</label>
      </fieldset>
      <label className="adapter-field">{tr(mode === 'lines' ? 'acceptance.input.lines' : 'acceptance.input.json')}
        <textarea rows={4} spellCheck={false} value={text} onChange={e => setText(e.target.value)}/>
      </label>
      <div className="adapter-actions"><button type="button" className="secondary-button small" onClick={define}>{tr('acceptance.define')}</button></div>
    </div>}
    {!canDefine && <p><small>{tr(taskState === 'interrupted' ? 'acceptance.notDefinable.interrupted' : 'acceptance.notDefinable.other')}</small></p>}
    {confirming !== undefined && <div className="switcher-backdrop">
      <section className="switcher" role="dialog" aria-modal="true" aria-labelledby="acceptance-confirm-title">
        <h2 id="acceptance-confirm-title">{tr('acceptance.confirmTitle')}</h2>
        <p data-testid="acceptance-confirm-item">{confirming.description}</p>
        <p><small>{tr('acceptance.confirmHint')}</small></p>
        <div className="composer-buttons">
          <button type="button" className="primary-button" onClick={() => confirm(confirming)}>{tr('acceptance.confirm')}</button>
          <button type="button" onClick={() => setConfirming(undefined)}>{tr('acceptance.cancel')}</button>
        </div>
      </section>
    </div>}
  </section>;
}

function statusText(tr: ReturnType<typeof useT>, item: ChecklistItem): string {
  if (item.status !== 'passed') return tr(STATUS_KEYS[item.status]);
  const ev = item.evidence;
  if (ev !== undefined && 'check_id' in ev) return tr('acceptance.status.passedByCheck', { checkId: ev.check_id });
  return tr('acceptance.status.passed', { time: ev !== undefined && 'user_confirmed_at' in ev ? ev.user_confirmed_at : '?' });
}

function ItemRow({ item, configuredChecks, onVerify, onReset }: {
  item: ChecklistItem;
  configuredChecks?: readonly string[];
  onVerify: () => void;
  onReset: () => void;
}) {
  const tr = useT();
  const v = item.verification;
  const kind = v.kind === 'check' ? tr('acceptance.kind.check', { name: v.check_name }) : tr('acceptance.kind.manual');
  const missing = v.kind === 'check' && configuredChecks !== undefined && !configuredChecks.includes(v.check_name);
  return <li data-item-id={item.item_id}>
    <span>{item.description}</span> · <strong data-testid="acceptance-status">{statusText(tr, item)}</strong> · <small>{kind}</small>
    {missing && <> · <small role="alert">{tr('acceptance.checkNotConfigured')}</small></>}
    {' '}
    {item.status !== 'passed' && <button type="button" onClick={onVerify}>{tr('acceptance.markVerified')}</button>}
    {item.status !== 'failing' && <button type="button" onClick={onReset}>{tr('acceptance.markNotVerified')}</button>}
  </li>;
}
