import { useId, useRef, type FormEvent, type ReactElement, type RefObject } from 'react';
import { useT } from '../i18n/context';
import { singleLine, visibleCommand } from '../ipc/approvals';
import { publishFailureOf, taskCreatePr, taskPrPreview, type PrPreview, type PrText } from '../ipc/publish';
import type { PrForm, PrOutcome, PrWork } from './prWorks';
import { refocus } from './TaskActions';

/** `MAX_TITLE_CHARS` and `MAX_BODY_CHARS` of the backend, counted in characters as it does. */
const TITLE_MAX = 256;
const BODY_MAX = 65_536;
const count = (text: string) => [...text].length;
const badTitle = (title: string) => title.trim() === '' || count(title) > TITLE_MAX || /[\r\n]/.test(title);
const badBody = (body: string) => count(body) > BODY_MAX;

const ISOLATED = { direction: 'ltr', unicodeBidi: 'isolate' } as const;
const line = (text: string) => singleLine(text, false);

function textOf({ title, body, base, draft }: PrForm): PrText {
  const branch = base.trim();
  return branch === '' ? { title, body, draft } : { title, body, base: branch, draft };
}

/** The complete text the backend would send, never the form: the approval card shows neither the body nor the end of a long title. */
export function PrPreviewText({ shown, region }: { shown: PrPreview; region: RefObject<HTMLDivElement | null> }): ReactElement {
  const tr = useT();
  const headingId = useId();
  const bodyId = useId();
  const repository = line(shown.repository);
  const head = line(shown.head);
  const base = line(shown.base);
  const title = line(shown.title);
  const body = visibleCommand(shown.body, false);
  return <div role="group" tabIndex={-1} ref={region} aria-labelledby={headingId} className="pr-preview">
    <p id={headingId}><strong>{tr('pr.preview.heading')}</strong></p>
    <p>{tr('pr.preview.help')}</p>
    {[repository, head, base, title, body].some(part => part.hidden) && <p className="pr-preview-hidden">{tr('pr.preview.hidden')}</p>}
    <dl>
      <dt>{tr('pr.preview.repository')}</dt><dd><code style={ISOLATED}>{repository.text}</code></dd>
      <dt>{tr('pr.preview.branches')}</dt><dd><code style={ISOLATED}>{head.text}</code> → <code style={ISOLATED}>{base.text}</code></dd>
      <dt>{tr('pr.form.title')}</dt><dd className="pr-preview-title" style={ISOLATED}>{title.text}</dd>
    </dl>
    <p>{tr(shown.draft ? 'pr.preview.draft' : 'pr.preview.ready')}</p>
    <p id={bodyId}>{tr('pr.form.body')}</p>
    {body.text === '' ? <p>{tr('pr.preview.noBody')}</p>
      : <pre tabIndex={0} role="group" aria-labelledby={bodyId} style={ISOLATED}>{body.text}</pre>}
  </div>;
}

/**
 * Title, text and target of the pull request, then the preview, then "Create pull request": only a request whose preview is
 * on screen can be sent. Form and preview are kept in `work`, so they are still there after switching tasks.
 */
