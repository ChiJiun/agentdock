import { CircleAlert } from 'lucide-react';
import { useT } from '../i18n/context';
import { INSTALL_LINKS, warnedProbes, type EnvReport } from '../ipc/environment';

/**
 * One line in the composer dock (P5-4): a failed `blocking` probe, or a failed `advisory` probe
 * of the chosen adapter. It never blocks a launch; the link is opened only by the user's click.
 */
export function EnvironmentWarning({ report, adapterId }: { report: EnvReport | null; adapterId?: string }) {
  const tr = useT();
  const p = report ? warnedProbes(report, adapterId)[0] : undefined;
  if (p === undefined) return null;
  const vars = { probe: tr(`env.probe.${p.probe}`), status: tr(`env.status.${p.status}`), list: p.used_by.join(', ') };
  const link = INSTALL_LINKS[p.probe];
  return <div className="compose-footnote" role="status" data-env-warning>
    <span><CircleAlert size={13}/> {tr(p.severity === 'blocking' ? 'env.warning.blocking' : 'env.warning.advisory', vars)}</span>
    {link !== undefined && <a href={link} target="_blank" rel="noreferrer noopener">{tr('env.install')}</a>}
  </div>;
}
