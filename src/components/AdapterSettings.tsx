import { useCallback, useEffect, useId, useRef, useState, type FormEvent, type ReactElement } from 'react';
import { CircleAlert, CircleCheck, LoaderCircle, ShieldOff } from 'lucide-react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { isTauri } from '../ipc/commands';
import { ipcErrorCode } from '../ipc/trust';
import {
  ANTIGRAVITY_TERMS_VERSION, adapterLaunchPreview, adaptersDiscover, adaptersList, adaptersSave, adapterTest, forgetAdapterReports, lastAdapterReports,
  type AdapterConfig, type AdapterFile, type AdapterList, type AdapterReportView, type Candidate, type Launch, type LaunchPreview,
  type ReportErrorCode,
} from '../ipc/adapters';

/**
 * IPC-only: the `adapter_*` codes of `adapter_error` and the codes of `AdapterTestError` in
 * src-tauri/src/commands; the fixtures' `error_codes` list the same set (a test compares them).
 */
export const ADAPTER_ERRORS: Record<string, MessageKey> = {
  adapter_bad_id: 'adapters.error.adapter_bad_id',
  adapter_duplicate_id: 'adapters.error.adapter_duplicate_id',
  adapter_too_many: 'adapters.error.adapter_too_many',
  adapter_bad_version: 'adapters.error.adapter_bad_version',
  adapter_bad_path: 'adapters.error.adapter_bad_path',
  adapter_shim: 'adapters.error.adapter_shim',
  adapter_bad_script: 'adapters.error.adapter_bad_script',
  adapter_bad_arg: 'adapters.error.adapter_bad_arg',
  adapter_forbidden_env: 'adapters.error.adapter_forbidden_env',
  adapter_forbidden_mode: 'adapters.error.adapter_forbidden_mode',
  adapter_requires_builtin: 'adapters.error.adapter_requires_builtin',
  adapter_forbidden_arg: 'adapters.error.adapter_forbidden_arg',
  adapter_first_arg_fixed: 'adapters.error.adapter_first_arg_fixed',
  adapter_mode_fixed: 'adapters.error.adapter_mode_fixed',
  adapter_io: 'adapters.error.adapter_io',
  starting: 'adapters.error.starting',
  startup_failed: 'adapters.error.startup_failed',
  internal: 'adapters.error.internal',
  app_data_unavailable: 'adapters.error.app_data_unavailable',
  adapter_not_found: 'adapters.error.adapter_not_found',
  test_running: 'adapters.error.test_running',
  scratch_unavailable: 'adapters.error.scratch_unavailable',
  launch_preview_changed: 'adapters.error.launch_preview_changed',
};

export const REPORT_ERRORS: Record<ReportErrorCode, MessageKey> = {
  spawn_failed: 'adapters.failure.spawn_failed',
  init_timeout: 'adapters.failure.init_timeout',
  protocol_error: 'adapters.failure.protocol_error',
  auth_required: 'adapters.failure.auth_required',
  exited: 'adapters.failure.exited',
  session_failed: 'adapters.failure.session_failed',
  agent_version_unsupported: 'adapters.failure.agent_version_unsupported',
  agent_requires_builtin_entry: 'adapters.failure.agent_requires_builtin_entry',
};

/** The failures whose report would carry stderr (`ProbeFailure::shows_stderr`): only picks the "printed nothing" text. */
const SHOWS_STDERR: readonly ReportErrorCode[] = ['spawn_failed', 'exited', 'init_timeout', 'protocol_error'];

/** UI-only: the `cwd_rule` values of `LaunchPreview`; an unknown rule is shown verbatim. */
const CWD_RULES: Record<string, MessageKey> = { 'task worktree': 'adapters.cwd.taskWorktree' };

/** Radio value of "Do not set a mode": a mode id is never empty (P3-10 validation). */
const NO_MODE = '';

type Failure = { code?: string; message: string };
type Pending = { file: AdapterFile; previews: { config: AdapterConfig; preview: LaunchPreview; dropped: string[] }[]; removed: string[]; stale: string[]; anchor?: string };

function toFailure(err: unknown): Failure {
  const message = typeof err === 'object' && err !== null && typeof (err as { message?: unknown }).message === 'string'
    ? (err as { message: string }).message : String(err);
  return { code: ipcErrorCode(err), message };
}

