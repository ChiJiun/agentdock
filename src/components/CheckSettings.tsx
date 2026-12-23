import { useCallback, useEffect, useRef, useState, type ReactElement } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { isTauri } from '../ipc/commands';
import { ipcErrorCode } from '../ipc/trust';
import { projectsList, type ProjectView } from '../ipc/projects';
import {
  CHECK_EDIT_ERROR_CODES, CHECK_PLATFORMS, checksLoad, checksSave, checkTemplates,
  type CheckDef, type CheckPlatform, type CheckTemplate, type TemplateId,
} from '../ipc/checkSettings';
import { ModalDialog } from './ModalDialog';

/** `saving`: the screen must not be left. `dirty`: leaving it loses edits. */
export type CheckSettingsState = 'clean' | 'dirty' | 'saving';

type Failure = { code?: string; message: string; checkName?: string };

const ERROR_CODES: readonly string[] = [
  ...CHECK_EDIT_ERROR_CODES, 'unknown_project', 'store_failed', 'starting', 'startup_failed', 'internal',
];

/** A save that failed with one of these cannot succeed until the file is read again. */
const BLOCKING: readonly (string | undefined)[] = ['checks_changed_on_disk', 'checks_unknown_fields', 'checks_unreadable'];

/**
 * The `reason` strings of `checks/config.rs` and `edit.rs` that the fields on this screen can cause.
 * Display only: a reason that is not listed is shown as Rust wrote it.
 */
const REASONS: Record<string, MessageKey> = {
  'name must be 1..=256 characters': 'checkSettings.reason.name',
  'name must not contain control characters': 'checkSettings.reason.nameControl',
  'duplicate check name': 'checkSettings.reason.duplicate',
  'program must be an absolute path': 'checkSettings.reason.absolute',
  'program must not be a .cmd, .bat or .ps1 shim': 'checkSettings.reason.shim',
  'at most 64 args': 'checkSettings.reason.argCount',
  'each arg must be at most 4096 characters without NUL': 'checkSettings.reason.argLength',
  'timeout_secs must be 1..=3600': 'checkSettings.reason.timeout',
  'at most 16 checks per project': 'checkSettings.reason.tooMany',
};

const PLATFORM_NAMES: Record<CheckPlatform, string> = { linux: 'Linux', windows: 'Windows', macos: 'macOS' };

const TEMPLATE_LABELS: Record<TemplateId, MessageKey> = {
  rust_cargo_test: 'checkSettings.template.rust_cargo_test',
  node_npm_test: 'checkSettings.template.node_npm_test',
  python_pytest: 'checkSettings.template.python_pytest',
  custom: 'checkSettings.template.custom',
};

const NOT_FOUND: Partial<Record<TemplateId, MessageKey>> = {
  rust_cargo_test: 'checkSettings.notFound.rust_cargo_test',
  node_npm_test: 'checkSettings.notFound.node_npm_test',
  python_pytest: 'checkSettings.notFound.python_pytest',
};

/** One argument is one field: nothing is split or joined. `multiline` keeps a line break an input would drop. */
type Arg = { key: number; value: string; multiline: boolean };
type Row = {
  key: number; base: CheckDef; name: string; program: string; args: Arg[];
  timeout: string; platforms: CheckPlatform[]; notFound?: TemplateId; added?: boolean;
};

let lastKey = 0;
const toArg = (value: string): Arg => ({ key: ++lastKey, value, multiline: /[\r\n]/u.test(value) });
const toRow = (def: CheckDef): Row => ({
  key: ++lastKey, base: def, name: def.name, program: def.program, args: def.args.map(toArg),
  timeout: def.timeout_secs === undefined ? '' : String(def.timeout_secs), platforms: def.platforms ?? [],
});

/** Only text that is not a whole number is refused here (it cannot be sent); the range is Rust's rule. */
const badTimeout = (text: string) => text !== '' && !/^\d{1,15}$/u.test(text);

/** The edited fields over the loaded definition, so `cwd` and `extra_env` are sent back as they were. */
function toDef(row: Row): CheckDef {
  const { timeout_secs: _timeout, platforms: _platforms, ...rest } = row.base;
  return {
    ...rest, name: row.name, program: row.program, args: row.args.map(a => a.value),
    ...(row.timeout === '' ? {} : { timeout_secs: Number(row.timeout) }),
    ...(row.platforms.length === 0 ? {} : { platforms: row.platforms }),
  };
}

const signature = (rows: Row[]) => JSON.stringify(rows.map(r =>
  [r.name, r.program, r.args.map(a => a.value), r.timeout, [...r.platforms].sort(), r.base.cwd, r.base.extra_env]));

function toFailure(err: unknown): Failure {
  const message = typeof (err as { message?: unknown } | null)?.message === 'string'
    ? (err as { message: string }).message : String(err);
  return { code: ipcErrorCode(err), message };
}

