import { CircleAlert } from 'lucide-react';
import { useT } from '../i18n/context';
import { INSTALL_LINKS, warnedProbes, type EnvReport } from '../ipc/environment';
import { InstallUrl } from './EnvironmentPanel';

/**
 * One line in the composer dock (P5-4): a failed `blocking` probe, or a failed `advisory` probe
 * of the chosen adapter. It never blocks a launch. The install address is shown as text to copy;
 * nothing is opened.
 */
export function EnvironmentWarning({ report, adapterId }: { report: EnvReport | null; adapterId?: string }) {
  const tr = useT();
  const p = report ? warnedProbes(report, adapterId)[0] : undefined;
  if (p === undefined) return null;
  const vars = { probe: tr(`env.probe.${p.probe}`), status: tr(`env.status.${p.status}`), list: p.used_by.join(', ') };
  const link = INSTALL_LINKS[p.probe];
  return <div className="compose-footnote" role="status" data-env-warning>
    <span><CircleAlert size={13}/> {tr(p.severity === 'blocking' ? 'env.warning.blocking' : 'env.warning.advisory', vars)}</span>
    {link !== undefined && <span>{tr('env.install')} <InstallUrl url={link}/></span>}
  </div>;
}
