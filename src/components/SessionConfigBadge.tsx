import { CircleAlert, Info } from 'lucide-react';
import { useT } from '../i18n/context';
import type { ConfigValue, SessionConfigView } from '../ipc/sessionConfig';

/**
 * One line "Mode · Model · Effort · Agent version" as the agent reported them (P3-10b), plus the
 * notices: no mode set by AgentDock, the agent changed its mode, edits without any permission
 * request (a hint, never a claim). Agent values are rendered as text only, never as HTML.
 */
export function SessionConfigBadge({ view }: { view: SessionConfigView }) {
  const tr = useT();
  const shown = (v: ConfigValue) => (v.status === 'reported' ? v.value : tr('sessionConfig.unknown'));
  return <div data-session-config role="group" aria-label={tr('sessionConfig.label')}>
    <span>
      {tr('sessionConfig.mode', { value: shown(view.permission_mode) })}
      {' · '}{tr('sessionConfig.model', { value: shown(view.model) })}
      {' · '}{tr('sessionConfig.effort', { value: shown(view.effort) })}
      {' · '}{tr('sessionConfig.agentVersion', { value: shown(view.agent_version) })}
    </span>
    {view.requested_permission_mode === undefined &&
      <div role="note"><Info size={13}/> {tr('sessionConfig.modeNotSet')}</div>}
    {view.mode_drifted &&
      <div role="status"><CircleAlert size={13}/> {tr('sessionConfig.modeDrifted')}</div>}
    {view.edits_without_permission &&
      <div role="status"><CircleAlert size={13}/> {tr('sessionConfig.editsWithoutPermission')}</div>}
  </div>;
}
