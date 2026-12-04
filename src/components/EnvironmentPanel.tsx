import { useCallback, useEffect, useRef, useState } from 'react';
import { MonitorCog, RefreshCw, X } from 'lucide-react';
import { useT } from '../i18n/context';
import { INSTALL_LINKS, SEVERITIES, environmentReport, failed, type EnvReport } from '../ipc/environment';
import { STARTUP_POLL_MS } from '../ipc/startup';

/**
 * An install page address as selectable text, not a link: the app cannot open the system
 * browser yet (docs/dev/windows-environment.md, "Install links"), so the user copies it.
 */
export function InstallUrl({ url }: { url: string }) {
  return <code data-install-url style={{ userSelect: 'all', wordBreak: 'break-all' }}>{url}</code>;
}

interface EnvState { report: EnvReport | null; loading: boolean; error?: string }

/**
 * Desktop only: asks `environment_report` once (again every {@link STARTUP_POLL_MS} while the
 * app is still `starting`) and again on `refresh`. The result is kept in memory only.
 */
export function useEnvironmentReport(enabled: boolean): EnvState & { refresh: () => void } {
  const [state, setState] = useState<EnvState>({ report: null, loading: enabled });
  const load = useRef<() => void>(() => undefined);
  useEffect(() => {
    if (!enabled) return;
    let active = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    load.current = () => {
      setState(old => ({ report: old.report, loading: true }));
      environmentReport().then(report => { if (active) setState({ report, loading: false }); }, (e: unknown) => {
        if (!active) return;
        const code = typeof e === 'object' && e !== null && 'code' in e ? String((e as { code: unknown }).code) : undefined;
        if (code === 'starting') timer = setTimeout(() => load.current(), STARTUP_POLL_MS);
        else setState(old => ({ report: old.report, loading: false, error: code ?? (e instanceof Error ? e.message : 'unknown') }));
      });
    };
    load.current();
    return () => {
      active = false;
      if (timer !== undefined) clearTimeout(timer);
    };
  }, [enabled]);
  const refresh = useCallback(() => load.current(), []);
  return { ...state, refresh };
}

/**
 * Read-only environment check (P5-4). Install page addresses are shown as text to copy; nothing
 * is opened, installed or changed by this panel. Everything is rendered as text.
 */
export function EnvironmentPanel({ report, loading, error, onRefresh, onClose }: {
  report: EnvReport | null;
  loading: boolean;
  error?: string;
  onRefresh: () => void;
  onClose: () => void;
}) {
  const tr = useT();
  const closeRef = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    closeRef.current?.focus();
    const keyHandler = (event: KeyboardEvent) => { if (event.key === 'Escape') onClose(); };
    window.addEventListener('keydown', keyHandler);
    return () => window.removeEventListener('keydown', keyHandler);
  }, [onClose]);

  // Blocking first, then advisory, then info; the report order inside each group.
  const probes = report ? [...report.probes].sort((a, b) => SEVERITIES.indexOf(a.severity) - SEVERITIES.indexOf(b.severity)) : [];
  return <section className="language-panel" role="dialog" aria-label={tr('env.title')} aria-modal="false" data-env-panel>
    <div className="language-panel-header">
      <span><MonitorCog size={16}/> {tr('env.title')}</span>
      <button ref={closeRef} type="button" className="icon-button" onClick={onClose} aria-label={tr('env.close')}><X size={16}/></button>
    </div>
    <div className="language-fields">
      <button type="button" className="language-toggle" onClick={onRefresh} disabled={loading} data-env-refresh><RefreshCw size={14}/> {tr('env.refresh')}</button>
      {loading && <small role="status">{tr('env.loading')}</small>}
      {error !== undefined && <small role="alert">{tr('env.error', { message: error })}</small>}
      {probes.map(p => {
        const link = failed(p) ? INSTALL_LINKS[p.probe] : undefined;
        return <div key={p.probe} data-probe={p.probe}>
          <strong>{tr(`env.probe.${p.probe}`)}</strong> · {tr(`env.severity.${p.severity}`)} · {tr(`env.status.${p.status}`)}
          {p.version !== undefined && <> · {p.version}</>}
          {p.distribution === 'git_for_windows' && <> (Git for Windows)</>}
          {p.path !== undefined && <><br/><small>{p.path}</small></>}
          {p.reason !== undefined && <><br/><small>{tr(`env.reason.${p.reason}`)}</small></>}
          {p.used_by.length > 0 && <><br/><small>{tr('env.usedBy', { list: p.used_by.join(', ') })}</small></>}
          {link !== undefined && <><br/><small>{tr('env.install')} <InstallUrl url={link}/></small></>}
        </div>;
      })}
      {report !== null && report.unreadable_files.length > 0 && <small role="alert" data-env-unreadable>
        {tr('env.unreadable', { files: report.unreadable_files.join(', ') })}
      </small>}
      {report !== null && report.platform_skipped_checks.length > 0 && <div data-env-skipped>
        <strong>{tr('env.skippedTitle', { os: report.os })}</strong>
        {/* Index in the key: two projects may have checks with the same name. */}
        <ul>{report.platform_skipped_checks.map((name, i) => <li key={`${i}:${name}`}>{name}</li>)}</ul>
        <small>{tr('env.skippedNote')}</small>
      </div>}
    </div>
    <div className="language-panel-footer"><p>{tr('env.readOnly')}</p></div>
  </section>;
}
