import { useCallback, useEffect, useId, useRef, useState, type ReactElement, type ReactNode } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import type { PolicyClass } from '../ipc/contract';
import { policySettingsLoad, type ClassSetting, type PolicyFileErrorKind, type PolicyFileState, type PolicySettingsView } from '../ipc/policySettings';

/** Display order of the three switch rows; the backend's `AUTO_APPROVABLE` (agentdock-policy `rules.rs`) is the authority. */
const SWITCH_CLASSES = ['read_only', 'workspace_edit', 'command'] as const satisfies readonly PolicyClass[];
const isSwitchClass = (c: PolicyClass): boolean => (SWITCH_CLASSES as readonly PolicyClass[]).includes(c);

const CLASS_LABEL: Record<PolicyClass, MessageKey> = {
  read_only: 'approvals.class.read_only', workspace_edit: 'approvals.class.workspace_edit', command: 'approvals.class.command',
  config_write: 'approvals.class.config_write', external_write: 'approvals.class.external_write', pr_write: 'approvals.class.pr_write',
  git_push: 'approvals.class.git_push', worktree_remove: 'approvals.class.worktree_remove', branch_delete: 'approvals.class.branch_delete',
  pr_merge: 'approvals.class.pr_merge', force_push: 'approvals.class.force_push', destructive_command: 'approvals.class.destructive_command',
  unclassified: 'approvals.class.unclassified',
};
const ROW_TEXT: Record<typeof SWITCH_CLASSES[number], MessageKey> = {
  read_only: 'approvals.row.read_only', workspace_edit: 'approvals.row.workspace_edit', command: 'approvals.row.command',
};

const FILE_ERROR_TEXT: Record<PolicyFileErrorKind, MessageKey> = {
  io: 'approvals.fileError.io', parse: 'approvals.fileError.parse', version: 'approvals.fileError.version',
  too_many_rules: 'approvals.fileError.too_many_rules', bad_id: 'approvals.fileError.bad_id', duplicate_id: 'approvals.fileError.duplicate_id',
  reserved_prefix: 'approvals.fileError.reserved_prefix', allow_for_user_only_class: 'approvals.fileError.allow_for_user_only_class',
};

const fileReadable = (file: PolicyFileState): boolean => file === 'loaded' || file === 'absent';

/**
 * The rule PR 5b uses to enable a switch (packet P4-7 §5 PR 5a step 3): the file reads cleanly and the class either asks, or is
 * auto only because this screen wrote `ui.auto.<class>` and no hand-written rule touches it. The screen never decides a state itself.
 */
export function canEnableSwitch(file: PolicyFileState, s: ClassSetting): boolean {
  return fileReadable(file) && (s.state === 'ask' || (s.state === 'auto' && s.ui_managed && s.rule_ids.length === 0));
}

function stateText(tr: ReturnType<typeof useT>, s: ClassSetting): string {
  switch (s.state) {
    case 'auto': return tr('approvals.state.auto');
    case 'ask': return tr('approvals.state.ask');
    case 'denied_by_rule': return tr('approvals.state.denied', { ids: s.rule_ids.join(', ') });
    case 'user_only': return tr('approvals.state.user_only');
    case 'not_offered': return tr('approvals.state.not_offered');
  }
}

function reasonText(tr: ReturnType<typeof useT>, file: PolicyFileState, s: ClassSetting): string {
  const ids = s.rule_ids.join(', ');
  if (canEnableSwitch(file, s)) return tr('approvals.reason.viewOnly');
  if (!fileReadable(file)) return tr('approvals.reason.file');
  if (s.state === 'denied_by_rule') return tr('approvals.reason.deny', { ids });
  if (s.state === 'auto' && s.rule_ids.length > 0) return tr('approvals.reason.allow', { ids });
  return tr('approvals.reason.notManaged');
}

type Load = { kind: 'loading' } | { kind: 'error' } | { kind: 'ready'; view: PolicySettingsView };
type Copy = 'idle' | 'copied' | 'failed';

