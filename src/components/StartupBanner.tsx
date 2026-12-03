import { useEffect, useState, type ReactNode } from 'react';
import { CircleAlert, Clock3 } from 'lucide-react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { mergeStartupStatus, watchStartupStatus, type StartupStatus } from '../ipc/startup';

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
  const failed = status.state === 'failed';
  let banner: ReactNode = null;
  if (status.state === 'starting') {
    banner = <div className="preview-banner" role="status" data-startup-banner><Clock3 size={15}/><span>{tr('startup.checking')}</span></div>;
  } else if (status.state === 'ready' && status.recovered_items > 0) {
    banner = <div className="preview-banner" role="status" data-startup-banner><CircleAlert size={15}/><span>{tr(status.recovered_items === 1 ? 'startup.recoveredOne' : 'startup.recovered', { count: status.recovered_items })}</span></div>;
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
