import { useEffect, useState, type ReactElement } from 'react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { appInfo } from '../ipc/commands';
import { updateCheck, updateSettingsGet, updateSettingsSet, type UpdateStatus } from '../ipc/update';
import { announceAutoCheck } from '../hooks/useUpdateCheck';
import { UpdateInstallDialog, updateErrorKey } from './UpdateInstallDialog';

type Result = { kind: 'idle' } | { kind: 'checking' } | { kind: 'current' } | { kind: 'available'; status: UpdateStatus } | { kind: 'error'; key: MessageKey };

/** Settings → Updates (P9-4): current version, manual check, and the automatic-check switch. */
export function UpdateSettings(): ReactElement {
  const tr = useT();
  const [version, setVersion] = useState<string | null>(null);
  const [result, setResult] = useState<Result>({ kind: 'idle' });
  const [auto, setAuto] = useState<boolean | null>(null);
  const [installing, setInstalling] = useState(false);
  useEffect(() => {
    let live = true;
    appInfo().then(i => live && setVersion(i.app_version), () => undefined);
    updateSettingsGet().then(s => live && setAuto(s.update_auto_check), () => live && setAuto(true));
    return () => { live = false; };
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
    setAuto(next);
    try {
      const saved = await updateSettingsSet(next);
      setAuto(saved.update_auto_check);
      announceAutoCheck(saved.update_auto_check);
    } catch {
      setAuto(!next);
    }
  }
  const available = result.kind === 'available' ? result.status : null;
  return <div className="update-settings">
    <p>{tr('update.currentVersion', { version: version ?? '…' })}</p>
    <div className="update-settings-row">
      <button type="button" disabled={result.kind === 'checking'} onClick={() => { void check(); }}>{tr(result.kind === 'checking' ? 'update.checking' : 'update.check')}</button>
      {result.kind === 'current' && <span role="status">{tr('update.upToDate')}</span>}
      {available !== null && <span role="status">{tr('update.available', { version: available.latest ?? '' })}</span>}
      {available !== null && <button type="button" className="primary-button" onClick={() => setInstalling(true)}>{tr('update.install')}</button>}
    </div>
    {result.kind === 'error' && <p role="alert" className="update-error">{tr(result.key)}</p>}
    <label className="update-settings-switch">
      <input type="checkbox" role="switch" checked={auto === true} disabled={auto === null} onChange={event => { void toggle(event.currentTarget.checked); }}/>
      <span>{tr('update.autoCheck')}</span>
    </label>
    <p className="muted">{tr('update.autoCheckHelp')}</p>
    {installing && available?.tag !== undefined && <UpdateInstallDialog tag={available.tag} version={available.latest ?? ''} onClose={() => setInstalling(false)}/>}
  </div>;
}
