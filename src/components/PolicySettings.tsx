import { useCallback, useEffect, useId, useRef, useState, type ReactElement, type ReactNode, type RefObject } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import type { PolicyClass } from '../ipc/contract';
import { policySettingsLoad, policySettingsSave, type ClassSetting, type PolicyFileErrorKind, type PolicyFileState, type PolicySettingsErrorCode, type PolicySettingsView } from '../ipc/policySettings';
import { ModalDialog } from './ModalDialog';

/** Display order of the three switch rows; the backend's `AUTO_APPROVABLE` (agentdock-policy `rules.rs`) is the authority. */
const SWITCH_CLASSES = ['read_only', 'workspace_edit', 'command'] as const satisfies readonly PolicyClass[];
type SwitchClass = typeof SWITCH_CLASSES[number];
const isSwitchClass = (c: PolicyClass): boolean => (SWITCH_CLASSES as readonly PolicyClass[]).includes(c);

const CLASS_LABEL: Record<PolicyClass, MessageKey> = {
  read_only: 'approvals.class.read_only', workspace_edit: 'approvals.class.workspace_edit', command: 'approvals.class.command',
  config_write: 'approvals.class.config_write', external_write: 'approvals.class.external_write', pr_write: 'approvals.class.pr_write',
  git_push: 'approvals.class.git_push', worktree_remove: 'approvals.class.worktree_remove', branch_delete: 'approvals.class.branch_delete',
  pr_merge: 'approvals.class.pr_merge', force_push: 'approvals.class.force_push', destructive_command: 'approvals.class.destructive_command',
  unclassified: 'approvals.class.unclassified',
};
const ROW_TEXT: Record<SwitchClass, MessageKey> = {
  read_only: 'approvals.row.read_only', workspace_edit: 'approvals.row.workspace_edit', command: 'approvals.row.command',
};

const FILE_ERROR_TEXT: Record<PolicyFileErrorKind, MessageKey> = {
  io: 'approvals.fileError.io', parse: 'approvals.fileError.parse', version: 'approvals.fileError.version',
  too_many_rules: 'approvals.fileError.too_many_rules', bad_id: 'approvals.fileError.bad_id', duplicate_id: 'approvals.fileError.duplicate_id',
  reserved_prefix: 'approvals.fileError.reserved_prefix', allow_for_user_only_class: 'approvals.fileError.allow_for_user_only_class',
};

const SAVE_ERROR_TEXT: Record<PolicySettingsErrorCode, MessageKey> = {
  starting: 'approvals.saveError.starting', startup_failed: 'approvals.saveError.startup_failed',
  policy_changed_on_disk: 'approvals.saveError.policy_changed_on_disk', policy_file_invalid: 'approvals.saveError.policy_file_invalid',
  policy_unknown_fields: 'approvals.saveError.policy_unknown_fields', class_not_auto_approvable: 'approvals.saveError.class_not_auto_approvable',
  policy_duplicate_toggle: 'approvals.saveError.policy_duplicate_toggle', class_has_hand_written_rule: 'approvals.saveError.class_has_hand_written_rule',
  policy_reserved_id: 'approvals.saveError.policy_reserved_id', loosen_not_confirmed: 'approvals.saveError.loosen_not_confirmed',
  policy_too_many_rules: 'approvals.saveError.policy_too_many_rules', policy_write_failed: 'approvals.saveError.policy_write_failed',
};
/** `error` is null for a rejection that is not an IPC code. */
type SaveFailure = { cls: SwitchClass; auto: boolean; error: PolicySettingsErrorCode | null; message?: string };
type SaveErrorCode = SaveFailure['error'];
/** The same request can succeed later; every other failure needs a Reload first. */
const canRetry = (e: SaveErrorCode): boolean => e === 'policy_write_failed' || e === 'starting' || e === 'startup_failed';
const needsHandEdit = (e: SaveErrorCode): boolean => e === 'policy_file_invalid' || e === 'policy_unknown_fields' || e === 'policy_reserved_id' || e === 'class_has_hand_written_rule' || e === 'policy_too_many_rules';
/** Only the backend's message names the key path or the rule id. */
const showsMessage = (e: SaveErrorCode): boolean => e === 'policy_unknown_fields' || e === 'policy_reserved_id';

const fileReadable = (file: PolicyFileState): boolean => file === 'loaded' || file === 'absent';

/**
 * The rule that enables a switch (packet P4-7 §5 PR 5a step 3): the file reads cleanly and the class either asks, or is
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

/** Why the switch does nothing now; null while it can be used. */
function reasonText(tr: ReturnType<typeof useT>, file: PolicyFileState, s: ClassSetting, saving: boolean): string | null {
  const ids = s.rule_ids.join(', ');
  if (canEnableSwitch(file, s)) return saving ? tr('approvals.reason.saving') : null;
  if (!fileReadable(file)) return tr('approvals.reason.file');
  if (s.state === 'denied_by_rule') return tr('approvals.reason.deny', { ids });
  if (s.state === 'auto' && s.rule_ids.length > 0) return tr('approvals.reason.allow', { ids });
  return tr('approvals.reason.notManaged');
}

