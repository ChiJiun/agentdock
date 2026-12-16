import { useState, type ReactElement } from 'react';
import { X } from 'lucide-react';
import { useT } from '../i18n/context';
import { useUpdateCheck } from '../hooks/useUpdateCheck';
import { UpdateInstallDialog } from './UpdateInstallDialog';

/** Non-blocking, dismissible bar: a newer version was found by the automatic check (P9-4). */
export function UpdateBanner(): ReactElement | null {
  const tr = useT();
  const { available, dismiss } = useUpdateCheck();
  const [confirming, setConfirming] = useState(false);
  if (available === null || available.tag === undefined || available.latest === undefined) return null;
  const { tag, latest } = available;
  return <>
    <div className="update-banner" role="status" data-update-banner>
      <span>{tr('update.banner', { version: latest })}</span>
      <span className="update-banner-actions">
        <button type="button" onClick={() => setConfirming(true)}>{tr('update.bannerAction')}</button>
        <button type="button" className="icon-button" aria-label={tr('update.dismiss')} title={tr('update.dismiss')} onClick={dismiss}><X size={14}/></button>
      </span>
    </div>
    {confirming && <UpdateInstallDialog tag={tag} version={latest} onClose={() => setConfirming(false)}/>}
  </>;
}