/** Settings → Approvals (P4-7 PR 5a): the global `policy.json` as the backend reports it; every switch is disabled in this PR. */
export function PolicySettings(): ReactElement {
  const tr = useT();
  const uid = useId();
  const [load, setLoad] = useState<Load>({ kind: 'loading' });
  const [copy, setCopy] = useState<Copy>('idle');
  const seq = useRef(0);
  const rootRef = useRef<HTMLDivElement>(null);
  const alertRef = useRef<HTMLParagraphElement>(null);
  /** Set by the Reload buttons only: the button unmounts while loading, so focus is put back when the load ends. */
  const wantFocus = useRef(false);
  const reload = useCallback(() => {
    const mine = ++seq.current;
    setLoad({ kind: 'loading' });
    setCopy('idle');
    policySettingsLoad().then(
      view => { if (mine === seq.current) setLoad({ kind: 'ready', view }); },
      () => { if (mine === seq.current) setLoad({ kind: 'error' }); },
    );
  }, []);
  useEffect(() => {
    reload();
    return () => { seq.current += 1; };
  }, [reload]);

  useEffect(() => {
    if (!wantFocus.current || load.kind === 'loading') return;
    wantFocus.current = false;
    const active = document.activeElement;
    if (active !== null && active !== document.body && rootRef.current?.contains(active) !== true) return;
    (load.kind === 'error' ? alertRef.current : rootRef.current)?.focus();
  }, [load]);

  async function copyPath(path: string) {
    try {
      await navigator.clipboard.writeText(path);
      setCopy('copied');
    } catch {
      setCopy('failed');
    }
  }

  const reloadButton = <button type="button" onClick={() => { wantFocus.current = true; reload(); }}>{tr('approvals.reload')}</button>;
  const shell = (children: ReactNode) => <div data-policy-settings role="region" aria-labelledby="settings-section-title" tabIndex={-1} ref={rootRef}>{children}</div>;
  if (load.kind === 'loading') return shell(<p role="status">{tr('approvals.loading')}</p>);
  if (load.kind === 'error') return shell(<><p role="alert" tabIndex={-1} ref={alertRef}>{tr('approvals.loadFailed')}</p>{reloadButton}</>);

  const { view } = load;
  const byClass = new Map(view.classes.map(c => [c.class, c]));
  const codexId = `${uid}-codex-note`;
  const switchRows = SWITCH_CLASSES.map(c => byClass.get(c)).filter((c): c is ClassSetting => c !== undefined);
  const otherRows = view.classes.filter(c => !isSwitchClass(c.class));
  const banner = view.file_state === 'deny_rules_only' || view.file_state === 'ignored' ? view.file_state : null;

  return shell(<>
    {banner !== null && <div role="status" data-policy-banner>
      <p><strong>{tr(banner === 'ignored' ? 'approvals.banner.ignored' : 'approvals.banner.deny_rules_only')}</strong></p>
      {view.file_error !== undefined && <p>{tr('approvals.banner.reason', { kind: tr(FILE_ERROR_TEXT[view.file_error]) })}</p>}
      <p>{tr('approvals.banner.path')} <code>{view.file_path}</code></p>
      <div className="update-settings-row">
        <button type="button" onClick={() => { void copyPath(view.file_path); }}>{tr('approvals.copyPath')}</button>
        {reloadButton}
        {copy === 'copied' && <span role="status">{tr('approvals.copied')}</span>}
        {copy === 'failed' && <span role="status">{tr('approvals.copyFailed')}</span>}
      </div>
    </div>}
    <div>
      <p>{tr('approvals.scope.global')}</p>
      <p>{tr('approvals.scope.trusted')}</p>
      <p>{tr('approvals.scope.native')}</p>
      <p>{tr('approvals.scope.outside')}</p>
    </div>
    {view.ignored_rule_ids.length > 0 && <p role="status">{tr('approvals.ignored', { ids: view.ignored_rule_ids.join(', ') })}</p>}
    <h4>{tr('approvals.switches.title')}</h4>
    <ul>
      {switchRows.map(s => {
        const cls = s.class as typeof SWITCH_CLASSES[number];
        const switchId = `${uid}-${cls}-switch`;
        const textId = `${uid}-${cls}-text`;
        const reasonId = `${uid}-${cls}-reason`;
        return <li key={cls} data-policy-row={cls}>
          <div className="update-settings-switch">
            {/* PR 5b enables it with canEnableSwitch(); in this PR nothing can change, so it is always disabled. */}
            <input id={switchId} type="checkbox" role="switch" checked={s.state === 'auto'} disabled aria-describedby={cls === 'workspace_edit' ? `${reasonId} ${textId} ${codexId}` : `${reasonId} ${textId}`} onChange={() => undefined}/>
            <label htmlFor={switchId}>{tr(CLASS_LABEL[cls])}</label>
            <strong data-state-text>{stateText(tr, s)}</strong>
          </div>
          <p id={textId} data-row-text>{tr(ROW_TEXT[cls])}</p>
          {cls === 'workspace_edit' && <p id={codexId} data-codex-note>{tr('approvals.row.workspace_edit.codex')}</p>}
          <p id={reasonId} data-reason>{reasonText(tr, view.file_state, s)}</p>
        </li>;
      })}
    </ul>
    <h4>{tr('approvals.asks.title')}</h4>
    <ul>
      {otherRows.map(s => <li key={s.class} data-policy-other={s.class}>{tr('approvals.other.row', { label: tr(CLASS_LABEL[s.class]), state: stateText(tr, s) })}</li>)}
    </ul>
  </>);
}