function useFailureText() {
  const tr = useT();
  return ({ code, message, checkName }: Failure) => {
    if (code === 'checks_invalid') {
      const match = /^invalid check (\d+): (.*)$/u.exec(message);
      if (match) {
        const reason = match[2]!;
        return tr('checkSettings.error.checks_invalid', {
          message: `#${Number(match[1]) + 1}${checkName === undefined ? '' : ` ${checkName}`}: ${Object.hasOwn(REASONS, reason) ? tr(REASONS[reason]!) : reason}`,
        });
      }
    }
    const key = code !== undefined && ERROR_CODES.includes(code) ? code : 'unknown';
    return tr(`checkSettings.error.${key}` as MessageKey, { message });
  };
}

/** Asks before edits are thrown away; focus starts on the button that keeps them. */
export function DiscardChecksDialog({ onDiscard, onStay }: { onDiscard: () => void; onStay: () => void }): ReactElement {
  const tr = useT();
  const stay = useRef<HTMLButtonElement>(null);
  // ModalDialog focuses itself in an effect that runs after this one.
  useEffect(() => { queueMicrotask(() => stay.current?.focus()); }, []);
  return <ModalDialog titleId="checks-confirm-title" onClose={onStay} outsideInert={false} marker="data-checks-confirm">
    <div className="check-confirm">
      <h3 id="checks-confirm-title">{tr('checkSettings.confirm.title')}</h3>
      <p>{tr('checkSettings.confirm.body')}</p>
      <div className="adapter-actions">
        <button type="button" ref={stay} onClick={onStay}>{tr('checkSettings.confirm.stay')}</button>
        <button type="button" onClick={onDiscard}>{tr('checkSettings.confirm.discard')}</button>
      </div>
    </div>
  </ModalDialog>;
}

/**
 * Settings → Checks (P6-4): one project's entries of `checks.json`. The programs named here are run
 * by AgentDock; validation, the digest lock and the write are Rust's.
 * `initialProjectId` preselects the picker; without it the first live project is shown.
 */
export function CheckSettings({ initialProjectId, onStateChange }: { initialProjectId?: string; onStateChange?: (state: CheckSettingsState) => void }): ReactElement {
  const tr = useT();
  const failureText = useFailureText();
  const desktop = isTauri();
  const [projects, setProjects] = useState<ProjectView[]>();
  const [projectsFailure, setProjectsFailure] = useState<Failure>();
  const [templates, setTemplates] = useState<CheckTemplate[]>();
  const [templatesFailure, setTemplatesFailure] = useState<Failure>();
  const [chosen, setChosen] = useState(initialProjectId);
  const [state, setState] = useState<CheckSettingsState>('clean');
  const [switchTo, setSwitchTo] = useState<string>();

  const loadProjects = useCallback(() => {
    setProjectsFailure(undefined);
    projectsList().then(setProjects, (err: unknown) => setProjectsFailure(toFailure(err)));
  }, []);
  const loadTemplates = useCallback(() => {
    setTemplatesFailure(undefined);
    checkTemplates().then(setTemplates, (err: unknown) => setTemplatesFailure(toFailure(err)));
  }, []);
  useEffect(() => {
    if (!desktop) return;
    loadProjects();
    loadTemplates();
  }, [desktop, loadProjects, loadTemplates]);
  useEffect(() => { onStateChange?.(state); }, [state, onStateChange]);
  useEffect(() => () => onStateChange?.('clean'), [onStateChange]);

  if (!desktop) return <section data-check-settings><p>{tr('checkSettings.desktopOnly')}</p></section>;

  const selected = projects?.find(p => p.project_id === chosen) ?? projects?.[0];
  return <section className="check-settings" data-check-settings>
    <p className="adapter-help">{tr('checkSettings.runsDirectly')}</p>
    <p className="adapter-help">{tr('checkSettings.noShims')}</p>
    {projectsFailure && <Retry text={failureText(projectsFailure)} onRetry={loadProjects}/>}
    {!projects && !projectsFailure && <p>{tr('checkSettings.loading')}</p>}
    {projects && !selected && <p>{tr('checkSettings.noProject')}</p>}
    {templatesFailure && <Retry text={failureText(templatesFailure)} onRetry={loadTemplates}/>}
    {selected && <>
      <label className="adapter-field">{tr('checkSettings.project')}
        <select data-checks-project value={selected.project_id} disabled={state === 'saving'}
          onChange={e => { if (state === 'dirty') setSwitchTo(e.target.value); else setChosen(e.target.value); }}>
          {projects!.map(p => <option key={p.project_id} value={p.project_id}>{p.name} ({p.local_path})</option>)}
        </select>
      </label>
      {/* Keyed: a reply for the project shown before lands in an unmounted editor. */}
      <ProjectChecks key={selected.project_id} projectId={selected.project_id} templates={templates ?? []}
        onStateChange={setState} onReloadProjects={loadProjects}/>
    </>}
    {switchTo !== undefined && <DiscardChecksDialog onStay={() => setSwitchTo(undefined)}
      onDiscard={() => { setChosen(switchTo); setSwitchTo(undefined); }}/>}
  </section>;
}

