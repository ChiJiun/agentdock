import { useEffect, useRef, useState, type KeyboardEvent as ReactKeyboardEvent, type ReactElement } from 'react';
import { X } from 'lucide-react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { AdapterSettings } from './AdapterSettings';

/** UI-only section ids; later packets append theirs (P6-4 'checks', P8-5a 'projects', P9-2a 'dogfood'). */
export const SETTINGS_SECTIONS = ['agents'] as const;
export type SettingsSection = typeof SETTINGS_SECTIONS[number];

const LABELS: Record<SettingsSection, MessageKey> = { agents: 'settings.section.agents' };

const isSection = (v: string | undefined): v is SettingsSection => (SETTINGS_SECTIONS as readonly (string | undefined)[]).includes(v);

/** Overlay page opened by the sidebar "Settings" button; `onClose` returns to the workspace. */
export function SettingsView({ initialSection, onClose }: { initialSection?: string; onClose: () => void }): ReactElement {
  const tr = useT();
  const [section, setSection] = useState<SettingsSection>(isSection(initialSection) ? initialSection : 'agents');
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => heading.current?.focus(), []);
  function keys(event: ReactKeyboardEvent<HTMLDivElement>) {
    if (event.key !== 'Escape' || event.nativeEvent.isComposing) return;
    event.stopPropagation();
    onClose();
  }
  return <div className="settings-overlay" role="dialog" aria-modal="true" aria-labelledby="settings-title" data-settings-view onKeyDown={keys}>
    <div className="settings-page">
      <header className="settings-header">
        <h2 id="settings-title" tabIndex={-1} ref={heading}>{tr('settings.title')}</h2>
        <button type="button" className="icon-button" data-settings-close aria-label={tr('settings.close')} title={tr('settings.close')} onClick={onClose}><X size={17}/></button>
      </header>
      <div className="settings-body">
        <nav className="settings-nav" aria-label={tr('settings.sections')}>
          {SETTINGS_SECTIONS.map(id => <button key={id} type="button" aria-current={section === id ? 'page' : undefined} onClick={() => setSection(id)}>{tr(LABELS[id])}</button>)}
        </nav>
        <div className="settings-section" aria-labelledby="settings-section-title">
          <h3 id="settings-section-title">{tr(LABELS[section])}</h3>
          {section === 'agents' && <AdapterSettings/>}
        </div>
      </div>
    </div>
  </div>;
}