function useFailureText() {
  const tr = useT();
  return (f: Failure, id = '') => {
    const key = f.code !== undefined && Object.hasOwn(ADAPTER_ERRORS, f.code) ? ADAPTER_ERRORS[f.code] : undefined;
    return key ? tr(key, { id }) : tr('adapters.error.unknown', { message: f.message });
  };
}

const sameConfig = (a: AdapterConfig, b: AdapterConfig) =>
  JSON.stringify({ ...a, permission_mode: a.permission_mode ?? null }) === JSON.stringify({ ...b, permission_mode: b.permission_mode ?? null });

const sameLaunch = (a: AdapterConfig, b: AdapterConfig) =>
  JSON.stringify([a.launch, a.args, a.auth_env_names, a.extra_env]) === JSON.stringify([b.launch, b.args, b.auth_env_names, b.extra_env]);

/** What saving `next` over `current` writes: the new or edited configs and the ids it drops. */
export function planSave(current: AdapterFile, next: AdapterFile): { changed: AdapterConfig[]; removed: string[] } {
  return {
    changed: next.adapters.filter(c => !current.adapters.some(o => sameConfig(o, c))),
    removed: current.adapters.filter(o => !next.adapters.some(c => c.id === o.id)).map(o => o.id),
  };
}

/** Like `AdapterConfig::to_command`: the script of `node_script` is the first argument. */
const launchArgs = (c: AdapterConfig) => c.launch.type === 'node_script' ? [c.launch.script, ...c.args] : c.args;

/** The arguments of `before` that `after` no longer passes, in order. */
export function droppedArgs(before: AdapterConfig, after: AdapterConfig): string[] {
  const kept = [...launchArgs(after)];
  return launchArgs(before).filter(arg => {
    const at = kept.indexOf(arg);
    if (at >= 0) kept.splice(at, 1);
    return at < 0;
  });
}

/** Path text for comparing two launches: slashes unified, `\\?\` dropped, case folded for Windows paths. */
export function normalizePath(path: string): string {
  const windows = /^[A-Za-z]:|^\\/u.test(path);
  const plain = path.replace(/^\\\\\?\\/u, '').replace(/\\/gu, '/').replace(/\/+$/u, '');
  return windows ? plain.toLowerCase() : plain;
}

/** What a launch starts: the script for `node_script` (the Node path is not part of the identity), the program otherwise. */
export const launchKey = (launch: Launch) =>
  launch.type === 'executable' ? `exe:${normalizePath(launch.program)}` : `node:${normalizePath(launch.script)}`;

const baseId = (id: string) => id.replace(/-\d+$/u, '');

/**
 * A detected agent is the saved one when it starts the same program or script (P3-6 numbers detected ids
 * by search order, so the same id can name another install after the search order changes).
 */
export const isAdded = (saved: AdapterConfig[], candidate: AdapterConfig) =>
  saved.some(a => launchKey(a.launch) === launchKey(candidate.launch));

/** The candidate keeps its id unless another saved adapter owns it; then the next unused `<id>-N`. */
export function freeId(saved: AdapterConfig[], id: string): string {
  const used = new Set(saved.map(a => a.id));
  if (!used.has(id)) return id;
  const base = baseId(id);
  for (let n = 2; ; n += 1) {
    if (!used.has(`${base}-${n}`)) return `${base}-${n}`;
  }
}

/** Rust's `forbidden_option`: an option whose name (the part before any "=") contains "dangerously". */
const FORBIDDEN_OPTION = /^-[^=]*dangerously/iu;

const isAntigravityId = (id: string) => /^antigravity(-\d+)?$/u.test(id);

/**
 * An Antigravity entry starts agy itself, so a `node_script` entry whose "Node" is agy becomes an executable.
 * Any other Node stays as it is: `node acp` would run a file named `acp` in the worktree.
 */
const directLaunch = (launch: Launch): Launch =>
  launch.type === 'node_script' && /(^|[\\/])(agy|antigravity)(\.exe)?$/iu.test(launch.node) ? { type: 'executable', program: launch.node } : launch;

/**
 * The entry changed so that `AdapterConfig::check_launch_rules` accepts it (P3-12; Rust checks it again),
 * except a `node_script` one that names no agy to start, or whose script is itself a forbidden option: see `canFix`.
 * It never sets `terms_ack_version`: only the user's own confirmation does.
 */