type Load = { kind: 'loading' } | { kind: 'error' } | { kind: 'ready'; view: PolicySettingsView };
type Copy = 'idle' | 'copied' | 'failed';

function SaveError({ failure, alertRef }: { failure: SaveFailure; alertRef: RefObject<HTMLDivElement | null> }): ReactElement {
  const tr = useT();
  const label = tr(CLASS_LABEL[failure.cls]);
  return <div role="alert" tabIndex={-1} ref={alertRef} data-save-error>
    <p>{failure.error === null ? tr('approvals.saveError.unknown') : tr(SAVE_ERROR_TEXT[failure.error], { label })}</p>
    {showsMessage(failure.error) && failure.message !== undefined && <p>{tr('approvals.saveDetail', { message: failure.message })}</p>}
  </div>;
}

/** Asks before a class becomes auto-approved. `both`: the save would leave `workspace_edit` and `command` both on. */
function ConfirmLoosenDialog({ cls, both, saving, failure, alertRef, onAllow, onClose }: {
  cls: SwitchClass; both: boolean; saving: boolean; failure: SaveFailure | null; alertRef: RefObject<HTMLDivElement | null>; onAllow: () => void; onClose: () => void;
}): ReactElement {
  const tr = useT();
  const titleId = useId();
  const cancel = useRef<HTMLButtonElement>(null);
  const [understood, setUnderstood] = useState(false);
  // Runs after the effect of ModalDialog (a child), which focuses the dialog itself.
  useEffect(() => { cancel.current?.focus(); }, []);
  const blocked = saving || (both && !understood) || (failure !== null && !canRetry(failure.error));
  return <ModalDialog titleId={titleId} onClose={onClose} canClose={!saving} marker="data-policy-confirm">
    <div className="check-confirm">
      <h3 id={titleId}>{tr('approvals.confirm.title', { label: tr(CLASS_LABEL[cls]) })}</h3>
      <p>{tr('approvals.confirm.body')}</p>
      <p>{tr(ROW_TEXT[cls])}</p>
      {both && <>
        <p data-policy-both><strong>{tr('approvals.confirm.both', { edit: tr(CLASS_LABEL.workspace_edit), command: tr(CLASS_LABEL.command) })}</strong></p>
        <p><label><input type="checkbox" checked={understood} disabled={saving} onChange={event => setUnderstood(event.target.checked)}/> {tr('approvals.confirm.understand')}</label></p>
      </>}
      {saving && <p role="status">{tr('approvals.reason.saving')}</p>}
      {failure !== null && <SaveError failure={failure} alertRef={alertRef}/>}
      <div className="adapter-actions">
        <button type="button" ref={cancel} disabled={saving} onClick={onClose}>{tr('approvals.confirm.cancel')}</button>
        <button type="button" disabled={blocked} onClick={onAllow}>{tr('approvals.confirm.allow')}</button>
      </div>
    </div>
  </ModalDialog>;
}