function Retry({ text, onRetry }: { text: string; onRetry: () => void }) {
  const tr = useT();
  return <div>
    <p className="adapter-error" role="alert">{text}</p>
    <div className="adapter-actions"><button type="button" data-retry onClick={onRetry}>{tr('checkSettings.retry')}</button></div>
  </div>;
}

function ProjectChecks({ projectId, templates, onStateChange, onReloadProjects }: {
  projectId: string; templates: CheckTemplate[]; onStateChange: (state: CheckSettingsState) => void; onReloadProjects: () => void;
}) {
  const tr = useT();
  const failureText = useFailureText();
  const [doc, setDoc] = useState<{ digest: string; baseline: string }>();
  const [rows, setRows] = useState<Row[]>([]);
  const [loadFailure, setLoadFailure] = useState<Failure>();
  const [saveFailure, setSaveFailure] = useState<Failure>();
  const [saving, setSaving] = useState(false);
  const [saved, setSaved] = useState(false);
  const [confirm, setConfirm] = useState<() => void>();
  const latest = useRef(0);
  const alert = useRef<HTMLParagraphElement>(null);
  const note = useRef<HTMLParagraphElement>(null);
  const list = useRef<HTMLDivElement>(null);

  const load = useCallback(() => {
    const id = ++latest.current;
    setDoc(undefined);
    setRows([]);
    setLoadFailure(undefined);
    setSaveFailure(undefined);
    setSaved(false);
    checksLoad(projectId).then(view => {
      if (id !== latest.current) return;
      const next = view.checks.map(toRow);
      setRows(next);
      setDoc({ digest: view.digest, baseline: signature(next) });
    }, (err: unknown) => { if (id === latest.current) setLoadFailure(toFailure(err)); });
  }, [projectId]);
  useEffect(load, [load]);

  const dirty = doc !== undefined && signature(rows) !== doc.baseline;
  const state: CheckSettingsState = saving ? 'saving' : dirty ? 'dirty' : 'clean';
  useEffect(() => { onStateChange(state); }, [state, onStateChange]);
  useEffect(() => () => onStateChange('clean'), [onStateChange]);
  useEffect(() => { if (saveFailure) alert.current?.focus(); }, [saveFailure]);
  useEffect(() => { if (saved) note.current?.focus(); }, [saved]);

  const unlessDirty = (action: () => void) => { if (dirty) setConfirm(() => action); else action(); };
  const invalidTimeout = rows.some(r => badTimeout(r.timeout));
  const canSave = dirty && !saving && !invalidTimeout && !BLOCKING.includes(saveFailure?.code);

  async function save() {
    if (!doc || !canSave) return;
    const sent = rows;
    setSaving(true);
    setSaved(false);
    setSaveFailure(undefined);
    try {
      const { digest } = await checksSave(projectId, sent.map(toDef), doc.digest);
      setDoc({ digest, baseline: signature(sent) });
      setSaved(true);
    } catch (err) {
      const failure = toFailure(err);
      const index = /^invalid check (\d+):/u.exec(failure.message)?.[1];
      setSaveFailure({ ...failure, checkName: index === undefined ? undefined : sent[Number(index)]?.name });
    } finally {
      setSaving(false);
    }
  }

  const edit = (key: number, change: Partial<Row>) => setRows(old => old.map(r => (r.key === key ? { ...r, ...change } : r)));

  const failure = loadFailure ?? saveFailure;
  return <div ref={list} tabIndex={-1} className="check-editor">
    {failure && <p className="adapter-error" role="alert" tabIndex={-1} ref={alert}>{failureText(failure)}</p>}
    {failure && <div className="adapter-actions">
      {failure.code === 'unknown_project'
        ? <button type="button" onClick={() => unlessDirty(() => { onReloadProjects(); load(); })}>{tr('checkSettings.reloadProjects')}</button>
        : <button type="button" onClick={() => unlessDirty(load)}>{tr('checkSettings.reload')}</button>}
    </div>}
    {!doc && !loadFailure && <p>{tr('checkSettings.loading')}</p>}
    {doc && <>
      <fieldset className="check-rows" disabled={saving}>
        {rows.length === 0 && <p>{tr('checkSettings.none')}</p>}
        {rows.length > 0 && <ul className="adapter-list">
          {rows.map(row => <CheckRow key={row.key} row={row} onChange={change => edit(row.key, change)}
            onRemove={() => { setRows(old => old.filter(r => r.key !== row.key)); list.current?.focus(); }}/>)}
        </ul>}
        {templates.length > 0 && <div className="adapter-actions" role="group" aria-label={tr('checkSettings.addFromTemplate')}>
          <span>{tr('checkSettings.addFromTemplate')}</span>
          {templates.map(t => <button key={t.id} type="button" data-template={t.id}
            onClick={() => setRows(old => [...old, { ...toRow(t.def), added: true, notFound: t.program_found ? undefined : t.id }])}>
            {tr(TEMPLATE_LABELS[t.id])}
          </button>)}
        </div>}
      </fieldset>
      {saved && !dirty && <p className="adapter-saved" role="status" tabIndex={-1} ref={note}>{tr('checkSettings.saved')}</p>}
      {dirty && <p className="adapter-help" role="status">{tr('checkSettings.unsaved')}</p>}
      <div className="adapter-actions">
        <button type="button" className="primary-button" data-checks-save disabled={!canSave} aria-busy={saving} onClick={() => void save()}>
          {tr(saving ? 'checkSettings.saving' : 'checkSettings.save')}
        </button>
      </div>
    </>}
    {confirm && <DiscardChecksDialog onStay={() => setConfirm(undefined)} onDiscard={() => { setConfirm(undefined); confirm(); }}/>}
  </div>;
}