export function fixEntry(config: AdapterConfig, saved: AdapterConfig[], needsBuiltin: boolean): AdapterConfig {
  const id = needsBuiltin && !isAntigravityId(config.id) ? freeId(saved, 'antigravity') : config.id;
  if (!isAntigravityId(id)) return { ...config, id, args: config.args.filter(arg => !FORBIDDEN_OPTION.test(arg)) };
  return { ...config, id, launch: directLaunch(config.launch), args: ['acp'], permission_mode: 'default' };
}

const canFix = (fixed: AdapterConfig) => isAntigravityId(fixed.id) ? fixed.launch.type === 'executable'
  : !(fixed.launch.type === 'node_script' && FORBIDDEN_OPTION.test(fixed.launch.script));

/**
 * The detected Node script that replaces a saved `.cmd` shim: same package (same id base) installed
 * under the node_modules next to the shim, so a saved adapter never moves to another version.
 */
export function replacementFor(config: AdapterConfig, candidates: Candidate[]): Candidate | undefined {
  if (config.launch.type !== 'executable') return candidates.find(c => launchKey(c.suggested.launch) === launchKey(config.launch));
  const dir = normalizePath(config.launch.program).replace(/\/[^/]*$/u, '');
  return candidates.find(c => c.suggested.launch.type === 'node_script'
    && baseId(c.suggested.id) === baseId(config.id)
    && normalizePath(c.suggested.launch.script).startsWith(`${dir}/node_modules/`));
}

const launchText = (launch: Launch) => launch.type === 'executable' ? launch.program : `${launch.node} ${launch.script}`;

/**
 * Settings → Agents (P3-11): configured adapters with the connection test, the permission mode
 * chosen only among the modes the agent reported, the detected agents and a manual form. Every
 * save first shows what the launch would run and sends that preview's digest (checked in Rust).
 * Agent-provided strings are rendered as text nodes only.
 */
