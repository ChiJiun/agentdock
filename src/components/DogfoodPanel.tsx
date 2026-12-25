import { useCallback, useEffect, useId, useRef, useState, type ReactElement } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import {
  DOGFOOD_FORMATS, GATE8_ITEMS, defaultExportFolder, dogfoodErrorCode, dogfoodExport, dogfoodSummary,
  type DogfoodErrorCode, type DogfoodFormat, type Gate8Item, type RunSummary,
} from '../ipc/dogfood';
import { ModalDialog } from './ModalDialog';

const FORMAT_LABEL: Record<DogfoodFormat, MessageKey> = { markdown: 'dogfood.format.markdown', csv: 'dogfood.format.csv' };
const GATE_LABEL: Record<Gate8Item, MessageKey> = {
  ten_completed: 'dogfood.gate.ten_completed', two_concurrent: 'dogfood.gate.two_concurrent', two_test_repairs: 'dogfood.gate.two_test_repairs',
  one_app_recovery: 'dogfood.gate.one_app_recovery', no_integrity_errors: 'dogfood.gate.no_integrity_errors',
};
const ERROR_TEXT: Record<DogfoodErrorCode, MessageKey> = {
  starting: 'dogfood.error.starting', startup_failed: 'dogfood.error.startup_failed', internal: 'dogfood.error.internal',
  dogfood_bad_format: 'dogfood.error.internal', dogfood_bad_path: 'dogfood.error.bad_path', dogfood_folder_missing: 'dogfood.error.folder_missing',
  dogfood_inside_repo: 'dogfood.error.inside_repo', dogfood_file_exists: 'dogfood.error.file_exists', dogfood_write_failed: 'dogfood.error.write_failed',
  dogfood_read_failed: 'dogfood.error.read_failed',
};

const two = (n: number) => String(n).padStart(2, '0');

/** `AgentDock-dogfood-2026-12-24.md`, with the local date. */
export function exportFileName(now: Date, format: DogfoodFormat): string {
  return `AgentDock-dogfood-${now.getFullYear()}-${two(now.getMonth() + 1)}-${two(now.getDate())}.${format === 'csv' ? 'csv' : 'md'}`;
}

function defaultPath(folder: string, now: Date, format: DogfoodFormat): string {
  if (folder === '') return '';
  const separator = folder.includes('\\') ? '\\' : '/';
  return folder.replace(/[\\/]+$/, '') + separator + exportFileName(now, format);
}

const DASH = '–';
/** `1:30:00`, as in the exported file. */
function duration(ms: number | undefined): string {
  if (ms === undefined) return DASH;
  const s = Math.floor(ms / 1000);
  return `${Math.floor(s / 3600)}:${two(Math.floor(s / 60) % 60)}:${two(s % 60)}`;
}
const percent = (rate: number | undefined) => (rate === undefined ? DASH : `${Math.round(rate * 100)}%`);

type Load = { kind: 'loading' } | { kind: 'error'; key: MessageKey } | { kind: 'ready'; summary: RunSummary };
type Export = { kind: 'idle' } | { kind: 'busy' } | { kind: 'saved'; path: string } | { kind: 'error'; code: DogfoodErrorCode };

