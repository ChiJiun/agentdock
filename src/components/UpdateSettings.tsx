import { useEffect, useRef, useState, type ReactElement } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { appInfo } from '../ipc/commands';
import { updateCheck, updateSettingsGet, updateSettingsSet, type UpdateStatus } from '../ipc/update';
import { AUTO_CHECK_EVENT, SETTINGS_READ_ATTEMPTS, SETTINGS_RETRY_MS, announceAutoCheck } from '../hooks/useUpdateCheck';
import { useUpdateInstalling } from '../hooks/useUpdateInstalling';
import { UpdateInstallDialog, updateErrorKey } from './UpdateInstallDialog';

type Result = { kind: 'idle' } | { kind: 'checking' } | { kind: 'current' } | { kind: 'available'; status: UpdateStatus } | { kind: 'error'; key: MessageKey };

/** Settings → Updates (P9-4): current version, manual check, and the automatic-check switch. */
export function UpdateSettings(): ReactElement {
  const tr = useT();
  const [version, setVersion] = useState<string | null>(null);
  const [result, setResult] = useState<Result>({ kind: 'idle' });
  const [auto, setAuto] = useState<boolean | null>(null);
  // The dialog's own snapshot of what it was opened for: a later check cannot change or unmount it.
  const [confirm, setConfirm] = useState<{ tag: string; version: string } | null>(null);
  const [saving, setSaving] = useState(false);
  const installing = useUpdateInstalling();
  const saveSeq = useRef(0);
  /** Bumped by every newer source of the value (a toggle, the running hook's announcement): older reads are ignored. */
  const choiceSeq = useRef(0);
  useEffect(() => {
    let live = true;
    appInfo().then(i => live && setVersion(i.app_version), () => undefined);
    // A failed read leaves the switch disabled (never "on") and is retried while the backend
    // starts. A read that was issued before a user action or the running hook's announcement
    // is ignored, so it can never overwrite that newer choice.
    let attempts = 0;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const read = () => {
      const issued = choiceSeq.current;
      updateSettingsGet().then(
        s => { if (live && issued === choiceSeq.current) setAuto(s.update_auto_check); },
        () => {
          if (!live || issued !== choiceSeq.current) return;
          if (++attempts < SETTINGS_READ_ATTEMPTS) timer = setTimeout(read, SETTINGS_RETRY_MS);
        },
      );
    };
    read();
    const follow = (event: Event) => { choiceSeq.current += 1; clearTimeout(timer); setAuto((event as CustomEvent<boolean>).detail === true); };
    window.addEventListener(AUTO_CHECK_EVENT, follow);
    return () => { live = false; clearTimeout(timer); window.removeEventListener(AUTO_CHECK_EVENT, follow); };
  }, []);
  async function check() {
    setResult({ kind: 'checking' });
    try {
      const status = await updateCheck();
      setVersion(status.current);
      setResult(status.available ? { kind: 'available', status } : { kind: 'current' });
    } catch (e) {
      setResult({ kind: 'error', key: updateErrorKey(e) });
    }
  }
  async function toggle(next: boolean) {
    const mine = ++saveSeq.current;
    choiceSeq.current += 1;
    setSaving(true);
    setAuto(next);
    try {
      const saved = await updateSettingsSet(next);
      if (mine !== saveSeq.current) return;
      setAuto(saved.update_auto_check);
      announceAutoCheck(saved.update_auto_check);
    } catch {
      if (mine === saveSeq.current) setAuto(!next);
    } finally {
      if (mine === saveSeq.current) setSaving(false);
    }
  }
  const available = result.kind === 'available' ? result.status : null;
  return <div className="update-settings">
    <p>{tr('update.currentVersion', { version: version ?? '…' })}</p>
    <div className="update-settings-row">
      <button type="button" disabled={result.kind === 'checking' || installing} onClick={() => { void check(); }}>{tr(result.kind === 'checking' ? 'update.checking' : 'update.check')}</button>
      {result.kind === 'current' && <span role="status">{tr('update.upToDate')}</span>}
      {available !== null && <span role="status">{tr('update.available', { version: available.latest ?? '' })}</span>}
      {available !== null && <button type="button" className="primary-button" disabled={installing} onClick={() => { if (available.tag !== undefined) setConfirm({ tag: available.tag, version: available.latest ?? '' }); }}>{tr('update.install')}</button>}
    </div>
    {result.kind === 'error' && <p role="alert" className="update-error">{tr(result.key)}</p>}
    <label className="update-settings-switch">
      <input type="checkbox" role="switch" checked={auto === true} disabled={auto === null || saving} onChange={event => { void toggle(event.currentTarget.checked); }}/>
      <span>{tr('update.autoCheck')}</span>
    </label>
    <p className="muted">{tr('update.autoCheckHelp')}</p>
    {confirm !== null && <UpdateInstallDialog tag={confirm.tag} version={confirm.version} onClose={() => setConfirm(null)}/>}
  </div>;
}