export function AdapterSettings({ onReport }: { onReport?: (report: AdapterReportView) => void }): ReactElement {
  const tr = useT();
  const failureText = useFailureText();
  const desktop = isTauri();
  const [file, setFile] = useState<AdapterList>();
  const [loadFailure, setLoadFailure] = useState<Failure>();
  const [candidates, setCandidates] = useState<Candidate[]>();
  const [discoverFailure, setDiscoverFailure] = useState<Failure>();
  const [reports, setReports] = useState<Record<string, AdapterReportView>>(() => Object.fromEntries(lastAdapterReports()));
  const [testing, setTesting] = useState<Record<string, boolean>>({});
  const [rowFailures, setRowFailures] = useState<Record<string, Failure>>({});
  const [choices, setChoices] = useState<Record<string, string>>({});
  const [pending, setPending] = useState<Pending>();
  const [saving, setSaving] = useState(false);
  const [saveFailure, setSaveFailure] = useState<Failure>();
  const [saved, setSaved] = useState(false);
  const [noChanges, setNoChanges] = useState(false);
  const [proposing, setProposing] = useState(false);
  const [reloading, setReloading] = useState(false);
  const [manualOpen, setManualOpen] = useState(false);
  const previewHeading = useRef<HTMLHeadingElement>(null);
  const returnFocus = useRef<HTMLElement | null>(null);
  const savedNote = useRef<HTMLParagraphElement>(null);
  const saveError = useRef<HTMLParagraphElement>(null);
  const locked = saving || proposing || reloading;

  const load = useCallback(async () => {
    setReloading(true);
    try {
      setFile(await adaptersList());
      setLoadFailure(undefined);
    } catch (err) {
      setLoadFailure(toFailure(err));
    } finally {
      setReloading(false);
    }
  }, []);
  const discover = useCallback(() => {
    setCandidates(undefined);
    setDiscoverFailure(undefined);
    adaptersDiscover().then(setCandidates, (err: unknown) => setDiscoverFailure(toFailure(err)));
  }, []);
  useEffect(() => {
    if (!desktop) return;
    void load();
    discover();
  }, [desktop, load, discover]);
  useEffect(() => {
    if (!pending) return;
    const heading = previewHeading.current;
    heading?.focus();
    const block = heading?.parentElement;
    if (typeof block?.scrollIntoView === 'function') block.scrollIntoView({ block: 'nearest' });
  }, [pending]);
  useEffect(() => { if (saved) savedNote.current?.focus(); }, [saved]);
  useEffect(() => { if (saveFailure) saveError.current?.focus(); }, [saveFailure]);

  if (!desktop) {
    return <section className="adapter-settings" data-adapter-settings><p>{tr('adapters.desktopOnly')}</p></section>;
  }

  async function test(id: string) {
    setTesting(old => ({ ...old, [id]: true }));
    setRowFailures(old => { const { [id]: _, ...rest } = old; return rest; });
    try {
      const report = await adapterTest(id);
      setReports(old => ({ ...old, [id]: report }));
      setChoices(old => { const { [id]: _, ...rest } = old; return rest; });
      onReport?.(report);
    } catch (err) {
      setRowFailures(old => ({ ...old, [id]: toFailure(err) }));
    } finally {
      setTesting(old => ({ ...old, [id]: false }));
    }
  }

  /** Builds the next file from the one on disk now and shows the launch of every new or changed adapter; nothing is written yet. */
  async function propose(build: (current: AdapterFile) => AdapterFile, anchor?: string) {
    if (locked) return;
    returnFocus.current = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    setSaveFailure(undefined);
    setSaved(false);
    setNoChanges(false);
    setProposing(true);
    try {
      const current = await adaptersList();
      setFile(current);
      setLoadFailure(undefined);
      const next = build({ version: current.version, adapters: current.adapters });
      const { changed, removed } = planSave(current, next);
      if (changed.length === 0 && removed.length === 0) {
        setNoChanges(true);
        return;
      }
      // An edit keeps the position of its entry (a fix may change the id); a new entry comes after all others.
      const previews = await Promise.all(changed.map(async config => {
        const before = current.adapters[next.adapters.indexOf(config)];
        return { config, preview: await adapterLaunchPreview(config), dropped: before ? droppedArgs(before, config) : [] };
      }));
      const relaunched = changed.filter(c => current.adapters.some(o => o.id === c.id && !sameLaunch(o, c))).map(c => c.id);
      setPending({ file: next, previews, removed, stale: [...relaunched, ...removed], anchor });
    } catch (err) {
      setSaveFailure(toFailure(err));
    } finally {
      setProposing(false);
    }
  }

  /** A report, mode choice or row error from a launch that is no longer saved describes another program. */
  function forget(ids: string[]) {
    if (ids.length === 0) return;
    const drop = <T,>(old: Record<string, T>) => Object.fromEntries(Object.entries(old).filter(([id]) => !ids.includes(id)));
    setReports(old => drop(old));
    setChoices(old => drop(old));
    setRowFailures(old => drop(old));
    forgetAdapterReports(ids);
  }

  function closePreview() {
    setPending(undefined);
    const target = returnFocus.current;
    if (target?.isConnected) target.focus();
  }

  async function confirm() {
    if (!pending) return;
    setSaving(true);
    try {
      await adaptersSave(pending.file, Object.fromEntries(pending.previews.map(p => [p.config.id, p.preview.digest])));
      forget(pending.stale);
      const written = pending.previews.map(p => p.config.id);
      setRowFailures(old => Object.fromEntries(Object.entries(old).filter(([id]) => !written.includes(id))));
      setSaved(true);
      setManualOpen(false);
    } catch (err) {
      setSaveFailure(toFailure(err));
    } finally {
      setSaving(false);
      setPending(undefined);
      await load();
    }
  }

  const update = (id: string, edit: (config: AdapterConfig) => AdapterConfig) => (current: AdapterFile): AdapterFile =>
    ({ ...current, adapters: current.adapters.map(a => (a.id === id ? edit(a) : a)) });
  const append = (config: AdapterConfig) => (current: AdapterFile): AdapterFile => ({ ...current, adapters: [...current.adapters, config] });

  const anchored = pending?.anchor !== undefined && file?.adapters.some(a => a.id === pending.anchor) === true;
  const previewBlock = pending && <div className="launch-preview" role="group" aria-labelledby="launch-preview-title" data-launch-preview>
    <h5 id="launch-preview-title" tabIndex={-1} ref={previewHeading}>{tr('adapters.preview.title')}</h5>
    {pending.previews.map(({ config, preview, dropped }) => <div key={config.id} className="launch-preview-item">
      <strong>{config.label}</strong>
      <p>{tr('adapters.preview.program')} <code>{preview.program}</code></p>
      <p>{tr('adapters.preview.args')}</p>
      {preview.args.length === 0 ? <p><small>{tr('adapters.preview.none')}</small></p>
        : <ol className="launch-preview-args">{preview.args.map((arg, i) => <li key={i}><code>{arg}</code></li>)}</ol>}
      {dropped.length > 0 && <div data-dropped-args>
        <p>{tr('adapters.preview.droppedArgs')}</p>
        <ul className="launch-preview-args">{dropped.map((arg, i) => <li key={i}><code>{arg}</code></li>)}</ul>
      </div>}
      <p>{tr('adapters.preview.cwd')} {Object.hasOwn(CWD_RULES, preview.cwd_rule) ? tr(CWD_RULES[preview.cwd_rule]!) : preview.cwd_rule}</p>
      <p>{tr('adapters.preview.env')} {preview.env_names.length === 0 ? tr('adapters.preview.none') : preview.env_names.join(', ')}</p>
    </div>)}
    {pending.removed.length > 0 && <p className="adapter-error">{tr('adapters.preview.removed', { list: pending.removed.join(', ') })}</p>}
    <div className="adapter-actions">
      <button type="button" className="primary-button" disabled={saving} onClick={() => void confirm()}>{tr('adapters.preview.confirm')}</button>
      <button type="button" disabled={saving} onClick={closePreview}>{tr('adapters.preview.cancel')}</button>
    </div>
  </div>;

  return <section className="adapter-settings" data-adapter-settings>
    {saveFailure && <p className="adapter-error" role="alert" tabIndex={-1} ref={saveError}>{failureText(saveFailure)}</p>}
    {saved && <p className="adapter-saved" role="status" tabIndex={-1} ref={savedNote}>{tr('adapters.saved')}</p>}
    {noChanges && <p className="adapter-saved" role="status">{tr('adapters.noChanges')}</p>}
    {!anchored && previewBlock}

    <h4>{tr('adapters.configured')}</h4>
    {loadFailure && <p className="adapter-error" role="alert">{failureText(loadFailure)}</p>}
    {!file && !loadFailure && <p>{tr('adapters.loading')}</p>}
    {file && file.adapters.length === 0 && <p>{tr('adapters.none')}</p>}
    {file && file.adapters.length > 0 && <ul className="adapter-list">
      {file.adapters.map(cfg => {
        const report = reports[cfg.id];
        const failure = rowFailures[cfg.id];
        const nodeScript = failure?.code === 'adapter_shim' && candidates ? replacementFor(cfg, candidates) : undefined;
        const busy = testing[cfg.id] === true;
        const issue = Object.hasOwn(file.issues, cfg.id) ? file.issues[cfg.id] : undefined;
        const needsBuiltin = issue === 'adapter_requires_builtin' || report?.error_code === 'agent_requires_builtin_entry';
        const fixable = (needsBuiltin || issue === 'adapter_forbidden_arg' || issue === 'adapter_first_arg_fixed' || issue === 'adapter_mode_fixed')
          && canFix(fixEntry(cfg, file.adapters, needsBuiltin));
        return <li key={cfg.id} className="adapter-row" data-adapter-id={cfg.id}>
          <div className="adapter-row-head">
            <strong>{cfg.label}</strong> <small>{cfg.id}</small>
            <small className="adapter-saved-mode">{cfg.permission_mode ? tr('adapters.mode.saved', { mode: cfg.permission_mode }) : tr('adapters.mode.savedNone')}</small>
          </div>
          <code className="adapter-launch">{launchText(cfg.launch)}</code>
          {issue !== undefined && <p className="adapter-error" data-adapter-issue={issue}>
            {tr('adapters.issue.blocked')} {failureText({ code: issue, message: issue })}
          </p>}
          <p className="adapter-status" role="status">
            {busy ? <><LoaderCircle size={14} className="spin" aria-hidden="true"/> {tr('adapters.testing')}</>
              : !report ? tr('adapters.status.untested')
              : report.stage === 'done' ? <><CircleCheck size={14} aria-hidden="true"/> {tr('adapters.status.connected')}</>
              : <><CircleAlert size={14} aria-hidden="true"/> {tr('adapters.status.failed')}</>}
          </p>
          <div className="adapter-actions">
            <button type="button" aria-busy={busy} disabled={busy} onClick={() => void test(cfg.id)}>{tr('adapters.test')}</button>
            {fixable && <button type="button" disabled={locked} onClick={() => void propose(current => ({
              ...current, adapters: current.adapters.map(a => (a.id === cfg.id ? fixEntry(a, current.adapters, needsBuiltin) : a)),
            }), cfg.id)}>{tr('adapters.issue.fix')}</button>}
            {nodeScript && <button type="button" disabled={locked} onClick={() => void propose(update(cfg.id, a => ({ ...a, launch: nodeScript.suggested.launch })), cfg.id)}>{tr('adapters.useNodeScript')}</button>}
          </div>
          {failure && <p className="adapter-error" role="alert">{failureText(failure, cfg.id)}</p>}
          {report && <ReportDetails report={report} config={cfg} locked={locked} onPropose={() => void propose(update(cfg.id, a => ({ ...a, permission_mode: null })), cfg.id)}/>}
          {isAntigravityId(cfg.id) && issue === undefined && <AntigravityTerms acknowledged={cfg.terms_ack_version ?? null} locked={locked}
            onSet={version => void propose(update(cfg.id, a => ({ ...a, terms_ack_version: version })), cfg.id)}/>}
          {isAntigravityId(cfg.id) ? <p><small>{tr('adapters.mode.fixed')}</small></p>
            : report?.stage === 'done'
            ? <fieldset className="adapter-modes">
              <legend>{tr('adapters.mode.legend')}</legend>
              {[...report.modes, NO_MODE].map(mode => <label key={mode}>
                <input type="radio" name={`mode-${cfg.id}`} value={mode} checked={choices[cfg.id] === mode}
                  onChange={() => setChoices(old => ({ ...old, [cfg.id]: mode }))}/>
                {mode === NO_MODE ? tr('adapters.mode.none') : mode}
              </label>)}
              <button type="button" disabled={locked || choices[cfg.id] === undefined || choices[cfg.id] === (cfg.permission_mode ?? NO_MODE)}
                onClick={() => { const mode = choices[cfg.id] === NO_MODE ? null : choices[cfg.id]; void propose(update(cfg.id, a => ({ ...a, permission_mode: mode })), cfg.id); }}>{tr('adapters.mode.save')}</button>
            </fieldset>
            : <p><small>{tr('adapters.mode.disabled')}</small></p>}
          {anchored && pending?.anchor === cfg.id && previewBlock}
        </li>;
      })}
    </ul>}

    <h4>{tr('adapters.detected')}</h4>
    {candidates === undefined && !discoverFailure && <p>{tr('adapters.detected.loading')}</p>}
    {discoverFailure && <p className="adapter-error" role="alert">{failureText(discoverFailure)}</p>}
    {candidates?.length === 0 && <p className="adapter-help">{tr('adapters.nothingDetected')}</p>}
    {candidates !== undefined && candidates.length > 0 && <ul className="adapter-list">
      {candidates.map(c => {
        const added = file !== undefined && isAdded(file.adapters, c.suggested);
        return <li key={c.suggested.id} className="adapter-row" data-candidate-id={c.suggested.id}>
          <div className="adapter-row-head"><strong>{c.suggested.label}</strong> <small>{c.source}</small></div>
          <code className="adapter-launch">{launchText(c.suggested.launch)}</code>
          <div className="adapter-actions">
            <button type="button" disabled={added || !file || locked} onClick={() => void propose(current => isAdded(current.adapters, c.suggested) ? current : append({ ...c.suggested, id: freeId(current.adapters, c.suggested.id) })(current))}>
              {added ? tr('adapters.detected.added') : tr('adapters.detected.add')}
            </button>
          </div>
        </li>;
      })}
    </ul>}
    <div className="adapter-actions">
      <button type="button" onClick={discover}>{tr('adapters.searchAgain')}</button>
      <button type="button" aria-expanded={manualOpen} disabled={!file} onClick={() => setManualOpen(v => !v)}>{tr('adapters.addManually')}</button>
    </div>
    {manualOpen && file && <ManualForm locked={locked} onReview={config => void propose(append(config))} onCancel={() => setManualOpen(false)}/>}
  </section>;
}