/** Settings → Dogfood (P9-2a): the run summary computed from the event log, and its export to a file. */
export function DogfoodPanel(): ReactElement {
  const tr = useT();
  const uid = useId();
  const [load, setLoad] = useState<Load>({ kind: 'loading' });
  const [format, setFormat] = useState<DogfoodFormat>('markdown');
  const [folder, setFolder] = useState('');
  /** Null until the user edits the path; the proposed one follows the format. */
  const [typed, setTyped] = useState<string | null>(null);
  const [now] = useState(() => new Date());
  const [result, setResult] = useState<Export>({ kind: 'idle' });
  // What the refused request asked for: later edits cannot change what the question is about.
  const [confirm, setConfirm] = useState<{ path: string; format: DogfoodFormat } | null>(null);
  const live = useRef(true);
  const sending = useRef(false);
  const root = useRef<HTMLDivElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const wantFocus = useRef(false);

  const reload = useCallback(() => {
    setLoad({ kind: 'loading' });
    dogfoodSummary().then(
      summary => { if (live.current) setLoad({ kind: 'ready', summary }); },
      (err: unknown) => {
        const code = dogfoodErrorCode(err);
        if (live.current) setLoad({ kind: 'error', key: code === 'internal' ? 'dogfood.error.read_failed' : ERROR_TEXT[code] });
      },
    );
  }, []);
  useEffect(() => {
    live.current = true;
    reload();
    void defaultExportFolder().then(dir => { if (live.current) setFolder(dir); });
    return () => { live.current = false; };
  }, [reload]);
  // The Try again button is gone while loading, so its focus is put back when the load ends.
  useEffect(() => {
    if (!wantFocus.current || load.kind === 'loading') return;
    wantFocus.current = false;
    if (document.activeElement === null || document.activeElement === document.body) root.current?.focus();
  }, [load]);

  const path = typed ?? defaultPath(folder, now, format);

  async function send(target: string, as: DogfoodFormat, confirmed: boolean) {
    if (sending.current) return;
    sending.current = true;
    setResult({ kind: 'busy' });
    let next: Export;
    let ask = false;
    try {
      await dogfoodExport(as, target, confirmed);
      next = { kind: 'saved', path: target };
    } catch (err) {
      const code = dogfoodErrorCode(err);
      ask = code === 'dogfood_inside_repo' && !confirmed;
      next = ask ? { kind: 'idle' } : { kind: 'error', code };
    }
    sending.current = false;
    if (!live.current) return;
    setResult(next);
    setConfirm(ask ? { path: target, format: as } : null);
    if (next.kind === 'error' && next.code === 'dogfood_bad_path') input.current?.focus();
  }

  function submit() {
    const target = path.trim();
    if (target !== '') { void send(target, format, false); return; }
    setResult({ kind: 'error', code: 'dogfood_bad_path' });
    input.current?.focus();
  }

  const busy = result.kind === 'busy';
  const errorId = `${uid}-error`;
  const badPath = result.kind === 'error' && result.code === 'dogfood_bad_path';

  function summaryView(s: RunSummary): ReactElement {
    const rows: [MessageKey, string][] = [
      ['dogfood.tasks', String(s.tasks)], ['dogfood.completed', String(s.completed)], ['dogfood.failed', String(s.failed)],
      ['dogfood.cancelled', String(s.cancelled)], ['dogfood.failureRate', percent(s.failure_rate)],
      ['dogfood.median', duration(s.median_wall_clock_ms)], ['dogfood.p90', duration(s.p90_wall_clock_ms)],
      ['dogfood.interventions', String(Math.round(s.mean_interventions * 10) / 10)],
      ['dogfood.recovery', percent(s.recovery_success_rate)], ['dogfood.concurrent', String(s.concurrent_peak)],
    ];
    return <>
      <dl className="dogfood-summary">
        {rows.map(([key, value]) => <div key={key}><dt>{tr(key)}</dt><dd>{value}</dd></div>)}
      </dl>
      <h4>{tr('dogfood.gate.title')}</h4>
      <ul data-gate8>
        {GATE8_ITEMS.map(item => <li key={item}>{tr(s.gate8[item] ? 'dogfood.gate.met' : 'dogfood.gate.notYet', { item: tr(GATE_LABEL[item]) })}</li>)}
      </ul>
    </>;
  }

  return <div data-dogfood-panel className="update-settings" role="region" aria-labelledby="settings-section-title" tabIndex={-1} ref={root}>
    <p className="muted">{tr('dogfood.intro')}</p>
    {load.kind === 'loading' && <p role="status">{tr('dogfood.loading')}</p>}
    {load.kind === 'error' && <div className="update-settings-row">
      <p role="alert" className="update-error">{tr(load.key)}</p>
      <button type="button" onClick={() => { wantFocus.current = true; reload(); }}>{tr('dogfood.retry')}</button>
    </div>}
    {load.kind === 'ready' && summaryView(load.summary)}
    <h4>{tr('dogfood.export.title')}</h4>
    <p className="muted">{tr('dogfood.export.help')}</p>
    <label className="update-settings-row">
      <span>{tr('dogfood.export.format')}</span>
      <select value={format} onChange={event => setFormat(DOGFOOD_FORMATS.find(f => f === event.currentTarget.value) ?? 'markdown')}>
        {DOGFOOD_FORMATS.map(f => <option key={f} value={f}>{tr(FORMAT_LABEL[f])}</option>)}
      </select>
    </label>
    <label className="dogfood-path">
      <span>{tr('dogfood.export.path')}</span>
      <input ref={input} type="text" spellCheck={false} autoComplete="off" value={path} aria-invalid={badPath || undefined} aria-describedby={badPath ? errorId : undefined} onChange={event => setTyped(event.currentTarget.value)}/>
    </label>
    <div className="update-settings-row">
      {/* aria-disabled, not disabled: the button keeps focus while the file is written. */}
      <button type="button" className="secondary-button small" aria-disabled={busy || undefined} onClick={submit}>{tr(busy ? 'dogfood.export.busy' : 'dogfood.export.action')}</button>
      {result.kind === 'saved' && <span role="status" className="dogfood-saved">{tr('dogfood.export.saved', { path: result.path })}</span>}
    </div>
    {result.kind === 'error' && <p role="alert" id={errorId} className="update-error">{tr(ERROR_TEXT[result.code])}</p>}
    {confirm !== null && <InsideRepoDialog path={confirm.path} busy={busy} onClose={() => setConfirm(null)} onConfirm={() => { void send(confirm.path, confirm.format, true); }}/>}
  </div>;
}

function InsideRepoDialog({ path, busy, onClose, onConfirm }: { path: string; busy: boolean; onClose: () => void; onConfirm: () => void }): ReactElement {
  const tr = useT();
  const titleId = useId();
  const cancel = useRef<HTMLButtonElement>(null);
  useEffect(() => cancel.current?.focus(), []);
  return <ModalDialog titleId={titleId} marker="data-dogfood-confirm" canClose={!busy} onClose={onClose}>
    <div className="dialog-body">
      <h3 id={titleId}>{tr('dogfood.confirm.title')}</h3>
      <p>{tr('dogfood.confirm.body')}</p>
      <p><code>{path}</code></p>
      <div className="update-settings-row dialog-actions">
        <button type="button" className="secondary-button small" ref={cancel} aria-disabled={busy || undefined} onClick={() => { if (!busy) onClose(); }}>{tr('dogfood.confirm.cancel')}</button>
        <button type="button" className="secondary-button small" aria-disabled={busy || undefined} onClick={onConfirm}>{tr('dogfood.confirm.save')}</button>
      </div>
    </div>
  </ModalDialog>;
}