export function PrCreateForm({ taskId, defaultTitle, work, disabled, region, onEdit, onStart }: {
  taskId: string;
  defaultTitle: string;
  work: PrWork;
  /** Keeps the commands off; the form can still be edited unless a command runs. */
  disabled: boolean;
  region: RefObject<HTMLDivElement | null>;
  /** `work` was changed here. */
  onEdit: () => void;
  onStart: (button: HTMLElement, kind: 'preview' | 'create', action: () => Promise<PrOutcome | undefined>) => void;
}): ReactElement {
  const tr = useT();
  const uid = useId();
  const titleEl = useRef<HTMLInputElement>(null);
  const baseEl = useRef<HTMLInputElement>(null);
  const previewBtn = useRef<HTMLButtonElement>(null);
  const form = work.form ?? { title: defaultTitle, body: '', base: '', draft: false };
  const { preview } = work;
  const busy = work.sending !== undefined;
  const edit = (change: Partial<PrForm>) => {
    work.form = { ...form, ...change };
    onEdit();
  };
  const back = (button: HTMLElement, change: Partial<PrForm>, target: RefObject<HTMLInputElement | null>) => {
    work.preview = undefined;
    work.outcome = undefined;
    edit(change);
    refocus(button, () => target.current);
  };

  const invalid = badTitle(form.title) || badBody(form.body);
  const look = (e: FormEvent) => {
    e.preventDefault();
    if (disabled || invalid) return;
    const text = textOf(form);
    onStart(previewBtn.current!, 'preview', async () => {
      work.preview = { text, shown: await taskPrPreview(taskId, text) };
      return undefined;
    });
  };
  const create = (button: HTMLElement, { text, shown }: NonNullable<PrWork['preview']>) => onStart(button, 'create', async () => {
    try {
      const made = await taskCreatePr(taskId, text, shown);
      work.form = undefined;
      work.preview = undefined;
      return { kind: 'created', reused: made.reused_existing, state: made.state };
    } catch (err) {
      if (publishFailureOf(err)?.code === 'pr_preview_changed') {
        // Never sent by itself: the user reads the new preview and presses again.
        work.preview = undefined;
        await taskPrPreview(taskId, text).then(again => { work.preview = { text, shown: again }; }, () => undefined);
      }
      throw err;
    }
  });

  const failure = work.outcome?.kind === 'failed' ? publishFailureOf(work.outcome.err) : undefined;
  const locked = failure?.code === 'pr_base_locked' ? failure.base : undefined;
  const useLocked = locked !== undefined && <button type="button" className="secondary-button" disabled={busy}
    onClick={e => back(e.currentTarget, { base: locked }, baseEl)}>{tr('pr.useBase', { base: line(locked).text })}</button>;

  if (preview !== undefined) return <>
    <PrPreviewText shown={preview.shown} region={region}/>
    <div className="composer-buttons">
      <button type="button" className="primary-button" disabled={disabled} onKeyDown={e => { if (e.repeat) e.preventDefault(); }} onClick={e => create(e.currentTarget, preview)}>{tr('pr.create')}</button>
      <button type="button" className="secondary-button" disabled={busy} onClick={e => back(e.currentTarget, {}, titleEl)}>{tr('pr.preview.back')}</button>
      {useLocked}
    </div>
  </>;
  return <form className="pr-form" aria-label={tr('pr.step.create')} onSubmit={look}>
    <p id={`${uid}-help`}>{tr('pr.form.help')}</p>
    <div className="adapter-field">
      <label htmlFor={`${uid}-title`}>{tr('pr.form.title')}</label>
      <input id={`${uid}-title`} ref={titleEl} type="text" aria-required="true" aria-invalid={badTitle(form.title)} aria-describedby={`${uid}-limit`}
        value={form.title} readOnly={busy} onChange={e => edit({ title: e.target.value })}/>
    </div>
    <div className="adapter-field">
      <label htmlFor={`${uid}-body`}>{tr('pr.form.body')}</label>
      <textarea id={`${uid}-body`} rows={6} aria-invalid={badBody(form.body)} aria-describedby={`${uid}-limit`}
        value={form.body} readOnly={busy} onChange={e => edit({ body: e.target.value })}/>
    </div>
    <div className="adapter-field">
      <label htmlFor={`${uid}-base`}>{tr('pr.form.base')}</label>
      <input id={`${uid}-base`} ref={baseEl} type="text" spellCheck={false} value={form.base} readOnly={busy} onChange={e => edit({ base: e.target.value })}/>
    </div>
    <label><input type="checkbox" checked={form.draft} disabled={busy} onChange={e => edit({ draft: e.target.checked })}/> {tr('pr.form.draft')}</label>
    <small id={`${uid}-limit`} role="status">{invalid && tr('pr.form.invalid')}</small>
    <div className="composer-buttons">
      <button type="submit" ref={previewBtn} className="primary-button" aria-describedby={`${uid}-help`} disabled={disabled || invalid}>{tr('pr.preview')}</button>
      {useLocked}
    </div>
  </form>;
}