/** UI-only: official pages shown as text; AgentDock opens no link by itself. */
export const ANTIGRAVITY_LINKS = {
  faq: 'https://antigravity.google/docs/faq',
  terms: 'https://antigravity.google/terms',
} as const;

const TERMS_POINTS = [
  'adapters.terms.official', 'adapters.terms.sharing', 'adapters.terms.automation', 'adapters.terms.experimental', 'adapters.terms.tempFolder', 'adapters.terms.settings',
] as const satisfies readonly MessageKey[];

/**
 * The one-time confirmation of an Antigravity entry (P3-12). The backend refuses to send it work until
 * `terms_ack_version` is {@link ANTIGRAVITY_TERMS_VERSION}; only the button here sets it, through the launch preview.
 */
function AntigravityTerms({ acknowledged, locked, onSet }: {
  acknowledged: number | null;
  locked: boolean;
  onSet: (version: number | null) => void;
}) {
  const tr = useT();
  const titleId = useId();
  const points = <>
    <ul>{TERMS_POINTS.map(key => <li key={key}>{tr(key)}</li>)}</ul>
    <p>{tr('adapters.terms.links')}</p>
    <ul>
      <li>{tr('adapters.terms.faq')} <code>{ANTIGRAVITY_LINKS.faq}</code></li>
      <li>{tr('adapters.terms.terms')} <code>{ANTIGRAVITY_LINKS.terms}</code></li>
    </ul>
  </>;
  if (acknowledged === ANTIGRAVITY_TERMS_VERSION) {
    return <div className="adapter-terms" data-adapter-terms="confirmed">
      <p>{tr('adapters.terms.confirmed')}</p>
      <details><summary>{tr('adapters.terms.readAgain')}</summary>{points}</details>
      <div className="adapter-actions">
        <button type="button" disabled={locked} onClick={() => onSet(null)}>{tr('adapters.terms.withdraw')}</button>
      </div>
    </div>;
  }
  return <section className="adapter-terms adapter-warning" data-adapter-terms="needed" aria-labelledby={titleId}>
    <h5 id={titleId}>{tr('adapters.terms.title')}</h5>
    {acknowledged !== null && <p>{tr('adapters.terms.outdated')}</p>}
    <p>{tr('adapters.terms.intro')}</p>
    {points}
    <div className="adapter-actions">
      <button type="button" className="primary-button" disabled={locked} onClick={() => onSet(ANTIGRAVITY_TERMS_VERSION)}>{tr('adapters.terms.confirm')}</button>
    </div>
    <p><small>{tr('adapters.terms.confirmHint')}</small></p>
  </section>;
}

