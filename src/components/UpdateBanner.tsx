import { useEffect, useRef, useState, type ReactElement } from 'react';
import { X } from 'lucide-react';
import { useT } from '../i18n/context';
import { useUpdateCheck } from '../hooks/useUpdateCheck';
import { useUpdateInstalling } from '../hooks/useUpdateInstalling';
import { UpdateInstallDialog } from './UpdateInstallDialog';

/** Non-blocking, dismissible bar: a newer version was found by the automatic check (P9-4). */
/** `blocked`: another modal is open, so "Update" waits (the dialog would fight it over Escape and focus). */
export function UpdateBanner({ blocked = false }: { blocked?: boolean }): ReactElement | null {
  const tr = useT();
  const { available, dismiss } = useUpdateCheck();
  const installing = useUpdateInstalling();
  // The dialog keeps its own snapshot: a later check result must not unmount or change it.
  const [confirm, setConfirm] = useState<{ tag: string; version: string } | null>(null);
  const sent = useRef(false);
  const currentTag = available?.tag;
  // A dialog that has not sent anything yet closes when the bar it came from goes away or changes;
  // once a request was sent it stays until the user closes it, so a failure is always shown.
  useEffect(() => {
    if (confirm !== null && !sent.current && confirm.tag !== currentTag) setConfirm(null);
  }, [confirm, currentTag]);
  const bar = available !== null && available.tag !== undefined && available.latest !== undefined ? { tag: available.tag, latest: available.latest } : null;
  if (bar === null && confirm === null) return null;
  return <>
    {bar !== null && <div className="update-banner" role="status" data-update-banner>
      <span>{tr('update.banner', { version: bar.latest })}</span>
      <span className="update-banner-actions">
        <button type="button" disabled={installing || blocked} onClick={() => { sent.current = false; setConfirm({ tag: bar.tag, version: bar.latest }); }}>{tr('update.bannerAction')}</button>
        <button type="button" className="icon-button" disabled={installing} aria-label={tr('update.dismiss')} title={tr('update.dismiss')} onClick={dismiss}><X size={14}/></button>
      </span>
    </div>}
    {confirm !== null && <UpdateInstallDialog tag={confirm.tag} version={confirm.version} onSend={() => { sent.current = true; }} onClose={() => setConfirm(null)}/>}
  </>;
}
