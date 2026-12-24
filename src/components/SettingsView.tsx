import { useEffect, useRef, useState, type KeyboardEvent as ReactKeyboardEvent, type ReactElement } from 'react';
import { X } from 'lucide-react';
import { useT } from '../i18n/context';
import type { MessageKey } from '../i18n/messages';
import { AdapterSettings } from './AdapterSettings';
import { DogfoodPanel } from './DogfoodPanel';
import { PolicySettings } from './PolicySettings';
import { ProjectsSettings } from './ProjectsSettings';
import { UpdateSettings } from './UpdateSettings';
import { useUpdateInstalling } from '../hooks/useUpdateInstalling';

/** UI-only section ids; later packets append theirs (P6-4 'checks', P8-5a 'projects'). */
export const SETTINGS_SECTIONS = ['agents', 'projects', 'approvals', 'updates', 'dogfood'] as const;
export type SettingsSection = typeof SETTINGS_SECTIONS[number];

const LABELS: Record<SettingsSection, MessageKey> = { agents: 'settings.section.agents', projects: 'settings.section.projects', approvals: 'settings.section.approvals', updates: 'settings.section.updates', dogfood: 'settings.section.dogfood' };

const isSection = (v: string | undefined): v is SettingsSection => (SETTINGS_SECTIONS as readonly (string | undefined)[]).includes(v);

/** Overlay page opened by the sidebar "Settings" button; `onClose` returns to the workspace. */
export function SettingsView({ initialSection, onClose, onProjectsChanged }: { initialSection?: string; onClose: () => void; onProjectsChanged?: () => void }): ReactElement {
  const tr = useT();
  const [section, setSection] = useState<SettingsSection>(isSection(initialSection) ? initialSection : 'agents');
  const heading = useRef<HTMLHeadingElement>(null);
  // While an update is being downloaded the page must stay: its confirm dialog is inside it.
  const installing = useUpdateInstalling();
  useEffect(() => heading.current?.focus(), []);
  useEffect(() => {
    const escape = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.isComposing || event.keyCode === 229) return;
      event.preventDefault();
      onClose();
    };
    window.addEventListener('keydown', escape);
    return () => window.removeEventListener('keydown', escape);
  }, [onClose]);
  /** Same Tab cycling as SessionSwitcher's trapFocus: the page behind the overlay is not reachable. */
  function trapFocus(event: ReactKeyboardEvent<HTMLDivElement>) {
    if (event.key !== 'Tab') return;
    const dialog = event.currentTarget;
    const focusable = [...dialog.querySelectorAll<HTMLElement>('button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])')];
    if (!focusable.length) { event.preventDefault(); return; }
    const first = focusable[0]!;
    const last = focusable[focusable.length - 1]!;
    if (event.shiftKey && (document.activeElement === first || !dialog.contains(document.activeElement))) {
      event.preventDefault(); last.focus();
    } else if (!event.shiftKey && (document.activeElement === last || !dialog.contains(document.activeElement))) {
      event.preventDefault(); first.focus();
    }
  }
  return <div className="settings-overlay" role="dialog" aria-modal="true" aria-labelledby="settings-title" data-settings-view onKeyDown={trapFocus}>
    <div className="settings-page">
      <header className="settings-header">
        <h2 id="settings-title" tabIndex={-1} ref={heading}>{tr('settings.title')}</h2>
        <button type="button" className="icon-button" data-settings-close disabled={installing} aria-label={tr('settings.close')} title={tr('settings.close')} onClick={onClose}><X size={17}/></button>
      </header>
      <div className="settings-body">
        <nav className="settings-nav" aria-label={tr('settings.sections')}>
          {SETTINGS_SECTIONS.map(id => <button key={id} type="button" disabled={installing} aria-current={section === id ? 'page' : undefined} onClick={() => setSection(id)}>{tr(LABELS[id])}</button>)}
        </nav>
        <div className="settings-section" aria-labelledby="settings-section-title">
          <h3 id="settings-section-title">{tr(LABELS[section])}</h3>
          {section === 'agents' && <AdapterSettings/>}
          {section === 'projects' && <ProjectsSettings onChanged={onProjectsChanged}/>}
          {section === 'approvals' && <PolicySettings/>}
          {section === 'updates' && <UpdateSettings/>}
          {section === 'dogfood' && <DogfoodPanel/>}
        </div>
      </div>
    </div>
  </div>;
}