function CheckRow({ row, onChange, onRemove }: { row: Row; onChange: (change: Partial<Row>) => void; onRemove: () => void }) {
  const tr = useT();
  const addArg = useRef<HTMLButtonElement>(null);
  const notFound = row.notFound !== undefined && row.program === '' ? NOT_FOUND[row.notFound] : undefined;
  const setArg = (key: number, value: string) => onChange({ args: row.args.map(a => (a.key === key ? { ...a, value } : a)) });
  return <li className="adapter-row" data-check-row>
    <label className="adapter-field">{tr('checkSettings.name')}
      <input data-field="name" value={row.name} autoFocus={row.added} spellCheck={false} onChange={e => onChange({ name: e.target.value })}/>
    </label>
    <label className="adapter-field">{tr('checkSettings.program')}
      <input data-field="program" value={row.program} spellCheck={false} onChange={e => onChange({ program: e.target.value })}/>
    </label>
    {notFound && <p className="adapter-error" data-not-found>{tr(notFound)}</p>}
    <fieldset className="check-args">
      <legend>{tr('checkSettings.args')}</legend>
      {row.args.map((arg, i) => <div key={arg.key} className="adapter-field check-arg">
        {arg.multiline
          ? <textarea data-field="arg" aria-label={tr('checkSettings.arg', { n: i + 1 })} value={arg.value} spellCheck={false} onChange={e => setArg(arg.key, e.target.value)}/>
          : <input data-field="arg" aria-label={tr('checkSettings.arg', { n: i + 1 })} value={arg.value} spellCheck={false} onChange={e => setArg(arg.key, e.target.value)}/>}
        <button type="button" aria-label={tr('checkSettings.removeArg', { n: i + 1 })}
          onClick={() => { onChange({ args: row.args.filter(a => a.key !== arg.key) }); addArg.current?.focus(); }}>×</button>
      </div>)}
      <div className="adapter-actions">
        <button type="button" ref={addArg} data-add-arg onClick={() => onChange({ args: [...row.args, toArg('')] })}>{tr('checkSettings.addArg')}</button>
      </div>
    </fieldset>
    <label className="adapter-field">{tr('checkSettings.timeout')}
      <input data-field="timeout" inputMode="numeric" value={row.timeout} placeholder="900" aria-invalid={badTimeout(row.timeout)} onChange={e => onChange({ timeout: e.target.value })}/>
    </label>
    {badTimeout(row.timeout) && <p className="adapter-error">{tr('checkSettings.badTimeout')}</p>}
    <fieldset className="adapter-modes">
      <legend>{tr('checkSettings.platforms')}</legend>
      {CHECK_PLATFORMS.map(p => <label key={p}>
        <input type="checkbox" checked={row.platforms.includes(p)}
          onChange={e => onChange({ platforms: e.target.checked ? [...row.platforms, p] : row.platforms.filter(x => x !== p) })}/>
        {PLATFORM_NAMES[p]}
      </label>)}
    </fieldset>
    {row.base.cwd !== undefined && <p className="adapter-help">{tr('checkSettings.cwd', { value: row.base.cwd })}</p>}
    {row.base.extra_env !== undefined && row.base.extra_env.length > 0
      && <p className="adapter-help">{tr('checkSettings.env', { list: row.base.extra_env.map(([name]) => name).join(', ') })}</p>}
    <div className="adapter-actions"><button type="button" data-remove onClick={onRemove}>{tr('checkSettings.remove')}</button></div>
  </li>;
}
