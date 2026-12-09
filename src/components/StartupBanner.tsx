import { useEffect, useRef, useState, type ReactNode } from 'react';
import { CircleAlert, Clock3 } from 'lucide-react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import {
  legacyDataCopy, legacyDataSkip, mergeStartupStatus, watchStartupStatus, type LegacyErrorCode, type StartupStatus,
} from '../ipc/startup';

const legacyErrorKeys: Record<LegacyErrorCode, MessageKey> = {
  nothing_to_copy: 'startup.legacy.error.nothing_to_copy',
  target_has_database: 'startup.legacy.error.target_has_database',
  legacy_in_use: 'startup.legacy.error.legacy_in_use',
  copy_failed: 'startup.legacy.error.copy_failed',
  marker_failed: 'startup.legacy.error.marker_failed',
  already_decided: 'startup.legacy.error.already_decided',
};
/** The buttons left after an error where the default (copy when old data exists, skip) is wrong. */
const OFFERS: Partial<Record<LegacyErrorCode, { copy: boolean; skip: boolean }>> = {
  nothing_to_copy: { copy: false, skip: true },
  target_has_database: { copy: false, skip: true },
  marker_failed: { copy: true, skip: false },
  already_decided: { copy: false, skip: false },
};

function errorCode(e: unknown): string {
  return typeof e === 'object' && e !== null && typeof (e as { code?: unknown }).code === 'string'
    ? (e as { code: string }).code : 'internal';
}

/** The `legacy_data` exits (P1-4): copy the old data or start empty; both restart the app. */
function LegacyDataPanel({ legacyDir, dataDir, found }: { legacyDir: string; dataDir: string; found: boolean }) {
  const tr = useT();
  const [busy, setBusy] = useState<'copy' | 'skip' | null>(null);
  const [error, setError] = useState<string | null>(null);
  const copyRef = useRef<HTMLButtonElement>(null);
  const skipRef = useRef<HTMLButtonElement>(null);
  const known = error !== null && Object.prototype.hasOwnProperty.call(legacyErrorKeys, error);
  const offer = (known ? OFFERS[error as LegacyErrorCode] : undefined) ?? { copy: found, skip: true };
  // A removed button takes the focus with it; move it to the button that is left.
  useEffect(() => {
    if (error !== null) (skipRef.current ?? copyRef.current)?.focus();
  }, [error]);
  const run = (kind: 'copy' | 'skip', call: () => Promise<void>) => {
    setBusy(kind);
    setError(null);
    // On success the app restarts, so the buttons stay disabled.
    call().catch((e: unknown) => { setError(errorCode(e)); setBusy(null); });
  };
  return <span>
    <strong>{tr('startup.legacy.title', { folder: dataDir })}</strong> {tr(found ? 'startup.legacy.found' : 'startup.legacy.unfinished', { path: legacyDir })}
    <br/>
    {offer.copy &&
      <button ref={copyRef} type="button" disabled={busy !== null} onClick={() => run('copy', legacyDataCopy)}>{tr('startup.legacy.copy')}</button>}
    {' '}
    {offer.skip &&
      <button ref={skipRef} type="button" disabled={busy !== null} onClick={() => run('skip', legacyDataSkip)}>{tr('startup.legacy.skip')}</button>}
    {busy !== null && <><br/>{tr(busy === 'copy' ? 'startup.legacy.copying' : 'startup.legacy.skipping')}</>}
    {error !== null && <><br/><span role="alert">{known ? tr(legacyErrorKeys[error as LegacyErrorCode]) : tr('startup.legacy.error.other', { code: error })}</span></>}
  </span>;
}

const failureKeys: Record<string, MessageKey> = {
  already_running: 'startup.failed.already_running',
  database_corrupt: 'startup.failed.database_corrupt',
  database_too_new: 'startup.failed.database_too_new',
  migration_failed: 'startup.failed.migration_failed',
  recovery_failed: 'startup.failed.recovery_failed',
  startup_io: 'startup.failed.startup_io',
};

/**
 * Shows the startup state above the workspace. While startup failed the whole workspace is
 * `inert` (no clicks, no focus, no commands). Everything is rendered as text, never as HTML.
 * The tree shape is the same in every state so the workspace keeps its React state.
 */
export function StartupBanner({ status, children }: { status: StartupStatus; children: ReactNode }) {
  const tr = useT();
  const failed = status.state === 'failed' || status.state === 'legacy_data';
  let banner: ReactNode = null;
  if (status.state === 'starting') {
    banner = <div className="preview-banner" role="status" data-startup-banner><Clock3 size={15}/><span>{tr('startup.checking')}</span></div>;
  } else if (status.state === 'ready' && (status.recovered_items > 0 || status.legacy_copied_from !== undefined)) {
    banner = <div className="preview-banner" role="status" data-startup-banner><CircleAlert size={15}/><span>
      {status.recovered_items > 0 && tr(status.recovered_items === 1 ? 'startup.recoveredOne' : 'startup.recovered', { count: status.recovered_items })}
      {status.recovered_items > 0 && status.legacy_copied_from !== undefined && <br/>}
      {status.legacy_copied_from !== undefined && tr('startup.legacy.copied', { path: status.legacy_copied_from })}
    </span></div>;
  } else if (status.state === 'legacy_data') {
    banner = <div className="preview-banner" role="status" data-startup-banner><CircleAlert size={15}/>
      <LegacyDataPanel legacyDir={status.legacy_dir} dataDir={status.data_dir} found={status.legacy_found}/></div>;
  } else if (status.state === 'failed') {
    const key = Object.prototype.hasOwnProperty.call(failureKeys, status.code) ? failureKeys[status.code]! : 'startup.failed.other';
    banner = <div className="preview-banner" role="alert" data-startup-banner><CircleAlert size={15}/><span>
      <strong>{tr('startup.failedTitle')}</strong> {tr(key)}
      {status.backup !== undefined && <><br/>{tr('startup.backup', { path: status.backup })}</>}
      {status.data_dir !== undefined && <><br/>{tr('startup.dataDir', { path: status.data_dir })}</>}
      <br/><small>{tr('startup.code', { code: status.code, message: status.message })}</small>
    </span></div>;
  }
  return <div style={{ display: 'flex', flexDirection: 'column', height: '100vh' }}>
    {banner}
    <div data-startup-workspace inert={failed} style={{ display: 'flex', flexDirection: 'column', flex: 1, minHeight: 0 }}>{children}</div>
  </div>;
}

/** Desktop only: follows the Rust startup state (`startup_status` command + `startup-status` event). */
export function StartupGate({ children }: { children: ReactNode }) {
  const [status, setStatus] = useState<StartupStatus>({ state: 'starting' });
  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | undefined;
    watchStartupStatus(next => {
      if (active) setStatus(previous => mergeStartupStatus(previous, next));
    }).then(stop => {
      if (active) unlisten = stop;
      else stop();
    }).catch(() => undefined);
    return () => {
      active = false;
      unlisten?.();
    };
  }, []);
  return <StartupBanner status={status}>{children}</StartupBanner>;
}