function ReportDetails({ report, config, locked, onPropose }: { report: AdapterReportView; config: AdapterConfig; locked: boolean; onPropose: () => void }) {
  const tr = useT();
  const code = report.error_code;
  const notReported = tr('adapters.report.notReported');
  // A report from before the last save says nothing about the mode saved now.
  const current = (report.saved_mode ?? null) === (config.permission_mode ?? null);
  const modeWarning = report.stage === 'done' && current && report.saved_mode !== null
    && (report.saved_mode_status === 'unavailable' || report.saved_mode_status === 'forbidden')
    ? tr(report.saved_mode_status === 'unavailable' ? 'adapters.mode.unavailable' : 'adapters.mode.forbidden', { mode: report.saved_mode })
    : undefined;
  return <div className="adapter-report" data-adapter-report>
    <ul className="adapter-facts">
      <li>{tr('adapters.report.agent', { value: report.agent_name ?? notReported })}</li>
      <li>{tr('adapters.report.version', { value: report.agent_version ?? notReported })}</li>
      <li>{tr('adapters.report.protocol', { value: report.protocol_version ?? notReported })}</li>
      <li>{tr('adapters.report.stage', { value: tr(`adapters.stage.${report.stage}`) })}</li>
    </ul>
    {code !== null && <p className="adapter-error">
      {tr(code === 'init_timeout' && report.stage === 'initialize' ? 'adapters.failure.sessionTimeout' : REPORT_ERRORS[code])}
    </p>}
    {code === 'auth_required' && <>
      <p>{tr('adapters.report.signIn')}</p>
      <ul className="adapter-auth">{report.auth_methods.map(m => <li key={m.id}>{m.name ?? m.id}</li>)}</ul>
      <p>{tr('adapters.report.authHint')}</p>
    </>}
    {report.stderr_tail !== null ? <><p>{tr('adapters.report.stderr')}</p><pre className="adapter-stderr">{report.stderr_tail}</pre></>
      : report.stderr_withheld ? <p><small>{tr('adapters.report.stderrWithheld')}</small></p>
      : code !== null && SHOWS_STDERR.includes(code) && <p><small>{tr('adapters.report.stderrNone')}</small></p>}
    {report.stage === 'done' && <p>{report.modes.length === 0 ? tr('adapters.report.noModes') : tr('adapters.report.modes', { list: report.modes.join(', ') })}</p>}
    {report.current_mode !== null && <p>{tr('adapters.report.currentMode', { mode: report.current_mode })}</p>}
    {report.current_mode_forbidden && <p className="policy-not-enforced">
      <ShieldOff size={14} aria-hidden="true"/> <strong>{tr('adapters.report.policyNotEnforced')}</strong> {tr('adapters.report.policyNotEnforcedDetail')}
    </p>}
    {modeWarning && <div className="adapter-warning">
      <p><CircleAlert size={14} aria-hidden="true"/> {modeWarning}</p>
      {!isAntigravityId(config.id) && <button type="button" disabled={locked} onClick={onPropose}>{tr('adapters.mode.propose')}</button>}
    </div>}
  </div>;
}