/** Settings → Approvals (P4-7 PR 5a, 5b): the global `policy.json` as the backend reports it, and the three switches that save. */
export function PolicySettings(): ReactElement {
  const tr = useT();
  const uid = useId();
  const [load, setLoad] = useState<Load>({ kind: 'loading' });
  const [copy, setCopy] = useState<Copy>('idle');
  const [saving, setSaving] = useState(false);
  const [confirming, setConfirming] = useState<SwitchClass | null>(null);
  const [failure, setFailure] = useState<SaveFailure | null>(null);
  /** Set in the same tick as the click: a second click before the next render must not send. */
  const busy = useRef(false);
  const saveAlertRef = useRef<HTMLDivElement>(null);
  const seq = useRef(0);
  const rootRef = useRef<HTMLDivElement>(null);
  const alertRef = useRef<HTMLParagraphElement>(null);
  /** Set by the Reload buttons only: the button unmounts while loading, so focus is put back when the load ends. */
  const wantFocus = useRef(false);
  const reload = useCallback(() => {
    const mine = ++seq.current;
    setLoad({ kind: 'loading' });
    setCopy('idle');
    setFailure(null);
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

  useEffect(() => { if (failure !== null) saveAlertRef.current?.focus(); }, [failure]);

  /** Turning on is only called from the confirm dialog; the backend checks `confirmLoosen` again. */
  async function save(view: PolicySettingsView, cls: SwitchClass, auto: boolean) {
    if (busy.current) return;
    busy.current = true;
    const mine = seq.current;
    setSaving(true);
    setFailure(null);
    setCopy('idle');
    let next: PolicySettingsView | null = null;
    let failed: SaveFailure | null = null;
    try {
      const result = await policySettingsSave([{ class: cls, auto }], view.digest, auto ? [cls] : []);
      if (result.ok) next = result.value; else failed = { cls, auto, error: result.error, message: result.message };
    } catch {
      failed = { cls, auto, error: null };
    }
    busy.current = false;
    if (mine !== seq.current) return;
    setSaving(false);
    setFailure(failed);
    if (next !== null) {
      setLoad({ kind: 'ready', view: next });
      setConfirming(null);
    }
  }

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
  const isAuto = (cls: SwitchClass) => byClass.get(cls)?.state === 'auto';
  const switchIdOf = (cls: SwitchClass) => `${uid}-${cls}-switch`;
  const pathRow = <>
    <button type="button" onClick={() => { void copyPath(view.file_path); }}>{tr('approvals.copyPath')}</button>
    {reloadButton}
    {copy === 'copied' && <span role="status">{tr('approvals.copied')}</span>}
    {copy === 'failed' && <span role="status">{tr('approvals.copyFailed')}</span>}
  </>;
  function toggle(s: ClassSetting, cls: SwitchClass) {
    if (busy.current) return;
    if (s.state === 'auto') { void save(view, cls, false); return; }
    setFailure(null);
    setConfirming(cls);
  }
  const banner = view.file_state === 'deny_rules_only' || view.file_state === 'ignored' ? view.file_state : null;

  return shell(<>
    {banner !== null && <div role="status" data-policy-banner>
      <p><strong>{tr(banner === 'ignored' ? 'approvals.banner.ignored' : 'approvals.banner.deny_rules_only')}</strong></p>
      {view.file_error !== undefined && <p>{tr('approvals.banner.reason', { kind: tr(FILE_ERROR_TEXT[view.file_error]) })}</p>}
      <p>{tr('approvals.banner.path')} <code>{view.file_path}</code></p>
      <div className="update-settings-row">{pathRow}</div>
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
        const cls = s.class as SwitchClass;
        const switchId = switchIdOf(cls);
        const textId = `${uid}-${cls}-text`;
        const reasonId = `${uid}-${cls}-reason`;
        const reason = reasonText(tr, view.file_state, s, saving);
        const describedBy = [reason !== null && reasonId, textId, cls === 'workspace_edit' && codexId].filter(Boolean).join(' ');
        return <li key={cls} data-policy-row={cls}>
          <div className="update-settings-switch">
            {/* aria-disabled during a save: a focused control that becomes `disabled` loses focus to <body> in Chromium. */}
            <input id={switchId} type="checkbox" role="switch" checked={s.state === 'auto'} disabled={!canEnableSwitch(view.file_state, s)} aria-disabled={saving || undefined} aria-describedby={describedBy} onChange={() => toggle(s, cls)}/>
            <label htmlFor={switchId}>{tr(CLASS_LABEL[cls])}</label>
            <strong data-state-text>{stateText(tr, s)}</strong>
          </div>
          <p id={textId} data-row-text>{tr(ROW_TEXT[cls])}</p>
          {cls === 'workspace_edit' && <p id={codexId} data-codex-note>{tr('approvals.row.workspace_edit.codex')}</p>}
          {reason !== null && <p id={reasonId} data-reason>{reason}</p>}
        </li>;
      })}
    </ul>
    {failure !== null && confirming === null && <div data-save-failure>
      <SaveError failure={failure} alertRef={saveAlertRef}/>
      {needsHandEdit(failure.error) && <p>{tr('approvals.banner.path')} <code>{view.file_path}</code></p>}
      <div className="update-settings-row">
        {canRetry(failure.error) && !failure.auto && <button type="button" onClick={() => {
          document.getElementById(switchIdOf(failure.cls))?.focus();
          void save(view, failure.cls, false);
        }}>{tr('approvals.saveRetry')}</button>}
        {needsHandEdit(failure.error) ? pathRow : reloadButton}
      </div>
    </div>}
    <h4>{tr('approvals.asks.title')}</h4>
    <ul>
      {otherRows.map(s => <li key={s.class} data-policy-other={s.class}>{tr('approvals.other.row', { label: tr(CLASS_LABEL[s.class]), state: stateText(tr, s) })}</li>)}
    </ul>
    {confirming !== null && <ConfirmLoosenDialog cls={confirming} saving={saving} failure={failure} alertRef={saveAlertRef}
      both={(confirming === 'command' && isAuto('workspace_edit')) || (confirming === 'workspace_edit' && isAuto('command'))}
      onAllow={() => { void save(view, confirming, true); }} onClose={() => setConfirming(null)}/>}
  </>);
}