function ManualForm({ locked, onReview, onCancel }: { locked: boolean; onReview: (config: AdapterConfig) => void; onCancel: () => void }) {
  const tr = useT();
  const [id, setId] = useState('');
  const [label, setLabel] = useState('');
  const [kind, setKind] = useState<Launch['type']>('executable');
  const [program, setProgram] = useState('');
  const [node, setNode] = useState('');
  const [script, setScript] = useState('');
  const [args, setArgs] = useState('');
  function submit(event: FormEvent) {
    event.preventDefault();
    onReview({
      id: id.trim(), label: label.trim(),
      launch: kind === 'executable' ? { type: 'executable', program: program.trim() } : { type: 'node_script', node: node.trim(), script: script.trim() },
      args: args.split(/\r?\n/u).map(a => a.trim()).filter(a => a !== ''),
      auth_env_names: [], extra_env: [], client_fs: false,
      ...(isAntigravityId(id.trim()) ? { permission_mode: 'default' } : {}),
    });
  }
  const text = (name: string, key: MessageKey, value: string, set: (v: string) => void) =>
    <label className="adapter-field">{tr(key)}<input name={name} value={value} required spellCheck={false} onChange={e => set(e.target.value)}/></label>;
  return <form className="adapter-manual" data-manual-adapter onSubmit={submit} aria-labelledby="adapter-manual-title">
    <h5 id="adapter-manual-title">{tr('adapters.manual.title')}</h5>
    {text('id', 'adapters.manual.id', id, setId)}
    {text('label', 'adapters.manual.label', label, setLabel)}
    <fieldset>
      <legend>{tr('adapters.manual.kind')}</legend>
      <label><input type="radio" name="kind" value="executable" checked={kind === 'executable'} onChange={() => setKind('executable')}/>{tr('adapters.manual.executable')}</label>
      <label><input type="radio" name="kind" value="node_script" checked={kind === 'node_script'} onChange={() => setKind('node_script')}/>{tr('adapters.manual.nodeScript')}</label>
    </fieldset>
    {kind === 'executable' ? text('program', 'adapters.manual.program', program, setProgram) : <>
      {text('node', 'adapters.manual.node', node, setNode)}
      {text('script', 'adapters.manual.script', script, setScript)}
    </>}
    <label className="adapter-field">{tr('adapters.manual.args')}<textarea name="args" rows={3} value={args} spellCheck={false} onChange={e => setArgs(e.target.value)}/></label>
    <div className="adapter-actions">
      <button type="submit" disabled={locked}>{tr('adapters.manual.review')}</button>
      <button type="button" onClick={onCancel}>{tr('adapters.manual.cancel')}</button>
    </div>
  </form>;
}
